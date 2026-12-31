// Focused S2b tests for `packages/workbench/ui/offline_cache.ts`:
// - synchronous L1 `peekPage` hit/miss/TTL/stale/delete/eviction & store/schema fencing
// - O(1) in-memory page & blob LRU indexes with zero `objectStore.getAll()` scans
// - strict `(instanceId, principalHash, storeId)` isolation
// - fail-closed `<= 100 ms` sign-out, 401/auth-required, store reset, schemaVersion bump & BroadcastChannel wipe
// - `QuotaExceededError` remote-only cascade + `storageDegraded` preserving `outbox`, `drafts` & `staged` blobs,
//   plus cold/unavailable & Safari-ITP-evicted IDB re-hydration
// - active-channel/view `<= 512 KiB` boot-snapshot ranking & idempotent `pagehide`/`visibilitychange(hidden)` flush + teardown

import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { performance } from 'node:perf_hooks';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

import type {
  CheckpointInput,
  EdgeRecord,
  NodeRecord,
  OutboxEntry,
  TableRowRecord,
} from '@imp/core/idb';
import type {
  PagehideEventTarget,
  VisibilityEventTarget,
} from '../offline_cache.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '..', '..', '..', '..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/core', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const base = specifier.endsWith('.js') ? specifier.slice(0, -3) : !extname(specifier) ? specifier : '';
      if (base) {
        const candidate = resolve(dirname(fileURLToPath(context.parentURL)), `${base}.ts`);
        if (existsSync(candidate)) return nextResolve(pathToFileURL(candidate).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

const [
  {
    MAX_BOOT_SNAPSHOT_BYTES,
    createIdbStorage,
    decodeBootSnapshot,
    encodeBootSnapshot,
    purgeInstance,
  },
  {
    BOOT_SNAPSHOT_THROTTLE_MS,
    computePrincipalHash,
    createOfflineCache,
    createReadCache,
    createWorkbenchIdbStateStorage,
    feedChannelPageKey,
    feedChannelScopeKey,
    feedThreadPageKey,
    feedThreadScopeKey,
    parseOfflineCachePartition,
    performInstanceSignOut,
    normalizeBlobThumbWidth,
    rankBootSnapshot,
    snapPageKey,
    tasksDetailKey,
  },
] = await Promise.all([
  import('@imp/core/idb'),
  import('../offline_cache.ts'),
]);

// ---------------------------------------------------------------------------
// Instrumented in-memory IndexedDB fake (tracks `getAll` calls, supports
// `openCursor`, indexes, `QuotaExceededError` injection, and Safari ITP wipe).
// ---------------------------------------------------------------------------

interface FakeIdbHarness {
  readonly factory: IDBFactory;
  readonly getCalls: Map<string, number>;
  readonly putCalls: Map<string, number>;
  readonly clearCalls: Map<string, number>;
  readonly getAllCalls: Map<string, number>;
  readonly getAllKeysCalls: Map<string, number>;
  readonly cursorCalls: Map<string, number>;
  readonly dbNames: () => string[];
  getStoreMap(dbName: string, storeName: string): Map<string, unknown> | undefined;
  setQuotaFail(predicate: ((dbName: string, storeNames: readonly string[], writes: number) => boolean) | null): void;
  simulateItpWipe(dbName: string, opts?: { readonly dropConnection?: boolean }): void;
  setUnavailable(unavailable: boolean): void;
  resetCounters(): void;
}

function makeReq<T>(executor: (ok: (v: T) => void, no: (e: Error) => void) => void): IDBRequest<T> {
  const req = {
    result: undefined as unknown as T,
    error: null as DOMException | null,
    onsuccess: null as ((ev: Event) => void) | null,
    onerror: null as ((ev: Event) => void) | null,
  };
  queueMicrotask(() => {
    executor(
      (val) => {
        req.result = val;
        req.onsuccess?.(new Event('success'));
      },
      (err) => {
        req.error = err as DOMException;
        req.onerror?.(new Event('error'));
      },
    );
  });
  return req as unknown as IDBRequest<T>;
}

function cloneVal<T>(v: T): T {
  return structuredClone(v);
}

function createFakeIdb(): FakeIdbHarness {
  type StoreDef = {
    keyPath: string;
    indexes: Map<string, string>;
    rows: Map<string, unknown>;
  };
  type DbRecord = {
    name: string;
    version: number;
    stores: Map<string, StoreDef>;
    connections: Set<FakeDb>;
  };
  type FakeDb = EventTarget & {
    name: string;
    version: number;
    closed: boolean;
    objectStoreNames: DOMStringList;
    onclose: (() => void) | null;
    onversionchange: (() => void) | null;
    createObjectStore(name: string, opts: { keyPath: string }): IDBObjectStore;
    transaction(names: string | readonly string[], mode?: IDBTransactionMode): IDBTransaction;
    close(): void;
  };

  const dbs = new Map<string, DbRecord>();
  const getCalls = new Map<string, number>();
  const putCalls = new Map<string, number>();
  const clearCalls = new Map<string, number>();
  const getAllCalls = new Map<string, number>();
  const getAllKeysCalls = new Map<string, number>();
  const cursorCalls = new Map<string, number>();
  let quotaFail: ((dbName: string, storeNames: readonly string[], writes: number) => boolean) | null = null;
  let unavailable = false;

  const bump = (m: Map<string, number>, k: string): void => {
    m.set(k, (m.get(k) ?? 0) + 1);
  };

  const makeDomList = (keys: () => Iterable<string>): DOMStringList =>
    ({
      get length() { return [...keys()].length; },
      contains: (name: string) => [...keys()].includes(name),
      item: (i: number) => [...keys()][i] ?? null,
      [Symbol.iterator]: () => [...keys()][Symbol.iterator](),
    }) as unknown as DOMStringList;

  const openCursorOn = (
    storeName: string,
    entries: Array<[string, unknown]>,
    onStart: () => void,
    onDone: () => void,
  ): IDBRequest<IDBCursorWithValue | null> => {
    bump(cursorCalls, storeName);
    onStart();
    let idx = 0;
    const req = {
      result: null as IDBCursorWithValue | null,
      error: null as DOMException | null,
      onsuccess: null as ((ev: Event) => void) | null,
      onerror: null as ((ev: Event) => void) | null,
    };
    const step = (): void => {
      queueMicrotask(() => {
        if (idx >= entries.length) {
          req.result = null;
          try { req.onsuccess?.(new Event('success')); } finally { onDone(); }
          return;
        }
        const [k, v] = entries[idx++]!;
        req.result = {
          key: k,
          primaryKey: k,
          value: cloneVal(v),
          continue: () => step(),
        } as unknown as IDBCursorWithValue;
        req.onsuccess?.(new Event('success'));
      });
    };
    step();
    return req as unknown as IDBRequest<IDBCursorWithValue | null>;
  };

  const makeObjectStore = (
    storeName: string,
    def: StoreDef,
    working: Map<string, unknown>,
    mode: IDBTransactionMode,
    trackOp: (isWrite: boolean, isPut: boolean) => { finish: () => void },
  ): IDBObjectStore => {
    const assertRw = (): void => {
      if (mode !== 'readwrite') throw new DOMException('ReadOnlyError', 'ReadOnlyError');
    };
    const runRead = <T>(fn: () => T): IDBRequest<T> => {
      const h = trackOp(false, false);
      return makeReq<T>((ok, no) => {
        try { ok(fn()); } catch (e) { no(e as Error); } finally { h.finish(); }
      });
    };
    const runWrite = <T>(isPut: boolean, fn: () => T): IDBRequest<T> => {
      assertRw();
      const h = trackOp(true, isPut);
      return makeReq<T>((ok, no) => {
        try { ok(fn()); } catch (e) { no(e as Error); } finally { h.finish(); }
      });
    };
    const store = {
      name: storeName,
      keyPath: def.keyPath,
      indexNames: makeDomList(() => def.indexes.keys()),
      createIndex(name: string, keyPath: string) {
        def.indexes.set(name, keyPath);
        return {} as IDBIndex;
      },
      get: (key: IDBValidKey) => {
        bump(getCalls, storeName);
        return runRead(() => {
          const hit = working.get(String(key));
          return hit === undefined ? undefined : cloneVal(hit);
        });
      },
      getAll: () => {
        bump(getAllCalls, storeName);
        return runRead(() => [...working.values()].map(cloneVal));
      },
      getAllKeys: () => {
        bump(getAllKeysCalls, storeName);
        return runRead(() => [...working.keys()] as IDBValidKey[]);
      },
      openCursor: () => {
        let h: { finish: () => void } | null = null;
        const sorted = [...working.entries()].sort((a, b) => a[0].localeCompare(b[0]));
        return openCursorOn(
          storeName,
          sorted,
          () => { h = trackOp(false, false); },
          () => { h?.finish(); },
        );
      },
      index(indexName: string) {
        const kp = def.indexes.get(indexName);
        if (!kp) throw new DOMException(`Missing index ${indexName}`, 'NotFoundError');
        return {
          getAll: (query?: IDBValidKey) => {
            bump(getAllCalls, `${storeName}.${indexName}`);
            return runRead(() =>
              [...working.values()]
                .filter((v) => query === undefined || (v as Record<string, unknown>)[kp] === query)
                .map(cloneVal),
            );
          },
          openCursor: () => {
            let h: { finish: () => void } | null = null;
            const sorted = [...working.entries()].sort((a, b) => {
              const av = (a[1] as Record<string, unknown>)[kp];
              const bv = (b[1] as Record<string, unknown>)[kp];
              if (typeof av === 'number' && typeof bv === 'number') return av - bv;
              return String(av ?? '').localeCompare(String(bv ?? ''));
            });
            return openCursorOn(
              storeName,
              sorted,
              () => { h = trackOp(false, false); },
              () => { h?.finish(); },
            );
          },
        } as unknown as IDBIndex;
      },
      count: () => runRead(() => working.size),
      put: (val: unknown) => {
        bump(putCalls, storeName);
        return runWrite(true, () => {
          const k = String((val as Record<string, unknown>)[def.keyPath]);
          working.set(k, cloneVal(val));
          return k as IDBValidKey;
        });
      },
      delete: (key: IDBValidKey) => runWrite(false, () => {
        working.delete(String(key));
        return undefined;
      }),
      clear: () => {
        bump(clearCalls, storeName);
        return runWrite(false, () => {
          working.clear();
          return undefined;
        });
      },
    };
    return store as unknown as IDBObjectStore;
  };

  const makeConnection = (rec: DbRecord): FakeDb => {
    const et = new EventTarget();
    const conn: FakeDb = Object.assign(et, {
      name: rec.name,
      version: rec.version,
      closed: false,
      onclose: null as (() => void) | null,
      onversionchange: null as (() => void) | null,
      objectStoreNames: makeDomList(() => rec.stores.keys()),
      createObjectStore(name: string, opts: { keyPath: string }): IDBObjectStore {
        const def: StoreDef = { keyPath: opts.keyPath, indexes: new Map(), rows: new Map() };
        rec.stores.set(name, def);
        return makeObjectStore(name, def, def.rows, 'readwrite', () => ({ finish: () => undefined }));
      },
      transaction(rawNames: string | readonly string[], mode: IDBTransactionMode = 'readonly'): IDBTransaction {
        if (conn.closed) throw new DOMException('InvalidStateError', 'InvalidStateError');
        const names = typeof rawNames === 'string' ? [rawNames] : [...rawNames];
        for (const n of names) {
          if (!rec.stores.has(n)) throw new DOMException(`Missing store ${n}`, 'NotFoundError');
        }
        // Snapshot stores for atomic commit / rollback on QuotaExceededError.
        const staged = new Map<string, Map<string, unknown>>();
        for (const n of names) {
          const base = rec.stores.get(n)!.rows;
          staged.set(n, mode === 'readwrite' ? new Map(base) : base);
        }
        let pending = 0;
        let putCount = 0;
        let settled = false;
        let finishScheduled = false;
        const tx = {
          mode,
          error: null as DOMException | null,
          oncomplete: null as ((ev: Event) => void) | null,
          onerror: null as ((ev: Event) => void) | null,
          onabort: null as ((ev: Event) => void) | null,
          objectStore(n: string): IDBObjectStore {
            if (!names.includes(n)) throw new DOMException(`Store ${n} not in tx`, 'NotFoundError');
            return makeObjectStore(n, rec.stores.get(n)!, staged.get(n)!, mode, (_isWrite, isPut) => {
              pending++;
              if (isPut) putCount++;
              return {
                finish: () => {
                  pending--;
                  scheduleFinish();
                },
              };
            });
          },
          abort() {
            if (settled) return;
            settled = true;
            tx.error = new DOMException('AbortError', 'AbortError');
            queueMicrotask(() => tx.onabort?.(new Event('abort')));
          },
        };
        const scheduleFinish = (): void => {
          if (settled || pending > 0 || finishScheduled) return;
          finishScheduled = true;
          queueMicrotask(() => {
            finishScheduled = false;
            if (settled || pending > 0) return;
            settled = true;
            if (mode === 'readwrite' && putCount > 0 && quotaFail?.(rec.name, names, putCount)) {
              const qErr = new DOMException('Quota exceeded', 'QuotaExceededError');
              tx.error = qErr;
              tx.onabort?.(new Event('abort'));
              return;
            }
            if (mode === 'readwrite') {
              for (const [n, nextRows] of staged) {
                rec.stores.get(n)!.rows = nextRows;
              }
            }
            tx.oncomplete?.(new Event('complete'));
          });
        };
        queueMicrotask(scheduleFinish);
        return tx as unknown as IDBTransaction;
      },
      close() {
        if (conn.closed) return;
        conn.closed = true;
        rec.connections.delete(conn);
      },
    });
    rec.connections.add(conn);
    return conn;
  };

  const factory = {
    open(name: string, version = 1): IDBOpenDBRequest {
      const req = {
        result: undefined as unknown as IDBDatabase,
        error: null as DOMException | null,
        transaction: null as IDBTransaction | null,
        onupgradeneeded: null as ((ev: IDBVersionChangeEvent) => void) | null,
        onsuccess: null as ((ev: Event) => void) | null,
        onerror: null as ((ev: Event) => void) | null,
        onblocked: null as ((ev: Event) => void) | null,
      };
      queueMicrotask(() => {
        if (unavailable) {
          req.error = new DOMException('IndexedDB unavailable', 'InvalidStateError');
          req.onerror?.(new Event('error'));
          return;
        }
        let rec = dbs.get(name);
        const isNew = !rec;
        if (!rec) {
          rec = { name, version, stores: new Map(), connections: new Set() };
          dbs.set(name, rec);
        }
        const conn = makeConnection(rec);
        req.result = conn as unknown as IDBDatabase;
        if (isNew) {
          req.onupgradeneeded?.(new Event('upgradeneeded') as IDBVersionChangeEvent);
        }
        req.onsuccess?.(new Event('success'));
      });
      return req as unknown as IDBOpenDBRequest;
    },
    deleteDatabase(name: string): IDBOpenDBRequest {
      const req = {
        result: undefined as unknown as IDBDatabase,
        error: null as DOMException | null,
        onsuccess: null as ((ev: Event) => void) | null,
        onerror: null as ((ev: Event) => void) | null,
        onblocked: null as ((ev: Event) => void) | null,
      };
      queueMicrotask(() => {
        const rec = dbs.get(name);
        if (rec) {
          for (const c of [...rec.connections]) {
            c.onversionchange?.();
            c.dispatchEvent(new Event('versionchange'));
            c.close();
          }
          dbs.delete(name);
        }
        req.onsuccess?.(new Event('success'));
      });
      return req as unknown as IDBOpenDBRequest;
    },
    async databases(): Promise<IDBDatabaseInfo[]> {
      return [...dbs.values()].map((d) => ({ name: d.name, version: d.version }));
    },
  } as unknown as IDBFactory;

  return {
    factory,
    getCalls,
    putCalls,
    clearCalls,
    getAllCalls,
    getAllKeysCalls,
    cursorCalls,
    dbNames: () => [...dbs.keys()],
    getStoreMap: (dbName, storeName) => dbs.get(dbName)?.stores.get(storeName)?.rows,
    setQuotaFail(fn) { quotaFail = fn; },
    simulateItpWipe(dbName, opts) {
      const rec = dbs.get(dbName);
      if (!rec) return;
      for (const st of rec.stores.values()) st.rows.clear();
      if (opts?.dropConnection !== false) {
        for (const c of [...rec.connections]) {
          c.closed = true;
          rec.connections.delete(c);
          c.onclose?.();
          c.dispatchEvent(new Event('close'));
        }
        dbs.delete(dbName);
      }
    },
    setUnavailable(v) { unavailable = v; },
    resetCounters() {
      getCalls.clear();
      putCalls.clear();
      clearCalls.clear();
      getAllCalls.clear();
      getAllKeysCalls.clear();
      cursorCalls.clear();
    },
  };
}

function makeMemoryWebStorage(): Storage {
  const m = new Map<string, string>();
  return {
    get length() { return m.size; },
    key: (i: number) => [...m.keys()][i] ?? null,
    getItem: (k: string) => m.get(k) ?? null,
    setItem: (k: string, v: string) => { m.set(k, String(v)); },
    removeItem: (k: string) => { m.delete(k); },
    clear: () => { m.clear(); },
  };
}

function makeEventHost(): PagehideEventTarget & {
  dispatch(type: string): void;
  listenerCount(type: string): number;
} {
  const map = new Map<string, Set<EventListenerOrEventListenerObject>>();
  return {
    addEventListener(type: string, fn: EventListenerOrEventListenerObject | null) {
      if (!fn) return;
      let set = map.get(type);
      if (!set) { set = new Set(); map.set(type, set); }
      set.add(fn);
    },
    removeEventListener(type: string, fn: EventListenerOrEventListenerObject | null) {
      if (!fn) return;
      map.get(type)?.delete(fn);
    },
    dispatch(type: string) {
      const ev = new Event(type);
      for (const fn of [...(map.get(type) ?? [])]) {
        if (typeof fn === 'function') fn(ev);
        else fn.handleEvent(ev);
      }
    },
    listenerCount: (type: string) => map.get(type)?.size ?? 0,
  };
}

function makeOutboxEntry(clientOpId: string, storeId: string, blobRefs?: readonly string[]): OutboxEntry {
  return {
    clientOpId,
    storeId,
    door: 'two-way',
    dependsOn: [],
    preconditions: [],
    ops: [{ PutNode: { id: `pending-${clientOpId}`, tags: ['message'], body: { text: 'offline msg' } } }],
    baseSnapshot: {},
    status: 'queued',
    attempts: 0,
    createdAt: 1_000,
    ...(blobRefs ? { blobRefs } : {}),
  };
}

describe('Offline Cache S2b: sync L1 peekPage, O(1) LRU, <=100ms isolation/wipe, quota cascade & active-channel pagehide flush', () => {
  it('1. serves sync L1 peekPage hits/misses, hydrates L1 on cold getPage, and never resurrects deleted/stale/expired/evicted entries', async () => {
    const harness = createFakeIdb();
    const ph = computePrincipalHash('alice', true);
    let now = 10_000;
    const idb = createIdbStorage({ instanceId: 'inst-l1', principalHash: ph, storeId: 'default', indexedDB: harness.factory });
    const cache = createOfflineCache({
      idb,
      now: () => now,
      storeUid: 'uid-1',
      schemaVersion: 2,
      maxPages: 8,
      maxL1Pages: 4,
    });

    const mainKey = feedChannelPageKey('main', 75);
    const mainScope = feedChannelScopeKey('main');
    const detailKey = tasksDetailKey('task-42');

    // Cold miss is synchronous (`null`, not a Promise).
    const cold = cache.peekPage(mainKey);
    assert.equal(cold, null);
    assert.equal(cache.peekPage('__proto__'), null);

    // `putPage` mirrors into L1 for immediate synchronous frame-0 `peekPage`.
    assert.equal(
      await cache.putPage({
        key: mainKey,
        scopeKey: mainScope,
        kind: 'feed',
        asOfSeq: 12,
        payload: { posts: [{ id: 'm1', text: 'hello' }, { id: 'm2', text: 'world' }] },
      }),
      true,
    );
    const hit = cache.peekPage<{ posts: Array<{ id: string }> }>(mainKey);
    assert.ok(hit && !(hit instanceof Promise));
    assert.deepEqual(hit.payload.posts.map((p) => p.id), ['m1', 'm2']);
    assert.equal(hit.storeUid, 'uid-1');
    assert.equal(hit.schemaVersion, 2);
    assert.equal(hit.asOfSeq, 12);

    // TTL (`maxAgeMs`) and explicit storeUid / schemaVersion fences on `peekPage`.
    now += 500;
    assert.ok(cache.peekPage(mainKey, { maxAgeMs: 500 }));
    assert.equal(cache.peekPage(mainKey, { maxAgeMs: 499 }), null);
    assert.equal(cache.peekPage(mainKey, { storeUid: 'uid-other' }), null);
    assert.equal(cache.peekPage(mainKey, { schemaVersion: 3 }), null);

    // `stripDeletedNode` synchronously strips deleted nodes & deletes task detail from L1 (no resurrection).
    await cache.putPage({ key: detailKey, scopeKey: 'tasks:detail', kind: 'tasks', payload: { id: 'task-42' } });
    const stripPromise = cache.stripDeletedNode('m1');
    assert.deepEqual(
      cache.peekPage<{ posts: Array<{ id: string }> }>(mainKey)?.payload.posts.map((p) => p.id),
      ['m2'],
      'deleted node stripped from L1 synchronously before IDB tx settles',
    );
    assert.equal(await stripPromise, 1);
    const detailStrip = cache.stripDeletedNode('task-42');
    assert.equal(cache.peekPage(detailKey), null);
    assert.equal(await detailStrip, 1);

    // `markPagesStale` synchronously flags head/snap/detail entries so `allowStale: false` misses immediately.
    const stalePromise = cache.markPagesStale();
    assert.equal(cache.peekPage(mainKey)?.stale, true);
    assert.equal(cache.peekPage(mainKey, { allowStale: false }), null);
    assert.equal(await stalePromise, 1);

    // `deletePage` synchronously clears L1 before IDB write finishes.
    const delPromise = cache.deletePage(mainKey);
    assert.equal(cache.peekPage(mainKey), null);
    await delPromise;
    assert.equal(cache.peekPage(mainKey), null);
    assert.equal(await cache.getPage(mainKey), null);

    // Cold reload (new `OfflineCache` over same IDB): `peekPage` misses until `getPage` warms L1.
    const opsKey = feedChannelPageKey('ops', 75);
    await cache.putPage({ key: opsKey, scopeKey: feedChannelScopeKey('ops'), kind: 'feed', payload: { posts: [{ id: 'o1' }] } });
    cache.dispose();

    const reloaded = createOfflineCache({ idb, now: () => now, storeUid: 'uid-1', schemaVersion: 2 });
    assert.equal(reloaded.peekPage(opsKey), null);
    const warmed = await reloaded.getPage<{ posts: Array<{ id: string }> }>(opsKey);
    assert.deepEqual(warmed?.payload.posts.map((p) => p.id), ['o1']);
    assert.deepEqual(reloaded.peekPage<{ posts: Array<{ id: string }> }>(opsKey)?.payload.posts.map((p) => p.id), ['o1']);

    assert.equal(harness.getAllCalls.get('pages') ?? 0, 0, 'zero pages.getAll() calls');
    reloaded.dispose();
    idb.close();
  });

  it('2. maintains exact O(1) page & blob LRU order and byte totals at cap with zero st.getAll() scans', async () => {
    const harness = createFakeIdb();
    const ph = computePrincipalHash('lru-user', true);
    let now = 1_000;
    const idb = createIdbStorage({ instanceId: 'inst-lru', principalHash: ph, storeId: 'default', indexedDB: harness.factory });
    const cache = createOfflineCache({
      idb,
      now: () => (now += 10),
      maxPages: 5,
      maxPagesBytes: 600,
      maxPagesPerScope: 3,
      maxSnapPages: 2,
      maxBlobs: 3,
      maxBlobsBytes: 250,
    });

    // Repeated page writes at per-scope cap and global count cap, with `peekPage` LRU promotion.
    const chScope = feedChannelScopeKey('eng');
    const k0 = feedChannelPageKey('eng', 50, { beforeTs: 100, beforeId: '0' });
    const k1 = feedChannelPageKey('eng', 50, { beforeTs: 200, beforeId: '1' });
    const k2 = feedChannelPageKey('eng', 50, { beforeTs: 300, beforeId: '2' });
    const k3 = feedChannelPageKey('eng', 50, { beforeTs: 400, beforeId: '3' });
    await cache.putPage({ key: k0, scopeKey: chScope, kind: 'feed', payload: { n: 0 } });
    await cache.putPage({ key: k1, scopeKey: chScope, kind: 'feed', payload: { n: 1 } });
    await cache.putPage({ key: k2, scopeKey: chScope, kind: 'feed', payload: { n: 2 } });
    // Promote k0 via sync `peekPage`; inserting k3 must evict k1 (oldest untouched), NOT k0.
    assert.ok(cache.peekPage(k0));
    await cache.putPage({ key: k3, scopeKey: chScope, kind: 'feed', payload: { n: 3 } });
    assert.equal(cache.peekPage(k1), null, 'evicted entry purged from L1');
    assert.equal(await cache.getPage(k1), null, 'evicted entry purged from IDB');
    assert.ok(cache.peekPage(k0), 'peekPage-promoted entry retained');
    assert.ok(cache.peekPage(k2));
    assert.ok(cache.peekPage(k3));

    // Pinned page exempt from eviction; non-snap evicted before snap; maxSnaps enforced.
    const pinKey = snapPageKey('mvp_plugins');
    const snapA = snapPageKey('settings');
    const snapB = snapPageKey('themes');
    await cache.putPage({ key: pinKey, scopeKey: 'snap', kind: 'snap', pinned: 1, payload: { v: 1 } });
    await cache.putPage({ key: snapA, scopeKey: 'snap', kind: 'snap', payload: { s: 'a' } });
    // maxSnaps = 2 (includes pinned snap) -> adding snapB evicts snapA.
    await cache.putPage({ key: snapB, scopeKey: 'snap', kind: 'snap', payload: { s: 'b' } });
    assert.equal(cache.peekPage(snapA), null);
    assert.ok(cache.peekPage(pinKey));
    assert.ok(cache.peekPage(snapB));

    // Hammer 80 repeated putPage/evict cycles across distinct scopes including byte-cap pressure.
    for (let i = 0; i < 80; i++) {
      const th = `th-${i % 12}`;
      const pad = 'x'.repeat(40 + ((i * 17) % 140));
      await cache.putPage({
        key: feedThreadPageKey(th, 50, { beforeTs: i + 1, beforeId: `m${i}` }),
        scopeKey: feedThreadScopeKey(th),
        kind: 'thread',
        payload: { i, pad },
      });
    }

    // Verify zero `pages.getAll()` and zero `pages` cursor scans (seeded once from `meta` `pm:` index).
    assert.equal(harness.getAllCalls.get('pages') ?? 0, 0, 'must never call pages.getAll()');
    assert.equal(harness.cursorCalls.get('pages') ?? 0, 0, 'page index seeded from meta pm: with 0 pages cursor scans');
    assert.equal(harness.cursorCalls.get('meta') ?? 0, 1, 'meta pm: index seeded once, O(1) thereafter');

    // Verify exact parity between indexed totals and ground-truth IDB rows.
    const pageRows = [...(harness.getStoreMap(idb.dbName, 'pages')?.values() ?? [])] as Array<{ key: string; bytes: number }>;
    const expectedPageBytes = pageRows.reduce((sum, r) => sum + r.bytes, 0);
    assert.ok(pageRows.length <= 5, `page count ${pageRows.length} <= 5`);
    assert.ok(expectedPageBytes <= 600, `page bytes ${expectedPageBytes} <= 600`);
    assert.ok(pageRows.some((r) => r.key === pinKey), 'pinned manifest preserved');
    assert.ok(pageRows.some((r) => r.key === snapB), 'snap outlives non-snap under churn');

    // Blob O(1) LRU: 30 writes at cap (3 blobs / 250 B) + exempt staged blob; zero `blobs.getAll()`.
    const staged = await cache.stageBlob(new Blob([new Uint8Array(200)], { type: 'image/png' }), {
      pinRef: 'draft:main',
      filename: 'staged.png',
    });
    const blobIds: string[] = [];
    for (let i = 0; i < 30; i++) {
      const id = i.toString(16).padStart(64, '0');
      blobIds.push(id);
      const sz = 60 + ((i * 13) % 50);
      assert.equal(await cache.putBlob(id, new Blob([new Uint8Array(sz)], { type: 'image/png' })), true);
    }
    assert.equal(harness.getAllCalls.get('blobs') ?? 0, 0, 'must never call blobs.getAll()');
    assert.equal(harness.cursorCalls.get('blobs') ?? 0, 1, 'blob index seeded once, O(1) thereafter');

    const blobRows = [...(harness.getStoreMap(idb.dbName, 'blobs')?.values() ?? [])] as Array<{
      id: string;
      size: number;
      pinned: 0 | 1;
    }>;
    const unpinnedBlobs = blobRows.filter((b) => b.pinned === 0);
    const unpinnedBlobBytes = unpinnedBlobs.reduce((sum, b) => sum + b.size, 0);
    assert.ok(unpinnedBlobs.length <= 3);
    assert.ok(unpinnedBlobBytes <= 250);
    assert.ok(blobRows.some((b) => b.id === staged.id && b.pinned === 1), 'staged blob exempt from blob LRU');

    // Confirm `stats()` reports exact O(1) counts and byte totals matching ground truth.
    const st = await cache.stats();
    assert.deepEqual(st.pages, { count: pageRows.length, bytes: expectedPageBytes });
    assert.deepEqual(st.cachedBlobs, { count: unpinnedBlobs.length, bytes: unpinnedBlobBytes });
    assert.deepEqual(st.stagedBlobs, { count: 1, bytes: 200 });

    cache.dispose();
    idb.close();
  });

  it('3. enforces strict (instanceId, principalHash, storeId) isolation across L1 peekPage and LRU eviction', async () => {
    const harness = createFakeIdb();
    const phAlice = computePrincipalHash('alice', true);
    const phBob = computePrincipalHash('bob', true);

    const tuples = [
      { instanceId: 'inst-a', principalHash: phAlice, storeId: 'default', tag: 'a:alice:default' },
      { instanceId: 'inst-b', principalHash: phAlice, storeId: 'default', tag: 'b:alice:default' },
      { instanceId: 'inst-a', principalHash: phBob, storeId: 'default', tag: 'a:bob:default' },
      { instanceId: 'inst-a', principalHash: phAlice, storeId: 'aux', tag: 'a:alice:aux' },
    ] as const;

    const sharedKey = feedChannelPageKey('main', 75);
    const sharedScope = feedChannelScopeKey('main');

    // Fail-closed partition validation on mismatched tuple or unpartitioned dbName.
    assert.throws(() => parseOfflineCachePartition('legacy-unpartitioned'));
    const probeIdb = createIdbStorage({ instanceId: 'inst-a', principalHash: phAlice, storeId: 'default', indexedDB: null });
    assert.throws(() => createOfflineCache({ idb: probeIdb, instanceId: 'inst-b' }));
    assert.throws(() => createOfflineCache({ idb: probeIdb, principalHash: phBob }));
    assert.throws(() => createOfflineCache({ idb: probeIdb, storeId: 'aux' }));
    probeIdb.close();

    const handles = tuples.map((t) => {
      const idb = createIdbStorage({
        instanceId: t.instanceId,
        principalHash: t.principalHash,
        storeId: t.storeId,
        indexedDB: harness.factory,
      });
      const cache = createOfflineCache({
        idb,
        instanceId: t.instanceId,
        principalHash: t.principalHash,
        storeId: t.storeId,
        maxPages: 2,
      });
      return { ...t, idb, cache };
    });

    for (const h of handles) {
      await h.cache.putPage({ key: sharedKey, scopeKey: sharedScope, kind: 'feed', payload: { owner: h.tag } });
    }

    // Every partition reads only its own record and rejects cross-tuple `peekPage` scopes fail-closed.
    for (const h of handles) {
      assert.deepEqual(
        h.cache.peekPage<{ owner: string }>(sharedKey, {
          instanceId: h.instanceId,
          principalHash: h.principalHash,
          storeId: h.storeId,
        })?.payload,
        { owner: h.tag },
      );
      for (const other of handles) {
        if (other === h) continue;
        assert.equal(
          h.cache.peekPage(sharedKey, {
            instanceId: other.instanceId,
            principalHash: other.principalHash,
            storeId: other.storeId,
          }),
          null,
          `${h.tag} must never bleed into ${other.tag}`,
        );
      }
    }

    // Heavy eviction and wipe in `inst-a:bob:default` never affects any sibling partition.
    const bob = handles[2]!;
    for (let i = 0; i < 6; i++) {
      await bob.cache.putPage({ key: `feed:ch:x${i}:l75:chead`, scopeKey: `feed:ch:x${i}`, kind: 'feed', payload: { i } });
    }
    await bob.cache.handleAuthRequired();
    assert.equal(bob.cache.peekPage(sharedKey), null);
    for (const h of handles) {
      if (h === bob) continue;
      assert.deepEqual(h.cache.peekPage<{ owner: string }>(sharedKey)?.payload, { owner: h.tag });
      assert.deepEqual((await h.cache.getPage<{ owner: string }>(sharedKey))?.payload, { owner: h.tag });
    }

    for (const h of handles) {
      h.cache.dispose();
      h.idb.close();
    }
  });

  it('4. wipes L1 + scoped remote cache within <= 100 ms on 401, store reset, schemaVersion bump, BroadcastChannel purge & sign-out while preserving outbox/drafts/staged blobs', async () => {
    const harness = createFakeIdb();
    const ph = computePrincipalHash('alice', true);
    const otherPh = computePrincipalHash('carol', true);
    const feedKey = feedChannelPageKey('main', 75);
    const pinManifestKey = snapPageKey('mvp_plugins:v1');
    const remoteBlobId = '1'.repeat(64);

    const idb = createIdbStorage({ instanceId: 'inst-wipe', principalHash: ph, storeId: 'default', indexedDB: harness.factory });
    const siblingTabCache = createOfflineCache({ idb, storeUid: 'uid-a', schemaVersion: 1 });
    const cache = createOfflineCache({ idb, storeUid: 'uid-a', schemaVersion: 1 });

    // Unrelated partition on another instance must stay 100% intact throughout all wipes.
    const otherIdb = createIdbStorage({ instanceId: 'inst-keep', principalHash: otherPh, storeId: 'default', indexedDB: harness.factory });
    const otherCache = createOfflineCache({ idb: otherIdb, storeUid: 'uid-other', schemaVersion: 1 });
    await otherCache.putPage({ key: feedKey, scopeKey: feedChannelScopeKey('main'), kind: 'feed', payload: { keep: true } });

    // Seed durable user state (`outbox`, `drafts`, `staged` blob) + remote cache (`pages`, `blobs`, `records`).
    const staged = await cache.stageBlob(new Blob(['user-attachment'], { type: 'image/png' }), {
      pinRef: 'op:op-1',
      filename: 'receipt.png',
    });
    await idb.saveOutbox([makeOutboxEntry('op-1', 'default', [staged.id])]);
    await cache.putDraft('channel:main', { text: 'unsent draft' });
    await idb.saveCheckpoint({
      meta: { storeId: 'default', storeUid: 'uid-a', schemaVersion: 1, lastSeq: 10, lastTxSeq: 10, updatedAt: 1_000 },
      nodes: [{ id: 'n1', tags: ['message'], owner: 'human:alice', body: { text: 'cached' }, version: 1, updated_at: 1_000 }],
      rows: [],
      edges: [],
    });

    const seedRemote = async (storeUid: string, schemaVersion: number): Promise<void> => {
      await cache.putPage({
        key: feedKey,
        scopeKey: feedChannelScopeKey('main'),
        kind: 'feed',
        storeUid,
        schemaVersion,
        payload: { secret: `${storeUid}:v${schemaVersion}` },
      });
      await cache.putPage({
        key: pinManifestKey,
        scopeKey: 'snap',
        kind: 'snap',
        pinned: 1,
        storeUid,
        schemaVersion,
        payload: { ui_version: 'v1' },
      });
      await cache.putBlob(remoteBlobId, new Blob(['remote-img'], { type: 'image/png' }));
      await siblingTabCache.getPage(feedKey);
    };

    const assertDurablePreserved = async (label: string): Promise<void> => {
      const ob = await idb.loadOutbox();
      assert.equal(ob.length, 1, `${label}: outbox preserved`);
      assert.equal(ob[0]!.clientOpId, 'op-1');
      assert.deepEqual(await cache.getDraft('channel:main'), { text: 'unsent draft' }, `${label}: draft preserved`);
      const sb = await cache.getBlob(staged.id);
      assert.equal(sb?.pinned, 1, `${label}: staged blob preserved`);
      assert.equal(sb?.state, 'staged');
      assert.deepEqual(otherCache.peekPage(feedKey)?.payload, { keep: true }, `${label}: other instance untouched`);
    };

    // Keep strict <= 100 ms uninstrumented; allow headroom under parallel V8 block-counter coverage.
    const wipeBudgetMs = process.env['NODE_V8_COVERAGE'] ? 1_000 : 100;

    // (a) 401 / auth-required wipe (`<= 100 ms`): synchronous L1 + sibling purge + remote wipe; durable preserved.
    await seedRemote('uid-a', 1);
    const t401 = performance.now();
    const p401 = cache.handleAuthRequired();
    assert.equal(cache.peekPage(feedKey), null, '401 clears caller L1 synchronously');
    assert.equal(cache.peekPage(pinManifestKey), null, '401 clears pinned manifests synchronously');
    assert.equal(siblingTabCache.peekPage(feedKey), null, '401 clears same-partition sibling L1 synchronously');
    await p401;
    assert.ok(performance.now() - t401 <= wipeBudgetMs, `401 wipe completed within <= ${wipeBudgetMs} ms`);
    assert.equal(await cache.getPage(feedKey), null);
    assert.equal(await cache.getBlob(remoteBlobId), null);
    await assertDurablePreserved('401');

    // (b) Cross-tab BroadcastChannel `imp-ui-v2:cache-purge` delivery from another tab (`<= 100 ms`).
    await seedRemote('uid-a', 1);
    assert.ok(cache.peekPage(feedKey));
    const tBc = performance.now();
    const bc = new BroadcastChannel('imp-ui-v2:cache-purge');
    bc.postMessage({ dbName: idb.dbName, instanceId: 'inst-wipe' });
    await new Promise<void>((resolve) => {
      const deadline = Date.now() + (wipeBudgetMs - 10);
      const poll = (): void => {
        if (cache.peekPage(feedKey) === null || Date.now() >= deadline) resolve();
        else setTimeout(poll, 2);
      };
      poll();
    });
    bc.close();
    assert.equal(cache.peekPage(feedKey), null, 'BroadcastChannel purge wiped L1');
    assert.ok(performance.now() - tBc <= wipeBudgetMs, `BroadcastChannel purge completed within <= ${wipeBudgetMs} ms`);
    await assertDurablePreserved('BroadcastChannel cache-purge');

    // (c) `schemaVersion` bump (`1 -> 2`): wipes unpinned pages <= 100 ms, preserves pinned manifest, cached blob & durable state.
    await seedRemote('uid-a', 1);
    const tSchema = performance.now();
    const schemaPromise = cache.syncStoreFence({ schemaVersion: 2 });
    assert.equal(cache.peekPage(feedKey), null, 'schemaVersion bump clears unpinned L1 synchronously');
    assert.ok(cache.peekPage(pinManifestKey), 'schemaVersion bump keeps pinned plugin manifest');
    assert.equal(await schemaPromise, true);
    assert.ok(performance.now() - tSchema <= wipeBudgetMs, `schemaVersion wipe <= ${wipeBudgetMs} ms`);
    assert.equal(await cache.getPage(feedKey), null);
    assert.ok(await cache.getBlob(remoteBlobId), 'schemaVersion bump keeps cached blobs per specs/offline.md §4.2');
    await assertDurablePreserved('schemaVersion bump');

    // (d) Store reset (`uid-a -> uid-b`): wipes unpinned pages + unpinned blobs <= 100 ms, preserves durable state.
    await seedRemote('uid-a', 2);
    const tReset = performance.now();
    const resetPromise = cache.syncStoreFence({ storeUid: 'uid-b' });
    assert.equal(cache.peekPage(feedKey), null, 'store reset clears L1 synchronously');
    assert.equal(await resetPromise, true);
    assert.ok(performance.now() - tReset <= wipeBudgetMs, `store reset wipe <= ${wipeBudgetMs} ms`);
    assert.equal(await cache.getPage(feedKey), null);
    assert.equal(await cache.getBlob(remoteBlobId), null, 'store reset clears unpinned remote blobs');
    await assertDurablePreserved('store reset');

    // (e) Sign-out (`performInstanceSignOut`) + cross-tab `purgeInstance`: synchronous L1 clear + <= 100 ms local wipe
    //     even when logout network request is slow; sibling instance `inst-keep` survives untouched.
    await seedRemote('uid-b', 2);
    const ls = makeMemoryWebStorage();
    const ss = makeMemoryWebStorage();
    ls.setItem('imp.wb.v2:inst-wipe:session', '{"principalHash":"deadbeef"}');
    ls.setItem('imp.wb.v2:inst-keep:session', '{"principalHash":"keep"}');
    let localWipedMs = Infinity;
    const tSignOut = performance.now();
    const signOutPromise = performInstanceSignOut({
      instanceId: 'inst-wipe',
      indexedDB: harness.factory,
      localStorage: ls,
      sessionStorage: ss,
      caches: null,
      serviceWorker: null,
      offlineCache: cache,
      waitForLogout: false,
      logoutFetch: () => new Promise((r) => { setTimeout(r, wipeBudgetMs + 150).unref(); }),
      onLocalWiped: () => { localWipedMs = performance.now() - tSignOut; },
    });
    assert.equal(cache.peekPage(feedKey), null, 'sign-out clears L1 synchronously');
    await signOutPromise;
    assert.equal(siblingTabCache.peekPage(feedKey), null, 'purgeInstance clears sibling handle via onCrossTabPurge');
    assert.ok(localWipedMs <= wipeBudgetMs, `sign-out local wipe ${localWipedMs.toFixed(1)} ms <= ${wipeBudgetMs} ms`);
    assert.equal(ls.getItem('imp.wb.v2:inst-wipe:session'), null);
    assert.equal(ls.getItem('imp.wb.v2:inst-keep:session'), '{"principalHash":"keep"}');
    assert.equal(harness.dbNames().some((n) => n.includes('inst-wipe')), false);
    assert.deepEqual(otherCache.peekPage(feedKey)?.payload, { keep: true });

    // Direct cross-tab `purgeInstance` via `imp-ui-v2:purge` BroadcastChannel also clears in <= 100 ms.
    const tPurge = performance.now();
    await purgeInstance('inst-keep', { indexedDB: harness.factory, localStorage: ls, sessionStorage: ss });
    assert.equal(otherCache.peekPage(feedKey), null);
    assert.ok(performance.now() - tPurge <= wipeBudgetMs);

    cache.dispose();
    siblingTabCache.dispose();
    otherCache.dispose();
    idb.close();
    otherIdb.close();
  });

  it('5. handles QuotaExceededError with remote-only cascade + storageDegraded (preserving outbox/drafts/staged) and recovers from unavailable or Safari-ITP-evicted IDB', async () => {
    const harness = createFakeIdb();
    const ph = computePrincipalHash('quota-user', true);
    let now = 5_000;
    const degradedReasons: string[] = [];
    const idb = createIdbStorage({ instanceId: 'inst-quota', principalHash: ph, storeId: 'default', indexedDB: harness.factory });
    const cache = createOfflineCache({
      idb,
      now: () => (now += 10),
      onDegraded: (r) => degradedReasons.push(r),
    });
    const adapter = createWorkbenchIdbStateStorage({
      idb,
      offlineCache: cache,
      getActiveViewId: () => 'chat',
      pagehideTarget: null,
      visibilityTarget: null,
    });

    // Seed durable user state + evictable remote blobs and pages.
    const staged = await cache.stageBlob(new Blob(['pinned-bytes'], { type: 'image/png' }), {
      pinRef: 'op:op-q1',
      filename: 'must-survive.png',
    });
    await adapter.saveOutbox([makeOutboxEntry('op-q1', 'default', [staged.id])]);
    await cache.putDraft('channel:main', { text: 'important draft' });

    const bOld = 'a'.repeat(64);
    const bNew = 'b'.repeat(64);
    await cache.putBlob(bOld, new Blob(['old-blob'], { type: 'image/png' }));
    await cache.putBlob(bNew, new Blob(['new-blob'], { type: 'image/png' }));

    const pOld = feedChannelPageKey('old', 75);
    const pNew = feedChannelPageKey('new', 75);
    const pPin = snapPageKey('mvp_plugins');
    await cache.putPage({ key: pOld, scopeKey: feedChannelScopeKey('old'), kind: 'feed', payload: { ch: 'old' } });
    await cache.putPage({ key: pNew, scopeKey: feedChannelScopeKey('new'), kind: 'feed', payload: { ch: 'new' } });
    await cache.putPage({ key: pPin, scopeKey: 'snap', kind: 'snap', pinned: 1, payload: { enabled: ['swarm'] } });

    assert.equal(cache.storageDegraded, false);
    assert.equal(adapter.degraded, false);

    // Fail the first 2 puts with QuotaExceededError -> triggers step 1 (50% unpinned blobs) and
    // step 2 (remaining unpinned blobs + oldest 50% unpinned pages), then succeeds on retry #2.
    harness.resetCounters();
    let remainingQuotaFailures = 2;
    harness.setQuotaFail(() => {
      if (remainingQuotaFailures > 0) {
        remainingQuotaFailures--;
        return true;
      }
      return false;
    });

    const pFresh = feedChannelPageKey('fresh', 75);
    assert.equal(
      await cache.putPage({ key: pFresh, scopeKey: feedChannelScopeKey('fresh'), kind: 'feed', payload: { ch: 'fresh' } }),
      true,
    );
    assert.equal(cache.storageDegraded, true, 'storageDegraded flagged on QuotaExceededError');
    assert.equal(adapter.degraded, true, 'WorkbenchStateStorage forwards storageDegraded');
    assert.deepEqual(degradedReasons, ['QuotaExceededError']);
    assert.equal(harness.getAllCalls.get('pages') ?? 0, 0, 'quota eviction never calls pages.getAll()');
    assert.equal(harness.getAllCalls.get('blobs') ?? 0, 0, 'quota eviction never calls blobs.getAll()');

    // Remote blobs + oldest page evicted (including from L1), newer + pinned + fresh retained.
    assert.equal(await cache.getBlob(bOld), null);
    assert.equal(await cache.getBlob(bNew), null);
    assert.equal(cache.peekPage(pOld), null);
    assert.equal(await cache.getPage(pOld), null);
    assert.ok(cache.peekPage(pNew));
    assert.ok(cache.peekPage(pPin));
    assert.ok(cache.peekPage(pFresh));

    // Persistent quota failure runs full cascade (steps 1..4) without ever touching outbox, drafts, or staged blobs.
    harness.setQuotaFail(() => true);
    assert.equal(
      await cache.putPage({ key: feedChannelPageKey('blocked', 75), scopeKey: feedChannelScopeKey('blocked'), kind: 'feed', payload: { x: 1 } }),
      false,
    );
    assert.equal(cache.peekPage(pNew), null, 'step 3 evicts remaining unpinned pages');
    assert.equal(cache.peekPage(pFresh), null);
    assert.ok(cache.peekPage(pPin), 'pinned manifest untouched');
    assert.equal((await adapter.loadOutbox()).length, 1, 'outbox untouched under full quota exhaustion');
    assert.deepEqual(await cache.getDraft('channel:main'), { text: 'important draft' }, 'drafts untouched under full quota exhaustion');
    assert.equal((await cache.getBlob(staged.id))?.pinned, 1, 'staged blob untouched under full quota exhaustion');

    // Draft writes still survive in memory while quota is exhausted, and clean re-hydration works once quota lifts.
    await cache.putDraft('channel:ops', { text: 'overflow draft' });
    assert.deepEqual(await cache.getDraft('channel:ops'), { text: 'overflow draft' });
    harness.setQuotaFail(null);
    assert.equal(
      await cache.putPage({ key: pFresh, scopeKey: feedChannelScopeKey('fresh'), kind: 'feed', payload: { rehydrated: true } }),
      true,
    );
    assert.deepEqual((await cache.getPage(pFresh))?.payload, { rehydrated: true });

    // Safari ITP external wipe: IDB drops & reopens clean -> stale L1 clears and cache re-hydrates cleanly.
    harness.simulateItpWipe(idb.dbName);
    assert.equal(await cache.getPage(pFresh), null, 'ITP-wiped entry returns clean miss');
    assert.equal(cache.peekPage(pFresh), null, 'ITP-wiped entry evicted from L1');
    const pAfterItp = feedChannelPageKey('after-itp', 75);
    assert.equal(
      await cache.putPage({ key: pAfterItp, scopeKey: feedChannelScopeKey('after-itp'), kind: 'feed', payload: { ok: true } }),
      true,
    );
    assert.deepEqual(cache.peekPage(pAfterItp)?.payload, { ok: true });
    assert.deepEqual((await cache.getPage(pAfterItp))?.payload, { ok: true });

    // Cold / unavailable IDB (e.g., private browsing where `indexedDB.open` errors): L1 + O(1) LRU still work cleanly.
    const unavailHarness = createFakeIdb();
    unavailHarness.setUnavailable(true);
    const coldIdb = createIdbStorage({ instanceId: 'inst-cold', principalHash: ph, storeId: 'default', indexedDB: unavailHarness.factory });
    const coldCache = createOfflineCache({ idb: coldIdb, maxPages: 2 });
    await coldCache.putPage({ key: pOld, scopeKey: feedChannelScopeKey('old'), kind: 'feed', payload: { cold: 1 } });
    assert.equal(coldCache.storageDegraded, true);
    assert.deepEqual(coldCache.peekPage(pOld)?.payload, { cold: 1 });
    assert.deepEqual((await coldCache.getPage(pOld))?.payload, { cold: 1 });

    coldCache.dispose();
    coldIdb.close();
    adapter.dispose();
    cache.dispose();
    idb.close();
  });

  it('6. ranks active-channel/view records ahead of inactive channels within <= 512 KiB and flushes idempotently on pagehide & visibilitychange(hidden) with clean disposal', async () => {
    // Build a > 750 KiB checkpoint where inactive channel `#noisy` has newer timestamps than `#incidents`.
    const pad = 'z'.repeat(2_048);
    const nodes: NodeRecord[] = [
      { id: 'channel:main', tags: ['channel'], owner: 'system', body: { name: 'main' }, version: 1, updated_at: 100 },
      { id: 'channel:incidents', tags: ['channel'], owner: 'system', body: { name: 'incidents' }, version: 1, updated_at: 100 },
      { id: 'channel:noisy', tags: ['channel'], owner: 'system', body: { name: 'noisy' }, version: 1, updated_at: 9_999 },
      { id: 'agent:lead', tags: ['agent'], owner: 'system', body: { name: 'lead' }, version: 1, updated_at: 500 },
    ];
    const edges: EdgeRecord[] = [];
    const rows: TableRowRecord[] = [];

    for (let i = 0; i < 60; i++) {
      const id = `inc-${i}`;
      nodes.push({
        id,
        tags: ['message', 'channel:incidents'],
        owner: 'human:alice',
        body: { channel: 'incidents', text: `incident ${i} ${pad}` },
        version: 1,
        updated_at: 1_000 + i,
      });
      if (i > 0) {
        edges.push({ src: id, dst: 'node:inc-0', kind: 'replies_to', created_at: 1_000 + i });
      }
    }
    rows.push({
      table: 'message_reactions',
      pk: 'rx-inc-0',
      fields: { message_id: 'inc-0', emoji: '+1', actor: 'human:alice' },
    });
    // 320 newer inactive-channel messages (~680 KiB) that would otherwise drown `#incidents`.
    for (let i = 0; i < 320; i++) {
      nodes.push({
        id: `noisy-${i}`,
        tags: ['message', 'channel:noisy'],
        owner: 'human:bob',
        body: { channel: 'noisy', text: `noisy ${i} ${pad}` },
        version: 1,
        updated_at: 50_000 + i,
      });
    }
    nodes.push(
      { id: 'task-inc', tags: ['task', 'channel:incidents'], owner: 'agent:lead', body: { title: 'Fix P0' }, version: 1, updated_at: 900 },
      { id: 'task-noisy', tags: ['task', 'channel:noisy'], owner: 'agent:lead', body: { title: 'Chore' }, version: 1, updated_at: 99_000 },
    );

    const cp: CheckpointInput = {
      meta: { storeId: 'default', storeUid: 'uid-boot', schemaVersion: 2, lastSeq: 500, lastTxSeq: 500, updatedAt: 60_000 },
      nodes,
      rows,
      edges,
    };

    const snap = rankBootSnapshot('chat', cp, { activeChannel: '#incidents', activeThreadId: 'inc-0' });
    assert.equal(snap.truncated, true);
    const encoded = encodeBootSnapshot(snap);
    assert.ok(encoded.byteLength <= MAX_BOOT_SNAPSHOT_BYTES, `encoded ${encoded.byteLength} <= ${MAX_BOOT_SNAPSHOT_BYTES}`);
    const decoded = decodeBootSnapshot(encoded);
    assert.ok(decoded);
    // Zero extra truncation from encodeBootSnapshot: all active-channel messages, reactions & thread edges survive.
    assert.equal(decoded.nodes.length, snap.nodes.length, 'pre-budgeted snapshot fits 512 KiB without losing rows/edges');
    assert.equal(decoded.rows.length, 1);
    assert.equal(decoded.edges.length, 59);
    const keptIncidents = decoded.nodes.filter((n) => n.id.startsWith('inc-'));
    const keptNoisy = decoded.nodes.filter((n) => n.id.startsWith('noisy-'));
    assert.equal(keptIncidents.length, 60, 'every active-channel message retained ahead of newer inactive messages');
    assert.ok(keptNoisy.length < 320, 'inactive channel truncated to stay within 512 KiB');
    assert.equal(decoded.nodes[0]!.id, 'channel:incidents', 'active channel definition ranked first');
    const firstIncIdx = decoded.nodes.findIndex((n) => n.id.startsWith('inc-'));
    const firstNoisyIdx = decoded.nodes.findIndex((n) => n.id.startsWith('noisy-'));
    assert.ok(firstIncIdx >= 0 && (firstNoisyIdx === -1 || firstIncIdx < firstNoisyIdx));

    // Tasks view (with its declarative [[ui.pages.offline]] hint) prioritizes active-channel tasks over newer inactive-channel tasks.
    const tasksSnap = rankBootSnapshot('tasks', cp, {
      activeChannel: 'incidents',
      nodeTagTiers: [['task', 'goal'], ['actor', 'agent', 'channel']],
    });
    assert.equal(tasksSnap.nodes[0]!.id, 'task-inc');
    assert.equal(tasksSnap.nodes[1]!.id, 'task-noisy');

    // `pagehide` and `visibilitychange(hidden)` flush idempotently and detach cleanly on `dispose()`.
    const harness = createFakeIdb();
    const ph = computePrincipalHash('flush-user', true);
    const baseIdb = createIdbStorage({ instanceId: 'inst-flush', principalHash: ph, storeId: 'default', indexedDB: harness.factory });
    const savedSnaps: Array<{ viewId: string; firstMsg: string | undefined; lastSeq: number }> = [];
    const trackedIdb = {
      ...baseIdb,
      get degraded() { return baseIdb.degraded; },
      async saveBootSnapshot(s: Parameters<typeof baseIdb.saveBootSnapshot>[0]) {
        savedSnaps.push({
          viewId: s.viewId,
          firstMsg: s.nodes.find((n) => n.tags.includes('message'))?.id,
          lastSeq: s.meta.lastSeq,
        });
        return baseIdb.saveBootSnapshot(s);
      },
    };

    const winHost = makeEventHost();
    const docBase = makeEventHost();
    let visState = 'visible';
    const docHost: VisibilityEventTarget & typeof docBase = {
      ...docBase,
      get visibilityState() { return visState; },
    };

    let activeView = 'chat';
    let activeChannel = 'noisy';
    let liveCheckpoint: CheckpointInput | null = cp;

    const adapter = createWorkbenchIdbStateStorage({
      idb: trackedIdb,
      getActiveViewId: () => activeView,
      getActiveChannel: () => activeChannel,
      getCheckpoint: () => liveCheckpoint,
      pagehideTarget: winHost,
      visibilityTarget: docHost,
    });
    assert.equal(winHost.listenerCount('pagehide'), 1);
    assert.equal(docHost.listenerCount('visibilitychange'), 1);

    // `visibilitychange` while still `visible` must not flush.
    docHost.dispatch('visibilitychange');
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(savedSnaps.length, 0);

    // Switching to `#incidents` and firing `visibilitychange(hidden)` + `pagehide` back-to-back flushes ONCE (idempotent).
    activeChannel = 'incidents';
    visState = 'hidden';
    docHost.dispatch('visibilitychange');
    winHost.dispatch('pagehide');
    // Calling `flushBootSnapshot()` while the same-signature flush is in flight joins that single write,
    // and calling it again after settlement is a pure no-op (`false`).
    assert.equal(await adapter.flushBootSnapshot(), true);
    assert.equal(await adapter.flushBootSnapshot(), false, 'duplicate flush with unchanged state is a no-op');
    assert.equal(savedSnaps.length, 1, 'back-to-back visibilitychange(hidden) + pagehide coalesced to 1 write');
    assert.equal(savedSnaps[0]!.firstMsg, 'inc-59');

    // Advancing checkpoint seq or changing active view/channel flushes the updated snapshot on `pagehide`.
    liveCheckpoint = { ...cp, meta: { ...cp.meta, lastSeq: 501, lastTxSeq: 501, updatedAt: 61_000 } };
    winHost.dispatch('pagehide');
    await new Promise((r) => setTimeout(r, 15));
    assert.equal(savedSnaps.length, 2);
    assert.equal(savedSnaps[1]!.lastSeq, 501);
    // Repeated `pagehide` with no new mutations is again a no-op.
    winHost.dispatch('pagehide');
    await new Promise((r) => setTimeout(r, 15));
    assert.equal(savedSnaps.length, 2);

    // Switching view and calling `flushBootSnapshot()` writes for the new view; reload reads <= 512 KiB snapshot.
    activeView = 'tasks';
    assert.equal(await adapter.flushBootSnapshot(), true);
    assert.equal(await adapter.flushBootSnapshot(), false);
    assert.equal(savedSnaps.length, 3);
    const loadedChat = await baseIdb.loadBootSnapshot('chat');
    assert.equal(loadedChat?.meta.lastSeq, 501);
    assert.equal(loadedChat?.nodes.find((n) => n.tags.includes('message'))?.id, 'inc-59');

    // Teardown detaches both listeners and ignores any subsequent events.
    adapter.dispose();
    assert.equal(winHost.listenerCount('pagehide'), 0);
    assert.equal(docHost.listenerCount('visibilitychange'), 0);
    activeChannel = 'main';
    liveCheckpoint = { ...cp, meta: { ...cp.meta, lastSeq: 999, lastTxSeq: 999, updatedAt: 99_000 } };
    winHost.dispatch('pagehide');
    docHost.dispatch('visibilitychange');
    assert.equal(await adapter.flushBootSnapshot(), false);
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(savedSnaps.length, 3, 'zero writes after dispose()');

    baseIdb.close();
  });

  it('memoizes rankBootSnapshot byteLen per record ref and skips/throttles unchanged or bursty boot_snapshot writes (task-6760)', async () => {
    assert.equal(BOOT_SNAPSHOT_THROTTLE_MS, 5_000);
    const nodes: NodeRecord[] = [];
    const rows: TableRowRecord[] = [];
    const edges: EdgeRecord[] = [];
    for (let i = 0; i < 40; i++) {
      nodes.push({
        id: `m-${i}`,
        tags: ['message', 'channel:main'],
        owner: 'human:alice',
        body: { channel: 'main', text: `hello ${i} ${'x'.repeat(200)}` },
        version: 1,
        updated_at: 10_000 + i,
      });
    }
    const hugeNode: NodeRecord = {
      id: 'state:agent:lead:dispatch',
      tags: ['state'],
      owner: 'agent:lead',
      body: { blob: 'z'.repeat(MAX_BOOT_SNAPSHOT_BYTES + 128_000) },
      version: 1,
      updated_at: 99_999,
    };
    nodes.push(hugeNode);
    for (let i = 0; i < 5; i++) {
      rows.push({ table: 'rx', pk: `r-${i}`, fields: { n: i }, version: 1 });
      edges.push({ src: `m-${i + 1}`, dst: 'node:m-0', kind: 'replies_to', created_at: 1_000 + i });
    }
    const mkCp = (seq: number, updatedAt: number, ns = nodes): CheckpointInput => ({
      meta: { storeId: 'default', storeUid: 'uid-memo', schemaVersion: 2, lastSeq: seq, lastTxSeq: seq, updatedAt },
      nodes: [...ns],
      rows: [...rows],
      edges: [...edges],
    });

    const origStr = JSON.stringify;
    let strCalls = 0;
    JSON.stringify = ((...args: Parameters<typeof JSON.stringify>) => {
      strCalls++;
      return origStr(...args);
    }) as typeof JSON.stringify;
    try {
      const s1 = rankBootSnapshot('chat', mkCp(10, 1_000), { activeChannel: 'main' });
      assert.equal(s1.truncated, true, 'oversized >512 KiB node excluded');
      assert.equal(s1.nodes.some((n) => n.id === hugeNode.id), false);
      assert.equal(s1.nodes.length, 40);
      assert.equal(strCalls, 1 + nodes.length + rows.length + edges.length);

      // Repeat with fresh array wrappers + bumped updatedAt -> only 1 stringify (envelope overhead).
      strCalls = 0;
      const s2 = rankBootSnapshot('chat', mkCp(10, 2_000), { activeChannel: 'main' });
      assert.equal(strCalls, 1, 'unchanged record refs must hit WeakMap byteLen cache');
      assert.equal(s2.nodes.length, 40);

      // Replace a single node ref -> only envelope + 1 new node stringified.
      const nextNodes = [...nodes];
      nextNodes[0] = { ...nodes[0]!, version: 2, updated_at: 20_000, body: { channel: 'main', text: 'edited' } };
      strCalls = 0;
      const s3 = rankBootSnapshot('chat', mkCp(11, 3_000, nextNodes), { activeChannel: 'main' });
      assert.equal(strCalls, 2, 'only envelope and replaced node ref should be stringified');
      assert.equal(s3.nodes[0]!.version, 2);

      // Shallow in-place mutation of version/body ref invalidates the cached entry.
      const mutable = nextNodes[0] as { version: number; body: Record<string, unknown> };
      mutable.version = 3;
      mutable.body = { channel: 'main', text: 'edited-again' };
      strCalls = 0;
      rankBootSnapshot('chat', mkCp(12, 4_000, nextNodes), { activeChannel: 'main' });
      assert.equal(strCalls, 2, 'mutated version/body ref must invalidate cached byteLen');
    } finally {
      JSON.stringify = origStr;
    }

    // Adapter: skip unchanged checkpoints + leading/trailing throttle + immediate flushBootSnapshot/scope bypass.
    const smallNodes = nodes.slice(0, 3);
    const harness = createFakeIdb();
    const ph = computePrincipalHash('throttle-user', true);
    const baseIdb = createIdbStorage({ instanceId: 'inst-thr', principalHash: ph, storeId: 'default', indexedDB: harness.factory });
    const writes: Array<{ viewId: string; lastSeq: number }> = [];
    const trackedIdb = {
      ...baseIdb,
      get degraded() { return baseIdb.degraded; },
      async saveBootSnapshot(s: Parameters<typeof baseIdb.saveBootSnapshot>[0]) {
        writes.push({ viewId: s.viewId, lastSeq: s.meta.lastSeq });
        return baseIdb.saveBootSnapshot(s);
      },
    };
    let activeView = 'chat';
    const adapter = createWorkbenchIdbStateStorage({
      idb: trackedIdb,
      getActiveViewId: () => activeView,
      getActiveChannel: () => 'main',
      pagehideTarget: null,
      visibilityTarget: null,
      bootSnapshotThrottleMs: 80,
    });

    // Leading-edge first saveCheckpoint writes immediately.
    await adapter.saveCheckpoint(mkCp(10, 1_000, smallNodes));
    assert.deepEqual(writes, [{ viewId: 'chat', lastSeq: 10 }]);

    // Unchanged content (fresh arrays, bumped updatedAt only) is skipped even after throttle window.
    await adapter.saveCheckpoint(mkCp(10, 2_000, smallNodes));
    await new Promise((r) => setTimeout(r, 110));
    await adapter.saveCheckpoint(mkCp(10, 3_000, smallNodes));
    assert.equal(writes.length, 1, 'unchanged checkpoint must not rewrite boot_snapshot');

    // Burst of advancing checkpoints: seq 11 writes immediately (window elapsed), 12..14 coalesce into 1 trailing write.
    await adapter.saveCheckpoint(mkCp(11, 4_000, smallNodes));
    await adapter.saveCheckpoint(mkCp(12, 4_010, smallNodes));
    await adapter.saveCheckpoint(mkCp(13, 4_020, smallNodes));
    await adapter.saveCheckpoint(mkCp(14, 4_030, smallNodes));
    assert.deepEqual(writes, [{ viewId: 'chat', lastSeq: 10 }, { viewId: 'chat', lastSeq: 11 }]);
    await new Promise((r) => setTimeout(r, 130));
    assert.deepEqual(writes, [
      { viewId: 'chat', lastSeq: 10 },
      { viewId: 'chat', lastSeq: 11 },
      { viewId: 'chat', lastSeq: 14 },
    ]);

    // Explicit flushBootSnapshot bypasses throttle immediately and cancels trailing timer.
    await adapter.saveCheckpoint(mkCp(15, 5_000, smallNodes));
    assert.equal(writes.length, 3);
    assert.equal(await adapter.flushBootSnapshot(), true);
    assert.equal(writes.at(-1)?.lastSeq, 15);
    assert.equal(writes.length, 4);

    // Changing active view bypasses throttle immediately.
    activeView = 'tasks';
    await adapter.saveCheckpoint(mkCp(16, 5_010, smallNodes));
    assert.equal(writes.length, 5);
    assert.deepEqual(writes.at(-1), { viewId: 'tasks', lastSeq: 16 });

    // Pending trailing timer is cancelled by dispose().
    await adapter.saveCheckpoint(mkCp(17, 5_020, smallNodes));
    assert.equal(writes.length, 5);
    adapter.dispose();
    await new Promise((r) => setTimeout(r, 130));
    assert.equal(writes.length, 5, 'dispose() must cancel pending trailing boot_snapshot write');

    baseIdb.close();
  });

  it('8. provides O(1) blob metadata lookups (0 getBlob/getAll) and isolated, non-blocking canonical thumbnail leases with <= 100 ms wipe', async () => {
    // Canonical tier clamping prevents arbitrary ?w= cache amplification.
    assert.equal(normalizeBlobThumbWidth(undefined), undefined);
    assert.equal(normalizeBlobThumbWidth(56), 320);
    assert.equal(normalizeBlobThumbWidth(320), 320);
    assert.equal(normalizeBlobThumbWidth(321), 640);
    assert.equal(normalizeBlobThumbWidth(2048), 640);
    for (const bad of [0, -10, Number.NaN, Number.POSITIVE_INFINITY]) {
      assert.throws(() => normalizeBlobThumbWidth(bad), /Invalid thumbnail width/);
    }

    const harness = createFakeIdb();
    const phAlice = computePrincipalHash('alice', true);
    const phBob = computePrincipalHash('bob', true);
    const baseIdb = createIdbStorage({ instanceId: 'inst-thumb', principalHash: phAlice, storeId: 'default', indexedDB: harness.factory });

    // Gate IDB writes on demand to prove acquireBlobUrl never blocks preview paint on putBlob.
    let holdWrites = false;
    const heldWrites: Array<() => void> = [];
    const gatedIdb = {
      ...baseIdb,
      get degraded() { return baseIdb.degraded; },
      async runWrite<T>(fn: (db: IDBDatabase) => Promise<T> | T): Promise<T | undefined> {
        if (holdWrites) {
          await new Promise<void>((resolve) => heldWrites.push(resolve));
        }
        return baseIdb.runWrite(fn);
      },
    };
    const flushWrites = async (): Promise<void> => {
      holdWrites = false;
      while (heldWrites.length > 0) heldWrites.shift()!();
      await new Promise((r) => setTimeout(r, 15));
    };

    const bigId = '1'.repeat(64);
    const fullBytes = new Uint8Array(64 * 1024).fill(7);
    const thumbBytes = new Uint8Array(512).fill(3);
    const svgId = '2'.repeat(64);
    const fetches: Array<{ url: string; init?: RequestInit }> = [];
    const liveUrls = new Set<string>();
    let urlSeq = 0;
    let online = true;
    let nextStatus = 200;
    let remoteClears = 0;
    let memWarnings = 0;

    const cache = createOfflineCache({
      idb: gatedIdb,
      isOnline: () => online,
      document: null,
      createObjectUrl: (b) => {
        const u = `blob:https://lab.example.com/t${++urlSeq}:${b.size}`;
        liveUrls.add(u);
        return u;
      },
      revokeObjectUrl: (u) => { liveUrls.delete(u); },
      onRemoteClear: (info) => { if (info.includeBlobs) remoteClears += 1; },
      onMemoryWarning: () => { memWarnings += 1; },
      client: {
        fetch: async (input, init) => {
          const url = String(input);
          fetches.push({ url, ...(init ? { init } : {}) });
          if (nextStatus !== 200) {
            const st = nextStatus;
            nextStatus = 200;
            return new Response('err', { status: st });
          }
          if (url.includes(svgId)) {
            return new Response('<svg/>', { status: 200, headers: { 'content-type': 'image/svg+xml' } });
          }
          const isThumb = url.includes('w=320') || url.includes('w=640');
          return new Response(isThumb ? thumbBytes : fullBytes, {
            status: 200,
            headers: { 'content-type': 'image/png', etag: isThumb ? '"thumb-etag"' : '"full-etag"' },
          });
        },
      },
    });

    // (a) Cold 16-item uncached metadata scan uses 1 key-only read, 0 get(), 0 cursor, 0 getAll().
    const missingIds = Array.from({ length: 16 }, (_, i) => (i + 0x10).toString(16).padStart(64, '0'));
    const coldHas = await Promise.all(missingIds.map((id) => cache.hasBlob(id)));
    const coldMeta = await Promise.all(missingIds.map((id) => cache.getBlobMeta(id)));
    assert.ok(coldHas.every((v) => v === false));
    assert.ok(coldMeta.every((v) => v === null));
    assert.equal(harness.getAllKeysCalls.get('blobs') ?? 0, 1, 'single key-only scan on cold misses');
    assert.equal(harness.getCalls.get('blobs') ?? 0, 0, 'zero full-blob get() calls');
    assert.equal(harness.cursorCalls.get('blobs') ?? 0, 0, 'zero cursor scans when all keys miss');
    assert.equal(harness.getAllCalls.get('blobs') ?? 0, 0, 'zero getAll() calls');

    // (b) Thumbnail fetch resolves immediately while IDB putBlob is held, clamps to ?w=320,
    //     sets cache: 'no-cache' (for ETag/304 + auth revalidation), and never pollutes full-res blobId.
    holdWrites = true;
    const tLease1 = await cache.acquireBlobUrl(bigId, { thumbWidth: 112, priority: 'low', filename: 'big.png' });
    assert.equal(tLease1.size, thumbBytes.byteLength);
    assert.equal(tLease1.safeInline, true);
    assert.equal(fetches.length, 1);
    assert.equal(fetches[0]!.url, `/api/blobs/${bigId}?w=320`);
    assert.equal(fetches[0]!.init?.cache, 'no-cache');
    assert.equal(fetches[0]!.init?.priority, 'low');
    assert.equal(heldWrites.length, 1, 'lease resolved before held IDB putBlob finished');
    assert.equal(await cache.hasBlob(bigId), false, 'thumbnail must not mark full-res blob cached');
    assert.equal(await cache.getBlobMeta(bigId), null);
    assert.equal(await cache.getBlob(bigId), null);

    // Re-acquiring while live reuses the exact lease with 0 network and 0 IDB reads.
    harness.resetCounters();
    const tLease2 = await cache.acquireBlobUrl(bigId, { thumbWidth: 320 });
    assert.equal(tLease2.url, tLease1.url);
    assert.equal(fetches.length, 1);
    assert.equal(harness.getCalls.get('blobs') ?? 0, 0);

    // Even after releasing both leases while write is still held, pendingBlobWrites serves 0-network.
    tLease1.release();
    tLease2.release();
    assert.equal(liveUrls.size, 0);
    const tLease3 = await cache.acquireBlobUrl(bigId, { thumbWidth: 320 });
    assert.equal(fetches.length, 1);
    await flushWrites();
    assert.ok(harness.getStoreMap(baseIdb.dbName, 'blobs')?.has(`thumb:320:${bigId}`));
    assert.equal(harness.getStoreMap(baseIdb.dbName, 'blobs')?.has(bigId), false);
    assert.equal(await cache.hasBlob(bigId), false);

    // Full-res acquireBlobUrl stays separate and fetches exact 64 KiB original bytes.
    const fullLease = await cache.acquireBlobUrl(bigId);
    assert.equal(fullLease.size, fullBytes.byteLength);
    assert.notEqual(fullLease.url, tLease3.url);
    assert.equal(fetches[1]!.url, `/api/blobs/${bigId}`);
    await flushWrites();
    fullLease.release();

    // Non-raster SVG thumbnail response is never marked safeInline or persisted as a thumbnail.
    const svgLease = await cache.acquireBlobUrl(svgId, { thumbWidth: 320 });
    assert.equal(svgLease.safeInline, false);
    svgLease.release();
    await flushWrites();
    assert.equal(harness.getStoreMap(baseIdb.dbName, 'blobs')?.has(`thumb:320:${svgId}`), false);

    // (c) Staged blob serves locally on thumbWidth request with 0 network (never 404-pruned),
    //     and warm peekBlobMeta/hasBlob/getBlobMeta execute with 0 IDB get/cursor/getAll.
    const staged = await cache.stageBlob(new Blob([new Uint8Array([9, 8, 7])], { type: 'image/png' }), {
      pinRef: 'draft:omni',
      filename: 'staged.png',
    });
    harness.resetCounters();
    const fetchesBeforeStaged = fetches.length;
    assert.equal(cache.peekBlobMeta(staged.id)?.state, 'staged');
    assert.equal(cache.peekBlobMeta(bigId)?.state, 'cached');
    assert.equal(await cache.hasBlob(staged.id), true);
    assert.equal((await cache.getBlobMeta(staged.id))?.state, 'staged');
    assert.equal((await cache.getBlobMeta(bigId))?.size, fullBytes.byteLength);
    assert.equal(harness.getCalls.get('blobs') ?? 0, 0);
    assert.equal(harness.cursorCalls.get('blobs') ?? 0, 0);
    assert.equal(harness.getAllCalls.get('blobs') ?? 0, 0);
    const stagedThumb = await cache.acquireBlobUrl(staged.id, { thumbWidth: 320 });
    assert.equal(stagedThumb.size, 3);
    assert.equal(fetches.length, fetchesBeforeStaged, 'staged blob thumb must not hit network');
    stagedThumb.release();

    // Offline cacheOnly falls back to cached full-res when ?w=640 thumb is absent.
    online = false;
    const offFallback = await cache.acquireBlobUrl(bigId, { thumbWidth: 640, cacheOnly: true });
    assert.equal(offFallback.size, fullBytes.byteLength);
    assert.equal(fetches.length, fetchesBeforeStaged);
    offFallback.release();
    online = true;

    // (d) Cross-store & cross-principal isolation: mismatched storeId fails closed;
    //     non-default store appends store_id=other; Bob's partition cannot see Alice's thumb.
    await assert.rejects(
      cache.acquireBlobUrl(bigId, { thumbWidth: 320, storeId: 'other' }),
      /storeId partition mismatch/,
    );
    const otherFetches: string[] = [];
    const otherIdb = createIdbStorage({ instanceId: 'inst-thumb', principalHash: phAlice, storeId: 'other', indexedDB: harness.factory });
    const otherCache = createOfflineCache({
      idb: otherIdb,
      isOnline: () => true,
      createObjectUrl: () => `blob:https://lab.example.com/other-${++urlSeq}`,
      revokeObjectUrl: () => {},
      client: {
        fetch: async (input) => {
          otherFetches.push(String(input));
          return new Response(new Uint8Array([1, 2]), { status: 200, headers: { 'content-type': 'image/png' } });
        },
      },
    });
    await assert.rejects(
      otherCache.acquireBlobUrl(bigId, { thumbWidth: 320, cacheOnly: true }),
      { code: 'E_OFFLINE_UNCACHED' },
    );
    const otherLease = await otherCache.acquireBlobUrl(bigId, { thumbWidth: 320, storeId: 'other' });
    assert.deepEqual(otherFetches, [`/api/blobs/${bigId}?w=320&store_id=other`]);
    otherLease.release();

    const bobIdb = createIdbStorage({ instanceId: 'inst-thumb', principalHash: phBob, storeId: 'default', indexedDB: harness.factory });
    const bobCache = createOfflineCache({ idb: bobIdb, isOnline: () => false });
    await assert.rejects(
      bobCache.acquireBlobUrl(bigId, { thumbWidth: 320, cacheOnly: true }),
      { code: 'E_OFFLINE_UNCACHED' },
    );

    // (e) Memory warning revokes off-screen thumb lease synchronously and fires onMemoryWarning;
    //     re-acquire hits IDB with 0 network.
    let revokedCb = 0;
    tLease3.release();
    const warmThumb = await cache.acquireBlobUrl(bigId, { thumbWidth: 320, visible: false, onRevoke: () => { revokedCb += 1; } });
    assert.equal(liveUrls.size, 1);
    assert.equal(cache.handleMemoryWarning(), 1);
    assert.equal(warmThumb.revoked, true);
    assert.equal(revokedCb, 1);
    assert.equal(memWarnings, 1);
    assert.equal(liveUrls.size, 0);
    const fetchesBeforeReacq = fetches.length;
    const reThumb = await cache.acquireBlobUrl(bigId, { thumbWidth: 320, visible: false });
    assert.equal(fetches.length, fetchesBeforeReacq, 're-acquired thumb from IDB after memory warning');

    // (f) 401 wipes thumb + full-res + held pending write in <= 100 ms, preserving staged blob & other store.
    const racingId = '3'.repeat(64);
    holdWrites = true;
    const racingLease = await cache.acquireBlobUrl(racingId, { thumbWidth: 320 });
    assert.equal(heldWrites.length, 1);
    const clearsBefore = remoteClears;
    const t0 = performance.now();
    const wipeP = cache.handleAuthRequired();
    assert.equal(reThumb.revoked, true, '401 revokes active thumb synchronously');
    assert.equal(racingLease.revoked, true, '401 revokes racing thumb synchronously');
    assert.equal(liveUrls.size, 0);
    assert.ok(remoteClears > clearsBefore, 'onRemoteClear invoked synchronously');
    assert.equal(cache.peekBlobMeta(bigId), null);
    await flushWrites();
    await wipeP;
    assert.ok(performance.now() - t0 <= 100, '401 thumbnail wipe <= 100 ms');
    const storeMap = harness.getStoreMap(baseIdb.dbName, 'blobs')!;
    assert.equal(storeMap.has(`thumb:320:${bigId}`), false);
    assert.equal(storeMap.has(`thumb:320:${racingId}`), false, 'epoch-fenced racing putBlob must not land');
    assert.equal(storeMap.has(bigId), false);
    assert.equal((await cache.getBlobMeta(staged.id))?.state, 'staged', 'staged blob preserved');
    assert.equal(harness.getStoreMap(otherIdb.dbName, 'blobs')?.has(`thumb:320:${bigId}`), true, 'other store untouched');

    // (g) BroadcastChannel cache-purge revokes warm thumb lease synchronously on delivery (<= 100 ms).
    const bcThumb = await cache.acquireBlobUrl(bigId, { thumbWidth: 320 });
    const tBc = performance.now();
    const bc = new BroadcastChannel('imp-ui-v2:cache-purge');
    bc.postMessage({ dbName: baseIdb.dbName, instanceId: 'inst-thumb' });
    await new Promise<void>((resolve) => {
      const deadline = Date.now() + 90;
      const poll = (): void => {
        if (bcThumb.revoked || Date.now() >= deadline) resolve();
        else setTimeout(poll, 2);
      };
      poll();
    });
    bc.close();
    assert.equal(bcThumb.revoked, true);
    assert.equal(liveUrls.size, 0);
    assert.ok(performance.now() - tBc <= 100, 'BroadcastChannel thumb wipe <= 100 ms');

    // (g2) M0.4: unsupported/failed thumbnail statuses (400/415/422/500/501/502/503) fall back
    //      cleanly to full-res, while 403/404/401 stay fail-closed with zero full-res retry.
    for (const [idx, code] of [400, 415, 422, 500, 501, 502, 503].entries()) {
      const fbId = (0x80 + idx).toString(16).padStart(64, '0');
      const before = fetches.length;
      nextStatus = code;
      const lease = await cache.acquireBlobUrl(fbId, { thumbWidth: 320 });
      assert.equal(lease.size, fullBytes.byteLength, `status ${code} must fall back to full-res`);
      assert.deepEqual(
        fetches.slice(before).map((f) => f.url),
        [`/api/blobs/${fbId}?w=320`, `/api/blobs/${fbId}`],
      );
      lease.release();
    }
    for (const [idx, code] of [403, 404].entries()) {
      const denyId = (0x90 + idx).toString(16).padStart(64, '0');
      const before = fetches.length;
      nextStatus = code;
      await assert.rejects(cache.acquireBlobUrl(denyId, { thumbWidth: 320 }), { status: code });
      assert.deepEqual(fetches.slice(before).map((f) => f.url), [`/api/blobs/${denyId}?w=320`]);
    }

    // (h) 401 response during thumbnail fetch triggers handleAuthRequired wipe.
    nextStatus = 401;
    const clearsBefore401 = remoteClears;
    await assert.rejects(cache.acquireBlobUrl('4'.repeat(64), { thumbWidth: 320 }), { status: 401 });
    assert.ok(remoteClears > clearsBefore401);

    cache.dispose();
    otherCache.dispose();
    bobCache.dispose();
    baseIdb.close();
    otherIdb.close();
    bobIdb.close();
  });

  it('9. RC S6: evicts ReadCache L1+L2 on 403 ACL revocation and serves untouched L2 threads after mutation_seq confirms', async () => {
    const harness = createFakeIdb();
    const uid = '01960000-0000-7000-8000-00000000a602';
    const vs = 'u_1234567890abcdef';
    const idb = createIdbStorage({
      instanceId: 'inst-s6',
      principalHash: computePrincipalHash('alice', true),
      storeId: 'default',
      indexedDB: harness.factory,
    });
    const l2 = createOfflineCache({ idb });
    let denyT1 = false;
    let netGets = 0;
    const rc = createReadCache({
      l2,
      scheduleIdle: (cb) => { const t = setTimeout(cb, 0); return () => clearTimeout(t); },
      transport: async (url, init) => {
        if ((init?.method ?? 'GET').toUpperCase() !== 'GET') {
          return new Response(JSON.stringify({ ok: true, seq: 15 }), {
            status: 200,
            headers: { 'content-type': 'application/json' },
          });
        }
        netGets++;
        const u = new URL(url, 'http://imp.local');
        const tr = u.searchParams.get('thread_root_id');
        if (tr === 't1' && denyT1) {
          return new Response(JSON.stringify({ error: 'forbidden' }), {
            status: 403,
            headers: { 'content-type': 'application/json' },
          });
        }
        const dom = tr ? `thread:${tr}` : 'tasks';
        return new Response(JSON.stringify({ dom }), {
          status: 200,
          headers: {
            'content-type': 'application/json',
            etag: `W/"${dom}:01960000-000:${vs}:1:0:0123456789abcdef"`,
          },
        });
      },
    });

    rc.noteSseConnected('default', { headSeq: 14, bootId: 'b-s6', revEpoch: 'ep-s6' });
    rc.applyBootPayload({
      as_of_seq: 14,
      store_uid: uid,
      schema_version: 2,
      rev_epoch: 'ep-s6',
      domain_revs: { channels: 1, 'channels:registry': 1, plugins: 1, 'plugins:gate': 1, 'thread:t1': 1, 'thread:t2': 1, tasks: 1, settings: 1 },
      viewer_revs: {},
      chrome_summary: null,
      active_seed: null,
    });
    await rc.request('/api/feed?thread_root_id=t1');
    await rc.request('/api/feed?thread_root_id=t2');
    await rc.flushIdle();
    assert.ok(await l2.getPage('rc:v1:/api/feed?thread_root_id=t1'));
    assert.ok(await l2.getPage('rc:v1:/api/feed?thread_root_id=t2'));

    // Mutation sets prefix-dirty thread:; confirmed domain_rev(15) clears it so untouched L2 thread:t2 hits L2 at 0-HTTP.
    const postRes = await rc.request('/api/tasks', { method: 'POST', body: '{}' });
    assert.deepEqual(await postRes.json(), { ok: true, seq: 15 });
    assert.equal(rc.isUrlFresh('/api/feed?thread_root_id=t2'), false);
    rc.applyDomainRevEvent({ store_id: 'default', store_uid: uid, as_of_seq: 15, revs: { tasks: 2 } });
    assert.equal(rc.isUrlFresh('/api/feed?thread_root_id=t2'), true);

    // 403 GET evicts both L1 and L2 page for thread:t1.
    denyT1 = true;
    rc.applyDomainRevEvent({ store_id: 'default', store_uid: uid, as_of_seq: 16, revs: { 'channels:registry': 2 } });
    const res403 = await rc.request('/api/feed?thread_root_id=t1');
    assert.equal(res403.status, 403);
    assert.equal(rc.peek('/api/feed?thread_root_id=t1'), null);
    assert.equal(await l2.getPage('rc:v1:/api/feed?thread_root_id=t1'), null);
    assert.ok(netGets >= 3);

    rc.dispose();
    l2.dispose();
    idb.close();
  });

  it('10. RC S7: 1,000-page zero-payload-scan boot/prewarm/stats/fence/trim/wipe, legacy pm: drift backfill, tier eviction, quota clamping & tombstones', async () => {
    const MIB = 1024 * 1024;
    const harness = createFakeIdb();
    const ph = computePrincipalHash('rc-s7-user', true);
    let now = 100_000;

    // --- (a) 1,000 cached pages: 0 payload reads on boot/stats/fence/trim/wipe/touch/markStale; prewarm <= capN ---
    const idb = createIdbStorage({ instanceId: 'inst-s7', principalHash: ph, storeId: 'default', indexedDB: harness.factory });
    const cache1 = createOfflineCache({ idb, now: () => (now += 10), storeUid: 'uid-s7', schemaVersion: 3 });

    const staged = await cache1.stageBlob(new Blob(['keep-staged'], { type: 'image/png' }), { pinRef: 'op:op-s7', filename: 's.png' });
    await idb.saveOutbox([makeOutboxEntry('op-s7', 'default', [staged.id])]);
    await cache1.putDraft('chat:main', { text: 'keep-draft' });
    await idb.saveLocal('pref.theme', 'dark');

    // Seed 1,000 thread pages via batched putPages({ tier: 'archive', promoteL1: false }) -> 0 L1 churn.
    const batchInputs = Array.from({ length: 1_000 }, (_, i) => ({
      key: feedThreadPageKey(`t${i}`, 75),
      scopeKey: feedThreadScopeKey(`t${i}`),
      kind: 'thread' as const,
      asOfSeq: 50,
      payload: { thread_root_id: `t${i}`, replies: [{ id: `r${i}`, text: 'body' }] },
    }));
    const written = await cache1.putPages(batchInputs, { tier: 'archive', promoteL1: false, batchSize: 64 });
    assert.equal(written, 1_000);
    assert.equal(cache1.l1Bytes, 0, 'putPages(promoteL1: false) inserts 0 L1 bytes');
    assert.equal(cache1.peekPage(feedThreadPageKey('t0', 75)), null);

    // Add 1 pinned snap + 1 primary head page.
    await cache1.putPage({ key: snapPageKey('mvp_plugins'), scopeKey: 'snap', kind: 'snap', pinned: 1, payload: { v: 3 } });
    await cache1.putPage({ key: feedChannelPageKey('main', 75), scopeKey: feedChannelScopeKey('main'), kind: 'feed', asOfSeq: 50, payload: { posts: [{ id: 'm1' }] } });
    cache1.dispose();

    // Reload fresh handle against the 1,002-page IDB.
    const cache2 = createOfflineCache({ idb, now: () => (now += 10), storeUid: 'uid-s7', schemaVersion: 3 });
    harness.resetCounters();

    // prewarmL1(maxEntries: 8): reads strictly <= 8 pages payloads, 0 full scans.
    const warmed = await cache2.prewarmL1!({ maxEntries: 8 });
    assert.ok(warmed > 0 && warmed <= 8);
    assert.equal(harness.getAllCalls.get('pages') ?? 0, 0, 'prewarmL1 never calls pages.getAll()');
    assert.equal(harness.cursorCalls.get('pages') ?? 0, 0, 'prewarmL1 never cursors pages');
    assert.ok((harness.getCalls.get('pages') ?? 0) <= 8, `prewarmL1 read ${harness.getCalls.get('pages')} <= 8 payloads`);

    // stats() reads 0 pages payloads and 0 blobs.getAll().
    harness.resetCounters();
    const st = await idb.stats();
    assert.equal(st.pages.count, 1_002);
    assert.equal(harness.getAllCalls.get('pages') ?? 0, 0);
    assert.equal(harness.cursorCalls.get('pages') ?? 0, 0);
    assert.equal(harness.getCalls.get('pages') ?? 0, 0);
    assert.equal(harness.getAllCalls.get('blobs') ?? 0, 0);

    // Reading an archive entry promotes it cleanly to L1, and throttled touch writes 0 `pages` rows (only `meta`).
    harness.resetCounters();
    const archHit = await cache2.getPage<{ thread_root_id: string }>(feedThreadPageKey('t500', 75));
    assert.equal(archHit?.payload.thread_root_id, 't500');
    assert.ok(cache2.peekPage(feedThreadPageKey('t500', 75)), 'getPage promoted archive page into L1');
    now += 120_000;
    assert.ok(cache2.peekPage(feedThreadPageKey('t500', 75)));
    await new Promise((r) => setTimeout(r, 15));
    assert.equal(harness.putCalls.get('pages') ?? 0, 0, 'touch updates meta pm: only, 0 pages puts');
    assert.ok((harness.putCalls.get('meta') ?? 0) >= 1);

    // markPagesStale writes 0 `pages` rows (only `meta`), and survives reload.
    harness.resetCounters();
    const marked = await cache2.markPagesStale();
    assert.ok(marked >= 1_000);
    assert.equal(harness.getCalls.get('pages') ?? 0, 0, 'markPagesStale reads 0 pages payloads');
    assert.equal(harness.putCalls.get('pages') ?? 0, 0, 'markPagesStale writes 0 pages payloads');
    assert.equal(cache2.peekPage(feedChannelPageKey('main', 75))?.stale, true);

    // syncStoreFence(adoptUnboundPages) with in-sync pm: reads 0 pages payloads.
    const cacheAdopt = createOfflineCache({ idb, now: () => (now += 10) });
    harness.resetCounters();
    await cacheAdopt.syncStoreFence({ storeUid: 'uid-s7', schemaVersion: 3, adoptUnboundPages: true, pagesAndBlobsOnly: true });
    assert.equal(harness.getAllCalls.get('pages') ?? 0, 0);
    assert.equal(harness.cursorCalls.get('pages') ?? 0, 0);
    cacheAdopt.dispose();

    // idb.ts QuotaExceededError trim reads 0 pages payloads when pm: is in sync and evicts archive before primary.
    await cache2.putPage({ key: feedChannelPageKey('prim-q', 75), scopeKey: feedChannelScopeKey('prim-q'), kind: 'feed', tier: 'primary', payload: { keep: 'primary' } });
    await cache2.putPage({ key: feedThreadPageKey('arch-q', 75), scopeKey: feedThreadScopeKey('arch-q'), kind: 'thread', tier: 'archive', promoteL1: false, payload: { drop: 'archive' } });
    harness.resetCounters();
    let qOnce = 1;
    harness.setQuotaFail((_db, stores) => stores.includes('local') && qOnce-- > 0);
    await idb.saveLocal('pref.qtest', 'ok');
    harness.setQuotaFail(null);
    assert.equal(harness.getAllCalls.get('pages') ?? 0, 0, 'idb.ts quota trim never calls pages.getAll()');
    assert.equal(harness.cursorCalls.get('pages') ?? 0, 0, 'idb.ts quota trim reads 0 pages payloads when pm: in sync');
    assert.equal(harness.getCalls.get('pages') ?? 0, 0);
    assert.equal(await cache2.getPage(feedThreadPageKey('arch-q', 75)), null, 'step 1 quota trim drops archive page first');
    assert.ok(await cache2.getPage(feedChannelPageKey('prim-q', 75)), 'step 1 quota trim spares primary page');

    // clearRemoteCache({ includePinnedPages: false }) reads 0 pages payloads & preserves pinned page + pm:.
    harness.resetCounters();
    await cache2.clearRemoteCache({ includePinnedPages: false, includeBlobs: false });
    assert.equal(harness.getAllCalls.get('pages') ?? 0, 0);
    assert.equal(harness.cursorCalls.get('pages') ?? 0, 0);
    assert.equal(harness.getCalls.get('pages') ?? 0, 0);
    assert.equal((await idb.stats()).pages.count, 1);
    assert.ok(harness.getStoreMap(idb.dbName, 'meta')?.has(`pm:${snapPageKey('mvp_plugins')}`), 'pinned pm: preserved');

    // handleAuthRequired uses pages.clear() directly (0 getAll/cursor) and preserves outbox/drafts/staged blobs.
    await cache2.putPage({ key: feedChannelPageKey('auth', 75), scopeKey: feedChannelScopeKey('auth'), kind: 'feed', payload: { secret: 1 } });
    harness.resetCounters();
    await cache2.handleAuthRequired();
    assert.equal(harness.clearCalls.get('pages') ?? 0, 1, 'handleAuthRequired uses pages.clear() directly');
    assert.equal(harness.getAllCalls.get('pages') ?? 0, 0);
    assert.equal(harness.cursorCalls.get('pages') ?? 0, 0);
    assert.equal((await idb.loadOutbox()).length, 1);
    assert.deepEqual(await cache2.getDraft('chat:main'), { text: 'keep-draft' });
    assert.equal((await cache2.getBlob(staged.id))?.state, 'staged');
    cache2.dispose();
    idb.close();

    // --- (b) Legacy DB without pm: + LKG rollback drift recovery (missing + orphan pm:) ---
    const legIdb = createIdbStorage({ instanceId: 'inst-s7-leg', principalHash: ph, storeId: 'default', indexedDB: harness.factory });
    await legIdb.saveOutbox([makeOutboxEntry('op-leg', 'default')]);
    await legIdb.saveLocal('k-leg', 'v-leg');
    await legIdb.saveCheckpoint({
      meta: { storeId: 'default', storeUid: 'uid-leg', schemaVersion: 1, lastSeq: 5, lastTxSeq: 5, updatedAt: 100 },
      nodes: [], rows: [], edges: [],
    });
    const rawDb = (await legIdb.open())!;
    await new Promise<void>((res, rej) => {
      const tx = rawDb.transaction(['pages', 'meta', 'drafts'], 'readwrite');
      tx.objectStore('pages').put({
        key: 'feed:ch:legacy:l75:chead', scopeKey: 'feed:ch:legacy', kind: 'feed',
        storeUid: 'uid-leg', schemaVersion: 1, asOfSeq: 5, fetchedAt: 10, touchedAt: 10, bytes: 32, payload: { posts: [{ id: 'leg-1' }] },
      });
      tx.objectStore('pages').put({
        key: 'snap:mvp_plugins', scopeKey: 'snap', kind: 'snap', pinned: 1,
        storeUid: 'uid-leg', schemaVersion: 1, asOfSeq: 5, fetchedAt: 10, touchedAt: 10, bytes: 20, payload: { v: 1 },
      });
      tx.objectStore('meta').put({
        key: 'pm:orphan-key', scopeKey: 'feed:ch:gone', kind: 'feed', tier: 'primary',
        bytes: 10, pinned: 0, stale: false, touchedAt: 1, fetchedAt: 1, storeUid: 'uid-leg', schemaVersion: 1, asOfSeq: 1,
      });
      tx.objectStore('drafts').put({ key: 'd-leg', value: { text: 'unsent' }, updatedAt: 10 });
      tx.oncomplete = () => res();
      tx.onabort = () => rej(tx.error);
    });
    const legCache = createOfflineCache({ idb: legIdb, storeUid: 'uid-leg', schemaVersion: 1 });
    assert.equal(await legCache.prewarmL1!({ maxEntries: 4 }), 2);
    const legMeta = harness.getStoreMap(legIdb.dbName, 'meta')!;
    assert.equal(legMeta.has('m'), true, 'meta.m preserved');
    assert.equal(legMeta.has('pm:feed:ch:legacy:l75:chead'), true, 'missing legacy pm: backfilled');
    assert.equal(legMeta.has('pm:snap:mvp_plugins'), true, 'pinned pm: backfilled');
    assert.equal(legMeta.has('pm:orphan-key'), false, 'orphan pm: dropped');
    assert.equal((await legIdb.loadOutbox()).length, 1);
    assert.deepEqual(await legCache.getDraft('d-leg'), { text: 'unsent' });
    assert.equal((await legIdb.load()).localPersisted['k-leg'], 'v-leg');
    legCache.dispose();
    legIdb.close();

    // --- (c) Tier-aware eviction (archive evicted before primary/snap even if archive is newer) & archive QuotaExceededError ---
    const tierIdb = createIdbStorage({ instanceId: 'inst-s7-tier', principalHash: ph, storeId: 'default', indexedDB: harness.factory });
    let tNow = 1_000;
    const tierCache = createOfflineCache({ idb: tierIdb, now: () => (tNow += 100), maxPagesBytes: 1_200, maxPages: 64 });
    await tierCache.putPage({ key: 'snap:keep', scopeKey: 'snap', kind: 'snap', payload: { s: 'x'.repeat(180) } });
    await tierCache.putPage({ key: 'feed:ch:main:l75:chead', scopeKey: 'feed:ch:main', kind: 'feed', tier: 'primary', payload: { p: 'y'.repeat(280) } });
    // Now write newer archive pages well past 1,200 B: oldest archive must evict first, primary + snap stay untouched!
    for (let i = 0; i < 12; i++) {
      await tierCache.putPage({
        key: feedThreadPageKey(`arch-${i}`, 75),
        scopeKey: feedThreadScopeKey(`arch-${i}`),
        kind: 'thread',
        tier: 'archive',
        promoteL1: false,
        payload: { a: 'z'.repeat(220), i },
      });
    }
    assert.ok(await tierCache.getPage('snap:keep'), 'snap preserved under archive flood');
    assert.ok(await tierCache.getPage('feed:ch:main:l75:chead'), 'older primary preserved over newer archive');
    assert.equal(await tierCache.getPage(feedThreadPageKey('arch-0', 75)), null, 'oldest archive evicted first');
    assert.ok(await tierCache.getPage(feedThreadPageKey('arch-11', 75)), 'newest archive retained');

    // QuotaExceededError during archive write evicts archive and pauses archiveHeadroomOk WITHOUT latching permanent storageDegraded.
    assert.equal(tierCache.storageDegraded, false);
    assert.equal(tierCache.archiveHeadroomOk(), true);
    harness.setQuotaFail(() => true);
    const archOk = await tierCache.putPage({
      key: feedThreadPageKey('arch-fail', 75),
      scopeKey: feedThreadScopeKey('arch-fail'),
      kind: 'thread',
      tier: 'archive',
      promoteL1: false,
      payload: { a: 'q'.repeat(100) },
    });
    harness.setQuotaFail(null);
    assert.equal(archOk, false);
    assert.equal(tierCache.quotaPressured, true, 'quotaPressured reported so RC S9 pauses archive trickle');
    assert.equal(tierCache.archiveHeadroomOk(), false);
    assert.equal(tierCache.storageDegraded, false, 'archive quota yield must not latch permanent storageDegraded');
    assert.ok(await tierCache.getPage('feed:ch:main:l75:chead'), 'primary still intact after archive quota yield');
    tierCache.dispose();
    tierIdb.close();

    // --- (d) Quota clamping & navigator.storage.estimate() quirks ---
    const qIdb = createIdbStorage({ instanceId: 'inst-s7-q', principalHash: ph, storeId: 'default', indexedDB: harness.factory });
    let estBehavior: () => Promise<{ quota?: number; usage?: number } | null | undefined> = async () => null;
    const qCache = createOfflineCache({
      idb: qIdb,
      isMobile: true,
      estimateStorage: () => estBehavior(),
    });
    assert.equal(qCache.maxPagesBytes, 128 * MIB);
    // Missing/null -> unclamped default.
    assert.equal(await qCache.refreshStorageQuota(), 128 * MIB);
    // Rejecting -> unclamped default.
    estBehavior = async () => { throw new Error('estimate denied'); };
    assert.equal(await qCache.refreshStorageQuota(), 128 * MIB);
    // quota = 0 or undefined -> unclamped default.
    estBehavior = async () => ({ quota: 0, usage: 0 });
    assert.equal(await qCache.refreshStorageQuota(), 128 * MIB);
    estBehavior = async () => ({ usage: 10 * MIB });
    assert.equal(await qCache.refreshStorageQuota(), 128 * MIB);
    // Tight 80 MiB quota -> reserves max(64 MiB, 15% = 12 MiB) = 64 MiB -> clamps to 16 MiB, archiveHeadroomOk === false.
    estBehavior = async () => ({ quota: 80 * MIB, usage: 0 });
    assert.equal(await qCache.refreshStorageQuota(), 16 * MIB);
    assert.equal(qCache.effectiveMaxPagesBytes, 16 * MIB);
    assert.equal(qCache.archiveHeadroomOk(), false);
    // Multi-partition usage (500 MiB quota, 400 MiB sibling usage, reserve 75 MiB -> 25 MiB left < 32 MiB).
    estBehavior = async () => ({ quota: 500 * MIB, usage: 400 * MIB });
    assert.equal(await qCache.refreshStorageQuota(), 25 * MIB);
    assert.equal(qCache.archiveHeadroomOk(), false);
    // Generous 2 GiB quota with 100 MiB usage -> full 128 MiB cap & archiveHeadroomOk === true.
    estBehavior = async () => ({ quota: 2048 * MIB, usage: 100 * MIB });
    assert.equal(await qCache.refreshStorageQuota(), 128 * MIB);
    assert.equal(qCache.archiveHeadroomOk(), true);
    qCache.dispose();
    qIdb.close();

    // --- (e) Targeted stripDeletedNode + bounded persisted tombstones (incl. read_cache 11-tuple & seq pruning) ---
    const tbIdb = createIdbStorage({ instanceId: 'inst-s7-tb', principalHash: ph, storeId: 'default', indexedDB: harness.factory });
    const tbCache = createOfflineCache({ idb: tbIdb, storeUid: 'uid-tb', schemaVersion: 1 });
    await tbCache.putPage({
      key: feedThreadPageKey('t1', 75), scopeKey: feedThreadScopeKey('t1'), kind: 'thread', asOfSeq: 10,
      payload: { replies: [{ id: 'n1' }, { id: 'keep1' }] },
    });
    await tbCache.putPage({
      key: feedThreadPageKey('t2', 75), scopeKey: feedThreadScopeKey('t2'), kind: 'thread', asOfSeq: 10,
      payload: { replies: [{ id: 'n2' }, { id: 'keep2' }] },
    });
    await tbCache.putPage({
      key: 'rc:v1:/api/feed?channel=main&limit=75', scopeKey: 'rc:feed', kind: 'read_cache', asOfSeq: 10,
      payload: ['feed:main', 'vs1', 'W/"et"', 0, { 'feed:main': 1 }, {}, true, 1, { posts: [{ id: 'n2' }, { id: 'keep3' }] }, 'b1', 're1'],
    });
    await tbCache.putPage({
      key: feedThreadPageKey('t3-newer', 75), scopeKey: feedThreadScopeKey('t3-newer'), kind: 'thread', asOfSeq: 20,
      payload: { replies: [{ id: 'n2' }, { id: 'keep4' }] },
    });

    // Hinted delete for n1 in t1 reads ONLY t1 (1 pages.get) and 0 other thread pages.
    harness.resetCounters();
    assert.equal(await tbCache.stripDeletedNode('n1', { threadId: 't1' }), 1);
    assert.equal(harness.getCalls.get('pages') ?? 0, 1, 'targeted delete reads strictly 1 hinted thread page');
    assert.deepEqual((await tbCache.getPage<{ replies: Array<{ id: string }> }>(feedThreadPageKey('t1', 75)))?.payload.replies.map((r) => r.id), ['keep1']);

    // Unhinted delete for n2 at seq=12 reads 0 pages payloads and persists tombstone in meta['dt'].
    harness.resetCounters();
    await tbCache.stripDeletedNode('n2', { seq: 12 });
    assert.equal(harness.getCalls.get('pages') ?? 0, 0, 'unhinted delete reads 0 pages payloads');
    tbCache.dispose();

    // Reload: tombstone strips n2 from thread t2 (seq 10 <= 12) and read_cache 11-tuple, but NOT t3-newer (seq 20 > 12).
    const tbReload = createOfflineCache({ idb: tbIdb, storeUid: 'uid-tb', schemaVersion: 1 });
    const t2Hit = await tbReload.getPage<{ replies: Array<{ id: string }> }>(feedThreadPageKey('t2', 75));
    assert.deepEqual(t2Hit?.payload.replies.map((r) => r.id), ['keep2']);
    const rcHit = await tbReload.getPage<unknown[]>('rc:v1:/api/feed?channel=main&limit=75');
    assert.equal(rcHit?.payload.length, 11, 'read_cache 11-tuple envelope preserved');
    assert.equal(rcHit?.payload[10], 're1', 'rev_epoch a[10] preserved');
    assert.deepEqual((rcHit?.payload[8] as { posts: Array<{ id: string }> }).posts.map((p) => p.id), ['keep3']);
    const t3Hit = await tbReload.getPage<{ replies: Array<{ id: string }> }>(feedThreadPageKey('t3-newer', 75));
    assert.deepEqual(t3Hit?.payload.replies.map((r) => r.id), ['n2', 'keep4'], 'newer asOfSeq > tombstone.seq not stripped');

    // Tombstone overflow (> 1,024) stays bounded and falls back to markPagesStale().
    const ovfKey = feedChannelPageKey('ovf', 75);
    await tbReload.putPage({ key: ovfKey, scopeKey: feedChannelScopeKey('ovf'), kind: 'feed', asOfSeq: 25, payload: { posts: [{ id: 'keep-ovf' }] } });
    assert.equal(tbReload.peekPage(ovfKey)?.stale, undefined);
    const dtRow = {
      key: 'dt',
      items: Array.from({ length: 1_024 }, (_, i) => ({ id: `old-${i}`, seq: 1, at: 1 })),
    };
    harness.getStoreMap(tbIdb.dbName, 'meta')?.set('dt', dtRow);
    const tbOvf = createOfflineCache({ idb: tbIdb, storeUid: 'uid-tb', schemaVersion: 1 });
    await tbOvf.stripDeletedNode('overflow-trigger', { seq: 30 });
    const dtAfter = harness.getStoreMap(tbIdb.dbName, 'meta')?.get('dt') as { items: unknown[] } | undefined;
    assert.equal(dtAfter?.items.length, 1_024, 'tombstone table stays capped at 1,024');
    assert.equal((await tbOvf.getPage(ovfKey))?.stale, true, 'overflow marks head pages stale');
    tbOvf.dispose();

    // clearRemoteCache clears tombstones.
    await tbReload.clearRemoteCache();
    assert.equal(harness.getStoreMap(tbIdb.dbName, 'meta')?.has('dt'), false, 'clearRemoteCache clears tombstones');
    tbReload.dispose();
    tbIdb.close();
  });

  it('11. RC S7 R2: syncStoreFence(pagesAndBlobsOnly: true) wipes unpinned IDB pages, pm:, orphans & dt when pageIndex is seeded (0 payload reads)', async () => {
    const harness = createFakeIdb();
    const ph = computePrincipalHash('rc-s7-r2-fence', true);
    const idb = createIdbStorage({ instanceId: 'inst-s7-pb', principalHash: ph, storeId: 'default', indexedDB: harness.factory });
    const cache = createOfflineCache({ idb, storeUid: 'uid-1', schemaVersion: 1 });
    const pinKey = snapPageKey('mvp_plugins');
    const feedKey = feedChannelPageKey('main', 75);
    const thKey = feedThreadPageKey('t-pb', 75);
    const blobA = 'a'.repeat(64);
    const blobB = 'b'.repeat(64);

    await idb.saveCheckpoint({
      meta: { storeId: 'default', storeUid: 'uid-1', schemaVersion: 1, lastSeq: 5, lastTxSeq: 5, updatedAt: 100 },
      nodes: [{ id: 'n-keep', tags: ['note'], owner: 'human:alice', body: { ok: true }, version: 1, updated_at: 100 }],
      rows: [],
      edges: [],
    });
    const staged = await cache.stageBlob(new Blob(['staged'], { type: 'image/png' }), { pinRef: 'op:pb-1', filename: 's.png' });
    await cache.putBlob(blobA, new Blob(['cached-a'], { type: 'image/png' }));
    await cache.putPage({ key: pinKey, scopeKey: 'snap', kind: 'snap', pinned: 1, payload: { v: 1 } });
    await cache.putPage({ key: feedKey, scopeKey: feedChannelScopeKey('main'), kind: 'feed', asOfSeq: 5, payload: { posts: [{ id: 'p1' }] } });
    await cache.putPage({ key: thKey, scopeKey: feedThreadScopeKey('t-pb'), kind: 'thread', asOfSeq: 5, promoteL1: false, payload: { replies: [{ id: 'r1' }] } });
    await cache.prewarmL1!({ maxEntries: 8 });
    await cache.stripDeletedNode('gone-1', { seq: 5 });
    harness.getStoreMap(idb.dbName, 'meta')!.set('pm:stale-orphan', {
      key: 'pm:stale-orphan', scopeKey: 'feed:ch:gone', kind: 'feed', tier: 'primary',
      bytes: 8, pinned: 0, stale: false, touchedAt: 1, fetchedAt: 1, storeUid: 'uid-1', schemaVersion: 1, asOfSeq: 1,
    });

    const pagesMap = () => harness.getStoreMap(idb.dbName, 'pages')!;
    const metaMap = () => harness.getStoreMap(idb.dbName, 'meta')!;
    const pmKeys = () => [...metaMap().keys()].filter((k) => k.startsWith('pm:')).sort();
    assert.equal(pagesMap().size, 3);
    assert.equal(metaMap().has('dt'), true);

    // storeUid rotation with pagesAndBlobsOnly: true and already-seeded pageIndex.
    harness.resetCounters();
    assert.equal(await cache.syncStoreFence({ storeUid: 'uid-next', pagesAndBlobsOnly: true }), true);
    assert.equal(harness.getAllCalls.get('pages') ?? 0, 0);
    assert.equal(harness.cursorCalls.get('pages') ?? 0, 0);
    assert.equal(harness.getCalls.get('pages') ?? 0, 0);
    assert.deepEqual([...pagesMap().keys()], [pinKey], '0 unpinned pages remain after storeUid fence wipe');
    assert.deepEqual(pmKeys(), [`pm:${pinKey}`], '0 unpinned/orphan pm: rows remain after storeUid fence wipe');
    assert.equal(metaMap().has('dt'), false, 'meta.dt cleared after storeUid fence wipe');
    assert.equal(metaMap().has('m'), true, 'meta.m preserved on pagesAndBlobsOnly wipe');
    assert.equal(harness.getStoreMap(idb.dbName, 'records')!.size, 1, 'records preserved on pagesAndBlobsOnly wipe');
    assert.equal(await cache.getBlob(blobA), null, 'unpinned cached blob wiped on storeUid change');
    assert.equal((await cache.getBlob(staged.id))?.state, 'staged', 'staged blob preserved');

    // schemaVersion bump with pagesAndBlobsOnly: true and already-seeded pageIndex.
    await cache.putBlob(blobB, new Blob(['cached-b'], { type: 'image/png' }));
    await cache.putPage({ key: feedKey, scopeKey: feedChannelScopeKey('main'), kind: 'feed', asOfSeq: 9, promoteL1: false, payload: { posts: [{ id: 'p2' }] } });
    await cache.prewarmL1!({ maxEntries: 8 });
    await cache.stripDeletedNode('gone-2', { seq: 9 });
    assert.equal(pagesMap().size, 2);
    assert.equal(metaMap().has('dt'), true);

    harness.resetCounters();
    assert.equal(await cache.syncStoreFence({ schemaVersion: 2, pagesAndBlobsOnly: true }), true);
    assert.equal(harness.getAllCalls.get('pages') ?? 0, 0);
    assert.equal(harness.cursorCalls.get('pages') ?? 0, 0);
    assert.equal(harness.getCalls.get('pages') ?? 0, 0);
    assert.deepEqual([...pagesMap().keys()], [pinKey], '0 unpinned pages remain after schemaVersion fence wipe');
    assert.deepEqual(pmKeys(), [`pm:${pinKey}`], '0 unpinned pm: rows remain after schemaVersion fence wipe');
    assert.equal(metaMap().has('dt'), false, 'meta.dt cleared after schemaVersion fence wipe');
    assert.equal(metaMap().has('m'), true, 'meta.m preserved on schemaVersion pagesAndBlobsOnly wipe');
    assert.ok(await cache.getBlob(blobB), 'cached blob preserved on schema-only bump');

    // dt-only schemaVersion bump (0 unpinned pages) still clears meta.dt with 0 pages payload reads.
    await cache.stripDeletedNode('gone-3', { seq: 11 });
    assert.equal(metaMap().has('dt'), true);
    harness.resetCounters();
    assert.equal(await cache.syncStoreFence({ schemaVersion: 3, pagesAndBlobsOnly: true }), true);
    assert.equal(harness.getAllCalls.get('pages') ?? 0, 0);
    assert.equal(harness.cursorCalls.get('pages') ?? 0, 0);
    assert.equal(harness.getCalls.get('pages') ?? 0, 0);
    assert.equal(metaMap().has('dt'), false, 'meta.dt cleared even when 0 unpinned pages exist');

    cache.dispose();
    idb.close();
  });

  it('12. RC S7 R2: hinted stripDeletedNode & drift recovery preserve pm: metadata, and aborted putPage keeps tombstones', async () => {
    const harness = createFakeIdb();
    const ph = computePrincipalHash('rc-s7-r2-meta', true);
    let now = 1_000;
    const idb = createIdbStorage({ instanceId: 'inst-s7-meta', principalHash: ph, storeId: 'default', indexedDB: harness.factory });
    const cold = createOfflineCache({ idb, now: () => now });
    const tAdoptKey = feedThreadPageKey('t-adopt', 75);
    const tDriftKey = feedThreadPageKey('t-drift', 75);

    await cold.putPage({
      key: tAdoptKey, scopeKey: feedThreadScopeKey('t-adopt'), kind: 'thread', asOfSeq: 10,
      payload: { replies: [{ id: 'del-1' }, { id: 'del-unhinted' }, { id: 'keep-1' }] },
    });
    await cold.putPage({
      key: tDriftKey, scopeKey: feedThreadScopeKey('t-drift'), kind: 'thread', asOfSeq: 10,
      payload: { replies: [{ id: 'keep-d' }] },
    });
    await cold.syncStoreFence({ storeUid: 'uid-adopted', schemaVersion: 8, adoptUnboundPages: true, pagesAndBlobsOnly: true });
    const rawBefore = harness.getStoreMap(idb.dbName, 'pages')!.get(tAdoptKey) as { schemaVersion: number; storeUid: string | null };
    assert.equal(rawBefore.schemaVersion, 1, 'adoptUnboundPages updates pm: only');
    assert.equal(rawBefore.storeUid, null);

    now = 200_000;
    assert.ok(cold.peekPage(tAdoptKey));
    await new Promise((r) => setTimeout(r, 15));
    await cold.markPagesStale();
    await cold.stripDeletedNode('del-unhinted', { seq: 12 });
    assert.equal(await cold.stripDeletedNode('del-1', { threadId: 't-adopt' }), 1);

    const l1After = cold.peekPage<{ replies: Array<{ id: string }> }>(tAdoptKey);
    assert.ok(l1After, 'L1 entry must remain valid after hinted stripDeletedNode');
    assert.equal(l1After.schemaVersion, 8);
    assert.equal(l1After.storeUid, 'uid-adopted');
    assert.equal(l1After.stale, true);
    assert.ok(l1After.touchedAt >= 200_000);
    assert.deepEqual(l1After.payload.replies.map((r) => r.id), ['keep-1']);

    const pmAfter = harness.getStoreMap(idb.dbName, 'meta')!.get(`pm:${tAdoptKey}`) as {
      schemaVersion: number; storeUid: string | null; stale: boolean; touchedAt: number;
    };
    assert.equal(pmAfter.schemaVersion, 8);
    assert.equal(pmAfter.storeUid, 'uid-adopted');
    assert.equal(pmAfter.stale, true);
    assert.ok(pmAfter.touchedAt >= 200_000);
    cold.dispose();

    const reloaded = createOfflineCache({ idb, storeUid: 'uid-adopted', schemaVersion: 8, now: () => now });
    const hit = await reloaded.getPage<{ replies: Array<{ id: string }> }>(tAdoptKey);
    assert.ok(hit, 'adopted page must survive reload after hinted stripDeletedNode');
    assert.equal(hit.schemaVersion, 8);
    assert.equal(hit.storeUid, 'uid-adopted');
    assert.equal(hit.stale, true);
    assert.ok(hit.touchedAt >= 200_000);
    assert.deepEqual(hit.payload.replies.map((r) => r.id), ['keep-1']);
    reloaded.dispose();

    // Inject a raw page without pm: to force ensurePageIndex drift recovery; t-drift must keep adopted pm:.
    harness.getStoreMap(idb.dbName, 'pages')!.set('feed:ch:raw-drift:l75:chead', {
      key: 'feed:ch:raw-drift:l75:chead', scopeKey: 'feed:ch:raw-drift', kind: 'feed',
      storeUid: 'uid-adopted', schemaVersion: 8, asOfSeq: 10, fetchedAt: 500, touchedAt: 500, bytes: 12, payload: { posts: [] },
    });
    const drifted = createOfflineCache({ idb, storeUid: 'uid-adopted', schemaVersion: 8, now: () => now });
    await drifted.prewarmL1!({ maxEntries: 10 });
    const driftHit = drifted.peekPage<{ replies: Array<{ id: string }> }>(tDriftKey);
    assert.ok(driftHit, 'drift recovery must not fence-wipe previously adopted page');
    assert.equal(driftHit.schemaVersion, 8);
    assert.equal(driftHit.storeUid, 'uid-adopted');
    assert.equal(driftHit.stale, true);
    assert.equal(harness.getStoreMap(idb.dbName, 'meta')!.has('pm:feed:ch:raw-drift:l75:chead'), true);
    drifted.dispose();
    idb.close();

    // Aborted putPage must not prune in-memory tombstones before tx commit.
    const pIdb = createIdbStorage({ instanceId: 'inst-s7-prune', principalHash: ph, storeId: 'default', indexedDB: harness.factory });
    const pCache = createOfflineCache({ idb: pIdb, storeUid: 'uid-p', schemaVersion: 1 });
    const pKey = feedChannelPageKey('p', 75);
    await pCache.putPage({ key: pKey, scopeKey: feedChannelScopeKey('p'), kind: 'feed', asOfSeq: 10, payload: { posts: [{ id: 'tb-1' }, { id: 'ok' }] } });
    await pCache.stripDeletedNode('tb-1', { seq: 12 });
    harness.setQuotaFail(() => true);
    assert.equal(await pCache.putPage({
      key: pKey, scopeKey: feedChannelScopeKey('p'), kind: 'feed', tier: 'archive', asOfSeq: 20, payload: { posts: [{ id: 'ok' }] },
    }), false);
    harness.setQuotaFail(null);
    const pHit = await pCache.getPage<{ posts: Array<{ id: string }> }>(pKey);
    assert.deepEqual(pHit?.payload.posts.map((p) => p.id), ['ok'], 'in-memory tombstone retained after aborted putPage');
    assert.equal(harness.getStoreMap(pIdb.dbName, 'meta')!.has('dt'), true);
    pCache.dispose();
    pIdb.close();
  });

  it('13. RC S8b S7-P2 regressions: duplicate key evicted then re-inserted in putPages survives, and stripDeletedNode({ kind: "message" }) records tombstone', async () => {
    const harness = createFakeIdb();
    const ph = computePrincipalHash('rc-s8b-s7p2', true);
    let now = 1_000;

    // (a) Duplicate key evicted earlier in a single putPages batch and re-inserted later must survive in IDB + pageIndex.
    const dupIdb = createIdbStorage({ instanceId: 'inst-s8b-dup', principalHash: ph, storeId: 'default', indexedDB: harness.factory });
    const dupCache = createOfflineCache({
      idb: dupIdb,
      storeUid: 'uid-dup',
      schemaVersion: 1,
      maxPages: 2,
      now: () => (now += 10),
    });
    const kA = feedThreadPageKey('dup-a', 75);
    const kB = feedThreadPageKey('dup-b', 75);
    const kC = feedThreadPageKey('dup-c', 75);
    const written = await dupCache.putPages([
      { key: kA, scopeKey: feedThreadScopeKey('dup-a'), kind: 'thread', asOfSeq: 1, payload: { replies: [{ id: 'a-v1' }] } },
      { key: kB, scopeKey: feedThreadScopeKey('dup-b'), kind: 'thread', asOfSeq: 2, payload: { replies: [{ id: 'b-v1' }] } },
      { key: kC, scopeKey: feedThreadScopeKey('dup-c'), kind: 'thread', asOfSeq: 3, payload: { replies: [{ id: 'c-v1' }] } }, // evicts kA
      { key: kA, scopeKey: feedThreadScopeKey('dup-a'), kind: 'thread', asOfSeq: 4, payload: { replies: [{ id: 'a-v2' }] } }, // re-inserts kA (evicts kB)
    ], { batchSize: 16 });
    assert.ok(written >= 2);
    const pagesMap = harness.getStoreMap(dupIdb.dbName, 'pages')!;
    const metaMap = harness.getStoreMap(dupIdb.dbName, 'meta')!;
    assert.equal(pagesMap.has(kA), true, 're-inserted duplicate key kA must survive in IDB pages');
    assert.equal(metaMap.has(`pm:${kA}`), true, 're-inserted duplicate key kA must survive in IDB meta');
    assert.equal(pagesMap.has(kB), false, 'evicted kB must be deleted from IDB pages');
    assert.equal(pagesMap.has(kC), true, 'kC must remain in IDB pages');
    dupCache.clearMemory();
    const gotA = await dupCache.getPage<{ replies: Array<{ id: string }> }>(kA);
    assert.deepEqual(gotA?.payload.replies.map((r) => r.id), ['a-v2'], 're-inserted duplicate key kA must return v2 payload');
    dupCache.dispose();
    dupIdb.close();

    // (b) stripDeletedNode(id, { kind: 'message' }) without threadId/channel must fall back to recording a tombstone.
    const msgIdb = createIdbStorage({ instanceId: 'inst-s8b-msg', principalHash: ph, storeId: 'default', indexedDB: harness.factory });
    const msgCache = createOfflineCache({ idb: msgIdb, storeUid: 'uid-msg', schemaVersion: 1, now: () => (now += 10) });
    const thKey = feedThreadPageKey('th-msg', 75);
    await msgCache.putPage({
      key: thKey,
      scopeKey: feedThreadScopeKey('th-msg'),
      kind: 'thread',
      asOfSeq: 10,
      payload: { replies: [{ id: 'msg-del' }, { id: 'msg-keep' }] },
    });
    msgCache.clearMemory();
    await msgCache.stripDeletedNode('msg-del', { kind: 'message', seq: 15 });
    assert.equal(
      harness.getStoreMap(msgIdb.dbName, 'meta')!.has('dt'),
      true,
      'stripDeletedNode({ kind: "message" }) without threadId/channel must persist a tombstone',
    );
    const scrubbed = await msgCache.getPage<{ replies: Array<{ id: string }> }>(thKey);
    assert.deepEqual(
      scrubbed?.payload.replies.map((r) => r.id),
      ['msg-keep'],
      'tombstone recorded by { kind: "message" } must scrub msg-del on cold L2 read',
    );
    msgCache.dispose();
    msgIdb.close();
  });
});
