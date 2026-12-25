// Workbench-owned offline cache orchestration over @imp/core/idb.js (specs/offline.md 3, 4.2, 6.3).
// Lives in plugins/workbench/ui/ so @imp/core stays strictly within its gzip budgets.

import type { ImpClient } from '@imp/core/host/client';
import { createPlatformAdapter } from '@imp/core/host/platform';
import type {
  BootSnapshot,
  CachedBlobRecord,
  CachedPageRecord,
  CheckpointInput,
  EdgeRecord,
  IdbStorage,
  IdbStorageStats,
  IdbStoreStat,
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
  formatIdbName,
  onCrossTabPurge,
  purgeInstance,
  putEdge,
} from '@imp/core/idb';
import type { StateStorage } from '@imp/core/state';
import { purgeServiceWorkerCaches } from '@imp/core/host/sw';
import type { WorkbenchPageOfflineHint } from './pages';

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

export const MAX_CACHED_PAGES = 256;
export const MAX_CACHED_PAGES_BYTES = 16 * 1024 * 1024;
export const MAX_PAGE_ENTRY_BYTES = 1024 * 1024;
export const MAX_PAGES_PER_SCOPE = 16;
export const MAX_SNAP_PAGES = 24;

export const MAX_CACHED_BLOBS = 256;
export const MAX_CACHED_BLOBS_BYTES = 64 * 1024 * 1024;
export const MAX_MOBILE_CACHED_BLOBS_BYTES = 32 * 1024 * 1024;
export const MAX_BLOB_ENTRY_BYTES = 8 * 1024 * 1024;
export const MAX_STAGED_BLOBS = 64;
export const MAX_STAGED_BLOBS_BYTES = 32 * 1024 * 1024;
export const BLOB_TOUCH_THROTTLE_MS = 60_000;
export const PAGE_TOUCH_THROTTLE_MS = 1_000;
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
const CLIENT_OP_ID_RE = /^(?!\.\.?$)[\w.:-]{1,128}$/;

const PROTO_KEYS = new Set(['__proto__', 'constructor', 'prototype']);
const ENC = new TextEncoder();
const isObj = (v: unknown): v is Record<string, unknown> =>
  !!v && typeof v === 'object' && !Array.isArray(v);
const isStr = (v: unknown): v is string => typeof v === 'string';
const utf8StrLen = (s: string): number => {
  let bytes = 0;
  for (let i = 0; i < s.length; i++) {
    const c = s.charCodeAt(i);
    if (c < 0x80) bytes += 1;
    else if (c < 0x800) bytes += 2;
    else if (c >= 0xd800 && c <= 0xdbff && i + 1 < s.length) {
      const lo = s.charCodeAt(i + 1);
      if (lo >= 0xdc00 && lo <= 0xdfff) { bytes += 4; i++; }
      else bytes += 3;
    } else bytes += 3;
  }
  return bytes;
};
const byteLen = (v: unknown): number => {
  try {
    const s = JSON.stringify(v);
    return typeof s === 'string' ? utf8StrLen(s) : Number.MAX_SAFE_INTEGER;
  } catch {
    return Number.MAX_SAFE_INTEGER;
  }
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
  const hasWin = 'window' in env;
  const w = hasWin
    ? (env.window ?? null)
    : ((globalThis as { readonly window?: MobileBlobBudgetWindowLike }).window ?? null);
  const platform = createPlatformAdapter(
    'host' in env
      ? { host: env.host, window: null, document: null, navigator: null }
      : { window: isObj(w) ? (w as unknown as Window) : null, document: null, navigator: null },
  );
  if (platform.kind !== 'web') return true;
  const nav = 'navigator' in env
    ? (env.navigator ?? null)
    : (w?.navigator ?? (hasWin ? null : ((globalThis as { readonly navigator?: MobileBlobBudgetNavigatorLike }).navigator ?? null)));
  if (nav?.userAgentData?.mobile === true) return true;
  const ua = isStr(nav?.userAgent) ? nav.userAgent : '';
  if (MOBILE_UA_RE.test(ua)) return true;
  const touchPoints = typeof nav?.maxTouchPoints === 'number' ? nav.maxTouchPoints : 0;
  if (touchPoints > 1 && /Macintosh/i.test(ua)) return true;
  try {
    if (w?.matchMedia?.('(pointer: coarse)').matches === true) return true;
  } catch {
    /* ignore restricted matchMedia */
  }
  return false;
}

/** Returns the default remote-blob LRU byte cap (`32 MiB` mobile, `64 MiB` desktop). */
export function resolveDefaultMaxBlobsBytes(env?: MobileBlobBudgetEnv): number {
  return isMobileBlobEnvironment(env) ? MAX_MOBILE_CACHED_BLOBS_BYTES : MAX_CACHED_BLOBS_BYTES;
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

export function parseOfflineCachePartition(
  dbName: string,
  expected?: OfflineCacheScope,
): OfflineCachePartition {
  const prefix = `${IDB_PREFIX}:`;
  if (!dbName.startsWith(prefix)) {
    throw new Error(`Invalid partitioned IDB name: ${dbName}`);
  }
  const parts = dbName.slice(prefix.length).split(':');
  if (parts.length !== 3 || !parts[0] || !parts[1] || !parts[2]) {
    throw new Error(`Invalid partitioned IDB scope: ${dbName}`);
  }
  let instanceId: string;
  let principalHash: string;
  let storeId: string;
  try {
    instanceId = decodeURIComponent(parts[0]);
    principalHash = decodeURIComponent(parts[1]);
    storeId = decodeURIComponent(parts[2]);
  } catch {
    throw new Error(`Malformed partitioned IDB encoding: ${dbName}`);
  }
  if (
    !INSTANCE_ID_RE.test(instanceId) ||
    !principalHash.trim() ||
    !storeId.trim() ||
    formatIdbName(principalHash, storeId, instanceId) !== dbName
  ) {
    throw new Error(`Invalid partitioned IDB tuple: ${dbName}`);
  }
  if (
    (expected?.instanceId !== undefined && expected.instanceId.trim() !== instanceId) ||
    (expected?.principalHash !== undefined && expected.principalHash.trim() !== principalHash) ||
    (expected?.storeId !== undefined && expected.storeId.trim() !== storeId)
  ) {
    throw new Error('OfflineCache (instanceId, principalHash, storeId) partition mismatch');
  }
  return Object.freeze({ instanceId, principalHash, storeId, dbName });
}

type CachePurgeMsg = { readonly dbName: string; readonly instanceId: string };
const cachePurgeListeners = new Set<(msg: CachePurgeMsg) => void>();
let cachePurgeBc: BroadcastChannel | null = null;

function openBroadcastChannel(name: string): BroadcastChannel | null {
  try {
    if (typeof BroadcastChannel !== 'function') return null;
    const bc = new BroadcastChannel(name);
    (bc as { unref?(): void }).unref?.();
    return bc;
  } catch {
    return null;
  }
}

function subscribeCachePurge(fn: (msg: CachePurgeMsg) => void): () => void {
  if (!cachePurgeBc) {
    cachePurgeBc = openBroadcastChannel(CACHE_PURGE_CHANNEL);
    if (cachePurgeBc) {
      cachePurgeBc.onmessage = (ev: MessageEvent) => {
        const d: unknown = ev.data;
        if (!isObj(d) || !isStr(d['dbName']) || !isStr(d['instanceId'])) return;
        const msg: CachePurgeMsg = { dbName: d['dbName'], instanceId: d['instanceId'] };
        for (const cb of [...cachePurgeListeners]) {
          try { cb(msg); } catch { /* isolate listener failure */ }
        }
      };
    }
  }
  cachePurgeListeners.add(fn);
  return () => {
    cachePurgeListeners.delete(fn);
    if (cachePurgeListeners.size === 0 && cachePurgeBc) {
      try { cachePurgeBc.close(); } catch { /* ignore */ }
      cachePurgeBc = null;
    }
  };
}

function emitCachePurge(msg: CachePurgeMsg): void {
  for (const cb of [...cachePurgeListeners]) {
    try { cb(msg); } catch { /* isolate listener failure */ }
  }
  const bc = cachePurgeBc ?? openBroadcastChannel(CACHE_PURGE_CHANNEL);
  if (!bc) return;
  try { bc.postMessage(msg); } catch { /* ignore */ }
  if (bc !== cachePurgeBc) {
    try { bc.close(); } catch { /* ignore */ }
  }
}

function matchesPurgeTarget(target: PurgeTarget, partition: OfflineCachePartition): boolean {
  return (
    target === null ||
    target === partition.dbName ||
    (isObj(target) && target['instanceId'] === partition.instanceId)
  );
}

function raceTimeout(task: Promise<void>, timeoutMs: number): Promise<void> {
  return new Promise((resolve) => {
    let done = false;
    const finish = (): void => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      resolve();
    };
    const timer = setTimeout(finish, timeoutMs);
    (timer as { unref?(): void }).unref?.();
    task.then(finish, finish);
  });
}

// Compact pure-TS SHA-256 (FIPS 180-4) fallback for non-secure HTTP origins lacking crypto.subtle.
const SHA_K = new Uint32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
  0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
  0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
  0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
  0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
  0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
]);
const rotr = (x: number, n: number): number => (x >>> n) | (x << (32 - n));

export function sha256HexSync(input: Uint8Array | string): string {
  const data = typeof input === 'string' ? ENC.encode(input) : input;
  const bitLen = data.length * 8;
  const padLen = ((data.length + 9 + 63) >> 6) << 6;
  const buf = new Uint8Array(padLen);
  buf.set(data);
  buf[data.length] = 0x80;
  const dv = new DataView(buf.buffer);
  dv.setUint32(padLen - 8, Math.floor(bitLen / 0x100000000), false);
  dv.setUint32(padLen - 4, bitLen >>> 0, false);
  const h = new Uint32Array([
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
    0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
  ]);
  const w = new Uint32Array(64);
  for (let off = 0; off < padLen; off += 64) {
    for (let i = 0; i < 16; i++) w[i] = dv.getUint32(off + i * 4, false);
    for (let i = 16; i < 64; i++) {
      const w15 = w[i - 15]!;
      const w2 = w[i - 2]!;
      const s0 = rotr(w15, 7) ^ rotr(w15, 18) ^ (w15 >>> 3);
      const s1 = rotr(w2, 17) ^ rotr(w2, 19) ^ (w2 >>> 10);
      w[i] = (w[i - 16]! + s0 + w[i - 7]! + s1) >>> 0;
    }
    let a = h[0]!, b = h[1]!, c = h[2]!, d = h[3]!, e = h[4]!, f = h[5]!, g = h[6]!, hh = h[7]!;
    for (let i = 0; i < 64; i++) {
      const s1 = rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25);
      const ch = (e & f) ^ (~e & g);
      const t1 = (hh + s1 + ch + SHA_K[i]! + w[i]!) >>> 0;
      const s0 = rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22);
      const maj = (a & b) ^ (a & c) ^ (b & c);
      const t2 = (s0 + maj) >>> 0;
      hh = g; g = f; f = e; e = (d + t1) >>> 0;
      d = c; c = b; b = a; a = (t1 + t2) >>> 0;
    }
    h[0] = (h[0]! + a) >>> 0; h[1] = (h[1]! + b) >>> 0; h[2] = (h[2]! + c) >>> 0; h[3] = (h[3]! + d) >>> 0;
    h[4] = (h[4]! + e) >>> 0; h[5] = (h[5]! + f) >>> 0; h[6] = (h[6]! + g) >>> 0; h[7] = (h[7]! + hh) >>> 0;
  }
  let out = '';
  for (let i = 0; i < 8; i++) out += h[i]!.toString(16).padStart(8, '0');
  return out;
}

export async function sha256Hex(input: Uint8Array | ArrayBuffer | Blob | string): Promise<string> {
  const bytes = typeof input === 'string'
    ? ENC.encode(input)
    : input instanceof Uint8Array
      ? input
      : input instanceof ArrayBuffer
        ? new Uint8Array(input)
        : new Uint8Array(await input.arrayBuffer());
  const subtle = globalThis.crypto?.subtle;
  if (subtle && typeof subtle.digest === 'function') {
    try {
      const digest = new Uint8Array(await subtle.digest('SHA-256', bytes as BufferSource));
      let out = '';
      for (let i = 0; i < digest.length; i++) out += digest[i]!.toString(16).padStart(2, '0');
      return out;
    } catch {
      /* fall back to pure-TS SHA-256 on restricted/non-secure contexts */
    }
  }
  return sha256HexSync(bytes);
}

export function parseRetryAfterMs(raw: string | null | undefined, nowMs = Date.now()): number | undefined {
  const s = (raw ?? '').trim();
  if (!s) return undefined;
  let ms: number;
  if (/^\d+(?:\.\d+)?$/.test(s)) {
    ms = Number(s) * 1_000;
  } else {
    const parsed = Date.parse(s);
    if (!Number.isFinite(parsed)) return undefined;
    ms = parsed - nowMs;
  }
  if (!Number.isFinite(ms)) return undefined;
  return Math.max(250, Math.min(300_000, Math.round(ms)));
}

export function dataUrlToBlob(dataUrl: string): Blob {
  const m = /^data:([^;,]+)?;base64,([\s\S]*)$/i.exec(dataUrl.trim());
  if (!m) throw new Error('Invalid base64 image data URL');
  const mime = (m[1] ?? 'application/octet-stream').trim().toLowerCase() || 'application/octet-stream';
  const bin = atob((m[2] ?? '').replace(/\s+/g, ''));
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
  return new Blob([bytes], { type: mime });
}

export async function blobToBase64DataUrl(blob: Blob, mimeOverride?: string): Promise<string> {
  const mime = (mimeOverride || blob.type || 'application/octet-stream').split(';')[0]!.trim().toLowerCase()
    || 'application/octet-stream';
  const bytes = new Uint8Array(await blob.arrayBuffer());
  const chunk = 0x8000;
  let bin = '';
  for (let i = 0; i < bytes.length; i += chunk) {
    bin += String.fromCharCode(...bytes.subarray(i, i + chunk));
  }
  return `data:${mime};base64,${btoa(bin)}`;
}

export function normalizeInstanceId(raw: string | null | undefined): string {
  const s = (raw ?? '').trim();
  return INSTANCE_ID_RE.test(s) ? s : 'default';
}

export function draftsChannelName(instanceId?: string, principalHash?: string, storeId = 'default'): string {
  const iid = encodeURIComponent(normalizeInstanceId(instanceId));
  const ph = encodeURIComponent((principalHash ?? '').trim() || 'anon');
  const sid = encodeURIComponent(storeId.trim() || 'default');
  return `imp-wb-v2:${iid}:${ph}:${sid}:drafts`;
}

export function computePrincipalHash(userName: string | null | undefined, authRequired = false): string {
  const clean = (userName ?? '').trim().replace(/^human:/, '');
  const canonical = clean ? `human:${clean}` : authRequired ? 'human:owner' : 'anon';
  return sha256HexSync(canonical).slice(0, 32);
}

export function wbStorageKey(instanceId: string, suffix: string): string {
  return `imp.wb.v2:${normalizeInstanceId(instanceId)}:${suffix}`;
}

export interface BootSessionPointer {
  readonly principalHash: string;
  readonly userName: string;
  readonly storeId: string;
  readonly schemaVersion: number;
  readonly uiVersion: string;
  readonly authRequired: boolean;
  readonly bootUrl: string;
}

export function readBootSession(
  storage: Storage | null | undefined,
  instanceId: string,
): BootSessionPointer | null {
  if (!storage) return null;
  try {
    const raw = storage.getItem(wbStorageKey(instanceId, 'session'));
    if (!raw) return null;
    const o: unknown = JSON.parse(raw);
    if (!isObj(o) || !isStr(o['principalHash']) || !/^[0-9a-f]{32}$/.test(o['principalHash'])) {
      return null;
    }
    const sv = o['schemaVersion'];
    return {
      principalHash: o['principalHash'],
      userName: isStr(o['userName']) ? o['userName'] : '',
      storeId: isStr(o['storeId']) && o['storeId'] ? o['storeId'] : 'default',
      schemaVersion: typeof sv === 'number' && Number.isSafeInteger(sv) && sv > 0 ? sv : 1,
      uiVersion: isStr(o['uiVersion']) ? o['uiVersion'] : '',
      authRequired: o['authRequired'] === true,
      bootUrl: isStr(o['bootUrl']) ? o['bootUrl'] : '',
    };
  } catch {
    return null;
  }
}

export function writeBootSession(
  storage: Storage | null | undefined,
  instanceId: string,
  session: BootSessionPointer,
): void {
  if (!storage) return;
  try {
    storage.setItem(wbStorageKey(instanceId, 'session'), JSON.stringify(session));
  } catch {
    /* ignore quota/private-mode errors */
  }
}

export function isFirstInstanceDb(
  storage: Storage | null | undefined,
  instanceId: string,
  dbName: string,
): boolean {
  if (!storage) return true;
  try {
    const raw = storage.getItem(wbStorageKey(instanceId, 'dbs'));
    if (!raw) return true;
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return true;
    const list = parsed.filter(isStr);
    return list.length === 0 || (list.length === 1 && list[0] === dbName);
  } catch {
    return false;
  }
}

export function registerInstanceDb(
  storage: Storage | null | undefined,
  instanceId: string,
  dbName: string,
): void {
  if (!storage || !dbName) return;
  const key = wbStorageKey(instanceId, 'dbs');
  try {
    const raw = storage.getItem(key);
    const parsed: unknown = raw ? JSON.parse(raw) : [];
    const list = Array.isArray(parsed) ? parsed.filter(isStr) : [];
    if (!list.includes(dbName)) {
      list.push(dbName);
      storage.setItem(key, JSON.stringify(list.slice(-32)));
    }
  } catch {
    /* ignore */
  }
}

export interface PageCursor {
  readonly beforeTs: number;
  readonly beforeId: string;
}

const clampLimit = (limit: number): number =>
  Math.max(1, Math.min(100, Number.isFinite(limit) ? Math.trunc(limit) : 75));
const fmtCursor = (cursor?: PageCursor | null): string =>
  cursor && cursor.beforeId ? `${cursor.beforeTs}:${encodeURIComponent(cursor.beforeId)}` : 'head';

export const feedChannelScopeKey = (channel: string): string =>
  `feed:ch:${encodeURIComponent(channel)}`;
export const feedChannelPageKey = (channel: string, limit: number, cursor?: PageCursor | null): string =>
  `${feedChannelScopeKey(channel)}:l${clampLimit(limit)}:c${fmtCursor(cursor)}`;
export const feedThreadScopeKey = (rootId: string): string =>
  `feed:th:${encodeURIComponent(rootId)}`;
export const feedThreadPageKey = (rootId: string, limit: number, cursor?: PageCursor | null): string =>
  `${feedThreadScopeKey(rootId)}:l${clampLimit(limit)}:c${fmtCursor(cursor)}`;
export const threadAliasKey = (requestedId: string): string =>
  `alias:th:${encodeURIComponent(requestedId)}`;
export const threadLineageKey = (id: string): string =>
  `thread:lineage:${encodeURIComponent(id)}`;
export const THREAD_BRANCHES_KEY = 'thread:branches';
export const tasksListPageKey = (filterKey: string, limit: number, cursor?: PageCursor | null): string =>
  `tasks:list:${encodeURIComponent(filterKey)}:l${clampLimit(limit)}:c${fmtCursor(cursor)}`;
export const tasksDetailKey = (id: string): string =>
  `tasks:detail:${encodeURIComponent(id)}`;
export const snapPageKey = (name: string): string => `snap:${name}`;

export function redactSettingsForCache<T>(snapshot: T): T {
  if (!isObj(snapshot)) return snapshot;
  const clone = structuredClone(snapshot) as Record<string, unknown>;
  const scrubField = (f: unknown): void => {
    if (!isObj(f)) return;
    const ctrl = f['control'];
    const isSecret =
      ctrl === 'secret' ||
      (isObj(ctrl) && ctrl['kind'] === 'secret') ||
      f['secret'] === true ||
      f['kind'] === 'secret';
    if (!isSecret) return;
    for (const prop of ['value', 'effectiveValue', 'effective_value', 'userValue', 'user_value', 'rawValue', 'raw_value', 'defaultValue', 'default_value']) {
      if (prop in f && f[prop] != null && f[prop] !== '') f[prop] = '[REDACTED]';
    }
  };
  const sections = clone['sections'];
  if (Array.isArray(sections)) {
    for (const sec of sections) {
      if (isObj(sec) && Array.isArray(sec['fields'])) {
        for (const f of sec['fields']) scrubField(f);
      }
      if (isObj(sec) && Array.isArray(sec['groups'])) {
        for (const g of sec['groups']) {
          if (isObj(g) && Array.isArray(g['fields'])) {
            for (const f of g['fields']) scrubField(f);
          }
        }
      }
    }
  }
  if (Array.isArray(clone['fields'])) {
    for (const f of clone['fields']) scrubField(f);
  }
  return clone as T;
}

export interface RankBootSnapshotOptions extends Partial<WorkbenchPageOfflineHint> {
  readonly activeChannel?: string | null;
  readonly activeThreadId?: string | null;
  readonly maxBytes?: number;
}

const normalizeBootChannel = (raw: string | null | undefined): string =>
  (raw ?? '').trim().toLowerCase().replace(/^(?:channel:|[>#])/, '').trim() || 'main';

const isNodeInChannel = (n: NodeRecord, targetChannel: string): boolean => {
  let hasAnyChannel = false;
  for (const raw of n.tags) {
    if (!raw.toLowerCase().startsWith('channel:')) continue;
    const name = raw.slice('channel:'.length).trim().toLowerCase();
    if (!name) continue;
    hasAnyChannel = true;
    if (name === targetChannel) return true;
  }
  const bodyChannel = n.body['channel'];
  if (isStr(bodyChannel)) {
    const clean = bodyChannel.trim().toLowerCase().replace(/^(?:channel:|[>#])/, '').trim();
    if (clean) {
      hasAnyChannel = true;
      if (clean === targetChannel) return true;
    }
  }
  return targetChannel === 'main' && !hasAnyChannel;
};

const isActiveChannelDef = (n: NodeRecord, targetChannel: string): boolean => {
  if (n.id.toLowerCase() === `channel:${targetChannel}`) return true;
  const name = n.body['name'];
  return isStr(name) && normalizeBootChannel(name) === targetChannel;
};

const isNodeInThread = (n: NodeRecord, threadId: string): boolean =>
  !!threadId && (n.id === threadId || n.body['thread_id'] === threadId || n.body['reply_to'] === threadId);

const nodeTier = (
  tiers: readonly (readonly string[])[] | undefined,
  n: NodeRecord,
  activeChannel: string,
  hasExplicitChannel: boolean,
  activeThreadId: string,
): number => {
  const tags = n.tags;
  let base = 0;
  if (tiers && tiers.length > 0) {
    base = tiers.length;
    for (let i = 0; i < tiers.length; i++) {
      const tier = tiers[i]!;
      let matched = false;
      for (let j = 0; j < tier.length; j++) {
        if (tags.includes(tier[j]!)) {
          matched = true;
          break;
        }
      }
      if (matched) {
        base = i;
        break;
      }
    }
  }
  if (!hasExplicitChannel && !activeThreadId) return base;
  let sub = 3;
  if (
    hasExplicitChannel &&
    (tags.includes('channel') || tags.includes('plugin_channel')) &&
    isActiveChannelDef(n, activeChannel)
  ) {
    sub = 0;
  } else if (activeThreadId && isNodeInThread(n, activeThreadId)) {
    sub = 1;
  } else if (hasExplicitChannel && isNodeInChannel(n, activeChannel)) {
    sub = 2;
  }
  return base * 4 + sub;
};

const rowTargetNodeId = (r: TableRowRecord): string | null => {
  const mid = r.fields['message_id'] ?? r.fields['node_id'];
  return isStr(mid) && mid ? mid : null;
};

const rowTier = (
  tiers: readonly (readonly string[])[] | undefined,
  r: TableRowRecord,
  activeNodeIds: ReadonlySet<string>,
): number => {
  const tb = r.table;
  let base = 0;
  if (tiers && tiers.length > 0) {
    base = tiers.length;
    for (let i = 0; i < tiers.length; i++) {
      if (tiers[i]!.includes(tb)) {
        base = i;
        break;
      }
    }
  }
  if (activeNodeIds.size === 0) return base;
  const target = rowTargetNodeId(r);
  return base * 2 + (target && activeNodeIds.has(target) ? 0 : 1);
};

const clampBudgetPct = (raw: number | undefined, fallback: number, max: number): number =>
  typeof raw === 'number' && Number.isFinite(raw) ? Math.max(0, Math.min(max, Math.floor(raw))) : fallback;

/**
 * Ranks and pre-budgets a coherent active-page + active-channel BootSnapshot strictly from the
 * page's declarative `[[ui.pages.offline]]` hint (falling back to pure `updated_at` recency and a
 * 25% row / 15% edge / 60% node split when omitted) within `MAX_BOOT_SNAPSHOT_BYTES` (`512 KiB`)
 * so `encodeBootSnapshot` packs in one pass while keeping active-channel/thread records, required
 * rows, and incident edges ahead of inactive channels (`specs/workbench.md` §7.4).
 */
export function rankBootSnapshot(
  viewId: string,
  cp: CheckpointInput,
  opts?: RankBootSnapshotOptions,
): BootSnapshot {
  const v = viewId.trim() || 'settings';
  const nodeTiers = opts?.nodeTagTiers;
  const rowTiers = opts?.rowTableTiers;
  const rawChannel = opts?.activeChannel;
  const hasExplicitChannel = isStr(rawChannel) && rawChannel.trim().length > 0;
  const activeChannel = normalizeBootChannel(rawChannel);
  const activeThreadId = (opts?.activeThreadId ?? '').trim();
  const hardCap = Math.max(
    512,
    Math.min(
      MAX_BOOT_SNAPSHOT_BYTES,
      opts?.maxBytes !== undefined && Number.isFinite(opts.maxBytes)
        ? Math.trunc(opts.maxBytes)
        : MAX_BOOT_SNAPSHOT_BYTES,
    ),
  );

  const liveNodes: NodeRecord[] = [];
  const tierMap = new Map<NodeRecord, number>();
  const activeMsgIds = new Set<string>();
  for (const n of cp.nodes) {
    if (n.deleted) continue;
    liveNodes.push(n);
    const tier = nodeTier(nodeTiers, n, activeChannel, hasExplicitChannel, activeThreadId);
    tierMap.set(n, tier);
    if (
      (activeThreadId && isNodeInThread(n, activeThreadId)) ||
      (hasExplicitChannel && isNodeInChannel(n, activeChannel))
    ) {
      activeMsgIds.add(n.id);
    }
  }
  liveNodes.sort((a, b) => (tierMap.get(a)! - tierMap.get(b)!) || (b.updated_at - a.updated_at));
  const sortedRows =
    (rowTiers && rowTiers.length > 0) || activeMsgIds.size > 0
      ? [...cp.rows].sort((a, b) => rowTier(rowTiers, a, activeMsgIds) - rowTier(rowTiers, b, activeMsgIds))
      : [...cp.rows];

  // Exact binary envelope overhead: 8-byte (magic + CRC32) + JSON `[1,viewId,meta,true,[],[],[]]`.
  const envelopeOverhead = 8 + byteLen([1, v, cp.meta, true, [], [], []]);
  const budget = Math.max(0, hardCap - envelopeOverhead);
  const rowPct = clampBudgetPct(opts?.rowBudgetPct, 25, 90);
  const rawEdgePct = clampBudgetPct(opts?.edgeBudgetPct, 15, 50);
  const edgePct = rowPct + rawEdgePct <= 95 ? rawEdgePct : Math.max(0, 95 - rowPct);
  const rowReserve = Math.floor((budget * rowPct) / 100);
  const edgeReserve = Math.floor((budget * edgePct) / 100);
  const nodeCap = Math.max(0, budget - rowReserve - edgeReserve);

  const rows: TableRowRecord[] = [];
  let rowUsed = 0;
  for (const r of sortedRows) {
    const cost = cachedRankByteLen(r, r.version, undefined, r.fields, r.pk) + (rows.length > 0 ? 1 : 0);
    if (rowUsed + cost > rowReserve) continue;
    rows.push(r);
    rowUsed += cost;
  }

  const effectiveNodeCap = nodeCap + Math.max(0, rowReserve - rowUsed);
  const nodes: NodeRecord[] = [];
  const keptIds = new Set<string>();
  const activeKeptIds = new Set<string>();
  let nodeUsed = 0;
  for (const n of liveNodes) {
    const cost = cachedRankByteLen(n, n.version, n.updated_at, n.body, n.tags) + (nodes.length > 0 ? 1 : 0);
    if (nodeUsed + cost > effectiveNodeCap) continue;
    nodes.push(n);
    keptIds.add(n.id);
    if (activeMsgIds.has(n.id) || (hasExplicitChannel && isNodeInChannel(n, activeChannel))) activeKeptIds.add(n.id);
    nodeUsed += cost;
  }

  const effectiveEdgeCap = edgeReserve + Math.max(0, effectiveNodeCap - nodeUsed);
  const edgeRank = (e: EdgeRecord): number => {
    const dst = e.dst.startsWith('node:') ? e.dst.slice(5) : e.dst;
    if (activeKeptIds.has(e.src) || activeKeptIds.has(dst)) return 0;
    if (keptIds.has(e.src) || keptIds.has(dst)) return 1;
    return 2;
  };
  const sortedEdges = [...cp.edges].sort(
    (a, b) => edgeRank(a) - edgeRank(b) || b.created_at - a.created_at,
  );
  const edges: EdgeRecord[] = [];
  let edgeUsed = 0;
  for (const e of sortedEdges) {
    const cost = cachedRankByteLen(e, e.created_at, undefined, e.dst, e.kind) + (edges.length > 0 ? 1 : 0);
    if (edgeUsed + cost > effectiveEdgeCap) continue;
    edges.push(e);
    edgeUsed += cost;
  }

  const truncated =
    nodes.length < liveNodes.length ||
    rows.length < sortedRows.length ||
    edges.length < sortedEdges.length;
  return { viewId: v, meta: cp.meta, nodes, rows, edges, truncated };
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
  readonly storeUid?: string | null;
  readonly schemaVersion?: number;
  readonly asOfSeq?: number;
  readonly pinned?: 0 | 1;
  readonly stale?: boolean;
  /** Versioned `snap:mvp_plugins:<ver>` keys held exempt from eviction until `prunePluginManifests`. */
  readonly preserveKeys?: readonly string[];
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
  readonly maxBlobsBytes: number;
  readonly storageDegraded: boolean;
  peekPage<T = JsonValue>(
    key: string,
    opts?: PeekPageOptions,
  ): (CachedPageRecord & { readonly payload: T }) | null;
  getPage<T = JsonValue>(key: string): Promise<(CachedPageRecord & { readonly payload: T }) | null>;
  putPage(input: PutPageInput): Promise<boolean>;
  deletePage(key: string): Promise<void>;
  prunePluginManifests(keepVersions: readonly string[]): Promise<number>;
  markPagesStale(): Promise<number>;
  stripDeletedNode(nodeId: string): Promise<number>;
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
  readonly maxBlobEntryBytes?: number;
  readonly maxStagedBlobs?: number;
  readonly maxStagedBlobsBytes?: number;
  readonly document?: BlobUrlDocumentLike | null;
  readonly isBlobUrlVisible?: (blobId: string, url: string) => boolean;
  readonly onRemoteClear?: (info: { readonly includePinnedPages: boolean; readonly includeBlobs: boolean }) => void;
  readonly onMemoryWarning?: () => void;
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
  readonly storeUid: string | null;
  readonly schemaVersion: number;
  readonly fetchedAt: number;
  touchedAt: number;
  bytes: number;
  readonly pinned: 0 | 1;
  stale: boolean;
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
  kind === 'feed' || kind === 'thread' || kind === 'tasks';

function reinsertTail<K, V>(map: Map<K, V>, key: K, value: V): void {
  map.delete(key);
  map.set(key, value);
}

/**
 * O(1) in-memory LRU metadata index for a single `(instanceId, principalHash, storeId)` `pages`
 * partition. Maintains exact entry/byte totals and per-scope / snap / manifest LRU queues using
 * insertion-ordered `Map`s so `putPage`, `peekPage`, `getPage`, and eviction never scan `pages`.
 */
class PageLruIndex {
  readonly entries = new Map<string, PageIndexEntry>();
  private readonly scopes = new Map<string, Map<string, PageIndexEntry>>();
  private readonly nonSnaps = new Map<string, PageIndexEntry>();
  private readonly snaps = new Map<string, PageIndexEntry>();
  private readonly manifests = new Map<string, PageIndexEntry>();
  readonly staleTargets = new Set<string>();
  readonly nodeBearing = new Set<string>();
  totalCount = 0;
  totalBytes = 0;
  pinnedCount = 0;
  private pinnedSnapCount = 0;

  has(key: string): boolean {
    return this.entries.has(key);
  }

  get(key: string): PageIndexEntry | undefined {
    return this.entries.get(key);
  }

  unpinnedCount(): number {
    return this.nonSnaps.size + this.snaps.size;
  }

  upsert(rec: CachedPageRecord): PageIndexEntry {
    this.remove(rec.key);
    const entry: PageIndexEntry = {
      key: rec.key,
      scopeKey: rec.scopeKey,
      kind: rec.kind,
      storeUid: rec.storeUid,
      schemaVersion: rec.schemaVersion,
      fetchedAt: rec.fetchedAt,
      touchedAt: rec.touchedAt,
      bytes: rec.bytes,
      pinned: rec.pinned === 1 ? 1 : 0,
      stale: rec.stale === true,
    };
    this.entries.set(entry.key, entry);
    this.totalCount++;
    this.totalBytes += entry.bytes;
    if (entry.pinned === 1) {
      this.pinnedCount++;
      if (entry.kind === 'snap') this.pinnedSnapCount++;
    } else {
      let scope = this.scopes.get(entry.scopeKey);
      if (!scope) {
        scope = new Map();
        this.scopes.set(entry.scopeKey, scope);
      }
      scope.set(entry.key, entry);
      if (entry.kind === 'snap') this.snaps.set(entry.key, entry);
      else this.nonSnaps.set(entry.key, entry);
    }
    if (isVersionedManifestKey(entry.key)) this.manifests.set(entry.key, entry);
    if (!entry.stale && isStaleMarkTarget(entry.kind, entry.key)) this.staleTargets.add(entry.key);
    if (isNodeBearingKind(entry.kind)) this.nodeBearing.add(entry.key);
    return entry;
  }

  touch(key: string, touchedAt: number): PageIndexEntry | undefined {
    const entry = this.entries.get(key);
    if (!entry) return undefined;
    if (touchedAt > entry.touchedAt) entry.touchedAt = touchedAt;
    reinsertTail(this.entries, key, entry);
    if (entry.pinned === 0) {
      const scope = this.scopes.get(entry.scopeKey);
      if (scope) reinsertTail(scope, key, entry);
      reinsertTail(entry.kind === 'snap' ? this.snaps : this.nonSnaps, key, entry);
    }
    if (isVersionedManifestKey(key)) reinsertTail(this.manifests, key, entry);
    return entry;
  }

  updateBytes(key: string, nextBytes: number): void {
    const entry = this.entries.get(key);
    if (!entry) return;
    this.totalBytes += nextBytes - entry.bytes;
    entry.bytes = nextBytes;
  }

  markStale(key: string): boolean {
    const entry = this.entries.get(key);
    if (!entry || entry.stale) {
      this.staleTargets.delete(key);
      return false;
    }
    entry.stale = true;
    this.staleTargets.delete(key);
    return true;
  }

  remove(key: string): PageIndexEntry | undefined {
    const entry = this.entries.get(key);
    if (!entry) return undefined;
    this.entries.delete(key);
    this.totalCount--;
    this.totalBytes -= entry.bytes;
    if (entry.pinned === 1) {
      this.pinnedCount--;
      if (entry.kind === 'snap') this.pinnedSnapCount--;
    } else {
      const scope = this.scopes.get(entry.scopeKey);
      if (scope) {
        scope.delete(key);
        if (scope.size === 0) this.scopes.delete(entry.scopeKey);
      }
      if (entry.kind === 'snap') this.snaps.delete(key);
      else this.nonSnaps.delete(key);
    }
    if (isVersionedManifestKey(key)) this.manifests.delete(key);
    this.staleTargets.delete(key);
    this.nodeBearing.delete(key);
    return entry;
  }

  private evictScope(scopeKey: string, maxPerScope: number, out: string[]): void {
    const scope = this.scopes.get(scopeKey);
    if (!scope || scope.size <= maxPerScope) return;
    while (scope.size > maxPerScope) {
      const oldest = scope.keys().next().value;
      if (oldest === undefined) break;
      this.remove(oldest);
      out.push(oldest);
    }
  }

  evict(limits: PageEvictLimits, touchedScopeKey?: string): string[] {
    const out: string[] = [];
    // 1. Per-scope cap (16 pages; `snap` uses `maxSnaps`) in O(1) for the touched scope (or all scopes after cold seed).
    const capFor = (sk: string): number => (sk === 'snap' ? limits.maxSnaps : limits.maxPerScope);
    if (touchedScopeKey !== undefined) {
      this.evictScope(touchedScopeKey, capFor(touchedScopeKey), out);
    } else {
      for (const sk of [...this.scopes.keys()]) this.evictScope(sk, capFor(sk), out);
    }

    // 2. Retain at most 2 versioned `snap:mvp_plugins:<uiVersion>` manifests (respecting preserveKeys)
    //    and at most `maxSnaps` total snap entries.
    if (this.manifests.size > 2) {
      let over = this.manifests.size - 2;
      const preserve = limits.preserveKeys;
      for (const key of [...this.manifests.keys()]) {
        if (over <= 0) break;
        if (preserve?.has(key)) continue;
        this.remove(key);
        out.push(key);
        over--;
      }
    }
    while (this.snaps.size > 0 && this.snaps.size + this.pinnedSnapCount > limits.maxSnaps) {
      const oldest = this.snaps.keys().next().value;
      if (oldest === undefined) break;
      this.remove(oldest);
      out.push(oldest);
    }

    // 3. Global entry and byte caps (non-snap evicted before snap; pinned never evicted).
    while (this.totalCount > limits.maxPages || this.totalBytes > limits.maxBytes) {
      const next = this.nonSnaps.size > 0
        ? this.nonSnaps.keys().next().value
        : this.snaps.keys().next().value;
      if (next === undefined) break;
      this.remove(next);
      out.push(next);
    }
    return out;
  }

  peekEvictFraction(fraction: number): string[] {
    const total = this.unpinnedCount();
    if (total === 0) return [];
    const target = fraction >= 1 ? total : Math.max(1, Math.ceil(total * fraction));
    const keys: string[] = [];
    for (const k of this.nonSnaps.keys()) {
      if (keys.length >= target) return keys;
      keys.push(k);
    }
    for (const k of this.snaps.keys()) {
      if (keys.length >= target) return keys;
      keys.push(k);
    }
    return keys;
  }

  removeUnpinned(): string[] {
    const dropped = [...this.nonSnaps.keys(), ...this.snaps.keys()];
    for (const k of dropped) this.remove(k);
    return dropped;
  }

  clear(): void {
    this.entries.clear();
    this.scopes.clear();
    this.nonSnaps.clear();
    this.snaps.clear();
    this.manifests.clear();
    this.staleTargets.clear();
    this.nodeBearing.clear();
    this.totalCount = 0;
    this.totalBytes = 0;
    this.pinnedCount = 0;
    this.pinnedSnapCount = 0;
  }
}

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

function isBlobElementVisible(
  rawEl: BlobUrlElementLike,
  viewport: { readonly width: number; readonly height: number },
): boolean {
  if (rawEl.isConnected === false) return false;
  const tag = rawEl.tagName?.toUpperCase() ?? '';
  const el = tag === 'SOURCE' && rawEl.parentElement ? rawEl.parentElement : rawEl;
  if (el.isConnected === false || el.hidden === true) return false;
  const hostTag = el.tagName?.toUpperCase() ?? '';
  if ((hostTag === 'AUDIO' || hostTag === 'VIDEO') && el.paused === false && el.ended !== true) {
    return true;
  }
  if (typeof el.checkVisibility === 'function') {
    try {
      if (!el.checkVisibility()) return false;
    } catch {
      /* ignore unsupported checkVisibility options */
    }
  }
  if (viewport.width <= 0 || viewport.height <= 0 || typeof el.getBoundingClientRect !== 'function') {
    return false;
  }
  try {
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0 && r.bottom > 0 && r.right > 0 && r.top < viewport.height && r.left < viewport.width;
  } catch {
    return false;
  }
}

function readElementSrc(el: BlobUrlElementLike): string {
  if (typeof el.getAttribute === 'function') return el.getAttribute('src') ?? '';
  return isStr(el.src) ? el.src : '';
}

function collectElementBlobUrls(el: BlobUrlElementLike): string[] {
  const out: string[] = [];
  const push = (v: unknown): void => {
    if (isStr(v) && v.startsWith('blob:') && !out.includes(v)) out.push(v);
  };
  push(el.getAttribute?.('src'));
  push(el.src);
  push(el.currentSrc);
  push(el.getAttribute?.('poster'));
  push(el.getAttribute?.('href'));
  return out;
}

/**
 * O(1) in-memory LRU metadata index for a single `(instanceId, principalHash, storeId)` `blobs`
 * partition. Retains only scalar metadata (never `Blob` payloads) and strictly separates
 * evictable remote blobs (`pinned === 0 && state !== 'staged'`) from exempt staged/pinned blobs.
 */
class BlobLruIndex {
  readonly entries = new Map<string, BlobIndexEntry>();
  readonly unpinned = new Map<string, BlobIndexEntry>();
  readonly pinnedEntries = new Map<string, BlobIndexEntry>();
  unpinnedCount = 0;
  unpinnedBytes = 0;
  stagedCount = 0;
  stagedBytes = 0;

  get(id: string): BlobIndexEntry | undefined {
    return this.entries.get(id);
  }

  upsert(meta: BlobIndexEntry): void {
    this.remove(meta.id);
    const entry: BlobIndexEntry = { ...meta };
    this.entries.set(entry.id, entry);
    if (isProtectedBlob(entry)) {
      this.pinnedEntries.set(entry.id, entry);
      this.stagedCount++;
      this.stagedBytes += entry.size;
    } else {
      this.unpinned.set(entry.id, entry);
      this.unpinnedCount++;
      this.unpinnedBytes += entry.size;
    }
  }

  touch(id: string, touchedAt: number): void {
    const entry = this.entries.get(id);
    if (!entry) return;
    if (touchedAt > entry.touchedAt) entry.touchedAt = touchedAt;
    reinsertTail(this.entries, id, entry);
    if (!isProtectedBlob(entry)) reinsertTail(this.unpinned, id, entry);
    else reinsertTail(this.pinnedEntries, id, entry);
  }

  remove(id: string): BlobIndexEntry | undefined {
    const entry = this.entries.get(id);
    if (!entry) return undefined;
    this.entries.delete(id);
    if (isProtectedBlob(entry)) {
      this.pinnedEntries.delete(id);
      this.stagedCount--;
      this.stagedBytes -= entry.size;
    } else {
      this.unpinned.delete(id);
      this.unpinnedCount--;
      this.unpinnedBytes -= entry.size;
    }
    return entry;
  }

  evict(maxBlobs: number, maxBytes: number): string[] {
    const out: string[] = [];
    while (this.unpinnedCount > maxBlobs || this.unpinnedBytes > maxBytes) {
      const oldest = this.unpinned.keys().next().value;
      if (oldest === undefined) break;
      this.remove(oldest);
      out.push(oldest);
    }
    return out;
  }

  peekEvictFraction(fraction: number): string[] {
    const total = this.unpinnedCount;
    if (total === 0) return [];
    const target = fraction >= 1 ? total : Math.max(1, Math.ceil(total * fraction));
    const ids: string[] = [];
    for (const id of this.unpinned.keys()) {
      if (ids.length >= target) break;
      ids.push(id);
    }
    return ids;
  }

  removeUnpinned(): string[] {
    const ids = [...this.unpinned.keys()];
    for (const id of ids) this.remove(id);
    return ids;
  }

  clear(): void {
    this.entries.clear();
    this.unpinned.clear();
    this.pinnedEntries.clear();
    this.unpinnedCount = 0;
    this.unpinnedBytes = 0;
    this.stagedCount = 0;
    this.stagedBytes = 0;
  }
}

type CursorCapable = { openCursor?: () => IDBRequest<IDBCursorWithValue | null> };

async function scanStoreRecords(st: IDBObjectStore, indexName?: string): Promise<unknown[]> {
  const source: CursorCapable = indexName && st.indexNames?.contains?.(indexName)
    ? (st.index(indexName) as unknown as CursorCapable)
    : (st as unknown as CursorCapable);
  const openFn = typeof source.openCursor === 'function'
    ? () => source.openCursor!()
    : typeof (st as unknown as CursorCapable).openCursor === 'function'
      ? () => (st as unknown as CursorCapable).openCursor!()
      : null;
  if (openFn) {
    return new Promise<unknown[]>((resolve, reject) => {
      const out: unknown[] = [];
      let req: IDBRequest<IDBCursorWithValue | null>;
      try {
        req = openFn();
      } catch (err) {
        reject(err);
        return;
      }
      req.onsuccess = () => {
        const cur = req.result;
        if (!cur) { resolve(out); return; }
        out.push(cur.value);
        cur.continue();
      };
      req.onerror = () => reject(req.error ?? new Error('IDB cursor failed'));
    });
  }
  const keys = await reqP(st.getAllKeys());
  if (keys.length === 0) return [];
  return Promise.all(keys.map((k) => reqP(st.get(k))));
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

export function createOfflineCache(opts: OfflineCacheOptions): OfflineCache {
  const { idb } = opts;
  const partition = parseOfflineCachePartition(idb.dbName, opts);
  const now = opts.now ?? Date.now;
  const isOnline = opts.isOnline ?? (() => globalThis.navigator?.onLine !== false);
  const maxPages = Math.max(0, opts.maxPages ?? MAX_CACHED_PAGES);
  const maxPagesBytes = Math.max(0, opts.maxPagesBytes ?? MAX_CACHED_PAGES_BYTES);
  const maxL1Pages = Math.max(0, Math.min(maxPages, opts.maxL1Pages ?? maxPages));
  const maxL1PagesBytes = Math.max(0, Math.min(maxPagesBytes, opts.maxL1PagesBytes ?? maxPagesBytes));
  const maxPageEntryBytes = Math.max(0, opts.maxPageEntryBytes ?? MAX_PAGE_ENTRY_BYTES);
  const maxPagesPerScope = Math.max(0, opts.maxPagesPerScope ?? MAX_PAGES_PER_SCOPE);
  const maxSnapPages = Math.max(0, opts.maxSnapPages ?? MAX_SNAP_PAGES);
  const maxBlobs = Math.max(0, opts.maxBlobs ?? MAX_CACHED_BLOBS);
  const defaultMaxBlobsBytes = opts.isMobile !== undefined
    ? (opts.isMobile ? MAX_MOBILE_CACHED_BLOBS_BYTES : MAX_CACHED_BLOBS_BYTES)
    : resolveDefaultMaxBlobsBytes();
  const maxBlobsBytes = Math.max(0, opts.maxBlobsBytes ?? defaultMaxBlobsBytes);
  const maxBlobEntryBytes = Math.max(0, opts.maxBlobEntryBytes ?? MAX_BLOB_ENTRY_BYTES);
  const maxStagedBlobs = Math.max(0, opts.maxStagedBlobs ?? MAX_STAGED_BLOBS);
  const maxStagedBlobsBytes = Math.max(0, opts.maxStagedBlobsBytes ?? MAX_STAGED_BLOBS_BYTES);
  const mkUrl = opts.createObjectUrl ?? ((b: Blob) => URL.createObjectURL(b));
  const rmUrl = opts.revokeObjectUrl ?? ((u: string) => URL.revokeObjectURL(u));

  // Strictly isolated per-(instanceId, principalHash, storeId) L1 mirror + O(1) LRU metadata indexes.
  const l1Pages = new Map<string, CachedPageRecord>();
  let l1Bytes = 0;
  let l1UnpinnedCount = 0;
  const pageIndex = new PageLruIndex();
  const blobIndex = new BlobLruIndex();
  let pageIndexDb: IDBDatabase | null = null;
  let pageIndexSeed: Promise<void> | null = null;
  let pageIndexMemReady = false;
  let blobIndexDb: IDBDatabase | null = null;
  let blobIndexSeed: Promise<void> | null = null;
  let blobKeySet: Set<string> | null = null;
  let blobKeySetDb: IDBDatabase | null = null;
  let blobKeySetSeed: Promise<Set<string> | null> | null = null;
  const observedDbs = new WeakSet<IDBDatabase>();

  const memBlobs = new Map<string, CachedBlobRecord>();
  const memDrafts = new Map<string, JsonValue>();
  const activeUrls = new Map<string, ActiveBlobUrlEntry>();
  const pendingRestore = new Map<BlobUrlElementLike, PendingBlobRestore>();
  let restoreObserver: BlobUrlObserverLike | null = null;
  let restoreObserverCtor: BlobUrlObserverCtor | null = null;
  const inflightBlobs = new Map<string, Promise<CachedBlobRecord>>();
  const pendingBlobWrites = new Map<string, { readonly rec: CachedBlobRecord; done: Promise<boolean> }>();
  const lastBlobTouch = new Map<string, number>();
  const lastPageTouch = new Map<string, number>();
  const pageKeyGen = new Map<string, number>();

  let epoch = 0;
  let blobEpoch = 0;
  let disposed = false;
  let localDegraded = false;
  let activeStoreUid: string | null = opts.storeUid ?? null;
  let activeSchemaVersion: number | null =
    opts.schemaVersion !== undefined && Number.isSafeInteger(opts.schemaVersion) && opts.schemaVersion > 0
      ? opts.schemaVersion
      : null;
  const unboundPageKeys = new Set<string>();

  const hasStore = (d: IDBDatabase | null, name: string): d is IDBDatabase =>
    !!d && d.objectStoreNames.contains(name);

  const markDegraded = (reason: string): void => {
    if (localDegraded) return;
    localDegraded = true;
    try { opts.onDegraded?.(reason); } catch { /* isolate callback failure */ }
  };

  const bumpKeyGen = (key: string): number => {
    const next = (pageKeyGen.get(key) ?? 0) + 1;
    pageKeyGen.set(key, next);
    return next;
  };

  const deleteL1Page = (key: string): void => {
    const prev = l1Pages.get(key);
    if (!prev) return;
    l1Pages.delete(key);
    l1Bytes -= prev.bytes;
    if (prev.pinned !== 1) l1UnpinnedCount--;
    lastPageTouch.delete(key);
  };

  const trimL1Pages = (): void => {
    if (l1Pages.size <= maxL1Pages && l1Bytes <= maxL1PagesBytes) return;
    if (l1UnpinnedCount === 0) return;
    for (const [k, r] of l1Pages) {
      if (l1Pages.size <= maxL1Pages && l1Bytes <= maxL1PagesBytes) break;
      if (r.pinned === 1) continue;
      deleteL1Page(k);
    }
  };

  const setL1Page = (rec: CachedPageRecord): void => {
    if (maxL1Pages === 0 || (rec.pinned !== 1 && rec.bytes > maxL1PagesBytes)) {
      deleteL1Page(rec.key);
      return;
    }
    deleteL1Page(rec.key);
    l1Pages.set(rec.key, rec);
    l1Bytes += rec.bytes;
    if (rec.pinned !== 1) l1UnpinnedCount++;
    trimL1Pages();
  };

  const clearL1Pages = (includePinned: boolean): void => {
    if (includePinned) {
      l1Pages.clear();
      l1Bytes = 0;
      l1UnpinnedCount = 0;
      lastPageTouch.clear();
      pageKeyGen.clear();
      return;
    }
    for (const [k, r] of [...l1Pages.entries()]) {
      if (r.pinned !== 1) {
        deleteL1Page(k);
        bumpKeyGen(k);
      }
    }
  };

  const untrackRestore = (el: BlobUrlElementLike): void => {
    const info = pendingRestore.get(el);
    if (!info) return;
    pendingRestore.delete(el);
    if (info.signal && info.onAbort) info.signal.removeEventListener('abort', info.onAbort);
    try { restoreObserver?.unobserve(el); } catch { /* ignore */ }
    if (pendingRestore.size === 0 && restoreObserver) {
      try { restoreObserver.disconnect(); } catch { /* ignore */ }
      restoreObserver = null;
      restoreObserverCtor = null;
    }
  };

  const clearPendingBlobRestores = (): void => {
    for (const info of pendingRestore.values()) {
      if (info.signal && info.onAbort) info.signal.removeEventListener('abort', info.onAbort);
    }
    pendingRestore.clear();
    if (restoreObserver) {
      try { restoreObserver.disconnect(); } catch { /* ignore */ }
      restoreObserver = null;
      restoreObserverCtor = null;
    }
  };

  const isActiveBlobProtected = (blobId: string, entry: ActiveBlobUrlEntry): boolean => {
    const mem = memBlobs.get(blobId);
    if (mem) return isProtectedBlob(mem);
    const idx = blobIndex.get(blobId);
    if (idx) return isProtectedBlob(idx);
    return entry.protectedRecord;
  };

  const revokeEntry = (blobId: string, entry: ActiveBlobUrlEntry): boolean => {
    if (activeUrls.get(blobId) !== entry) return false;
    activeUrls.delete(blobId);
    entry.revoked = true;
    const handles = [...entry.leases];
    entry.leases.clear();
    entry.refs = 0;
    entry.visibleLeases = 0;
    entry.pinnedLeases = 0;
    for (const h of handles) {
      h.signal?.removeEventListener('abort', h.onAbort);
    }
    try { rmUrl(entry.url); } catch { /* ignore */ }
    for (const h of handles) {
      if (!h.released && h.onRevoke) {
        try { h.onRevoke(); } catch { /* isolate callback failure */ }
      }
    }
    return true;
  };

  const revokeBlobUrl = (blobId: string): void => {
    const leased = activeUrls.get(blobId);
    if (!leased) return;
    revokeEntry(blobId, leased);
  };

  const revokeAllBlobUrls = (): void => {
    clearPendingBlobRestores();
    for (const [id, entry] of [...activeUrls.entries()]) {
      revokeEntry(id, entry);
    }
  };

  const revokeUnpinnedBlobUrls = (): void => {
    clearPendingBlobRestores();
    for (const [id, entry] of [...activeUrls.entries()]) {
      if (isActiveBlobProtected(id, entry)) continue;
      revokeEntry(id, entry);
    }
  };

  const dropBlobKeySet = (): void => {
    blobKeySet = null;
    blobKeySetDb = null;
    blobKeySetSeed = null;
  };

  const toBlobMeta = (e: Pick<CachedBlobMeta, 'id' | 'size' | 'pinned' | 'state' | 'createdAt' | 'touchedAt'>): CachedBlobMeta =>
    Object.freeze({
      id: e.id,
      size: e.size,
      pinned: e.pinned,
      state: e.state,
      createdAt: e.createdAt,
      touchedAt: e.touchedAt,
    });

  const notifyRemoteClear = (includePinnedPages: boolean, includeBlobs: boolean): void => {
    if (!opts.onRemoteClear) return;
    try { opts.onRemoteClear({ includePinnedPages, includeBlobs }); } catch { /* isolate callback failure */ }
  };

  const clearRemoteMemorySync = (includePinnedPages: boolean, includeBlobs: boolean): void => {
    epoch++;
    unboundPageKeys.clear();
    clearL1Pages(includePinnedPages);
    if (includePinnedPages) {
      pageIndex.clear();
    } else {
      pageIndex.removeUnpinned();
    }
    if (includeBlobs) {
      blobEpoch++;
      inflightBlobs.clear();
      pendingBlobWrites.clear();
      dropBlobKeySet();
      revokeUnpinnedBlobUrls();
      blobIndex.removeUnpinned();
      for (const [id, b] of [...memBlobs.entries()]) {
        if (!isProtectedBlob(b)) {
          memBlobs.delete(id);
          lastBlobTouch.delete(id);
        }
      }
    }
    notifyRemoteClear(includePinnedPages, includeBlobs);
  };

  const clearMemory = (): void => {
    epoch++;
    blobEpoch++;
    unboundPageKeys.clear();
    clearL1Pages(true);
    pageIndex.clear();
    pageIndexDb = null;
    pageIndexSeed = null;
    pageIndexMemReady = false;
    blobIndex.clear();
    blobIndexDb = null;
    blobIndexSeed = null;
    dropBlobKeySet();
    memBlobs.clear();
    memDrafts.clear();
    inflightBlobs.clear();
    pendingBlobWrites.clear();
    lastBlobTouch.clear();
    revokeAllBlobUrls();
    notifyRemoteClear(true, true);
  };

  const recordMatchesFence = (rec: CachedPageRecord): boolean => {
    if (activeStoreUid !== null && rec.storeUid !== null && rec.storeUid !== activeStoreUid) {
      return false;
    }
    if (
      rec.pinned !== 1 &&
      activeSchemaVersion !== null &&
      rec.schemaVersion !== activeSchemaVersion
    ) {
      return false;
    }
    return true;
  };

  const observeDbLifecycle = (d: IDBDatabase): void => {
    if (observedDbs.has(d)) return;
    observedDbs.add(d);
    const onDrop = (): void => {
      if (pageIndexDb === d) { pageIndexDb = null; pageIndexSeed = null; }
      if (blobIndexDb === d) { blobIndexDb = null; blobIndexSeed = null; }
      if (blobKeySetDb === d) dropBlobKeySet();
    };
    const target = d as unknown as { addEventListener?: (type: string, fn: () => void, opts?: { once?: boolean }) => void };
    if (typeof target.addEventListener === 'function') {
      try {
        target.addEventListener('close', onDrop, { once: true });
        target.addEventListener('versionchange', onDrop, { once: true });
      } catch {
        /* minimal IDB mocks may omit EventTarget */
      }
    }
  };

  const openPartitionDb = async (myEpoch: number): Promise<IDBDatabase | null> => {
    if (disposed || myEpoch !== epoch) return null;
    const d = await idb.open();
    if (disposed || myEpoch !== epoch) return null;
    if (d) {
      observeDbLifecycle(d);
      return d;
    }
    // If IDB was previously open and then became unavailable (e.g. private-mode or external drop),
    // drop invalidated DB index pointers while keeping L1 fallback functional.
    if (pageIndexDb !== null) {
      pageIndexDb = null;
      pageIndexSeed = null;
      pageIndex.clear();
      for (const r of l1Pages.values()) pageIndex.upsert(r);
      pageIndexMemReady = true;
    }
    if (blobKeySetDb !== null) dropBlobKeySet();
    if (blobIndexDb !== null) {
      blobIndexDb = null;
      blobIndexSeed = null;
      blobIndex.clear();
      for (const b of memBlobs.values()) {
        blobIndex.upsert({
          id: b.id,
          size: b.size,
          pinned: b.pinned,
          state: b.state,
          pinRefs: b.pinRefs,
          createdAt: b.createdAt,
          touchedAt: b.touchedAt,
        });
      }
    }
    return null;
  };

  const isValidPageRecord = (raw: unknown): raw is CachedPageRecord =>
    isObj(raw) &&
    isStr(raw['key']) &&
    !PROTO_KEYS.has(raw['key']) &&
    isStr(raw['scopeKey']) &&
    (raw['kind'] === 'feed' || raw['kind'] === 'thread' || raw['kind'] === 'tasks' || raw['kind'] === 'snap') &&
    typeof raw['bytes'] === 'number' &&
    Number.isFinite(raw['bytes']) &&
    typeof raw['touchedAt'] === 'number' &&
    typeof raw['fetchedAt'] === 'number' &&
    typeof raw['schemaVersion'] === 'number' &&
    'payload' in raw;

  const ensurePageIndex = async (d: IDBDatabase, myEpoch: number): Promise<boolean> => {
    if (!hasStore(d, 'pages')) return false;
    if (pageIndexDb === d) return true;
    if (!pageIndexSeed) {
      const hadPriorDb = pageIndexDb !== null || pageIndexMemReady;
      const seedEpoch = myEpoch;
      pageIndexSeed = (async () => {
        try {
          const rows = await scanStoreRecords(d.transaction('pages', 'readonly').objectStore('pages'), 't');
          if (disposed || seedEpoch !== epoch) return;
          const valid: CachedPageRecord[] = [];
          const staleKeys: string[] = [];
          for (const raw of rows) {
            if (!isValidPageRecord(raw)) continue;
            if (!recordMatchesFence(raw)) {
              staleKeys.push(raw.key);
              continue;
            }
            valid.push(raw);
          }
          valid.sort((a, b) => a.touchedAt - b.touchedAt || a.fetchedAt - b.fetchedAt);
          pageIndex.clear();
          const liveKeys = new Set<string>();
          for (const rec of valid) {
            pageIndex.upsert(rec);
            liveKeys.add(rec.key);
          }
          // Reconcile L1 if the underlying IDB was wiped/reopened (e.g. Safari ITP eviction).
          if (hadPriorDb || l1Pages.size > 0) {
            for (const key of [...l1Pages.keys()]) {
              if (!liveKeys.has(key)) deleteL1Page(key);
            }
          }
          pageIndexDb = d;
          pageIndexMemReady = false;
          if (staleKeys.length > 0) {
            void idb.runWrite(async (wd) => {
              if (disposed || seedEpoch !== epoch || !hasStore(wd, 'pages')) return;
              const tx = wd.transaction('pages', 'readwrite');
              const st = tx.objectStore('pages');
              for (const k of staleKeys) st.delete(k);
              await txP(tx);
            });
          }
        } catch {
          markDegraded('pages_index');
        } finally {
          pageIndexSeed = null;
        }
      })();
    }
    await pageIndexSeed;
    return !disposed && myEpoch === epoch && pageIndexDb === d;
  };

  const ensureBlobIndex = async (d: IDBDatabase, myEpoch: number): Promise<boolean> => {
    if (!hasStore(d, 'blobs')) return false;
    if (blobIndexDb === d) return true;
    if (!blobIndexSeed) {
      const seedEpoch = myEpoch;
      blobIndexSeed = (async () => {
        try {
          const rows = await scanStoreRecords(d.transaction('blobs', 'readonly').objectStore('blobs'), 't');
          if (disposed || seedEpoch !== epoch) return;
          const valid: BlobIndexEntry[] = [];
          for (const raw of rows) {
            if (!isObj(raw) || !isStr(raw['id'])) continue;
            const size = typeof raw['size'] === 'number' && Number.isFinite(raw['size'])
              ? Math.max(0, raw['size'])
              : raw['data'] instanceof Blob
                ? raw['data'].size
                : 0;
            const pinned: 0 | 1 = raw['pinned'] === 1 ? 1 : 0;
            const state: 'cached' | 'staged' = raw['state'] === 'staged' ? 'staged' : 'cached';
            const pinRefs = Array.isArray(raw['pinRefs']) ? raw['pinRefs'].filter(isStr) : [];
            const createdAt = typeof raw['createdAt'] === 'number' && Number.isFinite(raw['createdAt']) ? raw['createdAt'] : 0;
            const touchedAt = typeof raw['touchedAt'] === 'number' && Number.isFinite(raw['touchedAt']) ? raw['touchedAt'] : createdAt;
            valid.push({ id: raw['id'], size, pinned, state, pinRefs, createdAt, touchedAt });
          }
          valid.sort((a, b) => a.touchedAt - b.touchedAt || a.createdAt - b.createdAt);
          blobIndex.clear();
          for (const meta of valid) blobIndex.upsert(meta);
          blobIndexDb = d;
          dropBlobKeySet();
        } catch {
          markDegraded('blobs_index');
        } finally {
          blobIndexSeed = null;
        }
      })();
    }
    await blobIndexSeed;
    return !disposed && myEpoch === epoch && blobIndexDb === d;
  };

  /** Seeds a key-only presence set for cold `hasBlob`/`getBlobMeta` checks without reading `Blob` payloads. */
  const ensureBlobKeys = async (d: IDBDatabase, myEpoch: number): Promise<Set<string> | null> => {
    if (!hasStore(d, 'blobs')) return null;
    if (blobKeySetDb === d && blobKeySet !== null) return blobKeySet;
    if (!blobKeySetSeed) {
      const seedEpoch = myEpoch;
      blobKeySetSeed = (async () => {
        try {
          const st = d.transaction('blobs', 'readonly').objectStore('blobs');
          if (typeof st.getAllKeys !== 'function') return null;
          const rawKeys = await reqP(st.getAllKeys());
          if (disposed || seedEpoch !== epoch || blobIndexDb === d) return null;
          const next = new Set<string>();
          for (const k of rawKeys) {
            if (isStr(k)) next.add(k);
          }
          blobKeySet = next;
          blobKeySetDb = d;
          return next;
        } catch {
          return null;
        } finally {
          blobKeySetSeed = null;
        }
      })();
    }
    const keys = await blobKeySetSeed;
    if (disposed || myEpoch !== epoch) return null;
    return blobKeySetDb === d ? (blobKeySet ?? keys) : null;
  };

  /**
   * Executes one step (`1..4`) of the `specs/offline.md` §4.2 quota-pressure eviction cascade using
   * the O(1) `blobIndex` and `pageIndex` metadata indexes (never touching `outbox`, `drafts`,
   * `local`, or `staged`/`pinned === 1` blobs) and keeps L1 + LRU totals exact on commit.
   */
  const evictRemoteForQuotaStep = async (wd: IDBDatabase, step: number, myEpoch: number): Promise<void> => {
    if (disposed || myEpoch !== epoch) return;
    if (step <= 2 && hasStore(wd, 'blobs')) await ensureBlobIndex(wd, myEpoch);
    if ((step === 2 || step === 3) && hasStore(wd, 'pages')) await ensurePageIndex(wd, myEpoch);
    if (disposed || myEpoch !== epoch) return;

    const blobDrop = step === 1
      ? blobIndex.peekEvictFraction(0.5)
      : step === 2
        ? blobIndex.peekEvictFraction(1)
        : [];
    const pageDrop = step === 2
      ? pageIndex.peekEvictFraction(0.5)
      : step === 3
        ? pageIndex.peekEvictFraction(1)
        : [];
    let recordDrop: string[] = [];
    if (step >= 3 && hasStore(wd, 'records')) {
      const [outboxRows, recRows] = await Promise.all([
        hasStore(wd, 'outbox')
          ? scanStoreRecords(wd.transaction('outbox', 'readonly').objectStore('outbox')).catch(() => [])
          : Promise.resolve([]),
        scanStoreRecords(wd.transaction('records', 'readonly').objectStore('records'), 't').catch(() => []),
      ]);
      if (disposed || myEpoch !== epoch) return;
      const pinnedRecords = collectOutboxPinnedRecordKeys(outboxRows);
      const evictable: { key: string; touchedAt: number }[] = [];
      for (const x of recRows) {
        if (isObj(x) && isStr(x['key']) && !pinnedRecords.has(x['key'])) {
          evictable.push({ key: x['key'], touchedAt: typeof x['touchedAt'] === 'number' ? x['touchedAt'] : 0 });
        }
      }
      evictable.sort((a, b) => a.touchedAt - b.touchedAt);
      const take = step === 3 ? Math.ceil(evictable.length / 2) : evictable.length;
      recordDrop = evictable.slice(0, take).map((r) => r.key);
    }

    const stores: string[] = [];
    if (blobDrop.length > 0 && hasStore(wd, 'blobs')) stores.push('blobs');
    if (pageDrop.length > 0 && hasStore(wd, 'pages')) stores.push('pages');
    if (step >= 3 && hasStore(wd, 'boot_snapshot')) stores.push('boot_snapshot');
    if (recordDrop.length > 0 && hasStore(wd, 'records')) stores.push('records');
    if (step >= 4 && hasStore(wd, 'meta')) stores.push('meta');
    if (stores.length === 0) return;

    const tx = wd.transaction(stores, 'readwrite');
    if (stores.includes('blobs')) {
      const bs = tx.objectStore('blobs');
      for (const id of blobDrop) bs.delete(id);
    }
    if (stores.includes('pages')) {
      const ps = tx.objectStore('pages');
      for (const key of pageDrop) ps.delete(key);
    }
    if (stores.includes('boot_snapshot')) tx.objectStore('boot_snapshot').clear();
    if (stores.includes('records')) {
      const rs = tx.objectStore('records');
      for (const key of recordDrop) rs.delete(key);
    }
    if (stores.includes('meta')) tx.objectStore('meta').clear();
    await txP(tx);
    if (disposed || myEpoch !== epoch) return;

    for (const id of blobDrop) {
      blobIndex.remove(id);
      lastBlobTouch.delete(id);
      revokeBlobUrl(id);
    }
    for (const key of pageDrop) {
      pageIndex.remove(key);
      deleteL1Page(key);
      bumpKeyGen(key);
    }
  };

  /**
   * Serialized quota-resilient write runner. Intercepts `QuotaExceededError` to run the O(1)
   * indexed remote-cache eviction cascade (steps 1..4), sets `storageDegraded`, never touches
   * `outbox`/`drafts`/`local`/`staged` blobs, and keeps the IDB handle alive for reads and
   * future re-hydration once quota pressure subsides.
   */
  const runQuotaSafeWrite = async (
    myEpoch: number,
    label: string,
    fn: (wd: IDBDatabase) => Promise<void>,
  ): Promise<{ readonly ok: boolean; readonly quotaExceeded: boolean; readonly error?: unknown }> => {
    let ok = false;
    let quotaExceeded = false;
    let lastError: unknown;
    await idb.runWrite(async (wd) => {
      if (disposed || myEpoch !== epoch) return;
      observeDbLifecycle(wd);
      for (let step = 0; step < 5; step++) {
        if (disposed || myEpoch !== epoch) return;
        if (step > 0) {
          try {
            await evictRemoteForQuotaStep(wd, step, myEpoch);
          } catch {
            /* continue cascade even if an eviction tx fails */
          }
          if (disposed || myEpoch !== epoch) return;
        }
        try {
          await fn(wd);
          ok = true;
          return;
        } catch (err) {
          lastError = err;
          if (!isQuotaError(err)) {
            markDegraded(label);
            return;
          }
          quotaExceeded = true;
          markDegraded('QuotaExceededError');
        }
      }
    });
    return lastError !== undefined ? { ok, quotaExceeded, error: lastError } : { ok, quotaExceeded };
  };

  const peekPage: OfflineCache['peekPage'] = <T = JsonValue>(key: string, pOpts?: PeekPageOptions) => {
    if (disposed || !key || PROTO_KEYS.has(key)) return null;
    if (
      (pOpts?.instanceId !== undefined && pOpts.instanceId.trim() !== partition.instanceId) ||
      (pOpts?.principalHash !== undefined && pOpts.principalHash.trim() !== partition.principalHash) ||
      (pOpts?.storeId !== undefined && pOpts.storeId.trim() !== partition.storeId)
    ) {
      return null;
    }
    const hit = l1Pages.get(key);
    if (!hit) return null;
    if (!recordMatchesFence(hit)) {
      deleteL1Page(key);
      return null;
    }
    if (
      pOpts?.storeUid !== undefined &&
      pOpts.storeUid !== null &&
      hit.storeUid !== null &&
      hit.storeUid !== pOpts.storeUid
    ) {
      return null;
    }
    if (pOpts?.schemaVersion !== undefined && hit.schemaVersion !== pOpts.schemaVersion) {
      return null;
    }
    if (hit.stale === true && pOpts?.allowStale === false) return null;
    const t = now();
    if (pOpts?.maxAgeMs !== undefined) {
      if (!Number.isFinite(pOpts.maxAgeMs) || pOpts.maxAgeMs < 0 || t - hit.fetchedAt > pOpts.maxAgeMs) {
        return null;
      }
    }
    const nextTouch = t > hit.touchedAt ? t : hit.touchedAt;
    const touched: CachedPageRecord = nextTouch !== hit.touchedAt ? { ...hit, touchedAt: nextTouch } : hit;
    reinsertTail(l1Pages, key, touched);
    pageIndex.touch(key, nextTouch);
    const prevPersist = lastPageTouch.get(key) ?? hit.touchedAt;
    if (pageIndexDb !== null && nextTouch - prevPersist >= PAGE_TOUCH_THROTTLE_MS) {
      lastPageTouch.set(key, nextTouch);
      const touchEpoch = epoch;
      const touchGen = pageKeyGen.get(key) ?? 0;
      void idb.runWrite(async (wd) => {
        if (disposed || touchEpoch !== epoch || (pageKeyGen.get(key) ?? 0) !== touchGen || !hasStore(wd, 'pages')) {
          return;
        }
        try {
          const tx = wd.transaction('pages', 'readwrite');
          const st = tx.objectStore('pages');
          const q = st.get(key);
          q.onsuccess = () => {
            if (isValidPageRecord(q.result) && nextTouch > q.result.touchedAt) {
              st.put({ ...q.result, touchedAt: nextTouch });
            }
          };
          await txP(tx);
        } catch {
          /* touch updates are best-effort; never fail reads */
        }
      });
    }
    return touched as CachedPageRecord & { readonly payload: T };
  };

  const getPage: OfflineCache['getPage'] = async <T = JsonValue>(key: string) => {
    if (disposed || !key || PROTO_KEYS.has(key)) return null;
    const myEpoch = epoch;
    const startGen = pageKeyGen.get(key) ?? 0;
    const t = now();
    const d = await openPartitionDb(myEpoch);
    if (disposed || myEpoch !== epoch) return null;
    if (!hasStore(d, 'pages')) {
      const hit = l1Pages.get(key);
      if (!hit) return null;
      if (!recordMatchesFence(hit)) {
        deleteL1Page(key);
        pageIndex.remove(key);
        return null;
      }
      const nextTouch = t > hit.touchedAt ? t : hit.touchedAt;
      const updated: CachedPageRecord = nextTouch !== hit.touchedAt ? { ...hit, touchedAt: nextTouch } : hit;
      reinsertTail(l1Pages, key, updated);
      pageIndex.touch(key, nextTouch);
      return updated as CachedPageRecord & { readonly payload: T };
    }
    try {
      const raw = await reqP(d.transaction('pages', 'readonly').objectStore('pages').get(key));
      if (disposed || myEpoch !== epoch) return null;
      const mutated = (pageKeyGen.get(key) ?? 0) !== startGen;
      if (!isValidPageRecord(raw)) {
        if (!mutated) {
          deleteL1Page(key);
          pageIndex.remove(key);
        }
        return mutated ? (l1Pages.get(key) as (CachedPageRecord & { readonly payload: T }) | undefined) ?? null : null;
      }
      if (!recordMatchesFence(raw)) {
        if (!mutated) {
          deleteL1Page(key);
          pageIndex.remove(key);
          void idb.runWrite(async (wd) => {
            if (disposed || myEpoch !== epoch || (pageKeyGen.get(key) ?? 0) !== startGen || !hasStore(wd, 'pages')) {
              return;
            }
            const tx = wd.transaction('pages', 'readwrite');
            tx.objectStore('pages').delete(key);
            await txP(tx).catch(() => undefined);
          });
        }
        return null;
      }
      if (mutated) {
        return (l1Pages.get(key) as (CachedPageRecord & { readonly payload: T }) | undefined) ?? null;
      }
      const l1Hit = l1Pages.get(key);
      const effectiveTouch = Math.max(raw.touchedAt, l1Hit?.touchedAt ?? 0);
      const needPersist = t - raw.touchedAt >= PAGE_TOUCH_THROTTLE_MS;
      const nextTouch = needPersist ? Math.max(t, effectiveTouch) : effectiveTouch;
      const out: CachedPageRecord = nextTouch !== raw.touchedAt ? { ...raw, touchedAt: nextTouch } : raw;
      setL1Page(out);
      if (pageIndexDb === d) {
        if (pageIndex.has(key)) pageIndex.touch(key, nextTouch);
        else pageIndex.upsert(out);
      }
      if (needPersist) {
        lastPageTouch.set(key, nextTouch);
        void idb.runWrite(async (wd) => {
          if (disposed || myEpoch !== epoch || (pageKeyGen.get(key) ?? 0) !== startGen || !hasStore(wd, 'pages')) {
            return;
          }
          try {
            const tx = wd.transaction('pages', 'readwrite');
            const st = tx.objectStore('pages');
            const q = st.get(key);
            q.onsuccess = () => {
              if (isValidPageRecord(q.result)) st.put({ ...q.result, touchedAt: nextTouch });
            };
            await txP(tx);
          } catch {
            /* best-effort touch persistence */
          }
        });
      }
      return out as CachedPageRecord & { readonly payload: T };
    } catch {
      return null;
    }
  };

  const putPage: OfflineCache['putPage'] = async (input) => {
    if (disposed || !input.key || PROTO_KEYS.has(input.key)) return false;
    const bytes = byteLen(input.payload);
    if (bytes > maxPageEntryBytes) return false;
    const pinned: 0 | 1 = input.pinned === 1 ? 1 : 0;
    if (pinned === 0 && (maxPages === 0 || maxPagesPerScope === 0 || bytes > maxPagesBytes)) {
      return false;
    }
    if (pinned === 0 && input.kind === 'snap' && maxSnapPages === 0) return false;
    const storeUid = input.storeUid !== undefined ? input.storeUid : activeStoreUid;
    const unboundWrite = pinned === 0 && activeSchemaVersion === null && (input.schemaVersion === undefined || input.schemaVersion === 1);
    const schemaVersion = input.schemaVersion ?? activeSchemaVersion ?? 1;
    if (activeStoreUid !== null && storeUid !== null && storeUid !== activeStoreUid) return false;
    if (pinned === 0 && activeSchemaVersion !== null && schemaVersion !== activeSchemaVersion) return false;

    const myEpoch = epoch;
    const t = now();
    const resolveRec = (): CachedPageRecord => ({
      key: input.key,
      scopeKey: input.scopeKey,
      kind: input.kind,
      storeUid: input.storeUid !== undefined ? input.storeUid : (storeUid ?? activeStoreUid),
      schemaVersion: unboundWrite && activeSchemaVersion !== null ? activeSchemaVersion : schemaVersion,
      asOfSeq: input.asOfSeq ?? 0,
      fetchedAt: t,
      touchedAt: t,
      bytes,
      ...(pinned === 1 ? { pinned: 1 as const } : {}),
      ...(input.stale ? { stale: true } : {}),
      payload: input.payload,
    });
    let rec: CachedPageRecord = resolveRec();
    const noteCommittedUnbound = (r: CachedPageRecord): void => {
      if (unboundWrite && activeSchemaVersion === null) unboundPageKeys.add(r.key);
    };
    const limits: PageEvictLimits = {
      maxPages,
      maxBytes: maxPagesBytes,
      maxPerScope: maxPagesPerScope,
      maxSnaps: maxSnapPages,
      ...(input.preserveKeys?.length ? { preserveKeys: new Set(input.preserveKeys) } : {}),
    };

    const d = await openPartitionDb(myEpoch);
    if (disposed || myEpoch !== epoch) return false;
    if (!hasStore(d, 'pages')) {
      rec = resolveRec();
      pageIndexMemReady = true;
      bumpKeyGen(rec.key);
      pageIndex.upsert(rec);
      const evicted = pageIndex.evict(limits, rec.scopeKey);
      const selfEvicted = evicted.includes(rec.key);
      for (const k of evicted) {
        unboundPageKeys.delete(k);
        deleteL1Page(k);
        bumpKeyGen(k);
      }
      if (!selfEvicted) {
        setL1Page(rec);
        lastPageTouch.set(rec.key, t);
        noteCommittedUnbound(rec);
      }
      return true;
    }

    let committed = false;
    const res = await runQuotaSafeWrite(myEpoch, 'putPage', async (wd) => {
      if (!hasStore(wd, 'pages')) return;
      const seeded = await ensurePageIndex(wd, myEpoch);
      if (!seeded || disposed || myEpoch !== epoch) return;
      rec = resolveRec();
      if (activeStoreUid !== null && rec.storeUid !== null && rec.storeUid !== activeStoreUid) return;
      if (pinned === 0 && activeSchemaVersion !== null && rec.schemaVersion !== activeSchemaVersion) return;

      // Snapshot affected entries for exact O(1) rollback if the IDB transaction aborts.
      const prevSelf = pageIndex.get(rec.key);
      const prevSelfCopy = prevSelf ? { ...prevSelf } : null;
      const existedInIdb = prevSelfCopy !== null;
      pageIndex.upsert(rec);
      const evicted = pageIndex.evict(limits, rec.scopeKey);
      const selfEvicted = evicted.includes(rec.key);

      // Recompute evicted entries only on failure via re-seed on next write; record keys to delete.
      const deleteKeys = selfEvicted
        ? evicted.filter((k) => k !== rec.key || existedInIdb)
        : evicted;
      const trackUnbound = unboundWrite && activeSchemaVersion === null && !selfEvicted;
      const hadUnbound = trackUnbound && unboundPageKeys.has(rec.key);
      if (trackUnbound) unboundPageKeys.add(rec.key);
      try {
        const tx = wd.transaction('pages', 'readwrite');
        const st = tx.objectStore('pages');
        if (!selfEvicted) st.put(rec);
        for (const k of deleteKeys) st.delete(k);
        await txP(tx);
      } catch (err) {
        if (trackUnbound && !hadUnbound) unboundPageKeys.delete(rec.key);
        // Transaction rolled back atomically in IDB; restore exact pre-tx index state.
        if (deleteKeys.length === 0 && !selfEvicted) {
          pageIndex.remove(rec.key);
          if (prevSelfCopy) {
            pageIndex.upsert({ ...prevSelfCopy, asOfSeq: 0, payload: null });
          }
        } else {
          pageIndexDb = null;
        }
        throw err;
      }

      if (disposed || myEpoch !== epoch) return;
      bumpKeyGen(rec.key);
      for (const k of evicted) {
        unboundPageKeys.delete(k);
        deleteL1Page(k);
        bumpKeyGen(k);
      }
      if (!selfEvicted) {
        if (unboundWrite && activeSchemaVersion !== null && rec.schemaVersion !== activeSchemaVersion) {
          rec = { ...rec, schemaVersion: activeSchemaVersion, storeUid: rec.storeUid ?? activeStoreUid };
        }
        setL1Page(rec);
        lastPageTouch.set(rec.key, t);
        noteCommittedUnbound(rec);
      }
      committed = true;
    });
    return res.ok && committed;
  };

  const deletePage = async (key: string): Promise<void> => {
    if (!key || PROTO_KEYS.has(key)) return;
    unboundPageKeys.delete(key);
    deleteL1Page(key);
    pageIndex.remove(key);
    bumpKeyGen(key);
    if (disposed) return;
    const myEpoch = epoch;
    await idb.runWrite(async (wd) => {
      if (disposed || myEpoch !== epoch || !hasStore(wd, 'pages')) return;
      const tx = wd.transaction('pages', 'readwrite');
      tx.objectStore('pages').delete(key);
      await txP(tx);
    });
  };

  const prunePluginManifests = async (keepVersions: readonly string[]): Promise<number> => {
    if (disposed) return 0;
    const unique: string[] = [];
    for (const v of keepVersions) {
      const trimmed = v.trim();
      if (!trimmed) continue;
      const idx = unique.indexOf(trimmed);
      if (idx >= 0) unique.splice(idx, 1);
      unique.push(trimmed);
    }
    const keep = new Set(unique.slice(-2).map((v) => `snap:mvp_plugins:${v}`));
    const shouldDrop = (k: string): boolean => isVersionedManifestKey(k) && !keep.has(k);
    const myEpoch = epoch;
    let removed = 0;
    for (const k of [...l1Pages.keys()]) {
      if (shouldDrop(k)) {
        deleteL1Page(k);
        pageIndex.remove(k);
        bumpKeyGen(k);
        removed++;
      }
    }
    const d = await openPartitionDb(myEpoch);
    if (disposed || myEpoch !== epoch || !hasStore(d, 'pages')) return removed;
    await idb.runWrite(async (wd) => {
      if (disposed || myEpoch !== epoch || !hasStore(wd, 'pages')) return;
      const tx = wd.transaction('pages', 'readwrite');
      const st = tx.objectStore('pages');
      const q = st.getAllKeys();
      q.onsuccess = () => {
        for (const raw of q.result) {
          if (isStr(raw) && shouldDrop(raw)) {
            st.delete(raw);
            if (pageIndex.remove(raw)) removed++;
            else if (!pageKeyGen.has(raw)) removed++;
            deleteL1Page(raw);
            bumpKeyGen(raw);
          }
        }
      };
      await txP(tx);
    });
    return removed;
  };

  const markPagesStale = async (): Promise<number> => {
    if (disposed) return 0;
    const myEpoch = epoch;
    // Mark live L1 entries synchronously so `peekPage` immediately observes `stale: true`
    // (and returns `null` when `allowStale: false`).
    const syncMarked = new Set<string>();
    for (const [k, r] of [...l1Pages.entries()]) {
      if (!r.stale && isStaleMarkTarget(r.kind, k)) {
        l1Pages.set(k, { ...r, stale: true });
        bumpKeyGen(k);
        syncMarked.add(k);
      }
    }
    const d = await openPartitionDb(myEpoch);
    if (disposed || myEpoch !== epoch) return 0;
    if (!hasStore(d, 'pages')) {
      for (const k of syncMarked) pageIndex.markStale(k);
      return syncMarked.size;
    }
    await ensurePageIndex(d, myEpoch);
    if (disposed || myEpoch !== epoch) return 0;
    const targets = new Set<string>([...syncMarked, ...pageIndex.staleTargets]);
    if (targets.size === 0) return 0;
    let marked = 0;
    const persistedKeys: string[] = [];
    await idb.runWrite(async (wd) => {
      if (disposed || myEpoch !== epoch || !hasStore(wd, 'pages')) return;
      marked = 0;
      persistedKeys.length = 0;
      const tx = wd.transaction('pages', 'readwrite');
      const st = tx.objectStore('pages');
      for (const key of targets) {
        const q = st.get(key);
        q.onsuccess = () => {
          const raw = q.result;
          if (!isValidPageRecord(raw)) return;
          if (!raw.stale && isStaleMarkTarget(raw.kind, raw.key)) {
            st.put({ ...raw, stale: true });
            persistedKeys.push(raw.key);
            marked++;
          }
        };
      }
      await txP(tx);
    });
    if (disposed || myEpoch !== epoch) return 0;
    for (const key of persistedKeys) {
      pageIndex.markStale(key);
      const l1 = l1Pages.get(key);
      if (l1 && !l1.stale) {
        l1Pages.set(key, { ...l1, stale: true });
        bumpKeyGen(key);
      }
    }
    return Math.max(marked, syncMarked.size);
  };

  const stripDeletedNode = async (nodeId: string): Promise<number> => {
    if (disposed || !nodeId) return 0;
    const myEpoch = epoch;
    const taskDetailKey = tasksDetailKey(nodeId);
    // Synchronously strip from L1 so `peekPage` never resurrects a deleted message or task.
    const l1Touched = new Set<string>();
    if (l1Pages.has(taskDetailKey)) {
      deleteL1Page(taskDetailKey);
      bumpKeyGen(taskDetailKey);
      l1Touched.add(taskDetailKey);
    }
    for (const [k, r] of [...l1Pages.entries()]) {
      if (!isNodeBearingKind(r.kind)) continue;
      const res = stripNodeFromPayload(r.payload, nodeId);
      if (res.changed) {
        const nextBytes = byteLen(res.next);
        l1Bytes += nextBytes - r.bytes;
        l1Pages.set(k, { ...r, payload: res.next, bytes: nextBytes });
        bumpKeyGen(k);
        l1Touched.add(k);
      }
    }
    const d = await openPartitionDb(myEpoch);
    if (disposed || myEpoch !== epoch) return 0;
    if (!hasStore(d, 'pages')) {
      pageIndex.remove(taskDetailKey);
      for (const k of l1Touched) {
        const r = l1Pages.get(k);
        if (r) pageIndex.updateBytes(k, r.bytes);
      }
      return l1Touched.size;
    }
    await ensurePageIndex(d, myEpoch);
    if (disposed || myEpoch !== epoch) return 0;
    const hasDetail = pageIndex.has(taskDetailKey) || l1Touched.has(taskDetailKey);
    const candidates = [...pageIndex.nodeBearing].filter((k) => k !== taskDetailKey);
    if (!hasDetail && candidates.length === 0) return l1Touched.size;

    const updatedBytes = new Map<string, CachedPageRecord>();
    let removedDetail = false;
    await idb.runWrite(async (wd) => {
      if (disposed || myEpoch !== epoch || !hasStore(wd, 'pages')) return;
      updatedBytes.clear();
      removedDetail = false;
      const tx = wd.transaction('pages', 'readwrite');
      const st = tx.objectStore('pages');
      if (hasDetail) {
        if (pageIndex.has(taskDetailKey)) removedDetail = true;
        st.delete(taskDetailKey);
      }
      for (const key of candidates) {
        const q = st.get(key);
        q.onsuccess = () => {
          const raw = q.result;
          if (!isValidPageRecord(raw) || !isNodeBearingKind(raw.kind)) return;
          const res = stripNodeFromPayload(raw.payload, nodeId);
          if (res.changed) {
            const nextRec: CachedPageRecord = { ...raw, payload: res.next, bytes: byteLen(res.next) };
            st.put(nextRec);
            updatedBytes.set(key, nextRec);
          }
        };
      }
      await txP(tx);
    });
    if (disposed || myEpoch !== epoch) return 0;
    if (hasDetail) {
      pageIndex.remove(taskDetailKey);
      deleteL1Page(taskDetailKey);
      bumpKeyGen(taskDetailKey);
    }
    for (const [key, nextRec] of updatedBytes) {
      pageIndex.updateBytes(key, nextRec.bytes);
      if (l1Pages.has(key)) {
        setL1Page(nextRec);
        bumpKeyGen(key);
      }
    }
    const allChanged = new Set<string>(l1Touched);
    if (removedDetail) allChanged.add(taskDetailKey);
    for (const key of updatedBytes.keys()) allChanged.add(key);
    return allChanged.size;
  };

  const peekBlobMeta: OfflineCache['peekBlobMeta'] = (blobId) => {
    if (disposed || !BLOB_ID_RE.test(blobId)) return null;
    if (blobIndexDb !== null) {
      const idx = blobIndex.get(blobId);
      if (idx) return toBlobMeta(idx);
    } else {
      const mem = memBlobs.get(blobId);
      if (mem) return toBlobMeta(mem);
    }
    const pending = pendingBlobWrites.get(blobId);
    return pending ? toBlobMeta(pending.rec) : null;
  };

  const hasBlob: OfflineCache['hasBlob'] = async (blobId) => {
    if (disposed || !BLOB_ID_RE.test(blobId)) return false;
    if (pendingBlobWrites.has(blobId)) return true;
    const myEpoch = epoch;
    const d = await openPartitionDb(myEpoch);
    if (disposed || myEpoch !== epoch) return false;
    if (!hasStore(d, 'blobs')) return memBlobs.has(blobId);
    if (blobIndexDb === d) return blobIndex.get(blobId) !== undefined;
    const keys = await ensureBlobKeys(d, myEpoch);
    if (disposed || myEpoch !== epoch) return false;
    if (blobIndexDb === d) return blobIndex.get(blobId) !== undefined;
    if (keys) return keys.has(blobId);
    const seeded = await ensureBlobIndex(d, myEpoch);
    return seeded && blobIndex.get(blobId) !== undefined;
  };

  const getBlobMeta: OfflineCache['getBlobMeta'] = async (blobId) => {
    if (disposed || !BLOB_ID_RE.test(blobId)) return null;
    const myEpoch = epoch;
    const d = await openPartitionDb(myEpoch);
    if (disposed || myEpoch !== epoch) return null;
    const pending = pendingBlobWrites.get(blobId);
    if (!hasStore(d, 'blobs')) {
      const hit = memBlobs.get(blobId);
      if (hit) return toBlobMeta(hit);
      return pending ? toBlobMeta(pending.rec) : null;
    }
    if (blobIndexDb === d) {
      const hit = blobIndex.get(blobId);
      if (hit) return toBlobMeta(hit);
      return pending ? toBlobMeta(pending.rec) : null;
    }
    if (pending) return toBlobMeta(pending.rec);
    const keys = await ensureBlobKeys(d, myEpoch);
    if (disposed || myEpoch !== epoch) return null;
    if (blobIndexDb === d) {
      const hit = blobIndex.get(blobId);
      return hit ? toBlobMeta(hit) : null;
    }
    if (keys && !keys.has(blobId)) return null;
    const seeded = await ensureBlobIndex(d, myEpoch);
    if (!seeded || disposed || myEpoch !== epoch) return null;
    const hit = blobIndex.get(blobId);
    return hit ? toBlobMeta(hit) : null;
  };

  const getBlobInternal = async (blobId: string): Promise<CachedBlobRecord | null> => {
    if (disposed || !isBlobStorageKey(blobId)) return null;
    const pending = pendingBlobWrites.get(blobId);
    if (pending) return pending.rec;
    const myEpoch = epoch;
    const t = now();
    const d = await openPartitionDb(myEpoch);
    if (disposed || myEpoch !== epoch) return null;
    if (!hasStore(d, 'blobs')) {
      const hit = memBlobs.get(blobId);
      if (!hit) return null;
      if (t - hit.touchedAt >= BLOB_TOUCH_THROTTLE_MS) {
        const next: CachedBlobRecord = { ...hit, touchedAt: t };
        memBlobs.set(blobId, next);
        blobIndex.touch(blobId, t);
        return next;
      }
      blobIndex.touch(blobId, Math.max(t, hit.touchedAt));
      return hit;
    }
    if (blobIndexDb === d && BLOB_THUMB_KEY_RE.test(blobId) && !blobIndex.get(blobId)) {
      return null;
    }
    try {
      const raw = await reqP(d.transaction('blobs', 'readonly').objectStore('blobs').get(blobId));
      if (disposed || myEpoch !== epoch) return null;
      if (!isObj(raw) || !(raw['data'] instanceof Blob)) {
        blobIndex.remove(blobId);
        blobKeySet?.delete(blobId);
        return null;
      }
      const rec = raw as unknown as CachedBlobRecord;
      if (blobIndexDb === d) blobIndex.touch(blobId, Math.max(t, rec.touchedAt));
      const prevTouch = lastBlobTouch.get(blobId) ?? rec.touchedAt;
      if (t - prevTouch >= BLOB_TOUCH_THROTTLE_MS) {
        lastBlobTouch.set(blobId, t);
        void idb.runWrite(async (wd) => {
          if (disposed || myEpoch !== epoch || !hasStore(wd, 'blobs')) return;
          try {
            const tx = wd.transaction('blobs', 'readwrite');
            const st = tx.objectStore('blobs');
            const q = st.get(blobId);
            q.onsuccess = () => {
              if (isObj(q.result)) st.put({ ...q.result, touchedAt: t });
            };
            await txP(tx);
          } catch {
            /* best-effort touch persistence */
          }
        });
      }
      return rec;
    } catch {
      return null;
    }
  };

  const getBlob = async (blobId: string): Promise<CachedBlobRecord | null> => {
    if (!BLOB_ID_RE.test(blobId)) return null;
    return getBlobInternal(blobId);
  };

  const putBlobInternal: OfflineCache['putBlob'] = async (blobId, data, meta) => {
    if (disposed || !isBlobStorageKey(blobId)) return false;
    const pinned: 0 | 1 = meta?.pinned === 1 ? 1 : 0;
    const state: 'cached' | 'staged' = meta?.state ?? 'cached';
    const incomingProtected = isProtectedBlob({ pinned, state });
    if (!incomingProtected && (data.size > maxBlobEntryBytes || maxBlobs === 0 || data.size > maxBlobsBytes)) {
      return false;
    }
    const myEpoch = epoch;
    const t = now();
    const mime = normalizeMime(meta?.mime || data.type) || 'application/octet-stream';
    const rec: CachedBlobRecord = {
      id: blobId,
      mime,
      filename: meta?.filename ?? blobId,
      size: data.size,
      data,
      state,
      pinned,
      pinRefs: meta?.pinRefs ? [...meta.pinRefs] : [],
      createdAt: t,
      touchedAt: t,
    };
    const metaEntry: BlobIndexEntry = {
      id: blobId,
      size: rec.size,
      pinned: rec.pinned,
      state: rec.state,
      pinRefs: rec.pinRefs,
      createdAt: t,
      touchedAt: t,
    };
    const d = await openPartitionDb(myEpoch);
    if (disposed || myEpoch !== epoch) return false;
    if (!hasStore(d, 'blobs')) {
      const existing = memBlobs.get(blobId);
      if (existing && isProtectedBlob(existing) && !incomingProtected) {
        memBlobs.set(blobId, { ...existing, touchedAt: t });
        blobIndex.touch(blobId, t);
        return true;
      }
      memBlobs.set(blobId, rec);
      blobIndex.upsert(metaEntry);
      for (const id of blobIndex.evict(maxBlobs, maxBlobsBytes)) {
        memBlobs.delete(id);
        pendingBlobWrites.delete(id);
        lastBlobTouch.delete(id);
      }
      return true;
    }

    let committed = false;
    const res = await runQuotaSafeWrite(myEpoch, 'putBlob', async (wd) => {
      if (!hasStore(wd, 'blobs')) return;
      const seeded = await ensureBlobIndex(wd, myEpoch);
      if (!seeded || disposed || myEpoch !== epoch) return;

      const cur = blobIndex.get(blobId);
      if (cur && isProtectedBlob(cur) && !incomingProtected) {
        const tx = wd.transaction('blobs', 'readwrite');
        const st = tx.objectStore('blobs');
        const q = st.get(blobId);
        q.onsuccess = () => {
          if (isObj(q.result)) st.put({ ...q.result, touchedAt: t });
        };
        await txP(tx);
        if (!disposed && myEpoch === epoch) {
          blobIndex.touch(blobId, t);
          lastBlobTouch.set(blobId, t);
          committed = true;
        }
        return;
      }

      const prevCopy = cur ? { ...cur } : null;
      blobIndex.upsert(metaEntry);
      const evicted = blobIndex.evict(maxBlobs, maxBlobsBytes);
      const selfEvicted = evicted.includes(blobId);
      const deleteIds = selfEvicted
        ? evicted.filter((id) => id !== blobId || prevCopy !== null)
        : evicted;
      try {
        const tx = wd.transaction('blobs', 'readwrite');
        const st = tx.objectStore('blobs');
        if (!selfEvicted) st.put(rec);
        for (const id of deleteIds) st.delete(id);
        await txP(tx);
      } catch (err) {
        if (deleteIds.length === 0 && !selfEvicted) {
          blobIndex.remove(blobId);
          if (prevCopy) blobIndex.upsert(prevCopy);
        } else {
          blobIndexDb = null;
          dropBlobKeySet();
        }
        throw err;
      }

      if (disposed || myEpoch !== epoch) return;
      for (const id of evicted) {
        pendingBlobWrites.delete(id);
        lastBlobTouch.delete(id);
      }
      if (!selfEvicted) lastBlobTouch.set(blobId, t);
      committed = true;
    });
    return res.ok && committed;
  };

  const putBlob: OfflineCache['putBlob'] = async (blobId, data, meta) => {
    if (!BLOB_ID_RE.test(blobId)) return false;
    return putBlobInternal(blobId, data, meta);
  };

  const checkStagedCap = (existing: BlobIndexEntry | undefined, size: number): void => {
    if (existing && isProtectedBlob(existing)) return;
    if (blobIndex.stagedCount + 1 > maxStagedBlobs || blobIndex.stagedBytes + size > maxStagedBlobsBytes) {
      throw Object.assign(
        new Error('Offline staged attachment limit reached (64 files / 32 MiB).'),
        { code: 'E_STAGED_QUOTA' },
      );
    }
  };

  const stageBlob: OfflineCache['stageBlob'] = async (data, sOpts) => {
    const pinRef = sOpts.pinRef.trim();
    if (!pinRef) throw new Error('stageBlob requires a non-empty pinRef');
    const cap = sOpts.maxBytes ?? maxBlobEntryBytes;
    if (data.size > cap) {
      throw Object.assign(new Error(`Attachment exceeds ${cap} byte limit.`), { code: 'E_BLOB_TOO_LARGE' });
    }
    const myEpoch = epoch;
    const blobId = await sha256Hex(data);
    const t = now();
    const d = await openPartitionDb(myEpoch);
    if (disposed || myEpoch !== epoch) {
      throw Object.assign(new Error('Offline cache was cleared.'), { code: 'E_STORAGE_FAILED' });
    }
    if (!hasStore(d, 'blobs')) {
      const existing = memBlobs.get(blobId);
      checkStagedCap(blobIndex.get(blobId), data.size);
      const pinRefs = [...new Set([...(existing?.pinRefs ?? []), pinRef])];
      const mime = normalizeMime(sOpts.mime || data.type || existing?.mime) || 'application/octet-stream';
      const rec: CachedBlobRecord = {
        id: blobId,
        mime,
        filename: sOpts.filename || existing?.filename || blobId,
        size: data.size,
        data,
        state: existing?.state === 'cached' ? 'cached' : 'staged',
        pinned: 1,
        pinRefs,
        createdAt: existing?.createdAt ?? t,
        touchedAt: t,
      };
      memBlobs.set(blobId, rec);
      blobIndex.upsert({
        id: blobId,
        size: rec.size,
        pinned: 1,
        state: rec.state,
        pinRefs,
        createdAt: rec.createdAt,
        touchedAt: t,
      });
      return rec;
    }

    let saved: CachedBlobRecord | null = null;
    let capErr: Error | null = null;
    const res = await runQuotaSafeWrite(myEpoch, 'stageBlob', async (wd) => {
      if (!hasStore(wd, 'blobs')) return;
      const seeded = await ensureBlobIndex(wd, myEpoch);
      if (!seeded || disposed || myEpoch !== epoch) return;
      capErr = null;
      saved = null;
      try {
        checkStagedCap(blobIndex.get(blobId), data.size);
      } catch (err) {
        capErr = err instanceof Error ? err : new Error(String(err));
        return;
      }
      let candidate: CachedBlobRecord | null = null;
      const tx = wd.transaction('blobs', 'readwrite');
      const st = tx.objectStore('blobs');
      const q = st.get(blobId);
      q.onsuccess = () => {
        const cur = isObj(q.result) && isStr(q.result['id']) ? q.result : null;
        const prevRefs = cur && Array.isArray(cur['pinRefs']) ? cur['pinRefs'].filter(isStr) : [];
        const pinRefs = [...new Set([...prevRefs, pinRef])];
        const prevMime = cur && isStr(cur['mime']) ? cur['mime'] : undefined;
        const prevName = cur && isStr(cur['filename']) ? cur['filename'] : undefined;
        const prevCreated = cur && typeof cur['createdAt'] === 'number' ? cur['createdAt'] : t;
        const mime = normalizeMime(sOpts.mime || data.type || prevMime) || 'application/octet-stream';
        candidate = {
          id: blobId,
          mime,
          filename: sOpts.filename || prevName || blobId,
          size: data.size,
          data,
          state: cur?.['state'] === 'cached' ? 'cached' : 'staged',
          pinned: 1,
          pinRefs,
          createdAt: prevCreated,
          touchedAt: t,
        };
        st.put(candidate);
      };
      await txP(tx);
      if (!disposed && myEpoch === epoch && candidate) {
        const finalRec: CachedBlobRecord = candidate;
        saved = finalRec;
        blobIndex.upsert({
          id: blobId,
          size: finalRec.size,
          pinned: 1,
          state: finalRec.state,
          pinRefs: finalRec.pinRefs,
          createdAt: finalRec.createdAt,
          touchedAt: t,
        });
      }
    });
    if (capErr) throw capErr;
    if (!res.ok || !saved) {
      throw Object.assign(new Error('Could not save attachment for offline use (storage full).'), {
        code: 'E_STORAGE_FAILED',
      });
    }
    lastBlobTouch.set(blobId, t);
    return saved;
  };

  const addBlobPin: OfflineCache['addBlobPin'] = async (blobId, pinRef) => {
    const ref = pinRef.trim();
    if (disposed || !BLOB_ID_RE.test(blobId) || !ref) return false;
    const myEpoch = epoch;
    const t = now();
    const d = await openPartitionDb(myEpoch);
    if (disposed || myEpoch !== epoch) return false;
    if (!hasStore(d, 'blobs')) {
      const cur = memBlobs.get(blobId);
      if (!cur) return false;
      const pinRefs = [...new Set([...cur.pinRefs, ref])];
      memBlobs.set(blobId, { ...cur, pinned: 1, pinRefs, touchedAt: t });
      blobIndex.upsert({
        id: blobId,
        size: cur.size,
        pinned: 1,
        state: cur.state,
        pinRefs,
        createdAt: cur.createdAt,
        touchedAt: t,
      });
      return true;
    }
    let committedMeta: BlobIndexEntry | null = null;
    await runQuotaSafeWrite(myEpoch, 'addBlobPin', async (wd) => {
      if (!hasStore(wd, 'blobs')) return;
      committedMeta = null;
      let nextMeta: BlobIndexEntry | null = null;
      const tx = wd.transaction('blobs', 'readwrite');
      const st = tx.objectStore('blobs');
      const q = st.get(blobId);
      q.onsuccess = () => {
        const cur = q.result;
        if (!isObj(cur) || !isStr(cur['id'])) return;
        const prev = Array.isArray(cur['pinRefs']) ? cur['pinRefs'].filter(isStr) : [];
        const pinRefs = [...new Set([...prev, ref])];
        st.put({ ...cur, pinned: 1, pinRefs, touchedAt: t });
        nextMeta = {
          id: blobId,
          size: typeof cur['size'] === 'number' ? cur['size'] : 0,
          pinned: 1,
          state: cur['state'] === 'staged' ? 'staged' : 'cached',
          pinRefs,
          createdAt: typeof cur['createdAt'] === 'number' ? cur['createdAt'] : t,
          touchedAt: t,
        };
      };
      await txP(tx);
      committedMeta = nextMeta;
    });
    if (committedMeta && !disposed && myEpoch === epoch) {
      if (blobIndexDb !== null) blobIndex.upsert(committedMeta);
      const leased = activeUrls.get(blobId);
      if (leased) leased.protectedRecord = true;
    }
    return committedMeta !== null;
  };

  const releaseBlobPin: OfflineCache['releaseBlobPin'] = async (blobId, pinRef) => {
    const ref = pinRef.trim();
    if (disposed || !BLOB_ID_RE.test(blobId) || !ref) return;
    const myEpoch = epoch;
    const d = await openPartitionDb(myEpoch);
    if (disposed || myEpoch !== epoch) return;
    if (!hasStore(d, 'blobs')) {
      const cur = memBlobs.get(blobId);
      if (!cur) return;
      const next = cur.pinRefs.filter((p) => p !== ref);
      if (next.length === 0 && cur.state === 'staged') {
        memBlobs.delete(blobId);
        blobIndex.remove(blobId);
        const leased = activeUrls.get(blobId);
        if (leased) leased.protectedRecord = false;
      } else {
        const pinned: 0 | 1 = next.length > 0 ? 1 : 0;
        memBlobs.set(blobId, { ...cur, pinRefs: next, pinned });
        blobIndex.upsert({
          id: blobId,
          size: cur.size,
          pinned,
          state: cur.state,
          pinRefs: next,
          createdAt: cur.createdAt,
          touchedAt: cur.touchedAt,
        });
      }
      return;
    }
    let deleted = false;
    let updatedMeta: BlobIndexEntry | null = null;
    await idb.runWrite(async (wd) => {
      if (disposed || myEpoch !== epoch || !hasStore(wd, 'blobs')) return;
      deleted = false;
      updatedMeta = null;
      const tx = wd.transaction('blobs', 'readwrite');
      const st = tx.objectStore('blobs');
      const q = st.get(blobId);
      q.onsuccess = () => {
        const cur = q.result;
        if (!isObj(cur) || !isStr(cur['id'])) return;
        const prev = Array.isArray(cur['pinRefs']) ? cur['pinRefs'].filter(isStr) : [];
        const next = prev.filter((p) => p !== ref);
        const state: 'cached' | 'staged' = cur['state'] === 'staged' ? 'staged' : 'cached';
        if (next.length === 0 && state === 'staged') {
          st.delete(blobId);
          deleted = true;
        } else {
          const pinned: 0 | 1 = next.length > 0 ? 1 : 0;
          st.put({ ...cur, pinRefs: next, pinned });
          updatedMeta = {
            id: blobId,
            size: typeof cur['size'] === 'number' ? cur['size'] : 0,
            pinned,
            state,
            pinRefs: next,
            createdAt: typeof cur['createdAt'] === 'number' ? cur['createdAt'] : 0,
            touchedAt: typeof cur['touchedAt'] === 'number' ? cur['touchedAt'] : 0,
          };
        }
      };
      await txP(tx);
    });
    if (disposed || myEpoch !== epoch) return;
    if (deleted) {
      blobIndex.remove(blobId);
      blobKeySet?.delete(blobId);
      lastBlobTouch.delete(blobId);
      const leased = activeUrls.get(blobId);
      if (leased) leased.protectedRecord = false;
    } else if (updatedMeta) {
      if (blobIndexDb !== null) blobIndex.upsert(updatedMeta);
      const leased = activeUrls.get(blobId);
      if (leased) leased.protectedRecord = isProtectedBlob(updatedMeta);
    }
  };

  const reconcileOutboxBlobPins: OfflineCache['reconcileOutboxBlobPins'] = (entries, saveOpts) => {
    if (blobIndexDb === null && blobKeySetDb !== null) dropBlobKeySet();
    if (memBlobs.size === 0 && blobIndex.entries.size === 0) return;
    const wanted = new Map<string, string[]>();
    const promote = new Set(saveOpts?.promoteBlobs ?? []);
    for (const e of entries) {
      if (e.status === 'acked') continue;
      for (const b of e.blobRefs ?? []) {
        const arr = wanted.get(b);
        const ref = `op:${e.clientOpId}`;
        if (arr) arr.push(ref);
        else wanted.set(b, [ref]);
      }
    }
    for (const [id, cur] of [...memBlobs.entries()]) {
      const nonOp = cur.pinRefs.filter((p) => !p.startsWith('op:'));
      const next = [...new Set([...nonOp, ...(wanted.get(id) ?? [])])];
      const state: 'cached' | 'staged' = promote.has(id) ? 'cached' : cur.state;
      if (next.length === 0 && state === 'staged') {
        memBlobs.delete(id);
      } else if (state !== cur.state || next.length !== cur.pinRefs.length || next.some((p, i) => p !== cur.pinRefs[i])) {
        memBlobs.set(id, { ...cur, pinRefs: next, pinned: next.length > 0 ? 1 : 0, state });
      }
    }
    const candidateIds = new Set<string>([...blobIndex.pinnedEntries.keys(), ...wanted.keys(), ...promote]);
    for (const id of candidateIds) {
      const cur = blobIndex.get(id);
      if (!cur) continue;
      const nonOp = cur.pinRefs.filter((p) => !p.startsWith('op:'));
      const next = [...new Set([...nonOp, ...(wanted.get(id) ?? [])])];
      const state: 'cached' | 'staged' = promote.has(id) ? 'cached' : cur.state;
      const pinned: 0 | 1 = next.length > 0 ? 1 : 0;
      if (next.length === 0 && state === 'staged') {
        blobIndex.remove(id);
      } else if (
        pinned !== cur.pinned ||
        state !== cur.state ||
        next.length !== cur.pinRefs.length ||
        next.some((p, i) => p !== cur.pinRefs[i])
      ) {
        blobIndex.upsert({ ...cur, pinRefs: next, pinned, state });
      }
    }
  };

  const getDraft: OfflineCache['getDraft'] = async <T = JsonValue>(key: string) => {
    if (disposed || !key || PROTO_KEYS.has(key)) return null;
    const myEpoch = epoch;
    const d = await openPartitionDb(myEpoch);
    if (disposed || myEpoch !== epoch) return null;
    if (!hasStore(d, 'drafts')) return (memDrafts.get(key) as T | undefined) ?? null;
    try {
      const raw = await reqP(d.transaction('drafts', 'readonly').objectStore('drafts').get(key));
      if (isObj(raw) && 'value' in raw) return raw['value'] as T;
      return (memDrafts.get(key) as T | undefined) ?? null;
    } catch {
      return (memDrafts.get(key) as T | undefined) ?? null;
    }
  };

  const putDraft: OfflineCache['putDraft'] = async (key, value) => {
    if (disposed || !key || PROTO_KEYS.has(key)) return;
    const myEpoch = epoch;
    const d = await openPartitionDb(myEpoch);
    if (disposed || myEpoch !== epoch) return;
    if (!hasStore(d, 'drafts')) {
      memDrafts.set(key, value);
      return;
    }
    const t = now();
    const res = await runQuotaSafeWrite(myEpoch, 'putDraft', async (wd) => {
      if (!hasStore(wd, 'drafts')) return;
      const tx = wd.transaction('drafts', 'readwrite');
      tx.objectStore('drafts').put({ key, value, updatedAt: t });
      await txP(tx);
    });
    if (disposed || myEpoch !== epoch) return;
    if (res.ok) {
      memDrafts.delete(key);
      opts.onDurableWrite?.();
    } else {
      memDrafts.set(key, value);
    }
  };

  const deleteDraft: OfflineCache['deleteDraft'] = async (key) => {
    if (!key || PROTO_KEYS.has(key)) return;
    memDrafts.delete(key);
    if (disposed) return;
    const myEpoch = epoch;
    await idb.runWrite(async (wd) => {
      if (disposed || myEpoch !== epoch || !hasStore(wd, 'drafts')) return;
      const tx = wd.transaction('drafts', 'readwrite');
      tx.objectStore('drafts').delete(key);
      await txP(tx);
    });
  };

  const listDrafts: OfflineCache['listDrafts'] = async () => {
    const out: Record<string, JsonValue> = Object.create(null) as Record<string, JsonValue>;
    if (disposed) return out;
    const myEpoch = epoch;
    const d = await openPartitionDb(myEpoch);
    if (disposed || myEpoch !== epoch) return out;
    if (!hasStore(d, 'drafts')) {
      for (const [k, v] of memDrafts) out[k] = v;
      return out;
    }
    try {
      const rows = await scanStoreRecords(d.transaction('drafts', 'readonly').objectStore('drafts'));
      for (const row of rows) {
        if (isObj(row) && isStr(row['key']) && !PROTO_KEYS.has(row['key']) && 'value' in row) {
          out[row['key']] = row['value'] as JsonValue;
        }
      }
    } catch {
      /* fall back to any in-memory overflow drafts */
    }
    for (const [k, v] of memDrafts) out[k] = v;
    return out;
  };

  const replaceDrafts: OfflineCache['replaceDrafts'] = async (entries, rOpts) => {
    if (disposed) return;
    const keep = new Set(rOpts?.preserveKeys ?? []);
    const myEpoch = epoch;
    const d = await openPartitionDb(myEpoch);
    if (disposed || myEpoch !== epoch) return;
    const applyMem = (): void => {
      for (const k of [...memDrafts.keys()]) {
        if (!keep.has(k)) memDrafts.delete(k);
      }
      for (const [k, v] of Object.entries(entries)) {
        if (!k || PROTO_KEYS.has(k) || keep.has(k)) continue;
        memDrafts.set(k, v);
      }
    };
    if (!hasStore(d, 'drafts')) {
      applyMem();
      return;
    }
    const t = now();
    const res = await runQuotaSafeWrite(myEpoch, 'replaceDrafts', async (wd) => {
      if (!hasStore(wd, 'drafts')) return;
      const tx = wd.transaction('drafts', 'readwrite');
      const st = tx.objectStore('drafts');
      const q = st.getAllKeys();
      q.onsuccess = () => {
        for (const raw of q.result) {
          if (isStr(raw) && !keep.has(raw) && !Object.hasOwn(entries, raw)) st.delete(raw);
        }
        for (const [k, v] of Object.entries(entries)) {
          if (!k || PROTO_KEYS.has(k) || keep.has(k)) continue;
          st.put({ key: k, value: v, updatedAt: t });
        }
      };
      await txP(tx);
    });
    if (disposed || myEpoch !== epoch) return;
    if (res.ok) {
      for (const k of [...memDrafts.keys()]) {
        if (!keep.has(k)) memDrafts.delete(k);
      }
      if (Object.keys(entries).length > 0) opts.onDurableWrite?.();
    } else {
      applyMem();
    }
  };

  const attachLease = (cacheKey: string, held: ActiveBlobUrlEntry, aOpts?: AcquireBlobUrlOptions): BlobUrlLease => {
    const signal = aOpts?.signal;
    const release = (): void => {
      if (handle.released) return;
      handle.released = true;
      signal?.removeEventListener('abort', release);
      if (held.revoked) return;
      held.leases.delete(handle);
      held.refs--;
      if (handle.visible) {
        handle.visible = false;
        held.visibleLeases--;
      }
      if (handle.pinned) held.pinnedLeases--;
      if (held.refs <= 0 && activeUrls.get(cacheKey) === held) {
        revokeEntry(cacheKey, held);
      }
    };
    const handle: ActiveBlobLeaseHandle = {
      visible: aOpts?.visible === true,
      pinned: aOpts?.pinned === true,
      element: aOpts?.element ?? aOpts?.target ?? null,
      signal,
      onRevoke: aOpts?.onRevoke,
      onAbort: release,
      released: false,
    };
    held.leases.add(handle);
    held.refs++;
    if (handle.visible) held.visibleLeases++;
    if (handle.pinned) held.pinnedLeases++;
    const setVisible = (visible: boolean): void => {
      if (handle.released || held.revoked) return;
      const next = Boolean(visible);
      if (next === handle.visible) return;
      handle.visible = next;
      held.visibleLeases += next ? 1 : -1;
    };
    if (signal?.aborted) release();
    else signal?.addEventListener('abort', release, { once: true });
    return {
      url: held.url,
      mime: held.mime,
      safeInline: held.safeInline,
      size: held.size,
      filename: held.filename,
      get revoked() { return held.revoked; },
      setVisible,
      release,
    };
  };

  const makeLease = (cacheKey: string, rec: CachedBlobRecord, aOpts?: AcquireBlobUrlOptions): BlobUrlLease => {
    let entry = activeUrls.get(cacheKey);
    if (!entry) {
      const parsed = parseBlobStorageKey(cacheKey);
      const mime = normalizeMime(rec.mime || rec.data.type) || 'application/octet-stream';
      const safeInline = SAFE_INLINE_IMAGE_MIMES.has(mime);
      const safeBlob = safeInline
        ? (rec.data.type === mime ? rec.data : new Blob([rec.data], { type: mime }))
        : new Blob([rec.data], { type: 'application/octet-stream' });
      entry = {
        blobId: parsed.blobId,
        ...(parsed.thumbWidth !== undefined ? { thumbWidth: parsed.thumbWidth } : {}),
        url: mkUrl(safeBlob),
        mime: safeInline ? mime : 'application/octet-stream',
        safeInline,
        size: rec.size,
        filename: rec.filename,
        protectedRecord: parsed.thumbWidth === undefined && isProtectedBlob(rec),
        refs: 0,
        visibleLeases: 0,
        pinnedLeases: 0,
        revoked: false,
        leases: new Set(),
      };
      activeUrls.set(cacheKey, entry);
    } else {
      entry.protectedRecord = entry.thumbWidth === undefined && isProtectedBlob(rec);
    }
    return attachLease(cacheKey, entry, aOpts);
  };

  const wipeRemoteStoresBounded = async (
    includePinnedPages: boolean,
    includeBlobs: boolean,
    pagesAndBlobsOnly = false,
  ): Promise<void> => {
    const task = (async () => {
      if (!pagesAndBlobsOnly) {
        await idb.clearRemoteCache(false);
      }
      await idb.runWrite(async (wd) => {
        const wantPages = hasStore(wd, 'pages') && (includePinnedPages || pagesAndBlobsOnly);
        const wantBlobs = includeBlobs && hasStore(wd, 'blobs');
        if (!wantPages && !wantBlobs) return;
        let unpinnedPages: string[] = [];
        let unpinnedBlobs: string[] = [];
        if (wantPages && !includePinnedPages) {
          const rows = await scanStoreRecords(wd.transaction('pages', 'readonly').objectStore('pages')).catch(() => []);
          for (const x of rows) {
            if (isObj(x) && isStr(x['key']) && x['pinned'] !== 1) unpinnedPages.push(x['key']);
          }
        }
        if (wantBlobs) {
          const rows = await scanStoreRecords(wd.transaction('blobs', 'readonly').objectStore('blobs')).catch(() => []);
          for (const x of rows) {
            if (isObj(x) && isStr(x['id']) && x['pinned'] !== 1 && x['state'] !== 'staged') {
              unpinnedBlobs.push(x['id']);
            }
          }
        }
        const names: string[] = [];
        if (wantPages && (includePinnedPages || unpinnedPages.length > 0)) names.push('pages');
        if (wantBlobs && unpinnedBlobs.length > 0) names.push('blobs');
        if (names.length === 0) return;
        const tx = wd.transaction(names, 'readwrite');
        if (names.includes('pages')) {
          const ps = tx.objectStore('pages');
          if (includePinnedPages) ps.clear();
          else for (const k of unpinnedPages) ps.delete(k);
        }
        if (names.includes('blobs')) {
          const bs = tx.objectStore('blobs');
          for (const id of unpinnedBlobs) bs.delete(id);
        }
        await txP(tx);
      });
    })();
    await raceTimeout(task, REMOTE_WIPE_TIMEOUT_MS);
  };

  const clearRemoteCache: OfflineCache['clearRemoteCache'] = async (cOpts) => {
    const includePinnedPages = cOpts?.includePinnedPages === true;
    const includeBlobs = cOpts?.includeBlobs !== false;
    clearRemoteMemorySync(includePinnedPages, includeBlobs);
    if (disposed) return;
    await wipeRemoteStoresBounded(includePinnedPages, includeBlobs);
  };

  const handleAuthRequired: OfflineCache['handleAuthRequired'] = async () => {
    // Synchronously wipe L1 + unpinned blobs across same-partition handles (preserving outbox,
    // drafts, and staged blobs) and broadcast to sibling tabs before clearing remote IDB stores.
    clearRemoteMemorySync(true, true);
    emitCachePurge({ dbName: partition.dbName, instanceId: partition.instanceId });
    if (disposed) return;
    await wipeRemoteStoresBounded(true, true);
  };

  const adoptUnboundSchemaPages = async (
    nextSchema: number,
    nextUid: string | null,
    adoptKeys: ReadonlySet<string>,
    pagesAndBlobsOnly: boolean,
  ): Promise<boolean> => {
    let wipedStale = false;
    for (const [k, r] of [...l1Pages.entries()]) {
      if (r.pinned === 1) continue;
      if (r.schemaVersion === nextSchema) {
        if (nextUid !== null && r.storeUid === null) {
          l1Pages.set(k, { ...r, storeUid: nextUid });
        }
        continue;
      }
      if (adoptKeys.has(k)) {
        l1Pages.set(k, {
          ...r,
          schemaVersion: nextSchema,
          storeUid: r.storeUid ?? nextUid,
        });
        bumpKeyGen(k);
      } else {
        deleteL1Page(k);
        pageIndex.remove(k);
        bumpKeyGen(k);
        wipedStale = true;
      }
    }
    for (const [k, entry] of [...pageIndex.entries.entries()]) {
      if (entry.pinned === 1) continue;
      if (entry.schemaVersion === nextSchema) {
        if (nextUid !== null && entry.storeUid === null) {
          pageIndex.entries.set(k, { ...entry, storeUid: nextUid });
        }
        continue;
      }
      if (adoptKeys.has(k)) {
        pageIndex.entries.set(k, {
          ...entry,
          schemaVersion: nextSchema,
          storeUid: entry.storeUid ?? nextUid,
        });
      } else {
        pageIndex.remove(k);
        bumpKeyGen(k);
        wipedStale = true;
      }
    }
    if (disposed) return wipedStale;
    const myEpoch = epoch;
    const task = idb.runWrite(async (wd) => {
      if (disposed || myEpoch !== epoch) return;
      if (!pagesAndBlobsOnly) {
        const clearNames = (['meta', 'records', 'boot_snapshot'] as const).filter((n) => hasStore(wd, n));
        if (clearNames.length > 0) {
          const ctx = wd.transaction([...clearNames], 'readwrite');
          for (const n of clearNames) ctx.objectStore(n).clear();
          await txP(ctx);
        }
      }
      if (disposed || myEpoch !== epoch || !hasStore(wd, 'pages')) return;
      const rows = await scanStoreRecords(wd.transaction('pages', 'readonly').objectStore('pages')).catch(() => []);
      if (disposed || myEpoch !== epoch) return;
      const restamp: CachedPageRecord[] = [];
      const dropKeys: string[] = [];
      for (const raw of rows) {
        if (!isValidPageRecord(raw) || raw.pinned === 1) continue;
        if (nextUid !== null && raw.storeUid !== null && raw.storeUid !== nextUid) {
          dropKeys.push(raw.key);
          continue;
        }
        if (raw.schemaVersion === nextSchema) {
          if (nextUid !== null && raw.storeUid === null) {
            restamp.push({ ...raw, storeUid: nextUid });
          }
          continue;
        }
        if (adoptKeys.has(raw.key)) {
          restamp.push({
            ...raw,
            schemaVersion: nextSchema,
            storeUid: raw.storeUid ?? nextUid,
          });
        } else {
          dropKeys.push(raw.key);
        }
      }
      if (restamp.length === 0 && dropKeys.length === 0) return;
      const tx = wd.transaction('pages', 'readwrite');
      const ps = tx.objectStore('pages');
      for (const r of restamp) ps.put(r);
      for (const k of dropKeys) ps.delete(k);
      await txP(tx);
      if (dropKeys.length > 0) {
        wipedStale = true;
        if (!disposed && myEpoch === epoch) {
          for (const k of dropKeys) {
            deleteL1Page(k);
            pageIndex.remove(k);
            bumpKeyGen(k);
          }
        }
      }
    });
    await raceTimeout(task, REMOTE_WIPE_TIMEOUT_MS);
    return wipedStale;
  };

  const syncStoreFence: OfflineCache['syncStoreFence'] = async (fence) => {
    let storeChanged = false;
    let schemaChanged = false;
    const prevSchema = activeSchemaVersion;
    if (fence.storeUid !== undefined && fence.storeUid !== null) {
      if (activeStoreUid !== null && activeStoreUid !== fence.storeUid) {
        storeChanged = true;
      } else if (activeStoreUid === null) {
        for (const r of l1Pages.values()) {
          if (r.storeUid !== null && r.storeUid !== fence.storeUid) { storeChanged = true; break; }
        }
        if (!storeChanged) {
          for (const r of pageIndex.entries.values()) {
            if (r.storeUid !== null && r.storeUid !== fence.storeUid) { storeChanged = true; break; }
          }
        }
      }
      activeStoreUid = fence.storeUid;
    }
    const nextSchema =
      fence.schemaVersion !== undefined &&
      Number.isSafeInteger(fence.schemaVersion) &&
      fence.schemaVersion > 0
        ? fence.schemaVersion
        : null;
    const adoptKeys =
      !storeChanged
      && fence.adoptUnboundPages === true
      && nextSchema !== null
      && (prevSchema === null || prevSchema === nextSchema)
        ? new Set(prevSchema === null ? unboundPageKeys : [])
        : null;
    if (nextSchema !== null) {
      unboundPageKeys.clear();
      if (prevSchema !== null && prevSchema !== nextSchema) {
        schemaChanged = true;
      } else if (prevSchema === null && !adoptKeys) {
        for (const r of l1Pages.values()) {
          if (r.pinned !== 1 && r.schemaVersion !== nextSchema) { schemaChanged = true; break; }
        }
        if (!schemaChanged) {
          for (const r of pageIndex.entries.values()) {
            if (r.pinned !== 1 && r.schemaVersion !== nextSchema) { schemaChanged = true; break; }
          }
        }
      }
      activeSchemaVersion = nextSchema;
    }
    if (adoptKeys && nextSchema !== null) {
      return adoptUnboundSchemaPages(
        nextSchema,
        activeStoreUid,
        adoptKeys,
        fence.pagesAndBlobsOnly === true,
      );
    }
    if (!storeChanged && !schemaChanged) return false;
    clearRemoteMemorySync(false, storeChanged);
    if (!disposed) {
      await wipeRemoteStoresBounded(false, storeChanged, fence.pagesAndBlobsOnly === true);
    }
    return true;
  };

  const leaseCachedFullBlob = async (
    blobId: string,
    startEpoch: number,
    aOpts?: AcquireBlobUrlOptions,
  ): Promise<BlobUrlLease | null> => {
    const liveFull = activeUrls.get(blobId);
    if (liveFull && !liveFull.revoked) {
      blobIndex.touch(blobId, now());
      return attachLease(blobId, liveFull, aOpts);
    }
    const full = await getBlobInternal(blobId);
    if (disposed || startEpoch !== blobEpoch || aOpts?.signal?.aborted) {
      throw new DOMException('Aborted', 'AbortError');
    }
    return full ? makeLease(blobId, full, aOpts) : null;
  };

  const acquireBlobUrl: OfflineCache['acquireBlobUrl'] = async (blobId, aOpts) => {
    if (!BLOB_ID_RE.test(blobId)) throw new Error('Invalid blob id');
    const thumbWidth = normalizeBlobThumbWidth(aOpts?.thumbWidth);
    if (aOpts?.storeId !== undefined) {
      const reqStore = aOpts.storeId.trim();
      if (!reqStore || reqStore !== partition.storeId) {
        throw new Error('OfflineCache storeId partition mismatch');
      }
    }
    if (disposed || aOpts?.signal?.aborted) throw new DOMException('Aborted', 'AbortError');
    const startEpoch = blobEpoch;
    const cacheKey = thumbWidth !== undefined ? blobThumbKey(blobId, thumbWidth) : blobId;
    const live = activeUrls.get(cacheKey);
    if (live && !live.revoked) {
      blobIndex.touch(cacheKey, now());
      return attachLease(cacheKey, live, aOpts);
    }
    const cached = await getBlobInternal(cacheKey);
    if (disposed || startEpoch !== blobEpoch || aOpts?.signal?.aborted) {
      throw new DOMException('Aborted', 'AbortError');
    }
    if (cached) return makeLease(cacheKey, cached, aOpts);
    const offlineOnly = aOpts?.cacheOnly === true || !isOnline() || !opts.client;
    let hasCachedFull = false;
    if (thumbWidth !== undefined) {
      const fullMeta = await getBlobMeta(blobId);
      if (disposed || startEpoch !== blobEpoch || aOpts?.signal?.aborted) {
        throw new DOMException('Aborted', 'AbortError');
      }
      hasCachedFull = fullMeta !== null;
      // Staged blobs are not uploaded yet; never hit the server for a thumbnail and risk a 404 prune.
      if (fullMeta?.state === 'staged' || (offlineOnly && hasCachedFull)) {
        const fallback = await leaseCachedFullBlob(blobId, startEpoch, aOpts);
        if (fallback) return fallback;
      }
    }
    if (offlineOnly) throw makeOfflineUncachedError();
    let pending = inflightBlobs.get(cacheKey);
    if (!pending) {
      const qs = new URLSearchParams();
      if (thumbWidth !== undefined) qs.set('w', String(thumbWidth));
      if (partition.storeId !== 'default') qs.set('store_id', partition.storeId);
      const qStr = qs.toString();
      const reqPath = qStr ? `/api/blobs/${blobId}?${qStr}` : `/api/blobs/${blobId}`;
      const fetchInit: RequestInit = {
        method: 'GET',
        ...(thumbWidth !== undefined ? { cache: 'no-cache' as const } : {}),
        ...(aOpts?.priority ? { priority: aOpts.priority } : {}),
      };
      pending = (async () => {
        let res: Response;
        try {
          res = await opts.client!.fetch(reqPath, fetchInit);
        } catch (err) {
          if (!isOnline() || err instanceof TypeError) throw makeOfflineUncachedError();
          throw err;
        }
        if (!res.ok) {
          if (res.status === 401) await handleAuthRequired();
          throw Object.assign(new Error(`Blob fetch failed (${res.status})`), { status: res.status });
        }
        const mime = normalizeMime(res.headers.get('content-type')) || 'application/octet-stream';
        const data = await res.blob();
        const t = now();
        const rec: CachedBlobRecord = {
          id: cacheKey,
          mime,
          filename: aOpts?.filename ?? blobId,
          size: data.size,
          data,
          state: 'cached',
          pinned: 0,
          pinRefs: [],
          createdAt: t,
          touchedAt: t,
        };
        const shouldPersist = !disposed
          && startEpoch === blobEpoch
          && maxBlobs > 0
          && data.size <= maxBlobEntryBytes
          && data.size <= maxBlobsBytes
          && (thumbWidth === undefined || SAFE_INLINE_IMAGE_MIMES.has(mime));
        if (shouldPersist) {
          // Persist asynchronously so preview paint never waits on an IDB write transaction.
          const slot: { readonly rec: CachedBlobRecord; done: Promise<boolean> } = {
            rec,
            done: Promise.resolve(false),
          };
          pendingBlobWrites.set(cacheKey, slot);
          slot.done = putBlobInternal(cacheKey, data, {
            mime,
            filename: rec.filename,
            state: 'cached',
            pinned: 0,
          })
            .catch(() => false)
            .finally(() => {
              if (pendingBlobWrites.get(cacheKey) === slot) pendingBlobWrites.delete(cacheKey);
            });
        }
        return rec;
      })().finally(() => {
        if (inflightBlobs.get(cacheKey) === pending) inflightBlobs.delete(cacheKey);
      });
      inflightBlobs.set(cacheKey, pending);
    }
    let rec: CachedBlobRecord;
    try {
      rec = await pending;
    } catch (err) {
      if (
        thumbWidth !== undefined
        && !disposed
        && startEpoch === blobEpoch
        && !aOpts?.signal?.aborted
      ) {
        const errBag = err as { readonly code?: unknown; readonly status?: unknown } | null;
        const st = typeof errBag?.status === 'number' ? errBag.status : 0;
        const isThumbFallbackStatus = st === 400 || st === 415 || st === 422
          || st === 500 || st === 501 || st === 502 || st === 503;
        const isOfflineErr = errBag?.code === 'E_OFFLINE_UNCACHED';
        if (isThumbFallbackStatus || isOfflineErr) {
          const fallback = await leaseCachedFullBlob(blobId, startEpoch, aOpts);
          if (fallback) return fallback;
          if (isThumbFallbackStatus) {
            const { thumbWidth: _omitThumb, ...fullOpts } = aOpts ?? {};
            void _omitThumb;
            return acquireBlobUrl(blobId, fullOpts);
          }
        }
      }
      throw err;
    }
    if (disposed || startEpoch !== blobEpoch || aOpts?.signal?.aborted) {
      throw new DOMException('Aborted', 'AbortError');
    }
    return makeLease(cacheKey, rec, aOpts);
  };

  const ensureRestoreObserver = (doc: BlobUrlDocumentLike | null): BlobUrlObserverLike | null => {
    const rawCtor = doc?.defaultView?.IntersectionObserver
      ?? (globalThis as { readonly IntersectionObserver?: unknown }).IntersectionObserver;
    if (typeof rawCtor !== 'function') return null;
    const ctor = rawCtor as BlobUrlObserverCtor;
    if (restoreObserver && restoreObserverCtor === ctor) return restoreObserver;
    if (restoreObserver) clearPendingBlobRestores();
    try {
      restoreObserver = new ctor((entries) => {
        for (const item of entries) {
          if (!item.isIntersecting) continue;
          const el = item.target;
          const info = pendingRestore.get(el);
          if (!info) continue;
          untrackRestore(el);
          if (
            disposed ||
            info.epoch !== epoch ||
            info.signal?.aborted ||
            el.isConnected === false ||
            readElementSrc(el) !== ''
          ) {
            continue;
          }
          void acquireBlobUrl(info.blobId, {
            ...(info.signal ? { signal: info.signal } : {}),
            ...(info.thumbWidth !== undefined ? { thumbWidth: info.thumbWidth } : {}),
            element: el,
          }).then((lease) => {
            if (
              disposed ||
              info.epoch !== epoch ||
              info.signal?.aborted ||
              el.isConnected === false ||
              readElementSrc(el) !== '' ||
              !lease.safeInline
            ) {
              lease.release();
              return;
            }
            el.src = lease.url;
            if (typeof el.setAttribute === 'function' && readElementSrc(el) !== lease.url) {
              el.setAttribute('src', lease.url);
            }
          }, () => { /* leave unloaded if offline/evicted */ });
        }
      });
      restoreObserverCtor = ctor;
      return restoreObserver;
    } catch {
      restoreObserver = null;
      restoreObserverCtor = null;
      return null;
    }
  };

  const revokeOffscreenBlobUrls: OfflineCache['revokeOffscreenBlobUrls'] = (rOpts) => {
    for (const el of [...pendingRestore.keys()]) {
      if (el.isConnected === false) untrackRestore(el);
    }
    if (disposed || activeUrls.size === 0) return 0;

    const doc = rOpts && 'document' in rOpts
      ? (rOpts.document ?? null)
      : ('document' in opts ? (opts.document ?? null) : defaultBlobDocument());
    const viewport = resolveBlobViewport(doc, rOpts?.viewport);
    const activeByUrl = new Map<string, string>();
    for (const [id, entry] of activeUrls) activeByUrl.set(entry.url, id);

    const domVisibleUrls = new Set<string>();
    const domElementsByUrl = new Map<string, BlobUrlElementLike[]>();
    if (doc) {
      try {
        for (const el of doc.querySelectorAll(BLOB_URL_DOM_SELECTOR)) {
          const urls = collectElementBlobUrls(el);
          let checkedVis = false;
          let elVisible = false;
          for (const u of urls) {
            if (!activeByUrl.has(u)) continue;
            let list = domElementsByUrl.get(u);
            if (!list) {
              list = [];
              domElementsByUrl.set(u, list);
            }
            list.push(el);
            if (!domVisibleUrls.has(u)) {
              if (!checkedVis) {
                checkedVis = true;
                elVisible = isBlobElementVisible(el, viewport);
              }
              if (elVisible) domVisibleUrls.add(u);
            }
          }
        }
      } catch {
        /* ignore restricted DOM queries */
      }
    }

    let revoked = 0;
    const myEpoch = epoch;
    for (const [cacheKey, entry] of [...activeUrls.entries()]) {
      if (isActiveBlobProtected(cacheKey, entry) || entry.pinnedLeases > 0) continue;
      if (entry.refs > 0) {
        let visible = entry.visibleLeases > 0
          || rOpts?.visibleBlobIds?.has(entry.blobId) === true
          || rOpts?.visibleUrls?.has(entry.url) === true
          || domVisibleUrls.has(entry.url);
        if (!visible) {
          for (const h of entry.leases) {
            if (h.element && isBlobElementVisible(h.element, viewport)) {
              visible = true;
              break;
            }
          }
        }
        if (!visible && rOpts?.isVisible?.(entry.blobId, entry.url) === true) visible = true;
        if (!visible && opts.isBlobUrlVisible?.(entry.blobId, entry.url) === true) visible = true;
        if (visible) continue;
      }

      const handles = [...entry.leases];
      const restoreImgs = new Set<BlobUrlElementLike>();
      if (entry.safeInline) {
        const addImg = (el: BlobUrlElementLike | null): void => {
          if (!el || el.isConnected === false || el.tagName?.toUpperCase() !== 'IMG') return;
          if (readElementSrc(el) === entry.url || el.src === entry.url) restoreImgs.add(el);
        };
        for (const el of domElementsByUrl.get(entry.url) ?? []) addImg(el);
        for (const h of handles) addImg(h.element);
      }

      if (!revokeEntry(cacheKey, entry)) continue;
      revoked++;

      if (restoreImgs.size > 0 && !disposed && myEpoch === epoch) {
        const observer = ensureRestoreObserver(doc);
        if (observer) {
          const fallbackSignal = handles.find((h) => h.signal && !h.signal.aborted)?.signal;
          for (const el of restoreImgs) {
            if (el.isConnected === false) continue;
            if (readElementSrc(el) !== entry.url && el.src !== entry.url) continue;
            const matchedSignal = handles.find((h) => h.element === el && h.signal && !h.signal.aborted)?.signal
              ?? fallbackSignal;
            if (typeof el.removeAttribute === 'function') el.removeAttribute('src');
            else el.src = '';
            untrackRestore(el);
            const onAbort = matchedSignal ? () => untrackRestore(el) : undefined;
            if (matchedSignal && onAbort) matchedSignal.addEventListener('abort', onAbort, { once: true });
            pendingRestore.set(el, {
              blobId: entry.blobId,
              ...(entry.thumbWidth !== undefined ? { thumbWidth: entry.thumbWidth } : {}),
              epoch: myEpoch,
              signal: matchedSignal,
              onAbort,
            });
            try {
              observer.observe(el);
            } catch {
              untrackRestore(el);
            }
          }
        }
      }
    }
    return revoked;
  };

  const handleMemoryWarning: OfflineCache['handleMemoryWarning'] = (rOpts) => {
    if (disposed) return 0;
    const revoked = revokeOffscreenBlobUrls(rOpts);
    if (opts.onMemoryWarning) {
      try { opts.onMemoryWarning(); } catch { /* isolate callback failure */ }
    }
    return revoked;
  };

  const clearDraftsAndStagedBlobs: OfflineCache['clearDraftsAndStagedBlobs'] = async (cOpts) => {
    const keep = cOpts?.keepBlobIds;
    memDrafts.clear();
    for (const [id, b] of [...memBlobs.entries()]) {
      if (keep?.has(id)) continue;
      if (b.pinned === 1 || b.state === 'staged') {
        if (b.state === 'staged') {
          memBlobs.delete(id);
          blobIndex.remove(id);
          lastBlobTouch.delete(id);
          revokeBlobUrl(id);
        } else {
          memBlobs.set(id, { ...b, pinned: 0, pinRefs: [] });
          blobIndex.upsert({
            id,
            size: b.size,
            pinned: 0,
            state: 'cached',
            pinRefs: [],
            createdAt: b.createdAt,
            touchedAt: b.touchedAt,
          });
        }
      }
    }
    if (disposed) return;
    const myEpoch = epoch;
    await idb.runWrite(async (wd) => {
      if (disposed || myEpoch !== epoch) return;
      const hasDrafts = hasStore(wd, 'drafts');
      const hasBlobs = hasStore(wd, 'blobs');
      if (!hasDrafts && !hasBlobs) return;
      let targetBlobIds: string[] = [];
      if (hasBlobs) {
        await ensureBlobIndex(wd, myEpoch);
        if (disposed || myEpoch !== epoch) return;
        targetBlobIds = [...blobIndex.entries.values()]
          .filter((b) => !keep?.has(b.id) && (b.pinned === 1 || b.state === 'staged'))
          .map((b) => b.id);
      }
      const names: string[] = [];
      if (hasDrafts) names.push('drafts');
      if (hasBlobs && targetBlobIds.length > 0) names.push('blobs');
      if (names.length === 0) return;
      const deletedIds: string[] = [];
      const demotedIds: string[] = [];
      const tx = wd.transaction(names, 'readwrite');
      if (names.includes('drafts')) tx.objectStore('drafts').clear();
      if (names.includes('blobs')) {
        const bs = tx.objectStore('blobs');
        for (const id of targetBlobIds) {
          const q = bs.get(id);
          q.onsuccess = () => {
            const raw = q.result;
            if (!isObj(raw) || !isStr(raw['id']) || keep?.has(raw['id'])) return;
            if (raw['state'] === 'staged') {
              bs.delete(id);
              deletedIds.push(id);
            } else if (raw['pinned'] === 1) {
              bs.put({ ...raw, pinned: 0, pinRefs: [] });
              demotedIds.push(id);
            }
          };
        }
      }
      await txP(tx);
      if (disposed || myEpoch !== epoch) return;
      for (const id of deletedIds) {
        blobIndex.remove(id);
        lastBlobTouch.delete(id);
        revokeBlobUrl(id);
      }
      for (const id of demotedIds) {
        const cur = blobIndex.get(id);
        if (cur) blobIndex.upsert({ ...cur, pinned: 0, pinRefs: [] });
      }
    });
  };

  const stats = async (): Promise<OfflineCacheStats> => {
    const myEpoch = epoch;
    const base = await idb.stats();
    const d = await openPartitionDb(myEpoch);
    if (d) {
      // Use O(1) indexed counters when warm while adding any overflow in-memory drafts.
      const pages: IdbStoreStat = pageIndexDb === d
        ? { count: pageIndex.totalCount, bytes: pageIndex.totalBytes }
        : base.pages;
      const cachedBlobs: IdbStoreStat = blobIndexDb === d
        ? { count: blobIndex.unpinnedCount, bytes: blobIndex.unpinnedBytes }
        : base.cachedBlobs;
      const stagedBlobs: IdbStoreStat = blobIndexDb === d
        ? { count: blobIndex.stagedCount, bytes: blobIndex.stagedBytes }
        : base.stagedBlobs;
      if (memDrafts.size === 0) return { ...base, pages, cachedBlobs, stagedBlobs };
      let extraBytes = 0;
      for (const dr of memDrafts.values()) extraBytes += byteLen(dr);
      return {
        ...base,
        pages,
        cachedBlobs,
        stagedBlobs,
        drafts: { count: base.drafts.count + memDrafts.size, bytes: base.drafts.bytes + extraBytes },
      };
    }
    const pages = { count: pageIndex.totalCount, bytes: pageIndex.totalBytes };
    const cachedBlobs = { count: blobIndex.unpinnedCount, bytes: blobIndex.unpinnedBytes };
    const stagedBlobs = { count: blobIndex.stagedCount, bytes: blobIndex.stagedBytes };
    const drafts = { count: 0, bytes: 0 };
    for (const dr of memDrafts.values()) { drafts.count++; drafts.bytes += byteLen(dr); }
    return { ...base, pages, cachedBlobs, stagedBlobs, drafts };
  };

  const unsubPurge = onCrossTabPurge((target) => {
    if (matchesPurgeTarget(target, partition)) {
      clearRemoteMemorySync(true, true);
      pageIndexDb = null;
      pageIndexSeed = null;
      pageIndexMemReady = false;
      blobIndexDb = null;
      blobIndexSeed = null;
      inflightBlobs.clear();
      revokeAllBlobUrls();
    }
  });
  const unsubCachePurge = subscribeCachePurge((msg) => {
    if (msg.dbName === partition.dbName) {
      clearRemoteMemorySync(true, true);
    }
  });

  let memoryWarningRef: WeakRef<MemoryWarningTarget> | null = null;

  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    if (memoryWarningRef) {
      memoryWarningTargets.delete(memoryWarningRef);
      memoryWarningRef = null;
    }
    unsubPurge();
    unsubCachePurge();
    opts.signal?.removeEventListener('abort', dispose);
    clearMemory();
  };
  if (opts.signal?.aborted) dispose();
  else opts.signal?.addEventListener('abort', dispose, { once: true });

  const cache: OfflineCache = {
    partition,
    maxBlobsBytes,
    get storageDegraded() { return localDegraded || idb.degraded; },
    peekPage,
    getPage,
    putPage,
    deletePage,
    prunePluginManifests,
    markPagesStale,
    stripDeletedNode,
    peekBlobMeta,
    hasBlob,
    getBlobMeta,
    getBlob,
    putBlob,
    stageBlob,
    addBlobPin,
    releaseBlobPin,
    reconcileOutboxBlobPins,
    getDraft,
    putDraft,
    deleteDraft,
    listDrafts,
    replaceDrafts,
    acquireBlobUrl,
    revokeOffscreenBlobUrls,
    handleMemoryWarning,
    revokeAllBlobUrls,
    clearMemory,
    clearRemoteCache,
    handleAuthRequired,
    syncStoreFence,
    clearDraftsAndStagedBlobs,
    stats,
    dispose,
  };
  if (!disposed) {
    memoryWarningRef = new WeakRef<MemoryWarningTarget>(cache);
    memoryWarningTargets.add(memoryWarningRef);
  }
  return cache;
}

function deleteIdbBounded(factory: IDBFactory, name: string): Promise<void> {
  return new Promise((resolve) => {
    const timer = setTimeout(resolve, 150);
    const done = (): void => { clearTimeout(timer); resolve(); };
    try {
      const req = factory.deleteDatabase(name);
      req.onsuccess = done;
      req.onerror = done;
      req.onblocked = () => setTimeout(done, 30);
    } catch {
      done();
    }
  });
}

function convertLegacyOutboxRecord(raw: unknown, storeId: string): OutboxEntry | null {
  if (!isObj(raw)) return null;
  const clientOpId = isStr(raw['clientOpId']) ? raw['clientOpId'].trim() : '';
  if (!CLIENT_OP_ID_RE.test(clientOpId) || !isStr(raw['body'])) return null;
  const rawTarget = raw['target'];
  if (!isObj(rawTarget)) return null;
  let target: JsonObject;
  if (rawTarget['kind'] === 'omni') {
    target = { kind: 'omni' };
  } else if (rawTarget['kind'] === 'thread' && isStr(rawTarget['threadId']) && rawTarget['threadId'].trim()) {
    const threadId = rawTarget['threadId'].trim();
    const shortId = isStr(rawTarget['shortId']) && rawTarget['shortId'] ? rawTarget['shortId'] : threadId.slice(0, 8);
    target = { kind: 'thread', threadId, shortId };
  } else {
    return null;
  }
  const mentions = Array.isArray(raw['mentions']) ? raw['mentions'].filter(isStr) : [];
  const attachments: JsonObject[] = [];
  if (Array.isArray(raw['attachments'])) {
    for (const a of raw['attachments']) {
      if (!isObj(a) || !isStr(a['blobId']) || !a['blobId'] || !isStr(a['name'])) continue;
      attachments.push({
        blobId: a['blobId'],
        name: a['name'],
        mime: isStr(a['mime']) ? a['mime'] : 'application/octet-stream',
        size: typeof a['size'] === 'number' && Number.isFinite(a['size']) ? Math.max(0, a['size']) : 0,
      });
    }
  }
  const createdAt = typeof raw['createdMs'] === 'number' && Number.isFinite(raw['createdMs'])
    ? Math.max(0, Math.trunc(raw['createdMs']))
    : Date.now();
  const isFailed = raw['status'] === 'failed';
  const wasSending = raw['status'] === 'sending';
  const errMsg = isStr(raw['error']) ? raw['error'] : undefined;
  const body = raw['body'];
  return {
    clientOpId,
    storeId,
    door: 'two-way',
    dependsOn: [],
    preconditions: [],
    ops: [],
    baseSnapshot: {},
    status: isFailed ? 'failed' : 'queued',
    attempts: wasSending || isFailed ? 1 : 0,
    createdAt,
    ...(wasSending ? { needsProbe: true, lastAttemptAt: createdAt } : {}),
    ...(isFailed ? { error: { kind: 'validation' as const, message: errMsg ?? 'rejected' } } : {}),
    mergePolicy: 'additive',
    action: {
      kind: ACTION_REPLY_SEND,
      payload: { target, body, mentions, attachments },
    },
    label: body.trim().slice(0, 60) || 'Message',
  };
}

/**
 * One-time migration of legacy unpartitioned `impromptu-workbench-v1` (`workbench.drafts` /
 * `workbench.outbox`) into the partitioned `imp-ui-v2` `drafts` and `outbox` stores, followed by
 * deleting `impromptu-workbench-v1`, `imp-ui-v1:*` DBs, and `imp-sw-v1:*` caches (specs/offline.md §3).
 */
export async function migrateLegacyWorkbenchDb(opts: {
  readonly idb: IdbStorage;
  readonly indexedDB: IDBFactory | null | undefined;
  readonly caches?: CacheStorage | null;
  readonly storeId?: string;
  readonly allowCopy: boolean;
  readonly existingOutbox: readonly OutboxEntry[];
}): Promise<readonly OutboxEntry[]> {
  const { idb, indexedDB: factory, existingOutbox } = opts;
  if (opts.caches && typeof opts.caches.keys === 'function') {
    try {
      const keys = await opts.caches.keys();
      await Promise.all(keys.filter((k) => k.startsWith('imp-sw-v1:')).map((k) => opts.caches!.delete(k).catch(() => false)));
    } catch {
      /* ignore */
    }
  }
  if (!factory) return existingOutbox;

  let legacyExists: boolean | null = null;
  if (typeof factory.databases === 'function') {
    try {
      const dbs = await factory.databases();
      const names = dbs.map((d) => d.name).filter(isStr);
      legacyExists = names.includes(LEGACY_WB_IDB_NAME);
      const oldV1 = names.filter((n) => n.startsWith('imp-ui-v1:'));
      if (oldV1.length > 0) await Promise.all(oldV1.map((n) => deleteIdbBounded(factory, n)));
    } catch {
      legacyExists = null;
    }
  }
  if (legacyExists === false) return existingOutbox;

  let createdFresh = false;
  const legacyDb = await new Promise<IDBDatabase | null>((resolve) => {
    const timer = setTimeout(() => resolve(null), 500);
    const done = (db: IDBDatabase | null): void => { clearTimeout(timer); resolve(db); };
    try {
      const req = factory.open(LEGACY_WB_IDB_NAME, 1);
      req.onupgradeneeded = () => {
        createdFresh = true;
        try { req.transaction?.abort(); } catch { /* ignore */ }
      };
      req.onsuccess = () => done(req.result);
      req.onerror = () => done(null);
      req.onblocked = () => done(null);
    } catch {
      done(null);
    }
  });
  if (!legacyDb) return existingOutbox;
  if (createdFresh) {
    try { legacyDb.close(); } catch { /* ignore */ }
    await deleteIdbBounded(factory, LEGACY_WB_IDB_NAME);
    return existingOutbox;
  }

  let rawDrafts: unknown = null;
  let rawOutbox: unknown = null;
  try {
    if (opts.allowCopy && !idb.degraded && legacyDb.objectStoreNames.contains(LEGACY_WB_IDB_STORE)) {
      const tx = legacyDb.transaction(LEGACY_WB_IDB_STORE, 'readonly');
      const st = tx.objectStore(LEGACY_WB_IDB_STORE);
      [rawDrafts, rawOutbox] = await Promise.all([
        reqP(st.get(LEGACY_WB_DRAFTS_KEY)).catch(() => null),
        reqP(st.get(LEGACY_WB_OUTBOX_KEY)).catch(() => null),
      ]);
    }
  } catch {
    /* ignore corrupt legacy DB */
  } finally {
    try { legacyDb.close(); } catch { /* ignore */ }
  }

  let nextOutbox = existingOutbox;
  let copiedOk = true;
  if (opts.allowCopy && !idb.degraded) {
    if (isObj(rawDrafts)) {
      const d = await idb.open();
      if (d && d.objectStoreNames.contains('drafts')) {
        const existingKeys = await reqP(d.transaction('drafts', 'readonly').objectStore('drafts').getAllKeys()).catch(() => []);
        if (existingKeys.length === 0) {
          const t = Date.now();
          let wrote = false;
          await idb.runWrite(async (wd) => {
            if (!wd.objectStoreNames.contains('drafts')) return;
            const tx = wd.transaction('drafts', 'readwrite');
            const st = tx.objectStore('drafts');
            for (const [k, v] of Object.entries(rawDrafts as Record<string, unknown>)) {
              if (!k || PROTO_KEYS.has(k) || !isObj(v) || !isStr(v['text'])) continue;
              st.put({ key: k, value: v, updatedAt: t });
            }
            await txP(tx);
            wrote = true;
          });
          if (!wrote) copiedOk = false;
        }
      }
    }
    if (existingOutbox.length === 0 && Array.isArray(rawOutbox)) {
      const sid = opts.storeId?.trim() || 'default';
      const seen = new Set<string>();
      const converted: OutboxEntry[] = [];
      for (const item of rawOutbox) {
        const entry = convertLegacyOutboxRecord(item, sid);
        if (entry && !seen.has(entry.clientOpId)) {
          seen.add(entry.clientOpId);
          converted.push(entry);
        }
      }
      converted.sort((a, b) => a.createdAt - b.createdAt);
      if (converted.length > 0) {
        try {
          await idb.saveOutbox(converted);
          nextOutbox = converted;
        } catch {
          copiedOk = false;
        }
      }
    }
  }
  if (copiedOk && (!opts.allowCopy || !idb.degraded)) {
    await deleteIdbBounded(factory, LEGACY_WB_IDB_NAME);
  }
  return nextOutbox;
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
  const { idb } = opts;
  let migrated = false;
  let migratedIdb = false;
  let disposed = false;
  let persistedActiveChannel = '';
  let latestCheckpoint: CheckpointInput | null = null;
  let checkpointRev = 0;
  let lastFlushedSig = '';
  let lastBootSnapAt = -1;
  let lastBootSnapScope = '';
  let bootSnapTimer: ReturnType<typeof setTimeout> | null = null;
  let inflightFlush: { readonly sig: string; readonly promise: Promise<boolean> } | null = null;
  const bootSnapThrottleMs =
    typeof opts.bootSnapshotThrottleMs === 'number' && Number.isFinite(opts.bootSnapshotThrottleMs)
      ? Math.max(0, Math.trunc(opts.bootSnapshotThrottleMs))
      : BOOT_SNAPSHOT_THROTTLE_MS;

  const clearBootSnapTimer = (): void => {
    if (bootSnapTimer === null) return;
    clearTimeout(bootSnapTimer);
    bootSnapTimer = null;
  };

  const sameRefArray = <T>(a: readonly T[], b: readonly T[]): boolean => {
    if (a === b) return true;
    if (a.length !== b.length) return false;
    for (let i = 0; i < a.length; i += 1) {
      if (a[i] !== b[i]) return false;
    }
    return true;
  };

  const sameCheckpointContent = (a: CheckpointInput | null, b: CheckpointInput): boolean =>
    a !== null &&
    a.meta.lastSeq === b.meta.lastSeq &&
    a.meta.lastTxSeq === b.meta.lastTxSeq &&
    a.meta.schemaVersion === b.meta.schemaVersion &&
    (a.meta.storeUid ?? null) === (b.meta.storeUid ?? null) &&
    sameRefArray(a.nodes, b.nodes) &&
    sameRefArray(a.rows, b.rows) &&
    sameRefArray(a.edges, b.edges);

  const normalizeCheckpoint = (cp: CheckpointInput): CheckpointInput => {
    const lastTxSeq = opts.normalizeLastTxSeq
      ? opts.normalizeLastTxSeq(cp.meta.lastSeq, cp.meta.lastTxSeq)
      : cp.meta.lastSeq;
    return lastTxSeq === cp.meta.lastTxSeq
      ? cp
      : { ...cp, meta: { ...cp.meta, lastTxSeq } };
  };

  const resolveRankContext = (): {
    readonly viewId: string;
    readonly rankOpts: RankBootSnapshotOptions;
    readonly contextSig: string;
  } => {
    const viewId = (opts.getActiveViewId() || 'settings').trim() || 'settings';
    const hint = opts.getOfflineHint?.(viewId);
    const rawCh = opts.getActiveChannel
      ? opts.getActiveChannel()
      : (readLocationParam('channel') || persistedActiveChannel);
    const activeChannel = isStr(rawCh) ? normalizeBootChannel(rawCh) : '';
    const hasExplicitChannel = isStr(rawCh) && rawCh.trim().length > 0;
    const rawTh = opts.getActiveThreadId ? opts.getActiveThreadId() : readLocationParam('thread');
    const activeThreadId = isStr(rawTh) ? rawTh.trim().replace(/^node:/, '') : '';
    const rankOpts: RankBootSnapshotOptions = {
      ...(hint ?? {}),
      ...(hasExplicitChannel ? { activeChannel } : {}),
      ...(activeThreadId ? { activeThreadId } : {}),
    };
    const contextSig = `${viewId}\0${hasExplicitChannel ? activeChannel : ''}\0${activeThreadId}`;
    return { viewId, rankOpts, contextSig };
  };

  const computeBootSnapScope = (cp: CheckpointInput, contextSig: string): string =>
    `${contextSig}\0${cp.meta.storeUid ?? ''}\0${cp.meta.schemaVersion}`;

  const computeFlushSig = (cp: CheckpointInput, rev: number, contextSig: string): string =>
    `${computeBootSnapScope(cp, contextSig)}\0${cp.meta.lastSeq}\0${cp.meta.lastTxSeq}\0${cp.nodes.length}:${cp.rows.length}:${cp.edges.length}\0${rev}`;

  const writeRankedBootSnapshot = (
    cp: CheckpointInput,
    rev: number,
  ): Promise<boolean> => {
    if (disposed) return Promise.resolve(false);
    const { viewId, rankOpts, contextSig } = resolveRankContext();
    const sig = computeFlushSig(cp, rev, contextSig);
    if (sig === lastFlushedSig) return Promise.resolve(false);
    if (inflightFlush && inflightFlush.sig === sig) return inflightFlush.promise;
    const scope = computeBootSnapScope(cp, contextSig);
    const startedAt = Date.now();
    lastBootSnapAt = startedAt;
    lastBootSnapScope = scope;
    const snap = rankBootSnapshot(viewId, cp, rankOpts);
    let task: Promise<boolean>;
    task = idb
      .saveBootSnapshot(snap)
      .then(() => {
        if (!disposed) lastFlushedSig = sig;
        return true;
      })
      .catch(() => {
        if (lastBootSnapAt === startedAt) lastBootSnapAt = -1;
        return false;
      })
      .finally(() => {
        if (inflightFlush?.promise === task) inflightFlush = null;
      });
    inflightFlush = { sig, promise: task };
    return task;
  };

  const scheduleRankedBootSnapshot = (
    cp: CheckpointInput,
    rev: number,
  ): Promise<boolean> => {
    if (disposed || rev < checkpointRev) return Promise.resolve(false);
    const { contextSig } = resolveRankContext();
    const sig = computeFlushSig(cp, rev, contextSig);
    if (sig === lastFlushedSig) return Promise.resolve(false);
    if (inflightFlush && inflightFlush.sig === sig) return inflightFlush.promise;
    const scope = computeBootSnapScope(cp, contextSig);
    const elapsed = lastBootSnapAt < 0 ? bootSnapThrottleMs : Date.now() - lastBootSnapAt;
    if (bootSnapThrottleMs <= 0 || scope !== lastBootSnapScope || elapsed >= bootSnapThrottleMs) {
      clearBootSnapTimer();
      return writeRankedBootSnapshot(cp, rev);
    }
    if (bootSnapTimer === null) {
      const delay = Math.max(1, bootSnapThrottleMs - elapsed);
      const timer = setTimeout(() => {
        bootSnapTimer = null;
        if (!disposed && latestCheckpoint) {
          void writeRankedBootSnapshot(latestCheckpoint, checkpointRev);
        }
      }, delay);
      (timer as unknown as { unref?: () => void }).unref?.();
      bootSnapTimer = timer;
    }
    return Promise.resolve(false);
  };

  const flushBootSnapshot = (): Promise<boolean> => {
    if (disposed) return Promise.resolve(false);
    clearBootSnapTimer();
    const pulled = opts.getCheckpoint?.() ?? null;
    if (pulled) {
      const normalized = normalizeCheckpoint(pulled);
      if (normalized !== latestCheckpoint && pulled !== latestCheckpoint) {
        if (!sameCheckpointContent(latestCheckpoint, normalized)) {
          latestCheckpoint = normalized;
          checkpointRev++;
        }
      }
    }
    if (!latestCheckpoint) return Promise.resolve(false);
    return writeRankedBootSnapshot(latestCheckpoint, checkpointRev);
  };

  const phTarget = opts.pagehideTarget !== undefined ? opts.pagehideTarget : defaultPagehideTarget();
  const visTarget = opts.visibilityTarget !== undefined ? opts.visibilityTarget : defaultVisibilityTarget();
  const onPageHide = (): void => { void flushBootSnapshot(); };
  const onVisibilityChange = (): void => {
    if (visTarget?.visibilityState === 'hidden') void flushBootSnapshot();
  };
  let listenersAttached = false;
  const detachListeners = (): void => {
    if (!listenersAttached) return;
    listenersAttached = false;
    try { phTarget?.removeEventListener('pagehide', onPageHide); } catch { /* ignore */ }
    try { visTarget?.removeEventListener('visibilitychange', onVisibilityChange); } catch { /* ignore */ }
    opts.signal?.removeEventListener('abort', dispose);
  };
  const legacySweepDelayMs =
    typeof opts.legacySweepDelayMs === 'number' && Number.isFinite(opts.legacySweepDelayMs)
      ? Math.max(0, Math.trunc(opts.legacySweepDelayMs))
      : LEGACY_IDB_SWEEP_DELAY_MS;
  const idleTarget: IdleCallbackTarget | null = opts.idleTarget !== undefined
    ? opts.idleTarget
    : (globalThis as unknown as IdleCallbackTarget);
  let legacySweepTimer: ReturnType<typeof setTimeout> | null = null;
  let legacySweepIdleId: number | null = null;
  let legacySweepPromise: Promise<readonly OutboxEntry[]> | null = null;
  const clearLegacySweepSchedule = (): void => {
    if (legacySweepTimer !== null) {
      clearTimeout(legacySweepTimer);
      legacySweepTimer = null;
    }
    if (legacySweepIdleId !== null) {
      const id = legacySweepIdleId;
      legacySweepIdleId = null;
      try { idleTarget?.cancelIdleCallback?.(id); } catch { /* ignore */ }
    }
  };
  const runLegacySweep = (existing?: readonly OutboxEntry[]): Promise<readonly OutboxEntry[]> => {
    clearLegacySweepSchedule();
    if (legacySweepPromise) return legacySweepPromise;
    if (disposed || migratedIdb || (!opts.indexedDB && !opts.caches)) {
      return Promise.resolve(existing ?? []);
    }
    migratedIdb = true;
    const p = (async (): Promise<readonly OutboxEntry[]> => {
      let base: readonly OutboxEntry[];
      if (existing !== undefined) {
        base = existing;
      } else {
        try {
          base = await idb.loadOutbox();
        } catch {
          migratedIdb = false;
          return [];
        }
      }
      if (disposed) return base;
      return migrateLegacyWorkbenchDb({
        idb,
        indexedDB: opts.indexedDB,
        ...(opts.caches !== undefined ? { caches: opts.caches } : {}),
        ...(opts.storeId ? { storeId: opts.storeId } : {}),
        allowCopy: opts.allowLegacyMigration ?? !opts.authRequired,
        existingOutbox: base,
      });
    })().finally(() => {
      if (legacySweepPromise === p) legacySweepPromise = null;
    });
    legacySweepPromise = p;
    return p;
  };
  const scheduleLegacySweep = (): void => {
    if (
      disposed
      || migratedIdb
      || legacySweepTimer !== null
      || legacySweepIdleId !== null
      || (!opts.indexedDB && !opts.caches)
    ) {
      return;
    }
    const fire = (): void => {
      legacySweepIdleId = null;
      legacySweepTimer = null;
      if (disposed || migratedIdb) return;
      void runLegacySweep().catch(() => undefined);
    };
    const timer = setTimeout(() => {
      legacySweepTimer = null;
      if (disposed || migratedIdb) return;
      if (idleTarget && typeof idleTarget.requestIdleCallback === 'function') {
        try {
          legacySweepIdleId = idleTarget.requestIdleCallback(fire, {
            timeout: LEGACY_IDB_SWEEP_IDLE_TIMEOUT_MS,
          });
          return;
        } catch {
          /* fall through to immediate post-delay execution */
        }
      }
      fire();
    }, legacySweepDelayMs);
    (timer as unknown as { unref?: () => void })?.unref?.();
    legacySweepTimer = timer;
  };

  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    clearBootSnapTimer();
    clearLegacySweepSchedule();
    detachListeners();
    latestCheckpoint = null;
    lastBootSnapAt = -1;
    lastBootSnapScope = '';
    inflightFlush = null;
  };
  if (opts.signal?.aborted) {
    disposed = true;
  } else {
    if (phTarget || visTarget || opts.signal) {
      listenersAttached = true;
      try { phTarget?.addEventListener('pagehide', onPageHide); } catch { /* ignore */ }
      try { visTarget?.addEventListener('visibilitychange', onVisibilityChange); } catch { /* ignore */ }
      opts.signal?.addEventListener('abort', dispose, { once: true });
    }
  }

  const captureLocalChannel = (key: string, value: JsonValue | undefined): void => {
    if (!(ACTIVE_CHANNEL_LOCAL_KEYS as readonly string[]).includes(key)) return;
    persistedActiveChannel = isStr(value) ? value.trim() : '';
  };

  const migrateLegacyLocal = async (dump: PersistedCacheDump): Promise<PersistedCacheDump> => {
    if (migrated || !opts.localStorage) return dump;
    migrated = true;
    if (Object.keys(dump.localPersisted).length > 0) return dump;
    let raw: string | null = null;
    try { raw = opts.localStorage.getItem(LEGACY_WB_LOCAL_KEY); } catch { return dump; }
    if (!raw) return dump;
    let parsed: unknown;
    try { parsed = JSON.parse(raw); } catch { return dump; }
    if (!isObj(parsed)) return dump;
    const next: Record<string, JsonValue> = { ...dump.localPersisted };
    for (const [k, v] of Object.entries(parsed)) {
      if (PROTO_KEYS.has(k) || v === undefined) continue;
      next[k] = v as JsonValue;
      await idb.saveLocal(k, v as JsonValue);
    }
    const legacySeq = parsed['swarm.feed.lastReadSeq'];
    if (typeof legacySeq === 'number' && Number.isFinite(legacySeq) && legacySeq > 0 && !isObj(next[READ_MARKERS_LOCAL_KEY])) {
      const markers: Record<string, JsonValue> = { main: Math.trunc(legacySeq) };
      next[READ_MARKERS_LOCAL_KEY] = markers;
      await idb.saveLocal(READ_MARKERS_LOCAL_KEY, markers);
    }
    try { opts.localStorage.removeItem(LEGACY_WB_LOCAL_KEY); } catch { /* ignore */ }
    return { ...dump, localPersisted: next };
  };

  const canonicalizeOutbox = (entries: readonly OutboxEntry[]): readonly OutboxEntry[] => {
    let anyChanged = false;
    const next = entries.map((entry): OutboxEntry => {
      if (entry.status === 'acked' || !entry.ops.length) return entry;
      let opChanged = false;
      const ops = entry.ops.map((op) => {
        if (!('PutEdge' in op)) return op;
        const rawKind = (op.PutEdge as { readonly kind?: unknown }).kind;
        if (typeof rawKind !== 'string' || rawKind.trim().toLowerCase() !== 'reply_to') return op;
        opChanged = true;
        return putEdge(op.PutEdge.src, op.PutEdge.dst, 'replies_to');
      });
      if (!opChanged) return entry;
      anyChanged = true;
      const probe = entry.status === 'queued' && entry.attempts > 0 && !entry.needsProbe;
      return probe ? { ...entry, ops, needsProbe: true } : { ...entry, ops };
    });
    return anyChanged ? next : entries;
  };

  return {
    get degraded() { return idb.degraded || opts.offlineCache?.storageDegraded === true; },
    async load(viewId?: string): Promise<PersistedCacheDump> {
      const dump = await migrateLegacyLocal(await idb.load(viewId));
      for (const k of ACTIVE_CHANNEL_LOCAL_KEYS) {
        const v = dump.localPersisted[k];
        if (isStr(v) && v.trim()) { persistedActiveChannel = v.trim(); break; }
      }
      if (dump.meta && opts.offlineCache?.syncStoreFence) {
        await opts.offlineCache.syncStoreFence({
          storeUid: dump.meta.storeUid ?? null,
          schemaVersion: dump.meta.schemaVersion,
          pagesAndBlobsOnly: true,
        });
      }
      let outbox = dump.outbox;
      if (!migratedIdb && (opts.indexedDB || opts.caches)) {
        if (legacySweepDelayMs === 0) {
          outbox = await runLegacySweep(dump.outbox);
        } else {
          scheduleLegacySweep();
        }
      }
      outbox = canonicalizeOutbox(outbox);
      return outbox === dump.outbox ? dump : { ...dump, outbox };
    },
    loadOutbox: async () => canonicalizeOutbox(await idb.loadOutbox()),
    getBlob: async (id) => (await idb.getBlob(id)) ?? (await opts.offlineCache?.getBlob(id)) ?? null,
    async saveCheckpoint(cp): Promise<void> {
      const normalized = normalizeCheckpoint(cp);
      if (!sameCheckpointContent(latestCheckpoint, normalized)) {
        checkpointRev++;
      }
      latestCheckpoint = normalized;
      const rev = checkpointRev;
      if (opts.offlineCache?.syncStoreFence) {
        await opts.offlineCache.syncStoreFence({
          storeUid: normalized.meta.storeUid ?? null,
          schemaVersion: normalized.meta.schemaVersion,
          pagesAndBlobsOnly: true,
        });
      }
      await idb.saveCheckpoint(normalized);
      await scheduleRankedBootSnapshot(normalized, rev);
    },
    async saveOutbox(entries, saveOpts): Promise<void> {
      await idb.saveOutbox(entries, saveOpts);
      opts.offlineCache?.reconcileOutboxBlobPins(entries, saveOpts);
      if (entries.length > 0 && !idb.degraded) opts.onDurableWrite?.();
    },
    saveLocal(key, value) {
      captureLocalChannel(key, value);
      return idb.saveLocal(key, value);
    },
    async clearRemoteCache(includeBlobs?: boolean): Promise<void> {
      clearBootSnapTimer();
      latestCheckpoint = null;
      lastFlushedSig = '';
      lastBootSnapAt = -1;
      lastBootSnapScope = '';
      if (opts.offlineCache?.clearRemoteCache) {
        await opts.offlineCache.clearRemoteCache({ includeBlobs: includeBlobs !== false });
        return;
      }
      await idb.clearRemoteCache(includeBlobs);
    },
    purge() {
      dispose();
      opts.offlineCache?.clearMemory?.();
      return idb.purge();
    },
    close() {
      dispose();
      idb.close();
    },
    flushBootSnapshot,
    flushLegacySweep: async () => canonicalizeOutbox(await runLegacySweep()),
    dispose,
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
