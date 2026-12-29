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

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UsageAccumulator {
    pub turn: Usage,
    pub total: Usage,
    pub cost: CostSnapshot,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub advisor_calls: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub judge_calls: u64,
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

    /// Meters a side-channel `advisor` call (`model.advisor.completed`), incrementing
    /// [`Self::advisor_calls`] and adding any consumed tokens/cost (even on post-reply errors).
    pub fn add_advisor_call(&mut self, u: &Usage, has_error: bool) {
        self.advisor_calls = self.advisor_calls.saturating_add(1);
        if !has_error || u.has_tokens() || u.cost_usd.is_some() {
            self.add_step(u);
        }
    }

    /// Meters a side-channel judge call (`model.judge.completed`), incrementing
    /// [`Self::judge_calls`] and adding any consumed tokens/cost (even on post-reply errors).
    pub fn add_judge_call(&mut self, u: &Usage, has_error: bool) {
        self.judge_calls = self.judge_calls.saturating_add(1);
        if !has_error || u.has_tokens() || u.cost_usd.is_some() {
            self.add_step(u);
        }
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

/// Extracts [`Usage`] for side-channel model events (`model.judge.completed` and
/// `model.advisor.completed`), accepting both flat payloads and nested `usage` objects
/// (such as `AutoModeTelemetryEvent` with `usage.model_id` and `usage.tokens_cache_write`).
pub(crate) fn side_channel_usage_from_payload(v: &Value) -> Usage {
    let mut u = usage_from_payload(v);
    if u.tokens_cache_write_5m == 0 {
        u.tokens_cache_write_5m = read_u64_nested(v, &["tokens_cache_write_5m"]);
    }
    if u.tokens_cache_write_1h == 0 {
        u.tokens_cache_write_1h = read_u64_nested(v, &["tokens_cache_write_1h"]);
    }
    if u.tokens_cache_write_other == 0 {
        u.tokens_cache_write_other =
            read_u64_nested(v, &["tokens_cache_write_other", "tokens_cache_write"]);
    }
    if let Some(nested) = v.get("usage") {
        let nu = usage_from_value(nested);
        if u.cost_usd.is_none() {
            u.cost_usd = nu.cost_usd;
        }
        if u.cost_source.is_none() {
            u.cost_source = nu.cost_source;
        }
    }
    let clean = |s: Option<&str>| s.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    if u.model.is_none() {
        u.model = clean(
            v.get("model_id")
                .or_else(|| v.pointer("/usage/model"))
                .or_else(|| v.pointer("/usage/model_id"))
                .and_then(Value::as_str),
        );
    }
    if u.provider.as_deref().is_none_or(|s| s.trim().is_empty()) {
        u.provider = clean(
            v.pointer("/usage/provider")
                .or_else(|| v.pointer("/reply/provider"))
                .and_then(Value::as_str),
        );
    }
    if u.endpoint.as_deref().is_none_or(|s| s.trim().is_empty()) {
        u.endpoint = clean(
            v.pointer("/usage/endpoint")
                .or_else(|| v.pointer("/reply/endpoint"))
                .and_then(Value::as_str),
        );
    }
    u
}
