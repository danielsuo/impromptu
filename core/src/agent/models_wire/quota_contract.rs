//! Canonical vendor-neutral capability & compositional quota contracts (Layer 0.5 pure data)
//! shared across model/telemetry/swarm plugins, UI projections, and OOP provider/harness adapters.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Default retention window (14 days) for `quota_snapshots` rows in sibling `telemetry.db`.
pub const QUOTA_SNAPSHOT_RETENTION_MS: i64 = 14 * 86_400_000;
/// Trailing lookback window (6 hours) used for reset-epoch burn-rate estimation.
pub const QUOTA_BURN_WINDOW_MS: i64 = 6 * 3_600_000;
/// Reserved `models.quota_dial` value forcing generic max constraint-pressure dial mode.
pub const QUOTA_DIAL_DEFAULT_MODE: &str = "default";

fn trim_non_empty(s: Option<String>) -> Option<String> {
    s.map(|x| x.trim().to_string()).filter(|x| !x.is_empty())
}

fn finite_nonneg(v: Option<f64>) -> Option<f64> {
    v.filter(|x| x.is_finite() && *x >= 0.0)
}

fn finite_unit_interval(v: Option<f64>) -> Option<f64> {
    v.filter(|x| x.is_finite()).map(|x| x.clamp(0.0, 1.0))
}

// ── Capability-preserving metric wrapper ────────────────────────────────────────────────────────

/// Formula provenance when a metric is deterministically derived rather than directly reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DerivationKind {
    UncachedFromTotalMinusCacheRead,
    AccountFallbackToLocalMine,
    QuotaSlopeWithinResetEpoch,
    CacheWriteRemainder,
}

/// Explicit machine-readable reason when a metric or quota dimension is unavailable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnavailableReason {
    ProviderDoesNotReport,
    #[serde(rename = "transcript_omits_429_retries")]
    TranscriptOmits429Retries,
    DynamicSharedQuotaNoStaticCap,
    TimingNotRecorded,
    StaleOrUnreachable,
    NoSamplesInEpoch,
    NoRequests,
    CollectorOnly,
}

/// Capability-preserving scalar wrapper separating directly reported values, derived values,
/// and explicitly unavailable dimensions (`N/A`) — never flattening `Unavailable` to `0`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "origin", rename_all = "snake_case")]
pub enum CapabilityValue<T> {
    Reported { value: T, as_of_ms: i64 },
    Derived { value: T, formula: DerivationKind, as_of_ms: i64 },
    Unavailable { reason: UnavailableReason },
}

impl<T> CapabilityValue<T> {
    pub fn reported(value: T, as_of_ms: i64) -> Self {
        Self::Reported { value, as_of_ms }
    }

    pub fn derived(value: T, formula: DerivationKind, as_of_ms: i64) -> Self {
        Self::Derived { value, formula, as_of_ms }
    }

    pub fn unavailable(reason: UnavailableReason) -> Self {
        Self::Unavailable { reason }
    }

    pub fn value(&self) -> Option<&T> {
        match self {
            Self::Reported { value, .. } | Self::Derived { value, .. } => Some(value),
            Self::Unavailable { .. } => None,
        }
    }

    pub fn as_of_ms(&self) -> Option<i64> {
        match self {
            Self::Reported { as_of_ms, .. } | Self::Derived { as_of_ms, .. } => Some(*as_of_ms),
            Self::Unavailable { .. } => None,
        }
    }

    pub fn is_unavailable(&self) -> bool {
        matches!(self, Self::Unavailable { .. })
    }
}


// ── Compositional quota constraints & snapshots ────────────────────────────────────────────────

/// Pool topology kind (`model`, `slot`, `account`, `cluster`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuotaPoolKind {
    #[default]
    Model,
    Slot,
    Account,
    Cluster,
}

impl QuotaPoolKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Slot => "slot",
            Self::Account => "account",
            Self::Cluster => "cluster",
        }
    }
}

/// Sharing scope of a quota pool (`isolated`, `shared_user`, `shared_pool`, `org`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SharingScope {
    #[default]
    Isolated,
    SharedUser,
    SharedPool,
    Org,
}

impl SharingScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Isolated => "isolated",
            Self::SharedUser => "shared_user",
            Self::SharedPool => "shared_pool",
            Self::Org => "org",
        }
    }

    pub fn parse_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "shared_user" | "shared-user" | "user" => Self::SharedUser,
            "pool" | "shared" | "shared_pool" | "shared_tier" => Self::SharedPool,
            s if s.starts_with("shared_user") || s.starts_with("shared-user") => Self::SharedUser,
            s if s.starts_with("shared") => Self::SharedPool,
            "org" | "organization" | "account" => Self::Org,
            _ => Self::Isolated,
        }
    }
}

/// Individual rate-limit axis inside a [`QuotaConstraint::RateLimit`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct RateAxisLimit {
    /// Axis unit (`"rpm"`, `"tpm"`, `"itpm"`, `"otpm"`, `"rpd"`, `"qps"`).
    pub unit: String,
    pub limit: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub burndown_multiplier: Option<f64>,
}

/// Provenance of a [`QuotaConstraint::RateLimit`] reading.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RateLimitSource {
    #[default]
    ResponseHeaders,
    ProviderApi,
    ConfiguredCatalog,
    Rpc,
}

/// Axis kind inside a [`QuotaConstraint::SharedPoolGuardrail`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GuardrailAxisKind {
    Qps,
    InputTps,
    UncachedInputTps,
    OutputTps,
    WeightedTps,
}

/// Measured guardrail dimension on a shared pool (`local_mine`, `account_mine`, `pool_total`, `share`).
///
/// `local_mine` (real-time local rollup rate) and `account_mine` (upstream user/account rate across
/// hosts, which may lag 5-15m) are never overwritten by one another.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GuardrailAxis {
    pub axis: GuardrailAxisKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    pub local_mine: CapabilityValue<f64>,
    pub account_mine: CapabilityValue<f64>,
    pub pool_total: CapabilityValue<f64>,
    pub share: CapabilityValue<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit_share: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_floor: Option<f64>,
}

fn clean_cap_f64(v: &CapabilityValue<f64>) -> Option<f64> {
    v.value().copied().filter(|n| n.is_finite() && *n >= 0.0)
}

fn round4_f64(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

/// Computes the 3-series `share` [`CapabilityValue`] without mixing `local_mine` and `account_mine`:
/// uses `account_mine / max(pool_total, account_mine)` when upstream account telemetry is present,
/// else derives `local_mine / max(pool_total, local_mine)` tagged
/// [`DerivationKind::AccountFallbackToLocalMine`], else returns an explicit [`UnavailableReason`].
pub fn derive_guardrail_share(
    local_mine: &CapabilityValue<f64>,
    account_mine: &CapabilityValue<f64>,
    pool_total: &CapabilityValue<f64>,
) -> CapabilityValue<f64> {
    let pool = match pool_total {
        CapabilityValue::Unavailable { reason } => return CapabilityValue::unavailable(*reason),
        other => match clean_cap_f64(other) {
            Some(p) if p > 0.0 => p,
            _ => return CapabilityValue::unavailable(UnavailableReason::NoSamplesInEpoch),
        },
    };
    let pool_ts = pool_total.as_of_ms().unwrap_or(0);
    if let Some(am) = clean_cap_f64(account_mine) {
        let denom = pool.max(am);
        let as_of = account_mine.as_of_ms().unwrap_or(pool_ts).max(pool_ts);
        return CapabilityValue::reported(round4_f64((am / denom).clamp(0.0, 1.0)), as_of);
    }
    if let Some(lm) = clean_cap_f64(local_mine) {
        let denom = pool.max(lm);
        let as_of = local_mine.as_of_ms().unwrap_or(pool_ts).max(pool_ts);
        return CapabilityValue::derived(
            round4_f64((lm / denom).clamp(0.0, 1.0)),
            DerivationKind::AccountFallbackToLocalMine,
            as_of,
        );
    }
    match account_mine {
        CapabilityValue::Unavailable { reason } => CapabilityValue::unavailable(*reason),
        _ => CapabilityValue::unavailable(UnavailableReason::ProviderDoesNotReport),
    }
}

impl GuardrailAxis {
    /// Builds a [`GuardrailAxis`] keeping `local_mine`, `account_mine`, and `pool_total` distinct
    /// and deriving `share` with explicit provenance.
    pub fn from_series(
        axis: GuardrailAxisKind,
        unit: Option<String>,
        local_mine: CapabilityValue<f64>,
        account_mine: CapabilityValue<f64>,
        pool_total: CapabilityValue<f64>,
        limit_share: Option<f64>,
        min_floor: Option<f64>,
    ) -> Self {
        let share = derive_guardrail_share(&local_mine, &account_mine, &pool_total);
        Self {
            axis,
            unit: trim_non_empty(unit),
            local_mine,
            account_mine,
            pool_total,
            share,
            limit_share: finite_unit_interval(limit_share),
            min_floor: finite_nonneg(min_floor),
        }
    }

    /// Preferred per-user rate (`account_mine` when present, falling back to `local_mine`) and
    /// whether it came from the local-only fallback.
    pub fn effective_mine(&self) -> Option<(f64, bool)> {
        if let Some(am) = clean_cap_f64(&self.account_mine) {
            return Some((am, false));
        }
        clean_cap_f64(&self.local_mine).map(|lm| (lm, true))
    }

    /// Effective per-user ceiling `max(min_floor, limit_share * max(pool_total, mine))`, or `None`
    /// when a share-based axis (`limit_share > 0`) has an unavailable or lagging-zero
    /// (`pool_total == 0` while `mine > 0`) denominator, or when neither a share ceiling with a
    /// known positive pool nor a static floor applies.
    pub fn effective_ceiling(&self) -> Option<f64> {
        let floor = self.min_floor.filter(|f| f.is_finite() && *f >= 0.0);
        let limit_share = self.limit_share.filter(|s| s.is_finite() && *s >= 0.0);
        let pool = clean_cap_f64(&self.pool_total);
        let mine = self.effective_mine().map(|(m, _)| m).unwrap_or(0.0);
        let eff_pool = pool.map(|p| if p > 0.0 { p.max(mine) } else { 0.0 });
        match (floor, limit_share, eff_pool) {
            (Some(f), Some(s), Some(p)) if p > 0.0 => Some(f.max(s * p)),
            (None, Some(s), Some(p)) if p > 0.0 => Some(s * p),
            // Never clamp an unknown or lagging-zero shared-pool denominator (while `mine > 0`)
            // down to `min_floor`, which inflates usage or makes healthy pools look 0% remaining.
            (_, Some(s), None) if s > 0.0 => None,
            (_, Some(s), Some(p)) if p <= 0.0 && s > 0.0 && mine > 0.0 => None,
            (Some(f), _, _) if f > 0.0 => Some(f),
            (Some(0.0), Some(0.0), _) => Some(0.0),
            (None, Some(0.0), _) => Some(0.0),
            _ => None,
        }
    }

    /// Unclamped cap-proximity ratio (`mine / effective_ceiling`), returning `None` when either
    /// numerator or ceiling is unavailable.
    pub fn proximity(&self) -> Option<f64> {
        let (mine, _) = self.effective_mine()?;
        let ceil = self.effective_ceiling()?;
        if ceil > 0.0 {
            Some(mine / ceil)
        } else if self.limit_share == Some(0.0) && self.min_floor.unwrap_or(0.0) == 0.0 {
            Some(if mine > 0.0 { f64::INFINITY } else { 1.0 })
        } else {
            None
        }
    }

    /// Overlays real-time `local_mine` when currently `Unavailable`, never mutating `account_mine`
    /// or `pool_total`, and recomputing `share` only if `account_mine` is unavailable.
    pub fn with_local_mine_if_missing(&mut self, local_mine: CapabilityValue<f64>) {
        if !self.local_mine.is_unavailable() || local_mine.is_unavailable() {
            return;
        }
        self.local_mine = local_mine;
        if self.account_mine.is_unavailable() {
            self.share =
                derive_guardrail_share(&self.local_mine, &self.account_mine, &self.pool_total);
        }
    }
}

impl GuardrailAxisKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Qps => "qps",
            Self::InputTps => "input_tps",
            Self::UncachedInputTps => "uncached_input_tps",
            Self::OutputTps => "output_tps",
            Self::WeightedTps => "weighted_tps",
        }
    }

    pub const fn default_label(self) -> &'static str {
        match self {
            Self::Qps => "QPS",
            Self::InputTps => "Input tok/s",
            Self::UncachedInputTps => "Uncached tok/s",
            Self::OutputTps => "Output tok/s",
            Self::WeightedTps => "Weighted/s",
        }
    }

    pub const fn default_unit(self) -> &'static str {
        match self {
            Self::Qps => "req/s",
            Self::InputTps | Self::UncachedInputTps | Self::OutputTps => "tok/s",
            Self::WeightedTps => "units/s",
        }
    }
}

/// Completeness of shared-guardrail telemetry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GuardrailCompleteness {
    Complete,
    #[default]
    LocalOnly,
    UpstreamOnly,
}

/// Reason a bucket carries [`QuotaConstraint::Unmetered`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnmeteredReason {
    LocalHardware,
    DynamicSharedQuota,
    InternalUnlimited,
    #[default]
    ExplicitUnlimitedPlan,
    DedicatedCapacity,
}

/// Overflow routing / burst behavior associated with a pool.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OverflowPolicy {
    #[default]
    #[serde(rename = "reject_429")]
    Reject429,
    Queue,
    PaygOverage,
    FallbackTier,
}

/// Live pool health signals (`errors_429`, `latency_p50_ms`, `cache_hit_pct`, `decode_util_pct`,
/// `queue_depth`, `capacity_429_pct_1h`, `errors_429_tracked`, `overflow_policy`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct PoolHealthSignals {
    pub errors_429: CapabilityValue<u64>,
    pub latency_p50_ms: CapabilityValue<u64>,
    pub errors_429_tracked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_hit_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decode_util_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_depth: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capacity_429_pct_1h: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_quota_429_count_1h: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_quota_429_pct_1h: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overflow_policy: Option<OverflowPolicy>,
}

impl PoolHealthSignals {
    pub fn normalized(mut self) -> Self {
        self.cache_hit_pct = finite_nonneg(self.cache_hit_pct).map(|v| v.min(100.0));
        self.decode_util_pct = finite_nonneg(self.decode_util_pct).map(|v| v.min(100.0));
        self.capacity_429_pct_1h = finite_nonneg(self.capacity_429_pct_1h).map(|v| v.min(100.0));
        self.user_quota_429_pct_1h =
            finite_nonneg(self.user_quota_429_pct_1h).map(|v| v.min(100.0));
        self
    }
}

impl Default for CapabilityValue<u64> {
    fn default() -> Self {
        Self::Unavailable { reason: UnavailableReason::NoSamplesInEpoch }
    }
}

impl Default for CapabilityValue<f64> {
    fn default() -> Self {
        Self::Unavailable { reason: UnavailableReason::NoSamplesInEpoch }
    }
}

/// Seven orthogonal compositional quota constraints (`specs/model-usage-quota.md` §5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum QuotaConstraint {
    RollingBudget {
        id: String,
        window_ms: i64,
        unit: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        remaining_fraction: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        remaining_units: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        limit_units: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reset_at_ms: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        burn_pct_per_hr: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        eta_to_exhaust_ms: Option<i64>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        scopes_sharing_cap: Vec<String>,
    },
    RateLimit {
        id: String,
        window_ms: i64,
        source: RateLimitSource,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_after_ms: Option<i64>,
        #[serde(default)]
        axes: Vec<RateAxisLimit>,
    },
    CreditBalance {
        id: String,
        unit: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        remaining: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        limit: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        spend_window_ms: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reset_at_ms: Option<i64>,
    },
    SharedPoolGuardrail {
        id: String,
        window_ms: i64,
        require_overload: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        endpoint_overloaded: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        overload_error_rate: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        volume_floor_met: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        would_trigger: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sample_ts_ms: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        clamp_hours: Option<f64>,
        completeness: GuardrailCompleteness,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        upstream_lag_ms: Option<u64>,
        #[serde(default)]
        axes: Vec<GuardrailAxis>,
    },
    ProvisionedCapacity {
        id: String,
        unit_name: String,
        allocated_units: f64,
        #[serde(skip_serializing_if = "Option::is_none")]
        utilization_pct: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        overflow_policy: Option<OverflowPolicy>,
    },
    LocalCapacity {
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        running_requests: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        concurrency_limit: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        queue_depth: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        kv_cache_util_pct: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        prefix_cache_hit_pct: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        loaded_vram_bytes: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        decode_tok_per_s: Option<f64>,
    },
    Unmetered {
        id: String,
        #[serde(default)]
        reason: UnmeteredReason,
    },
}

impl QuotaConstraint {
    pub fn constraint_id(&self) -> &str {
        match self {
            Self::RollingBudget { id, .. }
            | Self::RateLimit { id, .. }
            | Self::CreditBalance { id, .. }
            | Self::SharedPoolGuardrail { id, .. }
            | Self::ProvisionedCapacity { id, .. }
            | Self::LocalCapacity { id, .. }
            | Self::Unmetered { id, .. } => id.as_str(),
        }
    }

    pub fn normalized(mut self) -> Result<Self, String> {
        match &mut self {
            Self::RollingBudget {
                id,
                window_ms,
                unit,
                remaining_fraction,
                remaining_units,
                limit_units,
                burn_pct_per_hr,
                ..
            } => {
                *id = id.trim().to_string();
                *unit = unit.trim().to_string();
                if id.is_empty() {
                    return Err("rolling_budget constraint id must not be empty".into());
                }
                if *window_ms <= 0 {
                    return Err(format!("rolling_budget '{id}' window_ms must be positive"));
                }
                *remaining_fraction = check_finite_unit(*remaining_fraction, "remaining_fraction")?;
                *remaining_units = check_finite_nonneg(*remaining_units, "remaining_units")?;
                *limit_units = check_finite_nonneg(*limit_units, "limit_units")?;
                *burn_pct_per_hr = check_finite_nonneg(*burn_pct_per_hr, "burn_pct_per_hr")?;
            }
            Self::RateLimit { id, window_ms, axes, .. } => {
                *id = id.trim().to_string();
                if id.is_empty() {
                    return Err("rate_limit constraint id must not be empty".into());
                }
                if *window_ms <= 0 {
                    return Err(format!("rate_limit '{id}' window_ms must be positive"));
                }
                for l in axes.iter_mut() {
                    l.unit = l.unit.trim().to_string();
                    if !l.limit.is_finite() || l.limit < 0.0 {
                        return Err(format!(
                            "rate_limit '{id}' axis limit must be finite and >= 0"
                        ));
                    }
                    l.remaining = check_finite_nonneg(l.remaining, "remaining")?;
                    l.burndown_multiplier =
                        check_finite_nonneg(l.burndown_multiplier, "burndown_multiplier")?;
                }
            }
            Self::CreditBalance { id, unit, remaining, limit, .. } => {
                *id = id.trim().to_string();
                *unit = unit.trim().to_string();
                if id.is_empty() {
                    return Err("credit_balance constraint id must not be empty".into());
                }
                *remaining = check_finite_nonneg(*remaining, "remaining")?;
                *limit = check_finite_nonneg(*limit, "limit")?;
            }
            Self::SharedPoolGuardrail {
                id,
                window_ms,
                overload_error_rate,
                sample_ts_ms,
                clamp_hours,
                axes,
                ..
            } => {
                *id = id.trim().to_string();
                if id.is_empty() {
                    return Err("shared_pool_guardrail constraint id must not be empty".into());
                }
                if *window_ms <= 0 {
                    return Err(format!("shared_pool_guardrail '{id}' window_ms must be positive"));
                }
                *overload_error_rate = finite_unit_interval(*overload_error_rate);
                *sample_ts_ms = sample_ts_ms.filter(|&ts| ts > 0);
                *clamp_hours = clamp_hours.filter(|h| h.is_finite() && *h > 0.0);
                for ax in axes.iter_mut() {
                    ax.unit = trim_non_empty(ax.unit.take());
                    ax.limit_share = finite_unit_interval(ax.limit_share);
                    ax.min_floor = finite_nonneg(ax.min_floor);
                }
            }
            Self::ProvisionedCapacity {
                id, unit_name, allocated_units, utilization_pct, ..
            } => {
                *id = id.trim().to_string();
                *unit_name = unit_name.trim().to_string();
                if id.is_empty() {
                    return Err("provisioned_capacity constraint id must not be empty".into());
                }
                if !allocated_units.is_finite() || *allocated_units < 0.0 {
                    *allocated_units = 0.0;
                }
                *utilization_pct = finite_nonneg(*utilization_pct);
            }
            Self::LocalCapacity {
                id,
                kv_cache_util_pct,
                prefix_cache_hit_pct,
                decode_tok_per_s,
                ..
            } => {
                *id = id.trim().to_string();
                if id.is_empty() {
                    return Err("local_capacity constraint id must not be empty".into());
                }
                *kv_cache_util_pct = finite_nonneg(*kv_cache_util_pct);
                *prefix_cache_hit_pct = finite_nonneg(*prefix_cache_hit_pct);
                *decode_tok_per_s = finite_nonneg(*decode_tok_per_s);
            }
            Self::Unmetered { id, .. } => {
                *id = id.trim().to_string();
                if id.is_empty() {
                    return Err("unmetered constraint id must not be empty".into());
                }
            }
        }
        Ok(self)
    }
}

/// Default freshness horizon for a [`QuotaProfile`] when `stale_after_ms` is unset (`0`): 15m.
pub const DEFAULT_QUOTA_STALE_AFTER_MS: i64 = 900_000;
/// Coarse freshness horizon for slow-polled provider quota feeds: 45m.
pub const COARSE_QUOTA_STALE_AFTER_MS: i64 = 2_700_000;

/// Headline constraint pressure selected for topbar pill / summary rollups.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ConstraintPressure {
    pub bucket_key: String,
    pub constraint_id: String,
    /// Used/pressure fraction (`0.0..=1.0` for standard budgets/rate-limits; may exceed `1.0` on
    /// over-level shared-pool guardrail bursts).
    pub used_fraction: f64,
    /// Remaining headroom fraction (`(1.0 - used_fraction).clamp(0.0, 1.0)`).
    pub remaining_fraction: f64,
    pub blocked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eta_to_exhaust_ms: Option<i64>,
}

impl RateAxisLimit {
    /// Remaining headroom fraction (`0.0..=1.0`) for this axis at `now_ms`.
    ///
    /// Returns `None` once `reset_at_ms <= now_ms` so expired windows neither stay locked at `0.0`
    /// nor fabricate `1.0` headroom before the next observation arrives.
    pub fn remaining_fraction_at(&self, now_ms: i64) -> Option<f64> {
        if self.reset_at_ms.is_some_and(|r| r > 0 && r <= now_ms) {
            return None;
        }
        match (self.remaining, self.limit) {
            (Some(rem), lim) if lim > 0.0 => Some((rem / lim).clamp(0.0, 1.0)),
            (Some(0.0), _) => Some(0.0),
            _ => None,
        }
    }
}

impl QuotaConstraint {
    /// Window length in milliseconds when the constraint is bounded by a repeating window.
    pub fn window_ms(&self) -> Option<i64> {
        match self {
            Self::RollingBudget { window_ms, .. }
            | Self::RateLimit { window_ms, .. }
            | Self::SharedPoolGuardrail { window_ms, .. } => Some(*window_ms),
            Self::CreditBalance { spend_window_ms, .. } => *spend_window_ms,
            Self::ProvisionedCapacity { .. }
            | Self::LocalCapacity { .. }
            | Self::Unmetered { .. } => None,
        }
    }

    /// Next reset timestamp in epoch ms when reported (tightest axis's reset for `RateLimit`).
    pub fn reset_at_ms(&self) -> Option<i64> {
        match self {
            Self::RollingBudget { reset_at_ms, .. } | Self::CreditBalance { reset_at_ms, .. } => {
                *reset_at_ms
            }
            Self::RateLimit { axes, .. } => axes
                .iter()
                .filter(|a| a.reset_at_ms.is_some())
                .min_by(|a, b| {
                    let fa = a.remaining_fraction_at(0).unwrap_or(1.0);
                    let fb = b.remaining_fraction_at(0).unwrap_or(1.0);
                    fa.partial_cmp(&fb).unwrap_or(std::cmp::Ordering::Equal)
                })
                .and_then(|a| a.reset_at_ms),
            _ => None,
        }
    }

    /// Remaining headroom fraction (`0.0..=1.0`) when observable and unexpired at `now_ms`.
    ///
    /// Expired reset windows (`reset_at_ms <= now_ms`) return `None` until refreshed so they
    /// neither lock a profile at `0.0` nor fabricate `1.0` headroom.
    pub fn remaining_fraction_at(&self, now_ms: i64) -> Option<f64> {
        match self {
            Self::RollingBudget {
                remaining_fraction,
                remaining_units,
                limit_units,
                reset_at_ms,
                ..
            } => {
                if reset_at_ms.is_some_and(|r| r > 0 && r <= now_ms) {
                    return None;
                }
                remaining_fraction
                    .or_else(|| match (*remaining_units, *limit_units) {
                        (Some(rem), Some(lim)) if lim > 0.0 => Some((rem / lim).clamp(0.0, 1.0)),
                        (Some(rem), Some(0.0)) => {
                            Some(if rem > 0.0 { 1.0 } else { 0.0 })
                        }
                        _ => None,
                    })
                    .map(|f| f.clamp(0.0, 1.0))
            }
            Self::RateLimit { retry_after_ms, axes, .. } => {
                let axis_min = axes
                    .iter()
                    .filter_map(|a| a.remaining_fraction_at(now_ms))
                    .fold(None::<f64>, |acc, f| Some(acc.map_or(f, |a| a.min(f))));
                if retry_after_ms.is_some_and(|ms| ms > 0) {
                    let any_future_reset =
                        axes.iter().any(|a| a.reset_at_ms.is_some_and(|r| r > now_ms));
                    let any_reset = axes.iter().any(|a| a.reset_at_ms.is_some());
                    if any_future_reset || !any_reset {
                        return Some(0.0);
                    }
                }
                axis_min
            }
            Self::CreditBalance { remaining, limit, reset_at_ms, .. } => {
                if reset_at_ms.is_some_and(|r| r > 0 && r <= now_ms) {
                    return None;
                }
                match (*remaining, *limit) {
                    (Some(rem), Some(lim)) if lim > 0.0 => {
                        Some((rem.max(0.0) / lim).clamp(0.0, 1.0))
                    }
                    (Some(0.0), _) | (_, Some(0.0)) => Some(0.0),
                    _ => None,
                }
            }
            Self::SharedPoolGuardrail {
                require_overload,
                endpoint_overloaded,
                would_trigger,
                axes,
                ..
            } => {
                if *would_trigger == Some(true) {
                    return Some(0.0);
                }
                let max_prox = axes
                    .iter()
                    .filter_map(GuardrailAxis::proximity)
                    .fold(None::<f64>, |acc, p| Some(acc.map_or(p, |a| a.max(p))))?;
                if !max_prox.is_finite() {
                    return Some(0.0);
                }
                if *require_overload && *endpoint_overloaded == Some(false) && max_prox >= 1.0 {
                    return Some(0.05);
                }
                Some((1.0 - max_prox).clamp(0.0, 1.0))
            }
            Self::ProvisionedCapacity { utilization_pct, .. } => {
                utilization_pct.map(|u| (1.0 - u / 100.0).clamp(0.0, 1.0))
            }
            Self::LocalCapacity {
                running_requests,
                concurrency_limit,
                queue_depth,
                kv_cache_util_pct,
                ..
            } => {
                let kv_rem = kv_cache_util_pct
                    .filter(|kv| kv.is_finite())
                    .map(|kv| (1.0 - kv / 100.0).clamp(0.0, 1.0));
                let conc_rem = match (*running_requests, *concurrency_limit) {
                    (Some(run), Some(lim)) if lim > 0 => {
                        Some((1.0 - (run as f64 / lim as f64)).clamp(0.0, 1.0))
                    }
                    _ => None,
                };
                match (kv_rem, conc_rem) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (Some(a), None) | (None, Some(a)) => Some(a),
                    (None, None) if queue_depth.is_some_and(|q| q > 0) => Some(0.5),
                    (None, None) => None,
                }
            }
            Self::Unmetered { .. } => None,
        }
    }

    /// Unclamped used/pressure fraction (`0.0..=1.0`, or `>1.0` for over-ceiling guardrail bursts)
    /// when observable and unexpired at `now_ms`.
    pub fn used_fraction_at(&self, now_ms: i64) -> Option<f64> {
        match self {
            Self::SharedPoolGuardrail { would_trigger, axes, .. } => {
                let max_prox = axes
                    .iter()
                    .filter_map(GuardrailAxis::proximity)
                    .fold(None::<f64>, |acc, p| Some(acc.map_or(p, |a| a.max(p))));
                match (max_prox, *would_trigger) {
                    (Some(p), _) if p.is_finite() => Some(p.max(0.0)),
                    (Some(_), _) | (None, Some(true)) => Some(1.0),
                    (None, _) => None,
                }
            }
            other => other.remaining_fraction_at(now_ms).map(|rem| (1.0 - rem).clamp(0.0, 1.0)),
        }
    }

    /// Estimated ms until exhaustion when already computed on a rolling budget constraint.
    pub fn eta_to_exhaust_ms(&self) -> Option<i64> {
        match self {
            Self::RollingBudget { eta_to_exhaust_ms, .. } => *eta_to_exhaust_ms,
            _ => None,
        }
    }
}

/// Canonical `bucket_key` format `"{provider}:{surface}:{bucket_id}"` used across quota profiles,
/// snapshots, catalog entries, and usage events.
pub fn canonical_quota_bucket_key(provider: &str, surface: &str, bucket_id: &str) -> String {
    format!("{}:{}:{}", provider.trim(), surface.trim(), bucket_id.trim())
}

/// Splits a canonical `"{provider}:{surface}:{bucket_id}"` `bucket_key` (where `bucket_id` may
/// contain additional `:` characters).
pub fn split_quota_bucket_key(bucket_key: &str) -> Option<(&str, &str, &str)> {
    let trimmed = bucket_key.trim();
    let (provider, rest) = trimmed.split_once(':')?;
    let (surface, bucket_id) = rest.split_once(':')?;
    if provider.is_empty() || surface.is_empty() || bucket_id.is_empty() {
        return None;
    }
    Some((provider, surface, bucket_id))
}

/// Top-level quota profile for a bucket (`quota_profiles` table).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct QuotaProfile {
    pub bucket_key: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub provider: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub surface: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub bucket_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rollup_group: Option<String>,
    pub display_name: String,
    pub pool_kind: QuotaPoolKind,
    pub sharing_scope: SharingScope,
    pub stale_after_ms: i64,
    pub updated_ms: i64,
    pub errors_429_tracked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub circuit_open_until_ms: Option<i64>,
    #[serde(default)]
    pub constraints: Vec<QuotaConstraint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub health_signals: Option<PoolHealthSignals>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

impl QuotaProfile {
    pub fn normalized(mut self) -> Result<Self, String> {
        self.bucket_key = self.bucket_key.trim().to_string();
        self.provider = self.provider.trim().to_string();
        self.surface = self.surface.trim().to_string();
        self.bucket_id = self.bucket_id.trim().to_string();
        if self.bucket_key.is_empty()
            && !self.provider.is_empty()
            && !self.surface.is_empty()
            && !self.bucket_id.is_empty()
        {
            self.bucket_key =
                canonical_quota_bucket_key(&self.provider, &self.surface, &self.bucket_id);
        }
        if self.bucket_key.is_empty() {
            return Err("quota_profile bucket_key must not be empty".into());
        }
        if let Some((p, s, b)) = split_quota_bucket_key(&self.bucket_key) {
            if self.provider.is_empty() {
                self.provider = p.to_string();
            }
            if self.surface.is_empty() {
                self.surface = s.to_string();
            }
            if self.bucket_id.is_empty() {
                self.bucket_id = b.to_string();
            }
        }
        self.rollup_group = trim_non_empty(self.rollup_group);
        self.display_name = self.display_name.trim().to_string();
        if self.display_name.is_empty() {
            self.display_name = if !self.bucket_id.is_empty() {
                self.bucket_id.clone()
            } else {
                self.bucket_key.clone()
            };
        }
        if self.updated_ms < 0 {
            return Err("quota_profile updated_ms must be non-negative".into());
        }
        self.stale_after_ms = self.stale_after_ms.max(0);
        self.circuit_open_until_ms = self.circuit_open_until_ms.filter(|&ts| ts > 0);
        let mut clean_constraints = Vec::with_capacity(self.constraints.len());
        for c in self.constraints {
            clean_constraints.push(c.normalized()?);
        }
        self.constraints = clean_constraints;
        self.health_signals = self.health_signals.map(|mut h| {
            if self.errors_429_tracked {
                h.errors_429_tracked = true;
            }
            h.normalized()
        });
        if self.health_signals.as_ref().is_some_and(|h| h.errors_429_tracked) {
            self.errors_429_tracked = true;
        }
        if let Some(meta) = self.meta.take() {
            if !meta.is_object() {
                return Err("quota_profile meta must be a JSON object when present".into());
            }
            self.meta = Some(crate::redact::redact_json(&meta));
        }
        Ok(self)
    }

    pub fn effective_stale_after_ms(&self) -> i64 {
        if self.stale_after_ms > 0 {
            self.stale_after_ms
        } else {
            DEFAULT_QUOTA_STALE_AFTER_MS
        }
    }

    /// Effective [`QuotaScope`] resolved from `meta.quota_scope` or `sharing_scope`.
    pub fn quota_scope(&self) -> super::QuotaScope {
        if let Some(scope) = self
            .meta
            .as_ref()
            .and_then(|m| m.get("quota_scope"))
            .and_then(Value::as_str)
            .and_then(|s| super::QuotaScope::parse(s).ok())
        {
            return scope;
        }
        match self.sharing_scope {
            SharingScope::SharedPool | SharingScope::Org => super::QuotaScope::TeamOrDeny,
            SharingScope::Isolated | SharingScope::SharedUser => {
                super::QuotaScope::PersonalUnlimited
            }
        }
    }

    /// Records `quota_scope` inside `self.meta["quota_scope"]` without breaking struct literals.
    pub fn with_quota_scope(mut self, scope: super::QuotaScope) -> Self {
        let mut obj = match self.meta.take() {
            Some(Value::Object(m)) => m,
            _ => serde_json::Map::new(),
        };
        obj.insert("quota_scope".into(), Value::String(scope.as_str().into()));
        self.meta = Some(Value::Object(obj));
        self
    }

    pub fn is_stale_at(&self, now_ms: i64) -> bool {
        now_ms.saturating_sub(self.updated_ms) > self.effective_stale_after_ms()
    }

    /// True when the profile has at least one `Unmetered` constraint and no binding metered ones.
    pub fn is_purely_unmetered(&self) -> bool {
        !self.constraints.is_empty()
            && self.constraints.iter().all(|c| matches!(c, QuotaConstraint::Unmetered { .. }))
    }

    /// True when an active circuit breaker or `RateLimit.retry_after_ms` blocks requests at `now_ms`.
    pub fn active_block_until_ms(&self, now_ms: i64) -> Option<i64> {
        let mut until = self.circuit_open_until_ms.filter(|&ts| ts > now_ms);
        for c in &self.constraints {
            if let QuotaConstraint::RateLimit { retry_after_ms: Some(ms), .. } = c {
                if *ms > 0 {
                    let candidate = self.updated_ms.saturating_add(*ms);
                    if candidate > now_ms {
                        until = Some(until.map_or(candidate, |u| u.max(candidate)));
                    }
                }
            }
        }
        until
    }

    /// Effective proactive-routing block expiry at `now_ms`, combining circuit breakers,
    /// `RateLimit.retry_after_ms`, fresh `SharedPoolGuardrail { would_trigger: true }` clamps,
    /// and exhausted `RollingBudget`, `CreditBalance`, or future-reset `RateLimit` axes.
    /// Returns `None` for purely unmetered pools, expired reset windows, and stale profiles
    /// without a future reset timestamp.
    pub fn routing_block_until_ms(&self, now_ms: i64, default_cooldown_ms: i64) -> Option<i64> {
        if self.is_purely_unmetered() {
            return None;
        }
        if let Some(until) = self.active_block_until_ms(now_ms) {
            return Some(until);
        }
        let fallback_until = now_ms.saturating_add(default_cooldown_ms.max(1));
        let stale_after = self.effective_stale_after_ms();
        let profile_stale = self.is_stale_at(now_ms);
        let mut block_until: Option<i64> = None;
        let mut fold = |cand: i64| {
            if cand > now_ms {
                block_until = Some(block_until.map_or(cand, |cur| cur.max(cand)));
            }
        };
        for c in &self.constraints {
            match c {
                QuotaConstraint::SharedPoolGuardrail {
                    would_trigger: Some(true),
                    sample_ts_ms,
                    clamp_hours,
                    ..
                } => {
                    let fresh = match sample_ts_ms.filter(|&ts| ts > 0) {
                        Some(ts) => now_ms.saturating_sub(ts) <= stale_after,
                        None => !profile_stale,
                    };
                    if fresh {
                        let anchor = sample_ts_ms.filter(|&ts| ts > 0).unwrap_or(self.updated_ms);
                        let clamp_until = clamp_hours
                            .filter(|h| h.is_finite() && *h > 0.0)
                            .map(|h| anchor.saturating_add((h * 3_600_000.0) as i64))
                            .filter(|&u| u > now_ms);
                        fold(clamp_until.unwrap_or(fallback_until));
                    }
                }
                QuotaConstraint::RollingBudget { reset_at_ms, .. }
                | QuotaConstraint::CreditBalance { reset_at_ms, .. } => {
                    if c.remaining_fraction_at(now_ms).is_some_and(|f| f <= 0.0) {
                        match *reset_at_ms {
                            Some(rt) if rt > now_ms => fold(rt),
                            Some(_) => {}
                            None if !profile_stale => fold(fallback_until),
                            None => {}
                        }
                    }
                }
                QuotaConstraint::RateLimit { axes, .. } => {
                    for ax in axes {
                        if ax.remaining_fraction_at(now_ms).is_some_and(|f| f <= 0.0) {
                            if let Some(rt) = ax.reset_at_ms.filter(|&r| r > now_ms) {
                                fold(rt);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        block_until
    }

    /// Minimum remaining fraction across all observable, non-unmetered constraints at `now_ms`,
    /// or `Some(0.0)` while `active_block_until_ms(now_ms)` is open.
    pub fn min_remaining_fraction_at(&self, now_ms: i64) -> Option<f64> {
        if self.active_block_until_ms(now_ms).is_some() {
            return Some(0.0);
        }
        self.constraints
            .iter()
            .filter_map(|c| c.remaining_fraction_at(now_ms))
            .fold(None::<f64>, |acc, f| Some(acc.map_or(f, |a| a.min(f))))
    }

    /// Tightest (most-constrained) binding constraint pressure on this profile at `now_ms`.
    pub fn headline_pressure_at(&self, now_ms: i64) -> Option<ConstraintPressure> {
        if let Some(until_ms) = self.active_block_until_ms(now_ms) {
            let cid = self
                .constraints
                .first()
                .map(|c| c.constraint_id().to_string())
                .unwrap_or_else(|| "circuit_breaker".to_string());
            return Some(ConstraintPressure {
                bucket_key: self.bucket_key.clone(),
                constraint_id: cid,
                used_fraction: 1.0,
                remaining_fraction: 0.0,
                blocked: true,
                reset_at_ms: Some(until_ms),
                eta_to_exhaust_ms: Some(0),
            });
        }
        let mut best: Option<ConstraintPressure> = None;
        for c in &self.constraints {
            let Some(used) = c.used_fraction_at(now_ms) else {
                continue;
            };
            let rem = c.remaining_fraction_at(now_ms).unwrap_or_else(|| (1.0 - used).clamp(0.0, 1.0));
            let blocked = rem <= 0.0;
            let cand = ConstraintPressure {
                bucket_key: self.bucket_key.clone(),
                constraint_id: c.constraint_id().to_string(),
                used_fraction: used,
                remaining_fraction: rem,
                blocked,
                reset_at_ms: c.reset_at_ms(),
                eta_to_exhaust_ms: c.eta_to_exhaust_ms(),
            };
            let replace = match &best {
                None => true,
                Some(prev) => {
                    (cand.blocked && !prev.blocked)
                        || (cand.blocked == prev.blocked && cand.used_fraction > prev.used_fraction)
                }
            };
            if replace {
                best = Some(cand);
            }
        }
        best
    }

    /// Primary `RollingBudget` constraint (shortest window first, or the sole rolling budget).
    pub fn primary_rolling_budget(&self) -> Option<&QuotaConstraint> {
        self.constraints
            .iter()
            .filter(|c| matches!(c, QuotaConstraint::RollingBudget { .. }))
            .min_by_key(|c| c.window_ms().unwrap_or(i64::MAX))
    }

    /// First `SharedPoolGuardrail` constraint when present.
    pub fn shared_pool_guardrail(&self) -> Option<&QuotaConstraint> {
        self.constraints
            .iter()
            .find(|c| matches!(c, QuotaConstraint::SharedPoolGuardrail { .. }))
    }

    /// Effective `errors_429` count when tracked (never fabricates `0` when untracked).
    pub fn reported_errors_429(&self) -> Option<u64> {
        if !self.errors_429_tracked {
            return None;
        }
        self.health_signals.as_ref()?.errors_429.value().copied()
    }
}

/// Computes worst-case [`ConstraintPressure`] across non-stale profiles at `now_ms`.
pub fn headline_pressure_across_profiles(
    profiles: &[QuotaProfile],
    now_ms: i64,
) -> Option<ConstraintPressure> {
    let mut best: Option<ConstraintPressure> = None;
    for p in profiles {
        if p.is_stale_at(now_ms) {
            continue;
        }
        let Some(cand) = p.headline_pressure_at(now_ms) else {
            continue;
        };
        let replace = match &best {
            None => true,
            Some(prev) => {
                (cand.blocked && !prev.blocked)
                    || (cand.blocked == prev.blocked && cand.used_fraction > prev.used_fraction)
            }
        };
        if replace {
            best = Some(cand);
        }
    }
    best
}

/// Point-in-time quota observation keyed by `(bucket_key, constraint_id, ts_ms)` (`quota_snapshots`
/// table).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct QuotaSnapshot {
    /// Canonical primary key `"{bucket_key}:{constraint_id}:{ts_ms}"` (auto-derived if empty).
    pub id: String,
    pub bucket_key: String,
    pub constraint_id: String,
    pub ts_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining_fraction: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining_units: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit_units: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_mine: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_mine: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool_total: Option<f64>,
    pub errors_429: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_p50_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

impl QuotaSnapshot {
    pub fn canonical_id(bucket_key: &str, constraint_id: &str, ts_ms: i64) -> String {
        format!("{bucket_key}:{constraint_id}:{ts_ms}")
    }

    /// Derives observable `remaining_fraction` (`remaining_fraction`, else
    /// `(remaining_units / limit_units).clamp(0.0, 1.0)` when `limit_units > 0`).
    pub fn effective_remaining_fraction(&self) -> Option<f64> {
        self.remaining_fraction.or_else(|| match (self.remaining_units, self.limit_units) {
            (Some(rem), Some(lim)) if lim > 0.0 => Some((rem / lim).clamp(0.0, 1.0)),
            _ => None,
        })
    }

    pub fn normalized(mut self) -> Result<Self, String> {
        self.bucket_key = self.bucket_key.trim().to_string();
        self.constraint_id = self.constraint_id.trim().to_string();
        if self.bucket_key.is_empty() {
            return Err("quota_snapshot bucket_key must not be empty".into());
        }
        if self.constraint_id.is_empty() {
            return Err("quota_snapshot constraint_id must not be empty".into());
        }
        if self.ts_ms < 0 {
            return Err("quota_snapshot ts_ms must be non-negative".into());
        }
        self.remaining_fraction =
            check_finite_unit(self.remaining_fraction, "remaining_fraction")?;
        self.remaining_units = check_finite_nonneg(self.remaining_units, "remaining_units")?;
        self.limit_units = check_finite_nonneg(self.limit_units, "limit_units")?;
        self.local_mine = check_finite_nonneg(self.local_mine, "local_mine")?;
        self.account_mine = check_finite_nonneg(self.account_mine, "account_mine")?;
        self.pool_total = check_finite_nonneg(self.pool_total, "pool_total")?;
        self.meta = self.meta.as_ref().map(crate::redact::redact_json);
        if self.remaining_fraction.is_none() {
            if let (Some(rem), Some(lim)) = (self.remaining_units, self.limit_units) {
                if lim > 0.0 {
                    self.remaining_fraction = Some((rem / lim).clamp(0.0, 1.0));
                }
            }
        }
        let expected = Self::canonical_id(&self.bucket_key, &self.constraint_id, self.ts_ms);
        self.id = self.id.trim().to_string();
        if !self.id.is_empty() && self.id != expected {
            return Err(format!(
                "quota_snapshot id '{}' must match canonical '{expected}'",
                self.id
            ));
        }
        self.id = expected;
        Ok(self)
    }
}

/// Builds canonical per-constraint [`QuotaSnapshot`] rows from a [`QuotaProfile`] at
/// `profile.updated_ms`.
pub fn snapshots_from_profile(profile: &QuotaProfile) -> Vec<QuotaSnapshot> {
    let errors_429 = profile.reported_errors_429().unwrap_or(0);
    let latency_p50_ms =
        profile.health_signals.as_ref().and_then(|h| h.latency_p50_ms.value().copied());
    let ts_ms = profile.updated_ms.max(0);
    let mut out = Vec::new();
    for c in &profile.constraints {
        let cid = c.constraint_id().trim();
        if cid.is_empty() {
            continue;
        }
        let id = QuotaSnapshot::canonical_id(&profile.bucket_key, cid, ts_ms);
        let snap = match c {
            QuotaConstraint::RollingBudget {
                remaining_fraction,
                remaining_units,
                limit_units,
                reset_at_ms,
                ..
            } => QuotaSnapshot {
                id,
                bucket_key: profile.bucket_key.clone(),
                constraint_id: cid.to_string(),
                ts_ms,
                remaining_fraction: *remaining_fraction,
                remaining_units: *remaining_units,
                limit_units: *limit_units,
                reset_at_ms: *reset_at_ms,
                errors_429,
                latency_p50_ms,
                ..Default::default()
            },
            QuotaConstraint::RateLimit { retry_after_ms, axes, .. } => {
                if axes.is_empty() && !retry_after_ms.is_some_and(|ms| ms > 0) {
                    continue;
                }
                let primary = axes
                    .iter()
                    .min_by(|a, b| {
                        let fa = a.remaining_fraction_at(ts_ms).unwrap_or(f64::INFINITY);
                        let fb = b.remaining_fraction_at(ts_ms).unwrap_or(f64::INFINITY);
                        fa.partial_cmp(&fb).unwrap_or(std::cmp::Ordering::Equal)
                    })
                    .or_else(|| axes.first());
                let remaining_fraction = if retry_after_ms.is_some_and(|ms| ms > 0) {
                    Some(0.0)
                } else {
                    primary.and_then(|a| a.remaining_fraction_at(ts_ms))
                };
                QuotaSnapshot {
                    id,
                    bucket_key: profile.bucket_key.clone(),
                    constraint_id: cid.to_string(),
                    ts_ms,
                    remaining_fraction,
                    remaining_units: primary.and_then(|a| a.remaining),
                    limit_units: primary.and_then(|a| (a.limit > 0.0).then_some(a.limit)),
                    reset_at_ms: primary
                        .and_then(|a| a.reset_at_ms)
                        .or_else(|| retry_after_ms.map(|ms| ts_ms.saturating_add(ms))),
                    errors_429,
                    latency_p50_ms,
                    ..Default::default()
                }
            }
            QuotaConstraint::CreditBalance { remaining, limit, reset_at_ms, .. } => {
                let remaining_fraction = match (*remaining, *limit) {
                    (Some(rem), Some(lim)) if lim > 0.0 => {
                        Some((rem.max(0.0) / lim).clamp(0.0, 1.0))
                    }
                    (Some(0.0), _) | (_, Some(0.0)) => Some(0.0),
                    _ => None,
                };
                QuotaSnapshot {
                    id,
                    bucket_key: profile.bucket_key.clone(),
                    constraint_id: cid.to_string(),
                    ts_ms,
                    remaining_fraction,
                    remaining_units: *remaining,
                    limit_units: *limit,
                    reset_at_ms: *reset_at_ms,
                    errors_429,
                    latency_p50_ms,
                    ..Default::default()
                }
            }
            QuotaConstraint::SharedPoolGuardrail { sample_ts_ms, axes, .. } => {
                let snap_ts = sample_ts_ms.filter(|&t| t > 0).unwrap_or(ts_ms);
                let primary: Option<&GuardrailAxis> = axes
                    .iter()
                    .max_by(|a, b| {
                        a.proximity()
                            .unwrap_or(-1.0)
                            .partial_cmp(&b.proximity().unwrap_or(-1.0))
                            .unwrap_or(std::cmp::Ordering::Equal)
                    })
                    .or_else(|| axes.first());
                let remaining_fraction = primary
                    .and_then(GuardrailAxis::proximity)
                    .filter(|p| p.is_finite())
                    .map(|p| (1.0 - p).clamp(0.0, 1.0));
                QuotaSnapshot {
                    id: QuotaSnapshot::canonical_id(&profile.bucket_key, cid, snap_ts),
                    bucket_key: profile.bucket_key.clone(),
                    constraint_id: cid.to_string(),
                    ts_ms: snap_ts,
                    remaining_fraction,
                    local_mine: primary.and_then(|a| a.local_mine.value().copied()),
                    account_mine: primary.and_then(|a| a.account_mine.value().copied()),
                    pool_total: primary.and_then(|a| a.pool_total.value().copied()),
                    limit_units: primary.and_then(GuardrailAxis::effective_ceiling),
                    errors_429,
                    latency_p50_ms,
                    ..Default::default()
                }
            }
            QuotaConstraint::ProvisionedCapacity { allocated_units, utilization_pct, .. } => {
                let remaining_fraction =
                    utilization_pct.map(|u| (1.0 - u / 100.0).clamp(0.0, 1.0));
                QuotaSnapshot {
                    id,
                    bucket_key: profile.bucket_key.clone(),
                    constraint_id: cid.to_string(),
                    ts_ms,
                    remaining_fraction,
                    remaining_units: remaining_fraction.map(|f| f * *allocated_units),
                    limit_units: Some(*allocated_units),
                    errors_429,
                    latency_p50_ms,
                    ..Default::default()
                }
            }
            QuotaConstraint::LocalCapacity { kv_cache_util_pct, .. } => {
                let remaining_fraction =
                    kv_cache_util_pct.map(|u| (1.0 - u / 100.0).clamp(0.0, 1.0));
                QuotaSnapshot {
                    id,
                    bucket_key: profile.bucket_key.clone(),
                    constraint_id: cid.to_string(),
                    ts_ms,
                    remaining_fraction,
                    errors_429,
                    latency_p50_ms,
                    ..Default::default()
                }
            }
            QuotaConstraint::Unmetered { .. } => continue,
        };
        if let Ok(clean) = snap.normalized() {
            out.push(clean);
        }
    }
    out
}

fn check_finite_nonneg(value: Option<f64>, field: &str) -> Result<Option<f64>, String> {
    match value {
        None => Ok(None),
        Some(v) if v.is_finite() && v >= 0.0 => Ok(Some(v)),
        Some(v) => Err(format!("quota_profile {field} must be finite and >= 0 (got {v})")),
    }
}

fn check_finite_unit(value: Option<f64>, field: &str) -> Result<Option<f64>, String> {
    match value {
        None => Ok(None),
        Some(v) if v.is_finite() => Ok(Some(v.clamp(0.0, 1.0))),
        Some(v) => Err(format!("quota_profile {field} must be finite (got {v})")),
    }
}

fn validate_dial_opt_non_neg_finite(name: &str, v: Option<f64>) -> Result<Option<f64>, String> {
    match v {
        None => Ok(None),
        Some(n) if n.is_finite() && n >= 0.0 => Ok(Some(n)),
        Some(_) => Err(format!("quota_profile.meta '{name}' must be finite and non-negative")),
    }
}

fn validate_dial_opt_pct(name: &str, v: Option<f64>) -> Result<Option<f64>, String> {
    match v {
        None => Ok(None),
        Some(n) if n.is_finite() && (0.0..=100.0).contains(&n) => Ok(Some(n)),
        Some(_) => Err(format!("quota_profile.meta '{name}' must be finite in 0.0..=100.0")),
    }
}

fn clean_dial_opt_str(s: Option<String>) -> Option<String> {
    s.map(|v| crate::redact::redact_secrets(v.trim())).filter(|v| !v.is_empty())
}

fn is_safe_quota_target_route(route: &str) -> bool {
    for prefix in ["?view=quota", "?view=guardrails", "?view=usage"] {
        if let Some(rest) = route.strip_prefix(prefix) {
            return rest.is_empty() || rest.starts_with('&');
        }
    }
    false
}

/// Vendor-neutral topbar dial signal published in `QuotaProfile.meta.dial`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct QuotaDialSignal {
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
        self.source = crate::redact::redact_secrets(self.source.trim());
        if self.source.is_empty() {
            return Err("quota_profile.meta 'dial.source' must not be empty".into());
        }
        if self.source.eq_ignore_ascii_case(QUOTA_DIAL_DEFAULT_MODE) {
            return Err(
                "quota_profile.meta 'dial.source' must not use reserved value 'default'".into(),
            );
        }
        self.value = validate_dial_opt_non_neg_finite("dial.value", self.value)?;
        self.cap = validate_dial_opt_non_neg_finite("dial.cap", self.cap)?;
        self.ratio = validate_dial_opt_non_neg_finite("dial.ratio", self.ratio)?;
        self.unit = clean_dial_opt_str(self.unit);
        self.label = clean_dial_opt_str(self.label);
        self.window = clean_dial_opt_str(self.window);
        self.target_pool = clean_dial_opt_str(self.target_pool);
        self.target_route = clean_dial_opt_str(self.target_route);
        if let Some(ref route) = self.target_route {
            if !is_safe_quota_target_route(route) {
                return Err(
                    "quota_profile.meta 'dial.targetRoute' must start with '?view=quota', '?view=guardrails', or '?view=usage'"
                        .into(),
                );
            }
        }
        if self.ts_ms.is_some_and(|t| t <= 0) {
            return Err("quota_profile.meta 'dial.tsMs' must be positive".into());
        }
        if self.stale_after_ms.is_some_and(|t| t <= 0) {
            return Err("quota_profile.meta 'dial.staleAfterMs' must be positive".into());
        }
        self.warn_pct = validate_dial_opt_pct("dial.warnPct", self.warn_pct)?;
        self.danger_pct = validate_dial_opt_pct("dial.dangerPct", self.danger_pct)?;
        if let (Some(w), Some(d)) = (self.warn_pct, self.danger_pct) {
            if w > d {
                return Err("quota_profile.meta 'dial.warnPct' must be <= 'dial.dangerPct'".into());
            }
        }
        Ok(self)
    }

    pub fn is_blocked(&self) -> bool {
        self.cap == Some(0.0) && self.ratio.is_none()
    }

    pub fn resolved_ratio(&self) -> Option<f64> {
        if let Some(r) = self.ratio {
            return Some(r);
        }
        if let (Some(v), Some(c)) = (self.value, self.cap) {
            if c > 0.0 {
                return Some(v / c);
            }
        }
        None
    }
}

