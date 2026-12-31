//! Deterministic, workspace-confined file-level checkpoint capture and atomic revert for
//! peer-agent sessions. Snapshot blobs live in an isolated `0700`/`0600` content-addressed store
//! outside the target repository (never mutating user dotfiles or VCS metadata), while checkpoint
//! manifests persist in [`Store`] as `agent_checkpoint` nodes so ownership and superseded status
//! survive restarts and fail closed on stale, foreign, or path-traversing requests.

use crate::wire::{DiffFileStatus, DiffFileSummary};
use impromptu_core::state::{
    epoch_now_ms, Caller, CommitError, CommitOp, FieldType, Handle, Node, NodeKind, NodeQuery,
    NodeSchema, Precondition, StoreBackend, StoreBackendExt,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const NODE_KIND_AGENT_CHECKPOINT: &str = "agent_checkpoint";
pub const CHECKPOINT_STATUS_ACTIVE: &str = "status:active";
pub const CHECKPOINT_STATUS_SUPERSEDED: &str = "status:superseded";
const EDGE_RELATES_TO: &str = "relates_to";

pub const DEFAULT_MAX_CHECKPOINT_FILE_BYTES: u64 = 4 * 1024 * 1024;
pub const DEFAULT_MAX_CHECKPOINT_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
pub const DEFAULT_MAX_CHECKPOINT_FILES: usize = 2_048;
pub const DEFAULT_MAX_CHECKPOINT_DIRS: usize = 4_096;
const MAX_CHECKPOINT_QUERY_LIMIT: usize = 1_024;
const SKIPPED_TOP_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".jj",
    ".svn",
    ".impromptu",
    "agent_checkpoints",
    "node_modules",
    "target",
    ".ssh",
    ".gnupg",
    ".aws",
    ".kube",
    ".docker",
    ".cache",
    ".local",
    ".rustup",
    ".npm",
];
const SKIPPED_ANY_DEPTH_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".jj",
    ".svn",
    ".impromptu",
    "agent_checkpoints",
];

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Returns `true` when `workspace_root` resolves to a broad, non-project root (filesystem root,
/// the user's home directory, or the system temp directory) where automatic full-tree checkpoint
/// snapshots would copy unrelated host files/dotfiles and stall session startup.
pub fn is_unscoped_checkpoint_root(
    workspace_root: &Path,
    home_dir: Option<&Path>,
    temp_dir: Option<&Path>,
) -> bool {
    let Ok(canon) = fs::canonicalize(workspace_root) else {
        return false;
    };
    if canon.parent().is_none() {
        return true;
    }
    [home_dir, temp_dir]
        .into_iter()
        .flatten()
        .filter(|p| !p.as_os_str().is_empty())
        .any(|root| fs::canonicalize(root).is_ok_and(|c| c == canon))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CheckpointConfig {
    pub enabled: bool,
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
    pub max_files: usize,
}

impl Default for CheckpointConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_file_bytes: DEFAULT_MAX_CHECKPOINT_FILE_BYTES,
            max_total_bytes: DEFAULT_MAX_CHECKPOINT_TOTAL_BYTES,
            max_files: DEFAULT_MAX_CHECKPOINT_FILES,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointErrorCode {
    InvalidPath,
    NotFound,
    OwnershipMismatch,
    Superseded,
    InvalidSessionState,
    CapabilityUnsupported,
    BlobMissing,
    RuntimeFailed,
    IoError,
}

impl CheckpointErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidPath => "invalid_path",
            Self::NotFound => "not_found",
            Self::OwnershipMismatch => "ownership_mismatch",
            Self::Superseded => "superseded",
            Self::InvalidSessionState => "invalid_session_state",
            Self::CapabilityUnsupported => "capability_unsupported",
            Self::BlobMissing => "blob_missing",
            Self::RuntimeFailed => "runtime_failed",
            Self::IoError => "io_error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CheckpointError {
    pub code: CheckpointErrorCode,
    pub message: String,
}

impl CheckpointError {
    pub fn new(code: CheckpointErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for CheckpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for CheckpointError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FileCheckpointEntry {
    pub path: String,
    pub existed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub executable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FileCheckpointManifest {
    pub checkpoint_id: String,
    pub session_id: String,
    pub turn_seq: u64,
    pub turn_id: String,
    pub workspace_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default)]
    pub files: Vec<FileCheckpointEntry>,
    #[serde(default)]
    pub changes: Vec<DiffFileSummary>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    pub created_at_ms: i64,
}

impl FileCheckpointManifest {
    pub fn is_superseded(&self) -> bool {
        self.superseded_by.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FileRevertOutcome {
    pub session_id: String,
    pub checkpoint_id: String,
    pub workspace_ref: String,
    pub restored_files: Vec<String>,
    pub deleted_files: Vec<String>,
    pub unchanged_files: Vec<String>,
}

pub struct CaptureCheckpointParams<'a> {
    pub session_id: &'a str,
    pub checkpoint_id: &'a str,
    pub turn_seq: u64,
    pub turn_id: &'a str,
    pub runtime_ref: Option<&'a str>,
    pub label: Option<&'a str>,
    pub workspace_root: &'a Path,
    pub tracked_paths: &'a [String],
    pub created_at_ms: i64,
}

pub(crate) fn agent_checkpoint_node_schema() -> Result<NodeSchema, String> {
    let mut s = NodeSchema::new(NodeKind::new(NODE_KIND_AGENT_CHECKPOINT)?)
        .with_required_fields([
            "checkpoint_id",
            "session_id",
            "turn_seq",
            "turn_id",
            "workspace_ref",
            "created_at_ms",
        ])
        .with_field_type("turn_seq", FieldType::Integer)
        .with_field_type("created_at_ms", FieldType::Integer)
        .with_allowed_status_tags([CHECKPOINT_STATUS_ACTIVE, CHECKPOINT_STATUS_SUPERSEDED])
        .with_require_status_tag(true);
    for f in ["checkpoint_id", "session_id", "workspace_ref"] {
        s = s.with_field_type(f, FieldType::NonEmptyString);
    }
    Ok(s)
}

/// Validates and normalizes a workspace-relative POSIX file path, rejecting empty paths, absolute
/// paths, backslashes, NUL bytes, `.`/`..` segments, and VCS metadata roots.
pub fn normalize_workspace_rel_path(raw: &str) -> Result<String, CheckpointError> {
    if raw.is_empty() || raw.contains('\0') || raw.contains('\\') {
        return Err(CheckpointError::new(
            CheckpointErrorCode::InvalidPath,
            format!("invalid checkpoint path '{raw}'"),
        ));
    }
    if raw.starts_with('/') || raw.ends_with('/') {
        return Err(CheckpointError::new(
            CheckpointErrorCode::InvalidPath,
            format!("checkpoint path '{raw}' must be relative to workspace root"),
        ));
    }
    let path = Path::new(raw);
    let mut parts: Vec<&str> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Normal(seg) => {
                let Some(s) = seg.to_str() else {
                    return Err(CheckpointError::new(
                        CheckpointErrorCode::InvalidPath,
                        "checkpoint path must be valid UTF-8",
                    ));
                };
                if s.is_empty() || s == "." || s == ".." {
                    return Err(CheckpointError::new(
                        CheckpointErrorCode::InvalidPath,
                        format!("path traversal rejected in '{raw}'"),
                    ));
                }
                if parts.is_empty()
                    && (s.contains(':') || matches!(s, ".git" | ".hg" | ".jj" | ".svn"))
                {
                    return Err(CheckpointError::new(
                        CheckpointErrorCode::InvalidPath,
                        format!("forbidden root segment '{s}' in checkpoint path '{raw}'"),
                    ));
                }
                parts.push(s);
            }
            Component::CurDir
            | Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_) => {
                return Err(CheckpointError::new(
                    CheckpointErrorCode::InvalidPath,
                    format!("path traversal rejected in '{raw}'"),
                ));
            }
        }
    }
    if parts.is_empty() {
        return Err(CheckpointError::new(
            CheckpointErrorCode::InvalidPath,
            "checkpoint path must not be empty",
        ));
    }
    Ok(parts.join("/"))
}

/// Resolves a normalized workspace-relative path against `canon_root`, rejecting any symlink
/// component or ancestor escaping `canon_root`.
pub fn resolve_confined_workspace_path(
    canon_root: &Path,
    raw_rel: &str,
) -> Result<(String, PathBuf), CheckpointError> {
    let rel = normalize_workspace_rel_path(raw_rel)?;
    let mut cur = canon_root.to_path_buf();
    let mut deepest_existing = canon_root.to_path_buf();
    let mut missing_seen = false;
    for seg in rel.split('/') {
        cur.push(seg);
        if missing_seen {
            continue;
        }
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(CheckpointError::new(
                        CheckpointErrorCode::InvalidPath,
                        format!("symlink path '{rel}' rejected inside workspace"),
                    ));
                }
                deepest_existing.clone_from(&cur);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                missing_seen = true;
            }
            Err(e) => {
                return Err(CheckpointError::new(
                    CheckpointErrorCode::IoError,
                    format!("inspect workspace path '{rel}': {e}"),
                ));
            }
        }
    }
    let canon_existing = fs::canonicalize(&deepest_existing).map_err(|e| {
        CheckpointError::new(
            CheckpointErrorCode::IoError,
            format!("canonicalize workspace ancestor for '{rel}': {e}"),
        )
    })?;
    if !canon_existing.starts_with(canon_root) {
        return Err(CheckpointError::new(
            CheckpointErrorCode::InvalidPath,
            format!("path '{rel}' escapes workspace root"),
        ));
    }
    Ok((rel, cur))
}

fn canonical_workspace_dir(root: &Path) -> Result<PathBuf, CheckpointError> {
    let canon = fs::canonicalize(root).map_err(|e| {
        CheckpointError::new(
            CheckpointErrorCode::InvalidPath,
            format!("workspace '{}' is not accessible: {e}", root.display()),
        )
    })?;
    if !canon.is_dir() {
        return Err(CheckpointError::new(
            CheckpointErrorCode::InvalidPath,
            format!("workspace '{}' is not a directory", root.display()),
        ));
    }
    Ok(canon)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

fn is_valid_sha256(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn checkpoint_node_id(session_id: &str, checkpoint_id: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"impromptu:agent_checkpoint:v1:");
    h.update(session_id.as_bytes());
    h.update(b"\0");
    h.update(checkpoint_id.as_bytes());
    format!("fckpt-{}", &hex::encode(h.finalize())[..24])
}

fn compute_workspace_ref(entries: &[FileCheckpointEntry]) -> String {
    let mut h = Sha256::new();
    h.update(b"impromptu:workspace_checkpoint:v1\n");
    for e in entries {
        h.update(e.path.as_bytes());
        h.update(if e.existed { b"\t1\t" } else { b"\t0\t" });
        if let Some(ref sha) = e.sha256 {
            h.update(sha.as_bytes());
        }
        h.update(if e.executable { b"\tx\n" } else { b"\t-\n" });
    }
    format!("fsckpt-{}", &hex::encode(h.finalize())[..16])
}

fn is_executable(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}

fn ensure_private_dir(path: &Path) -> Result<(), CheckpointError> {
    fs::create_dir_all(path).map_err(|e| {
        CheckpointError::new(
            CheckpointErrorCode::IoError,
            format!("create checkpoint dir '{}': {e}", path.display()),
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn atomic_write_file(target: &Path, bytes: &[u8], mode_unix: u32) -> Result<(), CheckpointError> {
    let parent = target.parent().ok_or_else(|| {
        CheckpointError::new(
            CheckpointErrorCode::InvalidPath,
            format!("target '{}' has no parent directory", target.display()),
        )
    })?;
    fs::create_dir_all(parent).map_err(|e| {
        CheckpointError::new(
            CheckpointErrorCode::IoError,
            format!("create parent '{}': {e}", parent.display()),
        )
    })?;
    let nonce = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".imp-ckpt-{}-{nonce}.tmp", std::process::id()));
    let write_res = (|| -> Result<(), std::io::Error> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(mode_unix);
        }
        #[cfg(not(unix))]
        let _ = mode_unix;
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, target)?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(CheckpointError::new(
            CheckpointErrorCode::IoError,
            format!("atomic write '{}': {e}", target.display()),
        ));
    }
    Ok(())
}

fn diff_entries(
    prev: Option<&[FileCheckpointEntry]>,
    cur: &[FileCheckpointEntry],
) -> Vec<DiffFileSummary> {
    let Some(prev_list) = prev else {
        return Vec::new();
    };
    let prev_map: BTreeMap<&str, &FileCheckpointEntry> = prev_list
        .iter()
        .filter(|e| e.existed)
        .map(|e| (e.path.as_str(), e))
        .collect();
    let cur_map: BTreeMap<&str, &FileCheckpointEntry> = cur
        .iter()
        .filter(|e| e.existed)
        .map(|e| (e.path.as_str(), e))
        .collect();
    let mut all_paths: BTreeSet<&str> = BTreeSet::new();
    all_paths.extend(prev_map.keys().copied());
    all_paths.extend(cur_map.keys().copied());
    let mut out = Vec::new();
    for path in all_paths {
        match (prev_map.get(path), cur_map.get(path)) {
            (None, Some(_)) => out.push(DiffFileSummary {
                path: path.to_string(),
                status: DiffFileStatus::Added,
                additions: 0,
                deletions: 0,
            }),
            (Some(_), None) => out.push(DiffFileSummary {
                path: path.to_string(),
                status: DiffFileStatus::Deleted,
                additions: 0,
                deletions: 0,
            }),
            (Some(a), Some(b)) if a.sha256 != b.sha256 || a.executable != b.executable => {
                out.push(DiffFileSummary {
                    path: path.to_string(),
                    status: DiffFileStatus::Modified,
                    additions: 0,
                    deletions: 0,
                });
            }
            _ => {}
        }
    }
    out
}

struct WalkBudget {
    max_file_bytes: u64,
    max_total_bytes: u64,
    max_files: usize,
    max_dirs: usize,
    visited_dirs: usize,
    used_bytes: u64,
    truncated: bool,
    stop: bool,
    excluded_root: Option<PathBuf>,
}

fn walk_workspace_files(
    canon_root: &Path,
    dir: &Path,
    prefix: &str,
    budget: &mut WalkBudget,
    out: &mut BTreeMap<String, (PathBuf, fs::Metadata)>,
) -> Result<(), CheckpointError> {
    if budget.stop {
        return Ok(());
    }
    if budget.visited_dirs >= budget.max_dirs {
        budget.truncated = true;
        budget.stop = true;
        return Ok(());
    }
    budget.visited_dirs += 1;
    let entries = fs::read_dir(dir).map_err(|e| {
        CheckpointError::new(
            CheckpointErrorCode::IoError,
            format!("read workspace dir '{}': {e}", dir.display()),
        )
    })?;
    let mut sorted: Vec<(String, PathBuf)> = Vec::new();
    for item in entries {
        let entry = item.map_err(|e| {
            CheckpointError::new(
                CheckpointErrorCode::IoError,
                format!("read dir entry in '{}': {e}", dir.display()),
            )
        })?;
        let fname = entry.file_name();
        let Some(name) = fname.to_str() else {
            continue;
        };
        if name.starts_with(".imp-ckpt-") && name.ends_with(".tmp") {
            continue;
        }
        sorted.push((name.to_string(), entry.path()));
    }
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, full) in sorted {
        if budget.stop {
            return Ok(());
        }
        let meta = match fs::symlink_metadata(&full) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(CheckpointError::new(
                    CheckpointErrorCode::IoError,
                    format!("stat '{}': {e}", full.display()),
                ));
            }
        };
        let ft = meta.file_type();
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            let skipped = (prefix.is_empty() && SKIPPED_TOP_DIRS.contains(&name.as_str()))
                || SKIPPED_ANY_DEPTH_DIRS.contains(&name.as_str());
            if skipped {
                continue;
            }
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            let canon_sub = fs::canonicalize(&full).map_err(|e| {
                CheckpointError::new(
                    CheckpointErrorCode::IoError,
                    format!("canonicalize '{rel}': {e}"),
                )
            })?;
            if budget
                .excluded_root
                .as_deref()
                .is_some_and(|excl| canon_sub.starts_with(excl))
            {
                continue;
            }
            if canon_sub.starts_with(canon_root) {
                walk_workspace_files(canon_root, &full, &rel, budget, out)?;
                if budget.stop {
                    return Ok(());
                }
            }
        } else if ft.is_file() {
            if out.len() >= budget.max_files {
                budget.truncated = true;
                budget.stop = true;
                return Ok(());
            }
            let len = meta.len();
            if len > budget.max_file_bytes
                || budget.used_bytes.saturating_add(len) > budget.max_total_bytes
            {
                budget.truncated = true;
                continue;
            }
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            budget.used_bytes = budget.used_bytes.saturating_add(len);
            out.insert(rel, (full, meta));
        }
    }
    Ok(())
}

struct RestoreOp {
    rel: String,
    abs: PathBuf,
    bytes: Vec<u8>,
    executable: bool,
    changed: bool,
    prior: Option<(Vec<u8>, bool)>,
}

struct DeleteOp {
    rel: String,
    abs: PathBuf,
    prior: (Vec<u8>, bool),
}

pub(crate) struct PreparedFileRevert {
    pub manifest: FileCheckpointManifest,
    canon_root: PathBuf,
    restores: Vec<RestoreOp>,
    deletes: Vec<DeleteOp>,
}

impl PreparedFileRevert {
    pub fn apply(self) -> Result<FileRevertOutcome, CheckpointError> {
        let mut applied_prior: Vec<PriorFileEntry> = Vec::new();
        let mut restored_files = Vec::new();
        let mut deleted_files = Vec::new();
        let mut unchanged_files = Vec::new();

        for op in self.restores {
            if !op.changed {
                unchanged_files.push(op.rel);
                continue;
            }
            let mode = if op.executable { 0o755 } else { 0o644 };
            if let Err(err) = atomic_write_file(&op.abs, &op.bytes, mode) {
                rollback_fs_ops(&applied_prior);
                return Err(err);
            }
            applied_prior.push((op.abs, op.prior));
            restored_files.push(op.rel);
        }

        for op in self.deletes {
            match fs::remove_file(&op.abs) {
                Ok(()) => {
                    prune_empty_parents(&op.abs, &self.canon_root);
                    applied_prior.push((op.abs, Some(op.prior)));
                    deleted_files.push(op.rel);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    rollback_fs_ops(&applied_prior);
                    return Err(CheckpointError::new(
                        CheckpointErrorCode::IoError,
                        format!("remove post-checkpoint file '{}': {e}", op.rel),
                    ));
                }
            }
        }

        restored_files.sort();
        deleted_files.sort();
        unchanged_files.sort();
        Ok(FileRevertOutcome {
            session_id: self.manifest.session_id,
            checkpoint_id: self.manifest.checkpoint_id,
            workspace_ref: self.manifest.workspace_ref,
            restored_files,
            deleted_files,
            unchanged_files,
        })
    }
}

type PriorFileEntry = (PathBuf, Option<(Vec<u8>, bool)>);

fn rollback_fs_ops(applied: &[PriorFileEntry]) {
    for (path, prior) in applied.iter().rev() {
        match prior {
            Some((bytes, exec)) => {
                let mode = if *exec { 0o755 } else { 0o644 };
                let _ = atomic_write_file(path, bytes, mode);
            }
            None => {
                let _ = fs::remove_file(path);
            }
        }
    }
}

fn prune_empty_parents(file_path: &Path, canon_root: &Path) {
    let mut cur = file_path.parent();
    while let Some(dir) = cur {
        if dir == canon_root || !dir.starts_with(canon_root) {
            break;
        }
        if fs::remove_dir(dir).is_err() {
            break;
        }
        cur = dir.parent();
    }
}

#[derive(Clone)]
pub struct CheckpointManager {
    blob_root: PathBuf,
    config: CheckpointConfig,
}

impl CheckpointManager {
    pub fn new(runtime_root: &Path, config: CheckpointConfig) -> Self {
        Self {
            blob_root: runtime_root.join("checkpoints").join("blobs"),
            config,
        }
    }

    pub fn config(&self) -> CheckpointConfig {
        self.config
    }

    pub fn blob_root(&self) -> &Path {
        &self.blob_root
    }

    fn blob_path(&self, sha256: &str) -> Result<PathBuf, CheckpointError> {
        if !is_valid_sha256(sha256) {
            return Err(CheckpointError::new(
                CheckpointErrorCode::BlobMissing,
                format!("invalid checkpoint blob digest '{sha256}'"),
            ));
        }
        Ok(self.blob_root.join(&sha256[..2]).join(sha256))
    }

    fn walk_budget(&self) -> WalkBudget {
        let excluded_root = self
            .blob_root
            .parent()
            .and_then(|p| fs::canonicalize(p).ok())
            .or_else(|| fs::canonicalize(&self.blob_root).ok());
        WalkBudget {
            max_file_bytes: self.config.max_file_bytes,
            max_total_bytes: self.config.max_total_bytes,
            max_files: self.config.max_files,
            max_dirs: DEFAULT_MAX_CHECKPOINT_DIRS,
            visited_dirs: 0,
            used_bytes: 0,
            truncated: false,
            stop: false,
            excluded_root,
        }
    }

    fn store_blob(&self, bytes: &[u8]) -> Result<String, CheckpointError> {
        let sha = sha256_hex(bytes);
        let dst = self.blob_path(&sha)?;
        if dst.is_file() {
            return Ok(sha);
        }
        if let Some(ckpt_root) = self.blob_root.parent() {
            ensure_private_dir(ckpt_root)?;
        }
        ensure_private_dir(&self.blob_root)?;
        if let Some(parent) = dst.parent() {
            ensure_private_dir(parent)?;
        }
        atomic_write_file(&dst, bytes, 0o600)?;
        Ok(sha)
    }

    fn load_blob(&self, sha256: &str) -> Result<Vec<u8>, CheckpointError> {
        let path = self.blob_path(sha256)?;
        let bytes = fs::read(&path).map_err(|e| {
            CheckpointError::new(
                CheckpointErrorCode::BlobMissing,
                format!("missing checkpoint blob '{sha256}': {e}"),
            )
        })?;
        let actual = sha256_hex(&bytes);
        if actual != sha256 {
            return Err(CheckpointError::new(
                CheckpointErrorCode::BlobMissing,
                format!("checkpoint blob '{sha256}' failed integrity check (got '{actual}')"),
            ));
        }
        Ok(bytes)
    }

    pub fn capture(
        &self,
        store: &dyn StoreBackend,
        caller: &Caller,
        params: CaptureCheckpointParams<'_>,
    ) -> Result<FileCheckpointManifest, CheckpointError> {
        let canon_root = canonical_workspace_dir(params.workspace_root)?;
        let mut budget = self.walk_budget();
        let mut discovered: BTreeMap<String, (PathBuf, fs::Metadata)> = BTreeMap::new();
        walk_workspace_files(&canon_root, &canon_root, "", &mut budget, &mut discovered)?;

        let mut entries_by_path: BTreeMap<String, FileCheckpointEntry> = BTreeMap::new();
        for (rel, (full, meta)) in discovered {
            let bytes = match fs::read(&full) {
                Ok(b) => b,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    return Err(CheckpointError::new(
                        CheckpointErrorCode::IoError,
                        format!("read workspace file '{rel}': {e}"),
                    ));
                }
            };
            let sha = self.store_blob(&bytes)?;
            entries_by_path.insert(
                rel.clone(),
                FileCheckpointEntry {
                    path: rel,
                    existed: true,
                    sha256: Some(sha),
                    size_bytes: bytes.len() as u64,
                    executable: is_executable(&meta),
                },
            );
        }

        for raw in params.tracked_paths {
            let (rel, full) = resolve_confined_workspace_path(&canon_root, raw)?;
            if entries_by_path.contains_key(&rel) {
                continue;
            }
            match fs::symlink_metadata(&full) {
                Ok(meta) if meta.file_type().is_file() => {
                    if meta.len() <= self.config.max_file_bytes {
                        let bytes = fs::read(&full).map_err(|e| {
                            CheckpointError::new(
                                CheckpointErrorCode::IoError,
                                format!("read tracked file '{rel}': {e}"),
                            )
                        })?;
                        let sha = self.store_blob(&bytes)?;
                        entries_by_path.insert(
                            rel.clone(),
                            FileCheckpointEntry {
                                path: rel,
                                existed: true,
                                sha256: Some(sha),
                                size_bytes: bytes.len() as u64,
                                executable: is_executable(&meta),
                            },
                        );
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    entries_by_path.insert(
                        rel.clone(),
                        FileCheckpointEntry {
                            path: rel,
                            existed: false,
                            sha256: None,
                            size_bytes: 0,
                            executable: false,
                        },
                    );
                }
                _ => {}
            }
        }

        let files: Vec<FileCheckpointEntry> = entries_by_path.into_values().collect();
        let prior = self
            .list_for_session(store, params.session_id)?
            .into_iter()
            .filter(|m| !m.is_superseded() && m.turn_seq < params.turn_seq)
            .max_by_key(|m| m.turn_seq);
        let changes = diff_entries(prior.as_ref().map(|m| m.files.as_slice()), &files);
        let workspace_ref = compute_workspace_ref(&files);
        let manifest = FileCheckpointManifest {
            checkpoint_id: params.checkpoint_id.to_string(),
            session_id: params.session_id.to_string(),
            turn_seq: params.turn_seq,
            turn_id: params.turn_id.to_string(),
            workspace_ref,
            runtime_ref: params.runtime_ref.map(ToString::to_string),
            label: params.label.map(ToString::to_string),
            files,
            changes,
            truncated: budget.truncated,
            superseded_by: None,
            created_at_ms: if params.created_at_ms > 0 {
                params.created_at_ms
            } else {
                epoch_now_ms()
            },
        };
        self.persist_manifest(store, caller, &manifest)?;
        Ok(manifest)
    }

    pub fn persist_manifest(
        &self,
        store: &dyn StoreBackend,
        caller: &Caller,
        manifest: &FileCheckpointManifest,
    ) -> Result<(), CheckpointError> {
        let node_id = checkpoint_node_id(&manifest.session_id, &manifest.checkpoint_id);
        let status_tag = if manifest.is_superseded() {
            CHECKPOINT_STATUS_SUPERSEDED
        } else {
            CHECKPOINT_STATUS_ACTIVE
        };
        let tags = vec![
            NODE_KIND_AGENT_CHECKPOINT.to_string(),
            status_tag.to_string(),
            format!("agent_session:{}", manifest.session_id),
        ];
        let body = serde_json::to_value(manifest).map_err(|e| {
            CheckpointError::new(
                CheckpointErrorCode::IoError,
                format!("serialize checkpoint manifest: {e}"),
            )
        })?;
        for _ in 0..8 {
            let cur = store
                .node_get(&node_id)
                .map_err(|e| CheckpointError::new(CheckpointErrorCode::IoError, e))?;
            let (expected, owner, is_new) = match &cur {
                Some(n) => (n.version, n.owner.clone(), false),
                None => (0, caller.principal.clone(), true),
            };
            let mut ops = vec![CommitOp::PutNode {
                id: Some(node_id.clone()),
                owner,
                tags: tags.clone(),
                body: body.clone(),
            }];
            if is_new {
                ops.push(CommitOp::PutEdge {
                    actor: caller.principal.clone(),
                    src: node_id.clone(),
                    dst: Handle::Node(manifest.session_id.clone()),
                    kind: Some(EDGE_RELATES_TO.into()),
                });
            }
            match store.commit_as(
                caller,
                &[Precondition::NodeVersion {
                    id: node_id.clone(),
                    expected,
                }],
                &ops,
            ) {
                Ok(_) => return Ok(()),
                Err(CommitError::PreconditionFailed(_)) => continue,
                Err(e) => {
                    return Err(CheckpointError::new(
                        CheckpointErrorCode::IoError,
                        format!("commit agent_checkpoint '{node_id}': {e}"),
                    ));
                }
            }
        }
        Err(CheckpointError::new(
            CheckpointErrorCode::IoError,
            format!(
                "CAS contention persisting checkpoint '{}'",
                manifest.checkpoint_id
            ),
        ))
    }

    pub fn list_for_session(
        &self,
        store: &dyn StoreBackend,
        session_id: &str,
    ) -> Result<Vec<FileCheckpointManifest>, CheckpointError> {
        let nodes = store
            .node_query(NodeQuery {
                tags: vec![
                    NODE_KIND_AGENT_CHECKPOINT.to_string(),
                    format!("agent_session:{session_id}"),
                ],
                limit: Some(MAX_CHECKPOINT_QUERY_LIMIT),
                ..Default::default()
            })
            .map_err(|e| CheckpointError::new(CheckpointErrorCode::IoError, e))?;
        let mut out = Vec::with_capacity(nodes.len());
        for node in nodes {
            out.push(decode_manifest(&node)?);
        }
        out.sort_by(|a, b| {
            a.turn_seq
                .cmp(&b.turn_seq)
                .then_with(|| a.created_at_ms.cmp(&b.created_at_ms))
                .then_with(|| a.checkpoint_id.cmp(&b.checkpoint_id))
        });
        Ok(out)
    }

    /// Resolves `checkpoint_id` for `session_id`, returning `Err(OwnershipMismatch)` when the
    /// checkpoint belongs to a different session and `Ok(None)` when no manifest was recorded.
    pub fn find_for_session(
        &self,
        store: &dyn StoreBackend,
        session_id: &str,
        checkpoint_id: &str,
    ) -> Result<Option<FileCheckpointManifest>, CheckpointError> {
        self.find_for_session_scoped(store, session_id, checkpoint_id, true)
    }

    /// Like [`Self::find_for_session`], optionally skipping the cross-session manifest scan when
    /// `session_id` already owns `checkpoint_id` in its runtime `checkpoints` list (so two sessions
    /// sharing a generic runtime checkpoint ID do not collide when only one has a file manifest).
    pub(crate) fn find_for_session_scoped(
        &self,
        store: &dyn StoreBackend,
        session_id: &str,
        checkpoint_id: &str,
        check_other_sessions: bool,
    ) -> Result<Option<FileCheckpointManifest>, CheckpointError> {
        let node_id = checkpoint_node_id(session_id, checkpoint_id);
        if let Some(node) = store
            .node_get(&node_id)
            .map_err(|e| CheckpointError::new(CheckpointErrorCode::IoError, e))?
            .filter(|n| !n.deleted && n.has_tag(NODE_KIND_AGENT_CHECKPOINT))
        {
            let manifest = decode_manifest(&node)?;
            if manifest.session_id != session_id {
                return Err(CheckpointError::new(
                    CheckpointErrorCode::OwnershipMismatch,
                    format!(
                        "checkpoint '{checkpoint_id}' does not belong to session '{session_id}'"
                    ),
                ));
            }
            return Ok(Some(manifest));
        }
        if !check_other_sessions {
            return Ok(None);
        }
        let all = store
            .node_query(NodeQuery {
                tags: vec![NODE_KIND_AGENT_CHECKPOINT.to_string()],
                limit: Some(MAX_CHECKPOINT_QUERY_LIMIT),
                ..Default::default()
            })
            .map_err(|e| CheckpointError::new(CheckpointErrorCode::IoError, e))?;
        for node in all {
            if let Ok(m) = decode_manifest(&node) {
                if m.checkpoint_id == checkpoint_id && m.session_id != session_id {
                    return Err(CheckpointError::new(
                        CheckpointErrorCode::OwnershipMismatch,
                        format!(
                            "checkpoint '{checkpoint_id}' belongs to another session, not '{session_id}'"
                        ),
                    ));
                }
            }
        }
        Ok(None)
    }

    /// Validates checkpoint ownership, superseded state, workspace confinement, and blob integrity
    /// before touching a single workspace byte.
    pub(crate) fn prepare_revert(
        &self,
        store: &dyn StoreBackend,
        session_id: &str,
        workspace_root: &Path,
        manifest: FileCheckpointManifest,
    ) -> Result<PreparedFileRevert, CheckpointError> {
        if manifest.session_id != session_id {
            return Err(CheckpointError::new(
                CheckpointErrorCode::OwnershipMismatch,
                format!(
                    "checkpoint '{}' does not belong to session '{session_id}'",
                    manifest.checkpoint_id
                ),
            ));
        }
        if let Some(ref by) = manifest.superseded_by {
            return Err(CheckpointError::new(
                CheckpointErrorCode::Superseded,
                format!(
                    "checkpoint '{}' on session '{session_id}' was superseded by '{by}'",
                    manifest.checkpoint_id
                ),
            ));
        }
        let canon_root = canonical_workspace_dir(workspace_root)?;
        let mut target_present: BTreeSet<String> = BTreeSet::new();
        let mut explicit_absent: BTreeSet<String> = BTreeSet::new();
        let mut restores: Vec<RestoreOp> = Vec::new();

        for entry in &manifest.files {
            let (rel, abs) = resolve_confined_workspace_path(&canon_root, &entry.path)?;
            if entry.existed {
                let sha = entry.sha256.as_deref().ok_or_else(|| {
                    CheckpointError::new(
                        CheckpointErrorCode::BlobMissing,
                        format!("checkpoint entry '{rel}' missing sha256 digest"),
                    )
                })?;
                let bytes = self.load_blob(sha)?;
                let prior = read_existing_regular_file(&abs, &rel)?;
                let changed = match &prior {
                    Some((cur_bytes, cur_exec)) => {
                        *cur_exec != entry.executable || sha256_hex(cur_bytes) != sha
                    }
                    None => true,
                };
                target_present.insert(rel.clone());
                restores.push(RestoreOp {
                    rel,
                    abs,
                    bytes,
                    executable: entry.executable,
                    changed,
                    prior,
                });
            } else {
                explicit_absent.insert(rel);
            }
        }

        // Gather files to delete: explicitly absent entries, plus (only when `manifest` is
        // non-truncated, so pre-existing files omitted due to `max_files`/`max_file_bytes`/
        // `max_total_bytes`/`max_dirs` can never be deleted) files recorded in later checkpoints
        // for this session and any new regular files currently in the workspace.
        let mut delete_candidates: BTreeSet<String> = explicit_absent;
        if !manifest.truncated {
            for later in self.list_for_session(store, session_id)? {
                if later.turn_seq > manifest.turn_seq {
                    for f in later.files {
                        if f.existed && !target_present.contains(&f.path) {
                            delete_candidates.insert(f.path);
                        }
                    }
                }
            }
            let mut budget = self.walk_budget();
            let mut live_files = BTreeMap::new();
            walk_workspace_files(&canon_root, &canon_root, "", &mut budget, &mut live_files)?;
            for rel in live_files.into_keys() {
                if !target_present.contains(&rel) {
                    delete_candidates.insert(rel);
                }
            }
        }

        let mut deletes = Vec::new();
        for raw_rel in delete_candidates {
            let (rel, abs) = resolve_confined_workspace_path(&canon_root, &raw_rel)?;
            if let Some(prior) = read_existing_regular_file(&abs, &rel)? {
                deletes.push(DeleteOp { rel, abs, prior });
            }
        }

        Ok(PreparedFileRevert {
            manifest,
            canon_root,
            restores,
            deletes,
        })
    }

    pub fn mark_superseded_after(
        &self,
        store: &dyn StoreBackend,
        caller: &Caller,
        session_id: &str,
        keep_turn_seq: u64,
        keep_checkpoint_id: &str,
        superseded_by: &str,
    ) -> Result<(), CheckpointError> {
        for mut m in self.list_for_session(store, session_id)? {
            if !m.is_superseded()
                && m.turn_seq > keep_turn_seq
                && m.checkpoint_id != keep_checkpoint_id
            {
                m.superseded_by = Some(superseded_by.to_string());
                self.persist_manifest(store, caller, &m)?;
            }
        }
        Ok(())
    }
}

fn read_existing_regular_file(
    abs: &Path,
    rel: &str,
) -> Result<Option<(Vec<u8>, bool)>, CheckpointError> {
    match fs::symlink_metadata(abs) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(CheckpointError::new(
                    CheckpointErrorCode::InvalidPath,
                    format!("refusing to overwrite symlink '{rel}'"),
                ));
            }
            if !meta.file_type().is_file() {
                return Err(CheckpointError::new(
                    CheckpointErrorCode::InvalidPath,
                    format!("cannot overwrite non-regular path '{rel}'"),
                ));
            }
            let bytes = fs::read(abs).map_err(|e| {
                CheckpointError::new(
                    CheckpointErrorCode::IoError,
                    format!("read current file '{rel}': {e}"),
                )
            })?;
            Ok(Some((bytes, is_executable(&meta))))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(CheckpointError::new(
            CheckpointErrorCode::IoError,
            format!("stat current file '{rel}': {e}"),
        )),
    }
}

fn decode_manifest(node: &Node) -> Result<FileCheckpointManifest, CheckpointError> {
    serde_json::from_value(node.body.clone()).map_err(|e| {
        CheckpointError::new(
            CheckpointErrorCode::IoError,
            format!("decode agent_checkpoint '{}': {e}", node.id),
        )
    })
}
