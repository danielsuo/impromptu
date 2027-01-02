import type { BadgeTone } from '@imp/components/badge';
import { confirmGate } from '@imp/components/confirm_gate';
import {
  type CanonicalDecisionData,
  type DecisionActionSpec,
  type DecisionMenuLike,
  createDecisionSnoozeMenu,
  defineDecisionCard,
  normalizeDecisionText,
  renderCanonicalDecisionCard,
  toggleDecisionSnoozeMenu,
} from '@imp/components/decision_card';
import '@imp/components/menu';
import type { IconName } from '@imp/components/icon';
import { formatDuration, isSafeUrl } from '@imp/core/format';
import type { ImpClient } from '@imp/core/host/client';
import type { ScrollAlign } from '@imp/core/virtual';
import {
  type TaskMarkdownOptions,
  appendTaskInlineMarkdown,
  blockerTone,
  buildTasksMutationUrl,
  createBadgeEl,
  createBtnEl,
  createNudgeBtn,
  createRouteLink,
  createTaskPrincipalNode,
  fetchPendingInboxNodesDirect,
  formatBlockedByTasks,
  formatRelativeAge,
  hasTaskBlockMarkdown,
  isContainerTask,
  isTerminalStatus,
  mkTaskEl,
  normalizeTaskRefId,
  partitionTaskOrigins,
  projectOpenTaskCanonicalDecision,
  sameHoldText,
  setTaskInlineMarkdown,
  workHoldLabel,
  workHoldTone,
} from './index.js';

export type TaskStatus =
  | 'todo'
  | 'in_progress'
  | 'in_review'
  | 'approved'
  | 'needs_decision'
  | 'blocked'
  | 'done'
  | 'cancelled'
  | 'archived';

export type BlockedKind = 'dependency' | 'external' | 'parked' | 'owner';

export type WorkHoldState =
  | 'waiting_on_dep'
  | 'held_external'
  | 'awaiting_decision'
  | 'failed_parked';

export interface ExternalHold {
  readonly target: string;
  readonly reason: string;
  readonly set_at_ms?: number | null;
}

export interface WorkHoldCounts {
  readonly waiting_on_dep: number;
  readonly held_external: number;
  readonly awaiting_decision: number;
  readonly failed_parked: number;
}

export type TaskResolutionBadgeKind = 'superseded' | 'already_shipped' | 'duplicate';

export type TaskTab = 'pipeline' | 'explore';

export type TaskDefaultTabSetting = 'pipeline' | 'explore';

export type TasksPipelineWindow = '6h' | '24h' | '4d' | '7d';

export type TasksPipelineStageId = 'queued' | 'in_flight' | 'approved' | 'promoting' | 'landed';

export type TasksExploreLens = 'map' | 'flow' | 'asks';

export type TasksExploreHorizon = 'now' | '24h' | '7d' | 'all';

export type PromoteGateStatus = 'active' | 'paused' | 'blocked' | 'failed';

export interface PromoteStateSummary {
  readonly status: PromoteGateStatus;
  readonly active: boolean;
  readonly paused?: boolean;
  readonly pause_reason?: string | null;
  readonly blocked_culprit_rev?: number | null;
  readonly last_promoted_rev?: number | null;
  readonly consecutive_failures?: number | null;
  readonly failed_revs_count?: number | null;
  readonly failed_revs?: readonly number[];
  readonly error_summary?: string | null;
  readonly updated_at_ms?: number | null;
}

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
  readonly submitted?: number;
  readonly todo: number;
  readonly needs_decision?: number;
  readonly done: number;
  readonly cancelled?: number;
}

/** Formats the canonical S4a leaf-task summary strip shared by Pipeline and Explore (containers excluded). */
export function formatLeafCountsSummary(sc: StageCounts, hc?: WorkHoldCounts | null): string {
  const parts = [
    `${sc.approved} approved`,
    `${sc.submitted ?? 0} submitted`,
    `${sc.done} done`,
    `${sc.cancelled ?? 0} cancelled`,
  ];
  if (hc?.held_external) parts.push(`${hc.held_external} held externally`);
  if (hc?.failed_parked) parts.push(`${hc.failed_parked} failed`);
  if (hc?.waiting_on_dep) parts.push(`${hc.waiting_on_dep} on deps`);
  if (hc?.awaiting_decision) parts.push(`${hc.awaiting_decision} awaiting decision`);
  return parts.join(' \u00b7 ');
}

const LEAF_COUNT_SEP = ' \u00b7 ';

/**
 * Renders a `formatLeafCountsSummary` string into atomic phrase spans inside an inner
 * clip-safe wrapper so narrow viewports never break mid-phrase or show orphan line-edge
 * middle dots, while preserving exact `el.textContent === summary` and skipping DOM churn
 * on unchanged refreshes.
 */
export function renderLeafCountsSummary(el: HTMLElement, summary: string): void {
  const want = summary ?? '';
  if (el.textContent === want && (want === '' ? el.childNodes.length === 0 : el.children.length > 0)) return;
  if (!want) {
    el.replaceChildren();
    return;
  }
  const doc = el.ownerDocument;
  const parts = want.split(LEAF_COUNT_SEP);
  const list = mkTaskEl(doc, 'span', 'imp-tasks-leaf-counts-list', undefined, 'leaf-counts-list');
  const nodes: HTMLElement[] = [];
  for (let i = 0; i < parts.length; i++) {
    const item = mkTaskEl(doc, 'span', 'imp-tasks-leaf-counts-item', undefined, 'leaf-count-item');
    if (i > 0) {
      const sep = mkTaskEl(doc, 'span', 'imp-tasks-leaf-counts-sep', LEAF_COUNT_SEP, 'leaf-count-sep');
      sep.setAttribute('aria-hidden', 'true');
      item.append(sep);
    }
    item.append(mkTaskEl(doc, 'span', 'imp-tasks-leaf-counts-phrase', parts[i]!, 'leaf-count-phrase'));
    nodes.push(item);
  }
  list.append(...nodes);
  el.replaceChildren(list);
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
  readonly downsides?: string | null;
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

export interface TasksDegradedStore {
  readonly storeId: string;
  readonly storeLabel: string;
  readonly status: 'live' | 'syncing' | 'offline' | 'auth_expired' | 'revoked' | 'schema_mismatch';
  readonly error?: string;
}

export interface TaskSpaceItemMeta {
  readonly storeId?: string;
  readonly storeLabel?: string;
  readonly isShared?: boolean;
  readonly storeUid?: string;
  readonly cached?: boolean;
}

export interface TaskTriageItem {
  readonly storeId?: string;
  readonly storeLabel?: string;
  readonly isShared?: boolean;
  readonly storeUid?: string;
  readonly cached?: boolean;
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
  readonly storeId?: string;
  readonly storeLabel?: string;
  readonly isShared?: boolean;
  readonly storeUid?: string;
  readonly cached?: boolean;
  readonly id: string;
  readonly reason: 'decision' | 'review';
  readonly kind: string;
  readonly title: string;
  readonly ask: string;
  readonly confirm_prompt?: string | null;
  readonly why_blocked?: string | null;
  readonly options: readonly string[];
  readonly recommendation?: string | null;
  readonly requester: string;
  readonly since_ms: number;
  readonly one_way: boolean;
}

export type TaskApprovalDecision = 'allow_once' | 'allow_session' | 'deny';

export interface TaskPendingApproval {
  readonly storeId?: string;
  readonly storeLabel?: string;
  readonly isShared?: boolean;
  readonly storeUid?: string;
  readonly cached?: boolean;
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
  readonly client_op_id?: string | null;
  readonly pending_status?: 'queued' | 'inflight' | 'acked' | 'conflict' | 'failed' | 'unknown' | null;
  readonly pending_parked?: boolean;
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

export interface TaskOriginImagePreview {
  readonly url: string;
  readonly mime_type: string;
  readonly filename?: string | null;
}

export interface TaskOriginContext {
  readonly view?: string | null;
  readonly url?: string | null;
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
  readonly created_at_ms?: number | null;
  readonly is_feedback?: boolean;
  readonly context_view?: string | null;
  readonly context_url?: string | null;
  readonly image_preview?: TaskOriginImagePreview | null;
}

export type TaskPrereqState = 'done' | 'submitted' | 'unresolved' | 'missing';

export interface TaskPrereqEntry {
  readonly id: string;
  readonly exists: boolean;
  readonly deleted?: boolean;
  readonly title?: string | null;
  readonly status?: TaskStatus | null;
  readonly state?: TaskPrereqState | null;
  readonly resolved?: boolean;
  readonly resolution?: string | null;
  readonly superseded_by?: string | null;
  readonly stub?: string | null;
}

export interface TaskUnblockEntry {
  readonly id: string;
  readonly exists: boolean;
  readonly deleted?: boolean;
  readonly title?: string | null;
  readonly status?: TaskStatus | null;
  readonly resolution?: string | null;
  readonly superseded_by?: string | null;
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
  readonly storeId?: string;
  readonly storeLabel?: string;
  readonly isShared?: boolean;
  readonly storeUid?: string;
  readonly cached?: boolean;
  readonly id: string;
  readonly title: string;
  readonly summary?: string | null;
  readonly description?: string | null;
  readonly human_summary?: string | null;
  readonly agent_spec?: string | null;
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
  readonly block_category?: WorkHoldState | null;
  readonly external_hold?: ExternalHold | null;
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
  readonly unblocks?: readonly TaskUnblockEntry[];
  readonly origin_context?: TaskOriginContext | null;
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

/** One command from the dispatcher's own run of a task's checks. */
export interface TaskCheckResult {
  readonly command: string;
  readonly outcome: 'passed' | 'failed' | 'timed_out' | 'not_run';
  readonly exit_code: number | null;
  readonly duration_ms: number;
  readonly output_tail: string;
  readonly output_truncated: boolean;
}

/** The dispatcher's latest run (`state:<dispatcher>:swarm.check_run.<task_id>`). */
export interface TaskCheckRun {
  readonly run: number;
  readonly passed: boolean;
  readonly finished_at_ms: number;
  readonly checks: readonly TaskCheckResult[];
  readonly superseded_reason: string | null;
  readonly previous: readonly { readonly run: number; readonly passed: boolean }[];
}

/** What a task says must pass, what the system saw, and whether the worker made its own claim. */
export interface TaskEvidence {
  readonly commands: readonly string[];
  readonly run: TaskCheckRun | null;
  readonly worker_claim: boolean;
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
  readonly evidence?: TaskEvidence | null;
  readonly thread_id?: string | null;
  readonly discussion_thread_id?: string | null;
  readonly thread_channel?: string | null;
  readonly shared_thread?: boolean;
  readonly thread?: readonly TaskThreadMessage[];
  readonly activity_thread_id?: string | null;
  readonly activity_thread?: readonly TaskThreadMessage[];
  readonly readiness_ready: boolean;
  readonly readiness_deps_ready?: boolean;
  readonly readiness_reason?: string | null;
  readonly readiness_block_category?: WorkHoldState | null;
  readonly readiness_blocking_children?: readonly string[];
  readonly readiness_unblocks_count: number;
  readonly canonical_decision?: CanonicalDecisionData | null;
  readonly canonical_decision_version?: number;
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
  readonly storeId?: string;
  readonly storeLabel?: string;
  readonly isShared?: boolean;
  readonly storeUid?: string;
  readonly cached?: boolean;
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
  readonly has_more?: boolean;
  readonly next_cursor_ts: number | null;
  readonly next_cursor_id: string | null;
  readonly stage_counts?: StageCounts | null;
  readonly hold_counts?: WorkHoldCounts | null;
  readonly todo_ready_count?: number | null;
  readonly superseded_count?: number | null;
  readonly proposals: readonly TaskProposal[];
  readonly triage_items: readonly TaskTriageItem[];
  readonly inbox_items: readonly TaskInboxItem[];
  readonly pending_approvals: readonly TaskPendingApproval[];
  readonly pending_tool_access_count: number;
  readonly merge_train: MergeTrainSummary | null;
  readonly promote_state?: PromoteStateSummary | null;
  readonly default_defer_ms: number | null;
  readonly nudge_enabled?: boolean;
  readonly workstreams?: readonly WorkstreamView[];
  readonly completed_workstream_count?: number;
  readonly dag_epoch: number;
  readonly degraded_stores?: readonly TasksDegradedStore[];
}

export interface TasksBoardRouteParams {
  readonly tab: TaskTab | '';
  readonly focus: string;
  readonly scope: string;
  readonly status: string;
  readonly filter: string;
  readonly q: string;
  readonly task: string;
  readonly store?: string;
  readonly window?: TasksPipelineWindow;
  readonly stage?: TasksPipelineStageId | '';
  readonly section?: string;
  readonly lens?: TasksExploreLens;
  readonly horizon?: TasksExploreHorizon;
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
  readonly fields?: 'full' | 'summary';
  readonly horizon?: TasksExploreHorizon;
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
  readonly promoteState?: PromoteStateSummary | null | undefined;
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

export interface ExploreFacets {
  readonly areas: readonly ScopeFacetPill[];
  readonly reasons: readonly ScopeFacetPill[];
  readonly owners: readonly ScopeFacetPill[];
}

export interface ExploreOverlapEntry {
  readonly path: string;
  readonly taskIds: readonly string[];
}

export interface ExploreTerritory {
  readonly id: string;
  readonly surfaceKey: string;
  readonly title: string;
  readonly workstream: WorkstreamView;
  readonly openTaskIds: readonly string[];
  readonly landedTaskIds: readonly string[];
  readonly openCount: number;
  readonly runningCount: number;
  readonly promotingCount: number;
  readonly mergingCount: number;
  readonly reviewCount: number;
  readonly queuedCount: number;
  readonly blockedCount: number;
  readonly landedInWindowCount: number;
  readonly matchedOpenCount: number;
  readonly overlaps: readonly ExploreOverlapEntry[];
  readonly overlapTaskCount: number;
}

export interface ExploreMapPulse {
  readonly openTotal: number;
  readonly coveredOpen: number;
  readonly running: number;
  readonly promoting: number;
  readonly merging: number;
  readonly review: number;
  readonly queued: number;
  readonly blocked: number;
  readonly landedInWindow: number;
  readonly matchedOpen: number;
}

export interface ExploreViewProjection {
  readonly workstreams: readonly WorkstreamView[];
  readonly territories: readonly ExploreTerritory[];
  readonly completedWorkstreams: readonly WorkstreamView[];
  readonly pulse: ExploreMapPulse;
  readonly horizon: TasksExploreHorizon;
  readonly completedCount: number;
  readonly includeCompleted: boolean;
  readonly matchedTaskIds: ReadonlySet<string>;
  readonly hasTaskFilter: boolean;
  readonly focusedWorkstreamId: string | null;
  readonly focusedTaskId: string | null;
  readonly missingFocus: string | null;
  readonly wsByTaskId: ReadonlyMap<string, WorkstreamView>;
  readonly originThreadsById: ReadonlyMap<string, WorkstreamOriginThread>;
  readonly byId: ReadonlyMap<string, TaskRow>;
  readonly attentions: ReadonlyMap<string, TaskAttention>;
  readonly facets: ExploreFacets;
}

export interface AsksItem {
  readonly task: TaskRow;
  readonly origin: TaskOriginEntry | null;
  readonly authorHandle: string | null;
  readonly isFeedback: boolean;
  readonly createdAtMs: number | null;
  readonly contextView: string | null;
  readonly contextUrl: string | null;
  readonly imagePreview: TaskOriginImagePreview | null;
  readonly hasUnsafeOrMissingPreview: boolean;
  readonly originStub: string | null;
  readonly originThreadId: string | null;
  readonly originChannel: string | null;
  readonly changeRef: string | null;
  readonly resolutionLabel: string | null;
  readonly storeKey: string;
  readonly matched: boolean;
  readonly dimmed: boolean;
}

export interface AsksWalkStop {
  readonly view: string;
  readonly label: string;
  readonly count: number;
}

export interface AsksWalkGroup {
  readonly id: string;
  readonly storeKey: string;
  readonly authorKey: string;
  readonly authorLabel: string;
  readonly startMs: number;
  readonly endMs: number;
  readonly spanMs: number;
  readonly stops: readonly AsksWalkStop[];
  readonly items: readonly AsksItem[];
  readonly runningCount: number;
  readonly doneCount: number;
  readonly screenshotCount: number;
  readonly matchedCount: number;
}

export interface AsksThreadGroup {
  readonly id: string;
  readonly storeKey: string;
  readonly threadId: string;
  readonly channel: string;
  readonly title: string;
  readonly items: readonly AsksItem[];
  readonly openCount: number;
  readonly doneCount: number;
  readonly totalCount: number;
  readonly statusSummary: string;
  readonly statusTone: BadgeTone;
  readonly matchedCount: number;
}

export interface AsksInitiativeGroup {
  readonly id: string;
  readonly storeKey: string;
  readonly containerId: string;
  readonly title: string;
  readonly items: readonly AsksItem[];
  readonly openCount: number;
  readonly doneCount: number;
  readonly totalCount: number;
  readonly originThreadId: string | null;
  readonly originChannel: string | null;
  readonly matchedCount: number;
}

export interface AsksPartition {
  readonly walks: readonly AsksWalkGroup[];
  readonly threads: readonly AsksThreadGroup[];
  readonly initiatives: readonly AsksInitiativeGroup[];
  readonly solo: readonly AsksItem[];
  readonly walksLeafCount: number;
  readonly threadsLeafCount: number;
  readonly initiativesLeafCount: number;
  readonly soloLeafCount: number;
  readonly screenshotCount: number;
  readonly totalLeaves: number;
}

export interface AsksViewProjection {
  readonly horizon: TasksExploreHorizon;
  readonly receiptMode: boolean;
  readonly walks: readonly AsksWalkGroup[];
  readonly threads: readonly AsksThreadGroup[];
  readonly initiatives: readonly AsksInitiativeGroup[];
  readonly solo: readonly AsksItem[];
  readonly walksLeafCount: number;
  readonly threadsLeafCount: number;
  readonly initiativesLeafCount: number;
  readonly soloLeafCount: number;
  readonly screenshotCount: number;
  readonly openTotal: number;
  readonly coveredOpen: number;
  readonly receipts: AsksPartition;
  readonly landedInWindowTotal: number;
  readonly hasTaskFilter: boolean;
}

export type FlowGateGroupId = 'promote' | 'review' | 'active';

export type FlowSimState = 'none' | 'landed' | 'ready' | 'next' | 'partial';

export interface FlowTaskSimStatus {
  readonly state: FlowSimState;
  readonly remainingBlockerIds: readonly string[];
  readonly afterSimulatedIds: readonly string[];
  readonly codeUnlockedBy: readonly string[];
  readonly inCycle: boolean;
}

export interface FlowSimulationResult {
  readonly simulatedIds: readonly string[];
  readonly byTaskId: Readonly<Record<string, FlowTaskSimStatus>>;
  readonly directFreedIds: readonly string[];
  readonly transitiveFreedIds: readonly string[];
  readonly partialIds: readonly string[];
  readonly cycleTaskIds: readonly string[];
}

export interface FlowRailRow {
  readonly task: TaskRow;
  readonly isGate: boolean;
  readonly depth: number;
  readonly lane: number;
  readonly parentLane: number;
  readonly isLastChild: boolean;
  readonly activeLanes: readonly number[];
  readonly unblocksTotal: number;
  readonly directUnblocks: number;
  readonly openPrereqIds: readonly string[];
  readonly coBlockerIds: readonly string[];
  readonly codeUnlocked: boolean;
  readonly awaitingLivePromote: boolean;
  readonly inCycle: boolean;
  readonly attention: TaskAttention | null;
  readonly glyph: string;
  readonly tone: BadgeTone;
  readonly matched: boolean;
  readonly dimmed: boolean;
  readonly sim: FlowTaskSimStatus;
}

export interface FlowGateGroup {
  readonly id: FlowGateGroupId;
  readonly label: string;
  readonly gateCount: number;
  readonly freesNow: number;
  readonly freesNext: number;
  readonly rows: readonly FlowRailRow[];
  readonly alsoPromoting: readonly TaskRow[];
}

export interface FlowViewProjection {
  readonly groups: readonly FlowGateGroup[];
  readonly independent: readonly TaskRow[];
  readonly doneAncestors: readonly TaskRow[];
  readonly openTotal: number;
  readonly coveredOpen: number;
  readonly gateCount: number;
  readonly heldCount: number;
  readonly openEdgeCount: number;
  readonly cutEdgeCount: number;
  readonly cycleTaskIds: readonly string[];
  readonly simulation: FlowSimulationResult;
  readonly hasTaskFilter: boolean;
}

export interface CompassNeighborEntry {
  readonly id: string;
  readonly title: string;
  readonly status: TaskStatus | null;
  readonly exists: boolean;
  readonly deleted: boolean;
  readonly state?: TaskPrereqState | null;
  readonly resolved?: boolean;
  readonly codeUnlocked?: boolean;
  readonly resolution?: string | null;
  readonly supersededBy?: string | null;
  readonly stub?: string | null;
  readonly depth?: number;
  readonly readyNext?: boolean;
  readonly coBlockerIds?: readonly string[];
  readonly viaId?: string | null;
}

export interface CompassRootHold {
  readonly kind: 'promote' | 'blocker' | 'cycle';
  readonly label: string;
  readonly detail: string;
  readonly taskId?: string | null;
}

export interface TaskCompassProjection {
  readonly task: TaskRow;
  readonly territoryId: string | null;
  readonly territoryTitle: string | null;
  readonly parentTask: CompassNeighborEntry | null;
  readonly childTasks: readonly CompassNeighborEntry[];
  readonly origins: readonly TaskOriginEntry[];
  readonly openPrereqs: readonly CompassNeighborEntry[];
  readonly donePrereqs: readonly CompassNeighborEntry[];
  readonly directUnblocks: readonly CompassNeighborEntry[];
  readonly transitiveUnblocks: readonly CompassNeighborEntry[];
  readonly totalUnblocksCount: number;
  readonly overlaps: readonly ExploreOverlapEntry[];
  readonly relatesTo: readonly CompassNeighborEntry[];
  readonly supersededBy: CompassNeighborEntry | null;
  readonly supersedes: readonly CompassNeighborEntry[];
  readonly rootHold: CompassRootHold | null;
  readonly inCycle: boolean;
  readonly attention: TaskAttention | null;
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
  readonly onWidthChange?: () => void;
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

export interface TasksDirectStoreConfig {
  readonly mode?: 'direct' | 'legacy' | undefined;
  readonly storeId?: string | undefined;
  readonly storeBaseUrl?: string | undefined;
  readonly principal?: string | undefined;
  readonly autoDetect?: boolean | undefined;
}

export interface WorkCanonInboxHit {
  readonly data: CanonicalDecisionData;
  readonly version?: number;
}

const isObjRec = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);
const trimOpt = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');

/** Fetches the linked open/clarifying canonical Decision packet for a task via Direct-Store `/api/v1/query` or legacy `/api/inbox`. */
export async function fetchTaskCanonicalDecision(
  client: Pick<ImpClient, 'fetch'>,
  taskId: string,
  inboxId: string,
  storeId: string | undefined,
  signal: AbortSignal,
): Promise<WorkCanonInboxHit | null | undefined> {
  const directNodes = await fetchPendingInboxNodesDirect(client, storeId, signal);
  type InboxEntry = {
    readonly id: string;
    readonly owner: string;
    readonly tags: readonly string[];
    readonly body: Readonly<Record<string, unknown>>;
    readonly version: number | undefined;
    readonly outEdges: readonly { readonly kind: string; readonly dst: string }[];
  };
  let entries: InboxEntry[];
  if (directNodes !== null) {
    entries = directNodes.map((n) => ({
      id: n.id,
      owner: n.owner,
      tags: n.tags,
      body: n.body,
      version: Number.isInteger(n.version) && n.version >= 0 ? n.version : undefined,
      outEdges: n.outEdges,
    }));
  } else {
    const r = await client.fetch(buildTasksMutationUrl('/api/inbox?status=pending&limit=100', storeId), { signal });
    if (!r.ok) return undefined;
    const body: unknown = await r.json();
    if (!isObjRec(body) || !Array.isArray(body['items'])) return undefined;
    entries = [];
    for (const it of body['items']) {
      if (!isObjRec(it)) continue;
      const nv = it['node_version'];
      const inboxFor = Array.isArray(it['inbox_for'])
        ? it['inbox_for'].map(trimOpt).filter(Boolean).map((dst) => ({ kind: 'inbox_for', dst }))
        : [];
      entries.push({
        id: trimOpt(it['id']),
        owner: trimOpt(it['owner']),
        tags: Array.isArray(it['tags']) ? it['tags'].filter((t): t is string => typeof t === 'string') : [],
        body: it,
        version: typeof nv === 'number' && Number.isInteger(nv) && nv >= 0 ? nv : undefined,
        outEdges: inboxFor,
      });
    }
  }
  const bareTaskId = normalizeTaskRefId(taskId) ?? '';
  let hit: WorkCanonInboxHit | null = null;
  let hitRank = 0;
  for (const en of entries) {
    const it = en.body;
    if (!isObjRec(it['decision_packet'])) continue;
    const id = trimOpt(en.id);
    if (!id) continue;
    const meta = isObjRec(it['metadata']) ? it['metadata'] : null;
    const grantTaskId = isObjRec(meta?.['policy_grant']) ? normalizeTaskRefId(meta['policy_grant']['task_id']) : null;
    const byInboxId = Boolean(inboxId && id === inboxId);
    const byTarget = Boolean(bareTaskId && normalizeTaskRefId(it['target_ref']) === bareTaskId);
    const byEdge = Boolean(bareTaskId && en.outEdges.some((e) => e.kind === 'inbox_for' && normalizeTaskRefId(e.dst) === bareTaskId));
    const byGrant = Boolean(bareTaskId && grantTaskId === bareTaskId);
    const rank = byInboxId ? 4 : byTarget ? 3 : byEdge ? 2 : byGrant ? 1 : 0;
    if (rank === 0 || rank < hitRank) continue;
    const cand = projectOpenTaskCanonicalDecision({
      id, owner: en.owner, tags: en.tags, body: it, version: en.version ?? 0, outEdges: en.outEdges,
    });
    if (cand) {
      hit = { data: cand, ...(en.version !== undefined ? { version: en.version } : {}) };
      hitRank = rank;
      if (byInboxId) break;
    }
  }
  return hit;
}

export interface WorkDrawerTopInput {
  readonly doc: Document;
  readonly drawer: HTMLElement;
  readonly body: HTMLElement;
  readonly sig: AbortSignal;
  readonly task: TaskRow;
  readonly hold: WorkHoldState | null;
  readonly blocker: TaskBlocker | null;
  readonly attAsk: string | null | undefined;
  readonly hasStall: boolean;
  readonly unresolvedCount: number;
  readonly seedPending: boolean;
  readonly mutating: boolean;
  readonly canNudge: boolean;
  readonly nudgeUntil: number | null;
  readonly keepSpecOpen: boolean;
  readonly keepBlockerOpen: boolean;
  readonly holdFormOpen: boolean;
  readonly holdTargetDraft: string;
  readonly holdReasonDraft: string;
  readonly liveCanon: CanonicalDecisionData | null;
  readonly liveCanonVer: number | undefined;
  readonly canonHost: HTMLElement;
  readonly snoozeMenu: DecisionMenuLike | null;
  readonly mdOpts: TaskMarkdownOptions;
  readonly shownHold: string[];
  readonly isOffline: () => boolean;
  readonly warnOffline: (what: string, oneWay: boolean) => void;
  readonly mountMd: (slot: 'summary' | 'description', host: HTMLElement, text: string) => void;
  readonly makeBodySeed: () => HTMLElement;
  readonly setHoldDraft: (target: string, reason: string) => void;
  readonly onSaveHold: (eh: ExternalHold) => void;
  readonly onCancelHold: () => void;
  readonly onClearHold: () => void;
  readonly onRetry: () => void;
  readonly onNudge: () => void;
  readonly onSnooze: (untilMs: number, liveDecisionId: string | null) => void;
  readonly onCanonAction: (sp: DecisionActionSpec, confirmed?: boolean) => Promise<boolean>;
  readonly onFallbackChoose: (answer: string) => Promise<boolean>;
  readonly onFallbackAsk: (question: string) => Promise<boolean>;
  readonly onFallbackOther: (text: string) => Promise<boolean>;
}

/** Renders the canonical WorkDrawer summary/Agent spec, external-hold form, 4-state hold card, and inline `<imp-decision-card>`. */
export function renderWorkDrawerTop(o: WorkDrawerTopInput): {
  readonly hasWorkCopy: boolean;
  readonly specHasMeta: boolean;
  readonly renderedCanon: boolean;
  readonly snoozeMenu: DecisionMenuLike | null;
} {
  const { doc, body, task: t, hold, blocker, mutating, mdOpts, shownHold } = o;
  const isShown = (s: string | null | undefined): boolean => Boolean(s && shownHold.some((h) => sameHoldText(s, h)));
  const humanSum = t.human_summary ?? null, agentSpec = t.agent_spec ?? null;
  const hasWorkCopy = Boolean(humanSum || agentSpec);
  const specHasMeta = hasWorkCopy && Boolean(agentSpec || t.tags.length || t.file_scopes?.length);
  if (hasWorkCopy) {
    const sumSec = mkTaskEl(doc, 'section', 'imp-tasks-detail-section', undefined, 'work-summary');
    sumSec.dataset['impStickySection'] = '1';
    const h = mkTaskEl(doc, 'h3', 'imp-tasks-section-label imp-section-sticky-head', 'Summary');
    h.dataset['impStickyHead'] = '1';
    sumSec.append(h);
    if (humanSum) {
      const sumEl = mkTaskEl(doc, 'div', 'imp-tasks-prose', undefined, 'human-summary');
      o.mountMd('summary', sumEl, humanSum);
      sumSec.append(sumEl);
    }
    if (specHasMeta) {
      const specDet = mkTaskEl(doc, 'details', 'imp-tasks-agent-spec', undefined, 'agent-spec');
      specDet.open = o.keepSpecOpen;
      specDet.append(mkTaskEl(doc, 'summary', '', 'Agent spec'));
      if (agentSpec) {
        const specEl = mkTaskEl(doc, 'div', 'imp-tasks-prose imp-tasks-prose-muted', undefined, 'agent-spec-body');
        o.mountMd('description', specEl, agentSpec);
        specDet.append(specEl);
      }
      if (t.file_scopes?.length) {
        specDet.append(mkTaskEl(doc, 'div', 'imp-tasks-agent-spec-meta', `Scope: ${t.file_scopes.join(', ')}`, 'agent-spec-scopes'));
      }
      if (t.tags.length) {
        specDet.append(mkTaskEl(doc, 'div', 'imp-tasks-agent-spec-meta', `Tags: ${t.tags.join(', ')}`, 'agent-spec-tags'));
      }
      sumSec.append(specDet);
    } else if (o.seedPending && !t.description) {
      sumSec.append(o.makeBodySeed());
    }
    body.append(sumSec);
  }

  if (o.holdFormOpen && !isTerminalStatus(t.status)) {
    const hf = mkTaskEl(doc, 'form', 'imp-tasks-hold-form', undefined, 'external-hold-form');
    const mkInp = (part: string, ph: string, aria: string, val: string): HTMLInputElement => {
      const inp = mkTaskEl(doc, 'input', 'imp-tasks-input', undefined, part);
      inp.type = 'text'; inp.placeholder = ph; inp.value = val; inp.disabled = mutating;
      inp.setAttribute('aria-label', aria);
      return inp;
    };
    const tInp = mkInp('hold-target', 'External target (e.g. upstream-pr-42)', 'External hold target', o.holdTargetDraft);
    const rInp = mkInp('hold-reason', 'Why is this held externally?', 'External hold reason', o.holdReasonDraft);
    const syncDraft = (): void => o.setHoldDraft(tInp.value, rInp.value);
    tInp.addEventListener('input', syncDraft);
    rInp.addEventListener('input', syncDraft);
    hf.addEventListener('submit', (ev) => {
      ev.preventDefault();
      const target = tInp.value.trim(), reason = rInp.value.trim();
      if (target && reason) o.onSaveHold({ target, reason });
    });
    const hActs = mkTaskEl(doc, 'div', 'imp-tasks-options-row');
    hActs.append(
      createBtnEl(doc, 'Save hold', { variant: 'primary', action: 'save-external-hold', disabled: mutating, onClick: () => hf.requestSubmit() }),
      createBtnEl(doc, 'Cancel', { variant: 'ghost', action: 'cancel-external-hold', disabled: mutating, onClick: o.onCancelHold }),
    );
    hf.append(tInp, rInp, hActs);
    body.append(hf);
  }

  const fullReason = t.blocked_reason || t.parked_reason || blocker?.summary || '';
  const canonDec: CanonicalDecisionData | null = o.liveCanon ?? (hold === 'awaiting_decision'
    ? (() => {
      const d = t.decision;
      const opts = (d?.options ?? []).map((label, i) => ({
        id: `opt-${i}`, label, summary: '', tradeoff: '', what_happens_next: '', door: 'two_way' as const,
      }));
      const rec = d?.recommendation?.trim() ?? '';
      const recOpt = rec ? opts.find((x) => normalizeDecisionText(x.label) === normalizeDecisionText(rec)) : undefined;
      const ctxText = d?.why_blocked || fullReason;
      const rawAsk = d?.question || o.attAsk || '';
      const headline = rawAsk && !sameHoldText(rawAsk, ctxText) ? rawAsk : (d?.question || 'Decision needed');
      return {
        decision_id: d?.inbox_id || d?.id || `task:${t.id}`,
        decision_status: 'open',
        headline,
        context: sameHoldText(ctxText, headline) ? '' : ctxText,
        evidence: [],
        options: opts,
        ...(recOpt ? { recommended_option_id: recOpt.id } : (rec ? { recommendation_rationale: rec } : {})),
        clarifications: [],
      };
    })()
    : null);

  if (canonDec) {
    if (canonDec.headline) shownHold.push(canonDec.headline);
    if (canonDec.context) shownHold.push(canonDec.context);
  }

  const eh = t.external_hold ?? null;
  const rawBlkText = hold === 'held_external' && eh
    ? eh.reason
    : canonDec
      ? (t.blocked_reason || t.parked_reason || '')
      : (t.blocked_reason && (!blocker?.summary || sameHoldText(blocker.summary, t.blocked_reason))
        ? t.blocked_reason
        : (blocker?.summary || t.blocked_reason || t.parked_reason || ''));
  const blkText = rawBlkText && !isShown(rawBlkText) ? rawBlkText : '';
  const showBlkCard = Boolean(
    (hold && (hold !== 'awaiting_decision' || blkText || blocker?.detail))
    || (!hold && blocker && (!canonDec || blkText || blocker.detail)),
  );
  if (showBlkCard) {
    const tone = hold ? workHoldTone(hold) : blockerTone(blocker!.category);
    const blkCard = mkTaskEl(doc, 'section', 'imp-tasks-detail-blocker');
    if (blocker) blkCard.setAttribute('data-category', blocker.category);
    if (hold) blkCard.dataset['holdState'] = hold;
    blkCard.setAttribute('data-tone', tone);
    const blkHead = mkTaskEl(doc, 'div', 'imp-tasks-detail-blocker-head');
    const blkTitle = mkTaskEl(doc, 'span', 'imp-tasks-section-label', hold === 'held_external'
      ? 'External hold'
      : hold === 'waiting_on_dep'
        ? 'Waiting on dependency'
        : hold === 'failed_parked'
          ? 'Failed task'
          : (t.status === 'blocked' ? 'Why blocked' : 'Prerequisite gate'));
    blkHead.append(blkTitle, createBadgeEl(doc, hold ? workHoldLabel(hold) : blocker!.label, tone, 'outline'));
    if (hold === 'held_external' && eh) {
      blkHead.append(mkTaskEl(doc, 'code', 'imp-tasks-hold-target', eh.target, 'external-hold-target'));
    }
    if ((hold === 'failed_parked' || !hold) && (blocker?.circuit_open || (hold === 'failed_parked' && t.circuit_open))) {
      blkHead.append(createBadgeEl(doc, 'Circuit open', 'danger', 'outline'));
    }
    if (o.unresolvedCount > 0 && blocker?.category !== 'dependency' && hold !== 'waiting_on_dep') {
      blkHead.append(createBadgeEl(doc, formatBlockedByTasks(o.unresolvedCount), 'neutral', 'outline'));
    }
    blkCard.append(blkHead);
    if (blkText) {
      const blkSum = mkTaskEl(doc, 'p', 'imp-tasks-detail-blocker-summary', undefined, hold === 'held_external' ? 'external-hold-reason' : 'hold-reason');
      setTaskInlineMarkdown(blkSum, blkText, mdOpts);
      blkCard.append(blkSum);
      shownHold.push(blkText);
    }
    if (blocker?.detail) {
      const det = mkTaskEl(doc, 'details', 'imp-tasks-blocker-details');
      det.open = o.keepBlockerOpen;
      det.append(
        mkTaskEl(doc, 'summary', '', blocker.category === 'failure' || hold === 'failed_parked' ? 'Full error & context' : 'Full blocker details'),
        mkTaskEl(doc, 'pre', 'imp-tasks-blocker-pre', blocker.detail),
      );
      blkCard.append(det);
    }
    const blkRow = mkTaskEl(doc, 'div', 'imp-tasks-options-row');
    if (hold === 'held_external') {
      blkRow.append(createBtnEl(doc, 'Clear hold', { variant: 'secondary', action: 'clear-external-hold', disabled: mutating, onClick: o.onClearHold }));
    } else if (hold === 'failed_parked') {
      blkRow.append(createBtnEl(doc, 'Retry failed task', {
        variant: 'primary', action: 'retry-failed-task', disabled: mutating,
        title: 'Requeue task as Todo and clear failure-parked state', onClick: o.onRetry,
      }));
    }
    if ((t.status === 'blocked' || hold === 'held_external' || hold === 'failed_parked') && !(o.hasStall && !t.decision) && o.canNudge && !canonDec) {
      blkRow.append(createNudgeBtn(doc, o.onNudge, o.nudgeUntil, mutating));
    }
    if (blkRow.childNodes.length > 0) blkCard.append(blkRow);
    body.append(blkCard);
  }

  let menu = o.snoozeMenu;
  if (canonDec) {
    defineDecisionCard();
    if (!menu) {
      menu = createDecisionSnoozeMenu<DecisionMenuLike>(doc, 'work-drawer-snooze-menu', o.sig);
      o.drawer.append(menu);
    }
    const activeMenu = menu;
    const cardEl = doc.createElement('imp-decision-card');
    cardEl.className = 'imp-tasks-detail-decision';
    cardEl.dataset['holdState'] = 'awaiting_decision';
    cardEl.dataset['part'] = 'work-decision-card';
    const baseOpts = {
      host: o.canonHost,
      busy: mutating,
      ...(t.decision?.requested_by ? { requestedBy: t.decision.requested_by } : {}),
      snoozeMenuId: activeMenu.id,
      signal: o.sig,
      formatTime: (ms: number) => formatRelativeAge(ms),
      ...(o.canNudge ? { onPingLead: o.onNudge } : {}),
      onSnooze: (anchor: HTMLElement) => {
        toggleDecisionSnoozeMenu(activeMenu, anchor, Date.now(), (untilMs) => {
          o.onSnooze(untilMs, o.liveCanon?.decision_id ?? null);
        });
      },
    };
    if (o.liveCanon) {
      const liveCanon = o.liveCanon;
      renderCanonicalDecisionCard(doc, liveCanon, {
        ...baseOpts,
        expectedVersion: o.liveCanonVer,
        onAction: async (sp: DecisionActionSpec) => {
          let confirmed = false;
          if (sp.confirm || sp.door === 'one_way') {
            if (o.sig.aborted) return false;
            if (o.isOffline()) { o.warnOffline('complete this decision', true); return false; }
            const ok = await confirmGate({
              title: sp.confirm?.title ?? `Confirm: ${sp.label}`,
              description: sp.confirm?.message ?? (liveCanon.context || 'This one-way decision cannot be undone.'),
              confirmLabel: sp.confirm?.confirm_label ?? 'Confirm',
              tone: 'warn', reversibility: 'one-way', signal: o.sig,
            });
            if (!ok || o.sig.aborted) return false;
            if (o.isOffline()) { o.warnOffline('complete this decision', true); return false; }
            confirmed = true;
          }
          return o.onCanonAction(sp, confirmed);
        },
      });
    } else {
      renderCanonicalDecisionCard(doc, canonDec, {
        ...baseOpts,
        onChoose: (opt, note) => o.onFallbackChoose(note.trim() ? `${opt.label} \u2014 ${note.trim()}` : opt.label),
        onAskQuestion: o.onFallbackAsk,
        onOtherDirection: o.onFallbackOther,
      });
    }
    cardEl.append(o.canonHost);
    body.append(cardEl);
  }
  return { hasWorkCopy, specHasMeta, renderedCanon: Boolean(canonDec), snoozeMenu: menu };
}

/** Renders the WorkDrawer Change / PR & diff card when change metadata or review history exists. */
export function renderWorkChangeCard(
  doc: Document,
  t: TaskRow,
  revHist: readonly TaskReviewRecord[],
  isAuto: boolean,
  mdOpts: TaskMarkdownOptions,
  navigateRoute: (args: Record<string, string>) => void,
): HTMLElement | null {
  const ch = t.change;
  if (!ch && revHist.length === 0) return null;
  const chSec = mkTaskEl(doc, 'section', 'imp-tasks-change-card', undefined, 'change-card');
  chSec.dataset['impStickySection'] = '1';
  const chHead = mkTaskEl(doc, 'div', 'imp-tasks-section-head imp-section-sticky-head');
  chHead.dataset['impStickyHead'] = '1';
  chHead.append(mkTaskEl(doc, 'h3', 'imp-tasks-section-label', 'Change & diff'));
  if (ch?.state) chHead.append(createBadgeEl(doc, ch.state, ch.promoted_rev ? 'ok' : 'info'));
  chSec.append(chHead);

  const chMeta = mkTaskEl(doc, 'div', 'imp-tasks-chip-row');
  const changeRef = ch?.submitted_change ?? ch?.pending_change ?? ch?.promoted_rev ?? null;
  if (changeRef) chMeta.append(mkTaskEl(doc, 'code', 'imp-tasks-id', changeRef));
  if (ch?.diff_stat) {
    const ds = ch.diff_stat;
    const filesNote = typeof ds.files === 'number' ? ` \u00b7 ${ds.files} file${ds.files === 1 ? '' : 's'}` : '';
    chMeta.append(createBadgeEl(doc, `+${ds.additions}/-${ds.deletions}${filesNote}`, 'neutral', 'outline'));
  }
  if (ch?.batch_tier) chMeta.append(createBadgeEl(doc, ch.batch_tier, 'neutral', 'outline'));
  if (ch?.peel_count && ch.peel_count > 0) {
    chMeta.append(createBadgeEl(doc, `peeled ${ch.peel_count}x`, isAuto ? 'info' : 'danger', 'outline'));
  }
  if (t.review) {
    const q = t.review.required_approvals > 1 ? ` \u00b7 ${t.review.approvals}/${t.review.required_approvals}` : '';
    chMeta.append(createBadgeEl(doc, `r${t.review.round}${q}`, 'info', 'outline'));
  }
  const diffAvailable = !doc.querySelector?.('.imp-wb-views')
    || Boolean(doc.querySelector('[data-wb-view="diff"]:not([data-wb-disabled="true"])'));
  if (changeRef && diffAvailable) {
    chMeta.append(createRouteLink(doc, 'Open diff', { view: 'diff', change: changeRef, task: t.id }, navigateRoute));
  }
  if (ch?.review_url && isSafeUrl(ch.review_url)) {
    const revA = mkTaskEl(doc, 'a', 'imp-tasks-ext-link', 'Open review');
    revA.setAttribute('href', ch.review_url);
    revA.setAttribute('target', '_blank');
    revA.setAttribute('rel', 'noopener noreferrer');
    chMeta.append(revA);
  }
  if (chMeta.childNodes.length > 0) chSec.append(chMeta);
  if (ch && ch.conflict_files.length > 0) {
    chSec.append(mkTaskEl(doc, 'div', 'imp-tasks-history-row', `Conflicts: ${ch.conflict_files.join(', ')}`));
  }
  for (const rv of revHist.slice(-5)) {
    const rr = mkTaskEl(doc, 'div', 'imp-tasks-history-row');
    const txt = ` \u00b7 ${rv.verdict}${rv.comment ? ` \u2014 ${rv.comment}` : ''}`;
    rr.append(
      createTaskPrincipalNode(doc, rv.reviewer, mdOpts),
      typeof doc.createTextNode === 'function' ? doc.createTextNode(txt) : mkTaskEl(doc, 'span', '', txt),
    );
    chSec.append(rr);
  }
  return chSec;
}

const mkTxt = (doc: Document, text: string): Node =>
  typeof doc.createTextNode === 'function' ? doc.createTextNode(text) : mkTaskEl(doc, 'span', '', text);

const DETAIL_SAFE_MIME_RE = /^image\/(png|jpeg|webp|gif)$/i;
const DETAIL_BLOB_RE = /^\/api\/(?:v1\/)?blobs\/[A-Za-z0-9._-]+$/;

function createDetailSafeThumb(doc: Document, pv: TaskRow['origins'][number]['image_preview']): HTMLElement | null {
  if (!pv || !DETAIL_SAFE_MIME_RE.test(pv.mime_type)) return null;
  const raw = pv.url.trim();
  if (!raw || !raw.startsWith('/') || raw.startsWith('//') || /[\s\x00-\x1f\x7f\\]/.test(raw)) return null;
  const qIdx = raw.indexOf('?');
  const pathPart = qIdx >= 0 ? raw.slice(0, qIdx) : raw;
  if (pathPart.split('/').some((s) => s === '.' || s === '..')) return null;
  let url = raw;
  if (DETAIL_BLOB_RE.test(pathPart)) {
    const qs = new URLSearchParams(qIdx >= 0 ? raw.slice(qIdx + 1) : '');
    if (!qs.has('w') && !qs.has('thumb')) qs.set('w', '320');
    url = `${pathPart}?${qs.toString()}`;
  }
  const wrap = mkTaskEl(doc, 'span', 'imp-tasks-origin-thumb-wrap');
  const img = doc.createElement('img');
  img.className = 'imp-tasks-origin-thumb';
  img.width = 96;
  img.height = 64;
  img.setAttribute('width', '96');
  img.setAttribute('height', '64');
  img.loading = 'lazy';
  img.decoding = 'async';
  img.setAttribute('loading', 'lazy');
  img.setAttribute('decoding', 'async');
  img.alt = pv.filename || 'Origin screenshot preview';
  img.src = url;
  img.addEventListener('error', () => {
    wrap.replaceChildren(mkTaskEl(doc, 'span', 'imp-tasks-origin-thumb-stub', 'Preview unavailable'));
  }, { once: true });
  wrap.append(img);
  return wrap;
}

const BOILERPLATE_SCOPE_PATHS: ReadonlySet<string> = new Set([
  '**',
  '*',
  'clients/web/**',
  'clients/web/*',
  'clients/web/dist/**',
  'clients/web/dist/*',
  'clients/web/dist',
  '**/dist/**',
  '**/dist/*',
  '**/dist',
  'cargo.lock',
  '**/cargo.lock',
  'package-lock.json',
  'pnpm-lock.yaml',
  'yarn.lock',
]);

export function normalizeScopePath(raw: string): string {
  return raw.trim().replace(/^\.\//, '').replace(/^\/+/, '').replace(/\/+$/, '');
}

export function isBoilerplateFileScope(raw: string): boolean {
  const norm = normalizeScopePath(raw);
  if (!norm) return true;
  const lc = norm.toLowerCase();
  if (BOILERPLATE_SCOPE_PATHS.has(lc)) return true;
  if (lc.endsWith('/dist') || lc.endsWith('/dist/**') || lc.endsWith('/dist/*')) return true;
  if (lc.endsWith('/cargo.lock') || lc.endsWith('.lock')) return true;
  return false;
}

export function normalizeTaskStoreKey(t: Pick<TaskRow, 'storeId'>, defaultStoreId?: string): string {
  return (t.storeId ?? '').trim().toLowerCase() || (defaultStoreId ?? '').trim().toLowerCase() || 'default';
}

const MAX_NEIGHBORHOOD_HOLD_CHARS = 80;

function formatNeighborhoodHoldReason(raw: string | null | undefined): { readonly label: string; readonly full: string } | null {
  if (!raw) return null;
  const full = raw.trim();
  if (!full) return null;
  const collapsed = full.replace(/\s+/g, ' ');
  const label = collapsed.length <= MAX_NEIGHBORHOOD_HOLD_CHARS
    ? collapsed
    : `${collapsed.slice(0, MAX_NEIGHBORHOOD_HOLD_CHARS - 1).trimEnd()}\u2026`;
  return { label, full };
}

export function collectDetailFileScopeOverlaps(
  task: TaskRow,
  peers: readonly TaskRow[],
  defaultStoreId?: string,
): readonly { readonly path: string; readonly taskIds: readonly string[] }[] {
  const scopes = task.file_scopes ?? [];
  if (scopes.length === 0 || isTerminalStatus(task.status) || task.change?.submitted_change) return [];
  const mine = scopes
    .filter((s) => !isBoilerplateFileScope(s))
    .map((s) => normalizeScopePath(s).toLowerCase());
  if (mine.length === 0) return [];
  const taskStore = normalizeTaskStoreKey(task, defaultStoreId);
  const linked = new Set([...task.depends_on, ...(task.edges?.depends_on ?? []), ...(task.edges?.unblocks ?? []), ...(task.unblocks ?? []).map((u) => u.id)]);
  const byPath = new Map<string, string[]>();
  for (const p of peers) {
    if (
      p.id === task.id
      || normalizeTaskStoreKey(p, defaultStoreId) !== taskStore
      || isContainerTask(p)
      || isTerminalStatus(p.status)
      || Boolean(p.change?.submitted_change)
      || p.tags.some((tag) => tag.toLowerCase() === 'superseded')
      || linked.has(p.id)
      || p.depends_on.includes(task.id)
    ) continue;
    for (const raw of p.file_scopes ?? []) {
      if (isBoilerplateFileScope(raw)) continue;
      const np = normalizeScopePath(raw).toLowerCase();
      if (mine.includes(np)) {
        const list = byPath.get(raw) ?? [];
        if (!list.includes(p.id)) list.push(p.id);
        byPath.set(raw, list);
      }
    }
  }
  return [...byPath.entries()].map(([path, taskIds]) => ({ path, taskIds }));
}

/** Renders the compact WorkDrawer Neighborhood strip when deps/unblocks/overlaps/superseded/root-hold exist. */
export function renderWorkNeighborhood(
  doc: Document,
  t: TaskRow,
  unblockCount: number,
  peers: readonly TaskRow[],
  isShown: (s: string | null | undefined) => boolean,
  mkSec: (label: string, edge?: string) => HTMLElement,
  mkTaskLink: (label: string, id: string) => HTMLElement,
  onOpenCompass: () => void,
  defaultStoreId?: string,
): HTMLElement | null {
  const supId = normalizeTaskRefId(t.superseded_by);
  const openPrereqEntries = t.prerequisites.filter((p) => p.status !== 'done' && p.state !== 'done' && p.resolved !== true);
  const detailOverlaps = collectDetailFileScopeOverlaps(t, peers, defaultStoreId);
  const unshownHold = t.status === 'blocked' && t.blocked_reason && !isShown(t.blocked_reason)
    ? formatNeighborhoodHoldReason(t.blocked_reason)
    : null;
  const rootHoldLabel = t.status === 'approved' && t.change?.submitted_change
    ? `Awaiting promote (${t.change.submitted_change})`
    : openPrereqEntries.length > 0
      ? `Blocked by ${openPrereqEntries[0]!.id}${openPrereqEntries.length > 1 ? ` +${openPrereqEntries.length - 1}` : ''}`
      : (unshownHold?.label ?? null);
  const rootHoldTitle = t.status === 'approved' && t.change?.submitted_change
    ? null
    : openPrereqEntries.length > 0
      ? null
      : (unshownHold?.full ?? null);
  if (!t.prerequisites.length && !unblockCount && !detailOverlaps.length && !supId && !rootHoldLabel) return null;
  const nbSec = mkSec('Neighborhood', 'neighborhood');
  nbSec.dataset['part'] = 'detail-neighborhood';
  const nbRow = mkTaskEl(doc, 'div', 'imp-tasks-chip-row imp-tasks-neighborhood-row');
  if (rootHoldLabel) {
    const holdBadge = createBadgeEl(doc, rootHoldLabel, t.status === 'approved' ? 'info' : 'warn', 'soft');
    if (rootHoldTitle) holdBadge.title = rootHoldTitle;
    nbRow.append(holdBadge);
  }
  if (t.prerequisites.length > 0) {
    nbRow.append(createBadgeEl(doc, `${openPrereqEntries.length}/${t.prerequisites.length} prereqs open`, openPrereqEntries.length > 0 ? 'warn' : 'ok', 'outline'));
  }
  if (unblockCount > 0) nbRow.append(createBadgeEl(doc, `Unblocks ${unblockCount}`, 'accent', 'outline'));
  if (supId) nbRow.append(mkTaskLink(`Superseded by ${supId}`, supId));
  for (const ov of detailOverlaps.slice(0, 3)) {
    nbRow.append(createBadgeEl(doc, `Overlap: ${ov.path}`, 'warn', 'soft'));
    for (const peerId of ov.taskIds.slice(0, 2)) nbRow.append(mkTaskLink(peerId, peerId));
  }
  nbRow.append(createBtnEl(doc, 'Compass \u2192', { variant: 'ghost', action: 'open-compass', onClick: onOpenCompass }));
  nbSec.append(nbRow);
  return nbSec;
}

/** Renders the WorkDrawer Derived-from origins section with safe screenshot previews. */
export function renderWorkOrigins(
  doc: Document,
  t: TaskRow,
  mdOpts: TaskMarkdownOptions,
  mkSec: (label: string, edge?: string) => HTMLElement,
  mountMd: (slot: string, host: HTMLElement, text: string) => void,
  navigateRoute: (args: Record<string, string>) => void,
): HTMLElement | null {
  if (t.origins.length === 0) return null;
  const oSec = mkSec('Derived from', 'derived_from');
  const makeOriginRow = (o: TaskRow['origins'][number], isPrimary: boolean): HTMLElement => {
    const row = mkTaskEl(doc, 'div', 'imp-tasks-origin-row');
    row.dataset['originId'] = o.id;
    if (isPrimary) row.dataset['primary'] = 'true';
    if (o.exists && !o.deleted) {
      const title = mkTaskEl(doc, 'div', 'imp-tasks-origin-title imp-tasks-md-inline');
      appendTaskInlineMarkdown(title, o.title || 'Origin message', mdOpts);
      if (o.author) {
        const auth = mkTaskEl(doc, 'span', 'imp-tasks-origin-author');
        auth.append(mkTxt(doc, ' · '), createTaskPrincipalNode(doc, o.author, mdOpts));
        title.append(auth);
      }
      if (o.thread_id || o.channel) {
        title.append(mkTxt(doc, ' · '), createRouteLink(doc, 'Open in Chat', { view: 'chat', channel: o.channel ?? 'main', thread: o.thread_id ?? o.id }, navigateRoute));
      }
      if (o.context_view) title.append(mkTxt(doc, ' '), createBadgeEl(doc, `/${o.context_view}`, 'info', 'outline'));
      row.append(title);
      if (o.text) {
        const snippet = mkTaskEl(doc, 'div', 'imp-tasks-origin-text');
        mountMd(`origin:${o.id}`, snippet, o.text);
        row.append(snippet);
      }
      const thumbEl = createDetailSafeThumb(doc, o.image_preview);
      if (thumbEl) row.append(thumbEl);
    } else {
      row.append(mkTaskEl(doc, 'span', 'imp-tasks-stub', o.stub || (o.deleted ? 'Origin message deleted' : 'Origin message unavailable'), 'origin-stub'));
    }
    return row;
  };
  const { primary, alsoLinked } = partitionTaskOrigins(t.origins, t.origin_message_id);
  if (primary) oSec.append(makeOriginRow(primary, true));
  if (alsoLinked.length > 0) {
    oSec.append(mkTaskEl(doc, 'div', 'imp-tasks-origin-subhead', 'Also linked from', 'origins-also-linked'));
    for (const o of alsoLinked) oSec.append(makeOriginRow(o, false));
  }
  return oSec;
}

/** Renders the collapsed WorkDrawer Activity trail (decision history, timeline, and distinct activity thread). */
const CHECK_OUTCOME_TEXT = { passed: 'passed', failed: 'failed', timed_out: 'timed out', not_run: 'could not run' } as const;

/** One-line summary of a task's checks. Never says passed for work the run no longer covers. */
export function taskEvidenceLabel(ev: TaskEvidence, status: TaskStatus): string {
  const n = ev.commands.length;
  const head = `Checks (${n})`;
  const run = ev.run;
  if (!run) {
    if (isTerminalStatus(status)) return `${head} · never run`;
    return status === 'in_review' || status === 'approved' ? `${head} · waiting to run` : `${head} · run after hand-off`;
  }
  const bad = run.checks.filter((c) => c.outcome !== 'passed').length;
  const result = run.passed ? 'passed' : `${bad} of ${run.checks.length} failed`;
  return run.superseded_reason ? `${head} · earlier work ${run.passed ? 'passed' : 'failed'}` : `${head} · ${result}`;
}

/** Collapsed proof section. It always sits in the same place, so a new run only changes its label. */
export function renderTaskEvidence(
  doc: Document,
  ev: TaskEvidence,
  status: TaskStatus,
  keepOpen: boolean,
  ageEls: { readonly el: HTMLElement; readonly ts: number }[],
): HTMLDetailsElement {
  const box = mkTaskEl(doc, 'details', 'imp-tasks-detail-section imp-tasks-checks', undefined, 'checks');
  box.open = keepOpen;
  const run = ev.run;
  box.append(mkTaskEl(doc, 'summary', 'imp-tasks-section-label', taskEvidenceLabel(ev, status)));
  if (run) {
    const note = mkTaskEl(doc, 'div', 'imp-tasks-history-row', `Run ${run.run} by Impromptu itself, in the worker's workspace · `);
    const age = mkTaskEl(doc, 'span', '', formatRelativeAge(run.finished_at_ms));
    ageEls.push({ el: age, ts: run.finished_at_ms });
    note.append(age);
    box.append(note);
    if (run.superseded_reason) box.append(mkTaskEl(doc, 'div', 'imp-tasks-history-row', run.superseded_reason));
    for (const c of run.checks) {
      const row = mkTaskEl(doc, 'div', 'imp-tasks-check', undefined, 'check');
      row.dataset['outcome'] = c.outcome;
      const code = c.exit_code !== null && c.outcome === 'failed' ? ` (exit ${c.exit_code})` : '';
      row.append(
        mkTaskEl(doc, 'code', '', c.command),
        mkTaskEl(doc, 'span', 'imp-tasks-check-outcome', `${CHECK_OUTCOME_TEXT[c.outcome]}${code} · ${formatDuration(c.duration_ms)}`),
      );
      box.append(row);
      // A silent command still records bare `stdout:`/`stderr:` headers; an empty box says nothing.
      if (c.output_tail.replace(/^(?:stdout|stderr):$/gm, '').trim()) {
        const text = c.output_truncated ? `(showing the end)\n${c.output_tail}` : c.output_tail;
        box.append(mkTaskEl(doc, 'pre', 'imp-tasks-blocker-pre', text));
      }
    }
    if (run.previous.length > 0) {
      const past = run.previous.map((p) => `run ${p.run} ${p.passed ? 'passed' : 'failed'}`).join(', ');
      box.append(mkTaskEl(doc, 'div', 'imp-tasks-history-row', `Before that: ${past}`));
    }
  } else {
    for (const cmd of ev.commands) {
      const row = mkTaskEl(doc, 'div', 'imp-tasks-check');
      row.append(mkTaskEl(doc, 'code', '', cmd));
      box.append(row);
    }
  }
  if (ev.worker_claim) {
    box.append(mkTaskEl(doc, 'div', 'imp-tasks-history-row', 'The worker also sent its own receipt. Impromptu did not verify it, and it does not count.'));
  }
  return box;
}

export function renderWorkActivityTrail(
  doc: Document,
  detail: TaskDetailPayload,
  resolvedThreadId: string | null,
  keepHistOpen: boolean,
  sig: AbortSignal,
  sticky: { readonly anchorCollapse: (el: HTMLElement) => void; readonly measure: () => void },
  ageEls: { readonly el: HTMLElement; readonly ts: number }[],
  mdOpts: TaskMarkdownOptions,
  mountMd: (slot: string, host: HTMLElement, text: string) => void,
  navigateRoute: (args: Record<string, string>) => void,
): HTMLElement | null {
  const t = detail.task;
  const activityThreadId = detail.activity_thread_id ?? t.activity_thread_id ?? null;
  const distinctActivityId = activityThreadId && activityThreadId !== resolvedThreadId ? activityThreadId : null;
  const activityMsgs = distinctActivityId ? (detail.activity_thread ?? []) : [];
  const activityCount = (t.decision_history?.length ?? 0) + detail.timeline.length + activityMsgs.length;
  if (activityCount === 0 && !distinctActivityId) return null;
  const histDetails = mkTaskEl(doc, 'details', 'imp-tasks-detail-section imp-tasks-collapsible', undefined, 'activity');
  histDetails.dataset['impStickySection'] = '1';
  if (keepHistOpen) histDetails.open = true;
  const sum = mkTaskEl(doc, 'summary', 'imp-tasks-section-label imp-section-sticky-head');
  sum.dataset['impStickyHead'] = '1';
  sum.dataset['impStickyCollapsed'] = keepHistOpen ? 'false' : 'true';
  histDetails.addEventListener('toggle', () => {
    sum.dataset['impStickyCollapsed'] = histDetails.open ? 'false' : 'true';
    if (!histDetails.open) sticky.anchorCollapse(sum);
    else sticky.measure();
  }, { signal: sig });
  const latestEv = detail.timeline.length > 0 ? detail.timeline[detail.timeline.length - 1] : undefined;
  const latestLabel = latestEv?.kind || (activityMsgs.length > 0 ? 'thread note' : '');
  sum.textContent = latestLabel ? `Activity (${activityCount}) · ${latestLabel}` : `Activity (${activityCount})`;
  histDetails.append(sum);
  if (t.decision_history) {
    for (const rec of t.decision_history) {
      const dRow = mkTaskEl(doc, 'div', 'imp-tasks-history-row imp-tasks-md-inline');
      appendTaskInlineMarkdown(dRow, rec.question, mdOpts);
      dRow.append(mkTxt(doc, ' -> '));
      appendTaskInlineMarkdown(dRow, rec.answer, mdOpts);
      if (rec.resolved_by) dRow.append(mkTxt(doc, ' ('), createTaskPrincipalNode(doc, rec.resolved_by, mdOpts), mkTxt(doc, ')'));
      histDetails.append(dRow);
    }
  }
  detail.timeline.forEach((ev, idx) => {
    const tRow = mkTaskEl(doc, 'div', 'imp-tasks-history-row');
    const ageSpan = mkTaskEl(doc, 'span', '', formatRelativeAge(ev.ts));
    if (ev.ts > 0) ageEls.push({ el: ageSpan, ts: ev.ts });
    tRow.append(mkTxt(doc, `${ev.kind} · `), createTaskPrincipalNode(doc, ev.actor, mdOpts), mkTxt(doc, ' · '), ageSpan);
    if (ev.summary && ev.summary !== ev.kind) {
      if (hasTaskBlockMarkdown(ev.summary)) {
        const evBody = mkTaskEl(doc, 'div', 'imp-tasks-history-body');
        mountMd(`timeline:${ev.id || idx}`, evBody, ev.summary);
        tRow.append(evBody);
      } else {
        tRow.classList.add('imp-tasks-md-inline');
        tRow.append(mkTxt(doc, ' — '));
        appendTaskInlineMarkdown(tRow, ev.summary, mdOpts);
      }
    }
    histDetails.append(tRow);
  });
  if (distinctActivityId) {
    histDetails.append(createRouteLink(doc, 'Open activity thread', { view: 'chat', channel: t.channel ?? 'main', thread: distinctActivityId }, navigateRoute, 'activity-thread-link'));
  }
  for (const msg of activityMsgs) {
    const aRow = mkTaskEl(doc, 'div', 'imp-tasks-history-row', undefined, 'activity-msg');
    aRow.dataset['msgId'] = msg.id;
    const ageSpan = mkTaskEl(doc, 'span', '', formatRelativeAge(msg.created_at));
    if (msg.created_at > 0) ageEls.push({ el: ageSpan, ts: msg.created_at });
    aRow.append(createTaskPrincipalNode(doc, msg.author, mdOpts), mkTxt(doc, ' · '), ageSpan);
    const aBody = mkTaskEl(doc, 'div', 'imp-tasks-history-body');
    mountMd(`activity:${msg.id}`, aBody, msg.body);
    aRow.append(aBody);
    histDetails.append(aRow);
  }
  return histDetails;
}

export * from './index.js';
