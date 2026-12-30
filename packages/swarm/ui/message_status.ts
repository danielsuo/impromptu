// Live agent activity projection and read watermarks; mirrors packages/swarm/src/activity.rs.

import { type ReadonlySignal, type Signal, effect, signal, untrack } from '@imp/core/reactive.js';
import type { EdgeRecord, JsonObject, JsonValue, NodeRecord } from '@imp/core/state.js';
import type { GraphMessage } from './graph.js';
import { isGenericHumanHandle, normalizeUserHandle, stripAgentPrincipal } from './tokens.js';

/** Store tag for pending-wake nodes. */
export const TAG_SWARM_WAKE = 'swarm_wake' as const;

/** Default heartbeat staleness (s). */
export const DEFAULT_ACTIVITY_STALE_AFTER_SECS = 120;

/** Default pending-wake TTL (ms). */
export const DEFAULT_PENDING_WAKE_TTL_MS = 30_000;

const MAX_THREAD_ROOT_HOPS = 16;
const TAG_PREFIX_EPHEMERAL_FOR = 'ephemeral_for:';
const TAG_PREFIX_FORK_OF = 'fork_of:';
const FORK_ERROR_STATUSES = new Set(['error', 'denied', 'preempted', 'aborted']);
const NON_SPAWNABLE_SCHEMES = new Set(['agent', 'unix', 'http', 'https', 'ws', 'wss', 'ui', 'human', 'store']);

/** Typed live agent activity phases matching Rust `ActivityPhase`. */
export const ACTIVITY_PHASE = Object.freeze({
  looking: 'looking',
  thinking: 'thinking',
  working: 'working',
  reviewing: 'reviewing',
} as const);

/** Typed live activity phase matching Rust `ActivityPhase`. */
export type ActivityPhase = (typeof ACTIVITY_PHASE)[keyof typeof ACTIVITY_PHASE];

/** Actor `meta` keys written by `packages/swarm/src/activity.rs`. */
export const ACTIVITY_META_KEYS = Object.freeze({
  activeTurn: 'active_turn',
  activeThread: 'active_thread',
  activeNode: 'active_node',
  activeNodes: 'active_nodes',
  activePhase: 'active_phase',
  activeTurnStartedMs: 'active_turn_started_ms',
  activeSinceMs: 'active_since_ms',
  activeWakeSeq: 'active_wake_seq',
  consumedWakeSeq: 'consumed_wake_seq',
  forkConsumedSeqs: 'fork_consumed_seqs',
  lastTurnDoneMs: 'last_turn_done_ms',
  lastTurnMs: 'last_turn_ms',
  activeTool: 'active_tool',
  forkOf: 'fork_of',
  forkOriginThread: 'fork_origin_thread',
  forkOriginNode: 'fork_origin_node',
  lastTurnStatus: 'last_turn_status',
} as const);

const MISSING_MODEL_RE = /\bno (?:oop )?model\b.*\b(?:configured|registered|enabled|matched)\b/i;

/** Executing actor metadata for correlating live trace progress with a single active thread. */
export interface ActiveTurnRef {
  readonly actorId: string;
  readonly handle: string;
  readonly phase: ActivityPhase;
  readonly isReviewer: boolean;
  readonly startedMs: number;
  readonly turnStartedMs: number;
  readonly activeTool: string | null;
  readonly taskId: string | null;
  readonly exclusiveThread: boolean;
  readonly messageIds?: readonly string[];
}

/** Compact per-thread live agent activity summary matching `/api/feed` `activity`. */
export interface ThreadActivity {
  readonly phase: ActivityPhase;
  readonly agents: readonly string[];
}

/** Actionable non-running reason preventing an agent from answering a queued human wake. */
export type ThreadWaitingBlockedKind = 'unconfigured' | 'error';

/** Compact live queue summary for an unconsumed, unclaimed human message wake waiting on an agent. */
export interface ThreadWaiting {
  readonly agent: string;
  readonly ahead: number;
  readonly offline: boolean;
  readonly sinceMs: number;
  readonly blockedKind?: ThreadWaitingBlockedKind;
  readonly reason?: string;
}

/** Rendered inline status text plus full accessible tooltip/ARIA label. */
export interface FormattedThreadActivity {
  readonly text: string;
  readonly label: string;
  readonly phase: ActivityPhase;
  readonly count: number;
}

/** Rendered inline queue chip text plus full accessible tooltip/ARIA label. */
export interface FormattedThreadWaiting {
  readonly text: string;
  readonly label: string;
  readonly agent: string;
  readonly ahead: number;
  readonly offline: boolean;
  readonly blockedKind?: ThreadWaitingBlockedKind;
  readonly reason?: string;
}

/** Minimal message-to-root lookup entry consumed by `projectThreadActivity`. */
export interface MessageRootRef {
  readonly id: string;
  readonly rootId?: string | null | undefined;
  readonly replyTo?: string | null | undefined;
}

/** Minimal non-message Store node record used when walking linked tasks/reviews. */
export interface NodeLookupRef {
  readonly tags?: readonly string[];
  readonly body?: unknown;
  readonly deleted?: unknown;
}

/** Inputs for pure per-thread and per-message live agent activity projection. */
export interface ProjectThreadActivityInput {
  readonly actors: readonly NodeRecord[];
  readonly wakeNodes: readonly NodeRecord[];
  readonly messagesById: ReadonlyMap<string, MessageRootRef>;
  readonly edges?: readonly EdgeRecord[];
  readonly lookupNode?: (id: string) => NodeLookupRef | undefined;
  readonly nowMs: number;
  readonly staleAfterSecs?: number;
  readonly pendingWakeTtlMs?: number;
  /** Prior thread-level snapshot used to keep the current primary occupant pinned across SSE ticks. */
  readonly previousByThread?: ReadonlyMap<string, ThreadActivity>;
  /** Prior message-level snapshot used to keep the current primary occupant pinned across SSE ticks. */
  readonly previousByMessage?: ReadonlyMap<string, ThreadActivity>;
}

/** Output of `projectThreadActivity`, including per-message maps, waiting queue maps, and next deadline. */
export interface ThreadActivityProjection {
  readonly byThread: ReadonlyMap<string, ThreadActivity>;
  /** Per-message activity keyed by the specific woken or actively handled message `node_id`. */
  readonly byMessage: ReadonlyMap<string, ThreadActivity>;
  /** Per-thread queued human-message waiting status keyed by root message ID. */
  readonly waitingByThread: ReadonlyMap<string, ThreadWaiting>;
  /** Per-message queued human-message waiting status keyed by specific message `node_id`. */
  readonly waitingByMessage: ReadonlyMap<string, ThreadWaiting>;
  /** Earliest epoch-ms at which a currently shown wake or heartbeat expires, or `null` when idle. */
  readonly nextExpiryMs: number | null;
  /** Non-message node IDs referenced by active turns/wakes that `lookupNode` could not resolve yet. */
  readonly unresolvedRefs: readonly string[];
  /** Executing active-turn refs keyed by root thread ID (preserves `lead-f-*` `actorId` for traces). */
  readonly activeTurnsByThread: ReadonlyMap<string, readonly ActiveTurnRef[]>;
  /** Earliest positive pending-wake or active-turn timestamp keyed by root thread ID. */
  readonly startedMsByThread: ReadonlyMap<string, number>;
}

const OFFLINE_STATUSES = new Set(['offline', 'stopped', 'exited', 'dead']);
const REPLY_EDGE_KINDS = new Set(['replies_to', 'reply_to', 'parent', '']);
const PARENT_BODY_KEYS = ['reply_to', 'replyTo', 'parent_id', 'parentId'] as const;

type PlainObj = Readonly<Record<string, unknown>>;

function asObj(v: unknown): PlainObj | null {
  return v !== null && typeof v === 'object' && !Array.isArray(v) ? (v as PlainObj) : null;
}

function asStr(v: unknown): string | null {
  if (typeof v !== 'string') return null;
  const s = v.trim();
  return s.length > 0 ? s : null;
}

function asNum(v: unknown): number | null {
  return typeof v === 'number' && Number.isFinite(v) ? v : null;
}

function asSeq(v: unknown): number {
  const n = asNum(v);
  return n !== null && n > 0 ? Math.floor(n) : 0;
}

function pickField(body: PlainObj, meta: PlainObj | null, key: string): unknown {
  if (meta && key in meta && meta[key] !== undefined && meta[key] !== null) return meta[key];
  return body[key];
}

/** Strips a leading `agent:` prefix and returns the canonical bare handle. */
export function stripAgentHandle(raw: string): string {
  return stripAgentPrincipal(raw);
}

/** Parses a serialized phase string into a typed `ActivityPhase`, or `null` when unknown. */
export function parseActivityPhase(raw: unknown): ActivityPhase | null {
  if (typeof raw !== 'string') return null;
  switch (raw.trim()) {
    case ACTIVITY_PHASE.looking:
      return ACTIVITY_PHASE.looking;
    case ACTIVITY_PHASE.thinking:
      return ACTIVITY_PHASE.thinking;
    case ACTIVITY_PHASE.working:
      return ACTIVITY_PHASE.working;
    case ACTIVITY_PHASE.reviewing:
      return ACTIVITY_PHASE.reviewing;
    default:
      return null;
  }
}

/** Normalizes a candidate node/thread reference, rejecting empty and non-node principals. */
export function normalizeNodeRef(raw: unknown): string | null {
  const s = asStr(raw);
  if (!s) return null;
  const id = (s.startsWith('node:') ? s.slice('node:'.length) : s).trim();
  if (
    !id
    || id === 'human'
    || id.startsWith('human:')
    || id.startsWith('agent:')
    || id.startsWith('role:')
    || id.startsWith('supervisor:')
    || id.startsWith('state:')
    || id.startsWith('trace:')
    || id.startsWith('channel:')
  ) {
    return null;
  }
  return id;
}

function hasRole(node: NodeRecord, body: PlainObj, meta: PlainObj | null, spec: PlainObj | null, handle: string, role: string): boolean {
  const roleTag = `role:${role}`;
  for (const t of node.tags) {
    if (t.trim().toLowerCase() === roleTag) return true;
  }
  for (const slot of [meta?.['role'], spec?.['role'], body['role']]) {
    const r = asStr(slot);
    if (r && r.toLowerCase() === role) return true;
  }
  const low = handle.toLowerCase();
  return low === role || low.startsWith(`${role}-`);
}

function collectEphemeralForTasks(node: NodeRecord, body: PlainObj, meta: PlainObj | null, spec: PlainObj | null): string[] {
  const out: string[] = [];
  const seen = new Set<string>();
  const add = (raw: unknown): void => {
    const id = normalizeNodeRef(raw);
    if (id && !seen.has(id)) {
      seen.add(id);
      out.push(id);
    }
  };
  const scanTags = (tags: unknown): void => {
    if (!Array.isArray(tags)) return;
    for (const item of tags) {
      if (typeof item === 'string') {
        const trimmed = item.trim();
        if (trimmed.startsWith(TAG_PREFIX_EPHEMERAL_FOR)) {
          add(trimmed.slice(TAG_PREFIX_EPHEMERAL_FOR.length));
        }
      }
    }
  };
  scanTags(node.tags);
  scanTags(meta?.['tags']);
  scanTags(spec?.['tags']);
  add(pickField(body, meta, 'ephemeral_for'));
  return out;
}

function collectActiveNodeRefs(body: PlainObj, meta: PlainObj | null): string[] {
  const out: string[] = [];
  const seen = new Set<string>();
  const add = (raw: unknown): void => {
    const id = normalizeNodeRef(raw);
    if (id && !seen.has(id)) {
      seen.add(id);
      out.push(id);
    }
  };
  const list = pickField(body, meta, ACTIVITY_META_KEYS.activeNodes);
  if (Array.isArray(list)) {
    for (const item of list) add(item);
  }
  add(pickField(body, meta, ACTIVITY_META_KEYS.activeNode));
  return out;
}

function isHumanWakeItem(w: PlainObj): boolean {
  if (typeof w['human'] === 'boolean') return w['human'];
  const reason = asStr(w['reason']);
  return reason !== null && reason.toLowerCase() === 'human_post';
}

/** Returns `true` when a projected `swarm_wake` node contains at least one human-authored wake entry. */
export function wakeNodeHasHumanWakes(node: NodeRecord | null | undefined): boolean {
  if (!node || node.deleted) return false;
  const body = asObj(node.body);
  const wakes = body?.['wakes'];
  if (!Array.isArray(wakes)) return false;
  for (const item of wakes) {
    const w = asObj(item);
    if (w && isHumanWakeItem(w)) return true;
  }
  return false;
}

function phaseTieRank(phase: ActivityPhase): number {
  if (phase === ACTIVITY_PHASE.working) return 0;
  if (phase === ACTIVITY_PHASE.reviewing) return 1;
  if (phase === ACTIVITY_PHASE.thinking) return 2;
  return 3;
}

/** Extracts the owning trunk bare handle for a prefix-fork actor (`fork_of:<trunk>`), if any. */
export function readForkParentHandle(node: NodeRecord): string | null {
  for (const t of node.tags) {
    const s = t.trim();
    if (s.startsWith(TAG_PREFIX_FORK_OF)) {
      const h = stripAgentHandle(s.slice(TAG_PREFIX_FORK_OF.length));
      if (h) return h;
    }
  }
  const body = asObj(node.body);
  const meta = body ? asObj(body['meta']) : null;
  const raw = asStr(meta?.[ACTIVITY_META_KEYS.forkOf]);
  return raw ? (stripAgentHandle(raw) || null) : null;
}

function isSpawnableUri(raw: unknown): boolean {
  const s = asStr(raw);
  if (!s) return false;
  const i = s.indexOf('://');
  if (i <= 0) return false;
  const scheme = s.slice(0, i).toLowerCase();
  return !NON_SPAWNABLE_SCHEMES.has(scheme) && s.length > i + 3;
}

function isPagedOutWakeable(node: NodeRecord, body: PlainObj, meta: PlainObj | null, spec: PlainObj | null, status: string): boolean {
  if (meta?.['manually_stopped'] === true || !spec) return false;
  const pagedOut = meta?.['paged_out'] === true || status === 'paged_out' || node.tags.some((t) => t.trim().toLowerCase() === 'paged_out');
  if (!pagedOut) return false;
  const eps = body['endpoints'];
  if (Array.isArray(eps)) {
    const first = eps.find((e) => asStr(e) !== null);
    if (first !== undefined && !isSpawnableUri(first)) return false;
  }
  if (spec['target'] !== undefined && spec['target'] !== null) return isSpawnableUri(spec['target']);
  const hasList = (k: string): boolean => Array.isArray(spec[k]) && (spec[k] as unknown[]).some((v) => asStr(v) !== null);
  return Boolean(asStr(spec['role']) || asStr(spec['model']) || asStr(spec['command']) || hasList('cmd') || hasList('args') || asObj(spec['inproc']));
}

function classifyActorLiveness(
  node: NodeRecord,
  nowMs: number,
  staleAfterSecs: number,
): { online: boolean; wakeable: boolean; retired: boolean; heartbeatExpiryMs: number; body: PlainObj; meta: PlainObj | null; spec: PlainObj | null } | null {
  if (node.deleted) return null;
  const isAgentTag = node.tags.includes('agent');
  if ((node.id.startsWith('human:') || node.tags.includes('human')) && !isAgentTag) return null;
  if (!node.id.startsWith('agent:') && !isAgentTag && !node.tags.includes('actor')) return null;
  const body = asObj(node.body) ?? {};
  const meta = asObj(body['meta']);
  const spec = asObj(body['spec']);
  const status = (asStr(pickField(body, meta, 'status')) ?? '').toLowerCase();
  const isRetired = node.tags.includes('retired') || body['retired'] === true || meta?.['retired'] === true
    || asStr(meta?.['lifecycle']) === 'retired' || status === 'retired';
  if (isRetired) return { online: false, wakeable: false, retired: true, heartbeatExpiryMs: 0, body, meta, spec };
  const isOffline = node.tags.includes('offline') || body['offline'] === true || meta?.['offline'] === true || OFFLINE_STATUSES.has(status);
  const lastMs = asNum(pickField(body, meta, 'heartbeat_ms')) ?? asNum(pickField(body, meta, 'heartbeatMs')) ?? node.updated_at;
  const ageSecs = lastMs > 0 ? (nowMs <= lastMs ? 0 : Math.floor((nowMs - lastMs) / 1000)) : staleAfterSecs + 1;
  const online = !isOffline && lastMs > 0 && ageSecs <= staleAfterSecs;
  const wakeable = online || isPagedOutWakeable(node, body, meta, spec, status);
  const isEphemeral = node.tags.includes('ephemeral') || meta?.['ephemeral'] === true || readForkParentHandle(node) !== null;
  const ephemeralRetired = isEphemeral && !wakeable && (isOffline || meta?.['manually_stopped'] === true || ageSecs >= Math.max(staleAfterSecs, 300));
  return { online, wakeable, retired: ephemeralRetired, heartbeatExpiryMs: online ? lastMs + (staleAfterSecs + 1) * 1000 : Number.POSITIVE_INFINITY, body, meta, spec };
}

/** Returns `true` when an actor node is online or intentionally paged out with a valid respawn spec. */
export function isActorWakeableNode(node: NodeRecord, nowMs: number, staleAfterSecs = DEFAULT_ACTIVITY_STALE_AFTER_SECS): boolean {
  return classifyActorLiveness(node, nowMs, Math.max(0, Math.floor(staleAfterSecs)))?.wakeable === true;
}

interface LiveAgentEntry {
  readonly handle: string;
  readonly phase: ActivityPhase;
  readonly startedMs: number;
}

interface ResolvedTarget {
  readonly messageId: string;
  readonly rootId: string;
}

/** Sticky first-in order: earliest positive wake/turn start wins; ties break strictly by handle. */
function compareFirstIn(a: LiveAgentEntry, b: LiveAgentEntry): number {
  const at = a.startedMs > 0 ? a.startedMs : Number.MAX_SAFE_INTEGER;
  const bt = b.startedMs > 0 ? b.startedMs : Number.MAX_SAFE_INTEGER;
  if (at !== bt) return at - bt;
  return a.handle < b.handle ? -1 : (a.handle > b.handle ? 1 : 0);
}

function upsertEntry(
  buckets: Map<string, Map<string, LiveAgentEntry>>,
  key: string,
  entry: LiveAgentEntry,
): void {
  let slot = buckets.get(key);
  if (!slot) {
    slot = new Map();
    buckets.set(key, slot);
  }
  const cur = slot.get(entry.handle);
  if (!cur) {
    slot.set(entry.handle, entry);
    return;
  }
  const phase = phaseTieRank(entry.phase) < phaseTieRank(cur.phase) ? entry.phase : cur.phase;
  const startedMs = entry.startedMs > 0 && (cur.startedMs <= 0 || entry.startedMs < cur.startedMs)
    ? entry.startedMs
    : cur.startedMs;
  if (phase !== cur.phase || startedMs !== cur.startedMs) {
    slot.set(entry.handle, { handle: cur.handle, phase, startedMs });
  }
}

function finalizeBuckets(
  raw: Map<string, Map<string, LiveAgentEntry>>,
  previous?: ReadonlyMap<string, ThreadActivity>,
): Map<string, ThreadActivity> {
  const out = new Map<string, ThreadActivity>();
  for (const [id, map] of raw) {
    const entries = [...map.values()].sort(compareFirstIn);
    if (entries.length === 0) continue;
    const prevPrimaryRaw = previous?.get(id)?.agents[0];
    if (prevPrimaryRaw) {
      const prevPrimary = stripAgentHandle(prevPrimaryRaw);
      const idx = entries.findIndex((e) => e.handle === prevPrimary);
      if (idx > 0) {
        const [pinned] = entries.splice(idx, 1);
        if (pinned) entries.unshift(pinned);
      }
    }
    const primary = entries[0]!;
    out.set(id, { phase: primary.phase, agents: entries.map((e) => e.handle) });
  }
  return out;
}

type ActorBlockedState = readonly [ThreadWaitingBlockedKind, string, number?, (string | null)?];

const UNCFG: ThreadWaitingBlockedKind = 'unconfigured';
const collapseWs = (v: unknown): string => (asStr(v) ?? '').replace(/\s+/g, ' ');

function readActorBlockedState(body: PlainObj, meta: PlainObj | null): ActorBlockedState | null {
  const str = (k: string): string => collapseWs(pickField(body, meta, k));
  const sup = str('supervisor_state').toLowerCase();
  const supR = str('supervisor_reason');
  if (sup === 'waiting_for_provider') return [UNCFG, supR];
  const raw = pickField(body, meta, 'last_turn_error');
  const obj = asObj(raw);
  const err = collapseWs(obj ? obj['error'] : raw);
  const deg = sup === 'degraded';
  const r = deg ? (supR || err || 'failed to start') : err;
  if (r) return [MISSING_MODEL_RE.test(r) ? UNCFG : 'error', r, deg ? 0 : (asNum(obj?.['at']) ?? 0), deg ? null : normalizeNodeRef(obj?.['node_id'])];
  return str(ACTIVITY_META_KEYS.lastTurnStatus).toLowerCase() === 'quota_blocked'
    ? ['error', str('standing_diagnostic') || 'quota blocked']
    : null;
}

interface TargetAgentMeta {
  readonly handle: string;
  readonly consumedWakeSeq: number;
  readonly forkConsumedSeqs: ReadonlySet<number>;
  readonly lastTurnDoneMs: number;
  readonly heartbeatExpiryMs: number;
  readonly wakeable: boolean;
  readonly offline: boolean;
  readonly busy: boolean;
  readonly blocked: ActorBlockedState | null;
  readonly activeRoots: Set<string>;
  readonly activeMsgs: Set<string>;
}

interface QueuedHumanWake {
  readonly dedupKey: string;
  readonly rootId: string | null;
  readonly msgId: string | null;
  readonly nodeId: string;
  readonly sourceSeq: number;
  readonly queuedAtMs: number;
  readonly urgent: boolean;
  readonly blocked: ActorBlockedState | null;
}

function upsertWaiting(buckets: Map<string, ThreadWaiting>, key: string, cand: ThreadWaiting): void {
  const cur = buckets.get(key);
  const d = cur
    ? (+cand.offline - +cur.offline) || (+!!cand.blockedKind - +!!cur.blockedKind) || (cand.ahead - cur.ahead) || (cand.sinceMs - cur.sinceMs)
    : -1;
  if (d < 0 || (!d && cand.agent < cur!.agent)) buckets.set(key, cand);
}

interface FinishedForkWake {
  readonly originNode: string | null;
  readonly originThread: string | null;
  readonly consumedSeq: number;
  readonly doneMs: number;
}

function effectiveWakeAtMs(rawAtMs: number, nodeUpdatedAt: number, nowMs: number): number {
  if (rawAtMs <= 0) return nodeUpdatedAt;
  if (rawAtMs > nowMs && nodeUpdatedAt > 0 && nodeUpdatedAt <= nowMs) return nodeUpdatedAt;
  return rawAtMs;
}

/** Projects live per-thread and per-message agent activity and human queue status from Store nodes. */
export function projectThreadActivity(input: ProjectThreadActivityInput): ThreadActivityProjection {
  const { actors, wakeNodes, messagesById, lookupNode, nowMs } = input;
  const staleAfterSecs = Math.max(0, Math.floor(input.staleAfterSecs ?? DEFAULT_ACTIVITY_STALE_AFTER_SECS));
  const pendingWakeTtlMs = Math.max(0, input.pendingWakeTtlMs ?? DEFAULT_PENDING_WAKE_TTL_MS);

  if (actors.length === 0 || messagesById.size === 0) {
    return {
      byThread: new Map(),
      byMessage: new Map(),
      waitingByThread: new Map(),
      waitingByMessage: new Map(),
      nextExpiryMs: null,
      unresolvedRefs: [],
      activeTurnsByThread: new Map(),
      startedMsByThread: new Map(),
    };
  }

  let workingOnByActor: Map<string, string> | null = null;
  let replyEdgeBySrc: Map<string, string> | null = null;
  if (input.edges && input.edges.length > 0) {
    for (const e of input.edges) {
      const kind = e.kind.trim();
      if (kind === 'working_on') {
        const dst = normalizeNodeRef(e.dst);
        if (dst) {
          if (!workingOnByActor) workingOnByActor = new Map();
          workingOnByActor.set(e.src, dst);
        }
      } else if (REPLY_EDGE_KINDS.has(kind) && e.dst.startsWith('node:')) {
        const dst = normalizeNodeRef(e.dst);
        if (dst && dst !== e.src) {
          if (!replyEdgeBySrc) replyEdgeBySrc = new Map();
          if (!replyEdgeBySrc.has(e.src)) replyEdgeBySrc.set(e.src, dst);
        }
      }
    }
  }

  const targetCache = new Map<string, ResolvedTarget | null>();
  const unresolved = new Set<string>();
  const hasLiveLookupNode = (id: string): boolean => {
    const n = lookupNode?.(id);
    return n !== undefined && n.deleted !== true;
  };

  const resolveMsgRoot = (msg: MessageRootRef): string => {
    const start = msg.rootId ?? msg.replyTo ?? msg.id;
    let cur = start;
    const seen = new Set<string>([msg.id]);
    for (let hop = 0; hop < MAX_THREAD_ROOT_HOPS; hop++) {
      if (!cur || seen.has(cur)) break;
      seen.add(cur);
      const parent = messagesById.get(cur);
      const next = parent ? (parent.rootId ?? parent.replyTo ?? null) : (replyEdgeBySrc?.get(cur) ?? null);
      if (!next || next === cur) break;
      cur = next;
    }
    return cur || msg.id;
  };

  const resolveTarget = (raw: unknown, trackUnresolved = true): ResolvedTarget | null => {
    const start = normalizeNodeRef(raw);
    if (!start) return null;
    const cached = targetCache.get(start);
    if (cached !== undefined) return cached;

    const direct = messagesById.get(start);
    if (direct) {
      const hit: ResolvedTarget = { messageId: direct.id, rootId: resolveMsgRoot(direct) };
      targetCache.set(start, hit);
      return hit;
    }

    const seen = new Set<string>([start]);
    let curId = start;
    for (let hop = 0; hop < MAX_THREAD_ROOT_HOPS; hop++) {
      const node = lookupNode?.(curId);
      let nextId: string | null = null;
      if (!node) {
        const edgeDst = replyEdgeBySrc?.get(curId);
        if (edgeDst && edgeDst !== curId) {
          nextId = edgeDst;
        } else {
          if (trackUnresolved) unresolved.add(curId);
          targetCache.set(start, null);
          return null;
        }
      } else {
        if (node.deleted === true) {
          targetCache.set(start, null);
          return null;
        }
        if (node.tags?.includes('branch')) {
          const hit: ResolvedTarget = { messageId: curId, rootId: curId };
          targetCache.set(start, hit);
          return hit;
        }
        const b = asObj(node.body);
        if (b) {
          const bodyThread = normalizeNodeRef(b['thread_id'] ?? b['threadId']);
          for (const k of PARENT_BODY_KEYS) {
            const cand = normalizeNodeRef(b[k]);
            if (cand && cand !== curId) {
              nextId = cand;
              break;
            }
          }
          if (!nextId && bodyThread && bodyThread !== curId) nextId = bodyThread;
          if (!nextId && !bodyThread) {
            const cand = normalizeNodeRef(b['node_id']);
            if (cand && cand !== curId) nextId = cand;
          }
        }
        if (!nextId) {
          const edgeDst = replyEdgeBySrc?.get(curId);
          if (edgeDst && edgeDst !== curId) nextId = edgeDst;
        }
      }
      if (!nextId || seen.has(nextId)) break;
      const msgHit = messagesById.get(nextId);
      if (msgHit) {
        const hit: ResolvedTarget = { messageId: msgHit.id, rootId: resolveMsgRoot(msgHit) };
        targetCache.set(start, hit);
        return hit;
      }
      const subHit = targetCache.get(nextId);
      if (subHit !== undefined) {
        targetCache.set(start, subHit);
        return subHit;
      }
      seen.add(nextId);
      curId = nextId;
    }
    targetCache.set(start, null);
    return null;
  };

  const targetsById = new Map<string, TargetAgentMeta>();
  const activeForkClaims = new Map<string, { roots: Set<string>; msgs: Set<string> }>();
  const finishedForksByTrunk = new Map<string, FinishedForkWake[]>();
  const byThreadRaw = new Map<string, Map<string, LiveAgentEntry>>();
  const byMessageRaw = new Map<string, Map<string, LiveAgentEntry>>();
  const activeTurnsByThread = new Map<string, ActiveTurnRef[]>();
  const startedMsByThread = new Map<string, number>();
  let nextExpiryMs: number | null = null;

  const trackExpiry = (ts: number): void => {
    if (!Number.isFinite(ts)) return;
    if (nextExpiryMs === null || ts < nextExpiryMs) nextExpiryMs = ts;
  };
  const trackStart = (rootId: string, ts: number): void => {
    if (ts <= 0) return;
    const prev = startedMsByThread.get(rootId);
    if (prev === undefined || ts < prev) startedMsByThread.set(rootId, ts);
  };
  const claimForkWake = (
    trunk: string,
    meta: Record<string, unknown> | null,
    consumedSeq: number,
    doneMs: number,
  ): void => {
    const key = `agent:${trunk}`;
    const list = finishedForksByTrunk.get(key) ?? [];
    list.push({
      originNode: normalizeNodeRef(meta?.[ACTIVITY_META_KEYS.forkOriginNode]),
      originThread: normalizeNodeRef(meta?.[ACTIVITY_META_KEYS.forkOriginThread]),
      consumedSeq,
      doneMs,
    });
    finishedForksByTrunk.set(key, list);
  };

  for (const node of actors) {
    const live = classifyActorLiveness(node, nowMs, staleAfterSecs);
    if (!live) continue;
    const { online, wakeable, retired, heartbeatExpiryMs, body, meta, spec } = live;
    const rawHandle = stripAgentHandle(node.id);
    if (!rawHandle) continue;
    const forkParent = readForkParentHandle(node);
    const consumedWakeSeq = asSeq(pickField(body, meta, ACTIVITY_META_KEYS.consumedWakeSeq));
    const lastTurnDoneMs = asNum(pickField(body, meta, ACTIVITY_META_KEYS.lastTurnDoneMs)) ?? 0;
    const activeTurn = pickField(body, meta, ACTIVITY_META_KEYS.activeTurn) === true
      || pickField(body, meta, 'activeTurn') === true;

    if (forkParent && !activeTurn) {
      const turnStatus = asStr(meta?.[ACTIVITY_META_KEYS.lastTurnStatus]);
      const errored = turnStatus !== null && FORK_ERROR_STATUSES.has(turnStatus);
      const completed = lastTurnDoneMs > 0 || turnStatus === 'completed';
      const doneMs = Math.max(lastTurnDoneMs, asNum(meta?.['retired_at_ms']) ?? 0);
      if (!errored && completed && (consumedWakeSeq > 0 || doneMs > 0)) {
        claimForkWake(forkParent, meta, consumedWakeSeq, doneMs);
      }
    }
    if (retired && !wakeable) continue;

    const handle = forkParent && meta?.['fork_read_only'] === true ? forkParent : rawHandle;
    const canonicalId = `agent:${rawHandle}`;
    const isReviewer = hasRole(node, body, meta, spec, rawHandle, 'reviewer')
      || (forkParent !== null && hasRole(node, body, meta, spec, forkParent, 'reviewer'));
    const forkConsumedSeqs = new Set<number>();
    const rawForkSeqs = pickField(body, meta, ACTIVITY_META_KEYS.forkConsumedSeqs);
    if (Array.isArray(rawForkSeqs)) {
      for (const s of rawForkSeqs) { const n = asSeq(s); if (n > 0) forkConsumedSeqs.add(n); }
    }

    const claimedRoots = new Set<string>();
    const claimedMsgs = new Set<string>();

    if (online && activeTurn) {
      const activeRefs = collectActiveNodeRefs(body, meta);
      const targets: ResolvedTarget[] = [];
      for (const ref of activeRefs) {
        const hit = resolveTarget(ref);
        if (hit) {
          targets.push(hit);
          claimedRoots.add(hit.rootId);
          claimedMsgs.add(hit.messageId);
        } else {
          claimedRoots.add(ref);
          claimedMsgs.add(ref);
        }
      }
      const explicitThreadRaw = normalizeNodeRef(pickField(body, meta, ACTIVITY_META_KEYS.activeThread));
      const explicitThread = resolveTarget(explicitThreadRaw);
      if (explicitThread) claimedRoots.add(explicitThread.rootId);
      else if (explicitThreadRaw) claimedRoots.add(explicitThreadRaw);
      const workingOn = normalizeNodeRef(workingOnByActor?.get(node.id) ?? workingOnByActor?.get(canonicalId) ?? pickField(body, meta, 'working_on'));
      const ephTasks = collectEphemeralForTasks(node, body, meta, spec);
      let fallback: ResolvedTarget | null = null;
      if (targets.length === 0) {
        fallback = explicitThread ?? resolveTarget(workingOn);
        if (!fallback) {
          for (const taskId of ephTasks) {
            fallback = resolveTarget(taskId);
            if (fallback) break;
          }
        }
        if (!fallback && forkParent) {
          fallback = resolveTarget(meta?.[ACTIVITY_META_KEYS.forkOriginNode])
            ?? resolveTarget(meta?.[ACTIVITY_META_KEYS.forkOriginThread]);
        }
      }
      const turnStartedMs = asNum(pickField(body, meta, ACTIVITY_META_KEYS.activeTurnStartedMs))
        ?? asNum(pickField(body, meta, ACTIVITY_META_KEYS.lastTurnMs))
        ?? node.updated_at;
      const sinceMs = asNum(pickField(body, meta, ACTIVITY_META_KEYS.activeSinceMs));
      const startedMs = sinceMs !== null && sinceMs > 0
        ? (turnStartedMs > 0 ? Math.min(sinceMs, turnStartedMs) : sinceMs)
        : turnStartedMs;
      if (targets.length > 0 || fallback) {
        const parsedPhase = parseActivityPhase(pickField(body, meta, ACTIVITY_META_KEYS.activePhase));
        const activeTool = asStr(pickField(body, meta, ACTIVITY_META_KEYS.activeTool));
        const phase: ActivityPhase = parsedPhase
          ?? (activeTool ? (isReviewer ? ACTIVITY_PHASE.reviewing : ACTIVITY_PHASE.working) : ACTIVITY_PHASE.looking);
        const entry: LiveAgentEntry = { handle, phase, startedMs };
        const roots = new Set<string>();
        const msgIds: string[] = [];
        if (fallback) {
          roots.add(fallback.rootId);
          claimedRoots.add(fallback.rootId);
          upsertEntry(byThreadRaw, fallback.rootId, entry);
          const allMissing = activeRefs.length > 0 && activeRefs.every((id) => !hasLiveLookupNode(id));
          if (!allMissing) {
            claimedMsgs.add(fallback.messageId);
            upsertEntry(byMessageRaw, fallback.messageId, entry);
            msgIds.push(fallback.messageId);
          }
        } else {
          if (explicitThread && !targets.some((t) => t.rootId === explicitThread.rootId)) {
            roots.add(explicitThread.rootId);
            upsertEntry(byThreadRaw, explicitThread.rootId, entry);
          }
          for (const t of targets) {
            roots.add(t.rootId);
            upsertEntry(byThreadRaw, t.rootId, entry);
            upsertEntry(byMessageRaw, t.messageId, entry);
            msgIds.push(t.messageId);
          }
        }
        const taskId = workingOn ?? ephTasks[0] ?? activeRefs.find((r) => !messagesById.has(r)) ?? null;
        const multiThread = roots.size > 1
          || (explicitThreadRaw !== null && explicitThread === null)
          || (targets.length > 0 && activeRefs.length > targets.length);
        const turnRef: ActiveTurnRef = {
          actorId: rawHandle,
          handle,
          phase,
          isReviewer,
          startedMs,
          turnStartedMs,
          activeTool,
          taskId,
          exclusiveThread: !multiThread && roots.size === 1,
          messageIds: msgIds,
        };
        for (const rid of roots) {
          trackStart(rid, startedMs);
          const list = activeTurnsByThread.get(rid) ?? [];
          list.push(turnRef);
          activeTurnsByThread.set(rid, list);
        }
        trackExpiry(heartbeatExpiryMs);
      }
      if (forkParent) {
        const activeSeq = Math.max(consumedWakeSeq, asSeq(pickField(body, meta, ACTIVITY_META_KEYS.activeWakeSeq)));
        const activeMs = Math.max(lastTurnDoneMs, turnStartedMs, startedMs);
        if (activeSeq > 0 || activeMs > 0) claimForkWake(forkParent, meta, activeSeq, activeMs);
        if (claimedRoots.size > 0 || claimedMsgs.size > 0) {
          const fk = `agent:${forkParent}`;
          let slot = activeForkClaims.get(fk);
          if (!slot) { slot = { roots: new Set(), msgs: new Set() }; activeForkClaims.set(fk, slot); }
          for (const r of claimedRoots) slot.roots.add(r);
          for (const m of claimedMsgs) slot.msgs.add(m);
        }
      }
    }

    if (!forkParent) {
      targetsById.set(canonicalId, {
        handle,
        consumedWakeSeq,
        forkConsumedSeqs,
        lastTurnDoneMs,
        heartbeatExpiryMs,
        wakeable,
        offline: !online,
        busy: online && activeTurn,
        blocked: online && activeTurn ? null : readActorBlockedState(body, meta),
        activeRoots: claimedRoots,
        activeMsgs: claimedMsgs,
      });
    }
  }

  for (const [trunkId, claims] of activeForkClaims) {
    const t = targetsById.get(trunkId);
    if (!t) continue;
    for (const r of claims.roots) t.activeRoots.add(r);
    for (const m of claims.msgs) t.activeMsgs.add(m);
  }

  const waitingByAgent = new Map<string, QueuedHumanWake[]>();
  if (targetsById.size > 0) {
    for (const node of wakeNodes) {
      if (node.deleted) continue;
      const body = asObj(node.body);
      if (!body) continue;
      const rawTarget = asStr(body['target']);
      if (!rawTarget) continue;
      const canonicalTarget = rawTarget.startsWith('agent:') ? rawTarget : `agent:${rawTarget}`;
      const agent = targetsById.get(canonicalTarget);
      if (!agent) continue;
      const doneForks = finishedForksByTrunk.get(canonicalTarget);
      const wakes = body['wakes'];
      if (!Array.isArray(wakes)) continue;
      for (const item of wakes) {
        const w = asObj(item);
        if (!w) continue;
        const rawAt = asNum(w['at_ms']) ?? 0;
        const atMs = effectiveWakeAtMs(rawAt, node.updated_at, nowMs);
        if (atMs <= 0) continue;
        const human = isHumanWakeItem(w);
        const fresh = pendingWakeTtlMs > 0 && (atMs > nowMs || nowMs - atMs <= pendingWakeTtlMs);
        if (!human && !fresh) continue;
        const sourceSeq = asSeq(w['source_seq']);
        if (sourceSeq > 0 && (sourceSeq <= agent.consumedWakeSeq || agent.forkConsumedSeqs.has(sourceSeq))) continue;
        if (sourceSeq === 0 && agent.lastTurnDoneMs > 0 && atMs <= agent.lastTurnDoneMs) continue;
        const rawNodeId = normalizeNodeRef(w['node_id']);
        const rawThreadId = normalizeNodeRef(w['thread_id']);
        if (rawNodeId && lookupNode?.(rawNodeId)?.deleted === true) continue;
        const nodeTarget = resolveTarget(rawNodeId, false);
        const threadTarget = resolveTarget(rawThreadId, false);
        const resolvedRootId = threadTarget?.rootId ?? nodeTarget?.rootId ?? null;
        const dedupKey = resolvedRootId ?? rawThreadId ?? rawNodeId;
        if (!dedupKey) continue;
        if (doneForks?.some((f) => (f.originNode ? f.originNode === rawNodeId : f.originThread === dedupKey)
          && ((sourceSeq > 0 && f.consumedSeq > 0 && sourceSeq <= f.consumedSeq) || (sourceSeq === 0 && f.doneMs > 0 && atMs <= f.doneMs)))) {
          continue;
        }
        const visibleMsgId = nodeTarget?.messageId
          ?? ((!rawNodeId || hasLiveLookupNode(rawNodeId)) ? (threadTarget?.messageId ?? null) : null);
        const busyOtherThread = agent.busy && !agent.activeRoots.has(dedupKey);
        const b = human ? agent.blocked : null;
        const wakeBlocked = !!b && (!fresh || !(b[2]! > 0) || b[2]! >= atMs || (!!b[3] && (b[3] === rawNodeId || b[3] === dedupKey)));
        if (agent.wakeable && fresh && !busyOtherThread && !wakeBlocked) {
          if (resolvedRootId) {
            const entry: LiveAgentEntry = { handle: agent.handle, phase: ACTIVITY_PHASE.looking, startedMs: atMs };
            upsertEntry(byThreadRaw, resolvedRootId, entry);
            trackStart(resolvedRootId, atMs);
            if (visibleMsgId) upsertEntry(byMessageRaw, visibleMsgId, entry);
            trackExpiry(Math.min(atMs + pendingWakeTtlMs + 1, agent.heartbeatExpiryMs));
          }
        } else if (human) {
          const claimMsgKey = visibleMsgId ?? rawNodeId ?? dedupKey;
          const claimed = agent.activeMsgs.has(claimMsgKey)
            || (rawNodeId !== null && agent.activeMsgs.has(rawNodeId))
            || (agent.activeMsgs.size === 0 && agent.activeRoots.has(dedupKey));
          if (!claimed) {
            const rawQueued = asNum(w['queued_at_ms']);
            const queuedAtMs = rawQueued !== null && rawQueued > 0 ? rawQueued : atMs;
            const list = waitingByAgent.get(canonicalTarget) ?? [];
            list.push({
              dedupKey,
              rootId: resolvedRootId,
              msgId: visibleMsgId,
              nodeId: rawNodeId ?? dedupKey,
              sourceSeq,
              queuedAtMs,
              urgent: w['urgent'] === true,
              blocked: wakeBlocked ? agent.blocked : null,
            });
            waitingByAgent.set(canonicalTarget, list);
          }
        }
      }
    }
  }

  const byThread = finalizeBuckets(byThreadRaw, input.previousByThread);
  const byMessage = finalizeBuckets(byMessageRaw, input.previousByMessage);
  const waitingByThread = new Map<string, ThreadWaiting>();
  const waitingByMessage = new Map<string, ThreadWaiting>();
  for (const [target, list] of waitingByAgent) {
    const agent = targetsById.get(target);
    if (!agent) continue;
    list.sort((a, b) => {
      if (a.urgent !== b.urgent) return a.urgent ? -1 : 1;
      if (a.sourceSeq !== b.sourceSeq) return a.sourceSeq - b.sourceSeq;
      if (a.queuedAtMs !== b.queuedAtMs) return a.queuedAtMs - b.queuedAtMs;
      return a.nodeId < b.nodeId ? -1 : (a.nodeId > b.nodeId ? 1 : 0);
    });
    const slotByRoot = new Map<string, { ahead: number; sinceMs: number }>();
    let nextSlot = 0;
    for (const q of list) {
      let slot = slotByRoot.get(q.dedupKey);
      if (!slot) {
        slot = { ahead: nextSlot++, sinceMs: q.queuedAtMs };
        slotByRoot.set(q.dedupKey, slot);
      }
      const base = {
        agent: agent.handle,
        ahead: slot.ahead,
        offline: agent.offline,
        ...(q.blocked ? { blockedKind: q.blocked[0], ...(q.blocked[1] ? { reason: q.blocked[1] } : {}) } : {}),
      };
      if (q.rootId && !byThread.has(q.rootId)) upsertWaiting(waitingByThread, q.rootId, { ...base, sinceMs: slot.sinceMs });
      if (q.msgId && !byMessage.has(q.msgId)) upsertWaiting(waitingByMessage, q.msgId, { ...base, sinceMs: q.queuedAtMs });
    }
  }

  return {
    byThread,
    byMessage,
    waitingByThread,
    waitingByMessage,
    nextExpiryMs: byThread.size > 0 || byMessage.size > 0 ? nextExpiryMs : null,
    unresolvedRefs: [...unresolved],
    activeTurnsByThread,
    startedMsByThread,
  };
}

/** Returns `true` when any actor node currently carries `active_turn: true`. */
export function hasAnyActiveTurn(actors: readonly NodeRecord[]): boolean {
  for (const node of actors) {
    if (node.deleted) continue;
    const body = asObj(node.body);
    if (!body) continue;
    const meta = asObj(body['meta']);
    if (pickField(body, meta, ACTIVITY_META_KEYS.activeTurn) === true || pickField(body, meta, 'activeTurn') === true) {
      return true;
    }
  }
  return false;
}

/** Structural equality check for two optional `ThreadActivity` values. */
export function threadActivityEquals(a: ThreadActivity | null | undefined, b: ThreadActivity | null | undefined): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  if (a.phase !== b.phase || a.agents.length !== b.agents.length) return false;
  for (let i = 0; i < a.agents.length; i++) {
    if (a.agents[i] !== b.agents[i]) return false;
  }
  return true;
}

/** Formats a `ThreadActivity` into ultra-brief inline text plus a full accessible label/tooltip. */
export function formatThreadActivity(activity: ThreadActivity | null | undefined): FormattedThreadActivity | null {
  if (!activity || activity.agents.length === 0) return null;
  const handles: string[] = [];
  const seen = new Set<string>();
  for (const raw of activity.agents) {
    const h = stripAgentHandle(raw);
    if (h && !seen.has(h)) {
      seen.add(h);
      handles.push(h);
    }
  }
  const primary = handles[0];
  if (!primary) return null;
  const extra = handles.length - 1;
  const text = extra > 0 ? `@${primary} +${extra} ${activity.phase}…` : `@${primary} ${activity.phase}…`;
  const label = `${handles.map((h) => `@${h}`).join(', ')} ${activity.phase}…`;
  return { text, label, phase: activity.phase, count: handles.length };
}

/** Formats a `ThreadWaiting` queue entry into compact chip text plus accessible label naming `@<agent>`. */
export function formatThreadWaiting(waiting: ThreadWaiting | null | undefined): FormattedThreadWaiting | null {
  if (!waiting) return null;
  const agent = stripAgentHandle(waiting.agent);
  if (!agent) return null;
  const ahead = Math.max(0, Math.floor(waiting.ahead));
  const { offline, blockedKind } = waiting;
  const base = { agent, ahead, offline };
  if (blockedKind) {
    const raw = collapseWs(waiting.reason);
    const isU = blockedKind === UNCFG;
    const reason = isU ? raw : (raw || 'could not respond');
    const text = isU
      ? `@${agent} has no model configured \u2014 open Settings \u2192 Model Providers`
      : `@${agent} error \u00b7 ${reason.length > 96 ? `${reason.slice(0, 95).trimEnd()}\u2026` : reason}`;
    const label = isU
      ? (reason && reason !== text ? `${text} (${reason})` : text)
      : `@${agent} could not respond: ${reason}`;
    return { ...base, text, label, blockedKind, ...(reason ? { reason } : {}) };
  }
  const text = `Waiting on agent${offline ? ' \u00b7 offline' : ''}${ahead ? ` \u00b7 ${ahead} ahead` : offline ? '' : ' \u00b7 next'}`;
  const countLabel = ahead ? `${ahead} message${ahead === 1 ? '' : 's'} ahead` : 'next in queue';
  return { ...base, text, label: `Waiting on @${agent} (${offline ? 'offline, ' : ''}${countLabel})` };
}

// ---------------------------------------------------------------------------
// Per-thread read watermarks & unread reply counting (pure, zero DOM globals)
// ---------------------------------------------------------------------------

/** Persisted `ctx.state.local('persisted', ...)` key for per-thread read watermarks. */
export const THREAD_READ_STORAGE_KEY = 'swarm.thread.read' as const;

/** Upper bound on distinct per-thread cursors stored above the baseline watermark. */
export const MAX_TRACKED_THREADS = 512;

/** Upper bound on same-`seq` message IDs retained per cursor before promoting to a floor. */
const MAX_THREAD_HEAD_IDS = 32;

// Matches `graph.ts` `MONOTONIC_SEQ_MAX` to distinguish monotonic `body.seq` from epoch-ms timestamps.
const THREAD_MONOTONIC_SEQ_MAX = 1e11;
const MAX_TRACKED_CHANNELS = 256;
const CH_PENDING_PREFIX = '\0';
const PROTO_KEYS = new Set(['__proto__', 'constructor', 'prototype']);

/** Minimal reply shape needed for per-thread unread tracking. */
export type ThreadReadMessage = Pick<GraphMessage, 'id' | 'seq' | 'author' | 'pending'> & {
  readonly status?: GraphMessage['status'];
  readonly authorKind?: GraphMessage['authorKind'];
  readonly createdAt?: number;
  readonly updatedAt?: number;
  readonly version?: number;
  readonly mentions?: readonly string[];
  readonly body?: string;
  readonly isAudit?: boolean;
};

/** Monotonic read watermark cursor with optional same-`seq` head IDs or inclusive floor flag. */
export interface ThreadReadCursor {
  readonly s: number;
  readonly h?: readonly string[];
  readonly f?: true;
}

/** Versioned, JSON-serializable per-thread read state persisted via `ctx.state.local('persisted', ...)`. */
export interface PersistedThreadReadState {
  readonly v: 1;
  readonly sid: string;
  /** Optional authoritative `store_uid` used to detect replaced/reset stores on partial feeds. */
  readonly uid?: string;
  readonly b: number;
  readonly bh?: readonly string[];
  readonly bf?: true;
  readonly t: Readonly<Record<string, ThreadReadCursor>>;
  /** Optional explicit per-channel read floors (never raised by passive channel visits). */
  readonly c?: Readonly<Record<string, ThreadReadCursor>>;
}

/** Input passed to `ThreadReadStore.seed` once messages hydrate. */
export interface ThreadReadSeedInput {
  readonly storeId: string;
  readonly storeUid?: string;
  readonly messagesById: ReadonlyMap<string, ThreadReadMessage>;
  readonly headSeq: number;
  readonly complete: boolean;
  /** True for truncated/live-delta/channel-scoped snapshots (never triggers `aheadOnBoot` wipe). */
  readonly partial?: boolean;
  /** Optional extra same-space head markers (e.g. `/api/feed` `replySummaries`) for fresh/reset seeds. */
  readonly headMarkers?: readonly ThreadReadMessage[];
  readonly watermark?: number | null;
}

/** Batch monotonic floor merge input (used for server `ui_read_markers` hydration). */
export interface ThreadReadFloorMergeInput {
  readonly storeId: string;
  readonly storeUid?: string;
  readonly initBase?: number;
  readonly threads?: ReadonlyMap<string, number>;
  readonly channels?: ReadonlyMap<string, number>;
}

/** Boundary keys locating the first unread reply row inside a `swarm.thread` row list. */
export interface ThreadUnreadBoundary {
  readonly unreadAfterKey: string;
  readonly firstUnreadKey: string;
}

/** Shared reactive per-thread read watermark store scoped to a `SwarmSharedBus`. */
export interface ThreadReadStore {
  readonly state: ReadonlySignal<PersistedThreadReadState | null>;
  readonly pinnedThread: ReadonlySignal<string>;
  bind(persisted: Signal<JsonValue>, abortSignal: AbortSignal): void;
  seed(input: ThreadReadSeedInput): boolean;
  cursorFor(rootId: string, fallbackWatermark?: number | null, channelId?: string): ThreadReadCursor | null;
  channelFloor(channelId: string): ThreadReadCursor | null;
  markThreadRead(rootId: string, replies: readonly ThreadReadMessage[]): boolean;
  markChannelRead(channelId: string, markers: readonly ThreadReadMessage[]): boolean;
  mergeFloors(input: ThreadReadFloorMergeInput): boolean;
  markAllRead(
    messagesById: ReadonlyMap<string, ThreadReadMessage>,
    headSeq: number,
    storeId?: string,
  ): PersistedThreadReadState | null;
  restore(snapshot: PersistedThreadReadState | null): void;
  setPinnedOpen(owner: object, rootId: string): void;
  isPinnedOpen(rootId: string): boolean;
}

const isSafeKey = (k: string): boolean => k.length > 0 && !PROTO_KEYS.has(k);
const isValidSeq = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v) && v >= 0;
const isPlainRec = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);
const isCommittedMsg = (m: ThreadReadMessage): boolean => !m.pending && m.status !== 'failed' && isValidSeq(m.seq);

function normalizeHeadIds(raw: unknown): readonly string[] | undefined {
  if (!Array.isArray(raw) || raw.length === 0) return undefined;
  const out: string[] = [];
  for (const item of raw) {
    if (typeof item !== 'string' || !item || out.includes(item)) continue;
    out.push(item);
    if (out.length >= MAX_THREAD_HEAD_IDS) break;
  }
  return out.length > 0 ? out : undefined;
}

function makeCursor(s: number, ids?: readonly string[], floor?: boolean): ThreadReadCursor {
  if (floor || (ids && ids.length > MAX_THREAD_HEAD_IDS)) return { s, f: true };
  if (ids && ids.length > 0) return { s, h: ids };
  return { s };
}

function parseCursor(raw: unknown): ThreadReadCursor | null {
  if (!isPlainRec(raw) || !isValidSeq(raw['s'])) return null;
  if (raw['f'] === true) return { s: raw['s'], f: true };
  const h = normalizeHeadIds(raw['h']);
  return h ? { s: raw['s'], h } : { s: raw['s'] };
}

function baseCursorOf(st: PersistedThreadReadState): ThreadReadCursor {
  return makeCursor(st.b, st.bh, st.bf === true);
}

/** Returns `true` when two read cursors represent the exact same watermark. */
export function cursorEquals(a: ThreadReadCursor, b: ThreadReadCursor): boolean {
  if (a.s !== b.s || Boolean(a.f) !== Boolean(b.f)) return false;
  const ah = a.h ?? [];
  const bh = b.h ?? [];
  if (ah.length !== bh.length) return false;
  for (let i = 0; i < ah.length; i++) if (ah[i] !== bh[i]) return false;
  return true;
}

function isCursorCovered(cur: ThreadReadCursor, base: ThreadReadCursor): boolean {
  if (cur.s < base.s) return true;
  if (cur.s > base.s) return false;
  if (base.f) return true;
  if (cur.f) return false;
  const ch = cur.h;
  if (!ch || ch.length === 0) return true;
  const bh = base.h;
  if (!bh || bh.length === 0) return false;
  for (let i = 0; i < ch.length; i++) if (!bh.includes(ch[i]!)) return false;
  return true;
}

function mergeCursor(a: ThreadReadCursor, b: ThreadReadCursor): ThreadReadCursor {
  if (a.s > b.s) return a;
  if (b.s > a.s) return b;
  if (a.f || b.f) return { s: a.s, f: true };
  const ah = a.h ?? [];
  const bh = b.h ?? [];
  if (bh.length === 0) return a;
  if (ah.length === 0) return b;
  const out = ah.slice();
  for (let i = 0; i < bh.length; i++) {
    const id = bh[i]!;
    if (!out.includes(id)) {
      out.push(id);
      if (out.length > MAX_THREAD_HEAD_IDS) return { s: a.s, f: true };
    }
  }
  return out.length === ah.length ? a : { s: a.s, h: out };
}

function advanceCursor(start: ThreadReadCursor | null, msgs: Iterable<ThreadReadMessage>): ThreadReadCursor | null {
  let s = start ? start.s : -1;
  let floor = Boolean(start?.f);
  let ids: string[] | null = start?.h ? start.h.slice() : null;
  let changed = false;
  for (const m of msgs) {
    if (!isCommittedMsg(m)) continue;
    if (m.seq > s) {
      s = m.seq;
      floor = !m.id;
      ids = m.id ? [m.id] : null;
      changed = true;
    } else if (m.seq === s && !floor) {
      if (!m.id) {
        floor = true;
        ids = null;
        changed = true;
      } else {
        if (!ids) ids = [];
        if (!ids.includes(m.id)) {
          ids.push(m.id);
          changed = true;
          if (ids.length > MAX_THREAD_HEAD_IDS) {
            floor = true;
            ids = null;
          }
        }
      }
    }
  }
  if (s < 0) return start;
  if (!changed && start) return start;
  return makeCursor(s, ids ?? undefined, floor);
}

function buildHeadCursor(
  headSeq: number,
  msgs: Iterable<ThreadReadMessage>,
  extra?: readonly ThreadReadMessage[],
): ThreadReadCursor {
  const s = isValidSeq(headSeq) ? headSeq : 0;
  const ids: string[] = [];
  let floor = false;
  for (const m of msgs) {
    if (!isCommittedMsg(m) || m.seq !== s || !m.id || ids.includes(m.id)) continue;
    ids.push(m.id);
    if (ids.length > MAX_THREAD_HEAD_IDS) { floor = true; break; }
  }
  const base = makeCursor(s, ids, floor);
  return extra?.length ? (advanceCursor(base, extra) ?? base) : base;
}

function finalizeReadState(
  sid: string,
  baseIn: ThreadReadCursor,
  entries: Iterable<readonly [string, ThreadReadCursor]>,
  chEntries?: Iterable<readonly [string, ThreadReadCursor]>,
  uid?: string,
): PersistedThreadReadState {
  let base = baseIn;
  const kept: Array<[string, ThreadReadCursor]> = [];
  for (const [id, cur] of entries) {
    if (!isSafeKey(id) || isCursorCovered(cur, base)) continue;
    kept.push([id, cur]);
  }
  if (kept.length > MAX_TRACKED_THREADS) {
    // Evict the oldest cursors and raise the baseline floor so already-read threads never resurrect as unread.
    kept.sort((a, b) => a[1].s - b[1].s || a[0].localeCompare(b[0]));
    const dropCount = kept.length - MAX_TRACKED_THREADS;
    const evictedMax = kept[dropCount - 1]![1].s;
    base = mergeCursor(base, { s: evictedMax, f: true });
    kept.splice(0, dropCount);
  }
  const t: Record<string, ThreadReadCursor> = {};
  for (const [id, cur] of kept) {
    if (!isCursorCovered(cur, base)) t[id] = cur;
  }
  let c: Record<string, ThreadReadCursor> | undefined;
  if (chEntries) {
    const ck: Array<[string, ThreadReadCursor]> = [];
    for (const [id, cur] of chEntries) {
      if (isSafeKey(id) && !isCursorCovered(cur, base)) ck.push([id, cur]);
    }
    if (ck.length > MAX_TRACKED_CHANNELS) {
      ck.sort((a, b) => a[1].s - b[1].s || a[0].localeCompare(b[0]));
      ck.splice(0, ck.length - MAX_TRACKED_CHANNELS);
    }
    if (ck.length > 0) {
      c = {};
      for (const [id, cur] of ck) c[id] = cur;
    }
  }
  const cleanUid = uid?.trim();
  return {
    v: 1,
    sid: sid || 'default',
    ...(cleanUid ? { uid: cleanUid } : {}),
    b: base.s,
    ...(base.f ? { bf: true as const } : (base.h && base.h.length > 0 ? { bh: base.h } : {})),
    t,
    ...(c ? { c } : {}),
  };
}

function cursorMapEquals(
  a?: Readonly<Record<string, ThreadReadCursor>>,
  b?: Readonly<Record<string, ThreadReadCursor>>,
): boolean {
  const ak = a ? Object.keys(a) : [];
  const bk = b ? Object.keys(b) : [];
  if (ak.length !== bk.length) return false;
  for (let i = 0; i < ak.length; i++) {
    const k = ak[i]!;
    if (!Object.hasOwn(b!, k) || !cursorEquals(a![k]!, b![k]!)) return false;
  }
  return true;
}

function readStateEquals(a: PersistedThreadReadState | null, b: PersistedThreadReadState | null): boolean {
  if (a === b) return true;
  if (!a || !b || a.sid !== b.sid || (a.uid ?? '') !== (b.uid ?? '')) return false;
  return cursorEquals(baseCursorOf(a), baseCursorOf(b))
    && cursorMapEquals(a.t, b.t)
    && cursorMapEquals(a.c, b.c);
}

function mergeCursorMaps(
  a?: Readonly<Record<string, ThreadReadCursor>>,
  b?: Readonly<Record<string, ThreadReadCursor>>,
): Map<string, ThreadReadCursor> {
  const map = new Map<string, ThreadReadCursor>();
  if (a) for (const k of Object.keys(a)) if (isSafeKey(k)) map.set(k, a[k]!);
  if (b) for (const k of Object.keys(b)) {
    if (!isSafeKey(k)) continue;
    const prev = map.get(k);
    map.set(k, prev ? mergeCursor(prev, b[k]!) : b[k]!);
  }
  return map;
}

function mergeReadStates(a: PersistedThreadReadState, b: PersistedThreadReadState): PersistedThreadReadState {
  if (a.sid !== b.sid || (a.uid && b.uid && a.uid !== b.uid)) return b;
  const base = mergeCursor(baseCursorOf(a), baseCursorOf(b));
  return finalizeReadState(a.sid, base, mergeCursorMaps(a.t, b.t), mergeCursorMaps(a.c, b.c), b.uid ?? a.uid);
}

function cursorMapToJson(rec: Readonly<Record<string, ThreadReadCursor>>): Record<string, JsonValue> {
  const out: Record<string, JsonValue> = {};
  for (const k of Object.keys(rec)) {
    if (!isSafeKey(k)) continue;
    const c = rec[k]!;
    out[k] = c.f ? { s: c.s, f: true } : (c.h?.length ? { s: c.s, h: [...c.h] } : { s: c.s });
  }
  return out;
}

function toJsonState(st: PersistedThreadReadState | null): JsonValue {
  if (!st) return null;
  const out: Record<string, JsonValue> = { v: 1, sid: st.sid, b: st.b, t: cursorMapToJson(st.t) };
  if (st.uid) out['uid'] = st.uid;
  if (st.bf) out['bf'] = true;
  else if (st.bh?.length) out['bh'] = [...st.bh];
  if (st.c) out['c'] = cursorMapToJson(st.c);
  return out as JsonObject;
}

function parseCursorEntries(raw: unknown): Array<[string, ThreadReadCursor]> {
  const out: Array<[string, ThreadReadCursor]> = [];
  if (isPlainRec(raw)) {
    for (const k of Object.keys(raw)) {
      if (!isSafeKey(k)) continue;
      const cur = parseCursor(raw[k]);
      if (cur) out.push([k, cur]);
    }
  }
  return out;
}

/** Validates and normalizes a raw persisted `swarm.thread.read` JSON value (returns `null` if invalid). */
export function parsePersistedThreadReadState(raw: unknown): PersistedThreadReadState | null {
  if (!isPlainRec(raw) || raw['v'] !== 1 || !isValidSeq(raw['b'])) return null;
  const sid = typeof raw['sid'] === 'string' && raw['sid'].trim() ? raw['sid'].trim() : 'default';
  const uid = typeof raw['uid'] === 'string' && raw['uid'].trim() ? raw['uid'].trim() : undefined;
  const base = raw['bf'] === true
    ? makeCursor(raw['b'], undefined, true)
    : makeCursor(raw['b'], normalizeHeadIds(raw['bh']), false);
  return finalizeReadState(sid, base, parseCursorEntries(raw['t']), parseCursorEntries(raw['c']), uid);
}

/** Returns `true` when `reply` was authored by the current viewer (including generic human handles). */
export function isSelfReplyAuthor(reply: Pick<ThreadReadMessage, 'author' | 'authorKind'>, selfLower: string): boolean {
  if (reply.authorKind === 'agent' || reply.authorKind === 'system') return false;
  const a = reply.author.trim().toLowerCase();
  if (!a || a.startsWith('agent:') || a.startsWith('system:') || a.startsWith('role:')) return false;
  if (a === selfLower || isGenericHumanHandle(a)) return true;
  if (a.startsWith('human:')) {
    const h = normalizeUserHandle(a);
    return h === selfLower || isGenericHumanHandle(h);
  }
  return false;
}

/** Returns `true` when `reply` is a committed reply from another actor strictly after `cursor`. */
export function isThreadReplyUnread(
  reply: ThreadReadMessage,
  cursor: ThreadReadCursor | null | undefined,
  selfId: string,
): boolean {
  if (!cursor || !isCommittedMsg(reply)) return false;
  if (reply.seq < cursor.s) return false;
  if (reply.seq === cursor.s && (cursor.f || (cursor.h?.includes(reply.id) ?? false))) return false;
  const selfLower = normalizeUserHandle(selfId) || 'user';
  return !isSelfReplyAuthor(reply, selfLower);
}

/** Counts unique unread replies in `replies` against `cursor`, excluding self, pending, failed, and duplicates. */
export function countUnreadThreadReplies(
  replies: readonly ThreadReadMessage[],
  cursor: ThreadReadCursor | null | undefined,
  selfId: string,
): number {
  if (!cursor || replies.length === 0) return 0;
  const selfLower = normalizeUserHandle(selfId) || 'user';
  let count = 0;
  let seen: Set<string> | null = null;
  for (let i = 0; i < replies.length; i++) {
    const r = replies[i]!;
    if (!isCommittedMsg(r) || r.seq < cursor.s) continue;
    if (r.seq === cursor.s && (cursor.f || (cursor.h?.includes(r.id) ?? false))) continue;
    if (isSelfReplyAuthor(r, selfLower)) continue;
    if (replies.length > 1 && r.id) {
      if (!seen) seen = new Set<string>();
      if (seen.has(r.id)) continue;
      seen.add(r.id);
    }
    count++;
  }
  return count;
}

/** Creates an isolated, reactive `ThreadReadStore` with optional `ctx.state.local('persisted', ...)` binding. */
export function createThreadReadStore(): ThreadReadStore {
  const stateSig = signal<PersistedThreadReadState | null>(null);
  const pinnedSig = signal<string>('');
  const bound = new Set<Signal<JsonValue>>();
  const pendingReads = new Map<string, ThreadReadCursor>();
  let pinOwner: object | null = null;
  let verifiedInitial = false;
  let writing = false;

  const flush = (next: PersistedThreadReadState | null, skip?: Signal<JsonValue>): void => {
    if (bound.size === 0) return;
    const payload = toJsonState(next);
    writing = true;
    try {
      for (const s of bound) {
        if (s === skip) continue;
        try { s.value = payload; } catch { /* tainted widget */ }
      }
    } finally {
      writing = false;
    }
  };

  const applyPending = (st: PersistedThreadReadState): PersistedThreadReadState => {
    if (pendingReads.size === 0) return st;
    const tMap = mergeCursorMaps(st.t);
    const cMap = mergeCursorMaps(st.c);
    for (const [k, cur] of pendingReads) {
      const isCh = k.startsWith(CH_PENDING_PREFIX);
      const map = isCh ? cMap : tMap;
      const key = isCh ? k.slice(1) : k;
      const prev = map.get(key);
      map.set(key, prev ? mergeCursor(prev, cur) : cur);
    }
    pendingReads.clear();
    return finalizeReadState(st.sid, baseCursorOf(st), tMap, cMap, st.uid);
  };

  const commit = (next: PersistedThreadReadState | null, persist = true, skip?: Signal<JsonValue>): boolean => {
    const cur = stateSig.peek();
    if (readStateEquals(cur, next)) return false;
    stateSig.value = next;
    if (persist) flush(next, skip);
    return true;
  };

  const ownCursor = (rec: Readonly<Record<string, ThreadReadCursor>> | undefined, k: string): ThreadReadCursor | undefined =>
    rec && isSafeKey(k) && Object.hasOwn(rec, k) ? rec[k] : undefined;

  const lookupCursor = (
    st: PersistedThreadReadState | null,
    rootId: string,
    fbWm?: number | null,
    channelId?: string,
  ): ThreadReadCursor | null => {
    const clean = rootId.trim();
    const ch = channelId?.trim() ?? '';
    let out: ThreadReadCursor | null = st ? baseCursorOf(st) : (isValidSeq(fbWm) ? { s: fbWm, f: true } : null);
    const cc = st ? ownCursor(st.c, ch) : (isSafeKey(ch) ? pendingReads.get(CH_PENDING_PREFIX + ch) : undefined);
    if (cc) out = out ? mergeCursor(out, cc) : cc;
    const tc = st ? ownCursor(st.t, clean) : (isSafeKey(clean) ? pendingReads.get(clean) : undefined);
    if (tc) out = out ? mergeCursor(out, tc) : tc;
    return out;
  };

  const markKey = (id: string, msgs: readonly ThreadReadMessage[], isCh: boolean): boolean => {
    const clean = id.trim();
    if (!isSafeKey(clean) || msgs.length === 0) return false;
    const cur = stateSig.peek();
    if (!cur) {
      const pk = isCh ? CH_PENDING_PREFIX + clean : clean;
      const prev = pendingReads.get(pk) ?? null;
      const nextCur = advanceCursor(prev, msgs);
      if (!nextCur || (prev && cursorEquals(prev, nextCur))) return false;
      pendingReads.set(pk, nextCur);
      return true;
    }
    const prevEff = lookupCursor(cur, isCh ? '' : clean, null, isCh ? clean : undefined)!;
    const nextCur = advanceCursor(prevEff, msgs);
    if (!nextCur || isCursorCovered(nextCur, prevEff)) return false;
    const map = mergeCursorMaps(isCh ? cur.c : cur.t);
    map.set(clean, nextCur);
    return commit(finalizeReadState(
      cur.sid,
      baseCursorOf(cur),
      isCh ? Object.entries(cur.t) : map,
      isCh ? map : (cur.c ? Object.entries(cur.c) : undefined),
      cur.uid,
    ), true);
  };

  return {
    state: stateSig,
    pinnedThread: pinnedSig,
    bind(persisted, abortSignal) {
      if (abortSignal.aborted) return;
      bound.add(persisted);
      abortSignal.addEventListener('abort', () => { bound.delete(persisted); }, { once: true });
      let initialized = false;
      effect(() => {
        const raw = persisted.value;
        if (writing) return;
        untrack(() => {
          const incoming = parsePersistedThreadReadState(raw);
          const cur = stateSig.peek();
          if (incoming) {
            const merged = applyPending(cur ? mergeReadStates(cur, incoming) : incoming);
            const changed = commit(merged, false);
            if (changed || !readStateEquals(merged, incoming)) {
              flush(merged, readStateEquals(merged, incoming) ? persisted : undefined);
            }
          } else if (!initialized && cur !== null) {
            flush(cur);
          } else if (initialized && raw === null && (cur !== null || pendingReads.size > 0)) {
            verifiedInitial = false;
            pendingReads.clear();
            commit(null, false);
          }
          initialized = true;
        });
      }, { signal: abortSignal, lane: 'P0' });
    },
    seed(input) {
      if (!input.complete) return false;
      const sid = input.storeId.trim() || 'default';
      const uid = input.storeUid?.trim() || undefined;
      const partial = input.partial === true;
      const headSeq = isValidSeq(input.headSeq) ? input.headSeq : 0;
      const cur = stateSig.peek();
      if (cur !== null) {
        const spaceMismatch = headSeq > 0 && cur.b > 0
          && (cur.b >= THREAD_MONOTONIC_SEQ_MAX) !== (headSeq >= THREAD_MONOTONIC_SEQ_MAX);
        const uidMismatch = Boolean(uid && cur.uid && cur.uid !== uid);
        const aheadOnBoot = !partial && !verifiedInitial && cur.b > headSeq;
        if (!partial) verifiedInitial = true;
        if (cur.sid !== sid || uidMismatch || spaceMismatch || aheadOnBoot) {
          if (cur.sid !== sid || uidMismatch) pendingReads.clear();
          const head = buildHeadCursor(headSeq, input.messagesById.values(), input.headMarkers);
          return commit(applyPending(finalizeReadState(sid, head, [], undefined, uid)), true);
        }
        const nextUid = cur.uid ?? uid;
        if (pendingReads.size > 0 || nextUid !== cur.uid) {
          const stamped = nextUid && nextUid !== cur.uid ? { ...cur, uid: nextUid } : cur;
          return commit(applyPending(stamped), true);
        }
        return false;
      }
      if (!partial) verifiedInitial = true;
      const wm = input.watermark;
      const wmValid = isValidSeq(wm)
        && (headSeq === 0 || ((partial || wm <= headSeq) && (wm === 0 || (wm >= THREAD_MONOTONIC_SEQ_MAX) === (headSeq >= THREAD_MONOTONIC_SEQ_MAX))));
      const base = wmValid
        ? ({ s: wm, f: true as const })
        : buildHeadCursor(headSeq, input.messagesById.values(), input.headMarkers);
      return commit(applyPending(finalizeReadState(sid, base, [], undefined, uid)), true);
    },
    cursorFor(rootId, fallbackWatermark, channelId) {
      return lookupCursor(stateSig.peek(), rootId, fallbackWatermark, channelId);
    },
    channelFloor(channelId) {
      const ch = channelId.trim();
      const st = stateSig.peek();
      return (st ? ownCursor(st.c, ch) : (isSafeKey(ch) ? pendingReads.get(CH_PENDING_PREFIX + ch) : undefined)) ?? null;
    },
    markThreadRead: (rootId, replies) => markKey(rootId, replies, false),
    markChannelRead: (channelId, markers) => markKey(channelId, markers, true),
    mergeFloors(input) {
      const sid = input.storeId.trim() || 'default';
      const uid = input.storeUid?.trim() || undefined;
      const cur = stateSig.peek();
      if (cur && (cur.sid !== sid || (uid && cur.uid && cur.uid !== uid))) return false;
      if (!cur && !isValidSeq(input.initBase)) {
        let changed = false;
        const putPend = (src: ReadonlyMap<string, number> | undefined, pfx: string): void => {
          if (!src) return;
          for (const [k, s] of src) {
            const clean = k.trim();
            if (!isSafeKey(clean) || !isValidSeq(s) || s <= 0) continue;
            const pk = pfx + clean;
            if (s > (pendingReads.get(pk)?.s ?? -1)) { pendingReads.set(pk, { s, f: true }); changed = true; }
          }
        };
        putPend(input.threads, '');
        putPend(input.channels, CH_PENDING_PREFIX);
        return changed;
      }
      const baseSt = cur ?? applyPending(finalizeReadState(sid, { s: input.initBase!, f: true }, [], undefined, uid));
      const tMap = mergeCursorMaps(baseSt.t);
      const cMap = mergeCursorMaps(baseSt.c);
      let dirty = cur === null;
      const apply = (src: ReadonlyMap<string, number> | undefined, dst: Map<string, ThreadReadCursor>): void => {
        if (!src) return;
        for (const [k, s] of src) {
          const clean = k.trim();
          if (!isSafeKey(clean) || !isValidSeq(s) || s <= baseSt.b) continue;
          // Strict `>` preserves local same-seq `h` head IDs instead of widening them into a floor.
          if (s > (dst.get(clean)?.s ?? baseSt.b)) { dst.set(clean, { s, f: true }); dirty = true; }
        }
      };
      apply(input.threads, tMap);
      apply(input.channels, cMap);
      const nextUid = baseSt.uid ?? uid;
      if (!dirty && nextUid === baseSt.uid && pendingReads.size === 0) return false;
      return commit(applyPending(finalizeReadState(baseSt.sid, baseCursorOf(baseSt), tMap, cMap, nextUid)), true);
    },
    markAllRead(messagesById, headSeq, storeId) {
      const prev = stateSig.peek();
      const sid = (storeId?.trim() || prev?.sid || 'default');
      const head = buildHeadCursor(headSeq, messagesById.values());
      const same = Boolean(prev && prev.sid === sid);
      const base = same ? mergeCursor(baseCursorOf(prev!), head) : head;
      pendingReads.clear();
      verifiedInitial = true;
      commit(finalizeReadState(
        sid,
        base,
        same ? Object.entries(prev!.t) : [],
        same && prev!.c ? Object.entries(prev!.c) : undefined,
        same ? prev!.uid : undefined,
      ), true);
      return prev;
    },
    restore(snapshot) {
      pendingReads.clear();
      verifiedInitial = snapshot !== null;
      commit(snapshot, true);
    },
    setPinnedOpen(owner, rootId) {
      const clean = rootId.trim();
      if (clean) {
        pinOwner = owner;
        if (pinnedSig.peek() !== clean) pinnedSig.value = clean;
      } else if (pinOwner === owner || pinOwner === null) {
        pinOwner = null;
        if (pinnedSig.peek() !== '') pinnedSig.value = '';
      }
    },
    isPinnedOpen(rootId) {
      const clean = rootId.trim();
      return clean.length > 0 && pinnedSig.peek() === clean;
    },
  };
}

const busThreadReadStores = new WeakMap<object, ThreadReadStore>();

/** Returns the shared `ThreadReadStore` attached to a `SwarmSharedBus` instance. */
export function acquireThreadReadStore(bus: object): ThreadReadStore {
  let store = busThreadReadStores.get(bus);
  if (!store) {
    store = createThreadReadStore();
    busThreadReadStores.set(bus, store);
  }
  return store;
}
