use crate::ledger::DAY;
use gateway_plugin_sdk::{call::services::usage::*, client::HostClient};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const HOUR: i64 = 3_600_000;

fn param<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    query
        .split('&')
        .filter_map(|s| s.split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value)
}

fn limit(query: &str, default: usize, max: usize) -> Result<usize, u16> {
    let n = param(query, "limit")
        .map(str::parse)
        .transpose()
        .map_err(|_| 400u16)?
        .unwrap_or(default);
    (1..=max).contains(&n).then_some(n).ok_or(400)
}

fn decode(s: &str) -> Result<String, u16> {
    let mut bytes = s.bytes();
    let mut out = Vec::new();
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'+' => b' ',
            b'%' => {
                let mut digit = || {
                    bytes
                        .next()
                        .and_then(|c| (c as char).to_digit(16))
                        .ok_or(400u16)
                };
                (digit()? * 16 + digit()?) as u8
            }
            _ => b,
        });
    }
    String::from_utf8(out).map_err(|_| 400)
}

fn tz_offset(query: &str) -> Result<i64, u16> {
    let minutes: i64 = param(query, "tz_offset")
        .unwrap_or("-480")
        .parse()
        .map_err(|_| 400u16)?;
    (-840..=840)
        .contains(&minutes)
        .then_some(minutes * 60_000)
        .ok_or(400)
}

fn weekday(day: i64) -> i64 {
    (day + 3).rem_euclid(7)
}

// Hinnant 的 civil date 算法，以 1970-01-01 为第 0 天。
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let year = y.rem_euclid(400);
    let day = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146097 + year * 365 + year / 4 - year / 100 + day - 719468
}

fn civil_from_days(day: i64) -> (i64, i64, i64) {
    let z = day + 719468;
    let era = z.div_euclid(146097);
    let n = z.rem_euclid(146097);
    let year = (n - n / 1460 + n / 36524 - n / 146096) / 365;
    let doy = n - (365 * year + year / 4 - year / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (year + era * 400 + i64::from(m <= 2), m, d)
}

fn format_ymd(day: i64) -> String {
    let (y, m, d) = civil_from_days(day);
    format!("{y:04}-{m:02}-{d:02}")
}

fn parse_ymd(s: &str) -> Result<i64, u16> {
    if s.len() != 10 || !s.is_ascii() {
        return Err(400);
    }
    let number = |v: &str| v.parse::<i64>().map_err(|_| 400u16);
    let day = days_from_civil(number(&s[..4])?, number(&s[5..7])?, number(&s[8..])?);
    (format_ymd(day) == s).then_some(day).ok_or(400)
}

fn money(cost: &UsageCost) -> Option<f64> {
    match cost {
        UsageCost::Known {
            amount, currency, ..
        } if currency == "USD" => amount
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite() && *n >= 0.),
        _ => None,
    }
}

fn include_row(row: &UsageRecordFact) -> bool {
    !row.recovered
        && row.data.outcome != UsageOutcome::Running
        && row.request_kind.as_deref() != Some("prewarm")
}

fn failed(outcome: UsageOutcome) -> bool {
    matches!(outcome, UsageOutcome::Failed | UsageOutcome::Incomplete)
}

async fn scan(
    host: &HostClient,
    member_id: &str,
    start_ms: i64,
    end_ms: i64,
    model: Option<String>,
    mut visit: impl FnMut(Box<UsageRecordFact>),
) -> Result<(), u16> {
    let mut reader = host
        .scan_usage_records(ScanUsageRecords {
            filter: UsageReadFilter {
                records: UsageRecordFilter {
                    start_ms,
                    end_ms,
                    model,
                    provider: None,
                    account_ref: None,
                    client_key_ref: Some(member_id.to_owned()),
                },
                routing_group_ref: None,
            },
            batch_size: None,
        })
        .await
        .map_err(|_| 503u16)?;
    while let Some(batch) = reader.next_batch().await.map_err(|_| 503u16)? {
        for item in batch.items {
            if let UsageReadItem::Record(row) = item
                && include_row(&row)
            {
                visit(row);
            }
        }
    }
    Ok(())
}

#[derive(Serialize)]
struct Tokens {
    input_tokens: u64,
    output_tokens: u64,
    cached_input_tokens: u64,
    cache_write_input_tokens: u64,
    reasoning_output_tokens: u64,
    total_tokens: u64,
}

impl Tokens {
    fn new(t: &UsageTokens) -> Self {
        let input_tokens = t.input_tokens.unwrap_or_default().get();
        let output_tokens = t.output_tokens.unwrap_or_default().get();
        Self {
            input_tokens,
            output_tokens,
            cached_input_tokens: t.cached_input_tokens.unwrap_or_default().get(),
            cache_write_input_tokens: t.cache_write_input_tokens.unwrap_or_default().get(),
            reasoning_output_tokens: t.reasoning_output_tokens.unwrap_or_default().get(),
            total_tokens: t.total_tokens.map_or_else(
                || input_tokens.saturating_add(output_tokens),
                UsageCount::get,
            ),
        }
    }

    fn uncached(&self) -> u64 {
        self.input_tokens
            .saturating_sub(self.cached_input_tokens)
            .saturating_sub(self.cache_write_input_tokens)
    }
}

#[derive(Default, Serialize)]
struct Totals {
    cost: f64,
    calls: u64,
    succeeded: u64,
    failed: u64,
    cancelled: u64,
    billing_pending: u64,
    total_tokens: u64,
    input_tokens: u64,
    uncached_input: u64,
    output_tokens: u64,
    reasoning_tokens: u64,
    cache_read: u64,
    cache_creation: u64,
}

impl Totals {
    fn add(&mut self, row: &UsageRecordFact, tokens: &Tokens, cost: Option<f64>) {
        self.calls += 1;
        self.succeeded += u64::from(row.data.outcome == UsageOutcome::Succeeded);
        self.failed += u64::from(failed(row.data.outcome));
        self.cancelled += u64::from(row.data.outcome == UsageOutcome::Cancelled);
        self.billing_pending += u64::from(row.usage_counted && cost.is_none());
        if let Some(usd) = cost {
            self.cost += usd;
        }
        self.total_tokens += tokens.total_tokens;
        self.input_tokens += tokens.input_tokens;
        self.uncached_input += tokens.uncached();
        self.output_tokens += tokens.output_tokens;
        self.reasoning_tokens += tokens.reasoning_output_tokens;
        self.cache_read += tokens.cached_input_tokens;
        self.cache_creation += tokens.cache_write_input_tokens;
    }

    fn summary(&self) -> Value {
        let mut v = json!(self);
        let outcomes = self.succeeded + self.failed;
        v["success_rate"] = json!((outcomes > 0).then(|| self.succeeded as f64 / outcomes as f64));
        v["cache_hit_rate"] = json!(
            (self.input_tokens > 0).then(|| self.cache_read as f64 / self.input_tokens as f64)
        );
        v
    }
}

type Models = BTreeMap<String, Totals>;

fn model_name(row: &UsageRecordFact) -> &str {
    row.data
        .model
        .as_deref()
        .or(row.data.requested_model.as_deref())
        .unwrap_or("未知模型")
}

fn model_rows(models: Models) -> Vec<Value> {
    let total: f64 = models.values().map(|m| m.cost).sum();
    let mut rows: Vec<_> = models.into_iter().collect();
    rows.sort_by(|a, b| b.1.cost.total_cmp(&a.1.cost));
    rows.into_iter()
        .map(|(name, m)| {
            json!({
                "model":name,"cost":m.cost,"calls":m.calls,"total_tokens":m.total_tokens,
                "cost_share":if total>0. {m.cost/total} else {0.}
            })
        })
        .collect()
}

async fn stats(
    host: &HostClient,
    id: &str,
    query: &str,
    now: i64,
    midnight: i64,
) -> Result<Value, u16> {
    let range = param(query, "range").unwrap_or("today");
    let (start, step) = match range {
        "today" => (midnight, HOUR),
        "24h" => (now + 1 - DAY, HOUR),
        "7d" => (midnight - 6 * DAY, DAY),
        "14d" => (midnight - 13 * DAY, DAY),
        "30d" => (midnight - 29 * DAY, DAY),
        _ => return Err(400),
    };
    let mut summary = Totals::default();
    let mut models = Models::new();
    let mut buckets: Vec<_> = (0..=(now - start) / step)
        .map(|_| Totals::default())
        .collect();
    scan(host, id, start, now + 1, None, |row| {
        let t = Tokens::new(&row.data.tokens);
        let cost = money(&row.data.cost);
        summary.add(&row, &t, cost);
        buckets[((row.data.started_at_ms - start) / step) as usize].add(&row, &t, cost);
        models
            .entry(model_name(&row).to_owned())
            .or_default()
            .add(&row, &t, cost);
    })
    .await?;
    let buckets: Vec<_> = buckets
        .into_iter()
        .enumerate()
        .map(|(i, b)| {
            let at = start + i as i64 * step;
            json!({"start":at/1000,"end":(at+step).min(now+1)/1000,"cost":b.cost,"calls":b.calls,
            "total_tokens":b.total_tokens,"failed":b.failed,"billing_pending":b.billing_pending})
        })
        .collect();
    Ok(
        json!({"range":range,"generated_at_ms":now,"summary":summary.summary(),
        "trend":{"bucket_seconds":step/1000,"buckets":buckets},"models":model_rows(models)}),
    )
}

async fn ledger(
    host: &HostClient,
    id: &str,
    query: &str,
    today: i64,
    offset: i64,
) -> Result<Value, u16> {
    if let Some(day) = param(query, "day") {
        let start = parse_ymd(day)? * DAY + offset;
        let mut models = Models::new();
        scan(host, id, start, start + DAY, None, |row| {
            models.entry(model_name(&row).to_owned()).or_default().add(
                &row,
                &Tokens::new(&row.data.tokens),
                money(&row.data.cost),
            );
        })
        .await?;
        return Ok(json!({"day":day,"models":model_rows(models)}));
    }

    let size = limit(query, 90, 91)? as i64;
    let before = param(query, "before").map(parse_ymd).transpose()?;
    let end = before.unwrap_or(today + 1).min(today + 1);
    let floor = today - 364;
    let mut totals = BTreeMap::<i64, Totals>::new();
    if end > floor {
        scan(
            host,
            id,
            floor * DAY + offset,
            end * DAY + offset,
            None,
            |row| {
                let day = (row.data.started_at_ms - offset).div_euclid(DAY);
                totals.entry(day).or_default().add(
                    &row,
                    &Tokens::new(&row.data.tokens),
                    money(&row.data.cost),
                );
            },
        )
        .await?;
    }
    let earliest = totals.keys().next().copied();
    let first = earliest.unwrap_or(end);
    let start = (end - size).max(if before.is_none() { first } else { floor });
    let days: Vec<_> = (start..end)
        .rev()
        .map(|day| {
            let mut v = totals.remove(&day).unwrap_or_default().summary();
            v["day"] = json!(format_ymd(day));
            v
        })
        .collect();
    let more = first < start;
    Ok(
        json!({"days":days,"next_before":more.then(||format_ymd(start)),"has_more":more,
        "earliest_day":earliest.map(format_ymd),"total_days":end-first}),
    )
}

async fn heatmap(
    host: &HostClient,
    id: &str,
    now: i64,
    today: i64,
    midnight: i64,
) -> Result<Value, u16> {
    let start = midnight - (84 + weekday(today)) * DAY;
    let hours_start = midnight - 6 * DAY;
    let mut hours = vec![0.; 168];
    let mut days = vec![0.; ((midnight - start) / DAY + 1) as usize];
    scan(host, id, start, now + 1, None, |row| {
        if let Some(cost) = money(&row.data.cost) {
            let at = row.data.started_at_ms;
            days[((at - start) / DAY) as usize] += cost;
            if at >= hours_start {
                hours[((at - hours_start) / HOUR) as usize] += cost;
            }
        }
    })
    .await?;
    Ok(json!({"days_start_ms":start,"days":days,"hours_start_ms":hours_start,"hours":hours}))
}

fn item(row: &UsageRecordFact) -> Value {
    let d = &row.data;
    let cost = money(&d.cost);
    let source = match d.cost {
        UsageCost::Known { source, .. } => Some(source),
        UsageCost::Unavailable => None,
    };
    json!({
        "id":row.id,"started_at_ms":d.started_at_ms,"completed_at_ms":d.completed_at_ms,
        "latency_ms":d.completed_at_ms.map(|end|end-d.started_at_ms),
        "provider":d.provider,"requested_model":d.requested_model,"model":d.model,
        "endpoint":d.endpoint,"protocol":d.protocol,"operation":d.operation,"transport":d.client_transport,
        "service_tier":d.service_tier,"reasoning_effort":row.reasoning_effort,"request_kind":row.request_kind,
        "outcome":d.outcome,"failed":failed(d.outcome),"billing_pending":row.usage_counted && cost.is_none(),
        "cost":cost,"cost_source":source,"usage":Tokens::new(&d.tokens)
    })
}

async fn records(host: &HostClient, id: &str, query: &str, now: i64) -> Result<Value, u16> {
    let size = limit(query, 50, 100)?;
    let only_failed = match param(query, "filter").unwrap_or("all") {
        "all" => false,
        "failed" => true,
        _ => return Err(400),
    };
    let model = param(query, "model")
        .filter(|s| !s.is_empty())
        .map(decode)
        .transpose()?;
    let cursor = match (param(query, "before_ms"), param(query, "before_id")) {
        (None, None) => None,
        (Some(ms), Some(key)) => Some((ms.parse::<i64>().map_err(|_| 400u16)?, decode(key)?)),
        _ => return Err(400),
    };
    let mut end = cursor.as_ref().map_or(now + 1, |(ms, _)| ms.min(&now) + 1);
    let mut models = BTreeSet::new();
    let mut items = Vec::with_capacity(size + 1);
    let mut scanned_days = 0;
    for days in [7, 30, 90, 180] {
        let start = now - days * DAY;
        scanned_days = days;
        if start >= end {
            continue;
        }
        let mut recent = VecDeque::with_capacity(size + 1);
        scan(host, id, start, end, model.clone(), |row| {
            if cursor
                .as_ref()
                .is_some_and(|(ms, key)| (row.data.started_at_ms, &row.id) >= (*ms, key))
            {
                return;
            }
            if let Some(name) = &row.data.model {
                models.insert(name.to_owned());
            }
            if only_failed && !failed(row.data.outcome) {
                return;
            }
            if recent.len() == size + 1 {
                recent.pop_front();
            }
            recent.push_back(row);
        })
        .await?;
        items.extend(
            recent
                .iter()
                .rev()
                .take(size + 1 - items.len())
                .map(|r| item(r)),
        );
        if items.len() >= size {
            break;
        }
        end = start;
    }
    let more = items.len() > size || (items.len() == size && scanned_days < 180);
    items.truncate(size);
    let last = items.last().filter(|_| more);
    Ok(
        json!({"items":items,"models":models,"has_more":more,"scanned_days":scanned_days,
        "next_before_ms":last.map(|v|&v["started_at_ms"]),"next_before_id":last.map(|v|&v["id"])}),
    )
}

pub(super) async fn handle(
    host: &HostClient,
    member_id: &str,
    endpoint: &str,
    query: &str,
    now: i64,
) -> Result<Value, u16> {
    if endpoint == "/carpool-usage/api/records" {
        return records(host, member_id, query, now).await;
    }
    let offset = tz_offset(query)?;
    let today = (now - offset).div_euclid(DAY);
    let midnight = today * DAY + offset;
    match endpoint {
        "/carpool-usage/api/stats" => stats(host, member_id, query, now, midnight).await,
        "/carpool-usage/api/ledger" => ledger(host, member_id, query, today, offset).await,
        "/carpool-usage/api/heatmap" => heatmap(host, member_id, now, today, midnight).await,
        _ => Err(404),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_roundtrip() {
        for s in [
            "1969-12-31",
            "1970-01-01",
            "2000-02-29",
            "2024-02-29",
            "2026-12-29",
        ] {
            assert_eq!(format_ymd(parse_ymd(s).unwrap()), s);
        }
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(weekday(parse_ymd("2026-12-29").unwrap()), 1);
        assert_eq!(parse_ymd("2025-02-29"), Err(400));
    }

    #[test]
    fn midnight_and_monday() {
        let offset = tz_offset("tz_offset=-480").unwrap();
        assert_eq!(tz_offset(""), Ok(-8 * HOUR));
        let midnight = parse_ymd("2026-12-27").unwrap() * DAY + 16 * HOUR;
        let day = (midnight - offset).div_euclid(DAY);
        assert_eq!(format_ymd(day), "2026-12-28");
        assert_eq!(weekday(day), 0);
        assert_eq!(weekday((midnight - 1 - offset).div_euclid(DAY)), 6);
        assert_eq!(tz_offset("tz_offset=841"), Err(400));
    }

    #[test]
    fn percent_decode() {
        assert_eq!(decode("a%2Fb%2B+%E4%B8%AD").unwrap(), "a/b+ 中");
        assert_eq!(decode("%0"), Err(400));
    }

    #[test]
    fn tokens_and_cache() {
        let mut t = Tokens::new(&UsageTokens {
            input_tokens: Some(100.into()),
            output_tokens: Some(30.into()),
            cached_input_tokens: Some(60.into()),
            cache_write_input_tokens: Some(10.into()),
            reasoning_output_tokens: Some(20.into()),
            ..Default::default()
        });
        assert_eq!(t.total_tokens, 130);
        assert_eq!(t.uncached(), 30);
        t.cache_write_input_tokens = 50;
        assert_eq!(t.uncached(), 0);
    }
}
