//! Re-exports canonical token usage & cost wire types from
//! [`impromptu_core::agent::models_wire`] plus telemetry's internal multi-shape trace payload
//! extractor.

pub use impromptu_core::agent::models_wire::{
    reply_usage, set_reply_usage, usage_from_map, usage_from_value, write_usage_meta, CostSource,
    Usage,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CostSnapshot {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub billed_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shadow_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_reported_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota_units_used: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota_unit: Option<String>,
    pub cost_source: CostSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pricing_version: Option<String>,
    pub unpriced_requests: u64,
}

impl CostSnapshot {
    pub fn add_usage(&mut self, u: &Usage) {
        let src = u.cost_source.unwrap_or(CostSource::Unknown);
        if self.cost_source == CostSource::Unknown && src != CostSource::Unknown {
            self.cost_source = src;
        }
        if let Some(c) = u.cost_usd.filter(|c| c.is_finite() && *c >= 0.0) {
            match src {
                CostSource::ProviderReported => {
                    self.provider_reported_usd =
                        Some(self.provider_reported_usd.unwrap_or(0.0) + c);
                    self.billed_usd = Some(self.billed_usd.unwrap_or(0.0) + c);
                }
                CostSource::Estimated | CostSource::Unknown => {
                    self.billed_usd = Some(self.billed_usd.unwrap_or(0.0) + c);
                }
                CostSource::CorpInternal | CostSource::Subscription => {
                    self.shadow_usd = Some(self.shadow_usd.unwrap_or(0.0) + c);
                }
            }
        } else if u.has_tokens() {
            self.unpriced_requests = self.unpriced_requests.saturating_add(1);
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UsageAccumulator {
    pub turn: Usage,
    pub total: Usage,
    pub cost: CostSnapshot,
}

impl UsageAccumulator {
    pub fn start_turn(&mut self) {
        self.turn = Usage::default();
    }

    pub fn add_step(&mut self, u: &Usage) {
        self.turn.add(u);
        self.total.add(u);
        self.cost.add_usage(u);
    }

    pub fn add_step_payload(&mut self, payload: &Value) {
        if payload.get("error").is_some_and(|v| !v.is_null()) {
            return;
        }
        self.add_step(&usage_from_value(payload));
    }

    pub fn finish_turn(&mut self) -> Usage {
        std::mem::take(&mut self.turn)
    }
}

fn read_u64_nested(v: &Value, keys: &[&str]) -> u64 {
    keys.iter()
        .find_map(|k| {
            v.get(*k)
                .or_else(|| v.get("usage").and_then(|u| u.get(*k)))
                .or_else(|| v.get("reply").and_then(|r| r.get(*k)))
                .and_then(Value::as_u64)
        })
        .unwrap_or(0)
}

/// Extracts [`Usage`] from a trace/telemetry/trajectory payload (`tokens_*` or legacy aliases,
/// checking top-level, nested `usage`, and nested `reply` objects).
pub(crate) fn usage_from_payload(v: &Value) -> Usage {
    let mut u = usage_from_value(v);
    if u.tokens_in == 0 {
        u.tokens_in = read_u64_nested(v, &["tokens_in", "input_tokens", "in_tok"]);
    }
    if u.tokens_cached == 0 {
        u.tokens_cached = read_u64_nested(v, &["tokens_cached", "cached_tokens", "cached_tok"]);
    }
    if u.tokens_out == 0 {
        u.tokens_out = read_u64_nested(v, &["tokens_out", "output_tokens", "out_tok"]);
    }
    if u.tokens_thought == 0 {
        u.tokens_thought = read_u64_nested(v, &["tokens_thought", "thought_tokens", "think_tok"]);
    }
    u.model = u
        .model
        .as_deref()
        .or_else(|| v.pointer("/reply/model").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    u
}
