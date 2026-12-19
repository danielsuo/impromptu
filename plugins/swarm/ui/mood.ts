// Pure 7-state per-agent & 4-mood cat pet classifier with >= 1.5 s working hysteresis + @mention ranking (WORKBENCH.md §§5.2.3, 5.5, 5.6).
// Zero DOM dependencies, zero I/O, zero cross-plugin imports.

import type { EdgeRecord, Handle, JsonValue, NodeRecord } from '@imp/core/state.js';
import { formatCompactSpan } from './tokens.js';

export const DEFAULT_WORKING_HOLD_MS = 1_500;
export const DEFAULT_STALE_AFTER_MS = 180_000;
export const DEFAULT_OFFLINE_TTL_MS = 300_000;
export const MAX_REASON_CHARS = 72;
const EDGE_WORKING_ON = 'working_on';
const IDENT_RE = /^[a-z0-9][a-z0-9._:-]{0,63}$/i;

export interface AgentGraphActivity {
  readonly agentId: string;
  readonly lastMessageId: string | null;
  readonly lastThreadId: string | null;
  readonly lastMessageAt: number | null;
  readonly lastPreview: string;
  readonly recentMessageIds: readonly string[];
  readonly linkedNodeIds: readonly string[];
}

export type AgentState = 'error' | 'throttled' | 'blocked' | 'offline' | 'stale' | 'working' | 'idle';
export type AgentsMood = 'sleeping' | 'idle' | 'working' | 'attention';
export type AgentsMoodTone = 'neutral' | 'ok' | 'warn' | 'danger';
export type AgentsMoodGlyph = 'dot' | 'triangle' | null;
export type AgentStatusFilter = 'all' | 'attention' | 'working' | 'idle' | 'offline';
export type PoolRiskTone = 'warn' | 'danger' | null;

export interface AgentInput {
  readonly id: string;
  readonly role?: string;
  readonly status?: string;
  readonly model?: string;
  readonly bucketKey?: string;
  readonly poolRisk?: PoolRiskTone;
  readonly host?: string;
  readonly avatar?: string;
  readonly tags?: readonly string[];
  readonly endpoints?: readonly string[];
  readonly activeForm?: string;
  readonly workingOn?: string;
  readonly activeTurn?: boolean;
  readonly waitingOnHuman?: boolean;
  readonly offline?: boolean;
  readonly stale?: boolean;
  readonly lastError?: string;
  readonly cooldownUntil?: number | null;
  readonly recent429Count?: number;
  readonly heartbeatMs?: number | null;
  readonly updatedAt?: number | null;
  readonly activeThreadId?: string | null;
  readonly activeMessageId?: string | null;
  readonly version?: number;
}

export interface ClassifyAgentOptions {
  readonly staleAfterMs?: number;
  readonly offlineTtlMs?: number;
}

export interface ClassifiedAgent {
  readonly id: string;
  readonly nodeId: string;
  readonly role: string;
  readonly state: AgentState;
  readonly stateLabel: string;
  readonly attention: boolean;
  readonly attentionReason: string;
  readonly model: string;
  readonly bucketKey: string;
  readonly poolRisk: PoolRiskTone;
  readonly host: string;
  readonly avatar: string;
  readonly tags: readonly string[];
  readonly endpoints: readonly string[];
  readonly activeForm: string;
  readonly workingOn: string;
  readonly lastActiveMs: number | null;
  readonly activeThreadId: string | null;
  readonly activeMessageId: string | null;
  readonly activitySummary: string;
  readonly recentMessageIds: readonly string[];
  readonly version: number;
}

export interface MoodCounts {
  readonly total: number;
  readonly online: number;
  readonly attention: number;
  readonly error: number;
  readonly throttled: number;
  readonly blocked: number;
  readonly stale: number;
  readonly working: number;
  readonly idle: number;
  readonly offline: number;
}

export interface MoodHysteresisState {
  readonly mood: AgentsMood;
  readonly lastWorkingMs: number | null;
  readonly updatedMs: number;
}

export interface ClassifyMoodOptions extends ClassifyAgentOptions {
  readonly workingHoldMs?: number;
}

export interface AgentsMoodResult {
  readonly mood: AgentsMood;
  readonly tone: AgentsMoodTone;
  readonly glyph: AgentsMoodGlyph;
  readonly held: boolean;
  readonly counts: MoodCounts;
  readonly ariaLabel: string;
  readonly tooltip: string;
  readonly headline: string;
  readonly agents: readonly ClassifiedAgent[];
  readonly priorityAgents: readonly ClassifiedAgent[];
  readonly hysteresis: MoodHysteresisState;
}

export interface MentionCandidate {
  readonly id: string;
  readonly handle: string;
  readonly insertText: string;
  readonly label: string;
  readonly role: string;
  readonly state: AgentState | 'role';
  readonly online: boolean;
  readonly isRole: boolean;
  readonly avatar: string;
  readonly description: string;
  readonly rank: number;
}

const STATE_ORDER: Readonly<Record<AgentState, number>> = {
  error: 0, throttled: 1, blocked: 2, stale: 3, working: 4, idle: 5, offline: 6,
};
const STATE_LABEL: Readonly<Record<AgentState, string>> = {
  error: 'Error', throttled: 'Throttled', blocked: 'Blocked', stale: 'Stale', working: 'Working', idle: 'Idle', offline: 'Offline',
};
const ERROR_STATUSES = new Set(['error', 'failed', 'crashed', 'dead']);
const THROTTLED_STATUSES = new Set(['throttled', 'rate_limited', 'cooldown', 'backoff']);
const OFFLINE_STATUSES = new Set(['offline', 'stopped']);


const asStr = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');
const asNum = (v: unknown): number | null => (typeof v === 'number' && Number.isFinite(v) ? v : null);
const asBool = (v: unknown): boolean => v === true;
const cleanLine = (s: string, max: number): string => {
  const flat = s.replace(/[\x00-\x1f\x7f]+/g, ' ').replace(/\s+/g, ' ').trim();
  return flat.length <= max ? flat : `${flat.slice(0, Math.max(1, max - 1)).trimEnd()}…`;
};
const isObj = (v: unknown): v is Record<string, JsonValue> => typeof v === 'object' && v !== null && !Array.isArray(v);
const stripHandle = (h: Handle | string): { readonly prefix: string; readonly id: string } => {
  const i = h.indexOf(':');
  return i > 0 ? { prefix: h.slice(0, i), id: h.slice(i + 1) } : { prefix: 'node', id: h };
};

function matchScore(candidate: string, role: string, q: string): number {
  if (!q) return 10;
  const c = candidate.toLowerCase();
  const r = role.toLowerCase();
  if (c === q) return 100;
  if (c.startsWith(q)) return 80;
  if (c.split(/[-_.:]/).some((seg) => seg.startsWith(q))) return 60;
  if (c.includes(q)) return 40;
  if (r.startsWith(q)) return 30;
  if (r.includes(q)) return 20;
  return -1;
}

/** Ranks `@mention` candidates: matching online agents first, then offline agents, then `@role:<role>` (§2.3). */
export function rankMentionCandidates(
  agents: readonly ClassifiedAgent[],
  rawQuery: string,
  extraRoles: readonly string[] = [],
): readonly MentionCandidate[] {
  const q = rawQuery.trim().replace(/^@/, '').toLowerCase();
  const roleOnly = q.startsWith('role:');
  const online: MentionCandidate[] = [];
  const offline: MentionCandidate[] = [];
  const roles = new Map<string, number>();

  for (const r of extraRoles) {
    const clean = r.trim().toLowerCase();
    if (clean && IDENT_RE.test(clean)) roles.set(clean, 0);
  }
  for (const a of agents) {
    if (a.role) {
      const rk = a.role.toLowerCase();
      roles.set(rk, (roles.get(rk) ?? 0) + (a.state !== 'offline' ? 1 : 0));
    }
    if (roleOnly) continue;
    const sc = matchScore(a.id, a.role, q);
    if (sc < 0) continue;
    const isOnline = a.state !== 'offline';
    const descParts = [a.role || 'agent', a.attentionReason || a.stateLabel];
    const item: MentionCandidate = {
      id: `agent:${a.id}`,
      handle: a.id,
      insertText: `@${a.id} `,
      label: `@${a.id}`,
      role: a.role,
      state: a.state,
      online: isOnline,
      isRole: false,
      avatar: a.avatar,
      description: descParts.filter(Boolean).join(' · '),
      rank: sc * 10 + (a.state === 'working' ? 3 : a.attention ? 2 : a.state === 'idle' ? 1 : 0),
    };
    (isOnline ? online : offline).push(item);
  }

  const byRank = (a: MentionCandidate, b: MentionCandidate): number => b.rank - a.rank || a.handle.localeCompare(b.handle);
  online.sort(byRank);
  offline.sort(byRank);

  const roleItems: MentionCandidate[] = [];
  const roleSub = roleOnly ? q.slice(5) : q;
  for (const [role, liveCount] of roles) {
    const target = `role:${role}`;
    const sc = roleOnly ? matchScore(role, '', roleSub) : Math.max(matchScore(target, '', q), matchScore(role, '', q));
    if (sc < 0) continue;
    roleItems.push({
      id: target,
      handle: target,
      insertText: `@${target} `,
      label: `@${target}`,
      role,
      state: 'role',
      online: liveCount > 0,
      isRole: true,
      avatar: '',
      description: liveCount > 0 ? `Role · ${liveCount} online` : 'Role',
      rank: sc * 10 + (liveCount > 0 ? 2 : 0),
    });
  }
  roleItems.sort(byRank);

  // Strict tier boost so downstream omnibox fuzzy sorting always preserves online > offline > @role.
  const tiered = [
    ...online.map((c, i) => ({ ...c, rank: 3_000 - i })),
    ...offline.map((c, i) => ({ ...c, rank: 2_000 - i })),
    ...roleItems.map((c, i) => ({ ...c, rank: 1_000 - i })),
  ];
  return tiered;
}


/** Step 1 (§5.5): Deterministic 7-state per-agent classification (`error > throttled > blocked > offline > stale > working > idle`). */
export function classifyAgent(
  agent: AgentInput,
  nowMs: number,
  opts: ClassifyAgentOptions = {},
): AgentState {
  const st = (agent.status ?? '').trim().toLowerCase();
  const lastErr = (agent.lastError ?? '').trim();
  const hb = typeof agent.heartbeatMs === 'number' && Number.isFinite(agent.heartbeatMs) ? agent.heartbeatMs : null;
  const age = hb !== null ? Math.max(0, nowMs - hb) : null;
  const staleAfter = opts.staleAfterMs ?? DEFAULT_STALE_AFTER_MS;
  const offlineTtl = Math.max(staleAfter, opts.offlineTtlMs ?? DEFAULT_OFFLINE_TTL_MS);
  const isOffline = agent.offline === true || OFFLINE_STATUSES.has(st) || (age !== null && offlineTtl > 0 && age >= offlineTtl);

  if (ERROR_STATUSES.has(st) || lastErr.length > 0) return 'error';
  const cooldown = typeof agent.cooldownUntil === 'number' && Number.isFinite(agent.cooldownUntil) ? agent.cooldownUntil : null;
  const r429 = typeof agent.recent429Count === 'number' && Number.isFinite(agent.recent429Count) ? agent.recent429Count : 0;
  if (THROTTLED_STATUSES.has(st) || (cooldown !== null && cooldown > nowMs) || (!isOffline && r429 > 0)) return 'throttled';
  if (agent.waitingOnHuman === true || st === 'needs_decision' || st === 'blocked') return 'blocked';
  if (isOffline) return 'offline';
  if (agent.stale === true || st === 'stale' || (age !== null && staleAfter > 0 && age >= staleAfter)) return 'stale';
  if (st === 'working' || st === 'running' || st === 'busy' || agent.activeTurn === true
      || Boolean(agent.workingOn?.trim()) || Boolean(agent.activeForm?.trim())) {
    return 'working';
  }
  return 'idle';
}

/** Formats a concise single-line `tabular-nums` attention reason (e.g. `429 cooldown · 1m 40s`, `Stale · 4m`). */
export function formatAttentionReason(agent: AgentInput, state: AgentState, nowMs: number): string {
  if (state === 'throttled') {
    const cd = typeof agent.cooldownUntil === 'number' && Number.isFinite(agent.cooldownUntil) ? agent.cooldownUntil : null;
    if (cd !== null && cd > nowMs) return `429 cooldown · ${formatCompactSpan(cd - nowMs, true)}`;
    const r429 = typeof agent.recent429Count === 'number' && agent.recent429Count > 0 ? Math.trunc(agent.recent429Count) : 0;
    return r429 > 1 ? `429 cooldown · ${r429} hits` : '429 cooldown';
  }
  if (state === 'stale') {
    const ref = agent.heartbeatMs ?? agent.updatedAt ?? null;
    if (typeof ref === 'number' && Number.isFinite(ref) && nowMs >= ref) {
      return `Stale · ${formatCompactSpan(nowMs - ref, false)}`;
    }
    return 'Stale heartbeat';
  }
  if (state === 'blocked') {
    return cleanLine(agent.activeForm ?? '', MAX_REASON_CHARS) || 'Waiting for decision';
  }
  if (state === 'error') {
    const err = cleanLine(agent.lastError ?? '', MAX_REASON_CHARS);
    return err || 'Agent error';
  }
  return '';
}

function toClassifiedAgent(
  input: AgentInput,
  nowMs: number,
  opts: ClassifyAgentOptions,
  activity?: AgentGraphActivity,
): ClassifiedAgent {
  const cleanId = input.id.replace(/^agent:/, '').trim();
  const state = classifyAgent(input, nowMs, opts);
  const attention = state === 'error' || state === 'throttled' || state === 'blocked' || state === 'stale';
  const attentionReason = attention ? formatAttentionReason(input, state, nowMs) : '';
  const hb = typeof input.heartbeatMs === 'number' && Number.isFinite(input.heartbeatMs) ? input.heartbeatMs : null;
  const upd = typeof input.updatedAt === 'number' && Number.isFinite(input.updatedAt) ? input.updatedAt : null;
  const actAt = activity?.lastMessageAt ?? null;
  const lastActiveMs = hb ?? upd ?? actAt;
  const activeForm = cleanLine(input.activeForm ?? '', 160);
  const workingOn = cleanLine(input.workingOn ?? '', 120);
  const activeThreadId = input.activeThreadId ?? activity?.lastThreadId ?? null;
  const activeMessageId = input.activeMessageId ?? activity?.lastMessageId ?? null;
  const activitySummary = activeForm || workingOn || activity?.lastPreview || '';
  return {
    id: cleanId,
    nodeId: `agent:${cleanId}`,
    role: (input.role ?? '').trim(),
    state,
    stateLabel: STATE_LABEL[state],
    attention,
    attentionReason,
    model: (input.model ?? '').trim(),
    bucketKey: (input.bucketKey ?? '').trim(),
    poolRisk: input.poolRisk ?? null,
    host: (input.host ?? '').trim(),
    avatar: (input.avatar ?? '').trim(),
    tags: input.tags ?? [],
    endpoints: input.endpoints ?? [],
    activeForm,
    workingOn,
    lastActiveMs,
    activeThreadId,
    activeMessageId,
    activitySummary,
    recentMessageIds: activity?.recentMessageIds ?? [],
    version: input.version ?? 1,
  };
}

export function compareClassifiedAgents(a: ClassifiedAgent, b: ClassifiedAgent): number {
  return (STATE_ORDER[a.state] - STATE_ORDER[b.state]) || a.id.localeCompare(b.id);
}

/**
 * Matches canonical TaskDispatcher ephemeral worker IDs (`w-<task_id>-a<N>`).
 * @param {string} id
 * @return {boolean}
 */
function isTaskDispatchWorkerId(id: string): boolean {
  return /^w-.+-a\d+$/.test(id);
}

/**
 * Collects normalized lowercase marker tags from node tags, handles, meta, and spec.
 * @param {!Object} node
 * @param {?Object} meta
 * @param {?Object} spec
 * @return {!Array<string>}
 */
function collectMarkerTags(
  node: NodeRecord,
  meta: Record<string, JsonValue> | null,
  spec: Record<string, JsonValue> | null,
): string[] {
  const out: string[] = [];
  const pushStr = (v: unknown): void => {
    if (typeof v === 'string') {
      const t = v.trim().toLowerCase();
      if (t) out.push(t);
    }
  };
  for (const t of node.tags) pushStr(t);
  for (const arr of [node.body['handles'], meta?.['handles'], meta?.['tags'], spec?.['tags']]) {
    if (Array.isArray(arr)) {
      for (const item of arr) pushStr(item);
    }
  }
  return out;
}

/**
 * Returns true when an agent row is a retired or stale offline ephemeral worker to hide from the roster.
 * @param {string} id
 * @param {!Object} node
 * @param {string} role
 * @param {!Object} input
 * @param {?Object} meta
 * @param {?Object} spec
 * @param {number} nowMs
 * @param {!Object} opts
 * @return {boolean}
 */
function isEphemeralRetiredRow(
  id: string,
  node: NodeRecord,
  role: string,
  input: AgentInput,
  meta: Record<string, JsonValue> | null,
  spec: Record<string, JsonValue> | null,
  nowMs: number,
  opts: ClassifyAgentOptions,
): boolean {
  const markers = collectMarkerTags(node, meta, spec);
  const metaLifecycle = asStr(meta?.['lifecycle']).toLowerCase();
  const metaStatus = asStr(meta?.['status']).toLowerCase();
  const explicitEphemeral =
    meta?.['ephemeral'] === true
    || metaLifecycle === 'ephemeral'
    || asStr(meta?.['ephemeral_for']).length > 0
    || markers.some((t) => t === 'ephemeral' || t.startsWith('ephemeral_for:'));
  const lowRole = role.trim().toLowerCase();
  const protectedStanding =
    lowRole === 'lead'
    || lowRole === 'reviewer'
    || lowRole === 'chat'
    || markers.some((t) =>
      t === 'standing'
      || t === 'service'
      || t === 'role:standing'
      || t === 'role:service'
      || t === 'user_created'
      || t === 'role:lead'
      || t === 'role:reviewer'
      || t === 'role:chat',
    )
    || (spec?.['keep_alive'] === true && !explicitEphemeral);
  if (protectedStanding) return false;
  const ephemeral = explicitEphemeral || isTaskDispatchWorkerId(id);
  if (!ephemeral) return false;
  const explicitRetired =
    markers.includes('retired')
    || meta?.['retired'] === true
    || metaLifecycle === 'retired'
    || metaStatus === 'retired';
  if (explicitRetired) return true;
  const pagedOut =
    markers.includes('paged_out')
    || meta?.['paged_out'] === true
    || metaStatus === 'paged_out';
  if (pagedOut) return false;
  const staleAfterSecs = Math.max(10, Math.round((opts.staleAfterMs ?? DEFAULT_STALE_AFTER_MS) / 1000));
  const lastMs = input.heartbeatMs ?? node.updated_at;
  const ageSecs = lastMs <= 0 || nowMs <= lastMs ? 0 : Math.floor((nowMs - lastMs) / 1000);
  const stale = lastMs <= 0 || ageSecs > staleAfterSecs;
  const online = !input.offline && !stale;
  const ttlExpired = ageSecs >= Math.max(staleAfterSecs, 300);
  const offlineMeta =
    meta?.['offline'] === true
    || meta?.['manually_stopped'] === true
    || metaStatus === 'offline'
    || metaStatus === 'stopped'
    || metaStatus === 'retired';
  const hasEscalation =
    meta?.['waiting_on_human'] === true
    || metaStatus === 'blocked'
    || metaStatus === 'needs_decision';
  if (hasEscalation && !offlineMeta && !ttlExpired) return false;
  return Boolean(input.offline || offlineMeta || (!online && stale && ttlExpired));
}

/** Projects Store actor nodes (`tags` containing `actor` + `agent`) and `working_on` edges into classified roster rows. */
export function projectAgents(
  nodes: readonly NodeRecord[],
  edges: readonly EdgeRecord[],
  nowMs: number,
  opts: ClassifyAgentOptions & {
    readonly activityById?: ReadonlyMap<string, AgentGraphActivity>;
    readonly poolRiskByBucket?: ReadonlyMap<string, 'warn' | 'danger'>;
  } = {},
): readonly ClassifiedAgent[] {
  const workingOnByAgent = new Map<string, string>();
  for (const e of edges) {
    if (e.kind === EDGE_WORKING_ON && e.src.startsWith('agent:')) {
      workingOnByAgent.set(e.src.slice(6), stripHandle(e.dst).id);
    }
  }
  const out: ClassifiedAgent[] = [];
  for (const node of nodes) {
    if (node.deleted) continue;
    const isAgent = (node.id.startsWith('agent:') || node.tags.includes('agent'))
      && (node.tags.includes('actor') || node.tags.includes('agent'))
      && !node.tags.includes('human')
      && !node.tags.includes('message');
    if (!isAgent) continue;

    const id = node.id.replace(/^agent:/, '').trim();
    if (!id) continue;
    const b = node.body;
    const meta = isObj(b['meta']) ? b['meta'] : null;
    const spec = isObj(b['spec']) ? b['spec'] : null;
    const pick = (k: string): JsonValue | undefined => b[k] ?? meta?.[k] ?? spec?.[k];

    let tagRole = '';
    let tagHost = '';
    const displayTags: string[] = [];
    for (const t of node.tags) {
      if (t === 'actor' || t === 'agent' || t === 'offline' || t === 'retired') continue;
      if (t.startsWith('role:') && !tagRole) { tagRole = t.slice(5); continue; }
      if (t.startsWith('host:') && !tagHost) { tagHost = t.slice(5); continue; }
      displayTags.push(t);
    }

    const role = asStr(pick('role')) || tagRole || 'worker';
    const model = asStr(pick('model'));
    const bucketKey = asStr(pick('bucket_key') ?? pick('bucketKey')) || model;
    const rawRisk = asStr(pick('pool_risk') ?? pick('poolRisk'));
    const poolUsed = asNum(pick('pool_used') ?? pick('poolUsed'));
    const poolCap = asNum(pick('pool_cap') ?? pick('poolCap'));
    const derivedPoolRisk: PoolRiskTone = poolUsed !== null && poolCap !== null && poolCap > 0
      ? (poolUsed >= poolCap ? 'danger' : poolUsed / poolCap >= 0.85 ? 'warn' : null)
      : null;
    const poolRisk: PoolRiskTone = rawRisk === 'danger' || rawRisk === 'warn'
      ? rawRisk
      : (opts.poolRiskByBucket?.get(bucketKey) ?? derivedPoolRisk);
    const endpoints = Array.isArray(b['endpoints']) ? b['endpoints'].map(asStr).filter(Boolean) : [];
    const offline = node.tags.includes('offline') || asBool(pick('offline')) || asBool(pick('manually_stopped'));
    const workingOn = workingOnByAgent.get(id) ?? asStr(pick('working_on') ?? pick('workingOn'));
    const threadRef = asStr(pick('thread_id') ?? pick('threadId') ?? pick('active_thread')).replace(/^node:/, '');
    const msgRef = asStr(pick('message_id') ?? pick('messageId') ?? pick('active_message')).replace(/^node:/, '');

    const input: AgentInput = {
      id,
      role,
      status: asStr(pick('status')),
      model,
      bucketKey,
      poolRisk,
      host: asStr(pick('host')) || tagHost,
      avatar: asStr(pick('avatar')),
      tags: displayTags,
      endpoints,
      activeForm: asStr(pick('active_form') ?? pick('activeForm')),
      workingOn,
      activeTurn: asBool(pick('active_turn') ?? pick('activeTurn')),
      waitingOnHuman: asBool(pick('waiting_on_human') ?? pick('waitingOnHuman')),
      offline,
      stale: asBool(pick('stale')),
      lastError: asStr(pick('last_error') ?? pick('lastError') ?? pick('error')),
      cooldownUntil: asNum(pick('cooldown_until') ?? pick('cooldownUntil') ?? pick('cooldown_until_ms')),
      recent429Count: asNum(pick('recent_429_count') ?? pick('recent429Count')) ?? 0,
      heartbeatMs: asNum(pick('heartbeat_ms') ?? pick('heartbeatMs')),
      updatedAt: node.updated_at,
      activeThreadId: threadRef || null,
      activeMessageId: msgRef || null,
      version: node.version,
    };
    if (isEphemeralRetiredRow(id, node, role, input, meta, spec, nowMs, opts)) continue;
    out.push(toClassifiedAgent(input, nowMs, opts, opts.activityById?.get(id)));
  }
  out.sort(compareClassifiedAgents);
  return out;
}

function isClassified(a: AgentInput | ClassifiedAgent): a is ClassifiedAgent {
  return 'stateLabel' in a && 'attentionReason' in a && 'nodeId' in a;
}

/** Step 2 (§5.5): Deterministic 4-mood cat pet rollup (`attention > working > idle > sleeping`) + anti-flicker hysteresis. */
export function classifyAgentsMood(
  agents: readonly (AgentInput | ClassifiedAgent)[],
  nowMs = Date.now(),
  prev: MoodHysteresisState | null = null,
  opts: ClassifyMoodOptions = {},
): AgentsMoodResult {
  const holdMs = Math.max(0, opts.workingHoldMs ?? DEFAULT_WORKING_HOLD_MS);
  const list: ClassifiedAgent[] = agents.map((a) => (isClassified(a) ? a : toClassifiedAgent(a, nowMs, opts)));
  list.sort(compareClassifiedAgents);

  let error = 0, throttled = 0, blocked = 0, stale = 0, working = 0, idle = 0, offline = 0;
  for (const a of list) {
    switch (a.state) {
      case 'error': error++; break;
      case 'throttled': throttled++; break;
      case 'blocked': blocked++; break;
      case 'stale': stale++; break;
      case 'working': working++; break;
      case 'idle': idle++; break;
      case 'offline': offline++; break;
    }
  }
  const total = list.length;
  const dangerCount = error + throttled;
  const warnCount = blocked + stale;
  const attention = dangerCount + warnCount;
  const online = total - offline;

  let rawMood: AgentsMood;
  if (attention > 0) rawMood = 'attention';
  else if (working > 0) rawMood = 'working';
  else if (idle > 0) rawMood = 'idle';
  else rawMood = 'sleeping';

  // Anti-flicker hysteresis: hold `working -> idle` for `workingHoldMs` (default 1,500ms) across sub-second turn boundaries.
  // `attention` always enters at 0ms and clears immediately once attention === 0.
  let lastWorkingMs: number | null = rawMood === 'working' ? nowMs : (prev?.lastWorkingMs ?? null);
  let mood = rawMood;
  let held = false;
  if (rawMood === 'idle' && prev?.mood === 'working' && lastWorkingMs !== null && nowMs >= lastWorkingMs && nowMs - lastWorkingMs < holdMs) {
    mood = 'working';
    held = true;
  } else if (rawMood !== 'working') {
    lastWorkingMs = null;
  }

  let tone: AgentsMoodTone = 'neutral';
  let glyph: AgentsMoodGlyph = null;
  if (mood === 'attention') {
    tone = dangerCount > 0 ? 'danger' : 'warn';
    glyph = dangerCount > 0 ? 'dot' : 'triangle';
  } else if (mood === 'working') {
    tone = 'ok';
  }

  const priorityAgents = list.filter((a) => a.state !== 'offline').slice(0, 5);
  let ariaLabel: string;
  let headline: string;
  if (mood === 'attention') {
    const top = priorityAgents[0];
    const topDetail = top ? `${top.id}: ${top.attentionReason || top.stateLabel.toLowerCase()}` : '';
    const needPhrase = attention === 1 ? '1 needs attention' : `${attention} need attention`;
    const workSuffix = working > 0 ? `, ${working} working` : '';
    ariaLabel = topDetail ? `Agents: ${needPhrase} (${topDetail})${workSuffix}` : `Agents: ${needPhrase}${workSuffix}`;
    headline = working > 0 ? `${needPhrase} · ${working} working` : needPhrase;
  } else if (mood === 'working') {
    const shownWorking = working > 0 ? working : Math.min(1, idle);
    const remIdle = working > 0 ? idle : Math.max(0, idle - shownWorking);
    ariaLabel = remIdle > 0 ? `Agents: ${shownWorking} working, ${remIdle} idle` : `Agents: ${shownWorking} working`;
    headline = remIdle > 0 ? `${shownWorking} working · ${remIdle} idle` : `${shownWorking} working`;
  } else if (mood === 'idle') {
    ariaLabel = `Agents: ${idle} idle`;
    headline = offline > 0 ? `${idle} idle · ${offline} offline` : `${idle} idle`;
  } else {
    ariaLabel = total === 0 ? 'Agents: sleeping, no agents' : `Agents: sleeping, ${offline} offline`;
    headline = total === 0 ? 'No active agents' : `All ${offline} offline`;
  }

  const counts: MoodCounts = { total, online, attention, error, throttled, blocked, stale, working, idle, offline };
  const hysteresis: MoodHysteresisState = { mood, lastWorkingMs, updatedMs: nowMs };
  return { mood, tone, glyph, held, counts, ariaLabel, tooltip: ariaLabel, headline, agents: list, priorityAgents, hysteresis };
}

/** Stateful wrapper over pure `classifyAgentsMood()` preserving `working -> idle` hysteresis per mounted pet. */
export function createMoodTracker(opts: ClassifyMoodOptions = {}): {
  evaluate(agents: readonly (AgentInput | ClassifiedAgent)[], nowMs?: number): AgentsMoodResult;
  reset(): void;
} {
  let prev: MoodHysteresisState | null = null;
  return {
    evaluate(agents, nowMs = Date.now()) {
      const res = classifyAgentsMood(agents, nowMs, prev, opts);
      prev = res.hysteresis;
      return res;
    },
    reset() { prev = null; },
  };
}

function matchesStatusBucket(a: ClassifiedAgent, bucket: string): boolean {
  switch (bucket) {
    case 'all': case '': return true;
    case 'attention': case 'issues': return a.attention;
    case 'working': case 'active': return a.state === 'working';
    case 'idle': return a.state === 'idle';
    case 'offline': return a.state === 'offline';
    case 'error': case 'throttled': case 'blocked': case 'stale': return a.state === bucket;
    default: return a.state === bucket;
  }
}

/** Filters & priority-sorts classified agents by status pill and tokenized query (`status:`, `role:`, `model:`, `tag:`, `host:`, `@id`, free text). */
export function filterAgents(
  agents: readonly ClassifiedAgent[],
  statusFilter: AgentStatusFilter = 'all',
  rawQuery = '',
): readonly ClassifiedAgent[] {
  const tokens = rawQuery.trim().toLowerCase().split(/\s+/).filter(Boolean);
  const out = agents.filter((a) => {
    if (statusFilter !== 'all' && !matchesStatusBucket(a, statusFilter)) return false;
    for (const tok of tokens) {
      if (tok.startsWith('status:')) {
        if (!matchesStatusBucket(a, tok.slice(7))) return false;
      } else if (tok.startsWith('role:')) {
        const v = tok.slice(5);
        if (v && !a.role.toLowerCase().includes(v)) return false;
      } else if (tok.startsWith('model:')) {
        const v = tok.slice(6);
        if (v && !a.model.toLowerCase().includes(v)) return false;
      } else if (tok.startsWith('host:')) {
        const v = tok.slice(5);
        if (v && !a.host.toLowerCase().includes(v)) return false;
      } else if (tok.startsWith('tag:') || tok.startsWith('#')) {
        const v = tok.startsWith('tag:') ? tok.slice(4) : tok.slice(1);
        if (v && !a.tags.some((t) => t.toLowerCase().includes(v))) return false;
      } else if (tok.startsWith('@')) {
        const v = tok.slice(1);
        if (v && !a.id.toLowerCase().includes(v)) return false;
      } else {
        const hit = a.id.toLowerCase().includes(tok)
          || a.role.toLowerCase().includes(tok)
          || a.model.toLowerCase().includes(tok)
          || a.host.toLowerCase().includes(tok)
          || a.stateLabel.toLowerCase().includes(tok)
          || a.attentionReason.toLowerCase().includes(tok)
          || a.activitySummary.toLowerCase().includes(tok)
          || a.tags.some((t) => t.toLowerCase().includes(tok));
        if (!hit) return false;
      }
    }
    return true;
  });
  out.sort(compareClassifiedAgents);
  return out;
}
