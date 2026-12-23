//! Typed `Model.meta` helpers, `quota_buckets`, and `quota_samples` ORM tables (`plugins/models`).

use impromptu_core::redact::{redact_json, redact_secrets};
use impromptu_turn::JsonSchema;

const TELEMETRY_DB_FILENAME: &str = "telemetry.db";
use impromptu_store::{
    store_table, Caller, CommitOp, Filter, OrderBy, Store, StoreRecord, TableQuery, VersionedRow,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

pub const QUOTA_SAMPLE_RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1000;
pub const MAX_QUOTA_SAMPLES_PER_BUCKET: usize = 1500;
pub const MAX_QUOTA_QUERY_LIMIT: usize = 100_000;
/// Default freshness SLA (`15m`) for `QuotaBucketMeta.staleAfterMs` (`specs/workbench.md` §4.2).
pub const DEFAULT_QUOTA_STALE_AFTER_MS: i64 = 900_000;
/// Extended freshness SLA (`45m`) for coarse background quota adapters (`specs/workbench.md` §4.2).
pub const COARSE_QUOTA_STALE_AFTER_MS: i64 = 2_700_000;
const PRUNE_BATCH_LIMIT: usize = 5000;
const STORE_QUERY_PAGE_LIMIT: usize = 5000;

/// Normalized OSS-pure quota governance regime (`specs/workbench.md` §4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuotaRegime {
    /// Finite per-user or per-project allowance over a reset window (`remaining_fraction`, `reset_time_ms`).
    WindowedPool,
    /// Shared pool or dedicated slot governed by per-user fair-share + overload guardrails.
    SharedGuardrail,
    /// Short-window RPM/TPM ceiling (1m–15m utilization / 429 rate).
    RateCeiling,
    /// Explicitly unthrottled endpoint (`no_limit = true`).
    Unmetered,
    /// Provider or CLI adapter offers no upstream quota reading — never fake `0%`.
    Unknown,
}

impl QuotaRegime {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WindowedPool => "windowed_pool",
            Self::SharedGuardrail => "shared_guardrail",
            Self::RateCeiling => "rate_ceiling",
            Self::Unmetered => "unmetered",
            Self::Unknown => "unknown",
        }
    }
}

/// Normalized pool topology kind in [`QuotaBucketMeta`] (`poolKind`: `'model' | 'slot'`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuotaPoolKind {
    Model,
    Slot,
}

impl QuotaPoolKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Slot => "slot",
        }
    }
}

/// Normalized sharing scope for a [`QuotaBucket`] (`'isolated' | 'shared_user' | 'shared_pool'`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuotaSharingScope {
    Isolated,
    SharedUser,
    SharedPool,
}

impl QuotaSharingScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Isolated => "isolated",
            Self::SharedUser => "shared_user",
            Self::SharedPool => "shared_pool",
        }
    }

    pub fn classify(raw: &str, pool_kind: QuotaPoolKind) -> Self {
        let s = raw.trim().to_ascii_lowercase();
        if s == "shared_pool" || s.contains("pool") || s.contains("slot") || pool_kind == QuotaPoolKind::Slot {
            if s.starts_with("isolated") {
                Self::Isolated
            } else {
                Self::SharedPool
            }
        } else if s == "shared_user" || s.starts_with("shared") {
            Self::SharedUser
        } else {
            Self::Isolated
        }
    }
}

fn validate_non_neg_finite(name: &str, val: f64) -> Result<f64, String> {
    if !val.is_finite() {
        return Err(format!("quota_bucket.meta '{name}' must be finite"));
    }
    if val < 0.0 {
        return Err(format!("quota_bucket.meta '{name}' must be non-negative"));
    }
    Ok(val)
}

fn validate_opt_non_neg_finite(name: &str, val: Option<f64>) -> Result<Option<f64>, String> {
    val.map(|v| validate_non_neg_finite(name, v)).transpose()
}

fn validate_opt_pct(name: &str, val: Option<f64>) -> Result<Option<f64>, String> {
    val.map(|v| validate_non_neg_finite(name, v).map(|clean| clean.clamp(0.0, 100.0))).transpose()
}

fn validate_unit_ratio(name: &str, val: f64) -> Result<f64, String> {
    let clean = validate_non_neg_finite(name, val)?;
    if clean > 1.0 {
        return Err(format!("quota_bucket.meta '{name}' must be <= 1.0"));
    }
    Ok(clean)
}

/// Single fair-share guardrail dimension (`qps`, `input_tps`, or `output_tps`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GuardrailDim {
    pub mine: f64,
    pub pool: f64,
    pub min_floor: f64,
    pub share_fraction: f64,
    pub effective_ceiling: f64,
    pub proximity: f64,
}

impl GuardrailDim {
    /// Constructs a validated dimension with derived `effective_ceiling = max(min_floor, share_fraction * pool)`
    /// and `proximity = mine / effective_ceiling` (`0.0` when `effective_ceiling == 0.0`).
    pub fn compute(
        mine: f64,
        pool: f64,
        min_floor: f64,
        share_fraction: f64,
    ) -> Result<Self, String> {
        let mine = validate_non_neg_finite("guardrail.dims.mine", mine)?;
        let pool = validate_non_neg_finite("guardrail.dims.pool", pool)?;
        let min_floor = validate_non_neg_finite("guardrail.dims.minFloor", min_floor)?;
        let share_fraction = validate_unit_ratio("guardrail.dims.shareFraction", share_fraction)?;
        let effective_ceiling = min_floor.max(share_fraction * pool);
        let proximity = if effective_ceiling > 0.0 { mine / effective_ceiling } else { 0.0 };
        Self { mine, pool, min_floor, share_fraction, effective_ceiling, proximity }.normalized()
    }

    pub fn normalized(mut self) -> Result<Self, String> {
        self.mine = validate_non_neg_finite("guardrail.dims.mine", self.mine)?;
        self.pool = validate_non_neg_finite("guardrail.dims.pool", self.pool)?;
        self.min_floor = validate_non_neg_finite("guardrail.dims.minFloor", self.min_floor)?;
        self.share_fraction =
            validate_unit_ratio("guardrail.dims.shareFraction", self.share_fraction)?;
        self.effective_ceiling =
            validate_non_neg_finite("guardrail.dims.effectiveCeiling", self.effective_ceiling)?;
        self.proximity = validate_non_neg_finite("guardrail.dims.proximity", self.proximity)?;
        Ok(self)
    }
}

/// Three- or four-axis fair-share guardrail dimensions (`qps`, `input_tps`, optional `uncached_input_tps`, `output_tps`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuotaGuardrailDims {
    pub qps: GuardrailDim,
    pub input_tps: GuardrailDim,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncached_input_tps: Option<GuardrailDim>,
    pub output_tps: GuardrailDim,
}

impl QuotaGuardrailDims {
    pub fn normalized(self) -> Result<Self, String> {
        Ok(Self {
            qps: self.qps.normalized()?,
            input_tps: self.input_tps.normalized()?,
            uncached_input_tps: self
                .uncached_input_tps
                .map(GuardrailDim::normalized)
                .transpose()?,
            output_tps: self.output_tps.normalized()?,
        })
    }

    pub fn max_proximity(&self) -> f64 {
        self.qps
            .proximity
            .max(self.input_tps.proximity)
            .max(self.uncached_input_tps.as_ref().map_or(0.0, |d| d.proximity))
            .max(self.output_tps.proximity)
    }
}

/// Single 24h mine-vs-pool time-series point on a shared-slot [`QuotaGuardrail`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GuardrailSeriesPoint {
    pub ts_ms: i64,
    pub mine_qps: f64,
    pub pool_qps: f64,
    pub mine_in_tps: f64,
    pub pool_in_tps: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mine_uncached_in_tps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_uncached_in_tps: Option<f64>,
    pub mine_out_tps: f64,
    pub pool_out_tps: f64,
}

impl GuardrailSeriesPoint {
    pub fn normalized(mut self) -> Result<Self, String> {
        self.mine_qps = validate_non_neg_finite("guardrail.series24h.mineQps", self.mine_qps)?;
        self.pool_qps = validate_non_neg_finite("guardrail.series24h.poolQps", self.pool_qps)?;
        self.mine_in_tps =
            validate_non_neg_finite("guardrail.series24h.mineInTps", self.mine_in_tps)?;
        self.pool_in_tps =
            validate_non_neg_finite("guardrail.series24h.poolInTps", self.pool_in_tps)?;
        self.mine_uncached_in_tps = validate_opt_non_neg_finite(
            "guardrail.series24h.mineUncachedInTps",
            self.mine_uncached_in_tps,
        )?;
        self.pool_uncached_in_tps = validate_opt_non_neg_finite(
            "guardrail.series24h.poolUncachedInTps",
            self.pool_uncached_in_tps,
        )?;
        self.mine_out_tps =
            validate_non_neg_finite("guardrail.series24h.mineOutTps", self.mine_out_tps)?;
        self.pool_out_tps =
            validate_non_neg_finite("guardrail.series24h.poolOutTps", self.pool_out_tps)?;
        Ok(self)
    }
}

/// Canonical trailing-5-minute evaluation window (`300_000 ms`) for `metrics5m` and quota dials.
pub const TRAILING_5M_WINDOW_MS: i64 = 5 * 60 * 1_000;

pub use impromptu_turn::QuotaWindow;

/// Vendor-neutral mine-vs-pool summary for one [`QuotaWindow`] in `QuotaGuardrail.windows`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct SlotWindowSummary {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ts_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_hours: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_hours: Option<u32>,
    pub mine_requests: f64,
    pub pool_requests: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mine_errors_429: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool_errors_429: Option<f64>,
    pub mine_tokens_in: f64,
    pub pool_tokens_in: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mine_tokens_cached: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mine_uncached_in: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool_uncached_in: Option<f64>,
    pub mine_tokens_out: f64,
    pub pool_tokens_out: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mine_tokens_thought: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool_tokens_thought: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_share_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_share_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_hit_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttft_p50_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decode_util_pct: Option<f64>,
}

impl SlotWindowSummary {
    pub fn normalized(mut self) -> Result<Self, String> {
        self.mine_requests =
            validate_non_neg_finite("guardrail.windows.mineRequests", self.mine_requests)?;
        self.pool_requests =
            validate_non_neg_finite("guardrail.windows.poolRequests", self.pool_requests)?;
        self.mine_errors_429 =
            validate_opt_non_neg_finite("guardrail.windows.mineErrors429", self.mine_errors_429)?;
        self.pool_errors_429 =
            validate_opt_non_neg_finite("guardrail.windows.poolErrors429", self.pool_errors_429)?;
        self.mine_tokens_in =
            validate_non_neg_finite("guardrail.windows.mineTokensIn", self.mine_tokens_in)?;
        self.pool_tokens_in =
            validate_non_neg_finite("guardrail.windows.poolTokensIn", self.pool_tokens_in)?;
        self.mine_tokens_cached = validate_opt_non_neg_finite(
            "guardrail.windows.mineTokensCached",
            self.mine_tokens_cached,
        )?;
        self.mine_uncached_in = validate_opt_non_neg_finite(
            "guardrail.windows.mineUncachedIn",
            self.mine_uncached_in,
        )?;
        self.pool_uncached_in = validate_opt_non_neg_finite(
            "guardrail.windows.poolUncachedIn",
            self.pool_uncached_in,
        )?;
        self.mine_tokens_out =
            validate_non_neg_finite("guardrail.windows.mineTokensOut", self.mine_tokens_out)?;
        self.pool_tokens_out =
            validate_non_neg_finite("guardrail.windows.poolTokensOut", self.pool_tokens_out)?;
        self.mine_tokens_thought = validate_opt_non_neg_finite(
            "guardrail.windows.mineTokensThought",
            self.mine_tokens_thought,
        )?;
        self.pool_tokens_thought = validate_opt_non_neg_finite(
            "guardrail.windows.poolTokensThought",
            self.pool_tokens_thought,
        )?;
        self.request_share_pct =
            validate_opt_pct("guardrail.windows.requestSharePct", self.request_share_pct)?;
        self.token_share_pct =
            validate_opt_pct("guardrail.windows.tokenSharePct", self.token_share_pct)?;
        self.cache_hit_pct =
            validate_opt_pct("guardrail.windows.cacheHitPct", self.cache_hit_pct)?;
        self.ttft_p50_ms =
            validate_opt_non_neg_finite("guardrail.windows.ttftP50Ms", self.ttft_p50_ms)?;
        self.decode_util_pct =
            validate_opt_pct("guardrail.windows.decodeUtilPct", self.decode_util_pct)?;
        Ok(self)
    }
}

/// Optional serving-health snapshot attached to a [`QuotaGuardrail`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct GuardrailHealth {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_hit_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttft_p50_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decode_util_pct: Option<f64>,
}

impl GuardrailHealth {
    pub fn is_empty(&self) -> bool {
        self.cache_hit_pct.is_none() && self.ttft_p50_ms.is_none() && self.decode_util_pct.is_none()
    }

    pub fn normalized(mut self) -> Result<Self, String> {
        self.cache_hit_pct =
            validate_opt_pct("guardrail.health.cacheHitPct", self.cache_hit_pct)?;
        self.ttft_p50_ms =
            validate_opt_non_neg_finite("guardrail.health.ttftP50Ms", self.ttft_p50_ms)?;
        self.decode_util_pct =
            validate_opt_pct("guardrail.health.decodeUtilPct", self.decode_util_pct)?;
        Ok(self)
    }
}

/// Provenance link supplied by a downstream adapter (`{ label, url }`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QuotaSourceLink {
    pub label: String,
    pub url: String,
}

impl QuotaSourceLink {
    pub fn normalized(mut self) -> Result<Self, String> {
        self.label = redact_secrets(self.label.trim());
        self.url = redact_secrets(self.url.trim());
        if self.label.is_empty() || self.url.is_empty() {
            return Err("quota_bucket.meta 'guardrail.sourceLinks' requires non-empty label and url".into());
        }
        let has_http_scheme = self
            .url
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
            || self
                .url
                .get(..8)
                .is_some_and(|p| p.eq_ignore_ascii_case("https://"));
        if !has_http_scheme {
            return Err(
                "quota_bucket.meta 'guardrail.sourceLinks.url' must use http:// or https://".into(),
            );
        }
        Ok(self)
    }
}

/// Shared-slot / fair-share guardrail telemetry embedded in [`QuotaBucketMeta`] (`specs/workbench.md` §4.2).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QuotaGuardrail {
    pub slot_id: String,
    pub updated_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_ts_ms: Option<i64>,
    pub require_overload: bool,
    pub endpoint_overloaded: bool,
    pub volume_floor_met: bool,
    pub would_trigger: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clamp_hours: Option<f64>,
    pub dims: QuotaGuardrailDims,
    #[serde(default, rename = "series24h", skip_serializing_if = "Vec::is_empty")]
    pub series_24h: Vec<GuardrailSeriesPoint>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub windows: BTreeMap<QuotaWindow, SlotWindowSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<GuardrailHealth>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_links: Vec<QuotaSourceLink>,
}

impl QuotaGuardrail {
    pub fn normalized(mut self) -> Result<Self, String> {
        self.slot_id = redact_secrets(self.slot_id.trim());
        if self.slot_id.is_empty() {
            return Err("quota_bucket.meta 'guardrail.slotId' must not be empty".into());
        }
        if let Some(ts) = self.sample_ts_ms {
            if ts <= 0 {
                return Err("quota_bucket.meta 'guardrail.sampleTsMs' must be positive".into());
            }
        }
        self.clamp_hours =
            validate_opt_non_neg_finite("guardrail.clampHours", self.clamp_hours)?;
        self.dims = self.dims.normalized()?;
        self.series_24h = self
            .series_24h
            .into_iter()
            .map(GuardrailSeriesPoint::normalized)
            .collect::<Result<Vec<_>, _>>()?;
        self.windows = self
            .windows
            .into_iter()
            .map(|(k, v)| v.normalized().map(|nv| (k, nv)))
            .collect::<Result<BTreeMap<_, _>, _>>()?;
        self.health = self
            .health
            .map(GuardrailHealth::normalized)
            .transpose()?
            .filter(|h| !h.is_empty());
        self.source_links = self
            .source_links
            .into_iter()
            .map(QuotaSourceLink::normalized)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(self)
    }
}

/// Vendor-neutral trailing-5-minute per-metric usage vs effective allowed level on a quota bucket
/// or shared slot.
///
/// `usage = Some(0.0)` represents verified zero usage in the window; `usage = None` represents an
/// unreported metric (`—`). For share-capped shared-slot metrics (e.g. a `25%` active level),
/// `share_limit` carries the active per-user share fraction (`0.25`) and `share_usage` carries the
/// observed per-user share fraction (`0.025` -> `10%` of the `25%` level), while `level` carries
/// the effective per-user ceiling in `unit` (`max(min_floor, share_limit * pool)`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct QuotaMetric5m {
    pub id: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub share_limit: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub share_usage: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_floor: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ts_ms: Option<i64>,
}

impl QuotaMetric5m {
    pub fn normalized(mut self) -> Result<Self, String> {
        self.id = redact_secrets(self.id.trim());
        if self.id.is_empty() {
            return Err("quota_bucket.meta 'metrics5m.id' must not be empty".into());
        }
        self.label = redact_secrets(self.label.trim());
        if self.label.is_empty() {
            self.label = self.id.clone();
        }
        self.usage = validate_opt_non_neg_finite("metrics5m.usage", self.usage)?;
        self.level = validate_opt_non_neg_finite("metrics5m.level", self.level)?;
        self.unit = self
            .unit
            .map(|u| redact_secrets(u.trim()))
            .filter(|u| !u.is_empty());
        self.share_limit = match self.share_limit {
            Some(v) => Some(validate_unit_ratio("metrics5m.shareLimit", v)?),
            None => None,
        };
        self.share_usage = validate_opt_non_neg_finite("metrics5m.shareUsage", self.share_usage)?;
        self.pool = validate_opt_non_neg_finite("metrics5m.pool", self.pool)?;
        self.min_floor = validate_opt_non_neg_finite("metrics5m.minFloor", self.min_floor)?;
        if let Some(ts) = self.ts_ms {
            if ts <= 0 {
                return Err("quota_bucket.meta 'metrics5m.tsMs' must be positive".into());
            }
        }
        Ok(self)
    }

    /// True when the active level explicitly blocks all usage (`0%` / `0` level with no positive
    /// floor or positive share allowance).
    pub fn is_blocked_level(&self) -> bool {
        let floor_pos = self.min_floor.is_some_and(|f| f > 0.0);
        if floor_pos {
            return false;
        }
        match (self.level, self.share_limit) {
            (Some(l), Some(s)) => l == 0.0 && s == 0.0,
            (Some(l), None) => l == 0.0,
            (None, Some(s)) => s == 0.0,
            (None, None) => false,
        }
    }

    /// Unclamped non-negative ratio (`usage / effective_level`, e.g. `0.10` for `10%` of a `25%`
    /// level, `1.20` for `120%` over-level burst), or `None` when unreported or blocked (`0`).
    pub fn usage_of_level_ratio(&self) -> Option<f64> {
        if let (Some(u), Some(l)) = (self.usage, self.level) {
            if l > 0.0 {
                return Some(u / l);
            }
        }
        if let (Some(su), Some(sl)) = (self.share_usage, self.share_limit) {
            if sl > 0.0 {
                return Some(su / sl);
            }
        }
        if let (Some(u), Some(sl)) = (self.usage, self.share_limit) {
            if sl > 0.0 && u == 0.0 {
                return Some(0.0);
            }
        }
        None
    }
}

/// Reserved `models.quota_dial` value that forces built-in generic cap-proximity (`used / cap`)
/// across active metered pools even when a model plugin publishes a [`QuotaDialSignal`].
pub const QUOTA_DIAL_DEFAULT_MODE: &str = "default";

fn is_safe_quota_target_route(route: &str) -> bool {
    for prefix in ["?view=quota", "?view=guardrails"] {
        if let Some(rest) = route.strip_prefix(prefix) {
            return rest.is_empty() || rest.starts_with('&');
        }
    }
    false
}

/// Vendor-neutral plugin-extensible signal wiring for the topbar `models.quota_pill` dial.
///
/// Any model plugin may attach a `dial` signal to its [`QuotaBucketMeta`]. Dial resolution
/// follows strict 3-tier precedence: explicit `models.quota_dial` setting -> active default
/// model's plugin `dial` wiring (if any) -> max cap proximity (`used / cap`) across active
/// metered pools. `value = Some(0.0)` / `ratio = Some(0.0)` denotes verified idle usage;
/// `None` denotes unreported telemetry (`—`, never fabricated `0%`); `cap = Some(0.0)` with
/// `ratio = None` denotes a blocked zero-allowance cap.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct QuotaDialSignal {
    /// Plugin dial-source identifier selectable via `[models].quota_dial`.
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cap: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ratio: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ts_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stale_after_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_pool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_route: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warn_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub danger_pct: Option<f64>,
}

impl QuotaDialSignal {
    pub fn normalized(mut self) -> Result<Self, String> {
        self.source = redact_secrets(self.source.trim());
        if self.source.is_empty() {
            return Err("quota_bucket.meta 'dial.source' must not be empty".into());
        }
        if self.source.eq_ignore_ascii_case(QUOTA_DIAL_DEFAULT_MODE) {
            return Err(
                "quota_bucket.meta 'dial.source' must not use reserved value 'default'".into(),
            );
        }
        self.value = validate_opt_non_neg_finite("dial.value", self.value)?;
        self.cap = validate_opt_non_neg_finite("dial.cap", self.cap)?;
        self.ratio = validate_opt_non_neg_finite("dial.ratio", self.ratio)?;
        let clean_opt_str =
            |s: Option<String>| s.map(|v| redact_secrets(v.trim())).filter(|v| !v.is_empty());
        self.unit = clean_opt_str(self.unit);
        self.label = clean_opt_str(self.label);
        self.window = clean_opt_str(self.window);
        self.target_pool = clean_opt_str(self.target_pool);
        self.target_route = clean_opt_str(self.target_route);
        if let Some(ref route) = self.target_route {
            if !is_safe_quota_target_route(route) {
                return Err(
                    "quota_bucket.meta 'dial.targetRoute' must start with '?view=quota' or '?view=guardrails'"
                        .into(),
                );
            }
        }
        if let Some(ts) = self.ts_ms {
            if ts <= 0 {
                return Err("quota_bucket.meta 'dial.tsMs' must be positive".into());
            }
        }
        if let Some(ms) = self.stale_after_ms {
            if ms <= 0 {
                return Err("quota_bucket.meta 'dial.staleAfterMs' must be positive".into());
            }
        }
        for (name, v) in [("dial.warnPct", self.warn_pct), ("dial.dangerPct", self.danger_pct)] {
            if let Some(p) = v {
                if !p.is_finite() || p <= 0.0 || p > 100.0 {
                    return Err(format!("quota_bucket.meta '{name}' must be within (0, 100]"));
                }
            }
        }
        if let (Some(w), Some(d)) = (self.warn_pct, self.danger_pct) {
            if w > d {
                return Err(
                    "quota_bucket.meta 'dial.warnPct' must not exceed 'dial.dangerPct'".into(),
                );
            }
        }
        Ok(self)
    }

    /// Returns the unclamped cap-proximity ratio (`>= 0.0`, e.g. `1.2` for `120%` of cap),
    /// or `None` when unreported or zero-cap blocked.
    pub fn cap_proximity_ratio(&self) -> Option<f64> {
        if let Some(r) = self.ratio.filter(|r| r.is_finite() && *r >= 0.0) {
            return Some(r);
        }
        match (self.value, self.cap) {
            (Some(v), Some(c)) if v.is_finite() && c.is_finite() && v >= 0.0 && c > 0.0 => {
                Some(v / c).filter(|r| r.is_finite())
            }
            _ => None,
        }
    }
}

/// Normalized OSS-pure `quota_buckets.meta` contract (`specs/workbench.md` §4.2).
///
/// Downstream provider adapters (both OSS `plugins/models/src/gemini` and private adapters) map
/// their native quota, slot, guardrail, and 429-tracking signals into this single typed structure.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct QuotaBucketMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub regime: Option<QuotaRegime>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool_kind: Option<QuotaPoolKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stale_after_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hidden: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub circuit_open_until_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rpm_limit: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tpm_limit: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub utilization_pct_15m: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_quota_429_count_1h: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_quota_429_pct_1h: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capacity_429_pct_1h: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub errors_429_tracked: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guardrail: Option<QuotaGuardrail>,
    #[serde(default, rename = "metrics5m", skip_serializing_if = "Vec::is_empty")]
    pub metrics_5m: Vec<QuotaMetric5m>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dial: Option<QuotaDialSignal>,
}

pub const QUOTA_BUCKET_META_KEYS: &[&str] = &[
    "regime",
    "poolKind",
    "staleAfterMs",
    "hidden",
    "circuitOpenUntilMs",
    "rpmLimit",
    "tpmLimit",
    "utilizationPct15m",
    "userQuota429Count1h",
    "userQuota429Pct1h",
    "capacity429Pct1h",
    "errors429Tracked",
    "guardrail",
    "metrics5m",
    "dial",
];

impl QuotaBucketMeta {
    pub fn normalized(mut self) -> Result<Self, String> {
        if let Some(ms) = self.stale_after_ms {
            if ms <= 0 {
                return Err("quota_bucket.meta 'staleAfterMs' must be positive".into());
            }
        }
        if let Some(until) = self.circuit_open_until_ms {
            if until < 0 {
                return Err("quota_bucket.meta 'circuitOpenUntilMs' must be non-negative".into());
            }
        }
        self.rpm_limit = validate_opt_non_neg_finite("rpmLimit", self.rpm_limit)?;
        self.tpm_limit = validate_opt_non_neg_finite("tpmLimit", self.tpm_limit)?;
        self.utilization_pct_15m =
            validate_opt_pct("utilizationPct15m", self.utilization_pct_15m)?;
        self.user_quota_429_pct_1h =
            validate_opt_pct("userQuota429Pct1h", self.user_quota_429_pct_1h)?;
        self.capacity_429_pct_1h =
            validate_opt_pct("capacity429Pct1h", self.capacity_429_pct_1h)?;
        // Never report fake 429 counts/rates when `errors429Tracked` is explicitly `false`.
        if self.errors_429_tracked == Some(false) {
            self.user_quota_429_count_1h = None;
            self.user_quota_429_pct_1h = None;
        }
        self.guardrail = self.guardrail.map(QuotaGuardrail::normalized).transpose()?;
        self.metrics_5m = self
            .metrics_5m
            .into_iter()
            .map(QuotaMetric5m::normalized)
            .collect::<Result<Vec<_>, _>>()?;
        self.dial = self.dial.map(QuotaDialSignal::normalized).transpose()?;
        Ok(self)
    }

    pub fn try_from_value(v: &Value) -> Result<Self, String> {
        if v.is_null() {
            return Ok(Self::default());
        }
        let Some(obj) = v.as_object() else {
            return Err("quota_bucket.meta must be a JSON object".into());
        };
        // Reject raw null/NaN-encoded string or non-finite values on typed keys and parse strictly.
        let mut scoped = Map::new();
        for &key in QUOTA_BUCKET_META_KEYS {
            if let Some(val) = obj.get(key) {
                if !val.is_null() {
                    scoped.insert(key.to_string(), val.clone());
                }
            }
        }
        let parsed = serde_json::from_value::<Self>(Value::Object(scoped))
            .map_err(|e| format!("invalid quota_bucket.meta: {e}"))?;
        parsed.normalized()
    }

    pub fn from_value(v: &Value) -> Self {
        Self::try_from_value(v).unwrap_or_default()
    }

    pub fn to_value(&self) -> Result<Value, String> {
        let mut out = json!({});
        self.merge_into(&mut out)?;
        Ok(out)
    }

    pub fn merge_into(&self, target: &mut Value) -> Result<(), String> {
        let clean = self.clone().normalized()?;
        if !target.is_object() {
            *target = json!({});
        }
        let serialized =
            serde_json::to_value(&clean).map_err(|e| format!("serialize quota_bucket.meta: {e}"))?;
        let Some(dst) = target.as_object_mut() else {
            return Ok(());
        };
        for &key in QUOTA_BUCKET_META_KEYS {
            dst.remove(key);
        }
        if let Value::Object(src) = serialized {
            for (k, v) in src {
                dst.insert(k, v);
            }
        }
        *target = redact_json(&Value::Object(std::mem::take(dst)));
        Ok(())
    }

    /// Overlays non-`None` fields from `newer` onto `self`, keeping durable bucket descriptors
    /// (`poolKind`, `staleAfterMs`, `hidden`, `rpmLimit`, `tpmLimit`, `guardrail`,
    /// `errors429Tracked`) when a lightweight per-turn usage/429 delta omits them.
    pub fn overlay_from(&mut self, newer: &Self) {
        if newer.regime.is_some() {
            self.regime = newer.regime;
        }
        if newer.pool_kind.is_some() {
            self.pool_kind = newer.pool_kind;
        }
        if newer.stale_after_ms.is_some() {
            self.stale_after_ms = newer.stale_after_ms;
        }
        if newer.hidden.is_some() {
            self.hidden = newer.hidden;
        }
        if newer.circuit_open_until_ms.is_some() {
            self.circuit_open_until_ms = newer.circuit_open_until_ms;
        }
        if newer.rpm_limit.is_some() {
            self.rpm_limit = newer.rpm_limit;
        }
        if newer.tpm_limit.is_some() {
            self.tpm_limit = newer.tpm_limit;
        }
        if newer.utilization_pct_15m.is_some() {
            self.utilization_pct_15m = newer.utilization_pct_15m;
        }
        if newer.user_quota_429_count_1h.is_some() {
            self.user_quota_429_count_1h = newer.user_quota_429_count_1h;
        }
        if newer.user_quota_429_pct_1h.is_some() {
            self.user_quota_429_pct_1h = newer.user_quota_429_pct_1h;
        }
        if newer.capacity_429_pct_1h.is_some() {
            self.capacity_429_pct_1h = newer.capacity_429_pct_1h;
        }
        if newer.errors_429_tracked.is_some() {
            self.errors_429_tracked = newer.errors_429_tracked;
            if self.errors_429_tracked == Some(false) {
                self.user_quota_429_count_1h = None;
                self.user_quota_429_pct_1h = None;
            }
        }
        if newer.guardrail.is_some() {
            self.guardrail = newer.guardrail.clone();
        }
        if !newer.metrics_5m.is_empty() {
            self.metrics_5m = newer.metrics_5m.clone();
        }
        if newer.dial.is_some() {
            self.dial = newer.dial.clone();
        }
    }

    /// Overlays `newer` onto `self` (preserving omitted keys) while clearing any typed key that
    /// `raw_meta` explicitly sets to JSON `null` (for example `"circuitOpenUntilMs": null` or
    /// `"guardrail": null`).
    pub fn overlay_from_raw(&mut self, newer: &Self, raw_meta: &Value) {
        self.overlay_from(newer);
        let Some(obj) = raw_meta.as_object() else {
            return;
        };
        let is_null = |k: &str| obj.get(k).is_some_and(Value::is_null);
        if is_null("regime") {
            self.regime = None;
        }
        if is_null("poolKind") {
            self.pool_kind = None;
        }
        if is_null("staleAfterMs") {
            self.stale_after_ms = None;
        }
        if is_null("hidden") {
            self.hidden = None;
        }
        if is_null("circuitOpenUntilMs") {
            self.circuit_open_until_ms = None;
        }
        if is_null("rpmLimit") {
            self.rpm_limit = None;
        }
        if is_null("tpmLimit") {
            self.tpm_limit = None;
        }
        if is_null("utilizationPct15m") {
            self.utilization_pct_15m = None;
        }
        if is_null("userQuota429Count1h") {
            self.user_quota_429_count_1h = None;
        }
        if is_null("userQuota429Pct1h") {
            self.user_quota_429_pct_1h = None;
        }
        if is_null("capacity429Pct1h") {
            self.capacity_429_pct_1h = None;
        }
        if is_null("errors429Tracked") {
            self.errors_429_tracked = None;
        }
        if is_null("guardrail") {
            self.guardrail = None;
        }
        if obj
            .get("metrics5m")
            .is_some_and(|v| v.is_null() || v.as_array().is_some_and(Vec::is_empty))
        {
            self.metrics_5m.clear();
        }
        if is_null("dial") {
            self.dial = None;
        }
    }

    pub fn effective_stale_after_ms(&self) -> i64 {
        self.stale_after_ms.filter(|&ms| ms > 0).unwrap_or(DEFAULT_QUOTA_STALE_AFTER_MS)
    }

    /// Returns verified 1h user-quota 429 count only when `errors429Tracked == Some(true)` and present.
    pub fn verified_user_quota_429_count_1h(&self) -> Option<u64> {
        (self.errors_429_tracked == Some(true))
            .then_some(self.user_quota_429_count_1h)
            .flatten()
    }

    /// Returns verified 1h user-quota 429 rate only when `errors429Tracked == Some(true)` and present.
    pub fn verified_user_quota_429_pct_1h(&self) -> Option<f64> {
        (self.errors_429_tracked == Some(true)).then_some(self.user_quota_429_pct_1h).flatten()
    }
}

fn is_short_rate_window(window: Option<&str>, capacity_unit: Option<&str>) -> bool {
    if let Some(u) = capacity_unit.map(|s| s.trim().to_ascii_lowercase()) {
        if matches!(u.as_str(), "rpm" | "tpm" | "qps" | "tps" | "rps")
            || u.ends_with("/min")
            || u.ends_with("/s")
        {
            return true;
        }
    }
    let Some(w) = window.map(|s| s.trim().to_ascii_lowercase()) else {
        return false;
    };
    matches!(w.as_str(), "1s" | "10s" | "30s" | "60s" | "1m" | "5m" | "10m" | "15m" | "per_minute")
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelProbe {
    pub target: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub probed_at_ms: Option<i64>,
}

impl ModelProbe {
    pub fn redacted(mut self) -> Self {
        self.detail = self.detail.map(|d| redact_secrets(&d));
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelEndpoint {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub surface: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backing_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serving_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl ModelEndpoint {
    pub fn redacted(mut self) -> Self {
        self.url = self.url.map(|s| redact_secrets(&s));
        self.project = self.project.map(|s| redact_secrets(&s));
        self.target_id = self.target_id.map(|s| redact_secrets(&s));
        self.backing_model = self.backing_model.map(|s| redact_secrets(&s));
        self.serving_path = self.serving_path.map(|s| redact_secrets(&s));
        self.config_path = self.config_path.map(|s| redact_secrets(&s));
        self.config_url = self.config_url.map(|s| redact_secrets(&s));
        self.detail = self.detail.map(|s| redact_secrets(&s));
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bucket_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slot_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub surface: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rewrites: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dropped_from: Vec<String>,
    pub in_config: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_shorthand: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_weights: Option<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub probes: Vec<ModelProbe>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub endpoints: Vec<ModelEndpoint>,
}

const MODEL_META_KEYS: &[&str] = &[
    "bucket_key",
    "slot_id",
    "surface",
    "aliases",
    "rewrites",
    "dropped_from",
    "in_config",
    "cost_summary",
    "cost_shorthand",
    "cost_weights",
    "probes",
    "endpoints",
];

impl ModelMeta {
    pub fn from_value(v: &Value) -> Self {
        serde_json::from_value::<Self>(v.clone()).unwrap_or_default()
    }

    pub fn redacted(mut self) -> Self {
        self.slot_id = self
            .slot_id
            .map(|s| redact_secrets(s.trim()))
            .filter(|s| !s.is_empty());
        self.cost_summary = self.cost_summary.map(|s| redact_secrets(&s));
        self.cost_shorthand = self.cost_shorthand.map(|s| redact_secrets(&s));
        self.cost_weights = self.cost_weights.map(|v| redact_json(&v));
        self.probes = self.probes.into_iter().map(ModelProbe::redacted).collect();
        self.endpoints = self.endpoints.into_iter().map(ModelEndpoint::redacted).collect();
        self
    }

    pub fn merge_into(&self, target: &mut Value) {
        if !target.is_object() {
            *target = json!({});
        }
        let clean = self.clone().redacted();
        let serialized = serde_json::to_value(&clean).unwrap_or_else(|_| json!({}));
        let Some(dst) = target.as_object_mut() else {
            return;
        };
        for key in MODEL_META_KEYS {
            dst.remove(*key);
        }
        if let Value::Object(src) = serialized {
            for (k, v) in src {
                dst.insert(k, v);
            }
        }
        *target = redact_json(&Value::Object(std::mem::take(dst)));
    }
}

store_table! {
    #[derive(Default, Serialize, Deserialize)]
    pub struct QuotaBucket {
        table: "quota_buckets",
        pk: bucket_key,
        versioned: true,
        columns: {
            #[serde(default)] bucket_key: Text,
            #[serde(default)] provider: Text,
            #[serde(default)] surface: Text,
            #[serde(default, skip_serializing_if = "Option::is_none")] rollup_group: Option<Text>,
            #[serde(default)] bucket_id: Text,
            #[serde(default)] display_name: Text,
            #[serde(default)] sharing_scope: Text,
            #[serde(default, skip_serializing_if = "Option::is_none")] capacity: Option<Real>,
            #[serde(default, skip_serializing_if = "Option::is_none")] capacity_unit: Option<Text>,
            #[serde(default, skip_serializing_if = "Option::is_none")] window: Option<Text>,
            #[serde(default)] no_limit: Bool,
            #[serde(default, skip_serializing_if = "Option::is_none")] remaining_fraction: Option<Real>,
            #[serde(default, skip_serializing_if = "Option::is_none")] remaining_units_est: Option<Real>,
            #[serde(default, skip_serializing_if = "Option::is_none")] reset_time_ms: Option<Int>,
            #[serde(default, skip_serializing_if = "Option::is_none")] burn_pct_per_hr: Option<Real>,
            #[serde(default, skip_serializing_if = "Option::is_none")] delta_pct: Option<Real>,
            #[serde(default)] meta: Json,
            #[serde(default)] updated_ms: Int,
        },
        indexes: [
            idx_quota_buckets_provider(provider, surface),
        ],
    }
}

impl QuotaBucket {
    pub fn normalized(mut self) -> Result<Self, String> {
        self.bucket_key = self.bucket_key.trim().to_string();
        if self.bucket_key.is_empty() {
            return Err("quota bucket_key must not be empty".into());
        }
        self.provider = self.provider.trim().to_string();
        if self.provider.is_empty() {
            self.provider = "default".into();
        }
        self.surface = self.surface.trim().to_string();
        self.rollup_group = self
            .rollup_group
            .take()
            .map(|g| g.trim().to_string())
            .filter(|g| !g.is_empty());
        self.bucket_id = self.bucket_id.trim().to_string();
        if self.bucket_id.is_empty() {
            self.bucket_id = self.bucket_key.clone();
        }
        self.display_name = self.display_name.trim().to_string();
        if self.display_name.is_empty() {
            self.display_name = self.bucket_id.clone();
        }
        self.sharing_scope = self.sharing_scope.trim().to_ascii_lowercase();
        if self.sharing_scope.is_empty() {
            self.sharing_scope = if self.no_limit {
                "unthrottled".into()
            } else {
                "isolated".into()
            };
        }
        for (name, val) in [
            ("capacity", self.capacity),
            ("remaining_fraction", self.remaining_fraction),
            ("remaining_units_est", self.remaining_units_est),
            ("burn_pct_per_hr", self.burn_pct_per_hr),
            ("delta_pct", self.delta_pct),
        ] {
            if val.is_some_and(|v| !v.is_finite()) {
                return Err(format!("quota_bucket '{name}' must be finite"));
            }
        }
        if self.capacity.is_some_and(|c| c < 0.0) {
            return Err("quota_bucket 'capacity' must be non-negative".into());
        }
        if self.remaining_units_est.is_some_and(|r| r < 0.0) {
            return Err("quota_bucket 'remaining_units_est' must be non-negative".into());
        }
        self.remaining_fraction = self.remaining_fraction.map(|f| f.clamp(0.0, 1.0));
        if self.remaining_units_est.is_none() && !self.no_limit {
            self.remaining_units_est = self
                .capacity
                .zip(self.remaining_fraction)
                .map(|(c, f)| (c * f).round());
        }
        self.meta = if self.meta.is_object() {
            let typed = QuotaBucketMeta::try_from_value(&self.meta)?;
            let mut merged = redact_json(&self.meta);
            typed.merge_into(&mut merged)?;
            merged
        } else if self.meta.is_null() {
            Value::Object(Map::new())
        } else {
            return Err("quota_bucket 'meta' must be a JSON object or null".into());
        };
        Ok(self)
    }

    pub fn try_typed_meta(&self) -> Result<QuotaBucketMeta, String> {
        QuotaBucketMeta::try_from_value(&self.meta)
    }

    pub fn typed_meta(&self) -> QuotaBucketMeta {
        QuotaBucketMeta::from_value(&self.meta)
    }

    pub fn set_typed_meta(&mut self, meta: &QuotaBucketMeta) -> Result<(), String> {
        meta.merge_into(&mut self.meta)
    }

    pub fn effective_regime(&self) -> QuotaRegime {
        if self.no_limit {
            return QuotaRegime::Unmetered;
        }
        let meta = self.typed_meta();
        if let Some(regime) = meta.regime {
            return regime;
        }
        if meta.guardrail.is_some() {
            return QuotaRegime::SharedGuardrail;
        }
        if meta.rpm_limit.is_some()
            || meta.tpm_limit.is_some()
            || meta.utilization_pct_15m.is_some()
            || is_short_rate_window(self.window.as_deref(), self.capacity_unit.as_deref())
        {
            return QuotaRegime::RateCeiling;
        }
        if self.remaining_fraction.is_some()
            || self.reset_time_ms.is_some()
            || self.capacity.is_some()
        {
            return QuotaRegime::WindowedPool;
        }
        QuotaRegime::Unknown
    }

    pub fn effective_pool_kind(&self) -> QuotaPoolKind {
        let meta = self.typed_meta();
        if let Some(kind) = meta.pool_kind {
            return kind;
        }
        if meta.guardrail.is_some() || self.bucket_key.starts_with("slot:") {
            QuotaPoolKind::Slot
        } else {
            QuotaPoolKind::Model
        }
    }

    pub fn effective_sharing_scope(&self) -> QuotaSharingScope {
        QuotaSharingScope::classify(&self.sharing_scope, self.effective_pool_kind())
    }

    pub fn effective_stale_after_ms(&self) -> i64 {
        self.typed_meta().effective_stale_after_ms()
    }

    pub fn is_stale(&self, now_ms: i64) -> bool {
        if self.updated_ms <= 0 {
            return true;
        }
        now_ms.saturating_sub(self.updated_ms) > self.effective_stale_after_ms()
    }

    /// Returns `true` when `reset_time_ms` has passed (`reset_time_ms <= now_ms`) and no newer
    /// post-reset sample has arrived (`updated_ms <= reset_time_ms`).
    pub fn is_reset_window_expired(&self, now_ms: i64) -> bool {
        self.reset_time_ms.is_some_and(|rt| rt > 0 && rt <= now_ms && self.updated_ms <= rt)
    }

    /// Returns remaining headroom in `0.0..=1.0`, never fabricating `0%` for `no_limit`,
    /// `unknown` buckets with omitted `remaining_fraction`, or expired pre-reset samples.
    pub fn effective_remaining_fraction(&self, now_ms: i64) -> Option<f64> {
        if self.no_limit || self.is_reset_window_expired(now_ms) {
            return None;
        }
        self.remaining_fraction
    }

    /// Returns the tightest fresh normalized headroom fraction in `0.0..=1.0` across
    /// `circuitOpenUntilMs`, windowed `remaining_fraction`, `guardrail` QPS/TPS proximity,
    /// `utilizationPct15m`, `dial`, and `metrics5m`.
    ///
    /// Returns `None` for `no_limit` / `unmetered` buckets and when every signal is absent,
    /// stale, or from an expired reset window (never fabricating `0%` or `100%`).
    pub fn effective_headroom_fraction(&self, now_ms: i64) -> Option<f64> {
        if self.no_limit {
            return None;
        }
        let meta = self.typed_meta();
        if matches!(meta.regime, Some(QuotaRegime::Unmetered)) {
            return None;
        }
        if meta.circuit_open_until_ms.is_some_and(|u| u > now_ms) {
            return Some(0.0);
        }
        let stale_after_ms = meta.effective_stale_after_ms();
        let bucket_fresh =
            self.updated_ms > 0 && now_ms.saturating_sub(self.updated_ms) <= stale_after_ms;
        let mut tightest: Option<f64> = None;
        let mut record = |candidate: f64| {
            if candidate.is_finite() {
                let clamped = candidate.clamp(0.0, 1.0);
                tightest = Some(tightest.map_or(clamped, |prev| prev.min(clamped)));
            }
        };

        if !self.is_reset_window_expired(now_ms) {
            let rem_valid = match self.reset_time_ms {
                Some(rt) => rt > now_ms,
                None => bucket_fresh,
            };
            if rem_valid {
                if let Some(rem) = self.remaining_fraction.filter(|f| f.is_finite()) {
                    record(rem);
                }
            }
        }

        if let Some(ref g) = meta.guardrail {
            let guardrail_fresh = if g.updated_ms > 0 {
                now_ms.saturating_sub(g.updated_ms) <= stale_after_ms
            } else {
                bucket_fresh
            };
            if guardrail_fresh {
                if g.would_trigger {
                    record(0.0);
                }
                for dim in [&g.dims.qps, &g.dims.input_tps, &g.dims.output_tps]
                    .into_iter()
                    .chain(g.dims.uncached_input_tps.as_ref())
                {
                    if dim.proximity.is_finite()
                        && dim.proximity >= 0.0
                        && (dim.effective_ceiling > 0.0 || dim.proximity > 0.0)
                    {
                        record(1.0 - dim.proximity);
                    }
                }
            }
        }

        if bucket_fresh {
            if let Some(util) = meta.utilization_pct_15m.filter(|u| u.is_finite() && *u >= 0.0) {
                record(1.0 - util / 100.0);
            }
        }

        if let Some(ref dial) = meta.dial {
            let dial_stale_after = dial.stale_after_ms.filter(|&ms| ms > 0).unwrap_or(stale_after_ms);
            let dial_fresh = match dial.ts_ms {
                Some(ts) if ts > 0 => now_ms.saturating_sub(ts) <= dial_stale_after,
                Some(_) => false,
                None => bucket_fresh,
            };
            if dial_fresh {
                if let Some(ratio) = dial.ratio.filter(|r| r.is_finite() && *r >= 0.0) {
                    record(1.0 - ratio);
                } else if dial.cap == Some(0.0) {
                    record(0.0);
                } else if let (Some(val), Some(cap)) = (dial.value, dial.cap) {
                    if val.is_finite() && val >= 0.0 && cap.is_finite() && cap > 0.0 {
                        record(1.0 - val / cap);
                    }
                }
            }
        }

        for metric in &meta.metrics_5m {
            let metric_fresh = match metric.ts_ms {
                Some(ts) if ts > 0 => now_ms.saturating_sub(ts) <= stale_after_ms,
                Some(_) => false,
                None => bucket_fresh,
            };
            if !metric_fresh {
                continue;
            }
            if metric.is_blocked_level() {
                record(0.0);
            } else if let Some(ratio) =
                metric.usage_of_level_ratio().filter(|r| r.is_finite() && *r >= 0.0)
            {
                record(1.0 - ratio);
            }
        }

        tightest
    }

    /// Returns the active normalized pre-dispatch block deadline (`Some(until_ms)` with
    /// `until_ms > now_ms`) when this bucket is actively in 429 cooldown, exhausted within an
    /// unexpired reset window, or flagged `guardrail.wouldTrigger` on a fresh sample.
    ///
    /// Returns `None` for unmetered/unknown buckets, expired reset windows, and stale samples
    /// without a future reset/circuit deadline so post-reset stale `0%` rows never block turns.
    pub fn active_block_until_ms(&self, now_ms: i64, default_cooldown_ms: i64) -> Option<i64> {
        if self.no_limit {
            return None;
        }
        let meta = self.typed_meta();
        if matches!(meta.regime, Some(QuotaRegime::Unmetered)) {
            return None;
        }
        if let Some(until) = meta.circuit_open_until_ms.filter(|&u| u > now_ms) {
            return Some(until);
        }
        let fallback_until = now_ms.saturating_add(default_cooldown_ms.max(1));
        if let Some(ref g) = meta.guardrail {
            let guardrail_fresh = if g.updated_ms > 0 {
                now_ms.saturating_sub(g.updated_ms) <= self.effective_stale_after_ms()
            } else {
                !self.is_stale(now_ms)
            };
            if g.would_trigger && guardrail_fresh {
                let anchor_ms = if g.updated_ms > 0 {
                    g.updated_ms
                } else {
                    self.updated_ms
                };
                let clamp_until = g
                    .clamp_hours
                    .filter(|h| h.is_finite() && *h > 0.0)
                    .map(|h| anchor_ms.saturating_add((h * 3_600_000.0) as i64))
                    .filter(|&u| u > now_ms);
                return Some(clamp_until.unwrap_or(fallback_until));
            }
        }
        if self.is_reset_window_expired(now_ms) {
            return None;
        }
        if self.remaining_fraction.is_some_and(|f| f <= 0.0) {
            return match self.reset_time_ms {
                Some(rt) if rt > now_ms => Some(rt),
                Some(_) => None,
                None if !self.is_stale(now_ms) => Some(fallback_until),
                None => None,
            };
        }
        None
    }
}

store_table! {
    #[derive(Default, Serialize, Deserialize)]
    pub struct QuotaSample {
        table: "quota_samples",
        pk: id,
        versioned: false,
        columns: {
            #[serde(default)] id: Text,
            #[serde(default)] bucket_key: Text,
            #[serde(default)] ts_ms: Int,
            #[serde(default, skip_serializing_if = "Option::is_none")] remaining_fraction: Option<Real>,
            #[serde(default)] tokens_in: Int,
            #[serde(default)] tokens_cached: Int,
            #[serde(default)] tokens_out: Int,
            #[serde(default)] tokens_thought: Int,
            #[serde(default)] requests: Int,
            #[serde(default)] errors_429: Int,
            #[serde(default, skip_serializing_if = "Option::is_none")] latency_p50_ms: Option<Real>,
        },
        indexes: [
            idx_quota_samples_bucket_ts(bucket_key, ts_ms),
            idx_quota_samples_ts(ts_ms),
        ],
    }
}

impl QuotaSample {
    pub fn normalized(mut self) -> Result<Self, String> {
        self.bucket_key = self.bucket_key.trim().to_string();
        if self.bucket_key.is_empty() {
            return Err("quota_sample bucket_key must not be empty".into());
        }
        if self.remaining_fraction.is_some_and(|f| !f.is_finite()) {
            return Err("quota_sample remaining_fraction must be finite".into());
        }
        if self
            .latency_p50_ms
            .is_some_and(|l| !l.is_finite() || l < 0.0)
        {
            return Err("quota_sample latency_p50_ms must be finite and non-negative".into());
        }
        self.remaining_fraction = self.remaining_fraction.map(|f| f.clamp(0.0, 1.0));
        self.tokens_in = self.tokens_in.max(0);
        self.tokens_cached = self.tokens_cached.max(0);
        self.tokens_out = self.tokens_out.max(0);
        self.tokens_thought = self.tokens_thought.max(0);
        self.requests = self.requests.max(0);
        self.errors_429 = self.errors_429.max(0);
        self.id = self.id.trim().to_string();
        if self.id.is_empty() {
            self.id = format!("{}:{}", self.bucket_key, self.ts_ms);
        }
        Ok(self)
    }
}

/// Resolves the sibling `telemetry.db` [`Store`] handle when supported by `store`'s backend
/// (falling back to `store.clone()` on distributed multi-writer backends or when `store` itself
/// already points to `telemetry.db`).
pub fn telemetry_store(store: &Store) -> Result<Store, String> {
    if store
        .path()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        == Some(TELEMETRY_DB_FILENAME)
    {
        return Ok(store.clone());
    }
    Ok(store.open_sibling(TELEMETRY_DB_FILENAME)?.unwrap_or_else(|| store.clone()))
}

fn ensure_quota_tables_on(target: &Store) -> Result<(), String> {
    target.ensure_record_table::<QuotaBucket>()?;
    target.ensure_record_table::<QuotaSample>()
}

pub fn ensure_quota_tables(store: &Store) -> Result<(), String> {
    ensure_quota_tables_on(&telemetry_store(store)?)
}

pub fn upsert_quota_bucket(
    store: &Store,
    caller: &Caller,
    bucket: QuotaBucket,
) -> Result<VersionedRow<QuotaBucket>, String> {
    let target = telemetry_store(store)?;
    ensure_quota_tables_on(&target)?;
    let clean = bucket.normalized()?;
    let pk = clean.bucket_key.clone();
    target.table_upsert_cas::<QuotaBucket>(caller, pk, None, false, |_| Ok(clean))
}

pub fn list_quota_buckets(store: &Store) -> Result<Vec<VersionedRow<QuotaBucket>>, String> {
    let target = telemetry_store(store)?;
    ensure_quota_tables_on(&target)?;
    let mut rows = target.table_query_versioned::<QuotaBucket>(TableQuery::new().limit(2000))?;
    rows.sort_by(|a, b| {
        (
            a.record.provider.to_ascii_lowercase(),
            a.record.surface.to_ascii_lowercase(),
            a.record.bucket_key.to_ascii_lowercase(),
        )
            .cmp(&(
                b.record.provider.to_ascii_lowercase(),
                b.record.surface.to_ascii_lowercase(),
                b.record.bucket_key.to_ascii_lowercase(),
            ))
    });
    Ok(rows)
}

pub fn append_quota_sample(
    store: &Store,
    caller: &Caller,
    sample: QuotaSample,
    now_ms: i64,
) -> Result<usize, String> {
    let target = telemetry_store(store)?;
    ensure_quota_tables_on(&target)?;
    let clean = sample.normalized()?;
    target.table_put(caller, &clean, None, true)?;
    prune_quota_samples_on(&target, caller, now_ms)
}

pub fn query_quota_history(
    store: &Store,
    bucket_key: Option<&str>,
    since_ms: i64,
    limit: Option<usize>,
) -> Result<Vec<QuotaSample>, String> {
    let target = telemetry_store(store)?;
    ensure_quota_tables_on(&target)?;
    let target_limit = limit
        .unwrap_or(MAX_QUOTA_QUERY_LIMIT)
        .clamp(1, MAX_QUOTA_QUERY_LIMIT);
    let clean_bk = bucket_key.map(str::trim).filter(|s| !s.is_empty());
    let mut out = Vec::new();
    let mut cursor_ts = since_ms;
    let mut prev_key: Option<(i64, String)> = None;

    while out.len() < target_limit {
        let mut q = TableQuery::new()
            .filter(Filter::gte("ts_ms", cursor_ts))
            .order_by(OrderBy::asc("ts_ms"))
            .order_by(OrderBy::asc("id"))
            .limit(STORE_QUERY_PAGE_LIMIT);
        if let Some(bk) = clean_bk {
            q = q.filter(Filter::eq("bucket_key", bk));
        }
        let batch = target.table_query::<QuotaSample>(q)?;
        let raw_len = batch.len();
        if raw_len == 0 {
            break;
        }
        let last_key = batch
            .last()
            .map(|r| (r.ts_ms, r.id.clone()));
        let mut appended = 0usize;
        for row in batch {
            if prev_key
                .as_ref()
                .is_some_and(|(pt, pid)| (row.ts_ms, row.id.as_str()) <= (*pt, pid.as_str()))
            {
                continue;
            }
            out.push(row);
            appended += 1;
            if out.len() >= target_limit {
                break;
            }
        }
        if raw_len < STORE_QUERY_PAGE_LIMIT || out.len() >= target_limit {
            break;
        }
        let Some((last_ts, last_id)) = last_key else {
            break;
        };
        if appended == 0 {
            // Degenerate case: >= 5000 rows share the exact same ts_ms; advance past last_ts.
            cursor_ts = last_ts.saturating_add(1);
            prev_key = None;
        } else {
            cursor_ts = last_ts;
            prev_key = Some((last_ts, last_id));
        }
    }
    Ok(out)
}

fn distinct_sample_buckets(target: &Store) -> Result<Vec<String>, String> {
    let mut buckets = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut q = TableQuery::new().order_by(OrderBy::asc("bucket_key")).limit(1);
        if let Some(ref prev) = cursor {
            q = q.filter(Filter::gt("bucket_key", prev.clone()));
        }
        let Some(row) = target.table_query::<QuotaSample>(q)?.into_iter().next() else {
            break;
        };
        cursor = Some(row.bucket_key.clone());
        buckets.push(row.bucket_key);
    }
    Ok(buckets)
}

fn prune_quota_samples_on(target: &Store, caller: &Caller, now_ms: i64) -> Result<usize, String> {
    ensure_quota_tables_on(target)?;
    let actor = caller.principal.trim();
    if actor.is_empty() {
        return Err("caller principal must not be empty".into());
    }
    let cutoff_ms = now_ms.saturating_sub(QUOTA_SAMPLE_RETENTION_MS);
    let mut deleted = 0usize;

    loop {
        let expired = target.table_query::<QuotaSample>(
            TableQuery::new()
                .filter(Filter::lt("ts_ms", cutoff_ms))
                .order_by(OrderBy::asc("ts_ms"))
                .order_by(OrderBy::asc("id"))
                .limit(PRUNE_BATCH_LIMIT),
        )?;
        if expired.is_empty() {
            break;
        }
        let batch_len = expired.len();
        let ops: Vec<CommitOp> = expired
            .into_iter()
            .map(|r| CommitOp::table_delete::<QuotaSample>(actor, r.id, true))
            .collect();
        target.commit_as(caller, &[], &ops).map_err(|e| e.to_string())?;
        deleted += batch_len;
        if batch_len < PRUNE_BATCH_LIMIT {
            break;
        }
    }

    for bk in distinct_sample_buckets(target)? {
        loop {
            let newest = target.table_query::<QuotaSample>(
                TableQuery::new()
                    .filter(Filter::eq("bucket_key", bk.clone()))
                    .order_by(OrderBy::desc("ts_ms"))
                    .order_by(OrderBy::desc("id"))
                    .limit(MAX_QUOTA_SAMPLES_PER_BUCKET + 1),
            )?;
            if newest.len() <= MAX_QUOTA_SAMPLES_PER_BUCKET {
                break;
            }
            let boundary = &newest[MAX_QUOTA_SAMPLES_PER_BUCKET - 1];
            let keep_ts = boundary.ts_ms;
            let keep_id = boundary.id.clone();
            let candidates = target.table_query::<QuotaSample>(
                TableQuery::new()
                    .filter(Filter::eq("bucket_key", bk.clone()))
                    .filter(Filter::lte("ts_ms", keep_ts))
                    .order_by(OrderBy::asc("ts_ms"))
                    .order_by(OrderBy::asc("id"))
                    .limit(PRUNE_BATCH_LIMIT),
            )?;
            let ops: Vec<CommitOp> = candidates
                .into_iter()
                .take_while(|r| (r.ts_ms, &r.id) < (keep_ts, &keep_id))
                .map(|r| CommitOp::table_delete::<QuotaSample>(actor, r.id, true))
                .collect();
            if ops.is_empty() {
                break;
            }
            let batch_len = ops.len();
            target.commit_as(caller, &[], &ops).map_err(|e| e.to_string())?;
            deleted += batch_len;
        }
    }

    Ok(deleted)
}

pub fn prune_quota_samples(store: &Store, caller: &Caller, now_ms: i64) -> Result<usize, String> {
    let target = telemetry_store(store)?;
    prune_quota_samples_on(&target, caller, now_ms)
}

/// Idempotently migrates legacy `quota_buckets` and `quota_samples` rows out of primary `store`
/// into sibling `telemetry.db` in bounded batches, deleting only copied keys and dropping empty
/// legacy tables. Returns `(buckets_migrated, samples_migrated)` and executes zero DDL on `store`
/// when legacy tables do not exist.
pub fn migrate_legacy_quota_from_primary(
    store: &Store,
    caller: &Caller,
) -> Result<(usize, usize), String> {
    if store
        .path()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        == Some(TELEMETRY_DB_FILENAME)
    {
        return Ok((0, 0));
    }
    let actor = caller.principal.trim();
    if actor.is_empty() {
        return Err("caller principal must not be empty".into());
    }
    let mut sibling: Option<Store> = None;
    let mut open_ts = || -> Result<Option<Store>, String> {
        if let Some(ref ts) = sibling {
            return Ok(Some(ts.clone()));
        }
        let opened = store.open_sibling(TELEMETRY_DB_FILENAME)?;
        sibling = opened.clone();
        Ok(opened)
    };

    const MIGRATE_CHUNK: usize = 500;
    let mut buckets_migrated = 0usize;
    let mut bucket_cursor: Option<String> = None;
    loop {
        let mut q = TableQuery::new().order_by(OrderBy::asc("bucket_key")).limit(MIGRATE_CHUNK);
        if let Some(ref pk) = bucket_cursor {
            q = q.filter(Filter::gt("bucket_key", pk.as_str()));
        }
        let page = store.try_table_query::<QuotaBucket>(q)?;
        if page.is_empty() {
            break;
        }
        let Some(ts) = open_ts()? else {
            return Ok((0, 0));
        };
        bucket_cursor = page.last().map(|b| b.bucket_key.clone());
        ensure_quota_tables_on(&ts)?;
        let mut put_ops = Vec::with_capacity(page.len());
        let mut del_ops = Vec::with_capacity(page.len());
        for row in page {
            let clean = row.normalized()?;
            let pk = clean.bucket_key.clone();
            let keep_existing = ts
                .try_table_get::<QuotaBucket>(pk.as_str())?
                .is_some_and(|cur| cur.updated_ms >= clean.updated_ms);
            if !keep_existing {
                put_ops.push(CommitOp::table_put::<QuotaBucket>(actor, &clean, true)?);
                buckets_migrated += 1;
            }
            del_ops.push(CommitOp::table_delete::<QuotaBucket>(actor, pk, true));
        }
        if !put_ops.is_empty() {
            ts.commit_as(caller, &[], &put_ops).map_err(|e| e.to_string())?;
        }
        store.commit_as(caller, &[], &del_ops).map_err(|e| e.to_string())?;
    }
    if store
        .try_table_query::<QuotaBucket>(TableQuery::new().limit(1))?
        .is_empty()
    {
        let _ = store.drop_table(QuotaBucket::SCHEMA.name)?;
    }

    let mut samples_migrated = 0usize;
    let mut sample_cursor: Option<(i64, String)> = None;
    loop {
        let mut q = TableQuery::new()
            .order_by(OrderBy::asc("ts_ms"))
            .order_by(OrderBy::asc("id"))
            .limit(MIGRATE_CHUNK);
        if let Some((cts, _)) = sample_cursor.as_ref() {
            q = q.filter(Filter::gte("ts_ms", *cts));
        }
        let raw = store.try_table_query::<QuotaSample>(q)?;
        if raw.is_empty() {
            break;
        }
        let Some(ts) = open_ts()? else {
            return Ok((buckets_migrated, samples_migrated));
        };
        let raw_len = raw.len();
        let last_key = raw.last().map(|r| (r.ts_ms, r.id.clone()));
        let mut page: Vec<QuotaSample> = raw
            .into_iter()
            .filter(|r| {
                sample_cursor
                    .as_ref()
                    .is_none_or(|(cts, cid)| (r.ts_ms, r.id.as_str()) > (*cts, cid.as_str()))
            })
            .collect();
        if page.is_empty() {
            let Some((cts, _)) = last_key else { break };
            let cur_cid = sample_cursor
                .as_ref()
                .filter(|(t, _)| *t == cts)
                .map(|(_, id)| id.as_str())
                .unwrap_or("");
            let same_q = TableQuery::new()
                .filter(Filter::eq("ts_ms", cts))
                .filter(Filter::gt("id", cur_cid))
                .order_by(OrderBy::asc("id"))
                .limit(MIGRATE_CHUNK);
            page = store.try_table_query::<QuotaSample>(same_q)?;
            if page.is_empty() {
                sample_cursor = Some((cts.saturating_add(1), String::new()));
                continue;
            }
            let next_id = page.last().map(|r| r.id.clone()).unwrap_or_default();
            sample_cursor = Some((cts, next_id));
        } else {
            sample_cursor = page.last().map(|r| (r.ts_ms, r.id.clone()));
        }
        ensure_quota_tables_on(&ts)?;
        let mut put_ops = Vec::with_capacity(page.len());
        let mut del_ops = Vec::with_capacity(page.len());
        for row in &page {
            let clean = row.clone().normalized()?;
            put_ops.push(CommitOp::table_put::<QuotaSample>(actor, &clean, true)?);
            del_ops.push(CommitOp::table_delete::<QuotaSample>(actor, row.id.as_str(), true));
        }
        ts.commit_as(caller, &[], &put_ops).map_err(|e| e.to_string())?;
        store.commit_as(caller, &[], &del_ops).map_err(|e| e.to_string())?;
        samples_migrated += page.len();
        if raw_len < MIGRATE_CHUNK && sample_cursor.as_ref().is_none_or(|(_, id)| id.is_empty()) {
            break;
        }
    }
    if store
        .try_table_query::<QuotaSample>(TableQuery::new().limit(1))?
        .is_empty()
    {
        let _ = store.drop_table(QuotaSample::SCHEMA.name)?;
    }

    Ok((buckets_migrated, samples_migrated))
}

pub const QUOTA_BURN_WINDOW_MS: i64 = 3_600_000;
pub const QUOTA_BURN_WINDOW_LABEL: &str = "1h post-reset";
const MIN_BURN_SPAN_MS: i64 = 60_000;

/// Stateful post-reset trailing-1h quota burn rate estimator shared across
/// `store_sync`, `/api/quota/summary`, and `/api/usage/series`.
#[derive(Debug, Clone, Default)]
pub struct BucketBurnState {
    pub seg_start: Option<(i64, f64)>,
    pub last_pt: Option<(i64, f64)>,
    pub last_sample_ts_ms: Option<i64>,
    pub checked_at_ms: i64,
    pub burn_pct_per_hr: Option<f64>,
    window_pts: std::collections::VecDeque<(i64, f64)>,
}

impl BucketBurnState {
    pub fn push_sample(&mut self, ts_ms: i64, raw_frac: f64) {
        let frac = raw_frac.clamp(0.0, 1.0);
        if self.last_sample_ts_ms.is_some_and(|prev| {
            ts_ms < prev
                || (ts_ms == prev && self.last_pt.is_some_and(|(_, lf)| (frac - lf).abs() <= 1e-9))
        }) {
            return;
        }
        if let Some((_, lf)) = self.last_pt {
            if frac > lf + 1e-4 {
                self.window_pts.clear();
                self.burn_pct_per_hr = None;
            }
        }
        self.window_pts.push_back((ts_ms, frac));
        let cutoff = ts_ms.saturating_sub(QUOTA_BURN_WINDOW_MS);
        while self.window_pts.len() > 1 && self.window_pts.front().is_some_and(|(t, _)| *t < cutoff) {
            self.window_pts.pop_front();
        }
        self.seg_start = self.window_pts.front().copied();
        self.last_pt = self.window_pts.back().copied();
        self.last_sample_ts_ms = Some(ts_ms);
        self.burn_pct_per_hr = self.burn_pct_per_hr_at(ts_ms);
    }

    /// Computes burn rate (%/hr) over post-reset samples within `[now_ms - 1h, now_ms]`.
    pub fn burn_pct_per_hr_at(&self, now_ms: i64) -> Option<f64> {
        let cutoff = now_ms.saturating_sub(QUOTA_BURN_WINDOW_MS);
        let mut first: Option<(i64, f64)> = None;
        let mut last: Option<(i64, f64)> = None;
        for &(t, f) in &self.window_pts {
            if t < cutoff || t > now_ms {
                continue;
            }
            if first.is_none() {
                first = Some((t, f));
            }
            last = Some((t, f));
        }
        let (Some((t0, f0)), Some((t1, f1))) = (first, last) else {
            return None;
        };
        let dt = t1 - t0;
        if dt < MIN_BURN_SPAN_MS {
            return None;
        }
        let raw = ((f0 - f1).max(0.0) * 100.0) / (dt as f64 / 3_600_000.0);
        Some((raw * 100.0).round() / 100.0)
    }
}

/// Canonical 1h post-reset burn rate (%/hr, 2 decimals) used identically by
/// `store_sync`, `/api/quota/summary`, and `/api/usage/series`.
pub fn compute_burn_pct_per_hr_1h(samples: &[QuotaSample], now_ms: i64) -> Option<f64> {
    let cutoff = now_ms.saturating_sub(QUOTA_BURN_WINDOW_MS);
    let mut pts: Vec<(i64, f64)> = samples
        .iter()
        .filter_map(|s| {
            let f = s.remaining_fraction?;
            if s.ts_ms < cutoff || s.ts_ms > now_ms {
                return None;
            }
            Some((s.ts_ms, f))
        })
        .collect();
    if pts.len() < 2 {
        return None;
    }
    pts.sort_by_key(|(ts, _)| *ts);
    let mut st = BucketBurnState::default();
    for (ts, f) in pts {
        st.push_sample(ts, f);
    }
    st.burn_pct_per_hr_at(now_ms)
}

#[cfg(test)]
mod dial_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn quota_dial_signal_normalizes_derives_ratio_preserves_zero_cap_and_rejects_bad_routes() {
        let derived = QuotaDialSignal {
            source: " acme ".into(),
            value: Some(62.0),
            cap: Some(100.0),
            ratio: None,
            label: Some(" Input tok/s ".into()),
            unit: Some(" tok/s ".into()),
            window: Some(" 5m ".into()),
            ts_ms: Some(1_800_000_000_000),
            stale_after_ms: Some(300_000),
            target_pool: Some(" slot:pool-a ".into()),
            target_route: Some(" ?view=quota&tab=slots&focus=slot:pool-a ".into()),
            warn_pct: Some(75.0),
            danger_pct: Some(90.0),
        }
        .normalized()
        .expect("valid signal");
        assert_eq!(derived.source, "acme");
        assert_eq!(derived.ratio, None);
        assert_eq!(derived.cap_proximity_ratio(), Some(0.62));
        assert_eq!(derived.label.as_deref(), Some("Input tok/s"));
        assert_eq!(derived.unit.as_deref(), Some("tok/s"));
        assert_eq!(derived.window.as_deref(), Some("5m"));
        assert_eq!(derived.target_pool.as_deref(), Some("slot:pool-a"));
        assert_eq!(
            derived.target_route.as_deref(),
            Some("?view=quota&tab=slots&focus=slot:pool-a")
        );

        let blocked = QuotaDialSignal {
            source: "acme".into(),
            value: Some(0.0),
            cap: Some(0.0),
            warn_pct: Some(70.0),
            danger_pct: Some(85.0),
            ..Default::default()
        }
        .normalized()
        .expect("zero-cap blocked signal");
        assert_eq!(blocked.cap, Some(0.0));
        assert_eq!(blocked.ratio, None);
        assert_eq!(blocked.cap_proximity_ratio(), None);
        assert_eq!(blocked.target_route, None);
        assert_eq!(blocked.warn_pct, Some(70.0));
        assert_eq!(blocked.danger_pct, Some(85.0));

        assert!(QuotaDialSignal {
            source: "acme".into(),
            target_route: Some("javascript:alert(1)".into()),
            ..Default::default()
        }
        .normalized()
        .is_err());
        assert!(QuotaDialSignal {
            source: "acme".into(),
            warn_pct: Some(95.0),
            danger_pct: Some(85.0),
            ..Default::default()
        }
        .normalized()
        .is_err());
        assert!(QuotaDialSignal { source: "   ".into(), ..Default::default() }.normalized().is_err());
        assert!(QuotaDialSignal { source: QUOTA_DIAL_DEFAULT_MODE.into(), ..Default::default() }
            .normalized()
            .is_err());

        let mut target = json!({"tier": "frontier"});
        QuotaBucketMeta { dial: Some(derived.clone()), ..Default::default() }
            .merge_into(&mut target)
            .unwrap();
        let round = QuotaBucketMeta::from_value(&target);
        assert_eq!(round.dial, Some(derived));
    }
}
