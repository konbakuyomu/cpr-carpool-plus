mod store;
#[cfg(test)]
pub use store::MemoryStore;
pub use store::{PolicyStore, metadata};

use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    sync::Mutex,
};

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    pub edge_auth_secret: Option<String>,
    pub session_cookie_secret: Option<String>,
    #[serde(default)]
    pub trusted_internal_sources: Vec<String>,
    pub optional_new_api_budget_view_path: Option<String>,
    pub default_prior_pro_usd: Option<f64>,
    pub default_prior_plus_usd: Option<f64>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MeteringMode {
    QuotaPercent,
    #[serde(rename = "usd_rolling_7d")]
    UsdRolling7d,
    Unlimited,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PoolTopology {
    Exclusive,
    SingleCarpool,
    WeightedMulti,
}

// pools 的记录键就是 CPR group_id。
#[derive(Deserialize, Serialize)]
pub struct Pool {
    #[serde(default)]
    pub display_name: String,
    pub metering_mode: MeteringMode,
    pub pool_topology: PoolTopology,
    #[serde(default)]
    pub selection_hint: Option<String>,
    #[serde(default)]
    pub allow_backup_lend: bool,
    pub provider_id: String,
    pub default_account_prior_usd: f64,
    pub account_epochs: BTreeMap<String, String>,
    pub version: u64,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct PoolAllocation {
    pub pool_id: String,
    pub share_percent: f64,
}

#[derive(Deserialize, Serialize)]
pub struct MemberPolicy {
    pub display_name: String,
    pub enabled: bool,
    #[serde(default)]
    pub is_owner: bool,
    #[serde(default)]
    pub pool_allocations: Vec<PoolAllocation>,
    pub fast_policy: FastPolicy,
    pub line_grants: BTreeMap<String, LineGrant>,
    #[serde(default)]
    pub billing_pending: Vec<PendingBillingHold>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_subject: Option<String>,
    pub version: u64,
    #[serde(default, skip_serializing)]
    provider_policies: BTreeMap<String, LegacyProviderMemberPolicy>,
}

#[derive(Deserialize)]
struct LegacyProviderMemberPolicy {
    primary_pool_id: String,
    share_percent: f64,
    #[serde(default)]
    is_owner: bool,
}

impl MemberPolicy {
    pub fn effective_is_owner(&self) -> bool {
        self.is_owner || self.provider_policies.values().any(|p| p.is_owner)
    }

    pub fn effective_allocations(&self) -> Vec<PoolAllocation> {
        if !self.pool_allocations.is_empty() {
            return self.pool_allocations.clone();
        }
        let mut seen = std::collections::BTreeSet::new();
        self.provider_policies
            .values()
            .filter(|p| seen.insert(&p.primary_pool_id))
            .map(|p| PoolAllocation {
                pool_id: p.primary_pool_id.clone(),
                share_percent: p.share_percent,
            })
            .collect()
    }

    pub fn normalize(&mut self) {
        self.is_owner = self.effective_is_owner();
        self.pool_allocations = self.effective_allocations();
        self.provider_policies.clear();
    }
}

#[derive(Deserialize, Serialize)]
pub struct PendingBillingHold {
    pub pool_id: String,
    pub request_id: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub struct FastPolicy {
    pub allowed: bool,
    pub mode: FastMode,
    pub until_ms: Option<i64>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FastMode {
    Disabled,
    Default,
    Enabled,
    Timed,
}

impl FastPolicy {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !self.allowed && !matches!(self.mode, FastMode::Disabled) {
            return Err("fast_policy: allowed=false requires mode=disabled");
        }
        if self.allowed && matches!(self.mode, FastMode::Disabled) {
            return Err("fast_policy: mode=disabled requires allowed=false");
        }
        if matches!(self.mode, FastMode::Timed) && self.until_ms.is_none() {
            return Err("fast_policy: mode=timed requires until_ms");
        }
        if !matches!(self.mode, FastMode::Timed) && self.until_ms.is_some() {
            return Err("fast_policy: until_ms is only valid for mode=timed");
        }
        Ok(())
    }

    pub fn effective(&self, now: i64) -> &'static str {
        if self.validate().is_err() {
            return "disabled";
        }
        match self.mode {
            FastMode::Disabled => "disabled",
            FastMode::Enabled => "enabled",
            FastMode::Timed if self.until_ms.is_some_and(|end| now < end) => "enabled",
            FastMode::Default | FastMode::Timed => "default",
        }
    }
}

#[derive(Deserialize, Serialize)]
pub struct LineGrant {
    pub enabled: bool,
    pub expires_at_ms: Option<i64>,
}

#[derive(Deserialize, Serialize)]
pub struct EdgeLineRegistry {
    #[serde(default)]
    pub free_base_url: Option<String>,
    pub lines: BTreeMap<String, EdgeLineConfig>,
    pub version: u64,
}

#[derive(Deserialize, Serialize)]
pub struct EdgeLineConfig {
    #[serde(default)]
    pub public_base_url: Option<String>,
    pub id: String,
    pub display_name: String,
    pub enabled: bool,
    pub maintenance: bool,
    pub note: Option<String>,
}

impl EdgeLineRegistry {
    pub fn permits(&self, member: &MemberPolicy, id: &str, now: i64) -> bool {
        self.lines
            .get(id)
            .is_some_and(|line| line.enabled && !line.maintenance)
            && member.line_grants.get(id).is_some_and(|grant| {
                grant.enabled && grant.expires_at_ms.is_none_or(|end| now < end)
            })
    }
}

#[derive(Clone)]
pub struct RequestDecisionContext {
    pub client_key_id: String,
    pub account_group_ids: Vec<String>,
    pub session_id: Option<String>,
    pub created_at_ms: i64,
}

#[derive(Default)]
pub struct DecisionCache(Mutex<HashMap<String, RequestDecisionContext>>);

impl DecisionCache {
    pub const TTL_MS: i64 = 60_000;
    pub const CAPACITY: usize = 4096;

    pub fn insert(&self, id: String, context: RequestDecisionContext) {
        let mut map = self.0.lock().unwrap();
        if map.len() == Self::CAPACITY && !map.contains_key(&id) {
            let oldest = map
                .iter()
                .min_by_key(|(_, c)| c.created_at_ms)
                .unwrap()
                .0
                .clone();
            map.remove(&oldest);
        }
        map.insert(id, context);
    }

    pub fn get(&self, id: &str, now: i64) -> Option<RequestDecisionContext> {
        let mut map = self.0.lock().unwrap();
        if now - map.get(id)?.created_at_ms >= Self::TTL_MS {
            map.remove(id);
            return None;
        }
        map.get(id).cloned()
    }
}
