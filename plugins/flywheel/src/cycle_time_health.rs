//! Standing, zero-LLM Task Cycle-Time health check for `[flywheel.health]`
//! (`suite_id = "cycle-time-health"`, `check_cmd = ["builtin:cycle_time_health", ...]`).
//!
//! Measures over a rolling window (default 24h) directly from the Store, telemetry sibling, and
//! Tape `traces.db` sibling:
//! - End-to-end task cycle time p50/p90 (`create -> done`, excluding exempt resolutions).
//! - Merge-train peel rate (`peeled / submitted` %).
//! - Cold re-dispatch ratio (`fresh_redispatches / total_redispatches` %).
//! - Hung LLM turns (`latency_ms > 300_000`).
//! - Verifier/shell wall-clock share (%) and verifier wall-clock p90 (`doctor.sh` /
//!   `pre_push_audit.sh`), plus merge-train batch `verify_ms` p90.
//!
//! On local single-user SQLite stores, reads use a strictly read-only connection
//! (`SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX`, `PRAGMA query_only = ON`) with `kind` filtering
//! and SQLite `json_extract` so unrelated `node.put` and `tool.done` stdout payloads are never
//! streamed over Store RPC. Non-SQLite, in-memory, remote, and multi-user stores use the
//! backend-agnostic [`Store`] API with bounded scans.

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
use impromptu_store::{
    epoch_now_ms, ColSpec, ColType, Filter, FilterOp, NodeQuery, OrderBy, RowData, SqlVal, Store,
    StoreRead, StoreReadResult, TableQuery, TableSpec,
};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read as _;
use std::path::Path;
use std::time::Duration;

pub const CYCLE_TIME_HEALTH_SUITE_ID: &str = "cycle-time-health";
pub const CYCLE_TIME_HEALTH_KIND: &str = "runtime";
pub const BUILTIN_CYCLE_TIME_HEALTH_CMD: &str = "builtin:cycle_time_health";
pub const CYCLE_TIME_HEALTH_DESCRIPTION: &str =
    "Rolling 24h audit of task cycle time (create -> done), merge-train peel rate, cold \
     re-dispatch ratio, hung LLM turns (>300s), and verifier/shell wall-clock share (no LLM calls).";

// Unified `EFF-CYC-*` rule-ID taxonomy aligned with `runtime-efficiency` (`EFF-KV/LAND/PROV-*`).
pub const RULE_CYCLE_TIME_P50: &str = "EFF-CYC-01";
pub const RULE_PEEL_RATE: &str = "EFF-CYC-02";
pub const RULE_COLD_REDISPATCH: &str = "EFF-CYC-03";
pub const RULE_HUNG_TURNS: &str = "EFF-CYC-04";
pub const RULE_VERIFIER_SHARE: &str = "EFF-CYC-05";
pub const RULE_VERIFIER_P90: &str = "EFF-CYC-06";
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
const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\0";
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_TASK_SCAN: usize = 4_000;
const MAX_HUNG_TURN_ROWS: usize = 500;
const MAX_STORE_TRACE_ROWS: usize = 4_000;
const STORE_EVENT_PAGE_LIMIT: usize = 1_000;
const STORE_TRACE_PAGE_LIMIT: usize = 500;
const EVENT_SEEK_BACKOFF: u64 = 64;
const MAX_COMMAND_CHARS: usize = 2_048;

const EVENT_TASK_CREATED: &str = "task.created";
const EVENT_TASK_DONE: &str = "task.done";
const EVENT_TASK_DISPATCHED: &str = "task.dispatched";

const DEFAULT_VERIFIER_PATTERNS: &[&str] = &[
    "doctor.sh",
    "verifiers/doctor",
    "pre_push_audit.sh",
    "compile.sh",
    "perf_ratchet.sh",
    "mutants.sh",
    "verifiers/test.sh",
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

    // 1. End-to-end task cycle time p50/p90.
    if completed_n >= opts.min_task_samples {
        if let (Some(p50), Some(p90)) = (
            percentile(&sample.cycle_times_min, 50.0),
            percentile(&sample.cycle_times_min, 90.0),
        ) {
            let ctx = format!(
                "n={completed_n} completed tasks in {}h (p90 {} min)",
                opts.window_hours,
                fmt_num(p90)
            );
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
        let ctx = format!(
            "{} fresh / {total_redispatches} re-dispatches ({} resumed; {total_fresh} total fresh incl. {} initial) in {}h",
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
    if sample.shell_calls >= opts.min_shell_samples && sample.shell_wall_ms > 0 {
        let share_pct = (sample.verifier_wall_ms as f64 / sample.shell_wall_ms as f64) * 100.0;
        let ctx = format!(
            "{} verifier/build calls ({:.1} min) of {} shell calls ({:.1} min){span_note}",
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
            "verifier_share (shell_calls={} < min {})",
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
                "n={} runs{span_note}; target <= {} s; {trend}.",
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
                "n={} runs{span_note}; target <= {} s; {trend}.",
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
                "n={} runs (doctor.sh n={}, pre_push_audit.sh n={}){span_note}",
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

/// Evaluates the standing cycle-time health check against `store` (strictly read-only).
pub fn evaluate_cycle_time_health(
    store: &Store,
    prev: Option<&FlywheelHealthSnapshot>,
    opts: &CycleTimeAuditOptions,
) -> Result<HealthReport, String> {
    let now_ms = opts.now_ms.unwrap_or_else(epoch_now_ms);
    let since_ms = window_start_ms(now_ms, opts.window_hours);
    let use_sqlite = store
        .path()
        .filter(|p| is_local_sqlite_file(p))
        .filter(|_| !store.is_multi_user().unwrap_or(true));
    let sample = match use_sqlite {
        Some(path) => collect_from_sqlite_path(path, since_ms, now_ms, opts)?,
        None => collect_from_store_api(store, since_ms, now_ms, opts)?,
    };
    Ok(evaluate_cycle_time_sample(&sample, prev, opts))
}

/// Evaluates the standing cycle-time health check directly against a local SQLite `store.db` path
/// (strictly read-only; reads any persisted `flywheel_health_snapshot:<suite_id>` for trend and
/// hysteresis context without writing or contacting the Store RPC server).
pub fn evaluate_cycle_time_sqlite_path(
    store_path: &Path,
    opts: &CycleTimeAuditOptions,
) -> Result<HealthReport, String> {
    if !store_path.is_file() {
        return Err(format!("store database does not exist: {}", store_path.display()));
    }
    let now_ms = opts.now_ms.unwrap_or_else(epoch_now_ms);
    let since_ms = window_start_ms(now_ms, opts.window_hours);
    let prev = load_prev_snapshot_sqlite(store_path, &opts.suite_id);
    let sample = collect_from_sqlite_path(store_path, since_ms, now_ms, opts)?;
    Ok(evaluate_cycle_time_sample(&sample, prev.as_ref(), opts))
}

fn window_start_ms(now_ms: i64, window_hours: u64) -> i64 {
    let span = i64::try_from(window_hours.max(1).saturating_mul(3_600_000)).unwrap_or(i64::MAX);
    now_ms.saturating_sub(span)
}

fn is_local_sqlite_file(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut header = [0u8; 16];
    f.read_exact(&mut header).is_ok() && &header == SQLITE_MAGIC
}

fn open_sqlite_readonly(path: &Path) -> Result<Connection, String> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags)
        .map_err(|e| format!("open read-only sqlite '{}': {e}", path.display()))?;
    conn.busy_timeout(SQLITE_BUSY_TIMEOUT)
        .map_err(|e| format!("set busy_timeout on '{}': {e}", path.display()))?;
    conn.pragma_update(None, "query_only", true)
        .map_err(|e| format!("enable query_only on '{}': {e}", path.display()))?;
    Ok(conn)
}

fn sqlite_table_exists(conn: &Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1 LIMIT 1",
        params![table],
        |_| Ok(()),
    )
    .optional()
    .ok()
    .flatten()
    .is_some()
}

fn load_prev_snapshot_sqlite(store_path: &Path, suite_id: &str) -> Option<FlywheelHealthSnapshot> {
    let conn = open_sqlite_readonly(store_path).ok()?;
    let id = health_snapshot_node_id(suite_id);
    let raw: Option<String> = conn
        .query_row(
            "SELECT body FROM nodes WHERE id = ?1 AND deleted = 0 LIMIT 1",
            params![id],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten();
    raw.and_then(|s| serde_json::from_str(&s).ok())
}

#[derive(Default)]
struct EventAccumulator {
    created_at: BTreeMap<String, i64>,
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

impl EventAccumulator {
    fn ingest(&mut self, kind: &str, target: &str, payload: &Value, created_at: i64) {
        match kind {
            EVENT_TASK_CREATED => {
                if let Some(tid) = event_task_id(target, payload) {
                    self.created_at
                        .entry(tid)
                        .and_modify(|t| *t = (*t).min(created_at))
                        .or_insert(created_at);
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
                let seen_before = event_task_id(target, payload)
                    .is_some_and(|tid| !self.seen_dispatched_tasks.insert(tid));
                let is_redispatch = match (round, attempt) {
                    (Some(r), Some(a)) => r > 1 || a > 1 || resumed,
                    (Some(r), None) => r > 1 || resumed,
                    (None, Some(a)) => a > 1 || resumed,
                    (None, None) => seen_before || resumed,
                };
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

fn is_relevant_event_kind(kind: &str) -> bool {
    matches!(
        kind,
        EVENT_TASK_CREATED
            | EVENT_TASK_DONE
            | EVENT_TASK_PROMOTED
            | EVENT_TASK_DISPATCHED
            | EVENT_BATCH_PEELED
            | EVENT_BATCH_SUBMITTED
    )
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

fn seek_sqlite_event_seq(conn: &Connection, since_ms: i64) -> Result<i64, String> {
    let bounds: (Option<i64>, Option<i64>) = conn
        .query_row("SELECT MIN(seq), MAX(seq) FROM events", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .map_err(|e| format!("query events bounds: {e}"))?;
    let (Some(min_seq), Some(max_seq)) = bounds else {
        return Ok(0);
    };
    let mut lo = min_seq.saturating_sub(1);
    let mut hi = max_seq;
    let mut stmt = conn
        .prepare("SELECT seq, created_at FROM events WHERE seq > ?1 ORDER BY seq ASC LIMIT 1")
        .map_err(|e| format!("prepare event seek: {e}"))?;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let row: Option<(i64, i64)> = stmt
            .query_row(params![mid], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .map_err(|e| format!("seek event seq: {e}"))?;
        let Some((seq, ts)) = row else {
            break;
        };
        if ts < since_ms {
            lo = seq.max(mid + 1);
        } else {
            hi = mid;
        }
    }
    Ok(lo.saturating_sub(EVENT_SEEK_BACKOFF as i64).max(0))
}

fn collect_from_sqlite_path(
    store_path: &Path,
    since_ms: i64,
    now_ms: i64,
    opts: &CycleTimeAuditOptions,
) -> Result<CycleTimeSample, String> {
    let conn = open_sqlite_readonly(store_path)?;
    let mut sample = CycleTimeSample::default();
    let mut acc = EventAccumulator::default();

    if sqlite_table_exists(&conn, "events") {
        let start_seq = seek_sqlite_event_seq(&conn, since_ms)?;
        // Filter `seq` and `kind` before `created_at` so SQLite skips `payload` overflow pages on
        // unrelated high-volume `node.put` rows.
        let mut stmt = conn
            .prepare(
                "SELECT kind, target, payload, created_at FROM events \
                 WHERE seq > ?1 \
                   AND kind IN (?2, ?3, ?4, ?5, ?6, ?7) \
                   AND created_at >= ?8 AND created_at <= ?9 \
                 ORDER BY seq ASC",
            )
            .map_err(|e| format!("prepare events query: {e}"))?;
        let rows = stmt
            .query_map(
                params![
                    start_seq,
                    EVENT_TASK_CREATED,
                    EVENT_TASK_DONE,
                    EVENT_TASK_PROMOTED,
                    EVENT_TASK_DISPATCHED,
                    EVENT_BATCH_PEELED,
                    EVENT_BATCH_SUBMITTED,
                    since_ms,
                    now_ms,
                ],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                },
            )
            .map_err(|e| format!("query events: {e}"))?;
        for row in rows {
            let (kind, target, payload_raw, created_at) =
                row.map_err(|e| format!("read event row: {e}"))?;
            let payload = serde_json::from_str::<Value>(&payload_raw).unwrap_or(Value::Null);
            acc.ingest(&kind, &target, &payload, created_at);
        }
    }

    let tasks = load_tasks_sqlite(&conn)?;
    fold_tasks_into_sample(&tasks, &acc, since_ms, now_ms, &mut sample);
    apply_event_acc(acc, &mut sample);
    drop(conn);

    if let Some(parent) = store_path.parent() {
        let tel_path = parent.join(TELEMETRY_DB_FILENAME);
        collect_telemetry_sqlite(&tel_path, since_ms, now_ms, opts, &mut sample);
        let traces_path = parent.join(TRACES_DB_FILENAME);
        collect_traces_sqlite(&traces_path, since_ms, now_ms, opts, &mut sample);
    } else {
        sample.telemetry_note = Some("telemetry.db path unavailable".to_string());
        sample.traces_note = Some("traces.db path unavailable".to_string());
    }

    Ok(sample)
}

fn load_tasks_sqlite(conn: &Connection) -> Result<Vec<TaskRow>, String> {
    if !sqlite_table_exists(conn, "nodes") {
        return Ok(Vec::new());
    }
    let sql = if sqlite_table_exists(conn, "node_tag_index") {
        "SELECT n.id, n.tags, n.body, n.updated_at \
         FROM node_tag_index idx \
         JOIN nodes n ON n.id = idx.node_id \
         WHERE idx.tag = 'task' AND n.deleted = 0 \
         ORDER BY n.updated_at DESC LIMIT ?1"
    } else {
        "SELECT id, tags, body, updated_at FROM nodes \
         WHERE deleted = 0 AND tags LIKE '%\"task\"%' \
         ORDER BY updated_at DESC LIMIT ?1"
    };
    let mut stmt = conn
        .prepare(sql)
        .map_err(|e| format!("prepare task query: {e}"))?;
    let rows = stmt
        .query_map(params![MAX_TASK_SCAN as i64], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })
        .map_err(|e| format!("query task nodes: {e}"))?;
    let mut out = Vec::new();
    for row in rows {
        let (id, tags_raw, body_raw, updated_at) =
            row.map_err(|e| format!("read task row: {e}"))?;
        let Ok(tags) = serde_json::from_str::<Vec<String>>(&tags_raw) else {
            continue;
        };
        if !tags.iter().any(|t| t == "task") {
            continue;
        }
        let body: Value = serde_json::from_str(&body_raw).unwrap_or(Value::Null);
        let status = status_from_tags_and_body(&tags, &body);
        out.push(TaskRow {
            id,
            tags,
            body,
            updated_at,
            status,
        });
    }
    Ok(out)
}

fn collect_telemetry_sqlite(
    path: &Path,
    since_ms: i64,
    now_ms: i64,
    opts: &CycleTimeAuditOptions,
    sample: &mut CycleTimeSample,
) {
    if !path.is_file() {
        sample.telemetry_note = Some("telemetry.db not present".to_string());
        return;
    }
    let conn = match open_sqlite_readonly(path) {
        Ok(c) => c,
        Err(e) => {
            sample.telemetry_note = Some(format!("telemetry.db unreadable: {e}"));
            return;
        }
    };
    if !sqlite_table_exists(&conn, "usage_events") {
        sample.telemetry_note = Some("usage_events table absent".to_string());
        return;
    }
    let has_any = conn
        .query_row(
            "SELECT 1 FROM usage_events \
             WHERE ts_ms >= ?1 AND ts_ms <= ?2 AND latency_ms IS NOT NULL LIMIT 1",
            params![since_ms, now_ms],
            |_| Ok(()),
        )
        .optional();
    match has_any {
        Ok(Some(())) => sample.telemetry_has_timed_turns = true,
        Ok(None) => {
            sample.telemetry_note = Some("no timed usage_events in window".to_string());
            return;
        }
        Err(e) => {
            sample.telemetry_note = Some(format!("usage_events probe failed: {e}"));
            return;
        }
    }
    let threshold_ms =
        i64::try_from(opts.hung_turn_secs.saturating_mul(1_000)).unwrap_or(i64::MAX);
    let Ok(mut stmt) = conn.prepare(
        "SELECT model, source_kind, latency_ms FROM usage_events \
         WHERE ts_ms >= ?1 AND ts_ms <= ?2 AND latency_ms > ?3 \
         ORDER BY ts_ms DESC LIMIT ?4",
    ) else {
        sample.telemetry_has_timed_turns = false;
        sample.telemetry_note = Some("usage_events query prepare failed".to_string());
        return;
    };
    let fetch_limit = (MAX_HUNG_TURN_ROWS + 1) as i64;
    let Ok(rows) = stmt.query_map(params![since_ms, now_ms, threshold_ms, fetch_limit], |r| {
        Ok((
            r.get::<_, Option<String>>(0)?.unwrap_or_default(),
            r.get::<_, Option<String>>(1)?.unwrap_or_default(),
            r.get::<_, i64>(2)?,
        ))
    }) else {
        sample.telemetry_has_timed_turns = false;
        sample.telemetry_note = Some("usage_events query failed".to_string());
        return;
    };
    for row_res in rows {
        let row = match row_res {
            Ok(r) => r,
            Err(e) => {
                sample.telemetry_has_timed_turns = false;
                sample.telemetry_note = Some(format!("usage_events row error: {e}"));
                return;
            }
        };
        if sample.hung_turns.len() >= MAX_HUNG_TURN_ROWS {
            sample.hung_turns_capped = true;
            break;
        }
        if let Ok(latency_ms) = u64::try_from(row.2) {
            sample.hung_turns.push(HungTurnRecord {
                model: row.0,
                source_kind: row.1,
                latency_ms,
            });
        }
    }
}

fn collect_traces_sqlite(
    path: &Path,
    since_ms: i64,
    now_ms: i64,
    opts: &CycleTimeAuditOptions,
    sample: &mut CycleTimeSample,
) {
    if !path.is_file() {
        sample.traces_note = Some("traces.db not present".to_string());
        return;
    }
    let conn = match open_sqlite_readonly(path) {
        Ok(c) => c,
        Err(e) => {
            sample.traces_note = Some(format!("traces.db unreadable: {e}"));
            return;
        }
    };
    if !sqlite_table_exists(&conn, "agent_traces") {
        sample.traces_note = Some("agent_traces table absent".to_string());
        return;
    }
    let max_seq: Option<i64> = match conn
        .query_row("SELECT MAX(seq) FROM agent_traces", [], |r| r.get(0))
        .optional()
    {
        Ok(v) => v.flatten(),
        Err(e) => {
            sample.traces_note = Some(format!("agent_traces bounds failed: {e}"));
            return;
        }
    };
    sample.traces_available = true;
    let Some(max_seq) = max_seq else {
        return;
    };
    let win = i64::try_from(opts.max_trace_seq_window).unwrap_or(i64::MAX);
    let min_seq = max_seq.saturating_sub(win).max(0);
    // Extract only `id`, `ms`, and bounded `args` in SQLite so large `tool.done` outputs stay on disk.
    let Ok(mut stmt) = conn.prepare(
        "SELECT kind, \
                json_extract(payload, '$.id'), \
                CASE WHEN kind = 'tool.call' THEN substr(CAST(json_extract(payload, '$.args') AS TEXT), 1, ?1) ELSE NULL END, \
                CASE WHEN kind = 'tool.done' THEN json_extract(payload, '$.ms') ELSE NULL END, \
                created_at \
         FROM agent_traces \
         WHERE seq > ?2 \
           AND kind IN ('tool.call', 'tool.done') \
           AND created_at >= ?3 AND created_at <= ?4 \
           AND json_valid(payload) \
           AND json_extract(payload, '$.name') IN ('run_shell_command', 'shell', 'bash', 'safe_shell') \
         ORDER BY seq ASC",
    ) else {
        sample.traces_available = false;
        sample.traces_note = Some("agent_traces query prepare failed".to_string());
        return;
    };
    let Ok(rows) = stmt.query_map(
        params![MAX_COMMAND_CHARS as i64, min_seq, since_ms, now_ms],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<i64>>(3)?,
                r.get::<_, i64>(4)?,
            ))
        },
    ) else {
        sample.traces_available = false;
        sample.traces_note = Some("agent_traces query failed".to_string());
        return;
    };
    let mut acc = TraceAccumulator::default();
    for row_res in rows {
        let (kind, id_opt, args_opt, ms_opt, ts) = match row_res {
            Ok(r) => r,
            Err(e) => {
                sample.traces_note = Some(format!("agent_traces row error: {e}"));
                break;
            }
        };
        let Some(id) = id_opt else {
            continue;
        };
        match kind.as_str() {
            "tool.call" => acc.record_call(&id, args_opt.as_deref(), ts),
            "tool.done" => {
                if let Some(ms) = ms_opt.and_then(|v| u64::try_from(v).ok()) {
                    acc.record_done(&id, ms, ts, &opts.extra_verifier_patterns);
                }
            }
            _ => {}
        }
    }
    acc.apply(sample);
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
    store: &Store,
    since_ms: i64,
    now_ms: i64,
    opts: &CycleTimeAuditOptions,
) -> Result<CycleTimeSample, String> {
    let mut sample = CycleTimeSample::default();
    let mut acc = EventAccumulator::default();

    let head = store.head_seq()?;
    if head > 0 {
        let mut cursor = seek_store_event_seq(store, head, since_ms)?;
        let mut scanned = 0usize;
        while scanned < opts.max_store_event_scan {
            let lim = STORE_EVENT_PAGE_LIMIT.min(opts.max_store_event_scan - scanned);
            let page = store.events_since(cursor, Some(lim))?;
            if page.is_empty() {
                break;
            }
            let n = page.len();
            scanned += n;
            let mut past_end = false;
            for ev in &page {
                cursor = cursor.max(ev.seq);
                if ev.created_at < since_ms {
                    continue;
                }
                if ev.created_at > now_ms {
                    past_end = true;
                    continue;
                }
                if is_relevant_event_kind(&ev.kind) {
                    acc.ingest(&ev.kind, &ev.target, &ev.payload, ev.created_at);
                }
            }
            if n < lim || cursor >= head || past_end {
                break;
            }
        }
        if scanned >= opts.max_store_event_scan && cursor < head {
            sample.events_truncated = true;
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
    collect_traces_store(store, since_ms, now_ms, opts, &mut sample);
    Ok(sample)
}

fn seek_store_event_seq(store: &Store, head: u64, since_ms: i64) -> Result<u64, String> {
    let mut lo = 0u64;
    let mut hi = head;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let probe = store.events_since(mid, Some(1))?;
        let Some(ev) = probe.first() else {
            break;
        };
        if ev.created_at < since_ms {
            lo = ev.seq.max(mid + 1);
        } else {
            hi = mid;
        }
    }
    Ok(lo.saturating_sub(EVENT_SEEK_BACKOFF))
}

fn open_existing_sibling(store: &Store, filename: &str) -> Result<Option<Store>, String> {
    if let Some(p) = store.path() {
        if p.file_name().and_then(|n| n.to_str()) == Some(filename) {
            return Ok(Some(store.clone()));
        }
        if p.parent().is_some_and(|d| !d.join(filename).is_file()) {
            return Ok(None);
        }
    }
    store.open_sibling(filename)
}

fn try_query_spec(
    store: &Store,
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
    store: &Store,
    since_ms: i64,
    now_ms: i64,
    opts: &CycleTimeAuditOptions,
    sample: &mut CycleTimeSample,
) {
    let tel = match open_existing_sibling(store, TELEMETRY_DB_FILENAME) {
        Ok(Some(s)) => s,
        Ok(None) => {
            sample.telemetry_note = Some("telemetry.db not present".to_string());
            return;
        }
        Err(e) => {
            sample.telemetry_note = Some(format!("telemetry.db unavailable: {e}"));
            return;
        }
    };
    let spec = usage_latency_spec();
    let probe_q = TableQuery::new()
        .filter(Filter::gte("ts_ms", since_ms))
        .filter(Filter::lte("ts_ms", now_ms))
        .filter(Filter {
            column: "latency_ms".to_string(),
            op: FilterOp::IsNotNull,
        })
        .limit(1);
    match try_query_spec(&tel, &spec, probe_q) {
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
    match try_query_spec(&tel, &spec, hung_q) {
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

fn collect_traces_store(
    store: &Store,
    since_ms: i64,
    now_ms: i64,
    opts: &CycleTimeAuditOptions,
    sample: &mut CycleTimeSample,
) {
    let traces = match open_existing_sibling(store, TRACES_DB_FILENAME) {
        Ok(Some(s)) => s,
        Ok(None) => {
            sample.traces_note = Some("traces.db not present".to_string());
            return;
        }
        Err(e) => {
            sample.traces_note = Some(format!("traces.db unavailable: {e}"));
            return;
        }
    };
    let spec = agent_traces_spec();
    let head_q = TableQuery::new().order_by(OrderBy::desc("seq")).limit(1);
    let max_seq = match try_query_spec(&traces, &spec, head_q) {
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
        let Ok(Some(page)) = try_query_spec(&traces, &spec, q) else {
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
            let Ok(payload) = serde_json::from_str::<Value>(&payload_raw) else {
                continue;
            };
            let Some(name) = payload.get("name").and_then(Value::as_str) else {
                continue;
            };
            if !is_shell_tool_name(name) {
                continue;
            }
            let Some(id) = payload.get("id").and_then(Value::as_str) else {
                continue;
            };
            match kind.as_str() {
                "tool.call" => {
                    let args_owned = match payload.get("args") {
                        Some(Value::String(s)) => Some(s.clone()),
                        Some(other) => Some(other.to_string()),
                        None => None,
                    };
                    acc.record_call(id, args_owned.as_deref(), ts);
                }
                "tool.done" => {
                    if let Some(ms) = payload.get("ms").and_then(Value::as_u64) {
                        acc.record_done(id, ms, ts, &opts.extra_verifier_patterns);
                    }
                }
                _ => {}
            }
        }
        if n < lim {
            break;
        }
    }
    acc.apply(sample);
}
