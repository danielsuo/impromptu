// Partitioned IndexedDB storage, <=512 KiB CRC32 boot_snapshot, <=100ms purgeAll, and 5s leader lock (clients/web/SPEC.md).

export type JsonValue = string | number | boolean | null | readonly JsonValue[] | { readonly [k: string]: JsonValue }; export type JsonObject = { readonly [k: string]: JsonValue }; export type SqlScalar = string | number | boolean | null; export type Handle = `${'human' | 'agent' | 'role' | 'node'}:${string}`;
export const CANONICAL_WRITE_EDGE_KINDS = Object.freeze(['about', 'approves', 'assigned_to', 'awaits', 'blocks', 'child_of', 'cites', 'claims', 'depends_on', 'derived_from', 'dismisses', 'forked_from', 'inbox_for', 'leads', 'mentions', 'owned_by', 'proposes', 'relates_to', 'replies_to', 'requests_changes', 'resolves', 'review_by', 'step_of', 'subscribes', 'subtask_of', 'superseded_by', 'working_on'] as const);
export type CanonicalWriteEdgeKind = (typeof CANONICAL_WRITE_EDGE_KINDS)[number]; export const isCanonicalWriteEdgeKind = (k: unknown): k is CanonicalWriteEdgeKind => isS(k) && (CANONICAL_WRITE_EDGE_KINDS as readonly string[]).includes(k);
export type PutEdgeOp = { readonly PutEdge: { readonly src: string; readonly dst: Handle; readonly kind: CanonicalWriteEdgeKind } }; export function putEdge(src: string, dst: Handle, kind: CanonicalWriteEdgeKind): PutEdgeOp { return { PutEdge: { src, dst, kind } }; }
export function putRepliesToEdge(src: string, parentId: string): PutEdgeOp { return putEdge(src, `node:${parentId.trim().replace(/^node:/, '')}`, 'replies_to'); }
export type EntityKey = `node:${string}` | `row:${string}:${string}` | `edge:${string}:${string}:${Handle}`; export interface EdgeRecord { readonly src: string; readonly dst: Handle; readonly kind: string; readonly created_at: number; }
export interface NodeRecord { readonly id: string; readonly tags: readonly string[]; readonly owner: string; readonly body: JsonObject; readonly version: number; readonly updated_at: number; readonly deleted?: boolean; }
export interface TableRowRecord { readonly table: string; readonly pk: string | number; readonly fields: Readonly<Record<string, SqlScalar>>; readonly version?: number; }
export type Precondition = { readonly NodeVersion: { readonly id: string; readonly expected: number } } | { readonly EdgeExists: { readonly src: string; readonly dst: Handle; readonly kind?: string; readonly exists: boolean } } | { readonly TableVersion: { readonly table: string; readonly pk: SqlScalar; readonly expected: number } };
export type CommitOp = { readonly PutNode: { readonly id?: string; readonly tags?: readonly string[]; readonly body: JsonObject } } | { readonly PatchNode: { readonly id: string; readonly patch: JsonObject } } | { readonly DeleteNode: { readonly id: string } } | { readonly AddTags: { readonly id: string; readonly tags: readonly string[] } } | { readonly RemoveTags: { readonly id: string; readonly tags: readonly string[] } } | PutEdgeOp | { readonly DeleteEdge: { readonly src: string; readonly dst: Handle; readonly kind?: string } } | { readonly EmitEvent: { readonly kind: string; readonly target: string; readonly payload?: JsonObject } } | { readonly TablePut: { readonly table: string; readonly pk: SqlScalar; readonly values: Readonly<Record<string, SqlScalar>>; readonly silent?: boolean } } | { readonly TablePatch: { readonly table: string; readonly pk: SqlScalar; readonly fields: Readonly<Record<string, SqlScalar>>; readonly silent?: boolean } } | { readonly TableDelete: { readonly table: string; readonly pk: SqlScalar; readonly silent?: boolean } };
export type PendingStatus = 'queued' | 'inflight' | 'acked' | 'conflict' | 'failed' | 'unknown'; export type CommitErrorKind = 'precondition' | 'idempotency' | 'permission' | 'vetoed' | 'validation' | 'depth' | 'backend'; export interface OutboxAction { readonly kind: string; readonly payload: JsonObject; } export type MergePolicy = 'cas' | 'additive' | 'monotonic';
export interface OutboxEntry { readonly clientOpId: string; readonly storeId: string; readonly door: 'two-way' | 'one-way'; readonly dependsOn: readonly string[]; readonly preconditions: readonly Precondition[]; readonly ops: readonly CommitOp[]; readonly baseSnapshot: Readonly<Record<EntityKey, JsonObject>>; readonly status: PendingStatus; readonly ackSeq?: number; readonly attempts: number; readonly createdAt: number; readonly conflict?: { readonly serverVersion: number; readonly serverFields: JsonObject; readonly reason: string }; readonly error?: { readonly kind: CommitErrorKind; readonly message: string }; readonly action?: OutboxAction; readonly blobRefs?: readonly string[]; readonly mergePolicy?: MergePolicy; readonly coalesceKey?: string; readonly needsProbe?: boolean; readonly lastAttemptAt?: number; readonly quiet?: boolean; readonly label?: string; }
export type OutboxEntryExt = OutboxEntry; export interface SaveOutboxOptions { readonly promoteBlobs?: readonly string[]; readonly touch?: readonly string[]; readonly rename?: readonly [string, string]; }
export interface PersistedMeta { readonly storeId: string; readonly storeUid?: string | null; readonly storeEpoch?: string | null; readonly schemaVersion: number; readonly lastSeq: number; readonly lastTxSeq: number; readonly updatedAt: number; readonly instanceId?: string; readonly principalHash?: string; readonly lastSyncedAt?: number | null; readonly truncated?: boolean; readonly completeScopes?: readonly string[]; }
export interface PersistedMetaV2 extends PersistedMeta { readonly instanceId: string; readonly principalHash: string; readonly lastSyncedAt: number; }
export type CachedPageTier = 'primary' | 'archive'; export interface CachedPageMeta { readonly key: string; readonly scopeKey: string; readonly kind: CachedPageRecord['kind']; readonly tier: CachedPageTier; readonly bytes: number; readonly pinned: 0 | 1; readonly stale: boolean; readonly touchedAt: number; readonly fetchedAt: number; readonly storeUid: string | null; readonly schemaVersion: number; readonly asOfSeq: number; readonly etag?: string; readonly domainRev?: number; readonly revEpoch?: string; }
export interface CachedPageRecord { readonly key: string; readonly scopeKey: string; readonly kind: 'feed' | 'thread' | 'tasks' | 'snap' | 'read_cache' | 'boot_snapshot'; readonly tier?: CachedPageTier; readonly storeUid: string | null; readonly schemaVersion: number; readonly asOfSeq: number; readonly fetchedAt: number; readonly touchedAt: number; readonly bytes: number; readonly pinned?: 0 | 1; readonly stale?: boolean; readonly domain?: string; readonly etag?: string; readonly viewerScope?: string; readonly domainRev?: number; readonly viewerRev?: number; readonly revEpoch?: string; readonly depRevs?: Readonly<Record<string, number>>; readonly viewerRevs?: Readonly<Record<string, number>>; readonly payload: JsonValue; }
export interface ParsedDomainRevEtag { readonly raw: string; readonly domain: string; readonly storeUid: string; readonly viewerScope: string; readonly domainRev: number; readonly viewerRev: number; readonly qhash: string; }
export interface CachedBlobRecord { readonly id: string; readonly mime: string; readonly filename: string; readonly size: number; readonly data: Blob; readonly state: 'cached' | 'staged'; readonly pinned: 0 | 1; readonly pinRefs: readonly string[]; readonly createdAt: number; readonly touchedAt: number; }
export interface BootSnapshot { readonly viewId: string; readonly meta: PersistedMeta; readonly nodes: readonly NodeRecord[]; readonly rows: readonly TableRowRecord[]; readonly edges: readonly EdgeRecord[]; readonly truncated?: boolean; }
export interface EncodeBootSnapshotOptions { readonly rankNode?: (node: NodeRecord) => number; readonly rankRow?: (row: TableRowRecord) => number; readonly rankEdge?: (edge: EdgeRecord) => number; }
export interface PersistedCacheDump { readonly meta: PersistedMeta | null; readonly nodes: readonly NodeRecord[]; readonly rows: readonly TableRowRecord[]; readonly edges: readonly EdgeRecord[]; readonly outbox: readonly OutboxEntry[]; readonly localPersisted: Readonly<Record<string, JsonValue>>; readonly fromBootSnapshot?: boolean; }
export interface CheckpointInput { readonly meta: PersistedMeta; readonly nodes: readonly NodeRecord[]; readonly rows: readonly TableRowRecord[]; readonly edges: readonly EdgeRecord[]; readonly pinnedKeys?: Iterable<string>; readonly incremental?: boolean; readonly deletedKeys?: Iterable<string>; readonly urgent?: boolean; }
export interface StoredRecord { readonly key: string; readonly collection: string; readonly kind: 'n' | 'r' | 'e'; readonly value: NodeRecord | TableRowRecord | EdgeRecord; readonly touchedAt: number; readonly bytes: number; }
export interface IdbStorageOptions { readonly instanceId?: string; readonly principalHash: string; readonly storeId: string; readonly schemaVersion?: number; readonly maxRecords?: number; readonly maxBytes?: number; readonly openTimeoutMs?: number; readonly indexedDB?: IDBFactory | null; readonly signal?: AbortSignal; readonly onDegraded?: (reason: string) => void; readonly onPurge?: () => void; readonly scheduleIdle?: (fn: () => void) => void; readonly sliceBudgetMs?: number; readonly isInputPending?: () => boolean; readonly now?: () => number; }
export interface IdbStoreStat { readonly count: number; readonly bytes: number; } export interface IdbStorageStats { readonly records: IdbStoreStat; readonly bootSnapshots: IdbStoreStat; readonly pages: IdbStoreStat; readonly cachedBlobs: IdbStoreStat; readonly stagedBlobs: IdbStoreStat; readonly outbox: IdbStoreStat; readonly drafts: IdbStoreStat; }
export interface IdbStorage { readonly dbName: string; readonly degraded: boolean; readonly dataBytes?: number; readonly inc?: true; readonly dirty?: boolean; load(viewId?: string): Promise<PersistedCacheDump>; loadBootSnapshot(viewId: string): Promise<BootSnapshot | null>; saveBootSnapshot(snap: BootSnapshot, opts?: EncodeBootSnapshotOptions): Promise<void>; readCollection(collection: string): Promise<readonly StoredRecord[]>; saveCheckpoint(data: CheckpointInput): Promise<void>; saveOutbox(entries: readonly OutboxEntry[], opts?: SaveOutboxOptions): Promise<void>; loadOutbox(): Promise<readonly OutboxEntry[]>; getBlob(id: string): Promise<CachedBlobRecord | null>; saveLocal(key: string, value: JsonValue | undefined): Promise<void>; clearRemoteCache(includeBlobs?: boolean, includePinnedPages?: boolean): Promise<void>; stats(): Promise<IdbStorageStats>; purge(): Promise<void>; close(): void; open(): Promise<IDBDatabase | null>; runWrite(fn: (db: IDBDatabase) => Promise<void>): Promise<void>; }
export type PurgeTarget = string | { readonly instanceId: string } | null; export interface PurgeAllOptions { readonly indexedDB?: IDBFactory | null; readonly clearSession?: boolean; readonly clearLocal?: boolean; readonly localStorage?: Storage | null; readonly sessionStorage?: Storage | null; }
export interface LeaderLockOptions { readonly locks?: LockManager | null; readonly storage?: Storage | null; readonly channelName?: string; readonly leaseTtlMs?: number; readonly tabId?: string; }
export interface LeaderLock { readonly tabId: string; readonly usesWebLocks: boolean; withLock<T>(name: string, timeoutMs: number, fn: () => Promise<T>, signal?: AbortSignal): Promise<T>; tryLock<T>(name: string, timeoutMs: number, fn: () => Promise<T>, signal?: AbortSignal): Promise<{ readonly acquired: true; readonly value: T } | { readonly acquired: false }>; }

export const IDB_PREFIX = 'imp-ui-v2', MAX_BOOT_SNAPSHOT_BYTES = 524288, MAX_IDB_DATA_BYTES = 25165824, MAX_IDB_THUMB_BLOBS_BYTES = 33554432, MAX_P2_CHECKPOINT_SLICE_MS = 8, DEFAULT_LEADER_TIMEOUT_MS = 5000;
const N = null, U = undefined;
let G = globalThis, A = Array.isArray, J = JSON.stringify,
  R = 'records', B = 'boot_snapshot', L = 'local', M = 'meta', P = 'pages', BL = 'blobs', OB = 'outbox', RW: IDBTransactionMode = 'readwrite',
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
  txP = (e: IDBTransaction): Promise<void> => new Promise((t, n) => { e.oncomplete = () => t(); e.onerror = e.onabort = () => n(e.error ?? Error('abort')); }),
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
    for (let e of n) for (let n of [...e.preconditions, ...e.ops]) { let e = Object.values(n)[0]; if (isO(e)) t.add(isS(e.table) ? `row:${e.table}:${J(e.pk)}` : isS(e.src) && isS(e.dst) ? `edge:${e.src}:${isS(e.kind) ? e.kind : ''}:${e.dst}` : isS(e.id) ? 'node:' + e.id : ''); }
    t.delete(''); return t;
  },
  STORES = [[M, 'key'], [L, 'key'], [B, 'viewId'], [OB, 'order'], [R, 'key', [['c', 'collection'], ['t', 'touchedAt']]], [P, 'key', [['s', 'scopeKey'], ['t', 'touchedAt']]], [BL, 'id', [['p', 'pinned'], ['t', 'touchedAt']]], ['drafts', 'key']] as const,
  PM = 'pm:', hf = (e: number): number => (e + 1) >> 1, dm = (m: IDBObjectStore): void => { m.delete('m'); m.delete('dt'); },
  onA = (s: AbortSignal | undefined, f: () => void): void => { s?.addEventListener?.('abort', f, { once: !0 }); }, offA = (s: AbortSignal | undefined, f: () => void): void => { s?.removeEventListener?.('abort', f); },
  each = (s: IDBObjectStore, f: (v: unknown) => void, d: () => void, er = d): void => {
    let q: IDBRequest = s.openCursor?.() ?? s.getAll();
    q.onsuccess = () => { let r = q.result; A(r) ? (r.forEach(f), d()) : r ? (f(r.value), r.continue()) : d(); };
    q.onerror = er;
  },
  pgEach = (tx: IDBTransaction, f: (k: string, v: Record<string, unknown>) => void, d: () => void, rw?: boolean): void => {
    let m = os(tx, M), p = os(tx, P), pm = new Map<string, Record<string, unknown>>(),
      end = () => { if (rw) for (let k of pm.keys()) m.delete(PM + k); d(); },
      hit = (k: string, v?: Record<string, unknown>) => { f(k, (pm.get(k) ?? v)!); pm.delete(k); },
      fb = () => each(p, (v) => { if (isO(v) && isS(v.key)) hit(v.key, v); }, end, d);
    each(m, (v) => { if (isO(v) && isS(v.key) && v.key.startsWith(PM) && v.key[3] && Number.isFinite(v.bytes)) pm.set(v.key.slice(3), v); }, () => {
      let q = p.getAllKeys?.();
      if (!q) return fb();
      q.onsuccess = () => { let ks = q.result.filter(isS); ks.every((k) => pm.has(k)) ? (ks.forEach((k) => hit(k)), end()) : fb(); };
      q.onerror = d;
    }, d);
  },
  memL = new Map<string, string>(), LTO = new WeakSet<Error>(), toErr = (): Error => { let e = new DOMException('TimeoutError', 'TimeoutError'); LTO.add(e); return e; }, abErr = (): Error => new DOMException('Aborted', 'AbortError');

export function parseDomainRevEtag(raw: string | null | undefined): ParsedDomainRevEtag | null {
  let m = isS(raw) && /^(?:W\/)?("(.+):([^:]+):([^:]+):(\d+):(\d+):([^:]+)")$/s.exec(raw.trim());
  if (!m) return N;
  let [, s, d, storeUid, viewerScope, dr, vr, qhash] = m as unknown as string[], domainRev = +dr!, viewerRev = +vr!;
  return isQ(domainRev) && isQ(viewerRev)
    ? { raw: 'W/' + s!, domain: d!.replace(/(?:%[\da-f]{2})+/gi, (x) => { try { return decodeURIComponent(x); } catch { return x; } }), storeUid: storeUid!, viewerScope: viewerScope!, domainRev, viewerRev, qhash: qhash! } : N;
}
export function utf8ByteLength(s: string): number { let b = s.length; for (let i = 0; i < s.length; i++) { let c = s.charCodeAt(i); if (c > 127) b += c < 2048 ? 1 : (c & 64512) === 55296 && (s.charCodeAt(i + 1) & 64512) === 56320 ? (i++, 2) : 2; } return b; }
export function formatIdbName(principalHash: string, storeId: string, instanceId = 'default'): string { let e = instanceId.trim(), t = principalHash.trim(), n = storeId.trim(); if (!/^[\w.-]{1,64}$/.test(e) || !t || !n) throw Error('idb'); return 'imp-ui-v2:' + [e, t, n].map(encodeURIComponent).join(':'); }
export function encodeBootSnapshot(s: BootSnapshot, o?: EncodeBootSnapshotOptions): Uint8Array {
  if (!s.viewId.trim()) throw Error('viewId');
  let r = MAX_BOOT_SNAPSHOT_BYTES, a = SB ??= new Uint8Array(r), e = 8, n = !1, t = '',
    fl = () => { if (t) { e += ENC.encodeInto(t, a.subarray(e)).written; t = ''; } },
    w = (n: string, s = r) => {
      if (e + (t.length + n.length) * 3 <= s) return (t += n, 1);
      fl(); let r = ENC.encodeInto(n, a.subarray(e, s)); return r.read === n.length && (e += r.written);
    };
  if (!w(`[1,${J(s.viewId)},${J(s.meta)},`, r - 15)) throw Error('size');
  fl(); let l = e; w(s.truncated ? 'true' : 'false');
  ([rnk(s.nodes, o?.rankNode), rnk(s.rows, o?.rankRow), rnk(s.edges, o?.rankEdge)] as readonly (readonly unknown[])[]).forEach((t, s) => {
    w(',['); for (let e = 0; !n && e < t.length; e++) if (!w((e ? ',' : '') + J(t[e]), r - 8 + s * 3)) n = !0; w(s < 2 ? ']' : ']]');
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
  let e = (): void => { live.delete(fn); offA(sig, e); if (!live.size && pbc) { pbc.close(); pbc = N; } };
  onA(sig, e); return e;
};
export const getWebStorage = (k: 'local' | 'session', w: Partial<Pick<Window, 'localStorage' | 'sessionStorage'>> | null = G): Storage | null => { try { return w?.[`${k}Storage`] ?? N; } catch { return N; } };
export const getIdbFactory = (w: Partial<Pick<Window, 'indexedDB'>> | null = G): IDBFactory | null => { try { return w?.indexedDB ?? N; } catch { return N; } };
export const purgeAll = (o: PurgeAllOptions = {}): Promise<void> => wipeDbs(N, o);
export const purgeInstance = (instanceId: string, o: PurgeAllOptions = {}): Promise<void> => { let e = instanceId.trim(); return e ? wipeDbs(e, o) : Promise.resolve(); };

export function createIdbStorage(opts: IdbStorageOptions): IdbStorage {
  const nv = G.navigator, ua = nv?.userAgent ?? '',
    h = opts.schemaVersion, eo = opts.maxRecords ?? (/Mobi|Android|iP(?:hone|ad|od)/i.test(ua) || (/Macintosh/i.test(ua) && (nv?.maxTouchPoints ?? 0) > 1) ? 5e3 : 1e4), ei = opts.maxBytes ?? MAX_IDB_DATA_BYTES;
  let j = (opts.instanceId ?? 'default').trim(), w = opts.storeId, l = formatIdbName(opts.principalHash, w, j),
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
    rst = (): void => { drop(!0); n = N; c = U; s = []; d.clear(); a.clear(); rC(!1, !0); },
    k = onCrossTabPurge((e) => { if (!e || e === l || (isO(e) && e.instanceId === j)) { rst(); opts.onPurge?.(); } }),
    close = (): void => { if (!t) { t = !0; drop(!0); k(); offA(opts.signal, close); } },
    conn = (r = e): Promise<IDBDatabase | null> => f || t || r !== e ? Promise.resolve(N) : o ? Promise.resolve(o) : (p ??= (() => {
      let s = e, a = !1;
      return new Promise<IDBDatabase>((s, r) => {
        let t = !1, n = setTimeout(() => { t = !0; r(Error('timeout')); }, opts.openTimeoutMs ?? 2500), e = u!.open(l, 1);
        e.onupgradeneeded = () => { a = !0; for (let [t, keyPath, r] of STORES) if (!e.result.objectStoreNames.contains(t)) { let n = e.result.createObjectStore(t, { keyPath }); for (let [e, t] of r ?? []) n.createIndex(e, t); } };
        e.onsuccess = () => { clearTimeout(n); t ? e.result.close() : (t = !0, s(e.result)); };
        e.onerror = e.onblocked = () => { clearTimeout(n); if (!t) { t = !0; r(e.error ?? Error('blocked')); } };
      }).then((r) => {
        if (t || s !== e) { try { r.close(); } catch {} if (!t && !o && !p) void delDb(u!, l); return N; }
        if (a) { if (n) n = { ...n, truncated: !0 }; rC(!0); c = U; }
        known.add(l); o = r; r.onversionchange = () => { if (o === r) drop(); }; r.onclose = () => { if (o === r) o = p = N; }; return r;
      }, (t) => { if (s === e) { p = N; f = !0; fail(t instanceof Error ? t.message : 'idb'); } return N; });
    })()).then((n) => t || r !== e ? N : n),
    trim = (e: IDBTransaction, t: string, s: string, a?: (len: number) => number, o?: Set<string>, i?: string[], ao?: boolean): void => {
      let n = os(e, t), pg = t === P, ev: Array<{ k: string; r: number; t: number }> = [],
        add = (k: unknown, v: unknown) => {
          if (isO(v) && isS(k) && v.pinned !== 1 && (t !== BL || v.state !== 'staged') && (!ao || v.tier === 'archive') && !o?.has(k))
            ev.push({ k, r: pg ? (v.kind === 'snap' ? 2 : +(v.tier !== 'archive')) : 0, t: isN(v.touchedAt) ? v.touchedAt : 0 });
        },
        fin = () => {
          ev.sort((x, y) => x.r - y.r || x.t - y.t);
          for (let { k } of ev.slice(0, a ? Math.max(0, a(ev.length)) : ev.length)) { n.delete(k); if (pg) os(e, M).delete(PM + k); i?.push(k); }
        };
      pg ? pgEach(e, add, fin, !0) : each(n, (v) => add(isO(v) && v[s], v), fin);
    },
    write = async (i: number, p: (d: IDBDatabase, st: number) => Promise<void>, b = 'write', u?: boolean): Promise<void> => {
      let l = o && !(t || i !== e) ? o : await conn(i), d: unknown; if (!l) return;
      for (let r = 0; r < 5; r++) try {
        if (t || i !== e) return;
        if (r) {
          let p = s.length || r < 3 ? s : sortOb(await reqP(ro(l, OB).getAll())), u: string[] = [];
          if (t || i !== e) return;
          let o = l.transaction([M, R, B, P, BL], RW), d = os(o, M);
          if (r < 3) trim(o, BL, 'id', r < 2 ? hf : U);
          if (r < 4) trim(o, P, 'key', r === 2 ? hf : U, U, U, r < 2);
          if (r > 2) { os(o, B).clear(); trim(o, R, 'key', r < 4 ? hf : U, pinsOf(p), u); if (r > 3) dm(d); else { let t = d.get('m'); t.onsuccess = () => { let e = t.result; if (isO(e) && okM(e.v)) d.put({ ...e, v: { ...e.v, truncated: !0 } }); }; } }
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
    clrR = async (s: IDBDatabase, a: number, r?: boolean, ip?: boolean): Promise<void> => {
      let n = s.transaction([M, R, B, P, ...(r ? [BL] : [])], RW), ms = os(n, M);
      os(n, R).clear(); os(n, B).clear();
      ip ? (ms.clear(), os(n, P).clear()) : (dm(ms), trim(n, P, 'key'));
      if (r) trim(n, BL, 'id');
      await txP(n); if (!(t || a !== e)) { rC(!0, !0); c = U; }
    };
  opts.signal?.aborted ? close() : onA(opts.signal, close);
  let g: IdbStorage = {
    dbName: l, get degraded() { return m; }, get dataBytes() { let s = v; for (let e of a.values()) s += e.byteLength; return s; }, inc: !0, get dirty() { return !!(x || i.size); }, close, open: () => conn(e), runWrite: (n) => t ? Promise.resolve() : write(e, n),
    async load(i) {
      let p = e, g = await conn(p), o: Record<string, JsonValue> = Object.fromEntries(d),
        bs = (e: BootSnapshot, outbox: readonly OutboxEntry[]): PersistedCacheDump => ({ meta: e.meta, nodes: e.nodes, rows: e.rows, edges: e.edges, outbox, localPersisted: o, fromBootSnapshot: !0 });
      if (!g) { let e = i ? decodeBootSnapshot(a.get(i)) : N; return okSn(e, n) ? bs(e, [...s]) : unp(n, r.values(), [...s], o); }
      try {
        let m = g.transaction([M, OB, L, i ? B : R], 'readonly'),
          [l, k, y, b] = await Promise.all([reqP(os(m, M).get('m')), reqP(os(m, OB).getAll()), reqP(os(m, L).getAll()), i ? reqP(os(m, B).get(i)) : reqP(os(m, R).getAll())]);
        if (t || p !== e) return unp(N, [], [], {});
        let f = sortOb(k); o = {}; d.clear(); s = f;
        for (let e of y) if (isO(e) && isS(e.key) && !BAD.has(e.key) && 'value' in e) d.set(e.key, o[e.key] = e.value as JsonValue);
        let r = isO(l) && okM(l.v) ? { ...l.v, storeUid: l.v.storeUid ?? N } : N; c = isO(l) ? l.w : U;
        if (r && (!(h === U || r.schemaVersion === h) || r.storeId !== w)) { await clrR(g, p); if (t || p !== e) return unp(N, [], [], {}); n = N; a.clear(); return unp(N, [], f, o); }
        n = r; if (!i) { rS(b as unknown[]); return unp(r, b as unknown[], f, o); }
        let u = isO(b) ? decodeBootSnapshot(b.b) : N; if (okSn(u, r)) return bs(u, f);
        if (b && !u) try { os(g.transaction(B, RW), B).delete(i); } catch {}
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
      await write(r, (t) => { let e = t.transaction(B, RW); os(e, B).put({ viewId: n.viewId, b, touchedAt: s }); trim(e, B, 'viewId', (e) => e - 5); return txP(e); });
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
            let e = !b ? r.get(t) : U, n = e?.value === s ? '' : J(s), a = n ? utf8ByteLength(t) + utf8ByteLength(n) : e!.bytes;
            if (e && (!n || (e.bytes === a && J(e.value) === n))) { r.set(t, { ...e, value: s, touchedAt }); i.delete(t); }
            else i.set(t, { key: t, collection, kind, value: s, touchedAt, bytes: a });
          };
        if (!b) { i.clear(); for (let e of r.keys()) i.set(e, 0); }
        for (let e of o.deletedKeys ?? []) if (e) i.set(e, 0);
        for (let c of o.nodes) { if (yl && (await yl(), st())) return; c.deleted ? i.set('node:' + c.id, 0) : l('node:' + c.id, 'nodes', 'n', c, c.updated_at); }
        for (let c of o.rows) { if (yl && (await yl(), st())) return; l(`row:${c.table}:${J(c.pk)}`, 'table:' + c.table, 'r', c, m.updatedAt); }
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
            e.sort((e, t) => (e.touchedAt ?? 0) - (t.touchedAt ?? 0));
            for (let n = 0, t = u > 3 ? e.length : u > 2 ? hf(e.length) : 0; n < e.length && (n < t || f > eo || g > eb); n++) { let t = e[n]!; et = !0; l.delete(t.key); if (r.has(t.key)) p.add(t.key); f--; g -= t.bytes; }
          }
          let h = !1, en = rid(), d: PersistedMeta | null = u > 3 ? N : { ...m, storeId: w, storeUid: es, schemaVersion: ea, instanceId: j, principalHash: opts.principalHash, ...((et || (b && n?.truncated && m.truncated === U)) && { truncated: !0 }) };
          if (er) {
            let n = er.transaction(z ? [M, R, B] : [M, R], RW), a = os(n, M), s = os(n, R), o = a.get('m');
            o.onsuccess = () => {
              h = !y || (isO(o.result) ? o.result.w : U) !== c;
              if (h && b && d) d = { ...d, truncated: !0 };
              d ? a.put({ key: 'm', v: d, w: en }) : dm(a);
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
        let c = i.size > 0, e = s.transaction(c ? [OB, BL] : OB, RW), t = os(e, OB), l = (n: readonly OutboxEntry[]) => {
          t.clear(); n.forEach((entry, order) => t.put({ order, entry })); if (!c) return;
          let s = new Map<string, string[]>(), a = os(e, BL); for (let e of n) if (e.status !== 'acked') for (let t of e.blobRefs ?? []) s.set(t, [...(s.get(t) ?? []), 'op:' + e.clientOpId]);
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
      }, OB, !0); } catch (e) { if (s === r) s = l; throw e; }
    },
    async loadOutbox() { let r = e, a = await conn(r); if (!a) return [...s]; try { let n = sortOb(await reqP(ro(a, OB).getAll())); return t || r !== e ? [] : (s = n, [...n]); } catch { return [...s]; } },
    async getBlob(a) { let r = e, s = await conn(r); if (!s) return N; let n = await reqP(ro(s, BL).get(a)).catch(() => N); return !(t || r !== e) && isO(n) && isS(n.id) ? n as unknown as CachedBlobRecord : N; },
    async saveLocal(n, r) { if (t || BAD.has(n)) return; let s = e; r === U ? d.delete(n) : d.set(n, r!); await write(s, (s) => { let e = s.transaction(L, RW), t = os(e, L); r === U ? t.delete(n) : t.put({ key: n, value: r }); return txP(e); }); },
    clearRemoteCache(o, ip) { wY(!0); let r = e, s = async () => { if (r !== e) return; n = N; c = U; a.clear(); rC(!1, !0); let s = await conn(r); if (s && !(t || r !== e)) await clrR(s, r, o, ip).catch(() => {}); }; return b = b.then(s, s); },
    async stats() {
      type MS = { count: number; bytes: number };
      let c = e, o = (): MS => ({ count: 0, bytes: 0 }), mk = () => ({ records: o(), bootSnapshots: o(), pages: o(), cachedBlobs: o(), stagedBlobs: o(), outbox: o(), drafts: o() }),
        l = (e: unknown) => { try { return utf8ByteLength(J(e)); } catch { return 0; } }, i = (e: MS, t: unknown) => { e.count++; e.bytes += isN(t) ? t : 0; },
        n = mk(), d = await conn(c);
      if (t || c !== e) return n;
      if (!d) { for (let e of r.values()) i(n.records, e.bytes); for (let e of a.values()) i(n.bootSnapshots, e.byteLength); for (let e of s) i(n.outbox, l(e)); return n; }
      let u = [R, B, P, BL, OB, 'drafts'], p = d.transaction([M, ...u], 'readonly'), bs: Array<MS | null> = [n.records, n.bootSnapshots, n.pages, N, n.outbox, n.drafts];
      await Promise.all(u.map((k, r) => new Promise<void>((z) => {
        let b = bs[r], f = (v: unknown) => r > 3 ? i(b!, l(v)) : isO(v) && i(b ?? (v.pinned === 1 || v.state === 'staged' ? n.stagedBlobs : n.cachedBlobs), r === 1 ? ArrayBuffer.isView(v.b) && v.b.byteLength : b ? v.bytes : v.size);
        r === 2 ? pgEach(p, (_, v) => f(v), z) : each(os(p, k), f, z);
      }))).catch(() => {});
      return t || c !== e ? mk() : n;
    },
    async purge() { rst(); known.delete(l); fire(l, !0); if (u) await delDb(u, l); },
  };
  return g;
}
export function createLeaderLock(o: LeaderLockOptions = {}): LeaderLock {
  let u = o.tabId ?? rid(), l = Math.max(60, o.leaseTtlMs ?? 4e3), r = o.locks === U ? G.navigator?.locks ?? N : o.locks, e = gSt('local', o.storage),
    get = (n: string): [string, number] | null => { try { let t: unknown = JSON.parse((e ? e.getItem(n) : memL.get(n)) ?? ''); return A(t) && isS(t[0]) && isN(t[1]) ? [t[0], t[1]] : N; } catch { return N; } },
    set = (n: string, r: [string, number] | null): void => { let t = r ? J(r) : N; try { if (e) { t ? e.setItem(n, t) : e.removeItem(n); return; } } catch { e = N; } t ? memL.set(n, t) : memL.delete(n); },
    withLock = async <T>(a: string, p = DEFAULT_LEADER_TIMEOUT_MS, c: () => Promise<T>, t?: AbortSignal): Promise<T> => {
      let ck = () => { if (t?.aborted) throw abErr(); }; ck();
      let e = a.startsWith('imp-ui-v2:lock:') ? a : 'imp-ui-v2:lock:' + a, i = Math.max(0, p);
      if (r) {
        if (!i) return r.request(e, { mode: 'exclusive', ifAvailable: !0 }, (e) => { if (!e) throw toErr(); ck(); return c(); });
        let s = new AbortController(), o = !1, n = !1, l = setTimeout(() => { if (!n) { o = !0; s.abort(); } }, i), a = (): void => { if (!n) s.abort(); };
        onA(t, a);
        try { return await r.request(e, { mode: 'exclusive', signal: s.signal }, () => { n = !0; clearTimeout(l); offA(t, a); ck(); return c(); }); }
        catch (e) { throw !n && o ? toErr() : !n && t?.aborted ? abErr() : e; }
        finally { clearTimeout(l); offA(t, a); }
      }
      let s = `${u}:${rid()}`, d = Date.now() + i, n = mkBc(o.channelName ?? e);
      try {
        for (;;) {
          ck();
          let r = Date.now(), a = get(e);
          if (!a || a[1] <= r) { set(e, [s, r + l]); if (get(e)?.[0] === s) break; }
          if (d <= r) throw toErr();
          await new Promise<void>((i) => {
            let s = (): void => { clearTimeout(o); offA(t, s); if (n) n.onmessage = N; i(); }, o = setTimeout(s, Math.min(d - r, a ? Math.max(10, a[1] - r) : 20, 50));
            onA(t, s); if (n) n.onmessage = (t) => { if (t.data === e) s(); };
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
