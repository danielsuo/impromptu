//! Repo-generic `[flywheel.health]` engine: `HealthReport` parser, `run_command_pgid` runner,
//! monotonic ratchet gate (`LandingGate`), cron/path-delta scheduler, fingerprinted triage emitter,
//! and durable `flywheel_health_snapshot` Store history.
//!
//! Strictly repository-agnostic: zero hardcoded project names, crate paths, or vendor symbols.

use crate::config::{
    FlywheelConfig, HealthGateMode, HealthSuiteConfig, HealthSuiteKind, TriageMode,
};
use crate::scrub_flywheel_child_env;
use crate::triage::{
    binding_node_id, commit_binding_cas, is_human_principal, load_all_bindings, load_binding_node,
    ExecutionPhase, FlywheelBinding, FlywheelTriage, SourceItem, SourceItemKind, TriageState,
};
use crate::child::{run_command_pgid, CommandRunOutcome};
use impromptu_core::state::{Caller, CommitOp, Node, NodeQuery, Precondition, StoreBackend, StoreBackendExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub(crate) mod budgets;
mod policy;
mod recheck;
mod report;

pub use policy::{
    classify_metric, cron_cadence_interval_ms, evaluate_suite_freshness, infer_baseline_capped,
    metric_has_goal_gap, next_cron_fire_after_ms, suite_has_ratchet, HealthDisplayStatus,
    HealthFreshnessState, HealthMetricCheckState, HealthSuiteCounts, HealthSuiteFreshness,
    SuiteFreshnessInput, MAX_CONCURRENT_POST_FIX_RECHECKS, MIN_CRON_FRESHNESS_BUDGET_MS,
    PATH_FRESHNESS_GRACE_MS, POST_FIX_RECHECK_DEBOUNCE_MS,
};
pub use recheck::{
    record_promotion_health_relevance, resolve_promoted_fix_health_suites, PendingPostFixRecheck,
    PostFixRecheckScheduler,
};
pub use report::{
    cron_matches_utc_minute, evaluate_ratchet, evaluate_ratchet_with_warn,
    parse_health_report_json, suite_matches_paths, suite_matching_paths, validate_cron_expr,
};
use report::{
    evaluate_ratchet_detailed, extract_explicit_baseline_capped_fps, parse_cron_field,
    resolve_ratchet_path, resolve_suite_cwd,
};

pub const HEALTH_REPORT_SCHEMA_VERSION: u32 = 1;
pub const RATCHET_FILE_SCHEMA_VERSION: u32 = 1;
pub const FLYWHEEL_HEALTH_SNAPSHOT_TAG: &str = "flywheel_health_snapshot";
pub const FLYWHEEL_HEALTH_SNAPSHOT_PREFIX: &str = "flywheel_health_snapshot:";
pub const METHOD_FLYWHEEL_HEALTH_RUN: &str = "flywheel/health_run";
pub const METHOD_FLYWHEEL_HEALTH_STATUS: &str = "flywheel/health_status";
pub const TOOL_FLYWHEEL_HEALTH_RUN: &str = "flywheel_health_run";
pub const TOOL_FLYWHEEL_HEALTH_STATUS: &str = "flywheel_health_status";
pub const EVENT_TRACE_FLYWHEEL_HEALTH: &str = "trace.flywheel_health";
pub const DEFAULT_HEALTH_CHECK_TIMEOUT_SECS: u64 = 120;
pub const BLOCKING_HEALTH_GATE_TIMEOUT_SECS: u64 = 30;
const MAX_BLOCKING_HEALTH_GATE_TIMEOUT_SECS: u64 = 300;
const MAX_RESOLVED_FINGERPRINTS: usize = 512;
const MAX_RATCHET_PREVIEW_FAILURES: usize = 8;
const MAX_HISTORY_SUMMARY_CHARS: usize = 200;
const MAX_PROMOTE_STATE_NODES: usize = 32;

fn default_true() -> bool {
    true
}

fn trimmed_opt(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn truncate_single_line(raw: &str, max_chars: usize) -> Option<String> {
    let line = raw.lines().map(str::trim).find(|l| !l.is_empty())?;
    let mut chars = line.chars();
    let mut out: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    Some(out)
}

/// Overall status of a [`HealthReport`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HealthStatus {
    Pass,
    Warn,
    Fail,
}

impl HealthStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Warn => "warn",
            Self::Fail => "fail",
        }
    }
}

/// Optimization direction for a [`HealthMetric`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MetricDirection {
    Down,
    Up,
}

/// Severity of an individual [`HealthViolation`].
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum HealthSeverity {
    Error,
    Warning,
    Info,
}

impl HealthSeverity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Info => "info",
        }
    }

    fn priority(self) -> i64 {
        match self {
            Self::Error => 1,
            Self::Warning => 2,
            Self::Info => 3,
        }
    }
}

/// Deduplicated open-violation counts broken down by [`HealthSeverity`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HealthSeverityCounts {
    pub error: usize,
    pub warning: usize,
    pub info: usize,
}

/// Reason a health suite run was triggered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HealthRunTrigger {
    Manual,
    Initial,
    PathChange,
    Schedule,
    TriageBackfill,
    PostFixRecheck,
}

impl HealthRunTrigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Initial => "initial",
            Self::PathChange => "path_change",
            Self::Schedule => "schedule",
            Self::TriageBackfill => "triage_backfill",
            Self::PostFixRecheck => "post_fix_recheck",
        }
    }
}

/// One quantitative ratchet metric inside [`HealthReport`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HealthMetric {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub value: f64,
    #[serde(default)]
    pub unit: String,
    pub direction: MetricDirection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<f64>,
}

/// One fingerprinted violation inside [`HealthReport`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HealthViolation {
    pub fingerprint: String,
    #[serde(default)]
    pub gate_id: String,
    pub severity: HealthSeverity,
    pub summary: String,
    #[serde(default)]
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

/// Repo-generic health report emitted on `check_cmd` stdout.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HealthReport {
    pub schema_version: u32,
    pub suite_id: String,
    pub kind: String,
    pub status: HealthStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(default)]
    pub metrics: Vec<HealthMetric>,
    #[serde(default)]
    pub violations: Vec<HealthViolation>,
}

/// Outcome of executing one health suite subprocess + ratchet evaluation.
#[derive(Clone, Debug)]
pub enum SuiteExecOutcome {
    Ok {
        report: HealthReport,
        ratchet_failures: Vec<String>,
        metric_ratchet_failures: Vec<String>,
        explicit_baseline_capped: BTreeSet<String>,
        duration_ms: u64,
    },
    Err {
        error: String,
        duration_ms: u64,
    },
}

/// Executes `suite.check_cmd` in a scrubbed child process group with strict timeout and fail-closed
/// `HealthReport` JSON + monotonic ratchet validation.
pub async fn execute_health_suite(
    suite: &HealthSuiteConfig,
    default_cwd: Option<&Path>,
    timeout_override: Option<Duration>,
    warn_pct: u8,
) -> SuiteExecOutcome {
    let started = std::time::Instant::now();
    let duration_ms = || started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;

    if suite.check_cmd.is_empty() {
        return SuiteExecOutcome::Err {
            error: format!("health suite '{}' has empty check_cmd", suite.id),
            duration_ms: duration_ms(),
        };
    }
    if let Some(builtin_cmd) = builtin_health_cmd_name(&suite.check_cmd) {
        return SuiteExecOutcome::Err {
            error: format!(
                "health suite '{}' uses in-process {builtin_cmd} (run via run_health_suites with a Store)",
                suite.id,
            ),
            duration_ms: duration_ms(),
        };
    }
    if suite.check_cmd.iter().any(|arg| arg.contains("<store>")) {
        return SuiteExecOutcome::Err {
            error: format!(
                "health suite '{}' check_cmd contains unresolved <store> placeholder (run via run_health_suites with a Store)",
                suite.id
            ),
            duration_ms: duration_ms(),
        };
    }

    let explicit_wd = suite
        .working_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    if let Some(ref wd) = explicit_wd {
        if !wd.is_dir() {
            return SuiteExecOutcome::Err {
                error: format!(
                    "health suite '{}' working_dir does not exist: {}",
                    suite.id,
                    wd.display()
                ),
                duration_ms: duration_ms(),
            };
        }
    }

    let mut cmd = Command::new(&suite.check_cmd[0]);
    if suite.check_cmd.len() > 1 {
        cmd.args(&suite.check_cmd[1..]);
    }
    scrub_flywheel_child_env(&mut cmd);
    let cwd = explicit_wd.or_else(|| default_cwd.map(Path::to_path_buf));
    if let Some(ref dir) = cwd {
        if dir.is_dir() {
            cmd.current_dir(dir);
        }
    }
    let timeout = timeout_override.unwrap_or_else(|| {
        Duration::from_secs(
            suite
                .timeout_secs
                .unwrap_or(DEFAULT_HEALTH_CHECK_TIMEOUT_SECS),
        )
    });

    let outcome = match run_command_pgid(cmd, None, timeout, None).await {
        Ok(out) => out,
        Err(e) => {
            return SuiteExecOutcome::Err {
                error: format!("spawn health suite '{}' failed: {e}", suite.id),
                duration_ms: duration_ms(),
            };
        }
    };

    let (exit_code, stdout, stderr) = match outcome {
        CommandRunOutcome::Exited {
            code,
            stdout,
            stderr,
        } => (code, stdout, stderr),
        CommandRunOutcome::TimedOut => {
            return SuiteExecOutcome::Err {
                error: format!(
                    "health suite '{}' timed out after {}s",
                    suite.id,
                    timeout.as_secs()
                ),
                duration_ms: duration_ms(),
            };
        }
        CommandRunOutcome::Cancelled => {
            return SuiteExecOutcome::Err {
                error: format!("health suite '{}' was cancelled", suite.id),
                duration_ms: duration_ms(),
            };
        }
    };

    let stdout_str = String::from_utf8_lossy(&stdout).to_string();
    let stderr_str = String::from_utf8_lossy(&stderr).to_string();

    let expected_report_id = suite
        .report_suite_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&suite.id);
    let parsed = parse_health_report_json(&stdout_str, Some(expected_report_id));
    match parsed {
        Ok(mut report) => {
            let explicit_baseline_capped = extract_explicit_baseline_capped_fps(&stdout_str);
            let ratchet_path = resolve_ratchet_path(suite, cwd.as_deref());
            match evaluate_ratchet_detailed(&mut report, ratchet_path.as_deref()) {
                Ok((mut failures, metric_ratchet_failures)) => {
                    let has_error_violation = report
                        .violations
                        .iter()
                        .any(|v| v.severity == HealthSeverity::Error);
                    if exit_code != 0 && failures.is_empty() {
                        let exit_msg =
                            format!("health suite '{}' exited with code {exit_code}", suite.id);
                        if !has_error_violation {
                            return SuiteExecOutcome::Err {
                                error: exit_msg,
                                duration_ms: duration_ms(),
                            };
                        }
                        // Record the non-zero exit in `ratchet_failures` so `effective_status`
                        // becomes `"fail"` and `gate = "blocking"` fail-closes, while keeping
                        // `metric_ratchet_failures` strictly limited to hard ceiling breaches
                        // (`ratchet_ok = true`, and non-blocking suites surface `needs_triage` /
                        // `advisory` rather than `run_error`).
                        failures.push(exit_msg);
                    }
                    let _ = warn_pct;
                    SuiteExecOutcome::Ok {
                        report,
                        ratchet_failures: failures,
                        metric_ratchet_failures,
                        explicit_baseline_capped,
                        duration_ms: duration_ms(),
                    }
                }
                Err(e) => SuiteExecOutcome::Err {
                    error: e,
                    duration_ms: duration_ms(),
                },
            }
        }
        Err(parse_err) => {
            let detail = if !stderr_str.trim().is_empty() {
                stderr_str.trim()
            } else if !stdout_str.trim().is_empty() {
                stdout_str.trim()
            } else {
                "no output"
            };
            let msg = if exit_code != 0 {
                format!(
                    "health suite '{}' exited with code {exit_code} ({parse_err}): {detail}",
                    suite.id
                )
            } else {
                format!("health suite '{}' output invalid: {parse_err}", suite.id)
            };
            SuiteExecOutcome::Err {
                error: impromptu_core::state::redact_uri_passwords_in_text(&msg),
                duration_ms: duration_ms(),
            }
        }
    }
}

/// Executes [`crate::coordination_health::evaluate_coordination_axioms`] off the async reactor via
/// `spawn_blocking`, applying the same monotonic ratchet evaluation as subprocess health suites.
async fn execute_builtin_coordination_axioms_suite(
    suite: &HealthSuiteConfig,
    store: &std::sync::Arc<dyn StoreBackend>,
    default_cwd: Option<&Path>,
    warn_pct: u8,
) -> SuiteExecOutcome {
    let started = std::time::Instant::now();
    let duration_ms = || started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;

    let opts = match crate::coordination_health::CoordinationAuditOptions::parse_builtin_args(
        &suite.id,
        &suite.check_cmd[1..],
    ) {
        Ok(o) => o,
        Err(error) => {
            return SuiteExecOutcome::Err {
                error,
                duration_ms: duration_ms(),
            };
        }
    };
    let explicit_wd = suite
        .working_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    if let Some(ref wd) = explicit_wd {
        if !wd.is_dir() {
            return SuiteExecOutcome::Err {
                error: format!(
                    "health suite '{}' working_dir does not exist: {}",
                    suite.id,
                    wd.display()
                ),
                duration_ms: duration_ms(),
            };
        }
    }
    let cwd = explicit_wd.or_else(|| default_cwd.map(Path::to_path_buf));
    let ratchet_path = resolve_ratchet_path(suite, cwd.as_deref());
    let store_owned = std::sync::Arc::clone(store);
    let _ = warn_pct;
    let join = tokio::task::spawn_blocking(move || {
        let mut report = crate::coordination_health::evaluate_coordination_axioms(
            store_owned.as_ref(),
            cwd.as_deref(),
            &opts,
        )?;
        let (failures, metric_ratchet_failures) =
            evaluate_ratchet_detailed(&mut report, ratchet_path.as_deref())?;
        Ok::<_, String>((report, failures, metric_ratchet_failures))
    })
    .await;

    match join {
        Ok(Ok((report, ratchet_failures, metric_ratchet_failures))) => SuiteExecOutcome::Ok {
            report,
            ratchet_failures,
            metric_ratchet_failures,
            explicit_baseline_capped: BTreeSet::new(),
            duration_ms: duration_ms(),
        },
        Ok(Err(error)) => SuiteExecOutcome::Err {
            error,
            duration_ms: duration_ms(),
        },
        Err(join_err) => SuiteExecOutcome::Err {
            error: format!("health suite '{}' worker failed: {join_err}", suite.id),
            duration_ms: duration_ms(),
        },
    }
}

pub(crate) fn builtin_health_cmd_name(check_cmd: &[String]) -> Option<&'static str> {
    if crate::coordination_health::is_builtin_coordination_axioms_cmd(check_cmd) {
        Some(crate::coordination_health::BUILTIN_COORDINATION_AXIOMS_CMD)
    } else if crate::cycle_time_health::is_builtin_cycle_time_health_cmd(check_cmd) {
        Some(crate::cycle_time_health::BUILTIN_CYCLE_TIME_HEALTH_CMD)
    } else if crate::ui_latency_health::is_builtin_ui_latency_health_cmd(check_cmd) {
        Some(crate::ui_latency_health::BUILTIN_UI_LATENCY_HEALTH_CMD)
    } else if crate::efficiency::is_builtin_runtime_efficiency_cmd(check_cmd) {
        Some(crate::efficiency::BUILTIN_RUNTIME_EFFICIENCY_CMD)
    } else if crate::ecosystem_audit::is_builtin_ecosystem_audit_cmd(check_cmd) {
        Some(crate::ecosystem_audit::BUILTIN_ECOSYSTEM_AUDIT_CMD)
    } else if crate::feature_map::is_builtin_feature_map_audit_cmd(check_cmd) {
        Some(crate::feature_map::BUILTIN_FEATURE_MAP_AUDIT_CMD)
    } else {
        None
    }
}

pub(crate) fn validate_builtin_health_args(
    cmd: &str,
    suite_id: &str,
    args: &[String],
) -> Result<(), String> {
    match cmd {
        crate::coordination_health::BUILTIN_COORDINATION_AXIOMS_CMD => {
            crate::coordination_health::CoordinationAuditOptions::parse_builtin_args(
                suite_id, args,
            )
            .map(|_| ())
        }
        crate::cycle_time_health::BUILTIN_CYCLE_TIME_HEALTH_CMD => {
            crate::cycle_time_health::CycleTimeAuditOptions::parse_builtin_args(suite_id, args)
                .map(|_| ())
        }
        crate::ui_latency_health::BUILTIN_UI_LATENCY_HEALTH_CMD => {
            crate::ui_latency_health::UiLatencyAuditOptions::parse_builtin_args(suite_id, args)
                .map(|_| ())
        }
        crate::efficiency::BUILTIN_RUNTIME_EFFICIENCY_CMD => {
            crate::efficiency::EfficiencyAuditOptions::parse_builtin_args(suite_id, args)
                .map(|_| ())
        }
        crate::ecosystem_audit::BUILTIN_ECOSYSTEM_AUDIT_CMD => {
            crate::ecosystem_audit::EcosystemAuditOptions::parse_builtin_args(suite_id, args)
                .map(|_| ())
        }
        crate::feature_map::BUILTIN_FEATURE_MAP_AUDIT_CMD => {
            crate::feature_map::FeatureMapAuditOptions::parse_builtin_args(suite_id, args)
                .map(|_| ())
        }
        _ => Err(format!("unknown builtin health command '{cmd}'")),
    }
}

/// Executes an in-process `builtin:cycle_time_health`, `builtin:ui_latency_health`, or
/// `builtin:runtime_efficiency` suite and applies the same monotonic ratchet evaluation as
/// subprocess health suites.
async fn execute_builtin_perf_suite(
    suite: &HealthSuiteConfig,
    store: &std::sync::Arc<dyn StoreBackend>,
    prev_snap: Option<&FlywheelHealthSnapshot>,
    default_cwd: Option<&Path>,
    fallback_url: Option<&str>,
    now_ms: i64,
) -> SuiteExecOutcome {
    let started = std::time::Instant::now();
    let duration_ms = || started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
    let ratchet_path = resolve_ratchet_path(suite, default_cwd);
    let suite_timeout = Duration::from_secs(
        suite
            .timeout_secs
            .unwrap_or(DEFAULT_HEALTH_CHECK_TIMEOUT_SECS)
            .max(1),
    );

    let report_res: Result<HealthReport, String> =
        if crate::cycle_time_health::is_builtin_cycle_time_health_cmd(&suite.check_cmd) {
            match crate::cycle_time_health::CycleTimeAuditOptions::parse_builtin_args(
                &suite.id,
                &suite.check_cmd[1..],
            ) {
                Ok(mut opts) => {
                    opts.now_ms = Some(now_ms);
                    let store_owned = std::sync::Arc::clone(store);
                    let prev_owned = prev_snap.cloned();
                    match tokio::time::timeout(
                        suite_timeout,
                        tokio::task::spawn_blocking(move || {
                            crate::cycle_time_health::evaluate_cycle_time_health(
                                store_owned.as_ref(),
                                prev_owned.as_ref(),
                                &opts,
                            )
                        }),
                    )
                    .await
                    {
                        Ok(Ok(r)) => r,
                        Ok(Err(e)) => Err(format!("health suite '{}' worker failed: {e}", suite.id)),
                        Err(_) => Err(format!(
                            "health suite '{}' timed out after {}s",
                            suite.id,
                            suite_timeout.as_secs()
                        )),
                    }
                }
                Err(e) => Err(e),
            }
        } else if crate::efficiency::is_builtin_runtime_efficiency_cmd(&suite.check_cmd) {
            let expected_report_id = suite
                .report_suite_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&suite.id)
                .to_string();
            match crate::efficiency::EfficiencyAuditOptions::parse_builtin_args(
                &expected_report_id,
                &suite.check_cmd[1..],
            ) {
                Ok(mut opts) => {
                    opts.now_ms = Some(now_ms);
                    let store_owned = std::sync::Arc::clone(store);
                    match tokio::time::timeout(
                        suite_timeout,
                        tokio::task::spawn_blocking(move || {
                            let mut report = crate::efficiency::evaluate_runtime_efficiency(
                                store_owned.as_ref(),
                                &opts,
                            )?;
                            if !expected_report_id.trim().is_empty() {
                                report.suite_id = expected_report_id;
                            }
                            Ok::<_, String>(report)
                        }),
                    )
                    .await
                    {
                        Ok(Ok(r)) => r,
                        Ok(Err(e)) => Err(format!("health suite '{}' worker failed: {e}", suite.id)),
                        Err(_) => Err(format!(
                            "health suite '{}' timed out after {}s",
                            suite.id,
                            suite_timeout.as_secs()
                        )),
                    }
                }
                Err(e) => Err(e),
            }
        } else {
            match crate::ui_latency_health::UiLatencyAuditOptions::parse_builtin_args(
                &suite.id,
                &suite.check_cmd[1..],
            ) {
                Ok(mut opts) => {
                    if let Some(cap) = suite.timeout_secs {
                        opts.timeout_secs = opts.timeout_secs.min(cap.max(1));
                    }
                    match tokio::time::timeout(
                        suite_timeout,
                        Box::pin(crate::ui_latency_health::evaluate_ui_latency_health(
                            Some(store),
                            prev_snap,
                            &opts,
                            fallback_url,
                        )),
                    )
                    .await
                    {
                        Ok(Ok(report)) => {
                            // Map transient probe failures (unreachable UI, Chromium launch
                            // failure, or inner/partial CDP timeout) to `SuiteExecOutcome::Err`
                            // so `run_health_suites` preserves open violations, bindings, and
                            // breach streaks instead of treating an unmeasured run as clean.
                            if let Some(unavail) = report.violations.iter().find(|v| {
                                v.gate_id == crate::ui_latency_health::RULE_UI_PROBE_UNAVAILABLE
                            }) {
                                Err(unavail.summary.clone())
                            } else {
                                Ok(report)
                            }
                        }
                        Ok(Err(e)) => Err(e),
                        Err(_) => Err(format!(
                            "health suite '{}' timed out after {}s",
                            suite.id,
                            suite_timeout.as_secs()
                        )),
                    }
                }
                Err(e) => Err(e),
            }
        };

    match report_res.and_then(|mut report| {
        let (failures, metric_failures) =
            evaluate_ratchet_detailed(&mut report, ratchet_path.as_deref())?;
        Ok((report, failures, metric_failures))
    }) {
        Ok((report, ratchet_failures, metric_ratchet_failures)) => SuiteExecOutcome::Ok {
            report,
            ratchet_failures,
            metric_ratchet_failures,
            explicit_baseline_capped: BTreeSet::new(),
            duration_ms: duration_ms(),
        },
        Err(error) => SuiteExecOutcome::Err {
            error,
            duration_ms: duration_ms(),
        },
    }
}

/// Executes the in-process advisory-only `builtin:ecosystem_audit` suite. Never evaluates monotonic
/// ratchets or emits `Error` violations so external feed warnings stay strictly advisory.
async fn execute_builtin_ecosystem_audit_suite(
    suite: &HealthSuiteConfig,
    store: &dyn StoreBackend,
    caller: &Caller,
    config: &crate::ecosystem_audit::EcosystemAuditConfig,
    force: bool,
    now_ms: i64,
    fetcher_override: Option<&dyn crate::ecosystem_audit::EcosystemFeedFetcher>,
) -> SuiteExecOutcome {
    let started = std::time::Instant::now();
    let duration_ms = || started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
    let suite_timeout = Duration::from_secs(
        suite
            .timeout_secs
            .unwrap_or(DEFAULT_HEALTH_CHECK_TIMEOUT_SECS)
            .max(1),
    );
    let expected_report_id = suite
        .report_suite_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&suite.id);
    let mut opts = match crate::ecosystem_audit::EcosystemAuditOptions::parse_builtin_args(
        expected_report_id,
        &suite.check_cmd[1..],
    ) {
        Ok(o) => o,
        Err(error) => {
            return SuiteExecOutcome::Err {
                error,
                duration_ms: duration_ms(),
            };
        }
    };
    opts.now_ms = now_ms;
    opts.force = force;
    let default_fetcher = crate::ecosystem_audit::SafeEcosystemHttp::default();
    let fetcher: &dyn crate::ecosystem_audit::EcosystemFeedFetcher =
        fetcher_override.unwrap_or(&default_fetcher);
    match tokio::time::timeout(
        suite_timeout,
        crate::ecosystem_audit::run_ecosystem_audit_with_fetcher(
            Some(store),
            caller,
            config,
            &opts,
            fetcher,
        ),
    )
    .await
    {
        Ok(Ok(sweep)) => SuiteExecOutcome::Ok {
            report: sweep.health_report,
            ratchet_failures: Vec::new(),
            metric_ratchet_failures: Vec::new(),
            explicit_baseline_capped: BTreeSet::new(),
            duration_ms: duration_ms(),
        },
        Ok(Err(error)) => SuiteExecOutcome::Err {
            error,
            duration_ms: duration_ms(),
        },
        Err(_) => SuiteExecOutcome::Err {
            error: format!(
                "health suite '{}' timed out after {}s",
                suite.id,
                suite_timeout.as_secs()
            ),
            duration_ms: duration_ms(),
        },
    }
}

/// Executes the in-process advisory-only `builtin:feature_map_audit` suite. Triage bindings are
/// owned exclusively by the `kind = "feature_map"` [`crate::source::FlywheelSource`] adapter.
async fn execute_builtin_feature_map_audit_suite(
    suite: &HealthSuiteConfig,
    default_cwd: Option<&Path>,
) -> SuiteExecOutcome {
    let started = std::time::Instant::now();
    let duration_ms = || started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
    let suite_timeout = Duration::from_secs(
        suite
            .timeout_secs
            .unwrap_or(DEFAULT_HEALTH_CHECK_TIMEOUT_SECS)
            .max(1),
    );
    let expected_report_id = suite
        .report_suite_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&suite.id)
        .to_string();
    let opts = match crate::feature_map::FeatureMapAuditOptions::parse_builtin_args(
        &expected_report_id,
        &suite.check_cmd[1..],
    ) {
        Ok(o) => o,
        Err(error) => {
            return SuiteExecOutcome::Err {
                error,
                duration_ms: duration_ms(),
            };
        }
    };
    let repo_root = opts
        .repo_root
        .or_else(|| default_cwd.map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));
    let manifest_path = opts.manifest_path;
    let overlay_paths = opts.overlay_paths;
    let fut = tokio::task::spawn_blocking(move || {
        crate::feature_map::load_and_audit_feature_map(&repo_root, &manifest_path, &overlay_paths)
            .map(|audit| audit.to_health_report(&expected_report_id))
    });
    match tokio::time::timeout(suite_timeout, fut).await {
        Ok(Ok(Ok(report))) => SuiteExecOutcome::Ok {
            report,
            ratchet_failures: Vec::new(),
            metric_ratchet_failures: Vec::new(),
            explicit_baseline_capped: BTreeSet::new(),
            duration_ms: duration_ms(),
        },
        Ok(Ok(Err(error))) => SuiteExecOutcome::Err {
            error,
            duration_ms: duration_ms(),
        },
        Ok(Err(err)) => SuiteExecOutcome::Err {
            error: format!("feature-map audit worker failed: {err}"),
            duration_ms: duration_ms(),
        },
        Err(_) => SuiteExecOutcome::Err {
            error: format!(
                "health suite '{}' timed out after {}s",
                suite.id,
                suite_timeout.as_secs()
            ),
            duration_ms: duration_ms(),
        },
    }
}

/// Returns `true` when at least one enabled `gate == "blocking"` health suite is configured.
pub fn has_enabled_blocking_health_gates(config: &FlywheelConfig) -> bool {
    config.enabled
        && config.health.enabled
        && config
            .health
            .suites
            .iter()
            .any(|s| s.enabled && s.gate == HealthGateMode::Blocking)
}

/// Pure O(1) in-Store validator for [`crate::landing_gate::LandingGate`] inside
/// `store.commit.before`. Reads persisted `flywheel_health_snapshot:<suite_id>` nodes via
/// `StateFn` and fails closed on missing/corrupt snapshots, command errors, or monotonic
/// ratchet regressions — NEVER spawning external subprocesses while `StoreHooks::commit_gate`
/// is held.
pub async fn check_blocking_health_snapshots(
    config: &FlywheelConfig,
    sf: &impromptu_core::StateFn,
) -> Result<(), String> {
    if !has_enabled_blocking_health_gates(config) {
        return Ok(());
    }
    let mut errors = Vec::new();
    for suite in config
        .health
        .suites
        .iter()
        .filter(|s| s.enabled && s.gate == HealthGateMode::Blocking)
    {
        let node_id = health_snapshot_node_id(&suite.id);
        let raw = sf(format!("node:{node_id}")).await?;
        let Some(val) = raw else {
            errors.push(format!(
                "[{}] missing health snapshot '{node_id}' (run flywheel_health_run before closing tasks as status:done)",
                suite.id
            ));
            continue;
        };
        let node: Node = match serde_json::from_value(val) {
            Ok(n) => n,
            Err(e) => {
                errors.push(format!(
                    "[{}] invalid health snapshot node '{node_id}': {e}",
                    suite.id
                ));
                continue;
            }
        };
        if node.deleted {
            errors.push(format!(
                "[{}] missing health snapshot '{node_id}' (run flywheel_health_run before closing tasks as status:done)",
                suite.id
            ));
            continue;
        }
        let snap: FlywheelHealthSnapshot = match serde_json::from_value(node.body) {
            Ok(s) => s,
            Err(e) => {
                errors.push(format!(
                    "[{}] corrupt health snapshot '{node_id}': {e}",
                    suite.id
                ));
                continue;
            }
        };
        if snap.suite_id != suite.id {
            errors.push(format!(
                "[{}] mismatched health snapshot '{node_id}': found suite_id '{}'",
                suite.id, snap.suite_id
            ));
            continue;
        }
        if let Some(err) = snap
            .last_error
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            errors.push(format!("[{}] {err}", suite.id));
        } else if !snap.ratchet_failures.is_empty() {
            let preview: Vec<&str> = snap
                .ratchet_failures
                .iter()
                .map(String::as_str)
                .take(MAX_RATCHET_PREVIEW_FAILURES)
                .collect();
            errors.push(format!("[{}] {}", suite.id, preview.join("; ")));
        } else if !snap.ratchet_ok {
            errors.push(format!(
                "[{}] health ratchet failed (status='{}')",
                suite.id, snap.last_status
            ));
        } else if matches!(
            snap.last_status.trim().to_ascii_lowercase().as_str(),
            "fail" | "error"
        ) {
            let detail =
                summarize_run_failure(&[], &[], &snap.open_violations).unwrap_or_else(|| {
                    format!(
                        "health suite '{}' reported status='{}'",
                        suite.id, snap.last_status
                    )
                });
            errors.push(format!("[{}] {detail}", suite.id));
        } else if let Some(uncapped) = snap.open_violations.iter().find(|v| {
            v.severity == HealthSeverity::Error
                && !policy::infer_baseline_capped_in_suite(
                    &v.gate_id,
                    v.severity,
                    v.baseline_capped,
                    Some(&snap.last_status),
                    v.binding_id.is_some(),
                    &snap.metrics,
                    snap.ratchet_ok,
                )
        }) {
            let gid = uncapped.gate_id.trim();
            let detail = if gid.is_empty() {
                uncapped.summary.clone()
            } else {
                format!("{gid}: {}", uncapped.summary)
            };
            errors.push(format!("[{}] {detail}", suite.id));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "blocking health ratchet failed: {}",
            errors.join(" | ")
        ))
    }
}

/// Runs all enabled `gate == "blocking"` health suites concurrently outside any Store commit
/// hook, failing closed on non-zero exit, timeout, malformed JSON, or monotonic ratchet
/// regression. Must NEVER be invoked from `store.commit.before` / `store.commit.after`.
pub async fn run_blocking_health_gates(config: &FlywheelConfig) -> Result<(), String> {
    run_blocking_health_gates_for_workspace(config, None, &[])
        .await
        .map(|_| ())
}

/// Runs enabled `gate == "blocking"` health suites against an optional staged integration
/// `workspace_override` (filtering by `touched_files` when non-empty and the suite declares
/// `trigger_paths`). Executes strictly outside `StoreHooks::commit_gate` (e.g. during
/// pre-submit stack verification in [`crate::merge_train`]). Returns the number of suites run.
pub async fn run_blocking_health_gates_for_workspace(
    config: &FlywheelConfig,
    workspace_override: Option<&Path>,
    touched_files: &[String],
) -> Result<usize, String> {
    if !config.enabled || !config.health.enabled {
        return Ok(0);
    }
    let blocking_suites: Vec<HealthSuiteConfig> = config
        .health
        .suites
        .iter()
        .filter(|s| s.enabled && s.gate == HealthGateMode::Blocking)
        .filter(|s| {
            touched_files.is_empty()
                || s.trigger_paths.is_empty()
                || !suite_matching_paths(s, touched_files).is_empty()
        })
        .cloned()
        .collect();
    if blocking_suites.is_empty() {
        return Ok(0);
    }
    let suite_count = blocking_suites.len();

    let mut set = tokio::task::JoinSet::new();
    let warn_pct = config.health.ratchet_warn_pct;
    for mut suite in blocking_suites {
        let default_cwd = match workspace_override {
            Some(ws) => match suite
                .working_dir
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                None => Some(ws.to_path_buf()),
                Some(wd) => {
                    let p = Path::new(wd);
                    if p.is_relative() {
                        let joined = ws.join(p);
                        suite.working_dir = Some(joined.display().to_string());
                        Some(joined)
                    } else {
                        Some(p.to_path_buf())
                    }
                }
            },
            None => resolve_suite_cwd(&suite, config),
        };
        let timeout = Duration::from_secs(
            suite
                .timeout_secs
                .unwrap_or(BLOCKING_HEALTH_GATE_TIMEOUT_SECS)
                .clamp(1, MAX_BLOCKING_HEALTH_GATE_TIMEOUT_SECS),
        );
        set.spawn(async move {
            let sid = suite.id.clone();
            let outcome =
                execute_health_suite(&suite, default_cwd.as_deref(), Some(timeout), warn_pct).await;
            (sid, outcome)
        });
    }

    let mut errors = Vec::new();
    while let Some(joined) = set.join_next().await {
        match joined {
            Err(e) => errors.push(format!("blocking health suite task panic: {e}")),
            Ok((sid, SuiteExecOutcome::Err { error, .. })) => {
                errors.push(format!("[{sid}] {error}"));
            }
            Ok((
                sid,
                SuiteExecOutcome::Ok {
                    report,
                    ratchet_failures,
                    metric_ratchet_failures,
                    explicit_baseline_capped,
                    ..
                },
            )) => {
                if !ratchet_failures.is_empty() {
                    let preview: Vec<String> = ratchet_failures
                        .into_iter()
                        .take(MAX_RATCHET_PREVIEW_FAILURES)
                        .collect();
                    errors.push(format!("[{sid}] {}", preview.join("; ")));
                } else if report.status == HealthStatus::Fail {
                    errors.push(format!(
                        "[{sid}] health suite '{sid}' reported status='fail'"
                    ));
                } else {
                    let ratchet_ok = metric_ratchet_failures.is_empty();
                    let status_str = report.status.as_str();
                    if let Some(uncapped) = report.violations.iter().find(|v| {
                        v.severity == HealthSeverity::Error
                            && !policy::infer_baseline_capped_in_suite(
                                &v.gate_id,
                                v.severity,
                                explicit_baseline_capped.contains(&v.fingerprint),
                                Some(status_str),
                                false,
                                &report.metrics,
                                ratchet_ok,
                            )
                    }) {
                        let gid = uncapped.gate_id.trim();
                        let detail = if gid.is_empty() {
                            uncapped.summary.clone()
                        } else {
                            format!("{gid}: {}", uncapped.summary)
                        };
                        errors.push(format!("[{sid}] {detail}"));
                    }
                }
            }
        }
    }

    if errors.is_empty() {
        Ok(suite_count)
    } else {
        errors.sort();
        Err(format!(
            "blocking health ratchet failed: {}",
            errors.join(" | ")
        ))
    }
}

/// Compact historical point persisted inside [`FlywheelHealthSnapshot`] for scorecard run history.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HealthHistoryPoint {
    pub ts_ms: i64,
    pub status: String,
    pub ratchet_ok: bool,
    pub violation_count: usize,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promoted_rev: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity_counts: Option<HealthSeverityCounts>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metric_values: BTreeMap<String, f64>,
}

/// Active fingerprinted violation state tracked across runs to guarantee 0 finding storms while
/// supporting clean resolution and fresh re-introduction (`occ-N`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActiveViolationState {
    pub fingerprint: String,
    #[serde(default)]
    pub gate_id: String,
    pub severity: HealthSeverity,
    pub summary: String,
    #[serde(default)]
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    pub first_seen_ms: i64,
    pub last_seen_ms: i64,
    pub occurrence: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding_id: Option<String>,
    #[serde(default)]
    pub baseline_capped: bool,
}

/// Durable per-suite Store snapshot (`flywheel_health_snapshot` tag, ID `flywheel_health_snapshot:<id>`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FlywheelHealthSnapshot {
    pub suite_id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub kind: HealthSuiteKind,
    pub gate: HealthGateMode,
    pub last_run_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_trigger: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_promoted_rev: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_relevant_rev: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_relevant_at_ms: Option<i64>,
    pub last_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub has_ratchet: bool,
    pub ratchet_ok: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ratchet_failures: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ratchet_binding_id: Option<String>,
    #[serde(default)]
    pub metrics: Vec<HealthMetric>,
    #[serde(default)]
    pub open_violations: Vec<ActiveViolationState>,
    #[serde(default)]
    pub resolved_fingerprints: BTreeMap<String, u64>,
    #[serde(default)]
    pub history: Vec<HealthHistoryPoint>,
}

fn empty_snapshot(
    suite: &HealthSuiteConfig,
    now_ms: i64,
    status: String,
    ratchet_ok: bool,
) -> FlywheelHealthSnapshot {
    FlywheelHealthSnapshot {
        suite_id: suite.id.clone(),
        label: suite.display_label().to_string(),
        description: suite.display_description().map(str::to_string),
        kind: suite.kind,
        gate: suite.gate,
        last_run_at_ms: now_ms,
        last_duration_ms: None,
        last_trigger: None,
        last_revision: None,
        last_promoted_rev: None,
        last_relevant_rev: None,
        last_relevant_at_ms: None,
        last_status: status,
        last_error: None,
        has_ratchet: suite_has_ratchet(suite.ratchet_file.as_deref(), &[]),
        ratchet_ok,
        ratchet_failures: Vec::new(),
        ratchet_binding_id: None,
        metrics: Vec::new(),
        open_violations: Vec::new(),
        resolved_fingerprints: BTreeMap::new(),
        history: Vec::new(),
    }
}

fn count_violation_severities(violations: &[ActiveViolationState]) -> HealthSeverityCounts {
    let mut counts = HealthSeverityCounts::default();
    for v in violations {
        match v.severity {
            HealthSeverity::Error => counts.error += 1,
            HealthSeverity::Warning => counts.warning += 1,
            HealthSeverity::Info => counts.info += 1,
        }
    }
    counts
}

fn summarize_run_failure(
    metric_failures: &[String],
    ratchet_failures: &[String],
    violations: &[ActiveViolationState],
) -> Option<String> {
    if let Some(first) = metric_failures.first() {
        return truncate_single_line(first, MAX_HISTORY_SUMMARY_CHARS);
    }
    if let Some(err_v) = violations
        .iter()
        .find(|v| v.severity == HealthSeverity::Error)
    {
        let gate = err_v.gate_id.trim();
        let raw = if gate.is_empty() {
            err_v.summary.clone()
        } else {
            format!("{gate}: {}", err_v.summary)
        };
        return truncate_single_line(&raw, MAX_HISTORY_SUMMARY_CHARS);
    }
    ratchet_failures
        .first()
        .and_then(|s| truncate_single_line(s, MAX_HISTORY_SUMMARY_CHARS))
}

fn read_latest_promoted_rev(store: &dyn StoreBackend) -> Option<u64> {
    let key = crate::promote_train::STATE_PROMOTE_TRAIN_KEY;
    let nodes = store
        .node_query(NodeQuery {
            owner: None,
            tags: vec!["state".into(), "flywheel".into()],
            limit: Some(MAX_PROMOTE_STATE_NODES),
            ..Default::default()
        })
        .ok()?;
    nodes
        .into_iter()
        .filter(|n| {
            !n.deleted
                && n.id
                    .strip_suffix(key)
                    .is_some_and(|prefix| prefix.ends_with(':'))
        })
        .max_by(|a, b| {
            (a.updated_at, a.version, a.id.as_str()).cmp(&(b.updated_at, b.version, b.id.as_str()))
        })
        .and_then(|n| n.body.get("last_promoted_rev").and_then(Value::as_u64))
        .filter(|&rev| rev > 0)
}

pub fn health_snapshot_node_id(suite_id: &str) -> String {
    format!("{FLYWHEEL_HEALTH_SNAPSHOT_PREFIX}{}", suite_id.trim())
}

pub fn load_health_snapshots(store: &dyn StoreBackend) -> Result<Vec<FlywheelHealthSnapshot>, String> {
    let nodes = store.node_query(NodeQuery {
        owner: None,
        tags: vec![FLYWHEEL_HEALTH_SNAPSHOT_TAG.into()],
        limit: None,
        ..Default::default()
    })?;
    let mut out = Vec::with_capacity(nodes.len());
    for node in nodes {
        if node.deleted {
            continue;
        }
        if let Ok(snap) = serde_json::from_value::<FlywheelHealthSnapshot>(node.body) {
            out.push(snap);
        }
    }
    Ok(out)
}

fn load_snapshot_node(
    store: &dyn StoreBackend,
    suite_id: &str,
) -> Result<Option<(Node, FlywheelHealthSnapshot)>, String> {
    let id = health_snapshot_node_id(suite_id);
    let Some(node) = store.node_get(&id)? else {
        return Ok(None);
    };
    if node.deleted {
        return Ok(None);
    }
    let snap = serde_json::from_value::<FlywheelHealthSnapshot>(node.body.clone())
        .map_err(|e| format!("decode health snapshot '{id}': {e}"))?;
    Ok(Some((node, snap)))
}

fn commit_snapshot_cas(
    store: &dyn StoreBackend,
    caller: &Caller,
    snap: &FlywheelHealthSnapshot,
    expected_version: Option<u64>,
    emit_trace: Option<Value>,
) -> Result<(), String> {
    let id = health_snapshot_node_id(&snap.suite_id);
    let body = serde_json::to_value(snap).map_err(|e| format!("encode health snapshot: {e}"))?;
    let tags = vec![
        FLYWHEEL_HEALTH_SNAPSHOT_TAG.to_string(),
        format!("suite:{}", snap.suite_id),
        format!("kind:{}", snap.kind.as_str()),
        format!("gate:{}", snap.gate.as_str()),
        format!("status:{}", snap.last_status),
    ];
    let preconditions: Vec<Precondition> = expected_version
        .into_iter()
        .map(|expected| Precondition::NodeVersion {
            id: id.clone(),
            expected,
        })
        .collect();
    let mut ops = vec![CommitOp::PutNode {
        id: Some(id.clone()),
        tags,
        owner: caller.principal.clone(),
        body,
    }];
    if let Some(payload) = emit_trace {
        ops.push(CommitOp::EmitEvent {
            kind: EVENT_TRACE_FLYWHEEL_HEALTH.to_string(),
            actor: caller.principal.clone(),
            target: id,
            payload,
        });
    }
    store
        .commit_as(caller, &preconditions, &ops)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Request payload for `flywheel/health_run` RPC and `flywheel_health_run` tool.
#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(default)]
pub struct HealthRunReq {
    pub suite_id: Option<String>,
    pub only_due: bool,
    pub force: bool,
    pub changed_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[schemars(skip)]
    pub path_changed_at_ms: BTreeMap<String, i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub store_path: Option<String>,
}

/// Per-suite outcome in [`HealthRunReport`].
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct HealthSuiteRunResult {
    pub suite_id: String,
    pub status: String,
    pub display_status: HealthDisplayStatus,
    pub has_ratchet: bool,
    pub ratchet_ok: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ratchet_failures: Vec<String>,
    pub metrics_count: usize,
    pub violations_count: usize,
    pub triage_emitted: usize,
    pub triage_resolved: usize,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Aggregate result of [`run_health_suites`].
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct HealthRunReport {
    pub suites_run: usize,
    pub triage_emitted: usize,
    pub triage_resolved: usize,
    pub failures: usize,
    pub results: Vec<HealthSuiteRunResult>,
}

fn can_emit_triage_bindings(caller: &Caller) -> bool {
    is_human_principal(&caller.principal) || caller.principal.eq_ignore_ascii_case("store")
}

const MAX_GROUPED_FINDINGS_IN_BODY: usize = 25;
const MAX_GROUPED_FILE_SCOPES: usize = 64;
const RATCHET_OCC_KEY: &str = "ratchet:__metric_ratchet__";
const RATCHET_OPEN_OCC_KEY: &str = "ratchet_open:__metric_ratchet__";

fn normalized_rule_id(suite: &HealthSuiteConfig, gate_id: &str) -> String {
    let trimmed = gate_id.trim();
    if trimmed.is_empty() {
        suite.id.clone()
    } else {
        trimmed.to_string()
    }
}

fn rule_occ_key(rule_id: &str) -> String {
    format!("rule:{rule_id}")
}

fn compute_health_item_rev_fp(
    suite_id: &str,
    group_key: &str,
    occurrence: u64,
    title: &str,
    body: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(suite_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(group_key.as_bytes());
    hasher.update(b"\0");
    hasher.update(occurrence.to_string().as_bytes());
    hasher.update(b"\0");
    hasher.update(title.as_bytes());
    hasher.update(b"\0");
    hasher.update(body.as_bytes());
    format!("health:{:x}", hasher.finalize())
}

/// Builds a single grouped Human Triage proposal for all `error` findings sharing
/// `(suite.id, rule_id)` (at most 1 card per rule per suite, listing affected files).
fn build_grouped_health_rule_source_item(
    suite: &HealthSuiteConfig,
    rule_id: &str,
    violations: &[&HealthViolation],
    occurrence: u64,
    now_ms: i64,
) -> SourceItem {
    let first = violations[0];
    let count = violations.len();
    let source_name = format!("health:{}", suite.id);
    let source_item_id = format!("{}:rule:{rule_id}:occ-{occurrence}", suite.id);
    let dedup_key = format!("health:{}:rule:{rule_id}", suite.id);

    let mut unique_paths = BTreeSet::new();
    for v in violations {
        let p = v.path.trim();
        if !p.is_empty() {
            unique_paths.insert(p.to_string());
        }
    }
    let file_scopes: Vec<String> = unique_paths
        .iter()
        .take(MAX_GROUPED_FILE_SCOPES)
        .cloned()
        .collect();

    let title = if count == 1 {
        let friendly_path = crate::triage_context::humanize_store_path_label(&first.path);
        let loc_suffix = match (friendly_path.is_empty(), first.line) {
            (false, Some(line)) => format!(" ({friendly_path}:{line})"),
            (false, None) => format!(" ({friendly_path})"),
            (true, _) => String::new(),
        };
        format!(
            "[health:{}/{rule_id}] {}{loc_suffix}",
            suite.id,
            first.summary.trim()
        )
    } else {
        crate::triage_context::format_grouped_health_title(
            &suite.id,
            rule_id,
            count,
            &unique_paths,
            &first.summary,
        )
    };

    let mut body_parts = vec![format!(
        "Suite: `{}` ({})\nGate: `{rule_id}`\nSeverity: `error`\nFindings: `{count}` (occurrence #{occurrence})",
        suite.id,
        suite.kind.as_str(),
    )];
    if count == 1 {
        body_parts.push(format!("Fingerprint: `{}`", first.fingerprint));
        if !first.path.trim().is_empty() {
            let loc = match first.line {
                Some(l) => format!("{}:{l}", first.path.trim()),
                None => first.path.trim().to_string(),
            };
            body_parts.push(format!("Location: `{loc}`"));
        }
        if !first.detail.trim().is_empty() {
            body_parts.push(format!("Detail:\n{}", first.detail.trim()));
        }
    } else {
        let mut lines = Vec::new();
        for v in violations.iter().take(MAX_GROUPED_FINDINGS_IN_BODY) {
            let loc = match (v.path.trim().is_empty(), v.line) {
                (false, Some(l)) => format!("`{}:{l}` — ", v.path.trim()),
                (false, None) => format!("`{}` — ", v.path.trim()),
                (true, _) => String::new(),
            };
            lines.push(format!("- {loc}{}", v.summary.trim()));
            if let Some(d) = truncate_single_line(&v.detail, 240) {
                lines.push(format!("  {d}"));
            }
        }
        if count > MAX_GROUPED_FINDINGS_IN_BODY {
            lines.push(format!(
                "- … and {} more findings under `{rule_id}`",
                count - MAX_GROUPED_FINDINGS_IN_BODY
            ));
        }
        body_parts.push(format!("Affected findings:\n{}", lines.join("\n")));
    }
    let body = body_parts.join("\n\n");
    let group_key = rule_occ_key(rule_id);
    let rev_fp = compute_health_item_rev_fp(&suite.id, &group_key, occurrence, &title, &body);
    let fingerprints: Vec<&str> = violations
        .iter()
        .take(MAX_GROUPED_FILE_SCOPES)
        .map(|v| v.fingerprint.as_str())
        .collect();

    let mut item = SourceItem {
        source_name: source_name.clone(),
        source_item_id,
        dedup_key,
        item_kind: SourceItemKind::Custom("health_finding".to_string()),
        author: source_name,
        trusted_author: true,
        title,
        body,
        url: None,
        labels: vec![
            "health".to_string(),
            format!("suite:{}", suite.id),
            format!("gate:{rule_id}"),
            "severity:error".to_string(),
        ],
        file_scopes,
        revision_fingerprint: rev_fp,
        head_sha: None,
        snapshot_id: None,
        priority: HealthSeverity::Error.priority(),
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
        metadata: json!({
            "health_suite_id": suite.id,
            "health_kind": suite.kind.as_str(),
            "gate_id": rule_id,
            "rule_id": rule_id,
            "finding_count": count,
            "fingerprint": first.fingerprint,
            "fingerprints": fingerprints,
            "occurrence": occurrence,
            "severity": "error",
            "path": first.path,
            "line": first.line,
        }),
    };
    crate::triage_context::attach_source_item_context(&mut item, Some(suite), Some(violations));
    item
}

/// Builds a single grouped Human Triage proposal for metric ratchet breaches on a `triage` suite.
fn build_ratchet_breach_source_item(
    suite: &HealthSuiteConfig,
    failures: &[String],
    occurrence: u64,
    now_ms: i64,
) -> SourceItem {
    let source_name = format!("health:{}", suite.id);
    let source_item_id = format!("{}:ratchet:occ-{occurrence}", suite.id);
    let dedup_key = format!("health:{}:ratchet", suite.id);
    let count = failures.len();
    let title = if count == 1 {
        format!("[health:{}/RATCHET] {}", suite.id, failures[0].trim())
    } else {
        format!(
            "[health:{}/RATCHET] {count} ratchet regressions: {}",
            suite.id,
            failures[0].trim()
        )
    };
    let bullets: Vec<String> = failures
        .iter()
        .take(MAX_GROUPED_FINDINGS_IN_BODY)
        .map(|f| format!("- {}", f.trim()))
        .collect();
    let body = format!(
        "Suite: `{}` ({})\nGate: `RATCHET`\nSeverity: `error`\nRegressions: `{count}` (occurrence #{occurrence})\n\n{}",
        suite.id,
        suite.kind.as_str(),
        bullets.join("\n")
    );
    let rev_fp = compute_health_item_rev_fp(&suite.id, RATCHET_OCC_KEY, occurrence, &title, &body);
    let file_scopes = suite
        .ratchet_file
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| vec![s.to_string()])
        .unwrap_or_default();

    let mut item = SourceItem {
        source_name: source_name.clone(),
        source_item_id,
        dedup_key,
        item_kind: SourceItemKind::Custom("health_finding".to_string()),
        author: source_name,
        trusted_author: true,
        title,
        body,
        url: None,
        labels: vec![
            "health".to_string(),
            format!("suite:{}", suite.id),
            "gate:RATCHET".to_string(),
            "severity:error".to_string(),
        ],
        file_scopes,
        revision_fingerprint: rev_fp,
        head_sha: None,
        snapshot_id: None,
        priority: HealthSeverity::Error.priority(),
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
        metadata: json!({
            "health_suite_id": suite.id,
            "health_kind": suite.kind.as_str(),
            "gate_id": "RATCHET",
            "rule_id": "RATCHET",
            "finding_count": count,
            "fingerprint": RATCHET_OCC_KEY,
            "occurrence": occurrence,
            "severity": "error",
        }),
    };
    crate::triage_context::attach_source_item_context(&mut item, Some(suite), None);
    item
}

fn snapshot_has_unbound_triage_breach(snap: &FlywheelHealthSnapshot) -> bool {
    if snap
        .open_violations
        .iter()
        .any(|v| v.severity == HealthSeverity::Error && v.binding_id.is_none())
    {
        return true;
    }
    snap.last_error.is_none()
        && snap
            .resolved_fingerprints
            .contains_key(RATCHET_OPEN_OCC_KEY)
        && snap.ratchet_binding_id.is_none()
}

fn due_suite_trigger(
    suite: &HealthSuiteConfig,
    prev: Option<&FlywheelHealthSnapshot>,
    req: &HealthRunReq,
    ctx: &policy::HealthStoreContext,
    emit_triage: bool,
    now_ms: i64,
) -> Option<HealthRunTrigger> {
    // Populate initial snapshot on cold boot for `blocking` suites out-of-band so
    // `LandingGate::on_before` has a fresh O(1) Store snapshot without running subprocesses.
    if suite.gate == HealthGateMode::Blocking && prev.is_none() {
        return Some(HealthRunTrigger::Initial);
    }
    // Only backfill missing bindings for actionable `error` violations or metric ratchet
    // breaches — baseline `warning`/`info` findings stay on the read-only scorecard with
    // `binding_id: None` and must never cause 60s re-run loops.
    if emit_triage
        && suite.gate == HealthGateMode::Triage
        && prev.is_some_and(snapshot_has_unbound_triage_breach)
    {
        return Some(HealthRunTrigger::TriageBackfill);
    }
    let last_run_at_ms = prev.map(|p| p.last_run_at_ms);
    let last_promoted_rev = prev.and_then(|p| p.last_promoted_rev);

    // Debounced (`60s`) post-fix recheck (`OD-8`): coalesce rapid promotions of fixes linked to
    // this suite's `Accepted` bindings and fire once `now_ms - fix_promoted_at_ms >= 60s`.
    let (fix_promoted, fix_promoted_at_ms, _, _) =
        policy::detect_fix_promoted_since_run(&suite.id, last_run_at_ms, last_promoted_rev, ctx);
    let mut fix_debouncing = false;
    if fix_promoted {
        let elapsed = fix_promoted_at_ms.map_or(POST_FIX_RECHECK_DEBOUNCE_MS, |t| now_ms - t);
        if elapsed >= POST_FIX_RECHECK_DEBOUNCE_MS {
            return Some(HealthRunTrigger::PostFixRecheck);
        }
        fix_debouncing = true;
    }

    if !fix_debouncing {
        for matched_path in suite_matching_paths(suite, &req.changed_paths) {
            let changed_at = req
                .path_changed_at_ms
                .get(matched_path)
                .copied()
                .unwrap_or(now_ms);
            if last_run_at_ms.is_none_or(|last| changed_at > last) {
                return Some(HealthRunTrigger::PathChange);
            }
        }
        if !suite.trigger_paths.is_empty() {
            let (rel_rev, rel_at) =
                policy::resolve_last_relevant_promotion(&suite.trigger_paths, prev, ctx);
            let behind = match (rel_rev, last_promoted_rev) {
                (Some(rel), Some(last)) => rel > last,
                (Some(_), None) => match (rel_at, last_run_at_ms) {
                    (Some(rt), Some(lt)) => rt > lt,
                    (Some(_), None) => true,
                    (None, _) => false,
                },
                (None, _) => false,
            };
            if behind {
                return Some(HealthRunTrigger::PathChange);
            }
        }
    }
    if let Some(ref cron) = suite.schedule_cron {
        let now_min = now_ms.div_euclid(60_000);
        match last_run_at_ms {
            None => {
                if cron_matches_utc_minute(cron, now_ms).unwrap_or(false) {
                    return Some(HealthRunTrigger::Schedule);
                }
            }
            Some(last) => {
                let last_min = last.div_euclid(60_000);
                if now_min > last_min {
                    let start_min = last_min + 1;
                    // Bound scan to at most 7 days (10,080 minutes) so missed windows after
                    // restarts or >60s poll ticks fire once without unbounded loops.
                    let scan_start = start_min.max(now_min - 10_080 + 1);
                    for m in scan_start..=now_min {
                        if cron_matches_utc_minute(cron, m * 60_000).unwrap_or(false) {
                            return Some(HealthRunTrigger::Schedule);
                        }
                    }
                }
            }
        }
    }
    None
}

fn build_health_triage_binding(
    config: &FlywheelConfig,
    item: &SourceItem,
    triage_mode: &TriageMode,
    default_executor: Option<&str>,
    now_ms: i64,
) -> FlywheelBinding {
    if matches!(triage_mode, TriageMode::Auto) {
        match crate::triage::classify_self_auto_triage_risk(
            &crate::triage::SelfAutoTriageInput::from_source_item(item, config, default_executor),
        ) {
            crate::triage::SelfAutoTriageRisk::LowRisk => {
                let triage = FlywheelTriage::evaluate_initial(&TriageMode::Auto, item, now_ms);
                let mut binding =
                    FlywheelBinding::from_source_item(item, triage, default_executor, now_ms);
                binding.priority = crate::triage::clamp_auto_self_priority(binding.priority);
                binding.execution_phase = ExecutionPhase::Queued;
                if let Some(obj) = binding.metadata.as_object_mut() {
                    obj.remove(crate::triage::AUTO_TRIAGE_HOLD_REASON_KEY);
                }
                binding
            }
            crate::triage::SelfAutoTriageRisk::Hold { reason } => {
                let triage = FlywheelTriage::evaluate_initial(&TriageMode::Manual, item, now_ms);
                let mut binding =
                    FlywheelBinding::from_source_item(item, triage, default_executor, now_ms);
                if !binding.metadata.is_object() {
                    binding.metadata = Value::Object(serde_json::Map::new());
                }
                if let Some(obj) = binding.metadata.as_object_mut() {
                    obj.insert(
                        crate::triage::AUTO_TRIAGE_HOLD_REASON_KEY.to_string(),
                        Value::String(reason),
                    );
                }
                binding
            }
        }
    } else {
        let triage = FlywheelTriage::evaluate_initial(triage_mode, item, now_ms);
        FlywheelBinding::from_source_item(item, triage, default_executor, now_ms)
    }
}

struct HealthTriageEmitCtx<'a> {
    config: &'a FlywheelConfig,
    triage_mode: &'a TriageMode,
    default_executor: Option<&'a str>,
    now_ms: i64,
}

fn reset_reused_binding_clean_state(metadata: &mut Value, orig_occ: Option<u64>, now_ms: i64) {
    if !metadata.is_object() {
        *metadata = Value::Object(serde_json::Map::new());
    }
    if let Some(obj) = metadata.as_object_mut() {
        if let Some(occ) = orig_occ {
            obj.insert("occurrence".into(), json!(occ));
        }
        obj.remove("health_resolved");
        obj.remove("resolved_at_ms");
        obj.remove("last_clean_run_at_ms");
        obj.remove("auto_resolve_reason");
        obj.remove("resolved_rev");
        obj.insert("consecutive_clean_runs".into(), json!(0));
        obj.insert("last_seen_at_ms".into(), json!(now_ms));
    }
}

fn ensure_grouped_health_triage_binding(
    store: &dyn StoreBackend,
    caller: &Caller,
    item: &SourceItem,
    emit_ctx: &HealthTriageEmitCtx<'_>,
    emitted_count: &mut usize,
) -> Result<(String, Option<u64>), String> {
    let HealthTriageEmitCtx {
        config,
        triage_mode,
        default_executor,
        now_ms,
    } = *emit_ctx;
    let mut bid = binding_node_id(&item.source_name, &item.source_item_id);
    let mut reused_by_dedup = false;
    let mut kept_occ: Option<u64> = None;
    let direct = load_binding_node(store, &bid)?;
    let existing = match direct {
        Some(pair) if !crate::triage::is_dedup_tombstone(&pair.1) => Some(pair),
        tombstone_or_none => {
            // Reuse any still-live binding sharing `dedup_key` (e.g. an earlier `:occ-1`
            // `EFF-UI-07` binding still open when a rule flaps to `:occ-2`, or when `:occ-2` was
            // cancelled as a dedup tombstone) instead of minting or pointing at a dead duplicate.
            // If no live binding remains, keep the tombstone so the branch below reopens it via CAS.
            let reused = crate::triage::find_live_binding_by_dedup_key(
                store,
                &item.source_name,
                &item.dedup_key,
                Some(config),
            )?;
            if let Some((_, ref b)) = reused {
                bid = b.binding_id.clone();
                reused_by_dedup = true;
                kept_occ = b.metadata.get("occurrence").and_then(Value::as_u64);
                reused
            } else {
                tombstone_or_none
            }
        }
    };
    match existing {
        None => {
            let binding =
                build_health_triage_binding(config, item, triage_mode, default_executor, now_ms);
            commit_binding_cas(store, caller, &binding, None, None)?;
            *emitted_count += 1;
        }
        Some((bnode, mut binding)) => {
            // Re-open if previously cancelled as a dedup tombstone (with no live binding left) or
            // auto-closed by a temporary `triage` -> `advisory`/disabled demotion while still
            // unapproved (`Pending`/`Deferred`), without overriding any human `Accepted`/`Rejected`
            // decision.
            if crate::triage::is_dedup_tombstone(&binding)
                || (matches!(
                    binding.triage_state,
                    TriageState::Pending { .. } | TriageState::Deferred { .. }
                ) && binding.execution_phase.is_terminal()
                    && binding.metadata.get("health_resolved") == Some(&Value::Bool(true)))
            {
                let reopened = build_health_triage_binding(
                    config,
                    item,
                    triage_mode,
                    default_executor,
                    now_ms,
                );
                commit_binding_cas(store, caller, &reopened, Some(bnode.version), None)?;
                *emitted_count += 1;
            } else if matches!(binding.triage_state, TriageState::Pending { .. })
                && !binding.execution_phase.is_terminal()
                && (reused_by_dedup || binding.revision_fingerprint != item.revision_fingerprint)
            {
                // Refresh grouped file list/summary in place while still untriaged without
                // creating a duplicate card or overriding any human decision.
                binding.title = item.title.clone();
                binding.body = item.body.clone();
                binding.file_scopes = item.file_scopes.clone();
                binding.revision_fingerprint = item.revision_fingerprint.clone();
                binding.metadata = item.metadata.clone();
                if reused_by_dedup {
                    binding.execution_phase = ExecutionPhase::AwaitingTriage;
                    reset_reused_binding_clean_state(&mut binding.metadata, kept_occ, now_ms);
                }
                if binding.executor_name.is_none() {
                    binding.executor_name = default_executor.map(str::to_string);
                }
                if matches!(triage_mode, TriageMode::Auto) {
                    let eff_exec = binding.executor_name.as_deref().or(default_executor);
                    if let crate::triage::SelfAutoTriageRisk::Hold { reason } =
                        crate::triage::classify_self_auto_triage_risk(
                            &crate::triage::SelfAutoTriageInput::from_binding(
                                &binding, config, eff_exec,
                            ),
                        )
                    {
                        if !binding.metadata.is_object() {
                            binding.metadata = Value::Object(serde_json::Map::new());
                        }
                        if let Some(obj) = binding.metadata.as_object_mut() {
                            obj.insert(
                                crate::triage::AUTO_TRIAGE_HOLD_REASON_KEY.to_string(),
                                Value::String(reason),
                            );
                        }
                    }
                }
                binding.updated_at_ms = now_ms;
                commit_binding_cas(store, caller, &binding, Some(bnode.version), None)?;
            } else if reused_by_dedup && !binding.execution_phase.is_terminal() {
                // Keep snooze/audit/acceptance intact when a held-open `Deferred` or live
                // `Accepted` binding re-sights after a clean run, resetting clean-run hysteresis
                // (and refreshing finding pointers on `Deferred` bindings, matching
                // `triage_reconcile`).
                if matches!(binding.triage_state, TriageState::Deferred { .. }) {
                    binding.execution_phase = ExecutionPhase::AwaitingTriage;
                    binding.file_scopes = item.file_scopes.clone();
                    if !binding.metadata.is_object() {
                        binding.metadata = Value::Object(serde_json::Map::new());
                    }
                    if let Some(obj) = binding.metadata.as_object_mut() {
                        for key in [
                            "fingerprints",
                            "fingerprint",
                            "finding_count",
                            "context",
                            "path",
                            "line",
                        ] {
                            match item.metadata.get(key) {
                                Some(v) => {
                                    obj.insert(key.into(), v.clone());
                                }
                                None => {
                                    obj.remove(key);
                                }
                            }
                        }
                    }
                }
                reset_reused_binding_clean_state(&mut binding.metadata, kept_occ, now_ms);
                binding.updated_at_ms = now_ms;
                commit_binding_cas(store, caller, &binding, Some(bnode.version), None)?;
            }
        }
    }
    Ok((bid, kept_occ))
}

fn close_resolved_health_binding_with_receipt(
    store: &dyn StoreBackend,
    caller: &Caller,
    bnode: &Node,
    mut binding: FlywheelBinding,
    now_ms: i64,
    promoted_rev: Option<u64>,
    trigger: Option<HealthRunTrigger>,
) -> Result<bool, String> {
    if matches!(
        binding.triage_state,
        TriageState::Pending { .. } | TriageState::Deferred { .. }
    ) && !binding.execution_phase.is_terminal()
    {
        binding.execution_phase = ExecutionPhase::Landed;
        binding.updated_at_ms = now_ms;
        if let Some(obj) = binding.metadata.as_object_mut() {
            obj.insert("health_resolved".into(), Value::Bool(true));
            obj.insert("resolved_at_ms".into(), json!(now_ms));
            if let Some(rev) = promoted_rev {
                obj.insert("resolved_rev".into(), json!(rev));
            }
            if let Some(t) = trigger {
                obj.insert("resolved_by_trigger".into(), json!(t.as_str()));
            }
        }
        commit_binding_cas(store, caller, &binding, Some(bnode.version), None)?;
        return Ok(true);
    }
    // When an `Accepted` fix task has promoted and a clean suite recheck confirms the finding
    // cleared, close the binding's execution phase as `Landed` with an explicit resolution
    // receipt (never touching `Accepted` bindings whose tasks are still active or unpromoted).
    if trigger.is_some()
        && matches!(binding.triage_state, TriageState::Accepted { .. })
        && binding.metadata.get("health_resolved") != Some(&Value::Bool(true))
    {
        let fix_promoted = binding
            .execution_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|tid| store.node_get(tid).ok().flatten())
            .filter(|n| !n.deleted)
            .and_then(|n| policy::extract_task_promoted_rev(&n, promoted_rev))
            .or_else(|| {
                let bid = binding.binding_id.trim();
                if bid.is_empty() {
                    return None;
                }
                store
                    .node_query(NodeQuery {
                        owner: None,
                        tags: vec!["task".into()],
                        limit: None,
                        ..Default::default()
                    })
                    .ok()?
                    .into_iter()
                    .filter(|n| {
                        !n.deleted
                            && n.body
                                .get("binding_id")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                == Some(bid)
                    })
                    .filter_map(|n| policy::extract_task_promoted_rev(&n, promoted_rev))
                    .max()
            });
        if let Some(fix_rev) = fix_promoted {
            let was_open = !binding.execution_phase.is_terminal();
            binding.execution_phase = ExecutionPhase::Landed;
            binding.updated_at_ms = now_ms;
            if let Some(obj) = binding.metadata.as_object_mut() {
                obj.insert("health_resolved".into(), Value::Bool(true));
                obj.insert("resolved_at_ms".into(), json!(now_ms));
                obj.insert(
                    "resolved_rev".into(),
                    json!(promoted_rev.unwrap_or(fix_rev)),
                );
                obj.insert("fix_promoted_rev".into(), json!(fix_rev));
                if let Some(t) = trigger {
                    obj.insert("resolved_by_trigger".into(), json!(t.as_str()));
                }
            }
            commit_binding_cas(store, caller, &binding, Some(bnode.version), None)?;
            return Ok(was_open);
        }
    }
    Ok(false)
}

fn resolve_suite_store_placeholders(
    suite: &HealthSuiteConfig,
    store: &dyn StoreBackend,
    req: &HealthRunReq,
) -> Result<HealthSuiteConfig, String> {
    if !suite.check_cmd.iter().any(|arg| arg.contains("<store>")) {
        return Ok(suite.clone());
    }
    let resolved = store
        .path()
        .map(|p| p.display().to_string())
        .or_else(|| {
            req.store_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .ok_or_else(|| {
            format!(
                "health suite '{}' requires a file-backed store path to resolve <store>",
                suite.id
            )
        })?;
    if impromptu_core::state::is_remote_store_target(&resolved) {
        return Err(format!(
            "health suite '{}' cannot substitute remote/URI store target '{}' into subprocess <store> argv (use an in-process builtin:* suite)",
            suite.id,
            impromptu_core::state::redact_store_uri(&resolved)
        ));
    }
    let mut out = suite.clone();
    out.check_cmd = out
        .check_cmd
        .into_iter()
        .map(|arg| arg.replace("<store>", &resolved))
        .collect();
    Ok(out)
}

/// Runs matching `[flywheel.health.suites]`, enforces ratchets, updates Store history snapshots,
/// and reconciles fingerprinted `gate = "triage"` findings (emitting new or reopened bindings only
/// when an enabled `kind = "self"` source is active, using its triage mode and executor).
pub async fn run_health_suites(
    store: impl Into<std::sync::Arc<dyn StoreBackend>>,
    caller: &Caller,
    config: &FlywheelConfig,
    req: &HealthRunReq,
    now_ms: i64,
) -> Result<HealthRunReport, String> {
    run_health_suites_with_trigger(store.into(), caller, config, req, now_ms, None).await
}

pub(super) async fn run_health_suites_with_trigger(
    store: std::sync::Arc<dyn StoreBackend>,
    caller: &Caller,
    config: &FlywheelConfig,
    req: &HealthRunReq,
    now_ms: i64,
    trigger_override: Option<HealthRunTrigger>,
) -> Result<HealthRunReport, String> {
    run_health_suites_inner(store, caller, config, req, now_ms, trigger_override, None).await
}

#[cfg(test)]
pub(crate) async fn run_health_suites_with_ecosystem_fetcher(
    store: std::sync::Arc<dyn StoreBackend>,
    caller: &Caller,
    config: &FlywheelConfig,
    req: &HealthRunReq,
    now_ms: i64,
    ecosystem_fetcher: Option<&dyn crate::ecosystem_audit::EcosystemFeedFetcher>,
) -> Result<HealthRunReport, String> {
    run_health_suites_inner(store, caller, config, req, now_ms, None, ecosystem_fetcher).await
}

async fn run_health_suites_inner(
    store: std::sync::Arc<dyn StoreBackend>,
    caller: &Caller,
    config: &FlywheelConfig,
    req: &HealthRunReq,
    now_ms: i64,
    trigger_override: Option<HealthRunTrigger>,
    ecosystem_fetcher: Option<&dyn crate::ecosystem_audit::EcosystemFeedFetcher>,
) -> Result<HealthRunReport, String> {
    let store_arc = store;
    let store: &dyn StoreBackend = store_arc.as_ref();
    let mut out = HealthRunReport::default();
    if !config.enabled || !config.health.enabled {
        return Ok(out);
    }

    let filter_suite = req
        .suite_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    // Strict source-only intake invariant: automated health finding creation requires an enabled
    // `kind = "self"` source (routed to a configured executor); closing already-resolved findings
    // still runs for privileged callers even when `self` intake is omitted/disabled.
    let can_reconcile_triage = can_emit_triage_bindings(caller);
    let self_source = config.active_self_source();
    let self_triage_mode = self_source
        .map(|s| match s.triage {
            crate::config::TriageModeKind::Auto => TriageMode::Auto,
            crate::config::TriageModeKind::Manual
            | crate::config::TriageModeKind::TrustedOwners => TriageMode::Manual,
        })
        .unwrap_or(TriageMode::Manual);
    let self_executor = self_source.and_then(|s| config.resolve_source_executor(s));
    let emit_triage = can_reconcile_triage && self_source.is_some();
    let mut cached_promoted_rev: Option<Option<u64>> = None;
    let mut cached_due_ctx: Option<policy::HealthStoreContext> = None;
    let mut post_fix_runs_this_pass = 0usize;

    let effective_suites = config.effective_health_suites();
    for suite in &effective_suites {
        if let Some(target) = filter_suite {
            if suite.id != target {
                continue;
            }
        }
        if !suite.enabled && !req.force {
            continue;
        }
        let existing = load_snapshot_node(store, &suite.id)?;
        let (prev_ver, prev_snap) = match existing {
            Some((n, s)) => (Some(n.version), Some(s)),
            None => (None, None),
        };
        let trigger = if let Some(forced_trigger) = trigger_override {
            forced_trigger
        } else if req.only_due && !req.force {
            let due_ctx = cached_due_ctx.get_or_insert_with(|| {
                let rev =
                    *cached_promoted_rev.get_or_insert_with(|| read_latest_promoted_rev(store));
                let bindings = load_all_bindings(store).unwrap_or_default();
                policy::load_health_store_context(store, rev, bindings, config)
            });
            let due = due_suite_trigger(suite, prev_snap.as_ref(), req, due_ctx, emit_triage, now_ms)
                .or_else(|| {
                    crate::ecosystem_audit::is_ecosystem_interval_due(
                        suite,
                        prev_snap.as_ref().map(|p| p.last_run_at_ms),
                        config.ecosystem_audit.interval_secs,
                        now_ms,
                    )
                    .then_some(HealthRunTrigger::Schedule)
                });
            match due {
                Some(HealthRunTrigger::PostFixRecheck) => {
                    if post_fix_runs_this_pass >= MAX_CONCURRENT_POST_FIX_RECHECKS {
                        continue;
                    }
                    post_fix_runs_this_pass += 1;
                    HealthRunTrigger::PostFixRecheck
                }
                Some(t) => t,
                None => continue,
            }
        } else {
            HealthRunTrigger::Manual
        };
        let promoted_rev =
            *cached_promoted_rev.get_or_insert_with(|| read_latest_promoted_rev(store));
        let trigger_str = trigger.as_str().to_string();

        let default_cwd = resolve_suite_cwd(suite, config);
        let outcome =
            if crate::coordination_health::is_builtin_coordination_axioms_cmd(&suite.check_cmd) {
                execute_builtin_coordination_axioms_suite(
                    suite,
                    &store_arc,
                    default_cwd.as_deref(),
                    config.health.ratchet_warn_pct,
                )
                .await
            } else if crate::cycle_time_health::is_builtin_cycle_time_health_cmd(&suite.check_cmd)
                || crate::ui_latency_health::is_builtin_ui_latency_health_cmd(&suite.check_cmd)
                || crate::efficiency::is_builtin_runtime_efficiency_cmd(&suite.check_cmd)
            {
                Box::pin(execute_builtin_perf_suite(
                    suite,
                    &store_arc,
                    prev_snap.as_ref(),
                    default_cwd.as_deref(),
                    config.promotion.main_url.as_deref(),
                    now_ms,
                ))
                .await
            } else if crate::ecosystem_audit::is_builtin_ecosystem_audit_cmd(&suite.check_cmd) {
                Box::pin(execute_builtin_ecosystem_audit_suite(
                    suite,
                    store,
                    caller,
                    &config.ecosystem_audit,
                    req.force,
                    now_ms,
                    ecosystem_fetcher,
                ))
                .await
            } else if crate::feature_map::is_builtin_feature_map_audit_cmd(&suite.check_cmd) {
                Box::pin(execute_builtin_feature_map_audit_suite(
                    suite,
                    default_cwd.as_deref(),
                ))
                .await
            } else {
                match resolve_suite_store_placeholders(suite, store, req) {
                    Ok(resolved_suite) => {
                        execute_health_suite(
                            &resolved_suite,
                            default_cwd.as_deref(),
                            None,
                            config.health.ratchet_warn_pct,
                        )
                        .await
                    }
                    Err(error) => SuiteExecOutcome::Err {
                        error,
                        duration_ms: 0,
                    },
                }
            };
        out.suites_run += 1;

        match outcome {
            SuiteExecOutcome::Err { error, duration_ms } => {
                out.failures += 1;
                let mut snap = prev_snap
                    .unwrap_or_else(|| empty_snapshot(suite, now_ms, "error".to_string(), true));
                let has_ratchet = suite_has_ratchet(suite.ratchet_file.as_deref(), &snap.metrics);
                let display_status = if suite.gate == HealthGateMode::Blocking {
                    HealthDisplayStatus::BlockingFail
                } else {
                    HealthDisplayStatus::RunError
                };
                snap.label = suite.display_label().to_string();
                snap.description = suite
                    .display_description()
                    .map(str::to_string)
                    .or(snap.description);
                snap.kind = suite.kind;
                snap.gate = suite.gate;
                snap.last_run_at_ms = now_ms;
                snap.last_duration_ms = Some(duration_ms);
                snap.last_trigger = Some(trigger_str.clone());
                snap.last_revision = None;
                snap.last_promoted_rev = promoted_rev;
                snap.last_status = "error".to_string();
                snap.last_error = Some(error.clone());
                snap.has_ratchet = has_ratchet;
                snap.ratchet_ok = true;
                snap.ratchet_failures = Vec::new();
                let sev_counts = count_violation_severities(&snap.open_violations);
                snap.history.push(HealthHistoryPoint {
                    ts_ms: now_ms,
                    status: "error".to_string(),
                    ratchet_ok: true,
                    violation_count: snap.open_violations.len(),
                    duration_ms,
                    trigger: Some(trigger_str),
                    revision: None,
                    promoted_rev,
                    error_summary: truncate_single_line(&error, MAX_HISTORY_SUMMARY_CHARS),
                    severity_counts: Some(sev_counts),
                    metric_values: BTreeMap::new(),
                });
                trim_history(&mut snap.history, config.health.history_limit);
                commit_snapshot_cas(
                    store,
                    caller,
                    &snap,
                    prev_ver,
                    Some(json!({
                        "suite_id": suite.id,
                        "status": "error",
                        "display_status": display_status.as_str(),
                        "ratchet_ok": true,
                        "error": error,
                    })),
                )?;
                out.results.push(HealthSuiteRunResult {
                    suite_id: suite.id.clone(),
                    status: "error".to_string(),
                    display_status,
                    has_ratchet,
                    ratchet_ok: true,
                    ratchet_failures: Vec::new(),
                    metrics_count: snap.metrics.len(),
                    violations_count: 0,
                    triage_emitted: 0,
                    triage_resolved: 0,
                    duration_ms,
                    error: Some(error),
                });
            }
            SuiteExecOutcome::Ok {
                report,
                ratchet_failures,
                metric_ratchet_failures,
                explicit_baseline_capped,
                duration_ms,
            } => {
                // Strict hard-limit compliance (`OD-2`): `ratchet_ok` is `false` iff a hard
                // `baseline`/`ratchet_file` limit was breached or a required ratchet metric was
                // missing — never on unratcheted/advisory findings.
                let ratchet_ok = metric_ratchet_failures.is_empty();
                let has_ratchet = suite_has_ratchet(suite.ratchet_file.as_deref(), &report.metrics);
                let effective_status = if !ratchet_ok
                    || !ratchet_failures.is_empty()
                    || report.status == HealthStatus::Fail
                {
                    out.failures += 1;
                    "fail".to_string()
                } else {
                    report.status.as_str().to_string()
                };

                let mut prev = prev_snap.unwrap_or_else(|| {
                    empty_snapshot(suite, now_ms, effective_status.clone(), ratchet_ok)
                });

                // Index prior open `error` rules -> (max occurrence, existing binding_ids) so
                // grouped `(suite_id, rule_id)` proposals remain strictly 1-per-rule while open
                // and increment occurrence cleanly upon close + re-introduction.
                let mut prev_error_rules: BTreeMap<String, (u64, BTreeSet<String>)> =
                    BTreeMap::new();
                let mut prev_by_fp: BTreeMap<String, ActiveViolationState> = BTreeMap::new();
                for v in prev.open_violations {
                    if v.severity == HealthSeverity::Error {
                        let rid = normalized_rule_id(suite, &v.gate_id);
                        let entry = prev_error_rules
                            .entry(rid)
                            .or_insert_with(|| (v.occurrence, BTreeSet::new()));
                        entry.0 = entry.0.max(v.occurrence);
                        if let Some(ref bid) = v.binding_id {
                            entry.1.insert(bid.clone());
                        }
                    }
                    prev_by_fp.insert(v.fingerprint.clone(), v);
                }

                // Deduplicate incoming violations and group ONLY `error` findings by rule_id.
                // Baseline `info` and `warning` findings are recorded in `open_violations` for the
                // read-only Project Health Scorecard and NEVER emit Human Triage proposals.
                let mut deduped: Vec<&HealthViolation> = Vec::new();
                let mut seen_fps = BTreeSet::new();
                let mut error_groups: BTreeMap<String, Vec<&HealthViolation>> = BTreeMap::new();
                for v in &report.violations {
                    if !seen_fps.insert(v.fingerprint.clone()) {
                        continue;
                    }
                    let is_capped = policy::infer_baseline_capped_in_suite(
                        &v.gate_id,
                        v.severity,
                        explicit_baseline_capped.contains(&v.fingerprint),
                        Some(&effective_status),
                        false,
                        &report.metrics,
                        ratchet_ok,
                    );
                    if v.severity == HealthSeverity::Error && !is_capped {
                        let rid = normalized_rule_id(suite, &v.gate_id);
                        error_groups.entry(rid).or_default().push(v);
                    }
                    deduped.push(v);
                }

                let mut emitted_count = 0usize;
                let mut resolved_count = 0usize;
                let mut active_binding_ids: BTreeSet<String> = BTreeSet::new();
                let mut closed_binding_ids: BTreeSet<String> = BTreeSet::new();
                let mut active_rule_state: BTreeMap<String, (u64, Option<String>)> =
                    BTreeMap::new();

                let emit_ctx = HealthTriageEmitCtx {
                    config,
                    triage_mode: &self_triage_mode,
                    default_executor: self_executor,
                    now_ms,
                };
                for (rule_id, group_vs) in &error_groups {
                    let (mut occ, prev_bid) = match prev_error_rules.remove(rule_id) {
                        Some((prev_occ, prev_bids)) => {
                            let _ = prev.resolved_fingerprints.remove(&rule_occ_key(rule_id));
                            (prev_occ.max(1), prev_bids.into_iter().next())
                        }
                        None => (
                            prev.resolved_fingerprints
                                .remove(&rule_occ_key(rule_id))
                                .map(|n| n.saturating_add(1))
                                .unwrap_or(1),
                            None,
                        ),
                    };
                    let binding_id =
                        if suite.enabled && suite.gate == HealthGateMode::Triage && emit_triage {
                            let item = build_grouped_health_rule_source_item(
                                suite, rule_id, group_vs, occ, now_ms,
                            );
                            let (bid, kept_occ) = ensure_grouped_health_triage_binding(
                                store,
                                caller,
                                &item,
                                &emit_ctx,
                                &mut emitted_count,
                            )?;
                            if let Some(ko) = kept_occ {
                                occ = ko.max(1);
                            }
                            active_binding_ids.insert(bid.clone());
                            Some(bid)
                        } else if !can_reconcile_triage {
                            prev_bid
                        } else if suite.enabled && suite.gate == HealthGateMode::Triage {
                            if let Some(ref bid) = prev_bid {
                                active_binding_ids.insert(bid.clone());
                            }
                            prev_bid
                        } else {
                            None
                        };
                    active_rule_state.insert(rule_id.clone(), (occ, binding_id));
                }

                // Also emit/maintain at most 1 grouped ratchet-breach proposal when metric
                // ratchets regress on a `triage` suite (even if report.violations are warn-only).
                let prev_ratchet_open_occ = prev.resolved_fingerprints.remove(RATCHET_OPEN_OCC_KEY);
                let prev_ratchet_bid = prev.ratchet_binding_id.take();
                let mut next_ratchet_bid: Option<String> = None;
                if !metric_ratchet_failures.is_empty() {
                    let occ = match prev_ratchet_open_occ {
                        Some(prev_occ) => prev_occ.max(1),
                        None => prev
                            .resolved_fingerprints
                            .remove(RATCHET_OCC_KEY)
                            .map(|n| n.saturating_add(1))
                            .unwrap_or(1),
                    };
                    prev.resolved_fingerprints
                        .insert(RATCHET_OPEN_OCC_KEY.to_string(), occ);
                    if suite.enabled && suite.gate == HealthGateMode::Triage && emit_triage {
                        let item = build_ratchet_breach_source_item(
                            suite,
                            &metric_ratchet_failures,
                            occ,
                            now_ms,
                        );
                        let (bid, kept_occ) = ensure_grouped_health_triage_binding(
                            store,
                            caller,
                            &item,
                            &emit_ctx,
                            &mut emitted_count,
                        )?;
                        if let Some(ko) = kept_occ {
                            prev.resolved_fingerprints
                                .insert(RATCHET_OPEN_OCC_KEY.to_string(), ko.max(1));
                        }
                        active_binding_ids.insert(bid.clone());
                        next_ratchet_bid = Some(bid);
                    } else if !can_reconcile_triage {
                        next_ratchet_bid = prev_ratchet_bid;
                    } else if let Some(bid) = prev_ratchet_bid {
                        if suite.enabled && suite.gate == HealthGateMode::Triage {
                            active_binding_ids.insert(bid.clone());
                            next_ratchet_bid = Some(bid);
                        }
                    }
                } else if let Some(prev_occ) = prev_ratchet_open_occ {
                    prev.resolved_fingerprints
                        .insert(RATCHET_OCC_KEY.to_string(), prev_occ);
                    if can_reconcile_triage {
                        if let Some(bid) = prev_ratchet_bid {
                            if closed_binding_ids.insert(bid.clone()) {
                                if let Some((bnode, binding)) = load_binding_node(store, &bid)? {
                                    if close_resolved_health_binding_with_receipt(
                                        store,
                                        caller,
                                        &bnode,
                                        binding,
                                        now_ms,
                                        promoted_rev,
                                        Some(trigger),
                                    )? {
                                        resolved_count += 1;
                                    }
                                }
                            }
                        }
                    }
                }

                let mut next_open: Vec<ActiveViolationState> = Vec::with_capacity(deduped.len());
                for v in deduped {
                    let prev_v = prev_by_fp.remove(&v.fingerprint);
                    let first_seen_ms = prev_v.as_ref().map_or(now_ms, |p| p.first_seen_ms);
                    let explicit_cap = explicit_baseline_capped.contains(&v.fingerprint);
                    let pre_capped = policy::infer_baseline_capped_in_suite(
                        &v.gate_id,
                        v.severity,
                        explicit_cap,
                        Some(&effective_status),
                        false,
                        &report.metrics,
                        ratchet_ok,
                    );
                    let is_auto_triage_error = v.severity == HealthSeverity::Error && !pre_capped;
                    let (occ, binding_id) = if is_auto_triage_error {
                        let rid = normalized_rule_id(suite, &v.gate_id);
                        let (rule_occ, ref rule_bid) = active_rule_state[&rid];
                        let effective_bid = rule_bid.clone().or_else(|| {
                            // Preserve existing grouped/human binding_id across non-privileged runs
                            // or active triage suites when automated `self` intake is off.
                            (!can_reconcile_triage
                                || (suite.enabled && suite.gate == HealthGateMode::Triage))
                                .then(|| prev_v.as_ref().and_then(|p| p.binding_id.clone()))
                                .flatten()
                        });
                        (rule_occ, effective_bid)
                    } else {
                        // Warning/info/baseline-capped findings stay scorecard-only unless an
                        // operator explicitly materialized a binding via `/api/flywheel/health/findings`.
                        let fp_occ = match prev_v.as_ref() {
                            Some(p) => p.occurrence,
                            None => prev
                                .resolved_fingerprints
                                .remove(&v.fingerprint)
                                .map(|n| n.saturating_add(1))
                                .unwrap_or(1),
                        };
                        let preserved_bid = prev_v.as_ref().and_then(|p| p.binding_id.clone());
                        (fp_occ, preserved_bid)
                    };
                    let baseline_capped = policy::infer_baseline_capped_in_suite(
                        &v.gate_id,
                        v.severity,
                        explicit_cap,
                        Some(&effective_status),
                        is_auto_triage_error && binding_id.is_some(),
                        &report.metrics,
                        ratchet_ok,
                    );
                    next_open.push(ActiveViolationState {
                        fingerprint: v.fingerprint.clone(),
                        gate_id: v.gate_id.clone(),
                        severity: v.severity,
                        summary: v.summary.clone(),
                        path: v.path.clone(),
                        line: v.line,
                        detail: v.detail.clone(),
                        first_seen_ms,
                        last_seen_ms: now_ms,
                        occurrence: occ,
                        binding_id,
                        baseline_capped,
                    });
                }

                // Close grouped triage bindings for error rules that fully cleared and record
                // their occurrence so future re-introductions emit a fresh `occ-(N+1)` card.
                for (rule_id, (stale_occ, stale_bids)) in prev_error_rules {
                    prev.resolved_fingerprints
                        .insert(rule_occ_key(&rule_id), stale_occ);
                    if can_reconcile_triage {
                        for bid in stale_bids {
                            if !active_binding_ids.contains(&bid)
                                && closed_binding_ids.insert(bid.clone())
                            {
                                if let Some((bnode, binding)) = load_binding_node(store, &bid)? {
                                    if close_resolved_health_binding_with_receipt(
                                        store,
                                        caller,
                                        &bnode,
                                        binding,
                                        now_ms,
                                        promoted_rev,
                                        Some(trigger),
                                    )? {
                                        resolved_count += 1;
                                    }
                                }
                            }
                        }
                    }
                }
                for (fp, stale) in prev_by_fp {
                    prev.resolved_fingerprints.insert(fp, stale.occurrence);
                }

                // Reconcile any orphaned, legacy per-file/warning, or demoted (`triage` ->
                // `advisory`/`blocking`/disabled) health triage bindings for this suite not in
                // `active_binding_ids`.
                if can_reconcile_triage {
                    let suite_source = format!("health:{}", suite.id);
                    // Preserve any explicit human-materialized warning/finding bindings on open violations.
                    for ov in &next_open {
                        if let Some(ref bid) = ov.binding_id {
                            active_binding_ids.insert(bid.clone());
                        }
                    }
                    for (bnode, binding) in load_all_bindings(store)? {
                        if binding.source_name != suite_source
                            || active_binding_ids.contains(&bnode.id)
                            || !closed_binding_ids.insert(bnode.id.clone())
                        {
                            continue;
                        }
                        if close_resolved_health_binding_with_receipt(
                            store,
                            caller,
                            &bnode,
                            binding,
                            now_ms,
                            promoted_rev,
                            Some(trigger),
                        )? {
                            resolved_count += 1;
                        }
                    }
                }

                while prev.resolved_fingerprints.len() > MAX_RESOLVED_FINGERPRINTS {
                    // Evict warning/info fingerprint markers before `rule:*` / ratchet occurrence
                    // counters so high warning churn never resets an error rule back to `occ-1`.
                    let evict = prev
                        .resolved_fingerprints
                        .keys()
                        .find(|k| {
                            let s = k.as_str();
                            s != RATCHET_OPEN_OCC_KEY
                                && s != RATCHET_OCC_KEY
                                && !s.starts_with("rule:")
                        })
                        .or_else(|| {
                            prev.resolved_fingerprints
                                .keys()
                                .find(|k| k.as_str() != RATCHET_OPEN_OCC_KEY)
                        })
                        .cloned();
                    if let Some(first_key) = evict {
                        prev.resolved_fingerprints.remove(&first_key);
                    } else {
                        break;
                    }
                }

                let mut metric_values = BTreeMap::new();
                for m in &report.metrics {
                    metric_values.insert(m.id.clone(), m.value);
                }

                let report_rev = trimmed_opt(report.revision.as_deref());
                let sev_counts = count_violation_severities(&next_open);
                let deduped_count = next_open.len();
                let error_summary = if effective_status == "fail" {
                    summarize_run_failure(&metric_ratchet_failures, &ratchet_failures, &next_open)
                } else {
                    None
                };
                prev.label = suite.display_label().to_string();
                prev.description = suite
                    .display_description()
                    .map(str::to_string)
                    .or_else(|| trimmed_opt(report.description.as_deref()));
                prev.kind = suite.kind;
                prev.gate = suite.gate;
                prev.last_run_at_ms = now_ms;
                prev.last_duration_ms = Some(duration_ms);
                prev.last_trigger = Some(trigger_str.clone());
                prev.last_revision = report_rev.clone();
                prev.last_promoted_rev = promoted_rev;
                prev.last_status = effective_status.clone();
                prev.last_error = None;
                prev.has_ratchet = has_ratchet;
                prev.ratchet_ok = ratchet_ok;
                prev.ratchet_failures = metric_ratchet_failures.clone();
                prev.ratchet_binding_id = next_ratchet_bid;
                prev.metrics = report.metrics.clone();
                prev.open_violations = next_open;
                prev.history.push(HealthHistoryPoint {
                    ts_ms: now_ms,
                    status: effective_status.clone(),
                    ratchet_ok,
                    violation_count: deduped_count,
                    duration_ms,
                    trigger: Some(trigger_str),
                    revision: report_rev,
                    promoted_rev,
                    error_summary,
                    severity_counts: Some(sev_counts),
                    metric_values,
                });
                trim_history(&mut prev.history, config.health.history_limit);

                let post_ctx = policy::load_health_store_context(
                    store,
                    promoted_rev,
                    load_all_bindings(store).unwrap_or_default(),
                    config,
                );
                if !suite.trigger_paths.is_empty() {
                    let (rel_rev, rel_at) = policy::resolve_last_relevant_promotion(
                        &suite.trigger_paths,
                        Some(&prev),
                        &post_ctx,
                    );
                    prev.last_relevant_rev = rel_rev;
                    prev.last_relevant_at_ms = rel_at;
                }
                let display_status = policy::evaluate_suite_severity(
                    suite.gate,
                    suite.ratchet_file.as_deref(),
                    Some(&prev),
                    &post_ctx,
                    now_ms,
                )
                .display_status;

                let mut trace_payload = json!({
                    "suite_id": suite.id,
                    "report_kind": report.kind,
                    "status": effective_status,
                    "display_status": display_status.as_str(),
                    "has_ratchet": has_ratchet,
                    "ratchet_ok": ratchet_ok,
                    "triage_emitted": emitted_count,
                    "triage_resolved": resolved_count,
                });
                if !active_rule_state.is_empty() {
                    let rule_occ: BTreeMap<&str, u64> = active_rule_state
                        .iter()
                        .map(|(rid, (occ, _))| (rid.as_str(), *occ))
                        .collect();
                    if let Some(obj) = trace_payload.as_object_mut() {
                        obj.insert("error_rule_occurrences".into(), json!(rule_occ));
                    }
                }
                commit_snapshot_cas(store, caller, &prev, prev_ver, Some(trace_payload))?;

                out.triage_emitted += emitted_count;
                out.triage_resolved += resolved_count;
                out.results.push(HealthSuiteRunResult {
                    suite_id: suite.id.clone(),
                    status: effective_status,
                    display_status,
                    has_ratchet,
                    ratchet_ok,
                    ratchet_failures: metric_ratchet_failures,
                    metrics_count: report.metrics.len(),
                    violations_count: deduped_count,
                    triage_emitted: emitted_count,
                    triage_resolved: resolved_count,
                    duration_ms,
                    error: None,
                });
            }
        }
    }

    // On unfiltered privileged runs, auto-close open `health:<sid>` triage proposals belonging to
    // suites that were removed, renamed (e.g. `arch-static` -> `arch-oss`), disabled, or switched
    // out of `gate = "triage"` (even if the demoted suite was not due this tick).
    if emit_triage && filter_suite.is_none() {
        let active_triage_sources: BTreeSet<String> = config
            .health
            .suites
            .iter()
            .filter(|s| s.enabled && s.gate == HealthGateMode::Triage)
            .map(|s| format!("health:{}", s.id))
            .collect();
        for (bnode, binding) in load_all_bindings(store)? {
            if !binding.source_name.starts_with("health:")
                || active_triage_sources.contains(&binding.source_name)
            {
                continue;
            }
            if close_resolved_health_binding_with_receipt(
                store, caller, &bnode, binding, now_ms, None, None,
            )? {
                out.triage_resolved += 1;
            }
        }
    }

    Ok(out)
}

fn trim_history(history: &mut Vec<HealthHistoryPoint>, limit: usize) {
    let cap = limit.max(1);
    if history.len() > cap {
        let drop_n = history.len() - cap;
        history.drain(0..drop_n);
    }
}

/// Summary of one configured or persisted health suite for `flywheel/health_status` and `/api/flywheel/health`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct HealthSuiteStatus {
    pub suite_id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub kind: HealthSuiteKind,
    pub gate: HealthGateMode,
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub configured: bool,
    /// `true` when this suite was removed from configuration and only a historical snapshot
    /// remains persisted.
    #[serde(default)]
    pub retired: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule_cron: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trigger_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ratchet_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    pub last_run_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_trigger: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_promoted_rev: Option<u64>,
    pub last_status: String,
    pub display_status: HealthDisplayStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_subtext: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub has_ratchet: bool,
    pub ratchet_ok: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ratchet_failures: Vec<String>,
    pub freshness: HealthSuiteFreshness,
    pub counts: HealthSuiteCounts,
    #[serde(default)]
    pub linked_tasks: Vec<String>,
    #[serde(default)]
    pub metrics: Vec<HealthMetric>,
    #[serde(default)]
    pub open_violations: Vec<ActiveViolationState>,
    #[serde(default)]
    pub violation_counts: HealthSeverityCounts,
    #[serde(default)]
    pub open_triage_count: usize,
    #[serde(default)]
    pub history: Vec<HealthHistoryPoint>,
}

/// Aggregate health status report for `flywheel_health_status` and UI scorecard consumers.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct HealthStatusReport {
    pub now_ms: i64,
    pub enabled: bool,
    pub ratchet_warn_pct: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_promoted_rev: Option<u64>,
    pub open_triage_count: usize,
    #[serde(default)]
    pub retired_count: usize,
    pub suites: Vec<HealthSuiteStatus>,
}

/// Reads persisted `flywheel_health_snapshot` and open `flywheel_binding` health triage items.
pub fn query_health_status(
    store: &dyn StoreBackend,
    config: &FlywheelConfig,
    now_ms: i64,
) -> Result<HealthStatusReport, String> {
    let mut snapshots: BTreeMap<String, FlywheelHealthSnapshot> = load_health_snapshots(store)?
        .into_iter()
        .map(|s| (s.suite_id.clone(), s))
        .collect();

    let all_bindings = load_all_bindings(store)?;
    let mut open_triage_by_suite: BTreeMap<String, usize> = BTreeMap::new();
    for (_node, binding) in &all_bindings {
        if let Some(sid) = binding.source_name.strip_prefix("health:") {
            let is_open = matches!(
                binding.triage_state,
                TriageState::Pending { .. } | TriageState::Deferred { .. }
            ) && !binding.execution_phase.is_terminal();
            if is_open {
                *open_triage_by_suite.entry(sid.to_string()).or_insert(0) += 1;
            }
        }
    }
    let current_promoted_rev = read_latest_promoted_rev(store);
    let ctx = policy::load_health_store_context(store, current_promoted_rev, all_bindings, config);

    let effective_suites = config.effective_health_suites();
    let mut suites = Vec::new();
    for cfg_suite in &effective_suites {
        let snap = snapshots.remove(&cfg_suite.id);
        let open_triage = open_triage_by_suite
            .get(&cfg_suite.id)
            .copied()
            .unwrap_or(0);
        let cfg_desc = cfg_suite.display_description().map(str::to_string);
        let schedule_cron = trimmed_opt(cfg_suite.schedule_cron.as_deref());
        let trigger_paths = cfg_suite.trigger_paths.clone();
        let ratchet_file = trimmed_opt(cfg_suite.ratchet_file.as_deref());
        let sev = policy::evaluate_suite_severity(
            cfg_suite.gate,
            ratchet_file.as_deref(),
            snap.as_ref(),
            &ctx,
            now_ms,
        );
        let freshness =
            policy::project_configured_suite_freshness(cfg_suite, snap.as_ref(), &ctx, now_ms);
        match snap {
            Some(mut s) => {
                policy::annotate_snapshot_baseline_capped(&mut s, sev.ratchet_ok, &ctx);
                let violation_counts = count_violation_severities(&s.open_violations);
                let last_duration_ms = s
                    .last_duration_ms
                    .or_else(|| s.history.last().map(|h| h.duration_ms));
                let ratchet_failures = if sev.ratchet_ok {
                    Vec::new()
                } else {
                    s.ratchet_failures
                };
                suites.push(HealthSuiteStatus {
                    suite_id: cfg_suite.id.clone(),
                    label: cfg_suite.display_label().to_string(),
                    description: cfg_desc.or(s.description),
                    kind: cfg_suite.kind,
                    gate: cfg_suite.gate,
                    enabled: cfg_suite.enabled,
                    configured: true,
                    retired: false,
                    schedule_cron,
                    trigger_paths,
                    ratchet_file,
                    timeout_secs: cfg_suite.timeout_secs,
                    last_run_at_ms: Some(s.last_run_at_ms),
                    last_duration_ms,
                    last_trigger: s.last_trigger,
                    last_revision: s.last_revision,
                    last_promoted_rev: s.last_promoted_rev,
                    last_status: s.last_status,
                    display_status: sev.display_status,
                    display_subtext: sev.display_subtext,
                    last_error: s.last_error,
                    has_ratchet: sev.has_ratchet,
                    ratchet_ok: sev.ratchet_ok,
                    ratchet_failures,
                    freshness,
                    counts: sev.counts,
                    linked_tasks: sev.linked_tasks,
                    metrics: s.metrics,
                    open_violations: s.open_violations,
                    violation_counts,
                    open_triage_count: open_triage,
                    history: s.history,
                });
            }
            None => suites.push(HealthSuiteStatus {
                suite_id: cfg_suite.id.clone(),
                label: cfg_suite.display_label().to_string(),
                description: cfg_desc,
                kind: cfg_suite.kind,
                gate: cfg_suite.gate,
                enabled: cfg_suite.enabled,
                configured: true,
                retired: false,
                schedule_cron,
                trigger_paths,
                ratchet_file,
                timeout_secs: cfg_suite.timeout_secs,
                last_run_at_ms: None,
                last_duration_ms: None,
                last_trigger: None,
                last_revision: None,
                last_promoted_rev: None,
                last_status: "pending".to_string(),
                display_status: sev.display_status,
                display_subtext: sev.display_subtext,
                last_error: None,
                has_ratchet: sev.has_ratchet,
                ratchet_ok: true,
                ratchet_failures: Vec::new(),
                freshness,
                counts: sev.counts,
                linked_tasks: sev.linked_tasks,
                metrics: Vec::new(),
                open_violations: Vec::new(),
                violation_counts: HealthSeverityCounts::default(),
                open_triage_count: open_triage,
                history: Vec::new(),
            }),
        }
    }

    // Preserve any persisted suites not currently in config (e.g., disabled/removed history).
    for (sid, mut s) in snapshots {
        let open_triage = open_triage_by_suite.get(&sid).copied().unwrap_or(0);
        let sev = policy::evaluate_suite_severity(s.gate, None, Some(&s), &ctx, now_ms);
        let freshness = evaluate_suite_freshness(&SuiteFreshnessInput {
            configured: false,
            enabled: false,
            schedule_cron: None,
            trigger_paths: &[],
            last_run_at_ms: Some(s.last_run_at_ms),
            last_promoted_rev: s.last_promoted_rev,
            current_promoted_rev,
            last_relevant_rev: None,
            last_relevant_at_ms: None,
            fix_promoted_since_run: false,
            fix_promoted_at_ms: None,
            now_ms,
        });
        policy::annotate_snapshot_baseline_capped(&mut s, sev.ratchet_ok, &ctx);
        let violation_counts = count_violation_severities(&s.open_violations);
        let last_duration_ms = s
            .last_duration_ms
            .or_else(|| s.history.last().map(|h| h.duration_ms));
        let ratchet_failures = if sev.ratchet_ok {
            Vec::new()
        } else {
            s.ratchet_failures
        };
        suites.push(HealthSuiteStatus {
            suite_id: sid,
            label: if s.label.is_empty() {
                s.suite_id.clone()
            } else {
                s.label
            },
            description: s.description,
            kind: s.kind,
            gate: s.gate,
            enabled: false,
            configured: false,
            retired: true,
            schedule_cron: None,
            trigger_paths: Vec::new(),
            ratchet_file: None,
            timeout_secs: None,
            last_run_at_ms: Some(s.last_run_at_ms),
            last_duration_ms,
            last_trigger: s.last_trigger,
            last_revision: s.last_revision,
            last_promoted_rev: s.last_promoted_rev,
            last_status: s.last_status,
            display_status: sev.display_status,
            display_subtext: sev.display_subtext,
            last_error: s.last_error,
            has_ratchet: sev.has_ratchet,
            ratchet_ok: sev.ratchet_ok,
            ratchet_failures,
            freshness,
            counts: sev.counts,
            linked_tasks: sev.linked_tasks,
            metrics: s.metrics,
            open_violations: s.open_violations,
            violation_counts,
            open_triage_count: open_triage,
            history: s.history,
        });
    }

    let open_triage_count = open_triage_by_suite.values().sum();
    let retired_count = suites.iter().filter(|s| s.retired).count();
    Ok(HealthStatusReport {
        now_ms,
        enabled: config.enabled && config.health.enabled,
        ratchet_warn_pct: config.health.ratchet_warn_pct,
        current_promoted_rev,
        open_triage_count,
        retired_count,
        suites,
    })
}
