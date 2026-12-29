use crate::domain::{DecisionCache, MemberPolicy, PolicyStore, Pool};
use gateway_plugin_sdk::{
    PluginFault,
    call::{
        host::StatePutRequest,
        policy::{
            AccountScheduleCandidate as Candidate, AccountScheduleDecision as Decision,
            AccountScheduleRequest, AccountScheduleRole as Role,
        },
    },
};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, PartialEq)]
struct Binding {
    pool_id: String,
}

async fn bind(
    store: &impl PolicyStore,
    session: &str,
    chosen: Binding,
) -> Result<bool, PluginFault> {
    match store
        .put(StatePutRequest {
            namespace: "sessions".into(),
            key: session.into(),
            expected_version: None,
            value: serde_json::json!(chosen),
        })
        .await
    {
        Ok(_) => Ok(true),
        Err(e) if e.code == gateway_plugin_sdk::ErrorCode::Conflict => {
            Ok(store.get::<Binding>("sessions", session).await? == Some(chosen))
        }
        Err(e) => Err(e),
    }
}

fn bound(c: &Candidate) -> bool {
    c.session_bound || matches!(c.role, Role::FollowOnly | Role::Pinned)
}

#[cfg(test)]
#[tokio::test]
async fn conflicting_session_creation_accepts_only_same_binding() {
    let store = crate::domain::MemoryStore::default();
    for (id, ok) in [("one", true), ("one", true), ("two", false)] {
        assert_eq!(
            bind(&store, "session", Binding { pool_id: id.into() })
                .await
                .unwrap(),
            ok
        );
    }
}

pub async fn schedule(
    store: &impl PolicyStore,
    cache: &DecisionCache,
    request: &AccountScheduleRequest,
    now: i64,
) -> Result<Decision, PluginFault> {
    let Some(ctx) = cache.get(&request.request_id, now) else {
        return Ok(Decision::Reject);
    };
    let Some(member) = store
        .get::<MemberPolicy>("members", &ctx.client_key_id)
        .await?
        .filter(|m| m.enabled)
    else {
        return Ok(Decision::Reject);
    };
    if member
        .billing_pending
        .iter()
        .any(|h| ctx.account_group_ids.contains(&h.pool_id))
    {
        return Ok(Decision::Reject);
    }
    let candidates = &request.candidates;
    let session_key = ctx
        .session_id
        .as_ref()
        .map(|session| format!("{}.{}.{}", ctx.client_key_id, request.provider, session));
    let history = if let Some(key) = &session_key {
        store.get::<Binding>("sessions", key).await?
    } else {
        None
    };
    let affinity = if let (Some(_), Some(session)) = (&history, &ctx.session_id) {
        store.affinity(&request.provider, session).await?
    } else {
        None
    };
    let eligible = |pool: &Pool, c: &Candidate| {
        pool.account_epochs.contains_key(&c.account_id) && c.quota_remaining_rank != Some(0)
    };
    let mut selected = None;
    let is_owner = member.effective_is_owner();
    let load =
        || crate::ledger::View::load(store, &ctx.client_key_id, &request.provider, is_owner, now);
    let (mut view, mut revision) = load().await?;
    view.holds.remove(&request.request_id);
    'pools: for allocation in member.effective_allocations() {
        let id = allocation.pool_id;
        if !ctx.account_group_ids.contains(&id) || history.as_ref().is_some_and(|b| b.pool_id != id)
        {
            continue;
        }
        let Some(pool) = store.get::<Pool>("pools", &id).await? else {
            continue;
        };
        if pool.provider_id != request.provider || !candidates.iter().any(|c| eligible(&pool, c)) {
            continue;
        }
        if history.is_some()
            && (affinity
                .as_ref()
                .is_some_and(|a| !pool.account_epochs.contains_key(a))
                || candidates
                    .iter()
                    .any(|c| bound(c) && !pool.account_epochs.contains_key(&c.account_id)))
        {
            return Ok(Decision::Reject);
        }
        for attempt in 1..=3 {
            match view
                .reserve(
                    store,
                    revision,
                    &request.request_id,
                    &id,
                    &pool,
                    allocation.share_percent,
                )
                .await
            {
                Ok(true) => break,
                Ok(false) => continue 'pools,
                Err(e) if e.code == gateway_plugin_sdk::ErrorCode::Conflict => {
                    if attempt == 3 {
                        return Ok(Decision::Reject);
                    }
                    (view, revision) = load().await?;
                    view.holds.remove(&request.request_id);
                }
                Err(e) => return Err(e),
            }
        }
        if let Some(session) = &session_key
            && history.is_none()
            && !bind(store, session, Binding { pool_id: id }).await?
        {
            crate::ledger::release(store, Some(&request.request_id), now).await?;
            return Ok(Decision::Reject);
        }
        selected = Some(pool);
        break;
    }
    let Some(pool) = selected else {
        return Ok(Decision::Reject);
    };
    let exclude_account_ids: Vec<_> = candidates
        .iter()
        .filter(|c| !eligible(&pool, c))
        .map(|c| c.account_id.clone())
        .collect();
    if exclude_account_ids.len() == candidates.len() {
        Ok(Decision::Reject)
    } else {
        Ok(Decision::DelegateFiltered {
            exclude_account_ids,
        })
    }
}
