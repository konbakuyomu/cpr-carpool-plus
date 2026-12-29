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
    is_backup: bool,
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
            bind(
                &store,
                "session",
                Binding {
                    pool_id: id.into(),
                    is_backup: true
                }
            )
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
    let Some(policy) = member.provider_policies.get(&request.provider) else {
        return Ok(Decision::Reject);
    };
    if member
        .billing_pending
        .iter()
        .any(|h| ctx.account_group_ids.contains(&h.pool_id))
        || !crate::pricing::permits(
            store,
            &request.provider,
            request.model.as_deref(),
            &member.fast_policy,
            now,
        )
        .await?
    {
        return Ok(Decision::Reject);
    }
    let Some(primary) = store
        .get::<Pool>("pools", &policy.primary_pool_id)
        .await?
        .filter(|p| p.provider_id == request.provider)
    else {
        return Ok(Decision::Reject);
    };
    let mut backups = Vec::new();
    for grant in &policy.backup_pools {
        if ctx.account_group_ids.contains(&grant.pool_id)
            && let Some(pool) = store.get::<Pool>("pools", &grant.pool_id).await?
            && pool.provider_id == request.provider
            && pool.allow_backup_lend
        {
            backups.push((&grant.pool_id, pool));
        }
    }
    let candidates = &request.candidates;
    let mut old = ctx.has_turn_state || candidates.iter().any(bound);
    let mut history = None;
    let session_key = if let Some(session) = &ctx.session_id {
        let session_key = format!("{}.{}.{}", ctx.client_key_id, request.provider, session);
        history = store.get::<Binding>("sessions", &session_key).await?;
        let affinity = store.affinity(&request.provider, session).await?;
        if let Some(binding) = &history {
            let target = if binding.is_backup {
                backups
                    .iter()
                    .find(|(id, _)| **id == binding.pool_id)
                    .map(|(_, p)| p)
            } else {
                (binding.pool_id == policy.primary_pool_id).then_some(&primary)
            };
            if target.is_none_or(|p| {
                affinity
                    .as_ref()
                    .is_some_and(|a| !p.account_epochs.contains_key(a))
                    || candidates
                        .iter()
                        .any(|c| bound(c) && !p.account_epochs.contains_key(&c.account_id))
            }) {
                return Ok(Decision::Reject);
            }
        }
        old |= affinity.is_some_and(|id| {
            !backups
                .iter()
                .any(|(_, p)| p.account_epochs.contains_key(&id))
        });
        Some(session_key)
    } else {
        None
    };
    let eligible = |pool: &Pool, c: &Candidate| {
        pool.account_epochs.contains_key(&c.account_id) && c.quota_remaining_rank != Some(0)
    };
    let mut selected = None;
    let load =
        || crate::ledger::View::load(store, &ctx.client_key_id, &request.provider, policy, now);
    let (mut view, mut revision) = load().await?;
    view.holds.remove(&request.request_id);
    'pools: for (id, pool, backup) in std::iter::once((&policy.primary_pool_id, &primary, false))
        .chain(backups.iter().map(|(id, p)| (*id, p, true)))
    {
        if !ctx.account_group_ids.contains(id)
            || history
                .as_ref()
                .map_or(backup && old, |b| b.pool_id != *id || b.is_backup != backup)
            || !candidates.iter().any(|c| eligible(pool, c))
        {
            continue;
        }
        for attempt in 1..=3 {
            match view
                .reserve(store, revision, &request.request_id, id, pool)
                .await
            {
                Ok(true) => break,
                Ok(false) if attempt > 1 => return Ok(Decision::Reject),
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
            && !bind(
                store,
                session,
                Binding {
                    pool_id: id.clone(),
                    is_backup: backup,
                },
            )
            .await?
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
        .filter(|c| !eligible(pool, c))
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
