// Cursor-based older-message history client & scope-isolated pager over GET /api/feed.

import type { ImpClient } from '@imp/core/client.js';
import { type ReadonlySignal, type Signal, batch, computed, effect, signal, untrack } from '@imp/core/reactive.js';
import type { EdgeRecord, JsonValue, NodeRecord } from '@imp/core/state.js';
import type { GraphMessage, ReplySummary } from './graph.js';
import {
  type FeedCursor,
  type HistoryPageResult,
  type HistoryScope,
  type SwarmHistoryApiClient,
  type SwarmOfflineCacheLike,
  canRunInitialBackfill,
  createHttpHistoryApi,
  getSharedOfflineCache,
  historyScopeKey,
  isAbortError,
  isFin,
  isOfflineUncachedErr,
  shouldAutoReadCachedHistory,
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
import { addUnreadMessage, addUnreadReplies, countUnreadSummaryEntries, getUnreadMentions } from './mentions.js';
import { normalizeUserHandle } from './tokens.js';

export {
  type FeedCursor,
  type HistoryPageRequest,
  type HistoryPageResult,
  type HistoryScope,
  type SwarmHistoryApiClient,
  type SwarmOfflineCacheLike,
  bindClientImage,
  buildFeedPageUrl,
  createHttpHistoryApi,
  createOfflineOlderNote,
  getSharedOfflineCache,
  historyScopeKey,
  loadOlderHistory,
  markAttachmentOffline,
  parseFeedCursor,
  parseFeedNode,
  parseReplySummaries,
  scheduleHistoryBackfill,
  setThreadMissingCard,
  shouldAutoReadCachedHistory,
} from './history_cache.js';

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
  readonly isOnline?: () => boolean;
  readonly pageSize?: number;
  /** Max sequential pages fetched in one `loadMore()` call while bridging already-loaded live items. */
  readonly maxBridgePages?: number;
  readonly getKnownNodes?: () => readonly NodeRecord[];
  readonly signal: AbortSignal;
}

export interface HistoryPager {
  readonly api: SwarmHistoryApiClient;
  readonly state: ReadonlySignal<HistorySnapshot>;
  readonly hasCache: boolean;
  setScope(scope: HistoryScope | null): void;
  /** Marks a brand-new scope as authoritatively empty (`hasMore: false`, `fetched: true`) to skip redundant backfill. */
  seedEmpty(scope: HistoryScope): void;
  loadMore(opts?: { readonly cacheOnly?: boolean }): Promise<boolean>;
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

export const EMPTY_HISTORY_DATA: HistoryDataSlice = Object.freeze({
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

/**
 * Resolves one-shot initial channel hydration for `swarm.feed`. Active filters still load page 1
 * (or probe the offline page cache) once so roots outside the bounded live query window and their
 * `reply_summaries` remain filterable, while backward `load-more` stays suppressed while filtered.
 */
export function resolveFeedHydration(inp: FeedHydrationInput): FeedHydrationState {
  const { snap, syncPhase, completeness, hasFilter, freshChannel, channelCount, rowCount } = inp;
  const complete = completeness === 'complete';
  const isOffline = syncPhase === 'offline' || completeness === 'stale-offline';
  const stalled = isOffline || syncPhase === 'error' || syncPhase === 'paused_auth';
  const resolvingChannel = inp.channelResolving && !stalled;
  const short = channelCount < DEFAULT_HISTORY_PAGE_SIZE;
  const wantBackfill = !resolvingChannel && short && (
    shouldAutoFetchHistory(snap, inp.queryHasMore, inp.queryNextCursor, complete, stalled)
    || shouldAutoReadCachedHistory(snap, isOffline, inp.hasCache)
  );
  const hasHist = Boolean(snap?.fetched || snap?.nodes.length);
  const paging = wantBackfill || Boolean(snap?.loading);
  const pagingInit = paging
    && (!stalled || (isOffline && inp.hasCache && !hasHist))
    && ((!hasHist && (freshChannel || rowCount === 0)) || channelCount === 0);
  const knownEmptyScope = Boolean(snap?.fetched && snap.hasMore === false && channelCount === 0);
  const pendingQuery = !stalled && !knownEmptyScope && !hasHist && !complete
    && (inp.totalCount === 0 || (freshChannel && short));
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

function sameCursor(a: FeedCursor | null, b: FeedCursor | null): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.beforeTs === b.beforeTs && a.beforeId === b.beforeId;
}

function sameReplySummary(a: ReplySummary | undefined, b: ReplySummary): boolean {
  if (!a) return false;
  if (
    a.count !== b.count
    || a.lastReplyAt !== b.lastReplyAt
    || a.lastReplyId !== b.lastReplyId
    || Boolean(a.repliesTruncated) !== Boolean(b.repliesTruncated)
  ) return false;
  if (a.authors.length !== b.authors.length) return false;
  for (let i = 0; i < a.authors.length; i++) if (a.authors[i] !== b.authors[i]) return false;
  const ar = a.replies;
  const br = b.replies;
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
    ...(opts.isOnline ? { isOnline: opts.isOnline } : {}),
  });
  const hasCache = (): boolean =>
    opts.cache !== undefined ? opts.cache !== null : (!opts.api && getSharedOfflineCache() !== null);
  const pageSize = Math.max(1, Math.min(100, Math.trunc(opts.pageSize ?? DEFAULT_HISTORY_PAGE_SIZE)));
  const maxBridge = Math.max(1, Math.trunc(opts.maxBridgePages ?? DEFAULT_MAX_BRIDGE_PAGES));
  const state = signal<HistorySnapshot>(emptySnapshot(''));
  let scope: HistoryScope | null = null;
  let scopeKey = '';
  let gen = 0;
  let reqAc: AbortController | null = null;
  let inflight: Promise<boolean> | null = null;

  const cancelInflight = (): void => {
    gen += 1;
    inflight = null;
    if (reqAc) {
      const prev = reqAc;
      reqAc = null;
      prev.abort();
    }
  };

  const seededEmpty = new Set<string>();

  const reset = (): void => {
    cancelInflight();
    if (scopeKey) seededEmpty.delete(scopeKey);
    state.value = emptySnapshot(scopeKey);
  };

  const setScope = (next: HistoryScope | null): void => {
    const nextKey = historyScopeKey(next);
    if (nextKey === scopeKey) return;
    scope = next && nextKey ? next : null;
    scopeKey = scope ? nextKey : '';
    cancelInflight();
    const knownEmpty = Boolean(scopeKey && seededEmpty.delete(scopeKey));
    state.value = emptySnapshot(scopeKey, knownEmpty);
  };

  const seedEmpty = (next: HistoryScope): void => {
    const nextKey = historyScopeKey(next);
    if (!nextKey) return;
    if (nextKey === scopeKey) {
      cancelInflight();
      seededEmpty.delete(nextKey);
      state.value = emptySnapshot(nextKey, true);
      return;
    }
    seededEmpty.add(nextKey);
  };

  opts.signal.addEventListener('abort', cancelInflight, { once: true });

  const applyRevalidated = (myGen: number, myScope: HistoryScope, myKey: string, page: HistoryPageResult): void => {
    if (myGen !== gen || opts.signal.aborted || page.notFound) return;
    if (
      myScope.kind === 'channel'
      && page.channel
      && page.channel.trim().toLowerCase() !== myScope.channel.trim().toLowerCase()
    ) return;
    const cur = state.peek();
    if (cur.scopeKey !== myKey) return;
    const incoming = page.root ? [page.root, ...page.items] : page.items;
    const nextNodes = mergeHistoryNodes(cur.nodes, incoming);
    const nextEdges = mergeHistoryEdges(cur.edges, page.edges);
    const summaryMap = new Map<string, ReplySummary>(cur.replySummaries);
    let sumChanged = false;
    if (page.replySummaries) {
      for (const [id, sum] of page.replySummaries) {
        if (!sameReplySummary(summaryMap.get(id), sum)) { summaryMap.set(id, sum); sumChanged = true; }
      }
    }
    const derivedMap = new Map<string, readonly DerivedWorkRef[]>(cur.derivedGoals ?? []);
    let derChanged = false;
    if (page.derivedGoals) {
      for (const [mid, list] of page.derivedGoals) {
        if (JSON.stringify(derivedMap.get(mid)) !== JSON.stringify(list)) { derivedMap.set(mid, list); derChanged = true; }
      }
    }
    if (nextNodes === cur.nodes && nextEdges === cur.edges && !sumChanged && !derChanged) return;
    state.value = Object.freeze({
      ...cur,
      nodes: nextNodes,
      edges: nextEdges,
      replySummaries: sumChanged ? summaryMap : cur.replySummaries,
      ...(derChanged && derivedMap.size > 0 ? { derivedGoals: derivedMap } : {}),
    });
  };

  const loadMore = (loadOpts?: { readonly cacheOnly?: boolean }): Promise<boolean> => {
    if (opts.signal.aborted || !scope) return Promise.resolve(false);
    if (inflight) return inflight;
    const snap = state.peek();
    if (snap.hasMore === false) return Promise.resolve(false);

    const myGen = gen;
    const myScope = scope;
    const myKey = scopeKey;
    const cacheOnly = loadOpts?.cacheOnly === true;
    const ac = new AbortController();
    reqAc = ac;
    state.value = Object.freeze({ ...snap, loading: true, error: false, offlineUncached: false });

    const run = (async (): Promise<boolean> => {
      try {
        const liveById = new Map<string, NodeRecord>();
        for (const n of opts.getKnownNodes?.() ?? EMPTY_NODES) liveById.set(n.id, n);
        const nodeMap = new Map<string, NodeRecord>();
        for (const n of snap.nodes) nodeMap.set(n.id, n);
        const edgeMap = new Map<string, EdgeRecord>();
        for (const e of snap.edges) edgeMap.set(`${e.src}\0${e.kind}\0${e.dst}`, e);
        const summaryMap = new Map<string, ReplySummary>(snap.replySummaries);
        let nodesChanged = false;
        let edgesChanged = false;
        let summariesChanged = false;

        let cursor = snap.cursor;
        let hasMore = true;
        let notFound = false;
        let rootId = snap.rootId;
        let channel = snap.channel;
        const derivedMap = new Map<string, readonly DerivedWorkRef[]>(snap.derivedGoals ?? []);
        let derivedChanged = false;
        let threadOrigins = snap.threadOrigins;
        let added = 0;
        for (let hop = 0; hop < maxBridge; hop++) {
          const page = await awaitWithAbort(
            Promise.resolve().then(() => api.fetchPage({
              scope: myScope,
              cursor,
              limit: pageSize,
              signal: ac.signal,
              ...(cacheOnly ? { cacheOnly: true } : {}),
              onRevalidated: (fresh) => applyRevalidated(myGen, myScope, myKey, fresh),
            })),
            ac.signal,
          );
          if (!page || myGen !== gen || ac.signal.aborted || opts.signal.aborted) return false;
          for (const n of opts.getKnownNodes?.() ?? EMPTY_NODES) liveById.set(n.id, n);
          if (page.notFound) {
            notFound = true;
            hasMore = false;
            cursor = null;
            break;
          }
          if (
            myScope.kind === 'channel'
            && page.channel
            && page.channel.trim().toLowerCase() !== myScope.channel.trim().toLowerCase()
          ) {
            // Server fell back an unrecognized/unpropagated channel (e.g. to `main`); never ingest its posts.
            hasMore = false;
            cursor = null;
            break;
          }
          if (!rootId && (page.rootId || page.root?.id)) rootId = page.rootId || page.root?.id;
          if (!channel && page.channel) channel = page.channel;
          const ingest = (n: NodeRecord): void => {
            const live = liveById.get(n.id);
            if (live?.deleted) return;
            const prev = nodeMap.get(n.id);
            if (!prev && !live) added += 1;
            const best = live && live.version > n.version ? live : n;
            if (!prev || best.version > prev.version) {
              nodeMap.set(n.id, best);
              nodesChanged = true;
            }
          };
          if (page.root) ingest(page.root);
          for (const n of page.items) ingest(n);
          for (const e of page.edges) {
            const k = `${e.src}\0${e.kind}\0${e.dst}`;
            if (!edgeMap.has(k)) {
              edgeMap.set(k, e);
              edgesChanged = true;
            }
          }
          if (page.replySummaries) {
            for (const [id, sum] of page.replySummaries) {
              if (!sameReplySummary(summaryMap.get(id), sum)) {
                summaryMap.set(id, sum);
                summariesChanged = true;
              }
            }
          }
          if (page.derivedGoals && page.derivedGoals.size > 0) {
            for (const [mid, list] of page.derivedGoals) {
              const prev = derivedMap.get(mid);
              if (prev !== list && JSON.stringify(prev) !== JSON.stringify(list)) {
                derivedMap.set(mid, list);
                derivedChanged = true;
              }
            }
          }
          if (page.threadOrigins !== undefined && JSON.stringify(threadOrigins) !== JSON.stringify(page.threadOrigins)) {
            threadOrigins = page.threadOrigins;
          }
          const nextCur = page.hasMore ? page.nextCursor : null;
          if (!nextCur || sameCursor(cursor, nextCur)) {
            hasMore = false;
            cursor = null;
            break;
          }
          cursor = nextCur;
          hasMore = true;
          if (added > 0) break;
        }

        if (myGen !== gen || ac.signal.aborted || opts.signal.aborted) return false;
        const nextNodes = nodesChanged
          ? (nodeMap.size > 0 ? Object.freeze(Array.from(nodeMap.values())) : EMPTY_NODES)
          : snap.nodes;
        const nextEdges = edgesChanged
          ? (edgeMap.size > 0 ? Object.freeze(Array.from(edgeMap.values())) : EMPTY_EDGES)
          : snap.edges;
        const nextSummaries = summariesChanged
          ? (summaryMap.size > 0 ? summaryMap : EMPTY_REPLY_SUMMARIES)
          : snap.replySummaries;
        const nextDerived = derivedChanged
          ? (derivedMap.size > 0 ? derivedMap : undefined)
          : snap.derivedGoals;
        batch(() => {
          state.value = Object.freeze({
            scopeKey: myKey,
            nodes: nextNodes,
            edges: nextEdges,
            replySummaries: nextSummaries,
            cursor,
            hasMore,
            fetched: true,
            loading: false,
            error: false,
            notFound,
            ...(rootId ? { rootId } : {}),
            ...(channel ? { channel } : {}),
            ...(nextDerived && nextDerived.size > 0 ? { derivedGoals: nextDerived } : {}),
            ...(threadOrigins && threadOrigins.length > 0 ? { threadOrigins } : {}),
          });
        });
        return added > 0;
      } catch (err) {
        if (myGen !== gen || ac.signal.aborted || opts.signal.aborted || isAbortError(err)) return false;
        const cur = state.peek();
        if (isOfflineUncachedErr(err)) {
          state.value = Object.freeze({ ...cur, loading: false, error: false, offlineUncached: true });
          return false;
        }
        state.value = Object.freeze({ ...cur, loading: false, error: true });
        throw err;
      } finally {
        if (myGen === gen) {
          inflight = null;
          reqAc = null;
        }
      }
    })();

    inflight = run;
    return run;
  };

  return { api, state, get hasCache() { return hasCache(); }, setScope, seedEmpty, loadMore, reset };
}

interface HydratedThreadCache {
  readonly nodes: Map<string, NodeRecord>;
  readonly channels: Map<string, string>;
}

const MAX_HYDRATED_NODES = 512;
const MAX_HYDRATED_CHANNELS = 128;
const hydratedByBus = new WeakMap<object, HydratedThreadCache>();

/** Caches remotely hydrated thread nodes and resolved channel on the shared swarm bus. */
export function recordHydratedThread(
  bus: object,
  requestedId: string,
  rootId: string,
  channel: string,
  nodes: readonly NodeRecord[],
): void {
  let cache = hydratedByBus.get(bus);
  if (!cache) {
    cache = { nodes: new Map(), channels: new Map() };
    hydratedByBus.set(bus, cache);
  }
  if (cache.nodes.size > MAX_HYDRATED_NODES) cache.nodes.clear();
  for (const n of nodes) cache.nodes.set(n.id, n);
  if (cache.channels.size > MAX_HYDRATED_CHANNELS) cache.channels.clear();
  if (rootId) cache.channels.set(rootId, channel);
  if (requestedId && requestedId !== rootId) cache.channels.set(requestedId, channel);
}

/** Looks up a previously hydrated thread node outside the default Store query window. */
export function lookupHydratedNode(bus: object, id: string): NodeRecord | undefined {
  return hydratedByBus.get(bus)?.nodes.get(id);
}

/** Looks up the owning channel for a previously hydrated thread ID. */
export function lookupHydratedThreadChannel(bus: object, id: string): string | undefined {
  return hydratedByBus.get(bus)?.channels.get(id);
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
      const seedIn = {
        storeId: getStoreId(),
        messagesById: snapshot.messagesById,
        headSeq: snapshot.headSeq,
        complete: true,
        watermark: wm,
      };
      channelStore.seed(seedIn);
      threadStore.seed(seedIn);
      ready = true;
      return true;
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
        addUnreadMessage(counts, cls.ch, msg, snapshot.selfId);
      }

      if (trackActive && activeRoots.length > 0) {
        channelStore.markThreadRead(activeChannel, activeRoots);
      }

      if (activeChannel) lastScopeCh = activeChannel;
      syncSummariesCache(snapshot, cache, activeChannel, bus, classifyCh);
      tallyThreadUnread(counts, repliesByCh, cache, snapshot, threadStore, wm, pinnedThread, visibleIds);
      return counts.size > 0 ? counts : EMPTY_UNREAD_MAP;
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
      return EMPTY_UNREAD_MAP;
    },
    subscribe(onChange, sig) {
      if (sig.aborted) return;
      let init = false;
      effect(() => {
        void channelStore.state.value;
        void threadStore.state.value;
        void threadStore.pinnedThread.value;
        if (!init) { init = true; return; }
        if (!mutating && !sig.aborted) untrack(onChange);
      }, { signal: sig });
    },
  };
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
): void {
  for (const [ch, byRoot] of repliesByCh) {
    for (const [rootId, bucket] of byRoot) {
      const entry = cache.summaries.get(rootId);
      const sum = entry && entry.channel === ch ? entry.summary : undefined;
      const rootSeq = snapshot.messagesById.get(rootId)?.seq ?? entry?.rootSeq;
      const cur = store.cursorFor(rootId, wm, ch);
      const n = countThreadUnread(bucket, cur, snapshot.selfId, sum, rootSeq);
      addUnreadReplies(counts, ch, n, bucket, cur, snapshot.selfId, sum);
    }
  }
  for (const [rootId, entry] of cache.summaries) {
    if (rootId === pinned || !visibleIds.has(entry.channel)) continue;
    if (repliesByCh.get(entry.channel)?.has(rootId)) continue;
    const cur = store.cursorFor(rootId, wm, entry.channel);
    const n = countThreadUnread(EMPTY_REPLIES, cur, snapshot.selfId, entry.summary, entry.rootSeq);
    addUnreadReplies(counts, entry.channel, n, EMPTY_REPLIES, cur, snapshot.selfId, entry.summary);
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
      // Keep cached summaries for other channels while `history` is scoped away from them.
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

const coversSeq = (c: ThreadReadCursor, seq: number, id?: string): boolean =>
  seq < c.s || (seq === c.s && Boolean(c.f || (id ? c.h?.includes(id) : true)));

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

const sameSeqSpace = (a: number, b: number): boolean =>
  a === 0 || b === 0 || (a >= UNREAD_MONOTONIC_SEQ_MAX) === (b >= UNREAD_MONOTONIC_SEQ_MAX);

const isCommittedReply = (r: ThreadReadMessage): boolean =>
  !r.pending && r.status !== 'failed' && isFin(r.seq) && r.seq >= 0;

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
  // `cursor.h` also absorbs the few-ms skew between `body.created_at` and server edge `created_at`.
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
        addUnreadMessage(counts, ch, msg, snapshot.selfId);
      } else if (msg.seq === seen && seen > wmFloor) {
        const headIds = seenHeadIdsByChannel.get(ch) ?? (seen === baselineSeq ? baselineHeadIds : undefined);
        if (!headIds?.has('') && !headIds?.has(msg.id)) addUnreadMessage(counts, ch, msg, snapshot.selfId);
      }
    }
    if (trackActive) {
      seenByChannel.set(activeChannel, activeMax);
      if (activeHeadIds) seenHeadIdsByChannel.set(activeChannel, activeHeadIds);
    }

    if (activeChannel) lastScopeCh = activeChannel;
    if (threadRead && repliesByCh && cache) {
      syncSummariesCache(snapshot, cache, activeChannel, opts.bus, opts.classify);
      tallyThreadUnread(counts, repliesByCh, cache, snapshot, threadRead, wm, pinned, visibleIds);
    }
    return counts.size > 0 ? counts : EMPTY_UNREAD_MAP;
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
