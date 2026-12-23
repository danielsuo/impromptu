// Workbench-owned offline cache orchestration over @imp/core/idb.js (specs/offline.md §3, §4.2, §6.3).
// Lives in plugins/workbench/ui/ so @imp/core stays strictly within its gzip budgets.

import type { ImpClient } from '@imp/core/client';
import type {
  BootSnapshot,
  CachedBlobRecord,
  CachedPageRecord,
  CheckpointInput,
  EdgeRecord,
  IdbStorage,
  IdbStorageStats,
  JsonObject,
  JsonValue,
  NodeRecord,
  OutboxEntry,
  PersistedCacheDump,
  SaveOutboxOptions,
  TableRowRecord,
} from '@imp/core/idb';
import { MAX_BOOT_SNAPSHOT_BYTES, purgeInstance, putEdge } from '@imp/core/idb';
import type { StateStorage } from '@imp/core/state';
import { purgeServiceWorkerCaches } from '@imp/core/sw';

export const INSTANCE_ID_RE = /^[A-Za-z0-9._-]{1,64}$/;
export const BLOB_ID_RE = /^[0-9a-f]{64}$/;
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
export const MAX_SNAP_PAGES = 16;

export const MAX_CACHED_BLOBS = 256;
export const MAX_CACHED_BLOBS_BYTES = 64 * 1024 * 1024;
export const MAX_BLOB_ENTRY_BYTES = 8 * 1024 * 1024;
export const MAX_STAGED_BLOBS = 64;
export const MAX_STAGED_BLOBS_BYTES = 32 * 1024 * 1024;
export const BLOB_TOUCH_THROTTLE_MS = 60_000;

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
const byteLen = (v: unknown): number => {
  try {
    return ENC.encode(JSON.stringify(v)).byteLength;
  } catch {
    return Number.MAX_SAFE_INTEGER;
  }
};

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
    for (const prop of ['value', 'effectiveValue', 'effective_value', 'rawValue', 'defaultValue', 'default_value']) {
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

const nodeTier = (viewId: string, n: NodeRecord): number => {
  const t = n.tags;
  const isCh = t.includes('channel');
  const isActor = t.includes('actor') || t.includes('agent');
  const isMsg = t.includes('message');
  const isGoal = t.includes('goal') || t.includes('task');
  if (viewId === 'quota') return isCh || isActor ? 1 : 2;
  if (viewId === 'agents') return isActor ? 0 : isGoal ? 1 : isCh ? 2 : 3;
  if (viewId === 'goals' || viewId === 'tasks') return isGoal ? 0 : isActor || isCh ? 1 : 2;
  // Default ('chat', 'settings', etc.): channels + actors first, then newest messages, then goals/tasks.
  return isCh ? 0 : isActor ? 1 : isMsg ? 2 : isGoal ? 3 : 4;
};

const rowTier = (viewId: string, r: TableRowRecord): number => {
  const tb = r.table;
  const isQuota =
    tb === 'models' || tb === 'quota_profiles' || tb === 'quota_snapshots' || tb === 'usage_events';
  const isRx = tb === 'message_reactions';
  if (viewId === 'quota') return isQuota ? 0 : 2;
  if (viewId === 'chat') return isRx ? 0 : isQuota ? 1 : 2;
  return isQuota ? 1 : 2;
};

/**
 * Ranks and pre-budgets a coherent active-view BootSnapshot so `encodeBootSnapshot`'s
 * 512 KiB cutoff preserves required rows and incident edges alongside top nodes.
 */
export function rankBootSnapshot(viewId: string, cp: CheckpointInput): BootSnapshot {
  const v = viewId.trim() || 'chat';
  const sortedNodes = [...cp.nodes]
    .filter((n) => !n.deleted)
    .sort((a, b) => nodeTier(v, a) - nodeTier(v, b) || b.updated_at - a.updated_at);
  const sortedRows = [...cp.rows].sort((a, b) => rowTier(v, a) - rowTier(v, b));

  // Reserve headroom for rows + incident edges so large node sets cannot starve them.
  const budget = MAX_BOOT_SNAPSHOT_BYTES - 4_096;
  const rowReserve = v === 'quota' ? Math.floor(budget * 0.75) : Math.floor(budget * 0.25);
  const edgeReserve = v === 'quota' ? Math.floor(budget * 0.05) : Math.floor(budget * 0.15);
  const nodeCap = budget - rowReserve - edgeReserve;

  const pickRows = (cap: number): { items: TableRowRecord[]; used: number } => {
    const items: TableRowRecord[] = [];
    let used = 0;
    for (const r of sortedRows) {
      const sz = byteLen(r) + 1;
      if (used + sz > cap) continue;
      items.push(r);
      used += sz;
    }
    return { items, used };
  };

  const rowsPicked = pickRows(rowReserve);
  const effectiveNodeCap = nodeCap + Math.max(0, rowReserve - rowsPicked.used);
  const nodes: NodeRecord[] = [];
  const keptIds = new Set<string>();
  let nodeUsed = 0;
  for (const n of sortedNodes) {
    const sz = byteLen(n) + 1;
    if (nodeUsed + sz > effectiveNodeCap) continue;
    nodes.push(n);
    keptIds.add(n.id);
    nodeUsed += sz;
  }

  const effectiveEdgeCap = edgeReserve + Math.max(0, effectiveNodeCap - nodeUsed);
  const sortedEdges = [...cp.edges].sort((a, b) => {
    const ai = keptIds.has(a.src) || keptIds.has(a.dst.replace(/^node:/, '')) ? 0 : 1;
    const bi = keptIds.has(b.src) || keptIds.has(b.dst.replace(/^node:/, '')) ? 0 : 1;
    return ai - bi || b.created_at - a.created_at;
  });
  const edges: EdgeRecord[] = [];
  let edgeUsed = 0;
  for (const e of sortedEdges) {
    const sz = byteLen(e) + 1;
    if (edgeUsed + sz > effectiveEdgeCap) continue;
    edges.push(e);
    edgeUsed += sz;
  }

  const truncated =
    nodes.length < sortedNodes.length ||
    rowsPicked.items.length < sortedRows.length ||
    edges.length < sortedEdges.length;
  return { viewId: v, meta: cp.meta, nodes, rows: rowsPicked.items, edges, truncated };
}

export type OfflineCacheStats = IdbStorageStats;

export interface BlobUrlLease {
  readonly url: string;
  readonly mime: string;
  readonly safeInline: boolean;
  readonly size: number;
  readonly filename: string;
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

export interface OfflineCache {
  getPage<T = JsonValue>(key: string): Promise<(CachedPageRecord & { readonly payload: T }) | null>;
  putPage(input: PutPageInput): Promise<boolean>;
  deletePage(key: string): Promise<void>;
  prunePluginManifests(keepVersions: readonly string[]): Promise<number>;
  markPagesStale(): Promise<number>;
  stripDeletedNode(nodeId: string): Promise<number>;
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
    opts?: { readonly signal?: AbortSignal; readonly filename?: string },
  ): Promise<BlobUrlLease>;
  revokeAllBlobUrls(): void;
  clearMemory(): void;
  clearRemoteCache(opts?: { readonly includePinnedPages?: boolean }): Promise<void>;
  clearDraftsAndStagedBlobs(opts?: { readonly keepBlobIds?: ReadonlySet<string> }): Promise<void>;
  stats(): Promise<OfflineCacheStats>;
}

export interface OfflineCacheOptions {
  readonly idb: IdbStorage;
  readonly client?: Pick<ImpClient, 'fetch'>;
  readonly isOnline?: () => boolean;
  readonly onDurableWrite?: () => void;
  readonly now?: () => number;
  readonly maxPages?: number;
  readonly maxPagesBytes?: number;
  readonly maxPageEntryBytes?: number;
  readonly maxPagesPerScope?: number;
  readonly maxSnapPages?: number;
  readonly maxBlobs?: number;
  readonly maxBlobsBytes?: number;
  readonly maxBlobEntryBytes?: number;
  readonly maxStagedBlobs?: number;
  readonly maxStagedBlobsBytes?: number;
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

function selectEvictedPages(
  records: readonly CachedPageRecord[],
  limits: {
    maxPages: number;
    maxBytes: number;
    maxPerScope: number;
    maxSnaps: number;
    preserveKeys?: ReadonlySet<string>;
  },
): string[] {
  const drop = new Set<string>();
  const byOldest = (a: CachedPageRecord, b: CachedPageRecord): number =>
    a.touchedAt - b.touchedAt || a.fetchedAt - b.fetchedAt;

  // 1. Per-scope cap (16 pages) so one long channel cannot evict all other channels/threads.
  const scopes = new Map<string, CachedPageRecord[]>();
  for (const r of records) {
    if (r.pinned === 1) continue;
    const arr = scopes.get(r.scopeKey);
    if (arr) arr.push(r);
    else scopes.set(r.scopeKey, [r]);
  }
  for (const arr of scopes.values()) {
    if (arr.length <= limits.maxPerScope) continue;
    arr.sort(byOldest);
    for (const r of arr.slice(0, arr.length - limits.maxPerScope)) drop.add(r.key);
  }

  // 2. Snap cap: retain at most 2 versioned `snap:mvp_plugins:<uiVersion>` manifests
  //    (live + warmed/staged, specs/offline.md §4.2) and at most `maxSnaps` (16) total snaps.
  const preserve = limits.preserveKeys;
  const verManifests = records
    .filter((r) => r.key.startsWith('snap:mvp_plugins:'))
    .sort((a, b) => +(preserve?.has(a.key) ?? false) - +(preserve?.has(b.key) ?? false) || byOldest(a, b));
  if (verManifests.length > 2) {
    let over = verManifests.length - 2;
    for (const r of verManifests) {
      if (over <= 0) break;
      if (preserve?.has(r.key)) continue;
      drop.add(r.key);
      over--;
    }
  }
  const snaps = records.filter((r) => r.kind === 'snap' && r.pinned !== 1 && !drop.has(r.key)).sort(byOldest);
  const pinnedSnaps = records.filter((r) => r.kind === 'snap' && r.pinned === 1 && !drop.has(r.key)).length;
  const snapOver = snaps.length + pinnedSnaps - limits.maxSnaps;
  if (snapOver > 0) for (const r of snaps.slice(0, snapOver)) drop.add(r.key);

  // 3. Global entry and byte caps (non-snap evicted before snap; pinned never evicted).
  let count = 0;
  let bytes = 0;
  for (const r of records) {
    if (drop.has(r.key)) continue;
    count++;
    bytes += r.bytes;
  }
  if (count > limits.maxPages || bytes > limits.maxBytes) {
    const cands = records
      .filter((r) => r.pinned !== 1 && !drop.has(r.key))
      .sort((a, b) => +(a.kind === 'snap') - +(b.kind === 'snap') || byOldest(a, b));
    for (const r of cands) {
      if (count <= limits.maxPages && bytes <= limits.maxBytes) break;
      drop.add(r.key);
      count--;
      bytes -= r.bytes;
    }
  }
  return [...drop];
}

function selectEvictedBlobs(
  records: readonly CachedBlobRecord[],
  maxBlobs: number,
  maxBytes: number,
): string[] {
  const unpinned = records
    .filter((r) => r.pinned === 0)
    .sort((a, b) => a.touchedAt - b.touchedAt || a.createdAt - b.createdAt);
  let count = unpinned.length;
  let bytes = unpinned.reduce((acc, r) => acc + r.size, 0);
  const drop: string[] = [];
  for (const r of unpinned) {
    if (count <= maxBlobs && bytes <= maxBytes) break;
    drop.push(r.id);
    count--;
    bytes -= r.size;
  }
  return drop;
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
  const now = opts.now ?? Date.now;
  const isOnline = opts.isOnline ?? (() => globalThis.navigator?.onLine !== false);
  const maxPages = opts.maxPages ?? MAX_CACHED_PAGES;
  const maxPagesBytes = opts.maxPagesBytes ?? MAX_CACHED_PAGES_BYTES;
  const maxPageEntryBytes = opts.maxPageEntryBytes ?? MAX_PAGE_ENTRY_BYTES;
  const maxPagesPerScope = opts.maxPagesPerScope ?? MAX_PAGES_PER_SCOPE;
  const maxSnapPages = opts.maxSnapPages ?? MAX_SNAP_PAGES;
  const maxBlobs = opts.maxBlobs ?? MAX_CACHED_BLOBS;
  const maxBlobsBytes = opts.maxBlobsBytes ?? MAX_CACHED_BLOBS_BYTES;
  const maxBlobEntryBytes = opts.maxBlobEntryBytes ?? MAX_BLOB_ENTRY_BYTES;
  const maxStagedBlobs = opts.maxStagedBlobs ?? MAX_STAGED_BLOBS;
  const maxStagedBlobsBytes = opts.maxStagedBlobsBytes ?? MAX_STAGED_BLOBS_BYTES;
  const mkUrl = opts.createObjectUrl ?? ((b: Blob) => URL.createObjectURL(b));
  const rmUrl = opts.revokeObjectUrl ?? ((u: string) => URL.revokeObjectURL(u));

  const memPages = new Map<string, CachedPageRecord>();
  const memBlobs = new Map<string, CachedBlobRecord>();
  const memDrafts = new Map<string, JsonValue>();
  const activeUrls = new Map<string, { url: string; mime: string; safeInline: boolean; size: number; filename: string; refs: number }>();
  const inflightBlobs = new Map<string, Promise<CachedBlobRecord>>();
  const lastBlobTouch = new Map<string, number>();

  const hasStore = (d: IDBDatabase | null, name: string): d is IDBDatabase =>
    !!d && d.objectStoreNames.contains(name);

  const getPage: OfflineCache['getPage'] = async <T = JsonValue>(key: string) => {
    const t = now();
    const d = await idb.open();
    if (!hasStore(d, 'pages')) {
      const hit = memPages.get(key);
      if (!hit) return null;
      const updated = { ...hit, touchedAt: t };
      memPages.set(key, updated);
      return updated as CachedPageRecord & { readonly payload: T };
    }
    try {
      const raw = await reqP(d.transaction('pages', 'readonly').objectStore('pages').get(key));
      if (!isObj(raw) || !isStr(raw['key'])) return null;
      const rec = raw as unknown as CachedPageRecord;
      if (t - rec.touchedAt >= 1_000) {
        const touched: CachedPageRecord = { ...rec, touchedAt: t };
        void idb.runWrite((wd) => {
          if (!hasStore(wd, 'pages')) return Promise.resolve();
          const tx = wd.transaction('pages', 'readwrite');
          const st = tx.objectStore('pages');
          const q = st.get(key);
          q.onsuccess = () => {
            if (isObj(q.result)) st.put({ ...q.result, touchedAt: t });
          };
          return txP(tx);
        });
        return touched as CachedPageRecord & { readonly payload: T };
      }
      return rec as CachedPageRecord & { readonly payload: T };
    } catch {
      return null;
    }
  };

  const putPage: OfflineCache['putPage'] = async (input) => {
    const bytes = byteLen(input.payload);
    if (bytes > maxPageEntryBytes) return false;
    const t = now();
    const rec: CachedPageRecord = {
      key: input.key,
      scopeKey: input.scopeKey,
      kind: input.kind,
      storeUid: input.storeUid ?? null,
      schemaVersion: input.schemaVersion ?? 1,
      asOfSeq: input.asOfSeq ?? 0,
      fetchedAt: t,
      touchedAt: t,
      bytes,
      ...(input.pinned === 1 ? { pinned: 1 as const } : {}),
      ...(input.stale ? { stale: true } : {}),
      payload: input.payload,
    };
    const limits = {
      maxPages,
      maxBytes: maxPagesBytes,
      maxPerScope: maxPagesPerScope,
      maxSnaps: maxSnapPages,
      ...(input.preserveKeys?.length ? { preserveKeys: new Set(input.preserveKeys) } : {}),
    };
    const d = await idb.open();
    if (!hasStore(d, 'pages')) {
      memPages.set(rec.key, rec);
      for (const k of selectEvictedPages([...memPages.values()], limits)) memPages.delete(k);
      return true;
    }
    await idb.runWrite((wd) => {
      if (!hasStore(wd, 'pages')) return Promise.resolve();
      const tx = wd.transaction('pages', 'readwrite');
      const st = tx.objectStore('pages');
      st.put(rec);
      const q = st.getAll();
      q.onsuccess = () => {
        const all = q.result.filter((x): x is CachedPageRecord => isObj(x) && isStr(x['key']));
        for (const k of selectEvictedPages(all, limits)) st.delete(k);
      };
      return txP(tx);
    });
    return true;
  };

  const deletePage = async (key: string): Promise<void> => {
    memPages.delete(key);
    await idb.runWrite((wd) => {
      if (!hasStore(wd, 'pages')) return Promise.resolve();
      const tx = wd.transaction('pages', 'readwrite');
      tx.objectStore('pages').delete(key);
      return txP(tx);
    });
  };

  const prunePluginManifests = async (keepVersions: readonly string[]): Promise<number> => {
    const unique: string[] = [];
    for (const v of keepVersions) {
      const t = v.trim();
      if (!t) continue;
      const idx = unique.indexOf(t);
      if (idx >= 0) unique.splice(idx, 1);
      unique.push(t);
    }
    const keep = new Set(unique.slice(-2).map((v) => `snap:mvp_plugins:${v}`));
    const shouldDrop = (k: string): boolean => k.startsWith('snap:mvp_plugins:') && !keep.has(k);
    const d = await idb.open();
    if (!hasStore(d, 'pages')) {
      let n = 0;
      for (const k of [...memPages.keys()]) {
        if (shouldDrop(k)) { memPages.delete(k); n++; }
      }
      return n;
    }
    let removed = 0;
    await idb.runWrite((wd) => {
      if (!hasStore(wd, 'pages')) return Promise.resolve();
      const tx = wd.transaction('pages', 'readwrite');
      const st = tx.objectStore('pages');
      const q = st.getAllKeys();
      q.onsuccess = () => {
        for (const raw of q.result) {
          if (isStr(raw) && shouldDrop(raw)) {
            st.delete(raw);
            removed++;
          }
        }
      };
      return txP(tx);
    });
    return removed;
  };

  const markPagesStale = async (): Promise<number> => {
    const shouldMark = (r: CachedPageRecord): boolean =>
      !r.stale && (r.kind === 'snap' || r.key.endsWith(':chead') || r.key === THREAD_BRANCHES_KEY || r.key.startsWith('tasks:detail:'));
    const d = await idb.open();
    if (!hasStore(d, 'pages')) {
      let n = 0;
      for (const [k, r] of memPages) if (shouldMark(r)) { memPages.set(k, { ...r, stale: true }); n++; }
      return n;
    }
    let marked = 0;
    await idb.runWrite((wd) => {
      if (!hasStore(wd, 'pages')) return Promise.resolve();
      const tx = wd.transaction('pages', 'readwrite');
      const st = tx.objectStore('pages');
      const q = st.getAll();
      q.onsuccess = () => {
        for (const raw of q.result) {
          if (!isObj(raw) || !isStr(raw['key'])) continue;
          const r = raw as unknown as CachedPageRecord;
          if (shouldMark(r)) {
            st.put({ ...r, stale: true });
            marked++;
          }
        }
      };
      return txP(tx);
    });
    return marked;
  };

  const stripDeletedNode = async (nodeId: string): Promise<number> => {
    if (!nodeId) return 0;
    const taskDetailKey = tasksDetailKey(nodeId);
    const d = await idb.open();
    if (!hasStore(d, 'pages')) {
      let n = 0;
      for (const [k, r] of memPages) {
        if (k === taskDetailKey) { memPages.delete(k); n++; continue; }
        if (r.kind !== 'feed' && r.kind !== 'thread' && r.kind !== 'tasks') continue;
        const res = stripNodeFromPayload(r.payload, nodeId);
        if (res.changed) {
          memPages.set(k, { ...r, payload: res.next, bytes: byteLen(res.next) });
          n++;
        }
      }
      return n;
    }
    let updated = 0;
    await idb.runWrite((wd) => {
      if (!hasStore(wd, 'pages')) return Promise.resolve();
      const tx = wd.transaction('pages', 'readwrite');
      const st = tx.objectStore('pages');
      const q = st.getAll();
      q.onsuccess = () => {
        for (const raw of q.result) {
          if (!isObj(raw) || !isStr(raw['key'])) continue;
          const r = raw as unknown as CachedPageRecord;
          if (r.key === taskDetailKey) { st.delete(r.key); updated++; continue; }
          if (r.kind !== 'feed' && r.kind !== 'thread' && r.kind !== 'tasks') continue;
          const res = stripNodeFromPayload(r.payload, nodeId);
          if (res.changed) {
            st.put({ ...r, payload: res.next, bytes: byteLen(res.next) });
            updated++;
          }
        }
      };
      return txP(tx);
    });
    return updated;
  };

  const getBlob = async (blobId: string): Promise<CachedBlobRecord | null> => {
    if (!BLOB_ID_RE.test(blobId)) return null;
    const t = now();
    const d = await idb.open();
    if (!hasStore(d, 'blobs')) {
      const hit = memBlobs.get(blobId);
      if (!hit) return null;
      if (t - hit.touchedAt >= BLOB_TOUCH_THROTTLE_MS) {
        const next = { ...hit, touchedAt: t };
        memBlobs.set(blobId, next);
        return next;
      }
      return hit;
    }
    try {
      const raw = await reqP(d.transaction('blobs', 'readonly').objectStore('blobs').get(blobId));
      if (!isObj(raw) || !(raw['data'] instanceof Blob)) return null;
      const rec = raw as unknown as CachedBlobRecord;
      const prevTouch = lastBlobTouch.get(blobId) ?? rec.touchedAt;
      if (t - prevTouch >= BLOB_TOUCH_THROTTLE_MS) {
        lastBlobTouch.set(blobId, t);
        void idb.runWrite((wd) => {
          if (!hasStore(wd, 'blobs')) return Promise.resolve();
          const tx = wd.transaction('blobs', 'readwrite');
          const st = tx.objectStore('blobs');
          const q = st.get(blobId);
          q.onsuccess = () => {
            if (isObj(q.result)) st.put({ ...q.result, touchedAt: t });
          };
          return txP(tx);
        });
      }
      return rec;
    } catch {
      return null;
    }
  };

  const putBlob: OfflineCache['putBlob'] = async (blobId, data, meta) => {
    if (!BLOB_ID_RE.test(blobId)) return false;
    const pinned: 0 | 1 = meta?.pinned === 1 ? 1 : 0;
    if (pinned === 0 && data.size > maxBlobEntryBytes) return false;
    const t = now();
    const mime = normalizeMime(meta?.mime || data.type) || 'application/octet-stream';
    const rec: CachedBlobRecord = {
      id: blobId,
      mime,
      filename: meta?.filename ?? blobId,
      size: data.size,
      data,
      state: meta?.state ?? 'cached',
      pinned,
      pinRefs: meta?.pinRefs ? [...meta.pinRefs] : [],
      createdAt: t,
      touchedAt: t,
    };
    const d = await idb.open();
    if (!hasStore(d, 'blobs')) {
      const existing = memBlobs.get(blobId);
      memBlobs.set(blobId, existing?.pinned === 1 && pinned === 0 ? { ...existing, touchedAt: t } : rec);
      for (const id of selectEvictedBlobs([...memBlobs.values()], maxBlobs, maxBlobsBytes)) memBlobs.delete(id);
      return true;
    }
    await idb.runWrite((wd) => {
      if (!hasStore(wd, 'blobs')) return Promise.resolve();
      const tx = wd.transaction('blobs', 'readwrite');
      const st = tx.objectStore('blobs');
      const ex = st.get(blobId);
      ex.onsuccess = () => {
        const cur = ex.result;
        if (isObj(cur) && cur['pinned'] === 1 && pinned === 0) {
          st.put({ ...cur, touchedAt: t });
        } else {
          st.put(rec);
        }
        const q = st.getAll();
        q.onsuccess = () => {
          const all = q.result.filter((x): x is CachedBlobRecord => isObj(x) && isStr(x['id']));
          for (const id of selectEvictedBlobs(all, maxBlobs, maxBlobsBytes)) st.delete(id);
        };
      };
      return txP(tx);
    });
    lastBlobTouch.set(blobId, t);
    return true;
  };

  const buildStagedRecord = (
    all: readonly CachedBlobRecord[],
    blobId: string,
    data: Blob,
    sOpts: StageBlobOptions,
    t: number,
  ): CachedBlobRecord => {
    const existing = all.find((r) => r.id === blobId);
    if (!existing || existing.pinned !== 1) {
      let count = 0;
      let bytes = 0;
      for (const r of all) {
        if (r.pinned === 1) {
          count++;
          bytes += r.size;
        }
      }
      if (count + 1 > maxStagedBlobs || bytes + data.size > maxStagedBlobsBytes) {
        throw Object.assign(
          new Error('Offline staged attachment limit reached (64 files / 32 MiB).'),
          { code: 'E_STAGED_QUOTA' },
        );
      }
    }
    const prevRefs = existing && Array.isArray(existing.pinRefs) ? existing.pinRefs.filter(isStr) : [];
    const pinRefs = [...new Set([...prevRefs, sOpts.pinRef])];
    const mime = normalizeMime(sOpts.mime || data.type || existing?.mime) || 'application/octet-stream';
    return {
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
  };

  const stageBlob: OfflineCache['stageBlob'] = async (data, sOpts) => {
    const pinRef = sOpts.pinRef.trim();
    if (!pinRef) throw new Error('stageBlob requires a non-empty pinRef');
    const cap = sOpts.maxBytes ?? maxBlobEntryBytes;
    if (data.size > cap) {
      throw Object.assign(new Error(`Attachment exceeds ${cap} byte limit.`), { code: 'E_BLOB_TOO_LARGE' });
    }
    const blobId = await sha256Hex(data);
    const t = now();
    const d = await idb.open();
    if (!hasStore(d, 'blobs')) {
      const rec = buildStagedRecord([...memBlobs.values()], blobId, data, { ...sOpts, pinRef }, t);
      memBlobs.set(blobId, rec);
      return rec;
    }
    let saved: CachedBlobRecord | null = null;
    let capErr: Error | null = null;
    let written = false;
    await idb.runWrite(async (wd) => {
      if (!hasStore(wd, 'blobs')) return;
      capErr = null;
      saved = null;
      const tx = wd.transaction('blobs', 'readwrite');
      const st = tx.objectStore('blobs');
      const q = st.getAll();
      q.onsuccess = () => {
        const all = q.result.filter((x): x is CachedBlobRecord => isObj(x) && isStr(x['id']));
        try {
          saved = buildStagedRecord(all, blobId, data, { ...sOpts, pinRef }, t);
          st.put(saved);
        } catch (err) {
          capErr = err instanceof Error ? err : new Error(String(err));
        }
      };
      await txP(tx);
      if (saved) written = true;
    });
    if (capErr) throw capErr;
    if (!written || !saved) {
      throw Object.assign(new Error('Could not save attachment for offline use (storage full).'), {
        code: 'E_STORAGE_FAILED',
      });
    }
    lastBlobTouch.set(blobId, t);
    return saved;
  };

  const addBlobPin: OfflineCache['addBlobPin'] = async (blobId, pinRef) => {
    const ref = pinRef.trim();
    if (!BLOB_ID_RE.test(blobId) || !ref) return false;
    const t = now();
    const d = await idb.open();
    if (!hasStore(d, 'blobs')) {
      const cur = memBlobs.get(blobId);
      if (!cur) return false;
      memBlobs.set(blobId, { ...cur, pinned: 1, pinRefs: [...new Set([...cur.pinRefs, ref])], touchedAt: t });
      return true;
    }
    let found = false;
    await idb.runWrite((wd) => {
      if (!hasStore(wd, 'blobs')) return Promise.resolve();
      const tx = wd.transaction('blobs', 'readwrite');
      const st = tx.objectStore('blobs');
      const q = st.get(blobId);
      q.onsuccess = () => {
        const cur = q.result;
        if (!isObj(cur) || !isStr(cur['id'])) return;
        const prev = Array.isArray(cur['pinRefs']) ? cur['pinRefs'].filter(isStr) : [];
        st.put({ ...cur, pinned: 1, pinRefs: [...new Set([...prev, ref])], touchedAt: t });
        found = true;
      };
      return txP(tx);
    });
    return found;
  };

  const releaseBlobPin: OfflineCache['releaseBlobPin'] = async (blobId, pinRef) => {
    const ref = pinRef.trim();
    if (!BLOB_ID_RE.test(blobId) || !ref) return;
    const d = await idb.open();
    if (!hasStore(d, 'blobs')) {
      const cur = memBlobs.get(blobId);
      if (!cur) return;
      const next = cur.pinRefs.filter((p) => p !== ref);
      if (next.length === 0 && cur.state === 'staged') memBlobs.delete(blobId);
      else memBlobs.set(blobId, { ...cur, pinRefs: next, pinned: next.length > 0 ? 1 : 0 });
      return;
    }
    await idb.runWrite((wd) => {
      if (!hasStore(wd, 'blobs')) return Promise.resolve();
      const tx = wd.transaction('blobs', 'readwrite');
      const st = tx.objectStore('blobs');
      const q = st.get(blobId);
      q.onsuccess = () => {
        const cur = q.result;
        if (!isObj(cur) || !isStr(cur['id'])) return;
        const prev = Array.isArray(cur['pinRefs']) ? cur['pinRefs'].filter(isStr) : [];
        const next = prev.filter((p) => p !== ref);
        if (next.length === 0 && cur['state'] === 'staged') st.delete(blobId);
        else st.put({ ...cur, pinRefs: next, pinned: next.length > 0 ? 1 : 0 });
      };
      return txP(tx);
    });
  };

  const reconcileOutboxBlobPins: OfflineCache['reconcileOutboxBlobPins'] = (entries, saveOpts) => {
    if (memBlobs.size === 0) return;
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
      if (next.length === 0 && state === 'staged') memBlobs.delete(id);
      else if (state !== cur.state || next.length !== cur.pinRefs.length || next.some((p, i) => p !== cur.pinRefs[i])) {
        memBlobs.set(id, { ...cur, pinRefs: next, pinned: next.length > 0 ? 1 : 0, state });
      }
    }
  };

  const getDraft: OfflineCache['getDraft'] = async <T = JsonValue>(key: string) => {
    if (!key || PROTO_KEYS.has(key)) return null;
    const d = await idb.open();
    if (!hasStore(d, 'drafts')) return (memDrafts.get(key) as T | undefined) ?? null;
    try {
      const raw = await reqP(d.transaction('drafts', 'readonly').objectStore('drafts').get(key));
      return isObj(raw) && 'value' in raw ? (raw['value'] as T) : null;
    } catch {
      return null;
    }
  };

  const putDraft: OfflineCache['putDraft'] = async (key, value) => {
    if (!key || PROTO_KEYS.has(key)) return;
    const d = await idb.open();
    if (!hasStore(d, 'drafts')) {
      memDrafts.set(key, value);
      return;
    }
    const t = now();
    await idb.runWrite((wd) => {
      if (!hasStore(wd, 'drafts')) return Promise.resolve();
      const tx = wd.transaction('drafts', 'readwrite');
      tx.objectStore('drafts').put({ key, value, updatedAt: t });
      return txP(tx);
    });
    opts.onDurableWrite?.();
  };

  const deleteDraft: OfflineCache['deleteDraft'] = async (key) => {
    if (!key || PROTO_KEYS.has(key)) return;
    memDrafts.delete(key);
    await idb.runWrite((wd) => {
      if (!hasStore(wd, 'drafts')) return Promise.resolve();
      const tx = wd.transaction('drafts', 'readwrite');
      tx.objectStore('drafts').delete(key);
      return txP(tx);
    });
  };

  const listDrafts: OfflineCache['listDrafts'] = async () => {
    const out: Record<string, JsonValue> = Object.create(null) as Record<string, JsonValue>;
    const d = await idb.open();
    if (!hasStore(d, 'drafts')) {
      for (const [k, v] of memDrafts) out[k] = v;
      return out;
    }
    try {
      const rows = await reqP(d.transaction('drafts', 'readonly').objectStore('drafts').getAll());
      for (const row of rows) {
        if (isObj(row) && isStr(row['key']) && !PROTO_KEYS.has(row['key']) && 'value' in row) {
          out[row['key']] = row['value'] as JsonValue;
        }
      }
    } catch {
      /* ignore */
    }
    return out;
  };

  const replaceDrafts: OfflineCache['replaceDrafts'] = async (entries, rOpts) => {
    const keep = new Set(rOpts?.preserveKeys ?? []);
    const d = await idb.open();
    if (!hasStore(d, 'drafts')) {
      for (const k of [...memDrafts.keys()]) {
        if (!keep.has(k)) memDrafts.delete(k);
      }
      for (const [k, v] of Object.entries(entries)) {
        if (!k || PROTO_KEYS.has(k) || keep.has(k)) continue;
        memDrafts.set(k, v);
      }
      return;
    }
    const t = now();
    await idb.runWrite((wd) => {
      if (!hasStore(wd, 'drafts')) return Promise.resolve();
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
      return txP(tx);
    });
    if (Object.keys(entries).length > 0) opts.onDurableWrite?.();
  };

  const makeLease = (blobId: string, rec: CachedBlobRecord, signal?: AbortSignal): BlobUrlLease => {
    let entry = activeUrls.get(blobId);
    if (!entry) {
      const mime = normalizeMime(rec.mime || rec.data.type) || 'application/octet-stream';
      const safeInline = SAFE_INLINE_IMAGE_MIMES.has(mime);
      const safeBlob = safeInline
        ? (rec.data.type === mime ? rec.data : new Blob([rec.data], { type: mime }))
        : new Blob([rec.data], { type: 'application/octet-stream' });
      entry = {
        url: mkUrl(safeBlob),
        mime: safeInline ? mime : 'application/octet-stream',
        safeInline,
        size: rec.size,
        filename: rec.filename,
        refs: 0,
      };
      activeUrls.set(blobId, entry);
    }
    entry.refs++;
    let released = false;
    const held = entry;
    const release = (): void => {
      if (released) return;
      released = true;
      signal?.removeEventListener('abort', release);
      held.refs--;
      if (held.refs <= 0 && activeUrls.get(blobId) === held) {
        activeUrls.delete(blobId);
        try { rmUrl(held.url); } catch { /* ignore */ }
      }
    };
    if (signal?.aborted) release();
    else signal?.addEventListener('abort', release, { once: true });
    return {
      url: held.url,
      mime: held.mime,
      safeInline: held.safeInline,
      size: held.size,
      filename: held.filename,
      release,
    };
  };

  const acquireBlobUrl: OfflineCache['acquireBlobUrl'] = async (blobId, aOpts) => {
    if (!BLOB_ID_RE.test(blobId)) throw new Error('Invalid blob id');
    if (aOpts?.signal?.aborted) throw new DOMException('Aborted', 'AbortError');
    const cached = await getBlob(blobId);
    if (aOpts?.signal?.aborted) throw new DOMException('Aborted', 'AbortError');
    if (cached) return makeLease(blobId, cached, aOpts?.signal);
    if (!isOnline() || !opts.client) throw makeOfflineUncachedError();
    let pending = inflightBlobs.get(blobId);
    if (!pending) {
      pending = (async () => {
        let res: Response;
        try {
          res = await opts.client!.fetch(`/api/blobs/${blobId}`, { method: 'GET' });
        } catch (err) {
          if (!isOnline() || err instanceof TypeError) throw makeOfflineUncachedError();
          throw err;
        }
        if (!res.ok) {
          throw Object.assign(new Error(`Blob fetch failed (${res.status})`), { status: res.status });
        }
        const mime = normalizeMime(res.headers.get('content-type')) || 'application/octet-stream';
        const data = await res.blob();
        const t = now();
        const rec: CachedBlobRecord = {
          id: blobId,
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
        if (data.size <= maxBlobEntryBytes) {
          await putBlob(blobId, data, { mime, filename: rec.filename, state: 'cached', pinned: 0 });
        }
        return rec;
      })().finally(() => {
        inflightBlobs.delete(blobId);
      });
      inflightBlobs.set(blobId, pending);
    }
    const rec = await pending;
    if (aOpts?.signal?.aborted) throw new DOMException('Aborted', 'AbortError');
    return makeLease(blobId, rec, aOpts?.signal);
  };

  const revokeAllBlobUrls = (): void => {
    for (const entry of activeUrls.values()) {
      try { rmUrl(entry.url); } catch { /* ignore */ }
    }
    activeUrls.clear();
  };

  const clearMemory = (): void => {
    memPages.clear();
    memBlobs.clear();
    memDrafts.clear();
    lastBlobTouch.clear();
    revokeAllBlobUrls();
  };

  const clearRemoteCache: OfflineCache['clearRemoteCache'] = async (cOpts) => {
    const dropPinnedPages = cOpts?.includePinnedPages === true;
    for (const [k, p] of [...memPages.entries()]) {
      if (dropPinnedPages || p.pinned !== 1) memPages.delete(k);
    }
    for (const [id, b] of [...memBlobs.entries()]) {
      if (b.pinned !== 1) {
        memBlobs.delete(id);
        lastBlobTouch.delete(id);
        const leased = activeUrls.get(id);
        if (leased) {
          try { rmUrl(leased.url); } catch { /* ignore */ }
          activeUrls.delete(id);
        }
      }
    }
    await idb.clearRemoteCache(true);
    if (dropPinnedPages) {
      await idb.runWrite(async (d) => {
        if (!d.objectStoreNames.contains('pages')) return;
        const tx = d.transaction('pages', 'readwrite');
        tx.objectStore('pages').clear();
        await txP(tx);
      });
    }
  };

  const clearDraftsAndStagedBlobs: OfflineCache['clearDraftsAndStagedBlobs'] = async (cOpts) => {
    const keep = cOpts?.keepBlobIds;
    memDrafts.clear();
    for (const [id, b] of [...memBlobs.entries()]) {
      if (keep?.has(id)) continue;
      if (b.pinned === 1 || b.state === 'staged') {
        if (b.state === 'staged') {
          memBlobs.delete(id);
          lastBlobTouch.delete(id);
          const leased = activeUrls.get(id);
          if (leased) {
            try { rmUrl(leased.url); } catch { /* ignore */ }
            activeUrls.delete(id);
          }
        } else {
          memBlobs.set(id, { ...b, pinned: 0, pinRefs: [] });
        }
      }
    }
    await idb.runWrite(async (d) => {
      const names = ['drafts', 'blobs'].filter((n) => d.objectStoreNames.contains(n));
      if (!names.length) return;
      const tx = d.transaction(names, 'readwrite');
      if (d.objectStoreNames.contains('drafts')) tx.objectStore('drafts').clear();
      if (d.objectStoreNames.contains('blobs')) {
        const bs = tx.objectStore('blobs');
        const q = bs.getAll();
        q.onsuccess = () => {
          for (const raw of q.result) {
            if (!isObj(raw) || !isStr(raw['id']) || keep?.has(raw['id'])) continue;
            if (raw['pinned'] === 1 || raw['state'] === 'staged') {
              if (raw['state'] === 'staged') bs.delete(raw['id']);
              else bs.put({ ...raw, pinned: 0, pinRefs: [] });
            }
          }
        };
      }
      await txP(tx);
    });
  };

  const stats = async (): Promise<OfflineCacheStats> => {
    const base = await idb.stats();
    const d = await idb.open();
    if (d) return base;
    const pages = { count: 0, bytes: 0 };
    const cachedBlobs = { count: 0, bytes: 0 };
    const stagedBlobs = { count: 0, bytes: 0 };
    const drafts = { count: 0, bytes: 0 };
    for (const p of memPages.values()) { pages.count++; pages.bytes += p.bytes; }
    for (const b of memBlobs.values()) {
      const slot = b.pinned === 1 ? stagedBlobs : cachedBlobs;
      slot.count++; slot.bytes += b.size;
    }
    for (const dr of memDrafts.values()) { drafts.count++; drafts.bytes += byteLen(dr); }
    return { ...base, pages, cachedBlobs, stagedBlobs, drafts };
  };

  return {
    getPage,
    putPage,
    deletePage,
    prunePluginManifests,
    markPagesStale,
    stripDeletedNode,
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
    revokeAllBlobUrls,
    clearMemory,
    clearRemoteCache,
    clearDraftsAndStagedBlobs,
    stats,
  };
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

export interface WorkbenchIdbAdapterOptions {
  readonly onDurableWrite?: () => void;
  readonly idb: IdbStorage;
  readonly indexedDB?: IDBFactory | null;
  readonly caches?: CacheStorage | null;
  readonly offlineCache?: Pick<OfflineCache, 'getBlob' | 'reconcileOutboxBlobPins'> | null;
  readonly localStorage?: Storage | null;
  readonly storeId?: string;
  readonly authRequired?: boolean;
  readonly allowLegacyMigration?: boolean;
  readonly getActiveViewId: () => string;
  readonly normalizeLastTxSeq?: (lastSeq: number, lastTxSeq: number) => number;
}

/**
 * Wraps `IdbStorage` for `createState` with:
 * - one-time `imp.wb.local.v1` migration (including `swarm.feed.lastReadSeq` -> `swarm.read.v1.main`),
 * - one-time `impromptu-workbench-v1` -> `drafts`/`outbox` migration and legacy DB deletion,
 * - `lastTxSeq` normalization (excluding synthetic per-session quota `txOffset`), and
 * - view-prioritized `<= 512 KiB` CRC32 `boot_snapshot` writes on checkpoint
 *   (Phase-2 checkpoint fencing is owned by `createState` so `resync` clears it cleanly).
 */
export function createWorkbenchIdbStateStorage(opts: WorkbenchIdbAdapterOptions): StateStorage {
  const { idb } = opts;
  let migrated = false;
  let migratedIdb = false;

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
    get degraded() { return idb.degraded; },
    async load(viewId?: string): Promise<PersistedCacheDump> {
      const dump = await migrateLegacyLocal(await idb.load(viewId));
      let outbox = dump.outbox;
      if (!migratedIdb && (opts.indexedDB || opts.caches)) {
        migratedIdb = true;
        outbox = await migrateLegacyWorkbenchDb({
          idb,
          indexedDB: opts.indexedDB,
          ...(opts.caches !== undefined ? { caches: opts.caches } : {}),
          ...(opts.storeId ? { storeId: opts.storeId } : {}),
          allowCopy: opts.allowLegacyMigration ?? !opts.authRequired,
          existingOutbox: dump.outbox,
        });
      }
      outbox = canonicalizeOutbox(outbox);
      return outbox === dump.outbox ? dump : { ...dump, outbox };
    },
    loadOutbox: async () => canonicalizeOutbox(await idb.loadOutbox()),
    getBlob: async (id) => (await idb.getBlob(id)) ?? (await opts.offlineCache?.getBlob(id)) ?? null,
    async saveCheckpoint(cp): Promise<void> {
      const lastTxSeq = opts.normalizeLastTxSeq
        ? opts.normalizeLastTxSeq(cp.meta.lastSeq, cp.meta.lastTxSeq)
        : cp.meta.lastSeq;
      const normalized: CheckpointInput = {
        ...cp,
        meta: { ...cp.meta, lastTxSeq },
      };
      await idb.saveCheckpoint(normalized);
      const viewId = opts.getActiveViewId() || 'chat';
      await idb.saveBootSnapshot(rankBootSnapshot(viewId, normalized));
    },
    async saveOutbox(entries, saveOpts): Promise<void> {
      await idb.saveOutbox(entries, saveOpts);
      opts.offlineCache?.reconcileOutboxBlobPins(entries, saveOpts);
      if (entries.length > 0 && !idb.degraded) opts.onDurableWrite?.();
    },
    saveLocal: (key, value) => idb.saveLocal(key, value),
    async clearRemoteCache(includeBlobs?: boolean): Promise<void> {
      await idb.clearRemoteCache(includeBlobs);
    },
    purge: () => idb.purge(),
    close: () => idb.close(),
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
