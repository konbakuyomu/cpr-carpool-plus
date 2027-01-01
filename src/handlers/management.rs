use crate::{
    domain::{EdgeLineRegistry, MemberPolicy, MeteringMode, PolicyStore, Pool, metadata},
    ledger::{Balance, DAY, Holds, Overview, View, cycle::Cycle, reconcile::Index},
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

use std::collections::{BTreeMap, BTreeSet};

const READ: [&str; 4] = ["overview", "audit", "accounts", "keys"];
const EDIT: [&str; 5] = ["pools", "members", "lines", "billing", "capabilities"];
const JSON: &str = "application/json";

pub fn registration() -> ManagementRegistration {
    let mut routes = vec![];
    for name in READ.into_iter().chain(EDIT) {
        for method in ["GET", "POST"] {
            if (method == "POST" && !EDIT.contains(&name)) || (method == "GET" && name == "billing")
            {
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
            "kp-receipt-400.woff2",
            "kp-receipt-700.woff2",
            "core.js",
            "members.js",
            "pools.js",
            "lines.js",
            "capabilities.js",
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
    if route == "capabilities" {
        let line = edit.value["line"].as_str().unwrap_or_default();
        let target = format!(
            "{} · {}",
            if line.is_empty() {
                "免费主站"
            } else {
                line
            },
            edit.id
        );
        let saved = super::capabilities::update(store, &edit.id, edit.value, edit.version).await?;
        append_audit(
            store,
            now,
            json!({"at":now,"route":route,"id":edit.id,"name":target,"version":saved["version"]}),
        )
        .await?;
        return Ok(saved);
    }
    let (ns, id) = match route {
        "portal_fast" => ("members", edit.id.as_str()),
        "billing" if edit.value.get("release").is_some() => ("members", edit.id.as_str()),
        "billing" => return Err(PluginFault::new(ErrorCode::InvalidInput, "missing release")),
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
    if route == "billing" {
        let release = &v["release"];
        let mut member: MemberPolicy = serde_json::from_value(
            old.take()
                .ok_or_else(|| PluginFault::new(ErrorCode::InvalidInput, "missing member"))?,
        )
        .map_err(invalid)?;
        member.normalize();
        let before = member.billing_pending.len();
        member.billing_pending.retain(|p| {
            p.pool_id != release["pool_id"]
                || p.request_id.as_deref() != release["request_id"].as_str()
        });
        if member.billing_pending.len() == before {
            return Err(PluginFault::new(
                ErrorCode::InvalidInput,
                "未找到待清理记录",
            ));
        }
        v = json!(member);
    } else if ns == "members" {
        v["billing_pending"] = old
            .as_ref()
            .and_then(|o| o.get("billing_pending"))
            .cloned()
            .unwrap_or_else(|| json!([]));
    }
    v["version"] = json!(edit.version + 1);
    let value = match ns {
        "members" => {
            let mut member: MemberPolicy = serde_json::from_value(v).map_err(invalid)?;
            member.normalize();
            member
                .fast_policy
                .validate()
                .map_err(|msg| PluginFault::new(ErrorCode::InvalidInput, msg))?;
            let mut seen = BTreeSet::new();
            for allocation in &member.pool_allocations {
                if !seen.insert(&allocation.pool_id) {
                    return Err(PluginFault::new(ErrorCode::InvalidInput, "拼车池重复"));
                }
                if !allocation.share_percent.is_finite()
                    || !(0.0..=100.0).contains(&allocation.share_percent)
                {
                    return Err(PluginFault::new(
                        ErrorCode::InvalidInput,
                        "份额须在 0 到 100 之间",
                    ));
                }
                if store
                    .get::<Pool>("pools", &allocation.pool_id)
                    .await?
                    .is_none()
                {
                    return Err(PluginFault::new(ErrorCode::InvalidInput, "拼车池不存在"));
                }
            }
            json!(member)
        }
        "pools" => typed::<Pool>(v)?,
        "lines" => typed::<EdgeLineRegistry>(v)?,
        _ => unreachable!(),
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
    let window = crate::ledger::reconcile::weekly_window(details.windows)?;
    Some((window, observed))
}

pub(super) fn balance_fields(balance: &Balance) -> Value {
    let percent = balance
        .remaining_usd
        .zip(balance.allocated_usd)
        .map(|(left, amount)| {
            if amount > 0. {
                (left / amount * 100.).clamp(0., 100.)
            } else {
                0.
            }
        });
    json!({
        "capacity_usd":balance.capacity_usd, "allocated_usd":balance.allocated_usd,
        "consumed_usd":balance.consumed_usd, "remaining_usd":balance.remaining_usd,
        "remaining_percent":percent, "priced_usd":balance.priced_usd,
        "pending_usd":balance.pending_usd, "pool_remaining_usd":balance.pool_remaining_usd,
        "held_usd":balance.held_usd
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
    let mut snapshot = Overview::default();
    snapshot.holds = host
        .get::<Holds>("ledgers", "holds")
        .await?
        .unwrap_or_default();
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
            snapshot
                .cycles
                .insert(format!("active.{account}.{epoch}"), current);
        }
        resets.insert(id, reset);
        stats[id] = json!({
            "display_name":pool_name(&pool,&facts),"provider_id":pool.provider_id,
            "metering_mode":pool.metering_mode,"pool_topology":pool.pool_topology,
            "has_owner":false,"accounts":rows,
            "member_count":0,"allocated_share_percent":0.
        });
        pools.insert(id, pool);
    }
    let mut members = BTreeMap::new();
    let mut views = BTreeMap::new();
    for id in &index.members {
        let Some(member) = host.get::<MemberPolicy>("members", id).await? else {
            continue;
        };
        for allocation in member.effective_allocations() {
            let pool = pools
                .get(&allocation.pool_id)
                .ok_or_else(|| PluginFault::new(ErrorCode::InvalidInput, "未找到成员拼车池"))?;
            if let std::collections::btree_map::Entry::Vacant(slot) =
                views.entry((id, &pool.provider_id))
            {
                let (view, _) = View::load(
                    host,
                    id,
                    &pool.provider_id,
                    member.effective_is_owner(),
                    now,
                )
                .await?;
                snapshot.collect(&view);
                slot.insert(view);
            }
        }
        members.insert(id, member);
    }
    let mut balances = json!({});
    let mut pending = 0;
    let mut unpriced_alerts = vec![];
    let mut deleted = 0;
    for (id, member) in members {
        let mut seen = BTreeSet::new();
        let live = live_keys.get(id.as_str());
        if live.is_none() {
            deleted += 1;
        }
        let is_owner = member.effective_is_owner();
        let mut rows = vec![];
        for allocation in member.effective_allocations() {
            let pool_id = &allocation.pool_id;
            let pool = pools
                .get(pool_id)
                .ok_or_else(|| PluginFault::new(ErrorCode::InvalidInput, "未找到成员拼车池"))?;
            let view = &views[&(id, &pool.provider_id)];
            let balance = view
                .balance_at(
                    host,
                    pool_id,
                    pool,
                    allocation.share_percent,
                    Some(&snapshot),
                )
                .await?;
            let mut row = balance_fields(&balance);
            let stat = &mut stats[pool_id];
            let mut unpriced = BTreeMap::new();
            let mut recent_count = 0usize;
            let mut recent_priced = 0.;
            let mut last_at = None;
            for (request_id, charge) in &view.usage {
                if (live.is_some() && charge.usd.is_some()) || charge.pool != *pool_id {
                    continue;
                }
                if live.is_none() {
                    // Keep history across quota resets and account changes within this pool.
                    recent_count += 1;
                    recent_priced += charge.usd.unwrap_or_default();
                    last_at = last_at.max(Some(charge.at));
                } else if pool.account_epochs.get(&charge.account) != Some(&charge.epoch) {
                    continue;
                }
                if charge.usd.is_none() && seen.insert((&pool.provider_id, request_id.clone())) {
                    let (count, last, sample) = unpriced
                        .entry(&charge.model)
                        .or_insert((0usize, charge.at, request_id));
                    *count += 1;
                    if charge.at > *last {
                        *last = charge.at;
                        *sample = request_id;
                    }
                }
            }
            let mut pool_alerts = vec![];
            for (model, (count, last, sample)) in unpriced {
                pool_alerts.push(json!({
                    "member_id":id,"member_name":member.display_name,
                    "pool_id":pool_id,"pool_name":stat["display_name"],"model":model,
                    "count":count,"last_at_ms":last,"sample_request_id":sample
                }));
            }
            if live.is_some() {
                unpriced_alerts.extend(pool_alerts);
            } else {
                row["recent_usage"] = json!({
                    "count":recent_count, "priced_usd":recent_priced,
                    "last_at_ms":last_at, "unpriced":pool_alerts
                });
            }
            row["pool_id"] = json!(pool_id);
            row["pool_name"] = stat["display_name"].clone();
            row["provider_id"] = json!(pool.provider_id);
            row["metering_mode"] = json!(pool.metering_mode);
            row["share_percent"] = json!(allocation.share_percent);
            row["effective_share_percent"] = json!(if is_owner {
                100.
            } else {
                allocation.share_percent
            });
            row["is_owner"] = json!(is_owner);
            row["reset_at_ms"] = json!(resets[pool_id]);
            rows.push(row);
            if live.is_some() && member.enabled {
                stat["member_count"] = json!(stat["member_count"].as_u64().unwrap() + 1);
                if is_owner {
                    stat["has_owner"] = json!(true);
                } else if !matches!(pool.metering_mode, MeteringMode::Unlimited) {
                    stat["allocated_share_percent"] = json!(
                        stat["allocated_share_percent"].as_f64().unwrap()
                            + allocation.share_percent
                    );
                }
            }
        }
        if live.is_some() {
            pending += seen.len();
        }
        balances[id] = json!({"display_name":member.display_name,"pools":rows,"unpriced_count":seen.len(),
            "host_exists":live.is_some(),"host_name":live.map(|k|&k["name"]),
            "host_enabled":live.map(|k|&k["enabled"]),"host_groups":live.map(|k|&k["groups"])
        });
    }
    unpriced_alerts.sort_by_key(|a| std::cmp::Reverse(a["last_at_ms"].as_i64().unwrap()));
    let unmanaged: Vec<_> = all_keys
        .iter()
        .filter(|k| balances.get(k["id"].as_str().unwrap()).is_none())
        .collect();
    Ok(json!({
        "ledgers":ledgers,"holds":snapshot.holds.len(),"pools":index.pools.len(),"members":index.members.len(),
        "pool_stats":stats,"member_balances":balances,"unbound_groups":unbound,"unmanaged_keys":unmanaged,
        "unpriced_alerts":unpriced_alerts,
        "alerts":{"billing_pending_count":pending,"deleted_member_count":deleted,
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
            Some("capabilities") => ("更新模型能力", "capabilities"),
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
                "capabilities" => Some("模型能力".into()),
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
        "capabilities" => super::capabilities::admin(host).await,
        "keys" => Ok(json!(keys(host).await?)),
        "lines" => Ok(host
            .get::<Value>("lines", "registry")
            .await?
            .unwrap_or_else(|| json!({"version":0,"lines":{}}))),
        "audit" => audit(host, now).await,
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
                if route == "members" {
                    if let Some(mut member) = host.get::<MemberPolicy>(route, &id).await? {
                        member.normalize();
                        data[id] = json!(member);
                    }
                } else if let Some(v) = host.get::<Value>(route, &id).await? {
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
    } else if call.request.method != "POST" {
        Err(PluginFault::new(ErrorCode::InvalidInput, "invalid method"))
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
