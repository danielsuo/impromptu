//! Standing, zero-LLM Task Cycle-Time health check for `[flywheel.health]`
//! (`suite_id = "cycle-time-health"`, `check_cmd = ["builtin:cycle_time_health", ...]`).
//!
//! Measures over a rolling window (default 24h) directly from the Store, telemetry sibling, and
//! Tape `traces.db` sibling:
//! - End-to-end task cycle time p50/p90 (`create -> done`, excluding exempt resolutions), plus
//!   queued (`create -> first in_progress`), ready (`ready -> done`), active
//!   (`first in_progress -> done`), execution (`first in_progress -> submitted`, gating
//!   `EFF-CYC-01` when attributed, with `create -> done` fallback for non-train stores), and
//!   promotion wait (`submitted -> done`, gating `EFF-CYC-07`) p50 splits.
//! - Merge-train peel rate (`peeled / submitted` %).
//! - Cold re-dispatch ratio (`fresh_redispatches / total_redispatches` %).
//! - Hung LLM turns (`latency_ms > 300_000`).
//! - Verifier/shell wall-clock share (%) and verifier wall-clock p90 (`doctor.sh` /
//!   `pre_push_audit.sh`), plus merge-train batch `verify_ms` p90.
//!
//! Reads strictly via the backend-agnostic [`Store`] API (`core::state`, using
//! [`PluginStoreHost::open_primary_read_only`] when given a standalone local SQLite path) and
//! queries file/sidecar `traces.db` over `tape/latest_seq` + `tape/since_seq` JSON-RPC
//! (`impromptu_core::rpc::RpcPeer`, zero direct `rusqlite` dependency in `impromptu_flywheel`).

use crate::child::{connect_sibling_plugin_rpc, shutdown_sibling_plugin_rpc};
use crate::config::{HealthGateMode, HealthSuiteConfig, HealthSuiteKind};
use crate::health::budgets::{
    evaluate_upper_budget, fmt_num, format_down_trend, merge_status, next_arg_f64, next_arg_str,
    next_arg_u64, next_arg_usize, percentile, record_open_task_fingerprints, round_3,
    sort_violations, UpperBudget, UpperBudgetCheck, DEFAULT_CONSECUTIVE_BREACHES,
};
use crate::health::{
    health_snapshot_node_id, FlywheelHealthSnapshot, HealthMetric, HealthReport, HealthSeverity,
    HealthStatus, HealthViolation, MetricDirection, HEALTH_REPORT_SCHEMA_VERSION,
};
use crate::landing_gate::{extract_exempt_resolution, extract_task_created_ms, parse_pos_ts_ms};
use crate::merge_train::{EVENT_BATCH_PEELED, EVENT_BATCH_SUBMITTED};
use crate::promote_train::{task_status, EVENT_TASK_PROMOTED};
use impromptu_core::plugin::{CORE_PLUGIN_RPC_VERSION, METHOD_PLUGIN_HELLO};
use impromptu_core::rpc::RpcPeer;
use impromptu_core::state::{
    epoch_now_ms, is_effective_multi_user_backend, is_remote_backend_origin,
    is_remote_origin_target, is_remote_store_target, opt_trimmed, redact_uri_passwords_in_text,
    resolve_store_sidecar_path_with, Caller, ColSpec, ColType, EventFilter, EventQuery, Filter,
    FilterOp, NodeQuery, OrderBy, PluginStoreHost, RowData, SqlVal, StoreBackend, StoreBackendExt,
    StoreRead, StoreReadResult, StoreTarget, TableQuery, TableSpec, TurnRouteRequest,
    DEFAULT_STORE_ALIAS, STORE_BACKEND_ENV_TARGET,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

fn resolve_store_sidecar_path(store_path: &Path, filename: &str) -> PathBuf {
    resolve_store_sidecar_path_with(store_path, filename, || {
        std::env::var("IMP_STATE_DIR")
            .ok()
            .and_then(|v| opt_trimmed(Some(&v)))
            .map(PathBuf::from)
            .unwrap_or_else(impromptu_core::config::state_dir)
    })
}

pub const CYCLE_TIME_HEALTH_SUITE_ID: &str = "cycle-time-health";
pub const CYCLE_TIME_HEALTH_KIND: &str = "runtime";
pub const BUILTIN_CYCLE_TIME_HEALTH_CMD: &str = "builtin:cycle_time_health";
pub const CYCLE_TIME_HEALTH_DESCRIPTION: &str =
    "Rolling 24h audit of task execution (first in_progress -> submitted), promotion wait \
     (submitted -> done), and end-to-end cycle time (create -> done), merge-train peel rate, cold \
     re-dispatch ratio, hung LLM turns (>300s), and verifier/shell wall-clock share (no LLM calls).";

// Unified `EFF-CYC-*` rule-ID taxonomy aligned with `runtime-efficiency` (`EFF-KV/LAND/PROV-*`).
pub const RULE_CYCLE_TIME_P50: &str = "EFF-CYC-01";
pub const RULE_PEEL_RATE: &str = "EFF-CYC-02";
pub const RULE_COLD_REDISPATCH: &str = "EFF-CYC-03";
pub const RULE_HUNG_TURNS: &str = "EFF-CYC-04";
pub const RULE_VERIFIER_SHARE: &str = "EFF-CYC-05";
pub const RULE_VERIFIER_P90: &str = "EFF-CYC-06";
pub const RULE_PROMOTE_WAIT_P50: &str = "EFF-CYC-07";
pub const RULE_CYCLE_TIME_INSUFFICIENT_DATA: &str = "EFF-CYC-INFO";

pub const DEFAULT_CYCLE_TIME_WINDOW_HOURS: u64 = 24;
pub const DEFAULT_MIN_TASK_SAMPLES: usize = 5;
pub const DEFAULT_MIN_SUBMIT_SAMPLES: usize = 5;
pub const DEFAULT_MIN_REDISPATCH_SAMPLES: usize = 5;
pub const DEFAULT_MIN_SHELL_SAMPLES: usize = 10;
pub const DEFAULT_MIN_VERIFIER_SAMPLES: usize = 3;
pub const DEFAULT_HUNG_TURN_SECS: u64 = 300;
pub const DEFAULT_MAX_TRACE_SEQ_WINDOW: u64 = 200_000;
pub const DEFAULT_MAX_STORE_EVENT_SCAN: usize = 50_000;

const TELEMETRY_DB_FILENAME: &str = "telemetry.db";
const TRACES_DB_FILENAME: &str = "traces.db";
const TAPE_PLUGIN_NAME: &str = "tape";
const TAPE_BIN_NAME: &str = "impromptu-tape";
const METHOD_TAPE_LATEST_SEQ: &str = "tape/latest_seq";
const METHOD_TAPE_SINCE_SEQ: &str = "tape/since_seq";
const TAPE_RPC_TIMEOUT: Duration = Duration::from_secs(5);
const TAPE_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(500);
const TAPE_RPC_PAGE_LIMIT: usize = 2_000;
const MAX_TASK_SCAN: usize = 4_000;
const MAX_HUNG_TURN_ROWS: usize = 500;
const MAX_STORE_TRACE_ROWS: usize = 4_000;
const DEFAULT_MAX_REMOTE_TRACE_FILES: usize = 64;
const DEFAULT_MAX_REMOTE_TRACE_SHELL_ROWS: usize = 12_000;
const DEFAULT_MAX_REMOTE_TRACE_SCAN_ROWS: usize = 200_000;
const DEFAULT_MAX_REMOTE_TRACE_WALL_TIME: Duration = Duration::from_secs(15);
const DEFAULT_MAX_REMOTE_AGENT_DIRS: usize = 8_192;
const STORE_EVENT_PAGE_LIMIT: usize = 1_000;
const STORE_EVENT_SEQ_CHUNK: u64 = 50_000;
const STORE_TRACE_PAGE_LIMIT: usize = 500;
const EVENT_SEEK_BACKOFF: u64 = 64;

const EVENT_TASK_CREATED: &str = "task.created";
const EVENT_TASK_UPDATED: &str = "task.updated";
const EVENT_TASK_DONE: &str = "task.done";
const EVENT_TASK_DISPATCHED: &str = "task.dispatched";

const RELEVANT_EVENT_KINDS: &[&str] = &[
    EVENT_TASK_CREATED,
    EVENT_TASK_UPDATED,
    EVENT_TASK_DONE,
    EVENT_TASK_PROMOTED,
    EVENT_TASK_DISPATCHED,
    EVENT_BATCH_PEELED,
    EVENT_BATCH_SUBMITTED,
];

const DEFAULT_VERIFIER_PATTERNS: &[&str] = &[
    "doctor.sh",
    "tools/verify/doctor",
    "verifiers/doctor",
    "pre_push_audit.sh",
    "compile.sh",
    "perf_ratchet.sh",
    "mutants.sh",
    "tools/verify/test.sh",
    "verifiers/verify.sh",
    "verify_ui_fast.sh",
    "build_frontend.sh",
    "cargo clippy",
    "cargo test",
    "cargo build",
    "cargo check",
    "bazel test",
    "bazel build",
    "node --test",
    "npm test",
    "pytest",
];

/// Configuration options for [`evaluate_cycle_time_health`] and `builtin:cycle_time_health`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CycleTimeAuditOptions {
    pub suite_id: String,
    pub window_hours: u64,
    pub min_task_samples: usize,
    pub min_submit_samples: usize,
    pub min_redispatch_samples: usize,
    pub min_shell_samples: usize,
    pub min_verifier_samples: usize,
    pub consecutive_breaches: usize,
    pub p50_target_min: f64,
    pub p50_warn_min: f64,
    pub p50_fail_min: f64,
    pub promote_p50_target_min: f64,
    pub promote_p50_warn_min: f64,
    pub promote_p50_fail_min: f64,
    pub p90_target_min: f64,
    pub peel_target_pct: f64,
    pub peel_warn_pct: f64,
    pub peel_fail_pct: f64,
    pub cold_redispatch_target_pct: f64,
    pub cold_redispatch_warn_pct: f64,
    pub cold_redispatch_fail_pct: f64,
    pub hung_turn_secs: u64,
    pub verifier_share_target_pct: f64,
    pub verifier_share_warn_pct: f64,
    pub verifier_share_fail_pct: f64,
    pub verifier_p90_target_secs: f64,
    pub verifier_p90_warn_secs: f64,
    pub verifier_p90_fail_secs: f64,
    pub max_trace_seq_window: u64,
    pub max_store_event_scan: usize,
    /// Additional deployment-specific command substrings counted as verifier/build shell wall.
    pub extra_verifier_patterns: Vec<String>,
    pub now_ms: Option<i64>,
}

impl Default for CycleTimeAuditOptions {
    fn default() -> Self {
        Self {
            suite_id: CYCLE_TIME_HEALTH_SUITE_ID.to_string(),
            window_hours: DEFAULT_CYCLE_TIME_WINDOW_HOURS,
            min_task_samples: DEFAULT_MIN_TASK_SAMPLES,
            min_submit_samples: DEFAULT_MIN_SUBMIT_SAMPLES,
            min_redispatch_samples: DEFAULT_MIN_REDISPATCH_SAMPLES,
            min_shell_samples: DEFAULT_MIN_SHELL_SAMPLES,
            min_verifier_samples: DEFAULT_MIN_VERIFIER_SAMPLES,
            consecutive_breaches: DEFAULT_CONSECUTIVE_BREACHES,
            p50_target_min: 60.0,
            p50_warn_min: 75.0,
            p50_fail_min: 90.0,
            promote_p50_target_min: 45.0,
            promote_p50_warn_min: 60.0,
            promote_p50_fail_min: 90.0,
            p90_target_min: 180.0,
            peel_target_pct: 15.0,
            peel_warn_pct: 15.0,
            peel_fail_pct: 30.0,
            cold_redispatch_target_pct: 20.0,
            cold_redispatch_warn_pct: 25.0,
            cold_redispatch_fail_pct: 35.0,
            hung_turn_secs: DEFAULT_HUNG_TURN_SECS,
            verifier_share_target_pct: 35.0,
            verifier_share_warn_pct: 45.0,
            verifier_share_fail_pct: 60.0,
            verifier_p90_target_secs: 120.0,
            verifier_p90_warn_secs: 180.0,
            verifier_p90_fail_secs: 240.0,
            max_trace_seq_window: DEFAULT_MAX_TRACE_SEQ_WINDOW,
            max_store_event_scan: DEFAULT_MAX_STORE_EVENT_SCAN,
            extra_verifier_patterns: Vec::new(),
            now_ms: None,
        }
    }
}

impl CycleTimeAuditOptions {
    /// Parses trailing arguments after `builtin:cycle_time_health`.
    pub fn parse_builtin_args(suite_id: &str, args: &[String]) -> Result<Self, String> {
        let cmd = BUILTIN_CYCLE_TIME_HEALTH_CMD;
        let mut opts = Self {
            suite_id: suite_id.trim().to_string(),
            ..Self::default()
        };
        let mut i = 0usize;
        while i < args.len() {
            match args[i].as_str() {
                "--window-hours" => opts.window_hours = next_arg_u64(cmd, args, &mut i, 1, 720)?,
                "--min-task-samples" => {
                    opts.min_task_samples = next_arg_usize(cmd, args, &mut i, 1, 10_000)?;
                }
                "--min-submit-samples" => {
                    opts.min_submit_samples = next_arg_usize(cmd, args, &mut i, 1, 10_000)?;
                }
                "--min-redispatch-samples" => {
                    opts.min_redispatch_samples = next_arg_usize(cmd, args, &mut i, 1, 10_000)?;
                }
                "--min-shell-samples" => {
                    opts.min_shell_samples = next_arg_usize(cmd, args, &mut i, 1, 100_000)?;
                }
                "--min-verifier-samples" => {
                    opts.min_verifier_samples = next_arg_usize(cmd, args, &mut i, 1, 10_000)?;
                }
                "--consecutive-breaches" => {
                    opts.consecutive_breaches = next_arg_usize(cmd, args, &mut i, 1, 20)?;
                }
                "--p50-target-min" => opts.p50_target_min = next_arg_f64(cmd, args, &mut i, 0.0)?,
                "--p50-warn-min" => opts.p50_warn_min = next_arg_f64(cmd, args, &mut i, 0.0)?,
                "--p50-fail-min" => opts.p50_fail_min = next_arg_f64(cmd, args, &mut i, 0.0)?,
                "--promote-p50-target-min" => {
                    opts.promote_p50_target_min = next_arg_f64(cmd, args, &mut i, 0.0)?;
                }
                "--promote-p50-warn-min" => {
                    opts.promote_p50_warn_min = next_arg_f64(cmd, args, &mut i, 0.0)?;
                }
                "--promote-p50-fail-min" => {
                    opts.promote_p50_fail_min = next_arg_f64(cmd, args, &mut i, 0.0)?;
                }
                "--p90-target-min" => opts.p90_target_min = next_arg_f64(cmd, args, &mut i, 0.0)?,
                "--peel-target-pct" => opts.peel_target_pct = next_arg_f64(cmd, args, &mut i, 0.0)?,
                "--peel-warn-pct" => opts.peel_warn_pct = next_arg_f64(cmd, args, &mut i, 0.0)?,
                "--peel-fail-pct" => opts.peel_fail_pct = next_arg_f64(cmd, args, &mut i, 0.0)?,
                "--cold-redispatch-target-pct" => {
                    opts.cold_redispatch_target_pct = next_arg_f64(cmd, args, &mut i, 0.0)?;
                }
                "--cold-redispatch-warn-pct" => {
                    opts.cold_redispatch_warn_pct = next_arg_f64(cmd, args, &mut i, 0.0)?;
                }
                "--cold-redispatch-fail-pct" => {
                    opts.cold_redispatch_fail_pct = next_arg_f64(cmd, args, &mut i, 0.0)?;
                }
                "--hung-turn-secs" => {
                    opts.hung_turn_secs = next_arg_u64(cmd, args, &mut i, 1, 86_400)?;
                }
                "--verifier-share-target-pct" => {
                    opts.verifier_share_target_pct = next_arg_f64(cmd, args, &mut i, 0.0)?;
                }
                "--verifier-share-warn-pct" => {
                    opts.verifier_share_warn_pct = next_arg_f64(cmd, args, &mut i, 0.0)?;
                }
                "--verifier-share-fail-pct" => {
                    opts.verifier_share_fail_pct = next_arg_f64(cmd, args, &mut i, 0.0)?;
                }
                "--verifier-p90-target-secs" => {
                    opts.verifier_p90_target_secs = next_arg_f64(cmd, args, &mut i, 0.0)?;
                }
                "--verifier-p90-warn-secs" => {
                    opts.verifier_p90_warn_secs = next_arg_f64(cmd, args, &mut i, 0.0)?;
                }
                "--verifier-p90-fail-secs" => {
                    opts.verifier_p90_fail_secs = next_arg_f64(cmd, args, &mut i, 0.0)?;
                }
                "--max-trace-seq-window" => {
                    opts.max_trace_seq_window =
                        next_arg_u64(cmd, args, &mut i, 100, 2_000_000)?;
                }
                "--max-store-event-scan" => {
                    opts.max_store_event_scan =
                        next_arg_usize(cmd, args, &mut i, 100, 500_000)?;
                }
                "--verifier-pattern" => {
                    let pat = next_arg_str(cmd, args, &mut i)?;
                    opts.extra_verifier_patterns.push(pat.to_string());
                }
                other => return Err(format!("{cmd}: unknown argument '{other}'")),
            }
            i += 1;
        }
        opts.validate()?;
        Ok(opts)
    }

    fn validate(&self) -> Result<(), String> {
        let cmd = BUILTIN_CYCLE_TIME_HEALTH_CMD;
        for (name, t, w, f) in [
            ("p50", self.p50_target_min, self.p50_warn_min, self.p50_fail_min),
            (
                "promote-p50",
                self.promote_p50_target_min,
                self.promote_p50_warn_min,
                self.promote_p50_fail_min,
            ),
            ("peel", self.peel_target_pct, self.peel_warn_pct, self.peel_fail_pct),
            (
                "cold-redispatch",
                self.cold_redispatch_target_pct,
                self.cold_redispatch_warn_pct,
                self.cold_redispatch_fail_pct,
            ),
            (
                "verifier-share",
                self.verifier_share_target_pct,
                self.verifier_share_warn_pct,
                self.verifier_share_fail_pct,
            ),
            (
                "verifier-p90",
                self.verifier_p90_target_secs,
                self.verifier_p90_warn_secs,
                self.verifier_p90_fail_secs,
            ),
        ] {
            if !(t <= w && w <= f) {
                return Err(format!(
                    "{cmd}: {name} thresholds must satisfy target ({t}) <= warn ({w}) <= fail ({f})"
                ));
            }
        }
        Ok(())
    }
}

/// Returns `true` when `check_cmd` invokes the in-process cycle-time health suite.
pub fn is_builtin_cycle_time_health_cmd(check_cmd: &[String]) -> bool {
    check_cmd
        .first()
        .is_some_and(|c| c.trim() == BUILTIN_CYCLE_TIME_HEALTH_CMD)
}

/// Canonical `[[flywheel.health.suites]]` descriptor for the standing Task Cycle-Time suite.
pub fn cycle_time_health_suite_config(gate: HealthGateMode) -> HealthSuiteConfig {
    HealthSuiteConfig {
        id: CYCLE_TIME_HEALTH_SUITE_ID.to_string(),
        label: Some("Task Cycle Time (Landing, Peels, Restarts, Verifiers)".to_string()),
        description: Some(CYCLE_TIME_HEALTH_DESCRIPTION.to_string()),
        kind: HealthSuiteKind::Runtime,
        enabled: true,
        check_cmd: vec![BUILTIN_CYCLE_TIME_HEALTH_CMD.to_string()],
        report_suite_id: None,
        ratchet_file: None,
        gate,
        schedule_cron: Some("30 */2 * * *".to_string()),
        trigger_paths: Vec::new(),
        timeout_secs: Some(60),
        working_dir: None,
    }
}

/// One observed LLM turn exceeding `hung_turn_secs`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HungTurnRecord {
    pub model: String,
    pub source_kind: String,
    pub latency_ms: u64,
}

/// Collected rolling-window inputs consumed by the pure [`evaluate_cycle_time_sample`] evaluator.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CycleTimeSample {
    pub cycle_times_min: Vec<f64>,
    /// Observed queue wait durations (`created -> first in_progress`) in seconds, clamped `>= 0`.
    #[serde(default)]
    pub queued_secs: Vec<f64>,
    /// Observed ready-to-done durations (`ready_at_ms` clamped to `[created, first in_progress]`
    /// -> `done`) in seconds; negative/non-finite entries are excluded.
    #[serde(default)]
    pub ready_to_done_secs: Vec<f64>,
    /// Observed active execution durations (`first in_progress -> done`) in seconds, clamped `>= 0`.
    #[serde(default)]
    pub active_secs: Vec<f64>,
    /// Observed execution-to-submit durations (`first in_progress -> submitted`) in seconds;
    /// negative/non-finite entries are excluded.
    #[serde(default)]
    pub exec_to_submit_secs: Vec<f64>,
    /// Observed promotion-wait durations (`submitted -> done`) in seconds;
    /// negative/non-finite entries are excluded.
    #[serde(default)]
    pub promote_wait_secs: Vec<f64>,
    pub peeled_count: usize,
    pub peeled_distinct_tasks: usize,
    pub submitted_changes: usize,
    pub batch_verify_secs: Vec<f64>,
    pub initial_dispatches: usize,
    pub fresh_redispatches: usize,
    pub resumed_redispatches: usize,
    pub events_truncated: bool,
    /// `true` iff telemetry was readable and contained at least one timed turn in the window.
    pub telemetry_has_timed_turns: bool,
    pub telemetry_note: Option<String>,
    pub hung_turns: Vec<HungTurnRecord>,
    pub hung_turns_capped: bool,
    /// `true` iff `traces.db` was readable.
    pub traces_available: bool,
    pub traces_note: Option<String>,
    pub trace_span_hours: Option<f64>,
    pub shell_calls: usize,
    pub shell_wall_ms: u64,
    pub verifier_calls: usize,
    pub verifier_wall_ms: u64,
    pub doctor_secs: Vec<f64>,
    pub pre_push_audit_secs: Vec<f64>,
    pub open_task_fingerprints: BTreeMap<String, String>,
}

/// Pure deterministic evaluator turning a [`CycleTimeSample`] and optional prior snapshot into a
/// canonical [`HealthReport`] with `insufficient_data` guards and consecutive-breach hysteresis.
pub fn evaluate_cycle_time_sample(
    sample: &CycleTimeSample,
    prev: Option<&FlywheelHealthSnapshot>,
    opts: &CycleTimeAuditOptions,
) -> HealthReport {
    let mut metrics = Vec::new();
    let mut violations = Vec::new();
    let mut status = HealthStatus::Pass;
    let mut skipped: Vec<String> = Vec::new();

    let completed_n = sample.cycle_times_min.len();
    metrics.push(HealthMetric {
        id: "completed_tasks_count".to_string(),
        label: "Completed Tasks (Window)".to_string(),
        description: Some(format!(
            "Non-exempt tasks completed in the rolling {}h window (min sample guard: {}).",
            opts.window_hours, opts.min_task_samples
        )),
        value: completed_n as f64,
        unit: "tasks".to_string(),
        direction: MetricDirection::Up,
        baseline: None,
        target: None,
    });

    // 1. End-to-end task cycle time p50/p90 plus execution (`EFF-CYC-01`), promotion wait
    //    (`EFF-CYC-07`), queued, ready, and active p50 attribution.
    if completed_n >= opts.min_task_samples {
        if let (Some(p50), Some(p90)) = (
            percentile(&sample.cycle_times_min, 50.0),
            percentile(&sample.cycle_times_min, 90.0),
        ) {
            let queued_min = clamped_secs_to_min(&sample.queued_secs);
            let active_min = clamped_secs_to_min(&sample.active_secs);
            let ready_min = nonneg_secs_to_min(&sample.ready_to_done_secs);
            let exec_min = nonneg_secs_to_min(&sample.exec_to_submit_secs);
            let promote_min = nonneg_secs_to_min(&sample.promote_wait_secs);
            let queued_p50 = percentile(&queued_min, 50.0);
            let active_p50 = percentile(&active_min, 50.0);
            let ready_p50 = percentile(&ready_min, 50.0);
            let exec_p50 = (exec_min.len() >= opts.min_task_samples)
                .then(|| percentile(&exec_min, 50.0))
                .flatten();
            let promote_p50 = (promote_min.len() >= opts.min_task_samples)
                .then(|| percentile(&promote_min, 50.0))
                .flatten();

            let mut split_parts = Vec::new();
            if let Some(q) = queued_p50 {
                split_parts.push(format!("queued p50 {} min", fmt_num(q)));
            }
            if let Some(a) = active_p50 {
                split_parts.push(format!("active p50 {} min", fmt_num(a)));
            }
            if let Some(e) = exec_p50 {
                split_parts.push(format!("exec p50 {} min", fmt_num(e)));
            }
            if let Some(pr) = promote_p50 {
                split_parts.push(format!("promote p50 {} min", fmt_num(pr)));
            }
            let split_note = if split_parts.is_empty() {
                String::new()
            } else {
                format!(", {}", split_parts.join(", "))
            };
            let ctx = format!(
                "n={completed_n} completed tasks in {}h (p90 {} min{split_note})",
                opts.window_hours,
                fmt_num(p90)
            );
            if let Some(e_p50) = exec_p50 {
                let p50_trend = format_down_trend(prev, "cycle_time_p50_min", p50, "min");
                metrics.push(HealthMetric {
                    id: "cycle_time_p50_min".to_string(),
                    label: "Task Cycle Time p50".to_string(),
                    description: Some(format!(
                        "{ctx}; create -> done (informational while EFF-CYC-01 gates exec p50); target <= {} min; {p50_trend}.",
                        fmt_num(opts.p50_target_min),
                    )),
                    value: p50,
                    unit: "min".to_string(),
                    direction: MetricDirection::Down,
                    baseline: None,
                    target: Some(opts.p50_target_min),
                });

                let exec_ctx = format!(
                    "n={}/{completed_n} attributed completed tasks in {}h (first in_progress -> submitted; e2e p50 {} min)",
                    exec_min.len(),
                    opts.window_hours,
                    fmt_num(p50),
                );
                let ev = evaluate_upper_budget(&UpperBudgetCheck {
                    suite_id: CYCLE_TIME_HEALTH_SUITE_ID,
                    metric_id: "cycle_time_exec_p50_min",
                    label: "Task Execution Cycle Time p50",
                    unit: "min",
                    value: e_p50,
                    budget: UpperBudget {
                        target: opts.p50_target_min,
                        warn: opts.p50_warn_min,
                        fail: opts.p50_fail_min,
                    },
                    gate_id: RULE_CYCLE_TIME_P50,
                    fingerprint: "cycle-time:exec-p50",
                    path: "store.db:tasks",
                    context: &exec_ctx,
                    required_consecutive: opts.consecutive_breaches,
                    prev,
                    open_task_fps: &sample.open_task_fingerprints,
                });
                status = merge_status(status, ev.status);
                metrics.push(ev.metric);
                violations.extend(ev.violation);
            } else {
                let ev = evaluate_upper_budget(&UpperBudgetCheck {
                    suite_id: CYCLE_TIME_HEALTH_SUITE_ID,
                    metric_id: "cycle_time_p50_min",
                    label: "Task Cycle Time p50",
                    unit: "min",
                    value: p50,
                    budget: UpperBudget {
                        target: opts.p50_target_min,
                        warn: opts.p50_warn_min,
                        fail: opts.p50_fail_min,
                    },
                    gate_id: RULE_CYCLE_TIME_P50,
                    fingerprint: "cycle-time:p50",
                    path: "store.db:tasks",
                    context: &ctx,
                    required_consecutive: opts.consecutive_breaches,
                    prev,
                    open_task_fps: &sample.open_task_fingerprints,
                });
                status = merge_status(status, ev.status);
                metrics.push(ev.metric);
                violations.extend(ev.violation);
            }

            if let Some(pr_p50) = promote_p50 {
                let promote_ctx = format!(
                    "n={}/{completed_n} attributed completed tasks in {}h (submitted -> done)",
                    promote_min.len(),
                    opts.window_hours,
                );
                let ev = evaluate_upper_budget(&UpperBudgetCheck {
                    suite_id: CYCLE_TIME_HEALTH_SUITE_ID,
                    metric_id: "cycle_time_promote_p50_min",
                    label: "Task Promotion Wait p50",
                    unit: "min",
                    value: pr_p50,
                    budget: UpperBudget {
                        target: opts.promote_p50_target_min,
                        warn: opts.promote_p50_warn_min,
                        fail: opts.promote_p50_fail_min,
                    },
                    gate_id: RULE_PROMOTE_WAIT_P50,
                    fingerprint: "cycle-time:promote-p50",
                    path: "store.db:tasks",
                    context: &promote_ctx,
                    required_consecutive: opts.consecutive_breaches,
                    prev,
                    open_task_fps: &sample.open_task_fingerprints,
                });
                status = merge_status(status, ev.status);
                metrics.push(ev.metric);
                violations.extend(ev.violation);
            }

            let p90_trend = format_down_trend(prev, "cycle_time_p90_min", p90, "min");
            metrics.push(HealthMetric {
                id: "cycle_time_p90_min".to_string(),
                label: "Task Cycle Time p90".to_string(),
                description: Some(format!(
                    "n={completed_n} completed tasks in {}h (create -> done); target <= {} min; {p90_trend}.",
                    opts.window_hours,
                    fmt_num(opts.p90_target_min),
                )),
                value: p90,
                unit: "min".to_string(),
                direction: MetricDirection::Down,
                baseline: None,
                target: Some(opts.p90_target_min),
            });

            if let Some(q_p50) = queued_p50 {
                let q_trend = format_down_trend(prev, "cycle_time_queued_p50_min", q_p50, "min");
                metrics.push(HealthMetric {
                    id: "cycle_time_queued_p50_min".to_string(),
                    label: "Task Queued Time p50".to_string(),
                    description: Some(format!(
                        "n={}/{completed_n} attributed completed tasks in {}h (create -> first in_progress); {q_trend}.",
                        queued_min.len(),
                        opts.window_hours,
                    )),
                    value: q_p50,
                    unit: "min".to_string(),
                    direction: MetricDirection::Down,
                    baseline: None,
                    target: None,
                });
            }
            if let Some(r_p50) = ready_p50 {
                let r_trend = format_down_trend(prev, "cycle_time_ready_p50_min", r_p50, "min");
                metrics.push(HealthMetric {
                    id: "cycle_time_ready_p50_min".to_string(),
                    label: "Task Ready-to-Done Time p50".to_string(),
                    description: Some(format!(
                        "n={}/{completed_n} attributed completed tasks in {}h (ready -> done); {r_trend}.",
                        ready_min.len(),
                        opts.window_hours,
                    )),
                    value: r_p50,
                    unit: "min".to_string(),
                    direction: MetricDirection::Down,
                    baseline: None,
                    target: None,
                });
            }
            if let Some(a_p50) = active_p50 {
                let a_trend = format_down_trend(prev, "cycle_time_active_p50_min", a_p50, "min");
                metrics.push(HealthMetric {
                    id: "cycle_time_active_p50_min".to_string(),
                    label: "Task Active Time p50".to_string(),
                    description: Some(format!(
                        "n={}/{completed_n} attributed completed tasks in {}h (first in_progress -> done); {a_trend}.",
                        active_min.len(),
                        opts.window_hours,
                    )),
                    value: a_p50,
                    unit: "min".to_string(),
                    direction: MetricDirection::Down,
                    baseline: None,
                    target: None,
                });
            }
        }
    } else {
        skipped.push(format!(
            "cycle_time (n={completed_n} < min {})",
            opts.min_task_samples
        ));
    }

    // 2. Merge-train peel rate (peeled / submitted; 100% when wedged with 0 submitted).
    let peel_total = sample.peeled_count.saturating_add(sample.submitted_changes);
    if peel_total >= opts.min_submit_samples {
        let rate_pct = if sample.submitted_changes == 0 {
            100.0
        } else {
            (sample.peeled_count as f64 / sample.submitted_changes as f64) * 100.0
        };
        let trunc = if sample.events_truncated {
            ", event scan capped"
        } else {
            ""
        };
        let ctx = format!(
            "{} peeled ({} distinct tasks) / {} submitted in {}h{trunc}",
            sample.peeled_count,
            sample.peeled_distinct_tasks,
            sample.submitted_changes,
            opts.window_hours,
        );
        let ev = evaluate_upper_budget(&UpperBudgetCheck {
            suite_id: CYCLE_TIME_HEALTH_SUITE_ID,
            metric_id: "merge_train_peel_rate_pct",
            label: "Merge-Train Peel Rate",
            unit: "%",
            value: rate_pct,
            budget: UpperBudget {
                target: opts.peel_target_pct,
                warn: opts.peel_warn_pct,
                fail: opts.peel_fail_pct,
            },
            gate_id: RULE_PEEL_RATE,
            fingerprint: "cycle-time:peel-rate",
            path: "store.db:events",
            context: &ctx,
            required_consecutive: opts.consecutive_breaches,
            prev,
            open_task_fps: &sample.open_task_fingerprints,
        });
        status = merge_status(status, ev.status);
        metrics.push(ev.metric);
        violations.extend(ev.violation);
    } else {
        skipped.push(format!(
            "peel_rate (submitted={}, peeled={}, total={peel_total} < min {})",
            sample.submitted_changes, sample.peeled_count, opts.min_submit_samples
        ));
    }

    if let Some(batch_p90) = percentile(&sample.batch_verify_secs, 90.0) {
        let trend = format_down_trend(prev, "merge_train_verify_p90_secs", batch_p90, "s");
        metrics.push(HealthMetric {
            id: "merge_train_verify_p90_secs".to_string(),
            label: "Merge-Train Batch Verify p90".to_string(),
            description: Some(format!(
                "n={} submitted batches in {}h; {trend}.",
                sample.batch_verify_secs.len(),
                opts.window_hours,
            )),
            value: batch_p90,
            unit: "s".to_string(),
            direction: MetricDirection::Down,
            baseline: None,
            target: None,
        });
    }

    // 3. Cold re-dispatch ratio (fresh vs resumed re-dispatches).
    let total_redispatches = sample
        .fresh_redispatches
        .saturating_add(sample.resumed_redispatches);
    if total_redispatches >= opts.min_redispatch_samples {
        let ratio_pct = (sample.fresh_redispatches as f64 / total_redispatches as f64) * 100.0;
        let total_fresh = sample
            .initial_dispatches
            .saturating_add(sample.fresh_redispatches);
        let trunc = if sample.events_truncated {
            ", event scan capped"
        } else {
            ""
        };
        let ctx = format!(
            "{} fresh / {total_redispatches} re-dispatches ({} resumed; {total_fresh} total fresh incl. {} initial) in {}h{trunc}",
            sample.fresh_redispatches,
            sample.resumed_redispatches,
            sample.initial_dispatches,
            opts.window_hours,
        );
        let ev = evaluate_upper_budget(&UpperBudgetCheck {
            suite_id: CYCLE_TIME_HEALTH_SUITE_ID,
            metric_id: "cold_redispatch_ratio_pct",
            label: "Cold Re-Dispatch Ratio",
            unit: "%",
            value: ratio_pct,
            budget: UpperBudget {
                target: opts.cold_redispatch_target_pct,
                warn: opts.cold_redispatch_warn_pct,
                fail: opts.cold_redispatch_fail_pct,
            },
            gate_id: RULE_COLD_REDISPATCH,
            fingerprint: "cycle-time:cold-redispatch",
            path: "store.db:events",
            context: &ctx,
            required_consecutive: opts.consecutive_breaches,
            prev,
            open_task_fps: &sample.open_task_fingerprints,
        });
        status = merge_status(status, ev.status);
        metrics.push(ev.metric);
        violations.extend(ev.violation);
    } else {
        skipped.push(format!(
            "cold_redispatch (n={total_redispatches} < min {})",
            opts.min_redispatch_samples
        ));
    }

    // 4. Hung LLM turns (> hung_turn_secs).
    if sample.telemetry_has_timed_turns || !sample.hung_turns.is_empty() {
        let count = sample.hung_turns.len();
        let ctx = summarize_hung_turns(
            &sample.hung_turns,
            sample.hung_turns_capped,
            opts.hung_turn_secs,
            opts.window_hours,
        );
        let ev = evaluate_upper_budget(&UpperBudgetCheck {
            suite_id: CYCLE_TIME_HEALTH_SUITE_ID,
            metric_id: "hung_turns_count",
            label: "Hung LLM Turns",
            unit: "turns",
            value: count as f64,
            budget: UpperBudget {
                target: 0.0,
                warn: 0.0,
                fail: 0.0,
            },
            gate_id: RULE_HUNG_TURNS,
            fingerprint: "cycle-time:hung-turns",
            path: "telemetry.db:usage_events",
            context: &ctx,
            required_consecutive: opts.consecutive_breaches,
            prev,
            open_task_fps: &sample.open_task_fingerprints,
        });
        status = merge_status(status, ev.status);
        metrics.push(ev.metric);
        violations.extend(ev.violation);
    } else {
        let reason = sample
            .telemetry_note
            .as_deref()
            .unwrap_or("no timed usage_events in window");
        skipped.push(format!("hung_turns ({reason})"));
    }

    // 5. Verifier/shell wall share and doctor.sh / pre_push_audit.sh wall-clock p90.
    let span_note = sample
        .trace_span_hours
        .map(|h| format!(", sampled tail {:.1}h", h))
        .unwrap_or_default();
    let trace_note_suffix = sample
        .traces_note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("; {s}"))
        .unwrap_or_default();
    if sample.shell_calls >= opts.min_shell_samples && sample.shell_wall_ms > 0 {
        let share_pct = (sample.verifier_wall_ms as f64 / sample.shell_wall_ms as f64) * 100.0;
        let ctx = format!(
            "{} verifier/build calls ({:.1} min) of {} shell calls ({:.1} min){span_note}{trace_note_suffix}",
            sample.verifier_calls,
            sample.verifier_wall_ms as f64 / 60_000.0,
            sample.shell_calls,
            sample.shell_wall_ms as f64 / 60_000.0,
        );
        let ev = evaluate_upper_budget(&UpperBudgetCheck {
            suite_id: CYCLE_TIME_HEALTH_SUITE_ID,
            metric_id: "verifier_shell_wall_share_pct",
            label: "Verifier / Shell Wall Share",
            unit: "%",
            value: share_pct,
            budget: UpperBudget {
                target: opts.verifier_share_target_pct,
                warn: opts.verifier_share_warn_pct,
                fail: opts.verifier_share_fail_pct,
            },
            gate_id: RULE_VERIFIER_SHARE,
            fingerprint: "cycle-time:verifier-share",
            path: "traces.db:agent_traces",
            context: &ctx,
            required_consecutive: opts.consecutive_breaches,
            prev,
            open_task_fps: &sample.open_task_fingerprints,
        });
        status = merge_status(status, ev.status);
        metrics.push(ev.metric);
        violations.extend(ev.violation);
    } else if !sample.traces_available {
        let reason = sample
            .traces_note
            .as_deref()
            .unwrap_or("traces.db unavailable");
        skipped.push(format!("verifier_share ({reason})"));
    } else {
        skipped.push(format!(
            "verifier_share (shell_calls={} < min {}{trace_note_suffix})",
            sample.shell_calls, opts.min_shell_samples
        ));
    }

    let mut combined_verifiers =
        Vec::with_capacity(sample.doctor_secs.len() + sample.pre_push_audit_secs.len());
    combined_verifiers.extend_from_slice(&sample.doctor_secs);
    combined_verifiers.extend_from_slice(&sample.pre_push_audit_secs);
    let doc_p90 = percentile(&sample.doctor_secs, 90.0);
    let ppa_p90 = percentile(&sample.pre_push_audit_secs, 90.0);
    if let Some(v) = doc_p90 {
        let trend = format_down_trend(prev, "doctor_wall_p90_secs", v, "s");
        metrics.push(HealthMetric {
            id: "doctor_wall_p90_secs".to_string(),
            label: "doctor.sh Wall p90".to_string(),
            description: Some(format!(
                "n={} runs{span_note}{trace_note_suffix}; target <= {} s; {trend}.",
                sample.doctor_secs.len(),
                fmt_num(opts.verifier_p90_target_secs),
            )),
            value: v,
            unit: "s".to_string(),
            direction: MetricDirection::Down,
            baseline: None,
            target: Some(opts.verifier_p90_target_secs),
        });
    }
    if let Some(v) = ppa_p90 {
        let trend = format_down_trend(prev, "pre_push_audit_wall_p90_secs", v, "s");
        metrics.push(HealthMetric {
            id: "pre_push_audit_wall_p90_secs".to_string(),
            label: "pre_push_audit.sh Wall p90".to_string(),
            description: Some(format!(
                "n={} runs{span_note}{trace_note_suffix}; target <= {} s; {trend}.",
                sample.pre_push_audit_secs.len(),
                fmt_num(opts.verifier_p90_target_secs),
            )),
            value: v,
            unit: "s".to_string(),
            direction: MetricDirection::Down,
            baseline: None,
            target: Some(opts.verifier_p90_target_secs),
        });
    }
    if combined_verifiers.len() >= opts.min_verifier_samples {
        if let Some(p90) = percentile(&combined_verifiers, 90.0) {
            let ctx = format!(
                "n={} runs (doctor.sh n={}, pre_push_audit.sh n={}){span_note}{trace_note_suffix}",
                combined_verifiers.len(),
                sample.doctor_secs.len(),
                sample.pre_push_audit_secs.len(),
            );
            let ev = evaluate_upper_budget(&UpperBudgetCheck {
                suite_id: CYCLE_TIME_HEALTH_SUITE_ID,
                metric_id: "verifier_wall_p90_secs",
                label: "Verifier Wall p90",
                unit: "s",
                value: p90,
                budget: UpperBudget {
                    target: opts.verifier_p90_target_secs,
                    warn: opts.verifier_p90_warn_secs,
                    fail: opts.verifier_p90_fail_secs,
                },
                gate_id: RULE_VERIFIER_P90,
                fingerprint: "cycle-time:verifier-p90",
                path: "traces.db:agent_traces",
                context: &ctx,
                required_consecutive: opts.consecutive_breaches,
                prev,
                open_task_fps: &sample.open_task_fingerprints,
            });
            status = merge_status(status, ev.status);
            metrics.push(ev.metric);
            violations.extend(ev.violation);
        }
    } else if sample.traces_available {
        skipped.push(format!(
            "verifier_p90 (n={} < min {})",
            combined_verifiers.len(),
            opts.min_verifier_samples
        ));
    }

    if !skipped.is_empty() {
        violations.push(HealthViolation {
            fingerprint: "cycle-time:insufficient-data".to_string(),
            gate_id: RULE_CYCLE_TIME_INSUFFICIENT_DATA.to_string(),
            severity: HealthSeverity::Info,
            summary: format!(
                "insufficient_data: skipped {} check(s) without firing breach alerts",
                skipped.len()
            ),
            path: "store.db:tasks".to_string(),
            line: None,
            detail: skipped.join("; "),
        });
    }

    sort_violations(&mut violations);
    let description = if skipped.is_empty() {
        CYCLE_TIME_HEALTH_DESCRIPTION.to_string()
    } else {
        format!(
            "{CYCLE_TIME_HEALTH_DESCRIPTION} Skipped (insufficient_data): {}.",
            skipped.join(", ")
        )
    };

    HealthReport {
        schema_version: HEALTH_REPORT_SCHEMA_VERSION,
        suite_id: opts.suite_id.clone(),
        kind: CYCLE_TIME_HEALTH_KIND.to_string(),
        status,
        description: Some(description),
        revision: None,
        metrics,
        violations,
    }
}

fn summarize_hung_turns(
    turns: &[HungTurnRecord],
    capped: bool,
    threshold_secs: u64,
    window_hours: u64,
) -> String {
    if turns.is_empty() {
        return format!("0 turns > {threshold_secs}s in {window_hours}h");
    }
    let mut by_model: BTreeMap<&str, (usize, u64)> = BTreeMap::new();
    for t in turns {
        let key = if t.model.trim().is_empty() {
            "unknown"
        } else {
            t.model.trim()
        };
        let entry = by_model.entry(key).or_insert((0, 0));
        entry.0 += 1;
        entry.1 = entry.1.max(t.latency_ms);
    }
    let mut parts: Vec<String> = by_model
        .into_iter()
        .take(5)
        .map(|(m, (n, max_ms))| format!("{m}: {n} (max {:.1}s)", max_ms as f64 / 1000.0))
        .collect();
    if capped {
        parts.push(format!("capped at {MAX_HUNG_TURN_ROWS}"));
    }
    format!(
        "threshold > {threshold_secs}s in {window_hours}h [{}]",
        parts.join(", ")
    )
}

/// Bounded discovery and aggregation limits for remote-store `traces.db` sidecars.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemoteTraceScanLimits {
    pub max_files: usize,
    pub max_shell_rows: usize,
    pub max_scan_rows: usize,
    pub max_wall_time: Duration,
    pub max_agent_dirs: usize,
}

impl Default for RemoteTraceScanLimits {
    fn default() -> Self {
        Self {
            max_files: DEFAULT_MAX_REMOTE_TRACE_FILES,
            max_shell_rows: DEFAULT_MAX_REMOTE_TRACE_SHELL_ROWS,
            max_scan_rows: DEFAULT_MAX_REMOTE_TRACE_SCAN_ROWS,
            max_wall_time: DEFAULT_MAX_REMOTE_TRACE_WALL_TIME,
            max_agent_dirs: DEFAULT_MAX_REMOTE_AGENT_DIRS,
        }
    }
}

/// Optional overrides for remote-store `traces.db` sidecar discovery so callers and tests can
/// inject a state directory, fallback target URI, and scan limits without mutating process env.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default)]
pub struct RemoteTraceDiscovery<'a> {
    pub state_dir_override: Option<&'a Path>,
    pub remote_target_fallback: Option<&'a str>,
    pub limits: Option<RemoteTraceScanLimits>,
}

/// Evaluates the standing cycle-time health check against `store` (strictly read-only).
pub fn evaluate_cycle_time_health(
    store: &dyn StoreBackend,
    prev: Option<&FlywheelHealthSnapshot>,
    opts: &CycleTimeAuditOptions,
) -> Result<HealthReport, String> {
    let env_target = std::env::var(STORE_BACKEND_ENV_TARGET).ok();
    evaluate_cycle_time_health_with_remote_traces(
        store,
        prev,
        opts,
        RemoteTraceDiscovery {
            state_dir_override: None,
            remote_target_fallback: env_target.as_deref(),
            limits: None,
        },
    )
}

/// Internal/test entry point exposing explicit remote-store trace sidecar injection without
/// mutating process environment variables.
#[doc(hidden)]
pub fn evaluate_cycle_time_health_with_remote_traces(
    store: &dyn StoreBackend,
    prev: Option<&FlywheelHealthSnapshot>,
    opts: &CycleTimeAuditOptions,
    remote_traces: RemoteTraceDiscovery<'_>,
) -> Result<HealthReport, String> {
    let now_ms = opts.now_ms.unwrap_or_else(epoch_now_ms);
    let since_ms = window_start_ms(now_ms, opts.window_hours);
    let sample = collect_from_store_api(store, since_ms, now_ms, opts, remote_traces)?;
    Ok(evaluate_cycle_time_sample(&sample, prev, opts))
}

/// Evaluates the standing cycle-time health check against a local SQLite `store.db` path via
/// `store_host`'s isolated read-only Store opener (`SQLITE_OPEN_READ_ONLY`; reads any persisted
/// `flywheel_health_snapshot:<suite_id>` for trend/hysteresis without writing or touching any live
/// shared Store daemon socket) and `tape/*` JSON-RPC for sibling `traces.db`.
pub fn evaluate_cycle_time_sqlite_path(
    store_path: &Path,
    store_host: &dyn PluginStoreHost,
    opts: &CycleTimeAuditOptions,
) -> Result<HealthReport, String> {
    if !store_path.is_file() {
        return Err(format!("store database does not exist: {}", store_path.display()));
    }
    let target = StoreTarget::Sqlite(store_path.to_path_buf());
    let fallback_caller = Caller::raw("agent:plugin.flywheel");
    let route = TurnRouteRequest {
        label: "cycle_time_health",
        cfg_path: None,
        primary_target: Some(&target),
        primary_socket: None,
        cfg_store_id: None,
        preconfigured: false,
        fallback_caller: &fallback_caller,
    };
    let store = store_host
        .open_primary_read_only(DEFAULT_STORE_ALIAS, &target, &route)
        .map_err(|e| redact_uri_passwords_in_text(&e))?;
    let prev = load_prev_snapshot_store(store.as_ref(), &opts.suite_id);
    evaluate_cycle_time_health(store.as_ref(), prev.as_ref(), opts)
}

fn window_start_ms(now_ms: i64, window_hours: u64) -> i64 {
    let span = i64::try_from(window_hours.max(1).saturating_mul(3_600_000)).unwrap_or(i64::MAX);
    now_ms.saturating_sub(span)
}

fn load_prev_snapshot_store(
    store: &dyn StoreBackend,
    suite_id: &str,
) -> Option<FlywheelHealthSnapshot> {
    let id = health_snapshot_node_id(suite_id);
    store
        .node_get(&id)
        .ok()
        .flatten()
        .filter(|n| !n.deleted)
        .and_then(|n| serde_json::from_value(n.body).ok())
}

#[derive(Default)]
struct EventAccumulator {
    created_at: BTreeMap<String, i64>,
    /// Earliest observed `in_progress` event of any kind (including resumes/updates).
    first_in_progress_at: BTreeMap<String, i64>,
    /// Earliest observed initial start (`task.created` in `in_progress` or non-redispatch
    /// `task.dispatched`), safe to use even when `created_ms < since_ms`.
    first_initial_start_at: BTreeMap<String, i64>,
    done_at: BTreeMap<String, i64>,
    peeled_count: usize,
    peeled_tasks: BTreeSet<String>,
    submitted_changes: usize,
    batch_verify_secs: Vec<f64>,
    seen_dispatched_tasks: BTreeSet<String>,
    initial_dispatches: usize,
    fresh_redispatches: usize,
    resumed_redispatches: usize,
}

fn record_min_ts(map: &mut BTreeMap<String, i64>, tid: String, ts: i64) {
    if ts <= 0 {
        return;
    }
    map.entry(tid)
        .and_modify(|t| *t = (*t).min(ts))
        .or_insert(ts);
}

fn payload_status_is_in_progress(payload: &Value) -> bool {
    payload
        .get("status")
        .and_then(Value::as_str)
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("in_progress"))
}

fn clamped_secs_to_min(secs: &[f64]) -> Vec<f64> {
    secs.iter()
        .copied()
        .filter(|v| v.is_finite())
        .map(|v| round_3(v.max(0.0) / 60.0))
        .collect()
}

fn nonneg_secs_to_min(secs: &[f64]) -> Vec<f64> {
    secs.iter()
        .copied()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(|v| round_3(v / 60.0))
        .collect()
}

fn is_task_container(tags: &[String], body: &Value) -> bool {
    tags.iter()
        .any(|tag| tag.trim().eq_ignore_ascii_case("task:container"))
        || body.get("is_container").and_then(Value::as_bool) == Some(true)
        || body.get("rollup").is_some_and(|v| !v.is_null())
}

fn extract_task_first_in_progress_ms(body: &Value) -> Option<i64> {
    parse_pos_ts_ms(body.get("first_in_progress_at_ms"))
        .or_else(|| parse_pos_ts_ms(body.get("first_dispatched_at_ms")))
        .or_else(|| parse_pos_ts_ms(body.get("started_at_ms")))
        .or_else(|| parse_pos_ts_ms(body.get("in_progress_at_ms")))
}

impl EventAccumulator {
    fn ingest(&mut self, kind: &str, target: &str, payload: &Value, created_at: i64) {
        match kind {
            EVENT_TASK_CREATED => {
                if let Some(tid) = event_task_id(target, payload) {
                    if payload_status_is_in_progress(payload) {
                        record_min_ts(&mut self.first_initial_start_at, tid.clone(), created_at);
                        record_min_ts(&mut self.first_in_progress_at, tid.clone(), created_at);
                    }
                    self.created_at
                        .entry(tid)
                        .and_modify(|t| *t = (*t).min(created_at))
                        .or_insert(created_at);
                }
            }
            EVENT_TASK_UPDATED => {
                if payload_status_is_in_progress(payload) {
                    if let Some(tid) = event_task_id(target, payload) {
                        record_min_ts(&mut self.first_in_progress_at, tid, created_at);
                    }
                }
            }
            EVENT_TASK_DONE | EVENT_TASK_PROMOTED => {
                if let Some(tid) = event_task_id(target, payload) {
                    self.done_at
                        .entry(tid)
                        .and_modify(|t| *t = (*t).max(created_at))
                        .or_insert(created_at);
                }
            }
            EVENT_BATCH_PEELED => {
                self.peeled_count += 1;
                if let Some(tid) = payload
                    .get("task_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    self.peeled_tasks.insert(tid.to_string());
                }
            }
            EVENT_BATCH_SUBMITTED => {
                let n = payload
                    .get("submitted_changes")
                    .or_else(|| payload.get("submitted_cls"))
                    .and_then(Value::as_array)
                    .map(Vec::len)
                    .filter(|&len| len > 0)
                    .or_else(|| {
                        payload
                            .get("candidates")
                            .and_then(Value::as_u64)
                            .and_then(|v| usize::try_from(v).ok())
                            .filter(|&v| v > 0)
                    })
                    .unwrap_or(1);
                self.submitted_changes = self.submitted_changes.saturating_add(n);
                if let Some(ms) = payload.get("verify_ms").and_then(Value::as_u64) {
                    self.batch_verify_secs.push(ms as f64 / 1000.0);
                }
            }
            EVENT_TASK_DISPATCHED => {
                let round = payload.get("round").and_then(Value::as_u64);
                let attempt = payload.get("attempt").and_then(Value::as_u64);
                let resumed = payload
                    .get("resumed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let tid = event_task_id(target, payload);
                let seen_before = tid
                    .as_ref()
                    .is_some_and(|id| !self.seen_dispatched_tasks.insert(id.clone()));
                let is_redispatch = match (round, attempt) {
                    (Some(r), Some(a)) => r > 1 || a > 1 || resumed,
                    (Some(r), None) => r > 1 || resumed,
                    (None, Some(a)) => a > 1 || resumed,
                    (None, None) => seen_before || resumed,
                };
                if let Some(id) = tid {
                    if !is_redispatch && (round.is_some() || attempt.is_some()) {
                        record_min_ts(&mut self.first_initial_start_at, id.clone(), created_at);
                    }
                    record_min_ts(&mut self.first_in_progress_at, id, created_at);
                }
                if !is_redispatch {
                    self.initial_dispatches += 1;
                } else if resumed {
                    self.resumed_redispatches += 1;
                } else {
                    self.fresh_redispatches += 1;
                }
            }
            _ => {}
        }
    }
}

fn event_task_id(target: &str, payload: &Value) -> Option<String> {
    if let Some(tid) = payload
        .get("task_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(tid.to_string());
    }
    let clean = target.trim().strip_prefix("node:").unwrap_or(target.trim());
    (!clean.is_empty()).then(|| clean.to_string())
}

struct TaskRow {
    id: String,
    tags: Vec<String>,
    body: Value,
    updated_at: i64,
    status: String,
}

fn status_from_tags_and_body(tags: &[String], body: &Value) -> String {
    if let Some(st) = tags
        .iter()
        .find_map(|t| t.strip_prefix("status:"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return st.to_ascii_lowercase();
    }
    body.get("status")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default()
}

fn fold_tasks_into_sample(
    tasks: &[TaskRow],
    events: &EventAccumulator,
    since_ms: i64,
    now_ms: i64,
    sample: &mut CycleTimeSample,
) {
    for t in tasks {
        if !crate::coordination_health::is_terminal_task(&t.tags, &t.body) {
            record_open_task_fingerprints(&t.id, &t.tags, &t.body, &mut sample.open_task_fingerprints);
            continue;
        }
        if t.status != "done" {
            continue;
        }
        if extract_exempt_resolution(&t.tags, &t.body).is_some() {
            continue;
        }
        let Some(created_ms) = extract_task_created_ms(&t.body)
            .or_else(|| events.created_at.get(&t.id).copied())
        else {
            continue;
        };
        // Prefer explicit completion/promotion timestamps over `node.updated_at` so background
        // metadata consolidation does not skew historical cycle times into the current window.
        let done_ms = events
            .done_at
            .get(&t.id)
            .copied()
            .or_else(|| parse_pos_ts_ms(t.body.get("done_at_ms")))
            .or_else(|| parse_pos_ts_ms(t.body.get("completed_at_ms")))
            .or_else(|| parse_pos_ts_ms(t.body.get("promoted_at_ms")))
            .or_else(|| parse_pos_ts_ms(t.body.get("updated_at_ms")))
            .or_else(|| (t.updated_at > 0).then_some(t.updated_at));
        let Some(done_ms) = done_ms else {
            continue;
        };
        if done_ms < since_ms || done_ms > now_ms || done_ms < created_ms {
            continue;
        }
        sample
            .cycle_times_min
            .push(round_3((done_ms - created_ms) as f64 / 60_000.0));
        // For tasks created before `since_ms` without a persisted start timestamp, ignore
        // in-window resumes/updates so pre-window execution is never misattributed as queue wait.
        let event_start_ms = if created_ms >= since_ms {
            events.first_in_progress_at.get(&t.id).copied()
        } else {
            events.first_initial_start_at.get(&t.id).copied()
        };
        let body_start_ms = extract_task_first_in_progress_ms(&t.body);
        let raw_start_ms = [body_start_ms, event_start_ms].into_iter().flatten().min();
        if let Some(raw_start) = raw_start_ms {
            let started_ms = raw_start.clamp(created_ms, done_ms);
            sample
                .queued_secs
                .push(round_3((started_ms - created_ms) as f64 / 1000.0));
            sample
                .active_secs
                .push(round_3((done_ms - started_ms) as f64 / 1000.0));
            if let Some(raw_ready_ms) = parse_pos_ts_ms(t.body.get("ready_at_ms")) {
                let ready_ms = raw_ready_ms.clamp(created_ms, started_ms);
                sample
                    .ready_to_done_secs
                    .push(round_3((done_ms - ready_ms) as f64 / 1000.0));
            }
        }
        let is_unpromoted_container = is_task_container(&t.tags, &t.body)
            && parse_pos_ts_ms(t.body.get("promoted_at_ms")).is_none()
            && t.body.get("promotion_receipt").is_none_or(Value::is_null);
        if !is_unpromoted_container {
            if let Some(submitted_ms) = parse_pos_ts_ms(t.body.get("submitted_at_ms")) {
                if let Some(raw_start) = raw_start_ms {
                    let fip_ms = raw_start.max(created_ms);
                    if fip_ms <= submitted_ms && submitted_ms <= done_ms {
                        sample
                            .exec_to_submit_secs
                            .push(round_3((submitted_ms - fip_ms) as f64 / 1000.0));
                    }
                }
                if submitted_ms >= created_ms && submitted_ms <= done_ms {
                    sample
                        .promote_wait_secs
                        .push(round_3((done_ms - submitted_ms) as f64 / 1000.0));
                }
            }
        }
    }
}

fn is_shell_tool_name(name: &str) -> bool {
    matches!(name, "run_shell_command" | "shell" | "bash" | "safe_shell")
}

fn extract_shell_command(args_raw: Option<&str>) -> Option<String> {
    let raw = args_raw?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(val) = serde_json::from_str::<Value>(raw) {
        if let Some(cmd) = val
            .get("command")
            .or_else(|| val.get("cmd"))
            .and_then(Value::as_str)
        {
            return Some(cmd.to_string());
        }
    }
    // Truncated JSON string fallback (from `substr(..., 1, 2048)`).
    Some(raw.to_string())
}

fn is_verifier_command(cmd: &str, extra_patterns: &[String]) -> bool {
    DEFAULT_VERIFIER_PATTERNS.iter().any(|p| cmd.contains(p))
        || extra_patterns
            .iter()
            .any(|p| !p.is_empty() && cmd.contains(p.as_str()))
}

#[derive(Default)]
struct TraceAccumulator {
    calls: BTreeMap<String, String>,
    min_ts: Option<i64>,
    max_ts: Option<i64>,
    shell_calls: usize,
    shell_wall_ms: u64,
    verifier_calls: usize,
    verifier_wall_ms: u64,
    doctor_secs: Vec<f64>,
    pre_push_audit_secs: Vec<f64>,
}

impl TraceAccumulator {
    fn note_ts(&mut self, ts: i64) {
        self.min_ts = Some(self.min_ts.map_or(ts, |m| m.min(ts)));
        self.max_ts = Some(self.max_ts.map_or(ts, |m| m.max(ts)));
    }

    fn record_call(&mut self, call_id: &str, args_raw: Option<&str>, ts: i64) {
        self.note_ts(ts);
        if call_id.is_empty() {
            return;
        }
        if let Some(cmd) = extract_shell_command(args_raw) {
            self.calls.insert(call_id.to_string(), cmd);
        }
    }

    fn record_done(
        &mut self,
        call_id: &str,
        ms: u64,
        ts: i64,
        extra_patterns: &[String],
    ) {
        self.note_ts(ts);
        let Some(cmd) = self.calls.remove(call_id) else {
            return;
        };
        self.shell_calls += 1;
        self.shell_wall_ms = self.shell_wall_ms.saturating_add(ms);
        if is_verifier_command(&cmd, extra_patterns) {
            self.verifier_calls += 1;
            self.verifier_wall_ms = self.verifier_wall_ms.saturating_add(ms);
        }
        let secs = ms as f64 / 1000.0;
        if cmd.contains("doctor.sh") {
            self.doctor_secs.push(secs);
        }
        if cmd.contains("pre_push_audit.sh") {
            self.pre_push_audit_secs.push(secs);
        }
    }

    /// Ingests a `tool.call` or `tool.done` trace payload, returning `true` iff it belongs to a
    /// shell tool call (so non-shell tool traces do not consume bounded row budgets).
    fn ingest_payload(
        &mut self,
        kind: &str,
        payload: &Value,
        ts: i64,
        extra_patterns: &[String],
    ) -> bool {
        let Some(name) = payload.get("name").and_then(Value::as_str) else {
            return false;
        };
        if !is_shell_tool_name(name) {
            return false;
        }
        let Some(id) = payload.get("id").and_then(Value::as_str) else {
            return false;
        };
        match kind {
            "tool.call" => {
                let args_owned = match payload.get("args") {
                    Some(Value::String(s)) => Some(s.clone()),
                    Some(other) => Some(other.to_string()),
                    None => None,
                };
                self.record_call(id, args_owned.as_deref(), ts);
                true
            }
            "tool.done" => {
                if let Some(ms) = payload.get("ms").and_then(Value::as_u64) {
                    self.record_done(id, ms, ts, extra_patterns);
                }
                true
            }
            _ => false,
        }
    }

    fn merge(&mut self, other: TraceAccumulator) {
        // Deliberately drop `other.calls` so open call IDs never cross-pair across sidecar files.
        if let Some(lo) = other.min_ts {
            self.min_ts = Some(self.min_ts.map_or(lo, |m| m.min(lo)));
        }
        if let Some(hi) = other.max_ts {
            self.max_ts = Some(self.max_ts.map_or(hi, |m| m.max(hi)));
        }
        self.shell_calls = self.shell_calls.saturating_add(other.shell_calls);
        self.shell_wall_ms = self.shell_wall_ms.saturating_add(other.shell_wall_ms);
        self.verifier_calls = self.verifier_calls.saturating_add(other.verifier_calls);
        self.verifier_wall_ms = self.verifier_wall_ms.saturating_add(other.verifier_wall_ms);
        self.doctor_secs.extend(other.doctor_secs);
        self.pre_push_audit_secs.extend(other.pre_push_audit_secs);
    }

    fn apply(self, sample: &mut CycleTimeSample) {
        sample.shell_calls = self.shell_calls;
        sample.shell_wall_ms = self.shell_wall_ms;
        sample.verifier_calls = self.verifier_calls;
        sample.verifier_wall_ms = self.verifier_wall_ms;
        sample.doctor_secs = self.doctor_secs;
        sample.pre_push_audit_secs = self.pre_push_audit_secs;
        if let (Some(lo), Some(hi)) = (self.min_ts, self.max_ts) {
            if hi >= lo {
                sample.trace_span_hours = Some(round_3((hi - lo) as f64 / 3_600_000.0));
            }
        }
    }
}

fn apply_event_acc(acc: EventAccumulator, sample: &mut CycleTimeSample) {
    sample.peeled_count = acc.peeled_count;
    sample.peeled_distinct_tasks = acc.peeled_tasks.len();
    sample.submitted_changes = acc.submitted_changes;
    sample.batch_verify_secs = acc.batch_verify_secs;
    sample.initial_dispatches = acc.initial_dispatches;
    sample.fresh_redispatches = acc.fresh_redispatches;
    sample.resumed_redispatches = acc.resumed_redispatches;
}

fn collect_from_store_api(
    store: &dyn StoreBackend,
    since_ms: i64,
    now_ms: i64,
    opts: &CycleTimeAuditOptions,
    remote_traces: RemoteTraceDiscovery<'_>,
) -> Result<CycleTimeSample, String> {
    let mut sample = CycleTimeSample::default();
    let mut acc = EventAccumulator::default();

    let head = store.head_seq()?;
    if head > 0 {
        if let Some(first_ev) = store.events_since(0, Some(1))?.into_iter().next() {
            let floor_seq = first_ev.seq;
            let end_seq = match store.events_since(head.saturating_sub(1), Some(1))?.first() {
                Some(ev) if ev.created_at > now_ms => seek_store_event_seq(
                    store,
                    floor_seq,
                    head,
                    now_ms.saturating_add(1),
                )?
                .saturating_add(EVENT_SEEK_BACKOFF.saturating_mul(2))
                .min(head),
                _ => head,
            };
            let mut cursor = if first_ev.created_at >= since_ms {
                floor_seq.saturating_sub(1)
            } else {
                seek_store_event_seq(store, floor_seq, end_seq, since_ms)?
            };
            let any_of = vec![EventFilter {
                kinds: RELEVANT_EVENT_KINDS
                    .iter()
                    .map(|k| (*k).to_string())
                    .collect(),
                ..Default::default()
            }];
            let mk_query = |since_seq: u64, max_seq: u64, limit: usize| EventQuery {
                since_seq,
                max_seq: Some(max_seq),
                min_created_at: Some(since_ms),
                max_created_at: Some(now_ms),
                any_of: any_of.clone(),
                omit_payload_body: true,
                descending: false,
                limit: Some(limit),
            };
            let mut matched = 0usize;
            while matched < opts.max_store_event_scan && cursor < end_seq {
                let chunk_hi = cursor.saturating_add(STORE_EVENT_SEQ_CHUNK).min(end_seq);
                let lim = STORE_EVENT_PAGE_LIMIT.min(opts.max_store_event_scan - matched);
                let page = store.events_query(mk_query(cursor, chunk_hi, lim))?;
                let n = page.len();
                let mut last_seq = cursor;
                for ev in &page {
                    last_seq = last_seq.max(ev.seq);
                    if ev.created_at < since_ms || ev.created_at > now_ms {
                        continue;
                    }
                    acc.ingest(&ev.kind, &ev.target, &ev.payload, ev.created_at);
                }
                matched = matched.saturating_add(n);
                if n < lim {
                    cursor = chunk_hi;
                } else if last_seq > cursor {
                    cursor = last_seq;
                } else {
                    break;
                }
            }
            if matched >= opts.max_store_event_scan && cursor < end_seq {
                let mut probe_cursor = cursor;
                while probe_cursor < end_seq {
                    let chunk_hi = probe_cursor
                        .saturating_add(STORE_EVENT_SEQ_CHUNK)
                        .min(end_seq);
                    if !store
                        .events_query(mk_query(probe_cursor, chunk_hi, 1))?
                        .is_empty()
                    {
                        sample.events_truncated = true;
                        break;
                    }
                    probe_cursor = chunk_hi;
                }
            }
        }
    }

    let nodes = store.node_query(NodeQuery {
        owner: None,
        tags: vec!["task".to_string()],
        limit: Some(MAX_TASK_SCAN),
        ..Default::default()
    })?;
    let tasks: Vec<TaskRow> = nodes
        .into_iter()
        .filter(|n| !n.deleted)
        .map(|n| {
            let status = task_status(&n)
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_else(|| status_from_tags_and_body(&n.tags, &n.body));
            TaskRow {
                id: n.id,
                tags: n.tags,
                body: n.body,
                updated_at: n.updated_at,
                status,
            }
        })
        .collect();
    fold_tasks_into_sample(&tasks, &acc, since_ms, now_ms, &mut sample);
    apply_event_acc(acc, &mut sample);

    collect_telemetry_store(store, since_ms, now_ms, opts, &mut sample);
    collect_traces_store(store, since_ms, now_ms, opts, remote_traces, &mut sample);
    Ok(sample)
}

fn seek_store_event_seq(
    store: &dyn StoreBackend,
    floor_seq: u64,
    hi_seq: u64,
    target_ms: i64,
) -> Result<u64, String> {
    let min_cursor = floor_seq.saturating_sub(1);
    let mut lo = min_cursor;
    let mut hi = hi_seq;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let probe = store.events_since(mid, Some(1))?;
        let Some(ev) = probe.first() else {
            break;
        };
        if ev.created_at < target_ms {
            lo = ev.seq.max(mid + 1);
        } else {
            hi = mid;
        }
    }
    Ok(lo
        .min(hi_seq)
        .saturating_sub(EVENT_SEEK_BACKOFF)
        .max(min_cursor))
}

enum SiblingBackendRef<'a> {
    Primary(&'a dyn StoreBackend),
    Sibling(Arc<dyn StoreBackend>),
}

impl SiblingBackendRef<'_> {
    fn as_backend(&self) -> &dyn StoreBackend {
        match self {
            Self::Primary(b) => *b,
            Self::Sibling(b) => b.as_ref(),
        }
    }
}

fn open_existing_sibling<'a>(
    store: &'a dyn StoreBackend,
    filename: &str,
) -> Result<Option<SiblingBackendRef<'a>>, String> {
    if let Some(p) = store.path() {
        let raw = p.to_string_lossy();
        if !is_remote_store_target(&raw) {
            if p.file_name().and_then(|n| n.to_str()) == Some(filename) {
                return Ok(Some(SiblingBackendRef::Primary(store)));
            }
            if p.parent().is_some_and(|d| !d.join(filename).is_file()) {
                return Ok(None);
            }
        }
    }
    match store.open_sibling(filename) {
        Ok(sib) => Ok(sib.map(SiblingBackendRef::Sibling)),
        Err(e)
            if e.starts_with(impromptu_core::state::PERMISSION_DENIED_PREFIX)
                || (e.contains("sibling file")
                    && (e.contains("not permitted") || e.contains("requires capability"))) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

fn try_query_spec(
    store: &dyn StoreBackend,
    spec: &TableSpec,
    query: TableQuery,
) -> Result<Option<Vec<RowData>>, String> {
    let req = StoreRead::TableQuery {
        table: spec.name.clone(),
        query,
    };
    match store.try_read_table_spec(spec, req)? {
        Some(StoreReadResult::TableRows(rows)) => Ok(Some(rows)),
        Some(_) => Err(format!("unexpected result querying '{}'", spec.name)),
        None => Ok(None),
    }
}

fn usage_latency_spec() -> TableSpec {
    TableSpec::new(
        "usage_events",
        "event_id",
        vec![
            ColSpec::new("event_id", ColType::Text),
            ColSpec::new("ts_ms", ColType::Int),
            ColSpec::new("source_kind", ColType::Text),
            ColSpec::new("model", ColType::Text),
            ColSpec::nullable("latency_ms", ColType::Int),
        ],
    )
}

fn agent_traces_spec() -> TableSpec {
    TableSpec::new(
        "agent_traces",
        "seq",
        vec![
            ColSpec::new("seq", ColType::Int),
            ColSpec::new("kind", ColType::Text),
            ColSpec::new("payload", ColType::Text),
            ColSpec::new("created_at", ColType::Int),
        ],
    )
}

fn row_text(r: &RowData, col: &str) -> String {
    match r.columns.get(col) {
        Some(SqlVal::Text(s)) => s.clone(),
        _ => String::new(),
    }
}

fn row_i64(r: &RowData, col: &str) -> Option<i64> {
    match r.columns.get(col) {
        Some(SqlVal::Int(v)) => Some(*v),
        _ => None,
    }
}

fn collect_telemetry_store(
    store: &dyn StoreBackend,
    since_ms: i64,
    now_ms: i64,
    opts: &CycleTimeAuditOptions,
    sample: &mut CycleTimeSample,
) {
    let tel_ref = match open_existing_sibling(store, TELEMETRY_DB_FILENAME) {
        Ok(Some(s)) => s,
        Ok(None) if is_remote_backend_origin(store) => SiblingBackendRef::Primary(store),
        Ok(None) => {
            sample.telemetry_note = Some("telemetry.db not present".to_string());
            return;
        }
        Err(e) => {
            let safe = redact_uri_passwords_in_text(&e);
            sample.telemetry_note = Some(format!("telemetry.db unavailable: {safe}"));
            return;
        }
    };
    let tel = tel_ref.as_backend();
    let spec = usage_latency_spec();
    let probe_q = TableQuery::new()
        .filter(Filter::gte("ts_ms", since_ms))
        .filter(Filter::lte("ts_ms", now_ms))
        .filter(Filter {
            column: "latency_ms".to_string(),
            op: FilterOp::IsNotNull,
        })
        .limit(1);
    match try_query_spec(tel, &spec, probe_q) {
        Ok(Some(rows)) if !rows.is_empty() => sample.telemetry_has_timed_turns = true,
        Ok(Some(_)) => {
            sample.telemetry_note = Some("no timed usage_events in window".to_string());
            return;
        }
        Ok(None) => {
            sample.telemetry_note = Some("usage_events table absent".to_string());
            return;
        }
        Err(e) => {
            sample.telemetry_note = Some(format!("usage_events probe failed: {e}"));
            return;
        }
    }
    let threshold_ms =
        i64::try_from(opts.hung_turn_secs.saturating_mul(1_000)).unwrap_or(i64::MAX);
    let hung_q = TableQuery::new()
        .filter(Filter::gte("ts_ms", since_ms))
        .filter(Filter::lte("ts_ms", now_ms))
        .filter(Filter::gt("latency_ms", threshold_ms))
        .order_by(OrderBy::desc("ts_ms"))
        .limit(MAX_HUNG_TURN_ROWS + 1);
    match try_query_spec(tel, &spec, hung_q) {
        Ok(Some(rows)) => {
            for r in rows {
                if sample.hung_turns.len() >= MAX_HUNG_TURN_ROWS {
                    sample.hung_turns_capped = true;
                    break;
                }
                if let Some(latency_ms) = row_i64(&r, "latency_ms").and_then(|v| u64::try_from(v).ok())
                {
                    sample.hung_turns.push(HungTurnRecord {
                        model: row_text(&r, "model"),
                        source_kind: row_text(&r, "source_kind"),
                        latency_ms,
                    });
                }
            }
        }
        Ok(None) => {}
        Err(e) => {
            sample.telemetry_has_timed_turns = false;
            sample.telemetry_note = Some(format!("usage_events query failed: {e}"));
        }
    }
}

#[derive(Clone, Copy)]
struct TraceWindow<'a> {
    since_ms: i64,
    now_ms: i64,
    opts: &'a CycleTimeAuditOptions,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DiscoveredRemoteSidecars {
    /// Ordered fresh candidate `traces.db` paths: optional root sidecar first, then per-agent
    /// sidecars sorted newest-first by `max(mtime(db), mtime(wal))` (tie-broken by path).
    selected: Vec<PathBuf>,
    /// Total fresh (`>= since_ms`) matching-hash candidate sidecars before applying `max_files`.
    total_fresh: usize,
    /// Existing matching-hash sidecars skipped without opening because both DB and WAL are stale.
    stale_skipped: usize,
    /// `true` when `<state_dir>/agents` exceeded `max_agent_dirs`.
    agent_dirs_capped: bool,
}

fn is_non_symlink_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .is_ok_and(|m| !m.file_type().is_symlink() && m.file_type().is_dir())
}

fn non_symlink_file_meta(path: &Path) -> Option<std::fs::Metadata> {
    let m = std::fs::symlink_metadata(path).ok()?;
    (!m.file_type().is_symlink() && m.file_type().is_file()).then_some(m)
}

fn metadata_mtime_ms(meta: &std::fs::Metadata) -> Option<i64> {
    let dur = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(dur.as_millis()).ok()
}

fn wal_path_for(db_path: &Path) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push("-wal");
    PathBuf::from(os)
}

fn sidecar_freshness_ms(db_path: &Path, db_meta: &std::fs::Metadata) -> Option<i64> {
    let db_ms = metadata_mtime_ms(db_meta);
    let wal_ms =
        non_symlink_file_meta(&wal_path_for(db_path)).and_then(|m| metadata_mtime_ms(&m));
    match (db_ms, wal_ms) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => None,
    }
}

fn discover_remote_trace_sidecars(
    remote_target: &str,
    state_dir_override: Option<&Path>,
    since_ms: i64,
    limits: RemoteTraceScanLimits,
) -> Option<DiscoveredRemoteSidecars> {
    let trimmed = remote_target.trim();
    if !is_remote_origin_target(trimmed) {
        return None;
    }
    let resolved =
        resolve_store_sidecar_path(Path::new(trimmed), TRACES_DB_FILENAME);
    let hash_dir = resolved.parent()?;
    let hash = hash_dir.file_name()?.to_str()?;
    if hash.is_empty() {
        return None;
    }
    let resolved_rs = hash_dir.parent()?;
    if resolved_rs.file_name() != Some(OsStr::new("remote-stores")) {
        return None;
    }
    let default_state_dir = resolved_rs.parent()?;
    let state_dir = state_dir_override.unwrap_or(default_state_dir);

    let mut stale_skipped = 0usize;
    let mut root_candidate: Option<PathBuf> = None;
    let root_rs = state_dir.join("remote-stores");
    let root_hash_dir = root_rs.join(hash);
    if is_non_symlink_dir(&root_rs) && is_non_symlink_dir(&root_hash_dir) {
        let root_db = root_hash_dir.join(TRACES_DB_FILENAME);
        if let Some(meta) = non_symlink_file_meta(&root_db) {
            if sidecar_freshness_ms(&root_db, &meta).is_some_and(|ms| ms >= since_ms) {
                root_candidate = Some(root_db);
            } else {
                stale_skipped = stale_skipped.saturating_add(1);
            }
        }
    }

    let mut agent_candidates: Vec<(i64, PathBuf)> = Vec::new();
    let mut agent_dirs_capped = false;
    let agents_dir = state_dir.join("agents");
    if is_non_symlink_dir(&agents_dir) {
        if let Ok(entries) = std::fs::read_dir(&agents_dir) {
            let mut scanned_dirs = 0usize;
            for entry_res in entries {
                if scanned_dirs >= limits.max_agent_dirs {
                    agent_dirs_capped = true;
                    break;
                }
                scanned_dirs = scanned_dirs.saturating_add(1);
                let Ok(entry) = entry_res else {
                    continue;
                };
                let agent_dir = entry.path();
                if !is_non_symlink_dir(&agent_dir) {
                    continue;
                }
                let imp_dir = agent_dir.join("impromptu");
                let agent_rs = imp_dir.join("remote-stores");
                let agent_hash_dir = agent_rs.join(hash);
                if !is_non_symlink_dir(&imp_dir)
                    || !is_non_symlink_dir(&agent_rs)
                    || !is_non_symlink_dir(&agent_hash_dir)
                {
                    continue;
                }
                let agent_db = agent_hash_dir.join(TRACES_DB_FILENAME);
                let Some(meta) = non_symlink_file_meta(&agent_db) else {
                    continue;
                };
                if let Some(ms) =
                    sidecar_freshness_ms(&agent_db, &meta).filter(|&ms| ms >= since_ms)
                {
                    agent_candidates.push((ms, agent_db));
                } else {
                    stale_skipped = stale_skipped.saturating_add(1);
                }
            }
        }
    }

    agent_candidates.sort_by(|(a_ms, a_path), (b_ms, b_path)| {
        b_ms.cmp(a_ms).then_with(|| a_path.cmp(b_path))
    });

    let total_fresh = usize::from(root_candidate.is_some()) + agent_candidates.len();
    let mut selected = Vec::with_capacity(total_fresh.min(limits.max_files));
    if limits.max_files > 0 {
        if let Some(root) = root_candidate {
            selected.push(root);
        }
        for (_, path) in agent_candidates {
            if selected.len() >= limits.max_files {
                break;
            }
            selected.push(path);
        }
    }

    Some(DiscoveredRemoteSidecars {
        selected,
        total_fresh,
        stale_skipped,
        agent_dirs_capped,
    })
}

fn collect_traces_store(
    store: &dyn StoreBackend,
    since_ms: i64,
    now_ms: i64,
    opts: &CycleTimeAuditOptions,
    remote_traces: RemoteTraceDiscovery<'_>,
    sample: &mut CycleTimeSample,
) {
    let win = TraceWindow {
        since_ms,
        now_ms,
        opts,
    };
    let effective_multi_user = std::cell::OnceCell::new();
    let is_multi_user = || {
        effective_multi_user
            .get_or_init(|| is_effective_multi_user_backend(store))
            .as_ref()
            .copied()
    };
    if let Some(store_path) = store.path() {
        let is_remote = is_remote_store_target(&store_path.to_string_lossy());
        // Keep local multi-user stores routed through `open_existing_sibling` so Store-layer
        // sibling-DB authorization continues to mediate access.
        if !is_remote && !is_multi_user().unwrap_or(true) {
            let sidecar = resolve_store_sidecar_path(store_path, TRACES_DB_FILENAME);
            if non_symlink_file_meta(&sidecar).is_none() {
                sample.traces_note = Some("traces.db not present".to_string());
                return;
            }
            collect_traces_via_tape_rpc(&sidecar, win, sample);
            return;
        }
    }
    let traces_ref = match open_existing_sibling(store, TRACES_DB_FILENAME) {
        Ok(Some(s)) => s,
        Ok(None) => {
            match is_multi_user() {
                Ok(false) => {
                    let remote_target: Option<String> = match store.path() {
                        Some(p) => {
                            let raw = p.to_string_lossy();
                            is_remote_origin_target(&raw).then(|| raw.into_owned())
                        }
                        None if store.is_distributed() => remote_traces
                            .remote_target_fallback
                            .map(str::trim)
                            .filter(|t| is_remote_origin_target(t))
                            .map(str::to_string),
                        None => None,
                    };
                    if let Some(target) = remote_target {
                        let limits = remote_traces.limits.unwrap_or_default();
                        if let Some(discovered) = discover_remote_trace_sidecars(
                            &target,
                            remote_traces.state_dir_override,
                            since_ms,
                            limits,
                        ) {
                            collect_remote_traces_via_tape_rpc(&discovered, win, limits, sample);
                            return;
                        }
                    }
                    sample.traces_note = Some("traces.db not present".to_string());
                }
                Ok(true) if is_remote_backend_origin(store) => {
                    sample.traces_note =
                        Some("traces.db sidecar scan disabled (multi-user store)".to_string());
                }
                Err(_) if is_remote_backend_origin(store) => {
                    sample.traces_note =
                        Some("traces.db sidecar scan disabled (tenancy check failed)".to_string());
                }
                _ => {
                    sample.traces_note = Some("traces.db not present".to_string());
                }
            }
            return;
        }
        Err(e) => {
            let safe = redact_uri_passwords_in_text(&e);
            sample.traces_note = Some(format!("traces.db unavailable: {safe}"));
            return;
        }
    };
    let traces = traces_ref.as_backend();
    let spec = agent_traces_spec();
    let head_q = TableQuery::new().order_by(OrderBy::desc("seq")).limit(1);
    let max_seq = match try_query_spec(traces, &spec, head_q) {
        Ok(Some(rows)) => {
            sample.traces_available = true;
            match rows.first().and_then(|r| row_i64(r, "seq")) {
                Some(s) => s,
                None => return,
            }
        }
        Ok(None) => {
            sample.traces_note = Some("agent_traces table absent".to_string());
            return;
        }
        Err(e) => {
            sample.traces_note = Some(format!("agent_traces probe failed: {e}"));
            return;
        }
    };
    let win = i64::try_from(opts.max_trace_seq_window).unwrap_or(i64::MAX);
    let mut cursor = max_seq.saturating_sub(win).max(0);
    let mut read_rows = 0usize;
    let mut acc = TraceAccumulator::default();
    while read_rows < MAX_STORE_TRACE_ROWS {
        let lim = STORE_TRACE_PAGE_LIMIT.min(MAX_STORE_TRACE_ROWS - read_rows);
        let q = TableQuery::new()
            .filter(Filter::gt("seq", cursor))
            .filter(Filter {
                column: "kind".to_string(),
                op: FilterOp::In(vec![
                    SqlVal::Text("tool.call".to_string()),
                    SqlVal::Text("tool.done".to_string()),
                ]),
            })
            .filter(Filter::gte("created_at", since_ms))
            .filter(Filter::lte("created_at", now_ms))
            .order_by(OrderBy::asc("seq"))
            .limit(lim);
        let Ok(Some(page)) = try_query_spec(traces, &spec, q) else {
            break;
        };
        if page.is_empty() {
            break;
        }
        let n = page.len();
        read_rows += n;
        for r in &page {
            if let Some(seq) = row_i64(r, "seq") {
                cursor = cursor.max(seq);
            }
            let Some(ts) = row_i64(r, "created_at") else {
                continue;
            };
            let kind = row_text(r, "kind");
            let payload_raw = row_text(r, "payload");
            if let Ok(payload) = serde_json::from_str::<Value>(&payload_raw) {
                let _ = acc.ingest_payload(&kind, &payload, ts, &opts.extra_verifier_patterns);
            }
        }
        if n < lim {
            break;
        }
    }
    acc.apply(sample);
}

#[derive(Deserialize)]
struct TapeLatestSeqWire {
    #[serde(default)]
    seq: i64,
}

#[derive(Deserialize)]
struct TapeSinceSeqWire {
    #[serde(default)]
    entries: Vec<TapeTraceEntryWire>,
}

#[derive(Deserialize)]
struct TapeTraceEntryWire {
    seq: i64,
    kind: String,
    #[serde(default)]
    payload: Value,
    created_at: i64,
}

fn rpc_timeout_within(deadline: Instant) -> Option<Duration> {
    let rem = deadline.checked_duration_since(Instant::now())?;
    if rem.is_zero() {
        return None;
    }
    Some(TAPE_RPC_TIMEOUT.min(rem))
}

/// Binary-seeks the first trace seq with `created_at >= since_ms` in `(floor_seq, latest_seq]`
/// using single-row `tape/since_seq` probes so rolling windows skip older trace tails cheaply.
async fn seek_tape_trace_seq(
    peer: &RpcPeer,
    traces_path_arg: &str,
    floor_seq: i64,
    latest_seq: i64,
    since_ms: i64,
    deadline: Instant,
) -> Result<Option<i64>, String> {
    let fetch_one = |after: i64| async move {
        let Some(timeout) = rpc_timeout_within(deadline) else {
            return Ok::<Option<Option<(i64, i64)>>, String>(None);
        };
        let raw = peer
            .call(
                METHOD_TAPE_SINCE_SEQ,
                json!({
                    "store_path": traces_path_arg,
                    "since_seq": after,
                    "limit": 1,
                }),
                Some(timeout),
                None,
            )
            .await
            .map_err(|e| format!("{METHOD_TAPE_SINCE_SEQ} failed: {e}"))?;
        let page: TapeSinceSeqWire = serde_json::from_value(raw)
            .map_err(|e| format!("decode {METHOD_TAPE_SINCE_SEQ}: {e}"))?;
        Ok(Some(page.entries.first().map(|e| (e.seq, e.created_at))))
    };
    let Some(first_opt) = fetch_one(floor_seq).await? else {
        return Ok(None);
    };
    let Some((first_seq, first_ts)) = first_opt else {
        return Ok(Some(latest_seq));
    };
    if first_ts >= since_ms {
        return Ok(Some(floor_seq));
    }
    let mut lo = first_seq.max(floor_seq);
    let mut hi = latest_seq;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let Some(probe_opt) = fetch_one(mid).await? else {
            return Ok(None);
        };
        let Some((seq, ts)) = probe_opt else {
            break;
        };
        if ts < since_ms {
            lo = seq.max(mid + 1);
        } else {
            hi = mid;
        }
    }
    Ok(Some(
        lo.saturating_sub(EVENT_SEEK_BACKOFF as i64).max(floor_seq),
    ))
}

#[derive(Default)]
struct TapeRpcBatchOutcome {
    acc: TraceAccumulator,
    readable_files: usize,
    failed_files: usize,
    missing_table_files: usize,
    first_error: Option<String>,
    capped_shell_rows: bool,
    capped_scan_rows: bool,
    capped_time: bool,
}

struct SingleFileQueryOutcome {
    acc: TraceAccumulator,
    scanned: usize,
    matched_shell: usize,
    capped_shell_rows: bool,
    capped_scan_rows: bool,
    capped_time: bool,
}

async fn query_single_trace_file_on_peer(
    peer: &RpcPeer,
    traces_path: &Path,
    win: TraceWindow<'_>,
    rem_shell: usize,
    rem_scan: usize,
    deadline: Instant,
) -> Result<SingleFileQueryOutcome, String> {
    // `tape/*` accepts a direct local `traces.db` path (`TraceDb::open_readonly`), avoiding any
    // remote store URI handling for hashed remote-store sidecars.
    let store_path_arg = traces_path.to_string_lossy().into_owned();
    let Some(latest_timeout) = rpc_timeout_within(deadline) else {
        return Ok(SingleFileQueryOutcome {
            acc: TraceAccumulator::default(),
            scanned: 0,
            matched_shell: 0,
            capped_shell_rows: false,
            capped_scan_rows: false,
            capped_time: true,
        });
    };
    let latest_raw = peer
        .call(
            METHOD_TAPE_LATEST_SEQ,
            json!({ "store_path": store_path_arg }),
            Some(latest_timeout),
            None,
        )
        .await
        .map_err(|e| format!("{METHOD_TAPE_LATEST_SEQ} failed: {e}"))?;
    let latest: TapeLatestSeqWire = serde_json::from_value(latest_raw)
        .map_err(|e| format!("decode {METHOD_TAPE_LATEST_SEQ}: {e}"))?;

    let mut acc = TraceAccumulator::default();
    if latest.seq <= 0 {
        return Ok(SingleFileQueryOutcome {
            acc,
            scanned: 0,
            matched_shell: 0,
            capped_shell_rows: false,
            capped_scan_rows: false,
            capped_time: false,
        });
    }
    let seq_win = i64::try_from(win.opts.max_trace_seq_window).unwrap_or(i64::MAX);
    let floor_seq = latest.seq.saturating_sub(seq_win).max(0);
    let single_page_span = i64::try_from(TAPE_RPC_PAGE_LIMIT.min(rem_scan)).unwrap_or(i64::MAX);
    let mut cursor = if latest.seq.saturating_sub(floor_seq) <= single_page_span {
        // Small ephemeral agent sidecars fit in one page, skipping extra binary-seek RPCs.
        floor_seq
    } else {
        let Some(sought) = seek_tape_trace_seq(
            peer,
            &store_path_arg,
            floor_seq,
            latest.seq,
            win.since_ms,
            deadline,
        )
        .await?
        else {
            return Ok(SingleFileQueryOutcome {
                acc,
                scanned: 0,
                matched_shell: 0,
                capped_shell_rows: false,
                capped_scan_rows: false,
                capped_time: true,
            });
        };
        sought
    };
    let per_file_scan_cap = usize::try_from(win.opts.max_trace_seq_window).unwrap_or(usize::MAX);
    let max_scan = per_file_scan_cap.min(rem_scan);
    let mut scanned = 0usize;
    let mut matched_shell = 0usize;
    let mut capped_shell_rows = false;
    let mut capped_scan_rows = false;
    let mut capped_time = false;

    while cursor < latest.seq {
        if scanned >= max_scan {
            if scanned >= rem_scan {
                capped_scan_rows = true;
            }
            break;
        }
        let Some(page_timeout) = rpc_timeout_within(deadline) else {
            capped_time = true;
            break;
        };
        let lim = TAPE_RPC_PAGE_LIMIT.min(max_scan - scanned);
        let page_raw = peer
            .call(
                METHOD_TAPE_SINCE_SEQ,
                json!({
                    "store_path": store_path_arg,
                    "since_seq": cursor,
                    "limit": lim,
                }),
                Some(page_timeout),
                None,
            )
            .await
            .map_err(|e| format!("{METHOD_TAPE_SINCE_SEQ} failed: {e}"))?;
        let page: TapeSinceSeqWire = serde_json::from_value(page_raw)
            .map_err(|e| format!("decode {METHOD_TAPE_SINCE_SEQ}: {e}"))?;
        if page.entries.is_empty() {
            break;
        }
        let page_len = page.entries.len();
        scanned = scanned.saturating_add(page_len);
        let prev_cursor = cursor;
        for entry in &page.entries {
            cursor = cursor.max(entry.seq);
            if entry.created_at < win.since_ms || entry.created_at > win.now_ms {
                continue;
            }
            if !matches!(entry.kind.as_str(), "tool.call" | "tool.done") {
                continue;
            }
            let is_shell = entry
                .payload
                .get("name")
                .and_then(Value::as_str)
                .is_some_and(is_shell_tool_name)
                && entry.payload.get("id").and_then(Value::as_str).is_some();
            if !is_shell {
                continue;
            }
            if matched_shell >= rem_shell {
                capped_shell_rows = true;
                break;
            }
            if acc.ingest_payload(
                &entry.kind,
                &entry.payload,
                entry.created_at,
                &win.opts.extra_verifier_patterns,
            ) {
                matched_shell = matched_shell.saturating_add(1);
            }
        }
        if capped_shell_rows || page_len < lim || cursor <= prev_cursor {
            break;
        }
    }

    Ok(SingleFileQueryOutcome {
        acc,
        scanned,
        matched_shell,
        capped_shell_rows,
        capped_scan_rows,
        capped_time,
    })
}

async fn query_traces_batch_tape_rpc_async(
    files: &[PathBuf],
    win: TraceWindow<'_>,
    limits: RemoteTraceScanLimits,
) -> Result<TapeRpcBatchOutcome, String> {
    if files.is_empty() {
        return Ok(TapeRpcBatchOutcome::default());
    }
    let deadline = Instant::now() + limits.max_wall_time;
    let Some(hello_timeout) = rpc_timeout_within(deadline) else {
        return Ok(TapeRpcBatchOutcome {
            capped_time: true,
            ..TapeRpcBatchOutcome::default()
        });
    };

    let (peer, guard) = connect_sibling_plugin_rpc(
        TAPE_PLUGIN_NAME,
        TAPE_BIN_NAME,
        "flywheel-cycle-time",
        &[],
    )
    .await?;
    let run_res: Result<TapeRpcBatchOutcome, String> = async {
        // Explicitly disable the `tape` recording group on `plugin/hello` so read-only queries
        // never create, truncate, load, or fork trajectory `.jsonl` files (nor open a read-write
        // `TrajectoryRecorder` on `traces.db`).
        peer.call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": CORE_PLUGIN_RPC_VERSION,
                "agent_id": "flywheel-cycle-time",
                "config": {},
                "group_configs": {
                    "tape": { "enabled": false, "config": {} }
                },
            }),
            Some(hello_timeout),
            None,
        )
        .await
        .map_err(|e| format!("tape hello failed: {e}"))?;

        let mut out = TapeRpcBatchOutcome::default();
        let mut total_scanned = 0usize;
        let mut total_matched_shell = 0usize;

        for traces_path in files {
            if rpc_timeout_within(deadline).is_none() {
                out.capped_time = true;
                break;
            }
            if total_matched_shell >= limits.max_shell_rows {
                out.capped_shell_rows = true;
                break;
            }
            if total_scanned >= limits.max_scan_rows {
                out.capped_scan_rows = true;
                break;
            }
            let rem_shell = limits.max_shell_rows.saturating_sub(total_matched_shell);
            let rem_scan = limits.max_scan_rows.saturating_sub(total_scanned);
            match query_single_trace_file_on_peer(
                &peer,
                traces_path,
                win,
                rem_shell,
                rem_scan,
                deadline,
            )
            .await
            {
                Ok(file_out) => {
                    if file_out.capped_time && file_out.scanned == 0 && file_out.matched_shell == 0
                    {
                        out.capped_time = true;
                        break;
                    }
                    out.acc.merge(file_out.acc);
                    out.readable_files = out.readable_files.saturating_add(1);
                    total_scanned = total_scanned.saturating_add(file_out.scanned);
                    total_matched_shell =
                        total_matched_shell.saturating_add(file_out.matched_shell);
                    if file_out.capped_time {
                        out.capped_time = true;
                        break;
                    }
                    if file_out.capped_shell_rows {
                        out.capped_shell_rows = true;
                        break;
                    }
                    if file_out.capped_scan_rows {
                        out.capped_scan_rows = true;
                        break;
                    }
                }
                Err(e) => {
                    if rpc_timeout_within(deadline).is_none() {
                        out.capped_time = true;
                        break;
                    }
                    out.failed_files = out.failed_files.saturating_add(1);
                    if e.contains("no such table: agent_traces") {
                        out.missing_table_files = out.missing_table_files.saturating_add(1);
                    }
                    if out.first_error.is_none() {
                        out.first_error = Some(redact_uri_passwords_in_text(&e));
                    }
                }
            }
        }
        Ok(out)
    }
    .await;

    shutdown_sibling_plugin_rpc(peer, guard, TAPE_SHUTDOWN_TIMEOUT).await;
    run_res
}

fn run_tape_rpc_batch(
    files: &[PathBuf],
    win: TraceWindow<'_>,
    limits: RemoteTraceScanLimits,
) -> Result<TapeRpcBatchOutcome, String> {
    let run = || -> Result<TapeRpcBatchOutcome, String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("build tape RPC runtime: {e}"))?;
        rt.block_on(query_traces_batch_tape_rpc_async(files, win, limits))
    };
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|s| {
            s.spawn(run)
                .join()
                .map_err(|_| "tape RPC worker thread panicked".to_string())?
        })
    } else {
        run()
    }
}

fn format_remote_traces_note(
    discovered: &DiscoveredRemoteSidecars,
    out: &TapeRpcBatchOutcome,
    limits: RemoteTraceScanLimits,
) -> Option<String> {
    let mut parts = Vec::new();
    let files_capped = discovered.selected.len() < discovered.total_fresh;
    let scanned_files = out.readable_files.saturating_add(out.failed_files);
    if out.capped_time {
        parts.push(format!(
            "capped by wall-time budget ({scanned_files}/{} recent sidecars)",
            discovered.total_fresh
        ));
    } else if out.capped_shell_rows {
        parts.push(format!(
            "capped at {} shell trace rows ({scanned_files}/{} recent sidecars)",
            limits.max_shell_rows, discovered.total_fresh
        ));
    } else if out.capped_scan_rows {
        parts.push(format!(
            "capped at {} scanned trace rows ({scanned_files}/{} recent sidecars)",
            limits.max_scan_rows, discovered.total_fresh
        ));
    } else if files_capped {
        parts.push(format!(
            "capped at {}/{} recent sidecars",
            discovered.selected.len(),
            discovered.total_fresh
        ));
    }
    if discovered.agent_dirs_capped {
        parts.push(format!("agent dir scan capped at {}", limits.max_agent_dirs));
    }
    if out.failed_files > 0 && out.readable_files > 0 {
        parts.push(format!("{} unreadable sidecar(s) skipped", out.failed_files));
    }
    (!parts.is_empty()).then(|| parts.join(", "))
}

fn collect_remote_traces_via_tape_rpc(
    discovered: &DiscoveredRemoteSidecars,
    win: TraceWindow<'_>,
    limits: RemoteTraceScanLimits,
    sample: &mut CycleTimeSample,
) {
    if discovered.total_fresh == 0 {
        sample.traces_note = Some(if discovered.stale_skipped > 0 {
            format!(
                "no recent traces.db sidecars in window ({} stale skipped)",
                discovered.stale_skipped
            )
        } else {
            "traces.db not present".to_string()
        });
        return;
    }
    if discovered.selected.is_empty() {
        sample.traces_note = Some(format!(
            "capped at 0/{} recent sidecars",
            discovered.total_fresh
        ));
        return;
    }
    match run_tape_rpc_batch(&discovered.selected, win, limits) {
        Ok(out) if out.readable_files > 0 => {
            sample.traces_available = true;
            let note = format_remote_traces_note(discovered, &out, limits);
            out.acc.apply(sample);
            sample.traces_note = note;
        }
        Ok(out) => {
            if out.capped_time {
                sample.traces_note = format_remote_traces_note(discovered, &out, limits);
            } else if out.failed_files > 0 && out.missing_table_files == out.failed_files {
                sample.traces_note = Some("agent_traces table absent".to_string());
            } else if let Some(err) = out.first_error {
                sample.traces_note = Some(format!("traces.db unavailable: {err}"));
            } else {
                sample.traces_note = Some("traces.db not present".to_string());
            }
        }
        Err(e) => {
            let safe = redact_uri_passwords_in_text(&e);
            sample.traces_note = Some(format!("traces.db unavailable: {safe}"));
        }
    }
}

fn collect_traces_via_tape_rpc(
    traces_path: &Path,
    win: TraceWindow<'_>,
    sample: &mut CycleTimeSample,
) {
    let limits = RemoteTraceScanLimits {
        max_files: 1,
        max_shell_rows: MAX_STORE_TRACE_ROWS,
        max_scan_rows: usize::try_from(win.opts.max_trace_seq_window).unwrap_or(usize::MAX),
        max_wall_time: DEFAULT_MAX_REMOTE_TRACE_WALL_TIME,
        max_agent_dirs: 0,
    };
    let files = [traces_path.to_path_buf()];
    match run_tape_rpc_batch(&files, win, limits) {
        Ok(out) if out.readable_files > 0 => {
            sample.traces_available = true;
            out.acc.apply(sample);
        }
        Ok(out) if out.failed_files > 0 && out.missing_table_files == out.failed_files => {
            sample.traces_note = Some("agent_traces table absent".to_string());
        }
        Ok(out) => {
            if let Some(err) = out.first_error {
                sample.traces_note = Some(format!("traces.db unavailable: {err}"));
            } else {
                sample.traces_note = Some("traces.db unavailable".to_string());
            }
        }
        Err(e) => {
            let safe = redact_uri_passwords_in_text(&e);
            sample.traces_note = Some(format!("traces.db unavailable: {safe}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn touch_with_mtime(path: &Path, mtime_ms: i64) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }
        fs::write(path, b"placeholder").expect("write");
        let ts = UNIX_EPOCH + Duration::from_millis(mtime_ms.max(0) as u64);
        fs::OpenOptions::new()
            .write(true)
            .open(path)
            .expect("open")
            .set_modified(ts)
            .expect("set_modified");
    }

    #[test]
    fn discover_remote_trace_sidecars_orders_filters_and_confines_symlinks() {
        let state = tempdir().expect("state");
        let uri_a = "postgres://user:pw@127.0.0.1:5432/a";
        let uri_b = "postgres://user:pw@127.0.0.1:5432/b";
        let hash_a = impromptu_store::resolve_store_sidecar_path(Path::new(uri_a), "traces.db")
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let hash_b = impromptu_store::resolve_store_sidecar_path(Path::new(uri_b), "traces.db")
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();

        let since_ms = 1_800_000_000_000_i64;
        let root_a = state.path().join("remote-stores").join(&hash_a).join("traces.db");
        let w_old = state
            .path()
            .join("agents/w-old/impromptu/remote-stores")
            .join(&hash_a)
            .join("traces.db");
        let w_mid = state
            .path()
            .join("agents/w-mid/impromptu/remote-stores")
            .join(&hash_a)
            .join("traces.db");
        let w_new = state
            .path()
            .join("agents/w-new/impromptu/remote-stores")
            .join(&hash_a)
            .join("traces.db");
        let w_other = state
            .path()
            .join("agents/w-other/impromptu/remote-stores")
            .join(&hash_b)
            .join("traces.db");

        // Stale root DB with fresh WAL -> included first.
        touch_with_mtime(&root_a, since_ms - 60_000);
        touch_with_mtime(&wal_path_for(&root_a), since_ms + 1_000);
        // Stale agent DB with no WAL -> skipped.
        touch_with_mtime(&w_old, since_ms - 10_000);
        // Two fresh agents -> ordered newest-first after root.
        touch_with_mtime(&w_mid, since_ms + 5_000);
        touch_with_mtime(&w_new, since_ms + 50_000);
        // Different hash -> ignored.
        touch_with_mtime(&w_other, since_ms + 90_000);

        // Local sqlite:// and memory targets must never resolve remote sidecars.
        assert!(discover_remote_trace_sidecars(
            "sqlite:///tmp/store.db",
            Some(state.path()),
            since_ms,
            RemoteTraceScanLimits::default(),
        )
        .is_none());
        assert!(discover_remote_trace_sidecars(
            "memory",
            Some(state.path()),
            since_ms,
            RemoteTraceScanLimits::default(),
        )
        .is_none());

        let all = discover_remote_trace_sidecars(
            uri_a,
            Some(state.path()),
            since_ms,
            RemoteTraceScanLimits::default(),
        )
        .expect("discovered");
        assert_eq!(all.selected, vec![root_a.clone(), w_new.clone(), w_mid]);
        assert_eq!(all.total_fresh, 3);
        assert_eq!(all.stale_skipped, 1);
        assert!(!all.agent_dirs_capped);

        let capped = discover_remote_trace_sidecars(
            uri_a,
            Some(state.path()),
            since_ms,
            RemoteTraceScanLimits {
                max_files: 2,
                ..Default::default()
            },
        )
        .expect("capped");
        assert_eq!(capped.selected, vec![root_a, w_new]);
        assert_eq!(capped.total_fresh, 3);
    }

    #[test]
    fn trace_accumulator_merge_sums_without_cross_file_call_pairing() {
        let mut a = TraceAccumulator::default();
        a.record_call("call-1", Some(r#"{"command":"./tools/verify/doctor.sh"}"#), 1_000);
        a.record_done("call-1", 20_000, 21_000, &[]);
        a.record_call("orphan", Some(r#"{"command":"./tools/verify/doctor.sh"}"#), 22_000);

        let mut b = TraceAccumulator::default();
        b.record_call("call-1", Some(r#"{"command":"ls"}"#), 30_000);
        b.record_done("call-1", 80_000, 110_000, &[]);
        b.record_done("orphan", 50_000, 120_000, &[]);

        let mut merged = TraceAccumulator::default();
        merged.merge(a);
        merged.merge(b);
        let mut sample = CycleTimeSample::default();
        merged.apply(&mut sample);

        assert_eq!(sample.shell_calls, 2);
        assert_eq!(sample.shell_wall_ms, 100_000);
        assert_eq!(sample.verifier_calls, 1);
        assert_eq!(sample.verifier_wall_ms, 20_000);
        assert_eq!(sample.doctor_secs, vec![20.0]);
    }
}
