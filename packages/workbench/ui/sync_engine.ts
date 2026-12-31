// Lazy single-leader progressive Tier 1-3 sync engine & SSE-driven inactive/hidden-tab data refresh (RC S9b).
import { effect } from '@imp/core/reactive';
import type { HostConstraintHint } from '@imp/core/prefetch';
import { type LeaderLock, getWebStorage, parseDomainRevEtag } from '@imp/core/idb';
import {
  FORCE_REVALIDATE_HEADER,
  type DomainInvalidationEvent,
  type EventsPageResultLike,
  type IncomingTreesQueryLike,
  type IncomingTreesResultLike,
  type OfflineCache,
  type ReadCache,
  type ReadCachePeekResult,
  type SeedRootFenceLike,
  type SeedRootItemLike,
  type StoreEventLike,
  resolveChannelHeadUrl,
  resolveViewProjectionUrl,
} from './offline_cache';
import type { DirectStoreBinding } from './direct_store';

let dsModP: Promise<typeof import('./direct_store')> | null = null;
const loadDsMod = (): Promise<typeof import('./direct_store')> =>
  (dsModP ??= import('./direct_store'));

/** Newest thread count synced as `primary` for plugin-owned or muted channels; older threads trickle as `archive`. */
export const PLUGIN_PRIMARY_THREAD_CAP = 150;

const MAX_INCOMING_TREES_ROOTS = 50;
const MAX_SNAPSHOT_READS = 64;
const DEFAULT_TIER3_BATCH_SIZE = 20;
const DEFAULT_TREE_LIMIT = 75;
const DEFAULT_MAX_QUERY_BYTES = 512 * 1024;
const MAX_SYNCED_THREADS_PERSIST = 2_000;
const MAX_PENDING_ARCHIVE_PERSIST = 500;
const MAX_CHANNEL_PAGES_PER_PASS = 20;
const MAX_EVENTS_PAGES_PER_PASS = 6;
const MAX_RESYNC_RETRIES = 2;
const MAX_CONSECUTIVE_ERRORS = 5;
const DEFAULT_HIDDEN_TELEMETRY_STOP_MS = 10 * 60 * 1_000;
const EXPENSIVE_EFFECTIVE_TYPES: ReadonlySet<string> = new Set(['slow-2g', '2g']);
const ROOT_EXCLUDE_TAGS: readonly string[] = Object.freeze(['superseded', 'ephemeral', 'deleted']);
const ROOT_EXCLUDE_OUT_EDGE_KINDS: readonly string[] = Object.freeze(['replies_to', 'forked_from']);
const FENCE_REJECT_REASONS: ReadonlySet<string> = new Set([
  'rev_epoch',
  'acl_epoch',
  'store_uid',
  'schema_version',
  'viewer_scope',
]);
const VALID_CHANNEL_TAG_RE = /^[a-z0-9:._/-]+$/;

const TREE_QUERY_DEFAULTS: IncomingTreesQueryLike = Object.freeze({
  edge_kinds: Object.freeze(['replies_to']),
  exclusion: Object.freeze({ exclude_tags: Object.freeze(['superseded']) }),
  limit: DEFAULT_TREE_LIMIT,
});

// Volatile actor heartbeat/telemetry keys matching server rev_table.rs so timestamp-only heartbeats trigger 0 refreshes.
const VOLATILE_HEARTBEAT_KEYS: ReadonlySet<string> = new Set([
  'heartbeat',
  'heartbeat_at',
  'heartbeat_at_ms',
  'heartbeat_ms',
  'heartbeat_seq',
  'last_heartbeat',
  'last_heartbeat_at',
  'last_heartbeat_ms',
  'last_seen',
  'last_seen_age_secs',
  'last_seen_at',
  'last_seen_at_ms',
  'last_seen_ms',
  'last_ping_ms',
  'now_ms',
  'updated_at',
  'updated_at_ms',
  'seen_at',
  'seen_at_ms',
  'ts',
  'ts_ms',
  'timestamp',
  'timestamp_ms',
  'tick',
  'seq',
  'uptime_ms',
  'uptime_secs',
  'rss_kb',
  'rss_bytes',
  'cpu_pct',
  'lease_expires_at',
  'lease_expires_at_ms',
]);

const PURE_NOISE_TAGS: ReadonlySet<string> = new Set(['agent_heartbeat', 'heartbeat', 'trace']);

const FAST_DOMAINS: ReadonlySet<string> = new Set(['waiting', 'inbox', 'views', 'diff', 'channels']);
const MEDIUM_DOMAINS: ReadonlySet<string> = new Set(['tasks', 'flywheel', 'goals']);
const TELEMETRY_DOMAINS: ReadonlySet<string> = new Set(['agents', 'quota', 'models']);

export interface SyncEngineChannelInfo {
  readonly id: string;
  readonly isPlugin?: boolean;
  readonly muted?: boolean;
  readonly unread?: number;
  readonly threadIds?: readonly string[];
}

export interface SyncEnginePageInfo {
  readonly id: string;
  readonly plugin: string;
  readonly nav?: string;
  readonly mode?: string;
  readonly entryUrl?: string;
  readonly styleBundleUrl?: string;
}

export interface SyncEngineConnectionHint {
  readonly saveData?: boolean;
  readonly effectiveType?: string;
  readonly type?: string;
}

export interface SyncEngineBroadcastChannelLike {
  onmessage: ((ev: { readonly data: unknown }) => void) | null;
  postMessage(data: unknown): void;
  close(): void;
}

export interface SyncEngineCoalesceConfig {
  readonly fastActive?: number;
  readonly mediumActive?: number;
  readonly slowActive?: number;
  readonly fastHidden?: number;
  readonly mediumHidden?: number;
  readonly slowHidden?: number;
}

export interface ChannelTierRule {
  readonly id: string;
  readonly primaryLimit: number;
  readonly allowArchive: boolean;
}

export interface SyncChannelCursor {
  beforeTs?: number;
  beforeId?: string;
  primaryCount: number;
  primaryDone?: boolean;
  pendingArchive?: string[];
  pendingNextTs?: number;
  pendingNextId?: string;
  pendingExhausted?: boolean;
  done: boolean;
}

export interface MonoChannelCursor {
  beforeTs?: number;
  beforeId?: string;
  primaryCount: number;
  primaryDone?: boolean;
}

export interface PersistedSyncCursor {
  readonly v: 1;
  storeUid: string;
  schemaVersion: number;
  revEpoch: string;
  aclEpoch: number;
  eventsSeq: number;
  tier1Done: boolean;
  tier2Done: boolean;
  syncedThreads: string[];
  channelCursors: Record<string, SyncChannelCursor>;
  monoChannelCursors: Record<string, MonoChannelCursor>;
  archivePaused: boolean;
}

export interface SyncEngineStats {
  readonly started: boolean;
  readonly isLeader: boolean;
  readonly disposed: boolean;
  readonly authPaused: boolean;
  readonly paused: boolean;
  readonly archivePausedForHeadroom: boolean;
  readonly resyncCount: number;
  readonly deltaRequests: number;
  readonly treeBatches: number;
  readonly viewRefreshes: number;
  readonly consecutiveErrors: number;
  readonly cursor: Readonly<PersistedSyncCursor>;
}

export interface SyncEngineClientLike {
  readonly fetch: (path: string, init?: RequestInit) => Promise<Response>;
  readonly onActivity?: ((listener: (state: { readonly reads: number; readonly mutations: number; readonly authRequired: boolean }) => void, maxLowReads?: 1 | 2) => () => void) | undefined;
}

export interface SyncEngineOptions {
  readonly instanceId: string;
  readonly principalHash: string;
  readonly storeId: string;
  readonly connectionId?: string;
  readonly client: SyncEngineClientLike;
  readonly readCache: ReadCache | null;
  readonly offlineCache: OfflineCache | null;
  readonly leaderLock: LeaderLock;
  readonly storage?: Storage | null;
  readonly channelFactory?: ((name: string) => SyncEngineBroadcastChannelLike) | null;
  readonly window?: Window | null;
  readonly document?: Document | null;
  readonly signal?: AbortSignal;
  readonly getDirectBinding: () => DirectStoreBinding | null;
  /**
   * Optional live SSE watermark used when no persisted sync cursor exists yet,
   * so the first `events_page` does not replay historical pre-boot ACL events
   * and wipe a freshly committed same-boot IDB checkpoint.
   */
  readonly getInitialSinceSeq?: (storeId: string) => number;
  readonly getActiveView: () => string;
  readonly getActiveChannel: () => string;
  readonly getChannels: () => readonly SyncEngineChannelInfo[];
  readonly getEnabledPages: () => readonly SyncEnginePageInfo[];
  readonly getPinnedNavPages: () => readonly SyncEnginePageInfo[];
  readonly getDisabledPlugins: () => readonly string[];
  readonly isPluginLoaded?: (pluginName: string) => boolean;
  readonly isOnline: () => boolean;
  readonly isHidden: () => boolean;
  readonly isP0Busy?: () => boolean;
  readonly isInputPending?: () => boolean;
  readonly isFrame?: () => boolean;
  readonly demoMode?: boolean;
  readonly getConnection?: () => SyncEngineConnectionHint | null;
  readonly getHostConstraints?: () => HostConstraintHint | null;
  readonly now?: () => number;
  readonly tier2StartDelayMs?: number;
  readonly tier3BatchSize?: number;
  readonly tier3aPaceMs?: number;
  readonly tier3bPaceMs?: number;
  readonly preemptYieldMs?: number;
  readonly hiddenTelemetryStopMs?: number;
  readonly coalesceMs?: SyncEngineCoalesceConfig;
  readonly onAuthRequired?: () => void;
}

export interface SyncEngine {
  start(): void;
  noteUserActivity(opts?: { readonly threadId?: string; readonly priority?: 'tap' | 'nav' | 'write' }): void;
  onDomainInvalidated(ev: DomainInvalidationEvent): void;
  onStoreEvent(storeId: string, ev: StoreEventLike): void;
  onReconnect(storeId?: string, reason?: string): void;
  onVisibilityChange(hidden: boolean): void;
  setScope(scope: { readonly principalHash?: string; readonly storeId?: string; readonly connectionId?: string }): void;
  purge(storeId?: string): void;
  stats(): SyncEngineStats;
  dispose(): void;
}

interface PriorityFetchInit extends RequestInit {
  readonly priority?: 'high' | 'low' | 'auto';
}

type CoalesceBucket = 'fast' | 'medium' | 'slow';
type StepOutcome = 'ok' | 'more' | 'aborted' | 'quota' | 'terminal';
type LowFetchResult =
  | { readonly kind: 'ok'; readonly resp: Response }
  | { readonly kind: 'aborted' | 'quota' };
type LowStoreFetchResult =
  | { readonly kind: 'ok'; readonly resp: Response; readonly storeBase: string }
  | { readonly kind: 'aborted' | 'quota' };

interface TaggedPageData {
  readonly items: readonly Record<string, unknown>[];
  readonly rootItems?: ReadonlyMap<string, SeedRootItemLike>;
  readonly exhausted: boolean;
  readonly nextBeforeTs?: number;
  readonly nextBeforeId?: string;
}

type TaggedPageOutcome =
  | { readonly kind: 'ok'; readonly page: TaggedPageData }
  | { readonly kind: 'aborted' | 'quota' | 'terminal' };

type ResolveChannelsOutcome =
  | { readonly kind: 'ok'; readonly channels: readonly SyncEngineChannelInfo[] }
  | { readonly kind: 'aborted' | 'quota' | 'reset' };

interface MonolithFeedPage {
  readonly roots: readonly string[];
  readonly postCount: number;
  readonly hasMore: boolean;
  readonly nextBeforeTs?: number;
  readonly nextBeforeId?: string;
}

type MonolithFeedPageOutcome =
  | { readonly kind: 'ok'; readonly page: MonolithFeedPage }
  | { readonly kind: 'aborted' | 'quota' | 'reset' | 'forbidden' | 'not_found' };

const isProtoKey = (k: string): boolean =>
  k === '__proto__' || k === 'constructor' || k === 'prototype';
const sameStoreUid = (a: string, b: string): boolean => {
  if (!a || !b || a === b) return true;
  const tok = (u: string): string => u.replace(/[^A-Za-z0-9_-]/g, '').slice(0, 12);
  if (a.length === 12 && b.length > 12) return tok(b) === a;
  if (b.length === 12 && a.length > 12) return tok(a) === b;
  return false;
};

const isObj = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);
const asTrim = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');
const isSafeInt = (v: unknown): v is number =>
  typeof v === 'number' && Number.isSafeInteger(v) && v >= 0;
const isRetryableHttpStatus = (status: number): boolean =>
  status >= 500 || status === 408 || status === 429;
const parseHeaderInt = (headers: Headers, name: string): number => {
  const raw = headers.get(name)?.trim() ?? '';
  if (!/^\d+$/.test(raw)) return 0;
  const n = Number(raw);
  return Number.isSafeInteger(n) && n >= 0 ? n : 0;
};
const isNoStoreResponse = (resp: Response): boolean =>
  /(?:^|,)\s*no-store\b/i.test(resp.headers.get('cache-control') ?? '');
const extractResponseRootFence = (
  resp: Response,
  snapMeta?: { readonly storeUid?: string; readonly schemaVersion?: number; readonly seq?: number },
): SeedRootFenceLike | null => {
  if (isNoStoreResponse(resp)) return null;
  const pe = parseDomainRevEtag(resp.headers.get('etag'));
  if (!pe) return null;
  const store_uid = (resp.headers.get('x-imp-store-uid')?.trim() || snapMeta?.storeUid || pe.storeUid).trim();
  const schema_version = parseHeaderInt(resp.headers, 'x-imp-store-schema-version') || (snapMeta?.schemaVersion ?? 0);
  const rev_epoch = resp.headers.get('x-imp-rev-epoch')?.trim() ?? '';
  const viewer_scope = pe.viewerScope.trim();
  const acl_epoch = pe.viewerRev;
  const hdrSeq = parseHeaderInt(resp.headers, 'x-imp-store-seq');
  const asOfSeq = snapMeta?.seq && snapMeta.seq > 0 ? snapMeta.seq : hdrSeq;
  if (!store_uid || !schema_version || !rev_epoch || !viewer_scope || !asOfSeq) return null;
  return { store_uid, schema_version, rev_epoch, viewer_scope, acl_epoch, asOfSeq };
};
const rootFenceMatchesResult = (
  fence: SeedRootFenceLike | undefined,
  res: IncomingTreesResultLike,
): boolean => {
  if (!fence || fence.noStore === true) return false;
  const rUid = asTrim(res.store_uid);
  const fUid = asTrim(fence.store_uid);
  const uidMatch = fUid === rUid
    || (fUid.length === 12 && rUid.length > 12 && rUid.replace(/[^A-Za-z0-9_-]/g, '').slice(0, 12) === fUid);
  return uidMatch
    && fence.schema_version === res.schema_version
    && fence.rev_epoch === asTrim(res.rev_epoch)
    && fence.acl_epoch === res.acl_epoch
    && fence.asOfSeq > 0;
};
const isValidChannelTag = (tag: string): boolean =>
  tag.length <= 128
  && VALID_CHANNEL_TAG_RE.test(tag)
  && !tag.includes(':::')
  && !tag.includes('://')
  && !tag.startsWith(':')
  && !tag.endsWith(':');

/** G8-clean channel tiering derived purely from channel metadata (`main`/unmuted non-plugin vs plugin/muted). */
export function classifyChannelTiering(
  channels: readonly SyncEngineChannelInfo[],
): Map<string, ChannelTierRule> {
  const out = new Map<string, ChannelTierRule>();
  for (const ch of channels) {
    const id = ch.id.trim().toLowerCase();
    if (!id) continue;
    const capped = id !== 'main' && (ch.isPlugin === true || ch.muted === true);
    out.set(id, {
      id,
      primaryLimit: capped ? PLUGIN_PRIMARY_THREAD_CAP : Infinity,
      allowArchive: capped,
    });
  }
  if (!out.has('main')) {
    out.set('main', { id: 'main', primaryLimit: Infinity, allowArchive: false });
  }
  return out;
}

function stableSemanticDigest(raw: unknown): string {
  if (!isObj(raw)) return JSON.stringify(raw) ?? '';
  const keys = Object.keys(raw)
    .filter((k) => !VOLATILE_HEARTBEAT_KEYS.has(k) && raw[k] !== undefined)
    .sort();
  return `{${keys.map((k) => `${JSON.stringify(k)}:${isObj(raw[k]) ? stableSemanticDigest(raw[k]) : (JSON.stringify(raw[k]) ?? 'null')}`).join(',')}}`;
}

/** Returns true when a Store SSE event is volatile heartbeat/lease/trace noise that must not trigger background reads. */
export function isVolatileHeartbeatEvent(
  ev: StoreEventLike,
  agentDigests: Map<string, string>,
): boolean {
  const kind = asTrim(ev.kind).toLowerCase();
  if (!kind) return true;
  if (
    kind === 'agent.heartbeat'
    || kind.startsWith('heartbeat')
    || kind.startsWith('lease.')
    || kind.includes('.lease.')
    || kind.startsWith('trace.')
    || kind.startsWith('agent.trace')
    || kind.startsWith('wake.')
  ) {
    return true;
  }
  const payload = isObj(ev.payload) ? ev.payload : null;
  const target = asTrim(ev.target);
  const rawId = (payload ? asTrim(payload['id']) : '') || target.replace(/^node:/, '');
  const tags = payload && Array.isArray(payload['tags'])
    ? payload['tags'].filter((t): t is string => typeof t === 'string')
    : [];
  if (tags.length > 0 && tags.every((t) => PURE_NOISE_TAGS.has(t.toLowerCase()))) {
    return true;
  }
  if (
    kind === 'node.put'
    && (rawId.startsWith('agent:') || (tags.includes('actor') && tags.includes('agent')))
    && payload
    && isObj(payload['body'])
  ) {
    const sig = `${[...tags].sort().join(',')}|${stableSemanticDigest(payload['body'])}`;
    const prev = agentDigests.get(rawId);
    if (prev === sig) return true;
    if (agentDigests.size > 512 && !agentDigests.has(rawId)) {
      const oldest = agentDigests.keys().next().value;
      if (oldest !== undefined) agentDigests.delete(oldest);
    }
    agentDigests.set(rawId, sig);
  }
  return false;
}

function defaultIsFrame(win: Window | null | undefined): boolean {
  if (!win) return false;
  try {
    if (win.frameElement != null) return true;
    if (win.top && win.top !== win.self) return true;
  } catch {
    return true;
  }
  return false;
}

function isQuotaExceededError(err: unknown): boolean {
  if (!err || typeof err !== 'object') return false;
  const rec = err as { readonly name?: unknown; readonly code?: unknown; readonly message?: unknown };
  return (
    rec.name === 'QuotaExceededError'
    || rec.code === 22
    || rec.code === 1014
    || (typeof rec.message === 'string' && /quotaexceeded/i.test(rec.message))
  );
}

function isAbortError(err: unknown): boolean {
  return err instanceof DOMException
    ? err.name === 'AbortError'
    : (isObj(err) && err['name'] === 'AbortError');
}

function emptyCursor(): PersistedSyncCursor {
  return {
    v: 1,
    storeUid: '',
    schemaVersion: 0,
    revEpoch: '',
    aclEpoch: 0,
    eventsSeq: 0,
    tier1Done: false,
    tier2Done: false,
    syncedThreads: [],
    channelCursors: {},
    monoChannelCursors: {},
    archivePaused: false,
  };
}

function parseCursor(raw: string | null): PersistedSyncCursor {
  if (!raw) return emptyCursor();
  try {
    const o: unknown = JSON.parse(raw);
    if (!isObj(o) || o['v'] !== 1) return emptyCursor();
    const chRaw = isObj(o['channelCursors']) ? o['channelCursors'] : {};
    const channelCursors: Record<string, SyncChannelCursor> = {};
    for (const [k, v] of Object.entries(chRaw)) {
      if (isProtoKey(k) || !isObj(v)) continue;
      const pendingArchive = Array.isArray(v['pendingArchive'])
        ? v['pendingArchive'].filter((s): s is string => typeof s === 'string' && s.trim().length > 0).slice(0, MAX_PENDING_ARCHIVE_PERSIST)
        : undefined;
      channelCursors[k] = {
        ...(typeof v['beforeTs'] === 'number' && Number.isFinite(v['beforeTs']) ? { beforeTs: Math.trunc(v['beforeTs']) } : {}),
        ...(typeof v['beforeId'] === 'string' && v['beforeId'] ? { beforeId: v['beforeId'] } : {}),
        primaryCount: isSafeInt(v['primaryCount']) ? v['primaryCount'] : 0,
        ...(v['primaryDone'] === true ? { primaryDone: true } : {}),
        ...(pendingArchive !== undefined ? { pendingArchive } : {}),
        ...(typeof v['pendingNextTs'] === 'number' && Number.isFinite(v['pendingNextTs']) ? { pendingNextTs: Math.trunc(v['pendingNextTs']) } : {}),
        ...(typeof v['pendingNextId'] === 'string' && v['pendingNextId'] ? { pendingNextId: v['pendingNextId'] } : {}),
        ...(typeof v['pendingExhausted'] === 'boolean' ? { pendingExhausted: v['pendingExhausted'] } : {}),
        done: v['done'] === true,
      };
    }
    const monoRaw = isObj(o['monoChannelCursors']) ? o['monoChannelCursors'] : {};
    const monoChannelCursors: Record<string, MonoChannelCursor> = {};
    for (const [k, v] of Object.entries(monoRaw)) {
      if (isProtoKey(k) || !isObj(v)) continue;
      monoChannelCursors[k] = {
        ...(typeof v['beforeTs'] === 'number' && Number.isFinite(v['beforeTs']) ? { beforeTs: Math.trunc(v['beforeTs']) } : {}),
        ...(typeof v['beforeId'] === 'string' && v['beforeId'] ? { beforeId: v['beforeId'] } : {}),
        primaryCount: isSafeInt(v['primaryCount']) ? v['primaryCount'] : 0,
        ...(v['primaryDone'] === true ? { primaryDone: true } : {}),
      };
    }
    return {
      v: 1,
      storeUid: asTrim(o['storeUid']),
      schemaVersion: isSafeInt(o['schemaVersion']) ? o['schemaVersion'] : 0,
      revEpoch: asTrim(o['revEpoch']),
      aclEpoch: isSafeInt(o['aclEpoch']) ? o['aclEpoch'] : 0,
      eventsSeq: isSafeInt(o['eventsSeq']) ? o['eventsSeq'] : 0,
      tier1Done: o['tier1Done'] === true,
      tier2Done: o['tier2Done'] === true,
      syncedThreads: Array.isArray(o['syncedThreads'])
        ? o['syncedThreads'].filter((s): s is string => typeof s === 'string' && s.trim().length > 0).slice(-MAX_SYNCED_THREADS_PERSIST)
        : [],
      channelCursors,
      monoChannelCursors,
      archivePaused: o['archivePaused'] === true,
    };
  } catch {
    return emptyCursor();
  }
}

function isCacheableViewClassNode(node: unknown): boolean {
  if (!isObj(node) || !isObj(node['body'])) return false;
  const b = node['body'];
  if (b['tainted'] === true || b['ring'] === 'ring3b' || b['paradigm'] === 'imp.frame@1') return false;
  const caps = isObj(b['capabilities']) ? b['capabilities'] : null;
  if (caps?.['tainted'] === true) return false;
  const lc = asTrim(b['lifecycle']).toLowerCase();
  return !lc || lc === 'active' || lc === 'deprecated';
}

function extractRootMessageIds(
  items: readonly Record<string, unknown>[],
  channelId?: string,
): string[] {
  const roots: string[] = [];
  const onlyMain = channelId === 'main';
  for (const node of items) {
    const id = asTrim(node['id']);
    if (!id) continue;
    if (onlyMain && Array.isArray(node['tags'])) {
      let hasMain = false;
      let hasOtherChannel = false;
      for (const t of node['tags']) {
        if (typeof t !== 'string') continue;
        const low = t.trim().toLowerCase();
        if (!low.startsWith('channel:')) continue;
        if (low === 'channel:main') hasMain = true;
        else hasOtherChannel = true;
      }
      if (hasOtherChannel && !hasMain) continue;
    }
    const body = isObj(node['body']) ? node['body'] : null;
    const replyTo = body ? asTrim(body['reply_to']) : '';
    const threadId = body ? asTrim(body['thread_id']) : '';
    if (replyTo || (threadId && threadId !== id)) continue;
    roots.push(id);
  }
  return roots;
}

function buildChannelRootQuery(
  cid: string,
  knownChannelIds: readonly string[],
  limit: number,
  cur?: { readonly beforeTs?: number; readonly beforeId?: string },
): Record<string, unknown> {
  const isMain = cid === 'main';
  const excludeTags = [...ROOT_EXCLUDE_TAGS];
  if (isMain) {
    const seen = new Set(excludeTags);
    for (const raw of knownChannelIds) {
      const other = raw.trim().toLowerCase();
      if (!other || other === 'main') continue;
      const tag = `channel:${other}`;
      if (!seen.has(tag) && isValidChannelTag(tag)) {
        seen.add(tag);
        excludeTags.push(tag);
      }
    }
  }
  const extra: Record<string, unknown> = {
    ...(isMain ? {} : { require_tags: [`channel:${cid}`] }),
    exclusion: { exclude_tags: excludeTags },
    exclude_out_edge_kinds: [...ROOT_EXCLUDE_OUT_EDGE_KINDS],
    limit,
  };
  if (cur?.beforeTs !== undefined) {
    extra['before_ts'] = cur.beforeTs;
    if (cur.beforeId) extra['before_id'] = cur.beforeId;
  }
  return extra;
}

function isTaggedPageDone(pg: TaggedPageData, chCur: SyncChannelCursor): boolean {
  const nextTs = pg.nextBeforeTs;
  const nextId = pg.nextBeforeId;
  if (pg.exhausted || pg.items.length === 0 || nextTs === undefined) return true;
  if (chCur.beforeTs === undefined) return false;
  return nextTs > chCur.beforeTs
    || (nextTs === chCur.beforeTs && (!nextId || (chCur.beforeId !== undefined && nextId >= chCur.beforeId)));
}

function clearPendingArchive(chCur: SyncChannelCursor): void {
  delete chCur.pendingArchive;
  delete chCur.pendingNextTs;
  delete chCur.pendingNextId;
  delete chCur.pendingExhausted;
}

function stagePendingArchive(
  chCur: SyncChannelCursor,
  archiveBatch: readonly string[],
  pg: TaggedPageData,
  pageDone: boolean,
): void {
  clearPendingArchive(chCur);
  if (archiveBatch.length > MAX_PENDING_ARCHIVE_PERSIST) {
    // Keep cursor pinned at the current page so remaining roots are re-read after this slice drains.
    chCur.pendingArchive = archiveBatch.slice(0, MAX_PENDING_ARCHIVE_PERSIST);
    return;
  }
  chCur.pendingArchive = [...archiveBatch];
  chCur.pendingExhausted = pageDone;
  if (!pageDone && pg.nextBeforeTs !== undefined) {
    chCur.pendingNextTs = pg.nextBeforeTs;
    if (pg.nextBeforeId) chCur.pendingNextId = pg.nextBeforeId;
  }
}

function advanceChannelCursor(
  chCur: SyncChannelCursor,
  nextTs: number | undefined,
  nextId: string | undefined,
  pageDone: boolean,
): void {
  if (pageDone || nextTs === undefined) {
    chCur.done = true;
    return;
  }
  chCur.beforeTs = nextTs;
  if (nextId) chCur.beforeId = nextId;
  else delete chCur.beforeId;
}

function commitPendingArchiveAdvance(chCur: SyncChannelCursor): void {
  const hasAdvance = chCur.pendingExhausted !== undefined;
  const done = chCur.pendingExhausted === true;
  const nextTs = chCur.pendingNextTs;
  const nextId = chCur.pendingNextId;
  clearPendingArchive(chCur);
  if (hasAdvance) advanceChannelCursor(chCur, nextTs, nextId, done);
}

function monolithThreadUrl(threadId: string, storeId: string): string {
  const qs = storeId && storeId !== 'default'
    ? `limit=${DEFAULT_TREE_LIMIT}&store_id=${encodeURIComponent(storeId)}&thread_root_id=${encodeURIComponent(threadId)}`
    : `limit=${DEFAULT_TREE_LIMIT}&thread_root_id=${encodeURIComponent(threadId)}`;
  return `/api/feed?${qs}`;
}

function monolithFeedPageUrl(
  cid: string,
  storeId: string,
  beforeTs?: number,
  beforeId?: string,
): string {
  if (beforeTs === undefined) return resolveChannelHeadUrl(cid, storeId);
  const parts: string[] = [];
  if (beforeId) parts.push(`before_id=${encodeURIComponent(beforeId)}`);
  parts.push(`before_ts=${encodeURIComponent(String(beforeTs))}`);
  parts.push(`channel=${encodeURIComponent(cid)}`);
  parts.push(`limit=${DEFAULT_TREE_LIMIT}`);
  if (storeId && storeId !== 'default') parts.push(`store_id=${encodeURIComponent(storeId)}`);
  return `/api/feed?${parts.join('&')}`;
}

function parseMonolithFeedPage(data: unknown): MonolithFeedPage {
  if (!isObj(data)) return { roots: [], postCount: 0, hasMore: false };
  const posts = Array.isArray(data['posts']) ? data['posts'] : [];
  const summaries = isObj(data['reply_summaries']) ? data['reply_summaries'] : null;
  const seen = new Set<string>();
  const roots: string[] = [];
  for (let i = posts.length - 1; i >= 0; i--) {
    const post = posts[i];
    if (!isObj(post)) continue;
    const id = asTrim(post['id']);
    if (!id || isProtoKey(id) || seen.has(id)) continue;
    const body = isObj(post['body']) ? post['body'] : null;
    const replyTo = body ? asTrim(body['reply_to']) : '';
    const threadId = body ? asTrim(body['thread_id']) : '';
    if (replyTo || (threadId && threadId !== id)) continue;
    if (!summaries || !Object.hasOwn(summaries, id)) continue;
    const sum = summaries[id];
    const count = isObj(sum) && typeof sum['count'] === 'number' && Number.isFinite(sum['count']) ? sum['count'] : 0;
    if (count <= 0) continue;
    seen.add(id);
    roots.push(id);
  }
  const hasMore = data['has_more'] === true;
  const nc = hasMore && isObj(data['next_cursor']) ? data['next_cursor'] : null;
  const rawTs = nc?.['before_ts'];
  const nextBeforeTs = typeof rawTs === 'number' && Number.isFinite(rawTs) ? Math.trunc(rawTs) : undefined;
  const nextBeforeId = nc ? asTrim(nc['before_id']) : '';
  return {
    roots,
    postCount: posts.length,
    hasMore: hasMore && nextBeforeTs !== undefined && posts.length > 0,
    ...(nextBeforeTs !== undefined ? { nextBeforeTs } : {}),
    ...(nextBeforeId ? { nextBeforeId } : {}),
  };
}

function isMonoPageDone(pg: MonolithFeedPage, curBeforeTs?: number, curBeforeId?: string): boolean {
  if (!pg.hasMore || pg.postCount === 0 || pg.nextBeforeTs === undefined) return true;
  if (curBeforeTs === undefined) return false;
  return pg.nextBeforeTs > curBeforeTs
    || (pg.nextBeforeTs === curBeforeTs && (!pg.nextBeforeId || (curBeforeId !== undefined && pg.nextBeforeId >= curBeforeId)));
}

interface ParsedMonolithChannels {
  readonly hasItems: boolean;
  readonly itemIds: ReadonlySet<string>;
  readonly hiddenIds: ReadonlySet<string>;
  readonly entries: readonly SyncEngineChannelInfo[];
  readonly stringIds: readonly string[];
}

function parseMonolithChannelsPayload(data: unknown): ParsedMonolithChannels {
  const itemIds = new Set<string>();
  const hiddenIds = new Set<string>();
  const entries: SyncEngineChannelInfo[] = [];
  const stringIds: string[] = [];
  if (!isObj(data)) return { hasItems: false, itemIds, hiddenIds, entries, stringIds };
  const hasItems = Array.isArray(data['items']);
  if (hasItems) {
    for (const raw of data['items'] as unknown[]) {
      if (!isObj(raw)) continue;
      const id = asTrim(raw['id']).toLowerCase();
      if (!id || isProtoKey(id)) continue;
      itemIds.add(id);
      if (raw['visible'] === false) {
        hiddenIds.add(id);
        continue;
      }
      entries.push({
        id,
        isPlugin: Boolean(asTrim(raw['plugin']) || raw['source'] === 'plugin'),
        muted: raw['muted'] === true,
        ...(typeof raw['unread'] === 'number' && Number.isFinite(raw['unread']) ? { unread: raw['unread'] } : {}),
      });
    }
  }
  if (Array.isArray(data['channels'])) {
    for (const raw of data['channels']) {
      if (typeof raw !== 'string') continue;
      const id = raw.trim().toLowerCase();
      if (!id || isProtoKey(id)) continue;
      stringIds.push(id);
    }
  }
  return { hasItems, itemIds, hiddenIds, entries, stringIds };
}

export function createSyncEngine(opts: SyncEngineOptions): SyncEngine {
  const now = opts.now ?? (() => Date.now());
  const storage = opts.storage ?? null;
  const tier2DelayMs = Math.max(0, opts.tier2StartDelayMs ?? 150);
  const tier3BatchSize = Math.max(1, Math.min(MAX_INCOMING_TREES_ROOTS, opts.tier3BatchSize ?? DEFAULT_TIER3_BATCH_SIZE));
  const tier3aPaceMs = Math.max(0, opts.tier3aPaceMs ?? 120);
  const tier3bPaceMs = Math.max(0, opts.tier3bPaceMs ?? 350);
  const preemptYieldMs = Math.max(0, opts.preemptYieldMs ?? 250);
  const hiddenTelemetryStopMs = Math.max(1_000, opts.hiddenTelemetryStopMs ?? DEFAULT_HIDDEN_TELEMETRY_STOP_MS);
  const coalesce = {
    fastActive: opts.coalesceMs?.fastActive ?? 1_500,
    mediumActive: opts.coalesceMs?.mediumActive ?? 6_000,
    slowActive: opts.coalesceMs?.slowActive ?? 20_000,
    fastHidden: opts.coalesceMs?.fastHidden ?? 5_000,
    mediumHidden: opts.coalesceMs?.mediumHidden ?? 15_000,
    slowHidden: opts.coalesceMs?.slowHidden ?? 45_000,
  };

  let principalHash = opts.principalHash;
  let storeId = opts.storeId || 'default';
  let connectionId = opts.connectionId ?? '';

  const scopeSuffix = (): string =>
    `${opts.instanceId}:${principalHash}:${storeId}${connectionId ? `:${connectionId}` : ''}`;
  const cursorStorageKey = (): string => `imp-ui-v2:sync:${scopeSuffix()}`;
  const lockName = (): string => `sync:${scopeSuffix()}`;
  const bcName = (): string => `imp-ui-v2:sync-bc:${scopeSuffix()}`;

  let started = false;
  let disposed = false;
  let isLeader = false;
  let authPaused = false;
  let archivePausedForHeadroom = false;
  let resyncCount = 0;
  let deltaRequests = 0;
  let treeBatches = 0;
  let viewRefreshes = 0;
  let consecutiveErrors = 0;
  let yieldUntilMs = 0;
  let hiddenSinceMs: number | null = opts.isHidden() ? now() : null;
  let deferredTelemetry = false;
  let monolithThread404 = false;
  let monoChannelsFetched = false;
  let monoChannelsForceFetch = false;
  let scopeEpoch = 0;
  let discoveredChannels: SyncEngineChannelInfo[] | null = null;

  let cursor: PersistedSyncCursor = parseCursor(readStorageItem(cursorStorageKey()));
  let syncedSet = new Set<string>(cursor.syncedThreads);
  const monoHeadScanned = new Set<string>();
  const priorityThreads: string[] = [];
  const pendingArchiveRoots = new Map<string, SeedRootItemLike>();
  const warmedBundles = new Set<string>();
  const agentDigests = new Map<string, string>();

  function stashPendingArchiveRoots(
    ids: readonly string[],
    source?: ReadonlyMap<string, SeedRootItemLike>,
  ): void {
    if (!source || source.size === 0) return;
    for (const id of ids) {
      const item = source.get(id);
      if (!item) continue;
      pendingArchiveRoots.delete(id);
      pendingArchiveRoots.set(id, item);
      while (pendingArchiveRoots.size > MAX_PENDING_ARCHIVE_PERSIST) {
        const oldest = pendingArchiveRoots.keys().next().value;
        if (oldest === undefined) break;
        pendingArchiveRoots.delete(oldest);
      }
    }
  }

  let runAc: AbortController | null = null;
  let chunkAc: AbortController | null = null;
  let wakeLeaderLoop: (() => void) | null = null;
  let needsDeltaPass = true;
  let deltaReqGen = 0;
  let deltaInFlight = 0;
  let deltaConfirmed = false;
  let needsProgressivePass = true;
  let backoffUntilMs = 0;

  const pendingByBucket: Record<CoalesceBucket, Set<string>> = {
    fast: new Set(),
    medium: new Set(),
    slow: new Set(),
  };
  const readyDomains = new Set<string>();
  const pendingThreadIds = new Set<string>();
  const readyThreadIds = new Set<string>();
  const coalesceTimers = new Map<CoalesceBucket, ReturnType<typeof setTimeout>>();
  const activeTimers = new Set<ReturnType<typeof setTimeout>>();
  let bc: SyncEngineBroadcastChannelLike | null = null;

  const hasArchiveHeadroom = (): boolean =>
    !opts.offlineCache?.quotaPressured && opts.offlineCache?.archiveHeadroomOk?.() !== false;
  const hasReadyRefreshes = (): boolean => readyDomains.size > 0 || readyThreadIds.size > 0;

  function clearPendingRefreshes(): void {
    pendingByBucket.fast.clear();
    pendingByBucket.medium.clear();
    pendingByBucket.slow.clear();
    readyDomains.clear();
    pendingThreadIds.clear();
    readyThreadIds.clear();
  }

  function promoteBucket(bucket: CoalesceBucket): void {
    const src = pendingByBucket[bucket];
    for (const d of src) readyDomains.add(d);
    src.clear();
    if (bucket === 'fast') {
      for (const tid of pendingThreadIds) readyThreadIds.add(tid);
      pendingThreadIds.clear();
    }
  }

  function readStorageItem(key: string): string | null {
    if (!storage) return null;
    try { return storage.getItem(key); } catch { return null; }
  }

  function writeStorageItem(key: string, val: string): void {
    if (!storage) return;
    try { storage.setItem(key, val); } catch { /* quota/storage degraded */ }
  }

  function removeStorageItem(key: string): void {
    if (!storage) return;
    try { storage.removeItem(key); } catch { /* ignore */ }
  }

  function persistCursor(): void {
    if (disposed || authPaused) return;
    cursor.syncedThreads = [...syncedSet].slice(-MAX_SYNCED_THREADS_PERSIST);
    cursor.archivePaused = archivePausedForHeadroom;
    writeStorageItem(cursorStorageKey(), JSON.stringify(cursor));
    try {
      bc?.postMessage({ type: 'cursor', scope: scopeSuffix(), eventsSeq: cursor.eventsSeq, syncedCount: syncedSet.size });
    } catch { /* ignore */ }
  }

  function reloadCursorFromStorage(): void {
    cursor = parseCursor(readStorageItem(cursorStorageKey()));
    syncedSet = new Set<string>(cursor.syncedThreads);
    archivePausedForHeadroom = cursor.archivePaused;
  }

  function clearAllTimers(): void {
    for (const t of coalesceTimers.values()) clearTimeout(t);
    coalesceTimers.clear();
    for (const t of activeTimers) clearTimeout(t);
    activeTimers.clear();
  }

  function openBc(): void {
    closeBc();
    const factory = opts.channelFactory;
    if (factory === null) return;
    try {
      if (factory) {
        bc = factory(bcName());
      } else if (typeof BroadcastChannel === 'function') {
        const raw = new BroadcastChannel(bcName());
        let h: ((ev: { readonly data: unknown }) => void) | null = null;
        bc = {
          get onmessage() { return h; },
          set onmessage(fn) { h = fn; raw.onmessage = fn ? (ev) => fn({ data: ev.data }) : null; },
          postMessage: (data) => raw.postMessage(data),
          close: () => raw.close(),
        };
      }
      if (bc) {
        bc.onmessage = (ev) => {
          if (disposed || !isObj(ev.data)) return;
          if (ev.data['scope'] !== scopeSuffix()) return;
          if (ev.data['type'] === 'purge') {
            handleAuthOrPurge(false);
          } else if (!isLeader && ev.data['type'] === 'cursor') {
            reloadCursorFromStorage();
          }
        };
      }
    } catch {
      bc = null;
    }
  }

  function closeBc(): void {
    if (bc) {
      try { bc.onmessage = null; bc.close(); } catch { /* ignore */ }
      bc = null;
    }
  }

  function getConnection(): SyncEngineConnectionHint | null {
    if (opts.getConnection) return opts.getConnection();
    try {
      const nav = (opts.window?.navigator ?? globalThis.navigator) as (Navigator & {
        readonly connection?: SyncEngineConnectionHint | null;
      }) | undefined;
      return nav?.connection ?? null;
    } catch {
      return null;
    }
  }

  function getHostConstraints(): HostConstraintHint | null {
    if (opts.getHostConstraints) return opts.getHostConstraints();
    try {
      const hint = (globalThis as Record<symbol, unknown>)[Symbol.for('imp.prefetch.hint.v1')];
      return isObj(hint) ? (hint as HostConstraintHint) : null;
    } catch {
      return null;
    }
  }

  function isEnvironmentAllowed(): boolean {
    if (disposed || authPaused || opts.demoMode === true) return false;
    const inFrame = opts.isFrame ? opts.isFrame() : defaultIsFrame(opts.window);
    if (inFrame) return false;
    if (!opts.isOnline()) return false;
    const conn = getConnection();
    if (conn) {
      if (conn.saveData === true || conn.type === 'none') return false;
      const eff = asTrim(conn.effectiveType).toLowerCase();
      if (eff && EXPENSIVE_EFFECTIVE_TYPES.has(eff)) return false;
    }
    const hc = getHostConstraints();
    if (hc?.lowData === true || hc?.lowPower === true) return false;
    return true;
  }

  function signalWake(): void {
    const fn = wakeLeaderLoop;
    wakeLeaderLoop = null;
    fn?.();
  }

  function sleepBounded(ms: number, sig: AbortSignal): Promise<void> {
    if (ms <= 0 || sig.aborted || disposed) return Promise.resolve();
    return new Promise<void>((resolve) => {
      const done = (): void => {
        clearTimeout(t);
        activeTimers.delete(t);
        sig.removeEventListener('abort', done);
        resolve();
      };
      const t = setTimeout(done, ms);
      activeTimers.add(t);
      sig.addEventListener('abort', done, { once: true });
    });
  }

  let clientBusy = false;
  let ownLowPostInFlight = 0;
  const unsubClientActivity = opts.client.onActivity?.((act) => {
    if (disposed) return;
    const extMutations = Math.max(0, act.mutations - ownLowPostInFlight);
    clientBusy = act.reads > 0 || extMutations > 0;
    if (act.authRequired) {
      handleAuthOrPurge(true);
      opts.onAuthRequired?.();
      return;
    }
    if (clientBusy) {
      engine.noteUserActivity({ priority: extMutations > 0 ? 'write' : 'tap' });
    } else {
      signalWake();
    }
  }, 1);

  async function waitForPreemptionClear(sig: AbortSignal): Promise<boolean> {
    while (!sig.aborted && !disposed && isEnvironmentAllowed()) {
      const remaining = yieldUntilMs - now();
      const busy = clientBusy || opts.isP0Busy?.() === true || opts.isInputPending?.() === true;
      if (remaining <= 0 && !busy) return true;
      await sleepBounded(Math.max(10, Math.min(250, remaining > 0 ? remaining : 25)), sig);
    }
    return false;
  }

  async function runLowFetch(
    method: string,
    sig: AbortSignal,
    exec: (localSig: AbortSignal) => Promise<Response>,
  ): Promise<LowFetchResult> {
    if (sig.aborted || disposed || !isEnvironmentAllowed()) return { kind: 'aborted' };
    const localAc = new AbortController();
    chunkAc = localAc;
    const onParentAbort = (): void => localAc.abort();
    sig.addEventListener('abort', onParentAbort, { once: true });
    const isNonGet = !/^(GET|HEAD)$/i.test(method);
    if (isNonGet) ownLowPostInFlight++;
    try {
      const resp = await exec(localAc.signal);
      if (resp.status === 401) {
        handleAuthOrPurge(true);
        opts.onAuthRequired?.();
        return { kind: 'aborted' };
      }
      return { kind: 'ok', resp };
    } catch (err) {
      if (isAbortError(err)) return { kind: 'aborted' };
      if (isQuotaExceededError(err)) {
        archivePausedForHeadroom = true;
        persistCursor();
        return { kind: 'quota' };
      }
      throw err;
    } finally {
      if (isNonGet) ownLowPostInFlight = Math.max(0, ownLowPostInFlight - 1);
      sig.removeEventListener('abort', onParentAbort);
      if (chunkAc === localAc) chunkAc = null;
    }
  }

  function lowFetch(
    url: string,
    init: PriorityFetchInit,
    sig: AbortSignal,
  ): Promise<LowFetchResult> {
    return runLowFetch(init.method ?? 'GET', sig, (localSig) =>
      opts.client.fetch(url, { ...init, priority: 'low', signal: localSig } as RequestInit),
    );
  }

  async function lowStoreFetch(
    binding: DirectStoreBinding,
    subPath: string,
    init: PriorityFetchInit,
    sig: AbortSignal,
  ): Promise<LowStoreFetchResult> {
    const m = await loadDsMod();
    let storeBase: string;
    try {
      storeBase = m.resolveStoreEntry(binding, storeId).storeBase;
    } catch (err) {
      if (isObj(err) && err['status'] === 404) {
        return { kind: 'ok', resp: new Response(null, { status: 404 }), storeBase: '' };
      }
      throw err;
    }
    const res = await runLowFetch(init.method ?? 'GET', sig, (localSig) =>
      m.storeFetch(
        opts.client,
        binding,
        storeId,
        `${m.STORE_V1}${subPath}`,
        { ...init, priority: 'low', signal: localSig } as RequestInit,
      ),
    );
    return res.kind === 'ok' ? { kind: 'ok', resp: res.resp, storeBase } : res;
  }

  function observeMonolithFence(uid: string, sv: number): boolean {
    const nextUid = asTrim(uid);
    const nextSv = isSafeInt(sv) ? sv : 0;
    const uidChanged = Boolean(cursor.storeUid) && Boolean(nextUid) && !sameStoreUid(cursor.storeUid, nextUid);
    const svChanged = cursor.schemaVersion > 0 && nextSv > 0 && cursor.schemaVersion !== nextSv;
    if (uidChanged || svChanged) {
      if (nextUid) cursor.storeUid = nextUid;
      if (nextSv > 0) cursor.schemaVersion = nextSv;
      cursor.tier2Done = false;
      cursor.syncedThreads = [];
      cursor.monoChannelCursors = {};
      syncedSet.clear();
      monoChannelsFetched = false;
      monoChannelsForceFetch = false;
      monoHeadScanned.clear();
      needsProgressivePass = true;
      persistCursor();
      return true;
    }
    let updated = false;
    if (nextUid && (!cursor.storeUid || (cursor.storeUid.length === 12 && nextUid.length > 12))) {
      cursor.storeUid = nextUid;
      updated = true;
    }
    if (nextSv > 0 && cursor.schemaVersion === 0) {
      cursor.schemaVersion = nextSv;
      updated = true;
    }
    if (updated) persistCursor();
    return false;
  }

  function observeMonolithPeekFence(hit: ReadCachePeekResult | null | undefined): boolean {
    return hit ? observeMonolithFence(hit.storeUid, hit.schemaVersion) : false;
  }

  function observeMonolithRespFence(resp: Response): boolean {
    const pe = parseDomainRevEtag(resp.headers.get('etag'));
    const uid = resp.headers.get('x-imp-store-uid')?.trim() || pe?.storeUid || '';
    const sv = parseHeaderInt(resp.headers, 'x-imp-store-schema-version');
    return observeMonolithFence(uid, sv);
  }

  async function readCachedEntry(url: string): Promise<ReadCachePeekResult | null> {
    if (!opts.readCache) return null;
    const l1 = opts.readCache.peek(url);
    if (l1) return l1;
    if (!opts.readCache.getReadCache) return null;
    return await opts.readCache.getReadCache(url);
  }

  function markThreadSynced(id: string): void {
    const clean = id.trim();
    if (!clean) return;
    syncedSet.delete(clean);
    syncedSet.add(clean);
    while (syncedSet.size > MAX_SYNCED_THREADS_PERSIST) {
      const oldest = syncedSet.values().next().value;
      if (!oldest) break;
      syncedSet.delete(oldest);
    }
  }

  async function runDirectEventsDelta(binding: DirectStoreBinding, sig: AbortSignal, resyncDepth = 0): Promise<StepOutcome> {
    const startGen = deltaReqGen;
    deltaInFlight++;
    try {
      let pages = 0;
      while (pages < MAX_EVENTS_PAGES_PER_PASS && !sig.aborted && isEnvironmentAllowed()) {
        if (!(await waitForPreemptionClear(sig))) return 'aborted';
        pages++;
        const unboundCursor =
          cursor.eventsSeq === 0 && !cursor.storeUid && !cursor.revEpoch && cursor.aclEpoch === 0;
        const seedSeq = unboundCursor ? (opts.getInitialSinceSeq?.(storeId) ?? 0) : 0;
        const prevSeq = unboundCursor && isSafeInt(seedSeq) && seedSeq > 0 ? seedSeq : cursor.eventsSeq;
        const query: Record<string, unknown> = {
          since_seq: prevSeq,
          limit: 200,
          max_bytes: DEFAULT_MAX_QUERY_BYTES,
        };
        if (cursor.revEpoch) query['rev_epoch'] = cursor.revEpoch;
        if (cursor.aclEpoch > 0) query['acl_epoch'] = cursor.aclEpoch;

        const fetched = await lowStoreFetch(
          binding,
          '/query',
          {
            method: 'POST',
            cache: 'no-store',
            headers: { 'content-type': 'application/json', accept: 'application/json' },
            body: JSON.stringify({ op: 'events_page', query }),
          },
          sig,
        );
        if (fetched.kind !== 'ok') return fetched.kind;
        const { resp } = fetched;
        deltaRequests++;
        if (!resp.ok) {
          if (isRetryableHttpStatus(resp.status)) throw new Error(`events_page HTTP ${resp.status}`);
          return 'terminal';
        }
        const raw: unknown = await resp.json().catch(() => null);
        const page = isObj(raw) && isObj(raw['result']) ? (raw['result'] as unknown as EventsPageResultLike) : null;
        if (!page) return 'terminal';

        if (opts.readCache) {
          await opts.readCache.applyStoreEvents(page, { storeId });
        }
        const nextUid = asTrim(page.store_uid);
        const nextSv = isSafeInt(page.schema_version) ? page.schema_version : cursor.schemaVersion;
        const nextRe = asTrim(page.rev_epoch);
        const nextAcl = isSafeInt(page.acl_epoch) ? page.acl_epoch : cursor.aclEpoch;
        const nextSeq = isSafeInt(page.next_since) ? page.next_since : (isSafeInt(page.head_seq) ? page.head_seq : cursor.eventsSeq);

        if (page.resync_required === true) {
          resyncCount++;
          const reason = asTrim(page.resync_reason).toLowerCase();
          const wipeAll =
            reason === 'acl_changed'
            || reason === 'viewer_scope_changed'
            || reason === 'store_changed'
            || reason === 'schema_changed'
            || (Boolean(cursor.storeUid) && Boolean(nextUid) && cursor.storeUid !== nextUid)
            || (cursor.schemaVersion > 0 && nextSv > 0 && cursor.schemaVersion !== nextSv);
          if (wipeAll) {
            opts.readCache?.clearStore(storeId);
            await opts.offlineCache?.clearRemoteCache({ includeBlobs: false }).catch(() => undefined);
          }
          cursor = {
            v: 1,
            storeUid: nextUid,
            schemaVersion: nextSv,
            revEpoch: nextRe,
            aclEpoch: nextAcl,
            eventsSeq: isSafeInt(page.head_seq) ? page.head_seq : nextSeq,
            tier1Done: false,
            tier2Done: false,
            syncedThreads: [],
            channelCursors: {},
            monoChannelCursors: {},
            archivePaused: false,
          };
          syncedSet.clear();
          pendingArchiveRoots.clear();
          discoveredChannels = null;
          monoChannelsFetched = false;
          monoChannelsForceFetch = false;
          monoHeadScanned.clear();
          archivePausedForHeadroom = false;
          deltaConfirmed = false;
          needsProgressivePass = true;
          persistCursor();
          if (resyncDepth < MAX_RESYNC_RETRIES) {
            return await runDirectEventsDelta(binding, sig, resyncDepth + 1);
          }
          throw new Error('events_page resync retries exhausted');
        }

        if (nextUid) cursor.storeUid = nextUid;
        if (nextSv > 0) cursor.schemaVersion = nextSv;
        if (nextRe) cursor.revEpoch = nextRe;
        if (nextAcl > 0) cursor.aclEpoch = nextAcl;
        if (nextSeq > cursor.eventsSeq) cursor.eventsSeq = nextSeq;
        // Invalidate synced threads touched by delta events.
        if (Array.isArray(page.events)) {
          for (const ev of page.events) {
            const p = isObj(ev.payload) ? ev.payload : null;
            const id = (p ? asTrim(p['id']) : '') || asTrim(ev.target).replace(/^node:/, '');
            const dst = p ? asTrim(p['dst']).replace(/^node:/, '') : '';
            if (id) syncedSet.delete(id);
            if (dst) syncedSet.delete(dst);
          }
        }
        persistCursor();
        if (!page.has_more || nextSeq <= prevSeq) {
          if (!page.has_more && deltaReqGen === startGen) deltaConfirmed = true;
          return 'ok';
        }
        await sleepBounded(20, sig);
      }
      return sig.aborted || !isEnvironmentAllowed() ? 'aborted' : 'more';
    } finally {
      deltaInFlight = Math.max(0, deltaInFlight - 1);
    }
  }

  async function isFreshCachedRootRead(
    storeBase: string,
    payload: Record<string, unknown>,
    sig: AbortSignal,
  ): Promise<boolean | 'aborted'> {
    if (sig.aborted || disposed) return 'aborted';
    if (!opts.readCache) return false;
    try {
      const m = await loadDsMod();
      const resp = await opts.readCache.request(`${storeBase}${m.STORE_V1}/read`, {
        method: 'POST',
        cache: 'only-if-cached',
        headers: { 'content-type': 'application/json', accept: 'application/json' },
        body: JSON.stringify(payload),
        signal: sig,
      });
      if (!resp.ok) return false;
      const src = resp.headers.get('x-imp-read-cache');
      return src === 'l1' || src === 'l2';
    } catch (err) {
      if (isAbortError(err)) return 'aborted';
      return false;
    }
  }

  async function fetchMissingRootSnapshots(
    binding: DirectStoreBinding,
    rootIds: readonly string[],
    edgeKinds: readonly string[],
    out: Map<string, SeedRootItemLike>,
    sig: AbortSignal,
  ): Promise<'ok' | 'aborted' | 'quota' | 'terminal'> {
    if (!rootIds.length) return 'ok';
    const subPerRoot = 1 + edgeKinds.length;
    const maxRootsPerSnap = Math.max(1, Math.floor(MAX_SNAPSHOT_READS / subPerRoot));
    for (let off = 0; off < rootIds.length; off += maxRootsPerSnap) {
      if (sig.aborted || !isEnvironmentAllowed()) return 'aborted';
      if (!(await waitForPreemptionClear(sig))) return 'aborted';
      const snapIds = rootIds.slice(off, off + maxRootsPerSnap);
      const reads: Record<string, unknown>[] = [];
      for (const rid of snapIds) {
        reads.push({ Node: { id: rid } });
        for (const ek of edgeKinds) {
          reads.push({ Edges: { src: rid, dst: null, kind: ek } });
        }
      }
      const fetched = await lowStoreFetch(
        binding,
        '/read',
        {
          method: 'POST',
          cache: 'no-store',
          headers: { 'content-type': 'application/json', accept: 'application/json' },
          body: JSON.stringify({ op: 'read', read: { Snapshot: { reads } } }),
        },
        sig,
      );
      if (fetched.kind !== 'ok') return fetched.kind;
      const { resp } = fetched;
      if (!resp.ok) {
        if (isRetryableHttpStatus(resp.status)) throw new Error(`snapshot read HTTP ${resp.status}`);
        return 'terminal';
      }
      const raw: unknown = await resp.json().catch(() => null);
      if (!isObj(raw) || raw['body_truncated'] === true) break;
      const snapRes = isObj(raw['result']) && isObj(raw['result']['Snapshot']) ? raw['result']['Snapshot'] : null;
      if (!snapRes || !Array.isArray(snapRes['results'])) break;
      const snapFence = extractResponseRootFence(resp, {
        storeUid: asTrim(snapRes['store_uid']),
        schemaVersion: isSafeInt(snapRes['schema_version']) ? snapRes['schema_version'] : 0,
        seq: isSafeInt(snapRes['seq']) ? snapRes['seq'] : 0,
      });
      if (!snapFence) break;
      const results = snapRes['results'] as unknown[];
      for (let i = 0; i < snapIds.length; i++) {
        const rid = snapIds[i]!;
        const baseIdx = i * subPerRoot;
        const nodeWrap = results[baseIdx];
        if (!isObj(nodeWrap) || !isObj(nodeWrap['Node'])) continue;
        const node = nodeWrap['Node'];
        if (node['deleted'] === true || node['body_truncated'] === true || asTrim(node['id']) !== rid) continue;
        const outEdges: Record<string, unknown>[] = [];
        let edgesComplete = true;
        for (let j = 0; j < edgeKinds.length; j++) {
          const edWrap = results[baseIdx + 1 + j];
          if (!isObj(edWrap) || !Array.isArray(edWrap['Edges'])) {
            edgesComplete = false;
            break;
          }
          for (const ed of edWrap['Edges']) {
            if (isObj(ed)) outEdges.push(ed);
          }
        }
        out.set(rid, {
          id: rid,
          node,
          ...(edgesComplete ? { out_edges: outEdges } : {}),
          fence: snapFence,
        });
      }
    }
    return 'ok';
  }

  async function seedDirectTreeBatch(
    binding: DirectStoreBinding,
    rootIds: readonly string[],
    tier: 'primary' | 'archive',
    sig: AbortSignal,
    onChunkSynced?: (ids: readonly string[]) => void,
    inMemoryRoots?: ReadonlyMap<string, SeedRootItemLike>,
  ): Promise<StepOutcome> {
    if (!rootIds.length) return 'ok';
    if (sig.aborted || !isEnvironmentAllowed()) return 'aborted';
    if (tier === 'archive' && (archivePausedForHeadroom || !hasArchiveHeadroom())) {
      archivePausedForHeadroom = true;
      persistCursor();
      return 'quota';
    }
    const edgeKinds = (TREE_QUERY_DEFAULTS.edge_kinds ?? ['replies_to']).filter((k): k is string => typeof k === 'string' && k.length > 0);
    const pending = [...rootIds];
    while (pending.length > 0) {
      if (sig.aborted || !isEnvironmentAllowed()) return 'aborted';
      if (tier === 'archive' && (archivePausedForHeadroom || !hasArchiveHeadroom())) {
        archivePausedForHeadroom = true;
        persistCursor();
        return 'quota';
      }
      if (!(await waitForPreemptionClear(sig))) return 'aborted';
      const chunk = pending.splice(0, tier3BatchSize);
      const fetched = await lowStoreFetch(
        binding,
        '/query',
        {
          method: 'POST',
          cache: 'no-store',
          headers: { 'content-type': 'application/json', accept: 'application/json' },
          body: JSON.stringify({
            op: 'incoming_trees',
            query: {
              root_ids: chunk,
              ...TREE_QUERY_DEFAULTS,
              max_bytes: DEFAULT_MAX_QUERY_BYTES,
            },
          }),
        },
        sig,
      );
      if (fetched.kind !== 'ok') return fetched.kind;
      const { resp, storeBase } = fetched;
      if (!resp.ok) {
        if (isRetryableHttpStatus(resp.status)) throw new Error(`incoming_trees HTTP ${resp.status}`);
        return 'terminal';
      }
      const raw: unknown = await resp.json().catch(() => null);
      const res = isObj(raw) && isObj(raw['result']) ? (raw['result'] as unknown as IncomingTreesResultLike) : null;
      if (!res) return 'terminal';
      treeBatches++;
      let snapshotTerminal = false;
      if (opts.readCache) {
        const batchRoots = new Map<string, SeedRootItemLike>();
        const needSnapIds: string[] = [];
        const visibleTreeIds = Array.isArray(res.trees)
          ? res.trees.map((t) => (isObj(t) ? asTrim(t['root_id']) : '')).filter(Boolean)
          : [];
        for (const rid of visibleTreeIds) {
          const mem = inMemoryRoots?.get(rid) ?? (tier === 'archive' ? pendingArchiveRoots.get(rid) : undefined);
          if (mem && rootFenceMatchesResult(mem.fence, res)) {
            batchRoots.set(rid, mem);
            continue;
          }
          const nodeCached = await isFreshCachedRootRead(storeBase, { op: 'read', read: { Node: { id: rid } } }, sig);
          if (nodeCached === 'aborted') return 'aborted';
          let allCached = nodeCached;
          if (allCached) {
            for (const ek of edgeKinds) {
              const edCached = await isFreshCachedRootRead(storeBase, { op: 'read', read: { Edges: { src: rid, dst: null, kind: ek } } }, sig);
              if (edCached === 'aborted') return 'aborted';
              if (!edCached) {
                allCached = false;
                break;
              }
            }
          }
          if (!allCached) needSnapIds.push(rid);
        }
        if (needSnapIds.length > 0) {
          const snapOut = await fetchMissingRootSnapshots(binding, needSnapIds, edgeKinds, batchRoots, sig);
          if (snapOut === 'aborted' || snapOut === 'quota') return snapOut;
          if (snapOut === 'terminal') snapshotTerminal = true;
        }
        try {
          const outcome = await opts.readCache.seedIncomingTrees(res, TREE_QUERY_DEFAULTS, {
            storeId,
            baseUrl: storeBase,
            tier,
            promoteL1: tier !== 'archive',
            ...(batchRoots.size > 0 ? { roots: batchRoots } : {}),
          });
          if (outcome.rejected) {
            if (outcome.reason && FENCE_REJECT_REASONS.has(outcome.reason)) {
              needsDeltaPass = true;
              deltaReqGen++;
              deltaConfirmed = false;
              throw new Error(`incoming_trees rejected: ${outcome.reason}`);
            }
            return 'terminal';
          }
          if (tier === 'archive' && opts.offlineCache?.quotaPressured && outcome.seeded === 0 && Array.isArray(res.trees) && res.trees.length > 0) {
            archivePausedForHeadroom = true;
            persistCursor();
            return 'quota';
          }
        } catch (err) {
          if (isQuotaExceededError(err)) {
            archivePausedForHeadroom = true;
            persistCursor();
            return 'quota';
          }
          throw err;
        }
      }
      if (snapshotTerminal) return 'terminal';
      const remainingSet = new Set(
        Array.isArray(res.remaining_root_ids)
          ? res.remaining_root_ids.filter((id): id is string => typeof id === 'string' && chunk.includes(id))
          : [],
      );
      const completed: string[] = [];
      for (const id of chunk) {
        if (!remainingSet.has(id)) {
          markThreadSynced(id);
          pendingArchiveRoots.delete(id);
          completed.push(id);
        }
      }
      if (completed.length === 0 && remainingSet.size > 0) return 'terminal';
      if (completed.length > 0) onChunkSynced?.(completed);
      if (remainingSet.size > 0) {
        pending.unshift(...remainingSet);
      }
      persistCursor();
      if (tier === 'archive' && !hasArchiveHeadroom()) {
        archivePausedForHeadroom = true;
        persistCursor();
        return 'quota';
      }
      if (pending.length > 0) {
        await sleepBounded(tier === 'archive' ? tier3bPaceMs : tier3aPaceMs, sig);
      }
    }
    return 'ok';
  }

  async function drainPriorityThreadsDirect(binding: DirectStoreBinding, sig: AbortSignal): Promise<StepOutcome> {
    while (priorityThreads.length > 0) {
      if (sig.aborted || !isEnvironmentAllowed()) return 'aborted';
      const batch: string[] = [];
      while (priorityThreads.length > 0 && batch.length < tier3BatchSize) {
        const next = priorityThreads.shift()!;
        if (!syncedSet.has(next) && !batch.includes(next)) batch.push(next);
      }
      if (batch.length > 0) {
        const out = await seedDirectTreeBatch(binding, batch, 'primary', sig);
        if (out !== 'ok') {
          if (out === 'aborted') {
            const left = batch.filter((id) => !syncedSet.has(id));
            if (left.length > 0) priorityThreads.unshift(...left);
          }
          return out;
        }
      }
    }
    return 'ok';
  }

  async function queryTaggedPageDirect(
    binding: DirectStoreBinding,
    tag: string,
    queryExtra: Record<string, unknown>,
    sig: AbortSignal,
  ): Promise<TaggedPageOutcome> {
    const fetched = await lowStoreFetch(
      binding,
      '/query',
      {
        method: 'POST',
        headers: { 'content-type': 'application/json', accept: 'application/json' },
        body: JSON.stringify({
          op: 'tagged_page',
          query: {
            tag,
            exclusion: { exclude_tags: ['superseded'] },
            ...queryExtra,
          },
        }),
      },
      sig,
    );
    if (fetched.kind !== 'ok') return fetched;
    const { resp } = fetched;
    if (!resp.ok) {
      if (isRetryableHttpStatus(resp.status)) throw new Error(`tagged_page HTTP ${resp.status}`);
      return { kind: 'terminal' };
    }
    const raw: unknown = await resp.json().catch(() => null);
    const res = isObj(raw) && isObj(raw['result']) ? raw['result'] : null;
    if (!res) return { kind: 'terminal' };
    const pageFence = extractResponseRootFence(resp);
    const pageTruncated = isObj(raw) && raw['body_truncated'] === true;
    const includeOutEdges = queryExtra['include_out_edges'] === true;
    const emptyEdgeKinds = Array.isArray(queryExtra['exclude_out_edge_kinds'])
      ? queryExtra['exclude_out_edge_kinds'].filter((k): k is string => typeof k === 'string' && k.trim().length > 0)
      : undefined;
    const rawItems = Array.isArray(res['items']) ? res['items'] : [];
    const items: Record<string, unknown>[] = [];
    const rootItems = new Map<string, SeedRootItemLike>();
    let lastCreatedAt: number | undefined;
    let lastNodeId: string | undefined;
    for (const it of rawItems) {
      if (!isObj(it)) continue;
      const node = isObj(it['node']) ? it['node'] : it;
      if (node['deleted'] === true) continue;
      items.push(node);
      const id = asTrim(node['id']);
      if (id && pageFence && !pageTruncated && node['body_truncated'] !== true) {
        const rawOut = Array.isArray(it['out_edges']) ? it['out_edges'].filter(isObj) : undefined;
        rootItems.set(id, {
          id,
          node,
          ...(includeOutEdges ? { out_edges: rawOut ?? [] } : {}),
          ...(emptyEdgeKinds && emptyEdgeKinds.length > 0 ? { emptyEdgeKinds } : {}),
          fence: pageFence,
        });
      }
      const createdAt = typeof it['created_at'] === 'number' && Number.isFinite(it['created_at'])
        ? Math.trunc(it['created_at'])
        : undefined;
      if (createdAt !== undefined && id) {
        lastCreatedAt = createdAt;
        lastNodeId = id;
      }
    }
    const rawBts = res['next_before_ts'];
    const hasExplicitBts = typeof rawBts === 'number' && Number.isFinite(rawBts);
    const nextBeforeTs = hasExplicitBts ? Math.trunc(rawBts) : lastCreatedAt;
    const rawBid = typeof res['next_before_id'] === 'string' ? res['next_before_id'].trim() : '';
    const nextBeforeId = rawBid || (hasExplicitBts ? undefined : lastNodeId);
    return {
      kind: 'ok',
      page: {
        items,
        ...(rootItems.size > 0 ? { rootItems } : {}),
        exhausted: res['exhausted'] !== false,
        ...(nextBeforeTs !== undefined ? { nextBeforeTs } : {}),
        ...(nextBeforeId ? { nextBeforeId } : {}),
      },
    };
  }

  async function warmPinnedBundles(sig: AbortSignal): Promise<StepOutcome> {
    const disabled = new Set(opts.getDisabledPlugins());
    for (const pg of opts.getPinnedNavPages()) {
      if (sig.aborted || !isEnvironmentAllowed()) return 'aborted';
      if (!pg.plugin || pg.plugin === 'workbench' || disabled.has(pg.plugin)) continue;
      if (opts.isPluginLoaded?.(pg.plugin)) continue;
      for (const assetUrl of [pg.entryUrl, pg.styleBundleUrl]) {
        if (!assetUrl || warmedBundles.has(assetUrl)) continue;
        if (!(await waitForPreemptionClear(sig))) return 'aborted';
        const fetched = await lowFetch(assetUrl, { method: 'GET' }, sig);
        if (fetched.kind !== 'ok') return fetched.kind;
        if (fetched.resp.ok) warmedBundles.add(assetUrl);
        await sleepBounded(25, sig);
      }
    }
    return 'ok';
  }

  async function resolveChannels(
    binding: DirectStoreBinding | null,
    sig: AbortSignal,
  ): Promise<ResolveChannelsOutcome> {
    const provided = opts.getChannels();
    const byId = new Map<string, SyncEngineChannelInfo>();
    const explicitIsPlugin = new Map<string, boolean>();
    const add = (c: SyncEngineChannelInfo): void => {
      const id = asTrim(c.id).toLowerCase();
      if (!id || isProtoKey(id)) return;
      const prev = byId.get(id);
      byId.set(id, {
        id,
        isPlugin: c.isPlugin ?? prev?.isPlugin ?? false,
        muted: c.muted ?? prev?.muted ?? false,
        ...(c.unread !== undefined ? { unread: c.unread } : (prev?.unread !== undefined ? { unread: prev.unread } : {})),
        ...(c.threadIds !== undefined ? { threadIds: c.threadIds } : (prev?.threadIds !== undefined ? { threadIds: prev.threadIds } : {})),
      });
    };
    for (const c of provided) {
      const id = asTrim(c.id).toLowerCase();
      if (id && !isProtoKey(id) && c.isPlugin !== undefined) explicitIsPlugin.set(id, c.isPlugin);
      add(c);
    }
    if (!binding) {
      const hasThreadOverride = provided.some((c) => c.threadIds !== undefined);
      if (hasThreadOverride) return { kind: 'ok', channels: [...byId.values()] };
      const chUrl = storeId && storeId !== 'default' ? `/api/channels?store_id=${encodeURIComponent(storeId)}` : '/api/channels';
      const cached = await readCachedEntry(chUrl);
      if (sig.aborted || !isEnvironmentAllowed()) return { kind: 'aborted' };
      if (observeMonolithPeekFence(cached)) return { kind: 'reset' };
      let parsed: ParsedMonolithChannels | null = cached ? parseMonolithChannelsPayload(cached.data) : null;
      const canFetch = provided.length <= 1 && !monoChannelsFetched;
      const hasNonMainId = Boolean(
        parsed?.stringIds.some((id) => id !== 'main')
        || [...byId.keys()].some((id) => id !== 'main'),
      );
      const needsMissingFetch = !parsed || (!parsed.hasItems && parsed.stringIds.length === 0);
      const needsItemsRevalidate = Boolean(parsed && !parsed.hasItems && hasNonMainId);
      if (canFetch && (needsMissingFetch || needsItemsRevalidate || monoChannelsForceFetch)) {
        const forceReval = needsItemsRevalidate || monoChannelsForceFetch;
        if (!(await waitForPreemptionClear(sig))) return { kind: 'aborted' };
        const fetched = await lowFetch(
          chUrl,
          { method: 'GET', ...(forceReval ? { headers: { [FORCE_REVALIDATE_HEADER]: '1' } } : {}) },
          sig,
        );
        if (fetched.kind !== 'ok') return fetched;
        if (observeMonolithRespFence(fetched.resp)) return { kind: 'reset' };
        if (isRetryableHttpStatus(fetched.resp.status)) {
          throw new Error(`T3a channels HTTP ${fetched.resp.status}`);
        }
        monoChannelsFetched = true;
        monoChannelsForceFetch = false;
        if (fetched.resp.ok) {
          const body: unknown = await fetched.resp.json().catch(() => null);
          if (isObj(body)) parsed = parseMonolithChannelsPayload(body);
        }
      } else if (canFetch) {
        monoChannelsFetched = true;
        monoChannelsForceFetch = false;
      }
      if (parsed) {
        for (const entry of parsed.entries) {
          const explicit = explicitIsPlugin.get(entry.id);
          add(explicit !== undefined ? { ...entry, isPlugin: explicit } : entry);
        }
        for (const hiddenId of parsed.hiddenIds) {
          if (!explicitIsPlugin.has(hiddenId)) byId.delete(hiddenId);
        }
        for (const id of parsed.stringIds) {
          if (parsed.itemIds.has(id)) continue;
          const explicit = explicitIsPlugin.get(id);
          add({
            id,
            isPlugin: id === 'main' ? false : (explicit !== undefined ? explicit : true),
            muted: false,
          });
        }
      }
      if (provided.length <= 1) {
        for (const [id, info] of byId) {
          if (id === 'main' || parsed?.itemIds.has(id) || explicitIsPlugin.has(id)) continue;
          byId.set(id, { ...info, isPlugin: true });
        }
      }
      return { kind: 'ok', channels: [...byId.values()] };
    }
    if (provided.length <= 1 && !discoveredChannels) {
      const found: SyncEngineChannelInfo[] = [];
      for (const [tag, isPlugin] of [['plugin_channel', true], ['user_channel', false]] as const) {
        if (sig.aborted || !isEnvironmentAllowed()) return { kind: 'aborted' };
        if (!(await waitForPreemptionClear(sig))) return { kind: 'aborted' };
        const pgOut = await queryTaggedPageDirect(binding, tag, { limit: 200 }, sig);
        if (pgOut.kind === 'aborted' || pgOut.kind === 'quota') return { kind: pgOut.kind };
        if (pgOut.kind !== 'ok') continue;
        for (const node of pgOut.page.items) {
          const body = isObj(node['body']) ? node['body'] : null;
          if (isPlugin && (body?.['visible'] === false || body?.['enabled'] === false || body?.['show_in_chat'] === false)) continue;
          const rid = asTrim(node['id']).replace(/^channel:/i, '');
          const id = ((body ? asTrim(body['id']) : '') || rid || (body ? asTrim(body['name']) : '')).toLowerCase();
          if (!id) continue;
          found.push({
            id,
            isPlugin: isPlugin || Boolean(body && asTrim(body['plugin'])),
            muted: body?.['muted'] === true,
          });
        }
      }
      discoveredChannels = found;
    }
    if (discoveredChannels) {
      const disabled = new Set(opts.getDisabledPlugins().map((s) => s.trim().toLowerCase()));
      for (const c of discoveredChannels) {
        if (c.isPlugin && c.id.startsWith('imp::') && disabled.has(c.id.slice(5))) continue;
        add(c);
      }
    }
    return { kind: 'ok', channels: [...byId.values()] };
  }

  async function runDirectProgressiveSync(binding: DirectStoreBinding, sig: AbortSignal): Promise<StepOutcome> {
    // Tier 1: bounded events_page delta + priority tapped threads + active channel visible/unread threads.
    if (needsDeltaPass) {
      const startGen = deltaReqGen;
      const dOut = await runDirectEventsDelta(binding, sig);
      if (dOut !== 'ok') {
        if (dOut === 'terminal' || dOut === 'quota') needsDeltaPass = false;
        return dOut;
      }
      if (deltaReqGen === startGen) needsDeltaPass = false;
      if (sig.aborted || !isEnvironmentAllowed()) return 'aborted';
    }
    const prioOut = await drainPriorityThreadsDirect(binding, sig);
    if (prioOut !== 'ok') return prioOut;
    if (sig.aborted || !isEnvironmentAllowed()) return 'aborted';

    const chOut = await resolveChannels(binding, sig);
    if (chOut.kind === 'reset') return 'more';
    if (chOut.kind !== 'ok') return chOut.kind;
    const channels = chOut.channels;
    const knownChannelIds = channels.map((c) => c.id);

    const activeCh = asTrim(opts.getActiveChannel()).toLowerCase() || 'main';
    if (!cursor.tier1Done) {
      if (activeCh === 'main' || isValidChannelTag(`channel:${activeCh}`)) {
        if (!(await waitForPreemptionClear(sig))) return 'aborted';
        const headOut = await queryTaggedPageDirect(
          binding,
          'message',
          buildChannelRootQuery(activeCh, knownChannelIds, 50),
          sig,
        );
        if (headOut.kind !== 'ok') return headOut.kind;
        if (headOut.page.items.length > 0) {
          const roots = extractRootMessageIds(headOut.page.items, activeCh);
          const unsynced = roots.filter((id) => !syncedSet.has(id));
          if (unsynced.length > 0) {
            const seedOut = await seedDirectTreeBatch(binding, unsynced, 'primary', sig, undefined, headOut.page.rootItems);
            if (seedOut !== 'ok') return seedOut;
          }
        }
      }
      if (sig.aborted || !isEnvironmentAllowed()) return 'aborted';
      cursor.tier1Done = true;
      persistCursor();
    }

    // Tier 2: strictly post-idleWarm — enabled primary views + placed non-tainted/non-Ring-3b Views + pinned-nav JS/CSS.
    if (!cursor.tier2Done) {
      await sleepBounded(tier2DelayMs, sig);
      if (sig.aborted || !isEnvironmentAllowed()) return 'aborted';
      const disabled = new Set(opts.getDisabledPlugins());
      const enabledPages = opts.getEnabledPages().filter((p) => !disabled.has(p.plugin));
      const enabledIds = new Set(enabledPages.map((p) => p.id));
      // Warm generic Store tags for enabled non-active primary views (zero hardcoded plugin imports).
      const tagMap: ReadonlyArray<readonly [string, string]> = [
        ['tasks', 'task'],
        ['inbox', 'inbox'],
        ['diff', 'diff_review'],
        ['agents', 'actor'],
      ];
      for (const [pgId, tag] of tagMap) {
        if (!enabledIds.has(pgId) || pgId === opts.getActiveView()) continue;
        if (!(await waitForPreemptionClear(sig))) return 'aborted';
        const out = await queryTaggedPageDirect(binding, tag, { limit: 100 }, sig);
        if (out.kind === 'aborted' || out.kind === 'quota') return out.kind;
        await sleepBounded(30, sig);
      }
      if (enabledIds.has('views')) {
        if (!(await waitForPreemptionClear(sig))) return 'aborted';
        const clsOut = await queryTaggedPageDirect(binding, 'view_class', { limit: 200 }, sig);
        if (clsOut.kind === 'aborted' || clsOut.kind === 'quota') return clsOut.kind;
        const cacheableClassIds = new Set<string>();
        if (clsOut.kind === 'ok') {
          for (const item of clsOut.page.items) {
            if (isCacheableViewClassNode(item)) {
              const cid = asTrim(item['id']);
              if (cid) cacheableClassIds.add(cid);
            }
          }
        }
        if (cacheableClassIds.size > 0) {
          const instOut = await queryTaggedPageDirect(binding, 'view_instance', { limit: 200 }, sig);
          if (instOut.kind === 'aborted' || instOut.kind === 'quota') return instOut.kind;
        }
      }
      const warmOut = await warmPinnedBundles(sig);
      if (warmOut !== 'ok') return warmOut;
      if (sig.aborted || !isEnvironmentAllowed()) return 'aborted';
      cursor.tier2Done = true;
      persistCursor();
    }

    // Tier 3a: primary threads across all channels (holding boundary-page cursor until Tier 3b seeds its archive roots).
    const rules = classifyChannelTiering(channels);
    let hasMorePrimary = false;

    for (const ch of channels) {
      if (sig.aborted || !isEnvironmentAllowed()) return 'aborted';
      const cid = ch.id.trim().toLowerCase();
      if (!cid || cid === '__proto__' || cid === 'constructor' || cid === 'prototype') continue;
      if (cid !== 'main' && !isValidChannelTag(`channel:${cid}`)) continue;
      const rule = rules.get(cid) ?? { id: cid, primaryLimit: Infinity, allowArchive: false };
      const chCur: SyncChannelCursor = cursor.channelCursors[cid] ?? { primaryCount: 0, done: false };
      cursor.channelCursors[cid] = chCur;
      if (chCur.done) continue;
      if (chCur.primaryDone && chCur.primaryCount >= rule.primaryLimit) continue;
      if (chCur.primaryDone) {
        delete chCur.primaryDone;
        clearPendingArchive(chCur);
      }

      for (let pageIdx = 0; pageIdx < MAX_CHANNEL_PAGES_PER_PASS; pageIdx++) {
        if (sig.aborted || !isEnvironmentAllowed()) return 'aborted';
        const pOut = await drainPriorityThreadsDirect(binding, sig);
        if (pOut !== 'ok') return pOut;
        if (!(await waitForPreemptionClear(sig))) return 'aborted';
        const pgOut = await queryTaggedPageDirect(
          binding,
          'message',
          buildChannelRootQuery(cid, knownChannelIds, 100, chCur),
          sig,
        );
        if (pgOut.kind !== 'ok') return pgOut.kind;
        const pg = pgOut.page;
        const roots = extractRootMessageIds(pg.items, cid);
        let seenPrimary = chCur.primaryCount;
        const primaryBatch: string[] = [];
        const archiveBatch: string[] = [];
        for (const rootId of roots) {
          if (seenPrimary < rule.primaryLimit) {
            seenPrimary++;
            if (!syncedSet.has(rootId)) primaryBatch.push(rootId);
          } else if (rule.allowArchive && !syncedSet.has(rootId)) {
            archiveBatch.push(rootId);
          }
        }
        if (primaryBatch.length > 0) {
          const seedOut = await seedDirectTreeBatch(binding, primaryBatch, 'primary', sig, undefined, pg.rootItems);
          if (seedOut !== 'ok') return seedOut;
        }
        const pageDone = isTaggedPageDone(pg, chCur);
        chCur.primaryCount = seenPrimary;
        if (archiveBatch.length > 0) {
          chCur.primaryDone = true;
          stagePendingArchive(chCur, archiveBatch, pg, pageDone);
          stashPendingArchiveRoots(archiveBatch, pg.rootItems);
          persistCursor();
          break;
        }
        advanceChannelCursor(chCur, pg.nextBeforeTs, pg.nextBeforeId, pageDone);
        if (chCur.done || seenPrimary >= rule.primaryLimit) {
          chCur.primaryDone = true;
          if (!rule.allowArchive) chCur.done = true;
          persistCursor();
          break;
        }
        persistCursor();
        await sleepBounded(tier3aPaceMs, sig);
      }
      if (!chCur.done && !chCur.primaryDone) hasMorePrimary = true;
    }
    if (hasMorePrimary) return 'more';

    // Tier 3b: trickle archive threads newest-first with promoteL1: false while archiveHeadroomOk(),
    // advancing each channel's beforeTs/done strictly after the page's archive roots are seeded.
    let hasMoreArchive = false;
    if (!archivePausedForHeadroom) {
      for (const ch of channels) {
        if (archivePausedForHeadroom) break;
        if (sig.aborted || !isEnvironmentAllowed()) return 'aborted';
        const cid = ch.id.trim().toLowerCase();
        if (!cid) continue;
        const rule = rules.get(cid);
        if (!rule?.allowArchive) continue;
        const chCur = cursor.channelCursors[cid];
        if (!chCur || chCur.done || !chCur.primaryDone) continue;

        for (let pageIdx = 0; pageIdx < MAX_CHANNEL_PAGES_PER_PASS; pageIdx++) {
          if (sig.aborted || !isEnvironmentAllowed()) return 'aborted';
          const pOut = await drainPriorityThreadsDirect(binding, sig);
          if (pOut !== 'ok') return pOut;
          if (archivePausedForHeadroom || !hasArchiveHeadroom()) {
            archivePausedForHeadroom = true;
            persistCursor();
            break;
          }
          if (!chCur.pendingArchive) {
            if (!(await waitForPreemptionClear(sig))) return 'aborted';
            const pgOut = await queryTaggedPageDirect(
              binding,
              'message',
              buildChannelRootQuery(cid, knownChannelIds, 100, chCur),
              sig,
            );
            if (pgOut.kind === 'quota') {
              archivePausedForHeadroom = true;
              persistCursor();
              break;
            }
            if (pgOut.kind !== 'ok') return pgOut.kind;
            const pg = pgOut.page;
            const pageDone = isTaggedPageDone(pg, chCur);
            const archiveBatch = extractRootMessageIds(pg.items, cid).filter((id) => !syncedSet.has(id));
            if (archiveBatch.length === 0) {
              advanceChannelCursor(chCur, pg.nextBeforeTs, pg.nextBeforeId, pageDone);
              persistCursor();
              if (chCur.done) break;
              await sleepBounded(tier3bPaceMs, sig);
              continue;
            }
            stagePendingArchive(chCur, archiveBatch, pg, pageDone);
            stashPendingArchiveRoots(archiveBatch, pg.rootItems);
            persistCursor();
          }
          const remaining = (chCur.pendingArchive ?? []).filter((id) => !syncedSet.has(id));
          if (remaining.length > 0) {
            chCur.pendingArchive = remaining;
            const seedOut = await seedDirectTreeBatch(binding, remaining, 'archive', sig, (doneIds) => {
              if (!chCur.pendingArchive) return;
              const doneSet = new Set(doneIds);
              chCur.pendingArchive = chCur.pendingArchive.filter((id) => !doneSet.has(id));
            }, pendingArchiveRoots);
            if (seedOut === 'quota') {
              if (chCur.pendingArchive && chCur.pendingArchive.length === 0) {
                commitPendingArchiveAdvance(chCur);
                persistCursor();
              }
              break;
            }
            if (seedOut !== 'ok') return seedOut;
          }
          commitPendingArchiveAdvance(chCur);
          persistCursor();
          if (chCur.done) break;
          await sleepBounded(tier3bPaceMs, sig);
        }
        if (!chCur.done && !archivePausedForHeadroom) hasMoreArchive = true;
      }
    }
    return (hasMoreArchive && !archivePausedForHeadroom) || priorityThreads.length > 0 ? 'more' : 'ok';
  }

  async function warmMonolithThread(
    rootId: string,
    sig: AbortSignal,
  ): Promise<'ok' | 'aborted' | 'quota' | 'reset' | 'not_found'> {
    if (syncedSet.has(rootId)) return 'ok';
    const url = monolithThreadUrl(rootId, storeId);
    const hit = await readCachedEntry(url);
    if (sig.aborted || !isEnvironmentAllowed()) return 'aborted';
    if (observeMonolithPeekFence(hit)) return 'reset';
    if (hit?.fresh) {
      markThreadSynced(rootId);
      return 'ok';
    }
    if (!(await waitForPreemptionClear(sig))) return 'aborted';
    const fetched = await lowFetch(url, { method: 'GET' }, sig);
    if (fetched.kind !== 'ok') return fetched.kind;
    if (observeMonolithRespFence(fetched.resp)) return 'reset';
    if (fetched.resp.status === 404) {
      monolithThread404 = true;
      return 'not_found';
    }
    if (isRetryableHttpStatus(fetched.resp.status)) {
      throw new Error(`T3a thread HTTP ${fetched.resp.status}`);
    }
    if (fetched.resp.ok) {
      markThreadSynced(rootId);
      persistCursor();
    }
    await sleepBounded(tier3aPaceMs, sig);
    return 'ok';
  }

  async function fetchMonolithFeedPage(
    cid: string,
    beforeTs: number | undefined,
    beforeId: string | undefined,
    sig: AbortSignal,
  ): Promise<MonolithFeedPageOutcome> {
    const url = monolithFeedPageUrl(cid, storeId, beforeTs, beforeId);
    const hit = beforeTs === undefined ? await readCachedEntry(url) : (opts.readCache?.peek(url) ?? null);
    if (sig.aborted || !isEnvironmentAllowed()) return { kind: 'aborted' };
    if (observeMonolithPeekFence(hit)) return { kind: 'reset' };
    if (hit?.fresh && isObj(hit.data)) {
      return { kind: 'ok', page: parseMonolithFeedPage(hit.data) };
    }
    if (!(await waitForPreemptionClear(sig))) return { kind: 'aborted' };
    const fetched = await lowFetch(url, { method: 'GET' }, sig);
    if (fetched.kind !== 'ok') return { kind: fetched.kind };
    if (observeMonolithRespFence(fetched.resp)) return { kind: 'reset' };
    if (fetched.resp.status === 404) {
      monolithThread404 = true;
      return { kind: 'not_found' };
    }
    if (fetched.resp.status === 403) return { kind: 'forbidden' };
    if (isRetryableHttpStatus(fetched.resp.status)) {
      throw new Error(`T3a feed HTTP ${fetched.resp.status}`);
    }
    if (!fetched.resp.ok) return { kind: 'forbidden' };
    const data: unknown = await fetched.resp.json().catch(() => null);
    return { kind: 'ok', page: parseMonolithFeedPage(data) };
  }

  async function runMonolithProgressiveSync(sig: AbortSignal): Promise<StepOutcome> {
    if (!cursor.tier2Done) {
      await sleepBounded(tier2DelayMs, sig);
      if (sig.aborted || !isEnvironmentAllowed()) return 'aborted';
      const disabled = new Set(opts.getDisabledPlugins());
      const activeView = asTrim(opts.getActiveView()).toLowerCase();
      const activeCh = asTrim(opts.getActiveChannel()).toLowerCase() || 'main';
      for (const pg of opts.getEnabledPages()) {
        if (sig.aborted || !isEnvironmentAllowed()) return 'aborted';
        if (!pg.id || pg.id === activeView || pg.id === 'settings' || disabled.has(pg.plugin)) continue;
        if (pg.mode && pg.mode !== 'module') continue;
        const url = resolveViewProjectionUrl(pg.id, { channel: activeCh, storeId });
        if (!url) continue;
        const peekHit = opts.readCache?.peek(url);
        if (observeMonolithPeekFence(peekHit)) return 'more';
        if (peekHit?.fresh) continue;
        if (!(await waitForPreemptionClear(sig))) return 'aborted';
        const fetched = await lowFetch(url, { method: 'GET' }, sig);
        if (fetched.kind !== 'ok') return fetched.kind;
        if (observeMonolithRespFence(fetched.resp)) return 'more';
        if (isRetryableHttpStatus(fetched.resp.status)) throw new Error(`T2 GET ${url} HTTP ${fetched.resp.status}`);
        await sleepBounded(30, sig);
      }
      const warmOut = await warmPinnedBundles(sig);
      if (warmOut !== 'ok') return warmOut;
      if (sig.aborted || !isEnvironmentAllowed()) return 'aborted';
      cursor.tier2Done = true;
      persistCursor();
    }

    // Paced Tier 3a in monolith mode (GET /api/feed?limit=75&thread_root_id=<id>, stop on 404); T3b stays direct-store.
    if (!monolithThread404) {
      const chOut = await resolveChannels(null, sig);
      if (chOut.kind === 'reset') return 'more';
      if (chOut.kind !== 'ok') return chOut.kind;
      const channels = chOut.channels;
      const rules = classifyChannelTiering(channels);
      const activeCh = asTrim(opts.getActiveChannel()).toLowerCase() || 'main';
      const rankChannel = (ch: SyncEngineChannelInfo): number => {
        if (ch.id === activeCh) return 0;
        const r = rules.get(ch.id);
        const capped = ch.id !== 'main' && ((r ? r.primaryLimit < Infinity : false) || ch.isPlugin === true || ch.muted === true);
        return capped ? 2 : 1;
      };
      const ordered = [...channels].sort((a, b) => {
        const ra = rankChannel(a);
        const rb = rankChannel(b);
        if (ra !== rb) return ra - rb;
        if (a.id === 'main' && b.id !== 'main') return -1;
        if (b.id === 'main' && a.id !== 'main') return 1;
        return (b.unread ?? 0) - (a.unread ?? 0);
      });
      for (const ch of ordered) {
        if (sig.aborted || !isEnvironmentAllowed()) return 'aborted';
        if (monolithThread404) break;
        const cid = ch.id.trim().toLowerCase();
        if (!cid || isProtoKey(cid)) continue;
        const rule = rules.get(cid) ?? { id: cid, primaryLimit: Infinity, allowArchive: false };
        if (ch.threadIds !== undefined) {
          let primaryCount = 0;
          for (const rootId of ch.threadIds) {
            if (sig.aborted || !isEnvironmentAllowed()) return 'aborted';
            if (monolithThread404 || primaryCount >= rule.primaryLimit) break;
            primaryCount++;
            const wOut = await warmMonolithThread(rootId, sig);
            if (wOut === 'aborted' || wOut === 'quota') return wOut;
            if (wOut === 'reset') return 'more';
            if (wOut === 'not_found') break;
          }
          continue;
        }
        const chCur: MonoChannelCursor = cursor.monoChannelCursors[cid] ?? { primaryCount: 0 };
        cursor.monoChannelCursors[cid] = chCur;
        if (chCur.primaryDone) {
          if (monoHeadScanned.has(cid)) continue;
          const pgOut = await fetchMonolithFeedPage(cid, undefined, undefined, sig);
          if (pgOut.kind !== 'ok') {
            if (pgOut.kind === 'aborted' || pgOut.kind === 'quota') return pgOut.kind;
            if (pgOut.kind === 'reset') return 'more';
            if (pgOut.kind === 'not_found') break;
            monoHeadScanned.add(cid);
            continue;
          }
          let scanned = 0;
          for (const rootId of pgOut.page.roots) {
            if (scanned >= rule.primaryLimit || monolithThread404) break;
            if (sig.aborted || !isEnvironmentAllowed()) return 'aborted';
            const wOut = await warmMonolithThread(rootId, sig);
            if (wOut === 'aborted' || wOut === 'quota') return wOut;
            if (wOut === 'reset') return 'more';
            if (wOut === 'not_found') break;
            scanned++;
          }
          if (!monolithThread404) monoHeadScanned.add(cid);
          continue;
        }
        let skippedChannel = false;
        for (let pageIdx = 0; pageIdx < MAX_CHANNEL_PAGES_PER_PASS; pageIdx++) {
          if (sig.aborted || !isEnvironmentAllowed()) return 'aborted';
          if (monolithThread404) break;
          const isHead = chCur.beforeTs === undefined;
          const pgOut = await fetchMonolithFeedPage(cid, chCur.beforeTs, chCur.beforeId, sig);
          if (pgOut.kind !== 'ok') {
            if (pgOut.kind === 'aborted' || pgOut.kind === 'quota') return pgOut.kind;
            if (pgOut.kind === 'reset') return 'more';
            if (pgOut.kind === 'not_found') break;
            skippedChannel = true;
            break;
          }
          const pg = pgOut.page;
          let seenPrimary = chCur.primaryCount;
          for (const rootId of pg.roots) {
            if (seenPrimary >= rule.primaryLimit || monolithThread404) break;
            if (sig.aborted || !isEnvironmentAllowed()) return 'aborted';
            const wOut = await warmMonolithThread(rootId, sig);
            if (wOut === 'aborted' || wOut === 'quota') return wOut;
            if (wOut === 'reset') return 'more';
            if (wOut === 'not_found') break;
            seenPrimary++;
          }
          if (monolithThread404) break;
          if (isHead) monoHeadScanned.add(cid);
          chCur.primaryCount = seenPrimary;
          const pageDone = isMonoPageDone(pg, chCur.beforeTs, chCur.beforeId);
          if (pageDone || seenPrimary >= rule.primaryLimit) {
            chCur.primaryDone = true;
            monoHeadScanned.add(cid);
            persistCursor();
            break;
          }
          chCur.beforeTs = pg.nextBeforeTs!;
          if (pg.nextBeforeId) chCur.beforeId = pg.nextBeforeId;
          else delete chCur.beforeId;
          persistCursor();
          await sleepBounded(tier3aPaceMs, sig);
        }
        if (!chCur.primaryDone && !monolithThread404 && !skippedChannel) {
          return 'more';
        }
      }
    }
    return 'ok';
  }

  function classifyDomainBucket(domain: string): CoalesceBucket | null {
    const clean = domain.trim().toLowerCase();
    if (!clean || clean === 'settings' || clean === 'plugins' || clean === 'plugins:gate' || clean === 'shell') return null;
    if (clean.startsWith('thread:') || clean.startsWith('feed:') || FAST_DOMAINS.has(clean)) return 'fast';
    if (MEDIUM_DOMAINS.has(clean)) return 'medium';
    if (TELEMETRY_DOMAINS.has(clean)) return 'slow';
    return null;
  }

  function scheduleCoalescedRefresh(bucket: CoalesceBucket): void {
    if (disposed || !isEnvironmentAllowed()) return;
    const hidden = opts.isHidden();
    if (bucket === 'slow' && hidden && hiddenSinceMs !== null && now() - hiddenSinceMs >= hiddenTelemetryStopMs) {
      pendingByBucket.slow.clear();
      deferredTelemetry = true;
      return;
    }
    if (coalesceTimers.has(bucket)) return;
    const delayMs = bucket === 'fast'
      ? (hidden ? coalesce.fastHidden : coalesce.fastActive)
      : bucket === 'medium'
        ? (hidden ? coalesce.mediumHidden : coalesce.mediumActive)
        : (hidden ? coalesce.slowHidden : coalesce.slowActive);
    const t = setTimeout(() => {
      coalesceTimers.delete(bucket);
      if (disposed) return;
      if (bucket === 'slow' && opts.isHidden() && hiddenSinceMs !== null && now() - hiddenSinceMs >= hiddenTelemetryStopMs) {
        pendingByBucket.slow.clear();
        deferredTelemetry = true;
        return;
      }
      promoteBucket(bucket);
      if (isEnvironmentAllowed()) signalWake();
    }, delayMs);
    coalesceTimers.set(bucket, t);
  }

  async function flushPendingRefreshes(sig: AbortSignal): Promise<void> {
    if (!hasReadyRefreshes()) return;
    const binding = opts.getDirectBinding();
    const hidden = opts.isHidden();
    const stopTelemetry = hidden && hiddenSinceMs !== null && now() - hiddenSinceMs >= hiddenTelemetryStopMs;

    if (readyThreadIds.size > 0) {
      const threads = [...readyThreadIds];
      readyThreadIds.clear();
      if (binding) {
        const out = await seedDirectTreeBatch(binding, threads, 'primary', sig);
        if (out === 'aborted' || out === 'quota') return;
      } else if (!monolithThread404) {
        for (const tid of threads) {
          if (sig.aborted || !isEnvironmentAllowed()) return;
          const url = monolithThreadUrl(tid, storeId);
          if (opts.readCache?.peek(url)?.fresh) continue;
          const fetched = await lowFetch(url, { method: 'GET' }, sig);
          if (fetched.kind !== 'ok') return;
          if (fetched.resp.status === 404) { monolithThread404 = true; break; }
          if (fetched.resp.ok) viewRefreshes++;
        }
      }
    }

    if (!readyDomains.size) return;
    const domains = [...readyDomains];
    readyDomains.clear();
    const disabled = new Set(opts.getDisabledPlugins());
    const enabledById = new Map(opts.getEnabledPages().map((p) => [p.id, p]));
    const activeView = asTrim(opts.getActiveView()).toLowerCase();
    const activeCh = asTrim(opts.getActiveChannel()).toLowerCase() || 'main';

    if (binding) {
      // In direct-store mode, incremental 6-primitive delta keeps inactive views (including Tasks) fresh without polling.
      const dOut = await runDirectEventsDelta(binding, sig);
      if (dOut === 'more') {
        needsDeltaPass = true;
        deltaReqGen++;
      } else if (dOut !== 'ok') {
        return;
      }
      for (const d of domains) {
        if (sig.aborted || !isEnvironmentAllowed()) return;
        if (stopTelemetry && TELEMETRY_DOMAINS.has(d)) {
          deferredTelemetry = true;
          continue;
        }
        const tag = d === 'tasks' ? 'task' : d === 'inbox' ? 'inbox' : d === 'diff' ? 'diff_review' : d === 'views' ? 'view_class' : d === 'agents' ? 'actor' : '';
        if (!tag) continue;
        const pg = enabledById.get(d);
        if (pg && disabled.has(pg.plugin)) continue;
        if (!hidden && d === activeView) continue;
        if (!(await waitForPreemptionClear(sig))) return;
        const r = await queryTaggedPageDirect(binding, tag, { limit: 100 }, sig);
        if (r.kind === 'ok') viewRefreshes++;
        else if (r.kind === 'aborted' || r.kind === 'quota') return;
      }
      return;
    }

    for (const d of domains) {
      if (sig.aborted || !isEnvironmentAllowed()) return;
      if (stopTelemetry && TELEMETRY_DOMAINS.has(d)) {
        deferredTelemetry = true;
        continue;
      }
      if (d.startsWith('thread:')) {
        if (monolithThread404) continue;
        const tid = d.slice(7).trim().replace(/^node:/, '');
        if (!tid) continue;
        const url = monolithThreadUrl(tid, storeId);
        const peekHit = opts.readCache?.peek(url);
        if (observeMonolithPeekFence(peekHit)) return;
        if (peekHit?.fresh) continue;
        const fetched = await lowFetch(url, { method: 'GET' }, sig);
        if (fetched.kind !== 'ok') return;
        if (observeMonolithRespFence(fetched.resp)) return;
        if (fetched.resp.status === 404) { monolithThread404 = true; continue; }
        if (fetched.resp.ok) {
          markThreadSynced(tid);
          persistCursor();
          viewRefreshes++;
        }
        continue;
      }
      if (d.startsWith('feed:')) {
        const ch = d.slice(5).trim() || 'main';
        if (!hidden && ch === activeCh) continue;
        const url = resolveChannelHeadUrl(ch, storeId);
        if (opts.readCache?.peek(url)?.fresh) continue;
        const fetched = await lowFetch(url, { method: 'GET' }, sig);
        if (fetched.kind !== 'ok') return;
        if (fetched.resp.ok) viewRefreshes++;
        continue;
      }
      const pg = enabledById.get(d);
      if (pg && disabled.has(pg.plugin)) continue;
      if (!hidden && d === activeView) continue;
      const url = resolveViewProjectionUrl(d, { channel: activeCh, storeId });
      if (!url || opts.readCache?.peek(url)?.fresh) continue;
      if (!(await waitForPreemptionClear(sig))) return;
      const fetched = await lowFetch(url, { method: 'GET' }, sig);
      if (fetched.kind !== 'ok') return;
      if (fetched.resp.ok) viewRefreshes++;
    }
  }

  async function runAsLeader(sig: AbortSignal, ep: number): Promise<void> {
    isLeader = true;
    reloadCursorFromStorage();
    if (archivePausedForHeadroom && hasArchiveHeadroom()) {
      archivePausedForHeadroom = false;
    }
    try {
      while (!sig.aborted && !disposed && !authPaused && ep === scopeEpoch) {
        if (!isEnvironmentAllowed()) {
          await new Promise<void>((resolve) => {
            const done = (): void => { sig.removeEventListener('abort', done); resolve(); };
            wakeLeaderLoop = done;
            sig.addEventListener('abort', done, { once: true });
          });
          continue;
        }
        const nowMs = now();
        if (backoffUntilMs > nowMs) {
          await sleepBounded(backoffUntilMs - nowMs, sig);
          if (sig.aborted || disposed) break;
        }
        let yieldBeforeNextMs = 0;
        try {
          const binding = opts.getDirectBinding();
          let deltaBlocked = false;
          let wasAborted = false;
          if (needsDeltaPass) {
            if (binding) {
              const startGen = deltaReqGen;
              const dOut = await runDirectEventsDelta(binding, sig);
              if (dOut === 'ok') {
                if (deltaReqGen === startGen) needsDeltaPass = false;
              } else if (dOut === 'terminal' || dOut === 'quota') {
                needsDeltaPass = false;
                needsProgressivePass = false;
                readyDomains.clear();
                readyThreadIds.clear();
                deltaBlocked = true;
              } else {
                deltaBlocked = true;
                if (dOut === 'aborted') wasAborted = true;
                yieldBeforeNextMs = Math.max(yieldBeforeNextMs, dOut === 'more' ? 20 : Math.max(25, yieldUntilMs - now()));
              }
            } else {
              needsDeltaPass = false;
            }
          }
          if (!deltaBlocked && needsProgressivePass) {
            const pOut = binding
              ? await runDirectProgressiveSync(binding, sig)
              : await runMonolithProgressiveSync(sig);
            if (pOut === 'ok' || pOut === 'terminal' || pOut === 'quota') {
              if (pOut !== 'ok' || !binding || priorityThreads.length === 0) {
                needsProgressivePass = false;
              }
            } else {
              if (pOut === 'aborted') wasAborted = true;
              yieldBeforeNextMs = Math.max(
                yieldBeforeNextMs,
                pOut === 'more' ? Math.max(10, tier3aPaceMs) : Math.max(25, yieldUntilMs - now()),
              );
            }
          }
          if (!deltaBlocked && !wasAborted && hasReadyRefreshes()) {
            await flushPendingRefreshes(sig);
          }
          if (!wasAborted) {
            consecutiveErrors = 0;
            backoffUntilMs = 0;
          }
        } catch (err) {
          if (isAbortError(err) || sig.aborted || disposed) break;
          consecutiveErrors++;
          const waitMs = Math.min(30_000, 1_000 * (2 ** Math.min(consecutiveErrors - 1, 5)));
          backoffUntilMs = now() + waitMs;
          if (consecutiveErrors >= MAX_CONSECUTIVE_ERRORS) {
            needsProgressivePass = false;
            needsDeltaPass = false;
          }
          continue;
        }
        if (sig.aborted || disposed || authPaused) break;
        if (needsDeltaPass || needsProgressivePass || hasReadyRefreshes()) {
          await sleepBounded(Math.max(10, yieldBeforeNextMs), sig);
          continue;
        }
        await new Promise<void>((resolve) => {
          const done = (): void => { sig.removeEventListener('abort', done); resolve(); };
          wakeLeaderLoop = done;
          sig.addEventListener('abort', done, { once: true });
        });
      }
    } finally {
      isLeader = false;
      wakeLeaderLoop = null;
    }
  }

  function startLeaderLoop(): void {
    if (disposed || authPaused || !started) return;
    runAc?.abort();
    const ac = new AbortController();
    runAc = ac;
    const ep = scopeEpoch;
    const lockKey = lockName();
    void (async () => {
      while (!ac.signal.aborted && !disposed && !authPaused && ep === scopeEpoch) {
        try {
          await opts.leaderLock.withLock(
            lockKey,
            3_600_000,
            () => runAsLeader(ac.signal, ep),
            ac.signal,
          );
          break;
        } catch (err) {
          if (ac.signal.aborted || disposed || authPaused || ep !== scopeEpoch || isAbortError(err)) break;
          await sleepBounded(50, ac.signal);
        }
      }
    })();
  }

  function handleAuthOrPurge(broadcast: boolean): void {
    authPaused = true;
    scopeEpoch++;
    chunkAc?.abort();
    chunkAc = null;
    runAc?.abort();
    runAc = null;
    isLeader = false;
    clearAllTimers();
    clearPendingRefreshes();
    priorityThreads.length = 0;
    pendingArchiveRoots.clear();
    cursor = emptyCursor();
    syncedSet.clear();
    discoveredChannels = null;
    monoChannelsFetched = false;
    monoChannelsForceFetch = false;
    monoHeadScanned.clear();
    archivePausedForHeadroom = false;
    deltaConfirmed = false;
    removeStorageItem(cursorStorageKey());
    if (broadcast) {
      try { bc?.postMessage({ type: 'purge', scope: scopeSuffix() }); } catch { /* ignore */ }
    }
  }

  const onVisibilityEvent = (): void => {
    if (disposed) return;
    engine.onVisibilityChange(opts.isHidden());
  };
  const onUserInputEvent = (): void => {
    if (!disposed) engine.noteUserActivity({ priority: 'tap' });
  };
  const onOnlineEvent = (): void => {
    if (disposed) return;
    if (isEnvironmentAllowed()) {
      consecutiveErrors = 0;
      backoffUntilMs = 0;
      signalWake();
    } else {
      chunkAc?.abort();
    }
  };
  const onOfflineEvent = (): void => {
    chunkAc?.abort();
  };

  if (opts.document?.addEventListener) {
    const evOpts = opts.signal ? { signal: opts.signal } : undefined;
    opts.document.addEventListener('visibilitychange', onVisibilityEvent, evOpts);
    for (const evName of ['pointerdown', 'keydown', 'input', 'submit']) {
      opts.document.addEventListener(evName, onUserInputEvent, { capture: true, passive: true, ...(opts.signal ? { signal: opts.signal } : {}) });
    }
  }
  if (opts.window?.addEventListener) {
    opts.window.addEventListener('online', onOnlineEvent, ...(opts.signal ? [{ signal: opts.signal }] : []));
    opts.window.addEventListener('offline', onOfflineEvent, ...(opts.signal ? [{ signal: opts.signal }] : []));
  }

  const engine: SyncEngine = {
    start() {
      if (disposed || started) return;
      started = true;
      authPaused = false;
      openBc();
      if (!isEnvironmentAllowed()) return;
      startLeaderLoop();
    },
    noteUserActivity(act) {
      if (disposed) return;
      const delay = act?.priority === 'write' ? Math.max(preemptYieldMs, 350) : preemptYieldMs;
      yieldUntilMs = Math.max(yieldUntilMs, now() + delay);
      chunkAc?.abort();
      const tid = asTrim(act?.threadId);
      if (tid && !syncedSet.has(tid)) {
        const idx = priorityThreads.indexOf(tid);
        if (idx >= 0) priorityThreads.splice(idx, 1);
        priorityThreads.unshift(tid);
        needsProgressivePass = true;
        signalWake();
      }
    },
    onDomainInvalidated(ev) {
      if (disposed || authPaused || !ev || (ev.storeId && ev.storeId !== storeId)) return;
      if (!isEnvironmentAllowed()) return;
      const hidden = opts.isHidden();
      const stopTelemetry = hidden && hiddenSinceMs !== null && now() - hiddenSinceMs >= hiddenTelemetryStopMs;
      const all = [...ev.domains, ...ev.viewerDomains];
      let wakeForRegistry = false;
      for (const dom of all) {
        const clean = dom.trim().toLowerCase();
        if (clean === 'channels:registry') {
          discoveredChannels = null;
          monoChannelsFetched = false;
          monoChannelsForceFetch = true;
          if (!opts.getDirectBinding()) {
            needsProgressivePass = true;
            wakeForRegistry = true;
          }
          continue;
        }
        if (clean.startsWith('thread:')) {
          const tid = dom.trim().slice(7).trim().replace(/^node:/, '');
          if (tid) syncedSet.delete(tid);
        }
        const bucket = classifyDomainBucket(dom);
        if (!bucket) continue;
        if (bucket === 'slow' && stopTelemetry) {
          deferredTelemetry = true;
          continue;
        }
        pendingByBucket[bucket].add(dom);
        scheduleCoalescedRefresh(bucket);
      }
      if (wakeForRegistry) signalWake();
    },
    onStoreEvent(sid, ev) {
      if (disposed || authPaused || (sid && sid !== storeId)) return;
      const kind = asTrim(ev.kind).toLowerCase();
      if (!kind) return;
      const volatile = isVolatileHeartbeatEvent(ev, agentDigests);
      if (!isEnvironmentAllowed()) return;
      if (!needsDeltaPass && deltaInFlight === 0 && deltaConfirmed && isSafeInt(ev.seq) && ev.seq === cursor.eventsSeq + 1) {
        cursor.eventsSeq = ev.seq;
      }
      if (volatile) return;
      const payload = isObj(ev.payload) ? ev.payload : null;
      const tags = payload && Array.isArray(payload['tags'])
        ? payload['tags'].filter((t): t is string => typeof t === 'string')
        : [];
      if (kind.startsWith('edge.') && payload && asTrim(payload['kind']) === 'replies_to') {
        const dst = asTrim(payload['dst']).replace(/^node:/, '');
        if (dst) {
          syncedSet.delete(dst);
          pendingThreadIds.add(dst);
          scheduleCoalescedRefresh('fast');
        }
        return;
      }
      if (tags.includes('task')) {
        pendingByBucket.medium.add('tasks');
        scheduleCoalescedRefresh('medium');
      } else if (tags.includes('inbox')) {
        pendingByBucket.fast.add('inbox');
        scheduleCoalescedRefresh('fast');
      } else if (tags.includes('diff_review')) {
        pendingByBucket.fast.add('diff');
        scheduleCoalescedRefresh('fast');
      } else if (tags.includes('view_class') || tags.includes('view_instance')) {
        pendingByBucket.fast.add('views');
        scheduleCoalescedRefresh('fast');
      } else if (tags.includes('actor') && tags.includes('agent')) {
        pendingByBucket.slow.add('agents');
        scheduleCoalescedRefresh('slow');
      }
    },
    onReconnect(sid) {
      if (disposed || (sid && sid !== storeId)) return;
      authPaused = false;
      consecutiveErrors = 0;
      backoffUntilMs = 0;
      deltaConfirmed = false;
      needsDeltaPass = true;
      deltaReqGen++;
      if (started && !runAc) startLeaderLoop();
      signalWake();
    },
    onVisibilityChange(hidden) {
      if (disposed) return;
      if (hidden) {
        if (hiddenSinceMs === null) hiddenSinceMs = now();
        return;
      }
      hiddenSinceMs = null;
      if (deferredTelemetry) {
        deferredTelemetry = false;
        pendingByBucket.slow.add('agents');
        pendingByBucket.slow.add('quota');
        for (const t of coalesceTimers.values()) clearTimeout(t);
        coalesceTimers.clear();
        promoteBucket('fast');
        promoteBucket('medium');
        promoteBucket('slow');
        signalWake();
      } else if (isEnvironmentAllowed()) {
        signalWake();
      }
    },
    setScope(scope) {
      if (disposed) return;
      const nextP = scope.principalHash !== undefined ? scope.principalHash : principalHash;
      const nextS = scope.storeId !== undefined ? (scope.storeId || 'default') : storeId;
      const nextC = scope.connectionId !== undefined ? scope.connectionId : connectionId;
      if (nextP === principalHash && nextS === storeId && nextC === connectionId) return;
      handleAuthOrPurge(false);
      principalHash = nextP;
      storeId = nextS;
      connectionId = nextC;
      authPaused = false;
      monolithThread404 = false;
      consecutiveErrors = 0;
      backoffUntilMs = 0;
      deltaConfirmed = false;
      needsDeltaPass = true;
      deltaReqGen++;
      needsProgressivePass = true;
      reloadCursorFromStorage();
      if (started) {
        openBc();
        startLeaderLoop();
      }
    },
    purge(targetStoreId) {
      if (targetStoreId && targetStoreId !== storeId) return;
      handleAuthOrPurge(true);
    },
    stats() {
      return {
        started,
        isLeader,
        disposed,
        authPaused,
        paused: !isEnvironmentAllowed(),
        archivePausedForHeadroom,
        resyncCount,
        deltaRequests,
        treeBatches,
        viewRefreshes,
        consecutiveErrors,
        cursor: {
          ...cursor,
          syncedThreads: [...syncedSet],
          channelCursors: { ...cursor.channelCursors },
          monoChannelCursors: { ...cursor.monoChannelCursors },
        },
      };
    },
    dispose() {
      if (disposed) return;
      disposed = true;
      scopeEpoch++;
      chunkAc?.abort();
      chunkAc = null;
      runAc?.abort();
      runAc = null;
      isLeader = false;
      unsubClientActivity?.();
      clearAllTimers();
      closeBc();
      clearPendingRefreshes();
      priorityThreads.length = 0;
      pendingArchiveRoots.clear();
      if (opts.document?.removeEventListener) {
        opts.document.removeEventListener('visibilitychange', onVisibilityEvent);
        for (const evName of ['pointerdown', 'keydown', 'input', 'submit']) {
          opts.document.removeEventListener(evName, onUserInputEvent, true);
        }
      }
      if (opts.window?.removeEventListener) {
        opts.window.removeEventListener('online', onOnlineEvent);
        opts.window.removeEventListener('offline', onOfflineEvent);
      }
      opts.signal?.removeEventListener('abort', onSignalAbort);
    },
  };

  const onSignalAbort = (): void => engine.dispose();
  if (opts.signal?.aborted) engine.dispose();
  else opts.signal?.addEventListener('abort', onSignalAbort, { once: true });

  return engine;
}

export type ShellSyncHostTuple = readonly [
  instanceId: string,
  principalHash: string,
  storeId: string,
  client: SyncEngineClientLike,
  readCache: ReadCache | null,
  offlineCache: OfflineCache | null,
  leaderLock: LeaderLock,
  doc: Document,
  signal: AbortSignal,
  params: { readonly value: { readonly view: string; readonly channel?: string; readonly thread?: string }; peek(): { readonly view: string; readonly channel?: string; readonly thread?: string } },
  enabledPages: { peek(): readonly SyncEnginePageInfo[] },
  resolvedNav: { peek(): { readonly pinned: readonly SyncEnginePageInfo[] } },
  manifestEntries: { peek(): readonly { readonly name: string; readonly entryUrl?: string; readonly styleBundleUrl?: string }[] },
  disabledPlugins: { peek(): readonly string[] },
  sync: {
    readonly value: { readonly storeId?: string; readonly phase?: string; readonly lastSeq?: number };
    peek(): { readonly storeId?: string; readonly phase?: string; readonly lastSeq?: number };
  },
  getBinding: () => DirectStoreBinding | null,
  isLoaded: (name: string) => boolean,
  isOffline: () => boolean,
];

/** Shell-facing adapter that constructs and starts a `SyncEngine` while keeping eager `shell.ts` glue minimal. */
export function attachShellSyncEngine(a: ShellSyncHostTuple): SyncEngine {
  const [
    instanceId, principalHash, storeId, client, readCache, offlineCache, leaderLock,
    doc, signal, params, enabledPages, resolvedNav, manifestEntries,
    disabledPlugins, sync, getBinding, isLoaded, isOffline,
  ] = a;
  const win = doc.defaultView;
  const storage = getWebStorage('local', win);
  const nav = win?.navigator as (Navigator & { scheduling?: { isInputPending?: () => boolean } }) | undefined;
  const eng = createSyncEngine({
    instanceId,
    principalHash,
    storeId: sync.peek().storeId || storeId,
    client,
    readCache,
    offlineCache,
    leaderLock,
    storage,
    window: win,
    document: doc,
    signal,
    getDirectBinding: getBinding,
    getInitialSinceSeq: (sid) => {
      const s = sync.peek();
      return s.phase === 'live' && (s.storeId || storeId) === sid && isSafeInt(s.lastSeq) && s.lastSeq > 0
        ? s.lastSeq
        : 0;
    },
    getActiveView: () => params.peek().view,
    getActiveChannel: () => (params.peek().channel || 'main').trim() || 'main',
    getChannels: () => [{ id: (params.peek().channel || 'main').trim() || 'main' }],
    getEnabledPages: () => enabledPages.peek(),
    getPinnedNavPages: () => {
      const mf = manifestEntries.peek();
      return resolvedNav.peek().pinned.map((pg) => {
        const me = mf.find((x) => x.name === pg.plugin);
        return {
          id: pg.id,
          plugin: pg.plugin,
          ...(me?.entryUrl ? { entryUrl: me.entryUrl } : {}),
          ...(me?.styleBundleUrl ? { styleBundleUrl: me.styleBundleUrl } : {}),
        };
      });
    },
    getDisabledPlugins: () => disabledPlugins.peek(),
    isPluginLoaded: isLoaded,
    isOnline: () => !isOffline(),
    isHidden: () => doc.visibilityState === 'hidden',
    isInputPending: () => {
      try { return Boolean(nav?.scheduling?.isInputPending?.()); } catch { return false; }
    },
  });
  const onDomRev = (ev: Event): void => {
    const d = (ev as CustomEvent<DomainInvalidationEvent>).detail;
    if (d) eng.onDomainInvalidated(d);
  };
  doc.addEventListener?.('imp-domain-rev', onDomRev, { signal });
  let lastTh = params.peek().thread ?? '';
  effect(() => {
    const th = params.value.thread ?? '';
    if (th && th !== lastTh) eng.noteUserActivity({ priority: 'nav', threadId: th });
    lastTh = th;
  }, { signal });
  effect(() => {
    const sid = sync.value.storeId;
    if (sid) eng.setScope({ storeId: sid });
  }, { signal });
  eng.start();
  return eng;
}
