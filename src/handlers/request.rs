use super::{fleet, header, now_ms};
use crate::domain::{
    DecisionCache, EdgeLineRegistry, MemberPolicy, PolicyStore, RequestDecisionContext,
};
use gateway_plugin_sdk::{
    PluginFault,
    call::middleware::{MiddlewareHeader, MiddlewareRequestHead},
    client::{MiddlewareBody, MiddlewareResponse, RequestCall},
};

pub async fn handle(
    mut call: RequestCall,
    cache: &DecisionCache,
) -> Result<MiddlewareResponse, PluginFault> {
    let original = call
        .context
        .request
        .as_ref()
        .map_or(&[][..], |r| &r.headers[..]);
    while let Some(h) = call.request.head.headers.iter().find(|h| fleet(&h.name)) {
        call.request.remove_header(h.name.clone());
    }
    let head = &mut call.request.head;
    if let Err(status) = authorize(&call.host, cache, head, original, now_ms()).await {
        return Ok(MiddlewareResponse::direct(
            &head.protocol,
            status,
            vec![],
            MiddlewareBody::empty(),
        ));
    }
    call.next.run(call.request).await
}

pub(super) async fn authorize(
    store: &impl PolicyStore,
    cache: &DecisionCache,
    head: &mut MiddlewareRequestHead,
    original: &[MiddlewareHeader],
    now: i64,
) -> Result<(), u16> {
    if head.account_group_ids.is_empty() {
        return Err(403);
    }
    let member = store
        .get::<MemberPolicy>("members", &head.client_key_id)
        .await
        .map_err(|_| 503u16)?
        .filter(|m| m.enabled)
        .ok_or(403u16)?;
    if member
        .billing_pending
        .iter()
        .any(|hold| head.account_group_ids.contains(&hold.pool_id))
    {
        return Err(403);
    }
    if let Some(id) = header(original, "x-fleet-line").map_err(|_| 403u16)? {
        let lines = store
            .get::<EdgeLineRegistry>("lines", "registry")
            .await
            .map_err(|_| 503u16)?
            .ok_or(403u16)?;
        if !lines.permits(&member, id, now) {
            return Err(403);
        }
    }
    let session = |name| match header(&head.headers, name)? {
        Some(value) => Ok(Some(value)),
        None => header(original, name),
    };
    let session_id = session("session_id")
        .map_err(|_| 403u16)?
        .or(session("conversation_id").map_err(|_| 403u16)?)
        .map(str::to_owned);
    let has_turn_state = original
        .iter()
        .chain(&head.headers)
        .any(|h| h.name.eq_ignore_ascii_case("x-codex-turn-state"));
    if !head.settings.is_object() {
        return Err(503);
    }
    head.settings["fast_mode"] = member.fast_policy.effective(now).into();
    cache.insert(
        head.request_id.clone(),
        RequestDecisionContext {
            client_key_id: head.client_key_id.clone(),
            account_group_ids: head.account_group_ids.clone(),
            session_id,
            has_turn_state,
            created_at_ms: now,
        },
    );
    Ok(())
}
