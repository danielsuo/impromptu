//! Typed `CatalogDelta` schema emitted by `[[models]]` plugins and applied by `impromptu_models`.

use impromptu_turn::{QuotaProfile, QuotaSnapshot};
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
    /// Multi-bucket bindings (`QuotaProfile::bucket_key` list, ordered primary-first) when a model
    /// draws simultaneously from multiple quota pools (e.g. a shared slot guardrail + endpoint
    /// window, or `-sc` + `-lc` context-tier slices).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effective_bucket_keys: Vec<String>,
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

/// Turn-level model health / cooldown / quota-profile observation inside a typed [`CatalogDelta`].
///
/// Token accounting lives exclusively in `impromptu_telemetry::UsageEvent` (`telemetry.ingest_usage`);
/// `CatalogHealthEvent` carries availability, HTTP status, cooldown, and an optional compositional
/// [`QuotaProfile`] produced from provider response headers or live quota probes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct CatalogHealthEvent {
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cooldown_until: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota_profile: Option<QuotaProfile>,
}

/// Unified typed discovery & turn-health delta emitted by model plugins and consumed by
/// `impromptu_models::apply_catalog_delta`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct CatalogDelta {
    pub provider: String,
    pub discovered_at_ms: i64,
    pub replace_provider_models: bool,
    pub models: Vec<CatalogModelEntry>,
    pub quota_profiles: Vec<QuotaProfile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quota_snapshots: Vec<QuotaSnapshot>,
    pub health_events: Vec<CatalogHealthEvent>,
}
