use super::{header, http::bearer, management, now_ms};
use crate::{
    domain::{Config, EdgeLineRegistry, FastMode, MemberPolicy, MeteringMode, PolicyStore, Pool},
    ledger::View,
};
use gateway_plugin_sdk::{
    ErrorCode,
    call::{
        data::{ClientKeyFactsQuery, VerifyClientRequest},
        middleware::MiddlewareHeader,
    },
    client::{HostClient, HttpBody, HttpCall, HttpResponse},
};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Sha256;
use std::{collections::BTreeMap, io::Read, sync::Mutex};

const NAME: &str = "cpr_carpool_session";
const LIFE: i64 = 900;
type Signer = Hmac<Sha256>;
#[derive(Default)]
pub struct Logins(Mutex<BTreeMap<String, (i64, u8)>>);

impl Logins {
    fn allow(&self, source: &str, now: i64) -> bool {
        let mut counts = self.0.lock().unwrap();
        counts.retain(|_, (end, _)| *end > now);
        let (_, n) = counts.entry(source.to_string()).or_insert((now + 60, 0));
        if *n >= 5 {
            return false;
        }
        *n += 1;
        true
    }
}
fn response(status: u16, mime: &str, bytes: &[u8]) -> HttpResponse {
    let mut r = HttpResponse::new(status, HttpBody::from_bytes(bytes.to_vec()));
    for (name, value) in [("content-type", mime), ("cache-control", "no-store")] {
        r.headers.push(MiddlewareHeader {
            name: name.into(),
            value: value.as_bytes().to_vec(),
        });
    }
    r
}
fn cookie(value: &str, age: i64) -> HttpResponse {
    let mut r = HttpResponse::new(204, HttpBody::empty());
    r.headers.push(MiddlewareHeader {
        name: "set-cookie".into(),
        value: format!(
            "{NAME}={value}; Path=/carpool-usage; Max-Age={age}; HttpOnly; Secure; SameSite=Lax"
        )
        .into_bytes(),
    });
    r
}
fn sign(id: &str, key: &str, now: i64) -> String {
    let msg = format!("{}.{}", hex::encode(id), now + LIFE);
    let mut mac = Signer::new_from_slice(key.as_bytes()).unwrap();
    mac.update(msg.as_bytes());
    format!("{msg}.{}", hex::encode(mac.finalize().into_bytes()))
}
fn verify(cookies: &str, key: &str, now: i64) -> Option<String> {
    let raw = cookies
        .split(';')
        .filter_map(|p| p.trim().split_once('='))
        .find(|(name, _)| *name == NAME)?
        .1;
    let (msg, sig) = raw.rsplit_once('.')?;
    let mut mac = Signer::new_from_slice(key.as_bytes()).ok()?;
    mac.update(msg.as_bytes());
    mac.verify_slice(&hex::decode(sig).ok()?).ok()?;
    let (id, expiry) = msg.split_once('.')?;
    if now >= expiry.parse::<i64>().ok()? {
        return None;
    }
    String::from_utf8(hex::decode(id).ok()?).ok()
}

#[derive(Deserialize)]
struct Snapshot {
    version: u32,
    updated: i64,
    unit: i64,
    people: BTreeMap<String, Vec<Budget>>,
}
#[derive(Serialize, Deserialize)]
struct Budget {
    label: String,
    end: i64,
    state: String,
    limit: i64,
    balance: Option<i64>,
    used: Option<i64>,
    alerts: Option<Vec<String>>,
}

fn projection(path: &str, subject: &str, now: i64) -> Result<Option<Value>, u16> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(503),
    };
    if !meta.is_file() || meta.len() > 1 << 20 {
        return Err(503);
    }
    let mut bytes = vec![];
    std::fs::File::open(path)
        .map_err(|_| 503u16)?
        .take((1 << 20) + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| 503u16)?;
    if bytes.len() > 1 << 20 {
        return Err(503);
    }
    let mut snap: Snapshot = serde_json::from_slice(&bytes).map_err(|_| 503u16)?;
    if snap.version != 1
        || !(1..=1_000_000_000).contains(&snap.unit)
        || !(now - 150..=now + 30).contains(&snap.updated)
    {
        return Err(503);
    }
    let Some(mut rows) = snap.people.remove(subject) else {
        return Ok(None);
    };
    if rows.len() > 24 {
        return Err(503);
    }
    for row in &mut rows {
        if row.label.is_empty()
            || row.label.len() > 160
            || row.limit <= 0
            || !(0..=253402300799).contains(&row.end)
        {
            return Err(503);
        }
        match row.state.as_str() {
            "active" | "paused" | "exhausted" if row.balance.is_some() => {}
            "pending" | "review" | "unavailable" | "expired" | "stale" => {
                row.balance = None;
                row.used = None;
                row.alerts = None;
            }
            _ => return Err(503),
        }
    }
    rows.retain(|r| {
        (r.end == 0 || r.end > now) && !matches!(r.state.as_str(), "expired" | "stale")
    });
    Ok((!rows.is_empty()).then(|| json!({"unit":snap.unit,"rows":rows})))
}

async fn receipt(
    host: &HostClient,
    config: &Config,
    id: &str,
    member: MemberPolicy,
    now: i64,
) -> Result<Value, u16> {
    let mut providers = BTreeMap::<String, Vec<Value>>::new();
    let mut facts = None;
    let last_reconcile = host
        .get::<Value>("ledgers", "scan")
        .await
        .map_err(|_| 503u16)?
        .and_then(|v| v["reconciled_at"].as_i64());
    let is_owner = member.effective_is_owner();
    for allocation in member.effective_allocations() {
        let pool_id = &allocation.pool_id;
        let pool = host
            .get::<Pool>("pools", pool_id)
            .await
            .map_err(|_| 503u16)?
            .ok_or(503u16)?;
        let (view, _) = View::for_pool(host, id, &pool, is_owner, now)
            .await
            .map_err(|_| 503u16)?;
        let balance = view
            .balance(host, pool_id, &pool, allocation.share_percent)
            .await
            .map_err(|_| 503u16)?;
        if pool.display_name.trim().is_empty() && facts.is_none() {
            facts = Some(management::accounts(host).await.map_err(|_| 503u16)?);
        }
        let mut reset = None;
        let mut weekly_used = Vec::new();
        for account in pool.account_epochs.keys() {
            let quota = management::weekly(host, account).await;
            if matches!(pool.metering_mode, MeteringMode::QuotaPercent) {
                weekly_used.push(quota.as_ref().and_then(|(w, _)| {
                    w.used_percent.filter(|p| {
                        (0.0..=100.0).contains(p) && w.reset_at_ms.is_none_or(|at| at > now)
                    })
                }));
            }
            if let Some((window, _)) = quota {
                reset = reset
                    .into_iter()
                    .chain(window.reset_at_ms.filter(|t| *t > now))
                    .min();
            }
        }
        let mut row = management::balance_fields(&balance);
        row["weekly_used_percent"] = json!(weekly_used);
        row["held_usd"] = json!(balance.held_usd);
        row["ledger_stale"] = json!(
            balance.allocated_usd.is_some() && last_reconcile.is_none_or(|t| t < now - 300_000)
        );
        row["pool_name"] = json!(management::pool_name(
            &pool,
            facts.as_deref().unwrap_or_default()
        ));
        row["metering_mode"] = json!(pool.metering_mode);
        row["reset_at_ms"] = json!(reset);
        providers.entry(pool.provider_id).or_default().push(row);
    }
    let mut lines = json!({});
    let mut free_base_url = None;
    if let Some(registry) = host
        .get::<EdgeLineRegistry>("lines", "registry")
        .await
        .map_err(|_| 503u16)?
    {
        for (id, g) in &member.line_grants {
            if registry.permits(&member, id, now) {
                lines[id] = json!({"name":registry.lines[id].display_name,"expires_at_ms":g.expires_at_ms,"public_base_url":registry.lines[id].public_base_url});
            }
        }
        free_base_url = registry.free_base_url;
    }
    let fast = &member.fast_policy;
    let mut data = json!({"display_name":member.display_name,"providers":providers,
        "free_base_url":free_base_url,"lines":lines,"fast":fast.effective(now),
        "fast_policy":{"allowed":fast.allowed,"mode":fast.mode,"until_ms":fast.until_ms,"effective":fast.effective(now)}
    });
    if let (Some(path), Some(subject)) = (
        &config.optional_new_api_budget_view_path,
        &member.budget_subject,
    ) && !path.is_empty()
        && !subject.is_empty()
    {
        match projection(path, subject, now / 1000) {
            Ok(Some(b)) => data["new_api"] = b,
            Ok(None) => {}
            Err(_) => data["budget_error"] = json!("独立预算暂不可用"),
        }
    }
    Ok(data)
}

// 宿主 models.list 只给 ID，无法区分隐藏项。限定为当前会话本人的 Key 和固定的目录路径。
pub(super) async fn import_data(
    mut call: HttpCall,
    config: &Config,
    native: bool,
) -> Result<HttpResponse, u16> {
    let secret = config
        .session_cookie_secret
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or(503u16)?;
    let cookie = header(&call.request.headers, "cookie")
        .ok()
        .flatten()
        .ok_or(401u16)?;
    let id = verify(cookie, secret, now_ms() / 1000).ok_or(401u16)?;
    let auth = bearer(&call.request.headers)?;
    let client = call
        .host
        .verify_client(VerifyClientRequest {
            authorization: auth.into(),
        })
        .await
        .map_err(|_| 401u16)?;
    if client.client_key_id != id {
        return Err(403);
    }
    let member = call
        .host
        .get::<MemberPolicy>("members", &id)
        .await
        .map_err(|_| 503u16)?
        .filter(|m| m.enabled)
        .ok_or(403u16)?;
    let line = super::capabilities::line(&call.request.headers, "x-carpool-line")?;
    let url = super::capabilities::member_line(&call.host, &member, &line).await?;
    if native {
        if !super::capabilities::access(&call.host, &member)
            .await?
            .contains_key("xai")
        {
            return Err(403);
        }
        return Ok(response(
            200,
            "application/json",
            json!({"public_base_url":url}).to_string().as_bytes(),
        ));
    }
    // 按目标 Codex app-server 版本查询。启用 requireCodexClient 时，普通请求可能只返回其他厂商的模型。
    const CODEX_VERSION: &str = "0.180.0";
    call.request.uri = format!("/v1/models?client_version={CODEX_VERSION}");
    call.request
        .headers
        .retain(|h| h.name.eq_ignore_ascii_case("authorization"));
    call.request.headers.push(MiddlewareHeader {
        name: "user-agent".into(),
        value: format!("codex-app-server/{CODEX_VERSION} (cpr-carpool-plus; model catalog export)")
            .into_bytes(),
    });
    call.request.body = HttpBody::empty();
    let mut upstream = call.next.run(call.request).await.map_err(|_| 503u16)?;
    if upstream.status != 200 {
        let _ = upstream.body.close().await;
        return Err(503);
    }
    let (catalog, info) =
        super::capabilities::catalog(&call.host, &mut upstream, &member, &line).await?;
    let rows = catalog["models"].as_array().ok_or(503u16)?;
    let data = json!({"models": cc_switch_models(rows),"capabilities":info,"public_base_url":url});
    Ok(response(
        200,
        "application/json",
        data.to_string().as_bytes(),
    ))
}

// 只投影 CC Switch 深链允许的字段，避免把模型提示词或宿主私有数据带到浏览器。
pub(super) fn cc_switch_models(rows: &[Value]) -> Vec<Value> {
    let mut seen = std::collections::BTreeSet::new();
    let mut models = Vec::new();
    for row in rows {
        if row["visibility"] != "list" || row["supported_in_api"] != true {
            continue;
        }
        let Some(slug) = row["slug"].as_str().map(str::trim).filter(|v| {
            !v.is_empty()
                && v.len() <= 128
                && !v.starts_with("ccs-")
                && !v.chars().any(char::is_control)
        }) else {
            continue;
        };
        if !seen.insert(slug) {
            continue;
        }
        let mut item = json!({"model":slug});
        if let Some(name) = row["display_name"].as_str().map(str::trim).filter(|n| {
            !n.is_empty() && *n != slug && n.len() <= 160 && !n.chars().any(char::is_control)
        }) {
            item["displayName"] = json!(name);
        }
        let levels: Vec<_> = row["supported_reasoning_levels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| r["effort"].as_str())
            .filter(|v| {
                matches!(
                    *v,
                    "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra"
                )
            })
            .collect();
        if !levels.is_empty() {
            item["reasoningLevels"] = json!(levels);
            if let Some(default) = row["default_reasoning_level"]
                .as_str()
                .filter(|v| levels.contains(v))
            {
                item["defaultReasoningLevel"] = json!(default);
            }
        }
        if let Some(size) = row["context_window"].as_u64().filter(|n| *n > 0) {
            item["contextWindow"] = json!(size);
        }
        if let Some(parallel) = row["supports_parallel_tool_calls"].as_bool() {
            item["supportsParallelToolCalls"] = json!(parallel);
        }
        let inputs: Vec<_> = row["input_modalities"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|v| matches!(*v, "text" | "image" | "audio"))
            .collect();
        if !inputs.is_empty() {
            item["inputModalities"] = json!(inputs);
        }
        models.push(item);
    }
    models
}

pub async fn handle(
    host: &HostClient,
    config: &Config,
    limits: &Logins,
    method: &str,
    (path, query): (&str, &str),
    headers: &[MiddlewareHeader],
    source: Option<&str>,
) -> Result<HttpResponse, u16> {
    let get = |name| header(headers, name).map_err(|_| 401u16)?.ok_or(401u16);
    let now = now_ms();
    match (method, path) {
        ("GET", "/carpool-usage" | "/carpool-usage/") => {
            return Ok(response(
                200,
                "text/html; charset=utf-8",
                include_bytes!("../../web/portal/index.html"),
            ));
        }
        ("GET", "/carpool-usage/app.css") => {
            return Ok(response(
                200,
                "text/css",
                include_bytes!("../../web/portal/app.css"),
            ));
        }
        ("GET", "/carpool-usage/app.js") => {
            return Ok(response(
                200,
                "text/javascript",
                include_bytes!("../../web/portal/app.js"),
            ));
        }
        ("GET", "/carpool-usage/history.js") => {
            return Ok(response(
                200,
                "text/javascript",
                include_bytes!("../../web/portal/history.js"),
            ));
        }
        ("POST", "/carpool-usage/api/logout" | "/carpool-usage/api/fast") => {
            let host = get("host").map_err(|_| 403u16)?;
            if get("origin").map_err(|_| 403u16)? != format!("https://{host}")
                || get("sec-fetch-site").map_err(|_| 403u16)? != "same-origin"
            {
                return Err(403);
            }
            if path == "/carpool-usage/api/logout" {
                return Ok(cookie("", 0));
            }
        }
        ("POST", "/carpool-usage/api/login")
        | (
            "GET",
            "/carpool-usage/api/me"
            | "/carpool-usage/api/stats"
            | "/carpool-usage/api/ledger"
            | "/carpool-usage/api/heatmap"
            | "/carpool-usage/api/records",
        ) => {}
        _ => return Err(404),
    }
    let key = config
        .session_cookie_secret
        .as_deref()
        .filter(|k| !k.is_empty())
        .ok_or(503u16)?;
    let login = path == "/carpool-usage/api/login";
    let id = if login {
        if !limits.allow(source.ok_or(403u16)?, now / 1000) {
            return Err(429);
        }
        host.verify_client(VerifyClientRequest {
            authorization: bearer(headers)?.into(),
        })
        .await
        .map_err(|_| 401u16)?
        .client_key_id
    } else {
        let id = verify(get("cookie")?, key, now / 1000).ok_or(401u16)?;
        match host
            .key_facts(ClientKeyFactsQuery {
                client_key_id: id.clone(),
            })
            .await
        {
            // 宿主 map_admin_error 将 NotFound 映射为 Rejected。
            Err(e) if e.code == ErrorCode::Rejected => return Err(401),
            Err(_) => return Err(503),
            Ok(facts) if !facts.enabled => return Err(401),
            Ok(_) => id,
        }
    };
    let mut member = host
        .get::<MemberPolicy>("members", &id)
        .await
        .map_err(|_| 503u16)?
        .filter(|m| m.enabled)
        .ok_or(403u16)?;
    if login {
        return Ok(cookie(&sign(&id, key, now / 1000), LIFE));
    }
    if path == "/carpool-usage/api/fast" {
        member.normalize();
        let fast = &mut member.fast_policy;
        if fast.validate().is_err()
            || !fast.allowed
            || matches!(fast.mode, FastMode::Disabled | FastMode::Enabled)
        {
            return Err(403);
        }
        let minutes: Option<i64> = match query {
            "mode=default" => None,
            "mode=timed&minutes=30" | "minutes=30&mode=timed" => Some(30),
            "mode=timed&minutes=60" | "minutes=60&mode=timed" => Some(60),
            "mode=timed&minutes=120" | "minutes=120&mode=timed" => Some(120),
            _ => return Err(400),
        };
        fast.mode = if minutes.is_some() {
            FastMode::Timed
        } else {
            FastMode::Default
        };
        fast.until_ms = minutes.map(|m| now + m * 60_000);
        management::write(
            host,
            "portal_fast",
            management::Edit {
                id: id.clone(),
                version: member.version,
                value: json!(member),
            },
            now,
        )
        .await
        .map_err(|e| {
            if e.code == ErrorCode::Conflict {
                409u16
            } else {
                503u16
            }
        })?;
    }
    let body = match path {
        "/carpool-usage/api/me" | "/carpool-usage/api/fast" => {
            receipt(host, config, &id, member, now).await?
        }
        endpoint => super::portal_history::handle(host, &id, endpoint, query, now).await?,
    };
    Ok(response(
        200,
        "application/json",
        body.to_string().as_bytes(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_records_without_names_and_urls() {
        let pool: Pool = serde_json::from_value(json!({
            "provider_id":"p","account_epochs":{},"metering_mode":"quota_percent",
            "pool_topology":"single_carpool","allow_backup_lend":false,
            "default_account_prior_usd":100,"version":1
        }))
        .unwrap();
        assert!(pool.display_name.is_empty());
        let registry: EdgeLineRegistry = serde_json::from_value(json!({
            "lines":{"line":{"id":"line","display_name":"测试","enabled":true,"maintenance":false}},
            "version":1
        }))
        .unwrap();
        assert_eq!(registry.free_base_url, None);
        assert_eq!(registry.lines["line"].public_base_url, None);
    }

    #[test]
    fn cookie_expires_and_projection_is_isolated() {
        let token = format!("{NAME}={}", sign("member", "test", 1));
        assert_eq!(verify(&token, "test", 900).as_deref(), Some("member"));
        assert!(verify(&token, "test", 901).is_none());
        let file = std::env::temp_dir().join(format!("budget-test-{}.json", std::process::id()));
        let mut f = std::fs::File::create_new(&file).unwrap();
        serde_json::to_writer(&mut f,&json!({"version":1,"updated":1000,"unit":1000,"people":{
            "subject":[{"label":"active","end":1200,"limit":400,"balance":250,"state":"active"},{"label":"past","end":1050,"limit":30,"balance":10,"state":"active"}],
            "other":[{"label":"separate","end":0,"limit":50,"balance":20,"state":"active"}]}})).unwrap();
        drop(f);
        let path = file.to_str().unwrap();
        let data = projection(path, "subject", 1150).unwrap().unwrap();
        assert_eq!(data["rows"].as_array().unwrap().len(), 1);
        assert_eq!(data["rows"][0]["balance"], 250);
        assert!(projection(path, "missing", 1150).unwrap().is_none());
        assert_eq!(projection(path, "subject", 1151), Err(503));
        std::fs::remove_file(&file).unwrap();
        assert_eq!(projection(path, "subject", 1150), Ok(None));
    }
}
