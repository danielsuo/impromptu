//! One-shot, lock-free ephemeral `ui-fast` verifier and OSS `flywheel` CLI (`diff-stat`,
//! `ui-fast`).
//!
//! For pure UI-asset diffs (rejecting non-UI changes, deletions of embedded assets, and orphan
//! `dist/`-only diffs), `ui-fast`:
//! 1. Runs `node clients/web/tools/build_ui.mjs --no-check --json`, verifies `clients/web/dist/asset_manifest.json`
//!    and post-build frontend outputs, and re-checks the diff so newly emitted non-overlay files
//!    (such as `clients/web/dist/embedded_assets.in`) fail closed.
//! 2. Runs in parallel with zero shared stage-lock contention:
//!    - deterministic `dist/` verification (`node clients/web/tools/build_ui.mjs --check --no-check --json`
//!      matching the build `dist_sha256`),
//!    - strict `tsc --noEmit` across root and affected frontend `tsconfig.json` projects,
//!    - fast/affected pure-Node UI unit tests (always including `clients/web/tests/invariants.test.ts` when
//!      present),
//!    - targeted `clients/web/tests/invariants_cdp.test.ts` subtests when present and matched by the diff,
//!    - an isolated ephemeral-port (`127.0.0.1:0`) UI server serving `IMP_UI_ASSETS_ROOT` + headless
//!      CDP capture across `--paths` and `--viewports`, asserting 0 console, page, `HTTP >= 400`,
//!      network, and horizontal-overflow errors.

use crate::diff_stat::{
    collect_vcs_diff_stat, format_output_tail, run_bounded_output, DiffStatSummary, VcsDiffOptions,
    VcsKind,
};
use crate::ui_assets::{
    classify_ui_only_diff_with_plugin_roots, compute_ui_assets_dir_sha256_with_plugin_roots,
    find_post_build_frontend_defect_with_plugin_roots, is_safe_plugin_name, sha256_file,
    verify_asset_manifest, RepoChangedFile, UiDiffClassification, DEFAULT_PLUGIN_ROOT_PREFIXES,
    UI_ASSETS_ROOT_ENV,
};
use crate::child::ChildProcessGroup;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tempfile::TempDir;

/// Current JSON schema version for [`UiFastReceipt`].
pub const UI_FAST_SCHEMA_VERSION: u32 = 1;
/// Default comma-separated routes captured by `ui-fast`.
pub const DEFAULT_UI_FAST_PATHS: &str = "/";
/// Default comma-separated viewports captured by `ui-fast`.
pub const DEFAULT_UI_FAST_VIEWPORTS: &str = "1440x900,390x844";
/// Default overall wall-clock budget (seconds) for `ui-fast`.
pub const DEFAULT_UI_FAST_TIMEOUT_SECS: u64 = 120;
/// Default repository-relative Node frontend build wrapper.
pub const BUILD_UI_SCRIPT_REL: &str = "clients/web/tools/build_ui.mjs";
/// Default repository-relative zero-dependency Node CDP capture runner.
pub const CDP_CAPTURE_SCRIPT_REL: &str = "clients/web/scripts/cdp_capture.ts";
/// Repository-relative pure-Node UI invariant suite (run whenever present).
pub const UI_INVARIANTS_TEST_REL: &str = "clients/web/tests/invariants.test.ts";
/// Repository-relative headless-Chrome UI invariant suite (run when present & path-matched).
pub const UI_INVARIANTS_CDP_TEST_REL: &str = "clients/web/tests/invariants_cdp.test.ts";

const EMBEDDED_ASSETS_IN_REL: &str = "clients/web/dist/embedded_assets.in";
const MIN_VIEWPORT_DIM: u32 = 200;
const MAX_VIEWPORT_WIDTH: u32 = 3840;
const MAX_VIEWPORT_HEIGHT: u32 = 2160;
const MOBILE_VIEWPORT_MAX_WIDTH: u32 = 600;
const MAX_DIRECT_STORE_SOCKET_BYTES: usize = 96;
const DISCOVERY_POLL_INTERVAL: Duration = Duration::from_millis(25);
const READYZ_POLL_INTERVAL: Duration = Duration::from_millis(50);
const ASYNC_TERM_GRACE: Duration = Duration::from_millis(300);
const DROP_TERM_GRACE: Duration = Duration::from_millis(150);
const NODE_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_TOOL_STDOUT_BYTES: usize = 2 * 1024 * 1024;
const MAX_NODE_TEST_FAILURE_SUMMARY_ITEMS: usize = 20;
const MAX_NODE_TEST_FAILURE_SUMMARY_BYTES: usize = 2048;
const MAX_NODE_TEST_FAILURE_ENTRY_BYTES: usize = 240;
const LISTENING_LOG_MARKER: &str = "store-ui listening on http://";
const SLOW_UI_UNIT_TESTS: &[&str] = &[
    "core_runtime.test.ts",
    "m4e_cem_and_gate.test.ts",
    "s2a_state_perf.test.ts",
    "w6_motion_120hz.test.ts",
];

static OUT_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

/// Parsed `WxH` browser viewport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiViewport {
    pub width: u32,
    pub height: u32,
}

impl UiViewport {
    pub fn is_mobile(self) -> bool {
        self.width <= MOBILE_VIEWPORT_MAX_WIDTH
    }
}

impl fmt::Display for UiViewport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}x{}", self.width, self.height)
    }
}

/// Parses and validates comma-separated `--paths` (each starting with a single `/`).
pub fn parse_ui_fast_paths(raw: &str) -> Result<Vec<String>, String> {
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

/// Parses and validates comma-separated `WxH` `--viewports`.
pub fn parse_ui_fast_viewports(raw: &str) -> Result<Vec<UiViewport>, String> {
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
        if !(MIN_VIEWPORT_DIM..=MAX_VIEWPORT_WIDTH).contains(&width)
            || !(MIN_VIEWPORT_DIM..=MAX_VIEWPORT_HEIGHT).contains(&height)
        {
            return Err(format!(
                "viewport `{token}` out of bounds ({MIN_VIEWPORT_DIM}..={MAX_VIEWPORT_WIDTH} x {MIN_VIEWPORT_DIM}..={MAX_VIEWPORT_HEIGHT})"
            ));
        }
        out.push(UiViewport { width, height });
    }
    if out.is_empty() {
        return Err("--viewports must contain at least one `WxH` entry".to_string());
    }
    Ok(out)
}

/// Outcome of a single `ui-fast` lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiFastStageStatus {
    Passed,
    Failed,
    Skipped,
}

/// Timing and status receipt for one `ui-fast` lane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiFastStageReceipt {
    pub status: UiFastStageStatus,
    pub elapsed_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl UiFastStageReceipt {
    fn passed(elapsed_ms: u64, detail: Option<String>) -> Self {
        Self { status: UiFastStageStatus::Passed, elapsed_ms, detail }
    }
    fn failed(elapsed_ms: u64, detail: impl Into<String>) -> Self {
        Self { status: UiFastStageStatus::Failed, elapsed_ms, detail: Some(detail.into()) }
    }
    fn skipped(detail: impl Into<String>) -> Self {
        Self { status: UiFastStageStatus::Skipped, elapsed_ms: 0, detail: Some(detail.into()) }
    }
}

/// All tracked execution stages inside [`UiFastReceipt`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiFastStages {
    pub build: UiFastStageReceipt,
    pub dist_check: UiFastStageReceipt,
    pub typecheck: UiFastStageReceipt,
    pub unit_tests: UiFastStageReceipt,
    pub cdp_invariants: UiFastStageReceipt,
    pub capture: UiFastStageReceipt,
}

/// Per-`(path, viewport)` headless CDP capture result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiFastCaptureEntry {
    pub path: String,
    pub url: String,
    pub viewport: String,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub mobile: bool,
    pub screenshot: PathBuf,
    pub screenshot_bytes: u64,
    #[serde(default)]
    pub elapsed_ms: u64,
    pub scroll_width: u32,
    pub client_width: u32,
    #[serde(default)]
    pub overflow_px: u32,
    #[serde(default)]
    pub console_errors: Vec<String>,
    #[serde(default)]
    pub page_errors: Vec<String>,
    #[serde(default)]
    pub http_errors: Vec<String>,
    #[serde(default)]
    pub network_failures: Vec<String>,
    #[serde(default)]
    pub passed: bool,
    #[serde(default)]
    pub failures: Vec<String>,
}

/// Aggregated error counts across all CDP captures.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiFastCaptureTotals {
    pub captures: usize,
    pub console_errors: usize,
    pub page_errors: usize,
    pub http_errors: usize,
    pub network_failures: usize,
    pub overflow_violations: usize,
}

/// Summary returned by the headless CDP capture lane.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiFastCaptureSummary {
    pub captures: Vec<UiFastCaptureEntry>,
    #[serde(default)]
    pub totals: UiFastCaptureTotals,
    #[serde(default)]
    pub chrome_launch_ms: u64,
}

/// Compact machine-readable receipt emitted by [`run_ui_fast`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiFastReceipt {
    pub schema_version: u32,
    pub passed: bool,
    pub repo_root: PathBuf,
    pub vcs: String,
    pub change_id: String,
    pub snapshot_hash: String,
    pub diff: DiffStatSummary,
    pub files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dist_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assets_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_manifest_hash: Option<String>,
    pub deterministic_dist: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ephemeral_port: Option<u16>,
    /// Always `false`: `ui-fast` never acquires or touches any shared dev-server stage lock.
    pub shared_stage_lock_used: bool,
    pub out_dir: PathBuf,
    pub stages: UiFastStages,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unit_test_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cdp_invariant_pattern: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture: Option<UiFastCaptureSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<String>,
    pub total_elapsed_ms: u64,
}

/// Runtime configuration for [`run_ui_fast`].
#[derive(Debug, Clone)]
pub struct UiFastConfig {
    pub repo_root: PathBuf,
    pub paths: Vec<String>,
    pub viewports: Vec<UiViewport>,
    pub out_dir: Option<PathBuf>,
    pub revision: Option<String>,
    pub vcs: VcsKind,
    pub vcs_bin: Option<PathBuf>,
    pub plugin_roots: Vec<String>,
    pub imp_bin: Option<PathBuf>,
    pub node_bin: Option<PathBuf>,
    pub test_node_bin: Option<PathBuf>,
    pub tsc_bin: Option<PathBuf>,
    pub chrome_bin: Option<PathBuf>,
    pub build_script: Option<PathBuf>,
    pub capture_script: Option<PathBuf>,
    /// Extra environment variables applied to the isolated ephemeral UI server after stripping
    /// inherited `IMP_*` variables (e.g. downstream adapter flags disabling background sync).
    pub extra_server_env: Vec<(String, String)>,
    pub timeout: Duration,
}

impl UiFastConfig {
    pub fn new(repo_root: impl Into<PathBuf>) -> Self {
        Self {
            repo_root: repo_root.into(),
            paths: vec!["/".to_string()],
            viewports: vec![
                UiViewport { width: 1440, height: 900 },
                UiViewport { width: 390, height: 844 },
            ],
            out_dir: None,
            revision: None,
            vcs: VcsKind::Auto,
            vcs_bin: None,
            plugin_roots: DEFAULT_PLUGIN_ROOT_PREFIXES.iter().map(|s| (*s).to_string()).collect(),
            imp_bin: None,
            node_bin: None,
            test_node_bin: None,
            tsc_bin: None,
            chrome_bin: None,
            build_script: None,
            capture_script: None,
            extra_server_env: Vec::new(),
            timeout: Duration::from_secs(DEFAULT_UI_FAST_TIMEOUT_SECS),
        }
    }
}

#[derive(Debug, Deserialize)]
struct BuildUiJson {
    ok: bool,
    dist_sha256: String,
    #[serde(default)]
    file_count: usize,
}

/// Re-evaluates all CDP capture assertions in Rust (never trusting a caller-set `passed` bit).
pub fn evaluate_capture_summary(
    mut summary: UiFastCaptureSummary,
    expected_paths: &[String],
    expected_viewports: &[UiViewport],
) -> (UiFastCaptureSummary, Vec<String>) {
    let mut totals = UiFastCaptureTotals::default();
    let mut all_failures = Vec::new();
    let expected_count = expected_paths.len().saturating_mul(expected_viewports.len());
    let expected_pairs: BTreeSet<(String, String)> = expected_paths
        .iter()
        .flat_map(|p| expected_viewports.iter().map(move |v| (p.clone(), v.to_string())))
        .collect();
    let seen_pairs: BTreeSet<(String, String)> =
        summary.captures.iter().map(|c| (c.path.clone(), c.viewport.clone())).collect();
    if summary.captures.len() != expected_count || seen_pairs != expected_pairs {
        all_failures.push(format!(
            "capture matrix mismatch: expected {expected_count} ({} path(s) x {} viewport(s)), got {} ({} unique)",
            expected_paths.len(),
            expected_viewports.len(),
            summary.captures.len(),
            seen_pairs.len()
        ));
    }

    for entry in &mut summary.captures {
        let mut entry_failures = Vec::new();
        let baseline =
            if entry.client_width > 0 { entry.client_width.min(entry.width) } else { entry.width };
        entry.overflow_px = entry.scroll_width.saturating_sub(baseline);
        if entry.screenshot_bytes == 0 {
            entry_failures.push(format!("empty screenshot {}", entry.screenshot.display()));
        }
        if !entry.console_errors.is_empty() {
            entry_failures.push(format!(
                "{} console error(s): {}",
                entry.console_errors.len(),
                entry.console_errors.join(" | ")
            ));
        }
        if !entry.page_errors.is_empty() {
            entry_failures.push(format!(
                "{} page error(s): {}",
                entry.page_errors.len(),
                entry.page_errors.join(" | ")
            ));
        }
        if !entry.http_errors.is_empty() {
            entry_failures.push(format!(
                "{} HTTP>=400 error(s): {}",
                entry.http_errors.len(),
                entry.http_errors.join(" | ")
            ));
        }
        if !entry.network_failures.is_empty() {
            entry_failures.push(format!(
                "{} network failure(s): {}",
                entry.network_failures.len(),
                entry.network_failures.join(" | ")
            ));
        }
        if entry.overflow_px > 0 {
            entry_failures.push(format!(
                "horizontal overflow {}px (scrollWidth={} > baseline={baseline})",
                entry.overflow_px, entry.scroll_width
            ));
        }

        totals.captures += 1;
        totals.console_errors += entry.console_errors.len();
        totals.page_errors += entry.page_errors.len();
        totals.http_errors += entry.http_errors.len();
        totals.network_failures += entry.network_failures.len();
        if entry.overflow_px > 0 {
            totals.overflow_violations += 1;
        }
        entry.passed = entry_failures.is_empty();
        for f in &entry_failures {
            all_failures.push(format!("{}@{}: {f}", entry.path, entry.viewport));
        }
        entry.failures = entry_failures;
    }

    summary.totals = totals;
    (summary, all_failures)
}

fn is_fast_ui_unit_test_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if !lower.ends_with(".test.ts")
        || lower.ends_with("_cdp.test.ts")
        || lower.ends_with(".cdp.test.ts")
        || lower.contains("_cdp_")
        || lower.ends_with("_chrome.test.ts")
        || lower.contains("integrated")
    {
        return false;
    }
    !SLOW_UI_UNIT_TESTS.contains(&lower.as_str())
}

fn collect_fast_ui_tests_under(dir: &Path, in_tests_dir: bool, out: &mut BTreeSet<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        let path = entry.path();
        if ft.is_dir() {
            if matches!(name, "node_modules" | "dist" | "target" | ".git" | ".jj") {
                continue;
            }
            collect_fast_ui_tests_under(&path, in_tests_dir || name == "tests", out);
        } else if ft.is_file() && in_tests_dir && is_fast_ui_unit_test_filename(name) {
            out.insert(path);
        }
    }
}

/// Selects existing fast, non-CDP `*.test.ts` suites affected by `changed_files`, unconditionally
/// including `clients/web/tests/invariants.test.ts` when present on any UI diff.
pub fn select_ui_unit_tests(
    repo_root: &Path,
    changed_files: &[RepoChangedFile],
    plugin_roots: &[&str],
) -> Vec<PathBuf> {
    let mut scan_roots = BTreeSet::new();
    let mut selected = BTreeSet::new();
    let mut touched_ui = false;

    for cf in changed_files {
        let rel = cf.path.as_str();
        if rel.starts_with("clients/web/") {
            touched_ui = true;
            scan_roots.insert(repo_root.join("clients/web"));
        } else if rel.starts_with("agent/ui/") {
            touched_ui = true;
            scan_roots.insert(repo_root.join("agent/ui"));
        } else {
            for prefix in plugin_roots {
                let Some(after) = rel.strip_prefix(prefix).and_then(|s| s.strip_prefix('/')) else {
                    continue;
                };
                let Some((plugin, rest)) = after.split_once('/') else {
                    continue;
                };
                if is_safe_plugin_name(plugin) && rest.starts_with("ui/") {
                    touched_ui = true;
                    scan_roots.insert(repo_root.join(prefix).join(plugin).join("ui"));
                }
            }
        }
        if !cf.is_deletion {
            let cand = repo_root.join(rel);
            if cand
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(is_fast_ui_unit_test_filename)
                && cand.is_file()
            {
                selected.insert(cand);
            }
        }
    }
    for root in scan_roots {
        collect_fast_ui_tests_under(&root, false, &mut selected);
    }
    if touched_ui {
        let inv = repo_root.join(UI_INVARIANTS_TEST_REL);
        if inv.is_file() {
            selected.insert(inv);
        }
    }
    selected.into_iter().collect()
}

pub(crate) fn strip_ansi_and_controls(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for ch in chars.by_ref() {
                        if ('@'..='~').contains(&ch) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(ch) = chars.next() {
                        if ch == '\x07'
                            || (ch == '\x1b' && chars.peek() == Some(&'\\') && chars.next().is_some())
                        {
                            break;
                        }
                    }
                }
                _ => {}
            }
        } else if c == '\n' || c == '\t' || !c.is_control() {
            out.push(c);
        }
    }
    out
}

fn truncate_utf8_with_ellipsis(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let ellipsis = if max_bytes > 3 { "..." } else { "" };
    let mut end = max_bytes - ellipsis.len();
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{ellipsis}", &s[..end])
}

fn normalize_single_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_duration_token(s: &str) -> bool {
    let Some(num) = s.strip_suffix("ms").or_else(|| s.strip_suffix('s')) else {
        return false;
    };
    !num.is_empty()
        && num.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && num.bytes().any(|b| b.is_ascii_digit())
        && num.bytes().filter(|&b| b == b'.').count() <= 1
}

fn has_unescaped_skip_or_todo_directive(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.iter().enumerate().any(|(i, &b)| {
        if b != b'#' || (i > 0 && bytes[i - 1] == b'\\') {
            return false;
        }
        let after = s[i + 1..].trim_start();
        ["SKIP", "TODO"].iter().any(|kw| {
            after.get(..kw.len()).is_some_and(|p| p.eq_ignore_ascii_case(kw))
                && after[kw.len()..].bytes().next().is_none_or(|c| !c.is_ascii_alphanumeric())
        })
    })
}

fn parse_spec_failure_line(trimmed: &str) -> Option<String> {
    let rest = trimmed.strip_prefix("✖ ")?.trim();
    if rest.is_empty() || rest.eq_ignore_ascii_case("failing tests:") {
        return None;
    }
    let mut search_end = rest.len();
    while let Some(rel_open) = rest[..search_end].rfind(" (") {
        let dur_start = rel_open + 2;
        if let Some(rel_close) = rest[dur_start..].find(')') {
            let dur_end = dur_start + rel_close;
            if is_duration_token(&rest[dur_start..dur_end]) {
                let trailing = rest[dur_end + 1..].trim();
                if trailing.starts_with('#') {
                    return None;
                }
                if trailing.is_empty() {
                    let name = normalize_single_line(&rest[..rel_open]);
                    return (!name.is_empty()).then_some(name);
                }
            }
        }
        if rel_open == 0 {
            break;
        }
        search_end = rel_open;
    }
    if has_unescaped_skip_or_todo_directive(rest) {
        return None;
    }
    let name = normalize_single_line(rest);
    (!name.is_empty()).then_some(name)
}

fn strip_location_line_col(mut loc: &str) -> &str {
    for _ in 0..2 {
        match loc.rsplit_once(':') {
            Some((head, tail)) if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) => {
                loc = head;
            }
            _ => break,
        }
    }
    loc
}

fn path_suffix_matches(longer: &str, shorter: &str) -> bool {
    !shorter.is_empty()
        && longer.ends_with(shorter)
        && (longer.len() == shorter.len()
            || shorter.starts_with('/')
            || longer.as_bytes()[longer.len() - shorter.len() - 1] == b'/')
}

fn format_failure_entry(location: Option<&str>, name: &str) -> String {
    let clean_name = normalize_single_line(name);
    let raw = match location.map(normalize_single_line).filter(|l| !l.is_empty()) {
        Some(loc) => {
            let loc_path = strip_location_line_col(&loc);
            if clean_name.is_empty()
                || clean_name == loc
                || path_suffix_matches(loc_path, &clean_name)
                || path_suffix_matches(&clean_name, loc_path)
            {
                loc
            } else {
                format!("{loc}: {clean_name}")
            }
        }
        None => clean_name,
    };
    truncate_utf8_with_ellipsis(&raw, MAX_NODE_TEST_FAILURE_ENTRY_BYTES)
}

fn extract_spec_summary_failures(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_section = false;
    let mut pending_loc: Option<String> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if !in_section {
            in_section = trimmed.eq_ignore_ascii_case("✖ failing tests:");
            continue;
        }
        if line.starts_with([' ', '\t']) {
            continue;
        }
        if let Some(loc) = trimmed.strip_prefix("test at ") {
            let loc = loc.trim();
            pending_loc = (!loc.is_empty()).then(|| loc.to_string());
        } else if trimmed.starts_with("✖ ") {
            let loc = pending_loc.take();
            if let Some(name) = parse_spec_failure_line(trimmed) {
                let entry = format_failure_entry(loc.as_deref(), &name);
                if !entry.is_empty() {
                    out.push(entry);
                }
            }
        }
    }
    out
}

fn parse_tap_not_ok_line(trimmed: &str) -> Option<String> {
    let after = trimmed.strip_prefix("not ok")?;
    if !after.is_empty() && !after.starts_with(char::is_whitespace) {
        return None;
    }
    let mut rest = after.trim_start();
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 && rest[digits..].chars().next().is_none_or(char::is_whitespace) {
        rest = rest[digits..].trim_start();
    }
    if let Some(stripped) = rest.strip_prefix('-') {
        if stripped.is_empty() || stripped.starts_with(char::is_whitespace) {
            rest = stripped.trim_start();
        }
    }
    if rest.is_empty() || has_unescaped_skip_or_todo_directive(rest) {
        return None;
    }
    let name = normalize_single_line(&rest.replace("\\#", "#"));
    (!name.is_empty()).then_some(name)
}

fn extract_tap_failures(text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim_start();
        let Some(name) = parse_tap_not_ok_line(trimmed) else {
            i += 1;
            continue;
        };
        let indent = line.len() - trimmed.len();
        let mut is_subtests_failed = false;
        let mut location: Option<String> = None;
        if let Some(yaml_open) = lines.get(i + 1).filter(|l| l.trim() == "---") {
            let yaml_indent = yaml_open.len() - yaml_open.trim_start().len();
            let mut j = i + 2;
            while j < lines.len() {
                let yline = lines[j];
                let ytrimmed = yline.trim();
                if ytrimmed == "..." {
                    j += 1;
                    break;
                }
                let yindent = yline.len() - yline.trim_start().len();
                if !ytrimmed.is_empty()
                    && (yindent < yaml_indent || (yaml_indent > indent && yindent <= indent))
                {
                    break;
                }
                if let Some(val) = ytrimmed.strip_prefix("failureType:") {
                    is_subtests_failed |=
                        val.trim().trim_matches(['\'', '"']) == "subtestsFailed";
                } else if let Some(val) = ytrimmed.strip_prefix("location:") {
                    let v = val.trim().trim_matches(['\'', '"']);
                    if !v.is_empty() {
                        location = Some(v.to_string());
                    }
                }
                j += 1;
            }
            i = j;
        } else {
            i += 1;
        }
        if !is_subtests_failed {
            let entry = format_failure_entry(location.as_deref(), &name);
            if !entry.is_empty() {
                out.push(entry);
            }
        }
    }
    out
}

fn extract_streaming_spec_failures(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut suite_stack: Vec<(usize, String, bool)> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() {
            continue;
        }
        let indent = line.len() - trimmed.len();
        if let Some(suite_raw) = trimmed.strip_prefix("▶ ") {
            while suite_stack.last().is_some_and(|(ind, _, _)| *ind >= indent) {
                suite_stack.pop();
            }
            let suite = normalize_single_line(suite_raw);
            if !suite.is_empty() {
                suite_stack.push((indent, suite, false));
            }
            continue;
        }
        let Some(name) = parse_spec_failure_line(trimmed) else {
            continue;
        };
        while suite_stack.last().is_some_and(|(ind, _, _)| *ind > indent) {
            suite_stack.pop();
        }
        if suite_stack
            .last()
            .is_some_and(|(ind, sname, had_child)| *ind == indent && *sname == name && *had_child)
        {
            suite_stack.pop();
            continue;
        }
        if suite_stack.last().is_some_and(|(ind, _, _)| *ind == indent) {
            suite_stack.pop();
        }
        for (_, _, had_child) in &mut suite_stack {
            *had_child = true;
        }
        let entry = format_failure_entry(None, &name);
        if !entry.is_empty() {
            out.push(entry);
        }
    }
    out
}

fn extract_node_test_failures_from_text(text: &str) -> Vec<String> {
    let clean = strip_ansi_and_controls(text);
    for extracted in [
        extract_spec_summary_failures(&clean),
        extract_tap_failures(&clean),
        extract_streaming_spec_failures(&clean),
    ] {
        if !extracted.is_empty() {
            return extracted;
        }
    }
    Vec::new()
}

/// Formats failing `node --test` output by prepending a compact, bounded, deduplicated summary
/// of failing test entries before the existing `2048`-byte [`format_output_tail`].
///
/// Falls back directly to [`format_output_tail`] with no header when zero failure markers match.
pub fn format_node_test_failure_detail(stdout: &[u8], stderr: &[u8]) -> String {
    let tail = format_output_tail(stdout, stderr, 2048);
    let mut seen = BTreeSet::new();
    let mut entries = Vec::new();
    for raw in [stdout, stderr] {
        if !raw.is_empty() {
            let text = String::from_utf8_lossy(raw);
            for entry in extract_node_test_failures_from_text(&text) {
                if seen.insert(entry.clone()) {
                    entries.push(entry);
                }
            }
        }
    }
    if entries.is_empty() {
        return tail;
    }

    let total = entries.len();
    let prefix = format!("failing tests ({total}): ");
    let mut body = String::new();
    let mut included = 0usize;
    for (idx, entry) in entries.iter().take(MAX_NODE_TEST_FAILURE_SUMMARY_ITEMS).enumerate() {
        let sep = if included == 0 { "" } else { "; " };
        let rem_after = total.saturating_sub(idx + 1);
        let suffix_len = if rem_after > 0 { format!(" (+{rem_after} more)").len() } else { 0 };
        if prefix.len() + body.len() + sep.len() + entry.len() + suffix_len
            <= MAX_NODE_TEST_FAILURE_SUMMARY_BYTES
        {
            body.push_str(sep);
            body.push_str(entry);
            included += 1;
        } else {
            if included == 0 {
                let avail = MAX_NODE_TEST_FAILURE_SUMMARY_BYTES
                    .saturating_sub(prefix.len().saturating_add(suffix_len));
                body.push_str(&truncate_utf8_with_ellipsis(entry, avail));
                included = 1;
            }
            break;
        }
    }

    let remaining = total.saturating_sub(included);
    let mut summary = format!("{prefix}{body}");
    if remaining > 0 {
        summary.push_str(&format!(" (+{remaining} more)"));
    }
    if tail.is_empty() { summary } else { format!("{summary}\n{tail}") }
}

fn matches_ui_module(rel: &str, base: &str, stems: &[&str]) -> bool {
    let Some(rest) = rel.strip_prefix(base) else {
        return false;
    };
    let tail = rest.strip_prefix("dist/").unwrap_or(rest);
    stems.iter().any(|stem| tail.starts_with(stem))
}

/// Maps changed repository-relative UI paths to targeted `[INV-*]` tags in
/// `clients/web/tests/invariants_cdp.test.ts`.
pub fn select_ui_cdp_invariant_tags(changed_files: &[RepoChangedFile]) -> Vec<&'static str> {
    let mut tags: Vec<&'static str> = Vec::new();
    let mut add = |items: &[&'static str]| {
        for &t in items {
            if !tags.contains(&t) {
                tags.push(t);
            }
        }
    };
    for cf in changed_files {
        let rel = cf.path.as_str();
        if rel == UI_INVARIANTS_CDP_TEST_REL {
            add(&["INV-SCROLL-01", "INV-FOCUS-02", "INV-COMPOSER-03", "INV-FEED-04", "INV-LAYOUT-05"]);
        } else if rel.starts_with("clients/web/theme/")
            || matches!(rel, "clients/web/dist/boot.css" | "clients/web/dist/theme.css")
        {
            add(&["INV-SCROLL-01", "INV-LAYOUT-05"]);
        } else if matches_ui_module(rel, "clients/web/core/", &["gesture"]) {
            add(&["INV-SCROLL-01"]);
        } else if matches_ui_module(rel, "clients/web/core/", &["focus"])
            || matches_ui_module(
                rel,
                "clients/web/components/",
                &["nav_stack", "dialog", "drawer", "popover", "menu", "sheet", "select"],
            )
        {
            add(&["INV-FOCUS-02"]);
        } else if matches_ui_module(rel, "clients/web/components/", &["scroll", "feed"]) {
            add(&["INV-SCROLL-01", "INV-FEED-04"]);
        } else if matches_ui_module(rel, "clients/web/components/", &["shell", "pane"]) {
            add(&["INV-SCROLL-01", "INV-LAYOUT-05"]);
        } else if matches_ui_module(rel, "clients/web/components/", &["omnibox", "composer"])
            || matches_ui_module(rel, "packages/workbench/ui/", &["omnibox"])
        {
            add(&["INV-COMPOSER-03", "INV-FOCUS-02"]);
        } else if matches_ui_module(rel, "clients/web/components/", &["message", "chip", "markdown"]) {
            add(&["INV-FEED-04", "INV-LAYOUT-05"]);
        } else if matches_ui_module(
            rel,
            "packages/workbench/ui/",
            &["shell", "topbar", "bottombar", "boot", "index"],
        ) {
            add(&["INV-SCROLL-01", "INV-FOCUS-02", "INV-LAYOUT-05"]);
        } else if matches_ui_module(rel, "packages/swarm/ui/", &["feed", "thread"]) {
            add(&["INV-SCROLL-01", "INV-FOCUS-02", "INV-FEED-04", "INV-LAYOUT-05"]);
        } else if matches_ui_module(rel, "packages/swarm/ui/", &["bus", "channel_crud", "channels"])
        {
            add(&["INV-FOCUS-02"]);
        } else if matches_ui_module(
            rel,
            "packages/swarm/ui/",
            &["graph", "tokens", "message_body", "message_status", "reactions"],
        ) {
            add(&["INV-FEED-04", "INV-LAYOUT-05"]);
        }
    }
    tags
}

/// Returns the `--test-name-pattern` alternation for `clients/web/tests/invariants_cdp.test.ts`, if any.
pub fn select_ui_cdp_invariant_pattern(changed_files: &[RepoChangedFile]) -> Option<String> {
    let tags = select_ui_cdp_invariant_tags(changed_files);
    (!tags.is_empty()).then(|| tags.join("|"))
}

fn select_tsconfigs(
    repo_root: &Path,
    changed_files: &[RepoChangedFile],
    plugin_roots: &[&str],
) -> Vec<PathBuf> {
    let mut out = BTreeSet::new();
    let root_cfg = repo_root.join("tsconfig.json");
    if root_cfg.is_file() {
        out.insert(root_cfg);
    }
    let touches_core_ui = changed_files.iter().any(|cf| cf.path.starts_with("clients/web/"));
    if touches_core_ui {
        let theme_cfg = repo_root.join("clients/web/theme/tsconfig.json");
        if theme_cfg.is_file() {
            out.insert(theme_cfg);
        }
        let sw_cfg = repo_root.join("clients/web/core/tsconfig.sw.json");
        if sw_cfg.is_file() && repo_root.join("clients/web/core/sw.ts").is_file() {
            out.insert(sw_cfg);
        }
        let gallery_cfg = repo_root.join("clients/web/gallery/tsconfig.json");
        if gallery_cfg.is_file() {
            out.insert(gallery_cfg);
        }
        let agent_cfg = repo_root.join("agent/ui/tsconfig.json");
        if agent_cfg.is_file() {
            out.insert(agent_cfg);
        }
        for prefix in plugin_roots {
            let Ok(entries) = fs::read_dir(repo_root.join(prefix)) else {
                continue;
            };
            for entry in entries.filter_map(Result::ok) {
                let cfg = entry.path().join("ui/tsconfig.json");
                if cfg.is_file() {
                    out.insert(cfg);
                }
            }
        }
    } else {
        for cf in changed_files {
            if cf.path.starts_with("agent/ui/") {
                let cfg = repo_root.join("agent/ui/tsconfig.json");
                if cfg.is_file() {
                    out.insert(cfg);
                }
                continue;
            }
            for prefix in plugin_roots {
                let Some(after) = cf.path.strip_prefix(prefix).and_then(|s| s.strip_prefix('/'))
                else {
                    continue;
                };
                let Some((plugin, rest)) = after.split_once('/') else {
                    continue;
                };
                if is_safe_plugin_name(plugin) && rest.starts_with("ui/") {
                    let cfg = repo_root.join(prefix).join(plugin).join("ui/tsconfig.json");
                    if cfg.is_file() {
                        out.insert(cfg);
                    }
                }
            }
        }
    }
    out.into_iter().collect()
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    true
}

fn find_in_path(name: &str) -> Vec<PathBuf> {
    let Some(paths) = std::env::var_os("PATH") else {
        return Vec::new();
    };
    std::env::split_paths(&paths)
        .filter(|d| !d.as_os_str().is_empty())
        .map(|d| d.join(name))
        .filter(|p| is_executable_file(p))
        .collect()
}

fn home_dir_from_env() -> Option<PathBuf> {
    std::env::var_os("HOME").filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn node_candidates(explicit: Option<&Path>, env_val: Option<&OsStr>) -> Vec<PathBuf> {
    let mut cands = Vec::new();
    if let Some(p) = explicit {
        cands.push(p.to_path_buf());
    }
    if let Some(v) = env_val.filter(|s| !s.is_empty()) {
        cands.push(PathBuf::from(v));
    }
    cands.extend(find_in_path("node"));
    if let Some(home) = home_dir_from_env() {
        cands.push(home.join(".linuxbrew/bin/node"));
        if let Ok(entries) = fs::read_dir(home.join(".linuxbrew/Cellar/node")) {
            let mut vers: Vec<PathBuf> =
                entries.filter_map(Result::ok).map(|e| e.path().join("bin/node")).collect();
            vers.sort();
            vers.reverse();
            cands.extend(vers);
        }
    }
    cands
}

pub(crate) fn resolve_node_bin(explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        if is_executable_file(p) {
            return Ok(p.to_path_buf());
        }
        return Err(format!("configured node binary is not executable: {}", p.display()));
    }
    let env_val = std::env::var_os("NODE_BIN");
    node_candidates(None, env_val.as_deref())
        .into_iter()
        .find(|p| is_executable_file(p))
        .ok_or_else(|| "missing Node.js runtime (set NODE_BIN or add node to PATH)".to_string())
}

pub(crate) fn node_supports_strip_types_and_test(node: &Path) -> bool {
    if !is_executable_file(node) {
        return false;
    }
    let mut ver = Command::new(node);
    ver.args(["-e", "process.exit(Number(process.versions.node.split('.')[0]) >= 22 ? 0 : 1)"]);
    if !run_bounded_output(ver, "node version probe", NODE_PROBE_TIMEOUT, 4096)
        .is_ok_and(|o| o.status.success())
    {
        return false;
    }
    let mut probe = Command::new(node);
    probe.args(["--experimental-strip-types", "--no-warnings", "--test", "/dev/null"]);
    run_bounded_output(probe, "node --test probe", NODE_PROBE_TIMEOUT, 4096)
        .is_ok_and(|o| o.status.success())
}

fn resolve_test_node_bin(
    explicit: Option<&Path>,
    fallback_node: &Path,
) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        if is_executable_file(p) {
            return Ok(p.to_path_buf());
        }
        return Err(format!("configured test node binary is not executable: {}", p.display()));
    }
    let env_val = std::env::var_os("NODE_BIN");
    let mut seen = BTreeSet::new();
    for cand in node_candidates(Some(fallback_node), env_val.as_deref()) {
        if seen.insert(cand.clone()) && node_supports_strip_types_and_test(&cand) {
            return Ok(cand);
        }
    }
    Err("no working `node` >= 22 supporting `--experimental-strip-types --test` found".to_string())
}

fn resolve_tsc_bin(explicit: Option<&Path>, repo_root: &Path) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
        return Err(format!("configured tsc binary not found: {}", p.display()));
    }
    if let Some(v) = std::env::var_os("TSC_BIN").filter(|s| !s.is_empty()) {
        let p = PathBuf::from(v);
        if p.is_file() {
            return Ok(p);
        }
        return Err(format!("TSC_BIN not found: {}", p.display()));
    }
    let local = repo_root.join("node_modules/.bin/tsc");
    if local.is_file() {
        return Ok(local);
    }
    find_in_path("tsc")
        .into_iter()
        .next()
        .ok_or_else(|| "missing TypeScript compiler (set TSC_BIN or add tsc to PATH)".to_string())
}

fn is_node_script(path: &Path) -> bool {
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e, "js" | "mjs" | "cjs"))
    {
        return true;
    }
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut head = [0u8; 64];
    let Ok(n) = f.read(&mut head) else {
        return false;
    };
    let first_line = String::from_utf8_lossy(&head[..n]);
    let line = first_line.lines().next().unwrap_or("");
    line.starts_with("#!") && line.contains("node")
}

/// Resolves a warm `imp` binary for the isolated ephemeral UI server.
pub fn resolve_oss_imp_bin(explicit: Option<&Path>, repo_root: &Path) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        if is_executable_file(p) {
            return Ok(p.to_path_buf());
        }
        return Err(format!("--imp-bin is not executable: {}", p.display()));
    }
    let mut cands = Vec::new();
    if let Some(v) = std::env::var_os("IMP_BIN").filter(|s| !s.is_empty()) {
        cands.push(PathBuf::from(v));
    }
    if let Ok(exe) = std::env::current_exe() {
        if exe.file_name().and_then(|n| n.to_str()) == Some("imp") {
            cands.push(exe);
        }
    }
    cands.push(repo_root.join("target/release/imp"));
    cands.push(repo_root.join("target/debug/imp"));
    if let Some(home) = home_dir_from_env() {
        cands.push(home.join(".cargo/bin/imp"));
    }
    cands.extend(find_in_path("imp"));
    cands
        .into_iter()
        .find(|p| is_executable_file(p))
        .ok_or_else(|| "no executable `imp` binary found (pass --imp-bin or set IMP_BIN)".into())
}

fn default_out_dir() -> Result<PathBuf, String> {
    let base = std::env::var_os("SWARM_TMP_ROOT")
        .or_else(|| std::env::var_os("TEST_TMPDIR"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    let seq = OUT_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = base.join(format!("imp-ui-fast-{}-{seq}", std::process::id()));
    fs::create_dir_all(&dir).map_err(|e| format!("failed creating {}: {e}", dir.display()))?;
    Ok(dir)
}

fn run_build_ui_script(
    node_bin: &Path,
    tsc_bin: &Path,
    script: &Path,
    repo_root: &Path,
    check_only: bool,
    timeout: Duration,
) -> Result<BuildUiJson, String> {
    if !script.is_file() {
        return Err(format!("build script missing at {}", script.display()));
    }
    let mut cmd = Command::new(node_bin);
    cmd.arg(script).arg("--root").arg(repo_root).arg("--no-check").arg("--json");
    if check_only {
        cmd.arg("--check");
    }
    cmd.env("NODE_BIN", node_bin).env("TSC_BIN", tsc_bin).current_dir(repo_root);
    let label = if check_only { "build_ui.mjs --check" } else { "build_ui.mjs" };
    let out = run_bounded_output(cmd, label, timeout, MAX_TOOL_STDOUT_BYTES)?;
    if !out.status.success() {
        let tail = format_output_tail(&out.stdout, &out.stderr, 2048);
        return Err(if tail.is_empty() {
            format!("{label} failed with {}", out.status)
        } else {
            format!("{label} failed ({}): {tail}", out.status)
        });
    }
    let stdout_str =
        std::str::from_utf8(&out.stdout).map_err(|e| format!("{label} non-UTF-8 stdout: {e}"))?;
    let json_line = stdout_str
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| l.starts_with('{'))
        .ok_or_else(|| format!("{label} did not emit a JSON receipt"))?;
    let parsed: BuildUiJson =
        serde_json::from_str(json_line).map_err(|e| format!("{label} invalid JSON: {e}"))?;
    if !parsed.ok {
        return Err(format!("{label} reported ok=false"));
    }
    if parsed.dist_sha256.len() != 64
        || !parsed.dist_sha256.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(format!("{label} returned invalid dist_sha256 '{}'", parsed.dist_sha256));
    }
    Ok(parsed)
}

/// Strips all inherited `IMP_*` variables so parent store sockets/tokens, worker identity, config
/// overrides, and shared dev-server coordinates cannot leak into the isolated ephemeral UI server.
fn should_strip_ephemeral_env(key: &str) -> bool {
    key.starts_with("IMP_")
}

/// Returns `true` when an `extra_server_env` key is reserved by `ui-fast` test lanes or matches a
/// scrubbed secret/database variable that must never be forwarded into test child processes.
fn is_blocked_test_lane_extra_env(key: &str) -> bool {
    let upper = key.trim().to_ascii_uppercase();
    upper.is_empty()
        || matches!(
            upper.as_str(),
            "IMP_BIN"
                | "IMP_CHROME_BIN"
                | "IMP_REQUIRE_CDP"
                | "PYTHONDONTWRITEBYTECODE"
                | "DATABASE_URL"
                | "PGPASSWORD"
                | "PGPASSFILE"
        )
        || upper.starts_with("IMP_POSTGRES_")
        || crate::child::should_scrub_env_var(key)
}

/// Applies non-clobbering, scrubbed `extra_server_env` followed by the lane-owned `IMP_BIN`,
/// `PYTHONDONTWRITEBYTECODE`, optional `IMP_REQUIRE_CDP`, and optional `IMP_CHROME_BIN`.
fn apply_ui_fast_test_lane_env(
    cmd: &mut Command,
    imp_bin: &Path,
    chrome_bin: Option<&Path>,
    extra_server_env: &[(String, String)],
    require_cdp: bool,
) {
    for (k, v) in extra_server_env {
        if !is_blocked_test_lane_extra_env(k) {
            cmd.env(k, v);
        }
    }
    cmd.env("IMP_BIN", imp_bin).env("PYTHONDONTWRITEBYTECODE", "1");
    if require_cdp {
        cmd.env("IMP_REQUIRE_CDP", "1");
    }
    if let Some(ch) = chrome_bin {
        cmd.env("IMP_CHROME_BIN", ch);
    }
}

fn create_short_tempdir() -> Result<TempDir, String> {
    let primary = tempfile::Builder::new()
        .prefix("imp-uifast-")
        .tempdir()
        .map_err(|e| format!("failed creating ephemeral tempdir: {e}"))?;
    let primary_canon =
        fs::canonicalize(primary.path()).unwrap_or_else(|_| primary.path().to_path_buf());
    if primary_canon.join("store/store.db.sock").as_os_str().len() <= MAX_DIRECT_STORE_SOCKET_BYTES
    {
        return Ok(primary);
    }
    let slash_tmp = Path::new("/tmp");
    if slash_tmp.is_dir() {
        if let Ok(short) = tempfile::Builder::new().prefix("imp-uif-").tempdir_in(slash_tmp) {
            let short_canon =
                fs::canonicalize(short.path()).unwrap_or_else(|_| short.path().to_path_buf());
            if short_canon.join("store/store.db.sock").as_os_str().len()
                < primary_canon.join("store/store.db.sock").as_os_str().len()
            {
                return Ok(short);
            }
        }
    }
    Ok(primary)
}

fn toml_basic_string(path: &Path) -> Result<String, String> {
    let s = path
        .to_str()
        .ok_or_else(|| format!("non-UTF-8 path in ephemeral UI config: {}", path.display()))?;
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    Ok(out)
}

fn render_ephemeral_config(store_path: &Path, repo_root: &Path) -> Result<String, String> {
    let store_lit = toml_basic_string(store_path)?;
    let mut cfg = format!("[store]\nbackend = \"sqlite\"\npath = {store_lit}\npoll_ms = 50\n\n");
    let mut dirs = BTreeSet::new();
    let agent_dir = repo_root.join(crate::ui_assets::AGENT_PLUGIN_DIR);
    if agent_dir.is_dir() && agent_dir.join("plugin.toml").is_file() {
        dirs.insert(fs::canonicalize(&agent_dir).unwrap_or(agent_dir));
    }
    if let Ok(entries) = fs::read_dir(repo_root.join("packages")) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() && p.join("plugin.toml").is_file() {
                dirs.insert(fs::canonicalize(&p).unwrap_or(p));
            }
        }
    }
    if !dirs.is_empty() {
        cfg.push_str("[plugins]\npaths = [\n");
        for dir in &dirs {
            cfg.push_str("    ");
            cfg.push_str(&toml_basic_string(dir)?);
            cfg.push_str(",\n");
        }
        cfg.push_str("]\n\n");
    }
    cfg.push_str(
        "[ui]\n\
         enabled = true\n\
         bind = \"127.0.0.1\"\n\
         port = 0\n\
         allow_unauthenticated = true\n\
         hot_reload = false\n\
         developer_mode = true\n\
         poll_ms = 200\n\
         stale_after_secs = 120\n",
    );
    let ui_dir = repo_root.join("clients/web");
    if ui_dir.is_dir() {
        cfg.push_str("frontend_dir = ");
        cfg.push_str(&toml_basic_string(&fs::canonicalize(&ui_dir).unwrap_or(ui_dir))?);
        cfg.push('\n');
    }
    cfg.push_str(
        "\n[upgrade]\n\
         enabled = false\n\
         poll_secs = 0\n\n\
         [plugins.feedback]\n\
         enabled = false\n",
    );
    Ok(cfg)
}

#[derive(Debug, Deserialize)]
struct UiDiscoveryFile {
    #[serde(default)]
    pid: Option<u32>,
    #[serde(default)]
    port: u16,
    #[serde(default)]
    store_socket: Option<String>,
}

fn read_ui_discovery(path: &Path, expected_pid: u32) -> Option<(u16, Option<PathBuf>)> {
    let raw = fs::read_to_string(path).ok()?;
    let parsed: UiDiscoveryFile = serde_json::from_str(&raw).ok()?;
    if parsed.port == 0 {
        return None;
    }
    if parsed.pid.is_some_and(|pid| pid != 0 && pid != expected_pid) {
        return None;
    }
    let sock = parsed
        .store_socket
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    Some((parsed.port, sock))
}

fn parse_listening_port_from_log(log_path: &Path) -> Option<u16> {
    let raw = fs::read_to_string(log_path).ok()?;
    for line in raw.lines() {
        let Some((_, after)) = line.split_once(LISTENING_LOG_MARKER) else {
            continue;
        };
        let token = after.split_whitespace().next()?.trim_end_matches('/');
        let port_str = token.rsplit_once(':')?.1;
        if let Ok(port) = port_str.parse::<u16>() {
            if port > 0 {
                return Some(port);
            }
        }
    }
    None
}

fn read_log_suffix(log_path: &Path) -> String {
    let Ok(bytes) = fs::read(log_path) else {
        return String::new();
    };
    let tail = format_output_tail(&bytes, &[], 2048);
    if tail.is_empty() { String::new() } else { format!("; server log tail:\n{tail}") }
}

fn build_child_path_env(bin: &Path) -> Option<OsString> {
    let mut entries = Vec::new();
    if let Some(parent) = bin.parent().filter(|p| !p.as_os_str().is_empty()) {
        entries.push(parent.to_path_buf());
    }
    if let Some(cur) = std::env::var_os("PATH") {
        entries.extend(std::env::split_paths(&cur));
    }
    std::env::join_paths(entries).ok()
}

pub(crate) struct EphemeralUiGuard {
    group: Option<ChildProcessGroup>,
    pid: u32,
    pub(crate) port: u16,
    pub(crate) base_url: String,
    root_dir: PathBuf,
    store_path: PathBuf,
    store_socket: Option<PathBuf>,
    log_path: PathBuf,
    _temp_dir: TempDir,
}

impl EphemeralUiGuard {
    pub(crate) async fn spawn(
        imp_bin: &Path,
        repo_root: &Path,
        extra_env: &[(String, String)],
        deadline: Instant,
    ) -> Result<Self, String> {
        let temp_dir = create_short_tempdir()?;
        let root_dir =
            fs::canonicalize(temp_dir.path()).unwrap_or_else(|_| temp_dir.path().to_path_buf());
        let home_dir = root_dir.join("home");
        let xdg_config = root_dir.join("config");
        let xdg_state = root_dir.join("state");
        let xdg_data = root_dir.join("data");
        let xdg_cache = root_dir.join("cache");
        let cfg_dir = xdg_config.join("impromptu");
        let state_dir = xdg_state.join("impromptu");
        let store_dir = root_dir.join("store");
        for dir in [&home_dir, &cfg_dir, &state_dir, &xdg_data, &xdg_cache, &store_dir] {
            fs::create_dir_all(dir)
                .map_err(|e| format!("failed creating {}: {e}", dir.display()))?;
        }
        let store_path = store_dir.join("store.db");
        let config_path = cfg_dir.join("config.toml");
        let log_path = root_dir.join("ui.log");
        fs::write(&config_path, render_ephemeral_config(&store_path, repo_root)?)
            .map_err(|e| format!("failed writing {}: {e}", config_path.display()))?;

        let log_out = File::create(&log_path)
            .map_err(|e| format!("failed creating {}: {e}", log_path.display()))?;
        let log_err =
            log_out.try_clone().map_err(|e| format!("failed cloning log fd: {e}"))?;

        let mut cmd = Command::new(imp_bin);
        cmd.current_dir(&root_dir);
        crate::scrub_flywheel_child_env(&mut cmd);
        for (key, _) in std::env::vars_os() {
            if key.to_str().is_some_and(should_strip_ephemeral_env) {
                cmd.env_remove(&key);
            }
        }
        cmd.env("HOME", &home_dir)
            .env("XDG_CONFIG_HOME", &xdg_config)
            .env("XDG_STATE_HOME", &xdg_state)
            .env("XDG_DATA_HOME", &xdg_data)
            .env("XDG_CACHE_HOME", &xdg_cache)
            .env("IMP_DIE_WITH_PARENT", "1")
            .env(UI_ASSETS_ROOT_ENV, repo_root);
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        if let Some(path_env) = build_child_path_env(imp_bin) {
            cmd.env("PATH", path_env);
        }
        cmd.args(["ui", "--bind", "127.0.0.1", "--port", "0", "--no-auth", "--no-hot-reload"])
            .arg("--config")
            .arg(&config_path)
            .arg("--state")
            .arg(&store_path)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_out))
            .stderr(Stdio::from(log_err));

        let group = ChildProcessGroup::spawn(cmd, true).map_err(|e| {
            format!("failed spawning ephemeral UI server ({}): {e}", imp_bin.display())
        })?;
        let pid = group.id();
        let mut guard = Self {
            group: Some(group),
            pid,
            port: 0,
            base_url: String::new(),
            root_dir,
            store_path,
            store_socket: None,
            log_path,
            _temp_dir: temp_dir,
        };

        let disc_path = PathBuf::from(format!("{}.ui.json", guard.store_path.display()));
        let (port, store_socket) = loop {
            if let Some(ref mut g) = guard.group {
                if let Some(status) = g
                    .try_wait()
                    .map_err(|e| format!("failed polling ephemeral UI server: {e}"))?
                {
                    g.disarm();
                    return Err(format!(
                        "ephemeral UI server (pid {pid}) exited early with {status}{}",
                        read_log_suffix(&guard.log_path)
                    ));
                }
            }
            if let Some(found) = read_ui_discovery(&disc_path, pid) {
                break found;
            }
            if let Some(log_port) = parse_listening_port_from_log(&guard.log_path) {
                break (log_port, None);
            }
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err(format!(
                    "timed out waiting for ephemeral UI server port{}",
                    read_log_suffix(&guard.log_path)
                ));
            }
            tokio::time::sleep(rem.min(DISCOVERY_POLL_INTERVAL)).await;
        };

        guard.port = port;
        guard.store_socket = store_socket;
        guard.base_url = format!("http://127.0.0.1:{port}");
        guard.wait_readyz(deadline).await?;
        Ok(guard)
    }

    async fn wait_readyz(&mut self, deadline: Instant) -> Result<(), String> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .map_err(|e| format!("failed creating HTTP client: {e}"))?;
        let url = format!("{}/readyz", self.base_url);
        loop {
            if let Some(ref mut g) = self.group {
                if let Ok(Some(status)) = g.try_wait() {
                    g.disarm();
                    return Err(format!(
                        "ephemeral UI server exited before /readyz with {status}{}",
                        read_log_suffix(&self.log_path)
                    ));
                }
            }
            let last_err = match client.get(&url).send().await {
                Ok(resp) if resp.status().is_success() => return Ok(()),
                Ok(resp) => format!("HTTP {}", resp.status().as_u16()),
                Err(e) => e.to_string(),
            };
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err(format!(
                    "timed out waiting for {url} ({last_err}){}",
                    read_log_suffix(&self.log_path)
                ));
            }
            tokio::time::sleep(rem.min(READYZ_POLL_INTERVAL)).await;
        }
    }

    fn reap_sidecar_store_daemons(&self) {
        let mut sockets = BTreeSet::new();
        if let Some(ref sock) = self.store_socket {
            sockets.insert(sock.clone());
        }
        let disc_path = PathBuf::from(format!("{}.ui.json", self.store_path.display()));
        if let Some((_, Some(sock))) = read_ui_discovery(&disc_path, self.pid) {
            sockets.insert(sock);
        }
        sockets.insert(PathBuf::from(format!("{}.sock", self.store_path.display())));
        let self_pid = std::process::id();
        for sock in sockets {
            let pid_path = PathBuf::from(format!("{}.pid", sock.display()));
            if let Ok(raw) = fs::read_to_string(&pid_path) {
                if let Ok(pid) = raw.trim().parse::<u32>() {
                    if pid > 1 && pid != self.pid && pid != self_pid {
                        terminate_verified_sidecar(pid, &sock);
                    }
                }
            }
            if !sock.starts_with(&self.root_dir) {
                for suffix in ["", ".pid", ".lock", ".token"] {
                    let _ = fs::remove_file(format!("{}{suffix}", sock.display()));
                }
            }
        }
    }

    pub(crate) async fn shutdown(mut self) {
        if let Some(mut group) = self.group.take() {
            if matches!(group.try_wait(), Ok(None)) {
                group.signal_term();
                let deadline = Instant::now() + ASYNC_TERM_GRACE;
                while Instant::now() < deadline {
                    if !matches!(group.try_wait(), Ok(None)) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
            group.kill_group();
            let _ = group.wait();
            group.disarm();
        }
        self.reap_sidecar_store_daemons();
    }
}

impl Drop for EphemeralUiGuard {
    fn drop(&mut self) {
        let Some(mut group) = self.group.take() else {
            return;
        };
        if matches!(group.try_wait(), Ok(None)) {
            group.signal_term();
            let deadline = Instant::now() + DROP_TERM_GRACE;
            while Instant::now() < deadline {
                if !matches!(group.try_wait(), Ok(None)) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        group.kill_group();
        let _ = group.wait();
        group.disarm();
        self.reap_sidecar_store_daemons();
    }
}

#[cfg(target_os = "linux")]
fn terminate_verified_sidecar(pid: u32, socket_path: &Path) {
    use nix::sys::signal::{kill, Signal};
    use nix::unistd::Pid;
    use std::os::unix::ffi::OsStrExt;

    let needle = socket_path.as_os_str().as_bytes();
    let Ok(cmdline) = fs::read(format!("/proc/{pid}/cmdline")) else {
        return;
    };
    if needle.is_empty() || !cmdline.windows(needle.len()).any(|w| w == needle) {
        return;
    }
    let Ok(raw_pid) = i32::try_from(pid) else {
        return;
    };
    let npid = Pid::from_raw(raw_pid);
    if kill(npid, Signal::SIGTERM).is_err() {
        return;
    }
    let deadline = Instant::now() + DROP_TERM_GRACE;
    while Instant::now() < deadline {
        if kill(npid, None).is_err() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = kill(npid, Signal::SIGKILL);
}

#[cfg(not(target_os = "linux"))]
fn terminate_verified_sidecar(_pid: u32, _socket_path: &Path) {}

fn validate_pure_ui_diff(
    repo_root: &Path,
    changed_files: &[RepoChangedFile],
    summary: &DiffStatSummary,
    plugin_roots: &[&str],
) -> Result<(), String> {
    if changed_files.is_empty() {
        return Err("ui-fast requires a non-empty pure UI-asset diff (0 changed files)".into());
    }
    if summary.orphan_dist_only {
        return Err(
            "ui-fast rejects orphan dist/-only diffs (0 changed hand-authored non-test UI source lines)"
                .into(),
        );
    }
    match classify_ui_only_diff_with_plugin_roots(repo_root, changed_files, true, plugin_roots) {
        UiDiffClassification::Ready { .. } | UiDiffClassification::NeedsFrontendBuild { .. } => {
            Ok(())
        }
        UiDiffClassification::RequiresBinaryBuild { reason } => {
            Err(format!("ui-fast requires a pure UI-asset diff: {reason}"))
        }
    }
}

fn remaining_budget(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(100))
}

async fn run_typecheck_lane(
    node_bin: PathBuf,
    tsc_bin: PathBuf,
    repo_root: PathBuf,
    tsconfigs: Vec<PathBuf>,
    deadline: Instant,
) -> UiFastStageReceipt {
    if tsconfigs.is_empty() {
        return UiFastStageReceipt::skipped("no tsconfig.json found");
    }
    let t0 = Instant::now();
    let use_node = is_node_script(&tsc_bin);
    let count = tsconfigs.len();
    let mut handles = Vec::with_capacity(count);
    for cfg in tsconfigs {
        let node = node_bin.clone();
        let tsc = tsc_bin.clone();
        let root = repo_root.clone();
        let budget = remaining_budget(deadline);
        handles.push(tokio::task::spawn_blocking(move || {
            let rel = cfg.strip_prefix(&root).unwrap_or(&cfg).display().to_string();
            let mut cmd = if use_node {
                let mut c = Command::new(&node);
                c.arg(&tsc);
                c
            } else {
                Command::new(&tsc)
            };
            cmd.arg("-p").arg(&cfg).arg("--noEmit").current_dir(&root);
            let label = format!("tsc --noEmit ({rel})");
            let out = run_bounded_output(cmd, &label, budget, MAX_TOOL_STDOUT_BYTES)?;
            if !out.status.success() {
                let tail = format_output_tail(&out.stdout, &out.stderr, 2048);
                return Err(format!("{label} failed: {tail}"));
            }
            Ok::<(), String>(())
        }));
    }
    let mut errs = Vec::new();
    for h in handles {
        match h.await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => errs.push(e),
            Err(e) => errs.push(format!("typecheck task panicked: {e}")),
        }
    }
    let ms = t0.elapsed().as_millis() as u64;
    if errs.is_empty() {
        UiFastStageReceipt::passed(ms, Some(format!("{count} tsconfig(s)")))
    } else {
        UiFastStageReceipt::failed(ms, errs.join("; "))
    }
}

struct CaptureLaneParams {
    imp_bin: PathBuf,
    node_bin: PathBuf,
    capture_script: PathBuf,
    chrome_bin: Option<PathBuf>,
    repo_root: PathBuf,
    out_dir: PathBuf,
    paths: Vec<String>,
    viewports: Vec<UiViewport>,
    extra_server_env: Vec<(String, String)>,
    deadline: Instant,
}

async fn run_capture_lane(
    params: CaptureLaneParams,
) -> (UiFastStageReceipt, Option<u16>, Option<UiFastCaptureSummary>, Vec<String>) {
    let t0 = Instant::now();
    if !params.capture_script.is_file() {
        let msg = format!("CDP capture script missing at {}", params.capture_script.display());
        return (UiFastStageReceipt::failed(0, &msg), None, None, vec![msg]);
    }
    let startup_deadline =
        params.deadline.min(Instant::now() + Duration::from_secs(30));
    let server = match EphemeralUiGuard::spawn(
        &params.imp_bin,
        &params.repo_root,
        &params.extra_server_env,
        startup_deadline,
    )
    .await
    {
            Ok(s) => s,
            Err(e) => {
                let ms = t0.elapsed().as_millis() as u64;
                return (UiFastStageReceipt::failed(ms, &e), None, None, vec![e]);
            }
        };
    let port = server.port;
    let base_url = server.base_url.clone();
    let paths_arg = params.paths.join(",");
    let viewports_arg =
        params.viewports.iter().map(ToString::to_string).collect::<Vec<_>>().join(",");
    let budget = remaining_budget(params.deadline);
    if budget < Duration::from_millis(500) {
        server.shutdown().await;
        let ms = t0.elapsed().as_millis() as u64;
        let msg = "CDP capture timed out before launch".to_string();
        return (UiFastStageReceipt::failed(ms, &msg), Some(port), None, vec![msg]);
    }
    let timeout_ms = budget.as_millis().min(u128::from(u64::MAX)).to_string();

    let node = params.node_bin;
    let script = params.capture_script;
    let chrome = params.chrome_bin;
    let out_dir = params.out_dir;
    let repo_root = params.repo_root;
    let cap_res = tokio::task::spawn_blocking(move || {
        let mut cmd = Command::new(&node);
        cmd.args(["--experimental-strip-types", "--no-warnings"])
            .arg(&script)
            .args(["--url", &base_url, "--paths", &paths_arg, "--viewports", &viewports_arg])
            .arg("--out")
            .arg(&out_dir)
            .args(["--timeout-ms", &timeout_ms])
            .current_dir(&repo_root);
        if let Some(ch) = chrome {
            cmd.arg("--chrome").arg(ch);
        }
        run_bounded_output(cmd, "cdp_capture", budget, MAX_TOOL_STDOUT_BYTES)
    })
    .await;

    server.shutdown().await;
    let ms = t0.elapsed().as_millis() as u64;

    let out = match cap_res {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => return (UiFastStageReceipt::failed(ms, &e), Some(port), None, vec![e]),
        Err(e) => {
            let msg = format!("cdp_capture task panicked: {e}");
            return (UiFastStageReceipt::failed(ms, &msg), Some(port), None, vec![msg]);
        }
    };

    let stdout_str = String::from_utf8_lossy(&out.stdout);
    let parsed_summary = stdout_str
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| l.starts_with('{'))
        .and_then(|line| serde_json::from_str::<UiFastCaptureSummary>(line).ok());

    match parsed_summary {
        Some(raw_summary) => {
            let (summary, mut failures) =
                evaluate_capture_summary(raw_summary, &params.paths, &params.viewports);
            if !out.status.success() && failures.is_empty() {
                let tail = format_output_tail(&out.stdout, &out.stderr, 1024);
                failures.push(format!("cdp_capture exited with {}: {tail}", out.status));
            }
            if failures.is_empty() {
                let detail = format!("{} screenshot(s) on 127.0.0.1:{port}", summary.totals.captures);
                (UiFastStageReceipt::passed(ms, Some(detail)), Some(port), Some(summary), failures)
            } else {
                let detail = failures.join("; ");
                (UiFastStageReceipt::failed(ms, detail), Some(port), Some(summary), failures)
            }
        }
        None => {
            let tail = format_output_tail(&out.stdout, &out.stderr, 2048);
            let msg = format!("cdp_capture failed ({}): {tail}", out.status);
            (UiFastStageReceipt::failed(ms, &msg), Some(port), None, vec![msg])
        }
    }
}

/// Executes the one-shot, lock-free ephemeral `ui-fast` pipeline and returns its compact receipt.
///
/// Returns `Err` strictly for invalid inputs, non-pure-UI / orphan `dist/`-only diffs, or missing
/// required toolchains before verification starts; stage failures (build, determinism, typecheck,
/// unit/invariant tests, or CDP assertions) return `Ok(receipt)` with `receipt.passed == false`.
pub async fn run_ui_fast(cfg: UiFastConfig) -> Result<UiFastReceipt, String> {
    let t_start = Instant::now();
    let deadline = t_start + cfg.timeout.max(Duration::from_secs(1));
    if cfg.paths.is_empty() {
        return Err("ui-fast requires at least one capture path".into());
    }
    if cfg.viewports.is_empty() {
        return Err("ui-fast requires at least one viewport".into());
    }
    let repo_root = fs::canonicalize(&cfg.repo_root)
        .map_err(|e| format!("failed canonicalizing repo root {}: {e}", cfg.repo_root.display()))?;
    let plugin_roots_owned = if cfg.plugin_roots.is_empty() {
        DEFAULT_PLUGIN_ROOT_PREFIXES.iter().map(|s| (*s).to_string()).collect()
    } else {
        cfg.plugin_roots.clone()
    };
    let plugin_roots: Vec<&str> = plugin_roots_owned.iter().map(String::as_str).collect();

    let vcs_opts = VcsDiffOptions {
        vcs: cfg.vcs,
        revision: cfg.revision.clone(),
        plugin_roots: plugin_roots_owned.clone(),
        timeout: remaining_budget(deadline).min(Duration::from_secs(15)),
        vcs_bin: cfg.vcs_bin.clone(),
    };
    let mut collected = {
        let root = repo_root.clone();
        let opts = vcs_opts.clone();
        tokio::task::spawn_blocking(move || collect_vcs_diff_stat(&root, &opts))
            .await
            .map_err(|e| format!("diff-stat task panicked: {e}"))??
    };
    validate_pure_ui_diff(&repo_root, &collected.changed_files, &collected.summary, &plugin_roots)?;

    let node_bin = resolve_node_bin(cfg.node_bin.as_deref())?;
    let tsc_bin = resolve_tsc_bin(cfg.tsc_bin.as_deref(), &repo_root)?;
    let imp_bin = resolve_oss_imp_bin(cfg.imp_bin.as_deref(), &repo_root)?;
    let build_script = cfg.build_script.unwrap_or_else(|| repo_root.join(BUILD_UI_SCRIPT_REL));
    let capture_script =
        cfg.capture_script.unwrap_or_else(|| repo_root.join(CDP_CAPTURE_SCRIPT_REL));
    let out_dir = match cfg.out_dir {
        Some(d) => {
            fs::create_dir_all(&d)
                .map_err(|e| format!("failed creating {}: {e}", d.display()))?;
            d
        }
        None => default_out_dir()?,
    };

    let embedded_before = sha256_file(&repo_root.join(EMBEDDED_ASSETS_IN_REL)).ok();

    // Phase 1: fast deterministic frontend emit + manifest & post-build diff verification.
    let build_t0 = Instant::now();
    let build_res = {
        let (node, tsc, script, root) =
            (node_bin.clone(), tsc_bin.clone(), build_script.clone(), repo_root.clone());
        let budget = remaining_budget(deadline);
        tokio::task::spawn_blocking(move || {
            run_build_ui_script(&node, &tsc, &script, &root, false, budget)
        })
        .await
        .map_err(|e| format!("build task panicked: {e}"))?
    };

    let mut failures = Vec::new();
    let build_json = match build_res {
        Ok(b) => b,
        Err(e) => {
            let build_ms = build_t0.elapsed().as_millis() as u64;
            failures.push(e.clone());
            return Ok(UiFastReceipt {
                schema_version: UI_FAST_SCHEMA_VERSION,
                passed: false,
                repo_root,
                vcs: collected.vcs.as_str().to_string(),
                change_id: collected.report.change_id,
                snapshot_hash: collected.report.snapshot_hash,
                diff: collected.summary,
                files: collected.report.files.into_iter().map(|f| f.path).collect(),
                dist_sha256: None,
                assets_sha256: None,
                asset_manifest_hash: None,
                deterministic_dist: false,
                ephemeral_port: None,
                shared_stage_lock_used: false,
                out_dir,
                stages: UiFastStages {
                    build: UiFastStageReceipt::failed(build_ms, e),
                    dist_check: UiFastStageReceipt::skipped("build failed"),
                    typecheck: UiFastStageReceipt::skipped("build failed"),
                    unit_tests: UiFastStageReceipt::skipped("build failed"),
                    cdp_invariants: UiFastStageReceipt::skipped("build failed"),
                    capture: UiFastStageReceipt::skipped("build failed"),
                },
                unit_test_files: Vec::new(),
                cdp_invariant_pattern: None,
                capture: None,
                failures,
                total_elapsed_ms: t_start.elapsed().as_millis() as u64,
            });
        }
    };

    let embedded_after = sha256_file(&repo_root.join(EMBEDDED_ASSETS_IN_REL)).ok();
    let mut post_build_err: Option<String> = None;
    if embedded_before != embedded_after {
        post_build_err = Some(format!(
            "frontend build modified `{EMBEDDED_ASSETS_IN_REL}`; requires full binary rebuild"
        ));
    }
    if post_build_err.is_none() && cfg.revision.is_none() {
        let root = repo_root.clone();
        let opts = VcsDiffOptions {
            timeout: remaining_budget(deadline).min(Duration::from_secs(15)),
            ..vcs_opts
        };
        match tokio::task::spawn_blocking(move || collect_vcs_diff_stat(&root, &opts)).await {
            Ok(Ok(refreshed)) => {
                if let Err(e) = validate_pure_ui_diff(
                    &repo_root,
                    &refreshed.changed_files,
                    &refreshed.summary,
                    &plugin_roots,
                ) {
                    post_build_err = Some(format!("post-build diff ineligible: {e}"));
                }
                collected = refreshed;
            }
            Ok(Err(e)) => post_build_err = Some(format!("post-build diff-stat failed: {e}")),
            Err(e) => post_build_err = Some(format!("post-build diff-stat panicked: {e}")),
        }
    }
    if post_build_err.is_none() {
        if let Some(defect) = find_post_build_frontend_defect_with_plugin_roots(
            &repo_root,
            &collected.changed_files,
            &plugin_roots,
        ) {
            post_build_err = Some(format!("post-build frontend defect: {defect}"));
        }
    }
    let manifest_info = if post_build_err.is_none() {
        match verify_asset_manifest(&repo_root) {
            Ok(m) => Some(m),
            Err(e) => {
                post_build_err = Some(format!("asset manifest check failed: {e}"));
                None
            }
        }
    } else {
        None
    };
    let assets_sha256 = if post_build_err.is_none() {
        match compute_ui_assets_dir_sha256_with_plugin_roots(&repo_root, &plugin_roots) {
            Ok(s) => Some(s),
            Err(e) => {
                post_build_err = Some(format!("asset digest failed: {e}"));
                None
            }
        }
    } else {
        None
    };
    let build_ms = build_t0.elapsed().as_millis() as u64;
    if let Some(err) = post_build_err {
        failures.push(err.clone());
        return Ok(UiFastReceipt {
            schema_version: UI_FAST_SCHEMA_VERSION,
            passed: false,
            repo_root,
            vcs: collected.vcs.as_str().to_string(),
            change_id: collected.report.change_id,
            snapshot_hash: collected.report.snapshot_hash,
            diff: collected.summary,
            files: collected.report.files.into_iter().map(|f| f.path).collect(),
            dist_sha256: Some(build_json.dist_sha256),
            assets_sha256,
            asset_manifest_hash: manifest_info.map(|m| m.asset_manifest_hash),
            deterministic_dist: false,
            ephemeral_port: None,
            shared_stage_lock_used: false,
            out_dir,
            stages: UiFastStages {
                build: UiFastStageReceipt::failed(build_ms, err),
                dist_check: UiFastStageReceipt::skipped("post-build check failed"),
                typecheck: UiFastStageReceipt::skipped("post-build check failed"),
                unit_tests: UiFastStageReceipt::skipped("post-build check failed"),
                cdp_invariants: UiFastStageReceipt::skipped("post-build check failed"),
                capture: UiFastStageReceipt::skipped("post-build check failed"),
            },
            unit_test_files: Vec::new(),
            cdp_invariant_pattern: None,
            capture: None,
            failures,
            total_elapsed_ms: t_start.elapsed().as_millis() as u64,
        });
    }
    let build_stage = UiFastStageReceipt::passed(
        build_ms,
        Some(format!("{} dist file(s)", build_json.file_count)),
    );

    // Phase 2: parallel deterministic dist check + tsc --noEmit + unit/invariant tests +
    // isolated ephemeral-port UI server & headless CDP capture (zero shared stage lock).
    let tsconfigs = select_tsconfigs(&repo_root, &collected.changed_files, &plugin_roots);
    let unit_tests = select_ui_unit_tests(&repo_root, &collected.changed_files, &plugin_roots);
    let unit_test_rels: Vec<String> = unit_tests
        .iter()
        .map(|p| p.strip_prefix(&repo_root).unwrap_or(p).display().to_string())
        .collect();
    let inv_cdp_exists = repo_root.join(UI_INVARIANTS_CDP_TEST_REL).is_file();
    let inv_tags = if inv_cdp_exists {
        select_ui_cdp_invariant_tags(&collected.changed_files)
    } else {
        Vec::new()
    };
    let cdp_invariant_pattern = (!inv_tags.is_empty()).then(|| inv_tags.join("|"));
    let need_test_node = !unit_tests.is_empty() || cdp_invariant_pattern.is_some();
    let test_node_res = if need_test_node {
        Some(resolve_test_node_bin(cfg.test_node_bin.as_deref(), &node_bin))
    } else {
        None
    };

    let expected_dist_sha = build_json.dist_sha256.clone();
    let dist_check_fut = {
        let (node, tsc, script, root) =
            (node_bin.clone(), tsc_bin.clone(), build_script, repo_root.clone());
        let expected = expected_dist_sha.clone();
        async move {
            let t0 = Instant::now();
            let budget = remaining_budget(deadline);
            let res = tokio::task::spawn_blocking(move || {
                run_build_ui_script(&node, &tsc, &script, &root, true, budget)
            })
            .await;
            let ms = t0.elapsed().as_millis() as u64;
            match res {
                Ok(Ok(chk)) if chk.dist_sha256 == expected => {
                    (true, UiFastStageReceipt::passed(ms, Some("byte-identical".into())))
                }
                Ok(Ok(chk)) => (
                    false,
                    UiFastStageReceipt::failed(
                        ms,
                        format!(
                            "non-deterministic dist/: build sha256 {expected} != check sha256 {}",
                            chk.dist_sha256
                        ),
                    ),
                ),
                Ok(Err(e)) => (false, UiFastStageReceipt::failed(ms, e)),
                Err(e) => (false, UiFastStageReceipt::failed(ms, format!("dist_check panic: {e}"))),
            }
        }
    };

    let typecheck_fut =
        run_typecheck_lane(node_bin.clone(), tsc_bin, repo_root.clone(), tsconfigs, deadline);

    let unit_tests_fut = {
        let root = repo_root.clone();
        let files = unit_tests;
        let imp = imp_bin.clone();
        let chrome = cfg.chrome_bin.clone();
        let extra_env = cfg.extra_server_env.clone();
        let tn = test_node_res.clone();
        async move {
            if files.is_empty() {
                return UiFastStageReceipt::skipped("no affected fast UI unit tests");
            }
            let node = match tn {
                Some(Ok(n)) => n,
                Some(Err(e)) => return UiFastStageReceipt::failed(0, e),
                None => return UiFastStageReceipt::skipped("no affected fast UI unit tests"),
            };
            let t0 = Instant::now();
            let count = files.len();
            let budget = remaining_budget(deadline);
            let res = tokio::task::spawn_blocking(move || {
                let mut cmd = Command::new(&node);
                cmd.args(["--experimental-strip-types", "--no-warnings", "--test"])
                    .args(&files)
                    .current_dir(&root);
                apply_ui_fast_test_lane_env(&mut cmd, &imp, chrome.as_deref(), &extra_env, false);
                let out = run_bounded_output(cmd, "ui unit tests", budget, MAX_TOOL_STDOUT_BYTES)?;
                if !out.status.success() {
                    let detail = format_node_test_failure_detail(&out.stdout, &out.stderr);
                    return Err(format!("ui unit tests failed ({}): {detail}", out.status));
                }
                Ok::<(), String>(())
            })
            .await;
            let ms = t0.elapsed().as_millis() as u64;
            match res {
                Ok(Ok(())) => UiFastStageReceipt::passed(ms, Some(format!("{count} suite(s)"))),
                Ok(Err(e)) => UiFastStageReceipt::failed(ms, e),
                Err(e) => UiFastStageReceipt::failed(ms, format!("unit tests panicked: {e}")),
            }
        }
    };

    let cdp_invariants_fut = {
        let root = repo_root.clone();
        let pattern = cdp_invariant_pattern.clone();
        let imp = imp_bin.clone();
        let chrome = cfg.chrome_bin.clone();
        let extra_env = cfg.extra_server_env.clone();
        let tn = test_node_res;
        async move {
            let Some(pat) = pattern else {
                let reason = if inv_cdp_exists {
                    "no matching [INV-*] tags for changed paths"
                } else {
                    "clients/web/tests/invariants_cdp.test.ts absent"
                };
                return UiFastStageReceipt::skipped(reason);
            };
            let node = match tn {
                Some(Ok(n)) => n,
                Some(Err(e)) => return UiFastStageReceipt::failed(0, e),
                None => return UiFastStageReceipt::skipped("no test node"),
            };
            let t0 = Instant::now();
            let budget = remaining_budget(deadline);
            let pat_label = pat.clone();
            let res = tokio::task::spawn_blocking(move || {
                let mut cmd = Command::new(&node);
                cmd.args(["--experimental-strip-types", "--no-warnings"])
                    .arg(format!("--test-name-pattern={pat}"))
                    .arg(UI_INVARIANTS_CDP_TEST_REL)
                    .current_dir(&root);
                apply_ui_fast_test_lane_env(&mut cmd, &imp, chrome.as_deref(), &extra_env, true);
                let out =
                    run_bounded_output(cmd, "ui cdp invariants", budget, MAX_TOOL_STDOUT_BYTES)?;
                if !out.status.success() {
                    let tail = format_output_tail(&out.stdout, &out.stderr, 2048);
                    return Err(format!("ui cdp invariants failed ({}): {tail}", out.status));
                }
                Ok::<(), String>(())
            })
            .await;
            let ms = t0.elapsed().as_millis() as u64;
            match res {
                Ok(Ok(())) => UiFastStageReceipt::passed(ms, Some(pat_label)),
                Ok(Err(e)) => UiFastStageReceipt::failed(ms, e),
                Err(e) => UiFastStageReceipt::failed(ms, format!("cdp invariants panicked: {e}")),
            }
        }
    };

    let capture_fut = run_capture_lane(CaptureLaneParams {
        imp_bin,
        node_bin,
        capture_script,
        chrome_bin: cfg.chrome_bin,
        repo_root: repo_root.clone(),
        out_dir: out_dir.clone(),
        paths: cfg.paths,
        viewports: cfg.viewports,
        extra_server_env: cfg.extra_server_env,
        deadline,
    });

    let (
        (deterministic_dist, dist_check_stage),
        typecheck_stage,
        unit_tests_stage,
        cdp_invariants_stage,
        (capture_stage, ephemeral_port, capture_summary, capture_failures),
    ) = tokio::join!(
        dist_check_fut,
        typecheck_fut,
        unit_tests_fut,
        cdp_invariants_fut,
        capture_fut,
    );

    for (name, st) in [
        ("dist_check", &dist_check_stage),
        ("typecheck", &typecheck_stage),
        ("unit_tests", &unit_tests_stage),
        ("cdp_invariants", &cdp_invariants_stage),
    ] {
        if st.status == UiFastStageStatus::Failed {
            failures.push(format!("{name}: {}", st.detail.as_deref().unwrap_or("failed")));
        }
    }
    if capture_stage.status == UiFastStageStatus::Failed {
        if capture_failures.is_empty() {
            failures.push(format!(
                "capture: {}",
                capture_stage.detail.as_deref().unwrap_or("failed")
            ));
        } else {
            for f in capture_failures {
                failures.push(format!("capture: {f}"));
            }
        }
    }

    let passed = failures.is_empty() && deterministic_dist;
    Ok(UiFastReceipt {
        schema_version: UI_FAST_SCHEMA_VERSION,
        passed,
        repo_root,
        vcs: collected.vcs.as_str().to_string(),
        change_id: collected.report.change_id,
        snapshot_hash: collected.report.snapshot_hash,
        diff: collected.summary,
        files: collected.report.files.into_iter().map(|f| f.path).collect(),
        dist_sha256: Some(expected_dist_sha),
        assets_sha256,
        asset_manifest_hash: manifest_info.map(|m| m.asset_manifest_hash),
        deterministic_dist,
        ephemeral_port,
        shared_stage_lock_used: false,
        out_dir,
        stages: UiFastStages {
            build: build_stage,
            dist_check: dist_check_stage,
            typecheck: typecheck_stage,
            unit_tests: unit_tests_stage,
            cdp_invariants: cdp_invariants_stage,
            capture: capture_stage,
        },
        unit_test_files: unit_test_rels,
        cdp_invariant_pattern,
        capture: capture_summary,
        failures,
        total_elapsed_ms: t_start.elapsed().as_millis() as u64,
    })
}

/// Formats a compact human-readable receipt line for [`UiFastReceipt`].
pub fn format_ui_fast_receipt_text(receipt: &UiFastReceipt) -> String {
    let totals = receipt.capture.as_ref().map(|c| c.totals).unwrap_or_default();
    let status = if receipt.passed { "OK" } else { "FAIL" };
    let port = receipt.ephemeral_port.map(|p| p.to_string()).unwrap_or_else(|| "-".into());
    let mut line = format!(
        "ui-fast {status}: {}ms vcs={} files={} non_test={} test={} generated_dist={} det_dist={} port={port} stage_lock=false captures={} (console={} page={} http={} net={} overflow={}) out={}",
        receipt.total_elapsed_ms,
        receipt.vcs,
        receipt.files.len(),
        receipt.diff.non_test_lines,
        receipt.diff.test_lines,
        receipt.diff.generated_dist_lines,
        receipt.deterministic_dist,
        totals.captures,
        totals.console_errors,
        totals.page_errors,
        totals.http_errors,
        totals.network_failures,
        totals.overflow_violations,
        receipt.out_dir.display(),
    );
    if !receipt.failures.is_empty() {
        line.push_str(&format!(" failures=[{}]", receipt.failures.join("; ")));
    }
    line
}

pub use crate::cli::{
    run_cli_from_args, run_cli_from_args_with_host, FlywheelCli, FlywheelDiffStatArgs,
    FlywheelSubcommand, FlywheelUiFastArgs,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_ephemeral_config_uses_canonical_plugins_feedback_without_stale_keys() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let fb_plugin = repo.join("packages/feedback");
        fs::create_dir_all(&fb_plugin).unwrap();
        fs::write(
            fb_plugin.join("plugin.toml"),
            "name = \"feedback\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"impromptu-feedback\"]\n",
        )
        .unwrap();
        let store_path = tmp.path().join("store.db");

        let rendered = render_ephemeral_config(&store_path, &repo).unwrap();
        let cfg_path = tmp.path().join("ephemeral.toml");
        fs::write(&cfg_path, &rendered).unwrap();
        let parsed = crate::fs_io::try_load_config_value(&cfg_path).unwrap();

        assert_eq!(parsed["plugins"]["feedback"]["enabled"].as_bool(), Some(false));
        assert_eq!(
            parsed["plugins"]["feedback"].as_object().map(|m| m.len()),
            Some(1),
            "expected only `enabled = false` in [plugins.feedback]:\n{rendered}"
        );
        assert!(parsed.get("feedback").is_none(), "unexpected legacy [feedback]:\n{rendered}");
        assert!(
            parsed.get("feedback_flywheel").is_none(),
            "unexpected dead [feedback_flywheel]:\n{rendered}"
        );
        assert!(
            parsed["plugins"].get("feedback_flywheel").is_none(),
            "unexpected dead [plugins.feedback_flywheel]:\n{rendered}"
        );
        for stale in ["auto_promote", "sync_on_turn_start", "default_priority", "feedback_flywheel"]
        {
            assert!(!rendered.contains(stale), "stale key '{stale}' in:\n{rendered}");
        }
    }
}
