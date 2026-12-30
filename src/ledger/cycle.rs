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
    for s in observations {
        let Some(reset) = s.reset_at_ms else { continue };
        let at = s.observed_at_ms;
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
            result.push(Cycle {
                reset: key,
                used: s.used_percent,
                last_tick: at,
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
                    break;
                };
                *costs.entry(member).or_default() += usd;
            }
        }
        c.used = s.used_percent;
        c.last_tick = at;
        if unpriced {
            c.unattributed_external += delta;
            continue;
        }
        let total: f64 = costs.values().sum();
        if total > 0. {
            for (key, cost) in costs {
                *c.attributed.entry(key.to_owned()).or_default() += delta * cost / total;
            }
        } else {
            c.unattributed_external += delta;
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
    (result, samples)
}

pub fn capacity(samples: &[Sample], now: i64, prior: f64) -> f64 {
    let mut rates: Vec<_> = samples
        .iter()
        .filter(|s| (now - 56 * DAY..=now).contains(&s.at))
        .map(|s| (s.usd, (-(now - s.at) as f64 / (14 * DAY) as f64).exp2()))
        .collect();
    if rates.len() < 8 {
        return prior;
    }
    rates.sort_by(|a, b| a.0.total_cmp(&b.0));
    let quantile = |rows: &[(f64, f64)], q: f64| {
        let mut left = rows.iter().map(|x| x.1).sum::<f64>() * q;
        for &(usd, w) in rows {
            left -= w;
            if left <= 1e-12 {
                return usd;
            }
        }
        rows.last().unwrap().0
    };
    let floor = prior / 2.;
    let mut estimate = quantile(&rates, 0.9).max(floor);
    for _ in 0..50 {
        let clean = &rates[rates.partition_point(|r| r.0 < 0.6 * estimate)..];
        if clean.len() < 4 {
            return floor;
        }
        let next = quantile(clean, 0.5);
        if (estimate - next).abs() < 0.01 {
            return next.max(floor);
        }
        estimate = next;
    }
    estimate.max(floor)
}
