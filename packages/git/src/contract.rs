//! Canonical `schema_version = 1` `DiffProvider` wire contract and typed errors
//! for `packages/git` (`specs/diff-mode.md` §§4.2–4.4, §5).

use impromptu_core::rpc::{RpcError, RpcErrorCode};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fmt;

/// Payload-level `DiffProvider` wire schema version.
pub const SCHEMA_VERSION: u32 = 1;
/// Canonical provider identifier and URI scheme owned by `packages/git`.
pub const PROVIDER_ID: &str = "git";
/// Human-readable provider display name returned by `diff_provider/describe`.
pub const PROVIDER_DISPLAY_NAME: &str = "Git";

pub const METHOD_DIFF_PROVIDER_DESCRIBE: &str = "diff_provider/describe";
pub const METHOD_DIFF_PROVIDER_RESOLVE: &str = "diff_provider/resolve";
pub const METHOD_DIFF_PROVIDER_INTERDIFF: &str = "diff_provider/interdiff";
pub const METHOD_DIFF_PROVIDER_FILE_DIFF: &str = "diff_provider/file_diff";
pub const METHOD_DIFF_PROVIDER_CONTEXT: &str = "diff_provider/context";
pub const METHOD_DIFF_PROVIDER_BLAME: &str = "diff_provider/blame";
pub const METHOD_DIFF_PROVIDER_BLOB: &str = "diff_provider/blob";
pub const METHOD_DIFF_PROVIDER_SNAPSHOT_CAPTURE: &str = "diff_provider/snapshot_capture";
pub const METHOD_GIT_FORMAT_PATCH_EXPORT: &str = "git/format_patch_export";
pub const METHOD_GIT_FORMAT_PATCH_PARSE: &str = "git/format_patch_parse";

/// Maximum rendered line length in bytes before marking `truncated = true`.
pub const MAX_DIFF_LINE_BYTES: usize = 4_096;
/// Maximum changed lines in a single file before setting `collapsed_reason`.
pub const COLLAPSE_FILE_CHANGED_LINES: u32 = 1_500;
/// Maximum file/patch byte size before setting `collapsed_reason`.
pub const COLLAPSE_FILE_BYTES: u64 = 256 * 1024;
/// Default maximum files indexed in a single `ChangeSnapshot` manifest.
pub const DEFAULT_MAX_MANIFEST_FILES: usize = 10_000;
/// Default maximum raw unified patch bytes indexed per `ChangeSnapshot` (50 MiB).
pub const DEFAULT_MAX_PATCH_BYTES: usize = 50 * 1024 * 1024;
/// Default maximum inline blob payload bytes (2 MiB).
pub const DEFAULT_MAX_BLOB_BYTES: usize = 2 * 1024 * 1024;
/// Maximum lines permitted in a single `diff_provider/blame` request.
pub const MAX_BLAME_LINES: u32 = 500;
/// Maximum lines permitted in a single `diff_provider/context` request.
pub const MAX_CONTEXT_LINES: u32 = 5_000;
/// Maximum line length (in chars) eligible for bounded intra-line word diffing.
pub const MAX_INTRALINE_CHARS: usize = 2_000;
/// Minimum token similarity required to emit intra-line spans.
pub const MIN_INTRALINE_SIMILARITY: f64 = 0.25;
/// Default hunk page size for `diff_provider/file_diff`.
pub const DEFAULT_FILE_DIFF_HUNK_LIMIT: usize = 200;
/// Maximum hunk page size for `diff_provider/file_diff`.
pub const MAX_FILE_DIFF_HUNK_LIMIT: usize = 2_000;

/// Computes the canonical `change_key = "<provider>:<sha256_32hex(canonical_change_ref)>"`.
pub fn change_key_for(provider: &str, canonical_change_ref: &str) -> String {
    let digest = hex::encode(Sha256::digest(canonical_change_ref.as_bytes()));
    format!("{provider}:{}", &digest[..32])
}

/// Returns the `sha256_32hex` suffix of a canonical `git:<sha256_32hex>` key.
pub fn change_key_hash(canonical_change_ref: &str) -> String {
    let digest = hex::encode(Sha256::digest(canonical_change_ref.as_bytes()));
    digest[..32].to_string()
}

/// Typed error returned by `packages/git` operations and mapped cleanly to JSON-RPC codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitError {
    InvalidInput(String),
    Forbidden(String),
    NotFound(String),
    StaleSnapshot { expected: String, actual: String },
    Timeout(String),
    Cancelled(String),
    Disabled(String),
    Exec(String),
    Io(String),
}

impl fmt::Display for GitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "invalid git input: {msg}"),
            Self::Forbidden(msg) => write!(f, "forbidden: {msg}"),
            Self::NotFound(msg) => write!(f, "not found: {msg}"),
            Self::StaleSnapshot { expected, actual } => write!(
                f,
                "snapshot_hash mismatch: requested '{expected}', current is '{actual}'"
            ),
            Self::Timeout(msg) => write!(f, "git timeout: {msg}"),
            Self::Cancelled(msg) => write!(f, "git cancelled: {msg}"),
            Self::Disabled(msg) => write!(f, "{msg}"),
            Self::Exec(msg) => write!(f, "git error: {msg}"),
            Self::Io(msg) => write!(f, "io error: {msg}"),
        }
    }
}

impl std::error::Error for GitError {}

impl GitError {
    pub fn to_rpc_error(&self) -> RpcError {
        let code = match self {
            Self::InvalidInput(_) => RpcErrorCode::InvalidParams,
            Self::Forbidden(_) => RpcErrorCode::Forbidden,
            Self::NotFound(_) => RpcErrorCode::NotFound,
            Self::StaleSnapshot { .. } => RpcErrorCode::PreconditionFailed,
            Self::Timeout(_) => RpcErrorCode::Timeout,
            Self::Cancelled(_) => RpcErrorCode::Cancelled,
            Self::Disabled(_) => RpcErrorCode::InvalidRequest,
            Self::Exec(_) | Self::Io(_) => RpcErrorCode::InternalError,
        };
        RpcError::new(code, self.to_string())
    }
}

impl From<GitError> for RpcError {
    fn from(err: GitError) -> Self {
        err.to_rpc_error()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChangeState {
    Draft,
    Pending,
    Landed,
    Abandoned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
    Copied,
    ModeOnly,
    Conflicted,
}

impl FileStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Modified => "modified",
            Self::Deleted => "deleted",
            Self::Renamed => "renamed",
            Self::Copied => "copied",
            Self::ModeOnly => "mode_only",
            Self::Conflicted => "conflicted",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileCategory {
    Source,
    Test,
    Doc,
    Config,
    Generated,
    Lockfile,
    Vendored,
    Image,
    Binary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InterdiffKind {
    Exact,
    #[serde(rename = "rebased_3way")]
    Rebased3Way,
    PatchDelta,
    FallbackRaw,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiffScope {
    Worktree,
    Staged,
    Unstaged,
}

impl DiffScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Worktree => "worktree",
            Self::Staged => "staged",
            Self::Unstaged => "unstaged",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiffSide {
    Old,
    New,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKind {
    Context,
    Add,
    Del,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "snake_case")]
pub struct DiffProviderCaps {
    pub context: bool,
    pub blame: bool,
    pub interdiff: bool,
    pub rebased_3way: bool,
    pub blobs: bool,
    pub stack: bool,
    pub staged_index: bool,
    pub local_snapshots: bool,
    pub worktrees: bool,
    pub patch_bundles: bool,
    pub ignore_whitespace: bool,
    pub writable_workspace: bool,
}

impl DiffProviderCaps {
    /// Full capability set advertised by `packages/git` on `diff_provider/describe`.
    pub const fn git_default() -> Self {
        Self {
            context: true,
            blame: true,
            interdiff: true,
            rebased_3way: true,
            blobs: true,
            stack: true,
            staged_index: true,
            local_snapshots: true,
            worktrees: true,
            patch_bundles: true,
            ignore_whitespace: true,
            writable_workspace: true,
        }
    }

    /// Capability set for an immutable `PatchBundle` or `format-patch` snapshot.
    pub const fn for_patch_bundle(has_local_base: bool) -> Self {
        Self {
            context: has_local_base,
            blame: false,
            interdiff: false,
            rebased_3way: false,
            blobs: has_local_base,
            stack: true,
            staged_index: false,
            local_snapshots: false,
            worktrees: false,
            patch_bundles: true,
            ignore_whitespace: true,
            writable_workspace: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct DiffProviderDescriptor {
    pub schema_version: u32,
    pub id: String,
    pub schemes: Vec<String>,
    pub display_name: String,
    pub caps: DiffProviderCaps,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct RevisionMeta {
    pub rev_id: String,
    pub ordinal: u32,
    pub snapshot_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_rev: Option<String>,
    #[serde(default)]
    pub parent_revs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_meta: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct InterdiffMeta {
    pub from_rev: String,
    pub to_rev: String,
    pub kind: InterdiffKind,
    pub base_moved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_base_rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_base_rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_snapshot_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_snapshot_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range_diff: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct ChangeStackEntry {
    pub change_ref: String,
    pub title: String,
    pub rev_id: String,
    #[serde(default)]
    pub ordinal: u32,
    pub state: ChangeState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relation: Option<String>,
    #[serde(default)]
    pub added: u32,
    #[serde(default)]
    pub deleted: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct ChangeStack {
    pub entries: Vec<ChangeStackEntry>,
    pub active_idx: usize,
    pub cumulative: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cumulative_ref: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "snake_case")]
pub struct SnapshotStats {
    pub files: u32,
    pub added: u32,
    pub deleted: u32,
    pub generated_lines: u32,
    pub orphan_dist_only: bool,
    pub hunks: u32,
    pub file_only: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct FileDiffMeta {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub status: FileStatus,
    pub category: FileCategory,
    pub added: u32,
    pub deleted: u32,
    #[serde(default)]
    pub hunk_ids: Vec<String>,
    pub file_hash: String,
    #[serde(default)]
    pub size_bytes: u64,
    pub is_file_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collapsed_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct MediaReceiptRef {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_ref: Option<String>,
    pub mime_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(default)]
    pub safe_inline_image: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct TruncationInfo {
    pub reason: String,
    pub max_files: usize,
    pub max_bytes: u64,
    pub indexed_files: usize,
    pub indexed_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_files: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub omitted_files: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct ChangeSnapshot {
    pub schema_version: u32,
    pub change_ref: String,
    pub change_key: String,
    pub provider: String,
    pub title: String,
    pub description: String,
    pub state: ChangeState,
    pub mutable: bool,
    pub rev: RevisionMeta,
    #[serde(default)]
    pub revisions: Vec<RevisionMeta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interdiff: Option<InterdiffMeta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack: Option<ChangeStack>,
    pub stats: SnapshotStats,
    #[serde(default)]
    pub files: Vec<FileDiffMeta>,
    #[serde(default)]
    pub media: Vec<MediaReceiptRef>,
    pub caps: DiffProviderCaps,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated: Option<TruncationInfo>,
}

/// UTF-8 byte-offset intra-line highlight span inside [`DiffLine::text`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct DiffSpan {
    pub start: u32,
    pub end: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct DiffLine {
    pub kind: DiffLineKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_line: Option<u32>,
    pub text: String,
    #[serde(default)]
    pub spans: Vec<DiffSpan>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct DiffHunk {
    pub hunk_id: String,
    pub old_start: u32,
    pub old_count: u32,
    pub new_start: u32,
    pub new_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_symbol: Option<String>,
    pub content_hash: String,
    pub context_before_hash: String,
    pub context_after_hash: String,
    pub changed_lines: u32,
    pub whitespace_only: bool,
    #[serde(default)]
    pub lines: Vec<DiffLine>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct BinaryDiffMeta {
    pub mime_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_blob_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_blob_ref: Option<String>,
    #[serde(default)]
    pub safe_inline_image: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct FileDiff {
    pub schema_version: u32,
    pub change_ref: String,
    pub snapshot_hash: String,
    pub file: FileDiffMeta,
    #[serde(default)]
    pub hunks: Vec<DiffHunk>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<BinaryDiffMeta>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct ContextLine {
    pub line: u32,
    pub text: String,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct ContextLines {
    pub schema_version: u32,
    pub change_ref: String,
    pub snapshot_hash: String,
    pub path: String,
    pub side: DiffSide,
    pub start: u32,
    pub end: u32,
    pub total_lines: u32,
    #[serde(default)]
    pub lines: Vec<ContextLine>,
    #[serde(default)]
    pub has_more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct BlameSpan {
    pub start: u32,
    pub end: u32,
    pub commit: String,
    pub author: String,
    pub author_time_ms: i64,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct BlobRef {
    pub schema_version: u32,
    pub path: String,
    pub side: DiffSide,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    pub mime_type: String,
    pub size_bytes: u64,
    pub safe_inline_image: bool,
    pub is_binary: bool,
    pub oversized: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_base64: Option<String>,
}

// ── RPC request / response payloads ──────────────────────────────────────────

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields, rename_all = "snake_case")]
pub struct DescribeReq {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub struct ResolveReq {
    pub change_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<DiffScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_root: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub struct InterdiffReq {
    pub change_ref: String,
    pub from_rev: String,
    pub to_rev: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_root: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub struct FileDiffReq {
    pub change_ref: String,
    pub snapshot_hash: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_whitespace: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_root: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub struct ContextReq {
    pub change_ref: String,
    pub snapshot_hash: String,
    pub path: String,
    pub side: DiffSide,
    pub start: u32,
    pub end: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_root: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub struct BlameReq {
    pub change_ref: String,
    pub snapshot_hash: String,
    pub path: String,
    pub side: DiffSide,
    pub start: u32,
    pub end: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_root: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub struct BlobReq {
    pub change_ref: String,
    pub snapshot_hash: String,
    pub path: String,
    pub side: DiffSide,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_root: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub struct SnapshotCaptureReq {
    pub change_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_untracked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_root: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub struct FormatPatchExportReq {
    pub change_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_root: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct FormatPatchExportResp {
    pub schema_version: u32,
    pub change_ref: String,
    pub patch_count: u32,
    pub mbox: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_rev: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub struct FormatPatchParseReq {
    pub mbox: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_root: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct ParsedFormatPatch {
    pub index: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    pub subject: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
    #[serde(default)]
    pub files: Vec<FileDiffMeta>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct FormatPatchParseResp {
    pub schema_version: u32,
    pub patches: Vec<ParsedFormatPatch>,
    pub snapshot: ChangeSnapshot,
}
