// Deep-linkable Agent Detail page (`/?view=agents&agent=<name>`) — pure Store projection +
// keyed in-place renderer composed from `@imp/*` primitives (zero I/O, zero scroll jump).

import { type AvatarStatus, defineAvatar, type ImpAvatar } from '@imp/components/avatar.js';
import { type BadgeTone, defineBadge, type ImpBadge } from '@imp/components/badge.js';
import { defineButton, type ImpButton } from '@imp/components/button.js';
import { type CalloutTone, defineCallout, type ImpCallout } from '@imp/components/callout.js';
import { defineIcon, type IconName } from '@imp/components/icon.js';
import { defineRow } from '@imp/components/row.js';
import { defineScroll, type ImpScroll } from '@imp/components/scroll.js';
import { attachStickySections } from '@imp/components/section.js';
import { defineStack, type ImpStack } from '@imp/components/stack.js';
import { defineStateCard, type ImpStateCard } from '@imp/components/state_card.js';
import { formatDate, formatRelativeTime } from '@imp/core/format.js';
import type { EdgeRecord, NodeRecord } from '@imp/core/state.js';
import { createDelayedLoader } from './channel_mute.js';

import {
  type AgentNavCaps,
  type AgentRowDetail,
  type ParsedSteps,
  buildAgentLiveRows,
  buildMessageDetail,
  buildReviewDetail,
  buildWorkDetail,
  createAgentRowList,
  indexSubtaskRollups,
  makeMessageTarget,
  makeWorkTarget,
  parseDetailTs as parseTimestamp,
  parseTaskSteps,
  readLiveActorContext,
  readNodeChannel,
  readTagValue,
  readWorkbenchNavCaps,
  watchWorkbenchNavCaps,
} from './agent_detail_rows.js';

import {
  type AgentActiveThread,
  type AgentLinkOptions,
  type AgentState,
  type ClassifiedAgent,
  type GraphMessage,
  type ProfileResolveContext,
  ROLE_POOL_KEY_PREFIX,
  type RolePoolLifecycle,
  type RolePoolSnapshot,
  type RolePoolsSnapshot,
  bindButtonRole,
  cleanPreviewText,
  compactWorkspacePath,
  normalizePrincipal,
  resolveAgentActiveThread,
  resolveWorkAssignee,
  setMentionText,
  shortMessageId,
  stripAgentPrincipal,
} from './graph.js';
import {
  matchDispatchedTask,
  parseEphemeralAgentHint,
  parsePoolDetailKey,
  projectRolePoolDetail,
} from './role_pool.js';
import { makeIconEl } from './message_body.js';
import {
  NO_BLOCKER_REASON,
  type TaskBlockerInfo,
  blockerBadgeTone,
  cleanStr as asStr,
  formatReviewVerdict as formatVerdict,
  indexUnresolvedDeps,
  isRec as isObj,
  resolveNodeBlocker,
  stripNodeRef as stripNodePrefix,
} from './task_blocker.js';

export { cleanPreviewText, compactWorkspacePath, parsePoolDetailKey };
export type { AgentNavCaps, AgentRowDetail };

/** Human-readable status badge label shown in the Agent Detail header. */
export type AgentDetailStatusLabel = 'Working' | 'Needs attention' | 'Idle' | 'Offline';
/** Normalized kanban task status recognized by the Agent Detail projection. */
export type AgentTaskStatus = 'in_progress' | 'blocked' | 'in_review' | 'approved' | 'todo' | 'done';

/** Canonical navigation destination (task, chat thread/message/channel, or agent/human profile). */
export interface AgentNavTarget {
  readonly taskId?: string;
  readonly threadId?: string;
  readonly focusId?: string;
  readonly channel?: string;
  readonly agentId?: string;
  readonly humanId?: string;
}

/** Active owned task/goal, pending review assignment, or live-work row in Working on. */
export interface AgentWorkItem {
  readonly key: string;
  readonly kind: 'task' | 'pending-review' | 'live-work' | 'goal';
  readonly taskId: string | null;
  readonly title: string;
  readonly subtitle: string;
  readonly status: string;
  readonly badgeLabel: string;
  readonly badgeTone: BadgeTone;
  readonly icon: IconName;
  readonly updatedAt: number;
  readonly target: AgentNavTarget | null;
  readonly detail?: AgentRowDetail;
}

/** Live progress, authored message, review verdict, or completed task row in Recent activity. */
export interface AgentActivityItem {
  readonly key: string;
  readonly kind: 'live' | 'message' | 'review' | 'completed-task';
  readonly title: string;
  readonly subtitle: string;
  readonly badgeLabel: string;
  readonly badgeTone: BadgeTone;
  readonly badgeDot: boolean;
  readonly icon: IconName;
  readonly timestampMs: number | null;
  readonly target: AgentNavTarget | null;
  readonly detail?: AgentRowDetail;
}

/** Projected view model consumed by the Agent Detail renderer. */
export interface AgentDetailModel {
  readonly kind: 'loading' | 'offline' | 'not-found' | 'ready';
  readonly key: string;
  readonly id: string;
  readonly state: AgentState;
  readonly statusLabel: AgentDetailStatusLabel;
  readonly statusText?: string;
  readonly statusTone: BadgeTone;
  readonly avatarStatus: AvatarStatus;
  readonly avatar: string;
  readonly retired: boolean;
  readonly historicalOnly: boolean;
  readonly isHuman?: boolean;
  readonly isSelf?: boolean;
  readonly isPool?: boolean;
  readonly poolLifecycle?: RolePoolLifecycle;
  readonly poolCommand?: string;
  readonly poolWritable?: boolean;
  readonly poolModelEditable?: boolean;
  readonly poolReadonlyReason?: string;
  readonly forkOf?: string;
  readonly role: string;
  readonly model: string;
  readonly host: string;
  readonly workspace: string;
  readonly cwd: string;
  readonly cwdCompact: string;
  readonly activeThread?: AgentActiveThread;
  readonly lastSeenMs: number | null;
  readonly attentionText: string;
  readonly attentionTone: CalloutTone;
  readonly workingOn: readonly AgentWorkItem[];
  readonly workingEmptyText: string;
  readonly activity: readonly AgentActivityItem[];
  readonly bodyLoading?: boolean;
}

/** Store snapshot and sync flags passed into `projectAgentDetail`. */
export interface ProjectAgentDetailInput {
  readonly requested: string;
  readonly agents: readonly ClassifiedAgent[];
  readonly actorNodes: readonly NodeRecord[];
  readonly taskAndReviewNodes: readonly NodeRecord[];
  readonly messagesById: ReadonlyMap<string, GraphMessage>;
  readonly edges: readonly EdgeRecord[];
  readonly loading: boolean;
  readonly offline: boolean;
  readonly maxActivity?: number;
  readonly selfId?: string;
  readonly rolePools?: RolePoolsSnapshot | null;
  readonly actorsComplete?: boolean;
  readonly knownActorIds?: ReadonlySet<string>;
  readonly lookupNode?: (id: string) => NodeRecord | undefined;
}

/** Host navigation and action callbacks wired by `swarm.agents`. */
export interface AgentDetailCallbacks {
  readonly onBack: () => void;
  readonly onMessage: (agentId: string) => void;
  readonly onOpenModel: (model: string) => void;
  readonly onOpenTarget: (target: AgentNavTarget) => void;
  readonly onOpenAgent?: (agentId: string) => void;
  readonly onOpenHuman?: (handle: string) => void;
  readonly getProfileContext?: () => ProfileResolveContext | undefined;
  readonly getNavCaps?: () => AgentNavCaps;
  readonly onChangeModel?: (agentId: string) => void;
  readonly onEdit?: (agentId: string) => void;
  readonly onDelete?: (agentId: string) => void;
  readonly onOpenSettings?: () => void;
}

/** Handle for the persistent, keyed in-place Agent Detail DOM view. */
export interface AgentDetailView {
  readonly element: ImpScroll;
  update(model: AgentDetailModel, nowMs: number, offline?: boolean): void;
  focusHeading(): void;
  reset(): void;
}

const DEFAULT_MAX_ACTIVITY = 20;
const REVIEW_DEDUP_WINDOW_MS = 60_000;
const REVIEW_AUDIT_RE = /^\[task\]\s+(\S+)\s+review:\s+(\S+)\s+by\s+/i;

const ACTIVE_STATUS_RANK: Readonly<Record<string, number>> = {
  in_progress: 0,
  active: 0,
  waiting_on_human: 1,
  blocked: 1,
  in_review: 2,
  approved: 3,
  todo: 4,
};

const TASK_STATUS_META: Readonly<Record<string, { readonly label: string; readonly tone: BadgeTone }>> = {
  in_progress: { label: 'In progress', tone: 'ok' },
  active: { label: 'Goal', tone: 'accent' },
  waiting_on_human: { label: 'Needs input', tone: 'warn' },
  blocked: { label: 'Blocked', tone: 'warn' },
  in_review: { label: 'In review', tone: 'info' },
  approved: { label: 'Approved', tone: 'accent' },
  todo: { label: 'To do', tone: 'neutral' },
  done: { label: 'Done', tone: 'ok' },
};

const AVATAR_STATUS: Readonly<Record<AgentState, AvatarStatus>> = {
  error: 'busy', throttled: 'busy', blocked: 'busy', stale: 'idle',
  working: 'online', idle: 'idle', offline: 'offline',
};

const asBool = (v: unknown): boolean => v === true;

/** Strips leading `@` and `agent:` prefix while preserving display casing. */
export const stripAgentId = stripAgentPrincipal;

/**
 * Normalizes `worker1`, `agent:worker1`, and `@worker1` into a canonical lowercase
 * agent matching key. Returns `''` for empty, `human:*`, `system:*`, or `store:*` principals.
 */
export function normalizeAgentKey(raw: string): string {
  const trimmed = raw.trim().replace(/^@+/, '').trim();
  if (!trimmed) return '';
  if (/^(?:human|system|store):/i.test(trimmed)) return '';
  if (/^agent:/i.test(trimmed)) {
    const rest = trimmed.slice(6).trim().replace(/^@+/, '');
    return rest ? rest.toLowerCase() : '';
  }
  const norm = normalizePrincipal(trimmed);
  if (norm.kind !== 'agent') return '';
  const id = norm.id.trim().replace(/^@+/, '');
  return id ? id.toLowerCase() : '';
}

function resolveStatusBadge(state: AgentState): { readonly label: AgentDetailStatusLabel; readonly tone: BadgeTone } {
  switch (state) {
    case 'working': return { label: 'Working', tone: 'ok' };
    case 'error':
    case 'throttled': return { label: 'Needs attention', tone: 'danger' };
    case 'blocked':
    case 'stale': return { label: 'Needs attention', tone: 'warn' };
    case 'idle': return { label: 'Idle', tone: 'neutral' };
    case 'offline':
    default: return { label: 'Offline', tone: 'neutral' };
  }
}

function formatAttentionText(agent: ClassifiedAgent | null, lastTurnError: string): {
  readonly text: string;
  readonly tone: CalloutTone;
} {
  if (agent?.attention) {
    const tone: CalloutTone = agent.state === 'error' || agent.state === 'throttled' ? 'danger' : 'warning';
    const reason = agent.attentionReason || lastTurnError;
    if (!reason) return { text: agent.stateLabel, tone };
    const lower = reason.toLowerCase();
    const prefix = agent.stateLabel.toLowerCase();
    return { text: lower.startsWith(prefix) ? reason : `${agent.stateLabel} · ${reason}`, tone };
  }
  if (lastTurnError) {
    return { text: `Last turn error · ${lastTurnError}`, tone: 'danger' };
  }
  return { text: '', tone: 'warning' };
}

interface ActorExtras {
  readonly id: string;
  readonly role: string;
  readonly model: string;
  readonly host: string;
  readonly avatar: string;
  readonly workspace: string;
  readonly cwd: string;
  readonly activeTurn: boolean;
  readonly activeTool: string;
  readonly activeForm: string;
  readonly workingOn: string;
  readonly lastTurnMs: number | null;
  readonly lastSeenMs: number | null;
  readonly lastTurnError: string;
  readonly retired: boolean;
  readonly forkOf: string;
  readonly activeThreadId: string;
  readonly activeMessageId: string;
}

function readActorExtras(node: NodeRecord | null): ActorExtras | null {
  if (!node) return null;
  const b = node.body;
  const meta = isObj(b['meta']) ? b['meta'] : null;
  const spec = isObj(b['spec']) ? b['spec'] : null;
  const pick = (k: string): unknown => b[k] ?? meta?.[k] ?? spec?.[k];

  const rawWs = pick('workspace_id') ?? pick('workspaceId') ?? pick('workspace');
  const workspace = typeof rawWs === 'string'
    ? rawWs.trim()
    : (isObj(rawWs) ? asStr(rawWs['id'] ?? rawWs['name']) : '');
  const cwd = asStr(pick('cwd') ?? pick('workdir') ?? pick('working_dir'));
  const rawErr = pick('last_turn_error') ?? pick('lastTurnError');
  const lastTurnError = cleanPreviewText(
    typeof rawErr === 'string' ? rawErr : (isObj(rawErr) ? asStr(rawErr['error'] ?? rawErr['message']) : ''),
    160,
  );
  const tag = (p: string): string => node.tags.find((t) => t.startsWith(p))?.slice(p.length) ?? '';
  const retired = node.tags.includes('retired')
    || asBool(pick('retired'))
    || asStr(pick('lifecycle')).toLowerCase() === 'retired'
    || asStr(pick('status')).toLowerCase() === 'retired';
  const lastTurnMs = parseTimestamp(pick('last_turn_ms') ?? pick('lastTurnMs') ?? pick('last_event_at') ?? pick('lastEventAt'));
  const hbMs = parseTimestamp(pick('heartbeat_ms') ?? pick('heartbeatMs'));
  const updMs = node.updated_at > 0 ? node.updated_at : null;
  return {
    id: stripAgentId(node.id || asStr(b['name'])),
    role: asStr(b['role'] ?? spec?.['role']) || tag('role:') || asStr(meta?.['role']),
    model: asStr(b['model'] ?? spec?.['model'] ?? meta?.['model']),
    host: asStr(pick('host')) || tag('host:'),
    avatar: asStr(pick('avatar')),
    workspace,
    cwd,
    activeTurn: asBool(pick('active_turn') ?? pick('activeTurn')),
    activeTool: cleanPreviewText(
      asStr(pick('active_tool') ?? pick('activeTool') ?? pick('current_tool') ?? pick('currentTool') ?? pick('last_tool')),
      64,
    ),
    activeForm: cleanPreviewText(asStr(pick('active_form') ?? pick('activeForm')), 140),
    workingOn: cleanPreviewText(asStr(pick('working_on') ?? pick('workingOn')), 120),
    lastTurnMs,
    lastSeenMs: hbMs ?? lastTurnMs ?? updMs,
    lastTurnError,
    retired,
    forkOf: stripAgentId(asStr(pick('fork_of') ?? pick('forkOf')) || tag('fork_of:')),
    activeThreadId: stripNodePrefix(asStr(pick('thread_id') ?? pick('threadId') ?? pick('active_thread') ?? pick('fork_origin_thread'))),
    activeMessageId: stripNodePrefix(asStr(pick('message_id') ?? pick('messageId') ?? pick('active_message'))),
  };
}

function normalizeTaskStatus(node: NodeRecord, isGoal: boolean): string {
  const raw = (asStr(node.body['status']) || readTagValue(node.tags, 'status:') || (isGoal ? 'active' : 'todo')).toLowerCase();
  if (raw === 'completed' || raw === 'closed' || (isGoal && raw === 'shipped')) return 'done';
  if (raw === 'needs_decision') return 'blocked';
  return raw;
}

const isTaskNode = (n: NodeRecord): boolean => !n.deleted && n.tags.includes('task') && !n.tags.includes('message');
const isGoalNode = (n: NodeRecord): boolean =>
  !n.deleted && !n.tags.includes('task') && n.tags.includes('goal')
  && !n.tags.includes('message') && !n.tags.includes('superseded') && !asStr(n.body['superseded_by']);
const isReviewNode = (n: NodeRecord): boolean =>
  !n.deleted && n.tags.includes('review') && !n.tags.includes('message') && !n.tags.includes('task');

function isAgentActorNode(node: NodeRecord): boolean {
  return !node.deleted
    && (node.id.startsWith('agent:') || node.tags.includes('agent'))
    && (node.tags.includes('actor') || node.tags.includes('agent'))
    && !node.tags.includes('human')
    && !node.tags.includes('message');
}

interface ParsedTask {
  readonly node: NodeRecord;
  readonly id: string;
  readonly isGoal: boolean;
  readonly title: string;
  readonly status: string;
  readonly hasOwner: boolean;
  readonly ownerKey: string;
  readonly ownerLabel: string;
  readonly reviewers: Set<string>;
  readonly activeForm: string;
  readonly steps: ParsedSteps;
  readonly blocker: TaskBlockerInfo | null;
  readonly summary: string;
  readonly threadId: string;
  readonly originMsg: string;
  readonly channel: string;
  readonly updatedAt: number;
}

const POOL_DETAIL_HELPERS = {
  cleanPreview: cleanPreviewText,
  statusBadge: resolveStatusBadge,
  avatarStatus: AVATAR_STATUS,
};

/** Projects a single agent's header, active work, pending reviews, and recent activity from Store records. */
export function projectAgentDetail(input: ProjectAgentDetailInput): AgentDetailModel {
  const displayFallback = stripAgentId(input.requested) || input.requested.trim();
  const key = normalizeAgentKey(input.requested);
  const maxActivity = Math.max(1, input.maxActivity ?? DEFAULT_MAX_ACTIVITY);

  const emptyBase = (kind: 'loading' | 'offline' | 'not-found'): AgentDetailModel => ({
    kind,
    key: key || displayFallback.toLowerCase(),
    id: displayFallback,
    state: 'offline',
    statusLabel: 'Offline',
    statusTone: 'neutral',
    avatarStatus: 'offline',
    avatar: '',
    retired: false,
    historicalOnly: false,
    role: '',
    model: '',
    host: '',
    workspace: '',
    cwd: '',
    cwdCompact: '',
    lastSeenMs: null,
    attentionText: '',
    attentionTone: 'warning',
    workingOn: [],
    workingEmptyText: 'No active tasks or pending reviews.',
    activity: [],
  });

  const findPool = (role: string): RolePoolSnapshot | null => {
    const snap = input.rolePools;
    if (!snap || !snap.enabled) return null;
    return snap.pools.find((p) => p.role.trim().toLowerCase() === role) ?? null;
  };
  const explicitPoolRole = parsePoolDetailKey(input.requested);
  if (explicitPoolRole) {
    const pool = findPool(explicitPoolRole);
    if (pool && input.rolePools) {
      return projectRolePoolDetail(pool, input.rolePools, input.agents, input.actorsComplete !== false, input.knownActorIds, POOL_DETAIL_HELPERS);
    }
    if (input.offline) return emptyBase('offline');
    return emptyBase(input.loading ? 'loading' : 'not-found');
  }

  if (!key) return emptyBase('not-found');

  const liveAgent = input.agents.find((a) => normalizeAgentKey(a.id) === key || normalizeAgentKey(a.nodeId) === key) ?? null;
  const rawActor = input.actorNodes.find((n) => isAgentActorNode(n) && normalizeAgentKey(n.id) === key) ?? null;
  if (!liveAgent && !rawActor) {
    const pool = findPool(key);
    if (pool && input.rolePools) {
      return projectRolePoolDetail(pool, input.rolePools, input.agents, input.actorsComplete !== false, input.knownActorIds, POOL_DETAIL_HELPERS);
    }
  }
  const extras = readActorExtras(rawActor);

  // Index edges relevant to this agent (assigned_to, working_on, review_by, approves).
  const edgeOwnedTasks = new Set<string>();
  const edgeReviewTasks = new Set<string>();
  const edgeApprovedTasks = new Set<string>();
  for (const e of input.edges) {
    const srcAgent = normalizeAgentKey(e.src);
    const dstAgent = normalizeAgentKey(e.dst);
    const srcNode = stripNodePrefix(e.src);
    const dstNode = stripNodePrefix(e.dst);
    if (e.kind === 'working_on' && srcAgent === key) {
      edgeOwnedTasks.add(dstNode);
    } else if (e.kind === 'assigned_to') {
      if (dstAgent === key) edgeOwnedTasks.add(srcNode);
      else if (srcAgent === key) edgeOwnedTasks.add(dstNode);
    } else if (e.kind === 'review_by') {
      if (srcAgent === key) edgeReviewTasks.add(dstNode);
      else if (dstAgent === key) edgeReviewTasks.add(srcNode);
    } else if (e.kind === 'approves' && srcAgent === key) {
      edgeApprovedTasks.add(dstNode);
    }
  }

  // Parse all task/goal nodes once (also maps task_id -> title/thread_id for review & live rows).
  const workingOnRef = liveAgent?.workingOn || extras?.workingOn || '';
  const liveCtx = readLiveActorContext(rawActor, workingOnRef);
  const lookedUp = liveCtx.scopeTaskId ? input.lookupNode?.(liveCtx.scopeTaskId) : undefined;
  const workInput = lookedUp && !lookedUp.deleted && (isTaskNode(lookedUp) || isGoalNode(lookedUp))
    ? [...input.taskAndReviewNodes, lookedUp]
    : input.taskAndReviewNodes;
  const tasksById = new Map<string, ParsedTask>();
  const depsById = indexUnresolvedDeps(workInput, input.edges);
  const rollupsById = indexSubtaskRollups(workInput, input.edges);
  const dispOwned = new Set<string>();
  const reviewNodes: NodeRecord[] = [];
  for (const node of workInput) {
    const isTask = isTaskNode(node);
    const isGoal = !isTask && isGoalNode(node);
    if (isTask || isGoal) {
      if (tasksById.has(node.id)) continue;
      const b = node.body;
      const status = normalizeTaskStatus(node, isGoal);
      const rawOwner = asStr(b['owner']);
      const displayOwner = resolveWorkAssignee(b, status, { preferReviewer: false });
      const reviewers = new Set<string>();
      if (Array.isArray(b['reviewers'])) {
        for (const r of b['reviewers']) {
          const rk = typeof r === 'string' ? normalizeAgentKey(r) : '';
          if (rk) reviewers.add(rk);
        }
      }
      const disp = matchDispatchedTask(b, key, normalizeAgentKey);
      if (disp === 'worker') dispOwned.add(node.id);
      if (disp === 'reviewer' || edgeReviewTasks.has(node.id)) reviewers.add(key);
      const threadId = stripNodePrefix(b['thread_id'] || b['threadId'] || b['origin_thread_id'] || b['originThreadId']);
      const updatedAt = parseTimestamp(b['updated_at_ms'] ?? b['active_form_at_ms'] ?? b['updated_at']) ?? node.updated_at;
      tasksById.set(node.id, {
        node,
        id: node.id,
        isGoal,
        title: cleanPreviewText(asStr(b['title'] ?? b['summary']) || node.id, 140),
        status,
        hasOwner: Boolean(rawOwner),
        ownerKey: normalizeAgentKey(rawOwner),
        ownerLabel: displayOwner
          ? (normalizeAgentKey(displayOwner) ? stripAgentId(displayOwner) : normalizePrincipal(displayOwner, input.selfId).id)
          : '',
        reviewers,
        activeForm: cleanPreviewText(asStr(b['active_form'] ?? b['activeForm']), 140),
        steps: parseTaskSteps(b['steps']),
        blocker: resolveNodeBlocker(node, depsById.get(node.id), status),
        summary: cleanPreviewText(asStr(b['summary']), 140),
        threadId,
        originMsg: stripNodePrefix(b['origin_message_id'] ?? b['originMessageId']),
        channel: readNodeChannel(node),
        updatedAt,
      });
    } else if (isReviewNode(node)) {
      reviewNodes.push(node);
    }
  }

  const taskTarget = (t: ParsedTask): AgentNavTarget | null =>
    makeWorkTarget(t.id, t.threadId, t.channel, t.threadId ? '' : t.originMsg);
  const taskDetail = (t: ParsedTask, subtitle: string): AgentRowDetail | undefined => {
    const deps = depsById.get(t.id);
    return buildWorkDetail({
      node: t.node, status: t.status, title: t.title, subtitle, blocker: t.blocker,
      ...(deps ? { deps } : {}), steps: t.steps, rollup: rollupsById.get(t.id) ?? null,
      viewerKey: key, ...(input.selfId ? { selfId: input.selfId } : {}), updatedAt: t.updatedAt,
    });
  };

  const ownedActive: AgentWorkItem[] = [];
  const pendingReviews: AgentWorkItem[] = [];
  const completedTasks: ParsedTask[] = [];
  let hasTaskHistory = false;

  for (const t of tasksById.values()) {
    // Task `node.owner` is the creator; `body.owner`, dispatched worker, or assigned_to/working_on edge denotes assignee.
    const isReviewer = t.reviewers.has(key);
    const isOwner = t.ownerKey === key
      || (!t.ownerKey && edgeOwnedTasks.has(t.id))
      || dispOwned.has(t.id)
      || (!t.hasOwner && !isReviewer && Boolean(liveCtx.scopeTaskId) && t.id === liveCtx.scopeTaskId);
    const isActive = t.isGoal
      ? (t.status === 'active' || t.status === 'waiting_on_human')
      : (t.status !== 'active' && t.status !== 'waiting_on_human' && Object.prototype.hasOwnProperty.call(ACTIVE_STATUS_RANK, t.status));
    if (isOwner) {
      hasTaskHistory = true;
      if (t.status === 'done') {
        completedTasks.push(t);
      } else if (isActive) {
        const sm = TASK_STATUS_META[t.status] ?? { label: t.status, tone: 'neutral' as const };
        const blk = t.blocker;
        const blkLine = blk ? cleanPreviewText(blk.summary, 140) : '';
        const isBlk = t.status === 'blocked' || t.status === 'waiting_on_human';
        const rollup = rollupsById.get(t.id);
        const detailLine = t.status === 'blocked'
          ? (blkLine || NO_BLOCKER_REASON)
          : (blkLine || t.activeForm || t.steps.current || (t.isGoal ? rollup?.summary : '') || t.summary);
        const subtitle = [t.isGoal ? t.id : '', detailLine, t.steps.progress].filter(Boolean).join(' · ');
        const detail = taskDetail(t, subtitle);
        ownedActive.push({
          key: `${t.isGoal ? 'goal' : 'task'}:${t.id}`,
          kind: t.isGoal ? 'goal' : 'task',
          taskId: t.id,
          title: t.title,
          subtitle,
          status: t.status,
          badgeLabel: t.status === 'blocked' && blk ? blk.label : sm.label,
          badgeTone: t.status === 'blocked' && blk ? blockerBadgeTone(blk.category, sm.tone) : sm.tone,
          icon: isBlk ? 'alert-triangle' : (t.isGoal ? 'target' : 'check-circle'),
          updatedAt: t.updatedAt,
          target: taskTarget(t),
          ...(detail ? { detail } : {}),
        });
      }
    } else if (isReviewer) {
      hasTaskHistory = true;
      if (t.status === 'in_review' && !edgeApprovedTasks.has(t.id)) {
        const subtitle = [
          t.ownerLabel ? `from @${t.ownerLabel}` : '',
          t.activeForm || t.summary,
        ].filter(Boolean).join(' · ');
        const detail = taskDetail(t, subtitle);
        pendingReviews.push({
          key: `review-req:${t.id}`,
          kind: 'pending-review',
          taskId: t.id,
          title: t.title,
          subtitle,
          status: 'in_review',
          badgeLabel: 'Review',
          badgeTone: 'warn',
          icon: 'eye',
          updatedAt: t.updatedAt,
          target: taskTarget(t),
          ...(detail ? { detail } : {}),
        });
      }
    }
  }

  ownedActive.sort((a, b) =>
    ((ACTIVE_STATUS_RANK[a.status] ?? 9) - (ACTIVE_STATUS_RANK[b.status] ?? 9))
    || (b.updatedAt - a.updatedAt)
    || a.key.localeCompare(b.key));
  pendingReviews.sort((a, b) => (b.updatedAt - a.updatedAt) || a.key.localeCompare(b.key));

  // Recent activity: review nodes, authored messages (deduping duplicate review audit posts), completed tasks.
  const history: AgentActivityItem[] = [];
  const reviewStamps = new Map<string, number[]>();
  const seenReviews = new Set<string>();
  for (const node of reviewNodes) {
    if (seenReviews.has(node.id)) continue;
    const b = node.body;
    const reviewerKey = normalizeAgentKey(asStr(b['reviewer'] ?? b['author']) || node.owner);
    if (reviewerKey !== key) continue;
    seenReviews.add(node.id);
    const taskId = stripNodePrefix(asStr(b['task_id'] ?? b['taskId']));
    const rawVerdict = asStr(b['verdict']) || (node.tags.find((t) => t.startsWith('verdict:'))?.slice(8) ?? '');
    const verdict = formatVerdict(rawVerdict);
    const ts = parseTimestamp(b['created_ms'] ?? b['created_at']) ?? node.updated_at;
    if (taskId && rawVerdict) {
      const dk = `${taskId}\0${rawVerdict.toLowerCase()}`;
      const arr = reviewStamps.get(dk) ?? [];
      arr.push(ts);
      reviewStamps.set(dk, arr);
    }
    const task = taskId ? tasksById.get(taskId) : undefined;
    const rawComment = asStr(b['comment'] ?? b['body']);
    const threadId = stripNodePrefix(b['thread_id'] ?? b['threadId']) || task?.threadId || '';
    const ch = readNodeChannel(node) || task?.channel || '';
    const tsMs = ts > 0 ? ts : null;
    const detail = buildReviewDetail({
      verdictLabel: verdict.label, comment: rawComment, defectClass: asStr(b['defect_class']),
      taskId, ...(task ? { taskTitle: task.title } : {}), threadId, channel: ch, timestampMs: tsMs,
    });
    history.push({
      key: `rev:${node.id}`,
      kind: 'review',
      title: `${verdict.verb} ${task?.title || taskId || 'task'}`,
      subtitle: cleanPreviewText(rawComment, 120),
      badgeLabel: verdict.label,
      badgeTone: verdict.tone,
      badgeDot: false,
      icon: verdict.tone === 'ok' ? 'check-circle' : 'eye',
      timestampMs: tsMs,
      target: makeWorkTarget(taskId, threadId, ch),
      ...(detail ? { detail } : {}),
    });
  }

  let streamingMsg: GraphMessage | null = null;
  let hasAudit = false;
  for (const msg of input.messagesById.values()) {
    if (msg.authorKind !== 'agent' || normalizeAgentKey(msg.author) !== key) continue;
    if (msg.status === 'streaming') {
      if (!streamingMsg || msg.updatedAt >= streamingMsg.updatedAt) streamingMsg = msg;
      continue;
    }
    const auditMatch = REVIEW_AUDIT_RE.exec(msg.body.trim());
    if (auditMatch) {
      const tid = auditMatch[1]!;
      const rawV = auditMatch[2]!.toLowerCase();
      const stamps = reviewStamps.get(`${tid}\0${rawV}`);
      if (stamps && stamps.some((s) => Math.abs(s - msg.createdAt) <= REVIEW_DEDUP_WINDOW_MS)) {
        continue;
      }
      const verdict = formatVerdict(rawV);
      const task = tasksById.get(tid);
      const tsMs = msg.createdAt > 0 ? msg.createdAt : null;
      const detail = buildReviewDetail({
        verdictLabel: verdict.label, comment: msg.body, taskId: tid,
        ...(task ? { taskTitle: task.title } : {}),
        threadId: msg.rootId || (msg.replyCount > 0 ? msg.id : ''),
        focusId: msg.id, channel: asStr(msg.channel) || readTagValue(msg.tags, 'channel:'), timestampMs: tsMs,
      });
      history.push({
        key: `msg:${msg.id}`,
        kind: 'review',
        title: `${verdict.verb} ${task?.title || tid}`,
        subtitle: cleanPreviewText(msg.body, 120),
        badgeLabel: verdict.label,
        badgeTone: verdict.tone,
        badgeDot: false,
        icon: verdict.tone === 'ok' ? 'check-circle' : 'eye',
        timestampMs: tsMs,
        target: makeMessageTarget(msg),
        ...(detail ? { detail } : {}),
      });
      continue;
    }
    if (msg.isAudit) { hasAudit = true; continue; }
    const preview = cleanPreviewText(msg.body, 140) || (msg.attachments.length > 0 ? 'Shared attachment' : 'Message');
    const threadNote = msg.rootId ? `Reply in #${shortMessageId(msg.rootId)}` : '';
    const msgDetail = buildMessageDetail(msg, preview, input.messagesById);
    history.push({
      key: `msg:${msg.id}`,
      kind: 'message',
      title: preview,
      subtitle: threadNote,
      badgeLabel: '',
      badgeTone: 'neutral',
      badgeDot: false,
      icon: 'message-circle',
      timestampMs: msg.createdAt > 0 ? msg.createdAt : null,
      target: makeMessageTarget(msg),
      ...(msgDetail ? { detail: msgDetail } : {}),
    });
  }

  for (const t of completedTasks) {
    const detail = taskDetail(t, t.summary);
    history.push({
      key: `done:${t.id}`,
      kind: 'completed-task',
      title: t.title,
      subtitle: t.summary,
      badgeLabel: 'Done',
      badgeTone: 'ok',
      badgeDot: false,
      icon: 'check-circle',
      timestampMs: t.updatedAt > 0 ? t.updatedAt : null,
      target: taskTarget(t),
      ...(detail ? { detail } : {}),
    });
  }

  history.sort((a, b) => ((b.timestampMs ?? 0) - (a.timestampMs ?? 0)) || a.key.localeCompare(b.key));

  const ephem = parseEphemeralAgentHint(displayFallback);
  const hasHistory = hasTaskHistory || hasAudit || history.length > 0 || streamingMsg !== null;
  if (!liveAgent && !rawActor && !hasHistory) {
    if (input.offline) return emptyBase('offline');
    if (input.loading) return emptyBase('loading');
    if (!ephem) return emptyBase('not-found');
  }

  const state: AgentState = liveAgent?.state ?? 'offline';
  const badge = resolveStatusBadge(state);
  const retired = !liveAgent && Boolean(extras?.retired || rawActor || (!hasHistory && ephem));
  const historicalOnly = !liveAgent && !rawActor;
  const id = liveAgent?.id || extras?.id || displayFallback;
  const scopeTask = liveCtx.scopeTaskId ? tasksById.get(liveCtx.scopeTaskId) : undefined;
  const activeThread = resolveAgentActiveThread(
    state, workingOnRef, rawActor, input.messagesById, input.lookupNode,
  );
  const workingOn: AgentWorkItem[] = [...ownedActive, ...pendingReviews];
  const { liveActivity, liveWork } = buildAgentLiveRows({
    state,
    activeTurn: Boolean(extras?.activeTurn),
    activeTool: extras?.activeTool || '',
    activeForm: liveAgent?.activeForm || extras?.activeForm || '',
    workingOnRef,
    activeThreadId: extras?.activeThreadId || '',
    activeMessageId: extras?.activeMessageId || '',
    lastThreadId: liveAgent?.activeThreadId || '',
    lastMessageId: liveAgent?.activeMessageId || '',
    activeThread,
    streamingMsg,
    ...(scopeTask ? { scopeTask } : {}),
    lastTurnMs: extras?.lastTurnMs ?? null,
    lastActiveMs: liveAgent?.lastActiveMs ?? null,
    hasWork: workingOn.length > 0,
    ctx: liveCtx,
  });
  const activity: AgentActivityItem[] = liveActivity ? [liveActivity] : [];
  for (const item of history.slice(0, maxActivity)) activity.push(item);
  if (liveWork) workingOn.push(liveWork);

  const latestHistoryMs = history[0]?.timestampMs ?? null;
  const lastSeenMs = liveAgent?.lastActiveMs ?? extras?.lastSeenMs ?? latestHistoryMs;
  const cwd = extras?.cwd ?? '';
  const attn = formatAttentionText(liveAgent, extras?.lastTurnError ?? '');
  const forkOf = liveAgent?.forkOf || extras?.forkOf || ephem?.forkOf || '';
  const workingEmptyText = state === 'idle'
    ? 'Idle — no active tasks or pending reviews.'
    : (historicalOnly && ephem?.taskId
      ? `Retired ephemeral ${ephem.role} for ${ephem.taskId}.`
      : (retired && !rawActor && !hasHistory
        ? 'Retired ephemeral agent — no active tasks or pending reviews.'
        : 'No active tasks or pending reviews.'));

  return {
    kind: 'ready',
    key,
    id,
    state,
    statusLabel: badge.label,
    statusTone: badge.tone,
    avatarStatus: AVATAR_STATUS[state],
    avatar: liveAgent?.avatar || extras?.avatar || '',
    retired,
    historicalOnly,
    ...(forkOf ? { forkOf } : {}),
    role: liveAgent?.role || extras?.role || ephem?.role || '',
    model: liveAgent?.model || extras?.model || '',
    host: liveAgent?.host || extras?.host || '',
    workspace: extras?.workspace ?? '',
    cwd,
    cwdCompact: compactWorkspacePath(cwd),
    ...(activeThread ? { activeThread } : {}),
    lastSeenMs,
    attentionText: attn.text,
    attentionTone: attn.tone,
    workingOn,
    workingEmptyText,
    activity,
  };
}

let detailSeq = 0;
const styledDetailDocs = new WeakSet<Document>();
const AGENT_DETAIL_STICKY_CSS = `@layer widgets{
.swarm-agent-detail{scroll-padding-block-start:calc(var(--_sticky-base,0px) + var(--_sticky-stack-h,0px) + var(--imp-space-1))}
html[data-imp-host='ios'] [data-slot='main'] .swarm-agents:not(:has(> .swarm-agents-bar:not([hidden]))) imp-scroll.swarm-agent-detail{--_sticky-base:var(--imp-reserve-top,0px);scroll-padding-block-start:calc(var(--imp-reserve-top,0px) + var(--_sticky-stack-h,0px) + var(--imp-space-1))}
html[data-imp-host='ios'] [data-slot='main'] .swarm-agents:not(:has(> .swarm-agents-bar:not([hidden]))) .swarm-agent-section-head.imp-section-sticky-head[data-imp-sticky-stuck='true'][data-imp-sticky-level='1']:not([data-imp-sticky-trail])::before{content:'';position:absolute;inset-block-end:100%;inset-inline:calc(-1 * var(--imp-space-4));block-size:var(--imp-reserve-top,0px);background-color:var(--_sticky-bg,var(--imp-surface-2));pointer-events:none}
.swarm-agent-detail section[data-imp-sticky-section]{overflow:visible}
.swarm-agent-section-head.imp-section-sticky-head{--_sticky-bg:var(--imp-surface-2);padding-block:var(--imp-space-1)}
.swarm-agent-pane .swarm-agent-section-head.imp-section-sticky-head{--_sticky-bg:var(--imp-surface-1)}
.swarm-agent-section-head.imp-section-sticky-head[data-imp-sticky-stuck='true']{border-block-end-color:var(--imp-border-subtle);border-radius:0}
@media (forced-colors:active){.swarm-agent-section-head.imp-section-sticky-head{background-color:Canvas}.swarm-agent-section-head.imp-section-sticky-head[data-imp-sticky-stuck='true']{border-block-end-color:CanvasText}}
}`;

function ensureAgentDetailStickyCss(doc: Document): void {
  if (styledDetailDocs.has(doc)) return;
  const C = doc.defaultView?.CSSStyleSheet ?? (typeof CSSStyleSheet === 'function' ? CSSStyleSheet : null);
  if (!C || !Array.isArray(doc.adoptedStyleSheets)) return;
  try {
    const s = new C();
    s.replaceSync(AGENT_DETAIL_STICKY_CSS);
    doc.adoptedStyleSheets = [...doc.adoptedStyleSheets, s];
    styledDetailDocs.add(doc);
  } catch { /* shim */ }
}

function makeBackButton(doc: Document, variant: 'ghost' | 'secondary', onBack: () => void, sig: AbortSignal): ImpButton {
  const btn = doc.createElement('imp-button') as ImpButton;
  btn.variant = variant;
  btn.size = 'sm';
  btn.dataset['action'] = 'back-to-agents';
  btn.setAttribute('aria-label', 'Back to Agents');
  btn.append(makeIconEl(doc, 'arrow-left'), doc.createTextNode('Agents'));
  btn.addEventListener('click', onBack, { signal: sig });
  return btn;
}

/** Creates the persistent, keyed in-place Agent Detail view element. */
export function createAgentDetailView(
  doc: Document,
  sig: AbortSignal,
  cb: AgentDetailCallbacks,
): AgentDetailView {
  defineScroll(); defineStack(); defineAvatar(); defineBadge();
  defineButton(); defineCallout(); defineIcon(); defineRow(); defineStateCard();
  ensureAgentDetailStickyCss(doc);

  const uid = ++detailSeq;
  const linkOpts: AgentLinkOptions = { ...cb, signal: sig };
  const agentLinkOpts: AgentLinkOptions = { ...linkOpts, forceAgent: true };
  const scroll = doc.createElement('imp-scroll') as ImpScroll;
  scroll.className = 'swarm-agent-detail';
  scroll.axis = 'y';
  scroll.dataset['part'] = 'agent-detail';
  scroll.setAttribute('aria-label', 'Agent details');
  scroll.hidden = true;

  const inner = doc.createElement('imp-stack') as ImpStack;
  inner.className = 'swarm-agent-detail-inner';
  inner.gap = '4';

  const nav = doc.createElement('nav');
  nav.setAttribute('aria-label', 'Agent navigation');
  nav.appendChild(makeBackButton(doc, 'ghost', cb.onBack, sig));

  const stateCard = doc.createElement('imp-state-card') as ImpStateCard;
  stateCard.className = 'swarm-agent-detail-state';
  stateCard.hidden = true;
  stateCard.appendChild(makeBackButton(doc, 'secondary', cb.onBack, sig));

  // Compact header
  const head = doc.createElement('header');
  head.className = 'swarm-agent-detail-head';
  head.hidden = true;

  const avatar = doc.createElement('imp-avatar') as ImpAvatar;
  avatar.size = 'md';

  const titles = doc.createElement('imp-stack') as ImpStack;
  titles.className = 'swarm-agent-detail-titles';
  titles.gap = '1';

  const summary = doc.createElement('imp-stack') as ImpStack;
  summary.className = 'swarm-agent-detail-summary';
  summary.direction = 'column';
  summary.gap = '1';
  summary.wrap = true;

  const nameRow = doc.createElement('imp-stack') as ImpStack;
  nameRow.className = 'swarm-agent-detail-name-row';
  nameRow.direction = 'row';
  nameRow.gap = '2';
  nameRow.align = 'center';
  nameRow.wrap = true;

  const nameEl = doc.createElement('h2');
  nameEl.className = 'swarm-agent-detail-name';
  nameEl.tabIndex = -1;

  const statusBadge = doc.createElement('imp-badge') as ImpBadge;
  statusBadge.variant = 'dot';
  statusBadge.size = 'sm';
  statusBadge.dataset['part'] = 'status-badge';

  const retiredBadge = doc.createElement('imp-badge') as ImpBadge;
  retiredBadge.size = 'sm';
  retiredBadge.tone = 'neutral';
  retiredBadge.dataset['part'] = 'retired-badge';
  retiredBadge.hidden = true;

  nameRow.append(nameEl, statusBadge, retiredBadge);

  const metaEl = doc.createElement('p');
  metaEl.className = 'swarm-agent-detail-meta';
  metaEl.dataset['part'] = 'meta';

  summary.append(nameRow, metaEl);

  let currentActiveTarget: AgentNavTarget | null = null;
  const activeEl = doc.createElement('p');
  activeEl.className = 'swarm-agent-work';
  activeEl.dataset['part'] = 'active-thread';
  activeEl.hidden = true;
  const activeLink = doc.createElement('span');
  activeLink.className = 'swarm-agent-link';
  activeLink.dataset['action'] = 'jump-active-thread';
  bindButtonRole(activeLink, () => {
    if (currentActiveTarget) cb.onOpenTarget(currentActiveTarget);
  }, false, sig);
  activeEl.append(makeIconEl(doc, 'message-circle'), activeLink);

  const cwdEl = doc.createElement('p');
  cwdEl.className = 'swarm-agent-detail-cwd';
  cwdEl.dataset['part'] = 'cwd';
  cwdEl.hidden = true;
  const cwdText = doc.createElement('span');
  cwdEl.append(makeIconEl(doc, 'folder'), cwdText);

  titles.append(summary, activeEl, cwdEl);

  let currentAgentId = '';
  const setBtnLabel = (b: ImpButton | null, text: string): void => {
    if (!b || b.getAttribute('aria-label') === text) return;
    b.setAttribute('aria-label', text);
    b.title = text;
  };
  const mkHeadBtn = (action: string, icon: IconName, label: string, variant: 'ghost' | 'secondary', fn?: (id: string) => void): ImpButton | null => {
    if (!fn) return null;
    const b = doc.createElement('imp-button') as ImpButton;
    b.variant = variant;
    b.size = 'sm';
    b.iconOnly = true;
    b.dataset['action'] = action;
    setBtnLabel(b, label);
    b.appendChild(makeIconEl(doc, icon));
    b.addEventListener('imp-action', () => { if (currentAgentId && !b.disabled) fn(currentAgentId); }, { signal: sig });
    return b;
  };
  const msgBtn = mkHeadBtn('message-agent', 'send', 'Message', 'secondary', cb.onMessage)!;
  msgBtn.className = 'swarm-agent-detail-msg';
  const modelBtn = mkHeadBtn('detail-change-model', 'edit', 'Change model', 'ghost', cb.onChangeModel);
  const editBtn = mkHeadBtn('edit-agent', 'edit', 'Edit', 'ghost', cb.onEdit);
  const delBtn = mkHeadBtn('delete-agent', 'trash', 'Delete', 'ghost', cb.onDelete);
  if (delBtn) delBtn.tone = 'danger';
  const settingsBtn = mkHeadBtn('open-settings', 'settings', 'Settings', 'secondary', cb.onOpenSettings ? () => cb.onOpenSettings!() : undefined);

  const actions = doc.createElement('imp-stack') as ImpStack;
  actions.className = 'swarm-agent-detail-actions';
  actions.dataset['part'] = 'detail-actions';
  actions.direction = 'row';
  actions.gap = '1';
  actions.align = 'center';
  actions.appendChild(msgBtn);
  if (settingsBtn) { settingsBtn.hidden = true; actions.appendChild(settingsBtn); }
  if (modelBtn) { modelBtn.hidden = true; actions.appendChild(modelBtn); }
  if (editBtn) actions.appendChild(editBtn);
  if (delBtn) actions.appendChild(delBtn);
  head.append(avatar, titles, actions);

  const attnBanner = doc.createElement('imp-callout') as ImpCallout;
  attnBanner.dataset['part'] = 'attention-banner';
  attnBanner.hidden = true;
  const attnText = doc.createElement('span');
  attnBanner.appendChild(attnText);

  const makeSection = (id: string, heading: string, partPrefix: string) => {
    const sec = doc.createElement('section');
    sec.className = 'swarm-agent-section';
    sec.dataset['section'] = id;
    sec.dataset['impStickySection'] = '1';
    sec.hidden = true;
    const hId = `swarm-ad-${uid}-${id}`;
    sec.setAttribute('aria-labelledby', hId);
    const hdr = doc.createElement('imp-stack') as ImpStack;
    hdr.className = 'swarm-agent-section-head imp-section-sticky-head';
    hdr.dataset['impStickyHead'] = '1';
    hdr.dataset['impStickyCollapsed'] = 'false';
    hdr.direction = 'row';
    hdr.gap = '2';
    hdr.align = 'baseline';
    const h = Object.assign(doc.createElement('h3'), {
      id: hId,
      className: 'swarm-agent-section-title',
      textContent: heading,
    });
    const count = Object.assign(doc.createElement('span'), {
      className: 'swarm-agent-section-count swarm-agent-num',
    });
    count.dataset['part'] = `${partPrefix}-count`;
    hdr.append(h, count);
    const empty = doc.createElement('p');
    empty.className = 'swarm-agent-empty-note';
    empty.dataset['part'] = `${partPrefix}-empty`;
    const list = doc.createElement('div');
    list.className = 'swarm-agent-panel';
    list.dataset['part'] = `${partPrefix}-list`;
    sec.append(hdr, empty, list);
    return { sec, h, count, empty, list };
  };

  const workingSec = makeSection('working-on', 'Working on', 'working');
  const activitySec = makeSection('recent-activity', 'Recent activity', 'activity');
  const loader = createDelayedLoader(doc, 3, false, sig, scroll);

  inner.append(nav, stateCard, head, attnBanner, loader.el, workingSec.sec, activitySec.sec);
  scroll.appendChild(inner);
  const sticky = attachStickySections(scroll, { signal: sig });

  const readCaps = (): AgentNavCaps => cb.getNavCaps ? cb.getNavCaps() : readWorkbenchNavCaps(doc);
  const workingList = createAgentRowList(doc, workingSec.list, sig, {
    linkOpts, onOpenTarget: cb.onOpenTarget, idPrefix: `swarm-ad-${uid}-w`,
  });
  const activityList = createAgentRowList(doc, activitySec.list, sig, {
    linkOpts, onOpenTarget: cb.onOpenTarget, idPrefix: `swarm-ad-${uid}-a`,
  });

  let lastKey = '';
  let lastMetaSig = '';
  let lastActiveSig = '';
  let lastCwdSig = '';
  let lastAttnSig = '';
  let lastModel: AgentDetailModel | null = null;
  let lastNowMs = 0;
  let lastOffline = false;

  const update = (m: AgentDetailModel, nowMs: number, offline = false): void => {
    lastModel = m;
    lastNowMs = nowMs;
    lastOffline = offline;
    const inShell = Boolean(scroll.closest('[data-widget="workbench.shell"]'));
    const isHuman = m.isHuman === true;
    const compactHead = inShell && !isHuman;
    scroll.dataset['inShell'] = inShell ? 'true' : 'false';
    scroll.dataset['profileKind'] = isHuman ? 'human' : 'agent';
    scroll.setAttribute('aria-label', isHuman ? 'Human profile' : 'Agent details');
    summary.direction = compactHead ? 'row' : 'column';
    summary.align = compactHead ? 'center' : 'stretch';
    summary.gap = compactHead ? '2' : '1';
    const sameAgent = m.key === lastKey;
    const prevScrollTop = sameAgent ? scroll.scrollTop : 0;
    if (!sameAgent) {
      lastKey = m.key;
      lastMetaSig = '';
      lastActiveSig = '';
      lastCwdSig = '';
      lastAttnSig = '';
      workingList.reset(m.key);
      activityList.reset(m.key);
      stateCard.hidden = true;
      loader.sync(false, stateCard);
      scroll.scrollTop = 0;
    }

    currentAgentId = m.isPool ? `${ROLE_POOL_KEY_PREFIX}${m.role}` : m.id;
    scroll.dataset['agentId'] = m.id;
    scroll.dataset['state'] = m.kind === 'ready' ? m.state : m.kind;

    if (m.kind !== 'ready') {
      head.hidden = attnBanner.hidden = workingSec.sec.hidden = activitySec.sec.hidden = true;
      lastAttnSig = '';
      const isLoad = m.kind === 'loading';
      loader.sync(isLoad, head);
      loader.setState({ hasContent: false, loading: isLoad, offlineEmpty: m.kind === 'offline', hasFilter: false });
      if (isLoad) {
        nav.hidden = inShell;
        stateCard.hidden = true;
      } else {
        nav.hidden = true;
        stateCard.hidden = false;
        const noun = isHuman ? 'Profile' : 'Agent';
        if (m.kind === 'offline') {
          stateCard.kind = 'offline';
          stateCard.icon = 'wifi-off';
          stateCard.title = 'Offline';
          stateCard.description = `${noun} details resume automatically when the connection returns.`;
        } else {
          stateCard.kind = 'empty';
          stateCard.icon = isHuman ? 'user' : 'bot';
          stateCard.title = `${noun} not found`;
          stateCard.description = m.id
            ? `No ${isHuman ? 'profile' : 'agent or recorded activity'} matches @${m.id}.`
            : `No ${noun.toLowerCase()} matches this link.`;
        }
      }
      return;
    }

    const bodyLoad = Boolean(m.bodyLoading && m.workingOn.length === 0 && m.activity.length === 0);
    nav.hidden = inShell;
    nameEl.hidden = compactHead;
    stateCard.hidden = true;
    head.hidden = false;
    workingSec.sec.hidden = activitySec.sec.hidden = bodyLoad;
    loader.sync(bodyLoad, workingSec.sec);
    loader.setState({ hasContent: true, loading: bodyLoad, offlineEmpty: false, hasFilter: false });

    if (avatar.name !== m.id) avatar.name = m.id;
    if (m.avatar && avatar.src !== m.avatar) avatar.src = m.avatar;
    else if (!m.avatar && avatar.src) avatar.src = '';
    const wantAvStatus = isHuman ? undefined : m.avatarStatus;
    if (avatar.status !== wantAvStatus) avatar.status = wantAvStatus;

    const handle = `@${m.id}`;
    if (nameEl.textContent !== handle) {
      nameEl.textContent = handle;
      nameEl.title = handle;
    }
    const badgeText = m.statusText || m.statusLabel;
    const wantVar = isHuman ? 'soft' : 'dot';
    if (statusBadge.variant !== wantVar) statusBadge.variant = wantVar;
    if (statusBadge.tone !== m.statusTone) statusBadge.tone = m.statusTone;
    if (statusBadge.textContent !== badgeText) statusBadge.textContent = badgeText;

    const isPool = m.isPool === true;
    const subTag = isHuman
      ? (m.isSelf ? 'You' : '')
      : (isPool
        ? (m.poolCommand
          ? (m.poolLifecycle === 'oneshot' ? 'Oneshot command pool' : 'Command pool')
          : (m.poolLifecycle === 'oneshot' ? 'Oneshot pool' : 'Ephemeral pool'))
        : (m.forkOf
          ? `Fork of @${m.forkOf}${m.retired || m.historicalOnly ? ' · Retired' : ''}`
          : (m.retired ? 'Retired' : (m.historicalOnly ? 'Historical' : ''))));
    retiredBadge.hidden = !subTag;
    setMentionText(retiredBadge, subTag, agentLinkOpts);

    const offSfx = offline ? ' (Unavailable offline)' : '';
    setBtnLabel(msgBtn, `Message ${handle}`);
    setBtnLabel(modelBtn, `Change model${offSfx}`);
    setBtnLabel(editBtn, `Edit ${handle}${offSfx}`);
    const poolDelLocked = isPool && m.poolWritable === false;
    setBtnLabel(delBtn, offline
      ? `Delete ${handle}${offSfx}`
      : poolDelLocked
        ? `Delete ${handle} (${(!m.poolCommand && m.poolReadonlyReason) || 'config is read-only'})`
        : `Delete ${handle}`);
    const readOnly = m.historicalOnly || m.retired || isPool;
    msgBtn.hidden = readOnly || (isHuman && Boolean(m.isSelf));
    if (settingsBtn) settingsBtn.hidden = !(isHuman && m.isSelf);
    if (modelBtn) {
      modelBtn.hidden = !isPool || m.poolModelEditable === false || m.poolWritable === false;
      modelBtn.disabled = offline;
    }
    if (editBtn) { editBtn.hidden = readOnly || isHuman; editBtn.disabled = offline; }
    if (delBtn) {
      delBtn.hidden = isHuman || (!isPool && readOnly);
      delBtn.disabled = poolDelLocked || offline;
    }
    actions.hidden = Array.from(actions.children).every((c) => (c as HTMLElement).hidden);

    const seenText = m.lastSeenMs !== null ? formatRelativeTime(m.lastSeenMs, { now: nowMs, style: 'short' }) : '';
    const seenTitle = m.lastSeenMs !== null ? formatDate(m.lastSeenMs) : '';
    const metaSig = `${m.role}\0${m.model}\0${m.host}\0${seenText}`;
    if (metaSig !== lastMetaSig) {
      lastMetaSig = metaSig;
      const parts: Array<Node | string> = [];
      const pushSep = (): void => { if (parts.length > 0) parts.push(' · '); };
      if (m.role) { pushSep(); parts.push(m.role); }
      if (m.model) {
        pushSep();
        const mBtn = doc.createElement('button');
        mBtn.type = 'button';
        mBtn.className = 'swarm-agent-link';
        mBtn.dataset['action'] = 'detail-model-quota';
        mBtn.textContent = m.model;
        mBtn.title = `View ${m.model} quota`;
        const slug = m.model;
        mBtn.addEventListener('click', () => cb.onOpenModel(slug), { signal: sig });
        parts.push(mBtn);
      }
      if (m.host) { pushSep(); parts.push(m.host); }
      if (seenText) {
        pushSep();
        const s = Object.assign(doc.createElement('span'), { textContent: seenText, title: seenTitle });
        s.dataset['part'] = 'last-seen';
        parts.push(s);
      }
      metaEl.replaceChildren(...parts);
      metaEl.hidden = parts.length === 0;
    }

    const at = m.activeThread ?? null;
    const activeSig = `${at?.text ?? ''}\0${at?.target.threadId ?? ''}\0${at?.target.focusId ?? ''}`;
    if (activeSig !== lastActiveSig) {
      lastActiveSig = activeSig;
      currentActiveTarget = at?.target ?? null;
      activeEl.hidden = !at;
      setMentionText(activeLink, at?.text ?? '', linkOpts);
      activeLink.title = at?.text ?? '';
      if (at) activeLink.setAttribute('aria-label', `Open active thread: ${at.text}`);
      else activeLink.removeAttribute('aria-label');
    }

    const cwdSig = `${m.workspace}\0${m.cwd}`;
    if (cwdSig !== lastCwdSig) {
      lastCwdSig = cwdSig;
      const short = [m.workspace, m.cwdCompact].filter(Boolean).join(' · ');
      const full = [m.workspace, m.cwd].filter(Boolean).join(' · ');
      cwdEl.hidden = !short;
      cwdText.textContent = short;
      cwdEl.title = full;
    }

    const attnSig = `${m.attentionTone}\0${m.attentionText}`;
    if (attnSig !== lastAttnSig) {
      lastAttnSig = attnSig;
      attnBanner.hidden = !m.attentionText;
      if (m.attentionText) {
        attnBanner.tone = m.attentionTone;
        setMentionText(attnText, m.attentionText, linkOpts);
      }
    }

    const syncSec = (s: typeof workingSec, heading: string, n: number, emptyText: string): void => {
      if (s.h.textContent !== heading) s.h.textContent = heading;
      s.count.textContent = n > 0 ? String(n) : '';
      s.count.hidden = s.list.hidden = n === 0;
      s.empty.hidden = n > 0 || Boolean(m.bodyLoading);
      if (n === 0 && !m.bodyLoading && s.empty.textContent !== emptyText) s.empty.textContent = emptyText;
    };
    const caps = readCaps();
    syncSec(workingSec, isHuman ? 'Active tasks & goals' : 'Working on', m.workingOn.length, m.workingEmptyText);
    workingList.update(m.workingOn.map((w) => ({
      ...w,
      badgeDot: false,
      timeText: '',
      timeTitle: '',
    })), nowMs, caps);

    syncSec(
      activitySec,
      isHuman ? 'Recent messages' : 'Recent activity',
      m.activity.length,
      isHuman ? 'No recent messages yet.' : 'No recent activity yet.',
    );
    activityList.update(m.activity.map((a) => ({
      ...a,
      timeText: a.timestampMs !== null ? formatRelativeTime(a.timestampMs, { now: nowMs, style: 'short' }) : '',
      timeTitle: a.timestampMs !== null ? formatDate(a.timestampMs) : '',
    })), nowMs, caps);

    if (sameAgent && prevScrollTop > 0 && scroll.scrollTop !== prevScrollTop) {
      scroll.scrollTop = prevScrollTop;
    }
    sticky.measure();
  };

  const focusHeading = (): void => {
    if (!head.hidden) {
      if (nameEl.hidden) {
        head.tabIndex = -1;
        head.focus({ preventScroll: true });
      } else {
        nameEl.focus({ preventScroll: true });
      }
    } else if (!stateCard.hidden) {
      stateCard.querySelector<HTMLElement>('[data-action="back-to-agents"]')?.focus({ preventScroll: true });
    } else {
      nav.querySelector<HTMLElement>('[data-action="back-to-agents"]')?.focus({ preventScroll: true });
    }
  };

  watchWorkbenchNavCaps(doc, sig, readCaps, () => {
    if (lastModel && !scroll.hidden) update(lastModel, lastNowMs, lastOffline);
  });

  const reset = (): void => {
    lastKey = '';
    lastModel = null;
    currentAgentId = '';
    currentActiveTarget = null;
    workingList.reset();
    activityList.reset();
    stateCard.hidden = true;
    loader.sync(false, stateCard);
    delete scroll.dataset['agentId'];
    delete scroll.dataset['state'];
    delete scroll.dataset['profileKind'];
    delete scroll.dataset['loadState'];
  };

  return { element: scroll, update, focusHeading, reset };
}
