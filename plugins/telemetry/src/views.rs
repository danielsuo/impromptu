//! Materialized rollup-backed telemetry view aggregation (`query_usage_summary`,
//! `query_usage_series`, `query_usage_events`, `QuotaWindow`, 24-bin log2 latency/TTFT/context
//! histograms, time-series bucketing, and agent attribution) with zero HTTP/UI or
//! `impromptu_models` coupling.

use crate::events::UsageEvent;
use crate::query::{
    canonical_usage_source, eq_or_bucket_match, eval_q_ast, eval_q_ast_rollup,
    model_filter_matches, parse_q_ast, query_mentions_event_only_field, record_bucket,
    record_endpoint, record_group_key, record_slot, record_token_job, resolved_rollup_model,
    row_bucket, row_endpoint, row_group_key, row_token_job, split_csv_terms, ModelMetaLookup,
    UsageGroupBy,
};
use crate::quota_types::{
    compute_errors_429_cap, ContextSummary, CostSummary, LatencyStats, RequestSummary,
    SummaryReport, TokenSummary, UsageRow,
};
pub use crate::quota_types::{QuotaWindow, DEFAULT_USAGE_WINDOW_MS};
use crate::rollups_store::{
    hist_merge, hist_percentile_u64, latency_stats_from_hist, query_rollup_tier_rows,
    rollup_backfill_pending_frontier, RollupTier, UsageRollup1dRecord, UsageRollupRow,
    CONTEXT_IN_HIST_EDGES, HIST_BINS, ROLLUP_1H_RETENTION_MS, ROLLUP_1M_RETENTION_MS,
};
use crate::usage_cursors::{
    is_internal_system_cursor, UsageSourceCursor, ROLLUP_BACKFILL_CURSOR_KEY,
    ROLLUP_BACKFILL_CURSOR_SOURCE_ID,
};
use crate::usage_events_store::{
    query_usage_events_filtered, telemetry_store, UsageEventQuery, MAX_USAGE_QUERY_LIMIT,
    USAGE_EVENT_RETENTION_MS,
};
use impromptu_store::{Filter, NodeQuery, OrderBy, Store, TableQuery};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub const ACTIVE_AGENT_WINDOW_MS: i64 = 5 * 60 * 1000;
pub const RECENT_AGENT_RATE_WINDOW_MS: i64 = 15 * 60 * 1000;
pub const RECENT_AGENT_1H_WINDOW_MS: i64 = 60 * 60 * 1000;
const STORE_AGENT_STALE_MS: i64 = 120 * 1000;
const TOP_AGENT_SERIES: usize = 10;
const TOP_GROUPED_SERIES: usize = 32;

/// Evaluates whether each same-store `impromptu` agent (`actor` + `agent` node) is currently
/// working (`!offline && !stale && (working_on || active_turn)`).
pub fn live_store_agent_working(store: &Store, now_ms: i64) -> HashMap<String, bool> {
    let mut out = HashMap::new();
    let Ok(nodes) = store.node_query(NodeQuery {
        tags: vec!["actor".to_string(), "agent".to_string()],
        ..Default::default()
    }) else {
        return out;
    };
    let working_srcs: HashSet<String> = store
        .edge_list_by_kind(None, None, Some("working_on"))
        .unwrap_or_default()
        .into_iter()
        .map(|e| e.src)
        .collect();
    for node in nodes {
        let short_id = node.id.strip_prefix("agent:").unwrap_or(&node.id).trim();
        if short_id.is_empty() {
            continue;
        }
        let offline = node.has_tag("offline");
        let heartbeat_ms = node
            .body
            .get("heartbeat_ms")
            .and_then(Value::as_i64)
            .or_else(|| node.body.pointer("/meta/heartbeat_ms").and_then(Value::as_i64))
            .unwrap_or(node.updated_at);
        let stale = heartbeat_ms <= 0 || now_ms.saturating_sub(heartbeat_ms) > STORE_AGENT_STALE_MS;
        let active_turn =
            node.body.pointer("/meta/active_turn").and_then(Value::as_bool) == Some(true);
        let has_working = working_srcs.contains(&node.id);
        let is_working = !offline && !stale && (has_working || active_turn);
        out.insert(short_id.to_string(), is_working);
    }
    out
}

pub fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

pub fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

pub fn round6(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}

pub fn percentile_ms(sorted: &[u64], pct: f64) -> Option<u64> {
    if sorted.is_empty() {
        return None;
    }
    let idx = ((pct / 100.0) * sorted.len() as f64).ceil() as usize;
    Some(sorted[idx.saturating_sub(1).min(sorted.len() - 1)])
}

#[derive(Clone, Default)]
struct UsageAccum {
    input_uncached: u64,
    tokens_cached: u64,
    cache_write_5m: u64,
    cache_write_1h: u64,
    cache_write_other: u64,
    input_tool_use: u64,
    tokens_out: u64,
    tokens_thought: u64,
    requests: u64,
    completed_turns: u64,
    errors_429: u64,
    errors_other: u64,
    requests_429_tracked: u64,
    billed_usd: f64,
    shadow_usd: f64,
    weighted_units: f64,
    unpriced_requests: u64,
    calls_in_long_tier: u64,
    calls_above_80pct_ctx: u64,
    latency_count: u64,
    latency_sum_ms: u64,
    latency_min_ms: Option<u64>,
    latency_max_ms: Option<u64>,
    latency_hist: [u64; HIST_BINS],
    ttft_count: u64,
    ttft_sum_ms: u64,
    ttft_min_ms: Option<u64>,
    ttft_max_ms: Option<u64>,
    ttft_hist: [u64; HIST_BINS],
    context_in_count: u64,
    context_in_sum: u64,
    context_in_min: Option<u64>,
    context_in_max: Option<u64>,
    context_in_hist: [u64; HIST_BINS],
    latencies_ms: Vec<u64>,
    ttfts_ms: Vec<u64>,
    context_ins: Vec<u64>,
    last_ts_ms: i64,
    last_model: Option<String>,
}

impl UsageAccum {
    fn tokens_in(&self) -> u64 {
        self.input_uncached
            .saturating_add(self.tokens_cached)
            .saturating_add(self.cache_write_5m)
            .saturating_add(self.cache_write_1h)
            .saturating_add(self.cache_write_other)
            .saturating_add(self.input_tool_use)
    }

    fn generated_tokens(&self) -> u64 {
        self.tokens_thought.saturating_add(self.tokens_out)
    }

    fn total_tokens(&self) -> u64 {
        self.tokens_in().saturating_add(self.generated_tokens())
    }

    fn non_cached_tokens(&self) -> u64 {
        self.tokens_in()
            .saturating_sub(self.tokens_cached)
            .saturating_add(self.generated_tokens())
    }

    fn merge_from(&mut self, o: &Self) {
        self.input_uncached = self.input_uncached.saturating_add(o.input_uncached);
        self.tokens_cached = self.tokens_cached.saturating_add(o.tokens_cached);
        self.cache_write_5m = self.cache_write_5m.saturating_add(o.cache_write_5m);
        self.cache_write_1h = self.cache_write_1h.saturating_add(o.cache_write_1h);
        self.cache_write_other = self.cache_write_other.saturating_add(o.cache_write_other);
        self.input_tool_use = self.input_tool_use.saturating_add(o.input_tool_use);
        self.tokens_out = self.tokens_out.saturating_add(o.tokens_out);
        self.tokens_thought = self.tokens_thought.saturating_add(o.tokens_thought);
        self.requests = self.requests.saturating_add(o.requests);
        self.completed_turns = self.completed_turns.saturating_add(o.completed_turns);
        self.errors_429 = self.errors_429.saturating_add(o.errors_429);
        self.errors_other = self.errors_other.saturating_add(o.errors_other);
        self.requests_429_tracked = self
            .requests_429_tracked
            .saturating_add(o.requests_429_tracked);
        self.billed_usd += o.billed_usd;
        self.shadow_usd += o.shadow_usd;
        self.weighted_units += o.weighted_units;
        self.unpriced_requests = self.unpriced_requests.saturating_add(o.unpriced_requests);
        self.calls_in_long_tier = self.calls_in_long_tier.saturating_add(o.calls_in_long_tier);
        self.calls_above_80pct_ctx = self
            .calls_above_80pct_ctx
            .saturating_add(o.calls_above_80pct_ctx);

        self.latency_count = self.latency_count.saturating_add(o.latency_count);
        self.latency_sum_ms = self.latency_sum_ms.saturating_add(o.latency_sum_ms);
        if let Some(mn) = o.latency_min_ms {
            self.latency_min_ms = Some(self.latency_min_ms.map_or(mn, |v| v.min(mn)));
        }
        if let Some(mx) = o.latency_max_ms {
            self.latency_max_ms = Some(self.latency_max_ms.map_or(mx, |v| v.max(mx)));
        }
        hist_merge(&mut self.latency_hist, &o.latency_hist);

        self.ttft_count = self.ttft_count.saturating_add(o.ttft_count);
        self.ttft_sum_ms = self.ttft_sum_ms.saturating_add(o.ttft_sum_ms);
        if let Some(mn) = o.ttft_min_ms {
            self.ttft_min_ms = Some(self.ttft_min_ms.map_or(mn, |v| v.min(mn)));
        }
        if let Some(mx) = o.ttft_max_ms {
            self.ttft_max_ms = Some(self.ttft_max_ms.map_or(mx, |v| v.max(mx)));
        }
        hist_merge(&mut self.ttft_hist, &o.ttft_hist);

        self.context_in_count = self.context_in_count.saturating_add(o.context_in_count);
        self.context_in_sum = self.context_in_sum.saturating_add(o.context_in_sum);
        if let Some(mn) = o.context_in_min {
            self.context_in_min = Some(self.context_in_min.map_or(mn, |v| v.min(mn)));
        }
        if let Some(mx) = o.context_in_max {
            self.context_in_max = Some(self.context_in_max.map_or(mx, |v| v.max(mx)));
        }
        hist_merge(&mut self.context_in_hist, &o.context_in_hist);

        self.latencies_ms.extend_from_slice(&o.latencies_ms);
        self.ttfts_ms.extend_from_slice(&o.ttfts_ms);
        self.context_ins.extend_from_slice(&o.context_ins);

        if o.last_ts_ms >= self.last_ts_ms {
            self.last_ts_ms = o.last_ts_ms;
            if let Some(ref lm) = o.last_model {
                self.last_model = Some(lm.clone());
            }
        }
    }

    fn add_rollup_row(&mut self, r: &UsageRollupRow, model: &str) {
        self.input_uncached = self
            .input_uncached
            .saturating_add(r.input_uncached.max(0) as u64);
        self.tokens_cached = self.tokens_cached.saturating_add(r.cache_read.max(0) as u64);
        self.cache_write_5m = self
            .cache_write_5m
            .saturating_add(r.cache_write_5m.max(0) as u64);
        self.cache_write_1h = self
            .cache_write_1h
            .saturating_add(r.cache_write_1h.max(0) as u64);
        self.cache_write_other = self
            .cache_write_other
            .saturating_add(r.cache_write_other.max(0) as u64);
        self.input_tool_use = self
            .input_tool_use
            .saturating_add(r.input_tool_use.max(0) as u64);
        self.tokens_out = self
            .tokens_out
            .saturating_add(r.output_visible.max(0) as u64);
        self.tokens_thought = self
            .tokens_thought
            .saturating_add(r.output_thought.max(0) as u64);

        let reqs = (r.http_attempts.max(0) as u64).max(r.errors_429.max(0) as u64);
        self.requests = self.requests.saturating_add(reqs);
        self.completed_turns = self
            .completed_turns
            .saturating_add(r.completed_turns.max(0) as u64);
        self.errors_429 = self.errors_429.saturating_add(r.errors_429.max(0) as u64);
        self.errors_other = self
            .errors_other
            .saturating_add(r.errors_other.max(0) as u64);
        self.requests_429_tracked = self
            .requests_429_tracked
            .saturating_add(r.requests_429_tracked.max(0) as u64);
        self.billed_usd += r.billed_usd.max(0.0);
        self.shadow_usd += r.shadow_usd.max(0.0);
        self.weighted_units += r.weighted_units.max(0.0);
        self.unpriced_requests = self
            .unpriced_requests
            .saturating_add(r.unpriced_requests.max(0) as u64);
        self.calls_in_long_tier = self
            .calls_in_long_tier
            .saturating_add(r.calls_in_long_tier.max(0) as u64);
        self.calls_above_80pct_ctx = self
            .calls_above_80pct_ctx
            .saturating_add(r.calls_above_80pct_ctx.max(0) as u64);

        self.latency_count = self
            .latency_count
            .saturating_add(r.latency_count.max(0) as u64);
        self.latency_sum_ms = self
            .latency_sum_ms
            .saturating_add(r.latency_sum_ms.max(0) as u64);
        if let Some(mn) = r.latency_min_ms.filter(|&v| v >= 0).map(|v| v as u64) {
            self.latency_min_ms = Some(self.latency_min_ms.map_or(mn, |v| v.min(mn)));
        }
        if let Some(mx) = r.latency_max_ms.filter(|&v| v >= 0).map(|v| v as u64) {
            self.latency_max_ms = Some(self.latency_max_ms.map_or(mx, |v| v.max(mx)));
        }
        hist_merge(&mut self.latency_hist, &r.latency_hist);

        self.ttft_count = self.ttft_count.saturating_add(r.ttft_count.max(0) as u64);
        self.ttft_sum_ms = self.ttft_sum_ms.saturating_add(r.ttft_sum_ms.max(0) as u64);
        if let Some(mn) = r.ttft_min_ms.filter(|&v| v >= 0).map(|v| v as u64) {
            self.ttft_min_ms = Some(self.ttft_min_ms.map_or(mn, |v| v.min(mn)));
        }
        if let Some(mx) = r.ttft_max_ms.filter(|&v| v >= 0).map(|v| v as u64) {
            self.ttft_max_ms = Some(self.ttft_max_ms.map_or(mx, |v| v.max(mx)));
        }
        hist_merge(&mut self.ttft_hist, &r.ttft_hist);

        self.context_in_count = self
            .context_in_count
            .saturating_add(r.context_in_count.max(0) as u64);
        self.context_in_sum = self
            .context_in_sum
            .saturating_add(r.context_in_sum.max(0) as u64);
        if let Some(mn) = r.context_in_min.filter(|&v| v >= 0).map(|v| v as u64) {
            self.context_in_min = Some(self.context_in_min.map_or(mn, |v| v.min(mn)));
        }
        if let Some(mx) = r.context_in_max.filter(|&v| v >= 0).map(|v| v as u64) {
            self.context_in_max = Some(self.context_in_max.map_or(mx, |v| v.max(mx)));
        }
        hist_merge(&mut self.context_in_hist, &r.context_in_hist);

        let ts_ref = if r.last_ts_ms > 0 { r.last_ts_ms } else { r.bucket_ts_ms };
        if ts_ref >= self.last_ts_ms {
            self.last_ts_ms = ts_ref;
            if !model.is_empty() && model != "unknown" {
                self.last_model = Some(model.to_string());
            }
        }
    }

    fn add_event(&mut self, r: &UsageEvent, model: &str) {
        if let Some(ref tok) = r.tokens {
            self.input_uncached = self
                .input_uncached
                .saturating_add(tok.input_uncached.unwrap_or(0));
            self.tokens_cached = self
                .tokens_cached
                .saturating_add(tok.cache_read.unwrap_or(0));
            self.cache_write_5m = self
                .cache_write_5m
                .saturating_add(tok.cache_write_5m.unwrap_or(0));
            self.cache_write_1h = self
                .cache_write_1h
                .saturating_add(tok.cache_write_1h.unwrap_or(0));
            self.cache_write_other = self
                .cache_write_other
                .saturating_add(tok.cache_write_other.unwrap_or(0));
            self.input_tool_use = self
                .input_tool_use
                .saturating_add(tok.input_tool_use.unwrap_or(0));
            self.tokens_out = self
                .tokens_out
                .saturating_add(tok.output_visible.unwrap_or(0));
            self.tokens_thought = self
                .tokens_thought
                .saturating_add(tok.output_thought.unwrap_or(0));
            if let Some(tin) = tok.context_tier_input() {
                if tin > 0 || r.outcome.completed_turns > 0 {
                    self.context_ins.push(tin);
                    self.context_in_count += 1;
                    self.context_in_sum = self.context_in_sum.saturating_add(tin);
                    self.context_in_min = Some(self.context_in_min.map_or(tin, |v| v.min(tin)));
                    self.context_in_max = Some(self.context_in_max.map_or(tin, |v| v.max(tin)));
                    let bin = crate::rollups_store::hist_bin_index(&CONTEXT_IN_HIST_EDGES, tin);
                    self.context_in_hist[bin] += 1;
                }
                let call_units = r.outcome.completed_turns.max(1);
                if r.target.context_tier == crate::events::ContextTier::Long
                    || r.target
                        .tier_cutoff_tokens
                        .is_some_and(|c| c > 0 && tin > c)
                {
                    self.calls_in_long_tier = self.calls_in_long_tier.saturating_add(call_units);
                }
                if r.target
                    .tier_cutoff_tokens
                    .is_some_and(|c| c > 0 && tin.saturating_mul(100) >= c.saturating_mul(80))
                {
                    self.calls_above_80pct_ctx =
                        self.calls_above_80pct_ctx.saturating_add(call_units);
                }
            }
        }
        let reqs = r.outcome.http_attempts.max(r.outcome.errors_429);
        self.requests = self.requests.saturating_add(reqs);
        self.completed_turns = self
            .completed_turns
            .saturating_add(r.outcome.completed_turns);
        self.requests_429_tracked = self
            .requests_429_tracked
            .saturating_add(r.outcome.requests_429_tracked);
        self.errors_429 = self.errors_429.saturating_add(r.outcome.errors_429);
        self.errors_other = self.errors_other.saturating_add(r.outcome.errors_other);
        if let Some(ref c) = r.cost {
            self.billed_usd += c.billed_usd.unwrap_or(0.0);
            self.shadow_usd += c.shadow_usd.unwrap_or(0.0);
            self.weighted_units += c.weighted_units.as_ref().map_or(0.0, |w| w.value);
        }
        let has_usd = r
            .cost
            .as_ref()
            .is_some_and(|c| c.billed_usd.is_some() || c.shadow_usd.is_some());
        if r.outcome.completed_turns > 0 && !has_usd {
            self.unpriced_requests = self
                .unpriced_requests
                .saturating_add(r.outcome.completed_turns);
        }
        if let Some(lat) = r.outcome.latency_ms {
            self.latencies_ms.push(lat);
            self.latency_count += 1;
            self.latency_sum_ms = self.latency_sum_ms.saturating_add(lat);
            self.latency_min_ms = Some(self.latency_min_ms.map_or(lat, |v| v.min(lat)));
            self.latency_max_ms = Some(self.latency_max_ms.map_or(lat, |v| v.max(lat)));
            let bin =
                crate::rollups_store::hist_bin_index(&crate::rollups_store::LATENCY_HIST_EDGES, lat);
            self.latency_hist[bin] += 1;
        }
        if let Some(ttft) = r.outcome.ttft_ms {
            self.ttfts_ms.push(ttft);
            self.ttft_count += 1;
            self.ttft_sum_ms = self.ttft_sum_ms.saturating_add(ttft);
            self.ttft_min_ms = Some(self.ttft_min_ms.map_or(ttft, |v| v.min(ttft)));
            self.ttft_max_ms = Some(self.ttft_max_ms.map_or(ttft, |v| v.max(ttft)));
            let bin =
                crate::rollups_store::hist_bin_index(&crate::rollups_store::LATENCY_HIST_EDGES, ttft);
            self.ttft_hist[bin] += 1;
        }
        if r.ts_ms >= self.last_ts_ms {
            self.last_ts_ms = r.ts_ms;
            if !model.is_empty() && model != "unknown" {
                self.last_model = Some(model.to_string());
            }
        }
    }

    fn compute_latency_stats(&self) -> LatencyStats {
        if !self.latencies_ms.is_empty() {
            let mut s = self.latencies_ms.clone();
            s.sort_unstable();
            let avg_ms = s.iter().sum::<u64>() / s.len() as u64;
            return LatencyStats::Available {
                p50_ms: percentile_ms(&s, 50.0).unwrap_or(avg_ms),
                p90_ms: percentile_ms(&s, 90.0).unwrap_or(avg_ms),
                p95_ms: percentile_ms(&s, 95.0).unwrap_or(avg_ms),
                p99_ms: percentile_ms(&s, 99.0).unwrap_or(avg_ms),
                max_ms: *s.last().unwrap_or(&avg_ms),
                avg_ms,
                sample_count: s.len() as u64,
            };
        }
        latency_stats_from_hist(
            &self.latency_hist,
            self.latency_count,
            self.latency_sum_ms,
            self.latency_min_ms,
            self.latency_max_ms,
            self.requests,
        )
    }

    fn compute_ttft_stats(&self) -> LatencyStats {
        if !self.ttfts_ms.is_empty() {
            let mut s = self.ttfts_ms.clone();
            s.sort_unstable();
            let avg_ms = s.iter().sum::<u64>() / s.len() as u64;
            return LatencyStats::Available {
                p50_ms: percentile_ms(&s, 50.0).unwrap_or(avg_ms),
                p90_ms: percentile_ms(&s, 90.0).unwrap_or(avg_ms),
                p95_ms: percentile_ms(&s, 95.0).unwrap_or(avg_ms),
                p99_ms: percentile_ms(&s, 99.0).unwrap_or(avg_ms),
                max_ms: *s.last().unwrap_or(&avg_ms),
                avg_ms,
                sample_count: s.len() as u64,
            };
        }
        latency_stats_from_hist(
            &self.ttft_hist,
            self.ttft_count,
            self.ttft_sum_ms,
            self.ttft_min_ms,
            self.ttft_max_ms,
            self.requests,
        )
    }

    fn compute_context_summary(&self) -> ContextSummary {
        if !self.context_ins.is_empty() {
            let mut s = self.context_ins.clone();
            s.sort_unstable();
            return ContextSummary {
                p50_input_tokens: percentile_ms(&s, 50.0),
                p95_input_tokens: percentile_ms(&s, 95.0),
                max_input_tokens: s.last().copied(),
                calls_in_long_tier: self.calls_in_long_tier,
                calls_above_80pct_ctx: self.calls_above_80pct_ctx,
            };
        }
        ContextSummary {
            p50_input_tokens: hist_percentile_u64(
                &CONTEXT_IN_HIST_EDGES,
                &self.context_in_hist,
                self.context_in_count,
                self.context_in_sum,
                self.context_in_min,
                self.context_in_max,
                50.0,
            ),
            p95_input_tokens: hist_percentile_u64(
                &CONTEXT_IN_HIST_EDGES,
                &self.context_in_hist,
                self.context_in_count,
                self.context_in_sum,
                self.context_in_min,
                self.context_in_max,
                95.0,
            ),
            max_input_tokens: self.context_in_max.or_else(|| {
                hist_percentile_u64(
                    &CONTEXT_IN_HIST_EDGES,
                    &self.context_in_hist,
                    self.context_in_count,
                    self.context_in_sum,
                    self.context_in_min,
                    self.context_in_max,
                    100.0,
                )
            }),
            calls_in_long_tier: self.calls_in_long_tier,
            calls_above_80pct_ctx: self.calls_above_80pct_ctx,
        }
    }

    fn to_summary_parts(
        &self,
        window_mins: f64,
    ) -> (
        TokenSummary,
        RequestSummary,
        CostSummary,
        LatencyStats,
        LatencyStats,
        ContextSummary,
    ) {
        let tin = self.tokens_in();
        let uncached = tin.saturating_sub(self.tokens_cached);
        let generated = self.generated_tokens();
        let non_cached = uncached.saturating_add(generated);
        let total = tin.saturating_add(generated);
        let hit = if tin > 0 { round4(self.tokens_cached as f64 / tin as f64) } else { 0.0 };
        let eff_mins = window_mins.max(1.0);
        let tracked = self.errors_429 > 0 || self.requests_429_tracked > 0 || self.requests == 0;
        let tokens = TokenSummary {
            input_uncached: self.input_uncached,
            cache_read: self.tokens_cached,
            cache_write_5m: self.cache_write_5m,
            cache_write_1h: self.cache_write_1h,
            cache_write_other: self.cache_write_other,
            input_tool_use: self.input_tool_use,
            output_visible: self.tokens_out,
            output_thought: self.tokens_thought,
            total_input: tin,
            non_cached,
            generated,
            total,
            cache_hit_ratio: hit,
        };
        let errors_429_cap = compute_errors_429_cap(
            self.errors_429,
            self.requests_429_tracked,
            self.requests,
            self.last_ts_ms,
        );
        let requests = RequestSummary {
            http_attempts: self.requests,
            completed_turns: self.completed_turns,
            errors_429: self.errors_429,
            errors_429_cap,
            errors_other: self.errors_other,
            requests_429_tracked: self.requests_429_tracked,
            errors_429_tracked: tracked,
            rpm: round4(self.requests as f64 / eff_mins),
        };
        let cost = CostSummary {
            billed_usd: round6(self.billed_usd),
            shadow_usd: round6(self.shadow_usd),
            weighted_units: round4(self.weighted_units),
            unpriced_requests: self.unpriced_requests,
        };
        let lat = self.compute_latency_stats();
        let ttft = self.compute_ttft_stats();
        let ctx = self.compute_context_summary();
        (tokens, requests, cost, lat, ttft, ctx)
    }

    fn into_metrics_value(self, window_mins: f64, grand_total: u64) -> Value {
        let (tokens, requests, cost, lat_stats, ttft_stats, ctx) =
            self.to_summary_parts(window_mins);
        let tin = tokens.total_input;
        let uncached = tin.saturating_sub(tokens.cache_read);
        let generated = tokens.generated;
        let non_cached = tokens.non_cached;
        let total = tokens.total;
        let avg_in = if requests.http_attempts > 0 {
            round2(tin as f64 / requests.http_attempts as f64)
        } else {
            0.0
        };
        let eff_mins = window_mins.max(1.0);
        let req_pm_raw = requests.http_attempts as f64 / eff_mins;
        let share = if grand_total > 0 {
            round2((total as f64 / grand_total as f64) * 100.0)
        } else {
            0.0
        };
        json!({
            "tokens_in": tin,
            "uncached_input_tokens": uncached,
            "tokens_cached": tokens.cache_read,
            "cache_write_5m": tokens.cache_write_5m,
            "cache_write_1h": tokens.cache_write_1h,
            "cache_write_other": tokens.cache_write_other,
            "input_tool_use": tokens.input_tool_use,
            "tokens_out": tokens.output_visible,
            "tokens_thought": tokens.output_thought,
            "non_cached_tokens": non_cached,
            "generated_tokens": generated,
            "total_tokens": total,
            "avg_input_per_req": avg_in,
            "cache_hit_ratio": tokens.cache_hit_ratio,
            "requests": requests.http_attempts,
            "completed_turns": requests.completed_turns,
            "requests_429_tracked": requests.requests_429_tracked,
            "errors_429": requests.errors_429,
            "errors_429_capability": requests.errors_429_cap,
            "errors_other": requests.errors_other,
            "errors_429_tracked": requests.errors_429_tracked,
            "requests_per_min": round4(req_pm_raw),
            "requests_per_hr": round2(req_pm_raw * 60.0),
            "tokens_per_min": round2(total as f64 / eff_mins),
            "non_cached_tokens_per_min": round2(non_cached as f64 / eff_mins),
            "generated_tokens_per_min": round2(generated as f64 / eff_mins),
            "share_of_total_tokens_pct": share,
            "latency_p50_ms": lat_stats.p50_ms(),
            "latency_p95_ms": lat_stats.p95_ms(),
            "latency_p99_ms": lat_stats.p99_ms(),
            "latency_ms": lat_stats,
            "ttft_p50_ms": ttft_stats.p50_ms(),
            "ttft_p95_ms": ttft_stats.p95_ms(),
            "ttft_ms": ttft_stats,
            "cost": cost,
            "context": ctx,
            "last_model": self.last_model,
        })
    }
}

pub struct UsageReport {
    pub summary: Value,
    pub summary_report: SummaryReport,
    pub rows: Vec<UsageRow>,
    pub trace_buckets: Vec<Value>,
    pub by_agent_series: Vec<Value>,
    pub grouped_series: Option<Vec<Value>>,
    pub window_ms: i64,
    pub step_ms: i64,
    pub from_ms: i64,
    pub to_ms: i64,
    pub rollup_tier: &'static str,
    pub partial_data: bool,
    pub source_cursor_watermark: Option<i64>,
}

pub struct UsageQuery<'a> {
    pub store: &'a Store,
    pub since_ms: i64,
    pub until_ms: Option<i64>,
    pub now_ms: i64,
    pub is_all: bool,
    pub is_peak_hour: bool,
    pub fixed_step_ms: Option<i64>,
    pub endpoint_filter: Option<&'a str>,
    pub bucket_filter: Option<&'a str>,
    pub agent_filter: Option<&'a str>,
    pub model_filter: Option<&'a str>,
    pub slot_filter: Option<&'a str>,
    pub query_filter: Option<&'a str>,
    pub group_by: Option<UsageGroupBy>,
    pub group_focus: Option<&'a str>,
    pub rank_by: Option<&'a str>,
    pub fallback_earliest_ms: Option<i64>,
    pub agent_models: &'a HashMap<String, String>,
    pub model_lookup: &'a ModelMetaLookup,
}

#[derive(Debug, Clone, Default)]
pub struct UsageEventsFilter {
    pub task_id: Option<String>,
    pub session_id: Option<String>,
    pub agent_id: Option<String>,
    pub bucket_key: Option<String>,
    pub endpoint: Option<String>,
    pub model: Option<String>,
    pub since_ms: i64,
    pub until_ms: Option<i64>,
    pub limit: Option<usize>,
}

pub fn resolved_record_model<'a>(
    r: &'a UsageEvent,
    agent_models: &'a HashMap<String, String>,
) -> &'a str {
    let m = r.target.model.trim();
    if !m.is_empty() && m != "unknown" {
        return m;
    }
    agent_models
        .get(r.provenance.agent_id.trim())
        .map(String::as_str)
        .unwrap_or("unknown")
}

#[derive(Clone, Copy)]
enum SeriesPointMode {
    Full,
    Compact,
    CompactWithLatency,
}

fn series_point(
    ts_ms: i64,
    acc: UsageAccum,
    step_mins: f64,
    grand_total: u64,
    mode: SeriesPointMode,
) -> Value {
    if acc.requests == 0
        && acc.errors_429 == 0
        && acc.total_tokens() == 0
        && acc.latency_count == 0
        && acc.latencies_ms.is_empty()
    {
        return json!({ "ts_ms": ts_ms, "requests": 0 });
    }
    if !matches!(mode, SeriesPointMode::Full) {
        let mut obj = serde_json::Map::new();
        obj.insert("ts_ms".into(), json!(ts_ms));
        obj.insert("requests".into(), json!(acc.requests));
        let tin = acc.tokens_in();
        if tin > 0 { obj.insert("tokens_in".into(), json!(tin)); }
        if acc.tokens_cached > 0 { obj.insert("tokens_cached".into(), json!(acc.tokens_cached)); }
        if acc.tokens_out > 0 { obj.insert("tokens_out".into(), json!(acc.tokens_out)); }
        if acc.tokens_thought > 0 { obj.insert("tokens_thought".into(), json!(acc.tokens_thought)); }
        if acc.errors_429 > 0 { obj.insert("errors_429".into(), json!(acc.errors_429)); }
        if acc.billed_usd > 0.0 { obj.insert("billed_usd".into(), json!(round6(acc.billed_usd))); }
        if acc.shadow_usd > 0.0 { obj.insert("shadow_usd".into(), json!(round6(acc.shadow_usd))); }
        if matches!(mode, SeriesPointMode::CompactWithLatency) {
            let lat = acc.compute_latency_stats();
            if let Some(p50) = lat.p50_ms() { obj.insert("latency_p50_ms".into(), json!(p50)); }
            if let Some(p95) = lat.p95_ms() { obj.insert("latency_p95_ms".into(), json!(p95)); }
            if let Some(p99) = lat.p99_ms() { obj.insert("latency_p99_ms".into(), json!(p99)); }
        }
        return Value::Object(obj);
    }
    let mut val = acc.into_metrics_value(step_mins, grand_total);
    if let Some(obj) = val.as_object_mut() {
        obj.insert("ts_ms".into(), json!(ts_ms));
        if obj.get("latency_p50_ms").is_some_and(Value::is_null) { obj.remove("latency_p50_ms"); }
        if obj.get("latency_p95_ms").is_some_and(Value::is_null) { obj.remove("latency_p95_ms"); }
        if obj.get("latency_p99_ms").is_some_and(Value::is_null) { obj.remove("latency_p99_ms"); }
        if obj.get("ttft_p50_ms").is_some_and(Value::is_null) { obj.remove("ttft_p50_ms"); }
        if obj.get("ttft_p95_ms").is_some_and(Value::is_null) { obj.remove("ttft_p95_ms"); }
        if obj.get("last_model").is_some_and(Value::is_null) { obj.remove("last_model"); }
    }
    val
}

type RankedAgentRow = (String, u64, u64, u64, u64, Option<String>);

enum SeriesInput<'a> {
    Events(&'a [UsageEvent]),
    Rollups(&'a [UsageRollupRow]),
}

struct SeriesGridArgs<'a> {
    input: SeriesInput<'a>,
    agent_models: &'a HashMap<String, String>,
    model_lookup: &'a ModelMetaLookup,
    ranked_agents: &'a [RankedAgentRow],
    group_by: Option<UsageGroupBy>,
    group_focus: Option<&'a str>,
    rank_by: Option<&'a str>,
    grid_start_ms: i64,
    grid_end_ms: i64,
    step_ms: i64,
    grand_total: u64,
}

struct RankedGroupRow {
    key: String,
    total_tokens: u64,
    non_cached_tokens: u64,
    generated_tokens: u64,
    requests: u64,
    uncached_input_tokens: u64,
    tokens_cached: u64,
    tokens_out: u64,
    tokens_thought: u64,
    latency_p95_ms: u64,
    cache_hit_pct: f64,
    error_429_pct: f64,
    billed_usd: f64,
    shadow_usd: f64,
}

fn build_series_grid(args: SeriesGridArgs<'_>) -> (Vec<Value>, Vec<Value>, Option<Vec<Value>>) {
    let SeriesGridArgs {
        input,
        agent_models,
        model_lookup,
        ranked_agents,
        group_by,
        group_focus,
        rank_by,
        grid_start_ms,
        grid_end_ms,
        step_ms,
        grand_total,
    } = args;
    let top_set: HashSet<&str> =
        ranked_agents.iter().take(TOP_AGENT_SERIES).map(|r| r.0.as_str()).collect();
    let mut grid_ts = Vec::new();
    let mut ts = grid_start_ms;
    while ts <= grid_end_ms {
        grid_ts.push(ts);
        ts = ts.saturating_add(step_ms);
        if grid_ts.len() >= 1000 {
            break;
        }
    }
    if grid_ts.is_empty() {
        grid_ts.push(grid_end_ms);
    }

    let mut totals_series: BTreeMap<i64, UsageAccum> =
        grid_ts.iter().map(|&t| (t, UsageAccum::default())).collect();
    let mut agent_series: HashMap<String, BTreeMap<i64, UsageAccum>> = HashMap::new();
    let mut group_totals: BTreeMap<String, UsageAccum> = BTreeMap::new();
    let mut group_buckets: HashMap<String, BTreeMap<i64, UsageAccum>> = HashMap::new();
    let custom_group = group_by.filter(|g| !matches!(g, UsageGroupBy::TokenType));

    match input {
        SeriesInput::Events(records) => {
            for r in records {
                let m = resolved_record_model(r, agent_models);
                let ag_trim = r.provenance.agent_id.trim();
                let ag = if ag_trim.is_empty() { "unknown" } else { ag_trim };
                let bucket_ts = ((r.ts_ms / step_ms) * step_ms).clamp(grid_start_ms, grid_end_ms);
                totals_series.entry(bucket_ts).or_default().add_event(r, m);
                let ag_key = if top_set.contains(ag) { ag } else { "Others" };
                agent_series
                    .entry(ag_key.to_string())
                    .or_default()
                    .entry(bucket_ts)
                    .or_default()
                    .add_event(r, m);
                if let Some(gb) = custom_group {
                    let gkey = record_group_key(r, m, model_lookup, gb);
                    group_totals.entry(gkey.clone()).or_default().add_event(r, m);
                    group_buckets
                        .entry(gkey)
                        .or_default()
                        .entry(bucket_ts)
                        .or_default()
                        .add_event(r, m);
                }
            }
        }
        SeriesInput::Rollups(rows) => {
            for r in rows {
                let m = resolved_rollup_model(r, agent_models);
                let ag_trim = r.agent_id.trim();
                let ag = if ag_trim.is_empty() { "unknown" } else { ag_trim };
                let bucket_ts =
                    ((r.bucket_ts_ms / step_ms) * step_ms).clamp(grid_start_ms, grid_end_ms);
                totals_series.entry(bucket_ts).or_default().add_rollup_row(r, m);
                let ag_key = if top_set.contains(ag) { ag } else { "Others" };
                agent_series
                    .entry(ag_key.to_string())
                    .or_default()
                    .entry(bucket_ts)
                    .or_default()
                    .add_rollup_row(r, m);
                if let Some(gb) = custom_group {
                    let gkey = row_group_key(r, m, model_lookup, gb);
                    group_totals
                        .entry(gkey.clone())
                        .or_default()
                        .add_rollup_row(r, m);
                    group_buckets
                        .entry(gkey)
                        .or_default()
                        .entry(bucket_ts)
                        .or_default()
                        .add_rollup_row(r, m);
                }
            }
        }
    }

    let step_mins = (step_ms as f64 / 60_000.0).max(1.0);
    let mut totals_snapshot: BTreeMap<i64, (u64, u64, u64, u64, u64, u64)> = BTreeMap::new();
    let trace_buckets: Vec<Value> = grid_ts
        .iter()
        .map(|t| {
            let acc = totals_series.remove(t).unwrap_or_default();
            if matches!(group_by, Some(UsageGroupBy::TokenType)) {
                let uncached = acc.tokens_in().saturating_sub(acc.tokens_cached);
                totals_snapshot.insert(
                    *t,
                    (
                        uncached,
                        acc.tokens_cached,
                        acc.tokens_out,
                        acc.tokens_thought,
                        acc.requests,
                        acc.errors_429,
                    ),
                );
            }
            series_point(*t, acc, step_mins, grand_total, SeriesPointMode::Full)
        })
        .collect();
    let mut build_points = |key: &str| -> Vec<Value> {
        let mut map = agent_series.remove(key).unwrap_or_default();
        grid_ts
            .iter()
            .map(|&t| {
                series_point(
                    t,
                    map.remove(&t).unwrap_or_default(),
                    step_mins,
                    grand_total,
                    SeriesPointMode::Compact,
                )
            })
            .collect()
    };
    let mut by_agent_series: Vec<Value> = ranked_agents
        .iter()
        .take(TOP_AGENT_SERIES)
        .map(|(agent, tot, nc, gen, reqs, last_model)| {
            let share = if grand_total > 0 { round2((*tot as f64 / grand_total as f64) * 100.0) } else { 0.0 };
            json!({
                "agent": agent, "total_tokens": tot, "non_cached_tokens": nc,
                "generated_tokens": gen, "requests": reqs, "share_of_total_tokens_pct": share,
                "last_model": last_model, "is_others": false, "points": build_points(agent),
            })
        })
        .collect();
    if ranked_agents.len() > TOP_AGENT_SERIES {
        let rest = &ranked_agents[TOP_AGENT_SERIES..];
        let (tot, nc, gen, reqs) = rest.iter().fold((0u64, 0u64, 0u64, 0u64), |a, r| {
            (a.0.saturating_add(r.1), a.1.saturating_add(r.2), a.2.saturating_add(r.3), a.3.saturating_add(r.4))
        });
        let share = if grand_total > 0 { round2((tot as f64 / grand_total as f64) * 100.0) } else { 0.0 };
        by_agent_series.push(json!({
            "agent": "Others", "total_tokens": tot, "non_cached_tokens": nc,
            "generated_tokens": gen, "requests": reqs, "share_of_total_tokens_pct": share,
            "last_model": Value::Null, "is_others": true, "others_count": rest.len(),
            "points": build_points("Others"),
        }));
    }

    let grouped_series = group_by.map(|gb| match gb {
        UsageGroupBy::TokenType => build_token_type_series(&grid_ts, &totals_snapshot, grand_total),
        _ => build_ranked_group_series(
            &grid_ts,
            group_totals,
            group_buckets,
            group_focus,
            rank_by,
            step_mins,
            grand_total,
        ),
    });

    (trace_buckets, by_agent_series, grouped_series)
}

fn build_token_type_series(
    grid_ts: &[i64],
    totals_snapshot: &BTreeMap<i64, (u64, u64, u64, u64, u64, u64)>,
    grand_total: u64,
) -> Vec<Value> {
    let specs = [
        ("uncached_input", "Uncached Input"),
        ("cached_input", "Cached Input"),
        ("output", "Output"),
        ("thought", "Thought"),
    ];
    let mut sum_by_type = [0u64; 4];
    let mut req_total = 0u64;
    for &(uncached, cached, out, thought, reqs, _) in totals_snapshot.values() {
        sum_by_type[0] = sum_by_type[0].saturating_add(uncached);
        sum_by_type[1] = sum_by_type[1].saturating_add(cached);
        sum_by_type[2] = sum_by_type[2].saturating_add(out);
        sum_by_type[3] = sum_by_type[3].saturating_add(thought);
        req_total = req_total.saturating_add(reqs);
    }
    specs
        .iter()
        .enumerate()
        .map(|(idx, (key, label))| {
            let tot = sum_by_type[idx];
            let share = if grand_total > 0 { round2((tot as f64 / grand_total as f64) * 100.0) } else { 0.0 };
            let pts: Vec<Value> = grid_ts
                .iter()
                .map(|t| {
                    let (uncached, cached, out, thought, reqs, e429) =
                        totals_snapshot.get(t).copied().unwrap_or_default();
                    let tok = match idx {
                        0 => uncached,
                        1 => cached,
                        2 => out,
                        _ => thought,
                    };
                    if tok == 0 && reqs == 0 {
                        json!({ "ts_ms": t, "requests": 0, "tokens": 0 })
                    } else {
                        json!({
                            "ts_ms": t,
                            "tokens": tok,
                            "requests": reqs,
                            "errors_429": e429,
                            "tokens_in": if idx <= 1 { tok } else { 0 },
                            "uncached_input_tokens": if idx == 0 { tok } else { 0 },
                            "tokens_cached": if idx == 1 { tok } else { 0 },
                            "tokens_out": if idx == 2 { tok } else { 0 },
                            "tokens_thought": if idx == 3 { tok } else { 0 },
                        })
                    }
                })
                .collect();
            json!({
                "key": key,
                "label": label,
                "tokens": tot,
                "total_tokens": tot,
                "requests": req_total,
                "share_of_total_tokens_pct": share,
                "is_others": false,
                "points": pts,
            })
        })
        .collect()
}

fn build_ranked_group_series(
    grid_ts: &[i64],
    group_totals: BTreeMap<String, UsageAccum>,
    mut group_buckets: HashMap<String, BTreeMap<i64, UsageAccum>>,
    group_focus: Option<&str>,
    rank_by: Option<&str>,
    step_mins: f64,
    grand_total: u64,
) -> Vec<Value> {
    let mut ranked: Vec<RankedGroupRow> = group_totals
        .iter()
        .map(|(k, acc)| {
            let p95 = acc.compute_latency_stats().p95_ms().unwrap_or(0);
            let tin = acc.tokens_in();
            let cache_hit_pct = if tin > 0 {
                (acc.tokens_cached as f64 / tin as f64) * 100.0
            } else {
                0.0
            };
            let error_429_pct = if acc.requests > 0 {
                (acc.errors_429 as f64 / acc.requests as f64) * 100.0
            } else {
                0.0
            };
            RankedGroupRow {
                key: k.clone(),
                total_tokens: acc.total_tokens(),
                non_cached_tokens: acc.non_cached_tokens(),
                generated_tokens: acc.generated_tokens(),
                requests: acc.requests,
                uncached_input_tokens: tin.saturating_sub(acc.tokens_cached),
                tokens_cached: acc.tokens_cached,
                tokens_out: acc.tokens_out,
                tokens_thought: acc.tokens_thought,
                latency_p95_ms: p95,
                cache_hit_pct,
                error_429_pct,
                billed_usd: acc.billed_usd,
                shadow_usd: acc.shadow_usd,
            }
        })
        .collect();
    let metric_key = rank_by.map(str::trim).unwrap_or("tokens_all");
    ranked.sort_by(|a, b| {
        let primary = match metric_key {
            "requests" | "rpm" | "qps" => b.requests.cmp(&a.requests),
            "tokens_uncached" => b.uncached_input_tokens.cmp(&a.uncached_input_tokens),
            "tokens_cached" => b.tokens_cached.cmp(&a.tokens_cached),
            "tokens_out" => b.tokens_out.cmp(&a.tokens_out),
            "tokens_thought" => b.tokens_thought.cmp(&a.tokens_thought),
            "latency_p95_ms" => b.latency_p95_ms.cmp(&a.latency_p95_ms),
            "cache_hit_pct" => b.cache_hit_pct.total_cmp(&a.cache_hit_pct),
            "error_429_pct" => b.error_429_pct.total_cmp(&a.error_429_pct),
            _ => b.total_tokens.cmp(&a.total_tokens),
        };
        primary
            .then_with(|| b.total_tokens.cmp(&a.total_tokens))
            .then_with(|| b.requests.cmp(&a.requests))
            .then_with(|| a.key.cmp(&b.key))
    });

    let mut selected: Vec<&RankedGroupRow> = ranked.iter().take(TOP_GROUPED_SERIES).collect();
    let mut top_keys: HashSet<String> = selected.iter().map(|r| r.key.clone()).collect();
    if let Some(fk) = group_focus.map(str::trim).filter(|s| !s.is_empty()) {
        if !top_keys.contains(fk) {
            if let Some(focus_row) = ranked.iter().find(|r| r.key == fk) {
                top_keys.insert(focus_row.key.clone());
                selected.push(focus_row);
            }
        }
    }
    let mut others_buckets: BTreeMap<i64, UsageAccum> = BTreeMap::new();
    let rest: Vec<&RankedGroupRow> = ranked.iter().filter(|r| !top_keys.contains(&r.key)).collect();
    if !rest.is_empty() {
        for (k, map) in &group_buckets {
            if !top_keys.contains(k) {
                for (bt, acc) in map {
                    others_buckets.entry(*bt).or_default().merge_from(acc);
                }
            }
        }
    }
    let pt_mode = SeriesPointMode::CompactWithLatency;
    let mut out: Vec<Value> = selected
        .iter()
        .map(|r| {
            let mut map = group_buckets.remove(&r.key).unwrap_or_default();
            let pts: Vec<Value> = grid_ts
                .iter()
                .map(|&t| series_point(t, map.remove(&t).unwrap_or_default(), step_mins, grand_total, pt_mode))
                .collect();
            let share = if grand_total > 0 { round2((r.total_tokens as f64 / grand_total as f64) * 100.0) } else { 0.0 };
            json!({
                "key": r.key,
                "label": r.key,
                "total_tokens": r.total_tokens,
                "non_cached_tokens": r.non_cached_tokens,
                "generated_tokens": r.generated_tokens,
                "uncached_input_tokens": r.uncached_input_tokens,
                "tokens_cached": r.tokens_cached,
                "tokens_out": r.tokens_out,
                "tokens_thought": r.tokens_thought,
                "requests": r.requests,
                "billed_usd": round6(r.billed_usd),
                "shadow_usd": round6(r.shadow_usd),
                "share_of_total_tokens_pct": share,
                "is_others": false,
                "points": pts,
            })
        })
        .collect();
    if !rest.is_empty() {
        let (tot, nc, gen, reqs, busd, susd) = rest.iter().fold(
            (0u64, 0u64, 0u64, 0u64, 0.0_f64, 0.0_f64),
            |a, r| {
                (
                    a.0.saturating_add(r.total_tokens),
                    a.1.saturating_add(r.non_cached_tokens),
                    a.2.saturating_add(r.generated_tokens),
                    a.3.saturating_add(r.requests),
                    a.4 + r.billed_usd,
                    a.5 + r.shadow_usd,
                )
            },
        );
        let pts: Vec<Value> = grid_ts
            .iter()
            .map(|&t| {
                series_point(t, others_buckets.remove(&t).unwrap_or_default(), step_mins, grand_total, pt_mode)
            })
            .collect();
        let share = if grand_total > 0 { round2((tot as f64 / grand_total as f64) * 100.0) } else { 0.0 };
        out.push(json!({
            "key": "Others",
            "label": "Others",
            "total_tokens": tot,
            "non_cached_tokens": nc,
            "generated_tokens": gen,
            "requests": reqs,
            "billed_usd": round6(busd),
            "shadow_usd": round6(susd),
            "share_of_total_tokens_pct": share,
            "is_others": true,
            "others_count": rest.len(),
            "points": pts,
        }));
    }
    out
}

struct StoreAgentStats {
    per_store_agent: BTreeMap<String, UsageAccum>,
    recent: BTreeMap<String, (u64, u64, u64, u64)>,
    grand_total: u64,
}

#[derive(Default)]
struct SlotBreakdownAcc {
    active_agents_now: BTreeSet<String>,
    recent_agents_24h: BTreeSet<String>,
    by_source_24h: BTreeMap<String, UsageAccum>,
    usage_5m: UsageAccum,
    tokens_24h: u64,
}

struct UsageAggMaps {
    totals: UsageAccum,
    per_agent: BTreeMap<String, UsageAccum>,
    per_provider: BTreeMap<String, UsageAccum>,
    per_source: BTreeMap<String, UsageAccum>,
    per_source_24h: BTreeMap<String, UsageAccum>,
    tokens_24h: u64,
    per_model: BTreeMap<String, UsageAccum>,
    per_endpoint: BTreeMap<String, UsageAccum>,
    per_bucket: BTreeMap<String, UsageAccum>,
    per_bucket_1h: BTreeMap<String, UsageAccum>,
    tokens_1h: u64,
    per_slot: BTreeMap<String, UsageAccum>,
    per_slot_meta: BTreeMap<String, SlotBreakdownAcc>,
    per_token_job: BTreeMap<String, UsageAccum>,
    per_row_group: BTreeMap<String, UsageAccum>,
    active_agents_now: BTreeSet<String>,
    recent_agents_24h: BTreeSet<String>,
    min_usage_ts: Option<i64>,
    has_records: bool,
}

fn filter_usage_events(q: &UsageQuery<'_>, raw_events: Vec<UsageEvent>) -> Vec<UsageEvent> {
    let ep_terms = split_csv_terms(q.endpoint_filter);
    let bk_terms = split_csv_terms(q.bucket_filter);
    let ag_terms = split_csv_terms(q.agent_filter);
    let model_terms = split_csv_terms(q.model_filter);
    let slot_terms = split_csv_terms(q.slot_filter);
    let query_ast = q.query_filter.and_then(parse_q_ast);

    raw_events
        .into_iter()
        .filter(|r| {
            let m = resolved_record_model(r, q.agent_models);
            let ep = record_endpoint(r);
            let bk = record_bucket(r, m, q.model_lookup);
            let slot = record_slot(m, q.model_lookup);
            let ag_trim = r.provenance.agent_id.trim();
            let ag = if ag_trim.is_empty() { "unknown" } else { ag_trim };
            (ep_terms.is_empty() || ep_terms.iter().any(|w| ep.eq_ignore_ascii_case(w)))
                && (bk_terms.is_empty() || bk_terms.iter().any(|w| eq_or_bucket_match(bk, w)))
                && (ag_terms.is_empty() || ag_terms.iter().any(|w| ag.eq_ignore_ascii_case(w)))
                && (model_terms.is_empty()
                    || model_terms.iter().any(|w| model_filter_matches(m, w)))
                && (slot_terms.is_empty() || slot_terms.iter().any(|w| slot.eq_ignore_ascii_case(w)))
                && query_ast.as_ref().is_none_or(|ast| eval_q_ast(ast, r, m, q.model_lookup))
        })
        .collect()
}

fn filter_rollup_rows(q: &UsageQuery<'_>, raw_rows: Vec<UsageRollupRow>) -> Vec<UsageRollupRow> {
    let ep_terms = split_csv_terms(q.endpoint_filter);
    let bk_terms = split_csv_terms(q.bucket_filter);
    let ag_terms = split_csv_terms(q.agent_filter);
    let model_terms = split_csv_terms(q.model_filter);
    let slot_terms = split_csv_terms(q.slot_filter);
    let query_ast = q.query_filter.and_then(parse_q_ast);

    raw_rows
        .into_iter()
        .filter(|r| {
            if !q.is_all && q.since_ms > 0 && r.last_ts_ms > 0 && r.last_ts_ms < q.since_ms {
                return false;
            }
            if let Some(until) = q.until_ms {
                if r.bucket_ts_ms > until {
                    return false;
                }
            }
            let m = resolved_rollup_model(r, q.agent_models);
            let ep = row_endpoint(r);
            let bk = row_bucket(r, m, q.model_lookup);
            let slot = record_slot(m, q.model_lookup);
            let ag_trim = r.agent_id.trim();
            let ag = if ag_trim.is_empty() { "unknown" } else { ag_trim };
            (ep_terms.is_empty() || ep_terms.iter().any(|w| ep.eq_ignore_ascii_case(w)))
                && (bk_terms.is_empty() || bk_terms.iter().any(|w| eq_or_bucket_match(bk, w)))
                && (ag_terms.is_empty() || ag_terms.iter().any(|w| ag.eq_ignore_ascii_case(w)))
                && (model_terms.is_empty()
                    || model_terms.iter().any(|w| model_filter_matches(m, w)))
                && (slot_terms.is_empty() || slot_terms.iter().any(|w| slot.eq_ignore_ascii_case(w)))
                && query_ast.as_ref().is_none_or(|ast| eval_q_ast_rollup(ast, r, m, q.model_lookup))
        })
        .collect()
}

fn compute_store_agent_stats(
    filtered_events: &[UsageEvent],
    agent_models: &HashMap<String, String>,
    end_ms: i64,
) -> StoreAgentStats {
    let since_15m = end_ms.saturating_sub(RECENT_AGENT_RATE_WINDOW_MS);
    let since_1h = end_ms.saturating_sub(RECENT_AGENT_1H_WINDOW_MS);
    let mut per_store_agent: BTreeMap<String, UsageAccum> = BTreeMap::new();
    let mut recent: BTreeMap<String, (u64, u64, u64, u64)> = BTreeMap::new();
    let mut grand_total: u64 = 0;
    for r in filtered_events {
        let is_store_local = r.provenance.source_kind == crate::events::SourceKind::LiveTurn
            || matches!(
                r.provenance.source_id.as_str(),
                "backfill_trace" | "backfill_telemetry" | "backfill_traj"
            )
            || (r.provenance.source_kind == crate::events::SourceKind::LegacyBackfill
                && canonical_usage_source(r) == "impromptu");
        if !is_store_local {
            continue;
        }
        let m = resolved_record_model(r, agent_models);
        let ag_trim = r.provenance.agent_id.trim();
        let ag = if ag_trim.is_empty() { "unknown".to_string() } else { ag_trim.to_string() };
        per_store_agent.entry(ag.clone()).or_default().add_event(r, m);
        let req = r.outcome.http_attempts.max(r.outcome.errors_429);
        let tok = r.tokens.as_ref().and_then(|t| t.total_tokens()).unwrap_or(0);
        grand_total = grand_total.saturating_add(tok);
        let rec = recent.entry(ag).or_default();
        if r.ts_ms >= since_15m && r.ts_ms <= end_ms {
            rec.0 = rec.0.saturating_add(req);
            rec.1 = rec.1.saturating_add(tok);
        }
        if r.ts_ms >= since_1h && r.ts_ms <= end_ms {
            rec.2 = rec.2.saturating_add(req);
            rec.3 = rec.3.saturating_add(tok);
        }
    }
    StoreAgentStats { per_store_agent, recent, grand_total }
}

fn rollup_row_total_tokens(r: &UsageRollupRow) -> u64 {
    r.total_input_tokens()
        .saturating_add(r.output_visible.max(0) as u64)
        .saturating_add(r.output_thought.max(0) as u64)
}

fn compute_store_agent_stats_from_rollups(
    filtered_rows: &[UsageRollupRow],
    agent_models: &HashMap<String, String>,
    end_ms: i64,
) -> StoreAgentStats {
    let since_15m = end_ms.saturating_sub(RECENT_AGENT_RATE_WINDOW_MS);
    let since_1h = end_ms.saturating_sub(RECENT_AGENT_1H_WINDOW_MS);
    let mut per_store_agent: BTreeMap<String, UsageAccum> = BTreeMap::new();
    let mut recent: BTreeMap<String, (u64, u64, u64, u64)> = BTreeMap::new();
    let mut grand_total: u64 = 0;
    for r in filtered_rows {
        if r.store_local_requests <= 0 {
            continue;
        }
        let m = resolved_rollup_model(r, agent_models);
        let ag_trim = r.agent_id.trim();
        let ag = if ag_trim.is_empty() { "unknown".to_string() } else { ag_trim.to_string() };
        per_store_agent.entry(ag.clone()).or_default().add_rollup_row(r, m);
        let req = (r.http_attempts.max(0) as u64).max(r.errors_429.max(0) as u64);
        let tok = rollup_row_total_tokens(r);
        grand_total = grand_total.saturating_add(tok);
        let ts_ref = if r.last_ts_ms > 0 { r.last_ts_ms } else { r.bucket_ts_ms };
        let rec = recent.entry(ag).or_default();
        if ts_ref >= since_15m && r.bucket_ts_ms <= end_ms {
            rec.0 = rec.0.saturating_add(req);
            rec.1 = rec.1.saturating_add(tok);
        }
        if ts_ref >= since_1h && r.bucket_ts_ms <= end_ms {
            rec.2 = rec.2.saturating_add(req);
            rec.3 = rec.3.saturating_add(tok);
        }
    }
    StoreAgentStats { per_store_agent, recent, grand_total }
}

fn agent_active_in_window(
    ts_ms: i64,
    agent_id: &str,
    src: &str,
    active_since_ms: i64,
    end_ms: i64,
    store_working: &HashMap<String, bool>,
) -> bool {
    let ts_upper = end_ms.saturating_add(60_000);
    if ts_ms > ts_upper || ts_ms < active_since_ms {
        return false;
    }
    let ag = agent_id.trim();
    if ag.is_empty() || ag == "unknown" {
        return false;
    }
    if src == "impromptu" && store_working.get(ag) == Some(&false) {
        return false;
    }
    true
}

fn accumulate_usage_maps(
    records: &[UsageEvent],
    agent_models: &HashMap<String, String>,
    model_lookup: &ModelMetaLookup,
    row_group_by: UsageGroupBy,
    end_ms: i64,
    store_working: &HashMap<String, bool>,
) -> UsageAggMaps {
    let active_since_ms = end_ms.saturating_sub(ACTIVE_AGENT_WINDOW_MS);
    let recent_1h_since_ms = end_ms.saturating_sub(RECENT_AGENT_1H_WINDOW_MS);
    let recent_24h_since_ms = end_ms.saturating_sub(DEFAULT_USAGE_WINDOW_MS);
    let ts_upper = end_ms.saturating_add(60_000);
    let mut agg = UsageAggMaps {
        totals: UsageAccum::default(),
        per_agent: BTreeMap::new(),
        per_provider: BTreeMap::new(),
        per_source: BTreeMap::new(),
        per_source_24h: BTreeMap::new(),
        tokens_24h: 0,
        per_model: BTreeMap::new(),
        per_endpoint: BTreeMap::new(),
        per_bucket: BTreeMap::new(),
        per_bucket_1h: BTreeMap::new(),
        tokens_1h: 0,
        per_slot: BTreeMap::new(),
        per_slot_meta: BTreeMap::new(),
        per_token_job: BTreeMap::new(),
        per_row_group: BTreeMap::new(),
        active_agents_now: BTreeSet::new(),
        recent_agents_24h: BTreeSet::new(),
        min_usage_ts: None,
        has_records: !records.is_empty(),
    };
    for r in records {
        agg.min_usage_ts = Some(agg.min_usage_ts.map_or(r.ts_ms, |m| m.min(r.ts_ms)));
        let m = resolved_record_model(r, agent_models);
        let ag_trim = r.provenance.agent_id.trim();
        let ag = if ag_trim.is_empty() { "unknown".to_string() } else { ag_trim.to_string() };
        let prov = if r.target.provider.trim().is_empty() {
            "unknown".to_string()
        } else {
            r.target.provider.trim().to_string()
        };
        let src = canonical_usage_source(r);
        let ep = record_endpoint(r).to_string();
        let bk = record_bucket(r, m, model_lookup).to_string();
        let slot = record_slot(m, model_lookup).to_string();
        let job = record_token_job(r).to_string();
        let rkey = record_group_key(r, m, model_lookup, row_group_by);
        agg.totals.add_event(r, m);
        agg.per_agent.entry(ag).or_default().add_event(r, m);
        agg.per_provider.entry(prov).or_default().add_event(r, m);
        agg.per_source.entry(src.clone()).or_default().add_event(r, m);
        agg.per_model.entry(m.to_string()).or_default().add_event(r, m);
        agg.per_endpoint.entry(ep).or_default().add_event(r, m);
        agg.per_bucket.entry(bk.clone()).or_default().add_event(r, m);
        agg.per_token_job.entry(job).or_default().add_event(r, m);
        agg.per_row_group.entry(rkey).or_default().add_event(r, m);
        if r.ts_ms >= recent_1h_since_ms && r.ts_ms <= ts_upper {
            let b1 = agg.per_bucket_1h.entry(bk).or_default();
            let before = b1.total_tokens();
            b1.add_event(r, m);
            agg.tokens_1h = agg.tokens_1h.saturating_add(b1.total_tokens().saturating_sub(before));
        }
        agg.per_slot.entry(slot.clone()).or_default().add_event(r, m);

        let in_24h = r.ts_ms >= recent_24h_since_ms && r.ts_ms <= ts_upper;
        let in_5m = r.ts_ms >= active_since_ms && r.ts_ms <= ts_upper;
        let smeta = agg.per_slot_meta.entry(slot).or_default();
        if in_5m {
            smeta.usage_5m.add_event(r, m);
        }
        if in_24h {
            let mut rec_tok = UsageAccum::default();
            rec_tok.add_event(r, m);
            let tok = rec_tok.total_tokens();
            agg.per_source_24h.entry(src.clone()).or_default().add_event(r, m);
            agg.tokens_24h = agg.tokens_24h.saturating_add(tok);
            smeta.by_source_24h.entry(src.clone()).or_default().add_event(r, m);
            smeta.tokens_24h = smeta.tokens_24h.saturating_add(tok);
        }
        if !ag_trim.is_empty() && ag_trim != "unknown" {
            if in_24h {
                agg.recent_agents_24h.insert(ag_trim.to_string());
                smeta.recent_agents_24h.insert(ag_trim.to_string());
            }
            if agent_active_in_window(r.ts_ms, ag_trim, &src, active_since_ms, end_ms, store_working) {
                agg.active_agents_now.insert(ag_trim.to_string());
                smeta.active_agents_now.insert(ag_trim.to_string());
            }
        }
    }
    agg
}

fn accumulate_rollup_maps(
    rows: &[UsageRollupRow],
    agent_models: &HashMap<String, String>,
    model_lookup: &ModelMetaLookup,
    row_group_by: UsageGroupBy,
    end_ms: i64,
    store_working: &HashMap<String, bool>,
) -> UsageAggMaps {
    let active_since_ms = end_ms.saturating_sub(ACTIVE_AGENT_WINDOW_MS);
    let recent_1h_since_ms = end_ms.saturating_sub(RECENT_AGENT_1H_WINDOW_MS);
    let recent_24h_since_ms = end_ms.saturating_sub(DEFAULT_USAGE_WINDOW_MS);
    let ts_upper = end_ms.saturating_add(60_000);
    let mut agg = UsageAggMaps {
        totals: UsageAccum::default(),
        per_agent: BTreeMap::new(),
        per_provider: BTreeMap::new(),
        per_source: BTreeMap::new(),
        per_source_24h: BTreeMap::new(),
        tokens_24h: 0,
        per_model: BTreeMap::new(),
        per_endpoint: BTreeMap::new(),
        per_bucket: BTreeMap::new(),
        per_bucket_1h: BTreeMap::new(),
        tokens_1h: 0,
        per_slot: BTreeMap::new(),
        per_slot_meta: BTreeMap::new(),
        per_token_job: BTreeMap::new(),
        per_row_group: BTreeMap::new(),
        active_agents_now: BTreeSet::new(),
        recent_agents_24h: BTreeSet::new(),
        min_usage_ts: None,
        has_records: !rows.is_empty(),
    };
    for r in rows {
        let ts_ref = if r.last_ts_ms > 0 { r.last_ts_ms } else { r.bucket_ts_ms };
        agg.min_usage_ts = Some(agg.min_usage_ts.map_or(r.bucket_ts_ms, |m| m.min(r.bucket_ts_ms)));
        let m = resolved_rollup_model(r, agent_models);
        let ag_trim = r.agent_id.trim();
        let ag = if ag_trim.is_empty() { "unknown".to_string() } else { ag_trim.to_string() };
        let prov = if r.provider.trim().is_empty() {
            "unknown".to_string()
        } else {
            r.provider.trim().to_string()
        };
        let src = if r.source_id.trim().is_empty() { "unknown" } else { r.source_id.trim() };
        let ep = row_endpoint(r).to_string();
        let bk = row_bucket(r, m, model_lookup).to_string();
        let slot = record_slot(m, model_lookup).to_string();
        let job = row_token_job(r).to_string();
        let rkey = row_group_key(r, m, model_lookup, row_group_by);
        agg.totals.add_rollup_row(r, m);
        agg.per_agent.entry(ag).or_default().add_rollup_row(r, m);
        agg.per_provider.entry(prov).or_default().add_rollup_row(r, m);
        agg.per_source.entry(src.to_string()).or_default().add_rollup_row(r, m);
        agg.per_model.entry(m.to_string()).or_default().add_rollup_row(r, m);
        agg.per_endpoint.entry(ep).or_default().add_rollup_row(r, m);
        agg.per_bucket.entry(bk.clone()).or_default().add_rollup_row(r, m);
        agg.per_token_job.entry(job).or_default().add_rollup_row(r, m);
        agg.per_row_group.entry(rkey).or_default().add_rollup_row(r, m);
        if ts_ref >= recent_1h_since_ms && r.bucket_ts_ms <= ts_upper {
            let b1 = agg.per_bucket_1h.entry(bk).or_default();
            let before = b1.total_tokens();
            b1.add_rollup_row(r, m);
            agg.tokens_1h = agg.tokens_1h.saturating_add(b1.total_tokens().saturating_sub(before));
        }
        agg.per_slot.entry(slot.clone()).or_default().add_rollup_row(r, m);

        let in_24h = ts_ref >= recent_24h_since_ms && r.bucket_ts_ms <= ts_upper;
        let in_5m = ts_ref >= active_since_ms && r.bucket_ts_ms <= ts_upper;
        let smeta = agg.per_slot_meta.entry(slot).or_default();
        if in_5m {
            smeta.usage_5m.add_rollup_row(r, m);
        }
        if in_24h {
            let tok = rollup_row_total_tokens(r);
            agg.per_source_24h.entry(src.to_string()).or_default().add_rollup_row(r, m);
            agg.tokens_24h = agg.tokens_24h.saturating_add(tok);
            smeta.by_source_24h.entry(src.to_string()).or_default().add_rollup_row(r, m);
            smeta.tokens_24h = smeta.tokens_24h.saturating_add(tok);
        }
        if !ag_trim.is_empty() && ag_trim != "unknown" {
            if in_24h {
                agg.recent_agents_24h.insert(ag_trim.to_string());
                smeta.recent_agents_24h.insert(ag_trim.to_string());
            }
            if agent_active_in_window(ts_ref, ag_trim, src, active_since_ms, end_ms, store_working) {
                agg.active_agents_now.insert(ag_trim.to_string());
                smeta.active_agents_now.insert(ag_trim.to_string());
            }
        }
    }
    agg
}

fn build_usage_rows(
    per_row_group: &BTreeMap<String, UsageAccum>,
    eff_mins: f64,
    grand_total: u64,
) -> Vec<UsageRow> {
    let mut rows: Vec<UsageRow> = per_row_group
        .iter()
        .map(|(k, acc)| {
            let (tokens, requests, cost, latency_ms, ttft_ms, context) =
                acc.to_summary_parts(eff_mins);
            let share_of_total_tokens_pct = if grand_total > 0 {
                round2((tokens.total as f64 / grand_total as f64) * 100.0)
            } else {
                0.0
            };
            UsageRow {
                key: k.clone(),
                tokens,
                requests,
                cost,
                latency_ms,
                ttft_ms,
                context,
                share_of_total_tokens_pct,
                last_model: acc.last_model.clone(),
                last_ts_ms: (acc.last_ts_ms > 0).then_some(acc.last_ts_ms),
            }
        })
        .collect();
    rows.sort_by(|a, b| {
        b.tokens
            .total
            .cmp(&a.tokens.total)
            .then_with(|| b.requests.http_attempts.cmp(&a.requests.http_attempts))
            .then_with(|| a.key.cmp(&b.key))
    });
    rows
}

struct AssembleSummaryArgs {
    since_ms: i64,
    end_ms: i64,
    eff_mins: f64,
    grand_total: u64,
    rollup_tier: &'static str,
    partial_data: bool,
    source_cursor_watermark: Option<i64>,
    warnings: Vec<String>,
    row_group: BTreeMap<String, UsageAccum>,
    agg: UsageAggMaps,
    store_agents: StoreAgentStats,
}

fn assemble_usage_summary(
    args: AssembleSummaryArgs,
) -> (Value, SummaryReport, Vec<UsageRow>) {
    let AssembleSummaryArgs {
        since_ms,
        end_ms,
        eff_mins,
        grand_total,
        rollup_tier,
        partial_data,
        source_cursor_watermark,
        warnings,
        row_group,
        mut agg,
        store_agents,
    } = args;
    let active_window_covered = since_ms <= end_ms.saturating_sub(ACTIVE_AGENT_WINDOW_MS);
    let covers_1h = since_ms <= end_ms.saturating_sub(RECENT_AGENT_1H_WINDOW_MS);
    let covers_24h = since_ms <= end_ms.saturating_sub(DEFAULT_USAGE_WINDOW_MS);
    let has_records = agg.has_records;
    let tokens_1h = agg.tokens_1h;
    let per_bucket_1h_map: BTreeMap<String, Value> = std::mem::take(&mut agg.per_bucket_1h)
        .into_iter()
        .map(|(k, acc)| (k, acc.into_metrics_value(60.0, tokens_1h)))
        .collect();
    let tokens_24h = agg.tokens_24h;
    let per_source_24h_map: BTreeMap<String, Value> = std::mem::take(&mut agg.per_source_24h)
        .into_iter()
        .map(|(k, acc)| (k, acc.into_metrics_value(1440.0, tokens_24h)))
        .collect();
    let by_token_type = json!({
        "uncached_input": agg.totals.tokens_in().saturating_sub(agg.totals.tokens_cached),
        "cached_input": agg.totals.tokens_cached,
        "output": agg.totals.tokens_out,
        "thought": agg.totals.tokens_thought,
    });
    let rows = build_usage_rows(&row_group, eff_mins, grand_total);
    let (tokens_s, requests_s, cost_s, lat_s, ttft_s, ctx_s) =
        agg.totals.to_summary_parts(eff_mins);
    let summary_report = SummaryReport {
        tokens: tokens_s,
        requests: requests_s,
        cost: cost_s,
        latency_ms: lat_s,
        ttft_ms: ttft_s,
        context: ctx_s,
        warnings,
    };
    let mut summary = agg.totals.into_metrics_value(eff_mins, grand_total);
    let to_map = |m: BTreeMap<String, UsageAccum>| -> BTreeMap<String, Value> {
        m.into_iter().map(|(k, acc)| (k, acc.into_metrics_value(eff_mins, grand_total))).collect()
    };
    let mut per_slot_map = to_map(std::mem::take(&mut agg.per_slot));
    for (slot_id, slot_val) in &mut per_slot_map {
        let Some(slot_obj) = slot_val.as_object_mut() else {
            continue;
        };
        let smeta = agg.per_slot_meta.remove(slot_id).unwrap_or_default();
        let slot_total_24h = smeta.tokens_24h;
        let by_source_map: BTreeMap<String, Value> = smeta
            .by_source_24h
            .into_iter()
            .map(|(src, acc)| (src, acc.into_metrics_value(1440.0, slot_total_24h)))
            .collect();
        slot_obj.insert(
            "active_agents_now".into(),
            json!(smeta.active_agents_now.into_iter().collect::<Vec<_>>()),
        );
        slot_obj.insert(
            "recent_agents_24h".into(),
            json!(smeta.recent_agents_24h.into_iter().collect::<Vec<_>>()),
        );
        if active_window_covered {
            let slot_total_5m = smeta.usage_5m.total_tokens();
            slot_obj.insert("mine_5m".into(), smeta.usage_5m.into_metrics_value(5.0, slot_total_5m));
        }
        slot_obj.insert("by_source".into(), json!(by_source_map));
        slot_obj.insert("active_window_covered".into(), json!(active_window_covered));
        slot_obj.insert("covers_24h".into(), json!(covers_24h));
    }
    let per_store_agent_map: BTreeMap<String, Value> = store_agents
        .per_store_agent
        .into_iter()
        .map(|(k, acc)| {
            let last_ts_ms = (acc.last_ts_ms > 0).then_some(acc.last_ts_ms);
            let (r15, t15, r1h, t1h) = store_agents.recent.get(&k).copied().unwrap_or_default();
            let mut v = acc.into_metrics_value(eff_mins, store_agents.grand_total);
            if let Some(m) = v.as_object_mut() {
                m.insert("last_ts_ms".into(), json!(last_ts_ms));
                m.insert("requests_15m".into(), json!(r15));
                m.insert("tokens_15m".into(), json!(t15));
                m.insert("tokens_per_min_15m".into(), json!(round2(t15 as f64 / 15.0)));
                m.insert("requests_1h".into(), json!(r1h));
                m.insert("tokens_1h".into(), json!(t1h));
            }
            (k, v)
        })
        .collect();
    if let Some(obj) = summary.as_object_mut() {
        obj.insert("since_ms".into(), json!(since_ms));
        obj.insert("now_ms".into(), json!(end_ms));
        obj.insert("effective_window_mins".into(), json!(round2(eff_mins)));
        obj.insert("active_window_covered".into(), json!(active_window_covered));
        obj.insert("covers_1h".into(), json!(covers_1h));
        obj.insert("covers_24h".into(), json!(covers_24h));
        obj.insert("has_records".into(), json!(has_records));
        obj.insert("rollup_tier".into(), json!(rollup_tier));
        obj.insert("partial_data".into(), json!(partial_data));
        obj.insert("source_cursor_watermark".into(), json!(source_cursor_watermark));
        obj.insert(
            "active_agents_now".into(),
            json!(agg.active_agents_now.into_iter().collect::<Vec<_>>()),
        );
        obj.insert(
            "recent_agents_24h".into(),
            json!(agg.recent_agents_24h.into_iter().collect::<Vec<_>>()),
        );
        obj.insert("by_token_type".into(), by_token_type);
        obj.insert("per_agent".into(), json!(to_map(agg.per_agent)));
        obj.insert("per_provider".into(), json!(to_map(agg.per_provider)));
        obj.insert("per_source".into(), json!(to_map(agg.per_source)));
        obj.insert("per_source_24h".into(), json!(per_source_24h_map));
        obj.insert("per_store_agent".into(), json!(per_store_agent_map));
        obj.insert("per_model".into(), json!(to_map(agg.per_model)));
        obj.insert("per_endpoint".into(), json!(to_map(agg.per_endpoint)));
        obj.insert("per_bucket".into(), json!(to_map(agg.per_bucket)));
        obj.insert("per_bucket_1h".into(), json!(per_bucket_1h_map));
        obj.insert("per_slot".into(), json!(per_slot_map));
        obj.insert("per_token_job".into(), json!(to_map(agg.per_token_job)));
        obj.insert("rows".into(), json!(rows));
    }
    (summary, summary_report, rows)
}

fn read_cursor_watermark(ev_store: &Store) -> Option<i64> {
    let query = TableQuery::new()
        .filter(Filter::gt("max_ts_ms", 0i64))
        .filter(Filter::ne("key", ROLLUP_BACKFILL_CURSOR_KEY))
        .filter(Filter::ne("source_id", ROLLUP_BACKFILL_CURSOR_SOURCE_ID))
        .order_by(OrderBy::desc("max_ts_ms"))
        .order_by(OrderBy::desc("key"))
        .limit(8);
    let Ok(rows) = ev_store.try_table_query::<UsageSourceCursor>(query) else {
        return None;
    };
    rows.into_iter()
        .find(|c| !is_internal_system_cursor(c) && c.max_ts_ms > 0)
        .map(|c| c.max_ts_ms)
}

fn pick_query_source(q: &UsageQuery<'_>, end_ms: i64, needs_event_fields: bool) -> Option<RollupTier> {
    if needs_event_fields {
        return None;
    }
    if q.is_peak_hour {
        return Some(RollupTier::M1);
    }
    if q.is_all {
        return Some(RollupTier::D1);
    }
    let span_ms = end_ms.saturating_sub(q.since_ms);
    if span_ms <= 2 * 86_400_000 && q.since_ms >= q.now_ms.saturating_sub(ROLLUP_1M_RETENTION_MS) {
        Some(RollupTier::M1)
    } else if span_ms <= 31 * 86_400_000
        && q.since_ms >= q.now_ms.saturating_sub(ROLLUP_1H_RETENTION_MS)
    {
        Some(RollupTier::H1)
    } else {
        Some(RollupTier::D1)
    }
}

/// Finds the rolling 60-minute window within `[search_from, search_to]` over `1m` rollups that
/// maximizes `http_attempts` (tie-breaking on `total_tokens`, then most recent window start).
fn select_peak_hour_rows(
    rows: Vec<UsageRollupRow>,
    search_from_ms: i64,
    search_to_ms: i64,
) -> (Vec<UsageRollupRow>, i64, i64) {
    if rows.is_empty() {
        let end = search_to_ms.max(search_from_ms + 3_600_000);
        return (rows, end - 3_600_000, end);
    }
    let mut by_min: BTreeMap<i64, (u64, u64)> = BTreeMap::new();
    for r in &rows {
        let e = by_min.entry(r.bucket_ts_ms).or_default();
        e.0 = e.0.saturating_add(r.http_attempts.max(0) as u64);
        e.1 = e.1.saturating_add(rollup_row_total_tokens(r));
    }
    let mins: Vec<(i64, u64, u64)> = by_min.into_iter().map(|(t, (r, tok))| (t, r, tok)).collect();
    let mut best_start = mins[0].0;
    let mut best_reqs = 0u64;
    let mut best_tok = 0u64;
    let mut r_idx = 0usize;
    let mut win_reqs = 0u64;
    let mut win_tok = 0u64;
    for l_idx in 0..mins.len() {
        let start = mins[l_idx].0;
        let limit = start.saturating_add(3_600_000);
        while r_idx < mins.len() && mins[r_idx].0 < limit {
            win_reqs = win_reqs.saturating_add(mins[r_idx].1);
            win_tok = win_tok.saturating_add(mins[r_idx].2);
            r_idx += 1;
        }
        if win_reqs > best_reqs
            || (win_reqs == best_reqs && (win_tok > best_tok || (win_tok == best_tok && start > best_start)))
        {
            best_reqs = win_reqs;
            best_tok = win_tok;
            best_start = start;
        }
        win_reqs = win_reqs.saturating_sub(mins[l_idx].1);
        win_tok = win_tok.saturating_sub(mins[l_idx].2);
    }
    let best_end = best_start.saturating_add(3_600_000).min(search_to_ms.max(best_start + 60_000));
    let filtered = rows
        .into_iter()
        .filter(|r| r.bucket_ts_ms >= best_start && r.bucket_ts_ms < best_start.saturating_add(3_600_000))
        .collect();
    (filtered, best_start, best_end)
}

/// Fast rollup-backed usage summary (`<15ms` warm/cold from `usage_rollup_{1m,1h,1d}`).
pub fn query_usage_summary(q: UsageQuery<'_>) -> Result<UsageReport, String> {
    run_usage_query(q, false)
}

/// Rollup-backed usage summary + time-series buckets (`<30ms`, loaded on chart/drawer expand).
pub fn query_usage_series(q: UsageQuery<'_>) -> Result<UsageReport, String> {
    run_usage_query(q, true)
}

/// Indexed `usage_events` drilldown (`idx_usage_events_task(task_id, ts_ms, event_id)`).
pub fn query_usage_events_by_filter(
    store: &Store,
    filter: &UsageEventsFilter,
) -> Result<Vec<UsageEvent>, String> {
    query_usage_events_filtered(
        store,
        &UsageEventQuery {
            since_ms: filter.since_ms,
            until_ms: filter.until_ms,
            task_id: filter.task_id.clone(),
            session_id: filter.session_id.clone(),
            endpoint: filter.endpoint.clone(),
            bucket_key: filter.bucket_key.clone(),
            agent_id: filter.agent_id.clone(),
            model: filter.model.clone(),
            limit: filter.limit,
        },
    )
}

/// Exact 1-minute rollup fetch that substitutes pre-aggregated `1h` rows across complete interior
/// hours strictly below `end_ms - 1h` (splitting around `end_ms - 24h` when unaligned), avoiding
/// ~10x RPC row amplification on 24h–48h summary and hour-step series queries while preserving
/// exact `1m` window boundaries and exact `w5m` / `w1h` / `w24h` sub-windows.
fn fetch_m1_coalesced_full_hours(
    ev_store: &Store,
    start_ms: i64,
    end_ms: i64,
) -> Result<Vec<UsageRollupRow>, String> {
    let s = start_ms.max(0);
    if s > end_ms {
        return Ok(Vec::new());
    }
    let m1_step = RollupTier::M1.step_ms();
    let h1_step = RollupTier::H1.step_ms();
    let m1_start = RollupTier::M1.bucket_ts_ms(s);
    let m1_end = RollupTier::M1.bucket_ts_ms(end_ms);
    let mid_start = RollupTier::H1.align_up(s);
    let mid_end_excl =
        RollupTier::H1.bucket_ts_ms(end_ms.saturating_sub(RECENT_AGENT_1H_WINDOW_MS));
    if mid_start >= mid_end_excl {
        return query_rollup_tier_rows(ev_store, RollupTier::M1, m1_start, Some(m1_end));
    }
    let mut out = Vec::new();
    if m1_start < mid_start {
        out.extend(query_rollup_tier_rows(
            ev_store,
            RollupTier::M1,
            m1_start,
            Some(mid_start - m1_step),
        )?);
    }
    let w24_since = end_ms.saturating_sub(DEFAULT_USAGE_WINDOW_MS);
    let w24_hour = RollupTier::H1.bucket_ts_ms(w24_since);
    if w24_since % h1_step != 0 && w24_hour >= mid_start && w24_hour < mid_end_excl {
        if mid_start < w24_hour {
            out.extend(query_rollup_tier_rows(
                ev_store,
                RollupTier::H1,
                mid_start,
                Some(w24_hour - h1_step),
            )?);
        }
        out.extend(query_rollup_tier_rows(
            ev_store,
            RollupTier::M1,
            w24_hour,
            Some(w24_hour + h1_step - m1_step),
        )?);
        let after = w24_hour + h1_step;
        if after < mid_end_excl {
            out.extend(query_rollup_tier_rows(
                ev_store,
                RollupTier::H1,
                after,
                Some(mid_end_excl - h1_step),
            )?);
        }
    } else {
        out.extend(query_rollup_tier_rows(
            ev_store,
            RollupTier::H1,
            mid_start,
            Some(mid_end_excl - h1_step),
        )?);
    }
    out.extend(query_rollup_tier_rows(ev_store, RollupTier::M1, mid_end_excl, Some(m1_end))?);
    Ok(out)
}

fn fetch_stitched_rollup_rows(
    ev_store: &Store,
    tier: RollupTier,
    start_ms: i64,
    end_ms: i64,
    now_ms: i64,
    partial_data: &mut bool,
) -> Result<Vec<UsageRollupRow>, String> {
    let s = start_ms.max(0);
    if s > end_ms {
        return Ok(Vec::new());
    }
    match tier {
        RollupTier::M1 => query_rollup_tier_rows(
            ev_store,
            RollupTier::M1,
            RollupTier::M1.bucket_ts_ms(s),
            Some(RollupTier::M1.bucket_ts_ms(end_ms)),
        ),
        RollupTier::H1 => {
            let full_start = RollupTier::H1.align_up(s);
            let end_excl = end_ms.saturating_add(1);
            let full_end_excl = RollupTier::H1.bucket_ts_ms(end_excl);
            let m1_floor = now_ms.saturating_sub(ROLLUP_1M_RETENTION_MS);
            if full_start < full_end_excl {
                let mut out = query_rollup_tier_rows(
                    ev_store,
                    RollupTier::H1,
                    full_start,
                    Some(full_end_excl - RollupTier::H1.step_ms()),
                )?;
                if s < full_start {
                    if s >= m1_floor {
                        out.extend(fetch_stitched_rollup_rows(
                            ev_store,
                            RollupTier::M1,
                            s,
                            full_start - 1,
                            now_ms,
                            partial_data,
                        )?);
                    } else {
                        let b = RollupTier::H1.bucket_ts_ms(s);
                        out.extend(query_rollup_tier_rows(ev_store, RollupTier::H1, b, Some(b))?);
                        *partial_data = true;
                    }
                }
                if full_end_excl <= end_ms {
                    if full_end_excl >= m1_floor {
                        out.extend(fetch_stitched_rollup_rows(
                            ev_store,
                            RollupTier::M1,
                            full_end_excl,
                            end_ms,
                            now_ms,
                            partial_data,
                        )?);
                    } else {
                        let b = RollupTier::H1.bucket_ts_ms(end_ms);
                        out.extend(query_rollup_tier_rows(ev_store, RollupTier::H1, b, Some(b))?);
                        *partial_data = true;
                    }
                }
                Ok(out)
            } else if s >= m1_floor {
                fetch_stitched_rollup_rows(
                    ev_store,
                    RollupTier::M1,
                    s,
                    end_ms,
                    now_ms,
                    partial_data,
                )
            } else {
                *partial_data = true;
                query_rollup_tier_rows(
                    ev_store,
                    RollupTier::H1,
                    RollupTier::H1.bucket_ts_ms(s),
                    Some(RollupTier::H1.bucket_ts_ms(end_ms)),
                )
            }
        }
        RollupTier::D1 => {
            let full_start = RollupTier::D1.align_up(s);
            let end_excl = end_ms.saturating_add(1);
            let full_end_excl = RollupTier::D1.bucket_ts_ms(end_excl);
            let h1_floor = now_ms.saturating_sub(ROLLUP_1H_RETENTION_MS);
            if full_start < full_end_excl {
                let mut out = query_rollup_tier_rows(
                    ev_store,
                    RollupTier::D1,
                    full_start,
                    Some(full_end_excl - RollupTier::D1.step_ms()),
                )?;
                if s < full_start {
                    if s >= h1_floor {
                        out.extend(fetch_stitched_rollup_rows(
                            ev_store,
                            RollupTier::H1,
                            s,
                            full_start - 1,
                            now_ms,
                            partial_data,
                        )?);
                    } else {
                        let b = RollupTier::D1.bucket_ts_ms(s);
                        out.extend(query_rollup_tier_rows(ev_store, RollupTier::D1, b, Some(b))?);
                        *partial_data = true;
                    }
                }
                if full_end_excl <= end_ms {
                    if full_end_excl >= h1_floor {
                        out.extend(fetch_stitched_rollup_rows(
                            ev_store,
                            RollupTier::H1,
                            full_end_excl,
                            end_ms,
                            now_ms,
                            partial_data,
                        )?);
                    } else {
                        let b = RollupTier::D1.bucket_ts_ms(end_ms);
                        out.extend(query_rollup_tier_rows(ev_store, RollupTier::D1, b, Some(b))?);
                        *partial_data = true;
                    }
                }
                Ok(out)
            } else if s >= h1_floor {
                fetch_stitched_rollup_rows(
                    ev_store,
                    RollupTier::H1,
                    s,
                    end_ms,
                    now_ms,
                    partial_data,
                )
            } else {
                *partial_data = true;
                query_rollup_tier_rows(
                    ev_store,
                    RollupTier::D1,
                    RollupTier::D1.bucket_ts_ms(s),
                    Some(RollupTier::D1.bucket_ts_ms(end_ms)),
                )
            }
        }
    }
}

fn run_usage_query(q: UsageQuery<'_>, include_series: bool) -> Result<UsageReport, String> {
    let end_ms = q.until_ms.unwrap_or(q.now_ms);
    let ev_store = telemetry_store(q.store)?;
    let source_cursor_watermark = read_cursor_watermark(&ev_store);
    let store_working = if q.until_ms.is_none() {
        live_store_agent_working(q.store, end_ms)
    } else {
        HashMap::new()
    };
    let row_group_by = q.group_by.unwrap_or(UsageGroupBy::Model);
    let needs_event_fields = q
        .query_filter
        .and_then(parse_q_ast)
        .is_some_and(|ast| query_mentions_event_only_field(&ast));
    let mut tier_choice = pick_query_source(&q, end_ms, needs_event_fields);

    // For `window=all`, probe only the earliest `D1` bucket (`limit(1)`) and refine to `H1` or `M1`
    // when the actual recorded history fits cleanly within a higher-resolution retention tier.
    let mut all_min_d1_ts: Option<i64> = None;
    if q.is_all && !q.is_peak_hour && !needs_event_fields {
        all_min_d1_ts = ev_store
            .table_query::<UsageRollup1dRecord>(
                TableQuery::new()
                    .filter(Filter::gte("bucket_ts_ms", q.since_ms.max(0)))
                    .filter(Filter::lte("bucket_ts_ms", end_ms))
                    .order_by(OrderBy::asc("bucket_ts_ms"))
                    .order_by(OrderBy::asc("row_key"))
                    .limit(1),
            )?
            .into_iter()
            .next()
            .map(|r| r.bucket_ts_ms);
        if let Some(min_ts) = all_min_d1_ts {
            let span = end_ms.saturating_sub(min_ts);
            if span <= 2 * 86_400_000
                && min_ts >= q.now_ms.saturating_sub(ROLLUP_1M_RETENTION_MS)
            {
                tier_choice = Some(RollupTier::M1);
            } else if span <= 31 * 86_400_000
                && min_ts >= q.now_ms.saturating_sub(ROLLUP_1H_RETENTION_MS)
            {
                tier_choice = Some(RollupTier::H1);
            }
        }
    }

    let partial_retention = tier_choice.is_none()
        && q.since_ms < q.now_ms.saturating_sub(USAGE_EVENT_RETENTION_MS);
    let mut partial_data = partial_retention;
    let mut warnings = Vec::new();
    if partial_retention {
        warnings.push(
            "event-only query clipped to 14d raw usage_events retention".to_string(),
        );
    }
    if let Some(tier) = tier_choice {
        if let Ok(Some(frontier_ms)) = rollup_backfill_pending_frontier(&ev_store) {
            if tier.bucket_ts_ms(q.since_ms) < frontier_ms {
                partial_data = true;
                warnings.push("usage rollups backfilling in background".to_string());
            }
        }
    }

    match tier_choice {
        None => {
            let raw_events = query_usage_events_filtered(
                q.store,
                &UsageEventQuery {
                    since_ms: q.since_ms,
                    until_ms: q.until_ms,
                    ..Default::default()
                },
            )?;
            if raw_events.len() >= MAX_USAGE_QUERY_LIMIT {
                partial_data = true;
                warnings.push(format!(
                    "event-only query capped to newest {MAX_USAGE_QUERY_LIMIT} raw usage_events"
                ));
            }
            let records = filter_usage_events(&q, raw_events);
            let store_agents = compute_store_agent_stats(&records, q.agent_models, end_ms);
            let mut agg = accumulate_usage_maps(
                &records,
                q.agent_models,
                q.model_lookup,
                row_group_by,
                end_ms,
                &store_working,
            );

            let earliest_ts =
                agg.min_usage_ts.or(q.fallback_earliest_ms).unwrap_or(end_ms - 60_000);
            let span_ms = (end_ms - earliest_ts).max(60_000);
            let step_ms = q
                .fixed_step_ms
                .unwrap_or_else(|| (span_ms / 100).max(60_000));
            let window_ms = if q.is_all && q.until_ms.is_none() {
                span_ms
            } else {
                (end_ms - q.since_ms).max(60_000)
            };
            let eff_mins = (window_ms as f64 / 60_000.0).max(1.0);
            let grand_total = agg.totals.total_tokens();

            let mut ranked_agents: Vec<RankedAgentRow> = agg
                .per_agent
                .iter()
                .map(|(k, a)| {
                    (
                        k.clone(),
                        a.total_tokens(),
                        a.non_cached_tokens(),
                        a.generated_tokens(),
                        a.requests,
                        a.last_model.clone(),
                    )
                })
                .collect();
            ranked_agents
                .sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.4.cmp(&a.4)).then_with(|| a.0.cmp(&b.0)));

            let from_ms = if q.is_all && q.until_ms.is_none() {
                earliest_ts
            } else {
                q.since_ms
            };
            let row_group = std::mem::take(&mut agg.per_row_group);
            let rollup_tier = "events";
            let (summary, summary_report, rows) = assemble_usage_summary(AssembleSummaryArgs {
                since_ms: from_ms,
                end_ms,
                eff_mins,
                grand_total,
                rollup_tier,
                partial_data,
                source_cursor_watermark,
                warnings,
                row_group,
                agg,
                store_agents,
            });
            let (trace_buckets, by_agent_series, grouped_series) = if include_series {
                let max_sample_ts = records.iter().map(|r| r.ts_ms).max().unwrap_or(end_ms).max(end_ms);
                let grid_start = (from_ms / step_ms) * step_ms;
                let grid_end = (max_sample_ts / step_ms) * step_ms;
                build_series_grid(SeriesGridArgs {
                    input: SeriesInput::Events(&records),
                    agent_models: q.agent_models,
                    model_lookup: q.model_lookup,
                    ranked_agents: &ranked_agents,
                    group_by: q.group_by,
                    group_focus: q.group_focus,
                    rank_by: q.rank_by,
                    grid_start_ms: grid_start,
                    grid_end_ms: grid_end,
                    step_ms,
                    grand_total,
                })
            } else {
                (Vec::new(), Vec::new(), None)
            };
            Ok(UsageReport {
                summary,
                summary_report,
                rows,
                trace_buckets,
                by_agent_series,
                grouped_series,
                window_ms,
                step_ms,
                from_ms,
                to_ms: end_ms,
                rollup_tier,
                partial_data,
                source_cursor_watermark,
            })
        }
        Some(tier) => {
            let search_since = if q.is_peak_hour {
                end_ms.saturating_sub(DEFAULT_USAGE_WINDOW_MS).max(0)
            } else if q.is_all {
                all_min_d1_ts.unwrap_or(0)
            } else {
                q.since_ms
            };
            let mut stitch_partial = false;
            let h1_step = RollupTier::H1.step_ms();
            let can_coalesce_m1 = tier == RollupTier::M1
                && !q.is_all
                && !q.is_peak_hour
                && (!include_series
                    || q.fixed_step_ms.is_some_and(|st| st >= h1_step && st % h1_step == 0));
            let raw_rows = if q.is_all && !q.is_peak_hour && all_min_d1_ts.is_none() {
                Vec::new()
            } else if can_coalesce_m1 {
                fetch_m1_coalesced_full_hours(&ev_store, search_since, end_ms)?
            } else {
                fetch_stitched_rollup_rows(
                    &ev_store,
                    tier,
                    search_since,
                    end_ms,
                    q.now_ms,
                    &mut stitch_partial,
                )?
            };
            if stitch_partial {
                partial_data = true;
                warnings.push(
                    "unaligned window boundary falls outside 1m/1h rollup retention; edge bucket approximated".to_string(),
                );
            }
            let q_eff = UsageQuery {
                since_ms: search_since,
                ..q
            };
            let mut rows_filtered = filter_rollup_rows(&q_eff, raw_rows);
            let (effective_from, effective_end) = if q.is_peak_hour {
                let (peak_rows, p_start, p_end) =
                    select_peak_hour_rows(rows_filtered, search_since, end_ms);
                rows_filtered = peak_rows;
                (p_start, p_end)
            } else {
                (q.since_ms, end_ms)
            };
            let store_agents = compute_store_agent_stats_from_rollups(
                &rows_filtered,
                q.agent_models,
                effective_end,
            );
            let mut agg = accumulate_rollup_maps(
                &rows_filtered,
                q.agent_models,
                q.model_lookup,
                row_group_by,
                effective_end,
                &store_working,
            );

            let earliest_ts = agg
                .min_usage_ts
                .or(q.fallback_earliest_ms)
                .unwrap_or(effective_end - 60_000);
            let span_ms = (effective_end - earliest_ts).max(60_000);
            let tier_min_step = tier.step_ms();
            let step_ms = q
                .fixed_step_ms
                .unwrap_or_else(|| (span_ms / 100).max(tier_min_step))
                .max(tier_min_step);
            let window_ms = if q.is_peak_hour {
                3_600_000
            } else if q.is_all && q.until_ms.is_none() {
                span_ms
            } else {
                (effective_end - effective_from).max(60_000)
            };
            let eff_mins = (window_ms as f64 / 60_000.0).max(1.0);
            let grand_total = agg.totals.total_tokens();

            let mut ranked_agents: Vec<RankedAgentRow> = agg
                .per_agent
                .iter()
                .map(|(k, a)| {
                    (
                        k.clone(),
                        a.total_tokens(),
                        a.non_cached_tokens(),
                        a.generated_tokens(),
                        a.requests,
                        a.last_model.clone(),
                    )
                })
                .collect();
            ranked_agents
                .sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.4.cmp(&a.4)).then_with(|| a.0.cmp(&b.0)));

            let from_ms = if q.is_all && !q.is_peak_hour && q.until_ms.is_none() {
                earliest_ts
            } else {
                effective_from
            };
            let row_group = std::mem::take(&mut agg.per_row_group);
            let rollup_tier = tier.tag();
            let (summary, summary_report, rows) = assemble_usage_summary(AssembleSummaryArgs {
                since_ms: from_ms,
                end_ms: effective_end,
                eff_mins,
                grand_total,
                rollup_tier,
                partial_data,
                source_cursor_watermark,
                warnings,
                row_group,
                agg,
                store_agents,
            });
            let (trace_buckets, by_agent_series, grouped_series) = if include_series {
                let max_sample_ts = rows_filtered
                    .iter()
                    .map(|r| r.bucket_ts_ms)
                    .max()
                    .unwrap_or(effective_end)
                    .max(effective_end);
                let grid_start = (from_ms / step_ms) * step_ms;
                let grid_end = (max_sample_ts / step_ms) * step_ms;
                build_series_grid(SeriesGridArgs {
                    input: SeriesInput::Rollups(&rows_filtered),
                    agent_models: q.agent_models,
                    model_lookup: q.model_lookup,
                    ranked_agents: &ranked_agents,
                    group_by: q.group_by,
                    group_focus: q.group_focus,
                    rank_by: q.rank_by,
                    grid_start_ms: grid_start,
                    grid_end_ms: grid_end,
                    step_ms,
                    grand_total,
                })
            } else {
                (Vec::new(), Vec::new(), None)
            };
            Ok(UsageReport {
                summary,
                summary_report,
                rows,
                trace_buckets,
                by_agent_series,
                grouped_series,
                window_ms,
                step_ms,
                from_ms,
                to_ms: effective_end,
                rollup_tier,
                partial_data,
                source_cursor_watermark,
            })
        }
    }
}

pub fn agent_effective_model(agent: &Value) -> Option<String> {
    agent
        .get("meta")
        .and_then(|m| m.get("runtime_model"))
        .and_then(Value::as_str)
        .or_else(|| agent.get("spec").and_then(|s| s.get("model")).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn agent_model_map(agents: &[Value]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for a in agents {
        if let (Some(id), Some(model)) =
            (a.get("id").and_then(Value::as_str), agent_effective_model(a))
        {
            out.insert(id.to_string(), model);
        }
    }
    out
}
