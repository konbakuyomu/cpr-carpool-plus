use super::{context, decide, excluding, policies, prices, schedule_request};
use crate::{
    domain::*,
    handlers::management::{self, Edit},
    ledger::{
        self, Completion, DAY, View, WEEK,
        cycle::{Cycle, Sample, capacity, cycles},
    },
    pricing::Matrix,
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
        &[("x", &rows[0]), ("y", &rows[1])],
    );
    assert_eq!(cycles.len(), 2);
    assert_eq!(cycles[0].attributed["x"], 3.);
    assert_eq!(cycles[0].attributed["y"], 1.);
    assert_eq!(cycles[0].unattributed_external, 2.);
    assert!(cycles[1].attributed.is_empty());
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
async fn backup_continues_and_busy_primary_waits() {
    let store = policies().await;
    let cache = DecisionCache::default();
    cache.insert("r".into(), context());
    let mut req = schedule_request();
    let backup = excluding(&["one", "three", "other"]);
    assert_eq!(decide(&store, &cache, &req).await, backup);
    assert_eq!(
        store
            .get::<serde_json::Value>("sessions", "s")
            .await
            .unwrap()
            .unwrap(),
        json!({"pool_id":"b","is_backup":true})
    );
    req.candidates[0].quota_remaining_rank = Some(100);
    req.candidates[1].session_bound = true;
    req.request_id = "next".into();
    cache.insert(
        "next".into(),
        RequestDecisionContext {
            has_turn_state: true,
            ..context()
        },
    );
    assert_eq!(decide(&store, &cache, &req).await, backup);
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
async fn price_and_pending_fail_closed_until_admin_release() {
    let store = policies().await;
    let cache = DecisionCache::default();
    cache.insert("r".into(), context());
    let mut req = schedule_request();
    req.model = Some("missing".into());
    assert_eq!(decide(&store, &cache, &req).await, Decision::Reject);
    let matrix: Matrix = serde_json::from_value(prices()).unwrap();
    let probes = matrix.rows[0].probes("default");
    assert_eq!(probes.len(), 2);
    for p in probes {
        assert_eq!(json!(p.tokens)["image_input_tokens"], "0");
        assert_eq!(json!(p.tokens)["image_output_tokens"], "0");
    }
    req.model = Some("model".into());
    ledger::settle(&store, completed("unknown", None))
        .await
        .unwrap();
    assert_eq!(decide(&store, &cache, &req).await, Decision::Reject);
    let release = |version| Edit {
        id: "k".into(),
        version,
        value: json!({"release":{"pool_id":"a","request_id":"unknown"}}),
    };
    assert_eq!(
        management::write(&store, "billing", release(1), 3)
            .await
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    management::write(&store, "billing", release(2), 3)
        .await
        .unwrap();
    ledger::settle(&store, completed("unknown", None))
        .await
        .unwrap();
    assert_ne!(decide(&store, &cache, &req).await, Decision::Reject);
    assert!(
        store
            .get::<serde_json::Value>("audit", "0")
            .await
            .unwrap()
            .is_some()
    );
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
    let member = store
        .get::<MemberPolicy>("members", "k")
        .await
        .unwrap()
        .unwrap();
    let (mut view, _) = View::load(&store, "k", "p", &member.provider_policies["p"], 9)
        .await
        .unwrap();
    assert_eq!(
        view.balance(&store, "a", &pool)
            .await
            .unwrap()
            .remaining_usd,
        Some(120.)
    );
    view.now = 10;
    assert_eq!(
        view.balance(&store, "a", &pool)
            .await
            .unwrap()
            .remaining_usd,
        Some(140.)
    );
    pool.account_epochs.insert("other".into(), "2".into());
    assert_eq!(
        view.balance(&store, "a", &pool)
            .await
            .unwrap()
            .remaining_usd,
        Some(100.)
    );
}

#[tokio::test]
async fn concurrent_holds_and_outside_window() {
    let store = policies().await;
    let mut m = store
        .get::<MemberPolicy>("members", "k")
        .await
        .unwrap()
        .unwrap();
    let p = m.provider_policies.get_mut("p").unwrap();
    p.share_percent = 0.25;
    p.outside_pool_rolling_7d_usd_limit = Some(2.);
    let pool = store.get::<Pool>("pools", "a").await.unwrap().unwrap();
    let (mut a, rev) = View::load(&store, "k", "p", p, 1).await.unwrap();
    let (mut b, rev2) = View::load(&store, "k", "p", p, 1).await.unwrap();
    let (x, y) = tokio::join!(
        a.reserve(&store, rev, "x", "a", &pool),
        b.reserve(&store, rev2, "y", "a", &pool)
    );
    assert!(x.unwrap());
    assert_eq!(y.unwrap_err().code, ErrorCode::Conflict);
    let (mut fresh, v) = View::load(&store, "k", "p", p, 1).await.unwrap();
    assert!(!fresh.reserve(&store, v, "z", "a", &pool).await.unwrap());
    ledger::release(&store, None, 400_000).await.unwrap();
    ledger::settle(
        &store,
        Completion {
            account: "two",
            ..completed("outside", Some(2.))
        },
    )
    .await
    .unwrap();
    let (view, _) = View::load(&store, "k", "p", p, WEEK + 1).await.unwrap();
    assert!(view.holds.is_empty());
    assert_eq!(
        view.balance(&store, "a", &pool)
            .await
            .unwrap()
            .outside_remaining_usd,
        Some(0.)
    );
    let (view, _) = View::load(&store, "k", "p", p, WEEK + 2).await.unwrap();
    assert_eq!(
        view.balance(&store, "a", &pool)
            .await
            .unwrap()
            .outside_remaining_usd,
        Some(2.)
    );
}

#[tokio::test]
async fn share_guard_and_outside_ceiling_block_borrowing() {
    let store = policies().await;
    let mut m = store
        .get::<MemberPolicy>("members", "k")
        .await
        .unwrap()
        .unwrap();
    m.provider_policies
        .get_mut("p")
        .unwrap()
        .outside_pool_rolling_7d_usd_limit = Some(1.);
    store.save("members", "k", &m, Some(1)).await.unwrap();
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
            ..completed("backup", Some(1.))
        },
    )
    .await
    .unwrap();
    assert_eq!(
        crate::handlers::scheduler::schedule(&store, &cache, &req, 3)
            .await
            .unwrap(),
        Decision::Reject
    );
    let (view, _) = View::load(&store, "k", "p", &m.provider_policies["p"], WEEK)
        .await
        .unwrap();
    let pool = store.get::<Pool>("pools", "a").await.unwrap().unwrap();
    assert_eq!(
        view.balance(&store, "a", &pool)
            .await
            .unwrap()
            .remaining_usd,
        Some(50.)
    );
}
