//! Pure-data model catalog wire schemas (`CatalogDelta`, `CatalogModelEntry`, `CatalogHealthEvent`,
//! `RegisteredModelOption`, `ModelContextTier`, `CatalogSourceLink`), canonical RPC/event names,
//! and deterministic availability/ID helpers.

use super::quota_contract::{QuotaProfile, QuotaSnapshot};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

// ── Canonical catalog, quota & telemetry wire names ─────────────────────────────────────────────

pub const MODELS_REFRESH_EVENT: &str = "models.refresh";
pub const CATALOG_DELTA_EVENT: &str = "catalog.delta";
pub const QUOTA_UPDATED_EVENT: &str = "quota.updated";
pub const QUOTA_REFRESH_STARTED_EVENT: &str = "quota.refresh.started";
pub const QUOTA_REFRESH_FAILED_EVENT: &str = "quota.refresh.failed";
pub const QUOTA_EVENT_TARGET: &str = "quota";
pub const USAGE_META_KEY: &str = "_plugin_usage";
pub const MODEL_OBJECT_KIND: &str = "model";
pub const TABLE_MODELS: &str = "models";

pub const METHOD_TELEMETRY_INGEST_USAGE: &str = "telemetry.ingest_usage";
pub const METHOD_TELEMETRY_INGEST_QUOTA: &str = "telemetry.ingest_quota";
pub const METHOD_TELEMETRY_QUOTA_PROFILES: &str = "telemetry.quota_profiles";
pub const METHOD_TELEMETRY_QUOTA_SNAPSHOTS: &str = "telemetry.quota_snapshots";

// ── Typed `CatalogDelta` discovery & turn-health payloads ───────────────────────────────────────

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
    /// draws simultaneously from multiple quota pools.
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

impl CatalogModelEntry {
    /// Returns `true` when the entry carries unmetered/unlimited quota semantics.
    pub fn is_unthrottled(&self) -> bool {
        let bucket = (!self.bucket_id.trim().is_empty()).then_some(self.bucket_id.as_str());
        is_unthrottled_quota(self.no_limit, self.metering.as_deref(), bucket, &self.tier)
    }
}

/// Turn-level model health / cooldown / quota-profile observation inside a typed [`CatalogDelta`].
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
/// `models` catalog appliers.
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

// ── Pure model capability / catalog option wire types ───────────────────────────────────────────

fn default_option_available() -> bool {
    true
}

/// Context pricing/window tier entry exposed on [`RegisteredModelOption`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModelContextTier {
    pub tier: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cutoff_tokens: Option<u64>,
}

/// Safe HTTP(S) provenance link exposed on [`RegisteredModelOption`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CatalogSourceLink {
    pub label: String,
    pub url: String,
}

/// Vendor-neutral selectable model specification contributed by any model or harness plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RegisteredModelOption {
    pub id: String,
    pub label: String,
    pub source_plugin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default = "default_option_available")]
    pub available: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effective_bucket_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_tiers: Vec<ModelContextTier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_limit: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_until: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_shorthand: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_config: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_links: Vec<CatalogSourceLink>,
}

// ── Deterministic availability, health & model-ID validation helpers ────────────────────────────

pub fn is_unthrottled_quota(
    no_limit: bool,
    metering: Option<&str>,
    bucket_id: Option<&str>,
    tier: &str,
) -> bool {
    no_limit
        || metering.is_some_and(|m| m.eq_ignore_ascii_case("NO_LIMIT"))
        || bucket_id.is_some_and(|b| b.eq_ignore_ascii_case("internal"))
        || tier.eq_ignore_ascii_case("unlimited")
}

pub fn status_means_unavailable(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "exhausted"
            | "429_exhausted"
            | "dead"
            | "error"
            | "unavailable"
            | "no_access"
            | "non_agent"
            | "excluded"
            | "deprecated"
            | "unsupported"
    )
}

/// Returns `true` when `reason` is a response-side safety or content-filter termination code
/// (`SAFETY`, `PROHIBITED_CONTENT`, `BLOCKLIST`, `RECITATION`, `SPII`, `IMAGE_SAFETY`).
pub fn is_safety_finish_reason(reason: &str) -> bool {
    matches!(
        reason.trim().to_ascii_uppercase().as_str(),
        "SAFETY" | "PROHIBITED_CONTENT" | "BLOCKLIST" | "RECITATION" | "SPII" | "IMAGE_SAFETY"
    )
}

/// Returns `true` when an error string represents a response-side content-safety-filter refusal
/// rather than a genuinely malformed client request.
pub fn is_content_safety_block_str(err: &str) -> bool {
    let lc = err.to_ascii_lowercase();
    if lc.contains("blocked by content safety filters")
        || lc.contains("blocked by safety")
        || lc.contains("blocked by content filter")
        || lc.contains("response blocked by content safety")
        || lc.contains("prohibited_content")
        || lc.contains("image_safety")
        || lc.contains("prompt blocked (")
    {
        return true;
    }
    const REASONS: [&str; 6] = [
        "safety",
        "prohibited_content",
        "blocklist",
        "recitation",
        "spii",
        "image_safety",
    ];
    for r in REASONS {
        if lc.contains(&format!("finishreason={r}"))
            || lc.contains(&format!("finish_reason={r}"))
            || lc.contains(&format!("finishreason: {r}"))
            || lc.contains(&format!("finish_reason: {r}"))
            || lc.contains(&format!("\"finishreason\":\"{r}\""))
            || lc.contains(&format!("\"finishreason\": \"{r}\""))
            || lc.contains(&format!("\"finish_reason\":\"{r}\""))
            || lc.contains(&format!("\"finish_reason\": \"{r}\""))
        {
            return true;
        }
    }
    lc.contains("promptfeedback.blockreason=")
        || lc.contains("\"blockreason\":\"safety\"")
        || lc.contains("\"blockreason\": \"safety\"")
        || lc.contains("\"blockreason\":\"blocklist\"")
        || lc.contains("\"blockreason\": \"blocklist\"")
}
