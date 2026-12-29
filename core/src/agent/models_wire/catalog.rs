//! Pure-data model catalog wire schemas (`CatalogDelta`, `CatalogModelEntry`, `CatalogHealthEvent`,
//! `RegisteredModelOption`, `ModelContextTier`, `CatalogSourceLink`), canonical RPC/event names,
//! and deterministic availability/ID helpers.

use super::quota_contract::{QuotaProfile, QuotaSnapshot};
use crate::redact::{redact_json, redact_secrets};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

// ── Canonical catalog, quota & telemetry wire names ─────────────────────────────────────────────

/// Canonical manifest name of the `models` plugin bundle.
pub const MODELS_PLUGIN_NAME: &str = "models";
pub const MODELS_REFRESH_EVENT: &str = "models.refresh";
pub const CATALOG_DELTA_EVENT: &str = "catalog.delta";
pub const QUOTA_UPDATED_EVENT: &str = "quota.updated";
pub const QUOTA_REFRESH_STARTED_EVENT: &str = "quota.refresh.started";
pub const QUOTA_REFRESH_FAILED_EVENT: &str = "quota.refresh.failed";
pub const QUOTA_EVENT_TARGET: &str = "quota";
pub const USAGE_META_KEY: &str = "_plugin_usage";
pub const MODEL_OBJECT_KIND: &str = "model";
pub const TABLE_MODELS: &str = "models";
pub const MODEL_QUERY_PAGE_SIZE: usize = 2000;

pub const TELEMETRY_DB_FILENAME: &str = "telemetry.db";

pub const METHOD_TELEMETRY_INGEST_USAGE: &str = "telemetry.ingest_usage";
pub const METHOD_TELEMETRY_INGEST_QUOTA: &str = "telemetry.ingest_quota";
pub const METHOD_TELEMETRY_QUOTA_PROFILES: &str = "telemetry.quota_profiles";
pub const METHOD_TELEMETRY_QUOTA_SNAPSHOTS: &str = "telemetry.quota_snapshots";
pub const METHOD_TELEMETRY_ENSURE_TABLES: &str = "telemetry.ensure_tables";
pub const METHOD_TELEMETRY_HYDRATE_PROFILES: &str = "telemetry.hydrate_profiles";
pub const METHOD_TELEMETRY_USAGE_QUERY: &str = "telemetry.usage_query";
pub const METHOD_TELEMETRY_ROLLUPS: &str = "telemetry.rollups";
pub const METHOD_TELEMETRY_USAGE_EVENTS: &str = "telemetry.usage_events";
pub const METHOD_TELEMETRY_ROLLUP_BACKFILL: &str = "telemetry.rollup_backfill";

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

// ── Pure `models` row DTO, health, parsing & projection helpers ─────────────────────────────────

/// Pure zero-I/O wire representation of a persisted `models` table row (matching the 25 columns of
/// `packages/models`'s `Model` ORM table without coupling `core::agent` to `core::state`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ModelRecord {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub tier: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_until: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket_display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sharing_scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_time: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity_unit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    #[serde(default)]
    pub no_limit: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_units_est: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metering: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe_detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_ms: Option<i64>,
    #[serde(default)]
    pub meta: Value,
}

impl ModelRecord {
    pub fn as_view(&self) -> ModelRowView<'_> {
        ModelRowView {
            id: &self.id,
            provider: &self.provider,
            tier: &self.tier,
            display_name: &self.display_name,
            status: &self.status,
            available: self.available,
            cooldown_until: self.cooldown_until,
            last_error: self.last_error.as_deref(),
            bucket_id: self.bucket_id.as_deref(),
            surface: self.surface.as_deref(),
            no_limit: self.no_limit,
            max_tokens: self.max_tokens,
            max_output_tokens: self.max_output_tokens,
            metering: self.metering.as_deref(),
            meta: &self.meta,
        }
    }
}

/// Borrowed projection over a `models` row so both ORM-backed and `TableSpec`-backed callers share
/// UI JSON, default-model selection, and [`RegisteredModelOption`] mapping without cloning `meta`.
#[derive(Debug, Clone, Copy)]
pub struct ModelRowView<'a> {
    pub id: &'a str,
    pub provider: &'a str,
    pub tier: &'a str,
    pub display_name: &'a str,
    pub status: &'a str,
    pub available: bool,
    pub cooldown_until: Option<i64>,
    pub last_error: Option<&'a str>,
    pub bucket_id: Option<&'a str>,
    pub surface: Option<&'a str>,
    pub no_limit: bool,
    pub max_tokens: Option<i64>,
    pub max_output_tokens: Option<i64>,
    pub metering: Option<&'a str>,
    pub meta: &'a Value,
}

/// Derived effective health of a persisted `models` row at `now_ms`, resolving both active
/// cooldowns (`cooldown_until > now_ms`) and expired `429_exhausted` cooldowns
/// (`cooldown_until <= now_ms`) consistently across Store queries, UI projections, and
/// switch-plan evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveModelHealth {
    pub status: String,
    pub available: bool,
    pub in_cooldown: bool,
    pub cooldown_expired: bool,
}

impl EffectiveModelHealth {
    pub fn is_healthy(&self) -> bool {
        self.available && !self.in_cooldown && !status_means_unavailable(&self.status)
    }
}

pub fn effective_model_health(
    status: &str,
    available: bool,
    cooldown_until: Option<i64>,
    now_ms: i64,
) -> EffectiveModelHealth {
    let in_cooldown = cooldown_until.is_some_and(|ts| ts > now_ms);
    let is_429 = status.trim().eq_ignore_ascii_case("429_exhausted");
    let cooldown_expired = is_429 && cooldown_until.is_some_and(|ts| ts <= now_ms);
    let (eff_status, eff_available) = if in_cooldown {
        let s = if status_means_unavailable(status) {
            status.to_string()
        } else {
            "429_exhausted".to_string()
        };
        (s, false)
    } else if cooldown_expired {
        ("live".to_string(), true)
    } else if !available && !status_means_unavailable(status) {
        ("error".to_string(), false)
    } else {
        (status.to_string(), available && !status_means_unavailable(status))
    };
    EffectiveModelHealth {
        status: eff_status,
        available: eff_available,
        in_cooldown,
        cooldown_expired,
    }
}

fn opt_str(v: &Value) -> Option<String> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

fn opt_i64(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_u64().and_then(|u| i64::try_from(u).ok()))
}

fn non_empty_trimmed(v: Option<&Value>) -> Option<String> {
    v.and_then(opt_str)
}

pub fn strip_model_prefix(raw: &str) -> &str {
    let t = raw.trim();
    t.strip_prefix("model:").unwrap_or(t)
}

pub fn infer_model_provider(id: &str, v: &Value) -> String {
    opt_str(&v["provider"])
        .or_else(|| opt_str(&v["backend"]))
        .or_else(|| {
            id.split_once(':')
                .or_else(|| id.split_once('/'))
                .map(|(p, _)| p.trim())
                .filter(|p| !p.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "default".into())
}

pub fn infer_model_tier(
    v: &Value,
    no_limit: bool,
    metering: Option<&str>,
    scope: Option<&str>,
) -> String {
    opt_str(&v["tier"])
        .or_else(|| {
            (no_limit || metering.is_some_and(|m| m.eq_ignore_ascii_case("NO_LIMIT")))
                .then(|| "unlimited".into())
        })
        .or_else(|| scope.map(str::to_string))
        .unwrap_or_else(|| "standard".into())
}

/// Parses and redacts a JSON model entry into a [`ModelRecord`].
pub fn model_record_from_json(v: &Value) -> Result<ModelRecord, String> {
    let raw_id = opt_str(&v["slug"])
        .or_else(|| opt_str(&v["id"]))
        .ok_or_else(|| "model entry missing 'id'/'slug'".to_string())?;
    let id = strip_model_prefix(&raw_id).to_string();
    if id.is_empty() {
        return Err("model id must not be empty".into());
    }
    let provider = infer_model_provider(&id, v);
    let bucket_id = opt_str(&v["bucket_id"]);
    let metering = opt_str(&v["metering"]);
    let sharing_scope = opt_str(&v["sharing_scope"]);
    let no_limit = v["no_limit"].as_bool().unwrap_or_else(|| {
        metering.as_deref().is_some_and(|m| m.eq_ignore_ascii_case("NO_LIMIT"))
            || bucket_id.as_deref().is_some_and(|b| b.eq_ignore_ascii_case("internal"))
    });
    let status = opt_str(&v["status"]).unwrap_or_else(|| "unknown".into());
    let available = v["available"].as_bool().unwrap_or_else(|| !status_means_unavailable(&status));
    let quota_pct = v["quota_pct"].as_f64();
    let capacity = opt_i64(&v["capacity"]);
    let remaining_units_est = opt_i64(&v["remaining_units_est"]).or_else(|| {
        (!no_limit)
            .then(|| {
                capacity
                    .zip(quota_pct)
                    .map(|(c, p)| ((c as f64) * (p / 100.0).clamp(0.0, 1.0)).round() as i64)
            })
            .flatten()
    });
    let mut meta = match v.get("meta") {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    };
    for k in ["cost_weights", "cost_summary", "quota_formula"] {
        if let Some(val) = v.get(k).filter(|x| !x.is_null()) {
            meta.insert(k.to_string(), val.clone());
        }
    }
    Ok(ModelRecord {
        tier: infer_model_tier(v, no_limit, metering.as_deref(), sharing_scope.as_deref()),
        display_name: opt_str(&v["display_name"]).unwrap_or_else(|| id.clone()),
        id,
        provider,
        status,
        available,
        cooldown_until: opt_i64(&v["cooldown_until"]),
        last_error: opt_str(&v["last_error"]).map(|s| redact_secrets(&s)),
        quota_pct,
        bucket_id,
        bucket_display_name: opt_str(&v["bucket_display_name"]),
        surface: opt_str(&v["surface"]),
        sharing_scope,
        reset_time: opt_str(&v["reset_time"]),
        capacity,
        capacity_unit: opt_str(&v["capacity_unit"]),
        window: opt_str(&v["window"]),
        no_limit,
        remaining_units_est,
        max_tokens: opt_i64(&v["max_tokens"]),
        max_output_tokens: opt_i64(&v["max_output_tokens"]),
        metering,
        probe_detail: opt_str(&v["probe_detail"]).map(|s| redact_secrets(&s)),
        ttl_ms: opt_i64(&v["ttl_ms"]),
        meta: redact_json(&Value::Object(meta)),
    })
}

/// Returns `true` when a `models` row has not expired at `now_ms`.
pub fn is_model_row_active(ttl_ms: Option<i64>, updated_at: i64, now_ms: i64) -> bool {
    ttl_ms.is_none_or(|t| updated_at.saturating_add(t.max(0)) > now_ms)
}

/// Parses a legacy `models.json` payload (`{"models": [...]}` or `[...]`) and returns all
/// non-expired, redacted [`ModelRecord`] entries at `now_ms`.
pub fn parse_legacy_models_value(parsed: &Value, now_ms: i64) -> Result<Vec<ModelRecord>, String> {
    let items = parsed
        .get("models")
        .and_then(Value::as_array)
        .or_else(|| parsed.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut out = Vec::new();
    for item in items {
        let rec = model_record_from_json(item)?;
        let updated_at = opt_i64(&item["updated_at"]).unwrap_or(now_ms);
        if is_model_row_active(rec.ttl_ms, updated_at, now_ms) {
            out.push(rec);
        }
    }
    Ok(out)
}

/// Projects a serialized versioned `models` row object into its UI JSON representation at `now_ms`,
/// applying [`effective_model_health`] and flattening `meta` without clobbering top-level fields.
pub fn project_model_ui_json(
    mut obj: Map<String, Value>,
    view: &ModelRowView<'_>,
    now_ms: i64,
) -> Value {
    let health = effective_model_health(view.status, view.available, view.cooldown_until, now_ms);
    let meta = obj.remove("meta");
    obj.insert("slug".into(), json!(view.id));
    obj.insert("backend".into(), json!(view.provider));
    obj.insert("status".into(), json!(health.status));
    obj.insert("available".into(), json!(health.available));
    if health.cooldown_expired {
        obj.remove("cooldown_until");
        obj.remove("last_error");
    }
    if let Some(Value::Object(m)) = meta {
        for (k, v) in m {
            obj.entry(k).or_insert(v);
        }
    }
    Value::Object(obj)
}

/// Returns `true` when `(id, provider)` matches `target` (exact `id`, `provider/id`, or
/// `provider:id`).
pub fn model_id_matches_target(id: &str, provider: &str, target: &str) -> bool {
    let target = target.trim();
    if target.is_empty() {
        return false;
    }
    let id = id.trim();
    if id == target {
        return true;
    }
    let prov = provider.trim();
    if prov.is_empty() {
        return false;
    }
    target
        .split_once('/')
        .or_else(|| target.split_once(':'))
        .is_some_and(|(p, rest)| p.trim() == prov && rest.trim() == id)
}

/// Selects the default model ID from ordered active rows, preferring a healthy `preferred` match
/// and otherwise the first healthy unthrottled row (ranking `live` ahead of other healthy states).
pub fn pick_default_model_view<'a>(
    rows: impl IntoIterator<Item = ModelRowView<'a>>,
    preferred: &str,
    now_ms: i64,
) -> Option<String> {
    let preferred = preferred.trim();
    rows.into_iter()
        .enumerate()
        .filter_map(|(i, r)| {
            if r.id.trim().is_empty() {
                return None;
            }
            let is_preferred =
                !preferred.is_empty() && model_id_matches_target(r.id, r.provider, preferred);
            let unthrottled = is_unthrottled_quota(r.no_limit, r.metering, r.bucket_id, r.tier);
            if !is_preferred && !unthrottled {
                return None;
            }
            let health = effective_model_health(r.status, r.available, r.cooldown_until, now_ms);
            health.is_healthy().then_some((i, r.id, health, is_preferred))
        })
        .min_by_key(|(i, _, health, is_preferred)| {
            (!*is_preferred, !health.status.eq_ignore_ascii_case("live"), *i)
        })
        .map(|(_, id, _, _)| id.to_string())
}

fn push_unique_str(out: &mut Vec<String>, raw: &str) {
    let s = raw.trim();
    if !s.is_empty() && !out.iter().any(|existing| existing == s) {
        out.push(s.to_string());
    }
}

fn collect_str_array(out: &mut Vec<String>, val: Option<&Value>) {
    if let Some(arr) = val.and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str() {
                push_unique_str(out, s);
            }
        }
    }
}

/// Extracts ordered, deduplicated effective quota bucket keys (`bucket_key`, `buckets`, `slot:<id>`,
/// or synthesized `<provider>[:<surface>]:<bucket_id>`) from a model record or JSON object.
pub fn extract_effective_bucket_keys(
    primary: Option<&Map<String, Value>>,
    meta: Option<&Map<String, Value>>,
    provider: Option<&str>,
    surface: Option<&str>,
    bucket_id: Option<&str>,
) -> Vec<String> {
    let mut out = Vec::new();
    for src in [primary, meta].into_iter().flatten() {
        collect_str_array(&mut out, src.get("effective_bucket_keys"));
        collect_str_array(&mut out, src.get("effectiveBucketKeys"));
        collect_str_array(&mut out, src.get("buckets"));
        if let Some(bk) =
            non_empty_trimmed(src.get("bucket_key")).or_else(|| non_empty_trimmed(src.get("bucketKey")))
        {
            push_unique_str(&mut out, &bk);
        }
        if let Some(sid) = non_empty_trimmed(src.get("slot_id"))
            .or_else(|| non_empty_trimmed(src.get("slotId")))
            .or_else(|| non_empty_trimmed(src.get("slot_family")))
            .or_else(|| non_empty_trimmed(src.get("slotFamily")))
        {
            let slot_key = if sid.starts_with("slot:") { sid } else { format!("slot:{sid}") };
            push_unique_str(&mut out, &slot_key);
        }
    }
    let has_non_slot_bucket = out.iter().any(|k| !k.starts_with("slot:"));
    if !has_non_slot_bucket {
        if let Some(bid) = bucket_id.map(str::trim).filter(|s| !s.is_empty()) {
            let key = if bid.contains(':') {
                bid.to_string()
            } else if let Some(prov) = provider.map(str::trim).filter(|s| !s.is_empty()) {
                if let Some(surf) = surface.map(str::trim).filter(|s| !s.is_empty()) {
                    format!("{prov}:{surf}:{bid}")
                } else {
                    format!("{prov}:{bid}")
                }
            } else {
                bid.to_string()
            };
            push_unique_str(&mut out, &key);
        }
    }
    out
}

fn opt_u64(v: Option<&Value>) -> Option<u64> {
    v.and_then(|x| x.as_u64().or_else(|| x.as_i64().and_then(|i| u64::try_from(i).ok())))
        .filter(|&n| n > 0)
}

/// Extracts context-window / tier metadata from `context_tiers`, `tier_cutoff_tokens`, and `max_tokens`.
pub fn extract_context_tiers(
    primary: Option<&Map<String, Value>>,
    meta: Option<&Map<String, Value>>,
    max_tokens: Option<i64>,
) -> Vec<ModelContextTier> {
    for src in [primary, meta].into_iter().flatten() {
        if let Some(arr) = src
            .get("context_tiers")
            .or_else(|| src.get("contextTiers"))
            .and_then(Value::as_array)
        {
            let mut parsed = Vec::new();
            for item in arr {
                if let Some(obj) = item.as_object() {
                    if let Some(tier) = non_empty_trimmed(obj.get("tier")) {
                        parsed.push(ModelContextTier {
                            tier,
                            max_input_tokens: opt_u64(
                                obj.get("max_input_tokens").or_else(|| obj.get("maxInputTokens")),
                            ),
                            cutoff_tokens: opt_u64(
                                obj.get("cutoff_tokens").or_else(|| obj.get("cutoffTokens")),
                            ),
                        });
                    }
                }
            }
            if !parsed.is_empty() {
                return parsed;
            }
        }
    }
    let max_tok = max_tokens.and_then(|n| u64::try_from(n).ok()).filter(|&n| n > 0).or_else(|| {
        [primary, meta]
            .into_iter()
            .flatten()
            .find_map(|src| opt_u64(src.get("max_tokens").or_else(|| src.get("maxTokens"))))
    });
    let cutoff = [primary, meta].into_iter().flatten().find_map(|src| {
        opt_u64(
            src.get("tier_cutoff_tokens")
                .or_else(|| src.get("tierCutoffTokens"))
                .or_else(|| src.get("long_context_cutoff_tokens")),
        )
    });
    match (cutoff, max_tok) {
        (Some(c), Some(m)) if m > c => vec![
            ModelContextTier {
                tier: "standard".to_string(),
                max_input_tokens: Some(c),
                cutoff_tokens: Some(c),
            },
            ModelContextTier {
                tier: "long".to_string(),
                max_input_tokens: Some(m),
                cutoff_tokens: Some(c),
            },
        ],
        (Some(c), _) => vec![ModelContextTier {
            tier: "standard".to_string(),
            max_input_tokens: Some(c),
            cutoff_tokens: Some(c),
        }],
        (None, Some(m)) => vec![ModelContextTier {
            tier: "standard".to_string(),
            max_input_tokens: Some(m),
            cutoff_tokens: None,
        }],
        (None, None) => Vec::new(),
    }
}

/// Validates a model identifier's lexical shape (non-empty, `<= 128` ASCII bytes, no whitespace,
/// control chars, or leading `-` CLI flag ambiguity).
pub fn validate_model_id_syntax(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("model must not be empty".into());
    }
    if trimmed != raw || trimmed.chars().any(char::is_whitespace) {
        return Err(format!("invalid model id '{raw}': whitespace is not allowed"));
    }
    if trimmed.len() > 128 {
        return Err("invalid model id: exceeds 128 characters".into());
    }
    if trimmed.starts_with('-') || trimmed.contains("..") {
        return Err(format!("invalid model id '{trimmed}'"));
    }
    if !trimmed.bytes().all(|b| {
        b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'@' | b'+' | b'-')
    }) {
        return Err(format!("invalid model id '{trimmed}': contains disallowed characters"));
    }
    Ok(trimmed.to_string())
}

fn extract_catalog_source_links(
    primary: Option<&Map<String, Value>>,
    meta: Option<&Map<String, Value>>,
) -> Vec<CatalogSourceLink> {
    let mut out = Vec::new();
    let mut seen = Vec::new();
    let push_link =
        |label: String, url: String, out: &mut Vec<CatalogSourceLink>, seen: &mut Vec<String>| {
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                return;
            }
            if !seen.contains(&url) {
                seen.push(url.clone());
                out.push(CatalogSourceLink { label, url });
            }
        };
    for src in [primary, meta].into_iter().flatten() {
        if let Some(arr) = src.get("endpoints").and_then(Value::as_array) {
            for ep in arr {
                let Some(obj) = ep.as_object() else { continue };
                let Some(url) = non_empty_trimmed(obj.get("config_url")) else { continue };
                let label = non_empty_trimmed(obj.get("surface"))
                    .unwrap_or_else(|| "Endpoint config".to_string());
                push_link(label, url, &mut out, &mut seen);
            }
        }
        if let Some(arr) = src.get("source_links").and_then(Value::as_array) {
            for sl in arr {
                let Some(obj) = sl.as_object() else { continue };
                let Some(url) = non_empty_trimmed(obj.get("url")) else { continue };
                let label =
                    non_empty_trimmed(obj.get("label")).unwrap_or_else(|| "Source".to_string());
                push_link(label, url, &mut out, &mut seen);
            }
        }
    }
    out
}

/// Projects a single active `models` table row view into a [`RegisteredModelOption`].
pub fn model_view_to_registered_option(
    r: &ModelRowView<'_>,
    now_ms: i64,
) -> Option<RegisteredModelOption> {
    let id = r.id.trim();
    if id.is_empty() {
        return None;
    }
    let health = effective_model_health(r.status, r.available, r.cooldown_until, now_ms);
    let source_plugin = non_empty_trimmed(r.meta.get("source_plugin"))
        .unwrap_or_else(|| MODELS_PLUGIN_NAME.to_string());
    let label = {
        let d = r.display_name.trim();
        if d.is_empty() { id.to_string() } else { d.to_string() }
    };
    let provider = (!r.provider.trim().is_empty()).then(|| r.provider.trim().to_string());
    let tier = (!r.tier.trim().is_empty()).then(|| r.tier.trim().to_string());
    let status = (!health.status.trim().is_empty()).then(|| health.status.trim().to_string());
    let mut aliases: Vec<String> = r
        .meta
        .get("aliases")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| non_empty_trimmed(Some(v)))
        .filter(|a| a != id)
        .collect();
    aliases.sort();
    aliases.dedup();
    let available = health.available && !status_means_unavailable(&health.status);
    let meta_obj = r.meta.as_object();
    let surface = r
        .surface
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| meta_obj.and_then(|m| non_empty_trimmed(m.get("surface"))));
    let bucket_id = r.bucket_id.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let effective_bucket_keys = extract_effective_bucket_keys(
        None,
        meta_obj,
        provider.as_deref(),
        surface.as_deref(),
        bucket_id.as_deref(),
    );
    let context_tiers = extract_context_tiers(None, meta_obj, r.max_tokens);
    let cooldown_until = r.cooldown_until.filter(|&ts| ts > now_ms);
    let last_error = r.last_error.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let cost_shorthand = meta_obj.and_then(|m| {
        non_empty_trimmed(m.get("cost_shorthand"))
            .or_else(|| non_empty_trimmed(m.get("cost_summary")))
    });
    let in_config = meta_obj.and_then(|m| m.get("in_config").and_then(Value::as_bool));
    let source_links = extract_catalog_source_links(None, meta_obj);
    Some(RegisteredModelOption {
        id: id.to_string(),
        label,
        sources: vec![source_plugin.clone()],
        source_plugin,
        provider,
        tier,
        status,
        available,
        aliases,
        effective_bucket_keys,
        context_tiers,
        surface,
        bucket_id,
        no_limit: r.no_limit.then_some(true),
        cooldown_until,
        last_error,
        max_tokens: r.max_tokens,
        max_output_tokens: r.max_output_tokens,
        cost_shorthand,
        in_config,
        source_links,
    })
}

/// Projects a generic JSON model object (from a plugin table row, node body, static object payload,
/// or `UiModelCatalog` hook) into a [`RegisteredModelOption`].
pub fn model_option_from_json(
    val: &Value,
    default_source_plugin: &str,
) -> Option<RegisteredModelOption> {
    let obj = val.as_object()?;
    let meta_obj = obj.get("meta").and_then(Value::as_object);
    let raw_id = non_empty_trimmed(obj.get("slug"))
        .or_else(|| non_empty_trimmed(obj.get("id")))
        .or_else(|| non_empty_trimmed(obj.get("name")))?;
    let id = strip_model_prefix(&raw_id).trim().to_string();
    if id.is_empty() {
        return None;
    }
    let label = non_empty_trimmed(obj.get("display_name"))
        .or_else(|| non_empty_trimmed(obj.get("label")))
        .or_else(|| non_empty_trimmed(obj.get("title")))
        .or_else(|| non_empty_trimmed(obj.get("name")))
        .unwrap_or_else(|| id.clone());
    let source_plugin = non_empty_trimmed(obj.get("source_plugin"))
        .unwrap_or_else(|| default_source_plugin.to_string());
    let provider =
        non_empty_trimmed(obj.get("provider")).or_else(|| non_empty_trimmed(obj.get("backend")));
    let tier = non_empty_trimmed(obj.get("tier"));
    let status = non_empty_trimmed(obj.get("status"));
    let explicit_avail = obj.get("available").and_then(Value::as_bool).unwrap_or(true);
    let available = explicit_avail && !status.as_deref().is_some_and(status_means_unavailable);
    let mut aliases: Vec<String> = obj
        .get("aliases")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .chain(
            meta_obj
                .and_then(|m| m.get("aliases"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten(),
        )
        .filter_map(|v| non_empty_trimmed(Some(v)))
        .filter(|a| a != &id)
        .collect();
    if let Some(orig_id) = non_empty_trimmed(obj.get("id")) {
        if orig_id != id && !aliases.contains(&orig_id) {
            aliases.push(orig_id);
        }
    }
    aliases.sort();
    aliases.dedup();
    let surface = non_empty_trimmed(obj.get("surface"))
        .or_else(|| meta_obj.and_then(|m| non_empty_trimmed(m.get("surface"))));
    let bucket_id = non_empty_trimmed(obj.get("bucket_id"));
    let effective_bucket_keys = extract_effective_bucket_keys(
        Some(obj),
        meta_obj,
        provider.as_deref(),
        surface.as_deref(),
        bucket_id.as_deref(),
    );
    let max_tokens = obj.get("max_tokens").and_then(opt_i64);
    let max_output_tokens = obj.get("max_output_tokens").and_then(opt_i64);
    let context_tiers = extract_context_tiers(Some(obj), meta_obj, max_tokens);
    let no_limit = obj.get("no_limit").and_then(Value::as_bool).filter(|&b| b);
    let cooldown_until = obj.get("cooldown_until").and_then(opt_i64);
    let last_error = non_empty_trimmed(obj.get("last_error"));
    let cost_shorthand = non_empty_trimmed(obj.get("cost_shorthand")).or_else(|| {
        meta_obj.and_then(|m| {
            non_empty_trimmed(m.get("cost_shorthand"))
                .or_else(|| non_empty_trimmed(m.get("cost_summary")))
        })
    });
    let in_config = obj
        .get("in_config")
        .and_then(Value::as_bool)
        .or_else(|| meta_obj.and_then(|m| m.get("in_config").and_then(Value::as_bool)));
    let source_links = extract_catalog_source_links(Some(obj), meta_obj);
    Some(RegisteredModelOption {
        id,
        label,
        sources: vec![source_plugin.clone()],
        source_plugin,
        provider,
        tier,
        status,
        available,
        aliases,
        effective_bucket_keys,
        context_tiers,
        surface,
        bucket_id,
        no_limit,
        cooldown_until,
        last_error,
        max_tokens,
        max_output_tokens,
        cost_shorthand,
        in_config,
        source_links,
    })
}
