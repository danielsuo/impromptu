// Shared Store queries, edge/outbox bindings, URL navigation & offline-safe message send (WORKBENCH.md).

import { shouldSuppressAutoFocus } from '@imp/components/omnibox_helpers.js';
import { MAX_SOURCE_VIEW_LEN, parseOptionalSourceView } from '@imp/components/omnibox_search.js';
import { type CommandContext, type CommandSpec, type JsonSchema, mintClientOpId } from '@imp/core/dispatch.js';
import type { ImpClient } from '@imp/core/host/client.js';
import type { JsonObject, QueryResult, TableQuerySpec, UiState as MountUiState } from '@imp/core/mount.js';
import { type ReadonlySignal, type Signal, batch, computed, effect, signal, untrack } from '@imp/core/reactive.js';
import type {
  EdgeRecord,
  InboundSyncEvent,
  JsonValue,
  NodeRecord,
  OutboxEntry,
  TableRowRecord,
  UiState as FullUiState,
} from '@imp/core/state.js';
import type { WidgetContext } from '@imp/core/widgets.js';
import {
  type ActivityPreviewStore,
  recordLiveOptimisticSend,
  registerLiveWakeBridge,
  wakeNodeHasHumanWakes,
} from './activity_preview.js';
import {
  type GraphMessage,
  type KnowledgeDoc,
  type MessageAttachment,
  type SendMessageInput,
  type StreamRow,
  buildSendMessageOps,
  extractAuxRefs,
  formatHumanPrincipal,
  resolveAuxRef,
} from './graph.js';
import { createDocDisabledPlugins, swarmJson } from './channel_mute.js';
import {
  canRecordOptimisticWake,
  dismissLegacyReplyOutboxOp,
  extractRetryMessageExtras,
  resolveMessageOutboxDeps,
  submitSwarmMessageTx,
  tryDismissSwarmOutboxOp,
} from './outbox.js';

export type AnyUiState = MountUiState | FullUiState;

export interface SwarmRoutePatch {
  readonly view?: string | null;
  readonly channel?: string | null;
  readonly thread?: string | null;
  readonly q?: string | null;
  readonly filter?: string | null;
  readonly status?: string | null;
  readonly focus?: string | null;
  readonly agent?: string | null;
  readonly human?: string | null;
  readonly tab?: string | null;
}

export interface SwarmRouteSnapshot {
  readonly view: string;
  readonly channel: string;
  readonly thread: string;
  readonly q: string;
  readonly filter: string;
  readonly status: string;
  readonly focus: string;
  readonly agent: string;
  readonly human: string;
  readonly tab: string;
}

export interface PendingSendRecord {
  readonly input: SendMessageInput;
  entry: OutboxEntry;
  /** True once observed inside `state.outbox`, preventing resurrection after synchronous retirement. */
  seenInOutbox?: boolean;
  /** Last entry snapshot observed in `state.outbox`, used for gap-free sync ack bridging. */
  lastOutboxEntry?: OutboxEntry;
  /** True for `enqueueSwarmMessage`-owned records that bridge synchronous ack retirement before SSE. */
  retainAck?: boolean;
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

export interface SwarmChannelDeleteMark {
  readonly version: number;
  readonly updatedAt: number;
}

export interface SwarmChannelOverlay {
  readonly upserts: ReadonlyMap<string, NodeRecord>;
  readonly deletes: ReadonlyMap<string, SwarmChannelDeleteMark>;
}

const EMPTY_SWARM_CHANNEL_OVERLAY: SwarmChannelOverlay = Object.freeze({
  upserts: new Map<string, NodeRecord>(),
  deletes: new Map<string, SwarmChannelDeleteMark>(),
});

export interface SwarmNodeQueryOptions {
  readonly limit?: number;
  readonly orderBy?: { readonly field: 'updated_at' | 'id'; readonly dir: 'asc' | 'desc' };
  readonly omitBody?: readonly string[];
}

export interface SwarmSharedBus {
  readonly route: Signal<SwarmRouteSnapshot>;
  readonly activeChannel: Signal<string>;
  readonly channelOverlay: Signal<SwarmChannelOverlay>;
  readonly disabledPlugins: Signal<ReadonlySet<string>>;
  readonly pendingSends: Signal<readonly PendingSendRecord[]>;
  readonly ackedSends: Signal<readonly OutboxEntry[]>;
  readonly restoreFocusTo: Signal<string | null>;
  readonly threadOpenIntent: Signal<'reply' | 'inspect' | null>;
  readonly mentionDraft: Signal<{ readonly text: string; readonly seq: number } | null>;
  readonly readOverride: Signal<number | null>;
  readonly liveStreamActive: Signal<boolean>;
  readonly liveMessages: Signal<QueryResult<NodeRecord>>;
  readonly liveWakes: Signal<QueryResult<NodeRecord>>;
  readonly liveTasks: Signal<QueryResult<NodeRecord>>;
  readonly liveGoals: Signal<QueryResult<NodeRecord>>;
  readonly liveEdges: Signal<readonly EdgeRecord[]>;
  readonly liveResyncGen: Signal<number>;
  readonly liveStoreUid: Signal<string>;
  readonly liveStoreResetGen: Signal<number>;
  readonly localReady: Signal<boolean>;
  readonly sendCache: Map<string, SendMessageInput>;
  readonly dismissedOpIds: Set<string>;
  syncFromLocation(win: Window): void;
}

const ROUTE_DEFAULTS: SwarmRouteSnapshot = Object.freeze({
  view: 'chat', channel: '', thread: '', q: '', filter: '', status: 'all', focus: '', agent: '', human: '', tab: 'models',
});

const EMPTY_NODES: QueryResult<NodeRecord> = Object.freeze({
  items: Object.freeze([]), completeness: 'complete', totalKnown: 0, totalExact: 0,
  hasMore: false, asOfSeq: 0, nextCursor: null, loadMore: async () => undefined,
});

// Live-delta placeholder: `complete` + `hasMore: true` triggers `/api/feed` backfill; never an authoritative read-seed snapshot.
const EMPTY_PAGED_NODES: QueryResult<NodeRecord> = Object.freeze({
  items: Object.freeze([]), completeness: 'complete', totalKnown: 0, totalExact: null,
  hasMore: true, asOfSeq: 0, nextCursor: null, loadMore: async () => undefined,
});

const EMPTY_EDGE_LIST: readonly EdgeRecord[] = Object.freeze([]);
const ROUTE_KEYS = ['view', 'channel', 'thread', 'q', 'filter', 'status', 'focus', 'agent', 'human', 'tab'] as const;
export const DIRECT_EDGE_SCAN_LIMIT = 512;

const docBuses = new WeakMap<Document, { bus: SwarmSharedBus; refs: number; ac: AbortController }>();

function readLocationRoute(win: Window | null): SwarmRouteSnapshot {
  if (!win) return ROUTE_DEFAULTS;
  try {
    const sp = new URLSearchParams(win.location.search);
    const rawCh = (sp.get('channel') ?? '').trim();
    return {
      view: sp.get('view') || 'chat',
      channel: rawCh.toLowerCase() === 'main' ? '' : rawCh,
      thread: sp.get('thread') ?? '',
      q: sp.get('q') ?? '',
      filter: (sp.get('filter') ?? '').trim(),
      status: sp.get('status') || 'all',
      focus: sp.get('focus') ?? '',
      agent: sp.get('agent') ?? '',
      human: sp.get('human') ?? '',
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
      activeChannel: signal<string>('main'),
      channelOverlay: signal<SwarmChannelOverlay>(EMPTY_SWARM_CHANNEL_OVERLAY),
      disabledPlugins: createDocDisabledPlugins(doc),
      pendingSends: signal<readonly PendingSendRecord[]>([]),
      ackedSends: signal<readonly OutboxEntry[]>([]),
      restoreFocusTo: signal<string | null>(null),
      threadOpenIntent: signal<'reply' | 'inspect' | null>(null),
      mentionDraft: signal<{ readonly text: string; readonly seq: number } | null>(null),
      readOverride: signal<number | null>(null),
      liveStreamActive: signal<boolean>(false),
      liveMessages: signal<QueryResult<NodeRecord>>(EMPTY_PAGED_NODES),
      liveWakes: signal<QueryResult<NodeRecord>>(EMPTY_NODES),
      liveTasks: signal<QueryResult<NodeRecord>>(EMPTY_NODES),
      liveGoals: signal<QueryResult<NodeRecord>>(EMPTY_NODES),
      liveEdges: signal<readonly EdgeRecord[]>(EMPTY_EDGE_LIST),
      liveResyncGen: signal<number>(0),
      liveStoreUid: signal<string>(''),
      liveStoreResetGen: signal<number>(0),
      localReady: signal<boolean>(true),
      sendCache: new Map<string, SendMessageInput>(),
      dismissedOpIds: new Set<string>(),
      syncFromLocation(w) {
        const next = readLocationRoute(w);
        const cur = route.peek();
        if (ROUTE_KEYS.some((k) => cur[k] !== next[k])) route.value = next;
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

/** Navigates via shared route signal and `workbench.navigate`, falling back to `win.history` when standalone. */
export function navigateSwarm(
  doc: Document,
  bus: SwarmSharedBus,
  ctx: Pick<WidgetContext, 'dispatch' | 'state'>,
  patch: SwarmRoutePatch,
  opts: { readonly replace?: boolean; readonly notifyHost?: boolean; readonly onSettled?: () => void } = {},
): SwarmRouteSnapshot {
  const win = doc.defaultView;
  const cur = bus.route.peek();
  const rawNextCh = patch.channel === undefined ? cur.channel : (patch.channel ?? '').trim();
  const next: SwarmRouteSnapshot = {
    view: patch.view === undefined ? cur.view : (patch.view || 'chat'),
    channel: rawNextCh.toLowerCase() === 'main' ? '' : rawNextCh,
    thread: patch.thread === undefined ? cur.thread : (patch.thread ?? ''),
    q: patch.q === undefined ? cur.q : (patch.q ?? ''),
    filter: patch.filter === undefined ? cur.filter : (patch.filter ?? '').trim(),
    status: patch.status === undefined ? cur.status : (patch.status || 'all'),
    focus: patch.focus === undefined ? cur.focus : (patch.focus ?? ''),
    agent: patch.agent === undefined ? cur.agent : (patch.agent ?? ''),
    human: patch.human === undefined ? cur.human : (patch.human ?? ''),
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
      for (const k of ROUTE_KEYS) {
        const v = next[k];
        if (!v || (v === ROUTE_DEFAULTS[k] && !(k === 'view' && patch.view !== undefined))) url.searchParams.delete(k);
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
    for (const k of ROUTE_KEYS) {
      if (patch[k] !== undefined) args[k] = next[k];
    }
    if (opts.replace) args['replace'] = true;
    let dispatched: Promise<Awaited<ReturnType<typeof ctx.dispatch>>>;
    try {
      dispatched = Promise.resolve(untrack(() => ctx.dispatch('workbench.navigate', args)));
    } catch (err) {
      dispatched = Promise.reject(err);
    }
    void dispatched
      .then((res) => {
        if (!res || (!res.ok && res.code === 'E_NOT_FOUND')) applyLocalHistory();
      })
      .catch(() => applyLocalHistory())
      .finally(() => { opts.onSettled?.(); });
  } else {
    applyLocalHistory();
    opts.onSettled?.();
  }
  if (win) {
    doc.dispatchEvent(new CustomEvent('imp-navigate', { bubbles: true, detail: next }));
  }
  return next;
}

/**
 * Focuses the docked omnibox input for composing without triggering `workbench.omnibox.focus`
 * (the `Mod+Shift+P` command-palette chord, which opens the browse popup on an empty draft).
 */
export function focusOmniboxInput(
  ctx: Pick<WidgetContext, 'dispatch'>,
  doc: Document,
  signal?: AbortSignal,
): void {
  if (signal?.aborted) return;
  if (shouldSuppressAutoFocus(doc.defaultView)) {
    const box = doc.querySelector<HTMLElement & { closeModal?: () => void }>('imp-omnibox');
    box?.closeModal?.();
    const ae = doc.activeElement as HTMLElement | null;
    if (ae && (box?.contains?.(ae) || ae.closest?.('imp-omnibox, imp-composer')) && typeof ae.blur === 'function') ae.blur();
    return;
  }
  void Promise.resolve()
    .then(() => ctx.dispatch('omnibox.focus'))
    .then((res) => {
      if (signal?.aborted || shouldSuppressAutoFocus(doc.defaultView)) return;
      if (!res || (!res.ok && res.code === 'E_NOT_FOUND')) {
        const box = doc.querySelector<HTMLElement & {
          closeModal?: () => void;
          openAndFocus?: (opts?: FocusOptions) => void;
        }>('imp-omnibox');
        if (!box) return;
        box.closeModal?.();
        if (typeof box.openAndFocus === 'function') box.openAndFocus({ preventScroll: true });
        else box.focus({ preventScroll: true });
      }
    })
    .catch(() => undefined);
}

export function hasFullEdges(s: AnyUiState): s is FullUiState {
  return typeof (s as Partial<FullUiState>).edges === 'function';
}

function hasFullOutbox(s: AnyUiState): s is FullUiState {
  return Boolean((s as Partial<FullUiState>).outbox);
}

/** True only for unguarded `StateController` instances (lifecycle `dispose` is never forwarded by `guardState`). */
function isUnguardedState(s: AnyUiState): s is FullUiState {
  return typeof (s as { readonly dispose?: unknown }).dispose === 'function';
}

const EMPTY_ROWS: QueryResult<TableRowRecord> = Object.freeze({
  items: Object.freeze([]), completeness: 'complete', totalKnown: 0, totalExact: 0,
  hasMore: false, asOfSeq: 0, nextCursor: null, loadMore: async () => undefined,
});

interface SharedQuerySlot<T> {
  readonly open: (sig: AbortSignal) => ReadonlySignal<QueryResult<T>>;
  readonly inner: Signal<ReadonlySignal<QueryResult<T>>>;
  readonly query: ReadonlySignal<QueryResult<T>>;
  ac: AbortController;
  pendingAc: AbortController | null;
  watchAc: AbortController | null;
  refs: number;
}

const sharedQueries = new WeakMap<object, Map<string, SharedQuerySlot<unknown>>>();
const stateOwnerKey = (state: AnyUiState): object =>
  (state.sync as unknown as object | undefined) ?? (state as unknown as object);

const srtTags = (xs?: readonly string[]): string => (xs?.length ? [...new Set(xs)].sort().join('\x1f') : '');
const nodeQKey = (t?: readonly string[], a?: readonly string[], o?: SwarmNodeQueryOptions): string =>
  `n:${srtTags(t)}\0${srtTags(a)}\0${o?.limit && o.limit > 0 ? o.limit : ''}\0${o?.orderBy ? `${o.orderBy.field}_${o.orderBy.dir}` : ''}\0${srtTags(o?.omitBody)}`;

function acquireSharedQuery<T>(
  state: AnyUiState,
  specKey: string,
  sig: AbortSignal,
  open: (s: AbortSignal) => ReadonlySignal<QueryResult<T>>,
  probeCaps?: () => void,
): ReadonlySignal<QueryResult<T>> {
  if (sig.aborted) return open(sig);
  const ownerKey = stateOwnerKey(state);
  let bucket = sharedQueries.get(ownerKey);
  let slot = bucket?.get(specKey) as SharedQuerySlot<T> | undefined;
  if (slot) {
    probeCaps?.();
  } else {
    const ac = new AbortController();
    const inner = signal(open(ac.signal));
    const query = computed(() => inner.value.value);
    if (!bucket) {
      bucket = new Map();
      sharedQueries.set(ownerKey, bucket);
    }
    slot = { open, inner, query, ac, pendingAc: null, watchAc: null, refs: 0 };
    bucket.set(specKey, slot as SharedQuerySlot<unknown>);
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
      active.watchAc?.abort();
      active.pendingAc?.abort();
      active.ac.abort();
    }
  }, { once: true });
  return active.query;
}

export function queryNodes(
  state: AnyUiState,
  tags: readonly string[] | undefined,
  sig: AbortSignal,
  anyTags?: readonly string[],
  opts?: SwarmNodeQueryOptions,
): ReadonlySignal<QueryResult<NodeRecord>> {
  if (!state.query) return { value: EMPTY_NODES, peek: () => EMPTY_NODES };
  const spec = {
    kind: 'nodes' as const,
    ...(tags?.length ? { tags } : {}),
    ...(anyTags?.length ? { anyTags } : {}),
    ...(opts?.limit && opts.limit > 0 ? { limit: opts.limit } : {}),
    ...(opts?.orderBy ? { orderBy: opts.orderBy } : {}),
    ...(opts?.omitBody?.length ? { omitBody: opts.omitBody } : {}),
  };
  const open = (s: AbortSignal): ReadonlySignal<QueryResult<NodeRecord>> =>
    state.query!(spec, { signal: s }) as unknown as ReadonlySignal<QueryResult<NodeRecord>>;
  return acquireSharedQuery(state, nodeQKey(tags, anyTags, opts), sig, open, () => {
    const probe = new AbortController(); probe.abort(); state.query!(spec, { signal: probe.signal });
  });
}

/** Heavy `body.spec` payload paths omitted from shared actor/agent list reads (full spec loads via `GET /api/agents/{id}`). */
export const ACTOR_OMIT_BODY: readonly string[] = Object.freeze([
  'spec.allowed_peers', 'spec.description', 'spec.env', 'spec.meta',
  'spec.prompt', 'spec.skills', 'spec.system_prompt', 'spec.tools',
]);
/** Shared row cap for the deduplicated `actor`/`agent` node query. */
export const ACTOR_QUERY_LIMIT = 200;
/** Non-actor domain tags excluded from projected `actor`/`agent` queries. */
export const ACTOR_EXCLUDE_TAGS: readonly string[] = Object.freeze(['task', 'goal', 'message']);
export const hasNonActorTag = (tags: readonly string[]): boolean =>
  tags.includes('task') || tags.includes('goal') || tags.includes('message');

const filteredActorQueries = new WeakMap<ReadonlySignal<QueryResult<NodeRecord>>, ReadonlySignal<QueryResult<NodeRecord>>>();

/** Subscribes to the single shared, bounded, spec-projected `actor`/`agent` node query. */
export function queryActors(state: AnyUiState, sig: AbortSignal): ReadonlySignal<QueryResult<NodeRecord>> {
  const raw = queryNodes(state, undefined, sig, ['actor', 'agent'], { limit: ACTOR_QUERY_LIMIT, omitBody: ACTOR_OMIT_BODY });
  let out = filteredActorQueries.get(raw);
  if (!out) {
    out = computed(() => {
      const r = raw.value;
      if (!r.items.some((n) => Array.isArray(n.tags) && hasNonActorTag(n.tags))) return r;
      const items = r.items.filter((n) => !Array.isArray(n.tags) || !hasNonActorTag(n.tags));
      const drop = r.items.length - items.length;
      return {
        ...r,
        items,
        ...(typeof r.totalKnown === 'number' ? { totalKnown: Math.max(items.length, r.totalKnown - drop) } : {}),
        ...(typeof r.totalExact === 'number' ? { totalExact: Math.max(items.length, r.totalExact - drop) } : {}),
      };
    });
    filteredActorQueries.set(raw, out);
  }
  return out;
}

/** Subscribes to a Store table query (capability-safe, refreshable with `refreshSwarmQueries`). */
export function queryTableSafe(
  state: AnyUiState,
  spec: TableQuerySpec,
  sig: AbortSignal,
): ReadonlySignal<QueryResult<TableRowRecord>> {
  const empty: ReadonlySignal<QueryResult<TableRowRecord>> = { value: EMPTY_ROWS, peek: () => EMPTY_ROWS };
  if (typeof state.queryTable !== 'function') return empty;
  const open = (s: AbortSignal): ReadonlySignal<QueryResult<TableRowRecord>> =>
    state.queryTable!(spec, { signal: s }) as unknown as ReadonlySignal<QueryResult<TableRowRecord>>;
  try {
    return acquireSharedQuery(state, `t:${JSON.stringify(spec)}`, sig, open, () => {
      const probe = new AbortController();
      probe.abort();
      state.queryTable!(spec, { signal: probe.signal });
    });
  } catch {
    return empty;
  }
}

/**
 * Re-reads all active shared Swarm node/table queries in the background when `state` is live,
 * swapping each slot only after the fresh read settles so `completeness` never flickers mid-refresh.
 */
export function refreshSwarmQueries(state: AnyUiState): number {
  const phase = state.sync?.peek().phase;
  if (phase !== undefined && phase !== 'live') return 0;
  const bucket = sharedQueries.get(stateOwnerKey(state));
  if (!bucket || bucket.size === 0) return 0;
  let started = 0;
  for (const slot of [...bucket.values()]) {
    if (slot.refs <= 0) continue;
    slot.watchAc?.abort();
    slot.pendingAc?.abort();
    const probeAc = new AbortController();
    const watchAc = new AbortController();
    slot.pendingAc = probeAc;
    slot.watchAc = watchAc;
    let probe: ReadonlySignal<QueryResult<unknown>>;
    try {
      probe = slot.open(probeAc.signal);
    } catch {
      slot.pendingAc = null;
      slot.watchAc = null;
      probeAc.abort();
      watchAc.abort();
      continue;
    }
    started += 1;
    const commit = (): void => {
      if (slot.pendingAc !== probeAc || slot.refs <= 0) {
        probeAc.abort();
        watchAc.abort();
        return;
      }
      const prevAc = slot.ac;
      slot.ac = probeAc;
      slot.pendingAc = null;
      slot.watchAc = null;
      slot.inner.value = probe;
      watchAc.abort();
      prevAc.abort();
    };
    const cancel = (): void => {
      if (slot.pendingAc === probeAc) {
        slot.pendingAc = null;
        slot.watchAc = null;
      }
      watchAc.abort();
      probeAc.abort();
    };
    const settle = (c: string): void => {
      if (c === 'complete') commit();
      else if (c === 'stale-offline') cancel();
    };
    const initC = probe.peek().completeness;
    if (initC === 'complete' || initC === 'stale-offline') {
      settle(initC);
    } else {
      effect(() => { settle(probe.value.completeness); }, { signal: watchAc.signal });
    }
  }
  return started;
}

const RESUME_COOLDOWN_MS = 1_000;
interface ResumeCoordinator {
  readonly ac: AbortController;
  readonly listeners: Set<() => void>;
  readonly dispatchers: Set<WidgetContext['dispatch']>;
  readonly viewReaders: Set<() => string>;
  readonly state: AnyUiState;
  readonly bus: SwarmSharedBus;
  readonly trigger: (forceResync: boolean) => void;
  lastRefreshAt: number;
  lastWasResync: boolean;
  inflight: Promise<void> | null;
  wasHidden: boolean;
  wasPageHidden: boolean;
  pendingResync: boolean;
  prevPhase: string | null;
  refs: number;
}
const resumeCoords = new WeakMap<object, Map<Document, ResumeCoordinator>>();

/**
 * Coalesced Swarm state refresh: invokes `workbench.refresh` (full snapshot resync + SSE reconnect,
 * capturing missed deletes as well as creates/updates) when hosted in Workbench on a Swarm view,
 * and falls back to `refreshSwarmQueries` in standalone mounts or non-Swarm views.
 */
export function refreshSwarmState(
  state: AnyUiState,
  dispatch?: WidgetContext['dispatch'],
  opts?: { readonly forceResync?: boolean; readonly activeView?: string },
): Promise<{ readonly mode: 'resync' | 'queries' | 'skipped'; readonly queries: number }> {
  const phase = state.sync?.peek().phase;
  if (phase !== undefined && phase !== 'live') {
    return Promise.resolve({ mode: 'skipped', queries: 0 });
  }
  const view = opts?.activeView ?? 'chat';
  const canWorkbenchResync = Boolean(opts?.forceResync && dispatch && view !== 'settings' && view !== 'quota');
  if (!canWorkbenchResync) {
    return Promise.resolve({ mode: 'queries', queries: refreshSwarmQueries(state) });
  }
  return Promise.resolve()
    .then(() => dispatch!('workbench.refresh'))
    .then(
      (res) => (res && res.ok
        ? { mode: 'resync' as const, queries: 0 }
        : { mode: 'queries' as const, queries: refreshSwarmQueries(state) }),
      () => ({ mode: 'queries' as const, queries: refreshSwarmQueries(state) }),
    );
}

/**
 * Binds deduplicated `visibilitychange` (hidden -> visible), `pageshow` (bfcache / post-`pagehide`),
 * and SSE reconnect (`reconnecting`/`offline` -> `live`) reconciliation across co-mounted Swarm widgets.
 * Reconnect refreshes shared queries without invoking `workbench.refresh` to avoid reconnect loops.
 */
export function bindSwarmResumeSync(
  doc: Document,
  ctx: WidgetContext,
  bus: SwarmSharedBus,
  onResume?: () => void,
  getView?: () => string,
): void {
  const sig = ctx.signal;
  if (sig.aborted) return;
  const ownerKey = stateOwnerKey(ctx.state);
  let byDoc = resumeCoords.get(ownerKey);
  if (!byDoc) {
    byDoc = new Map();
    resumeCoords.set(ownerKey, byDoc);
  }
  let coord = byDoc.get(doc);
  if (!coord) {
    const ac = new AbortController();
    const trigger = (forceResync: boolean): void => {
      if (ac.signal.aborted) return;
      for (const fn of [...c.listeners]) fn();
      const phase = c.state.sync?.peek().phase;
      if (phase !== undefined && phase !== 'live') {
        if (forceResync) c.pendingResync = true;
        return;
      }
      const now = Date.now();
      const wantResync = forceResync || c.pendingResync;
      const inCooldown = now - c.lastRefreshAt < RESUME_COOLDOWN_MS;
      if (c.inflight || (inCooldown && (!wantResync || c.lastWasResync))) {
        if (wantResync && c.inflight && (!c.lastWasResync || !inCooldown)) c.pendingResync = true;
        return;
      }
      c.pendingResync = false;
      c.lastRefreshAt = now;
      c.lastWasResync = wantResync;
      const dispatch = c.dispatchers.values().next().value;
      const viewReader = c.viewReaders.values().next().value;
      const activeView = viewReader ? viewReader() : c.bus.route.peek().view;
      const run = refreshSwarmState(c.state, dispatch, {
        forceResync: wantResync,
        activeView,
      }).then(() => undefined, () => undefined).finally(() => {
        if (c.inflight === run) {
          c.inflight = null;
          if (c.pendingResync && !ac.signal.aborted && (c.state.sync?.peek().phase ?? 'live') === 'live') {
            c.lastRefreshAt = -Infinity;
            trigger(true);
          }
        }
      });
      c.inflight = run;
    };
    const c: ResumeCoordinator = {
      ac,
      listeners: new Set(),
      dispatchers: new Set(),
      viewReaders: new Set(),
      state: ctx.state,
      bus,
      trigger,
      lastRefreshAt: -Infinity,
      lastWasResync: false,
      inflight: null,
      wasHidden: doc.visibilityState === 'hidden',
      wasPageHidden: false,
      pendingResync: false,
      prevPhase: ctx.state.sync?.peek().phase ?? null,
      refs: 0,
    };
    doc.addEventListener('visibilitychange', () => {
      if (doc.visibilityState === 'hidden') {
        c.wasHidden = true;
      } else if (c.wasHidden) {
        c.wasHidden = false;
        trigger(true);
      }
    }, { signal: ac.signal });
    const win = doc.defaultView;
    win?.addEventListener('pagehide', () => { c.wasPageHidden = true; }, { signal: ac.signal });
    win?.addEventListener('pageshow', (ev: Event) => {
      const persisted = Boolean((ev as PageTransitionEvent).persisted);
      if (persisted || c.wasPageHidden) {
        c.wasPageHidden = false;
        c.wasHidden = false;
        trigger(true);
      }
    }, { signal: ac.signal });
    coord = c;
    byDoc.set(doc, c);
  }
  const active = coord;
  const activeMap = byDoc;
  active.refs += 1;
  active.dispatchers.add(ctx.dispatch);
  if (onResume) active.listeners.add(onResume);
  if (getView) active.viewReaders.add(getView);
  // Bind the sync-phase effect per caller so unmounting the first widget's EffectScope never silences peers.
  if (ctx.state.sync) {
    effect(() => {
      const phase = ctx.state.sync!.value.phase;
      const prev = active.prevPhase;
      if (phase === prev) return;
      active.prevPhase = phase;
      if ((prev === 'reconnecting' || prev === 'offline') && phase === 'live') {
        const wantResync = active.pendingResync;
        if (wantResync) active.lastRefreshAt = -Infinity;
        untrack(() => active.trigger(wantResync));
      }
    }, ctx.owner ? { signal: sig, owner: ctx.owner } : { signal: sig });
  }
  sig.addEventListener('abort', () => {
    active.dispatchers.delete(ctx.dispatch);
    if (onResume) active.listeners.delete(onResume);
    if (getView) active.viewReaders.delete(getView);
    if (--active.refs <= 0) {
      if (activeMap.get(doc) === active) activeMap.delete(doc);
      active.ac.abort();
    }
  }, { once: true });
}

/** Builds the `swarm.feed.refresh` command spec (used by pull-to-refresh and WebMCP/dispatch). */
export function createSwarmRefreshCommand(ctx: WidgetContext, getView: () => string, onRefresh?: () => void): CommandSpec {
  return {
    id: 'swarm.feed.refresh',
    title: 'Refresh chat',
    description: 'Reconciles active Swarm feed, thread, reaction, and task queries with the Store.',
    category: 'Chat',
    icon: 'refresh-cw',
    door: 'read',
    capabilities: ['state.read'],
    argsSchema: { type: 'object', additionalProperties: false },
    expose: { omnibox: false, webmcp: 'direct' },
    run: async () => {
      onRefresh?.();
      return refreshSwarmState(ctx.state, ctx.dispatch, { forceResync: true, activeView: getView() });
    },
  };
}

/** Shared optimistic overlay for table-backed mutations (clears on match, `ackSeq` catch-up, or store reset). */
export interface OptimisticSlotStore<T> {
  readonly values: Signal<ReadonlyMap<string, T>>;
  readonly queues: Map<string, Promise<void>>;
  readonly generations: Map<string, number>;
  opSeq: number;
  set(key: string, entry: T | null): void;
  settle(key: string, gen: number, matches: boolean, res: unknown, qr: QueryResult<unknown>): void;
  reconcile(qr: QueryResult<unknown>, matches: (key: string, entry: T) => boolean, sig: AbortSignal): void;
  checkReset(sync: { readonly storeId: string; readonly storeEpoch?: number } | undefined, sig: AbortSignal): void;
}

/** Creates an `ackSeq`-aware optimistic slot map so settled local toggles never mask later remote writes. */
export function createOptimisticSlotStore<T>(state: AnyUiState): OptimisticSlotStore<T> {
  const values = signal<ReadonlyMap<string, T>>(new Map());
  const ackSeqs = new Map<string, number>();
  const queues = new Map<string, Promise<void>>();
  const generations = new Map<string, number>();
  const init = state.sync?.peek();
  let lastStoreId: string | null = init?.storeId ?? null;
  let lastStoreEpoch: number | null = init ? (typeof init.storeEpoch === 'number' ? init.storeEpoch : 0) : null;
  const syncedPast = (ack: number, qr: QueryResult<unknown>): boolean => {
    if (qr.completeness !== 'complete') return false;
    return (typeof qr.asOfSeq === 'number' ? qr.asOfSeq : 0) >= ack;
  };
  const set = (key: string, entry: T | null): void => {
    ackSeqs.delete(key);
    const next = new Map(values.peek());
    if (entry !== null) next.set(key, entry); else next.delete(key);
    values.value = next;
  };
  return {
    values, queues, generations, opSeq: 0, set,
    settle(key, gen, matches, res, qr) {
      if (generations.get(key) !== gen) return;
      const raw = res && typeof res === 'object' && 'ackSeq' in res ? (res as { readonly ackSeq?: unknown }).ackSeq : undefined;
      const ack = typeof raw === 'number' && Number.isFinite(raw) ? raw : undefined;
      if (matches || (ack !== undefined && syncedPast(ack, qr))) set(key, null);
      else if (ack !== undefined) ackSeqs.set(key, ack);
    },
    reconcile(qr, matches, sig) {
      const cur = values.peek();
      if (!cur.size) return;
      const drop: string[] = [];
      for (const [k, v] of cur) {
        if (queues.has(k)) continue;
        const ack = ackSeqs.get(k);
        if (matches(k, v) || (ack !== undefined && syncedPast(ack, qr))) drop.push(k);
      }
      if (!drop.length) return;
      queueMicrotask(() => {
        if (sig.aborted) return;
        const latest = values.peek();
        let copy: Map<string, T> | null = null;
        for (const k of drop) {
          if (!queues.has(k) && latest.get(k) === cur.get(k)) {
            (copy ??= new Map(latest)).delete(k);
            ackSeqs.delete(k);
          }
        }
        if (copy) values.value = copy;
      });
    },
    checkReset(sync, sig) {
      if (!sync) return;
      const nextEpoch = typeof sync.storeEpoch === 'number' ? sync.storeEpoch : 0;
      const reset = (lastStoreId !== null && sync.storeId !== lastStoreId)
        || (lastStoreId === sync.storeId && lastStoreEpoch !== null && nextEpoch !== lastStoreEpoch);
      lastStoreId = sync.storeId;
      lastStoreEpoch = nextEpoch;
      if (!reset || (!values.peek().size && !ackSeqs.size && !queues.size)) return;
      ackSeqs.clear();
      for (const [k, g] of generations) generations.set(k, g + 1);
      const snap = values.peek();
      if (snap.size) {
        queueMicrotask(() => {
          if (sig.aborted) return;
          const latest = values.peek();
          let copy: Map<string, T> | null = null;
          for (const [k, v] of snap) {
            if (latest.get(k) === v) (copy ??= new Map(latest)).delete(k);
          }
          if (copy) values.value = copy;
        });
      }
    },
  };
}

/** Returns `true` once per new tail message originating from a local `enqueueSwarmMessage` call. */
export function createLocalSendTracker(bus: SwarmSharedBus): (rows: readonly StreamRow[]) => boolean {
  const seen = new Set<string>(bus.sendCache.keys());
  return (rows) => {
    let found = false;
    const start = Math.max(0, rows.length - 8);
    for (let i = rows.length - 1; i >= start; i--) {
      const row = rows[i];
      const op = row?.kind === 'message' ? row.message.clientOpId : undefined;
      if (!op || !bus.sendCache.has(op) || seen.has(op)) continue;
      seen.add(op);
      found = true;
      if (seen.size > 128) {
        const oldest = seen.values().next().value;
        if (oldest !== undefined) seen.delete(oldest);
      }
    }
    return found;
  };
}

/** Optional atomic unread-divider and entry-anchor hints for `applyFeedItemsPreservingFocus`. */
export interface FeedApplyOptions {
  readonly unreadAfterKey?: string | null;
  readonly anchorKey?: string | null;
}

/** Assigns `<imp-feed>.items` while restoring focus inside a re-rendered message row (never stealing external focus). */
export function applyFeedItemsPreservingFocus(
  doc: Document,
  feed: HTMLElement & {
    items: readonly StreamRow[];
    replaceItems?: (next: readonly StreamRow[], opts?: FeedApplyOptions) => boolean;
  },
  rows: readonly StreamRow[],
  opts?: FeedApplyOptions,
): boolean {
  const ae = doc.activeElement as HTMLElement | null;
  let msgId: string | undefined;
  let subSel = '';
  if (ae && feed.contains(ae)) {
    const art = ae.closest<HTMLElement>('article.swarm-entry');
    msgId = art?.dataset['messageId'];
    if (msgId) {
      const rxKey = ae.closest<HTMLElement>('.swarm-rx-chip')?.dataset['reactionKey'];
      if (rxKey) subSel = `.swarm-rx-chip[data-reaction-key="${CSS.escape(rxKey)}"]`;
      else if (ae.closest('.swarm-rx-trigger')) subSel = '.swarm-rx-trigger';
      else if (ae.closest('.swarm-reply-action, .swarm-reply-bar')) subSel = ':is(.swarm-reply-action, .swarm-reply-bar)';
    }
  }
  const anchored = opts && typeof feed.replaceItems === 'function'
    ? feed.replaceItems(rows, opts)
    : ((feed.items = rows), false);
  if (msgId && !ae?.isConnected) {
    const base = `article.swarm-entry[data-message-id="${CSS.escape(msgId)}"]`;
    const target = (subSel ? feed.querySelector<HTMLElement>(`${base} ${subSel}`) : null)
      ?? feed.querySelector<HTMLElement>(base);
    target?.focus({ preventScroll: true });
  }
  return anchored;
}

/** Tracks `data-ios-flush` on iOS hosts without a CSS `:has()` subtree-invalidation rule. */
export function bindIosFeedFlush(
  doc: Document,
  wrap: HTMLElement,
  feed: HTMLElement,
  sig: AbortSignal,
): () => void {
  const sync = (): void => {
    if (doc.documentElement?.dataset?.['impHost'] !== 'ios') return;
    let ok = !feed.hidden;
    for (let c = feed.previousElementSibling; ok && c; c = c.previousElementSibling) {
      if (!(c as HTMLElement).hidden && !c.matches('imp-tooltip, imp-dialog, [popover]')) ok = false;
    }
    wrap.toggleAttribute('data-ios-flush', ok);
  };
  if (doc.documentElement?.dataset?.['impHost'] === 'ios') {
    sync();
    if (typeof MutationObserver === 'function') {
      const mo = new MutationObserver(() => { rebind(); sync(); });
      const rebind = (): void => {
        mo.disconnect();
        mo.observe(wrap, { childList: true });
        for (let c: Element | null = feed; c; c = c.previousElementSibling) {
          mo.observe(c, { attributes: true, attributeFilter: ['hidden'] });
        }
      };
      rebind();
      sig.addEventListener('abort', () => mo.disconnect(), { once: true });
    }
  }
  return sync;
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
        || x.size !== y.size || x.width !== y.width || x.height !== y.height || x.url !== y.url
        || x.thumbUrl !== y.thumbUrl || x.thumbWidth !== y.thumbWidth) {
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
  for (const aid of msg.about) {
    if (prevKn.has(aid) !== nextKn.has(aid)) return false;
  }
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
  // Compare rendered fields only (`seq`, `updatedAt`, and `version` are not rendered in
  // `message_body.ts`), preventing row DOM churn on `acked`->SSE echo while patching `pendingStatus`.
  return a.id === b.id
    && a.shortId === b.shortId
    && a.author === b.author
    && a.authorKind === b.authorKind
    && a.avatar === b.avatar
    && a.body === b.body
    && a.createdAt === b.createdAt
    && a.replyTo === b.replyTo
    && a.rootId === b.rootId
    && a.replyCount === b.replyCount
    && a.lastReplyAt === b.lastReplyAt
    && a.status === b.status
    && a.pending === b.pending
    && a.pendingStatus === b.pendingStatus
    && ((!a.pending && a.status !== 'failed') || a.clientOpId === b.clientOpId)
    && a.errorMessage === b.errorMessage
    && a.tainted === b.tainted
    && a.isAudit === b.isAudit
    && a.sourceView === b.sourceView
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
  liveEdges?: readonly EdgeRecord[],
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
  if (liveEdges) pushAll(liveEdges);
  if (!hasFullEdges(state)) return out;
  const readEdges = (id: string, dir: 'out' | 'in', kind?: string): readonly EdgeRecord[] =>
    liveEdges !== undefined ? state.edges(id, dir, kind).peek() : state.edges(id, dir, kind).value;
  if (messageNodes.length <= DIRECT_EDGE_SCAN_LIMIT) {
    for (const n of messageNodes) pushAll(readEdges(n.id, 'out'));
  } else if (focusThreadId) {
    pushAll(readEdges(focusThreadId, 'in'));
    pushAll(readEdges(focusThreadId, 'out'));
  }
  if (actorNodes.length <= DIRECT_EDGE_SCAN_LIMIT) {
    for (const a of actorNodes) pushAll(readEdges(a.id, 'out', 'working_on'));
  }
  return out;
}

const MAX_ACKED_SENDS = 64;

function entryPutNodeIds(entry: OutboxEntry): string[] {
  const ids: string[] = [];
  for (const op of entry.ops) {
    if ('PutNode' in op && op.PutNode.id) ids.push(op.PutNode.id);
  }
  return ids;
}

/** Retains an acked send in `bus.ackedSends` until confirmed in history or deleted/wiped (zero post-ack gap). */
export function retainAckedSend(bus: SwarmSharedBus, entry: OutboxEntry): void {
  if (bus.dismissedOpIds.has(entry.clientOpId)) return;
  const norm: OutboxEntry = entry.status === 'acked' && typeof entry.ackSeq === 'number'
    ? entry
    : { ...entry, status: 'acked', ackSeq: typeof entry.ackSeq === 'number' ? entry.ackSeq : 0 };
  const prev = bus.ackedSends.peek();
  const next = prev.filter((e) => e.clientOpId !== norm.clientOpId);
  next.push(norm);
  if (next.length > MAX_ACKED_SENDS) next.splice(0, next.length - MAX_ACKED_SENDS);
  bus.ackedSends.value = next;
}

/** Prunes retained acked sends matching confirmed/deleted node IDs, clientOpIds, or store resets. */
export function pruneAckedSends(
  bus: SwarmSharedBus,
  opts: {
    readonly ids?: ReadonlySet<string>;
    readonly opIds?: ReadonlySet<string>;
    readonly all?: boolean;
  },
): void {
  const cur = bus.ackedSends.peek();
  if (cur.length === 0) return;
  if (opts.all) {
    bus.ackedSends.value = [];
    return;
  }
  const { ids, opIds } = opts;
  if ((!ids || ids.size === 0) && (!opIds || opIds.size === 0)) return;
  const next = cur.filter((e) => {
    if (opIds?.has(e.clientOpId)) return false;
    if (ids && ids.size > 0 && entryPutNodeIds(e).some((id) => ids.has(id))) return false;
    return true;
  });
  if (next.length !== cur.length) bus.ackedSends.value = next;
}

/** Clears all bus-retained pending/acked sends and send cache on auth/purge/store/principal wipe. */
export function clearAckedSends(bus: SwarmSharedBus): void {
  bus.sendCache.clear();
  batch(() => {
    if (bus.pendingSends.peek().length > 0) bus.pendingSends.value = [];
    pruneAckedSends(bus, { all: true });
  });
}

/** Prunes `bus.ackedSends` entries that are now confirmed in `nodes` (e.g. settled `/api/feed` history). */
export function pruneConfirmedAckedSends(bus: SwarmSharedBus, nodes: readonly NodeRecord[]): void {
  if (nodes.length === 0 || bus.ackedSends.peek().length === 0) return;
  const ids = new Set<string>();
  const opIds = new Set<string>();
  for (const n of nodes) {
    ids.add(n.id);
    const op = n.body['client_op_id'] ?? n.body['clientOpId'];
    if (typeof op === 'string' && op.trim()) opIds.add(op.trim());
  }
  pruneAckedSends(bus, { ids, opIds });
}

/** Merges full `state.outbox` (when exposed) with bus-tracked optimistic and acked-awaiting-confirm sends. */
export function collectOutboxEntries(state: AnyUiState, bus: SwarmSharedBus): readonly OutboxEntry[] {
  const local = bus.pendingSends.value;
  const acked = bus.ackedSends.value;
  const dismissed = bus.dismissedOpIds;
  const curStoreId = state.sync?.peek().storeId;
  const sameStore = (e: OutboxEntry): boolean => !curStoreId || !e.storeId || e.storeId === curStoreId;
  if (!hasFullOutbox(state)) {
    if (local.length === 0 && acked.length === 0) return [];
    const out: OutboxEntry[] = [];
    const seen = new Set<string>();
    for (const p of local) {
      const id = p.entry.clientOpId;
      if (dismissed.has(id) || !sameStore(p.entry)) continue;
      seen.add(id);
      out.push(p.entry);
    }
    for (const e of acked) {
      if (seen.has(e.clientOpId) || dismissed.has(e.clientOpId) || !sameStore(e)) continue;
      out.push(e);
    }
    return out;
  }
  const rawFull = state.outbox.value;
  const full = dismissed.size === 0 ? rawFull : rawFull.filter((e) => !dismissed.has(e.clientOpId));
  if (local.length === 0 && acked.length === 0) return full;
  const rawById = new Map<string, OutboxEntry>();
  for (const e of rawFull) rawById.set(e.clientOpId, e);
  const merged = [...full];
  const seen = new Set<string>(rawById.keys());
  for (const p of local) {
    const id = p.entry.clientOpId;
    const inFull = rawById.get(id);
    if (inFull) {
      p.seenInOutbox = true;
      p.lastOutboxEntry = inFull;
      continue;
    }
    if (dismissed.has(id) || !sameStore(p.entry)) continue;
    if (p.seenInOutbox) {
      const prev = p.lastOutboxEntry;
      const syncSnap = state.sync?.peek();
      if (
        p.retainAck
        && prev
        && (prev.status === 'inflight' || prev.status === 'acked')
        && syncSnap?.phase !== 'offline'
        && !syncSnap?.authRequired
      ) {
        seen.add(id);
        merged.push({ ...prev, status: 'acked', ackSeq: prev.ackSeq ?? 0 });
      }
      continue;
    }
    seen.add(id);
    merged.push(p.entry);
  }
  for (const e of acked) {
    if (seen.has(e.clientOpId) || dismissed.has(e.clientOpId) || !sameStore(e)) continue;
    merged.push(e);
  }
  return merged;
}

function dismissOutboxOp(
  state: AnyUiState,
  bus: SwarmSharedBus,
  clientOpId: string,
  deferLegacy = false,
): boolean {
  if (!clientOpId) return false;
  const needsLegacyDismiss = tryDismissSwarmOutboxOp(state, bus, clientOpId, deferLegacy);
  bus.dismissedOpIds.add(clientOpId);
  if (bus.dismissedOpIds.size > 256) {
    const oldest = bus.dismissedOpIds.values().next().value;
    if (oldest !== undefined) bus.dismissedOpIds.delete(oldest);
  }
  batch(() => {
    bus.pendingSends.value = bus.pendingSends.peek().filter((p) => p.entry.clientOpId !== clientOpId);
    pruneAckedSends(bus, { opIds: new Set([clientOpId]) });
  });
  return needsLegacyDismiss;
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
    readonly channel?: string | null;
    readonly sourceView?: string | null;
    readonly author?: string;
    readonly clientOpId?: string;
    readonly id?: string;
    readonly createdAt?: number;
    readonly attachments?: SendMessageInput['attachments'];
    readonly about?: readonly string[];
    readonly tags?: readonly string[];
    readonly knownRoles?: ReadonlySet<string>;
    readonly prepare?: () => Promise<void> | void;
    readonly onSettled?: (entry: OutboxEntry, removed?: boolean) => void;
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
    ...(raw.channel ? { channel: raw.channel } : {}),
    ...(raw.sourceView !== undefined ? { sourceView: raw.sourceView } : {}),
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

  const resolveDeps = () => resolveMessageOutboxDeps({
    state,
    bus,
    clientOpId,
    replyTo: input.replyTo,
    channel: input.channel,
    attachments: input.attachments,
    pendingSends: bus.pendingSends.peek(),
    dismissedOpIds: bus.dismissedOpIds,
  });
  // Chain only onto unacked parent reply, staged blob.upload, or queued channel.create (never blanket FIFO).
  let { dependsOn: activeDep, blobRefs } = resolveDeps();
  const preconditions = [{ NodeVersion: { id, expected: 0 } }];
  const label = (input.text.trim() || (input.attachments?.length ? `Attachment (${input.attachments.length})` : 'Message')).slice(0, 60);

  let placeholder: OutboxEntry = {
    clientOpId,
    storeId: state.sync?.peek().storeId ?? 'default',
    door: 'two-way',
    dependsOn: activeDep,
    preconditions,
    ops,
    baseSnapshot: {},
    status: 'queued',
    attempts: 0,
    createdAt,
    mergePolicy: 'additive',
    ...(blobRefs.length ? { blobRefs } : {}),
    label,
  };
  const rec: PendingSendRecord = { input, entry: placeholder, retainAck: true };
  // Mount optimistic row synchronously on frame 0 BEFORE any async attachment staging or IDB persistence.
  bus.pendingSends.value = [...bus.pendingSends.peek().filter((p) => p.entry.clientOpId !== clientOpId), rec];

  const rollback = (): void => {
    bus.sendCache.delete(clientOpId);
    batch(() => {
      bus.pendingSends.value = bus.pendingSends.peek().filter((p) => p.entry.clientOpId !== clientOpId);
      pruneAckedSends(bus, { opIds: new Set([clientOpId]) });
    });
  };
  if (raw.prepare) {
    try {
      await raw.prepare();
    } catch (err) {
      rollback();
      throw err;
    }
    ({ dependsOn: activeDep, blobRefs } = resolveDeps());
    placeholder = {
      ...placeholder,
      dependsOn: activeDep,
      ...(blobRefs.length ? { blobRefs } : {}),
    };
    rec.entry = placeholder;
  }

  return submitSwarmMessageTx({
    state,
    bus,
    tx: {
      clientOpId,
      door: 'two-way',
      preconditions,
      mergePolicy: 'additive',
      ...(activeDep.length ? { dependsOn: activeDep } : {}),
      ...(blobRefs.length ? { blobRefs } : {}),
      label,
      ops,
    },
    placeholder,
    onSettled: (entry, removed) => {
      if (bus.dismissedOpIds.has(clientOpId)) return;
      const curPending = bus.pendingSends.peek();
      if (!curPending.some((p) => p.entry.clientOpId === clientOpId)) return;
      rec.entry = entry;
      const wasAcked = entry.status === 'acked';
      batch(() => {
        if (wasAcked) retainAckedSend(bus, entry);
        bus.pendingSends.value = wasAcked || removed
          ? curPending.filter((p) => p.entry.clientOpId !== clientOpId)
          : curPending.map((p) => (p.entry.clientOpId === clientOpId ? { ...p, input, entry } : p));
      });
      raw.onSettled?.(entry, removed);
    },
    onRollback: rollback,
  });
}

export async function submitSwarmSend(
  state: AnyUiState,
  bus: SwarmSharedBus,
  previewStore: ActivityPreviewStore | null,
  p: ParsedSwarmSend,
  channel: string,
  rootId: string,
  actors: readonly NodeRecord[],
  sentAtMs: number,
  extra?: {
    readonly staleAfterSecs?: number | undefined;
    readonly messagesById?: ReadonlyMap<string, GraphMessage>;
    readonly prepare?: (() => Promise<void> | void) | undefined;
  },
) {
  const { text, attachments, sourceView, replyTo, createdAt, clientOpId, msgId, author, about, tags } = p;
  recordLiveOptimisticSend(previewStore, {
    isLive: canRecordOptimisticWake(state, author, { clientOpId, replyTo, channel, attachments }),
    actors,
    messageId: msgId,
    text,
    replyTo,
    rootId,
    sentAtMs,
    ...extra,
  });
  let entry: Awaited<ReturnType<typeof enqueueSwarmMessage>>;
  try {
    entry = await enqueueSwarmMessage(state, bus, {
      text,
      replyTo,
      ...(channel !== 'main' ? { channel } : {}),
      ...(sourceView ? { sourceView } : {}),
      createdAt,
      clientOpId,
      author,
      id: msgId,
      ...(attachments.length ? { attachments } : {}),
      ...(about ? { about } : {}),
      ...(tags ? { tags } : {}),
      ...(extra?.prepare ? { prepare: extra.prepare } : {}),
      ...(previewStore ? {
        onSettled: (s, removed) => {
          if ((s.status !== 'acked' && s.status !== 'queued' && s.status !== 'inflight') || (removed && s.status !== 'acked')) {
            previewStore.clearOptimisticSend(msgId);
          }
        },
      } : {}),
    });
  } catch (err) {
    previewStore?.clearOptimisticSend(msgId);
    throw err;
  }
  const livePending = (state.sync?.peek().phase ?? 'live') === 'live'
    && (entry.status === 'inflight' || (entry.status === 'queued' && entry.attempts === 0 && !entry.needsProbe));
  if (entry.status !== 'acked' && !livePending) previewStore?.clearOptimisticSend(msgId);
  return entry;
}

export async function retrySwarmSend(
  state: AnyUiState,
  bus: SwarmSharedBus,
  clientOpId: string,
  fallbackMsg?: GraphMessage,
): Promise<OutboxEntry | null> {
  const prev = bus.sendCache.get(clientOpId);
  if (!prev && !fallbackMsg) return null;
  const extras = prev ? null : extractRetryMessageExtras(state, bus, clientOpId, fallbackMsg!);
  const deferLegacy = dismissOutboxOp(state, bus, clientOpId, true);
  const freshOpId = mintClientOpId();
  try {
    const res = prev
      ? await enqueueSwarmMessage(state, bus, {
          ...prev,
          clientOpId: freshOpId,
          createdAt: prev.createdAt,
        })
      : await enqueueSwarmMessage(state, bus, {
          id: fallbackMsg!.id,
          clientOpId: freshOpId,
          text: fallbackMsg!.body,
          author: fallbackMsg!.author,
          createdAt: fallbackMsg!.createdAt,
          ...(fallbackMsg!.channel ? { channel: fallbackMsg!.channel } : {}),
          attachments: fallbackMsg!.attachments,
          about: fallbackMsg!.about,
          ...extras!,
        });
    if (deferLegacy) dismissLegacyReplyOutboxOp(state, bus, clientOpId);
    return res;
  } catch (err) {
    if (deferLegacy) bus.dismissedOpIds.delete(clientOpId);
    throw err;
  }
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

  if (accepted && msg.clientOpId && !msg.pending) {
    dismissOutboxOp(state, bus, msg.clientOpId);
  }
  return { restored: accepted, text };
}

export type SwarmStoreDeltaEvent = Extract<InboundSyncEvent, { readonly kind: 'delta' | 'resync' }>;
export type SwarmSubscribeStoreDelta = (
  listener: (ev: SwarmStoreDeltaEvent) => void,
  signal?: AbortSignal,
  tables?: readonly string[],
) => () => void;

export interface LazyNodeQuery {
  readonly query: ReadonlySignal<QueryResult<NodeRecord>>;
  ensure(): ReadonlySignal<QueryResult<NodeRecord>>;
  isStarted(): boolean;
}


const NO_EDGES: readonly EdgeRecord[] = Object.freeze([]);
const capMap = <V>(m: Map<string, V>, max: number): void => { while (m.size > max) m.delete(m.keys().next().value!); };

export function lazyQueryNodes(
  state: AnyUiState,
  tags: readonly string[] | undefined,
  sig: AbortSignal,
  anyTags?: readonly string[],
  opts?: SwarmNodeQueryOptions & { readonly fallback?: ReadonlySignal<QueryResult<NodeRecord>> },
): LazyNodeQuery {
  const empty = opts?.fallback ?? { value: EMPTY_NODES, peek: () => EMPTY_NODES };
  const ref = signal<ReadonlySignal<QueryResult<NodeRecord>>>(empty);
  let cur: ReadonlySignal<QueryResult<NodeRecord>> | null = null;
  return {
    query: computed(() => ref.value.value),
    ensure: () => cur ?? (sig.aborted ? empty : (ref.value = cur = queryNodes(state, tags, sig, anyTags, opts))),
    isStarted: () => cur !== null,
  };
}

const buildLiveNodeQr = (m: ReadonlyMap<string, NodeRecord>, asOfSeq: number, hasMore: boolean): QueryResult<NodeRecord> => {
  const items = m.size ? Object.freeze([...m.values()]) : EMPTY_NODES.items;
  return { ...EMPTY_NODES, items, totalKnown: items.length, totalExact: hasMore ? null : items.length, hasMore, asOfSeq };
};

export function attachSwarmLiveStream(bus: SwarmSharedBus, subscribe: SwarmSubscribeStoreDelta, sig: AbortSignal, client?: ImpClient): () => void {
  if (sig.aborted) return () => {};
  const pend = new Map<string, number>(), edges = new Map<string, EdgeRecord>(), wakeDel = new Map<string, number>();
  const buckets = [
    [new Map<string, NodeRecord>(), (t: readonly string[]) => t.includes('message') || t.includes('post') || t.includes('branch'), 512, true, bus.liveMessages],
    [new Map<string, NodeRecord>(), (t: readonly string[]) => t.includes('swarm_wake'), 256, false, bus.liveWakes],
    [new Map<string, NodeRecord>(), (t: readonly string[]) => t.includes('task'), 256, false, bus.liveTasks],
    [new Map<string, NodeRecord>(), (t: readonly string[]) => t.includes('goal'), 256, false, bus.liveGoals],
  ] as const;
  let seq = 0, gen = 0;
  const trimB = (m: Map<string, NodeRecord>, max: number, keepHuman: boolean): void => {
    if (m.size <= max) return;
    if (!keepHuman) { capMap(m, max); return; }
    for (const [k, v] of m) {
      if (m.size <= max) break;
      if (!wakeNodeHasHumanWakes(v)) m.delete(k);
    }
  };
  const syncB = (m: Map<string, NodeRecord>, n: NodeRecord, ok: boolean, max: number, isWake = false): boolean => {
    if (!ok || n.deleted) {
      if (isWake && (n.deleted || m.has(n.id))) { wakeDel.set(n.id, seq); capMap(wakeDel, 512); }
      return m.delete(n.id);
    }
    if (isWake) wakeDel.delete(n.id);
    m.delete(n.id); m.set(n.id, n); trimB(m, max, isWake);
    return true;
  };
  registerLiveWakeBridge(bus, {
    getSeq: () => seq,
    seed(seeds, startSeq) {
      if (sig.aborted) return;
      const m = buckets[1][0];
      let ch = false;
      for (const s of seeds) {
        const ds = wakeDel.get(s.id);
        if (ds !== undefined && ds > startSeq) continue;
        const cur = m.get(s.id);
        if (cur && s.version <= cur.version) continue;
        m.delete(s.id);
        m.set(s.id, { id: s.id, version: s.version, updated_at: s.updated_at, owner: 'store', deleted: false, tags: ['state', 'swarm_wake'], body: s.body as JsonObject });
        ch = true;
      }
      if (ch) { trimB(m, 256, true); bus.liveWakes.value = buildLiveNodeQr(m, seq, false); }
    },
  }, sig);
  const hydrate = (id: string, ver: number, sid?: string): void => {
    if (!client || sig.aborted || (pend.get(id) ?? -1) >= ver) return;
    pend.set(id, ver);
    const g = gen;
    void swarmJson<{ Node?: Record<string, unknown> }>(client, sid && sid !== 'default' ? `/api/read?store_id=${encodeURIComponent(sid)}` : '/api/read', {
      method: 'POST', cache: 'no-store', signal: sig, headers: { 'content-type': 'application/json' }, body: JSON.stringify({ Node: { id } }),
    }).then((raw) => {
      const r = !sig.aborted && g === gen && (pend.get(id) ?? -1) >= ver ? raw?.Node : undefined;
      if (!r || typeof r['id'] !== 'string' || !r['id'] || !r['body'] || typeof r['body'] !== 'object' || Array.isArray(r['body']) || r['deleted'] === true) return;
      const n: NodeRecord = {
        id: r['id'], version: typeof r['version'] === 'number' ? r['version'] : 1, updated_at: typeof r['updated_at'] === 'number' ? r['updated_at'] : 0,
        owner: typeof r['owner'] === 'string' ? r['owner'] : '', deleted: false,
        tags: Array.isArray(r['tags']) ? r['tags'].filter((t): t is string => typeof t === 'string') : [], body: r['body'] as JsonObject,
      };
      buckets.forEach(([m, ok, max, more, s], i) => {
        if ((m.get(id)?.version ?? 0) <= n.version && syncB(m, n, ok(n.tags), max, i === 1)) s.value = buildLiveNodeQr(m, seq, more);
      });
    }).catch(() => {}).finally(() => { if (pend.get(id) === ver) pend.delete(id); });
  };
  const clearAll = (next: number): void => {
    gen += 1; pend.clear(); wakeDel.clear(); seq = next;
    for (const [m, , , more, s] of buckets) {
      const had = m.size > 0; m.clear();
      if (had || (more && next !== s.peek().asOfSeq)) s.value = more ? buildLiveNodeQr(m, seq, true) : EMPTY_NODES;
    }
    if (edges.size) { edges.clear(); bus.liveEdges.value = NO_EDGES; }
  };
  bus.liveStreamActive.value = true;
  const unsub = subscribe((ev) => {
    if (sig.aborted) return;
    if (ev.kind === 'resync') {
      const nextUid = typeof ev.storeUid === 'string' ? ev.storeUid.trim() : '';
      const prevUid = bus.liveStoreUid.peek();
      const rotated = ev.reason === 'store_changed' || Boolean(nextUid && prevUid && nextUid !== prevUid);
      batch(() => {
        clearAll(ev.headSeq ?? 0);
        if (nextUid && nextUid !== prevUid) bus.liveStoreUid.value = nextUid;
        if (rotated) {
          clearAckedSends(bus);
          bus.liveStoreResetGen.value = bus.liveStoreResetGen.peek() + 1;
        }
        bus.liveResyncGen.value = bus.liveResyncGen.peek() + 1;
      });
      return;
    }
    if (ev.lastSeq > seq) seq = ev.lastSeq;
    const dirty = [false, false, false, false];
    let dE = false;
    let delIds: Set<string> | null = null;
    const markDel = (id: string): void => { (delIds ??= new Set()).add(id); };
    for (const op of ev.ops) {
      if (op.kind === 'put_node') {
        if (op.node.deleted) markDel(op.node.id);
        buckets.forEach(([m, ok, max], i) => { if (syncB(m, op.node, ok(op.node.tags), max, i === 1)) dirty[i] = true; });
      }
      else if (op.kind === 'patch_node') buckets.forEach(([m], i) => {
        const c = m.get(op.id); if (!c) return;
        const body: Record<string, JsonValue> = { ...c.body };
        for (const [k, v] of Object.entries(op.patch)) v === undefined ? delete body[k] : (body[k] = v);
        m.set(op.id, { ...c, body, version: op.version, updated_at: op.updated_at }); dirty[i] = true;
      });
      else if (op.kind === 'set_tags') {
        const omit = (op as { readonly bodyOmitted?: boolean }).bodyOmitted === true;
        let need = false;
        buckets.forEach(([m, ok, max, more], i) => {
          const c = m.get(op.id), hit = ok(op.tags);
          if (i === 0 && !hit) markDel(op.id);
          if (omit) {
            if (!hit) { if (i === 1 && m.has(op.id)) { wakeDel.set(op.id, seq); capMap(wakeDel, 512); } if (m.delete(op.id)) dirty[i] = true; }
            else if (!c || op.version > c.version || op.version === 0) need = true;
          } else if (c) {
            if (syncB(m, { ...c, tags: op.tags, version: op.version, updated_at: op.updated_at }, hit, max, i === 1)) dirty[i] = true;
          } else if (more && hit && op.version > 0) need = true;
        });
        if (need) hydrate(op.id, Math.max(1, op.version), ev.storeId);
        else if (omit) pend.delete(op.id);
      }
      else if (op.kind === 'delete_node') {
        markDel(op.id);
        wakeDel.set(op.id, seq); capMap(wakeDel, 512);
        pend.delete(op.id); buckets.forEach(([m], i) => { if (m.delete(op.id)) dirty[i] = true; });
        const dst = /^(?:human|agent|role|node):/.test(op.id) ? op.id : `node:${op.id}`;
        for (const [k, e] of [...edges]) if (e.src === op.id || e.dst === dst) { edges.delete(k); dE = true; }
      } else if (op.kind === 'put_edge') {
        const e = op.edge, k = `${e.src}\0${e.kind}\0${e.dst}`;
        edges.delete(k); edges.set(k, e); capMap(edges, 1024); dE = true;
      } else if (op.kind === 'delete_edge') {
        for (const [k, e] of [...edges]) if (e.src === op.src && (!op.dst || e.dst === op.dst) && (!op.edgeKind || e.kind === op.edgeKind)) { edges.delete(k); dE = true; }
      }
    }
    if (dE || dirty.some(Boolean) || delIds) {
      batch(() => {
        buckets.forEach(([m, , , more, s], i) => { if (dirty[i]) s.value = buildLiveNodeQr(m, seq, more); });
        if (dE) bus.liveEdges.value = edges.size ? Object.freeze([...edges.values()]) : NO_EDGES;
        if (delIds) pruneAckedSends(bus, { ids: delIds });
      });
    }
  }, sig);
  const stop = (): void => { unsub(); bus.liveStreamActive.value = false; bus.liveStoreUid.value = ''; clearAll(0); };
  sig.addEventListener('abort', stop, { once: true });
  return stop;
}

const boundLocalReady = new WeakMap<SwarmSharedBus, WeakSet<object>>();

/** Holds `bus.localReady` false until `state.ready` settles so seeding cannot clobber IDB `localPersisted`. */
export function bindBusLocalReady(bus: SwarmSharedBus, state: unknown, sig: AbortSignal): void {
  if (sig.aborted || !state || typeof state !== 'object') return;
  const ready = (state as { readonly ready?: PromiseLike<unknown> }).ready;
  if (!ready || typeof ready !== 'object' || typeof ready.then !== 'function') return;
  let seen = boundLocalReady.get(bus);
  if (!seen) { seen = new WeakSet(); boundLocalReady.set(bus, seen); }
  if (seen.has(ready)) return;
  seen.add(ready);
  const phase = (state as { readonly sync?: { peek?: () => { readonly phase?: string } } }).sync?.peek?.()?.phase;
  if (phase === 'live') return;
  bus.localReady.value = false;
  const done = (): void => { bus.localReady.value = true; };
  Promise.resolve(ready).then(done, done);
}

export function resolveVisibleKnowledgeNodes(state: AnyUiState, msgNodes: readonly NodeRecord[], knLazy: LazyNodeQuery): readonly NodeRecord[] {
  const cur = knLazy.query.value.items;
  if (knLazy.isStarted()) return cur;
  const out: NodeRecord[] = [], seen = new Set<string>();
  for (const n of msgNodes) {
    if (n.deleted) continue;
    const b = n.body, t = [b['text'], b['body'], b['content']].find((v): v is string => typeof v === 'string') ?? '';
    if (!t.includes('://')) continue;
    for (const r of extractAuxRefs(t)) {
      const h = r.scheme !== 'artifact' && state.node?.(r.id).peek() as unknown as NodeRecord | undefined;
      if (!h || h.deleted) { queueMicrotask(knLazy.ensure); return out; }
      if (!seen.has(r.id)) { seen.add(r.id); out.push(h); }
    }
  }
  return out.length ? out : cur;
}

export function openSurfaceQueries(
  state: AnyUiState, bus: SwarmSharedBus, sig: AbortSignal, useLive: boolean,
  knTags: readonly string[], wakeTag: string, lazyTask: boolean,
) {
  const rec: SwarmNodeQueryOptions = { limit: 100, orderBy: { field: 'updated_at', dir: 'desc' } };
  const q = (any: readonly string[]) => queryNodes(state, undefined, sig, any);
  const knL = useLive ? lazyQueryNodes(state, undefined, sig, knTags, rec) : null;
  const knQuery = knL ? knL.query : q(knTags);
  const taskLazy = useLive && lazyTask ? lazyQueryNodes(state, undefined, sig, ['task'], { ...rec, fallback: bus.liveTasks }) : null;
  return {
    msgQuery: useLive ? bus.liveMessages : q(['message', 'post', 'branch']),
    knQuery,
    wakesQuery: useLive ? bus.liveWakes : q([wakeTag]),
    taskQuery: taskLazy ? taskLazy.query : useLive ? bus.liveTasks : q(['task']),
    taskLazy,
    resolveKn: (m: readonly NodeRecord[]) => (knL ? resolveVisibleKnowledgeNodes(state, m, knL) : knQuery.value.items),
  };
}

export const branchReturns = new WeakMap<object, Map<string, Readonly<Record<string, string>>>>();

/** True for a live read-only `/btw` side-question `branch` node. */
export const isSideQuestionNode = (n: NodeRecord | null | undefined): boolean =>
  Boolean(n && !n.deleted && n.tags.includes('branch') && n.body?.['side_question'] === true);

/** Pops a recorded return route for a side-question branch, or derives one from its `branch` node. */
export function resolveBranchReturn(bus: object, id: string, n?: NodeRecord | null): Readonly<Record<string, string>> | null {
  const m = branchReturns.get(bus), hit = m?.get(id);
  if (hit) { m!.delete(id); return hit; }
  if (!n || !isSideQuestionNode(n)) return null;
  const b = n.body, pid = typeof b['parent_id'] === 'string' ? b['parent_id'] : '';
  if (pid && b['parent_kind'] === 'task') return { view: 'tasks', task: pid };
  const oc = typeof b['origin_channel'] === 'string' && b['origin_channel'] !== 'main' ? b['origin_channel'] : '';
  return { view: 'chat', channel: oc, thread: pid };
}

const frz = Object.freeze;
const strSchema = (maxLength: number) => frz({ type: 'string', maxLength });
const strArrSchema = (maxItems: number, maxLength: number) => frz({ type: 'array', maxItems, items: strSchema(maxLength) });
const numSchema = (minimum: number) => frz({ type: 'number', minimum });

export const SWARM_SEND_ARGS_SCHEMA: JsonSchema = frz({
  type: 'object',
  additionalProperties: false,
  properties: frz({
    text: strSchema(196_608),
    body: strSchema(196_608),
    replyTo: strSchema(128),
    channel: strSchema(64),
    sourceView: strSchema(MAX_SOURCE_VIEW_LEN),
    author: strSchema(64),
    audience: frz({ type: 'string', enum: frz(['people', 'agent']) }),
    clientOpId: strSchema(128),
    id: strSchema(128),
    createdAt: frz({ type: 'number' }),
    storeId: strSchema(128),
    storeUid: strSchema(128),
    mentions: strArrSchema(64, 64),
    about: strArrSchema(16, 128),
    tags: strArrSchema(16, 64),
    attachments: frz({
      type: 'array',
      maxItems: 16,
      items: frz({
        type: 'object',
        additionalProperties: false,
        required: frz(['blobId', 'name', 'mime']),
        properties: frz({
          blobId: strSchema(128),
          name: strSchema(160),
          mime: strSchema(96),
          size: numSchema(0),
          width: numSchema(1),
          height: numSchema(1),
          storeId: strSchema(128),
        }),
      }),
    }),
  }),
});

export const SWARM_SEND_CMD_META = {
  id: 'swarm.message.send',
  title: 'Send message',
  description: 'Posts a message or thread reply to the shared Store graph with optimistic offline queueing.',
  category: 'Chat',
  icon: 'send',
  door: 'two-way',
  capabilities: ['state.write'],
  argsSchema: SWARM_SEND_ARGS_SCHEMA,
  expose: { omnibox: false, webmcp: 'direct' },
} as const;

export interface ParsedSwarmSend {
  readonly text: string;
  readonly attachments: readonly { blobId: string; name: string; mime: string; size?: number; width?: number; height?: number }[];
  readonly sourceView: string | undefined;
  readonly replyTo: string | null;
  readonly rawChannel: string | null;
  readonly createdAt: number;
  readonly clientOpId: string;
  readonly msgId: string;
  readonly author: string;
  readonly about?: readonly string[];
  readonly tags?: readonly string[];
}

export function parseSwarmSendArgs(
  args: Readonly<Record<string, unknown>>,
  cmdCtx: Pick<CommandContext, 'clientOpId'>,
  viewer?: string,
): ParsedSwarmSend {
  const tr = (k: string): string => (typeof args[k] === 'string' ? args[k].trim() : '');
  const text = typeof args['text'] === 'string' ? args['text'] : (typeof args['body'] === 'string' ? args['body'] : '');
  const attachments = Array.isArray(args['attachments']) ? (args['attachments'] as ParsedSwarmSend['attachments']) : [];
  if (!text.trim() && attachments.length === 0) throw new Error('Message text or attachment required');
  const sourceView = parseOptionalSourceView(args['sourceView']);
  const createdAt = typeof args['createdAt'] === 'number' && Number.isFinite(args['createdAt']) ? args['createdAt'] : Date.now();
  const clientOpId = (tr('clientOpId') || cmdCtx.clientOpId)?.trim() || mintClientOpId(createdAt);
  return {
    text,
    attachments,
    sourceView,
    replyTo: tr('replyTo') || null,
    rawChannel: typeof args['channel'] === 'string' ? args['channel'] : null,
    createdAt,
    clientOpId,
    msgId: tr('id') || `msg-${clientOpId}`,
    author: formatHumanPrincipal(typeof args['author'] === 'string' ? args['author'] : undefined, viewer),
    ...(Array.isArray(args['about']) ? { about: args['about'] as string[] } : {}),
    ...(Array.isArray(args['tags']) ? { tags: args['tags'] as string[] } : {}),
  };
}
