import type { BadgeTone } from '@imp/components/badge';
import type { IconName } from '@imp/components/icon';
import type { ScrollAlign } from '@imp/core/virtual';

export type TaskStatus =
  | 'todo'
  | 'in_progress'
  | 'in_review'
  | 'approved'
  | 'needs_decision'
  | 'blocked'
  | 'done'
  | 'archived';

export type BlockedKind = 'dependency' | 'external' | 'parked' | 'owner';

export type TaskResolutionBadgeKind = 'superseded' | 'already_shipped' | 'duplicate';

export type TaskTab = 'global' | 'explore' | 'pipeline';

export type TaskDefaultTabSetting = 'global' | 'explore' | 'pipeline';

export type TasksPipelineWindow = '6h' | '24h' | '4d' | '7d';

export type TasksPipelineStageId = 'queued' | 'in_flight' | 'approved' | 'promoting' | 'landed';

export type AttentionReason = 'decision' | 'review' | 'triage' | 'stalled';

export type StallKind = 'retry_capped' | 'conflict_peeled' | 'idle_past_sla';

export type AutoHandlingKind = 'long_running' | 'auto_retrying' | 'auto_rebasing' | 'auto_landing';

export type WorkstreamKind = 'container' | 'thread' | 'chain' | 'standalone';

export type TaskStageFilter = 'queued' | 'in_progress' | 'in_review' | 'merge_train' | 'done' | 'blocked';

export interface TaskSlaThresholds {
  readonly in_progress_ms: number;
  readonly in_review_ms: number;
  readonly approved_ms: number;
  readonly external_ms: number;
  readonly peel_threshold: number;
}

export type StallActorState = 'working' | 'idle' | 'stale' | 'offline';

export interface TaskStallInfo {
  readonly stage?: string | null;
  readonly label?: string | null;
  readonly cause?: string | null;
  readonly count?: number | null;
  readonly limit?: number | null;
  readonly sla_ms?: number | null;
  readonly circuit_open?: boolean;
  readonly conflict_files?: readonly string[];
  readonly actor?: string | null;
  readonly actor_state?: StallActorState | null;
  readonly actor_tool?: string | null;
  readonly actor_last_seen_ms?: number | null;
}

export type TaskStallPrimaryAction = 'retry' | 'unblock' | 'defer' | 'inspect' | 'none';

export interface TaskStallDiagnosis {
  readonly kind: StallKind;
  readonly tone: 'danger' | 'warn' | 'info';
  readonly autoHandlingKind?: AutoHandlingKind;
  readonly badgeLabel: string;
  readonly headline: string;
  readonly causeLabel: 'Why' | 'Prior error' | 'Last error' | null;
  readonly cause: string | null;
  readonly conflicts: string | null;
  readonly actorRole: 'Worker' | 'Reviewer';
  readonly actor: string | null;
  readonly actorState: StallActorState | null;
  readonly actorStatusText: string | null;
  readonly progress: string | null;
  readonly guidance: string;
  readonly primaryAction: TaskStallPrimaryAction;
  readonly canRetry: boolean;
  readonly canUnblock: boolean;
  readonly detail: string | null;
}

export interface TaskAttention {
  readonly reason: AttentionReason;
  readonly ask: string;
  readonly unblocks_count: number;
  readonly since_ms: number;
  readonly stall_kind?: StallKind | null;
  readonly stall?: TaskStallInfo | null;
  readonly inline_actions: readonly string[];
}

export interface TaskAutoHandling {
  readonly kind: AutoHandlingKind;
  readonly label: string;
  readonly summary: string;
  readonly unblocks_count: number;
  readonly since_ms: number;
  readonly stall_kind?: StallKind | null;
  readonly stall?: TaskStallInfo | null;
  readonly inline_actions: readonly string[];
}

export interface NeedsYouCounts {
  readonly total: number;
  readonly decision: number;
  readonly review: number;
  readonly triage: number;
  readonly stalled: number;
}

export interface StageCounts {
  readonly blocked: number;
  readonly in_progress: number;
  readonly in_review: number;
  readonly approved: number;
  readonly todo: number;
  readonly done: number;
}

export interface TaskReviewView {
  readonly reviewers: readonly string[];
  readonly round: number;
  readonly approvals: number;
  readonly required_approvals: number;
}

export interface TaskReviewRecord {
  readonly reviewer: string;
  readonly verdict: string;
  readonly comment?: string | null;
  readonly at: number;
}

export interface TaskDiffStat {
  readonly additions: number;
  readonly deletions: number;
  readonly files?: number | null;
}

export interface TaskChangeView {
  readonly pending_change?: string | null;
  readonly submitted_change?: string | null;
  readonly promoted_rev?: string | null;
  readonly state?: string | null;
  readonly batch_id?: string | null;
  readonly batch_phase?: string | null;
  readonly batch_tier?: string | null;
  readonly peel_count?: number | null;
  readonly conflict_files: readonly string[];
  readonly diff_stat?: TaskDiffStat | null;
  readonly review_url?: string | null;
}

export interface TaskEdgesView {
  readonly parent_id?: string | null;
  readonly child_ids: readonly string[];
  readonly depends_on: readonly string[];
  readonly unblocks: readonly string[];
  readonly derived_from: readonly string[];
  readonly relates_to: readonly string[];
  readonly assigned_to: readonly string[];
  readonly review_by: readonly string[];
  readonly working_on: readonly string[];
}

export interface MergeTrainBatch {
  readonly batch_id: string;
  readonly phase: string;
  readonly tier?: string | null;
  readonly task_ids: readonly string[];
  readonly count: number;
  readonly base_rev?: string | null;
  readonly target_rev?: string | null;
  readonly started_at_ms: number;
}

export interface MergeTrainSummary {
  readonly in_train_count: number;
  readonly unbatched_count: number;
  readonly batches: readonly MergeTrainBatch[];
}

export interface TaskTriageFinding {
  readonly summary: string;
  readonly location?: string | null;
  readonly detail?: string | null;
}

export interface TaskTriageRelatedTask {
  readonly id: string;
  readonly exists: boolean;
  readonly title?: string | null;
  readonly status?: TaskStatus | null;
}

export interface TaskTriageLink {
  readonly label: string;
  readonly view: string;
  readonly params: Readonly<Record<string, string>>;
  readonly plugin?: string | null;
}

export interface TaskTriageContext {
  readonly kind_label?: string | null;
  readonly source_label?: string | null;
  readonly source_description?: string | null;
  readonly automated: boolean;
  readonly blocks_landing?: boolean | null;
  readonly rule_id?: string | null;
  readonly rule_label?: string | null;
  readonly severity?: string | null;
  readonly headline?: string | null;
  readonly summary?: string | null;
  readonly why_it_matters?: string | null;
  readonly recommendation?: string | null;
  readonly caveat?: string | null;
  readonly scope_label?: string | null;
  readonly finding_count?: number | null;
  readonly occurrence?: number | null;
  readonly findings: readonly TaskTriageFinding[];
  readonly detail?: string | null;
  readonly file_scopes: readonly string[];
  readonly related_tasks: readonly TaskTriageRelatedTask[];
  readonly related_links: readonly TaskTriageLink[];
  readonly re_triage_reason?: string | null;
  readonly last_seen_at?: number | null;
  readonly accept_hint?: string | null;
  readonly reject_hint?: string | null;
}

export interface TaskTriageItem {
  readonly id: string;
  readonly title: string;
  readonly ask: string;
  readonly source: string;
  readonly kind: string;
  readonly author?: string | null;
  readonly trusted: boolean;
  readonly priority: number;
  readonly areas: readonly string[];
  readonly url?: string | null;
  readonly action_path?: string | null;
  readonly expected_revision?: string | null;
  readonly updated_at: number;
  readonly context?: TaskTriageContext | null;
}

export interface TaskInboxItem {
  readonly id: string;
  readonly reason: 'decision' | 'review';
  readonly kind: string;
  readonly title: string;
  readonly ask: string;
  readonly why_blocked?: string | null;
  readonly options: readonly string[];
  readonly recommendation?: string | null;
  readonly requester: string;
  readonly since_ms: number;
  readonly one_way: boolean;
}

export type TaskApprovalDecision = 'allow_once' | 'allow_session' | 'deny';

export interface TaskPendingApproval {
  readonly id: string;
  readonly node_version: number;
  readonly status: string;
  readonly agent: string;
  readonly tool: string | null;
  readonly scope: string | null;
  readonly action: string | null;
  readonly target: string | null;
  readonly domain: string | null;
  readonly command: string | null;
  readonly reason: string;
  readonly ttl_secs: number | null;
  readonly task_id: string | null;
  readonly task_title: string | null;
  readonly updated_ms: number;
}

export interface WorkstreamOriginThread {
  readonly id: string;
  readonly channel?: string | null;
  readonly title?: string | null;
}

export interface CriticalBlockerView {
  readonly task_id: string;
  readonly title: string;
  readonly status?: TaskStatus | null;
  readonly attention_reason?: AttentionReason | null;
  readonly unblocks_count: number;
  readonly chain_len: number;
  readonly external: boolean;
  readonly missing: boolean;
}

export interface WorkstreamView {
  readonly id: string;
  readonly kind: WorkstreamKind;
  readonly title: string;
  readonly done_count: number;
  readonly total_count: number;
  readonly leaf_counts: Readonly<Record<string, number>>;
  readonly active_agents: readonly string[];
  readonly critical_blocker: CriticalBlockerView | null;
  readonly areas: readonly string[];
  readonly origin_thread?: WorkstreamOriginThread | null;
  readonly completed: boolean;
  readonly task_ids: readonly string[];
  readonly updated_at: number;
  readonly priority: number;
}

export interface TaskThreadMessage {
  readonly id: string;
  readonly author: string;
  readonly body: string;
  readonly thread_id?: string | null;
  readonly node_id?: string | null;
  readonly waiting_on: readonly TaskWaitingEntry[];
  readonly created_at: number;
}

export type TaskBlockerCategory = 'waiting' | 'dependency' | 'parked' | 'failure' | 'other';

export interface TaskBlocker {
  readonly category: TaskBlockerCategory;
  readonly label: string;
  readonly summary: string;
  readonly stage?: string | null;
  readonly target?: string | null;
  readonly dependency_count?: number;
  readonly circuit_open?: boolean;
  readonly detail?: string | null;
}

export interface TaskDecision {
  readonly id: string;
  readonly kind: string;
  readonly question: string;
  readonly why_blocked?: string | null;
  readonly options: readonly string[];
  readonly recommendation?: string | null;
  readonly decider?: string | null;
  readonly requested_by: string;
  readonly requested_at_ms: number;
  readonly resume_status?: TaskStatus;
  readonly message_id?: string | null;
  readonly inbox_id?: string | null;
}

export interface TaskDecisionCard {
  readonly question: string;
  readonly whyBlocked: string | null;
  readonly options: readonly string[];
  readonly recommendation: string | null;
  readonly recommendedIndex: number;
  readonly decider: string | null;
  readonly structured: boolean;
}

export interface TaskFrontierItem {
  readonly id: string;
  readonly title: string;
  readonly status: TaskStatus;
  readonly active_form?: string | null;
}

export interface TaskRollup {
  readonly direct_counts: Readonly<Record<string, number>>;
  readonly leaf_counts: Readonly<Record<string, number>>;
  readonly leaf_done: number;
  readonly leaf_total: number;
  readonly active_leaves: number;
  readonly live: boolean;
  readonly own_decision: boolean;
  readonly descendant_decisions: number;
  readonly frontier: readonly TaskFrontierItem[];
}

export interface TaskOriginEntry {
  readonly handle: string;
  readonly id: string;
  readonly exists: boolean;
  readonly deleted: boolean;
  readonly title?: string | null;
  readonly text?: string | null;
  readonly author?: string | null;
  readonly channel?: string | null;
  readonly thread_id?: string | null;
  readonly stub?: string | null;
}

export interface TaskPrereqEntry {
  readonly id: string;
  readonly exists: boolean;
  readonly deleted?: boolean;
  readonly title?: string | null;
  readonly status?: TaskStatus | null;
  readonly resolved?: boolean;
  readonly stub?: string | null;
}

export interface TaskWaitingEntry {
  readonly kind: 'human' | 'agent' | 'role' | 'external';
  readonly target: string;
  readonly label?: string;
  readonly since_ms?: number | null;
}

export interface TaskDecisionRecord {
  readonly id: string;
  readonly kind: string;
  readonly question: string;
  readonly why_blocked?: string | null;
  readonly recommendation?: string | null;
  readonly decider?: string | null;
  readonly answer: string;
  readonly resolved_by: string;
  readonly resolved_at_ms: number;
}

export interface TaskRow {
  readonly id: string;
  readonly title: string;
  readonly summary?: string | null;
  readonly description?: string | null;
  readonly status: TaskStatus;
  readonly priority: number;
  readonly owner?: string | null;
  readonly assignee?: string | null;
  readonly dispatched_worker?: string | null;
  readonly dispatched_workers?: readonly string[];
  readonly dispatched_reviewer?: string | null;
  readonly dispatched_reviewers?: readonly string[];
  readonly dispatched_agent?: string | null;
  readonly dispatched_pm?: string | null;
  readonly reviewers?: readonly string[];
  readonly channel?: string | null;
  readonly active_form?: string | null;
  readonly blocked_kind?: BlockedKind | null;
  readonly blocked_reason?: string | null;
  readonly parked_reason?: string | null;
  readonly parked_stage?: string | null;
  readonly circuit_open?: boolean;
  readonly last_promote_error?: string | null;
  readonly last_canary_error?: string | null;
  readonly last_submit_error?: string | null;
  readonly last_dispatch_error?: string | null;
  readonly blocker?: TaskBlocker | null;
  readonly resolution?: string | null;
  readonly superseded_by?: string | null;
  readonly acceptance?: readonly string[];
  readonly steps?: readonly string[];
  readonly file_scopes?: readonly string[];
  readonly is_container: boolean;
  readonly tags: readonly string[];
  readonly version: number;
  readonly updated_at: number;
  readonly created_ms?: number | null;
  readonly active_form_at_ms?: number | null;
  readonly stage_entered_ms?: number | null;
  readonly completed_at_ms?: number | null;
  readonly deferred_until_ms?: number | null;
  readonly last_nudged_at_ms?: number | null;
  readonly origin_message_id?: string | null;
  readonly origin_thread_id?: string | null;
  readonly discussion_thread_id?: string | null;
  readonly activity_thread_id?: string | null;
  readonly thread_id?: string | null;
  readonly parent_id?: string | null;
  readonly parent_title?: string | null;
  readonly children_ids: readonly string[];
  readonly depends_on: readonly string[];
  readonly derived_from: readonly string[];
  readonly origins: readonly TaskOriginEntry[];
  readonly prerequisites: readonly TaskPrereqEntry[];
  readonly rollup?: TaskRollup | null;
  readonly decision?: TaskDecision | null;
  readonly decision_history?: readonly TaskDecisionRecord[];
  readonly waiting_on?: readonly TaskWaitingEntry[];
  readonly descendant_waiting?: readonly TaskWaitingEntry[];
  readonly unblocks_count?: number | null;
  readonly attention_reason?: AttentionReason | null;
  readonly attention?: TaskAttention | null;
  readonly auto_handling?: TaskAutoHandling | null;
  readonly areas?: readonly string[];
  readonly review?: TaskReviewView | null;
  readonly change?: TaskChangeView | null;
  readonly edges?: TaskEdgesView | null;
}

export interface TaskTimelineEvent {
  readonly id: string;
  readonly kind: string;
  readonly actor: string;
  readonly ts: number;
  readonly summary: string;
}

export interface TaskDetailPayload {
  readonly store_id: string;
  readonly task: TaskRow;
  readonly children: readonly TaskRow[];
  readonly ancestors: readonly TaskRow[];
  readonly relates_to: readonly string[];
  readonly related?: readonly TaskPrereqEntry[];
  readonly unblocks?: readonly TaskPrereqEntry[];
  readonly edges?: TaskEdgesView | null;
  readonly review_history?: readonly TaskReviewRecord[];
  readonly thread_id?: string | null;
  readonly discussion_thread_id?: string | null;
  readonly thread_channel?: string | null;
  readonly shared_thread?: boolean;
  readonly thread?: readonly TaskThreadMessage[];
  readonly activity_thread_id?: string | null;
  readonly activity_thread?: readonly TaskThreadMessage[];
  readonly readiness_ready: boolean;
  readonly readiness_unblocks_count: number;
  readonly nudge_enabled?: boolean;
  readonly timeline: readonly TaskTimelineEvent[];
}

export interface TaskProposalMember {
  readonly id: string;
  readonly exists: boolean;
  readonly title?: string | null;
  readonly status?: TaskStatus | null;
}

export interface TaskProposal {
  readonly id: string;
  readonly title: string;
  readonly rule: string;
  readonly score: number | null;
  readonly area: string | null;
  readonly member_ids: readonly string[];
  readonly members: readonly TaskProposalMember[];
  readonly updated_at: number;
  readonly node_version: number;
}

export interface TasksListResponse {
  readonly ok: boolean;
  readonly store_id: string;
  readonly tasks: readonly TaskRow[];
  readonly total: number;
  readonly next_cursor_ts: number | null;
  readonly next_cursor_id: string | null;
  readonly proposals: readonly TaskProposal[];
  readonly triage_items: readonly TaskTriageItem[];
  readonly inbox_items: readonly TaskInboxItem[];
  readonly pending_approvals: readonly TaskPendingApproval[];
  readonly pending_tool_access_count: number;
  readonly merge_train: MergeTrainSummary | null;
  readonly default_defer_ms: number | null;
  readonly nudge_enabled?: boolean;
  readonly workstreams?: readonly WorkstreamView[];
  readonly completed_workstream_count?: number;
  readonly dag_epoch: number;
}

export interface TasksBoardRouteParams {
  readonly tab: TaskTab | '';
  readonly focus: string;
  readonly scope: string;
  readonly status: string;
  readonly filter: string;
  readonly q: string;
  readonly task: string;
  readonly window?: TasksPipelineWindow;
  readonly stage?: TasksPipelineStageId | '';
  readonly section?: string;
  readonly needsTabRedirect?: boolean;
}

export interface ParsedTaskFilterTokens {
  readonly needsYou: boolean;
  readonly reasons: readonly AttentionReason[];
  readonly owner: string;
  readonly role: string;
  readonly completed: boolean;
  readonly batch: string;
  readonly stage: TaskStageFilter | '';
}

export interface TaskFilterInput {
  readonly scope: string;
  readonly status: string;
  readonly q: string;
  readonly filter?: string;
}

export interface TaskFilterState {
  readonly tab: TaskTab;
  readonly scope: string;
  readonly status: string;
  readonly filter: string;
  readonly q: string;
}

export interface ScopeFacetPill {
  readonly id: string;
  readonly label: string;
  readonly count: number;
}

export interface TaskProfileTarget {
  readonly kind: 'agent' | 'human';
  readonly id: string;
}

export interface TaskProfileRoute {
  readonly view: 'agents';
  readonly agent: string;
  readonly human: string;
  readonly focus: '';
}

export interface TaskProfileContext {
  readonly viewerHandle?: string | undefined;
  readonly knownAgents?: ReadonlySet<string> | undefined;
  readonly knownHumans?: ReadonlySet<string> | undefined;
  readonly lookupKind?: ((handle: string) => 'agent' | 'human' | null) | undefined;
}

export interface TaskPrincipalOverlay {
  readonly workingOn?: readonly string[] | undefined;
  readonly assignedTo?: readonly string[] | undefined;
  readonly reviewBy?: readonly string[] | undefined;
  readonly body?: Readonly<Record<string, unknown>> | null | undefined;
}

export interface ResolvedTaskPrincipals {
  readonly primary: string;
  readonly owner: string;
  readonly worker: string;
  readonly reviewer: string;
  readonly assignee: string;
  readonly reviewers: readonly string[];
}

export type TaskMentionSpan =
  | { readonly kind: 'text'; readonly text: string }
  | { readonly kind: 'mention'; readonly handle: string; readonly target: string };

export interface TasksListQueryOptions {
  readonly view?: 'global' | 'explore' | 'needs_you' | 'attention' | 'all' | 'archive';
  readonly focus?: string;
  readonly scope?: string;
  readonly area?: string;
  readonly attentionReason?: string;
  readonly owner?: string;
  readonly role?: string;
  readonly batchId?: string;
  readonly status?: string;
  readonly channel?: string;
  readonly tag?: string;
  readonly q?: string;
  readonly includeCompleted?: boolean;
  readonly includeArchived?: boolean;
  readonly includeProposals?: boolean;
  readonly limit?: number;
  readonly cursorTs?: number | null;
  readonly cursorId?: string | null;
  readonly storeId?: string;
}

export interface TasksBoardDataInput {
  readonly tasks: readonly TaskRow[];
  readonly doneTasks: readonly TaskRow[];
  readonly proposals: readonly TaskProposal[];
  readonly triageItems: readonly TaskTriageItem[];
  readonly inboxItems: readonly TaskInboxItem[];
  readonly pendingApprovals: readonly TaskPendingApproval[];
  readonly workstreams: readonly WorkstreamView[] | undefined;
  readonly completedWorkstreamCount: number | undefined;
  readonly pendingById: ReadonlyMap<string, string>;
}

export interface TasksBoardRevision {
  readonly rev: number;
  readonly sig: string;
  readonly changed: boolean;
  readonly tasksRev: number;
  readonly doneRev: number;
  readonly proposalsRev: number;
  readonly triageRev: number;
  readonly inboxRev: number;
  readonly approvalsRev: number;
  readonly workstreamsRev: number;
  readonly pendingRev: number;
  readonly snapshot: TasksBoardDataInput;
}

export interface AttentionBucketMeta {
  readonly reason: AttentionReason;
  readonly label: string;
  readonly shortLabel: string;
  readonly tone: BadgeTone;
  readonly icon: IconName;
}

export interface NeedsYouTaskEntry {
  readonly kind: 'task';
  readonly key: string;
  readonly reason: AttentionReason;
  readonly task: TaskRow;
  readonly attention: TaskAttention;
  readonly parentId: string | null;
  readonly parentTitle: string | null;
  readonly rootId: string | null;
  readonly rootTitle: string | null;
  readonly unresolvedPrereqs: readonly TaskPrereqEntry[];
  readonly primaryArea: string | null;
  readonly unblocksCount: number;
  readonly priority: number;
  readonly sinceMs: number;
  readonly pendingApprovals?: readonly TaskPendingApproval[];
}

export interface NeedsYouProposalEntry {
  readonly kind: 'proposal';
  readonly key: string;
  readonly reason: 'triage';
  readonly proposal: TaskProposal;
  readonly unblocksCount: 0;
  readonly priority: 2;
  readonly sinceMs: number;
}

export interface NeedsYouTriageEntry {
  readonly kind: 'triage';
  readonly key: string;
  readonly reason: 'triage';
  readonly item: TaskTriageItem;
  readonly unblocksCount: 0;
  readonly priority: number;
  readonly sinceMs: number;
}

export interface NeedsYouInboxEntry {
  readonly kind: 'inbox';
  readonly key: string;
  readonly reason: 'decision' | 'review';
  readonly item: TaskInboxItem;
  readonly approval?: TaskPendingApproval;
  readonly unblocksCount: 0;
  readonly priority: 1;
  readonly sinceMs: number;
}

export type NeedsYouEntry =
  | NeedsYouTaskEntry
  | NeedsYouProposalEntry
  | NeedsYouTriageEntry
  | NeedsYouInboxEntry;

export interface NeedsYouBuckets {
  readonly decision: readonly NeedsYouEntry[];
  readonly review: readonly NeedsYouEntry[];
  readonly triage: readonly NeedsYouEntry[];
  readonly stalled: readonly NeedsYouEntry[];
  readonly total: number;
  readonly taskIds: ReadonlySet<string>;
  readonly counts: NeedsYouCounts;
}

export interface NeedsYouEmptyStrip {
  readonly text: string;
  readonly runningCount: number;
  readonly runningLabel: string;
  readonly trainCount: number;
  readonly trainLabel: string | null;
  readonly trainKind: 'merge_train' | 'approved' | 'none';
}

export interface AutoHandlingEntry {
  readonly key: string;
  readonly task: TaskRow;
  readonly autoHandling: TaskAutoHandling;
  readonly parentTitle: string | null;
  readonly rootId: string | null;
  readonly rootTitle: string | null;
  readonly unresolvedPrereqs: readonly TaskPrereqEntry[];
  readonly primaryArea: string | null;
  readonly unblocksCount: number;
  readonly priority: number;
  readonly sinceMs: number;
}

export interface StageRowItem {
  readonly task: TaskRow;
  readonly attention: TaskAttention | null;
  readonly autoHandling?: TaskAutoHandling | null;
  readonly unblocksCount: number;
  readonly ancestorTrail: readonly { readonly id: string; readonly title: string }[];
  readonly rootId: string | null;
  readonly rootTitle: string | null;
  readonly unresolvedPrereqs: readonly TaskPrereqEntry[];
  readonly primaryArea: string | null;
  readonly stageAgeMs: number;
  readonly batchId: string | null;
  readonly batchPhase: string | null;
  readonly batchTier: string | null;
}

export type GlobalStageId = 'blocked' | 'in_progress' | 'in_review' | 'approved' | 'todo';

export interface StageSection {
  readonly id: GlobalStageId;
  readonly label: string;
  readonly rows: readonly StageRowItem[];
  readonly totalCount: number;
  readonly blockedCount: number;
  readonly inNeedsYouCount: number;
}

export interface ApprovedBatchGroup {
  readonly key: string;
  readonly batchId: string | null;
  readonly label: string;
  readonly phase: string | null;
  readonly tier: string | null;
  readonly rows: readonly StageRowItem[];
  readonly count: number;
  readonly queuedCount: number;
  readonly isFallback: boolean;
}

export type DoneBucketId = 'last_30m' | 'last_24h' | 'earlier_week' | 'older';

export interface DoneGroup {
  readonly bucket: DoneBucketId;
  readonly label: string;
  readonly items: readonly StageRowItem[];
}

export interface GlobalViewProjection {
  readonly needsYou: NeedsYouBuckets;
  readonly allNeedsYou: NeedsYouBuckets;
  readonly showNeedsYou: boolean;
  readonly emptyStrip: NeedsYouEmptyStrip;
  readonly autoHandling: readonly AutoHandlingEntry[];
  readonly blocked: StageSection;
  readonly inProgress: StageSection;
  readonly inReview: StageSection;
  readonly approved: StageSection;
  readonly approvedBatches: readonly ApprovedBatchGroup[];
  readonly todo: StageSection;
  readonly todoReadyCount: number;
  readonly todoWaitingCount: number;
  readonly doneGroups: readonly DoneGroup[];
  readonly doneLoadedCount: number;
  readonly doneTotalCount: number;
  readonly done30mCount: number;
  readonly done24hCount: number;
  readonly archivedRows: readonly StageRowItem[];
  readonly explicitStageOrStatus: boolean;
  readonly activeBatchFocus: string;
  readonly hasAnyMatch: boolean;
  readonly hasFilter: boolean;
}

export interface ExploreFacets {
  readonly areas: readonly ScopeFacetPill[];
  readonly reasons: readonly ScopeFacetPill[];
  readonly owners: readonly ScopeFacetPill[];
}

export interface ExploreViewProjection {
  readonly workstreams: readonly WorkstreamView[];
  readonly completedCount: number;
  readonly includeCompleted: boolean;
  readonly matchedTaskIds: ReadonlySet<string>;
  readonly hasTaskFilter: boolean;
  readonly focusedWorkstreamId: string | null;
  readonly focusedTaskId: string | null;
  readonly missingFocus: string | null;
  readonly wsByTaskId: ReadonlyMap<string, WorkstreamView>;
  readonly byId: ReadonlyMap<string, TaskRow>;
  readonly attentions: ReadonlyMap<string, TaskAttention>;
  readonly facets: ExploreFacets;
}

export interface DagExternalStub {
  readonly id: string;
  readonly title: string;
  readonly status: TaskStatus | null;
  readonly missing: boolean;
  readonly deleted: boolean;
  readonly stub: string | null;
  readonly peerWorkstreamId: string | null;
  readonly peerWorkstreamTitle: string | null;
  readonly direction: 'in' | 'out';
}

export interface DagNode {
  readonly task: TaskRow;
  readonly depth: number;
  readonly attention: TaskAttention | null;
  readonly glyph: string;
  readonly tone: BadgeTone;
  readonly matched: boolean;
  readonly dimmed: boolean;
  readonly onMatchedChain: boolean;
  readonly onCriticalPath: boolean;
  readonly isCriticalBlocker: boolean;
  readonly upstreamIds: readonly string[];
  readonly downstreamIds: readonly string[];
  readonly externalDeps: readonly DagExternalStub[];
}

export interface DagWave {
  readonly index: number;
  readonly label: string;
  readonly nodes: readonly DagNode[];
}

export interface DagComponent {
  readonly key: string;
  readonly isLinear: boolean;
  readonly hasEdges: boolean;
  readonly waves: readonly DagWave[];
}

export interface WorkstreamDag {
  readonly components: readonly DagComponent[];
  readonly waves: readonly DagWave[];
  readonly externalStubs: readonly DagExternalStub[];
  readonly relatesTo: readonly { readonly id: string; readonly title: string }[];
  readonly originLinks: readonly TaskOriginEntry[];
  readonly totalNodes: number;
}

export interface TaskFilterShortcut {
  readonly id: string;
  readonly label: string;
  readonly icon?: IconName;
  readonly active: boolean;
  readonly count?: number;
}

export type TasksVirtualGap = 'sm' | 'md' | 'lg';

export interface TasksVirtualSectionSpec<T = unknown> {
  readonly id: string;
  readonly items: readonly T[];
  readonly keyFor: (item: T, index: number) => string;
  readonly render: (item: T, index: number) => HTMLElement;
  readonly estimateSize: number;
  readonly gap?: TasksVirtualGap;
  readonly overscan?: number;
  readonly parentSectionId?: string;
  readonly parentItemKey?: string;
}

export interface TasksVirtualAnchor {
  readonly sectionId: string;
  readonly key: string;
  readonly relTop: number;
}

export interface TasksVirtualCommitOptions {
  readonly sameView: boolean;
  readonly prevScroll: number;
  readonly anchors?: readonly TasksVirtualAnchor[];
}

export interface TasksVirtualHostOptions {
  readonly scroller: HTMLElement;
  readonly signal: AbortSignal;
  readonly isActive?: () => boolean;
  readonly onMount?: (el: HTMLElement) => void;
  readonly onUnmount?: (el: HTMLElement) => void;
  readonly onReveal?: () => void;
}

export interface TasksVirtualHost {
  hasSections(): boolean;
  isHidden(): boolean;
  beginPass(): void;
  mountSection<T>(spec: TasksVirtualSectionSpec<T>): HTMLElement;
  commit(opts: TasksVirtualCommitOptions): void;
  captureAnchors(): readonly TasksVirtualAnchor[];
  sync(remeasureAll?: boolean): void;
  remeasure(): void;
  scrollToKey(sectionId: string, key: string, align?: ScrollAlign): HTMLElement | null;
  getMounted(sectionId: string, key: string): HTMLElement | null;
  setPinned(sectionId: string | null, key: string | null): void;
  setActive(active: boolean, syncNow?: boolean): void;
  noteScrollTop(top: number): void;
  clear(): void;
  dispose(): void;
}

export * from './index.js';
