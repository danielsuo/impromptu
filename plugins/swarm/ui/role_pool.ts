// Generic role-pool wire parsers, detail projection, and roster row helpers for swarm.agents.

import type { NodeRecord } from '@imp/core/state.js';
import type { AvatarStatus, ImpAvatar } from '@imp/components/avatar.js';
import type { BadgeTone, ImpBadge } from '@imp/components/badge.js';
import type { ImpButton } from '@imp/components/button.js';
import type { ImpRow } from '@imp/components/row.js';
import type { ImpSelect } from '@imp/components/select.js';

import type {
  AgentActivityItem,
  AgentDetailModel,
  AgentDetailStatusLabel,
  AgentWorkItem,
} from './agent_detail.js';
import {
  type AgentState,
  type ClassifiedAgent,
  ROLE_POOL_KEY_PREFIX,
  type RolePoolBinding,
  type RolePoolLifecycle,
  type RolePoolScope,
  type RolePoolSnapshot,
  type RolePoolsSnapshot,
  type RoleRunOutcome,
  type RoleRunReceiptSummary,
  countActivePoolInstances,
  formatAgentRowTag,
  projectRolePoolRow,
  shortMessageId,
} from './graph.js';

/** Response payload returned by `POST /api/roles/pools/{role}/model`. */
export interface RolePoolMutationPayload {
  readonly role: string;
  readonly model: string;
  readonly updatedRoleModel: boolean;
  readonly updatedPoolModel: boolean;
  readonly updatedLegacyDefault: boolean;
  readonly pool: RolePoolSnapshot;
  readonly snapshot: RolePoolsSnapshot | null;
}

function isObj(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}
function asStr(v: unknown): string {
  return typeof v === 'string' ? v.trim() : '';
}
function asFiniteNum(v: unknown): number | null {
  return typeof v === 'number' && Number.isFinite(v) ? v : null;
}
function asStrList(v: unknown): string[] {
  return Array.isArray(v) ? v.map(asStr).filter(Boolean) : [];
}

const VALID_RUN_OUTCOMES: ReadonlySet<string> = new Set([
  'running', 'completed', 'handed_off', 'approved',
  'changes_requested', 'failed', 'interrupted', 'retired',
]);

function parseRoleRunReceipt(raw: unknown, fallbackRole: string): RoleRunReceiptSummary | null {
  if (!isObj(raw)) return null;
  const scopeId = asStr(raw['scope_id']);
  if (!scopeId) return null;
  const rawOutcome = asStr(raw['outcome']).toLowerCase();
  const outcome: RoleRunOutcome = VALID_RUN_OUTCOMES.has(rawOutcome)
    ? (rawOutcome as RoleRunOutcome)
    : 'completed';
  const scopeKind: RolePoolScope = asStr(raw['scope_kind']) === 'thread' ? 'thread' : 'task';
  return {
    role: asStr(raw['role']).toLowerCase() || fallbackRole,
    scopeKind,
    scopeId,
    scopeTitle: asStr(raw['scope_title']),
    threadId: asStr(raw['thread_id']),
    seat: Math.max(1, Math.floor(asFiniteNum(raw['seat']) ?? 1)),
    principal: asStr(raw['principal']).replace(/^agent:/i, ''),
    round: Math.max(1, Math.floor(asFiniteNum(raw['round']) ?? 1)),
    attempt: Math.max(1, Math.floor(asFiniteNum(raw['attempt']) ?? 1)),
    resumed: raw['resumed'] === true,
    sessionId: asStr(raw['session_id']),
    traceId: asStr(raw['trace_id']),
    model: asStr(raw['model']),
    startedAtMs: asFiniteNum(raw['started_at_ms']),
    finishedAtMs: asFiniteNum(raw['finished_at_ms']),
    outcome,
    summary: asStr(raw['summary']),
  };
}

/** Parses one non-standing `RolePoolSnapshot` entry from `GET /api/roles/pools`. */
export function parseRolePool(raw: unknown): RolePoolSnapshot | null {
  if (!isObj(raw)) return null;
  const role = asStr(raw['role']).toLowerCase();
  const rawLifecycle = asStr(raw['lifecycle']).toLowerCase();
  if (!role || (rawLifecycle !== 'scoped' && rawLifecycle !== 'oneshot')) return null;
  const lifecycle: RolePoolLifecycle = rawLifecycle;
  const scope: RolePoolScope = asStr(raw['scope']) === 'thread' ? 'thread' : 'task';
  const rawBinding = asStr(raw['binding']);
  const binding: RolePoolBinding = rawBinding === 'task_claim' || rawBinding === 'task_review'
    ? rawBinding
    : 'role';
  const activePrincipals = asStrList(raw['active_principals']).map((p) => p.replace(/^agent:/i, ''));
  const rawActive = asFiniteNum(raw['active_count']);
  const rawMax = asFiniteNum(raw['max_concurrent']);
  const effectiveModel = asStr(raw['effective_model']);
  const command = asStr(raw['command']);
  const configWritable = raw['config_writable'] === true;
  const configWritableReason = asStr(raw['config_writable_reason']);
  const modelEditable = typeof raw['model_editable'] === 'boolean'
    ? raw['model_editable']
    : (configWritable && !(command && !effectiveModel));
  const modelReadonlyReason = asStr(raw['model_readonly_reason'])
    || (!modelEditable ? configWritableReason : '');
  const latestRun = parseRoleRunReceipt(raw['latest_run'], role);
  return {
    role,
    lifecycle,
    scope,
    binding,
    activeCount: rawActive !== null ? Math.max(0, Math.floor(rawActive)) : activePrincipals.length,
    maxConcurrent: rawMax !== null && rawMax >= 1 ? Math.floor(rawMax) : 1,
    activePrincipals,
    effectiveModel,
    command,
    skills: asStrList(raw['skills']),
    tools: asStrList(raw['tools']),
    stack: asStrList(raw['stack']),
    plugins: asStrList(raw['plugins']),
    sandbox: asStr(raw['sandbox']),
    workspaceMode: asStr(raw['workspace_mode']) || 'none',
    readOnly: raw['read_only'] === true,
    paused: raw['paused'] === true,
    pauseReason: asStr(raw['pause_reason']),
    latestRun,
    traceId: asStr(raw['trace_id']) || latestRun?.traceId || '',
    configWritable,
    configWritableReason,
    modelEditable,
    modelReadonlyReason,
  };
}

/** Parses the full `GET /api/roles/pools` response payload. */
export function parseRolePools(raw: unknown): RolePoolsSnapshot {
  const obj = isObj(raw) ? raw : {};
  const pools: RolePoolSnapshot[] = [];
  if (Array.isArray(obj['pools'])) {
    for (const item of obj['pools']) {
      const parsed = parseRolePool(item);
      if (parsed) pools.push(parsed);
    }
  }
  return {
    enabled: obj['enabled'] === true,
    disabledReason: asStr(obj['disabled_reason']),
    pools,
    paused: obj['paused'] === true,
    pauseReason: asStr(obj['pause_reason']),
    pausedAtMs: asFiniteNum(obj['paused_at_ms']),
    pausedByExternalOverride: obj['paused_by_external_override'] === true,
    configWritable: obj['config_writable'] === true,
    configWritableReason: asStr(obj['config_writable_reason']),
  };
}

/** Parses a `POST /api/roles/pools/{role}/model` response payload. */
export function parseRolePoolMutation(raw: unknown, role: string, model: string): RolePoolMutationPayload {
  const o = isObj(raw) ? raw : {};
  const normRole = asStr(o['role']).toLowerCase() || role.trim().toLowerCase();
  const parsedPool = parseRolePool(o['pool']);
  if (!parsedPool) throw new Error(`Invalid role pool snapshot in response for '${normRole}'.`);
  return {
    role: normRole,
    model: asStr(o['model']) || model,
    updatedRoleModel: o['updated_role_model'] === true,
    updatedPoolModel: o['updated_pool_model'] === true,
    updatedLegacyDefault: o['updated_legacy_default'] === true,
    pool: parsedPool,
    snapshot: isObj(o['snapshot']) ? parseRolePools(o['snapshot']) : null,
  };
}

/** Parses an explicit `pool:<role>` detail key into its normalized lowercase role name, or `null`. */
export function parsePoolDetailKey(raw: string): string | null {
  const s = raw.trim().replace(/^@+/, '').trim();
  if (!s.toLowerCase().startsWith(ROLE_POOL_KEY_PREFIX)) return null;
  const role = s.slice(ROLE_POOL_KEY_PREFIX.length).trim().replace(/^@+/, '').toLowerCase();
  return role || null;
}

const RUN_OUTCOME_BADGE: Readonly<Record<RoleRunOutcome, { readonly label: string; readonly tone: BadgeTone }>> = {
  running: { label: 'Running', tone: 'ok' },
  completed: { label: 'Completed', tone: 'neutral' },
  handed_off: { label: 'Handed off', tone: 'neutral' },
  approved: { label: 'Approved', tone: 'ok' },
  changes_requested: { label: 'Changes', tone: 'warn' },
  failed: { label: 'Failed', tone: 'danger' },
  interrupted: { label: 'Interrupted', tone: 'warn' },
  retired: { label: 'Retired', tone: 'neutral' },
};

/** Projects an `AgentDetailModel` for a synthetic `pool:<role>` ephemeral pool entry. */
export function projectRolePoolDetail(
  pool: RolePoolSnapshot,
  snapshot: RolePoolsSnapshot,
  agents: readonly ClassifiedAgent[],
  actorsComplete: boolean,
  knownActorIds: ReadonlySet<string> | undefined,
  helpers: {
    readonly cleanPreview: (raw: string, max?: number) => string;
    readonly statusBadge: (state: AgentState) => { readonly label: AgentDetailStatusLabel; readonly tone: BadgeTone };
    readonly avatarStatus: Readonly<Record<AgentState, AvatarStatus>>;
  },
): AgentDetailModel {
  const countOpts = {
    actorsComplete,
    ...(knownActorIds ? { knownActorIds } : {}),
  };
  const row = projectRolePoolRow(pool, agents, { ...countOpts, pausedAtMs: snapshot.pausedAtMs })!;
  const max = Number.isFinite(pool.maxConcurrent) && pool.maxConcurrent >= 1
    ? Math.floor(pool.maxConcurrent)
    : 1;
  const { activeAgents, activeCount } = countActivePoolInstances(pool, agents, countOpts);
  const workingOn: AgentWorkItem[] = activeAgents.map((w) => ({
    key: `pool-instance:${w.id}`,
    kind: 'live-work',
    taskId: null,
    title: `@${w.id}`,
    subtitle: [w.activeForm || w.workingOn || w.activitySummary, w.model].filter(Boolean).join(' · '),
    status: w.state,
    badgeLabel: w.stateLabel,
    badgeTone: w.state === 'working' ? 'ok' : (w.attention ? 'warn' : 'neutral'),
    icon: 'bot',
    updatedAt: w.lastActiveMs ?? 0,
    target: w.activeThreadId
      ? { threadId: w.activeThreadId }
      : (w.activeMessageId ? { focusId: w.activeMessageId } : null),
  }));
  const activity: AgentActivityItem[] = [];
  if (pool.paused) {
    activity.push({
      key: 'pool-circuit',
      kind: 'live',
      title: `Dispatch paused: ${row.attentionReason}`,
      subtitle: snapshot.pausedByExternalOverride ? 'External pause override' : 'Circuit breaker open',
      badgeLabel: 'Paused',
      badgeTone: 'warn',
      badgeDot: true,
      icon: 'alert-triangle',
      timestampMs: snapshot.pausedAtMs,
      target: null,
    });
  }
  const lr = pool.latestRun;
  if (lr) {
    const traceId = (pool.traceId || lr.traceId).trim();
    const ob = RUN_OUTCOME_BADGE[lr.outcome];
    activity.push({
      key: `pool-run:${lr.scopeId}:${lr.round}:${lr.attempt}:${traceId}`,
      kind: 'completed-task',
      title: lr.scopeTitle || lr.scopeId,
      subtitle: [
        lr.principal ? `@${lr.principal}` : '',
        lr.round > 1 ? `round ${lr.round}` : (lr.attempt > 1 ? `attempt ${lr.attempt}` : ''),
        lr.resumed ? 'resumed' : '',
        traceId ? `trace ${traceId}` : '',
        lr.summary ? helpers.cleanPreview(lr.summary, 120) : '',
      ].filter(Boolean).join(' · '),
      badgeLabel: ob.label,
      badgeTone: ob.tone,
      badgeDot: lr.outcome === 'running',
      icon: 'terminal',
      timestampMs: lr.finishedAtMs ?? lr.startedAtMs,
      target: lr.threadId ? { threadId: lr.threadId } : null,
    });
  }
  const specParts: string[] = [];
  if (pool.command) specParts.push(`cmd: ${pool.command}`);
  if (pool.skills.length > 0) specParts.push(`skills: ${pool.skills.join(', ')}`);
  if (pool.stack.length > 0) specParts.push(`stack: ${pool.stack.join(', ')}`);
  if (pool.tools.length > 0) specParts.push(`tools: ${pool.tools.join(', ')}`);
  const specLine = specParts.join(' · ');
  const badge = helpers.statusBadge(row.state);
  const idleHint = pool.lifecycle === 'oneshot'
    ? `Spawns a fresh ${row.role} instance per ${pool.scope} wake and retires on exit.`
    : `Spawns automatically per ${pool.scope} and retires when done.`;
  return {
    kind: 'ready',
    key: row.nodeId,
    id: row.id,
    state: row.state,
    statusLabel: badge.label,
    statusText: row.stateLabel,
    statusTone: badge.tone,
    avatarStatus: helpers.avatarStatus[row.state],
    avatar: '',
    retired: false,
    historicalOnly: false,
    isPool: true,
    poolLifecycle: pool.lifecycle,
    ...(pool.command ? { poolCommand: pool.command } : {}),
    poolWritable: pool.configWritable,
    poolModelEditable: pool.modelEditable,
    ...(row.poolReadonlyReason ? { poolReadonlyReason: row.poolReadonlyReason } : {}),
    role: row.role,
    model: row.model,
    host: '',
    workspace: `${pool.lifecycle} · ${pool.scope}`,
    cwd: specLine,
    cwdCompact: specLine,
    lastSeenMs: row.lastActiveMs,
    attentionText: pool.paused ? `Dispatch paused — ${row.attentionReason}` : '',
    attentionTone: 'warning',
    workingOn,
    workingEmptyText: pool.paused
      ? `Dispatch paused — ${activeCount}/${max} ephemeral ${row.role} slots active.`
      : (activeCount > 0
        ? `Working — ${activeCount}/${max} ephemeral ${row.role} slots active.`
        : `Idle — 0/${max} ephemeral ${row.role} slots active. ${idleHint}`),
    activity,
  };
}

/** Stamps `data-pool` / `data-pool-role` (and optionally `data-fork-of`) onto a roster element. */
export function applyPoolDataset(el: HTMLElement, row: ClassifiedAgent, includeFork = false): void {
  if (row.isPool) {
    el.dataset['pool'] = 'true';
    el.dataset['poolRole'] = row.role;
  }
  if (includeFork) {
    if (row.forkOf) el.dataset['forkOf'] = row.forkOf;
    else delete el.dataset['forkOf'];
  }
}

/** Merges a `POST /api/roles/pools/{role}/model` result into the current cached snapshot. */
export function mergeRolePoolMutation(
  cur: RolePoolsSnapshot | null,
  payload: RolePoolMutationPayload,
): RolePoolsSnapshot | null {
  if (payload.snapshot) return payload.snapshot;
  if (!cur) return null;
  return { ...cur, pools: cur.pools.map((p) => (p.role === payload.pool.role ? payload.pool : p)) };
}

/** Resolves an agent or `pool:<role>` key without colliding same-named actors and pools. */
export function resolveRosterRow(
  agentId: string,
  all: readonly ClassifiedAgent[],
  poolRows: readonly ClassifiedAgent[],
  keyOf: (id: string) => string,
): ClassifiedAgent | null {
  const poolRole = parsePoolDetailKey(agentId);
  if (poolRole) return poolRows.find((p) => p.role.toLowerCase() === poolRole) ?? null;
  const trimmed = agentId.trim();
  const isExplicitActor = /^agent:/i.test(trimmed);
  const key = keyOf(trimmed);
  if (!key) return null;
  const live = all.find((a) => keyOf(a.id) === key || keyOf(a.nodeId) === key) ?? null;
  if (live || isExplicitActor) return live;
  return poolRows.find((p) => p.role.toLowerCase() === key) ?? null;
}

/** Finds the roster element to restore focus onto after closing Agent Detail. */
export function findRosterFocusTarget(wrap: HTMLElement, targetId: string): HTMLElement | null {
  const esc = (s: string): string => (typeof CSS !== 'undefined' && typeof CSS.escape === 'function' ? CSS.escape(s) : s);
  const poolRole = parsePoolDetailKey(targetId);
  const attr = poolRole ? `data-pool-role="${esc(poolRole)}"` : `data-agent-id="${esc(targetId)}"`;
  return wrap.querySelector<HTMLElement>(
    `.swarm-agent-row[${attr}], [data-action="agent-menu"][${attr}]`,
  );
}

interface IndexedTask {
  readonly id: string;
  readonly status: string;
  readonly title: string;
  readonly activeForm: string;
  readonly updatedAt: number;
}

/** Indexed active (non-done) Store tasks for resolving live roster work summaries. */
export interface AgentTaskIndex {
  readonly byId: ReadonlyMap<string, IndexedTask>;
  readonly byAgent: ReadonlyMap<string, IndexedTask>;
}

/** Resolved active task summary for a single roster agent row. */
export interface AgentTaskWork {
  readonly taskId: string;
  readonly label: string;
}

const DONE_TASK_STATUSES = new Set(['done', 'completed', 'closed']);
const oneLine = (raw: string): string => raw.replace(/\s+/g, ' ').trim();
const normActor = (raw: unknown): string => asStr(raw).replace(/^@+/, '').replace(/^agent:/i, '').trim().toLowerCase();

/** Indexes open Store tasks by task ID and active assignee/dispatched worker (ignoring creator `node.owner`). */
export function indexAgentTasks(
  actorNodes: readonly NodeRecord[],
  taskNodes: readonly NodeRecord[],
): AgentTaskIndex {
  const byId = new Map<string, IndexedTask>();
  const byAgent = new Map<string, IndexedTask>();
  const activeAssignees: Array<{ readonly task: IndexedTask; readonly actors: readonly string[] }> = [];
  for (const n of taskNodes) {
    if (n.deleted || !n.tags.includes('task') || n.tags.includes('message')) continue;
    const b = n.body;
    const status = (asStr(b['status']) || n.tags.find((t) => t.startsWith('status:'))?.slice(7) || 'todo').trim().toLowerCase();
    if (DONE_TASK_STATUSES.has(status)) continue;
    const updatedAt = asFiniteNum(b['updated_at_ms'] ?? b['active_form_at_ms']) ?? n.updated_at;
    const task: IndexedTask = {
      id: n.id,
      status,
      title: oneLine(asStr(b['title'])),
      activeForm: oneLine(asStr(b['active_form'] ?? b['activeForm'])),
      updatedAt,
    };
    byId.set(n.id, task);
    if (status === 'in_progress' || status === 'blocked') {
      const actors = [normActor(b['dispatched_worker']), normActor(b['owner'])].filter(Boolean);
      if (actors.length > 0) activeAssignees.push({ task, actors });
    }
  }
  if (byId.size === 0) return { byId, byAgent };
  for (const actor of actorNodes) {
    if (actor.deleted) continue;
    const key = normActor(actor.id);
    if (!key) continue;
    const meta = isObj(actor.body['meta']) ? actor.body['meta'] : null;
    const taskId = asStr(meta?.['task_id'])
      || asStr(meta?.['ephemeral_for'])
      || (actor.tags.find((t) => t.startsWith('ephemeral_for:'))?.slice('ephemeral_for:'.length).trim() ?? '');
    const hit = taskId ? byId.get(taskId) : undefined;
    if (hit) byAgent.set(key, hit);
  }
  for (const { task, actors } of activeAssignees) {
    for (const cand of actors) {
      const prev = byAgent.get(cand);
      if (!prev || task.updatedAt > prev.updatedAt) byAgent.set(cand, task);
    }
  }
  return { byId, byAgent };
}

/** Resolves a concise `task-id · summary` label for `row`, or `null` when no open task applies. */
export function resolveAgentTaskWork(row: ClassifiedAgent, index: AgentTaskIndex): AgentTaskWork | null {
  if (row.isPool || index.byId.size === 0) return null;
  const hit = (row.workingOn ? index.byId.get(row.workingOn) : undefined)
    ?? index.byAgent.get(row.id.toLowerCase());
  if (!hit) return null;
  const summary = (row.role.toLowerCase() !== 'reviewer' ? hit.activeForm : '') || hit.title;
  return { taskId: hit.id, label: summary ? `${hit.id} · ${summary}` : hit.id };
}

/** Formats the concise `type` attribute (role or pool/fork lifecycle tag) shown on row line 1. */
export function formatAgentType(row: ClassifiedAgent): { readonly label: string; readonly title: string } | null {
  const tag = formatAgentRowTag(row);
  if (row.isPool) return tag;
  if (tag) {
    const label = row.role && row.role.toLowerCase() !== (row.forkOf ?? '').toLowerCase()
      ? `${row.role} · ${tag.label}`
      : tag.label;
    return { label, title: tag.title };
  }
  if (!row.role) return null;
  return { label: row.role, title: row.role };
}

/** Formats the accessible label and tooltip carried by the row's leading status avatar. */
export function formatAgentStatusAria(row: ClassifiedAgent): { readonly ariaLabel: string; readonly title: string } {
  const detail = row.attention && row.attentionReason && !row.stateLabel.includes(row.attentionReason)
    ? `${row.stateLabel} — ${row.attentionReason}`
    : row.stateLabel;
  return { ariaLabel: `@${row.id}, ${detail}`, title: detail };
}

/** Computed content for line 2 (full-width current work summary or muted `Idle`). */
export interface AgentWorkLine {
  readonly text: string;
  readonly title: string;
  readonly idle: boolean;
  readonly hasLink: boolean;
  readonly attention: boolean;
}

/** Computes line 2's single-line work summary, falling back to `Idle` when the agent has no active work. */
export function formatAgentWorkLine(row: ClassifiedAgent, taskWork?: AgentTaskWork | null): AgentWorkLine {
  const withTrace = (base: string): string => (
    row.poolTraceId && !base.includes(row.poolTraceId) ? `${base} (trace_id: ${row.poolTraceId})` : base
  );
  if (row.isPool) {
    if (row.attention) {
      const text = row.attentionReason
        ? `${row.stateLabel} · ${row.attentionReason}`
        : (row.activitySummary || row.stateLabel);
      const tip = row.activitySummary ? `${row.stateLabel} — ${row.activitySummary}` : text;
      return { text, title: withTrace(tip), idle: false, hasLink: false, attention: true };
    }
    if (row.state === 'working') {
      const ratio = /(\d+\/\d+)/.exec(row.stateLabel)?.[1] ?? '';
      const slots = ratio ? `${ratio} active` : '';
      const detail = row.activitySummary && !/ephemeral slots active$/.test(row.activitySummary)
        ? row.activitySummary
        : '';
      const text = [slots, detail].filter(Boolean).join(' · ') || row.activitySummary || row.stateLabel;
      return {
        text,
        title: withTrace(text),
        idle: false,
        hasLink: Boolean(row.activeThreadId || row.activeMessageId),
        attention: false,
      };
    }
    const tip = [row.stateLabel, row.activitySummary].filter(Boolean).join(' · ') || 'Idle';
    return { text: 'Idle', title: withTrace(tip), idle: true, hasLink: false, attention: false };
  }

  const active = row.state === 'working' || row.attention;
  const matchedTask = taskWork && row.workingOn && row.workingOn === taskWork.taskId ? taskWork.label : '';
  const explicitWork = row.state === 'offline'
    ? ''
    : (row.activeForm || matchedTask || row.workingOn || (active ? (taskWork?.label ?? '') : ''));
  const work = explicitWork || (row.state === 'working' ? row.activitySummary : '');
  const reason = row.attention ? row.attentionReason : '';
  const threadTag = row.state === 'working' && row.activeThreadId ? `#${shortMessageId(row.activeThreadId)}` : '';
  const text = reason && work && !work.includes(reason)
    ? `${reason} · ${work}`
    : (reason || work || threadTag);
  if (!text) {
    return { text: 'Idle', title: 'Idle', idle: true, hasLink: false, attention: false };
  }
  const hasLink = Boolean((row.activeThreadId || row.activeMessageId) && (active || Boolean(explicitWork)));
  return { text, title: text, idle: false, hasLink, attention: Boolean(reason) };
}

/** Persistent DOM handle for a single 3-column, 2-line `<imp-row>` patched in place across SSE updates. */
export interface AgentRowHandle {
  readonly el: ImpRow;
  readonly avatarWrap: HTMLSpanElement;
  readonly avatar: ImpAvatar;
  readonly idEl: HTMLSpanElement;
  readonly typeEl: ImpBadge;
  readonly modelEl: HTMLDivElement;
  readonly workEl: HTMLDivElement;
  readonly workTextEl: HTMLSpanElement;
  readonly workLinkEl: HTMLButtonElement;
  readonly menuBtn: ImpButton;
  sig: string;
  modelSig: string;
  pendingModelSync: boolean;
}

/** Render options passed when patching a unified 3-column, 2-line agent row. */
export interface AgentRowPatchOptions {
  readonly avatarStatus: Readonly<Record<AgentState, AvatarStatus>>;
  readonly interactive: boolean;
  readonly catalogKey: string;
  readonly taskWork: AgentTaskWork | null;
  readonly signal: AbortSignal;
  readonly buildModelControls: (row: ClassifiedAgent) => readonly HTMLElement[];
  readonly onDeferredModelSync: () => void;
}

/** Creates the reusable 3-column, 2-line `<imp-row>` skeleton (avatar | attrs + work | `⋯` menu). */
export function createAgentRow(
  doc: Document,
  signal: AbortSignal,
  menuBtn: ImpButton,
  onJumpChat: () => void,
): AgentRowHandle {
  const el = doc.createElement('imp-row') as ImpRow;
  el.className = 'swarm-agent-row';
  el.interactive = true;

  // Wrapper owns the accessible status label because ImpAvatar._sync() overwrites its own aria-label.
  const avatarWrap = doc.createElement('span');
  avatarWrap.className = 'swarm-agent-avatar';
  avatarWrap.dataset['slot'] = 'leading';
  avatarWrap.setAttribute('role', 'img');
  const avatar = doc.createElement('imp-avatar') as ImpAvatar;
  avatar.size = 'md';
  avatar.setAttribute('aria-hidden', 'true');
  avatarWrap.appendChild(avatar);

  const main = doc.createElement('div');
  main.className = 'swarm-agent-main';

  const attrs = doc.createElement('div');
  attrs.className = 'swarm-agent-attrs';
  const idEl = doc.createElement('span');
  idEl.className = 'swarm-agent-id';
  const typeEl = doc.createElement('imp-badge') as ImpBadge;
  typeEl.className = 'swarm-agent-type';
  typeEl.size = 'sm';
  typeEl.tone = 'neutral';
  const modelEl = doc.createElement('div');
  modelEl.className = 'swarm-agent-model';
  attrs.append(idEl, typeEl, modelEl);

  const workEl = doc.createElement('div');
  workEl.className = 'swarm-agent-work';
  const workTextEl = doc.createElement('span');
  workTextEl.className = 'swarm-agent-work-text';
  const workLinkEl = doc.createElement('button');
  workLinkEl.type = 'button';
  workLinkEl.className = 'swarm-agent-link swarm-agent-activity-link';
  workLinkEl.dataset['action'] = 'jump-agent-chat';
  workLinkEl.addEventListener('click', (ev) => { ev.stopPropagation(); onJumpChat(); }, { signal });
  workLinkEl.addEventListener('dblclick', (ev) => { ev.stopPropagation(); }, { signal });
  workLinkEl.addEventListener('keydown', (ev) => {
    if (ev.key === 'Enter' || ev.key === ' ') ev.stopPropagation();
  }, { signal });
  workEl.appendChild(workTextEl);

  main.append(attrs, workEl);

  const trail = doc.createElement('div');
  trail.className = 'swarm-agent-row-actions';
  trail.dataset['slot'] = 'trailing';
  trail.appendChild(menuBtn);

  el.append(avatarWrap, main, trail);
  return {
    el, avatarWrap, avatar, idEl, typeEl, modelEl, workEl, workTextEl, workLinkEl, menuBtn,
    sig: '', modelSig: '', pendingModelSync: false,
  };
}

/** Patches a mounted `AgentRowHandle` in place without detaching the row, `⋯` button, or an open model select. */
export function patchAgentRow(
  handle: AgentRowHandle,
  row: ClassifiedAgent,
  opts: AgentRowPatchOptions,
): void {
  const typeInfo = formatAgentType(row);
  const statusInfo = formatAgentStatusAria(row);
  const work = formatAgentWorkLine(row, opts.taskWork);
  const avStatus = opts.avatarStatus[row.state];
  const modelSig = [
    opts.interactive ? '1' : '0',
    opts.interactive ? opts.catalogKey : '',
    row.model,
    row.poolRisk ?? '',
    row.poolCommand ?? '',
    row.poolModelEditable === false ? '0' : '1',
    row.poolWritable === false ? '0' : '1',
    row.poolReadonlyReason ?? '',
  ].join('\x01');
  const nextSig = [
    row.id, row.role, row.isPool ? '1' : '0', row.state, row.avatar, avStatus, row.forkOf ?? '',
    statusInfo.ariaLabel, typeInfo?.label ?? '', typeInfo?.title ?? '',
    work.text, work.title, work.idle ? '1' : '0', work.hasLink ? '1' : '0', work.attention ? '1' : '0',
    row.poolTraceId ?? '', modelSig,
  ].join('\x00');
  if (handle.sig === nextSig && handle.modelSig === modelSig) return;
  handle.sig = nextSig;

  const { el, avatarWrap, avatar, idEl, typeEl, modelEl, workEl, workTextEl, workLinkEl } = handle;
  el.dataset['agentId'] = row.id;
  el.dataset['state'] = row.state;
  applyPoolDataset(el, row, true);

  avatarWrap.dataset['state'] = row.state;
  avatarWrap.setAttribute('aria-label', statusInfo.ariaLabel);
  avatarWrap.title = statusInfo.title;
  if (avatar.name !== row.id) avatar.name = row.id;
  if (avatar.src !== row.avatar) avatar.src = row.avatar;
  if (avatar.status !== avStatus) avatar.status = avStatus;

  const idText = `@${row.id}`;
  if (idEl.textContent !== idText) idEl.textContent = idText;
  idEl.title = idText;

  if (typeInfo) {
    const rk = row.isPool ? '' : row.role.toLowerCase();
    const nextTone = rk.includes('lead') ? 'accent' : (rk.includes('review') ? 'info' : 'neutral');
    typeEl.hidden = false;
    if (typeEl.tone !== nextTone) typeEl.tone = nextTone;
    if (typeEl.textContent !== typeInfo.label) typeEl.textContent = typeInfo.label;
    typeEl.title = typeInfo.title;
  } else {
    typeEl.hidden = true;
    if (typeEl.tone !== 'neutral') typeEl.tone = 'neutral';
    typeEl.textContent = '';
    typeEl.removeAttribute('title');
  }

  if (handle.modelSig !== modelSig) {
    const openSel = modelEl.querySelector<ImpSelect>('imp-select[open]');
    if (openSel && opts.interactive) {
      if (!handle.pendingModelSync) {
        handle.pendingModelSync = true;
        const onOpenChange = (ev: Event): void => {
          if ((ev as CustomEvent<{ open?: boolean }>).detail?.open || openSel.open) return;
          openSel.removeEventListener('imp-open-change', onOpenChange);
          handle.pendingModelSync = false;
          if (!opts.signal.aborted) opts.onDeferredModelSync();
        };
        openSel.addEventListener('imp-open-change', onOpenChange, { signal: opts.signal });
      }
    } else {
      handle.pendingModelSync = false;
      const doc = el.ownerDocument;
      const ae = doc.activeElement;
      const hadQuotaFocus = Boolean(ae && modelEl.contains(ae) && ae.closest('[data-action="open-model-quota"]'));
      const hadModelFocus = Boolean(ae && modelEl.contains(ae));
      handle.modelSig = modelSig;
      if (opts.interactive) {
        const controls = opts.buildModelControls(row);
        modelEl.replaceChildren(...controls);
        modelEl.hidden = controls.length === 0;
        if (hadModelFocus) {
          const nextFocus = (hadQuotaFocus ? modelEl.querySelector<HTMLElement>('[data-action="open-model-quota"]') : null)
            ?? modelEl.querySelector<HTMLElement>('.imp-select-trigger:not(:disabled)');
          nextFocus?.focus({ preventScroll: true });
        }
      } else {
        const label = row.model || (row.isPool ? (row.poolCommand ?? '') : '');
        if (label) {
          let span = modelEl.firstElementChild instanceof HTMLSpanElement && modelEl.childElementCount === 1
            ? modelEl.firstElementChild
            : null;
          if (!span) {
            span = doc.createElement('span');
            span.className = 'swarm-agent-model-text';
            modelEl.replaceChildren(span);
          }
          span.textContent = label;
          span.title = label;
          modelEl.hidden = false;
        } else {
          modelEl.replaceChildren();
          modelEl.hidden = true;
        }
      }
    }
  }
  idEl.toggleAttribute('data-solo', Boolean(typeEl.hidden && modelEl.hidden));

  workEl.dataset['idle'] = work.idle ? 'true' : 'false';
  workEl.toggleAttribute('data-attention', work.attention);
  const useLink = opts.interactive && work.hasLink;
  const activeWorkEl = useLink ? workLinkEl : workTextEl;
  const inactiveWorkEl = useLink ? workTextEl : workLinkEl;
  if (activeWorkEl.textContent !== work.text) activeWorkEl.textContent = work.text;
  activeWorkEl.title = work.title;
  workLinkEl.dataset['agentId'] = row.id;
  if (row.poolTraceId) activeWorkEl.dataset['traceId'] = row.poolTraceId;
  else delete activeWorkEl.dataset['traceId'];
  delete inactiveWorkEl.dataset['traceId'];
  if (activeWorkEl.parentElement !== workEl) workEl.replaceChildren(activeWorkEl);
}
