pub mod cycle;
mod journal;
pub mod reconcile;
use crate::domain::{MeteringMode, PolicyStore, Pool};
use cycle::Cycle;
use gateway_plugin_sdk::{
    PluginFault,
    call::{
        observation::{RequestCompleted, RequestCostSource, RequestCostStatus, RequestOutcome},
        services::usage::{UsageCost, UsageOutcome, UsageRecordFact},
    },
};
pub use journal::recent;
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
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

#[derive(Clone, Copy)]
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
    let result = if let (Some(member), Some(provider), Some(account)) =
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
        .await
    } else {
        Ok(())
    };
    // A completed request no longer owns a slot, even if reconciliation must retry its charge.
    result.and(release(store, Some(&e.request_id), e.completed_at_ms as i64).await)
}

fn from_record(row: &UsageRecordFact) -> Option<Completion<'_>> {
    let d = &row.data;
    if !row.usage_counted || d.outcome == UsageOutcome::Running {
        return None;
    }
    let usd = match &d.cost {
        UsageCost::Known {
            amount, currency, ..
        } => money(amount, currency),
        UsageCost::Unavailable => None,
    };
    Some(Completion {
        id: &row.id,
        event: None,
        member: &d.client_key_ref,
        provider: d.provider.as_deref()?,
        account: d.account_ref.as_deref()?,
        at: d.completed_at_ms?,
        usd,
        model: d.model.as_deref().or(d.requested_model.as_deref()),
    })
}

pub async fn settle(store: &impl PolicyStore, x: Completion<'_>) -> Result<(), PluginFault> {
    journal::post(store, [x]).await
}

pub async fn replay(
    store: &impl PolicyStore,
    rows: &[Box<UsageRecordFact>],
    now: i64,
) -> Result<(), PluginFault> {
    let done = rows
        .iter()
        .filter(|r| r.data.outcome != UsageOutcome::Running)
        .map(|r| r.id.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    let result = journal::post(store, rows.iter().filter_map(|row| from_record(row))).await;
    result.and(release_matching(store, |id| done.contains(id), now).await)
}

pub async fn release(
    store: &impl PolicyStore,
    id: Option<&str>,
    now: i64,
) -> Result<(), PluginFault> {
    release_matching(store, |key| Some(key) == id, now).await
}

async fn release_matching(
    store: &impl PolicyStore,
    done: impl Fn(&str) -> bool,
    now: i64,
) -> Result<(), PluginFault> {
    for retry in 0..3 {
        let (Some(mut holds), rev) = store.read::<Holds>("ledgers", "holds").await? else {
            return Ok(());
        };
        let len = holds.len();
        holds.retain(|key, h| h.expires > now && !done(key));
        if holds.len() == len {
            return Ok(());
        }
        match store.save("ledgers", "holds", &holds, rev).await {
            Err(e) if e.code == gateway_plugin_sdk::ErrorCode::Conflict && retry < 2 => continue,
            result => return result.map(|_| ()),
        }
    }
    unreachable!()
}
#[derive(Serialize)]
pub struct Balance {
    pub capacity_usd: f64,
    pub remaining_usd: Option<f64>,
    pub allocated_usd: Option<f64>,
    pub consumed_usd: f64,
    pub priced_usd: Option<f64>,
    pub pending_usd: f64,
    pub pool_remaining_usd: Option<f64>,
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
    cycles: BTreeMap<String, Option<Cycle>>,
}

fn pending_since(cycle: Option<&Cycle>, now: i64) -> i64 {
    cycle.map_or(now - WEEK, |c| {
        if c.reset > now { c.last_tick } else { c.reset }
    })
}

/// Management already reads each member's journal for unpriced alerts. Reuse
/// those reads and one set of cycle cutoffs and holds for every displayed row.
#[derive(Default)]
pub struct Overview {
    pub cycles: BTreeMap<String, Option<Cycle>>,
    pub holds: Holds,
    pending: BTreeMap<String, f64>,
}

impl Overview {
    pub fn collect(&mut self, view: &View<'_>) {
        for (_, charge) in &view.usage {
            let Some(usd) = charge.usd else { continue };
            let key = format!("active.{}.{}", charge.account, charge.epoch);
            if let Some(cycle) = self.cycles.get(&key)
                && charge.at > pending_since(cycle.as_ref(), view.now)
            {
                *self.pending.entry(key).or_default() += usd;
            }
        }
    }
}

impl<'a> View<'a> {
    pub async fn load(
        store: &impl PolicyStore,
        member: &'a str,
        provider: &'a str,
        is_owner: bool,
        now: i64,
    ) -> Result<(Self, Option<u64>), PluginFault> {
        Self::read_view(store, member, provider, is_owner, now, None).await
    }

    // The scheduler and receipt only need charges since the last quota change.
    // Keep the same cycle snapshot for the cut-off and the actual balance.
    pub async fn for_pool(
        store: &impl PolicyStore,
        member: &'a str,
        pool: &'a Pool,
        is_owner: bool,
        now: i64,
    ) -> Result<(Self, Option<u64>), PluginFault> {
        Self::read_view(store, member, &pool.provider_id, is_owner, now, Some(pool)).await
    }

    async fn read_view(
        store: &impl PolicyStore,
        member: &'a str,
        provider: &'a str,
        is_owner: bool,
        now: i64,
        pool: Option<&Pool>,
    ) -> Result<(Self, Option<u64>), PluginFault> {
        let (holds, version) = store.read::<Holds>("ledgers", "holds").await?;
        let mut cycles = BTreeMap::new();
        let usage = match pool {
            Some(pool) if matches!(pool.metering_mode, MeteringMode::QuotaPercent) => {
                let mut after = now;
                for (account, epoch) in &pool.account_epochs {
                    let key = format!("active.{account}.{epoch}");
                    let current = store.get::<Cycle>("ledgers", &key).await?;
                    after = after.min(pending_since(current.as_ref(), now));
                    cycles.insert(key, current);
                }
                journal::since(store, member, provider, after, now).await?
            }
            _ => recent(store, member, provider, now).await?,
        };
        Ok((
            Self {
                member,
                provider,
                is_owner,
                now,
                holds: holds.unwrap_or_default(),
                usage,
                cycles,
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
        self.balance_at(store, id, pool, share_percent, None).await
    }

    pub async fn balance_at(
        &self,
        store: &impl PolicyStore,
        id: &str,
        pool: &Pool,
        share_percent: f64,
        overview: Option<&Overview>,
    ) -> Result<Balance, PluginFault> {
        let mut capacity = 0.;
        let mut consumed = 0.;
        let mut priced = Some(0.);
        let mut pending_usd = 0.;
        let mut free = 0.;
        for (account, epoch) in &pool.account_epochs {
            let key = format!("active.{account}.{epoch}");
            let loaded;
            let cycles = overview.map_or(&self.cycles, |state| &state.cycles);
            let current = match cycles.get(&key) {
                Some(cached) => cached.as_ref(),
                None => {
                    loaded = store.get::<Cycle>("ledgers", &key).await?;
                    loaded.as_ref()
                }
            };
            let cap = match current {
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
                let tick = pending_since(current, self.now);
                let cycle = current.filter(|c| c.reset > self.now);
                let pending = costs
                    .filter(|x| x.at > tick)
                    .filter_map(|x| x.usd)
                    .sum::<f64>();
                let used = cycle.as_ref().map_or(0., |c| c.used);
                // The live journal supersedes this member's pending snapshot.
                // Peers are known through the most recent reconciliation.
                let pool_pending = if let Some(state) = overview {
                    state.pending.get(&key).copied().unwrap_or_default()
                } else {
                    pending
                        + cycle
                            .into_iter()
                            .flat_map(|c| &c.pending_usd)
                            .filter(|(member, _)| member.as_str() != self.member)
                            .map(|(_, usd)| usd)
                            .sum::<f64>()
                };
                pending_usd += pending;
                priced = priced.and_then(|sum| {
                    let settled = match cycle {
                        Some(c) => c
                            .priced_usd
                            .as_ref()?
                            .get(self.member)
                            .copied()
                            .unwrap_or_default(),
                        None => 0.,
                    };
                    Some(sum + settled + pending)
                });
                let attributed = cycle
                    .as_ref()
                    .and_then(|c| c.attributed.get(self.member))
                    .copied()
                    .unwrap_or_default();
                consumed += cap * attributed / 100. + pending;
                free += (cap * (100. - used) / 100. - pool_pending).max(0.);
            } else {
                consumed += costs.filter_map(|x| x.usd).sum::<f64>();
                free += cap;
            }
        }
        let active = overview
            .map_or(&self.holds, |state| &state.holds)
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
            priced_usd: if matches!(pool.metering_mode, MeteringMode::QuotaPercent) {
                priced
            } else {
                Some(consumed)
            },
            pending_usd,
            pool_remaining_usd: matches!(pool.metering_mode, MeteringMode::QuotaPercent)
                .then_some((free - pool_held).max(0.)),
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
