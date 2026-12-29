//! Transactional 3-tier materialized usage rollups (`usage_rollup_1m`, `usage_rollup_1h`,
//! `usage_rollup_1d`) with mergeable 24-bin log2 histograms (`latency_hist`, `ttft_hist`,
//! `context_in_hist` with exact `200_000` edge), precedence-replace bin decrement,
//! bounded-cardinality 12-field dimension keys, and deterministic 14d rebuild + retention.

use crate::events::{
    AttributedUsageEvent, ContextTier, SourceKind, UnavailableReason, UsageEvent,
};
use crate::query::canonical_usage_source;
use crate::quota_types::LatencyStats;
use crate::usage_cursors::{
    UsageSourceCursor, ROLLUP_BACKFILL_CURSOR_KEY, ROLLUP_BACKFILL_CURSOR_SOURCE_ID,
};
use crate::usage_events_store::{
    scan_usage_events_on_target_attributed, telemetry_store, ScanOrder, UsageEventQuery,
    UsageEventRecord,
};
use impromptu_core::state::{
    epoch_now_ms, Caller, CommitOp, Filter, OrderBy, Precondition, SqlVal, StoreBackend,
    StoreBackendExt, StoreRecord, TableQuery,
};
use impromptu_core::store_table;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, TryLockError};
use std::time::Duration;

pub const TABLE_USAGE_ROLLUP_1M: &str = "usage_rollup_1m";
pub const TABLE_USAGE_ROLLUP_1H: &str = "usage_rollup_1h";
pub const TABLE_USAGE_ROLLUP_1D: &str = "usage_rollup_1d";

pub const ROLLUP_1M_RETENTION_MS: i64 = 14 * 86_400_000;
pub const ROLLUP_1H_RETENTION_MS: i64 = 90 * 86_400_000;

pub const HIST_BINS: usize = 24;
const STORE_QUERY_PAGE_LIMIT: usize = 5000;
const BATCH_COMMIT_CHUNK: usize = 250;

/// 24-bin log2 millisecond histogram lower edges `[lo, hi)` covering `[0..8_388_608+) ms`.
pub const LATENCY_HIST_EDGES: [u64; HIST_BINS] = [
    0, 2, 4, 8, 16, 32, 64, 128, 256, 512, 1_024, 2_048, 4_096, 8_192, 16_384, 32_768, 65_536,
    131_072, 262_144, 524_288, 1_048_576, 2_097_152, 4_194_304, 8_388_608,
];

/// 24-bin log2 input-token histogram lower edges `[lo, hi)` preserving `200_000` as an exact edge.
pub const CONTEXT_IN_HIST_EDGES: [u64; HIST_BINS] = [
    0, 32, 64, 128, 256, 512, 1_024, 2_048, 4_096, 8_192, 16_384, 32_768, 65_536, 131_072,
    200_000, 272_000, 524_288, 1_048_576, 2_097_152, 4_194_304, 8_388_608, 16_777_216,
    33_554_432, 67_108_864,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RollupTier {
    M1,
    H1,
    D1,
}

impl RollupTier {
    pub const ALL: [Self; 3] = [Self::M1, Self::H1, Self::D1];

    pub const fn step_ms(self) -> i64 {
        match self {
            Self::M1 => 60_000,
            Self::H1 => 3_600_000,
            Self::D1 => 86_400_000,
        }
    }

    pub const fn tag(self) -> &'static str {
        match self {
            Self::M1 => "1m",
            Self::H1 => "1h",
            Self::D1 => "1d",
        }
    }

    pub const fn table_name(self) -> &'static str {
        match self {
            Self::M1 => TABLE_USAGE_ROLLUP_1M,
            Self::H1 => TABLE_USAGE_ROLLUP_1H,
            Self::D1 => TABLE_USAGE_ROLLUP_1D,
        }
    }

    pub const fn bucket_ts_ms(self, ts_ms: i64) -> i64 {
        let safe = if ts_ms < 0 { 0 } else { ts_ms };
        let step = self.step_ms();
        safe.div_euclid(step) * step
    }

    pub const fn align_up(self, ts_ms: i64) -> i64 {
        let safe = if ts_ms < 0 { 0 } else { ts_ms };
        let step = self.step_ms();
        let rem = safe.rem_euclid(step);
        if rem == 0 {
            safe
        } else {
            safe + (step - rem)
        }
    }
}

/// Computes the 0-based bin index (`0..24`) for `val` under sorted `edges`.
#[inline]
pub fn hist_bin_index(edges: &[u64; HIST_BINS], val: u64) -> usize {
    edges.partition_point(|&e| e <= val).saturating_sub(1).min(HIST_BINS - 1)
}

pub fn hist_to_value(bins: &[u64; HIST_BINS]) -> Value {
    Value::Array(bins.iter().map(|&n| Value::from(n)).collect())
}

pub fn value_to_hist(v: &Value) -> [u64; HIST_BINS] {
    let mut out = [0u64; HIST_BINS];
    if let Some(arr) = v.as_array() {
        for (idx, item) in arr.iter().take(HIST_BINS).enumerate() {
            out[idx] = item.as_u64().unwrap_or(0);
        }
    }
    out
}

pub fn hist_merge(dst: &mut [u64; HIST_BINS], src: &[u64; HIST_BINS]) {
    for (d, s) in dst.iter_mut().zip(src.iter()) {
        *d = d.saturating_add(*s);
    }
}

/// Estimates quantile `pct` (`0.0..=100.0`) from a 24-bin log2 histogram + exact count/sum/min/max.
/// Exact for `count <= 3`; bounded monotonic interpolation within the target bin for `count >= 4`.
pub fn hist_percentile_u64(
    edges: &[u64; HIST_BINS],
    bins: &[u64; HIST_BINS],
    count: u64,
    sum: u64,
    min_opt: Option<u64>,
    max_opt: Option<u64>,
    pct: f64,
) -> Option<u64> {
    let hist_total: u64 = bins.iter().sum();
    if count == 0 || hist_total == 0 {
        return None;
    }
    let eff_count = count.max(hist_total);
    let first_edge = bins.iter().position(|&c| c > 0).map(|i| edges[i]);
    let last_edge = bins.iter().rposition(|&c| c > 0).map(|i| {
        if i + 1 < HIST_BINS {
            edges[i + 1].saturating_sub(1)
        } else {
            edges[i]
        }
    });
    let eff_min = min_opt.or(first_edge).unwrap_or(0);
    let eff_max = max_opt.or(last_edge).unwrap_or(eff_min).max(eff_min);

    if eff_count == 1 {
        return Some(eff_min);
    }
    if eff_count == 2 {
        let idx = ((pct / 100.0) * 2.0).ceil() as usize;
        return Some(if idx <= 1 { eff_min } else { eff_max });
    }
    if eff_count == 3 && min_opt.is_some() && max_opt.is_some() && sum >= eff_min + eff_max {
        let mid = sum.saturating_sub(eff_min).saturating_sub(eff_max).clamp(eff_min, eff_max);
        let idx = ((pct / 100.0) * 3.0).ceil().clamp(1.0, 3.0) as usize - 1;
        return Some([eff_min, mid, eff_max][idx]);
    }

    let target_idx = (((pct / 100.0) * hist_total as f64).ceil() as u64)
        .saturating_sub(1)
        .min(hist_total - 1);
    if target_idx == 0 && min_opt.is_some() {
        return min_opt;
    }
    if target_idx == hist_total - 1 && max_opt.is_some() {
        return max_opt;
    }
    let mut cum = 0u64;
    for (i, &c) in bins.iter().enumerate() {
        if c == 0 {
            continue;
        }
        if target_idx < cum + c {
            let lo = edges[i].max(eff_min);
            let raw_hi = if i + 1 < HIST_BINS {
                edges[i + 1].saturating_sub(1)
            } else {
                eff_max
            };
            let hi = raw_hi.min(eff_max).max(lo);
            let offset_in_bin = (target_idx - cum) as f64 + 0.5;
            let frac = (offset_in_bin / c as f64).clamp(0.0, 1.0);
            return Some((lo as f64 + frac * (hi - lo) as f64).round() as u64);
        }
        cum += c;
    }
    Some(eff_max)
}

pub fn latency_stats_from_hist(
    bins: &[u64; HIST_BINS],
    count: u64,
    sum: u64,
    min_opt: Option<u64>,
    max_opt: Option<u64>,
    total_requests: u64,
) -> LatencyStats {
    let hist_total: u64 = bins.iter().sum();
    if count == 0 && hist_total == 0 {
        let reason = if total_requests == 0 {
            UnavailableReason::NoRequests
        } else {
            UnavailableReason::TimingNotRecorded
        };
        return LatencyStats::Unavailable { reason, avg_ms: None };
    }
    let avg_ms = sum.checked_div(count).unwrap_or(0);
    if hist_total == 0 {
        // Historical row predating histogram backfill: avg_ms available, percentiles Unavailable.
        return LatencyStats::Unavailable {
            reason: UnavailableReason::TimingNotRecorded,
            avg_ms: Some(avg_ms),
        };
    }
    let p50_ms = hist_percentile_u64(&LATENCY_HIST_EDGES, bins, count, sum, min_opt, max_opt, 50.0)
        .unwrap_or(avg_ms);
    let p90_ms = hist_percentile_u64(&LATENCY_HIST_EDGES, bins, count, sum, min_opt, max_opt, 90.0)
        .unwrap_or(p50_ms)
        .max(p50_ms);
    let p95_ms = hist_percentile_u64(&LATENCY_HIST_EDGES, bins, count, sum, min_opt, max_opt, 95.0)
        .unwrap_or(p90_ms)
        .max(p90_ms);
    let p99_ms = hist_percentile_u64(&LATENCY_HIST_EDGES, bins, count, sum, min_opt, max_opt, 99.0)
        .unwrap_or(p95_ms)
        .max(p95_ms);
    let max_ms = max_opt
        .or_else(|| hist_percentile_u64(&LATENCY_HIST_EDGES, bins, count, sum, min_opt, max_opt, 100.0))
        .unwrap_or(p99_ms)
        .max(p99_ms);
    LatencyStats::Available {
        p50_ms,
        p90_ms,
        p95_ms,
        p99_ms,
        max_ms,
        avg_ms,
        sample_count: count.max(hist_total),
    }
}

macro_rules! define_rollup_table {
    ($struct_name:ident, $table_name:expr, $ts_idx:ident, $bk_idx:ident, $ag_idx:ident, $pr_idx:ident, $su_idx:ident, $bs_idx:ident) => {
        store_table! {
            #[derive(Default, Serialize, Deserialize)]
            #[serde(default)]
            pub struct $struct_name {
                table: $table_name,
                pk: row_key,
                versioned: true,
                columns: {
                    row_key: Text,
                    bucket_ts_ms: Int,
                    provider: Text,
                    endpoint: Text,
                    bucket_key: Text,
                    rollup_group: Option<Text>,
                    model: Text,
                    context_tier: Text,
                    service_tier: Option<Text>,
                    source_id: Text,
                    host: Text,
                    agent_id: Text,
                    role: Option<Text>,
                    token_job: Option<Text>,
                    store_uid: Option<Text>,
                    initiating_principal: Option<Text>,
                    controller_principal: Option<Text>,
                    billing_scope: Option<Text>,
                    http_attempts: Int,
                    completed_turns: Int,
                    errors_429: Int,
                    errors_other: Int,
                    requests_429_tracked: Int,
                    latency_count: Int,
                    latency_sum_ms: Int,
                    latency_min_ms: Option<Int>,
                    latency_max_ms: Option<Int>,
                    ttft_count: Int,
                    ttft_sum_ms: Int,
                    ttft_min_ms: Option<Int>,
                    ttft_max_ms: Option<Int>,
                    input_uncached: Int,
                    cache_read: Int,
                    cache_write_5m: Int,
                    cache_write_1h: Int,
                    cache_write_other: Int,
                    input_tool_use: Int,
                    output_visible: Int,
                    output_thought: Int,
                    billed_usd: Real,
                    shadow_usd: Real,
                    weighted_units: Real,
                    unpriced_requests: Int,
                    calls_in_long_tier: Int,
                    calls_above_80pct_ctx: Int,
                    context_in_count: Int,
                    context_in_sum: Int,
                    context_in_min: Option<Int>,
                    context_in_max: Option<Int>,
                    last_ts_ms: Int,
                    store_local_requests: Int,
                    latency_hist: Json,
                    ttft_hist: Json,
                    context_in_hist: Json,
                },
                indexes: [
                    $ts_idx(bucket_ts_ms, row_key),
                    $bk_idx(bucket_key, bucket_ts_ms, row_key),
                    $ag_idx(agent_id, bucket_ts_ms, row_key),
                    $pr_idx(provider, bucket_ts_ms, row_key),
                    $su_idx(store_uid, bucket_ts_ms, row_key),
                    $bs_idx(billing_scope, bucket_ts_ms, row_key)
                ],
            }
        }
    };
}

define_rollup_table!(
    UsageRollup1mRecord,
    "usage_rollup_1m",
    idx_usage_rollup_1m_ts,
    idx_usage_rollup_1m_bucket_ts,
    idx_usage_rollup_1m_agent_ts,
    idx_usage_rollup_1m_provider_ts,
    idx_usage_rollup_1m_store_uid_ts,
    idx_usage_rollup_1m_billing_ts
);
define_rollup_table!(
    UsageRollup1hRecord,
    "usage_rollup_1h",
    idx_usage_rollup_1h_ts,
    idx_usage_rollup_1h_bucket_ts,
    idx_usage_rollup_1h_agent_ts,
    idx_usage_rollup_1h_provider_ts,
    idx_usage_rollup_1h_store_uid_ts,
    idx_usage_rollup_1h_billing_ts
);
define_rollup_table!(
    UsageRollup1dRecord,
    "usage_rollup_1d",
    idx_usage_rollup_1d_ts,
    idx_usage_rollup_1d_bucket_ts,
    idx_usage_rollup_1d_agent_ts,
    idx_usage_rollup_1d_provider_ts,
    idx_usage_rollup_1d_store_uid_ts,
    idx_usage_rollup_1d_billing_ts
);

/// Unified in-memory representation of a row from `usage_rollup_{1m,1h,1d}`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageRollupRow {
    pub row_key: String,
    pub bucket_ts_ms: i64,
    pub provider: String,
    pub endpoint: String,
    pub bucket_key: String,
    pub rollup_group: Option<String>,
    pub model: String,
    pub context_tier: String,
    pub service_tier: Option<String>,
    pub source_id: String,
    pub host: String,
    pub agent_id: String,
    pub role: Option<String>,
    pub token_job: Option<String>,
    pub store_uid: Option<String>,
    pub initiating_principal: Option<String>,
    pub controller_principal: Option<String>,
    pub billing_scope: Option<String>,
    pub http_attempts: i64,
    pub completed_turns: i64,
    pub errors_429: i64,
    pub errors_other: i64,
    pub requests_429_tracked: i64,
    pub latency_count: i64,
    pub latency_sum_ms: i64,
    pub latency_min_ms: Option<i64>,
    pub latency_max_ms: Option<i64>,
    pub ttft_count: i64,
    pub ttft_sum_ms: i64,
    pub ttft_min_ms: Option<i64>,
    pub ttft_max_ms: Option<i64>,
    pub input_uncached: i64,
    pub cache_read: i64,
    pub cache_write_5m: i64,
    pub cache_write_1h: i64,
    pub cache_write_other: i64,
    pub input_tool_use: i64,
    pub output_visible: i64,
    pub output_thought: i64,
    pub billed_usd: f64,
    pub shadow_usd: f64,
    pub weighted_units: f64,
    pub unpriced_requests: i64,
    pub calls_in_long_tier: i64,
    pub calls_above_80pct_ctx: i64,
    pub context_in_count: i64,
    pub context_in_sum: i64,
    pub context_in_min: Option<i64>,
    pub context_in_max: Option<i64>,
    pub last_ts_ms: i64,
    pub store_local_requests: i64,
    pub latency_hist: [u64; HIST_BINS],
    pub ttft_hist: [u64; HIST_BINS],
    pub context_in_hist: [u64; HIST_BINS],
}

macro_rules! impl_rollup_conv {
    ($rec:ident) => {
        impl From<$rec> for UsageRollupRow {
            fn from(r: $rec) -> Self {
                Self {
                    row_key: r.row_key,
                    bucket_ts_ms: r.bucket_ts_ms,
                    provider: r.provider,
                    endpoint: r.endpoint,
                    bucket_key: r.bucket_key,
                    rollup_group: r.rollup_group,
                    model: r.model,
                    context_tier: r.context_tier,
                    service_tier: r.service_tier,
                    source_id: r.source_id,
                    host: r.host,
                    agent_id: r.agent_id,
                    role: r.role,
                    token_job: r.token_job,
                    store_uid: r.store_uid,
                    initiating_principal: r.initiating_principal,
                    controller_principal: r.controller_principal,
                    billing_scope: r.billing_scope,
                    http_attempts: r.http_attempts,
                    completed_turns: r.completed_turns,
                    errors_429: r.errors_429,
                    errors_other: r.errors_other,
                    requests_429_tracked: r.requests_429_tracked,
                    latency_count: r.latency_count,
                    latency_sum_ms: r.latency_sum_ms,
                    latency_min_ms: r.latency_min_ms,
                    latency_max_ms: r.latency_max_ms,
                    ttft_count: r.ttft_count,
                    ttft_sum_ms: r.ttft_sum_ms,
                    ttft_min_ms: r.ttft_min_ms,
                    ttft_max_ms: r.ttft_max_ms,
                    input_uncached: r.input_uncached,
                    cache_read: r.cache_read,
                    cache_write_5m: r.cache_write_5m,
                    cache_write_1h: r.cache_write_1h,
                    cache_write_other: r.cache_write_other,
                    input_tool_use: r.input_tool_use,
                    output_visible: r.output_visible,
                    output_thought: r.output_thought,
                    billed_usd: r.billed_usd,
                    shadow_usd: r.shadow_usd,
                    weighted_units: r.weighted_units,
                    unpriced_requests: r.unpriced_requests,
                    calls_in_long_tier: r.calls_in_long_tier,
                    calls_above_80pct_ctx: r.calls_above_80pct_ctx,
                    context_in_count: r.context_in_count,
                    context_in_sum: r.context_in_sum,
                    context_in_min: r.context_in_min,
                    context_in_max: r.context_in_max,
                    last_ts_ms: r.last_ts_ms,
                    store_local_requests: r.store_local_requests,
                    latency_hist: value_to_hist(&r.latency_hist),
                    ttft_hist: value_to_hist(&r.ttft_hist),
                    context_in_hist: value_to_hist(&r.context_in_hist),
                }
            }
        }
        impl From<UsageRollupRow> for $rec {
            fn from(r: UsageRollupRow) -> Self {
                Self {
                    row_key: r.row_key,
                    bucket_ts_ms: r.bucket_ts_ms,
                    provider: r.provider,
                    endpoint: r.endpoint,
                    bucket_key: r.bucket_key,
                    rollup_group: r.rollup_group,
                    model: r.model,
                    context_tier: r.context_tier,
                    service_tier: r.service_tier,
                    source_id: r.source_id,
                    host: r.host,
                    agent_id: r.agent_id,
                    role: r.role,
                    token_job: r.token_job,
                    store_uid: r.store_uid,
                    initiating_principal: r.initiating_principal,
                    controller_principal: r.controller_principal,
                    billing_scope: r.billing_scope,
                    http_attempts: r.http_attempts,
                    completed_turns: r.completed_turns,
                    errors_429: r.errors_429,
                    errors_other: r.errors_other,
                    requests_429_tracked: r.requests_429_tracked,
                    latency_count: r.latency_count,
                    latency_sum_ms: r.latency_sum_ms,
                    latency_min_ms: r.latency_min_ms,
                    latency_max_ms: r.latency_max_ms,
                    ttft_count: r.ttft_count,
                    ttft_sum_ms: r.ttft_sum_ms,
                    ttft_min_ms: r.ttft_min_ms,
                    ttft_max_ms: r.ttft_max_ms,
                    input_uncached: r.input_uncached,
                    cache_read: r.cache_read,
                    cache_write_5m: r.cache_write_5m,
                    cache_write_1h: r.cache_write_1h,
                    cache_write_other: r.cache_write_other,
                    input_tool_use: r.input_tool_use,
                    output_visible: r.output_visible,
                    output_thought: r.output_thought,
                    billed_usd: r.billed_usd,
                    shadow_usd: r.shadow_usd,
                    weighted_units: r.weighted_units,
                    unpriced_requests: r.unpriced_requests,
                    calls_in_long_tier: r.calls_in_long_tier,
                    calls_above_80pct_ctx: r.calls_above_80pct_ctx,
                    context_in_count: r.context_in_count,
                    context_in_sum: r.context_in_sum,
                    context_in_min: r.context_in_min,
                    context_in_max: r.context_in_max,
                    last_ts_ms: r.last_ts_ms,
                    store_local_requests: r.store_local_requests,
                    latency_hist: hist_to_value(&r.latency_hist),
                    ttft_hist: hist_to_value(&r.ttft_hist),
                    context_in_hist: hist_to_value(&r.context_in_hist),
                }
            }
        }
    };
}

impl_rollup_conv!(UsageRollup1mRecord);
impl_rollup_conv!(UsageRollup1hRecord);
impl_rollup_conv!(UsageRollup1dRecord);

impl UsageRollupRow {
    pub fn total_input_tokens(&self) -> u64 {
        (self.input_uncached.max(0) as u64)
            .saturating_add(self.cache_read.max(0) as u64)
            .saturating_add(self.cache_write_5m.max(0) as u64)
            .saturating_add(self.cache_write_1h.max(0) as u64)
            .saturating_add(self.cache_write_other.max(0) as u64)
            .saturating_add(self.input_tool_use.max(0) as u64)
    }

    pub fn is_empty(&self) -> bool {
        self.http_attempts <= 0
            && self.completed_turns <= 0
            && self.errors_429 <= 0
            && self.errors_other <= 0
            && self.requests_429_tracked <= 0
            && self.latency_count <= 0
            && self.ttft_count <= 0
            && self.context_in_count <= 0
            && self.total_input_tokens() == 0
            && self.output_visible <= 0
            && self.output_thought <= 0
            && self.billed_usd <= 0.0
            && self.shadow_usd <= 0.0
            && self.weighted_units <= 0.0
            && self.store_local_requests <= 0
    }
}

/// 18-field bounded-cardinality dimension key for `usage_rollup_{1m,1h,1d}`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RollupDimKey {
    pub bucket_ts_ms: i64,
    pub provider: String,
    pub endpoint: String,
    pub bucket_key: String,
    pub rollup_group: Option<String>,
    pub model: String,
    pub context_tier: String,
    pub service_tier: Option<String>,
    pub source_id: String,
    pub host: String,
    pub agent_id: String,
    pub role: Option<String>,
    pub token_job: Option<String>,
    pub store_local: bool,
    pub store_uid: Option<String>,
    pub initiating_principal: Option<String>,
    pub controller_principal: Option<String>,
    pub billing_scope: Option<String>,
}

impl RollupDimKey {
    pub fn row_key(&self, tier: RollupTier) -> String {
        let mut h = Sha256::new();
        let mut feed = |tag: &str, v: &str| {
            h.update(tag.as_bytes());
            h.update(b":");
            h.update(v.len().to_string().as_bytes());
            h.update(b":");
            h.update(v.as_bytes());
            h.update(b"|");
        };
        feed("t", tier.tag());
        feed("ts", &self.bucket_ts_ms.to_string());
        feed("p", &self.provider);
        feed("e", &self.endpoint);
        feed("b", &self.bucket_key);
        feed("rg", self.rollup_group.as_deref().unwrap_or("\x01NONE"));
        feed("m", &self.model);
        feed("ct", &self.context_tier);
        feed("st", self.service_tier.as_deref().unwrap_or("\x01NONE"));
        feed("s", &self.source_id);
        feed("h", &self.host);
        feed("a", &self.agent_id);
        feed("r", self.role.as_deref().unwrap_or("\x01NONE"));
        feed("tj", self.token_job.as_deref().unwrap_or("\x01NONE"));
        feed("sl", if self.store_local { "1" } else { "0" });
        if self.store_uid.is_some()
            || self.initiating_principal.is_some()
            || self.controller_principal.is_some()
            || self.billing_scope.is_some()
        {
            feed("su", self.store_uid.as_deref().unwrap_or("\x01NONE"));
            feed(
                "ip",
                self.initiating_principal.as_deref().unwrap_or("\x01NONE"),
            );
            feed(
                "cp",
                self.controller_principal.as_deref().unwrap_or("\x01NONE"),
            );
            feed("bs", self.billing_scope.as_deref().unwrap_or("\x01NONE"));
        }
        hex::encode(h.finalize())
    }

    pub fn from_event(ev: &UsageEvent, tier: RollupTier) -> Self {
        let model_trim = ev.target.model.trim();
        let ag_trim = ev.provenance.agent_id.trim();
        Self {
            bucket_ts_ms: tier.bucket_ts_ms(ev.ts_ms),
            provider: ev.target.provider.trim().to_string(),
            endpoint: ev.target.endpoint.trim().to_string(),
            bucket_key: ev.target.bucket_key.trim().to_string(),
            rollup_group: ev
                .target
                .rollup_group
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            model: if model_trim.is_empty() { "unknown".into() } else { model_trim.to_string() },
            context_tier: ev.target.context_tier.as_str().to_string(),
            service_tier: ev
                .target
                .service_tier
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            source_id: canonical_usage_source(ev),
            host: ev.provenance.host.trim().to_string(),
            agent_id: if ag_trim.is_empty() { "unknown".into() } else { ag_trim.to_string() },
            role: ev
                .provenance
                .role
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            token_job: Some(ev.effective_token_job().as_str().to_string()),
            store_local: is_store_local_event(ev),
            store_uid: None,
            initiating_principal: None,
            controller_principal: None,
            billing_scope: None,
        }
    }

    pub fn from_attributed_event(ev: &AttributedUsageEvent, tier: RollupTier) -> Self {
        let mut out = Self::from_event(&ev.event, tier);
        let attr = ev.attribution.clone().normalized();
        out.store_uid = attr.store_uid;
        out.initiating_principal = attr.initiating_principal;
        out.controller_principal = attr.controller_principal;
        out.billing_scope = attr.billing_scope.map(|b| b.as_str().to_string());
        out
    }
}

pub fn is_store_local_event(ev: &UsageEvent) -> bool {
    ev.provenance.source_kind == SourceKind::LiveTurn
        || matches!(
            ev.provenance.source_id.as_str(),
            "backfill_trace" | "backfill_telemetry" | "backfill_traj"
        )
        || (ev.provenance.source_kind == SourceKind::LegacyBackfill
            && canonical_usage_source(ev) == "impromptu")
}

#[derive(Default)]
struct HistAccDelta {
    add_samples: Vec<u64>,
    sub_samples: Vec<u64>,
    count_delta: i64,
    sum_delta: i64,
    bins_add: [u64; HIST_BINS],
    bins_sub: [u64; HIST_BINS],
}

impl HistAccDelta {
    fn record(&mut self, edges: &[u64; HIST_BINS], val: u64, sign: i8) {
        let idx = hist_bin_index(edges, val);
        let clamped = i64::try_from(val).unwrap_or(i64::MAX);
        if sign >= 0 {
            self.count_delta += 1;
            self.sum_delta = self.sum_delta.saturating_add(clamped);
            self.bins_add[idx] += 1;
            self.add_samples.push(val);
        } else {
            self.count_delta -= 1;
            self.sum_delta = self.sum_delta.saturating_sub(clamped);
            self.bins_sub[idx] += 1;
            self.sub_samples.push(val);
        }
    }

    fn apply_to(
        &self,
        edges: &[u64; HIST_BINS],
        count: &mut i64,
        sum: &mut i64,
        min_opt: &mut Option<i64>,
        max_opt: &mut Option<i64>,
        hist: &mut [u64; HIST_BINS],
    ) {
        let had_prior = *count > 0;
        let old_min = *min_opt;
        let old_max = *max_opt;
        *count = (*count + self.count_delta).max(0);
        *sum = (*sum + self.sum_delta).max(0);
        for (i, slot) in hist.iter_mut().enumerate() {
            *slot = slot
                .saturating_add(self.bins_add[i])
                .saturating_sub(self.bins_sub[i]);
        }
        if *count <= 0 {
            *min_opt = None;
            *max_opt = None;
            return;
        }

        let added_min = self.add_samples.iter().copied().min();
        let added_max = self.add_samples.iter().copied().max();
        let removed_hit_min = old_min.is_some_and(|om| {
            self.sub_samples
                .iter()
                .any(|&sv| i64::try_from(sv).unwrap_or(i64::MAX) <= om)
        });
        let removed_hit_max = old_max.is_some_and(|ox| {
            self.sub_samples
                .iter()
                .any(|&sv| i64::try_from(sv).unwrap_or(i64::MAX) >= ox)
        });

        let mut next_min = old_min;
        if removed_hit_min || (had_prior && next_min.is_none()) {
            if let Some(first_bin) = hist.iter().position(|&c| c > 0) {
                next_min = Some(
                    if let Some(am) = added_min.filter(|&v| {
                        hist_bin_index(edges, v) == first_bin && hist[first_bin] == 1
                    }) {
                        i64::try_from(am).unwrap_or(i64::MAX)
                    } else {
                        edges[first_bin] as i64
                    },
                );
            }
        }
        if let Some(am) = added_min {
            let am_i = i64::try_from(am).unwrap_or(i64::MAX);
            next_min = Some(next_min.map_or(am_i, |m| m.min(am_i)));
        }

        let mut next_max = old_max;
        if removed_hit_max || (had_prior && next_max.is_none()) {
            if let Some(last_bin) = hist.iter().rposition(|&c| c > 0) {
                next_max = Some(
                    if let Some(ax) = added_max.filter(|&v| {
                        hist_bin_index(edges, v) == last_bin && hist[last_bin] == 1
                    }) {
                        i64::try_from(ax).unwrap_or(i64::MAX)
                    } else if last_bin + 1 < HIST_BINS {
                        edges[last_bin + 1].saturating_sub(1) as i64
                    } else {
                        edges[last_bin] as i64
                    },
                );
            }
        }
        if let Some(ax) = added_max {
            let ax_i = i64::try_from(ax).unwrap_or(i64::MAX);
            next_max = Some(next_max.map_or(ax_i, |m| m.max(ax_i)));
        }

        if let (Some(mn), Some(mx)) = (next_min, next_max) {
            if mn > mx {
                next_max = Some(mn);
            }
        }
        *min_opt = next_min;
        *max_opt = next_max;
    }
}

struct RollupRowDelta {
    dim: RollupDimKey,
    http_attempts: i64,
    completed_turns: i64,
    errors_429: i64,
    errors_other: i64,
    requests_429_tracked: i64,
    input_uncached: i64,
    cache_read: i64,
    cache_write_5m: i64,
    cache_write_1h: i64,
    cache_write_other: i64,
    input_tool_use: i64,
    output_visible: i64,
    output_thought: i64,
    billed_usd: f64,
    shadow_usd: f64,
    weighted_units: f64,
    unpriced_requests: i64,
    calls_in_long_tier: i64,
    calls_above_80pct_ctx: i64,
    max_ts_ms: i64,
    store_local_requests: i64,
    latency: HistAccDelta,
    ttft: HistAccDelta,
    context_in: HistAccDelta,
}

impl RollupRowDelta {
    fn new(dim: RollupDimKey) -> Self {
        Self {
            dim,
            http_attempts: 0,
            completed_turns: 0,
            errors_429: 0,
            errors_other: 0,
            requests_429_tracked: 0,
            input_uncached: 0,
            cache_read: 0,
            cache_write_5m: 0,
            cache_write_1h: 0,
            cache_write_other: 0,
            input_tool_use: 0,
            output_visible: 0,
            output_thought: 0,
            billed_usd: 0.0,
            shadow_usd: 0.0,
            weighted_units: 0.0,
            unpriced_requests: 0,
            calls_in_long_tier: 0,
            calls_above_80pct_ctx: 0,
            max_ts_ms: 0,
            store_local_requests: 0,
            latency: HistAccDelta::default(),
            ttft: HistAccDelta::default(),
            context_in: HistAccDelta::default(),
        }
    }

    fn apply_event(&mut self, ev: &UsageEvent, sign: i8) {
        let s = i64::from(sign);
        let sf = f64::from(sign);
        let i64_u = |v: u64| i64::try_from(v).unwrap_or(i64::MAX);
        self.http_attempts += s * i64_u(ev.outcome.http_attempts);
        self.completed_turns += s * i64_u(ev.outcome.completed_turns);
        self.errors_429 += s * i64_u(ev.outcome.errors_429);
        self.errors_other += s * i64_u(ev.outcome.errors_other);
        self.requests_429_tracked += s * i64_u(ev.outcome.requests_429_tracked);
        if is_store_local_event(ev) {
            self.store_local_requests +=
                s * i64_u(ev.outcome.http_attempts.max(ev.outcome.errors_429));
        }

        let tin_opt = ev.tokens.as_ref().and_then(|t| t.context_tier_input());
        if let Some(ref tok) = ev.tokens {
            self.input_uncached += s * i64_u(tok.input_uncached.unwrap_or(0));
            self.cache_read += s * i64_u(tok.cache_read.unwrap_or(0));
            self.cache_write_5m += s * i64_u(tok.cache_write_5m.unwrap_or(0));
            self.cache_write_1h += s * i64_u(tok.cache_write_1h.unwrap_or(0));
            self.cache_write_other += s * i64_u(tok.cache_write_other.unwrap_or(0));
            self.input_tool_use += s * i64_u(tok.input_tool_use.unwrap_or(0));
            self.output_visible += s * i64_u(tok.output_visible.unwrap_or(0));
            self.output_thought += s * i64_u(tok.output_thought.unwrap_or(0));
            if let Some(tin) = tin_opt {
                if tin > 0 || ev.outcome.completed_turns > 0 {
                    self.context_in.record(&CONTEXT_IN_HIST_EDGES, tin, sign);
                }
            }
        }

        if let Some(ref cost) = ev.cost {
            self.billed_usd += sf * cost.billed_usd.unwrap_or(0.0);
            self.shadow_usd += sf * cost.shadow_usd.unwrap_or(0.0);
            self.weighted_units += sf
                * cost
                    .weighted_units
                    .as_ref()
                    .map_or(0.0, |w| w.value);
        }
        let has_any_usd = ev
            .cost
            .as_ref()
            .is_some_and(|c| c.billed_usd.is_some() || c.shadow_usd.is_some());
        if ev.outcome.completed_turns > 0 && !has_any_usd {
            self.unpriced_requests += s * i64_u(ev.outcome.completed_turns);
        }

        let call_units = ev
            .outcome
            .completed_turns
            .max(u64::from(ev.tokens.is_some()));
        let in_long = ev.target.context_tier == ContextTier::Long
            || ev
                .target
                .tier_cutoff_tokens
                .zip(tin_opt)
                .is_some_and(|(cutoff, tin)| cutoff > 0 && tin > cutoff);
        if in_long {
            self.calls_in_long_tier += s * i64_u(call_units);
        }
        if ev
            .target
            .tier_cutoff_tokens
            .zip(tin_opt)
            .is_some_and(|(cutoff, tin)| cutoff > 0 && tin.saturating_mul(100) >= cutoff.saturating_mul(80))
        {
            self.calls_above_80pct_ctx += s * i64_u(call_units);
        }

        if let Some(lat) = ev.outcome.latency_ms {
            self.latency.record(&LATENCY_HIST_EDGES, lat, sign);
        }
        if let Some(ttft) = ev.outcome.ttft_ms {
            self.ttft.record(&LATENCY_HIST_EDGES, ttft, sign);
        }
        if sign >= 0 && ev.ts_ms > self.max_ts_ms {
            self.max_ts_ms = ev.ts_ms;
        }
    }

    fn apply_into_row(&self, row: &mut UsageRollupRow) {
        row.http_attempts = (row.http_attempts + self.http_attempts).max(0);
        row.completed_turns = (row.completed_turns + self.completed_turns).max(0);
        row.errors_429 = (row.errors_429 + self.errors_429).max(0);
        row.errors_other = (row.errors_other + self.errors_other).max(0);
        row.requests_429_tracked = (row.requests_429_tracked + self.requests_429_tracked).max(0);
        row.input_uncached = (row.input_uncached + self.input_uncached).max(0);
        row.cache_read = (row.cache_read + self.cache_read).max(0);
        row.cache_write_5m = (row.cache_write_5m + self.cache_write_5m).max(0);
        row.cache_write_1h = (row.cache_write_1h + self.cache_write_1h).max(0);
        row.cache_write_other = (row.cache_write_other + self.cache_write_other).max(0);
        row.input_tool_use = (row.input_tool_use + self.input_tool_use).max(0);
        row.output_visible = (row.output_visible + self.output_visible).max(0);
        row.output_thought = (row.output_thought + self.output_thought).max(0);
        row.billed_usd = (row.billed_usd + self.billed_usd).max(0.0);
        row.shadow_usd = (row.shadow_usd + self.shadow_usd).max(0.0);
        row.weighted_units = (row.weighted_units + self.weighted_units).max(0.0);
        row.unpriced_requests = (row.unpriced_requests + self.unpriced_requests).max(0);
        row.calls_in_long_tier = (row.calls_in_long_tier + self.calls_in_long_tier).max(0);
        row.calls_above_80pct_ctx =
            (row.calls_above_80pct_ctx + self.calls_above_80pct_ctx).max(0);
        row.store_local_requests = (row.store_local_requests + self.store_local_requests).max(0);
        if self.max_ts_ms > row.last_ts_ms {
            row.last_ts_ms = self.max_ts_ms;
        }
        self.latency.apply_to(
            &LATENCY_HIST_EDGES,
            &mut row.latency_count,
            &mut row.latency_sum_ms,
            &mut row.latency_min_ms,
            &mut row.latency_max_ms,
            &mut row.latency_hist,
        );
        self.ttft.apply_to(
            &LATENCY_HIST_EDGES,
            &mut row.ttft_count,
            &mut row.ttft_sum_ms,
            &mut row.ttft_min_ms,
            &mut row.ttft_max_ms,
            &mut row.ttft_hist,
        );
        self.context_in.apply_to(
            &CONTEXT_IN_HIST_EDGES,
            &mut row.context_in_count,
            &mut row.context_in_sum,
            &mut row.context_in_min,
            &mut row.context_in_max,
            &mut row.context_in_hist,
        );
    }

    fn new_row(&self, row_key: String) -> UsageRollupRow {
        let mut row = UsageRollupRow {
            row_key,
            bucket_ts_ms: self.dim.bucket_ts_ms,
            provider: self.dim.provider.clone(),
            endpoint: self.dim.endpoint.clone(),
            bucket_key: self.dim.bucket_key.clone(),
            rollup_group: self.dim.rollup_group.clone(),
            model: self.dim.model.clone(),
            context_tier: self.dim.context_tier.clone(),
            service_tier: self.dim.service_tier.clone(),
            source_id: self.dim.source_id.clone(),
            host: self.dim.host.clone(),
            agent_id: self.dim.agent_id.clone(),
            role: self.dim.role.clone(),
            token_job: self.dim.token_job.clone(),
            store_uid: self.dim.store_uid.clone(),
            initiating_principal: self.dim.initiating_principal.clone(),
            controller_principal: self.dim.controller_principal.clone(),
            billing_scope: self.dim.billing_scope.clone(),
            ..Default::default()
        };
        self.apply_into_row(&mut row);
        row
    }
}

pub fn ensure_usage_rollup_tables(target: &dyn StoreBackend) -> Result<(), String> {
    target.ensure_record_table::<UsageRollup1mRecord>()?;
    target.ensure_record_table::<UsageRollup1hRecord>()?;
    target.ensure_record_table::<UsageRollup1dRecord>()?;
    Ok(())
}

fn fetch_rollup_rows_by_keys(
    target: &dyn StoreBackend,
    tier: RollupTier,
    keys: &[String],
) -> Result<HashMap<String, (UsageRollupRow, u64)>, String> {
    let mut out = HashMap::with_capacity(keys.len());
    for chunk in keys.chunks(400) {
        let filters = Filter::is_in("row_key", chunk.iter().cloned());
        let q = TableQuery::new().filter(filters).limit(chunk.len());
        match tier {
            RollupTier::M1 => {
                for r in target.table_query_versioned::<UsageRollup1mRecord>(q)? {
                    let rk = r.record.row_key.clone();
                    out.insert(rk, (r.record.into(), r.version));
                }
            }
            RollupTier::H1 => {
                for r in target.table_query_versioned::<UsageRollup1hRecord>(q)? {
                    let rk = r.record.row_key.clone();
                    out.insert(rk, (r.record.into(), r.version));
                }
            }
            RollupTier::D1 => {
                for r in target.table_query_versioned::<UsageRollup1dRecord>(q)? {
                    let rk = r.record.row_key.clone();
                    out.insert(rk, (r.record.into(), r.version));
                }
            }
        }
    }
    Ok(out)
}

fn rollup_commit_put(tier: RollupTier, actor: &str, row: UsageRollupRow) -> Result<CommitOp, String> {
    match tier {
        RollupTier::M1 => {
            CommitOp::table_put::<UsageRollup1mRecord>(actor, &UsageRollup1mRecord::from(row), true)
        }
        RollupTier::H1 => {
            CommitOp::table_put::<UsageRollup1hRecord>(actor, &UsageRollup1hRecord::from(row), true)
        }
        RollupTier::D1 => {
            CommitOp::table_put::<UsageRollup1dRecord>(actor, &UsageRollup1dRecord::from(row), true)
        }
    }
}

fn rollup_commit_delete(tier: RollupTier, actor: &str, row_key: String) -> CommitOp {
    match tier {
        RollupTier::M1 => CommitOp::table_delete::<UsageRollup1mRecord>(actor, row_key, true),
        RollupTier::H1 => CommitOp::table_delete::<UsageRollup1hRecord>(actor, row_key, true),
        RollupTier::D1 => CommitOp::table_delete::<UsageRollup1dRecord>(actor, row_key, true),
    }
}

/// Builds transactional `(1m, 1h, 1d)` rollup `Precondition::TableVersion` guards and `CommitOp`s
/// for a batch of `(superseded_old, new_winner)` event transitions inside the same `telemetry.db` /
/// `Store` transaction, preventing lost updates and double-decrements under concurrent writers.
pub fn build_rollup_commit_ops(
    target: &dyn StoreBackend,
    actor: &str,
    transitions: &[(Option<&UsageEvent>, Option<&UsageEvent>)],
) -> Result<(Vec<Precondition>, Vec<CommitOp>), String> {
    let wrapped: Vec<(Option<AttributedUsageEvent>, Option<AttributedUsageEvent>)> = transitions
        .iter()
        .map(|(o, n)| {
            (
                o.cloned().map(AttributedUsageEvent::from_event),
                n.cloned().map(AttributedUsageEvent::from_event),
            )
        })
        .collect();
    let refs: Vec<(Option<&AttributedUsageEvent>, Option<&AttributedUsageEvent>)> =
        wrapped.iter().map(|(o, n)| (o.as_ref(), n.as_ref())).collect();
    build_attributed_rollup_commit_ops(target, actor, &refs)
}

/// Attributed variant of [`build_rollup_commit_ops`] preserving `(store_uid,
/// initiating_principal, controller_principal, billing_scope)` dimensions across `1m`/`1h`/`1d`
/// rollups.
pub fn build_attributed_rollup_commit_ops(
    target: &dyn StoreBackend,
    actor: &str,
    transitions: &[(Option<&AttributedUsageEvent>, Option<&AttributedUsageEvent>)],
) -> Result<(Vec<Precondition>, Vec<CommitOp>), String> {
    if transitions.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let mut pres = Vec::new();
    let mut ops = Vec::new();
    for tier in RollupTier::ALL {
        let mut deltas: BTreeMap<String, RollupRowDelta> = BTreeMap::new();
        for (old_opt, new_opt) in transitions {
            if let Some(old_ev) = old_opt {
                let dim = RollupDimKey::from_attributed_event(old_ev, tier);
                let rk = dim.row_key(tier);
                deltas
                    .entry(rk)
                    .or_insert_with(|| RollupRowDelta::new(dim))
                    .apply_event(&old_ev.event, -1);
            }
            if let Some(new_ev) = new_opt {
                let dim = RollupDimKey::from_attributed_event(new_ev, tier);
                let rk = dim.row_key(tier);
                deltas
                    .entry(rk)
                    .or_insert_with(|| RollupRowDelta::new(dim))
                    .apply_event(&new_ev.event, 1);
            }
        }
        if deltas.is_empty() {
            continue;
        }
        let keys: Vec<String> = deltas.keys().cloned().collect();
        let mut existing = fetch_rollup_rows_by_keys(target, tier, &keys)?;
        for (rk, delta) in deltas {
            match existing.remove(&rk) {
                Some((mut row, ver)) => {
                    pres.push(Precondition::TableVersion {
                        table: tier.table_name().into(),
                        pk: SqlVal::Text(rk.clone()),
                        expected: ver,
                    });
                    delta.apply_into_row(&mut row);
                    if row.is_empty() {
                        ops.push(rollup_commit_delete(tier, actor, rk));
                    } else {
                        ops.push(rollup_commit_put(tier, actor, row)?);
                    }
                }
                None => {
                    let row = delta.new_row(rk.clone());
                    if !row.is_empty() {
                        pres.push(Precondition::TableVersion {
                            table: tier.table_name().into(),
                            pk: SqlVal::Text(rk),
                            expected: 0,
                        });
                        ops.push(rollup_commit_put(tier, actor, row)?);
                    }
                }
            }
        }
    }
    Ok((pres, ops))
}

/// Queries versioned rollup rows from `tier` for `[since_bucket_ts_ms, until_bucket_ts_ms]`
/// using keyset pagination ordered by `(bucket_ts_ms, row_key)`.
pub fn query_rollup_tier_rows_versioned(
    target: &dyn StoreBackend,
    tier: RollupTier,
    since_bucket_ts_ms: i64,
    until_bucket_ts_ms: Option<i64>,
) -> Result<Vec<(UsageRollupRow, u64)>, String> {
    let mut out = Vec::new();
    let mut cursor_ts = since_bucket_ts_ms.max(0);
    let mut prev_key: Option<(i64, String)> = None;
    loop {
        if until_bucket_ts_ms.is_some_and(|u| cursor_ts > u) {
            break;
        }
        let mut tq = TableQuery::new()
            .filter(Filter::gte("bucket_ts_ms", cursor_ts))
            .order_by(OrderBy::asc("bucket_ts_ms"))
            .order_by(OrderBy::asc("row_key"))
            .limit(STORE_QUERY_PAGE_LIMIT);
        if let Some(until) = until_bucket_ts_ms {
            tq = tq.filter(Filter::lte("bucket_ts_ms", until));
        }
        let batch: Vec<(UsageRollupRow, u64)> = match tier {
            RollupTier::M1 => target
                .try_table_query_versioned::<UsageRollup1mRecord>(tq)?
                .into_iter()
                .map(|v| (v.record.into(), v.version))
                .collect(),
            RollupTier::H1 => target
                .try_table_query_versioned::<UsageRollup1hRecord>(tq)?
                .into_iter()
                .map(|v| (v.record.into(), v.version))
                .collect(),
            RollupTier::D1 => target
                .try_table_query_versioned::<UsageRollup1dRecord>(tq)?
                .into_iter()
                .map(|v| (v.record.into(), v.version))
                .collect(),
        };
        let raw_len = batch.len();
        if raw_len == 0 {
            break;
        }
        let last_key = batch.last().map(|(r, _)| (r.bucket_ts_ms, r.row_key.clone()));
        let mut appended = 0usize;
        for (r, ver) in batch {
            if prev_key
                .as_ref()
                .is_some_and(|(pt, pk)| (r.bucket_ts_ms, r.row_key.as_str()) <= (*pt, pk.as_str()))
            {
                continue;
            }
            out.push((r, ver));
            appended += 1;
        }
        if raw_len < STORE_QUERY_PAGE_LIMIT {
            break;
        }
        let Some((lts, lpk)) = last_key else {
            break;
        };
        if appended == 0 {
            // Drain remaining rows sharing `lts` before advancing `cursor_ts`.
            let mut eq_pk = lpk;
            loop {
                let eq_q = TableQuery::new()
                    .filter(Filter::eq("bucket_ts_ms", lts))
                    .filter(Filter::gt("row_key", eq_pk.as_str()))
                    .order_by(OrderBy::asc("row_key"))
                    .limit(STORE_QUERY_PAGE_LIMIT);
                let eq_batch: Vec<(UsageRollupRow, u64)> = match tier {
                    RollupTier::M1 => target
                        .table_query_versioned::<UsageRollup1mRecord>(eq_q)?
                        .into_iter()
                        .map(|v| (v.record.into(), v.version))
                        .collect(),
                    RollupTier::H1 => target
                        .table_query_versioned::<UsageRollup1hRecord>(eq_q)?
                        .into_iter()
                        .map(|v| (v.record.into(), v.version))
                        .collect(),
                    RollupTier::D1 => target
                        .table_query_versioned::<UsageRollup1dRecord>(eq_q)?
                        .into_iter()
                        .map(|v| (v.record.into(), v.version))
                        .collect(),
                };
                let elen = eq_batch.len();
                if let Some((last, _)) = eq_batch.last() {
                    eq_pk = last.row_key.clone();
                }
                out.extend(eq_batch);
                if elen < STORE_QUERY_PAGE_LIMIT {
                    break;
                }
            }
            cursor_ts = lts.saturating_add(1);
            prev_key = None;
        } else {
            cursor_ts = lts;
            prev_key = Some((lts, lpk));
        }
    }
    Ok(out)
}

/// Queries rollup rows from `tier` for `[since_bucket_ts_ms, until_bucket_ts_ms]` using keyset
/// pagination ordered by `(bucket_ts_ms, row_key)`.
pub fn query_rollup_tier_rows(
    target: &dyn StoreBackend,
    tier: RollupTier,
    since_bucket_ts_ms: i64,
    until_bucket_ts_ms: Option<i64>,
) -> Result<Vec<UsageRollupRow>, String> {
    Ok(query_rollup_tier_rows_versioned(target, tier, since_bucket_ts_ms, until_bucket_ts_ms)?
        .into_iter()
        .map(|(r, _)| r)
        .collect())
}

fn scan_raw_attributed_usage_events_range<F>(
    target: &dyn StoreBackend,
    since_ms: i64,
    until_excl_ms: Option<i64>,
    on_event: F,
) -> Result<(), String>
where
    F: FnMut(AttributedUsageEvent) -> Result<(), String>,
{
    let until_ms = match until_excl_ms {
        Some(u) if u <= 0 => return Ok(()),
        Some(u) => Some(u - 1),
        None => None,
    };
    let q = UsageEventQuery {
        since_ms,
        until_ms,
        ..Default::default()
    };
    scan_usage_events_on_target_attributed(target, &q, ScanOrder::Asc, None, None, on_event)
}

/// Outcome of a single bounded [`rollup_backfill_step`] / [`rollup_backfill_step_paced`] slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RollupBackfillStep {
    /// All historical `usage_events` rows are materialized in `usage_rollup_{1m,1h,1d}`.
    Complete,
    /// Materialized one occupied 1-hour slice; `frontier_ts_ms` is the remaining exclusive upper bound.
    Advanced {
        frontier_ts_ms: i64,
        rows_written: usize,
    },
    /// Another in-process backfill step is already running against this store.
    Busy,
    /// Stopped cooperatively before completing the slice because `cancel` was set.
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackfillCursorState {
    Pending {
        frontier_ts_ms: i64,
        rows_written: i64,
    },
    Complete {
        rows_written: i64,
    },
}

const BACKFILL_STATE_COMPLETE_INODE: i64 = 1;
const BACKFILL_STATE_PENDING_INODE: i64 = 0;
const MAX_BACKFILL_CACHE_ENTRIES: usize = 256;

impl BackfillCursorState {
    fn from_cursor(row: &UsageSourceCursor) -> Self {
        if row.inode == BACKFILL_STATE_COMPLETE_INODE || row.mtime_ms <= 0 {
            Self::Complete {
                rows_written: row.processed_count.max(0),
            }
        } else {
            Self::Pending {
                frontier_ts_ms: row.mtime_ms,
                rows_written: row.processed_count.max(0),
            }
        }
    }

    fn to_cursor(self, now_ms: i64) -> UsageSourceCursor {
        let (path, mtime_ms, processed_count, inode) = match self {
            Self::Pending {
                frontier_ts_ms,
                rows_written,
            } => (
                "pending",
                frontier_ts_ms.max(1),
                rows_written.max(0),
                BACKFILL_STATE_PENDING_INODE,
            ),
            Self::Complete { rows_written } => (
                "complete",
                0,
                rows_written.max(0),
                BACKFILL_STATE_COMPLETE_INODE,
            ),
        };
        UsageSourceCursor {
            key: ROLLUP_BACKFILL_CURSOR_KEY.into(),
            source_id: ROLLUP_BACKFILL_CURSOR_SOURCE_ID.into(),
            path: path.into(),
            mtime_ms,
            size_bytes: 0,
            byte_offset: 0,
            processed_count,
            min_ts_ms: 0,
            max_ts_ms: 0,
            updated_at_ms: now_ms,
            inode,
        }
    }
}

fn backfill_single_flight(path: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut g = map.lock().unwrap_or_else(|e| e.into_inner());
    if g.len() >= MAX_BACKFILL_CACHE_ENTRIES {
        g.retain(|_, v| Arc::strong_count(v) > 1);
    }
    Arc::clone(g.entry(path.to_path_buf()).or_insert_with(|| Arc::new(Mutex::new(()))))
}

#[inline]
fn initial_backfill_frontier(latest_ts_ms: i64) -> i64 {
    RollupTier::H1
        .bucket_ts_ms(latest_ts_ms)
        .saturating_add(RollupTier::H1.step_ms())
}

fn read_backfill_cursor(target: &dyn StoreBackend) -> Result<Option<BackfillCursorState>, String> {
    Ok(target
        .try_table_get::<UsageSourceCursor>(ROLLUP_BACKFILL_CURSOR_KEY)?
        .as_ref()
        .map(BackfillCursorState::from_cursor))
}

/// Pure read-only `O(1)` heuristic for pre-cursor stores (before `__system:usage_rollup_backfill_v1`
/// has been stamped): returns `None` when `usage_events` is empty or existing rollup horizons
/// already cover the earliest raw event across all unpruned tiers, and `Some(initial_frontier)`
/// when legacy or partially-ingested history still needs backfilling.
fn infer_legacy_backfill_frontier(target: &dyn StoreBackend) -> Result<Option<i64>, String> {
    let Some(max_raw) = target
        .try_table_query::<UsageEventRecord>(
            TableQuery::new()
                .order_by(OrderBy::desc("ts_ms"))
                .order_by(OrderBy::desc("event_id"))
                .limit(1),
        )?
        .into_iter()
        .next()
        .map(|r| r.ts_ms)
    else {
        return Ok(None);
    };
    let min_raw = target
        .try_table_query::<UsageEventRecord>(
            TableQuery::new()
                .order_by(OrderBy::asc("ts_ms"))
                .order_by(OrderBy::asc("event_id"))
                .limit(1),
        )?
        .into_iter()
        .next()
        .map_or(max_raw, |r| r.ts_ms);

    let d1_covers = target
        .try_table_query::<UsageRollup1dRecord>(
            TableQuery::new()
                .order_by(OrderBy::asc("bucket_ts_ms"))
                .order_by(OrderBy::asc("row_key"))
                .limit(1),
        )?
        .into_iter()
        .next()
        .is_some_and(|r| r.bucket_ts_ms <= RollupTier::D1.bucket_ts_ms(min_raw));
    if !d1_covers {
        return Ok(Some(initial_backfill_frontier(max_raw)));
    }
    let h1_covers = min_raw < max_raw.saturating_sub(ROLLUP_1H_RETENTION_MS)
        || target
            .try_table_query::<UsageRollup1hRecord>(
                TableQuery::new()
                    .order_by(OrderBy::asc("bucket_ts_ms"))
                    .order_by(OrderBy::asc("row_key"))
                    .limit(1),
            )?
            .into_iter()
            .next()
            .is_some_and(|r| r.bucket_ts_ms <= RollupTier::H1.bucket_ts_ms(min_raw));
    if !h1_covers {
        return Ok(Some(initial_backfill_frontier(max_raw)));
    }
    let m1_covers = min_raw < max_raw.saturating_sub(ROLLUP_1M_RETENTION_MS)
        || target
            .try_table_query::<UsageRollup1mRecord>(
                TableQuery::new()
                    .order_by(OrderBy::asc("bucket_ts_ms"))
                    .order_by(OrderBy::asc("row_key"))
                    .limit(1),
            )?
            .into_iter()
            .next()
            .is_some_and(|r| r.bucket_ts_ms <= RollupTier::M1.bucket_ts_ms(min_raw));
    if m1_covers {
        Ok(None)
    } else {
        Ok(Some(initial_backfill_frontier(max_raw)))
    }
}

/// Monotonically advances the persisted backfill cursor (`Pending(hi) -> Pending(lo) -> Complete`),
/// never moving `frontier_ts_ms` backward or overwriting an already-`Complete` marker.
fn write_backfill_cursor_monotonic(
    target: &dyn StoreBackend,
    caller: &Caller,
    actor: &str,
    next: BackfillCursorState,
) -> Result<BackfillCursorState, String> {
    const MAX_CURSOR_ATTEMPTS: usize = 8;
    target.ensure_record_table::<UsageSourceCursor>()?;
    for attempt in 0..MAX_CURSOR_ATTEMPTS {
        let existing = read_backfill_cursor(target)?;
        let insert_only = match existing {
            None => true,
            Some(cur) => match (cur, next) {
                (BackfillCursorState::Complete { .. }, BackfillCursorState::Pending { .. }) => {
                    return Ok(cur);
                }
                (
                    BackfillCursorState::Pending {
                        frontier_ts_ms: cur_f,
                        ..
                    },
                    BackfillCursorState::Pending {
                        frontier_ts_ms: next_f,
                        ..
                    },
                ) if cur_f <= next_f => {
                    return Ok(cur);
                }
                _ => false,
            },
        };
        let insert_pre = [Precondition::TableVersion {
            table: UsageSourceCursor::SCHEMA.name.into(),
            pk: SqlVal::Text(ROLLUP_BACKFILL_CURSOR_KEY.into()),
            expected: 0,
        }];
        let pres: &[Precondition] = if insert_only { &insert_pre } else { &[] };
        let row = next.to_cursor(epoch_now_ms());
        let op = CommitOp::table_put::<UsageSourceCursor>(actor, &row, true)?;
        match target.commit_as(caller, pres, &[op]) {
            Ok(_) => return Ok(next),
            Err(e)
                if attempt + 1 < MAX_CURSOR_ATTEMPTS
                    && crate::usage_events_store::is_conflict_err_msg(&e.to_string()) =>
            {
                continue;
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("rollup backfill cursor conflicted repeatedly".into())
}

/// Lightweight `O(1)` backfill-cursor initialization called by `ingest_usage` under the caller's
/// own [`Caller`] (never impersonating a synthetic principal and never scanning `usage_events`):
/// marks empty or already-covered stores `Complete` and seeds `Pending { frontier_ts_ms }` on
/// legacy pre-rollup stores before any incremental rollup row can mask un-backfilled history.
pub(crate) fn mark_or_seed_rollup_backfill_on_ingest(
    target: &dyn StoreBackend,
    caller: &Caller,
) -> Result<(), String> {
    let actor = caller.principal.trim();
    if actor.is_empty() {
        return Err("caller principal must not be empty".into());
    }
    if read_backfill_cursor(target)?.is_some() {
        return Ok(());
    }
    let initial = match infer_legacy_backfill_frontier(target)? {
        None => BackfillCursorState::Complete { rows_written: 0 },
        Some(frontier_ts_ms) => BackfillCursorState::Pending {
            frontier_ts_ms,
            rows_written: 0,
        },
    };
    target.ensure_record_table::<UsageSourceCursor>()?;
    let pre = Precondition::TableVersion {
        table: UsageSourceCursor::SCHEMA.name.into(),
        pk: SqlVal::Text(ROLLUP_BACKFILL_CURSOR_KEY.into()),
        expected: 0,
    };
    let op = CommitOp::table_put::<UsageSourceCursor>(actor, &initial.to_cursor(epoch_now_ms()), true)?;
    match target.commit_as(caller, &[pre], &[op]) {
        Ok(_) => Ok(()),
        Err(e) if crate::usage_events_store::is_conflict_err_msg(&e.to_string()) => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// Strictly read-only `O(1)` probe returning the exclusive `frontier_ts_ms` below which legacy
/// `usage_events` have not yet been backfilled into `usage_rollup_{1m,1h,1d}`, or `None` once all
/// historical events are materialized.
pub fn rollup_backfill_pending_frontier(store: &dyn StoreBackend) -> Result<Option<i64>, String> {
    let target = telemetry_store(store)?;
    match read_backfill_cursor(target.as_backend())? {
        Some(BackfillCursorState::Complete { .. }) => Ok(None),
        Some(BackfillCursorState::Pending { frontier_ts_ms, .. }) => Ok(Some(frontier_ts_ms)),
        None => infer_legacy_backfill_frontier(target.as_backend()),
    }
}

fn build_tier_diff_ops(
    tier: RollupTier,
    actor: &str,
    existing: Vec<(UsageRollupRow, u64)>,
    next_rows: BTreeMap<String, UsageRollupRow>,
) -> Result<(Vec<(Precondition, CommitOp)>, usize), String> {
    let mut existing_map: HashMap<String, (UsageRollupRow, u64)> =
        HashMap::with_capacity(existing.len());
    let mut guarded_ops: Vec<(Precondition, CommitOp)> = Vec::new();
    for (old, ver) in existing {
        if !next_rows.contains_key(&old.row_key) {
            guarded_ops.push((
                Precondition::TableVersion {
                    table: tier.table_name().into(),
                    pk: SqlVal::Text(old.row_key.clone()),
                    expected: ver,
                },
                rollup_commit_delete(tier, actor, old.row_key),
            ));
        } else {
            existing_map.insert(old.row_key.clone(), (old, ver));
        }
    }
    let mut written = 0usize;
    for (rk, row) in next_rows {
        if row.is_empty() {
            if let Some((_, ver)) = existing_map.get(&rk) {
                guarded_ops.push((
                    Precondition::TableVersion {
                        table: tier.table_name().into(),
                        pk: SqlVal::Text(rk.clone()),
                        expected: *ver,
                    },
                    rollup_commit_delete(tier, actor, rk),
                ));
            }
            continue;
        }
        if let Some((old, _)) = existing_map.get(&rk) {
            if old == &row {
                continue;
            }
        }
        let expected = existing_map.get(&rk).map_or(0, |(_, ver)| *ver);
        guarded_ops.push((
            Precondition::TableVersion {
                table: tier.table_name().into(),
                pk: SqlVal::Text(rk),
                expected,
            },
            rollup_commit_put(tier, actor, row)?,
        ));
        written += 1;
    }
    Ok((guarded_ops, written))
}

fn commit_guarded_chunks(
    target: &dyn StoreBackend,
    caller: &Caller,
    guarded_ops: &[(Precondition, CommitOp)],
    chunk_pause: Duration,
    cancel: &AtomicBool,
) -> Result<bool, String> {
    for (idx, chunk) in guarded_ops.chunks(BATCH_COMMIT_CHUNK).enumerate() {
        if cancel.load(Ordering::Acquire) {
            return Ok(false);
        }
        let pres: Vec<Precondition> = chunk.iter().map(|(p, _)| p.clone()).collect();
        let ops: Vec<CommitOp> = chunk.iter().map(|(_, o)| o.clone()).collect();
        target
            .commit_as(caller, &pres, &ops)
            .map_err(|e| e.to_string())?;
        if !chunk_pause.is_zero() && idx + 1 < guarded_ops.len().div_ceil(BATCH_COMMIT_CHUNK) {
            if cancel.load(Ordering::Acquire) {
                return Ok(false);
            }
            std::thread::sleep(chunk_pause);
        }
    }
    Ok(true)
}

fn opt_min_i64(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

fn opt_max_i64(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

fn dim_from_rollup_row(
    row: &UsageRollupRow,
    source_tier: RollupTier,
    target_bucket_ts_ms: i64,
) -> RollupDimKey {
    let mut dim = RollupDimKey {
        bucket_ts_ms: row.bucket_ts_ms,
        provider: row.provider.clone(),
        endpoint: row.endpoint.clone(),
        bucket_key: row.bucket_key.clone(),
        rollup_group: row.rollup_group.clone(),
        model: row.model.clone(),
        context_tier: row.context_tier.clone(),
        service_tier: row.service_tier.clone(),
        source_id: row.source_id.clone(),
        host: row.host.clone(),
        agent_id: row.agent_id.clone(),
        role: row.role.clone(),
        token_job: row.token_job.clone(),
        store_local: row.store_local_requests > 0,
        store_uid: row.store_uid.clone(),
        initiating_principal: row.initiating_principal.clone(),
        controller_principal: row.controller_principal.clone(),
        billing_scope: row.billing_scope.clone(),
    };
    if !dim.store_local {
        let mut probe = dim.clone();
        probe.store_local = true;
        if probe.row_key(source_tier) == row.row_key {
            dim.store_local = true;
        }
    }
    dim.bucket_ts_ms = target_bucket_ts_ms;
    dim
}

fn merge_rollup_row_into(dst: &mut UsageRollupRow, src: &UsageRollupRow) {
    let UsageRollupRow {
        row_key: _,
        bucket_ts_ms: _,
        provider: _,
        endpoint: _,
        bucket_key: _,
        rollup_group: _,
        model: _,
        context_tier: _,
        service_tier: _,
        source_id: _,
        host: _,
        agent_id: _,
        role: _,
        token_job: _,
        store_uid: _,
        initiating_principal: _,
        controller_principal: _,
        billing_scope: _,
        http_attempts,
        completed_turns,
        errors_429,
        errors_other,
        requests_429_tracked,
        latency_count,
        latency_sum_ms,
        latency_min_ms,
        latency_max_ms,
        ttft_count,
        ttft_sum_ms,
        ttft_min_ms,
        ttft_max_ms,
        input_uncached,
        cache_read,
        cache_write_5m,
        cache_write_1h,
        cache_write_other,
        input_tool_use,
        output_visible,
        output_thought,
        billed_usd,
        shadow_usd,
        weighted_units,
        unpriced_requests,
        calls_in_long_tier,
        calls_above_80pct_ctx,
        context_in_count,
        context_in_sum,
        context_in_min,
        context_in_max,
        last_ts_ms,
        store_local_requests,
        latency_hist,
        ttft_hist,
        context_in_hist,
    } = src;
    dst.http_attempts = dst.http_attempts.saturating_add(*http_attempts);
    dst.completed_turns = dst.completed_turns.saturating_add(*completed_turns);
    dst.errors_429 = dst.errors_429.saturating_add(*errors_429);
    dst.errors_other = dst.errors_other.saturating_add(*errors_other);
    dst.requests_429_tracked = dst.requests_429_tracked.saturating_add(*requests_429_tracked);
    dst.latency_count = dst.latency_count.saturating_add(*latency_count);
    dst.latency_sum_ms = dst.latency_sum_ms.saturating_add(*latency_sum_ms);
    dst.latency_min_ms = opt_min_i64(dst.latency_min_ms, *latency_min_ms);
    dst.latency_max_ms = opt_max_i64(dst.latency_max_ms, *latency_max_ms);
    dst.ttft_count = dst.ttft_count.saturating_add(*ttft_count);
    dst.ttft_sum_ms = dst.ttft_sum_ms.saturating_add(*ttft_sum_ms);
    dst.ttft_min_ms = opt_min_i64(dst.ttft_min_ms, *ttft_min_ms);
    dst.ttft_max_ms = opt_max_i64(dst.ttft_max_ms, *ttft_max_ms);
    dst.input_uncached = dst.input_uncached.saturating_add(*input_uncached);
    dst.cache_read = dst.cache_read.saturating_add(*cache_read);
    dst.cache_write_5m = dst.cache_write_5m.saturating_add(*cache_write_5m);
    dst.cache_write_1h = dst.cache_write_1h.saturating_add(*cache_write_1h);
    dst.cache_write_other = dst.cache_write_other.saturating_add(*cache_write_other);
    dst.input_tool_use = dst.input_tool_use.saturating_add(*input_tool_use);
    dst.output_visible = dst.output_visible.saturating_add(*output_visible);
    dst.output_thought = dst.output_thought.saturating_add(*output_thought);
    dst.billed_usd += *billed_usd;
    dst.shadow_usd += *shadow_usd;
    dst.weighted_units += *weighted_units;
    dst.unpriced_requests = dst.unpriced_requests.saturating_add(*unpriced_requests);
    dst.calls_in_long_tier = dst.calls_in_long_tier.saturating_add(*calls_in_long_tier);
    dst.calls_above_80pct_ctx = dst.calls_above_80pct_ctx.saturating_add(*calls_above_80pct_ctx);
    dst.context_in_count = dst.context_in_count.saturating_add(*context_in_count);
    dst.context_in_sum = dst.context_in_sum.saturating_add(*context_in_sum);
    dst.context_in_min = opt_min_i64(dst.context_in_min, *context_in_min);
    dst.context_in_max = opt_max_i64(dst.context_in_max, *context_in_max);
    dst.last_ts_ms = dst.last_ts_ms.max(*last_ts_ms);
    dst.store_local_requests = dst.store_local_requests.saturating_add(*store_local_requests);
    hist_merge(&mut dst.latency_hist, latency_hist);
    hist_merge(&mut dst.ttft_hist, ttft_hist);
    hist_merge(&mut dst.context_in_hist, context_in_hist);
}

fn backfill_hour_slice(
    target: &dyn StoreBackend,
    caller: &Caller,
    actor: &str,
    hour_start: i64,
    write_h1: bool,
    chunk_pause: Duration,
    cancel: &AtomicBool,
) -> Result<Option<usize>, String> {
    const MAX_SLICE_ATTEMPTS: usize = 8;
    let hour_end = hour_start.saturating_add(RollupTier::H1.step_ms());
    let m1_last = hour_end.saturating_sub(RollupTier::M1.step_ms());
    let mut any_committed = false;
    let mut total_written = 0usize;
    for attempt in 0..MAX_SLICE_ATTEMPTS {
        if cancel.load(Ordering::Acquire) {
            return Ok(None);
        }
        // Snapshot existing row versions BEFORE scanning `usage_events` so any concurrent
        // `ingest_usage` commit racing inside `[hour_start, hour_end)` trips `Precondition::RowVersion`
        // and triggers a clean retry rather than being overwritten by a pre-commit scan.
        let m1_existing =
            query_rollup_tier_rows_versioned(target, RollupTier::M1, hour_start, Some(m1_last))?;
        let h1_existing = if write_h1 {
            query_rollup_tier_rows_versioned(
                target,
                RollupTier::H1,
                hour_start,
                Some(hour_start),
            )?
        } else {
            Vec::new()
        };
        let mut m1_deltas: BTreeMap<String, RollupRowDelta> = BTreeMap::new();
        let mut h1_deltas: BTreeMap<String, RollupRowDelta> = BTreeMap::new();
        scan_raw_attributed_usage_events_range(target, hour_start, Some(hour_end), |ev| {
            let m1_dim = RollupDimKey::from_attributed_event(&ev, RollupTier::M1);
            let m1_rk = m1_dim.row_key(RollupTier::M1);
            m1_deltas
                .entry(m1_rk)
                .or_insert_with(|| RollupRowDelta::new(m1_dim))
                .apply_event(&ev.event, 1);
            if write_h1 {
                let h1_dim = RollupDimKey::from_attributed_event(&ev, RollupTier::H1);
                let h1_rk = h1_dim.row_key(RollupTier::H1);
                h1_deltas
                    .entry(h1_rk)
                    .or_insert_with(|| RollupRowDelta::new(h1_dim))
                    .apply_event(&ev.event, 1);
            }
            Ok(())
        })?;
        let m1_next: BTreeMap<String, UsageRollupRow> = m1_deltas
            .into_iter()
            .map(|(rk, d)| {
                let row = d.new_row(rk.clone());
                (rk, row)
            })
            .collect();
        let (m1_ops, m1_written) =
            build_tier_diff_ops(RollupTier::M1, actor, m1_existing, m1_next)?;
        let has_m1_ops = !m1_ops.is_empty();
        match commit_guarded_chunks(target, caller, &m1_ops, chunk_pause, cancel) {
            Ok(false) => return Ok(None),
            Ok(true) => {
                any_committed |= has_m1_ops;
                total_written = total_written.saturating_add(m1_written);
            }
            Err(msg)
                if attempt + 1 < MAX_SLICE_ATTEMPTS
                    && crate::usage_events_store::is_conflict_err_msg(&msg) =>
            {
                any_committed |= has_m1_ops;
                std::thread::sleep(Duration::from_millis((attempt as u64) + 1));
                continue;
            }
            Err(msg) => return Err(msg),
        }
        if write_h1 {
            let h1_next: BTreeMap<String, UsageRollupRow> = h1_deltas
                .into_iter()
                .map(|(rk, d)| {
                    let row = d.new_row(rk.clone());
                    (rk, row)
                })
                .collect();
            let (h1_ops, h1_written) =
                build_tier_diff_ops(RollupTier::H1, actor, h1_existing, h1_next)?;
            let has_h1_ops = !h1_ops.is_empty();
            match commit_guarded_chunks(target, caller, &h1_ops, chunk_pause, cancel) {
                Ok(false) => return Ok(None),
                Ok(true) => {
                    any_committed |= has_h1_ops;
                    total_written = total_written.saturating_add(h1_written);
                }
                Err(msg)
                    if attempt + 1 < MAX_SLICE_ATTEMPTS
                        && crate::usage_events_store::is_conflict_err_msg(&msg) =>
                {
                    any_committed |= has_h1_ops;
                    std::thread::sleep(Duration::from_millis((attempt as u64) + 1));
                    continue;
                }
                Err(msg) => return Err(msg),
            }
        }
        return Ok(Some(if any_committed { total_written.max(1) } else { 0 }));
    }
    Err(format!(
        "rollup backfill conflicted repeatedly on 1h slice starting at {hour_start}"
    ))
}

fn recompute_d1_day_from_h1(
    target: &dyn StoreBackend,
    caller: &Caller,
    actor: &str,
    day_start: i64,
    chunk_pause: Duration,
    cancel: &AtomicBool,
) -> Result<Option<usize>, String> {
    const MAX_DAY_ATTEMPTS: usize = 8;
    let h1_last = day_start
        .saturating_add(RollupTier::D1.step_ms())
        .saturating_sub(RollupTier::H1.step_ms());
    for attempt in 0..MAX_DAY_ATTEMPTS {
        if cancel.load(Ordering::Acquire) {
            return Ok(None);
        }
        // Snapshot existing `1d` row versions BEFORE reading `1h` inputs so any concurrent
        // `ingest_usage` commit on `day_start` triggers a CAS conflict and clean retry.
        let d1_existing =
            query_rollup_tier_rows_versioned(target, RollupTier::D1, day_start, Some(day_start))?;
        let h1_rows = query_rollup_tier_rows(target, RollupTier::H1, day_start, Some(h1_last))?;
        let mut d1_next: BTreeMap<String, UsageRollupRow> = BTreeMap::new();
        for h1 in &h1_rows {
            let dim = dim_from_rollup_row(h1, RollupTier::H1, day_start);
            let rk = dim.row_key(RollupTier::D1);
            let entry = d1_next.entry(rk.clone()).or_insert_with(|| UsageRollupRow {
                row_key: rk,
                bucket_ts_ms: day_start,
                provider: dim.provider,
                endpoint: dim.endpoint,
                bucket_key: dim.bucket_key,
                rollup_group: dim.rollup_group,
                model: dim.model,
                context_tier: dim.context_tier,
                service_tier: dim.service_tier,
                source_id: dim.source_id,
                host: dim.host,
                agent_id: dim.agent_id,
                role: dim.role,
                token_job: dim.token_job,
                store_uid: dim.store_uid,
                initiating_principal: dim.initiating_principal,
                controller_principal: dim.controller_principal,
                billing_scope: dim.billing_scope,
                ..Default::default()
            });
            merge_rollup_row_into(entry, h1);
        }
        let (d1_ops, d1_written) =
            build_tier_diff_ops(RollupTier::D1, actor, d1_existing, d1_next)?;
        match commit_guarded_chunks(target, caller, &d1_ops, chunk_pause, cancel) {
            Ok(false) => return Ok(None),
            Ok(true) => return Ok(Some(d1_written)),
            Err(msg)
                if attempt + 1 < MAX_DAY_ATTEMPTS
                    && crate::usage_events_store::is_conflict_err_msg(&msg) =>
            {
                std::thread::sleep(Duration::from_millis((attempt as u64) + 1));
                continue;
            }
            Err(msg) => return Err(msg),
        }
    }
    Err(format!(
        "rollup backfill conflicted repeatedly on 1d fold starting at {day_start}"
    ))
}

/// Runs one bounded, single-flight, newest-first 1-hour historical rollup backfill step as
/// `caller`, committing at most one occupied UTC hour (plus the enclosing `1d` fold when that UTC
/// day finishes) and checkpointing the monotonic frontier in `usage_source_cursors`.
pub fn rollup_backfill_step(
    store: &dyn StoreBackend,
    caller: &Caller,
) -> Result<RollupBackfillStep, String> {
    static NEVER_CANCEL: AtomicBool = AtomicBool::new(false);
    rollup_backfill_step_paced(store, caller, Duration::ZERO, &NEVER_CANCEL)
}

/// Paced, cooperatively cancellable variant of [`rollup_backfill_step`] for background workers so
/// large legacy `telemetry.db` stores (200k+ events / 150k+ rollup rows) materialize smoothly
/// without starving live UI or agent Store RPCs.
pub fn rollup_backfill_step_paced(
    store: &dyn StoreBackend,
    caller: &Caller,
    chunk_pause: Duration,
    cancel: &AtomicBool,
) -> Result<RollupBackfillStep, String> {
    let actor = caller.principal.trim();
    if actor.is_empty() {
        return Err("caller principal must not be empty".into());
    }
    if cancel.load(Ordering::Acquire) {
        return Ok(RollupBackfillStep::Cancelled);
    }
    let target = telemetry_store(store)?;
    let flight_arc = target.path().map(backfill_single_flight);
    let _flight_guard = match flight_arc.as_ref() {
        Some(m) => match m.try_lock() {
            Ok(g) => Some(g),
            Err(TryLockError::WouldBlock) => return Ok(RollupBackfillStep::Busy),
            Err(TryLockError::Poisoned(p)) => Some(p.into_inner()),
        },
        None => None,
    };

    target.ensure_record_table::<UsageEventRecord>()?;
    target.ensure_record_table::<UsageSourceCursor>()?;
    ensure_usage_rollup_tables(target.as_backend())?;

    let (frontier, prev_written) = match read_backfill_cursor(target.as_backend())? {
        Some(BackfillCursorState::Complete { .. }) => {
            return Ok(RollupBackfillStep::Complete);
        }
        Some(BackfillCursorState::Pending {
            frontier_ts_ms,
            rows_written,
        }) => (frontier_ts_ms, rows_written),
        None => {
            let Some(initial_frontier) = infer_legacy_backfill_frontier(target.as_backend())? else {
                write_backfill_cursor_monotonic(
                    target.as_backend(),
                    caller,
                    actor,
                    BackfillCursorState::Complete { rows_written: 0 },
                )?;
                return Ok(RollupBackfillStep::Complete);
            };
            let seeded = write_backfill_cursor_monotonic(
                target.as_backend(),
                caller,
                actor,
                BackfillCursorState::Pending {
                    frontier_ts_ms: initial_frontier,
                    rows_written: 0,
                },
            )?;
            match seeded {
                BackfillCursorState::Complete { .. } => return Ok(RollupBackfillStep::Complete),
                BackfillCursorState::Pending {
                    frontier_ts_ms,
                    rows_written,
                } => (frontier_ts_ms, rows_written),
            }
        }
    };

    if frontier <= 0 {
        write_backfill_cursor_monotonic(
            target.as_backend(),
            caller,
            actor,
            BackfillCursorState::Complete {
                rows_written: prev_written,
            },
        )?;
        return Ok(RollupBackfillStep::Complete);
    }

    // Jump directly to the newest occupied 1h bucket below `frontier` in O(1), skipping empty gaps.
    let next_raw = target
        .table_query::<UsageEventRecord>(
            TableQuery::new()
                .filter(Filter::lt("ts_ms", frontier))
                .order_by(OrderBy::desc("ts_ms"))
                .order_by(OrderBy::desc("event_id"))
                .limit(1),
        )?
        .into_iter()
        .next();
    let earliest_d1_ts = target
        .table_query::<UsageRollup1dRecord>(
            TableQuery::new()
                .order_by(OrderBy::asc("bucket_ts_ms"))
                .order_by(OrderBy::asc("row_key"))
                .limit(1),
        )?
        .into_iter()
        .next()
        .map(|r| r.bucket_ts_ms);
    let earliest_raw_ts = target
        .table_query::<UsageEventRecord>(
            TableQuery::new()
                .order_by(OrderBy::asc("ts_ms"))
                .order_by(OrderBy::asc("event_id"))
                .limit(1),
        )?
        .into_iter()
        .next()
        .map(|r| r.ts_ms);
    let raw_pruned_min = match (earliest_d1_ts, earliest_raw_ts) {
        (Some(d1_min), Some(min_raw)) if d1_min < RollupTier::D1.bucket_ts_ms(min_raw) => {
            Some(min_raw)
        }
        _ => None,
    };

    // If the previous step left a mid-day `frontier` whose last earlier same-day event disappeared
    // (e.g. concurrent higher-precedence `dedup_key` upgrade moved its `ts_ms >= frontier`), fold
    // `frontier_day` into `usage_rollup_1d` before advancing past it or completing.
    let frontier_day = RollupTier::D1.bucket_ts_ms(frontier);
    let mut deferred_d1_written = 0usize;
    if frontier > frontier_day
        && next_raw
            .as_ref()
            .is_none_or(|r| RollupTier::D1.bucket_ts_ms(r.ts_ms) < frontier_day)
        && raw_pruned_min.is_none_or(|min_raw| frontier_day >= RollupTier::D1.align_up(min_raw))
    {
        let Some(d1_w) = recompute_d1_day_from_h1(
            target.as_backend(),
            caller,
            actor,
            frontier_day,
            chunk_pause,
            cancel,
        )?
        else {
            return Ok(RollupBackfillStep::Cancelled);
        };
        deferred_d1_written = d1_w;
    }

    let Some(next_raw) = next_raw else {
        let final_written =
            prev_written.saturating_add(i64::try_from(deferred_d1_written).unwrap_or(i64::MAX));
        write_backfill_cursor_monotonic(
            target.as_backend(),
            caller,
            actor,
            BackfillCursorState::Complete {
                rows_written: final_written,
            },
        )?;
        return Ok(RollupBackfillStep::Complete);
    };

    let hour_start = RollupTier::H1.bucket_ts_ms(next_raw.ts_ms);
    let day_start = RollupTier::D1.bucket_ts_ms(hour_start);
    let write_h1 = raw_pruned_min.is_none_or(|min_raw| hour_start >= RollupTier::H1.align_up(min_raw));
    let Some(hour_written) = backfill_hour_slice(
        target.as_backend(),
        caller,
        actor,
        hour_start,
        write_h1,
        chunk_pause,
        cancel,
    )?
    else {
        return Ok(RollupBackfillStep::Cancelled);
    };
    let mut slice_written = deferred_d1_written.saturating_add(hour_written);

    let has_earlier_in_day = hour_start > day_start
        && !target
            .table_query::<UsageEventRecord>(
                TableQuery::new()
                    .filter(Filter::gte("ts_ms", day_start))
                    .filter(Filter::lt("ts_ms", hour_start))
                    .limit(1),
            )?
            .is_empty();

    let next_frontier = if has_earlier_in_day {
        hour_start
    } else {
        let write_d1 =
            raw_pruned_min.is_none_or(|min_raw| day_start >= RollupTier::D1.align_up(min_raw));
        if write_d1 {
            let Some(d1_written) = recompute_d1_day_from_h1(
                target.as_backend(),
                caller,
                actor,
                day_start,
                chunk_pause,
                cancel,
            )?
            else {
                return Ok(RollupBackfillStep::Cancelled);
            };
            slice_written = slice_written.saturating_add(d1_written);
        }
        day_start
    };

    let cumulative = prev_written.saturating_add(i64::try_from(slice_written).unwrap_or(i64::MAX));
    let has_any_earlier = next_frontier > 0
        && !target
            .table_query::<UsageEventRecord>(
                TableQuery::new()
                    .filter(Filter::lt("ts_ms", next_frontier))
                    .limit(1),
            )?
            .is_empty();
    if !has_any_earlier {
        write_backfill_cursor_monotonic(
            target.as_backend(),
            caller,
            actor,
            BackfillCursorState::Complete {
                rows_written: cumulative,
            },
        )?;
        return Ok(RollupBackfillStep::Complete);
    }

    write_backfill_cursor_monotonic(
        target.as_backend(),
        caller,
        actor,
        BackfillCursorState::Pending {
            frontier_ts_ms: next_frontier,
            rows_written: cumulative,
        },
    )?;
    Ok(RollupBackfillStep::Advanced {
        frontier_ts_ms: next_frontier,
        rows_written: slice_written,
    })
}

/// Deterministically rebuilds `(1m, 1h, 1d)` rollups from `usage_events` starting at `since_ms`
/// in a single uncapped keyset scan (never truncating at `250_000`), clamping `1h`/`1d` boundaries
/// at or above the earliest retained raw `usage_events.ts_ms` whenever historical `usage_rollup_1d`
/// rows already exist so pruned `>14d` `1h`/`1d` rollups are never wiped.
pub fn rebuild_usage_rollups_from_events(
    store: &dyn StoreBackend,
    caller: &Caller,
    since_ms: i64,
) -> Result<usize, String> {
    let actor = caller.principal.trim();
    if actor.is_empty() {
        return Err("caller principal must not be empty".into());
    }
    let target = telemetry_store(store)?;
    target.ensure_record_table::<UsageEventRecord>()?;
    ensure_usage_rollup_tables(target.as_backend())?;

    let earliest_d1_ts = target
        .table_query::<UsageRollup1dRecord>(
            TableQuery::new()
                .order_by(OrderBy::asc("bucket_ts_ms"))
                .order_by(OrderBy::asc("row_key"))
                .limit(1),
        )?
        .into_iter()
        .next()
        .map(|r| r.bucket_ts_ms);
    let earliest_raw_ts = target
        .table_query::<UsageEventRecord>(
            TableQuery::new()
                .order_by(OrderBy::asc("ts_ms"))
                .order_by(OrderBy::asc("event_id"))
                .limit(1),
        )?
        .into_iter()
        .next()
        .map(|r| r.ts_ms);

    if earliest_d1_ts.is_some() && earliest_raw_ts.is_none() {
        // All raw events have aged past retention; preserve historical 1h/1d rollups.
        if since_ms <= 0 {
            let _ = write_backfill_cursor_monotonic(
                target.as_backend(),
                caller,
                actor,
                BackfillCursorState::Complete { rows_written: 0 },
            )?;
        }
        return Ok(0);
    }

    let raw_pruned_before_d1 = matches!(
        (earliest_d1_ts, earliest_raw_ts),
        (Some(d1_min), Some(min_raw)) if d1_min < RollupTier::D1.bucket_ts_ms(min_raw)
    );
    let mut aligned_since = [0i64; 3];
    for (idx, tier) in RollupTier::ALL.iter().enumerate() {
        let mut base = if since_ms <= 0 { 0 } else { tier.align_up(since_ms) };
        if raw_pruned_before_d1 && *tier != RollupTier::M1 {
            if let Some(min_raw) = earliest_raw_ts {
                base = base.max(tier.align_up(min_raw));
            }
        }
        aligned_since[idx] = base;
    }
    let scan_since = *aligned_since.iter().min().unwrap_or(&0);

    let mut tier_maps: [BTreeMap<String, RollupRowDelta>; 3] =
        [BTreeMap::new(), BTreeMap::new(), BTreeMap::new()];
    scan_raw_attributed_usage_events_range(target.as_backend(), scan_since, None, |ev| {
        for (idx, tier) in RollupTier::ALL.iter().enumerate() {
            if tier.bucket_ts_ms(ev.event.ts_ms) < aligned_since[idx] {
                continue;
            }
            let dim = RollupDimKey::from_attributed_event(&ev, *tier);
            let rk = dim.row_key(*tier);
            tier_maps[idx]
                .entry(rk)
                .or_insert_with(|| RollupRowDelta::new(dim))
                .apply_event(&ev.event, 1);
        }
        Ok(())
    })?;

    static NEVER_CANCEL: AtomicBool = AtomicBool::new(false);
    let mut written = 0usize;
    for (idx, tier) in RollupTier::ALL.iter().enumerate() {
        let existing =
            query_rollup_tier_rows_versioned(target.as_backend(), *tier, aligned_since[idx], None)?;
        let next_rows: BTreeMap<String, UsageRollupRow> = std::mem::take(&mut tier_maps[idx])
            .into_iter()
            .map(|(rk, delta)| {
                let row = delta.new_row(rk.clone());
                (rk, row)
            })
            .collect();
        let (guarded_ops, tier_written) =
            build_tier_diff_ops(*tier, actor, existing, next_rows)?;
        let _ = commit_guarded_chunks(target.as_backend(), caller, &guarded_ops, Duration::ZERO, &NEVER_CANCEL)?;
        written += tier_written;
    }
    if since_ms <= 0 {
        let _ = write_backfill_cursor_monotonic(
            target.as_backend(),
            caller,
            actor,
            BackfillCursorState::Complete {
                rows_written: i64::try_from(written).unwrap_or(i64::MAX),
            },
        )?;
    }
    Ok(written)
}

/// Enforces tiered retention: `14d` raw `usage_events`, `14d` `usage_rollup_1m`,
/// `90d` `usage_rollup_1h`, and indefinite `usage_rollup_1d`.
///
/// Defers deletion while legacy historical rollup backfill is still pending so `>14d` raw events
/// (and intermediate `1h` slices awaiting their `1d` fold) are never dropped before materializing.
pub fn prune_usage_rollups(
    store: &dyn StoreBackend,
    caller: &Caller,
    now_ms: i64,
) -> Result<(usize, usize, usize), String> {
    let actor = caller.principal.trim();
    if actor.is_empty() {
        return Err("caller principal must not be empty".into());
    }
    let target = telemetry_store(store)?;
    ensure_usage_rollup_tables(target.as_backend())?;
    if rollup_backfill_pending_frontier(target.as_backend())?.is_some() {
        return Ok((0, 0, 0));
    }

    let raw_cutoff = now_ms.saturating_sub(crate::usage_events_store::USAGE_EVENT_RETENTION_MS);
    let m1_cutoff = now_ms.saturating_sub(ROLLUP_1M_RETENTION_MS);
    let h1_cutoff = now_ms.saturating_sub(ROLLUP_1H_RETENTION_MS);

    let raw_deleted =
        crate::usage_events_store::prune_usage_events_on_target(target.as_backend(), caller, raw_cutoff)?;

    let prune_tier = |tier: RollupTier, cutoff: i64| -> Result<usize, String> {
        let expired =
            query_rollup_tier_rows_versioned(target.as_backend(), tier, 0, Some(cutoff.saturating_sub(1)))?;
        if expired.is_empty() {
            return Ok(0);
        }
        let ops: Vec<CommitOp> = expired
            .iter()
            .map(|(r, _)| rollup_commit_delete(tier, actor, r.row_key.clone()))
            .collect();
        for chunk in ops.chunks(BATCH_COMMIT_CHUNK) {
            target.commit_as(caller, &[], chunk).map_err(|e| e.to_string())?;
        }
        Ok(expired.len())
    };

    let m1_deleted = prune_tier(RollupTier::M1, m1_cutoff)?;
    let h1_deleted = prune_tier(RollupTier::H1, h1_cutoff)?;
    Ok((raw_deleted, m1_deleted, h1_deleted))
}
