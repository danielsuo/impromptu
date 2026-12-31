// Cursor-based older-message history client & scope-isolated pager over GET /api/feed.

import type { ImpClient } from '@imp/core/host/client.js';
import { type ReadonlySignal, type Signal, batch, computed, effect, signal, untrack } from '@imp/core/reactive.js';
import type { EdgeRecord, JsonValue, NodeRecord } from '@imp/core/state.js';
import type { WidgetContext } from '@imp/core/widgets.js';
import {
  SWARM_DETAIL_LRU_MAX,
  type SwarmCachePartition,
  type SwarmScopeWipeReason,
  cacheMatchesStore,
  canShowWarmChannel,
  createScopedLru,
  mergeRevalidatedEdges,
  mergeRevalidatedNodes,
  resolveBusWaiting,
  resolveSwarmPartition,
  sameBusWait,
  trackBusWait,
  watchSwarmCacheScope,
} from './channel_mute.js';
import type { GraphMessage, ReplySummary } from './graph.js';
import {
  type FeedCursor,
  type HistoryPageResult,
  type HistoryPeekHit,
  type HistoryScope,
  type SwarmHistoryApiClient,
  type SwarmOfflineCacheLike,
  consumeFeedCursorPrefetch,
  createHttpHistoryApi,
  ensureProvenanceParsers,
  getSharedOfflineCache,
  hasPendingProvenance,
  isAbortError,
  isFin,
  isMismatchedChannelPage,
  isOfflineUncachedErr,
  refreshFeedNodeRevs,
} from './history_cache.js';
import {
  THREAD_READ_STORAGE_KEY,
  type ThreadReadCursor,
  type ThreadReadMessage,
  type ThreadReadStore,
  acquireThreadReadStore,
  countUnreadThreadReplies,
  createThreadReadStore,
  isSelfReplyAuthor,
  isThreadReplyUnread,
} from './message_status.js';
import type { DerivedWorkRef, OriginMessageRef } from './provenance.js';
import {
  type FeedThreadSeed,
  type SwarmReadCacheLike,
  type SwarmReadCachePeek,
  addUnreadMessage,
  SWARM_PREFETCH_THREAD_LIMIT,
  addUnreadReplies,
  addWaitingCount,
  bindBusReadCache,
  clearHydratedThreads,
  consumeFreshWarmThread,
  joinInflightWarmThread,
  countUnreadSummaryEntries,
  cursorCovers as coversSeq,
  getBusReadCache,
  getRawUnreadCount,
  getUnreadMentions,
  hasCountData,
  isCommittedMsg as isCommittedReply,
  isFeedThreadSeedFresh,
  lookupFeedThreadSeed,
  lookupHydratedNode,
  lookupHydratedThreadChannel,
  peekWarmThread,
  recordFeedThreadSeed,
  recordHydratedThread,
  registerFeedSeedSource,
  resolveFeedSeedPartKey,
  retainWarmThreadLru,
} from './mentions.js';
import { normalizeUserHandle } from './tokens.js';
import type { WaitingProjection, WaitingStoreState } from './waiting.js';

export {
  type FeedThreadSeed,
  type SwarmReadCacheLike,
  type SwarmReadCachePeek,
  bindBusReadCache,
  clearHydratedThreads,
  getBusReadCache,
  isFeedThreadSeedFresh,
  lookupFeedThreadSeed,
  lookupHydratedNode,
  lookupHydratedThreadChannel,
  recordFeedThreadSeed,
  recordHydratedThread,
  registerFeedSeedSource,
  resolveFeedSeedPartKey,
};

export { canShowWarmChannel };
export {
  type BindClientImageOptions,
  type FeedCursor,
  type FeedNodeRev,
  type HistoryPageRequest,
  type HistoryPageResult,
  type HistoryPeekHit,
  type HistoryScope,
  type HydratedNodeBody,
  SWARM_BLOB_IO_ROOT_MARGIN,
  type SwarmHistoryApiClient,
  type SwarmOfflineCacheLike,
  applyHydratedNodeBody,
  bindClientImage,
  buildFeedThreadSeed,
  createHttpHistoryApi,
  getSharedOfflineCache,
  isNodeBodyTruncated,
  markAttachmentOffline,
  markNodeBodyTruncated,
  parseReplySummaries,
  readFeedNodeRev,
} from './history_cache.js';

interface HistoryLruEntry<S> {
  readonly snap: S;
  readonly cacheKey?: string;
  readonly payloadRef?: object;
}

function sameReplySummary(a: ReplySummary | undefined, b: ReplySummary): boolean {
  if (!a || a.count !== b.count || a.lastReplyAt !== b.lastReplyAt || a.lastReplyId !== b.lastReplyId
    || Boolean(a.repliesTruncated) !== Boolean(b.repliesTruncated) || a.authors.length !== b.authors.length) return false;
  for (let i = 0; i < a.authors.length; i++) if (a.authors[i] !== b.authors[i]) return false;
  const ar = a.replies, br = b.replies;
  if (ar === br) return true;
  if (!ar || !br || ar.length !== br.length) return false;
  for (let i = 0; i < ar.length; i++) {
    const x = ar[i]!, y = br[i]!;
    if (x.id !== y.id || x.seq !== y.seq || x.author !== y.author) return false;
    const xm = x.mentions, ym = y.mentions;
    if (xm === ym) continue;
    if (!xm || !ym || xm.length !== ym.length) return false;
    for (let j = 0; j < xm.length; j++) if (xm[j] !== ym[j]) return false;
  }
  return true;
}

function sameFeedCursor(a: FeedCursor | null, b: FeedCursor | null): boolean {
  return a === b || (Boolean(a && b) && a!.beforeTs === b!.beforeTs && a!.beforeId === b!.beforeId);
}

function applyPeekedPage<S extends {
  readonly scopeKey: string;
  readonly nodes: readonly NodeRecord[];
  readonly edges: readonly EdgeRecord[];
  readonly replySummaries: ReadonlyMap<string, ReplySummary>;
  readonly cursor: FeedCursor | null;
  readonly hasMore: boolean | null;
  readonly fetched: boolean;
  readonly loading: boolean;
  readonly error: boolean;
  readonly notFound: boolean;
  readonly rootId?: string;
  readonly channel?: string;
  readonly derivedGoals?: ReadonlyMap<string, readonly DerivedWorkRef[]>;
  readonly threadOrigins?: readonly OriginMessageRef[];
}>(
  base: S,
  page: HistoryPageResult,
  live: readonly NodeRecord[],
): { readonly snap: S; readonly added: number } {
  const liveById = new Map<string, NodeRecord>();
  for (const n of live) liveById.set(n.id, n);
  const nodeMap = new Map<string, NodeRecord>();
  for (const n of base.nodes) nodeMap.set(n.id, n);
  let added = 0, nc = false;
  const ingest = (n: NodeRecord): void => {
    const lv = liveById.get(n.id);
    if (lv?.deleted) return;
    const prev = nodeMap.get(n.id);
    if (!prev && !lv) added += 1;
    const best = lv && lv.version > n.version ? lv : n;
    if (!prev || best.version > prev.version) { nodeMap.set(n.id, best); nc = true; }
  };
  if (page.root) ingest(page.root);
  for (const n of page.items) ingest(n);
  if (page.childBranches) for (const n of page.childBranches) ingest(n);
  const edges = mergeRevalidatedEdges(base.edges, page.edges);
  let summaries = base.replySummaries;
  if (page.replySummaries && page.replySummaries.size > 0) {
    const sm = new Map(base.replySummaries);
    let sc = false;
    for (const [id, sum] of page.replySummaries) {
      if (!sameReplySummary(sm.get(id), sum)) { sm.set(id, sum); sc = true; }
    }
    if (sc) summaries = sm;
  }
  let derived = base.derivedGoals;
  if (page.derivedGoals && page.derivedGoals.size > 0) {
    const dm = new Map(base.derivedGoals ?? []);
    let dc = false;
    for (const [mid, list] of page.derivedGoals) {
      const prev = dm.get(mid);
      if (prev !== list && JSON.stringify(prev) !== JSON.stringify(list)) { dm.set(mid, list); dc = true; }
    }
    if (dc) derived = dm;
  }
  const origins = page.threadOrigins !== undefined && JSON.stringify(base.threadOrigins) !== JSON.stringify(page.threadOrigins)
    ? page.threadOrigins
    : base.threadOrigins;
  const rootId = base.rootId || page.rootId || page.root?.id;
  const channel = base.channel || page.channel;
  const rawNext = page.hasMore ? page.nextCursor : null;
  const hasMore = Boolean(rawNext && !sameFeedCursor(base.cursor, rawNext));
  const nodes = nc ? (nodeMap.size > 0 ? Object.freeze(Array.from(nodeMap.values())) : EMPTY_NODES) : base.nodes;
  const snap = Object.freeze({
    scopeKey: base.scopeKey,
    nodes,
    edges,
    replySummaries: summaries,
    cursor: hasMore ? rawNext : null,
    hasMore,
    fetched: true,
    loading: false,
    error: false,
    notFound: false,
    ...(rootId ? { rootId } : {}),
    ...(channel ? { channel } : {}),
    ...(derived && derived.size > 0 ? { derivedGoals: derived } : {}),
    ...(origins && origins.length > 0 ? { threadOrigins: origins } : {}),
  }) as S;
  return { snap, added };
}

/** Binds a `HistoryPager` to synchronous store/principal/auth/purge/unmount wipes and live SWR revalidation. */
export function bindHistoryScopeGuard(opts: {
  readonly history: { wipe(reseed?: boolean): void; revalidate(): void };
  readonly ctx: Pick<WidgetContext, 'state' | 'signal' | 'owner'>;
  readonly getStoreId: () => string;
  readonly getViewer?: () => string;
  readonly onWipe?: (reason: SwarmScopeWipeReason) => void;
}): ReadonlySignal<number> {
  const rev = signal(0);
  watchSwarmCacheScope({
    sync: opts.ctx.state.sync,
    getStoreId: opts.getStoreId,
    ...(opts.getViewer ? { getViewer: opts.getViewer } : {}),
    signal: opts.ctx.signal,
    owner: opts.ctx.owner,
    onWipe: (reason) => {
      batch(() => {
        if (reason !== 'unmount') opts.onWipe?.(reason);
        opts.history.wipe(reason === 'scope');
        if (reason !== 'unmount' && !opts.ctx.signal.aborted) rev.value = rev.peek() + 1;
      });
    },
    onLive: () => opts.history.revalidate(),
  });
  return rev;
}

export function historyScopeKey(scope: HistoryScope | null): string {
  if (!scope) return '';
  const sid = scope.storeId?.trim() ?? '';
  return scope.kind === 'channel'
    ? `ch:${sid}\0${scope.channel.trim()}`
    : `th:${sid}\0${scope.threadRootId.trim()}`;
}

/** Minimal history snapshot flags governing whether an initial one-shot backfill may run. */
export interface HistoryBackfillFlags {
  readonly fetched: boolean;
  readonly loading: boolean;
  readonly error: boolean;
  readonly offlineUncached?: boolean;
  readonly hasMore: boolean | null;
}

function canRunInitialBackfill(snap: HistoryBackfillFlags | null, offline: boolean): boolean {
  return !snap || (!snap.fetched && !snap.loading && !snap.error && (!offline || !snap.offlineUncached) && snap.hasMore !== false);
}

/** Returns true when offline and the active scope has not yet probed the local IndexedDB page cache. */
export function shouldAutoReadCachedHistory(
  snap: HistoryBackfillFlags | null,
  offline: boolean,
  hasCache: boolean,
): boolean {
  return offline && hasCache && canRunInitialBackfill(snap, true);
}

/** Creates the hidden calm inline note shown when older cursor pages are uncached offline. */
export function createOfflineOlderNote(doc: Document): HTMLDivElement {
  const el = doc.createElement('div');
  el.className = 'swarm-history-offline';
  el.style.fontSize = 'var(--imp-fs-xs)';
  el.style.color = 'var(--imp-fg-muted)';
  el.style.textAlign = 'center';
  el.style.padding = 'var(--imp-space-1) var(--imp-space-2)';
  el.textContent = 'Older messages unavailable offline';
  el.hidden = true;
  return el;
}

/** Configures `swarm.thread`'s missing-root `<imp-state-card>` for offline-uncached vs not-found. */
export function setThreadMissingCard(
  card: { kind: string; icon: string; description: string; setAttribute(k: string, v: string): void },
  offline: boolean,
): void {
  card.kind = offline ? 'offline' : 'empty';
  card.icon = offline ? 'wifi-off' : 'message-circle';
  card.setAttribute('title', offline ? 'Thread not available offline' : 'Thread not found');
  card.description = offline
    ? 'This thread has not been cached on this device yet. Reconnect to view it.'
    : 'This message is unavailable or has not synced yet.';
}

/** Loads the next older page, restricting to IndexedDB page cache when offline. */
export async function loadOlderHistory(
  qr: { readonly hasMore?: boolean; readonly nextCursor?: string | null; readonly completeness?: string; readonly loadMore?: () => Promise<void> },
  history: { loadMore(opts?: { readonly cacheOnly?: boolean }): Promise<boolean> },
  syncPhase?: string,
): Promise<void> {
  const offline = syncPhase === 'offline' || qr.completeness === 'stale-offline';
  if (!offline && qr.hasMore && qr.nextCursor !== null && qr.loadMore) { await qr.loadMore(); return; }
  await history.loadMore(offline ? { cacheOnly: true } : undefined);
}

/** Schedules a scope-guarded, one-shot microtask history backfill (cache-only when offline). */
export function scheduleHistoryBackfill(
  history: {
    readonly state: { peek(): HistoryBackfillFlags & { readonly scopeKey: string } };
    loadMore(opts?: { readonly cacheOnly?: boolean }): Promise<boolean>;
  },
  scope: HistoryScope | null,
  offline: boolean,
  sig: AbortSignal,
): void {
  const wantKey = historyScopeKey(scope);
  if (!wantKey) return;
  queueMicrotask(() => {
    if (sig.aborted) return;
    const cur = history.state.peek();
    if (cur.scopeKey === wantKey && canRunInitialBackfill(cur, offline)) {
      void history.loadMore(offline ? { cacheOnly: true } : undefined).catch(() => undefined);
    }
  });
}

export interface HistorySnapshot {
  readonly scopeKey: string;
  readonly nodes: readonly NodeRecord[];
  readonly edges: readonly EdgeRecord[];
  readonly replySummaries: ReadonlyMap<string, ReplySummary>;
  readonly cursor: FeedCursor | null;
  /** `null` before the first `/api/feed` response for this scope; boolean once known. */
  readonly hasMore: boolean | null;
  readonly fetched: boolean;
  readonly loading: boolean;
  readonly error: boolean;
  readonly notFound: boolean;
  readonly offlineUncached?: boolean;
  readonly rootId?: string;
  readonly channel?: string;
  readonly derivedGoals?: ReadonlyMap<string, readonly DerivedWorkRef[]>;
  readonly threadOrigins?: readonly OriginMessageRef[];
}

export interface HistoryPagerOptions {
  readonly client?: ImpClient;
  readonly api?: SwarmHistoryApiClient;
  readonly cache?: SwarmOfflineCacheLike | null;
  readonly getReadCache?: () => SwarmReadCacheLike | null;
  readonly isOnline?: () => boolean;
  readonly pageSize?: number;
  /** Max sequential pages fetched in one `loadMore()` call while bridging already-loaded live items. */
  readonly maxBridgePages?: number;
  readonly getKnownNodes?: () => readonly NodeRecord[];
  readonly lruMax?: number;
  readonly getPartition?: () => Partial<SwarmCachePartition> | undefined;
  readonly getViewer?: () => string;
  readonly getSeq?: () => number | undefined;
  readonly warmBus?: object;
  readonly isAuthBlocked?: () => boolean;
  readonly onPageReactions?: (reactions: Readonly<Record<string, unknown>> | undefined, messageIds: readonly string[], startSeq: number) => void;
  readonly onPageWakes?: (wakes: readonly unknown[] | undefined, startSeq: number) => void;
  readonly onPageMeta?: (page: HistoryPageResult, scope: HistoryScope, fromCache: boolean) => void;
  readonly getStartSeq?: () => number;
  readonly getWakeSeq?: () => number;
  readonly signal: AbortSignal;
}

export interface HistoryPager {
  readonly api: SwarmHistoryApiClient;
  readonly state: ReadonlySignal<HistorySnapshot>;
  readonly hasCache: boolean;
  readonly lruSize: number;
  setScope(scope: HistoryScope | null): void;
  /** Marks a brand-new scope as authoritatively empty (`hasMore: false`, `fetched: true`) to skip redundant backfill. */
  seedEmpty(scope: HistoryScope): void;
  /** Seeds a prefetched head page into this pager's bounded L1 LRU without disturbing the active scope. */
  seedPage(scope: HistoryScope, page: HistoryPageResult): void;
  loadMore(opts?: { readonly cacheOnly?: boolean }): Promise<boolean>;
  revalidate(opts?: { readonly force?: boolean; readonly fromDomainRev?: boolean }): Promise<boolean>;
  wipe(reseed?: boolean): void;
  reset(): void;
}

export const DEFAULT_HISTORY_PAGE_SIZE = 75;
const DEFAULT_MAX_BRIDGE_PAGES = 6;
const EMPTY_NODES: readonly NodeRecord[] = Object.freeze([]);
const EMPTY_EDGES: readonly EdgeRecord[] = Object.freeze([]);
const EMPTY_REPLY_SUMMARIES: ReadonlyMap<string, ReplySummary> = new Map();
const EMPTY_DERIVED_GOALS: ReadonlyMap<string, readonly DerivedWorkRef[]> = new Map();
const EMPTY_THREAD_ORIGINS: readonly OriginMessageRef[] = Object.freeze([]);

export interface HistoryDataSlice {
  readonly nodes: readonly NodeRecord[];
  readonly edges: readonly EdgeRecord[];
  readonly replySummaries: ReadonlyMap<string, ReplySummary>;
  readonly derivedGoals: ReadonlyMap<string, readonly DerivedWorkRef[]>;
  readonly threadOrigins: readonly OriginMessageRef[];
  readonly rootId: string;
  readonly channel: string;
}

const EMPTY_HISTORY_DATA: HistoryDataSlice = Object.freeze({
  nodes: EMPTY_NODES,
  edges: EMPTY_EDGES,
  replySummaries: EMPTY_REPLY_SUMMARIES,
  derivedGoals: EMPTY_DERIVED_GOALS,
  threadOrigins: EMPTY_THREAD_ORIGINS,
  rootId: '',
  channel: '',
});

export function toHistoryDataSlice(snap: HistorySnapshot | null): HistoryDataSlice {
  if (!snap) return EMPTY_HISTORY_DATA;
  const derivedGoals = snap.derivedGoals && snap.derivedGoals.size > 0 ? snap.derivedGoals : EMPTY_DERIVED_GOALS;
  const threadOrigins = snap.threadOrigins && snap.threadOrigins.length > 0 ? snap.threadOrigins : EMPTY_THREAD_ORIGINS;
  if (
    snap.nodes.length === 0
    && snap.edges.length === 0
    && snap.replySummaries.size === 0
    && derivedGoals.size === 0
    && threadOrigins.length === 0
    && !snap.rootId
    && !snap.channel
  ) {
    return EMPTY_HISTORY_DATA;
  }
  return {
    nodes: snap.nodes,
    edges: snap.edges,
    replySummaries: snap.replySummaries,
    derivedGoals,
    threadOrigins,
    rootId: snap.rootId ?? '',
    channel: snap.channel ?? '',
  };
}

export function sameHistoryDataSlice(a: HistoryDataSlice, b: HistoryDataSlice): boolean {
  return a === b || (
    a.nodes === b.nodes
    && a.edges === b.edges
    && a.replySummaries === b.replySummaries
    && a.derivedGoals === b.derivedGoals
    && a.threadOrigins === b.threadOrigins
    && a.rootId === b.rootId
    && a.channel === b.channel
  );
}

/** Slices paged data away from loading/error flags so spinner flips never re-project the graph. */
export function selectHistoryData(
  state: ReadonlySignal<HistorySnapshot>,
  scope: ReadonlySignal<HistoryScope | null>,
): ReadonlySignal<HistoryDataSlice> {
  return computed(() => toHistoryDataSlice(scopedHistory(state.value, scope.value)), { equals: sameHistoryDataSlice });
}

export function resolveHistoryStoreId(
  getStoreId: (() => string) | undefined,
  params: Readonly<Record<string, unknown>>,
): string {
  const fromOpt = getStoreId?.().trim();
  if (fromOpt) return fromOpt;
  const p = params['store_id'];
  return typeof p === 'string' ? p.trim() : '';
}

export function scopedHistory(snap: HistorySnapshot, scope: HistoryScope | null): HistorySnapshot | null {
  const key = historyScopeKey(scope);
  return key && snap.scopeKey === key ? snap : null;
}

export function resolveHistoryHasMore(
  snap: HistorySnapshot | null,
  queryHasMore: boolean | undefined,
  queryNextCursor: string | null | undefined,
): boolean {
  const qMore = Boolean(queryHasMore);
  if (qMore && queryNextCursor != null) return true;
  if (snap && snap.hasMore !== null) return snap.hasMore;
  return qMore;
}

export function shouldAutoFetchHistory(
  snap: HistorySnapshot | null,
  queryHasMore: boolean | undefined,
  queryNextCursor: string | null | undefined,
  complete: boolean,
  offline: boolean,
): boolean {
  if (!complete || offline || !queryHasMore || queryNextCursor != null) return false;
  return canRunInitialBackfill(snap, false);
}

/** Inputs for computing `swarm.feed`'s initial channel hydration and empty/pagination state. */
export interface FeedHydrationInput {
  readonly snap: HistorySnapshot | null;
  readonly syncPhase: string;
  readonly completeness: string;
  readonly channelResolving: boolean;
  readonly hasFilter: boolean;
  readonly freshChannel: boolean;
  readonly totalCount: number;
  readonly channelCount: number;
  readonly rowCount: number;
  readonly hasRenderedRows: boolean;
  readonly queryHasMore: boolean | undefined;
  readonly queryNextCursor: string | null | undefined;
  readonly hasCache: boolean;
  readonly hasPendingLocal?: boolean;
}

/** Derived initial backfill, loading, empty-card, and backward-pagination flags for `swarm.feed`. */
export interface FeedHydrationState {
  readonly isOffline: boolean;
  readonly wantBackfill: boolean;
  readonly isHydrating: boolean;
  readonly isOfflineEmpty: boolean;
  readonly isEmpty: boolean;
  readonly showLoader: boolean;
  readonly offlineOlder: boolean;
  readonly hasMore: boolean;
}

/** One-shot initial channel hydration. */
export function resolveFeedHydration(inp: FeedHydrationInput): FeedHydrationState {
  const { snap, syncPhase, completeness, hasFilter, freshChannel, channelCount, rowCount } = inp;
  const complete = completeness === 'complete';
  const isOffline = syncPhase === 'offline' || completeness === 'stale-offline';
  const stalled = isOffline || syncPhase === 'error' || syncPhase === 'paused_auth';
  const netPaused = !stalled && syncPhase !== 'live' && Boolean(snap?.offlineUncached);
  const hasPendingLocal = inp.hasPendingLocal === true && rowCount > 0;
  const resolvingChannel = inp.channelResolving && !stalled && !hasPendingLocal;
  const short = channelCount < DEFAULT_HISTORY_PAGE_SIZE;
  const wantBackfill = !resolvingChannel && short && !netPaused && (
    shouldAutoFetchHistory(snap, inp.queryHasMore, inp.queryNextCursor, complete, stalled)
    || shouldAutoReadCachedHistory(snap, isOffline, inp.hasCache)
  );
  const hasHist = Boolean(snap?.fetched || snap?.nodes.length);
  const paging = wantBackfill || Boolean(snap?.loading);
  const pagingInit = paging
    && (!stalled || (isOffline && inp.hasCache && !hasHist))
    && rowCount === 0
    && (!hasHist || channelCount === 0);
  const knownEmptyScope = Boolean(snap?.fetched && snap.hasMore === false && channelCount === 0);
  const pendingQuery = !stalled && !knownEmptyScope && !hasHist && (!complete || netPaused) && rowCount === 0;
  const isHydrating = resolvingChannel || pendingQuery || pagingInit;
  const retainRendered = isHydrating && !resolvingChannel && !hasFilter && !freshChannel && inp.hasRenderedRows;
  const isOfflineEmpty = !isHydrating && channelCount === 0 && !knownEmptyScope && isOffline;
  const isEmpty = !isHydrating && !isOfflineEmpty && rowCount === 0;
  const showLoader = isHydrating && !retainRendered;
  const showFeed = !hasFilter && !showLoader && !isOfflineEmpty && !isEmpty;
  const offlineOlder = showFeed && isOffline && Boolean(snap?.offlineUncached);
  const hasMore = showFeed && !offlineOlder && resolveHistoryHasMore(snap, inp.queryHasMore, inp.queryNextCursor);
  return { isOffline, wantBackfill, isHydrating, isOfflineEmpty, isEmpty, showLoader, offlineOlder, hasMore };
}

function emptySnapshot(scopeKey: string, knownEmpty = false): HistorySnapshot {
  return Object.freeze({
    scopeKey,
    nodes: EMPTY_NODES,
    edges: EMPTY_EDGES,
    replySummaries: EMPTY_REPLY_SUMMARIES,
    cursor: null,
    hasMore: knownEmpty ? false : null,
    fetched: knownEmpty,
    loading: false,
    error: false,
    notFound: false,
  });
}


function awaitWithAbort<T>(promise: Promise<T>, signal: AbortSignal): Promise<T | null> {
  if (signal.aborted) { promise.catch(() => undefined); return Promise.resolve(null); }
  return new Promise<T | null>((resolve, reject) => {
    const onAbort = (): void => resolve(null);
    signal.addEventListener('abort', onAbort, { once: true });
    promise.then(
      (v) => { signal.removeEventListener('abort', onAbort); resolve(signal.aborted ? null : v); },
      (e: unknown) => { signal.removeEventListener('abort', onAbort); if (signal.aborted) resolve(null); else reject(e); },
    );
  });
}

/** Merges paged older nodes with live Store query nodes (deduplicating by `id`, live wins ties). */
export function mergeHistoryNodes(
  paged: readonly NodeRecord[],
  live: readonly NodeRecord[],
): readonly NodeRecord[] {
  if (paged.length === 0) return live;
  if (live.length === 0) return paged;
  const byId = new Map<string, NodeRecord>();
  for (const n of paged) byId.set(n.id, n);
  for (const n of live) {
    const prev = byId.get(n.id);
    if (!prev || n.version >= prev.version || n.deleted) byId.set(n.id, n);
  }
  return Array.from(byId.values());
}

export function mergeHistoryEdges(
  live: readonly EdgeRecord[],
  paged: readonly EdgeRecord[],
): readonly EdgeRecord[] {
  if (paged.length === 0) return live;
  if (live.length === 0) return paged;
  const seen = new Set<string>();
  const out: EdgeRecord[] = [];
  for (const list of [live, paged]) {
    for (const e of list) {
      const k = `${e.src}\0${e.kind}\0${e.dst}`;
      if (!seen.has(k)) { seen.add(k); out.push(e); }
    }
  }
  return out;
}

/** Scope-isolated older-history pager with single-flight dedup and AbortController cancellation. */
export function createHistoryPager(opts: HistoryPagerOptions): HistoryPager {
  const api = opts.api ?? createHttpHistoryApi({
    ...(opts.client ? { client: opts.client } : {}),
    ...(opts.cache !== undefined ? { cache: opts.cache } : {}),
    ...(opts.cache !== null && opts.getReadCache ? { getReadCache: opts.getReadCache } : {}),
    ...(opts.isOnline ? { isOnline: opts.isOnline } : {}),
    ...(opts.getPartition ? { getPartition: opts.getPartition } : {}),
  });
  const cacheOf = (): SwarmOfflineCacheLike | null =>
    opts.cache !== undefined ? opts.cache : (opts.api ? null : getSharedOfflineCache());
  const hasCache = (): boolean => cacheOf() !== null;
  const isOnline = (): boolean => opts.isOnline ? opts.isOnline() : globalThis.navigator?.onLine !== false;
  const isBlocked = (): boolean => opts.isAuthBlocked?.() === true;
  const pageSize = Math.max(1, Math.min(100, Math.trunc(opts.pageSize ?? DEFAULT_HISTORY_PAGE_SIZE)));
  const maxBridge = Math.max(1, Math.trunc(opts.maxBridgePages ?? DEFAULT_MAX_BRIDGE_PAGES));
  const state = signal<HistorySnapshot>(emptySnapshot(''));
  let scope: HistoryScope | null = null;
  let scopeKey = '';
  let gen = 0;
  let scopeAc = new AbortController();
  let inflight: Promise<boolean> | null = null;
  let revalInflight: Promise<boolean> | null = null;
  let needsReval = false;

  const partOf = (sc: HistoryScope | null) => {
    const c = cacheOf(), ov = opts.getPartition?.(), s = sc?.storeId?.trim();
    return { c, part: resolveSwarmPartition(c, s || 'default', s && ov ? { ...ov, storeId: s } : ov), v: opts.getViewer?.() ?? '' };
  };
  const peekFor = (sc: HistoryScope, cursor: FeedCursor | null) => {
    if (isBlocked() || !api.peekPage) return null;
    const { c, part } = partOf(sc);
    if (c && (!cacheMatchesStore(c, part.storeId)
      || (c.partition && (c.partition.instanceId !== part.instanceId || c.partition.principalHash !== part.principalHash)))) {
      return null;
    }
    const hit = api.peekPage({ scope: sc, cursor, limit: pageSize })
      ?? (sc.kind === 'thread' && cursor === null && pageSize !== SWARM_PREFETCH_THREAD_LIMIT
        ? api.peekPage({ scope: sc, cursor: null, limit: SWARM_PREFETCH_THREAD_LIMIT })
        : null);
    return hit && !hit.page.notFound && !isMismatchedChannelPage(sc, hit.page) ? hit : null;
  };
  const emitRx = (p: HistoryPageResult, sq = 0, wSq = 0, wakes = false): void => {
    opts.onPageReactions?.(p.reactions, [...(p.root ? [p.root.id] : []), ...p.items.map((x) => x.id)], sq);
    if (wakes && p.queuedWakes && p.queuedWakes.length > 0) opts.onPageWakes?.(p.queuedWakes, wSq);
  };
  const emitMeta = (p: HistoryPageResult, sc: HistoryScope, fromCache: boolean): void => {
    if (opts.onPageMeta && (p.readMarkers || p.storeUid)) untrack(() => opts.onPageMeta!(p, sc, fromCache));
  };
  const cancelInflight = (): void => {
    gen += 1;
    inflight = null;
    revalInflight = null;
    needsReval = false;
    const prev = scopeAc;
    scopeAc = new AbortController();
    prev.abort();
  };

  const seededEmpty = new Set<string>();
  const clearState = (): void => {
    const cur = state.peek();
    if (cur.scopeKey !== scopeKey || cur.nodes.length || cur.edges.length || cur.fetched || cur.loading || cur.error || cur.notFound || cur.offlineUncached) {
      state.value = emptySnapshot(scopeKey);
    }
  };
  const lru = createScopedLru<HistoryLruEntry<HistorySnapshot>>({
    max: opts.lruMax ?? SWARM_DETAIL_LRU_MAX,
    signal: opts.signal,
    onWipe: () => { cancelInflight(); seededEmpty.clear(); clearState(); },
  });
  const saveLru = (sc: HistoryScope, key: string, snap: HistorySnapshot, hit?: { readonly cacheKey: string; readonly payloadRef: object } | null): void => {
    if (opts.signal.aborted || isBlocked() || !snap.fetched || snap.notFound || snap.error) return;
    const { c, part, v } = partOf(sc);
    const meta = hit === undefined ? peekFor(sc, null) : hit;
    const clean = snap.loading ? Object.freeze({ ...snap, loading: false }) : snap;
    lru.set(key, { snap: clean, ...(meta ? { cacheKey: meta.cacheKey, payloadRef: meta.payloadRef } : {}) }, part, v, c);
  };
  const seedWarm = (sc: HistoryScope, key: string): { readonly snap: HistorySnapshot; readonly hit: HistoryPeekHit | null } | null => {
    if (opts.signal.aborted || isBlocked()) return null;
    const { c, part, v } = partOf(sc);
    const cached = lru.get(key, part, v, c);
    const warm = peekFor(sc, null);
    if (cached) {
      if (cached.cacheKey && !warm) { lru.delete(key); return null; }
      if ((!warm && !cached.cacheKey) || (warm && cached.payloadRef === warm.payloadRef)) return { snap: cached.snap, hit: warm };
    }
    const busWarm = !warm && sc.kind === 'thread' ? peekWarmThread(opts.warmBus, key, part, v, c, warm) : null;
    const page = warm?.page ?? busWarm?.page;
    if (!page) return null;
    const { snap } = applyPeekedPage(emptySnapshot(key), page, opts.getKnownNodes?.() ?? EMPTY_NODES);
    emitRx(page, 0, 0, sc.kind === 'channel');
    emitMeta(page, sc, true);
    saveLru(sc, key, snap, warm);
    if (warm && hasPendingProvenance(page)) {
      const myGen = gen;
      void ensureProvenanceParsers().then(() => {
        if (myGen !== gen || opts.signal.aborted) return;
        const fresh = peekFor(sc, null);
        if (fresh) applyRevalidated(myGen, sc, key, fresh.page, 0);
      }, () => undefined);
    }
    return { snap, hit: warm };
  };
  const seedPage = (sc: HistoryScope, page: HistoryPageResult): void => {
    const key = historyScopeKey(sc);
    if (!key || key === scopeKey || opts.signal.aborted || isBlocked() || page.notFound || isMismatchedChannelPage(sc, page)) return;
    if (scope && partOf(sc).part.storeId !== partOf(scope).part.storeId) return;
    const { snap } = applyPeekedPage(emptySnapshot(key), page, opts.getKnownNodes?.() ?? EMPTY_NODES);
    saveLru(sc, key, snap);
  };
  if (opts.warmBus) retainWarmThreadLru(opts.warmBus, opts.signal, seedPage);
  const queueReval = (myGen: number): void => {
    needsReval = true;
    queueMicrotask(() => { if (myGen === gen && !opts.signal.aborted && isOnline()) void revalidate(); });
  };

  const reset = (): void => {
    cancelInflight();
    if (scopeKey) { seededEmpty.delete(scopeKey); lru.delete(scopeKey); }
    state.value = emptySnapshot(scopeKey);
  };

  const wipe = (reseed = false): void => {
    cancelInflight();
    lru.clear();
    seededEmpty.clear();
    if (reseed && scope && scopeKey) {
      const warm = seedWarm(scope, scopeKey);
      if (warm) { state.value = warm.snap; queueReval(gen); return; }
    }
    clearState();
  };

  const setScope = (next: HistoryScope | null): void => {
    const nextKey = historyScopeKey(next);
    if (nextKey === scopeKey) {
      if (scope) {
        const { c, part, v } = partOf(scope);
        if (lru.syncPartition(part, v, c)) wipe(true);
      }
      return;
    }
    scope = next && nextKey ? next : null;
    scopeKey = scope ? nextKey : '';
    cancelInflight();
    if (scopeKey && seededEmpty.delete(scopeKey)) {
      lru.delete(scopeKey);
      state.value = emptySnapshot(scopeKey, true);
      return;
    }
    const seeded = scope && scopeKey ? seedWarm(scope, scopeKey) : null;
    state.value = seeded?.snap ?? emptySnapshot(scopeKey);
    if (seeded && scope) {
      const hit = seeded.hit;
      let skip = hit?.fresh === true;
      if (!skip && scope.kind === 'thread' && opts.warmBus) {
        const { c, part, v } = partOf(scope);
        skip = consumeFreshWarmThread(opts.warmBus, scopeKey, part, v, c, opts.getSeq?.(), hit);
      }
      if (!skip) queueReval(gen);
    }
  };

  const seedEmpty = (next: HistoryScope): void => {
    const nextKey = historyScopeKey(next);
    if (!nextKey) return;
    lru.delete(nextKey);
    if (nextKey === scopeKey) {
      cancelInflight();
      seededEmpty.delete(nextKey);
      state.value = emptySnapshot(nextKey, true);
      return;
    }
    seededEmpty.add(nextKey);
  };

  opts.signal.addEventListener('abort', () => { cancelInflight(); seededEmpty.clear(); }, { once: true });

  const applyRevalidated = (myGen: number, myScope: HistoryScope, myKey: string, page: HistoryPageResult, reqSeq = 0, reqWakeSeq = 0, isHead = true, prune = false): boolean => {
    if (myGen !== gen || opts.signal.aborted || isBlocked() || page.notFound || isMismatchedChannelPage(myScope, page)) return false;
    const cur = state.peek();
    if (cur.scopeKey !== myKey) return false;
    const incoming = page.root || page.childBranches
      ? [...(page.root ? [page.root] : []), ...page.items, ...(page.childBranches ?? [])]
      : page.items;
    emitRx(page, reqSeq, reqWakeSeq, isHead && myScope.kind === 'channel');
    const fromCache = page.fromCache === true;
    const base = prune && isHead && !fromCache && cur.nodes.length > 0
      ? (() => {
          const ids = new Set(incoming.map((n) => n.id));
          const fl = page.hasMore ? (page.nextCursor?.beforeTs ?? Infinity) : -Infinity;
          return cur.nodes.filter((n) => ids.has(n.id) || (typeof n.body['created_at'] === 'number' ? n.body['created_at'] : n.updated_at) <= fl);
        })()
      : cur.nodes;
    const nextNodes = mergeRevalidatedNodes(base.length === cur.nodes.length ? cur.nodes : base, incoming, opts.getKnownNodes?.());
    if (myScope.kind === 'channel') refreshFeedNodeRevs(nextNodes, incoming);
    const nextEdges = mergeRevalidatedEdges(cur.edges, page.edges);
    let sums = cur.replySummaries;
    if (page.replySummaries) {
      const sm = new Map(sums);
      let ch = false;
      for (const [id, sum] of page.replySummaries) if (!sameReplySummary(sm.get(id), sum)) { sm.set(id, sum); ch = true; }
      if (ch) sums = sm;
    }
    let der = cur.derivedGoals;
    if (page.derivedGoals) {
      const dm = new Map(der ?? []);
      let ch = false;
      for (const [mid, list] of page.derivedGoals) if (JSON.stringify(dm.get(mid)) !== JSON.stringify(list)) { dm.set(mid, list); ch = true; }
      if (ch && dm.size > 0) der = dm;
    }
    const orig = page.threadOrigins !== undefined && JSON.stringify(cur.threadOrigins) !== JSON.stringify(page.threadOrigins)
      ? page.threadOrigins : cur.threadOrigins;
    const rid = cur.rootId || page.rootId || page.root?.id;
    const chn = cur.channel || page.channel;
    const addMore = cur.cursor === null && cur.hasMore === false && page.hasMore && page.nextCursor !== null;
    if (nextNodes === cur.nodes && nextEdges === cur.edges && sums === cur.replySummaries && der === cur.derivedGoals
      && orig === cur.threadOrigins && rid === cur.rootId && chn === cur.channel && !addMore) {
      emitMeta(page, myScope, fromCache);
      saveLru(myScope, myKey, cur);
      return false;
    }
    const next: HistorySnapshot = Object.freeze({
      ...cur,
      nodes: nextNodes,
      edges: nextEdges,
      replySummaries: sums,
      ...(addMore ? { hasMore: true, cursor: page.nextCursor } : {}),
      ...(rid ? { rootId: rid } : {}),
      ...(chn ? { channel: chn } : {}),
      ...(der && der.size > 0 ? { derivedGoals: der } : {}),
      ...(orig && orig.length > 0 ? { threadOrigins: orig } : {}),
    });
    batch(() => { emitMeta(page, myScope, fromCache); state.value = next; });
    saveLru(myScope, myKey, next);
    return true;
  };

  const revalidate = (rOpts?: { readonly force?: boolean; readonly fromDomainRev?: boolean }): Promise<boolean> => {
    const force = rOpts?.force === true;
    const fromDomainRev = rOpts?.fromDomainRev === true;
    if (opts.signal.aborted || !scope || !isOnline() || isBlocked()) return Promise.resolve(false);
    const cur = state.peek();
    if (!cur.fetched && cur.error && !cur.loading) return loadMore().catch(() => false);
    if (!needsReval && !force && !fromDomainRev) return Promise.resolve(false);
    if (revalInflight && !force && !fromDomainRev) return revalInflight;
    needsReval = false;
    const myGen = gen, myScope = scope, myKey = scopeKey, ac = scopeAc, reqSeq = opts.getStartSeq?.() ?? 0, reqWakeSeq = opts.getWakeSeq?.() ?? 0;
    let applied = false;
    const apply = (p: HistoryPageResult): boolean => {
      const changed = applyRevalidated(myGen, myScope, myKey, p, reqSeq, reqWakeSeq, true, force);
      if (changed) applied = true;
      return changed;
    };
    const joined = !force && !fromDomainRev && myScope.kind === 'thread' && opts.warmBus
      ? (() => { const { part, v } = partOf(myScope); return joinInflightWarmThread(opts.warmBus, myKey, part, v); })()
      : null;
    const run = (joined ?? Promise.resolve().then(() => api.fetchPage({
      scope: myScope,
      cursor: null,
      limit: pageSize,
      signal: ac.signal,
      ...(force ? { bypassCache: true } : { priority: 'low' as const }),
      onRevalidated: (fresh) => { apply(fresh); },
    }))).then(
      (page) => apply(page) || applied,
      () => false,
    ).finally(() => { if (revalInflight === run) revalInflight = null; });
    revalInflight = run;
    return run;
  };

  const loadMore = (loadOpts?: { readonly cacheOnly?: boolean }): Promise<boolean> => {
    if (opts.signal.aborted || !scope || isBlocked()) return Promise.resolve(false);
    if (inflight) return inflight;
    let snap = state.peek();
    if (snap.hasMore === false) return Promise.resolve(false);

    const myGen = gen, myScope = scope, myKey = scopeKey, ac = scopeAc, baseSeq = opts.getStartSeq?.() ?? 0, baseWakeSeq = opts.getWakeSeq?.() ?? 0;
    const cacheOnly = loadOpts?.cacheOnly === true;
    const onReval = (cur: FeedCursor | null) => (fresh: HistoryPageResult): void => {
      applyRevalidated(myGen, myScope, myKey, fresh, baseSeq, baseWakeSeq, cur === null, cur === null);
    };
    let added = 0, hop = 0;
    const warmPages: HistoryPageResult[] = [];
    while (hop < maxBridge) {
      const warmCur = snap.cursor;
      const warm = peekFor(myScope, warmCur);
      if (!warm) break;
      if (warmCur !== null) consumeFeedCursorPrefetch(api, myScope, warmCur, pageSize, partOf(myScope).part.storeId);
      const r = applyPeekedPage(snap, warm.page, opts.getKnownNodes?.() ?? EMPTY_NODES);
      emitRx(warm.page, 0, 0, warmCur === null && myScope.kind === 'channel');
      warmPages.push(warm.page);
      snap = r.snap;
      added += r.added;
      hop += 1;
      if (!cacheOnly && !warm.fresh && isOnline() && (warmCur === null || warm.stale)) {
        if (warmCur === null) needsReval = false;
        void Promise.resolve().then(() => api.fetchPage({
          scope: myScope, cursor: warmCur, limit: pageSize, signal: ac.signal, onRevalidated: onReval(warmCur),
        })).then((p) => { applyRevalidated(myGen, myScope, myKey, p, baseSeq, baseWakeSeq, warmCur === null, warmCur === null); }, () => undefined);
      }
      if (added > 0 || snap.hasMore === false) break;
    }
    if (hop > 0) {
      batch(() => {
        for (const wp of warmPages) emitMeta(wp, myScope, true);
        state.value = snap;
      });
      saveLru(myScope, myKey, snap);
      if (added > 0 || snap.hasMore === false || hop >= maxBridge) return Promise.resolve(added > 0);
    }

    if (snap.offlineUncached && (cacheOnly || !isOnline())) return Promise.resolve(false);
    state.value = Object.freeze({ ...snap, loading: true, error: false, offlineUncached: false });

    const run = (async (): Promise<boolean> => {
      try {
        let acc = snap;
        let skipLru = false;
        const metaPages: HistoryPageResult[] = [];
        for (; hop < maxBridge; hop++) {
          const reqSeq = opts.getStartSeq?.() ?? Number.POSITIVE_INFINITY;
          const reqWakeSeq = opts.getWakeSeq?.() ?? 0;
          const joined = !cacheOnly && acc.cursor === null && myScope.kind === 'thread' && opts.warmBus
            ? (() => { const { part, v } = partOf(myScope); return joinInflightWarmThread(opts.warmBus, myKey, part, v); })()
            : null;
          if (!cacheOnly && acc.cursor !== null) {
            consumeFeedCursorPrefetch(api, myScope, acc.cursor, pageSize, partOf(myScope).part.storeId);
          }
          const reqCur = acc.cursor;
          const page = await awaitWithAbort(
            joined ?? Promise.resolve().then(() => api.fetchPage({
              scope: myScope,
              cursor: reqCur,
              limit: pageSize,
              signal: ac.signal,
              ...(cacheOnly ? { cacheOnly: true } : {}),
              onRevalidated: onReval(reqCur),
            })),
            ac.signal,
          );
          if (!page || myGen !== gen || ac.signal.aborted || opts.signal.aborted) return false;
          if (page.notFound || isMismatchedChannelPage(myScope, page)) {
            skipLru = true;
            acc = Object.freeze({ ...acc, cursor: null, hasMore: false, fetched: true, loading: false, error: false, offlineUncached: false, notFound: Boolean(page.notFound) });
            break;
          }
          const r = applyPeekedPage(acc, page, opts.getKnownNodes?.() ?? EMPTY_NODES);
          emitRx(page, reqSeq, reqWakeSeq, reqCur === null && myScope.kind === 'channel');
          metaPages.push(page);
          acc = r.snap;
          added += r.added;
          if (!acc.hasMore || added > 0) break;
        }

        if (myGen !== gen || ac.signal.aborted || opts.signal.aborted) return false;
        const latest = state.peek();
        if (latest.scopeKey === myKey && latest.nodes !== snap.nodes) {
          acc = Object.freeze({ ...acc, nodes: mergeRevalidatedNodes(acc.nodes, latest.nodes, opts.getKnownNodes?.()) });
        }
        batch(() => {
          for (const mp of metaPages) emitMeta(mp, myScope, mp.fromCache === true);
          state.value = acc;
        });
        if (!skipLru) saveLru(myScope, myKey, acc);
        return added > 0;
      } catch (err) {
        if (myGen !== gen || ac.signal.aborted || opts.signal.aborted) return false;
        const cur = state.peek();
        if (isAbortError(err)) {
          state.value = Object.freeze({ ...cur, loading: false, error: true });
          return false;
        }
        if (isOfflineUncachedErr(err)) {
          // A TypeError while live must latch error (retried on reconnect), not spin offlineUncached.
          const netErr = !cacheOnly && isOnline();
          state.value = Object.freeze({ ...cur, loading: false, error: netErr, offlineUncached: !netErr });
          return false;
        }
        state.value = Object.freeze({ ...cur, loading: false, error: true });
        throw err;
      } finally {
        if (myGen === gen) inflight = null;
      }
    })();

    inflight = run;
    return run;
  };

  return {
    api, state,
    get hasCache() { return hasCache(); },
    get lruSize() { return lru.size; },
    setScope, seedEmpty, seedPage, loadMore, revalidate, wipe, reset,
  };
}

// Unified persisted per-channel + per-thread unread tracking
export const CHANNEL_READ_STORAGE_KEY = 'swarm.channel.read' as const;
export const FEED_LAST_READ_STORAGE_KEY = 'swarm.feed.lastReadSeq' as const;

export interface UnreadMessageClass {
  readonly ch: string;
  readonly threadRootId: string;
}

export interface UnreadSnapshotBase<M extends ThreadReadMessage> {
  readonly messagesById: ReadonlyMap<string, M>;
  readonly headSeq: number;
  readonly complete: boolean;
  readonly watermark: number | null;
  readonly selfId: string;
  readonly replySummaries?: ReadonlyMap<string, ReplySummary>;
  readonly workNodes?: readonly NodeRecord[];
}

export interface UnreadTrackerLike<S, C extends { readonly id: string }> {
  update(snapshot: S, visible: readonly C[], activeChannel: string, activeRead: boolean): ReadonlyMap<string, number>;
  markChannelRead?(snapshot: S, visible: readonly C[], channelId: string): ReadonlyMap<string, number>;
  markAllRead?(snapshot: S, visible: readonly C[]): ReadonlyMap<string, number>;
  subscribe?(onChange: () => void, signal: AbortSignal): void;
}

const UNREAD_MONOTONIC_SEQ_MAX = 1e11;
const MAX_CACHED_SUMMARIES = 512;
const MAX_CACHED_ROOT_CHANNELS = 512;
const MAX_SEEN_CHANNELS = 256;
const MAX_HEAD_BATCH = 33;
const EMPTY_UNREAD_MAP: ReadonlyMap<string, number> = new Map();
const EMPTY_REPLIES: readonly ThreadReadMessage[] = Object.freeze([]);
const busChannelReadStores = new WeakMap<object, ThreadReadStore>();
const busFeedUnreadOwners = new WeakMap<object, Signal<number>>();

interface CachedReplySummary {
  channel: string;
  summary: ReplySummary;
  rootSeq?: number;
}

interface BusUnreadCache {
  sid: string;
  readonly summaries: Map<string, CachedReplySummary>;
  readonly rootChannels: Map<string, string>;
  readonly counts: Signal<ReadonlyMap<string, number>>;
}

const unreadCacheByBus = new WeakMap<object, BusUnreadCache>();

function getBusUnreadCache(bus: object, sid?: string): BusUnreadCache {
  let c = unreadCacheByBus.get(bus);
  if (!c) {
    c = { sid: sid || 'default', summaries: new Map(), rootChannels: new Map(), counts: signal(EMPTY_UNREAD_MAP) };
    unreadCacheByBus.set(bus, c);
  } else if (sid && c.sid !== sid) {
    c.sid = sid;
    c.summaries.clear();
    c.rootChannels.clear();
    if (c.counts.peek() !== EMPTY_UNREAD_MAP) c.counts.value = EMPTY_UNREAD_MAP;
  }
  return c;
}

function setBounded<V>(map: Map<string, V>, key: string, val: V, max: number): void {
  if (map.has(key)) map.delete(key);
  else if (map.size >= max) {
    const oldest = map.keys().next().value;
    if (oldest !== undefined) map.delete(oldest);
  }
  map.set(key, val);
}

export function acquireChannelReadStore(bus: object): ThreadReadStore {
  let store = busChannelReadStores.get(bus);
  if (!store) {
    store = createThreadReadStore();
    busChannelReadStores.set(bus, store);
  }
  return store;
}

export function acquireFeedUnreadOwners(bus: object): Signal<number> {
  let sig = busFeedUnreadOwners.get(bus);
  if (!sig) {
    sig = signal(0);
    busFeedUnreadOwners.set(bus, sig);
  }
  return sig;
}

export interface ReadSeedGate {
  readonly canSeed: boolean;
  readonly partial: boolean;
  readonly storeUid?: string;
}

export interface ReadSeedGateInput {
  readonly complete: boolean;
  readonly live?: boolean | undefined;
  readonly hasMore?: boolean | undefined;
  readonly nextCursor?: string | null | undefined;
  readonly itemCount: number;
  readonly historyFetched?: boolean | undefined;
  readonly localReady?: boolean | undefined;
  readonly storeUid?: string | undefined;
}

/** Separates query completion from whether a snapshot may seed or authoritatively reset read cursors. */
export function resolveReadSeedGate(inp: ReadSeedGateInput): ReadSeedGate {
  const live = inp.live === true;
  const partial = live || Boolean(inp.hasMore) || inp.nextCursor != null;
  const hydrated = !partial
    || (live ? Boolean(inp.historyFetched) : (Boolean(inp.historyFetched) || inp.itemCount > 0));
  const canSeed = inp.complete && inp.localReady !== false && hydrated;
  const storeUid = inp.storeUid?.trim();
  return storeUid ? { canSeed, partial, storeUid } : { canSeed, partial };
}

export function sameReadSeedGate(a: ReadSeedGate, b: ReadSeedGate): boolean {
  return a.canSeed === b.canSeed && a.partial === b.partial && (a.storeUid ?? '') === (b.storeUid ?? '');
}

const busReadSeedGates = new WeakMap<object, { readonly owner: object; readonly gate: ReadSeedGate }>();

export function setBusReadSeedGate(bus: object, owner: object, gate: ReadSeedGate | null): void {
  if (gate === null) {
    if (busReadSeedGates.get(bus)?.owner === owner) busReadSeedGates.delete(bus);
    return;
  }
  busReadSeedGates.set(bus, { owner, gate });
}

export function pauseBusReadSeedGate(bus: object): void {
  const cur = busReadSeedGates.get(bus);
  if (cur && cur.gate.canSeed) busReadSeedGates.set(bus, { owner: cur.owner, gate: { ...cur.gate, canSeed: false } });
}

export function clearBusUnreadCache(bus: object): void {
  const c = unreadCacheByBus.get(bus);
  if (!c) return;
  c.summaries.clear();
  c.rootChannels.clear();
  if (c.counts.peek() !== EMPTY_UNREAD_MAP) c.counts.value = EMPTY_UNREAD_MAP;
}

/** Collects highest same-space `replySummaries` markers (`>= refSeq`) so fresh partial seeds cover historical replies. */
export function collectSummarySeedMarkers(
  summaries: ReadonlyMap<string, ReplySummary> | undefined,
  refSeq: number,
): ThreadReadMessage[] | undefined {
  if (!summaries || summaries.size === 0) return undefined;
  let max = refSeq;
  let out: ThreadReadMessage[] | undefined;
  const push = (seq: number, id: string): void => {
    if (!isFin(seq) || seq < max || !sameSeqSpace(refSeq, seq)) return;
    if (seq > max || (seq === max && !id)) {
      max = seq;
      out = [readMarker(id, seq)];
    } else if (!out) {
      out = [readMarker(id, seq)];
    } else if (out[0]?.id && out.length < MAX_HEAD_BATCH && !out.some((m) => m.id === id)) {
      out.push(readMarker(id, seq));
    }
  };
  for (const sum of summaries.values()) {
    if (sum.lastReplyAt !== null) push(sum.lastReplyAt, sum.lastReplyId || '');
    if (sum.replies) for (const r of sum.replies) push(r.seq, r.id || '');
  }
  return out;
}

const readMarker = (id: string, seq: number): ThreadReadMessage => ({ id, seq, author: '', pending: false });
const finWm = (v: number | null): number | null => (isFin(v) ? v : null);

function commitSeqOf(msg: ThreadReadMessage): number {
  return msg.seq >= UNREAD_MONOTONIC_SEQ_MAX && isFin(msg.updatedAt) && msg.updatedAt > msg.seq
    ? msg.updatedAt
    : msg.seq;
}

function collectChannelReadHead(
  snapshot: Pick<UnreadSnapshotBase<ThreadReadMessage>, 'messagesById' | 'headSeq' | 'replySummaries'>,
  cache: BusUnreadCache | null,
  refSeq: number,
): ThreadReadMessage[] {
  let max = -1;
  let head: ThreadReadMessage[] = [];
  const push = (seq: number, id: string): void => {
    if (!Number.isFinite(seq) || seq < 0) return;
    if (seq > max || (seq === max && !id)) {
      max = seq;
      head = [readMarker(id, seq)];
    } else if (seq === max && head[0]?.id && head.length < MAX_HEAD_BATCH && !head.some((m) => m.id === id)) {
      head.push(readMarker(id, seq));
    }
  };
  for (const msg of snapshot.messagesById.values()) {
    if (isCommittedReply(msg)) push(commitSeqOf(msg), msg.id);
  }
  const spaceRef = max > 0 ? max : refSeq;
  const pushSum = (sum: ReplySummary): void => {
    const mk = summaryMarker(sum, spaceRef);
    if (mk) push(mk.seq, mk.id);
  };
  if (snapshot.replySummaries) for (const sum of snapshot.replySummaries.values()) pushSum(sum);
  if (cache) for (const entry of cache.summaries.values()) pushSum(entry.summary);
  if (snapshot.headSeq > max) push(snapshot.headSeq, '');
  return head;
}

/** Advances both root and thread read floors for `channelId` to the highest known head. */
export function markBusChannelRead(
  bus: object,
  channelId: string,
  snapshot: Pick<UnreadSnapshotBase<ThreadReadMessage>, 'messagesById' | 'headSeq' | 'replySummaries'>,
  sid?: string,
): boolean {
  const chStore = acquireChannelReadStore(bus);
  const thStore = acquireThreadReadStore(bus);
  const cache = getBusUnreadCache(bus, thStore.state.peek()?.sid ?? sid);
  const head = collectChannelReadHead(snapshot, cache, thStore.state.peek()?.b ?? snapshot.headSeq);
  if (!head.length) return false;
  let ok = false;
  batch(() => {
    if (chStore.markThreadRead(channelId, head)) ok = true;
    if (thStore.markChannelRead(channelId, head)) ok = true;
  });
  return ok;
}

/** Persisted, deduplicated unread tracker combining channel root cursors and `ThreadReadStore`. */
export function createPersistedUnreadTracker<
  M extends ThreadReadMessage,
  S extends UnreadSnapshotBase<M>,
  C extends { readonly id: string },
>(opts: {
  readonly bus: object;
  readonly state: {
    readonly sync?: ReadonlySignal<{ readonly storeId?: string }>;
    local<T extends JsonValue>(scope: 'persisted', key: string, fallback: T): Signal<T>;
  };
  readonly signal: AbortSignal;
  readonly classify: (msg: M, snapshot: S, fallbackRootChannel?: string) => UnreadMessageClass | null;
  readonly keyPrefix?: string;
  readonly claimOwner?: boolean;
}): UnreadTrackerLike<S, C> {
  const { bus, state, signal: abortSig, classify } = opts;
  const prefix = opts.keyPrefix ?? '';
  const channelStore = acquireChannelReadStore(bus);
  const threadStore = acquireThreadReadStore(bus);
  if (!abortSig.aborted) {
    channelStore.bind(state.local<JsonValue>('persisted', `${prefix}${CHANNEL_READ_STORAGE_KEY}`, null), abortSig);
    threadStore.bind(state.local<JsonValue>('persisted', `${prefix}${THREAD_READ_STORAGE_KEY}`, null), abortSig);
    if (opts.claimOwner !== false) {
      const owners = acquireFeedUnreadOwners(bus);
      owners.value = owners.peek() + 1;
      abortSig.addEventListener('abort', () => {
        owners.value = Math.max(0, owners.peek() - 1);
      }, { once: true });
    }
  }

  let ready = false;
  let mutating = false;
  let lastScopeCh = '';
  const getStoreId = (): string => state.sync?.peek().storeId?.trim() || 'default';
  const withMute = <R>(fn: () => R): R => {
    const prev = mutating;
    mutating = true;
    try {
      return untrack(fn);
    } finally {
      mutating = prev;
    }
  };

  const ensureSeeded = (snapshot: S, wm: number | null): boolean => {
    if (snapshot.complete) {
      const gate = busReadSeedGates.get(bus)?.gate;
      const sid = getStoreId();
      if (!gate || gate.canSeed) {
        const partial = gate?.partial === true;
        const headMarkers = partial ? collectSummarySeedMarkers(snapshot.replySummaries, snapshot.headSeq) : undefined;
        const seedIn = {
          storeId: sid,
          ...(gate?.storeUid ? { storeUid: gate.storeUid } : {}),
          messagesById: snapshot.messagesById,
          headSeq: snapshot.headSeq,
          complete: true,
          ...(partial ? { partial: true } : {}),
          ...(headMarkers ? { headMarkers } : {}),
          watermark: wm,
        };
        channelStore.seed(seedIn);
        threadStore.seed(seedIn);
        ready = true;
        return true;
      }
      const chSt = channelStore.state.peek();
      const thSt = threadStore.state.peek();
      if ((chSt && chSt.sid === sid) || (thSt && thSt.sid === sid)) return true;
    }
    return ready || wm !== null;
  };

  const classifyCh = (msg: M, snap: S, fb?: string): string | null => classify(msg, snap, fb)?.ch ?? null;

  const update = (snapshot: S, visible: readonly C[], activeChannel: string, activeRead: boolean): ReadonlyMap<string, number> =>
    withMute(() => {
      if (visible.length === 0) return EMPTY_UNREAD_MAP;
      const wm = finWm(snapshot.watermark);
      if (!ensureSeeded(snapshot, wm)) return EMPTY_UNREAD_MAP;

      const visibleIds = new Set<string>();
      for (const c of visible) visibleIds.add(c.id);
      const trackActive = activeRead && visibleIds.has(activeChannel);
      const pinnedThread = threadStore.pinnedThread.peek();
      const cache = getBusUnreadCache(bus, threadStore.state.peek()?.sid ?? getStoreId());
      const wp = resolveBusWaiting(bus, snapshot.messagesById, snapshot.selfId, snapshot.replySummaries, snapshot.workNodes, false);
      const vids = wp.viewerIds;
      const chCursors = new Map<string, ReturnType<ThreadReadStore['cursorFor']>>();
      const counts = new Map<string, number>();
      const repliesByCh = new Map<string, Map<string, M[]>>();
      let activeMax = -1;
      let activeRoots: ThreadReadMessage[] = [];

      const chCursor = (id: string) => {
        let c = chCursors.get(id);
        if (c === undefined) { c = channelStore.cursorFor(id, wm); chCursors.set(id, c); }
        return c;
      };

      for (const msg of snapshot.messagesById.values()) {
        const rawRootId = (msg as ThreadReadMessage & { readonly rootId?: string }).rootId;
        const isReply = Boolean(rawRootId && rawRootId !== msg.id);
        const fbCh = isReply ? (cache.rootChannels.get(rawRootId!) ?? lookupHydratedThreadChannel(bus, rawRootId!)) : undefined;
        const cls = classify(msg, snapshot, fbCh);
        if (!cls) continue;
        if (!isReply) setBounded(cache.rootChannels, msg.id, cls.ch, MAX_CACHED_ROOT_CHANNELS);
        if (!visibleIds.has(cls.ch)) continue;
        if (cls.threadRootId) {
          if (cls.threadRootId !== pinnedThread) pushReply(repliesByCh, cls.ch, cls.threadRootId, msg);
          continue;
        }
        if (!isThreadReplyUnread(msg, chCursor(cls.ch), snapshot.selfId)) continue;
        if (trackActive && cls.ch === activeChannel) {
          if (msg.seq > activeMax) {
            activeMax = msg.seq;
            activeRoots = [msg];
          } else if (msg.seq === activeMax && activeRoots.length < MAX_HEAD_BATCH) {
            activeRoots.push(msg);
          }
          continue;
        }
        if (!isReply && isRootReadByThread(msg, threadStore)) continue;
        addUnreadMessage(counts, cls.ch, msg, snapshot.selfId, vids);
      }

      if (trackActive && activeRoots.length > 0) {
        channelStore.markThreadRead(activeChannel, activeRoots);
      }

      if (activeChannel) lastScopeCh = activeChannel;
      syncSummariesCache(snapshot, cache, activeChannel, bus, classifyCh);
      tallyThreadUnread(counts, repliesByCh, cache, snapshot, threadStore, wm, pinnedThread, visibleIds, vids);
      return tallyChannelWaiting(counts, wp, snapshot, cache, bus, activeChannel, visibleIds, classifyCh);
    });

  return {
    update,
    markChannelRead(snapshot, visible, channelId) {
      const scopeCh = lastScopeCh || channelId;
      withMute(() => {
        ensureSeeded(snapshot, finWm(snapshot.watermark));
        const sid = getStoreId();
        const cache = getBusUnreadCache(bus, threadStore.state.peek()?.sid ?? sid);
        syncSummariesCache(snapshot, cache, scopeCh, bus, classifyCh);
        markBusChannelRead(bus, channelId, snapshot, sid);
      });
      return update(snapshot, visible, scopeCh, false);
    },
    markAllRead(snapshot, visible) {
      withMute(() => {
        const sid = getStoreId();
        batch(() => {
          channelStore.markAllRead(snapshot.messagesById, snapshot.headSeq, sid);
          threadStore.markAllRead(snapshot.messagesById, snapshot.headSeq, sid);
          markSummariesRead(bus, threadStore, snapshot.headSeq, snapshot.replySummaries, snapshot.messagesById);
          for (const c of visible) markBusChannelRead(bus, c.id, snapshot, sid);
        });
        ready = true;
      });
      return update(snapshot, visible, lastScopeCh, false);
    },
    subscribe(onChange, sig) {
      if (sig.aborted) return;
      let init = false, prevCh: unknown, prevTh: unknown, prevPin = '';
      let prevW: WaitingProjection | WaitingStoreState | null = null;
      effect(() => {
        const cs = channelStore.state.value, ts = threadStore.state.value, pin = threadStore.pinnedThread.value, w = trackBusWait(bus);
        const same = init && cs === prevCh && ts === prevTh && pin === prevPin && sameBusWait(prevW, w);
        prevCh = cs; prevTh = ts; prevPin = pin; prevW = w;
        if (!init) init = true;
        else if (!same && !mutating && !sig.aborted) untrack(onChange);
      }, { signal: sig });
    },
  };
}

function tallyChannelWaiting<M extends ThreadReadMessage, S extends UnreadSnapshotBase<M>>(
  counts: Map<string, number>,
  wp: WaitingProjection,
  snapshot: S,
  cache: BusUnreadCache | null,
  bus: object | undefined,
  activeChannel: string,
  visibleIds: ReadonlySet<string>,
  classifyChannel: (msg: M, snap: S, fallbackRootCh?: string) => string | null,
): ReadonlyMap<string, number> {
  for (const [rootId, ids] of wp.viewerByThread) {
    if (!ids.size) continue;
    const root = snapshot.messagesById.get(rootId);
    const fb = root ? undefined : (cache?.rootChannels.get(rootId) ?? (bus ? lookupHydratedThreadChannel(bus, rootId) : undefined));
    const waitCh = root ? undefined : wp.channelByThread?.get(rootId);
    const ch = root
      ? classifyChannel(root, snapshot)
      : (cache?.summaries.get(rootId)?.channel || waitCh || (fb !== activeChannel ? fb : undefined));
    if (ch && visibleIds.has(ch)) addWaitingCount(counts, ch, ids.size);
  }
  return hasCountData(counts) ? counts : EMPTY_UNREAD_MAP;
}

function tallyThreadUnread(
  counts: Map<string, number>,
  repliesByCh: ReadonlyMap<string, ReadonlyMap<string, readonly ThreadReadMessage[]>>,
  cache: BusUnreadCache,
  snapshot: Pick<UnreadSnapshotBase<ThreadReadMessage>, 'messagesById' | 'selfId'>,
  store: ThreadReadStore,
  wm: number | null,
  pinned: string,
  visibleIds: ReadonlySet<string>,
  waitingIds?: ReadonlySet<string>,
): void {
  const add = (ch: string, rootId: string, bucket: readonly ThreadReadMessage[], sum?: ReplySummary, rootSeq?: number): void => {
    const cur = store.cursorFor(rootId, wm, ch);
    addUnreadReplies(counts, ch, countThreadUnread(bucket, cur, snapshot.selfId, sum, rootSeq), bucket, cur, snapshot.selfId, sum, waitingIds);
  };
  for (const [ch, byRoot] of repliesByCh) {
    for (const [rootId, bucket] of byRoot) {
      const entry = cache.summaries.get(rootId);
      add(ch, rootId, bucket, entry?.channel === ch ? entry.summary : undefined, snapshot.messagesById.get(rootId)?.seq ?? entry?.rootSeq);
    }
  }
  for (const [rootId, entry] of cache.summaries) {
    if (rootId !== pinned && visibleIds.has(entry.channel) && !repliesByCh.get(entry.channel)?.has(rootId)) {
      add(entry.channel, rootId, EMPTY_REPLIES, entry.summary, entry.rootSeq);
    }
  }
}

function syncSummariesCache<M extends ThreadReadMessage, S extends UnreadSnapshotBase<M>>(
  snapshot: S,
  cache: BusUnreadCache,
  activeChannel: string,
  bus: object | undefined,
  classifyChannel: (msg: M, snap: S, fallbackRootCh?: string) => string | null,
): void {
  const fallback = (rootId: string): string | undefined =>
    cache.rootChannels.get(rootId) ?? (bus ? lookupHydratedThreadChannel(bus, rootId) : undefined);
  const sums = snapshot.replySummaries;
  let sumChannels: Set<string> | null = null;
  if (sums && sums.size > 0) {
    sumChannels = new Set<string>();
    for (const [rootId, summary] of sums) {
      const root = snapshot.messagesById.get(rootId);
      const ch = root ? (classifyChannel(root, snapshot) ?? activeChannel) : (fallback(rootId) ?? activeChannel);
      sumChannels.add(ch);
      setBounded(cache.rootChannels, rootId, ch, MAX_CACHED_ROOT_CHANNELS);
      setBounded(cache.summaries, rootId, {
        channel: ch,
        summary,
        ...(root ? { rootSeq: root.seq } : {}),
      }, MAX_CACHED_SUMMARIES);
    }
  }
  if (cache.summaries.size > 0) {
    for (const [rootId, entry] of cache.summaries) {
      if (sums?.has(rootId)) continue;
      const root = snapshot.messagesById.get(rootId);
      if (!root) continue;
      const ch = classifyChannel(root, snapshot) ?? entry.channel;
      // Preserve other channels' cached summaries while scoped elsewhere.
      const sameScope = sums !== undefined && (sums.size === 0 ? ch === activeChannel : Boolean(sumChannels?.has(ch)));
      if (sameScope && (root as { readonly replyCount?: number }).replyCount === 0) {
        cache.summaries.delete(rootId);
      } else {
        entry.channel = ch;
        entry.rootSeq = root.seq;
      }
    }
  }
}

function pushReply<M>(map: Map<string, Map<string, M[]>>, ch: string, rootId: string, msg: M): void {
  let byRoot = map.get(ch);
  if (!byRoot) { byRoot = new Map(); map.set(ch, byRoot); }
  let bucket = byRoot.get(rootId);
  if (!bucket) { bucket = []; byRoot.set(rootId, bucket); }
  bucket.push(msg);
}

export function isRootReadByThread(msg: Pick<ThreadReadMessage, 'id' | 'seq'>, store?: ThreadReadStore | null): boolean {
  if (!store || !msg.id) return false;
  const t = store.state.peek()?.t;
  const c = t ? (Object.hasOwn(t, msg.id) ? t[msg.id] : undefined) : store.cursorFor(msg.id);
  return Boolean(c && coversSeq(c, msg.seq, msg.id));
}

export function getBusReplySummary(
  bus: object,
  rootId: string,
  sid?: string,
): { readonly channel: string; readonly summary: ReplySummary; readonly rootSeq?: number } | undefined {
  const c = unreadCacheByBus.get(bus);
  return c && (!sid || c.sid === sid) ? c.summaries.get(rootId) : undefined;
}

export function setBusChannelUnread(bus: object, counts: ReadonlyMap<string, number>): void {
  const s = getBusUnreadCache(bus).counts;
  if (s.peek() !== counts) s.value = counts;
}

export function getBusChannelUnread(bus: object, channelId: string, track = false): number {
  const s = (track ? getBusUnreadCache(bus) : unreadCacheByBus.get(bus))?.counts;
  return (track ? s?.value : s?.peek())?.get(channelId) ?? 0;
}

export function getBusChannelMentions(bus: object, channelId: string): number {
  return getUnreadMentions(unreadCacheByBus.get(bus)?.counts.peek()).get(channelId) ?? 0;
}

export function getBusChannelRawUnread(bus: object, channelId: string): number {
  return getRawUnreadCount(unreadCacheByBus.get(bus)?.counts.peek(), channelId);
}

const sameSeqSpace = (a: number, b: number): boolean =>
  a === 0 || b === 0 || (a >= UNREAD_MONOTONIC_SEQ_MAX) === (b >= UNREAD_MONOTONIC_SEQ_MAX);

/** Counts unread replies for a single thread across live replies and `/api/feed` `ReplySummary`. */
export function countThreadUnread(
  replies: readonly ThreadReadMessage[],
  cursor: ThreadReadCursor | null | undefined,
  selfId: string,
  summary?: ReplySummary,
  rootSeq?: number,
): number {
  if (!cursor) return 0;
  const liveUnread = countUnreadThreadReplies(replies, cursor, selfId);
  if (!summary || summary.count <= 0) return liveUnread;
  const entries = summary.replies;
  const hasEntries = entries !== undefined;
  const baseUnread = hasEntries
    ? liveUnread + countUnreadSummaryEntries(replies, cursor, selfId, summary).unread
    : liveUnread;
  if ((hasEntries && !summary.repliesTruncated) || summary.lastReplyAt === null) return baseUnread;
  const sTs = summary.lastReplyAt;
  const sId = summary.lastReplyId;
  if (!Number.isFinite(sTs) || sTs < 0 || !sameSeqSpace(cursor.s, sTs)) return baseUnread;
  if (typeof rootSeq === 'number' && Number.isFinite(rootSeq) && rootSeq > 0 && !sameSeqSpace(rootSeq, sTs)) {
    return baseUnread;
  }
  // `cursor.h` absorbs skew between `body.created_at` and edge `created_at`.
  if (coversSeq(cursor, sTs, sId) || (sId && cursor.h?.includes(sId))) return baseUnread;

  const selfLower = normalizeUserHandle(selfId) || 'user';
  let liveInSummary = 0;
  let liveSelfInSummary = 0;
  let liveNonSelfInSummary = 0;
  let hasLastLive = false;
  let seen: Set<string> | null = null;
  for (let i = 0; i < replies.length; i++) {
    const r = replies[i]!;
    if (!isCommittedReply(r)) continue;
    if (r.seq > 0 && !sameSeqSpace(r.seq, sTs)) return baseUnread;
    if (replies.length > 1 && r.id) {
      if (!seen) seen = new Set<string>();
      if (seen.has(r.id)) continue;
      seen.add(r.id);
    }
    if (sId !== undefined && r.id === sId) {
      if (coversSeq(cursor, r.seq, r.id)) return baseUnread;
      hasLastLive = true;
    }
    const rTs = r.version === 1 && typeof r.updatedAt === 'number' && r.updatedAt > 0
      ? r.updatedAt
      : (typeof r.createdAt === 'number' && Number.isFinite(r.createdAt) ? r.createdAt : r.seq);
    const isNewer = r.id !== sId && (rTs > sTs || (rTs === sTs && sId !== undefined && r.id > sId));
    if (!isNewer) {
      liveInSummary++;
      if (isSelfReplyAuthor(r, selfLower)) liveSelfInSummary++;
      else liveNonSelfInSummary++;
    }
  }

  const missing = summary.count - liveInSummary;
  if (missing <= 0) return baseUnread;

  const authors = summary.authors;
  const completeAuthors = authors.length > 0 && (authors.length < 3 || authors.length >= summary.count);
  let hasSelfAuthor = false;
  let nonSelfAuthors = 0;
  for (let i = 0; i < authors.length; i++) {
    if (isSelfReplyAuthor({ author: authors[i]! }, selfLower)) hasSelfAuthor = true;
    else nonSelfAuthors++;
  }
  if (entries) {
    for (let i = 0; i < entries.length; i++) {
      const e = entries[i]!;
      if (e.seq > 0 && !sameSeqSpace(e.seq, sTs)) return baseUnread;
      if (!hasSelfAuthor && isSelfReplyAuthor({ author: e.author }, selfLower)) hasSelfAuthor = true;
    }
  }
  if (completeAuthors && nonSelfAuthors === 0) return baseUnread;
  if (hasSelfAuthor && liveSelfInSummary === 0 && missing === 1) return baseUnread;

  const allAfterCursor = typeof rootSeq === 'number' && Number.isFinite(rootSeq) && rootSeq > cursor.s;
  if (allAfterCursor && completeAuthors && !hasSelfAuthor) return Math.max(baseUnread, liveUnread + missing);
  if (allAfterCursor && nonSelfAuthors > liveNonSelfInSummary) {
    return Math.max(baseUnread, liveUnread + Math.min(missing, nonSelfAuthors - liveNonSelfInSummary));
  }
  return hasEntries || hasLastLive ? baseUnread : liveUnread + 1;
}

function summaryMarker(sum: ReplySummary, refSeq: number): ThreadReadMessage | null {
  const sTs = sum.lastReplyAt;
  if (sTs === null || !Number.isFinite(sTs) || sTs < 0 || !sameSeqSpace(refSeq, sTs)) return null;
  return readMarker(sum.lastReplyId || '', sTs);
}

/** Advances `store` for `rootId`, also covering a cached `/api/feed` summary's edge commit timestamp when read. */
export function markThreadReadWithSummary(
  bus: object,
  store: ThreadReadStore,
  rootId: string,
  replies: readonly ThreadReadMessage[],
): boolean {
  const sum = unreadCacheByBus.get(bus)?.summaries.get(rootId)?.summary;
  if (sum && sum.lastReplyAt !== null && sum.lastReplyId) {
    const hit = replies.find((r) => isCommittedReply(r) && r.id === sum.lastReplyId);
    if (hit && sum.lastReplyAt >= hit.seq) {
      const mk = summaryMarker(sum, hit.seq);
      if (mk) return store.markThreadRead(rootId, [...replies, mk]);
    }
  }
  return store.markThreadRead(rootId, replies);
}

/** Marks `replySummaries` and skewed replies at/above `headSeq` read per-thread (avoiding `base > headSeq` reset on reload). */
export function markSummariesRead(
  bus: object,
  store: ThreadReadStore,
  headSeq: number,
  summaries?: ReadonlyMap<string, ReplySummary>,
  messagesById?: ReadonlyMap<string, ThreadReadMessage & { readonly rootId?: string | null }>,
): void {
  const markOne = (rootId: string, sum: ReplySummary): void => {
    if (sum.lastReplyAt === null || sum.lastReplyAt < headSeq) return;
    const mk = summaryMarker(sum, headSeq);
    if (mk) store.markThreadRead(rootId, [mk]);
  };
  if (summaries) for (const [rootId, sum] of summaries) markOne(rootId, sum);
  const cached = unreadCacheByBus.get(bus)?.summaries;
  if (cached) for (const [rootId, entry] of cached) markOne(rootId, entry.summary);
  if (messagesById) {
    for (const msg of messagesById.values()) {
      const rid = msg.rootId;
      if (!rid || rid === msg.id || !isCommittedReply(msg)) continue;
      const cs = commitSeqOf(msg);
      if (cs >= headSeq && cs > msg.seq) store.markThreadRead(rid, [readMarker(msg.id, cs)]);
    }
  }
}

/** Minimal message shape required for per-channel unread activity tracking. */
export type UnreadActivityMessage = ThreadReadMessage & Pick<GraphMessage, 'tags' | 'channel' | 'about' | 'rootId'> & {
  readonly replyCount?: number;
};

export interface UnreadTrackerSnapshot<M extends UnreadActivityMessage = UnreadActivityMessage> {
  readonly messagesById: ReadonlyMap<string, M>;
  readonly headSeq: number;
  readonly complete: boolean;
  readonly watermark: number | null;
  readonly selfId: string;
  readonly replySummaries?: ReadonlyMap<string, ReplySummary>;
  readonly workNodes?: readonly NodeRecord[];
}

export interface UnreadTrackerOptions<S extends UnreadTrackerSnapshot> {
  readonly classify: (msg: UnreadActivityMessage, snapshot: S, fallbackRootChannel?: string) => string;
  readonly threadRead?: ThreadReadStore;
  readonly bus?: object;
}

/** Creates a per-channel unread tracker; when `threadRead`/`bus` is provided, thread replies roll up via `ThreadReadStore` + `replySummaries`. */
export function createChannelUnreadTrackerCore<S extends UnreadTrackerSnapshot>(
  opts: UnreadTrackerOptions<S>,
): {
  update(snapshot: S, visible: readonly { readonly id: string }[], activeChannel: string, inChat: boolean): ReadonlyMap<string, number>;
  markChannelRead(snapshot: S, visible: readonly { readonly id: string }[], channelId: string): ReadonlyMap<string, number>;
} {
  const threadRead = opts.threadRead ?? (opts.bus ? acquireThreadReadStore(opts.bus) : undefined);
  const localCache: BusUnreadCache | null = threadRead && !opts.bus
    ? { sid: 'default', summaries: new Map(), rootChannels: new Map(), counts: signal(EMPTY_UNREAD_MAP) }
    : null;
  const cacheFor = (sid?: string): BusUnreadCache | null => {
    if (opts.bus) return getBusUnreadCache(opts.bus, sid);
    if (!localCache) return null;
    if (sid && localCache.sid !== sid) {
      localCache.sid = sid;
      localCache.summaries.clear();
      localCache.rootChannels.clear();
    }
    return localCache;
  };
  const fallbackRootCh = (cache: BusUnreadCache | null, rootId: string): string | undefined =>
    cache?.rootChannels.get(rootId) ?? (opts.bus ? lookupHydratedThreadChannel(opts.bus, rootId) : undefined);

  let hydrated = false;
  let baselineSeq = 0;
  let baselineHeadIds = new Set<string>();
  let wmFloor = -Infinity;
  let lastWatermark: number | null = null;
  let lastScopeCh = '';
  const seenByChannel = new Map<string, number>();
  const seenHeadIdsByChannel = new Map<string, Set<string>>();

  const update = (
    snapshot: S,
    visible: readonly { readonly id: string }[],
    activeChannel: string,
    inChat: boolean,
  ): ReadonlyMap<string, number> => {
    if (visible.length === 0) return EMPTY_UNREAD_MAP;
    const wm = finWm(snapshot.watermark);
    if (!hydrated) {
      if (!snapshot.complete && wm === null) return EMPTY_UNREAD_MAP;
      hydrated = true;
      baselineSeq = wm ?? snapshot.headSeq;
      lastWatermark = wm;
      if (wm !== null) {
        wmFloor = wm;
      } else {
        baselineHeadIds = new Set<string>();
        for (const msg of snapshot.messagesById.values()) {
          if (!msg.pending && msg.status !== 'failed' && msg.seq === baselineSeq) baselineHeadIds.add(msg.id);
        }
      }
    } else if (wm !== null) {
      if (lastWatermark === null || wm > lastWatermark) {
        if (wm > wmFloor) wmFloor = wm;
        if (wm > baselineSeq) {
          baselineSeq = wm;
          baselineHeadIds = new Set<string>();
        }
        for (const [id, seq] of seenByChannel) {
          if (seq < wm) {
            seenByChannel.set(id, wm);
            seenHeadIdsByChannel.delete(id);
          }
        }
      }
      lastWatermark = wm;
    }

    const visibleIds = new Set<string>();
    for (const c of visible) visibleIds.add(c.id);
    if (seenByChannel.size > MAX_SEEN_CHANNELS) {
      for (const id of seenByChannel.keys()) {
        if (!visibleIds.has(id)) {
          seenByChannel.delete(id);
          seenHeadIdsByChannel.delete(id);
        }
      }
    }

    const trState = threadRead?.state.peek() ?? null;
    const cache = threadRead ? cacheFor(trState?.sid) : null;
    const pinned = threadRead?.pinnedThread.peek() ?? '';
    const counts = new Map<string, number>();
    const wp = resolveBusWaiting(opts.bus, snapshot.messagesById, snapshot.selfId, snapshot.replySummaries, snapshot.workNodes, false);
    const vids = wp.viewerIds;
    const repliesByCh = threadRead ? new Map<string, Map<string, UnreadActivityMessage[]>>() : null;
    const selfLower = normalizeUserHandle(snapshot.selfId) || 'user';
    const trackActive = inChat && visibleIds.has(activeChannel);
    let activeMax = seenByChannel.get(activeChannel) ?? baselineSeq;
    let activeHeadIds = trackActive
      ? (seenHeadIdsByChannel.get(activeChannel) ?? new Set<string>(activeMax === baselineSeq ? baselineHeadIds : []))
      : null;

    for (const msg of snapshot.messagesById.values()) {
      if (msg.pending || msg.status === 'failed') continue;
      const isReply = Boolean(msg.rootId && msg.rootId !== msg.id);
      if (repliesByCh && isReply) {
        const rootId = msg.rootId!;
        if (rootId === pinned) continue;
        const ch = opts.classify(msg, snapshot, fallbackRootCh(cache, rootId));
        if (visibleIds.has(ch)) pushReply(repliesByCh, ch, rootId, msg);
        continue;
      }
      const ch = opts.classify(msg, snapshot);
      if (cache && !isReply) setBounded(cache.rootChannels, msg.id, ch, MAX_CACHED_ROOT_CHANNELS);
      if (!visibleIds.has(ch)) continue;
      if (trackActive && ch === activeChannel) {
        if (msg.seq > activeMax) {
          activeMax = msg.seq;
          activeHeadIds = new Set<string>([msg.id]);
        } else if (msg.seq === activeMax && activeHeadIds) {
          activeHeadIds.add(msg.id);
        }
        continue;
      }
      if (isSelfReplyAuthor(msg, selfLower) || (!isReply && isRootReadByThread(msg, threadRead))) continue;
      const seen = seenByChannel.get(ch) ?? baselineSeq;
      if (msg.seq > seen) {
        addUnreadMessage(counts, ch, msg, snapshot.selfId, vids);
      } else if (msg.seq === seen && seen > wmFloor) {
        const headIds = seenHeadIdsByChannel.get(ch) ?? (seen === baselineSeq ? baselineHeadIds : undefined);
        if (!headIds?.has('') && !headIds?.has(msg.id)) addUnreadMessage(counts, ch, msg, snapshot.selfId, vids);
      }
    }
    if (trackActive) {
      seenByChannel.set(activeChannel, activeMax);
      if (activeHeadIds) seenHeadIdsByChannel.set(activeChannel, activeHeadIds);
    }

    if (activeChannel) lastScopeCh = activeChannel;
    if (threadRead && repliesByCh && cache) {
      syncSummariesCache(snapshot, cache, activeChannel, opts.bus, opts.classify);
      tallyThreadUnread(counts, repliesByCh, cache, snapshot, threadRead, wm, pinned, visibleIds, vids);
    }
    return tallyChannelWaiting(counts, wp, snapshot, cache, opts.bus, activeChannel, visibleIds, opts.classify);
  };

  const markChannelRead = (
    snapshot: S,
    visible: readonly { readonly id: string }[],
    channelId: string,
  ): ReadonlyMap<string, number> => {
    const scopeCh = lastScopeCh || channelId;
    if (!hydrated) {
      update(snapshot, visible, scopeCh, false);
      if (!hydrated) return EMPTY_UNREAD_MAP;
    }
    const cache = threadRead ? cacheFor(threadRead.state.peek()?.sid) : null;
    if (cache) syncSummariesCache(snapshot, cache, scopeCh, opts.bus, opts.classify);
    const head = collectChannelReadHead(snapshot, cache, threadRead?.state.peek()?.b ?? snapshot.headSeq);
    if (head.length > 0) {
      const hs = head[0]!.seq;
      const prev = seenByChannel.get(channelId) ?? baselineSeq;
      if (hs >= prev) {
        const ids = hs === prev
          ? (seenHeadIdsByChannel.get(channelId) ?? new Set<string>(prev === baselineSeq ? baselineHeadIds : []))
          : new Set<string>();
        for (const m of head) ids.add(m.id);
        for (const m of snapshot.messagesById.values()) if (isCommittedReply(m) && m.seq === hs && m.id) ids.add(m.id);
        seenByChannel.set(channelId, hs);
        seenHeadIdsByChannel.set(channelId, ids);
      }
      threadRead?.markChannelRead(channelId, head);
    }
    return update(snapshot, visible, scopeCh, false);
  };

  return { update, markChannelRead };
}
