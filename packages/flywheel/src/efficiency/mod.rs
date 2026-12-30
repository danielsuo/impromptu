//! Deterministic, zero-LLM runtime efficiency auditor for `[flywheel.health]` (`suite_id = "runtime-efficiency"`).
//!
//! Reads canonical Store `usage_events`, `quota_profiles`, `quota_snapshots`,
//! `models`, and flywheel task/review/dispatch/promotion records directly via `impromptu_core::state`
//! (zero sibling L2 crate dependencies, zero DDL mutations, zero fabricated metrics) and emits a
//! canonical [`HealthReport`] (`schema_version = 1`, `kind = "runtime"`) across four dimensions:
//! 1. KV-cache & token efficiency (disjoint token split, sub-5m cache busts, compaction thrash,
//!    R2+ rework/abandoned-task waste, oversized `>=30k` step churn).
//! 2. Landing time & shift-left pipeline efficiency (stage p50/p90 dwell, queue wait share,
//!    review bounce rate, batch-coalescing ratio, repeated failure fingerprints).
//! 3. Provider & quota efficiency (same-provider concentration vs confirmed idle headroom, 429 rate,
//!    retry amplification, TTFT miss penalty, failover cache busts, frontier-on-lightweight mismatch).
//! 4. Closed-loop before/after verification (stable `fingerprint`s + formula-backed estimated
//!    savings so `FlywheelTriage` deduplicates automatically and closes resolved findings).

mod store_queries;

use self::store_queries::{
    has_confirmed_headroom, load_models_and_headroom, load_reviews, load_task_lifecycles,
    load_task_nodes, query_events_with_lookback, query_usage_for_audit, resolve_sample_task_id,
    EfficiencyModelRow, UsageAuditData,
};
use crate::health::budgets::{next_arg_u64, next_arg_usize};
use crate::health::{
    HealthMetric, HealthReport, HealthSeverity, HealthStatus, HealthViolation, MetricDirection,
    HEALTH_REPORT_SCHEMA_VERSION,
};
use crate::triage::{load_all_bindings, ExecutionPhase};
use impromptu_core::state::{
    is_remote_backend_origin, is_remote_store_target, StoreBackend, StoreEvent,
    PERMISSION_DENIED_PREFIX,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub const RUNTIME_EFFICIENCY_SUITE_ID: &str = "runtime-efficiency";
pub const RUNTIME_EFFICIENCY_KIND: &str = "runtime";
pub const BUILTIN_RUNTIME_EFFICIENCY_CMD: &str = "builtin:runtime_efficiency";
pub const DEFAULT_EFFICIENCY_WINDOW_HOURS: u64 = 24;
pub const DEFAULT_MIN_CALL_SAMPLES: usize = 20;
pub const DEFAULT_MIN_TASK_SAMPLES: usize = 5;

const TELEMETRY_DB_FILENAME: &str = "telemetry.db";

const SUB5M_GAP_MS: i64 = 300_000;
const COMPACTION_COOLDOWN_MS: i64 = 60_000;
const OVERSIZED_STEP_UNCACHED_TOKENS: u64 = 30_000;
const WARM_CACHE_HIT_MIN: f64 = 0.80;
const COLD_CACHE_HIT_MAX: f64 = 0.10;
const MIN_PREV_INPUT_FOR_BUST: u64 = 10_000;

/// Configuration options for [`evaluate_runtime_efficiency`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EfficiencyAuditOptions {
    pub window_hours: u64,
    pub min_samples: usize,
    pub min_task_samples: usize,
    pub now_ms: Option<i64>,
}

impl Default for EfficiencyAuditOptions {
    fn default() -> Self {
        Self {
            window_hours: DEFAULT_EFFICIENCY_WINDOW_HOURS,
            min_samples: DEFAULT_MIN_CALL_SAMPLES,
            min_task_samples: DEFAULT_MIN_TASK_SAMPLES,
            now_ms: None,
        }
    }
}

impl EfficiencyAuditOptions {
    /// Parses trailing arguments after `builtin:runtime_efficiency`.
    pub fn parse_builtin_args(_suite_id: &str, args: &[String]) -> Result<Self, String> {
        let cmd = BUILTIN_RUNTIME_EFFICIENCY_CMD;
        let mut opts = Self::default();
        let mut i = 0usize;
        while i < args.len() {
            match args[i].as_str() {
                "--window-hours" => opts.window_hours = next_arg_u64(cmd, args, &mut i, 1, 720)?,
                "--min-samples" => {
                    opts.min_samples = next_arg_usize(cmd, args, &mut i, 1, 100_000)?;
                }
                "--min-task-samples" => {
                    opts.min_task_samples = next_arg_usize(cmd, args, &mut i, 1, 10_000)?;
                }
                other => return Err(format!("{cmd}: unknown argument '{other}'")),
            }
            i += 1;
        }
        Ok(opts)
    }
}

/// Returns `true` when `check_cmd` invokes the in-process runtime-efficiency health suite.
pub fn is_builtin_runtime_efficiency_cmd(check_cmd: &[String]) -> bool {
    check_cmd
        .first()
        .is_some_and(|c| c.trim() == BUILTIN_RUNTIME_EFFICIENCY_CMD)
}

enum TelemetryStoreRef<'a> {
    Primary(&'a dyn StoreBackend),
    Sibling(Arc<dyn StoreBackend>),
}

impl TelemetryStoreRef<'_> {
    fn as_backend(&self) -> &dyn StoreBackend {
        match self {
            Self::Primary(b) => *b,
            Self::Sibling(b) => b.as_ref(),
        }
    }
}

fn is_ungranted_bridge_sibling_err(err: &str) -> bool {
    err.starts_with(PERMISSION_DENIED_PREFIX)
        || (err.contains("sibling file")
            && (err.contains("not permitted") || err.contains("requires capability")))
}

fn open_existing_telemetry_store<'a>(
    store: &'a dyn StoreBackend,
) -> Result<Option<TelemetryStoreRef<'a>>, String> {
    if let Some(p) = store.path() {
        let raw = p.to_string_lossy();
        if !is_remote_store_target(&raw) {
            if p.file_name().and_then(|n| n.to_str()) == Some(TELEMETRY_DB_FILENAME) {
                return Ok(Some(TelemetryStoreRef::Primary(store)));
            }
            // Never create a fresh empty `telemetry.db` on disk during read-only inspection.
            let sibling_path = p.parent().map(|d| d.join(TELEMETRY_DB_FILENAME));
            if sibling_path.as_ref().is_some_and(|sp| !sp.is_file()) {
                return Ok(None);
            }
        }
    }
    match store.open_sibling(TELEMETRY_DB_FILENAME) {
        Ok(Some(sib)) => return Ok(Some(TelemetryStoreRef::Sibling(sib))),
        Ok(None) => {}
        Err(e) if is_ungranted_bridge_sibling_err(&e) => return Ok(None),
        Err(e) => return Err(e),
    }
    if is_remote_backend_origin(store) {
        return Ok(Some(TelemetryStoreRef::Primary(store)));
    }
    Ok(None)
}

#[derive(Clone, Debug, Default)]
struct UsageSample {
    event_id: String,
    ts_ms: i64,
    agent_id: String,
    role: Option<String>,
    session_key: String,
    task_id: Option<String>,
    provider: String,
    bucket_key: String,
    model: String,
    http_attempts: u64,
    completed_turns: u64,
    errors_429: u64,
    requests_429_tracked: u64,
    is_retry: bool,
    ttft_ms: Option<u64>,
    input_uncached: Option<u64>,
    cache_read: Option<u64>,
    cache_write: Option<u64>,
    input_tool_use: Option<u64>,
    output_visible: Option<u64>,
    output_thought: Option<u64>,
    /// Number of underlying model calls represented (`1` for raw rows, `http_attempts` for rollups).
    call_count: usize,
    /// Contiguous time-slice index so session-adjacency pairs never cross a sampling gap.
    stratum: usize,
}

impl UsageSample {
    fn uncached_tokens(&self) -> Option<u64> {
        sum_opt_u64([self.input_uncached, self.cache_write, self.input_tool_use])
    }

    fn total_input_tokens(&self) -> Option<u64> {
        sum_opt_u64([
            self.input_uncached,
            self.cache_read,
            self.cache_write,
            self.input_tool_use,
        ])
    }

    /// Returns `(cache_read, uncached_input, total_input)` ONLY when `cache_read` is reported
    /// (honest capability check — never treats `cache_read == None` as a `0%` cache hit).
    fn cache_capable_split(&self) -> Option<(u64, u64, u64)> {
        let cr = self.cache_read?;
        let unc = self.uncached_tokens().unwrap_or(0);
        let tot = cr.saturating_add(unc);
        (tot > 0).then_some((cr, unc, tot))
    }

    fn is_retry_agent(&self) -> bool {
        self.is_retry || is_retry_attempt_agent_id(&self.agent_id)
    }
}

const RECENT_SUBWINDOW_HOURS: u64 = 4;
const MIN_WINDOW_HOURS_FOR_RECENT: u64 = 12;

#[derive(Clone, Copy, Debug)]
struct PromoteDwell {
    end_ms: i64,
    total_ms: i64,
    /// `(pre_submit_ms, post_submit_ms)` when both `submitted_at_ms` and `promoted_at_ms`
    /// exist with `approved_at_ms <= submitted_at_ms <= promoted_at_ms`.
    split_ms: Option<(i64, i64)>,
}

#[derive(Clone, Debug)]
struct TaskLifecycle {
    id: String,
    title: String,
    status: String,
    exempt_resolution: Option<&'static str>,
    tags: Vec<String>,
    created_ms: Option<i64>,
    updated_ms: i64,
    submitted_cl: Option<String>,
    submitted_at_ms: Option<i64>,
    dispatched_model: Option<String>,
    dispatched_workers: Vec<String>,
    dispatched_at_ms: Option<i64>,
    queue_wait_ms: Option<i64>,
    approved_at_ms: Option<i64>,
    has_pre_lookback_approval: bool,
    promoted_at_ms: Option<i64>,
    first_in_review_at_ms: Option<i64>,
    promote_dwell: Option<PromoteDwell>,
}

impl TaskLifecycle {
    fn is_non_shipped_resolution(&self) -> bool {
        self.exempt_resolution.is_some() || crate::landing_gate::has_tag(&self.tags, "superseded")
    }

    fn is_landed_code_task(&self) -> bool {
        self.submitted_cl.is_some() && !self.is_non_shipped_resolution()
    }

    fn promote_end_ms(&self) -> Option<i64> {
        self.promoted_at_ms
            .or_else(|| (self.status == "done").then_some(self.submitted_at_ms).flatten())
    }
}

#[derive(Clone, Debug)]
struct ReviewEntry {
    task_id: String,
    verdict: String,
    created_ms: i64,
}

#[derive(Clone, Debug, Default)]
struct BucketHeadroom {
    provider: String,
    display_name: String,
    no_limit: bool,
    remaining_fraction: Option<f64>,
}

#[derive(Clone, Debug, Default)]
struct TokenWindowAgg {
    calls_total: usize,
    calls_with_cache_metric: usize,
    calls_missing_cache_metric: usize,
    cache_read: u64,
    cache_capable_uncached: u64,
    uncached_input: u64,
    total_input: u64,
    output_visible: u64,
    output_thought: u64,
    http_attempts: u64,
    completed_turns: u64,
    errors_429: u64,
    requests_429_tracked: u64,
}

impl TokenWindowAgg {
    fn from_samples(samples: &[&UsageSample]) -> Self {
        let mut agg = Self::default();
        for s in samples {
            agg.calls_total = agg.calls_total.saturating_add(s.call_count);
            agg.http_attempts = agg.http_attempts.saturating_add(s.http_attempts);
            agg.completed_turns = agg.completed_turns.saturating_add(s.completed_turns);
            agg.errors_429 = agg.errors_429.saturating_add(s.errors_429);
            agg.requests_429_tracked =
                agg.requests_429_tracked.saturating_add(s.requests_429_tracked);
            agg.output_visible = agg
                .output_visible
                .saturating_add(s.output_visible.unwrap_or(0));
            agg.output_thought = agg
                .output_thought
                .saturating_add(s.output_thought.unwrap_or(0));
            if let Some((cr, unc, tot)) = s.cache_capable_split() {
                agg.calls_with_cache_metric =
                    agg.calls_with_cache_metric.saturating_add(s.call_count);
                agg.cache_read = agg.cache_read.saturating_add(cr);
                agg.cache_capable_uncached = agg.cache_capable_uncached.saturating_add(unc);
                agg.uncached_input = agg.uncached_input.saturating_add(unc);
                agg.total_input = agg.total_input.saturating_add(tot);
            } else {
                agg.calls_missing_cache_metric =
                    agg.calls_missing_cache_metric.saturating_add(s.call_count);
                if let Some(tot) = s.total_input_tokens() {
                    agg.total_input = agg.total_input.saturating_add(tot);
                    agg.uncached_input =
                        agg.uncached_input.saturating_add(s.uncached_tokens().unwrap_or(0));
                }
            }
        }
        agg
    }

    fn cache_hit_rate_pct(&self, min_samples: usize) -> Option<f64> {
        if self.calls_with_cache_metric < min_samples {
            return None;
        }
        // Strictly cache-capable calls so missing `cache_read` telemetry never deflates hit rate.
        let cap_in = self.cache_read.saturating_add(self.cache_capable_uncached);
        (cap_in > 0).then_some((self.cache_read as f64 / cap_in as f64) * 100.0)
    }

    fn rate_429_pct(&self, min_samples: usize) -> Option<f64> {
        if self.requests_429_tracked < min_samples as u64 {
            return None;
        }
        Some((self.errors_429 as f64 / self.requests_429_tracked as f64) * 100.0)
    }

    fn retry_amplification(&self, min_samples: usize) -> Option<f64> {
        if self.completed_turns < min_samples as u64 {
            return None;
        }
        Some(self.http_attempts as f64 / self.completed_turns as f64)
    }
}

struct AuditWindow<'a> {
    cur_start_ms: i64,
    now_ms: i64,
    opts: &'a EfficiencyAuditOptions,
}

struct UsageView<'a> {
    cur_samples: &'a [&'a UsageSample],
    cur_seq: &'a [UsageSample],
    extra_cold_ttft: &'a [UsageSample],
    cur_agg: &'a TokenWindowAgg,
    prior_agg: &'a TokenWindowAgg,
}

// ── Public API ─────────────────────────────────────────────────────────────────────────────────

/// Evaluates runtime efficiency across KV-cache/tokens, landing time, and provider/quota balance
/// from canonical Store tables without mutating any DB or running any LLM calls.
pub fn evaluate_runtime_efficiency(
    store: &dyn StoreBackend,
    opts: &EfficiencyAuditOptions,
) -> Result<HealthReport, String> {
    let now_ms = opts.now_ms.unwrap_or_else(|| store.now_ms());
    let window_hours = opts.window_hours.max(1);
    let window_ms = i64::try_from(window_hours)
        .unwrap_or(24)
        .saturating_mul(3_600_000);
    let cur_start_ms = now_ms.saturating_sub(window_ms);
    let prior_start_ms = now_ms.saturating_sub(window_ms.saturating_mul(2));

    let tel_store = open_existing_telemetry_store(store)?;
    let tel_backend = tel_store.as_ref().map(TelemetryStoreRef::as_backend);
    let usage: UsageAuditData = match tel_backend {
        Some(ts) => query_usage_for_audit(ts, prior_start_ms, cur_start_ms, now_ms)?,
        None => UsageAuditData::default(),
    };
    let cur_samples: Vec<&UsageSample> = usage.cur_agg_samples.iter().collect();
    let prior_samples: Vec<&UsageSample> = usage.prior_agg_samples.iter().collect();

    let (models, headroom_by_bucket) =
        load_models_and_headroom(store, tel_backend, cur_start_ms)?;
    let task_nodes = load_task_nodes(store)?;
    let task_ids: BTreeSet<&str> = task_nodes.iter().map(|n| n.id.as_str()).collect();
    let event_scan = query_events_with_lookback(store, &task_ids, cur_start_ms, now_ms)?;
    let reviews = load_reviews(store)?;
    let tasks = load_task_lifecycles(store, &task_nodes, &event_scan, &reviews, now_ms)?;
    let window_events = event_scan.events;

    let cur_agg = TokenWindowAgg::from_samples(&cur_samples);
    let prior_agg = TokenWindowAgg::from_samples(&prior_samples);
    let usage_view = UsageView {
        cur_samples: &cur_samples,
        cur_seq: &usage.cur_seq_samples,
        extra_cold_ttft: &usage.extra_cold_ttft,
        cur_agg: &cur_agg,
        prior_agg: &prior_agg,
    };

    let mut violations: Vec<HealthViolation> = Vec::new();
    let win = AuditWindow {
        cur_start_ms,
        now_ms,
        opts,
    };

    let kv_out =
        analyze_kv_cache_and_tokens(&usage_view, &tasks, &window_events, &win, &mut violations);
    let land_out = analyze_landing_and_pipeline(
        store,
        &tasks,
        &reviews,
        &window_events,
        &win,
        &mut violations,
    )?;
    let prov_out = analyze_providers_and_quota(
        &usage_view,
        &tasks,
        &models,
        &headroom_by_bucket,
        &win,
        &mut violations,
    );

    let metrics = assemble_metrics(&kv_out, &land_out, &prov_out, cur_agg.calls_total);

    violations.sort_by(|a, b| {
        a.severity
            .cmp(&b.severity)
            .then_with(|| a.gate_id.cmp(&b.gate_id))
            .then_with(|| a.fingerprint.cmp(&b.fingerprint))
    });
    let mut seen_fp = BTreeSet::new();
    violations.retain(|v| seen_fp.insert(v.fingerprint.clone()));

    let status = if violations.iter().any(|v| v.severity == HealthSeverity::Error) {
        HealthStatus::Fail
    } else if violations.iter().any(|v| v.severity == HealthSeverity::Warning) {
        HealthStatus::Warn
    } else {
        HealthStatus::Pass
    };

    Ok(HealthReport {
        schema_version: HEALTH_REPORT_SCHEMA_VERSION,
        suite_id: RUNTIME_EFFICIENCY_SUITE_ID.into(),
        kind: RUNTIME_EFFICIENCY_KIND.into(),
        status,
        description: Some(format!(
            "Zero-LLM audit of the trailing {window_hours}h of Store telemetry covering KV-cache reuse, token waste, landing time, and provider quota balance."
        )),
        revision: None,
        metrics,
        violations,
    })
}

/// Renders a concise human-readable text report for `imp inspect efficiency`.
pub fn render_efficiency_text(report: &HealthReport, verbose: bool) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "Runtime efficiency ({}) -> status: {} ({} metrics, {} findings)\n",
        report.suite_id,
        report.status.as_str(),
        report.metrics.len(),
        report.violations.len()
    ));
    if !report.metrics.is_empty() {
        out.push_str("\nMetrics:\n");
        for m in &report.metrics {
            let unit = if m.unit.is_empty() { "" } else { m.unit.as_str() };
            let target = m
                .target
                .map(|t| format!(" (target {}{})", format_num(t), unit))
                .unwrap_or_default();
            out.push_str(&format!(
                "  {:<34} {:>10}{}{}\n",
                m.id,
                format_num(m.value),
                if unit.is_empty() { String::new() } else { format!(" {unit}") },
                target
            ));
        }
    }
    if !report.violations.is_empty() {
        out.push_str("\nFindings:\n");
        for v in &report.violations {
            out.push_str(&format!(
                "  [{}] {} ({}) - {}\n",
                v.severity.as_str().to_uppercase(),
                v.gate_id,
                v.fingerprint,
                v.summary
            ));
            if verbose && !v.detail.is_empty() {
                out.push_str(&format!("      {}\n", v.detail));
            }
        }
    }
    out
}

fn efficiency_metric_description(id: &str) -> Option<&'static str> {
    match id {
        "cache_hit_rate_pct" => Some("Share of cache-capable input tokens served from KV cache instead of re-processed."),
        "uncached_tokens_per_landed_cl" => Some("Average uncached input tokens spent per landed change in this suite's own audit window."),
        "non_productive_waste_pct" => Some("Share of uncached tokens spent on retry/rework rounds or abandoned tasks."),
        "landing_time_p50_mins" => Some("Median elapsed minutes from task creation to landing."),
        "landing_time_p90_mins" => Some("90th-percentile elapsed minutes from task creation to landing."),
        "sub5m_cache_bust_rate_pct" => Some("Share of warm sessions that dropped to a cold cache within five minutes."),
        "compaction_thrash_rate" => Some("Average context compactions triggered per active agent session."),
        "oversized_input_churn_rate_pct" => Some("Share of model calls sending at least 30,000 uncached input tokens."),
        "thought_to_output_ratio" => Some("Ratio of reasoning tokens to visible output tokens across sampled calls."),
        "queue_wait_share_pct" => Some("Share of total task landing time spent waiting in queues rather than running."),
        "review_bounce_rate_pct" => Some("Share of reviewed tasks returned with changes requested before approval."),
        "batch_coalescing_ratio" => Some("Average changes grouped together per landing/promotion batch."),
        "provider_concentration_pct" => Some("Share of traffic concentrated on the single busiest provider target."),
        "rate_429_pct" => Some("Share of tracked model requests throttled with HTTP 429 rate-limit errors."),
        "retry_amplification" => Some("HTTP request attempts per completed model turn (1x means zero retries)."),
        "ttft_miss_penalty_ratio" => Some("Time-to-first-token slowdown on cache misses compared with cache hits."),
        "failover_hop_waste_pct" => Some("Share of uncached tokens triggered by switching providers mid-session."),
        "frontier_on_lightweight_tasks_pct" => Some("Share of lightweight tasks routed to frontier-tier models."),
        "samples_usage_events" => Some("Model usage events observed in this suite's own audit window (sample-size context)."),
        "samples_tasks_window" => Some("Tasks observed in this suite's own audit window (sample-size context)."),
        _ => None,
    }
}

fn push_opt_metric(
    out: &mut Vec<HealthMetric>,
    id: &str,
    label: &str,
    val: Option<f64>,
    unit: &str,
    direction: MetricDirection,
    target: Option<f64>,
) {
    if let Some(v) = val {
        out.push(HealthMetric {
            id: id.into(),
            label: label.into(),
            description: efficiency_metric_description(id).map(str::to_string),
            value: round3(v),
            unit: unit.into(),
            direction,
            baseline: None,
            target,
        });
    }
}

fn assemble_metrics(
    kv: &KvMetricsOut,
    land: &LandingMetricsOut,
    prov: &ProviderMetricsOut,
    sample_calls: usize,
) -> Vec<HealthMetric> {
    let mut metrics = Vec::new();
    // Order top 4 hero metrics first for `/?view=flywheel` Scorecard summary (slices `..4`).
    // `baseline` stays `None` so `--ratchet` / `ratchet_file` controls monotonic gating cleanly.
    push_opt_metric(
        &mut metrics,
        "cache_hit_rate_pct",
        "KV-Cache Hit Rate",
        kv.cache_hit_rate_pct,
        "%",
        MetricDirection::Up,
        Some(95.0),
    );
    push_opt_metric(
        &mut metrics,
        "uncached_tokens_per_landed_cl",
        "Uncached Tok / Landed CL",
        kv.uncached_tokens_per_landed_cl,
        "tok",
        MetricDirection::Down,
        Some(850_000.0),
    );
    push_opt_metric(
        &mut metrics,
        "non_productive_waste_pct",
        "Non-Productive Waste",
        kv.non_productive_waste_pct,
        "%",
        MetricDirection::Down,
        Some(10.0),
    );
    push_opt_metric(
        &mut metrics,
        "landing_time_p50_mins",
        "Landing Time p50",
        land.landing_time_p50_mins,
        "min",
        MetricDirection::Down,
        Some(60.0),
    );
    push_opt_metric(
        &mut metrics,
        "sub5m_cache_bust_rate_pct",
        "Sub-5m Cache Bust Rate",
        kv.sub5m_cache_bust_rate_pct,
        "%",
        MetricDirection::Down,
        Some(2.0),
    );
    push_opt_metric(
        &mut metrics,
        "compaction_thrash_rate",
        "Compactions / Agent",
        kv.compaction_thrash_rate,
        "x",
        MetricDirection::Down,
        Some(1.0),
    );
    push_opt_metric(
        &mut metrics,
        "oversized_input_churn_rate_pct",
        "Oversized (>=30k) Step Rate",
        kv.oversized_input_churn_rate_pct,
        "%",
        MetricDirection::Down,
        Some(5.0),
    );
    push_opt_metric(
        &mut metrics,
        "thought_to_output_ratio",
        "Thought / Output Ratio",
        kv.thought_to_output_ratio,
        "x",
        MetricDirection::Down,
        Some(3.0),
    );
    push_opt_metric(
        &mut metrics,
        "landing_time_p90_mins",
        "Landing Time p90",
        land.landing_time_p90_mins,
        "min",
        MetricDirection::Down,
        Some(120.0),
    );
    push_opt_metric(
        &mut metrics,
        "queue_wait_share_pct",
        "Queue Wait Share",
        land.queue_wait_share_pct,
        "%",
        MetricDirection::Down,
        Some(25.0),
    );
    push_opt_metric(
        &mut metrics,
        "review_bounce_rate_pct",
        "Review Bounce Rate",
        land.review_bounce_rate_pct,
        "%",
        MetricDirection::Down,
        Some(10.0),
    );
    push_opt_metric(
        &mut metrics,
        "batch_coalescing_ratio",
        "Batch Coalescing Ratio",
        land.batch_coalescing_ratio,
        "tasks/batch",
        MetricDirection::Up,
        Some(2.0),
    );
    push_opt_metric(
        &mut metrics,
        "provider_concentration_pct",
        "Top-Target Burn Share",
        prov.provider_concentration_pct,
        "%",
        MetricDirection::Down,
        Some(75.0),
    );
    push_opt_metric(
        &mut metrics,
        "rate_429_pct",
        "HTTP 429 Rate",
        prov.rate_429_pct,
        "%",
        MetricDirection::Down,
        Some(0.5),
    );
    push_opt_metric(
        &mut metrics,
        "retry_amplification",
        "Retry Amplification",
        prov.retry_amplification,
        "x",
        MetricDirection::Down,
        Some(1.05),
    );
    push_opt_metric(
        &mut metrics,
        "ttft_miss_penalty_ratio",
        "TTFT Cache-Miss Penalty",
        prov.ttft_miss_penalty_ratio,
        "x",
        MetricDirection::Down,
        Some(3.0),
    );
    push_opt_metric(
        &mut metrics,
        "failover_hop_waste_pct",
        "Failover Hop Cache Waste",
        prov.failover_hop_waste_pct,
        "%",
        MetricDirection::Down,
        Some(1.0),
    );
    push_opt_metric(
        &mut metrics,
        "frontier_on_lightweight_tasks_pct",
        "Frontier on Lightweight Tasks",
        prov.frontier_on_lightweight_tasks_pct,
        "%",
        MetricDirection::Down,
        Some(25.0),
    );
    metrics.push(HealthMetric {
        id: "samples_usage_events".into(),
        label: "Sampled Model Calls".into(),
        description: efficiency_metric_description("samples_usage_events").map(str::to_string),
        value: sample_calls as f64,
        unit: "calls".into(),
        direction: MetricDirection::Up,
        baseline: None,
        target: None,
    });
    metrics.push(HealthMetric {
        id: "samples_tasks_window".into(),
        label: "Sampled Tasks".into(),
        description: efficiency_metric_description("samples_tasks_window").map(str::to_string),
        value: land.window_task_count as f64,
        unit: "tasks".into(),
        direction: MetricDirection::Up,
        baseline: None,
        target: None,
    });
    metrics
}

// ── Dimension 1: KV-Cache & Token Efficiency ───────────────────────────────────────────────────

#[derive(Default)]
struct KvMetricsOut {
    cache_hit_rate_pct: Option<f64>,
    uncached_tokens_per_landed_cl: Option<f64>,
    sub5m_cache_bust_rate_pct: Option<f64>,
    compaction_thrash_rate: Option<f64>,
    non_productive_waste_pct: Option<f64>,
    oversized_input_churn_rate_pct: Option<f64>,
    thought_to_output_ratio: Option<f64>,
}

fn analyze_kv_cache_and_tokens(
    usage: &UsageView<'_>,
    tasks: &[TaskLifecycle],
    window_events: &[StoreEvent],
    win: &AuditWindow<'_>,
    violations: &mut Vec<HealthViolation>,
) -> KvMetricsOut {
    let cur_samples = usage.cur_samples;
    let cur_agg = usage.cur_agg;
    let prior_agg = usage.prior_agg;
    let cur_start_ms = win.cur_start_ms;
    let now_ms = win.now_ms;
    let opts = win.opts;

    let mut out = KvMetricsOut {
        cache_hit_rate_pct: cur_agg.cache_hit_rate_pct(opts.min_samples),
        ..Default::default()
    };
    if let Some(hit_pct) = out.cache_hit_rate_pct {
        let cap_in = cur_agg
            .cache_read
            .saturating_add(cur_agg.cache_capable_uncached);
        let prior_hit = prior_agg.cache_hit_rate_pct(opts.min_samples);
        let dropped_pp = prior_hit.map(|p| p - hit_pct).unwrap_or(0.0);
        if hit_pct < 90.0 || dropped_pp >= 4.0 {
            let ideal_unc = ((cap_in as f64) * 0.05).round() as u64;
            let est_savings = cur_agg.cache_capable_uncached.saturating_sub(ideal_unc);
            let severity = if hit_pct < 85.0 || dropped_pp >= 8.0 {
                HealthSeverity::Error
            } else {
                HealthSeverity::Warning
            };
            let prior_note = prior_hit
                .map(|p| format!(", prior={p:.2}% (delta={:+.2}pp)", hit_pct - p))
                .unwrap_or_default();
            violations.push(HealthViolation {
                fingerprint: "eff:kv:cache_hit_drop:fleet".into(),
                gate_id: "EFF-KV-01".into(),
                severity,
                summary: format!(
                    "Fleet KV-cache hit rate {hit_pct:.2}% across N={} calls (uncached={} tok)",
                    cur_agg.calls_with_cache_metric, cur_agg.cache_capable_uncached
                ),
                path: "telemetry.db:usage_events".into(),
                line: None,
                detail: format!(
                    "window={}h N={} cache_read={}/{} ({hit_pct:.2}%){prior_note}; \
                     est_uncached_savings_at_95pct={} tok. Inspect mid-session cache busts, \
                     prefix stability, and slot concurrency.",
                    opts.window_hours,
                    cur_agg.calls_with_cache_metric,
                    cur_agg.cache_read,
                    cap_in,
                    est_savings
                ),
            });
        }
    }

    let mut by_role: BTreeMap<String, Vec<&UsageSample>> = BTreeMap::new();
    for s in cur_samples {
        if let Some(role) = infer_role(s) {
            by_role.entry(role).or_default().push(s);
        }
    }
    for (role, rs) in &by_role {
        let r_agg = TokenWindowAgg::from_samples(rs);
        if let Some(r_hit) = r_agg.cache_hit_rate_pct(opts.min_samples) {
            let threshold = if role == "reviewer" || role == "fork" {
                86.0
            } else {
                90.0
            };
            if r_hit < threshold {
                let cap_in = r_agg.cache_read.saturating_add(r_agg.cache_capable_uncached);
                let ideal_unc = ((cap_in as f64) * 0.05).round() as u64;
                let est_savings = r_agg.cache_capable_uncached.saturating_sub(ideal_unc);
                violations.push(HealthViolation {
                    fingerprint: format!("eff:kv:cache_hit_drop:role:{role}"),
                    gate_id: "EFF-KV-01".into(),
                    severity: if r_hit < threshold - 5.0 {
                        HealthSeverity::Error
                    } else {
                        HealthSeverity::Warning
                    },
                    summary: format!(
                        "Role '{role}' KV-cache hit rate {r_hit:.2}% (< {threshold:.0}%, N={})",
                        r_agg.calls_with_cache_metric
                    ),
                    path: "telemetry.db:usage_events".into(),
                    line: None,
                    detail: format!(
                        "role={role} N={} cache_read={}/{} uncached={}; \
                         est_uncached_savings_at_95pct={} tok.",
                        r_agg.calls_with_cache_metric,
                        r_agg.cache_read,
                        cap_in,
                        r_agg.cache_capable_uncached,
                        est_savings
                    ),
                });
            }
        }
    }

    let mut compaction_times_by_agent: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    let mut compaction_count = 0usize;
    let mut compaction_limit_count = 0usize;
    for ev in window_events {
        if ev.created_at < cur_start_ms || ev.created_at > now_ms {
            continue;
        }
        if ev.kind == "compaction.done" {
            compaction_count += 1;
            let agent = ev
                .payload
                .get("agent_id")
                .and_then(Value::as_str)
                .unwrap_or(&ev.actor)
                .trim()
                .to_string();
            compaction_times_by_agent
                .entry(agent)
                .or_default()
                .push(ev.created_at);
        } else if ev.kind == "compaction.limit_reached" {
            compaction_limit_count += 1;
        }
    }
    let active_agents: BTreeSet<&str> = cur_samples
        .iter()
        .map(|s| s.agent_id.as_str())
        .filter(|a| !a.is_empty())
        .collect();
    if (!active_agents.is_empty() && compaction_count > 0) || compaction_limit_count > 0 {
        let denom = active_agents.len().max(1);
        let rate = compaction_count as f64 / denom as f64;
        if !active_agents.is_empty() {
            out.compaction_thrash_rate = Some(rate);
        }
        if (!active_agents.is_empty() && active_agents.len() >= opts.min_task_samples && rate > 1.5)
            || compaction_limit_count > 0
        {
            violations.push(HealthViolation {
                fingerprint: "eff:kv:compaction_thrash".into(),
                gate_id: "EFF-KV-03".into(),
                severity: if compaction_limit_count > 0 || rate > 2.5 {
                    HealthSeverity::Error
                } else {
                    HealthSeverity::Warning
                },
                summary: format!(
                    "Compaction thrash: {compaction_count} compactions across {} agents ({rate:.2}x, limit_reached={compaction_limit_count})",
                    active_agents.len()
                ),
                path: "store.db:events".into(),
                line: None,
                detail: format!(
                    "compactions={compaction_count} limit_reached={compaction_limit_count} active_agents={}. \
                     Trim oversized tool outputs or raise compaction threshold/handoff cadence.",
                    active_agents.len()
                ),
            });
        }
    }

    let mut by_session: BTreeMap<(usize, &str, &str), Vec<&UsageSample>> = BTreeMap::new();
    for s in usage.cur_seq {
        by_session
            .entry((s.stratum, s.agent_id.as_str(), s.session_key.as_str()))
            .or_default()
            .push(s);
    }

    let mut eligible_pairs = 0usize;
    let mut bust_pairs = 0usize;
    let mut bust_uncached_waste = 0u64;
    let mut bust_by_model: BTreeMap<String, (usize, u64)> = BTreeMap::new();
    let mut step_churn_eligible = 0usize;
    let mut step_churn_count = 0usize;
    let mut step_churn_tokens = 0u64;

    for ((_stratum, agent, _session), seq) in &by_session {
        let comp_ts = compaction_times_by_agent.get(*agent);
        for w in seq.windows(2) {
            let (prev, cur) = (w[0], w[1]);
            let gap = cur.ts_ms - prev.ts_ms;
            if !(0..SUB5M_GAP_MS).contains(&gap) {
                continue;
            }
            if comp_ts.is_some_and(|ts_list| {
                ts_list
                    .iter()
                    .any(|&ct| ct >= prev.ts_ms && ct <= cur.ts_ms && cur.ts_ms - ct <= COMPACTION_COOLDOWN_MS)
            }) {
                continue;
            }
            if let (Some((_, _, prev_in)), Some((cur_cr, cur_unc, _))) =
                (prev.cache_capable_split(), cur.cache_capable_split())
            {
                if prev_in >= MIN_PREV_INPUT_FOR_BUST {
                    eligible_pairs += 1;
                    if (cur_cr as f64) < WARM_CACHE_HIT_MIN * (prev_in as f64) {
                        bust_pairs += 1;
                        bust_uncached_waste = bust_uncached_waste.saturating_add(cur_unc);
                        let entry = bust_by_model.entry(cur.model.clone()).or_default();
                        entry.0 += 1;
                        entry.1 = entry.1.saturating_add(cur_unc);
                    }
                }
            }
            if let Some(cur_raw_unc) = cur.input_uncached {
                step_churn_eligible += 1;
                if cur_raw_unc >= OVERSIZED_STEP_UNCACHED_TOKENS {
                    step_churn_count += 1;
                    step_churn_tokens = step_churn_tokens.saturating_add(cur_raw_unc);
                }
            }
        }
    }

    if eligible_pairs >= opts.min_samples {
        let bust_pct = (bust_pairs as f64 / eligible_pairs as f64) * 100.0;
        out.sub5m_cache_bust_rate_pct = Some(bust_pct);
        if bust_pct > 3.0 {
            let (top_model, (top_n, top_waste)) = bust_by_model
                .iter()
                .max_by_key(|(_, (_, w))| *w)
                .map(|(m, v)| (m.as_str(), *v))
                .unwrap_or(("unknown", (0, 0)));
            violations.push(HealthViolation {
                fingerprint: format!("eff:kv:sub5m_cache_bust:{top_model}"),
                gate_id: "EFF-KV-02".into(),
                severity: if bust_pct > 8.0 {
                    HealthSeverity::Error
                } else {
                    HealthSeverity::Warning
                },
                summary: format!(
                    "Sub-5m cache-bust rate {bust_pct:.2}% ({bust_pairs}/{eligible_pairs} pairs, top model={top_model})"
                ),
                path: "telemetry.db:usage_events".into(),
                line: None,
                detail: format!(
                    "bust_pairs={bust_pairs}/{eligible_pairs} ({bust_pct:.2}%) est_uncached_waste={bust_uncached_waste} tok; \
                     top_model={top_model} ({top_n} busts, {top_waste} tok). Check replica affinity, sticky session keys, and dynamic tool-list drift.",
                ),
            });
        }
    }

    if step_churn_eligible >= opts.min_samples {
        let churn_pct = (step_churn_count as f64 / step_churn_eligible as f64) * 100.0;
        out.oversized_input_churn_rate_pct = Some(churn_pct);
        if churn_pct > 10.0 {
            violations.push(HealthViolation {
                fingerprint: "eff:kv:oversized_step_churn".into(),
                gate_id: "EFF-KV-05".into(),
                severity: if churn_pct > 20.0 {
                    HealthSeverity::Error
                } else {
                    HealthSeverity::Warning
                },
                summary: format!(
                    "Oversized (>=30k tok) uncached step churn {churn_pct:.2}% ({step_churn_count}/{step_churn_eligible} steps, {step_churn_tokens} tok)"
                ),
                path: "telemetry.db:usage_events".into(),
                line: None,
                detail: format!(
                    "steps_ge_30k={step_churn_count}/{step_churn_eligible} ({churn_pct:.2}%) total_uncached={step_churn_tokens} tok. \
                     Bound tool output truncation and avoid repeating large file/node payloads.",
                ),
            });
        }
    }

    if cur_agg.output_visible > 0 && cur_agg.calls_total >= opts.min_samples {
        out.thought_to_output_ratio =
            Some(cur_agg.output_thought as f64 / cur_agg.output_visible as f64);
    }

    let task_by_id: BTreeMap<&str, &TaskLifecycle> =
        tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let mut worker_to_task: BTreeMap<&str, &str> = BTreeMap::new();
    for t in tasks {
        for w in &t.dispatched_workers {
            worker_to_task.insert(w.as_str(), t.id.as_str());
        }
    }

    let landed_ids: BTreeSet<&str> = tasks
        .iter()
        .filter(|t| {
            let landed_ts = t.submitted_at_ms.or(t.promoted_at_ms).unwrap_or(t.updated_ms);
            t.is_landed_code_task() && landed_ts >= cur_start_ms && landed_ts <= now_ms
        })
        .map(|t| t.id.as_str())
        .collect();

    let mut landed_direct_uncached = 0u64;
    let mut landed_matched_calls = 0usize;
    let mut landed_tasks_with_usage: BTreeSet<&str> = BTreeSet::new();
    let mut wasted_uncached = 0u64;
    let mut retry_waste = 0u64;
    let mut abandoned_waste = 0u64;

    for s in cur_samples {
        let Some(unc) = s.uncached_tokens() else {
            continue;
        };
        let resolved_tid = resolve_sample_task_id(s, &worker_to_task, &task_by_id);
        if let Some(tid) = resolved_tid {
            if landed_ids.contains(tid) {
                landed_direct_uncached = landed_direct_uncached.saturating_add(unc);
                landed_matched_calls = landed_matched_calls.saturating_add(s.call_count);
                landed_tasks_with_usage.insert(tid);
            }
        }
        let is_abandoned = resolved_tid.is_some_and(|tid| {
            task_by_id.get(tid).is_some_and(|t| {
                t.status == "blocked"
                    || t.status == "cancelled"
                    || (t.status == "done" && t.submitted_cl.is_none())
            })
        });
        let is_retry = s.is_retry_agent();
        if is_abandoned || is_retry {
            wasted_uncached = wasted_uncached.saturating_add(unc);
            if is_retry {
                retry_waste = retry_waste.saturating_add(unc);
            }
            if is_abandoned {
                abandoned_waste = abandoned_waste.saturating_add(unc);
            }
        }
    }

    if landed_tasks_with_usage.len() >= opts.min_task_samples && landed_matched_calls > 0 {
        out.uncached_tokens_per_landed_cl =
            Some(landed_direct_uncached as f64 / landed_tasks_with_usage.len() as f64);
    }

    let tasks_in_window = tasks
        .iter()
        .filter(|t| t.updated_ms >= cur_start_ms && t.updated_ms <= now_ms)
        .count();
    if cur_agg.uncached_input > 0
        && cur_agg.calls_total >= opts.min_samples
        && tasks_in_window >= opts.min_task_samples
    {
        let waste_pct = (wasted_uncached as f64 / cur_agg.uncached_input as f64) * 100.0;
        out.non_productive_waste_pct = Some(waste_pct);
        if waste_pct > 12.0 {
            violations.push(HealthViolation {
                fingerprint: "eff:kv:rework_and_abandoned_waste".into(),
                gate_id: "EFF-KV-04".into(),
                severity: if waste_pct > 25.0 {
                    HealthSeverity::Error
                } else {
                    HealthSeverity::Warning
                },
                summary: format!(
                    "Non-productive token waste {waste_pct:.2}% ({wasted_uncached}/{} uncached tok: retry={retry_waste}, blocked/no-CL={abandoned_waste})",
                    cur_agg.uncached_input
                ),
                path: "store.db:tasks+usage_events".into(),
                line: None,
                detail: format!(
                    "window={}h tasks={tasks_in_window} waste={wasted_uncached} ({waste_pct:.2}%); \
                     retry_a2+={retry_waste} tok, blocked_cancelled_no_cl={abandoned_waste} tok. \
                     Shift pre-dispatch @HEAD/scope checks left and curb review bounce.",
                    opts.window_hours
                ),
            });
        }
    }

    out
}

// ── Dimension 2: Landing Time & Shift-Left Pipeline Efficiency ─────────────────────────────────

#[derive(Default)]
struct LandingMetricsOut {
    window_task_count: usize,
    landing_time_p50_mins: Option<f64>,
    landing_time_p90_mins: Option<f64>,
    queue_wait_share_pct: Option<f64>,
    review_bounce_rate_pct: Option<f64>,
    batch_coalescing_ratio: Option<f64>,
}

#[derive(Clone, Copy)]
struct StageSample<'a> {
    task_id: &'a str,
    duration_ms: f64,
    end_ms: i64,
}

fn analyze_landing_and_pipeline(
    store: &dyn StoreBackend,
    tasks: &[TaskLifecycle],
    reviews: &[ReviewEntry],
    window_events: &[StoreEvent],
    win: &AuditWindow<'_>,
    violations: &mut Vec<HealthViolation>,
) -> Result<LandingMetricsOut, String> {
    let cur_start_ms = win.cur_start_ms;
    let now_ms = win.now_ms;
    let opts = win.opts;
    let in_win = |ts: i64| ts >= cur_start_ms && ts <= now_ms;
    let mut out = LandingMetricsOut {
        window_task_count: tasks.iter().filter(|t| in_win(t.updated_ms)).count(),
        ..Default::default()
    };

    let mut total_ms_samples: Vec<f64> = Vec::new();
    let mut paired_landed_queue_ms: Vec<f64> = Vec::new();
    let mut paired_landed_total_ms: Vec<f64> = Vec::new();
    let mut queue_ms_samples: Vec<StageSample<'_>> = Vec::new();
    let mut work_ms_samples: Vec<StageSample<'_>> = Vec::new();
    let mut review_ms_samples: Vec<StageSample<'_>> = Vec::new();
    let mut promote_ms_samples: Vec<StageSample<'_>> = Vec::new();
    let mut promote_pre_ms: Vec<f64> = Vec::new();
    let mut promote_post_ms: Vec<f64> = Vec::new();

    for t in tasks {
        let non_shipped = t.is_non_shipped_resolution();
        let end_ts = if non_shipped {
            None
        } else {
            t.promote_end_ms()
                .or_else(|| (t.status == "done" && t.submitted_cl.is_some()).then_some(t.updated_ms))
        };
        if let (Some(c), Some(end)) = (t.created_ms, end_ts) {
            if end >= c && in_win(end) {
                let total_ms = (end - c) as f64;
                total_ms_samples.push(total_ms);
                if let (Some(d), Some(q_ms)) = (t.dispatched_at_ms, t.queue_wait_ms) {
                    if d >= c && d <= end {
                        paired_landed_queue_ms.push(q_ms as f64);
                        paired_landed_total_ms.push(total_ms);
                    }
                }
            }
        }
        if let (Some(d), Some(q_ms)) = (t.dispatched_at_ms, t.queue_wait_ms) {
            if in_win(d) {
                queue_ms_samples.push(StageSample {
                    task_id: t.id.as_str(),
                    duration_ms: q_ms as f64,
                    end_ms: d,
                });
            }
        }
        let work_end = [t.first_in_review_at_ms, t.approved_at_ms]
            .into_iter()
            .flatten()
            .min();
        if let (Some(d), Some(rev_end)) = (t.dispatched_at_ms, work_end) {
            if rev_end >= d && in_win(rev_end) {
                work_ms_samples.push(StageSample {
                    task_id: t.id.as_str(),
                    duration_ms: (rev_end - d) as f64,
                    end_ms: rev_end,
                });
            }
        }
        if !t.has_pre_lookback_approval {
            if let (Some(r0), Some(app)) = (t.first_in_review_at_ms, t.approved_at_ms) {
                if app >= r0 && in_win(app) {
                    review_ms_samples.push(StageSample {
                        task_id: t.id.as_str(),
                        duration_ms: (app - r0) as f64,
                        end_ms: app,
                    });
                }
            }
        }
        if !non_shipped {
            if let Some(dwell) = t.promote_dwell {
                if in_win(dwell.end_ms) {
                    promote_ms_samples.push(StageSample {
                        task_id: t.id.as_str(),
                        duration_ms: dwell.total_ms as f64,
                        end_ms: dwell.end_ms,
                    });
                    if let Some((pre, post)) = dwell.split_ms {
                        promote_pre_ms.push(pre as f64);
                        promote_post_ms.push(post as f64);
                    }
                }
            }
        }
    }

    if total_ms_samples.len() >= opts.min_task_samples {
        out.landing_time_p50_mins = percentile(&total_ms_samples, 0.50).map(|ms| ms / 60_000.0);
        out.landing_time_p90_mins = percentile(&total_ms_samples, 0.90).map(|ms| ms / 60_000.0);
    }
    if paired_landed_total_ms.len() >= opts.min_task_samples {
        let paired_tot_sum: f64 = paired_landed_total_ms.iter().sum();
        if paired_tot_sum > 0.0 {
            let paired_q_sum: f64 = paired_landed_queue_ms.iter().sum();
            out.queue_wait_share_pct = Some(((paired_q_sum / paired_tot_sum) * 100.0).min(100.0));
        }
    }

    let window_hours = opts.window_hours.max(1);
    let recent_start_ms = (window_hours >= MIN_WINDOW_HOURS_FOR_RECENT)
        .then(|| now_ms.saturating_sub((RECENT_SUBWINDOW_HOURS as i64) * 3_600_000));
    for (stage, samples_ms, warn_p90_min) in [
        ("queue", &queue_ms_samples, 45.0),
        ("work", &work_ms_samples, 90.0),
        ("review", &review_ms_samples, 45.0),
        ("promote", &promote_ms_samples, 45.0),
    ] {
        if samples_ms.len() < opts.min_task_samples {
            continue;
        }
        let vals: Vec<f64> = samples_ms.iter().map(|s| s.duration_ms).collect();
        let p50_m = percentile(&vals, 0.50).unwrap_or(0.0) / 60_000.0;
        let p90_m = percentile(&vals, 0.90).unwrap_or(0.0) / 60_000.0;
        if p90_m > warn_p90_min {
            let mut ranked = samples_ms.clone();
            ranked.sort_by(|a, b| {
                b.duration_ms
                    .total_cmp(&a.duration_ms)
                    .then_with(|| a.task_id.cmp(b.task_id))
            });
            let slowest: Vec<String> = ranked
                .into_iter()
                .take(3)
                .map(|s| format!("{} ({:.1}m)", s.task_id, s.duration_ms / 60_000.0))
                .collect();
            let mut detail = format!(
                "window={window_hours}h stage={stage} N={} p50={p50_m:.1}m p90={p90_m:.1}m \
                 threshold_p90={warn_p90_min:.0}m; est_p90_savings={:.1}m/task",
                samples_ms.len(),
                (p90_m - warn_p90_min).max(0.0),
            );
            if stage == "promote" && promote_pre_ms.len() >= opts.min_task_samples {
                if let (Some(pre_p90), Some(post_p90)) = (
                    percentile(&promote_pre_ms, 0.90),
                    percentile(&promote_post_ms, 0.90),
                ) {
                    detail.push_str(&format!(
                        "; pre_submit_p90={:.1}m post_submit_p90={:.1}m",
                        pre_p90 / 60_000.0,
                        post_p90 / 60_000.0,
                    ));
                }
            }
            if let Some(recent_start) = recent_start_ms {
                let recent_vals: Vec<f64> = samples_ms
                    .iter()
                    .filter(|s| s.end_ms >= recent_start)
                    .map(|s| s.duration_ms)
                    .collect();
                if recent_vals.len() >= opts.min_task_samples {
                    if let Some(recent_p90) = percentile(&recent_vals, 0.90) {
                        detail.push_str(&format!(
                            "; recent_{RECENT_SUBWINDOW_HOURS}h_p90={:.1}m (N={})",
                            recent_p90 / 60_000.0,
                            recent_vals.len(),
                        ));
                    }
                }
            }
            detail.push_str(&format!("; slowest=[{}].", slowest.join(", ")));
            violations.push(HealthViolation {
                fingerprint: format!("eff:land:stage_bottleneck:{stage}"),
                gate_id: "EFF-LAND-01".into(),
                severity: if p90_m > warn_p90_min * 2.0 {
                    HealthSeverity::Error
                } else {
                    HealthSeverity::Warning
                },
                summary: format!(
                    "Landing stage '{stage}' p90={p90_m:.1}m (> {warn_p90_min:.0}m, p50={p50_m:.1}m, N={})",
                    samples_ms.len()
                ),
                path: "store.db:tasks".into(),
                line: None,
                detail,
            });
        }
    }

    let window_reviews: Vec<&ReviewEntry> = reviews
        .iter()
        .filter(|r| r.created_ms >= cur_start_ms && r.created_ms <= now_ms)
        .collect();
    if window_reviews.len() >= opts.min_task_samples {
        let changes_n = window_reviews
            .iter()
            .filter(|r| r.verdict == "changes")
            .count();
        let bounce_pct = (changes_n as f64 / window_reviews.len() as f64) * 100.0;
        out.review_bounce_rate_pct = Some(bounce_pct);
        if bounce_pct > 20.0 {
            violations.push(HealthViolation {
                fingerprint: "eff:land:review_bounce_spike".into(),
                gate_id: "EFF-LAND-02".into(),
                severity: if bounce_pct > 35.0 {
                    HealthSeverity::Error
                } else {
                    HealthSeverity::Warning
                },
                summary: format!(
                    "Review bounce rate {bounce_pct:.1}% ({changes_n}/{} reviews requested changes)",
                    window_reviews.len()
                ),
                path: "store.db:reviews".into(),
                line: None,
                detail: format!(
                    "changes_verdicts={changes_n}/{} ({bounce_pct:.1}%). Check top review comments for repeatable pre-review shift-left checks.",
                    window_reviews.len()
                ),
            });
        }
    }

    let mut batches: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for ev in window_events {
        if ev.created_at < cur_start_ms || ev.created_at > now_ms {
            continue;
        }
        if ev.kind == "task.promoted" {
            let tid = ev
                .payload
                .get("task_id")
                .and_then(Value::as_str)
                .unwrap_or(&ev.target)
                .trim()
                .to_string();
            let rev_key = ev
                .payload
                .get("promoted_rev")
                .and_then(Value::as_u64)
                .map(|r| format!("rev:{r}"))
                .or_else(|| {
                    ev.payload
                        .get("batch_id")
                        .and_then(Value::as_u64)
                        .map(|b| format!("batch:{b}"))
                });
            if let Some(bk) = rev_key {
                batches.entry(bk).or_default().insert(tid);
            }
        }
    }
    if !batches.is_empty() {
        let total_promoted: usize = batches.values().map(BTreeSet::len).sum();
        out.batch_coalescing_ratio = Some(total_promoted as f64 / batches.len() as f64);
    }

    let mut failure_buckets: BTreeMap<String, (usize, String)> = BTreeMap::new();
    for ev in window_events {
        if ev.created_at < cur_start_ms || ev.created_at > now_ms {
            continue;
        }
        if ev.kind == "task_dispatch.failed" || ev.kind == "review.shift_left" {
            let raw = ev
                .payload
                .get("reason")
                .or_else(|| ev.payload.get("summary"))
                .or_else(|| ev.payload.get("kind"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if raw.trim().is_empty() {
                continue;
            }
            let sig = classify_failure_signature(raw);
            let entry = failure_buckets
                .entry(sig)
                .or_insert_with(|| (0, truncate_str(raw.trim(), 140)));
            entry.0 += 1;
        }
    }
    if let Ok(bindings) = load_all_bindings(store) {
        for (_node, b) in bindings {
            if b.updated_at_ms < cur_start_ms || b.updated_at_ms > now_ms {
                continue;
            }
            if b.execution_phase == ExecutionPhase::Blocked {
                let raw = b
                    .metadata
                    .get("last_error")
                    .or_else(|| b.metadata.get("execution_status"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&b.title);
                let sig = classify_failure_signature(raw);
                let entry = failure_buckets
                    .entry(sig)
                    .or_insert_with(|| (0, truncate_str(raw.trim(), 140)));
                entry.0 += 1;
            }
        }
    }

    for (sig, (count, sample_msg)) in failure_buckets {
        if count >= 3 {
            violations.push(HealthViolation {
                fingerprint: format!("eff:land:repeated_shift_left:{sig}"),
                gate_id: "EFF-LAND-03".into(),
                severity: if count >= 6 {
                    HealthSeverity::Error
                } else {
                    HealthSeverity::Warning
                },
                summary: format!(
                    "Repeated failure pattern '{sig}' occurred {count}x — candidate for deterministic pre-flight ratchet"
                ),
                path: "store.db:events".into(),
                line: None,
                detail: format!(
                    "occurrences={count} signature={sig} sample=\"{sample_msg}\". \
                     Encode a fast deterministic check in tools/verify/ or pre-dispatch gate."
                ),
            });
        }
    }

    Ok(out)
}

// ── Dimension 3: Provider & Quota Efficiency ───────────────────────────────────────────────────

#[derive(Default)]
struct ProviderMetricsOut {
    provider_concentration_pct: Option<f64>,
    rate_429_pct: Option<f64>,
    retry_amplification: Option<f64>,
    ttft_miss_penalty_ratio: Option<f64>,
    failover_hop_waste_pct: Option<f64>,
    frontier_on_lightweight_tasks_pct: Option<f64>,
}

fn bare_model_id<'a>(provider: &str, model: &'a str) -> &'a str {
    let p = provider.trim();
    if !p.is_empty() {
        if let Some(rest) = model.strip_prefix(p).and_then(|s| s.strip_prefix(':')) {
            if !rest.is_empty() {
                return rest;
            }
        }
    }
    model
}

fn analyze_providers_and_quota(
    usage: &UsageView<'_>,
    tasks: &[TaskLifecycle],
    models: &[EfficiencyModelRow],
    headroom_by_bucket: &BTreeMap<String, BucketHeadroom>,
    win: &AuditWindow<'_>,
    violations: &mut Vec<HealthViolation>,
) -> ProviderMetricsOut {
    let cur_samples = usage.cur_samples;
    let cur_agg = usage.cur_agg;
    let cur_start_ms = win.cur_start_ms;
    let now_ms = win.now_ms;
    let opts = win.opts;
    let mut out = ProviderMetricsOut::default();

    // 3a. Same-provider concentration vs confirmed idle sibling headroom.
    // Key by `(provider, bare_model)` so a model name served by multiple providers never sums
    // cross-provider input over one provider's denominator (or treats `<provider>:<model>` as idle).
    if cur_agg.calls_total >= opts.min_samples && cur_agg.total_input > 0 {
        let mut by_model: BTreeMap<(String, String), (u64, usize)> = BTreeMap::new();
        let mut input_by_provider: BTreeMap<String, u64> = BTreeMap::new();
        for s in cur_samples {
            let inp = s.total_input_tokens().unwrap_or(0);
            let bare = bare_model_id(&s.provider, &s.model).to_string();
            let e = by_model.entry((s.provider.clone(), bare)).or_insert((0, 0));
            e.0 = e.0.saturating_add(inp);
            e.1 = e.1.saturating_add(s.call_count);
            let p_tot = input_by_provider.entry(s.provider.clone()).or_insert(0);
            *p_tot = p_tot.saturating_add(inp);
        }
        if let Some(((top_prov, top_model), (top_in, top_n))) =
            by_model.iter().max_by_key(|(_, (inp, _))| *inp)
        {
            let prov_in = input_by_provider.get(top_prov).copied().unwrap_or(0);
            if prov_in > 0 {
                let conc_pct = ((*top_in as f64 / prov_in as f64) * 100.0).min(100.0);
                let mut seen_sibs = BTreeSet::new();
                let idle_siblings: Vec<String> = models
                    .iter()
                    .filter(|m| {
                        if m.provider != *top_prov {
                            return false;
                        }
                        let bare = bare_model_id(top_prov, &m.id);
                        if bare == top_model.as_str()
                            || !has_confirmed_headroom(m, headroom_by_bucket)
                        {
                            return false;
                        }
                        let used = by_model
                            .get(&(top_prov.clone(), bare.to_string()))
                            .map_or(0, |(inp, _)| *inp);
                        (used as f64 / prov_in as f64) < 0.10
                            && seen_sibs.insert(bare.to_string())
                    })
                    .map(|m| m.id.clone())
                    .collect();
                let same_prov_models = by_model.keys().filter(|(p, _)| p == top_prov).count();
                if !idle_siblings.is_empty() || same_prov_models >= 2 {
                    out.provider_concentration_pct = Some(conc_pct);
                    if conc_pct > 75.0 && !idle_siblings.is_empty() {
                        let preview: Vec<&str> =
                            idle_siblings.iter().take(4).map(String::as_str).collect();
                        violations.push(HealthViolation {
                            fingerprint: format!("eff:prov:slot_imbalance:{top_model}"),
                            gate_id: "EFF-PROV-01".into(),
                            severity: if conc_pct > 85.0 {
                                HealthSeverity::Error
                            } else {
                                HealthSeverity::Warning
                            },
                            summary: format!(
                                "Model '{top_model}' concentrates {conc_pct:.1}% of {top_prov} input ({top_n} calls) while {} sibling(s) sit <10% used",
                                idle_siblings.len()
                            ),
                            path: "store.db:models+usage_events".into(),
                            line: None,
                            detail: format!(
                                "window={}h top_model={top_model} input={top_in}/{prov_in} ({conc_pct:.1}% of {top_prov}) idle_siblings=[{}]. \
                                 Spread BranchSticky task assignments across healthy sibling slots/buckets.",
                                opts.window_hours,
                                preview.join(", ")
                            ),
                        });
                    }
                }
            }
        }
    }

    // 3b. 429 rate & retry amplification (strictly respecting requests_429_tracked).
    out.rate_429_pct = cur_agg.rate_429_pct(opts.min_samples);
    out.retry_amplification = cur_agg.retry_amplification(opts.min_samples);
    let mut by_bucket: BTreeMap<&str, Vec<&UsageSample>> = BTreeMap::new();
    for s in cur_samples {
        let key = if s.bucket_key.trim().is_empty() {
            s.provider.as_str()
        } else {
            s.bucket_key.as_str()
        };
        by_bucket.entry(key).or_default().push(s);
    }
    for (bucket, bs) in by_bucket {
        let b_agg = TokenWindowAgg::from_samples(&bs);
        let r429 = b_agg.rate_429_pct(opts.min_samples);
        let ramp = b_agg.retry_amplification(opts.min_samples);
        if r429.is_some_and(|r| r > 1.0) || ramp.is_some_and(|x| x > 1.05) {
            let sev = if r429.is_some_and(|r| r > 5.0) || ramp.is_some_and(|x| x > 1.25) {
                HealthSeverity::Error
            } else {
                HealthSeverity::Warning
            };
            violations.push(HealthViolation {
                fingerprint: format!("eff:prov:rate_429_spike:{bucket}"),
                gate_id: "EFF-PROV-02".into(),
                severity: sev,
                summary: format!(
                    "Bucket '{bucket}' throttle/retry spike: 429={} retry_amp={}",
                    r429.map(|v| format!("{v:.2}%")).unwrap_or_else(|| "N/A".into()),
                    ramp.map(|v| format!("{v:.2}x")).unwrap_or_else(|| "N/A".into()),
                ),
                path: "telemetry.db:usage_events".into(),
                line: None,
                detail: format!(
                    "bucket={bucket} errors_429={} tracked_reqs={} attempts={} completed={}.",
                    b_agg.errors_429,
                    b_agg.requests_429_tracked,
                    b_agg.http_attempts,
                    b_agg.completed_turns
                ),
            });
        }
    }

    // 3c. TTFT cache-miss latency penalty (requires >=5 warm and >=3 cold ttft_ms samples).
    let mut by_model_ttft: BTreeMap<&str, (Vec<f64>, Vec<f64>)> = BTreeMap::new();
    let mut all_warm_ttft: Vec<f64> = Vec::new();
    let mut all_cold_ttft: Vec<f64> = Vec::new();
    for s in usage.cur_seq.iter().chain(usage.extra_cold_ttft.iter()) {
        let Some(ttft) = s.ttft_ms else { continue };
        let Some((cr, _unc, tot)) = s.cache_capable_split() else { continue };
        let frac = cr as f64 / tot as f64;
        let entry = by_model_ttft.entry(s.model.as_str()).or_default();
        if frac >= WARM_CACHE_HIT_MIN {
            entry.0.push(ttft as f64);
            all_warm_ttft.push(ttft as f64);
        } else if frac < COLD_CACHE_HIT_MAX {
            entry.1.push(ttft as f64);
            all_cold_ttft.push(ttft as f64);
        }
    }
    if all_warm_ttft.len() >= 5 && all_cold_ttft.len() >= 3 {
        if let (Some(w_med), Some(c_med)) = (
            percentile(&all_warm_ttft, 0.50),
            percentile(&all_cold_ttft, 0.50),
        ) {
            if w_med > 0.0 {
                out.ttft_miss_penalty_ratio = Some(c_med / w_med);
            }
        }
    }
    for (model, (warm, cold)) in by_model_ttft {
        if warm.len() >= 5 && cold.len() >= 3 {
            let w_med = percentile(&warm, 0.50).unwrap_or(0.0);
            let c_med = percentile(&cold, 0.50).unwrap_or(0.0);
            if w_med > 0.0 && (c_med / w_med) > 3.0 {
                let ratio = c_med / w_med;
                violations.push(HealthViolation {
                    fingerprint: format!("eff:prov:ttft_miss_penalty:{model}"),
                    gate_id: "EFF-PROV-03".into(),
                    severity: if ratio > 8.0 {
                        HealthSeverity::Error
                    } else {
                        HealthSeverity::Warning
                    },
                    summary: format!(
                        "Model '{model}' TTFT miss penalty {ratio:.1}x (warm p50={w_med:.0}ms, cold p50={c_med:.0}ms)"
                    ),
                    path: "telemetry.db:usage_events".into(),
                    line: None,
                    detail: format!(
                        "model={model} warm_N={} cold_N={} warm_p50={w_med:.0}ms cold_p50={c_med:.0}ms. \
                         Silent KV-cache eviction inflates step latency long before HTTP 429.",
                        warm.len(),
                        cold.len()
                    ),
                });
            }
        }
    }

    // 3d. Failover / pool-hop cache-bust waste (normalized to the sampled sequence slice's
    // uncached input so stratified sampling never dilutes the ratio).
    let seq_uncached_input: u64 = usage
        .cur_seq
        .iter()
        .filter(|s| s.total_input_tokens().is_some())
        .fold(0u64, |acc, s| {
            acc.saturating_add(s.uncached_tokens().unwrap_or(0))
        });
    if usage.cur_seq.len() >= opts.min_samples && seq_uncached_input > 0 {
        let mut by_session: BTreeMap<(usize, &str, &str), Vec<&UsageSample>> = BTreeMap::new();
        for s in usage.cur_seq {
            by_session
                .entry((s.stratum, s.agent_id.as_str(), s.session_key.as_str()))
                .or_default()
                .push(s);
        }
        let mut hop_count = 0usize;
        let mut hop_uncached_waste = 0u64;
        for seq in by_session.values() {
            for w in seq.windows(2) {
                let (prev, cur) = (w[0], w[1]);
                let gap = cur.ts_ms - prev.ts_ms;
                if !(0..SUB5M_GAP_MS).contains(&gap) {
                    continue;
                }
                if prev.model != cur.model || prev.bucket_key != cur.bucket_key {
                    if let (Some((_, _, prev_in)), Some((cur_cr, cur_unc, _))) =
                        (prev.cache_capable_split(), cur.cache_capable_split())
                    {
                        if prev_in >= MIN_PREV_INPUT_FOR_BUST
                            && (cur_cr as f64) < WARM_CACHE_HIT_MIN * (prev_in as f64)
                        {
                            hop_count += 1;
                            hop_uncached_waste = hop_uncached_waste.saturating_add(cur_unc);
                        }
                    }
                }
            }
        }
        let hop_pct = (hop_uncached_waste as f64 / seq_uncached_input as f64) * 100.0;
        out.failover_hop_waste_pct = Some(hop_pct);
        if hop_pct > 3.0 {
            violations.push(HealthViolation {
                fingerprint: "eff:prov:failover_cache_bust".into(),
                gate_id: "EFF-PROV-04".into(),
                severity: if hop_pct > 8.0 {
                    HealthSeverity::Error
                } else {
                    HealthSeverity::Warning
                },
                summary: format!(
                    "Mid-session failover/pool hops busted {hop_pct:.2}% of uncached input ({hop_count} hops, {hop_uncached_waste} tok)"
                ),
                path: "telemetry.db:usage_events".into(),
                line: None,
                detail: format!(
                    "hops={hop_count} wasted_uncached={hop_uncached_waste} ({hop_pct:.2}%). \
                     Keep routing BranchSticky per task/session unless hard-down."
                ),
            });
        }
    }

    // 3e. Frontier-tier vs lightweight task-complexity alignment (confirmed headroom required).
    let has_lighter_available = models.iter().any(|m| {
        (is_lighter_tier(&m.tier) || is_lighter_model_name(&m.id))
            && has_confirmed_headroom(m, headroom_by_bucket)
    });
    if has_lighter_available {
        let tier_by_model: BTreeMap<&str, &str> =
            models.iter().map(|m| (m.id.as_str(), m.tier.as_str())).collect();
        let lightweight_tasks: Vec<&TaskLifecycle> = tasks
            .iter()
            .filter(|t| {
                t.updated_ms >= cur_start_ms
                    && t.updated_ms <= now_ms
                    && t.dispatched_model.is_some()
                    && is_lightweight_task(t)
            })
            .collect();
        if lightweight_tasks.len() >= opts.min_task_samples {
            let frontier_n = lightweight_tasks
                .iter()
                .filter(|t| {
                    t.dispatched_model.as_deref().is_some_and(|mid| {
                        is_frontier_model_name(mid)
                            || tier_by_model
                                .get(mid)
                                .is_some_and(|tier| is_frontier_tier(tier))
                    })
                })
                .count();
            let pct = (frontier_n as f64 / lightweight_tasks.len() as f64) * 100.0;
            out.frontier_on_lightweight_tasks_pct = Some(pct);
            if pct > 75.0 {
                violations.push(HealthViolation {
                    fingerprint: "eff:prov:frontier_tier_mismatch".into(),
                    gate_id: "EFF-PROV-05".into(),
                    severity: HealthSeverity::Warning,
                    summary: format!(
                        "{frontier_n}/{} ({pct:.1}%) lightweight UI/docs tasks pinned to frontier tier despite lighter available models",
                        lightweight_tasks.len()
                    ),
                    path: "store.db:tasks+models".into(),
                    line: None,
                    detail: format!(
                        "lightweight_tasks={} frontier_pinned={frontier_n} ({pct:.1}%). \
                         Route UI/docs/polish cards to medium/fast tier while preserving BranchSticky per task.",
                        lightweight_tasks.len()
                    ),
                });
            }
        }
    }

    out
}

// ── Classification & numeric helpers ───────────────────────────────────────────────────────────

fn is_retry_attempt_agent_id(agent_id: &str) -> bool {
    if let Some((_, suffix)) = agent_id.rsplit_once("-a") {
        if let Ok(n) = suffix.parse::<u32>() {
            return n >= 2;
        }
    }
    false
}

fn infer_role(s: &UsageSample) -> Option<String> {
    if let Some(ref r) = s.role {
        return Some(r.clone());
    }
    let id = s.agent_id.trim();
    if id.is_empty() {
        return None;
    }
    if id == "lead" {
        Some("lead".into())
    } else if id.starts_with("lead-f-") {
        Some("fork".into())
    } else if id.starts_with("reviewer") {
        Some("reviewer".into())
    } else if id.starts_with("worker") || id.starts_with("w-") {
        Some("worker".into())
    } else {
        None
    }
}

fn is_lightweight_task(t: &TaskLifecycle) -> bool {
    let has_heavy_tag = t.tags.iter().any(|tag| {
        matches!(
            tag.as_str(),
            "core" | "store" | "abi" | "rust" | "infra" | "security" | "telemetry"
        )
    });
    if has_heavy_tag {
        return false;
    }
    let has_light_tag = t
        .tags
        .iter()
        .any(|tag| matches!(tag.as_str(), "ui" | "docs" | "css" | "polish" | "mechanical"));
    let lower = t.title.to_ascii_lowercase();
    let light_title = ["css", "polish", "typo", "docs", "readme", "copy", "ui "]
        .iter()
        .any(|kw| lower.contains(kw));
    has_light_tag || light_title
}

fn is_frontier_tier(tier: &str) -> bool {
    matches!(tier.to_ascii_lowercase().as_str(), "frontier" | "strong")
}

fn is_frontier_model_name(model: &str) -> bool {
    let low = model.to_ascii_lowercase();
    low.ends_with("-high")
        || low.ends_with("-max")
        || low.ends_with("-xhigh")
        || low.contains("-high-")
        || low.contains("-xhigh-")
}

fn is_lighter_tier(tier: &str) -> bool {
    matches!(
        tier.to_ascii_lowercase().as_str(),
        "fast" | "medium" | "low" | "lite" | "flash" | "mini" | "small"
    )
}

fn is_lighter_model_name(model: &str) -> bool {
    let low = model.to_ascii_lowercase();
    low.contains("-medium")
        || low.contains("-low")
        || low.contains("flash")
        || low.contains("lite")
        || low.contains("mini")
}

fn classify_failure_signature(raw: &str) -> String {
    let low = raw.to_ascii_lowercase();
    if low.contains("no such file or directory") || low.contains("missing toolchain") {
        "missing_toolchain_or_binary".into()
    } else if low.contains("ratchet") || low.contains("prod_rs_files_over_2500_loc") {
        "arch_ratchet_regression".into()
    } else if low.contains("merge conflict") || low.contains("out of date") {
        "merge_conflict_or_stale_base".into()
    } else if low.contains("timed out") || low.contains("timeout") {
        "timeout".into()
    } else if low.contains("circuit_open") || low.contains("canary") {
        "canary_or_circuit_open".into()
    } else {
        let words: Vec<&str> = low
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| w.len() >= 3)
            .take(4)
            .collect();
        if words.is_empty() {
            "unknown_failure".into()
        } else {
            words.join("_")
        }
    }
}

fn percentile(vals: &[f64], q: f64) -> Option<f64> {
    if vals.is_empty() {
        return None;
    }
    let mut sorted = vals.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let idx = ((sorted.len() - 1) as f64 * q.clamp(0.0, 1.0)).round() as usize;
    sorted.get(idx).copied()
}

fn nonneg_i64(v: i64) -> Option<u64> {
    u64::try_from(v).ok()
}

fn sum_opt_u64<const N: usize>(vals: [Option<u64>; N]) -> Option<u64> {
    let mut any = false;
    let mut acc = 0u64;
    for v in vals.into_iter().flatten() {
        any = true;
        acc = acc.saturating_add(v);
    }
    any.then_some(acc)
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn format_num(v: f64) -> String {
    if (v.fract()).abs() < 1e-6 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v:.2}")
    }
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push_str("...");
    }
    out
}
