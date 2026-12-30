//! Portable headless Chrome/Chromium CDP capture report contract, URL/path/viewport parsers,
//! `/readyz` probe, assertion evaluators, and OSS `clients/web/scripts/cdp_capture.ts` runner.

use crate::diff_stat::{format_output_tail, run_bounded_output};
use crate::lkg::write_atomic_bytes;
use crate::ui_fast::{
    resolve_node_bin, resolve_oss_imp_bin, EphemeralUiGuard, UiFastCaptureSummary,
    CDP_CAPTURE_SCRIPT_REL,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

pub const CAPTURE_REPORT_SCHEMA_VERSION: u32 = 1;
pub const CAPTURE_REPORT_FILENAME: &str = "capture_report.json";
pub const DEFAULT_CAPTURE_PATHS: &str = "/";
pub const DEFAULT_CAPTURE_VIEWPORTS: &str = "375x812,443x862,1440x900";
pub const DEFAULT_CAPTURE_TIMEOUT_SECS: u64 = 30;
/// Allows at most 1px of subpixel rounding in `documentElement.scrollWidth`.
pub const MAX_HORIZONTAL_OVERFLOW_PX: u32 = 1;
pub const NETWORK_IDLE_QUIET_WINDOW: Duration = Duration::from_millis(120);
pub const NETWORK_IDLE_CAP: Duration = Duration::from_millis(1500);
pub const MAX_CONTACT_SHEET_TILES: usize = 9;
/// Matches `AUTH_COOKIE_NAME` in `clients/web/src/auth.rs` so headless browsers send the token only to
/// `base_url`'s origin across `/`, `/api/*`, and `EventSource` `/api/events`.
pub const UI_AUTH_COOKIE_NAME: &str = "imp_ui_auth";

/// JS snippet that waits up to two animation frames (capped at 200ms) and reports document widths.
pub const SETTLE_AND_MEASURE_JS: &str = "new Promise((resolve) => {\
   let done = false;\
   const finish = () => {\
     if (done) return; done = true;\
     const de = document.documentElement;\
     resolve({\
       scrollWidth: de ? de.scrollWidth : 0,\
       clientWidth: de ? de.clientWidth : (window.innerWidth || 0)\
     });\
   };\
   const timer = setTimeout(finish, 200);\
   if (typeof requestAnimationFrame === 'function') {\
     requestAnimationFrame(() => requestAnimationFrame(() => { clearTimeout(timer); finish(); }));\
   } else { clearTimeout(timer); finish(); }\
 })";

const MIN_VIEWPORT_DIM: u32 = 100;
const MAX_VIEWPORT_WIDTH: u32 = 7680;
const MAX_VIEWPORT_HEIGHT: u32 = 4320;
const MOBILE_VIEWPORT_MAX_WIDTH: u32 = 768;
const MAX_CAPTURE_STDOUT_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthProbePayload {
    pub ok: bool,
    #[serde(default)]
    pub store_ok: Option<bool>,
    #[serde(default)]
    pub boot_id: Option<String>,
    #[serde(default)]
    pub ui_version: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Viewport {
    pub width: u32,
    pub height: u32,
}

impl Viewport {
    pub fn is_mobile(self) -> bool {
        self.width <= MOBILE_VIEWPORT_MAX_WIDTH
    }
}

impl fmt::Display for Viewport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}x{}", self.width, self.height)
    }
}

/// Borrowed diagnostic slices evaluated by [`evaluate_capture_diagnostics`].
#[derive(Debug, Clone, Copy, Default)]
pub struct CaptureDiagnostics<'a> {
    pub console_errors: &'a [String],
    pub page_errors: &'a [String],
    pub http_errors: &'a [String],
    pub network_failures: &'a [String],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadyzCaptureCheck {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureEntry {
    pub path: String,
    pub url: String,
    pub viewport: String,
    pub width: u32,
    pub height: u32,
    pub mobile: bool,
    pub screenshot: PathBuf,
    pub screenshot_bytes: u64,
    pub elapsed_ms: u64,
    pub scroll_width: u32,
    pub client_width: u32,
    pub overflow_px: u32,
    pub console_errors: Vec<String>,
    pub page_errors: Vec<String>,
    pub http_errors: Vec<String>,
    pub network_failures: Vec<String>,
    pub passed: bool,
    pub failures: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureTotals {
    pub captures: usize,
    pub console_errors: usize,
    pub page_errors: usize,
    pub http_errors: usize,
    pub network_failures: usize,
    pub overflow_violations: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureVideoReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mp4_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contact_sheet_path: Option<PathBuf>,
    pub frame_count: usize,
    pub contact_sheet_tiles: usize,
    pub used_screenshot_fallback: bool,
    pub elapsed_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureReport {
    pub schema_version: u32,
    pub url: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ephemeral: bool,
    pub out_dir: PathBuf,
    pub report_path: PathBuf,
    pub readyz: ReadyzCaptureCheck,
    pub passed: bool,
    pub allow_errors: bool,
    pub timed_out: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub chrome_launch_ms: u64,
    pub total_elapsed_ms: u64,
    pub captures: Vec<CaptureEntry>,
    pub totals: CaptureTotals,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video: Option<CaptureVideoReport>,
}

impl CaptureReport {
    /// Returns `true` when the CLI should exit non-zero for this report.
    pub fn should_fail_exit(&self) -> bool {
        if !self.readyz.ok || self.timed_out || self.error.is_some() {
            return true;
        }
        if self.video.as_ref().is_some_and(|v| v.error.is_some()) && !self.allow_errors {
            return true;
        }
        !self.passed && !self.allow_errors
    }

    pub fn failure_summary(&self) -> String {
        if let Some(ref err) = self.error {
            return err.clone();
        }
        if !self.readyz.ok {
            return self
                .readyz
                .error
                .clone()
                .unwrap_or_else(|| "/readyz check failed".to_string());
        }
        if let Some(verr) = self.video.as_ref().and_then(|v| v.error.as_ref()) {
            if self.totals.console_errors == 0
                && self.totals.page_errors == 0
                && self.totals.http_errors == 0
                && self.totals.network_failures == 0
                && self.totals.overflow_violations == 0
            {
                return format!("video capture failed: {verr}");
            }
        }
        format!(
            "capture assertions failed (console_errors={}, page_errors={}, http_errors={}, network_failures={}, overflow_violations={}); see {}",
            self.totals.console_errors,
            self.totals.page_errors,
            self.totals.http_errors,
            self.totals.network_failures,
            self.totals.overflow_violations,
            self.report_path.display()
        )
    }
}

/// Validates and normalizes a `--url` base URL (`http://` or `https://`, no trailing `/`).
pub fn normalize_capture_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err(format!("--url must start with http:// or https:// (got `{raw}`)"));
    }
    let after_scheme = trimmed.split_once("://").map(|(_, r)| r).unwrap_or("");
    if after_scheme.is_empty() || after_scheme.starts_with('/') {
        return Err(format!("--url is missing a host (got `{raw}`)"));
    }
    if after_scheme.contains(['?', '#']) {
        return Err(format!(
            "--url must be a base URL without query or fragment (pass those in --paths; got `{raw}`)"
        ));
    }
    Ok(trimmed.to_string())
}

/// Parses and validates comma-separated `--paths` (each must start with a single `/`).
pub fn parse_capture_paths(raw: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for item in raw.split(',') {
        let p = item.trim();
        if p.is_empty() {
            continue;
        }
        if !p.starts_with('/') || p.starts_with("//") || p.contains('\0') {
            return Err(format!(
                "invalid capture path `{p}`: must be a relative path starting with a single `/`"
            ));
        }
        out.push(p.to_string());
    }
    if out.is_empty() {
        return Err("--paths must contain at least one path (e.g. `/`)".to_string());
    }
    Ok(out)
}

/// Parses comma-separated `WxH` viewport pairs within explicit inclusive bounds.
pub fn parse_viewports_bounded(
    raw: &str,
    min_dim: u32,
    max_width: u32,
    max_height: u32,
) -> Result<Vec<(u32, u32)>, String> {
    let mut out = Vec::new();
    for item in raw.split(',') {
        let token = item.trim();
        if token.is_empty() {
            continue;
        }
        let Some((w_str, h_str)) = token.split_once(['x', 'X']) else {
            return Err(format!("invalid viewport `{token}`: expected `WxH` (e.g. `1440x900`)"));
        };
        let width: u32 =
            w_str.parse().map_err(|_| format!("invalid viewport width in `{token}`"))?;
        let height: u32 =
            h_str.parse().map_err(|_| format!("invalid viewport height in `{token}`"))?;
        if !(min_dim..=max_width).contains(&width) || !(min_dim..=max_height).contains(&height) {
            return Err(format!(
                "viewport `{token}` out of bounds ({min_dim}..={max_width} x {min_dim}..={max_height})"
            ));
        }
        out.push((width, height));
    }
    if out.is_empty() {
        return Err("--viewports must contain at least one `WxH` entry".to_string());
    }
    Ok(out)
}

/// Parses and validates comma-separated `WxH` `--viewports` for full capture runs.
pub fn parse_capture_viewports(raw: &str) -> Result<Vec<Viewport>, String> {
    Ok(parse_viewports_bounded(raw, MIN_VIEWPORT_DIM, MAX_VIEWPORT_WIDTH, MAX_VIEWPORT_HEIGHT)?
        .into_iter()
        .map(|(width, height)| Viewport { width, height })
        .collect())
}

/// Returns a deterministic, collision-free, shell-safe PNG filename for `(path_index, path, viewport)`.
pub fn capture_screenshot_filename(path_index: usize, path: &str, viewport: Viewport) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in path.trim_start_matches('/').chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= 48 {
            break;
        }
    }
    let slug = slug.trim_end_matches('-');
    let label = if slug.is_empty() { "root" } else { slug };
    format!("{:02}_{label}_{viewport}.png", path_index + 1)
}

/// Extracts `(scroll_width, client_width)` from the JSON value returned by [`SETTLE_AND_MEASURE_JS`].
pub fn parse_measured_dimensions(val: &Value) -> (u32, u32) {
    let sw = val.get("scrollWidth").and_then(Value::as_u64).unwrap_or(0) as u32;
    let cw = val.get("clientWidth").and_then(Value::as_u64).unwrap_or(0) as u32;
    (sw, cw)
}

/// Computes horizontal overflow in pixels and evaluates all per-capture assertions.
pub fn evaluate_capture_diagnostics(
    viewport: Viewport,
    scroll_width: u32,
    client_width: u32,
    diag: CaptureDiagnostics<'_>,
) -> (u32, Vec<String>) {
    let baseline = if client_width > 0 { client_width.min(viewport.width) } else { viewport.width };
    let overflow_px = scroll_width.saturating_sub(baseline);
    let mut failures = Vec::new();
    if !diag.console_errors.is_empty() {
        failures.push(format!("{} console error(s)", diag.console_errors.len()));
    }
    if !diag.page_errors.is_empty() {
        failures.push(format!("{} uncaught page error(s)", diag.page_errors.len()));
    }
    if !diag.http_errors.is_empty() {
        failures.push(format!("{} HTTP >=400 response(s)", diag.http_errors.len()));
    }
    if !diag.network_failures.is_empty() {
        failures.push(format!("{} network failure(s)", diag.network_failures.len()));
    }
    if overflow_px > MAX_HORIZONTAL_OVERFLOW_PX {
        failures.push(format!(
            "horizontal overflow {overflow_px}px (scrollWidth={scroll_width}, baseline={baseline}, max={MAX_HORIZONTAL_OVERFLOW_PX}px)"
        ));
    }
    (overflow_px, failures)
}

/// Aggregates per-entry error and overflow counts across a capture run.
pub fn compute_capture_totals(captures: &[CaptureEntry]) -> CaptureTotals {
    let mut totals = CaptureTotals { captures: captures.len(), ..CaptureTotals::default() };
    for c in captures {
        totals.console_errors += c.console_errors.len();
        totals.page_errors += c.page_errors.len();
        totals.http_errors += c.http_errors.len();
        totals.network_failures += c.network_failures.len();
        if c.overflow_px > MAX_HORIZONTAL_OVERFLOW_PX {
            totals.overflow_violations += 1;
        }
    }
    totals
}

/// Atomically writes `report` as pretty-printed JSON to `report.report_path`.
pub fn write_capture_report(report: &CaptureReport) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(report)
        .map_err(|e| format!("serialize {}: {e}", report.report_path.display()))?;
    write_atomic_bytes(&report.report_path, &bytes, "caprep")
}

/// Builds a proxy-bypassing `reqwest::Client` suitable for local/loopback health probes.
pub fn loopback_http_client(timeout: Duration) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(timeout)
        .build()
        .map_err(|err| format!("failed building HTTP client: {err}"))
}

/// Attaches a bearer token when non-empty.
pub fn apply_optional_bearer(
    req: reqwest::RequestBuilder,
    auth_token: Option<&str>,
) -> reqwest::RequestBuilder {
    match auth_token {
        Some(tok) if !tok.is_empty() => req.bearer_auth(tok),
        _ => req,
    }
}

/// Probes `GET <base_url>/readyz` and validates HTTP 200 plus optional JSON [`HealthProbePayload`].
pub async fn check_readyz(
    base_url: &str,
    auth_token: Option<&str>,
    timeout: Duration,
) -> ReadyzCaptureCheck {
    let t0 = Instant::now();
    let client = match loopback_http_client(timeout.min(Duration::from_secs(5))) {
        Ok(c) => c,
        Err(e) => {
            return ReadyzCaptureCheck {
                ok: false,
                status: None,
                boot_id: None,
                ui_version: None,
                error: Some(e),
                elapsed_ms: t0.elapsed().as_millis() as u64,
            };
        }
    };
    let readyz_url = format!("{base_url}/readyz");
    let resp = match apply_optional_bearer(client.get(&readyz_url), auth_token).send().await {
        Ok(r) => r,
        Err(e) => {
            return ReadyzCaptureCheck {
                ok: false,
                status: None,
                boot_id: None,
                ui_version: None,
                error: Some(format!("GET {readyz_url} failed: {e}")),
                elapsed_ms: t0.elapsed().as_millis() as u64,
            };
        }
    };
    let status = resp.status().as_u16();
    if status != 200 {
        return ReadyzCaptureCheck {
            ok: false,
            status: Some(status),
            boot_id: None,
            ui_version: None,
            error: Some(format!("GET {readyz_url} returned HTTP {status} (expected 200)")),
            elapsed_ms: t0.elapsed().as_millis() as u64,
        };
    }
    let body = match resp.bytes().await {
        Ok(b) => b,
        Err(e) => {
            return ReadyzCaptureCheck {
                ok: false,
                status: Some(status),
                boot_id: None,
                ui_version: None,
                error: Some(format!("GET {readyz_url} body read failed: {e}")),
                elapsed_ms: t0.elapsed().as_millis() as u64,
            };
        }
    };
    let trimmed = std::str::from_utf8(&body).ok().map(str::trim).unwrap_or("");
    if trimmed.starts_with('{') {
        match serde_json::from_slice::<HealthProbePayload>(&body) {
            Ok(payload) if payload.ok && payload.store_ok != Some(false) => ReadyzCaptureCheck {
                ok: true,
                status: Some(status),
                boot_id: payload.boot_id,
                ui_version: payload.ui_version,
                error: None,
                elapsed_ms: t0.elapsed().as_millis() as u64,
            },
            Ok(payload) => ReadyzCaptureCheck {
                ok: false,
                status: Some(status),
                boot_id: payload.boot_id,
                ui_version: payload.ui_version,
                error: Some(format!(
                    "GET {readyz_url} returned HTTP 200 but unhealthy payload (ok={}, store_ok={:?})",
                    payload.ok, payload.store_ok
                )),
                elapsed_ms: t0.elapsed().as_millis() as u64,
            },
            Err(e) => ReadyzCaptureCheck {
                ok: false,
                status: Some(status),
                boot_id: None,
                ui_version: None,
                error: Some(format!("GET {readyz_url} returned invalid JSON: {e}")),
                elapsed_ms: t0.elapsed().as_millis() as u64,
            },
        }
    } else {
        ReadyzCaptureCheck {
            ok: true,
            status: Some(status),
            boot_id: None,
            ui_version: None,
            error: None,
            elapsed_ms: t0.elapsed().as_millis() as u64,
        }
    }
}

/// Mutable state accumulated during a headless capture session.
#[derive(Debug, Clone, Default)]
pub struct CaptureRunState {
    pub chrome_launch_ms: u64,
    pub captures: Vec<CaptureEntry>,
    pub video: Option<CaptureVideoReport>,
}

/// Inputs for assembling and persisting a final [`CaptureReport`].
#[derive(Debug)]
pub struct CaptureReportInput {
    pub url: String,
    pub ephemeral: bool,
    pub out_dir: PathBuf,
    pub report_path: PathBuf,
    pub readyz: ReadyzCaptureCheck,
    pub allow_errors: bool,
    pub timed_out: bool,
    pub error: Option<String>,
    pub expected_count: usize,
    pub total_elapsed_ms: u64,
    pub state: CaptureRunState,
}

/// Computes totals + pass/fail status, writes `capture_report.json`, and returns the report.
pub fn finalize_capture_report(input: CaptureReportInput) -> Result<CaptureReport, String> {
    let totals = compute_capture_totals(&input.state.captures);
    let video_ok = input.state.video.as_ref().is_none_or(|v| v.error.is_none());
    let passed = input.readyz.ok
        && !input.timed_out
        && input.error.is_none()
        && video_ok
        && input.state.captures.len() == input.expected_count
        && input.state.captures.iter().all(|c| c.passed);
    let report = CaptureReport {
        schema_version: CAPTURE_REPORT_SCHEMA_VERSION,
        url: input.url,
        ephemeral: input.ephemeral,
        out_dir: input.out_dir,
        report_path: input.report_path,
        readyz: input.readyz,
        passed,
        allow_errors: input.allow_errors,
        timed_out: input.timed_out,
        error: input.error,
        chrome_launch_ms: input.state.chrome_launch_ms,
        total_elapsed_ms: input.total_elapsed_ms,
        captures: input.state.captures,
        totals,
        video: input.state.video,
    };
    write_capture_report(&report)?;
    Ok(report)
}

/// Inputs for [`build_video_artifacts_with`].
pub struct VideoArtifactInput<'a> {
    pub ffmpeg_bin: Option<PathBuf>,
    pub out_dir: &'a Path,
    pub frame_dir: &'a Path,
    pub screencast_frames: Vec<(f64, PathBuf)>,
    pub captures: &'a [CaptureEntry],
    pub max_viewport: Viewport,
}

/// Builds MP4 + contact-sheet video artifacts using caller-supplied `ffmpeg` encoder callbacks.
pub fn build_video_artifacts_with<FM, FS>(
    input: VideoArtifactInput<'_>,
    encode_mp4: FM,
    encode_sheet: FS,
) -> CaptureVideoReport
where
    FM: FnOnce(&Path, &[(f64, PathBuf)], &Path, &Path, u32, u32) -> Result<(), String>,
    FS: FnOnce(&Path, &[PathBuf], &Path, &Path, usize) -> Result<usize, String>,
{
    let t0 = Instant::now();
    let (frames, used_fallback): (Vec<(f64, PathBuf)>, bool) =
        if !input.screencast_frames.is_empty() {
            (input.screencast_frames, false)
        } else {
            (
                input
                    .captures
                    .iter()
                    .enumerate()
                    .map(|(i, c)| (i as f64 * 0.6, c.screenshot.clone()))
                    .collect(),
                true,
            )
        };
    let frame_count = frames.len();
    let Some(ffmpeg) = input.ffmpeg_bin else {
        return CaptureVideoReport {
            mp4_path: None,
            contact_sheet_path: None,
            frame_count,
            contact_sheet_tiles: 0,
            used_screenshot_fallback: used_fallback,
            elapsed_ms: t0.elapsed().as_millis() as u64,
            error: Some("ffmpeg binary not found (install ffmpeg or pass --ffmpeg)".to_string()),
        };
    };
    if frames.is_empty() {
        return CaptureVideoReport {
            mp4_path: None,
            contact_sheet_path: None,
            frame_count: 0,
            contact_sheet_tiles: 0,
            used_screenshot_fallback: used_fallback,
            elapsed_ms: t0.elapsed().as_millis() as u64,
            error: Some("zero frames available for video capture".to_string()),
        };
    }

    let mut errs = Vec::new();
    let mp4_target = input.out_dir.join("capture.mp4");
    let mp4_concat = input.frame_dir.join("frames_concat.txt");
    let mp4_path = match encode_mp4(
        &ffmpeg,
        &frames,
        &mp4_concat,
        &mp4_target,
        input.max_viewport.width,
        input.max_viewport.height,
    ) {
        Ok(()) => Some(mp4_target),
        Err(e) => {
            errs.push(e);
            None
        }
    };

    let sheet_target = input.out_dir.join("contact_sheet.png");
    let sheet_concat = input.frame_dir.join("sheet_concat.txt");
    let frame_paths: Vec<PathBuf> = frames.iter().map(|(_, p)| p.clone()).collect();
    let (contact_sheet_path, contact_sheet_tiles) = match encode_sheet(
        &ffmpeg,
        &frame_paths,
        &sheet_concat,
        &sheet_target,
        MAX_CONTACT_SHEET_TILES,
    ) {
        Ok(tiles) => (Some(sheet_target), tiles),
        Err(e) => {
            errs.push(e);
            (None, 0)
        }
    };

    CaptureVideoReport {
        mp4_path,
        contact_sheet_path,
        frame_count,
        contact_sheet_tiles,
        used_screenshot_fallback: used_fallback,
        elapsed_ms: t0.elapsed().as_millis() as u64,
        error: (!errs.is_empty()).then(|| errs.join("; ")),
    }
}

/// Configuration for the portable OSS headless CDP capture runner ([`run_script_capture`]).
#[derive(Debug, Clone)]
pub struct OssCaptureConfig {
    pub repo_root: PathBuf,
    pub url: Option<String>,
    pub ephemeral: bool,
    pub imp_bin: Option<PathBuf>,
    pub node_bin: Option<PathBuf>,
    pub chrome_bin: Option<PathBuf>,
    pub capture_script: Option<PathBuf>,
    pub paths: Vec<String>,
    pub viewports: Vec<Viewport>,
    pub out_dir: PathBuf,
    pub timeout: Duration,
    pub allow_errors: bool,
    pub auth_token: Option<String>,
    pub extra_server_env: Vec<(String, String)>,
}

/// Runs a portable OSS headless CDP capture against `--url` or an isolated ephemeral `imp ui`
/// server using `clients/web/scripts/cdp_capture.ts`, always writing `<out_dir>/capture_report.json`.
pub async fn run_script_capture(cfg: OssCaptureConfig) -> Result<CaptureReport, String> {
    if cfg.timeout.is_zero() {
        return Err("--timeout-secs must be >= 1".to_string());
    }
    if cfg.paths.is_empty() {
        return Err("--paths must contain at least one path (e.g. `/`)".to_string());
    }
    if cfg.viewports.is_empty() {
        return Err("--viewports must contain at least one `WxH` entry".to_string());
    }
    if cfg.ephemeral && cfg.url.is_some() {
        return Err("--ephemeral and --url are mutually exclusive".to_string());
    }
    let normalized_url = if cfg.ephemeral {
        None
    } else {
        let raw = cfg
            .url
            .as_deref()
            .ok_or_else(|| "capture requires --url <base_url> or --ephemeral".to_string())?;
        Some(normalize_capture_base_url(raw)?)
    };
    let expected_count = cfg.paths.len() * cfg.viewports.len();
    fs::create_dir_all(&cfg.out_dir)
        .map_err(|e| format!("failed creating output dir {}: {e}", cfg.out_dir.display()))?;
    let report_path = cfg.out_dir.join(CAPTURE_REPORT_FILENAME);
    let started = Instant::now();
    let deadline = started + cfg.timeout;

    let (base_url, ephemeral_server) = match normalized_url {
        Some(u) => (u, None),
        None => {
            let imp_bin = resolve_oss_imp_bin(cfg.imp_bin.as_deref(), &cfg.repo_root)?;
            let spawn_deadline = deadline.min(Instant::now() + Duration::from_secs(30));
            match EphemeralUiGuard::spawn(
                &imp_bin,
                &cfg.repo_root,
                &cfg.extra_server_env,
                spawn_deadline,
            )
            .await
            {
                Ok(srv) => (srv.base_url.clone(), Some(srv)),
                Err(err) => {
                    let elapsed_ms = started.elapsed().as_millis() as u64;
                    return finalize_capture_report(CaptureReportInput {
                        url: "http://127.0.0.1:0".to_string(),
                        ephemeral: true,
                        out_dir: cfg.out_dir,
                        report_path,
                        readyz: ReadyzCaptureCheck {
                            ok: false,
                            status: None,
                            boot_id: None,
                            ui_version: None,
                            error: Some(err.clone()),
                            elapsed_ms,
                        },
                        allow_errors: cfg.allow_errors,
                        timed_out: started.elapsed() >= cfg.timeout,
                        error: Some(err),
                        expected_count,
                        total_elapsed_ms: elapsed_ms,
                        state: CaptureRunState::default(),
                    });
                }
            }
        }
    };

    let auth = if cfg.ephemeral { None } else { cfg.auth_token.as_deref() };
    let readyz = check_readyz(&base_url, auth, deadline.saturating_duration_since(Instant::now())).await;
    if !readyz.ok {
        if let Some(srv) = ephemeral_server {
            srv.shutdown().await;
        }
        return finalize_capture_report(CaptureReportInput {
            url: base_url,
            ephemeral: cfg.ephemeral,
            out_dir: cfg.out_dir,
            report_path,
            error: readyz.error.clone(),
            readyz,
            allow_errors: cfg.allow_errors,
            timed_out: false,
            expected_count,
            total_elapsed_ms: started.elapsed().as_millis() as u64,
            state: CaptureRunState::default(),
        });
    }

    let script = cfg.capture_script.unwrap_or_else(|| cfg.repo_root.join(CDP_CAPTURE_SCRIPT_REL));
    let prep: Result<PathBuf, String> = if !script.is_file() {
        Err(format!("CDP capture script missing at {}", script.display()))
    } else {
        resolve_node_bin(cfg.node_bin.as_deref())
    };
    let node = match prep {
        Ok(n) => n,
        Err(err) => {
            if let Some(srv) = ephemeral_server {
                srv.shutdown().await;
            }
            return finalize_capture_report(CaptureReportInput {
                url: base_url,
                ephemeral: cfg.ephemeral,
                out_dir: cfg.out_dir,
                report_path,
                readyz,
                allow_errors: cfg.allow_errors,
                timed_out: false,
                error: Some(err),
                expected_count,
                total_elapsed_ms: started.elapsed().as_millis() as u64,
                state: CaptureRunState::default(),
            });
        }
    };

    let budget = deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(100));
    let timeout_ms = budget.as_millis().min(u128::from(u64::MAX)).to_string();
    let paths_arg = cfg.paths.join(",");
    let viewports_arg = cfg.viewports.iter().map(ToString::to_string).collect::<Vec<_>>().join(",");
    let url_owned = base_url.clone();
    let out_owned = cfg.out_dir.clone();
    let repo_owned = cfg.repo_root.clone();
    let chrome = cfg.chrome_bin.clone();
    let run_res = tokio::task::spawn_blocking(move || {
        let mut cmd = Command::new(&node);
        cmd.args(["--experimental-strip-types", "--no-warnings"])
            .arg(&script)
            .args(["--url", &url_owned, "--paths", &paths_arg, "--viewports", &viewports_arg])
            .arg("--out")
            .arg(&out_owned)
            .args(["--timeout-ms", &timeout_ms])
            .current_dir(&repo_owned);
        if let Some(ch) = chrome {
            cmd.arg("--chrome").arg(ch);
        }
        run_bounded_output(cmd, "cdp_capture", budget, MAX_CAPTURE_STDOUT_BYTES)
    })
    .await;

    if let Some(srv) = ephemeral_server {
        srv.shutdown().await;
    }

    let mut state = CaptureRunState::default();
    let mut timed_out = false;
    let mut run_error = None;
    match run_res {
        Ok(Ok(out)) => {
            let stdout_str = String::from_utf8_lossy(&out.stdout);
            let parsed = stdout_str
                .lines()
                .rev()
                .map(str::trim)
                .find(|l| l.starts_with('{'))
                .and_then(|line| serde_json::from_str::<UiFastCaptureSummary>(line).ok());
            match parsed {
                Some(summary) => {
                    state.chrome_launch_ms = summary.chrome_launch_ms;
                    for e in summary.captures {
                        let vp = Viewport { width: e.width, height: e.height };
                        let (overflow_px, failures) = evaluate_capture_diagnostics(
                            vp,
                            e.scroll_width,
                            e.client_width,
                            CaptureDiagnostics {
                                console_errors: &e.console_errors,
                                page_errors: &e.page_errors,
                                http_errors: &e.http_errors,
                                network_failures: &e.network_failures,
                            },
                        );
                        state.captures.push(CaptureEntry {
                            path: e.path,
                            url: e.url,
                            viewport: e.viewport,
                            width: e.width,
                            height: e.height,
                            mobile: vp.is_mobile(),
                            screenshot: e.screenshot,
                            screenshot_bytes: e.screenshot_bytes,
                            elapsed_ms: e.elapsed_ms,
                            scroll_width: e.scroll_width,
                            client_width: e.client_width,
                            overflow_px,
                            console_errors: e.console_errors,
                            page_errors: e.page_errors,
                            http_errors: e.http_errors,
                            network_failures: e.network_failures,
                            passed: failures.is_empty(),
                            failures,
                        });
                    }
                    if !out.status.success() && state.captures.iter().all(|c| c.passed) {
                        let tail = format_output_tail(&out.stdout, &out.stderr, 1024);
                        run_error = Some(format!("cdp_capture exited with {}: {tail}", out.status));
                    }
                }
                None => {
                    let tail = format_output_tail(&out.stdout, &out.stderr, 2048);
                    run_error = Some(format!("cdp_capture failed ({}): {tail}", out.status));
                }
            }
        }
        Ok(Err(e)) => {
            timed_out = started.elapsed() >= cfg.timeout || e.contains("timed out");
            run_error = Some(e);
        }
        Err(e) => {
            run_error = Some(format!("cdp_capture task panicked: {e}"));
        }
    }

    finalize_capture_report(CaptureReportInput {
        url: base_url,
        ephemeral: cfg.ephemeral,
        out_dir: cfg.out_dir,
        report_path,
        readyz,
        allow_errors: cfg.allow_errors,
        timed_out,
        error: run_error,
        expected_count,
        total_elapsed_ms: started.elapsed().as_millis() as u64,
        state,
    })
}
