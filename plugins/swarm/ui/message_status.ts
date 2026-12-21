// Live pre-LLM per-thread and per-message agent activity projection, formatting, and in-place DOM
// sync for swarm.feed and swarm.thread. Mirrors plugins/swarm/src/activity.rs (typed phases,
// deterministic sticky first-in ordering, TTL/liveness parity).

import type { EdgeRecord, NodeRecord } from '@imp/core/state.js';

/** Tag applied (alongside `state`) to projected per-agent pending-wake nodes in Store. */
export const TAG_SWARM_WAKE = 'swarm_wake' as const;

/** Default agent heartbeat staleness threshold (seconds), matching Rust `DEFAULT_STALE_AFTER_SECS`. */
export const DEFAULT_ACTIVITY_STALE_AFTER_SECS = 120;

/** Default TTL (ms) for an unconsumed `wake.deliver`, matching Rust `DEFAULT_PENDING_WAKE_TTL_MS`. */
export const DEFAULT_PENDING_WAKE_TTL_MS = 30_000;

const MAX_THREAD_ROOT_HOPS = 16;
const MAX_ACTIVE_NODE_REFS = 16;
const TAG_PREFIX_EPHEMERAL_FOR = 'ephemeral_for:';

/** Typed live agent activity phases matching Rust `ActivityPhase`. */
export const ACTIVITY_PHASE = Object.freeze({
  looking: 'looking',
  working: 'working',
  reviewing: 'reviewing',
} as const);

/** Typed live activity phase matching Rust `ActivityPhase`. */
export type ActivityPhase = (typeof ACTIVITY_PHASE)[keyof typeof ACTIVITY_PHASE];

/** Actor `meta` keys written by `plugins/swarm/src/activity.rs`. */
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
  lastTurnDoneMs: 'last_turn_done_ms',
  lastTurnMs: 'last_turn_ms',
  activeTool: 'active_tool',
} as const);

/** Compact per-thread live agent activity summary matching `/api/feed` `activity`. */
export interface ThreadActivity {
  readonly phase: ActivityPhase;
  readonly agents: readonly string[];
}

/** Rendered inline status text plus full accessible tooltip/ARIA label. */
export interface FormattedThreadActivity {
  readonly text: string;
  readonly label: string;
  readonly phase: ActivityPhase;
  readonly count: number;
}

/** Minimal message-to-root lookup entry consumed by `projectThreadActivity`. */
export interface MessageRootRef {
  readonly id: string;
  readonly rootId?: string | null | undefined;
  readonly replyTo?: string | null | undefined;
}

/** Minimal non-message Store node record used when walking linked tasks/reviews. */
export interface NodeLookupRef {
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

/** Output of `projectThreadActivity`, including per-message map and next TTL/heartbeat deadline. */
export interface ThreadActivityProjection {
  readonly byThread: ReadonlyMap<string, ThreadActivity>;
  /** Per-message activity keyed by the specific woken or actively handled message `node_id`. */
  readonly byMessage: ReadonlyMap<string, ThreadActivity>;
  /** Earliest epoch-ms at which a currently shown wake or heartbeat expires, or `null` when idle. */
  readonly nextExpiryMs: number | null;
  /** Non-message node IDs referenced by active turns/wakes that `lookupNode` could not resolve yet. */
  readonly unresolvedRefs: readonly string[];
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
  const s = raw.trim();
  return (s.startsWith('agent:') ? s.slice('agent:'.length) : s).trim();
}

/** Parses a serialized phase string into a typed `ActivityPhase`, or `null` when unknown. */
export function parseActivityPhase(raw: unknown): ActivityPhase | null {
  if (typeof raw !== 'string') return null;
  switch (raw.trim()) {
    case ACTIVITY_PHASE.looking:
      return ACTIVITY_PHASE.looking;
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
  const add = (raw: unknown): void => {
    if (out.length >= MAX_ACTIVE_NODE_REFS) return;
    const id = normalizeNodeRef(raw);
    if (id && !out.includes(id)) out.push(id);
  };
  const list = pickField(body, meta, ACTIVITY_META_KEYS.activeNodes);
  if (Array.isArray(list)) {
    for (const item of list) add(item);
  }
  add(pickField(body, meta, ACTIVITY_META_KEYS.activeNode));
  return out;
}

function phaseTieRank(phase: ActivityPhase): number {
  if (phase === ACTIVITY_PHASE.working) return 0;
  if (phase === ACTIVITY_PHASE.reviewing) return 1;
  return 2;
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

interface OnlineAgentMeta {
  readonly handle: string;
  readonly consumedWakeSeq: number;
  readonly lastTurnDoneMs: number;
  readonly heartbeatExpiryMs: number;
}

function effectiveWakeAtMs(rawAtMs: number, nodeUpdatedAt: number, nowMs: number): number {
  if (rawAtMs <= 0) return nodeUpdatedAt;
  if (rawAtMs > nowMs && nodeUpdatedAt > 0 && nodeUpdatedAt <= nowMs) return nodeUpdatedAt;
  return rawAtMs;
}

/** Projects live per-thread and per-message agent activity from Store actor and `swarm_wake` nodes. */
export function projectThreadActivity(input: ProjectThreadActivityInput): ThreadActivityProjection {
  const { actors, wakeNodes, messagesById, lookupNode, nowMs } = input;
  const staleAfterSecs = Math.max(0, Math.floor(input.staleAfterSecs ?? DEFAULT_ACTIVITY_STALE_AFTER_SECS));
  const pendingWakeTtlMs = Math.max(0, input.pendingWakeTtlMs ?? DEFAULT_PENDING_WAKE_TTL_MS);

  if (actors.length === 0 || messagesById.size === 0) {
    return { byThread: new Map(), byMessage: new Map(), nextExpiryMs: null, unresolvedRefs: [] };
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

  const resolveTarget = (raw: unknown): ResolvedTarget | null => {
    const start = normalizeNodeRef(raw);
    if (!start) return null;
    const cached = targetCache.get(start);
    if (cached !== undefined) return cached;

    const direct = messagesById.get(start);
    if (direct) {
      const hit: ResolvedTarget = { messageId: direct.id, rootId: direct.rootId ?? direct.id };
      targetCache.set(start, hit);
      return hit;
    }

    const seen = new Set<string>([start]);
    let curId = start;
    for (let hop = 0; hop < MAX_THREAD_ROOT_HOPS; hop++) {
      const node = lookupNode?.(curId);
      if (!node) {
        unresolved.add(curId);
        targetCache.set(start, null);
        return null;
      }
      if (node.deleted === true) {
        targetCache.set(start, null);
        return null;
      }
      const b = asObj(node.body);
      let nextId: string | null = null;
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
      if (!nextId || seen.has(nextId)) break;
      const msgHit = messagesById.get(nextId);
      if (msgHit) {
        const hit: ResolvedTarget = { messageId: msgHit.id, rootId: msgHit.rootId ?? msgHit.id };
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

  const onlineById = new Map<string, OnlineAgentMeta>();
  const byThreadRaw = new Map<string, Map<string, LiveAgentEntry>>();
  const byMessageRaw = new Map<string, Map<string, LiveAgentEntry>>();
  let nextExpiryMs: number | null = null;

  const trackExpiry = (ts: number): void => {
    if (!Number.isFinite(ts)) return;
    if (nextExpiryMs === null || ts < nextExpiryMs) nextExpiryMs = ts;
  };

  for (const node of actors) {
    if (node.deleted) continue;
    const isAgentTag = node.tags.includes('agent');
    const isHumanOnly = (node.id.startsWith('human:') || node.tags.includes('human')) && !isAgentTag;
    if (isHumanOnly) continue;
    if (!node.id.startsWith('agent:') && !isAgentTag && !node.tags.includes('actor')) continue;

    const body = asObj(node.body) ?? {};
    const meta = asObj(body['meta']);
    const spec = asObj(body['spec']);
    const status = (asStr(pickField(body, meta, 'status')) ?? '').toLowerCase();
    const isOffline = node.tags.includes('offline')
      || body['offline'] === true
      || meta?.['offline'] === true
      || OFFLINE_STATUSES.has(status);
    if (isOffline) continue;
    const isRetired = node.tags.includes('retired')
      || body['retired'] === true
      || meta?.['retired'] === true
      || asStr(meta?.['lifecycle']) === 'retired'
      || status === 'retired';
    if (isRetired) continue;

    const lastMs = asNum(pickField(body, meta, 'heartbeat_ms'))
      ?? asNum(pickField(body, meta, 'heartbeatMs'))
      ?? node.updated_at;
    if (lastMs <= 0) continue;
    const ageSecs = nowMs <= lastMs ? 0 : Math.floor((nowMs - lastMs) / 1000);
    if (ageSecs > staleAfterSecs) continue;

    const handle = stripAgentHandle(node.id);
    if (!handle) continue;
    const canonicalId = `agent:${handle}`;
    const isReviewer = hasRole(node, body, meta, spec, handle, 'reviewer');
    const heartbeatExpiryMs = lastMs + (staleAfterSecs + 1) * 1000;
    const consumedWakeSeq = asSeq(pickField(body, meta, ACTIVITY_META_KEYS.consumedWakeSeq));
    const lastTurnDoneMs = asNum(pickField(body, meta, ACTIVITY_META_KEYS.lastTurnDoneMs)) ?? 0;

    const activeTurn = pickField(body, meta, ACTIVITY_META_KEYS.activeTurn) === true
      || pickField(body, meta, 'activeTurn') === true;
    if (activeTurn) {
      const activeRefs = collectActiveNodeRefs(body, meta);
      const targets: ResolvedTarget[] = [];
      for (const ref of activeRefs) {
        const hit = resolveTarget(ref);
        if (hit) targets.push(hit);
      }
      const explicitThread = resolveTarget(pickField(body, meta, ACTIVITY_META_KEYS.activeThread));
      let fallback: ResolvedTarget | null = null;
      if (targets.length === 0) {
        fallback = explicitThread
          ?? resolveTarget(workingOnByActor?.get(node.id) ?? workingOnByActor?.get(canonicalId) ?? pickField(body, meta, 'working_on'));
        if (!fallback) {
          for (const taskId of collectEphemeralForTasks(node, body, meta, spec)) {
            fallback = resolveTarget(taskId);
            if (fallback) break;
          }
        }
      }
      if (targets.length > 0 || fallback) {
        const parsedPhase = parseActivityPhase(pickField(body, meta, ACTIVITY_META_KEYS.activePhase));
        const hasTool = asStr(pickField(body, meta, ACTIVITY_META_KEYS.activeTool)) !== null;
        const phase: ActivityPhase = parsedPhase
          ?? (hasTool ? (isReviewer ? ACTIVITY_PHASE.reviewing : ACTIVITY_PHASE.working) : ACTIVITY_PHASE.looking);
        const turnStartedMs = asNum(pickField(body, meta, ACTIVITY_META_KEYS.activeTurnStartedMs))
          ?? asNum(pickField(body, meta, ACTIVITY_META_KEYS.lastTurnMs))
          ?? node.updated_at;
        const sinceMs = asNum(pickField(body, meta, ACTIVITY_META_KEYS.activeSinceMs));
        const startedMs = sinceMs !== null && sinceMs > 0
          ? (turnStartedMs > 0 ? Math.min(sinceMs, turnStartedMs) : sinceMs)
          : turnStartedMs;
        const entry: LiveAgentEntry = { handle, phase, startedMs };
        if (fallback) {
          upsertEntry(byThreadRaw, fallback.rootId, entry);
          const allMissing = activeRefs.length > 0 && activeRefs.every((id) => !hasLiveLookupNode(id));
          if (!allMissing) upsertEntry(byMessageRaw, fallback.messageId, entry);
        } else {
          if (explicitThread && !targets.some((t) => t.rootId === explicitThread.rootId)) {
            upsertEntry(byThreadRaw, explicitThread.rootId, entry);
          }
          for (const t of targets) {
            upsertEntry(byThreadRaw, t.rootId, entry);
            upsertEntry(byMessageRaw, t.messageId, entry);
          }
        }
        trackExpiry(heartbeatExpiryMs);
      }
    }

    onlineById.set(canonicalId, { handle, consumedWakeSeq, lastTurnDoneMs, heartbeatExpiryMs });
  }

  if (onlineById.size > 0 && pendingWakeTtlMs > 0) {
    for (const node of wakeNodes) {
      if (node.deleted) continue;
      const body = asObj(node.body);
      if (!body) continue;
      const rawTarget = asStr(body['target']);
      if (!rawTarget) continue;
      const canonicalTarget = rawTarget.startsWith('agent:') ? rawTarget : `agent:${rawTarget}`;
      const agent = onlineById.get(canonicalTarget);
      if (!agent) continue;
      const wakes = body['wakes'];
      if (!Array.isArray(wakes)) continue;
      for (const item of wakes) {
        const w = asObj(item);
        if (!w) continue;
        const rawAt = asNum(w['at_ms']) ?? 0;
        const atMs = effectiveWakeAtMs(rawAt, node.updated_at, nowMs);
        if (atMs <= 0) continue;
        if (atMs <= nowMs && nowMs - atMs > pendingWakeTtlMs) continue;
        const sourceSeq = asSeq(w['source_seq']);
        if (sourceSeq > 0 && sourceSeq <= agent.consumedWakeSeq) continue;
        if (sourceSeq === 0 && agent.lastTurnDoneMs > 0 && atMs <= agent.lastTurnDoneMs) continue;
        const rawNodeId = normalizeNodeRef(w['node_id']);
        const nodeTarget = resolveTarget(rawNodeId);
        const threadTarget = resolveTarget(w['thread_id']);
        const rootId = threadTarget?.rootId ?? nodeTarget?.rootId ?? null;
        if (!rootId) continue;
        const entry: LiveAgentEntry = { handle: agent.handle, phase: ACTIVITY_PHASE.looking, startedMs: atMs };
        upsertEntry(byThreadRaw, rootId, entry);
        const msgId = nodeTarget?.messageId
          ?? ((!rawNodeId || hasLiveLookupNode(rawNodeId)) ? (threadTarget?.messageId ?? null) : null);
        if (msgId) upsertEntry(byMessageRaw, msgId, entry);
        trackExpiry(Math.min(atMs + pendingWakeTtlMs + 1, agent.heartbeatExpiryMs));
      }
    }
  }

  const byThread = finalizeBuckets(byThreadRaw, input.previousByThread);
  const byMessage = finalizeBuckets(byMessageRaw, input.previousByMessage);

  return {
    byThread,
    byMessage,
    nextExpiryMs: byThread.size > 0 || byMessage.size > 0 ? nextExpiryMs : null,
    unresolvedRefs: [...unresolved],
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

function escapeAttrValue(raw: string): string {
  if (typeof CSS !== 'undefined' && typeof CSS.escape === 'function') {
    return CSS.escape(raw);
  }
  return raw.replace(/["\\]/g, '\\$&');
}

function ensureStatusSlot(article: HTMLElement, actions: HTMLElement | null): HTMLElement | null {
  const head = article.querySelector<HTMLElement>(':scope > imp-message > .imp-message-header');
  // Defer on detached `<imp-message>` rows until `connectedCallback` builds `.imp-message-header`
  // so status sits at the trailing end of column 2's header row (0px overlap, 0px col-3 reflow).
  if (!head && !article.isConnected && article.querySelector(':scope > imp-message')) {
    return null;
  }
  const isCompact = article.dataset['compact'] === 'true';
  if (!head && !actions && !isCompact) return null;
  let slot = article.querySelector<HTMLElement>('.swarm-entry-status');
  if (!slot) {
    slot = article.ownerDocument.createElement('span');
    slot.className = 'swarm-entry-status';
    slot.dataset['part'] = 'message-status';
    slot.setAttribute('role', 'status');
    slot.setAttribute('aria-live', 'polite');
    slot.setAttribute('aria-atomic', 'true');
    slot.hidden = true;
  }
  if (head) {
    if (slot.parentElement !== head || head.lastElementChild !== slot) {
      head.appendChild(slot);
    }
  } else if (actions) {
    const replyAnchor = actions.querySelector<HTMLElement>(':scope > .swarm-reply-action, :scope > .swarm-reply-bar');
    if (slot.parentElement !== actions || (replyAnchor ? slot.nextElementSibling !== replyAnchor : actions.firstElementChild !== slot)) {
      actions.insertBefore(slot, replyAnchor ?? actions.firstChild);
    }
  } else if (slot.parentElement !== article) {
    article.appendChild(slot);
  }
  return slot;
}

/**
 * Applies or clears live agent activity in-place on a feed or thread `.swarm-entry` row:
 * trailing end of `.imp-message-header` on full rows, inside `.swarm-entry-actions` before
 * `.swarm-reply-action` / `.swarm-reply-bar` on compact feed rows, or in trailing grid column 3
 * on compact thread rows. Returns `true` if DOM changed.
 */
export function applyEntryActivity(article: HTMLElement, activity: ThreadActivity | null | undefined): boolean {
  const actions = article.querySelector<HTMLElement>('.swarm-entry-actions');
  const fmt = article.dataset['status'] === 'failed' ? null : formatThreadActivity(activity);
  let changed = false;

  if (!fmt) {
    const slot = article.querySelector<HTMLElement>('.swarm-entry-status');
    if (slot) {
      if (!slot.hidden) { slot.hidden = true; changed = true; }
      if (slot.textContent !== '') { slot.textContent = ''; changed = true; }
      if (slot.hasAttribute('title')) { slot.removeAttribute('title'); changed = true; }
      if (slot.hasAttribute('aria-label')) { slot.removeAttribute('aria-label'); changed = true; }
      if ('phase' in slot.dataset) { delete slot.dataset['phase']; changed = true; }
      if ('agentCount' in slot.dataset) { delete slot.dataset['agentCount']; changed = true; }
    }
    if (actions && 'hasActivity' in actions.dataset) { delete actions.dataset['hasActivity']; changed = true; }
    if ('hasActivity' in article.dataset) { delete article.dataset['hasActivity']; changed = true; }
    return changed;
  }

  const slot = ensureStatusSlot(article, actions);
  if (!slot) return false;

  if (slot.textContent !== fmt.text) { slot.textContent = fmt.text; changed = true; }
  if (slot.getAttribute('title') !== fmt.label) { slot.setAttribute('title', fmt.label); changed = true; }
  if (slot.getAttribute('aria-label') !== fmt.label) { slot.setAttribute('aria-label', fmt.label); changed = true; }
  if (slot.dataset['phase'] !== fmt.phase) { slot.dataset['phase'] = fmt.phase; changed = true; }
  const countStr = String(fmt.count);
  if (slot.dataset['agentCount'] !== countStr) { slot.dataset['agentCount'] = countStr; changed = true; }
  if (slot.hidden) { slot.hidden = false; changed = true; }
  if (actions && actions.dataset['hasActivity'] !== 'true') { actions.dataset['hasActivity'] = 'true'; changed = true; }
  if (article.dataset['hasActivity'] !== 'true') { article.dataset['hasActivity'] = 'true'; changed = true; }
  return changed;
}

/**
 * Updates only mounted `.swarm-entry` elements referenced by `prev` or `next` (O(active threads)),
 * avoiding full feed re-renders or DOM flicker when agent activity changes.
 */
export function syncMountedFeedActivity(
  container: ParentNode,
  prev: ReadonlyMap<string, ThreadActivity>,
  next: ReadonlyMap<string, ThreadActivity>,
): boolean {
  if (prev.size === 0 && next.size === 0) return false;
  let changed = false;
  const visited = new Set<string>();
  const syncId = (id: string, act: ThreadActivity | null): void => {
    if (visited.has(id)) return;
    visited.add(id);
    const article = container.querySelector<HTMLElement>(`article.swarm-entry[data-message-id="${escapeAttrValue(id)}"]`);
    if (article && applyEntryActivity(article, act)) changed = true;
  };
  for (const [id, act] of next) {
    syncId(id, act);
  }
  for (const id of prev.keys()) {
    if (!next.has(id)) syncId(id, null);
  }
  return changed;
}
