// Shared Store queries, edge/outbox bindings, URL navigation & offline-safe message send (WORKBENCH.md §§5.1-5.4).

import { type CommandSpec, mintClientOpId } from '@imp/core/dispatch.js';
import type { JsonObject, QueryResult, TableQuerySpec, UiState as MountUiState } from '@imp/core/mount.js';
import { type ReadonlySignal, type Signal, computed, effect, signal, untrack } from '@imp/core/reactive.js';
import type { EdgeRecord, JsonValue, NodeRecord, OutboxEntry, TableRowRecord, UiState as FullUiState } from '@imp/core/state.js';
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
  readonly channel?: string | null;
  readonly thread?: string | null;
  readonly q?: string | null;
  readonly status?: string | null;
  readonly focus?: string | null;
  readonly agent?: string | null;
  readonly tab?: string | null;
}

export interface SwarmRouteSnapshot {
  readonly view: string;
  readonly channel: string;
  readonly thread: string;
  readonly q: string;
  readonly status: string;
  readonly focus: string;
  readonly agent: string;
  readonly tab: string;
}

export interface PendingSendRecord {
  readonly input: SendMessageInput;
  entry: OutboxEntry;
  /** True once observed inside `state.outbox`, preventing resurrection after synchronous retirement. */
  seenInOutbox?: boolean;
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

export const EMPTY_SWARM_CHANNEL_OVERLAY: SwarmChannelOverlay = Object.freeze({
  upserts: new Map<string, NodeRecord>(),
  deletes: new Map<string, SwarmChannelDeleteMark>(),
});

export interface SwarmSharedBus {
  readonly route: Signal<SwarmRouteSnapshot>;
  readonly activeChannel: Signal<string>;
  readonly channelOverlay: Signal<SwarmChannelOverlay>;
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
  view: 'chat', channel: '', thread: '', q: '', status: 'all', focus: '', agent: '', tab: 'models',
});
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
      status: sp.get('status') || 'all',
      focus: sp.get('focus') ?? '',
      agent: sp.get('agent') ?? '',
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
        if (cur.view !== next.view || cur.channel !== next.channel || cur.thread !== next.thread || cur.q !== next.q
            || cur.status !== next.status || cur.focus !== next.focus || cur.agent !== next.agent
            || cur.tab !== next.tab) {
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
    status: patch.status === undefined ? cur.status : (patch.status || 'all'),
    focus: patch.focus === undefined ? cur.focus : (patch.focus ?? ''),
    agent: patch.agent === undefined ? cur.agent : (patch.agent ?? ''),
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
        ['view', ROUTE_DEFAULTS.view], ['channel', ''], ['thread', ''], ['q', ''],
        ['status', ROUTE_DEFAULTS.status], ['focus', ''], ['agent', ''], ['tab', ROUTE_DEFAULTS.tab],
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
    for (const k of ['view', 'channel', 'thread', 'q', 'status', 'focus', 'agent', 'tab'] as const) {
      if (patch[k] !== undefined) args[k] = next[k];
    }
    if (opts.replace) args['replace'] = true;
    void Promise.resolve()
      .then(() => ctx.dispatch('workbench.navigate', args))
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
  void Promise.resolve()
    .then(() => ctx.dispatch('omnibox.focus'))
    .then((res) => {
      if (signal?.aborted) return;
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

function canonicalNodeQueryKey(tags?: readonly string[], anyTags?: readonly string[]): string {
  const t = tags?.length ? [...new Set(tags)].sort().join('\x1f') : '';
  const a = anyTags?.length ? [...new Set(anyTags)].sort().join('\x1f') : '';
  return `n:${t}\0${a}`;
}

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
  const open = (s: AbortSignal): ReadonlySignal<QueryResult<NodeRecord>> =>
    state.query!(spec, { signal: s }) as unknown as ReadonlySignal<QueryResult<NodeRecord>>;
  return acquireSharedQuery(state, canonicalNodeQueryKey(tags, anyTags), sig, open, () => {
    // Enforce caller's `guardState` capability check without registering a second live network query.
    const probe = new AbortController();
    probe.abort();
    state.query!(spec, { signal: probe.signal });
  });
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
  checkReset(sync: { readonly storeId: string; readonly lastSeq: number } | undefined, sig: AbortSignal): void;
}

/** Creates an `ackSeq`-aware optimistic slot map so settled local toggles never mask later remote writes. */
export function createOptimisticSlotStore<T>(state: AnyUiState): OptimisticSlotStore<T> {
  const values = signal<ReadonlyMap<string, T>>(new Map());
  const ackSeqs = new Map<string, number>();
  const queues = new Map<string, Promise<void>>();
  const generations = new Map<string, number>();
  const init = state.sync?.peek();
  let lastStoreId: string | null = init?.storeId ?? null;
  let lastSeq: number | null = typeof init?.lastSeq === 'number' ? init.lastSeq : null;
  const syncedPast = (ack: number, qr: QueryResult<unknown>): boolean => {
    if (qr.completeness !== 'complete') return false;
    const s = state.sync?.peek().lastSeq;
    return Math.max(typeof qr.asOfSeq === 'number' ? qr.asOfSeq : 0, typeof s === 'number' ? s : 0) >= ack;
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
      const nextSeq = typeof sync.lastSeq === 'number' ? sync.lastSeq : null;
      const reset = (lastStoreId !== null && sync.storeId !== lastStoreId)
        || (lastStoreId === sync.storeId && lastSeq !== null && nextSeq !== null && nextSeq < lastSeq);
      lastStoreId = sync.storeId;
      lastSeq = nextSeq;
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
    const tail = rows[rows.length - 1];
    const op = tail?.kind === 'message' ? tail.message.clientOpId : undefined;
    if (!op || !bus.sendCache.has(op) || seen.has(op)) return false;
    seen.add(op);
    if (seen.size > 128) {
      const oldest = seen.values().next().value;
      if (oldest !== undefined) seen.delete(oldest);
    }
    return true;
  };
}

/** Assigns `<imp-feed>.items` while restoring focus inside a re-rendered message row (never stealing external focus). */
export function applyFeedItemsPreservingFocus(
  doc: Document,
  feed: HTMLElement & { items: readonly StreamRow[] },
  rows: readonly StreamRow[],
): void {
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
  feed.items = rows;
  if (msgId && !ae?.isConnected) {
    const base = `article.swarm-entry[data-message-id="${CSS.escape(msgId)}"]`;
    const target = (subSel ? feed.querySelector<HTMLElement>(`${base} ${subSel}`) : null)
      ?? feed.querySelector<HTMLElement>(base);
    target?.focus({ preventScroll: true });
  }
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
  // Compare rendered fields only (`seq`, `updatedAt`, `version`, and `pendingStatus` are not rendered
  // in `message_body.ts`), preventing row DOM churn on `queued`->`inflight` and `acked`->SSE echo.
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
    && (a.status !== 'failed' || a.clientOpId === b.clientOpId)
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
  const rawIds = new Set(rawFull.map((e) => e.clientOpId));
  const curStoreId = state.sync?.peek().storeId;
  const merged = [...full];
  for (const p of local) {
    const id = p.entry.clientOpId;
    if (rawIds.has(id)) {
      p.seenInOutbox = true;
      continue;
    }
    if (p.seenInOutbox || dismissed.has(id)) continue;
    if (curStoreId && p.entry.storeId && p.entry.storeId !== curStoreId) continue;
    merged.push(p.entry);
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
    readonly channel?: string | null;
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
    ...(raw.channel ? { channel: raw.channel } : {}),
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
        : bus.pendingSends.peek().map((p) => (p.entry.clientOpId === clientOpId ? { ...p, input, entry } : p));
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
    ...(m.channel ? { channel: m.channel } : {}),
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
