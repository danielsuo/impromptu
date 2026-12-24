// plugins/diff/ui/diff_types.ts — Canonical schema_version = 1 Diff Mode wire & UI types.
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

export type { DiffViewBlameSpan, DiffViewLine, DiffViewMode, DiffViewSelection, DiffViewSide };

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
export const DIFF_PREFETCH_DWELL_MS = 80;
export const DIFF_PREFETCH_MAX_CONCURRENCY = 2;
export const DIFF_PREFETCH_MAX_QUEUE = 16;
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
}
