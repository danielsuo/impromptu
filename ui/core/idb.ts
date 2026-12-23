// Partitioned IndexedDB storage, <=512 KiB CRC32 boot_snapshot, <=100ms purgeAll, and 5s leader lock (ui/SPEC.md §4.4).

export type JsonValue = string | number | boolean | null | readonly JsonValue[] | { readonly [k: string]: JsonValue };
export type JsonObject = { readonly [k: string]: JsonValue };
export type SqlScalar = string | number | boolean | null;
export type Handle = `${'human' | 'agent' | 'role' | 'node'}:${string}`;
export const CANONICAL_WRITE_EDGE_KINDS = Object.freeze(['about', 'approves', 'assigned_to', 'awaits', 'blocks', 'child_of', 'cites', 'claims', 'depends_on', 'derived_from', 'dismisses', 'forked_from', 'inbox_for', 'leads', 'mentions', 'proposes', 'relates_to', 'replies_to', 'requests_changes', 'review_by', 'step_of', 'subscribes', 'subtask_of', 'superseded_by', 'working_on'] as const);
export type CanonicalWriteEdgeKind = (typeof CANONICAL_WRITE_EDGE_KINDS)[number];
const CANONICAL_WRITE_EDGE_SET: ReadonlySet<string> = new Set<string>(CANONICAL_WRITE_EDGE_KINDS);
export const isCanonicalWriteEdgeKind = (kind: unknown): kind is CanonicalWriteEdgeKind => typeof kind === 'string' && CANONICAL_WRITE_EDGE_SET.has(kind);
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
export type PendingStatus = 'queued' | 'inflight' | 'acked' | 'conflict' | 'failed' | 'unknown';
export type CommitErrorKind = 'precondition' | 'idempotency' | 'permission' | 'vetoed' | 'validation' | 'depth' | 'backend';
export interface OutboxAction { readonly kind: string; readonly payload: JsonObject; }
export type MergePolicy = 'cas' | 'additive' | 'monotonic';
export interface OutboxEntry {
  readonly clientOpId: string; readonly storeId: string; readonly door: 'two-way' | 'one-way'; readonly dependsOn: readonly string[];
  readonly preconditions: readonly Precondition[]; readonly ops: readonly CommitOp[]; readonly baseSnapshot: Readonly<Record<EntityKey, JsonObject>>;
  readonly status: PendingStatus; readonly ackSeq?: number; readonly attempts: number; readonly createdAt: number;
  readonly conflict?: { readonly serverVersion: number; readonly serverFields: JsonObject; readonly reason: string };
  readonly error?: { readonly kind: CommitErrorKind; readonly message: string };
  readonly action?: OutboxAction; readonly blobRefs?: readonly string[]; readonly mergePolicy?: MergePolicy; readonly coalesceKey?: string;
  readonly needsProbe?: boolean; readonly lastAttemptAt?: number; readonly quiet?: boolean; readonly label?: string;
}
export type OutboxEntryExt = OutboxEntry;
export interface SaveOutboxOptions { readonly promoteBlobs?: readonly string[]; }
export interface PersistedMeta { readonly storeId: string; readonly storeUid?: string | null; readonly storeEpoch?: string | null; readonly schemaVersion: number; readonly lastSeq: number; readonly lastTxSeq: number; readonly updatedAt: number; readonly instanceId?: string; readonly principalHash?: string; readonly lastSyncedAt?: number | null; }
export interface PersistedMetaV2 extends PersistedMeta { readonly instanceId: string; readonly principalHash: string; readonly lastSyncedAt: number; }
export interface CachedPageRecord { readonly key: string; readonly scopeKey: string; readonly kind: 'feed' | 'thread' | 'tasks' | 'snap'; readonly storeUid: string | null; readonly schemaVersion: number; readonly asOfSeq: number; readonly fetchedAt: number; readonly touchedAt: number; readonly bytes: number; readonly pinned?: 0 | 1; readonly stale?: boolean; readonly payload: JsonValue; }
export interface CachedBlobRecord { readonly id: string; readonly mime: string; readonly filename: string; readonly size: number; readonly data: Blob; readonly state: 'cached' | 'staged'; readonly pinned: 0 | 1; readonly pinRefs: readonly string[]; readonly createdAt: number; readonly touchedAt: number; }
export interface BootSnapshot { readonly viewId: string; readonly meta: PersistedMeta; readonly nodes: readonly NodeRecord[]; readonly rows: readonly TableRowRecord[]; readonly edges: readonly EdgeRecord[]; readonly truncated?: boolean; }
export interface PersistedCacheDump { readonly meta: PersistedMeta | null; readonly nodes: readonly NodeRecord[]; readonly rows: readonly TableRowRecord[]; readonly edges: readonly EdgeRecord[]; readonly outbox: readonly OutboxEntry[]; readonly localPersisted: Readonly<Record<string, JsonValue>>; readonly fromBootSnapshot?: boolean; }
export interface CheckpointInput { readonly meta: PersistedMeta; readonly nodes: readonly NodeRecord[]; readonly rows: readonly TableRowRecord[]; readonly edges: readonly EdgeRecord[]; readonly pinnedKeys?: Iterable<string>; }
export interface StoredRecord { readonly key: string; readonly collection: string; readonly kind: 'n' | 'r' | 'e'; readonly value: NodeRecord | TableRowRecord | EdgeRecord; readonly touchedAt: number; readonly bytes: number; }
export interface IdbStorageOptions { readonly instanceId?: string; readonly principalHash: string; readonly storeId: string; readonly schemaVersion?: number; readonly maxRecords?: number; readonly maxBytes?: number; readonly openTimeoutMs?: number; readonly indexedDB?: IDBFactory | null; readonly signal?: AbortSignal; readonly onDegraded?: (reason: string) => void; readonly onPurge?: () => void; }
export interface IdbStoreStat { readonly count: number; readonly bytes: number; } export interface IdbStorageStats { readonly records: IdbStoreStat; readonly bootSnapshots: IdbStoreStat; readonly pages: IdbStoreStat; readonly cachedBlobs: IdbStoreStat; readonly stagedBlobs: IdbStoreStat; readonly outbox: IdbStoreStat; readonly drafts: IdbStoreStat; }
export interface IdbStorage { readonly dbName: string; readonly degraded: boolean; load(viewId?: string): Promise<PersistedCacheDump>; loadBootSnapshot(viewId: string): Promise<BootSnapshot | null>; saveBootSnapshot(snap: BootSnapshot): Promise<void>; readCollection(collection: string): Promise<readonly StoredRecord[]>; saveCheckpoint(data: CheckpointInput): Promise<void>;
  saveOutbox(entries: readonly OutboxEntry[], opts?: SaveOutboxOptions): Promise<void>; loadOutbox(): Promise<readonly OutboxEntry[]>; getBlob(id: string): Promise<CachedBlobRecord | null>; saveLocal(key: string, value: JsonValue | undefined): Promise<void>; clearRemoteCache(includeBlobs?: boolean): Promise<void>; stats(): Promise<IdbStorageStats>; purge(): Promise<void>; close(): void; open(): Promise<IDBDatabase | null>; runWrite(fn: (db: IDBDatabase) => Promise<void>): Promise<void>; }
export type PurgeTarget = string | { readonly instanceId: string } | null;
export interface PurgeAllOptions { readonly indexedDB?: IDBFactory | null; readonly clearSession?: boolean; readonly clearLocal?: boolean; readonly localStorage?: Storage | null; readonly sessionStorage?: Storage | null; }
export interface LeaderLockOptions { readonly locks?: LockManager | null; readonly storage?: Storage | null; readonly channelName?: string; readonly leaseTtlMs?: number; readonly tabId?: string; }
export interface LeaderLock { readonly tabId: string; readonly usesWebLocks: boolean;
  withLock<T>(name: string, timeoutMs: number, fn: () => Promise<T>, signal?: AbortSignal): Promise<T>;
  tryLock<T>(name: string, timeoutMs: number, fn: () => Promise<T>, signal?: AbortSignal): Promise<{ readonly acquired: true; readonly value: T } | { readonly acquired: false }>; }

export const IDB_PREFIX = 'imp-ui-v2', MAX_BOOT_SNAPSHOT_BYTES = 524_288, DEFAULT_LEADER_TIMEOUT_MS = 5_000;
const N = null, U = undefined;
let G = globalThis, A = Array.isArray, J = JSON, O = Object, Pr = Promise, ST = setTimeout, CT = clearTimeout, mx = Math.max, mn = Math.min,
  P = IDB_PREFIX + ':', LP = P + 'lock:', LG = 'imp-ui-v1:', E = encodeURIComponent, IN = /^[A-Za-z0-9._-]{1,64}$/,
  M = 'meta', R = 'records', B = 'boot_snapshot', OB = 'outbox', L = 'local', PG = 'pages', BL = 'blobs',
  RO: IDBTransactionMode = 'readonly', RW: IDBTransactionMode = 'readwrite',
  ENC = new TextEncoder(), DEC = new TextDecoder(), BAD = new Set(['__proto__', 'constructor', 'prototype']),
  CRC = new Uint32Array(256).map((_, i) => { let c = i; for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1; return c >>> 0; }),
  crc = (b: Uint8Array): number => { let c = -1; for (let i = 0; i < b.length; i++) c = CRC[(c ^ b[i]!) & 255]! ^ (c >>> 8); return (c ^ -1) >>> 0; },
  isO = (v: unknown): v is Record<string, unknown> => !!v && typeof v === 'object' && !A(v),
  isS = (v: unknown): v is string => typeof v === 'string', isN = (v: unknown): v is number => typeof v === 'number',
  isQ = (v: unknown): v is number => isN(v) && Number.isSafeInteger(v) && v >= 0,
  byT = (a: { touchedAt?: number }, b: { touchedAt?: number }): number => (a.touchedAt ?? 0) - (b.touchedAt ?? 0),
  gSt = (k: 'localStorage' | 'sessionStorage', v?: Storage | null): Storage | null => v !== U ? v : (() => { try { return G[k] ?? N; } catch { return N; } })(),
  on = (t: EventTarget | undefined, e: string, f: () => void): void => t?.addEventListener?.(e, f, { once: !0 }),
  off = (t: EventTarget | undefined, e: string, f: () => void): void => t?.removeEventListener?.(e, f),
  mkBc = (n: string): BroadcastChannel | null => { try { return typeof BroadcastChannel === 'function' ? new BroadcastChannel(n) : N; } catch { return N; } },
  rid = (): string => G.crypto?.randomUUID?.() ?? Date.now().toString(36) + Math.random().toString(36).slice(2),
  okN = (v: unknown): v is NodeRecord => isO(v) && isS(v.id) && A(v.tags) && isS(v.owner) && isO(v.body) && isQ(v.version) && isN(v.updated_at),
  okR = (v: unknown): v is TableRowRecord => isO(v) && isS(v.table) && (isS(v.pk) || isN(v.pk)) && isO(v.fields),
  okE = (v: unknown): v is EdgeRecord => isO(v) && isS(v.src) && isS(v.dst) && isS(v.kind) && isN(v.created_at),
  okM = (v: unknown): v is PersistedMeta => isO(v) && isS(v.storeId) && (v.storeUid == N || isS(v.storeUid)) && isQ(v.schemaVersion) && isQ(v.lastSeq) && isQ(v.lastTxSeq) && isN(v.updatedAt),
  okOb = (x: unknown): x is { order: number; entry: OutboxEntry } => { let e = isO(x) && isQ(x.order) && x.entry; return isO(e) && isS(e.clientOpId) && A(e.ops) && A(e.preconditions) && (e.action === U || (isO(e.action) && isS(e.action.kind) && isO(e.action.payload))) && (e.blobRefs === U || (A(e.blobRefs) && e.blobRefs.every(isS))); },
  sortOb = (xs: unknown[]): OutboxEntry[] => xs.filter(okOb).sort((a, b) => a.order - b.order).map((x) => x.entry),
  okRec = (x: unknown): x is StoredRecord => isO(x) && isS(x.key) && ((x.kind === 'n' && okN(x.value)) || (x.kind === 'r' && okR(x.value)) || (x.kind === 'e' && okE(x.value))),
  os = (t: IDBTransaction, n: string): IDBObjectStore => t.objectStore(n),
  ro = (d: IDBDatabase, n: string): IDBObjectStore => os(d.transaction(n, RO), n),
  reqP = <T>(r: IDBRequest<T>): Promise<T> => new Pr((ok, no) => { r.onsuccess = () => ok(r.result); r.onerror = () => no(r.error); }),
  txP = (t: IDBTransaction): Promise<void> => new Pr((ok, no) => { t.oncomplete = () => ok(); t.onerror = t.onabort = () => no(t.error ?? new Error('abort')); }),
  delDb = (idb: IDBFactory, n: string): Promise<void> => new Pr((ok) => { let t = ST(ok, 60), f = (): void => { CT(t); ok(); }; try { let r = idb.deleteDatabase(n); r.onsuccess = r.onerror = f; r.onblocked = () => ST(f, 20); } catch { f(); } }),
  pack = (s: BootSnapshot, m: number, tr: boolean): Uint8Array => {
    let n = mn(m, s.nodes.length), r = mn(m - n, s.rows.length), b = ENC.encode(J.stringify([1, s.viewId, s.meta, tr, s.nodes.slice(0, n), s.rows.slice(0, r), s.edges.slice(0, m - n - r)])), u = new Uint8Array(8 + b.length), dv = new DataView(u.buffer);
    dv.setUint32(0, 0x31504d49, !0); dv.setUint32(4, crc(b), !0); u.set(b, 8); return u;
  },
  known = new Set<string>(), live = new Set<(t: PurgeTarget) => void>(), pbc: BroadcastChannel | null = N,
  fire = (t: PurgeTarget, send: boolean): void => { for (let f of [...live]) try { f(t); } catch {} if (send) try { let c = pbc ?? mkBc(P + 'purge'); c?.postMessage(t); if (c !== pbc) c?.close(); } catch {} },
  rmK = (s: Storage | null, ok: (k: string) => boolean): void => { try { for (let i = (s?.length ?? 0) - 1; i >= 0; i--) { let k = s!.key(i); if (k && ok(k)) s!.removeItem(k); } } catch {} },
  wipeDbs = async (i: string | null, o: PurgeAllOptions): Promise<void> => {
    let dp = i ? `${P}${E(i)}:` : P, wp = 'imp.wb.v2:' + (i ? i + ':' : ''), lp = i ? `${LP}${E(i)}:` : P,
      ls = gSt('localStorage', o.localStorage), ss = gSt('sessionStorage', o.sessionStorage),
      ns = new Set<string>(i ? ['impromptu-workbench-v1', 'imp-wb-v2:' + i] : []),
      mt = (n: string): boolean => n.startsWith(dp) || n.startsWith(LG),
      km = (k: string): boolean => k.startsWith(wp) || k.startsWith(lp) || (i ? k === 'imp:theme:' + i : k.startsWith(LG));
    fire(i ? { instanceId: i } : N, !0);
    if (i) try { for (let n of J.parse(ls?.getItem(wp + 'dbs') ?? '[]')) if (isS(n) && mt(n)) ns.add(n); } catch {}
    if (o.clearSession !== !1) i ? rmK(ss, km) : (() => { try { ss?.clear(); } catch {} })();
    if (o.clearLocal !== !1) rmK(ls, km);
    for (let n of [...known]) if (mt(n)) { ns.add(n); known.delete(n); }
    let idb = o.indexedDB === U ? G.indexedDB : o.indexedDB; if (!idb) return;
    try { for (let d of await Pr.race([idb.databases?.() ?? [], new Pr<never[]>((r) => ST(() => r([]), 30))])) if (d.name && mt(d.name)) ns.add(d.name); } catch {}
    await Pr.all([...ns].map((n) => delDb(idb, n)));
  },
  rk = (t: string, pk: unknown) => `row:${t}:${J.stringify(pk)}`, ek = (s: string, k: unknown, d: string) => `edge:${s}:${isS(k) ? k : ''}:${d}`,
  pinsOf = (ob: readonly OutboxEntry[], ex?: Iterable<string>): Set<string> => {
    let s = new Set<string>(ex);
    for (let e of ob) for (let it of [...e.preconditions, ...e.ops]) { let v = O.values(it)[0]; if (isO(v)) s.add(isS(v.table) ? rk(v.table, v.pk) : isS(v.src) && isS(v.dst) ? ek(v.src, v.kind, v.dst) : isS(v.id) ? 'node:' + v.id : ''); }
    s.delete(''); return s;
  },
  STORES = [[M, 'key'], [L, 'key'], [B, 'viewId'], [OB, 'order'], [R, 'key', [['c', 'collection'], ['t', 'touchedAt']]], [PG, 'key', [['s', 'scopeKey'], ['t', 'touchedAt']]], [BL, 'id', [['p', 'pinned'], ['t', 'touchedAt']]], ['drafts', 'key']] as const,
  memL = new Map<string, string>(), LTO = new WeakSet<Error>(),
  abErr = (): Error => new DOMException('Aborted', 'AbortError'),
  toErr = (): Error => { let e = O.assign(new Error('Leader lock timeout'), { name: 'TimeoutError' }); LTO.add(e); return e; };

export function formatIdbName(principalHash: string, storeId: string, instanceId = 'default'): string {
  let i = instanceId.trim(), p = principalHash.trim(), s = storeId.trim();
  if (!IN.test(i) || !p || !s) throw new Error('Invalid IDB scope');
  return `${P}${E(i)}:${E(p)}:${E(s)}`;
}
export function encodeBootSnapshot(s: BootSnapshot): Uint8Array {
  if (!s.viewId.trim()) throw new Error('Invalid viewId');
  let hi = s.nodes.length + s.rows.length + s.edges.length, u = pack(s, hi, !!s.truncated), mx = MAX_BOOT_SNAPSHOT_BYTES;
  if (u.byteLength <= mx) return u;
  if ((u = pack(s, 0, !0)).byteLength > mx) throw new Error('Oversize header');
  for (let lo = 1; lo <= hi;) { let m = (lo + hi) >> 1, c = pack(s, m, !0); c.byteLength <= mx ? (u = c, lo = m + 1) : hi = m - 1; }
  return u;
}
export function decodeBootSnapshot(raw: unknown): BootSnapshot | null {
  let u = ArrayBuffer.isView(raw) ? new Uint8Array(raw.buffer, raw.byteOffset, raw.byteLength) : raw instanceof ArrayBuffer ? new Uint8Array(raw) : N;
  if (!u || u.byteLength < 10 || u.byteLength > MAX_BOOT_SNAPSHOT_BYTES) return N;
  let dv = new DataView(u.buffer, u.byteOffset, u.byteLength), b = u.subarray(8);
  if (dv.getUint32(0, !0) !== 0x31504d49 || dv.getUint32(4, !0) !== crc(b)) return N;
  try {
    let a: unknown = J.parse(DEC.decode(b));
    return A(a) && a[0] === 1 && isS(a[1]) && a[1].trim() && okM(a[2]) && A(a[4]) && A(a[5]) && A(a[6]) && a[4].every(okN) && a[5].every(okR) && a[6].every(okE)
      ? { viewId: a[1], meta: a[2], truncated: !!a[3], nodes: a[4], rows: a[5], edges: a[6] } : N;
  } catch { return N; }
}
export const onCrossTabPurge = (fn: (target: PurgeTarget) => void, sig?: AbortSignal): (() => void) => {
  if (sig?.aborted) return () => {};
  if (!pbc && (pbc = mkBc(P + 'purge'))) {
    pbc.onmessage = (e) => { let d: unknown = e.data; if (d === N || isS(d) || (isO(d) && isS(d.instanceId))) fire(d as PurgeTarget, !1); };
    (pbc as { unref?(): void }).unref?.();
  }
  live.add(fn);
  let rm = (): void => { live.delete(fn); off(sig, 'abort', rm); if (!live.size && pbc) { pbc.close(); pbc = N; } };
  on(sig, 'abort', rm); return rm;
};
export const purgeAll = (o: PurgeAllOptions = {}): Promise<void> => wipeDbs(N, o);
export const purgeInstance = (instanceId: string, o: PurgeAllOptions = {}): Promise<void> => { let i = instanceId.trim(); return i ? wipeDbs(i, o) : Pr.resolve(); };

export function createIdbStorage(opts: IdbStorageOptions): IdbStorage {
  let iid = (opts.instanceId ?? 'default').trim(), sid = opts.storeId, dbName = formatIdbName(opts.principalHash, sid, iid),
    wSv = opts.schemaVersion, maxR = opts.maxRecords ?? 1e4, maxB = opts.maxBytes ?? 26_214_400,
    idb = opts.indexedDB === U ? G.indexedDB ?? N : opts.indexedDB,
    db: IDBDatabase | null = N, op: Promise<IDBDatabase | null> | null = N, cl = !1, deg = !idb, ep = 0,
    mm: PersistedMeta | null = N, mo: readonly OutboxEntry[] = [],
    mr = new Map<string, StoredRecord>(), ml = new Map<string, JsonValue>(), ms = new Map<string, Uint8Array>(),
    dead = (my: number): boolean => cl || my !== ep,
    has = (d: IDBDatabase, n: string): boolean => d.objectStoreNames.contains(n),
    drop = (f?: boolean): void => { if (f) ep++; op = N; let d = db; db = N; try { d?.close(); } catch {} },
    wipe = (): void => { mm = N; mo = []; mr.clear(); ml.clear(); ms.clear(); },
    fail = (w: string): void => { if (!deg) { deg = !0; opts.onDegraded?.(w); } },
    unsub = onCrossTabPurge((t) => { if (!t || t === dbName || (isO(t) && t.instanceId === iid)) { drop(!0); wipe(); opts.onPurge?.(); } }),
    close = (): void => { if (!cl) { cl = !0; drop(!0); unsub(); off(opts.signal, 'abort', close); } },
    conn = (my = ep): Promise<IDBDatabase | null> => deg || !idb || dead(my) ? Pr.resolve(N) : db ? Pr.resolve(db) : (op ??= (() => {
      let g = ep;
      return new Pr<IDBDatabase>((ok, no) => {
        let dn = !1, t = ST(() => { dn = !0; no(new Error('timeout')); }, opts.openTimeoutMs ?? 2500), r = idb.open(dbName, 1);
        r.onupgradeneeded = () => { for (let [n, keyPath, ix] of STORES) if (!has(r.result, n)) { let s = r.result.createObjectStore(n, { keyPath }); for (let [a, b] of ix ?? []) s.createIndex(a, b); } };
        r.onsuccess = () => { CT(t); dn ? r.result.close() : (dn = !0, ok(r.result)); };
        r.onerror = r.onblocked = () => { CT(t); if (!dn) { dn = !0; no(r.error ?? new Error('blocked')); } };
      }).then((d) => {
        if (dead(g)) { try { d.close(); } catch {} if (!cl && !db && !op) void delDb(idb, dbName); return N; }
        known.add(dbName); db = d; d.onversionchange = () => { if (db === d) drop(); }; d.onclose = () => { if (db === d) db = op = N; }; return d;
      }, (e) => { if (g === ep) { op = N; fail(e instanceof Error ? e.message : 'idb'); } return N; });
    })()).then((d) => dead(my) ? N : d),
    trim = (tx: IDBTransaction, n: string, kp: string, keep: (len: number) => number, sl?: boolean, skip?: Set<string>): void => {
      let s = os(tx, n), q = s.getAll();
      q.onsuccess = () => {
        let xs = (q.result.filter((x) => isO(x) && x.pinned !== 1 && !skip?.has(x[kp] as string)) as Array<Record<string, unknown> & { touchedAt?: number }>).sort((a, b) => (sl ? +(a.kind === 'snap') - +(b.kind === 'snap') : 0) || byT(a, b));
        for (let x of xs.slice(0, mx(0, keep(xs.length)))) { let k = x[kp] as string; s.delete(k); if (n === R) mr.delete(k); }
      };
    },
    half = (n: number): number => Math.ceil(n / 2), allN = (n: number): number => n,
    write = async (my: number, fn: (d: IDBDatabase, st: number) => Promise<void>, w = 'write', strict?: boolean): Promise<void> => {
      let d = db && (!deg || strict) && !dead(my) ? db : await conn(my), le: unknown; if (!d) return;
      for (let st = 0; st < 5; st++) try {
        if (dead(my)) return;
        if (st) {
          let ob = mo.length || st < 3 ? mo : sortOb(await reqP(ro(d, OB).getAll()));
          if (dead(my)) return;
          let tx = d.transaction([M, R, B, PG, BL].filter((n) => has(d, n)), RW);
          if (st < 3 && has(d, BL)) trim(tx, BL, 'id', st < 2 ? half : allN);
          if ((st === 2 || st === 3) && has(d, PG)) trim(tx, PG, 'key', st < 3 ? half : allN, !0);
          if (st > 2) { os(tx, B).clear(); ms.clear(); trim(tx, R, 'key', st < 4 ? half : allN, !1, pinsOf(ob)); if (st > 3) { os(tx, M).clear(); mm = N; } }
          await txP(tx); if (dead(my)) return;
        }
        return await fn(d, st);
      } catch (e) { if (dead(my)) return; le = e; if (!(e instanceof Error && /Quota/i.test(e.name))) { fail(w); if (strict) throw e; return; } }
      fail('QuotaExceededError'); if (strict) throw le;
    },
    okSv = (v: number): boolean => wSv === U || v === wSv,
    okSn = (s: BootSnapshot | null, m: PersistedMeta | null): s is BootSnapshot => !!s && s.meta.storeId === sid && okSv(s.meta.schemaVersion) && (!m || (s.meta.schemaVersion === m.schemaVersion && (s.meta.storeUid ?? N) === (m.storeUid ?? N) && s.meta.lastSeq >= m.lastSeq)),
    unp = (meta: PersistedMeta | null, list: Iterable<unknown>, outbox: readonly OutboxEntry[], localPersisted: Record<string, JsonValue>): PersistedCacheDump => {
      let nodes: NodeRecord[] = [], rows: TableRowRecord[] = [], edges: EdgeRecord[] = [];
      for (let x of list) if (okRec(x)) (x.kind === 'n' ? nodes : x.kind === 'r' ? rows : edges).push(x.value as never);
      return { meta, nodes, rows, edges, outbox, localPersisted };
    },
    clrR = (d: IDBDatabase, bl?: boolean): Promise<void> => {
      let tx = d.transaction([M, R, B, PG, ...(bl ? [BL] : [])].filter((n) => has(d, n)), RW);
      for (let n of [M, R, B]) os(tx, n).clear();
      if (has(d, PG)) trim(tx, PG, 'key', allN); if (bl && has(d, BL)) trim(tx, BL, 'id', allN);
      return txP(tx);
    },
    snDump = (s: BootSnapshot, outbox: readonly OutboxEntry[], localPersisted: Record<string, JsonValue>): PersistedCacheDump => ({ meta: s.meta, nodes: s.nodes, rows: s.rows, edges: s.edges, outbox, localPersisted, fromBootSnapshot: !0 });
  opts.signal?.aborted ? close() : on(opts.signal, 'abort', close);
  return {
    dbName, get degraded() { return deg; }, close, open: () => conn(ep), runWrite: (fn) => cl ? Pr.resolve() : write(ep, fn),
    async load(vId) {
      let my = ep, d = await conn(my), loc: Record<string, JsonValue> = O.fromEntries(ml);
      if (!d) { let s = vId ? decodeBootSnapshot(ms.get(vId)) : N; return okSn(s, mm) ? snDump(s, [...mo], loc) : unp(mm, mr.values(), [...mo], loc); }
      try {
        let tx = d.transaction([M, OB, L, vId ? B : R], RO),
          [m0, o0, l0, r0] = await Pr.all([reqP(os(tx, M).get('m')), reqP(os(tx, OB).getAll()), reqP(os(tx, L).getAll()), vId ? reqP(os(tx, B).get(vId)) : reqP(os(tx, R).getAll())]);
        if (dead(my)) return unp(N, [], [], {});
        let outbox = sortOb(o0); loc = {}; ml.clear(); mo = outbox;
        for (let x of l0) if (isO(x) && isS(x.key) && !BAD.has(x.key) && 'value' in x) ml.set(x.key, loc[x.key] = x.value as JsonValue);
        let m = isO(m0) && okM(m0.v) ? { ...m0.v, storeUid: m0.v.storeUid ?? N } : N;
        if (m && (!okSv(m.schemaVersion) || m.storeId !== sid)) { await clrR(d); if (my !== ep) return unp(N, [], [], {}); mm = N; mr.clear(); ms.clear(); return unp(N, [], outbox, loc); }
        mm = m; if (!vId) return unp(m, r0 as unknown[], outbox, loc);
        let s = isO(r0) ? decodeBootSnapshot(r0.b) : N; if (okSn(s, m)) return snDump(s, outbox, loc);
        if (r0 && !s) try { os(d.transaction(B, RW), B).delete(vId); } catch {}
        let rs = await reqP(ro(d, R).getAll());
        return dead(my) ? unp(N, [], [], {}) : unp(m, rs, outbox, loc);
      } catch { if (my === ep) fail('load'); return unp(mm, mr.values(), [...mo], O.fromEntries(ml)); }
    },
    async loadBootSnapshot(vId) {
      let my = ep, d = await conn(my), raw = d ? await reqP(ro(d, B).get(vId)).then((r) => isO(r) ? r.b : N, () => N) : ms.get(vId), s = dead(my) ? N : decodeBootSnapshot(raw);
      return s?.viewId === vId && okSn(s, N) ? s : N;
    },
    async saveBootSnapshot(snap) {
      if (cl) return; let my = ep, b = encodeBootSnapshot(snap), t = Date.now(); ms.set(snap.viewId, b); if (ms.size > 5) ms.delete(ms.keys().next().value!);
      await write(my, (d) => { let tx = d.transaction(B, RW); os(tx, B).put({ viewId: snap.viewId, b, touchedAt: t }); trim(tx, B, 'viewId', (n) => n - 5); return txP(tx); });
    },
    async readCollection(col) {
      let my = ep, d = await conn(my), fb = () => [...mr.values()].filter((r) => r.collection === col);
      return d ? reqP(ro(d, R).index('c').getAll(col)).then((xs) => dead(my) ? [] : xs.filter(okRec), fb) : fb();
    },
    async saveCheckpoint(data) {
      if (cl) return;
      let my = ep, pins = pinsOf(mo, data.pinnedKeys), all: StoredRecord[] = [], tot = 0, dm = data.meta,
        add = (key: string, collection: string, kind: 'n' | 'r' | 'e', value: NodeRecord | TableRowRecord | EdgeRecord, touchedAt: number): void => { let bytes = key.length + J.stringify(value).length; tot += bytes; all.push({ key, collection, kind, value, touchedAt, bytes }); };
      for (let n of data.nodes) if (!n.deleted) add('node:' + n.id, 'nodes', 'n', n, n.updated_at);
      for (let r of data.rows) add(rk(r.table, r.pk), 'table:' + r.table, 'r', r, dm.updatedAt);
      for (let e of data.edges) add(ek(e.src, e.kind, e.dst), 'edges', 'e', e, e.created_at);
      let dk = new Set<string>();
      if (all.length > maxR || tot > maxB) for (let r of all.filter((x) => !pins.has(x.key)).sort(byT)) { if (all.length - dk.size <= maxR && tot <= maxB) break; dk.add(r.key); tot -= r.bytes; }
      let kept = dk.size ? all.filter((r) => !dk.has(r.key)) : all, su = dm.storeUid ?? dm.storeEpoch ?? N, sv = dm.schemaVersion,
        flip = !!mm && ((mm.storeUid ?? mm.storeEpoch ?? N) !== su || mm.schemaVersion !== sv),
        meta: PersistedMeta = { ...dm, storeId: sid, storeUid: su, schemaVersion: sv, instanceId: iid, principalHash: opts.principalHash },
        syncM = () => { mr.clear(); for (let r of kept) mr.set(r.key, r); };
      mm = meta; syncM(); if (flip) ms.clear();
      await write(my, async (d, st) => {
        if (st === 3) { let u = kept.filter((r) => !pins.has(r.key)).sort(byT), h = new Set(u.slice(0, half(u.length)).map((r) => r.key)); kept = kept.filter((r) => !h.has(r.key)); }
        else if (st > 3) kept = kept.filter((r) => pins.has(r.key));
        let ws = flip || st > 2, tx = d.transaction(ws ? [M, R, B] : [M, R], RW), rs = os(tx, R);
        st > 3 ? (os(tx, M).clear(), mm = N) : os(tx, M).put({ key: 'm', v: meta });
        rs.clear(); for (let r of kept) rs.put(r); if (ws) os(tx, B).clear();
        await txP(tx); if (st > 2) syncM();
      }, 'checkpoint');
    },
    async saveOutbox(es, o) {
      if (cl) return; let my = ep, pv = mo, sn = mo = [...es], pr = o?.promoteBlobs, w = new Map<string, string[]>(), ids = new Set<string>(pr);
      for (let e of sn) for (let b of e.blobRefs ?? []) { ids.add(b); if (e.status !== 'acked') w.set(b, [...(w.get(b) ?? []), 'op:' + e.clientOpId]); }
      for (let e of pv) for (let b of e.blobRefs ?? []) ids.add(b);
      try {
        await write(my, (d) => {
          let wb = ids.size > 0 && has(d, BL), tx = d.transaction(wb ? [OB, BL] : OB, RW), s = os(tx, OB);
          s.clear(); sn.forEach((entry, order) => s.put({ order, entry }));
          if (wb) for (let id of ids) { let bs = os(tx, BL), q = bs.get(id); q.onsuccess = () => { let r = q.result; if (!isO(r)) return; let nx = [...new Set([...(A(r.pinRefs) ? r.pinRefs.filter((p): p is string => isS(p) && !p.startsWith('op:')) : []), ...(w.get(id) ?? [])])], st = pr?.includes(id) ? 'cached' : r.state; !nx.length && st === 'staged' ? bs.delete(id) : bs.put({ ...r, pinRefs: nx, pinned: +!!nx.length, ...(st ? { state: st } : {}) }); }; }
          return txP(tx);
        }, OB, !0);
      } catch (e) { if (mo === sn) mo = pv; throw e; }
    },
    async loadOutbox() { let my = ep, d = await conn(my); if (!d) return [...mo]; try { let xs = sortOb(await reqP(ro(d, OB).getAll())); return dead(my) ? [] : (mo = xs, [...xs]); } catch { return [...mo]; } },
    async getBlob(id) { let my = ep, d = await conn(my); if (!d || !has(d, BL)) return N; let r = await reqP(ro(d, BL).get(id)).catch(() => N); return !dead(my) && isO(r) && isS(r.id) ? r as unknown as CachedBlobRecord : N; },
    async saveLocal(k, v) { if (cl || BAD.has(k)) return; let my = ep; v === U ? ml.delete(k) : ml.set(k, v!); await write(my, (d) => { let tx = d.transaction(L, RW), s = os(tx, L); v === U ? s.delete(k) : s.put({ key: k, value: v }); return txP(tx); }); },
    async clearRemoteCache(bl) { let my = ep; mm = N; mr.clear(); ms.clear(); let d = await conn(my); if (d && my === ep) await clrR(d, bl).catch(() => {}); },
    async stats() { let my = ep, z = () => ({ count: 0, bytes: 0 }), jn = (v: unknown) => { try { return ENC.encode(J.stringify(v)).byteLength; } catch { return 0; } }, add = (s: { count: number; bytes: number }, n: number) => { s.count++; s.bytes += n; }, o = { records: z(), bootSnapshots: z(), pages: z(), cachedBlobs: z(), stagedBlobs: z(), outbox: z(), drafts: z() }, d = await conn(my);
      if (dead(my)) return o; if (!d) { for (let r of mr.values()) add(o.records, r.bytes); for (let b of ms.values()) add(o.bootSnapshots, b.byteLength); for (let e of mo) add(o.outbox, jn(e)); return o; }
      let ns = [R, B, PG, BL, OB, 'drafts'].filter((n) => has(d, n)); if (!ns.length) return o; let tx = d.transaction(ns, RO), rd = (n: string): Promise<unknown[]> => has(d, n) ? reqP(os(tx, n).getAll()).catch(() => []) : Pr.resolve([]), [rs, bs, ps, bls, obs, drs] = await Pr.all([rd(R), rd(B), rd(PG), rd(BL), rd(OB), rd('drafts')]);
      if (dead(my)) return o; for (let x of rs) if (isO(x)) add(o.records, isN(x.bytes) ? x.bytes : 0); for (let x of bs) if (isO(x)) add(o.bootSnapshots, ArrayBuffer.isView(x.b) ? x.b.byteLength : 0); for (let x of ps) if (isO(x)) add(o.pages, isN(x.bytes) ? x.bytes : 0);
      for (let x of bls) if (isO(x)) add(x.pinned === 1 ? o.stagedBlobs : o.cachedBlobs, isN(x.size) ? x.size : 0); for (let x of obs) add(o.outbox, jn(x)); for (let x of drs) add(o.drafts, jn(x)); return o; },
    async purge() { drop(!0); wipe(); known.delete(dbName); fire(dbName, !0); if (idb) await delDb(idb, dbName); },
  };
}
export function createLeaderLock(o: LeaderLockOptions = {}): LeaderLock {
  let tabId = o.tabId ?? rid(), ttl = mx(60, o.leaseTtlMs ?? 4e3), locks = o.locks === U ? G.navigator?.locks ?? N : o.locks, st = gSt('localStorage', o.storage),
    get = (k: string): [string, number] | null => { try { let a: unknown = J.parse((st ? st.getItem(k) : memL.get(k)) ?? ''); return A(a) && isS(a[0]) && isN(a[1]) ? [a[0], a[1]] : N; } catch { return N; } },
    set = (k: string, v: [string, number] | null): void => { let s = v ? J.stringify(v) : N; try { if (st) { s ? st.setItem(k, s) : st.removeItem(k); return; } } catch { st = N; } s ? memL.set(k, s) : memL.delete(k); },
    withLock = async <T>(name: string, timeoutMs = DEFAULT_LEADER_TIMEOUT_MS, fn: () => Promise<T>, sig?: AbortSignal): Promise<T> => {
      if (sig?.aborted) throw abErr();
      let key = name.startsWith(LP) ? name : LP + name, ms = mx(0, timeoutMs);
      if (locks) {
        if (!ms) return locks.request(key, { mode: 'exclusive', ifAvailable: !0 }, (lk) => { if (!lk) throw toErr(); if (sig?.aborted) throw abErr(); return fn(); });
        let ac = new AbortController(), tm0 = !1, got = !1, tm = ST(() => { if (!got) { tm0 = !0; ac.abort(); } }, ms), ab = (): void => { if (!got) ac.abort(); };
        on(sig, 'abort', ab);
        try { return await locks.request(key, { mode: 'exclusive', signal: ac.signal }, () => { got = !0; CT(tm); off(sig, 'abort', ab); if (sig?.aborted) throw abErr(); return fn(); }); }
        catch (e) { throw !got && tm0 ? toErr() : !got && sig?.aborted ? abErr() : e; }
        finally { CT(tm); off(sig, 'abort', ab); }
      }
      let tok = `${tabId}:${rid()}`, end = Date.now() + ms, bc = mkBc(o.channelName ?? key);
      try {
        for (;;) {
          if (sig?.aborted) throw abErr();
          let now = Date.now(), cur = get(key);
          if (!cur || cur[1] <= now) { set(key, [tok, now + ttl]); if (get(key)?.[0] === tok) break; }
          if (end <= now) throw toErr();
          await new Pr<void>((r) => {
            let f = (): void => { CT(t); off(sig, 'abort', f); if (bc) bc.onmessage = N; r(); }, t = ST(f, mn(end - now, cur ? mx(10, cur[1] - now) : 20, 50));
            on(sig, 'abort', f); if (bc) bc.onmessage = (e) => { if (e.data === key) f(); };
          });
        }
        let hb = setInterval(() => { if (get(key)?.[0] === tok) set(key, [tok, Date.now() + ttl]); }, mx(20, (ttl / 3) | 0)),
          rel = (): void => { clearInterval(hb); if (get(key)?.[0] === tok) { set(key, N); try { bc?.postMessage(key); } catch {} } };
        (hb as { unref?(): void }).unref?.(); on(G, 'pagehide', rel);
        try { return await fn(); } finally { off(G, 'pagehide', rel); rel(); }
      } finally { bc?.close(); }
    };
  return { tabId, usesWebLocks: !!locks, withLock, tryLock: <T>(n: string, ms: number, fn: () => Promise<T>, s?: AbortSignal) => withLock(n, ms, fn, s).then((value) => ({ acquired: true as const, value }), (e) => { if (e instanceof Error && LTO.has(e)) return { acquired: false as const }; throw e; }) };
}
