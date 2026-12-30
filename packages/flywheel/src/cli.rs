//! OSS `imp flywheel` / `impromptu-flywheel` CLI surface and reusable subcommand args shared with
//! downstream adapters (zero policy in `imp/`).

use crate::capture::{
    parse_capture_paths, parse_capture_viewports, run_script_capture, OssCaptureConfig,
    DEFAULT_CAPTURE_PATHS, DEFAULT_CAPTURE_TIMEOUT_SECS, DEFAULT_CAPTURE_VIEWPORTS,
};
use crate::config::UiFastLaneMode;
use crate::diff_stat::{
    collect_vcs_diff_stat, format_diff_stat_text, DiffStatOutput, VcsDiffOptions,
};
use crate::lkg::{
    inspect_lkg_manifest_summary, promote_binaries_with_lkg,
    restore_from_lkg_with_profile, restore_manual_rollback_from_lkg_with_profile, LkgPromoteSpec,
    LkgRestoreOptions, OSS_LKG_PROFILE,
};
use crate::prewarm::{
    PrewarmPoolConfig, PrewarmedWorkspacePool, VcsPrewarmOps, DEFAULT_PREWARM_LOCK_TIMEOUT,
    DEFAULT_PREWARM_TTL_SECS,
};
use crate::proof_receipt::{
    current_epoch_secs, CheckRunRecord, CheckSpec, CheckSuiteSpec, ProofBeginOutcome,
    ProofReceiptStore, ProofRejectReason, ProofRunOutcome, ToolEnvSpec, WorkspaceProofTarget,
    DEFAULT_PROOF_RECEIPT_MAX_AGE_SECS, ENV_PROOF_CACHE_DIR, ENV_PROOF_MAX_AGE_SECS,
};
use crate::tree_digest::{
    compute_repo_tree_digest, compute_tree_digest_for_roots, TreeDigestOptions,
};
use crate::ui_assets::{DEFAULT_PLUGIN_ROOT_PREFIXES, UI_ASSETS_ROOT_ENV};
use crate::ui_fast::{
    format_ui_fast_receipt_text, parse_ui_fast_paths, parse_ui_fast_viewports, run_ui_fast,
    UiFastConfig, UiFastReceipt, DEFAULT_UI_FAST_PATHS, DEFAULT_UI_FAST_TIMEOUT_SECS,
    DEFAULT_UI_FAST_VIEWPORTS,
};
use crate::ui_lane::{
    build_overlay_patch, execute_ui_lane_run, probe_overlay_assets_and_readyz, OverlayPatchInput,
    UiLaneRunRequest,
};
use crate::ui_overlay::{
    UiOverlayConfig, UiOverlayStack, DEFAULT_OVERLAY_TTL, MAX_OVERLAY_SOURCE_LINES,
};
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// OSS `imp flywheel` / `impromptu-flywheel` CLI surface.
#[derive(Debug, Parser)]
#[command(
    name = "imp flywheel",
    about = "OSS fast-landing flywheel commands (diff-stat, ui-fast, ui-lane, ui-overlay, prewarm, capture, tree-digest, proof, lkg, oss)"
)]
pub struct FlywheelCli {
    #[command(subcommand)]
    pub command: FlywheelSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum FlywheelSubcommand {
    /// Collect and classify a portable `git` or `jj` diff-stat report.
    DiffStat(FlywheelDiffStatArgs),
    /// Run one-shot, lock-free ephemeral UI build, typecheck, tests, and CDP capture.
    UiFast(FlywheelUiFastArgs),
    /// Run Option A (`express`) or Option B (`optimistic`) UI fast-deploy lane.
    UiLane(FlywheelUiLaneArgs),
    /// Inspect or mutate a `UiOverlayStack` above `IMP_UI_ASSETS_ROOT`.
    UiOverlay(FlywheelUiOverlayArgs),
    /// Manage a pre-warmed `@HEAD` workspace pool.
    Prewarm(FlywheelPrewarmArgs),
    /// Capture deterministic headless Chrome/Chromium CDP screenshots and write `capture_report.json`.
    Capture(FlywheelCaptureArgs),
    /// Compute a deterministic SHA-256 `TreeDigest` over a workspace tree.
    TreeDigest(FlywheelTreeDigestArgs),
    /// Check, run-with-dedup, or prune `TreeDigest`-bound `ProofReceipt` entries.
    Proof(FlywheelProofArgs),
    /// Portable verified `.lkg` binary/asset promote, rollback, and status.
    Lkg(FlywheelLkgArgs),
    /// Run the read-only rolling Task Cycle-Time health check against a local SQLite `store.db`.
    CycleTimeHealth(FlywheelCycleTimeHealthArgs),
    /// Run the read-only HTTP + headless CDP UI First-Element & View-Transition Latency probe.
    UiLatencyHealth(FlywheelUiLatencyHealthArgs),
    /// Run the advisory, watermarked ecosystem release & new-project idea-sweep audit on demand.
    EcosystemAudit(FlywheelEcosystemAuditArgs),
    /// Validate and audit the canonical Feature Map manifest, or sweep findings into a Store.
    FeatureMap(FlywheelFeatureMapArgs),
    /// Run the isolated-HOME, ephemeral-port end-to-end OSS dogfood loop (CLI, CDP, restart, upgrade/rollback).
    Oss(FlywheelOssArgs),
}

#[derive(Debug, Clone, Args)]
pub struct FlywheelOssArgs {
    /// Explicit OSS `imp` executable to test (defaults to `IMP_BIN`, local target, or `PATH`).
    #[arg(long = "imp-bin", value_name = "PATH")]
    pub imp_bin: Option<PathBuf>,
    /// Optional distinct `vB` candidate `imp` executable for Stage 4 upgrade/rollback.
    #[arg(long = "upgrade-bin", value_name = "PATH")]
    pub upgrade_bin: Option<PathBuf>,
    /// Explicitly require headless Chromium CDP checks (enabled by default).
    #[arg(long = "headless-chrome", conflicts_with = "skip_browser")]
    pub headless_chrome: bool,
    /// Skip headless Chromium CDP checks (for CI hosts without Chromium/Node >= 22).
    #[arg(long = "skip-browser", conflicts_with = "headless_chrome")]
    pub skip_browser: bool,
    /// Explicit Chromium/Chrome executable path.
    #[arg(long, value_name = "PATH")]
    pub chrome: Option<PathBuf>,
    /// Optional output directory to retain CDP screenshots even when `--keep-tmp` is omitted.
    #[arg(long, value_name = "DIR")]
    pub out: Option<PathBuf>,
    /// Preserve the isolated temporary sandbox directory after tearing down all processes.
    #[arg(long = "keep-tmp")]
    pub keep_tmp: bool,
    /// Overall timeout in seconds for Stages 1-4 (cleanup always runs afterward).
    #[arg(long = "timeout-secs", default_value_t = crate::oss::DEFAULT_OSS_TIMEOUT_SECS)]
    pub timeout_secs: u64,
    /// Post-swap health soak duration in seconds forwarded to `imp upgrade`.
    #[arg(long = "soak-secs", default_value_t = crate::oss::DEFAULT_OSS_SOAK_SECS)]
    pub soak_secs: u64,
    /// Emit machine-readable JSON report.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct FlywheelFeatureMapArgs {
    /// Optional `config.toml` path (loads `[[plugins.flywheel.sources]]` / `[[flywheel.sources]]`).
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Optional Store path or URI for idempotent `feature_map` binding intake and auto-resolve.
    #[arg(long)]
    pub store: Option<String>,
    /// Repository root used to resolve relative manifest and feature paths (defaults to `.`).
    #[arg(long)]
    pub root: Option<PathBuf>,
    /// Base Feature Map TOML path (defaults to `specs/feature-map.toml`).
    #[arg(long)]
    pub manifest: Option<PathBuf>,
    /// Additional Feature Map overlay TOML path(s) to merge (repeatable).
    #[arg(long = "overlay")]
    pub overlays: Vec<PathBuf>,
    /// Flywheel source ID (defaults to `feature_map`).
    #[arg(long)]
    pub source_id: Option<String>,
    /// Fail with a non-zero exit status if schema validation fails or any `stale_path` exists.
    #[arg(long)]
    pub check: bool,
    /// Fail with a non-zero exit status if any Feature Map gap finding exists.
    #[arg(long)]
    pub fail_on_gaps: bool,
    /// Preview findings with strictly zero Store writes (implied when `--store` is omitted).
    #[arg(long)]
    pub dry_run: bool,
    /// Print resolved Flywheel sources and supported source kinds without sweeping.
    #[arg(long)]
    pub list_sources: bool,
    /// Emit machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum EcosystemAuditModeArg {
    All,
    Releases,
    NewProjects,
}

#[derive(Debug, Clone, Args)]
pub struct FlywheelEcosystemAuditArgs {
    /// Optional `config.toml` path (loads `[plugins.flywheel.ecosystem_audit]` / `[flywheel.ecosystem_audit]`).
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Optional Store path or URI for persisting watermarks and advisory findings.
    #[arg(long)]
    pub store: Option<String>,
    /// Filter to a single sweep mode (`all`, `releases`, or `new-projects`).
    #[arg(long, value_enum, default_value_t = EcosystemAuditModeArg::All)]
    pub mode: EcosystemAuditModeArg,
    /// Filter to a single watchlist source ID.
    #[arg(long)]
    pub source: Option<String>,
    /// Override `max_items_per_sweep` (`1..=200`).
    #[arg(long)]
    pub max_items: Option<usize>,
    /// Preview findings with strictly zero Store writes (implied when `--store` is omitted).
    #[arg(long)]
    pub dry_run: bool,
    /// Bypass active per-source `Retry-After` backoff windows.
    #[arg(long)]
    pub force: bool,
    /// Print the resolved effective watchlist without performing any network requests.
    #[arg(long)]
    pub list_sources: bool,
    /// Emit machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct FlywheelCycleTimeHealthArgs {
    /// Path to the local SQLite `store.db` (opened strictly read-only).
    #[arg(long)]
    pub store: PathBuf,
    /// Emit canonical `HealthReport` JSON output.
    #[arg(long)]
    pub json: bool,
    /// Extra `builtin:cycle_time_health` flags (e.g. `--window-hours 24 --verifier-pattern ...`).
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub extra: Vec<String>,
}

#[derive(Debug, Clone, Args)]
pub struct FlywheelUiLatencyHealthArgs {
    /// Emit canonical `HealthReport` JSON output.
    #[arg(long)]
    pub json: bool,
    /// `builtin:ui_latency_health` flags (e.g. `--url http://127.0.0.1:8080 --warm-samples 2`).
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub extra: Vec<String>,
}

#[derive(Debug, Clone, Args)]
pub struct FlywheelDiffStatArgs {
    /// Repository root directory (defaults to current working directory).
    #[arg(long)]
    pub root: Option<PathBuf>,
    /// Optional VCS revision/commit (defaults to `@` for `jj`, working tree vs `HEAD` for `git`).
    #[arg(long)]
    pub rev: Option<String>,
    /// Emit machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
    /// Emit the strict `{ change_id, snapshot_hash, files }` wire JSON for `review_fast_track`.
    #[arg(long)]
    pub wire: bool,
}

#[derive(Debug, Clone, Args)]
pub struct FlywheelUiFastArgs {
    /// Repository root directory (defaults to current working directory).
    #[arg(long)]
    pub root: Option<PathBuf>,
    /// Optional VCS revision/commit (defaults to working tree / `@`).
    #[arg(long)]
    pub rev: Option<String>,
    /// Comma-separated UI routes to capture (each starting with `/`).
    #[arg(long, default_value = DEFAULT_UI_FAST_PATHS)]
    pub paths: String,
    /// Comma-separated `WxH` browser viewports to capture.
    #[arg(long, default_value = DEFAULT_UI_FAST_VIEWPORTS)]
    pub viewports: String,
    /// Directory for captured PNG screenshots (defaults to a fresh temp directory).
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// Explicit `imp` executable for the isolated ephemeral UI server.
    #[arg(long)]
    pub imp_bin: Option<PathBuf>,
    /// Explicit Chrome/Chromium executable for headless CDP capture.
    #[arg(long)]
    pub chrome: Option<PathBuf>,
    /// Overall wall-clock timeout in seconds.
    #[arg(long, default_value_t = DEFAULT_UI_FAST_TIMEOUT_SECS)]
    pub timeout_secs: u64,
    /// Emit compact machine-readable JSON receipt.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum UiLaneModeArg {
    Express,
    Optimistic,
}

impl From<UiLaneModeArg> for UiFastLaneMode {
    fn from(m: UiLaneModeArg) -> Self {
        match m {
            UiLaneModeArg::Express => UiFastLaneMode::Express,
            UiLaneModeArg::Optimistic => UiFastLaneMode::Optimistic,
        }
    }
}

/// Shared `ui-lane` CLI arguments (without `--json`, so parents with global `--json` can embed it).
#[derive(Debug, Clone, Args)]
pub struct UiLaneArgs {
    /// Fast lane mode: `express` (Option A) or `optimistic` (Option B live overlay).
    #[arg(long, value_enum, default_value_t = UiLaneModeArg::Express)]
    pub mode: UiLaneModeArg,
    /// Stable task/patch identifier.
    #[arg(long)]
    pub task: String,
    /// Repository or workspace root (defaults to current working directory).
    #[arg(long)]
    pub root: Option<PathBuf>,
    /// Optional VCS revision/commit (defaults to working tree / `@`).
    #[arg(long)]
    pub rev: Option<String>,
    /// Comma-separated UI routes to capture.
    #[arg(long, default_value = DEFAULT_UI_FAST_PATHS)]
    pub paths: String,
    /// Comma-separated `WxH` viewports to capture.
    #[arg(long, default_value = DEFAULT_UI_FAST_VIEWPORTS)]
    pub viewports: String,
    /// Directory for captured PNG screenshots.
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// Explicit UI server binary for the isolated ephemeral server.
    #[arg(long)]
    pub server_bin: Option<PathBuf>,
    /// Explicit Chrome/Chromium binary for headless CDP capture.
    #[arg(long)]
    pub chrome: Option<PathBuf>,
    /// Live `IMP_UI_ASSETS_ROOT` path (required for `--mode optimistic` unless env/default is set).
    #[arg(long)]
    pub overlay_root: Option<PathBuf>,
    /// Pinned base revision for `--mode optimistic` (defaults to current overlay stack base).
    #[arg(long)]
    pub base_rev: Option<String>,
    /// Overlay patch TTL in seconds (`1..=7200`).
    #[arg(long, default_value_t = DEFAULT_OVERLAY_TTL.as_secs())]
    pub ttl_secs: u64,
    /// Maximum changed `.css`/`.ts` source lines for optimistic overlay (`1..=80`).
    #[arg(long, default_value_t = MAX_OVERLAY_SOURCE_LINES)]
    pub max_source_lines: usize,
    /// Optional live server base URL whose `/readyz` is probed after overlay swap.
    #[arg(long)]
    pub health_url: Option<String>,
    /// Optional file containing a bearer token for `/readyz` (never pass secrets in argv).
    #[arg(long)]
    pub auth_token_file: Option<PathBuf>,
    /// Optional already-uploaded draft change reference.
    #[arg(long)]
    pub change_ref: Option<String>,
    /// Overall wall-clock timeout in seconds.
    #[arg(long, default_value_t = DEFAULT_UI_FAST_TIMEOUT_SECS)]
    pub timeout_secs: u64,
}

#[derive(Debug, Clone, Args)]
pub struct FlywheelUiLaneArgs {
    #[command(flatten)]
    pub inner: UiLaneArgs,
    /// Emit machine-readable JSON receipt.
    #[arg(long)]
    pub json: bool,
}

/// Shared `ui-overlay` CLI arguments (without `--json`).
#[derive(Debug, Clone, Args)]
pub struct UiOverlayArgs {
    /// Live `IMP_UI_ASSETS_ROOT` path (defaults to `IMP_UI_ASSETS_ROOT` env var or adapter default).
    #[arg(long)]
    pub assets_root: Option<PathBuf>,
    /// Optional live server base URL whose `/readyz` is probed after mutations.
    #[arg(long)]
    pub health_url: Option<String>,
    /// Optional file containing a bearer token for `/readyz`.
    #[arg(long)]
    pub auth_token_file: Option<PathBuf>,
    #[command(subcommand)]
    pub action: UiOverlayAction,
}

#[derive(Debug, Clone, Subcommand)]
pub enum UiOverlayAction {
    /// Pin the base UI asset snapshot when zero patches are active.
    SetBase {
        #[arg(long)]
        rev: String,
        #[arg(long)]
        dir: PathBuf,
    },
    /// Apply a verified pure `.css`/`.ts` patch from a workspace + passing `ui-fast` receipt JSON.
    Apply {
        #[arg(long)]
        id: String,
        #[arg(long)]
        base_rev: String,
        #[arg(long)]
        root: PathBuf,
        #[arg(long)]
        receipt: PathBuf,
        #[arg(long)]
        rev: Option<String>,
        #[arg(long)]
        ttl_secs: Option<u64>,
        #[arg(long)]
        change_ref: Option<String>,
    },
    /// Reconcile active overlay patches against a new committed `@HEAD` revision and directory.
    Reconcile {
        #[arg(long)]
        rev: String,
        #[arg(long)]
        dir: PathBuf,
    },
    /// Revert a single overlay patch while preserving sibling patches.
    Revert {
        #[arg(long)]
        id: String,
    },
    /// Expire all overlay patches past their TTL.
    Expire,
    /// Print current overlay stack status.
    Status,
}

#[derive(Debug, Clone, Args)]
pub struct FlywheelUiOverlayArgs {
    #[command(flatten)]
    pub inner: UiOverlayArgs,
    /// Emit machine-readable JSON output.
    #[arg(long, global = true)]
    pub json: bool,
}

/// Shared `prewarm` CLI arguments (without `--json`).
#[derive(Debug, Clone, Args)]
pub struct PrewarmArgs {
    /// Absolute directory confining pre-warmed workspace slots.
    #[arg(long)]
    pub pool_root: PathBuf,
    /// Source repository root (defaults to current working directory).
    #[arg(long)]
    pub repo_root: Option<PathBuf>,
    /// Maximum `Ready + Leased` slots (`1..=16`).
    #[arg(long, default_value_t = 2)]
    pub capacity: usize,
    /// Slot freshness TTL in seconds.
    #[arg(long, default_value_t = DEFAULT_PREWARM_TTL_SECS)]
    pub ttl_secs: u64,
    /// Delete dirty slots instead of quarantining them on disk.
    #[arg(long)]
    pub discard_dirty: bool,
    #[command(subcommand)]
    pub action: PrewarmAction,
}

#[derive(Debug, Clone, Subcommand)]
pub enum PrewarmAction {
    /// Validate, refresh, and replenish ready slots at `@HEAD`.
    Warm {
        #[arg(long)]
        head_rev: Option<String>,
    },
    /// Lease a verified-clean ready slot for `task`.
    Acquire {
        #[arg(long)]
        task: String,
        #[arg(long)]
        head_rev: Option<String>,
        #[arg(long)]
        no_refresh: bool,
    },
    /// Release (recycle or quarantine) a slot leased to `task`.
    Release {
        #[arg(long)]
        task: String,
        #[arg(long)]
        head_rev: Option<String>,
    },
    /// Invalidate stale, expired, missing, or dirty ready slots against `head_rev`.
    Invalidate {
        #[arg(long)]
        head_rev: String,
    },
    /// Print pool status.
    Status,
}

#[derive(Debug, Clone, Args)]
pub struct FlywheelPrewarmArgs {
    #[command(flatten)]
    pub inner: PrewarmArgs,
    /// Emit machine-readable JSON output.
    #[arg(long, global = true)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct FlywheelCaptureArgs {
    /// Repository root containing `ui/scripts/cdp_capture.ts` (defaults to cwd).
    #[arg(long)]
    pub root: Option<PathBuf>,
    /// Base URL of a running UI server (mutually exclusive with `--ephemeral`).
    #[arg(long, required_unless_present = "ephemeral", conflicts_with = "ephemeral")]
    pub url: Option<String>,
    /// Spawn an isolated ephemeral `imp ui --bind 127.0.0.1 --port 0`.
    #[arg(long)]
    pub ephemeral: bool,
    /// Explicit `imp` executable for `--ephemeral`.
    #[arg(long)]
    pub imp_bin: Option<PathBuf>,
    /// Explicit Chrome/Chromium executable.
    #[arg(long)]
    pub chrome: Option<PathBuf>,
    /// Comma-separated UI routes to capture.
    #[arg(long, default_value = DEFAULT_CAPTURE_PATHS)]
    pub paths: String,
    /// Comma-separated `WxH` viewports to capture.
    #[arg(long, default_value = DEFAULT_CAPTURE_VIEWPORTS)]
    pub viewports: String,
    /// Output directory for screenshots and `capture_report.json`.
    #[arg(long)]
    pub out: PathBuf,
    /// Overall timeout in seconds.
    #[arg(long, default_value_t = DEFAULT_CAPTURE_TIMEOUT_SECS)]
    pub timeout_secs: u64,
    /// Exit 0 even when capture assertions fail (still fails on `/readyz` or timeout).
    #[arg(long)]
    pub allow_errors: bool,
    /// Optional file containing a bearer token for `/readyz`.
    #[arg(long)]
    pub auth_token_file: Option<PathBuf>,
    /// Emit machine-readable JSON report.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct FlywheelTreeDigestArgs {
    /// Workspace root directory (defaults to cwd).
    #[arg(long)]
    pub root: Option<PathBuf>,
    /// Optional workspace-relative subtree roots (defaults to `.`).
    #[arg(long = "subtree")]
    pub subtrees: Vec<String>,
    /// Optional numeric base revision recorded as provenance only.
    #[arg(long)]
    pub base_cl: Option<u64>,
    /// Mark workspace as dirty in provenance metadata.
    #[arg(long)]
    pub dirty: bool,
    /// Emit machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct FlywheelProofArgs {
    /// Emit machine-readable JSON output.
    #[arg(long, global = true)]
    pub json: bool,
    #[command(subcommand)]
    pub action: FlywheelProofAction,
}

#[derive(Debug, Clone, Args)]
pub struct FlywheelProofSuiteArgs {
    /// Workspace root directory (defaults to cwd).
    #[arg(long)]
    pub root: Option<PathBuf>,
    /// Optional workspace-relative subtree roots (defaults to `.`).
    #[arg(long = "subtree")]
    pub subtrees: Vec<String>,
    /// Dedicated proof-receipt cache directory outside `--root`.
    #[arg(long, env = ENV_PROOF_CACHE_DIR)]
    pub cache_dir: PathBuf,
    /// Logical verification suite name.
    #[arg(long)]
    pub suite: String,
    /// Optional check identifier (defaults to `--suite`).
    #[arg(long)]
    pub check_id: Option<String>,
    /// Extra POSIX environment variable name(s) hashed into `tool_env_sha256` (never stored).
    #[arg(long = "env-key")]
    pub env_keys: Vec<String>,
    /// Optional 64-hex `patch.diff` SHA-256 digest bound into the receipt.
    #[arg(long)]
    pub patch_sha256: Option<String>,
    /// Optional 64-hex artifact bundle SHA-256 digest bound into the receipt.
    #[arg(long)]
    pub bundle_sha256: Option<String>,
    /// Maximum receipt age in seconds (`0` disables reuse/recording).
    #[arg(long, env = ENV_PROOF_MAX_AGE_SECS, default_value_t = DEFAULT_PROOF_RECEIPT_MAX_AGE_SECS)]
    pub max_age_secs: u64,
    /// Require both workspace and cached receipt to be marked clean.
    #[arg(long)]
    pub require_clean: bool,
    /// Mark workspace as dirty in provenance metadata.
    #[arg(long)]
    pub dirty: bool,
    /// Command argv to check or execute (pass after `--`).
    #[arg(last = true, required = true, num_args = 1..)]
    pub cmd: Vec<String>,
}

#[derive(Debug, Clone, Subcommand)]
pub enum FlywheelProofAction {
    /// Verify whether a fresh matching `ProofReceipt` exists (exits non-zero on miss).
    Check(FlywheelProofSuiteArgs),
    /// Skip executing `-- <cmd...>` on a matching `ProofReceipt`, else run and record on pass.
    Run {
        #[command(flatten)]
        spec: FlywheelProofSuiteArgs,
        /// Wall-clock timeout in seconds when executing `-- <cmd...>`.
        #[arg(long, default_value_t = 1200)]
        timeout_secs: u64,
        /// Optional touched repo-relative path(s) recorded in the receipt.
        #[arg(long = "touched")]
        touched_paths: Vec<String>,
    },
    /// Remove expired (and optionally corrupt) receipts from `--cache-dir`.
    Prune {
        /// Dedicated proof-receipt cache directory.
        #[arg(long, env = ENV_PROOF_CACHE_DIR)]
        cache_dir: PathBuf,
        /// Maximum receipt age in seconds.
        #[arg(long, env = ENV_PROOF_MAX_AGE_SECS, default_value_t = DEFAULT_PROOF_RECEIPT_MAX_AGE_SECS)]
        max_age_secs: u64,
        /// Also delete corrupt, oversized, tampered, or symlinked `.json` entries.
        #[arg(long)]
        remove_corrupt: bool,
    },
}

#[derive(Debug, Clone, Args)]
pub struct FlywheelLkgArgs {
    /// Emit machine-readable JSON output.
    #[arg(long, global = true)]
    pub json: bool,
    #[command(subcommand)]
    pub action: FlywheelLkgAction,
}

#[derive(Debug, Clone, Subcommand)]
pub enum FlywheelLkgAction {
    /// Validate and atomically promote staged binaries with `.lkg` backup and auto-rollback.
    Promote {
        #[arg(long)]
        source_dir: PathBuf,
        #[arg(long)]
        bin_dir: PathBuf,
        #[arg(long = "binary")]
        binaries: Vec<String>,
        #[arg(long)]
        assets_src: Option<PathBuf>,
        #[arg(long)]
        assets_dst: Option<PathBuf>,
        #[arg(long)]
        health_url: Option<String>,
        #[arg(long)]
        skip_smoke: bool,
        #[arg(long)]
        dry_run: bool,
    },
    /// Restore verified `.lkg` (or step back to `.lkg.prev` when `--manual` is set).
    Rollback {
        #[arg(long)]
        bin_dir: PathBuf,
        #[arg(long = "binary")]
        binaries: Vec<String>,
        #[arg(long)]
        assets_dir: Option<PathBuf>,
        #[arg(long)]
        manual: bool,
        #[arg(long)]
        dry_run: bool,
    },
    /// Print verified `.lkg` manifest summary for `bin_dir`.
    Status {
        #[arg(long)]
        bin_dir: PathBuf,
    },
}

fn read_optional_token(path: Option<&Path>) -> Result<Option<String>, String> {
    let Some(p) = path else {
        return Ok(None);
    };
    let raw = fs::read_to_string(p)
        .map_err(|e| format!("failed reading auth token file {}: {e}", p.display()))?;
    let trimmed = raw.trim();
    Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
}

fn resolve_cli_assets_root(
    explicit: Option<&Path>,
    fallback: Option<&Path>,
) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        return Ok(p.to_path_buf());
    }
    if let Ok(env) = std::env::var(UI_ASSETS_ROOT_ENV) {
        let tr = env.trim();
        if !tr.is_empty() {
            return Ok(PathBuf::from(tr));
        }
    }
    fallback
        .map(Path::to_path_buf)
        .ok_or_else(|| format!("missing --assets-root (or {UI_ASSETS_ROOT_ENV})"))
}

/// Executes a `ui-lane` CLI invocation with a caller-prepared [`UiFastConfig`].
pub async fn run_ui_lane_cli(
    args: &UiLaneArgs,
    ui_fast: UiFastConfig,
    default_overlay_root: Option<&Path>,
    json: bool,
) -> Result<(), String> {
    let auth_token = read_optional_token(args.auth_token_file.as_deref())?;
    let overlay_root = args
        .overlay_root
        .clone()
        .or_else(|| resolve_cli_assets_root(None, default_overlay_root).ok());
    let receipt = execute_ui_lane_run(UiLaneRunRequest {
        mode: args.mode.into(),
        task_id: args.task.clone(),
        ui_fast,
        overlay_root,
        base_rev: args.base_rev.clone(),
        overlay_ttl: Duration::from_secs(args.ttl_secs.max(1)),
        max_source_lines: args.max_source_lines,
        health_url: args.health_url.clone(),
        auth_token,
        change_ref: args.change_ref.clone(),
        upload_draft_cmd: None,
        upload_timeout: Duration::from_secs(args.timeout_secs.max(1)),
    })
    .await?;
    if json {
        println!("{}", serde_json::to_string(&receipt).map_err(|e| e.to_string())?);
    } else {
        println!(
            "ui-lane {}: mode={} task={} overlay={:?} fallback={} change={} | {}",
            if receipt.passed { "OK" } else { "FAIL" },
            receipt.mode.as_str(),
            receipt.task_id,
            receipt.overlay_outcome,
            receipt.fell_back_to_express,
            receipt.change_ref.as_deref().unwrap_or("none"),
            format_ui_fast_receipt_text(&receipt.ui_fast),
        );
    }
    if receipt.passed {
        Ok(())
    } else {
        Err(receipt.error.unwrap_or_else(|| "ui-lane failed".to_string()))
    }
}

/// Executes a `ui-overlay` CLI invocation with stack-specific `plugin_roots`.
pub async fn run_ui_overlay_cli(
    args: &UiOverlayArgs,
    plugin_roots: &[&str],
    default_assets_root: Option<&Path>,
    json: bool,
) -> Result<(), String> {
    let assets_root = resolve_cli_assets_root(args.assets_root.as_deref(), default_assets_root)?;
    let auth_token = read_optional_token(args.auth_token_file.as_deref())?;
    let roots: Vec<String> = plugin_roots.iter().map(|s| (*s).to_string()).collect();
    let stack = UiOverlayStack::with_config(
        assets_root,
        UiOverlayConfig { plugin_roots: roots.clone(), ..UiOverlayConfig::default() },
    )
    .map_err(|e| e.to_string())?;
    let health_url = args.health_url.clone();
    let action = args.action.clone();
    let payload = tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
        let probe = |p: &Path| {
            probe_overlay_assets_and_readyz(
                p,
                health_url.as_deref(),
                auth_token.as_deref(),
                DEFAULT_PROBE_TIMEOUT,
            )
        };
        match action {
            UiOverlayAction::SetBase { rev, dir } => {
                let st = stack.set_base(&rev, &dir, probe).map_err(|e| e.to_string())?;
                serde_json::to_value(st).map_err(|e| e.to_string())
            }
            UiOverlayAction::Apply { id, base_rev, root, receipt, rev, ttl_secs, change_ref } => {
                let raw = fs::read_to_string(&receipt)
                    .map_err(|e| format!("failed reading receipt {}: {e}", receipt.display()))?;
                let rec: UiFastReceipt = serde_json::from_str(&raw)
                    .map_err(|e| format!("invalid UiFastReceipt {}: {e}", receipt.display()))?;
                let diff = collect_vcs_diff_stat(
                    &root,
                    &VcsDiffOptions {
                        revision: rev,
                        plugin_roots: roots.clone(),
                        ..VcsDiffOptions::default()
                    },
                )?;
                let patch = build_overlay_patch(OverlayPatchInput {
                    patch_id: &id,
                    base_rev: &base_rev,
                    assets_dir: &root,
                    diff: &diff,
                    receipt: &rec,
                    plugin_roots: &roots,
                    max_source_lines: MAX_OVERLAY_SOURCE_LINES,
                    ttl: ttl_secs.map(|s| Duration::from_secs(s.max(1))),
                    change_ref,
                })?;
                let out = stack.apply(patch, probe).map_err(|e| e.to_string())?;
                serde_json::to_value(out).map_err(|e| e.to_string())
            }
            UiOverlayAction::Reconcile { rev, dir } => {
                let rep = stack.reconcile(&rev, &dir, probe).map_err(|e| e.to_string())?;
                serde_json::to_value(rep).map_err(|e| e.to_string())
            }
            UiOverlayAction::Revert { id } => {
                let out = stack.revert(&id, probe).map_err(|e| e.to_string())?;
                serde_json::to_value(out).map_err(|e| e.to_string())
            }
            UiOverlayAction::Expire => {
                let rep = stack.expire_stale(SystemTime::now(), probe).map_err(|e| e.to_string())?;
                serde_json::to_value(rep).map_err(|e| e.to_string())
            }
            UiOverlayAction::Status => {
                let st = stack.status().map_err(|e| e.to_string())?;
                serde_json::to_value(st).map_err(|e| e.to_string())
            }
        }
    })
    .await
    .map_err(|e| format!("ui-overlay task panicked: {e}"))??;
    if json {
        println!("{}", serde_json::to_string(&payload).map_err(|e| e.to_string())?);
    } else {
        println!("{}", serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?);
    }
    Ok(())
}

/// Executes a `prewarm` CLI invocation using [`VcsPrewarmOps`].
pub async fn run_prewarm_cli(args: &PrewarmArgs, json: bool) -> Result<(), String> {
    let pool = PrewarmedWorkspacePool::new(PrewarmPoolConfig {
        pool_root: args.pool_root.clone(),
        capacity: args.capacity,
        ttl_secs: args.ttl_secs,
        preserve_dirty: !args.discard_dirty,
        lock_timeout: DEFAULT_PREWARM_LOCK_TIMEOUT,
    })?;
    let repo_root = match &args.repo_root {
        Some(r) => r.clone(),
        None => std::env::current_dir().map_err(|e| format!("current_dir: {e}"))?,
    };
    let action = args.action.clone();
    let payload = tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
        let mut ops = VcsPrewarmOps::new(repo_root);
        match action {
            PrewarmAction::Warm { head_rev } => {
                ops.head_rev_override = head_rev;
                serde_json::to_value(pool.warm(&ops)?).map_err(|e| e.to_string())
            }
            PrewarmAction::Acquire { task, head_rev, no_refresh } => {
                ops.head_rev_override = head_rev;
                serde_json::to_value(pool.acquire(&task, &ops, !no_refresh)?)
                    .map_err(|e| e.to_string())
            }
            PrewarmAction::Release { task, head_rev } => {
                serde_json::to_value(pool.release(&task, &ops, head_rev.as_deref())?)
                    .map_err(|e| e.to_string())
            }
            PrewarmAction::Invalidate { head_rev } => {
                serde_json::to_value(pool.invalidate_stale(&head_rev, &ops)?)
                    .map_err(|e| e.to_string())
            }
            PrewarmAction::Status => serde_json::to_value(pool.status()?).map_err(|e| e.to_string()),
        }
    })
    .await
    .map_err(|e| format!("prewarm task panicked: {e}"))??;
    if json {
        println!("{}", serde_json::to_string(&payload).map_err(|e| e.to_string())?);
    } else {
        println!("{}", serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?);
    }
    Ok(())
}

/// Parses and executes `imp flywheel <args...>` / `impromptu-flywheel <args...>`.
pub async fn run_cli_from_args(args: &[String], json_default: bool) -> Result<(), String> {
    run_cli_from_args_with_host(args, json_default, None).await
}

/// Parses and executes `imp flywheel <args...>` with an optional host-injected
/// [`impromptu_core::state::PluginStoreHost`] for read-only local Store inspection subcommands.
pub async fn run_cli_from_args_with_host(
    args: &[String],
    json_default: bool,
    store_host: Option<std::sync::Arc<dyn impromptu_core::state::PluginStoreHost>>,
) -> Result<(), String> {
    let argv = std::iter::once("imp flywheel").chain(args.iter().map(String::as_str));
    let parsed = match FlywheelCli::try_parse_from(argv) {
        Ok(cli) => cli,
        Err(err) => {
            use clap::error::ErrorKind;
            if matches!(err.kind(), ErrorKind::DisplayHelp | ErrorKind::DisplayVersion) {
                print!("{err}");
                return Ok(());
            }
            return Err(err.to_string());
        }
    };
    match parsed.command {
        FlywheelSubcommand::DiffStat(a) => {
            let root = match a.root {
                Some(r) => r,
                None => std::env::current_dir().map_err(|e| format!("current_dir: {e}"))?,
            };
            let opts = VcsDiffOptions { revision: a.rev, ..VcsDiffOptions::default() };
            let collected = tokio::task::spawn_blocking(move || collect_vcs_diff_stat(&root, &opts))
                .await
                .map_err(|e| format!("diff-stat task panicked: {e}"))??;
            if a.wire {
                println!(
                    "{}",
                    serde_json::to_string(&collected.report).map_err(|e| e.to_string())?
                );
            } else if a.json || json_default {
                let out = DiffStatOutput::from_parts(
                    collected.report,
                    collected.summary,
                    Some(collected.vcs.as_str()),
                );
                println!("{}", serde_json::to_string(&out).map_err(|e| e.to_string())?);
            } else {
                println!("{}", format_diff_stat_text(&collected.report, &collected.summary));
            }
            Ok(())
        }
        FlywheelSubcommand::UiFast(a) => {
            let env_root = std::env::var("FLYWHEEL_UI_FAST_ROOT")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);
            let root = match a.root.or(env_root) {
                Some(r) => r,
                None => std::env::current_dir().map_err(|e| format!("current_dir: {e}"))?,
            };
            let mut cfg = UiFastConfig::new(root);
            cfg.paths = parse_ui_fast_paths(&a.paths)?;
            cfg.viewports = parse_ui_fast_viewports(&a.viewports)?;
            cfg.out_dir = a.out;
            cfg.revision = a.rev;
            cfg.imp_bin = a.imp_bin;
            cfg.chrome_bin = a.chrome;
            cfg.timeout = Duration::from_secs(a.timeout_secs.max(1));
            let receipt = run_ui_fast(cfg).await?;
            if a.json || json_default {
                println!("{}", serde_json::to_string(&receipt).map_err(|e| e.to_string())?);
            } else {
                println!("{}", format_ui_fast_receipt_text(&receipt));
            }
            if receipt.passed {
                Ok(())
            } else {
                Err(format!("ui-fast failed: {}", receipt.failures.join("; ")))
            }
        }
        FlywheelSubcommand::UiLane(a) => {
            let root = match &a.inner.root {
                Some(r) => r.clone(),
                None => std::env::current_dir().map_err(|e| format!("current_dir: {e}"))?,
            };
            let mut cfg = UiFastConfig::new(root);
            cfg.paths = parse_ui_fast_paths(&a.inner.paths)?;
            cfg.viewports = parse_ui_fast_viewports(&a.inner.viewports)?;
            cfg.out_dir = a.inner.out.clone();
            cfg.revision = a.inner.rev.clone();
            cfg.imp_bin = a.inner.server_bin.clone();
            cfg.chrome_bin = a.inner.chrome.clone();
            cfg.timeout = Duration::from_secs(a.inner.timeout_secs.max(1));
            run_ui_lane_cli(&a.inner, cfg, None, a.json || json_default).await
        }
        FlywheelSubcommand::UiOverlay(a) => {
            run_ui_overlay_cli(
                &a.inner,
                DEFAULT_PLUGIN_ROOT_PREFIXES,
                None,
                a.json || json_default,
            )
            .await
        }
        FlywheelSubcommand::Prewarm(a) => run_prewarm_cli(&a.inner, a.json || json_default).await,
        FlywheelSubcommand::Capture(a) => {
            let repo_root = match a.root {
                Some(r) => r,
                None => std::env::current_dir().map_err(|e| format!("current_dir: {e}"))?,
            };
            let report = run_script_capture(OssCaptureConfig {
                repo_root,
                url: a.url,
                ephemeral: a.ephemeral,
                imp_bin: a.imp_bin,
                node_bin: None,
                chrome_bin: a.chrome,
                capture_script: None,
                paths: parse_capture_paths(&a.paths)?,
                viewports: parse_capture_viewports(&a.viewports)?,
                out_dir: a.out,
                timeout: Duration::from_secs(a.timeout_secs),
                allow_errors: a.allow_errors,
                auth_token: read_optional_token(a.auth_token_file.as_deref())?,
                extra_server_env: Vec::new(),
            })
            .await?;
            if a.json || json_default {
                println!("{}", serde_json::to_string(&report).map_err(|e| e.to_string())?);
            } else {
                println!(
                    "capture {}: {} screenshot(s) -> {}",
                    if report.passed { "OK" } else { "FAIL" },
                    report.totals.captures,
                    report.report_path.display()
                );
            }
            if report.should_fail_exit() {
                Err(report.failure_summary())
            } else {
                Ok(())
            }
        }
        FlywheelSubcommand::TreeDigest(a) => {
            let root = match a.root {
                Some(r) => r,
                None => std::env::current_dir().map_err(|e| format!("current_dir: {e}"))?,
            };
            let digest = tokio::task::spawn_blocking(move || {
                if a.subtrees.is_empty() {
                    compute_repo_tree_digest(&root, a.base_cl, a.dirty)
                } else {
                    let refs: Vec<&str> = a.subtrees.iter().map(String::as_str).collect();
                    compute_tree_digest_for_roots(&root, &refs, a.base_cl, a.dirty)
                }
            })
            .await
            .map_err(|e| format!("tree-digest task panicked: {e}"))??;
            if a.json || json_default {
                println!("{}", serde_json::to_string(&digest).map_err(|e| e.to_string())?);
            } else if let Some(d) = digest {
                println!("{} files={} bytes={}", d.sha256, d.file_count, d.total_bytes);
            } else {
                println!("empty");
            }
            Ok(())
        }
        FlywheelSubcommand::Proof(a) => {
            let json = a.json || json_default;
            run_proof_cli(a.action, json).await
        }
        FlywheelSubcommand::Lkg(a) => {
            let json = a.json || json_default;
            let action = a.action;
            let payload = tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
                match action {
                    FlywheelLkgAction::Promote {
                        source_dir,
                        bin_dir,
                        binaries,
                        assets_src,
                        assets_dst,
                        health_url,
                        skip_smoke,
                        dry_run,
                    } => {
                        let out = promote_binaries_with_lkg(
                            &LkgPromoteSpec {
                                source_dir: &source_dir,
                                bin_dir: &bin_dir,
                                binaries: &binaries,
                                assets_src: assets_src.as_deref(),
                                assets_dst: assets_dst.as_deref(),
                                live_swarm_config: None,
                                build_cl: None,
                                boot_id: None,
                                ui_version: None,
                                skip_smoke,
                                dry_run,
                            },
                            &OSS_LKG_PROFILE,
                            |_| {
                                probe_overlay_assets_and_readyz(
                                    assets_dst.as_deref().unwrap_or(&bin_dir),
                                    health_url.as_deref(),
                                    None,
                                    DEFAULT_PROBE_TIMEOUT,
                                )
                            },
                        )?;
                        serde_json::to_value(out).map_err(|e| e.to_string())
                    }
                    FlywheelLkgAction::Rollback {
                        bin_dir,
                        binaries,
                        assets_dir,
                        manual,
                        dry_run,
                    } => {
                        let opts = LkgRestoreOptions {
                            requested: &binaries,
                            assets_dir: assets_dir.as_deref(),
                            live_swarm_config: None,
                            dry_run,
                            skip_matching_binaries: !manual,
                        };
                        let out = if manual {
                            restore_manual_rollback_from_lkg_with_profile(
                                &bin_dir,
                                &opts,
                                &OSS_LKG_PROFILE,
                            )?
                        } else {
                            restore_from_lkg_with_profile(&bin_dir, &opts, &OSS_LKG_PROFILE)?
                        };
                        serde_json::to_value(out).map_err(|e| e.to_string())
                    }
                    FlywheelLkgAction::Status { bin_dir } => {
                        serde_json::to_value(inspect_lkg_manifest_summary(&bin_dir))
                            .map_err(|e| e.to_string())
                    }
                }
            })
            .await
            .map_err(|e| format!("lkg task panicked: {e}"))??;
            if json {
                println!("{}", serde_json::to_string(&payload).map_err(|e| e.to_string())?);
            } else {
                println!("{}", serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?);
            }
            Ok(())
        }
        FlywheelSubcommand::CycleTimeHealth(a) => {
            let json = a.json || json_default;
            let opts = crate::cycle_time_health::CycleTimeAuditOptions::parse_builtin_args(
                crate::cycle_time_health::CYCLE_TIME_HEALTH_SUITE_ID,
                &a.extra,
            )?;
            let host = store_host.ok_or_else(|| {
                format!(
                    "{}cycle-time-health --store requires a host-injected PluginStoreHost (invoke via `imp flywheel cycle-time-health`)",
                    impromptu_core::state::PERMISSION_DENIED_PREFIX
                )
            })?;
            let store_path = a.store;
            let report = tokio::task::spawn_blocking(move || {
                crate::cycle_time_health::evaluate_cycle_time_sqlite_path(
                    &store_path,
                    host.as_ref(),
                    &opts,
                )
            })
            .await
            .map_err(|e| format!("cycle-time-health task panicked: {e}"))??;
            if json {
                println!("{}", serde_json::to_string(&report).map_err(|e| e.to_string())?);
            } else {
                print!("{}", crate::health::budgets::format_health_report_text(&report));
            }
            Ok(())
        }
        FlywheelSubcommand::UiLatencyHealth(a) => {
            let json = a.json || json_default;
            let opts = crate::ui_latency_health::UiLatencyAuditOptions::parse_builtin_args(
                crate::ui_latency_health::UI_LATENCY_HEALTH_SUITE_ID,
                &a.extra,
            )?;
            let report =
                crate::ui_latency_health::evaluate_ui_latency_health(None, None, &opts, None)
                    .await?;
            if json {
                println!("{}", serde_json::to_string(&report).map_err(|e| e.to_string())?);
            } else {
                print!("{}", crate::health::budgets::format_health_report_text(&report));
            }
            Ok(())
        }
        FlywheelSubcommand::EcosystemAudit(a) => {
            let json = a.json || json_default;
            let eco_cfg = match a.config.as_deref() {
                Some(path) => {
                    crate::config::FlywheelConfig::from_config_path_with_stack(path, None)?
                        .ecosystem_audit
                }
                None => crate::ecosystem_audit::EcosystemAuditConfig::default(),
            };
            eco_cfg.validate()?;
            if a.list_sources {
                let sources = eco_cfg.effective_sources();
                if json {
                    println!("{}", serde_json::to_string(&sources).map_err(|e| e.to_string())?);
                } else {
                    for s in &sources {
                        let state = if s.enabled { "enabled" } else { "disabled" };
                        println!(
                            "{}\t{}\t{}\t{}\t{}",
                            s.id,
                            state,
                            s.mode.as_str(),
                            s.format.as_str(),
                            s.url
                        );
                    }
                }
                return Ok(());
            }
            let source_filter = match a.source.as_deref() {
                Some(raw) => Some(
                    crate::config::sanitize_slug("ecosystem-audit --source", raw)?.to_string(),
                ),
                None => None,
            };
            let mode_filter = match a.mode {
                EcosystemAuditModeArg::All => None,
                EcosystemAuditModeArg::Releases => {
                    Some(crate::ecosystem_audit::EcosystemSweepMode::Releases)
                }
                EcosystemAuditModeArg::NewProjects => {
                    Some(crate::ecosystem_audit::EcosystemSweepMode::NewProjects)
                }
            };
            let store_backend = match a.store.as_deref() {
                Some(raw_target) => {
                    let host = store_host.ok_or_else(|| {
                        format!(
                            "{}ecosystem-audit --store requires a host-injected PluginStoreHost (invoke via `imp flywheel ecosystem-audit`)",
                            impromptu_core::state::PERMISSION_DENIED_PREFIX
                        )
                    })?;
                    let target = impromptu_core::state::StoreTarget::parse(raw_target)?;
                    let cfg_path = a.config.clone();
                    let opened = tokio::task::spawn_blocking(move || {
                        host.open_from_config(&target, cfg_path.as_deref())
                    })
                    .await
                    .map_err(|e| format!("ecosystem-audit store open task failed: {e}"))??;
                    Some(opened)
                }
                None => None,
            };
            let opts = crate::ecosystem_audit::EcosystemAuditOptions {
                suite_id: crate::ecosystem_audit::ECOSYSTEM_AUDIT_SUITE_ID.to_string(),
                mode_filter,
                source_filter,
                max_items_override: a.max_items,
                dry_run: a.dry_run || store_backend.is_none(),
                force: a.force,
                now_ms: chrono::Utc::now().timestamp_millis(),
            };
            let caller = impromptu_core::state::Caller::raw(crate::BRIDGE_CALLER_PRINCIPAL);
            let report = crate::ecosystem_audit::run_ecosystem_audit(
                store_backend.as_deref(),
                &caller,
                &eco_cfg,
                &opts,
            )
            .await?;
            if json {
                println!("{}", serde_json::to_string(&report).map_err(|e| e.to_string())?);
            } else {
                print!(
                    "{}",
                    crate::health::budgets::format_health_report_text(&report.health_report)
                );
            }
            Ok(())
        }
        FlywheelSubcommand::FeatureMap(a) => {
            let json = a.json || json_default;
            let fw_cfg = match a.config.as_deref() {
                Some(path) => Some(crate::config::FlywheelConfig::from_config_path_with_stack(
                    path, None,
                )?),
                None => None,
            };
            if a.list_sources {
                let sources = match fw_cfg.as_ref() {
                    Some(cfg) => cfg.resolved_sources(),
                    None => {
                        let mut stock = crate::config::FlywheelConfig::stock_single_user();
                        let mut fm = crate::config::FlywheelSourceConfig::stock_feature_map();
                        fm.enabled = false;
                        stock.sources.push(fm);
                        stock.resolved_sources()
                    }
                };
                if json {
                    let payload = serde_json::json!({
                        "supported_source_kinds": crate::config::SUPPORTED_SOURCE_KINDS,
                        "sources": sources,
                    });
                    println!(
                        "{}",
                        serde_json::to_string(&payload).map_err(|e| e.to_string())?
                    );
                } else {
                    for s in &sources {
                        let state = if s.enabled { "enabled" } else { "disabled" };
                        println!("{}\t{}\t{}\t{}", s.id, state, s.kind, s.executor);
                    }
                }
                return Ok(());
            }
            let source_id = match a.source_id.as_deref() {
                Some(raw) => {
                    crate::config::sanitize_slug("feature-map --source-id", raw)?.to_string()
                }
                None => crate::feature_map::DEFAULT_FEATURE_MAP_SOURCE_ID.to_string(),
            };
            let matched_src = fw_cfg.as_ref().and_then(|cfg| {
                cfg.sources.iter().find(|s| {
                    s.id.trim() == source_id
                        && s.effective_kind()
                            .eq_ignore_ascii_case(crate::config::SOURCE_KIND_FEATURE_MAP)
                })
            });
            let repo_root = a
                .root
                .clone()
                .or_else(|| {
                    matched_src
                        .and_then(|s| s.repo_root.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(PathBuf::from)
                })
                .unwrap_or_else(|| PathBuf::from("."));
            let manifest_path = a
                .manifest
                .clone()
                .or_else(|| {
                    matched_src
                        .and_then(|s| s.manifest_path.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(PathBuf::from)
                })
                .unwrap_or_else(|| {
                    PathBuf::from(crate::feature_map::DEFAULT_FEATURE_MAP_MANIFEST)
                });
            let mut overlay_paths: Vec<PathBuf> = matched_src
                .map(|s| {
                    s.overlay_paths
                        .iter()
                        .map(|p| p.trim())
                        .filter(|p| !p.is_empty())
                        .map(PathBuf::from)
                        .collect()
                })
                .unwrap_or_default();
            for ov in &a.overlays {
                if !overlay_paths.contains(ov) {
                    overlay_paths.push(ov.clone());
                }
            }
            let triage_mode = matched_src
                .map(crate::config::FlywheelSourceConfig::triage_mode)
                .unwrap_or(crate::config::TriageMode::Manual);
            let default_executor = match (fw_cfg.as_ref(), matched_src) {
                (Some(cfg), Some(src)) => cfg.resolve_source_executor(src).map(str::to_string),
                _ => None,
            };
            let store_backend = match a.store.as_deref() {
                Some(raw_target) => {
                    let host = store_host.ok_or_else(|| {
                        format!(
                            "{}feature-map --store requires a host-injected PluginStoreHost (invoke via `imp flywheel feature-map`)",
                            impromptu_core::state::PERMISSION_DENIED_PREFIX
                        )
                    })?;
                    let target = impromptu_core::state::StoreTarget::parse(raw_target)?;
                    let cfg_path = a.config.clone();
                    let opened = tokio::task::spawn_blocking(move || {
                        host.open_from_config(&target, cfg_path.as_deref())
                    })
                    .await
                    .map_err(|e| format!("feature-map store open task failed: {e}"))??;
                    Some(opened)
                }
                None => None,
            };
            let opts = crate::feature_map::FeatureMapSweepOptions {
                source_id,
                repo_root,
                manifest_path,
                overlay_paths,
                triage_mode,
                default_executor,
                dry_run: a.dry_run || store_backend.is_none(),
                now_ms: chrono::Utc::now().timestamp_millis(),
            };
            let caller = impromptu_core::state::Caller::raw(crate::BRIDGE_CALLER_PRINCIPAL);
            let report = tokio::task::spawn_blocking(move || {
                crate::feature_map::run_feature_map_sweep(
                    store_backend.as_deref(),
                    &caller,
                    &opts,
                )
            })
            .await
            .map_err(|e| format!("feature-map sweep task failed: {e}"))??;
            if json {
                println!("{}", serde_json::to_string(&report).map_err(|e| e.to_string())?);
            } else {
                print!(
                    "{}",
                    crate::health::budgets::format_health_report_text(&report.health_report)
                );
                if !report.dry_run {
                    println!(
                        "sweep source={} ingested={} updated={} unchanged={} resolved={} reopened={} resolves_edges={}",
                        report.source_id,
                        report.ingested,
                        report.updated,
                        report.unchanged,
                        report.resolved,
                        report.reopened,
                        report.resolves_edges_emitted,
                    );
                }
            }
            if a.check && report.audit.counts.stale_path_findings > 0 {
                return Err(format!(
                    "feature-map check failed: {} stale_path finding(s)",
                    report.audit.counts.stale_path_findings
                ));
            }
            if a.fail_on_gaps && report.audit.counts.total_findings > 0 {
                return Err(format!(
                    "feature-map check failed: {} finding(s)",
                    report.audit.counts.total_findings
                ));
            }
            Ok(())
        }
        FlywheelSubcommand::Oss(a) => {
            let _ = a.headless_chrome;
            let cfg = crate::oss::OssLoopConfig {
                imp_bin: a.imp_bin,
                upgrade_bin: a.upgrade_bin,
                skip_browser: a.skip_browser,
                chrome_bin: a.chrome,
                out_dir: a.out,
                keep_tmp: a.keep_tmp,
                timeout: Duration::from_secs(a.timeout_secs.max(5)),
                soak_secs: a.soak_secs,
                ..crate::oss::OssLoopConfig::default()
            };
            let report = crate::oss::run_oss_loop(cfg).await?;
            if a.json || json_default {
                println!("{}", serde_json::to_string(&report).map_err(|e| e.to_string())?);
            } else {
                print!("{}", crate::oss::format_oss_report_text(&report));
            }
            if report.passed {
                Ok(())
            } else {
                Err(report.failure_summary())
            }
        }
    }
}

fn begin_cli_proof(
    spec: &FlywheelProofSuiteArgs,
    root: &Path,
) -> (ProofReceiptStore, CheckSpec, ProofBeginOutcome) {
    let store = ProofReceiptStore::new(&spec.cache_dir);
    let check_id = spec
        .check_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&spec.suite);
    let check = CheckSpec::new(check_id, spec.cmd.clone());
    let suite = CheckSuiteSpec::new(&spec.suite, vec![check.clone()]);
    let now = match current_epoch_secs() {
        Ok(n) => n,
        Err(reason) => {
            return (
                store,
                check,
                ProofBeginOutcome::Miss {
                    reason,
                    pending: None,
                },
            );
        }
    };
    let root_refs: Vec<&str> = spec.subtrees.iter().map(String::as_str).collect();
    let env_refs: Vec<&str> = spec.env_keys.iter().map(String::as_str).collect();
    let tool_env = match ToolEnvSpec::capture_for_suite_with_roots(
        root, &root_refs, &suite, &env_refs, &[],
    )
    .and_then(|s| s.digest())
    {
        Ok(d) => d,
        Err(e) => {
            return (
                store,
                check,
                ProofBeginOutcome::Miss {
                    reason: ProofRejectReason::InvalidRequirement(e),
                    pending: None,
                },
            );
        }
    };
    let outcome = store.begin_workspace_proof(
        &WorkspaceProofTarget {
            workspace: root,
            roots: &root_refs,
            digest_options: TreeDigestOptions::default(),
            base_cl: None,
            workspace_dirty: spec.dirty,
            require_clean_tree: spec.require_clean,
            suite,
            tool_env,
            patch_sha256: spec.patch_sha256.clone(),
            bundle_sha256: spec.bundle_sha256.clone(),
            max_age_secs: spec.max_age_secs,
        },
        now,
    );
    (store, check, outcome)
}

fn resolve_cli_root(root: Option<&Path>) -> Result<PathBuf, String> {
    match root {
        Some(r) => Ok(r.to_path_buf()),
        None => std::env::current_dir().map_err(|e| format!("current_dir: {e}")),
    }
}

async fn run_proof_cli(action: FlywheelProofAction, json: bool) -> Result<(), String> {
    match action {
        FlywheelProofAction::Check(spec) => {
            let root = resolve_cli_root(spec.root.as_deref())?;
            let (_, _, outcome) = tokio::task::spawn_blocking(move || begin_cli_proof(&spec, &root))
                .await
                .map_err(|e| format!("proof check task panicked: {e}"))?;
            match outcome {
                ProofBeginOutcome::Hit(receipt) => {
                    if json {
                        println!(
                            "{}",
                            serde_json::json!({ "hit": true, "receipt": receipt })
                        );
                    } else {
                        println!(
                            "proof HIT: suite={} tree={} receipt={}",
                            receipt.suite_name,
                            &receipt.tree_sha256[..12],
                            &receipt.receipt_sha256[..12]
                        );
                    }
                    Ok(())
                }
                ProofBeginOutcome::Miss { reason, .. } => {
                    let msg = reason.to_string();
                    if json {
                        println!("{}", serde_json::json!({ "hit": false, "reason": msg }));
                    }
                    Err(format!("proof MISS: {msg}"))
                }
            }
        }
        FlywheelProofAction::Run {
            spec,
            timeout_secs,
            touched_paths,
        } => {
            let root = resolve_cli_root(spec.root.as_deref())?;
            let spec_c = spec.clone();
            let root_c = root.clone();
            let (store, check, outcome) =
                tokio::task::spawn_blocking(move || begin_cli_proof(&spec_c, &root_c))
                    .await
                    .map_err(|e| format!("proof lookup task panicked: {e}"))?;
            let (miss_reason, pending) = match outcome {
                ProofBeginOutcome::Hit(receipt) => {
                    if json {
                        println!(
                            "{}",
                            serde_json::json!({
                                "cached": true,
                                "recorded": false,
                                "receipt": receipt,
                            })
                        );
                    } else {
                        println!(
                            "proof HIT (skipped): suite={} tree={} receipt={}",
                            receipt.suite_name,
                            &receipt.tree_sha256[..12],
                            &receipt.receipt_sha256[..12]
                        );
                    }
                    return Ok(());
                }
                ProofBeginOutcome::Miss {
                    reason:
                        reason @ (ProofRejectReason::InvalidRequirement(_)
                        | ProofRejectReason::CacheInsideWorkspace { .. }),
                    ..
                } => {
                    return Err(reason.to_string());
                }
                ProofBeginOutcome::Miss { reason, pending } => (reason, pending),
            };
            let Some((prog, args)) = spec.cmd.split_first() else {
                return Err("proof run requires a non-empty command after `--`".to_string());
            };
            let mut cmd = std::process::Command::new(prog);
            cmd.args(args).current_dir(&root);
            crate::scrub_flywheel_child_env(&mut cmd);
            let started = std::time::Instant::now();
            let timeout = Duration::from_secs(timeout_secs.max(1));
            let run_res = crate::child::run_command_pgid(cmd, None, timeout, None)
                .await
                .map_err(|e| format!("failed executing '{prog}': {e}"))?;
            let elapsed_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
            match run_res {
                crate::child::CommandRunOutcome::Exited {
                    code: 0,
                    stdout,
                    stderr,
                } => {
                    if !json {
                        let out = String::from_utf8_lossy(&stdout);
                        let err = String::from_utf8_lossy(&stderr);
                        if !out.is_empty() {
                            print!("{out}");
                        }
                        if !err.is_empty() {
                            eprint!("{err}");
                        }
                    }
                }
                crate::child::CommandRunOutcome::Exited {
                    code,
                    stdout,
                    stderr,
                } => {
                    let err = String::from_utf8_lossy(&stderr).trim().to_string();
                    let out = String::from_utf8_lossy(&stdout).trim().to_string();
                    let detail = if err.is_empty() { out } else { err };
                    return Err(format!("proof command '{prog}' exited {code}: {detail}"));
                }
                crate::child::CommandRunOutcome::TimedOut => {
                    return Err(format!(
                        "proof command '{prog}' timed out after {}s",
                        timeout.as_secs()
                    ));
                }
                crate::child::CommandRunOutcome::Cancelled => {
                    return Err(format!("proof command '{prog}' was cancelled"));
                }
            }
            let (receipt, record_error) = match pending {
                Some(p) => {
                    let run_outcome = ProofRunOutcome {
                        checks_run: vec![CheckRunRecord::passed_spec(&check, elapsed_ms)],
                        checks_skipped: Vec::new(),
                        door_class: impromptu_core::tool::DoorClass::Read,
                        touched_paths,
                        undo_ref: None,
                        tape_seq_range: None,
                    };
                    match tokio::task::spawn_blocking(move || {
                        let now = current_epoch_secs()?;
                        store.commit_workspace_proof(
                            &p,
                            &TreeDigestOptions::default(),
                            run_outcome,
                            now,
                        )
                    })
                    .await
                    .map_err(|e| format!("proof record task panicked: {e}"))?
                    {
                        Ok(r) => (Some(r), None),
                        Err(reason) => (None, Some(reason.to_string())),
                    }
                }
                None => (None, Some(miss_reason.to_string())),
            };
            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "cached": false,
                        "recorded": receipt.is_some(),
                        "miss_reason": miss_reason.to_string(),
                        "record_error": record_error,
                        "receipt": receipt,
                    })
                );
            } else if let Some(r) = receipt {
                println!(
                    "proof OK (recorded): suite={} tree={} receipt={} in {elapsed_ms}ms",
                    r.suite_name,
                    &r.tree_sha256[..12],
                    &r.receipt_sha256[..12]
                );
            } else {
                println!(
                    "proof OK (unrecorded: {}): suite={} in {elapsed_ms}ms",
                    record_error.as_deref().unwrap_or("unavailable"),
                    spec.suite
                );
            }
            Ok(())
        }
        FlywheelProofAction::Prune {
            cache_dir,
            max_age_secs,
            remove_corrupt,
        } => {
            let report = tokio::task::spawn_blocking(move || {
                let now = current_epoch_secs().map_err(|e| e.to_string())?;
                ProofReceiptStore::new(cache_dir).prune(now, max_age_secs, remove_corrupt)
            })
            .await
            .map_err(|e| format!("proof prune task panicked: {e}"))??;
            if json {
                println!("{}", serde_json::to_string(&report).map_err(|e| e.to_string())?);
            } else {
                println!(
                    "proof prune: scanned={} kept={} removed_expired={} removed_corrupt={}",
                    report.scanned, report.kept, report.removed_expired, report.removed_corrupt
                );
            }
            Ok(())
        }
    }
}
