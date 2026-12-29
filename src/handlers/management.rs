use crate::{
    domain::{EdgeLineRegistry, MemberPolicy, PolicyStore, Pool, ProviderMemberPolicy, metadata},
    ledger::{Balance, DAY, Holds, View, cycle::Cycle, reconcile::Index},
    pricing::Matrix,
};
use gateway_plugin_sdk::{
    ErrorCode, PluginFault,
    call::{
        data::{
            AccountFacts, AccountFactsQuery, ClientKeyFactsQuery, QuotaFactsQuery,
            QuotaWindowDetails,
        },
        host::{KEYS_LIST, KeyListRequest, KeyListResult, StateDeleteRequest},
        management::*,
    },
    client::{HostClient, TypedCall, TypedReply},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use std::collections::BTreeMap;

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
                path: format!("api/{name}"),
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
        resources: [
            "index.html",
            "app.css",
            "core.js",
            "members.js",
            "pools.js",
            "lines.js",
            "settings.js",
            "app.js",
        ]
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
        "portal_fast" => ("members", edit.id.as_str()),
        "billing" if edit.value.get("release").is_some() => ("members", edit.id.as_str()),
        "billing" => ("pricing", "matrix"),
        "lines" => ("lines", "registry"),
        "pools" | "members" => (route, edit.id.as_str()),
        _ => return Err(PluginFault::new(ErrorCode::InvalidInput, "invalid route")),
    };
    let (mut old, rev) = store.read::<Value>(ns, id).await?;
    let deleting = route == "members" && edit.value.get("delete") == Some(&json!(true));
    if deleting && old.is_none() {
        return Err(PluginFault::new(ErrorCode::InvalidInput, "missing member"));
    }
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
    if deleting {
        let old_name = old.unwrap()["display_name"].clone();
        let deleted = store
            .delete(StateDeleteRequest {
                namespace: ns.into(),
                key: id.into(),
                expected_version: rev.unwrap(),
            })
            .await?;
        if !deleted {
            return Err(PluginFault::new(ErrorCode::Conflict, "member not deleted"));
        }
        for retry in 0..=3 {
            let (index, version) = store.read::<Index>("ledgers", "index").await?;
            let mut index = index.unwrap_or_default();
            index.members.remove(id);
            match store.save("ledgers", "index", &index, version).await {
                Ok(_) => break,
                Err(e) if e.code == ErrorCode::Conflict && retry < 3 => continue,
                Err(e) => return Err(e),
            }
        }
        append_audit(
            store,
            now,
            json!({"at":now,"route":"member_delete","id":id,
            "version":edit.version+1,"name":old_name}),
        )
        .await?;
        return Ok(json!({"deleted":true,"id":id}));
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
        "members" => {
            let member: MemberPolicy = serde_json::from_value(v).map_err(invalid)?;
            member
                .fast_policy
                .validate()
                .map_err(|msg| PluginFault::new(ErrorCode::InvalidInput, msg))?;
            for (provider, policy) in &member.provider_policies {
                if store
                    .get::<Pool>("pools", &policy.primary_pool_id)
                    .await?
                    .is_none_or(|pool| pool.provider_id != *provider)
                {
                    return Err(PluginFault::new(
                        ErrorCode::InvalidInput,
                        "主池不存在或提供方不匹配",
                    ));
                }
            }
            json!(member)
        }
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
    append_audit(
        store,
        now,
        json!({"at":now,"route":route,"id":id,"version":edit.version+1}),
    )
    .await?;
    Ok(value)
}

async fn append_audit(store: &impl PolicyStore, now: i64, entry: Value) -> Result<(), PluginFault> {
    let day = (now / DAY).to_string();
    let (log, version) = store.read::<Audit>("audit", &day).await?;
    let mut log = log.unwrap_or_default();
    log.entries.push(entry);
    store.save("audit", &day, &log, version).await?;
    Ok(())
}

#[derive(Default, Deserialize, Serialize)]
struct Audit {
    entries: Vec<Value>,
}

pub(crate) async fn accounts(host: &HostClient) -> Result<Vec<AccountFacts>, PluginFault> {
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
            return Ok(accounts);
        }
    }
}

pub(crate) fn group_accounts<'a>(
    facts: &'a [AccountFacts],
    provider: &'a str,
    group: &'a str,
) -> impl Iterator<Item = &'a String> {
    facts
        .iter()
        .filter(move |a| a.provider_id == provider && a.group_ids.iter().any(|g| g == group))
        .map(|a| &a.account_id)
}

async fn keys(host: &HostClient) -> Result<Vec<Value>, PluginFault> {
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
            return Ok(keys);
        }
    }
}

pub(super) fn pool_name(pool: &Pool, accounts: &[AccountFacts]) -> String {
    if !pool.display_name.trim().is_empty() {
        return pool.display_name.clone();
    }
    let names = accounts
        .iter()
        .filter(|a| pool.account_epochs.contains_key(&a.account_id) && !a.name.is_empty())
        .map(|a| a.name.as_str())
        .collect::<Vec<_>>()
        .join(" / ");
    if names.is_empty() {
        "未命名池".into()
    } else {
        names
    }
}

pub(super) async fn weekly(host: &HostClient, account: &str) -> Option<(QuotaWindowDetails, i64)> {
    let details = host
        .quota_details(QuotaFactsQuery {
            account_id: account.into(),
        })
        .await
        .ok()?;
    let observed = details.observed_at_ms?;
    let window = details
        .windows
        .into_iter()
        .find(|w| w.window_seconds == Some(604800))?;
    Some((window, observed))
}

pub(super) fn balance_fields(
    balance: &Balance,
    policy: &ProviderMemberPolicy,
    backup: bool,
    now: i64,
) -> Value {
    let relax = policy.temporary_relax_until_ms.is_some_and(|t| t > now);
    let share = if backup || policy.is_owner || relax {
        100.
    } else {
        policy.share_percent
    };
    let amount = balance.capacity_usd * share / 100.;
    let percent = balance.remaining_usd.map(|v| {
        if amount > 0. {
            (v / amount * 100.).clamp(0., 100.)
        } else {
            0.
        }
    });
    json!({
        "capacity_usd":balance.capacity_usd, "remaining_usd":balance.remaining_usd,
        "remaining_percent":percent, "share_percent":policy.share_percent,
        "effective_share_percent":share, "is_owner":policy.is_owner, "relax_active":relax,
        "relax_until_ms":policy.temporary_relax_until_ms, "outside_usd":balance.outside_usd,
        "outside_remaining_usd":balance.outside_remaining_usd
    })
}

async fn overview(host: &HostClient, index: &Index, now: i64) -> Result<Value, PluginFault> {
    let facts = accounts(host).await?;
    let mut groups = BTreeMap::new();
    for a in &facts {
        for group in &a.group_ids {
            if !index.pools.contains(group) {
                let (_, names) = groups
                    .entry(group)
                    .or_insert_with(|| (&a.provider_id, Vec::new()));
                names.push(&a.name);
            }
        }
    }
    let unbound: Vec<_> = groups.into_iter().map(|(id,(provider,names))|
        json!({"group_id":id,"provider_id":provider,"account_names":names})).collect();
    let all_keys = keys(host).await?;
    let live_keys: BTreeMap<_, _> = all_keys
        .iter()
        .map(|k| (k["id"].as_str().unwrap(), k))
        .collect();
    let mut ledgers = json!({});
    let mut pools = BTreeMap::new();
    let mut stats = json!({});
    let mut resets = BTreeMap::new();
    for id in &index.pools {
        let Some(pool) = host.get::<Pool>("pools", id).await? else {
            continue;
        };
        let mut rows = vec![];
        let mut reset = None;
        for (account, epoch) in &pool.account_epochs {
            let fact = facts.iter().find(|a| a.account_id == *account);
            let current = host
                .get::<Cycle>("ledgers", &format!("active.{account}.{epoch}"))
                .await?;
            let cycle = current.as_ref();
            let capacity = if let Some(c) = cycle {
                c.capacity
            } else if pool.default_account_prior_usd > 0. {
                pool.default_account_prior_usd
            } else {
                host.get::<Value>("ledgers", &format!("epoch.{account}"))
                    .await?
                    .filter(|m| m["epoch"] == *epoch)
                    .and_then(|m| m["prior"].as_f64())
                    .unwrap_or_default()
            };
            let quota = weekly(host, account).await;
            let window = quota.as_ref().map(|(w, _)| w);
            let end = window.and_then(|w| w.reset_at_ms);
            reset = reset.into_iter().chain(end.filter(|t| *t > now)).min();
            rows.push(json!({
                "account_id":account,"name":fact.map(|a|&a.name),"enabled":fact.map(|a|a.enabled),
                "used_percent":window.and_then(|w|w.used_percent),"reset_at_ms":end,
                "limit_reached":window.map(|w|w.limit_reached),"observed_at_ms":quota.as_ref().map(|(_,at)|at),
                "capacity_usd":capacity,"unattributed_external":cycle.map(|c|c.unattributed_external),"epoch":epoch
            }));
            ledgers[account] = json!(current);
        }
        resets.insert(id, reset);
        stats[id] = json!({
            "display_name":pool_name(&pool,&facts),"provider_id":pool.provider_id,
            "metering_mode":pool.metering_mode,"pool_topology":pool.pool_topology,
            "allow_backup_lend":pool.allow_backup_lend,"accounts":rows,
            "member_count":0,"allocated_share_percent":0.
        });
        pools.insert(id, pool);
    }
    let mut balances = json!({});
    let mut pending = 0;
    let mut deleted = 0;
    for id in &index.members {
        let Some(member) = host.get::<MemberPolicy>("members", id).await? else {
            continue;
        };
        pending += member.billing_pending.len();
        let live = live_keys.get(id.as_str());
        if live.is_none() {
            deleted += 1;
        }
        let mut providers = json!({});
        for (provider, policy) in &member.provider_policies {
            let primary = &policy.primary_pool_id;
            let pool = pools
                .get(primary)
                .ok_or_else(|| PluginFault::new(ErrorCode::InvalidInput, "未找到成员主池"))?;
            let (view, _) = View::load(host, id, provider, policy, now).await?;
            let balance = view.balance(host, primary, pool).await?;
            let mut row = balance_fields(&balance, policy, false, now);
            let mut backups = vec![];
            let mut names = vec![];
            for grant in &policy.backup_pools {
                if pools
                    .get(&grant.pool_id)
                    .is_some_and(|p| p.allow_backup_lend && p.provider_id == *provider)
                {
                    backups.push(&grant.pool_id);
                    names.push(&stats[&grant.pool_id]["display_name"]);
                }
            }
            row["primary_pool_id"] = json!(primary);
            row["primary_pool_name"] = stats[primary]["display_name"].clone();
            row["backup_pool_ids"] = json!(backups);
            row["backup_pool_names"] = json!(names);
            row["backup_active"] = json!(
                !backups.is_empty()
                    && balance
                        .remaining_usd
                        .is_some_and(|v| v <= 0. || balance.capacity_usd <= 0.)
            );
            row["reset_at_ms"] = json!(resets[primary]);
            providers[provider] = row;
            if live.is_some() && member.enabled {
                let stat = &mut stats[primary];
                stat["member_count"] = json!(stat["member_count"].as_u64().unwrap() + 1);
                stat["allocated_share_percent"] =
                    json!(stat["allocated_share_percent"].as_f64().unwrap() + policy.share_percent);
            }
        }
        balances[id] = json!({"display_name":member.display_name,"providers":providers,
            "host_exists":live.is_some(),"host_name":live.map(|k|&k["name"]),
            "host_enabled":live.map(|k|&k["enabled"]),"host_groups":live.map(|k|&k["groups"])
        });
    }
    let unmanaged: Vec<_> = all_keys
        .iter()
        .filter(|k| balances.get(k["id"].as_str().unwrap()).is_none())
        .collect();
    let matrix = host
        .get::<Matrix>("pricing", "matrix")
        .await?
        .unwrap_or_default();
    let missing = matrix
        .rows
        .iter()
        .filter(|r| {
            !r.allowed_service_tiers.contains("default")
                || !r.allowed_service_tiers.is_subset(&r.covered)
        })
        .count();
    let holds = host
        .get::<Holds>("ledgers", "holds")
        .await?
        .unwrap_or_default();
    Ok(json!({
        "ledgers":ledgers,"holds":holds.len(),"pools":index.pools.len(),"members":index.members.len(),
        "pool_stats":stats,"member_balances":balances,"unbound_groups":unbound,"unmanaged_keys":unmanaged,
        "alerts":{"billing_pending_count":pending,"missing_price_count":missing,"deleted_member_count":deleted,
            "unmanaged_key_count":unmanaged.len(),"unbound_group_count":unbound.len()}
    }))
}

async fn audit(host: &HostClient, now: i64) -> Result<Value, PluginFault> {
    let mut log = host
        .get::<Audit>("audit", &(now / DAY).to_string())
        .await?
        .unwrap_or_default();
    let mut names = BTreeMap::new();
    let mut facts = None;
    for entry in &mut log.entries {
        let id = entry["id"].as_str().unwrap();
        let (action, ns) = match entry["route"].as_str() {
            Some("lines") => ("更新线路配置", "lines"),
            Some("billing") if id == "matrix" => ("更新价格覆盖", "pricing"),
            Some("billing") => ("解除待结算", "members"),
            Some("portal_fast") => ("自助调整 Fast", "members"),
            Some("members") => ("更新成员策略", "members"),
            Some("member_delete") => ("清理已删除成员", "members"),
            Some("pools") => ("更新拼车池", "pools"),
            _ => return Err(PluginFault::new(ErrorCode::InvalidInput, "未知审计操作")),
        };
        let key = (ns, id.to_owned());
        let target = if let Some(name) = names.get(&key) {
            name
        } else {
            let name = match ns {
                "lines" => Some("线路配置".into()),
                "pricing" => Some("价格矩阵".into()),
                "pools" => {
                    if let Some(pool) = host.get::<Pool>(ns, id).await? {
                        if pool.display_name.trim().is_empty() && facts.is_none() {
                            facts = Some(accounts(host).await?);
                        }
                        Some(pool_name(&pool, facts.as_deref().unwrap_or_default()))
                    } else {
                        None
                    }
                }
                _ => host
                    .get::<MemberPolicy>(ns, id)
                    .await?
                    .map(|member| member.display_name),
            };
            names.entry(key).or_insert(name)
        };
        entry["action"] = json!(action);
        entry["target_name"] = json!(entry["name"].as_str().or(target.as_deref()).unwrap_or(
            if ns == "pools" {
                "已删除拼车池"
            } else {
                "已删除成员"
            }
        ));
    }
    Ok(json!(log))
}

async fn read(host: &HostClient, route: &str, now: i64) -> Result<Value, PluginFault> {
    match route {
        "accounts" => Ok(json!(accounts(host).await?)),
        "keys" => Ok(json!(keys(host).await?)),
        "lines" => Ok(host
            .get::<Value>("lines", "registry")
            .await?
            .unwrap_or_else(|| json!({"version":0,"lines":{}}))),
        "audit" => audit(host, now).await,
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
                return overview(host, &index, now).await;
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
    let route = call.request.path.trim_start_matches("api/");
    let now = super::now_ms();
    let result = if call.request.method == "GET" {
        read(&call.host, route, now).await
    } else {
        match serde_json::from_slice::<Edit>(&call.payload) {
            Ok(mut edit) => {
                if route == "pools"
                    && let Some(provider) = edit.value["provider_id"].as_str()
                {
                    let facts = accounts(&call.host).await?;
                    let mut epochs = json!({});
                    for account in group_accounts(&facts, provider, &edit.id) {
                        epochs[account] = edit.value["account_epochs"]
                            .get(account)
                            .cloned()
                            .unwrap_or_else(|| json!("1"));
                    }
                    edit.value["account_epochs"] = epochs;
                }
                write(&call.host, route, edit, now).await
            }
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
