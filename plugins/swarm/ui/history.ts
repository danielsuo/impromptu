// Cursor-based older-message history client & scope-isolated pager over GET /api/feed.
// Bridges StoreRead::Nodes' fixed initial window (no cursor) with immutable (before_ts, before_id)
// node_tag_index pagination while keeping live SSE edits/deletes authoritative and zero cross-scope leaks.

import type { JsonObject } from '@imp/core/mount.js';
import { type ReadonlySignal, batch, signal } from '@imp/core/reactive.js';
import type { EdgeRecord, Handle, NodeRecord } from '@imp/core/state.js';

export interface FeedCursor {
  readonly beforeTs: number;
  readonly beforeId: string;
}

export type HistoryScope =
  | { readonly kind: 'channel'; readonly channel: string; readonly storeId?: string }
  | { readonly kind: 'thread'; readonly threadRootId: string; readonly storeId?: string };

export interface HistoryPageRequest {
  readonly scope: HistoryScope;
  readonly cursor: FeedCursor | null;
  readonly limit: number;
  readonly signal: AbortSignal;
}

export interface HistoryPageResult {
  readonly root: NodeRecord | null;
  readonly items: readonly NodeRecord[];
  readonly edges: readonly EdgeRecord[];
  readonly hasMore: boolean;
  readonly nextCursor: FeedCursor | null;
  readonly notFound?: boolean;
  readonly rootId?: string;
  readonly channel?: string;
}

export interface SwarmHistoryApiClient {
  fetchPage(req: HistoryPageRequest): Promise<HistoryPageResult>;
}

export interface HistorySnapshot {
  readonly scopeKey: string;
  readonly nodes: readonly NodeRecord[];
  readonly edges: readonly EdgeRecord[];
  readonly cursor: FeedCursor | null;
  /** `null` before the first `/api/feed` response for this scope; boolean once known. */
  readonly hasMore: boolean | null;
  readonly fetched: boolean;
  readonly loading: boolean;
  readonly error: boolean;
  readonly notFound: boolean;
  readonly rootId?: string;
  readonly channel?: string;
}

export interface HistoryPagerOptions {
  readonly api?: SwarmHistoryApiClient;
  readonly pageSize?: number;
  /** Max sequential pages fetched in one `loadMore()` call while bridging already-loaded live items. */
  readonly maxBridgePages?: number;
  readonly getKnownNodes?: () => readonly NodeRecord[];
  readonly signal: AbortSignal;
}

export interface HistoryPager {
  readonly state: ReadonlySignal<HistorySnapshot>;
  setScope(scope: HistoryScope | null): void;
  loadMore(): Promise<boolean>;
  reset(): void;
}

export const DEFAULT_HISTORY_PAGE_SIZE = 50;
const DEFAULT_MAX_BRIDGE_PAGES = 6;
const HANDLE_RE = /^(?:human|agent|role|node):/;
const EMPTY_NODES: readonly NodeRecord[] = Object.freeze([]);
const EMPTY_EDGES: readonly EdgeRecord[] = Object.freeze([]);

function isRec(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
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
  return !snap || (!snap.fetched && !snap.loading && !snap.error && snap.hasMore !== false);
}

export function historyScopeKey(scope: HistoryScope | null): string {
  if (!scope) return '';
  const sid = scope.storeId?.trim() ?? '';
  return scope.kind === 'channel'
    ? `ch:${sid}\0${scope.channel.trim()}`
    : `th:${sid}\0${scope.threadRootId.trim()}`;
}

export function parseFeedCursor(raw: unknown): FeedCursor | null {
  if (!isRec(raw)) return null;
  const ts = raw['before_ts'];
  const id = raw['before_id'];
  if (typeof ts !== 'number' || !Number.isFinite(ts)) return null;
  if (typeof id !== 'string' || !id.trim()) return null;
  return Object.freeze({ beforeTs: Math.trunc(ts), beforeId: id.trim() });
}

function sameCursor(a: FeedCursor | null, b: FeedCursor | null): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.beforeTs === b.beforeTs && a.beforeId === b.beforeId;
}

export function parseFeedNode(raw: unknown): NodeRecord | null {
  if (!isRec(raw)) return null;
  const id = typeof raw['id'] === 'string' ? raw['id'] : '';
  if (!id || raw['deleted'] === true) return null;
  const tags = Array.isArray(raw['tags'])
    ? raw['tags'].filter((t): t is string => typeof t === 'string')
    : [];
  const owner = typeof raw['owner'] === 'string' ? raw['owner'] : '';
  const rawBody = isRec(raw['body']) ? (raw['body'] as JsonObject) : {};
  const createdAt = typeof raw['created_at'] === 'number' && Number.isFinite(raw['created_at'])
    ? raw['created_at']
    : null;
  const hasBodyTs = rawBody['created_at'] !== undefined
    || rawBody['createdAt'] !== undefined
    || rawBody['created_ms'] !== undefined
    || rawBody['createdMs'] !== undefined;
  const body: JsonObject = createdAt !== null && !hasBodyTs
    ? { ...rawBody, created_at: createdAt }
    : rawBody;
  const version = typeof raw['version'] === 'number' && Number.isFinite(raw['version'])
    ? raw['version']
    : 1;
  const updatedAt = typeof raw['updated_at'] === 'number' && Number.isFinite(raw['updated_at'])
    ? raw['updated_at']
    : (createdAt ?? 0);
  return { id, tags, owner, body, version, updated_at: updatedAt };
}

function parseFeedEdge(raw: unknown): EdgeRecord | null {
  if (!isRec(raw)) return null;
  const src = typeof raw['src'] === 'string' ? raw['src'] : '';
  const dst = typeof raw['dst'] === 'string' ? raw['dst'] : '';
  if (!src || !dst || !HANDLE_RE.test(dst)) return null;
  const kind = typeof raw['kind'] === 'string' ? raw['kind'] : '';
  const createdAt = typeof raw['created_at'] === 'number' && Number.isFinite(raw['created_at'])
    ? raw['created_at']
    : 0;
  return { src, dst: dst as Handle, kind, created_at: createdAt };
}

export function buildFeedPageUrl(
  scope: HistoryScope,
  cursor: FeedCursor | null,
  limit: number,
): string {
  const sp = new URLSearchParams();
  const sid = scope.storeId?.trim();
  if (sid) sp.set('store_id', sid);
  if (scope.kind === 'channel') sp.set('channel', scope.channel);
  else sp.set('thread_root_id', scope.threadRootId);
  sp.set('limit', String(Math.max(1, Math.min(100, Math.trunc(limit)))));
  if (cursor) {
    sp.set('before_ts', String(cursor.beforeTs));
    sp.set('before_id', cursor.beforeId);
  }
  return `/api/feed?${sp.toString()}`;
}

export function createHttpHistoryApi(opts: { readonly fetchFn?: typeof fetch } = {}): SwarmHistoryApiClient {
  return {
    async fetchPage(req: HistoryPageRequest): Promise<HistoryPageResult> {
      const fn = opts.fetchFn ?? globalThis.fetch;
      if (typeof fn !== 'function') throw new Error('fetch unavailable');
      const res = await fn(buildFeedPageUrl(req.scope, req.cursor, req.limit), {
        method: 'GET',
        credentials: 'same-origin',
        cache: 'no-store',
        headers: { accept: 'application/json' },
        signal: req.signal,
      });
      if (res.status === 404 && req.scope.kind === 'thread') {
        return { root: null, items: EMPTY_NODES, edges: EMPTY_EDGES, hasMore: false, nextCursor: null, notFound: true };
      }
      if (!res.ok) throw new Error(`GET /api/feed failed (${res.status})`);
      const data: unknown = await res.json();
      if (!isRec(data)) throw new Error('Invalid /api/feed payload');
      const rawList = req.scope.kind === 'channel' ? data['posts'] : data['replies'];
      const items: NodeRecord[] = [];
      if (Array.isArray(rawList)) {
        for (const r of rawList) {
          const n = parseFeedNode(r);
          if (n) items.push(n);
        }
      }
      const root = req.scope.kind === 'thread' ? parseFeedNode(data['root']) : null;
      const rawRootId = typeof data['thread_root_id'] === 'string' ? data['thread_root_id'].trim() : '';
      const rootId = rawRootId || root?.id;
      const rawChannel = typeof data['channel'] === 'string' ? data['channel'].trim() : '';
      const edges: EdgeRecord[] = [];
      if (Array.isArray(data['edges'])) {
        for (const r of data['edges']) {
          const e = parseFeedEdge(r);
          if (e) edges.push(e);
        }
      }
      const nextCursor = parseFeedCursor(data['next_cursor']);
      const hasMore = data['has_more'] === true && nextCursor !== null;
      return {
        root,
        items,
        edges,
        hasMore,
        nextCursor: hasMore ? nextCursor : null,
        ...(rootId ? { rootId } : {}),
        ...(rawChannel ? { channel: rawChannel } : {}),
      };
    },
  };
}

function emptySnapshot(scopeKey: string): HistorySnapshot {
  return Object.freeze({
    scopeKey,
    nodes: EMPTY_NODES,
    edges: EMPTY_EDGES,
    cursor: null,
    hasMore: null,
    fetched: false,
    loading: false,
    error: false,
    notFound: false,
  });
}

function isAbortError(err: unknown): boolean {
  return (err instanceof Error || isRec(err)) && (err as { name?: unknown }).name === 'AbortError';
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

/**
 * Merges paged older nodes with live Store query nodes (deduplicating by `id`, keeping the higher
 * `version`, and preferring `live` on version ties so concurrent SSE updates always win).
 */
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
  for (const e of live) {
    const k = `${e.src}\0${e.kind}\0${e.dst}`;
    if (!seen.has(k)) { seen.add(k); out.push(e); }
  }
  for (const e of paged) {
    const k = `${e.src}\0${e.kind}\0${e.dst}`;
    if (!seen.has(k)) { seen.add(k); out.push(e); }
  }
  return out;
}

/**
 * Scope-isolated older-history pager with single-flight dedup, `AbortController` cancellation on
 * channel/thread switch or unmount, error recovery, and initial-window overlap bridging.
 */
export function createHistoryPager(opts: HistoryPagerOptions): HistoryPager {
  const api = opts.api ?? createHttpHistoryApi();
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

  const reset = (): void => {
    cancelInflight();
    state.value = emptySnapshot(scopeKey);
  };

  const setScope = (next: HistoryScope | null): void => {
    const nextKey = historyScopeKey(next);
    if (nextKey === scopeKey) return;
    scope = next && nextKey ? next : null;
    scopeKey = scope ? nextKey : '';
    reset();
  };

  opts.signal.addEventListener('abort', cancelInflight, { once: true });

  const loadMore = (): Promise<boolean> => {
    if (opts.signal.aborted || !scope) return Promise.resolve(false);
    if (inflight) return inflight;
    const snap = state.peek();
    if (snap.hasMore === false) return Promise.resolve(false);

    const myGen = gen;
    const myScope = scope;
    const myKey = scopeKey;
    const ac = new AbortController();
    reqAc = ac;
    state.value = Object.freeze({ ...snap, loading: true, error: false });

    const run = (async (): Promise<boolean> => {
      try {
        const liveById = new Map<string, NodeRecord>();
        for (const n of opts.getKnownNodes?.() ?? EMPTY_NODES) liveById.set(n.id, n);
        const nodeMap = new Map<string, NodeRecord>();
        for (const n of snap.nodes) nodeMap.set(n.id, n);
        const edgeMap = new Map<string, EdgeRecord>();
        for (const e of snap.edges) edgeMap.set(`${e.src}\0${e.kind}\0${e.dst}`, e);

        let cursor = snap.cursor;
        let hasMore = true;
        let notFound = false;
        let rootId = snap.rootId;
        let channel = snap.channel;
        let added = 0;
        for (let hop = 0; hop < maxBridge; hop++) {
          const reqLimit = hop > 0 && opts.pageSize === undefined ? 100 : pageSize;
          const page = await awaitWithAbort(
            Promise.resolve().then(() => api.fetchPage({ scope: myScope, cursor, limit: reqLimit, signal: ac.signal })),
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
          if (!rootId && (page.rootId || page.root?.id)) rootId = page.rootId || page.root?.id;
          if (!channel && page.channel) channel = page.channel;
          const ingest = (n: NodeRecord): void => {
            const live = liveById.get(n.id);
            if (live?.deleted) return;
            const prev = nodeMap.get(n.id);
            if (!prev && !live) added += 1;
            const best = live && live.version > n.version ? live : n;
            if (!prev || best.version > prev.version) nodeMap.set(n.id, best);
          };
          if (page.root) ingest(page.root);
          for (const n of page.items) ingest(n);
          for (const e of page.edges) {
            const k = `${e.src}\0${e.kind}\0${e.dst}`;
            if (!edgeMap.has(k)) edgeMap.set(k, e);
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
        batch(() => {
          state.value = Object.freeze({
            scopeKey: myKey,
            nodes: nodeMap.size > 0 ? Object.freeze(Array.from(nodeMap.values())) : EMPTY_NODES,
            edges: edgeMap.size > 0 ? Object.freeze(Array.from(edgeMap.values())) : EMPTY_EDGES,
            cursor,
            hasMore,
            fetched: true,
            loading: false,
            error: false,
            notFound,
            ...(rootId ? { rootId } : {}),
            ...(channel ? { channel } : {}),
          });
        });
        return added > 0;
      } catch (err) {
        if (myGen !== gen || ac.signal.aborted || opts.signal.aborted || isAbortError(err)) return false;
        const cur = state.peek();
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

  return { state, setScope, loadMore, reset };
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
