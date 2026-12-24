/**
 * Focused regression, edge-case, parity, and 10k-scale performance suite for Instant Loads S2a:
 * incremental dirty-key IDB checkpoints, single-pass O(N) ranked encodeBootSnapshot,
 * seq-gated warm hello refetch skipping, and O(delta) byTag/byTable secondary indexes.
 */

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';

import type * as IdbMod from '../core/idb.ts';
import type * as QueueMod from '../core/queue.ts';
import type * as StateMod from '../core/state.ts';
import type * as StateOpsMod from '../core/state_ops.ts';
import type {
  BootSnapshot,
  CachedBlobRecord,
  EdgeRecord,
  JsonObject,
  JsonValue,
  NodeRecord,
  OutboxEntry,
  PersistedCacheDump,
  PersistedMeta,
  SqlScalar,
  TableRowRecord,
} from '../core/idb.ts';
import type {
  InboundSyncEvent,
  NodeQuerySpec,
  StateStorage,
  SyncCursor,
  SyncTransport,
  TableFilter,
  TableQuerySpec,
  TransportCommitResult,
  TransportReadQuery,
  TransportReadResult,
} from '../core/state.ts';

const loadDist = (rel: string): Promise<unknown> => import(rel);
const {
  MAX_BOOT_SNAPSHOT_BYTES,
  createIdbStorage,
  decodeBootSnapshot,
  encodeBootSnapshot,
} = (await loadDist('../core/dist/idb.js')) as typeof IdbMod;
const { createQueue } = (await loadDist('../core/dist/queue.js')) as typeof QueueMod;
const { createState, normalizeTags, sqlLike } = (await loadDist('../core/dist/state.js')) as typeof StateMod;
const { stateOps } = (await loadDist('../core/dist/state_ops.js')) as typeof StateOpsMod;

interface StoreData {
  keyPath: string;
  idx: Map<string, string>;
  rows: Map<string, unknown>;
}
interface DbEntry {
  stores: Map<string, StoreData>;
  conns: Set<{ forceClose(): void }>;
}
interface OpCounts {
  puts: number;
  deletes: number;
  clears: number;
  putKeys: string[];
  deleteKeys: string[];
}

function makeFakeIdb() {
  const dbs = new Map<string, DbEntry>();
  const recOps: OpCounts = { puts: 0, deletes: 0, clears: 0, putKeys: [], deleteKeys: [] };
  let quotaLeft = 0;
  let quotaStores: Set<string> | null = null;
  let abortLeft = 0;
  let abortStores: Set<string> | null = null;

  const resetOps = (): void => {
    recOps.puts = 0;
    recOps.deletes = 0;
    recOps.clears = 0;
    recOps.putKeys = [];
    recOps.deleteKeys = [];
  };

  const mkReq = <T>(fn: () => T, onDone: () => void) => {
    const req = {
      result: undefined as unknown as T,
      error: null as unknown,
      onsuccess: null as ((ev: Event) => void) | null,
      onerror: null as ((ev: Event) => void) | null,
    };
    queueMicrotask(() => {
      try {
        req.result = fn();
        req.onsuccess?.(new Event('success'));
      } catch (err) {
        req.error = err;
        req.onerror?.(new Event('error'));
      } finally {
        onDone();
      }
    });
    return req;
  };

  const factory = {
    async databases() {
      return [...dbs.keys()].map((name) => ({ name, version: 1 }));
    },
    deleteDatabase(name: string) {
      const req = {
        onsuccess: null as ((ev: Event) => void) | null,
        onerror: null as ((ev: Event) => void) | null,
        onblocked: null as ((ev: Event) => void) | null,
      };
      queueMicrotask(() => {
        dbs.delete(name);
        req.onsuccess?.(new Event('success'));
      });
      return req as unknown as IDBOpenDBRequest;
    },
    open(name: string) {
      const req = {
        result: undefined as unknown as IDBDatabase,
        error: null as unknown,
        onupgradeneeded: null as ((ev: Event) => void) | null,
        onsuccess: null as ((ev: Event) => void) | null,
        onerror: null as ((ev: Event) => void) | null,
        onblocked: null as ((ev: Event) => void) | null,
      };
      queueMicrotask(() => {
        let entry = dbs.get(name);
        const created = !entry;
        if (!entry) {
          entry = { stores: new Map(), conns: new Set() };
          dbs.set(name, entry);
        }
        const dbEntry = entry;
        let closed = false;
        const db = {
          onversionchange: null as ((ev: Event) => void) | null,
          onclose: null as ((ev: Event) => void) | null,
          forceClose() {
            closed = true;
            dbEntry.conns.delete(db);
            db.onclose?.(new Event('close'));
          },
          objectStoreNames: { contains: (n: string) => dbEntry.stores.has(n) },
          createObjectStore(n: string, cfg: { keyPath: string }) {
            const st: StoreData = { keyPath: cfg.keyPath, idx: new Map(), rows: new Map() };
            dbEntry.stores.set(n, st);
            return {
              createIndex(iname: string, kp: string) {
                st.idx.set(iname, kp);
              },
            };
          },
          transaction(names: string | string[], mode: IDBTransactionMode = 'readonly') {
            if (closed) throw new DOMException('Connection closed', 'InvalidStateError');
            const list = Array.isArray(names) ? names : [names];
            const snaps = mode === 'readwrite'
              ? new Map(list.map((sn) => [sn, new Map(dbEntry.stores.get(sn)!.rows)]))
              : null;
            let pending = 0;
            let aborted = false;
            const tx = {
              error: null as DOMException | null,
              oncomplete: null as ((ev: Event) => void) | null,
              onerror: null as ((ev: Event) => void) | null,
              onabort: null as ((ev: Event) => void) | null,
              objectStore(sn: string) {
                if (!list.includes(sn)) throw new Error(`store ${sn} not in tx`);
                const st = dbEntry.stores.get(sn)!;
                const rollback = (err: DOMException): never => {
                  aborted = true;
                  if (snaps) {
                    for (const [k, snap] of snaps) dbEntry.stores.get(k)!.rows = new Map(snap);
                  }
                  tx.error = err;
                  queueMicrotask(() => tx.onabort?.(new Event('abort')));
                  throw err;
                };
                const done = (): void => {
                  if (--pending === 0 && !aborted) {
                    queueMicrotask(() => {
                      if (!aborted && pending === 0) tx.oncomplete?.(new Event('complete'));
                    });
                  }
                };
                const guardWrite = (isPut: boolean): void => {
                  if (aborted) throw tx.error ?? new DOMException('Aborted', 'AbortError');
                  if (mode !== 'readwrite') return;
                  if (abortLeft > 0 && (!abortStores || abortStores.has(sn))) {
                    abortLeft--;
                    rollback(new DOMException('Injected abort', 'AbortError'));
                  }
                  if (isPut && quotaLeft > 0 && (!quotaStores || quotaStores.has(sn))) {
                    quotaLeft--;
                    rollback(new DOMException('Quota exceeded', 'QuotaExceededError'));
                  }
                };
                const wrap = <T>(fn: () => T) => {
                  pending++;
                  return mkReq(fn, done);
                };
                return {
                  get: (k: unknown) => wrap(() => structuredClone(st.rows.get(String(k)))),
                  getAll: () => wrap(() => [...st.rows.values()].map((v) => structuredClone(v))),
                  put: (v: Record<string, unknown>) => wrap(() => {
                    guardWrite(true);
                    const key = String(v[st.keyPath]);
                    if (sn === 'records') {
                      recOps.puts++;
                      recOps.putKeys.push(key);
                    }
                    st.rows.set(key, structuredClone(v));
                    return v[st.keyPath];
                  }),
                  delete: (k: unknown) => wrap(() => {
                    guardWrite(false);
                    const key = String(k);
                    if (sn === 'records') {
                      recOps.deletes++;
                      recOps.deleteKeys.push(key);
                    }
                    st.rows.delete(key);
                  }),
                  clear: () => wrap(() => {
                    guardWrite(false);
                    if (sn === 'records') recOps.clears++;
                    st.rows.clear();
                  }),
                  index: (iname: string) => {
                    const kp = st.idx.get(iname)!;
                    return {
                      getAll: (val: unknown) => wrap(() =>
                        [...st.rows.values()]
                          .filter((r) => (r as Record<string, unknown>)[kp] === val)
                          .map((v) => structuredClone(v))),
                    };
                  },
                };
              },
            };
            queueMicrotask(() => {
              if (pending === 0 && !aborted) tx.oncomplete?.(new Event('complete'));
            });
            return tx as unknown as IDBTransaction;
          },
          close() {
            closed = true;
            dbEntry.conns.delete(db);
          },
        };
        dbEntry.conns.add(db);
        req.result = db as unknown as IDBDatabase;
        if (created) req.onupgradeneeded?.(new Event('upgradeneeded'));
        req.onsuccess?.(new Event('success'));
      });
      return req as unknown as IDBOpenDBRequest;
    },
  } as unknown as IDBFactory;

  return {
    factory,
    dbs,
    recOps,
    resetOps,
    rawStore: (dbName: string, store: string) => dbs.get(dbName)?.stores.get(store)?.rows,
    setQuotaFailures(n: number, stores?: readonly string[]) {
      quotaLeft = n;
      quotaStores = stores ? new Set(stores) : null;
    },
    setAbortFailures(n: number, stores?: readonly string[]) {
      abortLeft = n;
      abortStores = stores ? new Set(stores) : null;
    },
    evictDb(dbName: string) {
      const entry = dbs.get(dbName);
      if (entry) for (const c of [...entry.conns]) c.forceClose();
      dbs.delete(dbName);
    },
  };
}

const mkMeta = (seq: number, over: Partial<PersistedMeta> = {}): PersistedMeta => ({
  storeId: 'default',
  storeUid: 'uid-1',
  schemaVersion: 1,
  lastSeq: seq,
  lastTxSeq: seq,
  updatedAt: 1000 + seq,
  ...over,
});

const mkNode = (id: string, version = 1, updated_at = 100, tags: readonly string[] = ['msg'], body: JsonObject = { text: id }, owner = 'u1'): NodeRecord => ({
  id,
  tags,
  owner,
  body,
  version,
  updated_at,
});

const mkRow = (table: string, pk: string | number, fields: Readonly<Record<string, SqlScalar>>, version = 1): TableRowRecord => ({
  table,
  pk,
  fields,
  version,
});

const mkEdge = (src: string, dst: string, created_at = 50): EdgeRecord => ({
  src,
  dst: `node:${dst}`,
  kind: 'relates_to',
  created_at,
});

const mkOutbox = (clientOpId: string, nodeId: string, blobRefs?: readonly string[]): OutboxEntry => ({
  clientOpId,
  storeId: 'default',
  door: 'two-way',
  dependsOn: [],
  preconditions: [],
  ops: [{ PatchNode: { id: nodeId, patch: { pinned: true } } }],
  baseSnapshot: {},
  status: 'queued',
  attempts: 0,
  createdAt: 100,
  ...(blobRefs ? { blobRefs } : {}),
});

const mkBlob = (id: string, state: 'cached' | 'staged', pinned: 0 | 1, pinRefs: readonly string[] = []): CachedBlobRecord => ({
  id,
  mime: 'text/plain',
  filename: `${id}.txt`,
  size: 4,
  data: new Blob(['data']),
  state,
  pinned,
  pinRefs,
  createdAt: 1,
  touchedAt: 1,
});

const flush = async (ticks = 8): Promise<void> => {
  for (let i = 0; i < ticks; i++) await Promise.resolve();
};

const maybeGc = (): void => {
  (globalThis as { gc?: () => void }).gc?.();
};

const statsOf = (xs: readonly number[]): { min: number; med: number } => {
  const s = [...xs].sort((a, b) => a - b);
  return { min: s[0]!, med: s[s.length >> 1]! };
};

const withUserAgent = async (ua: string, fn: () => Promise<void>): Promise<void> => {
  const nav = globalThis.navigator as unknown as Record<string, unknown>;
  const prev = Object.getOwnPropertyDescriptor(nav, 'userAgent');
  Object.defineProperty(nav, 'userAgent', { value: ua, configurable: true });
  try {
    await fn();
  } finally {
    if (prev) Object.defineProperty(nav, 'userAgent', prev);
    else delete nav['userAgent'];
  }
};

function makeHarness(opts: {
  nodes?: readonly NodeRecord[];
  rows?: readonly TableRowRecord[];
  headSeq?: number;
  storeUid?: string;
  schemaVersion?: number;
  eventsFloorSeq?: number;
  autoHello?: boolean;
  onRead?: (q: TransportReadQuery) => TransportReadResult;
  onCommit?: (req: Parameters<SyncTransport['commit']>[0]) => Promise<TransportCommitResult>;
} = {}) {
  const reads: TransportReadQuery[] = [];
  const cursors: SyncCursor[] = [];
  let emitFn: ((ev: InboundSyncEvent) => void) | null = null;
  const transport: SyncTransport = {
    connect(cursor, onEvent) {
      cursors.push(cursor);
      emitFn = onEvent;
      if (opts.autoHello !== false) {
        onEvent({
          kind: 'hello',
          storeId: cursor.storeId,
          storeUid: opts.storeUid ?? 'uid-1',
          headSeq: opts.headSeq ?? 0,
          lastTxSeq: opts.headSeq ?? 0,
          schemaVersion: opts.schemaVersion ?? 1,
          ...(opts.eventsFloorSeq !== undefined ? { eventsFloorSeq: opts.eventsFloorSeq } : {}),
        });
      }
    },
    async read(_storeId, q) {
      reads.push(q);
      if (opts.onRead) return opts.onRead(q);
      const asOfSeq = opts.headSeq ?? 0;
      if (q.kind === 'nodes') {
        const items = linearNodes(opts.nodes ?? [], q);
        const lim = q.limit;
        const slice = lim == null ? items : items.slice(0, lim);
        const hasMore = items.length > slice.length;
        return { kind: 'nodes', items: slice, totalExact: items.length, hasMore, nextCursor: hasMore ? 'c1' : null, asOfSeq };
      }
      if (q.kind === 'table') {
        const items = linearRows(opts.rows ?? [], q);
        const lim = q.limit;
        const slice = lim == null ? items : items.slice(0, lim);
        const hasMore = items.length > slice.length;
        return { kind: 'table', items: slice, totalExact: items.length, hasMore, nextCursor: hasMore ? 'c1' : null, asOfSeq };
      }
      if (q.kind === 'node') {
        return { kind: 'node', node: (opts.nodes ?? []).find((n) => n.id === q.id) ?? null, asOfSeq };
      }
      if (q.kind === 'edges') return { kind: 'edges', edges: [], asOfSeq };
      return { kind: 'tag_counts', counts: {}, asOfSeq };
    },
    async commit(req) {
      if (opts.onCommit) return opts.onCommit(req);
      return { ok: true, headSeq: (opts.headSeq ?? 0) + 1 };
    },
  };
  return {
    transport,
    reads,
    cursors,
    emit: (ev: InboundSyncEvent) => {
      assert.ok(emitFn, 'transport not connected');
      emitFn(ev);
    },
  };
}

const refOrd = (v: SqlScalar): number => (v === null ? 0 : typeof v === 'boolean' ? 1 : typeof v === 'number' ? 2 : 3);
const refCmp = (a: SqlScalar, b: SqlScalar): number => {
  const d = refOrd(a) - refOrd(b);
  if (d !== 0) return d;
  if (a === null || b === null) return 0;
  return a > b ? 1 : a < b ? -1 : 0;
};

function linearNodes(all: Iterable<NodeRecord>, sp: NodeQuerySpec): NodeRecord[] {
  const f = sp.orderBy?.field ?? 'updated_at';
  const dir = (sp.orderBy?.dir ?? (f === 'id' ? 'asc' : 'desc')) === 'asc' ? 1 : -1;
  const keyOf = (n: NodeRecord): SqlScalar => {
    const raw: JsonValue | undefined = f === 'id' ? n.id : f === 'updated_at' ? n.updated_at : n.body[f.slice(5)];
    return raw === undefined || raw === null || typeof raw === 'object' ? null : raw;
  };
  return [...all]
    .filter((n) =>
      (sp.owner == null || n.owner === sp.owner) &&
      (!sp.tags || sp.tags.every((t) => n.tags.includes(t))) &&
      (!sp.anyTags?.length || sp.anyTags.some((t) => n.tags.includes(t))) &&
      !sp.excludeTags?.some((t) => n.tags.includes(t)))
    .sort((a, b) => (refCmp(keyOf(a), keyOf(b)) || refCmp(a.id, b.id)) * dir);
}

function matchFilter(fv: SqlScalar, f: TableFilter): boolean {
  switch (f.op) {
    case 'is_null': return fv === null;
    case 'is_not_null': return fv !== null;
    case 'in': return fv !== null && f.vals.includes(fv);
    case 'like': return typeof fv === 'string' && typeof f.val === 'string' && sqlLike(fv, f.val);
    case 'eq': return fv !== null && f.val !== null && refCmp(fv, f.val) === 0;
    case 'ne': return fv === null || f.val === null ? fv !== f.val : refCmp(fv, f.val) !== 0;
    case 'lt': return fv !== null && f.val !== null && refCmp(fv, f.val) < 0;
    case 'lte': return fv !== null && f.val !== null && refCmp(fv, f.val) <= 0;
    case 'gt': return fv !== null && f.val !== null && refCmp(fv, f.val) > 0;
    case 'gte': return fv !== null && f.val !== null && refCmp(fv, f.val) >= 0;
  }
}

function linearRows(all: Iterable<TableRowRecord>, sp: TableQuerySpec): TableRowRecord[] {
  const flt = sp.filters ?? [];
  const ord = sp.orderBy ?? [];
  return [...all]
    .filter((r) => r.table === sp.table && flt.every((f) => matchFilter(r.fields[f.col] ?? null, f)))
    .sort((a, b) => {
      for (const o of ord) {
        const c = refCmp(a.fields[o.col] ?? null, b.fields[o.col] ?? null);
        if (c !== 0) return o.dir === 'asc' ? c : -c;
      }
      return refCmp(a.pk, b.pk);
    });
}

describe('S2a: incremental dirty IDB checkpoints & safety', () => {
  it('writes only dirty upserts and deleted keys with zero rs.clear(), prevents ghost deletes, and handles cross-tab writes', async () => {
    const fake = makeFakeIdb();
    const idb = createIdbStorage({ instanceId: 'i1', principalHash: 'p1', storeId: 'default', indexedDB: fake.factory });
    const n1 = mkNode('n1', 1, 10);
    const n2 = mkNode('n2', 1, 20);
    const n3 = mkNode('n3', 1, 30);
    const n4 = mkNode('n4', 1, 40);
    const r1 = mkRow('kv', 1, { v: 'int' });
    const r2 = mkRow('kv', '1', { v: 'str' });
    const e1 = mkEdge('n1', 'n2');

    await idb.saveCheckpoint({ meta: mkMeta(1), nodes: [n1, n2, n3, n4], rows: [r1, r2], edges: [e1] });
    assert.equal(fake.recOps.clears, 0);
    assert.equal(fake.recOps.puts, 7);
    assert.equal(fake.recOps.deletes, 0);
    assert.equal(idb.dirty, false);

    // Full-dump checkpoint: n1 same ref, n2 cloned identical JSON, n3 updated, n4 deleted.
    fake.resetOps();
    const n3v2 = mkNode('n3', 2, 35, ['msg'], { text: 'n3-v2' });
    await idb.saveCheckpoint({
      meta: mkMeta(2),
      nodes: [n1, structuredClone(n2), n3v2],
      rows: [r1, r2],
      edges: [e1],
    });
    assert.equal(fake.recOps.clears, 0);
    assert.deepEqual(fake.recOps.putKeys, ['node:n3']);
    assert.deepEqual(fake.recOps.deleteKeys, ['node:n4']);

    // Explicit incremental checkpoint: add n5, tombstone n2, delete r1 + e1.
    fake.resetOps();
    const n5 = mkNode('n5', 1, 50);
    await idb.saveCheckpoint({
      meta: mkMeta(3, { completeScopes: ['*'] }),
      nodes: [n5, { ...n2, deleted: true }],
      rows: [],
      edges: [],
      incremental: true,
      deletedKeys: ['row:kv:1', 'edge:n1:relates_to:node:n2'],
    });
    assert.equal(fake.recOps.clears, 0);
    assert.deepEqual(fake.recOps.putKeys, ['node:n5']);
    assert.deepEqual(fake.recOps.deleteKeys.sort(), ['edge:n1:relates_to:node:n2', 'node:n2', 'row:kv:1']);
    idb.close();

    // Fresh reload: zero ghosts, and first post-reload createState flush writes 0 unchanged records.
    const idb2 = createIdbStorage({ instanceId: 'i1', principalHash: 'p1', storeId: 'default', indexedDB: fake.factory });
    const dump = await idb2.load();
    assert.deepEqual(dump.nodes.map((n) => n.id).sort(), ['n1', 'n3', 'n5']);
    assert.equal(dump.nodes.find((n) => n.id === 'n3')?.version, 2);
    assert.deepEqual(dump.rows.map((r) => r.pk), ['1']);
    assert.equal(dump.edges.length, 0);

    fake.resetOps();
    const h = makeHarness({ headSeq: 3 });
    const st = createState({ transport: h.transport, storage: idb2, channelFactory: null, url: null });
    await st.ready;
    await st.flushCheckpoint();
    assert.equal(fake.recOps.clears, 0);
    assert.equal(fake.recOps.puts, 0);
    assert.equal(fake.recOps.deletes, 0);
    st.dispose();

    // Cross-tab divergence: Tab B writes while Tab A is open.
    const tabA = createIdbStorage({ instanceId: 'i1', principalHash: 'p1', storeId: 'default', indexedDB: fake.factory });
    const tabB = createIdbStorage({ instanceId: 'i1', principalHash: 'p1', storeId: 'default', indexedDB: fake.factory });
    await tabA.load();
    await tabB.load();
    await tabB.saveCheckpoint({ meta: mkMeta(4), nodes: [mkNode('b-only', 1, 60)], rows: [], edges: [], incremental: true });
    await tabA.saveCheckpoint({ meta: mkMeta(4, { completeScopes: ['*'] }), nodes: [mkNode('a-only', 1, 70)], rows: [], edges: [], incremental: true });
    const afterInc = createIdbStorage({ instanceId: 'i1', principalHash: 'p1', storeId: 'default', indexedDB: fake.factory });
    assert.equal((await afterInc.load()).meta?.truncated, true);
    afterInc.close();

    // Tab B full checkpoint after Tab A wrote reconciles without leaving a-only ghost.
    await tabB.saveCheckpoint({ meta: mkMeta(5, { completeScopes: ['*'] }), nodes: [n1], rows: [], edges: [] });
    tabA.close();
    tabB.close();
    const afterFull = createIdbStorage({ instanceId: 'i1', principalHash: 'p1', storeId: 'default', indexedDB: fake.factory });
    const fullDump = await afterFull.load();
    assert.deepEqual(fullDump.nodes.map((n) => n.id), ['n1']);
    assert.equal(fullDump.meta?.truncated, undefined);
    afterFull.close();
  });

  it('preserves dirty/deleted tracking across aborted IDB transactions and retries cleanly', async () => {
    const fake = makeFakeIdb();
    const idb = createIdbStorage({ instanceId: 'i2', principalHash: 'p1', storeId: 'default', indexedDB: fake.factory });
    await idb.saveCheckpoint({ meta: mkMeta(1), nodes: [mkNode('n1'), mkNode('n2')], rows: [], edges: [] });

    // 1. Abort incremental upsert + delete + edge.
    fake.setAbortFailures(1, ['records']);
    await idb.saveCheckpoint({
      meta: mkMeta(2),
      nodes: [mkNode('n3', 1, 30)],
      rows: [],
      edges: [mkEdge('n1', 'n3')],
      incremental: true,
      deletedKeys: ['node:n2'],
    });
    assert.equal(idb.dirty, true);
    assert.equal(idb.degraded, true);
    assert.deepEqual([...(fake.rawStore(idb.dbName, 'records')?.keys() ?? [])].sort(), ['node:n1', 'node:n2']);

    // Retry sending only n4: pending n3 upsert, edge upsert, and n2 delete must all replay.
    await idb.saveCheckpoint({
      meta: mkMeta(3),
      nodes: [mkNode('n4', 1, 40)],
      rows: [],
      edges: [],
      incremental: true,
    });
    assert.equal(idb.dirty, false);
    assert.equal(idb.degraded, false);

    // 2. Abort full checkpoint deleting n3 & n4, then retry with empty incremental delta.
    fake.setAbortFailures(1, ['records']);
    await idb.saveCheckpoint({ meta: mkMeta(4), nodes: [mkNode('n1', 2, 50)], rows: [], edges: [] });
    assert.equal(idb.dirty, true);
    assert.equal(idb.degraded, true);
    await idb.saveCheckpoint({ meta: mkMeta(4), nodes: [], rows: [], edges: [], incremental: true });
    assert.equal(idb.dirty, false);
    assert.equal(idb.degraded, false);

    // 3. Abort meta-only checkpoint (0 record changes).
    fake.setAbortFailures(1, ['meta']);
    await idb.saveCheckpoint({ meta: mkMeta(5), nodes: [], rows: [], edges: [], incremental: true });
    assert.equal(idb.dirty, true);
    await idb.saveCheckpoint({ meta: mkMeta(5), nodes: [], rows: [], edges: [], incremental: true });
    assert.equal(idb.dirty, false);
    idb.close();

    const check = createIdbStorage({ instanceId: 'i2', principalHash: 'p1', storeId: 'default', indexedDB: fake.factory });
    const d = await check.load();
    assert.equal(d.meta?.lastSeq, 5);
    assert.deepEqual(d.nodes.map((n) => [n.id, n.version]), [['n1', 2]]);
    assert.equal(d.edges.length, 0);

    // 4. createState.flushCheckpoint() retries after aborted IDB tx and clears storageDegraded.
    const h = makeHarness({ headSeq: 5 });
    const st = createState({ transport: h.transport, storage: check, channelFactory: null, url: null, checkpointDebounceMs: 60_000 });
    await st.ready;
    h.emit({ kind: 'delta', txSeq: 6, lastSeq: 6, ops: [{ kind: 'put_node', node: mkNode('n6', 1, 60) }, { kind: 'delete_node', id: 'n1' }] });
    fake.setAbortFailures(1, ['records']);
    await st.flushCheckpoint();
    assert.equal(st.sync.value.storageDegraded, true);
    assert.equal(check.dirty, true);
    await st.flushCheckpoint();
    assert.equal(st.sync.value.storageDegraded, false);
    assert.equal(check.dirty, false);
    st.dispose();

    const check2 = createIdbStorage({ instanceId: 'i2', principalHash: 'p1', storeId: 'default', indexedDB: fake.factory });
    assert.deepEqual((await check2.load()).nodes.map((n) => n.id), ['n6']);
    check2.close();

    // 5. Rejecting custom StateStorage keeps checkpoint dirty for retry.
    let failOnce = true;
    let savedSeq = -1;
    const custom: StateStorage = {
      load: async () => ({ meta: null, nodes: [], rows: [], edges: [], outbox: [], localPersisted: {} }),
      saveCheckpoint: async (cp) => {
        if (failOnce) { failOnce = false; throw new Error('disk busy'); }
        savedSeq = cp.meta.lastSeq;
      },
      saveOutbox: async () => {},
      saveLocal: async () => {},
      clearRemoteCache: async () => {},
      purge: async () => {},
      close: () => {},
    };
    const h2 = makeHarness({ headSeq: 9 });
    const st2 = createState({ transport: h2.transport, storage: custom, channelFactory: null, url: null, checkpointDebounceMs: 60_000 });
    await st2.ready;
    await st2.flushCheckpoint();
    assert.equal(savedSeq, -1);
    await st2.flushCheckpoint();
    assert.equal(savedSeq, 9);
    st2.dispose();
  });

  it('preserves outbox/drafts/staged blobs across QuotaExceededError, schemaVersion bump, and cold eviction', async () => {
    const seed = async (fake: ReturnType<typeof makeFakeIdb>, inst: string) => {
      const idb = createIdbStorage({ instanceId: inst, principalHash: 'p1', storeId: 'default', schemaVersion: 1, indexedDB: fake.factory });
      await idb.runWrite((db) => new Promise<void>((ok, no) => {
        const tx = db.transaction(['blobs', 'pages', 'drafts'], 'readwrite');
        tx.objectStore('blobs').put(mkBlob('b-staged-pin', 'staged', 1, ['op:op1']));
        tx.objectStore('blobs').put(mkBlob('b-staged-unpin', 'staged', 0, []));
        tx.objectStore('blobs').put(mkBlob('b-cached', 'cached', 0, []));
        tx.objectStore('pages').put({ key: 'p-pin', scopeKey: 's', kind: 'snap', pinned: 1, touchedAt: 1, bytes: 8, payload: {} });
        tx.objectStore('pages').put({ key: 'p-free', scopeKey: 's', kind: 'feed', pinned: 0, touchedAt: 2, bytes: 8, payload: {} });
        tx.objectStore('drafts').put({ key: 'd1', text: 'keep-draft' });
        tx.oncomplete = () => ok();
        tx.onabort = () => no(tx.error);
      }));
      await idb.saveOutbox([mkOutbox('op1', 'n-pin', ['b-staged-pin'])]);
      await idb.saveLocal('pref', 'dark');
      return idb;
    };

    const assertProtected = (fake: ReturnType<typeof makeFakeIdb>, dbName: string): void => {
      assert.equal(fake.rawStore(dbName, 'outbox')?.size, 1);
      assert.equal(fake.rawStore(dbName, 'drafts')?.has('d1'), true);
      assert.equal(fake.rawStore(dbName, 'local')?.has('pref'), true);
      assert.equal(fake.rawStore(dbName, 'blobs')?.has('b-staged-pin'), true);
      assert.equal(fake.rawStore(dbName, 'blobs')?.has('b-staged-unpin'), true);
      assert.equal(fake.rawStore(dbName, 'pages')?.has('p-pin'), true);
    };

    // Step-3 quota recovery marks meta.truncated = true and preserves protected stores.
    const fake = makeFakeIdb();
    const q3 = await seed(fake, 'q3');
    fake.setQuotaFailures(3, ['records']);
    await q3.saveCheckpoint({
      meta: mkMeta(2, { completeScopes: ['*'] }),
      nodes: [mkNode('n-pin', 1, 1), mkNode('n-a', 1, 2), mkNode('n-b', 1, 3), mkNode('n-c', 1, 4)],
      rows: [],
      edges: [],
    });
    assert.equal(q3.degraded, false);
    assertProtected(fake, q3.dbName);
    assert.equal(fake.rawStore(q3.dbName, 'blobs')?.has('b-cached'), false);
    assert.equal(fake.rawStore(q3.dbName, 'pages')?.has('p-free'), false);
    const q3Dump = await q3.load();
    assert.equal(q3Dump.meta?.truncated, true);
    assert.ok(q3Dump.nodes.some((n) => n.id === 'n-pin'));
    assert.equal((await q3.stats()).stagedBlobs.count, 2);

    // Step-3 quota triggered by saveLocal also marks existing meta.truncated = true.
    await q3.saveCheckpoint({ meta: mkMeta(3, { completeScopes: ['*'] }), nodes: [mkNode('n-pin', 1, 1), mkNode('n-d', 1, 5)], rows: [], edges: [] });
    fake.setQuotaFailures(3, ['local']);
    await q3.saveLocal('pref2', 'ok');
    assert.equal((await q3.load()).meta?.truncated, true);

    // Step-4 quota clears meta and unpinned records while keeping outbox-pinned record + staged blobs.
    fake.setQuotaFailures(4, ['records']);
    await q3.saveCheckpoint({ meta: mkMeta(4), nodes: [mkNode('n-pin', 2, 10), mkNode('n-e', 1, 20)], rows: [], edges: [] });
    assertProtected(fake, q3.dbName);
    const q4Dump = await q3.load();
    assert.equal(q4Dump.meta, null);
    assert.deepEqual(q4Dump.nodes.map((n) => n.id), ['n-pin']);

    // Exhausted 5-failure quota keeps dirty=true, degraded=true, and retries cleanly once space frees.
    fake.setQuotaFailures(5, ['records']);
    await q3.saveCheckpoint({ meta: mkMeta(5), nodes: [mkNode('n-pin', 3, 30), mkNode('n-f', 1, 40)], rows: [], edges: [], incremental: true });
    assert.equal(q3.degraded, true);
    assert.equal(q3.dirty, true);
    assertProtected(fake, q3.dbName);
    await q3.saveCheckpoint({ meta: mkMeta(5), nodes: [], rows: [], edges: [], incremental: true });
    assert.equal(q3.degraded, false);
    assert.equal(q3.dirty, false);
    assert.deepEqual((await q3.load()).nodes.map((n) => n.id).sort(), ['n-f', 'n-pin']);

    // schemaVersion bump v1 -> v2 clears stale cache & boot_snapshot, preserving outbox/drafts/local/staged.
    await q3.saveBootSnapshot({ viewId: 'chat', meta: mkMeta(5), nodes: [mkNode('n-f')], rows: [], edges: [] });
    q3.close();
    const v2 = createIdbStorage({ instanceId: 'q3', principalHash: 'p1', storeId: 'default', schemaVersion: 2, indexedDB: fake.factory });
    const v2Dump = await v2.load('chat');
    assert.equal(v2Dump.meta, null);
    assert.equal(v2Dump.nodes.length, 0);
    assert.equal(await v2.loadBootSnapshot('chat'), null);
    assertProtected(fake, v2.dbName);

    // Cold/evicted IDB (backing DB wiped while connection closes): incremental marks truncated, full re-hydrates.
    await v2.saveCheckpoint({ meta: mkMeta(10, { schemaVersion: 2, completeScopes: ['*'] }), nodes: [mkNode('x1'), mkNode('x2')], rows: [], edges: [] });
    fake.evictDb(v2.dbName);
    await v2.saveCheckpoint({ meta: mkMeta(11, { schemaVersion: 2, completeScopes: ['*'] }), nodes: [mkNode('x3')], rows: [], edges: [], incremental: true });
    const postEvict = await v2.load();
    assert.equal(postEvict.meta?.truncated, true);
    assert.deepEqual(postEvict.nodes.map((n) => n.id), ['x3']);
    await v2.saveCheckpoint({ meta: mkMeta(12, { schemaVersion: 2, completeScopes: ['*'] }), nodes: [mkNode('x1'), mkNode('x2'), mkNode('x3')], rows: [], edges: [] });
    const rehydrated = await v2.load();
    assert.equal(rehydrated.meta?.truncated, undefined);
    assert.deepEqual(rehydrated.nodes.map((n) => n.id).sort(), ['x1', 'x2', 'x3']);

    // Corrupt meta.completeScopes is rejected fail-closed.
    fake.rawStore(v2.dbName, 'meta')!.set('m', { key: 'm', v: { ...mkMeta(12, { schemaVersion: 2 }), completeScopes: [123] } });
    assert.equal((await v2.load()).meta, null);
    v2.close();
  });

  it('enforces bounded 10k desktop / 5k mobile record caps and incremental LRU pruning', async () => {
    const makeBatch = (count: number): NodeRecord[] =>
      Array.from({ length: count }, (_, i) => mkNode(`n-${i}`, 1, i, ['m'], { i }));

    await withUserAgent('Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/130.0', async () => {
      const desk = createIdbStorage({ instanceId: 'cap', principalHash: 'd', storeId: 'default', indexedDB: null });
      await desk.saveOutbox([mkOutbox('op-pin', 'n-0')]);
      await desk.saveCheckpoint({ meta: mkMeta(1, { completeScopes: ['*'] }), nodes: makeBatch(10_050), rows: [], edges: [] });
      const d = await desk.load();
      assert.equal(d.nodes.length, 10_000);
      assert.equal(d.meta?.truncated, true);
      const ids = new Set(d.nodes.map((n) => n.id));
      assert.equal(ids.has('n-0'), true);
      assert.equal(ids.has('n-1'), false);
      assert.equal(ids.has('n-50'), false);
      assert.equal(ids.has('n-51'), true);
      assert.equal(ids.has('n-10049'), true);
      desk.close();
    });

    for (const ua of [
      'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 Mobile/15E148',
      'Mozilla/5.0 (Linux; Android 15; Pixel 9) AppleWebKit/537.36 Chrome/130.0 Mobile Safari/537.36',
    ]) {
      await withUserAgent(ua, async () => {
        const mob = createIdbStorage({ instanceId: 'cap', principalHash: 'm', storeId: 'default', indexedDB: null });
        await mob.saveCheckpoint({ meta: mkMeta(1, { completeScopes: ['*'] }), nodes: makeBatch(5_050), rows: [], edges: [] });
        const d = await mob.load();
        assert.equal(d.nodes.length, 5_000);
        assert.equal(d.meta?.truncated, true);
        const ids = new Set(d.nodes.map((n) => n.id));
        assert.equal(ids.has('n-49'), false);
        assert.equal(ids.has('n-50'), true);
        assert.equal(ids.has('n-5049'), true);
        mob.close();
      });
    }

    // Incremental pruning on IDB uses explicit deletes (0 clear) and respects outbox + pinnedKeys.
    const fake = makeFakeIdb();
    const idb = createIdbStorage({ instanceId: 'cap', principalHash: 'inc', storeId: 'default', maxRecords: 4, indexedDB: fake.factory });
    await idb.saveOutbox([mkOutbox('op0', 'n0')]);
    await idb.saveCheckpoint({
      meta: mkMeta(1, { completeScopes: ['*'] }),
      nodes: [mkNode('n0', 1, 1), mkNode('n1', 1, 2), mkNode('n2', 1, 3), mkNode('n3', 1, 4)],
      rows: [],
      edges: [],
    });
    fake.resetOps();
    await idb.saveCheckpoint({
      meta: mkMeta(2, { completeScopes: ['*'] }),
      nodes: [mkNode('n4', 1, 5), mkNode('n5', 1, 6)],
      rows: [],
      edges: [],
      incremental: true,
      pinnedKeys: ['node:n1'],
    });
    assert.equal(fake.recOps.clears, 0);
    assert.deepEqual(fake.recOps.deleteKeys.sort(), ['node:n2', 'node:n3']);
    assert.deepEqual(fake.recOps.putKeys.sort(), ['node:n4', 'node:n5']);
    idb.close();

    const reloaded = createIdbStorage({ instanceId: 'cap', principalHash: 'inc', storeId: 'default', indexedDB: fake.factory });
    const rd = await reloaded.load();
    assert.equal(rd.meta?.truncated, true);
    assert.deepEqual(rd.nodes.map((n) => n.id).sort(), ['n0', 'n1', 'n4', 'n5']);
    reloaded.close();
  });
});

describe('S2a: single-pass O(N) encodeBootSnapshot', () => {
  it('respects caller rank ordering, UTF-8 boundaries, strict <= 512 KiB CRC32 cap, and <= 10 ms at 10k nodes', (t) => {
    const meta = mkMeta(100, { completeScopes: ['*'] });
    const small: BootSnapshot = {
      viewId: 'chat',
      meta,
      nodes: [mkNode('nan'), mkNode('lo1'), mkNode('inf'), mkNode('neg'), mkNode('lo2'), mkNode('hi')],
      rows: [mkRow('t', 'b', { x: 1 }), mkRow('t', 'a', { x: 2 })],
      edges: [mkEdge('b', 'c'), mkEdge('a', 'b')],
    };
    const ranks: Record<string, number> = { neg: -Infinity, hi: 0, lo1: 1, lo2: 1, inf: Infinity, nan: Number.NaN };
    const smallDec = decodeBootSnapshot(encodeBootSnapshot(small, {
      rankNode: (n) => ranks[n.id]!,
      rankRow: (r) => (r.pk === 'a' ? 0 : 1),
      rankEdge: (e) => (e.src === 'a' ? 0 : 1),
    }));
    assert.ok(smallDec);
    assert.equal(smallDec.truncated, false);
    assert.deepEqual(smallDec.nodes.map((n) => n.id), ['neg', 'hi', 'lo1', 'lo2', 'nan', 'inf']);
    assert.deepEqual(smallDec.rows.map((r) => r.pk), ['a', 'b']);
    assert.deepEqual(smallDec.edges.map((e) => e.src), ['a', 'b']);

    // Blank viewId and oversize header fail loudly.
    assert.throws(() => encodeBootSnapshot({ ...small, viewId: '   ' }));
    assert.throws(() => encodeBootSnapshot({ viewId: 'v'.repeat(MAX_BOOT_SNAPSHOT_BYTES), meta, nodes: [], rows: [], edges: [] }));

    // 10k ASCII + active-channel ranking + 10k multibyte CJK/emoji surrogate pairs.
    const nodes10k = Array.from({ length: 10_000 }, (_, i) =>
      mkNode(`n-${i}`, 1, 1000 + i, [`ch:${i % 20}`, i % 2 ? 'msg' : 'even', i % 2 ? 'odd' : 'msg'], { text: `hello message ${i}`, n: i }, `u${i % 5}`));
    const rankActive = (n: NodeRecord): number => (n.tags[0] === 'ch:3' ? 0 : 1);
    const rankedBytes = encodeBootSnapshot({ viewId: 'chat', meta, nodes: nodes10k, rows: [], edges: [] }, { rankNode: rankActive });
    assert.ok(rankedBytes.byteLength <= MAX_BOOT_SNAPSHOT_BYTES);
    const rankedDec = decodeBootSnapshot(rankedBytes);
    assert.ok(rankedDec && rankedDec.truncated === true);
    assert.equal(rankedDec.nodes.slice(0, 500).every((n) => n.tags[0] === 'ch:3'), true);
    assert.ok(rankedDec.nodes.length > 500 && rankedDec.nodes.length < 10_000);

    // 1-bit flip fails CRC32.
    const flipped = rankedBytes.slice();
    flipped[flipped.byteLength >> 1] = flipped[flipped.byteLength >> 1]! ^ 1;
    assert.equal(decodeBootSnapshot(flipped), null);

    const utf8Nodes = Array.from({ length: 10_000 }, (_, i) =>
      mkNode(`u-${i}`, 1, 1000 + i, ['msg'], { text: `你好世界🚀✨ ${i}` }));
    const utf8Bytes = encodeBootSnapshot({ viewId: 'chat', meta, nodes: utf8Nodes, rows: [], edges: [] });
    assert.ok(utf8Bytes.byteLength <= MAX_BOOT_SNAPSHOT_BYTES);
    const utf8Dec = decodeBootSnapshot(utf8Bytes);
    assert.ok(utf8Dec && utf8Dec.truncated === true && utf8Dec.nodes.length > 1000);

    // Corrupt completeScopes inside a valid-CRC snapshot is rejected by decodeBootSnapshot.
    const badMetaBytes = encodeBootSnapshot({
      viewId: 'chat',
      meta: { ...meta, completeScopes: ['ok', 42 as unknown as string] },
      nodes: [],
      rows: [],
      edges: [],
    });
    assert.equal(decodeBootSnapshot(badMetaBytes), null);

    // Timing at 10k nodes (5 warmup + 15 measured runs).
    const snap10k: BootSnapshot = { viewId: 'chat', meta, nodes: nodes10k, rows: [], edges: [] };
    for (let i = 0; i < 5; i++) {
      encodeBootSnapshot(snap10k);
      encodeBootSnapshot(snap10k, { rankNode: rankActive });
    }
    const unrankedMs: number[] = [];
    const rankedMs: number[] = [];
    for (let i = 0; i < 15; i++) {
      maybeGc();
      let t0 = performance.now();
      encodeBootSnapshot(snap10k);
      unrankedMs.push(performance.now() - t0);
      t0 = performance.now();
      encodeBootSnapshot(snap10k, { rankNode: rankActive });
      rankedMs.push(performance.now() - t0);
    }
    const u = statsOf(unrankedMs);
    const r = statsOf(rankedMs);
    t.diagnostic(`encodeBootSnapshot 10k: unranked min=${u.min.toFixed(2)}ms med=${u.med.toFixed(2)}ms, ranked min=${r.min.toFixed(2)}ms med=${r.med.toFixed(2)}ms, bytes=${rankedBytes.byteLength}, utf8Bytes=${utf8Bytes.byteLength}`);
    assert.ok(u.med <= 10, `unranked encodeBootSnapshot 10k median ${u.med.toFixed(2)}ms > 10ms`);
    assert.ok(r.med <= 10, `ranked encodeBootSnapshot 10k median ${r.med.toFixed(2)}ms > 10ms`);
  });
});

describe('S2a: seq-gated warm hello refetch skipping', () => {
  it('skips refetch strictly when seq === headSeq and prior hydration is complete/untruncated', async () => {
    const nodes = [mkNode('a1', 1, 10, ['a']), mkNode('a2', 1, 20, ['a']), mkNode('b1', 1, 30, ['b'])];
    const rows = [mkRow('jobs', 1, { status: 'open' })];
    const fake = makeFakeIdb();

    // Cold boot hydrates and persists completeScopes for tags:['a'], limit:5 (under cap), limit:2 (at cap), limit:1 (hasMore), and jobs.
    const idb1 = createIdbStorage({ instanceId: 'w1', principalHash: 'p1', storeId: 'default', indexedDB: fake.factory });
    const h1 = makeHarness({ nodes, rows, headSeq: 10 });
    const st1 = createState({ transport: h1.transport, storage: idb1, channelFactory: null, url: null, checkpointDebounceMs: 60_000 });
    const ac1 = new AbortController();
    st1.query({ kind: 'nodes', tags: ['a'] }, { signal: ac1.signal });
    st1.query({ kind: 'nodes', tags: ['a'], limit: 5 }, { signal: ac1.signal });
    st1.query({ kind: 'nodes', tags: ['a'], limit: 2 }, { signal: ac1.signal });
    st1.query({ kind: 'nodes', tags: ['a'], limit: 1 }, { signal: ac1.signal });
    st1.queryTable({ kind: 'table', table: 'jobs' }, { signal: ac1.signal });
    await st1.ready;
    await flush();
    assert.equal(h1.reads.length, 5);
    await st1.flushCheckpoint();
    ac1.abort();
    st1.dispose();

    // Warm reload at exact seq === 10: pre-ready & post-ready matching queries skip refetch (0 reads).
    const idb2 = createIdbStorage({ instanceId: 'w1', principalHash: 'p1', storeId: 'default', indexedDB: fake.factory });
    const h2 = makeHarness({ nodes, rows, headSeq: 10 });
    const st2 = createState({ transport: h2.transport, storage: idb2, channelFactory: null, url: null, checkpointDebounceMs: 60_000 });
    const ac2 = new AbortController();
    const qPre = st2.query({ kind: 'nodes', tags: ['a'] }, { signal: ac2.signal });
    await st2.ready;
    const qLim5 = st2.query({ kind: 'nodes', tags: ['a'], limit: 5 }, { signal: ac2.signal });
    const qJobs = st2.queryTable({ kind: 'table', table: 'jobs' }, { signal: ac2.signal });
    await flush();
    assert.equal(h2.reads.length, 0);
    assert.equal(qPre.value.completeness, 'complete');
    assert.deepEqual(qPre.value.items.map((n) => n.id), ['a2', 'a1']);
    assert.equal(qLim5.value.completeness, 'complete');
    assert.equal(qJobs.value.completeness, 'complete');
    assert.equal(qJobs.value.items.length, 1);

    // Filter change, cursor, hasMore:true (limit:1), and at-cap limit:2 all refetch.
    st2.query({ kind: 'nodes', tags: ['b'] }, { signal: ac2.signal });
    st2.query({ kind: 'nodes', tags: ['a'], owner: 'u1' }, { signal: ac2.signal });
    st2.query({ kind: 'nodes', tags: ['a'], cursor: 'c1' }, { signal: ac2.signal });
    st2.query({ kind: 'nodes', tags: ['a'], limit: 1 }, { signal: ac2.signal });
    st2.query({ kind: 'nodes', tags: ['a'], limit: 2 }, { signal: ac2.signal });
    st2.queryTable({ kind: 'table', table: 'jobs', filters: [{ op: 'eq', col: 'status', val: 'open' }] }, { signal: ac2.signal });
    await flush();
    assert.equal(h2.reads.length, 6);

    // Live reconnect with seq advance uses incremental replay (0 full refetch) on already-loaded queries.
    h2.reads.length = 0;
    h2.emit({ kind: 'hello', storeId: 'default', storeUid: 'uid-1', headSeq: 11, lastTxSeq: 11, schemaVersion: 1 });
    h2.emit({ kind: 'delta', txSeq: 11, lastSeq: 11, ops: [{ kind: 'put_node', node: mkNode('a3', 1, 40, ['a']) }] });
    await flush();
    assert.equal(h2.reads.length, 0);
    assert.deepEqual(qPre.value.items.map((n) => n.id), ['a3', 'a2', 'a1']);

    // Uncached set_tags after closing query invalidates completeScopes for next checkpoint.
    ac2.abort();
    h2.emit({ kind: 'delta', txSeq: 12, lastSeq: 12, ops: [{ kind: 'set_tags', id: 'uncached-1', tags: ['a'], version: 2, updated_at: 50 }] });
    await st2.flushCheckpoint();
    st2.dispose();
    const idb2b = createIdbStorage({ instanceId: 'w1', principalHash: 'p1', storeId: 'default', indexedDB: fake.factory });
    assert.equal((await idb2b.load()).meta?.completeScopes, undefined);
    idb2b.close();

    // Helper for warm-reload refetch cases.
    const countReloadReads = async (
      dump: PersistedCacheDump,
      hOpts: Parameters<typeof makeHarness>[0],
      cfgSchema = 1,
    ): Promise<{ reads: number; sinceSeq: number }> => {
      const stg: StateStorage = {
        load: async () => structuredClone(dump),
        saveCheckpoint: async () => {},
        saveOutbox: async () => {},
        saveLocal: async () => {},
        clearRemoteCache: async () => {},
        purge: async () => {},
        close: () => {},
      };
      const h = makeHarness({ nodes, rows, ...hOpts });
      const st = createState({ transport: h.transport, storage: stg, schemaVersion: cfgSchema, channelFactory: null, url: null });
      const ac = new AbortController();
      st.query({ kind: 'nodes' }, { signal: ac.signal });
      await st.ready;
      await flush(16);
      ac.abort();
      st.dispose();
      return { reads: h.reads.length, sinceSeq: h.cursors[0]?.sinceSeq ?? -1 };
    };

    const completeDump: PersistedCacheDump = {
      meta: mkMeta(10, { completeScopes: ['*'] }),
      nodes,
      rows: [],
      edges: [],
      outbox: [],
      localPersisted: {},
    };
    assert.equal((await countReloadReads(completeDump, { headSeq: 10 })).reads, 0);
    // seq advance on warm reload sends sinceSeq=10 and refetches.
    const adv = await countReloadReads(completeDump, { headSeq: 12 });
    assert.equal(adv.sinceSeq, 10);
    assert.ok(adv.reads >= 1);
    // Gap (eventsFloorSeq > seq) and cursor_ahead (seq > headSeq).
    assert.ok((await countReloadReads(completeDump, { headSeq: 15, eventsFloorSeq: 12 })).reads >= 1);
    assert.ok((await countReloadReads(completeDump, { headSeq: 8 })).reads >= 1);
    // Truncated checkpoint.
    assert.ok((await countReloadReads({ ...completeDump, meta: mkMeta(10, { completeScopes: ['*'], truncated: true }) }, { headSeq: 10 })).reads >= 1);
    // Cold cache (meta: null, and storeUid: null at seq 0).
    assert.ok((await countReloadReads({ ...completeDump, meta: null, nodes: [] }, { headSeq: 0 })).reads >= 1);
    assert.ok((await countReloadReads({ ...completeDump, meta: mkMeta(0, { storeUid: null, completeScopes: ['*'] }), nodes: [] }, { headSeq: 0 })).reads >= 1);
    // schemaVersion bump (client and server) and storeUid change.
    assert.ok((await countReloadReads(completeDump, { headSeq: 10, schemaVersion: 2 }, 2)).reads >= 1);
    assert.ok((await countReloadReads(completeDump, { headSeq: 10, schemaVersion: 2 }, 1)).reads >= 1);
    assert.ok((await countReloadReads(completeDump, { headSeq: 10, storeUid: 'uid-2' }, 1)).reads >= 1);

    // Two-phase boot_snapshot: stays partial-cache during Phase 1, completes with 0 reads on clean Phase 2,
    // and refetches when Phase 2 is truncated or at a mismatched seq.
    for (const p2Meta of [
      mkMeta(10, { completeScopes: ['*'] }),
      mkMeta(10, { completeScopes: ['*'], truncated: true }),
      mkMeta(9, { completeScopes: ['*'] }),
    ]) {
      let release!: () => void;
      const gate = new Promise<void>((r) => { release = r; });
      const stg: StateStorage = {
        load: async (viewId) => {
          if (viewId) return { ...completeDump, nodes: [nodes[0]!], fromBootSnapshot: true };
          await gate;
          return { ...completeDump, meta: p2Meta };
        },
        saveCheckpoint: async () => {},
        saveOutbox: async () => {},
        saveLocal: async () => {},
        clearRemoteCache: async () => {},
        purge: async () => {},
        close: () => {},
      };
      const q = createQueue();
      const h = makeHarness({ nodes, headSeq: 10 });
      const st = createState({ transport: h.transport, storage: stg, queue: q, viewId: 'chat', channelFactory: null, url: null });
      const ac = new AbortController();
      const lq = st.query({ kind: 'nodes' }, { signal: ac.signal });
      await st.ready;
      await flush();
      assert.equal(h.reads.length, 0);
      assert.equal(lq.value.completeness, 'partial-cache');
      q.flushSync();
      release();
      await flush(16);
      const expectSkip = !p2Meta.truncated && p2Meta.lastSeq === 10;
      assert.equal(h.reads.length, expectSkip ? 0 : 1);
      assert.equal(lq.value.completeness, 'complete');
      assert.equal(lq.value.items.length, 3);
      ac.abort();
      st.dispose();
      q.dispose();
    }
  });
});

describe('S2a: byTag/byTable index parity & 10k-scale performance', () => {
  it('matches linear scan bit-for-bit across tag normalization, deltas, deletes, and remote|pending|local overlays', async () => {
    // Own __proto__ nested object in clE must not mutate prototype.
    const protoBody = JSON.parse('{"__proto__":{"polluted":true},"ok":1}') as JsonObject;
    const cloned = stateOps.clE(mkNode('p', 1, 1, ['  Foo Bar ', 'http://bad', 'a:::b'], protoBody)) as NodeRecord;
    assert.equal(Object.getPrototypeOf(cloned.body), Object.prototype);
    assert.equal(Object.hasOwn(cloned.body, '__proto__'), true);
    assert.deepEqual(cloned.tags, ['foo-bar']);

    // Empty bucket cleanup in mkIdx.
    const ix = stateOps.mkIdx();
    const nA = mkNode('a', 1, 1, ['t1', 't2']);
    const rA = mkRow('tbl', 1, { x: 1 });
    ix.put('node:a', nA);
    ix.put('row:tbl:1', rA);
    assert.equal(ix.byTag.get('t1')?.size, 1);
    assert.equal(ix.byTable.get('tbl')?.size, 1);
    ix.put('node:a', mkNode('a', 2, 2, ['t2']));
    assert.equal(ix.byTag.has('t1'), false);
    ix.put('node:a');
    ix.put('row:tbl:1');
    assert.equal(ix.byTag.size, 0);
    assert.equal(ix.byTable.size, 0);

    // Seeded createState parity across remote snapshots, deltas, optimistic overlay, rebase, rollback, and local.
    let seed = 0x52a0_2026;
    const next = (): number => {
      seed = (seed + 0x6d2b79f5) | 0;
      let z = Math.imul(seed ^ (seed >>> 15), 1 | seed);
      z = (z + Math.imul(z ^ (z >>> 7), 61 | z)) ^ z;
      return ((z ^ (z >>> 14)) >>> 0) / 4294967296;
    };
    const rawTags = ['  Alpha ', 'BETA', 'channel:imp::main', 'foo bar', 'alpha', 'http://bad', 'a:::b', 'done', 'urgent'];
    const pickTags = (): string[] => {
      const k = Math.floor(next() * 4);
      return Array.from({ length: k }, () => rawTags[Math.floor(next() * rawTags.length)]!);
    };

    const refNodes = new Map<string, NodeRecord>();
    const refRows = new Map<string, TableRowRecord>();
    const initNodes: NodeRecord[] = [];
    for (let i = 0; i < 40; i++) {
      const n = mkNode(`n${i}`, 1, 100 + Math.floor(next() * 15), pickTags(), { score: i % 5 === 0 ? null : Math.floor(next() * 20), title: `t${i}` }, `u${i % 3}`);
      initNodes.push(n);
      refNodes.set(n.id, { ...n, tags: normalizeTags(n.tags) });
    }
    const initRows: TableRowRecord[] = [
      mkRow('items', 1, { name: 'app-1', prio: 2, note: null }, 1),
      mkRow('items', '1', { name: 'app-str', prio: 1, note: 'hi' }, 1),
      mkRow('items', 2, { name: 'bot-2', prio: 3, note: 'ok' }, 1),
      mkRow('other', 1, { name: 'app-x', prio: 0, note: 'x' }, 1),
    ];
    for (const r of initRows) refRows.set(`${r.table}:${JSON.stringify(r.pk)}`, r);

    let failOutbox = false;
    const stg: StateStorage = {
      load: async () => ({ meta: mkMeta(1), nodes: initNodes, rows: initRows, edges: [], outbox: [], localPersisted: {} }),
      saveCheckpoint: async () => {},
      saveOutbox: async () => { if (failOutbox) throw new DOMException('Quota', 'QuotaExceededError'); },
      saveLocal: async () => {},
      clearRemoteCache: async () => {},
      purge: async () => {},
      close: () => {},
    };
    const commitQueue = new Map<string, () => Promise<TransportCommitResult>>();
    const h = makeHarness({
      headSeq: 1,
      autoHello: false,
      onCommit: async (req) => {
        const fn = commitQueue.get(req.clientOpId);
        return fn ? fn() : { ok: true, headSeq: 100 };
      },
    });
    const st = createState({ transport: h.transport, storage: stg, channelFactory: null, url: null, now: () => 500 });
    await st.ready;
    h.emit({ kind: 'status', state: 'offline' });

    const nodeSpecs: NodeQuerySpec[] = [
      { kind: 'nodes' },
      { kind: 'nodes', tags: ['alpha'] },
      { kind: 'nodes', tags: ['alpha', 'beta'] },
      { kind: 'nodes', tags: ['Alpha'] }, // unnormalized query tag matches @HEAD linear scan
      { kind: 'nodes', tags: ['opt-only'] }, // empty remote bucket + optimistic create
      { kind: 'nodes', anyTags: ['alpha', 'foo-bar', 'channel:imp::main'] },
      { kind: 'nodes', anyTags: ['urgent'], excludeTags: ['done'], owner: 'u1' },
      { kind: 'nodes', excludeTags: ['done'], orderBy: { field: 'body.score', dir: 'asc' }, limit: 10 },
      { kind: 'nodes', orderBy: { field: 'id', dir: 'asc' } },
      { kind: 'nodes', tags: ['beta'], orderBy: { field: 'updated_at', dir: 'asc' } },
    ];
    const rowSpecs: TableQuerySpec[] = [
      { kind: 'table', table: 'items' },
      { kind: 'table', table: 'items', filters: [{ op: 'like', col: 'name', val: 'app%' }], orderBy: [{ col: 'prio', dir: 'asc' }] },
      { kind: 'table', table: 'items', filters: [{ op: 'is_null', col: 'note' }] },
      { kind: 'table', table: 'items', filters: [{ op: 'is_not_null', col: 'note' }, { op: 'gte', col: 'prio', val: 1 }] },
      { kind: 'table', table: 'items', filters: [{ op: 'in', col: 'prio', vals: [1, 3] }, { op: 'ne', col: 'note', val: null }] },
      { kind: 'table', table: 'items', filters: [{ op: 'lt', col: 'prio', val: 3 }, { op: 'gt', col: 'prio', val: 0 }, { op: 'lte', col: 'prio', val: 2 }] },
      { kind: 'table', table: 'other', filters: [{ op: 'eq', col: 'prio', val: 0 }] },
    ];
    const ac = new AbortController();
    const liveN = nodeSpecs.map((sp) => ({ sp, sig: st.query(sp, { signal: ac.signal }) }));
    const liveR = rowSpecs.map((sp) => ({ sp, sig: st.queryTable(sp, { signal: ac.signal }) }));

    const assertParity = (expN: Map<string, NodeRecord>, expR: Map<string, TableRowRecord>, label: string): void => {
      for (const { sp, sig } of liveN) {
        const want = linearNodes(expN.values(), sp);
        const sliced = sp.limit == null ? want : want.slice(0, sp.limit);
        assert.deepEqual(sig.value.items, sliced, `${label} node spec ${JSON.stringify(sp)}`);
      }
      for (const { sp, sig } of liveR) {
        assert.deepEqual(sig.value.items, linearRows(expR.values(), sp), `${label} row spec ${JSON.stringify(sp)}`);
      }
    };
    assertParity(refNodes, refRows, 'initial');

    // 60 randomized remote deltas (put/patch/set_tags/delete).
    let seq = 1;
    for (let step = 0; step < 60; step++) {
      seq++;
      const id = `n${Math.floor(next() * 45)}`;
      const cur = refNodes.get(id);
      const roll = next();
      if (!cur || roll < 0.35) {
        const v = (cur?.version ?? 0) + 1;
        const n = mkNode(id, v, 100 + Math.floor(next() * 20), pickTags(), { score: Math.floor(next() * 10), title: `s${step}` }, `u${step % 3}`);
        refNodes.set(id, { ...n, tags: normalizeTags(n.tags) });
        h.emit({ kind: 'delta', txSeq: seq, lastSeq: seq, ops: [{ kind: 'put_node', node: n }] });
      } else if (roll < 0.6) {
        const tags = pickTags();
        const v = cur.version + 1;
        refNodes.set(id, { ...cur, tags: normalizeTags(tags), version: v, updated_at: cur.updated_at + 1 });
        h.emit({ kind: 'delta', txSeq: seq, lastSeq: seq, ops: [{ kind: 'set_tags', id, tags, version: v, updated_at: cur.updated_at + 1 }] });
      } else if (roll < 0.8) {
        const v = cur.version + 1;
        refNodes.set(id, { ...cur, body: { ...cur.body, score: step % 7 }, version: v, updated_at: cur.updated_at });
        h.emit({ kind: 'delta', txSeq: seq, lastSeq: seq, ops: [{ kind: 'patch_node', id, patch: { score: step % 7 }, version: v, updated_at: cur.updated_at }] });
      } else {
        refNodes.delete(id);
        h.emit({ kind: 'delta', txSeq: seq, lastSeq: seq, ops: [{ kind: 'delete_node', id }] });
      }
      if (step % 10 === 0) assertParity(refNodes, refRows, `delta-${step}`);
    }
    assertParity(refNodes, refRows, 'post-deltas');

    // Optimistic pending mutations + local stratum isolation.
    const target = [...refNodes.values()][0]!;
    const delTarget = [...refNodes.values()][1]!;
    await st.enqueue({ clientOpId: 'op-new', door: 'two-way', ops: [{ PutNode: { id: 'n-opt', tags: [' Opt-Only ', 'ALPHA'], body: { score: 0 } } }] });
    await st.enqueue({ clientOpId: 'op-tag', door: 'two-way', dependsOn: ['op-new'], ops: [{ AddTags: { id: target.id, tags: ['Beta', 'opt-only'] } }, { RemoveTags: { id: target.id, tags: ['alpha'] } }] });
    await st.enqueue({ clientOpId: 'op-del', door: 'two-way', ops: [{ DeleteNode: { id: delTarget.id } }] });
    await st.enqueue({ clientOpId: 'op-row', door: 'two-way', ops: [{ TablePut: { table: 'items', pk: 9, values: { name: 'app-9', prio: 1, note: null } } }, { TableDelete: { table: 'items', pk: '1' } }] });
    st.local<string>('transient', 'k1', 'a').value = 'b';
    st.local<number>('persisted', 'k2', 1).value = 2;

    const ovN = new Map(refNodes);
    ovN.set('n-opt', { id: 'n-opt', tags: ['alpha', 'opt-only'], owner: '', body: { score: 0 }, version: 0, updated_at: 500 });
    ovN.set(target.id, { ...target, tags: normalizeTags([...target.tags, 'beta', 'opt-only']).filter((x) => x !== 'alpha'), updated_at: Math.max(target.updated_at, 500) });
    ovN.delete(delTarget.id);
    const ovR = new Map(refRows);
    ovR.set('items:9', { table: 'items', pk: 9, fields: { name: 'app-9', prio: 1, note: null }, version: 0 });
    ovR.delete('items:"1"');
    assertParity(ovN, ovR, 'optimistic');

    // Failed enqueue rolls back cleanly.
    failOutbox = true;
    await assert.rejects(st.enqueue({ clientOpId: 'op-rb', door: 'two-way', ops: [{ PutNode: { id: 'n-rb', tags: ['opt-only'], body: {} } }] }));
    failOutbox = false;
    assertParity(ovN, ovR, 'enqueue-rollback');

    // Cancel with cascade drops op-new + op-tag; cancel op-del and op-row -> back to exact remote.
    assert.equal((await st.cancelQueued('op-new', { cascade: true })).ok, true);
    assert.equal((await st.cancelQueued('op-del')).ok, true);
    assert.equal((await st.cancelQueued('op-row')).ok, true);
    assertParity(refNodes, refRows, 'post-cancel');

    // 409 disjoint auto-rebase + acked hold until lastSeq >= ackSeq + conflict take-server rollback.
    const srvTarget: NodeRecord = { ...target, body: { ...target.body, title: 'srv' }, version: target.version + 1, updated_at: 600 };
    commitQueue.set('op-rebase', async () => ({ ok: false, kind: 'precondition', message: 'cas', serverVersion: srvTarget.version, serverNode: srvTarget }));
    const pReb = st.mutate({ clientOpId: 'op-rebase', door: 'two-way', ops: [{ PatchNode: { id: target.id, patch: { score: 99 } } }] });
    h.emit({ kind: 'status', state: 'live' });
    const rebRes = await pReb;
    assert.equal(rebRes.status, 'acked');
    // Held in overlay until seq >= 100.
    const rebN = new Map(refNodes);
    rebN.set(target.id, { ...srvTarget, body: { ...srvTarget.body, score: 99 } });
    assertParity(rebN, refRows, 'rebased-acked-hold');

    // Conflict + take-server rollback.
    commitQueue.set('op-cf', async () => ({ ok: false, kind: 'precondition', message: 'cas', serverVersion: srvTarget.version + 1, serverNode: { ...srvTarget, version: srvTarget.version + 1, body: { ...srvTarget.body, title: 'srv2' } } }));
    const cfRes = await st.mutate({ clientOpId: 'op-cf', door: 'two-way', ops: [{ PatchNode: { id: target.id, patch: { title: 'mine' } } }] });
    assert.equal(cfRes.status, 'conflict');
    await st.resolveConflict('op-cf', 'take-server');
    rebN.set(target.id, { ...srvTarget, version: srvTarget.version + 1, body: { ...srvTarget.body, title: 'srv2', score: 99 } });
    assertParity(rebN, refRows, 'conflict-take-server');

    // Advance seq to 100 to retire acked op-rebase.
    seq++;
    h.emit({ kind: 'delta', txSeq: seq, lastSeq: 100, ops: [] });
    rebN.set(target.id, { ...srvTarget, version: srvTarget.version + 1, body: { ...srvTarget.body, title: 'srv2' } });
    assertParity(rebN, refRows, 'acked-retired');

    ac.abort();
    st.dispose();
  });

  it('indexes a 10k-node snapshot in <= 15 ms and applies a single delta at 10k nodes in <= 3 ms', async (t) => {
    const nodes = Array.from({ length: 10_000 }, (_, i) =>
      mkNode(`n-${i}`, 1, 1000 + i, [`ch:${i % 20}`, i % 2 ? 'msg' : 'even', i % 2 ? 'odd' : 'msg'], { text: `hello message ${i}`, n: i }, `u${i % 5}`));
    const meta = mkMeta(100, { completeScopes: ['*', '*:[null,["ch:3"],null,null,null]'] });
    const dump: PersistedCacheDump = { meta, nodes, rows: [], edges: [], outbox: [], localPersisted: {} };
    const stg: StateStorage = {
      load: async () => dump,
      saveCheckpoint: async () => {},
      saveOutbox: async () => {},
      saveLocal: async () => {},
      clearRemoteCache: async () => {},
      purge: async () => {},
      close: () => {},
    };

    const idxMs: number[] = [];
    const readyMs: number[] = [];
    const deltaTagMs: number[] = [];
    const deltaAllMs: number[] = [];
    for (let r = 0; r < 16; r++) {
      maybeGc();
      const ix = stateOps.mkIdx();
      let t0 = performance.now();
      for (const n of nodes) ix.put(`node:${n.id}`, n);
      if (r >= 4) idxMs.push(performance.now() - t0);

      maybeGc();
      const h = makeHarness({ headSeq: 100 });
      t0 = performance.now();
      const st = createState({ transport: h.transport, storage: stg, channelFactory: null, url: null, maxRecords: 20_000, checkpointDebounceMs: 60_000 });
      await st.ready;
      if (r >= 4) readyMs.push(performance.now() - t0);

      const ac = new AbortController();
      const qTag = st.query({ kind: 'nodes', tags: ['ch:3'] }, { signal: ac.signal });
      assert.equal(qTag.value.items.length, 500);
      assert.equal(h.reads.length, 0);
      t0 = performance.now();
      h.emit({ kind: 'delta', txSeq: 101, lastSeq: 101, ops: [{ kind: 'put_node', node: mkNode('n-3', 2, 99_999, ['ch:3', 'msg', 'odd'], { text: 'upd', n: 3 }, 'u3') }] });
      if (r >= 4) deltaTagMs.push(performance.now() - t0);
      assert.equal(qTag.value.items[0]?.id, 'n-3');

      const qAll = st.query({ kind: 'nodes' }, { signal: ac.signal });
      assert.equal(qAll.value.items.length, 10_000);
      t0 = performance.now();
      h.emit({ kind: 'delta', txSeq: 102, lastSeq: 102, ops: [{ kind: 'put_node', node: mkNode('n-4', 2, 1004, ['ch:4', 'even', 'msg'], { text: 'upd', n: 4 }, 'u4') }] });
      if (r >= 4) deltaAllMs.push(performance.now() - t0);
      ac.abort();
      st.dispose();
    }

    const si = statsOf(idxMs);
    const sr = statsOf(readyMs);
    const sdt = statsOf(deltaTagMs);
    const sda = statsOf(deltaAllMs);
    t.diagnostic(`10k perf: mkIdx min=${si.min.toFixed(2)}ms med=${si.med.toFixed(2)}ms, createState.ready min=${sr.min.toFixed(2)}ms med=${sr.med.toFixed(2)}ms, delta(tagged) min=${sdt.min.toFixed(2)}ms med=${sdt.med.toFixed(2)}ms, delta(all) min=${sda.min.toFixed(2)}ms med=${sda.med.toFixed(2)}ms`);
    assert.ok(si.med <= 15, `10k mkIdx median ${si.med.toFixed(2)}ms > 15ms`);
    assert.ok(sr.min <= 15, `10k createState.ready min ${sr.min.toFixed(2)}ms > 15ms (med=${sr.med.toFixed(2)}ms)`);
    assert.ok(sdt.med <= 3, `10k tagged delta median ${sdt.med.toFixed(2)}ms > 3ms`);
    assert.ok(sda.med <= 3, `10k unfiltered delta median ${sda.med.toFixed(2)}ms > 3ms`);
  });
});
