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
