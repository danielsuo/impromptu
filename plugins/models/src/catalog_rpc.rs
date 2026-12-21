//! Typed `CatalogDelta` schema emitted by `[[models]]` plugins and applied by `impromptu_models`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Model row inside a typed [`CatalogDelta`] emitted by `[[models]]` discovery/usage plugins.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct CatalogModelEntry {
    pub id: String,
    pub bare_id: String,
    pub display_name: String,
    pub provider: String,
    pub tier: String,
    pub surface: String,
    pub bucket_id: String,
    pub bucket_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sharing_scope: Option<String>,
    pub available: bool,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_supported: Option<bool>,
    pub aliases: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capacity: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capacity_unit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining_units_est: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_time: Option<String>,
    pub no_limit: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metering: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_shorthand: Option<String>,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub cost_weights: Value,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub meta: Value,
}

/// Quota bucket row inside a typed [`CatalogDelta`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct CatalogBucketEntry {
    pub bucket_key: String,
    pub provider: String,
    pub surface: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rollup_group: Option<String>,
    pub bucket_id: String,
    pub display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sharing_scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capacity: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capacity_unit: Option<String>,
    pub window: String,
    pub no_limit: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining_fraction: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining_units_est: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_time_ms: Option<i64>,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub meta: Value,
}

/// Quota sample row inside a typed [`CatalogDelta`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct CatalogSampleEntry {
    pub id: String,
    pub bucket_key: String,
    pub ts_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining_fraction: Option<f64>,
    pub errors_429: i64,
    pub tokens_in: i64,
    pub tokens_cached: i64,
    pub tokens_out: i64,
}

/// Turn-level status/cooldown/usage update inside a typed [`CatalogDelta`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct CatalogUsageEvent {
    pub model_id: String,
    pub bare_model: String,
    pub provider: String,
    pub tier: String,
    pub surface: String,
    pub ts_ms: i64,
    pub http_status: u16,
    pub is_429: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    pub tokens_in: i64,
    pub tokens_cached: i64,
    pub tokens_out: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cooldown_until: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota: Option<CatalogBucketEntry>,
}

/// Unified typed discovery & turn-usage delta emitted by model plugins and consumed by
/// `impromptu_models::apply_catalog_delta`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct CatalogDelta {
    pub provider: String,
    pub discovered_at_ms: i64,
    pub replace_provider_models: bool,
    pub models: Vec<CatalogModelEntry>,
    pub buckets: Vec<CatalogBucketEntry>,
    pub samples: Vec<CatalogSampleEntry>,
    pub usage_events: Vec<CatalogUsageEvent>,
}
