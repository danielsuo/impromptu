// packages/diff/ui/diff_types.ts — Canonical schema_version = 1 Diff Mode wire & UI types.
// 100% OSS-pure, zero runtime deps, zero cross-plugin imports (specs/diff-mode.md).

import type {
  DiffViewBlameSpan,
  DiffViewCommentOpenDetail,
  DiffViewContextExpandDetail,
  DiffViewHunk,
  DiffViewLine,
  DiffViewMode,
  DiffViewSelection,
  DiffViewSide,
} from '@imp/components/diff_view';
import type { ImpToast, WorkingToastScope } from '@imp/components/toast';
import { type ImpClient, getDefaultImpClient } from '@imp/core/host/client';
import type { JsonObject, JsonValue } from '@imp/core/idb';
import { effect, untrack } from '@imp/core/reactive';
import {
  type CommitBadge,
  type OutboxActionContext,
  type OutboxActionExecutor,
  type OutboxEntry,
  type PendingStatus,
  type TransportCommitResult,
  collectParkedOpIds,
  resolveCommitBadge,
} from '@imp/core/state';
import type { DiffOutboxStateLike } from './index.js';

export type { CommitBadge, DiffViewBlameSpan, DiffViewLine, DiffViewMode, DiffViewSelection, DiffViewSide, PendingStatus };

export const DIFF_PLUGIN_NAME = 'diff' as const;
export const DIFF_WIDGET_KIND = 'diff.view' as const;
export const IMP_DIFF_PAGE_TAG = 'imp-diff-page' as const;
export const FILE_COLLAPSE_CHANGED_LINES = 1500;
export const FILE_COLLAPSE_BYTES = 256 * 1024;
export const MAX_QUOTE_LINES = 40;
export const MAX_QUOTE_BYTES = 4096;
export const MAX_ANCHOR_CONTEXT_LINES = 3;
export const TREE_VIRTUALIZE_THRESHOLD = 200;
export const DRAFT_SPLIT_BYTES = 48 * 1024;
export const DIFF_LOADING_DELAY_MS = 120;
export const DIFF_PREFETCH_MAX_SLICE_FILES = 8;
export const DIFF_PREFETCH_FRESH_MS = 2_000;
export const DIFF_MAX_L1_SNAPSHOTS = 12;
export const DIFF_MAX_L1_TOURS = 12;
export const DIFF_MAX_L1_FILES = 64;
export const DIFF_MAX_L1_FILE_BYTES = 8 * 1024 * 1024;
export const DIFF_META_SNAP_KEY = 'snap:diff_meta' as const;
export const DIFF_FILES_SNAP_KEY = 'snap:diff_files' as const;

export type ChangeState = 'draft' | 'pending' | 'landed' | 'abandoned';
export type FileStatus = 'added' | 'modified' | 'deleted' | 'renamed' | 'copied' | 'mode_only' | 'conflicted';
export type FileCategory = 'source' | 'test' | 'doc' | 'config' | 'generated' | 'lockfile' | 'vendored' | 'image' | 'binary';
export type InterdiffKind = 'exact' | 'rebased_3way' | 'patch_delta' | 'fallback_raw';
export type DiffTab = 'tour' | 'files';
export type DiffDefaultTab = 'auto' | 'tour' | 'files';
export type DiffPickerScope = 'incoming' | 'authored' | 'cc' | 'recent';
export type DiffWorktreeScope = 'worktree' | 'staged' | 'unstaged';
export type DiffFilterFacet = 'all' | 'unreviewed' | 'unresolved' | 'commented' | 'analyzer' | 'changed' | 'generated';
export type DiffSide = DiffViewSide;
export type ImageCompareMode = 'side' | 'wipe' | 'toggle' | 'overlay';

export interface DiffProviderCaps {
  readonly context?: boolean;
  readonly blame?: boolean;
  readonly interdiff?: boolean;
  readonly rebased_3way?: boolean;
  readonly blobs?: boolean;
  readonly stack?: boolean;
  readonly staged_index?: boolean;
  readonly local_snapshots?: boolean;
  readonly worktrees?: boolean;
  readonly patch_bundles?: boolean;
  readonly ignore_whitespace?: boolean;
  readonly writable_workspace?: boolean;
}

export interface ReviewProviderCaps {
  readonly list_changes?: boolean;
  readonly incremental_sync?: boolean;
  readonly background_source?: boolean;
  readonly remote_drafts?: boolean;
  readonly publish_comments?: boolean;
  readonly publish_replies?: boolean;
  readonly quick_ack_done?: boolean;
  readonly remote_resolve?: boolean;
  readonly votes?: boolean;
  readonly labels?: boolean;
  readonly requirements?: boolean;
  readonly attention_set?: boolean;
  readonly manage_reviewers?: boolean;
  readonly analyzer_findings?: boolean;
  readonly suggested_fixes?: boolean;
  readonly checks?: boolean;
  readonly atomic_publish?: boolean;
  readonly multi_line_anchors?: boolean;
  readonly file_anchors?: boolean;
  readonly change_anchors?: boolean;
  readonly external_links?: boolean;
}

export interface ProviderDescribe<C> {
  readonly id: string;
  readonly schemes: readonly string[];
  readonly display_name: string;
  readonly schema_version?: number;
  readonly caps?: C;
}

export interface RevisionMeta {
  readonly rev_id: string;
  readonly ordinal: number;
  readonly snapshot_hash: string;
  readonly base_rev?: string | null;
  readonly parent_revs?: readonly string[];
  readonly author?: string | null;
  readonly timestamp_ms?: number | null;
  readonly label?: string | null;
}

export interface InterdiffMeta {
  readonly from_rev: string;
  readonly to_rev: string;
  readonly kind: InterdiffKind;
  readonly base_moved?: boolean;
  readonly from_base_rev?: string | null;
  readonly to_base_rev?: string | null;
  readonly from_snapshot_hash?: string | null;
  readonly to_snapshot_hash?: string | null;
  readonly note?: string | null;
  readonly range_diff?: string | null;
}

export interface ChangeStackEntry {
  readonly change_ref: string;
  readonly title: string;
  readonly rev_id: string;
  readonly ordinal?: number;
  readonly state?: ChangeState;
  readonly label?: string | null;
  readonly external_url?: string | null;
  readonly relation?: string | null;
  readonly added?: number;
  readonly deleted?: number;
}

export interface ChangeStack {
  readonly entries: readonly ChangeStackEntry[];
  readonly active_idx: number;
  readonly cumulative?: boolean;
  readonly cumulative_ref?: string | null;
}

export interface SnapshotStats {
  readonly files: number;
  readonly added: number;
  readonly deleted: number;
  readonly generated_lines?: number;
  readonly orphan_dist_only?: boolean;
  readonly hunks?: number;
  readonly file_only?: number;
}

export interface FileDiffMeta {
  readonly path: string;
  readonly old_path?: string | null;
  readonly status: FileStatus;
  readonly category: FileCategory;
  readonly added: number;
  readonly deleted: number;
  readonly hunk_ids: readonly string[];
  readonly file_hash: string;
  readonly size_bytes?: number;
  readonly is_file_only: boolean;
  readonly collapsed_reason?: string | null;
  readonly old_mode?: string | null;
  readonly new_mode?: string | null;
  readonly external_url?: string | null;
}

export interface MediaReceiptRef {
  readonly label: string;
  readonly blob_ref?: string | null;
  readonly mime_type: string;
  readonly path?: string | null;
  readonly role?: string | null;
  readonly width?: number | null;
  readonly height?: number | null;
  readonly size_bytes?: number | null;
  readonly before_blob?: string | null;
  readonly after_blob?: string | null;
  readonly safe_inline_image?: boolean;
}

export interface TruncationInfo {
  readonly reason: string;
  readonly max_files: number;
  readonly max_bytes: number;
  readonly indexed_files: number;
  readonly indexed_bytes: number;
  readonly total_files?: number | null;
  readonly omitted_files?: number | null;
}

export interface ChangeSnapshot {
  readonly schema_version: number;
  readonly change_ref: string;
  readonly change_key: string;
  readonly provider: string;
  readonly title: string;
  readonly description: string;
  readonly state: ChangeState;
  readonly mutable: boolean;
  readonly rev: RevisionMeta;
  readonly revisions: readonly RevisionMeta[];
  readonly interdiff?: InterdiffMeta | null;
  readonly stack?: ChangeStack | null;
  readonly stats: SnapshotStats;
  readonly files: readonly FileDiffMeta[];
  readonly media?: readonly MediaReceiptRef[];
  readonly caps: DiffProviderCaps;
  readonly external_url?: string | null;
  readonly truncated?: TruncationInfo | null;
}

export interface DiffHunk extends DiffViewHunk {
  readonly content_hash: string;
  readonly context_before_hash: string;
  readonly context_after_hash: string;
  readonly changed_lines: number;
  readonly whitespace_only: boolean;
}

export interface BinaryDiffMeta {
  readonly mime_type: string;
  readonly old_size_bytes?: number | null;
  readonly new_size_bytes?: number | null;
  readonly old_sha256?: string | null;
  readonly new_sha256?: string | null;
  readonly old_blob_ref?: string | null;
  readonly new_blob_ref?: string | null;
  readonly safe_inline_image?: boolean;
}

export interface FileDiff {
  readonly schema_version: number;
  readonly change_ref: string;
  readonly snapshot_hash: string;
  readonly file: FileDiffMeta;
  readonly hunks: readonly DiffHunk[];
  readonly next_cursor?: string | null;
  readonly has_more?: boolean;
  readonly language?: string | null;
  readonly binary?: BinaryDiffMeta | null;
  readonly total_old_lines?: number | null;
  readonly total_new_lines?: number | null;
}

export interface ContextLine {
  readonly line: number;
  readonly text: string;
  readonly truncated?: boolean;
  readonly full_bytes?: number | null;
}

export interface ContextLines {
  readonly schema_version: number;
  readonly path: string;
  readonly side: DiffSide;
  readonly start: number;
  readonly end: number;
  readonly total_lines?: number;
  readonly lines: readonly ContextLine[];
  readonly has_more?: boolean;
}

export interface BlobRef {
  readonly schema_version: number;
  readonly path: string;
  readonly side: DiffSide;
  readonly mime_type: string;
  readonly size_bytes: number;
  readonly sha256?: string | null;
  readonly blob_ref?: string | null;
  readonly safe_inline_image?: boolean;
  readonly is_binary?: boolean;
  readonly oversized?: boolean;
  readonly data_base64?: string | null;
}

export type ParticipantRole = 'author' | 'reviewer' | 'required_reviewer' | 'cc';
export type ReviewVerdict = 'pending' | 'approved' | 'changes_requested' | 'commented' | 'dismissed';
export type RequirementKind = 'approval' | 'ownership' | 'style_sign_off' | 'checks' | 'unresolved_threads' | 'custom';
export type RequirementState = 'satisfied' | 'pending' | 'blocked' | 'not_applicable';
export type CheckState = 'queued' | 'running' | 'passed' | 'warning' | 'failed' | 'skipped';
export type AuthorKind = 'human' | 'agent' | 'analyzer' | 'ci';
export type ViewerRelation = 'authored' | 'incoming' | 'cc' | 'linked';
export type ReviewStatus = 'open' | 'approved' | 'changes_requested' | 'closed';

export interface ReviewLabel {
  readonly id: string;
  readonly label: string;
  readonly value?: string | null;
  readonly approved?: boolean;
}

export interface ReviewParticipant {
  readonly id: string;
  readonly display_name: string;
  readonly principal?: string | null;
  readonly kind: AuthorKind;
  readonly role: ParticipantRole;
  readonly verdict?: ReviewVerdict;
  readonly verdict_rev?: string | null;
  readonly in_attention?: boolean;
  readonly attention_reason?: string | null;
  readonly labels?: readonly ReviewLabel[];
}

export interface ReviewRequirement {
  readonly id: string;
  readonly label: string;
  readonly kind: RequirementKind;
  readonly state: RequirementState;
  readonly detail?: string | null;
}

export interface CheckRun {
  readonly id: string;
  readonly name: string;
  readonly state: CheckState;
  readonly rev_id?: string;
  readonly url?: string | null;
  readonly findings?: number;
  readonly stale_snapshot?: boolean;
  readonly detail?: string | null;
}

export interface AttentionEntry {
  readonly participant_id: string;
  readonly reason?: string | null;
  readonly at_ms?: number | null;
}

export interface ReviewState {
  readonly schema_version?: number;
  readonly change_ref: string;
  readonly provider: string;
  readonly state: ChangeState;
  readonly status?: ReviewStatus | null;
  readonly viewer_relation?: ViewerRelation;
  readonly latest_rev: string;
  readonly participants: readonly ReviewParticipant[];
  readonly requirements: readonly ReviewRequirement[];
  readonly checks: readonly CheckRun[];
  readonly attention_set?: readonly AttentionEntry[];
  readonly unresolved_count?: number;
  readonly external_url?: string | null;
  readonly caps: ReviewProviderCaps;
}

export interface DiffDegradedStore {
  readonly storeId: string;
  readonly storeLabel: string;
  readonly status: 'live' | 'syncing' | 'offline' | 'auth_expired' | 'revoked' | 'schema_mismatch';
  readonly error?: string;
}

export interface ChangeListItem {
  readonly change_ref: string;
  readonly change_key: string;
  readonly provider: string;
  readonly title: string;
  readonly author?: string | null;
  readonly state: ChangeState;
  readonly mutable?: boolean;
  readonly viewer_relation?: ViewerRelation;
  readonly latest_rev?: string | null;
  readonly snapshot_hash?: string | null;
  readonly buckets?: readonly string[];
  readonly in_attention?: boolean;
  readonly unresolved_count?: number;
  readonly review_status?: ReviewStatus | null;
  readonly pinned?: boolean;
  readonly stats?: SnapshotStats | null;
  readonly external_url?: string | null;
  readonly updated_at_ms?: number;
  readonly storeId?: string;
  readonly storeLabel?: string;
  readonly isShared?: boolean;
  readonly storeUid?: string;
  readonly cached?: boolean;
}

export interface DiffListResp {
  readonly schema_version: number;
  readonly page: {
    readonly items: readonly ChangeListItem[];
    readonly next_cursor?: string | null;
    readonly has_more?: boolean;
  };
  readonly providers: readonly ProviderDescribe<DiffProviderCaps>[];
  readonly review_providers?: readonly ProviderDescribe<ReviewProviderCaps>[];
  readonly degraded_stores?: readonly DiffDegradedStore[];
}

export type SliceRole = 'contract' | 'core' | 'wiring' | 'config' | 'ui' | 'data_migration' | 'test' | 'docs' | 'mechanical' | 'generated' | 'remaining';
export type CalloutKind = 'invariant' | 'risk' | 'behavior_change' | 'edge_case' | 'compatibility';
export type TourSource = 'deterministic' | 'synthesized' | 'hybrid';
export type SliceFreshness = 'current' | 'carried_over' | 'stale';

export interface LineSpan { readonly side: DiffSide; readonly start: number; readonly end: number; }
export interface HunkSpanRef { readonly hunk_id?: string | null; readonly path?: string | null; readonly line_span?: LineSpan | null; readonly note?: string | null; }
export interface TourCallout { readonly kind: CalloutKind; readonly text: string; readonly hunk_id: string; readonly line_span?: LineSpan | null; }
export interface SymbolLink { readonly label: string; readonly from_hunk: string; readonly to_hunk: string; readonly line?: number | null; }

export interface CoverageReceipt {
  readonly total_hunks: number;
  readonly covered_hunks: number;
  readonly remaining_hunks: number;
  readonly generated_hunks: number;
  readonly total_file_only: number;
  readonly covered_file_only: number;
  readonly remaining_file_only?: number;
  readonly generated_file_only?: number;
  readonly total_changed_lines: number;
  readonly covered_changed_lines: number;
  readonly repaired_duplicates?: number;
  readonly dropped_unknown_refs?: number;
  readonly verified: boolean;
}

export interface TourSlice {
  readonly slice_id: string;
  readonly supersedes_slice_id?: string | null;
  readonly title: string;
  readonly role: SliceRole;
  readonly rationale: string;
  readonly hunk_refs: readonly string[];
  readonly file_only_refs: readonly string[];
  readonly secondary_refs?: readonly HunkSpanRef[];
  readonly callouts?: readonly TourCallout[];
  readonly symbol_links?: readonly SymbolLink[];
  readonly depends_on_slices?: readonly string[];
  readonly freshness?: SliceFreshness;
  readonly default_expanded?: boolean;
}

export interface ChangeTour {
  readonly tour_id: string;
  readonly change_key: string;
  readonly snapshot_hash: string;
  readonly base_snapshot_hash?: string | null;
  readonly schema_version: number;
  readonly source: TourSource;
  readonly ordering: string;
  readonly overview: string;
  readonly slices: readonly TourSlice[];
  readonly coverage: CoverageReceipt;
}

export type CommentKind = 'action' | 'question' | 'note' | 'finding';
export type ComposerCommentKind = 'action' | 'question' | 'note';
export type CommentStatus = 'open' | 'in_progress' | 'addressed' | 'resolved';
export type PublishState = 'local_draft' | 'local_only' | 'remote_draft' | 'published' | 'publish_failed';
export type ComposerPublishState = 'local_only' | 'local_draft';
export type ReanchorStatus = 'exact' | 'shifted' | 'modified' | 'outdated' | 'detached';
export type FindingSeverity = 'info' | 'warning' | 'error';
export type SubmitGrouping = 'smart' | 'single_task' | 'per_comment';
export type SubmitMode = 'amend' | 'follow_up';

export interface AnchorSpan {
  readonly path: string;
  readonly side: DiffSide;
  readonly start_line: number;
  readonly end_line: number;
  readonly hunk_id?: string;
  readonly quote?: string;
  readonly quote_sha256?: string;
}

export interface AnchorBase {
  readonly rev_id: string;
  readonly snapshot_hash: string;
  readonly base_rev?: string;
  readonly slice_id?: string;
  readonly symbol?: string;
  readonly quote?: string;
  readonly quote_sha256?: string;
  readonly context_before?: readonly string[];
  readonly context_after?: readonly string[];
}

export type CommentAnchor = AnchorBase & (
  | { readonly kind: 'line'; readonly path: string; readonly side: DiffSide; readonly line: number; readonly hunk_id?: string }
  | { readonly kind: 'range'; readonly path: string; readonly side: DiffSide; readonly start_line: number; readonly end_line: number; readonly hunk_id?: string }
  | { readonly kind: 'hunk'; readonly path: string; readonly hunk_id: string }
  | { readonly kind: 'multi_hunk'; readonly spans: readonly AnchorSpan[] }
  | { readonly kind: 'file'; readonly path: string; readonly old_path?: string }
  | { readonly kind: 'slice'; readonly slice_id: string; readonly tour_id: string; readonly slice_title: string; readonly member_hunk_ids: readonly string[] }
  | { readonly kind: 'change' }
);

export interface ResolvedAnchor {
  readonly status: ReanchorStatus;
  readonly target_snapshot_hash: string;
  readonly original_rev_id: string;
  readonly path?: string | null;
  readonly side?: DiffSide | null;
  readonly start_line?: number | null;
  readonly end_line?: number | null;
  readonly hunk_id?: string | null;
  readonly slice_id?: string | null;
  readonly surviving_hunk_ids?: readonly string[];
  readonly renamed?: boolean;
  readonly reason?: string | null;
}

export interface CommentAuthor {
  readonly id: string;
  readonly display_name: string;
  readonly principal?: string | null;
  readonly kind: AuthorKind;
  readonly is_self?: boolean;
  readonly trusted?: boolean;
}

export interface SuggestedFixReplacement {
  readonly path?: string | null;
  readonly start_line?: number | null;
  readonly end_line?: number | null;
  readonly new_content: string;
}

export interface SuggestedFix {
  readonly description: string;
  readonly replacements?: readonly SuggestedFixReplacement[];
  readonly truncated?: boolean;
}

export interface FindingMeta {
  readonly analyzer: string;
  readonly category: string;
  readonly subcategory?: string | null;
  readonly severity: FindingSeverity;
  readonly suggested_fix?: SuggestedFix | null;
}

export interface ResolutionRef {
  readonly task_id: string;
  readonly change_ref: string;
  readonly from_rev: string;
  readonly to_rev: string;
  readonly to_snapshot_hash: string;
  readonly summary: string;
  readonly touched_anchor: boolean;
}

export interface DiffCommentView {
  readonly id: string;
  readonly version: number;
  readonly change_ref: string;
  readonly change_key: string;
  readonly kind: CommentKind;
  readonly status: CommentStatus;
  readonly publish_state: PublishState;
  readonly is_reply: boolean;
  readonly parent_id?: string | null;
  readonly anchor: CommentAnchor;
  readonly resolved_anchor?: ResolvedAnchor | null;
  readonly body: string;
  readonly author: CommentAuthor;
  readonly finding?: FindingMeta | null;
  readonly suggested_fix?: SuggestedFix | null;
  readonly external?: { readonly provider: string; readonly external_id: string; readonly external_url?: string | null } | null;
  readonly resolution_ref?: ResolutionRef | null;
  readonly propose_resolve?: boolean | null;
  readonly remote_resolved_badge?: boolean;
  readonly linked_task_ids?: readonly string[];
  readonly created_at_ms: number;
  readonly updated_at_ms: number;
}

export interface DiffReviewView {
  readonly id: string;
  readonly version: number;
  readonly change_key: string;
  readonly status: ReviewStatus;
  readonly review: ReviewState;
  readonly synced_at_ms: number;
  readonly sync_error?: string | null;
}

export interface DiffProgressView {
  readonly id: string;
  readonly version: number;
  readonly change_key: string;
  readonly principal: string;
  readonly last_seen_rev?: string | null;
  readonly last_seen_snapshot_hash?: string | null;
  readonly reviewed_hashes: readonly string[];
  readonly updated_at_ms: number;
}

export interface DiffReviewResp {
  readonly schema_version: number;
  readonly change_ref: string;
  readonly change_key: string;
  readonly review?: DiffReviewView | null;
  readonly comments: readonly DiffCommentView[];
  readonly unresolved_count: number;
  readonly progress?: DiffProgressView | null;
}

export interface SpawnedTaskSummary {
  readonly task_id: string;
  readonly title: string;
  readonly mode: SubmitMode;
  readonly comment_ids: readonly string[];
  readonly file_scopes: readonly string[];
  readonly depends_on?: readonly string[];
  readonly protected_scope_flagged?: boolean;
}

export interface DiffSubmitReviewResp {
  readonly client_op_id: string;
  readonly change_ref: string;
  readonly change_key: string;
  readonly mode: SubmitMode;
  readonly created_comment_ids: readonly string[];
  readonly tasks: readonly SpawnedTaskSummary[];
  readonly deduplicated: boolean;
}

export interface DiffRouteState {
  readonly change: string;
  readonly rev: string;
  readonly base: string;
  readonly tab: '' | DiffTab;
  readonly task: string;
  readonly section: string;
  readonly focus: string;
  readonly scope: string;
  readonly filter: DiffFilterFacet;
  readonly q: string;
  readonly store?: string;
}

export interface DiffDraft {
  readonly id: string;
  readonly anchor: CommentAnchor;
  readonly body: string;
  readonly kind: ComposerCommentKind;
  readonly publish_state: ComposerPublishState;
  readonly user_intent?: string;
}

export interface DiffComposerState {
  readonly key: string;
  readonly anchor: CommentAnchor;
  readonly body: string;
  readonly kind: ComposerCommentKind;
  readonly publish_state: ComposerPublishState;
  readonly editingDraftId?: string;
  readonly label: string;
}

export interface DiffTaskInfo {
  readonly id: string;
  readonly status: string;
  readonly title?: string;
  readonly assignee?: string;
}

export interface DiffThread {
  readonly root: DiffCommentView;
  readonly replies: readonly DiffCommentView[];
}

export interface DiffBlobPair {
  readonly oldUrl?: string;
  readonly newUrl?: string;
  readonly oldMeta?: BlobRef;
  readonly newMeta?: BlobRef;
  readonly loading?: boolean;
  readonly error?: string;
}

export interface DiffCommitBadgeInfo {
  readonly badge: CommitBadge;
  readonly clientOpId: string;
  readonly status: PendingStatus;
  readonly actionKind: string;
  readonly error?: string;
  readonly conflict?: OutboxEntry['conflict'];
  readonly canUndo: boolean;
}

export interface DiffUiState {
  readonly route: DiffRouteState;
  readonly activeTab: DiffTab;
  readonly inWorkbenchShell: boolean;
  readonly viewportWidth: number;
  readonly keyboardOpen: boolean;
  readonly offline: boolean;
  readonly diffViewReady: boolean;
  readonly loading: boolean;
  readonly loadingVisible: boolean;
  readonly error: string | null;
  readonly notice: string | null;
  readonly pickerLoading: boolean;
  readonly pickerLoadingVisible: boolean;
  readonly pickerError: string | null;
  readonly picker: DiffListResp | null;
  readonly pickerScope: DiffPickerScope;
  readonly pickerInput: string;
  readonly snapshot: ChangeSnapshot | null;
  readonly tour: ChangeTour | null;
  readonly pendingTour: ChangeTour | null;
  readonly tourError: string | null;
  readonly review: DiffReviewView | null;
  readonly canSyncReview: boolean;
  readonly syncingReview: boolean;
  readonly comments: readonly DiffCommentView[];
  readonly unresolvedCount: number;
  readonly progress: DiffProgressView | null;
  readonly reviewedHashes: ReadonlySet<string>;
  readonly fileDiffs: ReadonlyMap<string, FileDiff>;
  readonly fileLoading: ReadonlySet<string>;
  readonly fileErrors: ReadonlyMap<string, string>;
  readonly fileBlame: ReadonlyMap<string, readonly DiffViewBlameSpan[]>;
  readonly fileBlobs: ReadonlyMap<string, DiffBlobPair>;
  readonly mediaUrls: ReadonlyMap<string, string>;
  readonly imageModes: ReadonlyMap<string, ImageCompareMode>;
  readonly imageSteps: ReadonlyMap<string, number>;
  readonly imageShowBefore: ReadonlySet<string>;
  readonly expandedFiles: ReadonlyMap<string, boolean>;
  readonly expandedSlices: ReadonlyMap<string, boolean>;
  readonly collapsedDirs: ReadonlySet<string>;
  readonly flatTree: boolean;
  readonly treeScrollTop: number;
  readonly authorFilter: string;
  readonly mode: DiffViewMode;
  readonly wrap: boolean;
  readonly ignoreWhitespace: boolean;
  readonly showBlame: boolean;
  readonly activePath: string;
  readonly activeHunkId: string;
  readonly activeSliceId: string;
  readonly activeCommentId: string;
  readonly activeSelection: { readonly path: string; readonly sel: DiffViewSelection } | null;
  readonly multiHunkSpans: readonly AnchorSpan[];
  readonly outlineCollapsed: boolean;
  readonly outlineOpen: boolean;
  readonly rosterOpen: boolean;
  readonly reviewDrawerOpen: boolean;
  readonly drafts: readonly DiffDraft[];
  readonly selectedComments: ReadonlyMap<string, string>;
  readonly grouping: SubmitGrouping;
  readonly submitMode: SubmitMode;
  readonly submitting: boolean;
  readonly submitError: string | null;
  readonly composer: DiffComposerState | null;
  readonly replyOpenId: string | null;
  readonly replyDrafts: ReadonlyMap<string, string>;
  readonly busyComments: ReadonlySet<string>;
  readonly commentBadges?: ReadonlyMap<string, DiffCommitBadgeInfo>;
  readonly progressBadges?: ReadonlyMap<string, DiffCommitBadgeInfo>;
  readonly outboxEnabled?: boolean;
  readonly tasks: ReadonlyMap<string, DiffTaskInfo>;
  readonly nowMs: number;
}

export interface DiffCallbacks {
  onOpenChange(ref: string, extra?: Record<string, string>): void;
  onPickerScope(scope: DiffPickerScope): void;
  onPickerInput(val: string): void;
  onRefreshPicker(remote: boolean): void;
  onRetry(): void;
  onDismissNotice(): void;
  onSelectTab(tab: DiffTab): void;
  onPivot(opts?: { path?: string; hunkId?: string; side?: DiffSide; line?: number }): void;
  onSelectRev(rev: string): void;
  onSelectBase(base: string): void;
  onSelectStack(changeRef: string): void;
  onSelectScope(scope: DiffWorktreeScope): void;
  onToggleMode(): void;
  onToggleWrap(): void;
  onToggleIgnoreWs(): void;
  onToggleBlame(): void;
  onToggleOutline(): void;
  onSetOutlineOpen(open: boolean): void;
  onSetRosterOpen(open: boolean): void;
  onSetReviewDrawerOpen(open: boolean): void;
  onSyncReview(): void;
  onAcceptPendingTour(): void;
  onFilterChange(filter: DiffFilterFacet): void;
  onQueryChange(q: string): void;
  onAuthorFilter(authorId: string): void;
  onToggleFlatTree(): void;
  onToggleDir(dirKey: string): void;
  onTreeScroll(scrollTop: number): void;
  onSelectFile(path: string): void;
  onToggleFileExpand(path: string, next: boolean): void;
  onLoadMoreFile(path: string): void;
  onToggleFileReviewed(path: string): void;
  onSelectSlice(sliceId: string): void;
  onToggleSliceExpand(sliceId: string, next: boolean): void;
  onToggleSliceReviewed(sliceId: string): void;
  onJumpHunk(hunkId: string, line?: number, side?: DiffSide): void;
  onStepHunk(delta: -1 | 1): void;
  onStepUnit(delta: -1 | 1): void;
  onHunkFocus(path: string, hunkId: string): void;
  onLineSelect(path: string, sel: DiffViewSelection | null): void;
  onContextExpand(path: string, detail: DiffViewContextExpandDetail): void;
  onOpenInlineComment(path: string, detail: DiffViewCommentOpenDetail, sliceId?: string): void;
  onOpenFileComment(path: string): void;
  onOpenSliceComment(sliceId: string): void;
  onOpenChangeComment(): void;
  onComposerPatch(patch: Partial<Pick<DiffComposerState, 'body' | 'kind' | 'publish_state'>>): void;
  onComposerSave(startNow: boolean): void;
  onComposerCancel(): void;
  onEditDraft(id: string): void;
  onRemoveDraft(id: string): void;
  onToggleSelectComment(commentId: string): void;
  onCommentIntent(commentId: string, intent: string): void;
  onSelectAllUnresolved(): void;
  onFixWithTask(commentId: string): void;
  onSetGrouping(g: SubmitGrouping): void;
  onSetSubmitMode(m: SubmitMode): void;
  onSubmitReview(): void;
  onToggleReply(commentId: string | null): void;
  onReplyInput(commentId: string, text: string): void;
  onSubmitReply(commentId: string): void;
  onResolveComment(commentId: string, resolved: boolean): void;
  onViewDelta(fromRev: string, toRev: string, commentId?: string): void;
  onViewAtRev(revId: string, commentId?: string): void;
  onOpenTask(taskId: string): void;
  onOpenAgent(handle: string): void;
  onImageMode(path: string, mode: ImageCompareMode): void;
  onImageStep(path: string, step: number): void;
  onImageToggleSide(path: string): void;
  onLoadBlobs(path: string): void;
  onLoadMedia(blobRef: string): void;
  onCommitKeepMine?(clientOpId: string): void;
  onCommitTakeServer?(clientOpId: string): void;
  onCommitEditRetry?(clientOpId: string): void;
  onCommitCheckUnknown?(clientOpId: string): void;
  onCommitUndo?(clientOpId: string): void;
  onCommitDismiss?(clientOpId: string): void;
}

export const ACTION_DIFF_PROGRESS = 'diff.progress' as const;
export const ACTION_DIFF_REPLY = 'diff.comment.reply' as const;
export const ACTION_DIFF_RESOLVE = 'diff.comment.resolve' as const;
export const ACTION_DIFF_SUBMIT = 'diff.review.submit' as const;
export const DIFF_OUTBOX_KINDS = [ACTION_DIFF_PROGRESS, ACTION_DIFF_REPLY, ACTION_DIFF_RESOLVE, ACTION_DIFF_SUBMIT] as const;

export interface DiffOutboxEvent {
  readonly kind: 'committed' | 'conflict';
  readonly entry: OutboxEntry;
  readonly data?: Record<string, unknown>;
  readonly serverVersion?: number;
  readonly message?: string;
}

type DiffOutboxClient = Pick<ImpClient, 'fetch' | 'json' | 'resolveUrl' | 'fetchBlobObjectUrl' | 'baseUrl'>;
type DiffOutboxListener = (ev: DiffOutboxEvent) => void;
const diffOutboxListeners = new Set<DiffOutboxListener>();

export function subscribeDiffOutboxEvents(fn: DiffOutboxListener, signal?: AbortSignal): () => void {
  if (signal?.aborted) return () => {};
  diffOutboxListeners.add(fn);
  const off = (): void => { diffOutboxListeners.delete(fn); };
  signal?.addEventListener('abort', off, { once: true });
  return off;
}

const emitOutboxEvent = (ev: DiffOutboxEvent): void => {
  for (const fn of [...diffOutboxListeners]) { try { fn(ev); } catch { /* noop */ } }
};

const isRec = (v: unknown): v is Record<string, unknown> => v !== null && typeof v === 'object' && !Array.isArray(v);
const trimStr = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');
const errMsg = (e: unknown): string => (e instanceof Error && e.message ? e.message : String(e));
const isLocalPublish = (v: unknown): v is ComposerPublishState => v === 'local_only' || v === 'local_draft';
const toLocalCommentId = (raw: string, fallback: string): string => {
  const s = raw.trim();
  if (/^dcmt-(?!ext-)[A-Za-z0-9_-]{1,90}$/.test(s)) return s;
  const clean = fallback.replace(/[^A-Za-z0-9_-]/g, '-').slice(0, 84);
  return `dcmt-${clean || 'op'}`;
};
const asStrList = (v: unknown): string[] => Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string' && x.length > 0) : [];
const parseRetryAfterMs = (h: Headers | undefined): number | undefined => {
  const raw = h?.get('retry-after')?.trim();
  if (!raw) return undefined;
  const sec = Number(raw);
  if (Number.isFinite(sec) && sec >= 0) return Math.round(sec * 1000);
  const at = Date.parse(raw);
  return Number.isFinite(at) ? Math.max(0, at - Date.now()) : undefined;
};
const parseConflictVer = (msg: string, data: Record<string, unknown> | null): number | undefined => {
  const rv = data?.['server_version'] ?? data?.['current_version'];
  if (typeof rv === 'number' && Number.isSafeInteger(rv) && rv >= 0) return rv;
  const m = /expected\s+\d+,\s*got\s+(\d+)/i.exec(msg);
  if (m) { const n = Number(m[1]); if (Number.isSafeInteger(n) && n >= 0) return n; }
  return undefined;
};
const withStoreId = (path: string, storeId: string): string =>
  storeId && storeId !== 'default' ? `${path}${path.includes('?') ? '&' : '?'}store_id=${encodeURIComponent(storeId)}` : path;

export function asDiffOutboxState(raw: unknown): DiffOutboxStateLike | null {
  if (!isRec(raw)) return null;
  const ob = raw['outbox'];
  if (typeof raw['enqueue'] !== 'function' || !isRec(ob) || typeof ob['peek'] !== 'function') return null;
  return raw as unknown as DiffOutboxStateLike;
}

/** Executes a single `diff.*` `OutboxAction` against `/api/diff/*` with 2-phase `client_op_id` idempotency. */
export async function executeDiffOutboxAction(
  entry: OutboxEntry,
  ctx: OutboxActionContext,
  explicitClient?: DiffOutboxClient,
): Promise<TransportCommitResult> {
  const kind = entry.action?.kind;
  const p = entry.action?.payload;
  if (!kind || !isRec(p)) return { ok: false, kind: 'validation', message: 'Invalid diff outbox payload', sent: false };
  const client = explicitClient ?? getDefaultImpClient();
  let path = '';
  let body: Record<string, unknown>;
  if (kind === ACTION_DIFF_PROGRESS) {
    const ref = trimStr(p['change_ref']);
    if (!ref) return { ok: false, kind: 'validation', message: 'Missing change_ref', sent: false };
    path = '/api/diff/progress';
    body = {
      change_ref: ref,
      client_op_id: entry.clientOpId,
      ...(trimStr(p['last_seen_rev']) ? { last_seen_rev: trimStr(p['last_seen_rev']) } : {}),
      ...(trimStr(p['last_seen_snapshot_hash']) ? { last_seen_snapshot_hash: trimStr(p['last_seen_snapshot_hash']) } : {}),
      add_reviewed_hashes: asStrList(p['add_reviewed_hashes']),
      remove_reviewed_hashes: asStrList(p['remove_reviewed_hashes']),
      ...(typeof p['expected_version'] === 'number' ? { expected_version: p['expected_version'] } : {}),
    };
  } else if (kind === ACTION_DIFF_REPLY) {
    const cid = trimStr(p['comment_id']), txt = trimStr(p['body']);
    const ps = p['publish_state'] ?? 'local_draft';
    if (!cid || !txt || !isLocalPublish(ps)) {
      return { ok: false, kind: 'validation', message: 'Invalid local diff reply payload', sent: false };
    }
    path = `/api/diff/comments/${encodeURIComponent(cid)}/reply`;
    const rid = trimStr(p['reply_id']);
    body = {
      comment_id: cid,
      body: txt,
      publish_state: ps,
      client_op_id: entry.clientOpId,
      ...(rid ? { reply_id: toLocalCommentId(rid, `r-${entry.clientOpId}`) } : {}),
      ...(typeof p['expected_version'] === 'number' ? { expected_version: p['expected_version'] } : {}),
    };
  } else if (kind === ACTION_DIFF_RESOLVE) {
    const cid = trimStr(p['comment_id']);
    if (!cid || typeof p['resolved'] !== 'boolean') {
      return { ok: false, kind: 'validation', message: 'Invalid diff resolve payload', sent: false };
    }
    path = `/api/diff/comments/${encodeURIComponent(cid)}/resolve`;
    body = {
      comment_id: cid,
      resolved: p['resolved'],
      client_op_id: entry.clientOpId,
      ...(typeof p['expected_version'] === 'number' ? { expected_version: p['expected_version'] } : {}),
    };
  } else if (kind === ACTION_DIFF_SUBMIT) {
    const ref = trimStr(p['change_ref']);
    const rawDrafts = Array.isArray(p['drafts']) ? p['drafts'] : [];
    const rawSel = Array.isArray(p['selected_comments']) ? p['selected_comments'] : [];
    if (!ref || (!rawDrafts.length && !rawSel.length)) {
      return { ok: false, kind: 'validation', message: 'Invalid diff review submit payload', sent: false };
    }
    const wireDrafts: Record<string, unknown>[] = [];
    for (let i = 0; i < rawDrafts.length; i++) {
      const d = rawDrafts[i];
      if (!isRec(d) || !isRec(d['anchor']) || !trimStr(d['body'])) {
        return { ok: false, kind: 'validation', message: 'Invalid draft in review submit', sent: false };
      }
      const ps = d['publish_state'] ?? 'local_only';
      if (!isLocalPublish(ps)) {
        return { ok: false, kind: 'validation', message: 'Review submit is local-only; external publish requires online confirmation', sent: false };
      }
      const dk = d['kind'] === 'question' || d['kind'] === 'note' ? d['kind'] : 'action';
      wireDrafts.push({
        id: toLocalCommentId(trimStr(d['id']), `s-${entry.clientOpId}-${i}`),
        anchor: d['anchor'],
        body: trimStr(d['body']),
        kind: dk,
        publish_state: ps,
        spawn_task: dk === 'action',
        ...(trimStr(d['user_intent']) ? { user_intent: trimStr(d['user_intent']) } : {}),
      });
    }
    path = '/api/diff/reviews';
    body = {
      change_ref: ref,
      client_op_id: entry.clientOpId,
      drafts: wireDrafts,
      selected_comments: rawSel,
      grouping: trimStr(p['grouping']) || 'smart',
      mode: p['mode'] === 'follow_up' ? 'follow_up' : 'amend',
      ...(trimStr(p['reviewed_task_id']) ? { reviewed_task_id: trimStr(p['reviewed_task_id']) } : {}),
    };
  } else {
    return { ok: false, kind: 'validation', message: `Unsupported diff action '${kind}'`, sent: false };
  }
  if (ctx.signal.aborted) return { ok: false, kind: 'network', message: 'Aborted before send', sent: false };
  {
    const gCfg = (globalThis as Record<string, unknown>)['__impDirectStoreConfig'];
    const isStatic = typeof document !== 'undefined' && Boolean(document.querySelector?.('meta[name="imp-static-shell"][content="1"]'));
    const dsCfg = (gCfg || isStatic)
      ? await (await import('./diff_direct_store.js')).resolveDiffDirectStore(client, ctx.signal)
      : null;
    if (dsCfg) {
      const ds = await import('./diff_direct_store.js');
      const capRef = kind === ACTION_DIFF_SUBMIT && p['capture_snapshot'] === true ? trimStr(p['change_ref']) : undefined;
      const out = await ds.executeDiffOutboxDirect(entry, ctx, client, dsCfg, path, body, capRef);
      if (out.ok) emitOutboxEvent({ kind: 'committed', entry, data: out as unknown as Record<string, unknown> });
      else if (out.kind === 'precondition') emitOutboxEvent({ kind: 'conflict', entry, ...(out.serverVersion !== undefined ? { serverVersion: out.serverVersion } : {}), message: out.message });
      return out;
    }
  }
  if (kind === ACTION_DIFF_SUBMIT && p['capture_snapshot'] === true && !ctx.signal.aborted) {
    await client.fetch(withStoreId('/api/diff/snapshot', ctx.storeId), {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ change_ref: trimStr(p['change_ref']), label: 'pre-review' }),
      signal: ctx.signal,
    }).catch(() => null);
  }
  let resp: Response;
  try {
    resp = await client.fetch(withStoreId(path, ctx.storeId), {
      method: 'POST',
      headers: { 'content-type': 'application/json', 'Idempotency-Key': entry.clientOpId },
      body: JSON.stringify(body),
      signal: ctx.signal,
    });
  } catch (e) {
    return { ok: false, kind: 'network', message: errMsg(e), sent: true };
  }
  const raw: unknown = await resp.json().catch(() => null);
  const data = isRec(raw) ? raw : null;
  if (ctx.signal.aborted) return { ok: false, kind: 'network', message: 'Request timed out', sent: true };
  if (resp.status === 202) {
    return { ok: false, kind: 'network', message: trimStr(data?.['error']) || 'Operation pending on server', sent: true };
  }
  if (resp.ok) {
    if (data) emitOutboxEvent({ kind: 'committed', entry, data });
    const rawSeq = data?.['seq'] ?? data?.['head_seq'];
    const headSeq = typeof rawSeq === 'number' && Number.isSafeInteger(rawSeq) ? rawSeq : 0;
    const rawDedup = data?.['deduped'] ?? data?.['deduplicated'];
    return { ok: true, headSeq, clientOpId: entry.clientOpId, ...(typeof rawDedup === 'boolean' ? { deduped: rawDedup } : {}) };
  }
  const message = trimStr(data?.['error']) || `Diff HTTP ${resp.status}`;
  const code = trimStr(data?.['code']) || undefined;
  if (resp.status === 401) return { ok: false, kind: 'auth_required', ...(code ? { code } : {}), message, sent: true };
  if (code === 'E_OP_UNKNOWN') return { ok: false, kind: 'unknown', code, message, sent: true };
  if (code === 'E_IDEMPOTENCY_MISMATCH') return { ok: false, kind: 'idempotency', code, message, sent: true };
  if (resp.status === 409 || code === 'E_CAS_CONFLICT') {
    const serverVersion = parseConflictVer(message, data);
    emitOutboxEvent({ kind: 'conflict', entry, ...(data ? { data } : {}), ...(serverVersion !== undefined ? { serverVersion } : {}), message });
    return { ok: false, kind: 'precondition', code: code || 'E_CAS_CONFLICT', message, sent: true, ...(serverVersion !== undefined ? { serverVersion } : {}) };
  }
  if (resp.status === 403) return { ok: false, kind: 'permission', ...(code ? { code } : {}), message, sent: true };
  if (resp.status === 400 || resp.status === 404 || resp.status === 422) {
    return { ok: false, kind: 'validation', ...(code ? { code } : {}), message, sent: true };
  }
  const retryAfterMs = parseRetryAfterMs(resp.headers);
  if (resp.status === 429 || resp.status === 502 || resp.status === 503 || resp.status === 504) {
    return { ok: false, kind: 'network', ...(code ? { code } : {}), message, sent: true, ...(retryAfterMs !== undefined ? { retryAfterMs } : {}) };
  }
  return { ok: false, kind: 'backend', ...(code ? { code } : {}), message, sent: true };
}

export const runDiffOp = executeDiffOutboxAction;

/** Registers all 4 reversible `diff.*` action executors on the host `@imp/core/state` outbox. */
export function registerDiffOutboxExecutors(opts: {
  readonly state?: DiffOutboxStateLike | null;
  readonly client?: DiffOutboxClient;
  readonly registerActionExecutor?: (kind: string, fn: OutboxActionExecutor, signal?: AbortSignal) => () => void;
  readonly signal?: AbortSignal;
}): () => void {
  const reg = opts.registerActionExecutor ?? opts.state?.registerActionExecutor?.bind(opts.state);
  if (!reg) return () => {};
  const offs = DIFF_OUTBOX_KINDS.map((k) => reg(k, (e, c) => executeDiffOutboxAction(e, c, opts.client), opts.signal));
  return () => { for (const off of offs) off(); };
}

export interface DiffOutboxProjection {
  readonly comments: readonly DiffCommentView[];
  readonly unresolvedCount: number;
  readonly progress: DiffProgressView | null;
  readonly reviewedHashes: Set<string>;
  readonly commentBadges: Map<string, DiffCommitBadgeInfo>;
  readonly progressBadges: Map<string, DiffCommitBadgeInfo>;
  readonly changeEntries: readonly OutboxEntry[];
}

const BADGE_RANK: Readonly<Record<PendingStatus, number>> = { acked: 0, queued: 1, inflight: 2, failed: 3, unknown: 4, conflict: 5 };

function setHigherBadge(map: Map<string, DiffCommitBadgeInfo>, key: string, next: DiffCommitBadgeInfo): void {
  const prev = map.get(key);
  if (!prev || BADGE_RANK[next.status] >= BADGE_RANK[prev.status]) map.set(key, next);
}

const entryMatchesChange = (e: OutboxEntry, changeKey: string, changeRef: string): boolean => {
  const k = e.action?.kind;
  if (k !== ACTION_DIFF_PROGRESS && k !== ACTION_DIFF_REPLY && k !== ACTION_DIFF_RESOLVE && k !== ACTION_DIFF_SUBMIT) return false;
  const p = e.action?.payload;
  if (!isRec(p)) return false;
  const ck = trimStr(p['change_key']), cr = trimStr(p['change_ref']);
  return Boolean((changeKey && ck && ck === changeKey) || (changeRef && cr && cr === changeRef));
};

export function collectDiffCommentDeps(
  entries: readonly OutboxEntry[],
  changeKey: string,
  changeRef: string,
  commentIds: readonly string[],
  excludeCoalesceKey?: string,
): string[] {
  const targets = new Set(commentIds.filter(Boolean));
  if (!targets.size) return [];
  const deps: string[] = [];
  for (const e of entries) {
    if (e.status === 'acked' || !entryMatchesChange(e, changeKey, changeRef)) continue;
    if (excludeCoalesceKey && e.coalesceKey === excludeCoalesceKey && e.status === 'queued' && e.attempts === 0 && !e.needsProbe) continue;
    const k = e.action!.kind, p = e.action!.payload;
    if ((k === ACTION_DIFF_REPLY || k === ACTION_DIFF_RESOLVE) && targets.has(trimStr(p['comment_id']))) {
      deps.push(e.clientOpId);
    } else if (k === ACTION_DIFF_SUBMIT) {
      const ds = Array.isArray(p['drafts']) ? p['drafts'] : [];
      const ss = Array.isArray(p['selected_comments']) ? p['selected_comments'] : [];
      if (ds.some((d) => isRec(d) && targets.has(trimStr(d['id']))) || ss.some((s) => isRec(s) && targets.has(trimStr(s['comment_id'])))) {
        deps.push(e.clientOpId);
      }
    }
  }
  return deps;
}

export function projectDiffOutbox(
  entries: readonly OutboxEntry[],
  changeKey: string,
  changeRef: string,
  opts: {
    readonly offline: boolean;
    readonly viewerName?: string;
    readonly baseComments: readonly DiffCommentView[];
    readonly baseUnresolved: number | null;
    readonly baseProgress: DiffProgressView | null;
    readonly baseReviewed: ReadonlySet<string>;
  },
): DiffOutboxProjection {
  const changeEntries = entries.filter((e) => e.status !== 'acked' && entryMatchesChange(e, changeKey, changeRef));
  const commentBadges = new Map<string, DiffCommitBadgeInfo>();
  const progressBadges = new Map<string, DiffCommitBadgeInfo>();
  const reviewedHashes = new Set(opts.baseReviewed);
  if (!changeEntries.length) {
    const unr = opts.baseUnresolved ?? opts.baseComments.filter((c) => !c.is_reply && c.status !== 'resolved').length;
    return { comments: opts.baseComments, unresolvedCount: unr, progress: opts.baseProgress, reviewedHashes, commentBadges, progressBadges, changeEntries };
  }

  const parked = collectParkedOpIds(entries);
  const byId = new Map<string, DiffCommentView>();
  const order: string[] = [];
  for (const c of opts.baseComments) { byId.set(c.id, c); order.push(c.id); }
  const origStatus = new Map<string, DiffCommentView['status']>(opts.baseComments.filter((c) => !c.is_reply).map((c) => [c.id, c.status]));
  let addedUnr = 0;

  for (const e of changeEntries) {
    const isParked = parked.has(e.clientOpId);
    const badge = resolveCommitBadge(e.status, {
      offline: opts.offline,
      attempts: isParked ? Math.max(1, e.attempts) : e.attempts,
      needsProbe: Boolean(e.needsProbe || isParked),
    });
    if (!badge) continue;
    const info: DiffCommitBadgeInfo = {
      badge, clientOpId: e.clientOpId, status: e.status, actionKind: e.action!.kind,
      ...(e.error?.message ? { error: e.error.message } : {}),
      ...(e.conflict ? { conflict: e.conflict } : {}),
      canUndo: e.status === 'queued' && e.attempts === 0 && !e.needsProbe,
    };
    const k = e.action!.kind, p = e.action!.payload;
    const applyOptimistic = e.status === 'queued' || e.status === 'inflight' || e.status === 'unknown';

    if (k === ACTION_DIFF_PROGRESS) {
      for (const h of asStrList(p['add_reviewed_hashes'])) { if (applyOptimistic) reviewedHashes.add(h); setHigherBadge(progressBadges, h, info); }
      for (const h of asStrList(p['remove_reviewed_hashes'])) { if (applyOptimistic) reviewedHashes.delete(h); setHigherBadge(progressBadges, h, info); }
    } else if (k === ACTION_DIFF_SUBMIT) {
      const authorName = trimStr(p['author_name']) || opts.viewerName || 'You';
      const ds = Array.isArray(p['drafts']) ? p['drafts'] : [];
      for (let i = 0; i < ds.length; i++) {
        const d = ds[i];
        if (!isRec(d) || !isRec(d['anchor'])) continue;
        const cid = toLocalCommentId(trimStr(d['id']), `s-${e.clientOpId}-${i}`);
        const dk: ComposerCommentKind = d['kind'] === 'question' || d['kind'] === 'note' ? d['kind'] : 'action';
        const ps: ComposerPublishState = isLocalPublish(d['publish_state']) ? d['publish_state'] : 'local_only';
        if (!byId.has(cid)) {
          byId.set(cid, {
            id: cid, version: 0, change_ref: changeRef || trimStr(p['change_ref']), change_key: changeKey || trimStr(p['change_key']),
            kind: dk, status: dk === 'action' ? 'in_progress' : 'open', publish_state: ps, is_reply: false,
            anchor: d['anchor'] as unknown as CommentAnchor, body: trimStr(d['body']),
            author: { id: 'self', display_name: authorName, kind: 'human', is_self: true },
            linked_task_ids: [], created_at_ms: e.createdAt, updated_at_ms: e.createdAt,
          });
          order.push(cid);
          addedUnr++;
        }
        setHigherBadge(commentBadges, cid, info);
      }
      for (const s of (Array.isArray(p['selected_comments']) ? p['selected_comments'] : [])) {
        if (!isRec(s)) continue;
        const cid = trimStr(s['comment_id']);
        if (!cid) continue;
        const cur = byId.get(cid);
        if (cur && applyOptimistic && cur.status === 'open') byId.set(cid, { ...cur, status: 'in_progress' });
        setHigherBadge(commentBadges, cid, info);
      }
    } else if (k === ACTION_DIFF_REPLY) {
      const cid = trimStr(p['comment_id']);
      const rid = toLocalCommentId(trimStr(p['reply_id']), `r-${e.clientOpId}`);
      const root = byId.get(cid);
      const ps: ComposerPublishState = isLocalPublish(p['publish_state']) ? p['publish_state'] : 'local_draft';
      const authorName = trimStr(p['author_name']) || opts.viewerName || 'You';
      if (!byId.has(rid)) {
        const anchor = (isRec(p['anchor']) ? p['anchor'] : root?.anchor) as CommentAnchor | undefined;
        if (anchor) {
          byId.set(rid, {
            id: rid, version: 0, change_ref: root?.change_ref ?? changeRef, change_key: root?.change_key ?? changeKey,
            kind: 'note', status: 'open', publish_state: ps, is_reply: true, parent_id: cid,
            anchor, body: trimStr(p['body']),
            author: { id: 'self', display_name: authorName, kind: 'human', is_self: true },
            created_at_ms: e.createdAt, updated_at_ms: e.createdAt,
          });
          order.push(rid);
        }
      }
      setHigherBadge(commentBadges, rid, info);
    } else if (k === ACTION_DIFF_RESOLVE) {
      const cid = trimStr(p['comment_id']);
      const cur = byId.get(cid);
      if (cur && applyOptimistic) byId.set(cid, { ...cur, status: p['resolved'] ? 'resolved' : 'open' });
      if (cid) setHigherBadge(commentBadges, cid, info);
    }
  }

  const comments = order.map((id) => byId.get(id)!);
  let delta = addedUnr;
  for (const [id, before] of origStatus) {
    const after = byId.get(id)?.status ?? before;
    delta += Number(after !== 'resolved') - Number(before !== 'resolved');
  }
  const unresolvedCount = opts.baseUnresolved !== null
    ? Math.max(0, opts.baseUnresolved + delta)
    : comments.filter((c) => !c.is_reply && c.status !== 'resolved').length;
  return { comments, unresolvedCount, progress: opts.baseProgress, reviewedHashes, commentBadges, progressBadges, changeEntries };
}

export async function enqueueDiffProgress(
  state: DiffOutboxStateLike,
  inp: {
    readonly changeKey: string; readonly changeRef: string; readonly revId: string; readonly snapHash: string;
    readonly hashes: readonly string[]; readonly wantReviewed: boolean; readonly label: string;
    readonly baseReviewed: ReadonlySet<string>; readonly expectedVersion?: number;
  },
): Promise<{ readonly cancelled?: boolean; readonly entry?: OutboxEntry }> {
  const ck = `${ACTION_DIFF_PROGRESS}:${inp.changeKey}`;
  const cur = state.outbox?.peek() ?? [];
  const unsent = [...cur].reverse().find(
    (e) => e.coalesceKey === ck && e.action?.kind === ACTION_DIFF_PROGRESS && e.status === 'queued' && e.attempts === 0 && !e.needsProbe,
  );
  const add = new Set<string>(unsent ? asStrList(unsent.action?.payload['add_reviewed_hashes']) : []);
  const rem = new Set<string>(unsent ? asStrList(unsent.action?.payload['remove_reviewed_hashes']) : []);
  for (const h of inp.hashes) {
    if (unsent && inp.wantReviewed === inp.baseReviewed.has(h)) { add.delete(h); rem.delete(h); }
    else if (inp.wantReviewed) { add.add(h); rem.delete(h); }
    else { rem.add(h); add.delete(h); }
  }
  if (unsent && add.size === 0 && rem.size === 0 && state.cancelQueued) {
    const res = await state.cancelQueued(unsent.clientOpId);
    if (res.ok) return { cancelled: true };
  }
  const dependsOn = cur
    .filter((e) => e !== unsent && e.status !== 'acked' && e.action?.kind === ACTION_DIFF_PROGRESS && trimStr(e.action.payload['change_key']) === inp.changeKey)
    .map((e) => e.clientOpId);
  const exp = unsent && typeof unsent.action?.payload['expected_version'] === 'number'
    ? (unsent.action.payload['expected_version'] as number)
    : dependsOn.length ? undefined : inp.expectedVersion;
  const word = inp.wantReviewed ? 'reviewed' : 'unreviewed';
  const entry = await state.enqueue!({
    door: 'two-way', ops: [], coalesceKey: ck, mergePolicy: 'cas',
    ...(dependsOn.length ? { dependsOn } : {}),
    label: `Marked ${inp.label} ${word}`.slice(0, 60),
    action: {
      kind: ACTION_DIFF_PROGRESS,
      payload: {
        change_key: inp.changeKey, change_ref: inp.changeRef,
        last_seen_rev: inp.revId, last_seen_snapshot_hash: inp.snapHash,
        add_reviewed_hashes: [...add], remove_reviewed_hashes: [...rem],
        ...(exp !== undefined ? { expected_version: exp } : {}),
      } as unknown as JsonObject,
    },
  });
  return { entry };
}

export function enqueueDiffReply(
  state: DiffOutboxStateLike,
  inp: {
    readonly changeKey: string; readonly changeRef: string; readonly root: DiffCommentView; readonly replyId: string;
    readonly body: string; readonly publishState: ComposerPublishState; readonly authorName: string; readonly clientOpId?: string;
  },
): Promise<OutboxEntry> {
  const cur = state.outbox?.peek() ?? [];
  const dependsOn = collectDiffCommentDeps(cur, inp.changeKey, inp.changeRef, [inp.root.id]);
  const text = inp.body.trim();
  return state.enqueue!({
    ...(inp.clientOpId ? { clientOpId: inp.clientOpId } : {}),
    door: 'two-way', ops: [], mergePolicy: 'additive',
    ...(dependsOn.length ? { dependsOn } : {}),
    label: `Reply: ${text}`.slice(0, 60),
    action: {
      kind: ACTION_DIFF_REPLY,
      payload: {
        change_key: inp.changeKey, change_ref: inp.changeRef, comment_id: inp.root.id,
        reply_id: toLocalCommentId(inp.replyId, `r-${inp.clientOpId ?? Date.now()}`),
        body: text, publish_state: inp.publishState, anchor: inp.root.anchor as unknown as JsonValue, author_name: inp.authorName,
      } as unknown as JsonObject,
    },
  });
}

export function enqueueDiffResolve(
  state: DiffOutboxStateLike,
  inp: {
    readonly changeKey: string; readonly changeRef: string; readonly commentId: string;
    readonly resolved: boolean; readonly expectedVersion?: number; readonly clientOpId?: string;
  },
): Promise<OutboxEntry> {
  const ck = `${ACTION_DIFF_RESOLVE}:${inp.changeKey}:${inp.commentId}`;
  const cur = state.outbox?.peek() ?? [];
  const dependsOn = collectDiffCommentDeps(cur, inp.changeKey, inp.changeRef, [inp.commentId], ck);
  const exp = dependsOn.length ? undefined : inp.expectedVersion;
  return state.enqueue!({
    ...(inp.clientOpId ? { clientOpId: inp.clientOpId } : {}),
    door: 'two-way', ops: [], coalesceKey: ck, mergePolicy: 'cas',
    ...(dependsOn.length ? { dependsOn } : {}),
    label: `${inp.resolved ? 'Resolve' : 'Reopen'} thread ${inp.commentId.slice(0, 18)}`.slice(0, 60),
    action: {
      kind: ACTION_DIFF_RESOLVE,
      payload: {
        change_key: inp.changeKey, change_ref: inp.changeRef, comment_id: inp.commentId,
        resolved: inp.resolved, ...(exp !== undefined ? { expected_version: exp } : {}),
      } as unknown as JsonObject,
    },
  });
}

export function enqueueDiffSubmit(
  state: DiffOutboxStateLike,
  inp: {
    readonly changeKey: string; readonly changeRef: string; readonly clientOpId: string;
    readonly drafts: readonly DiffDraft[];
    readonly selected: readonly { comment_id: string; expected_version?: number; user_intent?: string }[];
    readonly grouping: SubmitGrouping; readonly mode: SubmitMode;
    readonly reviewedTaskId?: string; readonly captureSnapshot?: boolean; readonly authorName: string;
  },
): Promise<OutboxEntry> {
  const cur = state.outbox?.peek() ?? [];
  const dependsOn = collectDiffCommentDeps(cur, inp.changeKey, inp.changeRef, inp.selected.map((s) => s.comment_id));
  const total = inp.drafts.length + inp.selected.length;
  return state.enqueue!({
    clientOpId: inp.clientOpId, door: 'two-way', ops: [], mergePolicy: 'cas',
    ...(dependsOn.length ? { dependsOn } : {}),
    label: `Submit review (${total} comment${total === 1 ? '' : 's'})`.slice(0, 60),
    action: {
      kind: ACTION_DIFF_SUBMIT,
      payload: {
        change_key: inp.changeKey, change_ref: inp.changeRef,
        drafts: inp.drafts.map((d, i) => ({
          id: toLocalCommentId(d.id, `s-${inp.clientOpId}-${i}`),
          anchor: d.anchor, body: d.body.trim(), kind: d.kind, publish_state: d.publish_state,
          ...(d.user_intent ? { user_intent: d.user_intent } : {}),
        })),
        selected_comments: inp.selected, grouping: inp.grouping, mode: inp.mode,
        ...(inp.reviewedTaskId ? { reviewed_task_id: inp.reviewedTaskId } : {}),
        ...(inp.captureSnapshot ? { capture_snapshot: true } : {}),
        author_name: inp.authorName,
      } as unknown as JsonObject,
    },
  });
}

export function rebaseDiffConflictPayload(
  entry: OutboxEntry,
  serverVersion: number | undefined,
  commentVersions?: ReadonlyMap<string, number>,
  progressVersion?: number,
): JsonObject {
  const p = isRec(entry.action?.payload) ? { ...(entry.action!.payload as Record<string, JsonValue>) } : {};
  const k = entry.action?.kind;
  const sv = typeof serverVersion === 'number' && Number.isFinite(serverVersion) && serverVersion > 0 ? serverVersion : undefined;
  const pv = typeof progressVersion === 'number' && Number.isFinite(progressVersion) && progressVersion > 0 ? progressVersion : undefined;
  const pickVer = (cv?: number): number | undefined => (cv && cv > 0 && sv ? Math.max(cv, sv) : (sv ?? (cv && cv > 0 ? cv : undefined)));
  if (k === ACTION_DIFF_PROGRESS) {
    const v = pv && sv ? Math.max(pv, sv) : (pv ?? sv);
    if (v !== undefined) p['expected_version'] = v;
    else delete p['expected_version'];
  } else if (k === ACTION_DIFF_RESOLVE || k === ACTION_DIFF_REPLY) {
    const cid = trimStr(p['comment_id']);
    const v = pickVer(cid ? commentVersions?.get(cid) : undefined);
    if (v !== undefined) p['expected_version'] = v;
    else delete p['expected_version'];
  } else if (k === ACTION_DIFF_SUBMIT) {
    if (p['mode'] === 'amend' && /follow_up|immutable|landed/i.test(entry.conflict?.reason ?? entry.error?.message ?? '')) {
      p['mode'] = 'follow_up';
    }
    if (Array.isArray(p['selected_comments'])) {
      p['selected_comments'] = (p['selected_comments'] as JsonValue[]).map((item) => {
        if (!isRec(item)) return item;
        const cid = trimStr(item['comment_id']);
        const v = pickVer(cid ? commentVersions?.get(cid) : undefined);
        const next: Record<string, JsonValue> = { ...(item as Record<string, JsonValue>) };
        if (v !== undefined) next['expected_version'] = v;
        else delete next['expected_version'];
        return next;
      });
    }
  }
  return p;
}

export function extractRestoredDiffDrafts(payload: Record<string, unknown>, mkId: () => string): DiffDraft[] {
  const raw = Array.isArray(payload['drafts']) ? payload['drafts'] : [];
  const out: DiffDraft[] = [];
  for (const d of raw) {
    if (!isRec(d) || typeof d['body'] !== 'string' || !isRec(d['anchor'])) continue;
    out.push({
      id: typeof d['id'] === 'string' ? d['id'] : mkId(),
      anchor: d['anchor'] as unknown as CommentAnchor,
      body: d['body'],
      kind: d['kind'] === 'question' || d['kind'] === 'note' ? d['kind'] : 'action',
      publish_state: d['publish_state'] === 'local_draft' ? 'local_draft' : 'local_only',
    });
  }
  return out;
}

export function bindDiffOutboxLifecycle(
  outboxState: DiffOutboxStateLike,
  opts: {
    readonly signal: AbortSignal;
    readonly hasChange: () => boolean;
    readonly getChangeKey: () => string;
    readonly getChangeRef: () => string;
    readonly isOffline: () => boolean;
    readonly getActiveIds: () => ReadonlySet<string>;
    readonly isCommitted: (id: string) => boolean;
    readonly isCancelled: (id: string) => boolean;
    readonly onSyncRev: () => void;
    readonly onSchedule: () => void;
    readonly onReload: () => void;
    readonly onCommitted: (ev: DiffOutboxEvent) => void;
  },
): void {
  if (!outboxState.outbox) return;
  let prevSig = '';
  effect(() => {
    const ob = outboxState.outbox!.value;
    const ph = outboxState.sync?.value?.phase ?? 'live';
    const sig = `${ph}|${ob.map((e) => `${e.clientOpId}:${e.status}:${e.attempts}:${e.needsProbe ? 1 : 0}`).join(',')}`;
    if (sig === prevSig) return;
    prevSig = sig;
    if (opts.signal.aborted || !opts.hasChange()) return;
    untrack(() => {
      const prev = opts.getActiveIds();
      opts.onSyncRev();
      const cur = opts.getActiveIds();
      let retired = false;
      for (const id of prev) if (!cur.has(id) && !opts.isCancelled(id) && !opts.isCommitted(id)) retired = true;
      opts.onSchedule();
      if (retired && !opts.isOffline()) opts.onReload();
    });
  }, { signal: opts.signal });

  subscribeDiffOutboxEvents((ev) => {
    if (opts.signal.aborted || !opts.hasChange()) return;
    const p = ev.entry.action?.payload;
    if (!p) return;
    const ck = trimStr(p['change_key']), cr = trimStr(p['change_ref']);
    const wantCk = opts.getChangeKey(), wantCr = opts.getChangeRef();
    if (!((wantCk && ck === wantCk) || (wantCr && cr === wantCr))) return;
    if (ev.kind === 'committed') opts.onCommitted(ev);
    opts.onSyncRev();
    opts.onSchedule();
    if (!opts.isOffline()) opts.onReload();
  }, opts.signal);
}

export function createDiffCommitCallbacks(
  outboxState: DiffOutboxStateLike | null,
  opts: {
    readonly toasts: WorkingToastScope;
    readonly isOffline: () => boolean;
    readonly getBase: () => { baseComments: readonly DiffCommentView[]; baseProgress: DiffProgressView | null };
    readonly onSyncFlush: () => void;
    readonly onReload: () => void;
    readonly onMarkCancelled: (opId: string) => void;
    readonly onRunUndoRestore: (opId: string) => void;
    readonly onDropUndoRestore: (opId: string) => void;
    readonly onRestoreReply: (cid: string, body: string) => void;
    readonly onRestoreDrafts: (drafts: DiffDraft[]) => void;
    readonly mkDraftId: () => string;
  },
): Pick<DiffCallbacks, 'onCommitKeepMine' | 'onCommitTakeServer' | 'onCommitEditRetry' | 'onCommitCheckUnknown' | 'onCommitUndo' | 'onCommitDismiss'> {
  const onCommitKeepMine = (opId: string): void => {
    const entry = outboxState?.outbox?.peek().find((e) => e.clientOpId === opId);
    if (!entry || !outboxState?.resolveConflict) return;
    const b = opts.getBase();
    const cVers = new Map<string, number>(b.baseComments.map((c) => [c.id, c.version]));
    const payload = rebaseDiffConflictPayload(entry, entry.conflict?.serverVersion, cVers, b.baseProgress?.version);
    void outboxState.resolveConflict(opId, { merged: [], payload }).then(() => opts.onSyncFlush());
  };
  const onCommitTakeServer = (opId: string): void => {
    if (!outboxState?.resolveConflict) return;
    opts.onDropUndoRestore(opId);
    void outboxState.resolveConflict(opId, 'take-server').then(() => {
      opts.onSyncFlush();
      if (!opts.isOffline()) opts.onReload();
    });
  };
  const onCommitEditRetry = (opId: string): void => {
    const entry = outboxState?.outbox?.peek().find((e) => e.clientOpId === opId);
    if (!entry || !outboxState) return;
    const k = entry.action?.kind, p = entry.action?.payload;
    const drop = async (): Promise<void> => {
      if (entry.status === 'conflict' && outboxState.resolveConflict) await outboxState.resolveConflict(opId, 'take-server');
      else if (entry.status === 'queued' && outboxState.cancelQueued) await outboxState.cancelQueued(opId);
      else outboxState.dismissOp?.(opId);
      opts.onDropUndoRestore(opId);
    };
    if (k === ACTION_DIFF_REPLY && p && typeof p['comment_id'] === 'string' && typeof p['body'] === 'string') {
      opts.onRestoreReply(p['comment_id'], p['body']);
      opts.onSyncFlush();
      void drop().then(() => opts.onSyncFlush());
    } else if (k === ACTION_DIFF_SUBMIT && p) {
      const restored = extractRestoredDiffDrafts(p, opts.mkDraftId);
      if (restored.length) opts.onRestoreDrafts(restored);
      opts.onSyncFlush();
      void drop().then(() => opts.onSyncFlush());
    } else {
      onCommitKeepMine(opId);
    }
  };
  return {
    onCommitKeepMine,
    onCommitTakeServer,
    onCommitEditRetry,
    onCommitCheckUnknown: (opId) => { void outboxState?.checkUnknown?.(opId).then(() => opts.onSyncFlush()); },
    onCommitUndo: (opId) => {
      if (!outboxState?.cancelQueued) return;
      void outboxState.cancelQueued(opId).then((res) => {
        if (res.ok) {
          opts.onMarkCancelled(opId);
          opts.onRunUndoRestore(opId);
          opts.onDropUndoRestore(opId);
          opts.onSyncFlush();
          opts.toasts.emit({ title: 'Cancelled pending change', tone: 'neutral', durationMs: 2000 });
        } else {
          opts.toasts.emit({ title: 'Already sending', tone: 'warn', durationMs: 2500 });
        }
      });
    },
    onCommitDismiss: (opId) => {
      opts.onDropUndoRestore(opId);
      outboxState?.dismissOp?.(opId);
      opts.onSyncFlush();
    },
  };
}

export function watchDiffOutboxOp(
  outboxState: DiffOutboxStateLike,
  opId: string,
  opts: {
    readonly signal: AbortSignal;
    readonly toasts: WorkingToastScope;
    readonly wt?: ImpToast | null;
    readonly isOffline: () => boolean;
    readonly isLive: () => boolean;
    readonly isCommitted: (id: string) => boolean;
    readonly isCancelled: (id: string) => boolean;
    readonly onUndo: (id: string) => void;
    readonly pending: string;
    readonly done: string;
    readonly tone?: 'ok' | 'neutral';
    readonly err: string;
  },
): void {
  if (!outboxState.outbox) return;
  const undoFn = (): void => opts.onUndo(opId);
  const startOff = opts.isOffline();
  let activeWt: ImpToast | null = opts.wt !== undefined
    ? (opts.wt ?? (startOff ? opts.toasts.emit({ title: `${opts.done} (queued)`, tone: opts.tone ?? 'neutral', durationMs: 4000, undo: undoFn }) : null))
    : startOff
      ? opts.toasts.emit({ title: `${opts.done} (queued)`, tone: opts.tone ?? 'neutral', durationMs: 4000, undo: undoFn })
      : opts.toasts.open(opts.pending);
  let sawSent = false, parkedNotified = startOff, finished = false;
  let stop: (() => void) | null = null;
  const end = (): void => { finished = true; stop?.(); };
  const take = (): ImpToast | null => { const c = activeWt; activeWt = null; return c; };
  stop = effect(() => {
    const ob = outboxState.outbox!.value;
    const off = outboxState.sync?.value?.phase === 'offline' || opts.isOffline();
    if (finished) return;
    if (!opts.isLive()) { opts.toasts.dismiss(take()); end(); return; }
    const hit = ob.find((e) => e.clientOpId === opId);
    if (hit && (hit.status === 'inflight' || hit.attempts > 0 || hit.needsProbe)) sawSent = true;
    if (hit && (hit.status === 'queued' || hit.status === 'inflight')) {
      const parked = hit.status === 'queued' && (off || collectParkedOpIds(ob).has(opId));
      if (parked && !parkedNotified) {
        parkedNotified = true;
        untrack(() => opts.toasts.settle(take(), {
          title: `${opts.done} (queued)`,
          tone: opts.tone ?? 'neutral',
          durationMs: 4000,
          ...(hit.attempts === 0 && !hit.needsProbe ? { undo: undoFn } : {}),
        }));
      }
      return;
    }
    end();
    untrack(() => {
      if (opts.isCancelled(opId)) { opts.toasts.dismiss(take()); return; }
      if (hit?.status === 'conflict') {
        opts.toasts.settle(take(), { title: 'Needs review', description: hit.conflict?.reason || hit.error?.message || opts.err, tone: 'warn', durationMs: 5000 });
      } else if (hit?.status === 'unknown' || hit?.status === 'failed') {
        opts.toasts.settle(take(), { title: 'Needs review', description: hit.error?.message || opts.err, tone: hit.status === 'failed' ? 'danger' : 'warn', durationMs: 5000 });
      } else if (hit?.status === 'acked' || opts.isCommitted(opId) || (sawSent && !off)) {
        opts.toasts.settle(take(), { title: opts.done, tone: opts.tone ?? 'ok', durationMs: 2500 });
      } else {
        opts.toasts.dismiss(take());
      }
    });
  }, { signal: opts.signal });
  if (finished) stop();
}
