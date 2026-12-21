// Deep-linkable Agent Detail page (`/?view=agents&agent=<name>`) — pure Store projection +
// keyed in-place renderer composed from `@imp/*` primitives (zero I/O, zero scroll jump).

import { type AvatarStatus, defineAvatar, type ImpAvatar } from '@imp/components/avatar.js';
import { type BadgeTone, defineBadge, type ImpBadge } from '@imp/components/badge.js';
import { defineButton, type ImpButton } from '@imp/components/button.js';
import { type CalloutTone, defineCallout, type ImpCallout } from '@imp/components/callout.js';
import { defineIcon, type IconName, type ImpIcon } from '@imp/components/icon.js';
import { defineRow, type ImpRow } from '@imp/components/row.js';
import { defineScroll, type ImpScroll } from '@imp/components/scroll.js';
import { defineStack, type ImpStack } from '@imp/components/stack.js';
import { defineStateCard, type ImpStateCard } from '@imp/components/state_card.js';
import { formatDate, formatRelativeTime } from '@imp/core/format.js';
import type { EdgeRecord, JsonValue, NodeRecord } from '@imp/core/state.js';

import {
  type AgentState,
  type ClassifiedAgent,
  type GraphMessage,
  ROLE_POOL_KEY_PREFIX,
  type RolePoolLifecycle,
  type RolePoolSnapshot,
  type RolePoolsSnapshot,
  normalizePrincipal,
  shortMessageId,
} from './graph.js';
import { parsePoolDetailKey, projectRolePoolDetail } from './role_pool.js';
import { makeIconEl } from './message_body.js';

export { parsePoolDetailKey };

/** Human-readable status badge label shown in the Agent Detail header. */
export type AgentDetailStatusLabel = 'Working' | 'Needs attention' | 'Idle' | 'Offline';
/** Normalized kanban task status recognized by the Agent Detail projection. */
export type AgentTaskStatus = 'in_progress' | 'blocked' | 'in_review' | 'approved' | 'todo' | 'done';

/** Navigation destination in Omni-Chat for a task, review, or message row. */
export interface AgentNavTarget {
  readonly threadId?: string;
  readonly focusId?: string;
}

/** Active owned task, pending review assignment, or live-work row in Working on. */
export interface AgentWorkItem {
  readonly key: string;
  readonly kind: 'task' | 'pending-review' | 'live-work';
  readonly taskId: string | null;
  readonly title: string;
  readonly subtitle: string;
  readonly status: string;
  readonly badgeLabel: string;
  readonly badgeTone: BadgeTone;
  readonly icon: IconName;
  readonly updatedAt: number;
  readonly target: AgentNavTarget | null;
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
  readonly lastSeenMs: number | null;
  readonly attentionText: string;
  readonly attentionTone: CalloutTone;
  readonly workingOn: readonly AgentWorkItem[];
  readonly workingEmptyText: string;
  readonly activity: readonly AgentActivityItem[];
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
}

/** Host navigation and action callbacks wired by `swarm.agents`. */
export interface AgentDetailCallbacks {
  readonly onBack: () => void;
  readonly onMessage: (agentId: string) => void;
  readonly onOpenModel: (model: string) => void;
  readonly onOpenTarget: (target: AgentNavTarget) => void;
  readonly onChangeModel?: (agentId: string) => void;
  readonly onEdit?: (agentId: string) => void;
  readonly onDelete?: (agentId: string) => void;
}

/** Handle for the persistent, keyed in-place Agent Detail DOM view. */
export interface AgentDetailView {
  readonly element: ImpScroll;
  update(model: AgentDetailModel, nowMs: number): void;
  focusHeading(): void;
  reset(): void;
}

const DEFAULT_MAX_ACTIVITY = 20;
const REVIEW_DEDUP_WINDOW_MS = 60_000;
const REVIEW_AUDIT_RE = /^\[task\]\s+(\S+)\s+review:\s+(\S+)\s+by\s+/i;

const ACTIVE_STATUS_RANK: Readonly<Record<string, number>> = {
  in_progress: 0,
  blocked: 1,
  in_review: 2,
  approved: 3,
  todo: 4,
};

const TASK_STATUS_META: Readonly<Record<string, { readonly label: string; readonly tone: BadgeTone }>> = {
  in_progress: { label: 'In progress', tone: 'ok' },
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

function isObj(v: unknown): v is Record<string, JsonValue> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}
function asStr(v: unknown): string {
  return typeof v === 'string' ? v.trim() : '';
}
function asNum(v: unknown): number | null {
  return typeof v === 'number' && Number.isFinite(v) ? v : null;
}
function asBool(v: unknown): boolean {
  return v === true;
}

function stripNodePrefix(raw: string): string {
  const s = raw.trim();
  return s.startsWith('node:') ? s.slice(5) : s;
}

/** Strips leading `@` and `agent:` prefix while preserving display casing. */
export function stripAgentId(raw: string): string {
  const s = raw.trim().replace(/^@+/, '').trim();
  if (/^agent:/i.test(s)) return s.slice(6).trim().replace(/^@+/, '');
  return s;
}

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

/** Shortens a long filesystem path to its trailing segments (full path stays in `title`). */
export function compactWorkspacePath(raw: string, maxChars = 38): string {
  const trimmed = raw.trim().replace(/\/+$/, '') || (raw.trim().startsWith('/') ? '/' : '');
  if (!trimmed || trimmed.length <= maxChars) return trimmed;
  const parts = trimmed.split('/').filter(Boolean);
  if (parts.length <= 2) return trimmed;
  const tail3 = `…/${parts.slice(-3).join('/')}`;
  if (tail3.length <= maxChars) return tail3;
  return `…/${parts.slice(-2).join('/')}`;
}

/** Strips embedded widget blocks, raw HTML, and lightweight Markdown syntax for single-line previews. */
export function cleanPreviewText(raw: string, max = 140): string {
  const plain = raw
    .replace(/<html-(?:inline|widget)[\s\S]*?<\/html-(?:inline|widget)>/gi, ' [widget] ')
    .replace(/```[^\n]*\n?/g, ' ')
    .replace(/~~~[^\n]*\n?/g, ' ')
    .replace(/\[([^\]]+)\]\([^)]+\)/g, '$1')
    .replace(/<\/?[a-z][a-z0-9-]*(?:\s[^>]*)?>/gi, ' ')
    .replace(/(^|\n)\s{0,3}#{1,6}\s+/g, '$1')
    .replace(/(^|\n)\s*[-*+]\s+/g, '$1')
    .replace(/(\*\*|__|~~|`)/g, '')
    .replace(/[\x00-\x1f\x7f]+/g, ' ')
    .replace(/\s+/g, ' ')
    .trim();
  return plain.length <= max ? plain : `${plain.slice(0, Math.max(1, max - 1)).trimEnd()}…`;
}

function parseTimestamp(v: unknown): number | null {
  const n = asNum(v);
  if (n !== null && n > 0) return n;
  if (typeof v === 'string' && v.trim()) {
    const parsed = Date.parse(v.trim());
    if (Number.isFinite(parsed) && parsed > 0) return parsed;
  }
  return null;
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
  readonly activeThreadId: string;
  readonly activeMessageId: string;
}

function readActorExtras(node: NodeRecord | null): ActorExtras | null {
  if (!node) return null;
  const b = node.body;
  const meta = isObj(b['meta']) ? b['meta'] : null;
  const spec = isObj(b['spec']) ? b['spec'] : null;
  const pick = (k: string): JsonValue | undefined => b[k] ?? meta?.[k] ?? spec?.[k];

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
  const tagRole = node.tags.find((t) => t.startsWith('role:'))?.slice(5) ?? '';
  const tagHost = node.tags.find((t) => t.startsWith('host:'))?.slice(5) ?? '';
  const lifecycle = asStr(pick('lifecycle')).toLowerCase();
  const status = asStr(pick('status')).toLowerCase();
  const retired = node.tags.includes('retired')
    || asBool(pick('retired'))
    || lifecycle === 'retired'
    || status === 'retired';
  const lastTurnMs = parseTimestamp(pick('last_turn_ms') ?? pick('lastTurnMs') ?? pick('last_event_at') ?? pick('lastEventAt'));
  const hbMs = parseTimestamp(pick('heartbeat_ms') ?? pick('heartbeatMs'));
  const updMs = node.updated_at > 0 ? node.updated_at : null;
  return {
    id: stripAgentId(asStr(b['name']) || node.id),
    role: asStr(b['role'] ?? spec?.['role']) || tagRole || asStr(meta?.['role']),
    model: asStr(b['model'] ?? spec?.['model'] ?? meta?.['model']),
    host: asStr(pick('host')) || tagHost,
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
    activeThreadId: stripNodePrefix(asStr(pick('thread_id') ?? pick('threadId') ?? pick('active_thread'))),
    activeMessageId: stripNodePrefix(asStr(pick('message_id') ?? pick('messageId') ?? pick('active_message'))),
  };
}

function summarizeSteps(raw: unknown): { readonly current: string; readonly progress: string } {
  if (!Array.isArray(raw) || raw.length === 0) return { current: '', progress: '' };
  let done = 0;
  let total = 0;
  let current = '';
  for (const item of raw) {
    if (typeof item !== 'string') continue;
    const s = item.trim();
    if (!s) continue;
    total++;
    if (/^\[[xX]\]\s*/.test(s)) {
      done++;
    } else if (!current && /^\[~\]\s*/.test(s)) {
      current = cleanPreviewText(s.replace(/^\[~\]\s*/, ''), 120);
    }
  }
  return { current, progress: total > 0 ? `${done}/${total} steps` : '' };
}

function normalizeTaskStatus(node: NodeRecord): string {
  const fromBody = asStr(node.body['status']).toLowerCase();
  const fromTag = node.tags.find((t) => t.startsWith('status:'))?.slice(7).trim().toLowerCase() ?? '';
  const raw = fromBody || fromTag || 'todo';
  if (raw === 'completed' || raw === 'closed') return 'done';
  if (raw === 'needs_decision') return 'blocked';
  return raw;
}

function isTaskNode(node: NodeRecord): boolean {
  return !node.deleted && node.tags.includes('task') && !node.tags.includes('message');
}

function isReviewNode(node: NodeRecord): boolean {
  return !node.deleted && node.tags.includes('review') && !node.tags.includes('message') && !node.tags.includes('task');
}

function isAgentActorNode(node: NodeRecord): boolean {
  return !node.deleted
    && (node.id.startsWith('agent:') || node.tags.includes('agent'))
    && (node.tags.includes('actor') || node.tags.includes('agent'))
    && !node.tags.includes('human')
    && !node.tags.includes('message');
}

function makeTaskTarget(threadId: string, taskId: string): AgentNavTarget {
  return threadId ? { threadId } : { threadId: taskId };
}

function makeMessageTarget(msg: GraphMessage): AgentNavTarget {
  if (msg.rootId) return { threadId: msg.rootId, focusId: msg.id };
  if (msg.replyCount > 0) return { threadId: msg.id, focusId: msg.id };
  return { focusId: msg.id };
}

function formatVerdict(raw: string): { readonly label: string; readonly tone: BadgeTone; readonly verb: string } {
  const v = raw.trim().toLowerCase();
  if (v === 'approve' || v === 'approved' || v === 'approves') {
    return { label: 'Approved', tone: 'ok', verb: 'Approved' };
  }
  if (v === 'changes' || v === 'changes_requested' || v === 'requests_changes' || v === 'request_changes') {
    return { label: 'Changes', tone: 'warn', verb: 'Requested changes on' };
  }
  return { label: 'Review', tone: 'info', verb: 'Reviewed' };
}

interface ParsedTask {
  readonly id: string;
  readonly title: string;
  readonly status: string;
  readonly ownerKey: string;
  readonly ownerLabel: string;
  readonly reviewers: Set<string>;
  readonly activeForm: string;
  readonly currentStep: string;
  readonly stepProgress: string;
  readonly blocker: string;
  readonly summary: string;
  readonly threadId: string;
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

  // Parse all task nodes once (also maps task_id -> title/thread_id for review rows).
  const tasksById = new Map<string, ParsedTask>();
  const reviewNodes: NodeRecord[] = [];
  for (const node of input.taskAndReviewNodes) {
    if (isTaskNode(node)) {
      if (tasksById.has(node.id)) continue;
      const b = node.body;
      const rawOwner = asStr(b['owner']);
      const reviewers = new Set<string>();
      if (Array.isArray(b['reviewers'])) {
        for (const r of b['reviewers']) {
          const rk = typeof r === 'string' ? normalizeAgentKey(r) : '';
          if (rk) reviewers.add(rk);
        }
      }
      if (edgeReviewTasks.has(node.id)) reviewers.add(key);
      const steps = summarizeSteps(b['steps']);
      const threadId = stripNodePrefix(asStr(b['thread_id'] ?? b['threadId']));
      const updatedAt = parseTimestamp(b['updated_at_ms'] ?? b['active_form_at_ms'] ?? b['updated_at']) ?? node.updated_at;
      tasksById.set(node.id, {
        id: node.id,
        title: cleanPreviewText(asStr(b['title'] ?? b['summary']) || node.id, 140),
        status: normalizeTaskStatus(node),
        ownerKey: normalizeAgentKey(rawOwner),
        ownerLabel: rawOwner
          ? (normalizeAgentKey(rawOwner) ? stripAgentId(rawOwner) : normalizePrincipal(rawOwner, input.selfId).id)
          : '',
        reviewers,
        activeForm: cleanPreviewText(asStr(b['active_form'] ?? b['activeForm']), 140),
        currentStep: steps.current,
        stepProgress: steps.progress,
        blocker: cleanPreviewText(
          asStr(b['blocked_reason'] ?? b['blocker'] ?? b['parked_reason'] ?? b['waiting_on']),
          140,
        ),
        summary: cleanPreviewText(asStr(b['summary']), 140),
        threadId,
        updatedAt,
      });
    } else if (isReviewNode(node)) {
      reviewNodes.push(node);
    }
  }

  const ownedActive: AgentWorkItem[] = [];
  const pendingReviews: AgentWorkItem[] = [];
  const completedTasks: ParsedTask[] = [];
  let hasTaskHistory = false;

  for (const t of tasksById.values()) {
    // Task `node.owner` is the creator; only `body.owner` (or assigned_to/working_on edge when unassigned) denotes assignee.
    const isOwner = t.ownerKey === key || (!t.ownerKey && edgeOwnedTasks.has(t.id));
    const isReviewer = t.reviewers.has(key);
    if (isOwner) {
      hasTaskHistory = true;
      if (t.status === 'done') {
        completedTasks.push(t);
      } else if (Object.prototype.hasOwnProperty.call(ACTIVE_STATUS_RANK, t.status)) {
        const sm = TASK_STATUS_META[t.status] ?? { label: t.status, tone: 'neutral' as const };
        const detailLine = t.status === 'blocked'
          ? (t.blocker || t.activeForm || t.currentStep || t.summary)
          : (t.activeForm || t.currentStep || t.blocker || t.summary);
        const subBits = [detailLine, t.stepProgress].filter(Boolean);
        ownedActive.push({
          key: `task:${t.id}`,
          kind: 'task',
          taskId: t.id,
          title: t.title,
          subtitle: subBits.join(' · '),
          status: t.status,
          badgeLabel: sm.label,
          badgeTone: sm.tone,
          icon: t.status === 'blocked' ? 'alert-triangle' : 'check-circle',
          updatedAt: t.updatedAt,
          target: makeTaskTarget(t.threadId, t.id),
        });
      }
    } else if (isReviewer) {
      hasTaskHistory = true;
      if (t.status === 'in_review' && !edgeApprovedTasks.has(t.id)) {
        const subBits = [
          t.ownerLabel ? `from @${t.ownerLabel}` : '',
          t.activeForm || t.summary,
        ].filter(Boolean);
        pendingReviews.push({
          key: `review-req:${t.id}`,
          kind: 'pending-review',
          taskId: t.id,
          title: t.title,
          subtitle: subBits.join(' · '),
          status: 'in_review',
          badgeLabel: 'Review',
          badgeTone: 'warn',
          icon: 'eye',
          updatedAt: t.updatedAt,
          target: makeTaskTarget(t.threadId, t.id),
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
    const comment = cleanPreviewText(asStr(b['comment'] ?? b['body']), 120);
    const threadId = stripNodePrefix(asStr(b['thread_id'] ?? b['threadId'])) || task?.threadId || '';
    history.push({
      key: `rev:${node.id}`,
      kind: 'review',
      title: `${verdict.verb} ${task?.title || taskId || 'task'}`,
      subtitle: comment,
      badgeLabel: verdict.label,
      badgeTone: verdict.tone,
      badgeDot: false,
      icon: verdict.tone === 'ok' ? 'check-circle' : 'eye',
      timestampMs: ts > 0 ? ts : null,
      target: threadId || taskId ? makeTaskTarget(threadId, taskId) : null,
    });
  }

  let streamingMsg: GraphMessage | null = null;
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
      history.push({
        key: `msg:${msg.id}`,
        kind: 'review',
        title: `${verdict.verb} ${task?.title || tid}`,
        subtitle: cleanPreviewText(msg.body, 120),
        badgeLabel: verdict.label,
        badgeTone: verdict.tone,
        badgeDot: false,
        icon: verdict.tone === 'ok' ? 'check-circle' : 'eye',
        timestampMs: msg.createdAt > 0 ? msg.createdAt : null,
        target: makeMessageTarget(msg),
      });
      continue;
    }
    if (msg.isAudit) continue;
    const preview = cleanPreviewText(msg.body, 140) || (msg.attachments.length > 0 ? 'Shared attachment' : 'Message');
    const threadNote = msg.rootId ? `Reply in #${shortMessageId(msg.rootId)}` : '';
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
    });
  }

  for (const t of completedTasks) {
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
      target: makeTaskTarget(t.threadId, t.id),
    });
  }

  history.sort((a, b) => ((b.timestampMs ?? 0) - (a.timestampMs ?? 0)) || a.key.localeCompare(b.key));

  const hasHistory = hasTaskHistory || history.length > 0 || streamingMsg !== null;
  if (!liveAgent && !rawActor && !hasHistory) {
    if (input.offline) return emptyBase('offline');
    if (input.loading) return emptyBase('loading');
    return emptyBase('not-found');
  }

  const state: AgentState = liveAgent?.state ?? 'offline';
  const badge = resolveStatusBadge(state);
  const retired = !liveAgent && Boolean(extras?.retired || rawActor);
  const historicalOnly = !liveAgent && !rawActor && hasHistory;
  const id = liveAgent?.id || extras?.id || displayFallback;
  const activeForm = liveAgent?.activeForm || extras?.activeForm || '';
  const activeTool = extras?.activeTool || '';
  const workingOnRef = liveAgent?.workingOn || extras?.workingOn || '';
  const activeThreadId = liveAgent?.activeThreadId || extras?.activeThreadId || '';
  const activeMessageId = liveAgent?.activeMessageId || extras?.activeMessageId || '';
  const liveTarget: AgentNavTarget | null = activeThreadId
    ? { threadId: activeThreadId }
    : (activeMessageId ? { focusId: activeMessageId } : null);

  // Live turn/tool/run progress row at the top of Recent activity.
  const isLiveRunning = state === 'working' && (Boolean(extras?.activeTurn) || Boolean(activeTool) || Boolean(activeForm) || Boolean(streamingMsg));
  const activity: AgentActivityItem[] = [];
  if (streamingMsg) {
    activity.push({
      key: 'live',
      kind: 'live',
      title: cleanPreviewText(streamingMsg.body, 140) || 'Streaming response…',
      subtitle: activeTool ? `Running ${activeTool}` : 'Turn in progress',
      badgeLabel: 'Live',
      badgeTone: 'ok',
      badgeDot: true,
      icon: 'terminal',
      timestampMs: streamingMsg.updatedAt > 0 ? streamingMsg.updatedAt : (extras?.lastTurnMs ?? null),
      target: makeMessageTarget(streamingMsg),
    });
  } else if (isLiveRunning || (state === 'working' && workingOnRef)) {
    const title = activeTool
      ? `Running ${activeTool}`
      : (activeForm || (workingOnRef ? `Working on ${workingOnRef}` : 'Turn in progress'));
    const subtitle = activeTool && activeForm ? activeForm : (activeForm && extras?.activeTurn ? 'Turn in progress' : '');
    activity.push({
      key: 'live',
      kind: 'live',
      title,
      subtitle,
      badgeLabel: 'Live',
      badgeTone: 'ok',
      badgeDot: true,
      icon: 'terminal',
      timestampMs: extras?.lastTurnMs ?? liveAgent?.lastActiveMs ?? null,
      target: liveTarget,
    });
  }
  for (const item of history.slice(0, maxActivity)) activity.push(item);

  const workingOn: AgentWorkItem[] = [...ownedActive, ...pendingReviews];
  if (workingOn.length === 0 && state === 'working' && (activeForm || workingOnRef)) {
    workingOn.push({
      key: 'live-work',
      kind: 'live-work',
      taskId: null,
      title: activeForm || workingOnRef,
      subtitle: activeTool ? `Running ${activeTool}` : (activeForm && workingOnRef ? workingOnRef : ''),
      status: 'working',
      badgeLabel: 'Active',
      badgeTone: 'ok',
      icon: 'terminal',
      updatedAt: liveAgent?.lastActiveMs ?? 0,
      target: liveTarget,
    });
  }

  const latestHistoryMs = history[0]?.timestampMs ?? null;
  const lastSeenMs = liveAgent?.lastActiveMs ?? extras?.lastSeenMs ?? latestHistoryMs;
  const cwd = extras?.cwd ?? '';
  const attn = formatAttentionText(liveAgent, extras?.lastTurnError ?? '');
  const workingEmptyText = state === 'idle'
    ? 'Idle — no active tasks or pending reviews.'
    : 'No active tasks or pending reviews.';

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
    ...(liveAgent?.forkOf ? { forkOf: liveAgent.forkOf } : {}),
    role: liveAgent?.role || extras?.role || '',
    model: liveAgent?.model || extras?.model || '',
    host: liveAgent?.host || extras?.host || '',
    workspace: extras?.workspace ?? '',
    cwd,
    cwdCompact: compactWorkspacePath(cwd),
    lastSeenMs,
    attentionText: attn.text,
    attentionTone: attn.tone,
    workingOn,
    workingEmptyText,
    activity,
  };
}

interface RowSpec {
  readonly key: string;
  readonly kind: string;
  readonly taskId?: string | null;
  readonly title: string;
  readonly subtitle: string;
  readonly icon: IconName;
  readonly badgeLabel: string;
  readonly badgeTone: BadgeTone;
  readonly badgeDot: boolean;
  readonly timeText: string;
  readonly timeTitle: string;
  readonly target: AgentNavTarget | null;
}

interface RowSlot {
  readonly el: ImpRow;
  readonly iconEl: ImpIcon;
  readonly badgeEl: ImpBadge;
  readonly timeEl: HTMLSpanElement;
  sig: string;
  target: AgentNavTarget | null;
}

let detailSeq = 0;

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

  const uid = ++detailSeq;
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

  const cwdEl = doc.createElement('p');
  cwdEl.className = 'swarm-agent-detail-cwd';
  cwdEl.dataset['part'] = 'cwd';
  cwdEl.hidden = true;
  const cwdText = doc.createElement('span');
  cwdEl.append(makeIconEl(doc, 'folder'), cwdText);

  titles.append(summary, cwdEl);

  let currentAgentId = '';
  const msgBtn = doc.createElement('imp-button') as ImpButton;
  msgBtn.variant = 'secondary';
  msgBtn.size = 'sm';
  msgBtn.className = 'swarm-agent-detail-msg';
  msgBtn.dataset['action'] = 'message-agent';
  const msgLabel = doc.createElement('span');
  msgBtn.append(makeIconEl(doc, 'send'), msgLabel);
  msgBtn.addEventListener('click', () => {
    if (currentAgentId) cb.onMessage(currentAgentId);
  }, { signal: sig });

  const mkHeadBtn = (action: string, icon: IconName, label: string, variant: 'ghost' | 'secondary', fn?: (id: string) => void): ImpButton | null => {
    if (!fn) return null;
    const b = doc.createElement('imp-button') as ImpButton;
    b.variant = variant;
    b.size = 'sm';
    b.dataset['action'] = action;
    b.append(makeIconEl(doc, icon), doc.createTextNode(label));
    b.addEventListener('click', () => { if (currentAgentId) fn(currentAgentId); }, { signal: sig });
    return b;
  };
  const modelBtn = mkHeadBtn('detail-change-model', 'edit', 'Change model', 'secondary', cb.onChangeModel);
  const editBtn = mkHeadBtn('edit-agent', 'edit', 'Edit', 'ghost', cb.onEdit);
  const delBtn = mkHeadBtn('delete-agent', 'trash', 'Delete', 'ghost', cb.onDelete);

  head.append(avatar, titles, msgBtn);
  if (modelBtn) { modelBtn.hidden = true; head.appendChild(modelBtn); }
  if (editBtn) head.appendChild(editBtn);
  if (delBtn) head.appendChild(delBtn);

  const attnBanner = doc.createElement('imp-callout') as ImpCallout;
  attnBanner.dataset['part'] = 'attention-banner';
  attnBanner.hidden = true;
  const attnText = doc.createElement('span');
  attnBanner.appendChild(attnText);

  const makeSection = (id: string, heading: string, partPrefix: string) => {
    const sec = doc.createElement('section');
    sec.className = 'swarm-agent-section';
    sec.dataset['section'] = id;
    sec.hidden = true;
    const hId = `swarm-ad-${uid}-${id}`;
    sec.setAttribute('aria-labelledby', hId);
    const hdr = doc.createElement('imp-stack') as ImpStack;
    hdr.className = 'swarm-agent-section-head';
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
    return { sec, count, empty, list };
  };

  const workingSec = makeSection('working-on', 'Working on', 'working');
  const activitySec = makeSection('recent-activity', 'Recent activity', 'activity');

  inner.append(nav, stateCard, head, attnBanner, workingSec.sec, activitySec.sec);
  scroll.appendChild(inner);

  const workingSlots = new Map<string, RowSlot>();
  const activitySlots = new Map<string, RowSlot>();

  const reconcileRows = (container: HTMLElement, slots: Map<string, RowSlot>, specs: readonly RowSpec[]): void => {
    const wanted = new Set<string>();
    for (let i = 0; i < specs.length; i++) {
      const sp = specs[i]!;
      wanted.add(sp.key);
      const nextSig = `${sp.kind}\0${sp.taskId ?? ''}\0${sp.title}\0${sp.subtitle}\0${sp.icon}\0${sp.badgeLabel}\0${sp.badgeTone}\0${sp.badgeDot ? 1 : 0}\0${sp.timeText}\0${sp.target ? 1 : 0}`;
      let slot = slots.get(sp.key);
      if (!slot) {
        const el = doc.createElement('imp-row') as ImpRow;
        el.dataset['key'] = sp.key;
        const iconEl = makeIconEl(doc, sp.icon);
        iconEl.dataset['slot'] = 'leading';
        const trail = doc.createElement('imp-stack') as ImpStack;
        trail.direction = 'row';
        trail.gap = '2';
        trail.align = 'center';
        trail.dataset['slot'] = 'trailing';
        const badgeEl = doc.createElement('imp-badge') as ImpBadge;
        badgeEl.size = 'sm';
        const timeEl = doc.createElement('span');
        timeEl.className = 'swarm-agent-num';
        trail.append(badgeEl, timeEl);
        el.append(iconEl, trail);
        const created: RowSlot = { el, iconEl, badgeEl, timeEl, sig: '', target: sp.target };
        el.addEventListener('imp-action', () => {
          if (created.target) cb.onOpenTarget(created.target);
        }, { signal: sig });
        slots.set(sp.key, created);
        slot = created;
      }
      slot.target = sp.target;
      if (slot.sig !== nextSig) {
        slot.sig = nextSig;
        slot.el.dataset['kind'] = sp.kind;
        if (sp.taskId) slot.el.dataset['taskId'] = sp.taskId;
        else delete slot.el.dataset['taskId'];
        if (sp.target?.threadId) slot.el.dataset['threadId'] = sp.target.threadId;
        else delete slot.el.dataset['threadId'];
        slot.el.interactive = sp.target !== null;
        slot.el.title = sp.title;
        slot.el.subtitle = sp.subtitle;
        slot.el.setAttribute('aria-label', [sp.title, sp.badgeLabel, sp.subtitle, sp.timeText].filter(Boolean).join(', '));
        slot.iconEl.name = sp.icon;
        slot.badgeEl.hidden = !sp.badgeLabel;
        if (sp.badgeLabel) {
          slot.badgeEl.variant = sp.badgeDot ? 'dot' : 'soft';
          slot.badgeEl.tone = sp.badgeTone;
          slot.badgeEl.textContent = sp.badgeLabel;
        }
        slot.timeEl.hidden = !sp.timeText;
        slot.timeEl.textContent = sp.timeText;
        slot.timeEl.title = sp.timeTitle;
      }
      const curAt = container.children[i];
      if (curAt !== slot.el) {
        container.insertBefore(slot.el, curAt ?? null);
      }
      // Keep native tooltip on truncated title/subtitle spans for visual-rubric compliance.
      const titleSpan = slot.el.querySelector<HTMLElement>('[data-part="title"]');
      if (titleSpan && titleSpan.title !== sp.title) titleSpan.title = sp.title;
      const subSpan = slot.el.querySelector<HTMLElement>('[data-part="subtitle"]');
      if (subSpan && subSpan.title !== sp.subtitle) subSpan.title = sp.subtitle;
    }
    for (const [k, slot] of slots) {
      if (!wanted.has(k)) {
        slot.el.remove();
        slots.delete(k);
      }
    }
  };

  let lastKey = '';
  let lastMetaSig = '';
  let lastCwdSig = '';
  let lastAttnSig = '';

  const update = (m: AgentDetailModel, nowMs: number): void => {
    const inShell = Boolean(scroll.closest('[data-widget="workbench.shell"]'));
    scroll.dataset['inShell'] = inShell ? 'true' : 'false';
    summary.direction = inShell ? 'row' : 'column';
    summary.align = inShell ? 'center' : 'stretch';
    summary.gap = inShell ? '2' : '1';
    const sameAgent = m.key === lastKey;
    const prevScrollTop = sameAgent ? scroll.scrollTop : 0;
    if (!sameAgent) {
      lastKey = m.key;
      lastMetaSig = '';
      lastCwdSig = '';
      lastAttnSig = '';
      workingSlots.clear();
      activitySlots.clear();
      workingSec.list.replaceChildren();
      activitySec.list.replaceChildren();
      scroll.scrollTop = 0;
    }

    currentAgentId = m.isPool ? `${ROLE_POOL_KEY_PREFIX}${m.role}` : m.id;
    scroll.dataset['agentId'] = m.id;
    scroll.dataset['state'] = m.kind === 'ready' ? m.state : m.kind;

    if (m.kind !== 'ready') {
      head.hidden = true;
      attnBanner.hidden = true;
      lastAttnSig = '';
      workingSec.sec.hidden = true;
      activitySec.sec.hidden = true;
      if (m.kind === 'loading') {
        nav.hidden = inShell;
        stateCard.hidden = true;
      } else {
        nav.hidden = true;
        stateCard.hidden = false;
        if (m.kind === 'offline') {
          stateCard.kind = 'offline';
          stateCard.icon = 'wifi-off';
          stateCard.title = 'Offline';
          stateCard.description = 'Agent details resume automatically when the connection returns.';
        } else {
          stateCard.kind = 'empty';
          stateCard.icon = 'bot';
          stateCard.title = 'Agent not found';
          stateCard.description = m.id
            ? `No agent or recorded activity matches @${m.id}.`
            : 'No agent matches this link.';
        }
      }
      return;
    }

    nav.hidden = inShell;
    nameEl.hidden = inShell;
    stateCard.hidden = true;
    head.hidden = false;
    workingSec.sec.hidden = false;
    activitySec.sec.hidden = false;

    if (avatar.name !== m.id) avatar.name = m.id;
    if (m.avatar && avatar.src !== m.avatar) avatar.src = m.avatar;
    else if (!m.avatar && avatar.src) avatar.src = '';
    if (avatar.status !== m.avatarStatus) avatar.status = m.avatarStatus;

    const handle = `@${m.id}`;
    if (nameEl.textContent !== handle) {
      nameEl.textContent = handle;
      nameEl.title = handle;
    }
    const badgeText = m.statusText || m.statusLabel;
    if (statusBadge.tone !== m.statusTone) statusBadge.tone = m.statusTone;
    if (statusBadge.textContent !== badgeText) statusBadge.textContent = badgeText;

    const isPool = m.isPool === true;
    const subTag = isPool
      ? (m.poolCommand
        ? (m.poolLifecycle === 'oneshot' ? 'Oneshot command pool' : 'Command pool')
        : (m.poolLifecycle === 'oneshot' ? 'Oneshot pool' : 'Ephemeral pool'))
      : (m.forkOf
        ? `Fork of @${m.forkOf}`
        : (m.retired ? 'Retired' : (m.historicalOnly ? 'Historical' : '')));
    retiredBadge.hidden = !subTag;
    if (subTag && retiredBadge.textContent !== subTag) retiredBadge.textContent = subTag;

    const msgText = `Message ${handle}`;
    if (msgLabel.textContent !== msgText) {
      msgLabel.textContent = msgText;
      msgBtn.setAttribute('aria-label', msgText);
    }
    msgBtn.hidden = m.historicalOnly || isPool;
    if (modelBtn) {
      modelBtn.hidden = !isPool || m.poolModelEditable === false || m.poolWritable === false;
    }
    if (editBtn) editBtn.hidden = m.historicalOnly || isPool;
    if (delBtn) delBtn.hidden = m.historicalOnly || isPool;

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
        attnText.textContent = m.attentionText;
      }
    }

    // Working on
    const wCount = m.workingOn.length;
    workingSec.count.textContent = wCount > 0 ? String(wCount) : '';
    workingSec.count.hidden = wCount === 0;
    workingSec.empty.hidden = wCount > 0;
    if (wCount === 0 && workingSec.empty.textContent !== m.workingEmptyText) {
      workingSec.empty.textContent = m.workingEmptyText;
    }
    workingSec.list.hidden = wCount === 0;
    reconcileRows(workingSec.list, workingSlots, m.workingOn.map((w) => ({
      key: w.key,
      kind: w.kind,
      taskId: w.taskId,
      title: w.title,
      subtitle: w.subtitle,
      icon: w.icon,
      badgeLabel: w.badgeLabel,
      badgeTone: w.badgeTone,
      badgeDot: false,
      timeText: '',
      timeTitle: '',
      target: w.target,
    })));

    // Recent activity
    const aCount = m.activity.length;
    activitySec.count.textContent = aCount > 0 ? String(aCount) : '';
    activitySec.count.hidden = aCount === 0;
    activitySec.empty.hidden = aCount > 0;
    if (aCount === 0 && activitySec.empty.textContent !== 'No recent activity yet.') {
      activitySec.empty.textContent = 'No recent activity yet.';
    }
    activitySec.list.hidden = aCount === 0;
    reconcileRows(activitySec.list, activitySlots, m.activity.map((a) => ({
      key: a.key,
      kind: a.kind,
      title: a.title,
      subtitle: a.subtitle,
      icon: a.icon,
      badgeLabel: a.badgeLabel,
      badgeTone: a.badgeTone,
      badgeDot: a.badgeDot,
      timeText: a.timestampMs !== null ? formatRelativeTime(a.timestampMs, { now: nowMs, style: 'short' }) : '',
      timeTitle: a.timestampMs !== null ? formatDate(a.timestampMs) : '',
      target: a.target,
    })));

    if (sameAgent && prevScrollTop > 0 && scroll.scrollTop !== prevScrollTop) {
      scroll.scrollTop = prevScrollTop;
    }
  };

  const focusHeading = (): void => {
    if (!head.hidden) {
      if (scroll.dataset['inShell'] === 'true') {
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

  const reset = (): void => {
    lastKey = '';
    currentAgentId = '';
    delete scroll.dataset['agentId'];
    delete scroll.dataset['state'];
  };

  return { element: scroll, update, focusHeading, reset };
}
