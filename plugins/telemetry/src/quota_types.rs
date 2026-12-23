//! Unified canonical `QuotaWindow`, `LatencyStats`, `QuotaLedger` / `RollingBudget`,
//! and `QuotaCardView` types shared across `impromptu_telemetry`, `impromptu_models`, and `ui/`.

use crate::events::{CapabilityValue, UnavailableReason};
use impromptu_turn::JsonSchema;
pub use impromptu_turn::{slot_windows_serde, QuotaWindow, DEFAULT_USAGE_WINDOW_MS};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Capability-preserving latency or TTFT distribution summary (`Available` vs `Unavailable`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum LatencyStats {
    Available {
        p50_ms: u64,
        p90_ms: u64,
        p95_ms: u64,
        p99_ms: u64,
        max_ms: u64,
        avg_ms: u64,
        sample_count: u64,
    },
    Unavailable {
        reason: UnavailableReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        avg_ms: Option<u64>,
    },
}

impl Default for LatencyStats {
    fn default() -> Self {
        Self::Unavailable {
            reason: UnavailableReason::NoRequests,
            avg_ms: None,
        }
    }
}

impl LatencyStats {
    pub fn p50_ms(&self) -> Option<u64> {
        match self {
            Self::Available { p50_ms, .. } => Some(*p50_ms),
            Self::Unavailable { .. } => None,
        }
    }

    pub fn p90_ms(&self) -> Option<u64> {
        match self {
            Self::Available { p90_ms, .. } => Some(*p90_ms),
            Self::Unavailable { .. } => None,
        }
    }

    pub fn p95_ms(&self) -> Option<u64> {
        match self {
            Self::Available { p95_ms, .. } => Some(*p95_ms),
            Self::Unavailable { .. } => None,
        }
    }

    pub fn p99_ms(&self) -> Option<u64> {
        match self {
            Self::Available { p99_ms, .. } => Some(*p99_ms),
            Self::Unavailable { .. } => None,
        }
    }

    pub fn max_ms(&self) -> Option<u64> {
        match self {
            Self::Available { max_ms, .. } => Some(*max_ms),
            Self::Unavailable { .. } => None,
        }
    }

    pub fn avg_ms(&self) -> Option<u64> {
        match self {
            Self::Available { avg_ms, .. } => Some(*avg_ms),
            Self::Unavailable { avg_ms, .. } => *avg_ms,
        }
    }
}

/// Reset cadence for a [`BudgetRule`] or [`RollingBudget`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResetKind {
    Rolling,
    FixedEpoch { anchor_ms: i64 },
}

/// Accounting unit for a [`BudgetRule`] or [`RollingBudget`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BudgetUnit {
    Usd,
    WeightedUnits,
    Requests,
    Tokens,
}

/// Configurable budget rule (`5h`, `20h`, `7d`, `30d`, etc.) evaluated against rollups.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BudgetRule {
    pub window_ms: i64,
    pub reset_kind: ResetKind,
    pub allowance: f64,
    pub unit: BudgetUnit,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Evaluated rolling or fixed-epoch budget window (`window_ms` replaces legacy `"20h"` enum).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RollingBudget {
    pub window_ms: i64,
    pub reset_kind: ResetKind,
    pub allowance: f64,
    pub unit: BudgetUnit,
    pub used: f64,
    pub remaining: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burn_rate_per_hour: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eta_exhausted_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_replenish_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Reconciled local + provider quota ledger for a bucket/account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QuotaLedger {
    pub scope_key: String,
    pub as_of_ms: i64,
    pub budgets: Vec<RollingBudget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_remaining_fraction: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_reset_time_ms: Option<i64>,
}

/// Normalized health state rendered on a quota card (`GET /api/quota/summary` + UI).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuotaCardState {
    Healthy,
    SoftWarning,
    HardExhausted,
    Stale,
    CollectorUnavailable,
}

/// Provenance of the active quota reading powering a [`QuotaCardView`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuotaSourceKind {
    LiveHeader,
    ProviderQuotaApi,
    SharedPoolGuardrail,
    LocalLedger,
    SyntheticEstimate,
}

/// Unified typed card projection surfaced in `/api/quota/summary` and `plugins/models/ui/`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct QuotaCardView {
    pub bucket_key: String,
    pub provider: String,
    pub surface: String,
    pub display_name: String,
    pub state: QuotaCardState,
    pub source_kind: QuotaSourceKind,
    pub regime: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_fraction: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_time_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_after_ms: Option<i64>,
    pub is_stale: bool,
    pub window_expired: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger: Option<QuotaLedger>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_stats: Option<LatencyStats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_stats: Option<LatencyStats>,
}

/// Parses a duration string like `"5h"`, `"20h"`, `"4h"`, `"7d"`, `"30m"` into milliseconds.
pub fn parse_window_duration_ms(raw: &str) -> Option<i64> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() || s == "all" || s == "no_limit" || s == "peak_hour" {
        return None;
    }
    let s = s.strip_prefix('w').unwrap_or(&s);
    if let Some(num) = s.strip_suffix("ms") {
        return num.trim().parse::<i64>().ok().filter(|&v| v > 0);
    }
    let (num_str, mult) = if let Some(n) = s.strip_suffix('s') {
        (n, 1_000_i64)
    } else if let Some(n) = s.strip_suffix('m') {
        (n, 60_000_i64)
    } else if let Some(n) = s.strip_suffix('h') {
        (n, 3_600_000_i64)
    } else if let Some(n) = s.strip_suffix('d') {
        (n, 86_400_000_i64)
    } else {
        return None;
    };
    num_str
        .trim()
        .parse::<i64>()
        .ok()
        .filter(|&v| v > 0)
        .and_then(|v| v.checked_mul(mult))
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TokenSummary {
    pub input_uncached: u64,
    pub cache_read: u64,
    pub cache_write_5m: u64,
    pub cache_write_1h: u64,
    pub cache_write_other: u64,
    pub input_tool_use: u64,
    pub output_visible: u64,
    pub output_thought: u64,
    pub total_input: u64,
    pub non_cached: u64,
    pub generated: u64,
    pub total: u64,
    pub cache_hit_ratio: f64,
}

fn default_errors_429_cap() -> CapabilityValue<u64> {
    CapabilityValue::unavailable(UnavailableReason::NoRequests)
}

pub fn compute_errors_429_cap(
    errors_429: u64,
    requests_429_tracked: u64,
    http_attempts: u64,
    as_of_ms: i64,
) -> CapabilityValue<u64> {
    if http_attempts == 0 && errors_429 == 0 && requests_429_tracked == 0 {
        CapabilityValue::unavailable(UnavailableReason::NoRequests)
    } else if requests_429_tracked == 0 && errors_429 == 0 {
        CapabilityValue::unavailable(UnavailableReason::TranscriptOmits429Retries)
    } else {
        CapabilityValue::reported(errors_429, as_of_ms)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct RequestSummary {
    pub http_attempts: u64,
    pub completed_turns: u64,
    pub errors_429: u64,
    #[serde(default = "default_errors_429_cap")]
    pub errors_429_cap: CapabilityValue<u64>,
    pub errors_other: u64,
    pub requests_429_tracked: u64,
    pub errors_429_tracked: bool,
    pub rpm: f64,
}

impl Default for RequestSummary {
    fn default() -> Self {
        Self {
            http_attempts: 0,
            completed_turns: 0,
            errors_429: 0,
            errors_429_cap: default_errors_429_cap(),
            errors_other: 0,
            requests_429_tracked: 0,
            errors_429_tracked: false,
            rpm: 0.0,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct CostSummary {
    pub billed_usd: f64,
    pub shadow_usd: f64,
    pub weighted_units: f64,
    pub unpriced_requests: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ContextSummary {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub p50_input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub p95_input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_input_tokens: Option<u64>,
    pub calls_in_long_tier: u64,
    pub calls_above_80pct_ctx: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SummaryReport {
    pub tokens: TokenSummary,
    pub requests: RequestSummary,
    pub cost: CostSummary,
    pub latency_ms: LatencyStats,
    pub ttft_ms: LatencyStats,
    pub context: ContextSummary,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct UsageRow {
    pub key: String,
    pub tokens: TokenSummary,
    pub requests: RequestSummary,
    pub cost: CostSummary,
    pub latency_ms: LatencyStats,
    pub ttft_ms: LatencyStats,
    pub context: ContextSummary,
    pub share_of_total_tokens_pct: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_ts_ms: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct QuotaUsageResponse {
    pub ok: bool,
    pub store_id: String,
    pub window: String,
    pub rollup_tier: String,
    pub window_ms: i64,
    pub step_ms: i64,
    pub from_ms: i64,
    pub to_ms: i64,
    pub partial_data: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_cursor_watermark: Option<i64>,
    pub summary: SummaryReport,
    pub rows: Vec<UsageRow>,
    #[serde(default)]
    pub trace_buckets: Vec<Value>,
    #[serde(default)]
    pub by_agent_series: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grouped_series: Option<Vec<Value>>,
}
