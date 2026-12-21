// Model-agnostic live agent progress store (SSE trace_delta + 0-gap optimistic send wakes) and
// preserveDom bottom-of-thread activity indicator with collapsible thought/tool-step preview.
// Strictly separated from committed Store messages (Reply Boundary); zero network/storage I/O.

import { type ReadonlySignal, signal } from '@imp/core/reactive.js';
import type { EdgeRecord, NodeRecord } from '@imp/core/state.js';
import type { GraphMessage } from './graph.js';
import {
  ACTIVITY_META_KEYS,
  ACTIVITY_PHASE,
  type ActiveTurnRef,
  type ActivityPhase,
  DEFAULT_ACTIVITY_STALE_AFTER_SECS,
  type NodeLookupRef,
  type ThreadActivity,
  type ThreadActivityProjection,
  formatThreadActivity,
  isActorWakeableNode,
  projectThreadActivity,
  readForkParentHandle,
  stripAgentHandle,
} from './message_status.js';

/** Document CustomEvent emitted by the host shell when `/api/events` delivers a sanitized `trace_delta`. */
export const TRACE_PROGRESS_EVENT = 'imp-trace-progress' as const;
/** Document CustomEvent emitted by the host shell when `/api/events` lags and emits `trace_reset`. */
export const TRACE_RESET_EVENT = 'imp-trace-reset' as const;

/** Default TTL (ms) bridging local submit -> server `swarm_wake` SSE without lingering if unwoken. */
export const DEFAULT_OPTIMISTIC_WAKE_TTL_MS = 8_000;

const MAX_TRACKED_AGENTS = 32;
const MAX_THOUGHT_TAIL_CHARS = 1_200;
const MAX_THOUGHT_SUMMARY_CHARS = 94;
const MAX_RECENT_STEPS = 6;
const MAX_OPTIMISTIC_WAKES = 24;
const TRACE_CLOCK_SKEW_MS = 2_000;
const TRACE_FLUSH_COALESCE_MS = 60;
const INTERNAL_TOKEN_RE = /(?:\bstate:store:|\[store(?::[^\]]*)?\s+seq=|\[fork_(?:wake|recovery|followup)\]|\bswarm_wake\b|\bclient_op_id\b|\bswarm\.attention\.wake\b)/i;
const MENTION_RE = /(?:^|[\s([{"'])@([A-Za-z0-9][A-Za-z0-9._-]{0,63})/g;

export type TraceProgressKind =
  | 'turn.start'
  | 'step.start'
  | 'model.thought'
  | 'tool.call'
  | 'tool.done'
  | 'step.done'
  | 'model.error'
  | 'turn.done'
  | 'turn.preempted';

/** Normalized, allowlisted trace event forwarded from `ui/core/transports/sse_worker.ts`. */
export interface TraceProgressEvent {
  readonly seq: number;
  readonly agentId: string;
  readonly turn: number;
  readonly step: number;
  readonly kind: TraceProgressKind;
  readonly createdAt: number;
  readonly text?: string;
  readonly tool?: string;
  readonly callId?: string;
  readonly ok?: boolean;
  readonly status?: string;
}

export type ToolStepState = 'running' | 'done' | 'error';

export interface LiveToolStep {
  readonly key: string;
  readonly name: string;
  readonly state: ToolStepState;
}

export interface AgentTraceState {
  readonly agentId: string;
  readonly turn: number;
  readonly step: number;
  readonly lastSeq: number;
  readonly startedAt: number;
  readonly updatedAt: number;
  readonly thought: string;
  readonly thoughtStep: number;
  readonly activeTool: string | null;
  readonly steps: readonly LiveToolStep[];
  readonly stepCount: number;
  readonly sawStep: boolean;
  readonly sawThought: boolean;
  readonly done: boolean;
}

export interface OptimisticWake {
  readonly messageId: string;
  readonly rootId: string;
  readonly handle: string;
  readonly sentAtMs: number;
  readonly targetWasIdle: boolean;
  readonly baseDoneMs: number;
  readonly baseAgentReplyAtMs?: number;
}

export interface ActivityPreviewStore {
  readonly version: ReadonlySignal<number>;
  readonly optimisticWakes: ReadonlySignal<readonly OptimisticWake[]>;
  getTrace(agentId: string): AgentTraceState | undefined;
  ingestTrace(ev: TraceProgressEvent): boolean;
  resetTraces(): void;
  recordOptimisticSend(wake: OptimisticWake): void;
  clearOptimisticSend(messageId: string): void;
  pruneOptimistic(
    nowMs: number,
    realByThread: ReadonlyMap<string, ThreadActivity>,
    realByMessage: ReadonlyMap<string, ThreadActivity>,
    actors: readonly NodeRecord[],
    messagesById: ReadonlyMap<string, GraphMessage>,
    ttlMs?: number,
    staleAfterSecs?: number,
  ): readonly OptimisticWake[];
}

export interface ResolvedThreadPreview {
  readonly activity: ThreadActivity;
  readonly startedMs: number;
  readonly metaText: string;
  readonly previewKind: 'thought' | 'tool' | 'step' | null;
  readonly previewText: string;
  readonly thoughtText: string;
  readonly steps: readonly LiveToolStep[];
  readonly hasDetails: boolean;
}

type PlainObj = Readonly<Record<string, unknown>>;
const asObj = (v: unknown): PlainObj | null =>
  v !== null && typeof v === 'object' && !Array.isArray(v) ? (v as PlainObj) : null;
const asStr = (v: unknown): string | null =>
  typeof v === 'string' && v.trim() ? v.trim() : null;
const asNum = (v: unknown): number | null =>
  typeof v === 'number' && Number.isFinite(v) ? v : null;

const VALID_KINDS = new Set<string>([
  'turn.start', 'step.start', 'model.thought', 'tool.call', 'tool.done',
  'step.done', 'model.error', 'turn.done', 'turn.preempted',
]);

/** Sanitizes a tool identifier so only safe, compact display names reach the UI. */
export function sanitizeToolLabel(raw: unknown): string | null {
  const s = asStr(raw);
  if (!s) return null;
  const clean = s.replace(/[^A-Za-z0-9_.:/-]/g, '').slice(0, 64);
  return clean || null;
}

/** Strips raw internal Store debug lines and control characters from preview prose. */
export function sanitizePreviewProse(raw: string, maxChars = MAX_THOUGHT_TAIL_CHARS): string {
  if (!raw) return '';
  const cleaned = raw
    .replace(/\r\n?/g, '\n')
    .replace(/[\u0000-\u0008\u000B\u000C\u000E-\u001F\u007F]/g, '');
  const lines = cleaned.split('\n').filter((line) => !INTERNAL_TOKEN_RE.test(line));
  const joined = lines.join('\n').trim();
  if (joined.length <= maxChars) return joined;
  const tail = joined.slice(joined.length - maxChars);
  const nl = tail.indexOf('\n');
  const cut = nl > 0 && nl < 80 ? tail.slice(nl + 1) : tail;
  return `…${cut.trimStart()}`;
}

/** Picks the latest meaningful thought line and caps it to a calm single-line summary (94 chars). */
export function summarizeThoughtText(raw: string, maxChars = MAX_THOUGHT_SUMMARY_CHARS): string {
  const clean = sanitizePreviewProse(raw, MAX_THOUGHT_TAIL_CHARS);
  if (!clean) return '';
  const lines = clean.split('\n');
  let fallback = '';
  for (let i = lines.length - 1; i >= 0; i--) {
    const line = (lines[i] ?? '')
      .replace(/^\s*(?:#{1,6}\s+|[-*+]\s+|\d+\.\s+|>\s*)/, '')
      .replace(/[*_`~]+/g, '')
      .replace(/\s+/g, ' ')
      .trim();
    if (!line || line === '…' || INTERNAL_TOKEN_RE.test(line)) continue;
    if (!fallback) fallback = line;
    if (line.length >= 6) {
      fallback = line;
      break;
    }
  }
  if (!fallback) return '';
  if (fallback.length <= maxChars) return fallback;
  return `${fallback.slice(0, Math.max(1, maxChars - 1)).trimEnd()}…`;
}

/** Formats elapsed active-turn duration into a compact tabular string (`4s`, `1m 12s`, `1h 3m`). */
export function formatElapsed(startedMs: number, nowMs: number): string {
  if (!Number.isFinite(startedMs) || startedMs <= 0 || !Number.isFinite(nowMs)) return '';
  const secs = Math.max(0, Math.floor((nowMs - startedMs) / 1000));
  if (secs < 1) return '';
  if (secs < 60) return `${secs}s`;
  const mins = Math.floor(secs / 60);
  const rem = secs % 60;
  if (mins < 60) return rem > 0 ? `${mins}m ${rem}s` : `${mins}m`;
  const hrs = Math.floor(mins / 60);
  const remM = mins % 60;
  return remM > 0 ? `${hrs}h ${remM}m` : `${hrs}h`;
}

function parseTraceDetail(raw: unknown): TraceProgressEvent | null {
  const o = asObj(raw);
  if (!o) return null;
  const kind = asStr(o['kind']);
  const agentId = stripAgentHandle(asStr(o['agentId']) ?? asStr(o['agent_id']) ?? '');
  if (!kind || !VALID_KINDS.has(kind) || !agentId) return null;
  const seq = asNum(o['seq']) ?? 0;
  const turn = asNum(o['turn']) ?? 0;
  const step = asNum(o['step']) ?? 0;
  const createdAt = asNum(o['createdAt']) ?? asNum(o['created_at']) ?? 0;
  const text = typeof o['text'] === 'string' ? o['text'] : undefined;
  const tool = sanitizeToolLabel(o['tool']) ?? undefined;
  const callId = asStr(o['callId']) ?? undefined;
  const ok = typeof o['ok'] === 'boolean' ? o['ok'] : undefined;
  const status = asStr(o['status']) ?? undefined;
  return {
    seq,
    agentId,
    turn,
    step,
    kind: kind as TraceProgressKind,
    createdAt,
    ...(text !== undefined ? { text } : {}),
    ...(tool !== undefined ? { tool } : {}),
    ...(callId !== undefined ? { callId } : {}),
    ...(ok !== undefined ? { ok } : {}),
    ...(status !== undefined ? { status } : {}),
  };
}

/** Pure reducer applying one normalized `TraceProgressEvent` to an agent's bounded live state. */
export function reduceAgentTrace(prev: AgentTraceState | undefined, ev: TraceProgressEvent): AgentTraceState | null {
  if (prev && ev.seq > 0 && prev.lastSeq > 0 && ev.seq <= prev.lastSeq) return prev;
  if (ev.kind === 'turn.done' || ev.kind === 'turn.preempted') {
    if (prev && ev.turn > 0 && prev.turn > 0 && ev.turn < prev.turn) return prev;
    return null;
  }
  const ts = ev.createdAt > 0 ? ev.createdAt : (prev?.updatedAt ?? 0);
  const newTurn = !prev
    || prev.done
    || ev.kind === 'turn.start'
    || (ev.turn > 0 && prev.turn > 0 && ev.turn !== prev.turn);
  const base: AgentTraceState = newTurn
    ? {
        agentId: ev.agentId,
        turn: ev.turn,
        step: ev.step,
        lastSeq: ev.seq,
        startedAt: ts,
        updatedAt: ts,
        thought: '',
        thoughtStep: 0,
        activeTool: null,
        steps: [],
        stepCount: 0,
        sawStep: false,
        sawThought: false,
        done: false,
      }
    : prev;

  const lastSeq = ev.seq > base.lastSeq ? ev.seq : base.lastSeq;
  const turn = ev.turn > 0 ? ev.turn : base.turn;
  const step = ev.step > 0 ? ev.step : base.step;
  const updatedAt = ts > 0 ? Math.max(base.updatedAt, ts) : base.updatedAt;

  if (ev.kind === 'turn.start') {
    return { ...base, lastSeq, turn, step, updatedAt };
  }
  if (ev.kind === 'step.start') {
    return {
      ...base,
      lastSeq,
      turn,
      step,
      updatedAt,
      activeTool: null,
      sawStep: true,
      stepCount: Math.max(base.stepCount, step > 0 ? step : base.stepCount + 1),
    };
  }
  if (ev.kind === 'model.thought') {
    const chunk = ev.text ?? '';
    if (!chunk) return { ...base, lastSeq, turn, step, updatedAt, sawStep: true };
    const sameStep = base.thoughtStep === step || step === 0 || base.thoughtStep === 0;
    const merged = sameStep ? `${base.thought}${chunk}` : chunk;
    const thought = merged.length > MAX_THOUGHT_TAIL_CHARS * 2
      ? merged.slice(merged.length - MAX_THOUGHT_TAIL_CHARS * 2)
      : merged;
    return {
      ...base,
      lastSeq,
      turn,
      step,
      updatedAt,
      thought,
      thoughtStep: step || base.thoughtStep,
      activeTool: null,
      sawStep: true,
      sawThought: true,
      stepCount: Math.max(base.stepCount, step > 0 ? step : 1),
    };
  }
  if (ev.kind === 'step.done') {
    let thought = base.thought;
    let thoughtStep = base.thoughtStep;
    let sawThought = base.sawThought;
    if (ev.text && ev.text.trim() && (!thought || (step > 0 && thoughtStep !== step))) {
      thought = ev.text.trim().slice(-MAX_THOUGHT_TAIL_CHARS * 2);
      thoughtStep = step || thoughtStep;
      sawThought = true;
    }
    return {
      ...base,
      lastSeq,
      turn,
      step,
      updatedAt,
      thought,
      thoughtStep,
      sawStep: true,
      sawThought,
      stepCount: Math.max(base.stepCount, step > 0 ? step : base.stepCount),
    };
  }
  if (ev.kind === 'tool.call') {
    const name = sanitizeToolLabel(ev.tool);
    if (!name) return { ...base, lastSeq, turn, step, updatedAt };
    const key = ev.callId || `${turn}:${step}:${lastSeq || base.steps.length}:${name}`;
    const nextSteps = [...base.steps.filter((s) => s.key !== key), { key, name, state: 'running' as const }];
    if (nextSteps.length > MAX_RECENT_STEPS) nextSteps.splice(0, nextSteps.length - MAX_RECENT_STEPS);
    return {
      ...base,
      lastSeq,
      turn,
      step,
      updatedAt,
      activeTool: name,
      steps: nextSteps,
      sawStep: true,
      stepCount: Math.max(base.stepCount, step > 0 ? step : 1),
    };
  }
  if (ev.kind === 'tool.done') {
    const name = sanitizeToolLabel(ev.tool);
    const state: ToolStepState = ev.ok === false ? 'error' : 'done';
    const nextSteps = [...base.steps];
    let idx = ev.callId ? nextSteps.findIndex((s) => s.key === ev.callId) : -1;
    if (idx < 0 && name) {
      for (let i = nextSteps.length - 1; i >= 0; i--) {
        if (nextSteps[i]!.name === name && nextSteps[i]!.state === 'running') { idx = i; break; }
      }
    }
    if (idx >= 0) {
      const cur = nextSteps[idx]!;
      nextSteps[idx] = { key: cur.key, name: cur.name, state };
    }
    const stillRunning = [...nextSteps].reverse().find((s) => s.state === 'running')?.name ?? null;
    return { ...base, lastSeq, turn, step, updatedAt, activeTool: stillRunning, steps: nextSteps };
  }
  // model.error: clear aborted in-step thought so a retry does not splice onto stale reasoning.
  return { ...base, lastSeq, turn, step, updatedAt, thought: '', activeTool: null };
}

function readActorStatus(node: NodeRecord): {
  readonly handle: string;
  readonly isLead: boolean;
  readonly activeTurn: boolean;
  readonly lastDoneMs: number;
} | null {
  if (node.deleted || readForkParentHandle(node)) return null;
  const handle = stripAgentHandle(node.id);
  if (!handle) return null;
  const body = asObj(node.body) ?? {};
  const meta = asObj(body['meta']);
  const spec = asObj(body['spec']);
  const role = (asStr(meta?.['role']) ?? asStr(spec?.['role']) ?? asStr(body['role']) ?? '').toLowerCase();
  const isLead = handle.toLowerCase() === 'lead'
    || role === 'lead'
    || node.tags.some((t) => t.trim().toLowerCase() === 'role:lead');
  const activeTurn = meta?.[ACTIVITY_META_KEYS.activeTurn] === true || body[ACTIVITY_META_KEYS.activeTurn] === true;
  const lastDoneMs = asNum(meta?.[ACTIVITY_META_KEYS.lastTurnDoneMs]) ?? asNum(body[ACTIVITY_META_KEYS.lastTurnDoneMs]) ?? 0;
  return { handle, isLead, activeTurn, lastDoneMs };
}

/** Picks the likely wake target for instant 0-gap optimistic `looking…` feedback on a live human send. */
export function resolveOptimisticWakeTarget(
  actors: readonly NodeRecord[],
  text: string,
  nowMs: number,
  staleAfterSecs = DEFAULT_ACTIVITY_STALE_AFTER_SECS,
): { readonly handle: string; readonly targetWasIdle: boolean; readonly baseDoneMs: number } | null {
  const candidates = new Map<string, { handle: string; isLead: boolean; activeTurn: boolean; lastDoneMs: number }>();
  for (const node of actors) {
    if (!isActorWakeableNode(node, nowMs, staleAfterSecs)) continue;
    const info = readActorStatus(node);
    if (info) candidates.set(info.handle.toLowerCase(), info);
  }
  if (candidates.size === 0) return null;
  MENTION_RE.lastIndex = 0;
  for (let m = MENTION_RE.exec(text); m !== null; m = MENTION_RE.exec(text)) {
    const hit = candidates.get((m[1] ?? '').toLowerCase());
    if (hit) return { handle: hit.handle, targetWasIdle: !hit.activeTurn, baseDoneMs: hit.lastDoneMs };
  }
  const exactLead = candidates.get('lead');
  if (exactLead) return { handle: exactLead.handle, targetWasIdle: !exactLead.activeTurn, baseDoneMs: exactLead.lastDoneMs };
  for (const c of candidates.values()) {
    if (c.isLead) return { handle: c.handle, targetWasIdle: !c.activeTurn, baseDoneMs: c.lastDoneMs };
  }
  return null;
}

/** Records a 0-gap optimistic `looking…` wake for a live human send (shared by global and feed send commands). */
export function recordLiveOptimisticSend(
  store: ActivityPreviewStore | null,
  opts: {
    readonly isLive: boolean;
    readonly actors: readonly NodeRecord[];
    readonly messageId: string;
    readonly text: string;
    readonly replyTo: string | null;
    readonly rootId: string;
    readonly sentAtMs: number;
    readonly staleAfterSecs?: number | undefined;
    readonly messagesById?: ReadonlyMap<string, GraphMessage>;
  },
): void {
  if (!store || !opts.isLive) return;
  const target = resolveOptimisticWakeTarget(opts.actors, opts.text, opts.sentAtMs, opts.staleAfterSecs);
  if (!target) return;
  let baseAgentReplyAtMs: number | undefined;
  if (opts.messagesById) {
    let max = 0;
    if (opts.replyTo) {
      for (const m of opts.messagesById.values()) {
        if (m.authorKind === 'agent' && (m.rootId ?? m.id) === opts.rootId && m.createdAt > max) {
          max = m.createdAt;
        }
      }
    }
    baseAgentReplyAtMs = max;
  }
  store.recordOptimisticSend({
    messageId: opts.messageId,
    rootId: opts.rootId,
    handle: target.handle,
    sentAtMs: opts.sentAtMs,
    targetWasIdle: target.targetWasIdle,
    baseDoneMs: target.baseDoneMs,
    ...(baseAgentReplyAtMs !== undefined ? { baseAgentReplyAtMs } : {}),
  });
}

/** Returns `true` when `trace` belongs to the given active turn without cross-turn/thread bleed. */
export function matchTraceForTurn(
  turn: ActiveTurnRef,
  trace: AgentTraceState | undefined,
): AgentTraceState | null {
  if (!trace || trace.done || !turn.exclusiveThread) return null;
  if (turn.turnStartedMs > 0 && trace.startedAt > 0 && trace.startedAt + TRACE_CLOCK_SKEW_MS < turn.turnStartedMs) {
    return null;
  }
  if (turn.turnStartedMs > 0 && trace.updatedAt > 0 && trace.updatedAt + TRACE_CLOCK_SKEW_MS < turn.turnStartedMs) {
    return null;
  }
  return trace;
}

function upgradePhase(base: ActivityPhase, turn: ActiveTurnRef, trace: AgentTraceState | null): ActivityPhase {
  if (!trace) return base;
  if (trace.activeTool) {
    return turn.isReviewer ? ACTIVITY_PHASE.reviewing : ACTIVITY_PHASE.working;
  }
  if (base === ACTIVITY_PHASE.looking && (trace.sawThought || trace.sawStep)) {
    return ACTIVITY_PHASE.thinking;
  }
  return base;
}

/**
 * Merges live trace-derived phase upgrades (for active exclusive-thread turns) and 0-gap optimistic
 * send wakes onto a projected `byThread` or `byMessage` map without mutating the source map.
 */
export function mergeLiveActivity(
  base: ReadonlyMap<string, ThreadActivity>,
  opts: {
    readonly activeTurnsByThread?: ReadonlyMap<string, readonly ActiveTurnRef[]>;
    readonly threadRootId?: string;
    readonly getTrace?: (agentId: string) => AgentTraceState | undefined;
    readonly optimistic?: readonly OptimisticWake[];
    readonly keyBy?: 'root' | 'message';
  },
): ReadonlyMap<string, ThreadActivity> {
  let out: Map<string, ThreadActivity> | null = null;
  const ensure = (): Map<string, ThreadActivity> => (out ??= new Map(base));

  if (opts.activeTurnsByThread && opts.getTrace && opts.activeTurnsByThread.size > 0) {
    const byMsg = opts.keyBy === 'message';
    for (const [id, act] of base) {
      const primary = act.agents[0];
      if (!primary) continue;
      const turns = opts.activeTurnsByThread.get(byMsg ? (opts.threadRootId ?? '') : id);
      if (!turns) continue;
      const match = turns.find((t) => t.handle === primary && (!byMsg || t.messageIds?.includes(id) === true));
      if (!match) continue;
      const nextPhase = upgradePhase(act.phase, match, matchTraceForTurn(match, opts.getTrace(match.actorId)));
      if (nextPhase !== act.phase) ensure().set(id, { phase: nextPhase, agents: act.agents });
    }
  }

  if (opts.optimistic && opts.optimistic.length > 0) {
    const useMsg = opts.keyBy === 'message';
    for (const w of opts.optimistic) {
      const key = useMsg ? w.messageId : w.rootId;
      if (!key) continue;
      const cur = (out ?? base).get(key);
      if (!cur) {
        ensure().set(key, { phase: ACTIVITY_PHASE.looking, agents: [w.handle] });
      }
    }
  }
  return out ?? base;
}

/** Shared live activity projection (Store wakes/turns + pruned optimistic wakes + trace upgrades + TTL). */
export function projectLiveActivity(
  store: ActivityPreviewStore,
  opts: {
    readonly actors: readonly NodeRecord[];
    readonly wakeNodes: readonly NodeRecord[];
    readonly rawOptimistic: readonly OptimisticWake[];
    readonly messagesById: ReadonlyMap<string, GraphMessage>;
    readonly edges: readonly EdgeRecord[];
    readonly nodeLists: readonly (readonly NodeRecord[])[];
    readonly state?: { readonly node?: (id: string) => { readonly value: NodeLookupRef | undefined } };
    readonly nowMs: number;
    readonly previousByThread?: ReadonlyMap<string, ThreadActivity>;
    readonly previousByMessage?: ReadonlyMap<string, ThreadActivity>;
    readonly threadRootId?: string;
    readonly staleAfterSecs?: number | undefined;
    readonly pendingWakeTtlMs?: number | undefined;
  },
): {
  readonly res: ThreadActivityProjection;
  readonly optimistic: readonly OptimisticWake[];
  readonly byThread: ReadonlyMap<string, ThreadActivity>;
  readonly byMessage: ReadonlyMap<string, ThreadActivity>;
  readonly lookupNode: (id: string) => NodeLookupRef | undefined;
  readonly nextExpiryMs: number | null;
} {
  let byId: Map<string, NodeRecord> | null = null;
  const stateNode = opts.state && typeof opts.state.node === 'function' ? opts.state.node.bind(opts.state) : null;
  const lookupNode = (id: string): NodeLookupRef | undefined => {
    if (!byId && opts.nodeLists.some((list) => list.length > 0)) {
      byId = new Map();
      for (const list of opts.nodeLists) for (const n of list) byId.set(n.id, n);
    }
    const hit = byId?.get(id);
    if (hit) return hit;
    return stateNode ? stateNode(id).value : undefined;
  };
  const res = projectThreadActivity({
    actors: opts.actors,
    wakeNodes: opts.wakeNodes,
    messagesById: opts.messagesById,
    edges: opts.edges,
    lookupNode,
    nowMs: opts.nowMs,
    ...(opts.previousByThread ? { previousByThread: opts.previousByThread } : {}),
    ...(opts.previousByMessage ? { previousByMessage: opts.previousByMessage } : {}),
    ...(opts.staleAfterSecs !== undefined ? { staleAfterSecs: opts.staleAfterSecs } : {}),
    ...(opts.pendingWakeTtlMs !== undefined ? { pendingWakeTtlMs: opts.pendingWakeTtlMs } : {}),
  });
  const optimistic = opts.rawOptimistic.length > 0
    ? store.pruneOptimistic(
        opts.nowMs,
        res.byThread,
        res.byMessage,
        opts.actors,
        opts.messagesById,
        DEFAULT_OPTIMISTIC_WAKE_TTL_MS,
        opts.staleAfterSecs,
      )
    : opts.rawOptimistic;
  const byThread = mergeLiveActivity(res.byThread, {
    activeTurnsByThread: res.activeTurnsByThread,
    getTrace: store.getTrace,
    optimistic,
    keyBy: 'root',
  });
  const byMessage = opts.threadRootId !== undefined
    ? mergeLiveActivity(res.byMessage, {
        activeTurnsByThread: res.activeTurnsByThread,
        threadRootId: opts.threadRootId,
        getTrace: store.getTrace,
        optimistic,
        keyBy: 'message',
      })
    : res.byMessage;
  let nextExpiryMs = res.nextExpiryMs;
  for (const w of optimistic) {
    const exp = w.sentAtMs + DEFAULT_OPTIMISTIC_WAKE_TTL_MS;
    if (nextExpiryMs === null || exp < nextExpiryMs) nextExpiryMs = exp;
  }
  return { res, optimistic, byThread, byMessage, lookupNode, nextExpiryMs };
}

/** Schedules a bounded [25ms, 60s] timer for the next live activity/optimistic-wake expiry. */
export function scheduleActivityExpiry(
  nextExpiryMs: number | null,
  nowMs: number,
  sig: AbortSignal,
  onExpire: () => void,
): ReturnType<typeof setTimeout> | null {
  if (nextExpiryMs === null || sig.aborted) return null;
  const delay = Math.max(25, Math.min(60_000, nextExpiryMs - nowMs + 25));
  return setTimeout(() => { if (!sig.aborted) onExpire(); }, delay);
}

/** Builds the display model for the bottom-of-thread live activity bar & thought/step preview. */
export function resolveThreadPreview(input: {
  readonly rootId: string;
  readonly activity: ThreadActivity | undefined;
  readonly turns: readonly ActiveTurnRef[] | undefined;
  readonly startedMs?: number | undefined;
  readonly optimistic: readonly OptimisticWake[];
  readonly getTrace: (agentId: string) => AgentTraceState | undefined;
  readonly lookupTaskActiveForm?: (taskId: string) => string | null;
}): ResolvedThreadPreview | null {
  const act = input.activity;
  if (!act || act.agents.length === 0) return null;
  const primaryHandle = act.agents[0]!;
  const turns = input.turns ?? [];
  const exactTurn = turns.find((t) => t.handle === primaryHandle) ?? null;
  const previewTurn = exactTurn ?? turns[0] ?? null;
  const exactTrace = exactTurn ? matchTraceForTurn(exactTurn, input.getTrace(exactTurn.actorId)) : null;
  const trace = previewTurn === exactTurn
    ? exactTrace
    : (previewTurn ? matchTraceForTurn(previewTurn, input.getTrace(previewTurn.actorId)) : null);
  const phase = exactTurn ? upgradePhase(act.phase, exactTurn, exactTrace) : act.phase;
  const activity: ThreadActivity = phase === act.phase ? act : { phase, agents: act.agents };
  const otherPrefix = previewTurn && previewTurn.handle !== primaryHandle ? `@${previewTurn.handle}: ` : '';

  let startedMs = exactTurn?.startedMs ?? input.startedMs ?? previewTurn?.startedMs ?? 0;
  if (input.startedMs && input.startedMs > 0 && (startedMs <= 0 || input.startedMs < startedMs)) {
    startedMs = input.startedMs;
  }
  if (startedMs <= 0) {
    for (const w of input.optimistic) {
      if (w.rootId === input.rootId && (startedMs <= 0 || w.sentAtMs < startedMs)) startedMs = w.sentAtMs;
    }
  }

  // Once live trace events arrive for this turn, trust `trace.activeTool` so a completed tool call
  // clears immediately instead of falling back to the last persisted Store `meta.active_tool`.
  const activeTool = trace
    ? trace.activeTool
    : (previewTurn?.activeTool ? sanitizeToolLabel(previewTurn.activeTool) : null);
  const steps = trace?.steps ?? [];
  const stepCount = trace?.stepCount ?? 0;
  const thoughtText = trace?.thought ? sanitizePreviewProse(trace.thought, MAX_THOUGHT_TAIL_CHARS) : '';
  const thoughtSummary = thoughtText ? summarizeThoughtText(thoughtText) : '';

  let taskForm = '';
  if (previewTurn?.taskId && input.lookupTaskActiveForm) {
    const raw = input.lookupTaskActiveForm(previewTurn.taskId);
    if (raw) taskForm = summarizeThoughtText(raw, 120);
  }

  const metaParts: string[] = [];
  if (activeTool) metaParts.push(`${otherPrefix}running ${activeTool}`);
  if (stepCount > 1) metaParts.push(`${stepCount} steps`);
  const metaText = metaParts.length > 0 ? `· ${metaParts.join(' · ')}` : '';

  let previewKind: 'thought' | 'tool' | 'step' | null = null;
  let previewText = '';
  if (thoughtSummary) {
    previewKind = 'thought';
    previewText = `${otherPrefix}${thoughtSummary}`;
  } else if (taskForm) {
    previewKind = 'step';
    previewText = `${otherPrefix}${taskForm}`;
  } else if (activeTool && !metaText) {
    previewKind = 'tool';
    previewText = `${otherPrefix}${activeTool}`;
  }

  const hasDetails = thoughtText.length > 0 || steps.length > 0;
  return { activity, startedMs, metaText, previewKind, previewText, thoughtText, steps, hasDetails };
}

/** Creates an isolated `ActivityPreviewStore` (useful for unit tests and per-Document sharing). */
export function createActivityPreviewStore(doc?: Document, sig?: AbortSignal): ActivityPreviewStore {
  const traces = new Map<string, AgentTraceState>();
  const version = signal(0);
  const optimisticWakes = signal<readonly OptimisticWake[]>([]);
  let flushTimer: ReturnType<typeof setTimeout> | null = null;

  const bumpNow = (): void => {
    if (flushTimer !== null) { clearTimeout(flushTimer); flushTimer = null; }
    version.value = version.peek() + 1;
  };
  const scheduleBump = (immediate: boolean): void => {
    if (immediate) { bumpNow(); return; }
    if (flushTimer !== null) return;
    flushTimer = setTimeout(() => {
      flushTimer = null;
      if (!sig?.aborted) version.value = version.peek() + 1;
    }, TRACE_FLUSH_COALESCE_MS);
  };

  const ingestTrace = (ev: TraceProgressEvent): boolean => {
    const prev = traces.get(ev.agentId);
    const next = reduceAgentTrace(prev, ev);
    if (next === prev) return false;
    if (next === null) {
      traces.delete(ev.agentId);
      scheduleBump(true);
      return true;
    }
    if (traces.has(ev.agentId)) traces.delete(ev.agentId);
    traces.set(ev.agentId, next);
    if (traces.size > MAX_TRACKED_AGENTS) {
      const oldest = traces.keys().next().value;
      if (oldest !== undefined) traces.delete(oldest);
    }
    const immediate = ev.kind !== 'model.thought' || !prev?.sawThought;
    scheduleBump(immediate);
    return true;
  };

  const resetTraces = (): void => {
    if (traces.size === 0) return;
    traces.clear();
    bumpNow();
  };

  const recordOptimisticSend = (wake: OptimisticWake): void => {
    const cur = optimisticWakes.peek().filter((w) => w.messageId !== wake.messageId);
    cur.push(wake);
    if (cur.length > MAX_OPTIMISTIC_WAKES) cur.splice(0, cur.length - MAX_OPTIMISTIC_WAKES);
    optimisticWakes.value = cur;
  };

  const clearOptimisticSend = (messageId: string): void => {
    const cur = optimisticWakes.peek();
    if (!cur.some((w) => w.messageId === messageId)) return;
    optimisticWakes.value = cur.filter((w) => w.messageId !== messageId);
  };

  const pruneOptimistic: ActivityPreviewStore['pruneOptimistic'] = (
    nowMs,
    realByThread,
    realByMessage,
    actors,
    messagesById,
    ttlMs = DEFAULT_OPTIMISTIC_WAKE_TTL_MS,
    staleAfterSecs = DEFAULT_ACTIVITY_STALE_AFTER_SECS,
  ) => {
    const cur = optimisticWakes.peek();
    if (cur.length === 0) return cur;
    const actorByHandle = new Map<string, { wakeable: boolean; activeTurn: boolean; lastDoneMs: number }>();
    for (const node of actors) {
      const info = readActorStatus(node);
      if (!info) continue;
      actorByHandle.set(info.handle, {
        wakeable: isActorWakeableNode(node, nowMs, staleAfterSecs),
        activeTurn: info.activeTurn,
        lastDoneMs: info.lastDoneMs,
      });
    }
    const kept: OptimisticWake[] = [];
    for (const w of cur) {
      if (nowMs - w.sentAtMs >= ttlMs) continue;
      const sentMsg = messagesById.get(w.messageId);
      if (sentMsg?.status === 'failed') continue;
      // Superseded once the server reports a real wake or active turn for this message/thread.
      if (realByMessage.has(w.messageId) || realByThread.has(w.rootId)) continue;
      const actor = actorByHandle.get(w.handle);
      if (!actor || !actor.wakeable) continue;
      if (w.targetWasIdle && !actor.activeTurn && actor.lastDoneMs > w.baseDoneMs && actor.lastDoneMs >= w.sentAtMs - TRACE_CLOCK_SKEW_MS) {
        continue;
      }
      // Clear immediately if an agent already posted a new reply on this thread after the send.
      let replied = false;
      const replyFloor = w.baseAgentReplyAtMs ?? w.sentAtMs;
      for (const m of messagesById.values()) {
        if (m.id === w.messageId || m.authorKind !== 'agent') continue;
        if ((m.rootId ?? m.id) === w.rootId && m.createdAt > replyFloor && m.createdAt >= w.sentAtMs - TRACE_CLOCK_SKEW_MS) {
          replied = true;
          break;
        }
      }
      if (replied) continue;
      kept.push(w);
    }
    if (kept.length !== cur.length) {
      const removed = new Set(cur.filter((w) => !kept.includes(w)).map((w) => w.messageId));
      queueMicrotask(() => {
        if (sig?.aborted) return;
        const latest = optimisticWakes.peek();
        const next = latest.filter((w) => !removed.has(w.messageId));
        if (next.length !== latest.length) optimisticWakes.value = next;
      });
    }
    return kept;
  };

  if (doc && typeof doc.addEventListener === 'function') {
    const onTrace = (e: Event): void => {
      const parsed = parseTraceDetail((e as CustomEvent<unknown>).detail);
      if (parsed) ingestTrace(parsed);
    };
    const onReset = (): void => { resetTraces(); };
    doc.addEventListener(TRACE_PROGRESS_EVENT, onTrace, sig ? { signal: sig } : undefined);
    doc.addEventListener(TRACE_RESET_EVENT, onReset, sig ? { signal: sig } : undefined);
  }
  sig?.addEventListener('abort', () => {
    if (flushTimer !== null) { clearTimeout(flushTimer); flushTimer = null; }
  }, { once: true });

  return {
    version,
    optimisticWakes,
    getTrace: (agentId) => traces.get(stripAgentHandle(agentId)),
    ingestTrace,
    resetTraces,
    recordOptimisticSend,
    clearOptimisticSend,
    pruneOptimistic,
  };
}

interface SharedSlot {
  readonly store: ActivityPreviewStore;
  readonly ac: AbortController;
  refs: number;
}
const docStores = new WeakMap<Document, SharedSlot>();

/** Acquires the ref-counted per-Document `ActivityPreviewStore` shared by `swarm.feed` and `swarm.thread`. */
export function acquireActivityPreviewStore(doc: Document, sig: AbortSignal): ActivityPreviewStore {
  let slot = docStores.get(doc);
  if (!slot) {
    const ac = new AbortController();
    slot = { store: createActivityPreviewStore(doc, ac.signal), ac, refs: 0 };
    docStores.set(doc, slot);
  }
  slot.refs++;
  const release = (): void => {
    const cur = docStores.get(doc);
    if (!cur || cur !== slot) return;
    cur.refs--;
    if (cur.refs <= 0) {
      docStores.delete(doc);
      cur.ac.abort();
    }
  };
  if (sig.aborted) release();
  else sig.addEventListener('abort', release, { once: true });
  return slot.store;
}

export interface ThreadActivityBar {
  readonly el: HTMLElement;
  /** Updates the bar in place (`preserveDom`). Returns `{ changed, layoutChanged }`. */
  update(rootId: string, model: ResolvedThreadPreview | null, nowMs: number): { readonly changed: boolean; readonly layoutChanged: boolean };
  clear(): boolean;
  isExpanded(): boolean;
}

let barSeq = 0;

const PREVIEW_KIND_LABEL: Readonly<Record<'thought' | 'tool' | 'step', string>> = Object.freeze({
  thought: 'Thought',
  tool: 'Tool',
  step: 'Step',
});

/** Creates the bottom-of-thread `preserveDom` live activity indicator & collapsible preview bar. */
export function createThreadActivityBar(
  doc: Document,
  opts: {
    readonly signal: AbortSignal;
    readonly now?: () => number;
    readonly onLayoutToggle?: (before: () => void) => void;
  },
): ThreadActivityBar {
  const nowFn = opts.now ?? Date.now;
  const detailsId = `swarm-activity-details-${++barSeq}`;

  const el = doc.createElement('div');
  el.className = 'swarm-thread-activity';
  el.dataset['part'] = 'thread-activity';
  el.hidden = true;

  // Screen-reader live region updates ONLY on discrete phase/agent transitions (never 1s ticks or thought chunks).
  const sr = doc.createElement('span');
  sr.className = 'swarm-activity-sr';
  sr.setAttribute('role', 'status');
  sr.setAttribute('aria-live', 'polite');
  sr.setAttribute('aria-atomic', 'true');

  const head = doc.createElement('div');
  head.className = 'swarm-activity-head';

  const dot = doc.createElement('span');
  dot.className = 'swarm-activity-dot';
  dot.setAttribute('aria-hidden', 'true');

  const label = doc.createElement('span');
  label.className = 'swarm-activity-label';
  label.dataset['part'] = 'activity-label';

  const meta = doc.createElement('span');
  meta.className = 'swarm-activity-meta';
  meta.dataset['part'] = 'activity-meta';
  meta.hidden = true;

  const elapsed = doc.createElement('span');
  elapsed.className = 'swarm-activity-elapsed';
  elapsed.dataset['part'] = 'activity-elapsed';
  elapsed.setAttribute('aria-hidden', 'true');
  elapsed.hidden = true;

  const toggle = doc.createElement('button');
  toggle.type = 'button';
  toggle.className = 'swarm-activity-toggle';
  toggle.dataset['part'] = 'activity-toggle';
  toggle.setAttribute('aria-expanded', 'false');
  toggle.setAttribute('aria-controls', detailsId);
  toggle.textContent = 'Details';
  toggle.hidden = true;

  head.append(dot, label, meta, elapsed, toggle);

  const preview = doc.createElement('div');
  preview.className = 'swarm-activity-preview';
  preview.dataset['part'] = 'activity-preview';
  preview.hidden = true;

  const previewKind = doc.createElement('span');
  previewKind.className = 'swarm-activity-preview-kind';
  previewKind.dataset['part'] = 'activity-preview-kind';

  const previewText = doc.createElement('span');
  previewText.className = 'swarm-activity-preview-text';
  previewText.dataset['part'] = 'activity-preview-text';
  preview.append(previewKind, previewText);

  const details = doc.createElement('div');
  details.id = detailsId;
  details.className = 'swarm-activity-details';
  details.dataset['part'] = 'activity-details';
  details.hidden = true;

  const thought = doc.createElement('p');
  thought.className = 'swarm-activity-thought';
  thought.dataset['part'] = 'activity-thought';
  thought.hidden = true;

  const stepsList = doc.createElement('ol');
  stepsList.className = 'swarm-activity-steps';
  stepsList.dataset['part'] = 'activity-steps';
  stepsList.hidden = true;

  details.append(thought, stepsList);
  el.append(sr, head, preview, details);

  let activeRootId = '';
  let expanded = false;
  let lastSrSig = '';
  let lastStartedMs = 0;
  let lastHasDetails = false;
  let lastPreviewShown = false;
  let tickTimer: ReturnType<typeof setInterval> | null = null;
  const stepEls = new Map<string, { li: HTMLLIElement; name: HTMLSpanElement }>();

  const setText = (node: HTMLElement, next: string): boolean => {
    if (node.textContent === next) return false;
    node.textContent = next;
    return true;
  };
  const setHidden = (node: HTMLElement, next: boolean): boolean => {
    if (node.hidden === next) return false;
    node.hidden = next;
    return true;
  };

  const syncElapsed = (nowMs: number): boolean => {
    const txt = lastStartedMs > 0 ? formatElapsed(lastStartedMs, nowMs) : '';
    const c1 = setText(elapsed, txt);
    const c2 = setHidden(elapsed, !txt);
    return c1 || c2;
  };

  const stopTick = (): void => {
    if (tickTimer !== null) { clearInterval(tickTimer); tickTimer = null; }
  };
  const ensureTick = (): void => {
    if (tickTimer !== null || opts.signal.aborted || lastStartedMs <= 0) return;
    tickTimer = setInterval(() => {
      if (opts.signal.aborted || el.hidden || lastStartedMs <= 0) { stopTick(); return; }
      syncElapsed(nowFn());
    }, 1_000);
  };
  opts.signal.addEventListener('abort', stopTick, { once: true });

  const syncToggleAndDetails = (): boolean => {
    const showDetails = expanded && lastHasDetails;
    let changed = false;
    if (setHidden(toggle, !lastHasDetails)) changed = true;
    const expStr = showDetails ? 'true' : 'false';
    if (toggle.getAttribute('aria-expanded') !== expStr) {
      toggle.setAttribute('aria-expanded', expStr);
      changed = true;
    }
    if (setText(toggle, showDetails ? 'Hide' : 'Details')) changed = true;
    if (setHidden(details, !showDetails)) changed = true;
    if (setHidden(preview, showDetails || !lastPreviewShown)) changed = true;
    if (showDetails) {
      if (el.dataset['expanded'] !== 'true') { el.dataset['expanded'] = 'true'; changed = true; }
    } else if ('expanded' in el.dataset) {
      delete el.dataset['expanded'];
      changed = true;
    }
    return changed;
  };

  toggle.addEventListener('click', () => {
    if (!lastHasDetails) return;
    const apply = (): void => {
      expanded = !expanded;
      syncToggleAndDetails();
    };
    if (opts.onLayoutToggle) opts.onLayoutToggle(apply);
    else apply();
  }, { signal: opts.signal });

  const syncSteps = (steps: readonly LiveToolStep[]): boolean => {
    let changed = setHidden(stepsList, steps.length === 0);
    const keep = new Set<string>();
    for (let i = 0; i < steps.length; i++) {
      const s = steps[i]!;
      keep.add(s.key);
      let rec = stepEls.get(s.key);
      if (!rec) {
        const li = doc.createElement('li');
        li.className = 'swarm-activity-step';
        const mark = doc.createElement('span');
        mark.className = 'swarm-activity-step-mark';
        mark.setAttribute('aria-hidden', 'true');
        const name = doc.createElement('span');
        name.className = 'swarm-activity-step-name';
        li.append(mark, name);
        rec = { li, name };
        stepEls.set(s.key, rec);
        changed = true;
      }
      if (rec.li.dataset['state'] !== s.state) { rec.li.dataset['state'] = s.state; changed = true; }
      const text = s.state === 'running' ? `${s.name}…` : (s.state === 'error' ? `${s.name} (failed)` : s.name);
      if (setText(rec.name, text)) changed = true;
      if (stepsList.children[i] !== rec.li) {
        stepsList.insertBefore(rec.li, stepsList.children[i] ?? null);
        changed = true;
      }
    }
    for (const [k, rec] of stepEls) {
      if (!keep.has(k)) {
        rec.li.remove();
        stepEls.delete(k);
        changed = true;
      }
    }
    return changed;
  };

  const clear = (): boolean => {
    stopTick();
    const wasVisible = !el.hidden;
    activeRootId = '';
    expanded = false;
    lastStartedMs = 0;
    lastHasDetails = false;
    lastPreviewShown = false;
    lastSrSig = '';
    let changed = setHidden(el, true);
    if (setText(sr, '')) changed = true;
    if (setText(label, '')) changed = true;
    if (setText(meta, '')) changed = true;
    if (setHidden(meta, true)) changed = true;
    if (setText(elapsed, '')) changed = true;
    if (setHidden(elapsed, true)) changed = true;
    if (setText(previewText, '')) changed = true;
    if (setText(thought, '')) changed = true;
    if (setHidden(thought, true)) changed = true;
    if (syncSteps([])) changed = true;
    if (syncToggleAndDetails()) changed = true;
    if ('phase' in el.dataset) { delete el.dataset['phase']; changed = true; }
    return changed || wasVisible;
  };

  const update: ThreadActivityBar['update'] = (rootId, model, nowMs) => {
    const fmt = model ? formatThreadActivity(model.activity) : null;
    if (!rootId || !model || !fmt) {
      const wasVisible = !el.hidden;
      const changed = clear();
      return { changed, layoutChanged: wasVisible };
    }
    const prevHidden = el.hidden;
    const prevPreviewHidden = preview.hidden;
    const prevDetailsHidden = details.hidden;
    const prevToggleHidden = toggle.hidden;

    if (activeRootId !== rootId) {
      activeRootId = rootId;
      expanded = false;
      lastSrSig = '';
    }

    let changed = false;
    if (setHidden(el, false)) changed = true;
    if (el.dataset['phase'] !== fmt.phase) { el.dataset['phase'] = fmt.phase; changed = true; }
    if (setText(label, fmt.text)) changed = true;
    if (label.getAttribute('title') !== fmt.label) { label.setAttribute('title', fmt.label); changed = true; }
    if (lastSrSig !== fmt.label) {
      lastSrSig = fmt.label;
      if (setText(sr, fmt.label)) changed = true;
    }
    if (setText(meta, model.metaText)) changed = true;
    if (setHidden(meta, !model.metaText)) changed = true;
    if (model.metaText) {
      if (meta.getAttribute('title') !== model.metaText.replace(/^·\s*/, '')) {
        meta.setAttribute('title', model.metaText.replace(/^·\s*/, ''));
      }
    } else if (meta.hasAttribute('title')) {
      meta.removeAttribute('title');
    }

    lastStartedMs = model.startedMs;
    if (syncElapsed(nowMs)) changed = true;
    if (lastStartedMs > 0) ensureTick();
    else stopTick();

    lastPreviewShown = Boolean(model.previewKind && model.previewText);
    if (model.previewKind && model.previewText) {
      if (preview.dataset['kind'] !== model.previewKind) { preview.dataset['kind'] = model.previewKind; changed = true; }
      if (setText(previewKind, PREVIEW_KIND_LABEL[model.previewKind])) changed = true;
      if (setText(previewText, model.previewText)) changed = true;
      if (previewText.getAttribute('title') !== model.previewText) previewText.setAttribute('title', model.previewText);
    } else {
      if ('kind' in preview.dataset) { delete preview.dataset['kind']; changed = true; }
      if (setText(previewKind, '')) changed = true;
      if (setText(previewText, '')) changed = true;
      if (previewText.hasAttribute('title')) previewText.removeAttribute('title');
    }

    const detailsPinned = !details.hidden && (details.scrollHeight - details.clientHeight - details.scrollTop <= 16);
    const thoughtChanged = setText(thought, model.thoughtText);
    if (thoughtChanged) changed = true;
    if (setHidden(thought, !model.thoughtText)) changed = true;
    const stepsChanged = syncSteps(model.steps);
    if (stepsChanged) changed = true;

    lastHasDetails = model.hasDetails;
    if (!lastHasDetails) expanded = false;
    if (syncToggleAndDetails()) changed = true;

    if (detailsPinned && (thoughtChanged || stepsChanged)) {
      details.scrollTop = details.scrollHeight;
    }

    const layoutChanged = prevHidden !== el.hidden
      || prevPreviewHidden !== preview.hidden
      || prevDetailsHidden !== details.hidden
      || prevToggleHidden !== toggle.hidden
      || (!details.hidden && (thoughtChanged || stepsChanged));
    return { changed, layoutChanged };
  };

  return { el, update, clear, isExpanded: () => expanded && !details.hidden };
}

function escapeAttrValue(raw: string): string {
  if (typeof CSS !== 'undefined' && typeof CSS.escape === 'function') return CSS.escape(raw);
  return raw.replace(/["\\]/g, '\\$&');
}

function ensureStatusSlot(article: HTMLElement, actions: HTMLElement | null): HTMLElement | null {
  const head = article.querySelector<HTMLElement>(':scope > imp-message > .imp-message-header');
  // Defer on detached `<imp-message>` rows until `connectedCallback` builds `.imp-message-header`.
  if (!head && !article.isConnected && article.querySelector(':scope > imp-message')) return null;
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
    if (slot.parentElement !== head || head.lastElementChild !== slot) head.appendChild(slot);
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

/** Applies or clears live agent activity in place on a feed or thread `.swarm-entry` row. */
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

/** Applies live activity to a freshly rendered/reused row, deferring until connected if needed. */
export function applyRowActivityWhenConnected(
  el: HTMLElement,
  id: string,
  getMap: () => ReadonlyMap<string, ThreadActivity>,
  sig: AbortSignal,
): void {
  const act = getMap().get(id);
  if (!act) {
    if (el.dataset['hasActivity']) applyEntryActivity(el, null);
    return;
  }
  if (applyEntryActivity(el, act) || el.isConnected) return;
  queueMicrotask(() => {
    if (sig.aborted) return;
    if (el.isConnected) applyEntryActivity(el, getMap().get(id));
    else if (typeof requestAnimationFrame === 'function') {
      requestAnimationFrame(() => {
        if (!sig.aborted && el.isConnected) applyEntryActivity(el, getMap().get(id));
      });
    }
  });
}

/** Updates only mounted `.swarm-entry` elements referenced by `prev` or `next` (O(active threads)). */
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
  for (const [id, act] of next) syncId(id, act);
  for (const id of prev.keys()) if (!next.has(id)) syncId(id, null);
  return changed;
}
