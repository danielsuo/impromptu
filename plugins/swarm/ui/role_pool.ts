// Generic role-pool wire parsers, detail projection, and roster row helpers for swarm.agents.

import { MISSING_VALUE, formatRelativeTime } from '@imp/core/format.js';
import type { AvatarStatus, ImpAvatar } from '@imp/components/avatar.js';
import type { BadgeTone, ImpBadge } from '@imp/components/badge.js';
import type { ImpButton } from '@imp/components/button.js';
import type { ImpRow } from '@imp/components/row.js';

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
  if (includeFork && row.forkOf) el.dataset['forkOf'] = row.forkOf;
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
    `.swarm-agents-mobile-row[${attr}], [data-action="inspect-agent"][${attr}], [data-action="agent-menu"][${attr}]`,
  );
}

/** Builds the desktop table's leading identity cell (avatar, `@id`, optional role/pool/fork tag). */
export function buildAgentIdentityCell(
  doc: Document,
  row: ClassifiedAgent,
  showRoleInAgent: boolean,
  avatarStatus: Readonly<Record<AgentState, AvatarStatus>>,
): HTMLElement {
  const cell = doc.createElement('div');
  cell.className = 'swarm-agent-cell';
  applyPoolDataset(cell, row, true);
  const av = doc.createElement('imp-avatar') as ImpAvatar;
  av.size = 'sm';
  av.name = row.id;
  if (row.avatar) av.src = row.avatar;
  av.status = avatarStatus[row.state];
  const rowTag = formatAgentRowTag(row);
  const idEl = Object.assign(doc.createElement('span'), {
    className: 'swarm-agent-id',
    textContent: `@${row.id}`,
    title: rowTag ? `@${row.id} — ${rowTag.title}` : `@${row.id}`,
  });
  if (showRoleInAgent && row.role) {
    const stack = doc.createElement('div');
    stack.className = 'swarm-agents-mobile-main';
    stack.append(idEl, Object.assign(doc.createElement('span'), {
      className: 'swarm-agents-mobile-sub',
      textContent: rowTag ? `${row.role} · ${rowTag.label}` : row.role,
      ...(rowTag ? { title: rowTag.title } : {}),
    }));
    cell.append(av, stack);
  } else if (rowTag) {
    const nameRow = doc.createElement('div');
    nameRow.className = 'swarm-agent-name-row';
    nameRow.append(idEl, Object.assign(doc.createElement('span'), {
      className: 'swarm-agent-pool-tag',
      textContent: rowTag.label,
      title: rowTag.title,
    }));
    cell.append(av, nameRow);
  } else {
    cell.append(av, idEl);
  }
  return cell;
}

/** Builds a stacked mobile (`< 768px`) `<imp-row>` for a live agent, fork, or ephemeral role pool. */
export function buildAgentMobileRow(
  doc: Document,
  row: ClassifiedAgent,
  nowMs: number,
  avatarStatus: Readonly<Record<AgentState, AvatarStatus>>,
  stateTone: Readonly<Record<AgentState, BadgeTone>>,
  menuBtn: ImpButton,
): ImpRow {
  const el = doc.createElement('imp-row') as ImpRow;
  el.className = 'swarm-agents-mobile-row';
  el.dataset['agentId'] = row.id;
  el.dataset['state'] = row.state;
  applyPoolDataset(el, row, true);
  el.interactive = true;

  const av = doc.createElement('imp-avatar') as ImpAvatar;
  av.dataset['slot'] = 'leading';
  av.size = 'sm';
  av.name = row.id;
  if (row.avatar) av.src = row.avatar;
  av.status = avatarStatus[row.state];

  const body = doc.createElement('div');
  body.className = 'swarm-agents-mobile-main';
  const rowTag = formatAgentRowTag(row);
  if (rowTag) {
    const nameRow = doc.createElement('div');
    nameRow.className = 'swarm-agent-name-row';
    nameRow.append(
      Object.assign(doc.createElement('span'), { className: 'swarm-agent-id', textContent: `@${row.id}` }),
      Object.assign(doc.createElement('span'), { className: 'swarm-agent-pool-tag', textContent: rowTag.label, title: rowTag.title }),
    );
    body.appendChild(nameRow);
  } else {
    body.appendChild(Object.assign(doc.createElement('span'), { className: 'swarm-agent-id', textContent: `@${row.id}` }));
  }
  const cmdHint = row.isPool && !row.model && row.poolCommand
    && (row.attention || !row.activitySummary.includes(row.poolCommand))
    ? row.poolCommand
    : '';
  const subParts = row.isPool
    ? [
        row.attention ? row.attentionReason : '',
        row.model || cmdHint,
        row.attention ? '' : row.activitySummary,
      ]
    : [
        row.attention ? row.attentionReason : '',
        row.activeForm || row.activitySummary,
        row.role,
        row.model,
        row.lastActiveMs !== null ? formatRelativeTime(row.lastActiveMs, { now: nowMs, style: 'short' }) : '',
      ];
  const sub = subParts.filter(Boolean).join(' · ') || MISSING_VALUE;
  body.appendChild(Object.assign(doc.createElement('span'), { className: 'swarm-agents-mobile-sub', textContent: sub, title: sub }));

  const trail = doc.createElement('div');
  trail.className = 'swarm-agent-row-actions';
  trail.dataset['slot'] = 'trailing';
  const badge = doc.createElement('imp-badge') as ImpBadge;
  badge.variant = 'dot';
  badge.size = 'sm';
  badge.tone = stateTone[row.state];
  badge.textContent = row.stateLabel;
  trail.append(badge, menuBtn);

  el.append(av, body, trail);
  return el;
}
