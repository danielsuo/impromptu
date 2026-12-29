//! Pure `HealthReport` parser, strict monotonic ratchet-file evaluator (`OD-2`), 5-field UTC cron
//! validator/matcher, and `trigger_paths` glob helpers for `[flywheel.health]`.

use super::{
    policy, HealthReport, HealthStatus, MetricDirection, HEALTH_REPORT_SCHEMA_VERSION,
    RATCHET_FILE_SCHEMA_VERSION,
};
use crate::config::{FlywheelConfig, HealthSuiteConfig};
use chrono::{Datelike, TimeZone, Timelike, Utc};
use globset::{Glob, GlobSet, GlobSetBuilder};
use impromptu_core::pkg::runtime::parse_toml_str;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Deserialize)]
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

pub(super) fn parse_cron_field(field: &str, min: u32, max: u32) -> Result<Vec<u32>, String> {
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
/// `baseline` fields, populating `metric.baseline` values from `ratchet_path`.
pub fn evaluate_ratchet(
    report: &mut HealthReport,
    ratchet_path: Option<&Path>,
) -> Result<Vec<String>, String> {
    evaluate_ratchet_with_warn(report, ratchet_path, 100)
}

/// Evaluates monotonic metric ratchets against `ratchet_path` (if provided) and inline
/// `baseline` fields, populating `metric.baseline` values from `ratchet_path`.
///
/// Only hard limit breaches (`value > limit` for `down`, `value < limit` for `up`) and missing
/// required ratchet-file metrics fail the ratchet; within-limit metrics (including tightened
/// ceilings where `value == limit` or `>= _warn_pct%` of the goal-to-limit span) stay green
/// (`specs/flywheel.md` §2.3, `OD-2`).
pub fn evaluate_ratchet_with_warn(
    report: &mut HealthReport,
    ratchet_path: Option<&Path>,
    _warn_pct: u8,
) -> Result<Vec<String>, String> {
    evaluate_ratchet_detailed(report, ratchet_path).map(|(all, _)| all)
}

pub(super) fn evaluate_ratchet_detailed(
    report: &mut HealthReport,
    ratchet_path: Option<&Path>,
) -> Result<(Vec<String>, Vec<String>), String> {
    let ratchet = ratchet_path.map(load_ratchet_file).transpose()?;
    let mut failures = Vec::new();
    let mut seen_ids = BTreeSet::new();

    for m in &mut report.metrics {
        let mid = m.id.trim().to_string();
        seen_ids.insert(mid.clone());
        let file_limit = ratchet.as_ref().and_then(|r| r.metrics.get(&mid).copied());
        if let Some(rv) = file_limit {
            m.baseline = Some(rv);
        }
        if let Some(lim) = file_limit.or(m.baseline) {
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
                _ => {}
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

pub(super) fn resolve_suite_cwd(
    suite: &HealthSuiteConfig,
    config: &FlywheelConfig,
) -> Option<PathBuf> {
    suite
        .working_dir
        .as_deref()
        .or(config.promotion.workspace_root.as_deref())
        .or(config.workspace.root.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

pub(super) fn resolve_ratchet_path(
    suite: &HealthSuiteConfig,
    cwd: Option<&Path>,
) -> Option<PathBuf> {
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
            policy::globset_matches_path(&gs, trimmed).then_some(trimmed)
        })
        .collect()
}

pub(super) fn extract_explicit_baseline_capped_fps(raw: &str) -> BTreeSet<String> {
    let Ok(val) = serde_json::from_str::<Value>(raw.trim()) else {
        return BTreeSet::new();
    };
    let Some(arr) = val.get("violations").and_then(Value::as_array) else {
        return BTreeSet::new();
    };
    arr.iter()
        .filter(|v| v.get("baseline_capped").and_then(Value::as_bool) == Some(true))
        .filter_map(|v| v.get("fingerprint").and_then(Value::as_str))
        .filter(|fp| !fp.trim().is_empty())
        .map(str::to_string)
        .collect()
}

pub fn suite_matches_paths(suite: &HealthSuiteConfig, paths: &[String]) -> bool {
    !suite_matching_paths(suite, paths).is_empty()
}
