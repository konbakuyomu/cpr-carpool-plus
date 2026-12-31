use super::{Charge, DAY, WEEK};
use gateway_plugin_sdk::call::data::QuotaHistorySample;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Serialize, Deserialize, Default, Debug)]
pub struct Cycle {
    pub reset: i64,
    pub used: f64,
    pub last_tick: i64,
    pub attributed: BTreeMap<String, f64>,
    pub unattributed_external: f64,
    pub capacity: f64,
    // Missing on pre-upgrade cycles until their first successful replay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priced_usd: Option<BTreeMap<String, f64>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pending_usd: BTreeMap<String, f64>,
    // Only needed while replaying, before the capacity estimate is available.
    #[serde(skip)]
    pub intervals: Vec<Interval>,
}

#[derive(Debug)]
pub struct Interval {
    opening: bool,
    delta: f64,
    costs: BTreeMap<String, f64>,
}

impl Cycle {
    pub fn apply_capacity(&mut self, capacity: f64) {
        self.capacity = capacity;
        // Opening ticks may be fractional. Later jumps with less than 60%
        // local coverage can include substantial usage outside the gateway.
        // Keep the entire jump in pool usage, but don't assign that gap.
        for Interval {
            opening,
            delta,
            costs,
        } in self.intervals.drain(..)
        {
            let total = costs.values().sum::<f64>();
            let expected = capacity * delta / 100.;
            if expected <= total || (!opening && total >= 0.6 * expected) {
                continue;
            }
            let gap = delta - 100. * total / capacity;
            for (key, cost) in costs {
                if let Some(share) = self.attributed.get_mut(&key) {
                    *share = (*share - gap * cost / total).max(0.);
                }
            }
            self.unattributed_external += gap;
        }
    }
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Sample {
    pub at: i64,
    pub usd: f64,
}

pub fn cycles(
    mut observations: Vec<QuotaHistorySample>,
    charges: &[(&str, &Charge)],
) -> (Vec<Cycle>, Vec<Sample>) {
    observations.sort_by_key(|s| s.observed_at_ms);
    let mut result = Vec::<Cycle>::new();
    let mut samples = Vec::new();
    let mut ticks = Vec::<(f64, f64)>::new();
    let mut previous = i64::MIN;
    for s in observations {
        let Some(reset) = s.reset_at_ms else { continue };
        let at = s.observed_at_ms;
        let preceding = previous;
        previous = at;
        let new_cycle = match result.last_mut() {
            None => true,
            Some(c) => {
                let slide = c.used == 0.
                    && at > c.last_tick
                    && at < c.reset
                    && reset - c.reset >= 60_000
                    && !charges
                        .iter()
                        .any(|(_, x)| x.at > c.last_tick && x.at < reset - WEEK);
                if slide {
                    c.reset = reset;
                }
                (reset - c.reset).abs() > 3_600_000
                    || (c.used - s.used_percent >= 2. && s.used_percent <= c.used / 2.)
            }
        };
        if new_cycle {
            let key = if result.last().is_some_and(|c| c.reset == reset) {
                reset + 1
            } else {
                reset
            };
            // A 0% baseline may itself be the response to a paid request.
            // Include it without borrowing usage from a preceding cycle.
            let start = reset
                .saturating_sub(WEEK + 1)
                .min(at.saturating_sub(1))
                .max(preceding);
            let mut priced = BTreeMap::new();
            if s.used_percent > 0. {
                // Joining mid-cycle gives us receipts, but no reliable delta
                // for attributing all of the provider's previous consumption.
                for &(member, x) in charges {
                    if x.at > start
                        && x.at <= at
                        && let Some(usd) = x.usd
                    {
                        *priced.entry(member.to_owned()).or_default() += usd;
                    }
                }
            }
            result.push(Cycle {
                reset: key,
                used: s.used_percent,
                last_tick: if s.used_percent == 0. { start } else { at },
                priced_usd: Some(priced),
                ..Cycle::default()
            });
            ticks.clear();
            continue;
        }
        let c = result.last_mut().unwrap();
        let delta = s.used_percent - c.used;
        if delta <= 0. {
            continue;
        }
        let mut costs = BTreeMap::<&str, f64>::new();
        let mut unpriced = false;
        for &(member, x) in charges {
            if x.at > c.last_tick && x.at <= at {
                let Some(usd) = x.usd else {
                    unpriced = true;
                    continue;
                };
                *costs.entry(member).or_default() += usd;
            }
        }
        let opening = c.used == 0.;
        c.used = s.used_percent;
        c.last_tick = at;
        // Even a mixed interval has a known subtotal. It remains excluded
        // from quota attribution and sampling until fully priced.
        let priced = c.priced_usd.get_or_insert_default();
        for (&key, &usd) in &costs {
            *priced.entry(key.to_owned()).or_default() += usd;
        }
        if unpriced {
            c.unattributed_external += delta;
            continue;
        }
        let total: f64 = costs.values().sum();
        if total > 0. {
            for (&key, &cost) in &costs {
                *c.attributed.entry(key.to_owned()).or_default() += delta * cost / total;
            }
            c.intervals.push(Interval {
                opening,
                delta,
                costs: costs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect(),
            });
        } else {
            c.unattributed_external += delta;
            continue;
        }
        ticks.push((delta, total));
        if ticks.len() >= 4 {
            let last = &ticks[ticks.len() - 3..];
            samples.push(Sample {
                at,
                usd: 100. * last.iter().map(|t| t.1).sum::<f64>()
                    / last.iter().map(|t| t.0).sum::<f64>(),
            });
        }
    }
    if let Some(active) = result.last_mut() {
        for &(member, x) in charges {
            if x.at > active.last_tick
                && x.at < active.reset
                && let Some(usd) = x.usd
            {
                *active.pending_usd.entry(member.to_owned()).or_default() += usd;
            }
        }
    }
    (result, samples)
}

pub fn capacity(samples: &[Sample], now: i64, prior: f64) -> f64 {
    let mut rates: Vec<_> = samples
        .iter()
        .filter(|s| (now - 56 * DAY..=now).contains(&s.at) && s.usd > 0. && s.usd.is_finite())
        .map(|s| (s.usd, (-(now - s.at) as f64 / (14 * DAY) as f64).exp2()))
        .collect();
    if rates.len() < 8 {
        return prior;
    }
    rates.sort_by(|a, b| a.0.total_cmp(&b.0));
    // Average the middle 60% by weight, including fractional boundary
    // samples. Replaying the same observations cannot compound smoothing.
    let weight = rates.iter().map(|x| x.1).sum::<f64>();
    let mut left = 0_f64;
    let mut mean = 0.;
    let mut retained = 0.;
    for &(usd, w) in &rates {
        let right = left + w;
        let part = right.min(0.8 * weight) - left.max(0.2 * weight);
        if part > 0. {
            retained += part;
            mean += (usd - mean) * (part / retained);
        }
        left = right;
    }
    // Eight overlapping samples are still weak evidence. Phase in the
    // measured rate over six samples instead of switching in one step.
    let confidence = ((rates.len() - 7) as f64 / 6.).min(1.);
    prior + (mean.max(prior / 2.) - prior) * confidence
}
