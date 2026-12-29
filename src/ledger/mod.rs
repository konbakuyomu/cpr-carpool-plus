pub mod cycle;
pub mod reconcile;
use crate::domain::{
    MemberPolicy, MeteringMode, PendingBillingHold, PolicyStore, Pool, ProviderMemberPolicy,
};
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
    pub account: String,
    pub pool: String,
    pub epoch: String,
    outside: bool,
}

#[derive(Serialize, Deserialize)]
pub struct Hold {
    member: String,
    provider: String,
    pool: String,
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
) -> Result<Vec<Charge>, PluginFault> {
    let mut usage = vec![];
    for day in (now - WEEK) / DAY..=now / DAY {
        if let Some(j) = store
            .get::<Journal>("ledgers", &journal_key(member, provider, day))
            .await?
            && j.day == day
        {
            usage.extend(
                j.entries
                    .into_values()
                    .filter(|x| x.at > now - WEEK && x.at <= now),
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
}

fn money(amount: &str, currency: &str) -> Option<f64> {
    amount
        .parse::<f64>()
        .ok()
        .filter(|x| currency.eq_ignore_ascii_case("USD") && x.is_finite() && *x >= 0.)
}

pub async fn observe(store: &impl PolicyStore, e: &RequestCompleted) -> Result<(), PluginFault> {
    if let (Some(member), Some(provider), Some(account)) =
        (&e.client_key_id, &e.provider, &e.account_id)
        && e.terminal.outcome != RequestOutcome::Rejected
        && (e.terminal.outcome == RequestOutcome::Succeeded
            || e.usage.total_tokens.is_some_and(|n| n > 0)
            || e.usage.cost.as_ref().is_some_and(|c| c.total.is_some()))
    {
        let usd = e
            .usage
            .cost
            .as_ref()
            .filter(|c| {
                c.status == RequestCostStatus::Known && c.source != RequestCostSource::Unavailable
            })
            .and_then(|c| c.total.as_ref())
            .and_then(|m| money(&m.amount, &m.currency));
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
    if journal.entries.contains_key(x.id)
        || x.event.is_some()
            && journal
                .entries
                .values()
                .any(|v| v.event.as_deref() == x.event)
    {
        return Ok(());
    }
    let (member, rev) = store.read::<MemberPolicy>("members", x.member).await?;
    let Some(mut member) = member else {
        return Ok(());
    };
    let Some(policy) = member.provider_policies.get(x.provider) else {
        return Ok(());
    };
    let mut matched = None;
    for id in std::iter::once(&policy.primary_pool_id)
        .chain(policy.backup_pools.iter().map(|g| &g.pool_id))
    {
        if let Some(pool) = store.get::<Pool>("pools", id).await?
            && pool.provider_id == x.provider
            && let Some(epoch) = pool.account_epochs.get(x.account)
        {
            matched = Some((id.clone(), epoch.clone()));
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
    let outside = pool != policy.primary_pool_id;
    if x.usd.is_none()
        && !member
            .billing_pending
            .iter()
            .any(|h| h.request_id.as_deref() == Some(x.id))
    {
        member.billing_pending.push(PendingBillingHold {
            pool_id: pool.clone(),
            request_id: Some(x.id.into()),
        });
        member.version += 1;
        store.save("members", x.member, &member, rev).await?;
    }
    journal.entries.insert(
        x.id.into(),
        Charge {
            event: x.event.map(str::to_owned),
            at: x.at,
            usd: x.usd,
            account: x.account.into(),
            pool,
            epoch,
            outside,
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
    pub outside_usd: f64,
    pub held_usd: f64,
    pub outside_remaining_usd: Option<f64>,
    #[serde(skip)]
    reserve: f64,
}

pub struct View<'a> {
    pub member: &'a str,
    pub policy: &'a ProviderMemberPolicy,
    pub provider: &'a str,
    pub now: i64,
    pub usage: Vec<Charge>,
    pub holds: Holds,
}
impl<'a> View<'a> {
    pub async fn load(
        store: &impl PolicyStore,
        member: &'a str,
        provider: &'a str,
        policy: &'a ProviderMemberPolicy,
        now: i64,
    ) -> Result<(Self, Option<u64>), PluginFault> {
        let (holds, version) = store.read::<Holds>("ledgers", "holds").await?;
        Ok((
            Self {
                member,
                provider,
                policy,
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
    ) -> Result<Balance, PluginFault> {
        let backup = id != self.policy.primary_pool_id;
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
        let outside = self
            .usage
            .iter()
            .filter(|x| x.outside)
            .filter_map(|x| x.usd)
            .sum::<f64>();
        let outside_held = active
            .clone()
            .filter(|h| h.member == self.member && h.outside)
            .map(|h| h.usd)
            .sum::<f64>();
        let pool_held = active.filter(|h| h.pool == id).map(|h| h.usd).sum::<f64>();
        let share = if backup
            || self.policy.is_owner
            || self
                .policy
                .temporary_relax_until_ms
                .is_some_and(|t| t > self.now)
        {
            100.
        } else {
            self.policy.share_percent
        };
        let remaining = (!matches!(pool.metering_mode, MeteringMode::Unlimited)).then(|| {
            (capacity * share / 100. - consumed - held)
                .min(free - pool_held)
                .max(0.)
        });
        let reserve = if matches!(pool.metering_mode, MeteringMode::QuotaPercent) {
            capacity * 0.0025
        } else {
            0.01
        };
        Ok(Balance {
            capacity_usd: capacity,
            remaining_usd: remaining,
            outside_usd: outside,
            held_usd: held,
            outside_remaining_usd: self
                .policy
                .outside_pool_rolling_7d_usd_limit
                .map(|l| (l - outside - outside_held).max(0.)),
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
    ) -> Result<bool, PluginFault> {
        let balance = self.balance(store, id, pool).await?;
        let outside = id != self.policy.primary_pool_id;
        if balance
            .remaining_usd
            .is_some_and(|left| left <= 0. || left < balance.reserve)
            || outside
                && balance
                    .outside_remaining_usd
                    .is_some_and(|left| left < balance.reserve)
        {
            return Ok(false);
        }
        self.holds.insert(
            request.into(),
            Hold {
                member: self.member.into(),
                provider: self.provider.into(),
                pool: id.into(),
                outside,
                expires: self.now + HOLD_MS,
                usd: balance.reserve,
            },
        );
        store.save("ledgers", "holds", &self.holds, rev).await?;
        Ok(true)
    }
}
