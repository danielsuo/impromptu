// Global, Explore, Typed-Edge mini-DAG, facet & shortcut projections, plus shared-scroller
// `createVirtualizer` section host for `plugins/tasks/ui` (`specs/tasks.md`).
// Zero top-level DOM side effects, zero cross-plugin imports.

import type { BadgeTone } from '@imp/components/badge';
import type { IconName } from '@imp/components/icon';
import { isSearchTagBody } from '@imp/components/omnibox_helpers';
import { reconcileKeyed } from '@imp/core/reactive';
import { type ScrollAlign, type Virtualizer, createVirtualizer } from '@imp/core/virtual';

import {
  ATTENTION_REASONS,
  DONE_WINDOW_24H_MS,
  DONE_WINDOW_30M_MS,
  DONE_WINDOW_WEEK_MS,
  TASKS_TOOL_ACCESS_KIND,
  type AttentionReason,
  type CriticalBlockerView,
  type MergeTrainSummary,
  type NeedsYouCounts,
  type ScopeFacetPill,
  type StageCounts,
  type TaskAttention,
  type TaskAutoHandling,
  type TaskFilterInput,
  type TaskFilterState,
  type TaskInboxItem,
  type TaskOriginEntry,
  type TaskPendingApproval,
  type TaskPrereqEntry,
  type TaskProposal,
  type TaskRow,
  type TaskSlaThresholds,
  type TaskStatus,
  type TaskTriageItem,
  type WorkstreamKind,
  type WorkstreamOriginThread,
  type WorkstreamView,
  ancestorTrailOf,
  buildTaskIndex,
  collectTaskActors,
  computeTransitiveUnblocksMap,
  doneTaskResolutionKind,
  extractTaskAreas,
  hasNarrowingTaskFilter,
  isApprovalOnlyAttention,
  isBatchFocus,
  isContainerTask,
  isNetTaskApproval,
  isParkedTask,
  isSyntheticTaskPrincipal,
  isTerminalStatus,
  matchesTaskFilter,
  matchesTaskOwner,
  normalizeAttentionReason,
  parseBatchFocusId,
  parseTaskFilterTokens,
  primaryAreaOfTask,
  resolveTaskAttention,
  resolveTaskAutoHandling,
  resolveWaitingEntryKind,
  serializeTaskFilterTokens,
  stripAgentPrincipal,
  taskApprovalSubject,
  unresolvedPrereqsOf,
} from './tasks_model.js';

export interface AttentionBucketMeta {
  readonly reason: AttentionReason;
  readonly label: string;
  readonly shortLabel: string;
  readonly tone: BadgeTone;
  readonly icon: IconName;
}

export const ATTENTION_BUCKET_META: Readonly<Record<AttentionReason, AttentionBucketMeta>> = Object.freeze({
  decision: Object.freeze({ reason: 'decision', label: 'Decision', shortLabel: 'Decision', tone: 'warn', icon: 'alert-circle' }),
  review: Object.freeze({ reason: 'review', label: 'Review', shortLabel: 'Review', tone: 'accent', icon: 'eye' }),
  triage: Object.freeze({ reason: 'triage', label: 'Triage', shortLabel: 'Triage', tone: 'info', icon: 'inbox' }),
  stalled: Object.freeze({ reason: 'stalled', label: 'Stalled / Failed', shortLabel: 'Stalled', tone: 'danger', icon: 'alert-triangle' }),
});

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

const MAX_TASK_DEPTH = 8;

function cmpNeedsYou(a: NeedsYouEntry | AutoHandlingEntry, b: NeedsYouEntry | AutoHandlingEntry): number {
  const ub = b.unblocksCount - a.unblocksCount;
  if (ub !== 0) return ub;
  const pr = a.priority - b.priority;
  if (pr !== 0) return pr;
  const sa = a.sinceMs > 0 ? a.sinceMs : Number.MAX_SAFE_INTEGER;
  const sb = b.sinceMs > 0 ? b.sinceMs : Number.MAX_SAFE_INTEGER;
  if (sa !== sb) return sa - sb;
  return a.key.localeCompare(b.key);
}

function finalizeBuckets(
  decision: NeedsYouEntry[],
  review: NeedsYouEntry[],
  triage: NeedsYouEntry[],
  stalled: NeedsYouEntry[],
): NeedsYouBuckets {
  decision.sort(cmpNeedsYou);
  review.sort(cmpNeedsYou);
  triage.sort(cmpNeedsYou);
  stalled.sort(cmpNeedsYou);
  const taskIds = new Set<string>();
  for (const list of [decision, review, triage, stalled]) {
    for (const e of list) {
      if (e.kind === 'task') taskIds.add(e.task.id);
    }
  }
  const total = decision.length + review.length + triage.length + stalled.length;
  return Object.freeze({
    decision: Object.freeze(decision),
    review: Object.freeze(review),
    triage: Object.freeze(triage),
    stalled: Object.freeze(stalled),
    total,
    taskIds,
    counts: Object.freeze({
      total,
      decision: decision.length,
      review: review.length,
      triage: triage.length,
      stalled: stalled.length,
    }),
  });
}

function resolveTrailAndRoot(
  task: TaskRow,
  byId: ReadonlyMap<string, TaskRow>,
): {
  readonly trail: readonly { readonly id: string; readonly title: string }[];
  readonly parentId: string | null;
  readonly parentTitle: string | null;
  readonly rootId: string | null;
  readonly rootTitle: string | null;
} {
  const rawTrail = ancestorTrailOf(task, byId);
  const trail = rawTrail.map((seg) => {
    if (seg.id === task.parent_id && seg.title === seg.id && task.parent_title) {
      return Object.freeze({ id: seg.id, title: task.parent_title });
    }
    return seg;
  });
  const parent = trail.at(-1) ?? null;
  const root = trail[0] ?? null;
  return {
    trail: Object.freeze(trail),
    parentId: parent?.id ?? null,
    parentTitle: parent?.title ?? null,
    rootId: root?.id ?? null,
    rootTitle: root?.title ?? null,
  };
}

export function stageEnteredMs(task: TaskRow): number {
  if (typeof task.stage_entered_ms === 'number' && task.stage_entered_ms > 0) return task.stage_entered_ms;
  return task.updated_at || 0;
}

export function completedMs(task: TaskRow): number {
  if (typeof task.completed_at_ms === 'number' && task.completed_at_ms > 0) return task.completed_at_ms;
  return task.updated_at || 0;
}

/** Partitions tasks and optional peer items into the 4 typed `Needs You` buckets (§3.3, §7.1). */
export function buildNeedsYou(
  tasks: readonly TaskRow[],
  opts: {
    readonly proposals?: readonly TaskProposal[];
    readonly triageItems?: readonly TaskTriageItem[];
    readonly inboxItems?: readonly TaskInboxItem[];
    readonly pendingApprovals?: readonly TaskPendingApproval[];
    readonly viewerHandle?: string;
    readonly nowMs?: number;
    readonly sla?: TaskSlaThresholds;
    readonly unblocksMap?: ReadonlyMap<string, number>;
    readonly byId?: ReadonlyMap<string, TaskRow>;
  } = {},
): NeedsYouBuckets {
  const byId = opts.byId ?? buildTaskIndex(tasks);
  const unblocksMap = opts.unblocksMap ?? computeTransitiveUnblocksMap(tasks);
  const nowMs = opts.nowMs ?? Date.now();
  const decision: NeedsYouEntry[] = [];
  const review: NeedsYouEntry[] = [];
  const triage: NeedsYouEntry[] = [];
  const stalled: NeedsYouEntry[] = [];

  const uniqueApprovals: TaskPendingApproval[] = [];
  const seenApprovalIds = new Set<string>();
  const approvalsByTask = new Map<string, TaskPendingApproval[]>();
  const attachedApprovalIds = new Set<string>();
  for (const ap of opts.pendingApprovals ?? []) {
    if (ap.status !== 'pending' || seenApprovalIds.has(ap.id)) continue;
    seenApprovalIds.add(ap.id);
    uniqueApprovals.push(ap);
    if (ap.task_id) {
      const list = approvalsByTask.get(ap.task_id);
      if (list) list.push(ap);
      else approvalsByTask.set(ap.task_id, [ap]);
    }
  }

  for (const task of tasks) {
    const ub = unblocksMap.get(task.id) ?? task.unblocks_count ?? 0;
    let att = resolveTaskAttention(task, {
      ...(opts.viewerHandle ? { viewerHandle: opts.viewerHandle } : {}),
      ...(opts.nowMs !== undefined ? { nowMs: opts.nowMs } : {}),
      ...(opts.sla ? { sla: opts.sla } : {}),
      unblocksCount: ub,
    });
    const taskEligible = !isTerminalStatus(task.status)
      && !task.tags.some((t) => t.toLowerCase() === 'superseded')
      && !(typeof task.deferred_until_ms === 'number' && task.deferred_until_ms > nowMs);
    const linked = taskEligible ? approvalsByTask.get(task.id) : undefined;
    if (linked && linked.length > 0 && (!att || att.reason === 'stalled')) {
      const first = linked[0]!;
      const label = isNetTaskApproval(first) ? 'Network access' : 'Tool access';
      const subj = taskApprovalSubject(first);
      const minSince = linked.reduce(
        (acc, a) => (a.updated_ms > 0 && (acc === 0 || a.updated_ms < acc) ? a.updated_ms : acc),
        0,
      );
      att = Object.freeze({
        reason: 'decision',
        ask: first.reason ? `${label}: ${subj} \u2014 ${first.reason}` : `${label}: ${subj}`,
        unblocks_count: ub,
        since_ms: minSince || stageEnteredMs(task),
        inline_actions: Object.freeze(['allow_once', 'allow_session', 'deny']),
      });
    } else if (
      (!linked || linked.length === 0)
      && opts.pendingApprovals !== undefined
      && isApprovalOnlyAttention(att)
      && !task.decision
      && task.status !== 'needs_decision'
    ) {
      att = null;
    }
    if (!att) continue;
    let attached: readonly TaskPendingApproval[] | undefined;
    if (linked && linked.length > 0 && att.reason === 'decision') {
      attached = Object.freeze([...linked]);
      for (const ap of linked) attachedApprovalIds.add(ap.id);
    }
    const { parentId, parentTitle, rootId, rootTitle } = resolveTrailAndRoot(task, byId);
    const entry: NeedsYouTaskEntry = Object.freeze({
      kind: 'task',
      key: `task:${task.id}`,
      reason: att.reason,
      task,
      attention: att,
      parentId,
      parentTitle,
      rootId,
      rootTitle,
      unresolvedPrereqs: unresolvedPrereqsOf(task, byId),
      primaryArea: primaryAreaOfTask(task),
      unblocksCount: att.unblocks_count > 0 ? att.unblocks_count : ub,
      priority: task.priority,
      sinceMs: att.since_ms || stageEnteredMs(task),
      ...(attached ? { pendingApprovals: attached } : {}),
    });
    if (att.reason === 'decision') decision.push(entry);
    else if (att.reason === 'review') review.push(entry);
    else if (att.reason === 'triage') triage.push(entry);
    else stalled.push(entry);
  }

  for (const proposal of opts.proposals ?? []) {
    triage.push(Object.freeze({
      kind: 'proposal',
      key: `proposal:${proposal.id}`,
      reason: 'triage',
      proposal,
      unblocksCount: 0,
      priority: 2,
      sinceMs: proposal.updated_at,
    }));
  }

  for (const item of opts.triageItems ?? []) {
    triage.push(Object.freeze({
      kind: 'triage',
      key: `triage:${item.id}`,
      reason: 'triage',
      item,
      unblocksCount: 0,
      priority: item.priority,
      sinceMs: item.updated_at,
    }));
  }

  for (const ap of uniqueApprovals) {
    if (attachedApprovalIds.has(ap.id)) continue;
    const subj = taskApprovalSubject(ap);
    const item: TaskInboxItem = Object.freeze({
      id: ap.id,
      reason: 'decision',
      kind: TASKS_TOOL_ACCESS_KIND,
      title: `${isNetTaskApproval(ap) ? 'Network access' : 'Tool access'}: ${subj}`,
      ask: ap.reason || subj,
      options: Object.freeze([]),
      requester: ap.agent,
      since_ms: ap.updated_ms,
      one_way: false,
    });
    decision.push(Object.freeze({
      kind: 'inbox',
      key: `inbox:${ap.id}`,
      reason: 'decision',
      item,
      approval: ap,
      unblocksCount: 0,
      priority: 1,
      sinceMs: ap.updated_ms,
    }));
  }

  for (const item of opts.inboxItems ?? []) {
    if (seenApprovalIds.has(item.id)) continue;
    const entry: NeedsYouInboxEntry = Object.freeze({
      kind: 'inbox',
      key: `inbox:${item.id}`,
      reason: item.reason,
      item,
      unblocksCount: 0,
      priority: 1,
      sinceMs: item.since_ms,
    });
    if (item.reason === 'review') review.push(entry);
    else decision.push(entry);
  }

  return finalizeBuckets(decision, review, triage, stalled);
}

function matchesPeerMeta(
  reason: AttentionReason,
  areas: readonly string[],
  extraTags: readonly string[],
  hayParts: readonly string[],
  filter: TaskFilterInput,
): boolean {
  const wantStatus = filter.status.trim().toLowerCase();
  if (wantStatus && wantStatus !== 'all') return false;
  const ft = parseTaskFilterTokens(filter.filter);
  if (ft.owner || ft.role || ft.batch || ft.stage) return false;
  if (ft.reasons.length > 0 && !ft.reasons.includes(reason)) return false;
  const scope = filter.scope.trim().toLowerCase();
  if (scope && scope !== 'all') {
    if (scope === 'waiting:me') {
      if (reason !== 'decision' && reason !== 'review') return false;
    } else if (scope.startsWith('channel:') || scope.startsWith('tag:')) {
      return false;
    } else {
      const wantArea = scope.startsWith('area:') ? scope.slice(5).trim() : scope;
      if (!areas.includes(wantArea)) return false;
    }
  }
  const rawQ = filter.q.trim().toLowerCase();
  if (!rawQ) return true;
  const hay = hayParts.join('\n').toLowerCase();
  const tagSet = new Set(['attention', 'needs_you', `reason:${reason}`, ...extraTags, ...areas.map((a) => `area:${a}`)]);
  for (const tok of rawQ.split(/\s+/).filter(Boolean)) {
    if (tok === '#') continue;
    if (tok.startsWith('#') && isSearchTagBody(tok.slice(1))) {
      if (!tagSet.has(tok.slice(1))) return false;
      continue;
    }
    if (tok.startsWith('reason:')) {
      if (tok.slice(7) !== reason) return false;
      continue;
    }
    if (tok.startsWith('area:')) {
      if (!areas.includes(tok.slice(5))) return false;
      continue;
    }
    if (tok.startsWith('status:') || tok.startsWith('owner:') || tok.startsWith('role:') || tok.startsWith('batch:') || tok.startsWith('channel:') || tok.startsWith('waiting:')) {
      return false;
    }
    if (!hay.includes(tok)) return false;
  }
  return true;
}

export function filterNeedsYou(
  buckets: NeedsYouBuckets,
  filter: TaskFilterInput,
  viewerHandle?: string,
  batchByTask?: ReadonlyMap<string, { readonly id: string; readonly phase: string; readonly tier: string | null }>,
): NeedsYouBuckets {
  if (!hasNarrowingTaskFilter(filter)) return buckets;
  const keep = (e: NeedsYouEntry): boolean => {
    if (e.kind === 'task') {
      if (matchesTaskFilter(e.task, filter, viewerHandle, {
        attention: e.attention,
        ...(batchByTask ? { batchId: batchByTask.get(e.task.id)?.id ?? e.task.change?.batch_id ?? null } : {}),
      })) {
        return true;
      }
      if (e.pendingApprovals && e.pendingApprovals.length > 0) {
        const areas = extractTaskAreas(e.task);
        return e.pendingApprovals.some((ap) => matchesPeerMeta(
          'decision',
          areas,
          [TASKS_TOOL_ACCESS_KIND, ...(isNetTaskApproval(ap) ? ['net'] : [])],
          [ap.id, taskApprovalSubject(ap), ap.domain ?? '', ap.target ?? '', ap.tool ?? '', ap.command ?? '', ap.reason, ap.agent, e.task.id, e.task.title],
          filter,
        ));
      }
      return false;
    }
    if (e.kind === 'proposal') {
      const p = e.proposal;
      const areas = p.area ? [p.area.toLowerCase()] : [];
      return matchesPeerMeta('triage', areas, ['proposal'], [p.id, p.title, p.area ?? '', p.rule, ...p.members.map((m) => m.title ?? m.id)], filter);
    }
    if (e.kind === 'triage') {
      const tr = e.item;
      const tc = tr.context;
      return matchesPeerMeta(
        'triage',
        tr.areas.map((a) => a.toLowerCase()),
        [tr.kind.toLowerCase()],
        [
          tr.id, tr.title, tr.ask, tr.source, tr.kind, tr.author ?? '',
          tc?.headline ?? '', tc?.summary ?? '', tc?.kind_label ?? '', tc?.source_label ?? '',
          tc?.rule_id ?? '', tc?.rule_label ?? '', tc?.why_it_matters ?? '',
          tc?.recommendation ?? '', tc?.scope_label ?? '', tc?.detail ?? '',
          ...(tc?.file_scopes ?? []),
          ...(tc?.related_tasks.flatMap((rt) => [rt.id, rt.title ?? '']) ?? []),
          ...(tc?.findings.map((f) => f.summary) ?? []),
        ],
        filter,
      );
    }
    const ib = e.item;
    const ap = e.approval;
    return matchesPeerMeta(
      ib.reason,
      [],
      [ib.kind.toLowerCase(), ...(ap && isNetTaskApproval(ap) ? ['net'] : [])],
      [
        ib.id, ib.title, ib.ask, ib.kind, ib.requester,
        ...(ap ? [ap.domain ?? '', ap.target ?? '', ap.tool ?? '', ap.command ?? '', ap.task_id ?? '', ap.task_title ?? ''] : []),
      ],
      filter,
    );
  };
  return finalizeBuckets(
    buckets.decision.filter(keep),
    buckets.review.filter(keep),
    buckets.triage.filter(keep),
    buckets.stalled.filter(keep),
  );
}

/** Formats the calm empty `Needs You` strip with graceful non-train fallback (§3.3). */
export function formatNeedsYouEmptyStrip(
  runningCount: number,
  mergeTrain: MergeTrainSummary | null | undefined,
  approvedCount: number,
): NeedsYouEmptyStrip {
  const running = Math.max(0, Math.floor(runningCount));
  const runningLabel = `${running} running`;
  if (mergeTrain != null) {
    const m = Math.max(0, Math.floor(mergeTrain.in_train_count));
    const trainLabel = `${m} in merge train`;
    return Object.freeze({
      text: `Nothing needs you \u2014 ${runningLabel}, ${trainLabel}`,
      runningCount: running,
      runningLabel,
      trainCount: m,
      trainLabel,
      trainKind: 'merge_train',
    });
  }
  const app = Math.max(0, Math.floor(approvedCount));
  if (app > 0) {
    const trainLabel = `${app} approved`;
    return Object.freeze({
      text: `Nothing needs you \u2014 ${runningLabel}, ${trainLabel}`,
      runningCount: running,
      runningLabel,
      trainCount: app,
      trainLabel,
      trainKind: 'approved',
    });
  }
  return Object.freeze({
    text: `Nothing needs you \u2014 ${runningLabel}`,
    runningCount: running,
    runningLabel,
    trainCount: 0,
    trainLabel: null,
    trainKind: 'none',
  });
}

export function formatDoneRollupLabel(done30m: number, done24h: number, expanded: boolean): string {
  return `${Math.max(0, done30m)} landed (30m) \u00b7 ${Math.max(0, done24h)} (24h) \u2014 ${expanded ? 'collapse' : 'expand'}`;
}

export function formatTodoCollapsedLabel(readyCount: number, waitingCount: number, expanded: boolean): string {
  return `Queued \u00b7 ${readyCount} ready, ${waitingCount} waiting on deps \u2014 ${expanded ? 'collapse' : 'expand'}`;
}

export function shouldExpandTodoByDefault(
  todoTotal: number,
  inProgressTotal: number,
  inReviewTotal: number,
  explicitTodo: boolean,
): boolean {
  if (explicitTodo) return true;
  if (todoTotal <= 5) return true;
  return inProgressTotal === 0 && inReviewTotal === 0;
}

export function formatBlockedReasonChip(item: StageRowItem): string {
  const t = item.task;
  const peels = t.change?.peel_count ?? 0;
  if (t.tags.some((tag) => tag.toLowerCase() === 'circuit-open')) return 'circuit-open';
  if (peels >= 2) return `peeled ${peels}x`;
  if (isParkedTask(t)) return 'parked';
  if (t.blocked_kind === 'external') return 'external';
  if (t.blocked_kind === 'owner') return 'owner hold';
  const firstDep = item.unresolvedPrereqs[0];
  if (firstDep) return `depends on ${firstDep.id}`;
  if (t.blocked_kind === 'dependency') return 'dependency';
  if (item.attention?.reason === 'stalled') return item.attention.stall_kind?.replace(/_/g, ' ') ?? 'stalled';
  return 'blocked';
}

export function formatCriticalBlockerLabel(cb: CriticalBlockerView): string {
  if (cb.attention_reason) {
    const short = ATTENTION_BUCKET_META[cb.attention_reason].shortLabel;
    const suffix = cb.unblocks_count > 0
      ? ` \u00b7 unblocks ${cb.unblocks_count} task${cb.unblocks_count === 1 ? '' : 's'}`
      : '';
    return `${short} \u00b7 ${cb.task_id}${suffix}`;
  }
  if (cb.missing) return `Missing prereq ${cb.task_id}`;
  const prefix = cb.external ? 'Blocked by \u2197 ' : 'Blocked by ';
  return `${prefix}${cb.task_id}`;
}

export function buildApprovedBatchGroups(
  rows: readonly StageRowItem[],
  mergeTrain: MergeTrainSummary | null | undefined,
): readonly ApprovedBatchGroup[] {
  if (rows.length === 0) return Object.freeze([]);
  const batches = mergeTrain?.batches ?? [];
  const rowById = new Map(rows.map((r) => [r.task.id, r]));
  const grouped: Array<{
    batchId: string;
    phase: string;
    tier: string | null;
    rows: StageRowItem[];
  }> = [];
  const claimed = new Set<string>();

  for (const b of batches) {
    const members: StageRowItem[] = [];
    for (const tid of b.task_ids) {
      const r = rowById.get(tid);
      if (r && !claimed.has(tid)) {
        claimed.add(tid);
        members.push(r);
      }
    }
    if (members.length > 0) {
      grouped.push({ batchId: b.batch_id, phase: b.phase, tier: b.tier ?? null, rows: members });
    }
  }
  // Also honor per-task `change.batch_id` when `mergeTrain.batches` wasn't populated separately.
  for (const r of rows) {
    if (claimed.has(r.task.id) || !r.batchId) continue;
    let g = grouped.find((x) => x.batchId === r.batchId);
    if (!g) {
      g = { batchId: r.batchId, phase: r.batchPhase ?? 'assembling/verifying', tier: r.batchTier, rows: [] };
      grouped.push(g);
    }
    claimed.add(r.task.id);
    g.rows.push(r);
  }

  const unbatched = rows.filter((r) => !claimed.has(r.task.id));
  if (grouped.length === 0) {
    return Object.freeze([
      Object.freeze({
        key: 'fallback',
        batchId: null,
        label: `${rows.length} approved \u00b7 awaiting close \u2014 expand`,
        phase: null,
        tier: null,
        rows: Object.freeze([...rows]),
        count: rows.length,
        queuedCount: 0,
        isFallback: true,
      }),
    ]);
  }

  if (grouped.length === 1 && unbatched.length > 0) {
    const g = grouped[0]!;
    return Object.freeze([
      Object.freeze({
        key: `batch:${g.batchId}`,
        batchId: g.batchId,
        label: `batch:${g.batchId} \u00b7 ${g.rows.length} ${g.phase} \u00b7 +${unbatched.length} queued`,
        phase: g.phase,
        tier: g.tier,
        rows: Object.freeze([...g.rows, ...unbatched]),
        count: g.rows.length,
        queuedCount: unbatched.length,
        isFallback: false,
      }),
    ]);
  }

  const out: ApprovedBatchGroup[] = grouped.map((g) =>
    Object.freeze({
      key: `batch:${g.batchId}`,
      batchId: g.batchId,
      label: `batch:${g.batchId} \u00b7 ${g.rows.length} ${g.phase}`,
      phase: g.phase,
      tier: g.tier,
      rows: Object.freeze(g.rows),
      count: g.rows.length,
      queuedCount: 0,
      isFallback: false,
    }),
  );
  if (unbatched.length > 0) {
    out.push(Object.freeze({
      key: 'unbatched',
      batchId: null,
      label: `${unbatched.length} unbatched \u00b7 queued`,
      phase: 'queued',
      tier: null,
      rows: Object.freeze(unbatched),
      count: unbatched.length,
      queuedCount: unbatched.length,
      isFallback: false,
    }));
  }
  return Object.freeze(out);
}

export function groupDoneItems(items: readonly StageRowItem[], nowMs: number): readonly DoneGroup[] {
  const buckets: Record<DoneBucketId, StageRowItem[]> = {
    last_30m: [],
    last_24h: [],
    earlier_week: [],
    older: [],
  };
  const sorted = [...items].sort((a, b) => completedMs(b.task) - completedMs(a.task) || a.task.id.localeCompare(b.task.id));
  for (const it of sorted) {
    const ts = completedMs(it.task);
    if (ts >= nowMs - DONE_WINDOW_30M_MS) buckets.last_30m.push(it);
    else if (ts >= nowMs - DONE_WINDOW_24H_MS) buckets.last_24h.push(it);
    else if (ts >= nowMs - DONE_WINDOW_WEEK_MS) buckets.earlier_week.push(it);
    else buckets.older.push(it);
  }
  const specs: readonly (readonly [DoneBucketId, string])[] = [
    ['last_30m', 'Last 30m'],
    ['last_24h', 'Last 24h'],
    ['earlier_week', 'Earlier this week'],
    ['older', 'Older'],
  ];
  const out: DoneGroup[] = [];
  for (const [bucket, label] of specs) {
    if (buckets[bucket].length > 0) {
      out.push(Object.freeze({ bucket, label, items: Object.freeze(buckets[bucket]) }));
    }
  }
  return Object.freeze(out);
}

/** Projects the `Global` tab: 4 typed `Needs You` buckets, split leaf stages, batch pills & `Done` rollup (§7.1). */
export function projectGlobalView(
  tasks: readonly TaskRow[],
  opts: {
    readonly doneTasks?: readonly TaskRow[];
    readonly proposals?: readonly TaskProposal[];
    readonly triageItems?: readonly TaskTriageItem[];
    readonly inboxItems?: readonly TaskInboxItem[];
    readonly pendingApprovals?: readonly TaskPendingApproval[];
    readonly mergeTrain?: MergeTrainSummary | null;
    readonly summaryCounts?: {
      readonly stageCounts?: StageCounts | null;
      readonly runningCount?: number | null;
      readonly done30mCount?: number | null;
      readonly done24hCount?: number | null;
    } | null;
    readonly filter?: TaskFilterInput;
    readonly focus?: string;
    readonly viewerHandle?: string;
    readonly nowMs?: number;
    readonly sla?: TaskSlaThresholds;
  } = {},
): GlobalViewProjection {
  const nowMs = opts.nowMs ?? Date.now();
  const baseFilter = opts.filter ?? { scope: '', status: '', filter: '', q: '' };
  const activeBatchFocus = parseBatchFocusId(opts.focus);
  const baseTokens = parseTaskFilterTokens(baseFilter.filter);
  const effFilter: TaskFilterInput = activeBatchFocus && !baseTokens.batch
    ? { ...baseFilter, filter: serializeTaskFilterTokens({ ...baseTokens, batch: activeBatchFocus }) }
    : baseFilter;
  const effTokens = parseTaskFilterTokens(effFilter.filter);
  const hasFilter = hasNarrowingTaskFilter(effFilter);
  const wantStatus = effFilter.status.trim().toLowerCase();
  const explicitStageOrStatus = Boolean(
    (wantStatus && wantStatus !== 'all' && wantStatus !== 'needs_decision')
    || effTokens.stage
    || effTokens.batch,
  );

  const mergedById = new Map<string, TaskRow>();
  for (const t of tasks) mergedById.set(t.id, t);
  for (const t of opts.doneTasks ?? []) {
    if (!mergedById.has(t.id)) mergedById.set(t.id, t);
  }
  const allTasks = [...mergedById.values()];
  const unblocksMap = computeTransitiveUnblocksMap(tasks);
  const batchByTask = new Map<string, { readonly id: string; readonly phase: string; readonly tier: string | null }>();
  for (const b of opts.mergeTrain?.batches ?? []) {
    for (const tid of b.task_ids) {
      batchByTask.set(tid, { id: b.batch_id, phase: b.phase, tier: b.tier ?? null });
    }
  }

  const allNeedsYou = buildNeedsYou(tasks, {
    ...(opts.proposals ? { proposals: opts.proposals } : {}),
    ...(opts.triageItems ? { triageItems: opts.triageItems } : {}),
    ...(opts.inboxItems ? { inboxItems: opts.inboxItems } : {}),
    ...(opts.pendingApprovals !== undefined ? { pendingApprovals: opts.pendingApprovals } : {}),
    ...(opts.viewerHandle ? { viewerHandle: opts.viewerHandle } : {}),
    nowMs,
    ...(opts.sla ? { sla: opts.sla } : {}),
    unblocksMap,
    byId: mergedById,
  });
  const attById = new Map<string, TaskAttention>();
  for (const r of ATTENTION_REASONS) {
    for (const e of allNeedsYou[r]) {
      if (e.kind === 'task') attById.set(e.task.id, e.attention);
    }
  }
  const needsYou = filterNeedsYou(allNeedsYou, effFilter, opts.viewerHandle, batchByTask);
  const showNeedsYou = !explicitStageOrStatus;

  const makeRow = (t: TaskRow): StageRowItem => {
    const { trail, rootId, rootTitle } = resolveTrailAndRoot(t, mergedById);
    const bm = batchByTask.get(t.id);
    const att = attById.get(t.id) ?? null;
    return Object.freeze({
      task: t,
      attention: att,
      autoHandling: att ? null : resolveTaskAutoHandling(t),
      unblocksCount: unblocksMap.get(t.id) ?? t.unblocks_count ?? 0,
      ancestorTrail: trail,
      rootId,
      rootTitle,
      unresolvedPrereqs: unresolvedPrereqsOf(t, mergedById),
      primaryArea: primaryAreaOfTask(t),
      stageAgeMs: stageEnteredMs(t),
      batchId: bm?.id ?? t.change?.batch_id ?? null,
      batchPhase: bm?.phase ?? t.change?.batch_phase ?? null,
      batchTier: bm?.tier ?? t.change?.batch_tier ?? null,
    });
  };

  const stageAcc: Record<GlobalStageId, { rows: StageRowItem[]; total: number; blocked: number; inNy: number }> = {
    blocked: { rows: [], total: 0, blocked: 0, inNy: 0 },
    in_progress: { rows: [], total: 0, blocked: 0, inNy: 0 },
    in_review: { rows: [], total: 0, blocked: 0, inNy: 0 },
    approved: { rows: [], total: 0, blocked: 0, inNy: 0 },
    todo: { rows: [], total: 0, blocked: 0, inNy: 0 },
  };
  const autoHandling: AutoHandlingEntry[] = [];
  const doneRows: StageRowItem[] = [];
  const archivedRows: StageRowItem[] = [];
  let localDone30m = 0;
  let localDone24h = 0;
  let localDoneTotal = 0;

  const isLandedDone = (t: TaskRow): boolean =>
    doneTaskResolutionKind(t) === null && !t.tags.some((tag) => tag.toLowerCase() === 'superseded');

  for (const t of allTasks) {
    if (t.status !== 'done' && t.tags.some((tag) => tag.toLowerCase() === 'superseded')) continue;
    if (isContainerTask(t)) continue;
    if (t.status === 'done') {
      localDoneTotal += 1;
      if (isLandedDone(t)) {
        const cts = completedMs(t);
        if (cts >= nowMs - DONE_WINDOW_30M_MS) localDone30m += 1;
        if (cts >= nowMs - DONE_WINDOW_24H_MS) localDone24h += 1;
      }
    }
    const att = attById.get(t.id) ?? null;
    const bid = batchByTask.get(t.id)?.id ?? t.change?.batch_id ?? null;
    if (!matchesTaskFilter(t, effFilter, opts.viewerHandle, { attention: att, nowMs, batchId: bid })) continue;

    if (t.status === 'done') {
      doneRows.push(makeRow(t));
      continue;
    }
    if (t.status === 'archived') {
      archivedRows.push(makeRow(t));
      continue;
    }
    const sid: GlobalStageId | null =
      effTokens.stage === 'blocked' && att?.reason === 'stalled' ? 'blocked'
      : t.status === 'blocked' ? 'blocked'
      : t.status === 'in_progress' ? 'in_progress'
      : t.status === 'in_review' ? 'in_review'
      : t.status === 'approved' ? 'approved'
      : t.status === 'todo' ? 'todo'
      : t.status === 'needs_decision' && !needsYou.taskIds.has(t.id) ? 'blocked'
      : null;
    if (!sid) continue;
    const acc = stageAcc[sid];
    acc.total += 1;
    if (t.status === 'blocked') acc.blocked += 1;
    const promoted = showNeedsYou && needsYou.taskIds.has(t.id);
    if (promoted) {
      acc.inNy += 1;
    } else {
      const row = makeRow(t);
      acc.rows.push(row);
      if (showNeedsYou && row.autoHandling) {
        const ah = row.autoHandling;
        autoHandling.push(Object.freeze({
          key: `auto:${t.id}`,
          task: t,
          autoHandling: ah,
          parentTitle: row.ancestorTrail.at(-1)?.title ?? t.parent_title ?? null,
          rootId: row.rootId,
          rootTitle: row.rootTitle,
          unresolvedPrereqs: row.unresolvedPrereqs,
          primaryArea: row.primaryArea,
          unblocksCount: Math.max(row.unblocksCount, ah.unblocks_count),
          priority: t.priority,
          sinceMs: ah.since_ms > 0 ? ah.since_ms : t.updated_at,
        }));
      }
    }
  }

  autoHandling.sort(cmpNeedsYou);

  stageAcc.blocked.rows.sort(
    (a, b) => b.unblocksCount - a.unblocksCount || a.task.priority - b.task.priority || a.stageAgeMs - b.stageAgeMs || a.task.id.localeCompare(b.task.id),
  );
  stageAcc.in_progress.rows.sort(
    (a, b) => a.task.priority - b.task.priority || b.task.updated_at - a.task.updated_at || a.task.id.localeCompare(b.task.id),
  );
  stageAcc.in_review.rows.sort(
    (a, b) => a.task.priority - b.task.priority || a.stageAgeMs - b.stageAgeMs || a.task.id.localeCompare(b.task.id),
  );
  stageAcc.approved.rows.sort(
    (a, b) => a.task.priority - b.task.priority || a.stageAgeMs - b.stageAgeMs || a.task.id.localeCompare(b.task.id),
  );
  stageAcc.todo.rows.sort((a, b) => {
    const ra = a.unresolvedPrereqs.length === 0 ? 0 : 1;
    const rb = b.unresolvedPrereqs.length === 0 ? 0 : 1;
    if (ra !== rb) return ra - rb;
    if (a.task.priority !== b.task.priority) return a.task.priority - b.task.priority;
    if (a.unblocksCount !== b.unblocksCount) return b.unblocksCount - a.unblocksCount;
    const ca = a.task.created_ms ?? a.task.updated_at;
    const cb = b.task.created_ms ?? b.task.updated_at;
    return ca - cb || a.task.id.localeCompare(b.task.id);
  });
  archivedRows.sort((a, b) => b.task.updated_at - a.task.updated_at || a.task.id.localeCompare(b.task.id));

  const mkStage = (id: GlobalStageId, label: string): StageSection =>
    Object.freeze({
      id,
      label,
      rows: Object.freeze(stageAcc[id].rows),
      totalCount: stageAcc[id].total,
      blockedCount: stageAcc[id].blocked,
      inNeedsYouCount: stageAcc[id].inNy,
    });

  const todoReadyCount = stageAcc.todo.rows.filter((r) => r.unresolvedPrereqs.length === 0).length;
  const todoWaitingCount = stageAcc.todo.rows.length - todoReadyCount;
  const approvedBatches = buildApprovedBatchGroups(stageAcc.approved.rows, opts.mergeTrain);
  const doneGroups = groupDoneItems(doneRows, nowMs);

  const sc = opts.summaryCounts;
  const done30mCount = hasFilter
    ? doneRows.filter((r) => isLandedDone(r.task) && completedMs(r.task) >= nowMs - DONE_WINDOW_30M_MS).length
    : (sc?.done30mCount ?? localDone30m);
  const done24hCount = hasFilter
    ? doneRows.filter((r) => isLandedDone(r.task) && completedMs(r.task) >= nowMs - DONE_WINDOW_24H_MS).length
    : (sc?.done24hCount ?? localDone24h);
  const doneTotalCount = hasFilter
    ? doneRows.length
    : Math.max(sc?.stageCounts?.done ?? 0, localDoneTotal, done24hCount);

  const runningCount = !hasFilter && typeof sc?.runningCount === 'number'
    ? sc.runningCount
    : stageAcc.in_progress.total + stageAcc.in_review.total;
  const approvedCount = !hasFilter && typeof sc?.stageCounts?.approved === 'number'
    ? sc.stageCounts.approved
    : stageAcc.approved.total;
  const emptyStrip = formatNeedsYouEmptyStrip(runningCount, opts.mergeTrain, approvedCount);

  const stageRowSum =
    stageAcc.blocked.rows.length
    + stageAcc.in_progress.rows.length
    + stageAcc.in_review.rows.length
    + stageAcc.approved.rows.length
    + stageAcc.todo.rows.length;
  const hasAnyMatch =
    (showNeedsYou && needsYou.total > 0)
    || stageRowSum > 0
    || doneRows.length > 0
    || archivedRows.length > 0;

  return Object.freeze({
    needsYou,
    allNeedsYou,
    showNeedsYou,
    emptyStrip,
    autoHandling: Object.freeze(autoHandling),
    blocked: mkStage('blocked', 'Blocked / Stalled'),
    inProgress: mkStage('in_progress', 'In Progress'),
    inReview: mkStage('in_review', 'In Review'),
    approved: mkStage('approved', opts.mergeTrain != null ? 'Approved \u2192 Merge Train' : 'Approved'),
    approvedBatches,
    todo: mkStage('todo', 'Todo'),
    todoReadyCount,
    todoWaitingCount,
    doneGroups,
    doneLoadedCount: doneRows.length,
    doneTotalCount,
    done30mCount,
    done24hCount,
    archivedRows: Object.freeze(archivedRows),
    explicitStageOrStatus,
    activeBatchFocus: activeBatchFocus || effTokens.batch,
    hasAnyMatch,
    hasFilter,
  });
}

function buildNormalizedDeps(tasks: readonly TaskRow[]): {
  readonly deps: Map<string, Set<string>>;
  readonly unblocks: Map<string, Set<string>>;
} {
  const deps = new Map<string, Set<string>>();
  const unblocks = new Map<string, Set<string>>();
  const add = (dep: string, prereq: string): void => {
    if (!dep || !prereq || dep === prereq) return;
    let ds = deps.get(dep);
    if (!ds) { ds = new Set(); deps.set(dep, ds); }
    ds.add(prereq);
    let us = unblocks.get(prereq);
    if (!us) { us = new Set(); unblocks.set(prereq, us); }
    us.add(dep);
  };
  for (const t of tasks) {
    for (const p of t.depends_on) add(t.id, p);
    for (const p of t.edges?.depends_on ?? []) add(t.id, p);
    for (const d of t.edges?.unblocks ?? []) add(d, t.id);
  }
  return { deps, unblocks };
}

/** Deterministic 3-tier client fallback workstream grouping mirroring `project_workstreams` (§7.2). */
export function buildFallbackWorkstreams(
  tasks: readonly TaskRow[],
  attentions: ReadonlyMap<string, TaskAttention>,
  unblocksMap: ReadonlyMap<string, number>,
): readonly WorkstreamView[] {
  const live = tasks.filter((t) => !t.tags.some((tag) => tag.toLowerCase() === 'superseded'));
  const byId = buildTaskIndex(live);
  const { deps, unblocks } = buildNormalizedDeps(live);
  const parentOf = (t: TaskRow): string | null => t.parent_id ?? t.edges?.parent_id ?? null;

  const makeWs = (
    id: string,
    kind: WorkstreamKind,
    title: string,
    memberIds: string[],
    originThread: WorkstreamOriginThread | null,
  ): WorkstreamView => {
    const uniq = [...new Set(memberIds)].sort();
    const memberSet = new Set(uniq);
    const leafCounts: Record<string, number> = {};
    let doneCount = 0;
    let totalCount = 0;
    let nonTerminal = 0;
    let updatedAt = 0;
    let priority = 4;
    const areaCounts = new Map<string, number>();
    const agents = new Set<string>();
    const leaves: TaskRow[] = [];

    for (const tid of uniq) {
      const t = byId.get(tid);
      if (!t) continue;
      updatedAt = Math.max(updatedAt, t.updated_at);
      priority = Math.min(priority, t.priority);
      for (const a of extractTaskAreas(t)) areaCounts.set(a, (areaCounts.get(a) ?? 0) + 1);
      if (isContainerTask(t)) continue;
      leaves.push(t);
      if (t.status === 'archived') continue;
      totalCount += 1;
      leafCounts[t.status] = (leafCounts[t.status] ?? 0) + 1;
      if (t.status === 'done') doneCount += 1;
      else nonTerminal += 1;
      if (!isTerminalStatus(t.status) && t.status !== 'todo') {
        for (const raw of [
          ...(t.edges?.working_on ?? []),
          ...(t.edges?.assigned_to ?? []),
          ...(t.edges?.review_by ?? []),
          t.dispatched_worker ?? '',
          t.dispatched_reviewer ?? '',
          t.assignee ?? '',
          t.owner ?? '',
        ]) {
          const c = raw.trim();
          if (c && !isSyntheticTaskPrincipal(c)) agents.add(c);
        }
      }
    }

    const memo = new Map<string, number>();
    const chainLen = (tid: string, seen: Set<string>): number => {
      const hit = memo.get(tid);
      if (hit !== undefined) return hit;
      let best = 0;
      for (const nxt of unblocks.get(tid) ?? []) {
        if (!memberSet.has(nxt) || seen.has(nxt)) continue;
        const nt = byId.get(nxt);
        if (!nt || isTerminalStatus(nt.status)) continue;
        seen.add(nxt);
        best = Math.max(best, chainLen(nxt, seen));
        seen.delete(nxt);
      }
      memo.set(tid, 1 + best);
      return 1 + best;
    };

    let bestBlocker: CriticalBlockerView | null = null;
    const consider = (cand: CriticalBlockerView): void => {
      if (!bestBlocker) { bestBlocker = cand; return; }
      const score = (c: CriticalBlockerView): number =>
        (c.attention_reason ? 1_000_000 : 0) + c.chain_len * 1_000 + c.unblocks_count;
      if (score(cand) > score(bestBlocker) || (score(cand) === score(bestBlocker) && cand.task_id.localeCompare(bestBlocker.task_id) < 0)) {
        bestBlocker = cand;
      }
    };
    for (const tid of uniq) {
      const t = byId.get(tid);
      if (!t || isTerminalStatus(t.status)) continue;
      const att = attentions.get(tid) ?? null;
      if (att || t.status === 'blocked') {
        consider(Object.freeze({
          task_id: tid,
          title: t.title,
          status: t.status,
          attention_reason: att?.reason ?? null,
          unblocks_count: unblocksMap.get(tid) ?? 0,
          chain_len: chainLen(tid, new Set([tid])),
          external: false,
          missing: false,
        }));
      }
      for (const p of unresolvedPrereqsOf(t, byId)) {
        if (memberSet.has(p.id)) continue;
        const pt = byId.get(p.id);
        const patt = attentions.get(p.id) ?? null;
        const missing = !p.exists || Boolean(p.deleted) || p.status === 'archived';
        if (missing || patt || p.status === 'blocked' || t.status === 'blocked') {
          consider(Object.freeze({
            task_id: p.id,
            title: p.title ?? pt?.title ?? p.id,
            status: p.status ?? pt?.status ?? null,
            attention_reason: patt?.reason ?? null,
            unblocks_count: unblocksMap.get(p.id) ?? 1,
            chain_len: 1 + chainLen(tid, new Set([tid])),
            external: true,
            missing,
          }));
        }
      }
    }

    const areas = [...areaCounts.entries()]
      .sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))
      .map(([a]) => a);
    const completed = leaves.length > 0 && nonTerminal === 0 && (totalCount > 0 || leaves.every((l) => isTerminalStatus(l.status)));
    return Object.freeze({
      id,
      kind,
      title,
      done_count: doneCount,
      total_count: totalCount,
      leaf_counts: Object.freeze(leafCounts),
      active_agents: Object.freeze([...agents]),
      critical_blocker: bestBlocker,
      areas: Object.freeze(areas),
      origin_thread: originThread,
      completed,
      task_ids: Object.freeze(uniq),
      updated_at: updatedAt,
      priority,
    });
  };

  const assigned = new Set<string>();
  const out: WorkstreamView[] = [];

  // Tier 1: container roots with >= 1 live descendant.
  const groups = new Map<string, string[]>();
  for (const t of live) {
    let cur = t.id;
    const seen = new Set([cur]);
    for (let hop = 0; hop < MAX_TASK_DEPTH; hop += 1) {
      const node = byId.get(cur);
      const pid = node ? parentOf(node) : null;
      if (!pid || seen.has(pid)) break;
      if (!byId.has(pid) && !node?.parent_title) break;
      seen.add(pid);
      cur = pid;
    }
    if (cur !== t.id) {
      const list = groups.get(cur) ?? [];
      list.push(t.id);
      groups.set(cur, list);
    }
  }
  for (const [rootId, members] of groups) {
    if (byId.has(rootId)) members.push(rootId);
    for (const m of members) assigned.add(m);
    const rootNode = byId.get(rootId);
    const firstChild = members.map((m) => byId.get(m)).find((n) => n?.parent_id === rootId && n.parent_title);
    const title = rootNode?.title ?? firstChild?.parent_title ?? rootId;
    const otId = rootNode?.origin_thread_id;
    out.push(makeWs(rootId, 'container', title, members, otId ? { id: otId, channel: rootNode?.channel ?? null } : null));
  }

  // Tier 2: origin-thread clusters (>= 2 ungrouped root tasks).
  const byThread = new Map<string, string[]>();
  for (const t of live) {
    if (assigned.has(t.id)) continue;
    const ot = t.origin_thread_id ?? t.origins.find((o) => o.thread_id)?.thread_id ?? null;
    if (!ot) continue;
    const list = byThread.get(ot) ?? [];
    list.push(t.id);
    byThread.set(ot, list);
  }
  for (const [tid, members] of byThread) {
    if (members.length < 2) continue;
    for (const m of members) assigned.add(m);
    const first = byId.get(members[0]!);
    const orig = first?.origins.find((o) => o.exists && (o.title || o.text));
    const title = orig?.title ?? orig?.text ?? first?.title ?? tid;
    const channel = orig?.channel ?? first?.channel ?? null;
    out.push(makeWs(`thread:${tid}`, 'thread', title, members, { id: tid, channel, title }));
  }

  // Tier 3: weakly connected dependency chains (>= 2) + standalone singletons.
  const remaining = new Set(live.filter((t) => !assigned.has(t.id)).map((t) => t.id));
  const visited = new Set<string>();
  const activeSolo: string[] = [];
  const doneSolo: string[] = [];
  for (const start of [...remaining].sort()) {
    if (visited.has(start)) continue;
    visited.add(start);
    const comp = [start];
    const q = [start];
    while (q.length > 0) {
      const cur = q.shift()!;
      for (const map of [deps, unblocks]) {
        for (const nbr of map.get(cur) ?? []) {
          if (remaining.has(nbr) && !visited.has(nbr)) {
            visited.add(nbr);
            comp.push(nbr);
            q.push(nbr);
          }
        }
      }
    }
    comp.sort();
    if (comp.length >= 2) {
      const head = comp[0]!;
      out.push(makeWs(`chain:${head}`, 'chain', byId.get(head)?.title ?? head, comp, null));
    } else if (isTerminalStatus(byId.get(start)!.status)) {
      doneSolo.push(start);
    } else {
      activeSolo.push(start);
    }
  }
  if (activeSolo.length > 0) out.push(makeWs('standalone', 'standalone', 'Standalone', activeSolo, null));
  if (doneSolo.length > 0) out.push(makeWs('standalone-completed', 'standalone', 'Standalone (completed)', doneSolo, null));

  out.sort((a, b) => {
    if (a.completed !== b.completed) return a.completed ? 1 : -1;
    const sa = a.kind === 'standalone' ? 1 : 0;
    const sb = b.kind === 'standalone' ? 1 : 0;
    if (sa !== sb) return sa - sb;
    const na = a.critical_blocker?.attention_reason ? 0 : 1;
    const nb = b.critical_blocker?.attention_reason ? 0 : 1;
    if (na !== nb) return na - nb;
    const ua = a.critical_blocker?.unblocks_count ?? 0;
    const ub = b.critical_blocker?.unblocks_count ?? 0;
    if (ua !== ub) return ub - ua;
    const act = (w: WorkstreamView): number =>
      (w.leaf_counts['in_progress'] ?? 0) + (w.leaf_counts['in_review'] ?? 0) + (w.leaf_counts['approved'] ?? 0);
    if (act(a) !== act(b)) return act(b) - act(a);
    return a.priority - b.priority || b.updated_at - a.updated_at || a.id.localeCompare(b.id);
  });
  return Object.freeze(out);
}

export function collectExploreFacets(
  tasks: readonly TaskRow[],
  attentions: ReadonlyMap<string, TaskAttention>,
  viewerHandle?: string,
): ExploreFacets {
  const areaCounts = new Map<string, number>();
  const reasonCounts: Record<AttentionReason, number> = { decision: 0, review: 0, triage: 0, stalled: 0 };
  const ownerCounts = new Map<string, { label: string; count: number }>();
  const roleCounts = new Map<string, number>();
  let meCount = 0;
  let unassignedCount = 0;

  for (const t of tasks) {
    if (t.status === 'archived') continue;
    for (const a of extractTaskAreas(t)) areaCounts.set(a, (areaCounts.get(a) ?? 0) + 1);
    const att = attentions.get(t.id);
    if (att) reasonCounts[att.reason] += 1;
    if (matchesTaskOwner(t, 'me', viewerHandle)) meCount += 1;
    if (matchesTaskOwner(t, 'unassigned', viewerHandle)) unassignedCount += 1;
    const seenOwner = new Set<string>();
    const seenRole = new Set<string>();
    for (const raw of collectTaskActors(t)) {
      const lc = raw.toLowerCase();
      if (lc.startsWith('role:')) {
        const bare = lc.slice(5).trim();
        if (bare && !seenRole.has(bare)) {
          seenRole.add(bare);
          roleCounts.set(bare, (roleCounts.get(bare) ?? 0) + 1);
        }
        continue;
      }
      if (isSyntheticTaskPrincipal(raw)) continue;
      const id = `owner:${lc}`;
      if (seenOwner.has(id)) continue;
      seenOwner.add(id);
      const label = lc.startsWith('human:') ? `@${raw.slice(6)}` : `@${stripAgentPrincipal(raw)}`;
      ownerCounts.set(id, { label, count: (ownerCounts.get(id)?.count ?? 0) + 1 });
    }
    for (const w of t.waiting_on ?? []) {
      if (resolveWaitingEntryKind(w) !== 'role') continue;
      const bare = w.target.trim().toLowerCase().replace(/^role:/, '');
      if (bare && !seenRole.has(bare)) {
        seenRole.add(bare);
        roleCounts.set(bare, (roleCounts.get(bare) ?? 0) + 1);
      }
    }
  }

  const areas = [...areaCounts.entries()]
    .sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))
    .map(([id, count]) => Object.freeze({ id, label: id, count }));
  const nyTotal = reasonCounts.decision + reasonCounts.review + reasonCounts.triage + reasonCounts.stalled;
  const reasons: ScopeFacetPill[] = [
    Object.freeze({ id: 'needs_you', label: 'Any Needs You', count: nyTotal }),
    ...ATTENTION_REASONS.map((r) =>
      Object.freeze({ id: `reason:${r}`, label: ATTENTION_BUCKET_META[r].label, count: reasonCounts[r] }),
    ),
  ];
  const owners: ScopeFacetPill[] = [];
  if (meCount > 0) owners.push(Object.freeze({ id: 'owner:me', label: 'Me', count: meCount }));
  if (unassignedCount > 0) owners.push(Object.freeze({ id: 'owner:unassigned', label: 'Unassigned', count: unassignedCount }));
  for (const [bare, count] of [...roleCounts.entries()].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))) {
    owners.push(Object.freeze({ id: `role:${bare}`, label: `role:${bare}`, count }));
  }
  for (const [id, meta] of [...ownerCounts.entries()].sort((a, b) => b[1].count - a[1].count || a[1].label.localeCompare(b[1].label))) {
    owners.push(Object.freeze({ id, label: meta.label, count: meta.count }));
  }
  return Object.freeze({
    areas: Object.freeze(areas),
    reasons: Object.freeze(reasons),
    owners: Object.freeze(owners),
  });
}

/** Projects the `Explore` tab workstream cards, focus resolution, and live facet counts (§7.2). */
export function projectExploreView(
  tasks: readonly TaskRow[],
  opts: {
    readonly workstreams?: readonly WorkstreamView[];
    readonly completedWorkstreamCount?: number;
    readonly filter?: TaskFilterInput;
    readonly focus?: string;
    readonly viewerHandle?: string;
    readonly nowMs?: number;
    readonly sla?: TaskSlaThresholds;
  } = {},
): ExploreViewProjection {
  const filter = opts.filter ?? { scope: '', status: '', filter: '', q: '' };
  const ft = parseTaskFilterTokens(filter.filter);
  const includeCompleted = ft.completed;
  const hasTaskFilter = hasNarrowingTaskFilter(filter);
  const wantArchived = filter.status.trim().toLowerCase() === 'archived'
    || /(?:^|\s)(?:#?status:archived|#archived)(?:\s|$)/i.test(filter.q);
  const scopedTasks = wantArchived ? tasks : tasks.filter((t) => t.status !== 'archived');
  const byId = buildTaskIndex(scopedTasks);
  const unblocksMap = computeTransitiveUnblocksMap(scopedTasks);
  const attentions = new Map<string, TaskAttention>();
  for (const t of scopedTasks) {
    const att = resolveTaskAttention(t, {
      ...(opts.viewerHandle ? { viewerHandle: opts.viewerHandle } : {}),
      ...(opts.nowMs !== undefined ? { nowMs: opts.nowMs } : {}),
      ...(opts.sla ? { sla: opts.sla } : {}),
      unblocksCount: unblocksMap.get(t.id) ?? 0,
    });
    if (att) attentions.set(t.id, att);
  }

  const allWs = opts.workstreams ?? buildFallbackWorkstreams(scopedTasks, attentions, unblocksMap);
  const wsByTaskId = new Map<string, WorkstreamView>();
  for (const ws of allWs) {
    for (const tid of ws.task_ids) wsByTaskId.set(tid, ws);
  }

  const rawFocus = (opts.focus ?? '').trim();
  const focus = rawFocus && !isBatchFocus(rawFocus) ? rawFocus : '';
  let focusedWorkstreamId: string | null = null;
  let focusedTaskId: string | null = null;
  if (focus) {
    const direct = allWs.find((w) => w.id === focus);
    if (direct) {
      focusedWorkstreamId = direct.id;
      if (byId.has(focus)) focusedTaskId = focus;
    } else {
      const owner = wsByTaskId.get(focus);
      if (owner) {
        focusedWorkstreamId = owner.id;
        focusedTaskId = focus;
      }
    }
  }
  const missingFocus = focus && !focusedWorkstreamId ? focus : null;

  const matchedTaskIds = new Set<string>();
  for (const t of scopedTasks) {
    if (matchesTaskFilter(t, filter, opts.viewerHandle, { attention: attentions.get(t.id) ?? null })) {
      matchedTaskIds.add(t.id);
    }
  }

  const visible = allWs.filter((ws) => {
    const isFocused = focusedWorkstreamId === ws.id;
    if (!includeCompleted && ws.completed && !isFocused) return false;
    if (!hasTaskFilter) return true;
    return ws.task_ids.some((tid) => matchedTaskIds.has(tid));
  });

  const completedCount = opts.completedWorkstreamCount ?? allWs.filter((w) => w.completed).length;
  const facetTasks = includeCompleted
    ? scopedTasks
    : scopedTasks.filter((t) => {
        const w = wsByTaskId.get(t.id);
        return !w || !w.completed;
      });
  const facets = collectExploreFacets(facetTasks, attentions, opts.viewerHandle);

  return Object.freeze({
    workstreams: Object.freeze(visible),
    completedCount,
    includeCompleted,
    matchedTaskIds,
    hasTaskFilter,
    focusedWorkstreamId,
    focusedTaskId,
    missingFocus,
    wsByTaskId,
    byId,
    attentions,
    facets,
  });
}

export function dagStatusGlyph(status: TaskStatus | null, attention: TaskAttention | null): {
  readonly glyph: string;
  readonly tone: BadgeTone;
} {
  if (status === 'done') return { glyph: '\u2713', tone: 'ok' };
  if (attention) return { glyph: '!', tone: ATTENTION_BUCKET_META[attention.reason].tone };
  switch (status) {
    case 'in_progress':
      return { glyph: '\u25cf', tone: 'accent' };
    case 'in_review':
      return { glyph: '\u25d0', tone: 'info' };
    case 'approved':
      return { glyph: '\u25b8', tone: 'ok' };
    case 'blocked':
      return { glyph: '!', tone: 'danger' };
    case 'needs_decision':
      return { glyph: '!', tone: 'warn' };
    case 'todo':
      return { glyph: '\u25cb', tone: 'neutral' };
    default:
      return { glyph: '?', tone: 'neutral' };
  }
}

/** Builds deterministic Kahn topological chains/waves for one expanded `Explore` workstream (§7.2). */
export function projectWorkstreamDag(
  ws: WorkstreamView,
  byId: ReadonlyMap<string, TaskRow>,
  wsByTaskId: ReadonlyMap<string, WorkstreamView>,
  opts: {
    readonly attentions?: ReadonlyMap<string, TaskAttention>;
    readonly matchedTaskIds?: ReadonlySet<string>;
    readonly hasTaskFilter?: boolean;
  } = {},
): WorkstreamDag {
  const allMembers = ws.task_ids.map((id) => byId.get(id)).filter((t): t is TaskRow => t !== undefined);
  const withoutRoot = ws.kind === 'container' ? allMembers.filter((t) => t.id !== ws.id) : allMembers;
  const members = withoutRoot.length > 0 ? withoutRoot : allMembers;
  const memberSet = new Set(members.map((t) => t.id));
  const memberById = new Map(members.map((t) => [t.id, t]));

  const upstream = new Map<string, Set<string>>();
  const downstream = new Map<string, Set<string>>();
  for (const t of members) {
    upstream.set(t.id, new Set());
    downstream.set(t.id, new Set());
  }
  const addEdge = (prereq: string, dep: string): void => {
    if (prereq === dep || !memberSet.has(prereq) || !memberSet.has(dep)) return;
    upstream.get(dep)!.add(prereq);
    downstream.get(prereq)!.add(dep);
  };
  for (const t of members) {
    for (const p of t.depends_on) addEdge(p, t.id);
    for (const p of t.edges?.depends_on ?? []) addEdge(p, t.id);
    for (const d of t.edges?.unblocks ?? []) addEdge(t.id, d);
  }

  const makeExtStub = (id: string, direction: 'in' | 'out', hint?: TaskPrereqEntry): DagExternalStub => {
    const peerTask = byId.get(id);
    const peerWs = wsByTaskId.get(id) ?? null;
    const exists = hint ? hint.exists && !hint.deleted : Boolean(peerTask);
    const status = hint?.status ?? peerTask?.status ?? null;
    const deleted = Boolean(hint?.deleted);
    const missing = !exists || status === 'archived';
    return Object.freeze({
      id,
      title: hint?.title ?? peerTask?.title ?? id,
      status,
      missing,
      deleted,
      stub: hint?.stub ?? (deleted ? `Deleted prereq (${id})` : status === 'archived' ? `Archived prereq (${id})` : !exists ? `Missing prereq (${id})` : null),
      peerWorkstreamId: peerWs && peerWs.id !== ws.id ? peerWs.id : null,
      peerWorkstreamTitle: peerWs && peerWs.id !== ws.id ? peerWs.title : null,
      direction,
    });
  };

  const extByKey = new Map<string, DagExternalStub>();
  const nodeExt = new Map<string, DagExternalStub[]>();
  const relatesMap = new Map<string, string>();
  const originMap = new Map<string, TaskOriginEntry>();

  for (const t of members) {
    const list: DagExternalStub[] = [];
    const seenIn = new Set<string>();
    const hintById = new Map(t.prerequisites.map((p) => [p.id, p]));
    for (const pid of [...t.depends_on, ...(t.edges?.depends_on ?? []), ...t.prerequisites.map((p) => p.id)]) {
      if (memberSet.has(pid) || pid === ws.id || seenIn.has(pid)) continue;
      seenIn.add(pid);
      const stub = makeExtStub(pid, 'in', hintById.get(pid));
      list.push(stub);
      extByKey.set(`in:${pid}`, stub);
    }
    for (const did of t.edges?.unblocks ?? []) {
      if (memberSet.has(did) || did === ws.id) continue;
      if (!extByKey.has(`out:${did}`)) extByKey.set(`out:${did}`, makeExtStub(did, 'out'));
    }
    nodeExt.set(t.id, list);
    for (const rid of t.edges?.relates_to ?? []) {
      if (!relatesMap.has(rid)) relatesMap.set(rid, byId.get(rid)?.title ?? rid);
    }
    for (const o of t.origins) {
      if (!originMap.has(o.id)) originMap.set(o.id, o);
    }
  }

  // On-matched-chain propagation for topological continuity under active facets.
  const hasFilter = Boolean(opts.hasTaskFilter);
  const matchedSet = opts.matchedTaskIds;
  const onChain = new Set<string>();
  if (hasFilter && matchedSet) {
    const walk = (start: string, adj: Map<string, Set<string>>): void => {
      const q = [start];
      while (q.length > 0) {
        const cur = q.shift()!;
        for (const nxt of adj.get(cur) ?? []) {
          if (!onChain.has(nxt)) {
            onChain.add(nxt);
            q.push(nxt);
          }
        }
      }
    };
    for (const t of members) {
      if (matchedSet.has(t.id)) {
        onChain.add(t.id);
        walk(t.id, upstream);
        walk(t.id, downstream);
      }
    }
  }

  // Critical path: longest remaining non-terminal chain inside this workstream.
  const remLen = new Map<string, number>();
  const remNext = new Map<string, string | null>();
  const calcRem = (id: string, seen: Set<string>): number => {
    const hit = remLen.get(id);
    if (hit !== undefined) return hit;
    const t = memberById.get(id);
    if (!t || isTerminalStatus(t.status)) { remLen.set(id, 0); return 0; }
    let best = 0;
    let bestNxt: string | null = null;
    for (const nxt of [...(downstream.get(id) ?? [])].sort()) {
      if (seen.has(nxt)) continue;
      seen.add(nxt);
      const l = calcRem(nxt, seen);
      seen.delete(nxt);
      if (l > best) { best = l; bestNxt = nxt; }
    }
    remLen.set(id, 1 + best);
    remNext.set(id, bestNxt);
    return 1 + best;
  };
  const criticalIds = new Set<string>();
  const cbId = ws.critical_blocker?.task_id ?? null;
  let cpStart: string | null = cbId && memberSet.has(cbId) ? cbId : null;
  if (!cpStart) {
    let maxL = 1;
    for (const t of members) {
      const l = calcRem(t.id, new Set([t.id]));
      if (l > maxL) { maxL = l; cpStart = t.id; }
    }
  } else {
    calcRem(cpStart, new Set([cpStart]));
  }
  while (cpStart && !criticalIds.has(cpStart)) {
    criticalIds.add(cpStart);
    cpStart = remNext.get(cpStart) ?? null;
  }

  const depthOf = (t: TaskRow): number => {
    let d = 0;
    let cur = t.parent_id ?? t.edges?.parent_id ?? null;
    const seen = new Set([t.id]);
    while (cur && cur !== ws.id && memberSet.has(cur) && !seen.has(cur) && d < MAX_TASK_DEPTH) {
      seen.add(cur);
      d += 1;
      const p = memberById.get(cur);
      cur = p ? (p.parent_id ?? p.edges?.parent_id ?? null) : null;
    }
    return d;
  };

  const toNode = (t: TaskRow): DagNode => {
    const att = opts.attentions?.get(t.id) ?? null;
    const { glyph, tone } = dagStatusGlyph(t.status, att);
    const matched = !hasFilter || Boolean(matchedSet?.has(t.id));
    return Object.freeze({
      task: t,
      depth: depthOf(t),
      attention: att,
      glyph,
      tone,
      matched,
      dimmed: hasFilter && !matched,
      onMatchedChain: !hasFilter || onChain.has(t.id),
      onCriticalPath: criticalIds.has(t.id),
      isCriticalBlocker: cbId === t.id,
      upstreamIds: Object.freeze([...(upstream.get(t.id) ?? [])].sort()),
      downstreamIds: Object.freeze([...(downstream.get(t.id) ?? [])].sort()),
      externalDeps: Object.freeze(nodeExt.get(t.id) ?? []),
    });
  };

  const cmpNode = (a: TaskRow, b: TaskRow): number => {
    const da = a.status === 'done' ? 0 : 1;
    const db = b.status === 'done' ? 0 : 1;
    if (da !== db) return da - db;
    return a.priority - b.priority || a.id.localeCompare(b.id);
  };

  const runKahn = (ids: readonly string[]): readonly DagWave[] => {
    const sub = new Set(ids);
    const inDeg = new Map<string, number>();
    for (const id of ids) {
      let c = 0;
      for (const p of upstream.get(id) ?? []) if (sub.has(p)) c += 1;
      inDeg.set(id, c);
    }
    let frontier = ids.filter((id) => (inDeg.get(id) ?? 0) === 0).map((id) => memberById.get(id)!);
    const placed = new Set<string>();
    const waves: DagWave[] = [];
    while (frontier.length > 0) {
      frontier.sort(cmpNode);
      const idx = waves.length + 1;
      waves.push(Object.freeze({ index: idx, label: `Wave ${idx}`, nodes: Object.freeze(frontier.map(toNode)) }));
      const next: TaskRow[] = [];
      for (const cur of frontier) {
        placed.add(cur.id);
        for (const nxt of downstream.get(cur.id) ?? []) {
          if (!sub.has(nxt) || placed.has(nxt)) continue;
          const nd = (inDeg.get(nxt) ?? 0) - 1;
          inDeg.set(nxt, nd);
          if (nd === 0) next.push(memberById.get(nxt)!);
        }
      }
      frontier = next;
    }
    const leftover = ids.filter((id) => !placed.has(id)).map((id) => memberById.get(id)!);
    if (leftover.length > 0) {
      leftover.sort(cmpNode);
      const idx = waves.length + 1;
      waves.push(Object.freeze({ index: idx, label: `Wave ${idx}`, nodes: Object.freeze(leftover.map(toNode)) }));
    }
    return Object.freeze(waves);
  };

  const allIds = members.map((t) => t.id).sort();
  const waves = runKahn(allIds);

  // Split into connected components so linear chains render as compact `A ✓ → B → C` pills
  // while branching components render as aligned `Wave 1 → Wave 2` columns.
  const visited = new Set<string>();
  const components: DagComponent[] = [];
  const isolated: string[] = [];
  for (const start of allIds) {
    if (visited.has(start)) continue;
    visited.add(start);
    const comp = [start];
    const q = [start];
    while (q.length > 0) {
      const cur = q.shift()!;
      for (const adj of [upstream, downstream]) {
        for (const nbr of adj.get(cur) ?? []) {
          if (!visited.has(nbr)) {
            visited.add(nbr);
            comp.push(nbr);
            q.push(nbr);
          }
        }
      }
    }
    comp.sort();
    if (comp.length === 1) {
      isolated.push(comp[0]!);
    } else {
      const cw = runKahn(comp);
      const isLinear = cw.length >= 2 && cw.every((w) => w.nodes.length === 1);
      components.push(Object.freeze({ key: comp[0]!, isLinear, hasEdges: true, waves: cw }));
    }
  }
  if (isolated.length > 0) {
    components.push(Object.freeze({ key: 'items', isLinear: false, hasEdges: false, waves: runKahn(isolated) }));
  }

  return Object.freeze({
    components: Object.freeze(components),
    waves,
    externalStubs: Object.freeze([...extByKey.values()]),
    relatesTo: Object.freeze([...relatesMap.entries()].map(([id, title]) => Object.freeze({ id, title }))),
    originLinks: Object.freeze([...originMap.values()]),
    totalNodes: members.length,
  });
}

export function collectScopeFacets(tasks: readonly TaskRow[], maxPills = 4): readonly ScopeFacetPill[] {
  const counts = new Map<string, { label: string; count: number }>();
  for (const t of tasks) {
    if (isTerminalStatus(t.status)) continue;
    for (const area of extractTaskAreas(t)) {
      const id = `area:${area}`;
      const prev = counts.get(id);
      counts.set(id, { label: area, count: (prev?.count ?? 0) + 1 });
    }
    if (t.channel) {
      const ch = t.channel.trim();
      if (ch) {
        const id = `channel:${ch.toLowerCase()}`;
        const prev = counts.get(id);
        counts.set(id, { label: `#${ch}`, count: (prev?.count ?? 0) + 1 });
      }
    }
  }
  return Object.freeze(
    [...counts.entries()]
      .sort((a, b) => b[1].count - a[1].count || a[1].label.localeCompare(b[1].label))
      .slice(0, maxPills)
      .map(([id, meta]) => Object.freeze({ id, label: meta.label, count: meta.count })),
  );
}

type StatusShortcutVisibility = 'always' | 'nonempty' | 'active';

const STATUS_SHORTCUT_SPECS: readonly (readonly [TaskStatus, string, IconName | undefined, StatusShortcutVisibility])[] = [
  ['in_progress', 'In progress', 'bot', 'always'],
  ['in_review', 'In review', 'eye', 'always'],
  ['approved', 'Approved', 'check', 'nonempty'],
  ['blocked', 'Blocked tasks', 'alert-triangle', 'always'],
  ['todo', 'Todo', 'square', 'nonempty'],
  ['done', 'Done', 'check-circle', 'always'],
  ['needs_decision', 'Needs decision', 'alert-circle', 'active'],
  ['archived', 'Archived', undefined, 'nonempty'],
];

function makeShortcut(id: string, label: string, active: boolean, count: number, icon?: IconName): TaskFilterShortcut {
  return Object.freeze({
    id,
    label,
    ...(icon ? { icon } : {}),
    active,
    ...(count > 0 ? { count } : {}),
  });
}

/** Builds `<imp-filter-box>` / page-search shortcut descriptors with live counts for `tasks.board`. */
export function buildTaskFilterShortcuts(
  tasks: readonly TaskRow[],
  needsYou: NeedsYouBuckets,
  state: TaskFilterState,
  opts: { readonly completedWorkstreamCount?: number; readonly stageCounts?: StageCounts | null } = {},
): readonly TaskFilterShortcut[] {
  const statusCounts = new Map<TaskStatus, number>();
  let openCount = 0;
  for (const t of tasks) {
    statusCounts.set(t.status, (statusCounts.get(t.status) ?? 0) + 1);
    if (!isTerminalStatus(t.status)) openCount += 1;
  }
  const activeScope = state.scope.trim().toLowerCase();
  const activeStatus = state.status.trim().toLowerCase();
  const ft = parseTaskFilterTokens(state.filter);

  const out: TaskFilterShortcut[] = [
    makeShortcut('needs_you', 'Needs You', ft.needsYou, needsYou.total, 'inbox'),
    makeShortcut('scope:waiting:me', 'Waiting on me', activeScope === 'waiting:me', needsYou.counts.decision + needsYou.counts.review, 'hourglass'),
  ];
  for (const r of ATTENTION_REASONS) {
    const meta = ATTENTION_BUCKET_META[r];
    const count = needsYou.counts[r];
    const active = ft.reasons.includes(r);
    if (active || count > 0) {
      out.push(makeShortcut(`reason:${r}`, meta.shortLabel, active, count, meta.icon));
    }
  }
  if (state.tab === 'explore' || ft.completed) {
    out.push(makeShortcut('completed', 'Show completed', ft.completed, opts.completedWorkstreamCount ?? 0, 'check-circle'));
  }

  let sawActiveStatus = !activeStatus;
  for (const [st, label, icon, vis] of STATUS_SHORTCUT_SPECS) {
    const loaded = statusCounts.get(st) ?? 0;
    const count = st === 'done' && loaded === 0 && opts.stageCounts ? opts.stageCounts.done : loaded;
    const active = activeStatus === st;
    if (active) sawActiveStatus = true;
    if (vis === 'always' || active || (vis === 'nonempty' && count > 0)) {
      out.push(makeShortcut(`status:${st}`, label, active, count, icon));
    }
  }
  if (!sawActiveStatus) {
    out.push(makeShortcut(`status:${activeStatus}`, activeStatus, true, 0));
  }

  const facets = collectScopeFacets(tasks);
  let sawActiveScope = !activeScope || activeScope === 'waiting:me';
  for (const f of facets) {
    const active = activeScope === f.id || (f.id.startsWith('area:') && activeScope === f.id.slice(5));
    if (active) sawActiveScope = true;
    if (active || facets.length > 1 || f.count < openCount) {
      out.push(makeShortcut(`scope:${f.id}`, f.label, active, f.count));
    }
  }
  if (!sawActiveScope) {
    const label = activeScope.startsWith('channel:')
      ? `#${activeScope.slice(8)}`
      : activeScope.startsWith('area:')
        ? activeScope.slice(5)
        : activeScope;
    out.push(makeShortcut(`scope:${activeScope}`, label, true, 0));
  }

  return Object.freeze(out);
}

/** Applies a single shortcut toggle onto canonical `tab`/`scope`/`status`/`filter`/`q` state. */
export function applyTaskFilterShortcutToggle(
  state: TaskFilterState,
  id: string,
  active: boolean,
): TaskFilterState {
  const ft = parseTaskFilterTokens(state.filter);
  if (id === 'needs_you' || id === 'attention') {
    const nextFilter = serializeTaskFilterTokens({
      ...ft,
      needsYou: active,
      ...(active ? { stage: '' } : {}),
    });
    return Object.freeze(
      active
        ? { ...state, status: '', filter: nextFilter }
        : { ...state, filter: nextFilter },
    );
  }
  if (id.startsWith('reason:')) {
    const r = normalizeAttentionReason(id.slice(7));
    if (!r) return state;
    const set = new Set(ft.reasons);
    if (active) set.add(r);
    else set.delete(r);
    return Object.freeze({
      ...state,
      ...(active ? { status: '' } : {}),
      filter: serializeTaskFilterTokens({ ...ft, reasons: [...set], ...(active ? { stage: '' } : {}) }),
    });
  }
  if (id === 'completed') {
    return Object.freeze({ ...state, filter: serializeTaskFilterTokens({ ...ft, completed: active }) });
  }
  if (id.startsWith('owner:')) {
    const val = id.slice(6).trim().toLowerCase();
    return Object.freeze({
      ...state,
      filter: serializeTaskFilterTokens({ ...ft, owner: active ? val : (ft.owner === val ? '' : ft.owner), ...(active ? { role: '' } : {}) }),
    });
  }
  if (id.startsWith('role:')) {
    const val = id.slice(5).trim().toLowerCase();
    return Object.freeze({
      ...state,
      filter: serializeTaskFilterTokens({ ...ft, role: active ? val : (ft.role === val ? '' : ft.role), ...(active ? { owner: '' } : {}) }),
    });
  }
  if (id.startsWith('scope:')) {
    const val = id.slice(6).trim().toLowerCase();
    if (!val) return state;
    const cur = state.scope.trim().toLowerCase();
    const same = cur === val || (val.startsWith('area:') && cur === val.slice(5));
    return Object.freeze(
      active
        ? { ...state, scope: val }
        : { ...state, scope: same ? '' : state.scope },
    );
  }
  if (id.startsWith('status:')) {
    const val = id.slice(7).trim().toLowerCase();
    if (!val) return state;
    return Object.freeze(
      active
        ? { ...state, status: val, filter: serializeTaskFilterTokens({ ...ft, stage: '' }) }
        : { ...state, status: state.status.trim().toLowerCase() === val ? '' : state.status },
    );
  }
  return state;
}

// ---------------------------------------------------------------------------
// Keyed DOM reconciliation & shared-scroller multi-section virtualization.
// ---------------------------------------------------------------------------

/** Total rendered-row threshold above which `tasks.board` virtualizes list sections. */
export const TASKS_VIRTUAL_THRESHOLD = 30;
/** Extra rows mounted before and after the visible window in each active virtual section. */
export const TASKS_VIRTUAL_OVERSCAN = 3;

const FALLBACK_VIEWPORT_PX = 720;
const EST_SECTION_CHROME_PX = 36;
const EST_NESTED_HEAD_PX = 64;
const MAX_SYNC_PASSES = 4;
const DEFAULT_GAP_PX: Readonly<Record<TasksVirtualGap, number>> = Object.freeze({
  sm: 4,
  md: 8,
  lg: 12,
});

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

const taskElSeq = new WeakMap<Element, number>();
let nextTaskElSeq = 1;
function taskElKey(el: Element): number {
  let id = taskElSeq.get(el);
  if (id === undefined) {
    id = nextTaskElSeq++;
    taskElSeq.set(el, id);
  }
  return id;
}

/** Reconciles element-only children in place via `reconcileKeyed` (LIS + `moveBefore`, zero wipe). */
export function reconcileTaskElements(parent: HTMLElement, desired: readonly HTMLElement[]): void {
  if (desired.length === 0) {
    if (parent.childNodes.length > 0) parent.replaceChildren();
    return;
  }
  const cur = parent.children;
  if (cur.length === desired.length) {
    let same = true;
    for (let i = 0; i < desired.length; i += 1) {
      if (cur[i] !== desired[i]) {
        same = false;
        break;
      }
    }
    if (same) return;
  }
  reconcileKeyed(parent, desired, taskElKey, (el) => el);
}

/** Returns `true` when `el` is hidden or nested inside a closed `<details>` below `root`. */
export function isTaskNodeHidden(el: HTMLElement, root: HTMLElement): boolean {
  let cur: HTMLElement | null = el;
  while (cur && cur !== root) {
    if (cur.hidden || cur.hasAttribute('hidden')) return true;
    const parent: HTMLElement | null = cur.parentElement;
    if (parent && parent.tagName.toUpperCase() === 'DETAILS' && cur.tagName.toUpperCase() !== 'SUMMARY') {
      if (!(parent as HTMLDetailsElement).open) return true;
    }
    cur = parent;
  }
  return false;
}

function hasHiddenAncestor(el: HTMLElement): boolean {
  let cur: HTMLElement | null = el;
  while (cur) {
    if (cur.hidden || cur.hasAttribute('hidden')) return true;
    cur = cur.parentElement;
  }
  return false;
}

function clearVirtualRowAttrs(el: HTMLElement): void {
  if (el.dataset['vlast'] !== undefined) delete el.dataset['vlast'];
  if (el.dataset['vpinned'] !== undefined) {
    delete el.dataset['vpinned'];
    el.style.removeProperty('inset-block-start');
  }
}

interface MountedVirtualRow {
  el: HTMLElement;
  idx: number;
  renderGen: number;
  isLast: boolean;
  isPinned: boolean;
  pinnedTop: number;
}

interface VirtualSectionState {
  readonly id: string;
  readonly el: HTMLDivElement;
  readonly lead: HTMLDivElement;
  readonly trail: HTMLDivElement;
  ac: AbortController;
  virt: Virtualizer;
  items: readonly unknown[];
  keys: string[];
  render: (item: unknown, index: number) => HTMLElement;
  estimateSize: number;
  gap: TasksVirtualGap;
  overscan: number;
  parentSectionId: string | null;
  parentItemKey: string | null;
  depth: number;
  order: number;
  specGen: number;
  dirty: boolean;
  winStart: number;
  winEnd: number;
  lastPinned: string | null;
  leadPx: number;
  trailPx: number;
  lastTop: number;
  mounted: Map<string, MountedVirtualRow>;
}

/**
 * Coordinates one or more `createVirtualizer` list sections sharing a single bounded scroller
 * (preserving semantic section/bucket/details/workstream wrappers and zero nested scrollbars).
 * Reuses `createVirtualizer.attach` for the single passive scroll + resize observer, pauses while
 * inactive or 0-sized, and disconnects cleanly on `signal` abort.
 */
export function createTasksVirtualHost(opts: TasksVirtualHostOptions): TasksVirtualHost {
  const { scroller, onMount, onUnmount, onReveal } = opts;
  const doc = scroller.ownerDocument;
  const hostAc = new AbortController();
  const sig = AbortSignal.any([opts.signal, hostAc.signal]);
  const sections = new Map<string, VirtualSectionState>();
  const seenInPass = new Set<string>();
  const gapCache = new Map<TasksVirtualGap, number>();
  const pendingRemeasure = new Map<string, Set<string>>();
  const pinnedBySection = new Map<string, string>();

  let active = opts.isActive ? opts.isActive() : true;
  let disposed = false;
  let inPass = false;
  let syncing = false;
  let suppressAttachNotify = false;
  let renderGen = 0;
  let nextOrder = 0;
  let paneHidden = false;
  let needsMeasure = false;
  let lastWidth = 0;
  let lastVp = 0;
  let lastSyncedScrollTop = -1;
  let expectedScrollTop: number | null = null;
  let savedScrollTop = 0;
  let savedAnchors: readonly TasksVirtualAnchor[] = [];
  let attachAc: AbortController | null = null;
  let detachProbe: (() => void) | null = null;

  const checkHidden = (): boolean => {
    if (!active || (opts.isActive && !opts.isActive())) return true;
    if (doc.visibilityState === 'hidden') return true;
    if (hasHiddenAncestor(scroller)) return true;
    if (typeof scroller.clientHeight === 'number' && scroller.clientHeight <= 0) return true;
    if (typeof scroller.clientWidth === 'number' && scroller.clientWidth <= 0) return true;
    return false;
  };

  const canMeasureLayout = (): boolean =>
    !checkHidden()
    && typeof scroller.clientHeight === 'number'
    && scroller.clientHeight > 0
    && typeof scroller.getBoundingClientRect === 'function';

  const readClientWidth = (): number =>
    typeof scroller.clientWidth === 'number' && scroller.clientWidth > 0 ? scroller.clientWidth : 0;

  const readViewportHeight = (): number =>
    typeof scroller.clientHeight === 'number' && scroller.clientHeight > 0
      ? scroller.clientHeight
      : (lastVp > 0 ? lastVp : FALLBACK_VIEWPORT_PX);

  const readScrollerTop = (): number =>
    scroller.getBoundingClientRect().top + (typeof scroller.clientTop === 'number' ? scroller.clientTop : 0);

  const readScrollPadBottom = (): number => {
    const gcs = doc.defaultView?.getComputedStyle;
    if (typeof gcs !== 'function') return 0;
    const raw = parseFloat(gcs.call(doc.defaultView, scroller).scrollPaddingBottom || '0');
    return Number.isFinite(raw) && raw > 0 ? raw : 0;
  };

  const setSpacer = (sec: VirtualSectionState, leadPx: number, trailPx: number): void => {
    const l = Math.max(0, Math.round(leadPx * 100) / 100);
    const t = Math.max(0, Math.round(trailPx * 100) / 100);
    if (Math.abs(l - sec.leadPx) >= 0.25) {
      sec.leadPx = l;
      sec.lead.style.setProperty('block-size', `${l}px`);
    }
    if (Math.abs(t - sec.trailPx) >= 0.25) {
      sec.trailPx = t;
      sec.trail.style.setProperty('block-size', `${t}px`);
    }
  };

  const setScrollTop = (next: number): void => {
    const clamped = Math.max(0, next);
    const cur = scroller.scrollTop ?? 0;
    if (Math.abs(cur - clamped) < 0.5) return;
    expectedScrollTop = clamped;
    scroller.scrollTop = clamped;
    expectedScrollTop = scroller.scrollTop ?? clamped;
  };

  const makeVirt = (
    keysRef: () => readonly string[],
    count: number,
    estimateSize: number,
    overscan: number,
    pinnedKey: string | null,
    secSig: AbortSignal,
  ): Virtualizer =>
    createVirtualizer({
      count,
      estimateSize,
      keyFor: (i) => keysRef()[i] ?? String(i),
      overscan,
      pinnedKey,
      signal: secSig,
    });

  const resetSectionVirt = (sec: VirtualSectionState): void => {
    const pk = pinnedBySection.get(sec.id) ?? null;
    sec.ac.abort();
    sec.ac = new AbortController();
    sec.virt = makeVirt(
      () => sec.keys,
      sec.keys.length,
      sec.estimateSize,
      sec.overscan,
      pk,
      AbortSignal.any([sig, sec.ac.signal]),
    );
    sec.winStart = -1;
    sec.winEnd = -1;
  };

  const flagRemeasure = (sectionId: string, key: string): void => {
    let set = pendingRemeasure.get(sectionId);
    if (!set) {
      set = new Set();
      pendingRemeasure.set(sectionId, set);
    }
    set.add(key);
  };

  const destroyChildrenOf = (parentId: string, parentItemKey?: string): void => {
    const doomed: string[] = [];
    for (const sec of sections.values()) {
      if (sec.parentSectionId === parentId && (parentItemKey === undefined || sec.parentItemKey === parentItemKey)) {
        doomed.push(sec.id);
      }
    }
    for (const id of doomed) destroySection(id);
  };

  const destroySection = (id: string): void => {
    const sec = sections.get(id);
    if (!sec) return;
    destroyChildrenOf(id);
    for (const row of sec.mounted.values()) {
      const pe = row.el.parentElement;
      if (pe === sec.el || !pe?.classList.contains('imp-tasks-vlist')) {
        clearVirtualRowAttrs(row.el);
      }
      onUnmount?.(row.el);
    }
    sec.mounted.clear();
    pendingRemeasure.delete(id);
    sec.ac.abort();
    sections.delete(id);
  };

  const getGapPx = (sec: VirtualSectionState, el: HTMLElement, isLast: boolean, isPinned: boolean): number => {
    const cached = gapCache.get(sec.gap);
    if (cached !== undefined) return cached;
    if (!isLast && !isPinned) {
      const gcs = doc.defaultView?.getComputedStyle;
      if (typeof gcs === 'function') {
        const raw = parseFloat(gcs.call(doc.defaultView, el).marginBottom || '');
        if (Number.isFinite(raw) && raw >= 0) {
          gapCache.set(sec.gap, raw);
          return raw;
        }
      }
    }
    return DEFAULT_GAP_PX[sec.gap];
  };

  const readRowHeight = (el: HTMLElement): number => {
    if (typeof el.getBoundingClientRect === 'function') {
      const h = el.getBoundingClientRect().height;
      return Number.isFinite(h) ? h : 0;
    }
    const oh = el.offsetHeight;
    return typeof oh === 'number' && Number.isFinite(oh) ? oh : 0;
  };

  const syncPinnedTop = (sec: VirtualSectionState, row: MountedVirtualRow): void => {
    const top = Math.max(0, Math.round(sec.virt.offsetOf(row.idx) * 100) / 100);
    if (Math.abs(top - row.pinnedTop) >= 0.25) {
      row.pinnedTop = top;
      row.el.style.setProperty('inset-block-start', `${top}px`);
    }
  };

  const syncSectionSpacers = (sec: VirtualSectionState): void => {
    const tot = sec.virt.totalSize;
    if (sec.winStart < 0 || sec.winEnd <= sec.winStart) {
      setSpacer(sec, tot, 0);
    } else {
      const before = sec.virt.offsetOf(sec.winStart);
      const after = Math.max(0, tot - sec.virt.offsetOf(sec.winEnd));
      setSpacer(sec, before, after);
    }
    for (const row of sec.mounted.values()) {
      if (row.isPinned) syncPinnedTop(sec, row);
    }
  };

  const computeWindow = (
    sec: VirtualSectionState,
    secTop: number,
    scrollTop: number,
    vp: number,
    closed: boolean,
  ): { start: number; end: number; before: number; after: number; pinnedIdx: number } => {
    const n = sec.keys.length;
    const tot = sec.virt.totalSize;
    if (n === 0 || closed) {
      return { start: 0, end: 0, before: 0, after: 0, pinnedIdx: -1 };
    }
    const pk = pinnedBySection.get(sec.id) ?? null;
    if (sec.virt.pinnedKey !== pk) sec.virt.setPinnedKey(pk);
    const relTop = scrollTop - secTop;
    const relBot = relTop + vp;
    const margin = sec.overscan * sec.estimateSize;
    if (relBot + margin <= 0 || relTop - margin >= tot) {
      const pi = pk !== null ? sec.virt.indexOfKey(pk) : -1;
      return { start: 0, end: 0, before: tot, after: 0, pinnedIdx: pi };
    }
    const visStart = Math.max(0, Math.min(tot, relTop));
    const visEnd = Math.max(visStart, Math.min(tot, relBot));
    sec.virt.setViewport(visStart, visEnd - visStart);
    const r = sec.virt.range();
    const pi = pk !== null ? sec.virt.indexOfKey(pk) : -1;
    const offPinned = pi >= 0 && (pi < r.startIndex || pi >= r.endIndex) ? pi : -1;
    return {
      start: r.startIndex,
      end: r.endIndex,
      before: r.offsetBefore,
      after: r.offsetAfter,
      pinnedIdx: offPinned,
    };
  };

  interface MeasureTarget {
    readonly sec: VirtualSectionState;
    readonly key: string;
    readonly row: MountedVirtualRow;
  }

  const paintSection = (
    sec: VirtualSectionState,
    secTop: number,
    scrollTop: number,
    vp: number,
    closed: boolean,
    useLayout: boolean,
    measureLeaving: boolean,
    fresh: MeasureTarget[],
  ): void => {
    sec.lastTop = secTop;
    const win = computeWindow(sec, secTop, scrollTop, vp, closed);
    const pk = win.pinnedIdx >= 0 ? (sec.keys[win.pinnedIdx] ?? null) : null;
    if (!sec.dirty && win.start === sec.winStart && win.end === sec.winEnd && pk === sec.lastPinned) {
      setSpacer(sec, win.before, win.after);
      if (pk !== null) {
        const pr = sec.mounted.get(pk);
        if (pr && pr.isPinned) syncPinnedTop(sec, pr);
      }
      return;
    }

    const wantIndices: number[] = [];
    const keep = new Set<string>();
    if (win.pinnedIdx >= 0 && win.pinnedIdx < win.start) {
      wantIndices.push(win.pinnedIdx);
      keep.add(sec.keys[win.pinnedIdx]!);
    }
    for (let i = win.start; i < win.end; i += 1) {
      const k = sec.keys[i]!;
      if (!keep.has(k)) {
        keep.add(k);
        wantIndices.push(i);
      }
    }
    if (win.pinnedIdx >= 0 && win.pinnedIdx >= win.end) {
      const k = sec.keys[win.pinnedIdx]!;
      if (!keep.has(k)) {
        keep.add(k);
        wantIndices.push(win.pinnedIdx);
      }
    }

    // Measure rows leaving the window before detaching so spacers replace their exact in-flow height
    // (no scrollTop adjustment: the leaving row already occupied `nextSize` in the DOM).
    let beforePx = win.before;
    let afterPx = win.after;
    if (measureLeaving && useLayout && !closed && sec.mounted.size > 0) {
      let changed = false;
      for (const [k, row] of sec.mounted) {
        if (keep.has(k) && k !== pk) continue;
        const idx = sec.virt.indexOfKey(k);
        if (idx < 0) continue;
        const h = readRowHeight(row.el);
        if (!(h > 0)) continue;
        const nextSize = h + (row.isLast ? 0 : getGapPx(sec, row.el, row.isLast, row.isPinned));
        if (Math.abs(nextSize - sec.virt.sizeOf(idx)) >= 0.5) {
          sec.virt.measureIndex(idx, nextSize);
          changed = true;
        }
      }
      if (changed) {
        const tot = sec.virt.totalSize;
        if (win.end <= win.start) {
          beforePx = tot;
          afterPx = 0;
        } else {
          beforePx = sec.virt.offsetOf(win.start);
          afterPx = Math.max(0, tot - sec.virt.offsetOf(win.end));
        }
        if (sec.parentSectionId && sec.parentItemKey) {
          flagRemeasure(sec.parentSectionId, sec.parentItemKey);
        }
      }
    }

    const desired: HTMLElement[] = [sec.lead];
    const newlyMounted: HTMLElement[] = [];
    const lastIdx = sec.keys.length - 1;
    const prevMounted = sec.mounted;
    const nextMounted = new Map<string, MountedVirtualRow>();
    const replacedEls: HTMLElement[] = [];

    for (const idx of wantIndices) {
      const k = sec.keys[idx]!;
      const isPinned = idx === win.pinnedIdx;
      const isLast = idx === lastIdx;
      const prev = prevMounted.get(k);
      let el: HTMLElement;
      let isFresh = false;
      if (prev && !sec.dirty && prev.renderGen === sec.specGen) {
        el = prev.el;
      } else {
        el = sec.render(sec.items[idx], idx);
        isFresh = true;
        if (prev && prev.el !== el) {
          replacedEls.push(prev.el);
          newlyMounted.push(el);
        } else if (!prev) {
          newlyMounted.push(el);
        }
      }
      if (isLast) {
        if (el.dataset['vlast'] !== 'true') el.dataset['vlast'] = 'true';
      } else if (el.dataset['vlast'] !== undefined) {
        delete el.dataset['vlast'];
      }
      let pinnedTop = prev?.isPinned && prev.el === el ? prev.pinnedTop : -1;
      if (isPinned) {
        if (el.dataset['vpinned'] !== 'true') el.dataset['vpinned'] = 'true';
        const top = Math.max(0, Math.round(sec.virt.offsetOf(idx) * 100) / 100);
        if (Math.abs(top - pinnedTop) >= 0.25) {
          pinnedTop = top;
          el.style.setProperty('inset-block-start', `${top}px`);
        }
      } else {
        if (el.dataset['vpinned'] !== undefined) {
          delete el.dataset['vpinned'];
          el.style.removeProperty('inset-block-start');
        }
        pinnedTop = -1;
      }
      const row: MountedVirtualRow = { el, idx, renderGen: sec.specGen, isLast, isPinned, pinnedTop };
      nextMounted.set(k, row);
      if (isFresh || (prev && prev.isLast !== isLast)) {
        fresh.push({ sec, key: k, row });
      }
      desired.push(el);
    }
    desired.push(sec.trail);

    reconcileTaskElements(sec.el, desired);
    setSpacer(sec, beforePx, afterPx);

    for (const [k, row] of prevMounted) {
      if (keep.has(k)) continue;
      destroyChildrenOf(sec.id, k);
      const pe = row.el.parentElement;
      if (!pe || pe === sec.el || !pe.classList.contains('imp-tasks-vlist')) {
        clearVirtualRowAttrs(row.el);
      }
      onUnmount?.(row.el);
    }
    for (const oldEl of replacedEls) {
      clearVirtualRowAttrs(oldEl);
      onUnmount?.(oldEl);
    }

    sec.mounted = nextMounted;
    sec.winStart = win.start;
    sec.winEnd = win.end;
    sec.lastPinned = pk;
    sec.dirty = false;

    for (const el of newlyMounted) onMount?.(el);
  };

  const sectionsAtDepth = (depth: number): VirtualSectionState[] => {
    const out: VirtualSectionState[] = [];
    for (const sec of sections.values()) {
      if (sec.depth === depth) out.push(sec);
    }
    if (out.length > 1) out.sort((a, b) => a.order - b.order);
    return out;
  };

  const paintAndMeasure = (
    adjustScroll: boolean,
    measureAll: boolean,
    measureLeaving = false,
    overrideScrollTop?: number,
    forceEstimated = false,
  ): void => {
    if (disposed || sig.aborted || syncing || sections.size === 0) return;
    syncing = true;
    try {
      let needAll = measureAll;
      let checkLeave = measureLeaving;
      for (let pass = 0; pass < MAX_SYNC_PASSES; pass += 1) {
        const useLayout = !forceEstimated && canMeasureLayout();
        const scrollTop = overrideScrollTop !== undefined ? overrideScrollTop : (scroller.scrollTop ?? 0);
        const vp = forceEstimated ? (lastVp > 0 ? lastVp : FALLBACK_VIEWPORT_PX) : readViewportHeight();
        const scTop = useLayout ? readScrollerTop() : 0;
        const fresh: MeasureTarget[] = [];
        let estCursor = 0;
        let recheckTops = false;

        for (let depth = 0; depth < 6; depth += 1) {
          const level = sectionsAtDepth(depth);
          if (level.length === 0) break;
          const closedFlags = new Array<boolean>(level.length);
          const tops = new Array<number>(level.length);
          for (let i = 0; i < level.length; i += 1) {
            const sec = level[i]!;
            const closed = isTaskNodeHidden(sec.el, scroller);
            closedFlags[i] = closed;
            if (closed) {
              tops[i] = 0;
            } else if (useLayout) {
              tops[i] = sec.el.getBoundingClientRect().top - scTop + scrollTop;
            } else if (depth === 0) {
              tops[i] = estCursor;
              estCursor += sec.virt.totalSize + EST_SECTION_CHROME_PX;
            } else {
              const parent = sec.parentSectionId ? sections.get(sec.parentSectionId) : undefined;
              const pIdx = parent && sec.parentItemKey ? parent.virt.indexOfKey(sec.parentItemKey) : -1;
              if (parent && pIdx >= 0) {
                const minParent = EST_NESTED_HEAD_PX + sec.virt.totalSize;
                if (parent.virt.sizeOf(pIdx) < minParent) parent.virt.measureIndex(pIdx, minParent);
                tops[i] = parent.lastTop + parent.virt.offsetOf(pIdx) + EST_NESTED_HEAD_PX;
              } else {
                tops[i] = estCursor;
              }
            }
          }
          for (let i = 0; i < level.length; i += 1) {
            const sec = level[i]!;
            if (!sections.has(sec.id)) continue;
            const wasDirty = sec.dirty || sec.winStart < 0;
            const wasZero = sec.leadPx === 0 && sec.trailPx === 0;
            paintSection(sec, tops[i]!, scrollTop, vp, closedFlags[i]!, useLayout, checkLeave, fresh);
            if (wasDirty || (wasZero && sec.leadPx + sec.trailPx > 0)) recheckTops = true;
          }
          if (inPass) {
            const stale: string[] = [];
            for (const sec of sections.values()) {
              if (sec.depth === depth + 1 && sec.specGen !== renderGen) stale.push(sec.id);
            }
            for (const id of stale) destroySection(id);
          }
        }
        checkLeave = false;
        const postTop = overrideScrollTop !== undefined ? overrideScrollTop : (scroller.scrollTop ?? 0);
        const scrollClamped = overrideScrollTop === undefined && Math.abs(postTop - scrollTop) >= 0.5;
        lastSyncedScrollTop = postTop;

        if (!useLayout) break;
        const mustRepaint = scrollClamped || (recheckTops && sections.size > 1);

        const targets: Array<MeasureTarget & { readonly fromChild: boolean }> = [];
        const seenEls = new Set<HTMLElement>();
        const pushTarget = (t: MeasureTarget, fromChild: boolean): void => {
          if (!seenEls.has(t.row.el) && sections.has(t.sec.id)) {
            seenEls.add(t.row.el);
            targets.push({ ...t, fromChild });
          }
        };
        if (needAll) {
          for (const sec of sections.values()) {
            for (const [key, row] of sec.mounted) pushTarget({ sec, key, row }, false);
          }
        } else {
          for (const t of fresh) pushTarget(t, false);
          for (const [sid, keys] of pendingRemeasure) {
            const sec = sections.get(sid);
            if (!sec) continue;
            for (const key of keys) {
              const row = sec.mounted.get(key);
              if (row) pushTarget({ sec, key, row }, true);
            }
          }
        }
        pendingRemeasure.clear();
        needAll = false;
        if (targets.length === 0) {
          if (mustRepaint) continue;
          break;
        }

        const updates: Array<{
          readonly sec: VirtualSectionState;
          readonly key: string;
          readonly idx: number;
          readonly size: number;
          readonly oldEnd: number;
          readonly fromChild: boolean;
        }> = [];
        for (const { sec, key, row, fromChild } of targets) {
          const h = readRowHeight(row.el);
          if (!(h > 0)) continue;
          const nextSize = h + (row.isLast ? 0 : getGapPx(sec, row.el, row.isLast, row.isPinned));
          const curSize = sec.virt.sizeOf(row.idx);
          if (Math.abs(nextSize - curSize) >= 0.5) {
            updates.push({
              sec,
              key,
              idx: row.idx,
              size: nextSize,
              oldEnd: sec.lastTop + sec.virt.offsetOf(row.idx) + curSize,
              fromChild,
            });
          }
        }
        if (updates.length === 0) {
          if (mustRepaint) continue;
          break;
        }
        if (updates.length > 1) updates.sort((a, b) => a.sec.depth - b.sec.depth || a.idx - b.idx);

        let scrollDelta = 0;
        const adjustedKeys = new Set<string>();
        const changedSecs = new Set<VirtualSectionState>();
        let flaggedParent = false;
        for (const u of updates) {
          const oldSize = u.sec.virt.sizeOf(u.idx);
          const d = u.sec.virt.measureIndex(u.idx, u.size);
          if (adjustScroll && !u.fromChild) {
            const parentAdjusted = Boolean(
              u.sec.parentSectionId
              && u.sec.parentItemKey
              && adjustedKeys.has(`${u.sec.parentSectionId}\0${u.sec.parentItemKey}`),
            );
            if (parentAdjusted) {
              adjustedKeys.add(`${u.sec.id}\0${u.key}`);
            } else {
              const adj = d !== 0 ? d : (scrollTop >= u.oldEnd ? u.size - oldSize : 0);
              if (adj !== 0) {
                scrollDelta += adj;
                adjustedKeys.add(`${u.sec.id}\0${u.key}`);
              }
            }
          }
          changedSecs.add(u.sec);
          if (u.sec.parentSectionId && u.sec.parentItemKey) {
            flagRemeasure(u.sec.parentSectionId, u.sec.parentItemKey);
            flaggedParent = true;
          }
        }
        for (const sec of changedSecs) syncSectionSpacers(sec);
        if (adjustScroll && Math.abs(scrollDelta) >= 0.5) {
          setScrollTop((scroller.scrollTop ?? 0) + scrollDelta);
        }
        const curTop = scroller.scrollTop ?? 0;
        lastSyncedScrollTop = curTop;

        let needAnother = mustRepaint || flaggedParent || Math.abs(scrollDelta) >= 0.5 || sections.size > 1;
        if (!needAnother) {
          for (const sec of changedSecs) {
            const w = computeWindow(sec, sec.lastTop, curTop, vp, false);
            if (w.start !== sec.winStart || w.end !== sec.winEnd) {
              needAnother = true;
              break;
            }
          }
        }
        if (!needAnother) break;
      }
    } finally {
      syncing = false;
    }
  };

  const recordFastScroll = (): void => {
    if (checkHidden()) return;
    const top = scroller.scrollTop ?? 0;
    savedScrollTop = top;
    if (top <= 0 || sections.size === 0) {
      savedAnchors = [];
      return;
    }
    const vp = readViewportHeight();
    const out: TasksVirtualAnchor[] = [];
    for (const sec of sectionsAtDepth(0)) {
      if (sec.keys.length === 0 || sec.winEnd <= sec.winStart) continue;
      const relTop = top - sec.lastTop;
      if (relTop >= sec.virt.totalSize || relTop + vp <= 0) continue;
      const i0 = Math.max(0, sec.virt.indexAtOffset(Math.max(0, relTop)));
      for (let i = i0; i < sec.keys.length && out.length < 4; i += 1) {
        out.push({
          sectionId: sec.id,
          key: sec.keys[i]!,
          relTop: sec.lastTop + sec.virt.offsetOf(i) - top,
        });
      }
      if (out.length >= 4) break;
    }
    savedAnchors = out;
  };

  const pickAnchor = (
    anchors: readonly TasksVirtualAnchor[] | undefined,
  ): { readonly anchor: TasksVirtualAnchor; readonly sec: VirtualSectionState; readonly idx: number } | null => {
    if (!anchors || anchors.length === 0) return null;
    for (const a of anchors) {
      const sec = sections.get(a.sectionId);
      if (!sec || isTaskNodeHidden(sec.el, scroller)) continue;
      const idx = sec.virt.indexOfKey(a.key);
      if (idx >= 0) return { anchor: a, sec, idx };
    }
    return null;
  };

  const restoreToAnchor = (
    hit: { readonly anchor: TasksVirtualAnchor; readonly sec: VirtualSectionState; readonly idx: number },
    measureAll: boolean,
  ): void => {
    const useLayout = canMeasureLayout();
    const secTop = useLayout
      ? hit.sec.el.getBoundingClientRect().top - readScrollerTop() + (scroller.scrollTop ?? 0)
      : hit.sec.lastTop;
    const estTop = Math.max(0, secTop + hit.sec.virt.offsetOf(hit.idx) - hit.anchor.relTop);
    setScrollTop(estTop);
    paintAndMeasure(false, measureAll);
    if (!useLayout) return;
    for (let pass = 0; pass < 2; pass += 1) {
      if (!sections.has(hit.sec.id)) break;
      const row = hit.sec.mounted.get(hit.anchor.key);
      if (!row) {
        const curIdx = hit.sec.virt.indexOfKey(hit.anchor.key);
        if (curIdx < 0) break;
        const curSecTop = hit.sec.el.getBoundingClientRect().top - readScrollerTop() + (scroller.scrollTop ?? 0);
        const retryTop = Math.max(0, curSecTop + hit.sec.virt.offsetOf(curIdx) - hit.anchor.relTop);
        const prev = scroller.scrollTop ?? 0;
        setScrollTop(retryTop);
        if (Math.abs((scroller.scrollTop ?? 0) - prev) < 0.5) break;
        paintAndMeasure(false, false);
        continue;
      }
      const drift = (row.el.getBoundingClientRect().top - readScrollerTop()) - hit.anchor.relTop;
      if (Math.abs(drift) <= 0.5) break;
      const prev = scroller.scrollTop ?? 0;
      setScrollTop(prev + drift);
      if (Math.abs((scroller.scrollTop ?? 0) - prev) < 0.5) break;
      paintAndMeasure(false, false);
    }
  };

  const preSizeSections = (): void => {
    for (const sec of sections.values()) {
      if (!sec.dirty) continue;
      if (sec.mounted.size === 0 || sec.winEnd <= sec.winStart) {
        setSpacer(sec, isTaskNodeHidden(sec.el, scroller) ? 0 : sec.virt.totalSize, 0);
      } else {
        const tot = sec.virt.totalSize;
        const mountedSpan = Math.max(0, sec.mounted.size * sec.estimateSize);
        const needTrail = Math.max(0, tot - sec.leadPx - mountedSpan);
        if (needTrail > sec.trailPx) setSpacer(sec, sec.leadPx, needTrail);
      }
    }
  };

  const handleViewportEvent = (forceRemeasure: boolean): void => {
    if (disposed || sig.aborted || syncing || sections.size === 0) return;
    if (checkHidden()) {
      paneHidden = true;
      if (forceRemeasure) needsMeasure = true;
      return;
    }
    const useLayout = canMeasureLayout();
    const cw = readClientWidth();
    const ch = readViewportHeight();
    const wasHidden = paneHidden;
    const widthChanged = useLayout && lastWidth > 0 && cw > 0 && Math.abs(cw - lastWidth) >= 1;
    const heightChanged = lastVp > 0 && Math.abs(ch - lastVp) >= 1;

    if (wasHidden || widthChanged || heightChanged || needsMeasure || forceRemeasure) {
      const needMeasureAll = widthChanged || heightChanged || needsMeasure || forceRemeasure;
      if (widthChanged) {
        gapCache.clear();
        for (const sec of sections.values()) resetSectionVirt(sec);
      }
      if (cw > 0) lastWidth = cw;
      lastVp = ch;
      paneHidden = false;
      needsMeasure = false;
      const curTop = scroller.scrollTop ?? 0;
      if (wasHidden && savedScrollTop > 0 && curTop === 0) {
        const hit = widthChanged ? pickAnchor(savedAnchors) : null;
        if (hit) {
          restoreToAnchor(hit, true);
        } else {
          setScrollTop(savedScrollTop);
          paintAndMeasure(false, needMeasureAll);
          if (Math.abs((scroller.scrollTop ?? 0) - savedScrollTop) > 0.5) {
            setScrollTop(savedScrollTop);
            paintAndMeasure(false, false);
          }
        }
      } else if (widthChanged && curTop > 0) {
        const hit = pickAnchor(savedAnchors);
        if (hit) restoreToAnchor(hit, true);
        else paintAndMeasure(false, true);
      } else if (needMeasureAll || Math.abs(curTop - lastSyncedScrollTop) >= 0.5) {
        paintAndMeasure(forceRemeasure && !wasHidden && !widthChanged, needMeasureAll);
      }
      recordFastScroll();
      if (wasHidden) onReveal?.();
      return;
    }

    const top = scroller.scrollTop ?? 0;
    if (expectedScrollTop !== null) {
      const exp = expectedScrollTop;
      expectedScrollTop = null;
      if (Math.abs(top - exp) < 1) return;
    }
    if (Math.abs(top - lastSyncedScrollTop) < 0.5) return;
    paintAndMeasure(true, false, true);
    recordFastScroll();
  };

  const stopProbe = (): void => {
    detachProbe?.();
    detachProbe = null;
    attachAc?.abort();
    attachAc = null;
  };

  const ensureProbe = (): void => {
    if (disposed || sig.aborted || !active || sections.size === 0) {
      stopProbe();
      return;
    }
    if (detachProbe) return;
    const ac = new AbortController();
    attachAc = ac;
    const pSig = AbortSignal.any([sig, ac.signal]);
    const probe = createVirtualizer({ count: 0, estimateSize: 1, signal: pSig });
    suppressAttachNotify = true;
    try {
      detachProbe = probe.attach(scroller, {
        axis: 'y',
        signal: pSig,
        onChange: () => {
          if (suppressAttachNotify) return;
          handleViewportEvent(false);
        },
      });
    } finally {
      suppressAttachNotify = false;
    }
  };

  const syncHasVirtualAttr = (): void => {
    if (sections.size > 0) {
      if (scroller.dataset['hasVirtual'] !== 'true') scroller.dataset['hasVirtual'] = 'true';
    } else if (scroller.dataset['hasVirtual'] !== undefined) {
      delete scroller.dataset['hasVirtual'];
    }
  };

  const clear = (): void => {
    for (const id of [...sections.keys()]) destroySection(id);
    seenInPass.clear();
    pendingRemeasure.clear();
    pinnedBySection.clear();
    savedAnchors = [];
    savedScrollTop = 0;
    lastSyncedScrollTop = -1;
    syncHasVirtualAttr();
    stopProbe();
  };

  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    clear();
    hostAc.abort();
  };

  sig.addEventListener('abort', dispose, { once: true });

  return {
    hasSections: () => sections.size > 0,
    isHidden: () => checkHidden(),
    beginPass() {
      if (disposed || sig.aborted) return;
      renderGen += 1;
      nextOrder = 0;
      seenInPass.clear();
      inPass = true;
    },
    mountSection<T>(spec: TasksVirtualSectionSpec<T>): HTMLElement {
      const gap = spec.gap ?? 'md';
      const overscan = spec.overscan ?? TASKS_VIRTUAL_OVERSCAN;
      const parentId = spec.parentSectionId ?? null;
      const parentKey = spec.parentItemKey ?? null;
      const parent = parentId ? sections.get(parentId) : undefined;
      const depth = parent ? parent.depth + 1 : 0;
      const count = spec.items.length;
      const keys = new Array<string>(count);
      for (let i = 0; i < count; i += 1) keys[i] = spec.keyFor(spec.items[i]!, i);
      const renderFn = spec.render as (item: unknown, index: number) => HTMLElement;

      let sec = sections.get(spec.id);
      if (!sec) {
        const el = doc.createElement('div');
        el.className = 'imp-tasks-vlist';
        el.dataset['vlist'] = spec.id;
        el.dataset['gap'] = gap;
        el.dataset['count'] = String(count);
        const lead = doc.createElement('div');
        lead.className = 'imp-tasks-vspacer';
        lead.dataset['part'] = 'spacer-before';
        lead.setAttribute('aria-hidden', 'true');
        const trail = doc.createElement('div');
        trail.className = 'imp-tasks-vspacer';
        trail.dataset['part'] = 'spacer-after';
        trail.setAttribute('aria-hidden', 'true');
        const ac = new AbortController();
        const pk = pinnedBySection.get(spec.id) ?? null;
        let holder: VirtualSectionState | null = null;
        const virt = makeVirt(
          () => holder?.keys ?? keys,
          count,
          spec.estimateSize,
          overscan,
          pk,
          AbortSignal.any([sig, ac.signal]),
        );
        sec = {
          id: spec.id,
          el,
          lead,
          trail,
          ac,
          virt,
          items: spec.items,
          keys,
          render: renderFn,
          estimateSize: spec.estimateSize,
          gap,
          overscan,
          parentSectionId: parentId,
          parentItemKey: parentKey,
          depth,
          order: nextOrder++,
          specGen: renderGen,
          dirty: true,
          winStart: -1,
          winEnd: -1,
          lastPinned: null,
          leadPx: 0,
          trailPx: 0,
          lastTop: 0,
          mounted: new Map(),
        };
        holder = sec;
        setSpacer(sec, virt.totalSize, 0);
        reconcileTaskElements(el, [lead, trail]);
        sections.set(spec.id, sec);
      } else {
        sec.items = spec.items;
        sec.keys = keys;
        sec.render = renderFn;
        sec.estimateSize = spec.estimateSize;
        sec.gap = gap;
        sec.overscan = overscan;
        sec.parentSectionId = parentId;
        sec.parentItemKey = parentKey;
        sec.depth = depth;
        sec.order = nextOrder++;
        sec.specGen = renderGen;
        sec.dirty = true;
        if (sec.el.dataset['gap'] !== gap) sec.el.dataset['gap'] = gap;
        const cntStr = String(count);
        if (sec.el.dataset['count'] !== cntStr) sec.el.dataset['count'] = cntStr;
        const curSec = sec;
        sec.virt.setItems({
          count,
          keyFor: (i) => curSec.keys[i] ?? String(i),
          estimateSize: spec.estimateSize,
        });
        if (sec.mounted.size === 0) setSpacer(sec, sec.virt.totalSize, 0);
      }
      if (inPass) seenInPass.add(spec.id);
      return sec.el;
    },
    commit(cOpts) {
      if (disposed || sig.aborted) {
        inPass = false;
        return;
      }
      for (const sec of [...sections.values()]) {
        if (!sec.parentSectionId && !seenInPass.has(sec.id)) destroySection(sec.id);
      }
      syncHasVirtualAttr();
      if (!cOpts.sameView) {
        savedScrollTop = 0;
        savedAnchors = [];
      }
      if (sections.size === 0) {
        inPass = false;
        savedAnchors = [];
        stopProbe();
        return;
      }
      ensureProbe();
      if (checkHidden()) {
        paneHidden = true;
        needsMeasure = true;
        const estTop = cOpts.sameView ? (cOpts.prevScroll > 0 ? cOpts.prevScroll : savedScrollTop) : 0;
        paintAndMeasure(false, false, false, estTop, true);
        inPass = false;
        return;
      }
      const useLayout = canMeasureLayout();
      const cw = readClientWidth();
      const ch = readViewportHeight();
      const widthChanged = useLayout && lastWidth > 0 && cw > 0 && Math.abs(cw - lastWidth) >= 1;
      if (widthChanged) {
        gapCache.clear();
        for (const sec of sections.values()) resetSectionVirt(sec);
      }
      if (cw > 0) lastWidth = cw;
      lastVp = ch;
      const wasHidden = paneHidden;
      const hadPendingMeasure = needsMeasure;
      paneHidden = false;
      needsMeasure = false;
      preSizeSections();

      const resumeHidden = cOpts.sameView && cOpts.prevScroll <= 0 && wasHidden && savedScrollTop > 0;
      const targetScroll = resumeHidden ? savedScrollTop : cOpts.prevScroll;
      const anchorList = resumeHidden ? savedAnchors : cOpts.anchors;
      const measureAll = widthChanged || hadPendingMeasure;
      const hit = cOpts.sameView && targetScroll > 0 ? pickAnchor(anchorList) : null;
      if (hit) {
        restoreToAnchor(hit, measureAll);
      } else {
        if (!cOpts.sameView) setScrollTop(0);
        else if (targetScroll > 0) setScrollTop(targetScroll);
        paintAndMeasure(false, measureAll);
        if (cOpts.sameView && targetScroll > 0 && Math.abs((scroller.scrollTop ?? 0) - targetScroll) > 0.5) {
          setScrollTop(targetScroll);
          paintAndMeasure(false, false);
        }
      }
      inPass = false;
      recordFastScroll();
    },
    captureAnchors(): readonly TasksVirtualAnchor[] {
      if (disposed || sections.size === 0 || !canMeasureLayout()) return [];
      const sr = scroller.getBoundingClientRect();
      const top = sr.top + (typeof scroller.clientTop === 'number' ? scroller.clientTop : 0);
      const bot = sr.bottom;
      const cands: Array<{ readonly anchor: TasksVirtualAnchor; readonly depth: number; readonly top: number }> = [];
      for (const sec of sections.values()) {
        if (sec.mounted.size === 0 || isTaskNodeHidden(sec.el, scroller)) continue;
        for (const [key, row] of sec.mounted) {
          if (row.isPinned) continue;
          const r = row.el.getBoundingClientRect();
          if (r.bottom > top + 1 && (bot <= top || r.top < bot)) {
            cands.push({ anchor: { sectionId: sec.id, key, relTop: r.top - top }, depth: sec.depth, top: r.top });
          }
        }
      }
      cands.sort((a, b) => {
        const an = a.anchor.relTop <= 24 ? 0 : 1;
        const bn = b.anchor.relTop <= 24 ? 0 : 1;
        return an - bn || b.depth - a.depth || a.top - b.top;
      });
      const first = cands[0];
      if (!first || first.anchor.relTop > 24) return [];
      return cands.slice(0, 4).map((c) => c.anchor);
    },
    sync(remeasureAll = false) {
      handleViewportEvent(remeasureAll);
    },
    remeasure() {
      if (disposed || sig.aborted || sections.size === 0) return;
      if (checkHidden()) {
        paneHidden = true;
        needsMeasure = true;
        return;
      }
      paintAndMeasure(true, true);
      recordFastScroll();
    },
    scrollToKey(sectionId: string, key: string, align: ScrollAlign = 'nearest'): HTMLElement | null {
      if (disposed || sig.aborted) return null;
      const sec = sections.get(sectionId);
      if (!sec || isTaskNodeHidden(sec.el, scroller)) return null;
      const idx = sec.virt.indexOfKey(key);
      if (idx < 0) return null;

      const hidden = checkHidden();
      const useLayout = !hidden && canMeasureLayout();
      if (useLayout) {
        for (const s of sections.values()) {
          if (s.winEnd <= s.winStart && s.leadPx + 0.5 < s.virt.totalSize && !isTaskNodeHidden(s.el, scroller)) {
            setSpacer(s, s.virt.totalSize, 0);
          }
        }
      } else if (sec.winEnd <= sec.winStart && sec.leadPx === 0 && sec.virt.totalSize > 0) {
        paintAndMeasure(false, false, false, hidden ? savedScrollTop : undefined, hidden);
      }
      const vp = hidden ? (lastVp > 0 ? lastVp : FALLBACK_VIEWPORT_PX) : readViewportHeight();
      const padBottom = useLayout ? readScrollPadBottom() : 0;
      const effVp = Math.max(1, vp - padBottom);
      const curTop = hidden ? savedScrollTop : (scroller.scrollTop ?? 0);
      const secTop = useLayout
        ? sec.el.getBoundingClientRect().top - readScrollerTop() + curTop
        : sec.lastTop;

      sec.virt.setViewport(Math.max(0, curTop - secTop), effVp);
      if (sec.virt.scrollToKey(key, { align }) === null) return null;

      const absStart = secTop + sec.virt.offsetOf(idx);
      const size = sec.virt.sizeOf(idx);
      const absEnd = absStart + size;
      let targetTop = curTop;
      if (align === 'start') targetTop = absStart;
      else if (align === 'end') targetTop = absEnd - effVp;
      else if (align === 'center') targetTop = absStart - (effVp - size) * 0.5;
      else if (absStart < curTop) targetTop = absStart;
      else if (absEnd > curTop + effVp) targetTop = size >= effVp ? absStart : absEnd - effVp;
      targetTop = Math.max(0, targetTop);

      if (hidden) {
        savedScrollTop = targetTop;
        savedAnchors = [{ sectionId, key, relTop: Math.max(0, absStart - targetTop) }];
        needsMeasure = true;
        paintAndMeasure(false, false, false, targetTop, true);
        return sec.mounted.get(key)?.el ?? null;
      }

      setScrollTop(targetTop);
      paintAndMeasure(false, false);
      if (useLayout) {
        for (let pass = 0; pass < 3; pass += 1) {
          const row = sec.mounted.get(key);
          const viewTop = readScrollerTop();
          const viewBot = viewTop + effVp;
          if (!row) {
            const nowTop = scroller.scrollTop ?? 0;
            const nowSecTop = sec.el.getBoundingClientRect().top - viewTop + nowTop;
            const retry = Math.max(0, nowSecTop + sec.virt.offsetOf(idx) - (align === 'center' ? effVp * 0.35 : 0));
            setScrollTop(retry);
            if (Math.abs((scroller.scrollTop ?? 0) - nowTop) < 0.5) break;
            paintAndMeasure(false, false);
            continue;
          }
          const er = row.el.getBoundingClientRect();
          let drift = 0;
          if (align === 'start') drift = er.top - viewTop;
          else if (align === 'end') drift = er.bottom - viewBot;
          else if (align === 'center') drift = er.top - (viewTop + (effVp - er.height) * 0.5);
          else if (er.top < viewTop) drift = er.top - viewTop;
          else if (er.bottom > viewBot) drift = er.height >= effVp ? er.top - viewTop : er.bottom - viewBot;
          if (Math.abs(drift) <= 1) break;
          const before = scroller.scrollTop ?? 0;
          setScrollTop(before + drift);
          if (Math.abs((scroller.scrollTop ?? 0) - before) < 0.5) break;
          paintAndMeasure(false, false);
        }
      }
      recordFastScroll();
      return sec.mounted.get(key)?.el ?? null;
    },
    getMounted(sectionId: string, key: string): HTMLElement | null {
      return sections.get(sectionId)?.mounted.get(key)?.el ?? null;
    },
    setPinned(sectionId: string | null, key: string | null) {
      const next = new Map<string, string>();
      let sid = sectionId;
      let k = key;
      while (sid && k) {
        next.set(sid, k);
        const sec = sections.get(sid);
        sid = sec?.parentSectionId ?? null;
        k = sec?.parentItemKey ?? null;
      }
      let changed = next.size !== pinnedBySection.size;
      if (!changed) {
        for (const [s, v] of next) {
          if (pinnedBySection.get(s) !== v) { changed = true; break; }
        }
      }
      if (!changed) return;
      pinnedBySection.clear();
      for (const [s, v] of next) pinnedBySection.set(s, v);
      for (const sec of sections.values()) {
        const pk = pinnedBySection.get(sec.id) ?? null;
        if (sec.virt.pinnedKey !== pk) sec.virt.setPinnedKey(pk);
      }
    },
    setActive(nextActive: boolean, syncNow = true) {
      if (disposed || sig.aborted || active === nextActive) return;
      if (!nextActive) {
        if (!checkHidden()) recordFastScroll();
        active = false;
        paneHidden = true;
        stopProbe();
        return;
      }
      active = true;
      ensureProbe();
      if (syncNow && sections.size > 0) handleViewportEvent(false);
    },
    noteScrollTop(top: number) {
      if (Number.isFinite(top) && top >= 0) savedScrollTop = top;
    },
    clear,
    dispose,
  };
}
