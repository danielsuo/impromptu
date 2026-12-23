// Read-through /api/feed HTTP client, payload parsers, offline helpers & blob image binding (specs/offline.md §4.2-§4.3).

import type { ImpBadge } from '@imp/components/badge.js';
import type { ImpButton } from '@imp/components/button.js';
import type { ImpInput } from '@imp/components/input.js';
import { type ImpClient, createImpClient, getDefaultImpClient } from '@imp/core/client.js';
import type { JsonObject } from '@imp/core/mount.js';
import { effect, untrack } from '@imp/core/reactive.js';
import type {
  CancelQueuedOptions,
  CancelQueuedResult,
  CommitOp,
  ConflictChoice,
  EdgeRecord,
  EditQueuedPatch,
  EditQueuedResult,
  Handle,
  JsonValue,
  MutateInput,
  NodeRecord,
  OutboxEntry,
  PendingStatus,
  UiState as FullUiState,
} from '@imp/core/state.js';
import type { GraphMessage, ReplySummary, ReplySummaryEntry } from './graph.js';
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

/** Minimal history snapshot flags governing whether an initial one-shot backfill may run. */
export interface HistoryBackfillFlags {
  readonly fetched: boolean;
  readonly loading: boolean;
  readonly error: boolean;
  readonly offlineUncached?: boolean;
  readonly hasMore: boolean | null;
}

/** Returns true when `snap` has not yet run, failed, or exhausted its initial one-shot backfill. */
export function canRunInitialBackfill(snap: HistoryBackfillFlags | null, offline: boolean): boolean {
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

const MAX_REPLY_SUMMARY_ENTRIES = 200;
const MAX_REPLY_SUMMARY_MENTIONS = 64;
const EMPTY_SUMMARY_REPLIES: readonly ReplySummaryEntry[] = Object.freeze([]);

function parseReplySummaryEntries(raw: readonly unknown[]): {
  readonly replies: readonly ReplySummaryEntry[];
  readonly capped: boolean;
} {
  if (raw.length === 0) return { replies: EMPTY_SUMMARY_REPLIES, capped: false };
  const valid: ReplySummaryEntry[] = [];
  for (let i = 0; i < raw.length; i++) {
    const item = raw[i];
    if (!isRec(item)) continue;
    const id = typeof item['id'] === 'string' ? item['id'].trim() : '';
    const seq = item['seq'];
    const author = typeof item['author'] === 'string' ? item['author'].trim() : '';
    if (!id || !isFin(seq) || seq < 0) continue;
    let mentions: readonly string[] | undefined;
    if (Array.isArray(item['mentions']) && item['mentions'].length > 0) {
      const list: string[] = [];
      for (const m of item['mentions']) {
        if (typeof m !== 'string') continue;
        const clean = m.trim();
        if (clean && !list.includes(clean)) {
          list.push(clean);
          if (list.length >= MAX_REPLY_SUMMARY_MENTIONS) break;
        }
      }
      if (list.length > 0) mentions = Object.freeze(list);
    }
    valid.push(Object.freeze({ id, seq, author, ...(mentions ? { mentions } : {}) }));
  }
  const capped = valid.length > MAX_REPLY_SUMMARY_ENTRIES;
  const slice = capped ? valid.slice(valid.length - MAX_REPLY_SUMMARY_ENTRIES) : valid;
  return { replies: slice.length > 0 ? Object.freeze(slice) : EMPTY_SUMMARY_REPLIES, capped };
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
    const parsedReplies = Array.isArray(entry['replies']) ? parseReplySummaryEntries(entry['replies']) : null;
    const repliesTruncated = Boolean(parsedReplies && (entry['replies_truncated'] === true || parsedReplies.capped));
    out.set(id, Object.freeze({
      count: Math.trunc(rawCount),
      lastReplyAt,
      ...(rawLastId ? { lastReplyId: rawLastId } : {}),
      authors,
      ...(parsedReplies ? { replies: parsedReplies.replies } : {}),
      ...(repliesTruncated ? { repliesTruncated: true } : {}),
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

export const UNAVAILABLE_OFFLINE = 'Unavailable offline' as const;

export interface InlineOutboxState {
  readonly sync: FullUiState['sync'];
  readonly outbox: FullUiState['outbox'];
  enqueue(tx: MutateInput): Promise<OutboxEntry>;
  editQueued?(clientOpId: string, patch: EditQueuedPatch): Promise<EditQueuedResult>;
  cancelQueued?(clientOpId: string, opts?: CancelQueuedOptions): Promise<CancelQueuedResult>;
  resolveConflict?(clientOpId: string, choice: ConflictChoice): Promise<void>;
  checkUnknown?(clientOpId: string): Promise<OutboxEntry | undefined>;
  retryUnknown?(clientOpId: string): Promise<OutboxEntry | undefined>;
  dismissOp?(clientOpId: string): void;
}

export interface InlineOutboxHooks {
  readonly outboxState?: InlineOutboxState | null;
  readonly onRetry?: (msg: GraphMessage) => void;
  readonly onRestoreDraft?: (msg: GraphMessage) => void | Promise<boolean>;
  readonly onNotify?: (message: string, tone: 'neutral' | 'warn' | 'danger') => void;
  readonly signal: AbortSignal;
}

/** True when a Store sync status indicates offline, reconnecting, or paused-for-auth (specs/offline.md §6.1). */
export function isSwarmSyncOffline(sync: unknown): boolean {
  if (!isRec(sync)) return false;
  const p = sync['phase'];
  return p === 'offline' || p === 'reconnecting' || sync['authRequired'] === true;
}

/** Maps an outbox `PendingStatus` to its inline badge label and tone (specs/offline.md §5.4). */
export function formatPendingBadge(status?: PendingStatus): { label: string; tone: 'neutral' | 'accent' | 'warn' | 'danger' } {
  if (status === 'inflight') return { label: 'Sending\u2026', tone: 'accent' };
  if (status === 'conflict' || status === 'unknown') return { label: 'Needs review', tone: 'warn' };
  if (status === 'failed') return { label: 'Failed', tone: 'danger' };
  return { label: 'Queued', tone: 'neutral' };
}

export function collectSwarmDependents(outbox: readonly OutboxEntry[], rootId: string): string[] {
  const seen = new Set([rootId]);
  const out: string[] = [];
  for (let grew = true; grew;) {
    grew = false;
    for (const e of outbox) {
      if (e.status !== 'acked' && !seen.has(e.clientOpId) && e.dependsOn.some((d) => seen.has(d))) {
        seen.add(e.clientOpId); out.push(e.clientOpId); grew = true;
      }
    }
  }
  return out;
}

function peekInlineOutbox(ob: InlineOutboxState): readonly OutboxEntry[] {
  try {
    const raw = ob.outbox.peek();
    return Array.isArray(raw) ? raw : [];
  } catch {
    return [];
  }
}

function rewriteBodyOps(ops: readonly CommitOp[], body: string): CommitOp[] {
  return ops.map((op) => {
    if ('PutNode' in op && typeof op.PutNode.body['body'] === 'string') return { PutNode: { ...op.PutNode, body: { ...op.PutNode.body, body } } };
    if ('PatchNode' in op && typeof op.PatchNode.patch['body'] === 'string') return { PatchNode: { ...op.PatchNode, patch: { ...op.PatchNode.patch, body } } };
    if ('EmitEvent' in op && op.EmitEvent.payload && typeof op.EmitEvent.payload['body'] === 'string') return { EmitEvent: { ...op.EmitEvent, payload: { ...op.EmitEvent.payload, body } } };
    return op;
  });
}

interface InlineOutboxWatch {
  readonly ob: InlineOutboxState;
  msg: GraphMessage;
  hooks: InlineOutboxHooks;
  stop: () => void;
}

const inlineOutboxWatches = new WeakMap<HTMLElement, InlineOutboxWatch>();

function stopInlineOutboxWatch(article: HTMLElement): void {
  const w = inlineOutboxWatches.get(article);
  if (!w) return;
  inlineOutboxWatches.delete(article);
  w.stop();
}

/** Syncs the inline `Queued` / `Sending…` / `Needs review` / `Failed` control strip on a message `<article>`. */
export function syncInlineOutboxBar(doc: Document, article: HTMLElement, msg: GraphMessage, hooks: InlineOutboxHooks): void {
  renderInlineOutboxBar(doc, article, msg, hooks);
  const ob = hooks.outboxState ?? null;
  if ((!msg.pending && msg.status !== 'failed') || !ob || !msg.clientOpId || hooks.signal.aborted) {
    stopInlineOutboxWatch(article);
    return;
  }
  const existing = inlineOutboxWatches.get(article);
  if (existing && existing.ob === ob) {
    existing.msg = msg;
    existing.hooks = hooks;
    return;
  }
  stopInlineOutboxWatch(article);
  // Keep the bar synced when `state.outbox` receives an entry after the optimistic `pendingSends`
  // placeholder mount, or when `attempts`/`needsProbe`/`sync.phase` change without altering the
  // stabilized `StreamRow` identity.
  const w: InlineOutboxWatch = { ob, msg, hooks, stop: () => {} };
  inlineOutboxWatches.set(article, w);
  let armed = false;
  let first = true;
  const dispose = (): void => {
    if (inlineOutboxWatches.get(article) === w) inlineOutboxWatches.delete(article);
    w.stop();
  };
  queueMicrotask(() => {
    armed = true;
    if (article.isConnected === false) dispose();
  });
  w.stop = effect(() => {
    try { void ob.outbox.value; } catch { /* capability-guarded state */ }
    try { void ob.sync.value; } catch { /* ignore */ }
    if (first) { first = false; return; }
    if (w.hooks.signal.aborted || (armed && article.isConnected === false)) { dispose(); return; }
    untrack(() => renderInlineOutboxBar(doc, article, w.msg, w.hooks));
  }, { signal: hooks.signal });
}

function renderInlineOutboxBar(doc: Document, article: HTMLElement, msg: GraphMessage, hooks: InlineOutboxHooks): void {
  const prev = article.querySelector<HTMLElement>(':scope > [data-part="outbox-bar"], :scope > [data-part="fail-bar"]');
  if (!msg.pending && msg.status !== 'failed') { prev?.remove(); return; }
  const ob = hooks.outboxState ?? null;
  const list = ob ? peekInlineOutbox(ob) : [];
  const entry = msg.clientOpId ? list.find((e) => e.clientOpId === msg.clientOpId) : undefined;
  const st: PendingStatus = entry?.status ?? msg.pendingStatus ?? (msg.status === 'failed' ? 'failed' : 'queued');
  const isFail = msg.status === 'failed';
  const off = ob ? isSwarmSyncOffline(ob.sync.peek()) : false;
  const unsent = Boolean(entry && entry.status === 'queued' && entry.attempts === 0 && !entry.needsProbe);
  const sigKey = `${st}|${msg.clientOpId ?? ''}|${unsent ? 1 : 0}|${off ? 1 : 0}|${msg.errorMessage ?? ''}|${entry?.conflict?.serverVersion ?? ''}`;
  if (prev && (prev.dataset['obSig'] === sigKey || (prev.dataset['obMode'] === 'edit' && st === prev.dataset['outboxStatus']))) return;
  prev?.remove();

  if (article.dataset['compact'] === 'true') {
    const cpb = article.querySelector<ImpBadge>('[data-part="pending-badge"]');
    if (cpb) { const b = formatPendingBadge(st); cpb.tone = b.tone; cpb.textContent = b.label; }
  }
  if (!isFail && !ob) return;

  const bar = doc.createElement('div');
  bar.className = isFail ? 'swarm-fail-bar' : 'swarm-outbox-bar';
  bar.dataset['part'] = isFail ? 'fail-bar' : 'outbox-bar';
  bar.dataset['outboxStatus'] = st;
  bar.dataset['obSig'] = sigKey;
  const sig = hooks.signal;
  const notify = (m: string, t: 'neutral' | 'warn' | 'danger' = 'warn'): void => { hooks.onNotify?.(m, t); };
  const btn = (label: string, action: string, variant: ImpButton['variant'], fn: () => void, tone?: ImpButton['tone'], dis = false): ImpButton => {
    const b = doc.createElement('imp-button') as ImpButton;
    b.variant = variant; b.size = 'sm'; b.dataset['action'] = action; b.textContent = label;
    if (tone) b.tone = tone;
    if (dis) { b.disabled = true; b.title = UNAVAILABLE_OFFLINE; }
    b.addEventListener('click', (ev) => { ev.stopPropagation(); if (!sig.aborted && !b.disabled) fn(); }, { signal: sig });
    return b;
  };
  const mkBadge = (): ImpBadge => {
    const info = formatPendingBadge(st);
    const b = doc.createElement('imp-badge') as ImpBadge;
    b.variant = 'soft'; b.size = 'sm'; b.tone = info.tone; b.dataset['part'] = 'outbox-badge'; b.textContent = info.label;
    return b;
  };

  const setKids = (...ns: Node[]): void => {
    while (bar.firstChild) bar.removeChild(bar.firstChild);
    bar.append(...ns);
  };
  const renderConfirm = (text: string, onAll: () => void, allLabel: string, onSingle?: () => void): void => {
    bar.dataset['obMode'] = 'confirm';
    const sp = Object.assign(doc.createElement('span'), { textContent: text });
    sp.dataset['part'] = 'cascade-confirm';
    sp.setAttribute('role', 'alert');
    setKids(
      sp,
      btn(allLabel, 'confirm-cascade', 'danger', onAll),
      ...(onSingle ? [btn('Drop only this', 'confirm-single', 'secondary', onSingle)] : []),
      btn('Keep', 'cancel-cascade', 'ghost', renderMain),
    );
  };

  const latestEntry = (id: string): OutboxEntry | undefined =>
    (ob ? peekInlineOutbox(ob).find((x) => x.clientOpId === id) : undefined) ?? entry;
  const latestBody = (e?: OutboxEntry): string => {
    for (const op of e?.ops ?? []) {
      if ('PutNode' in op && typeof op.PutNode.body['body'] === 'string') return op.PutNode.body['body'];
      if ('PatchNode' in op && typeof op.PatchNode.patch['body'] === 'string') return op.PatchNode.patch['body'];
    }
    return msg.body;
  };
  const onErr = (err: unknown): void => { notify(err instanceof Error ? err.message : String(err), 'danger'); };

  const renderEdit = (seed: OutboxEntry): void => {
    if (!ob) return;
    const e = latestEntry(seed.clientOpId) ?? seed;
    if (typeof customElements !== 'undefined' && !customElements.get('imp-input')) {
      void import('@imp/components/input.js').then((m) => m.defineInput()).catch(() => undefined);
    }
    bar.dataset['obMode'] = 'edit';
    const inp = doc.createElement('imp-input') as ImpInput;
    inp.size = 'sm'; inp.value = latestBody(e); inp.dataset['part'] = 'outbox-edit-input';
    inp.setAttribute('aria-label', 'Edit message');
    const save = async (): Promise<void> => {
      const next = inp.value;
      if (!next.trim() && msg.attachments.length === 0) { notify('Message cannot be empty.'); return; }
      const ops = rewriteBodyOps(e.ops, next);
      const label = `Message: ${next.trim() || '(attachment)'}`.slice(0, 60);
      try {
        if (st === 'queued' && ob.editQueued) {
          const r = await ob.editQueued(e.clientOpId, { ops, label });
          if (!r.ok && r.reason === 'already_sending') notify('Already sending \u2014 cannot edit.');
        } else if (st === 'conflict' && ob.resolveConflict) {
          await ob.resolveConflict(e.clientOpId, { merged: ops });
        } else if (st === 'failed') {
          const nextOp = await ob.enqueue({
            door: e.door, ops, label,
            ...(e.dependsOn.length ? { dependsOn: e.dependsOn } : {}),
            ...(e.preconditions.length ? { preconditions: e.preconditions } : {}),
            ...(e.blobRefs?.length ? { blobRefs: e.blobRefs } : {}),
            ...(e.mergePolicy ? { mergePolicy: e.mergePolicy } : {}),
          });
          if (ob.editQueued) {
            for (const dep of peekInlineOutbox(ob)) {
              if (dep.status === 'queued' && dep.attempts === 0 && dep.dependsOn.includes(e.clientOpId)) {
                await ob.editQueued(dep.clientOpId, {
                  dependsOn: dep.dependsOn.map((d) => (d === e.clientOpId ? nextOp.clientOpId : d)),
                }).catch(() => undefined);
              }
            }
          }
          ob.dismissOp?.(e.clientOpId);
        }
      } catch (err) { notify(err instanceof Error ? err.message : String(err), 'danger'); }
      if (!sig.aborted && bar.isConnected) renderMain();
    };
    inp.addEventListener('keydown', (ev: KeyboardEvent) => {
      if (ev.key === 'Escape') { ev.preventDefault(); ev.stopPropagation(); renderMain(); }
      else if (ev.key === 'Enter') { ev.preventDefault(); void save(); }
    }, { signal: sig });
    setKids(
      inp,
      btn(st === 'queued' ? 'Save' : 'Save & retry', 'save-edit', 'primary', () => { void save(); }),
      btn('Cancel', 'cancel-edit', 'ghost', renderMain),
    );
    queueMicrotask(() => { (inp.querySelector<HTMLInputElement>('input') ?? inp).focus({ preventScroll: true }); });
  };

  const doCancel = async (id: string, cascade: boolean, restore: boolean): Promise<void> => {
    if (!ob?.cancelQueued) return;
    const deps = collectSwarmDependents(peekInlineOutbox(ob), id);
    if (deps.length && !cascade) {
      renderConfirm(`Cancel this and ${deps.length} dependent item${deps.length === 1 ? '' : 's'}?`, () => { void doCancel(id, true, restore); }, `Cancel ${deps.length + 1} items`);
      return;
    }
    if (restore && hooks.onRestoreDraft) {
      const body = latestBody(latestEntry(id));
      const ok = await hooks.onRestoreDraft(body === msg.body ? msg : { ...msg, body });
      if (ok === false) return;
    }
    const r = await ob.cancelQueued(id, cascade ? { cascade: true } : undefined);
    if (!r.ok && r.reason === 'already_sending') notify('Already sending \u2014 cannot cancel.');
    else if (!r.ok && r.reason === 'has_dependents') {
      const n = r.dependents?.length ?? 1;
      renderConfirm(`Cancel this and ${n} dependent item${n === 1 ? '' : 's'}?`, () => { void doCancel(id, true, restore); }, `Cancel ${n + 1} items`);
    }
  };

  const doTakeServer = async (id: string, dropDeps: boolean): Promise<void> => {
    if (!ob?.resolveConflict) return;
    try {
      if (dropDeps) {
        for (const d of collectSwarmDependents(peekInlineOutbox(ob), id).reverse()) {
          const de = peekInlineOutbox(ob).find((x) => x.clientOpId === d);
          if (de?.status === 'queued') await ob.cancelQueued?.(d, { cascade: true, force: true });
          else if (de?.status === 'conflict') await ob.resolveConflict(d, 'take-server');
          else if (de?.status === 'failed' || de?.status === 'unknown') ob.dismissOp?.(d);
        }
      }
      await ob.resolveConflict(id, 'take-server');
    } catch (err) { onErr(err); }
  };

  const renderMain = (): void => {
    delete bar.dataset['obMode'];
    const id = entry?.clientOpId ?? msg.clientOpId ?? '';
    if (st === 'conflict' && ob?.resolveConflict && id) {
      const cf = entry?.conflict;
      const srvBody = typeof cf?.serverFields['body'] === 'string' ? cf.serverFields['body'] : '';
      const sv = cf?.serverFields['__deleted'] === true ? 'Deleted on server' : srvBody || (cf ? JSON.stringify(cf.serverFields).slice(0, 120) : '');
      const diff = Object.assign(doc.createElement('span'), {
        className: 'swarm-fail-text',
        textContent: cf ? `Yours: ${msg.body.slice(0, 80)} \u00b7 Server (v${cf.serverVersion}): ${sv.slice(0, 80)}` : (msg.errorMessage || 'Conflict'),
      });
      diff.dataset['part'] = 'conflict-diff';
      setKids(
        mkBadge(), diff,
        btn('Keep mine', 'keep-mine', 'secondary', () => { void ob.resolveConflict!(id, 'keep-mine').catch(onErr); }),
        btn('Take server', 'take-server', 'ghost', () => {
          const deps = collectSwarmDependents(peekInlineOutbox(ob), id);
          if (deps.length) renderConfirm(`Take server? ${deps.length} dependent item${deps.length === 1 ? '' : 's'} waiting.`, () => { void doTakeServer(id, true); }, `Drop all (${deps.length + 1})`, () => { void doTakeServer(id, false); });
          else void doTakeServer(id, false);
        }),
        ...(entry ? [btn('Edit & retry', 'edit-retry', 'outline', () => renderEdit(entry))] : []),
      );
      return;
    }
    if (isFail) {
      const rawErr = (msg.errorMessage ?? '').trim();
      const leafErr = rawErr
        .replace(/^commit vetoed by '[^']+':\s*/i, '')
        .replace(/^plugin '[^']+' [a-z0-9_/-]+:\s*/i, '')
        .replace(/^rpc error -?\d+:\s*/i, '')
        .trim();
      const reason = Object.assign(doc.createElement('span'), {
        className: 'swarm-fail-text',
        textContent: leafErr ? `Failed \u00b7 ${leafErr}` : 'Failed to send',
      });
      if (rawErr && rawErr !== leafErr) reason.title = rawErr;
      setKids(
        reason,
        btn('Retry', 'retry', 'outline', () => { hooks.onRetry?.(msg); }, 'danger'),
        btn('Restore draft', 'restore-draft', 'ghost', () => { void hooks.onRestoreDraft?.(msg); }),
        ...(entry && ob ? [btn('Edit & retry', 'edit-retry', 'ghost', () => renderEdit(entry), undefined, off && entry.door === 'one-way')] : []),
        ...(id && ob?.dismissOp ? [btn('Discard', 'discard', 'ghost', () => ob.dismissOp!(id), 'danger')] : []),
      );
      return;
    }
    if (st === 'unknown' && ob && id) {
      setKids(
        mkBadge(),
        ...(ob.checkUnknown ? [btn('Check status', 'check-status', 'secondary', () => { void ob.checkUnknown!(id).catch(onErr); }, undefined, off)] : []),
        ...(ob.retryUnknown ? [btn('Retry', 'retry-unknown', 'outline', () => { void ob.retryUnknown!(id).catch(onErr); }, undefined, off && entry?.door === 'one-way')] : []),
        ...(ob.dismissOp ? [btn('Discard', 'discard', 'ghost', () => ob.dismissOp!(id), 'danger')] : []),
      );
      return;
    }
    const nodes: Node[] = article.dataset['compact'] === 'true' ? [] : [mkBadge()];
    if (unsent && entry && ob) {
      if (ob.editQueued) nodes.push(btn('Edit', 'edit-queued', 'ghost', () => renderEdit(entry)));
      if (ob.cancelQueued && hooks.onRestoreDraft) nodes.push(btn('Restore to draft', 'restore-queued-draft', 'ghost', () => { void doCancel(id, false, true); }));
      if (ob.cancelQueued) nodes.push(btn('Cancel', 'cancel-queued', 'ghost', () => { void doCancel(id, false, false); }, 'danger'));
    }
    setKids(...nodes);
  };

  renderMain();
  if (bar.children.length > 0) article.appendChild(bar);
}
