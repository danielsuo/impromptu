// Pure data model, parsers, markdown/principal helpers & filter matching for `plugins/tasks/ui`
// (`specs/tasks.md`). Zero DOM, zero raw wait-tag parsing.

import { formatDuration, isSafeUrl } from '@imp/core/format';
import {
  type PageSearchItem,
  type PageSearchTag,
  type SearchTagExclude,
  isSearchTagBody,
  sanitizeNodeSearchTag,
} from '@imp/components/omnibox_helpers';

export const TASKS_LIST_PATH: string = ['', 'api', 'tasks'].join('/');
export const TASKS_PROPOSAL_RESOLVE_PREFIX: string = ['', 'api', 'tasks', 'proposals'].join('/');
export const TASKS_INBOX_PREFIX: string = ['', 'api', 'inbox'].join('/');
export const TASKS_TOOL_ACCESS_KIND = 'tool_access_request' as const;
export const TASKS_TOOL_ACCESS_SYNC_EVENT = 'imp-tool-access-sync' as const;
export const TASKS_TRIAGE_SYNC_EVENT = 'imp-triage-sync' as const;
export const TASKS_DEFAULT_APPROVAL_TTL_SECS = 1800;
export const TASKS_MAX_NET_APPROVAL_TTL_SECS = 14400;
export const TASKS_SHELL_NET_SCOPE_NOTE =
  'Lifts shell network isolation for matching commands (other sandbox guards stay on).';
export const DEFAULT_TASK_DEFER_MS = 4 * 60 * 60 * 1_000;
export const DONE_WINDOW_30M_MS = 30 * 60 * 1_000;
export const DONE_WINDOW_24H_MS = 24 * 60 * 60 * 1_000;
export const DONE_WINDOW_WEEK_MS = 7 * 24 * 60 * 60 * 1_000;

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
export type TaskTab = 'global' | 'explore';
export type TaskDefaultTabSetting = 'global' | 'explore';
export type AttentionReason = 'decision' | 'review' | 'triage' | 'stalled';
export type StallKind = 'retry_capped' | 'conflict_peeled' | 'idle_past_sla';
export type WorkstreamKind = 'container' | 'thread' | 'chain' | 'standalone';
export type TaskStageFilter = 'queued' | 'in_progress' | 'in_review' | 'merge_train' | 'done' | 'blocked';

export const ATTENTION_REASONS: readonly AttentionReason[] = Object.freeze([
  'decision',
  'review',
  'triage',
  'stalled',
]);

export interface TaskSlaThresholds {
  readonly in_progress_ms: number;
  readonly in_review_ms: number;
  readonly approved_ms: number;
  readonly external_ms: number;
  readonly peel_threshold: number;
}

export const DEFAULT_TASK_SLA: TaskSlaThresholds = Object.freeze({
  in_progress_ms: 1_800_000,
  in_review_ms: 1_800_000,
  approved_ms: 900_000,
  external_ms: 0,
  peel_threshold: 2,
});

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

export type TaskStallPrimaryAction = 'retry' | 'unblock' | 'defer' | 'inspect';

export interface TaskStallDiagnosis {
  readonly kind: StallKind;
  readonly tone: 'danger' | 'warn';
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

/** Resolved, UI-ready blocker explanation for a blocked or prerequisite-gated task. */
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

/** Normalized 3-part decision card projection shared by Global Needs You and tasks.detail. */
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

/** Resolved profile destination for an agent or human principal. */
export interface TaskProfileTarget {
  readonly kind: 'agent' | 'human';
  readonly id: string;
}

/** Canonical Workbench navigation patch for an agent or human profile. */
export interface TaskProfileRoute {
  readonly view: 'agents';
  readonly agent: string;
  readonly human: string;
  readonly focus: '';
}

/** Context used to classify bare `@mention` handles into agent vs human profiles. */
export interface TaskProfileContext {
  readonly viewerHandle?: string | undefined;
  readonly knownAgents?: ReadonlySet<string> | undefined;
  readonly knownHumans?: ReadonlySet<string> | undefined;
  readonly lookupKind?: ((handle: string) => 'agent' | 'human' | null) | undefined;
}

/** Optional live Store node/edge overlay supplying dispatched or working principals. */
export interface TaskPrincipalOverlay {
  readonly workingOn?: readonly string[] | undefined;
  readonly assignedTo?: readonly string[] | undefined;
  readonly reviewBy?: readonly string[] | undefined;
  readonly body?: Readonly<Record<string, unknown>> | null | undefined;
}

/** Concrete principals projected for a task (never collapsing fork/scoped/UUID IDs). */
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

const GENERIC_HUMAN_HANDLES: ReadonlySet<string> = new Set(['', 'human', 'owner', 'local', 'user', 'you']);
const SYNTHETIC_PRINCIPAL_RE = /^(?:system|store|unknown)$/i;
const NON_PROFILE_PREFIX_RE = /^(?:system|store|role|node|external):/i;
const NON_HUMAN_PREFIX_RE = /^(?:agent|role|system|store|node|external):/i;
const MENTION_LEAD_SRC = '(^|[^a-zA-Z0-9._%+/=:&?#@\\\\-])';
const MENTION_BODY_SRC =
  '((?:role|human|agent|external|system|store|node):[a-z0-9][a-z0-9._-]{0,127}|[a-z0-9][a-z0-9._-]{0,127})';
const MENTION_TAIL_SRC = '(?![a-zA-Z0-9._@-])';
const MENTION_RE_SRC = `${MENTION_LEAD_SRC}@${MENTION_BODY_SRC}${MENTION_TAIL_SRC}`;
const URL_PREFIX_RE = /(?:[a-z][a-z0-9+.-]*:\/\/|mailto:|www\.|waiting:)/i;
const TRAILING_MENTION_PUNCT_RE = /[.,;:!?)]+$/;

const VALID_STATUSES: ReadonlySet<TaskStatus> = new Set([
  'todo',
  'in_progress',
  'in_review',
  'approved',
  'needs_decision',
  'blocked',
  'done',
  'archived',
]);

const VALID_BLOCKED_KINDS: ReadonlySet<BlockedKind> = new Set([
  'dependency',
  'external',
  'parked',
  'owner',
]);

const VALID_ATTENTION_REASONS: ReadonlySet<AttentionReason> = new Set(ATTENTION_REASONS);
const VALID_STAGE_FILTERS: ReadonlySet<TaskStageFilter> = new Set([
  'queued', 'in_progress', 'in_review', 'merge_train', 'done', 'blocked',
]);
const KNOWN_AREA_SLUGS: ReadonlySet<string> = new Set([
  'agents', 'core', 'cron', 'docs', 'eval', 'feedback', 'flywheel', 'fs', 'gemini', 'imp',
  'knowledge', 'mobile', 'models', 'net', 'pulse', 'services', 'shell', 'skills', 'spawn',
  'specs', 'speech2text', 'store', 'swarm', 'tape', 'tasks', 'telemetry', 'turn', 'ui',
  'verifiers', 'workbench',
]);
const TOP_LEVEL_SCOPE_AREAS: ReadonlySet<string> = new Set([
  'agents', 'core', 'docs', 'eval', 'imp', 'mobile', 'skills', 'specs', 'ui', 'verifiers',
]);

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function asString(v: unknown): string | null {
  return typeof v === 'string' && v.trim().length > 0 ? v.trim() : null;
}

function asRefString(v: unknown): string | null {
  if (typeof v === 'number' && Number.isFinite(v)) return String(v);
  return asString(v);
}

const EMPTY_FROZEN_LIST: readonly never[] = Object.freeze([]);
const EMPTY_STR_LIST: readonly string[] = EMPTY_FROZEN_LIST;

function asStringList(v: unknown): readonly string[] {
  if (!Array.isArray(v) || v.length === 0) return EMPTY_STR_LIST;
  const out: string[] = [];
  for (let i = 0; i < v.length; i += 1) {
    const x: unknown = v[i];
    if (typeof x !== 'string') continue;
    const t = x.trim();
    if (t.length > 0) out.push(t);
  }
  return out.length > 0 ? Object.freeze(out) : EMPTY_STR_LIST;
}

function asFiniteNumber(v: unknown, fallback = 0): number {
  return typeof v === 'number' && Number.isFinite(v) ? v : fallback;
}

function asOptNumber(v: unknown): number | null {
  return typeof v === 'number' && Number.isFinite(v) ? v : null;
}

function asNonNegInt(v: unknown, fallback = 0): number {
  return typeof v === 'number' && Number.isFinite(v) && v >= 0 ? Math.floor(v) : fallback;
}

function parseCountsMap(obj: unknown): Readonly<Record<string, number>> {
  const out: Record<string, number> = Object.create(null) as Record<string, number>;
  if (!isRecord(obj)) return out;
  for (const [k, v] of Object.entries(obj)) {
    if (k !== '__proto__' && typeof v === 'number' && Number.isFinite(v)) out[k] = v;
  }
  return Object.freeze(out);
}

export function normalizeAttentionReason(raw: unknown): AttentionReason | null {
  if (typeof raw !== 'string') return null;
  const clean = raw.trim().toLowerCase() as AttentionReason;
  return VALID_ATTENTION_REASONS.has(clean) ? clean : null;
}

export function normalizeTaskStatus(raw: unknown): TaskStatus {
  if (typeof raw !== 'string') return 'todo';
  const clean = raw.trim().toLowerCase() as TaskStatus;
  return VALID_STATUSES.has(clean) ? clean : 'todo';
}

export function normalizeBlockedKind(raw: unknown): BlockedKind | null {
  if (typeof raw !== 'string') return null;
  const clean = raw.trim().toLowerCase() as BlockedKind;
  return VALID_BLOCKED_KINDS.has(clean) ? clean : null;
}

const RESOLUTION_BADGE_LABELS: Readonly<Record<TaskResolutionBadgeKind, string>> = Object.freeze({
  superseded: 'Superseded',
  already_shipped: 'Already shipped',
  duplicate: 'Duplicate',
});

/** Normalizes a canonical terminal-done resolution marker (`superseded`, `already_shipped`, `duplicate`). */
export function normalizeTaskResolutionBadge(raw: unknown): TaskResolutionBadgeKind | null {
  if (typeof raw !== 'string') return null;
  const clean = raw.trim().toLowerCase();
  if (clean === 'superseded' || clean === 'already_shipped' || clean === 'duplicate') return clean;
  return null;
}

/** Returns the human-readable badge label for a canonical terminal-done resolution, or `null`. */
export function taskResolutionLabel(raw: unknown): string | null {
  const kind = normalizeTaskResolutionBadge(raw);
  return kind ? RESOLUTION_BADGE_LABELS[kind] : null;
}

/** Resolves a `status:done` task's displayable resolution badge kind (never shown on non-done rows). */
export function doneTaskResolutionKind(
  task: Pick<TaskRow, 'status' | 'resolution' | 'superseded_by'>,
): TaskResolutionBadgeKind | null {
  if (task.status !== 'done') return null;
  return normalizeTaskResolutionBadge(task.resolution)
    ?? (normalizeTaskRefId(task.superseded_by) ? 'superseded' : null);
}

/** Normalizes an optional `superseded_by` task ID or `node:<id>` handle to a bare ID. */
export function normalizeTaskRefId(raw: unknown): string | null {
  const s = asString(raw);
  if (!s) return null;
  const bare = (s.startsWith('node:') ? s.slice(5) : s).trim();
  return bare.length > 0 ? bare : null;
}

export function isTerminalStatus(status: TaskStatus): boolean {
  return status === 'done' || status === 'archived';
}

/** Normalizes `[plugins.tasks].default_tab` (`auto`, `attention`, `pipeline`, unknown -> `global`). */
export function normalizeDefaultTabSetting(raw: unknown): TaskDefaultTabSetting {
  return typeof raw === 'string' && raw.trim().toLowerCase() === 'explore' ? 'explore' : 'global';
}

/** Normalizes URL `tab` param: empty stays `''`, `explore` -> `explore`, legacy/unknown -> `global`. */
export function normalizeTaskTabParam(raw: unknown): TaskTab | '' {
  if (typeof raw !== 'string') return '';
  const clean = raw.trim().toLowerCase();
  if (!clean) return '';
  return clean === 'explore' ? 'explore' : 'global';
}

export function isBatchFocus(focus: string | null | undefined): boolean {
  return typeof focus === 'string' && focus.trim().toLowerCase().startsWith('batch:');
}

export function parseBatchFocusId(focus: string | null | undefined): string {
  if (!isBatchFocus(focus)) return '';
  return focus!.trim().slice('batch:'.length).trim();
}

/**
 * Resolves the initial active tab (`Global` | `Explore`, `specs/tasks.md` §7):
 * - Explicit `paramTab` wins (after mapping legacy `attention`/`pipeline`/unknown -> `global`).
 * - Empty `paramTab` with a non-`batch:` `focus` opens `explore`.
 * - Otherwise uses `defaultTab` (or `summary.defaultTab`), defaulting to `global`.
 */
export function resolveInitialTasksTab(
  paramTab: string | undefined,
  defaultTab: string | null | undefined,
  summary?: { readonly defaultTab?: TaskDefaultTabSetting | null } | null,
  focus?: string | null,
): TaskTab {
  const normParam = normalizeTaskTabParam(paramTab);
  if (normParam) return normParam;
  if (typeof focus === 'string' && focus.trim().length > 0 && !isBatchFocus(focus)) return 'explore';
  if (defaultTab && defaultTab.trim().length > 0) return normalizeDefaultTabSetting(defaultTab);
  if (summary?.defaultTab) return normalizeDefaultTabSetting(summary.defaultTab);
  return 'global';
}

export function parseTaskFilterTokens(raw: string | null | undefined): ParsedTaskFilterTokens {
  let needsYou = false;
  const reasons = new Set<AttentionReason>();
  let owner = '';
  let role = '';
  let completed = false;
  let batch = '';
  let stage: TaskStageFilter | '' = '';
  for (const part of (raw ?? '').split(',')) {
    const t = part.trim();
    if (!t) continue;
    const lc = t.toLowerCase();
    if (lc === 'needs_you') needsYou = true;
    else if (lc === 'completed') completed = true;
    else if (lc === 'waiting_on_me') {
      reasons.add('decision');
      reasons.add('review');
    } else if (lc.startsWith('reason:')) {
      const r = normalizeAttentionReason(lc.slice(7));
      if (r) reasons.add(r);
    } else if (lc.startsWith('owner:')) {
      owner = lc.slice(6).trim();
    } else if (lc.startsWith('role:')) {
      role = lc.slice(5).trim();
    } else if (lc.startsWith('batch:')) {
      batch = t.slice(6).trim();
    } else if (lc.startsWith('stage:')) {
      const st = lc.slice(6).trim() as TaskStageFilter;
      if (VALID_STAGE_FILTERS.has(st)) stage = st;
    }
  }
  return Object.freeze({
    needsYou,
    reasons: Object.freeze(ATTENTION_REASONS.filter((r) => reasons.has(r))),
    owner,
    role,
    completed,
    batch,
    stage,
  });
}

export function serializeTaskFilterTokens(tokens: Partial<ParsedTaskFilterTokens>): string {
  const out: string[] = [];
  if (tokens.needsYou) out.push('needs_you');
  const seen = new Set(tokens.reasons ?? []);
  for (const r of ATTENTION_REASONS) {
    if (seen.has(r)) out.push(`reason:${r}`);
  }
  if (tokens.owner?.trim()) out.push(`owner:${tokens.owner.trim().toLowerCase()}`);
  if (tokens.role?.trim()) out.push(`role:${tokens.role.trim().toLowerCase().replace(/^role:/, '')}`);
  if (tokens.batch?.trim()) out.push(`batch:${tokens.batch.trim().replace(/^batch:/i, '')}`);
  if (tokens.stage) out.push(`stage:${tokens.stage}`);
  if (tokens.completed) out.push('completed');
  return out.join(',');
}

export function parseTasksBoardParams(raw: Readonly<Record<string, unknown>>): TasksBoardRouteParams {
  const str = (k: string): string => (typeof raw[k] === 'string' ? raw[k].trim() : '');
  const rawTab = str('tab').toLowerCase();
  const tab = normalizeTaskTabParam(rawTab);
  const rawScope = str('scope');
  const rawStatus = str('status').toLowerCase();
  const needsTabRedirect = rawTab.length > 0 && rawTab !== tab;
  return Object.freeze({
    tab,
    focus: str('focus'),
    scope: rawScope.toLowerCase() === 'all' ? '' : rawScope,
    status: rawStatus === 'all' ? '' : rawStatus,
    filter: serializeTaskFilterTokens(parseTaskFilterTokens(str('filter'))),
    q: typeof raw['q'] === 'string' ? raw['q'] : '',
    task: str('task'),
    ...(needsTabRedirect ? { needsTabRedirect: true } : {}),
  });
}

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

export function buildTasksListUrl(opts: TasksListQueryOptions = {}): string {
  const params = new URLSearchParams();
  if (opts.view) params.set('view', opts.view);
  if (opts.focus) params.set('focus', opts.focus);
  if (opts.scope) params.set('scope', opts.scope);
  if (opts.area) params.set('area', opts.area);
  if (opts.attentionReason) params.set('attention_reason', opts.attentionReason);
  if (opts.owner) params.set('owner', opts.owner);
  if (opts.role) params.set('role', opts.role);
  if (opts.batchId) params.set('batch_id', opts.batchId);
  if (opts.status) params.set('status', opts.status);
  if (opts.channel) params.set('channel', opts.channel);
  if (opts.tag) params.set('tag', opts.tag);
  if (opts.q && opts.q.trim()) params.set('q', opts.q.trim());
  if (opts.includeCompleted !== undefined) params.set('include_completed', opts.includeCompleted ? 'true' : 'false');
  if (opts.includeArchived !== undefined) params.set('include_archived', opts.includeArchived ? 'true' : 'false');
  if (opts.includeProposals !== undefined) params.set('include_proposals', opts.includeProposals ? 'true' : 'false');
  if (opts.limit !== undefined) params.set('limit', String(opts.limit));
  if (opts.cursorTs != null && opts.cursorId) {
    params.set('cursor_ts', String(opts.cursorTs));
    params.set('cursor_id', opts.cursorId);
  }
  const cleanStore = (opts.storeId ?? '').trim();
  if (cleanStore && cleanStore !== 'default') params.set('store_id', cleanStore);
  const qs = params.toString();
  return qs ? `${TASKS_LIST_PATH}?${qs}` : TASKS_LIST_PATH;
}

export function buildTasksMutationUrl(path: string, storeId?: string): string {
  const clean = (storeId ?? '').trim();
  if (!clean || clean === 'default') return path;
  const sep = path.includes('?') ? '&' : '?';
  return `${path}${sep}store_id=${encodeURIComponent(clean)}`;
}

function inferWaitingKindFromTarget(target: string): TaskWaitingEntry['kind'] | null {
  const s = stripAt(target);
  if (/^agent:/i.test(s)) return 'agent';
  if (/^human:/i.test(s)) return 'human';
  if (/^role:/i.test(s)) return 'role';
  if (/^external:/i.test(s)) return 'external';
  return null;
}

/** Resolves a waiting entry's effective kind, honoring explicit `human:`/`agent:`/`role:`/`external:` prefixes. */
export function resolveWaitingEntryKind(entry: TaskWaitingEntry): TaskWaitingEntry['kind'] {
  if (entry.kind === 'external') return 'external';
  return inferWaitingKindFromTarget(entry.target) ?? entry.kind;
}

function parseWaitingEntries(raw: unknown): readonly TaskWaitingEntry[] {
  if (!Array.isArray(raw) || raw.length === 0) return EMPTY_FROZEN_LIST;
  const out: TaskWaitingEntry[] = [];
  for (const item of raw) {
    if (!isRecord(item)) continue;
    const target = asString(item['wait_target']) ?? asString(item['target']) ?? asString(item['id']) ?? '';
    if (!target) continue;
    const rawKind = asString(item['kind'])?.toLowerCase();
    const kind: TaskWaitingEntry['kind'] =
      rawKind === 'human' || rawKind === 'agent' || rawKind === 'role' || rawKind === 'external'
        ? rawKind
        : (inferWaitingKindFromTarget(target) ?? 'human');
    const label = asString(item['label']) ?? undefined;
    const since_ms = typeof item['since_ms'] === 'number' && Number.isFinite(item['since_ms']) ? item['since_ms'] : null;
    out.push(Object.freeze({ kind, target, ...(label ? { label } : {}), since_ms }));
  }
  return Object.freeze(out);
}

function parseRollup(raw: unknown): TaskRollup | null {
  if (!isRecord(raw)) return null;
  const parseCounts = (obj: unknown): Readonly<Record<string, number>> => {
    const out: Record<string, number> = Object.create(null) as Record<string, number>;
    if (!isRecord(obj)) return out;
    for (const [k, v] of Object.entries(obj)) {
      if (k !== '__proto__' && typeof v === 'number' && Number.isFinite(v)) out[k] = v;
    }
    return Object.freeze(out);
  };
  const frontierRaw = Array.isArray(raw['frontier']) ? raw['frontier'] : [];
  const frontier: TaskFrontierItem[] = [];
  for (const f of frontierRaw) {
    if (!isRecord(f)) continue;
    const id = asString(f['id']);
    const title = asString(f['title']) ?? id;
    if (!id || !title) continue;
    frontier.push(
      Object.freeze({
        id,
        title,
        status: normalizeTaskStatus(f['status']),
        active_form: asString(f['active_form']),
      }),
    );
  }
  return Object.freeze({
    direct_counts: parseCounts(raw['direct_counts']),
    leaf_counts: parseCounts(raw['leaf_counts']),
    leaf_done: asFiniteNumber(raw['leaf_done'], 0),
    leaf_total: asFiniteNumber(raw['leaf_total'], 0),
    active_leaves: asFiniteNumber(raw['active_leaves'], 0),
    live: Boolean(raw['live']),
    own_decision: Boolean(raw['own_decision']),
    descendant_decisions: asFiniteNumber(raw['descendant_decisions'], 0),
    frontier: Object.freeze(frontier),
  });
}

/** Document event emitted by `tasks.detail` to share the active task's resolved discussion thread ID with Workbench. */
export const WORKBENCH_TASK_TARGET_EVENT = 'imp-workbench-task-target' as const;

function parseDecision(raw: unknown): TaskDecision | null {
  if (!isRecord(raw)) return null;
  const id = asString(raw['id']) ?? '';
  const whyBlocked = asString(raw['why_blocked']);
  const question = asString(raw['question']) ?? whyBlocked ?? '';
  if (!id && !question && !whyBlocked) return null;
  const recommendation = asString(raw['recommendation']);
  const decider = asString(raw['decider']);
  const messageId = asString(raw['message_id']);
  return Object.freeze({
    id,
    kind: asString(raw['kind']) ?? 'question',
    question,
    ...(whyBlocked ? { why_blocked: whyBlocked } : {}),
    options: Object.freeze([...asStringList(raw['options'])]),
    ...(recommendation ? { recommendation } : {}),
    ...(decider ? { decider } : {}),
    requested_by: asString(raw['requested_by']) ?? '',
    requested_at_ms: asFiniteNumber(raw['requested_at_ms'], 0),
    ...(raw['resume_status'] ? { resume_status: normalizeTaskStatus(raw['resume_status']) } : {}),
    ...(messageId ? { message_id: messageId } : {}),
    inbox_id: asString(raw['inbox_id']),
  });
}

function normDecisionToken(s: string): string {
  return s.trim().replace(/\s+/g, ' ').toLowerCase();
}

/** Returns the index of the option unambiguously matching `recommendation`, or `-1`. */
export function matchRecommendedOptionIndex(
  options: readonly string[],
  recommendation: string | null | undefined,
): number {
  const rec = recommendation ? normDecisionToken(recommendation) : '';
  if (!rec || options.length === 0) return -1;
  let exactIdx = -1;
  let bestPrefixIdx = -1;
  let bestPrefixLen = 0;
  let prefixTie = false;
  for (let i = 0; i < options.length; i += 1) {
    const opt = normDecisionToken(options[i] ?? '');
    if (!opt) continue;
    if (opt === rec) {
      if (exactIdx >= 0) return -1;
      exactIdx = i;
      continue;
    }
    if (rec.startsWith(opt)) {
      const rest = rec.slice(opt.length);
      if (/^(?:[:.,;!]|\s+(?:[\u2014\u2013\-:(]|because\b))/.test(rest)) {
        if (opt.length > bestPrefixLen) {
          bestPrefixIdx = i;
          bestPrefixLen = opt.length;
          prefixTie = false;
        } else if (opt.length === bestPrefixLen) {
          prefixTie = true;
        }
      }
    }
  }
  if (exactIdx >= 0) return exactIdx;
  return prefixTie ? -1 : bestPrefixIdx;
}

/** Projects a normalized 3-part decision card (`why_blocked`, `options[]`, `recommendation`). */
export function resolveTaskDecisionCard(input: {
  readonly question?: string | null | undefined;
  readonly why_blocked?: string | null | undefined;
  readonly options?: readonly string[] | undefined;
  readonly recommendation?: string | null | undefined;
  readonly decider?: string | null | undefined;
  readonly fallbackAsk?: string | null | undefined;
  readonly fallbackWhyBlocked?: string | null | undefined;
}): TaskDecisionCard {
  const rawQ = input.question?.trim() || '';
  const rawRec = input.recommendation?.trim() || null;
  const rawWhy = input.why_blocked?.trim()
    || (rawRec ? (input.fallbackWhyBlocked?.trim() || '') : '')
    || null;
  const options = Object.freeze((input.options ?? []).map((o) => o.trim()).filter((o) => o.length > 0));
  const question = rawQ || rawWhy || input.fallbackAsk?.trim() || 'Reply to unblock this task.';
  const whyBlocked = rawWhy;
  const decider = input.decider?.trim() || null;
  const structured = Boolean(whyBlocked || rawRec);
  return Object.freeze({
    question,
    whyBlocked,
    options,
    recommendation: rawRec,
    recommendedIndex: matchRecommendedOptionIndex(options, rawRec),
    decider,
    structured,
  });
}

/** Resolves a task's human-facing discussion thread ID, excluding a mirrored `activity_thread_id`. */
export function resolveTaskDiscussionThreadId(task: {
  readonly discussion_thread_id?: string | null;
  readonly activity_thread_id?: string | null;
  readonly thread_id?: string | null;
  readonly origin_thread_id?: string | null;
}): string | null {
  const disc = task.discussion_thread_id?.trim() || '';
  if (disc) return disc;
  const act = task.activity_thread_id?.trim() || '';
  const tid = task.thread_id?.trim() || '';
  if (tid && tid !== act) return tid;
  const orig = task.origin_thread_id?.trim() || '';
  return orig || null;
}

/** Splits `derived_from` origins into the pinned primary origin and secondary "Also linked from" entries. */
export function partitionTaskOrigins(
  origins: readonly TaskOriginEntry[],
  originMessageId?: string | null,
): { readonly primary: TaskOriginEntry | null; readonly alsoLinked: readonly TaskOriginEntry[] } {
  if (origins.length === 0) return { primary: null, alsoLinked: [] };
  const want = originMessageId?.trim().replace(/^node:/, '') ?? '';
  const idx = want ? origins.findIndex((o) => o.id === want || o.handle === `node:${want}`) : 0;
  const primaryIdx = idx >= 0 ? idx : 0;
  const primary = origins[primaryIdx] ?? null;
  const alsoLinked = origins.filter((_, i) => i !== primaryIdx);
  return { primary, alsoLinked };
}

/**
 * Scopes inline discussion messages for `taskId`.
 * In `1:N` shared threads, keeps only `body.node_id === taskId` plus origin messages (or the thread
 * root when no origin ID is known). In `0:1` / `1:1` threads, keeps unscoped Chat replies too while
 * still filtering out messages explicitly tagged with another task's `node_id`.
 */
export function scopeTaskThreadMessages(
  messages: readonly TaskThreadMessage[],
  opts: {
    readonly taskId: string;
    readonly threadId?: string | null | undefined;
    readonly originMessageId?: string | null | undefined;
    readonly originIds?: readonly string[] | undefined;
    readonly sharedThread?: boolean | undefined;
  },
): readonly TaskThreadMessage[] {
  const origins = new Set<string>();
  const primary = opts.originMessageId?.trim().replace(/^node:/, '');
  if (primary) origins.add(primary);
  for (const raw of opts.originIds ?? []) {
    const clean = raw.trim().replace(/^node:/, '');
    if (clean) origins.add(clean);
  }
  const tid = opts.threadId?.trim() || '';
  const shared = opts.sharedThread === true;
  return messages.filter((m) => {
    const nid = m.node_id?.trim() || '';
    if (nid === opts.taskId) return true;
    if (origins.has(m.id)) return true;
    if (shared) return origins.size === 0 && tid.length > 0 && m.id === tid;
    if (tid.length > 0 && m.id === tid) return true;
    return nid.length === 0;
  });
}

function parsePrereqEntries(raw: unknown): readonly TaskPrereqEntry[] {
  if (!Array.isArray(raw) || raw.length === 0) return EMPTY_FROZEN_LIST;
  const out: TaskPrereqEntry[] = [];
  for (const p of raw) {
    if (!isRecord(p)) continue;
    const pid = asString(p['id']);
    if (!pid) continue;
    const exists = p['exists'] !== false;
    const deleted = Boolean(p['deleted']);
    const status = p['status'] !== undefined && p['status'] !== null ? normalizeTaskStatus(p['status']) : null;
    const stateStr = asString(p['state']);
    const resolved =
      typeof p['resolved'] === 'boolean'
        ? p['resolved']
        : stateStr !== null
          ? stateStr === 'done'
          : status === 'done';
    out.push(
      Object.freeze({
        id: pid,
        exists,
        deleted,
        title: asString(p['title']),
        status,
        resolved,
        stub: asString(p['stub']),
      }),
    );
  }
  return Object.freeze(out);
}

function parseStallInfo(raw: unknown): TaskStallInfo | null {
  if (!isRecord(raw)) return null;
  const stage = asString(raw['stage']);
  const label = asString(raw['label']);
  const cause = asString(raw['cause']);
  const count = asOptNumber(raw['count']);
  const limit = asOptNumber(raw['limit']);
  const slaMs = asOptNumber(raw['sla_ms']);
  const conflicts = asStringList(raw['conflict_files']);
  const actor = asString(raw['actor']);
  const stRaw = asString(raw['actor_state']);
  const actorState: StallActorState | null =
    stRaw === 'working' || stRaw === 'idle' || stRaw === 'stale' || stRaw === 'offline' ? stRaw : null;
  const actorTool = asString(raw['actor_tool']);
  const actorLastSeen = asOptNumber(raw['actor_last_seen_ms']);
  return Object.freeze({
    ...(stage ? { stage } : {}),
    ...(label ? { label } : {}),
    ...(cause ? { cause } : {}),
    ...(count !== null && count > 0 ? { count: Math.floor(count) } : {}),
    ...(limit !== null && limit > 0 ? { limit: Math.floor(limit) } : {}),
    ...(slaMs !== null && slaMs > 0 ? { sla_ms: Math.floor(slaMs) } : {}),
    ...(raw['circuit_open'] === true ? { circuit_open: true } : {}),
    ...(conflicts.length > 0 ? { conflict_files: Object.freeze([...conflicts]) } : {}),
    ...(actor ? { actor } : {}),
    ...(actorState ? { actor_state: actorState } : {}),
    ...(actorTool ? { actor_tool: actorTool } : {}),
    ...(actorLastSeen !== null && actorLastSeen > 0 ? { actor_last_seen_ms: actorLastSeen } : {}),
  });
}

function parseAttention(raw: unknown): TaskAttention | null {
  if (!isRecord(raw)) return null;
  const reason = normalizeAttentionReason(raw['reason']);
  if (!reason) return null;
  const sk = asString(raw['stall_kind']);
  const stall_kind: StallKind | null =
    sk === 'retry_capped' || sk === 'conflict_peeled' || sk === 'idle_past_sla' ? sk : null;
  const stall = parseStallInfo(raw['stall']);
  return Object.freeze({
    reason,
    ask: asString(raw['ask']) ?? '',
    unblocks_count: asNonNegInt(raw['unblocks_count'], 0),
    since_ms: asFiniteNumber(raw['since_ms'], 0),
    ...(stall_kind ? { stall_kind } : {}),
    ...(stall ? { stall } : {}),
    inline_actions: asStringList(raw['inline_actions']),
  });
}

function parseReviewView(raw: unknown): TaskReviewView | null {
  if (!isRecord(raw)) return null;
  return Object.freeze({
    reviewers: asStringList(raw['reviewers']),
    round: Math.max(1, asNonNegInt(raw['round'], 1)),
    approvals: asNonNegInt(raw['approvals'], 0),
    required_approvals: Math.max(1, asNonNegInt(raw['required_approvals'], 1)),
  });
}

function parseChangeView(raw: unknown): TaskChangeView | null {
  if (!isRecord(raw)) return null;
  const dsRaw = isRecord(raw['diff_stat']) ? raw['diff_stat'] : null;
  const diff_stat: TaskDiffStat | null = dsRaw
    ? Object.freeze({
        additions: asNonNegInt(dsRaw['additions'], 0),
        deletions: asNonNegInt(dsRaw['deletions'], 0),
        files: asOptNumber(dsRaw['files']),
      })
    : null;
  return Object.freeze({
    pending_change: asRefString(raw['pending_change']),
    submitted_change: asRefString(raw['submitted_change']),
    promoted_rev: asRefString(raw['promoted_rev']),
    state: asString(raw['state']),
    batch_id: asRefString(raw['batch_id']),
    batch_phase: asString(raw['batch_phase']),
    batch_tier: asString(raw['batch_tier']),
    peel_count: asOptNumber(raw['peel_count']),
    conflict_files: asStringList(raw['conflict_files']),
    diff_stat,
    review_url: asString(raw['review_url']),
  });
}

function parseEdgesView(raw: unknown): TaskEdgesView | null {
  if (!isRecord(raw)) return null;
  return Object.freeze({
    parent_id: asString(raw['parent_id']),
    child_ids: asStringList(raw['child_ids']),
    depends_on: asStringList(raw['depends_on']),
    unblocks: asStringList(raw['unblocks']),
    derived_from: asStringList(raw['derived_from']),
    relates_to: asStringList(raw['relates_to']),
    assigned_to: asStringList(raw['assigned_to']),
    review_by: asStringList(raw['review_by']),
    working_on: asStringList(raw['working_on']),
  });
}

export function parseNeedsYouCounts(raw: unknown): NeedsYouCounts | null {
  if (!isRecord(raw)) return null;
  const decision = asNonNegInt(raw['decision'], 0);
  const review = asNonNegInt(raw['review'], 0);
  const triage = asNonNegInt(raw['triage'], 0);
  const stalled = asNonNegInt(raw['stalled'], 0);
  return Object.freeze({
    total: asNonNegInt(raw['total'], decision + review + triage + stalled),
    decision,
    review,
    triage,
    stalled,
  });
}

export function parseStageCounts(raw: unknown): StageCounts | null {
  if (!isRecord(raw)) return null;
  return Object.freeze({
    blocked: asNonNegInt(raw['blocked'], 0),
    in_progress: asNonNegInt(raw['in_progress'], 0),
    in_review: asNonNegInt(raw['in_review'], 0),
    approved: asNonNegInt(raw['approved'], 0),
    todo: asNonNegInt(raw['todo'], 0),
    done: asNonNegInt(raw['done'], 0),
  });
}

export function parseMergeTrainSummary(raw: unknown): MergeTrainSummary | null {
  if (!isRecord(raw)) return null;
  const batches: MergeTrainBatch[] = [];
  if (Array.isArray(raw['batches'])) {
    for (const b of raw['batches']) {
      if (!isRecord(b)) continue;
      const batch_id = asRefString(b['batch_id']);
      if (!batch_id) continue;
      const task_ids = Object.freeze([...asStringList(b['task_ids'])]);
      batches.push(
        Object.freeze({
          batch_id,
          phase: asString(b['phase']) ?? 'assembling/verifying',
          tier: asString(b['tier']),
          task_ids,
          count: asNonNegInt(b['count'], task_ids.length),
          base_rev: asRefString(b['base_rev']),
          target_rev: asRefString(b['target_rev']),
          started_at_ms: asFiniteNumber(b['started_at_ms'], 0),
        }),
      );
    }
  }
  const unbatched_count = asNonNegInt(raw['unbatched_count'], 0);
  const batchedSum = batches.reduce((acc, b) => acc + b.count, 0);
  return Object.freeze({
    in_train_count: asNonNegInt(raw['in_train_count'], batchedSum + unbatched_count),
    unbatched_count,
    batches: Object.freeze(batches),
  });
}

const TRIAGE_VIEW_ID_RE = /^[a-z][a-z0-9_-]{0,31}$/;
const TRIAGE_RESERVED_PARAMS = new Set(['view', 'replace', '__proto__', 'constructor', 'prototype']);

/** Validates an external triage source URL strictly as credential-free `https://`. */
export function isSafeTriageHttpsUrl(raw: string | null | undefined): raw is string {
  if (typeof raw !== 'string') return false;
  const s = raw.trim();
  if (!s.startsWith('https://') || s.length > 2048 || !isSafeUrl(s)) return false;
  if (/[\s\u0000-\u001f\u007f]/.test(s)) return false;
  const host = s.slice('https://'.length).split(/[/?#]/, 1)[0] ?? '';
  return host.length > 0 && !host.includes('@');
}

function parseTriageContext(raw: unknown, trusted: boolean): TaskTriageContext | null {
  if (!isRecord(raw)) return null;
  const findings: TaskTriageFinding[] = [];
  if (Array.isArray(raw['findings'])) {
    for (const f of raw['findings'].slice(0, 12)) {
      if (!isRecord(f)) continue;
      const summary = asString(f['summary']);
      if (!summary) continue;
      findings.push(Object.freeze({
        summary,
        location: asString(f['location']),
        detail: asString(f['detail']),
      }));
    }
  }
  const related_tasks: TaskTriageRelatedTask[] = [];
  if (trusted && Array.isArray(raw['related_tasks'])) {
    for (const rt of raw['related_tasks'].slice(0, 16)) {
      if (!isRecord(rt)) continue;
      const id = asString(rt['id']);
      if (!id) continue;
      const rawStatus = asString(rt['status']);
      const status = rawStatus && VALID_STATUSES.has(rawStatus.toLowerCase() as TaskStatus)
        ? (rawStatus.toLowerCase() as TaskStatus)
        : null;
      related_tasks.push(Object.freeze({
        id,
        exists: Boolean(rt['exists']),
        title: asString(rt['title']),
        status,
      }));
    }
  }
  const related_links: TaskTriageLink[] = [];
  if (Array.isArray(raw['related_links'])) {
    for (const lk of raw['related_links'].slice(0, 4)) {
      if (!isRecord(lk)) continue;
      const label = asString(lk['label']);
      const view = asString(lk['view']);
      if (!label || !view || !TRIAGE_VIEW_ID_RE.test(view)) continue;
      const params: Record<string, string> = Object.create(null) as Record<string, string>;
      if (isRecord(lk['params'])) {
        for (const [k, v] of Object.entries(lk['params'])) {
          if (!TRIAGE_VIEW_ID_RE.test(k) || TRIAGE_RESERVED_PARAMS.has(k)) continue;
          if (typeof v !== 'string' || v.length > 256 || /[\u0000-\u001f\u007f]/.test(v)) continue;
          params[k] = v;
        }
      }
      related_links.push(Object.freeze({
        label,
        view,
        params: Object.freeze(params),
        plugin: asString(lk['plugin']),
      }));
    }
  }
  const rawCount = asOptNumber(raw['finding_count']);
  const rawOcc = asOptNumber(raw['occurrence']);
  const rawSeen = asOptNumber(raw['last_seen_at']);
  return Object.freeze({
    kind_label: asString(raw['kind_label']),
    source_label: asString(raw['source_label']),
    source_description: asString(raw['source_description']),
    automated: trusted && raw['automated'] === true,
    blocks_landing: typeof raw['blocks_landing'] === 'boolean' ? raw['blocks_landing'] : null,
    rule_id: asString(raw['rule_id']),
    rule_label: asString(raw['rule_label']),
    severity: asString(raw['severity']),
    headline: asString(raw['headline']),
    summary: asString(raw['summary']),
    why_it_matters: asString(raw['why_it_matters']),
    recommendation: asString(raw['recommendation']),
    caveat: asString(raw['caveat']),
    scope_label: asString(raw['scope_label']),
    finding_count: rawCount !== null && rawCount >= 0 ? Math.floor(rawCount) : null,
    occurrence: rawOcc !== null && rawOcc >= 1 ? Math.floor(rawOcc) : null,
    findings: Object.freeze(findings),
    detail: asString(raw['detail']),
    file_scopes: Object.freeze(asStringList(raw['file_scopes']).slice(0, 12)),
    related_tasks: Object.freeze(related_tasks),
    related_links: Object.freeze(related_links),
    re_triage_reason: asString(raw['re_triage_reason']),
    last_seen_at: rawSeen !== null && rawSeen > 0 ? rawSeen : null,
    accept_hint: asString(raw['accept_hint']),
    reject_hint: asString(raw['reject_hint']),
  });
}

function parseTriageItem(raw: unknown): TaskTriageItem | null {
  if (!isRecord(raw)) return null;
  const id = asString(raw['id']);
  if (!id) return null;
  const title = asString(raw['title']) ?? id;
  const trusted = Boolean(raw['trusted']);
  const rawUrl = asString(raw['url']);
  const context = parseTriageContext(raw['context'], trusted);
  return Object.freeze({
    id,
    title,
    ask: asString(raw['ask']) ?? title,
    source: asString(raw['source']) ?? 'external',
    kind: asString(raw['kind']) ?? 'issue',
    author: asString(raw['author']),
    trusted,
    priority: Math.max(0, Math.min(4, Math.floor(asFiniteNumber(raw['priority'], 2)))),
    areas: Object.freeze([...asStringList(raw['areas'])]),
    url: isSafeTriageHttpsUrl(rawUrl) ? rawUrl.trim() : null,
    action_path: asString(raw['action_path']),
    expected_revision: asString(raw['expected_revision']),
    updated_at: asFiniteNumber(raw['updated_at'], 0),
    ...(context ? { context } : {}),
  });
}

function parseInboxItem(raw: unknown): TaskInboxItem | null {
  if (!isRecord(raw)) return null;
  const id = asString(raw['id']);
  if (!id) return null;
  const reason = raw['reason'] === 'review' ? 'review' : 'decision';
  const ask = asString(raw['ask']) ?? asString(raw['title']) ?? 'Pending request';
  const whyBlocked = asString(raw['why_blocked']);
  const recommendation = asString(raw['recommendation']);
  return Object.freeze({
    id,
    reason,
    kind: asString(raw['kind']) ?? 'input_request',
    title: asString(raw['title']) ?? ask,
    ask,
    ...(whyBlocked ? { why_blocked: whyBlocked } : {}),
    options: Object.freeze([...asStringList(raw['options'])]),
    ...(recommendation ? { recommendation } : {}),
    requester: asString(raw['requester']) ?? '',
    since_ms: asFiniteNumber(raw['since_ms'], 0),
    one_way: Boolean(raw['one_way']),
  });
}

function isUnsafeApprovalCodePoint(cp: number): boolean {
  return (
    cp <= 0x1f ||
    (cp >= 0x7f && cp <= 0x9f) ||
    cp === 0x00ad ||
    cp === 0x061c ||
    (cp >= 0x200b && cp <= 0x200f) ||
    (cp >= 0x2028 && cp <= 0x202e) ||
    (cp >= 0x2060 && cp <= 0x206f) ||
    cp === 0xfeff ||
    (cp >= 0xe0000 && cp <= 0xe007f)
  );
}

/** Escapes ASCII control, Unicode bidi, and invisible format characters for safe textContent display. */
export function escapeTaskApprovalText(raw: string): string {
  if (!raw) return '';
  let out = '';
  let dirty = false;
  for (const ch of raw) {
    const cp = ch.codePointAt(0);
    if (cp === undefined || !isUnsafeApprovalCodePoint(cp)) {
      out += ch;
      continue;
    }
    dirty = true;
    if (cp === 0x09) out += '\\t';
    else if (cp === 0x0a) out += '\\n';
    else if (cp === 0x0d) out += '\\r';
    else out += `\\u{${cp.toString(16).toUpperCase()}}`;
  }
  return dirty ? out : raw;
}

export function isNetTaskApproval(ap: Pick<TaskPendingApproval, 'action' | 'scope' | 'domain'>): boolean {
  if (ap.action?.toLowerCase() === 'net') return true;
  if (ap.scope && ap.scope.toLowerCase().startsWith('net:')) return true;
  return Boolean(ap.domain);
}

export function formatTaskApprovalTtl(ttlSecs: number | null | undefined, isNet: boolean): string {
  const raw = typeof ttlSecs === 'number' && Number.isFinite(ttlSecs)
    ? Math.floor(ttlSecs)
    : TASKS_DEFAULT_APPROVAL_TTL_SECS;
  const clamped = isNet ? Math.min(TASKS_MAX_NET_APPROVAL_TTL_SECS, Math.max(1, raw)) : Math.max(1, raw);
  return formatDuration(clamped * 1000, { maxDecimals: 0 });
}

export function taskApprovalSubject(ap: TaskPendingApproval): string {
  if (isNetTaskApproval(ap)) {
    const scopeNet = ap.scope && ap.scope.toLowerCase().startsWith('net:') ? ap.scope.slice(4).trim() : '';
    return ap.domain ?? ap.target ?? (scopeNet || ap.tool || 'network');
  }
  return ap.target ?? ap.scope ?? ap.tool ?? 'tool';
}

export function isApprovalOnlyAttention(att: TaskAttention | null | undefined): boolean {
  if (!att || att.reason !== 'decision') return false;
  const acts = att.inline_actions;
  return acts.length === 3 && acts.includes('allow_once') && acts.includes('allow_session') && acts.includes('deny');
}

export function parseTaskPendingApproval(raw: unknown): TaskPendingApproval | null {
  if (!isRecord(raw)) return null;
  const id = asString(raw['id']) ?? asString(raw['inbox_node_id']) ?? asString(raw['node_id']);
  if (!id) return null;
  const kind = (asString(raw['inbox_kind']) ?? asString(raw['kind']) ?? TASKS_TOOL_ACCESS_KIND).toLowerCase();
  if (kind !== TASKS_TOOL_ACCESS_KIND) return null;
  const status = (asString(raw['status']) ?? 'pending').toLowerCase();
  const scope = asString(raw['scope']);
  const scopeNet = scope && scope.toLowerCase().startsWith('net:') ? scope.slice(4).trim() : '';
  const action = asString(raw['action'])?.toLowerCase() ?? (scopeNet ? 'net' : null);
  const target = asString(raw['target']);
  const domain = asString(raw['domain']) ?? (action === 'net' ? (scopeNet || target) : null);
  const rawTtl = asOptNumber(raw['ttl_secs']);
  const ttl_secs = rawTtl !== null && rawTtl >= 0 ? Math.trunc(rawTtl) : null;
  return Object.freeze({
    id,
    node_version: Math.max(0, Math.trunc(asFiniteNumber(raw['node_version'], 0))),
    status,
    agent: asString(raw['agent']) ?? asString(raw['principal']) ?? asString(raw['requester']) ?? 'agent',
    tool: asString(raw['tool']),
    scope,
    action,
    target,
    domain,
    command: asString(raw['command']),
    reason: asString(raw['reason']) ?? asString(raw['prompt']) ?? asString(raw['ask']) ?? '',
    ttl_secs,
    task_id: asString(raw['task_id']),
    task_title: asString(raw['task_title']),
    updated_ms: asFiniteNumber(raw['updated_ms'] ?? raw['since_ms'], 0),
  });
}

function parseWorkstream(raw: unknown): WorkstreamView | null {
  if (!isRecord(raw)) return null;
  const id = asString(raw['id']);
  if (!id) return null;
  const rk = asString(raw['kind']);
  const kind: WorkstreamKind =
    rk === 'container' || rk === 'thread' || rk === 'chain' || rk === 'standalone' ? rk : 'standalone';
  const cbRaw = isRecord(raw['critical_blocker']) ? raw['critical_blocker'] : null;
  const cbId = cbRaw ? asString(cbRaw['task_id']) : null;
  const critical_blocker: CriticalBlockerView | null = cbRaw && cbId
    ? Object.freeze({
        task_id: cbId,
        title: asString(cbRaw['title']) ?? cbId,
        status: cbRaw['status'] != null ? normalizeTaskStatus(cbRaw['status']) : null,
        attention_reason: normalizeAttentionReason(cbRaw['attention_reason']),
        unblocks_count: asNonNegInt(cbRaw['unblocks_count'], 0),
        chain_len: asNonNegInt(cbRaw['chain_len'], 1),
        external: Boolean(cbRaw['external']),
        missing: Boolean(cbRaw['missing']),
      })
    : null;
  const otRaw = isRecord(raw['origin_thread']) ? raw['origin_thread'] : null;
  const otId = otRaw ? asString(otRaw['id']) : null;
  const origin_thread: WorkstreamOriginThread | null = otRaw && otId
    ? Object.freeze({ id: otId, channel: asString(otRaw['channel']), title: asString(otRaw['title']) })
    : null;
  return Object.freeze({
    id,
    kind,
    title: asString(raw['title']) ?? id,
    done_count: asNonNegInt(raw['done_count'], 0),
    total_count: asNonNegInt(raw['total_count'], 0),
    leaf_counts: parseCountsMap(raw['leaf_counts']),
    active_agents: Object.freeze([...asStringList(raw['active_agents'])]),
    critical_blocker,
    areas: Object.freeze([...asStringList(raw['areas'])]),
    origin_thread,
    completed: Boolean(raw['completed']),
    task_ids: Object.freeze([...asStringList(raw['task_ids'])]),
    updated_at: asFiniteNumber(raw['updated_at'], 0),
    priority: Math.max(0, Math.min(4, Math.floor(asFiniteNumber(raw['priority'], 2)))),
  });
}

export function parseTaskRow(raw: unknown): TaskRow | null {
  if (!isRecord(raw)) return null;
  const id = asString(raw['id']);
  if (!id) return null;
  const originsRaw = Array.isArray(raw['origins']) ? raw['origins'] : [];
  const origins: TaskOriginEntry[] = [];
  for (const o of originsRaw) {
    if (!isRecord(o)) continue;
    const oid = asString(o['id']) ?? asString(o['handle']) ?? '';
    if (!oid) continue;
    origins.push(
      Object.freeze({
        handle: asString(o['handle']) ?? oid,
        id: oid,
        exists: Boolean(o['exists']),
        deleted: Boolean(o['deleted']),
        title: asString(o['title']),
        text: asString(o['text']),
        author: asString(o['author']),
        channel: asString(o['channel']),
        thread_id: asString(o['thread_id']),
        stub: asString(o['stub']),
      }),
    );
  }
  const prerequisites = parsePrereqEntries(raw['prerequisites']);
  const histRaw = Array.isArray(raw['decision_history']) ? raw['decision_history'] : [];
  const decision_history: TaskDecisionRecord[] = [];
  for (const h of histRaw) {
    if (!isRecord(h)) continue;
    const hid = asString(h['id']) ?? '';
    const question = asString(h['question']) ?? '';
    const answer = asString(h['answer']) ?? '';
    if (!hid && !question && !answer) continue;
    const hWhy = asString(h['why_blocked']);
    const hRec = asString(h['recommendation']);
    const hDecider = asString(h['decider']);
    decision_history.push(
      Object.freeze({
        id: hid,
        kind: asString(h['kind']) ?? 'question',
        question: question || hWhy || '',
        ...(hWhy ? { why_blocked: hWhy } : {}),
        ...(hRec ? { recommendation: hRec } : {}),
        ...(hDecider ? { decider: hDecider } : {}),
        answer,
        resolved_by: asString(h['resolved_by']) ?? '',
        resolved_at_ms: asFiniteNumber(h['resolved_at_ms'], 0),
      }),
    );
  }
  const rawBody = isRecord(raw['body']) ? raw['body'] : null;
  const pickStr = (k: string): string | null => asString(raw[k]) ?? (rawBody ? asString(rawBody[k]) : null);
  const pickList = (k: string): readonly string[] => {
    const top = asStringList(raw[k]);
    return top.length > 0 ? top : (rawBody ? asStringList(rawBody[k]) : []);
  };
  const assignee = pickStr('assignee');
  const dispatchedWorker = pickStr('dispatched_worker');
  const dispatchedWorkers = pickList('dispatched_workers');
  const dispatchedReviewer = pickStr('dispatched_reviewer');
  const dispatchedReviewers = pickList('dispatched_reviewers');
  const dispatchedAgent = pickStr('dispatched_agent');
  const dispatchedPm = pickStr('dispatched_pm');
  const reviewers = pickList('reviewers');
  const parkedStage = pickStr('parked_stage');
  const circuitOpen = raw['circuit_open'] === true || rawBody?.['circuit_open'] === true;
  const lastPromoteError = pickStr('last_promote_error');
  const lastCanaryError = pickStr('last_canary_error');
  const lastSubmitError = pickStr('last_submit_error');
  const lastDispatchError = pickStr('last_dispatch_error');
  const blocker = parseTaskBlocker(raw['blocker']);
  return Object.freeze({
    id,
    title: asString(raw['title']) ?? id,
    summary: asString(raw['summary']),
    description: asString(raw['description']),
    status: normalizeTaskStatus(raw['status']),
    priority: Math.max(0, Math.min(4, Math.floor(asFiniteNumber(raw['priority'], 2)))),
    owner: pickStr('owner'),
    ...(assignee ? { assignee } : {}),
    ...(dispatchedWorker ? { dispatched_worker: dispatchedWorker } : {}),
    ...(dispatchedWorkers.length > 0 ? { dispatched_workers: Object.freeze([...dispatchedWorkers]) } : {}),
    ...(dispatchedReviewer ? { dispatched_reviewer: dispatchedReviewer } : {}),
    ...(dispatchedReviewers.length > 0 ? { dispatched_reviewers: Object.freeze([...dispatchedReviewers]) } : {}),
    ...(dispatchedAgent ? { dispatched_agent: dispatchedAgent } : {}),
    ...(dispatchedPm ? { dispatched_pm: dispatchedPm } : {}),
    ...(reviewers.length > 0 ? { reviewers: Object.freeze([...reviewers]) } : {}),
    channel: asString(raw['channel']),
    active_form: asString(raw['active_form']),
    blocked_kind: normalizeBlockedKind(raw['blocked_kind'] ?? rawBody?.['blocked_kind']),
    blocked_reason: pickStr('blocked_reason'),
    parked_reason: pickStr('parked_reason'),
    ...(parkedStage ? { parked_stage: parkedStage } : {}),
    ...(circuitOpen ? { circuit_open: true } : {}),
    ...(lastPromoteError ? { last_promote_error: lastPromoteError } : {}),
    ...(lastCanaryError ? { last_canary_error: lastCanaryError } : {}),
    ...(lastSubmitError ? { last_submit_error: lastSubmitError } : {}),
    ...(lastDispatchError ? { last_dispatch_error: lastDispatchError } : {}),
    ...(blocker ? { blocker } : {}),
    resolution: asString(raw['resolution']),
    superseded_by: normalizeTaskRefId(pickStr('superseded_by')),
    acceptance: asStringList(raw['acceptance']),
    steps: asStringList(raw['steps']),
    file_scopes: asStringList(raw['file_scopes']),
    is_container: Boolean(raw['is_container']),
    tags: asStringList(raw['tags']),
    version: asFiniteNumber(raw['version'], 1),
    updated_at: asFiniteNumber(raw['updated_at'], 0),
    created_ms: asOptNumber(raw['created_ms']),
    active_form_at_ms: asOptNumber(raw['active_form_at_ms']),
    stage_entered_ms: asOptNumber(raw['stage_entered_ms']),
    completed_at_ms: asOptNumber(raw['completed_at_ms']),
    deferred_until_ms: asOptNumber(raw['deferred_until_ms']),
    origin_message_id: pickStr('origin_message_id'),
    origin_thread_id: pickStr('origin_thread_id'),
    discussion_thread_id: pickStr('discussion_thread_id'),
    activity_thread_id: pickStr('activity_thread_id'),
    thread_id: pickStr('thread_id'),
    parent_id: asString(raw['parent_id']),
    parent_title: asString(raw['parent_title']),
    children_ids: asStringList(raw['children_ids']),
    depends_on: asStringList(raw['depends_on']),
    derived_from: asStringList(raw['derived_from']),
    origins: origins.length > 0 ? Object.freeze(origins) : EMPTY_FROZEN_LIST,
    prerequisites,
    rollup: parseRollup(raw['rollup']),
    decision: parseDecision(raw['decision'] ?? rawBody?.['decision']),
    decision_history: decision_history.length > 0 ? Object.freeze(decision_history) : EMPTY_FROZEN_LIST,
    waiting_on: parseWaitingEntries(raw['waiting_on']),
    descendant_waiting: parseWaitingEntries(raw['descendant_waiting']),
    unblocks_count: typeof raw['unblocks_count'] === 'number' && Number.isFinite(raw['unblocks_count'])
      ? Math.max(0, Math.floor(raw['unblocks_count']))
      : null,
    ...(Object.hasOwn(raw, 'attention_reason') ? { attention_reason: normalizeAttentionReason(raw['attention_reason']) } : {}),
    ...(Object.hasOwn(raw, 'attention') ? { attention: parseAttention(raw['attention']) } : {}),
    ...(Array.isArray(raw['areas']) ? { areas: asStringList(raw['areas']) } : {}),
    review: parseReviewView(raw['review']),
    change: parseChangeView(raw['change']),
    edges: parseEdgesView(raw['edges']),
  });
}

export function parseTaskDetailResponse(raw: unknown): TaskDetailPayload | null {
  if (!isRecord(raw)) return null;
  const baseTask = parseTaskRow(raw['task']);
  if (!baseTask) return null;
  const topOrigins = parseTaskRow({ id: baseTask.id, origins: raw['origins'] })?.origins ?? baseTask.origins;
  const topPrereqs = parseTaskRow({ id: baseTask.id, prerequisites: raw['prerequisites'] })?.prerequisites ?? baseTask.prerequisites;
  const task: TaskRow = Object.freeze({
    ...baseTask,
    parent_id: asString(raw['parent_id']) ?? baseTask.parent_id ?? null,
    superseded_by: normalizeTaskRefId(raw['superseded_by']) ?? baseTask.superseded_by ?? null,
    children_ids: asStringList(raw['children_ids']).length > 0 ? Object.freeze([...asStringList(raw['children_ids'])]) : baseTask.children_ids,
    depends_on: asStringList(raw['depends_on']).length > 0 ? Object.freeze([...asStringList(raw['depends_on'])]) : baseTask.depends_on,
    derived_from: asStringList(raw['derived_from']).length > 0 ? Object.freeze([...asStringList(raw['derived_from'])]) : baseTask.derived_from,
    origins: topOrigins.length > 0 ? topOrigins : baseTask.origins,
    prerequisites: topPrereqs.length > 0 ? topPrereqs : baseTask.prerequisites,
  });
  const children: TaskRow[] = [];
  if (Array.isArray(raw['children'])) {
    for (const c of raw['children']) {
      const parsed = parseTaskRow(c);
      if (parsed) children.push(parsed);
    }
  }
  const ancestors: TaskRow[] = [];
  if (Array.isArray(raw['ancestors'])) {
    for (const a of raw['ancestors']) {
      const parsed = parseTaskRow(a);
      if (parsed) ancestors.push(parsed);
    }
  }
  const readiness = isRecord(raw['readiness']) ? raw['readiness'] : null;
  const timeline: TaskTimelineEvent[] = [];
  if (Array.isArray(raw['timeline'])) {
    for (const ev of raw['timeline']) {
      if (!isRecord(ev)) continue;
      const evId = asString(ev['id']) ?? '';
      const kind = asString(ev['kind']) ?? 'event';
      const actor = asString(ev['actor']) ?? 'system';
      const ts = asFiniteNumber(ev['ts'], asFiniteNumber(ev['created_at'], 0));
      const payload = isRecord(ev['payload']) ? ev['payload'] : null;
      const summary =
        asString(ev['summary'])
        ?? asString(ev['comment'])
        ?? (payload ? (asString(payload['comment']) ?? asString(payload['summary'])) : null)
        ?? asString(ev['kind'])
        ?? kind;
      timeline.push(Object.freeze({ id: evId, kind, actor, ts, summary }));
    }
  }
  const review_history: TaskReviewRecord[] = [];
  if (Array.isArray(raw['review_history'])) {
    for (const r of raw['review_history']) {
      if (!isRecord(r)) continue;
      const verdict = asString(r['verdict']);
      if (!verdict) continue;
      review_history.push(
        Object.freeze({
          reviewer: asString(r['reviewer']) ?? 'unknown',
          verdict,
          comment: asString(r['comment']),
          at: asFiniteNumber(r['at'], 0),
        }),
      );
    }
  }
  const parseThreadList = (val: unknown): readonly TaskThreadMessage[] => {
    if (!Array.isArray(val)) return Object.freeze([]);
    const out: TaskThreadMessage[] = [];
    for (const m of val) {
      if (!isRecord(m)) continue;
      const mid = asString(m['id']);
      const body = typeof m['body'] === 'string' ? m['body'] : '';
      if (!mid || !body.trim()) continue;
      out.push(
        Object.freeze({
          id: mid,
          author: asString(m['author']) ?? 'unknown',
          body,
          thread_id: asString(m['thread_id']),
          node_id: asString(m['node_id']),
          waiting_on: parseWaitingEntries(m['waiting_on']),
          created_at: asFiniteNumber(m['created_at'], 0),
        }),
      );
    }
    return Object.freeze(out);
  };
  const thread = parseThreadList(raw['thread']);
  const activityThread = parseThreadList(raw['activity_thread']);
  const activityThreadId = asString(raw['activity_thread_id']) ?? task.activity_thread_id ?? null;
  const resolvedThreadId = asString(raw['discussion_thread_id'])
    ?? asString(raw['thread_id'])
    ?? resolveTaskDiscussionThreadId({ ...task, activity_thread_id: activityThreadId });
  return Object.freeze({
    store_id: asString(raw['store_id']) ?? 'default',
    task,
    children: Object.freeze(children),
    ancestors: Object.freeze(ancestors),
    relates_to: Object.freeze([...asStringList(raw['relates_to'])]),
    related: parsePrereqEntries(raw['related']),
    unblocks: parsePrereqEntries(raw['unblocks']),
    edges: parseEdgesView(raw['edges']) ?? task.edges ?? null,
    review_history: Object.freeze(review_history),
    thread_id: resolvedThreadId,
    discussion_thread_id: resolvedThreadId,
    thread_channel: asString(raw['thread_channel']),
    shared_thread: raw['shared_thread'] === true,
    thread,
    activity_thread_id: activityThreadId,
    activity_thread: activityThread,
    readiness_ready: readiness ? readiness['ready'] !== false : true,
    readiness_unblocks_count: readiness ? asFiniteNumber(readiness['unblocks_count'], 0) : 0,
    timeline: Object.freeze(timeline),
  });
}

let clientOpSeq = 0;
export function mintTaskClientOpId(prefix = 'tasks-ui'): string {
  clientOpSeq += 1;
  return `${prefix}-${Date.now().toString(36)}-${clientOpSeq.toString(36)}`;
}

const MD_FENCE_OPEN_RE = /^ {0,3}(`{3,}|~{3,})(.*)$/;
const MD_ESC_FENCE_OPEN_RE = /^ {0,3}(`{3,}|~{3,})/;
const MD_ESC_BLOCK_AFTER_RE =
  /^(?:\\r\\n|\\n| {0,3}(?:#{1,6}[ \t]|[-*+\u2022][ \t]|\d{1,9}[.)][ \t]|>|`{3,}|~{3,}|\||(?:-{3,}|\*{3,}|_{3,})(?:\\r\\n|\\n|$)))/;
const MD_WIN_DRIVE_RE = /(?:^|[\s"'(\[])[A-Za-z]:\\/;
const MD_WIN_DRIVE_END_RE = /(?:^|[\s"'(\[])[A-Za-z]:$/;
const MD_HR_RE = /^ {0,3}(?:(\*[ \t]*){3,}|(-[ \t]*){3,}|(_[ \t]*){3,})$/;
const MD_ATX_RE = /^ {0,3}#{1,6}[ \t]+(.*?)(?:[ \t]+#+[ \t]*)?$/;
const MD_QUOTE_PREFIX_RE = /^(?: {0,3}>[ \t]?)+/;
const MD_BULLET_PREFIX_RE = /^ {0,3}[-*+\u2022][ \t]+/;
const MD_SINGLE_BLOCK_RE =
  /^ {0,3}(?:#{1,6}[ \t]|[-*+\u2022][ \t]|\d{1,9}[.)][ \t]|>|`{3,}|~{3,})/;

function findExactBacktickRun(s: string, from: number, len: number): number {
  let p = from;
  while (p < s.length) {
    const idx = s.indexOf('`', p);
    if (idx < 0) return -1;
    let end = idx;
    while (end < s.length && s[end] === '`') end += 1;
    if (end - idx === len) return idx;
    p = end;
  }
  return -1;
}

function countBackslashes(s: string, at: number): number {
  let k = at;
  while (k < s.length && s[k] === '\\') k += 1;
  return k - at;
}

function matchEscapedNewline(s: string, afterBs: number): number {
  if (s[afterBs] === 'n') return 1;
  if (s[afterBs] === 'r' && s[afterBs + 1] === '\\' && s[afterBs + 2] === 'n') return 3;
  return 0;
}

function hasUnescapedQuote(s: string): boolean {
  for (let i = 0; i < s.length; i += 1) {
    if (s[i] === '\\') {
      i += 1;
      continue;
    }
    if (s[i] === '"') return true;
  }
  return false;
}

function unescapeQuotesOnly(s: string): string {
  return s.replace(/(\\+)"/g, (_m, bs: string) =>
    bs.length % 2 === 1 ? `${'\\'.repeat((bs.length - 1) / 2)}"` : `${'\\'.repeat(bs.length / 2)}"`,
  );
}

function wrapInlineCodeSpan(code: string): string {
  let maxRun = 0;
  for (let i = 0; i < code.length; ) {
    if (code[i] !== '`') {
      i += 1;
      continue;
    }
    let k = i;
    while (k < code.length && code[k] === '`') k += 1;
    if (k - i > maxRun) maxRun = k - i;
    i = k;
  }
  const fence = '`'.repeat(maxRun + 1);
  const pad = code.startsWith('`') || code.endsWith('`') ? ' ' : '';
  return `${fence}${pad}${code}${pad}${fence}`;
}

/**
 * Normalizes CRLF/CR and decodes double-escaped single-line markdown payloads (e.g. literal `\n`
 * / `\r\n` and uniformly escaped `\"`) while preserving real multi-line text, Windows paths, and
 * literal `\n` inside 1-2-backtick inline code spans.
 */
export function normalizeTaskMarkdown(raw: string): string {
  if (!raw) return '';
  const text = raw.replace(/\r\n?/g, '\n');
  if (text.includes('\n') || !text.includes('\\n')) return text;

  const hasWinDrive = MD_WIN_DRIVE_RE.test(text);
  const decodeQuotes = text.includes('\\"') && !hasUnescapedQuote(text);
  let out = '';
  let lineStart = true;
  let inFence: { readonly ch: string; readonly len: number } | null = null;
  let sawStructuralBreak = false;

  const updateFenceAtLineStart = (pos: number): number => {
    const m = MD_ESC_FENCE_OPEN_RE.exec(text.slice(pos));
    if (!m) return 0;
    const marker = m[1]!;
    const ch = marker[0]!;
    const len = marker.length;
    if (inFence) {
      if (ch === inFence.ch && len >= inFence.len) {
        const rest = text.slice(pos + m[0].length);
        if (/^[ \t]*(?:\\r\\n|\\n|$)/.test(rest)) {
          inFence = null;
          return m[0].length;
        }
      }
      return 0;
    }
    if (ch === '`') {
      const rest = text.slice(pos + m[0].length);
      const nextNl = rest.search(/\\r\\n|\\n/);
      const info = nextNl >= 0 ? rest.slice(0, nextNl) : rest;
      if (info.includes('`')) return 0;
    }
    inFence = { ch, len };
    return m[0].length;
  };

  for (let i = 0; i < text.length; ) {
    if (lineStart) {
      lineStart = false;
      const consumed = updateFenceAtLineStart(i);
      if (consumed > 0) {
        out += text.slice(i, i + consumed);
        i += consumed;
        continue;
      }
    }
    const c = text[i]!;
    if (!inFence && c === '`') {
      let k = i;
      while (k < text.length && text[k] === '`') k += 1;
      const run = k - i;
      if (run <= 2) {
        const end = findExactBacktickRun(text, k, run);
        if (end >= 0) {
          const span = text.slice(i, end + run);
          out += decodeQuotes ? unescapeQuotesOnly(span) : span;
          i = end + run;
          continue;
        }
      }
      out += text.slice(i, k);
      i = k;
      continue;
    }
    if (c === '\\') {
      const bs = countBackslashes(text, i);
      const afterBs = i + bs;
      const nlLen = matchEscapedNewline(text, afterBs);
      if (nlLen > 0) {
        if (bs % 2 === 1) {
          const before = text.slice(0, i);
          const after = text.slice(afterBs + nlLen);
          const prevCh = before[before.length - 1] ?? '';
          const nextCh = after[0] ?? '';
          const isDrive = MD_WIN_DRIVE_END_RE.test(before);
          if (
            inFence !== null
            || MD_ESC_BLOCK_AFTER_RE.test(after)
            || (!isDrive && /[.!?:)\]`]/.test(prevCh) && nextCh !== '' && !/[\s\\]/.test(nextCh))
            || (!hasWinDrive && /[A-Za-z0-9]/.test(prevCh) && /[A-Z]/.test(nextCh))
          ) {
            sawStructuralBreak = true;
          }
          out += `${'\\'.repeat((bs - 1) / 2)}\n`;
          lineStart = true;
        } else {
          out += `${'\\'.repeat(bs / 2)}${nlLen === 3 ? 'r\\n' : 'n'}`;
        }
        i = afterBs + nlLen;
        continue;
      }
      if (decodeQuotes && text[afterBs] === '"') {
        out += `${'\\'.repeat(Math.floor(bs / 2))}"`;
        i = afterBs + 1;
        continue;
      }
      out += text.slice(i, afterBs);
      i = afterBs;
      continue;
    }
    out += c;
    i += 1;
  }

  return sawStructuralBreak ? out : text;
}

/** Returns true when normalized task markdown should render as a block `<imp-markdown>` tree. */
export function hasTaskBlockMarkdown(raw: string): boolean {
  const norm = normalizeTaskMarkdown(raw);
  if (!norm) return false;
  return norm.includes('\n') || MD_SINGLE_BLOCK_RE.test(norm) || MD_HR_RE.test(norm);
}

function stripInlineBlockPrefix(line: string): string {
  let s = line.replace(MD_QUOTE_PREFIX_RE, '');
  const atx = MD_ATX_RE.exec(s);
  if (atx) s = atx[1] ?? '';
  else s = s.replace(MD_BULLET_PREFIX_RE, '');
  return s;
}

/**
 * Flattens block markdown markers, fenced code blocks, and newlines into a single compact line
 * preserving inline formatting (`code`, **bold**, *italic*, ~~del~~, links, and `@mentions`).
 */
export function normalizeTaskInlineMarkdown(raw: string): string {
  const norm = normalizeTaskMarkdown(raw);
  if (!norm) return '';
  if (!norm.includes('\n')) return stripInlineBlockPrefix(norm);

  const parts: string[] = [];
  let fence: { readonly ch: string; readonly len: number; readonly lines: string[] } | null = null;
  const flushFence = (): void => {
    if (!fence) return;
    const joined = fence.lines.map((l) => l.trim()).filter(Boolean).join(' ');
    if (joined) parts.push(wrapInlineCodeSpan(joined));
    fence = null;
  };

  for (const line of norm.split('\n')) {
    if (fence) {
      const trimmed = line.replace(/^ {0,3}/, '').replace(/[ \t]+$/, '');
      if (trimmed.length >= fence.len && trimmed.replaceAll(fence.ch, '') === '') {
        flushFence();
      } else {
        fence.lines.push(line);
      }
      continue;
    }
    const fm = MD_FENCE_OPEN_RE.exec(line);
    if (fm && !(fm[1]![0] === '`' && (fm[2] ?? '').includes('`'))) {
      fence = { ch: fm[1]![0]!, len: fm[1]!.length, lines: [] };
      continue;
    }
    if (!line.trim() || MD_HR_RE.test(line)) continue;
    const cleaned = stripInlineBlockPrefix(line).trim();
    if (cleaned) parts.push(cleaned);
  }
  flushFence();
  return parts.join(' ');
}

/** Formats task acceptance/step entries into a single GFM list (preserving `[x]`/`[~]`/`[ ]` markers). */
export function formatTaskMarkdownList(items: readonly string[]): string {
  const out: string[] = [];
  for (const item of items) {
    const norm = normalizeTaskMarkdown(item).trim();
    if (!norm) continue;
    const lines = norm.split('\n');
    const head = (lines[0] ?? '').replace(MD_BULLET_PREFIX_RE, '');
    out.push(`- ${head}`);
    for (let i = 1; i < lines.length; i += 1) {
      const ln = lines[i]!;
      out.push(ln.trim() ? `  ${ln}` : '');
    }
  }
  return out.join('\n');
}

export function parseTaskProposal(raw: unknown): TaskProposal | null {
  if (!isRecord(raw)) return null;
  const id = asString(raw['id']);
  if (!id) return null;
  const membersRaw = Array.isArray(raw['members']) ? raw['members'] : [];
  const members: TaskProposalMember[] = [];
  for (const m of membersRaw) {
    if (!isRecord(m)) continue;
    const mid = asString(m['id']);
    if (!mid) continue;
    members.push(
      Object.freeze({
        id: mid,
        exists: m['exists'] !== false,
        title: asString(m['title']),
        status: m['status'] != null ? normalizeTaskStatus(m['status']) : null,
      }),
    );
  }
  return Object.freeze({
    id,
    title: asString(raw['title']) ?? id,
    rule: asString(raw['rule']) ?? 'cluster',
    score: typeof raw['score'] === 'number' && Number.isFinite(raw['score']) ? raw['score'] : null,
    area: asString(raw['area']),
    member_ids: Object.freeze([...asStringList(raw['member_ids'])]),
    members: Object.freeze(members),
    updated_at: asFiniteNumber(raw['updated_at'], 0),
    node_version: asFiniteNumber(raw['node_version'], 1),
  });
}

export function parseTasksListResponse(raw: unknown): TasksListResponse | null {
  if (!isRecord(raw)) return null;
  const rawTasks = Array.isArray(raw['tasks']) ? raw['tasks'] : [];
  const tasks: TaskRow[] = [];
  for (const t of rawTasks) {
    const parsed = parseTaskRow(t);
    if (parsed) tasks.push(parsed);
  }
  const rawProps = Array.isArray(raw['proposals']) ? raw['proposals'] : [];
  const proposals: TaskProposal[] = [];
  for (const p of rawProps) {
    const parsed = parseTaskProposal(p);
    if (parsed) proposals.push(parsed);
  }
  const triage_items: TaskTriageItem[] = [];
  if (Array.isArray(raw['triage_items'])) {
    for (const it of raw['triage_items']) {
      const parsed = parseTriageItem(it);
      if (parsed) triage_items.push(parsed);
    }
  }
  const pending_approvals: TaskPendingApproval[] = [];
  const approvalIds = new Set<string>();
  if (Array.isArray(raw['pending_approvals'])) {
    for (const it of raw['pending_approvals']) {
      const parsed = parseTaskPendingApproval(it);
      if (!parsed || parsed.status !== 'pending' || approvalIds.has(parsed.id)) continue;
      approvalIds.add(parsed.id);
      pending_approvals.push(parsed);
    }
  }
  const rawApprovalCount = asOptNumber(raw['pending_tool_access_count']);
  const pending_tool_access_count = rawApprovalCount !== null && rawApprovalCount >= 0
    ? Math.floor(rawApprovalCount)
    : pending_approvals.length;
  const inbox_items: TaskInboxItem[] = [];
  if (Array.isArray(raw['inbox_items'])) {
    for (const it of raw['inbox_items']) {
      const parsed = parseInboxItem(it);
      if (parsed && !approvalIds.has(parsed.id)) inbox_items.push(parsed);
    }
  }
  let workstreams: readonly WorkstreamView[] | undefined;
  if (Array.isArray(raw['workstreams'])) {
    const ws: WorkstreamView[] = [];
    for (const w of raw['workstreams']) {
      const parsed = parseWorkstream(w);
      if (parsed) ws.push(parsed);
    }
    workstreams = Object.freeze(ws);
  }
  const completedCount = asOptNumber(raw['completed_workstream_count']);
  return Object.freeze({
    ok: raw['ok'] !== false,
    store_id: asString(raw['store_id']) ?? 'default',
    tasks: Object.freeze(tasks),
    total: asFiniteNumber(raw['total'], tasks.length),
    next_cursor_ts: asOptNumber(raw['next_cursor_ts']),
    next_cursor_id: asString(raw['next_cursor_id']),
    proposals: Object.freeze(proposals),
    triage_items: Object.freeze(triage_items),
    inbox_items: Object.freeze(inbox_items),
    pending_approvals: Object.freeze(pending_approvals),
    pending_tool_access_count,
    merge_train: parseMergeTrainSummary(raw['merge_train']),
    default_defer_ms: asOptNumber(raw['default_defer_ms']),
    ...(workstreams !== undefined ? { workstreams } : {}),
    ...(completedCount !== null ? { completed_workstream_count: Math.max(0, Math.floor(completedCount)) } : {}),
    dag_epoch: asFiniteNumber(raw['dag_epoch'], 0),
  });
}

export function isContainerTask(task: TaskRow): boolean {
  return task.is_container || task.children_ids.length > 0;
}

export function extractTaskAreas(task: TaskRow): readonly string[] {
  if (task.areas && task.areas.length > 0) return task.areas;
  const out = new Set<string>();
  for (const raw of task.tags) {
    const lc = raw.trim().toLowerCase();
    if (lc.startsWith('area:')) {
      const slug = lc.slice(5).trim();
      if (slug) out.add(slug);
    } else if (KNOWN_AREA_SLUGS.has(lc)) {
      out.add(lc);
    }
  }
  for (const raw of task.file_scopes ?? []) {
    const parts = raw.trim().replace(/^\.\//, '').replace(/^\/+/, '').toLowerCase().split('/').filter(Boolean);
    const first = parts[0];
    if (!first) continue;
    if (first === 'plugins') {
      const slug = parts[1];
      if (slug && !slug.includes('*') && !slug.includes('.')) out.add(slug);
    } else if (TOP_LEVEL_SCOPE_AREAS.has(first)) {
      out.add(first);
    }
  }
  return [...out].sort();
}

export function primaryAreaOfTask(task: TaskRow): string | null {
  for (const t of task.tags) {
    if (t.toLowerCase().startsWith('area:')) {
      const rest = t.slice(5).trim();
      if (rest) return rest;
    }
  }
  const areas = extractTaskAreas(task);
  if (areas.length > 0) return areas[0]!;
  return task.channel ?? null;
}

export function isViewerHumanTarget(target: string, viewerHandle?: string): boolean {
  const cleanViewer = normalizeHumanHandle(viewerHandle ?? '');
  if (!cleanViewer) return true;
  const tgt = normalizeHumanHandle(target);
  return tgt === cleanViewer || tgt === 'owner' || tgt === 'human';
}

export function canonicalWaitTarget(entry: TaskWaitingEntry): string {
  const kind = resolveWaitingEntryKind(entry);
  const bare = stripAt(entry.target).replace(/^(?:human|agent|role|external):/i, '').trim().toLowerCase();
  return bare ? `${kind}:${bare}` : '';
}

export function viewerWaitTargetsOf(task: TaskRow, viewerHandle?: string): readonly string[] {
  const out: string[] = [];
  for (const w of task.waiting_on ?? []) {
    if (resolveWaitingEntryKind(w) !== 'human' || !isViewerHumanTarget(w.target, viewerHandle)) continue;
    const ct = canonicalWaitTarget(w);
    if (ct && !out.includes(ct)) out.push(ct);
  }
  return out;
}

export function hasHumanWaiting(task: TaskRow, viewerHandle?: string): boolean {
  const entries = task.waiting_on ?? [];
  return entries.some((w) => resolveWaitingEntryKind(w) === 'human' && isViewerHumanTarget(w.target, viewerHandle));
}

export function hasOtherHumanWaiting(task: TaskRow, viewerHandle?: string): boolean {
  const cleanViewer = normalizeHumanHandle(viewerHandle ?? '');
  if (!cleanViewer) return false;
  return (task.waiting_on ?? []).some(
    (w) => resolveWaitingEntryKind(w) === 'human' && !isViewerHumanTarget(w.target, viewerHandle),
  );
}

export function hasAnyWaitingOn(task: TaskRow): boolean {
  return (task.waiting_on?.length ?? 0) > 0;
}

export function hasDescendantHumanWaiting(task: TaskRow, viewerHandle?: string): boolean {
  const entries = task.descendant_waiting ?? [];
  return entries.some((w) => resolveWaitingEntryKind(w) === 'human' && isViewerHumanTarget(w.target, viewerHandle));
}

export function isParkedTask(task: TaskRow): boolean {
  return task.blocked_kind === 'parked' || task.tags.some((t) => t.toLowerCase() === 'parked');
}

export function isWaitingOnYouTask(task: TaskRow, viewerHandle?: string): boolean {
  if (isTerminalStatus(task.status)) return false;
  if (hasHumanWaiting(task, viewerHandle)) return true;
  if (hasOtherHumanWaiting(task, viewerHandle)) return false;
  if (task.decision != null) return true;
  if (!isContainerTask(task) && task.status === 'needs_decision') return true;
  if (!isContainerTask(task) && task.status === 'blocked' && task.blocked_kind === 'owner') return true;
  return false;
}

export function isBlockedEscalationTask(task: TaskRow, viewerHandle?: string): boolean {
  if (isTerminalStatus(task.status)) return false;
  if (isWaitingOnYouTask(task, viewerHandle)) return false;
  if (isParkedTask(task)) return false;
  if (task.tags.some((t) => t.toLowerCase() === 'circuit-open')) return true;
  return !isContainerTask(task) && task.status === 'blocked' && task.blocked_kind === 'external';
}

/** Formats a positive millisecond duration compactly (`30m`, `4h`, `1h 30m`, `2d`). */
export function formatTaskCompactDuration(ms: number): string {
  const mins = Math.max(1, Math.floor(ms / 60_000));
  if (mins < 60) return `${mins}m`;
  const hrs = Math.floor(mins / 60);
  const rem = mins % 60;
  return rem > 0 && hrs < 48 ? `${hrs}h ${rem}m` : hrs < 48 ? `${hrs}h` : `${Math.floor(hrs / 24)}d`;
}

const formatCompactDuration = formatTaskCompactDuration;

/**
 * Resolves a task's typed `TaskAttention` (`specs/tasks.md` §3.3).
 * Trusts server-projected `task.attention` whenever present (including explicit `null`);
 * falls back to typed `waiting_on` / task-field classification for minimal payloads.
 */
export function resolveTaskAttention(
  task: TaskRow,
  opts: {
    readonly viewerHandle?: string;
    readonly nowMs?: number;
    readonly unblocksCount?: number;
    readonly sla?: TaskSlaThresholds;
  } = {},
): TaskAttention | null {
  if (task.attention !== undefined) return task.attention;
  if (task.attention_reason === null) return null;
  if (isTerminalStatus(task.status) || task.tags.some((t) => t.toLowerCase() === 'superseded')) return null;
  const nowMs = opts.nowMs ?? Date.now();
  if (typeof task.deferred_until_ms === 'number' && task.deferred_until_ms > nowMs) return null;

  const parked = isParkedTask(task);
  const container = isContainerTask(task);
  const unblocks = opts.unblocksCount ?? task.unblocks_count ?? 0;
  const waits = task.waiting_on ?? [];
  const hasViewer = hasHumanWaiting(task, opts.viewerHandle);
  const hasOther = hasOtherHumanWaiting(task, opts.viewerHandle);
  const otherOnly = hasOther && !hasViewer;
  const hasAuto = waits.some((w) => {
    const k = resolveWaitingEntryKind(w);
    return k === 'agent' || k === 'role';
  });
  const extWaits = waits.filter((w) => resolveWaitingEntryKind(w) === 'external');
  const stageMs = task.stage_entered_ms && task.stage_entered_ms > 0 ? task.stage_entered_ms : task.updated_at;
  const oldestViewerWait = waits
    .filter((w) => resolveWaitingEntryKind(w) === 'human' && isViewerHumanTarget(w.target, opts.viewerHandle) && (w.since_ms ?? 0) > 0)
    .reduce<number | null>((acc, w) => (acc === null || w.since_ms! < acc ? w.since_ms! : acc), null);
  const waitSince = oldestViewerWait ?? stageMs;
  const reviewByViewer = (task.edges?.review_by ?? []).some(
    (r) => r.toLowerCase().startsWith('human:') && isViewerHumanTarget(r, opts.viewerHandle),
  );
  const ownDecision = !otherOnly && (task.decision != null || (!container && task.status === 'needs_decision'));
  const ownerHold = !container && !parked && task.status === 'blocked' && task.blocked_kind === 'owner'
    && (hasViewer || (!hasOther && !hasAuto));
  const isReview = task.attention_reason === 'review'
    || (hasViewer && (task.status === 'in_review' || reviewByViewer));
  const isTriage = task.attention_reason === 'triage'
    || (!parked && task.status === 'todo' && task.tags.some((t) => t.toLowerCase() === 'triage') && hasViewer);
  const isDecision = task.attention_reason === 'decision'
    || ownDecision || ownerHold || (hasViewer && !isReview && !isTriage);

  if (isDecision) {
    const since = task.decision?.requested_at_ms && task.decision.requested_at_ms > 0
      ? task.decision.requested_at_ms
      : waitSince;
    const ask = task.decision?.question || task.decision?.why_blocked || task.blocked_reason || task.summary || task.origins.find((o) => o.exists && o.text)?.text || 'Decision needed from you';
    return Object.freeze({ reason: 'decision', ask, unblocks_count: unblocks, since_ms: since, inline_actions: ['decide', 'defer'] });
  }
  if (isReview) {
    const ref = task.change?.pending_change;
    const ask = task.summary || (ref ? `Review and sign off on ${ref}` : 'Awaiting your review');
    return Object.freeze({ reason: 'review', ask, unblocks_count: unblocks, since_ms: waitSince, inline_actions: ['approve', 'decide', 'defer'] });
  }
  if (isTriage) {
    return Object.freeze({
      reason: 'triage',
      ask: task.summary || task.title || 'Intake item awaiting triage',
      unblocks_count: unblocks,
      since_ms: waitSince,
      inline_actions: ['accept', 'reject', 'defer'],
    });
  }
  if (parked || container) return null;
  const lastProg = Math.max(task.updated_at || 0, task.active_form_at_ms || 0, task.stage_entered_ms || 0);
  if (task.tags.some((t) => t.toLowerCase() === 'circuit-open')) {
    return Object.freeze({
      reason: 'stalled',
      ask: task.blocked_reason ? `circuit-open · ${task.blocked_reason}` : 'circuit-open',
      unblocks_count: unblocks,
      since_ms: lastProg,
      stall_kind: 'retry_capped',
      inline_actions: ['decide', 'defer'],
    });
  }
  if (task.status === 'blocked' && task.blocked_kind === 'external') {
    return Object.freeze({
      reason: 'stalled',
      ask: task.blocked_reason || 'blocked on external failure',
      unblocks_count: unblocks,
      since_ms: lastProg,
      stall_kind: 'retry_capped',
      inline_actions: ['decide', 'defer'],
    });
  }
  const peelThresh = opts.sla?.peel_threshold ?? DEFAULT_TASK_SLA.peel_threshold;
  const peels = task.change?.peel_count ?? 0;
  if (peelThresh > 0 && peels >= peelThresh) {
    const topFile = task.change?.conflict_files[0];
    return Object.freeze({
      reason: 'stalled',
      ask: topFile ? `peeled ${peels}x · ${topFile}` : `peeled ${peels}x`,
      unblocks_count: unblocks,
      since_ms: lastProg,
      stall_kind: 'conflict_peeled',
      inline_actions: ['decide', 'defer'],
    });
  }
  if (task.attention_reason === 'stalled') {
    return Object.freeze({
      reason: 'stalled',
      ask: task.blocked_reason || 'Stalled — needs review',
      unblocks_count: unblocks,
      since_ms: lastProg,
      stall_kind: 'idle_past_sla',
      inline_actions: ['decide', 'defer'],
    });
  }
  const sla = opts.sla;
  if (!sla || otherOnly || lastProg <= 0) return null;
  if (extWaits.length > 0) {
    if (sla.external_ms <= 0) return null;
    const extSince = extWaits.reduce((acc, w) => (w.since_ms && w.since_ms > 0 ? Math.min(acc, w.since_ms) : acc), lastProg);
    const elapsed = nowMs - extSince;
    if (elapsed >= sla.external_ms) {
      return Object.freeze({
        reason: 'stalled',
        ask: `idle ${formatCompactDuration(elapsed)} on external wait`,
        unblocks_count: unblocks,
        since_ms: extSince,
        stall_kind: 'idle_past_sla',
        inline_actions: ['decide', 'defer'],
      });
    }
    return null;
  }
  const stageSla =
    task.status === 'in_progress' ? [sla.in_progress_ms, 'in progress'] as const
    : task.status === 'in_review' ? [sla.in_review_ms, 'in review'] as const
    : task.status === 'approved' ? [sla.approved_ms, 'in approved'] as const
    : null;
  if (stageSla && stageSla[0] > 0 && nowMs - lastProg >= stageSla[0]) {
    return Object.freeze({
      reason: 'stalled',
      ask: `idle ${formatCompactDuration(nowMs - lastProg)} ${stageSla[1]}`,
      unblocks_count: unblocks,
      since_ms: lastProg,
      stall_kind: 'idle_past_sla',
      inline_actions: ['decide', 'defer'],
    });
  }
  return null;
}

export function computeTransitiveUnblocksMap(tasks: readonly TaskRow[]): ReadonlyMap<string, number> {
  const reverse = new Map<string, string[]>();
  const liveIds = new Set<string>();
  for (const t of tasks) {
    if (!isTerminalStatus(t.status)) liveIds.add(t.id);
  }
  for (const t of tasks) {
    if (isTerminalStatus(t.status)) continue;
    for (const dep of t.depends_on) {
      if (!liveIds.has(dep) || dep === t.id) continue;
      const list = reverse.get(dep) ?? [];
      list.push(t.id);
      reverse.set(dep, list);
    }
  }
  const counts = new Map<string, number>();
  for (const t of tasks) {
    if (typeof t.unblocks_count === 'number') {
      counts.set(t.id, t.unblocks_count);
      continue;
    }
    const direct = reverse.get(t.id);
    if (!direct || direct.length === 0) {
      counts.set(t.id, 0);
      continue;
    }
    const visited = new Set<string>([t.id]);
    const queue: string[] = [...direct];
    let qi = 0;
    while (qi < queue.length) {
      const cur = queue[qi++]!;
      if (visited.has(cur)) continue;
      visited.add(cur);
      const next = reverse.get(cur);
      if (next) {
        for (const nxt of next) {
          if (!visited.has(nxt)) queue.push(nxt);
        }
      }
    }
    counts.set(t.id, Math.max(0, visited.size - 1));
  }
  return counts;
}

export function buildTaskIndex(tasks: readonly TaskRow[]): ReadonlyMap<string, TaskRow> {
  const map = new Map<string, TaskRow>();
  for (const t of tasks) map.set(t.id, t);
  return map;
}

const MAX_BLOCKER_SUMMARY_CHARS = 160;
const MAX_BLOCKER_DETAIL_CHARS = 16_384;
const VALID_BLOCKER_CATEGORIES: ReadonlySet<TaskBlockerCategory> = new Set([
  'waiting',
  'dependency',
  'parked',
  'failure',
  'other',
]);
const BLOCKER_STAGE_LABELS: Readonly<Record<string, readonly [string, string]>> = Object.freeze({
  promote: ['promote', 'Promote failed'],
  canary: ['canary', 'Promote failed'],
  submit: ['submit', 'Submit failed'],
  dispatch: ['dispatch', 'Dispatch failed'],
});
const EMPTY_TASK_INDEX: ReadonlyMap<string, TaskRow> = new Map();

function nonNegInt(n: number): number {
  return Number.isFinite(n) && n > 0 ? Math.floor(n) : 0;
}

/** Formats an aggregate blocked-task count (`1 task blocked`, `3 tasks blocked`). */
export function formatTasksBlocked(count: number): string {
  const n = nonNegInt(count);
  return n === 1 ? '1 task blocked' : `${n} tasks blocked`;
}

/** Formats a per-task prerequisite count (`Blocked by 1 task`, `Blocked by 3 tasks`). */
export function formatBlockedByTasks(count: number): string {
  const n = nonNegInt(count);
  return n === 1 ? 'Blocked by 1 task' : `Blocked by ${n} tasks`;
}

/** Formats a per-task downstream unblock count (`Unblocks 1 task`, `Unblocks 3 tasks`). */
export function formatUnblocksTasks(count: number): string {
  const n = nonNegInt(count);
  return n === 1 ? 'Unblocks 1 task' : `Unblocks ${n} tasks`;
}

function clipChars(raw: string, max: number): string {
  const t = raw.trim();
  if (max <= 0) return '';
  const chars = Array.from(t);
  if (chars.length <= max) return t;
  return `${chars.slice(0, max - 1).join('').trimEnd()}…`;
}

function oneLineBlocker(raw: string, max: number): string {
  return clipChars(raw.replace(/\s+/g, ' '), max);
}

function shortTargetName(tok: string): string {
  const t = tok.trim().replace(/^[`"',;]+|[`"',;]+$/g, '');
  const ci = t.lastIndexOf(':');
  if (ci >= 0 && ci + 1 < t.length) return t.slice(ci + 1);
  const si = t.lastIndexOf('/');
  return si >= 0 && si + 1 < t.length ? t.slice(si + 1) : t;
}

function stripStagePrefix(raw: string): string {
  let s = raw.trimStart();
  const re = /^(?:promote failed|canary failed|submit failed|dispatch failed|error|caused by):/i;
  while (re.test(s)) {
    s = s.replace(re, '').trim();
    if (s.length >= 2 && s.startsWith('"') && s.endsWith('"')) s = s.slice(1, -1);
    else if (s.startsWith('"')) s = s.slice(1);
    s = s.trimStart();
  }
  return s;
}

function trimLogNoise(raw: string): string {
  let s = raw.trim();
  for (const marker of ['; server log tail:', '; run `', '; dev lkg rollback:', ' (initial submit error:']) {
    const idx = s.toLowerCase().indexOf(marker);
    if (idx > 0) s = s.slice(0, idx).trim();
  }
  return s.replace(/"$/, '').trim();
}

/** Condenses a multi-line or escaped execution/submit/promote error into one plain line. */
export function summarizeTaskErrorLine(raw: string, maxChars = MAX_BLOCKER_SUMMARY_CHARS): string {
  const trimmed = raw.trim();
  if (!trimmed) return '';
  const rawLines = trimmed.split(/\r?\n/).map((l) => l.trim()).filter(Boolean);
  const focusRaw = rawLines.find((l) => /^error:/i.test(l))
    ?? rawLines.find((l) => l.toLowerCase().includes(': error:'))
    ?? rawLines[0]
    ?? trimmed;
  const unescaped = focusRaw.includes('\\n') || focusRaw.includes('\\"')
    ? focusRaw.replace(/\\n/g, '\n').replace(/\\"/g, '"')
    : focusRaw;
  const focusLines = unescaped.split(/\r?\n/).map((l) => l.trim()).filter(Boolean);
  const lines = focusLines.length <= 1 && rawLines.length > 1 ? rawLines : focusLines;
  const first = focusLines[0] ?? focusRaw;
  const errIdx = first.toLowerCase().indexOf(': error:');
  const afterErr = stripStagePrefix(errIdx >= 0 ? first.slice(errIdx + 2) : first);

  const mcIdx = afterErr.toLowerCase().indexOf('merge conflict');
  if (mcIdx >= 0) {
    const clause = (afterErr.slice(mcIdx).split(';')[0] ?? '').trim();
    const ci = clause.indexOf(':');
    if (ci >= 0) {
      const files = clause.slice(ci + 1).split(',').map(shortTargetName).filter(Boolean);
      if (files.length > 0) {
        const shown = files.length <= 2 ? files.join(', ') : `${files[0]}, ${files[1]} (+${files.length - 2} more)`;
        return oneLineBlocker(`merge conflict in ${shown}`, maxChars);
      }
    }
    return oneLineBlocker(clause, maxChars);
  }
  const hpIdx = afterErr.toLowerCase().indexOf('failed health probe');
  if (hpIdx >= 0) {
    const clause = afterErr.slice(hpIdx).split(';')[0] ?? '';
    const ci = clause.indexOf(':');
    const cause = ci >= 0 ? clause.slice(ci + 1).trim().replace(/[")]+$/, '') : '';
    if (cause) return oneLineBlocker(cause, maxChars);
  }
  const scIdx = afterErr.toLowerCase().indexOf('turn step cap reached');
  if (scIdx >= 0) {
    const tail = afterErr.slice(scIdx);
    const end = tail.indexOf(']');
    const clean = (end >= 0 ? tail.slice(0, end) : tail).trim();
    if (clean) return oneLineBlocker(clean, maxChars);
  }
  const handoffMarker = 'exited without completing review handoff:';
  const hoIdx = afterErr.toLowerCase().indexOf(handoffMarker);
  if (hoIdx >= 0) {
    const rest = afterErr.slice(hoIdx + handoffMarker.length).trim();
    const inner = rest.startsWith('[') ? rest.slice(1) : rest;
    const closeIdx = rest.startsWith('[') ? inner.lastIndexOf(']') : -1;
    const clean = trimLogNoise(closeIdx >= 0 ? inner.slice(0, closeIdx) : inner);
    if (clean) return oneLineBlocker(clean, maxChars);
  }

  const targets: string[] = [];
  for (const line of lines) {
    const parts = line.split(/\s+/);
    const p0 = parts[0] ?? '';
    const p1 = parts[1] ?? '';
    if ((p1 === 'FAILED' || p1 === 'TIMEOUT') && (p0.includes(':') || p0.includes('/'))) {
      const name = shortTargetName(p0);
      if (name && !targets.includes(name)) targets.push(name);
    } else if (p0 === 'test' && line.endsWith('... FAILED')) {
      const name = shortTargetName(p1);
      if (name && !targets.includes(name)) targets.push(name);
    }
    if (targets.length >= 4) break;
  }
  let countLine = '';
  for (let i = lines.length - 1; i >= 0; i--) {
    const t = lines[i]!.replace(/"$/, '').trim();
    if (/^executed /i.test(t) && /tests:/i.test(t)) {
      const ci = t.indexOf(':');
      if (ci >= 0) { countLine = t.slice(ci + 1).trim().replace(/\.$/, ''); break; }
    } else if (/^test result: failed\./i.test(t)) {
      countLine = t.replace(/^test result: failed\./i, '').split(';').map((s) => s.trim()).filter(Boolean).slice(0, 2).join(', ');
      if (countLine) break;
    }
  }
  if (targets.length > 0) {
    const shown = targets.length <= 2 ? `${targets.join(', ')} failed` : `${targets[0]} (+${targets.length - 1} more) failed`;
    return oneLineBlocker(countLine ? `${shown} (${countLine})` : shown, maxChars);
  }
  if (countLine) return oneLineBlocker(countLine, maxChars);

  for (let i = lines.length - 1; i >= 0; i--) {
    const m = /^invocation failed with message:(.*)$/i.exec(lines[i]!);
    if (m) {
      const clean = trimLogNoise(m[1] ?? '');
      if (clean) return oneLineBlocker(clean, maxChars);
    }
  }

  let candidate = trimLogNoise(afterErr);
  const feIdx = afterErr.toLowerCase().indexOf('failed (exit');
  if (feIdx >= 0) {
    const tail = afterErr.slice(feIdx);
    const cmd = afterErr.slice(0, feIdx).trim().split(/\s+/)[0] ?? '';
    const sep = tail.indexOf('):');
    if (sep >= 0) {
      const rest = trimLogNoise(tail.slice(sep + 2));
      const exitPart = `${tail.slice(0, sep)})`;
      candidate = rest && !rest.includes('PASSED in') ? rest : (cmd ? `${cmd} ${exitPart}` : exitPart);
    } else if (cmd && feIdx > 48) {
      candidate = `${cmd} ${trimLogNoise(tail)}`;
    }
  }
  const cleaned = stripStagePrefix(candidate);
  return oneLineBlocker(cleaned || trimmed, maxChars);
}

/** Parses a server-projected `TaskBlocker` payload. */
export function parseTaskBlocker(raw: unknown): TaskBlocker | null {
  if (!isRecord(raw)) return null;
  const cat = (asString(raw['category']) ?? '').toLowerCase() as TaskBlockerCategory;
  const summary = asString(raw['summary']);
  if (!VALID_BLOCKER_CATEGORIES.has(cat) || !summary) return null;
  const stage = asString(raw['stage']);
  const target = asString(raw['target']);
  const detail = asString(raw['detail']);
  const depCount = typeof raw['dependency_count'] === 'number' ? nonNegInt(raw['dependency_count']) : 0;
  return Object.freeze({
    category: cat,
    label: asString(raw['label']) ?? 'Blocked',
    summary,
    ...(stage ? { stage } : {}),
    ...(target ? { target } : {}),
    ...(depCount > 0 ? { dependency_count: depCount } : {}),
    ...(raw['circuit_open'] === true ? { circuit_open: true } : {}),
    ...(detail ? { detail } : {}),
  });
}

function formatPrefixedBlocker(prefix: string, body: string): string {
  const clean = body.trim();
  if (!clean) return clipChars(prefix, MAX_BLOCKER_SUMMARY_CHARS);
  const head = `${prefix}: `;
  const rem = MAX_BLOCKER_SUMMARY_CHARS - Array.from(head).length;
  return rem < 12 ? clipChars(`${head}${clean}`, MAX_BLOCKER_SUMMARY_CHARS) : `${head}${oneLineBlocker(clean, rem)}`;
}

function formatBlockerWaitTarget(entry: TaskWaitingEntry, viewerHandle?: string): string {
  const kind = resolveWaitingEntryKind(entry);
  const cleanViewer = normalizeHumanHandle(viewerHandle ?? '');
  if (kind === 'human') {
    const bare = normalizeHumanHandle(entry.target);
    if (!bare || bare === 'owner' || bare === 'human') return 'owner';
    if (cleanViewer && bare === cleanViewer) return 'you';
    return `@${bare}`;
  }
  if (kind === 'agent') return `@${stripAgentPrincipal(entry.target)}`;
  if (kind === 'role') return `role:${entry.target.trim().replace(/^@+/, '').replace(/^role:/i, '')}`;
  return entry.target.trim().replace(/^external:/i, '');
}

function formatWaitingSummary(target: string, ask: string | null): string {
  const prefix = `Waiting on ${target}`;
  const clean = ask?.trim() ?? '';
  if (!clean) return clipChars(prefix, MAX_BLOCKER_SUMMARY_CHARS);
  if (clean.toLowerCase().startsWith(prefix.toLowerCase())) return oneLineBlocker(clean, MAX_BLOCKER_SUMMARY_CHARS);
  if ((target === 'owner' || target === 'you' || target === 'external') && /^waiting on /i.test(clean)) {
    return oneLineBlocker(clean, MAX_BLOCKER_SUMMARY_CHARS);
  }
  return formatPrefixedBlocker(prefix, clean);
}

function formatDepBlockerSummary(deps: readonly TaskPrereqEntry[]): string {
  const head = formatBlockedByTasks(deps.length);
  const shown = deps.slice(0, 2).map((d) => oneLineBlocker(d.title?.trim() || d.id.trim(), 56)).filter(Boolean);
  if (shown.length === 0) return head;
  const suffix = deps.length > shown.length ? ` (+${deps.length - shown.length} more)` : '';
  return formatPrefixedBlocker(head, `${shown.join(', ')}${suffix}`);
}

function buildBlockerDetail(
  fields: {
    blockedReason: string | null;
    parkedReason: string | null;
    parkedStage: string | null;
    circuitOpen: boolean;
    promote: string | null;
    canary: string | null;
    submit: string | null;
    dispatch: string | null;
    deps: readonly TaskPrereqEntry[];
  },
  summary: string,
): string | null {
  const sections: string[] = [];
  const seen = new Set<string>();
  const push = (heading: string, raw: string | null): void => {
    const v = raw?.trim() ?? '';
    if (!v || seen.has(v)) return;
    seen.add(v);
    const fmt = v.includes('\\n') ? v.replace(/\\n/g, '\n').replace(/\\"/g, '"') : v;
    sections.push(`${heading}:\n${fmt}`);
  };
  const rawErrs = new Set([fields.promote, fields.canary, fields.submit, fields.dispatch].map((s) => s?.trim() ?? '').filter(Boolean));
  if (fields.blockedReason && !rawErrs.has(fields.blockedReason.trim())) push('Blocked reason', fields.blockedReason);
  if (fields.parkedReason && !rawErrs.has(fields.parkedReason.trim())) push('Parked reason', fields.parkedReason);
  if (fields.deps.length > 0) {
    const rows = fields.deps.map((d) => (d.title && d.title !== d.id ? `- ${d.id}: ${d.title}` : `- ${d.id}`));
    sections.push(`Unresolved prerequisites (${fields.deps.length}):\n${rows.join('\n')}`);
  }
  push('Last promote error', fields.promote);
  push('Last canary error', fields.canary);
  push('Last submit error', fields.submit);
  push('Last dispatch error', fields.dispatch);
  const flags: string[] = [];
  if (fields.parkedStage) flags.push(`stage=${fields.parkedStage}`);
  if (fields.circuitOpen) flags.push('circuit_open=true (retry limit reached)');
  if (flags.length > 0) sections.push(`State: ${flags.join(', ')}`);
  if (sections.length === 0) return null;
  const joined = sections.join('\n\n');
  if (sections.length === 1) {
    const idx = joined.indexOf(':\n');
    if (idx >= 0) {
      const body = joined.slice(idx + 2);
      if (!body.includes('\n') && summary.includes(body.trim())) return null;
    }
  }
  return clipChars(joined, MAX_BLOCKER_DETAIL_CHARS);
}

/**
 * Resolves the canonical typed blocker explanation for a blocked or prerequisite-gated task.
 * Mirrors `plugins/tasks/src/blocker.rs`; never falls back to stale `active_form`.
 */
export function resolveTaskBlocker(
  task: TaskRow,
  opts: {
    readonly unresolvedPrereqs?: readonly TaskPrereqEntry[] | undefined;
    readonly byId?: ReadonlyMap<string, TaskRow> | undefined;
    readonly viewerHandle?: string | undefined;
    readonly includeDetail?: boolean | undefined;
    readonly overlayBody?: Readonly<Record<string, unknown>> | null | undefined;
  } = {},
): TaskBlocker | null {
  if (isTerminalStatus(task.status)) return null;
  const ov = opts.overlayBody ?? null;
  const pick = (v: string | null | undefined, k: string): string | null =>
    asString(v) ?? (ov ? asString(ov[k]) : null);
  const tags = task.tags.map((t) => t.toLowerCase());
  const blockedReasonRaw = pick(task.blocked_reason, 'blocked_reason');
  const parkedReasonRaw = pick(task.parked_reason, 'parked_reason');
  const parkedStage = pick(task.parked_stage, 'parked_stage');
  const promote = pick(task.last_promote_error, 'last_promote_error');
  const canary = pick(task.last_canary_error, 'last_canary_error');
  const submit = pick(task.last_submit_error, 'last_submit_error');
  const dispatch = pick(task.last_dispatch_error, 'last_dispatch_error');
  const circuitOpen = task.circuit_open === true || ov?.['circuit_open'] === true || tags.includes('circuit-open');
  const deps = opts.unresolvedPrereqs ?? unresolvedPrereqsOf(task, opts.byId ?? EMPTY_TASK_INDEX);
  const detailFields = {
    blockedReason: blockedReasonRaw, parkedReason: parkedReasonRaw, parkedStage,
    circuitOpen, promote, canary, submit, dispatch, deps,
  };

  if (task.blocker && task.blocker.summary.trim() && (task.status === 'blocked' || task.blocker.category === 'dependency')) {
    let summary = task.blocker.summary;
    let target = task.blocker.target;
    const cleanViewer = normalizeHumanHandle(opts.viewerHandle ?? '');
    if (task.blocker.category === 'waiting' && cleanViewer && target === `@${cleanViewer}`) {
      const from = `Waiting on @${cleanViewer}`;
      if (summary.startsWith(from)) summary = `Waiting on you${summary.slice(from.length)}`;
      target = 'you';
    }
    const detail = opts.includeDetail
      ? (task.blocker.detail ?? buildBlockerDetail(detailFields, summary))
      : task.blocker.detail;
    return Object.freeze({
      ...task.blocker,
      summary,
      ...(target ? { target } : {}),
      ...(detail ? { detail } : {}),
    });
  }

  if (task.status !== 'blocked') {
    if (deps.length === 0) return null;
    const summary = formatDepBlockerSummary(deps);
    const detail = opts.includeDetail && deps.length > 2 ? buildBlockerDetail(detailFields, summary) : null;
    return Object.freeze({
      category: 'dependency',
      label: 'Dependency',
      summary,
      dependency_count: deps.length,
      ...(detail ? { detail } : {}),
    });
  }

  const rawErrors = [promote, canary, submit, dispatch].filter((e): e is string => Boolean(e));
  const isStopped = parkedStage?.toLowerCase() === 'stopped';
  const hasCancelled = tags.includes('cancelled') || tags.includes('canceled');
  const stageMeta = parkedStage ? BLOCKER_STAGE_LABELS[parkedStage.toLowerCase()] : undefined;
  const explicitParked = parkedReasonRaw && (
    isStopped || hasCancelled || (!rawErrors.includes(parkedReasonRaw) && !(circuitOpen && stageMeta && rawErrors.length === 0))
  ) ? parkedReasonRaw : null;
  const explicitBlocked = blockedReasonRaw && !rawErrors.includes(blockedReasonRaw) ? blockedReasonRaw : null;
  const decisionQ = asString(task.decision?.question);

  const failure = pickTaskFailure({
    parkedStage, parkedReason: parkedReasonRaw, circuitOpen, hasCancelled,
    promote, canary, submit, dispatch, includeDispatch: true,
  });
  const failureSummary = failure
    ? (() => {
      const rem = MAX_BLOCKER_SUMMARY_CHARS - failure.label.length - 2;
      let cause: string;
      if (failure.raw) {
        const short = summarizeTaskErrorLine(failure.raw, rem);
        cause = failure.stage === 'canary' && short && !/canary/i.test(short) ? `canary — ${short}` : short;
      } else if (circuitOpen) cause = 'retry limit reached (circuit open)';
      else if (failure.stage === 'canary') cause = 'canary check failed';
      else cause = 'stopped after stage error';
      return formatPrefixedBlocker(failure.label, cause);
    })()
    : null;

  const finish = (
    category: TaskBlockerCategory,
    label: string,
    summary: string,
    stage?: string | null,
    target?: string | null,
  ): TaskBlocker => {
    const detail = opts.includeDetail ? buildBlockerDetail(detailFields, summary) : null;
    return Object.freeze({
      category,
      label,
      summary,
      ...(stage ? { stage } : {}),
      ...(target ? { target } : {}),
      ...(deps.length > 0 ? { dependency_count: deps.length } : {}),
      ...(circuitOpen ? { circuit_open: true } : {}),
      ...(detail ? { detail } : {}),
    });
  };

  const rank: Record<string, number> = { human: 0, external: 1, role: 2, agent: 3 };
  const pickWaits = (includeAgents: boolean): TaskWaitingEntry[] =>
    (task.waiting_on ?? [])
      .filter((w) => w.target.trim().length > 0 && (includeAgents || resolveWaitingEntryKind(w) !== 'agent'))
      .sort((a, b) => (rank[resolveWaitingEntryKind(a)] ?? 4) - (rank[resolveWaitingEntryKind(b)] ?? 4));
  const fmtWaits = (list: readonly TaskWaitingEntry[]): string => {
    const first = formatBlockerWaitTarget(list[0]!, opts.viewerHandle);
    if (list.length === 1) return first;
    if (list.length === 2) return `${first}, ${formatBlockerWaitTarget(list[1]!, opts.viewerHandle)}`;
    return `${first} (+${list.length - 1} more)`;
  };

  const waits = pickWaits(false);
  if (waits.length > 0) {
    const target = fmtWaits(waits);
    const ask = decisionQ ?? explicitBlocked ?? explicitParked ?? failureSummary;
    return finish('waiting', 'Waiting', formatWaitingSummary(target, ask), null, target);
  }
  if (decisionQ) {
    return finish('waiting', 'Waiting', formatWaitingSummary('owner', decisionQ), null, 'owner');
  }
  const bk = task.blocked_kind ?? normalizeBlockedKind(ov?.['blocked_kind']);
  if (explicitBlocked) {
    if (bk === 'owner') return finish('waiting', 'Waiting', formatWaitingSummary('owner', explicitBlocked), null, 'owner');
    if (bk === 'external') return finish('waiting', 'Waiting', formatWaitingSummary('external', explicitBlocked), null, 'external');
    if (bk === 'parked') return finish('parked', 'Parked', formatPrefixedBlocker('Parked', explicitBlocked.replace(/^parked:/i, '')), parkedStage);
    if (bk === 'dependency') {
      const s = deps.length > 0 ? formatDepBlockerSummary(deps) : formatPrefixedBlocker('Blocked by dependency', explicitBlocked);
      return finish('dependency', 'Dependency', s);
    }
    return finish('other', 'Blocked', oneLineBlocker(explicitBlocked, MAX_BLOCKER_SUMMARY_CHARS));
  }
  if (isStopped || hasCancelled) {
    const r = (explicitParked ?? (isStopped ? 'stopped by operator' : 'cancelled')).replace(/^parked:/i, '');
    return finish('parked', 'Parked', formatPrefixedBlocker('Parked', r), isStopped ? 'stopped' : null);
  }
  if (deps.length > 0) {
    return finish('dependency', 'Dependency', formatDepBlockerSummary(deps));
  }
  if (explicitParked) {
    return finish('parked', 'Parked', formatPrefixedBlocker('Parked', explicitParked.replace(/^parked:/i, '')), parkedStage);
  }
  if (failure && failureSummary) {
    return finish('failure', failure.label, failureSummary, failure.stage);
  }
  const agentWaits = pickWaits(true);
  if (agentWaits.length > 0) {
    const target = fmtWaits(agentWaits);
    return finish('waiting', 'Waiting', formatWaitingSummary(target, null), null, target);
  }
  if (tags.includes('parked') || bk === 'parked') {
    return finish('parked', 'Parked', 'Parked: no reason recorded', parkedStage);
  }
  if (bk === 'owner') return finish('waiting', 'Waiting', 'Waiting on owner: decision or input needed', null, 'owner');
  if (bk === 'external') return finish('waiting', 'Waiting', 'Waiting on external input', null, 'external');
  if (bk === 'dependency') return finish('dependency', 'Dependency', 'Blocked by prerequisite task');
  const blockedSub = task.rollup?.leaf_counts['blocked'] ?? 0;
  if (isContainerTask(task) && blockedSub > 0) {
    return finish('dependency', 'Dependency', blockedSub === 1 ? '1 subtask blocked' : `${blockedSub} subtasks blocked`);
  }
  return finish('other', 'Blocked', 'Blocked — no reason recorded');
}

function pickTaskFailure(fields: {
  parkedStage: string | null;
  parkedReason: string | null;
  circuitOpen: boolean;
  hasCancelled: boolean;
  promote: string | null;
  canary: string | null;
  submit: string | null;
  dispatch: string | null;
  includeDispatch: boolean;
}): { stage: string; label: string; raw: string | null } | null {
  const dispatch = fields.includeDispatch ? fields.dispatch : null;
  const stageMeta = fields.parkedStage ? BLOCKER_STAGE_LABELS[fields.parkedStage.toLowerCase()] : undefined;
  let picked: { stage: string; label: string; raw: string | null } | null = null;
  if (stageMeta) {
    const [st, label] = stageMeta;
    const matched = st === 'promote' ? (fields.promote ?? fields.canary)
      : st === 'canary' ? (fields.canary ?? fields.promote)
        : st === 'submit' ? fields.submit : dispatch;
    if (matched) picked = { stage: st, label, raw: matched };
  }
  if (!picked) {
    if (fields.promote) picked = { stage: 'promote', label: 'Promote failed', raw: fields.promote };
    else if (fields.canary) picked = { stage: 'canary', label: 'Promote failed', raw: fields.canary };
    else if (fields.submit) picked = { stage: 'submit', label: 'Submit failed', raw: fields.submit };
    else if (dispatch) picked = { stage: 'dispatch', label: 'Dispatch failed', raw: dispatch };
    else if (stageMeta) {
      picked = {
        stage: stageMeta[0],
        label: stageMeta[1],
        raw: fields.circuitOpen && !fields.hasCancelled ? fields.parkedReason : null,
      };
    } else if (fields.circuitOpen) {
      picked = { stage: 'dispatch', label: 'Dispatch failed', raw: null };
    }
  }
  if (!fields.includeDispatch && picked?.stage === 'dispatch') return null;
  return picked;
}

const STEP_DONE_RE = /^\s*(?:[-*]\s*)?\[[xX]\]/;
const STEP_CAP_CAUSE_RE = /^turn step cap reached:\s*step\s+(\d+)\s+exceeds\s+max_steps_per_turn\s+(\d+)$/i;
const STEP_ABORT_CAUSE_RE = /^step aborted:\s*(.+)$/i;
const LEGACY_RETRY_ASK_RE = /^retry-capped\s*\((\d+)\/(\d+)(?:\s+(submit))?/i;
const LEGACY_CIRCUIT_ASK_RE = /^circuit-open\s*[·:]\s*(.+)$/i;
const LEGACY_PEEL_ASK_RE = /^peeled\s+(\d+)x(?:\s*·\s*(.+))?$/i;
const LEGACY_IDLE_ASK_RE = /^idle\s+(\d+[mhd](?:\s+\d+m)?)\b/i;

function humanizeStallCause(raw: string): string {
  const clean = raw.trim();
  const cap = STEP_CAP_CAUSE_RE.exec(clean);
  if (cap) return `Hit the ${cap[2]}-step turn limit (step ${cap[1]}) before handing off for review.`;
  const abort = STEP_ABORT_CAUSE_RE.exec(clean);
  if (abort) return `Step aborted: ${abort[1]!.trim()}`;
  return clean;
}

function formatStallProgress(task: TaskRow): string | null {
  const steps = task.steps ?? [];
  const total = steps.length;
  const done = total > 0 ? steps.filter((s) => STEP_DONE_RE.test(s)).length : 0;
  const stepPart = total > 0 ? `${done}/${total} ${total === 1 ? 'step' : 'steps'} done` : '';
  let activePart = '';
  if (task.status === 'approved' && task.change?.state?.trim()) {
    activePart = oneLineBlocker(task.change.state, 120);
  } else if (task.status !== 'blocked' && task.active_form?.trim()) {
    activePart = oneLineBlocker(task.active_form, 120);
  }
  const joined = [stepPart, activePart].filter(Boolean).join(' · ');
  return joined || null;
}

function formatStallActorStatus(state: StallActorState, tool: string | null): string {
  if (state === 'working') return tool ? `still running (${tool})` : 'still running';
  if (state === 'idle') return 'online, idle';
  if (state === 'stale') return 'no recent heartbeat';
  return 'stopped (offline)';
}

/**
 * Builds a plain-English, UI-ready diagnosis and contextual action recommendation for a
 * `stalled` task card or detail banner, including legacy/minimal payloads lacking `attention.stall`.
 */
export function resolveTaskStallDiagnosis(
  task: TaskRow,
  attention: TaskAttention | null | undefined,
  opts: {
    readonly nowMs?: number | undefined;
    readonly deferMs?: number | undefined;
    readonly includeDetail?: boolean | undefined;
    readonly overlayBody?: Readonly<Record<string, unknown>> | null | undefined;
  } = {},
): TaskStallDiagnosis | null {
  if (!attention || attention.reason !== 'stalled') return null;
  const nowMs = opts.nowMs ?? Date.now();
  const deferMs = typeof opts.deferMs === 'number' && Number.isFinite(opts.deferMs) && opts.deferMs >= 60_000
    ? Math.floor(opts.deferMs)
    : DEFAULT_TASK_DEFER_MS;
  const deferLabel = `Defer ${formatTaskCompactDuration(deferMs)}`;
  const stall = attention.stall ?? null;
  const kind: StallKind = attention.stall_kind ?? 'idle_past_sla';
  const ov = opts.overlayBody ?? null;
  const pick = (v: string | null | undefined, k: string): string | null =>
    asString(v) ?? (ov ? asString(ov[k]) : null);
  const tags = task.tags.map((t) => t.toLowerCase());
  const blockedReason = pick(task.blocked_reason, 'blocked_reason');
  const parkedReason = pick(task.parked_reason, 'parked_reason');
  const parkedStage = pick(task.parked_stage, 'parked_stage');
  const promote = pick(task.last_promote_error, 'last_promote_error');
  const canary = pick(task.last_canary_error, 'last_canary_error');
  const submit = pick(task.last_submit_error, 'last_submit_error');
  const dispatch = pick(task.last_dispatch_error, 'last_dispatch_error');
  const circuitOpen = stall?.circuit_open === true
    || task.circuit_open === true
    || ov?.['circuit_open'] === true
    || tags.includes('circuit-open');
  const hasCancelled = tags.includes('cancelled') || tags.includes('canceled');
  const hasSubmitted = Boolean(task.change?.submitted_change);
  const canRetry = !hasSubmitted
    && !(kind === 'idle_past_sla' && (task.status === 'in_review' || task.status === 'approved'));
  const canUnblock = task.status === 'blocked' && !hasSubmitted;

  const actor = stall?.actor ?? null;
  const actorState = stall?.actor_state ?? null;
  const actorTool = stall?.actor_tool ?? null;
  const actorRole: 'Worker' | 'Reviewer' = task.status === 'in_review' ? 'Reviewer' : 'Worker';
  const actorStatusText = actorState ? formatStallActorStatus(actorState, actorTool) : null;
  const progress = formatStallProgress(task);
  const ask = attention.ask.trim();

  const pickFail = (includeDispatch: boolean) => pickTaskFailure({
    parkedStage, parkedReason, circuitOpen, hasCancelled,
    promote, canary, submit, dispatch, includeDispatch,
  });

  let tone: 'danger' | 'warn' = 'danger';
  let badgeLabel = stall?.label ?? 'Stalled';
  let headline = '';
  let causeLabel: 'Why' | 'Prior error' | 'Last error' | null = null;
  let cause: string | null = null;
  let conflicts: string | null = null;
  let primaryAction: TaskStallPrimaryAction = 'retry';
  let guidance = '';
  let allConflicts: readonly string[] = [];

  if (kind === 'retry_capped') {
    const legacy = LEGACY_RETRY_ASK_RE.exec(ask);
    const count = stall?.count ?? (legacy ? Number(legacy[1]) : null);
    const limit = stall?.limit ?? (legacy ? Number(legacy[2]) : null);
    const isExternal = stall?.stage === 'external'
      || (task.status === 'blocked' && task.blocked_kind === 'external' && !tags.includes('circuit-open'));
    const fail = pickFail(true);
    const preferSubmit = (stall?.stage === 'submit' || Boolean(legacy?.[3]))
      && (!fail || fail.stage === 'dispatch');
    const stage = stall?.stage ?? (isExternal ? 'external' : preferSubmit ? 'submit' : (fail?.stage ?? 'dispatch'));
    const failCause = (!preferSubmit && fail?.raw) ? summarizeTaskErrorLine(fail.raw, 200) : null;
    const blockedCause = blockedReason ? summarizeTaskErrorLine(blockedReason, 200) : null;
    let rawCause = stall?.cause ?? (isExternal || tags.includes('circuit-open')
      ? (blockedCause ?? failCause)
      : (failCause ?? blockedCause));
    if (!rawCause && ask) {
      const cm = LEGACY_CIRCUIT_ASK_RE.exec(ask);
      if (cm) {
        rawCause = cm[1]!.trim();
      } else if (
        !/^(?:circuit-open|retry-capped\b|blocked on (?:an )?external failure|stopped after |stalled\s*[—-])/i.test(ask)
      ) {
        rawCause = ask;
      }
    }
    if (isExternal) {
      badgeLabel = stall?.label ?? 'External failure';
      headline = 'Blocked on an external failure';
    } else {
      const noun = stage === 'submit' ? 'submit'
        : stage === 'promote' ? 'promote'
          : stage === 'canary' ? 'canary'
            : 'worker';
      badgeLabel = stall?.label
        ?? (stage === 'submit' ? 'Submit failed'
          : stage === 'promote' || stage === 'canary' ? 'Promote failed'
            : 'Dispatch failed');
      headline = count && limit
        ? `Stopped after ${count} of ${limit} ${noun} ${limit === 1 ? 'attempt' : 'attempts'}`
        : `Stopped after repeated ${noun} failures`;
    }
    causeLabel = 'Why';
    cause = rawCause
      ? humanizeStallCause(rawCause)
      : 'No error message was recorded. Open Details to check the thread and timeline.';
    if (hasSubmitted) {
      primaryAction = 'inspect';
      guidance = 'Change is already submitted. Open Details to inspect the failure, defer, or park to hold.';
    } else if (actorState === 'working') {
      primaryAction = 'defer';
      guidance = `A worker is still running. ${deferLabel} to let it finish, or inspect before retrying.`;
    } else if (isExternal && canUnblock) {
      primaryAction = 'unblock';
      guidance = 'Unblock once the external issue clears, retry to requeue, or park to hold.';
    } else {
      primaryAction = 'retry';
      guidance = 'Auto-retries are paused. Retry to run another attempt, inspect to split or debug, or park to hold.';
    }
  } else if (kind === 'conflict_peeled') {
    const legacy = LEGACY_PEEL_ASK_RE.exec(ask);
    const count = stall?.count ?? (task.change?.peel_count && task.change.peel_count > 0 ? task.change.peel_count : null)
      ?? (legacy ? Number(legacy[1]) : null);
    const changeFiles = task.change?.conflict_files ?? [];
    const stallFiles = stall?.conflict_files ?? [];
    allConflicts = changeFiles.length > 0
      ? changeFiles
      : stallFiles.length > 0
        ? stallFiles
        : (legacy?.[2]?.trim() ? [legacy[2].trim()] : []);
    if (allConflicts.length > 0) {
      const shown = allConflicts.slice(0, 3).join(', ');
      conflicts = allConflicts.length > 3 ? `${shown} (+${allConflicts.length - 3} more)` : shown;
    }
    badgeLabel = stall?.label ?? 'Merge conflict';
    headline = count && count > 0
      ? `Pulled from merge train ${count} ${count === 1 ? 'time' : 'times'} due to conflicts`
      : 'Pulled from merge train due to conflicts';
    const fail = pickFail(false);
    const rawCause = stall?.cause ?? (fail?.raw ? summarizeTaskErrorLine(fail.raw, 200) : null);
    if (rawCause) {
      causeLabel = 'Last error';
      cause = humanizeStallCause(rawCause);
    }
    if (actorState === 'working') {
      primaryAction = 'defer';
      guidance = `A worker is still running. ${deferLabel} to let it finish, or inspect conflicts.`;
    } else if (canRetry) {
      primaryAction = 'retry';
      guidance = 'Retry to requeue for rebase, inspect conflicting files, or park until overlapping work lands.';
    } else {
      primaryAction = 'inspect';
      guidance = 'Open Details to inspect conflicting files, defer, or park until overlapping work lands.';
    }
  } else {
    tone = 'warn';
    const hasExtWait = (task.waiting_on ?? []).some((w) => resolveWaitingEntryKind(w) === 'external');
    const stage = stall?.stage ?? (hasExtWait ? 'external' : task.status);
    const elapsedMs = attention.since_ms > 0 ? Math.max(0, nowMs - attention.since_ms) : 0;
    const elapsedStr = elapsedMs > 0
      ? formatTaskCompactDuration(elapsedMs)
      : (LEGACY_IDLE_ASK_RE.exec(ask)?.[1] ?? '');
    const forPart = elapsedStr ? ` for ${elapsedStr}` : '';
    const slaPart = stall?.sla_ms && stall.sla_ms > 0
      ? ` (${formatTaskCompactDuration(stall.sla_ms)} threshold)`
      : '';
    if (stage === 'external') {
      badgeLabel = stall?.label ?? 'External wait';
      headline = `Waiting on external dependency${forPart}${slaPart}`;
      const rawCause = stall?.cause ?? (blockedReason ? oneLineBlocker(blockedReason, 200) : null);
      if (rawCause) {
        causeLabel = 'Why';
        cause = humanizeStallCause(rawCause);
      }
    } else if (stage === 'in_review') {
      badgeLabel = stall?.label ?? 'Quiet in review';
      headline = `No task update${forPart} while in review${slaPart}`;
    } else if (stage === 'approved') {
      badgeLabel = stall?.label ?? 'Waiting to land';
      headline = `No task update${forPart} while approved${slaPart}`;
      const fail = pickFail(false);
      const rawCause = stall?.cause ?? (fail?.raw ? summarizeTaskErrorLine(fail.raw, 200) : null);
      if (rawCause) {
        causeLabel = 'Last error';
        cause = humanizeStallCause(rawCause);
      }
    } else {
      badgeLabel = stall?.label ?? 'No recent update';
      headline = `No task update${forPart} while in progress${slaPart}`;
      const fail = pickFail(true);
      const rawCause = stall?.cause ?? (fail?.raw ? summarizeTaskErrorLine(fail.raw, 200) : null);
      if (rawCause) {
        causeLabel = 'Prior error';
        cause = humanizeStallCause(rawCause);
      }
    }
    if (actorState === 'working') {
      primaryAction = 'defer';
      guidance = canRetry
        ? `${actorRole} is still active — no update was posted yet. ${deferLabel} to keep waiting, or check Details before retrying.`
        : `${actorRole} is still active — no update was posted yet. ${deferLabel} to keep waiting, or open Details to check progress.`;
    } else if (task.status === 'in_review') {
      primaryAction = 'inspect';
      guidance = `Check Details for review status, ${deferLabel.toLowerCase()} to wait longer, or park to hold.`;
    } else if (task.status === 'approved') {
      primaryAction = 'inspect';
      guidance = `Check Details for landing status, ${deferLabel.toLowerCase()} to wait longer, or park to hold.`;
    } else if (stage === 'external') {
      primaryAction = 'defer';
      guidance = `${deferLabel} while waiting, check Details, or park to hold.`;
    } else if (actorState === 'offline' || actorState === 'stale') {
      primaryAction = canRetry ? 'retry' : 'inspect';
      guidance = 'No active worker update. Retry to requeue, check Details, or park to hold.';
    } else {
      primaryAction = 'inspect';
      guidance = canRetry
        ? `Check Details to see if work is stuck, retry to requeue, or ${deferLabel.toLowerCase()} to wait.`
        : `Check Details to see if work is stuck, ${deferLabel.toLowerCase()} to wait, or park to hold.`;
    }
  }

  let detail: string | null = null;
  if (opts.includeDetail) {
    const includeDispatchDetail = !(kind === 'idle_past_sla'
      && (task.status === 'in_review' || task.status === 'approved'));
    const baseDetail = buildBlockerDetail(
      {
        blockedReason, parkedReason, parkedStage, circuitOpen,
        promote, canary, submit, dispatch: includeDispatchDetail ? dispatch : null, deps: [],
      },
      cause ?? headline,
    );
    const conflictSec = allConflicts.length > 0
      ? `Conflicting files (${allConflicts.length}):\n${allConflicts.map((f) => `- ${f}`).join('\n')}`
      : null;
    const parts = [conflictSec, baseDetail].filter((p): p is string => Boolean(p));
    detail = parts.length > 0 ? clipChars(parts.join('\n\n'), MAX_BLOCKER_DETAIL_CHARS) : null;
  }

  return Object.freeze({
    kind,
    tone,
    badgeLabel,
    headline,
    causeLabel,
    cause,
    conflicts,
    actorRole,
    actor,
    actorState,
    actorStatusText,
    progress,
    guidance,
    primaryAction,
    canRetry,
    canUnblock,
    detail,
  });
}

/** Returns the secondary card subtitle for a task, never exposing stale `active_form` on blocked tasks. */
export function resolveTaskSubtitle(task: TaskRow): string {
  if (task.status === 'blocked') return '';
  return task.active_form || task.summary || '';
}

export function startOfLocalDayMs(nowMs: number): number {
  const d = new Date(nowMs);
  d.setHours(0, 0, 0, 0);
  return d.getTime();
}

export function unresolvedPrereqsOf(
  task: TaskRow,
  byId: ReadonlyMap<string, TaskRow>,
): readonly TaskPrereqEntry[] {
  if (task.prerequisites.length > 0) {
    return task.prerequisites.filter((p) => !p.resolved && p.status !== 'done');
  }
  const out: TaskPrereqEntry[] = [];
  for (const depId of task.depends_on) {
    const dep = byId.get(depId);
    if (!dep) {
      out.push(Object.freeze({ id: depId, exists: false, deleted: false, title: null, status: null, resolved: false, stub: 'Prerequisite unavailable' }));
    } else if (dep.status !== 'done') {
      out.push(Object.freeze({ id: dep.id, exists: true, deleted: false, title: dep.title, status: dep.status, resolved: false }));
    }
  }
  return Object.freeze(out);
}

export function ancestorTrailOf(
  task: TaskRow,
  byId: ReadonlyMap<string, TaskRow>,
): readonly { readonly id: string; readonly title: string }[] {
  const trail: { readonly id: string; readonly title: string }[] = [];
  const seen = new Set<string>([task.id]);
  let curId = task.parent_id;
  while (curId && !seen.has(curId) && trail.length < 12) {
    seen.add(curId);
    const node = byId.get(curId);
    trail.unshift(Object.freeze({ id: curId, title: node?.title ?? curId }));
    curId = node?.parent_id ?? null;
  }
  return Object.freeze(trail);
}

const TASK_TAG_EXCLUDE: SearchTagExclude = {
  tags: new Set(['task', 'waiting']),
  prefixes: ['waiting:', 'status:', 'priority:'],
};

/** Declared `#<tag>` facets surfaced by `tasks.board` inside `<imp-omnibox mode="search">`. */
export const TASK_SEARCH_TAGS: readonly PageSearchTag[] = Object.freeze([
  { tag: 'needs_you', description: 'Needs your action', icon: 'inbox', alwaysShow: true },
  { tag: 'attention', description: 'Needs decision or blocked escalation', icon: 'alert-circle', alwaysShow: true },
  { tag: 'waiting:me', description: 'Waiting on you', icon: 'user', alwaysShow: true },
  { tag: 'waiting', description: 'Has active wait', icon: 'user' },
  { tag: 'reason:decision', description: 'Decision needed', icon: 'alert-circle' },
  { tag: 'reason:review', description: 'Awaiting your review', icon: 'eye' },
  { tag: 'reason:triage', description: 'Awaiting triage', icon: 'inbox' },
  { tag: 'reason:stalled', description: 'Stalled or failed', icon: 'alert-triangle' },
  { tag: 'in_progress', description: 'In progress', icon: 'bot', alwaysShow: true },
  { tag: 'in_review', description: 'In review', icon: 'eye', alwaysShow: true },
  { tag: 'blocked', description: 'Blocked tasks', icon: 'alert-triangle', alwaysShow: true },
  { tag: 'todo', description: 'Todo', icon: 'square' },
  { tag: 'approved', description: 'Approved', icon: 'check' },
  { tag: 'needs_decision', description: 'Needs decision', icon: 'alert-circle' },
  { tag: 'done', description: 'Done', icon: 'check-circle', alwaysShow: true },
  { tag: 'archived', description: 'Archived', icon: 'folder' },
  { tag: 'working', description: 'Actively in progress', icon: 'bot' },
  { tag: 'container', description: 'Container task with subtasks', icon: 'folder' },
  { tag: 'proposal', description: 'Proposed grouping', icon: 'folder' },
]);

function formatTaskWaitingTag(entry: TaskWaitingEntry): string | null {
  const kind = resolveWaitingEntryKind(entry);
  const id = stripAt(entry.target).replace(/^(?:human|agent|role|external):/i, '').trim().toLowerCase();
  if (!id) return null;
  const tok = `waiting:${kind}:${id}`;
  return isSearchTagBody(tok) ? tok : null;
}

function collectRealTaskTags(task: TaskRow): string[] {
  const out = new Set<string>();
  for (const raw of task.tags) {
    const t = sanitizeNodeSearchTag(raw, TASK_TAG_EXCLUDE);
    if (t) out.add(t);
  }
  return [...out];
}

/**
 * Collects canonical lowercase `#` search tags for a task, deriving `#waiting*` strictly
 * from typed `waiting_on` / `descendant_waiting` entries (never raw `waiting:*` node tags).
 */
export function collectTaskSearchTags(task: TaskRow, viewerHandle?: string): readonly string[] {
  const out = new Set<string>();
  out.add(task.status);
  out.add(`status:${task.status}`);
  if (Number.isFinite(task.priority)) out.add(`priority:${Math.trunc(task.priority)}`);
  const waitMe = isWaitingOnYouTask(task, viewerHandle);
  const att = resolveTaskAttention(task, viewerHandle ? { viewerHandle } : {});
  if (att) {
    out.add('needs_you');
    out.add(`reason:${att.reason}`);
  }
  if (waitMe || isBlockedEscalationTask(task, viewerHandle) || att !== null) out.add('attention');
  if (task.status === 'in_progress' || (task.rollup?.active_leaves ?? 0) > 0) out.add('working');
  const entries = [...(task.waiting_on ?? []), ...(task.descendant_waiting ?? [])];
  if (waitMe || entries.length > 0) out.add('waiting');
  if (waitMe) out.add('waiting:me');
  for (const w of entries) {
    const ct = formatTaskWaitingTag(w);
    if (ct) out.add(ct);
  }
  if (isContainerTask(task)) out.add('container');
  if (task.channel) {
    const ch = sanitizeNodeSearchTag(`channel:${task.channel}`, TASK_TAG_EXCLUDE);
    if (ch) out.add(ch);
  }
  for (const t of collectRealTaskTags(task)) out.add(t);
  return [...out];
}

function matchesTaskWaitingToken(task: TaskRow, tok: string, viewerHandle?: string): boolean {
  if (tok === 'waiting:me' || tok === 'waiting:human') {
    return isWaitingOnYouTask(task, viewerHandle);
  }
  const rest = tok.slice('waiting:'.length);
  const entries = [...(task.waiting_on ?? []), ...(task.descendant_waiting ?? [])];
  if (rest.startsWith('@')) {
    const who = stripAgentPrincipal(rest).toLowerCase();
    const active = stripAgentPrincipal(resolveTaskAssignee(task)).toLowerCase();
    return who.length > 0 && (
      entries.some(
        (w) => resolveWaitingEntryKind(w) === 'agent' && stripAgentPrincipal(w.target).toLowerCase() === who,
      )
      || stripAgentPrincipal(task.owner ?? '').toLowerCase() === who
      || (active.length > 0 && active === who)
    );
  }
  if (rest.startsWith('human:') || rest.startsWith('agent:')) {
    return entries.some((w) => formatTaskWaitingTag(w) === tok);
  }
  if (rest.startsWith('role:')) {
    const role = rest.slice(5);
    return entries.some(
      (w) => resolveWaitingEntryKind(w) === 'role' && stripAt(w.target).replace(/^role:/i, '').toLowerCase() === role,
    );
  }
  if (rest.startsWith('external:')) {
    const ext = rest.slice(9);
    return entries.some((w) => resolveWaitingEntryKind(w) === 'external' && w.target.toLowerCase().includes(ext))
      || (task.status === 'blocked' && task.blocked_kind === 'external');
  }
  return entries.some((w) => w.target.toLowerCase().includes(rest));
}

export function collectTaskActors(task: TaskRow): readonly string[] {
  const out: string[] = [];
  const seen = new Set<string>();
  const push = (raw: string | null | undefined): void => {
    const clean = raw?.trim() ?? '';
    if (!clean) return;
    const lc = clean.toLowerCase();
    if (seen.has(lc)) return;
    seen.add(lc);
    out.push(clean);
  };
  for (const a of task.edges?.assigned_to ?? []) push(a);
  for (const a of task.edges?.working_on ?? []) push(a);
  for (const a of task.edges?.review_by ?? []) push(a);
  push(task.dispatched_worker);
  push(task.dispatched_reviewer);
  push(task.assignee);
  push(task.owner);
  for (const r of task.reviewers ?? []) push(r);
  for (const r of task.review?.reviewers ?? []) push(r);
  return out;
}

export function matchesTaskOwner(task: TaskRow, wantRaw: string, viewerHandle?: string): boolean {
  const want = wantRaw.trim().toLowerCase();
  if (!want) return true;
  const actors = collectTaskActors(task);
  if (want === 'unassigned') {
    return actors.every((a) => a.toLowerCase().startsWith('role:') || isSyntheticTaskPrincipal(a));
  }
  if (want === 'me') {
    return actors.some((a) => {
      const lc = a.toLowerCase();
      if (lc.startsWith('human:')) return isViewerHumanTarget(a, viewerHandle);
      if (lc.includes(':')) return false;
      const cleanViewer = normalizeHumanHandle(viewerHandle ?? '');
      const bare = normalizeHumanHandle(a);
      return bare === 'owner' || bare === 'human' || (Boolean(cleanViewer) && bare === cleanViewer);
    });
  }
  const bare = want.replace(/^@+/, '');
  return actors.some((a) => {
    const al = a.toLowerCase();
    return al === bare
      || al.replace(/^agent:/, '') === bare
      || al.replace(/^human:/, '') === bare;
  });
}

export function matchesTaskRole(task: TaskRow, wantRaw: string): boolean {
  const bare = wantRaw.trim().toLowerCase().replace(/^role:/, '');
  if (!bare) return true;
  const full = `role:${bare}`;
  const inActors = [
    ...(task.edges?.assigned_to ?? []),
    ...(task.edges?.review_by ?? []),
    ...(task.reviewers ?? []),
    ...(task.review?.reviewers ?? []),
  ].some((a) => a.trim().toLowerCase() === full);
  if (inActors) return true;
  return (task.waiting_on ?? []).some(
    (w) => resolveWaitingEntryKind(w) === 'role' && stripAt(w.target).replace(/^role:/i, '').toLowerCase() === bare,
  );
}

export function matchesTaskStage(task: TaskRow, stage: TaskStageFilter, att: TaskAttention | null): boolean {
  switch (stage) {
    case 'queued':
      return task.status === 'todo';
    case 'in_progress':
      return task.status === 'in_progress';
    case 'in_review':
      return task.status === 'in_review';
    case 'merge_train':
      return task.status === 'approved';
    case 'done':
      return task.status === 'done';
    case 'blocked':
      return task.status === 'blocked' || att?.reason === 'stalled';
  }
}

const clipSearchText = (raw: string, max: number): string => {
  const s = raw.replace(/\s+/g, ' ').trim();
  return s.length <= max ? s : `${s.slice(0, max - 1).trimEnd()}\u2026`;
};

/** Builds page-scoped search entries for `tasks.board` rows (incl. collapsed batches/workstreams) & peer items. */
export function buildTaskSearchItems(
  entries: readonly { readonly task: TaskRow; readonly category: string; readonly workstream?: string }[],
  opts: {
    readonly viewerHandle?: string;
    readonly proposals?: readonly TaskProposal[];
    readonly triageItems?: readonly TaskTriageItem[];
    readonly inboxItems?: readonly TaskInboxItem[];
    readonly formatStatus?: (status: TaskStatus) => string;
    readonly resolveTaskTarget?: (taskId: string) => HTMLElement | null;
    readonly resolveProposalTarget?: (proposalId: string) => HTMLElement | null;
    readonly resolvePeerTarget?: (navKey: string) => HTMLElement | null;
    readonly onSelectTask?: (taskId: string) => void;
  } = {},
): readonly PageSearchItem[] {
  const out: PageSearchItem[] = [];
  const seen = new Set<string>();
  for (const { task: t, category, workstream } of entries) {
    if (seen.has(t.id)) continue;
    seen.add(t.id);
    const assignee = resolveTaskAssignee(t);
    const areas = extractTaskAreas(t);
    const area = primaryAreaOfTask(t) ?? '';
    const st = opts.formatStatus ? opts.formatStatus(t.status) : t.status;
    const prio = `P${Math.trunc(t.priority)}`;
    const realTags = collectRealTaskTags(t);
    const att = resolveTaskAttention(t, opts.viewerHandle ? { viewerHandle: opts.viewerHandle } : {});
    const reviewers = t.review?.reviewers ?? t.reviewers ?? [];
    const changeRef = t.change?.pending_change ?? t.change?.submitted_change ?? '';
    const blocker = t.status === 'blocked' ? resolveTaskBlocker(t, { viewerHandle: opts.viewerHandle }) : null;
    const line = t.status === 'blocked'
      ? (blocker?.summary ?? 'Blocked — no reason recorded')
      : (t.active_form ?? t.summary ?? '');
    const desc = clipSearchText(
      [st, t.id, assignee, area, workstream ?? '', changeRef, line].filter(Boolean).join(' \u00b7 '),
      200,
    );
    const kws = new Set<string>([
      t.id, t.status, st, prio,
      t.owner ?? '', assignee, assignee ? `@${stripAgentPrincipal(assignee)}` : '',
      ...reviewers,
      t.channel ?? '', area, ...areas, ...areas.map((a) => `area:${a}`),
      workstream ?? '', t.parent_title ?? '',
      att?.reason ?? '', att ? `reason:${att.reason}` : '',
      t.change?.pending_change ?? '', t.change?.submitted_change ?? '',
      t.change?.batch_id ? `batch:${t.change.batch_id}` : '',
      t.status === 'blocked' ? '' : (t.active_form ?? ''),
      blocker?.label ?? '', blocker?.summary ?? '', t.summary ?? '',
      ...realTags,
    ].map((s) => s.trim()).filter(Boolean));
    out.push({
      id: `item:${t.id}`,
      label: clipSearchText(t.title || t.id, 120),
      ...(desc ? { description: desc } : {}),
      category,
      badge: prio,
      icon: 'check-square',
      keywords: [...kws],
      tags: collectTaskSearchTags(t, opts.viewerHandle),
      ...(opts.resolveTaskTarget ? { resolveTarget: () => opts.resolveTaskTarget!(t.id) } : {}),
      ...(opts.onSelectTask ? { onSelect: () => opts.onSelectTask!(t.id) } : {}),
    });
  }
  for (const p of opts.proposals ?? []) {
    const pTags = ['proposal', 'attention', 'needs_you', 'reason:triage'];
    if (p.area) {
      const at = sanitizeNodeSearchTag(`area:${p.area}`, TASK_TAG_EXCLUDE);
      if (at) pTags.push(at);
    }
    const desc = clipSearchText([p.area ?? '', p.rule, `${p.members.length} tasks`].filter(Boolean).join(' \u00b7 '), 200);
    out.push({
      id: `item:${p.id}`,
      label: clipSearchText(p.title || p.id, 120),
      ...(desc ? { description: desc } : {}),
      category: 'Triage',
      badge: 'Proposal',
      icon: 'folder',
      keywords: [p.id, 'triage', p.area ?? '', p.rule, ...p.members.map((m) => m.title ?? m.id)].filter(Boolean),
      tags: pTags,
      ...(opts.resolveProposalTarget ? { resolveTarget: () => opts.resolveProposalTarget!(p.id) } : {}),
    });
  }
  for (const tr of opts.triageItems ?? []) {
    const tc = tr.context;
    const label = tc?.headline || tr.title || tr.id;
    const desc = [
      tc?.kind_label || tr.kind,
      tc?.source_label || tr.source,
      tc?.rule_label ?? '',
      ...tr.areas,
      tc?.summary || tc?.why_it_matters || tr.ask,
    ].filter(Boolean).join(' \u00b7 ');
    out.push({
      id: `item:triage:${tr.id}`,
      label: clipSearchText(label, 120),
      description: clipSearchText(desc, 200),
      category: 'Triage',
      badge: `P${tr.priority}`,
      icon: 'inbox',
      keywords: [
        tr.id, 'triage', tr.title, tr.kind, tr.source, tr.author ?? '', ...tr.areas, tr.ask,
        tc?.kind_label ?? '', tc?.source_label ?? '', tc?.rule_id ?? '', tc?.rule_label ?? '',
        tc?.why_it_matters ?? '', tc?.scope_label ?? '',
        ...(tc?.file_scopes ?? []),
        ...(tc?.related_tasks.flatMap((rt) => [rt.id, rt.title ?? '']) ?? []),
      ].filter(Boolean),
      tags: ['attention', 'needs_you', 'reason:triage', ...tr.areas.map((a) => `area:${a}`)],
      ...(opts.resolvePeerTarget ? { resolveTarget: () => opts.resolvePeerTarget!(`triage:${tr.id}`) } : {}),
    });
  }
  for (const ib of opts.inboxItems ?? []) {
    out.push({
      id: `item:inbox:${ib.id}`,
      label: clipSearchText(ib.title || ib.id, 120),
      description: clipSearchText([ib.kind, ib.requester, ib.ask].filter(Boolean).join(' \u00b7 '), 200),
      category: ib.reason === 'review' ? 'Review' : 'Decision',
      badge: ib.reason === 'review' ? 'Review' : 'Decision',
      icon: ib.reason === 'review' ? 'eye' : 'alert-circle',
      keywords: [ib.id, ib.reason, ib.kind, ib.requester, ib.ask].filter(Boolean),
      tags: ['attention', 'needs_you', `reason:${ib.reason}`],
      ...(opts.resolvePeerTarget ? { resolveTarget: () => opts.resolvePeerTarget!(`inbox:${ib.id}`) } : {}),
    });
  }
  return out;
}

export function matchesTaskFilter(
  task: TaskRow,
  filter: TaskFilterInput,
  viewerHandle?: string,
  opts: {
    readonly attention?: TaskAttention | null;
    readonly nowMs?: number;
    readonly sla?: TaskSlaThresholds;
    readonly batchId?: string | null;
  } = {},
): boolean {
  let cachedAreas: readonly string[] | null = null;
  const areasOf = (): readonly string[] => (cachedAreas ??= extractTaskAreas(task));
  let attResolved = opts.attention !== undefined;
  let cachedAtt: TaskAttention | null = opts.attention ?? null;
  const attOf = (): TaskAttention | null => {
    if (!attResolved) {
      attResolved = true;
      cachedAtt = resolveTaskAttention(task, {
        ...(viewerHandle ? { viewerHandle } : {}),
        ...(opts.nowMs !== undefined ? { nowMs: opts.nowMs } : {}),
        ...(opts.sla ? { sla: opts.sla } : {}),
      });
    }
    return cachedAtt;
  };
  const taskBatch = (opts.batchId !== undefined ? opts.batchId : task.change?.batch_id)?.trim().toLowerCase() ?? '';

  const scope = filter.scope.trim().toLowerCase();
  if (scope && scope !== 'all') {
    if (scope === 'waiting:me') {
      if (!isWaitingOnYouTask(task, viewerHandle)) return false;
    } else if (scope.startsWith('area:')) {
      const want = scope.slice(5).trim();
      if (!areasOf().includes(want)) return false;
    } else if (scope.startsWith('channel:')) {
      const want = scope.slice(8).trim();
      if ((task.channel ?? '').toLowerCase() !== want) return false;
    } else if (scope.startsWith('tag:')) {
      const want = scope.slice(4).trim();
      if (!collectRealTaskTags(task).includes(want)) return false;
    } else if (!areasOf().includes(scope)) {
      return false;
    }
  }

  if (filter.filter && filter.filter.trim()) {
    const ft = parseTaskFilterTokens(filter.filter);
    if (ft.needsYou && attOf() === null) return false;
    if (ft.reasons.length > 0) {
      const a = attOf();
      if (!a || !ft.reasons.includes(a.reason)) return false;
    }
    if (ft.owner && !matchesTaskOwner(task, ft.owner, viewerHandle)) return false;
    if (ft.role && !matchesTaskRole(task, ft.role)) return false;
    if (ft.batch && taskBatch !== ft.batch.toLowerCase()) return false;
    if (ft.stage && !matchesTaskStage(task, ft.stage, ft.stage === 'blocked' ? attOf() : null)) return false;
  }

  const rawQ = filter.q.trim();
  const tokens = rawQ ? rawQ.split(/\s+/).filter(Boolean) : [];
  const wantStatus = filter.status.trim().toLowerCase();
  if (wantStatus && wantStatus !== 'all') {
    if (task.status !== wantStatus) return false;
  } else if (
    task.status === 'archived'
    && !tokens.some((t) => {
      const l = t.toLowerCase();
      return l === 'status:archived' || l === '#status:archived' || l === '#archived';
    })
  ) {
    return false;
  }

  if (tokens.length === 0) return true;
  let cachedTags: readonly string[] | null = null;
  for (const rawTok of tokens) {
    const tok = rawTok.toLowerCase();
    if (tok.startsWith('#')) {
      const tag = tok.slice(1);
      if (!tag) continue;
      if (isSearchTagBody(tag)) {
        if (tag.startsWith('waiting:')) {
          if (!matchesTaskWaitingToken(task, tag, viewerHandle)) return false;
          continue;
        }
        if (cachedTags === null) cachedTags = collectTaskSearchTags(task, viewerHandle);
        if (!cachedTags.includes(tag)) return false;
        continue;
      }
    }
    if (tok.startsWith('waiting:')) {
      if (!matchesTaskWaitingToken(task, tok, viewerHandle)) return false;
      continue;
    }
    if (tok.startsWith('status:')) {
      if (task.status !== tok.slice(7)) return false;
      continue;
    }
    if (tok.startsWith('reason:')) {
      if ((attOf()?.reason ?? '') !== tok.slice(7)) return false;
      continue;
    }
    if (tok.startsWith('owner:')) {
      if (!matchesTaskOwner(task, tok.slice(6), viewerHandle)) return false;
      continue;
    }
    if (tok.startsWith('role:')) {
      if (!matchesTaskRole(task, tok.slice(5))) return false;
      continue;
    }
    if (tok.startsWith('batch:')) {
      if (taskBatch !== tok.slice(6)) return false;
      continue;
    }
    if (tok.startsWith('area:')) {
      if (!areasOf().includes(tok.slice(5))) return false;
      continue;
    }
    if (tok.startsWith('channel:')) {
      if ((task.channel ?? '').toLowerCase() !== tok.slice(8)) return false;
      continue;
    }
    const hay = [
      task.id,
      task.title,
      task.summary ?? '',
      task.owner ?? '',
      resolveTaskAssignee(task),
      task.channel ?? '',
      task.active_form ?? '',
      task.blocked_reason ?? '',
      task.parked_reason ?? '',
      task.blocker?.summary ?? '',
      task.parent_title ?? '',
      task.change?.pending_change ?? '',
      task.change?.submitted_change ?? '',
      ...areasOf(),
      ...collectRealTaskTags(task),
    ]
      .join('\n')
      .toLowerCase();
    if (!hay.includes(tok)) return false;
  }
  return true;
}

export function hasActiveBoardFilter(filter: TaskFilterInput): boolean {
  const sc = filter.scope.trim().toLowerCase();
  const st = filter.status.trim().toLowerCase();
  return Boolean(
    (sc && sc !== 'all')
    || (st && st !== 'all')
    || filter.q.trim()
    || (filter.filter ?? '').trim(),
  );
}

/** Returns true when any task-narrowing filter (excluding Explore's `completed` toggle) is active. */
export function hasNarrowingTaskFilter(filter: TaskFilterInput): boolean {
  const sc = filter.scope.trim().toLowerCase();
  const st = filter.status.trim().toLowerCase();
  if ((sc && sc !== 'all') || (st && st !== 'all') || filter.q.trim()) return true;
  if (!filter.filter?.trim()) return false;
  const ft = parseTaskFilterTokens(filter.filter);
  return Boolean(ft.needsYou || ft.reasons.length > 0 || ft.owner || ft.role || ft.batch || ft.stage);
}

/** Returns true when filtering requests `done` or `archived` tasks (requiring `include_archived=true` on list fetch). */
export function needsTerminalTaskFetch(status: string, q = '', filter = ''): boolean {
  const st = status.trim().toLowerCase();
  if (st === 'done' || st === 'archived') return true;
  if (filter.trim() && parseTaskFilterTokens(filter).stage === 'done') return true;
  const rawQ = q.trim().toLowerCase();
  if (!rawQ) return false;
  return rawQ.split(/\s+/).some((tok) =>
    tok === 'status:done' || tok === 'status:archived'
    || tok === '#done' || tok === '#archived'
    || tok === '#status:done' || tok === '#status:archived',
  );
}

/** Returns true when any `scope`/`status`/`filter`/`q` filter is active on the current Tasks tab. */
export function hasActiveTaskViewFilter(state: TaskFilterState): boolean {
  return hasActiveBoardFilter(state);
}

function stripAt(raw: string): string {
  return (typeof raw === 'string' ? raw : '').trim().replace(/^@+/, '').trim();
}

/** Returns true when `handle` is empty or a generic human placeholder. */
export function isGenericHumanHandle(handle: string): boolean {
  return GENERIC_HUMAN_HANDLES.has(handle.trim().toLowerCase());
}

/** Normalizes a human handle or email-form principal into a lowercase ASCII display handle. */
export function normalizeHumanHandle(raw: string): string {
  const s = stripAt(raw);
  if (!s || NON_HUMAN_PREFIX_RE.test(s)) return '';
  const noPrefix = s.replace(/^human:/i, '').trim().replace(/^@+/, '');
  const local = noPrefix.split('@')[0] ?? '';
  return local.toLowerCase().replace(/[^a-z0-9._-]/g, '').slice(0, 64);
}

/** Strips leading `@` and `agent:` prefixes while preserving the exact principal ID and casing. */
export function stripAgentPrincipal(raw: string): string {
  const s = stripAt(raw);
  return /^agent:/i.test(s) ? stripAt(s.slice(6)) : s;
}

/** Returns true for synthetic/non-profile handles (`system`, `store`, `unknown`, `role:*`, `node:*`, `external:*`). */
export function isSyntheticTaskPrincipal(raw: string): boolean {
  const s = stripAt(raw);
  if (!s || NON_PROFILE_PREFIX_RE.test(s)) return true;
  const bare = stripAgentPrincipal(s);
  return !bare || SYNTHETIC_PRINCIPAL_RE.test(bare) || NON_PROFILE_PREFIX_RE.test(bare);
}

/** Builds the canonical deep-link URL for an exact agent or human profile. */
export function taskProfileHref(target: TaskProfileTarget): string {
  const q = encodeURIComponent(target.id);
  if (target.kind === 'human') return `/?view=agents&human=${q}`;
  return target.id ? `/?view=agents&agent=${q}` : '/?view=agents';
}

/** Builds the canonical Workbench navigation patch for a resolved agent or human profile. */
export function taskProfileRoute(target: TaskProfileTarget): TaskProfileRoute {
  return target.kind === 'human'
    ? Object.freeze({ view: 'agents', agent: '', human: target.id, focus: '' })
    : Object.freeze({ view: 'agents', agent: target.id, human: '', focus: '' });
}

/** Resolves a principal or `@mention` into an exact agent/human profile target, or `null` when non-profile. */
export function resolveTaskProfileTarget(
  raw: string,
  kindHint?: 'human' | 'agent' | 'role' | 'external' | 'system',
  ctx?: TaskProfileContext,
): TaskProfileTarget | null {
  if (kindHint === 'role' || kindHint === 'external' || kindHint === 'system') return null;
  const s = stripAt(raw);
  if (!s || NON_PROFILE_PREFIX_RE.test(s)) return null;
  const vc = normalizeHumanHandle(ctx?.viewerHandle ?? '');
  const ev = vc && !isGenericHumanHandle(vc) ? vc : '';
  const toHuman = (input: string): TaskProfileTarget | null => {
    const h = normalizeHumanHandle(input);
    if (!h) return input.replace(/^human:/i, '').trim() ? null : { kind: 'human', id: ev || 'owner' };
    return { kind: 'human', id: isGenericHumanHandle(h) ? (ev || h) : h };
  };
  const toAgent = (input: string): TaskProfileTarget | null => {
    const id = stripAgentPrincipal(input);
    return !id || isSyntheticTaskPrincipal(id) || /^human:/i.test(id) || /\s/.test(id)
      ? null
      : { kind: 'agent', id };
  };
  if (/^human:/i.test(s)) return toHuman(s);
  if (/^agent:/i.test(s)) return toAgent(s);
  if (kindHint === 'human') return toHuman(s);
  if (kindHint === 'agent') return toAgent(s);
  if (SYNTHETIC_PRINCIPAL_RE.test(s) || /\s/.test(s)) return null;
  const lower = s.toLowerCase();
  if (isGenericHumanHandle(lower)) return { kind: 'human', id: ev || lower };
  if (ev && lower === ev) return { kind: 'human', id: ev };
  if (ctx?.knownAgents?.has(lower)) return { kind: 'agent', id: s };
  if (ctx?.knownHumans?.has(lower)) return { kind: 'human', id: lower };
  const looked = ctx?.lookupKind?.(s);
  if (looked === 'agent') return { kind: 'agent', id: s };
  if (looked === 'human') return { kind: 'human', id: lower };
  if (s.includes('@')) return toHuman(s);
  // Keep bare VCS `@HEAD` revision refs inert unless explicitly prefixed or a known actor.
  return lower === 'head' ? null : { kind: 'agent', id: s };
}

/** Canonical deduplication key for comparing raw principals (e.g. `agent:worker-1` vs `worker-1`). */
export function taskPrincipalKey(raw: string, ctx?: TaskProfileContext): string {
  const s = stripAt(raw);
  if (!s) return '';
  const t = resolveTaskProfileTarget(s, undefined, ctx);
  return t ? `${t.kind}:${t.id.toLowerCase()}` : `raw:${s.toLowerCase()}`;
}

function pickLastNonEmpty(list: readonly unknown[] | undefined): string {
  if (!list) return '';
  let fallback = '';
  for (let i = list.length - 1; i >= 0; i -= 1) {
    const item = list[i];
    if (typeof item !== 'string') continue;
    const clean = item.trim();
    if (!clean) continue;
    if (!isSyntheticTaskPrincipal(clean)) return clean;
    if (!fallback) fallback = clean;
  }
  return fallback;
}

function pickPrincipalField(body: Readonly<Record<string, unknown>> | null | undefined, key: string): string {
  if (!body) return '';
  const v = body[key];
  if (typeof v === 'string') return v.trim();
  return Array.isArray(v) ? pickLastNonEmpty(v) : '';
}

/**
 * Resolves exact concrete principals for a task, preferring dispatched reviewer (when `in_review`)
 * or dispatched/working agent instances over generic assignee/owner fields.
 */
export function resolveTaskPrincipals(task: TaskRow, overlay?: TaskPrincipalOverlay): ResolvedTaskPrincipals {
  const body = overlay?.body ?? null;
  const reviewer =
    task.dispatched_reviewer?.trim()
    || pickLastNonEmpty(task.dispatched_reviewers)
    || pickPrincipalField(body, 'dispatched_reviewer')
    || pickPrincipalField(body, 'dispatched_reviewers');
  const dispatchedWorker =
    task.dispatched_worker?.trim()
    || pickLastNonEmpty(task.dispatched_workers)
    || task.dispatched_agent?.trim()
    || task.dispatched_pm?.trim()
    || pickPrincipalField(body, 'dispatched_worker')
    || pickPrincipalField(body, 'dispatched_workers')
    || pickPrincipalField(body, 'dispatched_agent')
    || pickPrincipalField(body, 'dispatched_pm');
  const activeWorking = isTerminalStatus(task.status) ? '' : pickLastNonEmpty(overlay?.workingOn);
  const assignee =
    task.assignee?.trim()
    || pickPrincipalField(body, 'assignee')
    || pickLastNonEmpty(overlay?.assignedTo);
  const owner = task.owner?.trim() || pickPrincipalField(body, 'owner');
  const order = task.status === 'in_review'
    ? [reviewer, activeWorking, dispatchedWorker, assignee, owner]
    : [dispatchedWorker, activeWorking, assignee, owner, reviewer];
  const primary = order.find((c) => c.length > 0 && !isSyntheticTaskPrincipal(c)) ?? order.find(Boolean) ?? '';

  const seenRev = new Set<string>();
  const reviewers: string[] = [];
  const pushRev = (raw: string | undefined): void => {
    const clean = raw?.trim() ?? '';
    if (!clean) return;
    const k = taskPrincipalKey(clean);
    if (!k || seenRev.has(k)) return;
    seenRev.add(k);
    reviewers.push(clean);
  };
  pushRev(reviewer);
  for (const r of task.dispatched_reviewers ?? []) pushRev(r);
  if (body) for (const r of asStringList(body['dispatched_reviewers'])) pushRev(r);
  for (const r of task.reviewers ?? []) pushRev(r);
  if (body) for (const r of asStringList(body['reviewers'])) pushRev(r);
  for (const r of overlay?.reviewBy ?? []) pushRev(r);

  return Object.freeze({
    primary,
    owner,
    worker: dispatchedWorker || activeWorking,
    reviewer,
    assignee,
    reviewers: Object.freeze(reviewers),
  });
}

/** Returns the single most concrete active principal ID for a task (or `''`). */
export function resolveTaskAssignee(task: TaskRow, overlay?: TaskPrincipalOverlay): string {
  return resolveTaskPrincipals(task, overlay).primary;
}

/** Collects lowercase known agent/human handle sets from Store actors and explicit task principals. */
export function collectTaskProfileContext(opts: {
  readonly viewerHandle?: string | undefined;
  readonly actors?: Iterable<{ readonly id: string; readonly tags?: readonly string[]; readonly deleted?: boolean }> | undefined;
  readonly tasks?: Iterable<TaskRow> | undefined;
  readonly timeline?: Iterable<TaskTimelineEvent> | undefined;
  readonly lookupKind?: ((handle: string) => 'agent' | 'human' | null) | undefined;
}): TaskProfileContext {
  const knownAgents = new Set<string>();
  const knownHumans = new Set<string>();
  const recordPrefixed = (raw: string | null | undefined, hint?: 'agent' | 'human'): void => {
    if (!raw) return;
    const s = stripAt(raw);
    if (!s || NON_PROFILE_PREFIX_RE.test(s)) return;
    if (/^human:/i.test(s)) {
      const h = normalizeHumanHandle(s);
      if (h && !isGenericHumanHandle(h)) knownHumans.add(h);
    } else if (/^agent:/i.test(s)) {
      const a = stripAgentPrincipal(s).toLowerCase();
      if (a && !isSyntheticTaskPrincipal(a)) knownAgents.add(a);
    } else if (hint === 'human') {
      const h = normalizeHumanHandle(s);
      if (h && !isGenericHumanHandle(h)) knownHumans.add(h);
    } else if (hint === 'agent') {
      const a = stripAgentPrincipal(s).toLowerCase();
      if (a && !isSyntheticTaskPrincipal(a)) knownAgents.add(a);
    }
  };
  for (const a of opts.actors ?? []) {
    if (a.deleted) continue;
    const isH = Boolean(a.tags?.includes('human')) || /^human:/i.test(a.id);
    if (isH) recordPrefixed(a.id, 'human');
    else if (a.tags?.includes('agent') || /^agent:/i.test(a.id)) recordPrefixed(a.id, 'agent');
  }
  const actorHumans = knownHumans.size > 0 ? new Set(knownHumans) : null;
  const recordTaskRef = (raw: string | null | undefined, hint?: 'agent' | 'human'): void => {
    if (!raw) return;
    if (hint === 'agent' && actorHumans?.has(stripAgentPrincipal(raw).toLowerCase())) return;
    recordPrefixed(raw, hint);
  };
  for (const t of opts.tasks ?? []) {
    recordTaskRef(t.owner);
    recordTaskRef(t.assignee);
    recordTaskRef(t.dispatched_worker, 'agent');
    recordTaskRef(t.dispatched_reviewer, 'agent');
    recordTaskRef(t.dispatched_agent, 'agent');
    recordTaskRef(t.dispatched_pm, 'agent');
    for (const r of t.dispatched_workers ?? []) recordTaskRef(r, 'agent');
    for (const r of t.dispatched_reviewers ?? []) recordTaskRef(r, 'agent');
    for (const r of t.reviewers ?? []) recordTaskRef(r);
    recordTaskRef(t.decision?.requested_by);
    for (const h of t.decision_history ?? []) recordTaskRef(h.resolved_by);
    for (const o of t.origins) recordTaskRef(o.author);
    for (const w of [...(t.waiting_on ?? []), ...(t.descendant_waiting ?? [])]) {
      const wk = resolveWaitingEntryKind(w);
      if (wk === 'human' || wk === 'agent') recordTaskRef(w.target, wk);
    }
  }
  for (const ev of opts.timeline ?? []) recordTaskRef(ev.actor);
  return {
    viewerHandle: opts.viewerHandle,
    knownAgents,
    knownHumans,
    lookupKind: opts.lookupKind,
  };
}

/** Replaces fenced (` ``` ` / `~~~`) and inline backtick code spans with spaces, preserving offsets. */
function maskCodeSpans(src: string): string {
  const n = src.length;
  const out: string[] = [];
  let i = 0;
  let bol = true;
  while (i < n) {
    if (bol) {
      let sp = i;
      while (sp < n && sp - i < 3 && src[sp] === ' ') sp += 1;
      const ch = src[sp];
      if (ch === '`' || ch === '~') {
        let fe = sp;
        while (fe < n && src[fe] === ch) fe += 1;
        const flen = fe - sp;
        if (flen >= 3) {
          let le = src.indexOf('\n', fe);
          if (le < 0) le = n;
          if (ch !== '`' || !src.slice(fe, le).includes('`')) {
            let cur = le < n ? le + 1 : n;
            let end = n;
            while (cur < n) {
              let nl = src.indexOf('\n', cur);
              if (nl < 0) nl = n;
              let cs = cur;
              while (cs < nl && cs - cur < 3 && src[cs] === ' ') cs += 1;
              let ce = cs;
              while (ce < nl && src[ce] === ch) ce += 1;
              if (ce - cs >= flen && src.slice(ce, nl).trim() === '') {
                end = nl < n ? nl + 1 : n;
                break;
              }
              cur = nl < n ? nl + 1 : n;
            }
            for (let k = i; k < end; k += 1) out.push(src[k] === '\n' ? '\n' : ' ');
            i = end;
            bol = true;
            continue;
          }
        }
      }
    }
    const c = src[i]!;
    if (c === '`') {
      let te = i;
      while (te < n && src[te] === '`') te += 1;
      const tlen = te - i;
      const closeIdx = findExactBacktickRun(src, te, tlen);
      if (closeIdx >= 0) {
        const closeEnd = closeIdx + tlen;
        for (let k = i; k < closeEnd; k += 1) out.push(src[k] === '\n' ? '\n' : ' ');
        i = closeEnd;
        bol = src[closeEnd - 1] === '\n';
        continue;
      }
      for (let k = i; k < te; k += 1) out.push(src[k]!);
      i = te;
      bol = false;
      continue;
    }
    out.push(c);
    bol = c === '\n';
    i += 1;
  }
  return out.join('');
}

function isInsideUrl(text: string, atStart: number): boolean {
  let i = atStart - 1;
  while (i >= 0 && !/[\s<>"'`]/.test(text[i]!)) i -= 1;
  if (i + 1 >= atStart) return false;
  return URL_PREFIX_RE.test(text.slice(i + 1, atStart));
}

/** Splits plain text into literal and `@mention` spans, skipping emails, URLs, and code spans/blocks. */
export function splitTaskMentionSpans(text: string): readonly TaskMentionSpan[] {
  if (!text.includes('@')) return [{ kind: 'text', text }];
  const scan = text.includes('`') || text.includes('~~~') ? maskCodeSpans(text) : text;
  const re = new RegExp(MENTION_RE_SRC, 'gi');
  const out: TaskMentionSpan[] = [];
  let cursor = 0;
  let m: RegExpExecArray | null;
  while ((m = re.exec(scan)) !== null) {
    const atStart = m.index + (m[1]?.length ?? 0);
    if (isInsideUrl(scan, atStart)) continue;
    const raw = m[2]!;
    const clean = raw.replace(TRAILING_MENTION_PUNCT_RE, '');
    if (!clean || clean.endsWith(':')) continue;
    const trailLen = raw.length - clean.length;
    if (atStart > cursor) out.push({ kind: 'text', text: text.slice(cursor, atStart) });
    out.push({ kind: 'mention', handle: `@${clean}`, target: clean });
    cursor = m.index + m[0].length - trailLen;
  }
  if (cursor < text.length) out.push({ kind: 'text', text: text.slice(cursor) });
  return out;
}

// ---------------------------------------------------------------------------
// O(N) exact revision-tuple diffing (zero full-payload JSON serialization).
// ---------------------------------------------------------------------------

/** Input feeds tracked by `diffTasksBoardRevision` for `tasks.board`. */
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

/** Compact revision-tuple fingerprint and per-feed monotonic epochs for `tasks.board`. */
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

const EMPTY_PENDING_SNAPSHOT: ReadonlyMap<string, string> = new Map();

function sameStrList(
  a: readonly string[] | null | undefined,
  b: readonly string[] | null | undefined,
): boolean {
  if (a === b) return true;
  if (!a || !b || a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

function sameList<T>(
  a: readonly T[] | null | undefined,
  b: readonly T[] | null | undefined,
  eq: (x: T, y: T) => boolean,
): boolean {
  if (a === b) return true;
  if (!a || !b || a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) {
    if (!eq(a[i]!, b[i]!)) return false;
  }
  return true;
}

function samePrimRecord<V>(
  a: Readonly<Record<string, V>> | null | undefined,
  b: Readonly<Record<string, V>> | null | undefined,
): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  let aCount = 0;
  for (const k in a) {
    if (!Object.hasOwn(a, k)) continue;
    if (!Object.hasOwn(b, k) || a[k] !== b[k]) return false;
    aCount += 1;
  }
  let bCount = 0;
  for (const k in b) {
    if (Object.hasOwn(b, k)) bCount += 1;
  }
  return aCount === bCount;
}

function sameStringMap(a: ReadonlyMap<string, string>, b: ReadonlyMap<string, string>): boolean {
  if (a === b) return true;
  if (a.size !== b.size) return false;
  for (const [k, v] of a) {
    if (b.get(k) !== v) return false;
  }
  return true;
}

/** Exact structural equality for small card/summary/UI revision tuples without JSON serialization. */
export function sameTaskValue(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  if (typeof a !== 'object' || typeof b !== 'object' || a === null || b === null) {
    return typeof a === 'number' && typeof b === 'number' && Number.isNaN(a) && Number.isNaN(b);
  }
  const aArr = Array.isArray(a);
  if (aArr !== Array.isArray(b)) return false;
  if (aArr) {
    const ba = b as readonly unknown[];
    if (a.length !== ba.length) return false;
    for (let i = 0; i < a.length; i += 1) {
      if (!sameTaskValue(a[i], ba[i])) return false;
    }
    return true;
  }
  const ao = a as Readonly<Record<string, unknown>>;
  const bo = b as Readonly<Record<string, unknown>>;
  let aCount = 0;
  for (const k in ao) {
    if (!Object.hasOwn(ao, k)) continue;
    if (!Object.hasOwn(bo, k) || !sameTaskValue(ao[k], bo[k])) return false;
    aCount += 1;
  }
  let bCount = 0;
  for (const k in bo) {
    if (Object.hasOwn(bo, k)) bCount += 1;
  }
  return aCount === bCount;
}

function sameWaitingList(
  a: readonly TaskWaitingEntry[] | null | undefined,
  b: readonly TaskWaitingEntry[] | null | undefined,
): boolean {
  if (!a || !b) return false;
  const n = a.length;
  if (n !== b.length) return false;
  for (let i = 0; i < n; i += 1) {
    const x = a[i]!;
    const y = b[i]!;
    if (x !== y && (x.kind !== y.kind || x.target !== y.target || x.label !== y.label || x.since_ms !== y.since_ms)) {
      return false;
    }
  }
  return true;
}

function sameOriginEntry(a: TaskOriginEntry, b: TaskOriginEntry): boolean {
  return a === b || (
    a.id === b.id && a.handle === b.handle && a.exists === b.exists && a.deleted === b.deleted
    && a.title === b.title && a.text === b.text && a.author === b.author
    && a.channel === b.channel && a.thread_id === b.thread_id && a.stub === b.stub
  );
}

function samePrereqEntry(a: TaskPrereqEntry, b: TaskPrereqEntry): boolean {
  return a === b || (
    a.id === b.id && a.exists === b.exists && a.deleted === b.deleted && a.title === b.title
    && a.status === b.status && a.resolved === b.resolved && a.stub === b.stub
  );
}

function sameFrontierItem(a: TaskFrontierItem, b: TaskFrontierItem): boolean {
  return a === b || (a.id === b.id && a.status === b.status && a.title === b.title && a.active_form === b.active_form);
}

function sameRollup(a: TaskRollup | null | undefined, b: TaskRollup | null | undefined): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.leaf_done === b.leaf_done && a.leaf_total === b.leaf_total
    && a.active_leaves === b.active_leaves && a.live === b.live
    && a.own_decision === b.own_decision && a.descendant_decisions === b.descendant_decisions
    && samePrimRecord(a.direct_counts, b.direct_counts)
    && samePrimRecord(a.leaf_counts, b.leaf_counts)
    && sameList(a.frontier, b.frontier, sameFrontierItem);
}

function sameBlocker(a: TaskBlocker | null | undefined, b: TaskBlocker | null | undefined): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.category === b.category && a.label === b.label && a.summary === b.summary
    && a.stage === b.stage && a.target === b.target && a.dependency_count === b.dependency_count
    && a.circuit_open === b.circuit_open && a.detail === b.detail;
}

function sameDecision(a: TaskDecision | null | undefined, b: TaskDecision | null | undefined): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.id === b.id && a.kind === b.kind && a.requested_at_ms === b.requested_at_ms
    && a.question === b.question && a.why_blocked === b.why_blocked
    && a.recommendation === b.recommendation && a.decider === b.decider
    && a.requested_by === b.requested_by && a.resume_status === b.resume_status
    && a.message_id === b.message_id && a.inbox_id === b.inbox_id
    && sameStrList(a.options, b.options);
}

function sameDecisionRecord(a: TaskDecisionRecord, b: TaskDecisionRecord): boolean {
  return a === b || (
    a.id === b.id && a.kind === b.kind && a.resolved_at_ms === b.resolved_at_ms
    && a.question === b.question && a.why_blocked === b.why_blocked
    && a.recommendation === b.recommendation && a.decider === b.decider
    && a.answer === b.answer && a.resolved_by === b.resolved_by
  );
}

function sameStallInfo(a: TaskStallInfo | null | undefined, b: TaskStallInfo | null | undefined): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.stage === b.stage && a.label === b.label && a.cause === b.cause
    && a.count === b.count && a.limit === b.limit && a.sla_ms === b.sla_ms
    && a.circuit_open === b.circuit_open && a.actor === b.actor
    && a.actor_state === b.actor_state && a.actor_tool === b.actor_tool
    && a.actor_last_seen_ms === b.actor_last_seen_ms
    && sameStrList(a.conflict_files, b.conflict_files);
}

function sameAttention(a: TaskAttention | null | undefined, b: TaskAttention | null | undefined): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.reason === b.reason && a.since_ms === b.since_ms && a.unblocks_count === b.unblocks_count
    && a.stall_kind === b.stall_kind && a.ask === b.ask
    && sameStrList(a.inline_actions, b.inline_actions)
    && sameStallInfo(a.stall, b.stall);
}

function sameReviewView(a: TaskReviewView | null | undefined, b: TaskReviewView | null | undefined): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.round === b.round && a.approvals === b.approvals
    && a.required_approvals === b.required_approvals && sameStrList(a.reviewers, b.reviewers);
}

function sameDiffStat(a: TaskDiffStat | null | undefined, b: TaskDiffStat | null | undefined): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.additions === b.additions && a.deletions === b.deletions && a.files === b.files;
}

function sameChangeView(a: TaskChangeView | null | undefined, b: TaskChangeView | null | undefined): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.pending_change === b.pending_change && a.submitted_change === b.submitted_change
    && a.promoted_rev === b.promoted_rev && a.state === b.state
    && a.batch_id === b.batch_id && a.batch_phase === b.batch_phase && a.batch_tier === b.batch_tier
    && a.peel_count === b.peel_count && a.review_url === b.review_url
    && (a.diff_stat === b.diff_stat || sameDiffStat(a.diff_stat, b.diff_stat))
    && (a.conflict_files === b.conflict_files || sameStrList(a.conflict_files, b.conflict_files));
}

function sameEdgesView(a: TaskEdgesView | null | undefined, b: TaskEdgesView | null | undefined): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.parent_id === b.parent_id
    && sameStrList(a.child_ids, b.child_ids) && sameStrList(a.depends_on, b.depends_on)
    && sameStrList(a.unblocks, b.unblocks) && sameStrList(a.derived_from, b.derived_from)
    && sameStrList(a.relates_to, b.relates_to) && sameStrList(a.assigned_to, b.assigned_to)
    && sameStrList(a.review_by, b.review_by) && sameStrList(a.working_on, b.working_on);
}

function sameTaskRowNested(a: TaskRow, b: TaskRow): boolean {
  return (a.tags === b.tags || sameStrList(a.tags, b.tags))
    && (a.areas === b.areas || sameStrList(a.areas, b.areas))
    && (a.dispatched_workers === b.dispatched_workers || sameStrList(a.dispatched_workers, b.dispatched_workers))
    && (a.dispatched_reviewers === b.dispatched_reviewers || sameStrList(a.dispatched_reviewers, b.dispatched_reviewers))
    && (a.reviewers === b.reviewers || sameStrList(a.reviewers, b.reviewers))
    && (a.children_ids === b.children_ids || sameStrList(a.children_ids, b.children_ids))
    && (a.depends_on === b.depends_on || sameStrList(a.depends_on, b.depends_on))
    && (a.derived_from === b.derived_from || sameStrList(a.derived_from, b.derived_from))
    && (a.file_scopes === b.file_scopes || sameStrList(a.file_scopes, b.file_scopes))
    && (a.acceptance === b.acceptance || sameStrList(a.acceptance, b.acceptance))
    && (a.steps === b.steps || sameStrList(a.steps, b.steps))
    && (a.waiting_on === b.waiting_on || sameWaitingList(a.waiting_on, b.waiting_on))
    && (a.descendant_waiting === b.descendant_waiting || sameWaitingList(a.descendant_waiting, b.descendant_waiting))
    && (a.attention === b.attention || sameAttention(a.attention, b.attention))
    && (a.blocker === b.blocker || sameBlocker(a.blocker, b.blocker))
    && (a.review === b.review || sameReviewView(a.review, b.review))
    && (a.change === b.change || sameChangeView(a.change, b.change))
    && (a.rollup === b.rollup || sameRollup(a.rollup, b.rollup))
    && (a.decision === b.decision || sameDecision(a.decision, b.decision))
    && (a.edges === b.edges || sameEdgesView(a.edges, b.edges))
    && (a.prerequisites === b.prerequisites || sameList(a.prerequisites, b.prerequisites, samePrereqEntry))
    && (a.origins === b.origins || sameList(a.origins, b.origins, sameOriginEntry))
    && (a.decision_history === b.decision_history || sameList(a.decision_history, b.decision_history, sameDecisionRecord));
}

/** Exact O(1)-allocation revision-tuple comparison across every `TaskRow` field (header-first). */
export function sameTaskRow(a: TaskRow, b: TaskRow): boolean {
  if (a === b) return true;
  return a.version === b.version && a.updated_at === b.updated_at && a.id === b.id
    && a.status === b.status && a.priority === b.priority && a.is_container === b.is_container
    && a.unblocks_count === b.unblocks_count && a.attention_reason === b.attention_reason
    && a.active_form_at_ms === b.active_form_at_ms && a.stage_entered_ms === b.stage_entered_ms
    && a.completed_at_ms === b.completed_at_ms && a.deferred_until_ms === b.deferred_until_ms
    && a.created_ms === b.created_ms && a.circuit_open === b.circuit_open
    && a.blocked_kind === b.blocked_kind && a.resolution === b.resolution
    && a.superseded_by === b.superseded_by && a.parent_id === b.parent_id
    && a.parent_title === b.parent_title && a.owner === b.owner && a.assignee === b.assignee
    && a.dispatched_worker === b.dispatched_worker && a.dispatched_reviewer === b.dispatched_reviewer
    && a.dispatched_agent === b.dispatched_agent && a.dispatched_pm === b.dispatched_pm
    && a.channel === b.channel && a.title === b.title && a.active_form === b.active_form
    && a.summary === b.summary && a.blocked_reason === b.blocked_reason
    && a.parked_reason === b.parked_reason && a.parked_stage === b.parked_stage
    && a.last_promote_error === b.last_promote_error && a.last_canary_error === b.last_canary_error
    && a.last_submit_error === b.last_submit_error && a.last_dispatch_error === b.last_dispatch_error
    && a.origin_message_id === b.origin_message_id && a.origin_thread_id === b.origin_thread_id
    && a.discussion_thread_id === b.discussion_thread_id && a.activity_thread_id === b.activity_thread_id
    && a.thread_id === b.thread_id && a.description === b.description
    && sameTaskRowNested(a, b);
}

function sameTaskRowList(a: readonly TaskRow[], b: readonly TaskRow[]): boolean {
  if (a === b) return true;
  const n = a.length;
  if (n !== b.length) return false;
  for (let i = 0; i < n; i += 1) {
    if (!sameTaskRow(a[i]!, b[i]!)) return false;
  }
  return true;
}

function sameProposalMember(a: TaskProposalMember, b: TaskProposalMember): boolean {
  return a === b || (a.id === b.id && a.exists === b.exists && a.status === b.status && a.title === b.title);
}

/** Exact revision-tuple comparison across every `TaskProposal` field. */
export function sameTaskProposal(a: TaskProposal, b: TaskProposal): boolean {
  if (a === b) return true;
  return a.id === b.id && a.node_version === b.node_version && a.updated_at === b.updated_at
    && a.score === b.score && a.title === b.title && a.rule === b.rule && a.area === b.area
    && sameStrList(a.member_ids, b.member_ids)
    && sameList(a.members, b.members, sameProposalMember);
}

function sameTriageFinding(a: TaskTriageFinding, b: TaskTriageFinding): boolean {
  return a === b || (a.summary === b.summary && a.location === b.location && a.detail === b.detail);
}

function sameTriageRelatedTask(a: TaskTriageRelatedTask, b: TaskTriageRelatedTask): boolean {
  return a === b || (a.id === b.id && a.exists === b.exists && a.status === b.status && a.title === b.title);
}

function sameTriageLink(a: TaskTriageLink, b: TaskTriageLink): boolean {
  return a === b || (
    a.label === b.label && a.view === b.view && a.plugin === b.plugin && samePrimRecord(a.params, b.params)
  );
}

function sameTriageContext(a: TaskTriageContext | null | undefined, b: TaskTriageContext | null | undefined): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.automated === b.automated && a.blocks_landing === b.blocks_landing
    && a.finding_count === b.finding_count && a.occurrence === b.occurrence
    && a.last_seen_at === b.last_seen_at && a.kind_label === b.kind_label
    && a.source_label === b.source_label && a.source_description === b.source_description
    && a.rule_id === b.rule_id && a.rule_label === b.rule_label && a.severity === b.severity
    && a.headline === b.headline && a.summary === b.summary && a.why_it_matters === b.why_it_matters
    && a.recommendation === b.recommendation && a.caveat === b.caveat && a.scope_label === b.scope_label
    && a.detail === b.detail && a.re_triage_reason === b.re_triage_reason
    && a.accept_hint === b.accept_hint && a.reject_hint === b.reject_hint
    && sameStrList(a.file_scopes, b.file_scopes)
    && sameList(a.findings, b.findings, sameTriageFinding)
    && sameList(a.related_tasks, b.related_tasks, sameTriageRelatedTask)
    && sameList(a.related_links, b.related_links, sameTriageLink);
}

/** Exact revision-tuple comparison across every `TaskTriageItem` field (including nested context). */
export function sameTaskTriageItem(a: TaskTriageItem, b: TaskTriageItem): boolean {
  if (a === b) return true;
  return a.id === b.id && a.updated_at === b.updated_at && a.expected_revision === b.expected_revision
    && a.priority === b.priority && a.trusted === b.trusted && a.kind === b.kind
    && a.source === b.source && a.title === b.title && a.ask === b.ask && a.author === b.author
    && a.url === b.url && a.action_path === b.action_path
    && sameStrList(a.areas, b.areas) && sameTriageContext(a.context, b.context);
}

/** Exact revision-tuple comparison across every `TaskInboxItem` field. */
export function sameTaskInboxItem(a: TaskInboxItem, b: TaskInboxItem): boolean {
  if (a === b) return true;
  return a.id === b.id && a.since_ms === b.since_ms && a.reason === b.reason
    && a.kind === b.kind && a.one_way === b.one_way && a.title === b.title && a.ask === b.ask
    && a.why_blocked === b.why_blocked && a.recommendation === b.recommendation
    && a.requester === b.requester && sameStrList(a.options, b.options);
}

/** Exact revision-tuple comparison across every `TaskPendingApproval` field. */
export function sameTaskPendingApproval(a: TaskPendingApproval, b: TaskPendingApproval): boolean {
  if (a === b) return true;
  return a.id === b.id && a.node_version === b.node_version && a.updated_ms === b.updated_ms
    && a.status === b.status && a.ttl_secs === b.ttl_secs && a.agent === b.agent
    && a.tool === b.tool && a.scope === b.scope && a.action === b.action
    && a.target === b.target && a.domain === b.domain && a.command === b.command
    && a.reason === b.reason && a.task_id === b.task_id && a.task_title === b.task_title;
}

function sameCriticalBlocker(a: CriticalBlockerView | null, b: CriticalBlockerView | null): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.task_id === b.task_id && a.status === b.status && a.attention_reason === b.attention_reason
    && a.unblocks_count === b.unblocks_count && a.chain_len === b.chain_len
    && a.external === b.external && a.missing === b.missing && a.title === b.title;
}

function sameOriginThread(
  a: WorkstreamOriginThread | null | undefined,
  b: WorkstreamOriginThread | null | undefined,
): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.id === b.id && a.channel === b.channel && a.title === b.title;
}

/** Exact revision-tuple comparison across every `WorkstreamView` field. */
export function sameWorkstreamView(a: WorkstreamView, b: WorkstreamView): boolean {
  if (a === b) return true;
  return a.id === b.id && a.updated_at === b.updated_at && a.kind === b.kind
    && a.done_count === b.done_count && a.total_count === b.total_count
    && a.completed === b.completed && a.priority === b.priority && a.title === b.title
    && samePrimRecord(a.leaf_counts, b.leaf_counts)
    && sameStrList(a.active_agents, b.active_agents)
    && sameStrList(a.areas, b.areas)
    && sameStrList(a.task_ids, b.task_ids)
    && sameCriticalBlocker(a.critical_blocker, b.critical_blocker)
    && sameOriginThread(a.origin_thread, b.origin_thread);
}

/** Exact O(N) comparison of resolved per-task principal maps without JSON serialization. */
export function sameTaskPrincipalsMap(
  a: ReadonlyMap<string, ResolvedTaskPrincipals>,
  b: ReadonlyMap<string, ResolvedTaskPrincipals>,
): boolean {
  if (a === b) return true;
  if (a.size !== b.size) return false;
  for (const [id, pa] of a) {
    const pb = b.get(id);
    if (!pb) return false;
    if (pa === pb) continue;
    if (
      pa.primary !== pb.primary || pa.owner !== pb.owner || pa.worker !== pb.worker
      || pa.reviewer !== pb.reviewer || pa.assignee !== pb.assignee
      || !sameStrList(pa.reviewers, pb.reviewers)
    ) {
      return false;
    }
  }
  return true;
}

/**
 * Diffs all `tasks.board` feeds + optimistic outbox `pendingById` against `prev` in O(N) with zero
 * payload stringification, returning a compact fixed-size revision-tuple fingerprint (`sig`).
 */
export function diffTasksBoardRevision(
  prev: TasksBoardRevision | null,
  next: TasksBoardDataInput,
): TasksBoardRevision {
  const ps = prev?.snapshot;
  const tasksChanged = !ps || !sameTaskRowList(ps.tasks, next.tasks);
  const doneChanged = !ps || !sameTaskRowList(ps.doneTasks, next.doneTasks);
  const proposalsChanged = !ps || !sameList(ps.proposals, next.proposals, sameTaskProposal);
  const triageChanged = !ps || !sameList(ps.triageItems, next.triageItems, sameTaskTriageItem);
  const inboxChanged = !ps || !sameList(ps.inboxItems, next.inboxItems, sameTaskInboxItem);
  const approvalsChanged = !ps || !sameList(ps.pendingApprovals, next.pendingApprovals, sameTaskPendingApproval);
  const wsChanged = !ps
    || ps.completedWorkstreamCount !== next.completedWorkstreamCount
    || !sameList(ps.workstreams, next.workstreams, sameWorkstreamView);
  const pendingChanged = !ps || !sameStringMap(ps.pendingById, next.pendingById);
  const changed = tasksChanged || doneChanged || proposalsChanged || triageChanged
    || inboxChanged || approvalsChanged || wsChanged || pendingChanged;

  if (prev && !changed) {
    return prev.changed ? Object.freeze({ ...prev, changed: false }) : prev;
  }

  const rev = (prev?.rev ?? 0) + 1;
  const tasksRev = (prev?.tasksRev ?? 0) + (tasksChanged ? 1 : 0);
  const doneRev = (prev?.doneRev ?? 0) + (doneChanged ? 1 : 0);
  const proposalsRev = (prev?.proposalsRev ?? 0) + (proposalsChanged ? 1 : 0);
  const triageRev = (prev?.triageRev ?? 0) + (triageChanged ? 1 : 0);
  const inboxRev = (prev?.inboxRev ?? 0) + (inboxChanged ? 1 : 0);
  const approvalsRev = (prev?.approvalsRev ?? 0) + (approvalsChanged ? 1 : 0);
  const workstreamsRev = (prev?.workstreamsRev ?? 0) + (wsChanged ? 1 : 0);
  const pendingRev = (prev?.pendingRev ?? 0) + (pendingChanged ? 1 : 0);
  const wsLen = next.workstreams === undefined ? -1 : next.workstreams.length;
  const wsDone = next.completedWorkstreamCount === undefined ? -1 : next.completedWorkstreamCount;
  const sig = `r${rev}:${next.tasks.length}:${next.doneTasks.length}:${next.proposals.length}:${next.triageItems.length}:${next.inboxItems.length}:${next.pendingApprovals.length}:${wsLen}:${wsDone}:${next.pendingById.size}`;
  const snapshot: TasksBoardDataInput = Object.freeze({
    tasks: next.tasks,
    doneTasks: next.doneTasks,
    proposals: next.proposals,
    triageItems: next.triageItems,
    inboxItems: next.inboxItems,
    pendingApprovals: next.pendingApprovals,
    workstreams: next.workstreams,
    completedWorkstreamCount: next.completedWorkstreamCount,
    pendingById: next.pendingById.size > 0 ? new Map(next.pendingById) : EMPTY_PENDING_SNAPSHOT,
  });
  return Object.freeze({
    rev,
    sig,
    changed: true,
    tasksRev,
    doneRev,
    proposalsRev,
    triageRev,
    inboxRev,
    approvalsRev,
    workstreamsRev,
    pendingRev,
    snapshot,
  });
}
