//! Diff-verified review fast-track policy (`[swarm.review_fast_track]`).
//!
//! Allows small, single-scope, low-risk UI/copy/docs changes to advance from
//! `status:in_review` to `status:approved` without spawning a separate reviewer
//! agent, strictly when verified from the actual VCS diff by a
//! [`DiffStatProvider`] and bound to the exact `change_id` and `snapshot_hash`.
//!
//! Defaults to `enabled = false` (safe/off for OSS) and fails closed on every
//! ambiguity, inspection error, denied path, or snapshot mismatch.
//!
//! ## Strict exclusions
//!
//! In addition to Rust, build/config/script files, `tools/verify/`, `verifiers/`, `systemd/`,
//! `scripts/`, and protected roots (`core/`, `imp/`), fast-track always denies:
//! - instruction/skill/protocol/spec markdown and directories: `AGENTS.md`,
//!   `AGENT.md`, `SKILL.md`, `PROTOCOL.md` (case-insensitive, root or nested),
//!   and any `skill/`, `skills/`, `protocol/`, `agents/`, `agent/profiles/`, or `specs/`
//!   directory segment,
//! - newly created, renamed/copied, or unknown-status zero-deletion `.md` files
//!   (existing allowed `.md` edits remain eligible when `is_new == Some(false)`
//!   or when `is_new == None` with `deleted > 0` and no `old_path`),
//! - all paths under `clients/web/core/**` (including generated `clients/web/core/**/dist/**`),
//! - write-protected UI invariant suites (`clients/web/tests/invariants*.test.ts`).
//!
//! ## Generated `dist/` and `asset_manifest.json` rule
//!
//! Generated frontend artifacts under `<ui-path>/dist/**/*.{js,css,map}` and
//! `<ui-path>/**/asset_manifest.json` (where `<ui-path>` contains a `ui`
//! directory segment, outside `tests`/`__tests__` and without nested `dist/`
//! directories) qualify **only** when:
//! - every changed file in the diff is under a UI path (`clients/web/**`,
//!   `plugins/*/ui/**`, etc.) with zero denied build/config/script/Rust files,
//! - at least one non-test UI source file (`.ts`, `.tsx`, `.css`, `.html`,
//!   `.svg`, `.webmanifest`) in the diff has `> 0` changed lines, and
//! - no generated artifact is renamed or copied.
//!
//! Qualifying generated artifact lines are recorded in `dist_lines` (falling
//! back to `DiffStatReport::generated_lines` when `diff_cmd` omits or zeroes
//! generated file line counts) and excluded from both `non_test_lines` and
//! `total_lines`. Shared root/layer `clients/web/**/asset_manifest.json` files do not
//! add a second logical scope alongside a single plugin's `plugins/<p>/ui/**`
//! change. Hand-authored `.js` files outside `dist/` are never treated as
//! generated and fail closed to normal `1/1` review.

use async_trait::async_trait;
use crate::actors::canonical_actor_id;
use crate::store_util::sanitize_state_segment;
use crate::local_io::{run_command_pgid, scrub_std_child_env, try_load_config};
use impromptu_core::tool::ChildExit;
use impromptu_core::state::{
    opt_trimmed_str, Caller, CommitError, CommitOp, Precondition, StoreEvent,
};
use impromptu_core::state::{format_state_node_id, StoreBackend, StoreBackendExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

/// Default inclusive cap on non-test changed source/doc lines (excluding generated `dist/`).
pub const DEFAULT_FAST_TRACK_MAX_NON_TEST_LINES: usize = 100;
/// Default inclusive cap on total changed lines (non-test + test, excluding generated `dist/` and
/// `asset_manifest.json`). Setting `max_total_lines = 0` disables the total-line cap while keeping
/// `max_non_test_lines` enforced.
pub const DEFAULT_FAST_TRACK_MAX_TOTAL_LINES: usize = 500;
/// Default subprocess timeout for `diff_cmd` (kept well below the 30s Store RPC timeout).
pub const DEFAULT_FAST_TRACK_TIMEOUT_SECS: u64 = 15;

/// Default minimum Store review sample size before empirical widening may trigger.
pub const DEFAULT_CALIBRATION_MIN_SAMPLES: usize = 10;
/// Default rolling telemetry window (14 days in ms) for empirical review calibration.
pub const DEFAULT_CALIBRATION_WINDOW_MS: i64 = 14 * 24 * 60 * 60 * 1000;
/// Default minimum R1 pass rate (%) required before widening fast-track line caps.
pub const DEFAULT_CALIBRATION_MIN_R1_PASS_PCT: u8 = 90;
/// Default maximum fast-track escape rate (%) permitted for widening.
pub const DEFAULT_CALIBRATION_MAX_ESCAPE_PCT: u8 = 5;
/// Default widened `max_non_test_lines` applied only when all empirical calibration gates pass.
pub const DEFAULT_CALIBRATION_WIDENED_NON_TEST_LINES: usize = 250;
/// Default widened `max_total_lines` applied only when all empirical calibration gates pass.
pub const DEFAULT_CALIBRATION_WIDENED_TOTAL_LINES: usize = 1000;

/// Task-node `body` field storing a server-verified [`FastTrackReceipt`].
pub const BODY_FAST_TRACK_APPROVAL: &str = "fast_track_approval";
/// Task-node `body` field recording a revoked fast-track approval so the same change falls back to
/// `1/1` review instead of re-fast-tracking after a post-approval amendment.
pub const BODY_FAST_TRACK_INVALIDATED: &str = "fast_track_invalidated";
/// Environment variable forwarded to `submit_cmd` carrying the bound `snapshot_hash`.
pub const ENV_FAST_TRACK_SNAPSHOT_HASH: &str = "IMP_FAST_TRACK_SNAPSHOT_HASH";
/// Store event emitted when a task is fast-track approved from its verified diff.
pub const EVENT_REVIEW_FAST_TRACK_APPROVED: &str = "review.fast_track_approved";
/// Store event emitted when a fast-track approval is revoked due to a pre-submit snapshot change.
pub const EVENT_REVIEW_FAST_TRACK_INVALIDATED: &str = "review.fast_track_invalidated";
/// Actor-scoped `ProtectedWrites` state key prefix storing pre-verified
/// [`FastTrackStateReceipt`] nodes (`state:<dispatcher_principal>:swarm.fast_track_receipt.<task>`).
pub const STATE_FAST_TRACK_RECEIPT_KEY_PREFIX: &str = "swarm.fast_track_receipt.";
/// Marker substring identifying any actor-scoped fast-track receipt state node ID.
const STATE_FAST_TRACK_RECEIPT_ID_MARKER: &str = ":swarm.fast_track_receipt.";
/// Current schema version for [`FastTrackStateReceipt`].
pub const FAST_TRACK_STATE_RECEIPT_VERSION: u32 = 1;
const MAX_STATE_RECEIPT_CAS_ATTEMPTS: usize = 8;

const MAX_CHANGE_ID_LEN: usize = 128;
const SHA256_PREFIX: &str = "sha256:";
const SHA256_HEX_LEN: usize = 64;

const DENIED_FILENAMES_LOWER: &[&str] = &[
    "build",
    "build.bazel",
    "cargo.toml",
    "cargo.lock",
    "workspace",
    "workspace.bazel",
    "module.bazel",
    "metadata",
    "owners",
    "copy.bara.sky",
];

const DENIED_EXTENSIONS_LOWER: &[&str] = &[
    "rs", "bzl", "proto", "toml", "sh", "bash", "zsh", "py", "lock", "json", "yaml", "yml",
    "service", "timer", "socket", "in",
];

const DENIED_INSTRUCTION_FILENAMES_LOWER: &[&str] =
    &["agents.md", "agent.md", "claude.md", "gemini.md", "skill.md", "protocol.md", "spec.md"];

const DENIED_ANYWHERE_DIRS_LOWER: &[&str] = &["verifiers", "systemd", "scripts"];
const DENIED_INSTRUCTION_DIRS_LOWER: &[&str] =
    &["skill", "skills", "protocol", "agents", "specs"];
const DENIED_PRE_UI_DIRS_LOWER: &[&str] = &["core", "imp"];
const GENERATED_ASSET_MANIFEST: &str = "asset_manifest.json";
const ALLOWED_UI_EXTENSIONS: &[&str] = &["css", "ts", "tsx", "html", "svg", "webmanifest"];
const ALLOWED_DIST_EXTENSIONS: &[&str] = &["js", "css", "map"];

fn default_max_non_test_lines() -> usize {
    DEFAULT_FAST_TRACK_MAX_NON_TEST_LINES
}

fn default_max_total_lines() -> usize {
    DEFAULT_FAST_TRACK_MAX_TOTAL_LINES
}

fn default_timeout_secs() -> u64 {
    DEFAULT_FAST_TRACK_TIMEOUT_SECS
}

fn default_cal_min_samples() -> usize {
    DEFAULT_CALIBRATION_MIN_SAMPLES
}

fn default_cal_window_ms() -> i64 {
    DEFAULT_CALIBRATION_WINDOW_MS
}

fn default_cal_min_r1_pass_pct() -> u8 {
    DEFAULT_CALIBRATION_MIN_R1_PASS_PCT
}

fn default_cal_max_escape_pct() -> u8 {
    DEFAULT_CALIBRATION_MAX_ESCAPE_PCT
}

fn default_cal_widened_non_test_lines() -> usize {
    DEFAULT_CALIBRATION_WIDENED_NON_TEST_LINES
}

fn default_cal_widened_total_lines() -> usize {
    DEFAULT_CALIBRATION_WIDENED_TOTAL_LINES
}

/// Opt-in empirical calibration config under `[swarm.review_fast_track.calibration]`.
///
/// Measures historical R1 pass rate and post-approval escape rates from Store review events over
/// `window_ms`; widens only line-count thresholds when all empirical gates pass (and never bypasses
/// protected-path exclusions).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct FastTrackCalibrationConfig {
    /// Master switch for empirical threshold widening (defaults to `false`).
    pub enabled: bool,
    /// Minimum R1 reviewed sample count required inside `window_ms` before widening applies.
    #[serde(default = "default_cal_min_samples")]
    pub min_samples: usize,
    /// Rolling lookback window (ms) over Store review events (default 14 days).
    #[serde(default = "default_cal_window_ms")]
    pub window_ms: i64,
    /// Minimum R1 pass rate (%) required to widen thresholds (default 90%).
    #[serde(default = "default_cal_min_r1_pass_pct")]
    pub min_r1_pass_rate_pct: u8,
    /// Maximum post-approval fast-track escape rate (%) allowed for widening (default 5%).
    #[serde(default = "default_cal_max_escape_pct")]
    pub max_escape_rate_pct: u8,
    /// Widened `max_non_test_lines` cap when all empirical gates pass.
    #[serde(default = "default_cal_widened_non_test_lines")]
    pub widened_max_non_test_lines: usize,
    /// Widened `max_total_lines` cap (`0` = unlimited test lines) when all empirical gates pass.
    #[serde(default = "default_cal_widened_total_lines")]
    pub widened_max_total_lines: usize,
}

impl Default for FastTrackCalibrationConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            min_samples: DEFAULT_CALIBRATION_MIN_SAMPLES,
            window_ms: DEFAULT_CALIBRATION_WINDOW_MS,
            min_r1_pass_rate_pct: DEFAULT_CALIBRATION_MIN_R1_PASS_PCT,
            max_escape_rate_pct: DEFAULT_CALIBRATION_MAX_ESCAPE_PCT,
            widened_max_non_test_lines: DEFAULT_CALIBRATION_WIDENED_NON_TEST_LINES,
            widened_max_total_lines: DEFAULT_CALIBRATION_WIDENED_TOTAL_LINES,
        }
    }
}

impl FastTrackCalibrationConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.min_samples == 0 {
            return Err("swarm.review_fast_track.calibration.min_samples must be >= 1".into());
        }
        if self.window_ms <= 0 {
            return Err("swarm.review_fast_track.calibration.window_ms must be >= 1".into());
        }
        if self.min_r1_pass_rate_pct > 100 {
            return Err(
                "swarm.review_fast_track.calibration.min_r1_pass_rate_pct must be <= 100".into(),
            );
        }
        if self.max_escape_rate_pct > 100 {
            return Err(
                "swarm.review_fast_track.calibration.max_escape_rate_pct must be <= 100".into(),
            );
        }
        if self.widened_max_non_test_lines == 0 {
            return Err(
                "swarm.review_fast_track.calibration.widened_max_non_test_lines must be >= 1".into(),
            );
        }
        if self.widened_max_total_lines != 0
            && self.widened_max_non_test_lines > self.widened_max_total_lines
        {
            return Err(format!(
                "swarm.review_fast_track.calibration.widened_max_non_test_lines ({}) must be <= widened_max_total_lines ({})",
                self.widened_max_non_test_lines, self.widened_max_total_lines
            ));
        }
        Ok(())
    }
}

/// Configuration for `[swarm.review_fast_track]` (opt-in; `enabled` defaults to `false`).
///
/// Stored as a sibling of `[swarm.task_dispatch]` and `[swarm.pools]` so older
/// `deny_unknown_fields` rollback binaries continue parsing persisted configs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ReviewFastTrackConfig {
    /// Master switch; defaults to `false` (safe for OSS).
    pub enabled: bool,
    /// Inclusive maximum changed non-test source/doc lines (excluding generated `dist/`).
    #[serde(default = "default_max_non_test_lines")]
    pub max_non_test_lines: usize,
    /// Inclusive maximum total changed lines across non-test and test files (excluding generated
    /// `dist/` and `asset_manifest.json`). `0` allows unlimited test lines while keeping
    /// `max_non_test_lines` enforced.
    #[serde(default = "default_max_total_lines")]
    pub max_total_lines: usize,
    /// Optional argv invoked to inspect a pending change's actual VCS diff and print a JSON
    /// [`DiffStatReport`] on stdout. When omitted (and no in-process [`DiffStatProvider`] is
    /// attached), fast-track fails closed to normal `1/1` review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_cmd: Option<Vec<String>>,
    /// Hard wall-clock timeout (seconds) for `diff_cmd`.
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    /// Empirical R1 pass/escape calibration settings (`[swarm.review_fast_track.calibration]`).
    #[serde(default)]
    pub calibration: FastTrackCalibrationConfig,
}

impl Default for ReviewFastTrackConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_non_test_lines: DEFAULT_FAST_TRACK_MAX_NON_TEST_LINES,
            max_total_lines: DEFAULT_FAST_TRACK_MAX_TOTAL_LINES,
            diff_cmd: None,
            timeout_secs: DEFAULT_FAST_TRACK_TIMEOUT_SECS,
            calibration: FastTrackCalibrationConfig::default(),
        }
    }
}

impl ReviewFastTrackConfig {
    /// Strictly validates `[swarm.review_fast_track]` bounds and command argv.
    pub fn validate(&self) -> Result<(), String> {
        if self.max_non_test_lines == 0 {
            return Err("swarm.review_fast_track.max_non_test_lines must be >= 1".into());
        }
        if self.max_total_lines != 0 && self.max_non_test_lines > self.max_total_lines {
            return Err(format!(
                "swarm.review_fast_track.max_non_test_lines ({}) must be <= max_total_lines ({}) (or set max_total_lines = 0 for unlimited test lines)",
                self.max_non_test_lines, self.max_total_lines
            ));
        }
        if self.timeout_secs == 0 {
            return Err("swarm.review_fast_track.timeout_secs must be >= 1".into());
        }
        if let Some(ref argv) = self.diff_cmd {
            let Some(prog) = argv.first() else {
                return Err("swarm.review_fast_track.diff_cmd must be non-empty when set".into());
            };
            if prog.trim().is_empty() {
                return Err(
                    "swarm.review_fast_track.diff_cmd[0] must be a non-empty executable".into(),
                );
            }
            if argv.iter().any(|a| a.contains('\0')) {
                return Err("swarm.review_fast_track.diff_cmd must not contain NUL bytes".into());
            }
        }
        self.calibration.validate()?;
        Ok(())
    }

    /// Loads `[swarm.review_fast_track]` from a parsed root config value, failing closed on
    /// malformed tables or unknown fields.
    pub fn from_config_root(root: &Value, cp: &Path) -> Result<Self, String> {
        let Some(swarm) = root.get("swarm") else {
            return Ok(Self::default());
        };
        let swarm_obj = swarm
            .as_object()
            .ok_or_else(|| format!("invalid [swarm] in {}: expected table", cp.display()))?;
        let Some(ft) = swarm_obj.get("review_fast_track") else {
            return Ok(Self::default());
        };
        let parsed: Self = serde_json::from_value(ft.clone()).map_err(|e| {
            format!("invalid [swarm.review_fast_track] in {}: {e}", cp.display())
        })?;
        parsed.validate()?;
        Ok(parsed)
    }

    /// Loads `[swarm.review_fast_track]` from `config_path` when present.
    pub fn from_config_path(config_path: Option<&Path>) -> Result<Self, String> {
        let Some(cp) = config_path.filter(|p| p.exists()) else {
            return Ok(Self::default());
        };
        let root: Value = try_load_config(cp)?;
        Self::from_config_root(&root, cp)
    }
}

/// Per-file diff statistics returned by a [`DiffStatProvider`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiffFileStat {
    /// Repo-relative POSIX path (no leading `/`, `..`, `.`, or `\`).
    pub path: String,
    /// Prior repo-relative path for renames or copies; validated alongside `path`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub added: usize,
    pub deleted: usize,
    #[serde(default)]
    pub binary: bool,
    /// True for symlinks, submodules, executables, or any non-`100644` file mode.
    #[serde(default)]
    pub special_mode: bool,
    /// Explicit creation status when known from the VCS diff (`Some(true)` for newly added, copied,
    /// or untracked files; `Some(false)` for existing-file edits, deletions, or renames; `None`
    /// when omitted/unknown by the provider).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_new: Option<bool>,
}

/// Verified VCS diff summary for a single pending change snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiffStatReport {
    /// Canonical change identifier verified directly from VCS.
    pub change_id: String,
    /// Cryptographic snapshot digest (`sha256:<64 lowercase hex>`).
    pub snapshot_hash: String,
    pub files: Vec<DiffFileStat>,
    /// Optional generated frontend line count reported separately by `diff_cmd` (excluded from
    /// `non_test_lines` and `total_lines`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated_lines: Option<usize>,
}

/// Request passed to a [`DiffStatProvider`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffInspectRequest {
    pub task_id: String,
    pub change_id: String,
    pub workspace_id: Option<String>,
    pub workspace_path: Option<String>,
}

impl DiffInspectRequest {
    /// Builds a request from a task ID and task `body`, returning `None` when `pending_change`
    /// (or legacy `pending_cl`) is absent or invalid.
    pub fn from_task_body(task_id: &str, body: &Value) -> Option<Self> {
        let raw_change = extract_pending_change_id(body)?;
        let change_id = normalize_change_id(&raw_change).ok()?;
        Some(Self {
            task_id: task_id.to_string(),
            change_id,
            workspace_id: opt_trimmed_str(body.get("workspace_id").and_then(Value::as_str))
                .map(str::to_string),
            workspace_path: opt_trimmed_str(body.get("workspace_path").and_then(Value::as_str))
                .map(str::to_string),
        })
    }
}

/// Pluggable VCS diff-stat provider (keeps OSS `packages/swarm` free of vendor VCS logic).
#[async_trait]
pub trait DiffStatProvider: Send + Sync {
    async fn inspect(&self, req: &DiffInspectRequest) -> Result<DiffStatReport, String>;
}

/// Cloneable, `Debug`/`Eq`-compatible wrapper for an optional in-process [`DiffStatProvider`].
#[derive(Clone, Default)]
pub struct OptionalDiffProvider(pub Option<Arc<dyn DiffStatProvider>>);

impl fmt::Debug for OptionalDiffProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Some(_) => f.write_str("Some(<DiffStatProvider>)"),
            None => f.write_str("None"),
        }
    }
}

impl PartialEq for OptionalDiffProvider {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl Eq for OptionalDiffProvider {}

/// Subprocess-backed [`DiffStatProvider`] executing `diff_cmd` in an isolated process group with
/// scrubbed secrets and a bounded timeout.
#[derive(Clone, Debug)]
pub struct CmdDiffStatProvider {
    pub argv: Vec<String>,
    pub timeout: Duration,
}

impl CmdDiffStatProvider {
    pub fn from_config(cfg: &ReviewFastTrackConfig) -> Option<Self> {
        let argv = cfg.diff_cmd.as_ref().filter(|v| !v.is_empty())?.clone();
        Some(Self { argv, timeout: Duration::from_secs(cfg.timeout_secs.max(1)) })
    }
}

fn set_or_remove_std_env(cmd: &mut Command, key: &str, val: Option<&str>) {
    match val.map(str::trim).filter(|s| !s.is_empty()) {
        Some(v) => {
            cmd.env(key, v);
        }
        None => {
            cmd.env_remove(key);
        }
    }
}

#[async_trait]
impl DiffStatProvider for CmdDiffStatProvider {
    async fn inspect(&self, req: &DiffInspectRequest) -> Result<DiffStatReport, String> {
        let Some((prog, args)) = self.argv.split_first() else {
            return Err("review fast-track diff_cmd is empty".into());
        };
        let clean_change = normalize_change_id(&req.change_id)?;
        let stdin_payload = serde_json::to_vec(&json!({
            "id": req.task_id,
            "body": {
                "pending_change": clean_change,
                "workspace_id": req.workspace_id,
                "workspace_path": req.workspace_path,
            }
        }))
        .map_err(|e| format!("serialize diff_cmd stdin payload: {e}"))?;

        let mut cmd = Command::new(prog);
        cmd.args(args);
        scrub_std_child_env(&mut cmd);
        cmd.env("IMP_TASK_ID", &req.task_id);
        set_or_remove_std_env(&mut cmd, "IMP_PENDING_CL", Some(&clean_change));
        set_or_remove_std_env(&mut cmd, "IMP_SUBMITTED_CL", None);
        set_or_remove_std_env(&mut cmd, "IMP_WORKSPACE_ID", req.workspace_id.as_deref());
        set_or_remove_std_env(&mut cmd, "IMP_WORKSPACE_PATH", req.workspace_path.as_deref());

        let outcome = run_command_pgid(cmd, Some(&stdin_payload), self.timeout, None)
            .await
            .map_err(|e| format!("failed to run diff_cmd '{prog}': {e}"))?;
        match outcome.exit {
            ChildExit::Exited { code: 0 } => {
                let text = std::str::from_utf8(&outcome.stdout)
                    .map_err(|e| format!("diff_cmd stdout is not valid UTF-8: {e}"))?;
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    return Err("diff_cmd produced empty stdout".into());
                }
                serde_json::from_str::<DiffStatReport>(trimmed)
                    .map_err(|e| format!("diff_cmd returned invalid JSON DiffStatReport: {e}"))
            }
            ChildExit::Exited { code } => {
                let err = String::from_utf8_lossy(&outcome.stderr).trim().to_string();
                let detail = if err.is_empty() {
                    String::from_utf8_lossy(&outcome.stdout).trim().to_string()
                } else {
                    err
                };
                Err(format!("diff_cmd exited {code}: {detail}"))
            }
            ChildExit::Signaled { signal } => {
                Err(format!("diff_cmd terminated by signal {signal}"))
            }
            ChildExit::TimedOut => {
                Err(format!("diff_cmd timed out after {}s", self.timeout.as_secs()))
            }
            ChildExit::Cancelled => Err("diff_cmd was cancelled".into()),
        }
    }
}

/// Machine-readable fast-track approval receipt bound to an exact change snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FastTrackReceipt {
    pub change_id: String,
    pub snapshot_hash: String,
    pub non_test_lines: usize,
    pub test_lines: usize,
    pub dist_lines: usize,
    pub total_lines: usize,
    pub file_count: usize,
    pub scope: String,
    pub files: Vec<String>,
    pub summary: String,
    pub approved_at_ms: i64,
}

impl FastTrackReceipt {
    /// Returns `true` when all diff-derived fields (everything except `approved_at_ms`) match
    /// `verified` verbatim.
    pub fn matches_verified(&self, verified: &Self) -> bool {
        self.change_id == verified.change_id
            && self.snapshot_hash == verified.snapshot_hash
            && self.non_test_lines == verified.non_test_lines
            && self.test_lines == verified.test_lines
            && self.dist_lines == verified.dist_lines
            && self.total_lines == verified.total_lines
            && self.file_count == verified.file_count
            && self.scope == verified.scope
            && self.files == verified.files
            && self.summary == verified.summary
    }

    /// Parses `body.fast_track_approval` when present and non-null.
    pub fn from_task_body(body: &Value) -> Result<Option<Self>, String> {
        let Some(raw) = body.get(BODY_FAST_TRACK_APPROVAL).filter(|v| !v.is_null()) else {
            return Ok(None);
        };
        serde_json::from_value::<Self>(raw.clone())
            .map(Some)
            .map_err(|e| format!("invalid body.{BODY_FAST_TRACK_APPROVAL}: {e}"))
    }

    /// Validates pure structural invariants of this receipt in memory (zero subprocesses, zero
    /// external I/O) against `(max_non_test_lines, max_total_lines)`.
    pub fn verify_structural_limits(
        &self,
        expected_change_id: &str,
        max_non_test_lines: usize,
        max_total_lines: usize,
    ) -> Result<(), String> {
        let expected = normalize_change_id(expected_change_id)?;
        let actual = normalize_change_id(&self.change_id)?;
        if actual != expected || self.change_id != expected {
            return Err(format!(
                "receipt change_id '{}' does not match expected '{expected}'",
                self.change_id
            ));
        }
        validate_snapshot_hash(&self.snapshot_hash)?;
        if self.files.is_empty() || self.file_count != self.files.len() {
            return Err(format!(
                "receipt file_count ({}) does not match non-empty files ({})",
                self.file_count,
                self.files.len()
            ));
        }
        let mut seen = BTreeSet::new();
        let mut scopes = BTreeSet::new();
        let mut has_generated = self.dist_lines > 0;
        let mut has_non_ui = false;
        let mut has_ui_source = false;
        for path in &self.files {
            let segs = validate_rel_path(path)?;
            if !seen.insert(path.as_str()) {
                return Err(format!("duplicate file path '{path}' in receipt"));
            }
            let cls = classify_path(path, &segs)?;
            match cls {
                FileClass::UiSource => has_ui_source = true,
                FileClass::Doc => has_non_ui = true,
                FileClass::UiDist | FileClass::UiAssetManifest => has_generated = true,
                FileClass::UiDoc | FileClass::UiTest => {}
            }
            let is_shared_manifest = cls == FileClass::UiAssetManifest
                && match segs.as_slice() {
                    ["clients", "web", ..] => true,
                    [layer, "ui", ..] => !matches!(*layer, "packages" | "plugins" | "agent"),
                    _ => false,
                };
            if !is_shared_manifest {
                scopes.insert(logical_scope(&segs));
            }
        }
        if has_generated && has_non_ui {
            return Err(
                "generated UI artifacts require all changed files to be under UI paths".into(),
            );
        }
        if has_generated && (!has_ui_source || self.non_test_lines == 0) {
            return Err(
                "generated UI artifacts require at least one changed non-test UI source file"
                    .into(),
            );
        }
        if scopes.len() != 1 || scopes.iter().next().map(String::as_str) != Some(self.scope.as_str())
        {
            return Err(format!("receipt scope '{}' does not match single-scope files", self.scope));
        }
        let total = self
            .non_test_lines
            .checked_add(self.test_lines)
            .ok_or_else(|| "receipt total_lines overflow".to_string())?;
        if total == 0 || self.total_lines != total {
            return Err(format!(
                "receipt total_lines ({}) does not match non-empty non_test + test ({total})",
                self.total_lines
            ));
        }
        if self.non_test_lines > max_non_test_lines {
            return Err(format!(
                "receipt non_test_lines ({}) exceeds max_non_test_lines ({max_non_test_lines})",
                self.non_test_lines
            ));
        }
        if max_total_lines > 0 && self.total_lines > max_total_lines {
            return Err(format!(
                "receipt total_lines ({}) exceeds max_total_lines ({max_total_lines})",
                self.total_lines
            ));
        }
        let expected_summary = format_fast_track_summary(self.non_test_lines, self.file_count);
        if self.summary != expected_summary {
            return Err("receipt summary does not match canonical fast-track summary".into());
        }
        Ok(())
    }
}

/// Returns the `ProtectedWrites`-guarded state node ID holding the pre-verified
/// [`FastTrackStateReceipt`] for `(dispatcher_principal, task_id)`.
pub fn fast_track_receipt_state_id(
    dispatcher_principal: &str,
    task_id: &str,
) -> Result<String, String> {
    let tid = opt_trimmed_str(Some(task_id))
        .ok_or_else(|| "fast-track receipt task_id must not be empty".to_string())?;
    let canon = canonical_actor_id(dispatcher_principal)?;
    let key = format!("{STATE_FAST_TRACK_RECEIPT_KEY_PREFIX}{}", sanitize_state_segment(tid));
    format_state_node_id(&canon, &key)
}

/// Returns `true` when `node_id` addresses a `swarm.fast_track_receipt.*` state node.
pub fn is_fast_track_receipt_state_id(node_id: &str) -> bool {
    let trimmed = node_id.trim();
    trimmed.starts_with("state:")
        && (trimmed.contains(STATE_FAST_TRACK_RECEIPT_ID_MARKER)
            || trimmed
                .strip_prefix("state:")
                .is_some_and(|rest| rest.starts_with(STATE_FAST_TRACK_RECEIPT_KEY_PREFIX)))
}

/// Out-of-band supervisor attestation persisted in a `ProtectedWrites`-guarded `state:*` node so
/// `ReviewGate::on_before` verifies fast-track transitions in pure O(1) Store reads with zero
/// subprocess spawns and zero event-log scans.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FastTrackStateReceipt {
    pub schema_version: u32,
    pub task_id: String,
    pub task_version: u64,
    pub revision: String,
    pub within_limits: bool,
    pub max_non_test_lines: usize,
    pub max_total_lines: usize,
    pub verified_by: String,
    pub verified_at_ms: i64,
    pub receipt: FastTrackReceipt,
}

/// Expected task/caller binding checked in pure O(1) against a [`FastTrackStateReceipt`].
#[derive(Clone, Copy, Debug)]
pub struct FastTrackStateCheck<'a> {
    pub base_cfg: &'a ReviewFastTrackConfig,
    pub task_id: &'a str,
    pub expected_task_version: u64,
    pub expected_revision: &'a str,
    pub expected_verifier: &'a str,
}

impl FastTrackStateReceipt {
    /// Builds a validated supervisor state receipt from an out-of-band-evaluated [`FastTrackReceipt`]
    /// and the effective (calibrated) [`ReviewFastTrackConfig`].
    pub fn build(
        task_id: &str,
        task_version: u64,
        effective_cfg: &ReviewFastTrackConfig,
        verified_by: &str,
        receipt: FastTrackReceipt,
    ) -> Result<Self, String> {
        if !effective_cfg.enabled {
            return Err("review fast-track is disabled".into());
        }
        effective_cfg.validate()?;
        let tid = opt_trimmed_str(Some(task_id))
            .ok_or_else(|| "fast-track state receipt task_id must not be empty".to_string())?
            .to_string();
        if task_version == 0 {
            return Err("fast-track state receipt task_version must be >= 1".into());
        }
        let verifier = canonical_actor_id(verified_by)?;
        let revision = normalize_change_id(&receipt.change_id)?;
        receipt.verify_structural_limits(
            &revision,
            effective_cfg.max_non_test_lines,
            effective_cfg.max_total_lines,
        )?;
        let verified_at_ms = receipt.approved_at_ms;
        Ok(Self {
            schema_version: FAST_TRACK_STATE_RECEIPT_VERSION,
            task_id: tid,
            task_version,
            revision,
            within_limits: true,
            max_non_test_lines: effective_cfg.max_non_test_lines,
            max_total_lines: effective_cfg.max_total_lines,
            verified_by: verifier,
            verified_at_ms,
            receipt,
        })
    }

    /// Strictly parses a [`FastTrackStateReceipt`] from a `state:*` node body.
    pub fn from_state_body(body: &Value) -> Result<Self, String> {
        serde_json::from_value::<Self>(body.clone())
            .map_err(|e| format!("invalid fast-track state receipt: {e}"))
    }

    /// Verifies `self` in pure O(1) against `check` (both when committing the state node and when
    /// validating an `in_review -> approved` transition).
    pub fn verify_binding(&self, check: &FastTrackStateCheck<'_>) -> Result<(), String> {
        if !check.base_cfg.enabled {
            return Err("review fast-track is disabled".into());
        }
        check.base_cfg.validate()?;
        if self.schema_version != FAST_TRACK_STATE_RECEIPT_VERSION {
            return Err(format!(
                "unsupported fast-track state receipt schema_version {} (expected {FAST_TRACK_STATE_RECEIPT_VERSION})",
                self.schema_version
            ));
        }
        if !self.within_limits {
            return Err("fast-track state receipt has within_limits=false".into());
        }
        if self.task_id != check.task_id {
            return Err(format!(
                "fast-track state receipt task_id '{}' does not match '{}'",
                self.task_id, check.task_id
            ));
        }
        if self.task_version == 0 || self.task_version != check.expected_task_version {
            return Err(format!(
                "stale fast-track state receipt for '{}': receipt task_version {} != current {}",
                check.task_id, self.task_version, check.expected_task_version
            ));
        }
        let expected_rev = normalize_change_id(check.expected_revision)?;
        if self.revision != expected_rev {
            return Err(format!(
                "fast-track state receipt revision '{}' does not match pending_cl '{expected_rev}'",
                self.revision
            ));
        }
        let expected_actor = canonical_actor_id(check.expected_verifier)?;
        if canonical_actor_id(&self.verified_by)? != expected_actor {
            return Err(format!(
                "fast-track state receipt verified_by '{}' does not match authorized dispatcher '{expected_actor}'",
                self.verified_by
            ));
        }
        self.verify_effective_limits_allowed(check.base_cfg)?;
        self.receipt.verify_structural_limits(
            &expected_rev,
            self.max_non_test_lines,
            self.max_total_lines,
        )
    }

    /// Verifies `self` AND an incoming `body.fast_track_approval` in pure O(1).
    pub fn verify_entry(
        &self,
        check: &FastTrackStateCheck<'_>,
        claimed: &FastTrackReceipt,
    ) -> Result<(), String> {
        self.verify_binding(check)?;
        if !claimed.matches_verified(&self.receipt) {
            return Err(format!(
                "body.{BODY_FAST_TRACK_APPROVAL} does not match pre-committed supervisor FastTrackReceipt (claimed snapshot {}, verified {})",
                claimed.snapshot_hash, self.receipt.snapshot_hash
            ));
        }
        Ok(())
    }

    /// Verifies in pure O(1) that a retained `body.fast_track_approval` on an already `approved` or
    /// `done` task matches this pre-committed supervisor state receipt (independent of subsequent
    /// `task_version` increments or live `[swarm.review_fast_track].enabled` toggles).
    pub fn verify_retained(
        &self,
        task_id: &str,
        expected_verifier: &str,
        retained: &FastTrackReceipt,
    ) -> Result<(), String> {
        if self.schema_version != FAST_TRACK_STATE_RECEIPT_VERSION {
            return Err(format!(
                "unsupported fast-track state receipt schema_version {}",
                self.schema_version
            ));
        }
        if !self.within_limits {
            return Err("fast-track state receipt has within_limits=false".into());
        }
        if self.task_id != task_id {
            return Err(format!(
                "fast-track state receipt task_id '{}' does not match '{task_id}'",
                self.task_id
            ));
        }
        let expected_actor = canonical_actor_id(expected_verifier)?;
        if canonical_actor_id(&self.verified_by)? != expected_actor {
            return Err(format!(
                "fast-track state receipt verified_by '{}' does not match authorized dispatcher '{expected_actor}'",
                self.verified_by
            ));
        }
        if self.revision != retained.change_id || !retained.matches_verified(&self.receipt) {
            return Err(format!(
                "retained body.{BODY_FAST_TRACK_APPROVAL} on '{task_id}' does not match supervisor FastTrackReceipt"
            ));
        }
        self.receipt.verify_structural_limits(
            &self.revision,
            self.max_non_test_lines,
            self.max_total_lines,
        )
    }

    fn verify_effective_limits_allowed(&self, base: &ReviewFastTrackConfig) -> Result<(), String> {
        if self.max_non_test_lines == 0 {
            return Err("fast-track state receipt max_non_test_lines must be >= 1".into());
        }
        let allowed_non_test = if base.calibration.enabled {
            base.max_non_test_lines.max(base.calibration.widened_max_non_test_lines)
        } else {
            base.max_non_test_lines
        };
        if self.max_non_test_lines > allowed_non_test {
            return Err(format!(
                "fast-track state receipt max_non_test_lines ({}) exceeds allowed ceiling ({allowed_non_test})",
                self.max_non_test_lines
            ));
        }
        let allowed_total = if !base.calibration.enabled {
            base.max_total_lines
        } else if base.max_total_lines == 0 || base.calibration.widened_max_total_lines == 0 {
            0
        } else {
            base.max_total_lines.max(base.calibration.widened_max_total_lines)
        };
        if allowed_total > 0 && (self.max_total_lines == 0 || self.max_total_lines > allowed_total)
        {
            return Err(format!(
                "fast-track state receipt max_total_lines ({}) exceeds allowed ceiling ({allowed_total})",
                self.max_total_lines
            ));
        }
        Ok(())
    }
}

/// Persists a `ProtectedWrites`-guarded [`FastTrackStateReceipt`] for `caller` before transitioning
/// `state_receipt.task_id` from `status:in_review` to `status:approved`.
pub fn commit_fast_track_state_receipt(
    store: &dyn StoreBackend,
    caller: &Caller,
    state_receipt: &FastTrackStateReceipt,
) -> Result<String, String> {
    let sid = fast_track_receipt_state_id(&caller.principal, &state_receipt.task_id)?;
    let body = serde_json::to_value(state_receipt)
        .map_err(|e| format!("serialize fast-track state receipt: {e}"))?;
    for _ in 0..MAX_STATE_RECEIPT_CAS_ATTEMPTS {
        let existing = store
            .node_get(&sid)
            .map_err(|e| format!("read fast-track state receipt '{sid}': {e}"))?;
        if let Some(ref cur) = existing {
            if !cur.deleted && cur.body == body {
                return Ok(sid);
            }
        }
        let pre = [Precondition::NodeVersion {
            id: sid.clone(),
            expected: existing.as_ref().map_or(0, |n| n.version),
        }];
        let ops = [CommitOp::PutNode {
            id: Some(sid.clone()),
            tags: vec!["state".to_string()],
            owner: caller.principal.clone(),
            body: body.clone(),
        }];
        match store.commit_as(caller, &pre, &ops) {
            Ok(_) => return Ok(sid),
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(e) => return Err(format!("commit fast-track state receipt '{sid}': {e}")),
        }
    }
    Err(format!(
        "commit fast-track state receipt '{sid}': CAS exhausted after {MAX_STATE_RECEIPT_CAS_ATTEMPTS} attempts"
    ))
}

/// Outcome of evaluating a [`DiffStatReport`] against [`ReviewFastTrackConfig`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FastTrackDecision {
    Eligible(FastTrackReceipt),
    Ineligible(String),
}

/// Formats the canonical human- and machine-readable fast-track audit summary line.
pub fn format_fast_track_summary(non_test_lines: usize, file_count: usize) -> String {
    format!(
        "fast-track approved: {non_test_lines} non-test lines across {file_count} UI/doc file(s), 0 Rust/build/config files"
    )
}

/// Returns `true` when `body.fast_track_invalidated` blocks fast-tracking `change_id` (failing
/// closed if the marker is present and malformed).
pub fn is_fast_track_invalidated_for(body: &Value, change_id: &str) -> bool {
    let Some(raw) = body.get(BODY_FAST_TRACK_INVALIDATED).filter(|v| !v.is_null()) else {
        return false;
    };
    let Some(marked_raw) = raw.get("change_id").and_then(Value::as_str) else {
        return true;
    };
    match (normalize_change_id(marked_raw), normalize_change_id(change_id)) {
        (Ok(a), Ok(b)) => a == b,
        _ => true,
    }
}

pub use crate::checkpoint::{
    extract_change_value_token, extract_pending_change_id, extract_submitted_change_id,
    select_change_field,
};

/// Strictly validates and normalizes a pending change identifier.
///
/// Positive numeric IDs (with or without a case-insensitive `cl/` prefix) normalize to canonical
/// base-10 digits; non-numeric VCS IDs must consist solely of `[A-Za-z0-9._-]` without leading `-`
/// or `..`.
pub fn normalize_change_id(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("change_id is empty".into());
    }
    if trimmed.len() > MAX_CHANGE_ID_LEN {
        return Err(format!("change_id exceeds {MAX_CHANGE_ID_LEN} bytes"));
    }
    if trimmed.starts_with('-') || trimmed.contains("..") {
        return Err(format!("invalid change_id '{trimmed}'"));
    }
    if let Some(rest) =
        trimmed.get(..3).filter(|p| p.eq_ignore_ascii_case("cl/")).map(|_| &trimmed[3..])
    {
        if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("invalid change_id '{trimmed}': expected positive digits after cl/"));
        }
        let n = rest
            .parse::<u64>()
            .ok()
            .filter(|&v| v > 0)
            .ok_or_else(|| format!("invalid change_id '{trimmed}': must be > 0"))?;
        return Ok(n.to_string());
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        let n = trimmed
            .parse::<u64>()
            .ok()
            .filter(|&v| v > 0)
            .ok_or_else(|| format!("invalid change_id '{trimmed}': must be > 0"))?;
        return Ok(n.to_string());
    }
    if !trimmed.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')) {
        return Err(format!("invalid change_id '{trimmed}': contains disallowed characters"));
    }
    Ok(trimmed.to_string())
}

/// Validates a `sha256:<64 lowercase hex>` snapshot digest.
pub fn validate_snapshot_hash(raw: &str) -> Result<(), String> {
    let Some(hex) = raw.strip_prefix(SHA256_PREFIX) else {
        return Err("snapshot_hash must start with 'sha256:'".into());
    };
    if hex.len() != SHA256_HEX_LEN
        || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err("snapshot_hash must be 'sha256:' followed by 64 lowercase hex digits".into());
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileClass {
    UiSource,
    UiTest,
    UiDist,
    UiAssetManifest,
    UiDoc,
    Doc,
}

impl FileClass {
    fn is_generated(self) -> bool {
        matches!(self, Self::UiDist | Self::UiAssetManifest)
    }

    fn is_doc(self) -> bool {
        matches!(self, Self::UiDoc | Self::Doc)
    }
}

fn validate_rel_path(path: &str) -> Result<Vec<&str>, String> {
    if path.is_empty() {
        return Err("empty file path in diff".into());
    }
    if path.starts_with('/') || path.ends_with('/') {
        return Err(format!("path '{path}' must be relative without leading/trailing '/'"));
    }
    if path.chars().any(|c| c == '\\' || c == ':' || c == '\0' || c.is_control()) {
        return Err(format!("path '{path}' contains disallowed characters"));
    }
    let mut segs = Vec::new();
    for seg in path.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(format!("path '{path}' contains invalid segment '{seg}'"));
        }
        if seg.starts_with('.') {
            return Err(format!("path '{path}' touches hidden segment '{seg}'"));
        }
        segs.push(seg);
    }
    Ok(segs)
}

fn is_test_filename(file_name: &str) -> bool {
    file_name.ends_with(".test.ts")
        || file_name.ends_with(".spec.ts")
        || file_name.ends_with("_test.ts")
        || file_name.ends_with(".test.tsx")
        || file_name.ends_with(".spec.tsx")
        || file_name.ends_with("_test.tsx")
}

fn classify_path(path: &str, segs: &[&str]) -> Result<FileClass, String> {
    let file_name = *segs.last().ok_or_else(|| "empty file path in diff".to_string())?;
    let dirs = &segs[..segs.len() - 1];
    let file_lower = file_name.to_ascii_lowercase();

    if DENIED_FILENAMES_LOWER.contains(&file_lower.as_str()) || file_lower.starts_with("cargo.") {
        return Err(format!("denied build/config file '{path}'"));
    }
    if DENIED_INSTRUCTION_FILENAMES_LOWER.contains(&file_lower.as_str()) {
        return Err(format!("denied instruction/skill file '{path}' requires 1/1 review"));
    }

    let ui_idx = if dirs.starts_with(&["clients", "web"]) {
        Some(1)
    } else {
        dirs.iter().position(|d| *d == "ui")
    };
    for (idx, dir) in dirs.iter().enumerate() {
        let dl = dir.to_ascii_lowercase();
        if DENIED_ANYWHERE_DIRS_LOWER.contains(&dl.as_str()) {
            return Err(format!("denied directory '{dir}/' in '{path}'"));
        }
        if dl == "tools"
            && dirs.get(idx + 1).is_some_and(|next| next.eq_ignore_ascii_case("verify"))
        {
            return Err(format!("denied directory '{dir}/{}/' in '{path}'", dirs[idx + 1]));
        }
        if DENIED_INSTRUCTION_DIRS_LOWER.contains(&dl.as_str()) {
            return Err(format!(
                "denied instruction/skill/spec directory '{dir}/' in '{path}' requires 1/1 review"
            ));
        }
        if dl == "agent"
            && dirs.get(idx + 1).is_some_and(|next| next.eq_ignore_ascii_case("profiles"))
        {
            return Err(format!(
                "denied instruction/skill/spec directory '{dir}/{}/' in '{path}' requires 1/1 review",
                dirs[idx + 1]
            ));
        }
        if dl == "docs"
            && dirs
                .get(idx + 1)
                .is_some_and(|next| matches!(next.to_ascii_lowercase().as_str(), "specs" | "adr"))
        {
            return Err(format!("denied spec/ADR directory under 'docs/' in '{path}'"));
        }
        let before_ui = ui_idx.is_none_or(|u| idx < u);
        if before_ui && DENIED_PRE_UI_DIRS_LOWER.contains(&dl.as_str()) {
            return Err(format!("denied protected root '{dir}/' in '{path}'"));
        }
    }

    let is_ui_asset_manifest = ui_idx.is_some() && file_name == GENERATED_ASSET_MANIFEST;
    if !is_ui_asset_manifest {
        if let Some((_, ext)) = file_lower.rsplit_once('.') {
            if DENIED_EXTENSIONS_LOWER.contains(&ext) {
                return Err(format!("denied file extension '.{ext}' on '{path}'"));
            }
        }
    }

    if let Some(u) = ui_idx {
        let after_ui_dirs = &dirs[u + 1..];
        let is_plugin_ui = (u == 1 && dirs[0].eq_ignore_ascii_case("agent"))
            || (u >= 2 && (dirs[u - 2].eq_ignore_ascii_case("packages") || dirs[u - 2].eq_ignore_ascii_case("plugins")));
        if !is_plugin_ui && after_ui_dirs.first().is_some_and(|d| d.eq_ignore_ascii_case("core")) {
            return Err(format!("denied ui/core path '{path}' requires 1/1 review"));
        }
        let in_test_dir = after_ui_dirs.iter().any(|d| matches!(*d, "tests" | "__tests__"));
        if !is_plugin_ui
            && in_test_dir
            && (file_lower.starts_with("invariants")
                || after_ui_dirs
                    .iter()
                    .any(|d| d.to_ascii_lowercase().starts_with("invariants")))
        {
            return Err(format!(
                "denied write-protected UI invariant test '{path}' requires 1/1 review"
            ));
        }
        if let Some(rel_dist_idx) = after_ui_dirs.iter().position(|d| *d == "dist") {
            if in_test_dir {
                return Err(format!(
                    "dist artifact inside test directory is not allowed: '{path}'"
                ));
            }
            if after_ui_dirs[rel_dist_idx + 1..].contains(&"dist") {
                return Err(format!("nested dist directory is not allowed: '{path}'"));
            }
            if file_name == GENERATED_ASSET_MANIFEST {
                return Ok(FileClass::UiAssetManifest);
            }
            let Some((stem, ext)) = file_name.rsplit_once('.') else {
                return Err(format!("non-allowlisted dist file '{path}'"));
            };
            if stem.is_empty() || !ALLOWED_DIST_EXTENSIONS.contains(&ext) {
                return Err(format!("non-allowlisted dist file '{path}'"));
            }
            return Ok(FileClass::UiDist);
        }

        if file_name == GENERATED_ASSET_MANIFEST {
            if in_test_dir {
                return Err(format!(
                    "asset_manifest.json inside test directory is not allowed: '{path}'"
                ));
            }
            return Ok(FileClass::UiAssetManifest);
        }
        if file_name.ends_with(".md") && file_name.len() > 3 {
            return Ok(FileClass::UiDoc);
        }
        let Some((stem, ext)) = file_name.rsplit_once('.') else {
            return Err(format!("file '{path}' has no allowlisted extension"));
        };
        if stem.is_empty() || !ALLOWED_UI_EXTENSIONS.contains(&ext) {
            return Err(format!("non-allowlisted UI file '{path}'"));
        }
        if matches!(ext, "ts" | "tsx") && (in_test_dir || is_test_filename(file_name)) {
            return Ok(FileClass::UiTest);
        }
        return Ok(FileClass::UiSource);
    }

    if file_name.ends_with(".md") && file_name.len() > 3 {
        return Ok(FileClass::Doc);
    }
    Err(format!("file '{path}' is outside allowlisted UI/doc paths"))
}

fn check_markdown_file_status(file: &DiffFileStat) -> Result<(), String> {
    if file.is_new == Some(true) {
        return Err(format!("newly created markdown file '{}' requires 1/1 review", file.path));
    }
    if let Some(ref old) = file.old_path {
        return Err(format!(
            "renamed/copied markdown file '{old}' -> '{}' requires 1/1 review",
            file.path
        ));
    }
    if file.is_new.is_none() && file.deleted == 0 {
        return Err(format!(
            "markdown file '{}' has unknown creation status with zero deleted lines and requires 1/1 review (set is_new=false for existing-file edits)",
            file.path
        ));
    }
    Ok(())
}

fn logical_scope(segs: &[&str]) -> String {
    match segs {
        [_file] => "root-docs".to_string(),
        ["clients", "web", ..] => "ui".to_string(),
        ["docs", ..] => "docs".to_string(),
        ["agent", ..] => "agent".to_string(),
        ["packages", name, _, ..] => format!("packages/{name}"),
        [layer, "plugins", name, _, ..] => format!("{layer}/plugins/{name}"),
        [layer, "ui", _, ..] => format!("{layer}/ui"),
        [layer, "docs", _, ..] => format!("{layer}/docs"),
        [dir, _file] => (*dir).to_string(),
        [layer, pkg, _, ..] => format!("{layer}/{pkg}"),
        [] => "unknown".to_string(),
    }
}

/// Pure, fail-closed fast-track eligibility evaluator.
pub fn evaluate_fast_track(
    cfg: &ReviewFastTrackConfig,
    expected_change_id: &str,
    report: &DiffStatReport,
    now_ms: i64,
) -> FastTrackDecision {
    if !cfg.enabled {
        return FastTrackDecision::Ineligible("review fast-track is disabled".into());
    }
    if let Err(e) = cfg.validate() {
        return FastTrackDecision::Ineligible(format!("invalid fast-track config: {e}"));
    }
    let expected = match normalize_change_id(expected_change_id) {
        Ok(id) => id,
        Err(e) => return FastTrackDecision::Ineligible(format!("expected {e}")),
    };
    let actual = match normalize_change_id(&report.change_id) {
        Ok(id) => id,
        Err(e) => return FastTrackDecision::Ineligible(format!("reported {e}")),
    };
    if actual != expected {
        return FastTrackDecision::Ineligible(format!(
            "diff report change_id '{actual}' does not match expected '{expected}'"
        ));
    }
    if let Err(e) = validate_snapshot_hash(&report.snapshot_hash) {
        return FastTrackDecision::Ineligible(e);
    }
    if report.files.is_empty() {
        return FastTrackDecision::Ineligible("diff has zero changed files".into());
    }

    let mut seen_paths = BTreeSet::new();
    let mut scopes = BTreeSet::new();
    let mut ui_source_lines: usize = 0;
    let mut non_test_lines: usize = 0;
    let mut test_lines: usize = 0;
    let mut file_dist_lines: usize = 0;
    let mut has_generated_file = false;
    let mut has_non_ui_file = false;

    for file in &report.files {
        if file.binary {
            return FastTrackDecision::Ineligible(format!(
                "binary file '{}' requires 1/1 review",
                file.path
            ));
        }
        if file.special_mode {
            return FastTrackDecision::Ineligible(format!(
                "non-regular file mode on '{}' requires 1/1 review",
                file.path
            ));
        }
        let segs = match validate_rel_path(&file.path) {
            Ok(s) => s,
            Err(e) => return FastTrackDecision::Ineligible(e),
        };
        if !seen_paths.insert(file.path.clone()) {
            return FastTrackDecision::Ineligible(format!(
                "duplicate file path '{}' in diff report",
                file.path
            ));
        }
        let cls = match classify_path(&file.path, &segs) {
            Ok(c) => c,
            Err(e) => return FastTrackDecision::Ineligible(e),
        };
        let is_shared_manifest = cls == FileClass::UiAssetManifest
            && match segs.as_slice() {
                ["clients", "web", ..] => true,
                [layer, "ui", ..] => !matches!(*layer, "packages" | "plugins" | "agent"),
                _ => false,
            };
        if !is_shared_manifest {
            scopes.insert(logical_scope(&segs));
        }

        if let Some(ref old) = file.old_path {
            let old_segs = match validate_rel_path(old) {
                Ok(s) => s,
                Err(e) => return FastTrackDecision::Ineligible(format!("rename source {e}")),
            };
            let old_cls = match classify_path(old, &old_segs) {
                Ok(c) => c,
                Err(e) => return FastTrackDecision::Ineligible(format!("rename source {e}")),
            };
            if cls.is_generated() || old_cls.is_generated() {
                return FastTrackDecision::Ineligible(format!(
                    "renamed/copied generated UI artifact '{old}' -> '{}' requires 1/1 review",
                    file.path
                ));
            }
            if old_cls == FileClass::Doc {
                has_non_ui_file = true;
            }
            scopes.insert(logical_scope(&old_segs));
        }

        if cls.is_doc() {
            if let Err(e) = check_markdown_file_status(file) {
                return FastTrackDecision::Ineligible(e);
            }
        }

        let Some(changed) = file.added.checked_add(file.deleted) else {
            return FastTrackDecision::Ineligible(format!(
                "line count overflow on '{}'",
                file.path
            ));
        };
        match cls {
            FileClass::UiSource => {
                let Some(next) = non_test_lines.checked_add(changed) else {
                    return FastTrackDecision::Ineligible("non-test line count overflow".into());
                };
                non_test_lines = next;
                ui_source_lines = ui_source_lines.saturating_add(changed);
            }
            FileClass::UiDoc => {
                let Some(next) = non_test_lines.checked_add(changed) else {
                    return FastTrackDecision::Ineligible("non-test line count overflow".into());
                };
                non_test_lines = next;
            }
            FileClass::Doc => {
                has_non_ui_file = true;
                let Some(next) = non_test_lines.checked_add(changed) else {
                    return FastTrackDecision::Ineligible("non-test line count overflow".into());
                };
                non_test_lines = next;
            }
            FileClass::UiTest => {
                let Some(next) = test_lines.checked_add(changed) else {
                    return FastTrackDecision::Ineligible("test line count overflow".into());
                };
                test_lines = next;
            }
            FileClass::UiDist | FileClass::UiAssetManifest => {
                has_generated_file = true;
                let Some(next) = file_dist_lines.checked_add(changed) else {
                    return FastTrackDecision::Ineligible("dist line count overflow".into());
                };
                file_dist_lines = next;
            }
        }
    }

    let has_generated = has_generated_file || report.generated_lines.is_some_and(|n| n > 0);
    if has_generated && has_non_ui_file {
        return FastTrackDecision::Ineligible(
            "generated UI artifacts require all changed files to be under UI paths".into(),
        );
    }
    if has_generated && ui_source_lines == 0 {
        return FastTrackDecision::Ineligible(
            "generated UI artifacts require at least one changed non-test UI source file".into(),
        );
    }

    if scopes.len() != 1 {
        let list: Vec<&str> = scopes.iter().map(String::as_str).collect();
        return FastTrackDecision::Ineligible(format!(
            "diff spans multiple logical scopes: [{}]",
            list.join(", ")
        ));
    }

    let dist_lines =
        if file_dist_lines > 0 { file_dist_lines } else { report.generated_lines.unwrap_or(0) };
    let Some(total_lines) = non_test_lines.checked_add(test_lines) else {
        return FastTrackDecision::Ineligible("total line count overflow".into());
    };
    if total_lines == 0 {
        return FastTrackDecision::Ineligible("diff has zero changed lines".into());
    }
    if non_test_lines > cfg.max_non_test_lines {
        return FastTrackDecision::Ineligible(format!(
            "non-test changed lines ({non_test_lines}) exceeds max_non_test_lines ({})",
            cfg.max_non_test_lines
        ));
    }
    if cfg.max_total_lines > 0 && total_lines > cfg.max_total_lines {
        return FastTrackDecision::Ineligible(format!(
            "total changed lines ({total_lines}) exceeds max_total_lines ({})",
            cfg.max_total_lines
        ));
    }

    let scope = scopes.into_iter().next().unwrap_or_default();
    let files: Vec<String> = seen_paths.into_iter().collect();
    let file_count = files.len();
    FastTrackDecision::Eligible(FastTrackReceipt {
        change_id: expected,
        snapshot_hash: report.snapshot_hash.clone(),
        non_test_lines,
        test_lines,
        dist_lines,
        total_lines,
        file_count,
        scope,
        files,
        summary: format_fast_track_summary(non_test_lines, file_count),
        approved_at_ms: now_ms,
    })
}

/// Resolves the effective [`DiffStatProvider`] (preferring an explicit in-process override, else
/// `cfg.diff_cmd`) and runs `inspect` + [`evaluate_fast_track`], failing closed on any error.
pub async fn inspect_and_evaluate(
    cfg: &ReviewFastTrackConfig,
    override_provider: Option<&Arc<dyn DiffStatProvider>>,
    req: &DiffInspectRequest,
    now_ms: i64,
) -> Result<FastTrackReceipt, String> {
    if !cfg.enabled {
        return Err("review fast-track is disabled".into());
    }
    let report = if let Some(provider) = override_provider {
        provider.inspect(req).await?
    } else if let Some(cmd_provider) = CmdDiffStatProvider::from_config(cfg) {
        cmd_provider.inspect(req).await?
    } else {
        return Err("review fast-track has no diff_cmd or DiffStatProvider configured".into());
    };
    match evaluate_fast_track(cfg, &req.change_id, &report, now_ms) {
        FastTrackDecision::Eligible(receipt) => Ok(receipt),
        FastTrackDecision::Ineligible(reason) => Err(reason),
    }
}

/// Per-scope fast-track sample and escape metrics computed from Store review events.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ScopeCalibrationStats {
    pub fast_track_tasks: usize,
    pub fast_track_escapes: usize,
    pub fast_track_escape_rate: f64,
}

/// Empirical R1 pass and post-approval escape telemetry computed over a rolling window of Store
/// review & promotion events.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReviewCalibrationReport {
    pub window_ms: i64,
    pub evaluated_at_ms: i64,
    pub events_scanned: usize,
    pub r1_passed_tasks: usize,
    pub r1_rejected_tasks: usize,
    pub r1_total_tasks: usize,
    pub r1_pass_rate: f64,
    pub fast_track_tasks: usize,
    pub fast_track_escapes: usize,
    pub fast_track_escape_rate: f64,
    pub human_reviewed_tasks: usize,
    pub human_escapes: usize,
    pub human_escape_rate: f64,
    #[serde(default)]
    pub per_scope: BTreeMap<String, ScopeCalibrationStats>,
}

/// Result of applying [`calibrate_fast_track_config`] to a base [`ReviewFastTrackConfig`].
#[derive(Clone, Debug, PartialEq)]
pub struct CalibratedFastTrackPolicy {
    pub effective: ReviewFastTrackConfig,
    pub widened: bool,
    pub reason: String,
    pub report: ReviewCalibrationReport,
}

#[derive(Default)]
struct TaskCalibrationAcc {
    had_r1_rejection: bool,
    approved: bool,
    fast_tracked: bool,
    fast_track_escaped: bool,
    human_escaped: bool,
    scope: Option<String>,
}

fn norm_task_id(raw: Option<&str>) -> Option<String> {
    let s = opt_trimmed_str(raw)?;
    Some(s.strip_prefix("node:").unwrap_or(s).to_string())
}

fn is_rollback_trace(payload: &Value) -> bool {
    if payload.get("rollback").and_then(Value::as_bool) == Some(true)
        || payload.get("canary_failed").and_then(Value::as_bool) == Some(true)
    {
        return true;
    }
    let outcome = opt_trimmed_str(payload.get("outcome").and_then(Value::as_str))
        .or_else(|| opt_trimmed_str(payload.get("event").and_then(Value::as_str)))
        .or_else(|| opt_trimmed_str(payload.get("status").and_then(Value::as_str)))
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        outcome.as_str(),
        "rollback" | "canary_failed" | "bisect_culprit" | "promote_failed" | "lkg_rollback"
    ) || outcome.contains("rollback")
        || outcome.contains("canary_fail")
}

fn norm_cal_ts_ms(ts: i64) -> i64 {
    if ts > 0 && ts < 100_000_000_000 {
        ts.saturating_mul(1000)
    } else {
        ts
    }
}

/// Computes empirical R1 pass & escape rates from Store events inside `[now_ms - window_ms, now_ms]`.
pub fn measure_review_calibration(
    events: &[StoreEvent],
    window_ms: i64,
    now_ms: i64,
) -> ReviewCalibrationReport {
    let w_ms = window_ms.max(1);
    let cutoff = now_ms.saturating_sub(w_ms);
    let mut per_task: BTreeMap<String, TaskCalibrationAcc> = BTreeMap::new();
    let mut scanned = 0usize;

    for ev in events {
        let ev_ts = norm_cal_ts_ms(ev.created_at);
        if ev_ts > 0 && ev_ts < cutoff {
            continue;
        }
        scanned += 1;
        let p = &ev.payload;
        match ev.kind.as_str() {
            "review.changes_requested" => {
                if let Some(tid) = norm_task_id(
                    p.get("task_id")
                        .and_then(Value::as_str)
                        .or(Some(ev.target.as_str())),
                ) {
                    per_task.entry(tid).or_default().had_r1_rejection = true;
                }
            }
            "review.defect_recorded" => {
                let is_dup = p.get("duplicate").and_then(Value::as_bool) == Some(true);
                let is_changes = opt_trimmed_str(p.get("verdict").and_then(Value::as_str))
                    .is_none_or(|v| v.eq_ignore_ascii_case("changes"));
                if !is_dup && is_changes {
                    if let Some(tid) = norm_task_id(
                        p.get("task_id")
                            .and_then(Value::as_str)
                            .or(Some(ev.target.as_str())),
                    ) {
                        per_task.entry(tid).or_default().had_r1_rejection = true;
                    }
                }
            }
            EVENT_REVIEW_FAST_TRACK_APPROVED => {
                if let Some(tid) = norm_task_id(
                    p.get("task_id")
                        .and_then(Value::as_str)
                        .or(Some(ev.target.as_str())),
                ) {
                    let acc = per_task.entry(tid).or_default();
                    acc.approved = true;
                    acc.fast_tracked = true;
                    if let Some(sc) = p
                        .get("receipt")
                        .and_then(|r| r.get("scope"))
                        .and_then(Value::as_str)
                        .or_else(|| p.get("scope").and_then(Value::as_str))
                    {
                        if let Some(clean) = opt_trimmed_str(Some(sc)) {
                            acc.scope = Some(clean.to_string());
                        }
                    }
                }
            }
            "task.approved" => {
                if let Some(tid) = norm_task_id(
                    p.get("task_id")
                        .and_then(Value::as_str)
                        .or(Some(ev.target.as_str())),
                ) {
                    let acc = per_task.entry(tid).or_default();
                    acc.approved = true;
                    if p.get("fast_track").and_then(Value::as_bool) == Some(true) {
                        acc.fast_tracked = true;
                    }
                }
            }
            EVENT_REVIEW_FAST_TRACK_INVALIDATED => {
                if let Some(tid) = norm_task_id(
                    p.get("task_id")
                        .and_then(Value::as_str)
                        .or(Some(ev.target.as_str())),
                ) {
                    let acc = per_task.entry(tid).or_default();
                    acc.fast_tracked = true;
                    acc.fast_track_escaped = true;
                    if let Some(sc) = opt_trimmed_str(p.get("scope").and_then(Value::as_str)) {
                        acc.scope.get_or_insert_with(|| sc.to_string());
                    }
                }
            }
            "trace.flywheel_promote_train" if is_rollback_trace(p) => {
                let mut culprit_ids = Vec::new();
                if let Some(tid) = norm_task_id(
                    p.get("culprit_task_id")
                        .and_then(Value::as_str)
                        .or_else(|| p.get("task_id").and_then(Value::as_str)),
                ) {
                    culprit_ids.push(tid);
                }
                if let Some(arr) = p.get("task_ids").and_then(Value::as_array) {
                    for item in arr {
                        if let Some(tid) = norm_task_id(item.as_str()) {
                            if !culprit_ids.contains(&tid) {
                                culprit_ids.push(tid);
                            }
                        }
                    }
                }
                let mut ft_ids: HashSet<String> = p
                    .get("fast_track_task_ids")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| norm_task_id(v.as_str()))
                            .collect()
                    })
                    .unwrap_or_default();
                if p.get("fast_track").and_then(Value::as_bool) == Some(true) {
                    for tid in &culprit_ids {
                        ft_ids.insert(tid.clone());
                    }
                }
                for tid in culprit_ids {
                    let is_ft = ft_ids.contains(&tid);
                    let acc = per_task.entry(tid).or_default();
                    if is_ft {
                        acc.fast_tracked = true;
                    }
                    if acc.fast_tracked {
                        acc.fast_track_escaped = true;
                    } else {
                        acc.human_escaped = true;
                    }
                }
            }
            _ => {}
        }
    }

    let mut r1_passed_tasks = 0usize;
    let mut r1_rejected_tasks = 0usize;
    let mut fast_track_tasks = 0usize;
    let mut fast_track_escapes = 0usize;
    let mut human_reviewed_tasks = 0usize;
    let mut human_escapes = 0usize;
    let mut per_scope: BTreeMap<String, ScopeCalibrationStats> = BTreeMap::new();

    for acc in per_task.values() {
        if acc.had_r1_rejection {
            r1_rejected_tasks += 1;
        } else if acc.approved && !acc.fast_tracked {
            // Fast-tracked approvals bypassed R1 human/agent review and must never self-inflate R1 pass rate.
            r1_passed_tasks += 1;
        }
        if acc.fast_tracked {
            fast_track_tasks += 1;
            if acc.fast_track_escaped {
                fast_track_escapes += 1;
            }
            if let Some(ref sc) = acc.scope {
                let entry = per_scope.entry(sc.clone()).or_default();
                entry.fast_track_tasks += 1;
                if acc.fast_track_escaped {
                    entry.fast_track_escapes += 1;
                }
            }
        } else if acc.approved || acc.human_escaped {
            human_reviewed_tasks += 1;
            if acc.human_escaped {
                human_escapes += 1;
            }
        }
    }

    for entry in per_scope.values_mut() {
        entry.fast_track_escape_rate = if entry.fast_track_tasks == 0 {
            0.0
        } else {
            entry.fast_track_escapes as f64 / entry.fast_track_tasks as f64
        };
    }

    let r1_total_tasks = r1_passed_tasks + r1_rejected_tasks;
    let r1_pass_rate =
        if r1_total_tasks == 0 { 0.0 } else { r1_passed_tasks as f64 / r1_total_tasks as f64 };
    let fast_track_escape_rate = if fast_track_tasks == 0 {
        0.0
    } else {
        fast_track_escapes as f64 / fast_track_tasks as f64
    };
    let human_escape_rate = if human_reviewed_tasks == 0 {
        0.0
    } else {
        human_escapes as f64 / human_reviewed_tasks as f64
    };

    ReviewCalibrationReport {
        window_ms: w_ms,
        evaluated_at_ms: now_ms,
        events_scanned: scanned,
        r1_passed_tasks,
        r1_rejected_tasks,
        r1_total_tasks,
        r1_pass_rate,
        fast_track_tasks,
        fast_track_escapes,
        fast_track_escape_rate,
        human_reviewed_tasks,
        human_escapes,
        human_escape_rate,
        per_scope,
    }
}

const CALIBRATION_EVENT_PAGE: u64 = 500;

/// Pages backwards from `store.head_seq()` to collect all events inside `[now_ms - window_ms, now_ms]`
/// and runs [`measure_review_calibration`].
pub fn measure_review_calibration_from_store(
    store: &dyn StoreBackend,
    window_ms: i64,
    now_ms: i64,
) -> Result<ReviewCalibrationReport, String> {
    let head = store
        .head_seq()
        .map_err(|e| format!("read Store head_seq for calibration: {e}"))?;
    let w_ms = window_ms.max(1);
    let cutoff = now_ms.saturating_sub(w_ms);
    let mut pages_desc: Vec<Vec<StoreEvent>> = Vec::new();
    let mut high = head;
    while high > 0 {
        let low = high.saturating_sub(CALIBRATION_EVENT_PAGE);
        let limit = (high - low) as usize;
        let mut slice = store
            .events_since(low, Some(limit))
            .map_err(|e| format!("read Store review events for calibration: {e}"))?;
        slice.retain(|ev| ev.seq <= high);
        if slice.is_empty() {
            high = low;
            continue;
        }
        let oldest_before_cutoff = slice
            .first()
            .is_some_and(|ev| {
                let ts = norm_cal_ts_ms(ev.created_at);
                ts > 0 && ts < cutoff
            });
        pages_desc.push(slice);
        if low == 0 || oldest_before_cutoff {
            break;
        }
        high = low;
    }
    let events: Vec<StoreEvent> = pages_desc.into_iter().rev().flatten().collect();
    Ok(measure_review_calibration(&events, window_ms, now_ms))
}

/// Computes an empirically calibrated [`ReviewFastTrackConfig`] from `base` and `report`.
///
/// Widening (`max_non_test_lines` / `max_total_lines`) activates **only** when:
/// - `base.enabled && base.calibration.enabled`,
/// - `report.r1_total_tasks >= calibration.min_samples`,
/// - `report.r1_pass_rate * 100.0 >= calibration.min_r1_pass_rate_pct`,
/// - `report.fast_track_escape_rate * 100.0 <= calibration.max_escape_rate_pct`, and
/// - when `report.human_reviewed_tasks > 0`, `report.fast_track_escape_rate <= report.human_escape_rate`.
///
/// Never alters protected-path exclusions (`classify_path`).
pub fn calibrate_fast_track_config(
    base: &ReviewFastTrackConfig,
    report: ReviewCalibrationReport,
) -> CalibratedFastTrackPolicy {
    let mut effective = base.clone();
    if !base.enabled || !base.calibration.enabled {
        return CalibratedFastTrackPolicy {
            effective,
            widened: false,
            reason: "calibration disabled".to_string(),
            report,
        };
    }
    let cal = &base.calibration;
    if report.r1_total_tasks < cal.min_samples {
        return CalibratedFastTrackPolicy {
            effective,
            widened: false,
            reason: format!(
                "insufficient samples ({} < min_samples {})",
                report.r1_total_tasks, cal.min_samples
            ),
            report,
        };
    }
    let r1_pct = report.r1_pass_rate * 100.0;
    if r1_pct + f64::EPSILON < cal.min_r1_pass_rate_pct as f64 {
        return CalibratedFastTrackPolicy {
            effective,
            widened: false,
            reason: format!(
                "r1_pass_rate {:.1}% below min_r1_pass_rate_pct {}%",
                r1_pct, cal.min_r1_pass_rate_pct
            ),
            report,
        };
    }
    let ft_esc_pct = report.fast_track_escape_rate * 100.0;
    if report.fast_track_tasks > 0 && ft_esc_pct - f64::EPSILON > cal.max_escape_rate_pct as f64 {
        return CalibratedFastTrackPolicy {
            effective,
            widened: false,
            reason: format!(
                "fast_track_escape_rate {:.1}% exceeds max_escape_rate_pct {}%",
                ft_esc_pct, cal.max_escape_rate_pct
            ),
            report,
        };
    }
    if report.human_reviewed_tasks > 0 && report.fast_track_escape_rate > report.human_escape_rate {
        return CalibratedFastTrackPolicy {
            effective,
            widened: false,
            reason: format!(
                "fast_track_escape_rate {:.3} exceeds human_escape_rate {:.3}",
                report.fast_track_escape_rate, report.human_escape_rate
            ),
            report,
        };
    }

    effective.max_non_test_lines = base.max_non_test_lines.max(cal.widened_max_non_test_lines);
    effective.max_total_lines = if base.max_total_lines == 0 || cal.widened_max_total_lines == 0 {
        0
    } else {
        base.max_total_lines.max(cal.widened_max_total_lines)
    };
    let widened = effective.max_non_test_lines != base.max_non_test_lines
        || effective.max_total_lines != base.max_total_lines;
    let reason = if widened {
        format!(
            "widened to {}/{} lines (samples={}, r1_pass={:.1}%, ft_escape={:.1}%, human_escape={:.1}%)",
            effective.max_non_test_lines,
            effective.max_total_lines,
            report.r1_total_tasks,
            r1_pct,
            ft_esc_pct,
            report.human_escape_rate * 100.0
        )
    } else {
        "calibration gates passed (base thresholds already >= widened)".to_string()
    };
    CalibratedFastTrackPolicy {
        effective,
        widened,
        reason,
        report,
    }
}

