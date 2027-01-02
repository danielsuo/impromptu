// Generic role-pool wire parsers, detail projection, and roster row helpers for swarm.agents.

import type { EdgeRecord, NodeRecord } from '@imp/core/state.js';
import type { AvatarStatus, ImpAvatar } from '@imp/components/avatar.js';
import type { BadgeTone, ImpBadge } from '@imp/components/badge.js';
import type { ImpButton } from '@imp/components/button.js';
import type { ImpRow } from '@imp/components/row.js';
import type { ImpSelect } from '@imp/components/select.js';

import type {
  AgentActivityItem,
  AgentDetailModel,
  AgentDetailStatusLabel,
  AgentNavTarget,
  AgentWorkItem,
} from './agent_detail.js';
import {
  enrichHumanDetail,
  enrichPoolDetail,
  makeMessageTarget,
  parseDetailTs as parseTs,
  readTagValue as tagValue,
} from './agent_detail_rows.js';
import {
  type AgentActiveThread,
  type AgentState,
  type ClassifiedAgent,
  EDGE_DERIVED_FROM,
  type GraphMessage,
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
  isGenericHumanHandle,
  normalizeUserHandle,
  projectRolePoolRow,
  shortMessageId,
} from './graph.js';
import {
  cleanStr as asStr,
  cleanStrList as asStrList,
  indexUnresolvedDeps,
  isRec as isObj,
  resolveTaskWorkLine,
  stripNodeRef,
} from './task_blocker.js';
import {
  type AgentLinkOptions,
  type ProfileResolveContext,
  agentProfileHref,
  bindButtonRole,
  formatAgentHandle,
  setMentionText,
  stripAgentPrincipal,
} from './tokens.js';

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

function asFiniteNum(v: unknown): number | null {
  return typeof v === 'number' && Number.isFinite(v) ? v : null;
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
    ...(raw['stopped'] === true ? { stopped: true } : {}),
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
    ...(obj['canary_circuit_open'] === true ? { canaryCircuitOpen: true } : {}),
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
  const stopped = pool.stopped === true;
  if (pool.paused && !stopped) {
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
        lr.principal ? formatAgentHandle(lr.principal) : '',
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
  return enrichPoolDetail({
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
    attentionText: pool.paused && !stopped ? `Dispatch paused — ${row.attentionReason}` : '',
    attentionTone: 'warning',
    workingOn,
    workingEmptyText: stopped
      ? `Stopped — ${activeCount}/${max} ephemeral ${row.role} slots active.`
      : (pool.paused
        ? `Dispatch paused — ${activeCount}/${max} ephemeral ${row.role} slots active.`
        : (activeCount > 0
          ? `Working — ${activeCount}/${max} ephemeral ${row.role} slots active.`
          : `Idle — 0/${max} ephemeral ${row.role} slots active. ${idleHint}`)),
    activity,
  }, pool, snapshot, activeAgents);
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
      activeForm: oneLine(resolveTaskWorkLine(n, status)),
      updatedAt,
    };
    byId.set(n.id, task);
    if (status === 'in_progress' || status === 'blocked') {
      const actors = [
        normActor(b['dispatched_worker']),
        ...asStrList(b['dispatched_workers']).map(normActor),
        normActor(b['owner']),
      ].filter(Boolean);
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
export function formatAgentWorkLine(
  row: ClassifiedAgent,
  taskWork?: AgentTaskWork | null,
  activeThread?: AgentActiveThread | null,
): AgentWorkLine {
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
    const text = row.activeForm || (row.state === 'offline' ? row.stateLabel : 'Idle');
    return { text, title: withTrace(tip), idle: text === 'Idle', hasLink: false, attention: false };
  }

  const active = row.state === 'working' || row.attention;
  const matchedTask = taskWork && row.workingOn && row.workingOn === taskWork.taskId ? taskWork.label : '';
  const loadedThread = activeThread?.loaded ? activeThread.text : '';
  const explicitWork = row.state === 'offline'
    ? ''
    : (row.activeForm || matchedTask || loadedThread || row.workingOn || (active ? (taskWork?.label ?? '') : ''));
  const work = explicitWork || (row.state === 'working' ? (activeThread?.text || row.activitySummary) : '');
  const reason = row.attention ? row.attentionReason : '';
  const threadTag = row.state === 'working' && row.activeThreadId ? `#${shortMessageId(row.activeThreadId)}` : '';
  const text = reason && work && !work.includes(reason)
    ? `${reason} · ${work}`
    : (reason || work || threadTag);
  if (!text) {
    const t = row.state === 'offline' && row.stateLabel && row.stateLabel !== 'Offline'
      ? (row.activitySummary || row.stateLabel) : '';
    return { text: t || 'Idle', title: t || 'Idle', idle: !t, hasLink: false, attention: false };
  }
  const hasLink = Boolean((activeThread || row.activeThreadId || row.activeMessageId) && (active || Boolean(explicitWork)));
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
  readonly workLinkEl: HTMLElement;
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
  readonly activeThread?: AgentActiveThread | null;
  readonly signal: AbortSignal;
  readonly buildModelControls: (row: ClassifiedAgent) => readonly HTMLElement[];
  readonly onDeferredModelSync: () => void;
  readonly onOpenAgent?: (handle: string) => void;
  readonly onOpenHuman?: (handle: string) => void;
  readonly getProfileContext?: () => ProfileResolveContext | undefined;
}

/** Creates the reusable 3-column, 2-line `<imp-row>` skeleton (avatar | attrs + work | `⋯` menu). */
export function createAgentRow(
  doc: Document,
  signal: AbortSignal,
  menuBtn: ImpButton,
  onJumpChat?: () => void,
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
  const workLinkEl = doc.createElement('span');
  workLinkEl.className = 'swarm-agent-link swarm-agent-activity-link';
  workLinkEl.dataset['action'] = 'jump-agent-chat';
  if (onJumpChat) {
    bindButtonRole(workLinkEl, onJumpChat, true, signal);
    workLinkEl.addEventListener('dblclick', (ev) => { ev.stopPropagation(); }, { signal });
  } else {
    workLinkEl.setAttribute('role', 'button');
    workLinkEl.tabIndex = 0;
  }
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
  const work = formatAgentWorkLine(row, opts.taskWork, opts.activeThread);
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

  const agentLinkOpts: AgentLinkOptions = { onOpenAgent: opts.onOpenAgent, signal: opts.signal, forceAgent: true };
  const workLinkOpts: AgentLinkOptions = opts;

  const idText = `@${row.id}`;
  setMentionText(idEl, idText, row.isPool && opts.onOpenAgent
    ? { onOpenAgent: () => opts.onOpenAgent!(row.nodeId), signal: opts.signal, forceAgent: true }
    : agentLinkOpts);
  if (row.isPool) {
    const idAnchor = idEl.firstElementChild;
    const poolHref = agentProfileHref(row.nodeId);
    if (idAnchor && idAnchor.getAttribute('href') !== poolHref) idAnchor.setAttribute('href', poolHref);
  }
  idEl.title = idText;

  if (typeInfo) {
    const rk = row.isPool ? '' : row.role.toLowerCase();
    const nextTone = rk.includes('lead') ? 'accent' : (rk.includes('review') ? 'info' : 'neutral');
    typeEl.hidden = false;
    if (typeEl.tone !== nextTone) typeEl.tone = nextTone;
    setMentionText(typeEl, typeInfo.label, agentLinkOpts);
    typeEl.title = typeInfo.title;
  } else {
    typeEl.hidden = true;
    if (typeEl.tone !== 'neutral') typeEl.tone = 'neutral';
    setMentionText(typeEl, '');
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
        const same = modelEl.childElementCount === controls.length
          && controls.every((c, i) => modelEl.children[i] === c);
        if (!same) modelEl.replaceChildren(...controls);
        modelEl.hidden = controls.length === 0;
        if (!same && hadModelFocus) {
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
  setMentionText(activeWorkEl, work.text, workLinkOpts);
  activeWorkEl.title = work.title;
  workLinkEl.dataset['agentId'] = row.id;
  if (row.poolTraceId) activeWorkEl.dataset['traceId'] = row.poolTraceId;
  else delete activeWorkEl.dataset['traceId'];
  delete inactiveWorkEl.dataset['traceId'];
  if (activeWorkEl.parentElement !== workEl) workEl.replaceChildren(activeWorkEl);
}

/** Parsed metadata for a prefix-forked or task-scoped ephemeral agent handle. */
export interface EphemeralAgentHint {
  readonly role: string;
  readonly forkOf?: string;
  readonly taskId?: string;
}

const FORK_HANDLE_RE = /^([a-z][a-z0-9_-]{0,47})-f-([a-z0-9][a-z0-9._-]{1,63})$/i;
const EPHEMERAL_TASK_HANDLE_RE = /^(worker|reviewer|pm)-(task-[a-z0-9]+)(?:-(?:a|r)\d+)*$/i;
const SCOPED_HANDLE_RE = /^([a-z][a-z0-9_-]{0,47}?)-(?:task|goal|run|job|thread|msg|branch)-[a-z0-9][a-z0-9._-]{0,63}$/i;
const UUID_OR_HEX_HANDLE_RE = /^([a-z][a-z0-9_-]{0,47}?)-(?:[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}|(?=[0-9a-f]*\d)[0-9a-f]{6,32})(?:-a\d+)?$/i;
const ROLE_INSTANCE_HANDLE_RE = /^(pm|program_manager|worker|reviewer|lead)-(?:[0-9a-f]{6,}|[a-z0-9._-]*\d[a-z0-9._-]*)$/i;

/** Recognizes prefix-fork, task-scoped, and UUID/hex-suffixed ephemeral agent handles (null for plain names). */
export function parseEphemeralAgentHint(rawKey: string): EphemeralAgentHint | null {
  const id = stripAgentPrincipal(rawKey);
  if (!id || id.includes(':') || /\s/.test(id)) return null;
  const fm = FORK_HANDLE_RE.exec(id);
  if (fm?.[1]) return { role: fm[1].toLowerCase(), forkOf: fm[1] };
  const tm = EPHEMERAL_TASK_HANDLE_RE.exec(id);
  if (tm?.[1] && tm[2]) return { role: tm[1].toLowerCase(), taskId: tm[2].toLowerCase() };
  const sm = SCOPED_HANDLE_RE.exec(id) ?? UUID_OR_HEX_HANDLE_RE.exec(id) ?? ROLE_INSTANCE_HANDLE_RE.exec(id);
  return sm?.[1] ? { role: sm[1].toLowerCase() } : null;
}

const DISPATCHED_WORKER_KEYS = ['dispatched_worker', 'dispatched_workers', 'dispatched_agent', 'dispatched_pm'] as const;
const DISPATCHED_REVIEWER_KEYS = ['dispatched_reviewer', 'dispatched_reviewers'] as const;

function hasDispatched(
  body: Readonly<Record<string, unknown>>,
  keys: readonly string[],
  key: string,
  norm: (s: string) => string,
): boolean {
  return keys.some((f) => norm(asStr(body[f])) === key || asStrList(body[f]).some((v) => norm(v) === key));
}

/** Checks whether a task body records `key` as a dispatched worker/agent/PM or reviewer. */
export function matchDispatchedTask(
  body: Readonly<Record<string, unknown>>,
  key: string,
  norm: (s: string) => string,
): 'worker' | 'reviewer' | null {
  if (!key) return null;
  if (hasDispatched(body, DISPATCHED_WORKER_KEYS, key, norm)) return 'worker';
  if (hasDispatched(body, DISPATCHED_REVIEWER_KEYS, key, norm)) return 'reviewer';
  return null;
}

/** Store snapshot and sync flags passed into `projectHumanDetail`. */
export interface ProjectHumanDetailInput {
  readonly requested: string;
  readonly actorNodes: readonly NodeRecord[];
  readonly messageNodes?: readonly NodeRecord[];
  readonly messagesById: ReadonlyMap<string, GraphMessage>;
  readonly workNodes: readonly NodeRecord[];
  readonly edges: readonly EdgeRecord[];
  readonly loading: boolean;
  readonly offline: boolean;
  readonly selfId?: string;
  readonly maxActivity?: number;
  readonly cleanPreview: (raw: string, max?: number) => string;
}

const HUMAN_WORK_META: Readonly<Record<string, { readonly rank: number; readonly label: string; readonly tone: BadgeTone }>> = {
  waiting_on_human: { rank: 0, label: 'Needs input', tone: 'warn' },
  blocked: { rank: 1, label: 'Blocked', tone: 'warn' },
  in_review: { rank: 2, label: 'In review', tone: 'info' },
  in_progress: { rank: 3, label: 'In progress', tone: 'ok' },
  active: { rank: 4, label: 'Goal', tone: 'accent' },
  approved: { rank: 5, label: 'Approved', tone: 'accent' },
  todo: { rank: 6, label: 'To do', tone: 'neutral' },
};

/** Projects a URL-addressable human profile (`/?view=agents&human=<id>`) onto `AgentDetailModel`. */
export function projectHumanDetail(input: ProjectHumanDetailInput): AgentDetailModel {
  const trimmed = input.requested.trim().replace(/^@+/, '').trim();
  const hasHumanPrefix = /^human:/i.test(trimmed);
  const badPrefix = /^(?:agent|system|store|role|node):/i.test(trimmed);
  const parsed = badPrefix ? '' : normalizeUserHandle(trimmed);
  const rawHandle = parsed || (hasHumanPrefix && !trimmed.slice(6).trim() ? 'owner' : '');
  const invalid = !rawHandle || (!hasHumanPrefix && /^(?:system|store|unknown)$/i.test(rawHandle));
  const viewerClean = normalizeUserHandle(input.selfId ?? '');
  const explicitViewer = viewerClean && !isGenericHumanHandle(viewerClean) ? viewerClean : '';
  const reqGeneric = !invalid && isGenericHumanHandle(rawHandle);
  const id = invalid ? (trimmed.replace(/^human:/i, '').trim() || '') : (reqGeneric ? (explicitViewer || rawHandle) : rawHandle);
  const isSelf = !invalid && (explicitViewer ? id === explicitViewer : reqGeneric);
  const key = `human:${id || trimmed.toLowerCase()}`;
  const base = (kind: 'loading' | 'offline' | 'not-found'): AgentDetailModel => ({
    kind,
    key,
    id,
    state: 'idle',
    statusLabel: 'Idle',
    statusText: 'Human',
    statusTone: 'accent',
    avatarStatus: 'idle',
    avatar: '',
    retired: false,
    historicalOnly: false,
    isHuman: true,
    isSelf,
    role: id ? `human:${id}` : '',
    model: '',
    host: '',
    workspace: '',
    cwd: '',
    cwdCompact: '',
    lastSeenMs: null,
    attentionText: '',
    attentionTone: 'warning',
    workingOn: [],
    workingEmptyText: 'No linked active tasks or goals.',
    activity: [],
  });
  if (invalid) return base('not-found');

  const matchesHandle = (h: string): boolean =>
    Boolean(h) && (h === id || h === rawHandle || (isSelf && isGenericHumanHandle(h)));
  const matchesHumanRef = (raw: unknown): boolean => {
    const s = asStr(raw).replace(/^@+/, '').trim();
    if (!s || /^(?:agent|system|store|role|node):/i.test(s)) return false;
    if (!/^human:/i.test(s) && !isGenericHumanHandle(s)) return false;
    return matchesHandle(normalizeUserHandle(s) || 'owner');
  };

  let displayName = '';
  let profileHandle = '';
  let actorTitle = '';
  let bio = '';
  let avatar = '';
  let actorRole = '';
  let actorSeenMs: number | null = null;
  let hasActor = false;
  const aliases = new Set<string>();
  const addAlias = (h: string): void => {
    if (h && h !== id && aliases.size < 3) aliases.add(`human:${h}`);
  };
  if (rawHandle !== id) addAlias(rawHandle);

  for (const n of input.actorNodes) {
    if (n.deleted || n.tags.includes('message')) continue;
    if (!n.tags.includes('human') && !/^human:/i.test(n.id)) continue;
    const ah = normalizeUserHandle(n.id) || 'owner';
    if (!matchesHandle(ah)) continue;
    hasActor = true;
    addAlias(ah);
    const b = n.body;
    const meta = isObj(b['meta']) ? b['meta'] : null;
    displayName ||= asStr(b['display_name'] ?? b['displayName'] ?? b['name'] ?? meta?.['name']);
    profileHandle ||= asStr(b['handle']);
    actorTitle ||= asStr(b['title']);
    bio ||= asStr(b['bio']);
    avatar ||= asStr(b['avatar'] ?? meta?.['avatar']);
    actorRole ||= asStr(b['role'] ?? meta?.['role']) || tagValue(n.tags, 'role:');
    const seen = parseTs(b['heartbeat_ms'] ?? meta?.['heartbeat_ms'] ?? b['last_seen_ms']) ?? (n.updated_at > 0 ? n.updated_at : null);
    if (seen !== null && (actorSeenMs === null || seen > actorSeenMs)) actorSeenMs = seen;
  }

  const rawById = new Map<string, NodeRecord>();
  if (input.messageNodes) {
    for (const n of input.messageNodes) {
      if (!n.deleted) rawById.set(n.id, n);
    }
  }

  const authoredMsgIds = new Set<string>();
  const authoredRootIds = new Set<string>();
  const history: AgentActivityItem[] = [];
  const collectMsg = (msg: GraphMessage): void => {
    authoredMsgIds.add(msg.id);
    if (!msg.rootId) authoredRootIds.add(msg.id);
    if (!avatar && msg.avatar) avatar = msg.avatar;
    const rn = rawById.get(msg.id);
    if (rn) {
      for (const cand of [asStr(rn.body['author']), rn.owner]) {
        if (!/^human:/i.test(cand)) continue;
        const ah = normalizeUserHandle(cand);
        if (!isGenericHumanHandle(ah) || isSelf || reqGeneric) addAlias(ah);
      }
    }
    if (msg.isAudit) return;
    const ch = msg.channel && msg.channel !== 'main' ? msg.channel : '';
    const target = makeMessageTarget(msg, true);
    const note = msg.rootId
      ? `Reply in #${shortMessageId(msg.rootId)}`
      : (msg.replyCount > 0 ? `${msg.replyCount} ${msg.replyCount === 1 ? 'reply' : 'replies'}` : '');
    history.push({
      key: `msg:${msg.id}`,
      kind: 'message',
      title: input.cleanPreview(msg.body, 140) || (msg.attachments.length > 0 ? 'Shared attachment' : 'Message'),
      subtitle: [ch, note].filter(Boolean).join(' · '),
      badgeLabel: '',
      badgeTone: 'neutral',
      badgeDot: false,
      icon: 'message-circle',
      timestampMs: msg.createdAt > 0 ? msg.createdAt : null,
      target,
    });
  };

  for (const msg of input.messagesById.values()) {
    if (msg.authorKind !== 'human') continue;
    if (matchesHandle(normalizeUserHandle(msg.author))) collectMsg(msg);
  }
  // When viewing a generic `human:owner` link without a configured viewer handle, include messages owned by it.
  if (authoredMsgIds.size === 0 && reqGeneric && !explicitViewer && rawById.size > 0) {
    for (const msg of input.messagesById.values()) {
      if (msg.authorKind !== 'human') continue;
      const rn = rawById.get(msg.id);
      if (rn && /^human:/i.test(rn.owner) && normalizeUserHandle(rn.owner) === rawHandle) collectMsg(msg);
    }
  }
  history.sort((a, b) => ((b.timestampMs ?? 0) - (a.timestampMs ?? 0)) || a.key.localeCompare(b.key));

  const linkedWorkIds = new Set<string>();
  for (const e of input.edges) {
    if (e.kind === EDGE_DERIVED_FROM && authoredMsgIds.has(stripNodeRef(e.dst))) {
      linkedWorkIds.add(stripNodeRef(e.src));
    } else if (e.kind === 'assigned_to' || e.kind === 'working_on' || e.kind === 'review_by') {
      if (matchesHumanRef(e.src)) linkedWorkIds.add(stripNodeRef(e.dst));
      if (matchesHumanRef(e.dst)) linkedWorkIds.add(stripNodeRef(e.src));
    }
  }

  const taskThreads = new Map<string, AgentNavTarget>();
  for (const n of input.workNodes) {
    if (n.deleted || !n.tags.includes('task') || n.tags.includes('message')) continue;
    const tid = stripNodeRef(n.body['thread_id'] ?? n.body['threadId']);
    if (!tid) continue;
    const ch = asStr(n.body['channel']) || tagValue(n.tags, 'channel:');
    taskThreads.set(n.id, ch ? { threadId: tid, channel: ch === 'main' ? '' : ch } : { threadId: tid });
  }

  const seenWork = new Set<string>();
  const depsById = indexUnresolvedDeps(input.workNodes, input.edges);
  const workingOn: AgentWorkItem[] = [];
  for (const n of input.workNodes) {
    if (n.deleted || seenWork.has(n.id) || n.tags.includes('message') || n.tags.includes('superseded')) continue;
    const isTask = n.tags.includes('task');
    const isGoal = !isTask && n.tags.includes('goal');
    if (!isTask && !isGoal) continue;
    seenWork.add(n.id);
    const b = n.body;
    if (asStr(b['superseded_by'])) continue;
    const rawSt = (asStr(b['status']) || tagValue(n.tags, 'status:') || (isGoal ? 'active' : 'todo')).toLowerCase();
    const status = rawSt === 'needs_decision' ? 'blocked' : rawSt;
    const valid = isGoal
      ? (status === 'active' || status === 'waiting_on_human')
      : (status !== 'active' && status !== 'waiting_on_human' && Object.prototype.hasOwnProperty.call(HUMAN_WORK_META, status));
    if (!valid) continue;
    const originMsg = stripNodeRef(b['origin_message_id'] ?? b['originMessageId']);
    const originThread = stripNodeRef(b['origin_thread_id'] ?? b['originThreadId']);
    const linked = linkedWorkIds.has(n.id)
      || (Boolean(originMsg) && authoredMsgIds.has(originMsg))
      || (Boolean(originThread) && authoredRootIds.has(originThread))
      || matchesHumanRef(b['owner'])
      || matchesHumanRef(b['created_by'])
      || matchesHumanRef(n.owner)
      || asStrList(b['reviewers']).some(matchesHumanRef);
    if (!linked) continue;
    const wm = HUMAN_WORK_META[status]!;
    const tid = stripNodeRef(b['thread_id'] ?? b['threadId']);
    const ch = asStr(b['channel']) || tagValue(n.tags, 'channel:');
    const chPatch = ch ? { channel: ch === 'main' ? '' : ch } : {};
    const originTask = stripNodeRef(b['origin_task_id'] ?? b['originTaskId']);
    const target: AgentNavTarget | null = tid
      ? { threadId: tid, ...chPatch }
      : (originThread
        ? { threadId: originThread, ...(originMsg ? { focusId: originMsg } : {}) }
        : (originMsg
          ? { focusId: originMsg }
          : (isGoal ? (taskThreads.get(originTask) ?? null) : { threadId: n.id, ...chPatch })));
    const detail = input.cleanPreview(resolveTaskWorkLine(n, status, true, depsById.get(n.id)), 120);
    const updatedAt = parseTs(b['updated_at_ms'] ?? b['active_form_at_ms'] ?? b['updated_at']) ?? n.updated_at;
    workingOn.push({
      key: `${isGoal ? 'goal' : 'task'}:${n.id}`,
      kind: isGoal ? 'goal' : 'task',
      taskId: n.id,
      title: input.cleanPreview(asStr(b['title'] ?? b['summary']) || n.id, 140),
      subtitle: [n.id, detail].filter(Boolean).join(' · '),
      status,
      badgeLabel: wm.label,
      badgeTone: wm.tone,
      icon: status === 'blocked' || status === 'waiting_on_human' ? 'alert-triangle' : (isGoal ? 'link' : 'check-circle'),
      updatedAt,
      target,
    });
  }
  workingOn.sort((a, b) =>
    ((HUMAN_WORK_META[a.status]?.rank ?? 9) - (HUMAN_WORK_META[b.status]?.rank ?? 9))
    || (b.updatedAt - a.updatedAt)
    || a.key.localeCompare(b.key));

  if (!isSelf && !hasActor && authoredMsgIds.size === 0 && workingOn.length === 0) {
    if (input.offline) return base('offline');
    if (input.loading) return base('loading');
  }

  const maxItems = Math.max(1, input.maxActivity ?? 20);
  const latestMsgMs = history[0]?.timestampMs ?? null;
  const lastSeenMs = actorSeenMs !== null && latestMsgMs !== null
    ? Math.max(actorSeenMs, latestMsgMs)
    : (latestMsgMs ?? actorSeenMs);
  const cleanName = displayName && displayName.toLowerCase() !== id.toLowerCase() ? displayName : '';
  const cleanHandle = profileHandle && profileHandle.toLowerCase() !== id.toLowerCase() ? profileHandle : '';
  const aliasList = Array.from(aliases);
  return enrichHumanDetail({
    ...base('not-found'),
    kind: 'ready',
    avatar,
    ...(cleanName ? { displayName: cleanName } : {}),
    ...(bio ? { bio } : {}),
    role: [cleanName, cleanHandle ? `@${cleanHandle}` : '', `human:${id}`].filter(Boolean).join(' · '),
    host: [actorTitle, actorRole, aliasList.length > 0 ? `alias ${aliasList.join(', ')}` : ''].filter(Boolean).join(' · '),
    lastSeenMs,
    workingOn: workingOn.slice(0, maxItems),
    activity: history.slice(0, maxItems),
  }, input.workNodes, input.edges, depsById, input.messagesById, input.selfId);
}

/** Canonical Store node-ID prefix for actor presence leases written by `imp agent`. */
export const ACTOR_LEASE_PREFIX = 'lease:actor:';
/** Tag marking a completed/terminal Store lease (`state/http/src/leases_blobs.rs`). */
export const LEASE_COMPLETED_TAG = 'status:completed';
/** Bounded row cap for the `swarm.agents` `lease` node query. */
export const ACTOR_LEASE_QUERY_LIMIT = 100;

/** Minimal Store node shape shared by live `NodeRecord` and Direct-Store `StoreRawNode` leases. */
export interface LeaseNodeLike {
  readonly id: string;
  readonly tags: readonly string[];
  readonly owner: string;
  readonly body: Readonly<Record<string, unknown>>;
  readonly version: number;
  readonly updated_at: number;
  readonly deleted?: boolean;
}

/** Returns the normalized `agent:<id>` key for a non-human actor/agent node, or `''`. */
export function leaseActorDedupeKey(id: string, tags?: readonly string[]): string {
  const clean = id.trim();
  if (!clean || /^human:/i.test(clean) || tags?.includes('human')) return '';
  const bare = clean.replace(/^(?:agent|actor):/i, '').trim().toLowerCase();
  return bare ? `agent:${bare}` : '';
}

function isExpiredLeaseActorNode(node: NodeRecord, nowMs: number): boolean {
  const meta = isObj(node.body['meta']) ? node.body['meta'] : null;
  if (meta?.['lease_only'] !== true) return false;
  const exp = meta['lease_expires_at_ms'];
  return typeof exp !== 'number' || !Number.isFinite(exp) || exp <= nowMs;
}

/**
 * Projects an active `lease:actor:<name>` Store node held by an `agent:*` principal
 * into a synthetic `agent:<name>` actor node when no persisted actor node exists yet.
 */
export function leaseNodeToActorNode(node: LeaseNodeLike, nowMs: number): NodeRecord | null {
  if (node.deleted || !node.id.startsWith(ACTOR_LEASE_PREFIX)) return null;
  if (!Array.isArray(node.tags) || !node.tags.includes('lease') || node.tags.includes(LEASE_COMPLETED_TAG)) return null;
  const rawKey = node.id.slice(ACTOR_LEASE_PREFIX.length).trim().replace(/^agent:/i, '').trim();
  if (!rawKey || rawKey.includes(':') || /\s/.test(rawKey)) return null;
  const b = node.body;
  if (!b || typeof b !== 'object') return null;
  const holder = asStr(b['holder_principal']);
  if (!/^agent:/i.test(holder)) return null;
  const bootId = asStr(b['holder_boot_id']);
  if (!bootId) return null;
  if (b['completed_at_ms'] !== undefined && b['completed_at_ms'] !== null) return null;
  const expiresAt = b['expires_at_ms'];
  if (typeof expiresAt !== 'number' || !Number.isFinite(expiresAt) || expiresAt <= nowMs) return null;
  const acquiredAt = typeof b['acquired_at_ms'] === 'number' && Number.isFinite(b['acquired_at_ms'])
    ? b['acquired_at_ms']
    : null;
  const ttlMs = typeof b['ttl_ms'] === 'number' && Number.isFinite(b['ttl_ms']) && b['ttl_ms'] > 0
    ? b['ttl_ms']
    : null;
  const updatedAt = typeof node.updated_at === 'number' && Number.isFinite(node.updated_at) && node.updated_at > 0
    ? node.updated_at
    : (ttlMs !== null ? Math.max(0, expiresAt - ttlMs) : (acquiredAt ?? nowMs));
  const role = rawKey.toLowerCase() === 'lead' ? 'lead' : 'worker';
  return {
    id: `agent:${rawKey}`,
    tags: ['actor', 'agent', 'standing', `role:${role}`],
    owner: asStr(node.owner) || holder,
    body: {
      heartbeat_ms: updatedAt,
      spec: { role },
      meta: {
        lease_only: true,
        lease_id: node.id,
        holder_principal: holder,
        holder_boot_id: bootId,
        lease_expires_at_ms: expiresAt,
        ...(acquiredAt !== null ? { acquired_at_ms: acquiredAt } : {}),
      },
    },
    version: typeof node.version === 'number' && Number.isFinite(node.version) ? node.version : 1,
    updated_at: updatedAt,
    deleted: false,
  };
}

/**
 * Drops expired synthetic `lease_only` entries and appends active `lease:actor:*` peers
 * that have no persisted actor node (and no pending local delete).
 */
export function mergeLeaseActorNodes(
  actors: readonly NodeRecord[],
  leases: readonly LeaseNodeLike[],
  nowMs: number,
  deletes?: ReadonlyMap<string, number>,
): readonly NodeRecord[] {
  const hasExpired = actors.some((n) => isExpiredLeaseActorNode(n, nowMs));
  if (!hasExpired && leases.length === 0) return actors;
  const base = hasExpired ? actors.filter((n) => !isExpiredLeaseActorNode(n, nowMs)) : actors;
  if (leases.length === 0) return base;
  const seen = new Set<string>();
  for (const n of base) {
    if (n.deleted) continue;
    const k = leaseActorDedupeKey(n.id, n.tags);
    if (k) seen.add(k);
  }
  let added: NodeRecord[] | null = null;
  for (const lease of leases) {
    const projected = leaseNodeToActorNode(lease, nowMs);
    if (!projected) continue;
    const k = leaseActorDedupeKey(projected.id, projected.tags);
    if (!k || seen.has(k) || deletes?.has(k)) continue;
    seen.add(k);
    (added ??= []).push(projected);
  }
  return added ? [...base, ...added] : base;
}
