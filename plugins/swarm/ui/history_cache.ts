// Read-through /api/feed HTTP client, payload parsers, offline SWR helpers & blob image binding (specs/offline.md).

import type { ImpBadge } from '@imp/components/badge.js';
import type { ImpButton } from '@imp/components/button.js';
import type { ImpInput } from '@imp/components/input.js';
import { type ImpClient, createImpClient, getDefaultImpClient } from '@imp/core/host/client.js';
import { parseDomainRevEtag } from '@imp/core/idb.js';
import type { JsonObject } from '@imp/core/mount.js';
import { type ReadonlySignal, type Signal, batch, effect, signal, untrack } from '@imp/core/reactive.js';
import {
  type CancelQueuedOptions,
  type CancelQueuedResult,
  type CommitBadge,
  type CommitBadgeContext,
  type CommitOp,
  type ConflictChoice,
  type EdgeRecord,
  type EditQueuedPatch,
  type EditQueuedResult,
  type Handle,
  type InboundSyncEvent,
  type JsonValue,
  type MutateInput,
  type NodeRecord,
  type OutboxEntry,
  type PendingStatus,
  type QueryResult as StateQueryResult,
  type TableRowRecord,
  type UiState as FullUiState,
  collectParkedOpIds,
  resolveCommitBadge,
} from '@imp/core/state.js';
import {
  type SwarmCachePartition,
  type SwarmOfflineCacheLike,
  cacheMatchesStore,
  canShowWarmChannel,
  getSharedOfflineCache,
  getSharedPrefetch,
  getSwarmWipeEpoch,
  mergeRevalidatedEdges,
  mergeRevalidatedNodes,
  peekSwarmPage,
  recordSwarmEtag,
  resolveSwarmPartition,
  type SwarmProvenanceParsers,
  attachNodeWaiting,
  getProvenanceParsers,
  readNodeWaiting,
  singleFlightGet,
  watchSwarmCacheScope,
} from './channel_mute.js';
import { type FeedBottomHost, preserveFeedBottom } from './activity_preview.js';
import type { WidgetContext } from '@imp/core/widgets.js';
import type { GraphMessage, ReplySummary, ReplySummaryEntry } from './graph.js';
import type { DerivedWorkRef, OriginMessageRef } from './provenance.js';
import {
  type FeedThreadSeed,
  type SwarmReadCacheLike,
  type SwarmReadCachePeek,
  resolveFeedSeedPartKey,
} from './mentions.js';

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
  readonly priority?: RequestPriority;
  readonly fetch?: (path: string, init?: RequestInit) => Promise<Response>;
  readonly onPromote?: (() => void) | undefined;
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
  readonly childBranches?: readonly NodeRecord[];
  readonly reactions?: Readonly<Record<string, unknown>>;
  readonly readMarkers?: Readonly<Record<string, number>>;
  readonly storeUid?: string;
  readonly fromCache?: boolean;
  readonly headTs?: number;
}

export interface HistoryPeekHit {
  readonly page: HistoryPageResult;
  readonly stale: boolean;
  readonly fresh?: boolean;
  readonly cacheKey: string;
  readonly payloadRef: object;
  readonly fetchedAt?: number;
}

/** Lossless body payload returned by `GET /api/nodes/{id}/body`. */
export interface HydratedNodeBody {
  readonly id: string;
  readonly version: number;
  readonly updatedAt: number;
  readonly body: JsonObject;
}

export interface SwarmHistoryApiClient {
  readonly client?: ImpClient;
  fetchPage(req: HistoryPageRequest): Promise<HistoryPageResult>;
  peekPage?(req: {
    readonly scope: HistoryScope;
    readonly cursor: FeedCursor | null;
    readonly limit: number;
  }): HistoryPeekHit | null;
  fetchNodeBody?(req: {
    readonly id: string;
    readonly storeId?: string;
    readonly signal: AbortSignal;
  }): Promise<HydratedNodeBody | null>;
}

export { type SwarmOfflineCacheLike, getSharedOfflineCache };
export {
  type BindClientImageOptions,
  SWARM_BLOB_IO_ROOT_MARGIN,
  bindClientImage,
  markAttachmentOffline,
} from './mentions.js';

const HANDLE_RE = /^(?:human|agent|role|node):/;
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

export { canShowWarmChannel, mergeRevalidatedEdges, mergeRevalidatedNodes };

/** Compares two `ReplySummary` entries structurally. */
export function sameReplySummary(a: ReplySummary | undefined, b: ReplySummary): boolean {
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

/** True when a channel `/api/feed` response fell back to a different channel than requested. */
export function isMismatchedChannelPage(scope: HistoryScope, page: { readonly channel?: string }): boolean {
  return scope.kind === 'channel'
    && Boolean(page.channel)
    && page.channel!.trim().toLowerCase() !== scope.channel.trim().toLowerCase();
}

/** Cached `HistoryScope` LRU entry paired with its host L1 page fence. */
export interface HistoryLruEntry<S> {
  readonly snap: S;
  readonly cacheKey?: string;
  readonly payloadRef?: object;
}

/** Compares two `FeedCursor` values structurally. */
function sameFeedCursor(a: FeedCursor | null, b: FeedCursor | null): boolean {
  return a === b || (Boolean(a && b) && a!.beforeTs === b!.beforeTs && a!.beforeId === b!.beforeId);
}

/** Builds a frozen snapshot shape from a synchronously peeked `/api/feed` page merged over `base`. */
export function applyPeekedPage<S extends {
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
  readonly onWipe?: () => void;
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
        if (reason !== 'unmount') opts.onWipe?.();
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

function parseFeedCursor(raw: unknown): FeedCursor | null {
  if (!isRec(raw)) return null;
  const ts = raw['before_ts'];
  const id = raw['before_id'];
  if (!isFin(ts)) return null;
  if (typeof id !== 'string' || !id.trim()) return null;
  return Object.freeze({ beforeTs: Math.trunc(ts), beforeId: id.trim() });
}

const truncatedNodes = new WeakSet<NodeRecord>();

interface FeedPayloadRev {
  readonly domain: string;
  readonly domainRev: number;
  readonly storeUid: string;
  readonly feedUrl?: string;
  readonly threadRevs?: ReadonlyMap<string, number>;
}

/** Domain-revision provenance captured for a node parsed from a channel `/api/feed` payload. */
export interface FeedNodeRev {
  readonly hasReplySummaries: boolean;
  readonly domain?: string;
  readonly domainRev?: number;
  readonly threadRev?: number;
  readonly storeUid?: string;
  readonly feedUrl?: string;
}

const feedNodeSource = new WeakMap<NodeRecord, object>();
const feedPayloadRev = new WeakMap<object, FeedPayloadRev>();

/** Marks a parsed feed node whose inline `body` was truncated by `/api/feed` without altering enumerable keys. */
export function markNodeBodyTruncated<T extends NodeRecord>(node: T): T {
  truncatedNodes.add(node);
  return node;
}

/** True when `node`'s inline body was truncated and should be hydrated via `/api/nodes/{id}/body`. */
export function isNodeBodyTruncated(node: NodeRecord | null | undefined): boolean {
  if (!node) return false;
  return truncatedNodes.has(node) || (node as unknown as Record<string, unknown>)['body_truncated'] === true;
}

function hasBodyTimestamp(body: JsonObject): boolean {
  return body['created_at'] !== undefined
    || body['createdAt'] !== undefined
    || body['created_ms'] !== undefined
    || body['createdMs'] !== undefined;
}

/** Overlays a lossless `/api/nodes/{id}/body` response onto a truncated node, keeping timestamp & waiting metadata. */
export function applyHydratedNodeBody(node: NodeRecord, full: HydratedNodeBody): NodeRecord {
  if (!isNodeBodyTruncated(node) || full.id !== node.id || full.version < node.version) return node;
  const prevTs = node.body['created_at'];
  const body: JsonObject = !hasBodyTimestamp(full.body) && isFin(prevTs)
    ? { ...full.body, created_at: prevTs }
    : full.body;
  const next: NodeRecord = {
    id: node.id,
    tags: node.tags,
    owner: node.owner,
    body,
    version: full.version,
    updated_at: full.version > node.version ? full.updatedAt : node.updated_at,
  };
  const waits = readNodeWaiting(node);
  return waits !== undefined ? attachNodeWaiting(next, waits) : next;
}

function stampFeedPayload(
  data: Record<string, unknown>,
  etag: string,
  rc: SwarmReadCacheLike | null | undefined,
  storeId: string,
  feedUrl: string,
  rcHit?: SwarmReadCachePeek | null,
): void {
  const parsed = etag ? parseDomainRevEtag(etag) : null;
  const fb = !parsed && !etag ? (rcHit !== undefined ? rcHit : (feedUrl ? rc?.peek?.(feedUrl) : null)) : null;
  if (fb && rcHit === undefined && fb.fresh !== true) return;
  const domain = parsed?.domain ?? fb?.domain;
  const domainRev = parsed?.domainRev ?? fb?.domainRev;
  if (!domain || domainRev === undefined || !Number.isSafeInteger(domainRev) || domainRev < 0) return;
  const storeUid = parsed?.storeUid ?? fb?.storeUid ?? '';
  const prev = rcHit ? feedPayloadRev.get(data) : undefined;
  if (prev && prev.domain === domain && prev.domainRev === domainRev && prev.storeUid === storeUid && prev.feedUrl === (feedUrl || undefined)) {
    return;
  }
  let threadRevs: Map<string, number> | undefined;
  if (rc?.domainRev && Array.isArray(data['posts'])) {
    for (const r of data['posts']) {
      const id = isRec(r) && typeof r['id'] === 'string' ? r['id'] : '';
      if (!id) continue;
      const tr = rc.domainRev(`thread:${id}`, storeId);
      if (tr !== undefined) (threadRevs ??= new Map()).set(id, tr);
    }
  }
  feedPayloadRev.set(data, {
    domain,
    domainRev,
    storeUid,
    ...(feedUrl ? { feedUrl } : {}),
    ...(threadRevs ? { threadRevs } : {}),
  });
}

/** Reads channel-feed `reply_summaries` presence and stamped ETag domain revision for `node`. */
export function readFeedNodeRev(node: NodeRecord): FeedNodeRev | null {
  const src = feedNodeSource.get(node);
  if (!src) return null;
  const meta = feedPayloadRev.get(src);
  if (!meta) return { hasReplySummaries: true };
  const threadRev = meta.threadRevs?.get(node.id);
  return {
    hasReplySummaries: true,
    domain: meta.domain,
    domainRev: meta.domainRev,
    storeUid: meta.storeUid,
    ...(meta.feedUrl ? { feedUrl: meta.feedUrl } : {}),
    ...(threadRev !== undefined ? { threadRev } : {}),
  };
}

/** Advances feed-payload revision links onto retained identical nodes after channel revalidation. */
export function refreshFeedNodeRevs(kept: readonly NodeRecord[], incoming: readonly NodeRecord[]): void {
  if (kept.length === 0 || incoming.length === 0) return;
  let byId: Map<string, object> | null = null;
  for (const n of incoming) {
    const src = feedNodeSource.get(n);
    if (src && feedPayloadRev.has(src)) (byId ??= new Map()).set(n.id, src);
  }
  if (!byId) return;
  for (const k of kept) {
    const src = byId.get(k.id);
    if (!src) continue;
    const prev = feedNodeSource.get(k);
    const prevMeta = prev ? feedPayloadRev.get(prev) : undefined;
    const nextMeta = feedPayloadRev.get(src)!;
    if (!prevMeta || prevMeta.domain !== nextMeta.domain || nextMeta.domainRev >= prevMeta.domainRev) {
      feedNodeSource.set(k, src);
    }
  }
}

/** Builds a partition-fenced `FeedThreadSeed` from a mounted channel feed's in-memory state. */
export function buildFeedThreadSeed(inp: {
  readonly id: string;
  readonly messagesById: ReadonlyMap<string, GraphMessage>;
  readonly pagedNodes: readonly NodeRecord[];
  readonly liveNodes: readonly NodeRecord[];
  readonly pagedEdges: readonly EdgeRecord[];
  readonly replySummaries: ReadonlyMap<string, ReplySummary>;
  readonly derivedGoals?: ReadonlyMap<string, readonly DerivedWorkRef[]>;
  readonly channel: string;
  readonly storeId: string;
  readonly viewer: string;
  readonly resyncGen: number;
  readonly blocked?: boolean;
  readonly cache?: SwarmOfflineCacheLike | null;
}): FeedThreadSeed | null {
  if (inp.blocked) return null;
  const clean = inp.id.trim();
  if (!clean) return null;
  const hit = inp.messagesById.get(clean);
  const rootId = hit?.rootId || clean;
  const rootMsg = rootId === clean ? hit : inp.messagesById.get(rootId);
  if (!rootMsg || (rootMsg.rootId && rootMsg.rootId !== rootId)) return null;
  const live = inp.liveNodes.find((n) => n.id === rootId);
  if (live?.deleted) return null;
  const paged = inp.pagedNodes.find((n) => n.id === rootId);
  const node = live && (!paged || live.version >= paged.version) ? live : paged;
  if (!node || node.deleted || node.tags.includes('branch')) return null;
  const rev = paged && node.version === paged.version ? readFeedNodeRev(paged) : null;
  const dst = `node:${rootId}`;
  const edges = inp.pagedEdges.filter((e) => e.src === rootId || e.dst === dst);
  const replyCount = Math.max(rootMsg.replyCount, inp.replySummaries.get(rootId)?.count ?? 0);
  const dg = inp.derivedGoals?.get(rootId);
  const sid = inp.storeId.trim() || 'default';
  return Object.freeze({
    node,
    edges: edges.length > 0 ? edges : EMPTY_EDGES,
    channel: paged ? inp.channel : '',
    replyCount,
    hasReplySummaries: Boolean(rev?.hasReplySummaries),
    bodyTruncated: isNodeBodyTruncated(node),
    storeId: sid,
    partKey: resolveFeedSeedPartKey(sid, inp.viewer, inp.cache),
    resyncGen: inp.resyncGen,
    ...(rev?.domain ? { domain: rev.domain } : {}),
    ...(rev?.domainRev !== undefined ? { domainRev: rev.domainRev } : {}),
    ...(rev?.threadRev !== undefined ? { threadRev: rev.threadRev } : {}),
    ...(rev?.storeUid ? { storeUid: rev.storeUid } : {}),
    ...(rev?.feedUrl ? { feedUrl: rev.feedUrl } : {}),
    ...(dg?.length ? { derivedGoals: dg } : {}),
  });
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
  const body: JsonObject = createdAt !== null && !hasBodyTimestamp(rawBody)
    ? { ...rawBody, created_at: createdAt }
    : rawBody;
  const version = isFin(raw['version']) ? raw['version'] : 1;
  const updatedAt = isFin(raw['updated_at']) ? raw['updated_at'] : (createdAt ?? 0);
  const node: NodeRecord = { id, tags, owner, body, version, updated_at: updatedAt };
  if (raw['body_truncated'] === true) markNodeBodyTruncated(node);
  return Array.isArray(raw['waiting_on']) ? attachNodeWaiting(node, raw['waiting_on']) : node;
}

export const parseBranchNode = (raw: unknown): NodeRecord | null =>
  isRec(raw) ? parseFeedNode({
    ...raw,
    tags: raw['tags'] ?? ['branch'],
    body: raw['body'] ?? raw,
    version: raw['version'] ?? raw['node_version'],
    updated_at: raw['updated_at'] ?? raw['updated_ms'],
  }) : null;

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

/** Builds the `/api/feed` request URL for a channel or thread history page. */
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

/** Builds the canonical prefetch key for a `/api/feed` page, omitting explicit `store_id=default`. */
export function buildFeedPrefetchKey(
  scope: HistoryScope,
  cursor: FeedCursor | null,
  limit: number,
  fallbackStoreId?: string,
): string {
  const raw = scope.storeId?.trim() || fallbackStoreId?.trim() || '';
  const sid = raw && raw !== 'default' ? raw : '';
  return buildFeedPageUrl(
    scope.kind === 'channel'
      ? { kind: 'channel', channel: scope.channel, ...(sid ? { storeId: sid } : {}) }
      : { kind: 'thread', threadRootId: scope.threadRootId, ...(sid ? { storeId: sid } : {}) },
    cursor,
    limit,
  );
}

const cursorPromotes = new WeakMap<object, { ep: number; map: Map<string, () => void> }>();

/** Records a foreground hit for an in-flight or completed cursor-page feed lookahead. */
export function consumeFeedCursorPrefetch(
  api: object,
  scope: HistoryScope,
  cursor: FeedCursor,
  limit: number,
  fallbackStoreId?: string,
): void {
  const pk = buildFeedPrefetchKey(scope, cursor, limit, fallbackStoreId);
  const rec = cursorPromotes.get(api);
  const fn = rec && rec.ep === getSwarmWipeEpoch() ? rec.map.get(pk) : undefined;
  if (fn) {
    rec!.map.delete(pk);
    fn();
  } else {
    void getSharedPrefetch()?.consume(pk);
  }
}

function feedCacheKeys(
  scope: HistoryScope,
  cursor: FeedCursor | null,
  limit: number,
  overrideRootId?: string,
  cache?: SwarmOfflineCacheLike | null,
  storeId?: string,
): { readonly key: string; readonly scopeKey: string; readonly kind: 'feed' | 'thread' } | null {
  if (!cacheMatchesStore(cache, storeId ?? scope.storeId)) return null;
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

function parseFeedReadMarkers(raw: unknown): Record<string, number> | undefined {
  if (!isRec(raw)) return undefined;
  let out: Record<string, number> | undefined;
  for (const k of Object.keys(raw)) {
    if (!k || k === '__proto__' || k === 'constructor' || k === 'prototype') continue;
    const v = raw[k];
    if (typeof v === 'number' && Number.isSafeInteger(v) && v >= 0) (out ??= {})[k] = v;
  }
  return out;
}

function parseFeedPagePayload(scope: HistoryScope, data: Record<string, unknown>, fromCache = false): HistoryPageResult {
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
  if (scope.kind === 'channel' && isRec(data['reply_summaries'])) {
    for (const n of items) feedNodeSource.set(n, data);
  }
  const nextCursor = parseFeedCursor(data['next_cursor']);
  const hasMore = data['has_more'] === true && nextCursor !== null;
  const prov = getProvenanceParsers();
  const hasRawProv = hasRawProvenance(scope, data);
  const derivedGoals = prov ? prov.parseDerivedGoalsMap(data['derived_goals']) : undefined;
  const threadOrigins = scope.kind === 'thread' && Array.isArray(data['thread_origins'])
    ? (prov ? prov.parseOriginMessages(data['thread_origins']) : (data['thread_origins'].length === 0 ? EMPTY_ORIGINS : undefined))
    : undefined;
  const childBranches = scope.kind === 'thread' && Array.isArray(data['child_branches'])
    ? data['child_branches'].map(parseBranchNode).filter((n): n is NodeRecord => n !== null)
    : [];
  const rawHead = data['head_ts'];
  const headTs = isFin(rawHead) && rawHead >= 0 ? rawHead : undefined;
  const readMarkers = parseFeedReadMarkers(data['read_markers']);
  const storeUid = typeof data['store_uid'] === 'string' ? data['store_uid'].trim() : '';
  const page: HistoryPageResult = {
    root,
    items,
    edges,
    ...(replySummaries.size > 0 ? { replySummaries } : {}),
    hasMore,
    nextCursor: hasMore ? nextCursor : null,
    ...(rootId ? { rootId } : {}),
    ...(rawChannel ? { channel: rawChannel } : {}),
    ...(derivedGoals && derivedGoals.size > 0 ? { derivedGoals } : {}),
    ...(threadOrigins !== undefined ? { threadOrigins } : {}),
    ...(childBranches.length > 0 ? { childBranches } : {}),
    ...(isRec(data['reactions']) ? { reactions: data['reactions'] } : {}),
    ...(readMarkers ? { readMarkers } : {}),
    ...(storeUid ? { storeUid } : {}),
    ...(fromCache ? { fromCache: true } : {}),
    ...(headTs !== undefined ? { headTs } : {}),
  };
  if (hasRawProv && !prov) pendingProvPages.add(page);
  const dg = scope.kind === 'channel' ? data['derived_goals'] : null;
  if (prov) pendingMetaReserve.clear();
  else if (isRec(dg)) {
    for (const [k, v] of Object.entries(dg)) {
      if (Array.isArray(v) && v.length && pendingMetaReserve.size < 256) {
        pendingMetaReserve.set(k, v.some((g) => isRec(g) && Array.isArray(g['waiting_on']) && g['waiting_on'].length) ? 2 : 1);
      }
    }
  }
  return page;
}

const EMPTY_ORIGINS: readonly OriginMessageRef[] = Object.freeze([]);
const pendingProvPages = new WeakSet<object>();
const pendingMetaReserve = new Map<string, 1 | 2>();
let provLoadP: Promise<SwarmProvenanceParsers> | null = null;

/** Returns reserved footer row count (0..2) while lazy provenance parsers hydrate a cached feed page. */
export function readPendingMetaReserve(id: string): 0 | 1 | 2 {
  return pendingMetaReserve.get(id) ?? 0;
}

function hasRawProvenance(scope: HistoryScope, data: Record<string, unknown>): boolean {
  const dg = data['derived_goals'];
  if (isRec(dg) && Object.keys(dg).length > 0) return true;
  return scope.kind === 'thread' && Array.isArray(data['thread_origins']) && data['thread_origins'].length > 0;
}

export const hasPendingProvenance = (page: HistoryPageResult): boolean => pendingProvPages.has(page);

export function ensureProvenanceParsers(): Promise<SwarmProvenanceParsers> {
  const cur = getProvenanceParsers();
  if (cur) return Promise.resolve(cur);
  return provLoadP ?? (provLoadP = import('./provenance.js').then(
    (m) => getProvenanceParsers() ?? {
      parseDerivedGoalsMap: m.parseDerivedGoalsMap,
      parseOriginMessages: m.parseOriginMessages,
      bindFeedProvenance: m.bindFeedProvenance,
    },
    (err) => { provLoadP = null; throw err; },
  ));
}

async function parseFeedPageAsync(scope: HistoryScope, data: Record<string, unknown>, fromCache = false): Promise<HistoryPageResult> {
  if (!getProvenanceParsers()) {
    const list = scope.kind === 'channel' ? data['posts'] : data['replies'];
    const hasWait = Array.isArray(list) && list.some((r) => isRec(r) && Array.isArray(r['waiting_on']) && r['waiting_on'].length > 0);
    if (hasWait || hasRawProvenance(scope, data)) await ensureProvenanceParsers().catch(() => undefined);
  }
  return parseFeedPagePayload(scope, data, fromCache);
}

export function createHttpHistoryApi(opts: {
  readonly client?: ImpClient;
  readonly fetchFn?: typeof fetch;
  readonly cache?: SwarmOfflineCacheLike | null;
  readonly getReadCache?: () => SwarmReadCacheLike | null;
  readonly isOnline?: () => boolean;
  readonly getPartition?: () => Partial<SwarmCachePartition> | undefined;
} = {}): SwarmHistoryApiClient {
  const client = opts.client ?? (opts.fetchFn ? createImpClient({ fetch: opts.fetchFn }) : null);
  const resolveCache = (): SwarmOfflineCacheLike | null =>
    opts.cache !== undefined ? opts.cache : (opts.fetchFn ? null : getSharedOfflineCache());
  const scopedCache = (scope: HistoryScope): { readonly raw: SwarmOfflineCacheLike | null; readonly cache: SwarmOfflineCacheLike | null; readonly part: SwarmCachePartition } => {
    const raw = resolveCache();
    const ov = opts.getPartition?.();
    const scSid = scope.storeId?.trim();
    const part = resolveSwarmPartition(raw, scSid || 'default', scSid && ov ? { ...ov, storeId: scSid } : ov);
    const ok = cacheMatchesStore(raw, part.storeId)
      && (!raw?.partition || (raw.partition.instanceId === part.instanceId && raw.partition.principalHash === part.principalHash));
    return { raw, cache: ok ? raw : null, part };
  };
  const isOnline = (): boolean =>
    opts.isOnline ? opts.isOnline() : globalThis.navigator?.onLine !== false;
  const peekRaw = (
    cache: SwarmOfflineCacheLike | null,
    scope: HistoryScope,
    cursor: FeedCursor | null,
    limit: number,
    sid: string,
  ): { readonly payload: Record<string, unknown>; readonly stale: boolean; readonly cacheKey: string; readonly fetchedAt?: number } | null => {
    const ck = feedCacheKeys(scope, cursor, limit, undefined, cache, sid);
    if (!cache || !ck) return null;
    let hit = peekSwarmPage<unknown>(cache, ck.key, sid);
    let cacheKey = ck.key;
    if (!hit && scope.kind === 'thread') {
      const alias = peekSwarmPage<unknown>(cache, `alias:th:${encodeURIComponent(scope.threadRootId.trim())}`, sid);
      const rid = alias && isRec(alias.payload) && typeof alias.payload['rootId'] === 'string'
        ? alias.payload['rootId'].trim()
        : '';
      const ak = rid ? feedCacheKeys(scope, cursor, limit, rid, cache, sid) : null;
      if (ak) {
        hit = peekSwarmPage<unknown>(cache, ak.key, sid);
        cacheKey = ak.key;
      }
    }
    return hit && isRec(hit.payload)
      ? { payload: hit.payload, stale: hit.stale === true, cacheKey, ...(hit.fetchedAt !== undefined ? { fetchedAt: hit.fetchedAt } : {}) }
      : null;
  };
  const scopedUrl = (scope: HistoryScope, cursor: FeedCursor | null, limit: number, sid: string): string => {
    const urlScope = !scope.storeId?.trim() && sid !== 'default' ? { ...scope, storeId: sid } : scope;
    return buildFeedPageUrl(urlScope, cursor, limit);
  };
  const isUrlFresh = (cache: SwarmOfflineCacheLike | null, scope: HistoryScope, cursor: FeedCursor | null, limit: number, sid: string): boolean => {
    const fn = (cache as (SwarmOfflineCacheLike & { readonly isUrlFresh?: (u: string) => boolean }) | null)?.isUrlFresh;
    if (typeof fn !== 'function') return false;
    try { return fn(scopedUrl(scope, cursor, limit, sid)); } catch { return false; }
  };
  const resolveClient = (): ImpClient | null =>
    client ?? (typeof globalThis.fetch === 'function' ? getDefaultImpClient() : null);
  const api: SwarmHistoryApiClient = {
    ...(client ? { client } : {}),
    peekPage(req): HistoryPeekHit | null {
      const sc = scopedCache(req.scope);
      const raw = peekRaw(sc.cache, req.scope, req.cursor, req.limit, sc.part.storeId);
      const rc = sc.raw && !sc.cache ? null : opts.getReadCache?.();
      const url = rc?.peek ? scopedUrl(req.scope, req.cursor, req.limit, sc.part.storeId) : '';
      const rcHit = url ? rc!.peek!(url) : null;
      const fromRc = (): HistoryPeekHit | null => {
        if (!rcHit || !isRec(rcHit.data)) return null;
        if (req.scope.kind === 'channel') {
          stampFeedPayload(rcHit.data, rcHit.etag ?? '', rc, sc.part.storeId, url, rcHit);
        }
        const page = parseFeedPagePayload(req.scope, rcHit.data, true);
        if (isMismatchedChannelPage(req.scope, page)) return null;
        return {
          page, stale: !rcHit.fresh, ...(rcHit.fresh ? { fresh: true } : {}),
          cacheKey: `rc:${url}`, payloadRef: rcHit.data,
        };
      };
      if (rcHit?.fresh) {
        const hit = fromRc();
        if (hit) return hit;
      }
      if (raw) {
        const page = parseFeedPagePayload(req.scope, raw.payload, true);
        if (isMismatchedChannelPage(req.scope, page)) return null;
        const fresh = !raw.stale && isUrlFresh(sc.cache, req.scope, req.cursor, req.limit, sc.part.storeId);
        return {
          page, stale: raw.stale, ...(fresh ? { fresh: true } : {}), cacheKey: raw.cacheKey, payloadRef: raw.payload,
          ...(raw.fetchedAt !== undefined ? { fetchedAt: raw.fetchedAt } : {}),
        };
      }
      return fromRc();
    },
    async fetchNodeBody(req): Promise<HydratedNodeBody | null> {
      const id = req.id.trim();
      if (!id) return null;
      const activeClient = resolveClient();
      if (!activeClient) return null;
      const sc = scopedCache({ kind: 'thread', threadRootId: id, ...(req.storeId ? { storeId: req.storeId } : {}) });
      const rawSid = req.storeId?.trim() || sc.part.storeId;
      const sid = rawSid === 'default' ? '' : rawSid;
      const qs = sid ? `?store_id=${encodeURIComponent(sid)}` : '';
      const res = await singleFlightGet(activeClient, `/api/nodes/${encodeURIComponent(id)}/body${qs}`, {
        partition: sc.part,
        signal: req.signal,
        cache: sc.raw,
      });
      const j = res.json;
      if (!res.ok || !isRec(j) || j['id'] !== id || j['body_truncated'] === true || !isRec(j['body'])) return null;
      return {
        id,
        version: isFin(j['version']) ? j['version'] : 1,
        updatedAt: isFin(j['updated_at']) ? j['updated_at'] : 0,
        body: j['body'] as JsonObject,
      };
    },
    async fetchPage(req: HistoryPageRequest): Promise<HistoryPageResult> {
      const sc = scopedCache(req.scope);
      const sid = sc.part.storeId;
      let promoted = false;
      const onPromote = req.fetch && req.onPromote
        ? (): void => {
            if (promoted) return;
            promoted = true;
            req.onPromote!();
          }
        : undefined;
      if (req.cursor !== null && !req.signal.aborted) {
        if (onPromote) {
          const ep = getSwarmWipeEpoch();
          let rec = cursorPromotes.get(api);
          if (!rec || rec.ep !== ep) {
            rec = { ep, map: new Map() };
            cursorPromotes.set(api, rec);
          }
          const pk = buildFeedPrefetchKey(req.scope, req.cursor, req.limit, sid);
          rec.map.delete(pk);
          rec.map.set(pk, onPromote);
          if (rec.map.size > 64) rec.map.delete(rec.map.keys().next().value!);
        } else if (!req.fetch && !req.cacheOnly) {
          consumeFeedCursorPrefetch(api, req.scope, req.cursor, req.limit, sid);
        }
      }
      const cache = req.bypassCache ? null : sc.cache;
      const ck = feedCacheKeys(req.scope, req.cursor, req.limit, undefined, cache, sid);
      const storePayload = async (data: Record<string, unknown>, parsed: HistoryPageResult): Promise<string> => {
        if (!cache || !ck || isMismatchedChannelPage(req.scope, parsed)) return '';
        const resolvedRoot = req.scope.kind === 'thread' ? (parsed.rootId ?? req.scope.threadRootId).trim() : '';
        const target = req.scope.kind === 'thread' && resolvedRoot && resolvedRoot !== req.scope.threadRootId.trim()
          ? (feedCacheKeys(req.scope, req.cursor, req.limit, resolvedRoot, cache, sid) ?? ck)
          : ck;
        const ok = await cache.putPage({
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
        return ok ? target.key : '';
      };
      const fetchNetwork = async (
        signal?: AbortSignal,
        fallback?: Record<string, unknown>,
        fallbackKey?: string,
      ): Promise<{ readonly page: HistoryPageResult; readonly notModified: boolean }> => {
        const activeClient = resolveClient();
        if (!activeClient) throw new Error('fetch unavailable');
        const part = sc.part;
        const url = scopedUrl(req.scope, req.cursor, req.limit, part.storeId);
        const myEpoch = getSwarmWipeEpoch();
        let res;
        try {
          res = await singleFlightGet(activeClient, url, {
            partition: part,
            signal,
            bypassCache: req.bypassCache,
            cache: sc.raw,
            cacheKey: fallbackKey,
            ...(req.priority ? { priority: req.priority } : {}),
            ...(req.fetch ? { fetch: req.fetch, ...(onPromote ? { onPromote } : {}) } : {}),
            ...(fallback !== undefined ? { fallbackJson: fallback } : {}),
          });
        } catch (err) {
          if (!isAbortError(err) && (!isOnline() || err instanceof TypeError) && cache) {
            throw offlineUncachedErr();
          }
          throw err;
        }
        if (res.status === 404 && req.scope.kind === 'thread') {
          return { page: { root: null, items: EMPTY_NODES, edges: EMPTY_EDGES, hasMore: false, nextCursor: null, notFound: true }, notModified: false };
        }
        if (!res.ok) throw new Error(`GET /api/feed failed (${res.status})`);
        const rc = sc.raw && !sc.cache ? null : opts.getReadCache?.();
        const fbHit = req.bypassCache ? null : undefined;
        if (res.notModified && isRec(res.json)) {
          if (req.scope.kind === 'channel') {
            stampFeedPayload(res.json, res.etag, rc, part.storeId, url, fbHit);
          }
          return { page: await parseFeedPageAsync(req.scope, res.json), notModified: true };
        }
        if (!isRec(res.json)) throw new Error('Invalid /api/feed payload');
        if (req.scope.kind === 'channel') {
          stampFeedPayload(res.json, res.etag, rc, part.storeId, url, fbHit);
        }
        const parsed = await parseFeedPageAsync(req.scope, res.json);
        if (!signal?.aborted && getSwarmWipeEpoch() === myEpoch) {
          const storedKey = await storePayload(res.json, parsed);
          if (!signal?.aborted && getSwarmWipeEpoch() === myEpoch) {
            recordSwarmEtag(activeClient, part, url, storedKey ? res.etag : '', cache, storedKey);
          }
        }
        return { page: parsed, notModified: false };
      };

      if (cache && ck) {
        const warm = peekRaw(cache, req.scope, req.cursor, req.limit, sid);
        let payload = warm?.payload ?? null;
        let stale = warm?.stale ?? false;
        let hitKey = warm?.cacheKey ?? ck.key;
        if (!payload) {
          let hit = await cache.getPage<unknown>(ck.key).catch(() => null);
          if (!hit && req.scope.kind === 'thread') {
            const alias = await cache.getPage<unknown>(`alias:th:${encodeURIComponent(req.scope.threadRootId.trim())}`).catch(() => null);
            const rootId = alias && isRec(alias.payload) && typeof alias.payload['rootId'] === 'string'
              ? alias.payload['rootId'].trim()
              : '';
            const ak = rootId ? feedCacheKeys(req.scope, req.cursor, req.limit, rootId, cache, sid) : null;
            if (ak) {
              hit = await cache.getPage<unknown>(ak.key).catch(() => null);
              hitKey = ak.key;
            }
          }
          if (hit && isRec(hit.payload)) { payload = hit.payload; stale = hit.stale === true; }
        }
        if (payload) {
          const parsed = await parseFeedPageAsync(req.scope, payload, true);
          const fresh = !stale && isUrlFresh(cache, req.scope, req.cursor, req.limit, sid);
          if (!req.cacheOnly && !fresh && isOnline() && (req.cursor === null || stale)) {
            const reval = fetchNetwork(req.signal, payload, hitKey).then((freshRes) => {
              if (!freshRes.notModified) req.onRevalidated?.(freshRes.page);
              return freshRes.notModified ? parsed : freshRes.page;
            });
            if (req.priority === 'low') return reval;
            void reval.catch(() => undefined);
          }
          if (req.cacheOnly && !req.fetch && req.cursor !== null && !req.signal.aborted) {
            consumeFeedCursorPrefetch(api, req.scope, req.cursor, req.limit, sid);
          }
          return parsed;
        }
        if (req.cacheOnly || !isOnline()) throw offlineUncachedErr();
      } else if (req.cacheOnly) {
        throw offlineUncachedErr();
      }
      return (await fetchNetwork(req.signal)).page;
    },
  };
  return api;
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

/** Maps an outbox `PendingStatus` to its immediate (0 ms) inline badge (specs/offline.md §5.4). */
export function formatPendingBadge(status?: PendingStatus, ctx?: CommitBadgeContext): CommitBadge {
  return resolveCommitBadge(status ?? 'queued', ctx) ?? { state: 'pending', label: 'Pending', tone: 'neutral' };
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
  const rerender = (): void => untrack(() => {
    const feed = article.isConnected
      ? article.closest?.('imp-feed') as (HTMLElement & Partial<FeedBottomHost>) | null
      : null;
    if (feed?.pinned && feed.jumpToLatest && feed.scrollerElement !== undefined) {
      preserveFeedBottom(feed as FeedBottomHost, () => {
        const prev = article.querySelector(OB_BAR_SEL);
        renderInlineOutboxBar(doc, article, w.msg, w.hooks);
        return article.querySelector(OB_BAR_SEL) !== prev;
      });
    } else {
      renderInlineOutboxBar(doc, article, w.msg, w.hooks);
    }
  });
  queueMicrotask(() => {
    armed = true;
    if (article.isConnected === false) dispose();
    else if (!w.hooks.signal.aborted) rerender();
  });
  w.stop = effect(() => {
    try { void ob.outbox.value; } catch { /* capability-guarded state */ }
    try { void ob.sync.value; } catch { /* ignore */ }
    if (first) { first = false; return; }
    if (w.hooks.signal.aborted || (armed && article.isConnected === false)) { dispose(); return; }
    rerender();
  }, { signal: hooks.signal });
}

const OB_BAR_SEL = ':scope > [data-part="outbox-bar"], :scope > [data-part="fail-bar"]';
const PB_SEL = '[data-part="pending-badge"]';

function renderInlineOutboxBar(doc: Document, article: HTMLElement, msg: GraphMessage, hooks: InlineOutboxHooks): void {
  const prev = article.querySelector<HTMLElement>(OB_BAR_SEL);
  const isFail = msg.status === 'failed';
  if (!msg.pending && !isFail) {
    delete article.dataset['commitState'];
    prev?.remove();
    return;
  }
  const ob = hooks.outboxState ?? null;
  const list = ob ? peekInlineOutbox(ob) : [];
  const entry = msg.clientOpId ? list.find((e) => e.clientOpId === msg.clientOpId) : undefined;
  const st: PendingStatus = entry?.status ?? msg.pendingStatus ?? (isFail ? 'failed' : 'queued');
  if (st === 'acked' && !isFail) {
    delete article.dataset['commitState'];
    const oldPb = article.querySelector<HTMLElement>(PB_SEL);
    if (oldPb) oldPb.hidden = true;
    prev?.remove();
    return;
  }
  const off = ob ? isSwarmSyncOffline(ob.sync.peek()) : false;
  const parked = st === 'queued' && Boolean(entry && collectParkedOpIds(list).has(entry.clientOpId));
  const info = formatPendingBadge(st, { offline: off, attempts: parked ? 1 : entry?.attempts, needsProbe: entry?.needsProbe });
  const unsent = Boolean(entry && entry.status === 'queued' && entry.attempts === 0 && !entry.needsProbe);
  const compact = article.dataset['compact'] === 'true';
  const im = compact ? null : article.querySelector<HTMLElement>(':scope > imp-message');
  article.dataset['commitState'] = info.state;
  const pb = (compact ? article : im)?.querySelector<ImpBadge>(PB_SEL);
  if (pb) {
    pb.tone = info.tone;
    pb.dataset['commitState'] = info.state;
    if (compact) pb.textContent = info.label;
    else if (pb.lastChild && pb.lastChild.textContent !== info.label) pb.lastChild.textContent = info.label;
  }
  const sigKey = `${st}|${info.state}|${msg.clientOpId ?? ''}|${unsent ? 1 : 0}|${off ? 1 : 0}|${msg.errorMessage ?? ''}|${entry?.conflict?.serverVersion ?? ''}`;
  if (prev && (prev.dataset['obSig'] === sigKey || (prev.dataset['obMode'] === 'edit' && st === prev.dataset['outboxStatus']))) return;
  prev?.remove();

  // Live Pending uses the existing inline header/compact [data-part="pending-badge"] (0 extra row / 0 CLS on ack).
  if (!isFail && (!ob || (info.state === 'pending' && (compact || Boolean(im))))) return;

  const bar = doc.createElement('div');
  bar.className = isFail ? 'swarm-fail-bar' : 'swarm-outbox-bar';
  bar.dataset['part'] = isFail ? 'fail-bar' : 'outbox-bar';
  bar.dataset['outboxStatus'] = st;
  bar.dataset['commitState'] = info.state;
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
    const b = doc.createElement('imp-badge') as ImpBadge;
    b.variant = 'soft'; b.size = 'sm'; b.tone = info.tone; b.dataset['part'] = 'outbox-badge';
    b.dataset['commitState'] = info.state; b.textContent = info.label;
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

// --- Embedded `/api/feed` reaction + SSE delta cache (no cold-boot table scan) ---

export type ReactionDeltaSub = (
  fn: (ev: Extract<InboundSyncEvent, { readonly kind: 'delta' | 'resync' }>) => void,
  signal?: AbortSignal,
  tables?: readonly string[],
) => () => void;

export interface EmbeddedReactionHub {
  readonly rx: Map<string, TableRowRecord>;
  readonly seqs: Map<string, number>;
  readonly cat: Map<string, TableRowRecord>;
  readonly rxSig: Signal<StateQueryResult<TableRowRecord>>;
  readonly catSig: Signal<readonly TableRowRecord[]>;
  seq: number;
}

const RX_TBL = 'message_reactions', CAT_TBL = 'reaction_catalog';
export const EMPTY_RX_QR: StateQueryResult<TableRowRecord> = Object.freeze({
  items: Object.freeze([]), completeness: 'complete', totalKnown: 0, totalExact: 0,
  hasMore: false, asOfSeq: 0, nextCursor: null, loadMore: async () => undefined,
});
const RX_HUBS = new WeakMap<object, EmbeddedReactionHub>();
const rxOwner = (s: object): object => ((s as { readonly sync?: object }).sync) ?? s;
const rxQr = (m: ReadonlyMap<string, TableRowRecord>, asOfSeq: number): StateQueryResult<TableRowRecord> => {
  const items = m.size ? Object.freeze([...m.values()]) : EMPTY_RX_QR.items;
  return { ...EMPTY_RX_QR, items, totalKnown: items.length, totalExact: items.length, asOfSeq };
};
const trimRx = (h: EmbeddedReactionHub): void => {
  while (h.rx.size > 2048) { const k = h.rx.keys().next().value!; h.rx.delete(k); h.seqs.delete(k); }
};
const putRx = (h: EmbeddedReactionHub, pk: string, row: TableRowRecord, seq: number): void => {
  h.rx.delete(pk); h.rx.set(pk, row); h.seqs.set(pk, seq);
};
export const getEmbeddedReactionHub = (s: object): EmbeddedReactionHub | undefined => RX_HUBS.get(rxOwner(s));

export function bindEmbeddedReactionDelta(s: object, sub: ReactionDeltaSub, sig: AbortSignal): () => void {
  if (sig.aborted) return () => {};
  const key = rxOwner(s);
  let h = RX_HUBS.get(key);
  if (!h) RX_HUBS.set(key, h = { rx: new Map(), seqs: new Map(), cat: new Map(), rxSig: signal(EMPTY_RX_QR), catSig: signal(EMPTY_RX_QR.items), seq: 0 });
  const unsub = sub((ev) => {
    if (sig.aborted) return;
    if (ev.kind === 'resync') {
      const n = ev.headSeq ?? 0, hadR = h.rx.size > 0, hadC = h.cat.size > 0;
      h.seq = n; h.rx.clear(); h.seqs.clear(); h.cat.clear();
      if (hadR || h.rxSig.peek().asOfSeq !== n) h.rxSig.value = rxQr(h.rx, n);
      if (hadC) h.catSig.value = EMPTY_RX_QR.items;
      return;
    }
    if (ev.lastSeq > h.seq) h.seq = ev.lastSeq;
    let dR = false, dC = false;
    for (const op of ev.ops) {
      const tbl = op.kind === 'table_put' ? op.row.table : op.kind === 'table_patch' || op.kind === 'table_delete' ? op.table : '';
      if (tbl !== RX_TBL && tbl !== CAT_TBL) continue;
      const isR = tbl === RX_TBL, pk = String(op.kind === 'table_put' ? op.row.pk : (op as { pk: string | number }).pk);
      if (op.kind === 'table_put') {
        if (isR) { putRx(h, pk, op.row, ev.lastSeq); trimRx(h); dR = true; } else { h.cat.set(pk, op.row); dC = true; }
      } else if (op.kind === 'table_patch') {
        const m = isR ? h.rx : h.cat, cur = m.get(pk);
        if (cur) {
          const fields = { ...cur.fields };
          for (const [k, v] of Object.entries(op.fields)) v === undefined ? delete fields[k] : (fields[k] = v);
          m.set(pk, { ...cur, fields, ...(op.version !== undefined && { version: op.version }) });
          if (isR) { h.seqs.set(pk, ev.lastSeq); dR = true; } else dC = true;
        }
      } else if (isR) { h.seqs.delete(pk); h.rx.delete(pk); dR = true; }
      else if (h.cat.delete(pk)) dC = true;
    }
    if (dR) h.rxSig.value = rxQr(h.rx, h.seq);
    if (dC) h.catSig.value = h.cat.size ? Object.freeze([...h.cat.values()]) : EMPTY_RX_QR.items;
  }, sig, [RX_TBL, CAT_TBL]);
  const stop = (): void => { unsub(); if (RX_HUBS.get(key) === h) RX_HUBS.delete(key); };
  sig.addEventListener('abort', stop, { once: true });
  return stop;
}

export function applyEmbeddedReactionPage(
  s: object,
  raw: Readonly<Record<string, unknown>> | undefined,
  pageIds: readonly string[],
  minLiveSeq: number,
  parseItem: (mid: string, item: Record<string, unknown>, out: Map<string, TableRowRecord>) => void,
): void {
  const h = RX_HUBS.get(rxOwner(s));
  if (!h) return;
  const page = new Set([...pageIds, ...Object.keys(raw ?? {})].map((x) => x.trim()).filter(Boolean));
  if (!page.size) return;
  const inc = new Map<string, TableRowRecord>();
  for (const [k, list] of Object.entries(raw ?? {})) {
    const mid = k.trim();
    if (mid && Array.isArray(list)) for (const it of list) if (it && typeof it === 'object') parseItem(mid, it as Record<string, unknown>, inc);
  }
  let dirty = false;
  for (const [pk, r] of [...h.rx]) {
    if (page.has(String(r.fields['message_id'] ?? '')) && !inc.has(pk) && (h.seqs.get(pk) ?? 0) <= minLiveSeq) {
      h.rx.delete(pk); h.seqs.delete(pk); dirty = true;
    }
  }
  for (const [pk, r] of inc) {
    const p = h.rx.get(pk)?.fields, f = r.fields;
    if (p && p['label'] === f['label'] && p['image_url'] === f['image_url'] && p['created_at'] === f['created_at']) continue;
    putRx(h, pk, r, h.seqs.get(pk) ?? 0); dirty = true;
  }
  if (h.rx.size > 2048) { trimRx(h); dirty = true; }
  if (dirty) h.rxSig.value = rxQr(h.rx, h.seq);
}

export function bindLiveHistory(
  state: object, bus: { readonly liveResyncGen: ReadonlySignal<number> }, useLive: boolean, sig: AbortSignal, owner: unknown,
  onPageReactions: (rx: Readonly<Record<string, unknown>> | undefined, ids: readonly string[], startSeq: number) => void,
) {
  return {
    rxHooks: { getStartSeq: () => (getEmbeddedReactionHub(bus) ?? getEmbeddedReactionHub(state))?.seq ?? 0, onPageReactions },
    watchResync(fn: () => void): void {
      if (!useLive) return;
      let p = bus.liveResyncGen.peek();
      effect(() => { const g = bus.liveResyncGen.value; if (g !== p) { p = g; fn(); } }, { signal: sig, owner: owner as never });
    },
  };
}
