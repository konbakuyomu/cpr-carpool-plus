use crate::{
    domain::{EdgeLineRegistry, MemberPolicy, PolicyStore, Pool, metadata},
    ledger::{DAY, Holds, cycle::Cycle, reconcile::Index},
    pricing::Matrix,
};
use gateway_plugin_sdk::{
    ErrorCode, PluginFault,
    call::{
        data::{AccountFactsQuery, ClientKeyFactsQuery},
        host::{KEYS_LIST, KeyListRequest, KeyListResult},
        management::*,
    },
    client::{HostClient, TypedCall, TypedReply},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

const READ: [&str; 4] = ["overview", "audit", "accounts", "keys"];
const EDIT: [&str; 4] = ["pools", "members", "lines", "billing"];
const JSON: &str = "application/json";

pub fn registration() -> ManagementRegistration {
    let mut routes = vec![];
    for name in READ.into_iter().chain(EDIT) {
        for method in ["GET", "POST"] {
            if method == "POST" && !EDIT.contains(&name) {
                continue;
            }
            routes.push(ManagementRoute {
                method: method.into(),
                path: format!("/api/{name}"),
                request_content_types: if method == "POST" {
                    vec![JSON.into()]
                } else {
                    vec![]
                },
                response_content_types: vec![JSON.into()],
            });
        }
    }
    ManagementRegistration {
        routes,
        callbacks: vec![],
        resources: ["index.html", "app.css", "app.js"]
            .map(|name| ManagementResource {
                path: format!("web/admin/{name}"),
                public: false,
            })
            .into(),
        pages: vec![ManagementPage {
            id: "carpool".into(),
            title: "拼车策略与账本".into(),
            entry: "web/admin/index.html".into(),
            icon: None,
            description: None,
        }],
    }
}

#[derive(Deserialize)]
pub struct Edit {
    pub id: String,
    pub version: u64,
    pub value: Value,
}

fn invalid(e: serde_json::Error) -> PluginFault {
    PluginFault::new(ErrorCode::InvalidInput, e.to_string())
}

fn typed<T: DeserializeOwned + Serialize>(value: Value) -> Result<Value, PluginFault> {
    serde_json::to_value(serde_json::from_value::<T>(value).map_err(invalid)?).map_err(invalid)
}

pub async fn write(
    store: &impl PolicyStore,
    route: &str,
    edit: Edit,
    now: i64,
) -> Result<Value, PluginFault> {
    let (ns, id) = match route {
        "billing" if edit.value.get("release").is_some() => ("members", edit.id.as_str()),
        "billing" => ("pricing", "matrix"),
        "lines" => ("lines", "registry"),
        "pools" | "members" => (route, edit.id.as_str()),
        _ => return Err(PluginFault::new(ErrorCode::InvalidInput, "invalid route")),
    };
    let (mut old, rev) = store.read::<Value>(ns, id).await?;
    if old
        .as_ref()
        .map_or(0, |v| v["version"].as_u64().unwrap_or_default())
        != edit.version
    {
        return Err(PluginFault::new(ErrorCode::Conflict, "version conflict"));
    }
    let mut v = edit.value;
    if !v.is_object() || id.is_empty() {
        return Err(PluginFault::new(ErrorCode::InvalidInput, "invalid record"));
    }
    if route == "billing" && ns == "members" {
        let release = &v["release"];
        let mut member: MemberPolicy = serde_json::from_value(
            old.take()
                .ok_or_else(|| PluginFault::new(ErrorCode::InvalidInput, "missing member"))?,
        )
        .map_err(invalid)?;
        member.billing_pending.retain(|p| {
            p.pool_id != release["pool_id"]
                || p.request_id.as_deref() != release["request_id"].as_str()
        });
        v = json!(member);
    } else if ns == "members" {
        v["billing_pending"] = old
            .as_ref()
            .map_or_else(|| json!([]), |o| o["billing_pending"].clone());
    }
    v["version"] = json!(edit.version + 1);
    let value = match ns {
        "members" => typed::<MemberPolicy>(v)?,
        "pools" => typed::<Pool>(v)?,
        "lines" => typed::<EdgeLineRegistry>(v)?,
        _ => {
            let mut matrix: Matrix = serde_json::from_value(v).map_err(invalid)?;
            for row in &mut matrix.rows {
                row.covered.clear();
            }
            json!(matrix)
        }
    };
    if ns == "pools" || ns == "members" {
        let (index, version) = store.read::<Index>("ledgers", "index").await?;
        let mut index = index.unwrap_or_default();
        let ids = if ns == "pools" {
            &mut index.pools
        } else {
            &mut index.members
        };
        if ids.insert(id.to_owned()) {
            store.save("ledgers", "index", &index, version).await?;
        }
    }
    store.save(ns, id, &value, rev).await?;
    if ns == "pools"
        && let Some(old) = old
    {
        for (account, epoch) in value["account_epochs"].as_object().unwrap() {
            if !old["account_epochs"][account].is_null() && old["account_epochs"][account] != *epoch
            {
                let key = format!("epoch.{account}");
                let (marker, ver) = store.read::<Value>("ledgers", &key).await?;
                let mut marker = marker.unwrap_or_else(|| json!({"identity":null}));
                marker["epoch"] = epoch.clone();
                marker["since"] = json!(now);
                store.save("ledgers", &key, &marker, ver).await?;
            }
        }
    }
    let day = (now / DAY).to_string();
    let (log, version) = store.read::<Audit>("audit", &day).await?;
    let mut log = log.unwrap_or_default();
    log.entries
        .push(json!({"at":now,"route":route,"id":id,"version":edit.version+1}));
    store.save("audit", &day, &log, version).await?;
    Ok(value)
}

#[derive(Default, Deserialize, Serialize)]
struct Audit {
    entries: Vec<Value>,
}

async fn read(host: &HostClient, route: &str, now: i64) -> Result<Value, PluginFault> {
    match route {
        "accounts" => {
            let mut accounts = vec![];
            let mut cursor = None;
            loop {
                let page = host
                    .account_facts(AccountFactsQuery {
                        provider_id: None,
                        cursor,
                        limit: 100,
                    })
                    .await?;
                accounts.extend(page.accounts);
                cursor = page.next_cursor;
                if cursor.is_none() {
                    break;
                }
            }
            Ok(json!(accounts))
        }
        "keys" => {
            let mut keys = vec![];
            let mut cursor = None;
            loop {
                let page: KeyListResult =
                    metadata(host, KEYS_LIST, KeyListRequest { cursor, limit: 100 }).await?;
                for k in page.keys {
                    let facts = host
                        .key_facts(ClientKeyFactsQuery {
                            client_key_id: k.id,
                        })
                        .await?;
                    keys.push(json!({"name":k.name,"id":facts.client_key_id,"groups":facts.group_ids,"enabled":facts.enabled}));
                }
                cursor = page.next_cursor;
                if cursor.is_none() {
                    break;
                }
            }
            Ok(json!(keys))
        }
        "lines" => Ok(host
            .get::<Value>("lines", "registry")
            .await?
            .unwrap_or_else(|| json!({"version":0,"lines":{}}))),
        "audit" => Ok(json!(
            host.get::<Audit>("audit", &(now / DAY).to_string())
                .await?
                .unwrap_or_default()
        )),
        "billing" => Ok(json!(
            host.get::<Matrix>("pricing", "matrix")
                .await?
                .unwrap_or_default()
        )),
        "overview" | "pools" | "members" => {
            let index = host
                .get::<Index>("ledgers", "index")
                .await?
                .unwrap_or_default();
            let mut data = json!({});
            if route == "overview" {
                let mut ledgers = json!({});
                for id in &index.pools {
                    if let Some(pool) = host.get::<Pool>("pools", id).await? {
                        for (a, e) in pool.account_epochs {
                            ledgers[&a] = json!(
                                host.get::<Cycle>("ledgers", &format!("active.{a}.{e}"))
                                    .await?
                            );
                        }
                    }
                }
                let holds = host
                    .get::<Holds>("ledgers", "holds")
                    .await?
                    .unwrap_or_default();
                return Ok(
                    json!({"ledgers":ledgers,"holds":holds.len(),"pools":index.pools.len(),"members":index.members.len()}),
                );
            }
            for id in if route == "pools" {
                index.pools
            } else {
                index.members
            } {
                if let Some(v) = host.get::<Value>(route, &id).await? {
                    data[id] = v;
                }
            }
            Ok(data)
        }
        _ => Err(PluginFault::new(ErrorCode::InvalidInput, "invalid route")),
    }
}

pub async fn handle(
    call: TypedCall<ManagementRequest>,
) -> Result<TypedReply<ManagementResponse>, PluginFault> {
    let route = call.request.path.trim_start_matches("/api/");
    let now = super::now_ms();
    let result = if call.request.method == "GET" {
        read(&call.host, route, now).await
    } else {
        match serde_json::from_slice(&call.payload) {
            Ok(edit) => write(&call.host, route, edit, now).await,
            Err(e) => Err(invalid(e)),
        }
    };
    let (status, body) = match result {
        Ok(v) => (200, v),
        Err(e) if e.code == ErrorCode::Conflict => (409, json!({"error":e.message})),
        Err(e) if e.code == ErrorCode::InvalidInput => (400, json!({"error":e.message})),
        Err(e) => return Err(e),
    };
    Ok(TypedReply::new(ManagementResponse {
        status,
        content_type: JSON.into(),
        headers: vec![],
    })
    .with_payload(serde_json::to_vec(&body).map_err(invalid)?))
}
