//! Standing, read-only UI First-Element & View-Transition Latency health check for
//! `[flywheel.health]` (`suite_id = "ui-latency-health"`,
//! `check_cmd = ["builtin:ui_latency_health", ...]`).
//!
//! Probes a running Impromptu UI over HTTP (`/readyz`, `GET /`) and headless Chromium CDP
//! (blocking all mutating `/api/*` requests via `Fetch.requestPaused`) across:
//! - Cold initial load and warm reloads: TTFB, Time-to-First-UI-Element (`TTFE`, first visible
//!   paint/shell element before streamed data), interactive mount, pre-paint render-blocking
//!   CSS/JS resources, pre-paint `/api/*` awaits, and long tasks (`> 50 ms`).
//! - Primary view transitions (`chat`, `thread`, `tasks`, `channels`, `board`, `files`,
//!   `settings`, plus mounted workbench slots `flywheel`, `agents`, `quota`, `views`, `diff`):
//!   click/navigation -> `2×rAF` first content paint and interactive settle p50/p95.
//!   Unmounted views (or empty-feed threads) are reported honestly as skipped, never fabricated.

pub(crate) mod cdp;

pub use cdp::{is_readonly_api_request, run_ui_latency_probe};

use crate::config::{HealthGateMode, HealthSuiteConfig, HealthSuiteKind};
use crate::health::budgets::{
    evaluate_upper_budget, fmt_num, format_down_trend, load_open_task_fingerprints, merge_status,
    next_arg_f64, next_arg_str, next_arg_u64, next_arg_usize, percentile, round_3, sort_violations,
    UpperBudget, UpperBudgetCheck, DEFAULT_CONSECUTIVE_BREACHES,
};
use crate::health::{
    FlywheelHealthSnapshot, HealthMetric, HealthReport, HealthSeverity, HealthStatus,
    HealthViolation, MetricDirection, HEALTH_REPORT_SCHEMA_VERSION,
};
use impromptu_core::plugin::is_valid_plugin_ident;
use impromptu_core::state::StoreBackend;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

pub const UI_LATENCY_HEALTH_SUITE_ID: &str = "ui-latency-health";
pub const UI_LATENCY_HEALTH_KIND: &str = "runtime";
pub const BUILTIN_UI_LATENCY_HEALTH_CMD: &str = "builtin:ui_latency_health";
pub const UI_LATENCY_HEALTH_DESCRIPTION: &str =
    "Read-only live HTTP + headless CDP probe measuring cold/warm Time-to-First-UI-Element, \
     interactive mount, pre-paint blocking awaits/resources, and primary view-transition p50/p95.";

// Unified `EFF-UI-*` rule-ID taxonomy aligned with `runtime-efficiency` (`EFF-KV/LAND/PROV-*`)
// and `specs/instant-local-ui.md` §2 KPIs.
pub const RULE_UI_COLD_TTFE: &str = "EFF-UI-01";
pub const RULE_UI_WARM_TTFE: &str = "EFF-UI-02";
pub const RULE_UI_TRANSITION_P95: &str = "EFF-UI-03";
pub const RULE_UI_PREPAINT_BLOCK: &str = "EFF-UI-04";
pub const RULE_UI_LONG_TASKS: &str = "EFF-UI-05";
pub const RULE_UI_SHELL_CACHE: &str = "EFF-UI-06";
pub const RULE_UI_FIRST_MSG: &str = "EFF-UI-07";
pub const RULE_UI_PAYLOAD: &str = "EFF-UI-08";
pub const RULE_UI_PROBE_UNAVAILABLE: &str = "EFF-UI-UNAVAIL";
pub const RULE_UI_INSUFFICIENT_DATA: &str = "EFF-UI-INFO";

pub const DEFAULT_UI_LATENCY_TIMEOUT_SECS: u64 = 90;
pub const DEFAULT_UI_WARM_LOAD_SAMPLES: usize = 2;
pub const DEFAULT_UI_TRANSITION_SAMPLES: usize = 2;
pub const DEFAULT_UI_TTFE_TARGET_MS: f64 = 100.0;
pub const DEFAULT_UI_TTFE_WARN_MS: f64 = 100.0;
pub const DEFAULT_UI_TTFE_FAIL_MS: f64 = 300.0;
pub const DEFAULT_UI_TRANSITION_TARGET_MS: f64 = 150.0;
pub const DEFAULT_UI_TRANSITION_WARN_MS: f64 = 150.0;
pub const DEFAULT_UI_TRANSITION_FAIL_MS: f64 = 300.0;
pub const DEFAULT_UI_INTERACTIVE_TARGET_MS: f64 = 500.0;
pub const DEFAULT_UI_LONG_TASKS_FAIL_COUNT: usize = 3;
pub const DEFAULT_UI_HTTP_TTFB_TARGET_MS: f64 = 25.0;
pub const DEFAULT_UI_HTTP_304_TARGET_MS: f64 = 3.0;
pub const DEFAULT_UI_HTTP_304_WARN_MS: f64 = 25.0;
pub const DEFAULT_UI_HTTP_304_FAIL_MS: f64 = 150.0;
pub const DEFAULT_UI_COLD_FCP_TARGET_MS: f64 = 200.0;
pub const DEFAULT_UI_WARM_FCP_TARGET_MS: f64 = 80.0;
pub const DEFAULT_UI_COLD_FIRST_MSG_TARGET_MS: f64 = 300.0;
pub const DEFAULT_UI_COLD_FIRST_MSG_WARN_MS: f64 = 550.0;
pub const DEFAULT_UI_COLD_FIRST_MSG_FAIL_MS: f64 = 2_000.0;
pub const DEFAULT_UI_COLD_JS_WIRE_TARGET_KIB: f64 = 220.0;
pub const DEFAULT_UI_COLD_JS_WIRE_WARN_KIB: f64 = 420.0;
pub const DEFAULT_UI_COLD_JS_WIRE_FAIL_KIB: f64 = 750.0;
pub const DEFAULT_UI_COLD_API_WIRE_TARGET_KIB: f64 = 60.0;
pub const DEFAULT_UI_COLD_API_WIRE_WARN_KIB: f64 = 120.0;
pub const DEFAULT_UI_COLD_API_WIRE_FAIL_KIB: f64 = 512.0;
pub const DEFAULT_UI_WARM_FROZEN_VIEWS_TARGET: f64 = 4.0;

/// Default primary views probed in order (unmounted slots are skipped honestly).
pub const DEFAULT_UI_LATENCY_VIEWS: &[&str] = &[
    "chat", "thread", "tasks", "channels", "board", "files", "settings", "flywheel", "agents",
    "quota", "views", "diff",
];

/// Configuration options for [`evaluate_ui_latency_health`] and `builtin:ui_latency_health`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiLatencyAuditOptions {
    pub suite_id: String,
    /// Target UI base URL (`http://` or `https://`). Falls back to `promotion.main_url` when run
    /// inside `run_health_suites`.
    pub url: Option<String>,
    /// Optional explicit Chromium/Chrome executable path (fails closed if set and missing).
    pub chrome_bin: Option<String>,
    /// Optional pre-captured [`UiLatencyProbeResult`] JSON file for deterministic replay.
    pub probe_json: Option<PathBuf>,
    /// Skip CDP and run only the read-only HTTP `/readyz` + `GET /` probe.
    pub http_only: bool,
    pub warm_load_samples: usize,
    pub transition_samples: usize,
    pub views: Vec<String>,
    pub consecutive_breaches: usize,
    pub timeout_secs: u64,
    pub ttfe_target_ms: f64,
    pub ttfe_warn_ms: f64,
    pub ttfe_fail_ms: f64,
    pub transition_target_ms: f64,
    pub transition_warn_ms: f64,
    pub transition_fail_ms: f64,
    pub interactive_target_ms: f64,
    pub long_tasks_fail_count: usize,
}

impl Default for UiLatencyAuditOptions {
    fn default() -> Self {
        Self {
            suite_id: UI_LATENCY_HEALTH_SUITE_ID.to_string(),
            url: None,
            chrome_bin: None,
            probe_json: None,
            http_only: false,
            warm_load_samples: DEFAULT_UI_WARM_LOAD_SAMPLES,
            transition_samples: DEFAULT_UI_TRANSITION_SAMPLES,
            views: DEFAULT_UI_LATENCY_VIEWS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            consecutive_breaches: DEFAULT_CONSECUTIVE_BREACHES,
            timeout_secs: DEFAULT_UI_LATENCY_TIMEOUT_SECS,
            ttfe_target_ms: DEFAULT_UI_TTFE_TARGET_MS,
            ttfe_warn_ms: DEFAULT_UI_TTFE_WARN_MS,
            ttfe_fail_ms: DEFAULT_UI_TTFE_FAIL_MS,
            transition_target_ms: DEFAULT_UI_TRANSITION_TARGET_MS,
            transition_warn_ms: DEFAULT_UI_TRANSITION_WARN_MS,
            transition_fail_ms: DEFAULT_UI_TRANSITION_FAIL_MS,
            interactive_target_ms: DEFAULT_UI_INTERACTIVE_TARGET_MS,
            long_tasks_fail_count: DEFAULT_UI_LONG_TASKS_FAIL_COUNT,
        }
    }
}

impl UiLatencyAuditOptions {
    /// Parses trailing arguments after `builtin:ui_latency_health`.
    pub fn parse_builtin_args(suite_id: &str, args: &[String]) -> Result<Self, String> {
        let cmd = BUILTIN_UI_LATENCY_HEALTH_CMD;
        let mut opts = Self {
            suite_id: suite_id.trim().to_string(),
            ..Self::default()
        };
        let mut i = 0usize;
        while i < args.len() {
            match args[i].as_str() {
                "--url" => {
                    let raw = next_arg_str(cmd, args, &mut i)?;
                    opts.url = Some(validate_http_url(cmd, raw)?);
                }
                "--chrome" => {
                    opts.chrome_bin = Some(next_arg_str(cmd, args, &mut i)?.to_string());
                }
                "--probe-json" => {
                    opts.probe_json = Some(PathBuf::from(next_arg_str(cmd, args, &mut i)?));
                }
                "--http-only" => opts.http_only = true,
                "--warm-samples" => {
                    opts.warm_load_samples = next_arg_usize(cmd, args, &mut i, 1, 10)?;
                }
                "--transition-samples" => {
                    opts.transition_samples = next_arg_usize(cmd, args, &mut i, 1, 10)?;
                }
                "--views" => {
                    let raw = next_arg_str(cmd, args, &mut i)?;
                    opts.views = parse_view_list(cmd, raw)?;
                }
                "--consecutive-breaches" => {
                    opts.consecutive_breaches = next_arg_usize(cmd, args, &mut i, 1, 20)?;
                }
                "--timeout-secs" => {
                    opts.timeout_secs = next_arg_u64(cmd, args, &mut i, 1, 600)?;
                }
                "--ttfe-target-ms" => opts.ttfe_target_ms = next_arg_f64(cmd, args, &mut i, 0.0)?,
                "--ttfe-warn-ms" => opts.ttfe_warn_ms = next_arg_f64(cmd, args, &mut i, 0.0)?,
                "--ttfe-fail-ms" => opts.ttfe_fail_ms = next_arg_f64(cmd, args, &mut i, 0.0)?,
                "--transition-target-ms" => {
                    opts.transition_target_ms = next_arg_f64(cmd, args, &mut i, 0.0)?;
                }
                "--transition-warn-ms" => {
                    opts.transition_warn_ms = next_arg_f64(cmd, args, &mut i, 0.0)?;
                }
                "--transition-fail-ms" => {
                    opts.transition_fail_ms = next_arg_f64(cmd, args, &mut i, 0.0)?;
                }
                "--interactive-target-ms" => {
                    opts.interactive_target_ms = next_arg_f64(cmd, args, &mut i, 0.0)?;
                }
                "--long-tasks-fail" => {
                    opts.long_tasks_fail_count = next_arg_usize(cmd, args, &mut i, 0, 1_000)?;
                }
                other => return Err(format!("{cmd}: unknown argument '{other}'")),
            }
            i += 1;
        }
        opts.validate()?;
        Ok(opts)
    }

    pub(crate) fn validate(&self) -> Result<(), String> {
        let cmd = BUILTIN_UI_LATENCY_HEALTH_CMD;
        if let Some(ref u) = self.url {
            validate_http_url(cmd, u)?;
        }
        for (name, t, w, f) in [
            ("ttfe", self.ttfe_target_ms, self.ttfe_warn_ms, self.ttfe_fail_ms),
            (
                "transition",
                self.transition_target_ms,
                self.transition_warn_ms,
                self.transition_fail_ms,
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

pub(crate) fn validate_http_url(cmd: &str, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|e| format!("{cmd}: invalid --url '{raw}': {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!(
            "{cmd}: --url must use http:// or https://, got '{}'",
            parsed.scheme()
        ));
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err(format!("{cmd}: --url must include a host: '{raw}'"));
    }
    Ok(trimmed.to_string())
}

fn parse_view_list(cmd: &str, raw: &str) -> Result<Vec<String>, String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for part in raw.split(',') {
        let v = part.trim().to_ascii_lowercase();
        if v.is_empty() {
            continue;
        }
        if !v
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
        {
            return Err(format!("{cmd}: invalid view identifier '{v}'"));
        }
        if seen.insert(v.clone()) {
            out.push(v);
        }
    }
    if out.is_empty() {
        return Err(format!("{cmd}: --views must contain at least one view"));
    }
    Ok(out)
}

/// Returns `true` when `check_cmd` invokes the in-process UI latency health suite.
pub fn is_builtin_ui_latency_health_cmd(check_cmd: &[String]) -> bool {
    check_cmd
        .first()
        .is_some_and(|c| c.trim() == BUILTIN_UI_LATENCY_HEALTH_CMD)
}

/// Canonical `[[flywheel.health.suites]]` descriptor for the standing UI Latency suite.
pub fn ui_latency_health_suite_config(
    url: Option<&str>,
    gate: HealthGateMode,
) -> HealthSuiteConfig {
    let mut check_cmd = vec![BUILTIN_UI_LATENCY_HEALTH_CMD.to_string()];
    if let Some(u) = url.map(str::trim).filter(|s| !s.is_empty()) {
        check_cmd.push("--url".to_string());
        check_cmd.push(u.trim_end_matches('/').to_string());
    }
    HealthSuiteConfig {
        id: UI_LATENCY_HEALTH_SUITE_ID.to_string(),
        label: Some("UI Latency (First Element, Transitions, Pre-Paint)".to_string()),
        description: Some(UI_LATENCY_HEALTH_DESCRIPTION.to_string()),
        kind: HealthSuiteKind::Runtime,
        enabled: true,
        check_cmd,
        report_suite_id: None,
        ratchet_file: None,
        gate,
        schedule_cron: Some("45 */2 * * *".to_string()),
        trigger_paths: Vec::new(),
        timeout_secs: Some(120),
        working_dir: None,
    }
}

/// One measured page load (cold initial navigation or warm reload).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UiLoadSample {
    pub ttfb_ms: Option<f64>,
    pub fcp_ms: Option<f64>,
    /// Time-to-First-UI-Element (FCP, falling back to first `#imp-root` child `2×rAF` paint).
    pub ttfe_ms: Option<f64>,
    /// Time until workbench chrome & interactive navigation mount (`2×rAF`).
    pub interactive_ms: Option<f64>,
    /// Time until the first feed `imp-message` paints (`2×rAF`), when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_msg_ms: Option<f64>,
    /// Encoded/transferred JS wire payload (bytes) observed during this load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub js_wire_bytes: Option<u64>,
    /// Encoded/transferred `/api/*` wire payload (bytes, excluding `/api/events`) during this load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_wire_bytes: Option<u64>,
    /// Count of CSS/JS resources reporting `renderBlockingStatus === "blocking"`.
    pub render_blocking_resources: usize,
    /// Subset of `render_blocking_resources` classified as canonical zero-FOUC `<head>` CSS
    /// bundles (`ui/bundle.css`, optional `ui/components-extra.css`, and up to 2 first-party
    /// plugin `ui/(style.)?bundle.css` sheets loaded via `<link rel="stylesheet">`).
    /// `None` on legacy serialized probe snapshots (re-derived from `blocking_urls` on replay).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub critical_css_bundles: Option<usize>,
    /// Count of `/api/*` `fetch`/`xhr` calls completing at or before `ttfe_ms`.
    pub pre_paint_api_awaits: usize,
    /// Count of main-thread long tasks (`> 50 ms`) starting before interactive mount.
    pub pre_paint_long_tasks: usize,
    /// Total duration of those pre-paint long tasks (ms).
    pub pre_paint_long_task_ms: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocking_urls: Vec<String>,
}

/// One measured view transition sample.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UiViewTransitionSample {
    pub view: String,
    pub warm: bool,
    /// Click/navigation -> `2×rAF` first frame paint (ms).
    pub first_paint_ms: f64,
    /// Click/navigation -> target pane visible & non-loading/non-skeleton (ms), if settled.
    pub interactive_ms: Option<f64>,
    pub settled: bool,
    pub long_tasks: usize,
}

/// Structured output of a single read-only HTTP + CDP UI latency probe.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UiLatencyProbeResult {
    pub url: String,
    pub ui_version: Option<String>,
    pub boot_id: Option<String>,
    pub http_ok: bool,
    pub http_ttfb_ms: Option<f64>,
    pub http_status: Option<u16>,
    /// Status returned by conditional `GET /` with `If-None-Match` (when `ETag` was returned).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_304_status: Option<u16>,
    /// TTFB of the conditional `GET /` `If-None-Match` revalidation (ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_304_ttfb_ms: Option<f64>,
    /// Whether `GET /` returned `304 Not Modified` on immediate `If-None-Match` revalidation
    /// (`Some(false)` when `ETag` was missing or returned non-`304`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_304_hit: Option<bool>,
    pub cdp_available: bool,
    /// Non-fatal reason why CDP was skipped (e.g. Chromium absent or `--http-only`).
    pub cdp_skip_reason: Option<String>,
    /// Transient target/probe error (e.g. UI unreachable during restart or CDP timeout).
    pub probe_error: Option<String>,
    pub cold_loads: Vec<UiLoadSample>,
    pub warm_loads: Vec<UiLoadSample>,
    pub transitions: Vec<UiViewTransitionSample>,
    /// Requested views that could not be exercised (e.g. unmounted slot or empty feed).
    pub skipped_views: BTreeMap<String, String>,
    /// View containers marked `[data-view-state="warm-frozen"]` after the transition tour
    /// (live observation of `MAX_WARM_FROZEN_VIEWS` retention, excluding cold/hibernated wrappers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warm_frozen_views: Option<usize>,
    /// Mutating `/api/*` requests intercepted and blocked by the read-only CDP guard.
    pub blocked_mutations: usize,
}

/// Pure deterministic evaluator turning a [`UiLatencyProbeResult`] and optional prior snapshot
/// into a canonical [`HealthReport`] with consecutive-breach hysteresis and fail-open handling
/// for missing/unavailable probe data.
pub fn evaluate_ui_latency_probe(
    probe: &UiLatencyProbeResult,
    prev: Option<&FlywheelHealthSnapshot>,
    opts: &UiLatencyAuditOptions,
    open_task_fps: &BTreeMap<String, String>,
) -> HealthReport {
    let mut metrics = Vec::new();
    let mut violations = Vec::new();
    let mut status = HealthStatus::Pass;
    let mut skipped: Vec<String> = Vec::new();

    if let Some(ttfb) = probe.http_ttfb_ms.filter(|v| v.is_finite()) {
        let v = round_3(ttfb);
        let trend = format_down_trend(prev, "http_root_ttfb_ms", v, "ms");
        metrics.push(HealthMetric {
            id: "http_root_ttfb_ms".to_string(),
            label: "HTTP GET / TTFB".to_string(),
            description: Some(format!(
                "Direct GET / response headers (status {}); {trend}.",
                probe.http_status.map_or_else(|| "n/a".to_string(), |s| s.to_string())
            )),
            value: v,
            unit: "ms".to_string(),
            direction: MetricDirection::Down,
            baseline: None,
            target: Some(DEFAULT_UI_HTTP_TTFB_TARGET_MS),
        });
    }

    if let Some(hit) = probe.http_304_hit {
        let hit_pct = if hit { 100.0 } else { 0.0 };
        let status_note = probe
            .http_304_status
            .map_or_else(|| "no ETag header".to_string(), |s| format!("HTTP {s}"));
        metrics.push(HealthMetric {
            id: "http_root_304_hit_pct".to_string(),
            label: "HTTP GET / 304 Hit Rate".to_string(),
            description: Some(format!(
                "Immediate conditional GET / If-None-Match revalidation ({status_note}); target >= 100% (INV-PERF-BOOT-01 / INV-PERF-CACHE-01)."
            )),
            value: hit_pct,
            unit: "%".to_string(),
            direction: MetricDirection::Up,
            baseline: None,
            target: Some(100.0),
        });
        if !hit {
            violations.push(HealthViolation {
                fingerprint: "ui-latency:shell-304-miss".to_string(),
                gate_id: RULE_UI_SHELL_CACHE.to_string(),
                severity: HealthSeverity::Warning,
                summary: format!(
                    "GET / conditional If-None-Match did not return 304 ({status_note})"
                ),
                path: "ui:shell-cache".to_string(),
                line: None,
                detail: format!(
                    "warn_only; url={}; revalidation={status_note}; expected HTTP 304 Not Modified on unchanged shell ETag",
                    probe.url
                ),
            });
            status = merge_status(status, HealthStatus::Warn);
        }
    }
    if let Some(ttfb_304) = probe.http_304_ttfb_ms.filter(|v| v.is_finite()) {
        let status_note = probe
            .http_304_status
            .map_or_else(|| "n/a".to_string(), |s| format!("HTTP {s}"));
        let ctx = format!(
            "conditional GET / If-None-Match ({status_note}; INV-PERF-BOOT-01)"
        );
        let ev = evaluate_upper_budget(&UpperBudgetCheck {
            suite_id: UI_LATENCY_HEALTH_SUITE_ID,
            metric_id: "http_root_304_ttfb_ms",
            label: "HTTP GET / 304 Revalidation TTFB",
            unit: "ms",
            value: round_3(ttfb_304),
            budget: UpperBudget {
                target: DEFAULT_UI_HTTP_304_TARGET_MS,
                warn: DEFAULT_UI_HTTP_304_WARN_MS,
                fail: DEFAULT_UI_HTTP_304_FAIL_MS,
            },
            gate_id: RULE_UI_SHELL_CACHE,
            fingerprint: "ui-latency:shell-304-ttfb",
            path: "ui:shell-cache",
            context: &ctx,
            required_consecutive: opts.consecutive_breaches,
            prev,
            open_task_fps,
        });
        metrics.push(ev.metric);
        status = merge_status(status, ev.status);
        violations.extend(ev.violation);
    }

    if let Some(ref err) = probe.probe_error {
        violations.push(HealthViolation {
            fingerprint: "ui-latency:probe-unavailable".to_string(),
            gate_id: RULE_UI_PROBE_UNAVAILABLE.to_string(),
            severity: HealthSeverity::Warning,
            summary: format!("UI latency probe unavailable (no regression task filed): {err}"),
            path: "ui:live-probe".to_string(),
            line: None,
            detail: format!("url={}; http_ok={}; error={err}", probe.url, probe.http_ok),
        });
        status = merge_status(status, HealthStatus::Warn);
    }

    let ttfe_budget = UpperBudget {
        target: opts.ttfe_target_ms,
        warn: opts.ttfe_warn_ms,
        fail: opts.ttfe_fail_ms,
    };

    // 1. Cold & warm TTFE + interactive mount.
    evaluate_load_group(
        LoadGroupSpec {
            prefix: "cold",
            label: "Cold Load",
            gate_id: RULE_UI_COLD_TTFE,
            fingerprint: "ui-latency:cold-ttfe",
            samples: &probe.cold_loads,
            ttfe_budget,
            interactive_target_ms: opts.interactive_target_ms,
            required_consecutive: opts.consecutive_breaches,
            prev,
            open_task_fps,
            cdp_available: probe.cdp_available,
        },
        &mut metrics,
        &mut violations,
        &mut status,
        &mut skipped,
    );
    evaluate_load_group(
        LoadGroupSpec {
            prefix: "warm",
            label: "Warm Reload",
            gate_id: RULE_UI_WARM_TTFE,
            fingerprint: "ui-latency:warm-ttfe",
            samples: &probe.warm_loads,
            ttfe_budget,
            interactive_target_ms: opts.interactive_target_ms,
            required_consecutive: opts.consecutive_breaches,
            prev,
            open_task_fps,
            cdp_available: probe.cdp_available,
        },
        &mut metrics,
        &mut violations,
        &mut status,
        &mut skipped,
    );

    // 1b. Cold/warm FCP, cold 1st feed message paint, and cold wire payload ceilings
    //     (aligned with specs/instant-local-ui.md §2).
    for (id, label, samples, target_ms, inv) in [
        (
            "cold_fcp_ms",
            "Cold Load FCP p50",
            probe.cold_loads.as_slice(),
            DEFAULT_UI_COLD_FCP_TARGET_MS,
            "INV-PERF-BOOT-02",
        ),
        (
            "warm_fcp_ms",
            "Warm Reload FCP p50",
            probe.warm_loads.as_slice(),
            DEFAULT_UI_WARM_FCP_TARGET_MS,
            "INV-PERF-WARM-01",
        ),
    ] {
        let fcps: Vec<f64> = samples
            .iter()
            .filter_map(|s| s.fcp_ms)
            .filter(|v| v.is_finite())
            .collect();
        if let Some(fp50) = percentile(&fcps, 50.0) {
            let trend = format_down_trend(prev, id, fp50, "ms");
            metrics.push(HealthMetric {
                id: id.to_string(),
                label: label.to_string(),
                description: Some(format!(
                    "n={} sample(s); {inv} target <= {} ms; {trend}.",
                    fcps.len(),
                    fmt_num(target_ms),
                )),
                value: fp50,
                unit: "ms".to_string(),
                direction: MetricDirection::Down,
                baseline: None,
                target: Some(target_ms),
            });
        }
    }

    let cold_first_msgs: Vec<f64> = probe
        .cold_loads
        .iter()
        .filter_map(|s| s.first_msg_ms)
        .filter(|v| v.is_finite())
        .collect();
    if let Some(mp50) = percentile(&cold_first_msgs, 50.0) {
        let ctx = format!(
            "n={} cold load(s) with painted imp-message (INV-PERF-BOOT-03)",
            cold_first_msgs.len()
        );
        let ev = evaluate_upper_budget(&UpperBudgetCheck {
            suite_id: UI_LATENCY_HEALTH_SUITE_ID,
            metric_id: "cold_first_msg_ms",
            label: "Cold First Feed Message p50",
            unit: "ms",
            value: mp50,
            budget: UpperBudget {
                target: DEFAULT_UI_COLD_FIRST_MSG_TARGET_MS,
                warn: DEFAULT_UI_COLD_FIRST_MSG_WARN_MS,
                fail: DEFAULT_UI_COLD_FIRST_MSG_FAIL_MS,
            },
            gate_id: RULE_UI_FIRST_MSG,
            fingerprint: "ui-latency:cold-first-msg",
            path: "ui:cold-first-msg",
            context: &ctx,
            required_consecutive: opts.consecutive_breaches,
            prev,
            open_task_fps,
        });
        metrics.push(ev.metric);
        status = merge_status(status, ev.status);
        violations.extend(ev.violation);
    }

    let cold_js_kib: Vec<f64> = probe
        .cold_loads
        .iter()
        .filter_map(|s| s.js_wire_bytes)
        .map(|b| (b as f64) / 1024.0)
        .collect();
    if let Some(js_p50) = percentile(&cold_js_kib, 50.0) {
        let ctx = format!(
            "n={} cold load(s), encoded/transferred JS wire bytes (INV-PERF-BUNDLE-01)",
            cold_js_kib.len()
        );
        let ev = evaluate_upper_budget(&UpperBudgetCheck {
            suite_id: UI_LATENCY_HEALTH_SUITE_ID,
            metric_id: "cold_js_wire_kib",
            label: "Cold Boot JS Wire Payload",
            unit: "KiB",
            value: js_p50,
            budget: UpperBudget {
                target: DEFAULT_UI_COLD_JS_WIRE_TARGET_KIB,
                warn: DEFAULT_UI_COLD_JS_WIRE_WARN_KIB,
                fail: DEFAULT_UI_COLD_JS_WIRE_FAIL_KIB,
            },
            gate_id: RULE_UI_PAYLOAD,
            fingerprint: "ui-latency:cold-js-wire",
            path: "ui:boot-payload",
            context: &ctx,
            required_consecutive: opts.consecutive_breaches,
            prev,
            open_task_fps,
        });
        metrics.push(ev.metric);
        status = merge_status(status, ev.status);
        violations.extend(ev.violation);
    }

    let cold_api_kib: Vec<f64> = probe
        .cold_loads
        .iter()
        .filter_map(|s| s.api_wire_bytes)
        .map(|b| (b as f64) / 1024.0)
        .collect();
    if let Some(api_p50) = percentile(&cold_api_kib, 50.0) {
        let ctx = format!(
            "n={} cold load(s), encoded/transferred /api/* wire bytes excl. /api/events (INV-PERF-BOOT-05)",
            cold_api_kib.len()
        );
        let ev = evaluate_upper_budget(&UpperBudgetCheck {
            suite_id: UI_LATENCY_HEALTH_SUITE_ID,
            metric_id: "cold_api_wire_kib",
            label: "Cold Boot API Wire Payload",
            unit: "KiB",
            value: api_p50,
            budget: UpperBudget {
                target: DEFAULT_UI_COLD_API_WIRE_TARGET_KIB,
                warn: DEFAULT_UI_COLD_API_WIRE_WARN_KIB,
                fail: DEFAULT_UI_COLD_API_WIRE_FAIL_KIB,
            },
            gate_id: RULE_UI_PAYLOAD,
            fingerprint: "ui-latency:cold-api-wire",
            path: "ui:boot-payload",
            context: &ctx,
            required_consecutive: opts.consecutive_breaches,
            prev,
            open_task_fps,
        });
        metrics.push(ev.metric);
        status = merge_status(status, ev.status);
        violations.extend(ev.violation);
    }

    // 2. Pre-paint blocking resources/awaits & long tasks (> 50 ms).
    let all_loads: Vec<&UiLoadSample> = probe
        .cold_loads
        .iter()
        .chain(probe.warm_loads.iter())
        .collect();
    if !all_loads.is_empty() {
        let mut max_api_awaits = 0usize;
        let mut max_unexpected_rb = 0usize;
        let mut max_canonical_css = 0usize;
        let mut max_blocking = 0usize;
        let mut urls: BTreeSet<String> = BTreeSet::new();
        for l in &all_loads {
            let (canonical_css, unexpected_rb, unexpected_urls) = classify_load_blocking(l);
            max_api_awaits = max_api_awaits.max(l.pre_paint_api_awaits);
            max_canonical_css = max_canonical_css.max(canonical_css);
            max_unexpected_rb = max_unexpected_rb.max(unexpected_rb);
            max_blocking =
                max_blocking.max(l.pre_paint_api_awaits.saturating_add(unexpected_rb));
            for u in unexpected_urls {
                if urls.len() < 6 {
                    urls.insert(u);
                }
            }
        }
        let canon_note = if max_canonical_css > 0 {
            format!(" ({max_canonical_css} canonical zero-FOUC CSS bundle(s) excluded)")
        } else {
            String::new()
        };
        let url_note = if urls.is_empty() {
            String::new()
        } else {
            format!(
                "; sample: {}",
                urls.into_iter().collect::<Vec<_>>().join(", ")
            )
        };
        let ctx = format!(
            "max across {} load(s): {max_api_awaits} pre-paint /api/* await(s), {max_unexpected_rb} unexpected render-blocking CSS/JS resource(s){canon_note}{url_note}",
            all_loads.len()
        );
        let ev = evaluate_upper_budget(&UpperBudgetCheck {
            suite_id: UI_LATENCY_HEALTH_SUITE_ID,
            metric_id: "pre_paint_blocking_count",
            label: "Pre-Paint Blocking Awaits & Resources",
            unit: "items",
            value: max_blocking as f64,
            budget: UpperBudget {
                target: 0.0,
                warn: 0.0,
                fail: 0.0,
            },
            gate_id: RULE_UI_PREPAINT_BLOCK,
            fingerprint: "ui-latency:pre-paint-blocking",
            path: "ui:boot-waterfall",
            context: &ctx,
            required_consecutive: opts.consecutive_breaches,
            prev,
            open_task_fps,
        });
        status = merge_status(status, ev.status);
        metrics.push(ev.metric);
        violations.extend(ev.violation);

        let max_lt = all_loads
            .iter()
            .map(|l| l.pre_paint_long_tasks)
            .max()
            .unwrap_or(0);
        let max_lt_ms = all_loads
            .iter()
            .map(|l| l.pre_paint_long_task_ms)
            .filter(|v| v.is_finite())
            .fold(0.0f64, f64::max);
        let lt_ctx = format!(
            "max long tasks (>50 ms) before interactive mount across {} load(s) (max total {:.1} ms)",
            all_loads.len(),
            max_lt_ms
        );
        let lt_ev = evaluate_upper_budget(&UpperBudgetCheck {
            suite_id: UI_LATENCY_HEALTH_SUITE_ID,
            metric_id: "pre_paint_long_tasks_count",
            label: "Pre-Paint Long Tasks (>50 ms)",
            unit: "tasks",
            value: max_lt as f64,
            budget: UpperBudget {
                target: 0.0,
                warn: 0.0,
                fail: opts.long_tasks_fail_count as f64,
            },
            gate_id: RULE_UI_LONG_TASKS,
            fingerprint: "ui-latency:pre-paint-long-tasks",
            path: "ui:boot-waterfall",
            context: &lt_ctx,
            required_consecutive: opts.consecutive_breaches,
            prev,
            open_task_fps,
        });
        status = merge_status(status, lt_ev.status);
        metrics.push(lt_ev.metric);
        violations.extend(lt_ev.violation);
    }

    // 3. View transitions (prefer warm revisit samples for primary budget; also report cold).
    let warm_trans: Vec<&UiViewTransitionSample> =
        probe.transitions.iter().filter(|t| t.warm).collect();
    let cold_trans: Vec<&UiViewTransitionSample> =
        probe.transitions.iter().filter(|t| !t.warm).collect();
    let primary = if !warm_trans.is_empty() {
        &warm_trans
    } else {
        &cold_trans
    };

    if !primary.is_empty() {
        let paints: Vec<f64> = primary
            .iter()
            .map(|t| t.first_paint_ms)
            .filter(|v| v.is_finite())
            .collect();
        let interactives: Vec<f64> = primary
            .iter()
            .filter_map(|t| t.interactive_ms)
            .filter(|v| v.is_finite())
            .collect();
        if let (Some(p50), Some(p95)) = (percentile(&paints, 50.0), percentile(&paints, 95.0)) {
            let p50_trend = format_down_trend(prev, "view_transition_p50_ms", p50, "ms");
            let mode = if !warm_trans.is_empty() { "warm" } else { "cold" };
            metrics.push(HealthMetric {
                id: "view_transition_p50_ms".to_string(),
                label: "View Transition p50".to_string(),
                description: Some(format!(
                    "n={} {mode} transition(s) (2x rAF first paint); target <= {} ms; {p50_trend}.",
                    paints.len(),
                    fmt_num(opts.transition_target_ms),
                )),
                value: p50,
                unit: "ms".to_string(),
                direction: MetricDirection::Down,
                baseline: None,
                target: Some(opts.transition_target_ms),
            });

            let slowest = summarize_slowest_views(primary);
            let ctx = format!(
                "n={} {mode} transition(s) (p50 {} ms; slowest: {slowest})",
                paints.len(),
                fmt_num(p50),
            );
            let ev = evaluate_upper_budget(&UpperBudgetCheck {
                suite_id: UI_LATENCY_HEALTH_SUITE_ID,
                metric_id: "view_transition_p95_ms",
                label: "View Transition p95",
                unit: "ms",
                value: p95,
                budget: UpperBudget {
                    target: opts.transition_target_ms,
                    warn: opts.transition_warn_ms,
                    fail: opts.transition_fail_ms,
                },
                gate_id: RULE_UI_TRANSITION_P95,
                fingerprint: "ui-latency:transition-p95",
                path: "ui:transitions",
                context: &ctx,
                required_consecutive: opts.consecutive_breaches,
                prev,
                open_task_fps,
            });
            status = merge_status(status, ev.status);
            metrics.push(ev.metric);
            violations.extend(ev.violation);
        }
        if let Some(ip95) = percentile(&interactives, 95.0) {
            let trend = format_down_trend(prev, "view_transition_interactive_p95_ms", ip95, "ms");
            metrics.push(HealthMetric {
                id: "view_transition_interactive_p95_ms".to_string(),
                label: "View Transition Interactive p95".to_string(),
                description: Some(format!(
                    "n={} settled transition(s) (click -> non-loading target pane); target <= {} ms; {trend}.",
                    interactives.len(),
                    fmt_num(opts.interactive_target_ms),
                )),
                value: ip95,
                unit: "ms".to_string(),
                direction: MetricDirection::Down,
                baseline: None,
                target: Some(opts.interactive_target_ms),
            });
        }

        // Per-view p50/p95 metrics so operators see which exact view regressed.
        let mut by_view: BTreeMap<String, Vec<f64>> = BTreeMap::new();
        for t in primary {
            if t.first_paint_ms.is_finite() {
                by_view
                    .entry(sanitize_metric_slug(&t.view))
                    .or_default()
                    .push(t.first_paint_ms);
            }
        }
        for (view, vals) in by_view {
            if let (Some(vp50), Some(vp95)) = (percentile(&vals, 50.0), percentile(&vals, 95.0)) {
                let mid = format!("view_{view}_p95_ms");
                let trend = format_down_trend(prev, &mid, vp95, "ms");
                metrics.push(HealthMetric {
                    id: mid,
                    label: format!("View '{view}' Transition p95"),
                    description: Some(format!(
                        "n={} sample(s), p50 {} ms, p95 {} ms; target <= {} ms; {trend}.",
                        vals.len(),
                        fmt_num(vp50),
                        fmt_num(vp95),
                        fmt_num(opts.transition_target_ms),
                    )),
                    value: vp95,
                    unit: "ms".to_string(),
                    direction: MetricDirection::Down,
                    baseline: None,
                    target: Some(opts.transition_target_ms),
                });
            }
        }
    } else if probe.cdp_available && probe.probe_error.is_none() {
        skipped.push("view_transitions (0 transitions captured)".to_string());
    }

    if !cold_trans.is_empty() && !warm_trans.is_empty() {
        let cold_paints: Vec<f64> = cold_trans.iter().map(|t| t.first_paint_ms).collect();
        if let Some(cp95) = percentile(&cold_paints, 95.0) {
            let trend = format_down_trend(prev, "cold_view_transition_p95_ms", cp95, "ms");
            metrics.push(HealthMetric {
                id: "cold_view_transition_p95_ms".to_string(),
                label: "Cold View Transition p95".to_string(),
                description: Some(format!(
                    "n={} first-visit transition(s) (2x rAF); {trend}.",
                    cold_paints.len()
                )),
                value: cp95,
                unit: "ms".to_string(),
                direction: MetricDirection::Down,
                baseline: None,
                target: Some(opts.transition_target_ms),
            });
        }
    }

    if let Some(frozen) = probe.warm_frozen_views {
        metrics.push(HealthMetric {
            id: "warm_frozen_views_count".to_string(),
            label: "Retained Warm-Frozen Views".to_string(),
            description: Some(format!(
                "View containers with [data-view-state=\"warm-frozen\"] retained after transition tour (MAX_WARM_FROZEN_VIEWS); target >= {} views.",
                fmt_num(DEFAULT_UI_WARM_FROZEN_VIEWS_TARGET)
            )),
            value: frozen as f64,
            unit: "views".to_string(),
            direction: MetricDirection::Up,
            baseline: None,
            target: Some(DEFAULT_UI_WARM_FROZEN_VIEWS_TARGET),
        });
    }

    if !probe.cdp_available && probe.probe_error.is_none() {
        let reason = probe
            .cdp_skip_reason
            .as_deref()
            .unwrap_or("headless Chromium unavailable");
        skipped.push(format!("cdp ({reason})"));
    }
    for (view, reason) in &probe.skipped_views {
        skipped.push(format!("view:{view} ({reason})"));
    }

    if !skipped.is_empty() {
        violations.push(HealthViolation {
            fingerprint: "ui-latency:insufficient-data".to_string(),
            gate_id: RULE_UI_INSUFFICIENT_DATA.to_string(),
            severity: HealthSeverity::Info,
            summary: format!(
                "insufficient_data: skipped {} probe item(s) without firing breach alerts",
                skipped.len()
            ),
            path: "ui:live-probe".to_string(),
            line: None,
            detail: skipped.join("; "),
        });
    }

    sort_violations(&mut violations);
    let mut desc = UI_LATENCY_HEALTH_DESCRIPTION.to_string();
    if probe.blocked_mutations > 0 {
        desc.push_str(&format!(
            " Read-only guard blocked {} mutating /api/* request(s).",
            probe.blocked_mutations
        ));
    }
    if !skipped.is_empty() {
        desc.push_str(&format!(" Skipped: {}.", skipped.join(", ")));
    }

    HealthReport {
        schema_version: HEALTH_REPORT_SCHEMA_VERSION,
        suite_id: opts.suite_id.clone(),
        kind: UI_LATENCY_HEALTH_KIND.to_string(),
        status,
        description: Some(desc),
        revision: probe.ui_version.clone(),
        metrics,
        violations,
    }
}

struct LoadGroupSpec<'a> {
    prefix: &'a str,
    label: &'a str,
    gate_id: &'a str,
    fingerprint: &'a str,
    samples: &'a [UiLoadSample],
    ttfe_budget: UpperBudget,
    interactive_target_ms: f64,
    required_consecutive: usize,
    prev: Option<&'a FlywheelHealthSnapshot>,
    open_task_fps: &'a BTreeMap<String, String>,
    cdp_available: bool,
}

fn evaluate_load_group(
    spec: LoadGroupSpec<'_>,
    metrics: &mut Vec<HealthMetric>,
    violations: &mut Vec<HealthViolation>,
    status: &mut HealthStatus,
    skipped: &mut Vec<String>,
) {
    let ttfes: Vec<f64> = spec
        .samples
        .iter()
        .filter_map(|s| s.ttfe_ms.or(s.fcp_ms))
        .filter(|v| v.is_finite())
        .collect();
    if let (Some(p50), Some(p95)) = (percentile(&ttfes, 50.0), percentile(&ttfes, 95.0)) {
        let ttfb_p50 = percentile(
            &spec
                .samples
                .iter()
                .filter_map(|s| s.ttfb_ms)
                .collect::<Vec<_>>(),
            50.0,
        );
        let ttfb_note = ttfb_p50
            .map(|t| format!(", TTFB p50 {} ms", fmt_num(t)))
            .unwrap_or_default();
        let ctx = format!(
            "n={} sample(s) (p95 {} ms{ttfb_note})",
            ttfes.len(),
            fmt_num(p95)
        );
        let metric_id = format!("{}_ttfe_ms", spec.prefix);
        let label = format!("{} First Element (TTFE p50)", spec.label);
        let ev = evaluate_upper_budget(&UpperBudgetCheck {
            suite_id: UI_LATENCY_HEALTH_SUITE_ID,
            metric_id: &metric_id,
            label: &label,
            unit: "ms",
            value: p50,
            budget: spec.ttfe_budget,
            gate_id: spec.gate_id,
            fingerprint: spec.fingerprint,
            path: "ui:boot-waterfall",
            context: &ctx,
            required_consecutive: spec.required_consecutive,
            prev: spec.prev,
            open_task_fps: spec.open_task_fps,
        });
        *status = merge_status(*status, ev.status);
        metrics.push(ev.metric);
        violations.extend(ev.violation);
    } else if spec.cdp_available {
        skipped.push(format!("{}_ttfe (no paint sample)", spec.prefix));
    }

    let interactives: Vec<f64> = spec
        .samples
        .iter()
        .filter_map(|s| s.interactive_ms)
        .filter(|v| v.is_finite())
        .collect();
    if let Some(ip50) = percentile(&interactives, 50.0) {
        let mid = format!("{}_interactive_ms", spec.prefix);
        let trend = format_down_trend(spec.prev, &mid, ip50, "ms");
        metrics.push(HealthMetric {
            id: mid,
            label: format!("{} Interactive Mount p50", spec.label),
            description: Some(format!(
                "n={} sample(s); target <= {} ms; {trend}.",
                interactives.len(),
                fmt_num(spec.interactive_target_ms),
            )),
            value: ip50,
            unit: "ms".to_string(),
            direction: MetricDirection::Down,
            baseline: None,
            target: Some(spec.interactive_target_ms),
        });
    }
}

/// Maximum number of canonical zero-FOUC `<head>` CSS bundles excluded from `EFF-UI-04`:
/// `ui/bundle.css` (1) + optional `ui/components-extra.css` (1) + shell & active-route
/// first-party plugin `ui/(style.)?bundle.css` sheets (2).
const MAX_CANONICAL_PLUGIN_CSS_BUNDLES: usize = 2;
const MAX_CANONICAL_CSS_BUNDLES: usize = 2 + MAX_CANONICAL_PLUGIN_CSS_BUNDLES;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CanonicalCssSlot<'a> {
    Core,
    Extra,
    Plugin(&'a str),
}

fn is_sha16_hex(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_valid_base_path_prefix(prefix: &[&str]) -> bool {
    prefix.iter().all(|seg| {
        !seg.is_empty()
            && *seg != "."
            && *seg != ".."
            && *seg != "assets"
            && *seg != "plugin-assets"
            && seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~'))
    })
}

fn parse_canonical_css_bundle(path: &str) -> Option<CanonicalCssSlot<'_>> {
    if !path.starts_with('/')
        || path.contains("//")
        || path.contains('?')
        || path.contains('#')
        || path.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return None;
    }
    let segs: Vec<&str> = path[1..].split('/').collect();
    let n = segs.len();
    if n >= 4
        && segs[n - 4] == "assets"
        && is_sha16_hex(segs[n - 3])
        && segs[n - 2] == "ui"
        && is_valid_base_path_prefix(&segs[..n - 4])
    {
        return match segs[n - 1] {
            "bundle.css" => Some(CanonicalCssSlot::Core),
            "components-extra.css" => Some(CanonicalCssSlot::Extra),
            _ => None,
        };
    }
    if n >= 5
        && segs[n - 5] == "plugin-assets"
        && is_valid_plugin_ident(segs[n - 4])
        && is_sha16_hex(segs[n - 3])
        && segs[n - 2] == "ui"
        && matches!(segs[n - 1], "bundle.css" | "style.bundle.css")
        && is_valid_base_path_prefix(&segs[..n - 5])
    {
        return Some(CanonicalCssSlot::Plugin(segs[n - 4]));
    }
    None
}

/// Classifies render-blocking `(pathname, initiatorType)` entries into canonical zero-FOUC `<head>`
/// CSS bundles vs. unexpected render-blocking resources.
///
/// Allows at most one core `ui/bundle.css`, one optional `ui/components-extra.css`, and two
/// distinct first-party plugin `ui/(style.)?bundle.css` bundles, strictly when loaded with
/// `initiatorType == "link"`. Duplicates, a third plugin bundle, unbundled/lazy CSS, sandboxed
/// capability paths, and blocking `<script>` tags fail closed into the unexpected list.
pub fn classify_render_blocking_resources<'a>(
    entries: &'a [(&'a str, &'a str)],
) -> (usize, Vec<&'a str>) {
    let mut seen_core = false;
    let mut seen_extra = false;
    let mut seen_plugins: BTreeSet<&'a str> = BTreeSet::new();
    let mut canonical = 0usize;
    let mut unexpected = Vec::new();

    for &(path, initiator) in entries {
        let is_canonical = initiator.eq_ignore_ascii_case("link")
            && match parse_canonical_css_bundle(path) {
                Some(CanonicalCssSlot::Core) if !seen_core => {
                    seen_core = true;
                    true
                }
                Some(CanonicalCssSlot::Extra) if !seen_extra => {
                    seen_extra = true;
                    true
                }
                Some(CanonicalCssSlot::Plugin(plugin))
                    if seen_plugins.len() < MAX_CANONICAL_PLUGIN_CSS_BUNDLES
                        && seen_plugins.insert(plugin) =>
                {
                    true
                }
                _ => false,
            };
        if is_canonical {
            canonical += 1;
        } else {
            unexpected.push(path);
        }
    }
    (canonical, unexpected)
}

fn classify_load_blocking(load: &UiLoadSample) -> (usize, usize, Vec<String>) {
    if let Some(canon_raw) = load.critical_css_bundles {
        let canonical = canon_raw
            .min(load.render_blocking_resources)
            .min(MAX_CANONICAL_CSS_BUNDLES);
        let unexpected_rb = load.render_blocking_resources.saturating_sub(canonical);
        let unexpected_urls = load
            .blocking_urls
            .iter()
            .filter(|u| !(unexpected_rb == 0 && u.starts_with("rb:")))
            .cloned()
            .collect();
        return (canonical, unexpected_rb, unexpected_urls);
    }

    // Legacy probe replay (snapshots recorded before `critical_css_bundles` existed):
    // classify captured `rb:` URLs assuming `<link>` initiator, failing closed when absent.
    let rb_entries: Vec<(&str, &str)> = load
        .blocking_urls
        .iter()
        .filter_map(|u| u.strip_prefix("rb:").map(|p| (p, "link")))
        .collect();
    let (canon_raw, unexpected_rb_paths) = classify_render_blocking_resources(&rb_entries);
    let canonical = canon_raw
        .min(load.render_blocking_resources)
        .min(MAX_CANONICAL_CSS_BUNDLES);
    let unexpected_rb = load.render_blocking_resources.saturating_sub(canonical);
    let mut unexpected_urls: Vec<String> = unexpected_rb_paths
        .into_iter()
        .map(|p| format!("rb:{p}"))
        .collect();
    for u in &load.blocking_urls {
        if !u.starts_with("rb:") {
            unexpected_urls.push(u.clone());
        }
    }
    (canonical, unexpected_rb, unexpected_urls)
}

fn summarize_slowest_views(samples: &[&UiViewTransitionSample]) -> String {
    let mut max_by_view: BTreeMap<&str, f64> = BTreeMap::new();
    for s in samples {
        if s.first_paint_ms.is_finite() {
            max_by_view
                .entry(s.view.as_str())
                .and_modify(|m| *m = m.max(s.first_paint_ms))
                .or_insert(s.first_paint_ms);
        }
    }
    let mut ranked: Vec<(&str, f64)> = max_by_view.into_iter().collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    ranked
        .into_iter()
        .take(3)
        .map(|(v, ms)| format!("{v} {} ms", fmt_num(ms)))
        .collect::<Vec<_>>()
        .join(", ")
}

fn sanitize_metric_slug(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "unknown".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Runs the UI latency probe (or loads `--probe-json`) and evaluates it against `prev` and any
/// open-task fingerprint markers in `store`.
pub async fn evaluate_ui_latency_health(
    store: Option<&std::sync::Arc<dyn StoreBackend>>,
    prev: Option<&FlywheelHealthSnapshot>,
    opts: &UiLatencyAuditOptions,
    fallback_url: Option<&str>,
) -> Result<HealthReport, String> {
    opts.validate()?;
    let probe = if let Some(ref path) = opts.probe_json {
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("read --probe-json '{}': {e}", path.display()))?;
        serde_json::from_str::<UiLatencyProbeResult>(&raw)
            .map_err(|e| format!("parse --probe-json '{}': {e}", path.display()))?
    } else {
        let raw_url = opts
            .url
            .as_deref()
            .or(fallback_url)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                format!(
                    "{BUILTIN_UI_LATENCY_HEALTH_CMD}: missing target URL (pass --url or set promotion.main_url)"
                )
            })?;
        let base_url = validate_http_url(BUILTIN_UI_LATENCY_HEALTH_CMD, raw_url)?;
        run_ui_latency_probe(&base_url, opts).await?
    };

    let open_fps = match store {
        Some(s) => {
            let owned = std::sync::Arc::clone(s);
            tokio::task::spawn_blocking(move || load_open_task_fingerprints(owned.as_ref()))
                .await
                .unwrap_or_default()
        }
        None => BTreeMap::new(),
    };
    Ok(evaluate_ui_latency_probe(&probe, prev, opts, &open_fps))
}
