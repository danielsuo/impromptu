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
//! ## Generated `dist/` and `asset_manifest.json` rule
//!
//! Generated frontend artifacts under `<ui-path>/dist/**/*.{js,css,map}` and
//! `<ui-path>/**/asset_manifest.json` (where `<ui-path>` contains a `ui`
//! directory segment, outside `tests`/`__tests__` and without nested `dist/`
//! directories) qualify **only** when:
//! - every changed file in the diff is under a UI path (`ui/**`,
//!   `plugins/*/ui/**`, etc.) with zero denied build/config/script/Rust files,
//! - at least one non-test UI source file (`.ts`, `.tsx`, `.css`, `.html`,
//!   `.svg`, `.webmanifest`) in the diff has `> 0` changed lines, and
//! - no generated artifact is renamed or copied.
//!
//! Qualifying generated artifact lines are recorded in `dist_lines` (falling
//! back to `DiffStatReport::generated_lines` when `diff_cmd` omits or zeroes
//! generated file line counts) and excluded from both `non_test_lines` and
//! `total_lines`. Shared root/layer `ui/**/asset_manifest.json` files do not
//! add a second logical scope alongside a single plugin's `plugins/<p>/ui/**`
//! change. Hand-authored `.js` files outside `dist/` are never treated as
//! generated and fail closed to normal `1/1` review.

use async_trait::async_trait;
use impromptu_core::child::{run_command_pgid, scrub_std_child_env, CommandRunOutcome};
use impromptu_core::config::try_load_config;
use impromptu_store::opt_trimmed_str;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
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

const DENIED_ANYWHERE_DIRS_LOWER: &[&str] = &["verifiers", "systemd", "scripts"];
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
}

impl Default for ReviewFastTrackConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_non_test_lines: DEFAULT_FAST_TRACK_MAX_NON_TEST_LINES,
            max_total_lines: DEFAULT_FAST_TRACK_MAX_TOTAL_LINES,
            diff_cmd: None,
            timeout_secs: DEFAULT_FAST_TRACK_TIMEOUT_SECS,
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
    /// Builds a request from a task ID and task `body`, returning `None` when `pending_cl` is
    /// absent or invalid.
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

/// Pluggable VCS diff-stat provider (keeps OSS `plugins/swarm` free of vendor VCS logic).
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
                "pending_cl": clean_change,
                "workspace_id": req.workspace_id,
                "workspace_path": req.workspace_path,
            }
        }))
        .map_err(|e| format!("serialize diff_cmd stdin payload: {e}"))?;

        let mut cmd = Command::new(prog);
        cmd.args(args);
        scrub_std_child_env(&mut cmd, &[]);
        cmd.env("IMP_TASK_ID", &req.task_id);
        set_or_remove_std_env(&mut cmd, "IMP_PENDING_CL", Some(&clean_change));
        set_or_remove_std_env(&mut cmd, "IMP_SUBMITTED_CL", None);
        set_or_remove_std_env(&mut cmd, "IMP_WORKSPACE_ID", req.workspace_id.as_deref());
        set_or_remove_std_env(&mut cmd, "IMP_WORKSPACE_PATH", req.workspace_path.as_deref());

        let outcome = run_command_pgid(cmd, Some(&stdin_payload), self.timeout, None)
            .await
            .map_err(|e| format!("failed to run diff_cmd '{prog}': {e}"))?;
        match outcome {
            CommandRunOutcome::Exited { code: 0, stdout, .. } => {
                let text = std::str::from_utf8(&stdout)
                    .map_err(|e| format!("diff_cmd stdout is not valid UTF-8: {e}"))?;
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    return Err("diff_cmd produced empty stdout".into());
                }
                serde_json::from_str::<DiffStatReport>(trimmed)
                    .map_err(|e| format!("diff_cmd returned invalid JSON DiffStatReport: {e}"))
            }
            CommandRunOutcome::Exited { code, stderr, stdout } => {
                let err = String::from_utf8_lossy(&stderr).trim().to_string();
                let detail = if err.is_empty() {
                    String::from_utf8_lossy(&stdout).trim().to_string()
                } else {
                    err
                };
                Err(format!("diff_cmd exited {code}: {detail}"))
            }
            CommandRunOutcome::TimedOut => {
                Err(format!("diff_cmd timed out after {}s", self.timeout.as_secs()))
            }
            CommandRunOutcome::Cancelled => Err("diff_cmd was cancelled".into()),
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

/// Extracts a raw `pending_cl` token from a task `body` (string or positive integer).
pub fn extract_pending_change_id(body: &Value) -> Option<String> {
    match body.get("pending_cl")? {
        Value::String(s) => opt_trimmed_str(Some(s)).map(str::to_string),
        Value::Number(n) => n.as_u64().filter(|&v| v > 0).map(|v| v.to_string()),
        _ => None,
    }
}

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

    let ui_idx = dirs.iter().position(|d| *d == "ui");
    for (idx, dir) in dirs.iter().enumerate() {
        let dl = dir.to_ascii_lowercase();
        if DENIED_ANYWHERE_DIRS_LOWER.contains(&dl.as_str()) {
            return Err(format!("denied directory '{dir}/' in '{path}'"));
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
        let in_test_dir = after_ui_dirs.iter().any(|d| matches!(*d, "tests" | "__tests__"));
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

fn logical_scope(segs: &[&str]) -> String {
    match segs {
        [_file] => "root-docs".to_string(),
        ["ui", ..] => "ui".to_string(),
        ["docs", ..] => "docs".to_string(),
        ["plugins", name, _, ..] => format!("plugins/{name}"),
        ["skills", name, _, ..] => format!("skills/{name}"),
        [layer, "plugins", name, _, ..] => format!("{layer}/plugins/{name}"),
        [layer, "skills", name, _, ..] => format!("{layer}/skills/{name}"),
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
                ["ui", ..] => true,
                [layer, "ui", ..] => !matches!(*layer, "plugins" | "skills"),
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
