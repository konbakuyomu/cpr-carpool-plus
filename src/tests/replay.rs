use super::{context, decide, excluding, policies, schedule_request};
use crate::{
    domain::*,
    handlers::management::{self, Edit},
    ledger::{
        self, Completion, DAY, View, WEEK,
        cycle::{Cycle, Sample, capacity, cycles},
    },
};
use gateway_plugin_sdk::{
    ErrorCode,
    call::{data::QuotaHistorySample, policy::AccountScheduleDecision as Decision},
};
use serde_json::json;

fn sample(at: i64, used: f64, reset: i64) -> QuotaHistorySample {
    QuotaHistorySample {
        observed_at_ms: at,
        used_percent: used,
        reset_at_ms: Some(reset),
        plan_type: None,
    }
}

fn completed(id: &str, usd: Option<f64>) -> Completion<'_> {
    Completion {
        id,
        event: Some(id),
        member: "k",
        provider: "p",
        account: "one",
        at: 2,
        usd,
        model: None,
    }
}

fn observed(id: &str, at: i64) -> gateway_plugin_sdk::call::observation::RequestCompleted {
    serde_json::from_value(json!({
        "event_id":format!("{id}:terminal"), "request_id":id, "config_revision":1,
        "operation":"responses","client_key_id":"k","account_id":"one","provider":"p",
        "completed_at_ms":at,"terminal":{"outcome":"succeeded","send_state":"sent","attempt_count":1},
        "usage":{"cost":{"source":"calculated","status":"known","total":{"amount":"0.0041586","currency":"USD"}}}
    })).unwrap()
}

#[tokio::test]
async fn full_legacy_journal_accepts_new_completions_once_and_releases_holds() {
    let store = policies().await;
    let pool = store.get::<Pool>("pools", "a").await.unwrap().unwrap();
    let mut old = json!({"day":0,"entries":{}});
    for i in 0..1025 {
        old["entries"][format!("{i:036}")] = json!({"at":2,"account":"one","pool":"a","epoch":"epoch",
            "outside":false,"event":format!("e-{i}"),"usd":0.01});
    }
    let pad = 262_025 - serde_json::to_vec(&old).unwrap().len();
    for i in 0..1025 {
        old["entries"][format!("{i:036}")]["event"] = json!(format!(
            "e-{i}{}",
            "x".repeat(pad / 1025 + usize::from(i < pad % 1025))
        ));
    }
    assert_eq!(serde_json::to_vec(&old).unwrap().len(), 262_025);
    store
        .save("ledgers", "usage.1.k.p.0", &old, None)
        .await
        .unwrap();
    let id = "r".repeat(36);
    let (mut view, rev) = View::load(&store, "k", "p", true, 3).await.unwrap();
    assert!(
        view.reserve(&store, rev, &id, "a", &pool, 100.)
            .await
            .unwrap()
    );
    ledger::observe(&store, &observed(&id, 4)).await.unwrap();
    ledger::observe(&store, &observed(&id, 4)).await.unwrap();
    ledger::settle(
        &store,
        Completion {
            event: None,
            at: 4,
            ..completed(&id, Some(1.))
        },
    )
    .await
    .unwrap();
    let (view, _) = View::load(&store, "k", "p", true, 5).await.unwrap();
    assert_eq!(view.usage.len(), 1026);
    assert!(view.holds.is_empty());
    let balance = view.balance(&store, "a", &pool, 100.).await.unwrap();
    assert!((balance.consumed_usd - 10.2541586).abs() < 1e-9);
    assert!(
        ledger::recent(&store, "k", "p", WEEK + 4)
            .await
            .unwrap()
            .is_empty()
    );
    ledger::settle(
        &store,
        Completion {
            at: 9 * DAY + 1,
            ..completed("next", Some(1.))
        },
    )
    .await
    .unwrap();
    ledger::settle(&store, completed("late", Some(1.)))
        .await
        .unwrap();
    let rows = ledger::recent(&store, "k", "p", 9 * DAY + 3).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "next");
}

#[tokio::test]
async fn failed_write_releases_only_the_completed_hold_and_preserves_error() {
    let store = policies().await;
    let pool = store.get::<Pool>("pools", "a").await.unwrap().unwrap();
    for id in ["done", "running"] {
        let (mut view, rev) = View::load(&store, "k", "p", true, 1).await.unwrap();
        assert!(
            view.reserve(&store, rev, id, "a", &pool, 100.)
                .await
                .unwrap()
        );
    }
    store.reject_journal.set(true);
    let err = ledger::observe(&store, &observed("done", 2))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Capacity);
    let (view, _) = View::load(&store, "k", "p", true, 3).await.unwrap();
    assert!(!view.holds.contains_key("done"));
    assert!(view.holds.contains_key("running"));
    assert!(view.usage.is_empty());
    store.reject_journal.set(false);
    ledger::observe(&store, &observed("done", 2)).await.unwrap();
    assert_eq!(ledger::recent(&store, "k", "p", 3).await.unwrap().len(), 1);
}

#[tokio::test]
async fn multi_batch_backfill_keeps_one_charge_per_request_and_refreshes_unpriced() {
    let store = policies().await;
    let pool = store.get::<Pool>("pools", "a").await.unwrap().unwrap();
    let now = 21 * DAY + 50_000;
    let at = now - 100;
    let rows:Vec<Box<gateway_plugin_sdk::call::services::usage::UsageRecordFact>>=(0..3200).map(|i|{
        let mut row=json!({"id":format!("{i:036}"),"routing_group_refs":[],"recovered":false,"request_counted":true,"usage_counted":true,
            "data":{"client_key_ref":"k","account_ref":"one","provider":"p","operation":"responses","protocol":"openai","endpoint":"responses",
            "client_transport":"http","started_at_ms":at-2,"completed_at_ms":at,"outcome":"succeeded","tokens":{},
            "cost":{"kind":"known","source":"calculated","amount":"0.01","currency":"USD"}}});
        if i==2000{row["data"]["cost"]=json!({"kind":"unavailable"});}
        serde_json::from_value(row).unwrap()
    }).collect();
    for batch in rows.chunks(1024) {
        ledger::replay(&store, batch, now).await.unwrap();
    }
    let rows_before = ledger::recent(&store, "k", "p", now).await.unwrap();
    assert_eq!(rows_before.len(), 3200);
    assert_eq!(
        rows_before.iter().filter(|(_, c)| c.usd.is_none()).count(),
        1
    );
    let priced = format!("{:036}", 2000);
    ledger::settle(
        &store,
        Completion {
            at,
            ..completed(&priced, Some(0.01))
        },
    )
    .await
    .unwrap();
    for batch in rows.rchunks(751) {
        ledger::replay(&store, batch, now).await.unwrap();
    }
    let cycle = Cycle {
        capacity: 100.,
        reset: now + DAY,
        used: 3.,
        last_tick: at - 1,
        ..Cycle::default()
    };
    store
        .save("ledgers", "active.one.epoch", &cycle, None)
        .await
        .unwrap();
    ledger::settle(
        &store,
        Completion {
            at: now - DAY,
            ..completed("previous", Some(7.))
        },
    )
    .await
    .unwrap();
    let (all, _) = View::load(&store, "k", "p", true, now).await.unwrap();
    let (hot, _) = View::for_pool(&store, "k", &pool, true, now).await.unwrap();
    assert_eq!(all.usage.len(), 3201);
    assert_eq!(hot.usage.len(), 3200);
    assert_eq!(
        hot.usage
            .iter()
            .map(|(id, _)| id)
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        3200
    );
    for v in [all, hot] {
        let balance = v.balance(&store, "a", &pool, 100.).await.unwrap();
        assert!((balance.remaining_usd.unwrap() - 65.).abs() < 1e-7);
    }
}

#[tokio::test]
async fn prorate_external_and_reset() {
    let store = policies().await;
    ledger::settle(&store, completed("first", Some(3.)))
        .await
        .unwrap();
    ledger::settle(&store, completed("second", Some(1.)))
        .await
        .unwrap();
    let rows = ledger::recent(&store, "k", "p", 10).await.unwrap();
    let (cycles, _) = cycles(
        vec![
            sample(1, 0., WEEK),
            sample(3, 4., WEEK),
            sample(4, 6., WEEK),
            sample(WEEK + 1, 0., WEEK * 2),
        ],
        &[("x", &rows[0].1), ("y", &rows[1].1)],
    );
    assert_eq!(cycles.len(), 2);
    assert_eq!(cycles[0].attributed["x"], 3.);
    assert_eq!(cycles[0].attributed["y"], 1.);
    assert_eq!(cycles[0].unattributed_external, 2.);
    assert!(cycles[1].attributed.is_empty());
}

#[tokio::test]
async fn nonzero_baseline_reports_existing_cost_without_assigning_unknown_quota() {
    let store = policies().await;
    ledger::settle(&store, completed("a", Some(5.)))
        .await
        .unwrap();
    let rows = ledger::recent(&store, "k", "p", 4).await.unwrap();
    let (history, _) = cycles(vec![sample(3, 17., WEEK)], &[("k", &rows[0].1)]);
    assert_eq!(history[0].priced_usd.as_ref().unwrap().get("k"), Some(&5.));
    assert!(history[0].attributed.is_empty());
    assert!(history[0].pending_usd.is_empty());
}

#[tokio::test]
async fn a_large_midweek_jump_cannot_be_assigned_to_a_small_local_request() {
    let store = policies().await;
    for (id, at, usd) in [("a", 2, 0.35), ("b", 3, 1.35), ("c", 4, 2.)] {
        ledger::settle(
            &store,
            Completion {
                at,
                ..completed(id, Some(usd))
            },
        )
        .await
        .unwrap();
    }
    let rows = ledger::recent(&store, "k", "p", 5).await.unwrap();
    let charges: Vec<_> = rows.iter().map(|(id, x)| (id.as_str(), x)).collect();
    let (mut history, _) = cycles(
        vec![
            sample(1, 8., WEEK),
            sample(2, 16., WEEK),
            sample(3, 18., WEEK),
            sample(4, 19., WEEK),
        ],
        &charges,
    );
    let c = &mut history[0];
    c.apply_capacity(200.);
    assert!((c.attributed["a"] - 0.175).abs() < 1e-8);
    assert!((c.attributed["b"] - 0.675).abs() < 1e-8);
    assert_eq!(c.attributed["c"], 1.);
    assert!((c.unattributed_external - 9.15).abs() < 1e-8);
    assert_eq!(c.used, 19.);
}

#[tokio::test]
async fn opening_partial_percent_charges_only_priced_usage_and_keeps_pool_limit() {
    let store = policies().await;
    let pool = store.get::<Pool>("pools", "a").await.unwrap().unwrap();
    for (id, at, usd) in [("a", 1, 1.), ("b", 2, 3.), ("c", 2, 2.), ("d", 3, 20.)] {
        ledger::settle(
            &store,
            Completion {
                at,
                ..completed(id, Some(usd))
            },
        )
        .await
        .unwrap();
    }
    let rows = ledger::recent(&store, "k", "p", 4).await.unwrap();
    let charges: Vec<_> = rows
        .iter()
        .map(|(id, x)| (if id == "c" { "other" } else { "k" }, x))
        .collect();
    let (mut history, _) = cycles(
        vec![
            sample(1, 0., WEEK),
            sample(2, 1., WEEK),
            sample(3, 2., WEEK),
        ],
        &charges,
    );
    let c = &mut history[0];
    c.apply_capacity(2000.);
    store
        .save("ledgers", "active.one.epoch", c, None)
        .await
        .unwrap();
    let (view, _) = View::for_pool(&store, "k", &pool, false, 4).await.unwrap();
    let balance = view.balance(&store, "a", &pool, 25.).await.unwrap();
    assert!((balance.consumed_usd - 24.).abs() < 1e-8);
    assert_eq!(balance.allocated_usd, Some(500.));
    assert_eq!(balance.remaining_usd, Some(476.));
    assert!((c.attributed["other"] - 0.1).abs() < 1e-8);
    assert!((c.unattributed_external - 0.7).abs() < 1e-8);
    assert_eq!(c.used, 2.);
}

#[tokio::test]
async fn pool_deducts_shared_pending_but_member_only_pays_own_usage() {
    let store = policies().await;
    let pool = store.get::<Pool>("pools", "a").await.unwrap().unwrap();
    for (id, at, usd) in [("a", 2, 2.), ("b", 3, 3.), ("c", 4, 1.)] {
        ledger::settle(
            &store,
            Completion {
                at,
                ..completed(id, Some(usd))
            },
        )
        .await
        .unwrap();
    }
    let rows = ledger::recent(&store, "k", "p", 4).await.unwrap();
    let other: ledger::Charge = serde_json::from_value(json!({
        "at": 3, "account":"one", "epoch":"epoch", "pool":"a", "usd":5.
    }))
    .unwrap();
    let mut charges: Vec<_> = rows
        .iter()
        .filter(|(_, x)| x.at <= 3)
        .map(|(_, x)| ("k", x))
        .collect();
    charges.push(("other", &other));
    let (mut history, _) = cycles(vec![sample(1, 0., WEEK), sample(2, 1., WEEK)], &charges);
    let c = &mut history[0];
    c.apply_capacity(100.);
    store
        .save("ledgers", "active.one.epoch", c, None)
        .await
        .unwrap();
    let (view, _) = View::for_pool(&store, "k", &pool, true, 4).await.unwrap();
    let balance = view.balance(&store, "a", &pool, 25.).await.unwrap();
    assert_eq!(balance.remaining_usd, Some(90.));
    assert_eq!(balance.consumed_usd, 5.);
    let fields = serde_json::to_value(&balance).unwrap();
    assert_eq!(fields["priced_usd"], 6.);
    assert_eq!(fields["pool_remaining_usd"], 90.);
    assert_eq!(fields["pending_usd"], 4.);
}

#[tokio::test]
async fn mixed_tick_is_unattributed_and_skipped_by_capacity_samples() {
    let store = policies().await;
    for (id, at, usd) in [
        ("a", 2, Some(1.)),
        ("b", 3, Some(1.)),
        ("c", 4, Some(10.)),
        ("d", 4, None),
        ("e", 5, Some(1.)),
        ("f", 6, Some(1.)),
    ] {
        ledger::settle(
            &store,
            Completion {
                at,
                ..completed(id, usd)
            },
        )
        .await
        .unwrap();
    }
    let rows = ledger::recent(&store, "k", "p", 6).await.unwrap();
    let charges: Vec<_> = rows
        .iter()
        .map(|(id, x)| (if id == "d" { "y" } else { "x" }, x))
        .collect();
    let (history, samples) = cycles(
        vec![
            sample(1, 0., WEEK),
            sample(2, 1., WEEK),
            sample(3, 2., WEEK),
            sample(4, 6., WEEK),
            sample(5, 7., WEEK),
            sample(6, 8., WEEK),
        ],
        &charges,
    );
    let cycle = &history[0];
    assert_eq!((cycle.used, cycle.last_tick), (8., 6));
    assert_eq!(cycle.unattributed_external, 4.);
    assert_eq!(cycle.attributed.len(), 1);
    assert_eq!(cycle.attributed["x"], 4.);
    assert_eq!(samples.len(), 1);
    assert_eq!((samples[0].at, samples[0].usd), (6, 100.));
}

#[test]
fn capacity_blends_new_evidence_and_ignores_isolated_spikes() {
    let now = 60 * DAY;
    let mut history = vec![Sample { at: now, usd: 160. }; 8];
    let initial = capacity(&history, now, 100.);
    assert!((initial - 110.).abs() < 1e-8);
    history[0].usd = 9000.;
    assert!((capacity(&history, now, 100.) - initial).abs() < 1e-8);
    history.extend(vec![Sample { at: now, usd: 160. }; 5]);
    assert!((capacity(&history, now, 100.) - 160.).abs() < 1e-8);
    let points = (0..20).map(|i| sample(i, i as f64, WEEK)).collect();
    let (cycles, samples) = cycles(points, &[]);
    assert_eq!(cycles[0].unattributed_external, 19.);
    assert!(samples.is_empty());
}

#[test]
fn capacity_uses_weighted_history_and_idle_slides() {
    let now = 60 * DAY;
    let mut samples = vec![
        Sample {
            at: now - 55 * DAY,
            usd: 130.
        };
        8
    ];
    samples.extend(vec![Sample { at: now, usd: 100. }; 5]);
    assert_eq!(capacity(&samples, now, 104.), 100.);
    assert_eq!(capacity(&samples, now + 57 * DAY, 104.), 104.);
    let (history, _) = cycles(
        vec![sample(1, 0., WEEK), sample(70000, 0., WEEK + 70000)],
        &[],
    );
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].reset, WEEK + 70000);
}

#[tokio::test]
async fn session_keeps_pool_when_first_pool_recovers() {
    let store = policies().await;
    let cache = DecisionCache::default();
    cache.insert("r".into(), context());
    let mut req = schedule_request();
    let second = excluding(&["one", "three", "other"]);
    assert_eq!(decide(&store, &cache, &req).await, second);
    assert_eq!(
        store
            .get::<serde_json::Value>("sessions", "k.p.s")
            .await
            .unwrap()
            .unwrap(),
        json!({"pool_id":"b"})
    );
    req.candidates[0].quota_remaining_rank = Some(100);
    req.candidates[1].session_bound = true;
    req.request_id = "next".into();
    cache.insert("next".into(), context());
    assert_eq!(decide(&store, &cache, &req).await, second);
    req.candidates[1].session_bound = false;
    req.candidates[0].available = false;
    cache.insert(
        "next".into(),
        RequestDecisionContext {
            session_id: Some("fresh".into()),
            ..context()
        },
    );
    assert_eq!(
        decide(&store, &cache, &req).await,
        excluding(&["two", "three", "other"])
    );
}

#[tokio::test]
async fn session_binding_is_scoped_by_member_and_provider() {
    let store = policies().await;
    let cache = DecisionCache::default();
    let mut request = schedule_request();
    cache.insert("r".into(), context());
    assert_eq!(
        decide(&store, &cache, &request).await,
        excluding(&["one", "three", "other"])
    );

    store
        .save("members", "second", &super::member(), None)
        .await
        .unwrap();
    request.request_id = "second".into();
    request.candidates[0].quota_remaining_rank = Some(10);
    cache.insert(
        "second".into(),
        RequestDecisionContext {
            client_key_id: "second".into(),
            ..context()
        },
    );
    assert_eq!(
        decide(&store, &cache, &request).await,
        excluding(&["two", "three", "other"])
    );

    let mut pool = super::pool("three");
    pool["provider_id"] = json!("q");
    store.save("pools", "c", &pool, Some(1)).await.unwrap();
    request.provider = "q".into();
    request.request_id = "other".into();
    cache.insert("other".into(), context());
    assert_eq!(
        decide(&store, &cache, &request).await,
        excluding(&["one", "two", "other"])
    );
    for (key, pool) in [("k.p.s", "b"), ("second.p.s", "a"), ("k.q.s", "c")] {
        let binding = store
            .get::<serde_json::Value>("sessions", key)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(binding["pool_id"], pool);
    }
}

#[tokio::test]
async fn invalid_fast_policies_fail_closed_and_cannot_be_saved() {
    let store = policies().await;
    for allowed in [false, true] {
        for mode in ["disabled", "default", "enabled", "timed"] {
            for until_ms in [None, Some(10)] {
                let mut value = super::member();
                value["fast_policy"] = json!({"allowed":allowed,"mode":mode,"until_ms":until_ms});
                let fast: FastPolicy =
                    serde_json::from_value(value["fast_policy"].clone()).unwrap();
                if matches!(
                    (allowed, mode, until_ms),
                    (false, "disabled", None)
                        | (true, "default" | "enabled", None)
                        | (true, "timed", Some(_))
                ) {
                    assert_eq!(fast.validate(), Ok(()));
                    continue;
                }
                assert!(fast.validate().is_err());
                assert_eq!(fast.effective(1), "disabled");
                let edit = Edit {
                    id: "k".into(),
                    version: 1,
                    value,
                };
                assert_eq!(
                    management::write(&store, "members", edit, 1)
                        .await
                        .unwrap_err()
                        .code,
                    ErrorCode::InvalidInput
                );
            }
        }
    }
}

#[tokio::test]
async fn member_write_validates_pool_allocations() {
    let store = policies().await;
    for allocations in [
        json!([{"pool_id":"missing","share_percent":10}]),
        json!([{"pool_id":"a","share_percent":10},{"pool_id":"a","share_percent":20}]),
        json!([{"pool_id":"a","share_percent":-0.1}]),
        json!([{"pool_id":"a","share_percent":100.1}]),
        json!([{"pool_id":"a","share_percent":null}]),
    ] {
        let mut value = super::member();
        value["pool_allocations"] = allocations;
        let edit = Edit {
            id: "k".into(),
            version: 1,
            value,
        };
        assert_eq!(
            management::write(&store, "members", edit, 1)
                .await
                .unwrap_err()
                .code,
            ErrorCode::InvalidInput
        );
    }
}

#[tokio::test]
async fn unpriced_models_pass_and_pricing_is_one_way_by_id_or_event() {
    let store = policies().await;
    let cache = DecisionCache::default();
    cache.insert("r".into(), context());
    let mut req = schedule_request();
    for model in ["gpt-image-2.6", "brand-new-model"] {
        req.model = Some(model.into());
        assert_eq!(
            decide(&store, &cache, &req).await,
            excluding(&["one", "three", "other"])
        );
    }
    for id in ["first", "second"] {
        ledger::settle(
            &store,
            Completion {
                model: Some("new"),
                ..completed(id, None)
            },
        )
        .await
        .unwrap();
    }
    assert_ne!(decide(&store, &cache, &req).await, Decision::Reject);
    for entry in [
        Completion {
            event: None,
            ..completed("first", Some(2.))
        },
        Completion {
            id: "other",
            ..completed("second", Some(3.))
        },
        completed("first", None),
        completed("second", Some(9.)),
    ] {
        ledger::settle(&store, entry).await.unwrap();
    }
    let rows = ledger::recent(&store, "k", "p", 10).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].1.usd, Some(2.));
    assert_eq!(rows[1].1.usd, Some(3.));
    assert!(rows.iter().all(|(_, x)| x.model.is_none()));
    let (member, rev) = store
        .read::<serde_json::Value>("members", "k")
        .await
        .unwrap();
    assert_eq!(member.unwrap(), super::member());
    assert_eq!(rev, Some(1));
}

#[tokio::test]
async fn independent_resets_weighted_balance_and_epoch_rotation() {
    let store = policies().await;
    let mut pool = store.get::<Pool>("pools", "a").await.unwrap().unwrap();
    pool.account_epochs.insert("other".into(), "1".into());
    for (id, cap, reset) in [("one.epoch", 100., 10), ("other.1", 300., 20)] {
        let cycle = Cycle {
            reset,
            capacity: cap,
            used: 20.,
            attributed: [("k".into(), 20.)].into(),
            ..Cycle::default()
        };
        store
            .save("ledgers", &format!("active.{id}"), &cycle, None)
            .await
            .unwrap();
    }
    let (mut view, _) = View::load(&store, "k", "p", false, 9).await.unwrap();
    assert_eq!(
        view.balance(&store, "a", &pool, 50.)
            .await
            .unwrap()
            .remaining_usd,
        Some(120.)
    );
    view.now = 10;
    assert_eq!(
        view.balance(&store, "a", &pool, 50.)
            .await
            .unwrap()
            .remaining_usd,
        Some(140.)
    );
    pool.account_epochs.insert("other".into(), "2".into());
    assert_eq!(
        view.balance(&store, "a", &pool, 50.)
            .await
            .unwrap()
            .remaining_usd,
        Some(100.)
    );
}

#[tokio::test]
async fn concurrent_holds_and_rolling_window() {
    let store = policies().await;
    let pool = store.get::<Pool>("pools", "a").await.unwrap().unwrap();
    let (mut a, rev) = View::load(&store, "k", "p", false, 1).await.unwrap();
    let (mut b, rev2) = View::load(&store, "k", "p", false, 1).await.unwrap();
    let (x, y) = tokio::join!(
        a.reserve(&store, rev, "x", "a", &pool, 0.25),
        b.reserve(&store, rev2, "y", "a", &pool, 0.25)
    );
    assert!(x.unwrap());
    assert_eq!(y.unwrap_err().code, ErrorCode::Conflict);
    let (mut fresh, v) = View::load(&store, "k", "p", false, 1).await.unwrap();
    assert!(
        !fresh
            .reserve(&store, v, "z", "a", &pool, 0.25)
            .await
            .unwrap()
    );
    ledger::release(&store, None, 400_000).await.unwrap();
    let mut rolling = store.get::<Pool>("pools", "b").await.unwrap().unwrap();
    rolling.metering_mode = MeteringMode::UsdRolling7d;
    ledger::settle(
        &store,
        Completion {
            account: "two",
            ..completed("pro", Some(2.))
        },
    )
    .await
    .unwrap();
    ledger::settle(&store, completed("plus", Some(4.)))
        .await
        .unwrap();
    let (view, _) = View::load(&store, "k", "p", false, WEEK + 1).await.unwrap();
    assert!(view.holds.is_empty());
    let plus = view.balance(&store, "a", &pool, 50.).await.unwrap();
    let pro = view.balance(&store, "b", &rolling, 25.).await.unwrap();
    assert_eq!(
        (plus.allocated_usd, plus.consumed_usd, plus.remaining_usd),
        (Some(50.), 4., Some(46.))
    );
    assert_eq!(
        (pro.allocated_usd, pro.consumed_usd, pro.remaining_usd),
        (Some(25.), 2., Some(23.))
    );
    let (view, _) = View::load(&store, "k", "p", false, WEEK + 2).await.unwrap();
    assert_eq!(
        view.balance(&store, "b", &rolling, 25.)
            .await
            .unwrap()
            .consumed_usd,
        0.
    );
}

#[tokio::test]
async fn insufficient_reserve_advances_to_next_pool() {
    let store = policies().await;
    let cache = DecisionCache::default();
    cache.insert(
        "r".into(),
        RequestDecisionContext {
            session_id: None,
            ..context()
        },
    );
    let mut req = schedule_request();
    req.candidates[0].quota_remaining_rank = Some(10);
    let cycle = Cycle {
        capacity: 100.,
        reset: WEEK,
        used: 49.9,
        last_tick: 1,
        attributed: [("k".into(), 49.9)].into(),
        ..Cycle::default()
    };
    store
        .save("ledgers", "active.one.epoch", &cycle, None)
        .await
        .unwrap();
    assert_eq!(
        decide(&store, &cache, &req).await,
        excluding(&["one", "three", "other"])
    );
    ledger::settle(
        &store,
        Completion {
            account: "two",
            ..completed("pro", Some(25.))
        },
    )
    .await
    .unwrap();
    assert_eq!(
        crate::handlers::scheduler::schedule(&store, &cache, &req, 3)
            .await
            .unwrap(),
        excluding(&["one", "two", "other"])
    );
    let (view, _) = View::load(&store, "k", "p", false, WEEK).await.unwrap();
    let pool = store.get::<Pool>("pools", "a").await.unwrap().unwrap();
    assert_eq!(
        view.balance(&store, "a", &pool, 50.)
            .await
            .unwrap()
            .remaining_usd,
        Some(50.)
    );
}

#[tokio::test]
async fn owner_and_unlimited_ignore_zero_share_but_record_costs() {
    for owner in [true, false] {
        let store = policies().await;
        let mut member = super::member();
        member["is_owner"] = json!(owner);
        member["pool_allocations"] = json!([{"pool_id":"b","share_percent":0}]);
        store.save("members", "k", &member, Some(1)).await.unwrap();
        let mut pool = store.get::<Pool>("pools", "b").await.unwrap().unwrap();
        if !owner {
            pool.metering_mode = MeteringMode::Unlimited;
            store.save("pools", "b", &pool, Some(1)).await.unwrap();
        }
        let cache = DecisionCache::default();
        cache.insert("r".into(), context());
        assert_eq!(
            decide(&store, &cache, &schedule_request()).await,
            excluding(&["one", "three", "other"])
        );
        ledger::settle(
            &store,
            Completion {
                account: "two",
                ..completed("r", Some(7.))
            },
        )
        .await
        .unwrap();
        ledger::release(&store, Some("r"), 3).await.unwrap();
        let (view, _) = View::load(&store, "k", "p", owner, 3).await.unwrap();
        let balance = view.balance(&store, "b", &pool, 0.).await.unwrap();
        assert_eq!(balance.consumed_usd, 7.);
        assert_eq!(balance.allocated_usd, owner.then_some(100.));
        assert_eq!(balance.remaining_usd, owner.then_some(93.));
    }
}
