// Partitioned IndexedDB storage, <=512 KiB CRC32 boot_snapshot, <=100ms purgeAll, and 5s leader lock (ui/SPEC.md).

export type JsonValue = string | number | boolean | null | readonly JsonValue[] | { readonly [k: string]: JsonValue }; export type JsonObject = { readonly [k: string]: JsonValue }; export type SqlScalar = string | number | boolean | null;
export type Handle = `${'human' | 'agent' | 'role' | 'node'}:${string}`;
export const CANONICAL_WRITE_EDGE_KINDS = Object.freeze(['about', 'approves', 'assigned_to', 'awaits', 'blocks', 'child_of', 'cites', 'claims', 'depends_on', 'derived_from', 'dismisses', 'forked_from', 'inbox_for', 'leads', 'mentions', 'owned_by', 'proposes', 'relates_to', 'replies_to', 'requests_changes', 'review_by', 'step_of', 'subscribes', 'subtask_of', 'superseded_by', 'working_on'] as const);
export type CanonicalWriteEdgeKind = (typeof CANONICAL_WRITE_EDGE_KINDS)[number];
export const isCanonicalWriteEdgeKind = (k: unknown): k is CanonicalWriteEdgeKind => isS(k) && (CANONICAL_WRITE_EDGE_KINDS as readonly string[]).includes(k);
export type PutEdgeOp = { readonly PutEdge: { readonly src: string; readonly dst: Handle; readonly kind: CanonicalWriteEdgeKind } };
export function putEdge(src: string, dst: Handle, kind: CanonicalWriteEdgeKind): PutEdgeOp { return { PutEdge: { src, dst, kind } }; }
export function putRepliesToEdge(src: string, parentId: string): PutEdgeOp { return { PutEdge: { src, dst: `node:${parentId.trim().replace(/^node:/, '')}`, kind: 'replies_to' } }; }
export type EntityKey = `node:${string}` | `row:${string}:${string}` | `edge:${string}:${string}:${Handle}`;
export interface NodeRecord { readonly id: string; readonly tags: readonly string[]; readonly owner: string; readonly body: JsonObject; readonly version: number; readonly updated_at: number; readonly deleted?: boolean; }
export interface EdgeRecord { readonly src: string; readonly dst: Handle; readonly kind: string; readonly created_at: number; }
export interface TableRowRecord { readonly table: string; readonly pk: string | number; readonly fields: Readonly<Record<string, SqlScalar>>; readonly version?: number; }
export type Precondition = { readonly NodeVersion: { readonly id: string; readonly expected: number } } | { readonly EdgeExists: { readonly src: string; readonly dst: Handle; readonly kind?: string; readonly exists: boolean } } | { readonly TableVersion: { readonly table: string; readonly pk: SqlScalar; readonly expected: number } };
export type CommitOp =
  | { readonly PutNode: { readonly id?: string; readonly tags?: readonly string[]; readonly body: JsonObject } } | { readonly PatchNode: { readonly id: string; readonly patch: JsonObject } } | { readonly DeleteNode: { readonly id: string } }
  | { readonly AddTags: { readonly id: string; readonly tags: readonly string[] } } | { readonly RemoveTags: { readonly id: string; readonly tags: readonly string[] } }
  | PutEdgeOp | { readonly DeleteEdge: { readonly src: string; readonly dst: Handle; readonly kind?: string } } | { readonly EmitEvent: { readonly kind: string; readonly target: string; readonly payload?: JsonObject } }
  | { readonly TablePut: { readonly table: string; readonly pk: SqlScalar; readonly values: Readonly<Record<string, SqlScalar>>; readonly silent?: boolean } } | { readonly TablePatch: { readonly table: string; readonly pk: SqlScalar; readonly fields: Readonly<Record<string, SqlScalar>>; readonly silent?: boolean } } | { readonly TableDelete: { readonly table: string; readonly pk: SqlScalar; readonly silent?: boolean } };
export type PendingStatus = 'queued' | 'inflight' | 'acked' | 'conflict' | 'failed' | 'unknown'; export type CommitErrorKind = 'precondition' | 'idempotency' | 'permission' | 'vetoed' | 'validation' | 'depth' | 'backend';
export interface OutboxAction { readonly kind: string; readonly payload: JsonObject; } export type MergePolicy = 'cas' | 'additive' | 'monotonic';
export interface OutboxEntry {
  readonly clientOpId: string; readonly storeId: string; readonly door: 'two-way' | 'one-way'; readonly dependsOn: readonly string[];
  readonly preconditions: readonly Precondition[]; readonly ops: readonly CommitOp[]; readonly baseSnapshot: Readonly<Record<EntityKey, JsonObject>>;
  readonly status: PendingStatus; readonly ackSeq?: number; readonly attempts: number; readonly createdAt: number; readonly conflict?: { readonly serverVersion: number; readonly serverFields: JsonObject; readonly reason: string };
  readonly error?: { readonly kind: CommitErrorKind; readonly message: string }; readonly action?: OutboxAction; readonly blobRefs?: readonly string[]; readonly mergePolicy?: MergePolicy; readonly coalesceKey?: string;
  readonly needsProbe?: boolean; readonly lastAttemptAt?: number; readonly quiet?: boolean; readonly label?: string;
}
export type OutboxEntryExt = OutboxEntry; export interface SaveOutboxOptions { readonly promoteBlobs?: readonly string[]; readonly touch?: readonly string[]; readonly rename?: readonly [string, string]; }
export interface PersistedMeta { readonly storeId: string; readonly storeUid?: string | null; readonly storeEpoch?: string | null; readonly schemaVersion: number; readonly lastSeq: number; readonly lastTxSeq: number; readonly updatedAt: number; readonly instanceId?: string; readonly principalHash?: string; readonly lastSyncedAt?: number | null; readonly truncated?: boolean; readonly completeScopes?: readonly string[]; }
export interface PersistedMetaV2 extends PersistedMeta { readonly instanceId: string; readonly principalHash: string; readonly lastSyncedAt: number; }
export interface CachedPageRecord { readonly key: string; readonly scopeKey: string; readonly kind: 'feed' | 'thread' | 'tasks' | 'snap' | 'read_cache' | 'boot_snapshot'; readonly storeUid: string | null; readonly schemaVersion: number; readonly asOfSeq: number; readonly fetchedAt: number; readonly touchedAt: number; readonly bytes: number; readonly pinned?: 0 | 1; readonly stale?: boolean; readonly domain?: string; readonly etag?: string; readonly viewerScope?: string; readonly domainRev?: number; readonly viewerRev?: number; readonly depRevs?: Readonly<Record<string, number>>; readonly viewerRevs?: Readonly<Record<string, number>>; readonly payload: JsonValue; }
export interface ParsedDomainRevEtag { readonly raw: string; readonly domain: string; readonly storeUid: string; readonly viewerScope: string; readonly domainRev: number; readonly viewerRev: number; readonly qhash: string; }
export interface CachedBlobRecord { readonly id: string; readonly mime: string; readonly filename: string; readonly size: number; readonly data: Blob; readonly state: 'cached' | 'staged'; readonly pinned: 0 | 1; readonly pinRefs: readonly string[]; readonly createdAt: number; readonly touchedAt: number; }
export interface BootSnapshot { readonly viewId: string; readonly meta: PersistedMeta; readonly nodes: readonly NodeRecord[]; readonly rows: readonly TableRowRecord[]; readonly edges: readonly EdgeRecord[]; readonly truncated?: boolean; }
export interface EncodeBootSnapshotOptions { readonly rankNode?: (node: NodeRecord) => number; readonly rankRow?: (row: TableRowRecord) => number; readonly rankEdge?: (edge: EdgeRecord) => number; }
export interface PersistedCacheDump { readonly meta: PersistedMeta | null; readonly nodes: readonly NodeRecord[]; readonly rows: readonly TableRowRecord[]; readonly edges: readonly EdgeRecord[]; readonly outbox: readonly OutboxEntry[]; readonly localPersisted: Readonly<Record<string, JsonValue>>; readonly fromBootSnapshot?: boolean; }
export interface CheckpointInput { readonly meta: PersistedMeta; readonly nodes: readonly NodeRecord[]; readonly rows: readonly TableRowRecord[]; readonly edges: readonly EdgeRecord[]; readonly pinnedKeys?: Iterable<string>; readonly incremental?: boolean; readonly deletedKeys?: Iterable<string>; readonly urgent?: boolean; }
export interface StoredRecord { readonly key: string; readonly collection: string; readonly kind: 'n' | 'r' | 'e'; readonly value: NodeRecord | TableRowRecord | EdgeRecord; readonly touchedAt: number; readonly bytes: number; }
export interface IdbStorageOptions { readonly instanceId?: string; readonly principalHash: string; readonly storeId: string; readonly schemaVersion?: number; readonly maxRecords?: number; readonly maxBytes?: number; readonly openTimeoutMs?: number; readonly indexedDB?: IDBFactory | null; readonly signal?: AbortSignal; readonly onDegraded?: (reason: string) => void; readonly onPurge?: () => void; readonly scheduleIdle?: (fn: () => void) => void; readonly sliceBudgetMs?: number; readonly isInputPending?: () => boolean; readonly now?: () => number; }
export interface IdbStoreStat { readonly count: number; readonly bytes: number; } export interface IdbStorageStats { readonly records: IdbStoreStat; readonly bootSnapshots: IdbStoreStat; readonly pages: IdbStoreStat; readonly cachedBlobs: IdbStoreStat; readonly stagedBlobs: IdbStoreStat; readonly outbox: IdbStoreStat; readonly drafts: IdbStoreStat; }
export interface IdbStorage { readonly dbName: string; readonly degraded: boolean; readonly dataBytes?: number; readonly inc?: true; readonly dirty?: boolean; load(viewId?: string): Promise<PersistedCacheDump>; loadBootSnapshot(viewId: string): Promise<BootSnapshot | null>; saveBootSnapshot(snap: BootSnapshot, opts?: EncodeBootSnapshotOptions): Promise<void>; readCollection(collection: string): Promise<readonly StoredRecord[]>; saveCheckpoint(data: CheckpointInput): Promise<void>;
  saveOutbox(entries: readonly OutboxEntry[], opts?: SaveOutboxOptions): Promise<void>; loadOutbox(): Promise<readonly OutboxEntry[]>; getBlob(id: string): Promise<CachedBlobRecord | null>; saveLocal(key: string, value: JsonValue | undefined): Promise<void>; clearRemoteCache(includeBlobs?: boolean): Promise<void>; stats(): Promise<IdbStorageStats>; purge(): Promise<void>; close(): void; open(): Promise<IDBDatabase | null>; runWrite(fn: (db: IDBDatabase) => Promise<void>): Promise<void>; }
export type PurgeTarget = string | { readonly instanceId: string } | null; export interface PurgeAllOptions { readonly indexedDB?: IDBFactory | null; readonly clearSession?: boolean; readonly clearLocal?: boolean; readonly localStorage?: Storage | null; readonly sessionStorage?: Storage | null; }
export interface LeaderLockOptions { readonly locks?: LockManager | null; readonly storage?: Storage | null; readonly channelName?: string; readonly leaseTtlMs?: number; readonly tabId?: string; }
export interface LeaderLock { readonly tabId: string; readonly usesWebLocks: boolean; withLock<T>(name: string, timeoutMs: number, fn: () => Promise<T>, signal?: AbortSignal): Promise<T>;
  tryLock<T>(name: string, timeoutMs: number, fn: () => Promise<T>, signal?: AbortSignal): Promise<{ readonly acquired: true; readonly value: T } | { readonly acquired: false }>; }

export const IDB_PREFIX = 'imp-ui-v2', MAX_BOOT_SNAPSHOT_BYTES = 524288, MAX_IDB_DATA_BYTES = 25165824, MAX_IDB_THUMB_BLOBS_BYTES = 33554432, MAX_P2_CHECKPOINT_SLICE_MS = 8, DEFAULT_LEADER_TIMEOUT_MS = 5000;
const N = null, U = undefined;
let G = globalThis, A = Array.isArray,
  R = 'records', B = 'boot_snapshot', L = 'local',
  ENC = new TextEncoder(), DEC = new TextDecoder(), SB: Uint8Array | undefined, BAD = new Set(['__proto__', 'constructor', 'prototype']),
  CRC = new Uint32Array(256).map((_, e) => { for (let t = 8; t--;) e = (e >>> 1) ^ (e & 1 && 0xedb88320); return e; }),
  crc = (n: Uint8Array): number => {
    let e = -1, t = 0;
    for (; t < n.length - 3; t += 4) { e = CRC[(e ^ n[t]!) & 255]! ^ (e >>> 8); e = CRC[(e ^ n[t + 1]!) & 255]! ^ (e >>> 8); e = CRC[(e ^ n[t + 2]!) & 255]! ^ (e >>> 8); e = CRC[(e ^ n[t + 3]!) & 255]! ^ (e >>> 8); }
    for (; t < n.length; t++) e = CRC[(e ^ n[t]!) & 255]! ^ (e >>> 8); return ~e >>> 0;
  },
  isO = (e: unknown): e is Record<string, unknown> => !!e && typeof e === 'object' && !A(e),
  isS = (e: unknown): e is string => typeof e === 'string', isN = (e: unknown): e is number => typeof e === 'number',
  isQ = (e: unknown): e is number => Number.isSafeInteger(e) && (e as number) >= 0,
  byT = (e: { touchedAt?: number }, t: { touchedAt?: number }): number => (e.touchedAt ?? 0) - (t.touchedAt ?? 0),
  gSt = (t: 'local' | 'session', e?: Storage | null): Storage | null => e !== U ? e : getWebStorage(t),
  mkBc = (e: string): BroadcastChannel | null => { try { return new BroadcastChannel(e); } catch { return N; } },
  rid = (): string => G.crypto?.randomUUID?.() ?? Date.now().toString(36) + Math.random().toString(36).slice(2),
  okN = (e: unknown): e is NodeRecord => isO(e) && isS(e.id) && A(e.tags) && isS(e.owner) && isO(e.body) && isQ(e.version) && isN(e.updated_at),
  okR = (e: unknown): e is TableRowRecord => isO(e) && isS(e.table) && (isS(e.pk) || isN(e.pk)) && isO(e.fields),
  okE = (e: unknown): e is EdgeRecord => isO(e) && isS(e.src) && isS(e.dst) && isS(e.kind) && isN(e.created_at),
  okM = (e: unknown): e is PersistedMeta => isO(e) && isS(e.storeId) && (e.storeUid == N || isS(e.storeUid)) && isQ(e.schemaVersion) && isQ(e.lastSeq) && isQ(e.lastTxSeq) && isN(e.updatedAt) && (e.completeScopes === U || (A(e.completeScopes) && e.completeScopes.every(isS))),
  okOb = (t: unknown): t is { order: number; entry: OutboxEntry } => { let e = isO(t) && isQ(t.order) && t.entry; return isO(e) && isS(e.clientOpId) && A(e.ops) && A(e.preconditions) && (e.action === U || (isO(e.action) && isS(e.action.kind) && isO(e.action.payload))) && (e.blobRefs === U || (A(e.blobRefs) && e.blobRefs.every(isS))); },
  sortOb = (e: unknown[]): OutboxEntry[] => e.filter(okOb).sort((e, t) => e.order - t.order).map((e) => e.entry),
  okRec = (e: unknown): e is StoredRecord => isO(e) && isS(e.key) && ((e.kind === 'n' && okN(e.value)) || (e.kind === 'r' && okR(e.value)) || (e.kind === 'e' && okE(e.value))),
  os = (e: IDBTransaction, t: string): IDBObjectStore => e.objectStore(t),
  ro = (t: IDBDatabase, e: string): IDBObjectStore => os(t.transaction(e, 'readonly'), e),
  reqP = <T>(e: IDBRequest<T>): Promise<T> => new Promise((t, n) => { e.onsuccess = () => t(e.result); e.onerror = () => n(e.error); }),
  txP = (e: IDBTransaction): Promise<void> => new Promise((t, n) => { e.oncomplete = () => t(); e.onerror = e.onabort = () => n(e.error ?? new Error('abort')); }),
  delDb = (r: IDBFactory, s: string): Promise<void> => new Promise((e) => { let n = setTimeout(e, 60), t = (): void => { clearTimeout(n); e(); }; try { let e = r.deleteDatabase(s); e.onsuccess = e.onerror = t; e.onblocked = () => setTimeout(t, 20); } catch { t(); } }),
  rnk = <T>(e: readonly T[], r?: (x: T) => number): readonly T[] => {
    if (!r) return e;
    let t = new Map<number, T[]>();
    for (let n of e) { let e = r(n); e = e === e ? e : Infinity; t.get(e)?.push(n) ?? t.set(e, [n]); }
    return [...t.keys()].sort((e, t) => e - t).flatMap((e) => t.get(e)!);
  },
  known = new Set<string>(), live = new Set<(t: PurgeTarget) => void>(), pbc: BroadcastChannel | null = N,
  fire = (t: PurgeTarget, e: boolean): void => { for (let e of [...live]) try { e(t); } catch {} if (e) try { let e = pbc ?? mkBc('imp-ui-v2:purge'); e?.postMessage(t); if (e !== pbc) e?.close(); } catch {} },
  rmK = (t: Storage | null, r: (k: string) => boolean): void => { try { for (let n = t?.length ?? 0; n--;) { let e = t!.key(n); if (e && r(e)) t!.removeItem(e); } } catch {} },
  wipeDbs = async (e: string | null, t: PurgeAllOptions): Promise<void> => {
    let a = e ? encodeURIComponent(e) + ':' : '', o = 'imp.wb.v2:' + (e ? e + ':' : ''),
      i = gSt('local', t.localStorage), c = gSt('session', t.sessionStorage),
      n = new Set<string>(e ? ['impromptu-workbench-v1', 'imp-wb-v2:' + e] : []),
      r = (e: string): boolean => e.startsWith('imp-ui-v2:' + a) || e.startsWith('imp-ui-v1:'),
      l = (t: string): boolean => t.startsWith(o) || t.startsWith(e ? 'imp-ui-v2:lock:' + a : 'imp-ui-v2:') || (e ? t === 'imp:theme:' + e : t.startsWith('imp-ui-v1:'));
    fire(e ? { instanceId: e } : N, !0);
    if (e) try { for (let e of JSON.parse(i?.getItem(o + 'dbs') ?? '[]')) if (isS(e) && r(e)) n.add(e); } catch {}
    if (t.clearSession !== !1) try { e ? rmK(c, l) : c?.clear(); } catch {}
    if (t.clearLocal !== !1) rmK(i, l);
    for (let e of [...known]) if (r(e)) { n.add(e); known.delete(e); }
    let s = t.indexedDB === U ? getIdbFactory() : t.indexedDB; if (!s) return;
    try { for (let e of await Promise.race([s.databases?.() ?? [], new Promise<never[]>((e) => setTimeout(e, 30, []))])) if (e.name && r(e.name)) n.add(e.name); } catch {}
    await Promise.all([...n].map((e) => delDb(s, e)));
  },
  pinsOf = (n: readonly OutboxEntry[], e?: Iterable<string>): Set<string> => {
    let t = new Set<string>(e);
    for (let e of n) for (let n of [...e.preconditions, ...e.ops]) { let e = Object.values(n)[0]; if (isO(e)) t.add(isS(e.table) ? `row:${e.table}:${JSON.stringify(e.pk)}` : isS(e.src) && isS(e.dst) ? `edge:${e.src}:${isS(e.kind) ? e.kind : ''}:${e.dst}` : isS(e.id) ? 'node:' + e.id : ''); }
    t.delete(''); return t;
  },
  STORES = [['meta', 'key'], [L, 'key'], [B, 'viewId'], ['outbox', 'order'], [R, 'key', [['c', 'collection'], ['t', 'touchedAt']]], ['pages', 'key', [['s', 'scopeKey'], ['t', 'touchedAt']]], ['blobs', 'id', [['p', 'pinned'], ['t', 'touchedAt']]], ['drafts', 'key']] as const,
  memL = new Map<string, string>(), LTO = new WeakSet<Error>(),
  toErr = (): Error => { let e = new DOMException('TimeoutError', 'TimeoutError'); LTO.add(e); return e; };

export function parseDomainRevEtag(raw: string | null | undefined): ParsedDomainRevEtag | null {
  if (!isS(raw)) return N;
  let t = raw.trim(), s = t.startsWith('W/') ? t.slice(2) : t;
  if (s.length < 13 || s[0] !== '"' || s.at(-1) !== '"') return N;
  let b = s.slice(1, -1), p: string[] = [], e = b.length;
  for (let i = 0; i < 5; i++) { let n = b.lastIndexOf(':', e - 1); if (n < 1) return N; p.push(b.slice(n + 1, e)); e = n; }
  let [qhash, vr, dr, viewerScope, storeUid] = p as [string, string, string, string, string],
    domain = b.slice(0, e).replace(/(?:%[0-9A-Fa-f]{2})+/g, (m) => { try { return decodeURIComponent(m); } catch { return m; } }),
    domainRev = +dr, viewerRev = +vr;
  return domain && storeUid && viewerScope && qhash && /^\d+$/.test(dr) && /^\d+$/.test(vr) && Number.isSafeInteger(domainRev) && Number.isSafeInteger(viewerRev)
    ? { raw: 'W/' + s, domain, storeUid, viewerScope, domainRev, viewerRev, qhash } : N;
}
export function utf8ByteLength(s: string): number {
  let b = s.length;
  for (let i = 0; i < s.length; i++) { let c = s.charCodeAt(i); if (c > 127) b += c < 2048 ? 1 : (c & 64512) === 55296 && (s.charCodeAt(i + 1) & 64512) === 56320 ? (i++, 2) : 2; }
  return b;
}
export function formatIdbName(principalHash: string, storeId: string, instanceId = 'default'): string {
  let e = instanceId.trim(), t = principalHash.trim(), n = storeId.trim();
  if (!/^[\w.-]{1,64}$/.test(e) || !t || !n) throw Error('idb');
  return 'imp-ui-v2:' + [e, t, n].map(encodeURIComponent).join(':');
}
export function encodeBootSnapshot(s: BootSnapshot, o?: EncodeBootSnapshotOptions): Uint8Array {
  if (!s.viewId.trim()) throw Error('viewId');
  let r = MAX_BOOT_SNAPSHOT_BYTES, a = SB ??= new Uint8Array(r), e = 8, n = !1, t = '',
    fl = () => { if (t) { e += ENC.encodeInto(t, a.subarray(e)).written; t = ''; } },
    w = (n: string, s = r) => {
      if (e + (t.length + n.length) * 3 <= s) return (t += n, 1);
      fl(); let r = ENC.encodeInto(n, a.subarray(e, s)); return r.read === n.length && (e += r.written);
    };
  if (!w(`[1,${JSON.stringify(s.viewId)},${JSON.stringify(s.meta)},`, r - 15)) throw Error('size');
  fl(); let l = e; w(s.truncated ? 'true' : 'false');
  ([rnk(s.nodes, o?.rankNode), rnk(s.rows, o?.rankRow), rnk(s.edges, o?.rankEdge)] as readonly (readonly unknown[])[]).forEach((t, s) => {
    w(',['); for (let e = 0; !n && e < t.length; e++) if (!w((e ? ',' : '') + JSON.stringify(t[e]), r - 8 + s * 3)) n = !0; w(s < 2 ? ']' : ']]');
  });
  fl(); if (n && !s.truncated) ENC.encodeInto('true ', a.subarray(l));
  let i = a.slice(0, e), c = new DataView(i.buffer);
  c.setUint32(0, 0x31504d49, !0); c.setUint32(4, crc(i.subarray(8)), !0); return i;
}
export function decodeBootSnapshot(raw: unknown): BootSnapshot | null {
  let e = ArrayBuffer.isView(raw) ? new Uint8Array(raw.buffer, raw.byteOffset, raw.byteLength) : raw instanceof ArrayBuffer ? new Uint8Array(raw) : N;
  if (!e || e.byteLength < 10 || e.byteLength > MAX_BOOT_SNAPSHOT_BYTES) return N;
  let t = new DataView(e.buffer, e.byteOffset, e.byteLength), n = e.subarray(8);
  if (t.getUint32(0, !0) !== 0x31504d49 || t.getUint32(4, !0) !== crc(n)) return N;
  try { let e: unknown = JSON.parse(DEC.decode(n)); return A(e) && e[0] === 1 && isS(e[1]) && e[1].trim() && okM(e[2]) && A(e[4]) && A(e[5]) && A(e[6]) && e[4].every(okN) && e[5].every(okR) && e[6].every(okE) ? { viewId: e[1], meta: e[2], truncated: !!e[3], nodes: e[4], rows: e[5], edges: e[6] } : N; } catch { return N; }
}
export const onCrossTabPurge = (fn: (target: PurgeTarget) => void, sig?: AbortSignal): (() => void) => {
  if (sig?.aborted) return () => {};
  if (!pbc && (pbc = mkBc('imp-ui-v2:purge'))) {
    pbc.onmessage = (t) => { let e: unknown = t.data; if (e === N || isS(e) || (isO(e) && isS(e.instanceId))) fire(e as PurgeTarget, !1); };
    (pbc as { unref?(): void }).unref?.();
  }
  live.add(fn);
  let e = (): void => { live.delete(fn); sig?.removeEventListener?.('abort', e); if (!live.size && pbc) { pbc.close(); pbc = N; } };
  sig?.addEventListener?.('abort', e, { once: !0 }); return e;
};
export const getWebStorage = (k: 'local' | 'session', w: Partial<Pick<Window, 'localStorage' | 'sessionStorage'>> | null = G): Storage | null => { try { return w?.[k === 'local' ? 'localStorage' : 'sessionStorage'] ?? N; } catch { return N; } };
export const getIdbFactory = (w: Partial<Pick<Window, 'indexedDB'>> | null = G): IDBFactory | null => { try { return w?.indexedDB ?? N; } catch { return N; } };
export const purgeAll = (o: PurgeAllOptions = {}): Promise<void> => wipeDbs(N, o);
export const purgeInstance = (instanceId: string, o: PurgeAllOptions = {}): Promise<void> => { let e = instanceId.trim(); return e ? wipeDbs(e, o) : Promise.resolve(); };

export function createIdbStorage(opts: IdbStorageOptions): IdbStorage {
  let j = (opts.instanceId ?? 'default').trim(), w = opts.storeId, l = formatIdbName(opts.principalHash, w, j),
    h = opts.schemaVersion, eo = opts.maxRecords ?? (/Mobi|Android|iP(hone|ad|od)/i.test(G.navigator?.userAgent ?? '') ? 5e3 : 1e4), ei = opts.maxBytes ?? MAX_IDB_DATA_BYTES,
    si = opts.scheduleIdle, sb = Math.max(0.5, Math.min(MAX_P2_CHECKPOINT_SLICE_MS, opts.sliceBudgetMs ?? MAX_P2_CHECKPOINT_SLICE_MS)),
    ip = opts.isInputPending, clk = opts.now ?? (() => G.performance?.now?.() ?? Date.now()),
    u = opts.indexedDB === U ? getIdbFactory() : opts.indexedDB,
    o: IDBDatabase | null = N, p: Promise<IDBDatabase | null> | null = N, t = !1, f = !u, m = f, e = 0,
    n: PersistedMeta | null = N, s: readonly OutboxEntry[] = [], c: unknown, b: Promise<void> = Promise.resolve(),
    r = new Map<string, StoredRecord>(), d = new Map<string, JsonValue>(), a = new Map<string, Uint8Array>(),
    v = 0, y = !1, x = 0, i = new Map<string, StoredRecord | 0>(), cg = 0, yw = new Set<() => void>(),
    wY = (ab?: boolean) => { if (ab) cg++; for (let r of yw) r(); yw.clear(); },
    rC = (e = !1, t?: boolean) => { r.clear(); v = 0; y = e; if (t) { x = 0; i.clear(); } },
    rD = (e: string) => { v -= r.get(e)?.bytes ?? 0; r.delete(e); },
    rS = (t: unknown[]) => { rC(!0); for (let e of t) if (isO(e) && isS(e.key)) { let t = okRec(e) && isN(e.bytes) ? e.bytes : 0; v += t; r.set(e.key, { ...e, bytes: t } as StoredRecord); } },
    drop = (n?: boolean): void => { if (n) { e++; wY(!0); } p = N; let t = o; o = N; try { t?.close(); } catch {} },
    fail = (e: string): void => { if (!m) { m = !0; opts.onDegraded?.(e); } },
    k = onCrossTabPurge((e) => { if (!e || e === l || (isO(e) && e.instanceId === j)) { drop(!0); n = N; c = U; s = []; d.clear(); a.clear(); rC(!1, !0); opts.onPurge?.(); } }),
    close = (): void => { if (!t) { t = !0; drop(!0); k(); opts.signal?.removeEventListener?.('abort', close); } },
    conn = (r = e): Promise<IDBDatabase | null> => f || t || r !== e ? Promise.resolve(N) : o ? Promise.resolve(o) : (p ??= (() => {
      let s = e, a = !1;
      return new Promise<IDBDatabase>((s, r) => {
        let t = !1, n = setTimeout(() => { t = !0; r(new Error('timeout')); }, opts.openTimeoutMs ?? 2500), e = u!.open(l, 1);
        e.onupgradeneeded = () => { a = !0; for (let [t, keyPath, r] of STORES) if (!e.result.objectStoreNames.contains(t)) { let n = e.result.createObjectStore(t, { keyPath }); for (let [e, t] of r ?? []) n.createIndex(e, t); } };
        e.onsuccess = () => { clearTimeout(n); t ? e.result.close() : (t = !0, s(e.result)); };
        e.onerror = e.onblocked = () => { clearTimeout(n); if (!t) { t = !0; r(e.error ?? new Error('blocked')); } };
      }).then((r) => {
        if (t || s !== e) { try { r.close(); } catch {} if (!t && !o && !p) void delDb(u!, l); return N; }
        if (a) { if (n) n = { ...n, truncated: !0 }; rC(!0); c = U; }
        known.add(l); o = r; r.onversionchange = () => { if (o === r) drop(); }; r.onclose = () => { if (o === r) o = p = N; }; return r;
      }, (t) => { if (s === e) { p = N; f = !0; fail(t instanceof Error ? t.message : 'idb'); } return N; });
    })()).then((n) => t || r !== e ? N : n),
    trim = (e: IDBTransaction, t: string, s: string, a?: (len: number) => number, o?: Set<string>, i?: string[]): void => {
      let n = os(e, t), r = n.getAll();
      r.onsuccess = () => {
        let e = (r.result.filter((e) => isO(e) && e.pinned !== 1 && (t !== 'blobs' || e.state !== 'staged') && !o?.has(e[s] as string)) as Array<Record<string, unknown> & { touchedAt?: number }>).sort((e, n) => (t === 'pages' ? +(e.kind === 'snap') - +(n.kind === 'snap') : 0) || byT(e, n));
        for (let t of e.slice(0, a ? Math.max(0, a(e.length)) : e.length)) { let e = t[s] as string; n.delete(e); i?.push(e); }
      };
    },
    write = async (i: number, p: (d: IDBDatabase, st: number) => Promise<void>, b = 'write', u?: boolean): Promise<void> => {
      let l = o && !(t || i !== e) ? o : await conn(i), d: unknown; if (!l) return;
      for (let r = 0; r < 5; r++) try {
        if (t || i !== e) return;
        if (r) {
          let p = s.length || r < 3 ? s : sortOb(await reqP(ro(l, 'outbox').getAll())), u: string[] = [];
          if (t || i !== e) return;
          let o = l.transaction(['meta', R, B, 'pages', 'blobs'], 'readwrite'), d = os(o, 'meta');
          if (r < 3) trim(o, 'blobs', 'id', r < 2 ? (e) => (e + 1) >> 1 : U);
          if (r === 2 || r === 3) trim(o, 'pages', 'key', r < 3 ? (e) => (e + 1) >> 1 : U);
          if (r > 2) { os(o, B).clear(); trim(o, R, 'key', r < 4 ? (e) => (e + 1) >> 1 : U, pinsOf(p), u); if (r > 3) d.clear(); else { let t = d.get('m'); t.onsuccess = () => { let e = t.result; if (isO(e) && okM(e.v)) d.put({ ...e, v: { ...e.v, truncated: !0 } }); }; } }
          await txP(o); if (t || i !== e) return;
          if (r > 2) { a.clear(); u.forEach(rD); if (r > 3) { n = N; c = 0; } else if (n) n = { ...n, truncated: !0 }; }
        }
        await p(l, r); if (!(t || i !== e)) m = !1; return;
      } catch (n) { if (t || i !== e) return; d = n; if (!/Quota/i.test((n as Error)?.name)) { fail(b); if (u) throw n; return; } }
      fail('QuotaExceededError'); if (u) throw d;
    },
    okSn = (e: BootSnapshot | null, t: PersistedMeta | null): e is BootSnapshot => !!e && e.meta.storeId === w && (h === U || e.meta.schemaVersion === h) && (!t || (e.meta.schemaVersion === t.schemaVersion && (e.meta.storeUid ?? N) === (t.storeUid ?? N) && e.meta.lastSeq >= t.lastSeq)),
    unp = (meta: PersistedMeta | null, s: Iterable<unknown>, outbox: readonly OutboxEntry[], localPersisted: Record<string, JsonValue>): PersistedCacheDump => {
      let t: NodeRecord[] = [], n: TableRowRecord[] = [], r: EdgeRecord[] = [];
      for (let e of s) if (okRec(e)) (e.kind === 'n' ? t : e.kind === 'r' ? n : r).push(e.value as never);
      return { meta, nodes: t, rows: n, edges: r, outbox, localPersisted };
    },
    clrR = async (s: IDBDatabase, a: number, r?: boolean): Promise<void> => {
      let n = s.transaction(['meta', R, B, 'pages', ...(r ? ['blobs'] : [])], 'readwrite');
      for (let e of ['meta', R, B]) os(n, e).clear();
      trim(n, 'pages', 'key'); if (r) trim(n, 'blobs', 'id');
      await txP(n); if (!(t || a !== e)) { rC(!0, !0); c = U; }
    };
  opts.signal?.aborted ? close() : opts.signal?.addEventListener?.('abort', close, { once: !0 });
  let g: IdbStorage = {
    dbName: l, get degraded() { return m; }, get dataBytes() { let s = v; for (let e of a.values()) s += e.byteLength; return s; }, inc: !0, get dirty() { return !!(x || i.size); }, close, open: () => conn(e), runWrite: (n) => t ? Promise.resolve() : write(e, n),
    async load(i) {
      let p = e, g = await conn(p), o: Record<string, JsonValue> = Object.fromEntries(d);
      if (!g) { let e = i ? decodeBootSnapshot(a.get(i)) : N; return okSn(e, n) ? { meta: e.meta, nodes: e.nodes, rows: e.rows, edges: e.edges, outbox: [...s], localPersisted: o, fromBootSnapshot: !0 } : unp(n, r.values(), [...s], o); }
      try {
        let m = g.transaction(['meta', 'outbox', L, i ? B : R], 'readonly'),
          [l, k, y, b] = await Promise.all([reqP(os(m, 'meta').get('m')), reqP(os(m, 'outbox').getAll()), reqP(os(m, L).getAll()), i ? reqP(os(m, B).get(i)) : reqP(os(m, R).getAll())]);
        if (t || p !== e) return unp(N, [], [], {});
        let f = sortOb(k); o = {}; d.clear(); s = f;
        for (let e of y) if (isO(e) && isS(e.key) && !BAD.has(e.key) && 'value' in e) d.set(e.key, o[e.key] = e.value as JsonValue);
        let r = isO(l) && okM(l.v) ? { ...l.v, storeUid: l.v.storeUid ?? N } : N; c = isO(l) ? l.w : U;
        if (r && (!(h === U || r.schemaVersion === h) || r.storeId !== w)) { await clrR(g, p); if (t || p !== e) return unp(N, [], [], {}); n = N; a.clear(); return unp(N, [], f, o); }
        n = r; if (!i) { rS(b as unknown[]); return unp(r, b as unknown[], f, o); }
        let u = isO(b) ? decodeBootSnapshot(b.b) : N; if (okSn(u, r)) return { meta: u.meta, nodes: u.nodes, rows: u.rows, edges: u.edges, outbox: f, localPersisted: o, fromBootSnapshot: !0 };
        if (b && !u) try { os(g.transaction(B, 'readwrite'), B).delete(i); } catch {}
        let v = await reqP(ro(g, R).getAll());
        return t || p !== e ? unp(N, [], [], {}) : (rS(v), unp(r, v, f, o));
      } catch { if (p === e) fail('load'); return unp(n, r.values(), [...s], Object.fromEntries(d)); }
    },
    async loadBootSnapshot(r) {
      let s = e, o = await conn(s), i = o ? await reqP(ro(o, B).get(r)).then((e) => isO(e) ? e.b : N, () => N) : a.get(r), n = t || s !== e ? N : decodeBootSnapshot(i);
      return n?.viewId === r && okSn(n, N) ? n : N;
    },
    async saveBootSnapshot(n, o) {
      if (t) return; let r = e, b = encodeBootSnapshot(n, o), s = Date.now(); a.delete(n.viewId); a.set(n.viewId, b); if (a.size > 5) a.delete(a.keys().next().value!);
      await write(r, (t) => { let e = t.transaction(B, 'readwrite'); os(e, B).put({ viewId: n.viewId, b, touchedAt: s }); trim(e, B, 'viewId', (e) => e - 5); return txP(e); });
    },
    async readCollection(o) {
      let n = e, s = await conn(n), a = () => [...r.values()].filter((e) => e.collection === o && okRec(e));
      return s ? reqP(ro(s, R).index('c').getAll(o)).then((r) => t || n !== e ? [] : r.filter(okRec), a) : a();
    },
    saveCheckpoint(o) {
      if (t) return Promise.resolve();
      let k = e, mg = cg, l = async () => {
        let m = o.meta, es = m.storeUid ?? m.storeEpoch ?? N, ea = m.schemaVersion, d = await conn(k), st = () => t || k !== e || mg !== cg;
        if (d && !y) await g.load();
        if (st()) return;
        let q = !!n && ((n.storeUid ?? n.storeEpoch ?? N) !== es || n.schemaVersion !== ea), b = !!o.incremental && !q,
          ts = clk(), yl = si && !o.urgent ? async () => { if (clk() - ts >= sb || ip?.()) { await new Promise<void>((r) => { let d = () => { clearTimeout(tm); if (yw.delete(d)) r(); }, tm = setTimeout(d, 120); yw.add(d); si(d); }); ts = clk(); } } : N,
          l = (t: string, collection: string, kind: 'n' | 'r' | 'e', s: NodeRecord | TableRowRecord | EdgeRecord, touchedAt: number): void => {
            let e = !b ? r.get(t) : U, n = e?.value === s ? '' : JSON.stringify(s), a = n ? utf8ByteLength(t) + utf8ByteLength(n) : e!.bytes;
            if (e && (!n || (e.bytes === a && JSON.stringify(e.value) === n))) { r.set(t, { ...e, value: s, touchedAt }); i.delete(t); }
            else i.set(t, { key: t, collection, kind, value: s, touchedAt, bytes: a });
          };
        if (!b) { i.clear(); for (let e of r.keys()) i.set(e, 0); }
        for (let e of o.deletedKeys ?? []) if (e) i.set(e, 0);
        for (let c of o.nodes) { if (yl && (await yl(), st())) return; c.deleted ? i.set('node:' + c.id, 0) : l('node:' + c.id, 'nodes', 'n', c, c.updated_at); }
        for (let c of o.rows) { if (yl && (await yl(), st())) return; l(`row:${c.table}:${JSON.stringify(c.pk)}`, 'table:' + c.table, 'r', c, m.updatedAt); }
        for (let c of o.edges) { if (yl && (await yl(), st())) return; l(`edge:${c.src}:${c.kind}:${c.dst}`, 'edges', 'e', c, c.created_at); }
        if (yl && (await yl(), st())) return;
        x = 1;
        let u = async (er?: IDBDatabase, u = 0) => {
          let ee = pinsOf(s, u > 3 ? U : o.pinnedKeys), l = new Map<string, StoredRecord>(), p = new Set<string>(), f = r.size, g = v, eb = ei, z = q || u > 2, et = u > 2 || (q && !!o.incremental);
          for (let e of a.values()) eb -= e.byteLength;
          for (let [t, n] of i) { let e = r.get(t); if (n) { l.set(t, n); g += n.bytes - (e?.bytes ?? 0); if (!e) f++; } else { p.add(t); if (e) { f--; g -= e.bytes; } } }
          if (f > eo || g > eb || u > 2) {
            let e = [...r.values()].filter((e) => !p.has(e.key) && !l.has(e.key) && !ee.has(e.key));
            for (let t of l.values()) if (!ee.has(t.key)) e.push(t);
            e.sort(byT);
            for (let n = 0, t = u > 3 ? e.length : u > 2 ? (e.length + 1) >> 1 : 0; n < e.length && (n < t || f > eo || g > eb); n++) { let t = e[n]!; et = !0; l.delete(t.key); if (r.has(t.key)) p.add(t.key); f--; g -= t.bytes; }
          }
          let h = !1, en = rid(), d: PersistedMeta | null = u > 3 ? N : { ...m, storeId: w, storeUid: es, schemaVersion: ea, instanceId: j, principalHash: opts.principalHash, ...((et || (b && n?.truncated && m.truncated === U)) && { truncated: !0 }) };
          if (er) {
            let n = er.transaction(z ? ['meta', R, B] : ['meta', R], 'readwrite'), a = os(n, 'meta'), s = os(n, R), o = a.get('m');
            o.onsuccess = () => {
              h = !y || (isO(o.result) ? o.result.w : U) !== c;
              if (h && b && d) d = { ...d, truncated: !0 };
              d ? a.put({ key: 'm', v: d, w: en }) : a.clear();
              if (h && !b) { s.clear(); for (let [e, t] of r) if (!p.has(e) && !l.has(e)) s.put(t); } else for (let e of p) s.delete(e);
              for (let e of l.values()) s.put(e); if (z) os(n, B).clear();
            };
            await txP(n); if (t || k !== e) return;
          }
          p.forEach(rD); for (let [e, t] of l) { v += t.bytes - (r.get(e)?.bytes ?? 0); r.set(e, t); }
          y = !(h && b); x = 0; i.clear(); n = d; c = d ? en : 0; if (z) a.clear();
        };
        await (d ? write(k, u, 'checkpoint') : u());
      };
      return b = b.then(l, l);
    },
    async saveOutbox(p, c) {
      if (t) return; let u = e, l = s, r = s = [...p], d = c?.promoteBlobs, a = c?.touch, [n, o] = c?.rename ?? [], i = new Set<string>(d);
      for (let t of [...r, ...l]) for (let e of t.blobRefs ?? []) i.add(e);
      try { await write(u, (s) => {
        let c = i.size > 0, e = s.transaction(c ? ['outbox', 'blobs'] : 'outbox', 'readwrite'), t = os(e, 'outbox'), l = (n: readonly OutboxEntry[]) => {
          t.clear(); n.forEach((entry, order) => t.put({ order, entry })); if (!c) return;
          let s = new Map<string, string[]>(), a = os(e, 'blobs'); for (let e of n) if (e.status !== 'acked') for (let t of e.blobRefs ?? []) s.set(t, [...(s.get(t) ?? []), 'op:' + e.clientOpId]);
          for (let t of i) { let o = a.get(t); o.onsuccess = () => { let e = o.result; if (!isO(e)) return; let n = [...new Set([...(A(e.pinRefs) ? e.pinRefs.filter((e): e is string => isS(e) && !e.startsWith('op:')) : []), ...(s.get(t) ?? [])])], r = d?.includes(t) ? 'cached' : e.state; !n.length && r === 'staged' ? a.delete(t) : a.put({ ...e, pinRefs: n, pinned: +!!n.length, ...(r ? { state: r } : {}) }); }; }
        };
        if (!a) l(r); else { let e = t.getAll(); e.onsuccess = () => {
          let s = sortOb(e.result), i = new Map(r.map((e) => [e.clientOpId, e])), t = new Map<string, OutboxEntry>();
          if (n && !s.some((e) => e.clientOpId === n || e.clientOpId === o)) return;
          for (let e of s) { let r = e.clientOpId === n ? o! : e.clientOpId, s = a.includes(r) ? i.get(r) : n && e.dependsOn.includes(n) ? { ...e, dependsOn: e.dependsOn.map((e) => e === n ? o! : e) } : e; if (s && !t.has(r)) t.set(r, s); }
          if (!n) for (let n of a) { let e = i.get(n); if (e && !t.has(n) && !e.attempts && e.status === 'queued') t.set(n, e); }
          l([...t.values()]);
        }; }
        return txP(e);
      }, 'outbox', !0); } catch (e) { if (s === r) s = l; throw e; }
    },
    async loadOutbox() { let r = e, a = await conn(r); if (!a) return [...s]; try { let n = sortOb(await reqP(ro(a, 'outbox').getAll())); return t || r !== e ? [] : (s = n, [...n]); } catch { return [...s]; } },
    async getBlob(a) { let r = e, s = await conn(r); if (!s) return N; let n = await reqP(ro(s, 'blobs').get(a)).catch(() => N); return !(t || r !== e) && isO(n) && isS(n.id) ? n as unknown as CachedBlobRecord : N; },
    async saveLocal(n, r) { if (t || BAD.has(n)) return; let s = e; r === U ? d.delete(n) : d.set(n, r!); await write(s, (s) => { let e = s.transaction(L, 'readwrite'), t = os(e, L); r === U ? t.delete(n) : t.put({ key: n, value: r }); return txP(e); }); },
    clearRemoteCache(o) { wY(!0); let r = e, s = async () => { if (r !== e) return; n = N; c = U; a.clear(); rC(!1, !0); let s = await conn(r); if (s && !(t || r !== e)) await clrR(s, r, o).catch(() => {}); }; return b = b.then(s, s); },
    async stats() {
      let c = e, o = () => ({ count: 0, bytes: 0 }), l = (e: unknown) => { try { return ENC.encode(JSON.stringify(e)).byteLength; } catch { return 0; } }, i = (e: { count: number; bytes: number }, t: unknown) => { e.count++; e.bytes += isN(t) ? t : 0; },
        n = { records: o(), bootSnapshots: o(), pages: o(), cachedBlobs: o(), stagedBlobs: o(), outbox: o(), drafts: o() }, d = await conn(c);
      if (t || c !== e) return n;
      if (!d) { for (let e of r.values()) i(n.records, e.bytes); for (let e of a.values()) i(n.bootSnapshots, e.byteLength); for (let e of s) i(n.outbox, l(e)); return n; }
      let u = [R, B, 'pages', 'blobs', 'outbox', 'drafts'], p = d.transaction(u, 'readonly'), m = await Promise.all(u.map((e) => reqP(os(p, e).getAll()).catch(() => [])));
      if (!(t || c !== e)) [n.records, n.bootSnapshots, n.pages, N, n.outbox, n.drafts].forEach((t, r) => { for (let e of m[r]!) if (r > 3) i(t!, l(e)); else if (isO(e)) i(t ?? (e.pinned === 1 || e.state === 'staged' ? n.stagedBlobs : n.cachedBlobs), r === 1 ? ArrayBuffer.isView(e.b) && e.b.byteLength : t ? e.bytes : e.size); });
      return n;
    },
    async purge() { drop(!0); n = N; c = U; s = []; d.clear(); a.clear(); rC(!1, !0); known.delete(l); fire(l, !0); if (u) await delDb(u, l); },
  };
  return g;
}
export function createLeaderLock(o: LeaderLockOptions = {}): LeaderLock {
  let u = o.tabId ?? rid(), l = Math.max(60, o.leaseTtlMs ?? 4e3), r = o.locks === U ? G.navigator?.locks ?? N : o.locks, e = gSt('local', o.storage),
    get = (n: string): [string, number] | null => { try { let t: unknown = JSON.parse((e ? e.getItem(n) : memL.get(n)) ?? ''); return A(t) && isS(t[0]) && isN(t[1]) ? [t[0], t[1]] : N; } catch { return N; } },
    set = (n: string, r: [string, number] | null): void => { let t = r ? JSON.stringify(r) : N; try { if (e) { t ? e.setItem(n, t) : e.removeItem(n); return; } } catch { e = N; } t ? memL.set(n, t) : memL.delete(n); },
    withLock = async <T>(a: string, p = DEFAULT_LEADER_TIMEOUT_MS, c: () => Promise<T>, t?: AbortSignal): Promise<T> => {
      if (t?.aborted) throw new DOMException('Aborted', 'AbortError');
      let e = a.startsWith('imp-ui-v2:lock:') ? a : 'imp-ui-v2:lock:' + a, i = Math.max(0, p);
      if (r) {
        if (!i) return r.request(e, { mode: 'exclusive', ifAvailable: !0 }, (e) => { if (!e) throw toErr(); if (t?.aborted) throw new DOMException('Aborted', 'AbortError'); return c(); });
        let s = new AbortController(), o = !1, n = !1, l = setTimeout(() => { if (!n) { o = !0; s.abort(); } }, i), a = (): void => { if (!n) s.abort(); };
        t?.addEventListener?.('abort', a, { once: !0 });
        try { return await r.request(e, { mode: 'exclusive', signal: s.signal }, () => { n = !0; clearTimeout(l); t?.removeEventListener?.('abort', a); if (t?.aborted) throw new DOMException('Aborted', 'AbortError'); return c(); }); }
        catch (e) { throw !n && o ? toErr() : !n && t?.aborted ? new DOMException('Aborted', 'AbortError') : e; }
        finally { clearTimeout(l); t?.removeEventListener?.('abort', a); }
      }
      let s = `${u}:${rid()}`, d = Date.now() + i, n = mkBc(o.channelName ?? e);
      try {
        for (;;) {
          if (t?.aborted) throw new DOMException('Aborted', 'AbortError');
          let r = Date.now(), a = get(e);
          if (!a || a[1] <= r) { set(e, [s, r + l]); if (get(e)?.[0] === s) break; }
          if (d <= r) throw toErr();
          await new Promise<void>((i) => {
            let s = (): void => { clearTimeout(o); t?.removeEventListener?.('abort', s); if (n) n.onmessage = N; i(); }, o = setTimeout(s, Math.min(d - r, a ? Math.max(10, a[1] - r) : 20, 50));
            t?.addEventListener?.('abort', s, { once: !0 }); if (n) n.onmessage = (t) => { if (t.data === e) s(); };
          });
        }
        let a = setInterval(() => { if (get(e)?.[0] === s) set(e, [s, Date.now() + l]); }, Math.max(20, (l / 3) | 0)),
          r = (): void => { clearInterval(a); if (get(e)?.[0] === s) { set(e, N); try { n?.postMessage(e); } catch {} } };
        (a as { unref?(): void }).unref?.(); G.addEventListener?.('pagehide', r, { once: !0 });
        try { return await c(); } finally { G.removeEventListener?.('pagehide', r); r(); }
      } finally { n?.close(); }
    };
  return { tabId: u, usesWebLocks: !!r, withLock, tryLock: <T>(e: string, t: number, n: () => Promise<T>, r?: AbortSignal) => withLock(e, t, n, r).then((value) => ({ acquired: true as const, value }), (e) => { if (e instanceof Error && LTO.has(e)) return { acquired: false as const }; throw e; }) };
}
