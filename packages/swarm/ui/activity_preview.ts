// Live agent progress store (SSE trace_delta + optimistic wakes) and preserveDom thread activity bar.
// Separate from committed Store messages (Reply Boundary); zero network/storage I/O.

import type { ImpMarkdown } from '@imp/components/markdown.js';
import {
  BOTTOM_THRESHOLD_PX,
  attachKeyboardScrollAnchor,
  hasUserScrollUp,
  isInInactivePane,
  isScrollGestureActive,
  rebaseKeyboardScroll,
  syncKeyboardScroll,
} from '@imp/components/scroll_helpers.js';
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
  type ThreadWaiting,
  formatThreadActivity,
  formatThreadWaiting,
  isActorWakeableNode,
  projectThreadActivity,
  readForkParentHandle,
  stripAgentHandle,
  wakeNodeHasHumanWakes,
} from './message_status.js';
import {
  type AgentLinkOptions,
  type ProfileResolveContext,
  extractMentions,
  linkifyMarkdownMentions,
  setMentionText,
} from './tokens.js';

const TRACE_PROGRESS_EVENT = 'imp-trace-progress' as const;
const TRACE_RESET_EVENT = 'imp-trace-reset' as const;
export const DEFAULT_OPTIMISTIC_WAKE_TTL_MS = 8_000;

const MAX_TRACKED_AGENTS = 32;
const MAX_THOUGHT_TAIL_CHARS = 2_000;
const MAX_THOUGHT_SUMMARY_CHARS = 94;
const MAX_RECENT_STEPS = 6;
const MAX_OPTIMISTIC_WAKES = 24;
const TRACE_CLOCK_SKEW_MS = 2_000;
const TRACE_FLUSH_COALESCE_MS = 60;
const INTERNAL_TOKEN_RE = /(?:\bstate:store:|\[store(?::[^\]]*)?\s+seq=|\[fork_(?:wake|recovery|followup)\]|\bswarm_wake\b|\bclient_op_id\b|\bswarm\.attention\.wake\b)/i;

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

/** Normalized, allowlisted trace event forwarded from `clients/web/core/host/sse_worker.ts`. */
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

export { wakeNodeHasHumanWakes };

export interface QueuedWakeSeedInput {
  readonly id: string;
  readonly version: number;
  readonly updated_at: number;
  readonly body: Readonly<Record<string, unknown>>;
}

export interface LiveWakeBridge {
  getSeq(): number;
  seed(seeds: readonly QueuedWakeSeedInput[], startSeq: number): void;
}

const liveWakeBridges = new WeakMap<object, LiveWakeBridge>();

/** Registers the live SSE wake-bucket bridge for `bus` so `/api/feed` seeds hydrate `bus.liveWakes`. */
export function registerLiveWakeBridge(bus: object, bridge: LiveWakeBridge, sig: AbortSignal): void {
  if (sig.aborted) return;
  liveWakeBridges.set(bus, bridge);
  sig.addEventListener('abort', () => {
    if (liveWakeBridges.get(bus) === bridge) liveWakeBridges.delete(bus);
  }, { once: true });
}

/** Returns the current live SSE sequence watermark tracked for `bus.liveWakes`. */
export function getLiveWakeSeq(bus: object): number {
  return liveWakeBridges.get(bus)?.getSeq() ?? 0;
}

/** Validates and seeds `/api/feed` `queued_wakes` into `bus.liveWakes` via the registered live bridge. */
export function seedLiveWakes(
  bus: object,
  raw: readonly unknown[] | undefined,
  startSeq = 0,
): void {
  if (!raw || raw.length === 0) return;
  const bridge = liveWakeBridges.get(bus);
  if (!bridge) return;
  const seeds: QueuedWakeSeedInput[] = [];
  for (const item of raw) {
    const r = asObj(item);
    const id = r ? asStr(r['id']) : null;
    const body = r ? asObj(r['body']) : null;
    if (!id || !body || !asStr(body['target']) || !Array.isArray(body['wakes'])) continue;
    const v = asNum(r!['version']);
    const u = asNum(r!['updated_at']);
    seeds.push({ id, version: v !== null && v > 0 ? Math.floor(v) : 1, updated_at: u !== null && u >= 0 ? u : 0, body });
  }
  if (seeds.length > 0) bridge.seed(seeds, startSeq);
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
    realWaitingByThread?: ReadonlyMap<string, ThreadWaiting>,
    realWaitingByMessage?: ReadonlyMap<string, ThreadWaiting>,
  ): readonly OptimisticWake[];
}

export interface ResolvedThreadPreview {
  readonly activity: ThreadActivity;
  readonly startedMs: number;
  readonly metaText: string;
  readonly previewKind: 'thought' | 'tool' | 'step' | null;
  readonly previewText: string;
  readonly thoughtText: string;
  readonly thoughtTruncated?: boolean;
  readonly taskForm?: string;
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

export function sanitizeToolLabel(raw: unknown): string | null {
  const s = asStr(raw);
  return s ? (s.replace(/[^A-Za-z0-9_.:/-]/g, '').slice(0, 64) || null) : null;
}

const FENCE_RE = /^ {0,3}(`{3,}|~{3,})(.*)$/;
const closesFence = (ln: string, ch: string, len: number): boolean => {
  const t = ln.trim();
  return t.length >= len && !t.replaceAll(ch, '');
};
const withEllipsis = (s: string): string => (s.startsWith('…') ? s : `…${s}`);

function sliceThoughtTail(text: string, maxChars: number): { readonly text: string; readonly truncated: boolean } {
  if (text.length <= maxChars) return { text, truncated: false };
  let start = text.length - maxChars;
  if (start > 0 && text[start - 1] !== '\n') {
    const probe = text.slice(start, start + Math.min(160, maxChars >> 2));
    const para = probe.indexOf('\n\n');
    const nl = para >= 0 ? para + 1 : probe.indexOf('\n');
    const sp = nl < 0 ? probe.slice(0, 40).search(/[ \t]/) : -1;
    if (nl >= 0) start += nl + 1;
    else if (sp >= 0) start += sp + 1;
  }
  const pre = text.slice(0, start);
  const preNl = pre.lastIndexOf('\n') + 1;
  const atLine = start === 0 || text[start - 1] === '\n';
  let cut = atLine ? text.slice(start).replace(/^\n+/, '') : text.slice(start).trimStart();
  let fence: { ch: string; len: number; hdr: string } | null = null;
  for (const ln of pre.slice(0, preNl).split('\n')) {
    if (fence) { if (closesFence(ln, fence.ch, fence.len)) fence = null; continue; }
    const m = FENCE_RE.exec(ln);
    if (m && !(m[1]![0] === '`' && m[2]!.includes('`'))) fence = { ch: m[1]![0]!, len: m[1]!.length, hdr: ln.trim() };
  }
  if (fence) {
    const nl = cut.indexOf('\n');
    const first = nl >= 0 ? cut.slice(0, nl) : cut;
    cut = atLine && closesFence(first, fence.ch, fence.len)
      ? (nl >= 0 ? cut.slice(nl + 1).replace(/^\n+/, '') : '')
      : `${fence.hdr}\n${atLine ? cut : withEllipsis(cut)}`;
  } else if (!atLine && cut) {
    let open = 0;
    for (const m of pre.slice(preNl).matchAll(/`+/g)) open = !open ? m[0].length : (m[0].length === open ? 0 : open);
    const ticks = open ? '`'.repeat(open) : '';
    const first = cut.split('\n', 1)[0] ?? '';
    if (open && cut.startsWith(ticks) && cut[open] !== '`') cut = `…${cut.slice(open)}`;
    else if (open && [...first.matchAll(/`+/g)].some((m) => m[0].length === open)) cut = `${ticks}…${cut}`;
    else cut = withEllipsis(cut);
  }
  return { text: cut, truncated: true };
}

/** Strips internal debug lines/control chars and returns a markdown-safe bounded tail. */
export function formatPreviewThought(
  raw: string,
  maxChars = MAX_THOUGHT_TAIL_CHARS,
): { readonly text: string; readonly truncated: boolean } {
  if (!raw) return { text: '', truncated: false };
  const joined = raw
    .replace(/\r\n?/g, '\n')
    .replace(/[\u0000-\u0008\u000B\u000C\u000E-\u001F\u007F]/g, '')
    .split('\n').filter((ln) => !INTERNAL_TOKEN_RE.test(ln)).join('\n').trim();
  return sliceThoughtTail(joined, maxChars);
}

export function sanitizePreviewProse(raw: string, maxChars = MAX_THOUGHT_TAIL_CHARS): string {
  return formatPreviewThought(raw, maxChars).text;
}

export function summarizeThoughtText(raw: string, maxChars = MAX_THOUGHT_SUMMARY_CHARS): string {
  const clean = sanitizePreviewProse(raw, MAX_THOUGHT_TAIL_CHARS);
  if (!clean) return '';
  const lines = clean.split('\n');
  let fallback = '';
  for (let i = lines.length - 1; i >= 0; i--) {
    const line = (lines[i] ?? '')
      .replace(/^\s*(?:#{1,6}\s+|[-*+]\s+(?:\[[ xX~]\]\s+)?|\d+\.\s+|>\s*)/, '')
      .replace(/[*_`~]+/g, '')
      .replace(/\s+/g, ' ')
      .trim();
    if (!line || line === '…' || INTERNAL_TOKEN_RE.test(line)) continue;
    if (!fallback || line.length >= 6) fallback = line;
    if (line.length >= 6) break;
  }
  if (!fallback || fallback.length <= maxChars) return fallback;
  return `${fallback.slice(0, Math.max(1, maxChars - 1)).trimEnd()}…`;
}

export function formatElapsed(startedMs: number, nowMs: number): string {
  if (!Number.isFinite(startedMs) || startedMs <= 0 || !Number.isFinite(nowMs)) return '';
  const secs = Math.max(0, Math.floor((nowMs - startedMs) / 1000));
  if (secs < 1) return '';
  if (secs < 60) return `${secs}s`;
  const mins = Math.floor(secs / 60), rem = secs % 60;
  if (mins < 60) return rem > 0 ? `${mins}m ${rem}s` : `${mins}m`;
  const hrs = Math.floor(mins / 60), remM = mins % 60;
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

export function reduceAgentTrace(prev: AgentTraceState | undefined, ev: TraceProgressEvent): AgentTraceState | null {
  if (prev && ev.seq > 0 && prev.lastSeq > 0 && ev.seq <= prev.lastSeq) return prev;
  if (ev.kind === 'turn.done' || ev.kind === 'turn.preempted') {
    return prev && ev.turn > 0 && prev.turn > 0 && ev.turn < prev.turn ? prev : null;
  }
  const ts = ev.createdAt > 0 ? ev.createdAt : (prev?.updatedAt ?? 0);
  const newTurn = !prev || prev.done || ev.kind === 'turn.start' || (ev.turn > 0 && prev.turn > 0 && ev.turn !== prev.turn);
  const base: AgentTraceState = newTurn
    ? {
        agentId: ev.agentId, turn: ev.turn, step: ev.step, lastSeq: ev.seq, startedAt: ts, updatedAt: ts,
        thought: '', thoughtStep: 0, activeTool: null, steps: [], stepCount: 0, sawStep: false, sawThought: false, done: false,
      }
    : prev;
  const lastSeq = ev.seq > base.lastSeq ? ev.seq : base.lastSeq;
  const turn = ev.turn > 0 ? ev.turn : base.turn;
  const step = ev.step > 0 ? ev.step : base.step;
  const next = { ...base, lastSeq, turn, step, updatedAt: ts > 0 ? Math.max(base.updatedAt, ts) : base.updatedAt };
  const cap = MAX_THOUGHT_TAIL_CHARS * 2;
  if (ev.kind === 'turn.start') return next;
  if (ev.kind === 'step.start') {
    return { ...next, activeTool: null, sawStep: true, stepCount: Math.max(base.stepCount, step > 0 ? step : base.stepCount + 1) };
  }
  if (ev.kind === 'model.thought') {
    const chunk = ev.text ?? '';
    if (!chunk) return { ...next, sawStep: true };
    const sameStep = base.thoughtStep === step || step === 0 || base.thoughtStep === 0;
    const thought = sliceThoughtTail(sameStep ? `${base.thought}${chunk}` : chunk, cap).text;
    return { ...next, thought, thoughtStep: step || base.thoughtStep, activeTool: null, sawStep: true, sawThought: true, stepCount: Math.max(base.stepCount, step > 0 ? step : 1) };
  }
  if (ev.kind === 'step.done') {
    const raw = ev.text?.trim();
    const use = Boolean(raw && (!base.thought || (step > 0 && base.thoughtStep !== step)));
    return {
      ...next,
      thought: use ? sliceThoughtTail(raw!, cap).text : base.thought,
      thoughtStep: use ? (step || base.thoughtStep) : base.thoughtStep,
      sawStep: true,
      sawThought: use || base.sawThought,
      stepCount: Math.max(base.stepCount, step > 0 ? step : base.stepCount),
    };
  }
  if (ev.kind === 'tool.call') {
    const name = sanitizeToolLabel(ev.tool);
    if (!name) return next;
    const key = ev.callId || `${turn}:${step}:${lastSeq || base.steps.length}:${name}`;
    const steps = [...base.steps.filter((s) => s.key !== key), { key, name, state: 'running' as const }].slice(-MAX_RECENT_STEPS);
    return { ...next, activeTool: name, steps, sawStep: true, stepCount: Math.max(base.stepCount, step > 0 ? step : 1) };
  }
  if (ev.kind === 'tool.done') {
    const name = sanitizeToolLabel(ev.tool);
    const state: ToolStepState = ev.ok === false ? 'error' : 'done';
    const steps = [...base.steps];
    let idx = ev.callId ? steps.findIndex((s) => s.key === ev.callId) : -1;
    if (idx < 0 && name) {
      for (let i = steps.length - 1; i >= 0; i--) if (steps[i]!.name === name && steps[i]!.state === 'running') { idx = i; break; }
    }
    if (idx >= 0) steps[idx] = { key: steps[idx]!.key, name: steps[idx]!.name, state };
    const activeTool = [...steps].reverse().find((s) => s.state === 'running')?.name ?? null;
    return { ...next, activeTool, steps };
  }
  // model.error: drop aborted in-step thought so retries do not splice onto stale reasoning.
  return { ...next, thought: '', activeTool: null };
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
  if (!candidates.size) return null;
  const pick = (c: { handle: string; activeTurn: boolean; lastDoneMs: number }) =>
    ({ handle: c.handle, targetWasIdle: !c.activeTurn, baseDoneMs: c.lastDoneMs });
  for (const mention of extractMentions(text)) {
    const hit = candidates.get(mention.toLowerCase());
    if (hit) return pick(hit);
  }
  const lead = candidates.get('lead') ?? [...candidates.values()].find((c) => c.isLead);
  return lead ? pick(lead) : null;
}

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
        if (m.authorKind === 'agent' && (m.rootId ?? m.id) === opts.rootId && m.createdAt > max) max = m.createdAt;
      }
    }
    baseAgentReplyAtMs = max;
  }
  store.recordOptimisticSend({
    messageId: opts.messageId, rootId: opts.rootId, sentAtMs: opts.sentAtMs, ...target,
    ...(baseAgentReplyAtMs !== undefined ? { baseAgentReplyAtMs } : {}),
  });
}

export function matchTraceForTurn(turn: ActiveTurnRef, trace: AgentTraceState | undefined): AgentTraceState | null {
  if (!trace || trace.done || !turn.exclusiveThread) return null;
  const floor = turn.turnStartedMs - TRACE_CLOCK_SKEW_MS;
  if (turn.turnStartedMs > 0 && ((trace.startedAt > 0 && trace.startedAt < floor) || (trace.updatedAt > 0 && trace.updatedAt < floor))) {
    return null;
  }
  return trace;
}

function upgradePhase(base: ActivityPhase, turn: ActiveTurnRef, trace: AgentTraceState | null): ActivityPhase {
  if (!trace || base === ACTIVITY_PHASE.waiting) return base;
  if (trace.activeTool) {
    return turn.isReviewer ? ACTIVITY_PHASE.reviewing : ACTIVITY_PHASE.working;
  }
  if (base === ACTIVITY_PHASE.looking && (trace.sawThought || trace.sawStep)) {
    return ACTIVITY_PHASE.thinking;
  }
  return base;
}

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
  readonly waitingByThread: ReadonlyMap<string, ThreadWaiting>;
  readonly waitingByMessage: ReadonlyMap<string, ThreadWaiting>;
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
        res.waitingByThread,
        res.waitingByMessage,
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
  const excludeActive = (
    waiting: ReadonlyMap<string, ThreadWaiting>,
    active: ReadonlyMap<string, ThreadActivity>,
  ): ReadonlyMap<string, ThreadWaiting> => {
    if (waiting.size === 0 || active.size === 0) return waiting;
    let out: Map<string, ThreadWaiting> | null = null;
    for (const [k, v] of waiting) {
      if (active.has(k)) {
        if (!out) {
          out = new Map();
          for (const [pk, pv] of waiting) {
            if (pk === k) break;
            out.set(pk, pv);
          }
        }
      } else if (out) {
        out.set(k, v);
      }
    }
    return out ?? waiting;
  };
  const waitingByThread = excludeActive(res.waitingByThread, byThread);
  const waitingByMessage = excludeActive(res.waitingByMessage, byMessage);
  let nextExpiryMs = res.nextExpiryMs;
  for (const w of optimistic) {
    const exp = w.sentAtMs + DEFAULT_OPTIMISTIC_WAKE_TTL_MS;
    if (nextExpiryMs === null || exp < nextExpiryMs) nextExpiryMs = exp;
  }
  return { res, optimistic, byThread, byMessage, waitingByThread, waitingByMessage, lookupNode, nextExpiryMs };
}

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

  // Trust live trace.activeTool over stale persisted Store meta.active_tool.
  const activeTool = trace
    ? trace.activeTool
    : (previewTurn?.activeTool ? sanitizeToolLabel(previewTurn.activeTool) : null);
  const steps = trace?.steps ?? [];
  const stepCount = trace?.stepCount ?? 0;
  const formatted = trace?.thought ? formatPreviewThought(trace.thought, MAX_THOUGHT_TAIL_CHARS) : null;
  const thoughtText = formatted?.text ?? '';
  const thoughtTruncated = formatted?.truncated ?? false;
  const thoughtSummary = thoughtText ? summarizeThoughtText(thoughtText) : '';

  let taskForm = '';
  if (previewTurn?.taskId && input.lookupTaskActiveForm) {
    const raw = input.lookupTaskActiveForm(previewTurn.taskId);
    if (raw) taskForm = summarizeThoughtText(raw, 120);
  }

  const metaParts: string[] = [];
  if (activeTool) metaParts.push(`${otherPrefix}running ${activeTool}`);
  if (stepCount > 1) metaParts.push(`${stepCount} steps`);
  const metaText = metaParts.join(' · ');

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
  return { activity, startedMs, metaText, previewKind, previewText, thoughtText, thoughtTruncated, taskForm, steps, hasDetails };
}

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
    realWaitingByThread,
    realWaitingByMessage,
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
      if (
        realByMessage.has(w.messageId)
        || realByThread.has(w.rootId)
        || realWaitingByMessage?.has(w.messageId)
        || realWaitingByThread?.has(w.rootId)
      ) continue;
      const actor = actorByHandle.get(w.handle);
      if (!actor || !actor.wakeable) continue;
      if (w.targetWasIdle && !actor.activeTurn && actor.lastDoneMs > w.baseDoneMs && actor.lastDoneMs >= w.sentAtMs - TRACE_CLOCK_SKEW_MS) {
        continue;
      }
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

const STEP_STATE_LABEL: Readonly<Record<ToolStepState, string>> = Object.freeze({
  running: 'Running',
  done: 'Done',
  error: 'Failed',
});

const setText = (n: HTMLElement, v: string): boolean => (n.textContent === v ? false : ((n.textContent = v), true));
const setHidden = (n: HTMLElement, v: boolean): boolean => (n.hidden === v ? false : ((n.hidden = v), true));
const setAttr = (n: HTMLElement, k: string, v: string): boolean =>
  v ? (n.getAttribute(k) === v ? false : (n.setAttribute(k, v), true))
    : (n.hasAttribute(k) ? (n.removeAttribute(k), true) : false);
const setData = (n: HTMLElement, k: string, v: string): boolean =>
  v ? (n.dataset[k] === v ? false : ((n.dataset[k] = v), true))
    : (k in n.dataset ? (delete n.dataset[k], true) : false);

export function createThreadActivityBar(
  doc: Document,
  opts: {
    readonly signal: AbortSignal;
    readonly now?: () => number;
    readonly onLayoutToggle?: (before: () => void) => void;
    readonly onOpenProfile?: (raw: string, kind?: 'human' | 'agent' | 'system') => void;
    readonly onOpenAgent?: (handle: string) => void;
    readonly onOpenHuman?: (handle: string) => void;
    readonly getProfileContext?: () => ProfileResolveContext | undefined;
  },
): ThreadActivityBar {
  const nowFn = opts.now ?? Date.now;
  const agentLinkOpts: AgentLinkOptions = { ...opts, forceAgent: true };
  const detailsId = `swarm-activity-details-${++barSeq}`;
  const mk = <K extends keyof HTMLElementTagNameMap>(tag: K, cls: string, part?: string): HTMLElementTagNameMap[K] => {
    const n = doc.createElement(tag);
    n.className = cls;
    if (part) n.dataset['part'] = part;
    return n;
  };
  const mkIcon = (cls: string, name: string): HTMLElement => {
    const ic = doc.createElement('imp-icon');
    ic.className = cls;
    ic.setAttribute('name', name);
    ic.setAttribute('size', 'sm');
    ic.setAttribute('aria-hidden', 'true');
    return ic;
  };
  const mkSection = (part: string, title: string, notePart?: string) => {
    const sec = mk('section', 'swarm-activity-section', part);
    sec.hidden = true;
    const hId = `${detailsId}-${part}`;
    sec.setAttribute('aria-labelledby', hId);
    const sh = mk('div', 'swarm-activity-section-head');
    const st = mk('h3', 'swarm-activity-section-title');
    st.id = hId;
    st.textContent = title;
    const note = mk('span', 'swarm-activity-section-note', notePart);
    note.hidden = true;
    sh.append(st, note);
    sec.appendChild(sh);
    return { sec, note };
  };

  const el = mk('div', 'swarm-thread-activity', 'thread-activity');
  el.hidden = true;

  // Updates only on discrete phase/agent changes, never 1s ticks or thought chunks.
  const sr = mk('span', 'swarm-activity-sr');
  sr.setAttribute('role', 'status');
  sr.setAttribute('aria-live', 'polite');
  sr.setAttribute('aria-atomic', 'true');

  const head = mk('div', 'swarm-activity-head');
  const headMain = mk('div', 'swarm-activity-head-main');
  const headRow = mk('div', 'swarm-activity-head-row');
  const dot = mk('span', 'swarm-activity-dot');
  dot.setAttribute('aria-hidden', 'true');
  const label = mk('span', 'swarm-activity-label', 'activity-label');
  const elapsed = mk('span', 'swarm-activity-elapsed', 'activity-elapsed');
  elapsed.setAttribute('aria-hidden', 'true');
  elapsed.hidden = true;
  headRow.append(dot, label, elapsed);

  const meta = mk('span', 'swarm-activity-meta', 'activity-meta');
  meta.hidden = true;
  headMain.append(headRow, meta);

  const toggle = mk('button', 'swarm-activity-toggle', 'activity-toggle');
  toggle.type = 'button';
  toggle.setAttribute('aria-expanded', 'false');
  toggle.setAttribute('aria-controls', detailsId);
  toggle.hidden = true;
  const togglePill = mk('span', 'swarm-activity-toggle-pill');
  const toggleText = mk('span', 'swarm-activity-toggle-text');
  toggleText.textContent = 'Details';
  togglePill.append(toggleText, mkIcon('swarm-activity-toggle-icon', 'chevron-down'));
  toggle.appendChild(togglePill);

  head.append(headMain, toggle);

  const preview = mk('div', 'swarm-activity-preview', 'activity-preview');
  preview.hidden = true;
  const previewKind = mk('span', 'swarm-activity-preview-kind', 'activity-preview-kind');
  const previewText = mk('span', 'swarm-activity-preview-text', 'activity-preview-text');
  preview.append(previewKind, previewText);

  const details = mk('div', 'swarm-activity-details', 'activity-details');
  details.id = detailsId;
  details.setAttribute('role', 'region');
  attachKeyboardScrollAnchor(details, { signal: opts.signal });
  details.setAttribute('aria-label', 'Activity details');
  details.tabIndex = 0;
  details.hidden = true;

  const taskSec = mkSection('activity-task-section', 'Current step');
  const taskStep = mk('p', 'swarm-activity-task-step', 'activity-task-step');
  taskSec.sec.appendChild(taskStep);

  const thoughtSec = mkSection('activity-thought-section', 'Thought', 'activity-thought-note');
  thoughtSec.note.textContent = 'Earlier trimmed';
  const thought = doc.createElement('imp-markdown') as ImpMarkdown;
  thought.className = 'swarm-activity-thought';
  thought.dataset['part'] = 'activity-thought';
  thought.hidden = true;
  thoughtSec.sec.appendChild(thought);

  const stepsSec = mkSection('activity-steps-section', 'Tool calls', 'activity-steps-count');
  const stepsList = mk('ol', 'swarm-activity-steps', 'activity-steps');
  stepsList.hidden = true;
  stepsSec.sec.appendChild(stepsList);

  details.append(taskSec.sec, thoughtSec.sec, stepsSec.sec);
  el.append(sr, head, preview, details);

  let activeRootId = '';
  let expanded = false;
  let lastSrSig = '';
  let lastStartedMs = 0;
  let lastHasDetails = false;
  let lastPreviewShown = false;
  let lastThought = '';
  let renderedThought = '';
  let lastThoughtStreaming = false;
  let tickTimer: ReturnType<typeof setInterval> | null = null;
  const stepEls = new Map<string, { li: HTMLLIElement; mark: HTMLSpanElement; icon: HTMLElement; name: HTMLSpanElement; state: HTMLSpanElement }>();

  const flushThought = (): boolean => {
    let c = false;
    if (renderedThought !== lastThought) { renderedThought = lastThought; thought.src = lastThought; c = true; }
    if (thought.streaming !== lastThoughtStreaming) { thought.streaming = lastThoughtStreaming; c = true; }
    if (c && lastThought.includes('@')) {
      linkifyMarkdownMentions(thought, opts);
      queueMicrotask(() => { if (!opts.signal.aborted && renderedThought.includes('@')) linkifyMarkdownMentions(thought, opts); });
    }
    return c;
  };

  const syncElapsed = (nowMs: number): boolean => {
    const txt = lastStartedMs > 0 ? formatElapsed(lastStartedMs, nowMs) : '';
    const c = setText(elapsed, txt);
    return setHidden(elapsed, !txt) || c;
  };

  const stopTick = (): void => { if (tickTimer !== null) { clearInterval(tickTimer); tickTimer = null; } };
  const ensureTick = (): void => {
    if (tickTimer !== null || opts.signal.aborted || lastStartedMs <= 0) return;
    tickTimer = setInterval(() => {
      if (opts.signal.aborted || el.hidden || lastStartedMs <= 0) { stopTick(); return; }
      if (
        el.ownerDocument?.visibilityState === 'hidden'
        || (typeof el.closest === 'function' && el.closest('[hidden],[data-pane-inactive="true"]'))
      ) return;
      syncElapsed(nowFn());
    }, 1_000);
  };
  opts.signal.addEventListener('abort', stopTick, { once: true });

  const syncToggleAndDetails = (): boolean => {
    const show = expanded && lastHasDetails;
    let c = show && flushThought();
    c = setHidden(toggle, !lastHasDetails) || c;
    c = setAttr(toggle, 'aria-expanded', show ? 'true' : 'false') || c;
    c = setText(toggleText, show ? 'Hide' : 'Details') || c;
    c = setHidden(details, !show) || c;
    c = setHidden(preview, show || !lastPreviewShown) || c;
    return setData(el, 'expanded', show ? 'true' : '') || c;
  };

  toggle.addEventListener('click', () => {
    if (!lastHasDetails) return;
    const apply = (): void => { expanded = !expanded; syncToggleAndDetails(); };
    if (opts.onLayoutToggle) opts.onLayoutToggle(apply);
    else apply();
  }, { signal: opts.signal });

  const syncSteps = (steps: readonly LiveToolStep[]): boolean => {
    const empty = !steps.length;
    let c = setHidden(stepsList, empty);
    c = setHidden(stepsSec.sec, empty) || c;
    c = setHidden(stepsSec.note, empty) || c;
    c = setText(stepsSec.note, empty ? '' : String(steps.length)) || c;
    const keep = new Set<string>();
    for (let i = 0; i < steps.length; i++) {
      const s = steps[i]!;
      keep.add(s.key);
      let rec = stepEls.get(s.key);
      if (!rec) {
        const li = mk('li', 'swarm-activity-step');
        const mark = mk('span', 'swarm-activity-step-mark');
        mark.setAttribute('aria-hidden', 'true');
        const icon = mkIcon('swarm-activity-step-icon', 'check');
        const name = mk('span', 'swarm-activity-step-name');
        const state = mk('span', 'swarm-activity-step-state');
        li.append(mark, icon, name, state);
        rec = { li, mark, icon, name, state };
        stepEls.set(s.key, rec);
        c = true;
      }
      if (setData(rec.li, 'state', s.state)) {
        const running = s.state === 'running';
        rec.mark.hidden = !running;
        rec.icon.hidden = running;
        if (!running) rec.icon.setAttribute('name', s.state === 'error' ? 'x-circle' : 'check');
        c = true;
      }
      c = setText(rec.name, s.name) || c;
      c = setText(rec.state, STEP_STATE_LABEL[s.state]) || c;
      if (stepsList.children[i] !== rec.li) { stepsList.insertBefore(rec.li, stepsList.children[i] ?? null); c = true; }
    }
    for (const [k, rec] of stepEls) if (!keep.has(k)) { rec.li.remove(); stepEls.delete(k); c = true; }
    return c;
  };

  const clear = (): boolean => {
    stopTick();
    const wasVisible = !el.hidden;
    activeRootId = lastSrSig = lastThought = '';
    expanded = lastHasDetails = lastPreviewShown = lastThoughtStreaming = false;
    lastStartedMs = 0;
    let c = false;
    for (const n of [sr, label, meta, elapsed, previewText, taskStep]) c = setMentionText(n, '', opts) || c;
    for (const n of [el, meta, elapsed, taskSec.sec, thought, thoughtSec.sec, thoughtSec.note]) c = setHidden(n, true) || c;
    c = flushThought() || c;
    c = syncSteps([]) || c;
    c = syncToggleAndDetails() || c;
    c = setData(el, 'phase', '') || c;
    details.scrollTop = 0;
    return c || wasVisible;
  };

  const update: ThreadActivityBar['update'] = (rootId, model, nowMs) => {
    const fmt = model ? formatThreadActivity(model.activity) : null;
    if (!rootId || !model || !fmt) {
      const wasVisible = !el.hidden;
      return { changed: clear(), layoutChanged: wasVisible };
    }
    const vis = [el, meta, preview, details, toggle];
    const prevVis = vis.map((n) => n.hidden);
    if (activeRootId !== rootId) { activeRootId = rootId; expanded = false; lastSrSig = ''; details.scrollTop = 0; }

    let c = setHidden(el, false);
    c = setData(el, 'phase', fmt.phase) || c;
    c = setMentionText(label, fmt.label, agentLinkOpts) || c;
    c = setAttr(label, 'title', fmt.label) || c;
    if (lastSrSig !== fmt.label) { lastSrSig = fmt.label; c = setText(sr, fmt.label) || c; }
    c = setMentionText(meta, model.metaText, opts) || c;
    c = setHidden(meta, !model.metaText) || c;
    setAttr(meta, 'title', model.metaText);

    lastStartedMs = model.startedMs;
    c = syncElapsed(nowMs) || c;
    if (lastStartedMs > 0) ensureTick(); else stopTick();

    const pk = model.previewKind && model.previewText ? model.previewKind : null;
    lastPreviewShown = Boolean(pk);
    c = setData(preview, 'kind', pk ?? '') || c;
    c = setText(previewKind, pk ? PREVIEW_KIND_LABEL[pk] : '') || c;
    c = setMentionText(previewText, pk ? model.previewText : '', opts) || c;
    setAttr(previewText, 'title', pk ? model.previewText : '');

    const wasOpen = !details.hidden;
    const prevTop = wasOpen ? details.scrollTop : 0;
    const pinned = wasOpen && (details.scrollHeight - details.clientHeight - prevTop <= 16);
    const nextTask = model.taskForm ?? '';
    const taskChanged = setMentionText(taskStep, nextTask, opts);
    c = setHidden(taskSec.sec, !nextTask) || taskChanged || c;
    const thoughtChanged = model.thoughtText !== lastThought;
    lastThought = model.thoughtText;
    lastThoughtStreaming = Boolean(lastThought) && model.activity.phase === ACTIVITY_PHASE.thinking;
    c = setHidden(thought, !lastThought) || thoughtChanged || c;
    c = setHidden(thoughtSec.sec, !lastThought) || c;
    c = setHidden(thoughtSec.note, !(lastThought && model.thoughtTruncated)) || c;
    const stepsChanged = syncSteps(model.steps);
    c = stepsChanged || c;

    lastHasDetails = model.hasDetails;
    if (!lastHasDetails) expanded = false;
    c = syncToggleAndDetails() || c;

    const bodyChanged = thoughtChanged || stepsChanged || taskChanged;
    if (wasOpen && !details.hidden && bodyChanged) {
      if (pinned) details.scrollTop = details.scrollHeight;
      else if (details.scrollTop !== prevTop) details.scrollTop = prevTop;
    }
    const layoutChanged = vis.some((n, i) => n.hidden !== prevVis[i]) || (!details.hidden && bodyChanged);
    return { changed: c, layoutChanged };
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

export function applyEntryActivity(
  article: HTMLElement,
  activity: ThreadActivity | null | undefined,
  linkOpts?: AgentLinkOptions,
): boolean {
  const actions = article.querySelector<HTMLElement>('.swarm-entry-actions');
  const fmt = article.dataset['status'] === 'failed' ? null : formatThreadActivity(activity);
  const slot = fmt ? ensureStatusSlot(article, actions) : article.querySelector<HTMLElement>('.swarm-entry-status');
  if (fmt && !slot) return false;
  let c = false;
  if (slot) {
    c = setMentionText(slot, fmt?.text ?? '', { ...linkOpts, forceAgent: true }) || c;
    c = setAttr(slot, 'title', fmt?.label ?? '') || c;
    c = setAttr(slot, 'aria-label', fmt?.label ?? '') || c;
    c = setData(slot, 'phase', fmt?.phase ?? '') || c;
    c = setData(slot, 'agentCount', fmt ? String(fmt.count) : '') || c;
    c = setHidden(slot, !fmt) || c;
  }
  const flag = fmt ? 'true' : '';
  if (actions) c = setData(actions, 'hasActivity', flag) || c;
  return setData(article, 'hasActivity', flag) || c;
}

export function applyEntryQueue(
  article: HTMLElement,
  waiting: ThreadWaiting | null | undefined,
): boolean {
  const fmt = article.dataset['status'] === 'failed' || article.dataset['pending'] === 'true'
    ? null
    : formatThreadWaiting(waiting);
  let slot = article.querySelector<HTMLElement>(':scope > .swarm-entry-queue');
  if (!fmt) {
    if (!slot) return setData(article, 'hasQueue', '');
    slot.remove();
    setData(article, 'hasQueue', '');
    return true;
  }
  let c = false;
  if (!slot) {
    const doc = article.ownerDocument;
    slot = doc.createElement('div');
    slot.className = 'swarm-entry-queue';
    slot.dataset['part'] = 'message-queue';
    const pill = doc.createElement('imp-badge');
    pill.className = 'swarm-queue-pill';
    pill.dataset['part'] = 'agent-queue-pill';
    pill.dataset['variant'] = 'soft';
    pill.setAttribute('dot', '');
    pill.setAttribute('role', 'status');
    pill.setAttribute('aria-live', 'polite');
    pill.setAttribute('aria-atomic', 'true');
    const lbl = doc.createElement('span');
    lbl.className = 'swarm-queue-label';
    pill.appendChild(lbl);
    slot.appendChild(pill);
    article.appendChild(slot);
    c = true;
  }
  const pill = (slot.querySelector<HTMLElement>('[data-part="agent-queue-pill"]') ?? slot.firstElementChild) as HTMLElement;
  const lbl = (pill.firstElementChild as HTMLElement | null) ?? pill;
  const b = fmt.blockedKind;
  const tone = b === 'error' ? 'danger' : b || fmt.offline ? 'warn' : 'info';
  c = setAttr(pill, 'tone', tone) || c;
  c = setData(pill, 'tone', tone) || c;
  c = setData(pill, 'ahead', String(fmt.ahead)) || c;
  c = setData(pill, 'offline', fmt.offline ? 'true' : '') || c;
  c = setData(pill, 'blocked', b ?? '') || c;
  c = setAttr(pill, 'title', fmt.label) || c;
  c = setAttr(pill, 'aria-label', fmt.label) || c;
  c = setText(lbl, fmt.text) || c;
  return setData(article, 'hasQueue', 'true') || c;
}

export function applyRowActivityWhenConnected(
  el: HTMLElement,
  id: string,
  getMap: () => ReadonlyMap<string, ThreadActivity>,
  sig: AbortSignal,
  linkOpts?: AgentLinkOptions,
  getWaiting?: () => ReadonlyMap<string, ThreadWaiting>,
): void {
  const act = getMap().get(id);
  const wait = getWaiting?.().get(id);
  if (getWaiting) applyEntryQueue(el, act ? null : wait);
  if (!act) {
    if (el.dataset['hasActivity']) applyEntryActivity(el, null, linkOpts);
    return;
  }
  if (applyEntryActivity(el, act, linkOpts) || el.isConnected) return;
  queueMicrotask(() => {
    if (sig.aborted) return;
    if (el.isConnected) applyEntryActivity(el, getMap().get(id), linkOpts);
    else if (typeof requestAnimationFrame === 'function') {
      requestAnimationFrame(() => {
        if (!sig.aborted && el.isConnected) applyEntryActivity(el, getMap().get(id), linkOpts);
      });
    }
  });
}

export function syncMountedFeedActivity(
  container: ParentNode,
  prev: ReadonlyMap<string, ThreadActivity>,
  next: ReadonlyMap<string, ThreadActivity>,
  linkOpts?: AgentLinkOptions,
  prevWaiting?: ReadonlyMap<string, ThreadWaiting>,
  nextWaiting?: ReadonlyMap<string, ThreadWaiting>,
): boolean {
  const hasAct = prev.size > 0 || next.size > 0;
  const hasWait = Boolean((prevWaiting && prevWaiting.size > 0) || (nextWaiting && nextWaiting.size > 0));
  if (!hasAct && !hasWait) return false;
  let changed = false;
  const visited = new Set<string>();
  const syncId = (id: string): void => {
    if (visited.has(id)) return;
    visited.add(id);
    const article = container.querySelector<HTMLElement>(`article.swarm-entry[data-message-id="${escapeAttrValue(id)}"]`);
    if (!article) return;
    const act = next.get(id) ?? null;
    if (hasAct && (act !== null || prev.has(id)) && applyEntryActivity(article, act, linkOpts)) changed = true;
    if (hasWait && applyEntryQueue(article, act ? null : (nextWaiting?.get(id) ?? null))) changed = true;
  };
  for (const id of next.keys()) syncId(id);
  for (const id of prev.keys()) syncId(id);
  if (nextWaiting) for (const id of nextWaiting.keys()) syncId(id);
  if (prevWaiting) for (const id of prevWaiting.keys()) syncId(id);
  return changed;
}

export interface FeedBottomHost {
  readonly pinned: { peek(): boolean };
  readonly scrollerElement: HTMLElement | null;
  jumpToLatest(): void;
}

/** Runs a feed-row or sibling-bar mutation, keeping pinned feeds flush at bottom and rebasing KB anchors. */
export function preserveFeedBottom(
  feed: FeedBottomHost,
  mutate: () => boolean,
  opts?: { readonly visible?: boolean; readonly rebase?: boolean; readonly bottomPx?: number },
): boolean {
  const sc = feed.scrollerElement;
  const bp = opts?.bottomPx ?? BOTTOM_THRESHOLD_PX;
  const rebase = Boolean(opts?.rebase);
  const canAct = opts?.visible !== false && Boolean(sc && !isInInactivePane(sc));
  const blocked = canAct && (isScrollGestureActive(sc) || hasUserScrollUp(sc, bp));
  const wasPinned = canAct && !blocked && feed.pinned.peek();
  let prevCh = 0;
  let wasAtBot = wasPinned;
  if (canAct && rebase && !wasPinned) {
    syncKeyboardScroll(sc);
    prevCh = sc!.clientHeight;
    wasAtBot = !blocked && prevCh > 0 && sc!.scrollHeight - prevCh - sc!.scrollTop <= bp;
  }
  const changed = mutate();
  if (!changed || !canAct || (!wasAtBot && !rebase)) return changed;
  const nextCh = sc!.clientHeight;
  if (nextCh <= 0) return changed;
  if (wasAtBot) {
    const dist = sc!.scrollHeight - nextCh - sc!.scrollTop;
    if (!feed.pinned.peek() || (dist > 0.5 && (dist > bp || !hasUserScrollUp(sc, bp, true)))) feed.jumpToLatest();
  }
  if (rebase && (wasPinned || nextCh !== prevCh)) rebaseKeyboardScroll(sc);
  return true;
}
