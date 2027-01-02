// packages/diff/ui/diff_api.ts — `/api/diff/*` client with partitioned L1 + `peekPage` SWR,
// abort-safe single-flight GET dedup, and `@imp/core/prefetch`-governed intent/lookahead.

import type { DiffViewBlameSpan, DiffViewSpan } from '@imp/components/diff_view';
import type { ImpToast, WorkingToastScope } from '@imp/components/toast';
import type { ImpClient, ImpHttpError } from '@imp/core/host/client';
import { IDB_PREFIX, type JsonValue, type PurgeTarget, onCrossTabPurge } from '@imp/core/idb';
import {
  createPrefetchScheduler,
  type PrefetchClient,
  type PrefetchClientActivity,
  type PrefetchContext,
  type PrefetchScheduler,
} from '@imp/core/prefetch';
import { computeReviewedState, isSafeRaster, putLru, touchLru } from './diff_model.js';
import {
  type BlobRef,
  type ChangeSnapshot,
  type ChangeTour,
  type ComposerPublishState,
  type ContextLines,
  DIFF_FILES_SNAP_KEY,
  DIFF_MAX_L1_FILES,
  DIFF_MAX_L1_FILE_BYTES,
  DIFF_MAX_L1_SNAPSHOTS,
  DIFF_MAX_L1_TOURS,
  DIFF_META_SNAP_KEY,
  DIFF_PREFETCH_FRESH_MS,
  type DiffBlobPair,
  type DiffDraft,
  type DiffListResp,
  type DiffProgressView,
  type DiffReviewResp,
  type DiffSide,
  type DiffSubmitReviewResp,
  type DiffTaskInfo,
  type FileDiff,
  type FileDiffMeta,
  type SubmitGrouping,
  type SubmitMode,
} from './diff_types.js';
import type { DiffCachedPage, DiffOfflineCacheLike, DiffPeekPageOptions } from './index.js';

export {
  ACTION_DIFF_PROGRESS,
  ACTION_DIFF_REPLY,
  ACTION_DIFF_RESOLVE,
  ACTION_DIFF_SUBMIT,
  DIFF_OUTBOX_KINDS,
  type DiffOutboxEvent,
  type DiffOutboxProjection,
  asDiffOutboxState,
  collectDiffCommentDeps,
  enqueueDiffProgress,
  enqueueDiffReply,
  enqueueDiffResolve,
  enqueueDiffSubmit,
  executeDiffOutboxAction,
  extractRestoredDiffDrafts,
  projectDiffOutbox,
  rebaseDiffConflictPayload,
  registerDiffOutboxExecutors,
  runDiffOp,
  subscribeDiffOutboxEvents,
} from './diff_types.js';

export type DiffHttpClient = Pick<ImpClient, 'fetch' | 'json' | 'resolveUrl' | 'fetchBlobObjectUrl' | 'baseUrl'>;
export type DiffPurgeReason = 'scope' | 'auth' | 'purge' | 'dispose';
export type DiffDwellChannel = 'hover' | 'focus' | 'next';

export interface DiffCacheScope {
  readonly instanceId: string;
  readonly principalHash: string;
  readonly storeId: string;
  readonly viewer: string;
  readonly dbName: string;
  readonly key: string;
}

export interface DiffCacheHit<T> {
  readonly data: T;
  readonly etag: string | null;
  readonly fetchedAtMs: number;
  readonly freshPrefetch: boolean;
}

export type DiffPrefetchTarget =
  | { readonly kind: 'snapshot'; readonly changeRef: string; readonly rev?: string; readonly base?: string; readonly scope?: string; readonly withTour?: (snap: ChangeSnapshot) => boolean }
  | { readonly kind: 'tour'; readonly changeRef: string; readonly snapHash: string; readonly baseSnapHash?: string | null }
  | { readonly kind: 'file'; readonly changeRef: string; readonly snapHash: string; readonly path: string; readonly ignoreWs?: boolean };

export interface DiffApiOptions {
  readonly offlineCache?: DiffOfflineCacheLike | null;
  readonly getSyncStoreId?: () => string;
  readonly getInstanceId?: () => string;
  readonly getPrincipalHash?: () => string;
  readonly getViewer?: () => string;
  readonly getSeq?: () => number;
  readonly signal?: AbortSignal;
  readonly hostSignal?: AbortSignal;
  readonly now?: () => number;
  readonly onPurge?: (reason: DiffPurgeReason) => void;
  readonly prefetch?: PrefetchScheduler;
  readonly canPrefetch?: () => boolean;
  readonly maxL1Snapshots?: number;
  readonly maxL1Tours?: number;
  readonly maxL1Files?: number;
  readonly maxL1FileBytes?: number;
  readonly prefetchDwellMs?: number;
  readonly prefetchFreshMs?: number;
}

const OFFLINE_CACHE_KEY = Symbol.for('imp.offlineCache.v1');
const PREFETCH_KEY = Symbol.for('imp.prefetch.v1');
const CACHE_PURGE_CHANNEL = `${IDB_PREFIX}:cache-purge`;
const SNAP_SCOPE_KEY = 'snap';
const SNAP_VERSION = 1;
const MAX_PERSIST_META = 6;
const MAX_PERSIST_FILES = 16;
const MAX_PERSIST_FILE_BYTES = 256 * 1024;
const MAX_PERSIST_BUNDLE_BYTES = 768 * 1024;
const PREFETCH_PATHS: ReadonlySet<string> = new Set(['/api/diff/snapshot', '/api/diff/tour', '/api/diff/file']);
const ENC = new TextEncoder();

export const errMsg = (e: unknown): string => (e instanceof Error && e.message ? e.message : String(e));
export const errStatus = (e: unknown): number => (e && typeof e === 'object' && typeof (e as { status?: unknown }).status === 'number' ? (e as { status: number }).status : 0);
export const isAbort = (e: unknown): boolean => Boolean(e && typeof e === 'object' && (e as { name?: string }).name === 'AbortError');
export const isAuthError = (e: unknown): boolean => {
  if (!e || typeof e !== 'object') return false;
  const o = e as { status?: unknown; code?: unknown; name?: unknown };
  return o.status === 401 || o.code === 'auth_required' || o.name === 'AuthRequiredError';
};
export const stripBlobPrefix = (r: string): string => (r.startsWith('blob:') ? r.slice(5) : r);

const isRec = (v: unknown): v is Record<string, unknown> => v !== null && typeof v === 'object' && !Array.isArray(v);
const isSafeKey = (k: string): boolean => k.length > 0 && k !== '__proto__' && k !== 'constructor' && k !== 'prototype';
const trimStr = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');
const abortErr = (): Error => Object.assign(new Error('Aborted'), { name: 'AbortError' });
const unref = (h: unknown): void => { (h as { unref?: () => void } | null)?.unref?.(); };

export function isAllowedDiffPrefetchUrl(u: string): boolean {
  return PREFETCH_PATHS.has(u.split(/[?#]/, 1)[0] ?? '');
}

export function resolveDiffOfflineCache(explicit?: DiffOfflineCacheLike | null): DiffOfflineCacheLike | null {
  if (explicit === null) return null;
  const raw = explicit !== undefined ? explicit : (globalThis as Record<symbol, unknown>)[OFFLINE_CACHE_KEY];
  if (!isRec(raw) || typeof raw['getPage'] !== 'function' || typeof raw['putPage'] !== 'function') return null;
  return raw as unknown as DiffOfflineCacheLike;
}

export function resolveDiffStoreId(syncStoreId: string, hostStoreId: string, partStoreId = ''): string {
  const ss = syncStoreId.trim(), hs = hostStoreId.trim();
  return (ss && ss !== 'default' ? ss : '') || (hs && hs !== 'default' ? hs : '') || ss || hs || partStoreId.trim() || 'default';
}

export function resolveDiffCacheScope(
  client: DiffHttpClient,
  oc: DiffOfflineCacheLike | null,
  hostStoreId: string,
  opts: Pick<DiffApiOptions, 'getSyncStoreId' | 'getInstanceId' | 'getPrincipalHash' | 'getViewer'> = {},
): DiffCacheScope {
  const part = oc?.partition;
  const clientInst = trimStr((client as { instanceId?: unknown }).instanceId);
  const instanceId = trimStr(opts.getInstanceId?.()) || trimStr(part?.instanceId) || clientInst || 'default';
  const principalHash = trimStr(opts.getPrincipalHash?.()) || trimStr(part?.principalHash);
  const storeId = resolveDiffStoreId(trimStr(opts.getSyncStoreId?.()), hostStoreId, trimStr(part?.storeId));
  const viewer = trimStr(opts.getViewer?.());
  const dbName = trimStr(part?.dbName);
  return { instanceId, principalHash, storeId, viewer, dbName, key: `${instanceId}\0${principalHash}\0${principalHash ? '' : viewer}\0${storeId}` };
}

const ocMatches = (oc: DiffOfflineCacheLike, s: DiffCacheScope): boolean => {
  const p = oc.partition;
  return !p || (p.instanceId.trim() === s.instanceId && p.principalHash.trim() === s.principalHash && p.storeId.trim() === s.storeId);
};

const envMatches = (raw: Record<string, unknown>, s: DiffCacheScope): boolean => {
  if (raw['v'] !== SNAP_VERSION) return false;
  if (trimStr(raw['instanceId']) !== s.instanceId || trimStr(raw['principalHash']) !== s.principalHash || trimStr(raw['storeId']) !== s.storeId) return false;
  const ev = trimStr(raw['viewer']);
  return s.principalHash ? !(ev && s.viewer && ev !== s.viewer) : ev === s.viewer;
};

const peekOpts = (oc: DiffOfflineCacheLike, s: DiffCacheScope): DiffPeekPageOptions =>
  oc.partition
    ? { instanceId: s.instanceId, principalHash: s.principalHash, storeId: s.storeId, allowStale: true }
    : { storeId: s.storeId, allowStale: true };

const matchesPurge = (t: PurgeTarget, s: DiffCacheScope): boolean =>
  t === null || (typeof t === 'string' ? (!s.dbName || t === s.dbName) : (isRec(t) && t['instanceId'] === s.instanceId));

const isSnap = (v: unknown): v is ChangeSnapshot =>
  isRec(v) && typeof v['change_ref'] === 'string' && typeof v['change_key'] === 'string'
  && isRec(v['rev']) && typeof v['rev']['rev_id'] === 'string' && typeof v['rev']['snapshot_hash'] === 'string'
  && Array.isArray(v['files']) && Array.isArray(v['revisions']) && isRec(v['stats']) && isRec(v['caps']);

const isTour = (v: unknown): v is ChangeTour =>
  isRec(v) && typeof v['tour_id'] === 'string' && typeof v['snapshot_hash'] === 'string'
  && Array.isArray(v['slices']) && isRec(v['coverage']);

const isFileDiff = (v: unknown): v is FileDiff =>
  isRec(v) && typeof v['snapshot_hash'] === 'string' && Array.isArray(v['hunks']);

const isReviewResp = (v: unknown): v is DiffReviewResp =>
  isRec(v) && typeof v['change_ref'] === 'string' && typeof v['change_key'] === 'string' && Array.isArray(v['comments']);

const approxBytes = (v: unknown): number => {
  try {
    const s = JSON.stringify(v);
    return typeof s === 'string' ? ENC.encode(s).byteLength : Number.MAX_SAFE_INTEGER;
  } catch { return Number.MAX_SAFE_INTEGER; }
};

interface CacheEntry<T> {
  readonly data: T;
  readonly etag: string | null;
  readonly fetchedAtMs: number;
  readonly bytes: number;
  prefetched?: boolean;
  seq?: number;
}

interface GetResult<T> {
  readonly data: T;
  readonly etag: string | null;
  readonly notModified: boolean;
  readonly hadForeground: boolean;
}

interface InFlightGet {
  readonly ac: AbortController;
  readonly promise: Promise<GetResult<unknown>>;
  waiters: number;
  foreground: number;
}

type PrefetchFetch = PrefetchContext['fetch'];
type QueryParams = Record<string, string | number | boolean | undefined>;

function decodeEntries<T>(raw: unknown, fbTs: number, guard: (v: unknown) => v is T): Map<string, CacheEntry<T>> {
  const out = new Map<string, CacheEntry<T>>();
  if (!isRec(raw)) return out;
  for (const k of Object.keys(raw)) {
    if (!isSafeKey(k)) continue;
    const it = raw[k];
    if (!isRec(it) || !guard(it['data'])) continue;
    const etag = typeof it['etag'] === 'string' && it['etag'] ? it['etag'] : null;
    const ts = typeof it['fetchedAtMs'] === 'number' && Number.isFinite(it['fetchedAtMs']) ? it['fetchedAtMs'] : fbTs;
    const bytes = typeof it['bytes'] === 'number' && Number.isFinite(it['bytes']) && it['bytes'] >= 0 ? it['bytes'] : 0;
    out.set(k, { data: it['data'], etag, fetchedAtMs: ts, bytes });
  }
  return out;
}

function packEntries<T>(entries: Iterable<readonly [string, CacheEntry<T>]>): Record<string, unknown> {
  const obj = Object.create(null) as Record<string, unknown>;
  for (const [k, e] of entries) {
    if (isSafeKey(k)) obj[k] = { etag: e.etag, fetchedAtMs: e.fetchedAtMs, bytes: e.bytes, data: e.data };
  }
  return obj;
}

function envHeader(s: DiffCacheScope): Record<string, unknown> {
  return { v: SNAP_VERSION, instanceId: s.instanceId, principalHash: s.principalHash, storeId: s.storeId, ...(s.viewer ? { viewer: s.viewer } : {}) };
}

function trimToBytes<T>(map: Map<string, CacheEntry<T>>, budget: number): void {
  let sum = 0;
  for (const [k, e] of map) sum += e.bytes + k.length + 64;
  while (map.size > 0 && sum > budget) {
    const oldest = map.entries().next().value;
    if (!oldest) break;
    map.delete(oldest[0]);
    sum -= oldest[1].bytes + oldest[0].length + 64;
  }
  while (map.size > 0 && approxBytes(packEntries(map)) > budget) {
    const oldest = map.keys().next().value;
    if (oldest === undefined) break;
    map.delete(oldest);
  }
}

async function readHttpError(r: Response, fb: string): Promise<ImpHttpError> {
  const s = r.status;
  let m = `${fb} (${s})`;
  let c: string | undefined = s === 401 ? 'auth_required' : undefined;
  const d: unknown = await r.json().catch(() => null);
  if (isRec(d)) {
    if (typeof d['error'] === 'string' && d['error']) m = d['error'];
    if (typeof d['code'] === 'string' && d['code']) c = d['code'];
  }
  return Object.assign(new Error(m), { name: s === 401 ? 'AuthRequiredError' : 'ImpHttpError', status: s, ...(c !== undefined ? { code: c } : {}) });
}

/** Converts canonical UTF-8 byte-offset `DiffSpan`s to UTF-16 code-unit offsets for `<imp-diff-view>`. */
export function utf8SpansToUtf16(text: string, spans: readonly DiffViewSpan[]): readonly DiffViewSpan[] {
  if (!spans.length || !text) return spans;
  let nonAscii = false;
  for (let i = 0; i < text.length; i++) if (text.charCodeAt(i) > 0x7f) { nonAscii = true; break; }
  if (!nonAscii) return spans;
  const b2u: number[] = [], b2uEnd: number[] = [];
  for (let i = 0; i < text.length; ) {
    const cp = text.codePointAt(i)!;
    const uLen = cp > 0xffff ? 2 : 1;
    const bLen = cp <= 0x7f ? 1 : cp <= 0x7ff ? 2 : cp <= 0xffff ? 3 : 4;
    for (let k = 0; k < bLen; k++) { b2u.push(i); b2uEnd.push(k === 0 ? i : i + uLen); }
    i += uLen;
  }
  b2u.push(text.length);
  b2uEnd.push(text.length);
  const maxB = b2u.length - 1;
  const clamp = (n: number): number => (Number.isFinite(n) ? Math.max(0, Math.min(maxB, Math.trunc(n))) : 0);
  return spans.map((sp) => ({ ...sp, start: b2u[clamp(sp.start)]!, end: b2uEnd[clamp(sp.end)]! }));
}

export function normalizeFileDiffSpans(fd: FileDiff): FileDiff {
  let anyHunk = false;
  const hunks = fd.hunks.map((h) => {
    let anyLine = false;
    const lines = h.lines.map((l) => {
      if (!l.spans?.length) return l;
      const next = utf8SpansToUtf16(l.text, l.spans);
      if (next === l.spans) return l;
      anyLine = true;
      return { ...l, spans: next };
    });
    if (!anyLine) return h;
    anyHunk = true;
    return { ...h, lines };
  });
  return anyHunk ? { ...fd, hunks } : fd;
}

export function createDiffApi(client: DiffHttpClient, getStoreId: () => string, opts: DiffApiOptions = {}) {
  const now = opts.now ?? Date.now;
  const maxSnaps = Math.max(0, opts.maxL1Snapshots ?? DIFF_MAX_L1_SNAPSHOTS);
  const maxTours = Math.max(0, opts.maxL1Tours ?? DIFF_MAX_L1_TOURS);
  const maxFiles = Math.max(0, opts.maxL1Files ?? DIFF_MAX_L1_FILES);
  const maxFileBytes = Math.max(0, opts.maxL1FileBytes ?? DIFF_MAX_L1_FILE_BYTES);
  const dwellMs = opts.prefetchDwellMs !== undefined ? Math.max(0, opts.prefetchDwellMs) : undefined;
  const freshMs = Math.max(0, opts.prefetchFreshMs ?? DIFF_PREFETCH_FRESH_MS);
  const getOc = (): DiffOfflineCacheLike | null => resolveDiffOfflineCache(opts.offlineCache);
  const curSeq = (): number => opts.getSeq?.() ?? 0;

  let scope = resolveDiffCacheScope(client, getOc(), getStoreId(), opts);
  let epoch = 0, disposed = false, fileBytes = 0;
  const l1Snaps = new Map<string, CacheEntry<ChangeSnapshot>>();
  const l1Tours = new Map<string, CacheEntry<ChangeTour>>();
  const l1Files = new Map<string, CacheEntry<FileDiff>>();
  const l1Reviews = new Map<string, CacheEntry<DiffReviewResp>>();
  const inFlight = new Map<string, InFlightGet>();
  const objectUrls = new Set<string>();

  const persisted = { meta: false, files: false };
  const writing = { meta: false, files: false };
  const dirty = { meta: false, files: false };
  const coldChecked = { meta: false, files: false };
  const coldInFlight: { meta: Promise<void> | null; files: Promise<void> | null } = { meta: null, files: null };
  let lastMetaPayload: unknown = null, lastFilesPayload: unknown = null;

  const sharedPf = opts.prefetch ?? ((globalThis as Record<symbol, unknown>)[PREFETCH_KEY] as PrefetchScheduler | undefined);
  let fgReads = 0;
  let pfActCb: ((s: PrefetchClientActivity) => void) | null = null;
  const emitFg = (): void => { pfActCb?.({ reads: fgReads, mutations: 0, authRequired: false }); };
  const rawPfClient = client as unknown as PrefetchClient;
  const pf = sharedPf ?? createPrefetchScheduler({
    client: typeof rawPfClient.onActivity === 'function'
      ? rawPfClient
      : {
          baseUrl: client.baseUrl,
          instanceId: rawPfClient.instanceId,
          fetch: (p, i) => client.fetch(p, i),
          onActivity: (cb) => { pfActCb = cb; return () => { if (pfActCb === cb) pfActCb = null; }; },
        },
    now,
    scope: { instanceId: scope.instanceId, principal: scope.principalHash || scope.viewer, storeId: scope.storeId },
  });
  const pfKeys = new Map<string, DiffDwellChannel | 'promote'>();
  const consumePf = (u: string): void => { void pf.consume(u); pfKeys.delete(u); };

  const url = (path: string, params: QueryParams = {}): string => {
    const qs = new URLSearchParams();
    const sid = scope.storeId;
    if (sid && sid !== 'default') qs.set('store_id', sid);
    for (const [k, v] of Object.entries(params)) if (v !== undefined && v !== '') qs.set(k, String(v));
    const s = qs.toString();
    return s ? `${path}?${s}` : path;
  };
  const snapUrl = (ref: string, rev: string, base: string, sc?: string): string =>
    url('/api/diff/snapshot', { change_ref: ref, rev: rev || undefined, base: base || undefined, scope: sc });
  const tourUrl = (ref: string, sh: string, baseSh?: string | null): string =>
    url('/api/diff/tour', { change_ref: ref, snapshot_hash: sh, ...(baseSh ? { base_snapshot_hash: baseSh } : {}) });
  const fileUrl = (ref: string, sh: string, path: string, ws: boolean, cursor?: string): string =>
    url('/api/diff/file', { change_ref: ref, snapshot_hash: sh, path, ...(ws ? { ignore_whitespace: true } : {}), ...(cursor ? { cursor } : {}) });

  const snapKey = (ref: string, rev: string, base: string, sc?: string): string => `s:${ref}\0${rev}\0${base}\0${sc ?? ''}`;
  const tourKey = (ref: string, sh: string, baseSh?: string | null): string => `t:${ref}\0${sh}\0${baseSh ?? ''}`;
  const fileKey = (ref: string, sh: string, path: string, ws: boolean): string => `f:${ref}\0${sh}\0${path}\0${ws ? 1 : 0}`;
  const revKey = (ref: string, sh?: string): string => `r:${ref}\0${sh ?? ''}`;
  const flightKey = (u: string): string => `${scope.key}\0${u}`;

  const putFileL1 = (k: string, e: CacheEntry<FileDiff>): void => {
    const prev = l1Files.get(k);
    if (prev) { fileBytes -= prev.bytes; l1Files.delete(k); }
    if (maxFiles <= 0 || e.bytes > maxFileBytes) return;
    l1Files.set(k, e);
    fileBytes += e.bytes;
    while (l1Files.size > maxFiles || fileBytes > maxFileBytes) {
      const oldest = l1Files.entries().next().value;
      if (!oldest) break;
      l1Files.delete(oldest[0]);
      fileBytes -= oldest[1].bytes;
    }
  };

  const revokeUrls = (): void => {
    for (const u of objectUrls) { try { URL.revokeObjectURL(u); } catch { /* noop */ } }
    objectUrls.clear();
  };

  let nextGen = 0;
  let pfCanceling = false;
  const cancelDwell = (ch?: DiffDwellChannel): void => {
    if (!ch || ch === 'next') nextGen++;
    const keys: string[] = [];
    for (const [k, c] of pfKeys) {
      if (c === 'promote' || (ch && c !== ch)) continue;
      keys.push(k);
    }
    for (const k of keys) pfKeys.delete(k);
    // Cancel newest/queued first and suppress re-entrant wake() starts during batch cancellation.
    pfCanceling = true;
    try { for (let i = keys.length - 1; i >= 0; i--) pf.cancel(keys[i]!); }
    finally { pfCanceling = false; }
  };

  const cancelPrefetches = (keepKeys?: ReadonlySet<string>): void => {
    nextGen++;
    const keys: string[] = [];
    for (const k of pfKeys.keys()) {
      if (!keepKeys?.has(k)) keys.push(k);
    }
    for (const k of keys) pfKeys.delete(k);
    pfCanceling = true;
    try { for (let i = keys.length - 1; i >= 0; i--) pf.cancel(keys[i]!); }
    finally { pfCanceling = false; }
  };

  const dropBundleL1 = (kind: 'meta' | 'files'): void => {
    persisted[kind] = false;
    if (kind === 'meta') { l1Snaps.clear(); l1Tours.clear(); l1Reviews.clear(); lastMetaPayload = null; }
    else { l1Files.clear(); fileBytes = 0; lastFilesPayload = null; }
  };

  const wipe = (reason: DiffPurgeReason, notifyOcAuth = false, notify = true): void => {
    epoch++;
    dropBundleL1('meta');
    dropBundleL1('files');
    dirty.meta = false; dirty.files = false;
    coldChecked.meta = false; coldChecked.files = false;
    coldInFlight.meta = null; coldInFlight.files = null;
    cancelPrefetches();
    if (!sharedPf) {
      if (reason === 'auth') pf.setAuthState('expired');
      else if (reason === 'scope') pf.setScope({ instanceId: scope.instanceId, principal: scope.principalHash || scope.viewer, storeId: scope.storeId });
      else if (reason === 'purge') { pf.setAuthState('unverified'); pf.setAuthState('authenticated'); }
    }
    const pending = [...inFlight.values()];
    inFlight.clear();
    for (const p of pending) p.ac.abort();
    revokeUrls();
    if (notifyOcAuth) void getOc()?.handleAuthRequired?.().catch(() => {});
    if (notify) opts.onPurge?.(reason);
  };

  const syncScope = (): boolean => {
    const next = resolveDiffCacheScope(client, getOc(), getStoreId(), opts);
    const viewerMismatch = Boolean(scope.principalHash && scope.viewer && next.viewer && scope.viewer !== next.viewer);
    if (next.key !== scope.key || viewerMismatch) {
      scope = next;
      wipe('scope', false, true);
      return true;
    }
    scope = next;
    return false;
  };

  const peekSafe = (oc: DiffOfflineCacheLike | null, key: string, s: DiffCacheScope): { ok: boolean; page: DiffCachedPage<unknown> | null } => {
    if (!oc || typeof oc.peekPage !== 'function') return { ok: false, page: null };
    if (!ocMatches(oc, s)) return { ok: true, page: null };
    try { return { ok: true, page: oc.peekPage<unknown>(key, peekOpts(oc, s)) }; }
    catch { return { ok: true, page: null }; }
  };

  const hydrateMetaPage = (page: DiffCachedPage<unknown> | null, s: DiffCacheScope): void => {
    if (!page || page.payload === lastMetaPayload || !isRec(page.payload) || !envMatches(page.payload, s)) return;
    lastMetaPayload = page.payload;
    coldChecked.meta = true;
    const fb = typeof page.fetchedAt === 'number' && Number.isFinite(page.fetchedAt) ? page.fetchedAt : now();
    for (const [k, e] of decodeEntries(page.payload['snapshots'], fb, isSnap)) {
      const cur = l1Snaps.get(k);
      if (!cur || e.fetchedAtMs > cur.fetchedAtMs) putLru(l1Snaps, k, e, maxSnaps);
    }
    for (const [k, e] of decodeEntries(page.payload['tours'], fb, isTour)) {
      const cur = l1Tours.get(k);
      if (!cur || e.fetchedAtMs > cur.fetchedAtMs) putLru(l1Tours, k, e, maxTours);
    }
    for (const [k, e] of decodeEntries(page.payload['reviews'], fb, isReviewResp)) {
      const cur = l1Reviews.get(k);
      if (!cur || e.fetchedAtMs > cur.fetchedAtMs) putLru(l1Reviews, k, e, maxSnaps);
    }
  };

  const hydrateFilesPage = (page: DiffCachedPage<unknown> | null, s: DiffCacheScope): void => {
    if (!page || page.payload === lastFilesPayload || !isRec(page.payload) || !envMatches(page.payload, s)) return;
    lastFilesPayload = page.payload;
    coldChecked.files = true;
    const fb = typeof page.fetchedAt === 'number' && Number.isFinite(page.fetchedAt) ? page.fetchedAt : now();
    for (const [k, e] of decodeEntries(page.payload['files'], fb, isFileDiff)) {
      if (l1Files.has(k)) continue;
      putFileL1(k, e.bytes > 0 ? e : { ...e, bytes: approxBytes(e.data) });
    }
  };

  const reconcileBundle = (kind: 'meta' | 'files'): void => {
    if (disposed) return;
    const oc = getOc();
    if (!oc) {
      if (persisted[kind]) dropBundleL1(kind);
      return;
    }
    const res = peekSafe(oc, kind === 'meta' ? DIFF_META_SNAP_KEY : DIFF_FILES_SNAP_KEY, scope);
    if (!res.ok) return;
    if (res.page === null) {
      // Host L1 dropped or wiped this bundle (sign-out, 401, store reset, or eviction); never resurrect.
      if (persisted[kind]) dropBundleL1(kind);
      return;
    }
    persisted[kind] = true;
    if (kind === 'meta') hydrateMetaPage(res.page, scope);
    else hydrateFilesPage(res.page, scope);
  };

  const loadColdBundle = (kind: 'meta' | 'files'): Promise<void> => {
    syncScope();
    reconcileBundle(kind);
    const oc = getOc();
    if (disposed || coldChecked[kind] || !oc || !ocMatches(oc, scope)) return Promise.resolve();
    if (coldInFlight[kind]) return coldInFlight[kind]!;
    const myEpoch = epoch, myScope = scope, key = kind === 'meta' ? DIFF_META_SNAP_KEY : DIFF_FILES_SNAP_KEY;
    const p = oc.getPage<unknown>(key)
      .then((page) => {
        if (disposed || myEpoch !== epoch || !ocMatches(oc, myScope)) return;
        coldChecked[kind] = true;
        if (kind === 'meta') hydrateMetaPage(page, myScope);
        else hydrateFilesPage(page, myScope);
        if (page && peekSafe(oc, key, myScope).page !== null) persisted[kind] = true;
      })
      .catch(() => { if (myEpoch === epoch) coldChecked[kind] = true; })
      .finally(() => { if (coldInFlight[kind] === p) coldInFlight[kind] = null; });
    coldInFlight[kind] = p;
    return p;
  };

  const persistBundle = (kind: 'meta' | 'files'): void => {
    if (disposed) return;
    const oc = getOc();
    if (!oc || !ocMatches(oc, scope)) return;
    if (writing[kind]) { dirty[kind] = true; return; }
    writing[kind] = true;
    dirty[kind] = false;
    const myEpoch = epoch, myScope = scope, key = kind === 'meta' ? DIFF_META_SNAP_KEY : DIFF_FILES_SNAP_KEY;
    const prior = peekSafe(oc, key, myScope).page;
    const priorObj = prior && isRec(prior.payload) && envMatches(prior.payload, myScope) ? prior.payload : null;
    const fb = prior?.fetchedAt ?? now();
    let payload: Record<string, unknown>;
    if (kind === 'meta') {
      const snaps = decodeEntries(priorObj?.['snapshots'], fb, isSnap);
      for (const [k, e] of l1Snaps) putLru(snaps, k, e, MAX_PERSIST_META);
      const tours = decodeEntries(priorObj?.['tours'], fb, isTour);
      for (const [k, e] of l1Tours) putLru(tours, k, e, MAX_PERSIST_META);
      const reviews = decodeEntries(priorObj?.['reviews'], fb, isReviewResp);
      for (const [k, e] of l1Reviews) putLru(reviews, k, e, MAX_PERSIST_META);
      trimToBytes(snaps, MAX_PERSIST_BUNDLE_BYTES * 0.4);
      trimToBytes(tours, MAX_PERSIST_BUNDLE_BYTES * 0.35);
      trimToBytes(reviews, MAX_PERSIST_BUNDLE_BYTES * 0.25);
      payload = { ...envHeader(myScope), snapshots: packEntries(snaps), tours: packEntries(tours), reviews: packEntries(reviews) };
    } else {
      const files = decodeEntries(priorObj?.['files'], fb, isFileDiff);
      for (const [k, e] of l1Files) if (e.bytes <= MAX_PERSIST_FILE_BYTES) putLru(files, k, e, MAX_PERSIST_FILES);
      trimToBytes(files, MAX_PERSIST_BUNDLE_BYTES);
      payload = { ...envHeader(myScope), files: packEntries(files) };
    }
    const seq = curSeq();
    void oc.putPage({ key, scopeKey: SNAP_SCOPE_KEY, kind: 'snap', payload: payload as unknown as JsonValue, ...(seq > 0 ? { asOfSeq: seq } : {}) })
      .catch(() => false)
      .then((ok) => {
        writing[kind] = false;
        if (disposed) { dirty[kind] = false; return; }
        if (myEpoch === epoch && ok && ocMatches(oc, myScope)) {
          const seen = peekSafe(oc, key, myScope).page;
          if (seen !== null) {
            persisted[kind] = true;
            if (kind === 'meta') lastMetaPayload = seen.payload;
            else lastFilesPayload = seen.payload;
          }
        }
        if (dirty[kind]) persistBundle(kind);
      });
  };

  const toHit = <T>(e: CacheEntry<T> | undefined, consume: boolean): DiffCacheHit<T> | null => {
    if (!e) return null;
    const fresh = Boolean(e.prefetched && now() - e.fetchedAtMs <= freshMs && (e.seq === undefined || e.seq === curSeq()));
    if (consume && e.prefetched) e.prefetched = false;
    return { data: e.data, etag: e.etag, fetchedAtMs: e.fetchedAtMs, freshPrefetch: fresh };
  };

  const peekSnapshot = (ref: string, rev: string, base: string, sc?: string, consume = false): DiffCacheHit<ChangeSnapshot> | null => {
    syncScope();
    reconcileBundle('meta');
    const hit = toHit(touchLru(l1Snaps, snapKey(ref, rev, base, sc)), consume);
    if (hit && consume) consumePf(snapUrl(ref, rev, base, sc));
    return hit;
  };

  const peekTour = (ref: string, sh: string, baseSh?: string | null, consume = false): DiffCacheHit<ChangeTour> | null => {
    syncScope();
    if (!sh) return null;
    reconcileBundle('meta');
    const e = touchLru(l1Tours, tourKey(ref, sh, baseSh));
    const hit = e && e.data.snapshot_hash === sh ? toHit(e, consume) : null;
    if (hit && consume) consumePf(tourUrl(ref, sh, baseSh));
    return hit;
  };

  const peekFile = (ref: string, sh: string, path: string, ws: boolean, consume = true): FileDiff | null => {
    syncScope();
    if (!sh) return null;
    reconcileBundle('files');
    const e = touchLru(l1Files, fileKey(ref, sh, path, ws));
    if (!e || e.data.snapshot_hash !== sh) return null;
    if (consume) consumePf(fileUrl(ref, sh, path, ws));
    return e.data;
  };

  const peekReview = (ref: string, sh?: string): DiffReviewResp | null => {
    syncScope();
    reconcileBundle('meta');
    return touchLru(l1Reviews, revKey(ref, sh))?.data ?? null;
  };

  const singleFlightGet = <T>(
    u: string,
    sig: AbortSignal,
    cfg: { readonly etag?: string | null; readonly fallback?: T; readonly prefetchFetch?: PrefetchFetch } = {},
  ): Promise<GetResult<T>> => {
    if (disposed || sig.aborted) return Promise.reject(abortErr());
    const isPf = Boolean(cfg.prefetchFetch);
    if (isPf && !isAllowedDiffPrefetchUrl(u)) return Promise.reject(new Error(`Prefetch blocked: ${u}`));
    if (!isPf && isAllowedDiffPrefetchUrl(u)) consumePf(u);
    const fk = flightKey(u);
    let entry = inFlight.get(fk);
    if (!entry) {
      const ac = new AbortController(), myEpoch = epoch;
      const headers: Record<string, string> = { accept: 'application/json' };
      if (cfg.etag && cfg.fallback !== undefined) headers['if-none-match'] = cfg.etag;
      const init: RequestInit = { method: 'GET', headers, signal: ac.signal, ...(isPf ? { priority: 'low' as const } : {}) };
      const slot: { cur: InFlightGet | null; settled: boolean } = { cur: null, settled: false };
      const dropSelf = (): void => { if (slot.cur && inFlight.get(fk) === slot.cur) inFlight.delete(fk); };
      if (!isPf && pfActCb) { fgReads++; emitFg(); }
      const trackedFg = !isPf && Boolean(pfActCb);
      const promise = (async (): Promise<GetResult<unknown>> => {
        try {
          const gCfg = (globalThis as Record<string, unknown>)['__impDirectStoreConfig'];
          const isStatic = typeof document !== 'undefined' && Boolean(document.querySelector?.('meta[name="imp-static-shell"][content="1"]'));
          if (gCfg || isStatic) {
            const ds = await import('./diff_direct_store.js');
            const dsCfg = await ds.resolveDiffDirectStore(client, ac.signal);
            if (dsCfg) {
              const data = await ds.getDiffViaDirectStore(client, dsCfg, u, ac.signal);
              if (ac.signal.aborted) throw abortErr();
              if (!sharedPf && !isPf && !disposed && myEpoch === epoch) pf.setAuthState('authenticated');
              return { data, etag: null, notModified: false, hadForeground: (slot.cur?.foreground ?? 0) > 0 };
            }
          }
          const r = await (cfg.prefetchFetch ? cfg.prefetchFetch(u, init) : client.fetch(u, init));
          if (r.status === 401 && (!ac.signal.aborted || isPf)) {
            dropSelf();
            if (!disposed && myEpoch === epoch) wipe('auth', true, true);
            throw await readHttpError(r, `GET ${u}`);
          }
          if (ac.signal.aborted) throw abortErr();
          if (!sharedPf && !isPf && !disposed && myEpoch === epoch && (r.ok || r.status === 304)) {
            pf.setAuthState('authenticated');
          }
          const etag = r.headers?.get?.('etag') || null;
          if (r.status === 304 && cfg.fallback !== undefined) {
            return { data: cfg.fallback, etag: etag ?? cfg.etag ?? null, notModified: true, hadForeground: (slot.cur?.foreground ?? 0) > 0 };
          }
          if (!r.ok) throw await readHttpError(r, `GET ${u}`);
          const data: unknown = await r.json();
          if (ac.signal.aborted) throw abortErr();
          return { data, etag, notModified: false, hadForeground: (slot.cur?.foreground ?? 0) > 0 };
        } catch (e) {
          if (!ac.signal.aborted && isAuthError(e) && !disposed && myEpoch === epoch) {
            dropSelf();
            wipe('auth', true, true);
          }
          throw e;
        } finally {
          slot.settled = true;
          dropSelf();
          if (trackedFg) { fgReads = Math.max(0, fgReads - 1); emitFg(); }
        }
      })();
      entry = { ac, promise, waiters: 0, foreground: 0 };
      slot.cur = entry;
      if (!slot.settled) inFlight.set(fk, entry);
    }
    const active = entry;
    active.waiters++;
    if (!isPf) active.foreground++;
    return new Promise<GetResult<T>>((resolve, reject) => {
      let done = false;
      const cleanup = (): void => {
        sig.removeEventListener('abort', onCallerAbort);
        active.ac.signal.removeEventListener('abort', onSharedAbort);
      };
      const onCallerAbort = (): void => {
        if (done) return;
        done = true;
        cleanup();
        active.waiters--;
        if (active.waiters <= 0) {
          if (inFlight.get(fk) === active) inFlight.delete(fk);
          active.ac.abort();
        }
        reject(abortErr());
      };
      const onSharedAbort = (): void => {
        if (done) return;
        done = true;
        cleanup();
        active.waiters = Math.max(0, active.waiters - 1);
        reject(abortErr());
      };
      sig.addEventListener('abort', onCallerAbort, { once: true });
      active.ac.signal.addEventListener('abort', onSharedAbort, { once: true });
      active.promise.then(
        (res) => { if (!done) { done = true; cleanup(); active.waiters--; resolve(res as GetResult<T>); } },
        (err) => { if (!done) { done = true; cleanup(); active.waiters--; reject(err); } },
      );
    });
  };

  const getJson = <T>(path: string, params: QueryParams, sig: AbortSignal): Promise<T> => {
    syncScope();
    return singleFlightGet<T>(url(path, params), sig).then((r) => r.data);
  };

  const post = async <T>(path: string, body: unknown, signal: AbortSignal, opId?: string): Promise<T> => {
    syncScope();
    const myEpoch = epoch;
    const gCfg = (globalThis as Record<string, unknown>)['__impDirectStoreConfig'];
    const isStatic = typeof document !== 'undefined' && Boolean(document.querySelector?.('meta[name="imp-static-shell"][content="1"]'));
    if (gCfg || isStatic) {
      const ds = await import('./diff_direct_store.js');
      const dsCfg = await ds.resolveDiffDirectStore(client, signal);
      if (dsCfg) {
        try {
          const res = await ds.postDiffViaDirectStore(client, dsCfg, path, body, scope.storeId, signal, opId);
          for (const k of [...inFlight.keys()]) {
            if (k.includes('\0/api/diff/review') || (path === '/api/diff/snapshot' && k.includes('\0/api/diff/snapshot'))) inFlight.delete(k);
          }
          return res as T;
        } catch (e: unknown) {
          if (isAuthError(e) && !disposed && myEpoch === epoch) wipe('auth', true, true);
          throw e;
        }
      }
    }
    return client.json<T>(url(path), {
      method: 'POST',
      headers: { 'content-type': 'application/json', ...(opId ? { 'Idempotency-Key': opId } : {}) },
      body: JSON.stringify(body),
      signal,
    }).then((res) => {
      for (const k of [...inFlight.keys()]) {
        if (k.includes('\0/api/diff/review') || (path === '/api/diff/snapshot' && k.includes('\0/api/diff/snapshot'))) inFlight.delete(k);
      }
      return res;
    }, (e: unknown) => {
      if (isAuthError(e) && !disposed && myEpoch === epoch) wipe('auth', true, true);
      throw e;
    });
  };

  const getSnapshot = async (ref: string, rev: string, base: string, sc: string | undefined, sig: AbortSignal, pfFetch?: PrefetchFetch): Promise<ChangeSnapshot> => {
    const cached = peekSnapshot(ref, rev, base, sc);
    const myEpoch = epoch, seq = curSeq();
    const res = await singleFlightGet<ChangeSnapshot>(snapUrl(ref, rev, base, sc), sig, {
      ...(cached ? { etag: cached.etag, fallback: cached.data } : {}),
      ...(pfFetch ? { prefetchFetch: pfFetch } : {}),
    });
    if (!disposed && myEpoch === epoch && isSnap(res.data)) {
      const entry: CacheEntry<ChangeSnapshot> = {
        data: res.data, etag: res.etag, fetchedAtMs: now(), bytes: 0,
        ...(pfFetch && !res.hadForeground ? { prefetched: true, seq } : {}),
      };
      putLru(l1Snaps, snapKey(ref, rev, base, sc), entry, maxSnaps);
      if (res.data.change_ref && res.data.change_ref !== ref) {
        putLru(l1Snaps, snapKey(res.data.change_ref, rev, base, sc), entry, maxSnaps);
      }
      if (!res.notModified || !persisted.meta) persistBundle('meta');
    }
    return res.data;
  };

  const getTour = async (ref: string, sh: string, baseSh: string | null | undefined, sig: AbortSignal, pfFetch?: PrefetchFetch): Promise<ChangeTour> => {
    const cached = peekTour(ref, sh, baseSh);
    const myEpoch = epoch, seq = curSeq();
    const res = await singleFlightGet<ChangeTour>(tourUrl(ref, sh, baseSh), sig, {
      ...(cached ? { etag: cached.etag, fallback: cached.data } : {}),
      ...(pfFetch ? { prefetchFetch: pfFetch } : {}),
    });
    if (!disposed && myEpoch === epoch && sh && isTour(res.data) && res.data.snapshot_hash === sh) {
      putLru(l1Tours, tourKey(ref, sh, baseSh), {
        data: res.data, etag: res.etag, fetchedAtMs: now(), bytes: 0,
        ...(pfFetch && !res.hadForeground ? { prefetched: true, seq } : {}),
      }, maxTours);
      if (!res.notModified || !persisted.meta) persistBundle('meta');
    }
    return res.data;
  };

  const getFile = async (ref: string, sh: string, path: string, ws: boolean, cursor: string | undefined, sig: AbortSignal, pfFetch?: PrefetchFetch): Promise<FileDiff> => {
    syncScope();
    const fk = fileKey(ref, sh, path, ws);
    const cached = !cursor && sh ? (reconcileBundle('files'), l1Files.get(fk)) : undefined;
    const valid = cached && cached.data.snapshot_hash === sh ? cached : undefined;
    const myEpoch = epoch;
    const res = await singleFlightGet<FileDiff>(fileUrl(ref, sh, path, ws, cursor), sig, {
      ...(valid ? { etag: valid.etag, fallback: valid.data } : {}),
      ...(pfFetch ? { prefetchFetch: pfFetch } : {}),
    });
    const fd = res.notModified ? res.data : normalizeFileDiffSpans(res.data);
    if (!disposed && myEpoch === epoch && !cursor && sh && isFileDiff(fd) && fd.snapshot_hash === sh) {
      const bytes = res.notModified && valid ? valid.bytes : approxBytes(fd);
      putFileL1(fk, { data: fd, etag: res.etag, fetchedAtMs: now(), bytes });
      if (bytes <= MAX_PERSIST_FILE_BYTES && (!res.notModified || !persisted.files)) persistBundle('files');
    }
    return fd;
  };

  const targetUrl = (t: DiffPrefetchTarget): string =>
    t.kind === 'snapshot' ? snapUrl(t.changeRef, t.rev ?? '', t.base ?? '', t.scope)
    : t.kind === 'tour' ? tourUrl(t.changeRef, t.snapHash, t.baseSnapHash)
    : fileUrl(t.changeRef, t.snapHash, t.path, Boolean(t.ignoreWs));

  const isTargetWarm = (t: DiffPrefetchTarget): boolean =>
    t.kind === 'snapshot' ? peekSnapshot(t.changeRef, t.rev ?? '', t.base ?? '', t.scope) !== null
    : t.kind === 'tour' ? peekTour(t.changeRef, t.snapHash, t.baseSnapHash) !== null
    : peekFile(t.changeRef, t.snapHash, t.path, Boolean(t.ignoreWs), false) !== null;

  const canPf = (): boolean => !disposed && !opts.signal?.aborted && !opts.hostSignal?.aborted && (opts.canPrefetch ? opts.canPrefetch() : true);
  const tourTargetFor = (snap: ChangeSnapshot, fbRef: string): DiffPrefetchTarget => ({
    kind: 'tour', changeRef: snap.change_ref || fbRef, snapHash: snap.rev.snapshot_hash,
    baseSnapHash: snap.interdiff?.from_snapshot_hash ?? null,
  });

  const resolveColdTargets = (targets: readonly DiffPrefetchTarget[], promote = false): Array<{ key: string; target: DiffPrefetchTarget }> => {
    const out: Array<{ key: string; target: DiffPrefetchTarget }> = [];
    const seen = new Set<string>();
    const add = (t: DiffPrefetchTarget): void => {
      const key = targetUrl(t);
      if (!isAllowedDiffPrefetchUrl(key) || seen.has(key)) return;
      if (inFlight.has(flightKey(key)) && !(promote && pfKeys.has(key))) return;
      if (isTargetWarm(t)) {
        if (t.kind === 'snapshot' && t.withTour) {
          const hit = peekSnapshot(t.changeRef, t.rev ?? '', t.base ?? '', t.scope);
          if (hit && t.withTour(hit.data)) add(tourTargetFor(hit.data, t.changeRef));
        }
        return;
      }
      seen.add(key);
      out.push({ key, target: t });
    };
    for (const t of targets) add(t);
    return out;
  };

  const runTarget = (t: DiffPrefetchTarget, ctx: PrefetchContext, channel: DiffDwellChannel | 'promote', myEpoch: number): Promise<unknown> | undefined => {
    if (!canPf() || myEpoch !== epoch || ctx.signal.aborted || !isAllowedDiffPrefetchUrl(ctx.key)) return undefined;
    if (isTargetWarm(t)) return undefined;
    const req: Promise<unknown> = t.kind === 'snapshot'
      ? getSnapshot(t.changeRef, t.rev ?? '', t.base ?? '', t.scope, ctx.signal, ctx.fetch).then((snap) => {
          if (!ctx.signal.aborted && myEpoch === epoch && t.withTour?.(snap)) {
            scheduleLookahead([tourTargetFor(snap, t.changeRef)], channel);
          }
        })
      : t.kind === 'tour'
        ? getTour(t.changeRef, t.snapHash, t.baseSnapHash, ctx.signal, ctx.fetch)
        : getFile(t.changeRef, t.snapHash, t.path, Boolean(t.ignoreWs), undefined, ctx.signal, ctx.fetch);
    return req.finally(() => { if (pfKeys.get(ctx.key) === channel) pfKeys.delete(ctx.key); });
  };

  const scheduleLookahead = (targets: readonly DiffPrefetchTarget[], channel: DiffDwellChannel | 'promote'): void => {
    if (!targets.length || !canPf()) return;
    const myEpoch = epoch;
    for (const { key, target } of resolveColdTargets(targets)) {
      if (pf.lookahead(key, (ctx) => (pfCanceling && !pfKeys.has(key) ? undefined : runTarget(target, ctx, channel, myEpoch)), { domain: 'diff' })) {
        pfKeys.set(key, channel);
      }
    }
  };

  const scheduleIntent = (targets: readonly DiffPrefetchTarget[], channel: 'hover' | 'focus' | 'promote'): void => {
    syncScope();
    if (!targets.length || !canPf()) return;
    const promote = channel === 'promote';
    const items = resolveColdTargets(targets, promote);
    if (!items.length) return;
    const [first, ...rest] = items;
    const myEpoch = epoch;
    const source = promote ? 'pointerdown' : channel === 'focus' ? 'keyboard' : 'hover';
    const ok = pf.intent(first!.key, (ctx) => {
      const p = runTarget(first!.target, ctx, channel, myEpoch);
      if (rest.length && canPf() && myEpoch === epoch && !ctx.signal.aborted) {
        scheduleLookahead(rest.map((x) => x.target), channel);
      }
      return p;
    }, { source, ...(dwellMs !== undefined && !promote ? { dwellMs } : {}), domain: 'diff' });
    if (ok) pfKeys.set(first!.key, channel);
  };

  const dwellPrefetch = (channel: DiffDwellChannel, getTargets: () => readonly DiffPrefetchTarget[]): void => {
    cancelDwell(channel);
    syncScope();
    if (!canPf()) return;
    if (channel === 'next') {
      const cold = coldInFlight.files;
      if (!cold) { scheduleLookahead(getTargets(), 'next'); return; }
      // Let an in-flight cold IDB file bundle resolve and the active slice start its foreground GET first.
      const g = ++nextGen, ep = epoch;
      void cold.then(() => Promise.resolve()).then(() => {
        if (!disposed && g === nextGen && ep === epoch && canPf()) scheduleLookahead(getTargets(), 'next');
      });
      return;
    }
    scheduleIntent(getTargets(), channel);
  };

  const fetchBlob = async (ref: string, signal: AbortSignal): Promise<string> => {
    const gCfg = (globalThis as Record<string, unknown>)['__impDirectStoreConfig'];
    const isStatic = typeof document !== 'undefined' && Boolean(document.querySelector?.('meta[name="imp-static-shell"][content="1"]'));
    if (gCfg || isStatic) {
      const ds = await import('./diff_direct_store.js');
      const dsCfg = await ds.resolveDiffDirectStore(client, signal);
      if (dsCfg) {
        const u = await ds.fetchDiffBlobDirect(client, dsCfg, ref, scope.storeId, signal);
        objectUrls.add(u);
        return u;
      }
    }
    const u = await client.fetchBlobObjectUrl(stripBlobPrefix(ref), signal);
    objectUrls.add(u);
    return u;
  };
  const fetchBlobSide = async (
    changeRef: string, snapHash: string, path: string, side: DiffSide, directRef: string | null | undefined, signal: AbortSignal,
  ): Promise<{ url?: string; meta?: BlobRef }> => {
    if (directRef) return { url: await fetchBlob(directRef, signal) };
    const meta = await getJson<BlobRef>('/api/diff/file', { change_ref: changeRef, snapshot_hash: snapHash, path, kind: 'blob', side }, signal);
    if (!isSafeRaster(path, meta.mime_type, meta.safe_inline_image)) return { meta };
    if (!meta.blob_ref && meta.data_base64) {
      const { base64Bytes } = await import('./diff_direct_store.js');
      const u = URL.createObjectURL(new Blob([base64Bytes(meta.data_base64) as BlobPart], { type: meta.mime_type }));
      objectUrls.add(u);
      return { url: u, meta };
    }
    if (!meta.blob_ref) return { meta };
    return { url: await fetchBlob(meta.blob_ref, signal), meta };
  };

  const unsubPurge = onCrossTabPurge((target) => {
    if (!disposed && matchesPurge(target, scope)) wipe('purge', false, true);
  });
  let cacheBc: BroadcastChannel | null = null;
  try {
    if (typeof BroadcastChannel === 'function') {
      cacheBc = new BroadcastChannel(CACHE_PURGE_CHANNEL);
      unref(cacheBc);
      cacheBc.onmessage = (ev: MessageEvent) => {
        if (disposed) return;
        const d: unknown = ev.data;
        if (!isRec(d) || typeof d['dbName'] !== 'string' || typeof d['instanceId'] !== 'string') return;
        if (scope.dbName ? d['dbName'] === scope.dbName : d['instanceId'] === scope.instanceId) wipe('purge', false, true);
      };
    }
  } catch { cacheBc = null; }

  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    unsubPurge();
    if (cacheBc) { try { cacheBc.close(); } catch { /* noop */ } cacheBc = null; }
    opts.signal?.removeEventListener('abort', dispose);
    opts.hostSignal?.removeEventListener('abort', dispose);
    wipe('dispose', false, false);
    if (!sharedPf) pf.dispose();
  };
  if (opts.signal?.aborted || opts.hostSignal?.aborted) dispose();
  else {
    opts.signal?.addEventListener('abort', dispose, { once: true });
    opts.hostSignal?.addEventListener('abort', dispose, { once: true });
  }

  return {
    baseUrl: client.baseUrl,
    getScope: (): DiffCacheScope => scope,
    syncScope,
    wipe: (reason: DiffPurgeReason = 'purge', notifyOcAuth = false): void => wipe(reason, notifyOcAuth, true),
    dispose,
    revokeUrls,
    cacheStats: () => {
      const ps = pf.stats();
      return {
        snapshots: l1Snaps.size, tours: l1Tours.size, files: l1Files.size, fileBytes,
        reviews: l1Reviews.size, inFlight: inFlight.size, prefetchActive: ps.inFlight, prefetchQueued: ps.queued,
      };
    },
    hasColdFiles: (): boolean => {
      const oc = getOc();
      return !disposed && !coldChecked.files && Boolean(oc && ocMatches(oc, scope));
    },
    isFileInFlight: (ref: string, sh: string, path: string, ws: boolean): boolean =>
      inFlight.has(flightKey(fileUrl(ref, sh, path, ws))),
    peekSnapshot,
    peekTour,
    peekFile,
    peekReview,
    readSnapshot: async (ref: string, rev: string, base: string, sc?: string): Promise<ChangeSnapshot | null> => {
      await loadColdBundle('meta');
      return peekSnapshot(ref, rev, base, sc)?.data ?? null;
    },
    readTour: async (ref: string, sh: string, baseSh?: string | null): Promise<ChangeTour | null> => {
      await loadColdBundle('meta');
      return peekTour(ref, sh, baseSh)?.data ?? null;
    },
    readReview: async (ref: string, sh?: string): Promise<DiffReviewResp | null> => {
      await loadColdBundle('meta');
      return peekReview(ref, sh);
    },
    putReview: (ref: string, sh: string | undefined, r: DiffReviewResp): void => {
      if (disposed || !sh) return;
      syncScope();
      putLru(l1Reviews, revKey(ref, sh), { data: r, etag: null, fetchedAtMs: now(), bytes: 0 }, maxSnaps);
      persistBundle('meta');
    },
    readFile: async (ref: string, sh: string, path: string, ws: boolean): Promise<FileDiff | null> => {
      await loadColdBundle('files');
      return peekFile(ref, sh, path, ws);
    },
    dwellPrefetch,
    promotePrefetch: (targets: readonly DiffPrefetchTarget[]): void => scheduleIntent(targets, 'promote'),
    cancelDwell,
    cancelPrefetches,
    listChanges: (sc: string, limit: number, remote: boolean, signal: AbortSignal) =>
      getJson<DiffListResp>('/api/diff/changes', { scope: sc, limit, ...(remote ? { remote: true } : {}) }, signal),
    getSnapshot: (ref: string, rev: string, base: string, sc: string | undefined, signal: AbortSignal) =>
      getSnapshot(ref, rev, base, sc, signal),
    captureSnapshot: (changeRef: string, label: string, signal: AbortSignal) =>
      post<unknown>('/api/diff/snapshot', { change_ref: changeRef, label }, signal),
    getFile: (ref: string, sh: string, path: string, ignoreWs: boolean, cursor: string | undefined, signal: AbortSignal) =>
      getFile(ref, sh, path, ignoreWs, cursor, signal),
    getContext: (changeRef: string, snapHash: string, path: string, side: DiffSide, start: number, end: number, signal: AbortSignal) =>
      getJson<ContextLines>('/api/diff/file', { change_ref: changeRef, snapshot_hash: snapHash, path, kind: 'context', side, start, end }, signal),
    async getBlame(changeRef: string, snapHash: string, path: string, start: number, end: number, signal: AbortSignal): Promise<readonly DiffViewBlameSpan[]> {
      const raw = await getJson<DiffViewBlameSpan[] | { spans?: DiffViewBlameSpan[] }>(
        '/api/diff/file', { change_ref: changeRef, snapshot_hash: snapHash, path, kind: 'blame', side: 'new', start, end }, signal,
      );
      return Array.isArray(raw) ? raw : (raw.spans ?? []);
    },
    getTour: (ref: string, sh: string, baseSh: string | null | undefined, signal: AbortSignal) =>
      getTour(ref, sh, baseSh, signal),
    async getReview(changeRef: string, snapHash: string | undefined, signal: AbortSignal): Promise<DiffReviewResp> {
      syncScope();
      const myEpoch = epoch;
      const r = await getJson<DiffReviewResp>('/api/diff/review', { change_ref: changeRef, snapshot_hash: snapHash }, signal);
      if (!disposed && myEpoch === epoch && snapHash) {
        putLru(l1Reviews, revKey(changeRef, snapHash), { data: r, etag: null, fetchedAtMs: now(), bytes: 0 }, maxSnaps);
        persistBundle('meta');
      }
      return r;
    },
    syncReview: (changeRef: string, signal: AbortSignal) =>
      post<unknown>('/api/diff/sync', { change_ref: changeRef }, signal),
    saveProgress: (body: Record<string, unknown>, signal: AbortSignal, opId?: string) =>
      post<DiffProgressView>('/api/diff/progress', body, signal, opId).then((p) => {
        for (const [k, e] of l1Reviews) if (e.data.change_key === p.change_key) l1Reviews.set(k, { ...e, data: { ...e.data, progress: p }, fetchedAtMs: now() });
        persistBundle('meta');
        return p;
      }),
    submitReview: (o: {
      changeRef: string; opId: string; drafts: readonly DiffDraft[];
      selected: readonly { comment_id: string; expected_version?: number; user_intent?: string }[];
      grouping: SubmitGrouping; mode: SubmitMode; reviewedTaskId?: string;
    }, signal: AbortSignal) =>
      post<DiffSubmitReviewResp>('/api/diff/reviews', {
        change_ref: o.changeRef,
        client_op_id: o.opId,
        drafts: o.drafts.map((d) => ({
          anchor: d.anchor, body: d.body.trim(), kind: d.kind, publish_state: d.publish_state,
          spawn_task: d.kind === 'action', ...(d.user_intent ? { user_intent: d.user_intent } : {}),
        })),
        selected_comments: o.selected,
        grouping: o.grouping,
        mode: o.mode,
        ...(o.reviewedTaskId ? { reviewed_task_id: o.reviewedTaskId } : {}),
      }, signal, o.opId),
    replyComment: (cid: string, body: string, publishState: ComposerPublishState, opId: string, signal: AbortSignal) =>
      post<unknown>(`/api/diff/comments/${encodeURIComponent(cid)}/reply`, { comment_id: cid, body, publish_state: publishState }, signal, opId),
    resolveComment: (cid: string, resolved: boolean, expectedVersion: number, opId: string, signal: AbortSignal) =>
      post<unknown>(`/api/diff/comments/${encodeURIComponent(cid)}/resolve`, { comment_id: cid, resolved, expected_version: expectedVersion }, signal, opId),
    fetchBlob,
    async fetchBlobPair(changeRef: string, snapHash: string, path: string, f: FileDiffMeta | undefined, fd: FileDiff | undefined, signal: AbortSignal): Promise<DiffBlobPair> {
      const bin = fd?.binary;
      const [o, n] = await Promise.all([
        f?.status !== 'added' ? fetchBlobSide(changeRef, snapHash, path, 'old', bin?.old_blob_ref, signal).catch(() => ({})) : Promise.resolve({}),
        f?.status !== 'deleted' ? fetchBlobSide(changeRef, snapHash, path, 'new', bin?.new_blob_ref, signal).catch(() => ({})) : Promise.resolve({}),
      ]);
      const oldR = o as { url?: string; meta?: BlobRef }, newR = n as { url?: string; meta?: BlobRef };
      return {
        ...(oldR.url ? { oldUrl: oldR.url } : {}), ...(newR.url ? { newUrl: newR.url } : {}),
        ...(oldR.meta ? { oldMeta: oldR.meta } : {}), ...(newR.meta ? { newMeta: newR.meta } : {}),
      };
    },
    async fetchTasks(ids: readonly string[], tasks: Map<string, DiffTaskInfo>, signal: AbortSignal): Promise<boolean> {
      const uniq = [...new Set(ids)].slice(0, 32);
      if (!uniq.length) return false;
      const gCfg = (globalThis as Record<string, unknown>)['__impDirectStoreConfig'];
      const isStatic = typeof document !== 'undefined' && Boolean(document.querySelector?.('meta[name="imp-static-shell"][content="1"]'));
      if (gCfg || isStatic) {
        const ds = await import('./diff_direct_store.js');
        const dsCfg = await ds.resolveDiffDirectStore(client, signal);
        if (dsCfg) {
          let changed = false;
          try {
            const map = await ds.fetchDiffTasksDirect(client, dsCfg, uniq, scope.storeId, signal);
            for (const [id, info] of map) {
              const next: DiffTaskInfo = { id, status: info.status, ...(info.title ? { title: info.title } : {}), ...(info.assignee ? { assignee: info.assignee } : {}) };
              const prev = tasks.get(id);
              if (!prev || prev.status !== next.status || prev.assignee !== next.assignee || prev.title !== next.title) {
                tasks.set(id, next);
                changed = true;
              }
            }
          } catch { /* task may be unavailable */ }
          return changed;
        }
      }
      let changed = false;
      await Promise.all(uniq.map(async (id) => {
        try {
          const res = await getJson<{
            task?: { id: string; status?: string; title?: string; owner?: string; assignee?: string; worker?: string };
            edges?: { assigned_to?: readonly string[]; working_on?: readonly string[] };
          }>(`/api/tasks/${encodeURIComponent(id)}`, {}, signal);
          const t = res.task;
          if (!t) return;
          const rawAssignee = res.edges?.working_on?.[0] || res.edges?.assigned_to?.[0] || t.assignee || t.worker || t.owner;
          const assignee = rawAssignee && !rawAssignee.startsWith('human:') && !rawAssignee.startsWith('role:') ? rawAssignee : undefined;
          const next: DiffTaskInfo = { id, status: t.status || 'todo', ...(t.title ? { title: t.title } : {}), ...(assignee ? { assignee } : {}) };
          const prev = tasks.get(id);
          if (!prev || prev.status !== next.status || prev.assignee !== next.assignee || prev.title !== next.title) {
            tasks.set(id, next);
            changed = true;
          }
        } catch { /* task may be unavailable */ }
      }));
      return changed;
    },
  };
}

export interface DiffReviewOpsDeps {
  readonly api: ReturnType<typeof createDiffApi>;
  readonly toasts: WorkingToastScope;
  readonly busy: Set<string>;
  readonly isOffline: () => boolean;
  readonly gen: () => number;
  readonly isLive: (gen: number) => boolean;
  readonly sig: () => AbortSignal;
  readonly sync: () => void;
  readonly flush: () => void;
  readonly schedule: () => void;
  readonly say: (msg: string) => void;
  readonly setNotice: (msg: string) => void;
  readonly reload: (gen: number, sig: AbortSignal) => Promise<void>;
  readonly getProgress: () => DiffProgressView | null;
  readonly getReviewed: () => ReadonlySet<string>;
  readonly beginReviewed: (hashes: readonly string[], reviewed: boolean) => {
    replace(next: readonly string[], reviewed: boolean): void;
    commit(up: DiffProgressView): void;
    rollback(): void;
  };
  readonly enqueueProgress: (fn: () => Promise<void>) => Promise<void>;
}

/** Shared optimistic mutation runner for Diff review progress, comments, sync, and submit. */
export function createDiffReviewOps(d: DiffReviewOpsDeps) {
  const guardOnline = (): boolean => {
    if (!d.isOffline()) return true;
    d.toasts.emit({ title: 'Unavailable offline', description: 'Reconnect to update this review.', tone: 'warn', durationMs: 3000 });
    return false;
  };
  const fail = async (e: unknown, g: number, wt: ImpToast | null, label: string, rollback?: () => void): Promise<string | null> => {
    rollback?.();
    const st = errStatus(e);
    if (!d.isLive(g) || isAbort(e) || st === 401) { d.toasts.dismiss(wt); return null; }
    const msg = errMsg(e);
    d.setNotice(`${label}: ${msg}`);
    d.toasts.settle(wt, {
      title: st === 409 ? 'Review changed \u2014 refreshing' : label,
      description: msg, tone: st === 409 ? 'warn' : 'danger', durationMs: 5000,
    });
    if (st === 409) await d.reload(g, d.sig());
    return msg;
  };
  const toggleReviewed = async (
    snap: ChangeSnapshot | null, ref: string, hashes: readonly string[], label: string,
    resolve?: () => Promise<readonly string[]>,
  ): Promise<void> => {
    if (!snap || !hashes.length) return;
    if (!guardOnline()) { d.flush(); return; }
    const g = d.gen(), want = computeReviewedState(hashes, d.getReviewed()) !== 'all';
    const ov = d.beginReviewed(hashes, want);
    const word = want ? 'reviewed' : 'unreviewed';
    const done = `Marked ${label} ${word}`;
    d.sync(); d.say(done); d.flush();
    const wt = d.toasts.open(`Marking ${label} ${word}\u2026`);
    const undo = (): void => { ov.rollback(); if (d.isLive(g)) { d.sync(); d.flush(); } };
    let target = hashes;
    if (resolve) {
      try {
        target = await resolve();
        if (!d.isLive(g) || !target.length) { undo(); d.toasts.dismiss(wt); return; }
        ov.replace(target, want); d.sync(); d.schedule();
      } catch (e) { await fail(e, g, wt, 'Could not save progress', undo); return; }
    }
    await d.enqueueProgress(async () => {
      if (!d.isLive(g)) { undo(); d.toasts.dismiss(wt); return; }
      try {
        const pr = d.getProgress();
        const up = await d.api.saveProgress({
          change_ref: ref, last_seen_rev: snap.rev.rev_id, last_seen_snapshot_hash: snap.rev.snapshot_hash,
          add_reviewed_hashes: want ? [...target] : [], remove_reviewed_hashes: want ? [] : [...target],
          ...(pr ? { expected_version: pr.version } : {}),
        }, d.sig());
        if (!d.isLive(g)) { undo(); d.toasts.dismiss(wt); return; }
        ov.commit(up); d.sync();
        d.toasts.settle(wt, { title: done, tone: 'neutral', durationMs: 2000 });
        d.schedule();
      } catch (e) { await fail(e, g, wt, 'Could not save progress', undo); }
    });
  };
  const comment = (
    cid: string,
    o: { pending: string; done: string; tone?: 'ok' | 'neutral'; err: string; commit: (r: unknown) => void; rollback: () => void },
    fn: () => Promise<unknown>,
  ): void => {
    const g = d.gen();
    d.busy.add(cid); d.sync(); d.flush();
    const wt = d.toasts.open(o.pending);
    void (async () => {
      try {
        const res = await fn();
        if (!d.isLive(g)) { o.rollback(); d.toasts.dismiss(wt); return; }
        o.commit(res); d.busy.delete(cid); d.sync();
        d.toasts.settle(wt, { title: o.done, tone: o.tone ?? 'ok', durationMs: 2500 });
        d.schedule();
        await d.reload(g, d.sig());
      } catch (e) {
        if (d.gen() === g) d.busy.delete(cid);
        await fail(e, g, wt, o.err, () => { o.rollback(); if (d.isLive(g)) d.sync(); });
        if (d.isLive(g)) d.flush();
      }
    })();
  };
  const syncReview = (ref: string, onDone: () => void): void => {
    const g = d.gen();
    d.flush();
    const wt = d.toasts.open('Syncing review\u2026');
    void d.api.syncReview(ref, d.sig()).then(async () => {
      if (!d.isLive(g)) { d.toasts.dismiss(wt); return; }
      await d.reload(g, d.sig());
      if (!d.isLive(g)) { d.toasts.dismiss(wt); return; }
      d.toasts.settle(wt, { title: 'Review synced', tone: 'neutral', durationMs: 2000 });
    }).catch((e) => fail(e, g, wt, 'Sync failed')).finally(onDone);
  };
  return { guardOnline, fail, toggleReviewed, comment, syncReview };
}

