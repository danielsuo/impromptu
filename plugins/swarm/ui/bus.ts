// Shared Store queries, edge/outbox bindings, URL navigation & offline-safe message send (WORKBENCH.md §§5.1-5.4).

import { mintClientOpId } from '@imp/core/dispatch.js';
import type { JsonObject, QueryResult, UiState as MountUiState } from '@imp/core/mount.js';
import { type ReadonlySignal, type Signal, signal } from '@imp/core/reactive.js';
import type { EdgeRecord, JsonValue, NodeRecord, OutboxEntry, UiState as FullUiState } from '@imp/core/state.js';
import type { WidgetContext } from '@imp/core/widgets.js';
import {
  type GraphMessage,
  type KnowledgeDoc,
  type MessageAttachment,
  type SendMessageInput,
  type StreamRow,
  buildSendMessageOps,
  extractAuxRefs,
  resolveAuxRef,
} from './graph.js';

export type AnyUiState = MountUiState | FullUiState;

export interface SwarmRoutePatch {
  readonly view?: string | null;
  readonly thread?: string | null;
  readonly q?: string | null;
  readonly status?: string | null;
  readonly focus?: string | null;
  readonly tab?: string | null;
}

export interface SwarmRouteSnapshot {
  readonly view: string;
  readonly thread: string;
  readonly q: string;
  readonly status: string;
  readonly focus: string;
  readonly tab: string;
}

export interface PendingSendRecord {
  readonly input: SendMessageInput;
  entry: OutboxEntry;
}

export interface RestoredDraftPayload {
  readonly key: string;
  readonly text: string;
  readonly replyTo: string | null;
  readonly messageId: string;
  readonly clientOpId: string;
  readonly attachments: readonly {
    readonly blobId: string;
    readonly name: string;
    readonly mime: string;
    readonly size: number;
  }[];
}

export type RestoreDraftHandler = (draft: RestoredDraftPayload) => boolean | void | Promise<boolean | void>;

export interface SwarmSharedBus {
  readonly route: Signal<SwarmRouteSnapshot>;
  readonly pendingSends: Signal<readonly PendingSendRecord[]>;
  readonly restoreFocusTo: Signal<string | null>;
  readonly threadOpenIntent: Signal<'reply' | 'inspect' | null>;
  readonly mentionDraft: Signal<{ readonly text: string; readonly seq: number } | null>;
  readonly readOverride: Signal<number | null>;
  readonly sendCache: Map<string, SendMessageInput>;
  readonly dismissedOpIds: Set<string>;
  syncFromLocation(win: Window): void;
}

const ROUTE_DEFAULTS: SwarmRouteSnapshot = Object.freeze({
  view: 'chat', thread: '', q: '', status: 'all', focus: '', tab: 'models',
});
export const DIRECT_EDGE_SCAN_LIMIT = 512;

const docBuses = new WeakMap<Document, { bus: SwarmSharedBus; refs: number; ac: AbortController }>();

function readLocationRoute(win: Window | null): SwarmRouteSnapshot {
  if (!win) return ROUTE_DEFAULTS;
  try {
    const sp = new URLSearchParams(win.location.search);
    return {
      view: sp.get('view') || 'chat',
      thread: sp.get('thread') ?? '',
      q: sp.get('q') ?? '',
      status: sp.get('status') || 'all',
      focus: sp.get('focus') ?? '',
      tab: sp.get('tab') || 'models',
    };
  } catch {
    return ROUTE_DEFAULTS;
  }
}

export function acquireSwarmBus(doc: Document, sig: AbortSignal): SwarmSharedBus {
  let slot = docBuses.get(doc);
  if (!slot) {
    const win = doc.defaultView;
    const ac = new AbortController();
    const route = signal<SwarmRouteSnapshot>(readLocationRoute(win));
    const bus: SwarmSharedBus = {
      route,
      pendingSends: signal<readonly PendingSendRecord[]>([]),
      restoreFocusTo: signal<string | null>(null),
      threadOpenIntent: signal<'reply' | 'inspect' | null>(null),
      mentionDraft: signal<{ readonly text: string; readonly seq: number } | null>(null),
      readOverride: signal<number | null>(null),
      sendCache: new Map<string, SendMessageInput>(),
      dismissedOpIds: new Set<string>(),
      syncFromLocation(w) {
        const next = readLocationRoute(w);
        const cur = route.peek();
        if (cur.view !== next.view || cur.thread !== next.thread || cur.q !== next.q
            || cur.status !== next.status || cur.focus !== next.focus || cur.tab !== next.tab) {
          route.value = next;
        }
      },
    };
    if (win) {
      win.addEventListener('popstate', () => bus.syncFromLocation(win), { signal: ac.signal });
    }
    slot = { bus, refs: 0, ac };
    docBuses.set(doc, slot);
  }
  slot.refs++;
  if (sig.aborted) {
    releaseBus(doc);
  } else {
    sig.addEventListener('abort', () => releaseBus(doc), { once: true });
  }
  return slot.bus;
}

function releaseBus(doc: Document): void {
  const slot = docBuses.get(doc);
  if (!slot) return;
  if (--slot.refs <= 0) {
    slot.ac.abort();
    docBuses.delete(doc);
  }
}

/** Bridges `WidgetContext.params` (`SubscribableSignal`) into a tracked `@imp/core/reactive` signal. */
export function observeParams(ctx: WidgetContext): ReadonlySignal<JsonObject> {
  const sig = signal<JsonObject>(ctx.params.value);
  const unsub = ctx.params.subscribe((next) => { sig.value = next; });
  ctx.signal.addEventListener('abort', unsub, { once: true });
  return sig;
}

/** Reads a route parameter with strict precedence: explicit `ctx.params[key]` (when provided) > live URL/bus route > fallback. */
export function readRouteParam(
  params: JsonObject,
  route: SwarmRouteSnapshot,
  key: keyof SwarmRouteSnapshot,
  fallback = '',
): string {
  const pv = params[key];
  if (typeof pv === 'string') return pv;
  return route[key] ?? fallback;
}

/**
 * Navigates within the workbench via shared route signal and `workbench.navigate`.
 * To avoid double-pushing history when hosted by `W2`, falls back to local `win.history`
 * only when `notifyHost === false` or `workbench.navigate` is unregistered (`E_NOT_FOUND`).
 */
export function navigateSwarm(
  doc: Document,
  bus: SwarmSharedBus,
  ctx: Pick<WidgetContext, 'dispatch' | 'state'>,
  patch: SwarmRoutePatch,
  opts: { readonly replace?: boolean; readonly notifyHost?: boolean } = {},
): SwarmRouteSnapshot {
  const win = doc.defaultView;
  const cur = bus.route.peek();
  const next: SwarmRouteSnapshot = {
    view: patch.view === undefined ? cur.view : (patch.view || 'chat'),
    thread: patch.thread === undefined ? cur.thread : (patch.thread ?? ''),
    q: patch.q === undefined ? cur.q : (patch.q ?? ''),
    status: patch.status === undefined ? cur.status : (patch.status || 'all'),
    focus: patch.focus === undefined ? cur.focus : (patch.focus ?? ''),
    tab: patch.tab === undefined ? cur.tab : (patch.tab || 'models'),
  };
  const applyLocalHistory = (): void => {
    if (!win) return;
    try {
      const url = new URL(win.location.href);
      if (url.searchParams.getAll('layout').includes('mvp')) {
        const rest = url.searchParams.getAll('layout').filter((v) => v !== 'mvp');
        url.searchParams.delete('layout');
        for (const v of rest) url.searchParams.append('layout', v);
      }
      const pairs: readonly [keyof SwarmRouteSnapshot, string][] = [
        ['view', ROUTE_DEFAULTS.view], ['thread', ''], ['q', ''],
        ['status', ROUTE_DEFAULTS.status], ['focus', ''], ['tab', ROUTE_DEFAULTS.tab],
      ];
      for (const [k, def] of pairs) {
        const v = next[k];
        const explicitView = k === 'view' && patch.view !== undefined;
        if (!v || (v === def && !explicitView)) url.searchParams.delete(k);
        else url.searchParams.set(k, v);
      }
      const nextHref = `${url.pathname}${url.search}${url.hash}`;
      const curHref = `${win.location.pathname}${win.location.search}${win.location.hash}`;
      if (nextHref !== curHref) {
        if (opts.replace) win.history.replaceState(win.history.state, '', nextHref);
        else win.history.pushState({ swarmRoute: next }, '', nextHref);
      }
    } catch { /* opaque/non-history environment */ }
  };

  bus.route.value = next;
  if (opts.notifyHost !== false) {
    const args: Record<string, unknown> = {};
    for (const k of ['view', 'thread', 'q', 'status', 'focus', 'tab'] as const) {
      if (patch[k] !== undefined) args[k] = next[k];
    }
    if (opts.replace) args['replace'] = true;
    void Promise.resolve()
      .then(() => ctx.dispatch('workbench.navigate', args))
      .then((res) => {
        if (!res || (!res.ok && res.code === 'E_NOT_FOUND')) applyLocalHistory();
      })
      .catch(() => applyLocalHistory());
  } else {
    applyLocalHistory();
  }
  if (win) {
    doc.dispatchEvent(new CustomEvent('imp-navigate', { bubbles: true, detail: next }));
  }
  return next;
}

export function hasFullEdges(s: AnyUiState): s is FullUiState {
  return typeof (s as Partial<FullUiState>).edges === 'function';
}

export function hasFullOutbox(s: AnyUiState): s is FullUiState {
  return Boolean((s as Partial<FullUiState>).outbox);
}

export function hasDismissOp(s: AnyUiState): s is FullUiState {
  return typeof (s as Partial<FullUiState>).dismissOp === 'function';
}

/** True only for unguarded `StateController` instances (lifecycle `dispose` is never forwarded by `guardState`). */
export function isUnguardedState(s: AnyUiState): s is FullUiState {
  return typeof (s as { readonly dispose?: unknown }).dispose === 'function';
}

const EMPTY_NODES: QueryResult<NodeRecord> = Object.freeze({
  items: Object.freeze([]), completeness: 'complete', totalKnown: 0, totalExact: 0,
  hasMore: false, asOfSeq: 0, nextCursor: null, loadMore: async () => undefined,
});

interface SharedNodeQuerySlot {
  readonly query: ReadonlySignal<QueryResult<NodeRecord>>;
  readonly ac: AbortController;
  refs: number;
}

const sharedNodeQueries = new WeakMap<object, Map<string, SharedNodeQuerySlot>>();

function canonicalNodeQueryKey(tags?: readonly string[], anyTags?: readonly string[]): string {
  const t = tags?.length ? [...new Set(tags)].sort().join('\x1f') : '';
  const a = anyTags?.length ? [...new Set(anyTags)].sort().join('\x1f') : '';
  return `${t}\0${a}`;
}

/**
 * Subscribes to Store nodes, deduplicating identical live queries across co-mounted swarm surfaces
 * (`swarm.feed`, `swarm.thread`, `swarm.agents_pet`, `swarm.agents`, `swarm.omnibox.mentions`)
 * while enforcing each caller's capability guard and tearing down cleanly when the last consumer aborts.
 */
export function queryNodes(
  state: AnyUiState,
  tags: readonly string[] | undefined,
  sig: AbortSignal,
  anyTags?: readonly string[],
): ReadonlySignal<QueryResult<NodeRecord>> {
  if (typeof state.query !== 'function') return { value: EMPTY_NODES, peek: () => EMPTY_NODES };
  const spec = {
    kind: 'nodes' as const,
    ...(tags?.length ? { tags } : {}),
    ...(anyTags?.length ? { anyTags } : {}),
  };
  if (sig.aborted) {
    return state.query(spec, { signal: sig }) as unknown as ReadonlySignal<QueryResult<NodeRecord>>;
  }
  const ownerKey: object = (state.sync as unknown as object | undefined) ?? (state as unknown as object);
  const specKey = canonicalNodeQueryKey(tags, anyTags);
  let bucket = sharedNodeQueries.get(ownerKey);
  let slot = bucket?.get(specKey);
  if (slot) {
    // Enforce caller's `guardState` capability check without registering a second live network query.
    const probe = new AbortController();
    probe.abort();
    state.query(spec, { signal: probe.signal });
  } else {
    const ac = new AbortController();
    const query = state.query(spec, { signal: ac.signal }) as unknown as ReadonlySignal<QueryResult<NodeRecord>>;
    if (!bucket) {
      bucket = new Map();
      sharedNodeQueries.set(ownerKey, bucket);
    }
    slot = { query, ac, refs: 0 };
    bucket.set(specKey, slot);
  }
  const active = slot;
  const activeBucket = bucket!;
  active.refs += 1;
  let released = false;
  sig.addEventListener('abort', () => {
    if (released) return;
    released = true;
    active.refs -= 1;
    if (active.refs <= 0) {
      if (activeBucket.get(specKey) === active) activeBucket.delete(specKey);
      active.ac.abort();
    }
  }, { once: true });
  return active.query;
}

function sameStringList(a: readonly string[], b: readonly string[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

function sameAttachments(a: readonly MessageAttachment[], b: readonly MessageAttachment[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    const x = a[i]!;
    const y = b[i]!;
    if (x.blobId !== y.blobId || x.name !== y.name || x.mime !== y.mime
        || x.size !== y.size || x.width !== y.width || x.height !== y.height || x.url !== y.url) {
      return false;
    }
  }
  return true;
}

const HEX64_CITE_RE = /^[0-9a-f]{64}$/i;

function sameResolvedKnowledge(
  msg: GraphMessage,
  prevKn: ReadonlyMap<string, KnowledgeDoc>,
  nextKn: ReadonlyMap<string, KnowledgeDoc>,
): boolean {
  if (prevKn === nextKn || (prevKn.size === 0 && nextKn.size === 0)) return true;
  const check = (scheme: 'aux' | 'artifact', id: string): boolean => {
    const p = resolveAuxRef(scheme, id, prevKn);
    const n = resolveAuxRef(scheme, id, nextKn);
    return p.resolved === n.resolved && p.title === n.title && p.kind === n.kind
      && p.format === n.format && p.doc?.version === n.doc?.version
      && p.doc?.updatedAt === n.doc?.updatedAt && p.doc?.summary === n.doc?.summary
      && p.doc?.body === n.doc?.body && p.doc?.blobId === n.doc?.blobId
      && p.doc?.mime === n.doc?.mime;
  };
  for (const cid of msg.cites) {
    if (!check(HEX64_CITE_RE.test(cid) ? 'artifact' : 'aux', cid)) return false;
  }
  if (msg.body.includes('aux://') || msg.body.includes('artifact://')) {
    for (const ref of extractAuxRefs(msg.body)) {
      if (!check(ref.scheme, ref.id)) return false;
    }
  }
  return true;
}

function sameGraphMessage(
  a: GraphMessage,
  b: GraphMessage,
  prevKn: ReadonlyMap<string, KnowledgeDoc>,
  nextKn: ReadonlyMap<string, KnowledgeDoc>,
): boolean {
  if (a === b) return sameResolvedKnowledge(a, prevKn, nextKn);
  return a.id === b.id
    && a.shortId === b.shortId
    && a.seq === b.seq
    && a.author === b.author
    && a.authorKind === b.authorKind
    && a.avatar === b.avatar
    && a.body === b.body
    && a.createdAt === b.createdAt
    && a.updatedAt === b.updatedAt
    && a.version === b.version
    && a.replyTo === b.replyTo
    && a.rootId === b.rootId
    && a.replyCount === b.replyCount
    && a.lastReplyAt === b.lastReplyAt
    && a.status === b.status
    && a.pending === b.pending
    && a.pendingStatus === b.pendingStatus
    && a.clientOpId === b.clientOpId
    && a.errorMessage === b.errorMessage
    && a.tainted === b.tainted
    && a.isAudit === b.isAudit
    && sameStringList(a.tags, b.tags)
    && sameStringList(a.mentions, b.mentions)
    && sameStringList(a.about, b.about)
    && sameStringList(a.cites, b.cites)
    && sameStringList(a.replyAuthors, b.replyAuthors)
    && sameAttachments(a.attachments, b.attachments)
    && sameResolvedKnowledge(b, prevKn, nextKn);
}

function sameStreamRow(
  a: StreamRow,
  b: StreamRow,
  prevKn: ReadonlyMap<string, KnowledgeDoc>,
  nextKn: ReadonlyMap<string, KnowledgeDoc>,
): boolean {
  if (a.kind !== b.kind || a.key !== b.key) return false;
  switch (a.kind) {
    case 'message': {
      const bm = b as Extract<StreamRow, { readonly kind: 'message' }>;
      return a.compact === bm.compact
        && Boolean(a.isRoot) === Boolean(bm.isRoot)
        && sameGraphMessage(a.message, bm.message, prevKn, nextKn);
    }
    case 'audit':
      return sameGraphMessage(a.message, (b as Extract<StreamRow, { readonly kind: 'audit' }>).message, prevKn, nextKn);
    case 'audit-cluster': {
      const bc = b as Extract<StreamRow, { readonly kind: 'audit-cluster' }>;
      return a.expanded === bc.expanded
        && a.messages.length === bc.messages.length
        && a.messages.every((m, i) => sameGraphMessage(m, bc.messages[i]!, prevKn, nextKn));
    }
    case 'replies-divider':
      return a.count === (b as Extract<StreamRow, { readonly kind: 'replies-divider' }>).count;
  }
}

export interface StreamRowStabilizer {
  stabilize(rows: readonly StreamRow[], knowledge: ReadonlyMap<string, KnowledgeDoc>): readonly StreamRow[];
  reset(): void;
}

/**
 * Preserves referential identity of unchanged `StreamRow` entries (and of the full row slice when no
 * row changed) so `<imp-feed>` skips `replaceChildren()` on identical mounted messages across SSE
 * `hello`/`resync`/reconnect, knowledge-query settle, thread open/close, and view switches.
 */
export function createStreamRowStabilizer(): StreamRowStabilizer {
  let byKey = new Map<string, StreamRow>();
  let prevRows: readonly StreamRow[] | null = null;
  let prevKn: ReadonlyMap<string, KnowledgeDoc> = new Map();
  return {
    stabilize(rows, knowledge) {
      const nextMap = new Map<string, StreamRow>();
      const prev = prevRows;
      let listSame = prev !== null && prev.length === rows.length;
      const out = new Array<StreamRow>(rows.length);
      for (let i = 0; i < rows.length; i++) {
        const candidate = rows[i]!;
        const cached = byKey.get(candidate.key);
        const chosen = cached && sameStreamRow(cached, candidate, prevKn, knowledge) ? cached : candidate;
        out[i] = chosen;
        nextMap.set(chosen.key, chosen);
        if (listSame && prev![i] !== chosen) listSame = false;
      }
      byKey = nextMap;
      prevKn = knowledge;
      if (listSame && prev !== null) return prev;
      prevRows = out;
      return out;
    },
    reset() {
      byKey.clear();
      prevRows = null;
      prevKn = new Map();
    },
  };
}

/**
 * Collects typed edges for projected nodes without breaking O(N) performance on 50k+ node streams.
 * Never issues `queryTable({ table: 'edges' })` (which Store rejects via `validate_noncore_table`);
 * reads `state.edges(...)` when exposed, else optional standalone `getFallbackEdges()`.
 */
export function collectGraphEdges(
  state: AnyUiState,
  messageNodes: readonly NodeRecord[],
  actorNodes: readonly NodeRecord[],
  focusThreadId?: string,
  getFallbackEdges?: () => readonly EdgeRecord[],
): readonly EdgeRecord[] {
  const out: EdgeRecord[] = [];
  const seen = new Set<string>();
  const pushAll = (list: readonly EdgeRecord[]): void => {
    for (const e of list) {
      const k = `${e.src}\0${e.kind}\0${e.dst}`;
      if (!seen.has(k)) { seen.add(k); out.push(e); }
    }
  };
  if (getFallbackEdges) pushAll(getFallbackEdges());
  if (!hasFullEdges(state)) return out;
  if (messageNodes.length <= DIRECT_EDGE_SCAN_LIMIT) {
    for (const n of messageNodes) pushAll(state.edges(n.id, 'out').value);
  } else if (focusThreadId) {
    pushAll(state.edges(focusThreadId, 'in').value);
    pushAll(state.edges(focusThreadId, 'out').value);
  }
  if (actorNodes.length <= DIRECT_EDGE_SCAN_LIMIT) {
    for (const a of actorNodes) pushAll(state.edges(a.id, 'out', 'working_on').value);
  }
  return out;
}

/** Merges full `state.outbox` (when exposed) with bus-tracked optimistic sends (`createWidgetRegistry`-safe). */
export function collectOutboxEntries(state: AnyUiState, bus: SwarmSharedBus): readonly OutboxEntry[] {
  const local = bus.pendingSends.value;
  const dismissed = bus.dismissedOpIds;
  if (!hasFullOutbox(state)) {
    return dismissed.size === 0
      ? local.map((p) => p.entry)
      : local.filter((p) => !dismissed.has(p.entry.clientOpId)).map((p) => p.entry);
  }
  const rawFull = state.outbox.value;
  const full = dismissed.size === 0 ? rawFull : rawFull.filter((e) => !dismissed.has(e.clientOpId));
  if (local.length === 0) return full;
  const ids = new Set(full.map((e) => e.clientOpId));
  const merged = [...full];
  for (const p of local) {
    const id = p.entry.clientOpId;
    if (!ids.has(id) && !dismissed.has(id)) merged.push(p.entry);
  }
  return merged;
}

const OFFLINE_QUEUED = Symbol('swarm.offline.queued');
const POLICY_ERROR_CODES: ReadonlySet<string> = new Set([
  'E_CAPABILITY_DENIED',
  'E_TAINT_BLOCKED',
  'E_PROTO_KEY',
  'E_PRECONDITION_FAILED',
  'E_INVALID_ARGS',
]);

function isPolicyDenial(err: unknown): boolean {
  if (!err || typeof err !== 'object') return false;
  const code = (err as { readonly code?: unknown }).code;
  if (typeof code === 'string' && POLICY_ERROR_CODES.has(code)) return true;
  const msg = (err as { readonly message?: unknown }).message;
  return typeof msg === 'string' && [...POLICY_ERROR_CODES].some((c) => msg.includes(c));
}

function dismissOutboxOp(state: AnyUiState, bus: SwarmSharedBus, clientOpId: string): void {
  if (!clientOpId) return;
  bus.dismissedOpIds.add(clientOpId);
  if (bus.dismissedOpIds.size > 256) {
    const oldest = bus.dismissedOpIds.values().next().value;
    if (oldest !== undefined) bus.dismissedOpIds.delete(oldest);
  }
  if (hasDismissOp(state)) {
    try { state.dismissOp(clientOpId); } catch { /* ignore */ }
  }
  bus.pendingSends.value = bus.pendingSends.peek().filter((p) => p.entry.clientOpId !== clientOpId);
}

/**
 * Enqueues an optimistic two-way message send with zero-duplicate reconciliation.
 * - Returns the `'queued'` placeholder immediately when offline (after yielding so capability/taint
 *   rejections from `guardState` still reject) while settling `bus.pendingSends` on reconnect.
 * - Relies on `createState`'s sequential FIFO slot drain (only setting `dependsOn` when replying to a
 *   still-unacked optimistic parent message) so a failed message or retry never head-of-line deadlocks.
 */
export async function enqueueSwarmMessage(
  state: AnyUiState,
  bus: SwarmSharedBus,
  raw: {
    readonly text: string;
    readonly replyTo?: string | null;
    readonly author?: string;
    readonly clientOpId?: string;
    readonly id?: string;
    readonly createdAt?: number;
    readonly attachments?: SendMessageInput['attachments'];
    readonly about?: readonly string[];
    readonly tags?: readonly string[];
    readonly knownRoles?: ReadonlySet<string>;
  },
): Promise<OutboxEntry> {
  const createdAt = raw.createdAt ?? Date.now();
  const clientOpId = raw.clientOpId?.trim() || mintClientOpId(createdAt);
  const id = raw.id?.trim() || `msg-${clientOpId}`;
  const input: SendMessageInput = {
    id,
    clientOpId,
    text: raw.text,
    createdAt,
    ...(raw.author ? { author: raw.author } : {}),
    ...(raw.replyTo ? { replyTo: raw.replyTo } : {}),
    ...(raw.attachments?.length ? { attachments: raw.attachments } : {}),
    ...(raw.about?.length ? { about: raw.about } : {}),
    ...(raw.tags?.length ? { tags: raw.tags } : {}),
    ...(raw.knownRoles ? { knownRoles: raw.knownRoles } : {}),
  };
  const ops = buildSendMessageOps(input);
  bus.sendCache.set(clientOpId, input);
  if (bus.sendCache.size > 128) {
    const oldest = bus.sendCache.keys().next().value;
    if (oldest !== undefined) bus.sendCache.delete(oldest);
  }

  // Only depend on a still-unacked optimistic parent `replyTo` so independent sends & retries never deadlock.
  const parentOpId = input.replyTo
    ? bus.pendingSends.peek().find(
        (p) => p.input.id === input.replyTo
          && p.entry.clientOpId !== clientOpId
          && (p.entry.status === 'queued' || p.entry.status === 'inflight'),
      )?.entry.clientOpId
    : undefined;
  const activeDep = parentOpId ? [parentOpId] : [];

  const placeholder: OutboxEntry = {
    clientOpId,
    storeId: state.sync?.peek().storeId ?? 'default',
    door: 'two-way',
    dependsOn: activeDep,
    preconditions: [],
    ops,
    baseSnapshot: {},
    status: 'queued',
    attempts: 0,
    createdAt,
  };
  const rec: PendingSendRecord = { input, entry: placeholder };
  bus.pendingSends.value = [...bus.pendingSends.peek().filter((p) => p.entry.clientOpId !== clientOpId), rec];

  const isOffline = state.sync !== undefined && state.sync.peek().phase !== 'live';

  const settledPromise: Promise<OutboxEntry> = Promise.resolve().then(() =>
    (state as FullUiState).mutate({
      clientOpId,
      door: 'two-way',
      ...(activeDep.length ? { dependsOn: activeDep } : {}),
      ops,
    }),
  ).then(
    (settled) => {
      if (bus.dismissedOpIds.has(clientOpId)) {
        return settled && typeof settled === 'object' && 'status' in settled
          ? settled
          : { ...placeholder, status: 'acked' as const };
      }
      const entry: OutboxEntry = settled && typeof settled === 'object' && 'status' in settled
        ? settled
        : { ...placeholder, status: 'acked' as const };
      rec.entry = entry;
      bus.pendingSends.value = entry.status === 'acked'
        ? bus.pendingSends.peek().filter((p) => p.entry.clientOpId !== clientOpId)
        : bus.pendingSends.peek().map((p) => (p.entry.clientOpId === clientOpId ? { input, entry } : p));
      return entry;
    },
    (err: unknown) => {
      if (isPolicyDenial(err)) {
        bus.sendCache.delete(clientOpId);
        bus.pendingSends.value = bus.pendingSends.peek().filter((p) => p.entry.clientOpId !== clientOpId);
        throw err;
      }
      const failed: OutboxEntry = {
        ...placeholder,
        status: 'failed',
        attempts: 1,
        error: { kind: 'backend', message: err instanceof Error ? err.message : String(err) },
      };
      rec.entry = failed;
      if (!bus.dismissedOpIds.has(clientOpId)) {
        bus.pendingSends.value = bus.pendingSends.peek().map(
          (p) => (p.entry.clientOpId === clientOpId ? { input, entry: failed } : p),
        );
      }
      return failed;
    },
  );

  if (isOffline) {
    // Allow immediate capability/taint rejections to surface while returning `'queued'` without blocking on reconnect.
    const yieldGate = Promise.resolve()
      .then(() => Promise.resolve())
      .then(() => Promise.resolve(OFFLINE_QUEUED));
    const raced = await Promise.race([settledPromise, yieldGate]);
    if (raced === OFFLINE_QUEUED) {
      void settledPromise.catch(() => undefined);
      return rec.entry;
    }
    return raced;
  }

  return settledPromise;
}

export async function retrySwarmSend(
  state: AnyUiState,
  bus: SwarmSharedBus,
  clientOpId: string,
  fallbackMsg?: GraphMessage,
): Promise<OutboxEntry | null> {
  const prev = bus.sendCache.get(clientOpId);
  if (!prev && !fallbackMsg) return null;
  dismissOutboxOp(state, bus, clientOpId);
  const freshOpId = mintClientOpId();
  if (prev) {
    return enqueueSwarmMessage(state, bus, {
      ...prev,
      clientOpId: freshOpId,
      createdAt: prev.createdAt,
    });
  }
  const m = fallbackMsg!;
  return enqueueSwarmMessage(state, bus, {
    id: m.id,
    clientOpId: freshOpId,
    text: m.body,
    author: m.author,
    createdAt: m.createdAt,
    replyTo: m.replyTo,
    attachments: m.attachments,
    about: m.about,
  });
}

/**
 * Restores a failed message back into the omnibox draft slot without writing into dead
 * `widget:<kind>:workbench.drafts` keys under `createWidgetRegistry`. Keeps the failed row intact
 * and returns `restored: false` if neither a host draft handler nor unguarded `state` accepted it.
 */
export async function restoreFailedDraft(
  state: AnyUiState,
  bus: SwarmSharedBus,
  msg: GraphMessage,
  opts: {
    readonly dispatch?: WidgetContext['dispatch'];
    readonly onRestoreDraft?: RestoreDraftHandler;
  } = {},
): Promise<{ readonly restored: boolean; readonly text: string }> {
  const key = msg.replyTo ? `thread:${msg.replyTo}` : 'omni';
  const prev = msg.clientOpId ? bus.sendCache.get(msg.clientOpId) : undefined;
  const text = prev?.text ?? msg.body;
  const attachments = msg.attachments.map((a) => ({
    blobId: a.blobId,
    name: a.name,
    mime: a.mime,
    size: a.size ?? 0,
  }));
  const payload: RestoredDraftPayload = {
    key,
    text,
    replyTo: msg.replyTo,
    messageId: msg.id,
    clientOpId: msg.clientOpId ?? '',
    attachments,
  };

  let accepted = false;
  if (opts.onRestoreDraft) {
    try {
      const res = await opts.onRestoreDraft(payload);
      accepted = res !== false;
    } catch {
      accepted = false;
    }
  }
  if (!accepted && opts.dispatch) {
    try {
      const res = await opts.dispatch('workbench.draft.restore', {
        key,
        text,
        ...(msg.replyTo ? { replyTo: msg.replyTo } : {}),
        messageId: msg.id,
        ...(msg.clientOpId ? { clientOpId: msg.clientOpId } : {}),
        ...(attachments.length > 0 ? { attachments } : {}),
      });
      accepted = Boolean(res?.ok);
    } catch {
      accepted = false;
    }
  }
  if (!accepted && isUnguardedState(state)) {
    try {
      const drafts = state.local<Record<string, JsonValue>>('persisted', 'workbench.drafts', {});
      const cur = drafts.peek();
      const slot = cur[key];
      const slotRec = slot && typeof slot === 'object' && !Array.isArray(slot)
        ? (slot as Readonly<Record<string, JsonValue>>)
        : null;
      const existing = typeof slotRec?.['text'] === 'string' ? slotRec['text'] : '';
      const merged = existing.trim() ? `${existing}\n${text}` : text;
      drafts.value = {
        ...cur,
        [key]: {
          text: merged,
          attachments,
          selectionStart: merged.length,
          selectionEnd: merged.length,
          updatedMs: Date.now(),
        },
      };
      accepted = true;
    } catch {
      accepted = false;
    }
  }

  if (accepted && msg.clientOpId) {
    dismissOutboxOp(state, bus, msg.clientOpId);
  }
  return { restored: accepted, text };
}
