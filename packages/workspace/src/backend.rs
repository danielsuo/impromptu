//! Domain contracts, boundary validation, per-context [`RuntimeCwd`], and [`WorkspaceBackend`].

use async_trait::async_trait;
use impromptu_core::Input;
use impromptu_core::tool::ContextToolExt;
use crate::local_io::state_dir;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const DEFAULT_COMMAND_TIMEOUT_MS: u64 = 60_000;
pub const DEFAULT_MAX_COPY_BYTES: u64 = 256 * 1024 * 1024;
pub const DEFAULT_DIFF_MAX_BYTES: usize = 262_144;
pub const MAX_WORKSPACE_ID_LEN: usize = 64;

static WORKSPACE_ID_SEQ: AtomicU64 = AtomicU64::new(1);

fn default_root_dir() -> PathBuf {
    state_dir().join("workspaces")
}

fn default_command_timeout_ms() -> u64 {
    DEFAULT_COMMAND_TIMEOUT_MS
}

fn default_max_copy_bytes() -> u64 {
    DEFAULT_MAX_COPY_BYTES
}

fn default_diff_max_bytes() -> usize {
    DEFAULT_DIFF_MAX_BYTES
}

/// Per-context working-directory override stored in [`impromptu_core::Context::extensions`] so
/// concurrent in-process actors never race on process-global `std::env::set_current_dir`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeCwd(pub PathBuf);

/// Resolves the effective working directory for a tool invocation without mutating process state:
/// explicit path override -> [`RuntimeCwd`] extension on `inp.ctx` -> trusted `"cwd"` on
/// `inp.ctx` (e.g. forked subagent working directory) -> `default_cwd` -> OS cwd.
pub fn resolve_input_cwd(
    explicit: Option<&Path>,
    inp: &Input,
    default_cwd: Option<&Path>,
) -> Result<PathBuf, WorkspaceError> {
    if let Some(p) = explicit {
        if p.as_os_str().is_empty() {
            return Err(WorkspaceError::InvalidInput("cwd must not be empty".into()));
        }
        if p.to_string_lossy().starts_with('-') {
            return Err(WorkspaceError::InvalidInput(format!(
                "invalid path '{}': leading '-' forbidden",
                p.display()
            )));
        }
        return Ok(p.to_path_buf());
    }
    if let Some(ctx) = inp.ctx.as_ref() {
        let trusted = ctx.trusted();
        // Per-child fork working-directory overrides (`spawn_cwd` / provisioned `workspace_cwd`)
        // take precedence over any `RuntimeCwd` inherited from a parent `Context::fork`.
        for key in ["spawn_cwd", "workspace_cwd"] {
            if let Some(raw) = trusted.get(key).and_then(Value::as_str) {
                let trimmed = raw.trim();
                if !trimmed.is_empty() {
                    if trimmed.starts_with('-') {
                        return Err(WorkspaceError::InvalidInput(format!(
                            "invalid path '{trimmed}': leading '-' forbidden"
                        )));
                    }
                    return Ok(PathBuf::from(trimmed));
                }
            }
        }
        if let Some(rcwd) = ctx.extensions.get::<RuntimeCwd>() {
            return Ok(rcwd.0.clone());
        }
        if let Some(raw) = trusted.get("cwd").and_then(Value::as_str) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                if trimmed.starts_with('-') {
                    return Err(WorkspaceError::InvalidInput(format!(
                        "invalid path '{trimmed}': leading '-' forbidden"
                    )));
                }
                return Ok(PathBuf::from(trimmed));
            }
        }
    }
    if let Some(d) = default_cwd {
        return Ok(d.to_path_buf());
    }
    std::env::current_dir().map_err(|e| {
        WorkspaceError::InvalidInput(format!("cannot resolve current working directory: {e}"))
    })
}

/// Declarative configuration for the `[workspace]` section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WorkspaceConfig {
    /// Sidecar root holding workspace directories and `<root_dir>/registry/<id>.json`.
    #[serde(default = "default_root_dir")]
    pub root_dir: PathBuf,
    /// Per-command timeout in milliseconds for backend subprocesses (default `60_000`).
    #[serde(default = "default_command_timeout_ms")]
    pub command_timeout_ms: u64,
    /// Maximum cumulative bytes copied when forking working-tree/untracked files (default 256 MiB).
    #[serde(default = "default_max_copy_bytes")]
    pub max_copy_bytes: u64,
}

impl Default for WorkspaceConfig {
    fn default() -> Self {
        Self {
            root_dir: default_root_dir(),
            command_timeout_ms: default_command_timeout_ms(),
            max_copy_bytes: default_max_copy_bytes(),
        }
    }
}

impl WorkspaceConfig {
    pub fn command_timeout(&self) -> Duration {
        Duration::from_millis(self.command_timeout_ms.max(100))
    }
}

/// Metadata describing a managed workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceInfo {
    /// Validated identifier matching `[A-Za-z0-9][A-Za-z0-9._-]{0,63}`.
    pub id: String,
    /// Metadata resource identifier `"workspace://<backend>/<id>"` (not an `EmitRouter` target).
    pub uri: String,
    /// Owning backend name (e.g. `"git_worktree"`, `"tempdir"`, or external backend).
    pub backend: String,
    /// Filesystem root directory of the workspace.
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_cwd: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub dirty: bool,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub meta: Value,
}

impl WorkspaceInfo {
    pub fn uri_for(backend: &str, id: &str) -> String {
        format!("workspace://{backend}/{id}")
    }
}

/// Request payload for `workspace_create`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WorkspaceCreateReq {
    /// Optional backend name; when omitted, picks the first backend whose `probe(source_cwd)` matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    /// Optional caller-chosen workspace id (`[A-Za-z0-9][A-Za-z0-9._-]{0,63}`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Source working directory; defaults to per-context [`RuntimeCwd`] or current directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_cwd: Option<PathBuf>,
    /// Optional starting revision / commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_rev: Option<String>,
    /// Optional branch name to create in the new workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// When `true`, carry uncommitted working-tree state from `source_cwd` into the new workspace.
    #[serde(default)]
    pub fork: bool,
}

/// Integration strategy for `workspace_merge`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MergeStrategy {
    #[default]
    FastForward,
    Rebase,
    Squash,
    ThreeWay,
}

/// Request payload for `workspace_list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WorkspaceListReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_cwd: Option<PathBuf>,
}

/// Request payload for `workspace_diff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WorkspaceDiffReq {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_rev: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    #[serde(default)]
    pub stat_only: bool,
    #[serde(default = "default_diff_max_bytes")]
    pub max_bytes: usize,
}

impl Default for WorkspaceDiffReq {
    fn default() -> Self {
        Self {
            id: String::new(),
            base_rev: None,
            paths: Vec::new(),
            stat_only: false,
            max_bytes: default_diff_max_bytes(),
        }
    }
}

/// Response payload for `workspace_diff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceDiff {
    pub id: String,
    pub dirty: bool,
    pub changed_files: Vec<String>,
    pub patch: String,
    pub truncated: bool,
}

/// Request payload for `workspace_sync`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WorkspaceSyncReq {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub onto: Option<String>,
}

/// Request payload for `workspace_merge`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WorkspaceMergeReq {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub into: Option<String>,
    #[serde(default)]
    pub strategy: MergeStrategy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Response payload for `workspace_sync` and `workspace_merge`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceIntegrateResult {
    pub id: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_rev: Option<String>,
    #[serde(default)]
    pub conflicts: Vec<String>,
    pub summary: String,
}

/// Request payload for `workspace_gc`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WorkspaceGcReq {
    /// Specific workspace id to remove. Omit when setting `prune_clean: true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Remove all clean, merged workspaces (skipping dirty/unmerged workspaces unless `force: true`).
    #[serde(default)]
    pub prune_clean: bool,
    /// Override dirty/unmerged-commit protection and delete unconditionally (default `false`).
    #[serde(default)]
    pub force: bool,
}

/// Response payload for `workspace_gc`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceGcResult {
    pub removed: Vec<String>,
    pub skipped_dirty: Vec<String>,
}

/// Typed errors returned by [`WorkspaceBackend`] and [`crate::Workspace`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceError {
    Dirty { id: String, dirty_files: Vec<String>, unmerged_commits: usize },
    Conflict { id: String, files: Vec<String>, detail: String },
    NotFound(String),
    UnknownBackend(String),
    InvalidInput(String),
    PermissionDenied(String),
    Exec { backend: String, message: String },
}

impl fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dirty { id, dirty_files, unmerged_commits } => {
                write!(
                    f,
                    "workspace '{id}' is dirty ({} modified/untracked file(s), {unmerged_commits} unmerged commit(s)); pass `force: true` to delete",
                    dirty_files.len()
                )?;
                if !dirty_files.is_empty() {
                    let preview: Vec<&str> =
                        dirty_files.iter().take(8).map(String::as_str).collect();
                    write!(f, " [{}]", preview.join(", "))?;
                    if dirty_files.len() > 8 {
                        write!(f, " (+{} more)", dirty_files.len() - 8)?;
                    }
                }
                Ok(())
            }
            Self::Conflict { id, files, detail } => {
                write!(f, "workspace '{id}' has conflicts in [{}]: {detail}", files.join(", "))
            }
            Self::NotFound(id) => write!(f, "workspace '{id}' not found"),
            Self::UnknownBackend(name) => write!(f, "unknown workspace backend '{name}'"),
            Self::InvalidInput(msg) => write!(f, "invalid workspace input: {msg}"),
            Self::PermissionDenied(msg) => write!(f, "permission denied: {msg}"),
            Self::Exec { backend, message } => {
                write!(f, "workspace backend '{backend}': {message}")
            }
        }
    }
}

impl std::error::Error for WorkspaceError {}

/// Pluggable, non-prescriptive workspace lifecycle backend.
#[async_trait]
pub trait WorkspaceBackend: Send + Sync {
    fn name(&self) -> &str;
    async fn probe(&self, source_cwd: &Path) -> bool;
    async fn create(
        &self,
        root: &Path,
        req: &WorkspaceCreateReq,
    ) -> Result<WorkspaceInfo, WorkspaceError>;
    /// Returns `(dirty, dirty_files, unmerged_commits)`.
    async fn status(
        &self,
        ws: &WorkspaceInfo,
    ) -> Result<(bool, Vec<String>, usize), WorkspaceError>;
    async fn list(
        &self,
        root: &Path,
        req: &WorkspaceListReq,
    ) -> Result<Vec<WorkspaceInfo>, WorkspaceError>;
    async fn diff(
        &self,
        ws: &WorkspaceInfo,
        req: &WorkspaceDiffReq,
    ) -> Result<WorkspaceDiff, WorkspaceError>;
    async fn sync(
        &self,
        ws: &WorkspaceInfo,
        req: &WorkspaceSyncReq,
    ) -> Result<WorkspaceIntegrateResult, WorkspaceError>;
    /// Returns the updated `base_rev` to record in [`WorkspaceInfo`] after a successful `sync`
    /// (`None` preserves `ws.base_rev` unchanged without modifying [`WorkspaceIntegrateResult`]'s
    /// public JSON schema).
    async fn synced_base_rev(
        &self,
        _ws: &WorkspaceInfo,
        _req: &WorkspaceSyncReq,
    ) -> Option<String> {
        None
    }
    async fn merge(
        &self,
        ws: &WorkspaceInfo,
        req: &WorkspaceMergeReq,
    ) -> Result<WorkspaceIntegrateResult, WorkspaceError>;
    async fn remove(&self, ws: &WorkspaceInfo, force: bool) -> Result<(), WorkspaceError>;
}

/// Validates a workspace identifier against `[A-Za-z0-9][A-Za-z0-9._-]{0,63}` (and no `..`).
pub fn validate_workspace_id(raw: &str) -> Result<String, WorkspaceError> {
    if raw.is_empty() || raw.len() > MAX_WORKSPACE_ID_LEN {
        return Err(WorkspaceError::InvalidInput(format!(
            "workspace id '{raw}' must be 1..={MAX_WORKSPACE_ID_LEN} characters"
        )));
    }
    let bytes = raw.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return Err(WorkspaceError::InvalidInput(format!(
            "workspace id '{raw}' must start with an ASCII letter or digit"
        )));
    }
    if raw.contains("..")
        || !bytes.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(WorkspaceError::InvalidInput(format!(
            "workspace id '{raw}' must match [A-Za-z0-9][A-Za-z0-9._-]{{0,63}} without '..'"
        )));
    }
    Ok(raw.to_string())
}

/// Validates a caller-supplied workspace id or allocates a fresh unique id.
pub fn allocate_workspace_id(
    name: Option<&str>,
    exists: impl Fn(&str) -> bool,
) -> Result<String, WorkspaceError> {
    if let Some(raw) = name {
        let id = validate_workspace_id(raw)?;
        if exists(&id) {
            return Err(WorkspaceError::InvalidInput(format!(
                "workspace id '{id}' already exists"
            )));
        }
        return Ok(id);
    }
    let ts = now_epoch_ms().max(0) as u64;
    let pid = std::process::id();
    for _ in 0..1024 {
        let seq = WORKSPACE_ID_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = format!("ws-{ts:x}-{pid:x}-{seq:x}");
        if !exists(&candidate) {
            return Ok(candidate);
        }
    }
    Err(WorkspaceError::InvalidInput("failed to allocate unique workspace id".into()))
}

/// Validates a revision specifier (forbidding empty, overlong, control chars, or leading `-`).
pub fn validate_rev_spec(label: &str, raw: &str) -> Result<String, WorkspaceError> {
    if raw.is_empty() || raw.len() > 256 {
        return Err(WorkspaceError::InvalidInput(format!("{label} must be 1..=256 characters")));
    }
    if raw.starts_with('-') {
        return Err(WorkspaceError::InvalidInput(format!(
            "{label} '{raw}' must not start with '-'"
        )));
    }
    if raw.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace()) {
        return Err(WorkspaceError::InvalidInput(format!(
            "{label} '{raw}' must not contain whitespace or control characters"
        )));
    }
    Ok(raw.to_string())
}

/// Validates a VCS branch name against option-injection, traversal, and git-check-ref-format rules.
pub fn validate_branch_name(raw: &str) -> Result<String, WorkspaceError> {
    let s = validate_rev_spec("branch", raw)?;
    if s == "@"
        || s.starts_with('/')
        || s.starts_with('.')
        || s.ends_with('/')
        || s.ends_with('.')
        || s.ends_with(".lock")
        || s.contains("..")
        || s.contains("//")
        || s.contains("@{")
        || s.split('/').any(|seg| seg.is_empty() || seg.starts_with('.') || seg.ends_with(".lock"))
        || s.bytes().any(|b| matches!(b, b'~' | b'^' | b':' | b'?' | b'*' | b'[' | b'\\'))
    {
        return Err(WorkspaceError::InvalidInput(format!("invalid branch name '{raw}'")));
    }
    Ok(s)
}

/// Validates a workspace-relative file path (forbidding leading `-`, absolute roots, and `..`).
pub fn validate_rel_path(raw: &str) -> Result<PathBuf, WorkspaceError> {
    if raw.is_empty() {
        return Err(WorkspaceError::InvalidInput("relative path must not be empty".into()));
    }
    if raw.starts_with('-') {
        return Err(WorkspaceError::InvalidInput(format!(
            "relative path '{raw}' must not start with '-'"
        )));
    }
    if raw.contains('\0') {
        return Err(WorkspaceError::InvalidInput("relative path contains NUL byte".into()));
    }
    let mut normalized = PathBuf::new();
    for comp in Path::new(raw).components() {
        match comp {
            Component::Normal(seg) => normalized.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(WorkspaceError::InvalidInput(format!(
                    "path '{raw}' escapes workspace root"
                )));
            }
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(WorkspaceError::InvalidInput(format!(
            "relative path '{raw}' must name a subpath"
        )));
    }
    Ok(normalized)
}

/// Truncates `text` to at most `max_bytes` UTF-8 bytes without splitting a scalar value.
pub fn truncate_utf8(mut text: String, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text, false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    (text, true)
}

pub fn now_epoch_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}
