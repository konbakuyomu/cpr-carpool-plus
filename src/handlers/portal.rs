use super::{header, http::bearer, now_ms};
use crate::{
    domain::{Config, EdgeLineRegistry, MemberPolicy, PolicyStore, Pool},
    ledger::View,
};
use gateway_plugin_sdk::{
    call::{data::VerifyClientRequest, middleware::MiddlewareHeader},
    client::{HostClient, HttpBody, HttpResponse},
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
    let mut providers = json!({});
    for (provider, policy) in &member.provider_policies {
        let (view, _) = View::load(host, id, provider, policy, now)
            .await
            .map_err(|_| 503u16)?;
        let mut pools = vec![];
        for pool_id in std::iter::once(&policy.primary_pool_id)
            .chain(policy.backup_pools.iter().map(|g| &g.pool_id))
        {
            let pool = host
                .get::<Pool>("pools", pool_id)
                .await
                .map_err(|_| 503u16)?
                .ok_or(503u16)?;
            if pool.provider_id != *provider
                || (pool_id != &policy.primary_pool_id && !pool.allow_backup_lend)
            {
                continue;
            }
            let balance = view
                .balance(host, pool_id, &pool)
                .await
                .map_err(|_| 503u16)?;
            pools.push(json!({"pool_id":pool_id,"is_backup":pool_id!=&policy.primary_pool_id,"remaining_usd":balance.remaining_usd,
                "outside_usd":balance.outside_usd,"outside_remaining_usd":balance.outside_remaining_usd}));
        }
        providers[provider] = json!(pools);
    }
    let mut lines = json!({});
    if let Some(registry) = host
        .get::<EdgeLineRegistry>("lines", "registry")
        .await
        .map_err(|_| 503u16)?
    {
        for (id, g) in &member.line_grants {
            if registry.permits(&member, id, now) {
                lines[id] =
                    json!({"name":registry.lines[id].display_name,"expires_at_ms":g.expires_at_ms});
            }
        }
    }
    let mut data =
        json!({"providers":providers,"fast":member.fast_policy.effective(now),"lines":lines});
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

pub async fn handle(
    host: &HostClient,
    config: &Config,
    limits: &Logins,
    method: &str,
    path: &str,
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
        ("POST", "/carpool-usage/api/logout") => {
            let host = get("host").map_err(|_| 403u16)?;
            if get("origin").map_err(|_| 403u16)? != format!("https://{host}")
                || get("sec-fetch-site").map_err(|_| 403u16)? != "same-origin"
            {
                return Err(403);
            }
            return Ok(cookie("", 0));
        }
        ("POST", "/carpool-usage/api/login") | ("GET", "/carpool-usage/api/me") => {}
        _ => return Err(404),
    }
    let key = config
        .session_cookie_secret
        .as_deref()
        .filter(|k| !k.is_empty())
        .ok_or(503u16)?;
    let id = if method == "POST" {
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
        verify(get("cookie")?, key, now / 1000).ok_or(401u16)?
    };
    let member = host
        .get::<MemberPolicy>("members", &id)
        .await
        .map_err(|_| 503u16)?
        .filter(|m| m.enabled)
        .ok_or(403u16)?;
    if method == "POST" {
        return Ok(cookie(&sign(&id, key, now / 1000), LIFE));
    }
    let body = receipt(host, config, &id, member, now).await?;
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
    fn cookie_expires_and_projection_is_isolated() {
        let token = format!("{NAME}={}", sign("member", "test", 1));
        assert_eq!(verify(&token, "test", 900).as_deref(), Some("member"));
        assert!(verify(&token, "test", 901).is_none());
        let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("budget-test-{}.json", std::process::id()));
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
