use super::{fleet, header, now_ms};
use crate::domain::{
    DecisionCache, EdgeLineRegistry, MemberPolicy, PolicyStore, RequestDecisionContext,
};
use gateway_plugin_sdk::{
    ErrorCode, PluginFault,
    call::middleware::{MiddlewareHeader, MiddlewareRequestHead},
    client::{MiddlewareResponse, RequestCall},
};

pub async fn handle(
    mut call: RequestCall,
    cache: &DecisionCache,
    bridge: &super::bridge::Bridge,
) -> Result<MiddlewareResponse, PluginFault> {
    if call.request.head.mount == gateway_plugin_sdk::call::middleware::MiddlewareMount::Attempt {
        return bridge.attempt(call).await;
    }
    let original = call
        .context
        .request
        .as_ref()
        .map_or(&[][..], |r| &r.headers[..]);
    while let Some(h) = call.request.head.headers.iter().find(|h| fleet(&h.name)) {
        call.request.remove_header(h.name.clone());
    }
    authorize(
        &call.host,
        cache,
        &mut call.request.head,
        original,
        now_ms(),
    )
    .await?;
    bridge.request(call).await
}

pub(super) async fn authorize(
    store: &impl PolicyStore,
    cache: &DecisionCache,
    head: &mut MiddlewareRequestHead,
    original: &[MiddlewareHeader],
    now: i64,
) -> Result<(), PluginFault> {
    if head.account_group_ids.is_empty() {
        return Err(PluginFault::new(ErrorCode::Rejected, "未分配账号组"));
    }
    let member = store
        .get::<MemberPolicy>("members", &head.client_key_id)
        .await
        .map_err(|_| PluginFault::new(ErrorCode::Capacity, "读取成员策略失败"))?
        .filter(|m| m.enabled)
        .ok_or_else(|| PluginFault::new(ErrorCode::Rejected, "成员不存在或已停用"))?;
    if let Some(id) = header(original, "x-fleet-line")
        .map_err(|_| PluginFault::new(ErrorCode::Rejected, "x-fleet-line 无效"))?
    {
        let lines = store
            .get::<EdgeLineRegistry>("lines", "registry")
            .await
            .map_err(|_| PluginFault::new(ErrorCode::Capacity, "读取线路配置失败"))?
            .ok_or_else(|| PluginFault::new(ErrorCode::Rejected, "未配置线路"))?;
        if !lines.permits(&member, id, now) {
            return Err(PluginFault::new(ErrorCode::Rejected, "线路未授权"));
        }
    }
    let session = |name| match header(&head.headers, name)? {
        Some(value) => Ok(Some(value)),
        None => header(original, name),
    };
    let session_id = session("session_id")
        .map_err(|_| PluginFault::new(ErrorCode::Rejected, "session_id 无效"))?
        .or(session("conversation_id")
            .map_err(|_| PluginFault::new(ErrorCode::Rejected, "conversation_id 无效"))?)
        .map(str::to_owned);
    if !head.settings.is_object() {
        return Err(PluginFault::new(ErrorCode::Capacity, "宿主请求设置无效"));
    }
    head.settings["fast_mode"] = member.fast_policy.effective(now).into();
    cache.insert(
        head.request_id.clone(),
        RequestDecisionContext {
            client_key_id: head.client_key_id.clone(),
            account_group_ids: head.account_group_ids.clone(),
            session_id,
            created_at_ms: now,
        },
    );
    Ok(())
}
