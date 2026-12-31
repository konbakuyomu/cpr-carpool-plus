use super::{
    Charge, DAY, WEEK,
    cycle::{Sample, capacity, cycles},
    recent, release, replay,
};
use crate::domain::{Config, MeteringMode, PolicyStore, Pool};
use gateway_plugin_sdk::{
    ErrorCode, PluginFault,
    call::{
        data::{QuotaFactsQuery, QuotaHistoryQuery, QuotaHistorySample, QuotaWindowDetails},
        host::{AUTH_LIST, AuthListRequest, AuthListResult},
        services::usage::*,
    },
    client::{HostClient, SessionError},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default, Deserialize, Serialize)]
pub struct Index {
    pub pools: BTreeSet<String>,
    pub members: BTreeSet<String>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Epoch {
    #[serde(default)]
    pub(super) prior: f64,
    identity: Option<String>,
    pub(super) epoch: String,
    since: i64,
}

#[derive(Serialize, Deserialize)]
struct DaySamples {
    epoch: String,
    values: BTreeMap<i64, Sample>,
}

pub async fn persist(
    store: &impl PolicyStore,
    ns: &str,
    key: &str,
    value: &impl Serialize,
) -> Result<(), PluginFault> {
    let (old, rev) = store.read::<serde_json::Value>(ns, key).await?;
    let new = serde_json::to_value(value)
        .map_err(|e| PluginFault::new(ErrorCode::InvalidInput, e.to_string()))?;
    if old.as_ref() != Some(&new) {
        store.save(ns, key, &new, rev).await?;
    }
    Ok(())
}

async fn sample_capacity(
    store: &impl PolicyStore,
    account: &str,
    epoch: &str,
    samples: Vec<Sample>,
    prior: f64,
    now: i64,
) -> Result<f64, PluginFault> {
    let mut history = Vec::new();
    // A seven-day scan can begin inside a three-tick sample. Preserve
    // history until the first timestamp that we can actually reconstruct.
    let replace_from = samples.first().map(|s| s.at);
    let mut days = BTreeMap::<i64, BTreeMap<i64, Sample>>::new();
    for sample in samples {
        days.entry(sample.at / DAY)
            .or_default()
            .insert(sample.at, sample);
    }
    for day in (now - 56 * DAY) / DAY..=now / DAY {
        let key = format!("{}.{}", account, day.rem_euclid(60));
        let old = store.get::<DaySamples>("samples", &key).await?;
        let mut record = old
            .filter(|r| r.epoch == epoch)
            .unwrap_or_else(|| DaySamples {
                epoch: epoch.into(),
                values: BTreeMap::new(),
            });
        if let Some(start) = replace_from
            && day >= start / DAY
        {
            let previous = record.values.len();
            record
                .values
                .retain(|at, _| *at / DAY == day && *at < start);
            record.values.extend(days.remove(&day).unwrap_or_default());
            if previous != 0 || !record.values.is_empty() {
                persist(store, "samples", &key, &record).await?;
            }
        }
        history.extend(record.values.into_values());
    }
    Ok(capacity(&history, now, prior))
}

// A provider can report other, model-specific weekly buckets alongside the
// shared Codex quota. Use the same bucket for the balance and the receipt.
pub fn weekly_window(windows: Vec<QuotaWindowDetails>) -> Option<QuotaWindowDetails> {
    windows
        .into_iter()
        .filter(|w| w.window_seconds == Some(604800))
        .max_by_key(|w| match w.limit_id.as_deref() {
            Some("codex") => 2,
            None => 1,
            _ => 0,
        })
}

async fn update_account(
    host: &HostClient,
    account: &str,
    epoch: &Epoch,
    prior: f64,
    charges: &[(&str, &Charge)],
    now: i64,
) -> Result<(), PluginFault> {
    let details = host
        .quota_details(QuotaFactsQuery {
            account_id: account.into(),
        })
        .await?;
    let start = (now - WEEK).max(epoch.since);
    if let Some(w) = weekly_window(details.windows) {
        let mut points = Vec::new();
        let mut cursor = None;
        loop {
            let page = host
                .quota_history(QuotaHistoryQuery {
                    account_id: account.into(),
                    window_key: w.key.clone(),
                    start_ms: start,
                    end_ms: now + 1,
                    cursor,
                })
                .await?;
            points.extend(page.samples);
            points.extend(page.baseline.filter(|s| s.observed_at_ms >= epoch.since));
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        if let (Some(at), Some(used)) = (details.observed_at_ms, w.used_percent)
            && at >= start
        {
            points.push(QuotaHistorySample {
                observed_at_ms: at,
                reset_at_ms: w.reset_at_ms,
                used_percent: used,
                plan_type: None,
            });
        }
        let (mut ledgers, samples) = cycles(points, charges);
        let cap = sample_capacity(host, account, &epoch.epoch, samples, prior, now).await?;
        for cycle in &mut ledgers {
            cycle.apply_capacity(cap);
            let key = format!(
                "cycle.{}.{}.{}.{}",
                account, epoch.epoch, w.key, cycle.reset
            );
            persist(host, "ledgers", &key, cycle).await?;
        }
        if let Some(latest) = ledgers.last() {
            persist(
                host,
                "ledgers",
                &format!("active.{}.{}", account, epoch.epoch),
                latest,
            )
            .await?;
        }
    }
    Ok(())
}

pub async fn run(host: &HostClient, config: &Config, now: i64) -> Result<(), PluginFault> {
    release(host, None, now).await?;
    let index = host
        .get::<Index>("ledgers", "index")
        .await?
        .unwrap_or_default();
    let mut identities = BTreeMap::new();
    let mut facts = Vec::new();
    if !index.pools.is_empty() {
        facts = crate::handlers::management::accounts(host).await?;
        let mut cursor = None;
        loop {
            let payload = serde_json::to_vec(&AuthListRequest {
                provider_id: None,
                cursor,
                limit: 100,
            })
            .map_err(|e| PluginFault::new(ErrorCode::InvalidInput, e.to_string()))?;
            let reply = host
                .call(AUTH_LIST, json!({}), payload)
                .await
                .map_err(SessionError::into_plugin_fault)?;
            let page: AuthListResult = serde_json::from_slice(&reply.payload)
                .map_err(|e| PluginFault::new(ErrorCode::InvalidInput, e.to_string()))?;
            for a in page.accounts {
                let identity = a.upstream_user_id.or(a.email).or(a.upstream_account_id);
                identities.insert(a.account_id, (identity, a.plan_type));
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
    }
    let mut accounts = BTreeMap::new();
    for id in &index.pools {
        let (Some(mut pool), rev) = host.read::<Pool>("pools", id).await? else {
            continue;
        };
        let epochs = crate::handlers::management::group_accounts(&facts, &pool.provider_id, id)
            .map(|account| {
                let epoch = pool
                    .account_epochs
                    .get(account)
                    .cloned()
                    .unwrap_or_else(|| "1".into());
                (account.clone(), epoch)
            })
            .collect();
        let mut changed = pool.account_epochs != epochs;
        pool.account_epochs = epochs;
        let mut markers = Vec::new();
        for (account, epoch) in &mut pool.account_epochs {
            let Some((identity, plan)) = identities.get(account) else {
                continue;
            };
            let key = format!("epoch.{account}");
            let old = host.get::<Epoch>("ledgers", &key).await?;
            let replaced = old.as_ref().is_some_and(|o| {
                o.identity.is_some() && identity.is_some() && o.identity != *identity
            });
            if replaced {
                *epoch = epoch
                    .parse::<u64>()
                    .map_or_else(|_| format!("{epoch}-1"), |n| (n + 1).to_string());
                changed = true;
            }
            let since = match &old {
                Some(o) if o.epoch != *epoch => now,
                Some(o) => o.since,
                None => 0,
            };
            let prior = if pool.default_account_prior_usd > 0. {
                pool.default_account_prior_usd
            } else if plan
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case("pro"))
            {
                config.default_prior_pro_usd.unwrap_or(1766.)
            } else {
                config.default_prior_plus_usd.unwrap_or(104.)
            };

            let marker = Epoch {
                identity: identity.clone().or_else(|| old.and_then(|o| o.identity)),
                epoch: epoch.clone(),
                since,
                prior,
            };
            if matches!(pool.metering_mode, MeteringMode::QuotaPercent) {
                accounts.insert(account.clone(), (pool.provider_id.clone(), prior));
            }
            markers.push((key, marker));
        }
        if changed {
            pool.version += 1;
            host.save("pools", id, &pool, rev).await?;
        }
        for (key, marker) in markers {
            persist(host, "ledgers", &key, &marker).await?;
        }
    }
    let (checkpoint, rev) = host.read::<serde_json::Value>("ledgers", "scan").await?;
    let start = checkpoint
        .and_then(|c| c["at"].as_i64())
        .map_or(now - WEEK, |t| t - 300_000);
    let mut reader = host
        .scan_usage_records(ScanUsageRecords {
            filter: UsageReadFilter {
                records: UsageRecordFilter {
                    start_ms: start,
                    end_ms: now,
                    provider: None,
                    model: None,
                    account_ref: None,
                    client_key_ref: None,
                },
                routing_group_ref: None,
            },
            batch_size: None,
        })
        .await?;
    let mut watermark = now;
    while let Some(batch) = reader.next_batch().await? {
        let mut records = Vec::new();
        for item in batch.items {
            if let UsageReadItem::Record(row) = item {
                if row.data.outcome == UsageOutcome::Running {
                    watermark = watermark.min(row.data.started_at_ms)
                }
                records.push(row);
            }
        }
        replay(host, &records, now).await?;
    }
    let providers: BTreeSet<_> = accounts.values().map(|(p, _)| p).collect();
    let mut usage = BTreeMap::<String, Vec<(&str, Charge)>>::new();
    for provider in providers {
        for member in &index.members {
            for (_, charge) in recent(host, member, provider, now).await? {
                usage
                    .entry(charge.account.clone())
                    .or_default()
                    .push((member, charge));
            }
        }
    }
    for (account, (_, prior)) in accounts {
        let Some(epoch) = host
            .get::<Epoch>("ledgers", &format!("epoch.{account}"))
            .await?
        else {
            continue;
        };
        let costs: Vec<_> = usage
            .get(&account)
            .into_iter()
            .flatten()
            .filter(|(_, x)| x.epoch == epoch.epoch)
            .map(|(k, x)| (*k, x))
            .collect();
        update_account(host, &account, &epoch, prior, &costs, now).await?;
    }
    // A long-running request can pin 'at' even when the scan is up to date.
    // Publish freshness only after every batch and account cycle succeeded.
    host.save(
        "ledgers",
        "scan",
        &json!({"at":watermark,"reconciled_at":now}),
        rev,
    )
    .await?;
    Ok(())
}
