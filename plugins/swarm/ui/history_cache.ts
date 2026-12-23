// Read-through /api/feed HTTP client, payload parsers, offline helpers & blob image binding (specs/offline.md §4.2-§4.3).

import { type ImpClient, createImpClient, getDefaultImpClient } from '@imp/core/client.js';
import type { JsonObject } from '@imp/core/mount.js';
import type { EdgeRecord, Handle, JsonValue, NodeRecord } from '@imp/core/state.js';
import type { ReplySummary } from './graph.js';
import {
  type DerivedWorkRef,
  type OriginMessageRef,
  parseDerivedGoalsMap,
  parseOriginMessages,
} from './provenance.js';
import { attachNodeWaiting } from './waiting.js';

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
  readonly cacheOnly?: boolean;
  readonly bypassCache?: boolean;
  readonly onRevalidated?: (page: HistoryPageResult) => void;
}

export interface HistoryPageResult {
  readonly root: NodeRecord | null;
  readonly items: readonly NodeRecord[];
  readonly edges: readonly EdgeRecord[];
  readonly replySummaries?: ReadonlyMap<string, ReplySummary>;
  readonly hasMore: boolean;
  readonly nextCursor: FeedCursor | null;
  readonly notFound?: boolean;
  readonly rootId?: string;
  readonly channel?: string;
  readonly derivedGoals?: ReadonlyMap<string, readonly DerivedWorkRef[]>;
  readonly threadOrigins?: readonly OriginMessageRef[];
  readonly headTs?: number;
}

export interface SwarmHistoryApiClient {
  fetchPage(req: HistoryPageRequest): Promise<HistoryPageResult>;
}

/** Minimal structural contract for the Workbench-published offline cache (`specs/offline.md` §4.2). */
export interface SwarmOfflineCacheLike {
  getPage<T = JsonValue>(key: string): Promise<{ readonly payload: T; readonly stale?: boolean } | null>;
  putPage(input: {
    readonly key: string;
    readonly scopeKey: string;
    readonly kind: 'feed' | 'thread' | 'tasks' | 'snap';
    readonly payload: JsonValue;
    readonly pinned?: 0 | 1;
    readonly stale?: boolean;
  }): Promise<boolean>;
  acquireBlobUrl(
    blobId: string,
    opts?: { readonly signal?: AbortSignal; readonly filename?: string },
  ): Promise<{ readonly url: string; readonly safeInline: boolean; release(): void }>;
}

const HANDLE_RE = /^(?:human|agent|role|node):/;
const OFFLINE_CACHE_KEY = Symbol.for('imp.offlineCache.v1');
const SHA256_HEX_RE = /^[0-9a-f]{64}$/;
const EMPTY_NODES: readonly NodeRecord[] = Object.freeze([]);
const EMPTY_EDGES: readonly EdgeRecord[] = Object.freeze([]);
const EMPTY_REPLY_SUMMARIES: ReadonlyMap<string, ReplySummary> = new Map();

function isRec(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

export const isFin = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);

export function isAbortError(err: unknown): boolean {
  return (err instanceof Error || isRec(err)) && (err as { name?: unknown }).name === 'AbortError';
}

export function isOfflineUncachedErr(err: unknown): boolean {
  return (err instanceof Error || isRec(err)) && (err as { code?: unknown }).code === 'E_OFFLINE_UNCACHED';
}

function offlineUncachedErr(): Error & { code: string } {
  return Object.assign(new Error('Unavailable offline'), { code: 'E_OFFLINE_UNCACHED' });
}

export function getSharedOfflineCache(): SwarmOfflineCacheLike | null {
  const raw = (globalThis as Record<symbol, unknown>)[OFFLINE_CACHE_KEY];
  if (!raw || typeof raw !== 'object') return null;
  const c = raw as Partial<SwarmOfflineCacheLike>;
  return typeof c.getPage === 'function' && typeof c.putPage === 'function' && typeof c.acquireBlobUrl === 'function'
    ? (c as SwarmOfflineCacheLike)
    : null;
}

export function historyScopeKey(scope: HistoryScope | null): string {
  if (!scope) return '';
  const sid = scope.storeId?.trim() ?? '';
  return scope.kind === 'channel'
    ? `ch:${sid}\0${scope.channel.trim()}`
    : `th:${sid}\0${scope.threadRootId.trim()}`;
}

/** Returns true when offline and the active scope has not yet probed the local IndexedDB page cache. */
export function shouldAutoReadCachedHistory(
  snap: {
    readonly fetched: boolean;
    readonly loading: boolean;
    readonly error: boolean;
    readonly offlineUncached?: boolean;
    readonly hasMore: boolean | null;
  } | null,
  offline: boolean,
  hasCache: boolean,
): boolean {
  if (!offline || !hasCache) return false;
  return !snap || (!snap.fetched && !snap.loading && !snap.error && !snap.offlineUncached && snap.hasMore !== false);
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

/** Schedules a scope-guarded microtask history backfill (cache-only when offline). */
export function scheduleHistoryBackfill(
  history: {
    readonly state: { peek(): { readonly scopeKey: string } };
    loadMore(opts?: { readonly cacheOnly?: boolean }): Promise<boolean>;
  },
  scope: HistoryScope | null,
  offline: boolean,
  sig: AbortSignal,
): void {
  const wantKey = historyScopeKey(scope);
  queueMicrotask(() => {
    if (!sig.aborted && history.state.peek().scopeKey === wantKey) {
      void history.loadMore(offline ? { cacheOnly: true } : undefined).catch(() => undefined);
    }
  });
}

export function parseFeedCursor(raw: unknown): FeedCursor | null {
  if (!isRec(raw)) return null;
  const ts = raw['before_ts'];
  const id = raw['before_id'];
  if (!isFin(ts)) return null;
  if (typeof id !== 'string' || !id.trim()) return null;
  return Object.freeze({ beforeTs: Math.trunc(ts), beforeId: id.trim() });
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
  const createdAt = isFin(raw['created_at']) ? raw['created_at'] : null;
  const hasBodyTs = rawBody['created_at'] !== undefined
    || rawBody['createdAt'] !== undefined
    || rawBody['created_ms'] !== undefined
    || rawBody['createdMs'] !== undefined;
  const body: JsonObject = createdAt !== null && !hasBodyTs
    ? { ...rawBody, created_at: createdAt }
    : rawBody;
  const version = isFin(raw['version']) ? raw['version'] : 1;
  const updatedAt = isFin(raw['updated_at']) ? raw['updated_at'] : (createdAt ?? 0);
  const node: NodeRecord = { id, tags, owner, body, version, updated_at: updatedAt };
  return Array.isArray(raw['waiting_on']) ? attachNodeWaiting(node, raw['waiting_on']) : node;
}

function parseFeedEdge(raw: unknown): EdgeRecord | null {
  if (!isRec(raw)) return null;
  const src = typeof raw['src'] === 'string' ? raw['src'] : '';
  const dst = typeof raw['dst'] === 'string' ? raw['dst'] : '';
  if (!src || !dst || !HANDLE_RE.test(dst)) return null;
  const kind = typeof raw['kind'] === 'string' ? raw['kind'] : '';
  const createdAt = isFin(raw['created_at']) ? raw['created_at'] : 0;
  return { src, dst: dst as Handle, kind, created_at: createdAt };
}

export function parseReplySummaries(raw: unknown): ReadonlyMap<string, ReplySummary> {
  if (!isRec(raw)) return EMPTY_REPLY_SUMMARIES;
  const out = new Map<string, ReplySummary>();
  for (const [id, entry] of Object.entries(raw)) {
    if (!id || !isRec(entry)) continue;
    const rawCount = entry['count'];
    if (!isFin(rawCount) || rawCount <= 0) continue;
    const rawLast = entry['last_reply_at'];
    const lastReplyAt = isFin(rawLast) ? Math.trunc(rawLast) : null;
    const rawLastId = typeof entry['last_reply_id'] === 'string' ? entry['last_reply_id'].trim() : '';
    const authors = Array.isArray(entry['authors'])
      ? Object.freeze(entry['authors'].filter((a): a is string => typeof a === 'string' && a.trim().length > 0).slice(0, 3))
      : Object.freeze([] as string[]);
    out.set(id, Object.freeze({
      count: Math.trunc(rawCount),
      lastReplyAt,
      ...(rawLastId ? { lastReplyId: rawLastId } : {}),
      authors,
    }));
  }
  return out.size > 0 ? out : EMPTY_REPLY_SUMMARIES;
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

function feedCacheKeys(
  scope: HistoryScope,
  cursor: FeedCursor | null,
  limit: number,
  overrideRootId?: string,
): { readonly key: string; readonly scopeKey: string; readonly kind: 'feed' | 'thread' } | null {
  const sid = scope.storeId?.trim() ?? '';
  if (sid && sid !== 'default') return null;
  const lim = Math.max(1, Math.min(100, Math.trunc(limit)));
  const cur = cursor ? `${Math.trunc(cursor.beforeTs)}:${encodeURIComponent(cursor.beforeId)}` : 'head';
  if (scope.kind === 'channel') {
    const scopeKey = `feed:ch:${encodeURIComponent(scope.channel.trim())}`;
    return { key: `${scopeKey}:l${lim}:c${cur}`, scopeKey, kind: 'feed' };
  }
  const rid = (overrideRootId ?? scope.threadRootId).trim();
  const scopeKey = `feed:th:${encodeURIComponent(rid)}`;
  return { key: `${scopeKey}:l${lim}:c${cur}`, scopeKey, kind: 'thread' };
}

function parseFeedPagePayload(scope: HistoryScope, data: Record<string, unknown>): HistoryPageResult {
  const rawList = scope.kind === 'channel' ? data['posts'] : data['replies'];
  const items: NodeRecord[] = [];
  if (Array.isArray(rawList)) {
    for (const r of rawList) {
      const n = parseFeedNode(r);
      if (n) items.push(n);
    }
  }
  const root = scope.kind === 'thread' ? parseFeedNode(data['root']) : null;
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
  const replySummaries = parseReplySummaries(data['reply_summaries']);
  const nextCursor = parseFeedCursor(data['next_cursor']);
  const hasMore = data['has_more'] === true && nextCursor !== null;
  const derivedGoals = parseDerivedGoalsMap(data['derived_goals']);
  const threadOrigins = scope.kind === 'thread' && Array.isArray(data['thread_origins'])
    ? parseOriginMessages(data['thread_origins'])
    : undefined;
  const rawHead = data['head_ts'];
  const headTs = isFin(rawHead) && rawHead >= 0 ? rawHead : undefined;
  return {
    root,
    items,
    edges,
    ...(replySummaries.size > 0 ? { replySummaries } : {}),
    hasMore,
    nextCursor: hasMore ? nextCursor : null,
    ...(rootId ? { rootId } : {}),
    ...(rawChannel ? { channel: rawChannel } : {}),
    ...(derivedGoals.size > 0 ? { derivedGoals } : {}),
    ...(threadOrigins !== undefined ? { threadOrigins } : {}),
    ...(headTs !== undefined ? { headTs } : {}),
  };
}

export function createHttpHistoryApi(opts: {
  readonly client?: ImpClient;
  readonly fetchFn?: typeof fetch;
  readonly cache?: SwarmOfflineCacheLike | null;
  readonly isOnline?: () => boolean;
} = {}): SwarmHistoryApiClient {
  const client = opts.client ?? (opts.fetchFn ? createImpClient({ fetch: opts.fetchFn }) : null);
  const resolveCache = (): SwarmOfflineCacheLike | null =>
    opts.cache !== undefined ? opts.cache : (opts.fetchFn ? null : getSharedOfflineCache());
  const isOnline = (): boolean =>
    opts.isOnline ? opts.isOnline() : globalThis.navigator?.onLine !== false;
  return {
    async fetchPage(req: HistoryPageRequest): Promise<HistoryPageResult> {
      const cache = req.bypassCache ? null : resolveCache();
      const ck = cache ? feedCacheKeys(req.scope, req.cursor, req.limit) : null;
      const storePayload = async (data: Record<string, unknown>, parsed: HistoryPageResult): Promise<void> => {
        if (!cache || !ck) return;
        if (
          req.scope.kind === 'channel'
          && parsed.channel
          && parsed.channel.trim().toLowerCase() !== req.scope.channel.trim().toLowerCase()
        ) {
          return;
        }
        const resolvedRoot = req.scope.kind === 'thread' ? (parsed.rootId ?? req.scope.threadRootId).trim() : '';
        const target = req.scope.kind === 'thread' && resolvedRoot && resolvedRoot !== req.scope.threadRootId.trim()
          ? (feedCacheKeys(req.scope, req.cursor, req.limit, resolvedRoot) ?? ck)
          : ck;
        await cache.putPage({
          key: target.key,
          scopeKey: target.scopeKey,
          kind: target.kind,
          payload: data as unknown as JsonValue,
        }).catch(() => false);
        if (req.scope.kind === 'thread' && resolvedRoot && resolvedRoot !== req.scope.threadRootId.trim()) {
          await cache.putPage({
            key: `alias:th:${encodeURIComponent(req.scope.threadRootId.trim())}`,
            scopeKey: target.scopeKey,
            kind: 'thread',
            payload: { rootId: resolvedRoot, ...(parsed.channel ? { channel: parsed.channel } : {}) },
          }).catch(() => false);
        }
      };
      const fetchNetwork = async (signal?: AbortSignal): Promise<HistoryPageResult> => {
        const activeClient = client ?? (typeof globalThis.fetch === 'function' ? getDefaultImpClient() : null);
        if (!activeClient) throw new Error('fetch unavailable');
        const fn = activeClient.fetch.bind(activeClient);
        let res: Response;
        try {
          res = await fn(buildFeedPageUrl(req.scope, req.cursor, req.limit), {
            method: 'GET',
            cache: 'no-store',
            headers: { accept: 'application/json' },
            ...(signal ? { signal } : {}),
          });
        } catch (err) {
          if (!isAbortError(err) && (!isOnline() || err instanceof TypeError) && cache) {
            throw offlineUncachedErr();
          }
          throw err;
        }
        if (res.status === 404 && req.scope.kind === 'thread') {
          return { root: null, items: EMPTY_NODES, edges: EMPTY_EDGES, hasMore: false, nextCursor: null, notFound: true };
        }
        if (!res.ok) throw new Error(`GET /api/feed failed (${res.status})`);
        const data: unknown = await res.json();
        if (!isRec(data)) throw new Error('Invalid /api/feed payload');
        const parsed = parseFeedPagePayload(req.scope, data);
        await storePayload(data, parsed);
        return parsed;
      };

      if (cache && ck) {
        let hit = await cache.getPage<unknown>(ck.key).catch(() => null);
        if (!hit && req.scope.kind === 'thread') {
          const alias = await cache.getPage<unknown>(`alias:th:${encodeURIComponent(req.scope.threadRootId.trim())}`).catch(() => null);
          const rootId = alias && isRec(alias.payload) && typeof alias.payload['rootId'] === 'string'
            ? alias.payload['rootId'].trim()
            : '';
          if (rootId) {
            const ak = feedCacheKeys(req.scope, req.cursor, req.limit, rootId);
            if (ak) hit = await cache.getPage<unknown>(ak.key).catch(() => null);
          }
        }
        if (hit && isRec(hit.payload)) {
          const parsed = parseFeedPagePayload(req.scope, hit.payload);
          if (!req.cacheOnly && isOnline() && (req.cursor === null || hit.stale === true)) {
            void fetchNetwork().then((fresh) => {
              req.onRevalidated?.(fresh);
            }).catch(() => undefined);
          }
          return parsed;
        }
        if (req.cacheOnly || !isOnline()) throw offlineUncachedErr();
      } else if (req.cacheOnly) {
        throw offlineUncachedErr();
      }
      return fetchNetwork(req.signal);
    },
  };
}

/** Marks an image attachment thumbnail button as unavailable offline (idempotent). */
export function markAttachmentOffline(
  doc: Document,
  btn: HTMLButtonElement,
  img: HTMLImageElement,
  name: string,
): void {
  if (btn.dataset['offline'] === '1') return;
  btn.dataset['offline'] = '1';
  btn.disabled = true;
  btn.setAttribute('aria-label', `${name} — Unavailable offline`);
  img.hidden = true;
  const chip = doc.createElement('span');
  chip.className = 'swarm-att-offline';
  chip.textContent = 'Unavailable offline';
  btn.appendChild(chip);
}

/** Binds a blob/root-relative image URL via `ImpClient`, revoking object URLs on `sig` abort. */
export function bindClientImage(
  img: HTMLImageElement,
  path: string,
  client?: ImpClient,
  sig?: AbortSignal,
  blobId?: string,
  onError?: () => void,
): boolean {
  const cl = client ?? getDefaultImpClient();
  const cache = sig ? getSharedOfflineCache() : null;
  let id = blobId ?? '';
  if (!id && path.startsWith('/api/blobs/') && (cl.authKind === 'bearer' || cache) && sig) {
    const raw = path.slice('/api/blobs/'.length);
    if (raw && !/[/?#]/.test(raw)) {
      try { id = decodeURIComponent(raw); } catch { return false; }
      if (!id) return false;
    }
  }
  if (cache && sig && SHA256_HEX_RE.test(id)) {
    if (!sig.aborted) {
      void cache.acquireBlobUrl(id, { signal: sig }).then((lease) => {
        if (sig.aborted || !lease.safeInline) {
          lease.release();
          if (!sig.aborted) onError?.();
          return;
        }
        img.src = lease.url;
      }, () => { if (!sig.aborted) onError?.(); });
    }
    return true;
  }
  if (cl.authKind === 'bearer' && id && sig) {
    if (!sig.aborted) {
      void cl.fetchBlobObjectUrl(id, sig).then((u) => {
        const rev = (): void => URL.revokeObjectURL(u);
        if (sig.aborted) rev();
        else { img.src = u; sig.addEventListener('abort', rev, { once: true }); }
      }, () => { if (!sig.aborted) onError?.(); });
    }
    return true;
  }
  const target = path || `/api/blobs/${encodeURIComponent(id)}`;
  img.src = target.startsWith('/') ? cl.resolveUrl(target) : target;
  return true;
}
