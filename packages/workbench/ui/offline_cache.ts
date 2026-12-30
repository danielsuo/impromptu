// Workbench-owned offline cache orchestration over @imp/core/idb.js (specs/offline.md 3, 4.2, 6.3).
// Lives in packages/workbench/ui/ so @imp/core stays strictly within its gzip budgets.

import { createImpClient, type ImpClient } from '@imp/core/host/client';
import type { ConnectionState, WireDomainRevDelta } from '@imp/core/host/store';
import { createPlatformAdapter } from '@imp/core/host/platform';
import type {
  BootSnapshot,
  CachedBlobRecord,
  CachedPageMeta,
  CachedPageRecord,
  CachedPageTier,
  CheckpointInput,
  EdgeRecord,
  IdbStorage,
  IdbStorageStats,
  JsonObject,
  JsonValue,
  NodeRecord,
  OutboxEntry,
  PersistedCacheDump,
  PurgeTarget,
  SaveOutboxOptions,
  TableRowRecord,
} from '@imp/core/idb';
import {
  IDB_PREFIX,
  MAX_BOOT_SNAPSHOT_BYTES,
  MAX_IDB_THUMB_BLOBS_BYTES,
  MAX_P2_CHECKPOINT_SLICE_MS,
  type ParsedDomainRevEtag,
  formatIdbName,
  onCrossTabPurge,
  parseDomainRevEtag,
  purgeInstance,
  putEdge,
  utf8ByteLength,
} from '@imp/core/idb';
import { MAX_L1_CACHE_BYTES, type StateStorage } from '@imp/core/state';
import { SW_MAX_CACHE_BYTES, purgeServiceWorkerCaches } from '@imp/core/host/sw';
import type { WorkbenchPageOfflineHint } from './pages';
import type { V1ReadCacheRuntime } from './direct_store';

export const INSTANCE_ID_RE = /^[A-Za-z0-9._-]{1,64}$/;
export const BLOB_ID_RE = /^[0-9a-f]{64}$/;
export type BlobThumbWidth = 320 | 640;
export const BLOB_THUMB_WIDTHS: readonly BlobThumbWidth[] = Object.freeze([320, 640]);
const BLOB_THUMB_KEY_RE = /^thumb:(320|640):([0-9a-f]{64})$/;
const blobThumbKey = (blobId: string, tier: BlobThumbWidth): string => `thumb:${tier}:${blobId}`;
const isBlobStorageKey = (key: string): boolean => BLOB_ID_RE.test(key) || BLOB_THUMB_KEY_RE.test(key);
const parseBlobStorageKey = (key: string): { readonly blobId: string; readonly thumbWidth?: BlobThumbWidth } => {
  const m = BLOB_THUMB_KEY_RE.exec(key);
  if (!m) return { blobId: key };
  return { blobId: m[2]!, thumbWidth: m[1] === '320' ? 320 : 640 };
};
/** Clamps a positive requested thumbnail width to the server's canonical `{320, 640}` tiers. */
export function normalizeBlobThumbWidth(raw: number | undefined): BlobThumbWidth | undefined {
  if (raw === undefined) return undefined;
  if (typeof raw !== 'number' || !Number.isFinite(raw) || raw < 1) {
    throw new Error('Invalid thumbnail width');
  }
  return Math.floor(raw) <= 320 ? 320 : 640;
}
export const SAFE_INLINE_IMAGE_MIMES = new Set([
  'image/png',
  'image/jpeg',
  'image/webp',
  'image/gif',
]);

export type { CachedPageMeta, CachedPageTier };
export const MAX_CACHED_PAGES = 16_384;
export const MAX_L1_PAGES_BYTES = MAX_L1_CACHE_BYTES;
export const MAX_MOBILE_CACHED_PAGES_BYTES = 128 * 1024 * 1024;
export const MAX_CACHED_PAGES_BYTES = 256 * 1024 * 1024;
export const MAX_PAGE_ENTRY_BYTES = 4 * 1024 * 1024;
export const MAX_PAGES_PER_SCOPE = MAX_CACHED_PAGES;
export const MAX_SNAP_PAGES = 128;
export const MAX_DELETED_TOMBSTONES = 1_024;
// Matches the `meta` store key prefixes read/pruned by clients/web/core/idb.ts (specs/offline.md).
const PAGE_META_PREFIX = 'pm:';
const DELETED_TOMBSTONES_META_KEY = 'dt';
const QUOTA_RESERVE_MIN_BYTES = 64 * 1024 * 1024;
const QUOTA_RESERVE_FRACTION = 0.15;
const ARCHIVE_MIN_HEADROOM_BYTES = 32 * 1024 * 1024;
const QUOTA_ESTIMATE_TTL_MS = 60_000;

export const MAX_CACHED_BLOBS = 256;
export const MAX_CACHED_BLOBS_BYTES = 64 * 1024 * 1024;
export const MAX_MOBILE_CACHED_BLOBS_BYTES = MAX_IDB_THUMB_BLOBS_BYTES;
export const MAX_THUMB_BLOBS_BYTES = MAX_IDB_THUMB_BLOBS_BYTES;
export const MAX_BLOB_ENTRY_BYTES = 8 * 1024 * 1024;
export const MAX_STAGED_BLOBS = 64;
export const MAX_STAGED_BLOBS_BYTES = 32 * 1024 * 1024;
export const BLOB_TOUCH_THROTTLE_MS = 60_000;
export const PAGE_TOUCH_THROTTLE_MS = 60_000;
/** Default minimum interval (ms) between background `boot_snapshot` writes in the same scope. */
export const BOOT_SNAPSHOT_THROTTLE_MS = 5_000;
export const REMOTE_WIPE_TIMEOUT_MS = 80;
const CACHE_PURGE_CHANNEL = `${IDB_PREFIX}:cache-purge`;

export const LEGACY_WB_LOCAL_KEY = 'imp.wb.local.v1';
export const LEGACY_WB_IDB_NAME = 'impromptu-workbench-v1';
const LEGACY_WB_IDB_STORE = 'kv';
const LEGACY_WB_DRAFTS_KEY = 'workbench.drafts';
const LEGACY_WB_OUTBOX_KEY = 'workbench.outbox';
export const FEEDBACK_DRAFT_KEY = 'feedback:active';
export const ACTION_BLOB_UPLOAD = 'blob.upload';
export const ACTION_REPLY_SEND = 'reply.send';
export const ACTION_FEEDBACK_SUBMIT = 'feedback.submit';
export const READ_MARKERS_LOCAL_KEY = 'swarm.read.v1';
export const OFFLINE_CACHE_SYMBOL = Symbol.for('imp.offlineCache.v1');
export const PREFETCH_SYMBOL = Symbol.for('imp.prefetch.v1');
const CLIENT_OP_ID_RE = /^(?!\.\.?$)[\w.:-]{1,128}$/;

const PROTO_KEYS = new Set(['__proto__', 'constructor', 'prototype']);
const ENC = new TextEncoder();
const isObj = (v: unknown): v is Record<string, unknown> =>
  !!v && typeof v === 'object' && !Array.isArray(v);
const isStr = (v: unknown): v is string => typeof v === 'string';
const isFin = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);
const isSeq = (v: unknown): v is number => Number.isSafeInteger(v) && (v as number) >= 0;
const validKey = (k: string): boolean => !!k && !PROTO_KEYS.has(k);
const PAGE_KINDS = new Set(['feed', 'thread', 'tasks', 'snap', 'read_cache', 'boot_snapshot']);
const mkPageMeta = (
  key: string,
  v: Record<string, unknown>,
  et: unknown,
  dr: unknown,
  re: unknown,
): CachedPageMeta => ({
  key,
  scopeKey: v.scopeKey as string,
  kind: v.kind as CachedPageRecord['kind'],
  tier: v.tier === 'archive' ? 'archive' : 'primary',
  bytes: v.bytes as number,
  pinned: v.pinned === 1 ? 1 : 0,
  stale: v.stale === true,
  touchedAt: v.touchedAt as number,
  fetchedAt: v.fetchedAt as number,
  storeUid: isStr(v.storeUid) ? v.storeUid : null,
  schemaVersion: v.schemaVersion as number,
  asOfSeq: isSeq(v.asOfSeq) ? v.asOfSeq : 0,
  ...(isStr(et) && et ? { etag: et } : {}),
  ...(isSeq(dr) ? { domainRev: dr } : {}),
  ...(isStr(re) && re ? { revEpoch: re } : {}),
});
const hasPageFields = (v: unknown, key: string): v is Record<string, unknown> =>
  validKey(key) && isObj(v) && isStr(v.scopeKey) && PAGE_KINDS.has(v.kind as string) &&
  isFin(v.bytes) && typeof v.touchedAt === 'number' && typeof v.fetchedAt === 'number' && typeof v.schemaVersion === 'number';
const toPageMeta = (r: CachedPageRecord): CachedPageMeta => {
  const a = r.kind === 'read_cache' && Array.isArray(r.payload) ? r.payload : null;
  return mkPageMeta(
    r.key,
    r as unknown as Record<string, unknown>,
    r.etag || a?.[2],
    r.domainRev ?? (a && isStr(a[0]) && isObj(a[4]) ? a[4][a[0]] : undefined),
    r.revEpoch || a?.[10],
  );
};
const toPageMetaRow = (m: CachedPageMeta): Record<string, unknown> => ({ ...m, key: PAGE_META_PREFIX + m.key });
const parsePageMetaRow = (v: unknown): CachedPageMeta | null => {
  const key = isObj(v) && isStr(v.key) && v.key.startsWith(PAGE_META_PREFIX) ? v.key.slice(3) : '';
  return hasPageFields(v, key) ? mkPageMeta(key, v, v.etag, v.domainRev, v.revEpoch) : null;
};
const utf8StrLen = utf8ByteLength;
const byteLen = (v: unknown): number => {
  try { const s = JSON.stringify(v); return isStr(s) ? utf8ByteLength(s) : Number.MAX_SAFE_INTEGER; }
  catch { return Number.MAX_SAFE_INTEGER; }
};
interface CachedRankByteLen {
  readonly b: number;
  readonly v: number | undefined;
  readonly u: number | undefined;
  readonly p: unknown;
  readonly t: unknown;
}
const RANK_BYTE_LEN_CACHE = new WeakMap<object, CachedRankByteLen>();
/**
 * Memoizes serialized UTF-8 byte length per immutable store record ref for `rankBootSnapshot`.
 * Since `utf8StrLen(s) >= s.length` and `rankBootSnapshot` caps at `MAX_BOOT_SNAPSHOT_BYTES`,
 * oversized records skip the character-by-character UTF-8 scan and return `MAX_BOOT_SNAPSHOT_BYTES + 1`.
 */
function cachedRankByteLen(
  rec: object,
  v: number | undefined,
  u: number | undefined,
  p: unknown,
  t: unknown,
): number {
  const hit = RANK_BYTE_LEN_CACHE.get(rec);
  if (hit && hit.v === v && hit.u === u && hit.p === p && hit.t === t) return hit.b;
  let b: number;
  try {
    const s = JSON.stringify(rec);
    if (typeof s !== 'string') return Number.MAX_SAFE_INTEGER;
    b = s.length > MAX_BOOT_SNAPSHOT_BYTES ? MAX_BOOT_SNAPSHOT_BYTES + 1 : utf8StrLen(s);
  } catch {
    return Number.MAX_SAFE_INTEGER;
  }
  RANK_BYTE_LEN_CACHE.set(rec, { b, v, u, p, t });
  return b;
}
const isQuotaError = (err: unknown): boolean =>
  (err instanceof Error || isObj(err)) && isStr((err as { name?: unknown }).name)
  && /quota/i.test((err as { name: string }).name);

export interface MobileBlobBudgetNavigatorLike {
  readonly userAgent?: string;
  readonly maxTouchPoints?: number;
  readonly userAgentData?: { readonly mobile?: boolean };
}

export interface MobileBlobBudgetWindowLike {
  readonly top?: unknown;
  readonly matchMedia?: (query: string) => { readonly matches: boolean };
  readonly navigator?: MobileBlobBudgetNavigatorLike;
}

export interface MobileBlobBudgetEnv {
  readonly host?: unknown;
  readonly window?: MobileBlobBudgetWindowLike | null;
  readonly navigator?: MobileBlobBudgetNavigatorLike | null;
}

const MOBILE_UA_RE = /Android|iPhone|iPad|iPod|Mobile|\bwv\b|Capacitor/i;

/** Returns `true` for native mobile `PlatformAdapter` shells and mobile/tablet browser environments. */
export function isMobileBlobEnvironment(env: MobileBlobBudgetEnv = {}): boolean {
  const hasWin = 'window' in env, w = hasWin ? (env.window ?? null) : ((globalThis as { readonly window?: MobileBlobBudgetWindowLike }).window ?? null);
  if (createPlatformAdapter('host' in env ? { host: env.host, window: null, document: null, navigator: null } : { window: isObj(w) ? (w as unknown as Window) : null, document: null, navigator: null }).kind !== 'web') return true;
  const nav = 'navigator' in env ? (env.navigator ?? null) : (w?.navigator ?? (hasWin ? null : ((globalThis as { readonly navigator?: MobileBlobBudgetNavigatorLike }).navigator ?? null))),
    ua = isStr(nav?.userAgent) ? nav.userAgent : '';
  if (nav?.userAgentData?.mobile === true || MOBILE_UA_RE.test(ua) || (typeof nav?.maxTouchPoints === 'number' && nav.maxTouchPoints > 1 && /Macintosh/i.test(ua))) return true;
  try { return w?.matchMedia?.('(pointer: coarse)').matches === true; } catch { return false; }
}

/** Returns the default remote-blob LRU byte cap (`32 MiB` mobile, `64 MiB` desktop). */
export function resolveDefaultMaxBlobsBytes(env?: MobileBlobBudgetEnv): number {
  return isMobileBlobEnvironment(env) ? MAX_MOBILE_CACHED_BLOBS_BYTES : MAX_CACHED_BLOBS_BYTES;
}

/** Returns the default L2 page byte cap (`128 MiB` mobile, `256 MiB` desktop). */
export function resolveDefaultMaxPagesBytes(env?: MobileBlobBudgetEnv): number {
  return isMobileBlobEnvironment(env) ? MAX_MOBILE_CACHED_PAGES_BYTES : MAX_CACHED_PAGES_BYTES;
}

const clampBlobCap = (raw: number | undefined, cap: number): number =>
  typeof raw === 'number' && Number.isFinite(raw) ? Math.min(cap, Math.max(0, Math.trunc(raw))) : cap;

/**
 * Clamps `OfflineCacheOptions` to the mobile / `WKWebView` `<= 32 MiB` thumbnail-only blob ceiling
 * and `<= 128 MiB` page ceiling while preserving `maxBlobEntryBytes` for `stageBlob` uploads.
 */
export function resolveMobileOfflineCacheOptions<T extends OfflineCacheOptions>(
  opts: T,
): T & {
  readonly isMobile: true;
  readonly thumbOnlyBlobs: true;
  readonly maxPagesBytes: number;
  readonly maxBlobsBytes: number;
  readonly maxThumbBlobsBytes: number;
} {
  const maxPagesBytes = clampBlobCap(opts.maxPagesBytes, MAX_MOBILE_CACHED_PAGES_BYTES);
  const maxBlobsBytes = clampBlobCap(opts.maxBlobsBytes, MAX_MOBILE_CACHED_BLOBS_BYTES);
  const maxThumbBlobsBytes = clampBlobCap(opts.maxThumbBlobsBytes, maxBlobsBytes);
  return { ...opts, isMobile: true, thumbOnlyBlobs: true, maxPagesBytes, maxBlobsBytes, maxThumbBlobsBytes };
}

interface MemoryWarningTarget {
  handleMemoryWarning(opts?: RevokeOffscreenBlobUrlsOptions): number;
}

const memoryWarningTargets = new Set<WeakRef<MemoryWarningTarget>>();

/** Revokes off-screen/unpinned `blob:` URLs across live `OfflineCache` handles (deduplicated). */
export function notifyOfflineCacheMemoryWarning(opts?: RevokeOffscreenBlobUrlsOptions): number {
  const seen = new Set<object>();
  let revoked = 0;
  const invoke = (candidate: unknown): void => {
    if (!isObj(candidate) || seen.has(candidate)) return;
    const handler = candidate['handleMemoryWarning'];
    if (typeof handler !== 'function') return;
    seen.add(candidate);
    try {
      const n = (handler as (o?: RevokeOffscreenBlobUrlsOptions) => unknown).call(candidate, opts);
      if (typeof n === 'number' && Number.isFinite(n) && n > 0) revoked += n;
    } catch {
      /* isolate cache failure */
    }
  };
  invoke((globalThis as Record<symbol, unknown>)[OFFLINE_CACHE_SYMBOL]);
  for (const ref of [...memoryWarningTargets]) {
    const target = ref.deref();
    if (!target) {
      memoryWarningTargets.delete(ref);
      continue;
    }
    invoke(target);
  }
  return revoked;
}

export interface OfflineCachePartition {
  readonly instanceId: string;
  readonly principalHash: string;
  readonly storeId: string;
  readonly dbName: string;
}

export interface OfflineCacheScope {
  readonly instanceId?: string;
  readonly principalHash?: string;
  readonly storeId?: string;
}

export function parseOfflineCachePartition(dbName: string, expected?: OfflineCacheScope): OfflineCachePartition {
  const parts = dbName.startsWith(`${IDB_PREFIX}:`) ? dbName.slice(IDB_PREFIX.length + 1).split(':') : [];
  if (parts.length !== 3 || parts.some((p) => !p)) throw new Error(`Invalid partitioned IDB: ${dbName}`);
  let instanceId = '', principalHash = '', storeId = '';
  try { [instanceId, principalHash, storeId] = parts.map(decodeURIComponent) as [string, string, string]; }
  catch { throw new Error(`Invalid partitioned IDB: ${dbName}`); }
  if (!INSTANCE_ID_RE.test(instanceId) || !principalHash.trim() || !storeId.trim() || formatIdbName(principalHash, storeId, instanceId) !== dbName) {
    throw new Error(`Invalid partitioned IDB: ${dbName}`);
  }
  if ((expected?.instanceId !== undefined && expected.instanceId.trim() !== instanceId) || (expected?.principalHash !== undefined && expected.principalHash.trim() !== principalHash) || (expected?.storeId !== undefined && expected.storeId.trim() !== storeId)) {
    throw new Error('OfflineCache partition mismatch');
  }
  return Object.freeze({ instanceId, principalHash, storeId, dbName });
}

type CachePurgeMsg = { readonly dbName: string; readonly instanceId: string };
const cachePurgeListeners = new Set<(msg: CachePurgeMsg) => void>();
let cachePurgeBc: BroadcastChannel | null = null;
const openBc = (n: string): BroadcastChannel | null => {
  try { if (typeof BroadcastChannel !== 'function') return null; const bc = new BroadcastChannel(n); (bc as { unref?(): void }).unref?.(); return bc; } catch { return null; }
};
const firePurge = (m: CachePurgeMsg) => [...cachePurgeListeners].forEach((cb) => { try { cb(m); } catch {} });
function subscribeCachePurge(fn: (msg: CachePurgeMsg) => void): () => void {
  if (!cachePurgeBc && (cachePurgeBc = openBc(CACHE_PURGE_CHANNEL))) {
    cachePurgeBc.onmessage = ({ data: d }: MessageEvent) => { isObj(d) && isStr(d.dbName) && isStr(d.instanceId) && firePurge({ dbName: d.dbName, instanceId: d.instanceId }); };
  }
  cachePurgeListeners.add(fn);
  return () => { cachePurgeListeners.delete(fn); if (!cachePurgeListeners.size && cachePurgeBc) { try { cachePurgeBc.close(); } catch {} cachePurgeBc = null; } };
}
function emitCachePurge(msg: CachePurgeMsg): void {
  firePurge(msg); const bc = cachePurgeBc ?? openBc(CACHE_PURGE_CHANNEL);
  if (bc) { try { bc.postMessage(msg); } catch {} if (bc !== cachePurgeBc) try { bc.close(); } catch {} }
}
const matchesPurgeTarget = (t: PurgeTarget, p: OfflineCachePartition) => t === null || t === p.dbName || (isObj(t) && t.instanceId === p.instanceId);
const raceTimeout = (task: Promise<void>, ms: number) => new Promise<void>((res) => {
  const t = setTimeout(res, ms); (t as { unref?(): void }).unref?.(); task.then(() => { clearTimeout(t); res(); }, () => { clearTimeout(t); res(); });
});

// Compact pure-TS SHA-256 (FIPS 180-4) fallback for non-secure HTTP origins lacking crypto.subtle.
const SHA_K = new Uint32Array(64), SHA_H = new Uint32Array(8), rotr = (x: number, n: number) => (x >>> n) | (x << (32 - n));
for (let p = 2, n = 0, d: number; n < 64; p++) {
  for (d = 2; d * d <= p && p % d; d++);
  if (d * d > p) { if (n < 8) SHA_H[n] = ((p ** 0.5 % 1) * 4294967296) >>> 0; SHA_K[n++] = ((Math.cbrt(p) % 1) * 4294967296) >>> 0; }
}
export function sha256HexSync(input: Uint8Array | string): string {
  const data = isStr(input) ? ENC.encode(input) : input, bits = data.length * 8, pad = ((data.length + 72) >> 6) << 6,
    buf = new Uint8Array(pad), dv = new DataView(buf.buffer), h = new Uint32Array(SHA_H), w = new Uint32Array(64);
  buf.set(data); buf[data.length] = 128; dv.setUint32(pad - 8, Math.floor(bits / 4294967296)); dv.setUint32(pad - 4, bits >>> 0);
  for (let o = 0, i: number; o < pad; o += 64) {
    for (i = 0; i < 64; i++) { const x = w[i - 15]!, y = w[i - 2]!; w[i] = i < 16 ? dv.getUint32(o + i * 4) : (w[i - 16]! + (rotr(x, 7) ^ rotr(x, 18) ^ (x >>> 3)) + w[i - 7]! + (rotr(y, 17) ^ rotr(y, 19) ^ (y >>> 10))) >>> 0; }
    let [a, b, c, d, e, f, g, z] = h as unknown as [number, number, number, number, number, number, number, number];
    for (i = 0; i < 64; i++) {
      const t1 = (z + (rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25)) + ((e & f) ^ (~e & g)) + SHA_K[i]! + w[i]!) >>> 0;
      z = g; g = f; f = e; e = (d + t1) >>> 0; d = c; c = b; b = a; a = (t1 + (((rotr(b, 2) ^ rotr(b, 13) ^ rotr(b, 22)) + ((b & d) ^ (c & (b ^ d)))) >>> 0)) >>> 0;
    }
    [a, b, c, d, e, f, g, z].forEach((v, j) => { h[j] = (h[j]! + v) >>> 0; });
  }
  return [...h].map((v) => v.toString(16).padStart(8, '0')).join('');
}
export async function sha256Hex(input: Uint8Array | ArrayBuffer | Blob | string): Promise<string> {
  const b = isStr(input) ? ENC.encode(input) : input instanceof Uint8Array ? input : new Uint8Array(input instanceof ArrayBuffer ? input : await input.arrayBuffer());
  try { if (globalThis.crypto?.subtle?.digest) return [...new Uint8Array(await globalThis.crypto.subtle.digest('SHA-256', b as BufferSource))].map((x) => x.toString(16).padStart(2, '0')).join(''); } catch {}
  return sha256HexSync(b);
}
export function parseRetryAfterMs(raw: string | null | undefined, nowMs = Date.now()): number | undefined {
  const s = (raw ?? '').trim(), ms = !s ? NaN : /^\d+(?:\.\d+)?$/.test(s) ? +s * 1e3 : Date.parse(s) - nowMs;
  return Number.isFinite(ms) ? Math.max(250, Math.min(3e5, Math.round(ms))) : undefined;
}
export function dataUrlToBlob(dataUrl: string): Blob {
  const m = /^data:([^;,]+)?;base64,([\s\S]*)$/i.exec(dataUrl.trim());
  if (!m) throw new Error('Invalid data URL');
  return new Blob([Uint8Array.from(atob((m[2] ?? '').replace(/\s+/g, '')), (c) => c.charCodeAt(0))], { type: (m[1] ?? '').trim().toLowerCase() || 'application/octet-stream' });
}
export async function blobToBase64DataUrl(blob: Blob, mimeOverride?: string): Promise<string> {
  const b = new Uint8Array(await blob.arrayBuffer()); let s = '';
  for (let i = 0; i < b.length; i += 0x8000) s += String.fromCharCode(...b.subarray(i, i + 0x8000));
  return `data:${(mimeOverride || blob.type || '').split(';')[0]!.trim().toLowerCase() || 'application/octet-stream'};base64,${btoa(s)}`;
}
export const normalizeInstanceId = (raw?: string | null): string => INSTANCE_ID_RE.test((raw ?? '').trim()) ? raw!.trim() : 'default';
export const draftsChannelName = (iid?: string, ph?: string, sid = 'default'): string =>
  `imp-wb-v2:${encodeURIComponent(normalizeInstanceId(iid))}:${encodeURIComponent((ph ?? '').trim() || 'anon')}:${encodeURIComponent(sid.trim() || 'default')}:drafts`;
export const computePrincipalHash = (userName?: string | null, authRequired = false, verifiedPrincipal?: string | null): string => {
  const vp = (verifiedPrincipal ?? '').trim().replace(/^@+/, '');
  if (vp) {
    const canonical = /^(?:human|agent|role|node):/i.test(vp) ? vp : `human:${vp}`;
    return sha256HexSync(canonical).slice(0, 32);
  }
  const c = (userName ?? '').trim().replace(/^human:/, '');
  return sha256HexSync(c ? `human:${c}` : authRequired ? 'human:owner' : 'anon').slice(0, 32);
};
export const wbStorageKey = (iid: string, suffix: string): string => `imp.wb.v2:${normalizeInstanceId(iid)}:${suffix}`;

export interface BootSessionPointer {
  readonly principalHash: string; readonly userName: string; readonly storeId: string;
  readonly schemaVersion: number; readonly uiVersion: string; readonly authRequired: boolean; readonly bootUrl: string;
}
export function readBootSession(storage: Storage | null | undefined, iid: string): BootSessionPointer | null {
  try {
    const o: unknown = storage ? JSON.parse(storage.getItem(wbStorageKey(iid, 'session')) ?? '') : null;
    if (!isObj(o) || !isStr(o.principalHash) || !/^[0-9a-f]{32}$/.test(o.principalHash)) return null;
    return { principalHash: o.principalHash, userName: isStr(o.userName) ? o.userName : '', storeId: isStr(o.storeId) && o.storeId || 'default', schemaVersion: typeof o.schemaVersion === 'number' && Number.isSafeInteger(o.schemaVersion) && o.schemaVersion > 0 ? o.schemaVersion : 1, uiVersion: isStr(o.uiVersion) ? o.uiVersion : '', authRequired: o.authRequired === true, bootUrl: isStr(o.bootUrl) ? o.bootUrl : '' };
  } catch { return null; }
}
export function writeBootSession(storage: Storage | null | undefined, iid: string, s: BootSessionPointer): void {
  try { storage?.setItem(wbStorageKey(iid, 'session'), JSON.stringify(s)); } catch {}
}
export function isFirstInstanceDb(storage: Storage | null | undefined, iid: string, dbName: string): boolean {
  if (!storage) return true;
  try {
    const raw = storage.getItem(wbStorageKey(iid, 'dbs')), p: unknown = raw ? JSON.parse(raw) : null, a = Array.isArray(p) ? p.filter(isStr) : [];
    return !a.length || (a.length === 1 && a[0] === dbName);
  } catch { return false; }
}
export function registerInstanceDb(storage: Storage | null | undefined, iid: string, dbName: string): void {
  if (!storage || !dbName) return;
  try {
    const k = wbStorageKey(iid, 'dbs'), raw = storage.getItem(k), p: unknown = raw ? JSON.parse(raw) : [], a = Array.isArray(p) ? p.filter(isStr) : [];
    if (!a.includes(dbName)) storage.setItem(k, JSON.stringify([...a, dbName].slice(-32)));
  } catch {}
}

export interface PageCursor { readonly beforeTs: number; readonly beforeId: string; }
const fmtPage = (pfx: string, limit: number, c?: PageCursor | null) =>
  `${pfx}:l${Math.max(1, Math.min(100, Number.isFinite(limit) ? Math.trunc(limit) : 75))}:c${c?.beforeId ? `${c.beforeTs}:${encodeURIComponent(c.beforeId)}` : 'head'}`;
export const feedChannelScopeKey = (ch: string) => `feed:ch:${encodeURIComponent(ch)}`;
export const feedChannelPageKey = (ch: string, l: number, c?: PageCursor | null) => fmtPage(feedChannelScopeKey(ch), l, c);
export const feedThreadScopeKey = (id: string) => `feed:th:${encodeURIComponent(id)}`;
export const feedThreadPageKey = (id: string, l: number, c?: PageCursor | null) => fmtPage(feedThreadScopeKey(id), l, c);
export const THREAD_BRANCHES_KEY = 'thread:branches';
export const tasksListPageKey = (fk: string, l: number, c?: PageCursor | null) => fmtPage(`tasks:list:${encodeURIComponent(fk)}`, l, c);
export const tasksDetailKey = (id: string) => `tasks:detail:${encodeURIComponent(id)}`;
export const snapPageKey = (n: string) => `snap:${n}`;

export function redactSettingsForCache<T>(snapshot: T): T {
  if (!isObj(snapshot)) return snapshot;
  const clone = structuredClone(snapshot) as Record<string, unknown>,
    keys = ['value', 'effectiveValue', 'effective_value', 'userValue', 'user_value', 'rawValue', 'raw_value', 'defaultValue', 'default_value'],
    scrub = (arr: unknown) => Array.isArray(arr) && arr.forEach((f) => {
      if (isObj(f) && (f.control === 'secret' || (isObj(f.control) && f.control.kind === 'secret') || f.secret === true || f.kind === 'secret')) {
        keys.forEach((p) => { if (f[p] != null && f[p] !== '') f[p] = '[REDACTED]'; });
      }
    });
  Array.isArray(clone.sections) && clone.sections.forEach((s) => isObj(s) && (scrub(s.fields), Array.isArray(s.groups) && s.groups.forEach((g) => isObj(g) && scrub(g.fields))));
  scrub(clone.fields);
  return clone as T;
}

export interface RankBootSnapshotOptions extends Partial<WorkbenchPageOfflineHint> {
  readonly activeChannel?: string | null; readonly activeThreadId?: string | null; readonly maxBytes?: number;
}
const cleanCh = (r?: string | null) => (r ?? '').trim().toLowerCase().replace(/^(?:channel:|[>#])/, '').trim(),
  normalizeBootChannel = (r?: string | null) => cleanCh(r) || 'main',
  isNodeInChannel = (n: NodeRecord, ch: string): boolean => {
    let any = false;
    for (const t of n.tags) if (t.toLowerCase().startsWith('channel:')) { const c = t.slice(8).trim().toLowerCase(); if (c && (any = true, c === ch)) return true; }
    const bc = isStr(n.body.channel) ? cleanCh(n.body.channel) : '';
    return bc ? bc === ch : ch === 'main' && !any;
  },
  isNodeInThread = (n: NodeRecord, th: string) => !!th && (n.id === th || n.body.thread_id === th || n.body.reply_to === th),
  tierIdx = (ts: readonly (readonly string[])[] | undefined, hit: (t: readonly string[]) => boolean) => {
    if (!ts?.length) return 0;
    const i = ts.findIndex(hit); return i < 0 ? ts.length : i;
  },
  pct = (r: number | undefined, fb: number, mx: number) => typeof r === 'number' && Number.isFinite(r) ? Math.max(0, Math.min(mx, Math.floor(r))) : fb;

export function rankBootSnapshot(viewId: string, cp: CheckpointInput, opts?: RankBootSnapshotOptions): BootSnapshot {
  const v = viewId.trim() || 'settings', nt = opts?.nodeTagTiers, rt = opts?.rowTableTiers,
    hasCh = isStr(opts?.activeChannel) && !!opts.activeChannel.trim(), ch = normalizeBootChannel(opts?.activeChannel), th = (opts?.activeThreadId ?? '').trim(),
    cap = Math.max(512, Math.min(MAX_BOOT_SNAPSHOT_BYTES, opts?.maxBytes !== undefined && Number.isFinite(opts.maxBytes) ? Math.trunc(opts.maxBytes) : MAX_BOOT_SNAPSHOT_BYTES)),
    live: NodeRecord[] = [], tm = new Map<NodeRecord, number>(), act = new Set<string>();
  for (const n of cp.nodes) if (!n.deleted) {
    live.push(n);
    const b = tierIdx(nt, (t) => t.some((x) => n.tags.includes(x))), inT = isNodeInThread(n, th), inC = hasCh && isNodeInChannel(n, ch),
      def = hasCh && (n.tags.includes('channel') || n.tags.includes('plugin_channel')) && (n.id.toLowerCase() === `channel:${ch}` || (isStr(n.body.name) && normalizeBootChannel(n.body.name) === ch));
    tm.set(n, hasCh || th ? b * 4 + (def ? 0 : inT ? 1 : inC ? 2 : 3) : b);
    if (inT || inC) act.add(n.id);
  }
  live.sort((a, b) => (tm.get(a)! - tm.get(b)!) || (b.updated_at - a.updated_at));
  const rTier = (r: TableRowRecord) => { const b = tierIdx(rt, (t) => t.includes(r.table)), m = r.fields.message_id ?? r.fields.node_id; return act.size ? b * 2 + +( !(isStr(m) && m && act.has(m)) ) : b; },
    sRows = rt?.length || act.size ? [...cp.rows].sort((a, b) => rTier(a) - rTier(b)) : [...cp.rows],
    bud = Math.max(0, cap - 8 - byteLen([1, v, cp.meta, true, [], [], []])),
    rp = pct(opts?.rowBudgetPct, 25, 90), ep0 = pct(opts?.edgeBudgetPct, 15, 50), ep = rp + ep0 <= 95 ? ep0 : Math.max(0, 95 - rp),
    rRes = Math.floor(bud * rp / 100), eRes = Math.floor(bud * ep / 100),
    pack = <T>(src: T[], lim: number, sz: (x: T) => number, on?: (x: T) => void): [T[], number] => {
      const out: T[] = []; let u = 0;
      for (const x of src) { const c = sz(x) + +(out.length > 0); if (u + c <= lim) { out.push(x); u += c; on?.(x); } }
      return [out, lim - u];
    },
    [rows, rRem] = pack(sRows, rRes, (r) => cachedRankByteLen(r, r.version, undefined, r.fields, r.pk)),
    kept = new Set<string>(), aKept = new Set<string>(),
    [nodes, nRem] = pack(live, Math.max(0, bud - rRes - eRes) + Math.max(0, rRem), (n) => cachedRankByteLen(n, n.version, n.updated_at, n.body, n.tags), (n) => { kept.add(n.id); if (act.has(n.id)) aKept.add(n.id); }),
    er = (e: EdgeRecord) => { const d = e.dst.startsWith('node:') ? e.dst.slice(5) : e.dst; return aKept.has(e.src) || aKept.has(d) ? 0 : kept.has(e.src) || kept.has(d) ? 1 : 2; },
    sEdges = [...cp.edges].sort((a, b) => er(a) - er(b) || b.created_at - a.created_at),
    [edges] = pack(sEdges, eRes + Math.max(0, nRem), (e) => cachedRankByteLen(e, e.created_at, undefined, e.dst, e.kind));
  return { viewId: v, meta: cp.meta, nodes, rows, edges, truncated: nodes.length < live.length || rows.length < sRows.length || edges.length < sEdges.length };
}

export type OfflineCacheStats = IdbStorageStats;

export interface BlobUrlRectLike {
  readonly top: number;
  readonly right: number;
  readonly bottom: number;
  readonly left: number;
  readonly width: number;
  readonly height: number;
}

export interface BlobUrlElementLike {
  readonly tagName?: string;
  readonly isConnected?: boolean;
  readonly hidden?: boolean;
  readonly paused?: boolean;
  readonly ended?: boolean;
  readonly currentSrc?: string;
  src?: string;
  readonly parentElement?: BlobUrlElementLike | null;
  getAttribute?(name: string): string | null;
  setAttribute?(name: string, value: string): void;
  removeAttribute?(name: string): void;
  getBoundingClientRect?(): BlobUrlRectLike;
  checkVisibility?(): boolean;
}

export interface BlobUrlObserverEntryLike {
  readonly target: BlobUrlElementLike;
  readonly isIntersecting: boolean;
}

export interface BlobUrlObserverLike {
  observe(target: BlobUrlElementLike): void;
  unobserve(target: BlobUrlElementLike): void;
  disconnect(): void;
}

export type BlobUrlObserverCtor = new (
  callback: (entries: readonly BlobUrlObserverEntryLike[]) => void,
) => BlobUrlObserverLike;

export interface BlobUrlDocumentLike {
  readonly documentElement?: { readonly clientWidth?: number; readonly clientHeight?: number } | null;
  readonly defaultView?: {
    readonly innerWidth?: number;
    readonly innerHeight?: number;
    readonly IntersectionObserver?: unknown;
  } | null;
  querySelectorAll(selector: string): Iterable<BlobUrlElementLike>;
}

export interface CachedBlobMeta {
  readonly id: string;
  readonly size: number;
  readonly pinned: 0 | 1;
  readonly state: 'cached' | 'staged';
  readonly createdAt: number;
  readonly touchedAt: number;
}

export interface AcquireBlobUrlOptions {
  readonly signal?: AbortSignal;
  readonly filename?: string;
  /** Optional canonical raster thumbnail width (clamped to `320 | 640`); kept separate from full-res blobs. */
  readonly thumbWidth?: number;
  /** Optional store-partition assertion; mismatches fail closed without reading or fetching. */
  readonly storeId?: string;
  /** When true, serves only from local cache (falling back from missing thumb to cached full-res) with 0 network. */
  readonly cacheOnly?: boolean;
  /** Optional fetch priority hint for network misses (e.g. `'low'` for idle prefetch). */
  readonly priority?: 'auto' | 'high' | 'low';
  /** Explicit visibility flag for this lease (defaults to DOM/viewport inspection when omitted). */
  readonly visible?: boolean;
  /** Keeps this lease's `blob:` URL exempt from memory-warning revocation while active. */
  readonly pinned?: boolean;
  /** Optional element displaying this `blob:` URL for viewport checks & scroll-back restore. */
  readonly element?: BlobUrlElementLike | null;
  /** Alias for `element` used by inline media callers passing the target `<img>`. */
  readonly target?: BlobUrlElementLike | null;
  /** Invoked once if this lease's `blob:` URL is revoked before `release()`. */
  readonly onRevoke?: () => void;
}

export interface RevokeOffscreenBlobUrlsOptions {
  readonly visibleBlobIds?: ReadonlySet<string>;
  readonly visibleUrls?: ReadonlySet<string>;
  readonly isVisible?: (blobId: string, url: string) => boolean;
  readonly document?: BlobUrlDocumentLike | null;
  readonly viewport?: { readonly width: number; readonly height: number };
}

export interface BlobUrlLease {
  readonly url: string;
  readonly mime: string;
  readonly safeInline: boolean;
  readonly size: number;
  readonly filename: string;
  readonly revoked: boolean;
  setVisible(visible: boolean): void;
  release(): void;
}

export interface PutPageInput {
  readonly key: string;
  readonly scopeKey: string;
  readonly kind: CachedPageRecord['kind'];
  readonly payload: JsonValue;
  readonly tier?: CachedPageTier;
  readonly promoteL1?: boolean;
  readonly storeUid?: string | null;
  readonly schemaVersion?: number;
  readonly asOfSeq?: number;
  readonly pinned?: 0 | 1;
  readonly stale?: boolean;
  readonly etag?: string;
  readonly domainRev?: number;
  readonly revEpoch?: string;
  /** Versioned `snap:mvp_plugins:<ver>` keys held exempt from eviction until `prunePluginManifests`. */
  readonly preserveKeys?: readonly string[];
}

export interface PutPagesOptions {
  readonly tier?: CachedPageTier;
  readonly promoteL1?: boolean;
  readonly batchSize?: number;
}

export interface StripDeletedNodeHints {
  readonly threadId?: string | null;
  readonly channel?: string | null;
  readonly kind?: string;
  readonly seq?: number;
}

export interface StorageEstimateLike {
  readonly quota?: number;
  readonly usage?: number;
}

export interface StageBlobOptions {
  readonly pinRef: string;
  readonly mime?: string;
  readonly filename?: string;
  readonly maxBytes?: number;
}

export interface PeekPageOptions extends OfflineCacheScope {
  readonly storeUid?: string | null;
  readonly schemaVersion?: number;
  readonly allowStale?: boolean;
  readonly maxAgeMs?: number;
}

export interface StoreFenceInput {
  readonly storeUid?: string | null;
  readonly schemaVersion?: number;
  /** Internal: when true, caller already reset `meta`/`records`/`boot_snapshot` and only needs `pages`/`blobs` wiped. */
  readonly pagesAndBlobsOnly?: boolean;
  /**
   * One-shot cold-first-boot schema discovery: re-stamps unpinned pages written by this
   * instance while `activeSchemaVersion` was unbound, while still wiping any prior-boot
   * schema-mismatched pages and preserving `outbox`, `drafts`, `local`, and `staged` blobs.
   */
  readonly adoptUnboundPages?: boolean;
}

export interface OfflineCache {
  readonly partition: OfflineCachePartition;
  readonly l1Bytes: number;
  readonly maxL1PagesBytes: number;
  readonly maxPagesBytes: number;
  readonly effectiveMaxPagesBytes: number;
  readonly quotaPressured: boolean;
  readonly maxBlobsBytes: number;
  readonly maxThumbBlobsBytes: number;
  readonly storageDegraded: boolean;
  archiveHeadroomOk(): boolean;
  refreshStorageQuota(): Promise<number>;
  peekPage<T = JsonValue>(
    key: string,
    opts?: PeekPageOptions,
  ): (CachedPageRecord & { readonly payload: T }) | null;
  prewarmL1?(opts?: { readonly maxEntries?: number; readonly maxBytes?: number; readonly signal?: AbortSignal }): Promise<number>;
  peekReadCache?<T = JsonValue>(url: string): ReadCachePeekResult<T> | null;
  getReadCache?<T = JsonValue>(url: string): Promise<ReadCachePeekResult<T> | null>;
  isUrlFresh?(url: string): boolean;
  getPage<T = JsonValue>(key: string): Promise<(CachedPageRecord & { readonly payload: T }) | null>;
  putPage(input: PutPageInput): Promise<boolean>;
  putPages(inputs: readonly PutPageInput[], opts?: PutPagesOptions): Promise<number>;
  deletePage(key: string): Promise<void>;
  prunePluginManifests(keepVersions: readonly string[]): Promise<number>;
  markPagesStale(): Promise<number>;
  stripDeletedNode(nodeId: string, hints?: StripDeletedNodeHints): Promise<number>;
  peekBlobMeta(blobId: string): CachedBlobMeta | null;
  hasBlob(blobId: string): Promise<boolean>;
  getBlobMeta(blobId: string): Promise<CachedBlobMeta | null>;
  getBlob(blobId: string): Promise<CachedBlobRecord | null>;
  putBlob(
    blobId: string,
    data: Blob,
    meta?: { readonly mime?: string; readonly filename?: string; readonly state?: 'cached' | 'staged'; readonly pinned?: 0 | 1; readonly pinRefs?: readonly string[] },
  ): Promise<boolean>;
  stageBlob(data: Blob, opts: StageBlobOptions): Promise<CachedBlobRecord>;
  addBlobPin(blobId: string, pinRef: string): Promise<boolean>;
  releaseBlobPin(blobId: string, pinRef: string): Promise<void>;
  reconcileOutboxBlobPins(entries: readonly OutboxEntry[], opts?: SaveOutboxOptions): void;
  getDraft<T = JsonValue>(key: string): Promise<T | null>;
  putDraft(key: string, value: JsonValue): Promise<void>;
  deleteDraft(key: string): Promise<void>;
  listDrafts(): Promise<Readonly<Record<string, JsonValue>>>;
  replaceDrafts(entries: Readonly<Record<string, JsonValue>>, opts?: { readonly preserveKeys?: readonly string[] }): Promise<void>;
  acquireBlobUrl(
    blobId: string,
    opts?: AcquireBlobUrlOptions,
  ): Promise<BlobUrlLease>;
  revokeOffscreenBlobUrls(opts?: RevokeOffscreenBlobUrlsOptions): number;
  handleMemoryWarning(opts?: RevokeOffscreenBlobUrlsOptions): number;
  revokeAllBlobUrls(): void;
  clearMemory(): void;
  clearRemoteCache(opts?: { readonly includePinnedPages?: boolean; readonly includeBlobs?: boolean }): Promise<void>;
  handleAuthRequired(): Promise<void>;
  syncStoreFence(fence: StoreFenceInput): Promise<boolean>;
  clearDraftsAndStagedBlobs(opts?: { readonly keepBlobIds?: ReadonlySet<string> }): Promise<void>;
  stats(): Promise<OfflineCacheStats>;
  dispose(): void;
}

export interface OfflineCacheOptions extends OfflineCacheScope {
  readonly idb: IdbStorage;
  readonly client?: Pick<ImpClient, 'fetch'>;
  readonly isOnline?: () => boolean;
  readonly onDurableWrite?: () => void;
  readonly onDegraded?: (reason: string) => void;
  readonly signal?: AbortSignal;
  readonly storeUid?: string | null;
  readonly schemaVersion?: number;
  readonly now?: () => number;
  readonly maxPages?: number;
  readonly maxPagesBytes?: number;
  readonly maxL1Pages?: number;
  readonly maxL1PagesBytes?: number;
  readonly maxPageEntryBytes?: number;
  readonly maxPagesPerScope?: number;
  readonly maxSnapPages?: number;
  readonly isMobile?: boolean;
  readonly maxBlobs?: number;
  readonly maxBlobsBytes?: number;
  readonly maxThumbBlobsBytes?: number;
  readonly thumbOnlyBlobs?: boolean;
  readonly maxBlobEntryBytes?: number;
  readonly maxStagedBlobs?: number;
  readonly maxStagedBlobsBytes?: number;
  readonly document?: BlobUrlDocumentLike | null;
  readonly isBlobUrlVisible?: (blobId: string, url: string) => boolean;
  readonly onRemoteClear?: (info: { readonly includePinnedPages: boolean; readonly includeBlobs: boolean }) => void;
  readonly onMemoryWarning?: () => void;
  readonly estimateStorage?: () => Promise<StorageEstimateLike | null | undefined>;
  readonly createObjectUrl?: (blob: Blob) => string;
  readonly revokeObjectUrl?: (url: string) => void;
}

const reqP = <T>(r: IDBRequest<T>): Promise<T> =>
  new Promise((ok, no) => {
    r.onsuccess = () => ok(r.result);
    r.onerror = () => no(r.error);
  });
const txP = (t: IDBTransaction): Promise<void> =>
  new Promise((ok, no) => {
    t.oncomplete = () => ok();
    t.onerror = t.onabort = () => no(t.error ?? new Error('IDB transaction aborted'));
  });

const normalizeMime = (raw: string | null | undefined): string =>
  (raw ?? '').split(';')[0]!.trim().toLowerCase();

export const UNAVAILABLE_OFFLINE = 'Unavailable offline';

export function makeOfflineOneWayError(message = UNAVAILABLE_OFFLINE): Error & { code: 'E_OFFLINE_ONE_WAY' } {
  return Object.assign(new Error(message), { code: 'E_OFFLINE_ONE_WAY' as const });
}

export function makeOfflineUncachedError(message = 'Unavailable offline'): Error & { code: string } {
  return Object.assign(new Error(message), { code: 'E_OFFLINE_UNCACHED' });
}

interface PageIndexEntry {
  readonly key: string;
  readonly scopeKey: string;
  readonly kind: CachedPageRecord['kind'];
  tier: CachedPageTier;
  storeUid: string | null;
  schemaVersion: number;
  asOfSeq: number;
  readonly fetchedAt: number;
  touchedAt: number;
  bytes: number;
  readonly pinned: 0 | 1;
  stale: boolean;
  etag?: string;
  domainRev?: number;
  revEpoch?: string;
}

interface PageEvictLimits {
  readonly maxPages: number;
  readonly maxBytes: number;
  readonly maxPerScope: number;
  readonly maxSnaps: number;
  readonly preserveKeys?: ReadonlySet<string>;
}

const isVersionedManifestKey = (key: string): boolean => key.startsWith('snap:mvp_plugins:');
const isStaleMarkTarget = (kind: CachedPageRecord['kind'], key: string): boolean =>
  kind === 'snap' || key.endsWith(':chead') || key === THREAD_BRANCHES_KEY || key.startsWith('tasks:detail:');
const isNodeBearingKind = (kind: CachedPageRecord['kind']): boolean =>
  kind === 'feed' || kind === 'thread' || kind === 'tasks' || kind === 'read_cache';

const safeDecode = (s: string): string => { try { return decodeURIComponent(s); } catch { return s; } };
function classifyPageTarget(key: string, scopeKey: string, kind: CachedPageRecord['kind']): { threadId?: string; channel?: string; isTask?: boolean } {
  if (kind === 'tasks') return { isTask: true };
  if (scopeKey.startsWith('feed:th:')) return { threadId: safeDecode(scopeKey.slice(8)).replace(/^node:/, '') };
  if (scopeKey.startsWith('feed:ch:')) return { channel: cleanCh(safeDecode(scopeKey.slice(8))) || 'main' };
  if (key.startsWith('thread:lineage:')) return { threadId: safeDecode(key.slice(15)).replace(/^node:/, '') };
  if (key.startsWith('rc:v1:/api/')) {
    const rest = key.slice(11);
    if (rest.startsWith('tasks')) return { isTask: true };
    if (rest.startsWith('feed')) {
      const qi = rest.indexOf('?'), sp = qi >= 0 ? new URLSearchParams(rest.slice(qi + 1)) : null;
      const tr = (sp?.get('thread_root_id') ?? '').trim().replace(/^node:/, '');
      if (tr) return { threadId: tr };
      return { channel: cleanCh(sp?.get('channel')) || 'main' };
    }
  }
  return {};
}

function reinsertTail<K, V>(map: Map<K, V>, key: K, value: V): void {
  map.delete(key);
  map.set(key, value);
}

/**
 * O(1) in-memory tier-aware LRU metadata index for a single `(instanceId, principalHash, storeId)`
 * `pages` partition. Maintains exact entry/byte totals and `archive -> primary -> snap` eviction
 * queues plus targeted thread/channel/task indexes so reads, writes, eviction, and deletes never
 * scan `pages` payloads.
 */
interface RcL2Bridge {
  peek<T = JsonValue>(url: string): ReadCachePeekResult<T> | null;
  getReadCache<T = JsonValue>(url: string): Promise<ReadCachePeekResult<T> | null>;
  hydrateRecord(storeId: string, rec: CachedPageRecord): void;
  stripDeletedNode?(nodeId: string): void;
}
const rcBridgeByL2 = new WeakMap<OfflineCache, RcL2Bridge>();

const createPageLru = () => {
  const entries = new Map<string, PageIndexEntry>(), scopes = new Map<string, Map<string, PageIndexEntry>>(),
    archives = new Map<string, PageIndexEntry>(), primaries = new Map<string, PageIndexEntry>(), snaps = new Map<string, PageIndexEntry>(),
    manifests = new Map<string, PageIndexEntry>(), staleTargets = new Set<string>(), nodeBearing = new Set<string>(),
    byThread = new Map<string, Set<string>>(), byChannel = new Map<string, Set<string>>(), taskPages = new Set<string>();
  let totalCount = 0, totalBytes = 0, pinnedCount = 0, pSnaps = 0;
  const bucketOf = (e: PageIndexEntry) => e.kind === 'snap' ? snaps : e.tier === 'archive' ? archives : primaries;
  const addSet = (m: Map<string, Set<string>>, g: string, k: string) => { let s = m.get(g); if (!s) m.set(g, s = new Set()); s.add(k); };
  const delSet = (m: Map<string, Set<string>>, g: string, k: string) => { const s = m.get(g); if (s) { s.delete(k); if (!s.size) m.delete(g); } };
  const remove = (k: string): PageIndexEntry | undefined => {
    const e = entries.get(k); if (!e) return;
    entries.delete(k); totalCount--; totalBytes -= e.bytes;
    if (e.pinned) { pinnedCount--; if (e.kind === 'snap') pSnaps--; }
    else { const sc = scopes.get(e.scopeKey); sc && (sc.delete(k), sc.size || scopes.delete(e.scopeKey)); bucketOf(e).delete(k); }
    manifests.delete(k); staleTargets.delete(k); nodeBearing.delete(k);
    const tg = classifyPageTarget(e.key, e.scopeKey, e.kind);
    if (tg.threadId) delSet(byThread, tg.threadId, k);
    if (tg.channel) delSet(byChannel, tg.channel, k);
    if (tg.isTask) taskPages.delete(k);
    return e;
  };
  const evSc = (sk: string, lim: PageEvictLimits, out: string[]) => {
    const sc = scopes.get(sk), cap = sk === 'snap' ? lim.maxSnaps : lim.maxPerScope;
    if (!sc || sc.size <= cap) return;
    while (sc.size > cap) {
      let victim: string | undefined;
      for (const [k, v] of sc) if (v.tier === 'archive') { victim = k; break; }
      victim ??= sc.keys().next().value;
      if (victim === undefined) break;
      remove(victim); out.push(victim);
    }
  };
  return {
    entries, staleTargets, nodeBearing, byThread, byChannel, taskPages,
    get totalCount() { return totalCount; }, get totalBytes() { return totalBytes; }, get pinnedCount() { return pinnedCount; },
    has: (k: string) => entries.has(k), get: (k: string) => entries.get(k), unpinnedCount: () => archives.size + primaries.size + snaps.size, remove,
    upsertMeta(m: CachedPageMeta): PageIndexEntry {
      remove(m.key);
      const e: PageIndexEntry = { ...m };
      entries.set(e.key, e); totalCount++; totalBytes += e.bytes;
      if (e.pinned) { pinnedCount++; if (e.kind === 'snap') pSnaps++; }
      else { let sc = scopes.get(e.scopeKey); sc || scopes.set(e.scopeKey, sc = new Map()); sc.set(e.key, e); bucketOf(e).set(e.key, e); }
      isVersionedManifestKey(e.key) && manifests.set(e.key, e);
      !e.stale && isStaleMarkTarget(e.kind, e.key) && staleTargets.add(e.key);
      isNodeBearingKind(e.kind) && nodeBearing.add(e.key);
      const tg = classifyPageTarget(e.key, e.scopeKey, e.kind);
      if (tg.threadId) addSet(byThread, tg.threadId, e.key);
      if (tg.channel) addSet(byChannel, tg.channel, e.key);
      if (tg.isTask) taskPages.add(e.key);
      return e;
    },
    upsert(r: CachedPageRecord): PageIndexEntry { return this.upsertMeta(toPageMeta(r)); },
    touch(k: string, t: number): PageIndexEntry | undefined {
      const e = entries.get(k); if (!e) return;
      if (t > e.touchedAt) e.touchedAt = t;
      reinsertTail(entries, k, e);
      if (!e.pinned) { const sc = scopes.get(e.scopeKey); sc && reinsertTail(sc, k, e); reinsertTail(bucketOf(e), k, e); }
      isVersionedManifestKey(k) && reinsertTail(manifests, k, e); return e;
    },
    updateBytes(k: string, nb: number) { const e = entries.get(k); if (e) { totalBytes += nb - e.bytes; e.bytes = nb; } },
    markStale(k: string) { const e = entries.get(k); staleTargets.delete(k); return !!e && !e.stale && (e.stale = true); },
    evict(lim: PageEvictLimits, sk?: string): string[] {
      const out: string[] = [];
      sk !== undefined ? evSc(sk, lim, out) : [...scopes.keys()].forEach((s) => evSc(s, lim, out));
      let over = manifests.size - 2;
      if (over > 0) for (const k of [...manifests.keys()]) if (over > 0 && !lim.preserveKeys?.has(k)) { remove(k); out.push(k); over--; }
      while (snaps.size && snaps.size + pSnaps > lim.maxSnaps) { const k = snaps.keys().next().value!; remove(k); out.push(k); }
      while (totalCount > lim.maxPages || totalBytes > lim.maxBytes) {
        const k = (archives.size ? archives : primaries.size ? primaries : snaps).keys().next().value;
        if (k === undefined) break;
        remove(k); out.push(k);
      }
      return out;
    },
    peekEvictFraction(f: number, archiveOnly = false): string[] {
      const tot = archiveOnly ? archives.size : (archives.size + primaries.size + snaps.size);
      if (!tot) return [];
      const n = f >= 1 ? tot : Math.max(1, Math.ceil(tot * f)), ks: string[] = [];
      for (const m of archiveOnly ? [archives] : [archives, primaries, snaps]) for (const k of m.keys()) { if (ks.length >= n) return ks; ks.push(k); }
      return ks;
    },
    removeUnpinned() { const ks = [...archives.keys(), ...primaries.keys(), ...snaps.keys()]; ks.forEach(remove); return ks; },
    clear() { [entries, scopes, archives, primaries, snaps, manifests, staleTargets, nodeBearing, byThread, byChannel, taskPages].forEach((c) => c.clear()); totalCount = totalBytes = pinnedCount = pSnaps = 0; },
  };
};

interface BlobIndexEntry {
  readonly id: string;
  size: number;
  pinned: 0 | 1;
  state: 'cached' | 'staged';
  pinRefs: readonly string[];
  readonly createdAt: number;
  touchedAt: number;
}

const isProtectedBlob = (b: { readonly pinned: 0 | 1; readonly state: 'cached' | 'staged' }): boolean =>
  b.pinned === 1 || b.state === 'staged';

const BLOB_URL_DOM_SELECTOR =
  'img[src^="blob:"], video[src^="blob:"], video[poster^="blob:"], audio[src^="blob:"], source[src^="blob:"], a[href^="blob:"]';

interface ActiveBlobLeaseHandle {
  visible: boolean;
  readonly pinned: boolean;
  readonly element: BlobUrlElementLike | null;
  readonly signal: AbortSignal | undefined;
  readonly onRevoke: (() => void) | undefined;
  readonly onAbort: () => void;
  released: boolean;
}

interface ActiveBlobUrlEntry {
  readonly blobId: string;
  readonly thumbWidth?: BlobThumbWidth;
  readonly url: string;
  readonly mime: string;
  readonly safeInline: boolean;
  readonly size: number;
  readonly filename: string;
  protectedRecord: boolean;
  refs: number;
  visibleLeases: number;
  pinnedLeases: number;
  revoked: boolean;
  readonly leases: Set<ActiveBlobLeaseHandle>;
}

interface PendingBlobRestore {
  readonly blobId: string;
  readonly thumbWidth?: BlobThumbWidth;
  readonly epoch: number;
  readonly signal: AbortSignal | undefined;
  readonly onAbort: (() => void) | undefined;
}

function defaultBlobDocument(): BlobUrlDocumentLike | null {
  const d = (globalThis as { readonly document?: unknown }).document;
  return isObj(d) && typeof d['querySelectorAll'] === 'function'
    ? (d as unknown as BlobUrlDocumentLike)
    : null;
}

function resolveBlobViewport(
  doc: BlobUrlDocumentLike | null,
  override?: { readonly width: number; readonly height: number },
): { readonly width: number; readonly height: number } {
  const pos = (v: unknown): number => (typeof v === 'number' && Number.isFinite(v) && v > 0 ? v : 0);
  if (override) return { width: pos(override.width), height: pos(override.height) };
  const gw = (globalThis as { readonly window?: { readonly innerWidth?: unknown; readonly innerHeight?: unknown } }).window;
  const width = pos(doc?.defaultView?.innerWidth) || pos(doc?.documentElement?.clientWidth) || pos(gw?.innerWidth);
  const height = pos(doc?.defaultView?.innerHeight) || pos(doc?.documentElement?.clientHeight) || pos(gw?.innerHeight);
  return { width, height };
}

function isBlobElementVisible(rawEl: BlobUrlElementLike, vp: { readonly width: number; readonly height: number }): boolean {
  if (rawEl.isConnected === false) return false;
  const el = rawEl.tagName?.toUpperCase() === 'SOURCE' && rawEl.parentElement ? rawEl.parentElement : rawEl, tag = el.tagName?.toUpperCase() ?? '';
  if (el.isConnected === false || el.hidden === true) return false;
  if ((tag === 'AUDIO' || tag === 'VIDEO') && el.paused === false && el.ended !== true) return true;
  try { if (el.checkVisibility && !el.checkVisibility()) return false; } catch {}
  if (vp.width <= 0 || vp.height <= 0 || !el.getBoundingClientRect) return false;
  try { const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0 && r.bottom > 0 && r.right > 0 && r.top < vp.height && r.left < vp.width; } catch { return false; }
}
const readElementSrc = (el: BlobUrlElementLike): string => el.getAttribute ? (el.getAttribute('src') ?? '') : (isStr(el.src) ? el.src : '');
function collectElementBlobUrls(el: BlobUrlElementLike): string[] {
  const out: string[] = [];
  for (const v of [el.getAttribute?.('src'), el.src, el.currentSrc, el.getAttribute?.('poster'), el.getAttribute?.('href')]) {
    if (isStr(v) && v.startsWith('blob:') && !out.includes(v)) out.push(v);
  }
  return out;
}

/**
 * O(1) in-memory LRU metadata index for a single `(instanceId, principalHash, storeId)` `blobs`
 * partition. Retains only scalar metadata (never `Blob` payloads) and strictly separates
 * evictable remote blobs (`pinned === 0 && state !== 'staged'`) from exempt staged/pinned blobs.
 */
const createBlobLru = () => {
  const entries = new Map<string, BlobIndexEntry>(), unpinned = new Map<string, BlobIndexEntry>(), pinnedEntries = new Map<string, BlobIndexEntry>();
  let unpinnedCount = 0, unpinnedBytes = 0, thumbBytes = 0, stagedCount = 0, stagedBytes = 0;
  const remove = (id: string): BlobIndexEntry | undefined => {
    const e = entries.get(id); if (!e) return;
    entries.delete(id);
    if (isProtectedBlob(e)) { pinnedEntries.delete(id); stagedCount--; stagedBytes -= e.size; }
    else { unpinned.delete(id); unpinnedCount--; unpinnedBytes -= e.size; if (BLOB_THUMB_KEY_RE.test(id)) thumbBytes -= e.size; }
    return e;
  };
  return {
    entries, unpinned, pinnedEntries, remove, get: (id: string) => entries.get(id),
    get unpinnedCount() { return unpinnedCount; }, get unpinnedBytes() { return unpinnedBytes; },
    get thumbBytes() { return thumbBytes; }, get stagedCount() { return stagedCount; }, get stagedBytes() { return stagedBytes; },
    upsert(m: BlobIndexEntry) {
      remove(m.id); const e = { ...m }; entries.set(e.id, e);
      if (isProtectedBlob(e)) { pinnedEntries.set(e.id, e); stagedCount++; stagedBytes += e.size; }
      else { unpinned.set(e.id, e); unpinnedCount++; unpinnedBytes += e.size; if (BLOB_THUMB_KEY_RE.test(e.id)) thumbBytes += e.size; }
    },
    touch(id: string, t: number) { const e = entries.get(id); if (e) { if (t > e.touchedAt) e.touchedAt = t; reinsertTail(entries, id, e); reinsertTail(isProtectedBlob(e) ? pinnedEntries : unpinned, id, e); } },
    evict(maxN: number, maxB: number, maxT = MAX_THUMB_BLOBS_BYTES): string[] {
      const out: string[] = [];
      while (unpinnedCount > maxN || unpinnedBytes > maxB) { const id = unpinned.keys().next().value; if (id === undefined) break; remove(id); out.push(id); }
      if (thumbBytes > maxT) for (const id of [...unpinned.keys()]) { if (thumbBytes <= maxT) break; if (BLOB_THUMB_KEY_RE.test(id)) { remove(id); out.push(id); } }
      return out;
    },
    peekEvictFraction(f: number): string[] {
      if (!unpinnedCount) return [];
      const n = f >= 1 ? unpinnedCount : Math.max(1, Math.ceil(unpinnedCount * f)), ids: string[] = [];
      for (const id of unpinned.keys()) { if (ids.length >= n) break; ids.push(id); }
      return ids;
    },
    removeUnpinned() { const ids = [...unpinned.keys()]; ids.forEach(remove); return ids; },
    clear() { entries.clear(); unpinned.clear(); pinnedEntries.clear(); unpinnedCount = unpinnedBytes = thumbBytes = stagedCount = stagedBytes = 0; },
  };
};

type CursorCapable = { openCursor?: () => IDBRequest<IDBCursorWithValue | null> };

async function streamStoreRecords(st: IDBObjectStore, onRow: (row: unknown) => void, indexName?: string): Promise<void> {
  const source: CursorCapable = indexName && st.indexNames?.contains?.(indexName)
    ? (st.index(indexName) as unknown as CursorCapable)
    : (st as unknown as CursorCapable);
  const openFn = typeof source.openCursor === 'function'
    ? () => source.openCursor!()
    : typeof (st as unknown as CursorCapable).openCursor === 'function'
      ? () => (st as unknown as CursorCapable).openCursor!()
      : null;
  if (openFn) {
    return new Promise<void>((resolve, reject) => {
      let req: IDBRequest<IDBCursorWithValue | null>;
      try { req = openFn(); } catch (err) { reject(err); return; }
      req.onsuccess = () => {
        const cur = req.result;
        if (!cur) { resolve(); return; }
        onRow(cur.value);
        cur.continue();
      };
      req.onerror = () => reject(req.error ?? new Error('IDB cursor failed'));
    });
  }
  if (typeof st.getAllKeys === 'function') {
    const keys = await reqP(st.getAllKeys());
    for (const k of keys) onRow(await reqP(st.get(k)));
    return;
  }
  if (typeof st.getAll === 'function') {
    for (const row of await reqP(st.getAll())) onRow(row);
  }
}

async function scanStoreRecords(st: IDBObjectStore, indexName?: string): Promise<unknown[]> {
  const out: unknown[] = [];
  await streamStoreRecords(st, (r) => { out.push(r); }, indexName);
  return out;
}

function collectOutboxPinnedRecordKeys(rows: readonly unknown[]): Set<string> {
  const pinned = new Set<string>();
  for (const raw of rows) {
    const entry = isObj(raw) && isObj(raw['entry']) ? raw['entry'] : null;
    if (!entry) continue;
    const items = [
      ...(Array.isArray(entry['preconditions']) ? entry['preconditions'] : []),
      ...(Array.isArray(entry['ops']) ? entry['ops'] : []),
    ];
    for (const item of items) {
      if (!isObj(item)) continue;
      const body = Object.values(item)[0];
      if (!isObj(body)) continue;
      if (isStr(body['table']) && 'pk' in body) {
        pinned.add(`row:${body['table']}:${JSON.stringify(body['pk'])}`);
      } else if (isStr(body['src']) && isStr(body['dst'])) {
        pinned.add(`edge:${body['src']}:${isStr(body['kind']) ? body['kind'] : ''}:${body['dst']}`);
      } else if (isStr(body['id'])) {
        pinned.add(`node:${body['id']}`);
      }
    }
  }
  return pinned;
}

function stripNodeFromPayload(payload: JsonValue, nodeId: string): { changed: boolean; next: JsonValue } {
  if (!isObj(payload)) return { changed: false, next: payload };
  let changed = false;
  const next: Record<string, JsonValue> = { ...(payload as Record<string, JsonValue>) };
  for (const field of ['nodes', 'items', 'posts', 'messages', 'replies', 'tasks', 'proposals']) {
    const arr = next[field];
    if (!Array.isArray(arr)) continue;
    const filtered = arr.filter((x) => !(isObj(x) && x['id'] === nodeId));
    if (filtered.length !== arr.length) {
      next[field] = filtered;
      changed = true;
    }
  }
  if (isObj(next['root']) && next['root']['id'] === nodeId) {
    next['root'] = null;
    changed = true;
  }
  if (isObj(next['task']) && next['task']['id'] === nodeId) {
    next['task'] = null;
    changed = true;
  }
  if (Array.isArray(next['edges'])) {
    const dstKey = `node:${nodeId}`;
    const filtered = next['edges'].filter(
      (e) => !(isObj(e) && (e['src'] === nodeId || e['dst'] === dstKey || e['dst'] === nodeId)),
    );
    if (filtered.length !== next['edges'].length) {
      next['edges'] = filtered;
      changed = true;
    }
  }
  return { changed, next };
}

function stripNodeFromPagePayload(
  kind: CachedPageRecord['kind'],
  payload: JsonValue,
  nodeId: string,
): { changed: boolean; next: JsonValue } {
  if (kind === 'read_cache' && Array.isArray(payload) && payload.length >= 9) {
    const inner = stripNodeFromPayload(payload[8] as JsonValue, nodeId);
    if (!inner.changed) return { changed: false, next: payload };
    const next = [...payload];
    next[8] = inner.next;
    return { changed: true, next: next as unknown as JsonValue };
  }
  return stripNodeFromPayload(payload, nodeId);
}

interface DeletedTombstone {
  readonly id: string;
  readonly seq: number;
  readonly at: number;
}

export function createOfflineCache(opts: OfflineCacheOptions): OfflineCache {
  const { idb } = opts, partition = parseOfflineCachePartition(idb.dbName, opts),
    now = opts.now ?? Date.now, isOnline = opts.isOnline ?? (() => globalThis.navigator?.onLine !== false),
    nn = (v: number) => Math.max(0, v),
    defaultPagesCap = opts.isMobile !== undefined ? (opts.isMobile ? MAX_MOBILE_CACHED_PAGES_BYTES : MAX_CACHED_PAGES_BYTES) : resolveDefaultMaxPagesBytes(),
    maxPages = nn(opts.maxPages ?? MAX_CACHED_PAGES), maxPagesBytes = nn(opts.maxPagesBytes ?? defaultPagesCap),
    maxL1Pages = nn(Math.min(maxPages, opts.maxL1Pages ?? maxPages)),
    maxL1PagesBytes = nn(Math.min(maxPagesBytes, opts.maxL1PagesBytes ?? MAX_L1_PAGES_BYTES)),
    maxPageEntryBytes = nn(opts.maxPageEntryBytes ?? MAX_PAGE_ENTRY_BYTES),
    maxPagesPerScope = nn(opts.maxPagesPerScope ?? MAX_PAGES_PER_SCOPE), maxSnapPages = nn(opts.maxSnapPages ?? MAX_SNAP_PAGES),
    maxBlobs = nn(opts.maxBlobs ?? MAX_CACHED_BLOBS),
    maxBlobsBytes = nn(opts.maxBlobsBytes ?? (opts.isMobile !== undefined ? (opts.isMobile ? MAX_MOBILE_CACHED_BLOBS_BYTES : MAX_CACHED_BLOBS_BYTES) : resolveDefaultMaxBlobsBytes())),
    maxThumbBlobsBytes = nn(Math.min(maxBlobsBytes, opts.maxThumbBlobsBytes ?? MAX_THUMB_BLOBS_BYTES)),
    thumbOnlyBlobs = opts.thumbOnlyBlobs === true, maxBlobEntryBytes = nn(opts.maxBlobEntryBytes ?? MAX_BLOB_ENTRY_BYTES),
    maxStagedBlobs = nn(opts.maxStagedBlobs ?? MAX_STAGED_BLOBS), maxStagedBlobsBytes = nn(opts.maxStagedBlobsBytes ?? MAX_STAGED_BLOBS_BYTES),
    estimateStorage = opts.estimateStorage ?? (() => {
      try {
        const fn = (globalThis.navigator as { storage?: { estimate?: () => Promise<StorageEstimateLike> } } | undefined)?.storage?.estimate;
        return typeof fn === 'function' ? fn.call(globalThis.navigator.storage) : Promise.resolve(null);
      } catch { return Promise.resolve(null); }
    }),
    mkUrl = opts.createObjectUrl ?? ((b: Blob) => URL.createObjectURL(b)), rmUrl = opts.revokeObjectUrl ?? ((u: string) => URL.revokeObjectURL(u)),
    pageIndex = createPageLru(), blobIndex = createBlobLru(), observedDbs = new WeakSet<IDBDatabase>(),
    l1Pages = new Map<string, CachedPageRecord>(), memBlobs = new Map<string, CachedBlobRecord>(), memDrafts = new Map<string, JsonValue>(),
    activeUrls = new Map<string, ActiveBlobUrlEntry>(), pendingRestore = new Map<BlobUrlElementLike, PendingBlobRestore>(),
    inflightBlobs = new Map<string, Promise<CachedBlobRecord>>(), pendingBlobWrites = new Map<string, { readonly rec: CachedBlobRecord; done: Promise<boolean> }>(),
    lastBlobTouch = new Map<string, number>(), lastPageTouch = new Map<string, number>(), pageKeyGen = new Map<string, number>(),
    unboundPageKeys = new Set<string>(), tombstones = new Map<string, DeletedTombstone>(), OCTET = 'application/octet-stream',
    posInt = (v: unknown): number | null => isSeq(v) && v > 0 ? v : null,
    safeRun = (fn?: () => void): void => { try { fn?.(); } catch {} },
    blobEntry = (b: Pick<BlobIndexEntry, 'id' | 'size' | 'pinned' | 'state' | 'pinRefs' | 'createdAt' | 'touchedAt'>): BlobIndexEntry =>
      ({ id: b.id, size: b.size, pinned: b.pinned, state: b.state, pinRefs: b.pinRefs, createdAt: b.createdAt, touchedAt: b.touchedAt }),
    rawBlobEntry = (id: string, cur: Record<string, unknown>, pinRefs: readonly string[], pinned: 0 | 1, state: 'cached' | 'staged', fb = 0, touch?: number): BlobIndexEntry => {
      const createdAt = isFin(cur.createdAt) ? cur.createdAt : fb;
      return { id, size: isFin(cur.size) ? nn(cur.size) : cur.data instanceof Blob ? cur.data.size : 0, pinned, state, pinRefs, createdAt, touchedAt: touch ?? (isFin(cur.touchedAt) ? cur.touchedAt : createdAt) };
    },
    hasStore = (d: IDBDatabase | null, name: string): d is IDBDatabase => !!d && d.objectStoreNames.contains(name),
    pageStores = (d: IDBDatabase): string | string[] => hasStore(d, 'meta') ? ['pages', 'meta'] : 'pages',
    roScan = (d: IDBDatabase, name: string, idx?: string): Promise<unknown[]> => scanStoreRecords(d.transaction(name, 'readonly').objectStore(name), idx),
    rwRun = (d: IDBDatabase, names: string | string[], fn: (tx: IDBTransaction, st: IDBObjectStore) => void): Promise<void> => {
      const tx = d.transaction(names, 'readwrite');
      fn(tx, tx.objectStore(Array.isArray(names) ? names[0]! : names));
      return txP(tx);
    };

  let l1Bytes = 0, l1UnpinnedCount = 0, epoch = 0, blobEpoch = 0, disposed = false, localDegraded = false, quotaPressured = false,
    pageIndexDb: IDBDatabase | null = null, pageIndexSeed: Promise<void> | null = null, pageIndexMemReady = false, tombstonesDb: IDBDatabase | null = null,
    blobIndexDb: IDBDatabase | null = null, blobIndexSeed: Promise<void> | null = null,
    blobKeySet: Set<string> | null = null, blobKeySetDb: IDBDatabase | null = null, blobKeySetSeed: Promise<Set<string> | null> | null = null,
    restoreObserver: BlobUrlObserverLike | null = null, restoreObserverCtor: BlobUrlObserverCtor | null = null,
    lastQuotaEst: { readonly quota: number; readonly usage: number; readonly basePages: number } | null = null,
    lastQuotaAt = -Infinity, quotaP: Promise<number> | null = null,
    activeStoreUid: string | null = opts.storeUid ?? null, activeSchemaVersion: number | null = posInt(opts.schemaVersion);

  const live = (ep = epoch): boolean => !disposed && ep === epoch,
    computeQuotaAvail = (): number | null => {
      if (!lastQuotaEst) return null;
      const reserve = Math.max(QUOTA_RESERVE_MIN_BYTES, Math.floor(lastQuotaEst.quota * QUOTA_RESERVE_FRACTION)),
        otherUsage = Math.max(0, lastQuotaEst.usage - lastQuotaEst.basePages);
      return Math.max(0, lastQuotaEst.quota - reserve - otherUsage);
    },
    getEffectiveMaxPagesBytes = (): number => {
      const avail = computeQuotaAvail();
      return avail === null ? maxPagesBytes : Math.min(maxPagesBytes, avail);
    },
    archiveHeadroomOk = (): boolean => {
      if (disposed || quotaPressured || localDegraded || idb.degraded) return false;
      const eff = getEffectiveMaxPagesBytes();
      if (eff <= 0 || pageIndex.totalBytes >= eff) return false;
      const avail = computeQuotaAvail();
      return avail === null || (avail - pageIndex.totalBytes) >= ARCHIVE_MIN_HEADROOM_BYTES;
    },
    refreshStorageQuota = async (): Promise<number> => {
      if (disposed) return 0;
      if (quotaP) return quotaP;
      const ep = epoch, t = now();
      const run = (async (): Promise<number> => {
        try {
          const est = await estimateStorage();
          if (!live(ep)) return getEffectiveMaxPagesBytes();
          const q = est?.quota, u = est?.usage;
          if (typeof q === 'number' && Number.isFinite(q) && q > 0) {
            lastQuotaEst = { quota: q, usage: typeof u === 'number' && Number.isFinite(u) && u >= 0 ? u : 0, basePages: pageIndex.totalBytes };
          } else lastQuotaEst = null;
          lastQuotaAt = t;
          if (quotaPressured && lastQuotaEst) {
            const avail = computeQuotaAvail();
            if (avail !== null && avail - pageIndex.totalBytes >= ARCHIVE_MIN_HEADROOM_BYTES) quotaPressured = false;
          }
        } catch { lastQuotaEst = null; lastQuotaAt = t; }
        return getEffectiveMaxPagesBytes();
      })().finally(() => { if (quotaP === run) quotaP = null; });
      return quotaP = run;
    },
    maybeRefreshQuota = (): void => { if (!disposed && !quotaP && now() - lastQuotaAt >= QUOTA_ESTIMATE_TTL_MS) void refreshStorageQuota(); },
    loadTombstonesFromRow = (row: unknown): void => {
      tombstones.clear();
      if (!isObj(row) || !Array.isArray(row.items)) return;
      for (const it of row.items) {
        if (isObj(it) && isStr(it.id) && it.id && isFin(it.seq) && it.seq >= 0) {
          tombstones.set(it.id, { id: it.id, seq: Math.trunc(it.seq), at: isFin(it.at) ? it.at : 0 });
        }
      }
      while (tombstones.size > MAX_DELETED_TOMBSTONES) tombstones.delete(tombstones.keys().next().value!);
    },
    tombstonesRow = (items: Iterable<DeletedTombstone> = tombstones.values()): Record<string, unknown> => ({ key: DELETED_TOMBSTONES_META_KEY, items: [...items] }),
    recordTombstone = (id: string, hintSeq: number | undefined, rows: Iterable<{ readonly asOfSeq: number }>): boolean => {
      let seq = 0;
      if (isSeq(hintSeq)) seq = hintSeq;
      else for (const r of rows) if (r.asOfSeq > seq) seq = r.asOfSeq;
      tombstones.delete(id);
      const overflow = tombstones.size >= MAX_DELETED_TOMBSTONES;
      if (overflow) tombstones.delete(tombstones.keys().next().value!);
      tombstones.set(id, { id, seq, at: now() });
      return overflow;
    },
    pruneObsoleteTombstones = (ms: IDBObjectStore): DeletedTombstone[] => {
      if (!tombstones.size || !pageIndex.nodeBearing.size) return [];
      let minSeq = Infinity;
      for (const k of pageIndex.nodeBearing) { const e = pageIndex.get(k); if (e && e.asOfSeq < minSeq) minSeq = e.asOfSeq; }
      if (!Number.isFinite(minSeq)) return [];
      const drop: DeletedTombstone[] = [], keep: DeletedTombstone[] = [];
      for (const tb of tombstones.values()) minSeq > tb.seq ? drop.push(tb) : keep.push(tb);
      if (drop.length) keep.length ? ms.put(tombstonesRow(keep)) : ms.delete(DELETED_TOMBSTONES_META_KEY);
      return drop;
    },
    commitPrunedTombstones = (drop: readonly DeletedTombstone[]): void => {
      for (const tb of drop) if (tombstones.get(tb.id) === tb) tombstones.delete(tb.id);
    },
    applyTombstones = (rec: CachedPageRecord): CachedPageRecord => {
      if (!tombstones.size || !isNodeBearingKind(rec.kind)) return rec;
      let payload = rec.payload, changed = false;
      for (const tb of tombstones.values()) {
        if (rec.asOfSeq > tb.seq) continue;
        const s = stripNodeFromPagePayload(rec.kind, payload, tb.id);
        if (s.changed) { payload = s.next; changed = true; }
      }
      return changed ? { ...rec, payload, bytes: byteLen(payload) } : rec;
    },
    mergePageMeta = (raw: CachedPageRecord, pm: CachedPageMeta | null | undefined): CachedPageRecord => {
      if (!pm) return raw;
      const stale = raw.stale === true || pm.stale === true,
        touchedAt = Math.max(raw.touchedAt, pm.touchedAt),
        tier = pm.tier === 'archive' ? 'archive' : (raw.tier ?? 'primary'),
        storeUid = pm.storeUid !== null ? pm.storeUid : raw.storeUid,
        schemaVersion = pm.schemaVersion || raw.schemaVersion;
      return stale === (raw.stale === true) && touchedAt === raw.touchedAt && tier === raw.tier && storeUid === raw.storeUid && schemaVersion === raw.schemaVersion
        ? raw : { ...raw, tier, storeUid, schemaVersion, touchedAt, ...(stale ? { stale: true } : {}) };
    },
    writeIf = (ep: number, name: string, fn: (st: IDBObjectStore) => void, ok?: () => boolean): Promise<void> =>
      idb.runWrite(async (wd) => { if (live(ep) && (!ok || ok()) && hasStore(wd, name)) await rwRun(wd, name, (_, st) => fn(st)); }),
    touchIdb = (ep: number, name: string, key: string, t: number, ok: (v: unknown) => boolean, guard?: () => boolean): void => {
      void writeIf(ep, name, (st) => { const q = st.get(key); q.onsuccess = () => { ok(q.result) && st.put({ ...(q.result as object), touchedAt: t }); }; }, guard).catch(() => {});
    },
    touchPageMeta = (ep: number, key: string, t: number, guard?: () => boolean): void => {
      touchIdb(ep, 'meta', PAGE_META_PREFIX + key, t, (v) => { const m = parsePageMetaRow(v); return !!m && t > m.touchedAt; }, guard);
    },
    markDegraded = (r: string): void => { if (!localDegraded) { localDegraded = true; safeRun(() => opts.onDegraded?.(r)); } },
    bumpKeyGen = (key: string): number => { const n = (pageKeyGen.get(key) ?? 0) + 1; pageKeyGen.set(key, n); return n; },
    deleteL1Page = (key: string): void => {
      const prev = l1Pages.get(key);
      if (prev) { l1Pages.delete(key); l1Bytes -= prev.bytes; if (prev.pinned !== 1) l1UnpinnedCount--; lastPageTouch.delete(key); }
    },
    dropPageKey = (key: string, fromIdx = true): void => { deleteL1Page(key); if (fromIdx) pageIndex.remove(key); bumpKeyGen(key); },
    setL1Page = (rec: CachedPageRecord): void => {
      deleteL1Page(rec.key);
      if (!maxL1Pages || (rec.pinned !== 1 && rec.bytes > maxL1PagesBytes)) return;
      l1Pages.set(rec.key, rec); l1Bytes += rec.bytes; if (rec.pinned !== 1) l1UnpinnedCount++;
      if (l1UnpinnedCount) for (const [k, r] of l1Pages) { if (l1Pages.size <= maxL1Pages && l1Bytes <= maxL1PagesBytes) break; if (r.pinned !== 1) deleteL1Page(k); }
    },
    clearL1Pages = (all: boolean): void => {
      if (all) { l1Pages.clear(); l1Bytes = l1UnpinnedCount = 0; lastPageTouch.clear(); pageKeyGen.clear(); }
      else for (const [k, r] of [...l1Pages]) if (r.pinned !== 1) dropPageKey(k, false);
    },
    dropObserver = (): void => { if (restoreObserver) { safeRun(() => restoreObserver!.disconnect()); restoreObserver = restoreObserverCtor = null; } },
    untrackRestore = (el: BlobUrlElementLike): void => {
      const info = pendingRestore.get(el); if (!info) return;
      pendingRestore.delete(el); if (info.onAbort) info.signal?.removeEventListener('abort', info.onAbort);
      safeRun(() => restoreObserver?.unobserve(el)); if (!pendingRestore.size) dropObserver();
    },
    clearPendingBlobRestores = (): void => {
      for (const i of pendingRestore.values()) if (i.onAbort) i.signal?.removeEventListener('abort', i.onAbort);
      pendingRestore.clear(); dropObserver();
    },
    isActiveBlobProtected = (id: string, e: ActiveBlobUrlEntry): boolean => {
      const cur = memBlobs.get(id) ?? blobIndex.get(id);
      return cur ? isProtectedBlob(cur) : e.protectedRecord;
    },
    revokeEntry = (id: string, e: ActiveBlobUrlEntry): boolean => {
      if (activeUrls.get(id) !== e) return false;
      activeUrls.delete(id); e.revoked = true;
      const hs = [...e.leases]; e.leases.clear(); e.refs = e.visibleLeases = e.pinnedLeases = 0;
      hs.forEach((h) => h.signal?.removeEventListener('abort', h.onAbort));
      safeRun(() => rmUrl(e.url));
      hs.forEach((h) => !h.released && safeRun(h.onRevoke));
      return true;
    },
    revokeBlobUrl = (id: string): void => { const e = activeUrls.get(id); if (e) revokeEntry(id, e); },
    revokeAllBlobUrls = (skipProtected = false): void => {
      clearPendingBlobRestores();
      for (const [id, e] of [...activeUrls]) if (!skipProtected || !isActiveBlobProtected(id, e)) revokeEntry(id, e);
    },
    dropBlobKeySet = (): void => { blobKeySet = blobKeySetDb = blobKeySetSeed = null; },
    toBlobMeta = (e: Pick<CachedBlobMeta, 'id' | 'size' | 'pinned' | 'state' | 'createdAt' | 'touchedAt'>): CachedBlobMeta =>
      Object.freeze({ id: e.id, size: e.size, pinned: e.pinned, state: e.state, createdAt: e.createdAt, touchedAt: e.touchedAt }),
    notifyClear = (includePinnedPages: boolean, includeBlobs: boolean): void => safeRun(() => opts.onRemoteClear?.({ includePinnedPages, includeBlobs })),
    clearRemoteMemorySync = (includePinnedPages: boolean, includeBlobs: boolean): void => {
      epoch++; quotaPressured = false; unboundPageKeys.clear(); tombstones.clear(); clearL1Pages(includePinnedPages);
      includePinnedPages ? pageIndex.clear() : pageIndex.removeUnpinned();
      if (includeBlobs) {
        blobEpoch++; inflightBlobs.clear(); pendingBlobWrites.clear(); dropBlobKeySet(); revokeAllBlobUrls(true); blobIndex.removeUnpinned();
        for (const [id, b] of [...memBlobs]) if (!isProtectedBlob(b)) { memBlobs.delete(id); lastBlobTouch.delete(id); }
      }
      notifyClear(includePinnedPages, includeBlobs);
    },
    resetIdxPtrs = (): void => { pageIndexDb = pageIndexSeed = tombstonesDb = blobIndexDb = blobIndexSeed = null; pageIndexMemReady = false; dropBlobKeySet(); },
    clearMemory = (): void => {
      epoch++; blobEpoch++; quotaPressured = false; unboundPageKeys.clear(); tombstones.clear(); clearL1Pages(true); pageIndex.clear(); blobIndex.clear(); resetIdxPtrs();
      [memBlobs, memDrafts, inflightBlobs, pendingBlobWrites, lastBlobTouch].forEach((m) => m.clear());
      revokeAllBlobUrls(); notifyClear(true, true);
    },
    recordMatchesFence = (r: { readonly pinned?: 0 | 1; readonly storeUid: string | null; readonly schemaVersion: number }): boolean =>
      (activeStoreUid === null || r.storeUid === null || r.storeUid === activeStoreUid) &&
      (r.pinned === 1 || activeSchemaVersion === null || r.schemaVersion === activeSchemaVersion),
    observeDb = (d: IDBDatabase): void => {
      if (observedDbs.has(d)) return;
      observedDbs.add(d);
      const drop = (): void => {
        if (pageIndexDb === d) pageIndexDb = pageIndexSeed = null;
        if (tombstonesDb === d) tombstonesDb = null;
        if (blobIndexDb === d) blobIndexDb = blobIndexSeed = null;
        if (blobKeySetDb === d) dropBlobKeySet();
      };
      const t = d as unknown as { addEventListener?(k: string, f: () => void, o?: { once?: boolean }): void };
      safeRun(() => { t.addEventListener?.('close', drop, { once: true }); t.addEventListener?.('versionchange', drop, { once: true }); });
    },
    openPartitionDb = async (ep: number): Promise<IDBDatabase | null> => {
      if (!live(ep)) return null;
      const d = await idb.open();
      if (!live(ep)) return null;
      if (d) return observeDb(d), d;
      if (pageIndexDb) { pageIndexDb = pageIndexSeed = tombstonesDb = null; pageIndex.clear(); l1Pages.forEach((r) => pageIndex.upsert(r)); pageIndexMemReady = true; }
      if (blobKeySetDb) dropBlobKeySet();
      if (blobIndexDb) { blobIndexDb = blobIndexSeed = null; blobIndex.clear(); memBlobs.forEach((b) => blobIndex.upsert(blobEntry(b))); }
      return null;
    },
    isValidPageRecord = (r: unknown): r is CachedPageRecord =>
      isObj(r) && isStr(r.key) && hasPageFields(r, r.key) && 'payload' in r,
    readPageMetaSnapshot = async (d: IDBDatabase): Promise<{
      readonly hm: boolean; readonly pmMap: Map<string, CachedPageMeta>;
      readonly dtRow: unknown; readonly orphans: string[]; readonly inSync: boolean;
    }> => {
      const hm = hasStore(d, 'meta'), pmMap = new Map<string, CachedPageMeta>(), orphans: string[] = [];
      let dtRow: unknown = null;
      if (!hm) return { hm, pmMap, dtRow, orphans, inSync: false };
      const tx = d.transaction(['meta', 'pages'], 'readonly'), ms = tx.objectStore('meta'), ps = tx.objectStore('pages');
      const [, keyRes] = await Promise.all([
        streamStoreRecords(ms, (raw) => {
          if (isObj(raw) && raw.key === DELETED_TOMBSTONES_META_KEY) { dtRow = raw; return; }
          const m = parsePageMetaRow(raw); if (m) pmMap.set(m.key, m);
        }),
        typeof ps.getAllKeys === 'function'
          ? reqP(ps.getAllKeys()).then((ks) => ({ keys: ks.filter(isStr) as string[] | null, cnt: ks.length as number | null }), () => ({ keys: null as string[] | null, cnt: null as number | null }))
          : typeof ps.count === 'function'
            ? reqP(ps.count()).then((c) => ({ keys: null as string[] | null, cnt: c as number | null }), () => ({ keys: null as string[] | null, cnt: null as number | null }))
            : Promise.resolve({ keys: null as string[] | null, cnt: null as number | null }),
      ]);
      if (keyRes.keys) {
        const kSet = new Set(keyRes.keys);
        for (const k of pmMap.keys()) if (!kSet.has(k)) { orphans.push(k); pmMap.delete(k); }
      }
      const inSync = keyRes.keys ? keyRes.keys.every((k) => pmMap.has(k)) : (keyRes.cnt !== null && pmMap.size === keyRes.cnt);
      return { hm, pmMap, dtRow, orphans, inSync };
    },
    ensurePageIndex = async (d: IDBDatabase, ep: number): Promise<boolean> => {
      if (!hasStore(d, 'pages')) return false;
      if (pageIndexDb === d) return true;
      pageIndexSeed ??= (async () => {
        const had = !!pageIndexDb || pageIndexMemReady;
        try {
          const { hm, pmMap, dtRow, orphans, inSync } = await readPageMetaSnapshot(d);
          if (!live(ep)) return;
          if (hm && tombstonesDb !== d) { loadTombstonesFromRow(dtRow); tombstonesDb = d; }
          const valid: CachedPageMeta[] = [], stale: string[] = [], orphanMeta = [...orphans], backfill: CachedPageMeta[] = [], liveKeys = new Set<string>();
          if (inSync) {
            for (const m of pmMap.values()) recordMatchesFence(m) ? valid.push(m) : stale.push(m.key);
          } else {
            const seen = new Set<string>();
            await streamStoreRecords(d.transaction('pages', 'readonly').objectStore('pages'), (raw) => {
              if (!isValidPageRecord(raw)) return;
              seen.add(raw.key);
              const prev = pmMap.get(raw.key), m = toPageMeta(mergePageMeta(raw, prev));
              if (recordMatchesFence(m)) { valid.push(m); if (hm && !prev) backfill.push(m); }
              else stale.push(m.key);
            }, 't');
            if (!live(ep)) return;
            for (const k of pmMap.keys()) if (!seen.has(k)) orphanMeta.push(k);
          }
          valid.sort((a, b) => a.touchedAt - b.touchedAt || a.fetchedAt - b.fetchedAt);
          pageIndex.clear(); for (const m of valid) { pageIndex.upsertMeta(m); liveKeys.add(m.key); }
          if (had || l1Pages.size) for (const k of [...l1Pages.keys()]) if (!liveKeys.has(k)) deleteL1Page(k);
          pageIndexDb = d; pageIndexMemReady = false;
          if (backfill.length || orphanMeta.length || stale.length) {
            const stores = stale.length ? pageStores(d) : 'meta';
            if (hm || stale.length) {
              try {
                await rwRun(d, stores, (tx) => {
                  const ps = stale.length ? tx.objectStore('pages') : null, ms = hm ? tx.objectStore('meta') : null;
                  for (const m of backfill) ms?.put(toPageMetaRow(m));
                  for (const k of orphanMeta) ms?.delete(PAGE_META_PREFIX + k);
                  for (const k of stale) { ps?.delete(k); ms?.delete(PAGE_META_PREFIX + k); }
                });
              } catch {}
            }
          }
        } catch { markDegraded('pages_index'); } finally { pageIndexSeed = null; }
      })();
      await pageIndexSeed;
      return live(ep) && pageIndexDb === d;
    },
    ensureBlobIndex = async (d: IDBDatabase, ep: number): Promise<boolean> => {
      if (!hasStore(d, 'blobs')) return false;
      if (blobIndexDb === d) return true;
      blobIndexSeed ??= (async () => {
        try {
          const valid: BlobIndexEntry[] = [];
          await streamStoreRecords(d.transaction('blobs', 'readonly').objectStore('blobs'), (r) => {
            if (isObj(r) && isStr(r.id)) {
              valid.push(rawBlobEntry(r.id, r, Array.isArray(r.pinRefs) ? r.pinRefs.filter(isStr) : [], r.pinned === 1 ? 1 : 0, r.state === 'staged' ? 'staged' : 'cached'));
            }
          }, 't');
          if (!live(ep)) return;
          valid.sort((a, b) => a.touchedAt - b.touchedAt || a.createdAt - b.createdAt);
          blobIndex.clear(); valid.forEach((m) => blobIndex.upsert(m)); blobIndexDb = d; dropBlobKeySet();
        } catch { markDegraded('blobs_index'); } finally { blobIndexSeed = null; }
      })();
      await blobIndexSeed;
      return live(ep) && blobIndexDb === d;
    },
    ensureBlobKeys = async (d: IDBDatabase, ep: number): Promise<Set<string> | null> => {
      if (!hasStore(d, 'blobs')) return null;
      if (blobKeySetDb === d && blobKeySet) return blobKeySet;
      blobKeySetSeed ??= (async () => {
        try {
          const st = d.transaction('blobs', 'readonly').objectStore('blobs');
          if (typeof st.getAllKeys !== 'function') return null;
          const ks = await reqP(st.getAllKeys());
          if (!live(ep) || blobIndexDb === d) return null;
          blobKeySetDb = d; return (blobKeySet = new Set(ks.filter(isStr)));
        } catch { return null; } finally { blobKeySetSeed = null; }
      })();
      const ks = await blobKeySetSeed;
      return live(ep) && blobKeySetDb === d ? (blobKeySet ?? ks) : null;
    },
    evictRemoteForQuotaStep = async (wd: IDBDatabase, step: number, ep: number, archiveOnly = false): Promise<boolean> => {
      if (!live(ep)) return false;
      if (archiveOnly) {
        if (!hasStore(wd, 'pages')) return false;
        await ensurePageIndex(wd, ep); if (!live(ep)) return false;
        const archDrop = pageIndex.peekEvictFraction(0.5, true);
        if (!archDrop.length) return false;
        await rwRun(wd, pageStores(wd), (tx) => {
          const ps = tx.objectStore('pages'), ms = hasStore(wd, 'meta') ? tx.objectStore('meta') : null;
          archDrop.forEach((k) => { ps.delete(k); ms?.delete(PAGE_META_PREFIX + k); });
        });
        if (live(ep)) archDrop.forEach((k) => dropPageKey(k));
        return true;
      }
      if (step <= 2 && hasStore(wd, 'blobs')) await ensureBlobIndex(wd, ep);
      if (step <= 3 && hasStore(wd, 'pages')) await ensurePageIndex(wd, ep);
      if (!live(ep)) return false;
      const blobDrop = step <= 2 ? blobIndex.peekEvictFraction(step === 1 ? 0.5 : 1) : [],
        pageDrop = step === 1 ? pageIndex.peekEvictFraction(1, true)
          : step === 2 || step === 3 ? pageIndex.peekEvictFraction(step === 2 ? 0.5 : 1) : [];
      let recDrop: string[] = [];
      if (step >= 3 && hasStore(wd, 'records')) {
        const [ob, rs] = await Promise.all([hasStore(wd, 'outbox') ? roScan(wd, 'outbox').catch(() => []) : [], roScan(wd, 'records', 't').catch(() => [])]);
        if (!live(ep)) return false;
        const pins = collectOutboxPinnedRecordKeys(ob);
        const ev = (rs.filter((x) => isObj(x) && isStr(x.key) && !pins.has(x.key)) as Record<string, unknown>[])
          .sort((a, b) => (typeof a.touchedAt === 'number' ? a.touchedAt : 0) - (typeof b.touchedAt === 'number' ? b.touchedAt : 0));
        recDrop = ev.slice(0, step === 3 ? Math.ceil(ev.length / 2) : ev.length).map((r) => r.key as string);
      }
      const metaDrop = [...pageDrop.map((k) => PAGE_META_PREFIX + k), ...(step >= 4 ? ['m', DELETED_TOMBSTONES_META_KEY] : [])],
        ops: [string, string[] | null][] = (
          [['blobs', blobDrop], ['pages', pageDrop], ['boot_snapshot', step >= 3 ? null : []], ['records', recDrop], ['meta', metaDrop]] as [string, string[] | null][]
        ).filter(([n, ks]) => hasStore(wd, n) && (ks === null || ks.length > 0));
      if (!ops.length) return false;
      await rwRun(wd, ops.map(([n]) => n), (tx) => ops.forEach(([n, ks]) => { const st = tx.objectStore(n); ks ? ks.forEach((k) => st.delete(k)) : st.clear(); }));
      if (!live(ep)) return false;
      blobDrop.forEach((id) => { blobIndex.remove(id); lastBlobTouch.delete(id); revokeBlobUrl(id); });
      pageDrop.forEach((k) => dropPageKey(k));
      if (step >= 4) tombstones.clear();
      return true;
    },
    runQuotaSafeWrite = async (ep: number, label: string, fn: (wd: IDBDatabase) => Promise<void>, qOpts?: { readonly archiveWrite?: boolean }): Promise<boolean> => {
      let ok = false;
      const arch = qOpts?.archiveWrite === true;
      await idb.runWrite(async (wd) => {
        if (!live(ep)) return;
        observeDb(wd);
        for (let step = 0, maxSteps = arch ? 2 : 5; step < maxSteps && live(ep); step++) {
          if (step) {
            let freed = false;
            try { freed = await evictRemoteForQuotaStep(wd, step, ep, arch); } catch {}
            if (!live(ep) || (arch && !freed)) return;
          }
          try { await fn(wd); ok = true; return; }
          catch (err) {
            if (!isQuotaError(err)) { if (!arch) markDegraded(label); return; }
            quotaPressured = true;
            if (!arch) markDegraded('QuotaExceededError');
          }
        }
      });
      return ok;
    },
    touchL1Hit = <T>(key: string, hit: CachedPageRecord, t: number): CachedPageRecord & { readonly payload: T } => {
      const nt = t > hit.touchedAt ? t : hit.touchedAt, out = nt !== hit.touchedAt ? { ...hit, touchedAt: nt } : hit;
      reinsertTail(l1Pages, key, out); pageIndex.touch(key, nt);
      return out as CachedPageRecord & { readonly payload: T };
    },
    peekPage: OfflineCache['peekPage'] = <T = JsonValue>(key: string, po?: PeekPageOptions) => {
      if (disposed || !validKey(key)) return null;
      if ((po?.instanceId !== undefined && po.instanceId.trim() !== partition.instanceId) ||
          (po?.principalHash !== undefined && po.principalHash.trim() !== partition.principalHash) ||
          (po?.storeId !== undefined && po.storeId.trim() !== partition.storeId)) return null;
      const hit = l1Pages.get(key); if (!hit) return null;
      if (!recordMatchesFence(hit)) return deleteL1Page(key), null;
      if ((po?.storeUid != null && hit.storeUid !== null && hit.storeUid !== po.storeUid) ||
          (po?.schemaVersion !== undefined && hit.schemaVersion !== po.schemaVersion) ||
          (hit.stale === true && po?.allowStale === false)) return null;
      const t = now();
      if (po?.maxAgeMs !== undefined && (!Number.isFinite(po.maxAgeMs) || po.maxAgeMs < 0 || t - hit.fetchedAt > po.maxAgeMs)) return null;
      const out = touchL1Hit<T>(key, hit, t);
      if (pageIndexDb && out.touchedAt - (lastPageTouch.get(key) ?? hit.touchedAt) >= PAGE_TOUCH_THROTTLE_MS) {
        lastPageTouch.set(key, out.touchedAt);
        const g = pageKeyGen.get(key) ?? 0;
        touchPageMeta(epoch, key, out.touchedAt, () => (pageKeyGen.get(key) ?? 0) === g);
      }
      return out;
    },
    getPage: OfflineCache['getPage'] = async <T = JsonValue>(key: string) => {
      if (disposed || !validKey(key)) return null;
      const ep = epoch, g = pageKeyGen.get(key) ?? 0, sameGen = () => (pageKeyGen.get(key) ?? 0) === g, t = now(), d = await openPartitionDb(ep);
      if (!live(ep)) return null;
      if (!hasStore(d, 'pages')) {
        const hit = l1Pages.get(key);
        return !hit ? null : !recordMatchesFence(hit) ? (deleteL1Page(key), pageIndex.remove(key), null) : touchL1Hit<T>(key, applyTombstones(hit), t);
      }
      try {
        const hm = hasStore(d, 'meta'), loadDt = hm && tombstonesDb !== d,
          tx = d.transaction(hm ? ['pages', 'meta'] : 'pages', 'readonly'),
          [raw, rawPm, rawDt] = await Promise.all([
            reqP(tx.objectStore('pages').get(key)),
            hm ? reqP(tx.objectStore('meta').get(PAGE_META_PREFIX + key)).catch(() => null) : Promise.resolve(null),
            loadDt ? reqP(tx.objectStore('meta').get(DELETED_TOMBSTONES_META_KEY)).catch(() => null) : Promise.resolve(null),
          ]);
        if (!live(ep)) return null;
        if (loadDt && tombstonesDb !== d) { loadTombstonesFromRow(rawDt); tombstonesDb = d; }
        const mut = !sameGen();
        if (!isValidPageRecord(raw)) return !mut ? (deleteL1Page(key), pageIndex.remove(key), null) : (l1Pages.get(key) as (CachedPageRecord & { readonly payload: T }) | undefined) ?? null;
        const pm = parsePageMetaRow(rawPm) ?? (pageIndexDb === d ? (pageIndex.get(key) as CachedPageMeta | undefined) : undefined),
          merged = mergePageMeta(raw, pm);
        if (!recordMatchesFence(merged)) {
          if (!mut) {
            deleteL1Page(key); pageIndex.remove(key);
            void idb.runWrite(async (wd) => {
              if (live(ep) && sameGen() && hasStore(wd, 'pages')) {
                await rwRun(wd, pageStores(wd), (wtx) => { wtx.objectStore('pages').delete(key); if (hasStore(wd, 'meta')) wtx.objectStore('meta').delete(PAGE_META_PREFIX + key); });
              }
            }).catch(() => {});
          }
          return null;
        }
        if (mut) return (l1Pages.get(key) as (CachedPageRecord & { readonly payload: T }) | undefined) ?? null;
        const eff = Math.max(merged.touchedAt, l1Pages.get(key)?.touchedAt ?? 0),
          persist = t - (lastPageTouch.get(key) ?? merged.touchedAt) >= PAGE_TOUCH_THROTTLE_MS,
          nt = persist ? Math.max(t, eff) : eff,
          clean = applyTombstones(nt !== merged.touchedAt ? { ...merged, touchedAt: nt } : merged);
        setL1Page(clean);
        if (pageIndexDb === d) pageIndex.has(key) ? pageIndex.touch(key, nt) : pageIndex.upsert(clean);
        if (persist) { lastPageTouch.set(key, nt); touchPageMeta(ep, key, nt, sameGen); }
        return clean as CachedPageRecord & { readonly payload: T };
      } catch { return null; }
    },
    preparePageWrite = (input: PutPageInput, t: number, effMaxBytes: number): {
      readonly rec: CachedPageRecord; readonly meta: CachedPageMeta; readonly unbound: boolean; readonly promoteL1: boolean; readonly preserveKeys?: ReadonlySet<string>;
    } | null => {
      if (!validKey(input.key)) return null;
      const bytes = byteLen(input.payload), pinned: 0 | 1 = input.pinned === 1 ? 1 : 0, tier: CachedPageTier = input.tier === 'archive' ? 'archive' : 'primary';
      if (bytes > maxPageEntryBytes || (!pinned && (!maxPages || !maxPagesPerScope || bytes > effMaxBytes || (input.kind === 'snap' && !maxSnapPages)))) return null;
      const storeUid = input.storeUid !== undefined ? input.storeUid : activeStoreUid,
        unbound = !pinned && activeSchemaVersion === null && (input.schemaVersion === undefined || input.schemaVersion === 1),
        schemaVersion = input.schemaVersion ?? activeSchemaVersion ?? 1;
      if ((activeStoreUid !== null && storeUid !== null && storeUid !== activeStoreUid) || (!pinned && activeSchemaVersion !== null && schemaVersion !== activeSchemaVersion)) return null;
      const rec: CachedPageRecord = {
        key: input.key, scopeKey: input.scopeKey, kind: input.kind, tier,
        storeUid: input.storeUid !== undefined ? input.storeUid : (storeUid ?? activeStoreUid),
        schemaVersion: unbound && activeSchemaVersion !== null ? activeSchemaVersion : schemaVersion,
        asOfSeq: input.asOfSeq ?? 0, fetchedAt: t, touchedAt: t, bytes,
        ...(pinned ? { pinned: 1 as const } : {}), ...(input.stale ? { stale: true } : {}),
        ...(input.etag ? { etag: input.etag } : {}), ...(input.domainRev !== undefined ? { domainRev: input.domainRev } : {}), ...(input.revEpoch ? { revEpoch: input.revEpoch } : {}),
        payload: input.payload,
      };
      return {
        rec, meta: toPageMeta(rec), unbound, promoteL1: input.promoteL1 !== false,
        ...(input.preserveKeys?.length ? { preserveKeys: new Set(input.preserveKeys) } : {}),
      };
    },
    commitL1Write = (r: CachedPageRecord, unbound: boolean, promoteL1: boolean, evicted: readonly string[], t: number): void => {
      bumpKeyGen(r.key);
      for (const k of evicted) { unboundPageKeys.delete(k); dropPageKey(k, false); }
      if (!evicted.includes(r.key)) {
        const fin = unbound && activeSchemaVersion !== null && r.schemaVersion !== activeSchemaVersion ? { ...r, schemaVersion: activeSchemaVersion, storeUid: r.storeUid ?? activeStoreUid } : r;
        if (promoteL1 || l1Pages.has(fin.key)) setL1Page(fin);
        lastPageTouch.set(fin.key, t);
        if (unbound && activeSchemaVersion === null) unboundPageKeys.add(fin.key);
      }
    },
    putPage: OfflineCache['putPage'] = async (input) => {
      if (disposed || !validKey(input.key)) return false;
      maybeRefreshQuota();
      const ep = epoch, t = now(), effMax = getEffectiveMaxPagesBytes(), prep = preparePageWrite(input, t, effMax);
      if (!prep) return false;
      const limits: PageEvictLimits = {
        maxPages, maxBytes: effMax,
        maxPerScope: maxPagesPerScope, maxSnaps: maxSnapPages,
        ...(prep.preserveKeys ? { preserveKeys: prep.preserveKeys } : {}),
      };
      const d = await openPartitionDb(ep);
      if (!live(ep)) return false;
      if (!hasStore(d, 'pages')) {
        pageIndexMemReady = true; pageIndex.upsertMeta(prep.meta);
        commitL1Write(prep.rec, prep.unbound, prep.promoteL1, pageIndex.evict(limits, prep.rec.scopeKey), t);
        return true;
      }
      let committed = false;
      return (await runQuotaSafeWrite(ep, 'putPage', async (wd) => {
        if (!hasStore(wd, 'pages') || !(await ensurePageIndex(wd, ep)) || !live(ep)) return;
        const rec = prep.unbound && activeSchemaVersion !== null && prep.rec.schemaVersion !== activeSchemaVersion
          ? { ...prep.rec, schemaVersion: activeSchemaVersion, storeUid: prep.rec.storeUid ?? activeStoreUid } : prep.rec;
        if (!recordMatchesFence(rec)) return;
        const meta = toPageMeta(rec), prev = pageIndex.get(rec.key), prevCopy = prev ? { ...prev } : null;
        pageIndex.upsertMeta(meta);
        const curLimits: PageEvictLimits = { ...limits, maxBytes: getEffectiveMaxPagesBytes() };
        const evicted = pageIndex.evict(curLimits, rec.scopeKey), selfEv = evicted.includes(rec.key),
          delKeys = selfEv ? evicted.filter((k) => k !== rec.key || !!prevCopy) : evicted,
          track = prep.unbound && activeSchemaVersion === null && !selfEv, had = track && unboundPageKeys.has(rec.key);
        if (track) unboundPageKeys.add(rec.key);
        let prunedTb: DeletedTombstone[] = [];
        try {
          await rwRun(wd, pageStores(wd), (tx, st) => {
            const ms = hasStore(wd, 'meta') ? tx.objectStore('meta') : null;
            if (!selfEv) { st.put(rec); ms?.put(toPageMetaRow(meta)); }
            for (const k of delKeys) { st.delete(k); ms?.delete(PAGE_META_PREFIX + k); }
            if (ms && tombstones.size) prunedTb = pruneObsoleteTombstones(ms);
          });
        } catch (err) {
          if (track && !had) unboundPageKeys.delete(rec.key);
          if (!delKeys.length && !selfEv) { pageIndex.remove(rec.key); if (prevCopy) pageIndex.upsertMeta(prevCopy); }
          else pageIndexDb = null;
          throw err;
        }
        if (live(ep)) { commitPrunedTombstones(prunedTb); commitL1Write(rec, prep.unbound, prep.promoteL1, evicted, t); committed = true; }
      }, { archiveWrite: prep.rec.tier === 'archive' })) && committed;
    },
    putPages: OfflineCache['putPages'] = async (inputs, po) => {
      if (disposed || !inputs.length) return 0;
      maybeRefreshQuota();
      const ep = epoch, batchSize = Math.max(1, Math.min(128, Math.trunc(po?.batchSize ?? 32)));
      let written = 0;
      for (let off = 0; off < inputs.length && live(ep); off += batchSize) {
        const t = now(), effMax = getEffectiveMaxPagesBytes(), chunk = inputs.slice(off, off + batchSize),
          preps: NonNullable<ReturnType<typeof preparePageWrite>>[] = [];
        for (const raw of chunk) {
          const merged: PutPageInput = {
            ...raw,
            ...(raw.tier === undefined && po?.tier !== undefined ? { tier: po.tier } : {}),
            ...(raw.promoteL1 === undefined && po?.promoteL1 !== undefined ? { promoteL1: po.promoteL1 } : {}),
          };
          const p = preparePageWrite(merged, t, effMax);
          if (p) preps.push(p);
        }
        if (!preps.length) continue;
        const d = await openPartitionDb(ep);
        if (!live(ep)) break;
        const allArch = preps.every((p) => p.rec.tier === 'archive');
        if (!hasStore(d, 'pages')) {
          pageIndexMemReady = true;
          const limits: PageEvictLimits = { maxPages, maxBytes: effMax, maxPerScope: maxPagesPerScope, maxSnaps: maxSnapPages };
          for (const p of preps) {
            pageIndex.upsertMeta(p.meta);
            const ev = pageIndex.evict(limits, p.rec.scopeKey);
            commitL1Write(p.rec, p.unbound, p.promoteL1, ev, t);
            if (!ev.includes(p.rec.key)) written++;
          }
          continue;
        }
        let batchWritten = 0;
        const ok = await runQuotaSafeWrite(ep, 'putPages', async (wd) => {
          if (!hasStore(wd, 'pages') || !(await ensurePageIndex(wd, ep)) || !live(ep)) return;
          const curLimits: PageEvictLimits = { maxPages, maxBytes: getEffectiveMaxPagesBytes(), maxPerScope: maxPagesPerScope, maxSnaps: maxSnapPages },
            puts = new Map<string, { rec: CachedPageRecord; meta: CachedPageMeta; unbound: boolean; promoteL1: boolean }>(),
            evSet = new Set<string>(), prevMap = new Map<string, PageIndexEntry | null>();
          for (const p of preps) {
            const rec = p.unbound && activeSchemaVersion !== null && p.rec.schemaVersion !== activeSchemaVersion
              ? { ...p.rec, schemaVersion: activeSchemaVersion, storeUid: p.rec.storeUid ?? activeStoreUid } : p.rec;
            if (!recordMatchesFence(rec)) continue;
            const meta = toPageMeta(rec);
            if (!prevMap.has(rec.key)) { const pr = pageIndex.get(rec.key); prevMap.set(rec.key, pr ? { ...pr } : null); }
            evSet.delete(rec.key);
            pageIndex.upsertMeta(meta);
            for (const k of pageIndex.evict(curLimits, rec.scopeKey)) evSet.add(k);
            puts.set(rec.key, { rec, meta, unbound: p.unbound, promoteL1: p.promoteL1 });
          }
          const finalPuts = [...puts.values()].filter((x) => !evSet.has(x.rec.key)),
            delKeys = [...evSet].filter((k) => prevMap.get(k) !== null || !puts.has(k));
          let prunedTb: DeletedTombstone[] = [];
          try {
            await rwRun(wd, pageStores(wd), (tx, st) => {
              const ms = hasStore(wd, 'meta') ? tx.objectStore('meta') : null;
              for (const x of finalPuts) { st.put(x.rec); ms?.put(toPageMetaRow(x.meta)); }
              for (const k of delKeys) { st.delete(k); ms?.delete(PAGE_META_PREFIX + k); }
              if (ms && tombstones.size) prunedTb = pruneObsoleteTombstones(ms);
            });
          } catch (err) {
            pageIndexDb = null;
            throw err;
          }
          if (live(ep)) {
            commitPrunedTombstones(prunedTb);
            const evArr = [...evSet];
            for (const k of evArr) { unboundPageKeys.delete(k); dropPageKey(k, false); }
            for (const x of finalPuts) commitL1Write(x.rec, x.unbound, x.promoteL1, [], t);
            batchWritten = finalPuts.length;
          }
        }, { archiveWrite: allArch });
        if (!ok) { if (allArch) break; continue; }
        written += batchWritten;
      }
      return written;
    },
    deletePage = async (key: string): Promise<void> => {
      if (!validKey(key)) return;
      unboundPageKeys.delete(key); dropPageKey(key);
      if (!disposed) {
        const ep = epoch;
        await idb.runWrite(async (wd) => {
          if (live(ep) && hasStore(wd, 'pages')) {
            await rwRun(wd, pageStores(wd), (tx, st) => { st.delete(key); if (hasStore(wd, 'meta')) tx.objectStore('meta').delete(PAGE_META_PREFIX + key); });
          }
        });
      }
    },
    prunePluginManifests = async (keepVersions: readonly string[]): Promise<number> => {
      if (disposed) return 0;
      const uniq: string[] = [];
      for (const v of keepVersions) { const t = v.trim(); if (t) { const i = uniq.indexOf(t); if (i >= 0) uniq.splice(i, 1); uniq.push(t); } }
      const keep = new Set(uniq.slice(-2).map((v) => `snap:mvp_plugins:${v}`)), drop = (k: string) => isVersionedManifestKey(k) && !keep.has(k), ep = epoch;
      let removed = 0;
      for (const k of [...l1Pages.keys()]) if (drop(k)) { dropPageKey(k); removed++; }
      const d = await openPartitionDb(ep);
      if (!live(ep) || !hasStore(d, 'pages')) return removed;
      await idb.runWrite(async (wd) => {
        if (!live(ep) || !hasStore(wd, 'pages')) return;
        await rwRun(wd, pageStores(wd), (tx, st) => {
          const ms = hasStore(wd, 'meta') ? tx.objectStore('meta') : null, q = st.getAllKeys();
          q.onsuccess = () => {
            for (const k of q.result) if (isStr(k) && drop(k)) {
              st.delete(k); ms?.delete(PAGE_META_PREFIX + k);
              if (pageIndex.remove(k) || !pageKeyGen.has(k)) removed++;
              dropPageKey(k, false);
            }
          };
        });
      });
      return removed;
    },
    markPagesStale = async (): Promise<number> => {
      if (disposed) return 0;
      const ep = epoch, sync = new Set<string>(), stampL1 = (k: string) => { const r = l1Pages.get(k); if (r && !r.stale) { l1Pages.set(k, { ...r, stale: true }); bumpKeyGen(k); return true; } return false; };
      for (const [k, r] of [...l1Pages]) if (!r.stale && isStaleMarkTarget(r.kind, k) && stampL1(k)) sync.add(k);
      const d = await openPartitionDb(ep); if (!live(ep)) return 0;
      if (!hasStore(d, 'pages')) { sync.forEach((k) => pageIndex.markStale(k)); return sync.size; }
      await ensurePageIndex(d, ep); if (!live(ep)) return 0;
      const targets = new Set([...sync, ...pageIndex.staleTargets]); if (!targets.size) return 0;
      const done: string[] = [];
      if (hasStore(d, 'meta')) {
        await writeIf(ep, 'meta', (ms) => {
          done.length = 0;
          for (const k of targets) {
            const cur = pageIndex.get(k);
            if (cur && !cur.stale && isStaleMarkTarget(cur.kind, k)) {
              ms.put(toPageMetaRow({ ...cur, stale: true }));
              done.push(k);
            }
          }
        });
      } else {
        await writeIf(ep, 'pages', (st) => {
          done.length = 0;
          for (const k of targets) { const q = st.get(k); q.onsuccess = () => { const r = q.result; if (isValidPageRecord(r) && !r.stale && isStaleMarkTarget(r.kind, r.key)) { st.put({ ...r, stale: true }); done.push(r.key); } }; }
        });
      }
      if (!live(ep)) return 0;
      done.forEach((k) => { pageIndex.markStale(k); stampL1(k); });
      return Math.max(done.length, sync.size);
    },
    stripDeletedNode: OfflineCache['stripDeletedNode'] = async (nodeId, hints) => {
      if (disposed || !nodeId) return 0;
      const ep = epoch, dKey = tasksDetailKey(nodeId), touched = new Set<string>(),
        hintThread = (hints?.threadId ?? '').trim().replace(/^node:/, ''),
        hintChannel = hints?.channel ? (cleanCh(hints.channel) || 'main') : '',
        hintKind = (hints?.kind ?? '').trim().toLowerCase(),
        hintTask = hintKind === 'task' || hintKind === 'tasks',
        hasHints = !!(hintThread || hintChannel || hintTask),
        matchesHint = (k: string, sk: string, kd: CachedPageRecord['kind']): boolean => {
          if (!hasHints) return true;
          const tg = classifyPageTarget(k, sk, kd);
          return (!!hintThread && tg.threadId === hintThread)
            || (!!hintChannel && tg.channel === hintChannel)
            || (hintTask && !!tg.isTask);
        };
      if (l1Pages.has(dKey)) { dropPageKey(dKey, false); touched.add(dKey); }
      for (const [k, r] of [...l1Pages]) if (isNodeBearingKind(r.kind) && matchesHint(k, r.scopeKey, r.kind)) {
        const s = stripNodeFromPagePayload(r.kind, r.payload, nodeId);
        if (s.changed) { const nb = byteLen(s.next); l1Bytes += nb - r.bytes; l1Pages.set(k, { ...r, payload: s.next, bytes: nb }); bumpKeyGen(k); touched.add(k); }
      }
      rcBridgeByL2.get(cache)?.stripDeletedNode?.(nodeId);
      const d = await openPartitionDb(ep); if (!live(ep)) return 0;
      if (!hasStore(d, 'pages')) {
        pageIndex.remove(dKey);
        touched.forEach((k) => { const r = l1Pages.get(k); if (r) pageIndex.updateBytes(k, r.bytes); });
        if (!hasHints && recordTombstone(nodeId, hints?.seq, l1Pages.values())) void markPagesStale();
        return touched.size;
      }
      await ensurePageIndex(d, ep); if (!live(ep)) return 0;
      const hasDet = pageIndex.has(dKey) || touched.has(dKey);
      if (hasHints) {
        const candSet = new Set<string>();
        if (hintThread) pageIndex.byThread.get(hintThread)?.forEach((k) => candSet.add(k));
        if (hintChannel) pageIndex.byChannel.get(hintChannel)?.forEach((k) => candSet.add(k));
        if (hintTask) pageIndex.taskPages.forEach((k) => candSet.add(k));
        candSet.delete(dKey);
        const cands = [...candSet];
        if (!hasDet && !cands.length) return touched.size;
        const upd = new Map<string, CachedPageRecord>(); let rmDet = false;
        await idb.runWrite(async (wd) => {
          if (!live(ep) || !hasStore(wd, 'pages')) return;
          await rwRun(wd, pageStores(wd), (tx, st) => {
            const ms = hasStore(wd, 'meta') ? tx.objectStore('meta') : null;
            upd.clear(); rmDet = hasDet && pageIndex.has(dKey);
            if (hasDet) { st.delete(dKey); ms?.delete(PAGE_META_PREFIX + dKey); }
            for (const k of cands) {
              const q = st.get(k);
              q.onsuccess = () => {
                const r = q.result; if (!isValidPageRecord(r) || !isNodeBearingKind(r.kind)) return;
                const s = stripNodeFromPagePayload(r.kind, r.payload, nodeId);
                if (s.changed) {
                  const nr = applyTombstones({ ...mergePageMeta(r, pageIndex.get(k)), payload: s.next, bytes: byteLen(s.next) });
                  st.put(nr); ms?.put(toPageMetaRow(toPageMeta(nr))); upd.set(k, nr);
                }
              };
            }
          });
        });
        if (!live(ep)) return 0;
        if (hasDet) dropPageKey(dKey);
        if (rmDet) touched.add(dKey);
        upd.forEach((nr, k) => { pageIndex.updateBytes(k, nr.bytes); if (l1Pages.has(k)) { setL1Page(nr); bumpKeyGen(k); } touched.add(k); });
        return touched.size;
      }
      // Unhinted delete: O(1) detail removal + bounded persisted tombstone (0 full-store payload reads).
      const overflow = recordTombstone(nodeId, hints?.seq, pageIndex.entries.values());
      let rmDet = false;
      await idb.runWrite(async (wd) => {
        if (!live(ep)) return;
        const hp = hasStore(wd, 'pages') && hasDet, hm = hasStore(wd, 'meta');
        if (!hp && !hm) return;
        const ns = hp && hm ? ['pages', 'meta'] : hp ? 'pages' : 'meta';
        await rwRun(wd, ns, (tx) => {
          rmDet = hasDet && pageIndex.has(dKey);
          if (hp) tx.objectStore('pages').delete(dKey);
          if (hm) {
            const ms = tx.objectStore('meta');
            if (hasDet) ms.delete(PAGE_META_PREFIX + dKey);
            ms.put(tombstonesRow());
          }
        });
      });
      if (!live(ep)) return 0;
      if (hasDet) dropPageKey(dKey);
      if (rmDet) touched.add(dKey);
      if (overflow) await markPagesStale();
      return touched.size;
    },
    peekBlobMeta: OfflineCache['peekBlobMeta'] = (id) => {
      if (disposed || !BLOB_ID_RE.test(id)) return null;
      const hit = (blobIndexDb ? blobIndex.get(id) : memBlobs.get(id)) ?? pendingBlobWrites.get(id)?.rec;
      return hit ? toBlobMeta(hit) : null;
    },
    hasBlob: OfflineCache['hasBlob'] = async (id) => {
      if (disposed || !BLOB_ID_RE.test(id)) return false;
      if (pendingBlobWrites.has(id)) return true;
      const ep = epoch, d = await openPartitionDb(ep); if (!live(ep)) return false;
      if (!hasStore(d, 'blobs')) return memBlobs.has(id);
      if (blobIndexDb === d) return !!blobIndex.get(id);
      const ks = await ensureBlobKeys(d, ep); if (!live(ep)) return false;
      return blobIndexDb === d ? !!blobIndex.get(id) : ks ? ks.has(id) : (await ensureBlobIndex(d, ep)) && !!blobIndex.get(id);
    },
    getBlobMeta: OfflineCache['getBlobMeta'] = async (id) => {
      if (disposed || !BLOB_ID_RE.test(id)) return null;
      const ep = epoch, d = await openPartitionDb(ep); if (!live(ep)) return null;
      const pend = pendingBlobWrites.get(id)?.rec, wrap = (x?: Pick<CachedBlobMeta, 'id' | 'size' | 'pinned' | 'state' | 'createdAt' | 'touchedAt'>) => x ? toBlobMeta(x) : null;
      if (!hasStore(d, 'blobs')) return wrap(memBlobs.get(id) ?? pend);
      if (blobIndexDb === d) return wrap(blobIndex.get(id) ?? pend);
      if (pend) return wrap(pend);
      const ks = await ensureBlobKeys(d, ep); if (!live(ep)) return null;
      if (blobIndexDb === d) return wrap(blobIndex.get(id));
      return (ks && !ks.has(id)) || !(await ensureBlobIndex(d, ep)) || !live(ep) ? null : wrap(blobIndex.get(id));
    },
    getBlobInternal = async (id: string): Promise<CachedBlobRecord | null> => {
      if (disposed || !isBlobStorageKey(id)) return null;
      const pend = pendingBlobWrites.get(id); if (pend) return pend.rec;
      const ep = epoch, t = now(), d = await openPartitionDb(ep); if (!live(ep)) return null;
      if (!hasStore(d, 'blobs')) {
        const h = memBlobs.get(id); if (!h) return null;
        const out = t - h.touchedAt >= BLOB_TOUCH_THROTTLE_MS ? (memBlobs.set(id, { ...h, touchedAt: t }), memBlobs.get(id)!) : h;
        blobIndex.touch(id, Math.max(t, out.touchedAt)); return out;
      }
      if (blobIndexDb === d && BLOB_THUMB_KEY_RE.test(id) && !blobIndex.get(id)) return null;
      try {
        const raw = await reqP(d.transaction('blobs', 'readonly').objectStore('blobs').get(id));
        if (!live(ep)) return null;
        if (!isObj(raw) || !(raw.data instanceof Blob)) return blobIndex.remove(id), blobKeySet?.delete(id), null;
        const rec = raw as unknown as CachedBlobRecord;
        if (blobIndexDb === d) blobIndex.touch(id, Math.max(t, rec.touchedAt));
        if (t - (lastBlobTouch.get(id) ?? rec.touchedAt) >= BLOB_TOUCH_THROTTLE_MS) { lastBlobTouch.set(id, t); touchIdb(ep, 'blobs', id, t, isObj); }
        return rec;
      } catch { return null; }
    },
    putBlobInternal: OfflineCache['putBlob'] = async (id, data, meta) => {
      if (disposed || !isBlobStorageKey(id)) return false;
      const pinned: 0 | 1 = meta?.pinned === 1 ? 1 : 0, state = meta?.state ?? 'cached', prot = isProtectedBlob({ pinned, state }), isTh = BLOB_THUMB_KEY_RE.test(id);
      if (!prot && ((thumbOnlyBlobs && !isTh) || data.size > maxBlobEntryBytes || !maxBlobs || data.size > (isTh ? maxThumbBlobsBytes : maxBlobsBytes))) return false;
      const ep = epoch, t = now(),
        rec: CachedBlobRecord = { id, mime: normalizeMime(meta?.mime || data.type) || OCTET, filename: meta?.filename ?? id, size: data.size, data, state, pinned, pinRefs: meta?.pinRefs ? [...meta.pinRefs] : [], createdAt: t, touchedAt: t },
        me = blobEntry(rec), d = await openPartitionDb(ep);
      if (!live(ep)) return false;
      if (!hasStore(d, 'blobs')) {
        const ex = memBlobs.get(id);
        if (ex && isProtectedBlob(ex) && !prot) { memBlobs.set(id, { ...ex, touchedAt: t }); blobIndex.touch(id, t); return true; }
        memBlobs.set(id, rec); blobIndex.upsert(me);
        blobIndex.evict(maxBlobs, maxBlobsBytes, maxThumbBlobsBytes).forEach((k) => { memBlobs.delete(k); pendingBlobWrites.delete(k); lastBlobTouch.delete(k); });
        return true;
      }
      let committed = false;
      return (await runQuotaSafeWrite(ep, 'putBlob', async (wd) => {
        if (!hasStore(wd, 'blobs') || !(await ensureBlobIndex(wd, ep)) || !live(ep)) return;
        const cur = blobIndex.get(id);
        if (cur && isProtectedBlob(cur) && !prot) {
          await rwRun(wd, 'blobs', (_, st) => { const q = st.get(id); q.onsuccess = () => { isObj(q.result) && st.put({ ...q.result, touchedAt: t }); }; });
          if (live(ep)) { blobIndex.touch(id, t); lastBlobTouch.set(id, t); committed = true; }
          return;
        }
        const prev = cur ? { ...cur } : null;
        blobIndex.upsert(me);
        const ev = blobIndex.evict(maxBlobs, maxBlobsBytes, maxThumbBlobsBytes), selfEv = ev.includes(id), del = selfEv ? ev.filter((k) => k !== id || !!prev) : ev;
        try { await rwRun(wd, 'blobs', (_, st) => { if (!selfEv) st.put(rec); del.forEach((k) => st.delete(k)); }); }
        catch (err) { if (!del.length && !selfEv) { blobIndex.remove(id); if (prev) blobIndex.upsert(prev); } else { blobIndexDb = null; dropBlobKeySet(); } throw err; }
        if (live(ep)) { ev.forEach((k) => { pendingBlobWrites.delete(k); lastBlobTouch.delete(k); }); if (!selfEv) lastBlobTouch.set(id, t); committed = true; }
      })) && committed;
    },
    checkStagedCap = (ex: BlobIndexEntry | undefined, size: number): void => {
      if ((!ex || !isProtectedBlob(ex)) && (blobIndex.stagedCount + 1 > maxStagedBlobs || blobIndex.stagedBytes + size > maxStagedBlobsBytes)) {
        throw Object.assign(new Error('Offline staged attachment limit reached (64 files / 32 MiB).'), { code: 'E_STAGED_QUOTA' });
      }
    },
    mkStaged = (id: string, data: Blob, so: StageBlobOptions, t: number, cur?: Record<string, unknown> | CachedBlobRecord | null): CachedBlobRecord => {
      const c = cur as Record<string, unknown> | null | undefined, prev = Array.isArray(c?.pinRefs) ? c.pinRefs.filter(isStr) : [];
      return {
        id, mime: normalizeMime(so.mime || data.type || (isStr(c?.mime) ? c.mime : '')) || OCTET,
        filename: so.filename || (isStr(c?.filename) ? c.filename : '') || id, size: data.size, data,
        state: c?.state === 'cached' ? 'cached' : 'staged', pinned: 1, pinRefs: [...new Set([...prev, so.pinRef.trim()])],
        createdAt: typeof c?.createdAt === 'number' ? c.createdAt : t, touchedAt: t,
      };
    },
    stageBlob: OfflineCache['stageBlob'] = async (data, so) => {
      if (!so.pinRef.trim()) throw new Error('stageBlob requires a non-empty pinRef');
      const cap = so.maxBytes ?? maxBlobEntryBytes;
      if (data.size > cap) throw Object.assign(new Error(`Attachment exceeds ${cap} byte limit.`), { code: 'E_BLOB_TOO_LARGE' });
      const ep = epoch, id = await sha256Hex(data), t = now(), d = await openPartitionDb(ep);
      if (!live(ep)) throw Object.assign(new Error('Offline cache was cleared.'), { code: 'E_STORAGE_FAILED' });
      if (!hasStore(d, 'blobs')) {
        checkStagedCap(blobIndex.get(id), data.size);
        const rec = mkStaged(id, data, so, t, memBlobs.get(id));
        memBlobs.set(id, rec); blobIndex.upsert(blobEntry(rec)); return rec;
      }
      let saved: CachedBlobRecord | null = null, capErr: unknown = null;
      const ok = await runQuotaSafeWrite(ep, 'stageBlob', async (wd) => {
        if (!hasStore(wd, 'blobs') || !(await ensureBlobIndex(wd, ep)) || !live(ep)) return;
        capErr = saved = null;
        try { checkStagedCap(blobIndex.get(id), data.size); } catch (e) { capErr = e; return; }
        let cand: CachedBlobRecord | null = null;
        await rwRun(wd, 'blobs', (_, st) => { const q = st.get(id); q.onsuccess = () => st.put(cand = mkStaged(id, data, so, t, isObj(q.result) && isStr(q.result.id) ? q.result : null)); });
        if (live(ep) && cand) blobIndex.upsert(blobEntry(saved = cand));
      });
      if (capErr) throw capErr;
      if (!ok || !saved) throw Object.assign(new Error('Could not save attachment for offline use (storage full).'), { code: 'E_STORAGE_FAILED' });
      lastBlobTouch.set(id, t); return saved;
    },
    addBlobPin: OfflineCache['addBlobPin'] = async (id, pinRef) => {
      const ref = pinRef.trim(); if (disposed || !BLOB_ID_RE.test(id) || !ref) return false;
      const ep = epoch, t = now(), d = await openPartitionDb(ep); if (!live(ep)) return false;
      if (!hasStore(d, 'blobs')) {
        const c = memBlobs.get(id); if (!c) return false;
        const next = { ...c, pinned: 1 as const, pinRefs: [...new Set([...c.pinRefs, ref])], touchedAt: t };
        memBlobs.set(id, next); blobIndex.upsert(blobEntry(next)); return true;
      }
      let meta: BlobIndexEntry | null = null;
      await runQuotaSafeWrite(ep, 'addBlobPin', async (wd) => {
        if (!hasStore(wd, 'blobs')) return;
        meta = null; let m: BlobIndexEntry | null = null;
        await rwRun(wd, 'blobs', (_, st) => {
          const q = st.get(id);
          q.onsuccess = () => {
            const c = q.result; if (!isObj(c) || !isStr(c.id)) return;
            const pinRefs = [...new Set([...(Array.isArray(c.pinRefs) ? c.pinRefs.filter(isStr) : []), ref])];
            st.put({ ...c, pinned: 1, pinRefs, touchedAt: t });
            m = rawBlobEntry(id, c, pinRefs, 1, c.state === 'staged' ? 'staged' : 'cached', t, t);
          };
        });
        meta = m;
      });
      if (meta && live(ep)) { if (blobIndexDb) blobIndex.upsert(meta); const l = activeUrls.get(id); if (l) l.protectedRecord = true; }
      return !!meta;
    },
    releaseBlobPin: OfflineCache['releaseBlobPin'] = async (id, pinRef) => {
      const ref = pinRef.trim(); if (disposed || !BLOB_ID_RE.test(id) || !ref) return;
      const ep = epoch, d = await openPartitionDb(ep); if (!live(ep)) return;
      const setProt = (v: boolean) => { const l = activeUrls.get(id); if (l) l.protectedRecord = v; };
      if (!hasStore(d, 'blobs')) {
        const c = memBlobs.get(id); if (!c) return;
        const pinRefs = c.pinRefs.filter((p) => p !== ref), pinned: 0 | 1 = pinRefs.length ? 1 : 0;
        if (!pinned && c.state === 'staged') { memBlobs.delete(id); blobIndex.remove(id); setProt(false); }
        else { const nx = { ...c, pinRefs, pinned }; memBlobs.set(id, nx); blobIndex.upsert(blobEntry(nx)); }
        return;
      }
      let del = false, meta: BlobIndexEntry | null = null;
      await writeIf(ep, 'blobs', (st) => {
        del = false; meta = null;
        const q = st.get(id);
        q.onsuccess = () => {
          const c = q.result; if (!isObj(c) || !isStr(c.id)) return;
          const pinRefs = (Array.isArray(c.pinRefs) ? c.pinRefs.filter(isStr) : []).filter((p) => p !== ref),
            state = c.state === 'staged' ? 'staged' : 'cached', pinned: 0 | 1 = pinRefs.length ? 1 : 0;
          if (!pinned && state === 'staged') { st.delete(id); del = true; }
          else { st.put({ ...c, pinRefs, pinned }); meta = rawBlobEntry(id, c, pinRefs, pinned, state); }
        };
      });
      if (!live(ep)) return;
      if (del) { blobIndex.remove(id); blobKeySet?.delete(id); lastBlobTouch.delete(id); setProt(false); }
      else if (meta) { if (blobIndexDb) blobIndex.upsert(meta); setProt(isProtectedBlob(meta)); }
    },
    reconcileOutboxBlobPins: OfflineCache['reconcileOutboxBlobPins'] = (entries, saveOpts) => {
      if (!blobIndexDb && blobKeySetDb) dropBlobKeySet();
      if (!memBlobs.size && !blobIndex.entries.size) return;
      const wanted = new Map<string, string[]>(), promote = new Set(saveOpts?.promoteBlobs ?? []);
      for (const e of entries) if (e.status !== 'acked') for (const b of e.blobRefs ?? []) { const a = wanted.get(b); a ? a.push(`op:${e.clientOpId}`) : wanted.set(b, [`op:${e.clientOpId}`]); }
      const step = <T extends { pinRefs: readonly string[]; state: 'cached' | 'staged'; pinned: 0 | 1 }>(id: string, cur: T, rm: () => void, put: (v: T) => void) => {
        const pinRefs = [...new Set([...cur.pinRefs.filter((p) => !p.startsWith('op:')), ...(wanted.get(id) ?? [])])],
          state: 'cached' | 'staged' = promote.has(id) ? 'cached' : cur.state, pinned: 0 | 1 = pinRefs.length ? 1 : 0;
        if (!pinned && state === 'staged') rm();
        else if (pinned !== cur.pinned || state !== cur.state || pinRefs.length !== cur.pinRefs.length || pinRefs.some((p, i) => p !== cur.pinRefs[i])) put({ ...cur, pinRefs, pinned, state });
      };
      for (const [id, c] of [...memBlobs]) step(id, c, () => memBlobs.delete(id), (v) => memBlobs.set(id, v));
      for (const id of new Set([...blobIndex.pinnedEntries.keys(), ...wanted.keys(), ...promote])) {
        const c = blobIndex.get(id); if (c) step(id, c, () => blobIndex.remove(id), (v) => blobIndex.upsert(v));
      }
    },
    getDraft: OfflineCache['getDraft'] = async <T = JsonValue>(key: string) => {
      if (disposed || !validKey(key)) return null;
      const ep = epoch, d = await openPartitionDb(ep); if (!live(ep)) return null;
      if (hasStore(d, 'drafts')) try { const r = await reqP(d.transaction('drafts', 'readonly').objectStore('drafts').get(key)); if (isObj(r) && 'value' in r) return r.value as T; } catch {}
      return (memDrafts.get(key) as T | undefined) ?? null;
    },
    putDraft: OfflineCache['putDraft'] = async (key, value) => {
      if (disposed || !validKey(key)) return;
      const ep = epoch, d = await openPartitionDb(ep); if (!live(ep)) return;
      if (!hasStore(d, 'drafts')) { memDrafts.set(key, value); return; }
      const t = now(), ok = await runQuotaSafeWrite(ep, 'putDraft', async (wd) => { if (hasStore(wd, 'drafts')) await rwRun(wd, 'drafts', (_, st) => st.put({ key, value, updatedAt: t })); });
      if (live(ep)) ok ? (memDrafts.delete(key), opts.onDurableWrite?.()) : memDrafts.set(key, value);
    },
    deleteDraft: OfflineCache['deleteDraft'] = async (key) => {
      if (!validKey(key)) return;
      memDrafts.delete(key); if (!disposed) await writeIf(epoch, 'drafts', (st) => st.delete(key));
    },
    listDrafts: OfflineCache['listDrafts'] = async () => {
      const out = Object.create(null) as Record<string, JsonValue>; if (disposed) return out;
      const ep = epoch, d = await openPartitionDb(ep); if (!live(ep)) return out;
      if (hasStore(d, 'drafts')) try { for (const r of await roScan(d, 'drafts')) if (isObj(r) && isStr(r.key) && validKey(r.key) && 'value' in r) out[r.key] = r.value as JsonValue; } catch {}
      memDrafts.forEach((v, k) => { out[k] = v; }); return out;
    },
    replaceDrafts: OfflineCache['replaceDrafts'] = async (entries, ro) => {
      if (disposed) return;
      const keep = new Set(ro?.preserveKeys ?? []), ep = epoch, d = await openPartitionDb(ep); if (!live(ep)) return;
      const trimMem = () => { for (const k of [...memDrafts.keys()]) if (!keep.has(k)) memDrafts.delete(k); },
        applyMem = () => { trimMem(); for (const [k, v] of Object.entries(entries)) if (validKey(k) && !keep.has(k)) memDrafts.set(k, v); };
      if (!hasStore(d, 'drafts')) return applyMem();
      const t = now(), ok = await runQuotaSafeWrite(ep, 'replaceDrafts', async (wd) => {
        if (!hasStore(wd, 'drafts')) return;
        await rwRun(wd, 'drafts', (_, st) => {
          const q = st.getAllKeys();
          q.onsuccess = () => {
            for (const k of q.result) if (isStr(k) && !keep.has(k) && !Object.hasOwn(entries, k)) st.delete(k);
            for (const [k, v] of Object.entries(entries)) if (validKey(k) && !keep.has(k)) st.put({ key: k, value: v, updatedAt: t });
          };
        });
      });
      if (live(ep)) ok ? (trimMem(), Object.keys(entries).length && opts.onDurableWrite?.()) : applyMem();
    },
    attachLease = (key: string, held: ActiveBlobUrlEntry, ao?: AcquireBlobUrlOptions): BlobUrlLease => {
      const sig = ao?.signal,
        release = (): void => {
          if (h.released) return;
          h.released = true; sig?.removeEventListener('abort', release); if (held.revoked) return;
          held.leases.delete(h); held.refs--;
          if (h.visible) { h.visible = false; held.visibleLeases--; }
          if (h.pinned) held.pinnedLeases--;
          if (held.refs <= 0) revokeEntry(key, held);
        },
        h: ActiveBlobLeaseHandle = { visible: ao?.visible === true, pinned: ao?.pinned === true, element: ao?.element ?? ao?.target ?? null, signal: sig, onRevoke: ao?.onRevoke, onAbort: release, released: false };
      held.leases.add(h); held.refs++; if (h.visible) held.visibleLeases++; if (h.pinned) held.pinnedLeases++;
      sig?.aborted ? release() : sig?.addEventListener('abort', release, { once: true });
      return {
        url: held.url, mime: held.mime, safeInline: held.safeInline, size: held.size, filename: held.filename,
        get revoked() { return held.revoked; },
        setVisible(v) { const n = !!v; if (!h.released && !held.revoked && n !== h.visible) { h.visible = n; held.visibleLeases += n ? 1 : -1; } },
        release,
      };
    },
    makeLease = (key: string, rec: CachedBlobRecord, ao?: AcquireBlobUrlOptions): BlobUrlLease => {
      let e = activeUrls.get(key);
      if (!e) {
        const p = parseBlobStorageKey(key), mime = normalizeMime(rec.mime || rec.data.type) || OCTET, safeInline = SAFE_INLINE_IMAGE_MIMES.has(mime), outMime = safeInline ? mime : OCTET;
        e = {
          blobId: p.blobId, ...(p.thumbWidth !== undefined ? { thumbWidth: p.thumbWidth } : {}),
          url: mkUrl(safeInline && rec.data.type === mime ? rec.data : new Blob([rec.data], { type: outMime })),
          mime: outMime, safeInline, size: rec.size, filename: rec.filename,
          protectedRecord: p.thumbWidth === undefined && isProtectedBlob(rec), refs: 0, visibleLeases: 0, pinnedLeases: 0, revoked: false, leases: new Set(),
        };
        activeUrls.set(key, e);
      } else e.protectedRecord = e.thumbWidth === undefined && isProtectedBlob(rec);
      return attachLease(key, e, ao);
    },
    wipeRemoteStoresBounded = (incPinned: boolean, incBlobs: boolean, pbOnly = false): Promise<void> =>
      raceTimeout((async () => {
        if (!pbOnly) {
          await idb.clearRemoteCache(incBlobs, incPinned);
          return;
        }
        await idb.runWrite(async (wd) => {
          const wp = hasStore(wd, 'pages'), wb = incBlobs && hasStore(wd, 'blobs'), hm = hasStore(wd, 'meta');
          if (!wp && !wb) return;
          const up: string[] = [], pmDrop: string[] = [];
          let hasDt = false;
          if (wp && !incPinned) {
            const snap = await readPageMetaSnapshot(wd);
            hasDt = snap.dtRow != null;
            pmDrop.push(...snap.orphans);
            if (snap.inSync) {
              for (const m of snap.pmMap.values()) if (m.pinned !== 1) up.push(m.key);
            } else {
              const seen = new Set<string>();
              await streamStoreRecords(wd.transaction('pages', 'readonly').objectStore('pages'), (x) => {
                if (isObj(x) && isStr(x.key)) { seen.add(x.key); if (x.pinned !== 1) up.push(x.key); }
              });
              for (const k of snap.pmMap.keys()) if (!seen.has(k)) pmDrop.push(k);
            }
          }
          const ub: string[] = [];
          if (wb) {
            await streamStoreRecords(wd.transaction('blobs', 'readonly').objectStore('blobs'), (x) => {
              if (isObj(x) && isStr(x.id) && x.pinned !== 1 && x.state !== 'staged') ub.push(x.id);
            });
          }
          const needM = hm && wp && (incPinned || up.length > 0 || pmDrop.length > 0 || hasDt),
            ns = [...(wp && (incPinned || up.length) ? ['pages'] : []), ...(needM ? ['meta'] : []), ...(wb && ub.length ? ['blobs'] : [])];
          if (!ns.length) return;
          await rwRun(wd, ns, (tx) => {
            if (ns.includes('pages')) { const ps = tx.objectStore('pages'); incPinned ? ps.clear() : up.forEach((k) => ps.delete(k)); }
            if (needM) {
              const ms = tx.objectStore('meta');
              ms.delete(DELETED_TOMBSTONES_META_KEY);
              if (incPinned) {
                const q = ms.getAllKeys?.();
                if (q) q.onsuccess = () => { for (const k of q.result) if (isStr(k) && k.startsWith(PAGE_META_PREFIX)) ms.delete(k); };
              } else {
                up.forEach((k) => ms.delete(PAGE_META_PREFIX + k));
                pmDrop.forEach((k) => ms.delete(PAGE_META_PREFIX + k));
              }
            }
            if (ns.includes('blobs')) { const bs = tx.objectStore('blobs'); ub.forEach((k) => bs.delete(k)); }
          });
        });
      })(), REMOTE_WIPE_TIMEOUT_MS),
    clearRemoteCache: OfflineCache['clearRemoteCache'] = async (co) => {
      const ip = co?.includePinnedPages === true, ib = co?.includeBlobs !== false;
      clearRemoteMemorySync(ip, ib); if (!disposed) await wipeRemoteStoresBounded(ip, ib);
    },
    handleAuthRequired: OfflineCache['handleAuthRequired'] = async () => {
      clearRemoteMemorySync(true, true); emitCachePurge({ dbName: partition.dbName, instanceId: partition.instanceId });
      if (!disposed) await wipeRemoteStoresBounded(true, true);
    },
    syncStoreFence: OfflineCache['syncStoreFence'] = async (fence) => {
      let storeChg = false, schemaChg = false;
      const prevSchema = activeSchemaVersion, pbOnly = fence.pagesAndBlobsOnly === true,
        anyPage = (fn: (r: { pinned?: 0 | 1; storeUid: string | null; schemaVersion: number }) => boolean) =>
          [...l1Pages.values()].some(fn) || [...pageIndex.entries.values()].some(fn);
      if (fence.storeUid != null) {
        storeChg = activeStoreUid !== null ? activeStoreUid !== fence.storeUid : anyPage((r) => r.storeUid !== null && r.storeUid !== fence.storeUid);
        activeStoreUid = fence.storeUid;
      }
      const nextSchema = posInt(fence.schemaVersion),
        adopt = !storeChg && fence.adoptUnboundPages === true && nextSchema !== null && (prevSchema === null || prevSchema === nextSchema)
          ? new Set(prevSchema === null ? unboundPageKeys : []) : null;
      if (nextSchema !== null) {
        unboundPageKeys.clear();
        schemaChg = prevSchema !== null ? prevSchema !== nextSchema : !adopt && anyPage((r) => r.pinned !== 1 && r.schemaVersion !== nextSchema);
        activeSchemaVersion = nextSchema;
      }
      if (adopt && nextSchema !== null) {
        const uid = activeStoreUid; let wiped = false;
        const step = <T extends { pinned?: 0 | 1; schemaVersion: number; storeUid: string | null }>(k: string, r: T): T | null | false =>
          r.pinned === 1 ? false : r.schemaVersion === nextSchema ? (uid !== null && r.storeUid === null ? { ...r, storeUid: uid } : false)
            : adopt.has(k) ? { ...r, schemaVersion: nextSchema, storeUid: r.storeUid ?? uid } : null;
        for (const [k, r] of [...l1Pages]) { const nx = step(k, r); if (nx === null) { dropPageKey(k); wiped = true; } else if (nx) { l1Pages.set(k, nx); if (r.schemaVersion !== nextSchema) bumpKeyGen(k); } }
        for (const [k, r] of [...pageIndex.entries]) { const nx = step(k, r); if (nx === null) { pageIndex.remove(k); bumpKeyGen(k); wiped = true; } else if (nx) { r.schemaVersion = nx.schemaVersion; r.storeUid = nx.storeUid; } }
        if (disposed) return wiped;
        const ep = epoch;
        await raceTimeout(idb.runWrite(async (wd) => {
          if (!live(ep)) return;
          const hm = hasStore(wd, 'meta');
          if (!pbOnly) {
            const cs = ['records', 'boot_snapshot'].filter((n) => hasStore(wd, n));
            const ns = [...cs, ...(hm ? ['meta'] : [])];
            if (ns.length) await rwRun(wd, ns, (tx) => {
              cs.forEach((n) => tx.objectStore(n).clear());
              if (hm) { const ms = tx.objectStore('meta'); ms.delete('m'); ms.delete(DELETED_TOMBSTONES_META_KEY); }
            });
          }
          if (!live(ep) || !hasStore(wd, 'pages')) return;
          const snap = await readPageMetaSnapshot(wd);
          if (!live(ep)) return;
          if (snap.inSync) {
            const putMeta: CachedPageMeta[] = [], drop: string[] = [];
            for (const m of snap.pmMap.values()) if (m.pinned !== 1) {
              if (uid !== null && m.storeUid !== null && m.storeUid !== uid) { drop.push(m.key); continue; }
              const nx = step(m.key, m); if (nx === null) drop.push(m.key); else if (nx) putMeta.push(nx);
            }
            if (!putMeta.length && !drop.length) return;
            const ns = drop.length ? ['pages', 'meta'] : 'meta';
            await rwRun(wd, ns, (tx) => {
              const ms = tx.objectStore('meta'), ps = drop.length ? tx.objectStore('pages') : null;
              putMeta.forEach((m) => ms.put(toPageMetaRow(m)));
              drop.forEach((k) => { ps?.delete(k); ms.delete(PAGE_META_PREFIX + k); });
            });
            if (drop.length) { wiped = true; if (live(ep)) drop.forEach((k) => dropPageKey(k)); }
            return;
          }
          const put: CachedPageRecord[] = [], drop: string[] = [];
          await streamStoreRecords(wd.transaction('pages', 'readonly').objectStore('pages'), (r) => {
            if (!isValidPageRecord(r) || r.pinned === 1) return;
            const mr = mergePageMeta(r, snap.pmMap.get(r.key));
            if (uid !== null && mr.storeUid !== null && mr.storeUid !== uid) { drop.push(r.key); return; }
            const nx = step(r.key, mr); if (nx === null) drop.push(r.key); else if (nx) put.push(nx);
          });
          if (!live(ep) || (!put.length && !drop.length)) return;
          await rwRun(wd, pageStores(wd), (tx, ps) => {
            const ms = hm ? tx.objectStore('meta') : null;
            put.forEach((r) => { ps.put(r); ms?.put(toPageMetaRow(toPageMeta(r))); });
            drop.forEach((k) => { ps.delete(k); ms?.delete(PAGE_META_PREFIX + k); });
          });
          if (drop.length) { wiped = true; if (live(ep)) drop.forEach((k) => dropPageKey(k)); }
        }), REMOTE_WIPE_TIMEOUT_MS);
        return wiped;
      }
      if (!storeChg && !schemaChg) return false;
      clearRemoteMemorySync(false, storeChg);
      if (!disposed) await wipeRemoteStoresBounded(false, storeChg, pbOnly);
      return true;
    },
    checkBlobEp = (se: number, ao?: AcquireBlobUrlOptions): void => {
      if (disposed || se !== blobEpoch || ao?.signal?.aborted) throw new DOMException('Aborted', 'AbortError');
    },
    leaseCached = async (key: string, se: number, ao?: AcquireBlobUrlOptions): Promise<BlobUrlLease | null> => {
      const l = activeUrls.get(key);
      if (l && !l.revoked) { blobIndex.touch(key, now()); return attachLease(key, l, ao); }
      const c = await getBlobInternal(key); checkBlobEp(se, ao);
      return c ? makeLease(key, c, ao) : null;
    },
    acquireBlobUrl: OfflineCache['acquireBlobUrl'] = async (blobId, ao) => {
      if (!BLOB_ID_RE.test(blobId)) throw new Error('Invalid blob id');
      const tw = normalizeBlobThumbWidth(ao?.thumbWidth);
      if (ao?.storeId !== undefined && ao.storeId.trim() !== partition.storeId) throw new Error('OfflineCache storeId partition mismatch');
      const se = blobEpoch; checkBlobEp(se, ao);
      const key = tw !== undefined ? blobThumbKey(blobId, tw) : blobId, hit = await leaseCached(key, se, ao);
      if (hit) return hit;
      const off = ao?.cacheOnly === true || !isOnline() || !opts.client;
      if (tw !== undefined) {
        const fm = await getBlobMeta(blobId); checkBlobEp(se, ao);
        if (fm?.state === 'staged' || (off && fm)) { const fb = await leaseCached(blobId, se, ao); if (fb) return fb; }
      }
      if (off) throw makeOfflineUncachedError();
      let pending = inflightBlobs.get(key);
      if (!pending) {
        const qs = new URLSearchParams({ ...(tw !== undefined ? { w: String(tw) } : {}), ...(partition.storeId !== 'default' ? { store_id: partition.storeId } : {}) }).toString();
        const p = (async (): Promise<CachedBlobRecord> => {
          let res: Response;
          try { res = await opts.client!.fetch(qs ? `/api/blobs/${blobId}?${qs}` : `/api/blobs/${blobId}`, { method: 'GET', ...(tw !== undefined ? { cache: 'no-cache' } : {}), ...(ao?.priority ? { priority: ao.priority } : {}) }); }
          catch (e) { if (!isOnline() || e instanceof TypeError) throw makeOfflineUncachedError(); throw e; }
          if (!res.ok) { if (res.status === 401) await handleAuthRequired(); throw Object.assign(new Error(`Blob fetch failed (${res.status})`), { status: res.status }); }
          const mime = normalizeMime(res.headers.get('content-type')) || OCTET, data = await res.blob(), t = now(),
            rec: CachedBlobRecord = { id: key, mime, filename: ao?.filename ?? blobId, size: data.size, data, state: 'cached', pinned: 0, pinRefs: [], createdAt: t, touchedAt: t };
          if (!disposed && se === blobEpoch && maxBlobs > 0 && data.size <= maxBlobEntryBytes && data.size <= (tw !== undefined ? maxThumbBlobsBytes : maxBlobsBytes) && (!thumbOnlyBlobs || tw !== undefined) && (tw === undefined || SAFE_INLINE_IMAGE_MIMES.has(mime))) {
            const slot = { rec, done: Promise.resolve(false) }; pendingBlobWrites.set(key, slot);
            slot.done = putBlobInternal(key, data, { mime, filename: rec.filename, state: 'cached', pinned: 0 }).catch(() => false).finally(() => { if (pendingBlobWrites.get(key) === slot) pendingBlobWrites.delete(key); });
          }
          return rec;
        })().finally(() => { if (inflightBlobs.get(key) === p) inflightBlobs.delete(key); });
        inflightBlobs.set(key, pending = p);
      }
      try { const rec = await pending; checkBlobEp(se, ao); return makeLease(key, rec, ao); }
      catch (err) {
        if (tw !== undefined && !disposed && se === blobEpoch && !ao?.signal?.aborted) {
          const b = err as { code?: unknown; status?: unknown } | null, st = typeof b?.status === 'number' ? b.status : 0,
            fbSt = [400, 415, 422, 500, 501, 502, 503].includes(st);
          if (fbSt || b?.code === 'E_OFFLINE_UNCACHED') {
            const fb = await leaseCached(blobId, se, ao); if (fb) return fb;
            if (fbSt) { const { thumbWidth: _, ...rest } = ao ?? {}; void _; return acquireBlobUrl(blobId, rest); }
          }
        }
        throw err;
      }
    },
    ensureRestoreObserver = (doc: BlobUrlDocumentLike | null): BlobUrlObserverLike | null => {
      const raw = doc?.defaultView?.IntersectionObserver ?? (globalThis as { IntersectionObserver?: unknown }).IntersectionObserver;
      if (typeof raw !== 'function') return null;
      if (restoreObserver && restoreObserverCtor === raw) return restoreObserver;
      if (restoreObserver) clearPendingBlobRestores();
      try {
        const okEl = (el: BlobUrlElementLike, i: PendingBlobRestore) => live(i.epoch) && !i.signal?.aborted && el.isConnected !== false && readElementSrc(el) === '';
        restoreObserver = new (raw as BlobUrlObserverCtor)((es) => {
          for (const it of es) if (it.isIntersecting) {
            const el = it.target, info = pendingRestore.get(el); if (!info) continue;
            untrackRestore(el); if (!okEl(el, info)) continue;
            void acquireBlobUrl(info.blobId, { ...(info.signal ? { signal: info.signal } : {}), ...(info.thumbWidth !== undefined ? { thumbWidth: info.thumbWidth } : {}), element: el }).then((lease) => {
              if (!okEl(el, info) || !lease.safeInline) return lease.release();
              el.src = lease.url; if (readElementSrc(el) !== lease.url) el.setAttribute?.('src', lease.url);
            }, () => {});
          }
        });
        restoreObserverCtor = raw as BlobUrlObserverCtor; return restoreObserver;
      } catch { return restoreObserver = restoreObserverCtor = null; }
    },
    revokeOffscreenBlobUrls: OfflineCache['revokeOffscreenBlobUrls'] = (ro) => {
      for (const el of [...pendingRestore.keys()]) if (el.isConnected === false) untrackRestore(el);
      if (disposed || !activeUrls.size) return 0;
      const doc = ro && 'document' in ro ? (ro.document ?? null) : ('document' in opts ? (opts.document ?? null) : defaultBlobDocument()),
        vp = resolveBlobViewport(doc, ro?.viewport), urls = new Set([...activeUrls.values()].map((e) => e.url)),
        domVis = new Set<string>(), domEls = new Map<string, BlobUrlElementLike[]>();
      if (doc) safeRun(() => {
        for (const el of doc.querySelectorAll(BLOB_URL_DOM_SELECTOR)) {
          let vis: boolean | undefined;
          for (const u of collectElementBlobUrls(el)) if (urls.has(u)) {
            const a = domEls.get(u); a ? a.push(el) : domEls.set(u, [el]);
            if (!domVis.has(u) && (vis ??= isBlobElementVisible(el, vp))) domVis.add(u);
          }
        }
      });
      let revoked = 0; const ep = epoch;
      for (const [key, e] of [...activeUrls]) {
        if (isActiveBlobProtected(key, e) || e.pinnedLeases > 0) continue;
        if (e.refs > 0 && (e.visibleLeases > 0 || ro?.visibleBlobIds?.has(e.blobId) || ro?.visibleUrls?.has(e.url) || domVis.has(e.url) ||
            [...e.leases].some((h) => h.element && isBlobElementVisible(h.element, vp)) ||
            ro?.isVisible?.(e.blobId, e.url) === true || opts.isBlobUrlVisible?.(e.blobId, e.url) === true)) continue;
        const hs = [...e.leases], imgs = new Set<BlobUrlElementLike>();
        if (e.safeInline) for (const el of [...(domEls.get(e.url) ?? []), ...hs.map((h) => h.element)]) {
          if (el && el.isConnected !== false && el.tagName?.toUpperCase() === 'IMG' && (readElementSrc(el) === e.url || el.src === e.url)) imgs.add(el);
        }
        if (!revokeEntry(key, e)) continue;
        revoked++;
        const obs = imgs.size && live(ep) ? ensureRestoreObserver(doc) : null;
        if (obs) {
          const fbSig = hs.find((h) => h.signal && !h.signal.aborted)?.signal;
          for (const el of imgs) if (el.isConnected !== false && (readElementSrc(el) === e.url || el.src === e.url)) {
            const signal = hs.find((h) => h.element === el && h.signal && !h.signal.aborted)?.signal ?? fbSig;
            typeof el.removeAttribute === 'function' ? el.removeAttribute('src') : (el.src = '');
            untrackRestore(el);
            const onAbort = signal ? () => untrackRestore(el) : undefined;
            if (onAbort) signal!.addEventListener('abort', onAbort, { once: true });
            pendingRestore.set(el, { blobId: e.blobId, ...(e.thumbWidth !== undefined ? { thumbWidth: e.thumbWidth } : {}), epoch: ep, signal, onAbort });
            try { obs.observe(el); } catch { untrackRestore(el); }
          }
        }
      }
      return revoked;
    },
    clearDraftsAndStagedBlobs: OfflineCache['clearDraftsAndStagedBlobs'] = async (co) => {
      const keep = co?.keepBlobIds, dropB = (id: string) => { blobIndex.remove(id); lastBlobTouch.delete(id); revokeBlobUrl(id); };
      memDrafts.clear();
      for (const [id, b] of [...memBlobs]) if (!keep?.has(id) && isProtectedBlob(b)) {
        if (b.state === 'staged') { memBlobs.delete(id); dropB(id); }
        else { const nx = { ...b, pinned: 0 as const, pinRefs: [] }; memBlobs.set(id, nx); blobIndex.upsert(blobEntry(nx)); }
      }
      if (disposed) return;
      const ep = epoch;
      await idb.runWrite(async (wd) => {
        if (!live(ep)) return;
        const hd = hasStore(wd, 'drafts'), hb = hasStore(wd, 'blobs'); if (!hd && !hb) return;
        let ids: string[] = [];
        if (hb) { await ensureBlobIndex(wd, ep); if (!live(ep)) return; ids = [...blobIndex.entries.values()].filter((b) => !keep?.has(b.id) && isProtectedBlob(b)).map((b) => b.id); }
        const ns = [...(hd ? ['drafts'] : []), ...(ids.length ? ['blobs'] : [])]; if (!ns.length) return;
        const del: string[] = [], dem: string[] = [];
        await rwRun(wd, ns, (tx) => {
          if (hd) tx.objectStore('drafts').clear();
          if (ids.length) {
            const bs = tx.objectStore('blobs');
            for (const id of ids) { const q = bs.get(id); q.onsuccess = () => { const r = q.result; if (!isObj(r) || !isStr(r.id) || keep?.has(r.id)) return; r.state === 'staged' ? (bs.delete(id), del.push(id)) : r.pinned === 1 && (bs.put({ ...r, pinned: 0, pinRefs: [] }), dem.push(id)); }; }
          }
        });
        if (!live(ep)) return;
        del.forEach(dropB); dem.forEach((id) => { const c = blobIndex.get(id); if (c) blobIndex.upsert({ ...c, pinned: 0, pinRefs: [] }); });
      });
    },
    stats = async (): Promise<OfflineCacheStats> => {
      const ep = epoch, [base, d] = [await idb.stats(), await openPartitionDb(ep)];
      let db = 0; memDrafts.forEach((v) => { db += byteLen(v); });
      const idxP = !d || pageIndexDb === d, idxB = !d || blobIndexDb === d;
      return {
        ...base,
        pages: idxP ? { count: pageIndex.totalCount, bytes: pageIndex.totalBytes } : base.pages,
        cachedBlobs: idxB ? { count: blobIndex.unpinnedCount, bytes: blobIndex.unpinnedBytes } : base.cachedBlobs,
        stagedBlobs: idxB ? { count: blobIndex.stagedCount, bytes: blobIndex.stagedBytes } : base.stagedBlobs,
        drafts: d ? (memDrafts.size ? { count: base.drafts.count + memDrafts.size, bytes: base.drafts.bytes + db } : base.drafts) : { count: memDrafts.size, bytes: db },
      };
    },
    unsubPurge = onCrossTabPurge((t) => { if (matchesPurgeTarget(t, partition)) { clearRemoteMemorySync(true, true); resetIdxPtrs(); inflightBlobs.clear(); revokeAllBlobUrls(); } }),
    unsubCache = subscribeCachePurge((m) => { if (m.dbName === partition.dbName) clearRemoteMemorySync(true, true); });

  let warnRef: WeakRef<MemoryWarningTarget> | null = null, prewarmP: Promise<number> | null = null, prewarmedEp = -1;
  const prewarmL1: NonNullable<OfflineCache['prewarmL1']> = async (po) => {
    if (disposed || po?.signal?.aborted || prewarmedEp === epoch) return 0;
    if (prewarmP) return prewarmP;
    const ep = epoch, g0 = new Map(pageKeyGen);
    const run = (async (): Promise<number> => {
      const d = await openPartitionDb(ep);
      if (!live(ep) || po?.signal?.aborted || !hasStore(d, 'pages')) return 0;
      if (!(await ensurePageIndex(d, ep)) || !live(ep) || po?.signal?.aborted) return 0;
      const capN = Math.min(maxL1Pages, nn(po?.maxEntries ?? 64)), capB = Math.min(maxL1PagesBytes, nn(po?.maxBytes ?? Math.floor(maxL1PagesBytes * 0.75)));
      if (!capN || !capB) return 0;
      const pOf = (r: PageIndexEntry) => (r.tier === 'archive' ? 4 : 0) + (r.kind === 'snap' && !isVersionedManifestKey(r.key) ? 0 : r.kind === 'read_cache' ? 1 : r.key.endsWith(':chead') ? 2 : 3);
      const ranked = [...pageIndex.entries.values()]
        .filter((x) => x.kind !== 'boot_snapshot' && recordMatchesFence(x) && (pageKeyGen.get(x.key) ?? 0) === (g0.get(x.key) ?? 0))
        .sort((a, b) => pOf(a) - pOf(b) || b.touchedAt - a.touchedAt || b.fetchedAt - a.fetchedAt);
      const br = rcBridgeByL2.get(cache);
      let hasRc = false, planL1Bytes = l1Bytes, planL1Count = l1Pages.size;
      const picks: PageIndexEntry[] = [];
      for (const m of ranked) {
        if (picks.length >= capN) break;
        if (m.kind === 'read_cache') { hasRc = true; if (br) picks.push(m); continue; }
        if (l1Pages.has(m.key) || (m.pinned !== 1 && (planL1Bytes + m.bytes > capB || planL1Count >= maxL1Pages))) continue;
        picks.push(m);
        planL1Bytes += m.bytes;
        planL1Count++;
      }
      if (!picks.length) {
        if (live(ep) && !po?.signal?.aborted && po?.maxEntries === undefined && po?.maxBytes === undefined && (br || !hasRc)) prewarmedEp = ep;
        return 0;
      }
      const fetched = await (async (): Promise<Array<readonly [PageIndexEntry, unknown]>> => {
        try {
          const ps = d.transaction('pages', 'readonly').objectStore('pages');
          return await Promise.all(picks.map((m) => reqP(ps.get(m.key)).then((v) => [m, v] as const, () => [m, null] as const)));
        } catch { return []; }
      })();
      if (!live(ep) || po?.signal?.aborted) return 0;
      let n = 0, rn = 0, t0 = now();
      for (const [m, raw] of fetched) {
        if (!live(ep) || po?.signal?.aborted) break;
        if ((n + rn) > 0 && now() - t0 >= MAX_P2_CHECKPOINT_SLICE_MS) {
          await new Promise<void>((res) => setTimeout(res, 0));
          if (!live(ep) || po?.signal?.aborted) break;
          t0 = now();
        }
        if (!isValidPageRecord(raw) || (pageKeyGen.get(raw.key) ?? 0) !== (g0.get(raw.key) ?? 0)) continue;
        const r = applyTombstones(mergePageMeta(raw, m));
        if (!recordMatchesFence(r)) continue;
        if (r.kind === 'read_cache') { if (br && n + rn < capN) { br.hydrateRecord(partition.storeId, r); rn++; } continue; }
        if (n + rn >= capN || l1Pages.has(r.key) || (r.pinned !== 1 && (l1Bytes + r.bytes > capB || l1Pages.size >= maxL1Pages))) continue;
        setL1Page(r);
        n++;
      }
      if (live(ep) && !po?.signal?.aborted && po?.maxEntries === undefined && po?.maxBytes === undefined && (br || !hasRc)) prewarmedEp = ep;
      return n + rn;
    })().finally(() => { if (prewarmP === run) prewarmP = null; });
    return prewarmP = run;
  };
  const dispose = (): void => {
    if (disposed) return;
    disposed = true; if (warnRef) { memoryWarningTargets.delete(warnRef); warnRef = null; }
    unsubPurge(); unsubCache(); opts.signal?.removeEventListener('abort', dispose); clearMemory();
  };
  opts.signal?.aborted ? dispose() : opts.signal?.addEventListener('abort', dispose, { once: true });
  const cache: OfflineCache = {
    partition, get l1Bytes() { return l1Bytes; }, maxL1PagesBytes, maxPagesBytes,
    get effectiveMaxPagesBytes() { return getEffectiveMaxPagesBytes(); },
    get quotaPressured() { return quotaPressured; },
    maxBlobsBytes, maxThumbBlobsBytes,
    get storageDegraded() { return localDegraded || idb.degraded; },
    archiveHeadroomOk, refreshStorageQuota,
    peekPage, prewarmL1,
    peekReadCache: <T = JsonValue>(u: string) => disposed ? null : (rcBridgeByL2.get(cache)?.peek<T>(u) ?? null),
    getReadCache: <T = JsonValue>(u: string) => disposed ? Promise.resolve(null) : (rcBridgeByL2.get(cache)?.getReadCache<T>(u) ?? Promise.resolve(null)),
    isUrlFresh: (u) => !disposed && !!rcBridgeByL2.get(cache)?.peek(u)?.fresh,
    getPage, putPage, putPages, deletePage, prunePluginManifests, markPagesStale, stripDeletedNode,
    peekBlobMeta, hasBlob, getBlobMeta,
    getBlob: async (id) => BLOB_ID_RE.test(id) ? getBlobInternal(id) : null,
    putBlob: async (id, data, m) => BLOB_ID_RE.test(id) ? putBlobInternal(id, data, m) : false,
    stageBlob, addBlobPin, releaseBlobPin, reconcileOutboxBlobPins,
    getDraft, putDraft, deleteDraft, listDrafts, replaceDrafts,
    acquireBlobUrl, revokeOffscreenBlobUrls,
    handleMemoryWarning: (ro) => disposed ? 0 : ((n) => (safeRun(opts.onMemoryWarning), n))(revokeOffscreenBlobUrls(ro)),
    revokeAllBlobUrls: () => revokeAllBlobUrls(), clearMemory, clearRemoteCache, handleAuthRequired, syncStoreFence,
    clearDraftsAndStagedBlobs, stats, dispose,
  };
  if (!disposed) memoryWarningTargets.add(warnRef = new WeakRef(cache));
  return cache;
}

const deleteIdbBounded = (f: IDBFactory, name: string) => new Promise<void>((res) => {
  const t = setTimeout(res, 150), done = () => { clearTimeout(t); res(); };
  try { const q = f.deleteDatabase(name); q.onsuccess = q.onerror = done; q.onblocked = () => setTimeout(done, 30); } catch { done(); }
});

function convertLegacyOutboxRecord(raw: unknown, storeId: string): OutboxEntry | null {
  if (!isObj(raw) || !isStr(raw.body) || !isObj(raw.target)) return null;
  const clientOpId = isStr(raw.clientOpId) ? raw.clientOpId.trim() : '', rt = raw.target, tid = isStr(rt.threadId) ? rt.threadId.trim() : '';
  if (!CLIENT_OP_ID_RE.test(clientOpId)) return null;
  const target: JsonObject | null = rt.kind === 'omni' ? { kind: 'omni' } : rt.kind === 'thread' && tid ? { kind: 'thread', threadId: tid, shortId: isStr(rt.shortId) && rt.shortId || tid.slice(0, 8) } : null;
  if (!target) return null;
  const attachments: JsonObject[] = Array.isArray(raw.attachments) ? raw.attachments.flatMap((a) => isObj(a) && isStr(a.blobId) && a.blobId && isStr(a.name) ? [{ blobId: a.blobId, name: a.name, mime: isStr(a.mime) ? a.mime : 'application/octet-stream', size: typeof a.size === 'number' && Number.isFinite(a.size) ? Math.max(0, a.size) : 0 }] : []) : [],
    createdAt = typeof raw.createdMs === 'number' && Number.isFinite(raw.createdMs) ? Math.max(0, Math.trunc(raw.createdMs)) : Date.now(),
    bad = raw.status === 'failed', snd = raw.status === 'sending';
  return {
    clientOpId, storeId, door: 'two-way', dependsOn: [], preconditions: [], ops: [], baseSnapshot: {},
    status: bad ? 'failed' : 'queued', attempts: +(snd || bad), createdAt,
    ...(snd ? { needsProbe: true, lastAttemptAt: createdAt } : {}),
    ...(bad ? { error: { kind: 'validation' as const, message: isStr(raw.error) ? raw.error : 'rejected' } } : {}),
    mergePolicy: 'additive', action: { kind: ACTION_REPLY_SEND, payload: { target, body: raw.body, mentions: Array.isArray(raw.mentions) ? raw.mentions.filter(isStr) : [], attachments } },
    label: raw.body.trim().slice(0, 60) || 'Message',
  };
}

export async function migrateLegacyWorkbenchDb(opts: {
  readonly idb: IdbStorage; readonly indexedDB: IDBFactory | null | undefined; readonly caches?: CacheStorage | null;
  readonly storeId?: string; readonly allowCopy: boolean; readonly existingOutbox: readonly OutboxEntry[];
}): Promise<readonly OutboxEntry[]> {
  const { idb, indexedDB: f, existingOutbox: ex } = opts;
  try { if (opts.caches?.keys) await Promise.all((await opts.caches.keys()).filter((k) => k.startsWith('imp-sw-v1:')).map((k) => opts.caches!.delete(k).catch(() => false))); } catch {}
  if (!f) return ex;
  if (typeof f.databases === 'function') try {
    const ns = (await f.databases()).map((d) => d.name).filter(isStr);
    await Promise.all(ns.filter((n) => n.startsWith('imp-ui-v1:')).map((n) => deleteIdbBounded(f, n)));
    if (!ns.includes(LEGACY_WB_IDB_NAME)) return ex;
  } catch {}
  let fresh = false;
  const db = await new Promise<IDBDatabase | null>((res) => {
    const t = setTimeout(() => res(null), 500), done = (d: IDBDatabase | null) => { clearTimeout(t); res(d); };
    try {
      const q = f.open(LEGACY_WB_IDB_NAME, 1);
      q.onupgradeneeded = () => { fresh = true; try { q.transaction?.abort(); } catch {} };
      q.onsuccess = () => done(q.result); q.onerror = q.onblocked = () => done(null);
    } catch { done(null); }
  });
  if (!db) return ex;
  if (fresh) { try { db.close(); } catch {} await deleteIdbBounded(f, LEGACY_WB_IDB_NAME); return ex; }
  let rawD: unknown = null, rawO: unknown = null, out = ex, ok = true;
  try {
    if (opts.allowCopy && !idb.degraded && db.objectStoreNames.contains(LEGACY_WB_IDB_STORE)) {
      const st = db.transaction(LEGACY_WB_IDB_STORE, 'readonly').objectStore(LEGACY_WB_IDB_STORE);
      [rawD, rawO] = await Promise.all([LEGACY_WB_DRAFTS_KEY, LEGACY_WB_OUTBOX_KEY].map((k) => reqP(st.get(k)).catch(() => null)));
    }
  } catch {} finally { try { db.close(); } catch {} }
  if (opts.allowCopy && !idb.degraded) {
    if (isObj(rawD)) {
      const d = await idb.open();
      if (d?.objectStoreNames.contains('drafts') && !(await reqP(d.transaction('drafts', 'readonly').objectStore('drafts').getAllKeys()).catch(() => [])).length) {
        let w = false; const t = Date.now();
        await idb.runWrite(async (wd) => {
          if (!wd.objectStoreNames.contains('drafts')) return;
          const tx = wd.transaction('drafts', 'readwrite'), st = tx.objectStore('drafts');
          for (const [k, v] of Object.entries(rawD as Record<string, unknown>)) if (k && !PROTO_KEYS.has(k) && isObj(v) && isStr(v.text)) st.put({ key: k, value: v, updatedAt: t });
          await txP(tx); w = true;
        });
        ok &&= w;
      }
    }
    if (!ex.length && Array.isArray(rawO)) {
      const sid = opts.storeId?.trim() || 'default', seen = new Set<string>(), conv: OutboxEntry[] = [];
      for (const it of rawO) { const e = convertLegacyOutboxRecord(it, sid); if (e && !seen.has(e.clientOpId)) { seen.add(e.clientOpId); conv.push(e); } }
      conv.sort((a, b) => a.createdAt - b.createdAt);
      if (conv.length) try { await idb.saveOutbox(conv); out = conv; } catch { ok = false; }
    }
  }
  if (ok && (!opts.allowCopy || !idb.degraded)) await deleteIdbBounded(f, LEGACY_WB_IDB_NAME);
  return out;
}

export type PagehideEventTarget = Pick<EventTarget, 'addEventListener' | 'removeEventListener'>;
export type VisibilityEventTarget = PagehideEventTarget & { readonly visibilityState?: string };

/** Minimum post-load delay (ms) before scheduling the legacy `indexedDB.databases()` sweep on idle. */
export const LEGACY_IDB_SWEEP_DELAY_MS = 5_000;
/** `requestIdleCallback` timeout (ms) after {@link LEGACY_IDB_SWEEP_DELAY_MS} elapses. */
export const LEGACY_IDB_SWEEP_IDLE_TIMEOUT_MS = 2_000;

export interface IdleCallbackTarget {
  readonly requestIdleCallback?: (cb: () => void, opts?: { readonly timeout?: number }) => number;
  readonly cancelIdleCallback?: (id: number) => void;
}

export interface WorkbenchStateStorage extends StateStorage {
  /**
   * Ranks and writes the active-view / active-channel `<= 512 KiB` `boot_snapshot` immediately.
   * Idempotent: returns `false` without rewriting when the checkpoint + active view/channel/thread/task
   * signature is already flushed or when no checkpoint is available.
   */
  flushBootSnapshot(): Promise<boolean>;
  /** Runs any pending deferred legacy IDB/cache sweep immediately (idempotent; no-op after dispose). */
  flushLegacySweep(): Promise<readonly OutboxEntry[]>;
  /** Removes `pagehide` / `visibilitychange` listeners and releases cached checkpoint references. */
  dispose(): void;
}

export interface WorkbenchIdbAdapterOptions {
  readonly onDurableWrite?: () => void;
  readonly idb: IdbStorage;
  readonly indexedDB?: IDBFactory | null;
  readonly caches?: CacheStorage | null;
  readonly offlineCache?: (
    Pick<OfflineCache, 'getBlob' | 'reconcileOutboxBlobPins'> &
    Partial<Pick<OfflineCache, 'storageDegraded' | 'clearRemoteCache' | 'syncStoreFence' | 'clearMemory'>>
  ) | null;
  readonly localStorage?: Storage | null;
  readonly storeId?: string;
  readonly authRequired?: boolean;
  readonly allowLegacyMigration?: boolean;
  readonly getActiveViewId: () => string;
  readonly getOfflineHint?: (viewId: string) => WorkbenchPageOfflineHint | undefined;
  readonly getActiveChannel?: () => string | null | undefined;
  readonly getActiveThreadId?: () => string | null | undefined;
  readonly getCheckpoint?: () => CheckpointInput | null;
  readonly pagehideTarget?: PagehideEventTarget | null;
  readonly visibilityTarget?: VisibilityEventTarget | null;
  readonly signal?: AbortSignal;
  readonly normalizeLastTxSeq?: (lastSeq: number, lastTxSeq: number) => number;
  /**
   * Minimum interval (ms) between background `boot_snapshot` writes triggered by `saveCheckpoint`
   * for the same view/channel/thread & store fence (leading-edge immediate + trailing flush;
   * `flushBootSnapshot`, `pagehide`, and `visibilitychange(hidden)` always bypass).
   * Defaults to `BOOT_SNAPSHOT_THROTTLE_MS` (`5_000`).
   */
  readonly bootSnapshotThrottleMs?: number;
  /**
   * Delay (ms) before running the legacy `indexedDB.databases()` / `caches.keys()` migration and
   * orphan sweep inside `requestIdleCallback` (falling back to `setTimeout` when absent).
   * Defaults to `LEGACY_IDB_SWEEP_DELAY_MS` (`5_000`); pass `0` to run inline during `load()`.
   */
  readonly legacySweepDelayMs?: number;
  /** Optional `requestIdleCallback` host override (defaults to `globalThis`; `null` forces `setTimeout`). */
  readonly idleTarget?: IdleCallbackTarget | null;
}

const ACTIVE_CHANNEL_LOCAL_KEYS = ['swarm.feed.activeChannel', 'swarm.activeChannel'] as const;

function readLocationParam(param: 'channel' | 'thread'): string {
  try {
    const search = (globalThis as { readonly window?: { readonly location?: { readonly search?: unknown } } })
      .window?.location?.search;
    if (!isStr(search) || !search) return '';
    return (new URLSearchParams(search).get(param) ?? '').trim();
  } catch {
    return '';
  }
}

function defaultPagehideTarget(): PagehideEventTarget | null {
  const w = (globalThis as { readonly window?: unknown }).window;
  return isObj(w) && typeof w['addEventListener'] === 'function' && typeof w['removeEventListener'] === 'function'
    ? (w as unknown as PagehideEventTarget)
    : null;
}

function defaultVisibilityTarget(): VisibilityEventTarget | null {
  const d = (globalThis as { readonly document?: unknown }).document;
  return isObj(d) && typeof d['addEventListener'] === 'function' && typeof d['removeEventListener'] === 'function'
    ? (d as unknown as VisibilityEventTarget)
    : null;
}

/**
 * Wraps `IdbStorage` for `createState` with:
 * - one-time `imp.wb.local.v1` migration (including `swarm.feed.lastReadSeq` -> `swarm.read.v1.main`),
 * - one-time `impromptu-workbench-v1` -> `drafts`/`outbox` migration and legacy DB deletion,
 * - `lastTxSeq` normalization (excluding synthetic per-session quota `txOffset`), and
 * - active-channel / active-view prioritized `<= 512 KiB` CRC32 `boot_snapshot` writes on checkpoint
 *   plus idempotent `pagehide` and `visibilitychange(hidden)` flush with clean listener teardown
 *   (Phase-2 checkpoint fencing is owned by `createState` so `resync` clears it cleanly).
 */
export function createWorkbenchIdbStateStorage(opts: WorkbenchIdbAdapterOptions): WorkbenchStateStorage {
  const { idb } = opts, nnInt = (v: unknown, fb: number) => typeof v === 'number' && Number.isFinite(v) ? Math.max(0, Math.trunc(v)) : fb,
    throttle = nnInt(opts.bootSnapshotThrottleMs, BOOT_SNAPSHOT_THROTTLE_MS), sweepMs = nnInt(opts.legacySweepDelayMs, LEGACY_IDB_SWEEP_DELAY_MS),
    phT = opts.pagehideTarget !== undefined ? opts.pagehideTarget : defaultPagehideTarget(),
    visT = opts.visibilityTarget !== undefined ? opts.visibilityTarget : defaultVisibilityTarget(),
    idleT: IdleCallbackTarget | null = opts.idleTarget !== undefined ? opts.idleTarget : (globalThis as unknown as IdleCallbackTarget);
  let mig = false, migIdb = false, dead = false, on = false, pCh = '', cp0: CheckpointInput | null = null, rev = 0, lastSig = '', lastAt = -1, lastScope = '',
    bsT: ReturnType<typeof setTimeout> | null = null, swT: ReturnType<typeof setTimeout> | null = null, swI: number | null = null,
    swP: Promise<readonly OutboxEntry[]> | null = null, inf: { sig: string; p: Promise<boolean> } | null = null;
  const clrBs = () => { if (bsT !== null) { clearTimeout(bsT); bsT = null; } },
    clrSw = () => { if (swT !== null) { clearTimeout(swT); swT = null; } if (swI !== null) { const i = swI; swI = null; try { idleT?.cancelIdleCallback?.(i); } catch {} } },
    sameArr = <T>(a: readonly T[], b: readonly T[]) => a === b || (a.length === b.length && a.every((v, i) => v === b[i])),
    sameCp = (a: CheckpointInput | null, b: CheckpointInput) => !!a && a.meta.lastSeq === b.meta.lastSeq && a.meta.lastTxSeq === b.meta.lastTxSeq && a.meta.schemaVersion === b.meta.schemaVersion && (a.meta.storeUid ?? null) === (b.meta.storeUid ?? null) && sameArr(a.nodes, b.nodes) && sameArr(a.rows, b.rows) && sameArr(a.edges, b.edges),
    normCp = (cp: CheckpointInput): CheckpointInput => { const lastTxSeq = opts.normalizeLastTxSeq ? opts.normalizeLastTxSeq(cp.meta.lastSeq, cp.meta.lastTxSeq) : cp.meta.lastSeq; return lastTxSeq === cp.meta.lastTxSeq ? cp : { ...cp, meta: { ...cp.meta, lastTxSeq } }; },
    rankCtx = () => {
      const viewId = (opts.getActiveViewId() || '').trim() || 'settings', rawCh = opts.getActiveChannel ? opts.getActiveChannel() : (readLocationParam('channel') || pCh),
        hasCh = isStr(rawCh) && !!rawCh.trim(), activeChannel = hasCh ? normalizeBootChannel(rawCh) : '',
        rawTh = opts.getActiveThreadId ? opts.getActiveThreadId() : readLocationParam('thread'), activeThreadId = isStr(rawTh) ? rawTh.trim().replace(/^node:/, '') : '';
      return { viewId, ro: { ...(opts.getOfflineHint?.(viewId) ?? {}), ...(hasCh ? { activeChannel } : {}), ...(activeThreadId ? { activeThreadId } : {}) } as RankBootSnapshotOptions, cs: `${viewId}\0${activeChannel}\0${activeThreadId}` };
    },
    scOf = (cp: CheckpointInput, cs: string) => `${cs}\0${cp.meta.storeUid ?? ''}\0${cp.meta.schemaVersion}`,
    sigOf = (cp: CheckpointInput, r: number, cs: string) => `${scOf(cp, cs)}\0${cp.meta.lastSeq}\0${cp.meta.lastTxSeq}\0${cp.nodes.length}:${cp.rows.length}:${cp.edges.length}\0${r}`,
    writeBs = (cp: CheckpointInput, r: number): Promise<boolean> => {
      if (dead) return Promise.resolve(false);
      const { viewId, ro, cs } = rankCtx(), sig = sigOf(cp, r, cs);
      if (sig === lastSig) return Promise.resolve(false);
      if (inf?.sig === sig) return inf.p;
      const t0 = lastAt = Date.now(); lastScope = scOf(cp, cs);
      const p: Promise<boolean> = idb.saveBootSnapshot(rankBootSnapshot(viewId, cp, ro)).then(() => (!dead && (lastSig = sig), true), () => (lastAt === t0 && (lastAt = -1), false)).finally(() => { if (inf?.p === p) inf = null; });
      return (inf = { sig, p }).p;
    },
    schedBs = (cp: CheckpointInput, r: number): Promise<boolean> => {
      if (dead || r < rev) return Promise.resolve(false);
      const { cs } = rankCtx(), sig = sigOf(cp, r, cs);
      if (sig === lastSig) return Promise.resolve(false);
      if (inf?.sig === sig) return inf.p;
      const el = lastAt < 0 ? throttle : Date.now() - lastAt;
      if (!throttle || scOf(cp, cs) !== lastScope || el >= throttle) return clrBs(), writeBs(cp, r);
      if (bsT === null) { bsT = setTimeout(() => { bsT = null; if (!dead && cp0) void writeBs(cp0, rev); }, Math.max(1, throttle - el)); (bsT as { unref?(): void }).unref?.(); }
      return Promise.resolve(false);
    },
    flushBootSnapshot = (): Promise<boolean> => {
      if (dead) return Promise.resolve(false);
      clrBs(); const q = opts.getCheckpoint?.();
      if (q) { const n = normCp(q); if (n !== cp0 && q !== cp0 && !sameCp(cp0, n)) { cp0 = n; rev++; } }
      return cp0 ? writeBs(cp0, rev) : Promise.resolve(false);
    },
    onHide = () => { void flushBootSnapshot(); }, onVis = () => { if (visT?.visibilityState === 'hidden') onHide(); },
    runSweep = (ex?: readonly OutboxEntry[]): Promise<readonly OutboxEntry[]> => {
      clrSw(); if (swP) return swP;
      if (dead || migIdb || (!opts.indexedDB && !opts.caches)) return Promise.resolve(ex ?? []);
      migIdb = true;
      const p = (async () => {
        let base = ex; if (!base) try { base = await idb.loadOutbox(); } catch { migIdb = false; return []; }
        return dead ? base : migrateLegacyWorkbenchDb({ idb, indexedDB: opts.indexedDB, ...(opts.caches !== undefined ? { caches: opts.caches } : {}), ...(opts.storeId ? { storeId: opts.storeId } : {}), allowCopy: opts.allowLegacyMigration ?? !opts.authRequired, existingOutbox: base });
      })().finally(() => { if (swP === p) swP = null; });
      return swP = p;
    },
    schedSweep = () => {
      if (dead || migIdb || swT !== null || swI !== null || (!opts.indexedDB && !opts.caches)) return;
      const fire = () => { swI = swT = null; if (!dead && !migIdb) void runSweep().catch(() => {}); };
      swT = setTimeout(() => {
        swT = null; if (dead || migIdb) return;
        if (typeof idleT?.requestIdleCallback === 'function') try { swI = idleT.requestIdleCallback(fire, { timeout: LEGACY_IDB_SWEEP_IDLE_TIMEOUT_MS }); return; } catch {}
        fire();
      }, sweepMs);
      (swT as { unref?(): void })?.unref?.();
    },
    dispose = () => {
      if (dead) return;
      dead = true; clrBs(); clrSw(); cp0 = inf = null; lastAt = -1; lastScope = '';
      if (on) { on = false; try { phT?.removeEventListener('pagehide', onHide); } catch {} try { visT?.removeEventListener('visibilitychange', onVis); } catch {} opts.signal?.removeEventListener('abort', dispose); }
    },
    canonOb = (es: readonly OutboxEntry[]): readonly OutboxEntry[] => {
      let chg = false;
      const nx = es.map((e): OutboxEntry => {
        if (e.status === 'acked' || !e.ops.length) return e;
        let oc = false;
        const ops = e.ops.map((op) => 'PutEdge' in op && isStr((op.PutEdge as { kind?: unknown }).kind) && op.PutEdge.kind.trim().toLowerCase() === 'reply_to' ? (oc = true, putEdge(op.PutEdge.src, op.PutEdge.dst, 'replies_to')) : op);
        return oc ? (chg = true, e.status === 'queued' && e.attempts > 0 && !e.needsProbe ? { ...e, ops, needsProbe: true } : { ...e, ops }) : e;
      });
      return chg ? nx : es;
    },
    fenceL2 = (m: { storeUid?: string | null; schemaVersion: number }) => opts.offlineCache?.syncStoreFence?.({ storeUid: m.storeUid ?? null, schemaVersion: m.schemaVersion, pagesAndBlobsOnly: true });
  if (opts.signal?.aborted) dead = true;
  else if (phT || visT || opts.signal) { on = true; try { phT?.addEventListener('pagehide', onHide); } catch {} try { visT?.addEventListener('visibilitychange', onVis); } catch {} opts.signal?.addEventListener('abort', dispose, { once: true }); }
  return {
    get degraded() { return idb.degraded || opts.offlineCache?.storageDegraded === true; },
    async load(viewId?: string): Promise<PersistedCacheDump> {
      let d = await idb.load(viewId);
      if (!mig && opts.localStorage && (mig = true, !Object.keys(d.localPersisted).length)) {
        let p: unknown = null; try { const r = opts.localStorage.getItem(LEGACY_WB_LOCAL_KEY); p = r ? JSON.parse(r) : null; } catch {}
        if (isObj(p)) {
          const lp: Record<string, JsonValue> = { ...d.localPersisted };
          for (const [k, v] of Object.entries(p)) if (!PROTO_KEYS.has(k) && v !== undefined) { lp[k] = v as JsonValue; await idb.saveLocal(k, v as JsonValue); }
          const lq = p['swarm.feed.lastReadSeq'];
          if (typeof lq === 'number' && Number.isFinite(lq) && lq > 0 && !isObj(lp[READ_MARKERS_LOCAL_KEY])) await idb.saveLocal(READ_MARKERS_LOCAL_KEY, lp[READ_MARKERS_LOCAL_KEY] = { main: Math.trunc(lq) });
          try { opts.localStorage.removeItem(LEGACY_WB_LOCAL_KEY); } catch {}
          d = { ...d, localPersisted: lp };
        }
      }
      for (const k of ACTIVE_CHANNEL_LOCAL_KEYS) { const v = d.localPersisted[k]; if (isStr(v) && v.trim()) { pCh = v.trim(); break; } }
      if (d.meta) await fenceL2(d.meta);
      let ob = d.outbox;
      if (!migIdb && (opts.indexedDB || opts.caches)) sweepMs === 0 ? ob = await runSweep(ob) : schedSweep();
      ob = canonOb(ob);
      return ob === d.outbox ? d : { ...d, outbox: ob };
    },
    loadOutbox: async () => canonOb(await idb.loadOutbox()),
    getBlob: async (id) => (await idb.getBlob(id)) ?? (await opts.offlineCache?.getBlob(id)) ?? null,
    async saveCheckpoint(cp) {
      const n = normCp(cp); if (!sameCp(cp0, n)) rev++; cp0 = n; const r = rev;
      await fenceL2(n.meta); await idb.saveCheckpoint(n); await schedBs(n, r);
    },
    async saveOutbox(es, so) { await idb.saveOutbox(es, so); opts.offlineCache?.reconcileOutboxBlobPins(es, so); if (es.length && !idb.degraded) opts.onDurableWrite?.(); },
    saveLocal(k, v) { if ((ACTIVE_CHANNEL_LOCAL_KEYS as readonly string[]).includes(k)) pCh = isStr(v) ? v.trim() : ''; return idb.saveLocal(k, v); },
    async clearRemoteCache(ib?: boolean) {
      clrBs(); cp0 = null; lastSig = lastScope = ''; lastAt = -1;
      await (opts.offlineCache?.clearRemoteCache ? opts.offlineCache.clearRemoteCache({ includeBlobs: ib !== false }) : idb.clearRemoteCache(ib));
    },
    purge() { dispose(); opts.offlineCache?.clearMemory?.(); return idb.purge(); },
    close() { dispose(); idb.close(); },
    flushBootSnapshot, flushLegacySweep: async () => canonOb(await runSweep()), dispose,
  };
}

export interface SignOutWipeOptions {
  readonly instanceId: string;
  readonly basePath?: string;
  readonly unregisterSw?: boolean;
  readonly indexedDB?: IDBFactory | null;
  readonly localStorage?: Storage | null;
  readonly sessionStorage?: Storage | null;
  readonly serviceWorker?: ServiceWorkerContainer | null;
  readonly caches?: CacheStorage | null;
  readonly offlineCache?: Pick<OfflineCache, 'clearMemory'> | null;
  readonly onFenceAndClear?: () => void | Promise<void>;
  readonly logoutFetch?: (signal: AbortSignal) => Promise<unknown>;
  readonly logoutTimeoutMs?: number;
  /** When false (e.g. offline), fires best-effort logout without awaiting it after local wipe finishes. */
  readonly waitForLogout?: boolean;
  /** Invoked immediately after local IDB + SW + scoped Web Storage wipe completes (before awaiting logout). */
  readonly onLocalWiped?: () => void;
  /** Invoked after local storage wipe completes so native hosts can tear down the WebView/data store. */
  readonly platformSignOut?: () => void | Promise<void>;
}

/**
 * Atomic per-instance sign-out / disconnect wipe (specs/offline.md §6.3).
 * Runs local IndexedDB + SW + scoped Web Storage teardown unconditionally even when offline,
 * leaving sibling instances on the same origin intact.
 */
export async function performInstanceSignOut(opts: SignOutWipeOptions): Promise<void> {
  const iid = normalizeInstanceId(opts.instanceId);
  const base = (opts.basePath ?? '').replace(/\/+$/, '');
  const scope = `${base}/`;
  opts.offlineCache?.clearMemory();
  await opts.onFenceAndClear?.();
  const logoutTask = opts.logoutFetch
    ? (() => {
        const ac = new AbortController();
        const t = setTimeout(() => ac.abort(), opts.logoutTimeoutMs ?? 2_000);
        return Promise.resolve()
          .then(() => opts.logoutFetch!(ac.signal))
          .catch(() => undefined)
          .finally(() => clearTimeout(t));
      })()
    : Promise.resolve();
  await Promise.all([
    purgeInstance(iid, {
      ...(opts.indexedDB !== undefined ? { indexedDB: opts.indexedDB } : {}),
      ...(opts.localStorage !== undefined ? { localStorage: opts.localStorage } : {}),
      ...(opts.sessionStorage !== undefined ? { sessionStorage: opts.sessionStorage } : {}),
    }),
    purgeServiceWorkerCaches({
      instanceId: iid,
      scope,
      ...(opts.unregisterSw ? { unregister: true } : {}),
      ...(opts.serviceWorker !== undefined ? { serviceWorker: opts.serviceWorker } : {}),
      ...(opts.caches !== undefined ? { caches: opts.caches } : {}),
    }),
  ]);
  opts.onLocalWiped?.();
  if (opts.waitForLogout !== false) {
    await logoutTask;
  } else {
    void logoutTask;
  }
  if (opts.platformSignOut) {
    await Promise.resolve().then(() => opts.platformSignOut!()).catch(() => undefined);
  }
}

// --- M1.2 Unified 3-Tier Read-Model Cache (L1 <=16 MiB -> L2 imp-ui-v2 <=24 MiB + <=32 MiB thumbs -> L3 SW <=12 MiB) ---

export { parseDomainRevEtag, type ParsedDomainRevEtag };
export const FORCE_REVALIDATE_HEADER = 'x-imp-force-revalidate';
const RC_MAX_ENTRY = 4 * 1024 * 1024, RC_MAX_ITEMS = 4096, RC_PFX = 'rc:v1:', RC_BOOT_PFX = 'rc:boot:v1:';

export interface RouteRevDescriptor {
  readonly canonicalUrl: string; readonly pathname: string; readonly storeId: string;
  readonly domain: string; readonly extraDomains: readonly string[]; readonly viewerDomains: readonly string[];
  readonly persistL2: boolean; readonly scopeKey: string; readonly feedChannel?: string;
}
export interface BootResponsePayload {
  readonly as_of_seq: number; readonly store_uid: string; readonly schema_version: number;
  readonly rev_epoch?: string;
  readonly domain_revs: Readonly<Record<string, number>>; readonly viewer_revs: Readonly<Record<string, number>>;
  readonly chrome_summary: JsonValue; readonly active_seed: JsonValue;
}
export interface FetchBootOptions { readonly view?: string; readonly channel?: string; readonly storeId?: string; readonly signal?: AbortSignal; }
export interface FetchBootResult { readonly ok: boolean; readonly status: number; readonly notModified: boolean; readonly etag: string; readonly payload: BootResponsePayload | null; }
export interface ReadCachePeekResult<T = JsonValue> {
  readonly data: T; readonly etag: string; readonly fresh: boolean;
  readonly storeUid: string; readonly schemaVersion: number; readonly viewerScope: string;
  readonly domain: string; readonly domainRev: number; readonly viewerRev: number; readonly bytes: number;
}
export interface SwrReadOptions<T = JsonValue> { readonly signal?: AbortSignal; readonly forceRevalidate?: boolean; readonly onUpdate?: (next: ReadCachePeekResult<T>) => void; }
export interface SwrReadResult<T = JsonValue> extends ReadCachePeekResult<T> { readonly source: 'l1' | 'l2' | '304' | 'network'; readonly revalidating: Promise<ReadCachePeekResult<T> | null> | null; }
export interface DomainInvalidationEvent { readonly storeId: string; readonly storeUid: string; readonly asOfSeq: number; readonly domains: readonly string[]; readonly viewerDomains: readonly string[]; readonly resync: boolean; }
export interface FenceResetEvent { readonly storeId: string; readonly reason: 'store_uid' | 'schema_version'; readonly prevStoreUid: string | null; readonly nextStoreUid: string | null; readonly prevSchemaVersion: number | null; readonly nextSchemaVersion: number | null; }
export interface ReadCacheStats {
  readonly l1Hits: number; readonly l1Conditional304: number; readonly l2Hits: number;
  readonly conditional304: number; readonly network200: number; readonly coalescedJoins: number;
  readonly bootRequests: number; readonly boot304: number; readonly bootSeeds: number;
  readonly p0InFlight: number; readonly p2Writes: number; readonly p2Yields: number;
  readonly p2DeferredForP0: number; readonly p2MaxSliceMs: number;
  readonly l1Entries: number; readonly l1Bytes: number; readonly maxL1Bytes: number;
  readonly maxL2Bytes: number; readonly maxThumbBytes: number; readonly maxL3SwBytes: number;
  readonly l1Evictions: number; readonly fenceResets: number; readonly authPurges: number;
  readonly sseConnected: boolean; readonly revConfirmed: boolean; readonly degraded: boolean;
}
export type ReadCacheTransport = (url: string, init?: RequestInit) => Promise<Response>;
export type ReadCacheStoreBasesInput =
  | Readonly<Record<string, string>>
  | readonly { readonly id: string; readonly url: string }[]
  | null
  | undefined;
export interface StoreEventLike {
  readonly seq?: number;
  readonly kind: string;
  readonly actor?: string;
  readonly target?: string;
  readonly payload?: unknown;
  readonly created_at?: number;
}
export interface EventsPageResultLike {
  readonly store_id?: string;
  readonly store_uid?: string;
  readonly schema_version?: number;
  readonly rev_epoch?: string;
  readonly acl_epoch?: number;
  readonly since_seq?: number;
  readonly head_seq?: number;
  readonly events_floor_seq?: number;
  readonly next_since?: number;
  readonly has_more?: boolean;
  readonly truncated?: boolean;
  readonly resync_required?: boolean;
  readonly resync_reason?: string | null;
  readonly events?: readonly StoreEventLike[];
}
export type ApplyStoreEventsInput = EventsPageResultLike | readonly StoreEventLike[];
export interface ApplyStoreEventsOptions {
  readonly storeId?: string;
  readonly store_uid?: string;
  readonly schema_version?: number;
  readonly rev_epoch?: string;
  readonly acl_epoch?: number;
  readonly since_seq?: number;
  readonly head_seq?: number;
  readonly has_more?: boolean;
  readonly resync_required?: boolean;
  readonly resync_reason?: string | null;
}
export interface ApplyStoreEventsResult {
  readonly storeId: string;
  readonly headSeq: number;
  readonly confirmed: boolean;
  readonly fenceReset: boolean;
  readonly revEpochRotated: boolean;
  readonly aclChanged: boolean;
  readonly eventsApplied: number;
}
export interface IncomingTreesEntryLike {
  readonly root_id: string;
  readonly result: JsonValue;
  readonly etag: string;
  readonly body_truncated?: boolean;
}
export interface IncomingTreesResultLike {
  readonly store_uid: string;
  readonly schema_version: number;
  readonly rev_epoch: string;
  readonly acl_epoch: number;
  readonly head_seq: number;
  readonly trees: readonly IncomingTreesEntryLike[];
  readonly missing?: readonly string[];
  readonly has_more?: boolean;
  readonly truncated?: boolean;
  readonly remaining_root_ids?: readonly string[];
}
export interface IncomingTreesQueryLike {
  readonly root_ids?: readonly string[];
  readonly edge_kinds?: readonly string[];
  readonly exclusion?: Readonly<Record<string, unknown>>;
  readonly before_ts?: number | null;
  readonly before_id?: string | null;
  readonly limit?: number | null;
  readonly max_nodes?: number | null;
  readonly include_tag_entries?: boolean;
}
export interface SeedRootFenceLike {
  readonly store_uid: string;
  readonly schema_version: number;
  readonly rev_epoch: string;
  readonly viewer_scope: string;
  readonly acl_epoch: number;
  readonly asOfSeq: number;
  readonly noStore?: boolean;
}
export interface SeedRootItemLike {
  readonly id?: string;
  readonly node: Readonly<Record<string, unknown>>;
  readonly out_edges?: readonly Readonly<Record<string, unknown>>[];
  readonly emptyEdgeKinds?: readonly string[];
  readonly fence?: SeedRootFenceLike;
  readonly body_truncated?: boolean;
  readonly fields?: readonly string[];
  readonly max_body_bytes?: number | null;
}
export interface SeedIncomingTreesOptions {
  readonly storeId?: string;
  readonly baseUrl?: string;
  readonly tier?: CachedPageTier;
  readonly promoteL1?: boolean;
  readonly fields?: readonly string[];
  readonly max_body_bytes?: number | null;
  readonly roots?: readonly SeedRootItemLike[] | ReadonlyMap<string, SeedRootItemLike>;
  readonly rootFence?: SeedRootFenceLike;
  readonly rootEdgeKinds?: readonly string[];
}
export interface SeedIncomingTreesOutcome {
  readonly seeded: number;
  readonly evicted: number;
  readonly rejected: boolean;
  readonly reason?: string;
  /** Number of canonical `rc:v1:post:read:` root `Node`/`Edges` entries seeded (kept separate from `seeded`). */
  readonly rootsSeeded?: number;
}
export interface ReadCacheOptions {
  readonly client?: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string }; readonly transport?: ReadCacheTransport;
  readonly baseUrl?: string; readonly baseOrigin?: string; readonly defaultStoreId?: string;
  readonly storeBases?: ReadCacheStoreBasesInput;
  readonly l2?: OfflineCache | null; readonly maxL1Bytes?: number; readonly maxL1Entries?: number;
  readonly maxEntryBytes?: number; readonly p2SliceBudgetMs?: number; readonly bootGraceMs?: number;
  readonly isOnline?: () => boolean; readonly isInputPending?: () => boolean; readonly now?: () => number;
  readonly scheduleIdle?: (cb: () => void) => () => void;
  readonly onBootPayload?: (payload: BootResponsePayload, storeId: string) => void;
  readonly onDomainInvalidated?: (ev: DomainInvalidationEvent) => void;
  readonly onFenceReset?: (ev: FenceResetEvent) => void;
  readonly onAuthPurged?: () => void; readonly onDegraded?: (reason: string) => void;
  readonly signal?: AbortSignal;
}
export interface ReadCache {
  readonly maxL1Bytes: number; readonly l1Bytes: number; readonly degraded: boolean;
  attachL2(cache: OfflineCache | null, storeId?: string): void;
  setDefaultStoreId(storeId: string): void;
  setViewerScope(viewerScope: string, storeId?: string): void;
  setStoreBases(bases: ReadCacheStoreBasesInput): void;
  request(url: string, init?: RequestInit): Promise<Response>;
  fetchBoot(opts?: FetchBootOptions): Promise<FetchBootResult>;
  applyBootPayload(payload: BootResponsePayload, opts?: { readonly storeId?: string; readonly etag?: string; readonly viewerScope?: string; readonly bootKey?: string }): void;
  applyDomainRevEvent(raw: WireDomainRevDelta | string | unknown): DomainInvalidationEvent | null;
  applyStoreEvents(input: ApplyStoreEventsInput, opts?: ApplyStoreEventsOptions): Promise<ApplyStoreEventsResult | null>;
  seedIncomingTrees(result: IncomingTreesResultLike, query: IncomingTreesQueryLike, opts?: SeedIncomingTreesOptions): Promise<SeedIncomingTreesOutcome>;
  syncFence(fence: { readonly storeId?: string; readonly storeUid?: string | null; readonly schemaVersion?: number | null; readonly skipL2?: boolean }): boolean;
  noteSseConnected(storeId?: string, meta?: { readonly headSeq?: number | null; readonly bootId?: string | null; readonly revEpoch?: string | null }): boolean;
  noteSseDisconnect(storeId?: string): void;
  noteSseResync(storeId?: string, headSeq?: number | null): void;
  noteSseConnectionState(state: ConnectionState, storeId?: string): void;
  handleSseReconnect(opts?: FetchBootOptions): Promise<FetchBootResult>;
  peek<T = JsonValue>(url: string): ReadCachePeekResult<T> | null;
  getReadCache<T = JsonValue>(url: string): Promise<ReadCachePeekResult<T> | null>;
  isUrlFresh(url: string): boolean;
  read<T = JsonValue>(url: string, opts?: SwrReadOptions<T>): Promise<SwrReadResult<T>>;
  scheduleIdleWrite(task: () => void | Promise<void>, key?: string): () => void;
  flushIdle(): Promise<void>;
  domainRev(domain: string, storeId?: string): number | undefined;
  viewerRev(domain: string, storeId?: string): number | undefined;
  clearStore(storeId: string): void;
  purgeAuth(): Promise<void>;
  stats(storeId?: string): ReadCacheStats;
  dispose(): void;
}

interface RcEntry {
  k: string; u: string; sk: string; p2: boolean; d: string;
  x: readonly string[]; vd: readonly string[]; uid: string; sv: number; vs: string; et: string;
  dr: number; vr: number; drs: Record<string, number>; vrs: Record<string, number>;
  vb: boolean; sq: number; rs: number; bid: string; re: string; rg: number; cg: number; bt: boolean; f2?: boolean; t: string; j?: JsonValue; n: number;
}
interface RcSnap {
  readonly drs: Record<string, number>; readonly vrs: Record<string, number>; readonly dc: Record<string, number>;
  readonly vb: boolean; readonly sq: number; readonly rs: number; readonly bid: string; readonly re: string; readonly rg: number; readonly cg: number;
}
interface RcDirty { readonly g: number; readonly sq: number; }
interface RcBucket {
  id: string; ep: number; uid: string | null; sv: number | null; vs: string | null; vh: string | null;
  bid: string; lbid: string; re: string; pbr: boolean; rg: number; hsq: number;
  sq: number; rs: number; sse: boolean; drp: boolean; ok: boolean; vb: boolean; rst: boolean; ut: boolean; gr: number;
  mf: number; mg: number; dt: Map<string, RcDirty>;
  dr: Map<string, number>; vr: Map<string, number>; dc: Map<string, number>; unc: Set<string>;
  be: Map<string, string>; bd: Map<string, BootResponsePayload>; bk: Set<string>;
  bf: { k: string; v: string; ch: string; p: Promise<FetchBootResult> } | null;
  cu: Promise<FetchBootResult> | null;
}

const rCV = 'c' + 'hat', rPL = 'plugins', rCR = 'channels:registry', rPG = 'plugins:gate', rSW = 'plugin:swarm:wakes', rL = (s = '') => s ? s.split(',') : [],
  rBP = (s?: string | null) => { const t = (s ?? '').trim().replace(/\/+$/, ''); return !t ? '' : /^https?:\/\//i.test(t) ? new URL(t).pathname.replace(/\/+$/, '') : t[0] === '/' ? t : `/${t}`; },
  rUT = (u: string) => u.replace(/[^A-Za-z0-9_-]/g, '').slice(0, 12) || '0',
  rUM = (a: string, c: string) => a === c || (a.length === 12 && c.length > 12 && rUT(c) === a),
  rDR: Record<string, string> = { waiting: 'waiting', agents: 'agents', flywheel: 'flywheel/health', quota: 'quota/summary', models: 'models/catalog', settings: 'settings?view=values', plugins: rPL },
  rRT: Record<string, string> = { views: 'shell,settings', diff: 'tasks,waiting,settings', docs: 'views', knowledge: 'views', goals: 'tasks', attachments: '', tags: '', threads: '' },
  rEX: Record<string, string> = { channels: '', inbox: '', waiting: '', 'flywheel/health': 'flywheel:settings', 'models/catalog': 'models:settings', 'roles/pools': 'agents:settings', 'agents/quota': 'quota:models,agents,settings', 'quota/summary': 'quota:models,agents,settings', plugins: rPL + ':', [`${rPL}/setup`]: rPL + ':', [`mvp/${rPL}`]: rPL + ':' },
  rMD: Record<string, string> = { settings: 'settings,models,quota', models: 'models,quota,settings', agents: 'agents,flywheel,tasks,quota,settings', roles: 'agents,flywheel,tasks,quota,settings', workers: 'agents,flywheel,tasks', flywheel: 'flywheel,tasks,inbox,waiting,agents', friction: 'flywheel,tasks,inbox,waiting', config: 'settings,models,quota,plugins,plugins:gate,shell,agents', onboarding: 'settings,models,quota', views: 'views,shell,docs,knowledge', diff: 'diff,tasks,waiting,inbox,channels,thread:,feed:', attachments: 'attachments', plugins: 'plugins,plugins:gate,settings,shell,models,quota,agents,views', tasks: 'tasks,goals,channels,inbox,waiting,flywheel,diff,threads,thread:,feed:', channels: 'channels,channels:registry,inbox,waiting,threads,thread:,feed:', inbox: 'inbox,waiting,tasks,channels,diff,threads,thread:,feed:' },
  rRO = new Set(rL('presence,frame,transcribe,inspect,update')),
  rTx = (v: unknown) => isStr(v) ? v : isObj(v) && isStr(v.Text) ? v.Text : '',
  rTOp = (op: unknown): Record<string, unknown> | null => {
    if (!isObj(op)) return null;
    for (const k of rL('TablePut,TableUpdate,TablePatch,TableDelete')) if (isObj(op[k])) return op[k] as Record<string, unknown>;
    return op;
  },
  rRmD = (op: Record<string, unknown>): string[] => {
    let s = ''; const pk = rTx(op.pk), m = /^rm:(\d+):([\s\S]+)$/.exec(pk);
    if (m) {
      const w = +m[1]!, r = m[2]!; let n = 0, i = 0;
      while (i < r.length && n < w) { const c = r.codePointAt(i)!; n += c < 128 ? 1 : c < 2048 ? 2 : c < 65536 ? 3 : 4; i += c > 65535 ? 2 : 1; }
      if (n === w && r[i] === ':' && i + 1 < r.length) s = r.slice(i + 1).trim();
    }
    if (!s) { const v = isObj(op.values) ? op.values : isObj(op.value) ? op.value : isObj(op.fields) ? op.fields : null; s = (rTx(v?.channel) || rTx(v?.scope_key) || rTx(v?.scope)).trim(); }
    if (!s) return ['channels'];
    if (s.startsWith('thread:')) { const t = s.slice(7).trim().replace(/^node:/, ''); return ['channels', ...(t ? [`thread:${t}`] : [])]; }
    return s.startsWith('channel:') ? ['channels', `feed:${rId(s.slice(8), 'main')}`] : /^(inbox|waiting|tasks)(:|$)/.test(s) ? [s.split(':')[0]!] : /^(settings|prefs)(:|$)/.test(s) ? ['settings'] : ['channels', `feed:${s}`];
  },
  rU = (v: unknown): v is number => typeof v === 'number' && Number.isSafeInteger(v) && v >= 0,
  rId = (v?: string | null, fb = 'default') => v?.trim() || fb,
  rAb = () => new DOMException('Aborted', 'AbortError'),
  rTry = (f?: () => void) => { try { f?.(); } catch {} },
  rSum = (m: ReadonlyMap<string, number>) => { let n = 0; m.forEach((v) => { n += v; }); return n; },
  rRev = (s: unknown) => { const o: Record<string, number> = Object.create(null); if (isObj(s)) for (const k in s) if (!PROTO_KEYS.has(k) && rU(s[k])) o[k] = s[k]; return o; },
  rHdr = (s?: string, e?: string) => ({ 'cache-control': 'private, no-cache', 'content-type': 'application/json; charset=utf-8', ...(s && { 'x-imp-read-cache': s }), ...(e && { etag: e }) }),
  rPB = (r: unknown): BootResponsePayload | null => {
    if (!isObj(r) || !isStr(r.store_uid) || !r.store_uid.trim() || !rU(r.as_of_seq) || !rU(r.schema_version) || !isObj(r.domain_revs)) return null;
    const re = isStr(r.rev_epoch) ? r.rev_epoch.trim() : '';
    return { as_of_seq: r.as_of_seq, store_uid: r.store_uid.trim(), schema_version: r.schema_version, ...(re && { rev_epoch: re }), domain_revs: rRev(r.domain_revs), viewer_revs: rRev(r.viewer_revs), chrome_summary: (r.chrome_summary ?? null) as JsonValue, active_seed: (r.active_seed ?? null) as JsonValue };
  },
  rMsq = async (r: Response): Promise<number> => {
    if (r.status < 200 || r.status >= 300 || r.status === 204 || !/json/i.test(r.headers.get('content-type') ?? '')) return 0;
    try {
      const j = await r.clone().json();
      if (!isObj(j)) return 0;
      const s = j.seq ?? j.head_seq ?? j.as_of_seq ?? (isObj(j.event) ? j.event.seq : undefined);
      return rU(s) && s > 0 ? s : 0;
    } catch { return 0; }
  },
  rStrip = (p: string, bp: string) => (bp && p.startsWith(`${bp}/`) && (p.startsWith(`${bp}/api/`) || !p.startsWith('/api/')) ? p.slice(bp.length) : p).replace(/(?<=.)\/+$/, ''),
  etagHit = (inm: string | null | undefined, et: string) => {
    const w = (s: string) => s.trim().replace(/^W\//i, ''), t = w(et);
    return !!inm && t[0] === '"' && (inm.trim() === '*' || (inm.match(/(?:[^",]|"(?:\\.|[^"\\])*")+/g) ?? []).some((s) => w(s) === t));
  };

export const resolveBootViewName = (v?: string | null): string => {
  const n = (v ?? '').trim().toLowerCase();
  return !n || /^(feed|swarm|messages)$/.test(n) ? rCV : n === 'goals' ? 'tasks' : rDR[n] || /^(chat|tasks|inbox|diff|views|none)$/.test(n) ? n : 'none';
};

const rPR: Record<string, string> = {
  ...rDR,
  agents: 'roles/pools',
  inbox: 'inbox?limit=40',
  quota: 'quota/summary?window=5m',
  models: 'models/catalog?include_unavailable=true',
  views: 'views/classes?include_trashed=true&limit=200',
  diff: 'diff/changes?limit=50&scope=incoming',
};
const rWS = (rel: string, sid?: string, def = 'default'): string => {
  const s = rId(sid, def);
  return `/api/${rel}${s === def ? '' : `${rel.includes('?') ? '&' : '?'}store_id=${encodeURIComponent(s)}`}`;
};
export const resolveChannelHeadUrl = (ch: string, storeId?: string): string =>
  rWS(`feed?channel=${encodeURIComponent(rId(ch, 'main'))}&limit=75`, storeId);
export const resolveViewProjectionUrl = (v?: string | null, o?: { readonly channel?: string; readonly storeId?: string }): string => {
  const n = v?.trim() ? resolveBootViewName(v) : '',
    r = n === 'tasks' ? `tasks/pipeline?tz_offset_min=${Math.max(-840, Math.min(840, -new Date().getTimezoneOffset() | 0))}&window=24h` : Object.hasOwn(rPR, n) ? rPR[n]! : '';
  return n === rCV ? resolveChannelHeadUrl(o?.channel ?? 'main', o?.storeId) : r ? rWS(r, o?.storeId) : '';
};

export function classifyReadRoute(rawUrl: string, o?: { readonly baseOrigin?: string; readonly basePath?: string; readonly defaultStoreId?: string }): RouteRevDescriptor | null {
  const org = o?.baseOrigin || globalThis.location?.origin || 'http://imp.local', bp = rBP(o?.basePath), abs = /^https?:\/\//i.test(rawUrl);
  let u: URL; try { if (!rawUrl) return null; u = new URL(rawUrl, org); } catch { return null; }
  if (u.origin !== org || (bp && !u.pathname.startsWith(`${bp}/`) && (abs || !u.pathname.startsWith('/api/')))) return null;
  const p = rStrip(u.pathname, bp), sp = u.searchParams, rel = p.startsWith('/api/') ? p.slice(5) : '', [s0 = '', s1 = ''] = rel.split('/');
  if (!s0 || /(^|\/)(events|trajectory)$/.test(rel) || rL('refresh,force,nocache,bust').some((k) => /^(1|true)$/i.test(sp.get(k)?.trim() ?? ''))) return null;
  const def = rId(o?.defaultStoreId), storeId = rId(sp.get('store_id'), def),
    qs = new URLSearchParams([...sp].filter(([k, v]) => k !== 'store_id' || v.trim() !== def).sort(([a, c], [b, d]) => (a > b ? 1 : a < b ? -1 : +(c > d) - +(c < d)))).toString(),
    canonicalUrl = qs ? `${p}?${qs}` : p,
    mk = (domain: string, x = '', vd = domain, persistL2 = true, feedChannel?: string): RouteRevDescriptor =>
      ({ canonicalUrl, pathname: p, storeId, domain, extraDomains: [...rL(x), ...rL(domain === rPL ? 'settings,shell' : rPL)], viewerDomains: rL(vd), persistL2, scopeKey: `rc:${domain.split(':')[0]}`, ...(feedChannel && { feedChannel }) });
  if (rel === 'feed') {
    const tr = (sp.get('thread_root_id') ?? '').trim().replace(/^node:/, ''), c = rL('before_ts,before_id,after_ts,after_id').some((k) => sp.get(k)), q = !!sp.get('q')?.trim(), ch = rId(sp.get('channel'), 'main'), d = tr ? `thread:${tr}` : `feed:${ch}`;
    return mk(d, 'channels', tr || c ? d : `${d},channels`, !q && (!!tr || !c), !tr && !c && !q && !sp.get('source_view') && !sp.get('id') ? ch : undefined);
  }
  if (Object.hasOwn(rEX, rel)) { const [d, x = ''] = rEX[rel]!.includes(':') ? rEX[rel]!.split(':') : [rel, rEX[rel]!]; return mk(d!, x); }
  if (s0 === 'tasks') return mk(s0, `${s1 === 'summary' ? 'inbox,waiting,flywheel,' : s1 === 'pipeline' ? 'flywheel,' : ''}settings`);
  if (s0 === 'agents') return mk(s0, 'settings');
  if (rel === 'settings' || rel === 'settings/raw') return mk(rel === 'settings' && sp.get('view')?.trim().toLowerCase() === 'schema' ? 'settings:schema' : s0);
  return Object.hasOwn(rRT, s0) ? mk(s0, rRT[s0]) : null;
}

export function createReadCache(o: ReadCacheOptions = {}): ReadCache {
  const rb = (o.baseUrl ?? o.client?.baseUrl ?? '').trim().replace(/\/+$/, ''), u0 = /^https?:\/\//i.test(rb) ? new URL(rb) : null,
    org = o.baseOrigin || u0?.origin || globalThis.location?.origin || 'http://imp.local', bp = rBP(rb),
    cHasBp = !!bp && !o.transport && rBP(o.client?.baseUrl) === bp,
    apiU = (ca: string, abs = false) => abs ? `${org}${bp}${ca}` : `${cHasBp ? '' : bp}${ca}`,
    passU = (raw: string) => /^https?:\/\//i.test(raw) || !bp ? raw : cHasBp ? (raw === bp ? '/' : raw.startsWith(`${bp}/`) && (raw.startsWith(`${bp}/api/`) || !raw.startsWith('/api/')) ? raw.slice(bp.length) : raw) : (raw.startsWith('/api/') && !raw.startsWith(`${bp}/api/`) ? `${bp}${raw}` : raw),
    maxL1Bytes = Math.max(0, Math.min(MAX_L1_CACHE_BYTES, o.maxL1Bytes ?? MAX_L1_CACHE_BYTES)),
    maxE = Math.max(0, o.maxL1Entries ?? RC_MAX_ITEMS), max1 = Math.max(0, Math.min(maxL1Bytes || RC_MAX_ENTRY, o.maxEntryBytes ?? RC_MAX_ENTRY)),
    slMs = Math.max(0.5, Math.min(MAX_P2_CHECKPOINT_SLICE_MS, o.p2SliceBudgetMs ?? MAX_P2_CHECKPOINT_SLICE_MS)), grMs = Math.max(0, o.bootGraceMs ?? 1500),
    onl = o.isOnline ?? (() => globalThis.navigator?.onLine !== false), now = o.now ?? (() => globalThis.performance?.now?.() ?? Date.now()),
    inp = o.isInputPending ?? (() => !!(globalThis.navigator as { scheduling?: { isInputPending?(): boolean } })?.scheduling?.isInputPending?.()),
    idle = o.scheduleIdle ?? ((cb: () => void) => {
      const g = globalThis as { requestIdleCallback?(f: () => void, x?: { timeout: number }): number; cancelIdleCallback?(i: number): void; document?: { readonly visibilityState?: string; addEventListener?(t: string, f: () => void): void; removeEventListener?(t: string, f: () => void): void } }, d = g.document;
      let rid: number | null = null, tid: ReturnType<typeof setTimeout> | null = null, done = false, onV: (() => void) | null = null;
      const off = () => { if (onV) { rTry(() => d?.removeEventListener?.('visibilitychange', onV!)); onV = null; } },
        run = () => { if (done) return; done = true; rid = null; tid = null; off(); cb(); };
      if (g.requestIdleCallback && d?.visibilityState !== 'hidden') {
        const r = g.requestIdleCallback(run, { timeout: 250 });
        if (!done) {
          rid = r;
          if (d?.addEventListener) {
            onV = () => { if (done || d.visibilityState !== 'hidden') return; if (rid !== null) { g.cancelIdleCallback?.(rid); rid = null; } off(); if (!done && tid === null) tid = setTimeout(run, 16); };
            rTry(() => d.addEventListener!('visibilitychange', onV!));
          }
        }
        return () => { done = true; off(); if (rid !== null) { g.cancelIdleCallback?.(rid); rid = null; } if (tid !== null) { clearTimeout(tid); tid = null; } };
      }
      tid = setTimeout(run, 16);
      return () => { done = true; if (tid !== null) { clearTimeout(tid); tid = null; } };
    }),
    fbC = o.transport || o.client ? null : createImpClient(),
    send: ReadCacheTransport = (u, i) => o.transport ? o.transport(u, i) : (o.client ?? fbC)!.fetch(u, i),
    resB = (ok: boolean, status = 0, etag = '', payload: BootResponsePayload | null = null): FetchBootResult => ({ ok, status, notModified: status === 304, etag, payload });
  let def = rId(o.defaultStoreId), dead = false, gep = 1, deg = false, p0 = 0, busy = false, cP2: (() => void) | null = null,
    v1Rt: V1ReadCacheRuntime | null = null, v1Ld: Promise<V1ReadCacheRuntime> | null = null, v1Bs: ReadCacheStoreBasesInput = o.storeBases,
    bq = 0, b3 = 0, bs = 0, py = 0, pd = 0, pm = 0, fr = 0, ap = 0;
  const ct = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    l1 = new Map<string, RcEntry>(), l2s = new Map<string, OfflineCache>(), bks = new Map<string, RcBucket>(),
    v1Q: [number, (rt: V1ReadCacheRuntime | null) => void][] = [],
    fly = new Map<string, { p: Promise<readonly [number, string, HeadersInit, string | ArrayBuffer | null, string, boolean]>; ac: AbortController; w: number }>(),
    pq: { k: string | null; f: () => void | Promise<void>; x?: 1 }[] = [], pk = new Map<string, (typeof pq)[0]>(), ws: (() => void)[] = [];
  if (o.l2) l2s.set(def, o.l2);

  const mDeg = (r: string) => { if (!deg) { deg = true; rTry(() => o.onDegraded?.(r)); } },
    cls = (u: string) => classifyReadRoute(u, { baseOrigin: org, basePath: bp, defaultStoreId: def }),
    l2Of = (s: string) => { const c = l2s.get(s); return c && (!c.partition.storeId || c.partition.storeId === s) ? c : null; },
    bkt = (s?: string | null): RcBucket => {
      const id = rId(s, def); let b = bks.get(id);
      if (!b) bks.set(id, b = { id, ep: 1, uid: null, sv: null, vs: null, vh: null, bid: '', lbid: '', re: '', pbr: false, rg: 0, hsq: 0, sq: 0, rs: 0, sse: false, drp: false, ok: false, vb: false, rst: false, ut: false, gr: -1, mf: 0, mg: 0, dt: new Map(), dr: new Map(), vr: new Map(), dc: new Map(), unc: new Set(), be: new Map(), bd: new Map(), bk: new Set(), bf: null, cu: null });
      return b;
    },
    del = (k: string) => { const e = l1.get(k); if (e) { l1.delete(k); ct[8]! -= e.n; } },
    ev1 = () => l1.size ? (del(l1.keys().next().value!), ct[7]!++, true) : false,
    wL1 = (s: string, fn?: (e: RcEntry) => boolean) => { if (!fn) v1Rt?.k(s); l1.forEach((e, k) => { if (k.startsWith(`${s}\0`) && (!fn || fn(e))) del(k); }); },
    put = (e: RcEntry) => {
      del(e.k); if (dead || !maxE || e.n > max1 || e.n > maxL1Bytes) return false;
      while ((l1.size + ct[9]!) && (ct[8]! + e.n > maxL1Bytes || l1.size + ct[9]! >= maxE)) if (!ev1() && !v1Rt?.v()) break;
      return l1.set(e.k, e), ct[8]! += e.n, true;
    },
    hasQ = () => pq.some((i) => !i.x),
    wake = () => { if (!busy && !hasQ()) ws.splice(0).forEach((r) => r()); },
    pump = (): void => {
      while (pq[0]?.x) pq.shift();
      if (dead || busy || cP2) return;
      if (!pq.length) return wake();
      if (p0) { pd++; return; }
      cP2 = idle(() => {
        cP2 = null; if (dead || p0 || inp()) { if (!dead) { pd++; if (!p0) pump(); } return; }
        busy = true;
        (async () => {
          for (let t0 = now(), n = 0, it: (typeof pq)[0] | undefined; !dead && (it = pq[0]);) {
            if (it.x) { pq.shift(); continue; }
            if (p0 || (n++ && (now() - t0 >= slMs || inp()))) { p0 ? pd++ : py++; break; }
            pq.shift(); if (it.k && pk.get(it.k) === it) pk.delete(it.k);
            const s = now(); try { await it.f(); } catch {} pm = Math.max(pm, now() - s);
          }
        })().finally(() => { busy = false; !dead && hasQ() ? pump() : wake(); });
      });
    },
    enq = (k: string | null, f: () => void | Promise<void>) => {
      if (dead) return () => {};
      const x = k ? pk.get(k) : undefined, r = x && !x.x ? (x.f = f, x) : (pq.push({ k, f }), pq.at(-1)!);
      if (k) pk.set(k, r); pump();
      return () => { r.x = 1; if (k && pk.get(k) === r) pk.delete(k); wake(); };
    },
    p0d = (d: number) => { p0 = Math.max(0, p0 + d); d > 0 && cP2 ? (cP2(), cP2 = null, pd++) : !p0 && pump(); },
    jOf = (e: RcEntry) => (e.j === undefined ? (e.j = JSON.parse(e.t) as JsonValue) : e.j),
    okF = (b: RcBucket, e: { uid: string; sv: number; vs: string }) => (!b.uid || (!!e.uid && (rUM(e.uid, b.uid) || (!!b.ut && rUM(b.uid, e.uid))))) && (!b.sv || !e.sv || e.sv === b.sv) && (!b.vs || !e.vs || e.vs === b.vs),
    putP2 = (b: RcBucket, qk: string, key: string, scopeKey: string, kind: 'read_cache' | 'boot_snapshot', uid: string, sv: number, mk: () => JsonValue | undefined) => {
      const { ep, sq } = b, gp = gep;
      if (!dead && l2Of(b.id)) enq(qk, async () => {
        const c = l2Of(b.id), payload = !dead && gep === gp && b.ep === ep && c ? mk() : undefined;
        if (c && payload !== undefined) try { (await c.putPage({ key, scopeKey, kind, payload, storeUid: b.ut ? null : (uid || b.uid), ...(sv > 0 && { schemaVersion: sv }), asOfSeq: sq })) ? ct[6]!++ : c.storageDegraded && mDeg(kind); } catch { mDeg(kind); }
      });
    },
    syncFence = (f: Parameters<ReadCache['syncFence']>[0], etTok = false): boolean => {
      if (dead) return false;
      const b = bkt(f.storeId), u = f.storeUid?.trim() || null, sv = rU(f.schemaVersion) && f.schemaVersion > 0 ? f.schemaVersion : null,
        tok = etTok && u?.length === 12,
        sf = (adoptUnboundPages?: boolean) => { if (!f.skipL2 && !b.ut) void l2Of(b.id)?.syncStoreFence({ ...(b.uid && { storeUid: b.uid }), ...(b.sv && { schemaVersion: b.sv }), ...(adoptUnboundPages && { adoptUnboundPages }), pagesAndBlobsOnly: true }).catch(() => mDeg('fence')); },
        sameU = !u || !b.uid || (etTok ? rUM(u, b.uid) : b.ut ? rUM(b.uid, u) : u === b.uid),
        reason = !sameU ? 'store_uid' : sv && b.sv && sv !== b.sv ? 'schema_version' : null;
      if (reason) {
        const [pu, ps] = [b.uid, b.sv];
        fr++; b.ep++; b.uid = u ?? b.uid; b.ut = u ? tok : b.ut; b.sv = sv; b.bid = b.lbid = b.re = ''; b.pbr = false; b.bf = null; b.cu = null; b.rg = b.hsq = b.sq = b.rs = 0; b.ok = b.vb = b.rst = false; b.gr = -1;
        [b.dr, b.vr, b.dc, b.unc, b.dt, b.be, b.bd, b.bk].forEach((m) => m.clear()); wL1(b.id);
        if (!f.skipL2) void (b.ut ? l2Of(b.id)?.clearRemoteCache() : l2Of(b.id)?.syncStoreFence({ ...(b.uid && { storeUid: b.uid }), ...(b.sv && { schemaVersion: b.sv }), pagesAndBlobsOnly: true }))?.catch(() => mDeg('fence'));
        return rTry(() => o.onFenceReset?.({ storeId: b.id, reason, prevStoreUid: pu, nextStoreUid: b.uid, prevSchemaVersion: ps, nextSchemaVersion: sv })), true;
      }
      const upg = !!u && !!b.ut && !etTok, bind = (!!u && !b.uid) || upg || (!!sv && !b.sv);
      if (u && (!b.uid || upg)) { b.uid = u; b.ut = tok; }
      if (sv) b.sv = sv;
      if (bind) { wL1(b.id, (e) => !okF(b, e)); sf(true); }
      return false;
    },
    bindV = (b: RcBucket, vs: string) => {
      if (vs && b.vs && b.vs !== vs) {
        b.ep++; b.vh = null; b.vb = false; b.gr = -1; [b.vr, b.be, b.bd].forEach((m) => m.clear()); wL1(b.id);
        void l2Of(b.id)?.clearRemoteCache({ includeBlobs: false }).catch(() => mDeg('viewer'));
      }
      if (vs) b.vs = vs;
    },
    markUnc = (b: RcBucket, sn: Set<string>) => {
      b.dr.forEach((_, k) => !sn.has(k) && b.unc.add(k));
      wL1(b.id, (e) => (!sn.has(e.d) && b.unc.add(e.d), false));
    },
    effX = (b: RcBucket, x: string) => x === 'channels' && b.dr.has(rCR) ? rCR : x === rPL && b.dr.has(rPG) ? rPG : x,
    exOf = (b: RcBucket, dom: string, xs: readonly string[], vd: readonly string[]) => {
      const out = xs.map((x) => effX(b, x));
      if (dom.startsWith('feed:') && vd.length > 1 && b.dr.has(rSW)) out.push(rSW);
      return out;
    },
    clrDt = (b: RcBucket, k: string, g = 1e18) => { if ((b.dt.get(k)?.g ?? 1e18) <= g) b.dt.delete(k); },
    sweepDt = (b: RcBucket, all = false) => { if (!b.mf && b.dt.size) b.dt.forEach((d, k) => { if (d.sq <= b.sq || (all && d.sq === Infinity)) b.dt.delete(k); }); },
    dtHit = (b: RcBucket, d: string, cg: number) => (b.dt.get(d)?.g ?? 0) > cg || (b.dt.get(d.replace(/:.*/, ':'))?.g ?? 0) > cg,
    onRst = (b: RcBucket, nb?: string, nre?: string) => {
      b.rg++; b.rst = true; b.lbid = ''; b.pbr = false;
      if (nb !== undefined) b.bid = nb;
      if (nre !== undefined) b.re = nre;
      b.rs = 0; b.vb = false; [b.dr, b.vr, b.be, b.bd].forEach((m) => m.clear());
      wL1(b.id, (e) => { e.et = ''; return false; });
      b.bk.forEach((k) => void l2Of(b.id)?.deletePage(RC_BOOT_PFX + k).catch(() => {}));
    },
    rstEpoch = (b: RcBucket, e: RcEntry, f2: boolean) =>
      b.re ? e.re !== b.re
        : e.re ? (b.ok || !!(b.bid && e.bid !== b.bid))
          : !!(b.bid && e.bid && e.bid !== b.bid) || (f2 && (!!(b.bid && !e.bid) || (b.ok && !b.bid && !b.rs && b.sq !== e.sq))),
    preRst = (b: RcBucket, e: RcEntry, f2: boolean) =>
      e.rg < b.rg || b.pbr || (f2 && b.rst) || rstEpoch(b, e, f2) ||
      Object.entries(e.drs).some(([dk, dv]) => b.dr.has(dk) && b.dr.get(dk)! < dv) ||
      (e.vb && b.vb && Object.entries(e.vrs).some(([vk, vv]) => b.vr.has(vk) && b.vr.get(vk)! < vv)),
    ok = (b: RcBucket, e: RcEntry, f2: boolean) => {
      const ex = exOf(b, e.d, e.x, e.vd);
      return okF(b, e) && b.ok && !b.mf && (b.dt.get('*')?.g ?? 0) <= e.cg && (b.sse || (e.bt && !f2 && !b.drp && now() <= b.gr)) &&
        !preRst(b, e, f2) &&
        ![e.d, ...ex].some((d) => dtHit(b, d, e.cg)) &&
        !e.vd.some((v) => (b.dt.get(`v:${v}`)?.g ?? 0) > e.cg) &&
        !['*', e.d, ...ex].some((d) => b.unc.has(d)) &&
        b.dr.get(e.d) === e.dr && ex.every((x) => Object.hasOwn(e.drs, x) && (b.dr.get(x) ?? 0) === e.drs[x]) &&
        e.vd.every((v) => !(e.vb || !b.vb) || (b.vr.get(v) ?? 0) === (e.vrs[v] ?? 0)) &&
        (!e.vd.length || !b.vb || e.vb || e.vr === e.vd.reduce((a, v) => a + (b.vr.get(v) ?? 0), 0));
    },
    mkE = (d: RouteRevDescriptor, b: RcBucket, dom: string, uid: string, sv: number, vs: string, et: string, dr: number, vr: number, t: string, j: JsonValue | undefined, bt: boolean, sn?: RcSnap): RcEntry => {
      const drs: Record<string, number> = Object.create(null), vrs: Record<string, number> = Object.create(null), vd = d.viewerDomains;
      drs[dom] = dr;
      exOf(b, dom, d.extraDomains, vd).forEach((x) => {
        drs[x] = sn
          ? (x in sn.drs ? (sn.drs[x]! >= 0 ? sn.drs[x]! : (b.dc.get(x) ?? 0) === sn.dc[x] ? (b.dr.get(x) ?? 0) : -1) : -1)
          : (b.dr.get(x) ?? 0);
      });
      vd.forEach((v) => { vrs[v] = vd.length === 1 ? vr : (sn ? (sn.vrs[v] ?? 0) : (b.vr.get(v) ?? 0)); });
      return { k: `${d.storeId}\0${d.canonicalUrl}`, u: d.canonicalUrl, sk: d.scopeKey, p2: d.persistL2, d: dom, x: d.extraDomains, vd, uid, sv, vs, et, dr, vr, drs, vrs, vb: bt || (sn ? sn.vb : b.vb) || vd.length <= 1, sq: sn ? sn.sq : b.sq, rs: sn ? sn.rs : b.rs, bid: sn ? sn.bid : b.bid, re: sn ? sn.re : b.re, rg: sn ? sn.rg : b.rg, cg: sn ? sn.cg : b.mg, bt, t, ...(j !== undefined && { j }), n: utf8ByteLength(t) };
    },
    saveE = (b: RcBucket, e: RcEntry) => put(e) && (e.p2 && putP2(b, `${e.k}:p`, RC_PFX + e.u, e.sk, 'read_cache', e.uid, e.sv, () => {
      try { return okF(b, e) && e.rg === b.rg ? [e.d, e.vs, e.et, e.vr, e.drs, e.vrs, e.vb, e.rs, jOf(e), e.bid || b.bid, e.re || b.re] as unknown as JsonValue : undefined; } catch { return undefined; }
    }), true),
    saveB = (b: RcBucket, bk: string, et: string, vs: string, p: BootResponsePayload) => {
      const re = b.re || p.rev_epoch || '';
      if (byteLen([et, vs, p, b.bid, re] as unknown as JsonValue) <= MAX_BOOT_SNAPSHOT_BYTES) putP2(b, `${b.id}\0bt:${bk}`, RC_BOOT_PFX + bk, 'rc:boot', 'boot_snapshot', p.store_uid, p.schema_version, () => b.be.get(bk) === et ? [et, vs, p, b.bid, b.re || p.rev_epoch || ''] as unknown as JsonValue : undefined);
    },
    parseL2 = (d: RouteRevDescriptor, b: RcBucket, rec: CachedPageRecord | null): RcEntry | null => {
      const a = rec?.payload, drs = Array.isArray(a) ? rRev(a[4]) : null, dom = Array.isArray(a) && isStr(a[0]) ? a[0] : '';
      if (!rec || !Array.isArray(a) || !dom || !isStr(a[1]) || !isStr(a[2]) || !rU(a[3]) || !drs || !rU(drs[dom])) return null;
      const j = (a[8] ?? null) as JsonValue, e = Object.assign(mkE(d, b, dom, rec.storeUid || parseDomainRevEtag(a[2])?.storeUid || '', rec.schemaVersion, a[1], a[2], drs[dom]!, a[3], JSON.stringify(j), j, false), { drs, vrs: rRev(a[5]), vb: a[6] === true, sq: rec.asOfSeq, rs: rU(a[7]) ? a[7] : 0, bid: isStr(a[9]) ? a[9] : '', re: isStr(a[10]) ? a[10] : '', rg: b.rg, cg: 0, f2: true });
      return okF(b, e) ? e : null;
    },
    loadL2 = async (d: RouteRevDescriptor, b: RcBucket): Promise<RcEntry | null> => {
      if (!d.persistL2 || !l2Of(d.storeId)) return null;
      try { return parseL2(d, b, await l2Of(d.storeId)!.getPage<unknown>(RC_PFX + d.canonicalUrl)); }
      catch { return mDeg('l2'), null; }
    },
    commitBoot = (sid: string, p: BootResponsePayload, et: string, vs0: string, bk: string, is304: boolean, lbid = '', lre = '') => {
      const b = bkt(sid), vs = vs0 || parseDomainRevEtag(et)?.viewerScope || b.vs || '', ent = Object.entries(p.domain_revs),
        nre = (p.rev_epoch ?? lre ?? '').trim();
      syncFence({ storeId: sid, storeUid: p.store_uid, schemaVersion: p.schema_version }); bindV(b, vs); b.bk.add(bk);
      if (is304 && lbid && !b.bid) b.lbid = lbid;
      const epRot = !is304 && (b.re ? nre !== b.re : ((b.pbr && !nre) || ((b.vb || b.ok) && !!nre)));
      const rol = epRot || (!is304 && (
        ent.some(([k, v]) => b.dr.has(k) && v < b.dr.get(k)!) ||
        (b.vb && Object.entries(p.viewer_revs).some(([k, v]) => b.vr.has(k) && v < b.vr.get(k)!))
      ));
      if (!is304) b.pbr = false;
      if (rol) onRst(b, undefined, nre);
      else if (nre && !b.re) {
        b.re = nre;
        wL1(sid, (e) => {
          if (e.re !== nre) {
            if (e.re || e.f2 || (b.bid && e.bid && e.bid !== b.bid)) { e.et = ''; e.rg = -1; }
            else if (e.rg === b.rg) { e.re = nre; saveE(b, e); }
          } else if (b.bid && e.rg === b.rg && e.bid !== b.bid) e.bid = b.bid;
          return false;
        });
      } else if (!nre && !b.re) {
        wL1(sid, (e) => { if (e.re) { e.et = ''; e.rg = -1; } return false; });
      } else if (nre && b.re === nre && b.bid) {
        wL1(sid, (e) => { if (e.rg === b.rg && e.re === nre && e.bid !== b.bid) e.bid = b.bid; return false; });
      }
      if (b.unc.delete('*')) markUnc(b, new Set(ent.map(([k]) => k)));
      const keep = is304 || (!rol && b.sq > p.as_of_seq), gap = !is304 && b.hsq > Math.max(b.sq, p.as_of_seq);
      b.sq = is304 ? Math.max(b.sq, p.as_of_seq, b.hsq) : keep ? b.sq : p.as_of_seq;
      if (!gap) b.hsq = 0;
      ent.forEach(([k, v]) => { b.dr.set(k, keep ? Math.max(b.dr.get(k) ?? 0, v) : v); b.unc.delete(k); });
      b.rs = rSum(b.dr); Object.entries(p.viewer_revs).forEach(([k, v]) => b.vr.set(k, keep ? Math.max(b.vr.get(k) ?? 0, v) : v));
      b.vb = true; gap ? (b.ok = false, b.unc.add('*')) : (b.ok = true);
      if (!gap) sweepDt(b, true);
      if (!b.drp && !gap) b.gr = now() + grMs; b.bd.set(bk, p);
      if (et) { b.be.set(bk, et); if (!is304) saveB(b, bk, et, vs, p); }
      const sd = !is304 && !gap && isObj(p.active_seed) && p.active_seed.seed_truncated !== true && isStr(p.active_seed.view) ? p.active_seed : null, vw = sd ? sd.view as string : '',
        putS = (rel: string, v: JsonValue) => {
          if (isObj(v) && v.truncated === true) return;
          const d = cls(rWS(rel, sid, def)), t = d ? JSON.stringify(v) : '';
          if (!d || utf8ByteLength(t) > max1) return;
          const dr = b.dr.get(d.domain) ?? 0, vr = d.viewerDomains.reduce((a, i) => a + (b.vr.get(i) ?? 0), 0), pr = l1.get(`${d.storeId}\0${d.canonicalUrl}`);
          if (saveE(b, mkE(d, b, d.domain, p.store_uid, p.schema_version, vs, pr?.et && okF(b, pr) && pr.rg === b.rg && pr.dr === dr && pr.vr === vr && pr.t === t ? pr.et : '', dr, vr, t, v, true))) bs++;
        };
      if (vw === rCV && sd) {
        const ch = rId(isStr(sd.channel) ? sd.channel : '', 'main'), chs = Array.isArray(sd.channels) ? sd.channels as JsonValue[] : null;
        if (chs) putS('channels', { channels: chs });
        if (isObj(sd.feed) && sd.feed.truncated !== true) {
          const fd: Record<string, JsonValue> = { ...(sd.feed as Record<string, JsonValue>), ...(chs && sd.feed.channels === undefined ? { channels: chs } : {}) };
          const m = fd.has_more === true;
          const nc = fd.next_cursor;
          if (!m || (Array.isArray(fd.posts) && fd.posts.length >= 25)) for (const s of !m || (isObj(nc) && Number.isFinite(nc.before_ts) && isStr(nc.before_id) && nc.before_id.trim()) ? ['&limit=25', '', '&limit=50', '&limit=75'] : ['&limit=25']) putS(`feed?channel=${encodeURIComponent(ch)}${s}`, fd);
        }
      } else if (sd && (vw === 'tasks' || vw === 'inbox') && isObj(sd[vw])) {
        const sub = sd[vw] as Record<string, JsonValue>, rows = sub[vw === 'tasks' ? 'tasks' : 'items'];
        putS(`${vw}?limit=40`, sub); if (sub.has_more !== true && (!Array.isArray(rows) || rows.length < 40)) putS(vw, sub);
      } else if (sd && rDR[vw] && isObj(sd[vw])) putS(rDR[vw]!, sd[vw] as JsonValue);
      rTry(() => o.onBootPayload?.(p, sid));
    },
    fetchBoot: ReadCache['fetchBoot'] = async (bo) => {
      if (dead) return resB(false);
      if (bo?.signal?.aborted) throw rAb();
      const sid = rId(bo?.storeId, def), v = resolveBootViewName(bo?.view), ch = v === rCV ? rId(bo?.channel, 'main') : v === 'none' ? bo?.channel?.trim() ?? '' : '', bk = `${v}:${ch}`, b = bkt(sid);
      if (b.bf?.k === bk) return ct[5]!++, b.bf.p;
      const sl = b.bf = { k: bk, v, ch, p: (async (): Promise<FetchBootResult> => {
        const [gp, bep, brg, sbid, sre, hadPbr] = [gep, b.ep, b.rg, b.bid || b.lbid, b.re, b.pbr],
          rot = () => (!hadPbr && b.pbr) || !!(sbid && b.bid && b.bid !== sbid) || (b.rg !== brg && b.re !== sre);
        let pe = hadPbr ? '' : (b.be.get(bk) ?? ''), pvs = '', pp: BootResponsePayload | null = null, pbid = '', pre = pe ? sre : '';
        b.bk.add(bk);
        if (!pe && !b.rst && !b.pbr && l2Of(sid)) try {
          const a = (await l2Of(sid)!.getPage<unknown>(RC_BOOT_PFX + bk))?.payload, q = Array.isArray(a) && isStr(a[0]) && isStr(a[1]) ? rPB(a[2]) : null,
            ab = Array.isArray(a) && isStr(a[3]) ? a[3] : '', are = (Array.isArray(a) && isStr(a[4]) ? a[4] : '') || q?.rev_epoch || '',
            epOk = b.re ? are === b.re : (!b.bid || ab === b.bid) && (!are || (!b.ok && !b.vb));
          if (q && !b.rst && !b.pbr && epOk && okF(b, { uid: q.store_uid, sv: q.schema_version, vs: (a as string[])[1]! })) [pe, pvs, pp, pbid, pre] = [(a as string[])[0]!, (a as string[])[1]!, q, ab, are];
        } catch { mDeg('boot'); }
        bq++; p0d(1);
        const r = await send(apiU(`/api/boot?${new URLSearchParams({ view: v, ...(ch && { channel: ch }), ...(sid !== def && { store_id: sid }) })}`), { credentials: 'same-origin', cache: 'no-cache', headers: { accept: 'application/json', ...(pe && { 'if-none-match': pe }) }, signal: bo?.signal ?? null }).finally(() => p0d(-1));
        if (dead || gep !== gp) return resB(false, r.status);
        if (r.status === 401) return await purgeAuth(), resB(false, 401);
        const et = r.headers.get('etag')?.trim() ?? '', h = b.rg === brg ? (b.bd.get(bk) ?? pp) : null;
        if (r.status === 304) return b3++, h && b.ep === bep && !b.pbr && !rot() && (b.re ? pre === b.re : (!pre || !b.vb) && (!b.bid || !pbid || pbid === b.bid)) && commitBoot(sid, h, et || pe, pvs, bk, true, pbid, pre), resB(true, 304, et || pe, h);
        const q = r.ok ? rPB(await r.json().catch(() => null)) : null;
        return q && !dead && gep === gp ? (!rot() && commitBoot(sid, q, et, '', bk, false), resB(true, 200, et, q)) : resB(false, r.status, et);
      })().finally(() => { if (b.bf === sl) b.bf = null; }) };
      return sl.p;
    },
    request: ReadCache['request'] = async (input, init) => {
      const sig = init?.signal, m = (init?.method ?? 'GET').toUpperCase(), abs = /^https?:\/\//i.test(input);
      if (sig?.aborted) throw rAb();
      if (dead && init?.cache === 'only-if-cached') return new Response(null, { status: 504, headers: { 'cache-control': 'no-store' } });
      if (dead || m === 'HEAD') return send(passU(input), init);
      if (m !== 'GET') {
        if (m === 'POST' && input.includes('/api' + '/v1/')) return (v1Rt ?? await loadV1()).r(input, init);
        let u: URL | null = null; try { u = new URL(input, org); } catch {}
        if (u && (u.origin !== org || (bp && !u.pathname.startsWith(`${bp}/`) && (abs || !u.pathname.startsWith('/api/'))))) return send(input, init);
        const p = u ? rStrip(u.pathname, bp) : '', rel = p.startsWith('/api/') ? p.slice(5) : '', sp = u?.searchParams, s0 = rel.split('/')[0] ?? '', tu = passU(input);
        if ((rel === 'read' && !sp?.has('channel')) || rel === 'views/triggers/presence' || rRO.has(s0) || (s0 === 'ui' && rel !== 'ui/construct')) return send(tu, init);
        let cm: string[] | null = null, isRm = false;
        if (rel === 'commit' && isStr(init?.body)) try { const raw = (JSON.parse(init.body) as { ops?: unknown[] })?.ops, ops = Array.isArray(raw) ? raw.map(rTOp) : []; if (ops.length && ops.every((op) => op?.table === 'ui_read_markers')) { cm = [...new Set(ops.flatMap((op) => rRmD(op!)).map((x) => `v:${x}`))]; isRm = true; } } catch {}
        else if (rel === 'reply') {
          let ch = '', tid = '', nid = '';
          if (isStr(init?.body)) try { const j = JSON.parse(init.body) as Record<string, unknown>; if (isObj(j)) { ch = isStr(j.channel) ? j.channel.trim() : ''; tid = isStr(j.thread_id) ? j.thread_id.trim().replace(/^node:/, '') : ''; nid = isStr(j.node_id) ? j.node_id.trim().replace(/^node:/, '') : ''; } } catch {}
          cm = [...rL('channels,inbox,waiting,threads,tasks'), ch ? `feed:${ch}` : 'feed:', ...(tid ? [`thread:${tid}`] : (!nid && ch) ? [] : ['thread:'])];
        } else if (rel === 'read') {
          const ch = rId(sp!.get('channel'), 'main'), tr = (sp?.get('thread_root_id') ?? sp?.get('thread_id') ?? '').trim().replace(/^node:/, '');
          cm = [`feed:${ch}`, `v:feed:${ch}`, 'v:channels', ...rL('channels,inbox,waiting,threads'), ...(tr ? [`thread:${tr}`, `v:thread:${tr}`] : ['thread:'])];
        } else if (/^channels\/[^/]+$/.test(rel)) {
          let ch = ''; try { ch = decodeURIComponent(rel.slice(9)).trim(); } catch {}
          if (ch) cm = [...rL('channels,channels:registry,inbox,waiting,threads,thread:'), `feed:${ch}`];
        }
        const b = bkt(sp?.get('store_id')),
          tg = cm ?? (rel === 'ui/construct' ? rL('views,shell') : /^(plugins\/widgets\/[^/]+\/(action|store)|views\/action|agents\/sessions)(\/|$)/.test(rel) ? ['*'] : Object.hasOwn(rMD, s0) ? rL(rMD[s0]) : ['*']),
          g0 = ++b.mg, sq0 = b.sq, prev = tg.map((x) => [x, b.dt.get(x)] as const);
        tg.forEach((x) => b.dt.set(x, { g: g0, sq: b.dt.get(x)?.sq ?? 0 }));
        b.mf++; let st = 0, msq = 0;
        try { const r = await send(tu, init); st = r.status; if (!isRm) msq = await rMsq(r); return r; }
        finally {
          b.mf--; const g = ++b.mg;
          if (st === 401 || (rel === 'auth/logout' && st > 0 && st < 400)) void purgeAuth();
          else if (!st || st < 400 || st === 409 || st >= 500) {
            const wsq = !isRm && st >= 200 && st < 300 && msq > sq0 ? msq : Infinity;
            tg.forEach((x) => b.dt.set(x, { g, sq: Math.max(b.dt.get(x)?.sq ?? 0, wsq) }));
            sweepDt(b);
          } else {
            prev.forEach(([x, pv]) => { if (b.dt.get(x)?.g === g0) pv ? b.dt.set(x, pv) : b.dt.delete(x); });
            sweepDt(b);
          }
        }
      }
      const hdrs = new Headers(init?.headers), fc = hdrs.get(FORCE_REVALIDATE_HEADER) === '1', inm = hdrs.get('if-none-match'), d = cls(input);
      if (fc) hdrs.delete(FORCE_REVALIDATE_HEADER);
      if (!d) return send(passU(input), fc ? { ...init, headers: hdrs } : init);
      const b = bkt(d.storeId), k = `${d.storeId}\0${d.canonicalUrl}`, rel = d.canonicalUrl.slice(5), bf = b.bf,
        cRes = (e: RcEntry, src: 'l1' | 'l2' | 'offline') => {
          const hit = etagHit(inm, e.et);
          src === 'l1' ? (reinsertTail(l1, e.k, e), ct[hit ? 1 : 0]!++) : src === 'l2' && (e.f2 = false, put(e), ct[2]!++);
          return new Response(hit ? null : e.t, { status: hit ? 304 : 200, headers: rHdr(src, e.et) });
        };
      let h = l1.get(k) ?? null, hf2 = !!h?.f2; if (h && !okF(b, h)) { del(k); h = null; hf2 = false; }
      if (h && !fc && ok(b, h, hf2)) { if (hf2) h.f2 = false; return cRes(h, hf2 ? 'l2' : 'l1'); }
      if (h && hf2 && !fc && bf && !onl()) return cRes(h, 'offline');
      if (!h) {
        const e2 = await loadL2(d, b); if (sig?.aborted) throw rAb();
        const s = l1.get(k), sf2 = !!s?.f2; if (s && !fc && ok(b, s, sf2)) { if (sf2) s.f2 = false; return cRes(s, sf2 ? 'l2' : 'l1'); }
        if (e2) { h = e2; hf2 = true; if (!fc && ok(b, e2, true)) return cRes(e2, 'l2'); if (!fc && bf && !onl()) return cRes(e2, 'offline'); }
      }
      if (!h && !fc && bf && ((bf.v === rCV && (rel === 'channels' || d.feedChannel === bf.ch)) || ((bf.v === 'tasks' || bf.v === 'inbox') && (rel === bf.v || rel === `${bf.v}?limit=40`)) || rel === rDR[bf.v])) {
        await bf.p.catch(() => null); if (sig?.aborted) throw rAb();
        const s = l1.get(k); if (s && ok(b, s, false)) return cRes(s, 'l1');
      }
      const fk = `${gep}\0${b.ep}\0${b.rg}\0${b.mg}\0${b.vs ?? ''}\0${k}`; let sl = fly.get(fk);
      if (sl) { ct[5]!++; sl.w++; } else {
        const ac = new AbortController(), [gp, bep, mg] = [gep, b.ep, b.mg], rstH = !!h && preRst(b, h, hf2),
          sn: RcSnap = { drs: Object.create(null), vrs: Object.create(null), dc: Object.create(null), vb: b.vb, sq: b.sq, rs: b.rs, bid: b.bid, re: b.re, rg: b.rg, cg: mg },
          snapD = (x: string) => { sn.drs[x] = b.dr.has(x) ? b.dr.get(x)! : (b.ok || !b.bf) ? 0 : -1; sn.dc[x] = b.dc.get(x) ?? 0; };
        exOf(b, d.domain, d.extraDomains, d.viewerDomains).forEach(snapD);
        if (!b.ok && b.bf) {
          if (d.extraDomains.includes('channels')) snapD(rCR);
          if (d.extraDomains.includes(rPL)) snapD(rPG);
          if (d.domain.startsWith('feed:') && d.viewerDomains.length > 1) snapD(rSW);
        }
        d.viewerDomains.forEach((v) => { sn.vrs[v] = b.vr.get(v) ?? 0; });
        if (!hdrs.has('accept')) hdrs.set('accept', 'application/json');
        if (rstH) hdrs.delete('if-none-match'); else if (h?.et && okF(b, h)) hdrs.set('if-none-match', h.et);
        const cur = sl = { ac, w: 1, p: (async (): Promise<readonly [number, string, HeadersInit, string | ArrayBuffer | null, string, boolean]> => {
          p0d(1); let r: Response;
          try { r = await send(apiU(d.canonicalUrl, abs), { ...init, cache: 'no-cache', method: 'GET', headers: hdrs, signal: ac.signal }); }
          catch (e) { if ((e as Error)?.name !== 'AbortError' && h && okF(b, h) && !onl()) return [200, 'OK', rHdr('offline', h.et), h.t, h.et, true]; throw e; }
          finally { p0d(-1); }
          const rh: [string, string][] = [...r.headers], et = r.headers.get('etag')?.trim() ?? '', ns = /(?:^|,)\s*no-store\b/i.test(r.headers.get('cache-control') ?? ''), can = () => !dead && gep === gp && b.ep === bep && b.rg === sn.rg && !b.mf && b.mg === mg,
            commit = (pe: ParsedDomainRevEtag | null, dom: string, t: string, j?: JsonValue, fb?: RcEntry) => {
              if (pe) {
                syncFence({ storeId: d.storeId, storeUid: pe.storeUid }, true); bindV(b, pe.viewerScope);
                b.dr.set(dom, Math.max(b.dr.get(dom) ?? -1, pe.domainRev)); b.unc.delete(dom);
                if (d.viewerDomains.length === 1) { b.vr.set(d.viewerDomains[0]!, Math.max(b.vr.get(d.viewerDomains[0]!) ?? -1, pe.viewerRev)); clrDt(b, `v:${d.viewerDomains[0]!}`, mg); }
                b.rs = rSum(b.dr); clrDt(b, dom, mg);
              }
              const e = mkE(d, b, dom, (pe ? b.uid || pe.storeUid : fb!.uid), b.sv ?? fb?.sv ?? 0, pe?.viewerScope ?? fb!.vs, pe?.raw ?? fb!.et, pe?.domainRev ?? fb!.dr, pe?.viewerRev ?? fb!.vr, t, j, false, { ...sn, rs: Math.max(sn.rs, b.rs), bid: b.bid || sn.bid || (fb?.bid ?? ''), re: b.re || sn.re || (fb?.re ?? '') });
              return saveE(b, e), e;
            };
          if (r.status === 401) return await purgeAuth(), [401, r.statusText, rh, await r.text().catch(() => ''), '', false];
          if (r.status === 304 && h && !rstH && okF(b, h)) { ct[3]!++; const e = can() && !ns ? commit(parseDomainRevEtag(et || h.et), h.d, h.t, h.j, h) : h; return [200, 'OK', rHdr('304', e.et), e.t, e.et, true]; }
          if ((r.status === 403 && !dead && gep === gp && b.ep === bep) || (r.status === 404 && can())) { del(k); void l2Of(d.storeId)?.deletePage(RC_PFX + d.canonicalUrl).catch(() => {}); }
          if (r.status === 200 && /json/i.test(r.headers.get('content-type') ?? '')) { ct[4]!++; const t = await r.text(), pe = can() && !ns ? parseDomainRevEtag(et) : null; if (pe) commit(pe, pe.domain, t); return [200, r.statusText, rh, t, et, false]; }
          return [r.status, r.statusText, rh, r.status === 204 || r.status === 304 ? null : await r.arrayBuffer(), et, false];
        })().finally(() => { if (fly.get(fk) === cur) fly.delete(fk); }) };
        fly.set(fk, cur);
      }
      const ref = sl, [s, st, rh, body, et, m3] = await (!sig ? ref.p : new Promise<Awaited<typeof ref.p>>((res, rej) => {
        const ab = () => { if (--ref.w <= 0) ref.ac.abort(); rej(rAb()); };
        sig.addEventListener('abort', ab, { once: true });
        ref.p.then(res, rej).finally(() => sig.removeEventListener('abort', ab));
      }));
      return s === 200 && etagHit(inm, et) ? new Response(null, { status: 304, headers: rHdr(m3 ? '304' : undefined, et) }) : new Response(body instanceof ArrayBuffer ? body.slice(0) : body, { status: s, statusText: st, headers: rh });
    },
    toP = <T>(e: RcEntry, fresh: boolean): ReadCachePeekResult<T> => ({ data: jOf(e) as T, etag: e.et, fresh, storeUid: e.uid, schemaVersion: e.sv, viewerScope: e.vs, domain: e.d, domainRev: e.dr, viewerRev: e.vr, bytes: e.n }),
    fbP = <T>(data: T, r: Response, domain = '', bytes = 0): ReadCachePeekResult<T> => ({ data, etag: r.headers.get('etag')?.trim() ?? '', fresh: true, storeUid: '', schemaVersion: 0, viewerScope: '', domain, domainRev: 0, viewerRev: 0, bytes }),
    peek: ReadCache['peek'] = <T = JsonValue>(u: string): ReadCachePeekResult<T> | null => {
      const d = dead ? null : cls(u), b = d && bkt(d.storeId), e = d && l1.get(`${d.storeId}\0${d.canonicalUrl}`);
      return !e || !b ? null : !okF(b, e) ? (del(e.k), null) : (reinsertTail(l1, e.k, e), toP<T>(e, ok(b, e, !!e.f2)));
    },
    getReadCache: ReadCache['getReadCache'] = async <T = JsonValue>(u: string): Promise<ReadCachePeekResult<T> | null> => {
      const h = peek<T>(u);
      if (h) return h;
      const d = dead ? null : cls(u), b = d && bkt(d.storeId);
      if (!d || !b) return null;
      const gp = gep, bep = b.ep, e = await loadL2(d, b);
      if (!e || dead || gep !== gp || b.ep !== bep) return null;
      const s = l1.get(e.k);
      if (s) return !okF(b, s) ? (del(e.k), null) : (reinsertTail(l1, e.k, s), toP<T>(s, ok(b, s, !!s.f2)));
      if (!okF(b, e)) return null;
      if (!b.pbr && (b.ok || b.rst || b.re || !e.re) && preRst(b, e, true)) { e.rg = -1; e.et = ''; }
      const fr = ok(b, e, true);
      if (fr) e.f2 = false;
      put(e);
      return toP<T>(e, fr);
    },
    hydrateRecord = (sid: string, rec: CachedPageRecord): void => {
      if (dead || !rec.key.startsWith(RC_PFX)) return;
      const d = classifyReadRoute(rec.key.slice(RC_PFX.length), { baseOrigin: org, basePath: bp, defaultStoreId: sid });
      if (!d || d.storeId !== sid || l1.has(`${sid}\0${d.canonicalUrl}`)) return;
      const b = bkt(sid), e = parseL2(d, b, rec);
      if (e) { e.f2 = true; if (!b.pbr && (b.ok || b.rst || b.re || !e.re) && preRst(b, e, true)) { e.rg = -1; e.et = ''; } put(e); }
    },
    stripL1Node = (nodeId: string): void => {
      if (dead || !nodeId) return;
      for (const e of l1.values()) {
        const s = stripNodeFromPayload(jOf(e), nodeId);
        if (s.changed) {
          const nt = JSON.stringify(s.next), nn = utf8ByteLength(nt);
          ct[8]! += nn - e.n; e.j = s.next; e.t = nt; e.n = nn;
        }
      }
      v1Rt?.n(nodeId);
    },
    drainV1 = (rt: V1ReadCacheRuntime | null) => { for (const [ep, f] of v1Q.splice(0)) f(rt && !dead && ep === gep ? rt : null); },
    loadV1 = (): Promise<V1ReadCacheRuntime> => (v1Ld ??= import('./direct_store.js').then((m) => (drainV1(v1Rt = m._rcV1([
      org, bp, () => [def, dead, gep, l1.size, max1, maxL1Bytes, maxE] as const, ct,
      onl, send, passU, l2Of, bkt, syncFence, bindV, p0d, enq, purgeAuth, mDeg, ev1, v1Bs,
    ])), v1Rt), (e) => { v1Ld = null; drainV1(null); throw e; })),
    rcBridge: RcL2Bridge = { peek, getReadCache, hydrateRecord, stripDeletedNode: stripL1Node },
    bindL2 = (c: OfflineCache | null, s?: string) => {
      const id = rId(s ?? c?.partition.storeId, def), prev = l2s.get(id);
      if (prev && prev !== c) rcBridgeByL2.delete(prev);
      if (c) { l2s.set(id, c); rcBridgeByL2.set(c, rcBridge); } else l2s.delete(id);
    },
    disc = (s?: string, drop = true) => { if (!dead) { const b = bkt(s); if (drop) { b.sse = false; b.drp = true; } b.ok = false; b.gr = -1; b.unc.add('*'); v1Rt?.d(s); } },
    wipe = () => { gep++; drainV1(null); v1Rt?.w(); cP2?.(); cP2 = null; pq.forEach((i) => { i.x = 1; }); pq.length = ct[8] = ct[9] = 0; pk.clear(); fly.forEach((s) => rTry(() => s.ac.abort())); fly.clear(); l1.clear(); bks.clear(); },
    purgeAuth = async () => { ap++; wipe(); const w = [...new Set(l2s.values())].map((c) => c.handleAuthRequired().catch(() => {})); wake(); rTry(() => o.onAuthPurged?.()); await Promise.all(w); },
    dispose = () => { if (!dead) { dead = true; wipe(); l2s.forEach((c) => rcBridgeByL2.delete(c)); l2s.clear(); wake(); } },
    isDeg = () => deg || [...l2s.values()].some((c) => c.storageDegraded);

  if (o.l2) rcBridgeByL2.set(o.l2, rcBridge);
  o.signal?.aborted ? dispose() : o.signal?.addEventListener('abort', dispose, { once: true });
  return Object.freeze<ReadCache>({
    maxL1Bytes, get l1Bytes() { return ct[8]!; }, get degraded() { return isDeg(); },
    attachL2(c, s) { if (!dead) bindL2(c, s); },
    setDefaultStoreId(s) { def = rId(s); }, setViewerScope(v, s) { if (!dead) bindV(bkt(s), v.trim()); },
    setStoreBases(bs) { v1Bs = bs; v1Rt?.b(bs); },
    request, fetchBoot, applyBootPayload: (p, bo) => { if (!dead) commitBoot(rId(bo?.storeId, def), p, bo?.etag ?? '', bo?.viewerScope?.trim() ?? '', bo?.bootKey ?? 'default', false); },
    applyStoreEvents: async (a, b) => dead ? null : v1Rt ? v1Rt.e(a, b) : new Promise((r) => { v1Q.push([gep, (x) => r(x && x.e(a, b))]); loadV1().catch(() => {}); }),
    seedIncomingTrees: async (a, b, c) => (v1Rt ?? await loadV1()).t(a, b, c),
    applyDomainRevEvent(raw) {
      let d: unknown = dead ? null : raw; if (isStr(d)) try { d = JSON.parse(d); } catch { d = null; }
      if (!isObj(d)) return null;
      const gS = (a: string, c: string) => rId(isStr(d[a]) ? d[a] : isStr(d[c]) ? d[c] : '', ''), storeId = gS('storeId', 'store_id'), storeUid = gS('storeUid', 'store_uid');
      if (!storeId || !storeUid) return null;
      const b = bkt(storeId), sv = d.schemaVersion ?? d.schema_version, sq = d.asOfSeq ?? d.as_of_seq, rs = d.resync === true,
        wr = syncFence({ storeId, storeUid, ...(rU(sv) && sv > 0 && { schemaVersion: sv }) }), doms: string[] = [], vds: string[] = [], vw = gS('viewer', 'viewer');
      if (vw) {
        if (!/^[0-9a-f]{8,64}$/.test(vw) || (b.vh && b.vh !== vw)) return null;
        const vrm = rRev(d.viewerRevs ?? d.viewer_revs); b.vh = vw;
        if (rs && Object.keys(vrm).some((k) => b.vr.has(k) && vrm[k]! < b.vr.get(k)!)) { onRst(b); disc(storeId, false); }
        if (rs) b.vr.forEach((_, k) => { if (!(k in vrm)) { b.vr.delete(k); vds.push(k); } });
        for (const k in vrm) { const v = vrm[k]!, c = b.vr.get(k) ?? 0; if (rs ? v !== c : v > c) { b.vr.set(k, v); vds.push(k); } }
      }
      const rv = rRev(d.revs), rk = Object.keys(rv), rol = rs && !vw && rk.length > 0 && rk.some((k) => b.dr.has(k) && rv[k]! < b.dr.get(k)!);
      if (rol) { onRst(b); disc(storeId, false); } else if (rs && !vw) rk.length ? markUnc(b, new Set(rk)) : disc(storeId, false);
      for (const k of rk) { const v = rv[k]!, c = b.dr.get(k); if (rs ? c !== v : v > (c ?? 0)) { doms.push(k); b.dc.set(k, (b.dc.get(k) ?? 0) + 1); } if (rs || v > (c ?? 0)) { b.dr.set(k, v); b.unc.delete(k); } }
      if (rU(sq) && sq > b.sq) b.sq = sq;
      b.rs = rSum(b.dr);
      if (!b.mf) { if (rs) sweepDt(b, true); else { sweepDt(b); doms.forEach((k) => clrDt(b, k)); vds.forEach((k) => clrDt(b, `v:${k}`)); } }
      if (!wr && !rs && !doms.length && !vds.length) return null;
      const out: DomainInvalidationEvent = { storeId, storeUid, asOfSeq: b.sq, domains: doms, viewerDomains: vds, resync: rs || wr };
      return rTry(() => o.onDomainInvalidated?.(out)), out;
    },
    syncFence: (f) => syncFence(f),
    noteSseConnected(s, meta) {
      if (dead) return false;
      const sid = rId(s, def), b = bkt(sid), bid = meta?.bootId?.trim() || '', re = meta?.revEpoch?.trim() || '', hsq = meta?.headSeq, pb = b.bid || b.lbid;
      let need = false; b.sse = true;
      if (re) {
        if (b.re ? b.re !== re : (b.vb || b.ok || (bid && pb && pb !== bid))) { onRst(b, bid || b.bid, re); need = true; }
        else {
          const had = !!b.re; b.re = re; b.pbr = false;
          if (bid && pb && pb !== bid) { b.bid = bid; b.lbid = ''; need = true; }
          else if (bid && !b.bid) { b.bid = bid; b.lbid = ''; }
          if (!had) {
            wL1(sid, (e) => {
              if (e.re && e.re !== re) { e.et = ''; e.rg = -1; }
              else if (!e.re && (e.f2 || (bid && e.bid && e.bid !== bid))) { e.et = ''; e.rg = -1; }
              else if (e.rg === b.rg && !e.re) { e.re = re; if (bid && !e.bid) e.bid = bid; saveE(b, e); }
              return false;
            });
          } else if (bid) {
            wL1(sid, (e) => { if (e.rg === b.rg && e.re === re && e.bid !== bid) e.bid = bid; return false; });
          }
        }
      } else if (bid) {
        if (pb && pb !== bid) {
          if (b.re) { b.bid = bid; b.lbid = ''; b.pbr = true; need = true; }
          else { onRst(b, bid, ''); need = true; }
        } else if (!b.bid) {
          b.bid = bid; b.lbid = '';
          wL1(sid, (e) => {
            if (e.re ? (b.re ? e.re !== b.re : b.ok) : (e.bid && e.bid !== bid)) { e.et = ''; e.rg = -1; }
            else if (e.rg === b.rg && !e.bid) { e.bid = bid; saveE(b, e); }
            return false;
          });
          b.bd.forEach((p, bk) => { const et = b.be.get(bk); if (et) saveB(b, bk, et, b.vs ?? '', p); });
        }
      }
      if (need) { b.bf = null; b.cu = null; disc(sid, false); }
      if (rU(hsq)) { if (b.ok && hsq > b.sq) { b.hsq = Math.max(b.hsq, hsq); disc(sid, false); need = true; } else if (!b.ok && hsq > b.hsq) b.hsq = hsq; }
      return need;
    },
    noteSseDisconnect: (s) => disc(s), noteSseResync(s, hsq) { if (!dead) { if (rU(hsq)) { const b = bkt(s); b.hsq = Math.max(b.hsq, hsq); } disc(s, false); } },
    noteSseConnectionState(st, s) { if (!dead) st === 'auth_required' ? void purgeAuth() : st === 'live' ? (bkt(s).sse = true) : (st === 'reconnecting' || st === 'offline') && disc(s); },
    async handleSseReconnect(bo) {
      if (dead) return resB(false);
      const sid = rId(bo?.storeId, def), b = bkt(sid); b.sse = true;
      if (b.ok && !b.pbr && !b.unc.has('*')) return resB(true, 304);
      if (b.cu) return ct[5]!++, b.cu;
      const p: Promise<FetchBootResult> = fetchBoot({ ...bo, view: bo?.view ?? 'none', storeId: sid }).finally(() => { if (b.cu === p) b.cu = null; });
      return b.cu = p;
    },
    peek, getReadCache, isUrlFresh: (u) => !!peek(u)?.fresh,
    async read<T = JsonValue>(u: string, ro?: SwrReadOptions<T>): Promise<SwrReadResult<T>> {
      const sig = ro?.signal; if (sig?.aborted) throw rAb();
      const fc = !!ro?.forceRevalidate, d = dead ? null : cls(u), b = d && bkt(d.storeId),
        mh = (et?: string) => ({ headers: { accept: 'application/json', ...(fc && { [FORCE_REVALIDATE_HEADER]: '1' }), ...(et && { 'if-none-match': et }) }, ...(sig && { signal: sig }) });
      let e = d && b ? l1.get(`${d.storeId}\0${d.canonicalUrl}`) ?? null : null, src: 'l1' | 'l2' = e?.f2 ? 'l2' : 'l1';
      if (e && !okF(b!, e)) e = null;
      if (!e && d && b) { e = await loadL2(d, b); if (sig?.aborted) throw rAb(); if (e) { if (!b.pbr && (b.ok || b.rst || b.re || !e.re) && preRst(b, e, true)) { e.rg = -1; e.et = ''; } put(e); src = 'l2'; } } else if (e) reinsertTail(l1, e.k, e);
      if (e && b) {
        if (!fc && ok(b, e, src === 'l2')) { if (e.f2) e.f2 = false; return ct[src === 'l1' ? 0 : 2]!++, { ...toP<T>(e, true), source: src, revalidating: null }; }
        const { t: pt, et: pe } = e, useEt = pe && !preRst(b, e, src === 'l2') ? pe : undefined;
        return { ...toP<T>(e, false), source: src, revalidating: request(u, mh(useEt)).then(async (r) => {
          const t = !sig?.aborted && !dead && r.status !== 304 && r.ok ? await r.text() : pt;
          if (t === pt) return null;
          const nx = peek<T>(u) ?? fbP(JSON.parse(t) as T, r, d!.domain, utf8ByteLength(t));
          return rTry(() => ro?.onUpdate?.(nx)), nx;
        }).catch(() => null) };
      }
      const r = await request(u, mh()); if (!r.ok) throw new Error(`HTTP ${r.status}`);
      const c = r.headers.get('x-imp-read-cache'), data = await r.json() as T;
      return { ...(peek<T>(u) ?? fbP(data, r, d?.domain)), source: c === 'l1' || c === 'l2' || c === '304' ? c : 'network', revalidating: null };
    },
    scheduleIdleWrite: (f, k) => enq(k ?? null, f),
    async flushIdle() { while (!dead && (busy || hasQ())) p0 ? await new Promise((r) => setTimeout(r, 4)) : (pump(), await new Promise<void>((r) => { ws.push(r); wake(); })); },
    domainRev: (d, s) => bks.get(rId(s, def))?.dr.get(d), viewerRev: (d, s) => bks.get(rId(s, def))?.vr.get(d),
    clearStore(s) { const id = rId(s, def); wL1(id); bks.delete(id); }, purgeAuth, dispose,
    stats(s) {
      const sid = rId(s, def), b = bks.get(sid);
      return { l1Hits: ct[0]!, l1Conditional304: ct[1]!, l2Hits: ct[2]!, conditional304: ct[3]!, network200: ct[4]!, coalescedJoins: ct[5]!, bootRequests: bq, boot304: b3, bootSeeds: bs, p0InFlight: p0, p2Writes: ct[6]!, p2Yields: py, p2DeferredForP0: pd, p2MaxSliceMs: pm, l1Entries: l1.size + ct[9]!, l1Bytes: ct[8]!, maxL1Bytes, maxL2Bytes: l2Of(sid)?.effectiveMaxPagesBytes ?? MAX_CACHED_PAGES_BYTES, maxThumbBytes: MAX_IDB_THUMB_BLOBS_BYTES, maxL3SwBytes: SW_MAX_CACHE_BYTES, l1Evictions: ct[7]!, fenceResets: fr, authPurges: ap, sseConnected: !!b?.sse, revConfirmed: !!b?.ok, degraded: isDeg() };
    },
  });
}

export function wrapImpClientWithReadCache(base: ImpClient, rc: ReadCache): ImpClient {
  const { json } = createImpClient({ fetch: ((u, i) => rc.request(u instanceof Request ? u.url : String(u), i)) as typeof fetch, readCoalescer: false });
  return Object.freeze<ImpClient>({ ...base, ...(base.readMode !== undefined && { get readMode() { return base.readMode; } }), fetch: rc.request, json });
}
