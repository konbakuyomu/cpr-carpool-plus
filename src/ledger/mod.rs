pub mod cycle;
pub mod reconcile;
use crate::domain::{MemberPolicy, MeteringMode, PolicyStore, Pool};
use cycle::Cycle;
use gateway_plugin_sdk::{
    PluginFault,
    call::{
        observation::{RequestCompleted, RequestCostSource, RequestCostStatus, RequestOutcome},
        services::usage::{UsageCost, UsageOutcome, UsageRecordFact},
    },
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const DAY: i64 = 86_400_000;
pub const WEEK: i64 = 7 * DAY;
const HOLD_MS: i64 = 300_000;

#[derive(Serialize, Deserialize)]
pub struct Charge {
    event: Option<String>,
    pub at: i64,
    pub usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub account: String,
    pub pool: String,
    pub epoch: String,
    #[serde(default)]
    outside: bool,
}

#[derive(Serialize, Deserialize)]
pub struct Hold {
    member: String,
    provider: String,
    pool: String,
    #[serde(default)]
    outside: bool,
    expires: i64,
    usd: f64,
}
pub type Holds = BTreeMap<String, Hold>;

#[derive(Serialize, Deserialize, Default)]
pub struct Journal {
    day: i64,
    pub entries: BTreeMap<String, Charge>,
}

fn journal_key(member: &str, provider: &str, day: i64) -> String {
    format!(
        "usage.{}.{}.{}.{}",
        member.len(),
        member,
        provider,
        day.rem_euclid(9)
    )
}

pub async fn recent(
    store: &impl PolicyStore,
    member: &str,
    provider: &str,
    now: i64,
) -> Result<Vec<(String, Charge)>, PluginFault> {
    let mut usage = vec![];
    for day in (now - WEEK) / DAY..=now / DAY {
        if let Some(j) = store
            .get::<Journal>("ledgers", &journal_key(member, provider, day))
            .await?
            && j.day == day
        {
            usage.extend(
                j.entries
                    .into_iter()
                    .filter(|(_, x)| x.at > now - WEEK && x.at <= now),
            );
        }
    }
    Ok(usage)
}

pub struct Completion<'a> {
    pub id: &'a str,
    pub event: Option<&'a str>,
    pub member: &'a str,
    pub provider: &'a str,
    pub account: &'a str,
    pub at: i64,
    pub usd: Option<f64>,
    pub model: Option<&'a str>,
}

fn money(amount: &str, currency: &str) -> Option<f64> {
    amount
        .parse::<f64>()
        .ok()
        .filter(|x| currency.eq_ignore_ascii_case("USD") && x.is_finite() && *x >= 0.)
}

pub async fn observe(store: &impl PolicyStore, e: &RequestCompleted) -> Result<(), PluginFault> {
    let usd = e
        .usage
        .cost
        .as_ref()
        .filter(|c| {
            c.status == RequestCostStatus::Known && c.source != RequestCostSource::Unavailable
        })
        .and_then(|c| c.total.as_ref())
        .and_then(|m| money(&m.amount, &m.currency));
    if let (Some(member), Some(provider), Some(account)) =
        (&e.client_key_id, &e.provider, &e.account_id)
        && e.terminal.outcome != RequestOutcome::Rejected
        && (e.terminal.outcome == RequestOutcome::Succeeded || usd.is_some())
    {
        settle(
            store,
            Completion {
                id: &e.request_id,
                event: Some(&e.event_id),
                member,
                provider,
                account,
                at: e.completed_at_ms as i64,
                usd,
                model: e.upstream_model.as_deref().or(e.requested_model.as_deref()),
            },
        )
        .await?;
    }
    release(store, Some(&e.request_id), 0).await
}

pub async fn replay(store: &impl PolicyStore, row: &UsageRecordFact) -> Result<(), PluginFault> {
    let d = &row.data;
    if !row.usage_counted || d.outcome == UsageOutcome::Running {
        return Ok(());
    }
    if let (Some(account), Some(provider), Some(at)) =
        (&d.account_ref, &d.provider, d.completed_at_ms)
    {
        let usd = match &d.cost {
            UsageCost::Known {
                amount, currency, ..
            } => money(amount, currency),
            UsageCost::Unavailable => None,
        };
        settle(
            store,
            Completion {
                id: &row.id,
                event: None,
                member: &d.client_key_ref,
                provider,
                account,
                at,
                usd,
                model: d.model.as_deref().or(d.requested_model.as_deref()),
            },
        )
        .await?;
        release(store, Some(&row.id), 0).await?;
    }
    Ok(())
}

pub async fn settle(store: &impl PolicyStore, x: Completion<'_>) -> Result<(), PluginFault> {
    let day = x.at / DAY;
    let key = journal_key(x.member, x.provider, day);
    let (record, version) = store.read::<Journal>("ledgers", &key).await?;
    if record.as_ref().is_some_and(|j| j.day > day) {
        return Ok(());
    }
    let mut journal = record.filter(|j| j.day == day).unwrap_or_else(|| Journal {
        day,
        ..Journal::default()
    });
    let existing = match journal.entries.get_mut(x.id) {
        Some(entry) => Some(entry),
        None if x.event.is_some() => journal
            .entries
            .values_mut()
            .find(|v| v.event.as_deref() == x.event),
        None => None,
    };
    if let Some(entry) = existing {
        if entry.usd.is_none() && x.usd.is_some() {
            entry.usd = x.usd;
            entry.model = None;
            store.save("ledgers", &key, &journal, version).await?;
        }
        return Ok(());
    }
    let Some(member) = store.get::<MemberPolicy>("members", x.member).await? else {
        return Ok(());
    };
    let mut matched = None;
    for allocation in member.effective_allocations() {
        let id = allocation.pool_id;
        if let Some(pool) = store.get::<Pool>("pools", &id).await?
            && pool.provider_id == x.provider
            && let Some(epoch) = pool.account_epochs.get(x.account)
        {
            matched = Some((id, epoch.clone()));
            break;
        }
    }
    let Some((pool, epoch)) = matched else {
        return Ok(());
    };
    if let Some(start) = store
        .get::<serde_json::Value>("ledgers", &format!("epoch.{}", x.account))
        .await?
        && start["since"].as_i64().is_some_and(|since| x.at < since)
    {
        return Ok(());
    }
    journal.entries.insert(
        x.id.into(),
        Charge {
            event: x.event.map(str::to_owned),
            at: x.at,
            usd: x.usd,
            model: x.model.filter(|_| x.usd.is_none()).map(str::to_owned),
            account: x.account.into(),
            pool,
            epoch,
            outside: false,
        },
    );
    store.save("ledgers", &key, &journal, version).await?;
    Ok(())
}

pub async fn release(
    store: &impl PolicyStore,
    id: Option<&str>,
    now: i64,
) -> Result<(), PluginFault> {
    let (Some(mut holds), rev) = store.read::<Holds>("ledgers", "holds").await? else {
        return Ok(());
    };
    let len = holds.len();
    holds.retain(|key, h| Some(key.as_str()) != id && h.expires > now);
    if holds.len() != len {
        store.save("ledgers", "holds", &holds, rev).await?;
    }
    Ok(())
}

#[derive(Serialize)]
pub struct Balance {
    pub capacity_usd: f64,
    pub remaining_usd: Option<f64>,
    pub allocated_usd: Option<f64>,
    pub consumed_usd: f64,
    pub held_usd: f64,
    #[serde(skip)]
    reserve: f64,
}

pub struct View<'a> {
    pub member: &'a str,
    pub is_owner: bool,
    pub provider: &'a str,
    pub now: i64,
    pub usage: Vec<(String, Charge)>,
    pub holds: Holds,
}
impl<'a> View<'a> {
    pub async fn load(
        store: &impl PolicyStore,
        member: &'a str,
        provider: &'a str,
        is_owner: bool,
        now: i64,
    ) -> Result<(Self, Option<u64>), PluginFault> {
        let (holds, version) = store.read::<Holds>("ledgers", "holds").await?;
        Ok((
            Self {
                member,
                provider,
                is_owner,
                now,
                holds: holds.unwrap_or_default(),
                usage: recent(store, member, provider, now).await?,
            },
            version,
        ))
    }
    pub async fn balance(
        &self,
        store: &impl PolicyStore,
        id: &str,
        pool: &Pool,
        share_percent: f64,
    ) -> Result<Balance, PluginFault> {
        let mut capacity = 0.;
        let mut consumed = 0.;
        let mut free = 0.;
        for (account, epoch) in &pool.account_epochs {
            let current = store
                .get::<Cycle>("ledgers", &format!("active.{account}.{epoch}"))
                .await?;
            let cap = match &current {
                Some(c) => c.capacity,
                None if pool.default_account_prior_usd > 0. => pool.default_account_prior_usd,
                None => store
                    .get::<reconcile::Epoch>("ledgers", &format!("epoch.{account}"))
                    .await?
                    .filter(|m| m.epoch == *epoch)
                    .map_or(0., |m| m.prior),
            };
            capacity += cap;
            let costs = self
                .usage
                .iter()
                .map(|(_, x)| x)
                .filter(|x| x.account == *account && x.epoch == *epoch && x.pool == id);
            if matches!(pool.metering_mode, MeteringMode::QuotaPercent) {
                let tick = current.as_ref().map_or(self.now - WEEK, |c| {
                    if c.reset > self.now {
                        c.last_tick
                    } else {
                        c.reset
                    }
                });
                let cycle = current.filter(|c| c.reset > self.now);
                let pending = costs
                    .filter(|x| x.at > tick)
                    .filter_map(|x| x.usd)
                    .sum::<f64>();
                let used = cycle.as_ref().map_or(0., |c| c.used);
                let attributed = cycle
                    .as_ref()
                    .and_then(|c| c.attributed.get(self.member))
                    .copied()
                    .unwrap_or_default();
                consumed += cap * attributed / 100. + pending;
                free += (cap * (100. - used) / 100. - pending).max(0.);
            } else {
                consumed += costs.filter_map(|x| x.usd).sum::<f64>();
                free += cap;
            }
        }
        let active = self
            .holds
            .values()
            .filter(|h| h.expires > self.now && h.provider == self.provider);
        let held = active
            .clone()
            .filter(|h| h.member == self.member && h.pool == id)
            .map(|h| h.usd)
            .sum::<f64>();
        let pool_held = active.filter(|h| h.pool == id).map(|h| h.usd).sum::<f64>();
        let effective_share = if self.is_owner { 100. } else { share_percent };
        let allocated = (!matches!(pool.metering_mode, MeteringMode::Unlimited))
            .then_some(capacity * effective_share / 100.);
        let remaining =
            allocated.map(|amount| (amount - consumed - held).min(free - pool_held).max(0.));
        let reserve = if matches!(pool.metering_mode, MeteringMode::QuotaPercent) {
            capacity * 0.0025
        } else {
            0.01
        };
        Ok(Balance {
            capacity_usd: capacity,
            remaining_usd: remaining,
            allocated_usd: allocated,
            consumed_usd: consumed,
            held_usd: held,
            reserve,
        })
    }

    pub async fn reserve(
        &mut self,
        store: &impl PolicyStore,
        rev: Option<u64>,
        request: &str,
        id: &str,
        pool: &Pool,
        share_percent: f64,
    ) -> Result<bool, PluginFault> {
        let balance = self.balance(store, id, pool, share_percent).await?;
        if balance
            .remaining_usd
            .is_some_and(|left| left <= 0. || left < balance.reserve)
        {
            return Ok(false);
        }
        self.holds.insert(
            request.into(),
            Hold {
                member: self.member.into(),
                provider: self.provider.into(),
                pool: id.into(),
                outside: false,
                expires: self.now + HOLD_MS,
                usd: balance.reserve,
            },
        );
        store.save("ledgers", "holds", &self.holds, rev).await?;
        Ok(true)
    }
}
