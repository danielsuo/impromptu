// Partitioned IndexedDB storage, <=512 KiB CRC32 boot_snapshot, <=100ms purgeAll, and 5s leader lock (ui/SPEC.md §4.4).

export type JsonValue = string | number | boolean | null | readonly JsonValue[] | { readonly [k: string]: JsonValue };
export type JsonObject = { readonly [k: string]: JsonValue };
export type SqlScalar = string | number | boolean | null;
export type Handle = `${'human' | 'agent' | 'role' | 'node'}:${string}`;
export type EntityKey = `node:${string}` | `row:${string}:${string}` | `edge:${string}:${string}:${Handle}`;
export interface NodeRecord { readonly id: string; readonly tags: readonly string[]; readonly owner: string; readonly body: JsonObject; readonly version: number; readonly updated_at: number; readonly deleted?: boolean; }
export interface EdgeRecord { readonly src: string; readonly dst: Handle; readonly kind: string; readonly created_at: number; }
export interface TableRowRecord { readonly table: string; readonly pk: string | number; readonly fields: Readonly<Record<string, SqlScalar>>; readonly version?: number; }
export type Precondition = { readonly NodeVersion: { readonly id: string; readonly expected: number } } | { readonly EdgeExists: { readonly src: string; readonly dst: Handle; readonly kind?: string; readonly exists: boolean } } | { readonly TableVersion: { readonly table: string; readonly pk: SqlScalar; readonly expected: number } };
export type CommitOp =
  | { readonly PutNode: { readonly id?: string; readonly tags?: readonly string[]; readonly body: JsonObject } } | { readonly PatchNode: { readonly id: string; readonly patch: JsonObject } } | { readonly DeleteNode: { readonly id: string } }
  | { readonly AddTags: { readonly id: string; readonly tags: readonly string[] } } | { readonly RemoveTags: { readonly id: string; readonly tags: readonly string[] } }
  | { readonly PutEdge: { readonly src: string; readonly dst: Handle; readonly kind?: string } } | { readonly DeleteEdge: { readonly src: string; readonly dst: Handle; readonly kind?: string } } | { readonly EmitEvent: { readonly kind: string; readonly target: string; readonly payload?: JsonObject } }
  | { readonly TablePut: { readonly table: string; readonly pk: SqlScalar; readonly values: Readonly<Record<string, SqlScalar>>; readonly silent?: boolean } } | { readonly TablePatch: { readonly table: string; readonly pk: SqlScalar; readonly fields: Readonly<Record<string, SqlScalar>>; readonly silent?: boolean } } | { readonly TableDelete: { readonly table: string; readonly pk: SqlScalar; readonly silent?: boolean } };
export type PendingStatus = 'queued' | 'inflight' | 'acked' | 'conflict' | 'failed' | 'unknown';
export type CommitErrorKind = 'precondition' | 'idempotency' | 'permission' | 'vetoed' | 'validation' | 'depth' | 'backend';
export interface OutboxEntry {
  readonly clientOpId: string; readonly storeId: string; readonly door: 'two-way' | 'one-way'; readonly dependsOn: readonly string[];
  readonly preconditions: readonly Precondition[]; readonly ops: readonly CommitOp[]; readonly baseSnapshot: Readonly<Record<EntityKey, JsonObject>>;
  readonly status: PendingStatus; readonly ackSeq?: number; readonly attempts: number; readonly createdAt: number;
  readonly conflict?: { readonly serverVersion: number; readonly serverFields: JsonObject; readonly reason: string };
  readonly error?: { readonly kind: CommitErrorKind; readonly message: string };
}
export interface PersistedMeta { readonly storeId: string; readonly storeUid?: string | null; readonly storeEpoch?: string | null; readonly schemaVersion: number; readonly lastSeq: number; readonly lastTxSeq: number; readonly updatedAt: number; }
export interface BootSnapshot { readonly viewId: string; readonly meta: PersistedMeta; readonly nodes: readonly NodeRecord[]; readonly rows: readonly TableRowRecord[]; readonly edges: readonly EdgeRecord[]; readonly truncated?: boolean; }
export interface PersistedCacheDump { readonly meta: PersistedMeta | null; readonly nodes: readonly NodeRecord[]; readonly rows: readonly TableRowRecord[]; readonly edges: readonly EdgeRecord[]; readonly outbox: readonly OutboxEntry[]; readonly localPersisted: Readonly<Record<string, JsonValue>>; readonly fromBootSnapshot?: boolean; }
export interface CheckpointInput { readonly meta: PersistedMeta; readonly nodes: readonly NodeRecord[]; readonly rows: readonly TableRowRecord[]; readonly edges: readonly EdgeRecord[]; readonly pinnedKeys?: Iterable<string>; }
export interface StoredRecord { readonly key: string; readonly collection: string; readonly kind: 'n' | 'r' | 'e'; readonly value: NodeRecord | TableRowRecord | EdgeRecord; readonly touchedAt: number; readonly bytes: number; }
export interface IdbStorageOptions { readonly principalHash: string; readonly storeId: string; readonly schemaVersion?: number; readonly maxRecords?: number; readonly maxBytes?: number; readonly openTimeoutMs?: number; readonly indexedDB?: IDBFactory | null; readonly signal?: AbortSignal; readonly onDegraded?: (reason: string) => void; readonly onPurge?: () => void; }
export interface IdbStorage {
  readonly dbName: string; readonly degraded: boolean;
  load(viewId?: string): Promise<PersistedCacheDump>; loadBootSnapshot(viewId: string): Promise<BootSnapshot | null>; saveBootSnapshot(snap: BootSnapshot): Promise<void>;
  readCollection(collection: string): Promise<readonly StoredRecord[]>; saveCheckpoint(data: CheckpointInput): Promise<void>;
  saveOutbox(entries: readonly OutboxEntry[]): Promise<void>; saveLocal(key: string, value: JsonValue | undefined): Promise<void>;
  clearRemoteCache(): Promise<void>; purge(): Promise<void>; close(): void;
}
export interface PurgeAllOptions { readonly indexedDB?: IDBFactory | null; readonly clearSession?: boolean; readonly clearLocal?: boolean; }
export interface LeaderLockOptions { readonly locks?: LockManager | null; readonly storage?: Storage | null; readonly channelName?: string; readonly leaseTtlMs?: number; readonly tabId?: string; }
export interface LeaderLock {
  readonly tabId: string; readonly usesWebLocks: boolean;
  withLock<T>(name: string, timeoutMs: number, fn: () => Promise<T>, signal?: AbortSignal): Promise<T>;
  tryLock<T>(name: string, timeoutMs: number, fn: () => Promise<T>, signal?: AbortSignal): Promise<{ readonly acquired: true; readonly value: T } | { readonly acquired: false }>;
}

export const IDB_PREFIX = 'imp-ui-v1', MAX_BOOT_SNAPSHOT_BYTES = 524_288, DEFAULT_LEADER_TIMEOUT_MS = 5_000;
const ENC = new TextEncoder(), DEC = new TextDecoder(), BAD = new Set(['__proto__', 'constructor', 'prototype']);
const CRC = new Uint32Array(256).map((_, i) => { let c = i; for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1; return c >>> 0; });
const crc32 = (b: Uint8Array): number => { let c = -1; for (let i = 0; i < b.length; i++) c = CRC[(c ^ b[i]!) & 255]! ^ (c >>> 8); return (c ^ -1) >>> 0; };
const isO = (v: unknown): v is Record<string, unknown> => !!v && typeof v === 'object' && !Array.isArray(v);
const isS = (v: unknown): v is string => typeof v === 'string';
const isQ = (v: unknown): v is number => typeof v === 'number' && Number.isSafeInteger(v) && v >= 0;
const isQuota = (e: unknown): boolean => e instanceof Error && /Quota/i.test(e.name);
const rid = (): string => globalThis.crypto?.randomUUID?.() ?? `${Date.now().toString(36)}${Math.random().toString(36).slice(2)}`;
const okN = (v: unknown): v is NodeRecord => isO(v) && isS(v['id']) && Array.isArray(v['tags']) && isS(v['owner']) && isO(v['body']) && isQ(v['version']) && typeof v['updated_at'] === 'number';
const okR = (v: unknown): v is TableRowRecord => isO(v) && isS(v['table']) && (isS(v['pk']) || typeof v['pk'] === 'number') && isO(v['fields']);
const okE = (v: unknown): v is EdgeRecord => isO(v) && isS(v['src']) && isS(v['dst']) && isS(v['kind']) && typeof v['created_at'] === 'number';
const okM = (v: unknown): v is PersistedMeta => isO(v) && isS(v['storeId']) && (v['storeUid'] == null || isS(v['storeUid'])) && isQ(v['schemaVersion']) && isQ(v['lastSeq']) && isQ(v['lastTxSeq']) && typeof v['updatedAt'] === 'number';
const okOb = (x: unknown): x is { order: number; entry: OutboxEntry } => isO(x) && isQ(x['order']) && isO(x['entry']) && isS(x['entry']['clientOpId']) && Array.isArray(x['entry']['ops']) && Array.isArray(x['entry']['preconditions']);
const okRec = (x: unknown): x is StoredRecord => isO(x) && isS(x['key']) && ((x['kind'] === 'n' && okN(x['value'])) || (x['kind'] === 'r' && okR(x['value'])) || (x['kind'] === 'e' && okE(x['value'])));

export function formatIdbName(principalHash: string, storeId: string): string {
  const p = principalHash.trim(), s = storeId.trim();
  if (!p || !s) throw new Error('Invalid IDB scope');
  return `${IDB_PREFIX}:${encodeURIComponent(p)}:${encodeURIComponent(s)}`;
}

const pack = (s: BootSnapshot, m: number, truncated: boolean): Uint8Array => {
  const n = Math.min(m, s.nodes.length), r = Math.min(m - n, s.rows.length);
  const b = ENC.encode(JSON.stringify([1, s.viewId, s.meta, truncated, s.nodes.slice(0, n), s.rows.slice(0, r), s.edges.slice(0, m - n - r)]));
  const u = new Uint8Array(8 + b.length), dv = new DataView(u.buffer);
  dv.setUint32(0, 0x31504d49, true); dv.setUint32(4, crc32(b), true); u.set(b, 8); return u;
};
export function encodeBootSnapshot(s: BootSnapshot): Uint8Array {
  if (!s.viewId.trim()) throw new Error('Invalid viewId');
  let hi = s.nodes.length + s.rows.length + s.edges.length, u = pack(s, hi, !!s.truncated);
  if (u.byteLength <= MAX_BOOT_SNAPSHOT_BYTES) return u;
  u = pack(s, 0, true); if (u.byteLength > MAX_BOOT_SNAPSHOT_BYTES) throw new Error('Oversize header');
  for (let lo = 1; lo <= hi;) { const m = (lo + hi) >> 1, c = pack(s, m, true); if (c.byteLength <= MAX_BOOT_SNAPSHOT_BYTES) { u = c; lo = m + 1; } else hi = m - 1; }
  return u;
}
export function decodeBootSnapshot(raw: unknown): BootSnapshot | null {
  const u = ArrayBuffer.isView(raw) ? new Uint8Array(raw.buffer, raw.byteOffset, raw.byteLength) : raw instanceof ArrayBuffer ? new Uint8Array(raw) : null;
  if (!u || u.byteLength < 10 || u.byteLength > MAX_BOOT_SNAPSHOT_BYTES) return null;
  const dv = new DataView(u.buffer, u.byteOffset, u.byteLength), b = u.subarray(8);
  if (dv.getUint32(0, true) !== 0x31504d49 || dv.getUint32(4, true) !== crc32(b)) return null;
  try {
    const a: unknown = JSON.parse(DEC.decode(b));
    if (!Array.isArray(a) || a[0] !== 1 || !isS(a[1]) || !a[1].trim() || !okM(a[2])) return null;
    if (!Array.isArray(a[4]) || !Array.isArray(a[5]) || !Array.isArray(a[6]) || !a[4].every(okN) || !a[5].every(okR) || !a[6].every(okE)) return null;
    return { viewId: a[1], meta: a[2], truncated: !!a[3], nodes: a[4], rows: a[5], edges: a[6] };
  } catch { return null; }
}

const known = new Set<string>(), live = new Set<(db: string | null) => void>();
let pbc: BroadcastChannel | null = null;
const firePurge = (db: string | null, send: boolean): void => {
  for (const fn of [...live]) try { fn(db); } catch { /* isolate */ }
  if (send && typeof BroadcastChannel === 'function') try { if (pbc) pbc.postMessage(db); else { const c = new BroadcastChannel(`${IDB_PREFIX}:purge`); c.postMessage(db); c.close(); } } catch { /* ignore */ }
};
const subPurge = (fn: (db: string | null) => void, sig?: AbortSignal): (() => void) => {
  if (sig?.aborted) return () => {};
  if (!pbc && typeof BroadcastChannel === 'function') try {
    pbc = new BroadcastChannel(`${IDB_PREFIX}:purge`);
    pbc.onmessage = (e) => { if (e.data === null || isS(e.data)) firePurge(e.data, false); };
    (pbc as { unref?(): void }).unref?.();
  } catch { pbc = null; }
  live.add(fn);
  const off = (): void => { live.delete(fn); sig?.removeEventListener('abort', off); if (!live.size && pbc) { pbc.close(); pbc = null; } };
  sig?.addEventListener('abort', off, { once: true }); return off;
};
export const onCrossTabPurge = (fn: (dbName: string | null) => void, signal?: AbortSignal): (() => void) => subPurge(fn, signal);

const reqP = <T>(r: IDBRequest<T>): Promise<T> => new Promise((ok, no) => { r.onsuccess = () => ok(r.result); r.onerror = () => no(r.error); });
const txP = (t: IDBTransaction): Promise<void> => new Promise((ok, no) => { t.oncomplete = () => ok(); t.onerror = t.onabort = () => no(t.error ?? new Error('abort')); });
// Bounds caller wait to the <=100ms purge SLA; queued deleteDatabase finishes once sibling onversionchange closes.
const delDb = (idb: IDBFactory, name: string): Promise<void> => new Promise((ok) => {
  const t = setTimeout(ok, 60), fin = (): void => { clearTimeout(t); ok(); };
  try { const r = idb.deleteDatabase(name); r.onsuccess = r.onerror = fin; r.onblocked = () => setTimeout(fin, 20); } catch { fin(); }
});

export async function purgeAll(o: PurgeAllOptions = {}): Promise<void> {
  firePurge(null, true);
  if (o.clearSession !== false) try { globalThis.sessionStorage?.clear(); } catch { /* ignore */ }
  if (o.clearLocal !== false) try {
    const ls = globalThis.localStorage;
    for (let i = (ls?.length ?? 0) - 1; i >= 0; i--) { const k = ls.key(i); if (k?.startsWith(`${IDB_PREFIX}:`)) ls.removeItem(k); }
  } catch { /* ignore */ }
  const idb = o.indexedDB === undefined ? globalThis.indexedDB : o.indexedDB, ns = new Set(known); known.clear();
  if (!idb) return;
  try { for (const d of await Promise.race([idb.databases?.() ?? [], new Promise<never[]>((r) => setTimeout(() => r([]), 30))])) if (d.name?.startsWith(`${IDB_PREFIX}:`)) ns.add(d.name); } catch { /* ignore */ }
  await Promise.all([...ns].map((n) => delDb(idb, n)));
}

const pinsOf = (outbox: readonly OutboxEntry[], extra?: Iterable<string>): Set<string> => {
  const s = new Set<string>(extra);
  for (const e of outbox) for (const it of [...e.preconditions, ...e.ops] as readonly Record<string, Record<string, unknown>>[]) {
    const v = Object.values(it)[0]; if (!isO(v)) continue;
    if (isS(v['table'])) s.add(`row:${v['table']}:${JSON.stringify(v['pk'])}`);
    else if (isS(v['src']) && isS(v['dst'])) s.add(`edge:${v['src']}:${isS(v['kind']) ? v['kind'] : ''}:${v['dst']}`);
    else if (isS(v['id'])) s.add(`node:${v['id']}`);
  }
  return s;
};

export function createIdbStorage(opts: IdbStorageOptions): IdbStorage {
  const dbName = formatIdbName(opts.principalHash, opts.storeId), wantSv = opts.schemaVersion;
  const maxRec = opts.maxRecords ?? 10_000, maxB = opts.maxBytes ?? 26_214_400;
  const idb = opts.indexedDB === undefined ? globalThis.indexedDB ?? null : opts.indexedDB;
  let db: IDBDatabase | null = null, op: Promise<IDBDatabase | null> | null = null, closed = false, deg = !idb, ep = 0;
  let mm: PersistedMeta | null = null, mo: readonly OutboxEntry[] = [];
  const mr = new Map<string, StoredRecord>(), ml = new Map<string, JsonValue>(), ms = new Map<string, Uint8Array>();
  const drop = (fence = false): void => { if (fence) ep++; op = null; const d = db; db = null; try { d?.close(); } catch { /* ignore */ } };
  const wipe = (): void => { mm = null; mo = []; mr.clear(); ml.clear(); ms.clear(); };
  const fail = (why: string): void => { if (!deg) { deg = true; opts.onDegraded?.(why); } };
  const unsub = subPurge((t) => { if (!t || t === dbName) { drop(true); wipe(); opts.onPurge?.(); } });
  const close = (): void => { if (!closed) { closed = true; drop(true); unsub(); opts.signal?.removeEventListener('abort', close); } };
  if (opts.signal?.aborted) close(); else opts.signal?.addEventListener('abort', close, { once: true });

  const conn = (my = ep): Promise<IDBDatabase | null> => closed || deg || !idb || my !== ep ? Promise.resolve(null) : db ? Promise.resolve(db) : (op ??= (() => {
    const g = ep;
    return new Promise<IDBDatabase>((ok, no) => {
      let done = false;
      const t = setTimeout(() => { done = true; no(new Error('timeout')); }, opts.openTimeoutMs ?? 2_500);
      const r = idb.open(dbName, 1);
      r.onupgradeneeded = () => {
        const d = r.result;
        for (const [n, keyPath] of [['meta', 'key'], ['local', 'key'], ['boot_snapshot', 'viewId'], ['outbox', 'order'], ['records', 'key']] as const) {
          if (!d.objectStoreNames.contains(n)) { const st = d.createObjectStore(n, { keyPath }); if (n === 'records') st.createIndex('c', 'collection'); }
        }
      };
      r.onsuccess = () => { clearTimeout(t); if (done) r.result.close(); else { done = true; ok(r.result); } };
      r.onerror = r.onblocked = () => { clearTimeout(t); if (!done) { done = true; no(r.error ?? new Error('blocked')); } };
    }).then((d) => {
      if (closed || g !== ep) { try { d.close(); } catch { /* ignore */ } if (!closed && !db && !op) void delDb(idb, dbName); return null; }
      known.add(dbName); db = d;
      d.onversionchange = () => { if (db === d) drop(); };
      d.onclose = () => { if (db === d) { db = null; op = null; } };
      return d;
    }, (e) => { if (g === ep) { op = null; fail(e instanceof Error ? e.message : 'idb'); } return null; });
  })()).then((d) => closed || my !== ep ? null : d);

  const write = async (my: number, fn: (d: IDBDatabase) => Promise<void>): Promise<void> => {
    const d = await conn(my); if (!d) return;
    for (const step of [0, 1, 2]) try {
      if (closed || my !== ep) return;
      if (step) {
        const tx = d.transaction(['meta', 'records', 'boot_snapshot', 'outbox'], 'readwrite'), rs = tx.objectStore('records');
        tx.objectStore('boot_snapshot').clear();
        if (step > 1) { rs.clear(); tx.objectStore('meta').clear(); mm = null; mr.clear(); ms.clear(); } else {
          const [rawR, rawO] = await Promise.all([reqP(rs.getAll()), mo.length ? Promise.resolve(null) : reqP(tx.objectStore('outbox').getAll())]);
          if (closed || my !== ep) return;
          const pins = pinsOf(rawO ? rawO.filter(okOb).map((x) => x.entry) : mo);
          const ev = rawR.filter(okRec).filter((r) => !pins.has(r.key)).sort((a, b) => a.touchedAt - b.touchedAt);
          for (let i = 0; i < Math.ceil(ev.length / 2); i++) rs.delete(ev[i]!.key);
        }
        await txP(tx);
        if (closed || my !== ep) return;
      }
      await fn(d); return;
    } catch (e) { if (closed || my !== ep) return; if (!isQuota(e)) { fail('write'); return; } }
    fail('QuotaExceededError');
  };
  const okSv = (v: number): boolean => wantSv === undefined || v === wantSv;
  const okSnap = (s: BootSnapshot | null, m: PersistedMeta | null): s is BootSnapshot =>
    !!s && s.meta.storeId === opts.storeId && okSv(s.meta.schemaVersion) && (!m || (s.meta.schemaVersion === m.schemaVersion && (s.meta.storeUid ?? null) === (m.storeUid ?? null) && s.meta.lastSeq >= m.lastSeq));
  const unpack = (m: PersistedMeta | null, list: Iterable<unknown>, outbox: readonly OutboxEntry[], loc: Record<string, JsonValue>): PersistedCacheDump => {
    const nodes: NodeRecord[] = [], rows: TableRowRecord[] = [], edges: EdgeRecord[] = [];
    for (const x of list) if (okRec(x)) (x.kind === 'n' ? nodes : x.kind === 'r' ? rows : edges).push(x.value as never);
    return { meta: m, nodes, rows, edges, outbox, localPersisted: loc };
  };
  const clearRemote = async (d: IDBDatabase): Promise<void> => {
    const tx = d.transaction(['meta', 'records', 'boot_snapshot'], 'readwrite');
    for (const n of ['meta', 'records', 'boot_snapshot']) tx.objectStore(n).clear();
    await txP(tx);
  };

  return {
    dbName, get degraded() { return deg; }, close,
    async load(viewId) {
      const my = ep, d = await conn(my);
      if (!d) {
        const s = viewId ? decodeBootSnapshot(ms.get(viewId)) : null, loc = Object.fromEntries(ml);
        return okSnap(s, mm) ? { meta: s.meta, nodes: s.nodes, rows: s.rows, edges: s.edges, outbox: [...mo], localPersisted: loc, fromBootSnapshot: true } : unpack(mm, mr.values(), [...mo], loc);
      }
      try {
        const tx = d.transaction(['meta', 'outbox', 'local', viewId ? 'boot_snapshot' : 'records'], 'readonly');
        const [m0, o0, l0, r0] = await Promise.all([reqP(tx.objectStore('meta').get('m')), reqP(tx.objectStore('outbox').getAll()), reqP(tx.objectStore('local').getAll()), viewId ? reqP(tx.objectStore('boot_snapshot').get(viewId)) : reqP(tx.objectStore('records').getAll())]);
        if (closed || my !== ep) return unpack(null, [], [], {});
        const outbox = o0.filter(okOb).sort((a, b) => a.order - b.order).map((x) => x.entry);
        const loc: Record<string, JsonValue> = {}; ml.clear(); mo = outbox;
        for (const x of l0) if (isO(x) && isS(x['key']) && !BAD.has(x['key']) && 'value' in x) { loc[x['key']] = x['value'] as JsonValue; ml.set(x['key'], x['value'] as JsonValue); }
        const m = isO(m0) && okM(m0['v']) ? { ...m0['v'], storeUid: m0['v'].storeUid ?? null } : null;
        if (m && (!okSv(m.schemaVersion) || m.storeId !== opts.storeId)) { await clearRemote(d); if (my !== ep) return unpack(null, [], [], {}); mm = null; mr.clear(); ms.clear(); return { meta: null, nodes: [], rows: [], edges: [], outbox, localPersisted: loc }; }
        mm = m;
        if (!viewId) return unpack(m, r0 as unknown[], outbox, loc);
        const s = isO(r0) ? decodeBootSnapshot(r0['b']) : null;
        if (okSnap(s, m)) return { meta: s.meta, nodes: s.nodes, rows: s.rows, edges: s.edges, outbox, localPersisted: loc, fromBootSnapshot: true };
        const recs = await reqP(d.transaction('records', 'readonly').objectStore('records').getAll());
        return closed || my !== ep ? unpack(null, [], [], {}) : unpack(m, recs, outbox, loc);
      } catch { if (my === ep) fail('load'); return unpack(mm, mr.values(), [...mo], Object.fromEntries(ml)); }
    },
    async loadBootSnapshot(viewId) {
      const my = ep, d = await conn(my), raw = d ? await reqP(d.transaction('boot_snapshot', 'readonly').objectStore('boot_snapshot').get(viewId)).then((r) => isO(r) ? r['b'] : null, () => null) : ms.get(viewId);
      if (closed || my !== ep) return null;
      const s = decodeBootSnapshot(raw); return s?.viewId === viewId && okSnap(s, null) ? s : null;
    },
    async saveBootSnapshot(snap) {
      if (closed) return; const my = ep, b = encodeBootSnapshot(snap); ms.set(snap.viewId, b);
      await write(my, async (d) => { const tx = d.transaction('boot_snapshot', 'readwrite'); tx.objectStore('boot_snapshot').put({ viewId: snap.viewId, b }); await txP(tx); });
    },
    async readCollection(col) {
      const my = ep, d = await conn(my);
      if (!d) return [...mr.values()].filter((r) => r.collection === col);
      return reqP(d.transaction('records', 'readonly').objectStore('records').index('c').getAll(col)).then((xs) => closed || my !== ep ? [] : xs.filter(okRec), () => [...mr.values()].filter((r) => r.collection === col));
    },
    async saveCheckpoint(data) {
      if (closed) return;
      const my = ep, pins = pinsOf(mo, data.pinnedKeys), all: StoredRecord[] = []; let tot = 0;
      const add = (key: string, collection: string, kind: 'n' | 'r' | 'e', value: NodeRecord | TableRowRecord | EdgeRecord, touchedAt: number): void => {
        const bytes = key.length + JSON.stringify(value).length; tot += bytes; all.push({ key, collection, kind, value, touchedAt, bytes });
      };
      for (const n of data.nodes) if (!n.deleted) add(`node:${n.id}`, 'nodes', 'n', n, n.updated_at);
      for (const r of data.rows) add(`row:${r.table}:${JSON.stringify(r.pk)}`, `table:${r.table}`, 'r', r, data.meta.updatedAt);
      for (const e of data.edges) add(`edge:${e.src}:${e.kind}:${e.dst}`, 'edges', 'e', e, e.created_at);
      const dropK = new Set<string>();
      if (all.length > maxRec || tot > maxB) for (const r of all.filter((x) => !pins.has(x.key)).sort((a, b) => a.touchedAt - b.touchedAt)) {
        if (all.length - dropK.size <= maxRec && tot <= maxB) break; dropK.add(r.key); tot -= r.bytes;
      }
      let kept = dropK.size ? all.filter((r) => !dropK.has(r.key)) : all;
      const su = data.meta.storeUid ?? data.meta.storeEpoch ?? null, sv = data.meta.schemaVersion;
      const flip = !!mm && ((mm.storeUid ?? mm.storeEpoch ?? null) !== su || mm.schemaVersion !== sv);
      const meta: PersistedMeta = { ...data.meta, storeId: opts.storeId, storeUid: su, schemaVersion: sv };
      mm = meta; mr.clear(); for (const r of kept) mr.set(r.key, r); if (flip) ms.clear();
      const d = await conn(my); if (!d) return;
      for (const step of [0, 1, 2]) try {
        if (closed || my !== ep) return;
        if (step === 1) { const u = kept.filter((r) => !pins.has(r.key)).sort((a, b) => a.touchedAt - b.touchedAt), h = new Set(u.slice(0, Math.ceil(u.length / 2)).map((r) => r.key)); kept = kept.filter((r) => !h.has(r.key)); mr.clear(); for (const r of kept) mr.set(r.key, r); }
        else if (step === 2) kept = [];
        const ws = flip || step > 0, tx = d.transaction(ws ? ['meta', 'records', 'boot_snapshot'] : ['meta', 'records'], 'readwrite'), rs = tx.objectStore('records');
        if (step === 2) { tx.objectStore('meta').clear(); mm = null; mr.clear(); ms.clear(); } else tx.objectStore('meta').put({ key: 'm', v: meta });
        rs.clear(); for (const r of kept) rs.put(r); if (ws) tx.objectStore('boot_snapshot').clear();
        await txP(tx); return;
      } catch (e) { if (closed || my !== ep) return; if (!isQuota(e)) { fail('checkpoint'); return; } }
      fail('QuotaExceededError');
    },
    async saveOutbox(entries) { if (!closed) { const my = ep; mo = [...entries]; await write(my, async (d) => { const tx = d.transaction('outbox', 'readwrite'), s = tx.objectStore('outbox'); s.clear(); entries.forEach((entry, order) => s.put({ order, entry })); await txP(tx); }); } },
    async saveLocal(key, value) { if (closed || BAD.has(key)) return; const my = ep; if (value === undefined) ml.delete(key); else ml.set(key, value); await write(my, async (d) => { const tx = d.transaction('local', 'readwrite'), s = tx.objectStore('local'); if (value === undefined) s.delete(key); else s.put({ key, value }); await txP(tx); }); },
    async clearRemoteCache() { const my = ep; mm = null; mr.clear(); ms.clear(); const d = await conn(my); if (d && my === ep) await clearRemote(d).catch(() => {}); },
    async purge() { drop(true); wipe(); known.delete(dbName); firePurge(dbName, true); if (idb) await delDb(idb, dbName); },
  };
}

const memL = new Map<string, string>(), LTO = new WeakSet<Error>(), abErr = (): Error => new DOMException('Aborted', 'AbortError');
const toErr = (): Error => { const e = Object.assign(new Error('Leader lock timeout'), { name: 'TimeoutError' }); LTO.add(e); return e; };

export function createLeaderLock(o: LeaderLockOptions = {}): LeaderLock {
  const tabId = o.tabId ?? rid(), ttl = Math.max(60, o.leaseTtlMs ?? 4_000);
  const locks = o.locks === undefined ? globalThis.navigator?.locks ?? null : o.locks;
  let st = o.storage === undefined ? (() => { try { return globalThis.localStorage ?? null; } catch { return null; } })() : o.storage;
  const get = (k: string): [string, number] | null => { try { const a: unknown = JSON.parse((st ? st.getItem(k) : memL.get(k)) ?? ''); return Array.isArray(a) && isS(a[0]) && typeof a[1] === 'number' ? [a[0], a[1]] : null; } catch { return null; } };
  const set = (k: string, v: [string, number] | null): void => {
    try { if (!v) st ? st.removeItem(k) : memL.delete(k); else st ? st.setItem(k, JSON.stringify(v)) : memL.set(k, JSON.stringify(v)); }
    catch { st = null; if (!v) memL.delete(k); else memL.set(k, JSON.stringify(v)); }
  };
  const withLock = async <T>(name: string, timeoutMs = DEFAULT_LEADER_TIMEOUT_MS, fn: () => Promise<T>, sig?: AbortSignal): Promise<T> => {
    if (sig?.aborted) throw abErr();
    const key = `${IDB_PREFIX}:lock:${name}`, ms = Math.max(0, timeoutMs);
    if (locks) {
      if (!ms) return locks.request(key, { mode: 'exclusive', ifAvailable: true }, (lk) => { if (!lk) throw toErr(); return fn(); });
      const ac = new AbortController(); let timed = false, got = false;
      const tm = setTimeout(() => { if (!got) { timed = true; ac.abort(); } }, ms), ab = (): void => { if (!got) ac.abort(); };
      sig?.addEventListener('abort', ab, { once: true });
      try { return await locks.request(key, { mode: 'exclusive', signal: ac.signal }, () => { got = true; clearTimeout(tm); sig?.removeEventListener('abort', ab); if (sig?.aborted) throw abErr(); return fn(); }); }
      catch (e) { throw !got && timed ? toErr() : !got && sig?.aborted ? abErr() : e; }
      finally { clearTimeout(tm); sig?.removeEventListener('abort', ab); }
    }
    const tok = `${tabId}:${rid()}`, end = Date.now() + ms;
    let bc: BroadcastChannel | null = null;
    if (typeof BroadcastChannel === 'function') try { bc = new BroadcastChannel(o.channelName ?? `${IDB_PREFIX}:lock`); } catch { bc = null; }
    try {
      for (;;) {
        if (sig?.aborted) throw abErr();
        const now = Date.now(), cur = get(key);
        if (!cur || cur[1] <= now) { set(key, [tok, now + ttl]); if (get(key)?.[0] === tok) break; }
        if (end <= now) throw toErr();
        await new Promise<void>((r) => {
          const fin = (): void => { clearTimeout(t); sig?.removeEventListener('abort', fin); if (bc) bc.onmessage = null; r(); };
          const t = setTimeout(fin, Math.min(end - now, cur ? Math.max(10, cur[1] - now) : 20, 50));
          sig?.addEventListener('abort', fin, { once: true }); if (bc) bc.onmessage = (e) => { if (e.data === key) fin(); };
        });
      }
      const hb = setInterval(() => { if (get(key)?.[0] === tok) set(key, [tok, Date.now() + ttl]); }, Math.max(20, (ttl / 3) | 0));
      (hb as { unref?(): void }).unref?.();
      const rel = (): void => { clearInterval(hb); if (get(key)?.[0] === tok) { set(key, null); try { bc?.postMessage(key); } catch { /* ignore */ } } };
      globalThis.addEventListener?.('pagehide', rel, { once: true });
      try { return await fn(); } finally { globalThis.removeEventListener?.('pagehide', rel); rel(); }
    } finally { bc?.close(); }
  };
  return {
    tabId, usesWebLocks: !!locks, withLock,
    tryLock: <T>(n: string, ms: number, fn: () => Promise<T>, s?: AbortSignal) => withLock(n, ms, fn, s).then((value) => ({ acquired: true as const, value }), (e) => { if (e instanceof Error && LTO.has(e)) return { acquired: false as const }; throw e; }),
  };
}
