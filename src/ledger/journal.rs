//! A day occupies one of nine reusable slots. Only the tail accepts inserts.
//! Publish the link before writing a new page, so interrupted writes are discoverable.
use super::{Charge, Completion, DAY, WEEK};
use crate::domain::{MemberPolicy, PolicyStore, Pool};
use gateway_plugin_sdk::{ErrorCode, PluginFault};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, btree_map::Entry};

const PAGE_TARGET: usize = 192 * 1024;
const FIRST_ROWS: usize = 256;
const NEXT_ROWS: usize = 1024;

type Rows = BTreeMap<String, Charge>;

// The original first page stays readable. Overflow pages store repeated routing
// fields once per group. A missing event is distinct from a terminal event.
#[derive(Default, Deserialize, Serialize)]
struct Page {
    day: i64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    entries: Rows,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    groups: Vec<Group>,
    #[serde(default)]
    more: bool,
}

#[derive(Deserialize, Serialize)]
struct Group {
    account: String,
    pool: String,
    epoch: String,
    outside: bool,
    rows: BTreeMap<String, Packed>,
}

#[derive(Deserialize, Serialize)]
struct Packed(i64, Option<f64>, Option<String>, Option<String>);

impl Page {
    fn unpack(mut self) -> Self {
        for g in self.groups.drain(..) {
            for (id, Packed(at, usd, model, event)) in g.rows {
                let event = event.map(|e| {
                    if e.is_empty() {
                        format!("{id}:terminal")
                    } else {
                        e
                    }
                });
                self.entries.insert(
                    id,
                    Charge {
                        at,
                        usd,
                        model,
                        event,
                        account: g.account.clone(),
                        pool: g.pool.clone(),
                        epoch: g.epoch.clone(),
                        outside: g.outside,
                    },
                );
            }
        }
        self
    }
    fn pack(mut self) -> Self {
        let mut groups = BTreeMap::<_, BTreeMap<_, _>>::new();
        for (id, x) in std::mem::take(&mut self.entries) {
            let route = (x.account, x.pool, x.epoch, x.outside);
            let event = x.event.map(|e| {
                if e.strip_suffix(":terminal") == Some(id.as_str()) {
                    String::new()
                } else {
                    e
                }
            });
            groups
                .entry(route)
                .or_default()
                .insert(id, Packed(x.at, x.usd, x.model, event));
        }
        self.groups = groups
            .into_iter()
            .map(|((account, pool, epoch, outside), rows)| Group {
                account,
                pool,
                epoch,
                outside,
                rows,
            })
            .collect();
        self
    }
}

fn key(member: &str, provider: &str, day: i64, part: usize) -> String {
    let root = format!(
        "usage.{}.{}.{}.{}",
        member.len(),
        member,
        provider,
        day.rem_euclid(9)
    );
    if part == 0 {
        root
    } else {
        format!("{root}.{part}")
    }
}

pub async fn recent(
    store: &impl PolicyStore,
    member: &str,
    provider: &str,
    now: i64,
) -> Result<Vec<(String, Charge)>, PluginFault> {
    since(store, member, provider, now - WEEK, now).await
}

pub(super) async fn since(
    store: &impl PolicyStore,
    member: &str,
    provider: &str,
    after: i64,
    now: i64,
) -> Result<Vec<(String, Charge)>, PluginFault> {
    let mut usage = vec![];
    for day in after.max(now - WEEK) / DAY..=now / DAY {
        for part in 0.. {
            let Some(page) = store
                .get::<Page>("ledgers", &key(member, provider, day, part))
                .await?
                .filter(|p| p.day == day)
            else {
                break;
            };
            let more = page.more;
            usage.extend(
                page.unpack()
                    .entries
                    .into_iter()
                    .filter(|(_, x)| x.at > after.max(now - WEEK) && x.at <= now),
            );
            if !more {
                break;
            }
        }
    }
    Ok(usage)
}

struct Route {
    pool: String,
    epoch: String,
    since: i64,
}

async fn route(store: &impl PolicyStore, x: &Completion<'_>) -> Result<Option<Route>, PluginFault> {
    let Some(member) = store.get::<MemberPolicy>("members", x.member).await? else {
        return Ok(None);
    };
    for allocation in member.effective_allocations() {
        let id = allocation.pool_id;
        if let Some(pool) = store.get::<Pool>("pools", &id).await?
            && pool.provider_id == x.provider
            && let Some(epoch) = pool.account_epochs.get(x.account)
        {
            let since = store
                .get::<serde_json::Value>("ledgers", &format!("epoch.{}", x.account))
                .await?
                .and_then(|v| v["since"].as_i64())
                .unwrap_or(0);
            return Ok(Some(Route {
                pool: id,
                epoch: epoch.clone(),
                since,
            }));
        }
    }
    Ok(None)
}

fn already_posted(rows: &mut Rows, x: &Completion<'_>, dirty: &mut bool) -> bool {
    let existing = match rows.get_mut(x.id) {
        Some(entry) => Some(entry),
        None => x.event.and_then(|event| {
            rows.values_mut()
                .find(|v| v.event.as_deref() == Some(event))
        }),
    };
    let Some(entry) = existing else { return false };
    if entry.usd.is_none() && x.usd.is_some() {
        entry.usd = x.usd;
        entry.model = None;
        *dirty = true;
    }
    true
}

fn bytes(value: &impl Serialize) -> Result<usize, PluginFault> {
    serde_json::to_vec(value)
        .map(|v| v.len())
        .map_err(|e| PluginFault::new(ErrorCode::InvalidInput, e.to_string()))
}

// A conflict restarts the day, including already committed pages. Checking the
// request/event before appending makes these partial retries idempotent.
async fn write_day(
    store: &impl PolicyStore,
    day: i64,
    rows: &[Completion<'_>],
) -> Result<(), PluginFault> {
    let mut pending = rows.to_vec();
    let mut routes = BTreeMap::new();
    for part in 0.. {
        let k = key(rows[0].member, rows[0].provider, day, part);
        let (old, rev) = store.read::<Page>("ledgers", &k).await?;
        if old.as_ref().is_some_and(|p| p.day > day) {
            return Ok(());
        }
        let mut page = old
            .filter(|p| p.day == day)
            .unwrap_or_else(|| Page {
                day,
                ..Default::default()
            })
            .unpack();
        let mut dirty = false;
        if !page.more {
            let limit = if part == 0 { FIRST_ROWS } else { NEXT_ROWS };
            let mut size = bytes(&page)?;
            let mut consumed = 0;
            for x in &pending {
                if already_posted(&mut page.entries, x, &mut dirty) {
                    consumed += 1;
                    continue;
                }
                if let Entry::Vacant(slot) = routes.entry(x.account) {
                    slot.insert(route(store, x).await?);
                }
                let Some(route) = routes[x.account].as_ref().filter(|r| x.at >= r.since) else {
                    consumed += 1;
                    continue;
                };
                let charge = Charge {
                    event: x.event.map(str::to_owned),
                    at: x.at,
                    usd: x.usd,
                    model: x.model.filter(|_| x.usd.is_none()).map(str::to_owned),
                    account: x.account.into(),
                    pool: route.pool.clone(),
                    epoch: route.epoch.clone(),
                    outside: false,
                };
                size += bytes(&(x.id, &charge))?;
                if page.entries.len() >= limit || size > PAGE_TARGET {
                    if page.entries.is_empty() {
                        return Err(PluginFault::new(
                            ErrorCode::Capacity,
                            "usage record too large",
                        ));
                    }
                    page.more = true;
                    dirty = true;
                    break;
                }
                page.entries.insert(x.id.into(), charge);
                dirty = true;
                consumed += 1;
            }
            pending.drain(..consumed);
        }
        // Check the entire remainder, including duplicates later in the batch
        // and rows posted by another writer before this page filled.
        pending.retain(|x| !already_posted(&mut page.entries, x, &mut dirty));
        if dirty {
            let stored = if part == 0 { page } else { page.pack() };
            store.save("ledgers", &k, &stored, rev).await?;
        }
        if pending.is_empty() {
            break;
        }
    }
    Ok(())
}

pub(super) async fn post<'a>(
    store: &impl PolicyStore,
    rows: impl IntoIterator<Item = Completion<'a>>,
) -> Result<(), PluginFault> {
    let mut days = BTreeMap::<_, Vec<_>>::new();
    for x in rows {
        days.entry((x.member, x.provider, x.at / DAY))
            .or_default()
            .push(x);
    }
    for ((_, _, day), items) in days {
        for retry in 0..3 {
            match write_day(store, day, &items).await {
                Err(e) if e.code == ErrorCode::Conflict && retry < 2 => continue,
                result => {
                    result?;
                    break;
                }
            }
        }
    }
    Ok(())
}
