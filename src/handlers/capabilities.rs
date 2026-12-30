//! Apply presentation policy only to models returned by the authenticated
//! host catalog. Neither the admin snapshot nor an import selection grants access.
use super::{header, http::bearer, now_ms, portal::cc_switch_models};
use crate::domain::{EdgeLineRegistry, MemberPolicy, PolicyStore, Pool};
use cpr_carpool_plus::grok::MODELS;
use gateway_plugin_sdk::{
    ErrorCode, PluginFault,
    call::{
        data::VerifyClientRequest,
        host::{AUTH_LIST, AuthListRequest, AuthListResult},
        middleware::MiddlewareHeader,
    },
    client::{HostClient, HttpBody, HttpCall, HttpFrame, HttpResponse},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const NS: &str = "capabilities";
const PROTOCOL: &str = "codex-responses";
const GPT: [&str; 9] = [
    "gpt-6.3-astra",
    "gpt-6.2-astra",
    "gpt-6.2-sol",
    "gpt-6.1-terra",
    "gpt-6.1-sol",
    "gpt-6-astra",
    "gpt-6-sol",
    "gpt-6-luna",
    "gpt-5.6-luna",
];
const LIMIT: &str = "不支持仅缓存的网页搜索，默认不会改为联网搜索。";
const EVIDENCE: &str = include_str!("../../docs/grok-validation.json");

fn invalid(msg: &'static str) -> PluginFault {
    PluginFault::new(ErrorCode::InvalidInput, msg)
}

#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Debug)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Policy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    compact: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    patch: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    search: Option<bool>,
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    provider: String,
    access: String,
    model: String,
    declared: Value,
    observed: i64,
}
#[derive(Default, Serialize, Deserialize)]
struct Registry {
    entries: BTreeMap<String, Snapshot>,
}
#[derive(Default, Serialize, Deserialize)]
struct Rules {
    version: u64,
    lines: BTreeMap<String, BTreeMap<String, Policy>>,
}

impl Policy {
    fn apply(&self, decl: &Value) -> Result<Value, PluginFault> {
        let mut e = decl.clone();
        let standard = decl["contextWindow"].as_u64().unwrap_or_default();
        let max = decl["maxContextWindow"].as_u64().unwrap_or(standard);
        let actual = self.context_window.unwrap_or(standard);
        let ceiling = self.max_context_window.unwrap_or(max);
        if self.context_window.is_some_and(|n| n == 0 || n > standard)
            || self.max_context_window.is_some_and(|n| n == 0 || n > max)
            || ((self.context_window.is_some() || self.max_context_window.is_some())
                && actual > ceiling)
            || self
                .compact
                .is_some_and(|n| n == 0 || n > actual.saturating_mul(9) / 10)
        {
            return Err(invalid(
                "覆盖只能缩小窗口，最大窗口须不小于标准窗口，压缩阈值不能超过标准窗口的 90%",
            ));
        }
        if self.effort.as_ref().is_some_and(|v| {
            !decl["reasoningLevels"]
                .as_array()
                .is_some_and(|levels| levels.iter().any(|l| l == v))
        }) {
            return Err(invalid("推理档不在当前上游目录内"));
        }
        if self.patch == Some(true) || self.search == Some(true) {
            return Err(invalid("可以关闭工具或恢复自动，不能强制开启未声明的能力"));
        }
        if let Some(n) = self.context_window {
            e["contextWindow"] = n.into();
        }
        if let Some(n) = self.max_context_window {
            e["maxContextWindow"] = n.into();
        }
        if let Some(n) = self.compact {
            e["compact"] = n.into();
        }
        if let Some(v) = &self.effort {
            e["defaultReasoningLevel"] = v.as_str().into();
        }
        if self.patch == Some(false) {
            e["patch"] = false.into();
        }
        if self.search == Some(false) {
            e["search"] = false.into();
        }
        if actual > 0 {
            if let Some(pct) = decl["effectivePercent"].as_u64().filter(|p| *p <= 100) {
                e["effectiveWindow"] = (actual.saturating_mul(pct) / 100).into();
            }
            let limit = actual.saturating_mul(9) / 10;
            e["compact"] = e["compact"].as_u64().unwrap_or(limit).min(limit).into();
        }
        Ok(e)
    }
}

fn declaration(row: &Value, mut public: Value) -> Value {
    public.as_object_mut().unwrap().remove("displayName");
    for (key, field) in [
        ("maxContextWindow", "max_context_window"),
        ("effectivePercent", "effective_context_window_percent"),
        ("compact", "auto_compact_token_limit"),
    ] {
        if let Some(n) = row[field].as_u64() {
            public[key] = n.into();
        }
    }
    if let Some(b) = row["supports_search_tool"].as_bool() {
        public["search"] = b.into();
    }
    if let Some(p) = row.get("apply_patch_tool_type") {
        public["patch"] = (p == "freeform").into();
    }
    public
}

fn profile(id: &str, snap: &Snapshot, policy: &Policy, evidence: &Value) -> Value {
    let applied = policy.apply(&snap.declared);
    let stale = applied.is_err();
    let mut e = applied.unwrap_or_else(|_| Policy::default().apply(&snap.declared).unwrap());
    let grok = snap.provider == "xai";
    let baseline = snap.provider == "openai" && GPT.contains(&snap.model.as_str());
    let proof = &evidence["models"][&snap.model];
    let tested = grok
        && snap.access == "oauth"
        && evidence["provider"] == snap.provider
        && evidence["access"] == snap.access
        && evidence["protocol"] == PROTOCOL
        && proof["chat"] == true
        && proof["functions"] == true
        && proof["patch"] == true
        && proof["namespace"] == true
        && proof["search"] == true
        && proof["history"] == true
        && proof["remote"] == true
        && proof["import"] == true;
    if tested {
        e["functions"] = true.into();
        e["namespace"] = true.into();
    }
    let verified = tested && e["search"] == true && e["patch"] == true && !stale;
    let status = if baseline {
        "baseline"
    } else if verified {
        "verified"
    } else if tested {
        "partial"
    } else {
        "unverified"
    };
    let mut notices = vec![];
    if stale {
        notices.push("覆盖值已超出当前声明，已恢复自动。")
    }
    if grok {
        notices.push(LIMIT);
        if e["patch"] != true {
            notices.push("当前目录未启用专用补丁。")
        }
        if e["search"] != true {
            notices.push("当前目录未启用工具搜索。")
        }
        if snap.access != "oauth" {
            notices.push("这类接入方式未完成编程验证。")
        }
    }
    if !baseline && !verified {
        notices.push("需手动勾选，编程工具可能受限。")
    }
    json!({"id":id,"model":snap.model,"provider":snap.provider,"access":snap.access,"protocol":PROTOCOL,
        "declared":snap.declared,"observed":snap.observed,"override":policy,"effective":e,"stale":stale,
        "status":status,"autoImport":baseline||verified,"notices":notices,
        "tested":if tested{proof.clone()}else{Value::Null},
        "testedAt":if tested{evidence["testedAt"].clone()}else{Value::Null}})
}

pub async fn admin(store: &impl PolicyStore) -> Result<Value, PluginFault> {
    let catalog = store
        .get::<Registry>(NS, "catalog")
        .await?
        .unwrap_or_default();
    let rules = store.get::<Rules>(NS, "rules").await?.unwrap_or_default();
    let lines = store.get::<EdgeLineRegistry>("lines", "registry").await?;
    let evidence: Value = serde_json::from_str(EVIDENCE).unwrap();
    let mut profiles = vec![];
    let mut routes = vec![("", "免费主站")];
    if let Some(registry) = &lines {
        routes.extend(
            registry
                .lines
                .iter()
                .map(|(k, v)| (k.as_str(), v.display_name.as_str())),
        );
    }
    for (line, name) in routes {
        for (id, snap) in &catalog.entries {
            let empty = Policy::default();
            let policy = rules
                .lines
                .get(line)
                .and_then(|m| m.get(id))
                .unwrap_or(&empty);
            let mut p = profile(id, snap, policy, &evidence);
            p["line"] = line.into();
            p["lineName"] = name.into();
            profiles.push(p);
        }
    }
    Ok(json!({"version":rules.version,"profiles":profiles}))
}

pub async fn update(
    store: &impl PolicyStore,
    id: &str,
    value: Value,
    version: u64,
) -> Result<Value, PluginFault> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Edit {
        line: String,
        policy: Policy,
    }
    let edit: Edit = serde_json::from_value(value).map_err(|_| invalid("能力覆盖字段无效"))?;
    let (rules, rev) = store.read::<Rules>(NS, "rules").await?;
    let mut rules = rules.unwrap_or_default();
    if version != rules.version {
        return Err(PluginFault::new(ErrorCode::Conflict, "请先刷新能力配置"));
    }
    if !edit.line.is_empty()
        && !store
            .get::<EdgeLineRegistry>("lines", "registry")
            .await?
            .is_some_and(|r| r.lines.contains_key(&edit.line))
    {
        return Err(invalid("线路未登记"));
    }
    let catalog = store
        .get::<Registry>(NS, "catalog")
        .await?
        .unwrap_or_default();
    let snap = catalog
        .entries
        .get(id)
        .ok_or_else(|| invalid("请先同步目录"))?;
    if snap.provider != "xai" || !MODELS.contains(&snap.model.as_str()) {
        return Err(invalid("当前只开放四个 Grok 的覆盖设置"));
    }
    edit.policy.apply(&snap.declared)?;
    let group = rules.lines.entry(edit.line).or_default();
    if edit.policy == Policy::default() {
        group.remove(id);
    } else {
        group.insert(id.into(), edit.policy);
    }
    rules.version += 1;
    store.save(NS, "rules", &rules, rev).await?;
    Ok(json!({"version":rules.version}))
}

// Only store a bounded allowlist of public declarations, never the member's
// model list, account ids, base instructions or any prompt content.
async fn observe(
    store: &impl PolicyStore,
    snapshots: BTreeMap<String, Snapshot>,
    now: i64,
) -> Result<(), PluginFault> {
    if snapshots.is_empty() {
        return Ok(());
    }
    let (current, rev) = store.read::<Registry>(NS, "catalog").await?;
    let mut current = current.unwrap_or_default();
    let mut changed = false;
    for (id, snap) in snapshots {
        if current
            .entries
            .get(&id)
            .is_none_or(|v| v.declared != snap.declared || now - v.observed >= 86_400_000)
        {
            current.entries.insert(id, snap);
            changed = true;
        }
    }
    if changed {
        store.save(NS, "catalog", &current, rev).await?;
    }
    Ok(())
}

pub(super) async fn access(
    host: &HostClient,
    member: &MemberPolicy,
) -> Result<BTreeMap<String, String>, u16> {
    let mut ids = BTreeMap::<String, BTreeSet<String>>::new();
    for share in member.effective_allocations() {
        let Some(pool) = host
            .get::<Pool>("pools", &share.pool_id)
            .await
            .map_err(|_| 503u16)?
        else {
            continue;
        };
        ids.entry(pool.provider_id)
            .or_default()
            .extend(pool.account_epochs.into_keys());
    }
    let mut access = BTreeMap::new();
    for (provider, allowed) in ids {
        if !matches!(provider.as_str(), "openai" | "xai") {
            continue;
        }
        let mut cursor = None;
        let mut kinds = BTreeSet::new();
        loop {
            let req = AuthListRequest {
                provider_id: Some(provider.clone()),
                cursor,
                limit: 100,
            };
            let reply = host
                .call(AUTH_LIST, json!({}), serde_json::to_vec(&req).unwrap())
                .await
                .map_err(|_| 503u16)?;
            let page: AuthListResult =
                serde_json::from_slice(&reply.payload).map_err(|_| 503u16)?;
            for a in page.accounts {
                if a.provider_id == provider && a.enabled && allowed.contains(&a.account_id) {
                    kinds.insert(match a.authentication_kind.as_str() {
                        "oauth" => "oauth",
                        "api_key" => "api_key",
                        _ => "unknown",
                    });
                }
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        let mode = if kinds.len() > 1 {
            "mixed"
        } else {
            kinds.first().copied().unwrap_or("unknown")
        };
        access.insert(provider, mode.into());
    }
    Ok(access)
}

fn provider(model: &str) -> &'static str {
    if MODELS.contains(&model) {
        "xai"
    } else if GPT.contains(&model) {
        "openai"
    } else {
        "unknown"
    }
}

fn apply_to_row(row: &mut Value, profile: &Value) {
    let e = &profile["effective"];
    if profile["provider"] != "xai" {
        return;
    }
    if profile["stale"] != true {
        for (field, key) in [
            ("context_window", "contextWindow"),
            ("max_context_window", "maxContextWindow"),
            ("auto_compact_token_limit", "compact"),
            ("default_reasoning_level", "defaultReasoningLevel"),
        ] {
            let setting = if key == "defaultReasoningLevel" {
                "effort"
            } else {
                key
            };
            if !profile["override"][setting].is_null()
                || (key == "compact" && !profile["override"]["contextWindow"].is_null())
            {
                row[field] = e[key].clone();
            }
        }
        if e["patch"] == false {
            row["apply_patch_tool_type"] = Value::Null;
        }
        if e["search"] == false {
            row["supports_search_tool"] = false.into();
        }
    }
    let desc = row["description"].as_str().unwrap_or_default();
    row["description"] = format!(
        "{desc} {}",
        profile["notices"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" ")
    )
    .trim()
    .into();
}

async fn compose(
    store: &impl PolicyStore,
    rows: &mut Vec<Value>,
    line: &str,
    access: &BTreeMap<String, String>,
) -> Result<Value, u16> {
    let rules = store
        .get::<Rules>(NS, "rules")
        .await
        .map_err(|_| 503u16)?
        .unwrap_or_default();
    let now = now_ms();
    let mut seen = BTreeMap::new();
    let mut info = json!({});
    let evidence: Value = serde_json::from_str(EVIDENCE).unwrap();
    rows.retain(|row| {
        let model = row["slug"].as_str().unwrap_or_default();
        let p = provider(model);
        p == "unknown" || access.contains_key(p)
    });
    for public in cc_switch_models(rows) {
        let model = public["model"].as_str().unwrap().to_string();
        let Some(row) = rows.iter_mut().find(|r| {
            r["slug"] == model && r["visibility"] == "list" && r["supported_in_api"] == true
        }) else {
            continue;
        };
        let p = provider(&model);
        let mode = access.get(p).map(String::as_str).unwrap_or("unknown");
        let id = format!("{p}/{mode}/{PROTOCOL}/{model}");
        let snap = Snapshot {
            provider: p.into(),
            model: model.clone(),
            access: mode.into(),
            observed: now,
            declared: declaration(row, public),
        };
        let empty = Policy::default();
        let policy = rules
            .lines
            .get(line)
            .and_then(|m| m.get(&id))
            .unwrap_or(&empty);
        let mut profile = profile(&id, &snap, policy, &evidence);
        apply_to_row(row, &profile);
        if p != "unknown" {
            seen.insert(id, snap);
        }
        for key in ["id", "override", "declared", "observed", "stale"] {
            profile.as_object_mut().unwrap().remove(key);
        }
        info[&model] = profile;
    }
    // A concurrent reader winning the snapshot CAS cannot alter this request.
    if let Err(e) = observe(store, seen, now).await
        && e.code != ErrorCode::Conflict
    {
        return Err(503);
    }
    Ok(info)
}

pub(super) async fn member_line(
    host: &HostClient,
    member: &MemberPolicy,
    line: &str,
) -> Result<Option<String>, u16> {
    let registry = host
        .get::<EdgeLineRegistry>("lines", "registry")
        .await
        .map_err(|_| 503u16)?;
    if line.is_empty() {
        return Ok(registry.and_then(|r| r.free_base_url));
    }
    let registry = registry.ok_or(403u16)?;
    if !registry.permits(member, line, now_ms()) {
        return Err(403);
    }
    Ok(registry.lines[line].public_base_url.clone())
}

pub(super) async fn catalog(
    host: &HostClient,
    upstream: &mut HttpResponse,
    member: &MemberPolicy,
    line: &str,
) -> Result<(Value, Value), u16> {
    let mut bytes = vec![];
    while let Some(frame) = upstream.body.read().await.map_err(|_| 503u16)? {
        if let HttpFrame::Data(chunk) = frame {
            if bytes.len() + chunk.len() > 4 * 1024 * 1024 {
                let _ = upstream.body.close().await;
                return Err(503);
            }
            bytes.extend(chunk);
        }
    }
    let mut catalog: Value = serde_json::from_slice(&bytes).map_err(|_| 503u16)?;
    let rows = catalog["models"].as_array_mut().ok_or(503u16)?;
    let access = access(host, member).await?;
    let info = compose(host, rows, line, &access).await?;
    Ok((catalog, info))
}

fn parse_selection(query: &str) -> Result<Option<BTreeSet<String>>, u16> {
    let mut matches = query
        .split('&')
        .filter_map(|p| p.strip_prefix("carpool_models="));
    let Some(list) = matches.next() else {
        return Ok(None);
    };
    if matches.next().is_some() || list.len() > 4096 {
        return Err(400);
    }
    let mut selected = BTreeSet::new();
    for id in list.split(',') {
        if id.is_empty()
            || id.len() > 128
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
        {
            return Err(400);
        }
        selected.insert(id.into());
    }
    Ok(Some(selected))
}

pub async fn remote(mut call: HttpCall, line: &str) -> Result<HttpResponse, u16> {
    let query = call
        .request
        .uri
        .split_once('?')
        .map(|(_, q)| q)
        .unwrap_or_default();
    let selection = parse_selection(query)?;
    let auth = bearer(&call.request.headers)?;
    let client = call
        .host
        .verify_client(VerifyClientRequest {
            authorization: auth.into(),
        })
        .await
        .map_err(|_| 401u16)?;
    let member = call
        .host
        .get::<MemberPolicy>("members", &client.client_key_id)
        .await
        .map_err(|_| 503u16)?
        .filter(|m| m.enabled)
        .ok_or(403u16)?;
    if !line.is_empty() {
        member_line(&call.host, &member, line).await?;
    }
    let query = query
        .split('&')
        .filter(|p| !p.starts_with("carpool_models="))
        .collect::<Vec<_>>()
        .join("&");
    call.request.uri = format!("/v1/models?{query}");
    call.request.headers.retain(|h| {
        !["accept-encoding", "if-none-match", "if-modified-since"]
            .iter()
            .any(|k| h.name.eq_ignore_ascii_case(k))
    });
    let mut response = call.next.run(call.request).await.map_err(|_| 503u16)?;
    if response.status != 200 {
        return Ok(response);
    }
    let (mut value, info) = catalog(&call.host, &mut response, &member, line).await?;
    if let Some(selected) = selection {
        value["models"].as_array_mut().unwrap().retain(|r| {
            r["slug"]
                .as_str()
                .is_some_and(|id| selected.contains(id) && info.get(id).is_some())
                && r["visibility"] == "list"
                && r["supported_in_api"] == true
        });
    }
    response.headers.retain(|h| {
        ![
            "content-length",
            "content-encoding",
            "etag",
            "cache-control",
            "last-modified",
        ]
        .iter()
        .any(|k| h.name.eq_ignore_ascii_case(k))
    });
    response.headers.push(MiddlewareHeader {
        name: "Cache-Control".into(),
        value: b"private, no-store".to_vec(),
    });
    response.body = HttpBody::from_bytes(value.to_string().into_bytes());
    Ok(response)
}

pub fn line(headers: &[MiddlewareHeader], name: &str) -> Result<String, u16> {
    header(headers, name)
        .map_err(|_| 403u16)
        .map(|raw| raw.unwrap_or_default().into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::MemoryStore;

    fn rows() -> Vec<Value> {
        MODELS.iter().chain(["gpt-6.2-sol","grok-future"].iter()).map(|model|json!({
            "slug":model,"visibility":"list","supported_in_api":true,"context_window":256000,
            "max_context_window":500000,"effective_context_window_percent":95,"apply_patch_tool_type":"freeform",
            "supports_search_tool":true,"supports_parallel_tool_calls":false,"input_modalities":["text"],
            "base_instructions":"private","supported_reasoning_levels":[{"effort":"high"},{"effort":"low"}],"default_reasoning_level":"high"
        })).collect()
    }
    fn oauth() -> BTreeMap<String, String> {
        BTreeMap::from([
            ("xai".into(), "oauth".into()),
            ("openai".into(), "oauth".into()),
        ])
    }

    #[tokio::test]
    async fn restricted_catalog_and_access_modes_are_never_upgraded_by_snapshot() {
        let db = MemoryStore::default();
        let mut values = rows();
        let original = values[4].clone();
        let info = compose(&db, &mut values, "", &oauth()).await.unwrap();
        assert_eq!(values[4], original);
        assert_eq!(info["gpt-6.2-sol"]["status"], "baseline");
        assert_eq!(info["grok-future"]["autoImport"], false);
        assert!(!info.to_string().contains("private"));
        for id in MODELS {
            assert_eq!(info[id]["status"], "verified");
            let caps = &info[id]["effective"];
            assert_eq!(caps["maxContextWindow"], 500000);
            assert_eq!(caps["effectiveWindow"], 243200);
            assert_eq!(caps["compact"], 230400);
            assert_eq!(caps["supportsParallelToolCalls"], false);
            assert_eq!(info[id]["tested"]["parallel"], true);
        }
        let mut scoped = rows();
        let restricted = compose(
            &db,
            &mut scoped,
            "",
            &BTreeMap::from([("xai".into(), "api_key".into())]),
        )
        .await
        .unwrap();
        assert!(restricted.get("gpt-6.2-sol").is_none());
        assert_eq!(restricted["grok-4.5"]["autoImport"], false);
        let mut only = vec![original];
        let info = compose(&db, &mut only, "", &oauth()).await.unwrap();
        assert_eq!(info.as_object().unwrap().len(), 1);
        assert!(!admin(&db).await.unwrap().to_string().contains("private"));
    }

    #[tokio::test]
    async fn line_override_validation_reset_and_upstream_drift() {
        let db = MemoryStore::default();
        db.save("lines","registry",&json!({"version":1,"lines":{"edge":{"id":"edge","display_name":"test","enabled":true,"maintenance":false}}}),None).await.unwrap();
        let mut values = rows();
        compose(&db, &mut values, "", &oauth()).await.unwrap();
        let id = "xai/oauth/codex-responses/grok-4.5";
        let edit = |v: Value| json!({"line":"edge","policy":v});
        for bad in [
            json!({"contextWindow":300000}),
            json!({"maxContextWindow":1}),
            json!({"compact":250000}),
            json!({"patch":true}),
            json!({"effort":"ultra"}),
            json!({"verified":true}),
        ] {
            assert!(update(&db, id, edit(bad), 0).await.is_err());
        }
        assert!(
            update(
                &db,
                "openai/oauth/codex-responses/gpt-6.2-sol",
                edit(json!({})),
                0
            )
            .await
            .is_err()
        );
        let set = edit(
            json!({"contextWindow":200000,"maxContextWindow":300000,"effort":"low","search":false}),
        );
        update(&db, id, set.clone(), 0).await.unwrap();
        assert_eq!(
            update(&db, id, set, 0).await.unwrap_err().code,
            ErrorCode::Conflict
        );
        let mut edge = rows();
        let info = compose(&db, &mut edge, "edge", &oauth()).await.unwrap();
        assert_eq!(edge[0]["context_window"], 200000);
        assert_eq!(edge[0]["max_context_window"], 300000);
        assert_eq!(edge[0]["auto_compact_token_limit"], 180000);
        assert_eq!(edge[0]["default_reasoning_level"], "low");
        assert_eq!(edge[0]["supports_search_tool"], false);
        assert_eq!(edge[1]["supports_search_tool"], true);
        assert_eq!(info[MODELS[0]]["status"], "partial");
        assert_eq!(info[MODELS[0]]["autoImport"], false);
        assert_eq!(cc_switch_models(&edge)[0]["defaultReasoningLevel"], "low");
        let mut main = rows();
        compose(&db, &mut main, "", &oauth()).await.unwrap();
        assert_eq!(main[0]["context_window"], 256000);
        let mut changed = rows();
        changed[0]["context_window"] = json!(160000);
        compose(&db, &mut changed, "edge", &oauth()).await.unwrap();
        assert_eq!(changed[0]["context_window"], 160000);
        assert!(
            admin(&db).await.unwrap()["profiles"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["stale"] == true && p["line"] == "edge")
        );
        update(&db, id, edit(json!({})), 1).await.unwrap();
        let mut restored = rows();
        compose(&db, &mut restored, "edge", &oauth()).await.unwrap();
        assert_eq!(restored, main);
    }

    #[test]
    fn reject_ambiguous_selection() {
        for q in [
            "carpool_models=",
            "carpool_models=one&carpool_models=two",
            "carpool_models=a,,b",
            "carpool_models=a%00",
        ] {
            assert!(parse_selection(q).is_err());
        }
    }
}
