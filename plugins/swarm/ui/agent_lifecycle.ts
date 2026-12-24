// Paired, idempotent Stop / Resume worker lifecycle projection, optimistic overlay,
// mid-turn confirmation dialog, and preserveDom Agent Detail controls for `swarm.agents`.

import '@imp/components/dialog.js';

import { defineButton, type ImpButton } from '@imp/components/button.js';
import { type CalloutTone, defineCallout, type ImpCallout } from '@imp/components/callout.js';
import { defineCheckbox, type ImpCheckbox } from '@imp/components/checkbox.js';
import type { ImpDialog } from '@imp/components/dialog.js';
import { type IconName, type ImpIcon, defineIcon } from '@imp/components/icon.js';
import type { MenuItem } from '@imp/components/menu.js';
import { defineStack, type ImpStack } from '@imp/components/stack.js';
import { type ImpToast, type ToastTone, createWorkingToasts } from '@imp/components/toast.js';
import { type Signal, signal } from '@imp/core/reactive.js';
import type { NodeRecord } from '@imp/core/state.js';

import type { AgentDetailModel } from './agent_detail.js';
import {
  type ClassifiedAgent,
  ROLE_POOL_KEY_PREFIX,
  type RolePoolBinding,
  type RolePoolSnapshot,
  type RolePoolsSnapshot,
} from './graph.js';
import { parsePoolDetailKey, parseRolePools } from './role_pool.js';

/** Operator-requested worker lifecycle action. */
export type AgentLifecycleAction = 'stop' | 'resume';

/** Response payload returned by `POST /api/agents/{id}/{stop,resume}`. */
export interface AgentLifecyclePayload {
  readonly principal: string;
  readonly action: AgentLifecycleAction;
  readonly ephemeral: boolean;
  readonly already_in_state: boolean;
  readonly paused: boolean;
  readonly paused_by_external_override: boolean;
  readonly task_id?: string;
  readonly resume_stage?: string;
  readonly pause_reason?: string;
  readonly warning?: string;
  readonly stopped?: boolean;
  readonly snapshot?: RolePoolsSnapshot;
}

/** Minimal HTTP result shape shared with `AgentsApiClient` (avoids runtime cycles). */
export type LifecycleApiResult =
  | { readonly ok: true; readonly status: number; readonly data: AgentLifecyclePayload }
  | { readonly ok: false; readonly status: number; readonly error: string; readonly code?: string };

/** Optional lifecycle endpoints consumed from `AgentsApiClient`. */
export interface AgentLifecycleApi {
  stopAgent?(id: string, opts?: { readonly reason?: string }, signal?: AbortSignal): Promise<LifecycleApiResult>;
  resumeAgent?(id: string, signal?: AbortSignal): Promise<LifecycleApiResult>;
}

/** Reason explaining why `Stop` or `Resume` is currently offered. */
export type AgentLifecycleReason =
  | 'none'
  | 'running'
  | 'stopped'
  | 'paused'
  | 'parked'
  | 'interrupted'
  | 'offline';

/** Pure, mutually exclusive lifecycle eligibility for one agent or task worker. */
export interface AgentLifecycleState {
  readonly id: string;
  readonly action: AgentLifecycleAction | 'none';
  readonly reason: AgentLifecycleReason;
  readonly ephemeral: boolean;
  readonly isPool?: boolean;
  readonly midTurn: boolean;
  readonly taskId?: string;
  readonly taskTitle?: string;
  readonly resumeStage?: 'dispatch' | 'canary';
  readonly workHint?: string;
  readonly pauseWarning?: string;
  readonly disabledReason?: string;
}

/** Input passed to `resolveAgentLifecycle`. */
export interface ResolveAgentLifecycleInput {
  readonly id: string;
  readonly agent?: ClassifiedAgent | null;
  readonly rawNode?: NodeRecord | null;
  readonly taskNodes: readonly NodeRecord[];
  readonly liveAgentIds?: ReadonlySet<string>;
  readonly rolePools?: RolePoolsSnapshot | null;
  readonly isHuman?: boolean;
  readonly isPool?: boolean;
  readonly forkOf?: string;
}

/** Optimistic in-flight/accepted lifecycle state and optional inline notice for one worker. */
export interface LifecycleOverlayEntry {
  readonly pending?: {
    readonly action: AgentLifecycleAction;
    readonly phase: 'inflight' | 'accepted';
    readonly startedAtMs: number;
  };
  readonly notice?: {
    readonly tone: CalloutTone;
    readonly text: string;
    readonly fromPause?: boolean;
    readonly sawPaused?: boolean;
  };
}

/** Immutable map of normalized worker ID -> optimistic lifecycle overlay entry. */
export type LifecycleOverlay = ReadonlyMap<string, LifecycleOverlayEntry>;

/** Upper bound (ms) an accepted optimistic `Stopping…`/`Resuming…` label stays before yielding to Store. */
export const LIFECYCLE_OPTIMISTIC_TTL_MS = 15_000;

const HARD_TERMINAL = new Set(['done', 'closed', 'archived', 'cancelled', 'canceled']);
const HANDED_OFF = new Set(['in_review', 'approved']);
const HARD_STANDING_TAGS = new Set(['standing', 'service', 'role:standing', 'role:service', 'user_created']);
const STANDING_ROLES = new Set(['lead', 'reviewer', 'chat']);

function isObj(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function asStr(v: unknown): string {
  return typeof v === 'string' ? v.trim() : '';
}

function asNum(v: unknown): number | null {
  return typeof v === 'number' && Number.isFinite(v) ? v : null;
}

function bareId(raw: string): string {
  return raw.trim().replace(/^@+/, '').replace(/^agent:/i, '').trim();
}

function normKey(raw: string): string {
  return bareId(raw).toLowerCase();
}

function displayHandle(id: string): string {
  return `@${parsePoolDetailKey(id) ?? bareId(id)}`;
}

/** Maps an agent ID or `pool:<role>` key to its canonical `/api/agents/*` or `/api/roles/pools/*` path. */
export function agentOrPoolApiPath(id: string): string {
  const role = parsePoolDetailKey(id);
  return role
    ? `/api/roles/pools/${encodeURIComponent(role)}`
    : `/api/agents/${encodeURIComponent(id)}`;
}

function hasPositiveCl(v: unknown): boolean {
  if (typeof v === 'number') return Number.isInteger(v) && v > 0;
  if (typeof v === 'string') {
    const clean = v.trim().replace(/^cl\//i, '');
    return /^[1-9]\d*$/.test(clean);
  }
  return false;
}

function actorParts(node: NodeRecord | null | undefined): {
  readonly body: Record<string, unknown> | null;
  readonly spec: Record<string, unknown> | null;
  readonly meta: Record<string, unknown> | null;
  readonly tags: readonly string[];
} {
  if (!node || node.deleted) return { body: null, spec: null, meta: null, tags: [] };
  const body = isObj(node.body) ? node.body : null;
  const spec = body && isObj(body['spec']) ? body['spec'] : null;
  const meta = body && isObj(body['meta']) ? body['meta'] : null;
  const out = new Set<string>();
  const addList = (v: unknown): void => {
    if (!Array.isArray(v)) return;
    for (const item of v) {
      const s = asStr(item).toLowerCase();
      if (s) out.add(s);
    }
  };
  addList(node.tags);
  addList(body?.['handles']);
  addList(meta?.['tags']);
  addList(spec?.['tags']);
  return { body, spec, meta, tags: [...out] };
}

function readActorRole(agent: ClassifiedAgent | null | undefined, node: NodeRecord | null | undefined): string {
  const { body, spec, meta, tags } = actorParts(node);
  const tagRole = tags.find((t) => t.startsWith('role:'))?.slice(5) ?? '';
  return (
    asStr(agent?.role)
    || asStr(spec?.['role'])
    || asStr(meta?.['pool_role'])
    || asStr(meta?.['role'])
    || asStr(body?.['role'])
    || tagRole
  ).toLowerCase();
}

function readForkOf(
  explicit: string | undefined,
  agent: ClassifiedAgent | null | undefined,
  node: NodeRecord | null | undefined,
): string {
  if (explicit?.trim()) return bareId(explicit);
  if (agent?.forkOf?.trim()) return bareId(agent.forkOf);
  const { meta, tags } = actorParts(node);
  const raw = asStr(meta?.['fork_of']) || (tags.find((t) => t.startsWith('fork_of:'))?.slice(8) ?? '');
  return bareId(raw);
}

function isActorEphemeral(
  id: string,
  role: string,
  agent: ClassifiedAgent | null | undefined,
  node: NodeRecord | null | undefined,
): boolean {
  if (agent?.isEphemeral === true) return true;
  const { spec, meta, tags } = actorParts(node);
  if (!node || node.deleted) return agent ? false : true;
  if (role === 'standing' || role === 'service' || tags.some((t) => HARD_STANDING_TAGS.has(t))) {
    return false;
  }
  const explicit = meta?.['ephemeral'] === true
    || asStr(meta?.['lifecycle']).toLowerCase() === 'ephemeral'
    || asStr(meta?.['ephemeral_for']).length > 0
    || tags.some((t) => t === 'ephemeral' || t.startsWith('ephemeral_for:') || t.startsWith('fork_of:'));
  if (explicit) return true;
  if (STANDING_ROLES.has(role) || tags.some((t) => t === 'role:lead' || t === 'role:reviewer' || t === 'role:chat')) {
    return false;
  }
  if (spec?.['keep_alive'] === true) return false;
  return /^w-.+-a\d+$/.test(id);
}

function isRootSupervisor(role: string, node: NodeRecord | null | undefined): boolean {
  const { spec, meta, tags } = actorParts(node);
  const hasParent = Boolean(
    asStr(meta?.['parent'])
    || asStr(meta?.['parent_actor_id'])
    || asStr(meta?.['parent_agent_id'])
    || asStr(meta?.['spawned_by'])
    || asStr(spec?.['parent'])
    || tags.some((t) => t.startsWith('spawned_by:') && t.length > 11),
  );
  if (hasParent || tags.includes('user_created')) return false;
  return role === 'lead' || meta?.['is_lead'] === true || tags.includes('role:lead');
}

function readActorFlags(node: NodeRecord | null | undefined): {
  readonly offline: boolean;
  readonly retired: boolean;
  readonly manuallyStopped: boolean;
  readonly paused: boolean;
  readonly activeTurn: boolean;
} {
  const { body, meta, tags } = actorParts(node);
  const status = (asStr(meta?.['status']) || asStr(body?.['status'])).toLowerCase();
  const lifecycle = asStr(meta?.['lifecycle']).toLowerCase();
  const manuallyStopped = meta?.['manually_stopped'] === true || body?.['manually_stopped'] === true;
  const paused = meta?.['paged_out'] === true
    || status === 'paged_out'
    || status === 'paused'
    || tags.includes('paged_out');
  const retired = meta?.['retired'] === true
    || lifecycle === 'retired'
    || status === 'retired'
    || tags.includes('retired');
  const offline = tags.includes('offline')
    || meta?.['offline'] === true
    || body?.['offline'] === true
    || status === 'offline'
    || status === 'stopped';
  const activeTurn = meta?.['active_turn'] === true || body?.['active_turn'] === true;
  return { offline, retired, manuallyStopped, paused, activeTurn };
}

function isTaskNode(node: NodeRecord): boolean {
  return !node.deleted && node.tags.some((t) => t.toLowerCase() === 'task');
}

function taskStatus(node: NodeRecord): string {
  const tag = node.tags.find((t) => t.toLowerCase().startsWith('status:'));
  if (tag) return tag.slice(7).trim().toLowerCase();
  const b = isObj(node.body) ? node.body : null;
  return asStr(b?.['status']).toLowerCase() || 'todo';
}

function taskDispatchedWorker(node: NodeRecord): string {
  const b = isObj(node.body) ? node.body : null;
  return bareId(asStr(b?.['dispatched_worker']));
}

function taskDispatchedWorkers(node: NodeRecord): string[] {
  const b = isObj(node.body) ? node.body : null;
  const raw = b?.['dispatched_workers'];
  if (!Array.isArray(raw)) return [];
  const out: string[] = [];
  for (const item of raw) {
    const id = bareId(asStr(item));
    if (id) out.push(id);
  }
  return out;
}

function taskListsWorker(node: NodeRecord, key: string): boolean {
  if (normKey(taskDispatchedWorker(node)) === key) return true;
  return taskDispatchedWorkers(node).some((w) => normKey(w) === key);
}

function actorEphemeralTaskIds(node: NodeRecord | null | undefined): string[] {
  if (!node || node.deleted) return [];
  const { meta } = actorParts(node);
  const out: string[] = [];
  const push = (raw: string): void => {
    const clean = raw.trim().replace(/^node:/i, '');
    if (clean && !out.includes(clean)) out.push(clean);
  };
  push(asStr(meta?.['ephemeral_for']));
  if (asStr(meta?.['scope_kind']).toLowerCase() !== 'thread') push(asStr(meta?.['scope_id']));
  for (const t of node.tags) {
    if (t.toLowerCase().startsWith('ephemeral_for:')) push(t.slice('ephemeral_for:'.length));
  }
  return out;
}

function findBoundTask(
  key: string,
  rawNode: NodeRecord | null | undefined,
  taskNodes: readonly NodeRecord[],
): NodeRecord | null {
  const hints = actorEphemeralTaskIds(rawNode);
  if (hints.length > 0) {
    for (const hid of hints) {
      const low = hid.toLowerCase();
      const hit = taskNodes.find((n) => isTaskNode(n) && (n.id === hid || n.id.toLowerCase() === low));
      if (hit) return hit;
    }
  }
  let best: NodeRecord | null = null;
  for (const n of taskNodes) {
    if (!isTaskNode(n) || !taskListsWorker(n, key)) continue;
    if (!best || n.updated_at > best.updated_at || (n.updated_at === best.updated_at && n.version > best.version)) {
      best = n;
    }
  }
  return best;
}

function inferBinding(
  key: string,
  role: string,
  rawNode: NodeRecord | null | undefined,
  task: NodeRecord,
): RolePoolBinding {
  const { meta } = actorParts(rawNode);
  const pb = asStr(meta?.['pool_binding']).toLowerCase();
  if (pb === 'task_claim' || pb === 'task_review' || pb === 'role') return pb;
  if (taskListsWorker(task, key)) return 'task_claim';
  if (role === 'reviewer' || asStr(meta?.['pool_role']).toLowerCase() === 'reviewer') return 'task_review';
  return 'task_claim';
}

function taskParkInfo(node: NodeRecord): {
  readonly status: string;
  readonly stage: string;
  readonly parked: boolean;
  readonly userStopped: boolean;
  readonly hasSubmittedCl: boolean;
  readonly hasFailure: boolean;
  readonly title: string;
} {
  const b = isObj(node.body) ? node.body : null;
  const tags = node.tags.map((t) => t.toLowerCase());
  const status = taskStatus(node);
  const stage = asStr(b?.['parked_stage']).toLowerCase();
  const reason = asStr(b?.['parked_reason']);
  const hasParkedTag = tags.includes('parked');
  const parked = hasParkedTag
    || tags.includes('circuit-open')
    || b?.['circuit_open'] === true
    || stage.length > 0
    || reason.length > 0;
  const userStopped = stage === 'stopped'
    && !HARD_TERMINAL.has(status)
    && !HANDED_OFF.has(status)
    && (hasParkedTag || status === 'blocked');
  const hasSubmittedCl = hasPositiveCl(b?.['submitted_cl']);
  const failures = asNum(b?.['consecutive_failures']) ?? 0;
  const hasFailure = failures > 0
    || asStr(b?.['last_dispatch_error']).length > 0
    || asStr(b?.['last_submit_error']).length > 0
    || asStr(b?.['last_canary_error']).length > 0;
  return { status, stage, parked, userStopped, hasSubmittedCl, hasFailure, title: asStr(b?.['title']) };
}

function buildPauseWarning(pools: RolePoolsSnapshot | null | undefined, hasTask: boolean): string {
  if (!pools?.paused) return '';
  const reason = pools.pauseReason.trim();
  if (pools.pausedByExternalOverride) {
    const suffix = reason ? ` (${reason})` : '';
    return hasTask
      ? `Global operator pause is active${suffix}. Resuming clears stop and park latches; dispatch starts once the pause is lifted.`
      : `Global operator pause is active${suffix}. Automated task dispatch stays held until the pause is lifted.`;
  }
  if (!hasTask) return '';
  const suffix = reason ? ` (${reason})` : '';
  return `Global canary circuit breaker is open${suffix}. Resuming clears stop and park latches; non-P0 dispatch stays held until it closes.`;
}

function buildPoolPauseWarning(
  pools: RolePoolsSnapshot | null | undefined,
  snap: RolePoolSnapshot | undefined,
): string {
  const globalWarn = buildPauseWarning(pools, true);
  if (globalWarn) return globalWarn;
  const canaryHeld = (pools?.canaryCircuitOpen === true && snap?.binding === 'task_claim')
    || (snap?.paused === true && snap.stopped !== true);
  if (!canaryHeld) return '';
  const reason = (pools?.pauseReason || snap?.pauseReason || '').trim();
  const suffix = reason ? ` (${reason})` : '';
  return `Global canary circuit breaker is open${suffix}. Resuming clears the pool stop latch; non-P0 dispatch stays held until it closes.`;
}

/** Parses a `POST /api/agents/{id}/{stop,resume}` or `/api/roles/pools/{role}/{stop,resume}` payload. */
export function parseAgentLifecycle(
  raw: unknown,
  fallbackId: string,
  fallbackAction: AgentLifecycleAction,
): AgentLifecyclePayload {
  const o = isObj(raw) ? raw : {};
  const act = o['action'] === 'stop' || o['action'] === 'resume' ? o['action'] : fallbackAction;
  const taskId = asStr(o['task_id']);
  const resumeStage = asStr(o['resume_stage']);
  const pauseReason = asStr(o['pause_reason']);
  const warning = asStr(o['warning']);
  return {
    principal: asStr(o['principal']) || bareId(fallbackId),
    action: act,
    ephemeral: o['ephemeral'] === true,
    already_in_state: o['already_in_state'] === true,
    paused: o['paused'] === true,
    paused_by_external_override: o['paused_by_external_override'] === true,
    ...(typeof o['stopped'] === 'boolean' ? { stopped: o['stopped'] } : {}),
    ...(isObj(o['snapshot']) ? { snapshot: parseRolePools(o['snapshot']) } : {}),
    ...(taskId ? { task_id: taskId } : {}),
    ...(resumeStage ? { resume_stage: resumeStage } : {}),
    ...(pauseReason ? { pause_reason: pauseReason } : {}),
    ...(warning ? { warning } : {}),
  };
}

/** Collects normalized IDs of currently live (non-offline, non-paused, non-stopped) agents. */
export function collectLiveAgentIds(
  agents: readonly ClassifiedAgent[],
  actorNodes: readonly NodeRecord[],
): Set<string> {
  const byKey = new Map<string, NodeRecord>();
  for (const n of actorNodes) {
    if (!n.deleted) byKey.set(normKey(n.id), n);
  }
  const live = new Set<string>();
  for (const a of agents) {
    if (a.isPool || a.state === 'offline') continue;
    const key = normKey(a.id);
    const f = readActorFlags(byKey.get(key));
    if (!f.offline && !f.retired && !f.manuallyStopped && !f.paused) live.add(key);
  }
  return live;
}

/** Computes mutually exclusive `Stop` / `Resume` eligibility mirroring `preflight_worker_lifecycle`. */
export function resolveAgentLifecycle(input: ResolveAgentLifecycleInput): AgentLifecycleState {
  const id = bareId(input.id);
  const key = id.toLowerCase();
  const none = (ephemeral = false): AgentLifecycleState => ({
    id, action: 'none', reason: 'none', ephemeral, midTurn: false,
  });
  if (!id || input.isHuman) return none(false);
  const parsedPool = parsePoolDetailKey(id);
  if (parsedPool || input.isPool || input.agent?.isPool) {
    const poolRole = parsedPool || asStr(input.agent?.role).toLowerCase() || key;
    const poolId = `${ROLE_POOL_KEY_PREFIX}${poolRole}`;
    const pools = input.rolePools;
    const snap = pools?.enabled !== false
      ? pools?.pools.find((p) => p.role.toLowerCase() === poolRole)
      : undefined;
    const row = input.agent?.isPool ? input.agent : null;
    if (!snap && !row) {
      return { id: poolId, action: 'none', reason: 'none', ephemeral: true, isPool: true, midTurn: false };
    }
    const ratio = row ? /(\d+)\/(\d+)/.exec(row.stateLabel) : null;
    const activeCount = ratio ? Number(ratio[1]) : (snap?.activeCount ?? (row?.state === 'working' ? 1 : 0));
    const maxCount = ratio ? Number(ratio[2]) : (snap?.maxConcurrent ?? 0);
    const stopped = snap?.stopped === true || row?.state === 'offline';
    const paused = snap?.paused === true || row?.state === 'blocked';
    if (stopped || (paused && activeCount === 0)) {
      const pw = buildPoolPauseWarning(pools, snap);
      return {
        id: poolId,
        action: 'resume',
        reason: stopped ? 'stopped' : 'paused',
        ephemeral: true,
        isPool: true,
        midTurn: false,
        ...(pw ? { pauseWarning: pw } : {}),
      };
    }
    const midTurn = activeCount > 0;
    const workHint = midTurn
      ? `${activeCount}${maxCount > 0 ? `/${maxCount}` : ''} active ${activeCount === 1 ? 'instance' : 'instances'}`
      : '';
    return {
      id: poolId,
      action: 'stop',
      reason: 'running',
      ephemeral: true,
      isPool: true,
      midTurn,
      ...(workHint ? { workHint } : {}),
    };
  }

  const agent = input.agent ?? null;
  const rawNode = input.rawNode && !input.rawNode.deleted ? input.rawNode : null;
  const flags = readActorFlags(rawNode);
  const role = readActorRole(agent, rawNode);
  const forkOf = readForkOf(input.forkOf, agent, rawNode);
  const live = Boolean(agent)
    && agent!.state !== 'offline'
    && !flags.offline
    && !flags.retired
    && !flags.manuallyStopped
    && !flags.paused;
  const workHint = live
    ? (asStr(agent?.activeForm) || asStr(agent?.workingOn) || (flags.activeTurn ? 'Active turn in progress' : ''))
    : '';
  const midTurn = live && (agent!.state === 'working' || Boolean(workHint) || flags.activeTurn);

  if (forkOf) {
    if (!live) return none(true);
    return { id, action: 'stop', reason: 'running', ephemeral: true, midTurn, ...(workHint ? { workHint } : {}) };
  }

  const ephemeral = isActorEphemeral(id, role, agent, rawNode);
  if (!ephemeral) {
    if (isRootSupervisor(role, rawNode)) {
      const reason: AgentLifecycleReason = live
        ? 'running'
        : (flags.manuallyStopped ? 'stopped' : (flags.paused ? 'paused' : 'offline'));
      return {
        id,
        action: live ? 'stop' : 'resume',
        reason,
        ephemeral: false,
        midTurn: false,
        disabledReason: live
          ? 'Root supervisor hosts this swarm and cannot stop itself'
          : 'Root supervisor must be started by the host service',
      };
    }
    if (live) {
      return { id, action: 'stop', reason: 'running', ephemeral: false, midTurn, ...(workHint ? { workHint } : {}) };
    }
    const pw = buildPauseWarning(input.rolePools, false);
    const reason: AgentLifecycleReason = flags.manuallyStopped ? 'stopped' : (flags.paused ? 'paused' : 'offline');
    return { id, action: 'resume', reason, ephemeral: false, midTurn: false, ...(pw ? { pauseWarning: pw } : {}) };
  }

  const task = findBoundTask(key, rawNode, input.taskNodes);
  if (!task) {
    if (live) {
      return { id, action: 'stop', reason: 'running', ephemeral: true, midTurn, ...(workHint ? { workHint } : {}) };
    }
    if (!rawNode || (flags.retired && !flags.manuallyStopped)) return none(true);
    const pw = buildPauseWarning(input.rolePools, false);
    const reason: AgentLifecycleReason = flags.manuallyStopped ? 'stopped' : (flags.paused ? 'paused' : 'interrupted');
    return { id, action: 'resume', reason, ephemeral: true, midTurn: false, ...(pw ? { pauseWarning: pw } : {}) };
  }

  const info = taskParkInfo(task);
  const taskMeta = { taskId: task.id, ...(info.title ? { taskTitle: info.title } : {}) };
  if (live) {
    const hint = workHint || (info.status === 'in_progress' ? task.id : '');
    return { id, action: 'stop', reason: 'running', ephemeral: true, midTurn, ...taskMeta, ...(hint ? { workHint: hint } : {}) };
  }

  const binding = inferBinding(key, role, rawNode, task);
  const pw = buildPauseWarning(input.rolePools, true);
  const pauseMeta = pw ? { pauseWarning: pw } : {};

  if (binding !== 'task_claim') {
    const ineligible = HARD_TERMINAL.has(info.status)
      || (binding === 'task_review' && info.status !== 'in_review')
      || (binding === 'role' && info.status === 'approved');
    if (ineligible || (!flags.manuallyStopped && !flags.paused && flags.retired)) return none(true);
    const reason: AgentLifecycleReason = flags.manuallyStopped ? 'stopped' : (flags.paused ? 'paused' : 'interrupted');
    return { id, action: 'resume', reason, ephemeral: true, midTurn: false, resumeStage: 'dispatch', ...taskMeta, ...pauseMeta };
  }

  if (HARD_TERMINAL.has(info.status) || info.status === 'in_review') return none(true);
  const dwKey = normKey(taskDispatchedWorker(task));
  if (dwKey && dwKey !== key && input.liveAgentIds?.has(dwKey)) return none(true);

  if (info.status === 'approved') {
    if (info.hasSubmittedCl && info.parked) {
      return { id, action: 'resume', reason: 'parked', ephemeral: true, midTurn: false, resumeStage: 'canary', ...taskMeta, ...pauseMeta };
    }
    return none(true);
  }

  const resumeStage: 'dispatch' | 'canary' = info.hasSubmittedCl ? 'canary' : 'dispatch';
  if (info.status === 'blocked') {
    if (!info.parked && !flags.manuallyStopped) return none(true);
    const reason: AgentLifecycleReason = info.userStopped || (flags.manuallyStopped && !info.parked) ? 'stopped' : 'parked';
    return { id, action: 'resume', reason, ephemeral: true, midTurn: false, resumeStage, ...taskMeta, ...pauseMeta };
  }

  if (info.parked || flags.manuallyStopped || flags.paused || info.status === 'in_progress' || info.hasFailure) {
    const reason: AgentLifecycleReason = info.userStopped || flags.manuallyStopped
      ? 'stopped'
      : (info.parked ? 'parked' : (flags.paused ? 'paused' : 'interrupted'));
    return { id, action: 'resume', reason, ephemeral: true, midTurn: false, resumeStage, ...taskMeta, ...pauseMeta };
  }
  return none(true);
}

function stoppedRowLabel(state: AgentLifecycleState): { readonly label: string; readonly summary: string } {
  const label = state.reason === 'stopped' ? 'Stopped' : (state.reason === 'parked' ? 'Parked' : 'Paused');
  const head = state.reason === 'parked' && state.resumeStage === 'canary' ? 'Parked (canary)' : label;
  const summary = state.taskId ? `${head} · ${state.taskId}` : head;
  return { label, summary };
}

/**
 * Projects stopped or parked/circuit-open ephemeral task workers omitted by `projectAgents`
 * (kept separate from `classifyAgentsMood` so active counts and pet badges stay unchanged).
 */
export function projectResumableWorkerRows(
  actorNodes: readonly NodeRecord[],
  taskNodes: readonly NodeRecord[],
  projected: readonly ClassifiedAgent[],
  liveAgentIds: ReadonlySet<string>,
  rolePools?: RolePoolsSnapshot | null,
): ClassifiedAgent[] {
  const seen = new Set<string>();
  for (const a of projected) seen.add(normKey(a.id));
  const actorByKey = new Map<string, NodeRecord>();
  for (const n of actorNodes) {
    if (!n.deleted && !n.tags.includes('human') && !n.id.toLowerCase().startsWith('human:')) {
      actorByKey.set(normKey(n.id), n);
    }
  }

  const candidates = new Map<string, { readonly id: string; readonly node: NodeRecord | null; readonly task: NodeRecord | null }>();
  for (const task of taskNodes) {
    if (!isTaskNode(task)) continue;
    const info = taskParkInfo(task);
    if (!info.parked || HARD_TERMINAL.has(info.status) || info.status === 'in_review') continue;
    if (info.status === 'approved' && !info.hasSubmittedCl) continue;
    const workers = taskDispatchedWorkers(task);
    const primary = taskDispatchedWorker(task) || workers[workers.length - 1] || '';
    const key = normKey(primary);
    if (!key || seen.has(key) || liveAgentIds.has(key)) continue;
    const node = actorByKey.get(key) ?? null;
    if (!candidates.has(key)) candidates.set(key, { id: primary, node, task });
  }
  for (const [key, node] of actorByKey) {
    if (seen.has(key) || candidates.has(key)) continue;
    const flags = readActorFlags(node);
    if (!flags.manuallyStopped) continue;
    const id = bareId(node.id);
    const task = findBoundTask(key, node, taskNodes);
    if (task && inferBinding(key, readActorRole(null, node), node, task) === 'task_claim') {
      const dw = normKey(taskDispatchedWorker(task));
      if (dw && dw !== key) continue;
    }
    candidates.set(key, { id, node, task });
  }

  const out: ClassifiedAgent[] = [];
  for (const [key, cand] of candidates) {
    const lc = resolveAgentLifecycle({
      id: cand.id,
      rawNode: cand.node,
      taskNodes,
      liveAgentIds,
      ...(rolePools !== undefined ? { rolePools } : {}),
    });
    if (!lc.ephemeral || lc.action !== 'resume') continue;
    if (lc.reason !== 'stopped' && lc.reason !== 'parked') continue;
    const { body, spec, meta, tags } = actorParts(cand.node);
    const tb = cand.task && isObj(cand.task.body) ? cand.task.body : null;
    const role = readActorRole(null, cand.node) || 'worker';
    const model = asStr(spec?.['model'])
      || asStr(meta?.['model'])
      || asStr(body?.['model'])
      || asStr(tb?.['dispatched_model'])
      || (tags.find((t) => t.startsWith('model:'))?.slice(6) ?? '');
    const host = asStr(spec?.['host']) || asStr(meta?.['host']) || (tags.find((t) => t.startsWith('host:'))?.slice(5) ?? '');
    const poolRole = asStr(meta?.['pool_role']).toLowerCase();
    const { label, summary } = stoppedRowLabel(lc);
    const lastActiveMs = asNum(body?.['heartbeat_ms']) ?? cand.node?.updated_at ?? cand.task?.updated_at ?? null;
    const threadId = asStr(tb?.['thread_id']) || null;
    seen.add(key);
    out.push({
      id: cand.id,
      nodeId: cand.node ? cand.node.id : `agent:${cand.id}`,
      role,
      state: 'offline',
      stateLabel: label,
      attention: false,
      attentionReason: '',
      model,
      bucketKey: '',
      poolRisk: null,
      host,
      avatar: asStr(meta?.['avatar']) || asStr(body?.['avatar']),
      tags: ['ephemeral', lc.reason],
      endpoints: [],
      activeForm: '',
      workingOn: lc.taskId ?? '',
      lastActiveMs,
      activeThreadId: threadId,
      activeMessageId: null,
      activitySummary: summary,
      recentMessageIds: [],
      version: cand.node?.version ?? 0,
      isEphemeral: true,
      ...(poolRole ? { poolRole } : {}),
    });
  }
  return out;
}

function activePending(
  entry: LifecycleOverlayEntry | undefined,
  nowMs: number,
): LifecycleOverlayEntry['pending'] {
  const p = entry?.pending;
  if (!p) return undefined;
  if (p.phase === 'accepted' && nowMs - p.startedAtMs >= LIFECYCLE_OPTIMISTIC_TTL_MS) return undefined;
  return p;
}

/** Reconciles accepted optimistic entries once live Store/SSE state converges or TTL expires. */
export function reconcileLifecycleOverlay(
  overlay: LifecycleOverlay,
  resolve: (key: string) => AgentLifecycleState,
  nowMs: number,
  pausedNow: boolean,
): LifecycleOverlay {
  if (overlay.size === 0) return overlay;
  let next: Map<string, LifecycleOverlayEntry> | null = null;
  for (const [key, entry] of overlay) {
    let pending = activePending(entry, nowMs);
    let cur: AgentLifecycleState | null = null;
    if (pending && pending.phase === 'accepted') {
      cur = resolve(key);
      if (cur.action !== pending.action) pending = undefined;
    }
    let notice = entry.notice;
    if (notice?.fromPause) {
      if (pausedNow) {
        if (!notice.sawPaused) notice = { ...notice, sawPaused: true };
      } else if (notice.sawPaused || (cur ?? resolve(key)).action === 'stop') {
        notice = undefined;
      }
    }
    if (pending === entry.pending && notice === entry.notice) continue;
    if (!next) next = new Map(overlay);
    if (!pending && !notice) next.delete(key);
    else next.set(key, { ...(pending ? { pending } : {}), ...(notice ? { notice } : {}) });
  }
  return next ?? overlay;
}

/** Applies `Stopped` standing labels and `0ms` optimistic `Stopping…`/`Resuming…` labels to roster rows. */
export function applyLifecycleToRows(
  rows: readonly ClassifiedAgent[],
  actorNodes: readonly NodeRecord[],
  overlay: LifecycleOverlay,
  nowMs: number,
): readonly ClassifiedAgent[] {
  const actorByKey = new Map<string, NodeRecord>();
  for (const n of actorNodes) {
    if (!n.deleted) actorByKey.set(normKey(n.id), n);
  }
  let changed = false;
  const out = rows.map((row) => {
    const key = row.isPool ? row.nodeId.toLowerCase() : normKey(row.id);
    const pending = activePending(overlay.get(key), nowMs);
    if (pending) {
      changed = true;
      const label = pending.action === 'stop' ? 'Stopping…' : 'Resuming…';
      return { ...row, stateLabel: label, activeForm: label, activitySummary: label };
    }
    if (row.isPool) return row;
    if (row.state === 'offline' && row.stateLabel === 'Offline') {
      const flags = readActorFlags(actorByKey.get(key));
      if (flags.manuallyStopped) {
        changed = true;
        return { ...row, stateLabel: 'Stopped', activitySummary: 'Stopped' };
      }
      if (flags.paused) {
        changed = true;
        return { ...row, stateLabel: 'Paused', activitySummary: 'Paused' };
      }
    }
    return row;
  });
  return changed ? out : rows;
}

/** Decorates an `AgentDetailModel` with `Stopped`/`Parked` or optimistic `Stopping…`/`Resuming…` status. */
export function decorateDetailForLifecycle(
  model: AgentDetailModel,
  state: AgentLifecycleState,
  entry: LifecycleOverlayEntry | undefined,
  nowMs: number,
): AgentDetailModel {
  if (model.kind !== 'ready' || model.isHuman) return model;
  const pending = activePending(entry, nowMs);
  const keepMutable = !model.isPool
    && !model.historicalOnly
    && !model.forkOf
    && model.retired
    && state.action === 'resume'
    && (state.reason === 'stopped' || state.reason === 'parked' || state.reason === 'paused');
  const base = keepMutable ? { ...model, retired: false } : model;
  if (pending) {
    return pending.action === 'stop'
      ? { ...base, statusText: 'Stopping…', statusTone: 'warn' }
      : { ...base, statusText: 'Resuming…', statusTone: 'info' };
  }
  if (!model.isPool && state.action === 'resume') {
    if (state.reason === 'stopped') return { ...base, statusText: 'Stopped', statusTone: 'neutral' };
    if (state.reason === 'parked') return { ...base, statusText: 'Parked', statusTone: 'warn' };
    if (state.reason === 'paused') return { ...base, statusText: 'Paused', statusTone: 'neutral' };
  }
  return base;
}

/** Resolves lifecycle state for an agent ID or `pool:<role>` key against a projected roster snapshot. */
export function resolveRosterLifecycle(
  id: string,
  snap: {
    readonly baseAgents: readonly ClassifiedAgent[];
    readonly poolRows: readonly ClassifiedAgent[];
    readonly actorNodes: readonly NodeRecord[];
    readonly taskNodes: readonly NodeRecord[];
    readonly liveAgentIds: ReadonlySet<string>;
    readonly rolePools: RolePoolsSnapshot | null;
  },
  forkOf?: string,
): AgentLifecycleState {
  const key = normKey(id);
  const isPool = parsePoolDetailKey(key) !== null;
  return resolveAgentLifecycle({
    id,
    agent: isPool
      ? (snap.poolRows.find((a) => a.nodeId.toLowerCase() === key) ?? null)
      : (snap.baseAgents.find((a) => a.id.toLowerCase() === key) ?? null),
    rawNode: isPool ? null : (snap.actorNodes.find((n) => !n.deleted && normKey(n.id) === key) ?? null),
    taskNodes: snap.taskNodes,
    liveAgentIds: snap.liveAgentIds,
    rolePools: snap.rolePools,
    ...(isPool ? { isPool: true } : {}),
    ...(forkOf ? { forkOf } : {}),
  });
}

/** Formats the toast shown after a `stop` or `resume` API response settles. */
export function formatLifecycleToast(payload: AgentLifecyclePayload): { readonly tone: ToastTone; readonly message: string } {
  const isPool = parsePoolDetailKey(payload.principal) !== null;
  const handle = displayHandle(payload.principal);
  const target = isPool ? `${handle} pool` : handle;
  if (payload.action === 'stop') {
    if (payload.already_in_state) return { tone: 'info', message: `${target} is already stopped` };
    return isPool
      ? { tone: 'ok', message: `Stopped ${target} — new spawns paused and workspaces preserved` }
      : { tone: 'ok', message: `Stopping ${handle} — workspace and checkpoint preserved` };
  }
  if (payload.warning) {
    return { tone: 'warn', message: `Resume requested for ${target} — ${payload.warning}` };
  }
  if (payload.paused) {
    const why = payload.pause_reason ? ` (${payload.pause_reason})` : '';
    return { tone: 'warn', message: `Resume queued for ${target} — global pause is active${why}` };
  }
  if (payload.already_in_state) return { tone: 'info', message: `${target} is already running or queued` };
  if (payload.resume_stage === 'canary') {
    return { tone: 'ok', message: `Resuming canary promotion for ${handle}` };
  }
  return { tone: 'ok', message: isPool ? `Resumed ${target}` : `Resuming ${handle}` };
}

/** Dependencies for `createAgentLifecycleController`. */
export interface AgentLifecycleDeps {
  readonly api: AgentLifecycleApi;
  readonly now?: () => number;
  readonly onSettled?: (payload: AgentLifecyclePayload) => void;
  readonly notify?: (tone: ToastTone, message: string) => void;
  readonly isOffline?: () => boolean;
}

/** Persistent `preserveDom` controller for worker Stop/Resume actions, dialog, and detail buttons. */
export interface AgentLifecycleController {
  readonly elements: readonly HTMLElement[];
  readonly overlay: Signal<LifecycleOverlay>;
  menuItems(state: AgentLifecycleState): readonly MenuItem[];
  request(state: AgentLifecycleState, action: AgentLifecycleAction): Promise<LifecycleApiResult | null>;
  execute(id: string, action: AgentLifecycleAction, opts?: { readonly reason?: string }): Promise<LifecycleApiResult | null>;
  reconcile(resolve: (key: string) => AgentLifecycleState, nowMs: number, pausedNow: boolean): void;
  attachDetail(detailEl: HTMLElement): {
    sync(model: AgentDetailModel | null, state: AgentLifecycleState | null, nowMs: number): void;
  };
}

/** Mounts the mid-turn Stop confirmation dialog, optimistic overlay, and detail-header bindings. */
export function createAgentLifecycleController(
  doc: Document,
  sig: AbortSignal,
  deps: AgentLifecycleDeps,
): AgentLifecycleController {
  defineButton(); defineCallout(); defineIcon(); defineStack();

  const now = deps.now ?? (() => Date.now());
  const toasts = createWorkingToasts(doc, sig);
  const notify = (tone: ToastTone, message: string, wt: ImpToast | null = null): void => {
    if (deps.notify) { toasts.dismiss(wt); deps.notify(tone, message); return; }
    toasts.settle(wt, { tone, message });
  };
  const overlay = signal<LifecycleOverlay>(new Map());
  const inflight = new Map<string, { readonly action: AgentLifecycleAction; readonly promise: Promise<LifecycleApiResult | null> }>();

  const setEntry = (key: string, next: LifecycleOverlayEntry | null): void => {
    const map = new Map(overlay.peek());
    if (!next || (!next.pending && !next.notice)) map.delete(key);
    else map.set(key, next);
    overlay.value = map;
  };

  const canCall = (action: AgentLifecycleAction): boolean =>
    action === 'stop' ? typeof deps.api.stopAgent === 'function' : typeof deps.api.resumeAgent === 'function';

  const execute = (
    rawId: string,
    action: AgentLifecycleAction,
    opts?: { readonly reason?: string },
  ): Promise<LifecycleApiResult | null> => {
    const id = bareId(rawId);
    const key = id.toLowerCase();
    if (!id || sig.aborted || !canCall(action)) return Promise.resolve(null);
    if (deps.isOffline?.()) {
      notify('warn', 'Unavailable offline');
      return Promise.resolve({ ok: false, status: 0, error: 'Unavailable offline', code: 'E_OFFLINE_ONE_WAY' });
    }
    const cur = inflight.get(key);
    if (cur) return cur.action === action ? cur.promise : Promise.resolve(null);

    const startedAtMs = now();
    setEntry(key, { pending: { action, phase: 'inflight', startedAtMs } });

    const call = action === 'stop'
      ? deps.api.stopAgent!(id, opts, sig)
      : deps.api.resumeAgent!(id, sig);

    const label = displayHandle(id);
    const wt = deps.notify ? null : toasts.open(action === 'stop' ? `Stopping ${label}\u2026` : `Resuming ${label}\u2026`);
    const promise = call.then((res) => {
      inflight.delete(key);
      if (sig.aborted) { toasts.dismiss(wt); return res; }
      if (!res.ok) {
        const msg = res.error || `Failed to ${action} ${label}`;
        setEntry(key, { notice: { tone: 'danger', text: msg } });
        notify(res.status === 409 ? 'warn' : 'danger', `Could not ${action} ${label}: ${msg}`, wt);
        return res;
      }
      const data = res.data;
      const toast = formatLifecycleToast(data);
      const pauseText = action === 'resume' && (data.warning || data.paused)
        ? (data.warning || `Global pause is active${data.pause_reason ? ` (${data.pause_reason})` : ''}. Dispatch remains held until lifted.`)
        : '';
      const keepPending = !data.already_in_state && !pauseText && !data.snapshot;
      if (data.snapshot) deps.onSettled?.(data);
      setEntry(key, {
        ...(keepPending ? { pending: { action, phase: 'accepted', startedAtMs: now() } } : {}),
        ...(pauseText ? { notice: { tone: 'warning', text: pauseText, fromPause: true } } : {}),
      });
      notify(toast.tone, toast.message, wt);
      if (!data.snapshot) deps.onSettled?.(data);
      return res;
    }).catch((err: unknown) => {
      inflight.delete(key);
      if (sig.aborted) { toasts.dismiss(wt); return null; }
      const msg = err instanceof Error ? err.message : String(err);
      setEntry(key, { notice: { tone: 'danger', text: msg } });
      notify('danger', `Could not ${action} ${label}: ${msg}`, wt);
      return { ok: false, status: 0, error: msg } as LifecycleApiResult;
    });
    inflight.set(key, { action, promise });
    return promise;
  };

  // --- Mid-turn Stop Confirmation Dialog ---
  const stopDlg = doc.createElement('imp-dialog') as ImpDialog;
  stopDlg.dataset['part'] = 'agent-stop-dialog';
  stopDlg.size = 'sm';

  const body = doc.createElement('imp-stack') as ImpStack;
  body.gap = '3';
  const warn = doc.createElement('imp-callout') as ImpCallout;
  warn.tone = 'warning';
  warn.dataset['part'] = 'stop-warning';
  warn.hidden = true;
  const warnText = doc.createElement('span');
  warn.appendChild(warnText);

  const cancelBtn = doc.createElement('imp-button') as ImpButton;
  cancelBtn.variant = 'ghost';
  cancelBtn.size = 'sm';
  cancelBtn.dataset['action'] = 'cancel-stop-agent';
  cancelBtn.textContent = 'Cancel';

  const confirmBtn = doc.createElement('imp-button') as ImpButton;
  confirmBtn.variant = 'danger';
  confirmBtn.size = 'sm';
  confirmBtn.dataset['action'] = 'confirm-stop-agent';
  confirmBtn.textContent = 'Stop worker';

  const actions = doc.createElement('imp-stack') as ImpStack;
  actions.direction = 'row';
  actions.gap = '2';
  actions.justify = 'end';
  actions.wrap = true;
  actions.append(cancelBtn, confirmBtn);
  body.append(warn, actions);
  stopDlg.appendChild(body);

  let stopTarget: AgentLifecycleState | null = null;
  cancelBtn.addEventListener('click', () => {
    stopTarget = null;
    stopDlg.open = false;
  }, { signal: sig });
  confirmBtn.addEventListener('click', () => {
    const target = stopTarget;
    if (!target) return;
    stopTarget = null;
    stopDlg.open = false;
    void execute(target.id, 'stop');
  }, { signal: sig });

  const openStopConfirm = (state: AgentLifecycleState): void => {
    stopTarget = state;
    const handle = displayHandle(state.id);
    const isPool = state.isPool === true;
    stopDlg.title = isPool ? `Stop ${handle} pool?` : `Stop ${handle}?`;
    stopDlg.description = isPool
      ? 'Pauses new spawns for this pool and stops active instances until you resume it. Workspace edits, pending changes, and saved checkpoints stay intact.'
      : 'Stops the active turn and keeps this worker stopped until you resume it. Workspace edits, pending changes, and saved checkpoints stay intact.';
    confirmBtn.textContent = isPool ? 'Stop pool' : 'Stop worker';
    const detail = [state.taskId, state.workHint && state.workHint !== state.taskId ? state.workHint : '']
      .filter(Boolean)
      .join(' · ');
    warn.hidden = !detail;
    warnText.textContent = detail
      ? (isPool ? `Currently running ${detail}.` : `Currently working on ${detail}.`)
      : '';
    stopDlg.open = true;
  };

  const request = (state: AgentLifecycleState, action: AgentLifecycleAction): Promise<LifecycleApiResult | null> => {
    if (state.disabledReason || state.action !== action || !canCall(action)) return Promise.resolve(null);
    if (deps.isOffline?.()) {
      notify('warn', 'Unavailable offline');
      return Promise.resolve({ ok: false, status: 0, error: 'Unavailable offline', code: 'E_OFFLINE_ONE_WAY' });
    }
    const key = normKey(state.id);
    if (activePending(overlay.peek().get(key), now())) {
      const cur = inflight.get(key);
      return cur && cur.action === action ? cur.promise : Promise.resolve(null);
    }
    if (action === 'stop' && state.midTurn) {
      openStopConfirm(state);
      return Promise.resolve(null);
    }
    return execute(state.id, action);
  };

  const menuItems = (state: AgentLifecycleState): readonly MenuItem[] => {
    const pending = activePending(overlay.peek().get(normKey(state.id)), now());
    if (pending) {
      return [{
        id: pending.action,
        label: pending.action === 'stop' ? 'Stopping…' : 'Resuming…',
        disabled: true,
      }];
    }
    const off = Boolean(deps.isOffline?.());
    const locked = Boolean(state.disabledReason) || off;
    const sfx = off ? ' (Unavailable offline)' : '';
    if (state.action === 'stop' && canCall('stop')) {
      return [{
        id: 'stop',
        label: `${!locked && state.midTurn ? 'Stop…' : 'Stop'}${sfx}`,
        tone: 'danger',
        ...(locked ? { disabled: true } : { onSelect: () => { void request(state, 'stop'); } }),
      }];
    }
    if (state.action === 'resume' && canCall('resume')) {
      return [{
        id: 'resume',
        label: `Resume${sfx}`,
        ...(locked ? { disabled: true } : { onSelect: () => { void request(state, 'resume'); } }),
      }];
    }
    return [];
  };

  const attachDetail = (detailEl: HTMLElement) => {
    const head = detailEl.querySelector<HTMLElement>('.swarm-agent-detail-head');
    const actionsBar = head?.querySelector<HTMLElement>('[data-part="detail-actions"]') ?? null;
    const host = actionsBar ?? head;
    const anchor = host?.querySelector<HTMLElement>('[data-action="detail-change-model"]')
      ?? host?.querySelector<HTMLElement>('[data-action="edit-agent"]')
      ?? null;
    const retiredBadge = head?.querySelector<HTMLElement>('[data-part="retired-badge"]') ?? null;
    const attnBanner = detailEl.querySelector<HTMLElement>('[data-part="attention-banner"]');

    let current: AgentLifecycleState | null = null;
    const mkBtn = (action: AgentLifecycleAction, icon: IconName, label: string, variant: 'secondary' | 'primary'): ImpButton => {
      const btn = doc.createElement('imp-button') as ImpButton;
      btn.variant = variant;
      btn.size = 'sm';
      btn.iconOnly = true;
      btn.hidden = true;
      btn.dataset['action'] = `${action}-agent`;
      btn.setAttribute('aria-label', label);
      btn.title = label;
      const ic = doc.createElement('imp-icon') as ImpIcon;
      ic.setAttribute('name', icon);
      ic.setAttribute('aria-hidden', 'true');
      btn.appendChild(ic);
      btn.addEventListener('imp-action', () => {
        if (current) void request(current, action);
      }, { signal: sig });
      if (host) {
        if (anchor && anchor.parentNode === host) host.insertBefore(btn, anchor);
        else host.appendChild(btn);
      }
      return btn;
    };
    const stopBtn = mkBtn('stop', 'square', 'Stop', 'secondary');
    stopBtn.tone = 'warn';
    const resumeBtn = mkBtn('resume', 'play', 'Resume', 'primary');

    const notice = doc.createElement('imp-callout') as ImpCallout;
    notice.dataset['part'] = 'lifecycle-notice';
    notice.hidden = true;
    const noticeText = doc.createElement('span');
    notice.appendChild(noticeText);
    if (attnBanner?.parentNode) {
      attnBanner.parentNode.insertBefore(notice, attnBanner.nextSibling);
    }

    let lastNoticeSig = '';
    const syncBtn = (btn: ImpButton, show: boolean, busy: boolean, disabled: boolean, aria: string): void => {
      if (btn.hidden !== !show) btn.hidden = !show;
      if (!show) return;
      if (btn.loading !== busy) btn.loading = busy;
      const wantDisabled = busy || disabled;
      if (btn.disabled !== wantDisabled) btn.disabled = wantDisabled;
      if (btn.getAttribute('aria-label') !== aria) btn.setAttribute('aria-label', aria);
      if (btn.title !== aria) btn.title = aria;
    };
    const syncBar = (): void => {
      if (!actionsBar) return;
      const empty = Array.from(actionsBar.children).every((c) => (c as HTMLElement).hidden);
      if (actionsBar.hidden !== empty) actionsBar.hidden = empty;
    };

    return {
      sync: (model: AgentDetailModel | null, state: AgentLifecycleState | null, nowMs: number): void => {
        if (!model || model.kind !== 'ready' || model.isHuman || !state) {
          current = null;
          syncBtn(stopBtn, false, false, false, '');
          syncBtn(resumeBtn, false, false, false, '');
          syncBar();
          if (!notice.hidden) { notice.hidden = true; lastNoticeSig = ''; }
          return;
        }
        current = state;
        const entry = overlay.peek().get(normKey(state.id));
        const pending = activePending(entry, nowMs);
        const showStop = pending ? pending.action === 'stop' : (state.action === 'stop' && canCall('stop'));
        const showResume = pending ? pending.action === 'resume' : (state.action === 'resume' && canCall('resume'));
        const stopBusy = pending?.action === 'stop';
        const resumeBusy = pending?.action === 'resume';
        const off = Boolean(deps.isOffline?.());
        const reason = off ? 'Unavailable offline' : state.disabledReason;
        const locked = Boolean(reason);
        const lockSuffix = reason ? ` (${reason})` : '';
        const handle = displayHandle(state.id);
        syncBtn(stopBtn, showStop, stopBusy, locked, stopBusy ? `Stopping ${handle}` : `Stop ${handle}${lockSuffix}`);
        syncBtn(resumeBtn, showResume, resumeBusy, locked, resumeBusy ? `Resuming ${handle}` : `Resume ${handle}${lockSuffix}`);
        syncBar();

        if (retiredBadge && !model.isPool && !model.forkOf && state.action === 'resume' && state.reason === 'stopped') {
          retiredBadge.hidden = true;
        }

        const msg = entry?.notice
          ?? (state.action === 'resume' && state.pauseWarning
            ? { tone: 'warning' as CalloutTone, text: state.pauseWarning }
            : null);
        const nSig = msg ? `${msg.tone}\0${msg.text}` : '';
        if (nSig !== lastNoticeSig) {
          lastNoticeSig = nSig;
          notice.hidden = !msg;
          if (msg) {
            notice.tone = msg.tone;
            noticeText.textContent = msg.text;
          }
        }
      },
    };
  };

  return {
    elements: [stopDlg],
    overlay,
    menuItems,
    request,
    execute,
    reconcile: (resolve, nowMs, pausedNow) => {
      const cur = overlay.peek();
      const next = reconcileLifecycleOverlay(cur, resolve, nowMs, pausedNow);
      if (next !== cur) overlay.value = next;
    },
    attachDetail,
  };
}

/** Builds the shared confirmation dialog for deleting an agent record or `pool:<role>` deployment. */
export function createAgentDeleteDialog<T>(
  doc: Document,
  sig: AbortSignal,
  deps: {
    readonly isActive: (agent: ClassifiedAgent, rawNode: NodeRecord | null) => boolean;
    readonly isOffline?: () => boolean;
    readonly deleteAgent: (
      id: string,
      opts: { readonly force: boolean },
      signal: AbortSignal,
    ) => Promise<{ readonly ok: true; readonly status: number; readonly data: T } | { readonly ok: false; readonly status: number; readonly error: string }>;
    readonly onDeleted: (id: string, prevVersion: number, result: T) => void;
  },
): { readonly element: ImpDialog; sync(): void; open(agent: ClassifiedAgent, rawNode: NodeRecord | null): void } {
  defineButton(); defineCallout(); defineCheckbox(); defineStack();
  const dlg = doc.createElement('imp-dialog') as ImpDialog;
  dlg.dataset['part'] = 'agent-delete-dialog';
  dlg.size = 'sm';

  const body = doc.createElement('imp-stack') as ImpStack;
  body.gap = '3';
  const err = doc.createElement('imp-callout') as ImpCallout;
  err.tone = 'danger';
  err.dataset['part'] = 'delete-error';
  err.hidden = true;
  const errText = doc.createElement('span');
  err.appendChild(errText);

  const warn = doc.createElement('imp-callout') as ImpCallout;
  warn.tone = 'warning';
  warn.dataset['part'] = 'active-warning';
  warn.hidden = true;
  const warnText = doc.createElement('span');
  warn.appendChild(warnText);

  const forceChk = doc.createElement('imp-checkbox') as ImpCheckbox;
  forceChk.dataset['part'] = 'confirm-active';
  forceChk.hidden = true;
  const forceText = doc.createTextNode('Stop and delete this active agent');
  forceChk.appendChild(forceText);

  const cancel = doc.createElement('imp-button') as ImpButton;
  cancel.variant = 'ghost';
  cancel.size = 'sm';
  cancel.dataset['action'] = 'cancel-delete-agent';
  cancel.textContent = 'Cancel';

  const confirm = doc.createElement('imp-button') as ImpButton;
  confirm.variant = 'danger';
  confirm.size = 'sm';
  confirm.dataset['action'] = 'confirm-delete-agent';
  confirm.textContent = 'Delete agent';

  const row = doc.createElement('imp-stack') as ImpStack;
  row.direction = 'row';
  row.gap = '2';
  row.justify = 'end';
  row.wrap = true;
  row.append(cancel, confirm);
  body.append(err, warn, forceChk, row);
  dlg.appendChild(body);

  let target: { readonly id: string; readonly label: string; readonly isPool: boolean; readonly version: number; requireForce: boolean } | null = null;
  let busy = false;
  const sync = (): void => {
    const off = Boolean(deps.isOffline?.());
    confirm.loading = busy;
    confirm.disabled = busy || off || Boolean(target?.requireForce && !forceChk.checked);
    confirm.title = off ? 'Unavailable offline' : '';
    cancel.disabled = busy;
  };
  forceChk.addEventListener('imp-change', sync, { signal: sig });
  cancel.addEventListener('click', () => { if (!busy) dlg.open = false; }, { signal: sig });
  confirm.addEventListener('click', () => {
    if (busy || !target || deps.isOffline?.()) return;
    const cur = target;
    if (cur.requireForce && !forceChk.checked) return;
    err.hidden = true;
    busy = true;
    sync();
    void deps.deleteAgent(cur.id, { force: cur.requireForce || forceChk.checked }, sig).then((res) => {
      if (sig.aborted) return;
      busy = false;
      if (!res.ok) {
        if (res.status === 409) {
          cur.requireForce = true;
          warnText.textContent = cur.isPool
            ? `@${cur.label} has active instances. Confirm below to request a stop and remove this pool.`
            : `@${cur.label} is currently active. Deleting it requests a stop and clears its active assignment and review edges.`;
          warn.hidden = false;
          forceChk.hidden = false;
        }
        errText.textContent = res.error;
        err.hidden = false;
        sync();
        return;
      }
      dlg.open = false;
      sync();
      deps.onDeleted(cur.id, cur.version, res.data);
    });
  }, { signal: sig });

  return {
    element: dlg,
    sync,
    open: (agent, rawNode) => {
      const isPool = agent.isPool === true;
      if (isPool && agent.poolWritable === false) return;
      const activeSlots = isPool ? Number(/(\d+)\/\d+/.exec(agent.stateLabel)?.[1] ?? 0) : 0;
      const active = isPool ? (activeSlots > 0 || agent.state === 'working') : deps.isActive(agent, rawNode);
      const online = !isPool && agent.state !== 'offline';
      target = { id: isPool ? agent.nodeId : agent.id, label: agent.id, isPool, version: rawNode?.version ?? 1, requireForce: active };
      busy = false;
      err.hidden = true;
      forceChk.checked = false;
      forceChk.hidden = !active;
      forceText.textContent = isPool ? 'Stop active instances and delete this pool' : 'Stop and delete this active agent';
      confirm.textContent = isPool ? 'Delete pool' : 'Delete agent';
      dlg.title = isPool ? `Delete @${agent.id} pool?` : `Delete @${agent.id}?`;
      dlg.description = isPool
        ? 'This removes the pool deployment from config while keeping agent templates and sibling pools intact.'
        : 'This removes the agent record and cleans up its assignment and review edges.';
      warn.hidden = !active && !online;
      warnText.textContent = active
        ? (isPool
          ? `@${agent.id} currently has active instances (${agent.stateLabel.toLowerCase()}). Confirm below to stop them and remove the pool.`
          : `@${agent.id} is currently active (${agent.stateLabel.toLowerCase()}). Confirm below to request a stop and remove it.`)
        : (online ? `@${agent.id} appears online (${agent.stateLabel.toLowerCase()}). A delete signal will be sent to its supervisor.` : '');
      sync();
      dlg.open = true;
    },
  };
}
