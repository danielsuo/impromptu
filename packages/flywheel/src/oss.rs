//! Isolated end-to-end OSS dogfood loop (`impromptu-flywheel oss`).
//!
//! Drives a pure OSS `imp` binary strictly as a black-box external process inside a fresh
//! temporary `HOME` and ephemeral loopback port (never touching the caller's real
//! `~/.config/impromptu`, `~/.local/state/impromptu`, or ports `7700`/`7701`) across five stages:
//! 1. CLI, `--help`, `NO_COLOR=1`, and `--agent` ANSI-free surface audit.
//! 2. Fresh zero-config `imp up` + `/readyz` + persistent-profile headless Chromium CDP check.
//! 3. Full teardown (0 orphans, TCP port released) + `imp up` restart + same-profile reload.
//! 4. Incremental upgrade (`vA -> vB`) and rollback (`vB -> vA`) + split-brain detection.
//! 5. Deterministic cleanup (RAII `Drop` + `SIGINT`/`SIGTERM`) and structured report.

mod cdp;
mod sandbox;

pub use cdp::{
    evaluate_browser_probe, BrowserProbeMode, BrowserProbeReport, HttpErrorEntry,
    ProviderCardState, ScreenshotArtifact, SurfaceCheck,
};
pub use sandbox::{
    is_loopback_port_released, is_pid_alive, parse_loopback_port, parse_triad_ready_urls,
    select_sandbox_tmp_parent, should_strip_oss_env, validate_ephemeral_loopback_port,
    CleanupOutcome, IsolatedOssEnv, OssSandboxGuard, ShutdownMethod, TeardownOutcome,
    FORBIDDEN_LIVE_PORTS, MAX_UNIX_SOCKET_PATH_LEN,
};

use crate::child::{run_command_pgid, CommandRunOutcome};
use crate::ui_assets::sha256_file;
use crate::ui_fast::resolve_oss_imp_bin;
use crate::ui_latency_health::cdp::ManagedChrome;
use cdp::{resolve_browser_toolchain, run_browser_probe, BrowserProbeRequest, BrowserToolchain};
use sandbox::{
    copy_executable, read_log_tail, read_proc_env_var, read_proc_exe, send_supervise_op,
    wait_for_port_released, SuperviseIpcResponse, ENV_OSS_SLOT_MARKER,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

pub const OSS_REPORT_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_OSS_TIMEOUT_SECS: u64 = 300;
pub const DEFAULT_OSS_SOAK_SECS: u64 = 2;
pub const DEFAULT_UPGRADE_SLOT_ID: &str = "slot-oss-vb";
pub const INITIAL_SLOT_ID: &str = "slot-initial";

const CLI_CMD_TIMEOUT: Duration = Duration::from_secs(20);
const LEAD_READY_TIMEOUT: Duration = Duration::from_secs(25);
const LEAD_POLL_INTERVAL: Duration = Duration::from_millis(200);
const FLYWHEEL_ECHO_MODEL: &str = "echo:flywheel";

fn append_flywheel_echo_model(config_path: &Path) -> Result<(), String> {
    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("create config dir '{}': {e}", parent.display()))?;
    }
    let existing = if config_path.is_file() {
        fs::read_to_string(config_path)
            .map_err(|e| format!("read '{}': {e}", config_path.display()))?
    } else {
        String::new()
    };
    if existing.lines().any(|l| l.trim() == "[models]") {
        return Err(format!(
            "'{}' already contains a [models] section",
            config_path.display()
        ));
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(&format!("\n[models]\ndefault = \"{FLYWHEEL_ECHO_MODEL}\"\n"));
    fs::write(config_path, updated)
        .map_err(|e| format!("write '{}': {e}", config_path.display()))
}
const BOOT_TIMEOUT_MAX: Duration = Duration::from_secs(60);
const TEARDOWN_GRACE: Duration = Duration::from_secs(15);
const PORT_RELEASE_TIMEOUT: Duration = Duration::from_secs(5);
const CHROME_LAUNCH_TIMEOUT: Duration = Duration::from_secs(20);
const BROWSER_FRESH_TIMEOUT_MS: u64 = 90_000;
const BROWSER_RELOAD_TIMEOUT_MS: u64 = 60_000;
const UPGRADE_CMD_TIMEOUT_MAX: Duration = Duration::from_secs(120);
const READYZ_POLL_INTERVAL: Duration = Duration::from_millis(100);
const IPC_TIMEOUT: Duration = Duration::from_secs(3);
const HTTP_REQ_TIMEOUT: Duration = Duration::from_secs(3);
const SYNTHETIC_VB_MARKER: &str = "vb";

/// Configuration for [`run_oss_loop`].
#[derive(Debug, Clone)]
pub struct OssLoopConfig {
    /// Explicit OSS `imp` executable (resolved via [`resolve_oss_imp_bin`] when `None`).
    pub imp_bin: Option<PathBuf>,
    /// Optional distinct `vB` candidate executable for Stage 4 (synthesized wrapper when `None`).
    pub upgrade_bin: Option<PathBuf>,
    /// Skip headless Chromium CDP checks (for headless-free CI environments).
    pub skip_browser: bool,
    /// Explicit Chromium/Chrome executable path.
    pub chrome_bin: Option<PathBuf>,
    /// Optional directory where CDP screenshots are persisted even when `keep_tmp` is `false`.
    pub out_dir: Option<PathBuf>,
    /// Preserve the isolated temporary sandbox directory after tearing down all processes.
    pub keep_tmp: bool,
    /// Overall wall-clock timeout across Stages 1-4 (Stage 5 cleanup always runs afterward).
    pub timeout: Duration,
    /// Post-swap health soak seconds forwarded to `imp upgrade` (`--soak-secs`).
    pub soak_secs: u64,
    /// Graceful shutdown wait before treating lingering `imp` processes as orphans.
    pub teardown_grace: Duration,
}

impl Default for OssLoopConfig {
    fn default() -> Self {
        Self {
            imp_bin: None,
            upgrade_bin: None,
            skip_browser: false,
            chrome_bin: None,
            out_dir: None,
            keep_tmp: false,
            timeout: Duration::from_secs(DEFAULT_OSS_TIMEOUT_SECS),
            soak_secs: DEFAULT_OSS_SOAK_SECS,
            teardown_grace: TEARDOWN_GRACE,
        }
    }
}

/// Stable identifier for each of the five OSS dogfood loop stages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OssStageId {
    CliSurface,
    FreshBringUp,
    TeardownRestart,
    UpgradeRollback,
    Cleanup,
}

impl OssStageId {
    pub const fn label(self) -> &'static str {
        match self {
            Self::CliSurface => "1. CLI & Help Surface",
            Self::FreshBringUp => "2. Fresh Bring-Up & CDP",
            Self::TeardownRestart => "3. Teardown & Restart",
            Self::UpgradeRollback => "4. Upgrade & Rollback",
            Self::Cleanup => "5. Cleanup & Report",
        }
    }
}

/// Outcome status of a single stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OssStageStatus {
    Passed,
    Failed,
    Skipped,
}

impl OssStageStatus {
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Passed => "PASS",
            Self::Failed => "FAIL",
            Self::Skipped => "SKIP",
        }
    }
}

/// Structured timing and pass/fail receipt for one stage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OssStageReceipt {
    pub id: OssStageId,
    pub status: OssStageStatus,
    pub elapsed_ms: u64,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

/// Detected `imp upgrade` CLI grammar (pre- vs post-CLI-simplification).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpgradeGrammar {
    /// Legacy subcommands: `imp upgrade stage`, `imp upgrade apply`, `imp upgrade rollback`.
    Subcommands,
    /// Unified flags: `imp upgrade --bin ...`, `imp upgrade --rollback`.
    UnifiedFlags,
    /// Neither recognized in `imp upgrade --help`.
    Unknown,
}

/// CLI capabilities auto-detected from `imp --help`, `imp pkg --help`, and `imp upgrade --help`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliCapabilities {
    pub has_down: bool,
    pub has_agent_flag: bool,
    pub has_global_json: bool,
    pub has_pkg_status: bool,
    pub upgrade_grammar: UpgradeGrammar,
    pub visible_commands: Vec<String>,
}

impl Default for CliCapabilities {
    fn default() -> Self {
        Self {
            has_down: false,
            has_agent_flag: false,
            has_global_json: false,
            has_pkg_status: false,
            upgrade_grammar: UpgradeGrammar::Unknown,
            visible_commands: Vec::new(),
        }
    }
}

/// Outcome of a single Stage 1 CLI command invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliCheckRecord {
    pub label: String,
    pub args: Vec<String>,
    pub exit_code: Option<i32>,
    pub ansi_free: bool,
    pub elapsed_ms: u64,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Typed classification of a CLI-vs-slot or slot-vs-triad split-brain mismatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitBrainKind {
    /// `slots/current` remains pinned to `slot-initial` while the CLI binary or expected slot differs.
    StaleSlotInitial,
    /// Installed CLI binary (`<home>/.local/bin/imp`) diverges from `slots/current/bin/imp`.
    CliSlotMismatch,
    /// Live supervisor or triad processes diverge from `slots/current` (or require manual restart).
    TriadSlotMismatch,
}

impl SplitBrainKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StaleSlotInitial => "stale_slot_initial",
            Self::CliSlotMismatch => "cli_slot_mismatch",
            Self::TriadSlotMismatch => "triad_slot_mismatch",
        }
    }
}

/// Observed runtime identity of one live triad child process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriadProcObservation {
    pub name: String,
    pub pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exe: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marker: Option<String>,
}

/// Snapshot comparing installed CLI binary, `slots/current`, and live triad processes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitBrainSnapshot {
    pub phase: String,
    pub expected_slot: Option<String>,
    pub current_slot: Option<String>,
    pub active_slot: Option<String>,
    pub cli_bin_sha256: Option<String>,
    pub cli_version: Option<String>,
    pub cli_is_symlink_to_slot: bool,
    pub slot_bin_sha256: Option<String>,
    pub slot_version: Option<String>,
    pub supervisor_restart_required: bool,
    pub expected_triad_marker: Option<String>,
    pub expected_triad_exe: Option<PathBuf>,
    pub running_triad: Vec<TriadProcObservation>,
}

/// Structured split-brain defect emitted by [`detect_split_brain`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitBrainFinding {
    pub phase: String,
    pub kind: SplitBrainKind,
    pub message: String,
}

/// Top-level report emitted by [`run_oss_loop`] (human text and `--json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OssLoopReport {
    pub schema_version: u32,
    pub passed: bool,
    pub cancelled: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub timed_out: bool,
    pub imp_bin: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imp_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upgrade_bin: Option<PathBuf>,
    pub browser_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_port: Option<u16>,
    pub total_elapsed_ms: u64,
    pub capabilities: CliCapabilities,
    pub stages: Vec<OssStageReceipt>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub split_brain_findings: Vec<SplitBrainFinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub screenshots: Vec<ScreenshotArtifact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_tmp_dir: Option<PathBuf>,
    pub sandbox_removed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<String>,
}

impl OssLoopReport {
    /// Returns a concise one-line error summary when `passed` is `false`.
    pub fn failure_summary(&self) -> String {
        let cleanup_ok = self
            .stages
            .iter()
            .any(|s| s.id == OssStageId::Cleanup && s.status == OssStageStatus::Passed);
        let cleanup_note = if cleanup_ok { "cleanup passed" } else { "cleanup failed or incomplete" };
        if self.cancelled {
            return format!("oss loop cancelled ({cleanup_note})");
        }
        if self.timed_out {
            return format!("oss loop timed out ({cleanup_note})");
        }
        let failed: Vec<&str> = self
            .stages
            .iter()
            .filter(|s| s.status == OssStageStatus::Failed)
            .map(|s| s.id.label())
            .collect();
        if failed.is_empty() {
            format!("oss loop failed ({} failure(s))", self.failures.len())
        } else {
            format!(
                "oss loop failed in {} stage(s) [{}]: {} total failure(s)",
                failed.len(),
                failed.join(", "),
                self.failures.len()
            )
        }
    }
}

/// Returns `true` if `text` contains an ANSI ESC (`0x1b`) or C1 CSI (`U+009B`) escape sequence.
pub fn contains_ansi_escape(text: &str) -> bool {
    text.contains('\x1b') || text.contains('\u{009b}')
}

/// Extracts indented command names from clap-style `--help` sections (excluding `Options:`/`Usage:`).
pub fn extract_help_commands(help_text: &str) -> Vec<String> {
    let mut in_command_section = false;
    let mut seen = BTreeSet::new();
    let mut commands = Vec::new();
    for raw in help_text.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let is_indented = raw.starts_with("  ") || raw.starts_with('\t');
        if !is_indented {
            let header = trimmed.trim_end_matches(':').to_ascii_lowercase();
            in_command_section = matches!(
                header.as_str(),
                "commands" | "subcommands" | "workspace" | "lifecycle" | "connect & extend" | "configure" | "services" | "manage" | "author"
            );
            continue;
        }
        if !in_command_section || trimmed.starts_with('-') {
            continue;
        }
        let Some(first) = trimmed.split_whitespace().next() else {
            continue;
        };
        // Ignore wrapped description lines that are indented deeply (more than 4 spaces).
        let leading_spaces = raw.bytes().take_while(|&b| b == b' ').count();
        if leading_spaces > 4 {
            continue;
        }
        if first != "help"
            && first.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && seen.insert(first.to_string())
        {
            commands.push(first.to_string());
        }
    }
    commands
}

fn help_has_long_flag(help_text: &str, flag: &str) -> bool {
    help_text.lines().any(|line| {
        line.split(|c: char| c.is_whitespace() || c == ',' || c == '=')
            .any(|tok| tok == flag)
    })
}

/// Detects [`CliCapabilities`] from `imp --help`, `imp pkg --help`, and `imp upgrade --help`.
pub fn detect_cli_capabilities(
    root_help: &str,
    pkg_help: &str,
    upgrade_help: &str,
) -> CliCapabilities {
    let visible_commands = extract_help_commands(root_help);
    let pkg_commands = extract_help_commands(pkg_help);
    let upgrade_commands = extract_help_commands(upgrade_help);

    let has_sub = |name: &str| upgrade_commands.iter().any(|c| c == name);
    let upgrade_grammar = if has_sub("stage") && has_sub("apply") && has_sub("rollback") {
        UpgradeGrammar::Subcommands
    } else if help_has_long_flag(upgrade_help, "--rollback") {
        UpgradeGrammar::UnifiedFlags
    } else {
        UpgradeGrammar::Unknown
    };

    CliCapabilities {
        has_down: visible_commands.iter().any(|c| c == "down"),
        has_agent_flag: help_has_long_flag(root_help, "--agent"),
        has_global_json: help_has_long_flag(root_help, "--json"),
        has_pkg_status: pkg_commands.iter().any(|c| c == "status"),
        upgrade_grammar,
        visible_commands,
    }
}

/// Detects `slot-initial`, CLI-vs-slot, and live-triad-vs-slot split-brain mismatches.
pub fn detect_split_brain(snap: &SplitBrainSnapshot) -> Vec<SplitBrainFinding> {
    let mut findings = Vec::new();
    let short = |s: &str| s.chars().take(12).collect::<String>();

    let is_initial = snap.current_slot.as_deref() == Some(INITIAL_SLOT_ID);
    let is_stale_initial = is_initial && snap.expected_slot.as_deref() != Some(INITIAL_SLOT_ID);
    if let Some(ref exp) = snap.expected_slot {
        if is_initial && exp != INITIAL_SLOT_ID {
            findings.push(SplitBrainFinding {
                phase: snap.phase.clone(),
                kind: SplitBrainKind::StaleSlotInitial,
                message: format!(
                    "slots/current stayed pinned to '{INITIAL_SLOT_ID}' instead of expected '{exp}'"
                ),
            });
        }
    }

    let mut cli_parts = Vec::new();
    if let (Some(cv), Some(sv)) = (&snap.cli_version, &snap.slot_version) {
        if cv.trim() != sv.trim() {
            cli_parts.push(format!("version cli='{}' vs slot='{}'", cv.trim(), sv.trim()));
        }
    }
    match (&snap.cli_bin_sha256, &snap.slot_bin_sha256) {
        (Some(cs), Some(ss)) if cs != ss => {
            cli_parts.push(format!("sha256 cli={} vs slot={}", short(cs), short(ss)));
        }
        (Some(_), Some(_)) => {}
        (cli, slot) => {
            if cli.is_none() {
                cli_parts.push("installed CLI binary sha256 unavailable".to_string());
            }
            if slot.is_none() {
                cli_parts.push("slots/current/bin/imp sha256 unavailable".to_string());
            }
        }
    }
    if !cli_parts.is_empty() {
        let kind = if is_stale_initial {
            SplitBrainKind::StaleSlotInitial
        } else {
            SplitBrainKind::CliSlotMismatch
        };
        findings.push(SplitBrainFinding {
            phase: snap.phase.clone(),
            kind,
            message: format!(
                "installed CLI binary diverges from or cannot be verified against slots/current ({}, symlink_to_slot={}): {}",
                snap.current_slot.as_deref().unwrap_or("none"),
                snap.cli_is_symlink_to_slot,
                cli_parts.join(", ")
            ),
        });
    }

    let mut triad_reasons = Vec::new();
    if snap.supervisor_restart_required {
        triad_reasons.push("supervisor_restart_required=true (live triad not reloaded)".to_string());
    }
    match (&snap.current_slot, &snap.active_slot) {
        (Some(cur), Some(active)) if cur != active => {
            triad_reasons.push(format!("supervisor active_slot='{active}' != slots/current='{cur}'"));
        }
        (Some(cur), None) => {
            triad_reasons.push(format!(
                "supervisor active_slot unavailable (expected slots/current='{cur}')"
            ));
        }
        (None, Some(active)) => {
            triad_reasons.push(format!(
                "supervisor active_slot='{active}' while slots/current is missing"
            ));
        }
        _ => {}
    }
    if snap.current_slot.is_some() && snap.running_triad.is_empty() {
        triad_reasons.push(
            "no running triad processes reported by supervisor (cannot verify live binary)"
                .to_string(),
        );
    }
    for proc_obs in &snap.running_triad {
        if proc_obs.marker != snap.expected_triad_marker {
            triad_reasons.push(format!(
                "proc '{}' (pid {}) marker={:?} != expected={:?}",
                proc_obs.name, proc_obs.pid, proc_obs.marker, snap.expected_triad_marker
            ));
        } else if let (Some(ref want_exe), Some(ref got_exe)) =
            (&snap.expected_triad_exe, &proc_obs.exe)
        {
            if got_exe != want_exe {
                triad_reasons.push(format!(
                    "proc '{}' (pid {}) exe='{}' != expected='{}'",
                    proc_obs.name,
                    proc_obs.pid,
                    got_exe.display(),
                    want_exe.display()
                ));
            }
        }
    }
    if !triad_reasons.is_empty() {
        findings.push(SplitBrainFinding {
            phase: snap.phase.clone(),
            kind: SplitBrainKind::TriadSlotMismatch,
            message: triad_reasons.join("; "),
        });
    }

    findings
}

/// Formats a crisp human-readable stage-by-stage receipt for [`OssLoopReport`].
pub fn format_oss_report_text(report: &OssLoopReport) -> String {
    let mut out = String::new();
    let verdict = if report.passed {
        "PASS"
    } else if report.cancelled {
        "CANCELLED"
    } else if report.timed_out {
        "TIMEOUT"
    } else {
        "FAIL"
    };
    let _ = writeln!(
        out,
        "flywheel oss: {verdict} ({:.2}s) | imp={} ({}) | browser={} | port={}",
        report.total_elapsed_ms as f64 / 1000.0,
        report.imp_bin.display(),
        report.imp_version.as_deref().unwrap_or("unknown"),
        if report.browser_enabled { "headless-chrome" } else { "skipped" },
        report.ui_port.map_or_else(|| "none".to_string(), |p| p.to_string()),
    );
    let _ = writeln!(
        out,
        "capabilities: down={} --agent={} --json={} pkg_status={} upgrade={:?} visible_cmds={}",
        report.capabilities.has_down,
        report.capabilities.has_agent_flag,
        report.capabilities.has_global_json,
        report.capabilities.has_pkg_status,
        report.capabilities.upgrade_grammar,
        report.capabilities.visible_commands.len(),
    );
    for stage in &report.stages {
        let _ = writeln!(
            out,
            "  [{}] {:<24} {:>7.2}s  {}",
            stage.status.badge(),
            stage.id.label(),
            stage.elapsed_ms as f64 / 1000.0,
            stage.summary,
        );
        for note in &stage.notes {
            let _ = writeln!(out, "         note: {note}");
        }
        for fail in &stage.failures {
            let _ = writeln!(out, "         FAIL: {fail}");
        }
    }
    if !report.split_brain_findings.is_empty() {
        let _ = writeln!(out, "split-brain findings ({}):", report.split_brain_findings.len());
        for f in &report.split_brain_findings {
            let _ = writeln!(out, "  - [{}:{}] {}", f.phase, f.kind.as_str(), f.message);
        }
    }
    if !report.screenshots.is_empty() {
        let _ = writeln!(out, "screenshots ({}):", report.screenshots.len());
        for s in &report.screenshots {
            let _ = writeln!(out, "  - {} ({} bytes)", s.path.display(), s.bytes);
        }
    }
    if let Some(ref kept) = report.kept_tmp_dir {
        let _ = writeln!(out, "sandbox preserved: {}", kept.display());
    } else {
        let _ = writeln!(out, "sandbox removed: {}", report.sandbox_removed);
    }
    out
}

#[derive(Debug, Clone)]
struct BootInfo {
    ui_url: String,
    ui_port: u16,
    store_url: Option<String>,
    store_port: Option<u16>,
    boot_id: Option<String>,
    active_slot: Option<String>,
}

#[derive(Debug, Clone)]
struct CandidateSpec {
    bin_path: PathBuf,
    synthetic: bool,
    expected_marker: Option<String>,
    expected_exe_override: Option<PathBuf>,
}

struct LoopCtx {
    cfg: OssLoopConfig,
    guard: OssSandboxGuard,
    http: reqwest::Client,
    cancel: CancellationToken,
    deadline: Instant,
    toolchain: Option<BrowserToolchain>,
    capabilities: CliCapabilities,
    imp_version: Option<String>,
    ui_port: Option<u16>,
    store_port: Option<u16>,
    last_boot_id: Option<String>,
    toggled_provider: Option<(String, bool)>,
    screenshots: Vec<ScreenshotArtifact>,
    split_brain: Vec<SplitBrainFinding>,
    stages: Vec<OssStageReceipt>,
}

impl LoopCtx {
    fn remaining(&self, cap: Duration) -> Duration {
        self.deadline.saturating_duration_since(Instant::now()).min(cap)
    }

    fn base_url(&self) -> Option<String> {
        self.ui_port.map(|p| format!("http://127.0.0.1:{p}"))
    }

    async fn run_imp_cli(
        &self,
        bin: &Path,
        args: &[&str],
        extra_env: &[(&str, &str)],
        timeout: Duration,
    ) -> Result<(i32, String, String), String> {
        let mut cmd = self.guard.env.build_imp_command(bin);
        cmd.args(args);
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let outcome = run_command_pgid(cmd, None, timeout.max(Duration::from_secs(1)), Some(&self.cancel))
            .await
            .map_err(|e| format!("spawn `imp {}`: {e}", args.join(" ")))?;
        match outcome {
            CommandRunOutcome::Exited { code, stdout, stderr } => Ok((
                code,
                String::from_utf8_lossy(&stdout).into_owned(),
                String::from_utf8_lossy(&stderr).into_owned(),
            )),
            CommandRunOutcome::TimedOut => Err(format!(
                "`imp {}` timed out after {:.1}s",
                args.join(" "),
                timeout.as_secs_f64()
            )),
            CommandRunOutcome::Cancelled => Err(format!("`imp {}` cancelled", args.join(" "))),
        }
    }

    async fn probe_readyz(&self, base_url: &str, timeout: Duration) -> Result<Option<String>, String> {
        let url = format!("{}/readyz", base_url.trim_end_matches('/'));
        let end = Instant::now() + timeout;
        loop {
            if self.cancel.is_cancelled() {
                return Err("cancelled while waiting for /readyz".to_string());
            }
            let last_err = match self.http.get(&url).send().await {
                Ok(resp) if resp.status().as_u16() == 200 => {
                    let boot_id = resp
                        .text()
                        .await
                        .ok()
                        .and_then(|body| serde_json::from_str::<Value>(&body).ok())
                        .and_then(|v| v.get("boot_id").and_then(Value::as_str).map(str::to_string));
                    return Ok(boot_id);
                }
                Ok(resp) => format!("HTTP {}", resp.status().as_u16()),
                Err(e) => e.to_string(),
            };
            if Instant::now() >= end {
                return Err(format!("timed out waiting for {url} 200 ({last_err})"));
            }
            tokio::time::sleep(READYZ_POLL_INTERVAL).await;
        }
    }

    async fn boot_imp_up(&mut self, requested_port: u16) -> Result<BootInfo, String> {
        let budget = self.remaining(BOOT_TIMEOUT_MAX);
        if budget.is_zero() {
            return Err("overall timeout exhausted before booting `imp up`".to_string());
        }
        let end = Instant::now() + budget;
        let (pid, log_path) = self.guard.spawn_imp_up(requested_port)?;
        let mut last_ipc_err: Option<String> = None;

        let (ui_url, store_url, mut active_slot) = loop {
            if self.cancel.is_cancelled() {
                return Err("cancelled while waiting for `imp up`".to_string());
            }
            if let Some(status) = self.guard.poll_imp_exit() {
                return Err(format!(
                    "`imp up` (pid {pid}) exited early with {status}{}",
                    read_log_tail(&log_path)
                ));
            }
            if self.guard.env.supervise_sock.exists() {
                if let Ok(st) =
                    send_supervise_op(&self.guard.env.supervise_sock, "status", IPC_TIMEOUT).await
                {
                    if st.ok && st.ready != Some(false) {
                        if let Some(ui) = st.ui_url {
                            break (ui, st.store_url, st.active_slot);
                        }
                    } else if !st.ok {
                        last_ipc_err = st.error.or_else(|| Some("supervisor status returned ok=false".to_string()));
                    }
                }
            }
            if let Ok(text) = fs::read_to_string(&log_path) {
                if let Some((ui, store)) = parse_triad_ready_urls(&text) {
                    break (ui, store, None);
                }
            }
            if Instant::now() >= end {
                let ipc_suffix = last_ipc_err
                    .as_deref()
                    .map_or_else(String::new, |e| format!(" (last ipc error: {e})"));
                return Err(format!(
                    "timed out waiting for `imp up` readiness banner/socket{ipc_suffix}{}",
                    read_log_tail(&log_path)
                ));
            }
            tokio::time::sleep(READYZ_POLL_INTERVAL).await;
        };

        let ui_port = parse_loopback_port(&ui_url)?;
        if requested_port != 0 && ui_port != requested_port {
            return Err(format!(
                "`imp up --port {requested_port}` bound unexpected port {ui_port} ({ui_url})"
            ));
        }
        let store_port = store_url.as_deref().map(parse_loopback_port).transpose()?;
        let canonical_ui = format!("http://127.0.0.1:{ui_port}");
        let rem = end.saturating_duration_since(Instant::now()).max(Duration::from_secs(2));
        let boot_id = self.probe_readyz(&canonical_ui, rem).await.map_err(|e| {
            format!("{e}{}", read_log_tail(&log_path))
        })?;
        if let Some(ref su) = store_url {
            let srem = end.saturating_duration_since(Instant::now()).max(Duration::from_secs(2));
            let _ = self.probe_readyz(su, srem).await?;
        }
        if let Some(ps) = self.guard.refresh_triad_pids().await {
            if active_slot.is_none() {
                active_slot = ps.active_slot;
            }
        }
        self.ui_port = Some(ui_port);
        self.store_port = store_port;
        self.last_boot_id = boot_id.clone();
        Ok(BootInfo { ui_url: canonical_ui, ui_port, store_url, store_port, boot_id, active_slot })
    }

    async fn run_cdp_phase(
        &mut self,
        mode: BrowserProbeMode,
        phase_label: &str,
        max_ms: u64,
    ) -> Result<BrowserProbeReport, String> {
        let tc = self
            .toolchain
            .clone()
            .ok_or_else(|| "browser toolchain unavailable".to_string())?;
        let base_url = self.base_url().ok_or_else(|| "UI port not established".to_string())?;
        if self.guard.chrome.is_none() {
            let launch_budget = self.remaining(CHROME_LAUNCH_TIMEOUT).max(Duration::from_secs(3));
            let chrome = ManagedChrome::launch_with_profile(
                &tc.chrome_bin,
                &self.guard.env.chrome_profile,
                Some(&self.guard.env.chrome_home),
                launch_budget,
            )
            .await?;
            self.guard.chrome = Some(chrome);
        }
        let ws_url = self
            .guard
            .chrome
            .as_ref()
            .ok_or_else(|| "Chromium instance missing after launch".to_string())?
            .ws_url()
            .to_string();
        let rem_ms = self
            .remaining(Duration::from_millis(max_ms))
            .as_millis()
            .try_into()
            .unwrap_or(max_ms);
        let (toggled_provider, expected_enabled) = match mode {
            BrowserProbeMode::Fresh => (None, None),
            BrowserProbeMode::VerifyReload => match &self.toggled_provider {
                Some((p, en)) => (Some(p.clone()), Some(*en)),
                None => (None, None),
            },
        };
        let req = BrowserProbeRequest {
            ws_url,
            base_url,
            mode,
            phase_label: phase_label.to_string(),
            screenshot_dir: self.guard.env.screenshot_dir.clone(),
            toggled_provider,
            expected_enabled,
            timeout_ms: rem_ms.max(5_000),
        };
        let report = run_browser_probe(&tc.node_bin, &req, &self.cancel).await?;
        if self.cfg.out_dir.is_some() || self.cfg.keep_tmp {
            self.screenshots.extend(report.screenshots.iter().cloned());
        }
        Ok(report)
    }

    async fn run_stage1_cli_surface(&mut self) {
        let t0 = Instant::now();
        let mut records = Vec::new();
        let mut failures = Vec::new();
        let mut notes = Vec::new();
        let bin = self.guard.env.installed_imp_bin.clone();
        let no_color_env = [("NO_COLOR", "1"), ("TERM", "xterm-256color")];

        let mut run_check = |label: &str, args: &[&str], res: Result<(i32, String, String), String>, elapsed_ms: u64, require_nonempty: bool| -> String {
            match res {
                Ok((code, stdout, stderr)) => {
                    let ansi_free = !contains_ansi_escape(&stdout) && !contains_ansi_escape(&stderr);
                    let mut err = None;
                    if code != 0 {
                        err = Some(format!(
                            "exit {code}: {}",
                            clip_text(&format!("{} {}", stderr.trim(), stdout.trim()), 240)
                        ));
                    } else if !ansi_free {
                        err = Some("output contained ANSI escape sequences".to_string());
                    } else if require_nonempty && stdout.trim().is_empty() {
                        err = Some("stdout was empty".to_string());
                    }
                    if let Some(ref e) = err {
                        failures.push(format!("{label}: {e}"));
                    }
                    records.push(CliCheckRecord {
                        label: label.to_string(),
                        args: args.iter().map(|s| (*s).to_string()).collect(),
                        exit_code: Some(code),
                        ansi_free,
                        elapsed_ms,
                        passed: err.is_none(),
                        error: err,
                    });
                    stdout
                }
                Err(e) => {
                    failures.push(format!("{label}: {e}"));
                    records.push(CliCheckRecord {
                        label: label.to_string(),
                        args: args.iter().map(|s| (*s).to_string()).collect(),
                        exit_code: None,
                        ansi_free: true,
                        elapsed_ms,
                        passed: false,
                        error: Some(e),
                    });
                    String::new()
                }
            }
        };

        let c0 = Instant::now();
        let ver_res = self.run_imp_cli(&bin, &["--version"], &no_color_env, self.remaining(CLI_CMD_TIMEOUT)).await;
        let ver_out = run_check("imp --version", &["--version"], ver_res, elapsed_ms(c0), true);
        if !ver_out.trim().is_empty() {
            self.imp_version = Some(ver_out.lines().next().unwrap_or("").trim().to_string());
        }

        let c0 = Instant::now();
        let root_res = self.run_imp_cli(&bin, &["--help"], &no_color_env, self.remaining(CLI_CMD_TIMEOUT)).await;
        let root_help = run_check("imp --help", &["--help"], root_res, elapsed_ms(c0), true);

        let c0 = Instant::now();
        let pkg_res = self.run_imp_cli(&bin, &["pkg", "--help"], &no_color_env, self.remaining(CLI_CMD_TIMEOUT)).await;
        let pkg_help = run_check("imp pkg --help", &["pkg", "--help"], pkg_res, elapsed_ms(c0), true);

        let c0 = Instant::now();
        let upg_res = self.run_imp_cli(&bin, &["upgrade", "--help"], &no_color_env, self.remaining(CLI_CMD_TIMEOUT)).await;
        let upg_help = run_check("imp upgrade --help", &["upgrade", "--help"], upg_res, elapsed_ms(c0), true);

        let caps = detect_cli_capabilities(&root_help, &pkg_help, &upg_help);
        self.capabilities = caps.clone();

        let mut core_cmds: Vec<(&str, Vec<&str>, bool)> = vec![
            ("imp up --help", vec!["up", "--help"], true),
            ("imp status", vec!["status"], false),
            ("imp pair --help", vec!["pair", "--help"], true),
            ("imp pkg list", vec!["pkg", "list"], false),
            ("imp secret list", vec!["secret", "list"], false),
        ];
        if caps.has_down {
            core_cmds.push(("imp down --help", vec!["down", "--help"], true));
        } else {
            notes.push("`imp down` not yet present; teardown will use supervise.sock shutdown / SIGTERM".to_string());
        }
        if caps.has_pkg_status {
            core_cmds.push(("imp pkg status", vec!["pkg", "status"], false));
        } else {
            notes.push("`imp pkg status` absent (merged into `imp pkg list`)".to_string());
        }

        for (label, args, nonempty) in core_cmds {
            let c0 = Instant::now();
            let res = self.run_imp_cli(&bin, &args, &no_color_env, self.remaining(CLI_CMD_TIMEOUT)).await;
            let _ = run_check(label, &args, res, elapsed_ms(c0), nonempty);
        }

        let agent_env = [("TERM", "xterm-256color")];
        if caps.has_agent_flag {
            for (label, args, nonempty) in [
                ("imp --agent --help", vec!["--agent", "--help"], true),
                ("imp --agent status", vec!["--agent", "status"], false),
                ("imp --agent pkg list", vec!["--agent", "pkg", "list"], false),
                ("imp --agent secret list", vec!["--agent", "secret", "list"], false),
            ] {
                let c0 = Instant::now();
                let res = self.run_imp_cli(&bin, &args, &agent_env, self.remaining(CLI_CMD_TIMEOUT)).await;
                let _ = run_check(label, &args, res, elapsed_ms(c0), nonempty);
            }
        } else {
            notes.push("global `--agent` flag not present in `imp --help`; skipped `--agent` checks".to_string());
        }

        let passed_count = records.iter().filter(|r| r.passed).count();
        let ansi_leaks = records.iter().filter(|r| !r.ansi_free).count();
        let ansi_note = if ansi_leaks == 0 {
            "ANSI-free".to_string()
        } else {
            format!("{ansi_leaks} ANSI leak(s)")
        };
        let status = if failures.is_empty() { OssStageStatus::Passed } else { OssStageStatus::Failed };
        self.stages.push(OssStageReceipt {
            id: OssStageId::CliSurface,
            status,
            elapsed_ms: elapsed_ms(t0),
            summary: format!("{passed_count}/{} CLI checks passed ({ansi_note})", records.len()),
            failures,
            notes,
            details: Some(json!({ "checks": records, "capabilities": caps })),
        });
    }

    async fn run_stage2_fresh_bring_up(&mut self) -> bool {
        let t0 = Instant::now();
        let mut failures = Vec::new();
        let mut notes = Vec::new();

        let boot = match self.boot_imp_up(0).await {
            Ok(b) => b,
            Err(e) => {
                failures.push(e);
                self.stages.push(OssStageReceipt {
                    id: OssStageId::FreshBringUp,
                    status: OssStageStatus::Failed,
                    elapsed_ms: elapsed_ms(t0),
                    summary: "fresh `imp up --port 0` failed to reach /readyz".to_string(),
                    failures,
                    notes,
                    details: None,
                });
                return false;
            }
        };

        // Verify `imp status` succeeds against the live isolated instance.
        let bin = self.guard.env.installed_imp_bin.clone();
        match self
            .run_imp_cli(&bin, &["status"], &[("NO_COLOR", "1")], self.remaining(CLI_CMD_TIMEOUT))
            .await
        {
            Ok((0, _, _)) => {}
            Ok((code, out, err)) => failures.push(format!(
                "live `imp status` exited {code}: {}",
                clip_text(&format!("{} {}", err.trim(), out.trim()), 240)
            )),
            Err(e) => failures.push(format!("live `imp status`: {e}")),
        }

        // Fresh zero-config boot must report `lead` cleanly waiting for a provider without
        // crash-looping `proc agent`.
        let mut lead_initial_json = Value::Null;
        match self.verify_lead_waiting_for_provider(&bin).await {
            Ok(v) => lead_initial_json = v,
            Err(e) => failures.push(format!("fresh zero-config lead check: {e}")),
        }

        let mut browser_json = Value::Null;
        if self.cfg.skip_browser {
            notes.push("headless Chromium CDP skipped (--skip-browser); verified HTTP GET /".to_string());
            match self.http.get(format!("{}/", boot.ui_url)).send().await {
                Ok(resp) if resp.status().as_u16() == 200 => {}
                Ok(resp) => failures.push(format!("GET / returned HTTP {}", resp.status().as_u16())),
                Err(e) => failures.push(format!("GET / failed: {e}")),
            }
        } else {
            match self
                .run_cdp_phase(BrowserProbeMode::Fresh, "stage2", BROWSER_FRESH_TIMEOUT_MS)
                .await
            {
                Ok(rep) => {
                    if let (Some(ref p), Some(en)) = (&rep.toggled_provider, rep.expected_enabled) {
                        if rep.provider_persisted_after_reload == Some(true) {
                            self.toggled_provider = Some((p.clone(), en));
                        }
                    }
                    if self.cfg.out_dir.is_none() && !self.cfg.keep_tmp {
                        notes.push(format!(
                            "captured {} screenshot(s) in temp sandbox (pass --out <DIR> or --keep-tmp to retain)",
                            rep.screenshots.len()
                        ));
                    }
                    failures.extend(rep.failures.iter().cloned());
                    browser_json = serde_json::to_value(&rep).unwrap_or(Value::Null);
                }
                Err(e) => failures.push(e),
            }
        }

        // Configure a local echo model and verify `lead` auto-launches live with zero restart
        // and registers an online `agent:lead` actor node in State.
        let mut lead_live_json = Value::Null;
        match append_flywheel_echo_model(&self.guard.env.config_path) {
            Ok(()) => match self
                .wait_for_live_lead_agent(&bin, &boot.ui_url, self.remaining(LEAD_READY_TIMEOUT))
                .await
            {
                Ok(v) => lead_live_json = v,
                Err(e) => failures.push(format!("live lead auto-launch check: {e}")),
            },
            Err(e) => failures.push(format!("configure flywheel echo model: {e}")),
        }

        let status = if failures.is_empty() { OssStageStatus::Passed } else { OssStageStatus::Failed };
        let summary = format!(
            "booted {} (slot={}, store_port={:?}, toggled={:?})",
            boot.ui_url,
            boot.active_slot.as_deref().unwrap_or("none"),
            boot.store_port,
            self.toggled_provider,
        );
        self.stages.push(OssStageReceipt {
            id: OssStageId::FreshBringUp,
            status,
            elapsed_ms: elapsed_ms(t0),
            summary,
            failures,
            notes,
            details: Some(json!({
                "ui_url": boot.ui_url,
                "ui_port": boot.ui_port,
                "store_url": boot.store_url,
                "boot_id": boot.boot_id,
                "active_slot": boot.active_slot,
                "lead_initial": lead_initial_json,
                "lead_live": lead_live_json,
                "browser": browser_json,
            })),
        });
        true
    }

    async fn read_status_json(&self, bin: &Path) -> Result<Value, String> {
        let (code, out, err) = self
            .run_imp_cli(
                bin,
                &["status", "--json"],
                &[("NO_COLOR", "1")],
                self.remaining(CLI_CMD_TIMEOUT),
            )
            .await?;
        if code != 0 {
            return Err(format!(
                "`imp status --json` exited {code}: {}",
                clip_text(&format!("{} {}", err.trim(), out.trim()), 240)
            ));
        }
        serde_json::from_str(out.trim()).map_err(|e| {
            format!("`imp status --json` invalid JSON ({e}): {}", clip_text(out.trim(), 200))
        })
    }

    async fn verify_lead_waiting_for_provider(&self, bin: &Path) -> Result<Value, String> {
        let status = self.read_status_json(bin).await?;
        let triad = status.get("triad").ok_or("`imp status --json` missing `triad` object")?;
        if let Some(procs) = triad.get("processes").and_then(Value::as_array) {
            if let Some(agent) = procs.iter().find(|p| p["name"].as_str() == Some("agent")) {
                let running = agent["running"].as_bool() == Some(true);
                let ready = agent["ready"].as_bool() == Some(true);
                let restarts = agent["restarts"].as_u64().unwrap_or(0);
                if !running || !ready || restarts != 0 {
                    return Err(format!(
                        "proc agent unhealthy on zero-config boot: running={running} ready={ready} restarts={restarts}"
                    ));
                }
            }
        }
        let lead = triad
            .get("lead")
            .filter(|v| v.is_object())
            .ok_or("`imp status --json` missing `triad.lead` object")?;
        let state = lead["state"].as_str().unwrap_or("");
        if state != "waiting_for_provider" {
            return Err(format!("expected triad.lead.state=waiting_for_provider, got {lead}"));
        }
        let reason = lead["reason"].as_str().map(str::trim).unwrap_or("");
        if reason.is_empty() {
            return Err(format!("triad.lead.reason must be non-empty when waiting: {lead}"));
        }
        Ok(lead.clone())
    }

    async fn wait_for_live_lead_agent(
        &mut self,
        bin: &Path,
        ui_url: &str,
        timeout: Duration,
    ) -> Result<Value, String> {
        let deadline = Instant::now() + timeout.max(Duration::from_secs(1));
        loop {
            if self.cancel.is_cancelled() {
                return Err("cancelled while waiting for live lead agent".to_string());
            }
            match self.probe_live_lead_once(bin, ui_url).await {
                Ok(receipt) => return Ok(receipt),
                Err((err, fatal)) => {
                    if fatal || Instant::now() >= deadline {
                        return Err(err);
                    }
                }
            }
            tokio::time::sleep(LEAD_POLL_INTERVAL).await;
        }
    }

    async fn probe_live_lead_once(
        &mut self,
        bin: &Path,
        ui_url: &str,
    ) -> Result<Value, (String, bool)> {
        let status = self.read_status_json(bin).await.map_err(|e| (e, false))?;
        let Some(lead) = status.pointer("/triad/lead").filter(|v| v.is_object()) else {
            return Err(("`imp status --json` missing `triad.lead` object".to_string(), true));
        };
        let state = lead["state"].as_str().unwrap_or("");
        if state == "degraded" {
            return Err((format!("triad.lead entered degraded state: {lead}"), false));
        }
        if state != "ready" {
            return Err((format!("expected triad.lead.state=ready, got {lead}"), false));
        }
        let Some(pid) = lead["pid"].as_u64().and_then(|p| u32::try_from(p).ok()) else {
            return Err((format!("triad.lead missing valid pid: {lead}"), false));
        };
        if !is_pid_alive(pid) {
            return Err((format!("triad.lead pid {pid} is not alive"), false));
        }
        self.guard.track_imp_pid(pid);

        let resp = self
            .http
            .post(format!("{ui_url}/stores/primary/api/v1/query"))
            .header("origin", ui_url)
            .header("sec-fetch-site", "same-origin")
            .json(&json!({ "op": "tagged_page", "query": { "tag": "actor", "limit": 50 } }))
            .send()
            .await
            .map_err(|e| (format!("query State actors failed: {e}"), false))?;
        if !resp.status().is_success() {
            return Err((
                format!("query State actors returned HTTP {}", resp.status().as_u16()),
                false,
            ));
        }
        let body: Value = resp
            .json()
            .await
            .map_err(|e| (format!("decode State actors response: {e}"), false))?;
        let items = body
            .pointer("/result/items")
            .and_then(Value::as_array)
            .ok_or_else(|| (format!("State actors query missing result.items: {body}"), false))?;
        let Some(node) = items
            .iter()
            .filter_map(|it| it.get("node"))
            .find(|n| n["id"].as_str() == Some("agent:lead"))
        else {
            return Err(("State actors missing `agent:lead` node".to_string(), false));
        };
        if node["deleted"].as_bool() == Some(true) {
            return Err(("State actor `agent:lead` is marked deleted".to_string(), false));
        }
        let tags: Vec<String> = node["tags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
        if !tags.iter().any(|t| t == "actor")
            || !tags.iter().any(|t| t == "role:lead")
            || tags.iter().any(|t| t == "offline")
        {
            return Err((
                format!("State actor `agent:lead` not online with role:lead (tags={tags:?})"),
                false,
            ));
        }
        Ok(json!({ "lead": lead, "actor_tags": tags }))
    }

    async fn run_stage3_teardown_restart(&mut self) -> bool {
        let t0 = Instant::now();
        let mut failures = Vec::new();
        let mut notes = Vec::new();
        let Some(port) = self.ui_port else {
            self.push_skipped(OssStageId::TeardownRestart, "Stage 2 did not establish a UI port");
            return false;
        };
        let prev_store_port = self.store_port;
        let prev_boot_id = self.last_boot_id.clone();
        let pre_auth_sha = file_sha_opt(&self.guard.env.store_auth_path);
        let pre_cfg_sha = file_sha_opt(&self.guard.env.config_path);
        let pre_store_exists = self.guard.env.store_path.is_file();

        let td = self
            .guard
            .teardown_imp(self.capabilities.has_down, self.cfg.teardown_grace, &self.cancel)
            .await;
        if let Some(ref err) = td.command_error {
            failures.push(format!("teardown command error ({}): {err}", td.method.as_str()));
        }
        if !td.supervisor_exited_cleanly {
            failures.push(format!("supervisor did not exit cleanly via {}", td.method.as_str()));
        }
        if !td.orphan_pids.is_empty() {
            failures.push(format!(
                "detected {} orphan process(es) after teardown: {:?} (force-killed)",
                td.orphan_pids.len(),
                td.orphan_pids
            ));
        }
        if !td.unreaped_pids.is_empty() {
            failures.push(format!("failed to reap orphan PID(s): {:?}", td.unreaped_pids));
        }

        let ui_port_released = wait_for_port_released(port, PORT_RELEASE_TIMEOUT).await;
        if !ui_port_released {
            failures.push(format!("UI TCP port 127.0.0.1:{port} was not released after teardown"));
        }
        let store_port_released = match prev_store_port {
            Some(sp) => {
                let ok = wait_for_port_released(sp, PORT_RELEASE_TIMEOUT).await;
                if !ok {
                    failures.push(format!("store TCP port 127.0.0.1:{sp} was not released after teardown"));
                }
                Some(ok)
            }
            None => None,
        };

        let td_ok = failures.is_empty();
        let reboot = match self.boot_imp_up(port).await {
            Ok(b) => b,
            Err(e) => {
                failures.push(format!("restart `imp up --port {port}` failed: {e}"));
                self.stages.push(OssStageReceipt {
                    id: OssStageId::TeardownRestart,
                    status: OssStageStatus::Failed,
                    elapsed_ms: elapsed_ms(t0),
                    summary: format!(
                        "teardown via {} {}, restart failed",
                        td.method.as_str(),
                        if td_ok { "succeeded" } else { "had errors" }
                    ),
                    failures,
                    notes,
                    details: Some(json!({
                        "teardown": td,
                        "ui_port_released": ui_port_released,
                        "store_port_released": store_port_released,
                    })),
                });
                return false;
            }
        };

        let post_auth_sha = file_sha_opt(&self.guard.env.store_auth_path);
        let post_cfg_sha = file_sha_opt(&self.guard.env.config_path);
        let post_store_exists = self.guard.env.store_path.is_file();
        if pre_store_exists && !post_store_exists {
            failures.push("store.db disappeared across restart".to_string());
        }
        if pre_auth_sha.is_some() && pre_auth_sha != post_auth_sha {
            failures.push(
                "store_auth.toml changed or disappeared across restart (expected stable loopback auth)"
                    .to_string(),
            );
        }
        if let (Some(ref a), Some(ref b)) = (&pre_cfg_sha, &post_cfg_sha) {
            if a != b {
                notes.push("config.toml digest changed during restart".to_string());
            }
        }
        if let (Some(ref a), Some(ref b)) = (&prev_boot_id, &reboot.boot_id) {
            if a == b {
                failures.push(format!("/readyz boot_id did not change across restart ({a})"));
            }
        }

        // Restarting with the persisted configured `config.toml` must relaunch `lead` and
        // re-register `agent:lead` online (clearing `offline`, retaining `role:lead`).
        let bin = self.guard.env.installed_imp_bin.clone();
        let mut lead_restart_json = Value::Null;
        match self
            .wait_for_live_lead_agent(&bin, &reboot.ui_url, self.remaining(LEAD_READY_TIMEOUT))
            .await
        {
            Ok(v) => lead_restart_json = v,
            Err(e) => failures.push(format!("post-restart lead check: {e}")),
        }

        let mut browser_json = Value::Null;
        if self.cfg.skip_browser {
            notes.push("browser reload skipped (--skip-browser); verified /readyz & state files".to_string());
        } else {
            match self
                .run_cdp_phase(BrowserProbeMode::VerifyReload, "stage3_post_restart", BROWSER_RELOAD_TIMEOUT_MS)
                .await
            {
                Ok(rep) => {
                    failures.extend(rep.failures.iter().cloned());
                    browser_json = serde_json::to_value(&rep).unwrap_or(Value::Null);
                }
                Err(e) => failures.push(e),
            }
        }

        let status = if failures.is_empty() { OssStageStatus::Passed } else { OssStageStatus::Failed };
        self.stages.push(OssStageReceipt {
            id: OssStageId::TeardownRestart,
            status,
            elapsed_ms: elapsed_ms(t0),
            summary: format!(
                "method={} orphans={} port_released={} restarted=:{}",
                td.method.as_str(),
                td.orphan_pids.len(),
                ui_port_released,
                reboot.ui_port,
            ),
            failures,
            notes,
            details: Some(json!({
                "teardown": td,
                "ui_port_released": ui_port_released,
                "store_port_released": store_port_released,
                "store_auth_stable": pre_auth_sha == post_auth_sha,
                "store_db_present": post_store_exists,
                "prev_boot_id": prev_boot_id,
                "new_boot_id": reboot.boot_id,
                "lead_live": lead_restart_json,
                "browser": browser_json,
            })),
        });
        true
    }

    async fn run_stage4_upgrade_rollback(&mut self) {
        let t0 = Instant::now();
        let mut failures = Vec::new();
        let mut notes = Vec::new();
        let Some(port) = self.ui_port else {
            self.push_skipped(OssStageId::UpgradeRollback, "no live UI port from prior stages");
            return;
        };
        if !self.guard.is_imp_running() {
            self.push_skipped(OssStageId::UpgradeRollback, "`imp up` is not running");
            return;
        }

        let grammar = self.capabilities.upgrade_grammar;
        if grammar == UpgradeGrammar::Unknown {
            self.stages.push(OssStageReceipt {
                id: OssStageId::UpgradeRollback,
                status: OssStageStatus::Failed,
                elapsed_ms: elapsed_ms(t0),
                summary: "unrecognized `imp upgrade --help` grammar".to_string(),
                failures: vec!["expected `stage`/`apply`/`rollback` subcommands or `--rollback` flag".to_string()],
                notes,
                details: None,
            });
            return;
        }

        let env_for_cand = self.guard.env.clone();
        let explicit_upg = self.cfg.upgrade_bin.clone();
        let base_ver = self.imp_version.clone();
        let candidate = match tokio::task::spawn_blocking(move || {
            prepare_upgrade_candidate(&env_for_cand, explicit_upg.as_deref(), base_ver.as_deref())
        })
        .await
        .map_err(|e| format!("prepare vB candidate task failed: {e}"))
        .and_then(|r| r)
        {
            Ok(c) => c,
            Err(e) => {
                self.stages.push(OssStageReceipt {
                    id: OssStageId::UpgradeRollback,
                    status: OssStageStatus::Failed,
                    elapsed_ms: elapsed_ms(t0),
                    summary: "failed preparing vB candidate binary".to_string(),
                    failures: vec![e],
                    notes,
                    details: None,
                });
                return;
            }
        };
        if candidate.synthetic {
            notes.push("using synthetic distinct-version/SHA vB wrapper (pass --upgrade-bin for a separate binary)".to_string());
        }

        let prev_slot = read_slot_link(&self.guard.env.slots_dir.join("current"));
        let prev_slot_name = prev_slot.clone().unwrap_or_else(|| INITIAL_SLOT_ID.to_string());
        let state_dir_s = self.guard.env.state_dir.to_string_lossy().into_owned();
        let cand_s = candidate.bin_path.to_string_lossy().into_owned();
        let soak_s = self.cfg.soak_secs.to_string();
        let bin = self.guard.env.installed_imp_bin.clone();
        let base_url = format!("http://127.0.0.1:{port}");

        let mut canary_passed = None;
        let mut applied = false;
        match grammar {
            UpgradeGrammar::Subcommands => {
                let stage_args = [
                    "upgrade",
                    "stage",
                    "--data-dir",
                    &state_dir_s,
                    "--slot",
                    DEFAULT_UPGRADE_SLOT_ID,
                    "--bin",
                    &cand_s,
                    "--target-rev",
                    "oss-vb",
                    "--json",
                ];
                match self.run_imp_cli(&bin, &stage_args, &[("NO_COLOR", "1")], self.remaining(UPGRADE_CMD_TIMEOUT_MAX)).await {
                    Ok((0, stdout, _)) => match serde_json::from_str::<Value>(stdout.trim()) {
                        Ok(val) => {
                            let cp = val.get("canary_passed").and_then(Value::as_bool);
                            canary_passed = cp;
                            if cp != Some(true) {
                                failures.push(format!("`imp upgrade stage` reported canary_passed={cp:?}"));
                            } else if let Some(sdir) = val.get("staging_dir").and_then(Value::as_str) {
                                let apply_args = [
                                    "upgrade",
                                    "apply",
                                    "--data-dir",
                                    &state_dir_s,
                                    "--slot",
                                    DEFAULT_UPGRADE_SLOT_ID,
                                    "--staging-dir",
                                    sdir,
                                    "--soak-secs",
                                    &soak_s,
                                    "--json",
                                ];
                                match self.run_imp_cli(&bin, &apply_args, &[("NO_COLOR", "1")], self.remaining(UPGRADE_CMD_TIMEOUT_MAX)).await {
                                    Ok((0, _, _)) => applied = true,
                                    Ok((code, out, err)) => failures.push(format!(
                                        "`imp upgrade apply` exited {code}: {}",
                                        clip_text(&format!("{} {}", err.trim(), out.trim()), 400)
                                    )),
                                    Err(e) => failures.push(e),
                                }
                            } else {
                                failures.push("`imp upgrade stage --json` omitted `staging_dir`".to_string());
                            }
                        }
                        Err(e) => failures.push(format!("invalid `imp upgrade stage --json` output: {e}")),
                    },
                    Ok((code, out, err)) => failures.push(format!(
                        "`imp upgrade stage` exited {code}: {}",
                        clip_text(&format!("{} {}", err.trim(), out.trim()), 400)
                    )),
                    Err(e) => failures.push(e),
                }
            }
            UpgradeGrammar::UnifiedFlags => {
                let args = [
                    "upgrade",
                    "--data-dir",
                    &state_dir_s,
                    "--slot",
                    DEFAULT_UPGRADE_SLOT_ID,
                    "--bin",
                    &cand_s,
                    "--soak-secs",
                    &soak_s,
                    "--json",
                ];
                match self.run_imp_cli(&bin, &args, &[("NO_COLOR", "1")], self.remaining(UPGRADE_CMD_TIMEOUT_MAX)).await {
                    Ok((0, stdout, _)) => match serde_json::from_str::<Value>(stdout.trim()) {
                        Ok(val) => {
                            let cp = val.get("canary_passed").and_then(Value::as_bool);
                            canary_passed = cp;
                            if cp != Some(true) {
                                failures.push(format!(
                                    "`imp upgrade --json` reported canary_passed={cp:?}"
                                ));
                            }
                            applied = true;
                        }
                        Err(e) => {
                            failures.push(format!("invalid `imp upgrade --json` output: {e}"));
                        }
                    },
                    Ok((code, out, err)) => failures.push(format!(
                        "`imp upgrade` exited {code}: {}",
                        clip_text(&format!("{} {}", err.trim(), out.trim()), 400)
                    )),
                    Err(e) => failures.push(e),
                }
            }
            UpgradeGrammar::Unknown => {}
        }

        let mut post_upgrade_snap = None;
        let mut post_upgrade_browser = Value::Null;
        let mut post_rollback_snap = None;
        let mut post_rollback_browser = Value::Null;
        let mut rolled_back = false;

        if applied {
            if let Err(e) = self.probe_readyz(&base_url, self.remaining(BOOT_TIMEOUT_MAX)).await {
                failures.push(format!("post-upgrade /readyz failed: {e}"));
            }
            let cur = read_slot_link(&self.guard.env.slots_dir.join("current"));
            let lkg = read_slot_link(&self.guard.env.slots_dir.join("lkg"));
            if cur.as_deref() != Some(DEFAULT_UPGRADE_SLOT_ID) {
                failures.push(format!(
                    "post-upgrade slots/current={cur:?}, expected Some({DEFAULT_UPGRADE_SLOT_ID:?})"
                ));
            }
            if lkg.as_deref() != Some(prev_slot_name.as_str()) {
                failures.push(format!(
                    "post-upgrade slots/lkg={lkg:?}, expected Some({prev_slot_name:?})"
                ));
            }

            let snap = self
                .collect_split_brain_snapshot(
                    "post_upgrade",
                    Some(DEFAULT_UPGRADE_SLOT_ID),
                    false,
                    candidate.expected_marker.clone(),
                    candidate.expected_exe_override.clone(),
                    !candidate.synthetic,
                )
                .await;
            let found = detect_split_brain(&snap);
            for f in &found {
                failures.push(format!("split-brain [{}:{}]: {}", f.phase, f.kind.as_str(), f.message));
            }
            self.split_brain.extend(found);
            post_upgrade_snap = Some(snap);

            if !self.cfg.skip_browser {
                match self
                    .run_cdp_phase(BrowserProbeMode::VerifyReload, "stage4_post_upgrade", BROWSER_RELOAD_TIMEOUT_MS)
                    .await
                {
                    Ok(rep) => {
                        failures.extend(rep.failures.iter().cloned());
                        post_upgrade_browser = serde_json::to_value(&rep).unwrap_or(Value::Null);
                    }
                    Err(e) => failures.push(e),
                }
            }

            // Roll back vB -> vA.
            let rb_args: Vec<&str> = match grammar {
                UpgradeGrammar::Subcommands => vec![
                    "upgrade", "rollback", "--data-dir", &state_dir_s,
                    "--reason", "flywheel oss rollback check", "--json",
                ],
                UpgradeGrammar::UnifiedFlags => vec![
                    "upgrade", "--rollback", "--data-dir", &state_dir_s,
                    "--reason", "flywheel oss rollback check", "--json",
                ],
                UpgradeGrammar::Unknown => Vec::new(),
            };
            let mut restart_required = false;
            match self.run_imp_cli(&bin, &rb_args, &[("NO_COLOR", "1")], self.remaining(UPGRADE_CMD_TIMEOUT_MAX)).await {
                Ok((0, stdout, _)) => {
                    rolled_back = true;
                    match serde_json::from_str::<Value>(stdout.trim()) {
                        Ok(val) => {
                            restart_required = val
                                .get("supervisor_restart_required")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                        }
                        Err(e) => {
                            failures.push(format!("invalid upgrade rollback `--json` output: {e}"));
                        }
                    }
                }
                Ok((code, out, err)) => failures.push(format!(
                    "upgrade rollback exited {code}: {}",
                    clip_text(&format!("{} {}", err.trim(), out.trim()), 400)
                )),
                Err(e) => failures.push(e),
            }

            if rolled_back {
                let cur_after = read_slot_link(&self.guard.env.slots_dir.join("current"));
                if cur_after.as_deref() != Some(prev_slot_name.as_str()) {
                    failures.push(format!(
                        "post-rollback slots/current={cur_after:?}, expected Some({prev_slot_name:?})"
                    ));
                }
                let rb_snap = self
                    .collect_split_brain_snapshot(
                        "post_rollback",
                        Some(&prev_slot_name),
                        restart_required,
                        None,
                        None,
                        true,
                    )
                    .await;
                let needs_manual_restart = restart_required
                    || rb_snap.active_slot.as_deref() != Some(prev_slot_name.as_str());
                let rb_found = detect_split_brain(&rb_snap);
                for f in &rb_found {
                    failures.push(format!("split-brain [{}:{}]: {}", f.phase, f.kind.as_str(), f.message));
                }
                self.split_brain.extend(rb_found);
                post_rollback_snap = Some(rb_snap);

                if needs_manual_restart {
                    notes.push("restarting `imp up` after rollback to verify restored LKG slot boots cleanly".to_string());
                    let _ = self
                        .guard
                        .teardown_imp(self.capabilities.has_down, self.cfg.teardown_grace, &self.cancel)
                        .await;
                    if let Err(e) = self.boot_imp_up(port).await {
                        failures.push(format!("post-rollback LKG boot failed: {e}"));
                    }
                } else if let Err(e) = self.probe_readyz(&base_url, self.remaining(BOOT_TIMEOUT_MAX)).await {
                    failures.push(format!("post-rollback /readyz failed: {e}"));
                }

                if !self.cfg.skip_browser && self.guard.is_imp_running() {
                    match self
                        .run_cdp_phase(BrowserProbeMode::VerifyReload, "stage4_post_rollback", BROWSER_RELOAD_TIMEOUT_MS)
                        .await
                    {
                        Ok(rep) => {
                            failures.extend(rep.failures.iter().cloned());
                            post_rollback_browser = serde_json::to_value(&rep).unwrap_or(Value::Null);
                        }
                        Err(e) => failures.push(e),
                    }
                }
            }
        }

        let status = if failures.is_empty() { OssStageStatus::Passed } else { OssStageStatus::Failed };
        self.stages.push(OssStageReceipt {
            id: OssStageId::UpgradeRollback,
            status,
            elapsed_ms: elapsed_ms(t0),
            summary: format!(
                "grammar={grammar:?} canary={canary_passed:?} applied={applied} rolled_back={rolled_back} split_brain={}",
                self.split_brain.len(),
            ),
            failures,
            notes,
            details: Some(json!({
                "grammar": grammar,
                "synthetic_candidate": candidate.synthetic,
                "prev_slot": prev_slot,
                "canary_passed": canary_passed,
                "applied": applied,
                "rolled_back": rolled_back,
                "post_upgrade": post_upgrade_snap,
                "post_upgrade_browser": post_upgrade_browser,
                "post_rollback": post_rollback_snap,
                "post_rollback_browser": post_rollback_browser,
            })),
        });
    }

    async fn collect_split_brain_snapshot(
        &mut self,
        phase: &str,
        expected_slot: Option<&str>,
        supervisor_restart_required: bool,
        expected_triad_marker: Option<String>,
        expected_exe_override: Option<PathBuf>,
        check_slot_exe: bool,
    ) -> SplitBrainSnapshot {
        let cli_bin = self.guard.env.installed_imp_bin.clone();
        let current_link = self.guard.env.slots_dir.join("current");
        let slot_bin = current_link.join("bin").join("imp");
        let current_slot = read_slot_link(&current_link);

        let cli_for_hash = cli_bin.clone();
        let slot_for_hash = slot_bin.clone();
        let (cli_bin_sha256, slot_bin_sha256) = tokio::task::spawn_blocking(move || {
            (file_sha_opt(&cli_for_hash), file_sha_opt(&slot_for_hash))
        })
        .await
        .unwrap_or((None, None));
        let cli_is_symlink_to_slot = fs::symlink_metadata(&cli_bin)
            .is_ok_and(|m| m.file_type().is_symlink())
            && fs::canonicalize(&cli_bin).ok() == fs::canonicalize(&slot_bin).ok()
            && slot_bin.is_file();

        let cli_version = self.read_bin_version(&cli_bin).await;
        let slot_version = if slot_bin.is_file() {
            self.read_bin_version(&slot_bin).await
        } else {
            None
        };

        let status_resp: Option<SuperviseIpcResponse> =
            send_supervise_op(&self.guard.env.supervise_sock, "status", IPC_TIMEOUT)
                .await
                .ok()
                .filter(|r| r.ok);
        let ps_resp = self.guard.refresh_triad_pids().await;
        let active_slot = status_resp
            .as_ref()
            .and_then(|r| r.active_slot.clone())
            .or_else(|| ps_resp.as_ref().and_then(|r| r.active_slot.clone()));
        let procs = ps_resp
            .and_then(|r| r.processes)
            .or_else(|| status_resp.and_then(|r| r.processes))
            .unwrap_or_default();

        let running_triad = procs
            .into_iter()
            .filter(|p| p.running)
            .filter_map(|p| {
                let pid = p.pid?;
                Some(TriadProcObservation {
                    name: p.name,
                    pid,
                    exe: read_proc_exe(pid),
                    marker: read_proc_env_var(pid, ENV_OSS_SLOT_MARKER),
                })
            })
            .collect();

        // Only compare `/proc/<pid>/exe` when the slot binary is not a `#!` script (scripts
        // resolve `/proc/<pid>/exe` to their interpreter or `exec` target).
        let expected_triad_exe = if let Some(ov) = expected_exe_override {
            fs::canonicalize(&ov).ok().or(Some(ov))
        } else if check_slot_exe && !is_shebang_script(&slot_bin) {
            fs::canonicalize(&slot_bin).ok()
        } else {
            None
        };

        // On non-Linux hosts `/proc/<pid>/environ` is unavailable, so skip marker comparison.
        let effective_marker = if cfg!(target_os = "linux") {
            expected_triad_marker
        } else {
            None
        };

        SplitBrainSnapshot {
            phase: phase.to_string(),
            expected_slot: expected_slot.map(str::to_string),
            current_slot,
            active_slot,
            cli_bin_sha256,
            cli_version,
            cli_is_symlink_to_slot,
            slot_bin_sha256,
            slot_version,
            supervisor_restart_required,
            expected_triad_marker: effective_marker,
            expected_triad_exe,
            running_triad,
        }
    }

    async fn read_bin_version(&self, bin: &Path) -> Option<String> {
        self.run_imp_cli(bin, &["--version"], &[("NO_COLOR", "1")], Duration::from_secs(10))
            .await
            .ok()
            .filter(|(code, _, _)| *code == 0)
            .and_then(|(_, out, _)| out.lines().next().map(|l| l.trim().to_string()))
            .filter(|s| !s.is_empty())
    }

    fn push_skipped(&mut self, id: OssStageId, reason: &str) {
        self.stages.push(OssStageReceipt {
            id,
            status: OssStageStatus::Skipped,
            elapsed_ms: 0,
            summary: reason.to_string(),
            failures: Vec::new(),
            notes: Vec::new(),
            details: None,
        });
    }

    async fn run_stage5_cleanup(&mut self) -> CleanupOutcome {
        let t0 = Instant::now();
        let mut failures = Vec::new();
        let mut notes = Vec::new();
        let outcome = self
            .guard
            .shutdown_all(self.capabilities.has_down, self.cfg.teardown_grace)
            .await;

        if !outcome.remaining_imp_pids.is_empty() {
            failures.push(format!("lingering imp PID(s) after cleanup: {:?}", outcome.remaining_imp_pids));
        }
        if !outcome.remaining_chrome_pids.is_empty() {
            failures.push(format!("lingering Chromium PID(s) after cleanup: {:?}", outcome.remaining_chrome_pids));
        }
        let mut port_released = None;
        if let Some(port) = self.ui_port {
            let ok = wait_for_port_released(port, PORT_RELEASE_TIMEOUT).await;
            port_released = Some(ok);
            if !ok {
                failures.push(format!("UI port 127.0.0.1:{port} still bound after cleanup"));
            }
        }
        if self.cfg.keep_tmp {
            if let Some(ref kept) = outcome.kept_tmp_dir {
                notes.push(format!("kept sandbox dir (--keep-tmp): {}", kept.display()));
            }
        } else if !outcome.tmp_dir_removed {
            failures.push(format!(
                "sandbox temp dir was not removed: {}",
                self.guard.env.root_dir.display()
            ));
        }

        let status = if failures.is_empty() { OssStageStatus::Passed } else { OssStageStatus::Failed };
        self.stages.push(OssStageReceipt {
            id: OssStageId::Cleanup,
            status,
            elapsed_ms: elapsed_ms(t0),
            summary: format!(
                "imp_left={} chrome_left={} port_released={:?} tmp_removed={}",
                outcome.remaining_imp_pids.len(),
                outcome.remaining_chrome_pids.len(),
                port_released,
                outcome.tmp_dir_removed,
            ),
            failures,
            notes,
            details: Some(json!({ "cleanup": outcome, "port_released": port_released })),
        });
        outcome
    }
}

fn prepare_upgrade_candidate(
    env: &IsolatedOssEnv,
    explicit_bin: Option<&Path>,
    base_version_line: Option<&str>,
) -> Result<CandidateSpec, String> {
    if let Some(src) = explicit_bin {
        let dst = env.candidates_dir.join("imp-vb");
        copy_executable(src, &dst)?;
        return Ok(CandidateSpec {
            bin_path: dst,
            synthetic: false,
            expected_marker: None,
            expected_exe_override: None,
        });
    }

    let backing = env.candidates_dir.join("imp-vb-backing");
    copy_executable(&env.installed_imp_bin, &backing)?;
    let base_tok = base_version_line
        .and_then(|l| l.split_whitespace().last())
        .filter(|s| !s.is_empty())
        .unwrap_or("0.0.0");
    let vb_version = format!("{base_tok}+oss-vb");
    let build_info = serde_json::to_string(&json!({
        "name": "imp",
        "version": vb_version,
        "build_rev": "oss-vb",
    }))
    .map_err(|e| format!("serialize synthetic build-info: {e}"))?;
    let wrapper = env.candidates_dir.join("imp-vb");
    let script = format!(
        "#!/bin/sh\n\
         set -eu\n\
         if [ \"$#\" -eq 1 ] && [ \"$1\" = \"--version\" ]; then\n\
           printf 'imp %s\\n' {ver}\n\
           exit 0\n\
         fi\n\
         if [ \"$#\" -eq 1 ] && [ \"$1\" = \"--build-info\" ]; then\n\
           printf '%s\\n' {bi}\n\
           exit 0\n\
         fi\n\
         export {marker_key}={marker_val}\n\
         exec {backing} \"$@\"\n",
        ver = shell_single_quote(&vb_version),
        bi = shell_single_quote(&build_info),
        marker_key = ENV_OSS_SLOT_MARKER,
        marker_val = SYNTHETIC_VB_MARKER,
        backing = shell_single_quote(&backing.to_string_lossy()),
    );
    fs::write(&wrapper, script)
        .map_err(|e| format!("write synthetic vB wrapper '{}': {e}", wrapper.display()))?;
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("chmod synthetic vB wrapper: {e}"))?;

    let expected_exe_override = if is_shebang_script(&backing) {
        None
    } else {
        Some(backing)
    };
    Ok(CandidateSpec {
        bin_path: wrapper,
        synthetic: true,
        expected_marker: Some(SYNTHETIC_VB_MARKER.to_string()),
        expected_exe_override,
    })
}

fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn is_shebang_script(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    let mut buf = [0u8; 2];
    f.read_exact(&mut buf).is_ok() && buf == *b"#!"
}

fn read_slot_link(path: &Path) -> Option<String> {
    fs::read_link(path)
        .ok()
        .and_then(|t| t.file_name().map(|n| n.to_string_lossy().into_owned()))
}

fn file_sha_opt(path: &Path) -> Option<String> {
    if !path.is_file() {
        return None;
    }
    sha256_file(path).ok().map(|(hex, _)| hex)
}

fn elapsed_ms(since: Instant) -> u64 {
    since.elapsed().as_millis().try_into().unwrap_or(u64::MAX)
}

fn clip_text(s: &str, max_chars: usize) -> String {
    let compact: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() <= max_chars {
        compact
    } else {
        let mut out: String = compact.chars().take(max_chars).collect();
        out.push_str("...");
        out
    }
}

async fn wait_for_shutdown_signal() {
    let ctrl_c = tokio::signal::ctrl_c();
    match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        Ok(mut sigterm) => {
            tokio::select! {
                _ = ctrl_c => {}
                _ = sigterm.recv() => {}
            }
        }
        Err(_) => {
            let _ = ctrl_c.await;
        }
    }
}

/// Runs the complete five-stage isolated OSS dogfood loop, trapping `SIGINT`/`SIGTERM` so Stage 5
/// cleanup and the RAII [`OssSandboxGuard`] always reap spawned processes before returning.
pub async fn run_oss_loop(cfg: OssLoopConfig) -> Result<OssLoopReport, String> {
    let cancel = CancellationToken::new();
    let sig_cancel = cancel.clone();
    let sig_task = tokio::spawn(async move {
        tokio::select! {
            _ = wait_for_shutdown_signal() => sig_cancel.cancel(),
            _ = sig_cancel.cancelled() => {}
        }
    });
    let res = run_oss_loop_with_cancel(cfg, cancel.clone()).await;
    cancel.cancel();
    sig_task.abort();
    res
}

/// Runs the five-stage isolated OSS dogfood loop using a caller-supplied [`CancellationToken`].
pub async fn run_oss_loop_with_cancel(
    cfg: OssLoopConfig,
    cancel: CancellationToken,
) -> Result<OssLoopReport, String> {
    let started = Instant::now();
    let cwd = std::env::current_dir().map_err(|e| format!("current_dir: {e}"))?;
    let imp_bin = resolve_oss_imp_bin(cfg.imp_bin.as_deref(), &cwd)?;
    let toolchain = if cfg.skip_browser {
        None
    } else {
        let chrome = cfg.chrome_bin.clone();
        Some(
            tokio::task::spawn_blocking(move || resolve_browser_toolchain(chrome.as_deref()))
                .await
                .map_err(|e| format!("resolve browser toolchain: {e}"))??,
        )
    };

    let guard = OssSandboxGuard::create(cfg.keep_tmp, cfg.out_dir.as_deref())?;
    let src_imp = imp_bin.clone();
    let env_for_copy = guard.env.clone();
    tokio::task::spawn_blocking(move || env_for_copy.install_imp_binary(&src_imp))
        .await
        .map_err(|e| format!("install imp binary task failed: {e}"))??;

    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(HTTP_REQ_TIMEOUT)
        .build()
        .map_err(|e| format!("build HTTP client: {e}"))?;

    let deadline = started + cfg.timeout.max(Duration::from_secs(5));
    let mut ctx = LoopCtx {
        cfg: cfg.clone(),
        guard,
        http,
        cancel: cancel.clone(),
        deadline,
        toolchain,
        capabilities: CliCapabilities::default(),
        imp_version: None,
        ui_port: None,
        store_port: None,
        last_boot_id: None,
        toggled_provider: None,
        screenshots: Vec::new(),
        split_brain: Vec::new(),
        stages: Vec::new(),
    };

    let run_stages = async {
        ctx.run_stage1_cli_surface().await;
        if ctx.cancel.is_cancelled() {
            return;
        }
        let booted = ctx.run_stage2_fresh_bring_up().await;
        if ctx.cancel.is_cancelled() {
            return;
        }
        if !booted {
            ctx.push_skipped(OssStageId::TeardownRestart, "skipped because Stage 2 failed to boot");
            ctx.push_skipped(OssStageId::UpgradeRollback, "skipped because Stage 2 failed to boot");
            return;
        }
        let restarted = ctx.run_stage3_teardown_restart().await;
        if ctx.cancel.is_cancelled() {
            return;
        }
        if !restarted {
            ctx.push_skipped(OssStageId::UpgradeRollback, "skipped because Stage 3 failed to restart");
            return;
        }
        ctx.run_stage4_upgrade_rollback().await;
    };

    let mut timed_out = false;
    tokio::select! {
        _ = run_stages => {}
        _ = cancel.cancelled() => {}
        _ = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {
            timed_out = true;
        }
    }
    let cancelled = cancel.is_cancelled();
    let cleanup = ctx.run_stage5_cleanup().await;

    let mut failures = Vec::new();
    for s in &ctx.stages {
        for f in &s.failures {
            failures.push(format!("{}: {f}", s.id.label()));
        }
    }
    if cancelled {
        failures.push("run cancelled by signal or caller".to_string());
    }
    if timed_out {
        failures.push(format!(
            "run exceeded overall timeout of {:.1}s",
            cfg.timeout.max(Duration::from_secs(5)).as_secs_f64()
        ));
    }
    let passed = !cancelled
        && !timed_out
        && ctx.stages.len() == 5
        && ctx.stages.iter().all(|s| s.status == OssStageStatus::Passed);

    Ok(OssLoopReport {
        schema_version: OSS_REPORT_SCHEMA_VERSION,
        passed,
        cancelled,
        timed_out,
        imp_bin,
        imp_version: ctx.imp_version,
        upgrade_bin: cfg.upgrade_bin,
        browser_enabled: !cfg.skip_browser,
        ui_port: ctx.ui_port,
        total_elapsed_ms: elapsed_ms(started),
        capabilities: ctx.capabilities,
        stages: ctx.stages,
        split_brain_findings: ctx.split_brain,
        screenshots: ctx.screenshots,
        kept_tmp_dir: cleanup.kept_tmp_dir,
        sandbox_removed: cleanup.tmp_dir_removed,
        failures,
    })
}
