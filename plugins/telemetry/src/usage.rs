//! Typed token usage, cost attribution (`CostSource`, `CostSnapshot`), per-turn/session
//! [`UsageAccumulator`], and `ModelReply.meta` codec helpers.

use impromptu_turn::{JsonSchema, ModelReply};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

fn finite_nonneg(v: Option<f64>) -> Option<f64> {
    v.filter(|c| c.is_finite() && *c >= 0.0)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CostSource {
    ProviderReported,
    Estimated,
    CorpInternal,
    Subscription,
    #[default]
    Unknown,
}

fn parse_cost_source(s: &str) -> CostSource {
    serde_json::from_value(Value::String(s.trim().to_ascii_lowercase())).unwrap_or(CostSource::Unknown)
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Usage {
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub tokens_thought: u64,
    pub tokens_cached: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub tokens_cache_write_5m: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub tokens_cache_write_1h: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub tokens_cache_write_other: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_source: Option<CostSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
}

impl Usage {
    fn has_tokens(&self) -> bool {
        self.tokens_in > 0
            || self.tokens_out > 0
            || self.tokens_thought > 0
            || self.tokens_cached > 0
            || self.tokens_cache_write_5m > 0
            || self.tokens_cache_write_1h > 0
            || self.tokens_cache_write_other > 0
    }

    pub fn add(&mut self, rhs: &Usage) {
        self.tokens_in = self.tokens_in.saturating_add(rhs.tokens_in);
        self.tokens_out = self.tokens_out.saturating_add(rhs.tokens_out);
        self.tokens_thought = self.tokens_thought.saturating_add(rhs.tokens_thought);
        self.tokens_cached = self.tokens_cached.saturating_add(rhs.tokens_cached);
        self.tokens_cache_write_5m =
            self.tokens_cache_write_5m.saturating_add(rhs.tokens_cache_write_5m);
        self.tokens_cache_write_1h =
            self.tokens_cache_write_1h.saturating_add(rhs.tokens_cache_write_1h);
        self.tokens_cache_write_other =
            self.tokens_cache_write_other.saturating_add(rhs.tokens_cache_write_other);
        if let Some(c) = finite_nonneg(rhs.cost_usd) {
            self.cost_usd = Some(self.cost_usd.unwrap_or(0.0) + c);
        }
        if self.cost_source.is_none() {
            self.cost_source = rhs.cost_source;
        }
        if self.model.is_none() {
            self.model = rhs.model.clone();
        }
        if self.provider.is_none() {
            self.provider = rhs.provider.clone();
        }
        if self.endpoint.is_none() {
            self.endpoint = rhs.endpoint.clone();
        }
    }
}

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
        if let Some(c) = finite_nonneg(u.cost_usd) {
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

pub fn write_usage_meta(meta: &mut Map<String, Value>, u: &Usage) {
    meta.insert("tokens_in".into(), json!(u.tokens_in));
    meta.insert("tokens_out".into(), json!(u.tokens_out));
    meta.insert("tokens_thought".into(), json!(u.tokens_thought));
    meta.insert("tokens_cached".into(), json!(u.tokens_cached));
    if u.tokens_cache_write_5m > 0 {
        meta.insert("tokens_cache_write_5m".into(), json!(u.tokens_cache_write_5m));
    } else {
        meta.remove("tokens_cache_write_5m");
    }
    if u.tokens_cache_write_1h > 0 {
        meta.insert("tokens_cache_write_1h".into(), json!(u.tokens_cache_write_1h));
    } else {
        meta.remove("tokens_cache_write_1h");
    }
    if u.tokens_cache_write_other > 0 {
        meta.insert("tokens_cache_write_other".into(), json!(u.tokens_cache_write_other));
    } else {
        meta.remove("tokens_cache_write_other");
    }
    if let Some(c) = finite_nonneg(u.cost_usd) {
        meta.insert("cost_usd".into(), json!(c));
    } else {
        meta.remove("cost_usd");
    }
    if let Some(src) = u.cost_source {
        if let Ok(v) = serde_json::to_value(src) {
            meta.insert("cost_source".into(), v);
        }
    } else {
        meta.remove("cost_source");
    }
    for (k, v) in [
        ("model", u.model.as_deref()),
        ("provider", u.provider.as_deref()),
        ("endpoint", u.endpoint.as_deref()),
    ] {
        if let Some(s) = v.filter(|s| !s.is_empty()) {
            meta.insert(k.into(), json!(s));
        } else {
            meta.remove(k);
        }
    }
}

pub fn set_reply_usage(reply: &mut ModelReply, u: &Usage) {
    write_usage_meta(&mut reply.meta, u);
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

pub fn usage_from_map(meta: &Map<String, Value>) -> Usage {
    let get_u = |k: &str| meta.get(k).and_then(Value::as_u64).unwrap_or(0);
    let get_s = |k: &str| meta.get(k).and_then(Value::as_str).map(str::to_string);
    Usage {
        tokens_in: get_u("tokens_in"),
        tokens_out: get_u("tokens_out"),
        tokens_thought: get_u("tokens_thought"),
        tokens_cached: get_u("tokens_cached"),
        tokens_cache_write_5m: get_u("tokens_cache_write_5m"),
        tokens_cache_write_1h: get_u("tokens_cache_write_1h"),
        tokens_cache_write_other: get_u("tokens_cache_write_other"),
        cost_usd: finite_nonneg(meta.get("cost_usd").and_then(Value::as_f64)),
        cost_source: meta.get("cost_source").and_then(Value::as_str).map(parse_cost_source),
        model: get_s("model"),
        provider: get_s("provider"),
        endpoint: get_s("endpoint"),
    }
}

pub fn usage_from_value(v: &Value) -> Usage {
    v.as_object().map(usage_from_map).unwrap_or_default()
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

pub fn reply_usage(reply: &ModelReply) -> Usage {
    usage_from_map(&reply.meta)
}
