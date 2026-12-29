use crate::domain::{FastPolicy, PolicyStore};
use gateway_plugin_sdk::{
    ErrorCode, PluginFault,
    call::services::{settings::ModelPriceOverride, usage::*},
    client::HostClient,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Default, Serialize, Deserialize)]
pub struct Matrix {
    pub version: u64,
    pub rows: Vec<Price>,
}

#[derive(Serialize, Deserialize)]
pub struct Price {
    pub provider_id: String,
    pub upstream_model: String,
    pub allowed_service_tiers: BTreeSet<String>,
    pub long_context_supported: bool,
    pub price_version: u64,
    pub manual_override: Option<ModelPriceOverride>,
    #[serde(default)]
    pub covered: BTreeSet<String>,
}

pub async fn permits(
    store: &impl PolicyStore,
    provider: &str,
    model: Option<&str>,
    fast: &FastPolicy,
    now: i64,
) -> Result<bool, PluginFault> {
    let Some(model) = model else { return Ok(false) };
    let Some(matrix) = store.get::<Matrix>("pricing", "matrix").await? else {
        return Ok(false);
    };
    let Some(row) = matrix
        .rows
        .iter()
        .find(|r| r.provider_id == provider && r.upstream_model == model)
    else {
        return Ok(false);
    };
    if !row.allowed_service_tiers.contains("default") || !row.covered.contains("default") {
        return Ok(false);
    }
    let effective = fast.effective(now);
    Ok(match effective {
        "disabled" => true,
        "default" => row.allowed_service_tiers.is_subset(&row.covered),
        "enabled" => {
            row.allowed_service_tiers.contains("priority")
                && row.allowed_service_tiers.is_subset(&row.covered)
        }
        _ => false,
    })
}

impl Price {
    pub fn probes(&self, tier: &str) -> Vec<UsagePricingInput> {
        let mut items = vec![];
        for input in [1000, 1_000_000] {
            if input > 1000 && !self.long_context_supported {
                break;
            }
            let zero = Some(UsageCount::ZERO);
            items.push(UsagePricingInput {
                id: input.to_string(),
                provider: self.provider_id.clone(),
                model: self.upstream_model.clone(),
                service_tier: Some(tier.into()),
                tokens: UsageTokens {
                    input_tokens: Some(UsageCount(input)),
                    output_tokens: Some(UsageCount(1000)),
                    total_tokens: Some(UsageCount(input + 1000)),
                    cached_input_tokens: zero,
                    cache_write_input_tokens: zero,
                    image_input_tokens: zero,
                    image_output_tokens: zero,
                    reasoning_output_tokens: zero,
                },
                price: match &self.manual_override {
                    Some(price) => UsagePriceSelection::Override {
                        price: Box::new(price.clone()),
                    },
                    None => UsagePriceSelection::Current,
                },
            });
        }
        items
    }
}

pub async fn refresh(host: &HostClient) -> Result<(), PluginFault> {
    let (Some(mut matrix), version) = host.read::<Matrix>("pricing", "matrix").await? else {
        return Ok(());
    };
    let mut changed = false;
    for row in &mut matrix.rows {
        let mut covered = BTreeSet::new();
        for tier in &row.allowed_service_tiers {
            let items = row.probes(tier);
            let expected = items.len();
            let result = host
                .service::<EvaluatePricing>(EvaluateUsagePricing { items })
                .await
                .map_err(|e| PluginFault::new(ErrorCode::Fault, e.message))?;
            if result.items.len()==expected && result.items.iter().all(|item|matches!(item,
                UsagePricingResult::Estimated{cost:UsageCost::Known{amount,currency,..},..} if currency.eq_ignore_ascii_case("USD")
                && amount.parse::<f64>().is_ok_and(|v|v.is_finite() && v>0.))) {covered.insert(tier.clone());}
        }
        if row.covered != covered {
            changed = true;
            row.covered = covered;
        }
    }
    if changed {
        matrix.version += 1;
        host.save("pricing", "matrix", &matrix, version).await?;
    }
    Ok(())
}
