//! Shared percentile, trend-delta, open-task fingerprint lookup, and consecutive-breach
//! hysteresis helpers for runtime budget-based `[flywheel.health]` suites.

use super::{
    FlywheelHealthSnapshot, HealthMetric, HealthReport, HealthSeverity, HealthStatus,
    HealthViolation, MetricDirection,
};
use crate::coordination_health::is_terminal_task;
use impromptu_core::state::{Node, NodeQuery, StoreBackend, StoreBackendExt};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// Default number of consecutive failing runs required before a budget breach escalates from
/// `warning` (scorecard-only) to `error` (eligible for deduplicated `gate = "triage"` intake).
pub const DEFAULT_CONSECUTIVE_BREACHES: usize = 2;

const MAX_OPEN_TASK_SCAN: usize = 4_000;
const HEALTH_FP_TAG_PREFIX: &str = "health_fp:";

/// Rounds a finite scalar to 3 decimal places for stable `HealthReport` JSON output.
pub(crate) fn round_3(v: f64) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    let rounded = (v * 1000.0).round() / 1000.0;
    if rounded == 0.0 {
        0.0
    } else {
        rounded
    }
}

/// Formats a finite scalar concisely without trailing `.0` noise for integers.
pub(crate) fn fmt_num(v: f64) -> String {
    if v.fract().abs() < 1e-9 && v.abs() < 1e12 {
        format!("{}", v as i64)
    } else {
        format!("{v:.1}")
    }
}

/// Linear-interpolated percentile (`0.0..=100.0`) over finite samples. Returns `None` when empty.
pub(crate) fn percentile(values: &[f64], pct: f64) -> Option<f64> {
    let mut sorted: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    if sorted.is_empty() {
        return None;
    }
    sorted.sort_by(f64::total_cmp);
    let clamped = pct.clamp(0.0, 100.0);
    let rank = (sorted.len() - 1) as f64 * (clamped / 100.0);
    let lo = rank.floor() as usize;
    let hi = rank.ceil() as usize;
    let raw = if lo == hi {
        sorted[lo]
    } else {
        sorted[lo] + (sorted[hi] - sorted[lo]) * (rank - lo as f64)
    };
    Some(round_3(raw))
}

/// Returns the most recent finite recorded value for `metric_id` from a prior non-error run.
pub(crate) fn previous_metric_value(
    prev: Option<&FlywheelHealthSnapshot>,
    metric_id: &str,
) -> Option<f64> {
    let snap = prev?;
    for pt in snap.history.iter().rev() {
        if pt.status == "error" {
            continue;
        }
        if let Some(&val) = pt.metric_values.get(metric_id) {
            if val.is_finite() {
                return Some(val);
            }
        }
    }
    None
}

/// Builds a concise `trend: ...` annotation comparing `current` against the last recorded sample
/// (for lower-is-better metrics).
pub(crate) fn format_down_trend(
    prev: Option<&FlywheelHealthSnapshot>,
    metric_id: &str,
    current: f64,
    unit: &str,
) -> String {
    let Some(prior) = previous_metric_value(prev, metric_id) else {
        return "trend: baseline (first sample)".to_string();
    };
    let delta = current - prior;
    let eps = (prior.abs() * 0.01).max(0.05);
    let dir = if delta < -eps {
        "improving"
    } else if delta > eps {
        "worsening"
    } else {
        "flat"
    };
    let sign = if delta > 0.0 { "+" } else { "" };
    let unit_sep = if unit.is_empty() || unit == "%" { "" } else { " " };
    format!(
        "trend: {dir} (prev {}{unit_sep}{unit}, {sign}{}{unit_sep}{unit})",
        fmt_num(prior),
        fmt_num(delta),
    )
}

/// Counts consecutive runs (including the current breaching run) where `metric_id > fail_limit`.
///
/// Walks `prev.history` newest-first, skipping `status == "error"` points (transient runner errors
/// neither increment nor erase a streak) and stopping at the first non-error run where the metric
/// was at/below `fail_limit` or absent (e.g. `insufficient_data`).
pub(crate) fn consecutive_upper_breaches(
    prev: Option<&FlywheelHealthSnapshot>,
    metric_id: &str,
    fail_limit: f64,
) -> usize {
    let mut streak = 1usize;
    let Some(snap) = prev else {
        return streak;
    };
    for pt in snap.history.iter().rev() {
        if pt.status == "error" {
            continue;
        }
        match pt.metric_values.get(metric_id).copied() {
            Some(v) if v.is_finite() && v > fail_limit => {
                streak = streak.saturating_add(1);
            }
            _ => break,
        }
    }
    streak
}

/// Returns `true` when `prev` already holds an active `Error`-severity bound `flywheel_binding`
/// for `gate_id` or `fingerprint`, so the evaluator keeps emitting `Error` and lets `health.rs`
/// retain/deduplicate the existing binding instead of prematurely closing it.
///
/// `Warning`-severity rows are intentionally excluded: when a rule dips from `Error` into
/// `Warning`, `health.rs` preserves `binding_id` on the row while dropping the rule from
/// `prev_error_rules` and advancing `resolved_fingerprints`, so re-escalating must re-check
/// `open_task_fps` to avoid minting a duplicate `occ-N` binding while a fix task is still open.
pub(crate) fn has_prior_binding(
    prev: Option<&FlywheelHealthSnapshot>,
    gate_id: &str,
    fingerprint: &str,
) -> bool {
    let Some(snap) = prev else {
        return false;
    };
    snap.open_violations.iter().any(|v| {
        v.severity == HealthSeverity::Error
            && v.binding_id.is_some()
            && (v.fingerprint == fingerprint || v.gate_id.trim() == gate_id.trim())
    })
}

/// Extracts a map of `fingerprint -> task_id` for open (non-terminal, non-deleted) `task` nodes
/// that explicitly carry a health fingerprint via tag (`health_fp:<fp>` or `<fp>`),
/// `body.health_fingerprint`, or `body.dedup_key`.
pub(crate) fn open_task_fingerprints_from_nodes(nodes: &[Node]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for node in nodes {
        if node.deleted || is_terminal_task(&node.tags, &node.body) {
            continue;
        }
        record_open_task_fingerprints(&node.id, &node.tags, &node.body, &mut out);
    }
    out
}

/// Records any explicit health fingerprint markers from a single open task row.
pub(crate) fn record_open_task_fingerprints(
    task_id: &str,
    tags: &[String],
    body: &Value,
    out: &mut BTreeMap<String, String>,
) {
    let mut insert = |raw: &str| {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            out.entry(trimmed.to_string())
                .or_insert_with(|| task_id.to_string());
        }
    };
    for tag in tags {
        if let Some(fp) = tag.strip_prefix(HEALTH_FP_TAG_PREFIX) {
            insert(fp);
        } else if tag.starts_with("cycle-time:") || tag.starts_with("ui-latency:") {
            insert(tag);
        }
    }
    for key in ["health_fingerprint", "dedup_key"] {
        if let Some(fp) = body.get(key).and_then(Value::as_str) {
            insert(fp);
        }
    }
}

/// Loads open-task fingerprint markers from `store` (bounded, fail-open on read error).
pub(crate) fn load_open_task_fingerprints(store: &dyn StoreBackend) -> BTreeMap<String, String> {
    let Ok(nodes) = store.node_query(NodeQuery {
        owner: None,
        tags: vec!["task".to_string()],
        limit: Some(MAX_OPEN_TASK_SCAN),
        ..Default::default()
    }) else {
        return BTreeMap::new();
    };
    open_task_fingerprints_from_nodes(&nodes)
}

/// Lower-is-better budget thresholds (`target <= warn <= fail`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct UpperBudget {
    pub target: f64,
    pub warn: f64,
    pub fail: f64,
}

/// Input bundle for evaluating one lower-is-better metric with hysteresis and trend formatting.
pub(crate) struct UpperBudgetCheck<'a> {
    pub suite_id: &'a str,
    pub metric_id: &'a str,
    pub label: &'a str,
    pub unit: &'a str,
    pub value: f64,
    pub budget: UpperBudget,
    pub gate_id: &'a str,
    pub fingerprint: &'a str,
    pub path: &'a str,
    pub context: &'a str,
    pub required_consecutive: usize,
    pub prev: Option<&'a FlywheelHealthSnapshot>,
    pub open_task_fps: &'a BTreeMap<String, String>,
}

/// Outcome of [`evaluate_upper_budget`].
pub(crate) struct BudgetEval {
    pub metric: HealthMetric,
    pub violation: Option<HealthViolation>,
    pub status: HealthStatus,
}

/// Evaluates one lower-is-better metric against `target` / `warn` / `fail` with
/// `required_consecutive`-run breach hysteresis.
///
/// Leaves `metric.baseline = None` and sets `metric.target = Some(budget.target)` so a single
/// transient spike never bypasses hysteresis through `health.rs`'s immediate ratchet-breach
/// emitter, while still surfacing `value` vs `target` (`at_goal` / `above_goal`) on the scorecard.
pub(crate) fn evaluate_upper_budget(chk: &UpperBudgetCheck<'_>) -> BudgetEval {
    let value = round_3(chk.value);
    let unit_sep = if chk.unit.is_empty() || chk.unit == "%" {
        ""
    } else {
        " "
    };
    let trend = format_down_trend(chk.prev, chk.metric_id, value, chk.unit);
    let req = chk.required_consecutive.max(1);
    let budget_note = format!(
        "budget: target <= {}{unit_sep}{}, warn > {}{unit_sep}{}, fail > {}{unit_sep}{}",
        fmt_num(chk.budget.target),
        chk.unit,
        fmt_num(chk.budget.warn),
        chk.unit,
        fmt_num(chk.budget.fail),
        chk.unit,
    );
    let desc = if chk.context.is_empty() {
        format!("{budget_note}; {trend}.")
    } else {
        format!("{}; {budget_note}; {trend}.", chk.context)
    };
    let metric = HealthMetric {
        id: chk.metric_id.to_string(),
        label: chk.label.to_string(),
        description: Some(desc),
        value,
        unit: chk.unit.to_string(),
        direction: MetricDirection::Down,
        baseline: None,
        target: Some(chk.budget.target),
    };

    if value > chk.budget.fail {
        let streak = consecutive_upper_breaches(chk.prev, chk.metric_id, chk.budget.fail);
        let prior_bound = has_prior_binding(chk.prev, chk.gate_id, chk.fingerprint);
        let existing_task = if prior_bound {
            None
        } else {
            let effective_suite = chk
                .prev
                .map(|s| s.suite_id.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or(chk.suite_id);
            let rule_dedup_key = format!("health:{effective_suite}:rule:{}", chk.gate_id.trim());
            chk.open_task_fps
                .get(chk.fingerprint)
                .or_else(|| chk.open_task_fps.get(&rule_dedup_key))
                .map(String::as_str)
        };
        let (severity, status, summary, gate_note) = if streak < req {
            (
                HealthSeverity::Warning,
                HealthStatus::Warn,
                format!(
                    "{} is {}{unit_sep}{} (exceeds fail budget {}{unit_sep}{}; consecutive breach {streak}/{req}, holding triage)",
                    chk.label,
                    fmt_num(value),
                    chk.unit,
                    fmt_num(chk.budget.fail),
                    chk.unit,
                ),
                format!(
                    "hysteresis_hold: {streak}/{req} consecutive breaches (requires {req} before filing triage)"
                ),
            )
        } else if let Some(task_id) = existing_task {
            (
                HealthSeverity::Warning,
                HealthStatus::Fail,
                format!(
                    "{} is {}{unit_sep}{} (exceeds fail budget {}{unit_sep}{}; breach {streak}/{req}, already tracked by {task_id})",
                    chk.label,
                    fmt_num(value),
                    chk.unit,
                    fmt_num(chk.budget.fail),
                    chk.unit,
                ),
                format!(
                    "deduplicated: open task {task_id} already carries fingerprint '{}'; suppressed duplicate triage",
                    chk.fingerprint
                ),
            )
        } else {
            (
                HealthSeverity::Error,
                HealthStatus::Fail,
                format!(
                    "{} is {}{unit_sep}{} (exceeds fail budget {}{unit_sep}{}; {streak} consecutive breaches)",
                    chk.label,
                    fmt_num(value),
                    chk.unit,
                    fmt_num(chk.budget.fail),
                    chk.unit,
                ),
                format!("confirmed_breach: {streak}/{req} consecutive runs above fail budget"),
            )
        };
        let detail = if chk.context.is_empty() {
            format!("{gate_note}; {budget_note}; {trend}")
        } else {
            format!("{gate_note}; {}; {budget_note}; {trend}", chk.context)
        };
        return BudgetEval {
            metric,
            violation: Some(HealthViolation {
                fingerprint: chk.fingerprint.to_string(),
                gate_id: chk.gate_id.to_string(),
                severity,
                summary,
                path: chk.path.to_string(),
                line: None,
                detail,
            }),
            status,
        };
    }

    if value > chk.budget.warn {
        let summary = format!(
            "{} is {}{unit_sep}{} (above warn budget {}{unit_sep}{}, fail > {}{unit_sep}{})",
            chk.label,
            fmt_num(value),
            chk.unit,
            fmt_num(chk.budget.warn),
            chk.unit,
            fmt_num(chk.budget.fail),
            chk.unit,
        );
        let detail = if chk.context.is_empty() {
            format!("warn_only; {budget_note}; {trend}")
        } else {
            format!("warn_only; {}; {budget_note}; {trend}", chk.context)
        };
        return BudgetEval {
            metric,
            violation: Some(HealthViolation {
                fingerprint: chk.fingerprint.to_string(),
                gate_id: chk.gate_id.to_string(),
                severity: HealthSeverity::Warning,
                summary,
                path: chk.path.to_string(),
                line: None,
                detail,
            }),
            status: HealthStatus::Warn,
        };
    }

    BudgetEval {
        metric,
        violation: None,
        status: HealthStatus::Pass,
    }
}

/// Combines two [`HealthStatus`] values, keeping the more severe one.
pub(crate) fn merge_status(a: HealthStatus, b: HealthStatus) -> HealthStatus {
    match (a, b) {
        (HealthStatus::Fail, _) | (_, HealthStatus::Fail) => HealthStatus::Fail,
        (HealthStatus::Warn, _) | (_, HealthStatus::Warn) => HealthStatus::Warn,
        (HealthStatus::Pass, HealthStatus::Pass) => HealthStatus::Pass,
    }
}

/// Sorts violations deterministically by severity, gate ID, then fingerprint.
pub(crate) fn sort_violations(violations: &mut [HealthViolation]) {
    violations.sort_by(|a, b| {
        a.severity
            .cmp(&b.severity)
            .then_with(|| a.gate_id.cmp(&b.gate_id))
            .then_with(|| a.fingerprint.cmp(&b.fingerprint))
    });
}

/// Reads the next string value for a `builtin:*` CLI flag.
pub(crate) fn next_arg_str<'a>(
    cmd: &str,
    args: &'a [String],
    idx: &mut usize,
) -> Result<&'a str, String> {
    let flag = &args[*idx];
    let Some(val) = args.get(*idx + 1) else {
        return Err(format!("{cmd}: flag '{flag}' requires a value"));
    };
    *idx += 1;
    let trimmed = val.trim();
    if trimmed.is_empty() {
        return Err(format!("{cmd}: flag '{flag}' must not be empty"));
    }
    Ok(trimmed)
}

/// Parses a bounded `usize` flag value for a `builtin:*` suite.
pub(crate) fn next_arg_usize(
    cmd: &str,
    args: &[String],
    idx: &mut usize,
    min: usize,
    max: usize,
) -> Result<usize, String> {
    let flag = args[*idx].clone();
    let raw = next_arg_str(cmd, args, idx)?;
    let val = raw
        .parse::<usize>()
        .map_err(|_| format!("{cmd}: invalid integer '{raw}' for '{flag}'"))?;
    if val < min || val > max {
        return Err(format!("{cmd}: '{flag}' must be in {min}..={max}, got {val}"));
    }
    Ok(val)
}

/// Parses a bounded `u64` flag value for a `builtin:*` suite.
pub(crate) fn next_arg_u64(
    cmd: &str,
    args: &[String],
    idx: &mut usize,
    min: u64,
    max: u64,
) -> Result<u64, String> {
    let flag = args[*idx].clone();
    let raw = next_arg_str(cmd, args, idx)?;
    let val = raw
        .parse::<u64>()
        .map_err(|_| format!("{cmd}: invalid integer '{raw}' for '{flag}'"))?;
    if val < min || val > max {
        return Err(format!("{cmd}: '{flag}' must be in {min}..={max}, got {val}"));
    }
    Ok(val)
}

/// Parses a finite non-negative `f64` flag value for a `builtin:*` suite.
pub(crate) fn next_arg_f64(
    cmd: &str,
    args: &[String],
    idx: &mut usize,
    min: f64,
) -> Result<f64, String> {
    let flag = args[*idx].clone();
    let raw = next_arg_str(cmd, args, idx)?;
    let val = raw
        .parse::<f64>()
        .map_err(|_| format!("{cmd}: invalid number '{raw}' for '{flag}'"))?;
    if !val.is_finite() || val < min {
        return Err(format!("{cmd}: '{flag}' must be finite and >= {min}, got '{raw}'"));
    }
    Ok(val)
}

/// Renders a concise human-readable summary of a [`HealthReport`] for CLI output.
pub(crate) fn format_health_report_text(report: &HealthReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Health suite ({}) -> status: {}",
        report.suite_id,
        report.status.as_str()
    );
    if let Some(ref desc) = report.description {
        let _ = writeln!(out, "  {desc}");
    }
    if !report.metrics.is_empty() {
        let _ = writeln!(out, "Metrics:");
        for m in &report.metrics {
            let sep = if m.unit.is_empty() || m.unit == "%" { "" } else { " " };
            let tgt = match m.target {
                Some(t) => {
                    let op = match m.direction {
                        MetricDirection::Down => "<=",
                        MetricDirection::Up => ">=",
                    };
                    format!(" (target {op} {}{sep}{})", fmt_num(t), m.unit)
                }
                None => String::new(),
            };
            let _ = writeln!(
                out,
                "  - {}: {}{sep}{}{tgt}",
                m.id,
                fmt_num(m.value),
                m.unit
            );
        }
    }
    if !report.violations.is_empty() {
        let _ = writeln!(out, "Findings:");
        for v in &report.violations {
            let _ = writeln!(
                out,
                "  - [{}] {}: {}",
                v.severity.as_str(),
                v.gate_id,
                v.summary
            );
        }
    }
    out
}
