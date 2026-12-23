//! Repo-generic `[flywheel.health]` engine: `HealthReport` parser, `run_command_pgid` runner,
//! monotonic ratchet gate (`LandingGate`), cron/path-delta scheduler, fingerprinted triage emitter,
//! and durable `flywheel_health_snapshot` Store history.
//!
//! Strictly repository-agnostic: zero hardcoded project names, crate paths, or vendor symbols.

use crate::config::{FlywheelConfig, HealthGateMode, HealthSuiteConfig, HealthSuiteKind, TriageMode};
use crate::triage::{
    binding_node_id, commit_binding_cas, is_human_principal, load_all_bindings, load_binding_node,
    ExecutionPhase, FlywheelBinding, FlywheelTriage, SourceItem, SourceItemKind, TriageState,
};
use chrono::{Datelike, TimeZone, Timelike, Utc};
use globset::{Glob, GlobSet, GlobSetBuilder};
use impromptu_core::child::{run_command_pgid, scrub_std_child_env, CommandRunOutcome};
use impromptu_core::config::parse_toml_str;
use impromptu_store::{Caller, CommitOp, Node, NodeQuery, Precondition, Store};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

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
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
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

/// One quantitative ratchet metric inside [`HealthReport`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HealthMetric {
    pub id: String,
    pub label: String,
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
    #[serde(default)]
    pub metrics: Vec<HealthMetric>,
    #[serde(default)]
    pub violations: Vec<HealthViolation>,
}

#[derive(Debug, Clone, Deserialize)]
struct RatchetFile {
    schema_version: u32,
    #[serde(default)]
    metrics: BTreeMap<String, f64>,
}

/// Validated 5-field UTC cron schedule (`min hour dom month dow`).
pub fn validate_cron_expr(expr: &str) -> Result<(), String> {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return Err(format!(
            "expected 5 whitespace-separated fields (min hour dom month dow), got {}",
            fields.len()
        ));
    }
    let bounds = [(0u32, 59u32), (0, 23), (1, 31), (1, 12), (0, 7)];
    for (field, (min, max)) in fields.iter().zip(bounds.iter()) {
        parse_cron_field(field, *min, *max)?;
    }
    Ok(())
}

fn parse_cron_field(field: &str, min: u32, max: u32) -> Result<Vec<u32>, String> {
    let mut out = Vec::new();
    for part in field.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return Err(format!("empty segment in cron field '{field}'"));
        }
        let (range_part, step) = match part.split_once('/') {
            Some((r, s)) => {
                let step = s
                    .trim()
                    .parse::<u32>()
                    .map_err(|_| format!("invalid cron step '{s}' in '{field}'"))?;
                if step == 0 {
                    return Err(format!("cron step must be >= 1 in '{field}'"));
                }
                (r.trim(), step)
            }
            None => (part, 1),
        };
        let (start, end) = if range_part == "*" {
            (min, max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            let start = a
                .trim()
                .parse::<u32>()
                .map_err(|_| format!("invalid cron range start '{a}' in '{field}'"))?;
            let end = b
                .trim()
                .parse::<u32>()
                .map_err(|_| format!("invalid cron range end '{b}' in '{field}'"))?;
            if start < min || end > max || start > end {
                return Err(format!(
                    "cron range {start}-{end} out of bounds {min}..={max} in '{field}'"
                ));
            }
            (start, end)
        } else {
            let val = range_part
                .parse::<u32>()
                .map_err(|_| format!("invalid cron value '{range_part}' in '{field}'"))?;
            if val < min || val > max {
                return Err(format!(
                    "cron value {val} out of bounds {min}..={max} in '{field}'"
                ));
            }
            (val, val)
        };
        let mut cur = start;
        while cur <= end {
            out.push(cur);
            cur = match cur.checked_add(step) {
                Some(n) => n,
                None => break,
            };
        }
    }
    Ok(out)
}

/// Returns `true` when `ts_ms` (UTC minute granularity) matches `expr`.
pub fn cron_matches_utc_minute(expr: &str, ts_ms: i64) -> Result<bool, String> {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return Err(format!("invalid 5-field cron expression '{expr}'"));
    }
    let dt = Utc
        .timestamp_millis_opt(ts_ms)
        .single()
        .ok_or_else(|| format!("invalid timestamp {ts_ms}"))?;
    let mins = parse_cron_field(fields[0], 0, 59)?;
    let hours = parse_cron_field(fields[1], 0, 23)?;
    let doms = parse_cron_field(fields[2], 1, 31)?;
    let months = parse_cron_field(fields[3], 1, 12)?;
    let dows = parse_cron_field(fields[4], 0, 7)?;
    let dow = dt.weekday().num_days_from_sunday();
    let dow_match = dows.contains(&dow) || (dow == 0 && dows.contains(&7));
    Ok(mins.contains(&dt.minute())
        && hours.contains(&dt.hour())
        && doms.contains(&dt.day())
        && months.contains(&dt.month())
        && dow_match)
}

/// Parses and strictly validates a [`HealthReport`] JSON payload emitted by a suite's `check_cmd`.
pub fn parse_health_report_json(
    raw: &str,
    expected_suite_id: Option<&str>,
) -> Result<HealthReport, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty stdout (expected HealthReport JSON)".to_string());
    }
    let report: HealthReport =
        serde_json::from_str(trimmed).map_err(|e| format!("invalid HealthReport JSON: {e}"))?;
    if report.schema_version != HEALTH_REPORT_SCHEMA_VERSION {
        return Err(format!(
            "unsupported HealthReport schema_version {} (expected {HEALTH_REPORT_SCHEMA_VERSION})",
            report.schema_version
        ));
    }
    let sid = report.suite_id.trim();
    if sid.is_empty() {
        return Err("HealthReport.suite_id must be non-empty".to_string());
    }
    if let Some(exp) = expected_suite_id.map(str::trim).filter(|s| !s.is_empty()) {
        if sid != exp {
            return Err(format!(
                "HealthReport.suite_id '{sid}' does not match configured suite id '{exp}'"
            ));
        }
    }
    if report.kind.trim().is_empty() {
        return Err("HealthReport.kind must be non-empty".to_string());
    }
    let mut seen_metrics = BTreeSet::new();
    for m in &report.metrics {
        let mid = m.id.trim();
        if mid.is_empty() {
            return Err("HealthReport metric id must be non-empty".to_string());
        }
        if !seen_metrics.insert(mid.to_string()) {
            return Err(format!("duplicate metric id '{mid}' in HealthReport"));
        }
        if !m.value.is_finite() {
            return Err(format!("metric '{mid}' value must be finite"));
        }
        if m.baseline.is_some_and(|b| !b.is_finite()) {
            return Err(format!("metric '{mid}' baseline must be finite"));
        }
        if m.target.is_some_and(|t| !t.is_finite()) {
            return Err(format!("metric '{mid}' target must be finite"));
        }
    }
    for (idx, v) in report.violations.iter().enumerate() {
        if v.fingerprint.trim().is_empty() {
            return Err(format!(
                "HealthReport.violations[{idx}].fingerprint must be non-empty"
            ));
        }
        if v.summary.trim().is_empty() {
            return Err(format!(
                "HealthReport.violations[{idx}].summary must be non-empty"
            ));
        }
    }
    Ok(report)
}

fn load_ratchet_file(path: &Path) -> Result<RatchetFile, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("read ratchet file '{}': {e}", path.display()))?;
    let val = if path.extension().and_then(|s| s.to_str()) == Some("json") {
        serde_json::from_str::<Value>(&raw)
            .map_err(|e| format!("parse JSON ratchet file '{}': {e}", path.display()))?
    } else {
        match parse_toml_str(&raw) {
            Ok(v) => v,
            Err(toml_err) => serde_json::from_str::<Value>(&raw).map_err(|json_err| {
                format!(
                    "parse ratchet file '{}': TOML ({toml_err}) / JSON ({json_err})",
                    path.display()
                )
            })?,
        }
    };
    let parsed: RatchetFile = serde_json::from_value(val)
        .map_err(|e| format!("decode ratchet file '{}': {e}", path.display()))?;
    if parsed.schema_version != RATCHET_FILE_SCHEMA_VERSION {
        return Err(format!(
            "unsupported ratchet file '{}' schema_version {} (expected {RATCHET_FILE_SCHEMA_VERSION})",
            path.display(),
            parsed.schema_version
        ));
    }
    for (k, v) in &parsed.metrics {
        if !v.is_finite() {
            return Err(format!(
                "ratchet file '{}' metric '{k}' must be finite",
                path.display()
            ));
        }
    }
    Ok(parsed)
}

/// Evaluates monotonic metric ratchets against `ratchet_path` (if provided) and inline
/// `baseline` fields, populating missing `metric.baseline` values from `ratchet_path`.
pub fn evaluate_ratchet(
    report: &mut HealthReport,
    ratchet_path: Option<&Path>,
) -> Result<Vec<String>, String> {
    evaluate_ratchet_with_warn(report, ratchet_path, 100)
}

/// Evaluates monotonic metric ratchets against `ratchet_path` (if provided) and inline
/// `baseline` fields, populating missing `metric.baseline` values from `ratchet_path`, and
/// marking `HealthStatus::Warn` when a metric approaches its ceiling (`>= warn_pct%` of span).
pub fn evaluate_ratchet_with_warn(
    report: &mut HealthReport,
    ratchet_path: Option<&Path>,
    warn_pct: u8,
) -> Result<Vec<String>, String> {
    evaluate_ratchet_detailed(report, ratchet_path, warn_pct).map(|(all, _)| all)
}

fn evaluate_ratchet_detailed(
    report: &mut HealthReport,
    ratchet_path: Option<&Path>,
    warn_pct: u8,
) -> Result<(Vec<String>, Vec<String>), String> {
    let ratchet = ratchet_path.map(load_ratchet_file).transpose()?;
    let mut failures = Vec::new();
    let mut near_ceiling = false;
    let mut seen_ids = BTreeSet::new();

    for m in &mut report.metrics {
        let mid = m.id.trim().to_string();
        seen_ids.insert(mid.clone());
        let limit = ratchet
            .as_ref()
            .and_then(|r| r.metrics.get(&mid).copied())
            .or(m.baseline);
        if let Some(rv) = ratchet.as_ref().and_then(|r| r.metrics.get(&mid).copied()) {
            if m.baseline.is_none() {
                m.baseline = Some(rv);
            }
        }
        if let Some(lim) = limit {
            match m.direction {
                MetricDirection::Down if m.value > lim => {
                    failures.push(format!(
                        "metric '{mid}' regressed upward: {} > ratchet {lim}",
                        format_scalar(m.value)
                    ));
                }
                MetricDirection::Up if m.value < lim => {
                    failures.push(format!(
                        "metric '{mid}' regressed downward: {} < ratchet {lim}",
                        format_scalar(m.value)
                    ));
                }
                _ => {
                    if warn_pct > 0 && warn_pct < 100 {
                        if let Some(target) = m.target {
                            let pct = match m.direction {
                                MetricDirection::Down if lim > target && m.value > target => {
                                    Some(((m.value - target) / (lim - target)) * 100.0)
                                }
                                MetricDirection::Up if target > lim && m.value < target => {
                                    Some(((target - m.value) / (target - lim)) * 100.0)
                                }
                                _ => None,
                            };
                            if pct.is_some_and(|p| p >= f64::from(warn_pct)) {
                                near_ceiling = true;
                            }
                        }
                    }
                }
            }
        }
    }

    if report.kind != crate::efficiency::RUNTIME_EFFICIENCY_KIND
        && report.kind != crate::coordination_health::COORDINATION_AXIOMS_KIND
    {
        if let Some(ref rf) = ratchet {
            for key in rf.metrics.keys() {
                if !seen_ids.contains(key) {
                    failures.push(format!("ratchet metric '{key}' missing from HealthReport"));
                }
            }
        }
    }

    if failures.is_empty() && near_ceiling && report.status == HealthStatus::Pass {
        report.status = HealthStatus::Warn;
    }

    let metric_failures = failures.clone();
    if report.status == HealthStatus::Fail && failures.is_empty() {
        failures.push(format!(
            "health suite '{}' reported status='fail'",
            report.suite_id
        ));
    }

    Ok((failures, metric_failures))
}

fn format_scalar(v: f64) -> String {
    if (v.fract()).abs() < 1e-9 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v:.3}")
    }
}

fn resolve_suite_cwd(suite: &HealthSuiteConfig, config: &FlywheelConfig) -> Option<PathBuf> {
    suite
        .working_dir
        .as_deref()
        .or(config.promotion.workspace_root.as_deref())
        .or(config.workspace.root.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

fn resolve_ratchet_path(suite: &HealthSuiteConfig, cwd: Option<&Path>) -> Option<PathBuf> {
    let raw = suite.ratchet_file.as_deref()?.trim();
    if raw.is_empty() {
        return None;
    }
    let p = PathBuf::from(raw);
    if p.is_absolute() {
        Some(p)
    } else if let Some(base) = cwd {
        Some(base.join(p))
    } else {
        Some(p)
    }
}

fn build_trigger_globset(suite: &HealthSuiteConfig) -> Result<Option<GlobSet>, String> {
    if suite.trigger_paths.is_empty() {
        return Ok(None);
    }
    let mut builder = GlobSetBuilder::new();
    for pat in &suite.trigger_paths {
        let g = Glob::new(pat.trim())
            .map_err(|e| format!("invalid trigger_paths glob '{pat}': {e}"))?;
        builder.add(g);
    }
    builder
        .build()
        .map(Some)
        .map_err(|e| format!("build trigger_paths globset: {e}"))
}

pub fn suite_matching_paths<'a>(suite: &HealthSuiteConfig, paths: &'a [String]) -> Vec<&'a str> {
    if suite.trigger_paths.is_empty() || paths.is_empty() {
        return Vec::new();
    }
    let Ok(Some(gs)) = build_trigger_globset(suite) else {
        return Vec::new();
    };
    paths
        .iter()
        .filter_map(|p| {
            let trimmed = p.trim();
            let norm = trimmed.trim_start_matches("./");
            (!norm.is_empty() && gs.is_match(norm)).then_some(trimmed)
        })
        .collect()
}

pub fn suite_matches_paths(suite: &HealthSuiteConfig, paths: &[String]) -> bool {
    !suite_matching_paths(suite, paths).is_empty()
}

/// Outcome of executing one health suite subprocess + ratchet evaluation.
#[derive(Clone, Debug)]
pub enum SuiteExecOutcome {
    Ok {
        report: HealthReport,
        ratchet_failures: Vec<String>,
        metric_ratchet_failures: Vec<String>,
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
    if crate::coordination_health::is_builtin_coordination_axioms_cmd(&suite.check_cmd) {
        return SuiteExecOutcome::Err {
            error: format!(
                "health suite '{}' uses in-process {} (run via run_health_suites with a Store)",
                suite.id,
                crate::coordination_health::BUILTIN_COORDINATION_AXIOMS_CMD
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
    scrub_std_child_env(&mut cmd, &[]);
    let cwd = explicit_wd.or_else(|| default_cwd.map(Path::to_path_buf));
    if let Some(ref dir) = cwd {
        if dir.is_dir() {
            cmd.current_dir(dir);
        }
    }
    let timeout = timeout_override.unwrap_or_else(|| {
        Duration::from_secs(suite.timeout_secs.unwrap_or(DEFAULT_HEALTH_CHECK_TIMEOUT_SECS))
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
            let ratchet_path = resolve_ratchet_path(suite, cwd.as_deref());
            match evaluate_ratchet_detailed(&mut report, ratchet_path.as_deref(), warn_pct) {
                Ok((mut failures, metric_ratchet_failures)) => {
                    if exit_code != 0 && failures.is_empty() {
                        failures.push(format!(
                            "health suite '{}' exited with code {exit_code}",
                            suite.id
                        ));
                    }
                    SuiteExecOutcome::Ok {
                        report,
                        ratchet_failures: failures,
                        metric_ratchet_failures,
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
                error: msg,
                duration_ms: duration_ms(),
            }
        }
    }
}

/// Executes [`crate::coordination_health::evaluate_coordination_axioms`] off the async reactor via
/// `spawn_blocking`, applying the same monotonic ratchet evaluation as subprocess health suites.
async fn execute_builtin_coordination_axioms_suite(
    suite: &HealthSuiteConfig,
    store: &Store,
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
    let store_owned = store.clone();
    let join = tokio::task::spawn_blocking(move || {
        let mut report = crate::coordination_health::evaluate_coordination_axioms(
            &store_owned,
            cwd.as_deref(),
            &opts,
        )?;
        let (failures, metric_ratchet_failures) =
            evaluate_ratchet_detailed(&mut report, ratchet_path.as_deref(), warn_pct)?;
        Ok::<_, String>((report, failures, metric_ratchet_failures))
    })
    .await;

    match join {
        Ok(Ok((report, ratchet_failures, metric_ratchet_failures))) => SuiteExecOutcome::Ok {
            report,
            ratchet_failures,
            metric_ratchet_failures,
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
        if let Some(err) = snap.last_error.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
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
                    ratchet_failures, ..
                },
            )) => {
                if !ratchet_failures.is_empty() {
                    let preview: Vec<String> = ratchet_failures
                        .into_iter()
                        .take(MAX_RATCHET_PREVIEW_FAILURES)
                        .collect();
                    errors.push(format!("[{sid}] {}", preview.join("; ")));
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

/// Compact historical point persisted inside [`FlywheelHealthSnapshot`] for scorecard sparklines.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HealthHistoryPoint {
    pub ts_ms: i64,
    pub status: String,
    pub ratchet_ok: bool,
    pub violation_count: usize,
    pub duration_ms: u64,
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
}

/// Durable per-suite Store snapshot (`flywheel_health_snapshot` tag, ID `flywheel_health_snapshot:<id>`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FlywheelHealthSnapshot {
    pub suite_id: String,
    #[serde(default)]
    pub label: String,
    pub kind: HealthSuiteKind,
    pub gate: HealthGateMode,
    pub last_run_at_ms: i64,
    pub last_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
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

pub fn health_snapshot_node_id(suite_id: &str) -> String {
    format!("{FLYWHEEL_HEALTH_SNAPSHOT_PREFIX}{}", suite_id.trim())
}

pub fn load_health_snapshots(store: &Store) -> Result<Vec<FlywheelHealthSnapshot>, String> {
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
    store: &Store,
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
    store: &Store,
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
        let loc_suffix = match (first.path.trim().is_empty(), first.line) {
            (false, Some(line)) => format!(" ({}:{line})", first.path.trim()),
            (false, None) => format!(" ({})", first.path.trim()),
            (true, _) => String::new(),
        };
        format!(
            "[health:{}/{rule_id}] {}{loc_suffix}",
            suite.id,
            first.summary.trim()
        )
    } else if !unique_paths.is_empty() {
        format!(
            "[health:{}/{rule_id}] {count} error findings across {} files: {}",
            suite.id,
            unique_paths.len(),
            first.summary.trim()
        )
    } else {
        format!(
            "[health:{}/{rule_id}] {count} error findings: {}",
            suite.id,
            first.summary.trim()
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

    SourceItem {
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
    }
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

    SourceItem {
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
    }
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
        && snap.resolved_fingerprints.contains_key(RATCHET_OPEN_OCC_KEY)
        && snap.ratchet_binding_id.is_none()
}

fn should_run_due_suite(
    suite: &HealthSuiteConfig,
    prev: Option<&FlywheelHealthSnapshot>,
    req: &HealthRunReq,
    emit_triage: bool,
    now_ms: i64,
) -> bool {
    // Populate initial snapshot on cold boot for `blocking` suites out-of-band so
    // `LandingGate::on_before` has a fresh O(1) Store snapshot without running subprocesses.
    if suite.gate == HealthGateMode::Blocking && prev.is_none() {
        return true;
    }
    // Only backfill missing bindings for actionable `error` violations or metric ratchet
    // breaches — baseline `warning`/`info` findings stay on the read-only scorecard with
    // `binding_id: None` and must never cause 60s re-run loops.
    if emit_triage
        && suite.gate == HealthGateMode::Triage
        && prev.is_some_and(snapshot_has_unbound_triage_breach)
    {
        return true;
    }
    let last_run_at_ms = prev.map(|p| p.last_run_at_ms);
    for matched_path in suite_matching_paths(suite, &req.changed_paths) {
        let changed_at = req
            .path_changed_at_ms
            .get(matched_path)
            .copied()
            .unwrap_or(now_ms);
        if last_run_at_ms.is_none_or(|last| changed_at > last) {
            return true;
        }
    }
    if let Some(ref cron) = suite.schedule_cron {
        let now_min = now_ms.div_euclid(60_000);
        match last_run_at_ms {
            None => {
                if cron_matches_utc_minute(cron, now_ms).unwrap_or(false) {
                    return true;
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
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

fn ensure_grouped_health_triage_binding(
    store: &Store,
    caller: &Caller,
    item: &SourceItem,
    now_ms: i64,
    emitted_count: &mut usize,
) -> Result<String, String> {
    let bid = binding_node_id(&item.source_name, &item.source_item_id);
    match load_binding_node(store, &bid)? {
        None => {
            // Fail-closed Human Triage Gate: ALWAYS Manual -> TriageState::Pending.
            let triage = FlywheelTriage::evaluate_initial(&TriageMode::Manual, item, now_ms);
            let binding = FlywheelBinding::from_source_item(item, triage, None, now_ms);
            commit_binding_cas(store, caller, &binding, None, None)?;
            *emitted_count += 1;
        }
        Some((bnode, mut binding)) => {
            // Re-open if previously auto-closed by a temporary `triage` -> `advisory`/disabled
            // demotion while still unapproved (`Pending`/`Deferred`), without overriding any
            // human `Accepted`/`Rejected` decision.
            if matches!(
                binding.triage_state,
                TriageState::Pending { .. } | TriageState::Deferred { .. }
            ) && binding.execution_phase.is_terminal()
                && binding.metadata.get("health_resolved") == Some(&Value::Bool(true))
            {
                let triage = FlywheelTriage::evaluate_initial(&TriageMode::Manual, item, now_ms);
                let reopened = FlywheelBinding::from_source_item(item, triage, None, now_ms);
                commit_binding_cas(store, caller, &reopened, Some(bnode.version), None)?;
                *emitted_count += 1;
            } else if matches!(binding.triage_state, TriageState::Pending { .. })
                && !binding.execution_phase.is_terminal()
                && binding.revision_fingerprint != item.revision_fingerprint
            {
                // Refresh grouped file list/summary in place while still untriaged without
                // creating a duplicate card or overriding any human decision.
                binding.title = item.title.clone();
                binding.body = item.body.clone();
                binding.file_scopes = item.file_scopes.clone();
                binding.revision_fingerprint = item.revision_fingerprint.clone();
                binding.metadata = item.metadata.clone();
                binding.updated_at_ms = now_ms;
                commit_binding_cas(store, caller, &binding, Some(bnode.version), None)?;
            }
        }
    }
    Ok(bid)
}

fn close_resolved_health_binding(
    store: &Store,
    caller: &Caller,
    bnode: &Node,
    mut binding: FlywheelBinding,
    now_ms: i64,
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
        }
        commit_binding_cas(store, caller, &binding, Some(bnode.version), None)?;
        return Ok(true);
    }
    Ok(false)
}

fn resolve_suite_store_placeholders(
    suite: &HealthSuiteConfig,
    store: &Store,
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
    let mut out = suite.clone();
    out.check_cmd = out
        .check_cmd
        .into_iter()
        .map(|arg| arg.replace("<store>", &resolved))
        .collect();
    Ok(out)
}

/// Runs matching `[flywheel.health.suites]`, enforces ratchets, updates Store history snapshots,
/// and reconciles fingerprinted `gate = "triage"` findings into Flywheel's fail-closed human
/// triage queue (`FlywheelTriage::evaluate_initial(&TriageMode::Manual, ...)`).
pub async fn run_health_suites(
    store: &Store,
    caller: &Caller,
    config: &FlywheelConfig,
    req: &HealthRunReq,
    now_ms: i64,
) -> Result<HealthRunReport, String> {
    let mut out = HealthRunReport::default();
    if !config.enabled || !config.health.enabled {
        return Ok(out);
    }

    let filter_suite = req
        .suite_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let emit_triage = can_emit_triage_bindings(caller);

    for suite in &config.health.suites {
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
        if req.only_due
            && !req.force
            && !should_run_due_suite(suite, prev_snap.as_ref(), req, emit_triage, now_ms)
        {
            continue;
        }

        let default_cwd = resolve_suite_cwd(suite, config);
        let outcome =
            if crate::coordination_health::is_builtin_coordination_axioms_cmd(&suite.check_cmd) {
                execute_builtin_coordination_axioms_suite(
                    suite,
                    store,
                    default_cwd.as_deref(),
                    config.health.ratchet_warn_pct,
                )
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
                    Err(error) => SuiteExecOutcome::Err { error, duration_ms: 0 },
                }
            };
        out.suites_run += 1;

        match outcome {
            SuiteExecOutcome::Err { error, duration_ms } => {
                out.failures += 1;
                let mut snap = prev_snap.unwrap_or_else(|| FlywheelHealthSnapshot {
                    suite_id: suite.id.clone(),
                    label: suite.display_label().to_string(),
                    kind: suite.kind,
                    gate: suite.gate,
                    last_run_at_ms: now_ms,
                    last_status: "error".to_string(),
                    last_error: None,
                    ratchet_ok: false,
                    ratchet_failures: Vec::new(),
                    ratchet_binding_id: None,
                    metrics: Vec::new(),
                    open_violations: Vec::new(),
                    resolved_fingerprints: BTreeMap::new(),
                    history: Vec::new(),
                });
                snap.label = suite.display_label().to_string();
                snap.kind = suite.kind;
                snap.gate = suite.gate;
                snap.last_run_at_ms = now_ms;
                snap.last_status = "error".to_string();
                snap.last_error = Some(error.clone());
                snap.ratchet_ok = false;
                snap.ratchet_failures = vec![error.clone()];
                snap.history.push(HealthHistoryPoint {
                    ts_ms: now_ms,
                    status: "error".to_string(),
                    ratchet_ok: false,
                    violation_count: snap.open_violations.len(),
                    duration_ms,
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
                        "ratchet_ok": false,
                        "error": error,
                    })),
                )?;
                out.results.push(HealthSuiteRunResult {
                    suite_id: suite.id.clone(),
                    status: "error".to_string(),
                    ratchet_ok: false,
                    ratchet_failures: snap.ratchet_failures,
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
                duration_ms,
            } => {
                let ratchet_ok = ratchet_failures.is_empty();
                let effective_status = if !ratchet_ok || report.status == HealthStatus::Fail {
                    out.failures += 1;
                    "fail".to_string()
                } else {
                    report.status.as_str().to_string()
                };

                let mut prev = prev_snap.unwrap_or_else(|| FlywheelHealthSnapshot {
                    suite_id: suite.id.clone(),
                    label: suite.display_label().to_string(),
                    kind: suite.kind,
                    gate: suite.gate,
                    last_run_at_ms: now_ms,
                    last_status: effective_status.clone(),
                    last_error: None,
                    ratchet_ok,
                    ratchet_failures: Vec::new(),
                    ratchet_binding_id: None,
                    metrics: Vec::new(),
                    open_violations: Vec::new(),
                    resolved_fingerprints: BTreeMap::new(),
                    history: Vec::new(),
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
                    if v.severity == HealthSeverity::Error {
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

                for (rule_id, group_vs) in &error_groups {
                    let (occ, prev_bid) = match prev_error_rules.remove(rule_id) {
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
                            let bid = ensure_grouped_health_triage_binding(
                                store,
                                caller,
                                &item,
                                now_ms,
                                &mut emitted_count,
                            )?;
                            active_binding_ids.insert(bid.clone());
                            Some(bid)
                        } else if !emit_triage {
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
                        let bid = ensure_grouped_health_triage_binding(
                            store,
                            caller,
                            &item,
                            now_ms,
                            &mut emitted_count,
                        )?;
                        active_binding_ids.insert(bid.clone());
                        next_ratchet_bid = Some(bid);
                    } else if !emit_triage {
                        next_ratchet_bid = prev_ratchet_bid;
                    }
                } else if let Some(prev_occ) = prev_ratchet_open_occ {
                    prev.resolved_fingerprints
                        .insert(RATCHET_OCC_KEY.to_string(), prev_occ);
                    if emit_triage {
                        if let Some(bid) = prev_ratchet_bid {
                            if closed_binding_ids.insert(bid.clone()) {
                                if let Some((bnode, binding)) = load_binding_node(store, &bid)? {
                                    if close_resolved_health_binding(
                                        store, caller, &bnode, binding, now_ms,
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
                    let (occ, binding_id) = if v.severity == HealthSeverity::Error {
                        let rid = normalized_rule_id(suite, &v.gate_id);
                        let (rule_occ, ref rule_bid) = active_rule_state[&rid];
                        let effective_bid = rule_bid.clone().or_else(|| {
                            // Preserve existing grouped binding_id across non-triage (agent) runs.
                            (!emit_triage)
                                .then(|| prev_v.as_ref().and_then(|p| p.binding_id.clone()))
                                .flatten()
                        });
                        (rule_occ, effective_bid)
                    } else {
                        // Warning/info findings stay scorecard-only (`binding_id: None`).
                        let fp_occ = match prev_v.as_ref() {
                            Some(p) => p.occurrence,
                            None => prev
                                .resolved_fingerprints
                                .remove(&v.fingerprint)
                                .map(|n| n.saturating_add(1))
                                .unwrap_or(1),
                        };
                        (fp_occ, None)
                    };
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
                    });
                }

                // Close grouped triage bindings for error rules that fully cleared and record
                // their occurrence so future re-introductions emit a fresh `occ-(N+1)` card.
                for (rule_id, (stale_occ, stale_bids)) in prev_error_rules {
                    prev.resolved_fingerprints
                        .insert(rule_occ_key(&rule_id), stale_occ);
                    if emit_triage {
                        for bid in stale_bids {
                            if !active_binding_ids.contains(&bid)
                                && closed_binding_ids.insert(bid.clone())
                            {
                                if let Some((bnode, binding)) = load_binding_node(store, &bid)? {
                                    if close_resolved_health_binding(
                                        store, caller, &bnode, binding, now_ms,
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
                if emit_triage {
                    let suite_source = format!("health:{}", suite.id);
                    for (bnode, binding) in load_all_bindings(store)? {
                        if binding.source_name != suite_source
                            || active_binding_ids.contains(&bnode.id)
                            || !closed_binding_ids.insert(bnode.id.clone())
                        {
                            continue;
                        }
                        if close_resolved_health_binding(store, caller, &bnode, binding, now_ms)? {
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

                prev.label = suite.display_label().to_string();
                prev.kind = suite.kind;
                prev.gate = suite.gate;
                prev.last_run_at_ms = now_ms;
                prev.last_status = effective_status.clone();
                prev.last_error = None;
                prev.ratchet_ok = ratchet_ok;
                prev.ratchet_failures = ratchet_failures.clone();
                prev.ratchet_binding_id = next_ratchet_bid;
                prev.metrics = report.metrics.clone();
                prev.open_violations = next_open;
                prev.history.push(HealthHistoryPoint {
                    ts_ms: now_ms,
                    status: effective_status.clone(),
                    ratchet_ok,
                    violation_count: report.violations.len(),
                    duration_ms,
                    metric_values,
                });
                trim_history(&mut prev.history, config.health.history_limit);

                let mut trace_payload = json!({
                    "suite_id": suite.id,
                    "report_kind": report.kind,
                    "status": effective_status,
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
                commit_snapshot_cas(
                    store,
                    caller,
                    &prev,
                    prev_ver,
                    Some(trace_payload),
                )?;

                out.triage_emitted += emitted_count;
                out.triage_resolved += resolved_count;
                out.results.push(HealthSuiteRunResult {
                    suite_id: suite.id.clone(),
                    status: effective_status,
                    ratchet_ok,
                    ratchet_failures,
                    metrics_count: report.metrics.len(),
                    violations_count: report.violations.len(),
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
            if close_resolved_health_binding(store, caller, &bnode, binding, now_ms)? {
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
    pub kind: HealthSuiteKind,
    pub gate: HealthGateMode,
    pub enabled: bool,
    pub last_run_at_ms: Option<i64>,
    pub last_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub ratchet_ok: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ratchet_failures: Vec<String>,
    #[serde(default)]
    pub metrics: Vec<HealthMetric>,
    #[serde(default)]
    pub open_violations: Vec<ActiveViolationState>,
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
    pub open_triage_count: usize,
    pub suites: Vec<HealthSuiteStatus>,
}

/// Reads persisted `flywheel_health_snapshot` and open `flywheel_binding` health triage items.
pub fn query_health_status(
    store: &Store,
    config: &FlywheelConfig,
    now_ms: i64,
) -> Result<HealthStatusReport, String> {
    let mut snapshots: BTreeMap<String, FlywheelHealthSnapshot> = load_health_snapshots(store)?
        .into_iter()
        .map(|s| (s.suite_id.clone(), s))
        .collect();

    let mut open_triage_by_suite: BTreeMap<String, usize> = BTreeMap::new();
    for (_node, binding) in load_all_bindings(store)? {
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

    let mut suites = Vec::new();
    for cfg_suite in &config.health.suites {
        let snap = snapshots.remove(&cfg_suite.id);
        let open_triage = open_triage_by_suite.get(&cfg_suite.id).copied().unwrap_or(0);
        match snap {
            Some(s) => suites.push(HealthSuiteStatus {
                suite_id: cfg_suite.id.clone(),
                label: cfg_suite.display_label().to_string(),
                kind: cfg_suite.kind,
                gate: cfg_suite.gate,
                enabled: cfg_suite.enabled,
                last_run_at_ms: Some(s.last_run_at_ms),
                last_status: s.last_status,
                last_error: s.last_error,
                ratchet_ok: s.ratchet_ok,
                ratchet_failures: s.ratchet_failures,
                metrics: s.metrics,
                open_violations: s.open_violations,
                open_triage_count: open_triage,
                history: s.history,
            }),
            None => suites.push(HealthSuiteStatus {
                suite_id: cfg_suite.id.clone(),
                label: cfg_suite.display_label().to_string(),
                kind: cfg_suite.kind,
                gate: cfg_suite.gate,
                enabled: cfg_suite.enabled,
                last_run_at_ms: None,
                last_status: "pending".to_string(),
                last_error: None,
                ratchet_ok: true,
                ratchet_failures: Vec::new(),
                metrics: Vec::new(),
                open_violations: Vec::new(),
                open_triage_count: open_triage,
                history: Vec::new(),
            }),
        }
    }

    // Preserve any persisted suites not currently in config (e.g., disabled/removed history).
    for (sid, s) in snapshots {
        let open_triage = open_triage_by_suite.get(&sid).copied().unwrap_or(0);
        suites.push(HealthSuiteStatus {
            suite_id: sid,
            label: if s.label.is_empty() {
                s.suite_id.clone()
            } else {
                s.label
            },
            kind: s.kind,
            gate: s.gate,
            enabled: false,
            last_run_at_ms: Some(s.last_run_at_ms),
            last_status: s.last_status,
            last_error: s.last_error,
            ratchet_ok: s.ratchet_ok,
            ratchet_failures: s.ratchet_failures,
            metrics: s.metrics,
            open_violations: s.open_violations,
            open_triage_count: open_triage,
            history: s.history,
        });
    }

    let open_triage_count = open_triage_by_suite.values().sum();
    Ok(HealthStatusReport {
        now_ms,
        enabled: config.enabled && config.health.enabled,
        ratchet_warn_pct: config.health.ratchet_warn_pct,
        open_triage_count,
        suites,
    })
}
