mod middleware;
mod replay;

use super::{domain::*, handlers::scheduler, plugin};
use gateway_plugin_sdk::{
    Capability, Manifest, PROTOCOL_VERSION, Stage,
    call::{
        host::{StateDeleteRequest, StatePutRequest},
        policy::{
            AccountScheduleDecision as Decision, AccountScheduleRequest,
            AccountScheduleRole as Role,
        },
    },
};
use serde_json::{Value, json};

#[test]
fn manifest_and_builder() {
    let manifest = Manifest::from_author_slice(include_bytes!("../../plugin.json")).unwrap();
    assert_eq!(manifest.manifest_version, 2);
    assert_eq!(PROTOCOL_VERSION, 9);
    for (cap, version) in [
        (Capability::Middleware, 7),
        (Capability::Scheduler, 4),
        (Capability::Observer, 2),
        (Capability::Management, 2),
        (Capability::Maintenance, 1),
    ] {
        assert_eq!(manifest.contributes[&cap].version, version);
    }
    let mw = &manifest.contributes[&Capability::Middleware];
    assert_eq!(mw.stages, [Stage::Http, Stage::Request]);
    assert_eq!(mw.input_formats, ["http", "openai", "xai"]);
    assert_eq!(mw.output_formats, mw.input_formats);
    assert_eq!(mw.omit_body_at, [Stage::Request].into());
    assert!(manifest.secret_fields.contains("edgeAuthSecret"));
    assert_eq!(manifest.state.len(), 8);
    for state in &manifest.state {
        assert!(state.maximum_records <= 10_000);
        assert!(state.maximum_bytes <= 16_777_216);
        assert!(state.maximum_value_bytes <= 262_144);
        assert!(serde_json::to_vec(&state.schema).unwrap().len() <= 32_768);
    }
    plugin(Config::default()).unwrap();
}

fn member() -> Value {
    json!({
        "enabled":true, "display_name":"test", "version":1, "billing_pending":[],
        "provider_policies":{"p":{"primary_pool_id":"a", "share_percent":50, "is_owner":false,
            "backup_pools":[{"pool_id":"b"},{"pool_id":"c"}]}},
        "fast_policy":{"allowed":false,"mode":"disabled"},
        "line_grants":{"route":{"enabled":true}}
    })
}

fn lines() -> Value {
    json!({"version":1,"lines":{"route":{"id":"route","display_name":"test","enabled":true,"maintenance":false}}})
}

fn pool(account: &str) -> Value {
    json!({"version":1, "provider_id":"p", "account_epochs":{(account):"epoch"},
        "metering_mode":"quota_percent","pool_topology":"weighted_multi",
        "default_account_prior_usd":100,"allow_backup_lend":true})
}

fn prices() -> Value {
    json!({"version":1,"rows":[{"provider_id":"p","upstream_model":"model","allowed_service_tiers":["default","priority"],"covered":["default","priority"],"price_version":1,"long_context_supported":true}]})
}

fn schedule_request() -> AccountScheduleRequest {
    let candidates = ["one", "two", "three", "other"].map(|account| {
        json!({
            "account_id":account, "available":true, "session_bound":false, "role":"ordinary",
            "maximum_concurrency":1,"weight":1,"in_flight":0,
            "quota_remaining_rank": if account == "one" {0} else {10}
        })
    });
    serde_json::from_value(
        json!({"request_id":"r","attempt_index":1,"provider":"p","model":"model","candidates":candidates}),
    )
    .unwrap()
}

fn context() -> RequestDecisionContext {
    RequestDecisionContext {
        client_key_id: "k".into(),
        account_group_ids: vec!["a".into(), "b".into(), "c".into()],
        session_id: Some("s".into()),
        has_turn_state: false,
        created_at_ms: 0,
    }
}

async fn policies() -> MemoryStore {
    let store = MemoryStore::default();
    for (namespace, key, value) in [
        ("members", "k", member()),
        ("pricing", "matrix", prices()),
        ("lines", "registry", lines()),
        ("pools", "a", pool("one")),
        ("pools", "b", pool("two")),
        ("pools", "c", pool("three")),
    ] {
        store
            .put(StatePutRequest {
                namespace: namespace.into(),
                key: key.into(),
                value,
                expected_version: None,
            })
            .await
            .unwrap();
    }
    store
}

async fn decide(
    store: &MemoryStore,
    cache: &DecisionCache,
    request: &AccountScheduleRequest,
) -> Decision {
    scheduler::schedule(store, cache, request, 1).await.unwrap()
}

fn excluding(ids: &[&str]) -> Decision {
    Decision::DelegateFiltered {
        exclude_account_ids: ids.iter().map(|id| (*id).into()).collect(),
    }
}

#[tokio::test]
async fn reservation_reloads_after_first_write_conflict() {
    use gateway_plugin_sdk::PluginFault;
    use std::cell::Cell;

    struct ConflictOnce(MemoryStore, Cell<u8>);

    impl PolicyStore for ConflictOnce {
        async fn read<T: serde::de::DeserializeOwned>(
            &self,
            namespace: &str,
            key: &str,
        ) -> Result<(Option<T>, Option<u64>), PluginFault> {
            self.0.read(namespace, key).await
        }

        async fn put(&self, request: StatePutRequest) -> Result<u64, PluginFault> {
            if request.namespace == "ledgers" && request.key == "holds" {
                self.1.set(self.1.get() + 1);
                if self.1.get() == 1 {
                    let other = json!({"other": request.value["r"]});
                    self.0.save("ledgers", "holds", &other, None).await?;
                }
            }
            self.0.put(request).await
        }

        async fn delete(&self, request: StateDeleteRequest) -> Result<bool, PluginFault> {
            self.0.delete(request).await
        }

        async fn affinity(&self, provider: &str, key: &str) -> Result<Option<String>, PluginFault> {
            self.0.affinity(provider, key).await
        }
    }

    let store = ConflictOnce(policies().await, Cell::new(0));
    let cache = DecisionCache::default();
    cache.insert("r".into(), context());
    let decision = scheduler::schedule(&store, &cache, &schedule_request(), 1)
        .await
        .unwrap();
    assert_eq!(decision, excluding(&["one", "three", "other"]));
    assert_eq!(store.1.get(), 2);
    let holds = store
        .get::<Value>("ledgers", "holds")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(holds["other"]["pool"], "b");
    assert_eq!(holds["r"]["pool"], "b");
}

#[tokio::test]
async fn default_only_model_respects_effective_fast_mode() {
    let store = MemoryStore::default();
    let mut matrix = prices();
    matrix["rows"][0]["allowed_service_tiers"] = json!(["default"]);
    matrix["rows"][0]["covered"] = json!(["default"]);
    store
        .save("pricing", "matrix", &matrix, None)
        .await
        .unwrap();
    for (mode, expected) in [
        (FastMode::Default, true),
        (FastMode::Disabled, true),
        (FastMode::Enabled, false),
    ] {
        let fast = FastPolicy {
            allowed: !matches!(mode, FastMode::Disabled),
            mode,
            until_ms: None,
        };
        assert_eq!(
            crate::pricing::permits(&store, "p", Some("model"), &fast, 1)
                .await
                .unwrap(),
            expected
        );
    }
}

#[tokio::test]
async fn missing_expired_and_evicted_requests_reject() {
    let store = policies().await;
    let cache = DecisionCache::default();
    let request = schedule_request();
    assert_eq!(decide(&store, &cache, &request).await, Decision::Reject);
    cache.insert("r".into(), context());
    assert_eq!(
        scheduler::schedule(&store, &cache, &request, DecisionCache::TTL_MS)
            .await
            .unwrap(),
        Decision::Reject
    );
    cache.insert("r".into(), context());
    for i in 0..DecisionCache::CAPACITY {
        cache.insert(
            i.to_string(),
            RequestDecisionContext {
                created_at_ms: 1,
                ..context()
            },
        );
    }
    assert_eq!(decide(&store, &cache, &request).await, Decision::Reject);
}

#[tokio::test]
async fn primary_then_ordered_backups_and_dynamic_accounts() {
    let store = policies().await;
    let cache = DecisionCache::default();
    cache.insert(
        "r".into(),
        RequestDecisionContext {
            session_id: None,
            ..context()
        },
    );
    let mut request = schedule_request();
    let primary = excluding(&["two", "three", "other"]);
    let first_backup = excluding(&["one", "three", "other"]);
    assert_eq!(decide(&store, &cache, &request).await, first_backup);
    request.candidates[0].quota_remaining_rank = Some(20);
    assert_eq!(decide(&store, &cache, &request).await, primary);
    request.candidates[0].available = false;
    assert_eq!(decide(&store, &cache, &request).await, primary);
    request.candidates[0].quota_remaining_rank = Some(0);
    assert_eq!(decide(&store, &cache, &request).await, first_backup);
    let mut updated = pool("other");
    store
        .put(StatePutRequest {
            namespace: "pools".into(),
            key: "b".into(),
            value: updated.clone(),
            expected_version: Some(1),
        })
        .await
        .unwrap();
    assert_eq!(
        decide(&store, &cache, &request).await,
        excluding(&["one", "two", "three"])
    );
    updated["allow_backup_lend"] = json!(false);
    store
        .put(StatePutRequest {
            namespace: "pools".into(),
            key: "b".into(),
            value: updated,
            expected_version: Some(2),
        })
        .await
        .unwrap();
    assert_eq!(
        decide(&store, &cache, &request).await,
        excluding(&["one", "two", "other"])
    );
    request.candidates[0].quota_remaining_rank = Some(20);
    cache.insert(
        "r".into(),
        RequestDecisionContext {
            account_group_ids: vec!["a".into()],
            ..context()
        },
    );
    assert_eq!(decide(&store, &cache, &request).await, primary);
    request.provider = "unassigned".into();
    assert_eq!(decide(&store, &cache, &request).await, Decision::Reject);
}

#[tokio::test]
async fn turn_state_binding_roles_affinity_and_history_block_borrowing() {
    let mut store = policies().await;
    let cache = DecisionCache::default();
    let mut request = schedule_request();
    request.candidates[0].available = false;
    request.candidates[0].quota_remaining_rank = Some(10);
    let primary = excluding(&["two", "three", "other"]);
    cache.insert(
        "r".into(),
        RequestDecisionContext {
            has_turn_state: true,
            session_id: None,
            ..context()
        },
    );
    assert_eq!(decide(&store, &cache, &request).await, primary);
    cache.insert(
        "r".into(),
        RequestDecisionContext {
            session_id: None,
            ..context()
        },
    );
    for (bound, role) in [
        (true, Role::Ordinary),
        (false, Role::FollowOnly),
        (false, Role::Pinned),
    ] {
        request.candidates[0].session_bound = bound;
        request.candidates[0].role = role;
        assert_eq!(decide(&store, &cache, &request).await, primary);
    }
    request.candidates[0].role = Role::Ordinary;
    cache.insert("r".into(), context());
    store.affinity = Some("one".into());
    assert_eq!(decide(&store, &cache, &request).await, primary);
    store.affinity = None;
    assert_eq!(decide(&store, &cache, &request).await, primary);
    request.candidates.remove(0);
    assert_eq!(decide(&store, &cache, &request).await, Decision::Reject);
}

#[test]
fn fast_and_line_expire_at_deadline() {
    let mut policy: MemberPolicy = serde_json::from_value(member()).unwrap();
    let registry: EdgeLineRegistry = serde_json::from_value(lines()).unwrap();
    let fast = &mut policy.fast_policy;
    assert_eq!(fast.effective(1), "disabled");
    fast.allowed = true;
    fast.mode = FastMode::Enabled;
    assert_eq!(fast.effective(1), "enabled");
    fast.mode = FastMode::Timed;
    fast.until_ms = Some(10);
    assert_eq!(fast.effective(9), "enabled");
    assert_eq!(fast.effective(10), "default");
    fast.allowed = false;
    fast.mode = FastMode::Disabled;
    fast.until_ms = None;
    assert_eq!(fast.effective(1), "disabled");
    policy.line_grants.get_mut("route").unwrap().expires_at_ms = Some(10);
    assert!(registry.permits(&policy, "route", 9));
    assert!(!registry.permits(&policy, "route", 10));
}
