//! Canonical `schema_version = 1` wire contracts for `plugins/diff`, `DiffProvider`, and
//! `ReviewProvider` (`specs/diff-mode.md` §§3, 4, 6.2–6.4, 7, 9).

use impromptu_core::plugin::CORE_PLUGIN_RPC_VERSION;
use impromptu_turn::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub const PLUGIN_NAME: &str = "diff";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;
pub const DIFF_SCHEMA_VERSION: u32 = 1;
pub const DIFF_BIN_NAME: &str = "impromptu-diff";
pub const DIFF_PLUGIN_TOML: &str = include_str!("../plugin.toml");

// Large-diff & boundary limits (`specs/diff-mode.md` §§4.4, 6.1, 7.2, 7.4).
pub const MAX_LOCATOR_LEN: usize = 256;
pub const MAX_CHANGE_REF_LEN: usize = 320;
pub const MAX_DIFF_LINE_BYTES: usize = 4096;
pub const MAX_FULL_LINE_BYTES: usize = 128 * 1024;
pub const FILE_COLLAPSE_BYTES: u64 = 256 * 1024;
pub const FILE_COLLAPSE_CHANGED_LINES: u32 = 1500;
pub const MAX_MANIFEST_FILES: usize = 10_000;
pub const MAX_MANIFEST_BYTES: u64 = 50 * 1024 * 1024;
pub const MAX_INLINE_BLOB_BYTES: u64 = 2 * 1024 * 1024;
pub const MAX_INLINE_TOUR_BYTES: usize = 64 * 1024;
pub const MAX_MANIFEST_REVISIONS_STORED: usize = 50;
pub const MAX_INTRALINE_CHARS: usize = 2000;
pub const MIN_INTRALINE_SIMILARITY: f64 = 0.25;
pub const MAX_QUOTE_LINES: usize = 40;
pub const MAX_QUOTE_BYTES: usize = 4096;
pub const MAX_ANCHOR_CONTEXT_LINES: usize = 3;
pub const MIN_MULTI_HUNK_SPANS: usize = 2;
pub const MAX_MULTI_HUNK_SPANS: usize = 16;
pub const MAX_BLAME_LINES: u32 = 500;
pub const MAX_CONTEXT_LINES: u32 = 5000;
pub const MAX_COMMENT_BODY_CHARS: usize = 32_768;
pub const MAX_TASK_TITLE_CHARS: usize = 160;
pub const MAX_TASK_DESCRIPTION_CHARS: usize = 65_536;
pub const SMART_AMEND_GROUP_CAP: usize = 8;
pub const DEFAULT_COMMAND_TIMEOUT_MS: u64 = 15_000;

// Store node kinds, ID prefixes, and tag prefixes (`specs/diff-mode.md` §4.5).
pub const TAG_DIFF_SNAPSHOT: &str = "diff_snapshot";
pub const TAG_DIFF_REVIEW: &str = "diff_review";
pub const TAG_DIFF_COMMENT: &str = "diff_comment";
pub const TAG_DIFF_TOUR: &str = "diff_tour";
pub const TAG_DIFF_PROGRESS: &str = "diff_progress";
pub const TAG_DIFF_REPLY: &str = "diff:reply";
pub const TAG_STATE: &str = "state";
pub const TAG_TASK: &str = "task";
pub const TAG_TASK_SEQ: &str = "task_seq";
pub const TAG_HOLD_PENDING: &str = "hold_pending";
pub const TAG_BLOB_REF: &str = "blob_ref";

pub const TAG_PREFIX_DIFF: &str = "diff:";
pub const TAG_PREFIX_CHANGE: &str = "change:";
pub const TAG_PREFIX_PROVIDER: &str = "diff:provider:";
pub const TAG_PREFIX_ROLE: &str = "diff:role:";
pub const TAG_PREFIX_KIND: &str = "diff:kind:";
pub const TAG_PREFIX_AUTHOR: &str = "diff:author:";
pub const TAG_PREFIX_PUBLISH: &str = "diff:publish:";
pub const TAG_PREFIX_STATUS: &str = "status:";
pub const TAG_PREFIX_PRIORITY: &str = "priority:";
pub const TAG_PREFIX_CHANNEL: &str = "channel:";

pub const ID_PREFIX_SNAPSHOT: &str = "dsnap:";
pub const ID_PREFIX_REVIEW: &str = "drev:";
pub const ID_PREFIX_COMMENT_LOCAL: &str = "dcmt-";
pub const ID_PREFIX_COMMENT_EXT: &str = "dcmt-ext-";
pub const ID_PREFIX_TOUR: &str = "dtour:";
pub const ID_PREFIX_PROGRESS: &str = "dprog:";
pub const ID_PREFIX_BLOB: &str = "blob:";
pub const TASKS_SEQ_NODE_ID: &str = "tasks:seq";

// Reused canonical edge kinds (`specs/diff-mode.md` §§3, 7.2).
pub const EDGE_KIND_DERIVED_FROM: &str = "derived_from";
pub const EDGE_KIND_REPLIES_TO: &str = "replies_to";
pub const EDGE_KIND_RELATES_TO: &str = "relates_to";
pub const EDGE_KIND_DEPENDS_ON: &str = "depends_on";
pub const EDGE_KIND_SUBTASK_OF: &str = "subtask_of";
pub const EDGE_KIND_SUPERSEDED_BY: &str = "superseded_by";

// Lifecycle events (`specs/diff-mode.md` §7.3).
pub const EVENT_DIFF_REVIEW_SYNCED: &str = "diff.review.synced";
pub const EVENT_DIFF_COMMENT_PUBLISHED: &str = "diff.comment.published";
pub const EVENT_DIFF_COMMENT_REPLIED: &str = "diff.comment.replied";
pub const EVENT_DIFF_COMMENT_DISPATCHED: &str = "diff.comment.dispatched";
pub const EVENT_DIFF_COMMENT_ADDRESSED: &str = "diff.comment.addressed";
pub const EVENT_DIFF_COMMENT_RESOLVED: &str = "diff.comment.resolved";
pub const EVENT_DIFF_COMMENT_REOPENED: &str = "diff.comment.reopened";
pub const EVENT_DIFF_TOUR_READY: &str = "diff.tour.ready";
pub const EVENT_TASK_CREATED: &str = "task.created";

// `plugins/diff` JSON-RPC methods (`specs/diff-mode.md` §9).
pub const METHOD_DIFF_LIST: &str = "diff/list";
pub const METHOD_DIFF_SNAPSHOT: &str = "diff/snapshot";
pub const METHOD_DIFF_INGEST_SNAPSHOT: &str = "diff/ingest_snapshot";
pub const METHOD_DIFF_CAPTURE: &str = "diff/capture";
pub const METHOD_DIFF_FILE: &str = "diff/file";
pub const METHOD_DIFF_TOUR: &str = "diff/tour";
pub const METHOD_DIFF_PROGRESS: &str = "diff/progress";
pub const METHOD_DIFF_REVIEW: &str = "diff/review";
pub const METHOD_DIFF_REANCHOR: &str = "diff/reanchor";
pub const METHOD_DIFF_INGEST_REVIEW: &str = "diff/ingest_review";
pub const METHOD_DIFF_SUBMIT_REVIEW: &str = "diff/submit_review";
pub const METHOD_DIFF_REPLY: &str = "diff/reply";
pub const METHOD_DIFF_ADDRESSED: &str = "diff/addressed";
pub const METHOD_DIFF_RESOLVE: &str = "diff/resolve";

// `DiffProvider` and `ReviewProvider` contract method names (`specs/diff-mode.md` §4.4).
pub const METHOD_DIFF_PROVIDER_DESCRIBE: &str = "diff_provider/describe";
pub const METHOD_DIFF_PROVIDER_RESOLVE: &str = "diff_provider/resolve";
pub const METHOD_DIFF_PROVIDER_INTERDIFF: &str = "diff_provider/interdiff";
pub const METHOD_DIFF_PROVIDER_FILE_DIFF: &str = "diff_provider/file_diff";
pub const METHOD_DIFF_PROVIDER_CONTEXT: &str = "diff_provider/context";
pub const METHOD_DIFF_PROVIDER_BLAME: &str = "diff_provider/blame";
pub const METHOD_DIFF_PROVIDER_BLOB: &str = "diff_provider/blob";
pub const METHOD_DIFF_PROVIDER_CAPTURE: &str = "diff_provider/snapshot_capture";

pub const METHOD_REVIEW_PROVIDER_DESCRIBE: &str = "review_provider/describe";
pub const METHOD_REVIEW_PROVIDER_LIST_CHANGES: &str = "review_provider/list_changes";
pub const METHOD_REVIEW_PROVIDER_SYNC: &str = "review_provider/sync";
pub const METHOD_REVIEW_PROVIDER_SAVE_DRAFT: &str = "review_provider/save_draft";
pub const METHOD_REVIEW_PROVIDER_PUBLISH: &str = "review_provider/publish";
pub const METHOD_REVIEW_PROVIDER_SET_THREAD_STATE: &str = "review_provider/set_thread_state";
pub const METHOD_REVIEW_PROVIDER_SET_ATTENTION: &str = "review_provider/set_attention";
pub const METHOD_REVIEW_PROVIDER_SET_REVIEWERS: &str = "review_provider/set_reviewers";

// Matching `diff_*` tool names (`specs/diff-mode.md` §9).
pub const TOOL_DIFF_LIST: &str = "diff_list";
pub const TOOL_DIFF_SNAPSHOT: &str = "diff_snapshot";
pub const TOOL_DIFF_INGEST_SNAPSHOT: &str = "diff_ingest_snapshot";
pub const TOOL_DIFF_CAPTURE: &str = "diff_capture";
pub const TOOL_DIFF_FILE: &str = "diff_file";
pub const TOOL_DIFF_TOUR: &str = "diff_tour";
pub const TOOL_DIFF_PROGRESS: &str = "diff_progress";
pub const TOOL_DIFF_REVIEW: &str = "diff_review";
pub const TOOL_DIFF_INGEST_REVIEW: &str = "diff_ingest_review";
pub const TOOL_DIFF_SUBMIT_REVIEW: &str = "diff_submit_review";
pub const TOOL_DIFF_REPLY: &str = "diff_comment_reply";
pub const TOOL_DIFF_ADDRESSED: &str = "diff_mark_addressed";
pub const TOOL_DIFF_RESOLVE: &str = "diff_comment_resolve";

pub const fn default_schema_version() -> u32 {
    DIFF_SCHEMA_VERSION
}

// ---------------------------------------------------------------------------
// Core snapshot & file-diff wire schemas
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChangeState {
    #[default]
    Draft,
    Pending,
    Landed,
    Abandoned,
}

impl ChangeState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Pending => "pending",
            Self::Landed => "landed",
            Self::Abandoned => "abandoned",
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Landed | Self::Abandoned)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileStatus {
    Added,
    #[default]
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileCategory {
    #[default]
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

impl FileCategory {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Test => "test",
            Self::Doc => "doc",
            Self::Config => "config",
            Self::Generated => "generated",
            Self::Lockfile => "lockfile",
            Self::Vendored => "vendored",
            Self::Image => "image",
            Self::Binary => "binary",
        }
    }

    pub const fn is_mechanical_category(self) -> bool {
        matches!(self, Self::Generated | Self::Lockfile | Self::Vendored)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InterdiffKind {
    Exact,
    #[serde(rename = "rebased_3way")]
    Rebased3Way,
    PatchDelta,
    FallbackRaw,
}

impl InterdiffKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::Rebased3Way => "rebased_3way",
            Self::PatchDelta => "patch_delta",
            Self::FallbackRaw => "fallback_raw",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ReviewProviderCaps {
    pub list_changes: bool,
    pub incremental_sync: bool,
    pub background_source: bool,
    pub remote_drafts: bool,
    pub publish_comments: bool,
    pub publish_replies: bool,
    pub quick_ack_done: bool,
    pub remote_resolve: bool,
    pub votes: bool,
    pub labels: bool,
    pub requirements: bool,
    pub attention_set: bool,
    pub manage_reviewers: bool,
    pub analyzer_findings: bool,
    pub suggested_fixes: bool,
    pub checks: bool,
    pub atomic_publish: bool,
    pub multi_line_anchors: bool,
    pub file_anchors: bool,
    pub change_anchors: bool,
    pub external_links: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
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
pub struct InterdiffMeta {
    pub from_rev: String,
    pub to_rev: String,
    pub kind: InterdiffKind,
    #[serde(default)]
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
pub struct ChangeStackEntry {
    pub change_ref: String,
    pub title: String,
    pub rev_id: String,
    #[serde(default)]
    pub ordinal: u32,
    #[serde(default)]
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChangeStack {
    pub entries: Vec<ChangeStackEntry>,
    pub active_idx: usize,
    #[serde(default)]
    pub cumulative: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cumulative_ref: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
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
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_blob: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_blob: Option<String>,
    #[serde(default)]
    pub safe_inline_image: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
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
pub struct ChangeSnapshot {
    #[serde(default = "default_schema_version")]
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
    #[serde(default)]
    pub caps: DiffProviderCaps,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated: Option<TruncationInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKind {
    Context,
    Add,
    Del,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct DiffSpan {
    /// UTF-8 byte offset (inclusive) within `DiffLine.text`.
    pub start: u32,
    /// UTF-8 byte offset (exclusive) within `DiffLine.text`.
    pub end: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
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
pub struct FileDiff {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub change_ref: String,
    pub snapshot_hash: String,
    pub file: FileDiffMeta,
    #[serde(default)]
    pub hunks: Vec<DiffHunk>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<BinaryDiffMeta>,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DiffSide {
    Old,
    New,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ContextLine {
    pub line: u32,
    pub text: String,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ContextLines {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub change_ref: String,
    pub snapshot_hash: String,
    pub path: String,
    pub side: DiffSide,
    pub start: u32,
    pub end: u32,
    #[serde(default)]
    pub total_lines: u32,
    #[serde(default)]
    pub lines: Vec<ContextLine>,
    #[serde(default)]
    pub has_more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BlameSpan {
    pub start: u32,
    pub end: u32,
    pub commit: String,
    pub author: String,
    pub author_time_ms: i64,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BlobRef {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub path: String,
    pub side: DiffSide,
    pub mime_type: String,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_ref: Option<String>,
    #[serde(default)]
    pub safe_inline_image: bool,
    #[serde(default)]
    pub is_binary: bool,
    #[serde(default)]
    pub oversized: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_base64: Option<String>,
}

// ---------------------------------------------------------------------------
// `DiffProvider` and `ReviewProvider` contract wire types (§4.3–§4.4)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffProviderDescribe {
    pub id: String,
    pub schemes: Vec<String>,
    pub display_name: String,
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub caps: DiffProviderCaps,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewProviderDescribe {
    pub id: String,
    pub schemes: Vec<String>,
    pub display_name: String,
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub caps: ReviewProviderCaps,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffProviderResolveReq {
    pub change_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffProviderInterdiffReq {
    pub change_ref: String,
    pub from_rev: String,
    pub to_rev: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffProviderFileDiffReq {
    pub change_ref: String,
    pub snapshot_hash: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_whitespace: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffProviderContextReq {
    pub change_ref: String,
    pub snapshot_hash: String,
    pub path: String,
    pub side: DiffSide,
    pub start: u32,
    pub end: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffProviderBlameReq {
    pub change_ref: String,
    pub snapshot_hash: String,
    pub path: String,
    pub side: DiffSide,
    pub start: u32,
    pub end: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffProviderBlobReq {
    pub change_ref: String,
    pub snapshot_hash: String,
    pub path: String,
    pub side: DiffSide,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffProviderCaptureReq {
    pub change_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_untracked: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ParticipantRole {
    Author,
    Reviewer,
    RequiredReviewer,
    Cc,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    #[default]
    Pending,
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RequirementKind {
    Approval,
    Ownership,
    StyleSignOff,
    Checks,
    UnresolvedThreads,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RequirementState {
    Satisfied,
    Pending,
    Blocked,
    NotApplicable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CheckState {
    Queued,
    Running,
    Passed,
    Warning,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthorKind {
    #[default]
    Human,
    Agent,
    Analyzer,
    Ci,
}

impl AuthorKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Agent => "agent",
            Self::Analyzer => "analyzer",
            Self::Ci => "ci",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ViewerRelation {
    Authored,
    Incoming,
    Cc,
    #[default]
    Linked,
}

impl ViewerRelation {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Authored => "authored",
            Self::Incoming => "incoming",
            Self::Cc => "cc",
            Self::Linked => "linked",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStatus {
    #[default]
    Open,
    Approved,
    ChangesRequested,
    Closed,
}

impl ReviewStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Approved => "approved",
            Self::ChangesRequested => "changes_requested",
            Self::Closed => "closed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewLabel {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default)]
    pub approved: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewParticipant {
    pub id: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<String>,
    pub kind: AuthorKind,
    pub role: ParticipantRole,
    #[serde(default)]
    pub verdict: ReviewVerdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict_rev: Option<String>,
    #[serde(default)]
    pub in_attention: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention_reason: Option<String>,
    #[serde(default)]
    pub labels: Vec<ReviewLabel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewRequirement {
    pub id: String,
    pub label: String,
    pub kind: RequirementKind,
    pub state: RequirementState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CheckRun {
    pub id: String,
    pub name: String,
    pub state: CheckState,
    #[serde(default)]
    pub rev_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default)]
    pub findings: u32,
    #[serde(default)]
    pub stale_snapshot: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttentionEntry {
    pub participant_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_ms: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewState {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub change_ref: String,
    pub provider: String,
    pub state: ChangeState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<ReviewStatus>,
    #[serde(default)]
    pub viewer_relation: ViewerRelation,
    pub latest_rev: String,
    #[serde(default)]
    pub participants: Vec<ReviewParticipant>,
    #[serde(default)]
    pub requirements: Vec<ReviewRequirement>,
    #[serde(default)]
    pub checks: Vec<CheckRun>,
    #[serde(default)]
    pub attention_set: Vec<AttentionEntry>,
    #[serde(default)]
    pub unresolved_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_url: Option<String>,
    #[serde(default)]
    pub caps: ReviewProviderCaps,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_meta: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChangeListItem {
    pub change_ref: String,
    pub change_key: String,
    pub provider: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    pub state: ChangeState,
    #[serde(default)]
    pub mutable: bool,
    #[serde(default)]
    pub viewer_relation: ViewerRelation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub buckets: Vec<String>,
    #[serde(default)]
    pub in_attention: bool,
    #[serde(default)]
    pub unresolved_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_status: Option<ReviewStatus>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<SnapshotStats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_url: Option<String>,
    #[serde(default)]
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChangeListPage {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default)]
    pub items: Vec<ChangeListItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub has_more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RateLimitInfo {
    #[serde(default)]
    pub limited: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ReviewProviderListReq {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relation: Option<ViewerRelation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<ChangeState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attention_only: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewProviderSyncReq {
    pub change_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DraftOp {
    Upsert,
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewProviderSaveDraftReq {
    pub change_ref: String,
    pub client_op_id: String,
    pub op: DraftOp,
    pub draft: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DraftReceipt {
    pub local_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_id: Option<String>,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThreadStateAction {
    Resolve,
    Reopen,
    Ack,
    Done,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct AttentionDelta {
    pub add: Vec<String>,
    pub remove: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OutboundCommentItem {
    pub local_id: String,
    pub anchor: OutboundAnchor,
    pub body: String,
    pub kind: CommentKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OutboundReplyItem {
    pub local_id: String,
    pub external_thread_id: String,
    pub body: String,
    #[serde(default)]
    pub resolve: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OutboundThreadOp {
    pub external_thread_id: String,
    pub action: ThreadStateAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewProviderPublishReq {
    pub change_ref: String,
    pub client_op_id: String,
    pub expected_rev: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default)]
    pub comments: Vec<OutboundCommentItem>,
    #[serde(default)]
    pub replies: Vec<OutboundReplyItem>,
    #[serde(default)]
    pub thread_ops: Vec<OutboundThreadOp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<ReviewVerdict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention_delta: Option<AttentionDelta>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PublishItemReceipt {
    pub local_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_thread_id: Option<String>,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PublishReceipt {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub change_ref: String,
    pub published_rev: String,
    #[serde(default)]
    pub items: Vec<PublishItemReceipt>,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewProviderThreadStateReq {
    pub change_ref: String,
    pub client_op_id: String,
    pub external_thread_id: String,
    pub action: ThreadStateAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadStateReceipt {
    pub external_thread_id: String,
    pub resolved: bool,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewProviderAttentionReq {
    pub change_ref: String,
    pub client_op_id: String,
    #[serde(default)]
    pub add: Vec<String>,
    #[serde(default)]
    pub remove: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttentionReceipt {
    #[serde(default)]
    pub attention_set: Vec<AttentionEntry>,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewProviderRosterReq {
    pub change_ref: String,
    pub client_op_id: String,
    #[serde(default)]
    pub add_reviewers: Vec<String>,
    #[serde(default)]
    pub remove_reviewers: Vec<String>,
    #[serde(default)]
    pub add_cc: Vec<String>,
    #[serde(default)]
    pub remove_cc: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RosterReceipt {
    #[serde(default)]
    pub participants: Vec<ReviewParticipant>,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

// ---------------------------------------------------------------------------
// Conceptual `ChangeTour` & 1:1 coverage schemas (§6.2–§6.4)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SliceRole {
    Contract,
    Core,
    Wiring,
    Config,
    Ui,
    DataMigration,
    Test,
    Docs,
    Mechanical,
    Generated,
    Remaining,
}

impl SliceRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Contract => "contract",
            Self::Core => "core",
            Self::Wiring => "wiring",
            Self::Config => "config",
            Self::Ui => "ui",
            Self::DataMigration => "data_migration",
            Self::Test => "test",
            Self::Docs => "docs",
            Self::Mechanical => "mechanical",
            Self::Generated => "generated",
            Self::Remaining => "remaining",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CalloutKind {
    Invariant,
    Risk,
    BehaviorChange,
    EdgeCase,
    Compatibility,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TourSource {
    #[default]
    Deterministic,
    Synthesized,
    Hybrid,
}

impl TourSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Deterministic => "deterministic",
            Self::Synthesized => "synthesized",
            Self::Hybrid => "hybrid",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SliceFreshness {
    #[default]
    Current,
    CarriedOver,
    Stale,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
pub struct LineSpan {
    pub side: DiffSide,
    pub start: u32,
    pub end: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
pub struct HunkSpanRef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hunk_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_span: Option<LineSpan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TourCallout {
    pub kind: CalloutKind,
    pub text: String,
    pub hunk_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_span: Option<LineSpan>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SymbolLink {
    pub label: String,
    pub from_hunk: String,
    pub to_hunk: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct CoverageReceipt {
    pub total_hunks: u32,
    pub covered_hunks: u32,
    pub remaining_hunks: u32,
    pub generated_hunks: u32,
    pub total_file_only: u32,
    pub covered_file_only: u32,
    pub remaining_file_only: u32,
    pub generated_file_only: u32,
    pub total_changed_lines: u32,
    pub covered_changed_lines: u32,
    pub repaired_duplicates: u32,
    pub dropped_unknown_refs: u32,
    pub verified: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TourSlice {
    pub slice_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes_slice_id: Option<String>,
    pub title: String,
    pub role: SliceRole,
    pub rationale: String,
    #[serde(default)]
    pub hunk_refs: Vec<String>,
    #[serde(default)]
    pub file_only_refs: Vec<String>,
    #[serde(default)]
    pub secondary_refs: Vec<HunkSpanRef>,
    #[serde(default)]
    pub callouts: Vec<TourCallout>,
    #[serde(default)]
    pub symbol_links: Vec<SymbolLink>,
    #[serde(default)]
    pub depends_on_slices: Vec<String>,
    #[serde(default)]
    pub freshness: SliceFreshness,
    /// `true` when the slice should default to expanded (`Remaining (unclassified)` is always
    /// expanded; `Mechanical / generated` defaults to collapsed unless orphan).
    #[serde(default = "default_true")]
    pub default_expanded: bool,
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChangeTour {
    pub tour_id: String,
    pub change_key: String,
    pub snapshot_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_snapshot_hash: Option<String>,
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub source: TourSource,
    pub ordering: String,
    pub overview: String,
    #[serde(default)]
    pub slices: Vec<TourSlice>,
    pub coverage: CoverageReceipt,
}

// ---------------------------------------------------------------------------
// Comments, 7-kind anchors, pure re-anchoring & review sync (§7)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CommentKind {
    #[default]
    Action,
    Question,
    Note,
    Finding,
}

impl CommentKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Action => "action",
            Self::Question => "question",
            Self::Note => "note",
            Self::Finding => "finding",
        }
    }

    pub const fn from_tag_suffix(raw: &str) -> Option<Self> {
        if const_str_eq(raw, "action") {
            Some(Self::Action)
        } else if const_str_eq(raw, "question") {
            Some(Self::Question)
        } else if const_str_eq(raw, "note") {
            Some(Self::Note)
        } else if const_str_eq(raw, "finding") {
            Some(Self::Finding)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CommentStatus {
    #[default]
    Open,
    InProgress,
    Addressed,
    Resolved,
}

impl CommentStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::InProgress => "in_progress",
            Self::Addressed => "addressed",
            Self::Resolved => "resolved",
        }
    }

    pub const fn from_tag_suffix(raw: &str) -> Option<Self> {
        if const_str_eq(raw, "open") {
            Some(Self::Open)
        } else if const_str_eq(raw, "in_progress") {
            Some(Self::InProgress)
        } else if const_str_eq(raw, "addressed") {
            Some(Self::Addressed)
        } else if const_str_eq(raw, "resolved") {
            Some(Self::Resolved)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PublishState {
    LocalDraft,
    #[default]
    LocalOnly,
    RemoteDraft,
    Published,
    PublishFailed,
}

impl PublishState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LocalDraft => "local_draft",
            Self::LocalOnly => "local_only",
            Self::RemoteDraft => "remote_draft",
            Self::Published => "published",
            Self::PublishFailed => "publish_failed",
        }
    }

    pub const fn from_tag_suffix(raw: &str) -> Option<Self> {
        if const_str_eq(raw, "local_draft") {
            Some(Self::LocalDraft)
        } else if const_str_eq(raw, "local_only") {
            Some(Self::LocalOnly)
        } else if const_str_eq(raw, "remote_draft") {
            Some(Self::RemoteDraft)
        } else if const_str_eq(raw, "published") {
            Some(Self::Published)
        } else if const_str_eq(raw, "publish_failed") {
            Some(Self::PublishFailed)
        } else {
            None
        }
    }
}

const fn const_str_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut i = 0;
    while i < ab.len() {
        if ab[i] != bb[i] {
            return false;
        }
        i += 1;
    }
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FindingSeverity {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AnchorSpan {
    pub path: String,
    pub side: DiffSide,
    pub start_line: u32,
    pub end_line: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hunk_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote_sha256: Option<String>,
}

fn normalize_tagged_enum_schema(schema: &mut schemars::Schema) {
    fn rewrite(val: &mut Value) {
        let Some(obj) = val.as_object_mut() else { return };
        if let Some(Value::String(tag)) = obj.remove("const") {
            obj.entry("type").or_insert_with(|| Value::String("string".into()));
            obj.insert("enum".into(), serde_json::json!([tag]));
        }
        if let Some(variants) = obj.remove("oneOf") {
            obj.entry("anyOf").or_insert(variants);
        }
        for (key, child) in obj.iter_mut() {
            if matches!(key.as_str(), "default" | "example") {
                continue;
            }
            if key == "properties" {
                if let Value::Object(props) = child {
                    props.values_mut().for_each(rewrite);
                }
                continue;
            }
            match child {
                Value::Object(_) => rewrite(child),
                Value::Array(arr) => arr.iter_mut().for_each(rewrite),
                _ => {}
            }
        }
    }
    if let Some(obj) = schema.as_object_mut() {
        let mut val = Value::Object(std::mem::take(obj));
        rewrite(&mut val);
        if let Value::Object(next) = val {
            *obj = next;
        }
    }
}

/// Seven canonical anchor variants (`specs/diff-mode.md` §7.2).
///
/// Rewrites derived internally-tagged `"const"` discriminators and `"oneOf"` into single-value
/// `"enum"` and `"anyOf"` so every tool schema embedding [`CommentAnchor`] is natively compatible
/// with OpenAPI 3.0 and Gemini tool schemas without drifting from the variant fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[schemars(transform = normalize_tagged_enum_schema)]
pub enum AnchorTarget {
    Line {
        path: String,
        side: DiffSide,
        line: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hunk_id: Option<String>,
    },
    Range {
        path: String,
        side: DiffSide,
        start_line: u32,
        end_line: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hunk_id: Option<String>,
    },
    Hunk {
        path: String,
        hunk_id: String,
    },
    MultiHunk {
        spans: Vec<AnchorSpan>,
    },
    File {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        old_path: Option<String>,
    },
    Slice {
        slice_id: String,
        tour_id: String,
        slice_title: String,
        #[serde(default)]
        member_hunk_ids: Vec<String>,
    },
    Change,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CommentAnchor {
    #[serde(flatten)]
    pub target: AnchorTarget,
    pub rev_id: String,
    pub snapshot_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slice_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_before: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_after: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReanchorStatus {
    Exact,
    Shifted,
    Modified,
    Outdated,
    Detached,
}

impl ReanchorStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::Shifted => "shifted",
            Self::Modified => "modified",
            Self::Outdated => "outdated",
            Self::Detached => "detached",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResolvedSpan {
    pub status: ReanchorStatus,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<DiffSide>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hunk_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResolvedAnchor {
    pub status: ReanchorStatus,
    pub target_snapshot_hash: String,
    pub original_rev_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<DiffSide>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hunk_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slice_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spans: Vec<ResolvedSpan>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub surviving_hunk_ids: Vec<String>,
    #[serde(default)]
    pub renamed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Degraded anchor representation when publishing to an external `ReviewProvider` with restricted
/// anchor capabilities (`specs/diff-mode.md` §7.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OutboundAnchor {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<DiffSide>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
    #[serde(default)]
    pub degraded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_suffix: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CommentAuthor {
    pub id: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<String>,
    pub kind: AuthorKind,
    #[serde(default)]
    pub is_self: bool,
    #[serde(default)]
    pub trusted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SuggestedFixReplacement {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_column: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_column: Option<u32>,
    pub new_content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SuggestedFix {
    pub description: String,
    #[serde(default)]
    pub replacements: Vec<SuggestedFixReplacement>,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FindingMeta {
    pub analyzer: String,
    pub category: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subcategory: Option<String>,
    pub severity: FindingSeverity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_fix: Option<SuggestedFix>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExternalCommentMeta {
    pub provider: String,
    pub external_id: String,
    pub external_thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_resolved: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_column: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_column: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_meta: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResolutionRef {
    pub task_id: String,
    pub change_ref: String,
    pub from_rev: String,
    pub to_rev: String,
    pub to_snapshot_hash: String,
    pub summary: String,
    pub touched_anchor: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewCommentUpsert {
    pub external_id: String,
    pub external_thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_external_id: Option<String>,
    pub anchor: CommentAnchor,
    pub body: String,
    pub kind: CommentKind,
    pub author: CommentAuthor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finding: Option<FindingMeta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_fix: Option<SuggestedFix>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_resolved: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_column: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_column: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_meta: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publish_state: Option<PublishState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<CommentStatus>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewSyncDelta {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub review: ReviewState,
    #[serde(default)]
    pub upserts: Vec<ReviewCommentUpsert>,
    #[serde(default)]
    pub deleted_ids: Vec<String>,
    #[serde(default)]
    pub await_targets: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub await_reason: Option<String>,
    #[serde(default)]
    pub clear_awaits: bool,
    #[serde(default)]
    pub attention_truncated: bool,
    #[serde(default)]
    pub comments_truncated: bool,
    #[serde(default)]
    pub findings_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit: Option<RateLimitInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffCommentView {
    pub id: String,
    pub version: u64,
    pub change_ref: String,
    pub change_key: String,
    pub kind: CommentKind,
    pub status: CommentStatus,
    pub publish_state: PublishState,
    pub is_reply: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    pub anchor: CommentAnchor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_anchor: Option<ResolvedAnchor>,
    pub body: String,
    pub author: CommentAuthor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finding: Option<FindingMeta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_fix: Option<SuggestedFix>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external: Option<ExternalCommentMeta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution_ref: Option<ResolutionRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub propose_resolve: Option<bool>,
    #[serde(default)]
    pub remote_resolved_badge: bool,
    #[serde(default)]
    pub linked_task_ids: Vec<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffReviewView {
    pub id: String,
    pub version: u64,
    pub change_key: String,
    pub status: ReviewStatus,
    pub review: ReviewState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    pub synced_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffProgressView {
    pub id: String,
    pub version: u64,
    pub change_key: String,
    pub principal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_snapshot_hash: Option<String>,
    #[serde(default)]
    pub reviewed_hashes: BTreeSet<String>,
    pub updated_at_ms: i64,
}

// ---------------------------------------------------------------------------
// Configuration & `diff/*` RPC request/response payloads (§9)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiffDefaultTab {
    #[default]
    Auto,
    Tour,
    Files,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct DiffConfig {
    pub default_tab: DiffDefaultTab,
    pub provider_priority: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_root: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jj_bin: Option<String>,
    pub command_timeout_ms: u64,
    pub allow_agent_self_task_spawn: bool,
}

impl Default for DiffConfig {
    fn default() -> Self {
        Self {
            default_tab: DiffDefaultTab::Auto,
            provider_priority: Vec::new(),
            store_id: None,
            repo_root: None,
            jj_bin: None,
            command_timeout_ms: DEFAULT_COMMAND_TIMEOUT_MS,
            allow_agent_self_task_spawn: false,
        }
    }
}

impl DiffConfig {
    pub fn from_value(v: &Value) -> Result<Self, String> {
        let cfg: Self = if v.is_null() {
            Self::default()
        } else {
            serde_json::from_value(v.clone()).map_err(|e| format!("invalid diff config: {e}"))?
        };
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.command_timeout_ms < 100 || self.command_timeout_ms > 300_000 {
            return Err("command_timeout_ms must be in 100..=300000".into());
        }
        if let Some(ref root) = self.repo_root {
            if root.trim().is_empty() || root.starts_with('-') || root.chars().any(char::is_control)
            {
                return Err("invalid repo_root in diff config".into());
            }
        }
        if let Some(ref bin) = self.jj_bin {
            if bin.trim().is_empty() || bin.starts_with('-') || bin.chars().any(char::is_control) {
                return Err("invalid jj_bin in diff config".into());
            }
        }
        for p in &self.provider_priority {
            if p.trim().is_empty() || p.chars().any(|c| c.is_control() || c.is_whitespace()) {
                return Err(format!("invalid provider_priority entry '{p}'"));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiffListScope {
    Incoming,
    Authored,
    Cc,
    Recent,
    #[default]
    All,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct DiffListReq {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<DiffListScope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<ChangeState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attention_only: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffListResp {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub page: ChangeListPage,
    pub providers: Vec<DiffProviderDescribe>,
    #[serde(default)]
    pub review_providers: Vec<ReviewProviderDescribe>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiffSnapshotReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    pub change_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Optional raw unified diff or `format-patch` text when loading an inline `patch:` payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_root: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiffIngestSnapshotReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    pub snapshot: ChangeSnapshot,
    #[serde(default)]
    pub file_diffs: BTreeMap<String, FileDiff>,
    #[serde(default)]
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffIngestSnapshotResp {
    pub node_id: String,
    pub change_key: String,
    pub snapshot_hash: String,
    pub cached_files: usize,
    pub snapshot: ChangeSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiffCaptureReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    pub change_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_untracked: Option<bool>,
    /// Optional unified diff or `format-patch` payload to pin as an immutable `patch:` snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffCaptureResp {
    pub change_ref: String,
    pub change_key: String,
    pub rev: RevisionMeta,
    pub created: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiffFileReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    pub change_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_hash: Option<String>,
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

/// Untrusted candidate tour payload (e.g. from zero-tool model synthesis) passed into
/// `normalize_and_verify_tour` or `diff/tour` for fail-closed 1:1 coverage verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TourDraft {
    #[serde(default)]
    pub source: Option<TourSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordering: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overview: Option<String>,
    #[serde(default)]
    pub slices: Vec<TourSlice>,
    /// Optional generator identifier used to pin `diff_tour` cache entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generator_id: Option<String>,
    /// Optional tool declarations asserted empty (fail-closed zero-tool synthesis check).
    #[serde(default)]
    pub tools_used: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiffTourReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    pub change_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_snapshot_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate: Option<TourDraft>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force_rebuild: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_root: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiffProgressReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    pub change_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_snapshot_hash: Option<String>,
    #[serde(default)]
    pub add_reviewed_hashes: Vec<String>,
    #[serde(default)]
    pub remove_reviewed_hashes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiffReviewReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    pub change_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unresolved_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<CommentKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_kind: Option<AuthorKind>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffReviewResp {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub change_ref: String,
    pub change_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<DiffReviewView>,
    pub comments: Vec<DiffCommentView>,
    pub unresolved_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<DiffProgressView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiffReanchorReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    pub change_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_hash: Option<String>,
    #[serde(default)]
    pub anchors: Vec<CommentAnchor>,
    #[serde(default)]
    pub comment_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffReanchorResp {
    pub change_ref: String,
    pub snapshot_hash: String,
    pub resolved: Vec<ResolvedAnchor>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiffIngestReviewReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    pub delta: ReviewSyncDelta,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffIngestReviewResp {
    pub review_id: String,
    pub change_key: String,
    pub review_status: ReviewStatus,
    pub upserted_ids: Vec<String>,
    pub reopened_ids: Vec<String>,
    pub resolved_ids: Vec<String>,
    pub deleted_ids: Vec<String>,
    pub unresolved_count: u32,
    pub await_targets: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SubmitGrouping {
    #[default]
    Smart,
    SingleTask,
    PerComment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SubmitMode {
    Amend,
    FollowUp,
}

impl SubmitMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Amend => "amend",
            Self::FollowUp => "follow_up",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DraftCommentInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub anchor: CommentAnchor,
    pub body: String,
    #[serde(default)]
    pub kind: CommentKind,
    #[serde(default)]
    pub publish_state: Option<PublishState>,
    #[serde(default)]
    pub spawn_task: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_intent: Option<String>,
    #[serde(default)]
    pub await_targets: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SelectedCommentInput {
    pub comment_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_intent: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiffSubmitReviewReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    pub change_ref: String,
    pub client_op_id: String,
    #[serde(default)]
    pub drafts: Vec<DraftCommentInput>,
    #[serde(default)]
    pub selected_comments: Vec<SelectedCommentInput>,
    #[serde(default)]
    pub grouping: SubmitGrouping,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<SubmitMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewed_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpawnedTaskSummary {
    pub task_id: String,
    pub title: String,
    pub mode: SubmitMode,
    pub comment_ids: Vec<String>,
    pub file_scopes: Vec<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub protected_scope_flagged: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffSubmitReviewResp {
    pub client_op_id: String,
    pub change_ref: String,
    pub change_key: String,
    pub mode: SubmitMode,
    pub created_comment_ids: Vec<String>,
    pub tasks: Vec<SpawnedTaskSummary>,
    pub deduplicated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiffReplyReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    pub comment_id: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publish_state: Option<PublishState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reopen: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub propose_resolve: Option<bool>,
    #[serde(default)]
    pub await_targets: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffReplyResp {
    pub reply: DiffCommentView,
    pub root_status: CommentStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiffAddressedReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    pub comment_id: String,
    pub task_id: String,
    pub from_rev: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_snapshot_hash: Option<String>,
    pub to_rev: String,
    pub to_snapshot_hash: String,
    pub summary: String,
    #[serde(default = "default_true")]
    pub touched_anchor: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub propose_resolve: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_draft_reply: Option<bool>,
    #[serde(default)]
    pub await_targets: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffAddressedResp {
    pub comment: DiffCommentView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged_reply: Option<DiffCommentView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiffResolveReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    pub comment_id: String,
    pub resolved: bool,
    #[serde(default)]
    pub await_targets: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffResolveResp {
    pub comment: DiffCommentView,
}
