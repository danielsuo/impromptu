/**
 * Deterministic unit, boundary, fault-injection, and structural-contract suite for all 6 M2a
 * modules: `ui/core/{idb,sw}.ts` and `ui/core/transports/{sse_worker,store,frame,memory}.ts`.
 */

import assert from 'node:assert/strict';
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

import type {
  BootSnapshot,
  CheckpointInput,
  NodeRecord,
  OutboxEntry,
  PersistedCacheDump,
  PersistedMeta,
} from '../core/idb.ts';
import {
  DEFAULT_LEADER_TIMEOUT_MS,
  IDB_PREFIX,
  MAX_BOOT_SNAPSHOT_BYTES,
  createIdbStorage,
  createLeaderLock,
  decodeBootSnapshot,
  encodeBootSnapshot,
  formatIdbName,
  onCrossTabPurge,
  purgeAll,
  purgeInstance,
} from '../core/dist/idb.js';
import type { SwAckMsg, SwVersionMiss } from '../core/sw.ts';
import {
  SW_CACHE_PREFIX,
  createSwController,
  purgeServiceWorkerCaches,
  registerServiceWorker,
  versionCacheName,
} from '../core/dist/sw.js';
import type { FrameAvailability, FramePortOptions, FrameSelectionRef } from '../core/transports/frame.ts';
import {
  DEFAULT_FRAME_BURST,
  DEFAULT_FRAME_MAX_BYTES,
  DEFAULT_FRAME_RATE,
  ESCAPE_FOCUS_DIRS,
  FRAME_READ_KINDS,
  FRAME_VERSION,
  bindFramePort,
  createFrameChannel,
  createFrameTransport,
  verifyFrameMessage,
} from '../core/transports/dist/frame.js';
import { createMemoryTransport } from '../core/transports/dist/memory.js';
import type { EventSourceLike, MuxPort, SseClientMsg, SseWorkerMsg } from '../core/host/sse_worker.ts';
import { buildEventsUrl, createSseMuxHub, formatCursorVector, probeAuthStatus } from '../core/host/dist/sse_worker.js';
import type { InboundSyncEvent, SyncCursor, SyncTransport, TransportCommitRequest, TransportReadQuery } from '../core/host/store.ts';
import { createStoreTransport, isValidClientOpId, sqlLike } from '../core/host/dist/store.js';

const CORE_DIR = resolve(dirname(fileURLToPath(import.meta.url)), '..', 'core');
const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));
const tick = (): Promise<void> => new Promise((r) => setImmediate(r));

function makeNode(id: string, version = 1, body: Record<string, string | number | boolean | null> = { title: id }): NodeRecord {
  return { id, tags: ['note'], owner: 'human:alice', body, version, updated_at: 1_700_000_000_000 + version };
}

function makeOutbox(clientOpId: string, nodeId: string): OutboxEntry {
  return {
    clientOpId,
    storeId: 'default',
    door: 'two-way',
    dependsOn: [],
    preconditions: [{ NodeVersion: { id: nodeId, expected: 1 } }],
    ops: [{ PatchNode: { id: nodeId, patch: { title: 'edited' } } }],
    baseSnapshot: { [`node:${nodeId}`]: { title: nodeId } },
    status: 'queued',
    attempts: 0,
    createdAt: 1_700_000_000_100,
  };
}

/** Minimal deterministic in-memory `IDBFactory` supporting quota injection & raw corruption. */
function makeFakeIdb(opts: {
  failStores?: Set<string>;
  failRemaining?: number;
  openDelayMs?: number;
  onTx?: (stores: readonly string[], mode: IDBTransactionMode) => void;
} = {}) {
  let failLeft = opts.failRemaining ?? 0;
  const dbs = new Map<string, { stores: Map<string, { keyPath: string; idx: Map<string, string>; rows: Map<string, unknown> }>; conns: Set<IDBDatabase> }>();

  const mkReq = <T>(run: () => T, onDone?: () => void): IDBRequest<T> => {
    const req = { result: undefined as unknown as T, error: null as DOMException | null, onsuccess: null as ((ev: Event) => void) | null, onerror: null as ((ev: Event) => void) | null };
    queueMicrotask(() => {
      try {
        req.result = run();
        req.onsuccess?.(new Event('success'));
        onDone?.();
      } catch (e) {
        req.error = e instanceof DOMException ? e : new DOMException(String(e), 'UnknownError');
        req.onerror?.(new Event('error'));
      }
    });
    return req as unknown as IDBRequest<T>;
  };

  const factory = {
    async databases() {
      return [...dbs.keys()].map((name) => ({ name, version: 1 }));
    },
    deleteDatabase(name: string) {
      const req = { onsuccess: null as ((ev: Event) => void) | null, onerror: null as ((ev: Event) => void) | null, onblocked: null as ((ev: Event) => void) | null };
      queueMicrotask(() => {
        const entry = dbs.get(name);
        if (entry) {
          for (const c of [...entry.conns]) (c as { onversionchange?: ((ev: Event) => void) | null }).onversionchange?.(new Event('versionchange'));
          dbs.delete(name);
        }
        req.onsuccess?.(new Event('success'));
      });
      return req as unknown as IDBOpenDBRequest;
    },
    open(name: string, _version?: number) {
      const req = {
        result: undefined as unknown as IDBDatabase,
        error: null,
        onupgradeneeded: null as ((ev: Event) => void) | null,
        onsuccess: null as ((ev: Event) => void) | null,
        onerror: null as ((ev: Event) => void) | null,
        onblocked: null as ((ev: Event) => void) | null,
      };
      const finishOpen = () => {
        let entry = dbs.get(name);
        const created = !entry;
        if (!entry) dbs.set(name, entry = { stores: new Map(), conns: new Set() });
        const dbEntry = entry;
        let connClosed = false;
        const db = {
          onversionchange: null as ((ev: Event) => void) | null,
          onclose: null as ((ev: Event) => void) | null,
          forceClose() { connClosed = true; dbEntry.conns.delete(db as unknown as IDBDatabase); db.onclose?.(new Event('close')); },
          objectStoreNames: { contains: (n: string) => dbEntry.stores.has(n) },
          createObjectStore(n: string, cfg: { keyPath: string }) {
            const st = { keyPath: cfg.keyPath, idx: new Map<string, string>(), rows: new Map<string, unknown>() };
            dbEntry.stores.set(n, st);
            return { createIndex: (iname: string, kp: string) => { st.idx.set(iname, kp); } };
          },
          transaction(names: string | string[], mode: IDBTransactionMode = 'readonly') {
            if (connClosed || !dbEntry.conns.has(db as unknown as IDBDatabase)) throw new DOMException('Connection closed', 'InvalidStateError');
            const list = Array.isArray(names) ? names : [names];
            opts.onTx?.(list, mode);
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
                const done = () => {
                  if (--pending === 0 && !aborted) queueMicrotask(() => { if (!aborted) tx.oncomplete?.(new Event('complete')); });
                };
                const guardQuota = () => {
                  if (aborted) throw tx.error ?? new DOMException('Aborted', 'AbortError');
                  if (mode === 'readwrite' && failLeft > 0 && (!opts.failStores || opts.failStores.has(sn))) {
                    failLeft--;
                    aborted = true;
                    if (snaps) for (const [k, snap] of snaps) dbEntry.stores.get(k)!.rows = new Map(snap);
                    const err = new DOMException('Quota exceeded', 'QuotaExceededError');
                    tx.error = err;
                    queueMicrotask(() => tx.onabort?.(new Event('abort')));
                    throw err;
                  }
                };
                const wrap = <T>(fn: () => T) => { pending++; return mkReq(fn, done); };
                return {
                  get: (k: unknown) => wrap(() => structuredClone(st.rows.get(String(k)))),
                  getAll: () => wrap(() => [...st.rows.values()].map((v) => structuredClone(v))),
                  put: (v: Record<string, unknown>) => wrap(() => { guardQuota(); st.rows.set(String(v[st.keyPath]), structuredClone(v)); return v[st.keyPath]; }),
                  delete: (k: unknown) => wrap(() => { if (aborted) throw tx.error!; st.rows.delete(String(k)); }),
                  clear: () => wrap(() => { if (aborted) throw tx.error!; st.rows.clear(); }),
                  index: (iname: string) => {
                    const kp = st.idx.get(iname)!;
                    return { getAll: (val: unknown) => wrap(() => [...st.rows.values()].filter((r) => (r as Record<string, unknown>)[kp] === val).map((v) => structuredClone(v))) };
                  },
                };
              },
            };
            queueMicrotask(() => { if (pending === 0 && !aborted) tx.oncomplete?.(new Event('complete')); });
            return tx as unknown as IDBTransaction;
          },
          close() { dbEntry.conns.delete(db as unknown as IDBDatabase); },
        } as unknown as IDBDatabase;
        dbEntry.conns.add(db);
        req.result = db;
        if (created) req.onupgradeneeded?.(new Event('upgradeneeded'));
        req.onsuccess?.(new Event('success'));
      };
      if (opts.openDelayMs) setTimeout(finishOpen, opts.openDelayMs); else queueMicrotask(finishOpen);
      return req as unknown as IDBOpenDBRequest;
    },
  } as unknown as IDBFactory;

  return {
    factory,
    dbs,
    setQuotaFailures(n: number) { failLeft = n; },
    rawStore(dbName: string, store: string) { return dbs.get(dbName)?.stores.get(store)?.rows; },
  };
}

function makeFakeStorage(): Storage {
  const m = new Map<string, string>();
  return {
    get length() { return m.size; },
    clear: () => m.clear(),
    getItem: (k: string) => m.get(k) ?? null,
    key: (i: number) => [...m.keys()][i] ?? null,
    removeItem: (k: string) => { m.delete(k); },
    setItem: (k: string, v: string) => { m.set(k, String(v)); },
  };
}

function makeFakeCaches(): CacheStorage {
  const map = new Map<string, Map<string, Response>>();
  return {
    async keys() { return [...map.keys()]; },
    async delete(name: string) { return map.delete(name); },
    async has(name: string) { return map.has(name); },
    async match(req: RequestInfo | URL) {
      const k = req instanceof Request ? req.url : String(req);
      for (const c of map.values()) { const hit = c.get(k); if (hit) return hit.clone(); }
      return undefined;
    },
    async open(name: string) {
      let c = map.get(name);
      if (!c) map.set(name, c = new Map());
      const bucket = c;
      return {
        async match(req: RequestInfo | URL) { const k = req instanceof Request ? req.url : String(req); return bucket.get(k)?.clone(); },
        async put(req: RequestInfo | URL, res: Response) { const k = req instanceof Request ? req.url : String(req); bucket.set(k, res.clone()); },
        async delete(req: RequestInfo | URL) { const k = req instanceof Request ? req.url : String(req); return bucket.delete(k); },
        async keys() { return [...bucket.keys()].map((u) => new Request(u)); },
      } as unknown as Cache;
    },
  } as unknown as CacheStorage;
}

class FakeEventSource implements EventSourceLike {
  readonly url: string;
  closed = false;
  onopen: ((ev: Event) => void) | null = null;
  onerror: ((ev: Event) => void) | null = null;
  private readonly ls = new Map<string, ((ev: MessageEvent) => void)[]>();
  constructor(url: string) { this.url = url; }
  addEventListener(type: string, fn: (ev: MessageEvent) => void): void {
    const a = this.ls.get(type) ?? []; a.push(fn); this.ls.set(type, a);
  }
  close(): void { this.closed = true; }
  open(): void { if (!this.closed) this.onopen?.(new Event('open')); }
  fail(): void { if (!this.closed) this.onerror?.(new Event('error')); }
  emit(type: string, data: unknown): void {
    if (this.closed) return;
    const raw = typeof data === 'string' ? data : JSON.stringify(data);
    for (const fn of this.ls.get(type) ?? []) fn({ data: raw } as MessageEvent);
  }
}

function makeMuxPortPair(): { client: { send(m: SseClientMsg): void; msgs: SseWorkerMsg[]; autoPong: boolean; closed: boolean }; worker: MuxPort } {
  const msgs: SseWorkerMsg[] = [];
  const state = { autoPong: true, closed: false };
  const worker: MuxPort = {
    onmessage: null,
    postMessage(m: SseWorkerMsg) {
      if (state.closed) throw new Error('Dead port');
      msgs.push(m);
      if (m.type === 'ping' && state.autoPong) worker.onmessage?.({ data: { type: 'pong', tabId: m.tabId } } as MessageEvent);
    },
    close() { state.closed = true; },
  };
  return {
    worker,
    client: {
      msgs,
      get autoPong() { return state.autoPong; },
      set autoPong(v: boolean) { state.autoPong = v; },
      get closed() { return state.closed; },
      set closed(v: boolean) { state.closed = v; },
      send(m: SseClientMsg) { worker.onmessage?.({ data: m } as MessageEvent); },
    },
  };
}

describe('M2a static purity & state.ts 1:1 structural contract', () => {
  it('enforces zero 3P deps, zero domain schemas, zero ui/components imports, zero window.postMessage, zero any', () => {
    const files = [
      'idb.ts',
      'sw.ts',
      'host/sse_worker.ts',
      'host/store.ts',
      'transports/frame.ts',
      'transports/memory.ts',
    ];
    let syncLines = 0;
    let swLines = 0;
    for (const rel of files) {
      const src = readFileSync(resolve(CORE_DIR, rel), 'utf8');
      const lines = src.split('\n').length - (src.endsWith('\n') ? 1 : 0);
      if (rel === 'sw.ts') swLines = lines;
      else syncLines += lines;
      assert.equal(/:\s*any\b|\bas\s+any\b|@ts-(?:ignore|expect-error|nocheck)\b/.test(src), false, `${rel} must not use any or @ts-*`);
      if (rel === 'sw.ts') {
        assert.equal(/\/\/[^\n]*\u00a7/.test(src), false, 'sw.ts must not contain section-sign in // line comments');
      }
      assert.equal(/components\//.test(src), false, `${rel} must not import ui/components`);
      assert.equal(/window\.postMessage|globalThis\.postMessage|postMessage\([^)]*['"]\*['"]/.test(src), false, `${rel} must not use window.postMessage`);
      for (const m of src.matchAll(/from\s+['"]([^'"]+)['"]/g)) {
        assert.ok(m[1]!.startsWith('./') || m[1]!.startsWith('../'), `${rel} has non-relative import ${m[1]}`);
      }
    }
    // Keep the 5 core sync/transport modules tightly bounded; sw.ts stays a single
    // zero-import root-served module covering cache, push, delta pre-warm, and sync.
    assert.ok(syncLines <= 1_500, `expected <= 1500 non-SW sync LOC, got ${syncLines}`);
    assert.ok(swLines <= 940, `expected <= 940 sw.ts LOC, got ${swLines}`);
    assert.equal(/\bimport\s/.test(readFileSync(resolve(CORE_DIR, 'dist/sw.js'), 'utf8')), false, 'dist/sw.js must have zero runtime imports');
    // Gallery isolation: dist/memory.js must be zero-runtime-import (never pull store.js/sse_worker.js).
    const memDist = readFileSync(resolve(CORE_DIR, 'transports/dist/memory.js'), 'utf8');
    assert.equal(/\bimport\s/.test(memDist), false, 'dist/memory.js must have zero runtime imports');

    // Compile-time structural compatibility with clients/web/core/state.ts StateStorage, LockProvider, SyncTransport.
    type StateStorageCompat = {
      readonly degraded?: boolean;
      load(viewId?: string): Promise<PersistedCacheDump>;
      saveCheckpoint(data: CheckpointInput): Promise<void>;
      saveOutbox(entries: readonly OutboxEntry[]): Promise<void>;
      saveLocal(key: string, value: string | number | boolean | null | undefined): Promise<void>;
      clearRemoteCache(): Promise<void>;
      purge(): Promise<void>;
      close(): void;
    };
    type LockProviderCompat = { withLock<T>(name: string, timeoutMs: number, fn: () => Promise<T>): Promise<T> };
    type StateSyncCursor = { readonly storeId: string; readonly storeEpoch: string | null; readonly storeUid?: string | null; readonly sinceSeq: number; readonly schemaVersion?: number };
    type StateSyncTransport = { connect(c: StateSyncCursor, fn: (ev: InboundSyncEvent) => void, sig: AbortSignal): void };

    const st: StateStorageCompat = createIdbStorage({ principalHash: 'p1', storeId: 'default', indexedDB: null });
    const lk: LockProviderCompat = createLeaderLock({ locks: null });
    const mem: SyncTransport = createMemoryTransport();
    const tr: StateSyncTransport = mem;
    const storeTr: StateSyncTransport = createStoreTransport({ useSharedWorker: false, fetch: globalThis.fetch });
    const mc = createFrameChannel();
    const frameTr: StateSyncTransport = createFrameTransport(mc.port1);
    assert.ok(st && lk && tr && storeTr && frameTr);
    st.close();
    (storeTr as ReturnType<typeof createStoreTransport>).close();
    (frameTr as ReturnType<typeof createFrameTransport>).close();
    mc.port2.close();
  });
});

describe('clients/web/core/idb.ts', () => {
  it('partitions DB names collision-free by principalHash and storeId', () => {
    const a = formatIdbName('sha256:alice', 'default');
    const b = formatIdbName('sha256:bob', 'default');
    const c = formatIdbName('sha256', 'alice:default');
    assert.ok(a.startsWith(`${IDB_PREFIX}:`));
    assert.notEqual(a, b);
    assert.notEqual(a, c);
    assert.throws(() => formatIdbName('  ', 'default'));
    assert.throws(() => formatIdbName('p1', ''));
  });

  it('encodes/decodes <= 512 KiB CRC32 boot_snapshot, truncates oversized payloads, and rejects corruption', () => {
    const meta: PersistedMeta = { storeId: 'default', storeUid: '0123456789abcdef0123456789abcdef', schemaVersion: 3, lastSeq: 42, lastTxSeq: 42, updatedAt: 1_700_000_000_000 };
    const snap: BootSnapshot = {
      viewId: 'chat:root',
      meta,
      nodes: [makeNode('n1', 2, { text: 'hello' })],
      rows: [{ table: 'kv', pk: 'k1', fields: { k: 'k1', v: 7 }, version: 1 }],
      edges: [{ src: 'n1', dst: 'node:n2', kind: 'reply', created_at: 100 }],
    };
    const bytes = encodeBootSnapshot(snap);
    assert.ok(bytes.byteLength < 1_024);
    const dec = decodeBootSnapshot(bytes);
    assert.ok(dec);
    assert.equal(dec.viewId, 'chat:root');
    assert.equal(dec.truncated, false);
    assert.deepEqual(dec.meta, meta);
    assert.deepEqual(dec.nodes, snap.nodes);
    assert.deepEqual(dec.rows, snap.rows);
    assert.deepEqual(dec.edges, snap.edges);

    // Flip 1 payload bit -> CRC32 rejects; flip magic -> rejects; truncate -> rejects.
    const corrupt = bytes.slice();
    corrupt[corrupt.length - 2]! ^= 0x01;
    assert.equal(decodeBootSnapshot(corrupt), null);
    const badMagic = bytes.slice();
    badMagic[0] = 0xff;
    assert.equal(decodeBootSnapshot(badMagic), null);
    assert.equal(decodeBootSnapshot(bytes.subarray(0, 6)), null);
    assert.equal(decodeBootSnapshot(new Uint8Array(MAX_BOOT_SNAPSHOT_BYTES + 1)), null);

    // Oversized (> 512 KiB) snapshot truncates deterministically within <= 512 KiB with valid CRC32.
    const pad = 'x'.repeat(8_192);
    const bigNodes = Array.from({ length: 90 }, (_, i) => makeNode(`big-${i}`, 1, { pad }));
    const bigBytes = encodeBootSnapshot({ viewId: 'big', meta, nodes: bigNodes, rows: [], edges: [] });
    assert.ok(bigBytes.byteLength <= MAX_BOOT_SNAPSHOT_BYTES);
    const bigDec = decodeBootSnapshot(bigBytes);
    assert.ok(bigDec && bigDec.truncated === true);
    assert.ok(bigDec.nodes.length > 50 && bigDec.nodes.length < 90);
    assert.throws(() => encodeBootSnapshot({ ...snap, viewId: '  ' }));
  });

  it('preserves outbox across schema bump, corrupt rows, LRU & QuotaExceededError, wipes <= 100 ms, and degrades cleanly', async () => {
    // 1. Degraded memory fallback when IDB is unavailable.
    const degradedReasons: string[] = [];
    const memStore = createIdbStorage({ principalHash: 'p0', storeId: 'default', indexedDB: null, onDegraded: (r) => degradedReasons.push(r) });
    assert.equal(memStore.degraded, true);
    const m0: PersistedMeta = { storeId: 'default', storeUid: 'u0', schemaVersion: 1, lastSeq: 5, lastTxSeq: 5, updatedAt: 100 };
    await memStore.saveCheckpoint({ meta: m0, nodes: [makeNode('n1')], rows: [], edges: [] });
    await memStore.saveBootSnapshot({ viewId: 'main', meta: m0, nodes: [makeNode('n1')], rows: [], edges: [] });
    await memStore.saveOutbox([makeOutbox('op-m', 'n1')]);
    await memStore.saveLocal('draft', 'hi');
    const memLoaded = await memStore.load('main');
    assert.equal(memLoaded.fromBootSnapshot, true);
    assert.equal(memLoaded.nodes.length, 1);
    assert.equal(memLoaded.outbox.length, 1);
    assert.equal(memLoaded.localPersisted['draft'], 'hi');
    memStore.close();
    assert.equal(degradedReasons.length, 0);

    // 2. Partitioned collection index, LRU pinning of outbox keys, corrupt-row & corrupt-snapshot tolerance, schema bump, and quota recovery.
    const fake = makeFakeIdb({ failStores: new Set(['records', 'boot_snapshot']) });
    const ac = new AbortController();
    const s1 = createIdbStorage({ principalHash: 'alice', storeId: 'default', schemaVersion: 1, maxRecords: 3, indexedDB: fake.factory, signal: ac.signal });
    const ob = makeOutbox('op-1', 'n-old');
    await s1.saveOutbox([ob]);
    await s1.saveLocal('theme', 'dark');
    await s1.saveCheckpoint({
      meta: { storeId: 'default', storeUid: 'uid-1', schemaVersion: 1, lastSeq: 10, lastTxSeq: 10, updatedAt: 500 },
      nodes: [
        { ...makeNode('n-old', 1), updated_at: 10 }, // oldest, but pinned by outbox!
        { ...makeNode('n-evict', 1), updated_at: 20 }, // evicted under maxRecords=3
        { ...makeNode('n-keep', 1), updated_at: 30 },
      ],
      rows: [{ table: 'tasks', pk: 't1', fields: { id: 't1', title: 'ship' }, version: 1 }],
      edges: [],
    });
    const nodeCol = await s1.readCollection('nodes');
    assert.deepEqual(nodeCol.map((r) => r.key).sort(), ['node:n-keep', 'node:n-old']);
    const taskCol = await s1.readCollection('table:tasks');
    assert.equal(taskCol.length, 1);

    // Inject corrupt record, corrupt outbox entry, and corrupt boot_snapshot bytes -> load recovers gracefully!
    fake.rawStore(s1.dbName, 'records')!.set('node:bad', { key: 'node:bad', collection: 'nodes', kind: 'n', value: { broken: true }, touchedAt: 1, bytes: 5 });
    fake.rawStore(s1.dbName, 'outbox')!.set('99', { order: 99, entry: { broken: true } });
    fake.rawStore(s1.dbName, 'boot_snapshot')!.set('home', { viewId: 'home', b: new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]) });
    const recovered = await s1.load('home');
    assert.equal(recovered.fromBootSnapshot, undefined);
    assert.equal(recovered.nodes.length, 2);
    assert.equal(recovered.rows.length, 1);
    assert.deepEqual(recovered.outbox, [ob]);
    assert.equal(recovered.localPersisted['theme'], 'dark');

    // QuotaExceededError on saveCheckpoint evicts unpinned records + boot_snapshot and preserves outbox!
    fake.setQuotaFailures(1);
    await s1.saveCheckpoint({
      meta: { storeId: 'default', storeUid: 'uid-1', schemaVersion: 1, lastSeq: 11, lastTxSeq: 11, updatedAt: 600 },
      nodes: [{ ...makeNode('n-old', 1), updated_at: 10 }, { ...makeNode('n-keep', 2), updated_at: 30 }, { ...makeNode('n-new', 1), updated_at: 40 }],
      rows: [],
      edges: [],
    });
    assert.equal(s1.degraded, false);
    const afterQuota = await s1.load();
    assert.deepEqual(afterQuota.outbox, [ob]);
    assert.ok(afterQuota.nodes.some((n) => n.id === 'n-old'));
    assert.equal(afterQuota.meta?.lastSeq, 11);

    // Schema bump v1 -> v2 clears stale meta/records/boot_snapshot while preserving outbox + local!
    await s1.saveBootSnapshot({ viewId: 'home', meta: afterQuota.meta!, nodes: afterQuota.nodes, rows: [], edges: [] });
    s1.close();
    const s2 = createIdbStorage({ principalHash: 'alice', storeId: 'default', schemaVersion: 2, indexedDB: fake.factory });
    const bumped = await s2.load('home');
    assert.equal(bumped.meta, null);
    assert.equal(bumped.nodes.length, 0);
    assert.deepEqual(bumped.outbox, [ob]);
    assert.equal(bumped.localPersisted['theme'], 'dark');
    assert.equal(await s2.loadBootSnapshot('home'), null);

    // Cross-tab purgeAll() <= 100 ms closes DBs, deletes all imp-ui-v1:* DBs, fires purge callbacks, and preserves unrelated localStorage keys.
    const purgedTabs: string[] = [];
    const sOther = createIdbStorage({ principalHash: 'alice', storeId: 'other', schemaVersion: 2, indexedDB: fake.factory, onPurge: () => purgedTabs.push('other') });
    await sOther.saveLocal('k', 'v');
    const unsubPurge = onCrossTabPurge((db) => purgedTabs.push(db ?? '*'));
    const t0 = performance.now();
    await purgeAll({ indexedDB: fake.factory });
    const elapsed = performance.now() - t0;
    unsubPurge();
    assert.ok(elapsed <= 100, `purgeAll took ${elapsed.toFixed(1)} ms (> 100 ms)`);
    assert.equal(fake.dbs.size, 0);
    assert.ok(purgedTabs.includes('other') && purgedTabs.includes('*'));

    // AbortSignal teardown disables further writes.
    ac.abort();
    s2.close();
    sOther.close();
  });

  it('bounds leader lock at 5s default with Web Locks timeout/abort and Safari/crashed-tab lease fallback', async () => {
    assert.equal(DEFAULT_LEADER_TIMEOUT_MS, 5_000);

    // 1. Web Locks: mutual exclusion, timeout on wedged holder, caller abort, and handoff on release.
    const queue: (() => void)[] = [];
    let busy = false;
    const fakeLocks = {
      request(_name: string, opts: LockOptions, cb: (l: Lock | null) => Promise<unknown>) {
        if (opts.ifAvailable) {
          if (busy) return Promise.resolve(cb(null));
          busy = true;
          return Promise.resolve().then(() => cb({} as Lock)).finally(() => { busy = false; queue.shift()?.(); });
        }
        return new Promise((resolve, reject) => {
          const grant = () => {
            busy = true;
            Promise.resolve().then(() => cb({} as Lock)).then(resolve, reject).finally(() => { busy = false; queue.shift()?.(); });
          };
          if (!busy) { grant(); return; }
          const onAbort = () => {
            const idx = queue.indexOf(grant);
            if (idx >= 0) queue.splice(idx, 1);
            reject(new DOMException('Aborted', 'AbortError'));
          };
          opts.signal?.addEventListener('abort', onAbort, { once: true });
          queue.push(() => { opts.signal?.removeEventListener('abort', onAbort); grant(); });
        });
      },
    } as unknown as LockManager;

    const wl = createLeaderLock({ locks: fakeLocks });
    assert.equal(wl.usesWebLocks, true);
    let releaseFirst!: () => void;
    const hold = wl.withLock('outbox', 500, () => new Promise<string>((r) => { releaseFirst = () => r('first'); }));
    await tick();
    const timedOut = await wl.tryLock('outbox', 25, async () => 'never');
    assert.deepEqual(timedOut, { acquired: false });
    const ab = new AbortController();
    setTimeout(() => ab.abort(), 10);
    await assert.rejects(wl.withLock('outbox', 500, async () => 'aborted', ab.signal), (e: unknown) => e instanceof Error && e.name === 'AbortError');
    setTimeout(() => releaseFirst(), 15);
    const second = await wl.withLock('outbox', 500, async () => 'second');
    assert.equal(await hold, 'first');
    assert.equal(second, 'second');

    // 2. Safari / no-locks fallback + crashed-tab stale-lease recovery.
    const storage = makeFakeStorage();
    storage.setItem(`${IDB_PREFIX}:lock:drain`, JSON.stringify(['crashed-tab:1', Date.now() + 45]));
    const fbA = createLeaderLock({ locks: null, storage, leaseTtlMs: 90, channelName: 'test-lock-m2a' });
    const fbB = createLeaderLock({ locks: null, storage, leaseTtlMs: 90, channelName: 'test-lock-m2a' });
    assert.equal(fbA.usesWebLocks, false);
    const order: string[] = [];
    await Promise.all([
      fbA.withLock('drain', 400, async () => { order.push('A-in'); await sleep(25); order.push('A-out'); }),
      (async () => { await sleep(5); await fbB.withLock('drain', 400, async () => { order.push('B-in'); order.push('B-out'); }); })(),
    ]);
    assert.equal(order.length, 4);
    assert.equal(order[0]![0], order[1]![0]); // zero interleaving
    assert.equal(order[2]![0], order[3]![0]);
  });
});

describe('clients/web/core/host/sse_worker.ts', () => {
  it('multiplexes 2 tabs over 1 SSE stream, routes by tabId, survives abrupt close & dead port, and advances cursors monotonically', async () => {
    assert.equal(
      formatCursorVector([
        { storeId: 'work', storeUid: 'bbb', sinceSeq: 9, schemaVersion: 2 },
        { storeId: 'default', storeUid: 'aaa', sinceSeq: 4 },
      ]),
      'default.aaa.4,work.bbb.9@2',
    );
    assert.equal(
      buildEventsUrl('/api/events', [{ storeId: 'default', storeUid: null, sinceSeq: 0, schemaVersion: 1 }]),
      '/api/events?stores=default&since=0&schema_version=1',
    );
    assert.equal(
      buildEventsUrl('/api/events', [{ storeId: 'default', storeUid: 'uid1', sinceSeq: 7, schemaVersion: 2 }]),
      '/api/events?stores=default&cursors=default.uid1.7%402',
    );

    const streams: FakeEventSource[] = [];
    let denyAuth = false;
    const hub = createSseMuxHub({
      createEventSource: (u) => { const s = new FakeEventSource(u); streams.push(s); return s; },
      probeAuth: async () => denyAuth,
      silentWindowMs: 40,
      baseDelayMs: 25,
      maxDelayMs: 80,
      heartbeatMs: 30,
      random: () => 0.5,
    });

    const t1 = makeMuxPortPair();
    const t2 = makeMuxPortPair();
    hub.attachPort(t1.worker);
    hub.attachPort(t2.worker);
    t1.client.send({ type: 'subscribe', tabId: 'tab-1', cursors: [{ storeId: 'default', storeUid: 'uid-a', sinceSeq: 3, schemaVersion: 1 }] });
    t2.client.send({ type: 'subscribe', tabId: 'tab-2', cursors: [{ storeId: 'default', storeUid: 'uid-a', sinceSeq: 3, schemaVersion: 1 }] });
    assert.equal(hub.clientCount, 2);
    assert.equal(hub.upstreamCount, 1);
    assert.equal(streams.length, 1);

    const s0 = streams[0]!;
    s0.emit('hello', {
      store_id: 'default', store_uid: 'uid-a', schema_version: 1, head_seq: 3,
      events_floor_seq: 1, max_gap: 1000, boot_id: 'boot-1', ui_version: 'sha1111111111111',
      stores: [{ store_id: 'default', store_uid: 'uid-a', schema_version: 1, head_seq: 3, events_floor_seq: 1 }],
    });
    // Event seq 4 advances monotonically; duplicate/stale seq 3 is suppressed.
    s0.emit('store_event', { store_id: 'default', seq: 4, kind: 'node.deleted', actor: 'human:a', target: 'n1', payload: { id: 'n1', version: 2 }, created_at: 10, client_op_id: 'op-4' });
    s0.emit('store_event', { store_id: 'default', seq: 3, kind: 'node.deleted', actor: 'human:a', target: 'n0', payload: { id: 'n0' }, created_at: 9 });
    // tabId-routed ui_drive_req only lands on tab-2.
    s0.emit('ui_drive_req', { tab_id: 'tab-2', cmd: 'snapshot' });
    assert.equal(t1.client.msgs.filter((m) => m.type === 'ui_drive_req').length, 0);
    assert.equal(t2.client.msgs.filter((m) => m.type === 'ui_drive_req').length, 1);
    assert.equal(t1.client.msgs.filter((m) => m.type === 'event').length, 1);
    assert.equal(t2.client.msgs.filter((m) => m.type === 'event').length, 1);

    // Late joiners behind, ahead, wrong storeUid, and wrong schemaVersion get exact resync without opening a 2nd stream.
    for (const [cursor, expected] of [
      [{ storeId: 'default', storeUid: 'uid-a', sinceSeq: 1, schemaVersion: 1 }, 'gap_exceeded'],
      [{ storeId: 'default', storeUid: 'uid-a', sinceSeq: 99, schemaVersion: 1 }, 'cursor_ahead'],
      [{ storeId: 'default', storeUid: 'uid-other', sinceSeq: 4, schemaVersion: 1 }, 'store_changed'],
      [{ storeId: 'default', storeUid: 'uid-a', sinceSeq: 4, schemaVersion: 9 }, 'schema_changed'],
    ] as const) {
      const late = makeMuxPortPair();
      hub.attachPort(late.worker);
      late.client.send({ type: 'subscribe', tabId: `late-${expected}`, cursors: [cursor] });
      assert.equal(streams.length, 1);
      const r = late.client.msgs.find((m): m is Extract<SseWorkerMsg, { type: 'resync' }> => m.type === 'resync');
      assert.equal(r?.resync.reason, expected);
      late.client.send({ type: 'close', tabId: `late-${expected}` });
    }

    // Tab 1 stops responding to ping (crashed tab) -> auto-pruned while Tab 2 continues receiving events uninterrupted.
    t1.client.autoPong = false;
    await sleep(85);
    assert.equal(hub.clientCount, 1);
    assert.equal(t1.client.closed, true);
    s0.emit('store_event', { store_id: 'default', seq: 5, kind: 'node.deleted', actor: 'human:a', target: 'n2', payload: { id: 'n2' }, created_at: 11 });
    assert.equal(t2.client.msgs.filter((m) => m.type === 'event').length, 2);

    // Transient disconnect -> silent reconnecting first, then reconnects with monotonic cursor seq=5!
    s0.fail();
    await sleep(10);
    assert.ok(t2.client.msgs.some((m) => m.type === 'status' && m.state === 'reconnecting' && m.silent === true));
    await sleep(45);
    assert.equal(streams.length, 2);
    assert.ok(decodeURIComponent(streams[1]!.url).includes('cursors=default.uid-a.5@1'));

    // 401 disconnect -> auth_required pauses reconnect until resume_auth.
    denyAuth = true;
    streams[1]!.fail();
    await sleep(55);
    assert.equal(streams.length, 2);
    assert.ok(t2.client.msgs.some((m) => m.type === 'status' && m.state === 'auth_required'));
    denyAuth = false;
    t2.client.send({ type: 'resume_auth' });
    assert.equal(streams.length, 3);

    t2.client.send({ type: 'close', tabId: 'tab-2' });
    assert.equal(hub.clientCount, 0);
    assert.equal(hub.upstreamCount, 0);
    hub.dispose();
  });
});

describe('clients/web/core/host/store.ts', () => {
  it('matches live /api/{events,read,commit,ops} wire contract, SharedWorker + Safari fallback, silent reconnect, and 401 wipe', async () => {
    assert.equal(sqlLike('helloXworld', 'hello\\_%'), false);
    assert.equal(sqlLike('hello_world', 'hello\\_%'), true);
    assert.equal(sqlLike('abc', 'a_c'), true);
    assert.equal(isValidClientOpId('op_1:a.b-c'), true);
    assert.equal(isValidClientOpId('..'), false);
    assert.equal(isValidClientOpId('bad/id'), false);
    assert.equal(isValidClientOpId('x'.repeat(129)), false);

    const streams: FakeEventSource[] = [];
    let authDenied = false;
    let failNodeHydrate = false;
    const uiVersions: string[] = [];
    let authHooks = 0;

    const fakeFetch: typeof fetch = async (input, init) => {
      const u = new URL(String(input), 'http://127.0.0.1');
      if (u.pathname === '/api/auth/status') {
        // Real clients/web/src/auth.rs contract: public 200 OK JSON with { auth_required, authenticated }.
        return new Response(JSON.stringify({ auth_required: true, authenticated: !authDenied }), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        });
      }
      if (authDenied) return new Response(JSON.stringify({ error: 'unauthorized' }), { status: 401 });
      const syncHeaders = {
        'content-type': 'application/json',
        'x-imp-store-uid': 'uid-live',
        'x-imp-store-schema-version': '2',
        'x-imp-store-seq': '12',
        'x-imp-store-floor-seq': '3',
      };
      if (u.pathname === '/api/read') {
        const body = JSON.parse(String(init?.body)) as Record<string, unknown> | string;
        const serveOne = (q: Record<string, unknown> | string): { status?: number; result: unknown } => {
          if (q === 'SyncMeta') {
            return { result: { SyncMeta: { store_uid: 'uid-live', schema_version: 2, head_seq: 12, events_floor_seq: 3 } } };
          }
          if (typeof q === 'object' && 'Nodes' in q) {
            return { result: { Nodes: [makeNode('n1', 2, { title: 'snap' })] } };
          }
          if (typeof q === 'object' && 'TagCounts' in q) {
            return { result: { TagCounts: [{ tag: 'note', count: 1 }] } };
          }
          if (typeof q === 'object' && 'Node' in q) {
            if (failNodeHydrate) return { status: 503, result: { error: 'db busy' } };
            const id = (q['Node'] as { id: string }).id;
            return { result: { Node: makeNode(id, 3, { title: `hydrated:${id}` }) } };
          }
          if (typeof q === 'object' && 'TableGet' in q) {
            const pk = (q['TableGet'] as { pk: Record<string, unknown> }).pk;
            if ('Text' in pk) return { status: 400, result: { error: 'type mismatch: expected Int' } };
            const n = pk['Int'] as number;
            return { result: { TableRow: { columns: { id: { Int: n }, name: { Text: 'alpha' }, done: { Bool: true } }, version: 4 } } };
          }
          if (typeof q === 'object' && 'TableQuery' in q) {
            return {
              result: {
                TableRows: [
                  { columns: { id: { Text: 'r1' }, label: { Text: 'foo_1' } }, version: 1 },
                  { columns: { id: { Text: 'r2' }, label: { Text: 'bar_2' } }, version: 1 },
                ],
              },
            };
          }
          return { status: 400, result: { error: 'unknown read' } };
        };
        if (typeof body === 'object' && 'Snapshot' in body) {
          const reads = (body['Snapshot'] as { reads: Array<Record<string, unknown> | string> }).reads;
          const results: unknown[] = [];
          for (const q of reads) {
            const r = serveOne(q);
            if (r.status && r.status !== 200) return new Response(JSON.stringify(r.result), { status: r.status });
            results.push(r.result);
          }
          return new Response(JSON.stringify({
            Snapshot: { store_uid: 'uid-live', schema_version: 2, seq: 12, events_floor_seq: 3, results },
          }), { headers: syncHeaders });
        }
        const single = serveOne(body);
        return new Response(JSON.stringify(single.result), { status: single.status ?? 200, headers: syncHeaders });
      }
      if (u.pathname === '/api/commit') {
        const body = JSON.parse(String(init?.body)) as { client_op_id: string; preconditions: unknown[]; ops: unknown[] };
        if (body.client_op_id === 'op-cas') {
          return new Response(JSON.stringify({
            ok: false, code: 'E_CAS_CONFLICT', error: 'version mismatch', seq: 12, store_uid: 'uid-live',
            server_version: 5, server_record: makeNode('n1', 5, { title: 'server' }),
          }), { status: 409 });
        }
        if (body.client_op_id === 'op-idem') {
          return new Response(JSON.stringify({ ok: false, code: 'E_IDEMPOTENCY_MISMATCH', error: 'hash mismatch' }), { status: 409 });
        }
        if (body.client_op_id === 'op-perm') {
          return new Response(JSON.stringify({ error: 'permission denied: forbidden tag' }), { status: 403 });
        }
        if (body.client_op_id === 'op-veto') {
          return new Response(JSON.stringify({ error: 'hook veto: blocked' }), { status: 403 });
        }
        if (body.client_op_id === 'op-rate') {
          return new Response(JSON.stringify({ error: 'slow down' }), { status: 429, headers: { 'retry-after': '2' } });
        }
        if (body.client_op_id === 'op-pending') return new Response(JSON.stringify({ status: 'pending' }), { status: 202 });
        return new Response(JSON.stringify({
          head_seq: 13, client_op_id: body.client_op_id, deduped: body.client_op_id === 'op-dedup',
          outcome_truncated: body.client_op_id === 'op-dedup',
          nodes: [makeNode('n1', 6, { title: 'patched' })],
          table_rows: [{ table: 'items', row: { columns: { id: { Int: 7 }, name: { Text: 'ok' } }, version: 2 } }],
          edges: [], deleted_rows: [], events: [],
        }), { status: 200 });
      }
      if (u.pathname.startsWith('/api/ops/')) {
        const id = decodeURIComponent(u.pathname.slice('/api/ops/'.length));
        if (id === 'op-missing') return new Response(JSON.stringify({ ok: false, code: 'E_OP_NOT_FOUND' }), { status: 404 });
        const map: Record<string, Record<string, unknown>> = {
          'op-p': { ok: true, boot_id: 'b1', client_op_id: id, status: 'pending' },
          'op-c': { ok: true, boot_id: 'b1', client_op_id: id, status: 'committed', seq: 15, outcome: { sent: true } },
          'op-r': { ok: true, boot_id: 'b1', client_op_id: id, status: 'rejected', error: 'denied' },
          'op-u': { ok: true, boot_id: 'b2', client_op_id: id, status: 'unknown', error: 'process restarted' },
        };
        return new Response(JSON.stringify(map[id]), { status: 200 });
      }
      return new Response('not found', { status: 404 });
    };

    const tr = createStoreTransport({
      useSharedWorker: false,
      fetch: fakeFetch,
      createEventSource: (u) => { const s = new FakeEventSource(u); streams.push(s); return s; },
      silentWindowMs: 50,
      baseDelayMs: 25,
      onAuthRequired: () => { authHooks++; },
      onUiVersion: (v) => uiVersions.push(v),
    });
    assert.equal(tr.mode, 'direct');

    const ac = new AbortController();
    const evs: InboundSyncEvent[] = [];
    tr.connect({ storeId: 'default', storeUid: 'uid-live', sinceSeq: 10, schemaVersion: 2 }, (e) => evs.push(e), ac.signal);
    assert.equal(streams.length, 1);
    streams[0]!.emit('hello', { store_id: 'default', store_uid: 'uid-live', schema_version: 2, head_seq: 10, events_floor_seq: 3, boot_id: 'b1', ui_version: 'v-init' });
    // node.put without inline body -> hydrates from /api/read; table.patch with stringified int PK + field names -> hydrates row!
    streams[0]!.emit('store_event', { store_id: 'default', seq: 11, kind: 'node.put', actor: 'human:a', target: 'n9', payload: { id: 'n9', tags: ['note'], owner: 'human:a', version: 3 }, created_at: 20, client_op_id: 'op-n9' });
    streams[0]!.emit('store_event', { store_id: 'default', seq: 12, kind: 'table.patch', actor: 'human:a', target: 'items:42', payload: { table: 'items', pk: '42', version: 4, fields: ['done'] }, created_at: 21 });
    await sleep(20);

    assert.deepEqual(uiVersions, ['v-init']);
    const deltas = evs.filter((e): e is Extract<InboundSyncEvent, { kind: 'delta' }> => e.kind === 'delta');
    assert.equal(deltas.length, 2);
    assert.deepEqual(deltas[0]!.echoedOpIds, ['op-n9']);
    assert.equal(deltas[0]!.ops[0]?.kind, 'put_node');
    assert.deepEqual(deltas[1]!.ops[0], { kind: 'table_patch', table: 'items', pk: 42, fields: { done: true }, version: 4 });

    // Fail-closed hydration: if /api/read fails with 503 during node.put, emits resync instead of silently advancing lastSeq!
    failNodeHydrate = true;
    streams[0]!.emit('store_event', { store_id: 'default', seq: 13, kind: 'node.put', actor: 'human:a', target: 'n-fail', payload: { id: 'n-fail', version: 1 }, created_at: 22 });
    await sleep(20);
    failNodeHydrate = false;
    assert.equal(evs.filter((e) => e.kind === 'delta').length, 2);
    assert.ok(evs.some((e) => e.kind === 'resync' && e.reason === 'gap_exceeded'));

    // Consistent snapshot & sync_meta & LIKE table read.
    const snap = await tr.read('default', { kind: 'snapshot', reads: [{ kind: 'nodes' }, { kind: 'tag_counts' }] }, ac.signal);
    assert.equal(snap.kind, 'snapshot');
    assert.equal(snap.asOfSeq, 12);
    assert.equal(snap.storeUid, 'uid-live');
    assert.equal(snap.eventsFloorSeq, 3);
    assert.equal(snap.results.length, 2);
    const meta = await tr.read('default', { kind: 'sync_meta' }, ac.signal);
    assert.deepEqual(meta, { kind: 'sync_meta', storeUid: 'uid-live', schemaVersion: 2, asOfSeq: 12, eventsFloorSeq: 3 });
    const rows = await tr.read('default', { kind: 'table', table: 'items', filters: [{ op: 'like', col: 'label', val: 'foo%' }] }, ac.signal);
    assert.equal(rows.kind, 'table');
    assert.equal(rows.items.length, 1);

    // Commit: PatchNode, deduped+outcome_truncated, 409 E_CAS_CONFLICT, 409 E_IDEMPOTENCY_MISMATCH, 403 perm/veto, 429 retry-after, 202 pending, invalid opId.
    const invalid = await tr.commit({ storeId: 'default', clientOpId: '../bad', preconditions: [], ops: [] }, ac.signal);
    assert.equal(invalid.ok, false);
    assert.equal(invalid.sent, false);
    const ok = await tr.commit({ storeId: 'default', clientOpId: 'op-dedup', preconditions: [{ NodeVersion: { id: 'n1', expected: 5 } }], ops: [{ PatchNode: { id: 'n1', patch: { title: 'patched' } } }] }, ac.signal);
    assert.equal(ok.ok, true);
    assert.equal(ok.headSeq, 13);
    assert.equal(ok.deduplicated, true);
    assert.equal(ok.outcomeTruncated, true);
    assert.equal(ok.newVersions?.['node:n1'], 6);
    assert.equal(ok.newVersions?.['row:items:7'], 2);

    const cas = await tr.commit({ storeId: 'default', clientOpId: 'op-cas', preconditions: [{ NodeVersion: { id: 'n1', expected: 2 } }], ops: [{ PatchNode: { id: 'n1', patch: { title: 'stale' } } }] }, ac.signal);
    assert.equal(cas.ok, false);
    assert.equal(cas.kind, 'precondition');
    assert.equal(cas.code, 'E_CAS_CONFLICT');
    assert.equal(cas.seq, 12);
    assert.equal(cas.serverVersion, 5);
    assert.equal(cas.serverNode?.version, 5);

    const idem = await tr.commit({ storeId: 'default', clientOpId: 'op-idem', preconditions: [], ops: [] }, ac.signal);
    assert.equal(idem.ok, false);
    assert.equal(!idem.ok && idem.kind, 'idempotency');
    assert.equal(idem.code, 'E_IDEMPOTENCY_MISMATCH');
    const perm = await tr.commit({ storeId: 'default', clientOpId: 'op-perm', preconditions: [], ops: [] }, ac.signal);
    assert.equal(!perm.ok && perm.kind, 'permission');
    const veto = await tr.commit({ storeId: 'default', clientOpId: 'op-veto', preconditions: [], ops: [] }, ac.signal);
    assert.equal(!veto.ok && veto.kind, 'vetoed');
    assert.equal(authHooks, 0); // RBAC/veto 403 must NOT trigger auth wipe!
    const rate = await tr.commit({ storeId: 'default', clientOpId: 'op-rate', preconditions: [], ops: [] }, ac.signal);
    assert.equal(!rate.ok && rate.retryAfterMs, 2_000);
    const pend = await tr.commit({ storeId: 'default', clientOpId: 'op-pending', preconditions: [], ops: [] }, ac.signal);
    assert.equal(!pend.ok && pend.pending, true);

    // 4-state probeOp + not_found.
    assert.equal((await tr.probeOp!('default', 'op-p', ac.signal)).status, 'pending');
    const pc = await tr.probeOp!('default', 'op-c', ac.signal);
    assert.equal(pc.status, 'committed');
    assert.equal(pc.committed, true);
    assert.equal(pc.headSeq, 15);
    assert.deepEqual(pc.outcome, { sent: true });
    assert.equal((await tr.probeOp!('default', 'op-r', ac.signal)).status, 'rejected');
    const pu = await tr.probeOp!('default', 'op-u', ac.signal);
    assert.equal(pu.status, 'unknown');
    assert.equal(pu.committed, false);
    assert.equal(pu.bootId, 'b2');
    assert.equal((await tr.probeOp!('default', 'op-missing', ac.signal)).notFound, true);

    // 401 -> auth_required + onAuthRequired hook fires once.
    authDenied = true;
    const unauth = await tr.commit({ storeId: 'default', clientOpId: 'op-401', preconditions: [], ops: [] }, ac.signal);
    assert.equal(!unauth.ok && unauth.kind, 'auth_required');
    assert.equal(authHooks, 1);
    assert.ok(evs.some((e) => e.kind === 'status' && e.state === 'auth_required'));

    ac.abort();
    tr.close();
  });
});

describe('clients/web/core/transports/memory.ts', () => {
  it('supports RFC-7396 PatchNode, op_dedupe, 2-phase boot_id unknown probeOp, all 4 resync reasons, and every fault hook', async () => {
    const mem = createMemoryTransport({ storeUid: 'mem-uid-1', schemaVersion: 1, bootId: 'boot-a' });
    const ac = new AbortController();
    const evs: InboundSyncEvent[] = [];
    mem.connect({ storeId: 'default', storeUid: 'mem-uid-1', sinceSeq: 0, schemaVersion: 1 }, (e) => evs.push(e), ac.signal);
    await tick();
    assert.ok(evs.some((e) => e.kind === 'hello' && e.storeUid === 'mem-uid-1'));

    // Create + RFC-7396 nested merge/delete + op_dedupe replay + E_IDEMPOTENCY_MISMATCH.
    const c1 = await mem.commit({
      storeId: 'default', clientOpId: 'op-1', preconditions: [{ NodeVersion: { id: 'doc', expected: 0 } }],
      ops: [{ PutNode: { id: 'doc', tags: ['doc'], body: { a: 1, nested: { keep: true, drop: 'x' } } } }],
    }, ac.signal);
    assert.equal(c1.ok && c1.headSeq, 1);
    const replay = await mem.commit({
      storeId: 'default', clientOpId: 'op-1', preconditions: [{ NodeVersion: { id: 'doc', expected: 0 } }],
      ops: [{ PutNode: { id: 'doc', tags: ['doc'], body: { a: 1, nested: { keep: true, drop: 'x' } } } }],
    }, ac.signal);
    assert.equal(replay.ok && replay.deduplicated, true);
    assert.equal(mem.inspect().headSeq, 1);
    const mismatch = await mem.commit({ storeId: 'default', clientOpId: 'op-1', preconditions: [], ops: [] }, ac.signal);
    assert.equal(!mismatch.ok && mismatch.code, 'E_IDEMPOTENCY_MISMATCH');

    const c2 = await mem.commit({
      storeId: 'default', clientOpId: 'op-2', preconditions: [{ NodeVersion: { id: 'doc', expected: 1 } }],
      ops: [{ PatchNode: { id: 'doc', patch: { nested: { drop: null, added: 9 } } } }],
    }, ac.signal);
    assert.equal(c2.ok && c2.headSeq, 2);
    const got = await mem.read('default', { kind: 'node', id: 'doc' }, ac.signal);
    assert.deepEqual(got.kind === 'node' && got.node?.body, { a: 1, nested: { keep: true, added: 9 } });

    // 2-phase reserveOp + server boot_id restart -> probeOp transitions pending -> unknown!
    assert.deepEqual(mem.reserveOp('one-way-1', 'h1'), { reserved: true });
    assert.equal((await mem.probeOp!('default', 'one-way-1', ac.signal)).status, 'pending');
    mem.restartServer('boot-b');
    const afterCrash = await mem.probeOp!('default', 'one-way-1', ac.signal);
    assert.equal(afterCrash.status, 'unknown');
    assert.equal(afterCrash.committed, false);
    assert.equal(afterCrash.bootId, 'boot-b');

    // Fault hooks: dropBeforeServer, dropAfterCommit (ambiguous timeout resolved by probeOp!), forceConflict, forceProbeUnknown, forceAuthRequired, duplicate/out-of-order, offline, latencyMs.
    mem.setFaults({ dropBeforeServer: 1 });
    const d1 = await mem.commit({ storeId: 'default', clientOpId: 'op-drop0', preconditions: [], ops: [{ PatchNode: { id: 'doc', patch: { a: 2 } } }] }, ac.signal);
    assert.equal(!d1.ok && d1.sent, false);
    assert.equal((await mem.probeOp!('default', 'op-drop0', ac.signal)).notFound, true);

    mem.setFaults({ dropAfterCommit: 1 });
    const d2 = await mem.commit({ storeId: 'default', clientOpId: 'op-drop1', preconditions: [], ops: [{ PatchNode: { id: 'doc', patch: { a: 3 } } }] }, ac.signal);
    assert.equal(!d2.ok && d2.sent, true);
    assert.equal((await mem.probeOp!('default', 'op-drop1', ac.signal)).committed, true);

    mem.setFaults({ forceConflict: 1, forceProbeUnknown: 1 });
    const fc = await mem.commit({ storeId: 'default', clientOpId: 'op-fc', preconditions: [{ NodeVersion: { id: 'doc', expected: 3 } }], ops: [] }, ac.signal);
    assert.equal(!fc.ok && fc.kind, 'precondition');
    mem.setFaults({ forceAuthRequired: 1 });
    const fa = await mem.commit({ storeId: 'default', clientOpId: 'op-fa', preconditions: [], ops: [] }, ac.signal);
    assert.equal(!fa.ok && fa.kind, 'auth_required');
    assert.equal((await mem.probeOp!('default', 'op-drop1', ac.signal)).status, 'unknown');

    mem.setFaults({ outOfOrderDelta: true, duplicateDelta: true, latencyMs: 5 });
    const before = evs.filter((e) => e.kind === 'delta').length;
    await mem.commit({ storeId: 'default', clientOpId: 'op-oo1', preconditions: [], ops: [{ PatchNode: { id: 'doc', patch: { a: 4 } } }] }, ac.signal);
    await mem.commit({ storeId: 'default', clientOpId: 'op-oo2', preconditions: [], ops: [{ PatchNode: { id: 'doc', patch: { a: 5 } } }] }, ac.signal);
    const tail = evs.filter((e): e is Extract<InboundSyncEvent, { kind: 'delta' }> => e.kind === 'delta').slice(before);
    assert.deepEqual(tail.map((d) => d.txSeq), [5, 5, 4]);
    mem.clearFaults();

    // Resync: gap_exceeded via compactEvents, bumpSchema, rotateStore.
    mem.compactEvents(4);
    const gapEvs: InboundSyncEvent[] = [];
    const ac2 = new AbortController();
    mem.connect({ storeId: 'default', storeUid: 'mem-uid-1', sinceSeq: 2, schemaVersion: 1 }, (e) => gapEvs.push(e), ac2.signal);
    await tick();
    assert.ok(gapEvs.some((e) => e.kind === 'resync' && e.reason === 'gap_exceeded'));
    mem.bumpSchema(2);
    mem.rotateStore('mem-uid-2');
    assert.ok(evs.some((e) => e.kind === 'resync' && e.reason === 'schema_changed'));
    assert.ok(evs.some((e) => e.kind === 'resync' && e.reason === 'store_changed'));
    ac.abort();
    ac2.abort();
  });
});

// Minimal { v: 1, type } test peer built directly on bindFramePort (production host is <imp-frame>).
function attachTestFramePeer(port: MessagePort, o: FramePortOptions & {
  readonly transport?: SyncTransport;
  readonly canRead?: (sid: string, q: TransportReadQuery) => boolean;
  readonly canWrite?: (req: TransportCommitRequest) => boolean;
  readonly canProbe?: (sid: string, opId: string) => boolean;
  readonly canSubscribe?: (cur: SyncCursor) => boolean;
  readonly filterEvent?: (ev: InboundSyncEvent, cur: SyncCursor) => InboundSyncEvent | null;
  readonly onDispatch?: (cmd: string, args: Record<string, unknown> | undefined, sig: AbortSignal) => Promise<unknown> | unknown;
  readonly onOpen?: (intent: Record<string, unknown>) => unknown;
  readonly onSelection?: (sel: readonly FrameSelectionRef[]) => void;
  readonly onResize?: (h: number) => void;
  readonly onEscapeFocus?: (d: string) => void;
  readonly onUnsub?: (subId: string) => void;
} = {}) {
  const inf = new Map<string, AbortController>(), subs = new Map<string, AbortController>();
  const okRead = (sid: string, q: unknown, top = true): q is TransportReadQuery => {
    if (!o.canRead || !q || typeof q !== 'object') return false;
    const r = q as Record<string, unknown>;
    if (typeof r.kind !== 'string' || !FRAME_READ_KINDS.has(r.kind) || (!top && r.kind === 'snapshot')) return false;
    if (r.kind === 'snapshot' && (!Array.isArray(r.reads) || !r.reads.every((x) => okRead(sid, x, false)))) return false;
    return o.canRead(sid, q as TransportReadQuery) === true;
  };
  const ep = bindFramePort(port, o, (m, bad) => {
    const t = m.type, id = m.reqId, tr = o.transport;
    const rErr = (reqId: string, code: string, message = code) => ep.send({ type: 'host.rpc_result', reqId, ok: false, error: { code, message } });
    const rOk = (reqId: string, data: unknown) => { if (ep.send({ type: 'host.rpc_result', reqId, ok: true, data })) rErr(reqId, 'E_OVERSIZE'); };
    if (t === 'frame.cancel' && typeof id === 'string') { inf.get(id)?.abort(); inf.delete(id); }
    else if (t === 'frame.resize' && typeof m.height === 'number') o.onResize?.(m.height);
    else if (t === 'frame.escape_focus' && typeof m.dir === 'string' && ESCAPE_FOCUS_DIRS.has(m.dir)) o.onEscapeFocus?.(m.dir);
    else if (t === 'frame.open' && typeof id === 'string') rOk(id, o.onOpen?.(m.intent as Record<string, unknown>) ?? null);
    else if (t === 'frame.selection' && typeof id === 'string') { o.onSelection?.(m.selection as readonly FrameSelectionRef[]); rOk(id, true); }
    else if (t === 'frame.dispatch' && typeof id === 'string' && typeof m.command === 'string') {
      const ac = new AbortController(); inf.set(id, ac);
      Promise.resolve().then(() => o.onDispatch?.(m.command as string, m.args as Record<string, unknown> | undefined, ac.signal))
        .then((v) => { if (inf.delete(id) && !ac.signal.aborted) rOk(id, v); }, (e: unknown) => { if (inf.delete(id) && !ac.signal.aborted) rErr(id, 'E_HANDLER_FAILED', e instanceof Error ? e.message : 'err'); });
    } else if (t === 'frame.state' && typeof id === 'string' && typeof m.method === 'string' && m.payload && typeof m.payload === 'object') {
      const p = m.payload as Record<string, unknown>, md = m.method;
      if (md === 'sub') {
        const subId = String(p.subId ?? id), cur = { storeId: String(p.storeId), sinceSeq: Number(p.sinceSeq), storeUid: p.storeUid as string | undefined };
        if (!tr || o.canSubscribe?.(cur) !== true) { rErr(id, 'E_CAP_DENIED', 'Permission denied'); return; }
        const sac = new AbortController(); subs.set(subId, sac);
        tr.connect(cur, (raw) => {
          if (!subs.has(subId)) return;
          const v = o.filterEvent ? o.filterEvent(raw, cur) : raw;
          if (!v) return;
          const err = ep.send({ type: 'host.sync', subId, event: v });
          if (err && err !== 'closed') {
            o.onViolation?.(`outbound_${err}`);
            if (v.kind === 'delta') ep.send({ type: 'host.sync', subId, event: { kind: 'resync', storeId: v.storeId, reason: 'gap_exceeded', headSeq: v.lastSeq } });
          }
        }, sac.signal);
        rOk(id, { subId });
      } else if (md === 'unsub') {
        const subId = String(p.subId); subs.get(subId)?.abort(); subs.delete(subId); o.onUnsub?.(subId); rOk(id, true);
      } else {
        const ac = new AbortController(); inf.set(id, ac);
        void (async () => {
          if (md === 'read') {
            if (!tr || !okRead(String(p.storeId), p.query)) { rErr(id, 'E_CAP_DENIED', 'Permission denied'); return; }
            const v = await tr.read(String(p.storeId), p.query, ac.signal); if (!ac.signal.aborted) rOk(id, v);
          } else if (md === 'commit') {
            const req = p as unknown as TransportCommitRequest;
            if (!tr || o.canWrite?.(req) !== true) { rErr(id, 'E_CAP_DENIED', 'Permission denied'); return; }
            const v = await tr.commit(req, ac.signal); if (!ac.signal.aborted) rOk(id, v);
          } else if (md === 'probeOp') {
            if (!tr?.probeOp || o.canProbe?.(String(p.storeId), String(p.clientOpId)) !== true) { rErr(id, 'E_CAP_DENIED', 'Permission denied'); return; }
            const v = await tr.probeOp(String(p.storeId), String(p.clientOpId), ac.signal); if (!ac.signal.aborted) rOk(id, v);
          } else rErr(id, 'E_INVALID_ARGS');
        })().catch((e: unknown) => { if (!ac.signal.aborted) rErr(id, 'E_HANDLER_FAILED', e instanceof Error ? e.message : 'err'); }).finally(() => inf.delete(id));
      }
    } else bad('unknown_type');
  }, () => { for (const c of inf.values()) c.abort(); for (const c of subs.values()) c.abort(); inf.clear(); subs.clear(); });
  return {
    get closed() { return ep.closed; },
    send: ep.send,
    close: ep.close,
  };
}

describe('clients/web/core/transports/frame.ts', () => {
  it('bridges unified { v: 1, type } RPC/streams over MessageChannel & impFrame bridge and rejects adversarial/flooded messages', async () => {
    assert.equal(FRAME_VERSION, 1);
    assert.equal(DEFAULT_FRAME_MAX_BYTES, 65_536);
    assert.equal(DEFAULT_FRAME_RATE, 60);
    assert.equal(DEFAULT_FRAME_BURST, 120);
    assert.throws(() => createFrameTransport(globalThis as unknown as MessagePort), TypeError);
    assert.equal(readFileSync(resolve(CORE_DIR, 'transports/frame.ts'), 'utf8').includes('imp-frame-v1'), false);

    const backing = createMemoryTransport({ storeUid: 'f-uid' });
    const ch = createFrameChannel();
    const ac = new AbortController();
    const resized: number[] = [];
    const escaped: string[] = [];
    const unsubs: string[] = [];
    const selections: Array<readonly FrameSelectionRef[]> = [];
    let cancelledOnHost = false;

    const host = attachTestFramePeer(ch.port1, {
      transport: backing,
      signal: ac.signal,
      canRead: (sid) => sid === 'default',
      canWrite: (req) => req.clientOpId !== 'op-denied',
      canProbe: (sid) => sid === 'default',
      canSubscribe: (cur) => cur.storeId === 'default',
      onDispatch: (command, args, sig) => {
        if (command === 'slow') return new Promise((_r, rej) => sig.addEventListener('abort', () => { cancelledOnHost = true; rej(new Error('aborted')); }));
        return { echoed: command, args };
      },
      onOpen: (intent) => ({ opened: intent.uri }),
      onSelection: (sel) => selections.push(sel),
      onResize: (h) => resized.push(h),
      onEscapeFocus: (d) => escaped.push(d),
      onUnsub: (id) => unsubs.push(id),
    });
    const leaf = createFrameTransport(ch.port2, { timeoutMs: 60, signal: ac.signal });

    const themes: Record<string, unknown>[] = [];
    const params: Record<string, unknown>[] = [];
    const avails: FrameAvailability[] = [];
    leaf.onTheme((t) => themes.push(t));
    leaf.onParams((p) => params.push(p));
    leaf.onAvailability((a) => avails.push(a));
    assert.equal(host.send({ type: 'host.theme', theme: { mode: 'dark' } }), null);
    assert.equal(host.send({ type: 'host.params', params: { q: 'hi' } }), null);
    const av: FrameAvailability = { status: 'degraded', reason: 'retry', reload_pending: false, host_message: 'Retrying' };
    assert.equal(host.send({ type: 'host.availability', availability: av }), null);
    assert.equal(host.send({ type: 'host.tool_call', callId: 'c1', name: 'noop', args: {} }), null);
    assert.equal(leaf.resize(12), true); // clamped to 48
    assert.equal(leaf.resize(200), false); // debounced < 100ms
    assert.equal(leaf.resize(Number.NaN), false);
    assert.equal(leaf.escapeFocus('next'), true);

    const live: InboundSyncEvent[] = [];
    const subAc = new AbortController();
    leaf.connect({ storeId: 'default', storeUid: 'f-uid', sinceSeq: 0 }, (e) => live.push(e), subAc.signal);
    const ok = await leaf.commit({ storeId: 'default', clientOpId: 'op-ok', preconditions: [], ops: [{ PutNode: { id: 'f1', body: { v: 1 } } }] }, ac.signal);
    assert.equal(ok.ok && ok.headSeq, 1);
    const denied = await leaf.commit({ storeId: 'default', clientOpId: 'op-denied', preconditions: [], ops: [] }, ac.signal);
    assert.equal(!denied.ok && denied.kind, 'permission');
    assert.equal(!denied.ok && denied.sent, false);
    const rd = await leaf.read('default', { kind: 'node', id: 'f1' }, ac.signal);
    assert.equal(rd.kind === 'node' && rd.node?.id, 'f1');
    assert.equal((await leaf.probeOp!('default', 'op-ok', ac.signal)).committed, true);
    assert.deepEqual(await leaf.dispatch('ping', { x: 1 }), { echoed: 'ping', args: { x: 1 } });
    assert.deepEqual(await leaf.open({ uri: 'aux://kn-1' }), { opened: 'aux://kn-1' });
    assert.equal(await leaf.setSelection([{ ref: 'node:f1', kind: 'node', label: 'F1' }]), true);

    // Timeout cancels in-flight host handler cleanly; sub abort sends frame.state unsub.
    await assert.rejects(leaf.dispatch('slow'), /timeout/);
    subAc.abort();
    await sleep(15);
    assert.equal(cancelledOnHost, true);
    assert.equal(unsubs.length, 1);
    assert.deepEqual(themes, [{ mode: 'dark' }]);
    assert.deepEqual(params, [{ q: 'hi' }]);
    assert.deepEqual(avails, [av]);
    assert.deepEqual(selections, [[{ ref: 'node:f1', kind: 'node', label: 'F1' }]]);
    assert.deepEqual(resized, [48]);
    assert.deepEqual(escaped, ['next']);
    assert.ok(live.some((e) => e.kind === 'delta' && e.txSeq === 1));

    // AbortSignal tears down both ports cleanly.
    ac.abort();
    assert.equal(host.closed, true);
    assert.equal(leaf.closed, true);

    // window.impFrame-shaped FrameBridgeLike wrapper emits { v: 1, type } with non-colliding t* reqIds and unsubs on close.
    const listeners = new Set<(m: unknown) => void>();
    const sent: Record<string, unknown>[] = [];
    const bridgeTr = createFrameTransport({
      send: (m) => { sent.push(m); return true; },
      onMessage: (fn) => { listeners.add(fn); return () => { listeners.delete(fn); }; },
    });
    const bAc = new AbortController();
    bridgeTr.connect({ storeId: 'default', sinceSeq: 0 }, () => {}, bAc.signal);
    const readP = bridgeTr.read('default', { kind: 'sync_meta' }, bAc.signal);
    assert.equal(sent[0]?.v, 1);
    assert.equal(sent[0]?.type, 'frame.state');
    assert.equal(sent[0]?.method, 'sub');
    assert.match(String(sent[1]?.reqId), /^t\d+$/);
    // Unrelated window.impFrame r* reply is ignored without error.
    for (const fn of listeners) fn({ v: 1, type: 'host.rpc_result', reqId: 'r1', ok: true, data: 'other' });
    for (const fn of listeners) fn({ v: 1, type: 'host.rpc_result', reqId: sent[1]?.reqId, ok: true, data: { kind: 'sync_meta', storeUid: 'u', schemaVersion: 1, asOfSeq: 0, eventsFloorSeq: 0 } });
    assert.equal((await readP).storeUid, 'u');
    bridgeTr.close();
    assert.equal(sent[2]?.method, 'unsub');
    assert.equal(listeners.size, 0);

    // Adversarial frames: legacy/spoofed envelope, frame.confirm, jsonrpc mismatch, oversize, depth, NaN, __proto__, SAB, and burst flood.
    let deep: Record<string, unknown> = { x: 1 };
    for (let i = 0; i < 26; i++) deep = { n: deep };
    const sab = new SharedArrayBuffer(16);
    assert.equal(verifyFrameMessage({ v: 1, type: 'frame.error', detail: 's', buf: sab }), 'shared_buffer');
    assert.equal(verifyFrameMessage({ v: 1, type: 'frame.error', detail: 's', view: new Uint8Array(sab) }), 'shared_buffer');
    assert.equal(verifyFrameMessage({ v: 1, type: 'frame.error', detail: 'v', view: new Uint8Array(new ArrayBuffer(1024), 0, 1) }, 512), 'max_bytes');
    for (const [payload, expected, opts] of [
      [{ p: 'legacy', t: 'req', id: 1, op: 'read', a: {} }, 'bad_envelope', {}],
      [{ v: FRAME_VERSION, type: 'frame.confirm', reqId: '1' }, 'forbidden_confirm', {}],
      [{ jsonrpc: '2.0', id: 1, method: 'ui/initialize' }, 'protocol_mismatch', {}],
      [{ v: FRAME_VERSION, type: 'unknown' }, 'unknown_type', {}],
      [{ v: FRAME_VERSION, type: 'frame.resize', height: Number.POSITIVE_INFINITY }, 'non_finite', {}],
      [{ v: FRAME_VERSION, type: 'frame.dispatch', reqId: '1', command: 'x', args: { payload: 'z'.repeat(2_048) } }, 'max_bytes', { maxBytes: 512 }],
      [{ v: FRAME_VERSION, type: 'frame.dispatch', reqId: '1', command: 'x', args: deep }, 'max_depth', {}],
      [{ v: FRAME_VERSION, type: 'frame.dispatch', reqId: '1', command: 'x', args: JSON.parse('{"__proto__":{"polluted":1}}') }, 'forbidden_key', {}],
      [{ v: FRAME_VERSION, type: 'frame.error', detail: 'sab', buf: sab }, 'shared_buffer', {}],
    ] as const) {
      const c = createFrameChannel();
      const violations: string[] = [];
      const h = attachTestFramePeer(c.port1, { ...opts, onViolation: (r) => violations.push(r) });
      c.port2.postMessage(payload);
      await sleep(15);
      assert.deepEqual(violations, [expected]);
      assert.equal(h.closed, true);
      c.port2.close();
    }

    // Token-bucket flood rejection.
    const flood = createFrameChannel();
    const floodReasons: string[] = [];
    const fh = attachTestFramePeer(flood.port1, { burst: 4, ratePerSec: 1, onViolation: (r) => floodReasons.push(r) });
    for (let i = 0; i < 10; i++) flood.port2.postMessage({ v: FRAME_VERSION, type: 'frame.escape_focus', dir: 'prev' });
    await sleep(20);
    assert.deepEqual(floodReasons, ['rate_limit']);
    assert.equal(fh.closed, true);
    flood.port2.close();
  });
});

describe('clients/web/core/sw.ts', () => {
  it('enforces atomic ui_version precache, zero split-brain ESM, 0-RTT offline shell, /api denylist, and <= 100 ms PURGE_AUTH', async () => {
    const caches = makeFakeCaches();
    const hits = new Map<string, number>();
    const broadcasts: SwAckMsg[] = [];
    const liveClients = new Set<string>(['tab-1']);
    let offline = false;
    let releaseSlow!: () => void;

    const V1 = '1111111111111111';
    const V2 = '2222222222222222';
    const fakeFetch: typeof fetch = async (input) => {
      if (offline) throw new TypeError('Failed to fetch');
      const u = new URL(input instanceof Request ? input.url : String(input));
      hits.set(u.pathname, (hits.get(u.pathname) ?? 0) + 1);
      if (u.pathname.endsWith('/missing.js')) return new Response('missing', { status: 404 });
      if (u.pathname.endsWith('/private.js')) return new Response('secret', { status: 200, headers: { 'cache-control': 'private, no-store' } });
      if (u.pathname.endsWith('/slow.js')) {
        await new Promise<void>((r) => { releaseSlow = r; });
        return new Response('export const slow = 1;', { status: 200, headers: { 'cache-control': 'public, max-age=31536000, immutable' } });
      }
      if (u.pathname === '/') return new Response(`<!doctype html><title>${hits.get('/')}</title>`, { status: 200 });
      return new Response(`export const asset = "${u.pathname}";`, { status: 200, headers: { 'cache-control': 'public, max-age=31536000, immutable' } });
    };

    const sw = createSwController({
      origin: 'https://imp.example.test',
      caches,
      fetch: fakeFetch,
      listClientIds: async () => [...liveClients],
      broadcast: (m) => broadcasts.push(m),
    });

    // 1. Atomic precache of V1 + navigation pins tab-1 + cache-first hit makes 0 extra network requests.
    const p1 = await sw.precache(V1, [`/assets/${V1}/ui/boot.js`, `/assets/${V1}/ui/chunk.js`], '/');
    assert.deepEqual(p1, { type: 'PRECACHE_ACK', ok: true, uiVersion: V1, active: true });
    assert.equal(sw.activeVersion, V1);
    const navReq = (u: string): Request => Object.defineProperty(new Request(u), 'mode', { value: 'navigate' });
    const nav1 = await sw.handleFetch(navReq('https://imp.example.test/'), '', 'tab-1');
    assert.ok((await nav1?.text())?.includes('<!doctype html>'));
    const bootHits = hits.get(`/assets/${V1}/ui/boot.js`);
    const bootRes = await sw.handleFetch(new Request(`https://imp.example.test/assets/${V1}/ui/boot.js`), 'tab-1');
    assert.equal(await bootRes?.text(), `export const asset = "/assets/${V1}/ui/boot.js";`);
    assert.equal(hits.get(`/assets/${V1}/ui/boot.js`), bootHits);

    // 2. Failed manifest (404 or private/no-store or /api/*) rolls back with 0 partial caches and keeps V1 untouched.
    assert.equal((await sw.precache('vbad404', [`/assets/${V1}/ui/boot.js`, `/assets/${V1}/ui/missing.js`])).type === 'PRECACHE_ACK' && sw.activeVersion, V1);
    const priv = await sw.precache('vbadpriv', [`/assets/${V1}/ui/private.js`]);
    assert.equal(priv.type === 'PRECACHE_ACK' && priv.ok, false);
    const denied = await sw.precache('vbadapi', ['/api/read']);
    assert.equal(denied.type === 'PRECACHE_ACK' && denied.ok, false);
    assert.deepEqual(await caches.keys(), [versionCacheName(V1)]);

    // 3. Stage V2 while tab-1 is still open on V1 -> zero split-brain! Even after tab-2 navigates onto V2, tab-1 stays pinned to V1 until closed.
    const p2 = await sw.precache(V2, [`/assets/${V2}/ui/boot.js`, `/assets/${V2}/ui/chunk.js`], '/');
    assert.deepEqual(p2, { type: 'PRECACHE_ACK', ok: true, uiVersion: V2, active: false });
    assert.equal(sw.activeVersion, V1);
    assert.equal(sw.stagedVersion, V2);
    assert.ok(broadcasts.some((m) => m.type === 'UPDATE_READY' && m.uiVersion === V2));

    liveClients.add('tab-2');
    const nav2 = await sw.handleFetch(navReq('https://imp.example.test/workspace'), '', 'tab-2');
    assert.equal(sw.activeVersion, V2);
    assert.ok((await nav2?.text())?.includes('<!doctype html>'));
    // tab-1 still gets V1 chunk from cache (zero network, zero mixed V1/V2 chunks), even offline!
    offline = true;
    const tab1Chunk = await sw.handleFetch(new Request(`https://imp.example.test/assets/${V1}/ui/chunk.js`), 'tab-1');
    assert.equal(await tab1Chunk?.text(), `export const asset = "/assets/${V1}/ui/chunk.js";`);
    const offlineNav = await sw.handleFetch(navReq('https://imp.example.test/offline/deep/link'), '', 'tab-3');
    assert.ok((await offlineNav?.text())?.includes('<!doctype html>'));
    offline = false;

    // Once tab-1 closes, sweep() deletes V1 cache cleanly.
    liveClients.delete('tab-1');
    await sw.sweep();
    assert.deepEqual(await caches.keys(), [versionCacheName(V2)]);

    // 4. Strict /api/*, /auth/*, /.well-known/*, /sw.js, /manifest.json, ?token=, POST, Authorization, Range, and cross-origin denylist.
    for (const req of [
      new Request('https://imp.example.test/api/read'),
      new Request('https://imp.example.test/api/events'),
      new Request('https://imp.example.test/auth/login'),
      new Request('https://imp.example.test/.well-known/impromptu'),
      new Request('https://imp.example.test/sw.js'),
      new Request('https://imp.example.test/manifest.json'),
      new Request('https://imp.example.test/?token=exchange-me'),
      new Request(`https://imp.example.test/assets/${V2}/ui/boot.js`, { method: 'POST' }),
      new Request(`https://imp.example.test/assets/${V2}/ui/boot.js`, { headers: { authorization: 'Bearer tok' } }),
      new Request(`https://imp.example.test/assets/${V2}/ui/boot.js`, { headers: { range: 'bytes=0-10' } }),
      new Request(`https://evil.example.test/assets/${V2}/ui/boot.js`),
    ]) {
      assert.equal(sw.handleFetch(req), null, `must bypass ${req.method} ${req.url}`);
    }

    // 5. <= 100 ms PURGE_AUTH wipes all SW_CACHE_PREFIX caches AND fences in-flight immutable fetches from repopulating!
    const inflight = sw.handleFetch(new Request(`https://imp.example.test/assets/${V2}/ui/slow.js`), 'tab-2')!;
    await tick();
    const t0 = performance.now();
    const purged = await sw.purgeAuth();
    const purgeMs = performance.now() - t0;
    assert.equal(purged.ok, true);
    assert.ok(purgeMs <= 100, `purgeAuth took ${purgeMs.toFixed(1)} ms`);
    releaseSlow();
    await inflight;
    assert.deepEqual((await caches.keys()).filter((k) => k.startsWith(SW_CACHE_PREFIX)), []);
    assert.equal(sw.activeVersion, null);
    assert.ok(broadcasts.some((m) => m.type === 'AUTH_PURGED'));

    // Graceful no-op when navigator.serviceWorker is unsupported.
    const unsupported = await registerServiceWorker({ serviceWorker: null, caches });
    assert.equal(unsupported.supported, false);
    await purgeServiceWorkerCaches({ serviceWorker: null, caches });

    // /widget_frame/* bypass + cold SW restart picks newest precached version when 2 caches exist.
    assert.equal(sw.handleFetch(new Request('https://imp.example.test/widget_frame/abc')), null);
    liveClients.clear();
    liveClients.add('pin-1');
    await sw.precache(V1, [`/assets/${V1}/ui/boot.js`], '/');
    await sw.handleFetch(navReq('https://imp.example.test/'), '', 'pin-1');
    await sleep(5);
    await sw.precache(V2, [`/assets/${V2}/ui/boot.js`], '/');
    const restarted = createSwController({ origin: 'https://imp.example.test', caches, fetch: (async (r: RequestInfo | URL) => new Response(String(r))) as typeof fetch });
    const bootAfterRestart = await restarted.handleFetch(navReq('https://imp.example.test/'), '', 'new-tab');
    assert.equal(restarted.activeVersion, V2);
    assert.ok(bootAfterRestart);

    // 6. Offline M1 (specs/offline.md): 0-RTT cache-first navigation when active is ready,
    //    no fallback on 401/403 when uncached, AUTH_EXPIRED bypass, private /plugin-assets/* allowlist,
    //    hashed-asset reuse, bounded-6 precache, base_path/instanceId isolation, and Zone A / hotReload guards.
    const navCaches = makeFakeCaches();
    let netHtml = '<!doctype html><meta name="imp-ui-build-id" content="aaaa1111bbbb2222">';
    let navOffline = false;
    let navStatus = 200;
    let inFlight = 0;
    let maxInFlight = 0;
    const navHits = new Map<string, number>();
    const navFetch = (async (r: RequestInfo | URL) => {
      const u = new URL(typeof r === 'string' ? r : r instanceof URL ? r.href : r.url);
      navHits.set(u.pathname, (navHits.get(u.pathname) ?? 0) + 1);
      if (navOffline) throw new TypeError('offline');
      inFlight++;
      if (inFlight > maxInFlight) maxInFlight = inFlight;
      try {
        await sleep(1);
        if (u.pathname.endsWith('/shell.html') || u.pathname === '/a/' || u.pathname === '/a/settings') {
          return new Response(navStatus === 200 ? netHtml : 'login', { status: navStatus, headers: { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'public, max-age=0, must-revalidate' } });
        }
        if (u.pathname.startsWith('/a/plugin-assets/')) {
          return new Response('export const p = 1;', { status: 200, headers: { 'cache-control': 'private, max-age=31536000, immutable' } });
        }
        if (u.pathname.endsWith('/manifest.webmanifest')) {
          return new Response('{}', { status: 200, headers: { 'cache-control': 'no-store' } });
        }
        if (u.pathname.endsWith('/priv-ui.js')) {
          return new Response('no', { status: 200, headers: { 'cache-control': 'private, max-age=60' } });
        }
        return new Response('ok', { status: 200, headers: { 'cache-control': 'public, max-age=31536000, immutable' } });
      } finally {
        inFlight--;
      }
    }) as typeof fetch;
    const swA = createSwController({ origin: 'https://imp.example.test', caches: navCaches, instanceId: 'inst_a', basePath: '/a', fetch: navFetch });
    const swB = createSwController({ origin: 'https://imp.example.test', caches: navCaches, instanceId: 'inst_b', basePath: '/b', fetch: navFetch });
    // Before precache, 401/403 pass straight through; sibling subpath is ignored.
    navStatus = 401;
    assert.equal((await swA.handleFetch(navReq('https://imp.example.test/a/settings'), '', 't0'))?.status, 401);
    navStatus = 403;
    assert.equal((await swA.handleFetch(navReq('https://imp.example.test/a/settings'), '', 't0'))?.status, 403);
    assert.equal(swA.handleFetch(navReq('https://imp.example.test/b/')), null);
    assert.equal(swA.handleFetch(new Request('https://imp.example.test/a/api/read')), null);
    navStatus = 200;
    // private is rejected on /assets/*, permitted on /plugin-assets/<plugin>/<sha16>/*; no-store manifest is skipped cleanly.
    const badPriv = await swA.precache('vpriv', [`/a/assets/${V1}/ui/priv-ui.js`], '/a/shell.html');
    assert.equal(badPriv.type === 'PRECACHE_ACK' && badPriv.ok, false);
    const sharedPlugin = `/a/plugin-assets/workbench/${V1}/ui/dist/boot.js`;
    const manyAssets = [sharedPlugin, '/a/manifest.webmanifest', ...Array.from({ length: 10 }, (_, i) => `/a/assets/${V1}/ui/m${i}.js`)];
    const pA1 = await swA.precache(V1, manyAssets, '/a/shell.html');
    assert.equal(pA1.type === 'PRECACHE_ACK' && pA1.ok, true);
    assert.ok(maxInFlight <= 6, `expected concurrency <= 6, got ${maxInFlight}`);
    const pB1 = await swB.precache(V1, [`/b/assets/${V1}/ui/boot.js`], '/b/shell.html');
    assert.equal(pB1.type === 'PRECACHE_ACK' && pB1.ok, true);
    // 0-RTT cache-first navigation serves pinned shell immediately even while online or offline.
    netHtml = '<!doctype html><meta name="imp-ui-build-id" content="cccc3333dddd4444">';
    const shellHitsBefore = navHits.get('/a/settings') ?? 0;
    const fastNav = await swA.handleFetch(navReq('https://imp.example.test/a/settings'), '', 'tab-fresh');
    assert.equal(await fastNav?.text(), '<!doctype html><meta name="imp-ui-build-id" content="aaaa1111bbbb2222">');
    assert.equal(navHits.get('/a/settings') ?? 0, shellHitsBefore);
    // Staging V2 reuses unchanged hashed plugin asset without re-fetching it, and preserves active/staged across restart.
    const pluginHitsBefore = navHits.get(sharedPlugin);
    const pA2 = await swA.precache(V2, [sharedPlugin, `/a/assets/${V2}/ui/new.js`], '/a/shell.html');
    assert.equal(pA2.type === 'PRECACHE_ACK' && pA2.ok && !pA2.active, true);
    assert.equal(navHits.get(sharedPlugin), pluginHitsBefore);
    const swARestart = createSwController({ origin: 'https://imp.example.test', caches: navCaches, instanceId: 'inst_a', basePath: '/a', fetch: navFetch });
    await swARestart.sweep();
    assert.equal(swARestart.activeVersion, V1);
    assert.equal(swARestart.stagedVersion, V2);
    navOffline = true;
    const promotedNav = await swARestart.handleFetch(navReq('https://imp.example.test/a/settings'), '', 'tab-offline');
    assert.equal(await promotedNav?.text(), '<!doctype html><meta name="imp-ui-build-id" content="cccc3333dddd4444">');
    // AUTH_EXPIRED deletes only inst_a caches (leaving inst_b intact) and bypasses SW until next PRECACHE_VERSION.
    const exp = await swARestart.authExpired();
    assert.equal(exp.ok, true);
    assert.equal(swARestart.handleFetch(navReq('https://imp.example.test/a/')), null);
    assert.deepEqual(await navCaches.keys(), [versionCacheName(V1, 'inst_b')]);
    // Registration guards skip native Zone A origins and hotReload mode.
    const fakeSwc = { register: async () => { throw new Error('must not register'); } } as unknown as ServiceWorkerContainer;
    assert.equal((await registerServiceWorker({ serviceWorker: fakeSwc, caches: navCaches, origin: 'capacitor://localhost' })).supported, false);
    assert.equal((await registerServiceWorker({ serviceWorker: fakeSwc, caches: navCaches, origin: 'https://appassets.androidplatform.net' })).supported, false);
    assert.equal((await registerServiceWorker({ serviceWorker: fakeSwc, caches: navCaches, origin: 'https://imp.example.test', hotReload: true })).supported, false);
    await swB.clearCaches();
    assert.deepEqual(await navCaches.keys(), []);
  });

  it('S3b: handles navigationPreload hit/miss/purge races, allowHotReload v1->v2->v3 rollover, and evicted-pin VERSION_MISS', async () => {
    const origin = 'https://imp.example.test';
    const navReq = (path: string, headers?: HeadersInit): Request =>
      Object.defineProperty(new Request(`${origin}${path}`, headers ? { headers } : undefined), 'mode', { value: 'navigate' });
    const makeStreamResponse = (
      text: string,
      opts: { status?: number; contentType?: string } = {},
    ): {
      readonly response: Response;
      readonly drained: boolean;
      readonly canceled: boolean;
    } => {
      const bytes = new TextEncoder().encode(text);
      let stage: 0 | 1 | 2 = 0;
      let drained = false;
      let canceled = false;
      const response = new Response(new ReadableStream<Uint8Array>({
        pull(c) {
          if (stage === 0) {
            stage = 1;
            c.enqueue(bytes);
          } else if (stage === 1) {
            stage = 2;
            drained = true;
            c.close();
          }
        },
        cancel() {
          canceled = true;
        },
      }), {
        status: opts.status ?? 200,
        headers: {
          'content-type': opts.contentType ?? 'text/html; charset=utf-8',
          'cache-control': 'public, max-age=0, must-revalidate',
        },
      });
      return {
        response,
        get drained() { return drained; },
        get canceled() { return canceled; },
      };
    };

    const unhandled: unknown[] = [];
    const onUnhandled = (reason: unknown): void => { unhandled.push(reason); };
    process.on('unhandledRejection', onUnhandled);
    try {
      // 1. navigationPreload: miss consumes preload in 1 hop (no duplicate fetch), undefined/reject/absent fall back
      //    to fetch(req), 401/403 pass through, warm cache hit returns 0-RTT and drains unused HTML preload to EOF
      //    (cancelling SSE immediately), and PURGE_AUTH / AUTH_EXPIRED / CLEAR_CACHES mid-navigation discard and
      //    drain pre-epoch preload responses without returning or caching them.
      const caches = makeFakeCaches();
      let netCalls = 0;
      const netFetch: typeof fetch = async (input) => {
        netCalls++;
        const u = new URL(input instanceof Request ? input.url : String(input));
        if (u.pathname === '/imp/shell.html') {
          return new Response('<html>cached-shell-v1</html>', {
            status: 200,
            headers: { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'public, max-age=0, must-revalidate' },
          });
        }
        if (u.pathname.startsWith('/imp/assets/')) {
          return new Response(`export const p = ${JSON.stringify(u.pathname)};`, {
            status: 200,
            headers: { 'cache-control': 'public, max-age=31536000, immutable' },
          });
        }
        return new Response(`<html>net:${netCalls}</html>`, { status: 200, headers: { 'content-type': 'text/html; charset=utf-8' } });
      };
      const sw = createSwController({ origin, caches, instanceId: 'inst_pre', basePath: '/imp', fetch: netFetch });

      // Uncached miss consumes valid preloadResponse with 0 fallback fetch(req) calls.
      const missHit = await sw.handleFetch(
        navReq('/imp/chat'),
        '',
        'c-miss',
        Promise.resolve(new Response('<html>preloaded-1hop</html>', { status: 200, headers: { 'content-type': 'text/html' } })),
      );
      assert.equal(await missHit?.text(), '<html>preloaded-1hop</html>');
      assert.equal(netCalls, 0);
      assert.deepEqual(await caches.keys(), []);

      // Uncached 401 preload passes straight through without extra fetch.
      const auth401 = await sw.handleFetch(
        navReq('/imp/chat'),
        '',
        'c-401',
        Promise.resolve(new Response('login', { status: 401 })),
      );
      assert.equal(auth401?.status, 401);
      assert.equal(netCalls, 0);

      // Undefined, rejected, and omitted preloadResponse each fall back cleanly to fetch(req).
      const undefRes = await sw.handleFetch(navReq('/imp/chat'), '', 'c-u', Promise.resolve(undefined));
      assert.equal(await undefRes?.text(), '<html>net:1</html>');
      const rejRes = await sw.handleFetch(navReq('/imp/chat'), '', 'c-r', Promise.reject(new TypeError('preload aborted')));
      assert.equal(await rejRes?.text(), '<html>net:2</html>');
      const noPreRes = await sw.handleFetch(navReq('/imp/chat'), '', 'c-n');
      assert.equal(await noPreRes?.text(), '<html>net:3</html>');
      assert.equal(netCalls, 3);

      // Bypass rules stay strictly enforced with preloadResponse attached (including rejecting preload).
      for (const p of [
        '/imp/api/read',
        '/imp/auth/login',
        '/imp/widget_frame',
        '/imp/widget_frame/x',
        '/imp/.well-known/impromptu',
        '/imp/healthz',
        '/imp/readyz',
        '/imp/sw.js',
        '/imp/manifest.json',
        '/imp/?token=login-tok',
      ]) {
        assert.equal(sw.handleFetch(navReq(p), '', '', Promise.reject(new Error('bypassed'))), null, `must bypass ${p}`);
      }
      assert.equal(sw.handleFetch(navReq('/imp/', { authorization: 'Bearer s' }), '', '', Promise.resolve(undefined)), null);
      assert.equal(sw.handleFetch(navReq('/imp/', { range: 'bytes=0-4' }), '', '', Promise.resolve(undefined)), null);

      // Warm /shell.html hit returns 0-RTT before a slow preload resolves, drains unused HTML preload bodies
      // cleanly to EOF once they arrive (without cancelling prematurely), cancels unused SSE preloads immediately,
      // and swallows a rejected preload with 0 unhandled rejections.
      const H1 = '1111111111111111';
      const ack1 = await sw.precache('v1', [`/imp/assets/${H1}/ui/boot.js`], '/imp/shell.html', 'c1');
      assert.equal(ack1.type === 'PRECACHE_ACK' && ack1.ok && ack1.active, true);
      const callsAfterPrecache = netCalls;
      let resolveWarmPre!: (r: Response | undefined) => void;
      const warmPre = new Promise<Response | undefined>((r) => { resolveWarmPre = r; });
      const warmNav = await sw.handleFetch(navReq('/imp/tasks'), '', 'c-warm', warmPre);
      assert.equal(await warmNav?.text(), '<html>cached-shell-v1</html>');
      assert.equal(netCalls, callsAfterPrecache);
      const warmStream = makeStreamResponse('<html>unused-preload</html>');
      assert.equal(warmStream.drained, false, 'preload stream must not drain vacuously before reader pulls');
      resolveWarmPre(warmStream.response);
      await sleep(10);
      assert.equal(warmStream.drained, true, 'unused warm-hit HTML preloadResponse body must drain to EOF');
      assert.equal(warmStream.canceled, false, 'unused warm-hit HTML preloadResponse must not be cancelled early');
      assert.equal(warmStream.response.bodyUsed, true);
      assert.equal(netCalls, callsAfterPrecache);

      // Unused text/event-stream preload on warm hit cancels immediately without waiting for EOF or a 5 s timer.
      let resolveWarmSse!: (r: Response | undefined) => void;
      const warmSsePre = new Promise<Response | undefined>((r) => { resolveWarmSse = r; });
      const warmSseNav = await sw.handleFetch(navReq('/imp/tasks'), '', 'c-warm-sse', warmSsePre);
      assert.equal(await warmSseNav?.text(), '<html>cached-shell-v1</html>');
      const warmSseStream = makeStreamResponse('data: ping\n\n', { contentType: 'text/event-stream; charset=utf-8' });
      resolveWarmSse(warmSseStream.response);
      await sleep(10);
      assert.equal(warmSseStream.canceled, true, 'unused text/event-stream preloadResponse must be cancelled immediately');
      assert.equal(warmSseStream.drained, false);
      assert.equal(netCalls, callsAfterPrecache);

      const warmRejNav = await sw.handleFetch(navReq('/imp/tasks'), '', 'c-warm2', Promise.reject(new Error('preload reset')));
      assert.equal(await warmRejNav?.text(), '<html>cached-shell-v1</html>');
      assert.equal(netCalls, callsAfterPrecache);

      // Warm cache-read + PURGE_AUTH mid-navigation: increments epoch before cache match completes, never leaks stale
      // cached shell bytes, drains racing HTML preloadResponse to EOF, and falls back to fresh post-purge fetch(req).
      let releaseWarmMatch: (() => void) | null = null;
      const origHas = caches.has.bind(caches);
      caches.has = async (name: string): Promise<boolean> => {
        if (releaseWarmMatch !== null) await new Promise<void>((r) => { releaseWarmMatch = r; });
        return origHas(name);
      };
      releaseWarmMatch = () => {};
      let resolveWarmPurgePre!: (r: Response | undefined) => void;
      const warmPurgePre = new Promise<Response | undefined>((r) => { resolveWarmPurgePre = r; });
      const warmBefore = netCalls;
      const warmRaceP = sw.handleFetch(navReq('/imp/warm-purge'), '', 'c-wp', warmPurgePre)!;
      await tick();
      const wpT0 = performance.now();
      const wpAck = await sw.purgeAuth();
      assert.equal(wpAck.ok, true);
      assert.ok(performance.now() - wpT0 <= 100);
      const unblock = releaseWarmMatch;
      releaseWarmMatch = null;
      caches.has = origHas;
      unblock();
      const warmPurgeStream = makeStreamResponse('<html>stale-pre-logout</html>');
      assert.equal(warmPurgeStream.drained, false);
      resolveWarmPurgePre(warmPurgeStream.response);
      const warmRaceRes = await warmRaceP;
      await sleep(10);
      assert.equal(warmPurgeStream.drained, true, 'warm-purge racing HTML preloadResponse must drain to EOF');
      assert.equal(warmPurgeStream.canceled, false);
      assert.equal(warmPurgeStream.response.bodyUsed, true);
      assert.equal(await warmRaceRes.text(), `<html>net:${warmBefore + 1}</html>`);
      assert.deepEqual(await caches.keys(), []);

      // Miss preload + PURGE_AUTH, CLEAR_CACHES, and AUTH_EXPIRED while preloadResponse is in flight drop & drain
      // the pre-epoch HTML preload to EOF, never cache stale shell bytes, and finish <= 100 ms.
      for (const mode of ['purgeAuth', 'clearCaches', 'authExpired'] as const) {
        let resolveRace!: (r: Response | undefined) => void;
        const racePre = new Promise<Response | undefined>((r) => { resolveRace = r; });
        const beforeCalls = netCalls;
        const navP = sw.handleFetch(navReq('/imp/race'), '', `c-${mode}`, racePre)!;
        await tick();
        const t0 = performance.now();
        if (mode === 'purgeAuth') await sw.purgeAuth();
        else if (mode === 'clearCaches') await sw.clearCaches();
        else await sw.authExpired();
        const elapsed = performance.now() - t0;
        assert.ok(elapsed <= 100, `${mode} exceeded 100 ms (${elapsed.toFixed(1)} ms)`);
        const raceStream = makeStreamResponse('<html>stale-pre-logout</html>');
        assert.equal(raceStream.drained, false);
        resolveRace(raceStream.response);
        const raceRes = await navP;
        await sleep(10);
        assert.equal(raceStream.drained, true, `${mode} must drain racing pre-epoch HTML preloadResponse to EOF`);
        assert.equal(raceStream.canceled, false, `${mode} must not prematurely cancel HTML preloadResponse`);
        assert.equal(raceStream.response.bodyUsed, true);
        assert.equal(await raceRes.text(), `<html>net:${beforeCalls + 1}</html>`);
        assert.deepEqual(await caches.keys(), []);
        if (mode === 'authExpired') {
          assert.equal(sw.handleFetch(navReq('/imp/after-401')), null);
        }
      }

      // Non-shell response header guards reject Set-Cookie, Vary: *, private (non-plugin), and no-store (even on plugin).
      const guardFetch: typeof fetch = async (input) => {
        const p = new URL(input instanceof Request ? input.url : String(input)).pathname;
        if (p.endsWith('/shell.html')) return new Response('<html>ok</html>', { status: 200, headers: { 'cache-control': 'public, max-age=0, must-revalidate' } });
        if (p.endsWith('/cookie.js')) return new Response('x', { status: 200, headers: { 'set-cookie': 's=1', 'cache-control': 'public, max-age=60' } });
        if (p.endsWith('/vary.js')) return new Response('x', { status: 200, headers: { vary: 'Accept-Encoding, *', 'cache-control': 'public, max-age=60' } });
        if (p.endsWith('/nostore.js')) return new Response('x', { status: 200, headers: { 'cache-control': 'private, no-store' } });
        return new Response('x', { status: 200, headers: { 'cache-control': 'private, max-age=31536000, immutable' } });
      };
      const guardSw = createSwController({ origin, caches, instanceId: 'inst_guard', fetch: guardFetch });
      for (const bad of [
        `/assets/${H1}/ui/cookie.js`,
        `/assets/${H1}/ui/vary.js`,
        `/assets/${H1}/ui/priv.js`,
        `/plugin-assets/workbench/${H1}/ui/nostore.js`,
      ]) {
        const r = await guardSw.precache('vbad', [bad], '/shell.html');
        assert.equal(r.type === 'PRECACHE_ACK' && r.ok, false, `must reject ${bad}`);
      }
      assert.deepEqual(await caches.keys(), []);

      // 2. Rapid hot-reload v1 -> v2 -> v3 rollover (+ out-of-order stale precache), per-client pinning,
      //    shared hashed-asset reuse across staged versions, and evicted-pin targeted VERSION_MISS.
      const hrCaches = makeFakeCaches();
      const live = new Set<string>(['tab-1']);
      const broadcasts: SwAckMsg[] = [];
      const targeted: Array<{ clientId: string; msg: SwAckMsg }> = [];
      const hrHits = new Map<string, number>();
      const V1 = 'aaaa1111aaaa1111';
      const V2 = 'bbbb2222bbbb2222';
      const V3 = 'cccc3333cccc3333';
      const V4 = 'dddd4444dddd4444';
      const SHARED_V23 = `/plugin-assets/workbench/${V2}/ui/dist/shared.js`;
      let serverVer = V1;
      let releaseStale: (() => void) | null = null;
      const hrFetch: typeof fetch = async (input) => {
        const p = new URL(input instanceof Request ? input.url : String(input)).pathname;
        hrHits.set(p, (hrHits.get(p) ?? 0) + 1);
        if (p === '/shell.html') {
          return new Response(`<html>build:${serverVer}</html>`, {
            status: 200,
            headers: { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'public, max-age=0, must-revalidate' },
          });
        }
        if (p.endsWith('/stale-slow.js')) {
          await new Promise<void>((r) => { releaseStale = r; });
          return new Response('export const ver = "stale";', { status: 200, headers: { 'cache-control': 'public, max-age=31536000, immutable' } });
        }
        if (p === SHARED_V23 && (serverVer === V2 || serverVer === V3 || serverVer === V4)) {
          return new Response('export const shared = "v23";', { status: 200, headers: { 'cache-control': 'private, max-age=31536000, immutable' } });
        }
        if (p.startsWith(`/assets/${serverVer}/`) || p.startsWith(`/plugin-assets/workbench/${serverVer}/`)) {
          return new Response(`export const ver = ${JSON.stringify(serverVer)};`, {
            status: 200,
            headers: { 'cache-control': p.startsWith('/plugin-assets/') ? 'private, max-age=31536000, immutable' : 'public, max-age=31536000, immutable' },
          });
        }
        return new Response('evicted/old build', { status: 404 });
      };
      const hrSw = createSwController({
        origin,
        caches: hrCaches,
        instanceId: 'inst_hr',
        fetch: hrFetch,
        listClientIds: async () => [...live],
        broadcast: (m) => broadcasts.push(m),
        notifyClient: (clientId, msg) => targeted.push({ clientId, msg }),
      });

      // Boot & pin tab-1 on V1.
      assert.deepEqual(
        await hrSw.precache(V1, [`/assets/${V1}/ui/boot.js`, `/assets/${V1}/ui/lazy.js`], '/shell.html', 'tab-1'),
        { type: 'PRECACHE_ACK', ok: true, uiVersion: V1, active: true },
      );
      // Rapid rollover V1 -> V2 -> V3 while tab-1 stays pinned on V1 (plus an in-flight out-of-order stale build).
      serverVer = V2;
      const stalePrecache = hrSw.precache('bbbb1999bbbb1999', [`/assets/${V2}/ui/stale-slow.js`], '/shell.html');
      await tick();
      const ackV2 = await hrSw.precache(V2, [`/assets/${V2}/ui/boot.js`, SHARED_V23], '/shell.html');
      assert.deepEqual(ackV2, { type: 'PRECACHE_ACK', ok: true, uiVersion: V2, active: false });
      assert.equal(hrSw.activeVersion, V1);
      assert.equal(hrSw.stagedVersion, V2);
      assert.equal(hrHits.get(SHARED_V23), 1);

      serverVer = V3;
      const ackV3 = await hrSw.precache(V3, [`/assets/${V3}/ui/boot.js`, SHARED_V23], '/shell.html');
      assert.deepEqual(ackV3, { type: 'PRECACHE_ACK', ok: true, uiVersion: V3, active: false });
      assert.equal(hrSw.activeVersion, V1);
      assert.equal(hrSw.stagedVersion, V3);
      assert.equal(hrHits.get(SHARED_V23), 1, 'V3 rollover must reuse unchanged hashed plugin asset from staged V2');
      // Unpinned V2 is swept immediately while pinned V1 + staged V3 remain.
      assert.deepEqual((await hrCaches.keys()).sort(), [versionCacheName(V1, 'inst_hr'), versionCacheName(V3, 'inst_hr')].sort());

      // Out-of-order older precache finishing after V3 must NOT overwrite staged V3 or leave a stray cache.
      releaseStale?.();
      await stalePrecache;
      assert.equal(hrSw.activeVersion, V1);
      assert.equal(hrSw.stagedVersion, V3);
      assert.deepEqual((await hrCaches.keys()).sort(), [versionCacheName(V1, 'inst_hr'), versionCacheName(V3, 'inst_hr')].sort());
      assert.deepEqual(
        broadcasts.filter((m) => m.type === 'UPDATE_READY').map((m) => m.uiVersion),
        [V2, V3],
      );

      // Tab 1 still loads pinned V1 chunk (0 network, 0 V3 mixing); Tab 2 navigation promotes V3 atomically.
      const t1Chunk = await hrSw.handleFetch(new Request(`${origin}/assets/${V1}/ui/lazy.js`), 'tab-1');
      assert.equal(await t1Chunk?.text(), `export const ver = "${V1}";`);
      assert.equal(hrHits.get(`/assets/${V1}/ui/lazy.js`), 1);

      live.add('tab-2');
      const t2Nav = await hrSw.handleFetch(navReq('/'), '', 'tab-2');
      assert.equal(await t2Nav?.text(), `<html>build:${V3}</html>`);
      assert.equal(hrSw.activeVersion, V3);
      assert.equal(hrSw.stagedVersion, null);
      // Tab 1 cache stays retained until unpinned.
      assert.equal(await hrCaches.has(versionCacheName(V1, 'inst_hr')), true);

      // Simulate browser quota eviction of V1 cache while tab-1 is still open and requests a lazy V1 chunk:
      // returns clean 404 (zero V3 mix, zero zombie ver:V1 bucket) and sends one targeted VERSION_MISS to tab-1 only.
      await hrCaches.delete(versionCacheName(V1, 'inst_hr'));
      // Non-chunk 404 and single-use sandboxed frame capability 404 do NOT emit false VERSION_MISS.
      const img404 = await hrSw.handleFetch(new Request(`${origin}/assets/${V1}/ui/icon.png`), 'tab-1');
      assert.equal(img404?.status, 404);
      const cap404 = await hrSw.handleFetch(
        new Request(`${origin}/plugin-assets/workbench/${V1}/0123456789abcdef0123456789abcdef/ui/dist/entry.js`),
        'tab-1',
      );
      assert.equal(cap404?.status, 404);
      assert.equal(targeted.length, 0);

      const miss1 = await hrSw.handleFetch(new Request(`${origin}/assets/${V1}/ui/lazy.js`), 'tab-1');
      assert.equal(miss1?.status, 404);
      const miss2 = await hrSw.handleFetch(new Request(`${origin}/plugin-assets/workbench/${V1}/ui/dist/extra.js`), 'tab-1');
      assert.equal(miss2?.status, 404);
      assert.equal(await hrCaches.has(versionCacheName(V1, 'inst_hr')), false, 'must not recreate zombie ver:V1 bucket');
      assert.deepEqual(targeted, [{
        clientId: 'tab-1',
        msg: {
          type: 'VERSION_MISS',
          uiVersion: V1,
          url: `${origin}/assets/${V1}/ui/lazy.js`,
          activeVersion: V3,
          stagedVersion: null,
        },
      }]);
      // Tab 2 on V3 is unaffected and serves V3 chunks cleanly; single-chunk eviction inside a live bucket also emits VERSION_MISS.
      const t2Boot = await hrSw.handleFetch(new Request(`${origin}/assets/${V3}/ui/boot.js`), 'tab-2');
      assert.equal(await t2Boot?.text(), `export const ver = "${V3}";`);
      const t2PartialMiss = await hrSw.handleFetch(new Request(`${origin}/assets/${V2}/ui/evicted-chunk.js`), 'tab-2');
      assert.equal(t2PartialMiss?.status, 404);
      assert.equal(targeted.length, 2);
      assert.deepEqual(targeted[1], {
        clientId: 'tab-2',
        msg: {
          type: 'VERSION_MISS',
          uiVersion: V3,
          url: `${origin}/assets/${V2}/ui/evicted-chunk.js`,
          activeVersion: V3,
          stagedVersion: null,
        },
      });

      // Tab 1 reloads cleanly onto V3, then V4 stages and ACTIVATE_VERSION promotes V4 & sweeps V3 once unpinned.
      const t1Reload = await hrSw.handleFetch(navReq('/'), '', 'tab-1');
      assert.equal(await t1Reload?.text(), `<html>build:${V3}</html>`);
      serverVer = V4;
      const ackV4 = await hrSw.precache(V4, [`/assets/${V4}/ui/boot.js`], '/shell.html');
      assert.equal(ackV4.type === 'PRECACHE_ACK' && ackV4.ok && !ackV4.active, true);
      hrSw.releaseClient('tab-1');
      hrSw.releaseClient('tab-2');
      assert.deepEqual(await hrSw.activate(V4), { type: 'ACTIVATE_ACK', ok: true, activeVersion: V4 });
      assert.deepEqual(await hrCaches.keys(), [versionCacheName(V4, 'inst_hr')]);

      // 3. registerServiceWorker hotReload vs allowHotReload + Zone A guard + onVersionMiss & controllerchange re-pin.
      const sentMsgs: unknown[] = [];
      const swcListeners = new Map<string, Set<(e: unknown) => void>>();
      const fakeWorker = {
        state: 'activated',
        postMessage(msg: unknown, transfer?: Transferable[]) {
          sentMsgs.push(msg);
          const port = transfer?.[0] as MessagePort | undefined;
          const m = msg as { type?: string; uiVersion?: string };
          if (port && m.type === 'PRECACHE_VERSION') {
            port.postMessage({ type: 'PRECACHE_ACK', ok: true, uiVersion: m.uiVersion ?? '', active: true });
          } else if (port && m.type === 'ACTIVATE_VERSION') {
            port.postMessage({ type: 'ACTIVATE_ACK', ok: true, activeVersion: m.uiVersion ?? null });
          } else if (port && m.type === 'SET_MODE') {
            port.postMessage({ type: 'SET_MODE_ACK', ok: true, evictedShells: 0 });
          } else if (port && m.type === 'PURGE_AUTH') {
            port.postMessage({ type: 'PURGE_AUTH_ACK', ok: true, deleted: 0 });
          }
          port?.close();
        },
        addEventListener() {},
        removeEventListener() {},
      } as unknown as ServiceWorker;
      let regCount = 0;
      const hotSwc = {
        controller: fakeWorker,
        addEventListener(t: string, fn: (e: unknown) => void) {
          let s = swcListeners.get(t);
          if (!s) { s = new Set(); swcListeners.set(t, s); }
          s.add(fn);
        },
        removeEventListener(t: string, fn: (e: unknown) => void) {
          swcListeners.get(t)?.delete(fn);
        },
        async register() {
          regCount++;
          return { active: fakeWorker } as unknown as ServiceWorkerRegistration;
        },
      } as unknown as ServiceWorkerContainer;

      // Default hotReload: true and explicit allowHotReload: false stay skipped and tear down pre-existing controller state;
      // Zone A stays skipped with zero controller messages even with allowHotReload: true.
      assert.equal((await registerServiceWorker({ serviceWorker: hotSwc, caches: hrCaches, origin, hotReload: true })).supported, false);
      assert.equal((await registerServiceWorker({ serviceWorker: hotSwc, caches: hrCaches, origin, hotReload: true, allowHotReload: false })).supported, false);
      assert.deepEqual(sentMsgs, [
        { type: 'SET_MODE', hotReload: true, immutableOnly: true },
        { type: 'PURGE_AUTH' },
        { type: 'SET_MODE', hotReload: true, immutableOnly: true },
        { type: 'PURGE_AUTH' },
      ]);
      sentMsgs.length = 0;
      assert.equal((await registerServiceWorker({ serviceWorker: hotSwc, caches: hrCaches, origin: 'capacitor://localhost', allowHotReload: true })).supported, false);
      assert.equal((await registerServiceWorker({ serviceWorker: hotSwc, caches: hrCaches, origin: 'capacitor://localhost', hotReload: true, allowHotReload: true })).supported, false);
      assert.equal((await registerServiceWorker({ serviceWorker: hotSwc, caches: hrCaches, origin: 'https://appassets.androidplatform.net', hotReload: true, allowHotReload: true })).supported, false);
      assert.deepEqual(sentMsgs, []);
      assert.equal(regCount, 0);

      // Explicit allowHotReload: true registers, pins uiVersion (re-pinning across controllerchange), and delivers onVersionMiss.
      const seenMisses: SwVersionMiss[] = [];
      const seenUpdates: string[] = [];
      const handle = await registerServiceWorker({
        serviceWorker: hotSwc,
        caches: hrCaches,
        origin,
        hotReload: true,
        allowHotReload: true,
        uiVersion: V3,
        onUpdateReady: (v) => seenUpdates.push(v),
        onVersionMiss: (m) => seenMisses.push(m),
      });
      assert.equal(handle.supported, true);
      assert.equal(regCount, 1);
      assert.deepEqual(sentMsgs, [{ type: 'PIN_CLIENT', uiVersion: V3 }]);
      for (const fn of swcListeners.get('controllerchange') ?? []) fn({});
      assert.equal(sentMsgs.filter((m) => (m as { type?: string }).type === 'PIN_CLIENT').length, 2);
      for (const fn of swcListeners.get('message') ?? []) {
        fn({ data: { type: 'UPDATE_READY', uiVersion: V4 } });
        fn({ data: { type: 'VERSION_MISS', uiVersion: V3, url: `${origin}/assets/${V3}/ui/lazy.js`, activeVersion: V4, stagedVersion: null } });
      }
      assert.deepEqual(seenUpdates, [V4]);
      assert.deepEqual(seenMisses, [{ uiVersion: V3, url: `${origin}/assets/${V3}/ui/lazy.js`, activeVersion: V4, stagedVersion: null }]);
      handle.releaseClient();
      assert.equal((sentMsgs.at(-1) as { type?: string })?.type, 'RELEASE_CLIENT');
      handle.dispose();
      assert.equal(swcListeners.get('message')?.size ?? 0, 0);
      assert.equal(swcListeners.get('controllerchange')?.size ?? 0, 0);

      await sleep(10);
      assert.deepEqual(unhandled, [], 'expected zero unhandled rejections across navigationPreload & rollover tests');
    } finally {
      process.off('unhandledRejection', onUnhandled);
    }
  });
});

describe('clients/web/core/host/sw.ts decoupled host facade', () => {
  it('emits zero static imports/re-exports in host/dist/sw.js and keeps 1:1 constant & helper parity with core/dist/sw.js', async () => {
    const hostTs = readFileSync(resolve(CORE_DIR, 'host/sw.ts'), 'utf8');
    const hostDist = readFileSync(resolve(CORE_DIR, 'host/dist/sw.js'), 'utf8');
    assert.equal(/:\s*any\b|\bas\s+any\b|@ts-(?:ignore|expect-error|nocheck)\b/.test(hostTs), false, 'host/sw.ts must not use any or @ts-*');
    assert.equal(/\/\/[^\n]*\u00a7/.test(hostTs), false, 'host/sw.ts must not contain section-sign in // comments');
    assert.equal(/\b(?:import|export)\s[^(\n]*\bfrom\s*['"]/.test(hostDist), false, 'host/dist/sw.js must have zero static import/export-from statements');
    assert.equal(/\bimport\s*['"]/.test(hostDist), false, 'host/dist/sw.js must have zero side-effect static imports');
    assert.equal(/\bimport\s*\(\s*['"]\.\.\/sw\.js['"]\s*\)/.test(hostDist), true, 'host/dist/sw.js must lazily import ../sw.js in registerServiceWorker');

    const [swDist, hostDistMod, hostTsMod] = await Promise.all([
      import('../core/dist/sw.js'),
      import('../core/host/dist/sw.js'),
      import('../core/host/sw.ts'),
    ]);

    for (const mod of [hostDistMod, hostTsMod]) {
      assert.equal(mod.SW_CACHE_PREFIX, swDist.SW_CACHE_PREFIX);
      assert.equal(mod.LEGACY_SW_CACHE_PREFIX, swDist.LEGACY_SW_CACHE_PREFIX);
      assert.equal(mod.SW_MAX_CACHE_BYTES, swDist.SW_MAX_CACHE_BYTES);
      assert.equal(mod.SW_OUTBOX_SYNC_TAG, swDist.SW_OUTBOX_SYNC_TAG);
      assert.equal(mod.SW_DELTA_PERIODIC_TAG, swDist.SW_DELTA_PERIODIC_TAG);
      assert.equal(mod.SW_STAGED_DELTA_KEY, swDist.SW_STAGED_DELTA_KEY);
      assert.equal('createSwController' in mod, false, 'host/sw must not re-export createSwController');
      assert.equal('validateNotificationDeepLink' in mod, false, 'host/sw must not re-export validateNotificationDeepLink');

      for (const id of [undefined, '', '   ', 'inst_a', '  inst-1.2_3  ', 'bad/id', 'a'.repeat(64), 'a'.repeat(65)]) {
        assert.equal(mod.instanceCachePrefix(id), swDist.instanceCachePrefix(id), `instanceCachePrefix(${String(id)})`);
        assert.equal(mod.versionCacheName('v1', id), swDist.versionCacheName('v1', id), `versionCacheName(${String(id)})`);
      }
      for (const orig of [
        undefined,
        '',
        'https://imp.example.test',
        'http://localhost:7700',
        'capacitor://localhost',
        'https://appassets.androidplatform.net',
      ]) {
        assert.equal(mod.isNativeZoneAOrigin(orig), swDist.isNativeZoneAOrigin(orig), `isNativeZoneAOrigin(${String(orig)})`);
      }
    }
  });

  it('runs purgeServiceWorkerCaches completely inline offline when ../sw.js is absent (scope, sibling preservation, IDB cleanup, <= 90 ms hang bound)', async () => {
    const stageRoot = mkdtempSync(join(tmpdir(), 'imp-host-sw-offline-'));
    try {
      const hostDir = join(stageRoot, 'core', 'host');
      mkdirSync(hostDir, { recursive: true });
      const stagedHost = join(hostDir, 'sw.js');
      copyFileSync(resolve(CORE_DIR, 'host/dist/sw.js'), stagedHost);
      // Deliberately omit core/sw.js to prove zero dynamic import on the purge path.
      const hostMod = await import(`${pathToFileURL(stagedHost).href}?offline=1`);

      const seedIdb = async (factory: IDBFactory, names: readonly string[]): Promise<void> => {
        for (const name of names) {
          await new Promise<void>((ok, no) => {
            const req = factory.open(name, 1);
            req.onupgradeneeded = () => {
              if (!req.result.objectStoreNames.contains('meta')) req.result.createObjectStore('meta', { keyPath: 'key' });
            };
            req.onsuccess = () => { req.result.close(); ok(); };
            req.onerror = () => no(req.error);
          });
        }
      };

      const makeWorker = (msgs: unknown[], hang = false): ServiceWorker => ({
        state: 'activated',
        postMessage(msg: unknown, transfer?: Transferable[]) {
          msgs.push(msg);
          const port = transfer?.[0] as MessagePort | undefined;
          if (!hang && port) {
            port.postMessage({ type: 'PURGE_AUTH_ACK', ok: true, deleted: 1 });
            port.close();
          }
        },
      }) as unknown as ServiceWorker;

      // 1. Instance + scope + unregister purge preserves sibling instance caches/IDB and non-matching scopes.
      const caches = makeFakeCaches();
      await caches.open(hostMod.versionCacheName('v1', 'inst_a'));
      await caches.open(hostMod.versionCacheName('v1', 'inst_b'));
      await caches.open(`${hostMod.LEGACY_SW_CACHE_PREFIX}legacy`);
      await caches.open('unrelated-app-cache');

      const idb1 = makeFakeIdb();
      await seedIdb(idb1.factory, ['imp-sw-ctx-v2:inst_a', 'imp-sw-ctx-v2:inst_b', 'other-db']);

      const ctrlMsgs: unknown[] = [];
      const regAMsgs: unknown[] = [];
      const regBMsgs: unknown[] = [];
      const ctrl = makeWorker(ctrlMsgs);
      const regAWorker = makeWorker(regAMsgs);
      const regBWorker = makeWorker(regBMsgs);
      const unregistered: string[] = [];
      const swc = {
        controller: ctrl,
        async getRegistrations() {
          return [
            { scope: 'https://imp.example.test/a/', active: regAWorker, unregister: async () => { unregistered.push('a1'); return true; } },
            { scope: 'https://imp.example.test/b/', active: regBWorker, unregister: async () => { unregistered.push('b1'); return true; } },
            { scope: 'https://imp.example.test/a/', active: ctrl, unregister: async () => { unregistered.push('a2'); return true; } },
          ];
        },
      } as unknown as ServiceWorkerContainer;

      await hostMod.purgeServiceWorkerCaches({
        instanceId: 'inst_a',
        scope: 'https://imp.example.test/a/',
        unregister: true,
        serviceWorker: swc,
        caches,
        indexedDB: idb1.factory,
      });

      assert.deepEqual(ctrlMsgs, [{ type: 'PURGE_AUTH' }]);
      assert.deepEqual(regAMsgs, [{ type: 'PURGE_AUTH' }]);
      assert.deepEqual(regBMsgs, []);
      assert.deepEqual(unregistered.sort(), ['a1', 'a2']);
      assert.deepEqual((await caches.keys()).sort(), [hostMod.versionCacheName('v1', 'inst_b'), 'unrelated-app-cache'].sort());
      assert.deepEqual([...idb1.dbs.keys()].sort(), ['imp-sw-ctx-v2:inst_b', 'other-db']);

      // 2. Unscoped purge (no instanceId) wipes all imp-sw-v2/v1 caches and all imp-sw-ctx-v2:* IDBs.
      await caches.open(hostMod.versionCacheName('v2', 'inst_c'));
      await caches.open(`${hostMod.LEGACY_SW_CACHE_PREFIX}old2`);
      await seedIdb(idb1.factory, ['imp-sw-ctx-v2:inst_c']);
      await hostMod.purgeServiceWorkerCaches({ serviceWorker: null, caches, indexedDB: idb1.factory });
      assert.deepEqual(await caches.keys(), ['unrelated-app-cache']);
      assert.deepEqual([...idb1.dbs.keys()], ['other-db']);

      // 3. Hanging worker settles via the 90 ms Promise.race bound while still wiping caches.
      const hangCaches = makeFakeCaches();
      await hangCaches.open(hostMod.versionCacheName('v9', 'inst_h'));
      const hangMsgs: unknown[] = [];
      const hangCtrl = makeWorker(hangMsgs, true);
      const hangSwc = {
        controller: hangCtrl,
        async getRegistrations() {
          return [{ scope: 'https://imp.example.test/', active: makeWorker([], true), unregister: async () => true }];
        },
      } as unknown as ServiceWorkerContainer;
      const t0 = performance.now();
      await hostMod.purgeServiceWorkerCaches({
        instanceId: 'inst_h',
        serviceWorker: hangSwc,
        caches: hangCaches,
        indexedDB: null,
      });
      const elapsed = performance.now() - t0;
      assert.ok(elapsed < 300, `hanging worker purge took ${elapsed.toFixed(1)} ms (expected ~90 ms bound)`);
      assert.deepEqual(await hangCaches.keys(), []);
      assert.deepEqual(hangMsgs, [{ type: 'PURGE_AUTH' }]);
    } finally {
      rmSync(stageRoot, { recursive: true, force: true });
    }
  });

  it('delegates registerServiceWorker across staged core/{sw.js,host/sw.js} forwarding options, abort, Zone A, and hotReload', async () => {
    const stageRoot = mkdtempSync(join(tmpdir(), 'imp-host-sw-staged-'));
    try {
      const coreDir = join(stageRoot, 'core');
      const hostDir = join(coreDir, 'host');
      mkdirSync(hostDir, { recursive: true });
      copyFileSync(resolve(CORE_DIR, 'dist/sw.js'), join(coreDir, 'sw.js'));
      const stagedHost = join(hostDir, 'sw.js');
      copyFileSync(resolve(CORE_DIR, 'host/dist/sw.js'), stagedHost);

      const hostMod = await import(`${pathToFileURL(stagedHost).href}?staged=1`);
      const caches = makeFakeCaches();
      const sentMsgs: unknown[] = [];
      const listeners = new Map<string, Set<(e: unknown) => void>>();
      const fakeWorker = {
        state: 'activated',
        postMessage(msg: unknown, transfer?: Transferable[]) {
          sentMsgs.push(msg);
          const port = transfer?.[0] as MessagePort | undefined;
          const m = msg as { type?: string };
          if (port && m.type === 'SET_MODE') port.postMessage({ type: 'SET_MODE_ACK', ok: true, evictedShells: 0 });
          else if (port && m.type === 'PURGE_AUTH') port.postMessage({ type: 'PURGE_AUTH_ACK', ok: true, deleted: 0 });
          port?.close();
        },
        addEventListener() {},
        removeEventListener() {},
      } as unknown as ServiceWorker;
      const regCalls: Array<{ url: string; opts: unknown }> = [];
      const swc = {
        controller: fakeWorker,
        addEventListener(t: string, fn: (e: unknown) => void) {
          let s = listeners.get(t);
          if (!s) { s = new Set(); listeners.set(t, s); }
          s.add(fn);
        },
        removeEventListener(t: string, fn: (e: unknown) => void) {
          listeners.get(t)?.delete(fn);
        },
        async register(url: string, opts: unknown) {
          regCalls.push({ url, opts });
          return { active: fakeWorker } as unknown as ServiceWorkerRegistration;
        },
      } as unknown as ServiceWorkerContainer;

      // Zone A origin guard.
      const zoneA = await hostMod.registerServiceWorker({
        serviceWorker: swc,
        caches,
        origin: 'capacitor://localhost',
      });
      assert.equal(zoneA.supported, false);
      assert.equal(zoneA.mode, 'disabled');
      assert.equal(regCalls.length, 0);

      // Pre-aborted AbortSignal guard.
      const ac = new AbortController();
      ac.abort();
      const aborted = await hostMod.registerServiceWorker({
        serviceWorker: swc,
        caches,
        origin: 'https://imp.example.test',
        signal: ac.signal,
      });
      assert.equal(aborted.supported, false);
      assert.equal(regCalls.length, 0);

      // Blocked hotReload tears down existing controller without registering.
      const blockedHr = await hostMod.registerServiceWorker({
        serviceWorker: swc,
        caches,
        origin: 'https://imp.example.test',
        hotReload: true,
      });
      assert.equal(blockedHr.supported, false);
      assert.equal(blockedHr.mode, 'hot-reload');
      assert.deepEqual(sentMsgs, [
        { type: 'SET_MODE', hotReload: true, immutableOnly: true },
        { type: 'PURGE_AUTH' },
      ]);
      assert.equal(regCalls.length, 0);
      sentMsgs.length = 0;

      // Active registration forwards scriptUrl, scope, uiVersion, callbacks, and cleans up on dispose().
      const updates: string[] = [];
      const handle = await hostMod.registerServiceWorker({
        scriptUrl: '/imp/sw.js',
        scope: '/imp/',
        serviceWorker: swc,
        caches,
        origin: 'https://imp.example.test',
        hotReload: true,
        allowHotReload: true,
        uiVersion: '1111222233334444',
        onUpdateReady: (v: string) => updates.push(v),
      });
      assert.equal(handle.supported, true);
      assert.equal(regCalls.length, 1);
      assert.equal(regCalls[0]!.url, '/imp/sw.js');
      assert.deepEqual(sentMsgs, [{ type: 'PIN_CLIENT', uiVersion: '1111222233334444' }]);
      for (const fn of listeners.get('message') ?? []) fn({ data: { type: 'UPDATE_READY', uiVersion: '5555666677778888' } });
      assert.deepEqual(updates, ['5555666677778888']);
      handle.dispose();
      assert.equal(listeners.get('message')?.size ?? 0, 0);
      assert.equal(listeners.get('controllerchange')?.size ?? 0, 0);
    } finally {
      rmSync(stageRoot, { recursive: true, force: true });
    }
  });
});

describe('M2a cross-module boundary regressions', () => {
  it('handles >2^31 53-bit seqs, mixed known/unknown cursor vectors, int vs string pk isolation, and mid-flight FrameTransport abort sent:true', async () => {
    // 1. 53-bit seqs & mixed known/unknown storeUid cursor vector in buildEventsUrl.
    const bigSeq = 5_000_000_001;
    const mixed = buildEventsUrl('/api/events', [
      { storeId: 'alpha', storeUid: 'uid-a', sinceSeq: bigSeq, schemaVersion: 2 },
      { storeId: 'beta', storeUid: null, sinceSeq: bigSeq + 9 },
    ]);
    assert.equal(mixed, `/api/events?stores=alpha%2Cbeta&cursors=alpha.uid-a.${bigSeq}%402`);

    // 2. Integer `1` vs string `"1"` pk isolation + atomic multi-op validation + row:<table>:<json_pk> newVersions & IDB pinning.
    const mem = createMemoryTransport({ storeUid: 'pk-uid' });
    const ac = new AbortController();
    const r1 = await mem.commit({
      storeId: 'default', clientOpId: 'op-pk-1', preconditions: [],
      ops: [
        { TablePut: { table: 'items', pk: 1, values: { v: 'int' } } },
        { TablePut: { table: 'items', pk: '1', values: { v: 'str' } } },
      ],
    }, ac.signal);
    assert.equal(r1.ok, true);
    if (r1.ok) {
      assert.equal(r1.newVersions?.['row:items:1'], 1);
      assert.equal(r1.newVersions?.['row:items:"1"'], 1);
    }
    assert.equal((await mem.read('default', { kind: 'table_get', table: 'items', pk: 1 }, ac.signal)).items[0]?.fields['v'], 'int');
    assert.equal((await mem.read('default', { kind: 'table_get', table: 'items', pk: '1' }, ac.signal)).items[0]?.fields['v'], 'str');

    // Invalid pk in 2nd op never partially commits 1st op.
    const badTx = await mem.commit({
      storeId: 'default', clientOpId: 'op-atomic', preconditions: [],
      ops: [{ PutNode: { id: 'never', body: { x: 1 } } }, { TablePut: { table: 'items', pk: null, values: {} } }],
    }, ac.signal);
    assert.equal(badTx.ok, false);
    assert.equal((await mem.read('default', { kind: 'node', id: 'never' }, ac.signal)).node, null);

    // IDB outbox row pin matches row:<table>:<json_pk> and separates 1 vs "1".
    const { factory: idb } = makeFakeIdb();
    const st = createIdbStorage({ principalHash: 'p', storeId: 'default', indexedDB: idb, maxRecords: 1 });
    await st.saveOutbox([{
      clientOpId: 'op-row-pin', storeId: 'default', door: 'two-way', dependsOn: [],
      preconditions: [], ops: [{ TablePatch: { table: 'items', pk: 1, fields: { v: 'pinned' } } }],
      baseSnapshot: {}, status: 'queued', attempts: 0, createdAt: 1,
    }]);
    await st.saveCheckpoint({
      meta: { storeId: 'default', storeUid: 'pk-uid', schemaVersion: 1, lastSeq: 1, lastTxSeq: 1, updatedAt: 1 },
      nodes: [makeNode('newer-unpinned', 999)],
      rows: [{ table: 'items', pk: 1, fields: { v: 'int' }, version: 1 }, { table: 'items', pk: '1', fields: { v: 'str' }, version: 1 }],
      edges: [],
    });
    const loaded = await st.load();
    assert.equal(loaded.rows.length, 1);
    assert.strictEqual(loaded.rows[0]?.pk, 1);
    assert.equal(loaded.nodes.length, 0);
    st.close();

    // 3. FrameTransport commit: pre-aborted -> sent:false; mid-flight abort -> sent:true (prevents one-way double-fire!).
    const ch = createFrameChannel();
    mem.setFaults({ latencyMs: 60 });
    const host = attachTestFramePeer(ch.port1, { transport: mem, canWrite: () => true });
    const ft = createFrameTransport(ch.port2, { maxPending: 2 });
    const preAc = new AbortController();
    preAc.abort();
    const preRes = await ft.commit({ storeId: 'default', clientOpId: 'op-pre', preconditions: [], ops: [] }, preAc.signal);
    assert.equal(!preRes.ok && preRes.sent, false);
    const midAc = new AbortController();
    const midP = ft.commit({ storeId: 'default', clientOpId: 'op-mid', preconditions: [], ops: [] }, midAc.signal);
    await sleep(10);
    midAc.abort();
    const midRes = await midP;
    assert.equal(!midRes.ok && midRes.sent, true);
    const pendAc = new AbortController();
    const p1 = ft.commit({ storeId: 'default', clientOpId: 'op-p1', preconditions: [], ops: [] }, pendAc.signal);
    const p2 = ft.commit({ storeId: 'default', clientOpId: 'op-p2', preconditions: [], ops: [] }, pendAc.signal);
    const p3 = await ft.commit({ storeId: 'default', clientOpId: 'op-p3', preconditions: [], ops: [] }, pendAc.signal);
    assert.equal(!p3.ok && p3.sent === false && /max_pending/.test(p3.message), true);
    pendAc.abort();
    await Promise.all([p1, p2]);
    ft.close();
    host.close();
  });

  it('covers R1 auth-probe/pause, SW activate/offline precache, IDB onclose/purge epoch, Frame UTF-8/authz, and store header/PK edges', async () => {
    // [P1.1] + [P2.3]: probeAuthStatus handles 200 JSON {auth_required, authenticated}, proxy 401/403, timeout;
    // pause_auth shuts upstream SSE and refuses to let stale frames clear auth; new-store subscribe while auth=true
    // immediately receives auth_required; silent reconnect never flickers true->false->true; mixed bare store resyncs.
    assert.equal(await probeAuthStatus('/api/auth/status', async () => new Response(JSON.stringify({ auth_required: true, authenticated: false }), { status: 200 })), true);
    assert.equal(await probeAuthStatus('/api/auth/status', async () => new Response(JSON.stringify({ auth_required: true, authenticated: true }), { status: 200 })), false);
    assert.equal(await probeAuthStatus('/api/auth/status', async () => new Response(JSON.stringify({ auth_required: false, authenticated: false }), { status: 200 })), false);
    assert.equal(await probeAuthStatus('/api/auth/status', async () => new Response('', { status: 401 })), true);
    assert.equal(await probeAuthStatus('/api/auth/status', async () => new Response('', { status: 403 })), true);
    assert.equal(await probeAuthStatus('/api/auth/status', async () => new Response('oops', { status: 503 })), false);
    assert.equal(await probeAuthStatus('/api/auth/status', (_u, init) => new Promise((_r, rej) => {
      const pending = setTimeout(() => {}, 250);
      init?.signal?.addEventListener('abort', () => {
        clearTimeout(pending);
        rej(new DOMException('Aborted', 'AbortError'));
      }, { once: true });
    }), 20), false);

    const esList: FakeEventSource[] = [];
    let deny = false;
    const hub = createSseMuxHub({
      createEventSource: (u) => { const e = new FakeEventSource(u); esList.push(e); return e; },
      probeAuth: async () => deny,
      silentWindowMs: 35,
      baseDelayMs: 20,
      maxDelayMs: 25,
      heartbeatMs: 0,
      random: () => 0.5,
    });
    const p1 = makeMuxPortPair();
    hub.attachPort(p1.worker);
    // Mixed cursor vector (uid on `a`, bare on `b`) emits resync for bare `b` when headSeq !== sinceSeq.
    p1.client.send({
      type: 'subscribe',
      tabId: 't1',
      visible: true,
      cursors: [
        { storeId: 'a', storeUid: 'uid-a', sinceSeq: 2, schemaVersion: 1 },
        { storeId: 'b', storeUid: null, sinceSeq: 1, schemaVersion: 1 },
      ],
    });
    assert.equal(esList[0]?.url.includes('cursors=a.uid-a.2%401'), true);
    assert.equal(esList[0]?.url.includes('since='), false);
    esList[0]!.emit('hello', {
      store_id: 'a', store_uid: 'uid-a', schema_version: 1, head_seq: 2, events_floor_seq: 0,
      stores: [
        { store_id: 'a', store_uid: 'uid-a', schema_version: 1, head_seq: 2, events_floor_seq: 0 },
        { store_id: 'b', store_uid: 'uid-b', schema_version: 1, head_seq: 5, events_floor_seq: 0 },
      ],
    });
    const bResync = p1.client.msgs.find((m) => m.type === 'resync' && m.resync.storeId === 'b');
    assert.equal(bResync?.type === 'resync' && bResync.resync.reason, 'gap_exceeded');
    assert.equal(bResync?.type === 'resync' && bResync.resync.headSeq, 5);

    // Silent reconnect transitions true -> false once and never flickers back to true on subsequent failures.
    p1.client.msgs.length = 0;
    esList[0]!.fail();
    await sleep(95);
    const recons = p1.client.msgs.filter((m): m is Extract<SseWorkerMsg, { type: 'status' }> => m.type === 'status' && m.state === 'reconnecting');
    assert.deepEqual(recons.map((m) => m.silent), [true, false]);

    // pause_auth shuts upstream immediately; late subscriber on a brand-new store `c` still gets auth_required!
    p1.client.send({ type: 'pause_auth' });
    assert.equal(hub.upstreamCount, 0);
    const p2 = makeMuxPortPair();
    hub.attachPort(p2.worker);
    p2.client.send({ type: 'subscribe', tabId: 't2', visible: true, cursors: [{ storeId: 'c', storeUid: null, sinceSeq: 0 }] });
    assert.equal(hub.upstreamCount, 0);
    assert.ok(p2.client.msgs.some((m) => m.type === 'status' && m.state === 'auth_required'));
    deny = false;
    p1.client.send({ type: 'resume_auth' });
    assert.equal(hub.upstreamCount, 1);
    hub.dispose();

    // [P1.1.2] + [P1.5] + [P2.4]: StoreTransport read 401 pauses SSE hub; absent sync headers stay undefined;
    // deleted TEXT PK "42" does not fall back to {Int:42}; non-id PK hint works in commit; async SharedWorker onerror falls back to direct.
    const stStreams: FakeEventSource[] = [];
    const readPks: unknown[] = [];
    let force401 = false;
    let lastWorker: { port: MuxPort; onerror: ((e: Event) => void) | null } | null = null;
    const swHub = createSseMuxHub({ createEventSource: (u) => { const e = new FakeEventSource(u); stStreams.push(e); return e; }, heartbeatMs: 0 });
    const tr = createStoreTransport({
      useSharedWorker: true,
      createSharedWorker: () => {
        const pair = makeMuxPortPair();
        swHub.attachPort(pair.worker);
        const w = {
          port: {
            onmessage: null as ((e: MessageEvent) => void) | null,
            postMessage: (m: unknown) => pair.worker.onmessage?.({ data: m } as MessageEvent),
            start() {},
            close() {},
          },
          onerror: null as ((e: Event) => void) | null,
        };
        pair.worker.postMessage = (m: unknown) => w.port.onmessage?.({ data: m } as MessageEvent);
        lastWorker = w as unknown as { port: MuxPort; onerror: ((e: Event) => void) | null };
        return w as unknown as SharedWorker;
      },
      createEventSource: (u) => { const e = new FakeEventSource(u); stStreams.push(e); return e; },
      fetch: async (input, init) => {
        const u = new URL(String(input), 'http://127.0.0.1');
        if (u.pathname === '/api/auth/status') return new Response(JSON.stringify({ auth_required: true, authenticated: !force401 }), { status: 200 });
        if (force401) return new Response(JSON.stringify({ error: 'expired' }), { status: 401 });
        if (u.pathname === '/api/read') {
          const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
          if ('TableGet' in body) {
            const tg = body['TableGet'] as { pk: unknown };
            readPks.push(tg.pk);
            if (typeof tg.pk === 'object' && tg.pk && 'Int' in tg.pk) return new Response(JSON.stringify({ error: 'type mismatch' }), { status: 400 });
            return new Response(JSON.stringify({ TableRow: null }), { status: 200, headers: { 'content-type': 'application/json' } });
          }
          // Intentionally omit x-imp-store-schema-version & x-imp-store-floor-seq headers!
          return new Response(JSON.stringify({ Nodes: [] }), { status: 200, headers: { 'content-type': 'application/json', 'x-imp-store-seq': '7' } });
        }
        if (u.pathname === '/api/commit') {
          return new Response(JSON.stringify({
            head_seq: 8,
            table_rows: [{ table: 'docs', row: { fields: { alpha: { Text: 'aaa' }, slug: { Text: 'my-doc' } }, version: 4 } }],
          }), { status: 200, headers: { 'content-type': 'application/json' } });
        }
        return new Response('{}', { status: 404 });
      },
    });
    const stAc = new AbortController();
    const stEvs: InboundSyncEvent[] = [];
    tr.connect({ storeId: 'default', storeUid: 'u1', sinceSeq: 0 }, (e) => stEvs.push(e), stAc.signal);
    assert.equal(tr.mode, 'shared-worker');
    assert.equal(swHub.upstreamCount, 1);

    // [P1.5]: missing headers are undefined (never fabricated as 0).
    const bareRead = await tr.read('default', { kind: 'nodes' }, stAc.signal);
    assert.equal(bareRead.asOfSeq, 7);
    assert.equal(bareRead.schemaVersion, undefined);
    assert.equal(bareRead.eventsFloorSeq, undefined);
    assert.equal(bareRead.storeUid, undefined);

    // [P2.4b]: concurrently deleted TEXT PK "42" hits TableRow:null once and emits table_delete without {Int:42} 400/resync.
    stStreams[0]!.emit('store_event', { store_id: 'default', seq: 1, kind: 'table.put', actor: 'a', target: 'docs', payload: { table: 'docs', pk: '42' }, created_at: 1 });
    await sleep(15);
    assert.deepEqual(readPks, [{ Text: '42' }]);
    assert.equal(stEvs.some((e) => e.kind === 'resync'), false);
    assert.ok(stEvs.some((e) => e.kind === 'delta' && e.ops[0]?.kind === 'table_delete' && e.ops[0].pk === '42'));

    // [P2.4d]: commit table_rows resolves non-'id' PK `slug` from req.ops instead of alphabetical `alpha`.
    const slugCommit = await tr.commit({
      storeId: 'default',
      clientOpId: 'op-slug',
      preconditions: [],
      ops: [{ TablePut: { table: 'docs', pk: 'my-doc', values: { slug: 'my-doc', alpha: 'aaa' } } }],
    }, stAc.signal);
    assert.equal(slugCommit.ok && slugCommit.newVersions?.['row:docs:"my-doc"'], 4);

    // [P1.1.2]: 401 on /api/read pauses the SharedWorker upstream immediately; resumeAuth reopens it.
    force401 = true;
    await assert.rejects(tr.read('default', { kind: 'nodes' }, stAc.signal), (e: unknown) => e instanceof Error && e.name === 'AuthRequiredError');
    assert.equal(swHub.upstreamCount, 0);
    assert.ok(stEvs.some((e) => e.kind === 'status' && e.state === 'auth_required'));
    force401 = false;
    tr.resumeAuth();
    assert.equal(swHub.upstreamCount, 1);

    // [P2.4a]: async SharedWorker.onerror falls back to direct mode and re-subscribes from latest cursor (seq 1).
    const beforeDirect = stStreams.length;
    lastWorker!.onerror?.(new Event('error'));
    assert.equal(tr.mode, 'direct');
    assert.equal(stStreams.length, beforeDirect + 1);
    assert.ok(stStreams.at(-1)!.url.includes('default.u1.1'));
    stAc.abort();
    tr.close();
    swHub.dispose();

    // [P1.2] + [P2.5]: SW cold sweep() after restart preserves active cache; offline re-precache preserves live v1;
    // mid-precache purgeAuth leaves zero cache; registerServiceWorker cleans up on reject & mid-register abort.
    const caches = makeFakeCaches();
    let swOffline = false;
    const swFetch: typeof fetch = async (input) => {
      if (swOffline) throw new TypeError('offline');
      const u = new URL(input instanceof Request ? input.url : String(input));
      return new Response(`body:${u.pathname}`, { status: 200, headers: { 'cache-control': 'public, max-age=60' } });
    };
    const sw1 = createSwController({ origin: 'https://imp.test', caches, fetch: swFetch, listClientIds: async () => [] });
    assert.equal((await sw1.precache('v1', ['/assets/a1/app.js'], '/')).ok, true);
    // Simulate SW worker restart + `activate` calling `sweep()` before any other method.
    const sw2 = createSwController({ origin: 'https://imp.test', caches, fetch: swFetch, listClientIds: async () => [] });
    assert.equal(await sw2.sweep(), 0);
    assert.equal(sw2.activeVersion, 'v1');
    assert.equal(await caches.has(versionCacheName('v1')), true);
    // Second tab boots offline: exact manifest hits cache; expanded manifest fails network WITHOUT wiping live v1!
    swOffline = true;
    const cachedAck = await sw2.precache('v1', ['/assets/a1/app.js'], '/');
    assert.equal(cachedAck.ok && cachedAck.active, true);
    const failedAck = await sw2.precache('v1', ['/assets/a1/app.js', '/assets/a1/extra.js'], '/');
    assert.equal(failedAck.ok, false);
    assert.equal(await caches.has(versionCacheName('v1')), true);
    const offShell = await sw2.handleFetch({ url: 'https://imp.test/', method: 'GET', mode: 'navigate', headers: new Headers() } as unknown as Request, '', 'c-off');
    assert.equal(await offShell?.text(), 'body:/');

    // Mid-precache purgeAuth during prunePins must not resurrect cache or broadcast UPDATE_READY.
    swOffline = false;
    let updates = 0;
    let sw3!: ReturnType<typeof createSwController>;
    let purgeDuringPrune = false;
    sw3 = createSwController({
      origin: 'https://imp.test',
      caches,
      fetch: swFetch,
      listClientIds: async () => { if (purgeDuringPrune) { purgeDuringPrune = false; await sw3.purgeAuth(); } return ['c-off']; },
      broadcast: (m) => { if (m.type === 'UPDATE_READY') updates++; },
    });
    await sw3.handleFetch({ url: 'https://imp.test/', method: 'GET', mode: 'navigate', headers: new Headers() } as unknown as Request, '', 'c-off');
    purgeDuringPrune = true;
    const purgedAck = await sw3.precache('v2', ['/assets/a2/app.js'], '/');
    assert.equal(purgedAck.ok, false);
    assert.equal(updates, 0);
    assert.equal(await caches.has(versionCacheName('v2')), false);

    // Epoch bump mid-settle/fetch aborts precache with error='Fail' (never misclassified as 'Budget').
    const settleSw = createSwController({ origin: 'https://imp.test', caches, fetch: swFetch, precacheSettleMs: 2_000, listClientIds: async () => [] });
    const abortedPrecacheP = settleSw.precache('v-aborted', ['/assets/a3/app.js'], '/');
    await tick();
    await settleSw.clearCaches();
    assert.deepEqual(await abortedPrecacheP, { type: 'PRECACHE_ACK', ok: false, uiVersion: 'v-aborted', active: false, error: 'Fail' });

    // [P2.5]: registerServiceWorker removes message listener on register() failure and on mid-register abort.
    // Also enforces updateViaCache: 'none' and okRes rejects redirected 200 responses (SSO login redirects).
    let listeners = 0;
    let precacheSent = 0;
    let seenRegOpts: RegistrationOptions | undefined;
    const makeSwc = (fail: boolean, abortAc?: AbortController): ServiceWorkerContainer => ({
      controller: { postMessage: () => { precacheSent++; } } as unknown as ServiceWorker,
      addEventListener: () => { listeners++; },
      removeEventListener: () => { listeners--; },
      register: async (_url: string | URL, opts?: RegistrationOptions) => {
        seenRegOpts = opts;
        if (fail) throw new Error('register denied');
        abortAc?.abort();
        return { active: { state: 'activated', postMessage: () => { precacheSent++; } } } as unknown as ServiceWorkerRegistration;
      },
    } as unknown as ServiceWorkerContainer);
    await assert.rejects(registerServiceWorker({ serviceWorker: makeSwc(true), caches }));
    assert.equal(seenRegOpts?.updateViaCache, 'none');
    assert.equal(listeners, 0);
    const regAc = new AbortController();
    await registerServiceWorker({ serviceWorker: makeSwc(false, regAc), caches, signal: regAc.signal, uiVersion: 'v1', assets: ['/a.js'] });
    assert.equal(seenRegOpts?.updateViaCache, 'none');
    assert.equal(listeners, 0);
    assert.equal(precacheSent, 0);
    const redirCache = makeFakeCaches();
    const redirSw = createSwController({
      origin: 'https://imp.example.test',
      caches: redirCache,
      fetch: async () => {
        const res = new Response('<html>login</html>', { status: 200, headers: { 'content-type': 'text/html' } });
        Object.defineProperty(res, 'redirected', { value: true });
        return res;
      },
    });
    const redirAck = await redirSw.precache('v-redir', ['/assets/deadbeefdeadbeef/app.js'], '/');
    assert.equal(redirAck.ok, false);
    assert.equal(await redirCache.has(versionCacheName('v-redir')), false);

    // [P1.3] + [P2.1] + [P2.2]: IDB onclose reopen, purgeAll race fence, step-2 quota meta clear, omitted schemaVersion, single onPurge, tryLock TimeoutError, storage throw fallback.
    const fake1 = makeFakeIdb();
    let purges = 0;
    const idb1 = createIdbStorage({ principalHash: 'p-r1', storeId: 'default', indexedDB: fake1.factory, onPurge: () => { purges++; } });
    // [P2.1b]: omitted opts.schemaVersion with meta.schemaVersion = 3 keeps schemaVersion = 3 and boot_snapshot across checkpoints.
    const meta3: PersistedMeta = { storeId: 'default', storeUid: 'u3', schemaVersion: 3, lastSeq: 4, lastTxSeq: 4, updatedAt: 100 };
    await idb1.saveCheckpoint({ meta: meta3, nodes: [makeNode('n1')], rows: [], edges: [] });
    await idb1.saveBootSnapshot({ viewId: 'root', meta: meta3, nodes: [makeNode('n1')], rows: [], edges: [] });
    await idb1.saveCheckpoint({ meta: { ...meta3, lastSeq: 4 }, nodes: [makeNode('n1')], rows: [], edges: [] });
    assert.equal((await idb1.load('root')).fromBootSnapshot, true);
    // [P1.3.1]: unexpected onclose clears cached open promise and reopens cleanly without degrading.
    const entry = fake1.dbs.get(idb1.dbName)!;
    for (const c of [...entry.conns]) (c as unknown as { forceClose(): void }).forceClose();
    const reloaded = await idb1.load();
    assert.equal(idb1.degraded, false);
    assert.equal(reloaded.meta?.schemaVersion, 3);
    assert.equal(reloaded.nodes.length, 1);
    // [P2.2a]: originating tab fires onPurge once (no BroadcastChannel self-echo duplicate).
    await purgeAll({ indexedDB: fake1.factory, clearLocal: false, clearSession: false });
    await sleep(15);
    assert.equal(purges, 1);
    idb1.close();

    // [P1.3.2]: in-flight saveCheckpoint/saveOutbox across purgeAll() must NOT resurrect pre-logout data in IDB.
    const slowFake = makeFakeIdb({ openDelayMs: 25 });
    const idbRace = createIdbStorage({ principalHash: 'p-race', storeId: 'default', indexedDB: slowFake.factory });
    const pendingSave = Promise.all([
      idbRace.saveCheckpoint({ meta: meta3, nodes: [makeNode('secret')], rows: [], edges: [] }),
      idbRace.saveOutbox([makeOutbox('op-secret', 'secret')]),
      idbRace.saveLocal('draft', 'top-secret'),
    ]);
    await sleep(5);
    await purgeAll({ indexedDB: slowFake.factory, clearLocal: false, clearSession: false });
    await pendingSave;
    await sleep(35);
    assert.equal(slowFake.dbs.has(idbRace.dbName), false);
    const postPurge = await idbRace.load();
    assert.equal(postPurge.meta, null);
    assert.equal(postPurge.nodes.length, 0);
    assert.equal(postPurge.outbox.length, 0);
    assert.deepEqual(postPurge.localPersisted, {});
    idbRace.close();

    // [P2.1a]: step-4 QuotaExceededError cascade clears unpinned records + meta while preserving outbox-pinned records (specs/offline.md).
    // Steps 0..3 each abort their transaction on the first quota-failing put; step 4 clears meta and writes pinned n1.
    const qFake = makeFakeIdb({ failStores: new Set(['records']), failRemaining: 4 });
    const idbQ = createIdbStorage({ principalHash: 'p-q2', storeId: 'default', indexedDB: qFake.factory });
    await idbQ.saveOutbox([makeOutbox('op-survive', 'n1')]);
    await idbQ.saveCheckpoint({ meta: meta3, nodes: [makeNode('n1'), makeNode('n2')], rows: [], edges: [] });
    idbQ.close();
    const idbQ2 = createIdbStorage({ principalHash: 'p-q2', storeId: 'default', indexedDB: qFake.factory });
    const qDump = await idbQ2.load();
    assert.equal(qDump.meta, null);
    assert.deepEqual(qDump.nodes.map((n) => n.id), ['n1']);
    assert.equal(qDump.outbox.length, 1);
    idbQ2.close();

    // [P2.2b/c]: tryLock rethrows user TimeoutError; throwing localStorage.setItem falls back to in-memory lease cleanly.
    const badStorage = { getItem: () => null, setItem: () => { throw new DOMException('Quota', 'QuotaExceededError'); }, removeItem: () => {} } as unknown as Storage;
    const lk = createLeaderLock({ locks: null, storage: badStorage });
    await assert.rejects(
      lk.tryLock('q', 50, async () => { throw Object.assign(new Error('inner rpc timeout'), { name: 'TimeoutError' }); }),
      /inner rpc timeout/,
    );
    const lkOk = await lk.tryLock('q', 50, async () => 42);
    assert.deepEqual(lkOk, { acquired: true, value: 42 });

    // [P1.4] + [P2.6]: FrameTransport exact UTF-8 byte cap (3x CJK bypass + multibyte keys + huge string),
    // fail-closed authz + recursive snapshot canRead + filterEvent + oversize delta->resync + exact local `sent` tag;
    // MemoryTransport E_IDEMPOTENCY_MISMATCH returns kind:'idempotency'.
    const fMem = createMemoryTransport({ storeUid: 'fm-uid' });
    const fa = new AbortController();
    await fMem.commit({ storeId: 'default', clientOpId: 'dup', preconditions: [], ops: [{ PutNode: { id: 'pub', body: { ok: 1 } } }] }, fa.signal);
    const dupMis = await fMem.commit({ storeId: 'default', clientOpId: 'dup', preconditions: [], ops: [{ PutNode: { id: 'other', body: { ok: 2 } } }] }, fa.signal);
    assert.equal(!dupMis.ok && dupMis.kind, 'idempotency');

    // Fail-closed default host denies read, commit (sent:false), probeOp, and sub when callbacks omitted.
    const fc0 = createFrameChannel();
    const fh0 = attachTestFramePeer(fc0.port1, { transport: fMem });
    const fl0 = createFrameTransport(fc0.port2, { timeoutMs: 80 });
    const sub0: InboundSyncEvent[] = [];
    fl0.connect({ storeId: 'default', storeUid: 'fm-uid', sinceSeq: 0 }, (e) => sub0.push(e), fa.signal);
    await assert.rejects(fl0.read('default', { kind: 'nodes' }, fa.signal), /Permission denied/);
    await assert.rejects(fl0.probeOp!('default', 'dup', fa.signal), /Permission denied/);
    const den0 = await fl0.commit({ storeId: 'default', clientOpId: 'c0', preconditions: [], ops: [] }, fa.signal);
    assert.equal(!den0.ok && den0.kind === 'permission' && den0.sent === false, true);
    await fMem.commit({ storeId: 'default', clientOpId: 'c1', preconditions: [], ops: [{ PutNode: { id: 'secret', body: { s: 1 } } }] }, fa.signal);
    await sleep(15);
    assert.equal(sub0.length, 0);
    fl0.close();
    fh0.close();

    // Recursive snapshot canRead, filterEvent, oversize outbound delta -> resync, and host 'rejected:' error keeping sent:true.
    const fc1 = createFrameChannel();
    const hostViols: string[] = [];
    const customTr: SyncTransport = {
      ...fMem,
      commit: async (req, sig) => {
        if (req.clientOpId === 'host-rej') throw new Error('rejected: upstream policy');
        return fMem.commit(req, sig);
      },
    };
    const fh1 = attachTestFramePeer(fc1.port1, {
      transport: customTr,
      maxBytes: 4_096,
      onViolation: (r) => hostViols.push(r),
      canRead: (sid, q) => sid === 'default' && (q.kind === 'snapshot' || (q.kind === 'node' && q.id === 'pub')),
      canWrite: () => true,
      canProbe: (sid, opId) => sid === 'default' && opId === 'dup',
      canSubscribe: (c) => c.storeId === 'default',
      filterEvent: (ev) => ev.kind === 'delta' && ev.ops.some((op) => op.kind === 'put_node' && op.node.id.startsWith('priv')) ? null : ev,
    });
    const fl1 = createFrameTransport(fc1.port2, { maxBytes: 4_096, timeoutMs: 80 });
    const sub1: InboundSyncEvent[] = [];
    fl1.connect({ storeId: 'default', storeUid: 'fm-uid', sinceSeq: 2 }, (e) => sub1.push(e), fa.signal);
    const snapOk = await fl1.read('default', { kind: 'snapshot', reads: [{ kind: 'node', id: 'pub' }] }, fa.signal);
    assert.equal(snapOk.kind === 'snapshot' && snapOk.results.length, 1);
    await assert.rejects(fl1.read('default', { kind: 'snapshot', reads: [{ kind: 'node', id: 'secret' }] }, fa.signal), /Permission denied/);
    await assert.rejects(fl1.probeOp!('default', 'c1', fa.signal), /Permission denied/);
    assert.equal((await fl1.probeOp!('default', 'dup', fa.signal)).committed, true);
    const hostRej = await fl1.commit({ storeId: 'default', clientOpId: 'host-rej', preconditions: [], ops: [] }, fa.signal);
    assert.equal(!hostRej.ok && hostRej.sent, true);
    const localRej = await fl1.commit({ storeId: 'default', clientOpId: 'big', preconditions: [], ops: [{ PutNode: { id: 'big', body: { x: '中'.repeat(2_000) } } }] }, fa.signal);
    assert.equal(!localRej.ok && localRej.sent, false);
    // Filtered private delta dropped; oversize public delta (>4096B) converts to resync(gap_exceeded) instead of silent seq skip.
    await fMem.commit({ storeId: 'default', clientOpId: 'c-priv', preconditions: [], ops: [{ PutNode: { id: 'priv-1', body: { v: 1 } } }] }, fa.signal);
    await fMem.commit({ storeId: 'default', clientOpId: 'c-big', preconditions: [], ops: [{ PutNode: { id: 'pub-big', body: { blob: 'x'.repeat(5_000) } } }] }, fa.signal);
    await sleep(15);
    assert.equal(sub1.some((e) => e.kind === 'delta'), false);
    assert.ok(sub1.some((e) => e.kind === 'resync' && e.reason === 'gap_exceeded' && e.headSeq === 4));
    assert.ok(hostViols.includes('outbound_max_bytes'));
    fl1.close();
    fh1.close();
    fa.abort();

    // Exact multibyte UTF-8 enforcement: 48,000 CJK chars (144,000 UTF-8 bytes), multibyte key, and 2 MiB ASCII rejected.
    const cjkChunks = ['中'.repeat(10_000), '中'.repeat(10_000), '中'.repeat(10_000), '中'.repeat(10_000), '中'.repeat(8_000)];
    for (const bad of [
      { v: FRAME_VERSION, type: 'frame.dispatch', reqId: '1', command: 'x', args: { payload: cjkChunks } },
      { v: FRAME_VERSION, type: 'frame.dispatch', reqId: '1', command: 'x', args: { ['中'.repeat(25_000)]: 1 } },
      { v: FRAME_VERSION, type: 'frame.dispatch', reqId: '1', command: 'x', args: { payload: 'A'.repeat(2_000_000) } },
    ]) {
      const c = createFrameChannel();
      const vs: string[] = [];
      const h = attachTestFramePeer(c.port1, { onViolation: (r) => vs.push(r) });
      c.port2.postMessage(bad);
      await sleep(15);
      assert.deepEqual(vs, ['max_bytes']);
      assert.equal(h.closed, true);
      c.port2.close();
    }
  });

  it('13. store transport coalesces raw /api/read responses with per-caller decRead, refcounted abort, and commit + SSE fences', async () => {
    let readHits = 0;
    let fetchAborts = 0;
    const pending: Array<{ resolve: (seq: number, body?: unknown) => void }> = [];
    const pendingCommits: Array<() => void> = [];
    let liveEs: FakeEventSource | null = null;
    const tr = createStoreTransport({
      baseUrl: 'https://imp.test',
      useSharedWorker: false,
      createEventSource: (u) => {
        liveEs = new FakeEventSource(u);
        return liveEs;
      },
      fetch: async (input, init) => {
        const u = new URL(String(input));
        if (u.pathname === '/api/commit') {
          await new Promise<void>((r) => pendingCommits.push(r));
          return new Response(JSON.stringify({ head_seq: 99 }), {
            status: 200,
            headers: { 'content-type': 'application/json' },
          });
        }
        readHits += 1;
        return await new Promise<Response>((resolve, reject) => {
          const onAbort = (): void => {
            fetchAborts += 1;
            reject(Object.assign(new Error('Aborted'), { name: 'AbortError' }));
          };
          init?.signal?.addEventListener('abort', onAbort, { once: true });
          pending.push({
            resolve: (seq, customBody) => {
              init?.signal?.removeEventListener('abort', onAbort);
              resolve(
                new Response(
                  JSON.stringify(
                    customBody ?? {
                      TableRows: [
                        { columns: { id: { Text: 'r-a' }, model: { Text: 'alpha-1' } }, version: seq },
                        { columns: { id: { Text: 'r-b' }, model: { Text: 'beta-2' } }, version: seq },
                      ],
                    },
                  ),
                  {
                    status: 200,
                    headers: {
                      'content-type': 'application/json',
                      'x-imp-store-seq': String(seq),
                      'x-imp-store-uid': 'u1',
                      'x-imp-store-schema-version': '1',
                    },
                  },
                ),
              );
            },
          });
        });
      },
    });

    try {
      const q = { kind: 'table' as const, table: 'usage', limit: 2000 };
      const a1 = new AbortController();
      const a2 = new AbortController();
      const a3 = new AbortController();
      const p1 = tr.read('default', q, a1.signal);
      const p2 = tr.read('default', q, a2.signal);
      const p3 = tr.read('default', q, a3.signal);
      await Promise.resolve();
      assert.equal(readHits, 1, '3 identical concurrent reads must share 1 HTTP POST /api/read');

      // Aborting 1 of 3 callers rejects only that caller without cancelling the shared fetch.
      a1.abort();
      await assert.rejects(p1, (e: Error) => e.name === 'AbortError');
      assert.equal(fetchAborts, 0, 'shared fetch must stay alive while 2 callers remain');

      // Start commit (bumps pre-commit gen), start mid-commit read #2, settle commit (bumps post-commit gen),
      // then start post-commit read #3: #3 must NOT coalesce onto stale mid-commit #2.
      const ca = new AbortController();
      const commitP = tr.commit(
        { storeId: 'default', clientOpId: 'op-fence-0001', preconditions: [], ops: [] },
        ca.signal,
      );
      assert.equal(pendingCommits.length, 1);
      const aMid = new AbortController();
      const pMid = tr.read('default', q, aMid.signal);
      await Promise.resolve();
      assert.equal(readHits, 2, 'mid-commit read must not coalesce onto pre-commit read #1');
      pendingCommits.shift()!();
      const commitRes = await commitP;
      assert.equal(commitRes.ok, true, 'mock /api/commit must settle ok:true');
      const aPost = new AbortController();
      const pPost = tr.read('default', q, aPost.signal);
      await Promise.resolve();
      assert.equal(readHits, 3, 'post-commit read must not coalesce onto stale mid-commit read #2');

      pending[0]!.resolve(10);
      pending[1]!.resolve(50);
      pending[2]!.resolve(99);
      const [r2, r3, rMid, rPost] = await Promise.all([p2, p3, pMid, pPost]);
      assert.equal(r2.asOfSeq, 10);
      assert.equal(r3.asOfSeq, 10);
      assert.equal(rMid.asOfSeq, 50);
      assert.equal(rPost.asOfSeq, 99);

      // Concurrent queries sharing the same encoded wire body but differing in client-side decRead
      // filters/orderBy/cursor/limit must share 1 fetch AND return distinct per-caller decoded slices.
      const sig = new AbortController().signal;
      const likeA = tr.read(
        'default',
        { kind: 'table', table: 'usage', filters: [{ col: 'model', op: 'like', val: 'alpha%' }] },
        sig,
      );
      const likeB = tr.read(
        'default',
        { kind: 'table', table: 'usage', filters: [{ col: 'model', op: 'like', val: 'beta%' }] },
        sig,
      );
      await Promise.resolve();
      assert.equal(readHits, 4, 'concurrent table like filters with identical wire body share 1 fetch');
      pending[3]!.resolve(100);
      const [resA, resB] = await Promise.all([likeA, likeB]);
      assert.equal(resA.kind, 'table');
      assert.equal(resB.kind, 'table');
      assert.deepEqual(resA.items.map((r) => r.fields['model']), ['alpha-1']);
      assert.deepEqual(resB.items.map((r) => r.fields['model']), ['beta-2']);

      const nodesAsc = tr.read(
        'default',
        { kind: 'nodes', tags: ['message'], orderBy: { field: 'body.seq', dir: 'asc' }, limit: 1 },
        sig,
      );
      const nodesDesc = tr.read(
        'default',
        { kind: 'nodes', tags: ['message'], orderBy: { field: 'body.seq', dir: 'desc' }, limit: 1 },
        sig,
      );
      await Promise.resolve();
      assert.equal(readHits, 5, 'concurrent client-sorted body.* nodes orderBy asc vs desc share 1 wire fetch');
      pending[4]!.resolve(101, {
        Nodes: [
          { id: 'm1', tags: ['message'], body: { text: 'first', seq: 1 }, version: 1, created_at: 10, updated_at: 10 },
          { id: 'm2', tags: ['message'], body: { text: 'second', seq: 2 }, version: 1, created_at: 20, updated_at: 20 },
        ],
      });
      const [nAsc, nDesc] = await Promise.all([nodesAsc, nodesDesc]);
      assert.equal(nAsc.kind, 'nodes');
      assert.equal(nDesc.kind, 'nodes');
      assert.deepEqual(nAsc.items.map((n) => n.id), ['m1']);
      assert.deepEqual(nDesc.items.map((n) => n.id), ['m2']);

      // Inbound SSE event (node.put without inline payload) and resync bump per-store readGen so
      // toOp/post-resync reads never coalesce onto a stale pre-event in-flight read (while leaving
      // other stores untouched).
      const subAc = new AbortController();
      const deltas: unknown[] = [];
      tr.connect(
        { storeId: 'default', storeUid: 'u1', sinceSeq: 101, schemaVersion: 1 },
        (ev) => { if (ev.kind === 'delta') deltas.push(ev); },
        subAc.signal,
      );
      assert.ok(liveEs, 'EventSource connected');
      liveEs!.open();
      liveEs!.emit('hello', { store_id: 'default', store_uid: 'u1', head_seq: 101, events_floor_seq: 0, schema_version: 1 });

      const preEvRead = tr.read('default', { kind: 'node', id: 'n-hot' }, sig);
      const otherStoreA = tr.read('aux', { kind: 'node', id: 'n-aux' }, sig);
      await Promise.resolve();
      assert.equal(readHits, 7);
      // Emit thin node.put (no inline version/body) forcing toOp fetch-back on 'default'.
      liveEs!.emit('store_event', {
        store_id: 'default',
        seq: 102,
        kind: 'node.put',
        actor: 'sys',
        target: 'n-hot',
        payload: { id: 'n-hot' },
        created_at: 200,
      });
      await Promise.resolve();
      await Promise.resolve();
      assert.equal(readHits, 8, 'SSE event fetch-back must not coalesce onto pre-event in-flight node read');
      // Other store ('aux') generation is unaffected and still coalesces.
      const otherStoreB = tr.read('aux', { kind: 'node', id: 'n-aux' }, sig);
      await Promise.resolve();
      assert.equal(readHits, 8, 'other storeId in-flight read still coalesces across default store SSE event');
      pending[5]!.resolve(101, { Node: null });
      pending[6]!.resolve(5, { Node: null });
      pending[7]!.resolve(102, {
        Node: { id: 'n-hot', tags: ['t'], body: { fresh: true }, version: 2, created_at: 200, updated_at: 200 },
      });
      const [staleNode] = await Promise.all([preEvRead, otherStoreA, otherStoreB]);
      await sleep(10);
      assert.equal(staleNode.kind === 'node' ? staleNode.node : 'bad', null);
      assert.equal(deltas.length, 1);
      assert.equal(
        (deltas[0] as { ops: Array<{ kind: string; node?: { body: Record<string, unknown> } }> }).ops[0]?.kind,
        'put_node',
        'fresh post-SSE node.put preserved',
      );
      assert.equal(
        (deltas[0] as { ops: Array<{ kind: string; node?: { body: Record<string, unknown> } }> }).ops[0]?.node?.body['fresh'],
        true,
      );

      // SSE resync also bumps default store readGen.
      const preResync = tr.read('default', q, sig);
      await Promise.resolve();
      assert.equal(readHits, 9);
      liveEs!.emit('resync', { store_id: 'default', reason: 'gap_exceeded', store_uid: 'u1', head_seq: 120, schema_version: 1 });
      const postResync = tr.read('default', q, sig);
      await Promise.resolve();
      assert.equal(readHits, 10, 'post-resync read must not coalesce onto pre-resync in-flight read');
      pending[8]!.resolve(102);
      pending[9]!.resolve(120);
      const [rr1, rr2] = await Promise.all([preResync, postResync]);
      assert.equal(rr1.asOfSeq, 102);
      assert.equal(rr2.asOfSeq, 120);
      subAc.abort();

      // Aborting ALL callers cancels the underlying in-flight fetch.
      const b1 = new AbortController();
      const b2 = new AbortController();
      const q1 = tr.read('default', q, b1.signal);
      const q2 = tr.read('default', q, b2.signal);
      await Promise.resolve();
      assert.equal(readHits, 11);
      b1.abort();
      assert.equal(fetchAborts, 0);
      b2.abort();
      assert.equal(fetchAborts, 1, 'aborting final subscriber must cancel underlying fetch');
      await assert.rejects(q1, (e: Error) => e.name === 'AbortError');
      await assert.rejects(q2, (e: Error) => e.name === 'AbortError');
    } finally {
      tr.close();
    }
  });

  it('13b. S1b: applies <=16 KiB inline node.put in 0 /api/read, batches >16 KiB body_omitted & same-tick reads into Snapshot (<=2 on reconnect), fences stale/deleted versions, preserves echoedOpIds, and enforces frame capability filtering', async () => {
    const { registerHooks } = await import('node:module');
    const { existsSync } = await import('node:fs');
    const { pathToFileURL } = await import('node:url');
    const hook = registerHooks({
      resolve(spec, ctx, next) {
        if (ctx.parentURL?.startsWith('file:') && spec.startsWith('.')) {
          const base = dirname(fileURLToPath(ctx.parentURL));
          const stem = spec.endsWith('.js') ? spec.slice(0, -3) : spec;
          const tsPath = resolve(base, `${stem}.ts`);
          if (!existsSync(resolve(base, spec)) && existsSync(tsPath)) return next(pathToFileURL(tsPath).href, ctx);
        }
        return next(spec, ctx);
      },
    });
    const { DEFAULT_FRAME_CAPABILITIES, filterFrameSyncEvent } = await import('../components/frame.ts');
    hook.deregister();
    const makeExactBody = (bytes: number): Record<string, string> => {
      const overhead = Buffer.byteLength(JSON.stringify({ d: '' }), 'utf8');
      const b = { d: 'a'.repeat(bytes - overhead) };
      assert.equal(Buffer.byteLength(JSON.stringify(b), 'utf8'), bytes);
      return b;
    };
    const exact16k = makeExactBody(16_384);
    const over16k = makeExactBody(16_385);

    const readLog: Array<{ storeId: string; body: unknown }> = [];
    const serverNodes = new Map<string, NodeRecord>();
    let serverSeq = 0;
    let delayedGate: (() => void) | null = null;
    const streams: FakeEventSource[] = [];

    const serveSingle = (q: unknown): { status?: number; result: unknown } => {
      if (q === 'SyncMeta') {
        return { result: { SyncMeta: { store_uid: 'u-s1b', schema_version: 1, head_seq: serverSeq, events_floor_seq: 0 } } };
      }
      if (q && typeof q === 'object') {
        const o = q as Record<string, unknown>;
        if ('Node' in o) {
          const id = (o['Node'] as { id: string }).id;
          if (id === 'n-denied') return { status: 403, result: { error: 'permission denied: private node' } };
          return { result: { Node: serverNodes.get(id) ?? null } };
        }
        if ('Nodes' in o) return { result: { Nodes: [...serverNodes.values()] } };
        if ('TagCounts' in o) return { result: { TagCounts: [{ tag: 'note', count: serverNodes.size }] } };
        if ('Edges' in o) return { result: { Edges: [] } };
      }
      return { status: 400, result: { error: 'unsupported' } };
    };

    const tr = createStoreTransport({
      useSharedWorker: false,
      baseDelayMs: 10,
      probeAuth: async () => false,
      createEventSource: (u) => { const s = new FakeEventSource(u); streams.push(s); return s; },
      fetch: (async (input, init) => {
        const u = new URL(String(input), 'http://127.0.0.1');
        const storeId = u.searchParams.get('store_id') ?? 'default';
        const body: unknown = JSON.parse(String(init?.body));
        readLog.push({ storeId, body });
        const snapSeq = serverSeq;
        if (delayedGate) {
          await new Promise<void>((res) => { const prev = delayedGate; delayedGate = () => { prev?.(); res(); }; });
        }
        const headers = {
          'content-type': 'application/json',
          'x-imp-store-uid': `u-${storeId}`,
          'x-imp-store-schema-version': '1',
          'x-imp-store-seq': String(snapSeq),
          'x-imp-store-floor-seq': '0',
        };
        if (body && typeof body === 'object' && 'Snapshot' in body) {
          const reads = ((body as { Snapshot: { reads: unknown[] } }).Snapshot).reads;
          assert.ok(reads.length <= 64, `Snapshot chunk exceeded 64: ${reads.length}`);
          const results: unknown[] = [];
          for (const q of reads) {
            const r = serveSingle(q);
            if (r.status && r.status !== 200) return new Response(JSON.stringify(r.result), { status: r.status, headers });
            results.push(r.result);
          }
          return new Response(JSON.stringify({
            Snapshot: { store_uid: `u-${storeId}`, schema_version: 1, seq: snapSeq, events_floor_seq: 0, results },
          }), { status: 200, headers });
        }
        const r = serveSingle(body);
        return new Response(JSON.stringify(r.result), { status: r.status ?? 200, headers });
      }) as typeof fetch,
    });

    const ac = new AbortController();
    try {
      const evs: InboundSyncEvent[] = [];
      tr.connectMany(
        [
          { storeId: 'default', storeUid: 'u-default', sinceSeq: 0, schemaVersion: 1 },
          { storeId: 'aux', storeUid: 'u-aux', sinceSeq: 0, schemaVersion: 1 },
        ],
        (e) => evs.push(e),
        ac.signal,
      );
      const s0 = streams[0]!;
      s0.open();
      s0.emit('hello', {
        store_id: 'default', store_uid: 'u-default', schema_version: 1, head_seq: 0, events_floor_seq: 0,
        stores: [
          { store_id: 'default', store_uid: 'u-default', schema_version: 1, head_seq: 0, events_floor_seq: 0 },
          { store_id: 'aux', store_uid: 'u-aux', schema_version: 1, head_seq: 0, events_floor_seq: 0 },
        ],
      });

      // 1. Small + exact 16,384 B inline node.put (with client_op_id echo + duplicate/out-of-order seq) -> 0 /api/read!
      s0.emit('store_event', {
        store_id: 'default', seq: 1, kind: 'node.put', actor: 'human:a', target: 'n-small',
        payload: { id: 'n-small', tags: ['note'], owner: 'human:a', version: 1, body: { text: 'fast' }, updated_at: 101 },
        created_at: 100, client_op_id: 'op-inline-1',
      });
      s0.emit('store_event', {
        store_id: 'default', seq: 2, kind: 'node.put', actor: 'human:a', target: 'n-exact',
        payload: { id: 'n-exact', tags: ['note'], owner: 'human:a', version: 2, body: exact16k, updated_at: 102 },
        created_at: 102,
      });
      // Duplicate seq 2 must be dropped with 0 fetches and 0 duplicate deltas.
      s0.emit('store_event', {
        store_id: 'default', seq: 2, kind: 'node.put', actor: 'human:a', target: 'n-exact',
        payload: { id: 'n-exact', tags: ['note'], owner: 'human:a', version: 1, body: { stale: true }, updated_at: 50 },
        created_at: 50,
      });
      // Even if a higher seq carries a stale inline version (< already-applied version 2), it must never overwrite.
      s0.emit('store_event', {
        store_id: 'default', seq: 3, kind: 'node.put', actor: 'human:a', target: 'n-exact',
        payload: { id: 'n-exact', tags: ['note'], owner: 'human:a', version: 1, body: { stale: true }, updated_at: 50 },
        created_at: 103,
      });
      await sleep(10);
      assert.equal(readLog.length, 0, '<= 16,384 B inline node.put must apply in 0 /api/read calls');
      let deltas = evs.filter((e): e is Extract<InboundSyncEvent, { kind: 'delta' }> => e.kind === 'delta');
      assert.equal(deltas.length, 3);
      assert.deepEqual(deltas[0]!.echoedOpIds, ['op-inline-1']);
      assert.deepEqual(deltas[0]!.ops, [{
        kind: 'put_node',
        node: { id: 'n-small', tags: ['note'], owner: 'human:a', version: 1, body: { text: 'fast' }, updated_at: 101 },
      }]);
      assert.equal(deltas[1]!.ops[0]?.kind === 'put_node' && (deltas[1]!.ops[0].node.body['d'] as string).length, exact16k.d.length);
      assert.deepEqual(deltas[2]!.ops, [], 'stale inline version must be suppressed');

      // Ring 2/3 frame capability & store scoping filter never leaks ungranted inline node.put bodies.
      const tableOnly = { capabilities: ['state.read'] as const, reads: ['items'], tainted: false };
      const nodesGranted = { capabilities: ['state.read'] as const, reads: ['nodes'], tainted: false };
      assert.equal(filterFrameSyncEvent(deltas[0]!, DEFAULT_FRAME_CAPABILITIES, 'default'), null);
      assert.equal(filterFrameSyncEvent(deltas[0]!, tableOnly, 'default'), null);
      assert.equal(filterFrameSyncEvent(deltas[0]!, nodesGranted, 'aux'), null);
      assert.deepEqual(filterFrameSyncEvent(deltas[0]!, nodesGranted, 'default'), deltas[0]!);

      // 2. 50 >16,384 B (16,385 B) `body_omitted: true` node.put events coalesce into exactly 1 Snapshot POST /api/read!
      for (let i = 0; i < 50; i++) {
        const id = `n-big-${i}`;
        serverNodes.set(id, { id, tags: ['blob'], owner: 'human:a', version: 1, body: over16k, updated_at: 200 + i });
      }
      serverSeq = 53;
      for (let i = 0; i < 50; i++) {
        const id = `n-big-${i}`;
        s0.emit('store_event', {
          store_id: 'default', seq: 4 + i, kind: 'node.put', actor: 'human:a', target: id,
          payload: { id, tags: ['blob'], owner: 'human:a', version: 1, body_omitted: true, updated_at: 200 + i },
          created_at: 200 + i, ...(i === 49 ? { client_op_id: 'op-big-last' } : {}),
        });
      }
      await sleep(15);
      assert.equal(readLog.length, 1, '50 body_omitted node.put events must coalesce into 1 Snapshot /api/read');
      assert.equal(((readLog[0]!.body as { Snapshot: { reads: unknown[] } }).Snapshot).reads.length, 50);
      deltas = evs.filter((e): e is Extract<InboundSyncEvent, { kind: 'delta' }> => e.kind === 'delta');
      assert.equal(deltas.length, 53);
      assert.deepEqual(deltas[52]!.echoedOpIds, ['op-big-last']);
      for (let i = 0; i < 50; i++) {
        const op = deltas[3 + i]!.ops[0]!;
        assert.equal(op.kind, 'put_node');
        if (op.kind === 'put_node') assert.equal(op.node.id, `n-big-${i}`);
      }

      // 3. Delayed batched Snapshot fence: newer inline node.put (v2) and node.deleted while Snapshot is in flight
      // must NEVER be overwritten or resurrected by the stale Snapshot response.
      readLog.length = 0;
      evs.length = 0;
      serverNodes.set('n-race-put', { id: 'n-race-put', tags: ['note'], owner: 'human:a', version: 1, body: over16k, updated_at: 300 });
      serverNodes.set('n-race-del', { id: 'n-race-del', tags: ['note'], owner: 'human:a', version: 1, body: over16k, updated_at: 300 });
      serverSeq = 55;
      // Emit omitted puts at seq 54 & 55, hold Snapshot, then emit newer inline put (seq 56, v2) and delete (seq 57, v2).
      delayedGate = () => {};
      s0.emit('store_event', {
        store_id: 'default', seq: 54, kind: 'node.put', actor: 'human:a', target: 'n-race-put',
        payload: { id: 'n-race-put', tags: ['note'], owner: 'human:a', version: 1, body_omitted: true },
        created_at: 300, client_op_id: 'op-fenced-put',
      });
      s0.emit('store_event', {
        store_id: 'default', seq: 55, kind: 'node.put', actor: 'human:a', target: 'n-race-del',
        payload: { id: 'n-race-del', tags: ['note'], owner: 'human:a', version: 1, body_omitted: true },
        created_at: 301,
      });
      await Promise.resolve();
      await Promise.resolve();
      assert.equal(readLog.length, 1, 'in-flight Snapshot started for seq 54 & 55');
      const resumeSnap = delayedGate;
      // While Snapshot(seq=55) is suspended, newer inline put (seq 56, v2) and delete (seq 57, v2) arrive!
      // Keep stale v1 n-race-del in serverNodes until Snapshot responds so the fence drops a live stale body.
      serverSeq = 57;
      s0.emit('store_event', {
        store_id: 'default', seq: 56, kind: 'node.put', actor: 'human:a', target: 'n-race-put',
        payload: { id: 'n-race-put', tags: ['note'], owner: 'human:a', version: 2, body: { text: 'newer-v2' }, updated_at: 305 },
        created_at: 305,
      });
      s0.emit('store_event', {
        store_id: 'default', seq: 57, kind: 'node.deleted', actor: 'human:a', target: 'n-race-del',
        payload: { id: 'n-race-del', version: 2 },
        created_at: 306,
      });
      delayedGate = null;
      resumeSnap?.();
      await sleep(15);
      serverNodes.delete('n-race-del');
      assert.equal(readLog.length, 1, 'newer inline put + delete added 0 /api/read calls');
      const applied = new Map<string, NodeRecord>();
      deltas = evs.filter((e): e is Extract<InboundSyncEvent, { kind: 'delta' }> => e.kind === 'delta');
      assert.deepEqual(deltas.map((d) => d.txSeq), [54, 55, 56, 57]);
      assert.deepEqual(deltas[0]!.ops, [], 'stale Snapshot result fenced after seq 56 inline put');
      assert.deepEqual(deltas[0]!.echoedOpIds, ['op-fenced-put'], 'client_op_id echo preserved even when stale op is fenced');
      assert.deepEqual(deltas[1]!.ops, [], 'stale Snapshot result fenced after seq 57 delete');
      for (const d of deltas) {
        for (const op of d.ops) {
          if (op.kind === 'put_node') applied.set(op.node.id, op.node);
          if (op.kind === 'delete_node') applied.delete(op.id);
        }
      }
      assert.deepEqual(applied.get('n-race-put')?.body, { text: 'newer-v2' });
      assert.equal(applied.get('n-race-put')?.version, 2);
      assert.equal(applied.has('n-race-del'), false);

      // 4. Same-tick concurrent transport.read coalescing: distinct queries batch into 1 Snapshot per storeId
      // (never mixing default & aux), chunk >64 into ceil(N/64), and isolate per-item 403 without failing siblings.
      readLog.length = 0;
      const [mRes, nRes, tRes, eRes, auxRes] = await Promise.all([
        tr.read('default', { kind: 'sync_meta' }, ac.signal),
        tr.read('default', { kind: 'node', id: 'n-big-0' }, ac.signal),
        tr.read('default', { kind: 'tag_counts' }, ac.signal),
        tr.read('default', { kind: 'edges', nodeId: 'n-big-0', dir: 'out' }, ac.signal),
        tr.read('aux', { kind: 'node', id: 'aux-missing' }, ac.signal),
      ]);
      assert.equal(readLog.length, 2, '1 batched Snapshot on default + 1 single read on aux');
      assert.equal(readLog[0]!.storeId, 'default');
      assert.equal(((readLog[0]!.body as { Snapshot: { reads: unknown[] } }).Snapshot).reads.length, 4);
      assert.equal(readLog[1]!.storeId, 'aux');
      assert.equal(mRes.asOfSeq, 57);
      assert.equal(nRes.node?.id, 'n-big-0');
      assert.equal(tRes.counts['note'], 51);
      assert.deepEqual(eRes.edges, []);
      assert.equal(auxRes.node, null);

      // Per-item 403 isolation: Snapshot rejected with 403 falls back individually so permitted sibling resolves.
      readLog.length = 0;
      const [okItem, deniedItem] = await Promise.allSettled([
        tr.read('default', { kind: 'node', id: 'n-big-1' }, ac.signal),
        tr.read('default', { kind: 'node', id: 'n-denied' }, ac.signal),
      ]);
      assert.equal(okItem.status === 'fulfilled' && okItem.value.node?.id, 'n-big-1');
      assert.equal(deniedItem.status, 'rejected');

      // 5. Reconnect replay burst (mix of 40 inline + 70 body_omitted + 10 legacy omitted):
      // 40 inline apply in 0 reads and 80 omitted coalesce into 2 Snapshot reads (64 + 16).
      readLog.length = 0;
      evs.length = 0;
      s0.fail();
      await sleep(40);
      const s1 = streams[1]!;
      assert.ok(s1, 'reconnected after SSE drop');
      s1.open();
      serverSeq = 200;
      for (let i = 0; i < 80; i++) {
        const id = `n-rec-big-${i}`;
        serverNodes.set(id, { id, tags: ['note'], owner: 'human:a', version: 1, body: over16k, updated_at: 400 + i });
      }
      s1.emit('hello', { store_id: 'default', store_uid: 'u-default', schema_version: 1, head_seq: 200, events_floor_seq: 0 });
      let seq = 58;
      for (let i = 0; i < 40; i++, seq++) {
        s1.emit('store_event', {
          store_id: 'default', seq, kind: 'node.put', actor: 'human:a', target: `n-rec-inl-${i}`,
          payload: { id: `n-rec-inl-${i}`, tags: ['note'], owner: 'human:a', version: 1, body: { i }, updated_at: 400 + i },
          created_at: 400 + i,
        });
      }
      for (let i = 0; i < 80; i++, seq++) {
        s1.emit('store_event', {
          store_id: 'default', seq, kind: 'node.put', actor: 'human:a', target: `n-rec-big-${i}`,
          payload: i < 70
            ? { id: `n-rec-big-${i}`, tags: ['note'], owner: 'human:a', version: 1, body_omitted: true }
            : { id: `n-rec-big-${i}`, tags: ['note'], owner: 'human:a', version: 1 }, // legacy bodyless event
          created_at: 500 + i,
        });
      }
      await sleep(20);
      assert.equal(readLog.length, 2, '120-event reconnect burst (40 inline + 80 omitted) must issue <= 2 Snapshot /api/read calls (64 + 16)');
      deltas = evs.filter((e): e is Extract<InboundSyncEvent, { kind: 'delta' }> => e.kind === 'delta');
      assert.equal(deltas.length, 120);
      assert.equal(deltas[119]!.lastSeq, seq - 1);
    } finally {
      ac.abort();
      tr.close();
    }
  });

  it('14. SharedWorker silent termination auto-recovers via Web Lock preserving cursor and never respawns on close', async () => {
    const held = new Map<string, Array<{ signal?: AbortSignal; run: () => Promise<void> }>>();
    const drain = (name: string): void => {
      const q = held.get(name);
      while (q?.length && q[0]!.signal?.aborted) q.shift();
      if (!q?.length) { held.delete(name); return; }
      const head = q[0]!;
      void Promise.resolve().then(head.run).finally(() => { q.shift(); drain(name); });
    };
    const fakeLocks = {
      request(name: string, optsOrFn: { signal?: AbortSignal } | (() => unknown), maybeFn?: () => unknown): Promise<void> {
        const fn = (typeof optsOrFn === 'function' ? optsOrFn : maybeFn)!;
        const signal = typeof optsOrFn === 'function' ? undefined : optsOrFn.signal;
        if (signal?.aborted) return Promise.reject(Object.assign(new Error('Aborted'), { name: 'AbortError' }));
        return new Promise<void>((res, rej) => {
          const entry = { signal, run: async () => { try { await fn(); res(); } catch (e) { rej(e); } } };
          signal?.addEventListener('abort', () => rej(Object.assign(new Error('Aborted'), { name: 'AbortError' })), { once: true });
          const q = held.get(name);
          if (q) q.push(entry); else { held.set(name, [entry]); drain(name); }
        });
      },
    };
    const nav = globalThis.navigator as unknown as Record<string, unknown>;
    const prevLocks = Object.getOwnPropertyDescriptor(nav, 'locks');
    Object.defineProperty(nav, 'locks', { value: fakeLocks, configurable: true });

    const hubs: ReturnType<typeof createSseMuxHub>[] = [];
    const streams: FakeEventSource[] = [];
    const events: InboundSyncEvent[] = [];
    const subAc = new AbortController();
    const tr = createStoreTransport({
      fetch: async () => new Response(JSON.stringify({ auth_required: true, authenticated: true }), { status: 200 }),
      createSharedWorker: () => {
        const hub = createSseMuxHub({
          createEventSource: (u) => { const es = new FakeEventSource(u); streams.push(es); return es; },
          probeAuth: async () => false,
        });
        hubs.push(hub);
        const pair = makeMuxPortPair();
        hub.attachPort(pair.worker);
        const clientPort = {
          onmessage: null as ((ev: MessageEvent) => void) | null,
          postMessage(m: unknown) { pair.client.send(m as SseClientMsg); },
          start() {},
          close() {},
        };
        const origPost = pair.worker.postMessage.bind(pair.worker);
        pair.worker.postMessage = (m: SseWorkerMsg) => { origPost(m); clientPort.onmessage?.({ data: m } as MessageEvent); };
        return { port: clientPort, onerror: null };
      },
    });
    try {
      tr.connect({ storeId: 'default', storeUid: 'uid-1', sinceSeq: 10, schemaVersion: 2 }, (ev) => events.push(ev), subAc.signal);
      assert.equal(hubs.length, 1);
      streams[0]!.open();
      streams[0]!.emit('hello', { store_id: 'default', store_uid: 'uid-1', schema_version: 2, head_seq: 10, events_floor_seq: 0 });
      streams[0]!.emit('store_event', { store_id: 'default', seq: 11, kind: 'custom.ping', actor: 'a', target: 't', payload: {}, created_at: 1 });
      await new Promise((r) => setTimeout(r, 15));

      // Simulate browser terminating the SharedWorker silently (no `w.onerror`, lock released).
      hubs[0]!.dispose();
      await new Promise((r) => setTimeout(r, 15));
      assert.equal(hubs.length, 2, 'tab must automatically spawn a replacement SharedWorker');
      assert.match(streams[1]!.url, /cursors=default\.uid-1\.11(%40|@)2/, 'resubscribe must resume from latest cursor');
      streams[1]!.open();
      assert.equal(events.filter((e) => e.kind === 'status' && e.state === 'live').length, 2);

      // Normal close must abort lock waiter and never spawn a third SharedWorker.
      tr.close();
      hubs[1]!.dispose();
      await new Promise((r) => setTimeout(r, 15));
      assert.equal(hubs.length, 2);
    } finally {
      subAc.abort();
      tr.close();
      for (const h of hubs) h.dispose();
      if (prevLocks) Object.defineProperty(nav, 'locks', prevLocks);
      else delete nav['locks'];
    }
  });

  it('15. resumes half-open SSE on visibilitychange drift / stale hide / online / non-persisted pageshow, handles untyped edge.deleted, and avoids mid-replay SharedWorker cursor_ahead', async () => {
    const winTarget = new EventTarget();
    const docTarget = Object.assign(new EventTarget(), { visibilityState: 'visible' as 'visible' | 'hidden' });
    const g = globalThis as unknown as Record<string, unknown>;
    const prevAdd = Object.getOwnPropertyDescriptor(g, 'addEventListener');
    const prevRem = Object.getOwnPropertyDescriptor(g, 'removeEventListener');
    const prevDoc = Object.getOwnPropertyDescriptor(g, 'document');
    Object.defineProperty(g, 'addEventListener', { value: winTarget.addEventListener.bind(winTarget), configurable: true });
    Object.defineProperty(g, 'removeEventListener', { value: winTarget.removeEventListener.bind(winTarget), configurable: true });
    Object.defineProperty(g, 'document', { value: docTarget, configurable: true });

    const origNow = Date.now;
    let nowMs = 1_700_000_000_000;
    Date.now = () => nowMs;

    const streams: FakeEventSource[] = [];
    const events: InboundSyncEvent[] = [];
    let serverHead = 5;
    let serverUid = 'uid-1';
    const ac = new AbortController();
    const tr = createStoreTransport({
      useSharedWorker: false,
      createEventSource: (u) => { const es = new FakeEventSource(u); streams.push(es); return es; },
      probeAuth: async () => false,
      fetch: async (_url, init) => {
        const body = init?.body ? JSON.parse(String(init.body)) : null;
        if (body === 'SyncMeta') {
          return new Response(JSON.stringify({ SyncMeta: { store_uid: serverUid, schema_version: 1, head_seq: serverHead, events_floor_seq: 0 } }), {
            status: 200,
            headers: { 'x-imp-store-seq': String(serverHead), 'x-imp-store-uid': serverUid, 'x-imp-store-schema-version': '1' },
          });
        }
        return new Response('{}', { status: 200 });
      },
    });
    try {
      tr.connect({ storeId: 'default', storeUid: 'uid-1', sinceSeq: 5, schemaVersion: 1 }, (ev) => events.push(ev), ac.signal);
      assert.equal(streams.length, 1);
      streams[0]!.open();
      streams[0]!.emit('hello', { store_id: 'default', store_uid: 'uid-1', schema_version: 1, head_seq: 5, events_floor_seq: 0 });

      // Untyped edge.deleted (backend omits `kind` when empty) must emit `edgeKind: ''`, not undefined.
      streams[0]!.emit('store_event', { store_id: 'default', seq: 6, kind: 'edge.deleted', actor: 'human:a', target: 'agent:w1', payload: { src: 'n1', dst: 'agent:w1' }, created_at: 10 });
      serverHead = 6;
      await sleep(15);
      const delEv = events.find((e): e is Extract<InboundSyncEvent, { kind: 'delta' }> => e.kind === 'delta' && e.lastSeq === 6);
      assert.deepEqual(delEv?.ops, [{ kind: 'delete_edge', src: 'n1', dst: 'agent:w1', edgeKind: '' }]);

      // Brief hide (<10s) with NO drift keeps the live stream open.
      docTarget.visibilityState = 'hidden';
      docTarget.dispatchEvent(new Event('visibilitychange'));
      nowMs += 2_000;
      docTarget.visibilityState = 'visible';
      docTarget.dispatchEvent(new Event('visibilitychange'));
      await sleep(15);
      assert.equal(streams.length, 1, 'no-drift brief resume must not churn healthy SSE');

      // Brief hide (<10s) WITH server drift on a silently half-open stream force-reopens from seq 6.
      serverHead = 8;
      docTarget.visibilityState = 'hidden';
      docTarget.dispatchEvent(new Event('visibilitychange'));
      nowMs += 1_000;
      docTarget.visibilityState = 'visible';
      docTarget.dispatchEvent(new Event('visibilitychange'));
      await sleep(15);
      assert.equal(streams.length, 2, 'drifted half-open SSE must force-reopen');
      assert.equal(streams[0]!.closed, true);
      assert.ok(decodeURIComponent(streams[1]!.url).includes('cursors=default.uid-1.6@1'));
      streams[1]!.open();
      streams[1]!.emit('store_event', { store_id: 'default', seq: 7, kind: 'custom.a', actor: 'a', target: 't', payload: {}, created_at: 11 });
      streams[1]!.emit('store_event', { store_id: 'default', seq: 8, kind: 'custom.b', actor: 'a', target: 't', payload: {}, created_at: 12 });
      await sleep(15);

      // Long hide (>=10s) force-reopens immediately even without seq drift (replaces dead mobile socket).
      docTarget.visibilityState = 'hidden';
      docTarget.dispatchEvent(new Event('visibilitychange'));
      nowMs += 12_000;
      docTarget.visibilityState = 'visible';
      docTarget.dispatchEvent(new Event('visibilitychange'));
      assert.equal(streams.length, 3, 'stale background resume must force-reopen');
      assert.ok(decodeURIComponent(streams[2]!.url).includes('cursors=default.uid-1.8@1'));
      streams[2]!.open();

      // `online` while stream appears live force-reopens from seq 8.
      winTarget.dispatchEvent(new Event('online'));
      assert.equal(streams.length, 4);
      streams[3]!.open();

      // `pagehide` closes bridge; `pageshow` with `persisted: false` must still restore subscription.
      winTarget.dispatchEvent(new Event('pagehide'));
      assert.equal(streams[3]!.closed, true);
      winTarget.dispatchEvent(Object.assign(new Event('pageshow'), { persisted: false }));
      assert.equal(streams.length, 5);
      assert.ok(decodeURIComponent(streams[4]!.url).includes('cursors=default.uid-1.8@1'));

      // SharedWorker: tab-2 subscribing at seq=10 while tab-1's hub is mid-replay (sinceSeq=5, hello.headSeq=10)
      // must NOT receive a spurious cursor_ahead resync, and `retry { force: true }` reopens a live upstream.
      const muxStreams: FakeEventSource[] = [];
      const hub = createSseMuxHub({
        heartbeatMs: 0,
        createEventSource: (u) => { const es = new FakeEventSource(u); muxStreams.push(es); return es; },
        probeAuth: async () => false,
      });
      const p1 = makeMuxPortPair(), p2 = makeMuxPortPair();
      hub.attachPort(p1.worker);
      hub.attachPort(p2.worker);
      p1.client.send({ type: 'subscribe', tabId: 't1', cursors: [{ storeId: 'default', storeUid: 'uid-1', sinceSeq: 5, schemaVersion: 1 }] });
      muxStreams[0]!.open();
      muxStreams[0]!.emit('hello', { store_id: 'default', store_uid: 'uid-1', schema_version: 1, head_seq: 10, events_floor_seq: 0 });
      p2.client.send({ type: 'subscribe', tabId: 't2', cursors: [{ storeId: 'default', storeUid: 'uid-1', sinceSeq: 10, schemaVersion: 1 }] });
      assert.equal(p2.client.msgs.some((m) => m.type === 'resync'), false, 'mid-replay joiner at headSeq must not get cursor_ahead');
      muxStreams[0]!.emit('store_event', { store_id: 'default', seq: 6, kind: 'custom.r', actor: 'a', target: 't', payload: {}, created_at: 1 });
      muxStreams[0]!.emit('store_event', { store_id: 'default', seq: 11, kind: 'custom.n', actor: 'a', target: 't', payload: {}, created_at: 2 });
      assert.deepEqual(p1.client.msgs.filter((m): m is Extract<SseWorkerMsg, { type: 'event' }> => m.type === 'event').map((m) => m.event.seq), [6, 11]);
      assert.deepEqual(p2.client.msgs.filter((m): m is Extract<SseWorkerMsg, { type: 'event' }> => m.type === 'event').map((m) => m.event.seq), [11]);
      p1.client.send({ type: 'retry' });
      assert.equal(muxStreams.length, 1);
      p1.client.send({ type: 'retry', force: true });
      assert.equal(muxStreams.length, 2);
      assert.ok(decodeURIComponent(muxStreams[1]!.url).includes('cursors=default.uid-1.11@1'));
      hub.dispose();
    } finally {
      serverUid = 'uid-1';
      ac.abort();
      tr.close();
      Date.now = origNow;
      if (prevAdd) Object.defineProperty(g, 'addEventListener', prevAdd); else delete g['addEventListener'];
      if (prevRem) Object.defineProperty(g, 'removeEventListener', prevRem); else delete g['removeEventListener'];
      if (prevDoc) Object.defineProperty(g, 'document', prevDoc); else delete g['document'];
    }
  });

  it('task-47: StoreTransport surfaces hasMore=true (nextCursor=null, totalExact=null) when StoreRead::Nodes hits the 100/500 server cap', async () => {
    let nextCount = 0;
    const tr = createStoreTransport({
      useSharedWorker: false,
      fetch: async () => {
        const nodes = Array.from({ length: nextCount }, (_, i) => makeNode(`m-${i}`, 1, { body: `msg ${i}` }));
        return new Response(JSON.stringify({ Nodes: nodes }), {
          status: 200,
          headers: { 'content-type': 'application/json', 'x-imp-store-seq': '10' },
        });
      },
    });
    const ac = new AbortController();
    try {
      nextCount = 99;
      const r99 = await tr.read('default', { kind: 'nodes', anyTags: ['message', 'post'] }, ac.signal);
      assert.equal(r99.kind, 'nodes');
      assert.equal(r99.hasMore, false);
      assert.equal(r99.totalExact, 99);
      assert.equal(r99.nextCursor, null);

      nextCount = 100;
      const r100 = await tr.read('default', { kind: 'nodes', anyTags: ['message', 'post'] }, ac.signal);
      assert.equal(r100.kind, 'nodes');
      assert.equal(r100.hasMore, true);
      assert.equal(r100.totalExact, null);
      assert.equal(r100.nextCursor, null);

      nextCount = 500;
      const r500 = await tr.read('default', { kind: 'nodes', tags: ['message'], limit: 500 }, ac.signal);
      assert.equal(r500.kind, 'nodes');
      assert.equal(r500.hasMore, true);
      assert.equal(r500.totalExact, null);
      assert.equal(r500.nextCursor, null);

      nextCount = 120;
      const r120 = await tr.read('default', { kind: 'nodes', tags: ['message'], limit: 200 }, ac.signal);
      assert.equal(r120.kind, 'nodes');
      assert.equal(r120.hasMore, false);
      assert.equal(r120.totalExact, 120);
    } finally {
      ac.abort();
      tr.close();
    }
  });

  it('forwards trace_delta and trace_reset events only to ports holding matching trace_subscribe leases', () => {
    const streams: FakeEventSource[] = [];
    const hub = createSseMuxHub({
      heartbeatMs: 0,
      createEventSource: (u) => { const es = new FakeEventSource(u); streams.push(es); return es; },
      probeAuth: async () => false,
    });
    const sub = makeMuxPortPair();
    const other = makeMuxPortPair();
    const idle = makeMuxPortPair();
    hub.attachPort(sub.worker);
    hub.attachPort(other.worker);
    hub.attachPort(idle.worker);
    const cursor = [{ storeId: 'default', storeUid: 'u1', sinceSeq: 1, schemaVersion: 1 }];
    sub.client.send({ type: 'subscribe', tabId: 't-sub', cursors: cursor });
    other.client.send({ type: 'subscribe', tabId: 't-other', cursors: cursor });
    assert.equal(streams.length, 1);
    assert.equal(new URL(streams[0]!.url, 'http://x').searchParams.get('traces'), null);
    streams[0]!.open();
    const thought = {
      seq: 12, agent_id: 'lead-f-99', turn: 2, step: 1, kind: 'model.thought', created_at: 1000,
      payload: { text: 'Inspecting reply root' },
    };
    const toolCall = {
      seq: 13, agent_id: 'lead-f-99', turn: 2, step: 1, kind: 'tool.call', created_at: 1010,
      payload: { id: 'c1', name: 'read_file' },
    };
    const otherDelta = {
      seq: 14, agent_id: 'worker2', turn: 1, step: 1, kind: 'tool.call', created_at: 1020,
      payload: { id: 'c2', name: 'edit_file' },
    };
    // Unsubscribed default: unsolicited trace frames are suppressed.
    streams[0]!.emit('trace_delta', thought);
    assert.equal(sub.client.msgs.some((m) => m.type === 'trace'), false);

    // Tab A holds ref-count 2 on agent:lead-f-99; Tab B holds ref-count 1 on agent:worker2.
    sub.client.send({ type: 'trace_subscribe', tabId: 't-sub', scopes: ['agent:lead-f-99'] });
    sub.client.send({ type: 'trace_subscribe', tabId: 't-sub', scopes: ['lead-f-99'] });
    assert.equal(streams.length, 2);
    assert.equal(new URL(streams[1]!.url, 'http://x').searchParams.get('traces'), '1');
    assert.equal(new URL(streams[1]!.url, 'http://x').searchParams.get('trace_scopes'), 'agent:lead-f-99');
    other.client.send({ type: 'trace_subscribe', tabId: 't-other', scopes: ['agent:worker2'] });
    assert.equal(streams.length, 3);
    assert.equal(new URL(streams[2]!.url, 'http://x').searchParams.get('trace_scopes'), 'agent:lead-f-99,agent:worker2');
    streams[2]!.open();
    streams[2]!.emit('trace_delta', thought);
    streams[2]!.emit('trace_delta', toolCall);
    streams[2]!.emit('trace_delta', otherDelta);
    streams[2]!.emit('trace_reset', {});

    const subTraces = sub.client.msgs.filter((m): m is Extract<SseWorkerMsg, { type: 'trace' }> => m.type === 'trace').map((m) => m.payload);
    const otherTraces = other.client.msgs.filter((m): m is Extract<SseWorkerMsg, { type: 'trace' }> => m.type === 'trace').map((m) => m.payload);
    assert.deepEqual(subTraces, [thought, toolCall, null]);
    assert.deepEqual(otherTraces, [otherDelta, null]);
    assert.equal(idle.client.msgs.some((m) => m.type === 'trace'), false);

    // First decrement on ref-count 2 keeps Tab A subscribed without upstream churn.
    sub.client.send({ type: 'trace_unsubscribe', tabId: 't-sub', scopes: ['agent:lead-f-99'] });
    assert.equal(streams.length, 3);

    // Tab A closes without explicit second trace_unsubscribe: Tab B's worker2 lease stays live, lead-f-99 drops.
    sub.client.send({ type: 'close', tabId: 't-sub' });
    assert.equal(streams.length, 4);
    assert.equal(new URL(streams[3]!.url, 'http://x').searchParams.get('traces'), '1');
    assert.equal(new URL(streams[3]!.url, 'http://x').searchParams.get('trace_scopes'), 'agent:worker2');
    streams[3]!.open();
    const otherDelta2 = { ...otherDelta, seq: 15 };
    streams[3]!.emit('trace_delta', thought);
    streams[3]!.emit('trace_delta', otherDelta2);
    const otherAfter = other.client.msgs.filter((m): m is Extract<SseWorkerMsg, { type: 'trace' }> => m.type === 'trace').map((m) => m.payload);
    assert.deepEqual(otherAfter, [otherDelta, null, otherDelta2]);

    // Last trace lease drops -> upstream reopens with traces omitted (server default traces=0).
    other.client.send({ type: 'trace_unsubscribe', tabId: 't-other', scopes: ['agent:worker2'] });
    assert.equal(streams.length, 5);
    assert.equal(new URL(streams[4]!.url, 'http://x').searchParams.get('traces'), null);
    assert.equal(new URL(streams[4]!.url, 'http://x').searchParams.get('trace_scopes'), null);
    hub.dispose();
  });

  it('reaps crashed tab trace_subscribe leases on heartbeat timeout and forwards chrome_summary extras', async () => {
    const streams: FakeEventSource[] = [];
    const hub = createSseMuxHub({
      heartbeatMs: 15,
      chromeSummary: true,
      createEventSource: (u) => { const es = new FakeEventSource(u); streams.push(es); return es; },
      probeAuth: async () => false,
    });
    const survivor = makeMuxPortPair();
    const crashed = makeMuxPortPair();
    crashed.client.autoPong = false;
    hub.attachPort(survivor.worker);
    hub.attachPort(crashed.worker);
    const cursor = [{ storeId: 'default', storeUid: 'u1', sinceSeq: 1, schemaVersion: 1 }];
    survivor.client.send({ type: 'subscribe', tabId: 't-live', cursors: cursor });
    crashed.client.send({ type: 'subscribe', tabId: 't-crash', cursors: cursor });
    crashed.client.send({ type: 'trace_subscribe', tabId: 't-crash', scopes: ['session:s-42'] });
    assert.equal(new URL(streams.at(-1)!.url, 'http://x').searchParams.get('trace_scopes'), 'session:s-42');

    // Crashed tab stops answering pings -> after 2 heartbeat ticks, hub reaps port & downgrades traces=0.
    await new Promise((r) => setTimeout(r, 75));
    assert.equal(hub.clientCount, 1);
    const lastUrl = new URL(streams.at(-1)!.url, 'http://x');
    assert.equal(lastUrl.searchParams.get('traces'), null);
    assert.equal(lastUrl.searchParams.get('trace_scopes'), null);
    assert.equal(lastUrl.searchParams.get('chrome_summary'), '1');

    // chrome_summary forwards M0.2 extras cleanly while preserving core counters.
    streams.at(-1)!.open();
    streams.at(-1)!.emit('chrome_summary', {
      seq: 9,
      store_id: 'default',
      waiting_count: 2,
      waiting_for_me_count: 1,
      open_approvals: 1,
      active_tasks: 3,
      tasks: { count: 3, cap: 99, tone: 'accent' },
      quota_top: { pct: 82, window: '5h', health: 'warn' },
      agents_counts: { working: 2, idle: 3, online: 5 },
      diff_attention: 1,
    });
    const sumMsg = survivor.client.msgs.find((m): m is Extract<SseWorkerMsg, { type: 'chrome_summary' }> => m.type === 'chrome_summary');
    assert.ok(sumMsg);
    assert.deepEqual(sumMsg.summary.extras, {
      quota_top: { pct: 82, window: '5h', health: 'warn' },
      agents_counts: { working: 2, idle: 3, online: 5 },
      diff_attention: 1,
    });
    hub.dispose();
  });

  it('manages StoreTransport.subscribeTraces ref-counting, AbortSignal cleanup, and reopen replay', () => {
    const streams: FakeEventSource[] = [];
    const seen: (Record<string, unknown> | null)[] = [];
    const tr = createStoreTransport({
      useSharedWorker: false,
      createEventSource: (u) => { const es = new FakeEventSource(u); streams.push(es); return es; },
      probeAuth: async () => false,
      onTrace: (p) => seen.push(p),
    });
    const connAc = new AbortController();
    tr.connect({ storeId: 'default', storeUid: 'u1', sinceSeq: 1, schemaVersion: 1 }, () => {}, connAc.signal);
    assert.equal(new URL(streams.at(-1)!.url, 'http://x').searchParams.get('traces'), null);

    const viewAc = new AbortController();
    const unsub1 = tr.subscribeTraces(['agent:w1'], viewAc.signal);
    const unsub2 = tr.subscribeTraces(['agent:w1', 'session:s9']);
    assert.equal(new URL(streams.at(-1)!.url, 'http://x').searchParams.get('trace_scopes'), 'agent:w1,session:s9');
    streams.at(-1)!.open();
    streams.at(-1)!.emit('trace_delta', { seq: 1, agent_id: 'w1', kind: 'tool.call' });
    streams.at(-1)!.emit('trace_delta', { seq: 2, agent_id: 'w9', session_id: 's9', kind: 'tool.call' });
    streams.at(-1)!.emit('trace_delta', { seq: 3, agent_id: 'unwatched', kind: 'tool.call' });
    assert.equal(seen.length, 2);

    // Pause + reopen replays active trace scopes automatically.
    tr.pause();
    tr.reopen();
    assert.equal(new URL(streams.at(-1)!.url, 'http://x').searchParams.get('trace_scopes'), 'agent:w1,session:s9');

    // Aborting viewAc drops one ref on agent:w1 (kept alive by unsub2); calling unsub1 again is idempotent.
    viewAc.abort();
    unsub1();
    assert.equal(new URL(streams.at(-1)!.url, 'http://x').searchParams.get('trace_scopes'), 'agent:w1,session:s9');

    // Dropping unsub2 clears remaining scopes and returns upstream to traces=0.
    unsub2();
    assert.equal(new URL(streams.at(-1)!.url, 'http://x').searchParams.get('traces'), null);
    connAc.abort();
    tr.close();
  });

  it('Offline M1: imp-ui-v2 8-store schema, quota cascade, purgeInstance isolation, CRC32 fast-boot + Phase-2 fence, schemaVersion>1 & SSE cursor catch-up', async () => {
    const { createState } = await import('../core/dist/state.js');
    const { createQueue } = await import('../core/dist/queue.js');
    const fake = makeFakeIdb();
    const mkMemStorage = () => {
      const m = new Map<string, string>();
      return {
        get length() { return m.size; },
        key: (i: number) => [...m.keys()][i] ?? null,
        getItem: (k: string) => m.get(k) ?? null,
        setItem: (k: string, v: string) => { m.set(k, String(v)); },
        removeItem: (k: string) => { m.delete(k); },
        clear: () => { m.clear(); },
      } as Storage;
    };
    const ls = mkMemStorage(), ss = mkMemStorage();
    const stA = createIdbStorage({ instanceId: 'inst_a', principalHash: 'ph1', storeId: 'default', indexedDB: fake.factory });
    const stB = createIdbStorage({ instanceId: 'inst_b', principalHash: 'ph1', storeId: 'default', indexedDB: fake.factory });
    assert.equal(stA.dbName, 'imp-ui-v2:inst_a:ph1:default');
    const dbA = await stA.open();
    assert.ok(dbA);
    for (const sn of ['meta', 'local', 'boot_snapshot', 'outbox', 'records', 'pages', 'blobs', 'drafts']) {
      assert.equal(dbA.objectStoreNames.contains(sn), true, `missing store ${sn}`);
    }

    // Seed schemaVersion=3 checkpoint + view-scoped boot_snapshot (chat omits task-1 so Phase-2 fills it).
    const meta3: PersistedMeta = { storeId: 'default', storeUid: 'uid-3', schemaVersion: 3, lastSeq: 10, lastTxSeq: 10, updatedAt: 5000, lastSyncedAt: 4900 };
    const chatNode = makeNode('msg-1', 100);
    const taskNode = makeNode('task-1', 200);
    const delNode = makeNode('msg-del', 150);
    await stA.saveCheckpoint({ meta: meta3, nodes: [chatNode, taskNode, delNode], rows: [], edges: [] });
    await stA.saveBootSnapshot({ viewId: 'chat', meta: meta3, nodes: [chatNode], rows: [], edges: [] });
    await stB.saveCheckpoint({ meta: { ...meta3, storeUid: 'uid-b' }, nodes: [makeNode('b-1', 1)], rows: [], edges: [] });

    // Phase-1 boots from CRC32 snapshot, fences saveCheckpoint until Phase-2 finishes, adopts schemaVersion=3,
    // stays offline with stale-offline (no blanking), then catches up from sinceSeq=10 on reconnect without resurrecting deleted nodes.
    let releaseP2!: () => void;
    const p2Gate = new Promise<void>((r) => { releaseP2 = r; });
    let p2Loaded = false;
    let cpSaves = 0;
    const wrapped = {
      load: async (viewId?: string) => {
        if (viewId) return stA.load(viewId);
        await p2Gate;
        const full = await stA.load();
        p2Loaded = true;
        return full;
      },
      saveCheckpoint: async (cp: Parameters<typeof stA.saveCheckpoint>[0]) => { cpSaves++; return stA.saveCheckpoint(cp); },
      saveOutbox: stA.saveOutbox.bind(stA),
      saveLocal: stA.saveLocal.bind(stA),
      clearRemoteCache: stA.clearRemoteCache.bind(stA),
      purge: stA.purge.bind(stA),
      close: stA.close.bind(stA),
    };
    const seenCursors: Array<{ sinceSeq: number; schemaVersion?: number | null; storeUid?: string | null }> = [];
    let emit!: (ev: Record<string, unknown>) => void;
    let failReads = true;
    const queue = createQueue();
    const state = createState({
      storeId: 'default',
      viewId: 'chat',
      storage: wrapped,
      queue,
      channelFactory: null,
      url: null,
      checkpointDebounceMs: 10,
      transport: {
        connect(cur, onEv) {
          seenCursors.push({ sinceSeq: cur.sinceSeq, schemaVersion: cur.schemaVersion, storeUid: cur.storeUid });
          emit = onEv as unknown as (ev: Record<string, unknown>) => void;
          onEv({ kind: 'status', state: 'offline', silent: false });
        },
        read: async () => {
          if (failReads) throw new TypeError('offline');
          return { kind: 'nodes', asOfSeq: 50, hasMore: false, nextCursor: null, totalExact: 1, items: [makeNode('fresh-50', 500)] };
        },
        commit: async () => ({ ok: true, headSeq: 12, deduped: false }),
      },
    });
    await state.ready;
    const ac = new AbortController();
    const qAll = state.query({ kind: 'nodes' }, { signal: ac.signal });
    const qEmpty = state.query({ kind: 'nodes', tags: ['never-seen'] }, { signal: ac.signal });
    assert.deepEqual(qAll.value.items.map((n) => n.id), ['msg-1']);
    assert.equal(qAll.value.completeness, 'stale-offline');
    assert.equal(qEmpty.value.completeness, 'stale-offline');
    assert.equal(state.sync.value.lastSyncedAt, 4900);
    assert.deepEqual(seenCursors[0], { sinceSeq: 10, schemaVersion: 3, storeUid: 'uid-3' });

    // Reconnect and apply incremental SSE delta (seq 11) before Phase-2 completes: checkpoint stays fenced!
    emit({ kind: 'hello', storeId: 'default', storeUid: 'uid-3', schemaVersion: 3, headSeq: 11, lastTxSeq: 11 });
    emit({ kind: 'delta', txSeq: 11, lastSeq: 11, ops: [
      { kind: 'put_node', node: makeNode('msg-2', 300) },
      { kind: 'delete_node', id: 'msg-del' },
    ] });
    await sleep(30);
    await state.flushCheckpoint();
    assert.equal(cpSaves, 0, 'checkpoint must stay fenced until Phase-2 full records load finishes');

    // Release Phase-2: task-1 fills in, msg-2 stays, deleted msg-del does NOT resurrect, and checkpoint flushes.
    releaseP2();
    for (let i = 0; i < 30 && !p2Loaded; i++) await sleep(20);
    await sleep(30);
    await state.flushCheckpoint();
    assert.deepEqual(qAll.value.items.map((n) => n.id).sort(), ['msg-1', 'msg-2', 'task-1']);
    assert.ok(cpSaves >= 1, 'checkpoint flushes once Phase-2 completes');

    // Cursor gap resync with failed read keeps cached data intact; succeeded read swaps cleanly.
    emit({ kind: 'resync', reason: 'gap_exceeded', storeUid: 'uid-3', headSeq: 50, lastTxSeq: 50 });
    await sleep(20);
    assert.deepEqual(qAll.value.items.map((n) => n.id).sort(), ['msg-1', 'msg-2', 'task-1']);
    failReads = false;
    emit({ kind: 'resync', reason: 'gap_exceeded', storeUid: 'uid-3', headSeq: 50, lastTxSeq: 50 });
    await sleep(20);
    assert.deepEqual(qAll.value.items.map((n) => n.id), ['fresh-50']);
    ac.abort();
    state.dispose();
    queue.dispose();

    // Corrupt boot_snapshot is discarded and falls back cleanly to records.
    const stCorrupt = createIdbStorage({ instanceId: 'inst_a', principalHash: 'ph1', storeId: 'default', indexedDB: fake.factory });
    await stCorrupt.saveCheckpoint({ meta: meta3, nodes: [chatNode, taskNode], rows: [], edges: [] });
    await stCorrupt.runWrite((d) => new Promise((ok) => {
      const tx = d.transaction('boot_snapshot', 'readwrite');
      tx.objectStore('boot_snapshot').put({ viewId: 'chat', b: new Uint8Array(16).fill(7), touchedAt: 1 });
      tx.oncomplete = () => ok();
    }));
    const fb = await stCorrupt.load('chat');
    assert.equal(fb.fromBootSnapshot, undefined);
    assert.equal(fb.nodes.length, 2);

    // Quota cascade preserves outbox, drafts, local, pinned blobs, and pinned pages while clearing unpinned caches.
    const qf = makeFakeIdb({ failStores: new Set(['local']), failRemaining: 4 });
    const stQ = createIdbStorage({ instanceId: 'inst_q', principalHash: 'ph1', storeId: 'default', indexedDB: qf.factory });
    await stQ.saveOutbox([makeOutbox('op-keep', 'n-pin')]);
    await stQ.runWrite((d) => new Promise((ok) => {
      const tx = d.transaction(['blobs', 'pages', 'drafts'], 'readwrite');
      tx.objectStore('blobs').put({ id: 'b-unpin', pinned: 0, touchedAt: 1 });
      tx.objectStore('blobs').put({ id: 'b-pin', pinned: 1, touchedAt: 1 });
      tx.objectStore('pages').put({ key: 'feed:ch:main:l75:chead', kind: 'feed', pinned: 0, touchedAt: 1 });
      tx.objectStore('pages').put({ key: 'snap:mvp_plugins', kind: 'snap', pinned: 1, touchedAt: 1 });
      tx.objectStore('drafts').put({ key: 'main', text: 'keep me' });
      tx.oncomplete = () => ok();
    }));
    await stQ.saveLocal('pref', 'ok');
    assert.equal(stQ.degraded, false);
    const dq = (await stQ.open())!;
    const readAll = (sn: string) => new Promise<Array<Record<string, unknown>>>((ok) => {
      const r = dq.transaction(sn, 'readonly').objectStore(sn).getAll();
      r.onsuccess = () => ok(r.result as Array<Record<string, unknown>>);
    });
    assert.deepEqual((await readAll('blobs')).map((x) => x['id']), ['b-pin']);
    assert.deepEqual((await readAll('pages')).map((x) => x['key']), ['snap:mvp_plugins']);
    assert.deepEqual((await readAll('drafts')).map((x) => x['key']), ['main']);
    assert.equal((await readAll('outbox')).length, 1);
    assert.equal((await readAll('local')).length, 1);
    stQ.close();

    // purgeInstance('inst_a') wipes only inst_a DBs & scoped LS/SS keys, leaving inst_b intact.
    ls.setItem('imp.wb.v2:inst_a:session', '{}');
    ls.setItem('imp.wb.v2:inst_b:session', '{"keep":1}');
    ls.setItem('imp:theme:inst_a', 'dark');
    ls.setItem('imp:theme:inst_b', 'light');
    ss.setItem('imp.wb.v2:inst_a:lastAutoReloadBuildId', 'v1');
    ss.setItem('imp.wb.v2:inst_b:lastAutoReloadBuildId', 'v2');
    ss.setItem('unrelated', 'stay');
    await purgeInstance('inst_a', { indexedDB: fake.factory, localStorage: ls, sessionStorage: ss });
    assert.equal(ls.getItem('imp.wb.v2:inst_a:session'), null);
    assert.equal(ls.getItem('imp:theme:inst_a'), null);
    assert.equal(ss.getItem('imp.wb.v2:inst_a:lastAutoReloadBuildId'), null);
    assert.equal(ls.getItem('imp.wb.v2:inst_b:session'), '{"keep":1}');
    assert.equal(ls.getItem('imp:theme:inst_b'), 'light');
    assert.equal(ss.getItem('imp.wb.v2:inst_b:lastAutoReloadBuildId'), 'v2');
    assert.equal(ss.getItem('unrelated'), 'stay');
    assert.equal((await stB.load()).nodes.length, 1);
    assert.deepEqual((await fake.factory.databases()).map((d) => d.name), ['imp-ui-v2:inst_b:ph1:default']);
    stCorrupt.close();
    stB.close();
  });
});

describe('Offline M2.1: causal outbox, non-stealing leader lock, probeOp & loopback SSE', () => {
  const SIX_DAYS_MS = 6 * 24 * 60 * 60 * 1_000; // 518_400_000
  type StateMod = typeof import('../core/state.ts');
  type StateTr = import('../core/state.ts').SyncTransport;
  type TabCh = import('../core/state.ts').TabChannel;
  const loadState = (): Promise<StateMod> => import('../core/dist/state.js') as Promise<StateMod>;
  const waitFor = async (pred: () => boolean, ms = 2_000): Promise<void> => {
    const end = Date.now() + ms;
    while (!pred()) {
      if (Date.now() >= end) throw new Error('waitFor timed out');
      await sleep(5);
    }
  };
  const makeBus = () => {
    const rooms = new Map<string, Set<TabCh>>();
    const names: string[] = [];
    const msgs: Array<{ name: string; data: unknown }> = [];
    const factory = (name: string): TabCh => {
      names.push(name);
      const set = rooms.get(name) ?? rooms.set(name, new Set()).get(name)!;
      const ch: TabCh = {
        onmessage: null,
        postMessage(data) {
          const copy = structuredClone(data);
          msgs.push({ name, data: copy });
          queueMicrotask(() => { for (const p of [...set]) if (p !== ch) p.onmessage?.({ data: structuredClone(copy) }); });
        },
        close() { set.delete(ch); ch.onmessage = null; },
      };
      set.add(ch);
      return ch;
    };
    return { factory, names, msgs };
  };
  const makeFakeWebLocks = () => {
    const held = new Set<string>();
    const requests: Array<{ name: string; ifAvailable?: boolean; granted: boolean }> = [];
    const locks = {
      request(name: string, opts: LockOptions, cb: (l: Lock | null) => Promise<unknown>) {
        if (opts.ifAvailable) {
          if (held.has(name)) {
            requests.push({ name, ifAvailable: true, granted: false });
            return Promise.resolve().then(() => cb(null));
          }
          held.add(name);
          requests.push({ name, ifAvailable: true, granted: true });
          return Promise.resolve().then(() => cb({ name, mode: 'exclusive' } as Lock)).finally(() => { held.delete(name); });
        }
        if (held.has(name)) {
          requests.push({ name, ifAvailable: false, granted: false });
          return Promise.reject(Object.assign(new Error('timeout'), { name: 'TimeoutError' }));
        }
        held.add(name);
        requests.push({ name, ifAvailable: false, granted: true });
        return Promise.resolve().then(() => cb({ name, mode: 'exclusive' } as Lock)).finally(() => { held.delete(name); });
      },
    } as unknown as LockManager;
    return { locks, held, requests };
  };
  const seedBlob = async (
    idb: ReturnType<typeof createIdbStorage>,
    id: string,
    pinRefs: string[] = [],
    state: 'staged' | 'cached' = 'staged',
  ) => {
    await idb.runWrite((d) => new Promise((ok, no) => {
      const tx = d.transaction('blobs', 'readwrite');
      tx.objectStore('blobs').put({
        id, mime: 'image/png', filename: `${id}.png`, size: 4,
        data: new Blob(['ping'], { type: 'image/png' }),
        state, pinned: pinRefs.length ? 1 : 0, pinRefs, createdAt: 1, touchedAt: 1,
      });
      tx.oncomplete = () => ok();
      tx.onerror = () => no(tx.error);
    }));
  };

  it('persists enqueue() synchronously in the same frame, tracks SyncStatus, pins/promotes blobs, and rolls back on QuotaExceededError', async () => {
    const { createState, StateError } = await loadState();
    const txLog: Array<{ stores: readonly string[]; mode: IDBTransactionMode }> = [];
    const fake = makeFakeIdb({ failStores: new Set(['outbox']), onTx: (stores, mode) => txLog.push({ stores, mode }) });
    const idb = createIdbStorage({ instanceId: 'inst_m21', principalHash: 'ph_a', storeId: 'default', indexedDB: fake.factory });
    await seedBlob(idb, 'sha-1', ['draft:omni']);
    await seedBlob(idb, 'sha-2', []);
    const mem = createMemoryTransport({ storeId: 'default', faults: { offline: true } });
    const bus = makeBus();
    const commits: string[] = [];
    const tr: StateTr = {
      connect: (c, fn, s) => mem.connect(c, fn, s),
      read: (sid, q, s) => mem.read(sid, q, s),
      commit: (req, s) => { commits.push(req.clientOpId); return mem.commit(req, s); },
      probeOp: (sid, id, s) => mem.probeOp!(sid, id, s),
    };
    const st = createState({
      transport: tr, storage: idb, instanceId: 'inst_m21', principalHash: 'ph_a',
      channelFactory: bus.factory, url: null, locks: createLeaderLock({ locks: makeFakeWebLocks().locks }),
    });
    await st.ready;
    await tick();
    assert.equal(st.sync.value.phase, 'offline');
    assert.equal(st.sync.value.storageDegraded, false);
    assert.equal(st.sync.value.lastSyncedAt, null);

    // Input validation: empty ops without action, bad action, empty blobRef.
    await assert.rejects(st.enqueue({ door: 'two-way', ops: [] }), (e: unknown) => e instanceof StateError && e.code === 'E_INVALID_OP');
    await assert.rejects(st.enqueue({ door: 'two-way', ops: [], action: { kind: '', payload: {} } }), (e: unknown) => e instanceof StateError && e.code === 'E_INVALID_OP');
    await assert.rejects(st.enqueue({ door: 'two-way', ops: [], action: { kind: 'x', payload: {} }, blobRefs: [''] }), (e: unknown) => e instanceof StateError && e.code === 'E_INVALID_OP');

    // Same-frame synchronous IDB readwrite transaction + pending projection before any await.
    txLog.length = 0;
    const upP = st.enqueue({
      clientOpId: 'op-up', door: 'two-way', ops: [],
      action: { kind: 'blob.upload', payload: { id: 'sha-1' } },
      blobRefs: ['sha-1', 'sha-1'], quiet: true, label: 'Upload sha-1',
    });
    assert.equal(st.outbox.value.length, 1);
    assert.deepEqual(txLog, [{ stores: ['outbox', 'blobs'], mode: 'readwrite' }]);
    const up = await upP;
    assert.equal(up.status, 'queued');
    assert.deepEqual(up.blobRefs, ['sha-1']);
    assert.equal(up.quiet, true);
    assert.equal(up.label, 'Upload sha-1');
    assert.equal(commits.length, 0);
    assert.equal(st.sync.value.pendingCount, 1);
    assert.equal(st.sync.value.visiblePendingCount, 0);
    assert.deepEqual((await idb.getBlob('sha-1'))?.pinRefs, ['draft:omni', 'op:op-up']);

    // Visible message + quiet read marker + blob.upload (no draft pin on sha-2).
    const up2 = await st.enqueue({
      clientOpId: 'op-up2', door: 'two-way', ops: [],
      action: { kind: 'blob.upload', payload: { id: 'sha-2' } }, blobRefs: ['sha-2'], quiet: true,
    });
    txLog.length = 0;
    const msgP = st.enqueue({
      clientOpId: 'op-msg', door: 'two-way', dependsOn: [up2.clientOpId],
      ops: [{ PutNode: { id: 'msg-1', body: { text: 'hello' } } }],
      blobRefs: ['sha-2'], mergePolicy: 'additive', label: 'Send hello',
    });
    assert.equal(st.nodeField('msg-1', 'text').value, 'hello');
    assert.equal(txLog[0]?.mode, 'readwrite');
    await msgP;
    await st.enqueue({
      clientOpId: 'op-rx', door: 'two-way', preconditions: [], coalesceKey: 'rx:msg-1:up',
      ops: [{ TablePut: { table: 'rx', pk: 'k1', values: { v: 1 } } }], mergePolicy: 'additive',
    });
    assert.equal(st.sync.value.pendingCount, 4);
    assert.equal(st.sync.value.visiblePendingCount, 2);
    assert.equal(st.sync.value.failedCount, 0);

    // Exhaust 4-step quota cascade (5 failures): enqueue() rejects, rolls back new slot, no broadcast.
    const msgsBefore = bus.msgs.length;
    fake.setQuotaFailures(5);
    await assert.rejects(
      st.enqueue({ clientOpId: 'op-fail', door: 'two-way', ops: [{ PutNode: { id: 'msg-fail', body: { text: 'nope' } } }] }),
      (e: unknown) => e instanceof Error && /Quota/i.test(e.name),
    );
    assert.equal(st.node('msg-fail').value, undefined);
    assert.equal(st.outbox.value.some((e) => e.clientOpId === 'op-fail'), false);
    assert.equal(st.sync.value.storageDegraded, true);
    assert.equal(bus.msgs.length, msgsBefore);

    // Coalesced-annihilation rollback restores the original slot and does not leak alias.
    fake.setQuotaFailures(5);
    await assert.rejects(
      st.enqueue({
        clientOpId: 'op-rx-off', door: 'two-way', preconditions: [], coalesceKey: 'rx:msg-1:up',
        ops: [{ TableDelete: { table: 'rx', pk: 'k1' } }],
      }),
      (e: unknown) => e instanceof Error && /Quota/i.test(e.name),
    );
    assert.equal(st.outbox.value.some((e) => e.clientOpId === 'op-rx'), true);
    assert.equal(st.rowField('rx', 'k1', 'v').value, 1);
    assert.equal(bus.msgs.length, msgsBefore);

    // Corrupt action/blobRefs rows are filtered out by loadOutbox() on a fresh DB.
    const idb2 = createIdbStorage({ instanceId: 'inst_m21', principalHash: 'ph_a', storeId: 'default', indexedDB: fake.factory });
    fake.rawStore(idb2.dbName, 'outbox')!.set('99', { order: 99, entry: { ...makeOutbox('bad-a', 'n'), action: { kind: 123, payload: {} } } });
    fake.rawStore(idb2.dbName, 'outbox')!.set('100', { order: 100, entry: { ...makeOutbox('bad-b', 'n'), blobRefs: [42] } });
    const loaded = await idb2.loadOutbox();
    assert.deepEqual(loaded.map((e) => e.clientOpId), ['op-up', 'op-up2', 'op-msg', 'op-rx']);

    // Reconnect on fresh state: blob.upload promotes sha-2 to cached once op-up2 acks, keeps pinned until op-msg acks.
    st.dispose();
    const seenBlobs: string[] = [];
    const st2 = createState({
      transport: tr, storage: idb2, instanceId: 'inst_m21', principalHash: 'ph_a',
      channelFactory: null, url: null, locks: createLeaderLock({ locks: makeFakeWebLocks().locks }),
      actionExecutors: {
        'blob.upload': async (entry, ctx) => {
          const b = await ctx.getBlob(entry.blobRefs![0]!);
          if (b) seenBlobs.push(b.id);
          return { ok: true, headSeq: mem.inspect().headSeq };
        },
      },
    });
    await st2.ready;
    mem.setFaults({ offline: false });
    await waitFor(() => st2.outbox.value.length === 0);
    assert.deepEqual(seenBlobs, ['sha-1', 'sha-2']);
    const b1 = await idb2.getBlob('sha-1');
    const b2 = await idb2.getBlob('sha-2');
    assert.equal(b1?.state, 'cached');
    assert.equal(b1?.pinned, 1); // still held by draft:omni
    assert.deepEqual(b1?.pinRefs, ['draft:omni']);
    assert.equal(b2?.state, 'cached');
    assert.equal(b2?.pinned, 0);
    assert.deepEqual(b2?.pinRefs, []);
    assert.equal(typeof st2.sync.value.lastSyncedAt, 'number');
    st2.dispose();
  });

  it('enforces causal dependsOn ordering, action executor boot/settle gating, and ops:[] 409 conflict', async () => {
    const { createState, StateError } = await loadState();
    const mem = createMemoryTransport({ storeId: 'default', faults: { offline: true } });
    const order: string[] = [];
    const tr: StateTr = {
      connect: (c, fn, s) => mem.connect(c, fn, s),
      read: (sid, q, s) => mem.read(sid, q, s),
      commit: (req, s) => {
        order.push(req.clientOpId);
        if (req.clientOpId === 'op-bad') return Promise.resolve({ ok: false, kind: 'validation', message: 'nope' });
        return mem.commit(req, s);
      },
      probeOp: (sid, id, s) => mem.probeOp!(sid, id, s),
    };
    const st = createState({
      transport: tr, channelFactory: null, url: null,
      locks: createLeaderLock({ locks: makeFakeWebLocks().locks }),
    });
    await st.ready;
    await tick();

    await assert.rejects(
      st.enqueue({ clientOpId: 'cyc', door: 'two-way', dependsOn: ['cyc'], ops: [{ PutNode: { id: 'c', body: {} } }] }),
      (e: unknown) => e instanceof StateError && e.code === 'E_CYCLE_DEP',
    );

    // Enqueue child before parent, an unsettled action, a disabled action, a failing branch, and an unrelated op.
    await st.enqueue({ clientOpId: 'op-reply', door: 'two-way', dependsOn: ['op-parent'], ops: [{ PutNode: { id: 'r1', body: {} } }] });
    await st.enqueue({ clientOpId: 'op-parent', door: 'two-way', dependsOn: ['op-blob'], ops: [{ PutNode: { id: 'p1', body: {} } }] });
    await st.enqueue({ clientOpId: 'op-blob', door: 'two-way', ops: [], action: { kind: 'blob.upload', payload: { k: 1 } } });
    await st.enqueue({ clientOpId: 'op-disabled', door: 'two-way', ops: [], action: { kind: 'plugin.off', payload: {} } });
    await st.enqueue({ clientOpId: 'op-act-409', door: 'two-way', ops: [], action: { kind: 'ch.create', payload: { name: 'dup' } } });
    await st.enqueue({ clientOpId: 'op-bad', door: 'two-way', ops: [{ PutNode: { id: 'b1', body: {} } }] });
    await st.enqueue({ clientOpId: 'op-blocked', door: 'two-way', dependsOn: ['op-bad'], ops: [{ PutNode: { id: 'b2', body: {} } }] });
    await st.enqueue({ clientOpId: 'op-free', door: 'two-way', ops: [{ PutNode: { id: 'f1', body: {} } }] });

    mem.setFaults({ offline: false });
    await waitFor(() => order.includes('op-free'));
    await sleep(20);
    // Unsettled actions are held; op-bad failed and blocked only op-blocked; op-free drained.
    assert.deepEqual(order, ['op-bad', 'op-free']);
    assert.equal(st.outbox.value.find((e) => e.clientOpId === 'op-blob')?.status, 'queued');
    assert.equal(st.outbox.value.find((e) => e.clientOpId === 'op-disabled')?.status, 'queued');
    assert.equal(st.outbox.value.find((e) => e.clientOpId === 'op-blocked')?.status, 'queued');
    assert.equal(st.sync.value.failedCount, 1);

    // Register executors: blob.upload -> op-parent -> op-reply; ops:[] action 409 must pause in conflict (never ack).
    const execAc = new AbortController();
    let resolvedSelf = '';
    st.registerActionExecutor('blob.upload', async (e, ctx) => {
      order.push(e.clientOpId);
      resolvedSelf = ctx.resolveId(e.clientOpId);
      return { ok: true, headSeq: mem.inspect().headSeq };
    }, execAc.signal);
    st.registerActionExecutor('ch.create', async (e) => {
      order.push(e.clientOpId);
      return { ok: false, kind: 'precondition', code: 'E_CAS_CONFLICT', message: 'exists', serverVersion: 3 };
    });
    await waitFor(() => order.includes('op-reply') && order.includes('op-act-409'));
    assert.equal(resolvedSelf, 'op-blob');
    assert.ok(order.indexOf('op-blob') < order.indexOf('op-parent'));
    assert.ok(order.indexOf('op-parent') < order.indexOf('op-reply'));
    const c409 = st.outbox.value.find((e) => e.clientOpId === 'op-act-409');
    assert.equal(c409?.status, 'conflict');
    assert.equal(c409?.conflict?.serverVersion, 3);

    // Settling plugins marks missing-executor action failed (validation) without dropping it.
    execAc.abort();
    st.setActionsSettled(true);
    await waitFor(() => st.outbox.value.find((e) => e.clientOpId === 'op-disabled')?.status === 'failed');
    assert.equal(st.outbox.value.find((e) => e.clientOpId === 'op-disabled')?.error?.kind, 'validation');
    assert.equal(st.sync.value.failedCount, 2);
    assert.equal(st.sync.value.conflictCount, 1);
    assert.equal(st.sync.value.pendingCount, 1); // only op-blocked
    st.dispose();
  });

  it('supports editQueued and cancelQueued with cascade, orphaned blob.upload cleanup, and live lock guard', async () => {
    const { createState, StateError } = await loadState();
    const fake = makeFakeIdb();
    const idb = createIdbStorage({ instanceId: 'inst_ec', principalHash: 'ph1', storeId: 'default', indexedDB: fake.factory });
    await seedBlob(idb, 'b-only');
    await seedBlob(idb, 'b-shared');
    await seedBlob(idb, 'b-draft', ['draft:main']);
    await seedBlob(idb, 'b-edit-old');
    await seedBlob(idb, 'b-edit-new');
    const mem = createMemoryTransport({ storeId: 'default' });
    const ac = new AbortController();
    await mem.commit({ storeId: 'default', clientOpId: 'seed-1', preconditions: [], ops: [{ PutNode: { id: 'doc', body: { a: 1, b: 1 } } }] }, ac.signal);
    const wl = makeFakeWebLocks();
    const st = createState({
      transport: mem, storage: idb, instanceId: 'inst_ec', principalHash: 'ph1',
      channelFactory: null, url: null, locks: createLeaderLock({ locks: wl.locks }),
    });
    await st.ready;
    st.query({ kind: 'nodes' }, { signal: ac.signal });
    await waitFor(() => st.nodeField('doc', 'a').value === 1);
    mem.setFaults({ offline: true });
    await waitFor(() => st.sync.value.phase === 'offline');

    // editQueued preserves minted PutNode.id, computes baseSnapshot strictly prior to slot, updates payload & blobRefs.
    const created = await st.enqueue({ clientOpId: 'op-new', door: 'two-way', ops: [{ PutNode: { body: { t: 'v1' } } }] });
    const mintedId = (created.ops[0] as { PutNode: { id: string } }).PutNode.id;
    const ed1 = await st.editQueued('op-new', { ops: [{ PutNode: { body: { t: 'v2' } } }], label: 'Edited' });
    assert.equal(ed1.ok, true);
    if (ed1.ok) {
      assert.equal((ed1.entry.ops[0] as { PutNode: { id: string } }).PutNode.id, mintedId);
      assert.equal(ed1.entry.label, 'Edited');
    }
    await st.enqueue({ clientOpId: 'op-patch', door: 'two-way', ops: [{ PatchNode: { id: 'doc', patch: { a: 2 } } }] });
    const edP = await st.editQueued('op-patch', { ops: [{ PatchNode: { id: 'doc', patch: { a: 3 } } }] });
    assert.equal(edP.ok && edP.entry.baseSnapshot['node:doc']?.['a'], 1);

    await st.enqueue({
      clientOpId: 'op-fb', door: 'two-way', ops: [],
      action: { kind: 'feedback.submit', payload: { text: 'v1' } }, blobRefs: ['b-edit-old'],
    });
    const edFb = await st.editQueued('op-fb', { payload: { text: 'v2' }, blobRefs: ['b-edit-new'] });
    assert.equal(edFb.ok && edFb.entry.action?.payload['text'], 'v2');
    assert.equal(await idb.getBlob('b-edit-old'), null); // unpinned staged blob deleted
    assert.deepEqual((await idb.getBlob('b-edit-new'))?.pinRefs, ['op:op-fb']);
    assert.deepEqual(await st.editQueued('missing', { label: 'x' }), { ok: false, reason: 'not_found' });
    await assert.rejects(st.editQueued('op-new', { dependsOn: ['op-new'] }), (e: unknown) => e instanceof StateError && e.code === 'E_CYCLE_DEP');

    // cancelQueued: transitive dependents require cascade; orphaned blob.upload drops; shared & draft-pinned stay.
    await st.enqueue({ clientOpId: 'up-only', door: 'two-way', ops: [], action: { kind: 'blob.upload', payload: {} }, blobRefs: ['b-only'], quiet: true });
    await st.enqueue({ clientOpId: 'up-shared', door: 'two-way', ops: [], action: { kind: 'blob.upload', payload: {} }, blobRefs: ['b-shared'], quiet: true });
    await st.enqueue({ clientOpId: 'up-draft', door: 'two-way', ops: [], action: { kind: 'blob.upload', payload: {} }, blobRefs: ['b-draft'], quiet: true });
    await st.enqueue({ clientOpId: 'm-root', door: 'two-way', dependsOn: ['up-only', 'up-shared', 'up-draft'], ops: [{ PutNode: { id: 'mr', body: {} } }], blobRefs: ['b-only', 'b-shared', 'b-draft'] });
    await st.enqueue({ clientOpId: 'm-child', door: 'two-way', dependsOn: ['m-root'], ops: [{ PutNode: { id: 'mc', body: {} } }] });
    await st.enqueue({ clientOpId: 'm-grand', door: 'two-way', dependsOn: ['m-child'], ops: [{ PutNode: { id: 'mg', body: {} } }] });
    await st.enqueue({ clientOpId: 'm-other', door: 'two-way', dependsOn: ['up-shared'], ops: [{ PutNode: { id: 'mo', body: {} } }], blobRefs: ['b-shared'] });

    const noCas = await st.cancelQueued('m-root');
    assert.deepEqual(noCas, { ok: false, reason: 'has_dependents', dependents: ['m-child', 'm-grand'] });
    const cas = await st.cancelQueued('m-root', { cascade: true });
    assert.equal(cas.ok, true);
    if (cas.ok) assert.deepEqual(cas.cancelled.map((e) => e.clientOpId).sort(), ['m-child', 'm-grand', 'm-root', 'up-draft', 'up-only']);
    assert.equal(await idb.getBlob('b-only'), null);
    assert.deepEqual((await idb.getBlob('b-draft'))?.pinRefs, ['draft:main']);
    assert.deepEqual((await idb.getBlob('b-shared'))?.pinRefs, ['op:up-shared', 'op:m-other']);
    assert.equal(st.node('mr').value, undefined);
    assert.equal(st.node('mg').value, undefined);

    // Live lock guard: held lock -> already_sending; free lock + IDB already inflight -> already_sending.
    const lockName = 'imp-ui-v2:lock:inst_ec:ph1:default:ob';
    wl.held.add(lockName);
    mem.setFaults({ offline: false });
    await waitFor(() => st.sync.value.phase === 'live');
    assert.deepEqual(await st.editQueued('op-fb', { payload: { text: 'race' } }), { ok: false, reason: 'already_sending' });
    assert.deepEqual(await st.cancelQueued('op-fb'), { ok: false, reason: 'already_sending' });
    wl.held.delete(lockName);
    // op-fb is held (no executor yet), so free lock lets editQueued succeed.
    assert.equal((await st.editQueued('op-fb', { payload: { text: 'v3' } })).ok, true);
    // Simulate sibling tab marking op-fb inflight in IDB before BC arrives.
    const peerIdb = createIdbStorage({ instanceId: 'inst_ec', principalHash: 'ph1', storeId: 'default', indexedDB: fake.factory });
    const cur = await peerIdb.loadOutbox();
    await peerIdb.saveOutbox(cur.map((e) => e.clientOpId === 'op-fb' ? { ...e, status: 'inflight', attempts: 1, lastAttemptAt: Date.now() } : e));
    assert.deepEqual(await st.cancelQueued('op-fb'), { ok: false, reason: 'already_sending' });
    peerIdb.close();
    ac.abort();
    st.dispose();
  });

  it('enforces strict non-stealing scoped leader lock, IDB reconcile on acquire, and ping-pong-free release nudge', async () => {
    const { createState } = await loadState();
    const wl = makeFakeWebLocks();
    const bus = makeBus();
    const fake = makeFakeIdb();
    const expectedLock = 'imp-ui-v2:lock:inst_1:ph%3Aa:s%2F1:ob';
    const expectedCh = 'imp-state-v2:inst_1:ph%3Aa:s%2F1';

    // No double-prefixing in createLeaderLock.
    const lk = createLeaderLock({ locks: wl.locks });
    assert.deepEqual(await lk.tryLock(expectedLock, 0, async () => 1), { acquired: true, value: 1 });
    assert.equal(wl.requests.at(-1)?.name, expectedLock);
    assert.deepEqual(await lk.tryLock('inst_1:ph%3Aa:s%2F1:ob', 0, async () => 2), { acquired: true, value: 2 });
    assert.equal(wl.requests.at(-1)?.name, expectedLock);

    // TimeoutError on withLock-only provider NEVER steals or runs drain().
    let stolen = 0;
    const mem0 = createMemoryTransport({ storeId: 's/1' });
    const stNoSteal = createState({
      transport: {
        connect: (c, fn, s) => mem0.connect(c, fn, s),
        read: (sid, q, s) => mem0.read(sid, q, s),
        commit: (req, s) => { stolen++; return mem0.commit(req, s); },
      },
      instanceId: 'inst_1', principalHash: 'ph:a', storeId: 's/1',
      channelFactory: null, url: null,
      locks: { withLock: async () => { throw Object.assign(new Error('busy'), { name: 'TimeoutError' }); } },
    });
    await stNoSteal.ready;
    await stNoSteal.enqueue({ clientOpId: 'never', door: 'two-way', ops: [{ PutNode: { id: 'n', body: {} } }] });
    await sleep(160);
    assert.equal(stolen, 0);
    stNoSteal.dispose();

    // Two tabs sharing IDB + Web Locks + BC; Tab A holds op-1, Tab B never steals; sibling principal stays isolated.
    const mem = createMemoryTransport({ storeId: 's/1' });
    const commitsA: string[] = [], commitsB: string[] = [], commitsSib: string[] = [];
    let releaseA!: () => void;
    const mkTr = (log: string[], holdFirst = false): StateTr => ({
      connect: (c, fn, s) => mem.connect(c, fn, s),
      read: (sid, q, s) => mem.read(sid, q, s),
      commit: async (req, s) => {
        log.push(req.clientOpId);
        if (holdFirst && req.clientOpId === 'op-1') await new Promise<void>((r) => { releaseA = r; });
        return mem.commit(req, s);
      },
      probeOp: (sid, id, s) => mem.probeOp!(sid, id, s),
    });
    const idbA = createIdbStorage({ instanceId: 'inst_1', principalHash: 'ph:a', storeId: 's/1', indexedDB: fake.factory });
    const idbB = createIdbStorage({ instanceId: 'inst_1', principalHash: 'ph:a', storeId: 's/1', indexedDB: fake.factory });
    const tabA = createState({ transport: mkTr(commitsA, true), storage: idbA, instanceId: 'inst_1', principalHash: 'ph:a', storeId: 's/1', channelFactory: bus.factory, url: null, locks: createLeaderLock({ locks: wl.locks, tabId: 'A' }) });
    const tabB = createState({ transport: mkTr(commitsB), storage: idbB, instanceId: 'inst_1', principalHash: 'ph:a', storeId: 's/1', channelFactory: bus.factory, url: null, locks: createLeaderLock({ locks: wl.locks, tabId: 'B' }) });
    const sib = createState({ transport: mkTr(commitsSib), instanceId: 'inst_1', principalHash: 'ph:b', storeId: 's/1', channelFactory: bus.factory, url: null, locks: createLeaderLock({ locks: wl.locks, tabId: 'S' }) });
    await Promise.all([tabA.ready, tabB.ready, sib.ready]);
    await waitFor(() => tabA.sync.value.phase === 'live' && tabB.sync.value.phase === 'live' && sib.sync.value.phase === 'live');
    assert.ok(bus.names.includes(expectedCh));
    assert.ok(bus.names.includes('imp-state-v2:inst_1:ph%3Ab:s%2F1'));

    await tabA.enqueue({ clientOpId: 'op-1', door: 'two-way', ops: [{ PutNode: { id: 'n1', body: {} } }] });
    await waitFor(() => commitsA.includes('op-1'));
    // Sibling principal commits immediately while inst_1:ph:a lock is held; Tab B does not steal.
    await sib.mutate({ clientOpId: 'op-sib', door: 'two-way', ops: [{ PutNode: { id: 'ns', body: {} } }] });
    assert.deepEqual(commitsSib, ['op-sib']);
    assert.equal(sib.outbox.value.some((e) => e.clientOpId === 'op-1'), false);
    await sleep(140);
    assert.deepEqual(commitsB, []);
    assert.ok(wl.requests.some((r) => r.name === expectedLock && r.ifAvailable && !r.granted));

    // Write op-2 directly to shared IDB after op-1 completes; retryNow() reconciles and drains it.
    releaseA();
    await waitFor(() => tabA.outbox.value.length === 0 && tabB.outbox.value.length === 0);
    assert.deepEqual(commitsA, ['op-1']);
    assert.deepEqual(commitsB, []);

    const idbExt = createIdbStorage({ instanceId: 'inst_1', principalHash: 'ph:a', storeId: 's/1', indexedDB: fake.factory });
    await idbExt.saveOutbox([{
      clientOpId: 'op-ext', storeId: 's/1', door: 'two-way', dependsOn: [], preconditions: [],
      ops: [{ PutNode: { id: 'ne', body: {} } }], baseSnapshot: {}, status: 'queued', attempts: 0, createdAt: Date.now(),
    }]);
    tabB.retryNow();
    await waitFor(() => commitsB.includes('op-ext') && tabB.outbox.value.length === 0);
    idbExt.close();

    // Release nudge fires once when queued work remains (no ping-pong storm on held/backed-off op).
    const nudgesBefore = bus.msgs.filter((m) => m.name === expectedCh && Object.keys(m.data as object).length === 1).length;
    await tabA.enqueue({ clientOpId: 'op-held', door: 'two-way', ops: [], action: { kind: 'wait.kind', payload: {} } });
    await tabA.enqueue({ clientOpId: 'op-done', door: 'two-way', ops: [{ PutNode: { id: 'nd', body: {} } }] });
    await waitFor(() => commitsA.includes('op-done') || commitsB.includes('op-done'));
    await sleep(80);
    const nudges = bus.msgs.filter((m) => m.name === expectedCh && Object.keys(m.data as object).length === 1).length - nudgesBefore;
    assert.ok(nudges >= 1 && nudges <= 2, `expected 1..2 nudges, got ${nudges}`);

    tabA.dispose(); tabB.dispose(); sib.dispose();

    // purgeInstance clears scoped lock keys for inst_1 only.
    const ls = makeFakeStorage();
    ls.setItem(expectedLock, '["t",1]');
    ls.setItem('imp-ui-v2:lock:inst_2:ph:s:ob', '["t",1]');
    await purgeInstance('inst_1', { indexedDB: fake.factory, localStorage: ls, sessionStorage: makeFakeStorage() });
    assert.equal(ls.getItem(expectedLock), null);
    assert.equal(ls.getItem('imp-ui-v2:lock:inst_2:ph:s:ob'), '["t",1]');
  });

  it('reconciles full probeOp-before-retry matrix, 6-day TTL boundary, blob.upload bypass, and 401 semantics', async () => {
    const { createState } = await loadState();
    let clock = 1_700_000_000_000;
    const mkEntry = (id: string, over: Partial<OutboxEntry> = {}): OutboxEntry => ({
      clientOpId: id, storeId: 'default', door: 'two-way', dependsOn: [], preconditions: [],
      ops: [{ PutNode: { id: `n-${id}`, body: { id } } }], baseSnapshot: {},
      status: 'inflight', attempts: 1, createdAt: clock - 10_000, lastAttemptAt: clock - 1_000, ...over,
    });

    const mem = createMemoryTransport({ storeId: 'default', now: () => clock, bootId: 'boot-1' });
    // Seed 2-phase op states in MemoryTransport.
    mem.reserveOp('op-unk', 'h-unk');
    mem.restartServer('boot-2'); // prior-boot pending -> unknown
    mem.reserveOp('op-pend', 'h-pend');
    mem.reserveOp('op-rej', 'h-rej');
    mem.completeOp('op-rej', { status: 'rejected', error: 'bad input' });
    mem.reserveOp('op-cas', 'h-cas');
    mem.completeOp('op-cas', { status: 'rejected', error: 'version mismatch', outcome: { code: 'E_CAS_CONFLICT', server_version: 7, server_record: { title: 'srv' } } });
    mem.reserveOp('op-comm', 'h-comm');
    mem.completeOp('op-comm', { status: 'committed' });

    const fake = makeFakeIdb();
    const idb = createIdbStorage({ instanceId: 'inst_pr', principalHash: 'ph', storeId: 'default', indexedDB: fake.factory });
    await idb.saveOutbox([
      mkEntry('op-comm'),
      mkEntry('op-pend'),
      mkEntry('op-rej'),
      mkEntry('op-cas'),
      mkEntry('op-unk'),
      mkEntry('op-nf-fresh', { createdAt: clock - SIX_DAYS_MS - 5_000, lastAttemptAt: clock - (SIX_DAYS_MS - 1) }),
      mkEntry('op-nf-stale', { createdAt: clock - SIX_DAYS_MS - 5_000, lastAttemptAt: clock - SIX_DAYS_MS }),
      mkEntry('op-ow-nf', { door: 'one-way' }),
      mkEntry('op-net-err', { lastAttemptAt: clock - 2_000 }),
      mkEntry('op-blob', { ops: [], action: { kind: 'blob.upload', payload: {} } }),
    ]);

    const probes: string[] = [], commits: string[] = [], blobs: string[] = [];
    let failProbe = true;
    let emitEv!: (ev: InboundSyncEvent) => void;
    const tr: StateTr = {
      connect: (c, fn, s) => { emitEv = fn; mem.connect(c, fn, s); },
      read: (sid, q, s) => mem.read(sid, q, s),
      commit: (req, s) => { commits.push(req.clientOpId); return mem.commit(req, s); },
      probeOp: async (sid, id, s) => {
        probes.push(id);
        if (id === 'op-net-err' && failProbe) throw new Error('probe offline');
        return mem.probeOp!(sid, id, s);
      },
    };
    const st = createState({
      transport: tr, storage: idb, instanceId: 'inst_pr', principalHash: 'ph',
      channelFactory: null, url: null, now: () => clock, random: () => 0.5, retryBaseMs: 2_000,
      locks: createLeaderLock({ locks: makeFakeWebLocks().locks }),
      actionExecutors: { 'blob.upload': async (e) => { blobs.push(e.clientOpId); return { ok: true, headSeq: mem.inspect().headSeq }; } },
    });
    try {
      await st.ready;
      await waitFor(() => blobs.includes('op-blob') && probes.includes('op-ow-nf'));
      await sleep(20);

      const byId = (id: string) => st.outbox.value.find((e) => e.clientOpId === id);
      // completeOp bumped headSeq to 1 without emitting a delta: op-comm stays acked(1) until SSE catches up.
      assert.equal(byId('op-comm')?.status, 'acked');
      assert.equal(byId('op-comm')?.ackSeq, 1);
      emitEv({ kind: 'delta', storeId: 'default', txSeq: 1, lastSeq: 1, ops: [] });
      await waitFor(() => !byId('op-comm') && !byId('op-nf-fresh'));
      assert.equal(byId('op-pend')?.status, 'queued');
      assert.equal(byId('op-pend')?.needsProbe, true);
      assert.equal(byId('op-rej')?.status, 'failed');
      assert.equal(byId('op-cas')?.status, 'conflict');
      assert.equal(byId('op-cas')?.conflict?.serverVersion, 7);
      assert.deepEqual(byId('op-cas')?.conflict?.serverFields, { title: 'srv' });
      assert.equal(byId('op-unk')?.status, 'unknown');
      assert.equal(byId('op-nf-stale')?.status, 'unknown'); // >= 6 d never resent
      assert.equal(byId('op-ow-nf')?.status, 'unknown'); // one-way not_found stays unknown
      assert.equal(byId('op-net-err')?.status, 'queued');
      assert.equal(byId('op-net-err')?.needsProbe, true);
      assert.equal(byId('op-net-err')?.lastAttemptAt, clock - 2_000); // preserved across failed probe
      assert.deepEqual(commits, ['op-nf-fresh']);
      assert.equal(probes.includes('op-blob'), false); // content-addressed bypass

      // Re-probing >= 6 d unknown stays unknown (never flips to failed).
      assert.equal((await st.checkUnknown('op-nf-stale'))?.status, 'unknown');
      assert.equal((await st.checkUnknown('op-ow-nf'))?.status, 'unknown');

      // Complete pending op & heal probe network -> retryNow() resolves both cleanly.
      mem.completeOp('op-pend', { status: 'committed' });
      const pendSeq = mem.inspect().headSeq;
      emitEv({ kind: 'delta', storeId: 'default', txSeq: pendSeq, lastSeq: pendSeq, ops: [] });
      failProbe = false;
      st.retryNow();
      await waitFor(() => !byId('op-pend') && !byId('op-net-err'));
      assert.deepEqual(commits, ['op-nf-fresh', 'op-net-err']);

      // Mid-flight dropAfterCommit probes and acks with ZERO second POST; dropBeforeServer (sent:false) skips probe.
      mem.setFaults({ dropAfterCommit: 1 });
      const dropP = st.mutate({ clientOpId: 'op-drop-after', door: 'two-way', ops: [{ PutNode: { id: 'da', body: {} } }] });
      await waitFor(() => byId('op-drop-after')?.needsProbe === true);
      st.retryNow();
      assert.equal((await dropP).status, 'acked');
      assert.equal(commits.filter((c) => c === 'op-drop-after').length, 1);
      assert.ok(probes.includes('op-drop-after'));

      mem.setFaults({ dropBeforeServer: 1 });
      const preP = st.mutate({ clientOpId: 'op-drop-pre', door: 'two-way', ops: [{ PutNode: { id: 'dp', body: {} } }] });
      await waitFor(() => byId('op-drop-pre')?.attempts === 1 && byId('op-drop-pre')?.status === 'queued');
      assert.equal(byId('op-drop-pre')?.needsProbe, undefined);
      st.retryNow();
      assert.equal((await preP).status, 'acked');
      assert.equal(probes.includes('op-drop-pre'), false);

      // 401 auth_required: sent:true two-way sets needsProbe and probes on resumeAuth().
      mem.setFaults({ forceAuthRequired: 1 });
      const authP = st.mutate({ clientOpId: 'op-401', door: 'two-way', ops: [{ PutNode: { id: 'a1', body: {} } }] });
      await waitFor(() => st.sync.value.authRequired === true && byId('op-401')?.status === 'queued');
      assert.equal(byId('op-401')?.needsProbe, true);
      st.resumeAuth();
      assert.equal((await authP).status, 'acked');
      assert.ok(probes.includes('op-401'));
    } finally {
      st.dispose();
    }

    // Missing probeOp transport: still enforces >= 6 d TTL guard while retrying < 6 d.
    const idbNoP = createIdbStorage({ instanceId: 'inst_np', principalHash: 'ph', storeId: 'default', indexedDB: fake.factory });
    await idbNoP.saveOutbox([
      mkEntry('np-fresh', { lastAttemptAt: clock - (SIX_DAYS_MS - 1) }),
      mkEntry('np-stale', { lastAttemptAt: clock - SIX_DAYS_MS }),
    ]);
    const npCommits: string[] = [];
    const stNoP = createState({
      transport: {
        connect: (c, fn, s) => mem.connect(c, fn, s),
        read: (sid, q, s) => mem.read(sid, q, s),
        commit: (req, s) => { npCommits.push(req.clientOpId); return mem.commit(req, s); },
      },
      storage: idbNoP, instanceId: 'inst_np', principalHash: 'ph',
      channelFactory: null, url: null, now: () => clock,
      locks: createLeaderLock({ locks: makeFakeWebLocks().locks }),
    });
    await stNoP.ready;
    await waitFor(() => npCommits.includes('np-fresh') && stNoP.outbox.value.find((e) => e.clientOpId === 'np-stale')?.status === 'unknown');
    assert.deepEqual(npCommits, ['np-fresh']);
    stNoP.dispose();
  });

  it('collapses coalesceKey (incl. preconditions: [] and toggle annihilation) and exempts additive/monotonic from 24h auto-CAS', async () => {
    const { createState } = await loadState();
    let clock = 1_700_000_000_000;
    const mem = createMemoryTransport({ storeId: 'default', now: () => clock });
    const ac = new AbortController();
    await mem.commit({ storeId: 'default', clientOpId: 'seed', preconditions: [], ops: [
      { PutNode: { id: 'n-cas', body: { v: 1 } } },
      { PutNode: { id: 'n-add', body: { v: 1 } } },
      { PutNode: { id: 'msg-dup', body: { text: 'same' } } },
    ] }, ac.signal);
    const seen: Array<{ id: string; preLen: number; ops: readonly unknown[] }> = [];
    let releaseInf!: () => void;
    const tr: StateTr = {
      connect: (c, fn, s) => mem.connect(c, fn, s),
      read: (sid, q, s) => mem.read(sid, q, s),
      commit: async (req, s) => {
        seen.push({ id: req.clientOpId, preLen: req.preconditions.length, ops: req.ops });
        if (req.clientOpId === 'rx-inf') await new Promise<void>((r) => { releaseInf = r; });
        return mem.commit(req, s);
      },
      probeOp: (sid, id, s) => mem.probeOp!(sid, id, s),
    };
    const st = createState({
      transport: tr, channelFactory: null, url: null, now: () => clock,
      locks: createLeaderLock({ locks: makeFakeWebLocks().locks }),
    });
    await st.ready;
    st.query({ kind: 'nodes' }, { signal: ac.signal });
    await waitFor(() => st.node('n-cas').value?.version === 1);
    mem.setFaults({ offline: true });
    await waitFor(() => st.sync.value.phase === 'offline');

    // Read marker coalesceKey replaces in place with preconditions: [] and quiet: true.
    await st.enqueue({ clientOpId: 'rm-1', door: 'two-way', preconditions: [], coalesceKey: 'read:main', mergePolicy: 'monotonic', quiet: true, ops: [{ TablePut: { table: 'ui_read_markers', pk: 'main', values: { last_read_seq: 5 }, silent: true } }] });
    const rm2 = await st.enqueue({ clientOpId: 'rm-2', door: 'two-way', preconditions: [], coalesceKey: 'read:main', mergePolicy: 'monotonic', quiet: true, ops: [{ TablePut: { table: 'ui_read_markers', pk: 'main', values: { last_read_seq: 9 }, silent: true } }] });
    assert.equal(rm2.clientOpId, 'rm-1');
    assert.equal(st.outbox.value.length, 1);

    // Reaction toggle on -> off annihilates when absent remotely.
    await st.enqueue({ clientOpId: 'rx-on', door: 'two-way', preconditions: [], coalesceKey: 'rx:m1:up', mergePolicy: 'additive', ops: [{ TablePut: { table: 'rx', pk: 'm1:up', values: { on: 1 } } }] });
    await st.enqueue({ clientOpId: 'rx-off', door: 'two-way', preconditions: [], coalesceKey: 'rx:m1:up', mergePolicy: 'additive', ops: [{ TableDelete: { table: 'rx', pk: 'm1:up' } }] });
    assert.equal(st.outbox.value.some((e) => e.coalesceKey === 'rx:m1:up'), false);

    // 25h staleness: cas auto-injects CAS; additive and monotonic stay preconditions: [].
    await st.enqueue({ clientOpId: 'op-cas-25h', door: 'two-way', preconditions: [], ops: [{ PatchNode: { id: 'n-cas', patch: { v: 2 } } }] });
    await st.enqueue({ clientOpId: 'op-add-25h', door: 'two-way', preconditions: [], mergePolicy: 'additive', ops: [{ PatchNode: { id: 'n-add', patch: { v: 2 } } }] });
    // Late additive PutNode with expected: 0 and identical body converges to acked on E_CAS_CONFLICT.
    await st.enqueue({ clientOpId: 'op-dup', door: 'two-way', preconditions: [{ NodeVersion: { id: 'msg-dup', expected: 0 } }], mergePolicy: 'additive', ops: [{ PutNode: { id: 'msg-dup', body: { text: 'same' } } }] });

    clock += 25 * 3_600_000;
    mem.setFaults({ offline: false });
    await waitFor(() => st.outbox.value.length === 0);
    assert.equal(seen.find((x) => x.id === 'rm-1')?.preLen, 0);
    assert.deepEqual(seen.find((x) => x.id === 'rm-1')?.ops, [{ TablePut: { table: 'ui_read_markers', pk: 'main', values: { last_read_seq: 9 }, silent: true } }]);
    assert.equal(seen.find((x) => x.id === 'op-cas-25h')?.preLen, 1);
    assert.equal(seen.find((x) => x.id === 'op-add-25h')?.preLen, 0);
    assert.equal(seen.some((x) => x.id === 'rx-on' || x.id === 'rx-off'), false);

    // Inflight entry is never collapsed into, and queued Put->Delete after inflight Put does NOT annihilate.
    await st.enqueue({ clientOpId: 'rx-inf', door: 'two-way', preconditions: [], coalesceKey: 'rx:m2:up', mergePolicy: 'additive', ops: [{ TablePut: { table: 'rx', pk: 'm2:up', values: { on: 1 } } }] });
    await waitFor(() => seen.some((x) => x.id === 'rx-inf'));
    await st.enqueue({ clientOpId: 'rx-q1', door: 'two-way', preconditions: [], coalesceKey: 'rx:m2:up', mergePolicy: 'additive', ops: [{ TablePut: { table: 'rx', pk: 'm2:up', values: { on: 2 } } }] });
    await st.enqueue({ clientOpId: 'rx-q2', door: 'two-way', preconditions: [], coalesceKey: 'rx:m2:up', mergePolicy: 'additive', ops: [{ TableDelete: { table: 'rx', pk: 'm2:up' } }] });
    assert.deepEqual(st.outbox.value.map((e) => e.clientOpId), ['rx-inf', 'rx-q1']);
    releaseInf();
    await waitFor(() => st.outbox.value.length === 0);
    assert.deepEqual(seen.find((x) => x.id === 'rx-q1')?.ops, [{ TableDelete: { table: 'rx', pk: 'm2:up' } }]);
    ac.abort();
    st.dispose();
  });

  it('allows StoreTransport commit when navigator.onLine is false while SSE is live, clamps Retry-After, and forwards probeOp code', async () => {
    const origDesc = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
    Object.defineProperty(globalThis, 'navigator', { configurable: true, value: { onLine: false } });
    const ac = new AbortController();
    let es: { onopen: (() => void) | null; onerror: (() => void) | null; listeners: Map<string, (e: MessageEvent) => void> } | null = null;
    const calls: string[] = [];
    let nextRa: string | null = null;
    const tr = createStoreTransport({
      useSharedWorker: false,
      probeAuth: async () => false,
      createEventSource: () => {
        const listeners = new Map<string, (e: MessageEvent) => void>();
        const obj = {
          onopen: null as (() => void) | null,
          onmessage: null,
          onerror: null as (() => void) | null,
          addEventListener: (t: string, fn: (e: MessageEvent) => void) => { listeners.set(t, fn); },
          close: () => {},
        };
        es = { get onopen() { return obj.onopen; }, set onopen(v) { obj.onopen = v; }, get onerror() { return obj.onerror; }, set onerror(v) { obj.onerror = v; }, listeners };
        return obj as unknown as EventSourceLike;
      },
      fetch: (async (input: RequestInfo | URL) => {
        const url = String(input);
        calls.push(url);
        if (url.includes('/api/ops/')) {
          return new Response(JSON.stringify({ status: 'rejected', code: 'E_CAS_CONFLICT', error: 'stale', outcome: { code: 'E_CAS_CONFLICT' } }), { status: 200 });
        }
        if (nextRa !== null) {
          const ra = nextRa; nextRa = null;
          return new Response(JSON.stringify({ error: 'slow' }), { status: 429, headers: { 'retry-after': ra } });
        }
        return new Response(JSON.stringify({ head_seq: 3 }), { status: 200 });
      }) as typeof fetch,
    });
    try {
      const req = { storeId: 'default', clientOpId: 'op-lb', preconditions: [], ops: [] };
      const pre = await tr.commit(req, ac.signal);
      assert.equal(!pre.ok && pre.kind === 'network' && pre.sent === false, true);
      assert.equal(calls.length, 0);

      tr.connect({ storeId: 'default', storeUid: null, sinceSeq: 0 }, () => {}, ac.signal);
      es!.onopen?.();
      es!.listeners.get('hello')?.({ data: JSON.stringify({ store_id: 'default', store_uid: 'u1', schema_version: 1, head_seq: 2, events_floor_seq: 0 }) } as MessageEvent);
      const ok = await tr.commit(req, ac.signal);
      assert.equal(ok.ok && ok.headSeq, 3);

      nextRa = '0';
      const rLo = await tr.commit(req, ac.signal);
      assert.equal(!rLo.ok && rLo.retryAfterMs, 250);
      nextRa = '9999';
      const rHi = await tr.commit(req, ac.signal);
      assert.equal(!rHi.ok && rHi.retryAfterMs, 300_000);

      const pr = await tr.probeOp!('default', 'op-lb', ac.signal);
      assert.equal(pr.status, 'rejected');
      assert.equal(pr.code, 'E_CAS_CONFLICT');

      // Pausing SSE clears sseLive, so navigator.onLine === false blocks again.
      tr.pause();
      const after = await tr.commit(req, ac.signal);
      assert.equal(!after.ok && after.kind === 'network' && after.sent === false, true);
    } finally {
      tr.close();
      ac.abort();
      if (origDesc) Object.defineProperty(globalThis, 'navigator', origDesc);
      else delete (globalThis as Record<string, unknown>)['navigator'];
    }
  });

  it('M0.1: canonical tag dedup, order_by+limit forwarding, bounded Edges guard, single boot Snapshot & unwatched body_omitted skip', async () => {
    const { createState } = await import('../core/dist/state.js');
    const reads: Record<string, unknown>[] = [];
    let es: {
      onopen: (() => void) | null;
      listeners: Map<string, (ev: MessageEvent) => void>;
    } | null = null;
    const emit = (type: string, data: unknown): void => {
      es!.listeners.get(type)?.({ data: JSON.stringify(data) } as MessageEvent);
    };
    const tr = createStoreTransport({
      sharedWorker: null,
      createEventSource: () => {
        const listeners = new Map<string, (ev: MessageEvent) => void>();
        const inst = {
          readyState: 1,
          onopen: null as (() => void) | null,
          onerror: null as (() => void) | null,
          addEventListener(type: string, fn: (ev: MessageEvent) => void) { listeners.set(type, fn); },
          removeEventListener(type: string) { listeners.delete(type); },
          close() {},
          listeners,
        };
        es = inst;
        return inst as unknown as EventSourceLike;
      },
      fetch: (async (_url: string, init?: RequestInit) => {
        const body = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
        reads.push(body);
        const h = new Headers({
          'x-impromptu-store-uid': 'u1',
          'x-impromptu-schema-version': '1',
          'x-impromptu-head-seq': '2500',
        });
        const snap = body['Snapshot'] as { reads: Record<string, unknown>[] } | undefined;
        if (snap) {
          const results = snap.reads.map((r) => {
            const n = r['Nodes'] as Record<string, unknown> | undefined;
            if (n && Array.isArray(n['tags']) && n['tags'][0] === 'artifact') {
              return { Nodes: [{ id: 'art:1', tags: ['artifact'], owner: 'agent:a', body: { text: 'v1' }, version: 1, created_at: 10, updated_at: 20 }] };
            }
            return { Nodes: [{ id: 'agent:a', tags: ['actor', 'agent'], owner: 'agent:a', body: { name: 'a' }, version: 1, created_at: 1, updated_at: 2 }] };
          });
          return new Response(JSON.stringify({ Snapshot: { head_seq: 2500, results } }), { status: 200, headers: h });
        }
        const nodeReq = body['Node'] as { id: string } | undefined;
        if (nodeReq) {
          return new Response(
            JSON.stringify({ Node: { id: nodeReq.id, tags: ['artifact'], owner: 'agent:a', body: { text: 'large-v2' }, version: 2, created_at: 10, updated_at: 30 } }),
            { status: 200, headers: h },
          );
        }
        if (body['Nodes']) {
          const at = (body['Nodes'] as { any_tags?: string[] }).any_tags ?? [];
          const items = at.includes('gamma')
            ? [
                { id: 'na', tags: ['alpha'], body: {}, owner: 'store', created_at: 1, updated_at: 1, version: 1 },
                { id: 'nb', tags: ['beta'], body: {}, owner: 'store', created_at: 1, updated_at: 1, version: 1 },
                { id: 'ng', tags: ['gamma'], body: {}, owner: 'store', created_at: 1, updated_at: 1, version: 1 },
              ]
            : [];
          return new Response(JSON.stringify({ Nodes: items }), { status: 200, headers: h });
        }
        return new Response(JSON.stringify({ Edges: [] }), { status: 200, headers: h });
      }) as typeof fetch,
    });
    const ac = new AbortController();
    const state = createState({ storeId: 'default', transport: tr, signal: ac.signal });
    try {
      // 1) Client-side guard rejects unbounded Edges reads (direct and nested Snapshot) before fetch.
      await assert.rejects(
        () => tr.read('default', { kind: 'edges', nodeId: '  ', dir: 'out' }, ac.signal),
        /nodeId/,
      );
      await assert.rejects(
        () => tr.read('default', { kind: 'snapshot', reads: [{ kind: 'edges', nodeId: 'node:', dir: 'in', edgeKind: 'replies_to' }] }, ac.signal),
        /nodeId/,
      );
      assert.equal(reads.length, 0);

      // 2) Frozen caller tag arrays in reverse/duplicate order canonicalize without mutating callers,
      //    and `orderBy` + `limit` both reach the wire (`order_by: 'updated_at_desc', limit: 17` for +1 hasMore).
      const anyA = Object.freeze(['agent', 'actor', 'agent']);
      const anyB = Object.freeze(['actor', 'agent']);
      const tagsA = Object.freeze(['artifact']);
      const exclA = Object.freeze(['z_tag', 'a_tag']);
      const exclB = Object.freeze(['a_tag', 'z_tag']);
      const q1 = state.query({ kind: 'nodes', anyTags: anyA, excludeTags: exclA }, { signal: ac.signal });
      const q2 = state.query({ kind: 'nodes', anyTags: anyB, excludeTags: exclB }, { signal: ac.signal });
      const qArt = state.query(
        { kind: 'nodes', tags: tagsA, orderBy: { field: 'updated_at', dir: 'desc' }, limit: 16 },
        { signal: ac.signal },
      );
      assert.deepEqual(anyA, ['agent', 'actor', 'agent']);
      assert.deepEqual(exclA, ['z_tag', 'a_tag']);

      // 3) Boot `hello(head=2500, max_gap=2000)` + trailing same-head `gap_exceeded` coalesces to ONE Snapshot
      //    with deduplicated canonical tag query + bounded `order_by` query (2 sub-reads, not 3).
      await state.ready;
      es!.onopen?.();
      emit('hello', { store_id: 'default', store_uid: 'u1', schema_version: 1, head_seq: 2500, events_floor_seq: 0, max_gap: 2000 });
      emit('resync', { store_id: 'default', reason: 'gap_exceeded', store_uid: 'u1', schema_version: 1, head_seq: 2500, events_floor_seq: 0 });
      await sleep(25);
      assert.equal(reads.length, 1, `expected 1 coalesced Snapshot, got ${reads.length}: ${JSON.stringify(reads)}`);
      const subReads = (reads[0]!['Snapshot'] as { reads: Record<string, unknown>[] }).reads;
      assert.equal(subReads.length, 2, `duplicate anyTags+excludeTags must collapse to 1 sub-read: ${JSON.stringify(subReads)}`);
      assert.deepEqual(subReads[0], { Nodes: { any_tags: ['actor', 'agent'], exclude_tags: ['a_tag', 'z_tag'] } });
      assert.deepEqual(subReads[1], { Nodes: { tags: ['artifact'], limit: 17, order_by: 'updated_at_desc' } });
      assert.equal(q1.value.items.length, 1);
      assert.equal(q2.value.items.length, 1);
      assert.equal(qArt.value.items.length, 1);

      // 4) `body_omitted` Node follow-ups: unwatched node is skipped (0 reads), watched node hydrates (1 read),
      //    and a `body_omitted` tag-removal update on a cached watched node evicts it with 0 follow-up reads.
      reads.length = 0;
      emit('store_event', {
        store_id: 'default', seq: 2501, kind: 'node.put', actor: 'agent:a', target: 'state:unwatched',
        payload: { id: 'state:unwatched', tags: ['agent_state'], owner: 'agent:a', body_omitted: true, version: 9 },
        created_at: 2501,
      });
      await sleep(20);
      assert.equal(reads.length, 0, 'unwatched body_omitted delta must not issue POST /api/read Node fetch');

      emit('store_event', {
        store_id: 'default', seq: 2502, kind: 'node.put', actor: 'agent:a', target: 'art:2',
        payload: { id: 'art:2', tags: ['artifact'], owner: 'agent:a', body_omitted: true, version: 2 },
        created_at: 2502,
      });
      await sleep(20);
      assert.equal(reads.length, 1, 'watched body_omitted delta must hydrate full node');
      assert.deepEqual(reads[0], { Node: { id: 'art:2' } });
      assert.equal(qArt.value.items.length, 2);

      reads.length = 0;
      emit('store_event', {
        store_id: 'default', seq: 2503, kind: 'node.put', actor: 'agent:a', target: 'art:1',
        payload: { id: 'art:1', tags: ['archived_only'], owner: 'agent:a', body_omitted: true, version: 3 },
        created_at: 2503,
      });
      await sleep(20);
      assert.equal(reads.length, 0, 'tag-stripped body_omitted update must evict without fetching body');
      assert.deepEqual(qArt.value.items.map((x) => (x as { id: string }).id), ['art:2']);

      // 5) Mismatched trailing reason (`store_changed` after `gap_exceeded` hello) is never swallowed.
      emit('hello', { store_id: 'default', store_uid: 'u1', schema_version: 1, head_seq: 5000, events_floor_seq: 0, max_gap: 2000 });
      emit('resync', { store_id: 'default', reason: 'store_changed', store_uid: 'u1', schema_version: 1, head_seq: 5000 });
      await sleep(30);
      assert.equal(reads.length, 2, 'store_changed after gap_exceeded hello must not be swallowed');
    } finally {
      state.dispose();
      tr.close();
      ac.abort();
    }
  });

  it('task-6772: SharedWorker read coalescer + <=4 semaphore enforces auth/method/error/abort isolation & graceful non-SW fallback', async () => {
    const [
      { DEFAULT_MAX_CONCURRENT_READS, buildReadCoalesceKey, createReadCoalescer, createSseMuxHub },
      { createImpClient, createSharedReadCoalescer },
    ] = await Promise.all([
      import('../core/host/dist/sse_worker.js'),
      import('../core/host/dist/client.js'),
    ]);
    assert.equal(DEFAULT_MAX_CONCURRENT_READS, 4);

    // Key rules: only GET/HEAD; skip mutations, SSE streams, Range, cross-origin; separate auth/headers/credentials/cache/scope.
    for (const m of ['POST', 'PUT', 'PATCH', 'DELETE', 'OPTIONS']) {
      assert.equal(buildReadCoalesceKey('/api/waiting', { method: m }, 'https://app.test'), null);
    }
    assert.equal(buildReadCoalesceKey('/api/events', undefined, 'https://app.test', '', '/api'), null);
    assert.equal(buildReadCoalesceKey('/api/agents/w1/trajectory', undefined, 'https://app.test', '', '/api'), null);
    assert.equal(buildReadCoalesceKey('/api/waiting', { headers: { accept: 'text/event-stream' } }, 'https://app.test'), null);
    assert.equal(buildReadCoalesceKey('/api/blobs/x', { headers: { range: 'bytes=0-99' } }, 'https://app.test'), null);
    assert.equal(buildReadCoalesceKey('https://evil.test/api/waiting', undefined, 'https://app.test'), null);
    assert.equal(buildReadCoalesceKey('/shell.html', undefined, 'https://app.test', '', '/api'), null);
    const kBase = buildReadCoalesceKey('/api/waiting#frag1', { headers: { 'X-B': '2', 'x-a': '1' } }, 'https://app.test', 's1', '/api');
    const kSame = buildReadCoalesceKey('/api/waiting#frag2', { headers: { 'x-a': '1', 'x-b': '2' }, priority: 'low' }, 'https://app.test', 's1', '/api');
    assert.ok(kBase && kBase === kSame, 'header-order & fragment-normalized reads must share one key');
    assert.notEqual(kBase, buildReadCoalesceKey('/api/waiting', { headers: { 'x-a': '1', 'x-b': '2', authorization: 'Bearer t' } }, 'https://app.test', 's1', '/api'));
    assert.notEqual(kBase, buildReadCoalesceKey('/api/waiting', { headers: { 'x-a': '1', 'x-b': '2' } }, 'https://app.test', 's2', '/api'));
    assert.notEqual(kBase, buildReadCoalesceKey('/api/waiting', { headers: { 'x-a': '1', 'x-b': '2' }, cache: 'no-store' }, 'https://app.test', 's1', '/api'));
    assert.notEqual(kBase, buildReadCoalesceKey('/api/waiting', { headers: { 'x-a': '1', 'x-b': '2' }, method: 'HEAD' }, 'https://app.test', 's1', '/api'));

    // Cross-tab hub + 5 SharedReadCoalescer tabs: 1 origin GET, <=4 concurrency, partial/all abort (active + queued), non-sticky error, crash fallback.
    let inFlight = 0;
    let peak = 0;
    const hits = new Map<string, number>();
    const aborted = new Set<string>();
    const gates = new Map<string, { ok: (r: Response) => void; no: (e: Error) => void }>();
    const originFetch = (async (input: string | URL | Request, init?: RequestInit) => {
      const url = String(input);
      const n = (hits.get(url) ?? 0) + 1;
      hits.set(url, n);
      inFlight++;
      if (inFlight > peak) peak = inFlight;
      return await new Promise<Response>((ok, no) => {
        const done = (fn: () => void): void => { inFlight--; fn(); };
        init?.signal?.addEventListener('abort', () => { aborted.add(url); done(() => no(Object.assign(new Error('Aborted'), { name: 'AbortError' }))); }, { once: true });
        gates.set(`${url}#${n}`, { ok: (r) => done(() => ok(r)), no: (e) => done(() => no(e)) });
      });
    }) as typeof fetch;

    const openPorts: MessagePort[] = [];
    const hub = createSseMuxHub({ fetch: originFetch, maxConcurrentReads: 4, heartbeatMs: 0 });
    const makeWorker = () => {
      const ch = new MessageChannel();
      openPorts.push(ch.port1, ch.port2);
      hub.attachPort(ch.port1 as unknown as Parameters<typeof hub.attachPort>[0]);
      return { onerror: null, port: ch.port2 as unknown as import('../core/host/client.ts').ReadWorkerLike['port'] };
    };
    const tabs = Array.from({ length: 5 }, () => createImpClient({
      createSharedWorker: makeWorker,
    }));
    try {
      assert.deepEqual(tabs.map((t) => t.readMode), ['shared-worker', 'shared-worker', 'shared-worker', 'shared-worker', 'shared-worker']);

      const hop = (): Promise<void> => new Promise((r) => setTimeout(r, 8));
      // 5-tab identical GET -> 1 origin fetch, independent Response bodies.
      const sameP = tabs.map((t) => t.json<{ n: number }>('/api/tasks/summary'));
      await hop();
      assert.equal(hits.get('/api/tasks/summary'), 1);
      gates.get('/api/tasks/summary#1')!.ok(new Response(JSON.stringify({ n: 7 }), { status: 200 }));
      assert.deepEqual(await Promise.all(sameP), [{ n: 7 }, { n: 7 }, { n: 7 }, { n: 7 }, { n: 7 }]);

      // 9 distinct slow GETs -> at most 4 in-flight at any instant; queued #9 fully aborted before dispatch never hits origin!
      peak = 0;
      const qAc = new AbortController();
      const slowP = Array.from({ length: 8 }, (_, k) => tabs[k % 5]!.json<{ k: number }>(`/api/s/${k}`));
      const queuedP = tabs[4]!.json('/api/s/queued', { signal: qAc.signal });
      await hop();
      assert.equal(inFlight, 4);
      qAc.abort();
      await assert.rejects(queuedP, (e: Error) => e.name === 'AbortError');
      for (let k = 0; k < 8; k++) {
        await hop();
        assert.ok(inFlight <= 4, `inFlight ${inFlight} > 4`);
        gates.get(`/api/s/${k}#1`)!.ok(new Response(JSON.stringify({ k }), { status: 200 }));
      }
      assert.deepEqual((await Promise.all(slowP)).map((x) => x.k), [0, 1, 2, 3, 4, 5, 6, 7]);
      assert.equal(peak, 4);
      assert.equal(hits.get('/api/s/queued'), undefined, 'queued read aborted by all callers must never hit origin');

      // Partial vs full abort on an active in-flight read across tabs.
      const a1 = new AbortController();
      const a2 = new AbortController();
      const p1 = tabs[0]!.json('/api/ab1', { signal: a1.signal });
      const p2 = tabs[1]!.json<{ ok: boolean }>('/api/ab1', { signal: a2.signal });
      await hop();
      a1.abort();
      await assert.rejects(p1, (e: Error) => e.name === 'AbortError');
      await hop();
      assert.equal(aborted.has('/api/ab1'), false, 'partial abort must keep origin fetch alive');
      gates.get('/api/ab1#1')!.ok(new Response('{"ok":true}', { status: 200 }));
      assert.deepEqual(await p2, { ok: true });

      const b1 = new AbortController();
      const b2 = new AbortController();
      const pb1 = tabs[0]!.json('/api/ab2', { signal: b1.signal });
      const pb2 = tabs[1]!.json('/api/ab2', { signal: b2.signal });
      await hop();
      b1.abort();
      b2.abort();
      await assert.rejects(pb1, (e: Error) => e.name === 'AbortError');
      await assert.rejects(pb2, (e: Error) => e.name === 'AbortError');
      await hop();
      assert.equal(aborted.has('/api/ab2'), true, 'all-caller abort must cancel origin fetch');

      // Network rejection is never cached/sticky across retry.
      const errP = [tabs[0]!.json('/api/neterr'), tabs[1]!.json('/api/neterr')];
      await hop();
      gates.get('/api/neterr#1')!.no(new TypeError('boom'));
      for (const p of errP) await assert.rejects(p, /boom/);
      const retryP = tabs[0]!.json<{ ok: boolean }>('/api/neterr');
      await hop();
      assert.equal(hits.get('/api/neterr'), 2);
      gates.get('/api/neterr#2')!.ok(new Response('{"ok":true}', { status: 200 }));
      assert.deepEqual(await retryP, { ok: true });

    // Graceful fallback when SharedWorker throws or fails mid-flight.
    const fb = createSharedReadCoalescer({
      useSharedWorker: true,
      workerUrl: '/core/host/sse_worker.js',
      createSharedWorker: () => { throw new Error('SecurityError'); },
      fetch: async () => new Response('{"fallback":true}', { status: 200 }),
    });
    const fbRes = await fb.fetch('/api/ok');
    assert.equal(fb.mode, 'in-tab');
    assert.deepEqual(await fbRes.json(), { fallback: true });
    fb.dispose();
    const standalone = createReadCoalescer({ fetch: async () => new Response('ok', { status: 200 }) });
    assert.equal(standalone.maxConcurrent, 4);
    standalone.dispose();
    } finally {
      hub.dispose();
      for (const p of openPorts) p.close();
    }
  });

  it('task-6772: SSE chrome_summary + WatchFilter + redacted PluginSyncStatus with zero plugin sync.lastSeq bypasses', async () => {
    const [
      { readdirSync, readFileSync },
      { dirname, join, resolve },
      { fileURLToPath },
      { buildEventsUrl, createSseMuxHub },
      { createStoreTransport },
      { createPluginSyncSignal, guardState, mountDocument },
      { signal, effect },
    ] = await Promise.all([
      import('node:fs'),
      import('node:path'),
      import('node:url'),
      import('../core/host/dist/sse_worker.js'),
      import('../core/host/dist/store.js'),
      import('../core/dist/mount.js'),
      import('../core/dist/reactive.js'),
    ]);

    // 1. WatchFilter + chrome_summary URL encoding and cross-tab replay to newly subscribing tab.
    const url = buildEventsUrl('/api/events', [{ storeId: 'default', storeUid: 'a'.repeat(32), sinceSeq: 5, schemaVersion: 1 }], {
      chromeSummary: true,
      watchFilter: { includePrefixes: ['task:', 'msg:'], excludePrefixes: ['agent:'], includeTags: ['open'], excludeTags: ['heartbeat'] },
    });
    const sp = new URL(url, 'https://app.test').searchParams;
    assert.equal(sp.get('chrome_summary'), '1');
    assert.equal(sp.get('include_prefixes'), 'task:,msg:');
    assert.equal(sp.get('exclude_prefixes'), 'agent:');
    assert.equal(sp.get('include_tags'), 'open');
    assert.equal(sp.get('exclude_tags'), 'heartbeat');

    const listeners = new Map<string, ((ev: MessageEvent) => void)[]>();
    const openedUrls: string[] = [];
    const hub = createSseMuxHub({
      heartbeatMs: 0,
      createEventSource(u) {
        openedUrls.push(u);
        const es = {
          onopen: null as ((ev: Event) => void) | null,
          onerror: null as ((ev: Event) => void) | null,
          addEventListener(type: string, fn: (ev: MessageEvent) => void) {
            listeners.set(type, [...(listeners.get(type) ?? []), fn]);
          },
          close() { listeners.clear(); },
        };
        queueMicrotask(() => es.onopen?.(new Event('open')));
        return es;
      },
    });
    const swPorts: MessagePort[] = [];
    const mkSw = () => {
      const ch = new MessageChannel();
      swPorts.push(ch.port1, ch.port2);
      hub.attachPort(ch.port1 as unknown as Parameters<typeof hub.attachPort>[0]);
      return { onerror: null, port: ch.port2 as unknown as import('../core/host/store.ts').SharedWorkerLike['port'] };
    };
    const waitUntil = async (pred: () => boolean, label: string, timeoutMs = 1_000): Promise<void> => {
      const deadline = Date.now() + timeoutMs;
      while (!pred()) {
        if (Date.now() >= deadline) throw new Error(`waitUntil(${label}) timed out after ${timeoutMs}ms`);
        await sleep(3);
      }
    };
    const ac = new AbortController();
    const s1: unknown[] = [];
    const s2: unknown[] = [];
    const tr1 = createStoreTransport({ createSharedWorker: mkSw, watchFilter: { excludePrefixes: ['agent:'] }, onChromeSummary: (s) => s1.push(s) });
    let tr2: ReturnType<typeof createStoreTransport> | null = null;
    try {
      tr1.connect({ storeId: 'default', storeUid: null, sinceSeq: 0, schemaVersion: 1 }, () => {}, ac.signal);
      await waitUntil(() => openedUrls.length >= 1, 'tr1 opened SSE stream');
      assert.equal(openedUrls.length, 1);
      assert.match(openedUrls[0]!, /chrome_summary=1/);
      assert.match(openedUrls[0]!, /exclude_prefixes=agent%3A/);
      for (const fn of listeners.get('chrome_summary') ?? []) {
        fn({ data: JSON.stringify({ seq: 9, store_id: 'default', waiting_count: 2, waiting_for_me_count: 1, open_approvals: 3, active_tasks: 11, tasks: { active_count: 11 } }), lastEventId: '' } as MessageEvent);
      }
      // Second tab subscribing later receives the cached `chrome_summary` immediately with 0 extra SSE streams or HTTP GETs.
      tr2 = createStoreTransport({ createSharedWorker: mkSw, watchFilter: { excludePrefixes: ['agent:'] }, onChromeSummary: (s) => s2.push(s) });
      tr2.connect({ storeId: 'default', storeUid: null, sinceSeq: 0, schemaVersion: 1 }, () => {}, ac.signal);
      await waitUntil(() => s1.length >= 1 && s2.length >= 1, 'both tabs received chrome_summary');
      await sleep(10);
      assert.equal(openedUrls.length, 1);
      assert.equal(s1.length, 1);
      assert.deepEqual(s2, s1);
    } finally {
      ac.abort();
      tr1.close();
      tr2?.close();
      hub.dispose();
      for (const p of swPorts) p.close();
    }

    // 2. Redacted `PluginSyncStatus` + `guardState` + `mountDocument` `$sync.lastSeq` hiding,
    //    while preserving `lastSyncedAt` ONLY in `phase === 'offline'` for offline staleness clocks.
    const rawSync = signal({
      storeId: 'default',
      phase: 'live' as 'live' | 'reconnecting' | 'offline',
      lastSeq: 100, pendingCount: 0,
      conflictCount: 0, unknownCount: 0, lastSyncedAt: 9999 as number | null, storeEpoch: 1,
    });
    const ps = createPluginSyncSignal(rawSync);
    let fires = 0;
    const off = effect(() => { void ps.value; fires++; });
    assert.equal(fires, 1);
    assert.equal('lastSeq' in ps.value, false);
    assert.equal('lastSyncedAt' in ps.value, false);
    assert.equal(ps.value.storeEpoch, 1);
    for (let i = 101; i <= 125; i++) rawSync.value = { ...rawSync.value, lastSeq: i, lastSyncedAt: 9999 + i };
    assert.equal(fires, 1, 'live lastSeq/lastSyncedAt heartbeats must never wake plugin sync subscribers');
    rawSync.value = { ...rawSync.value, storeEpoch: 2 };
    assert.equal(fires, 2, 'storeEpoch reset still notifies plugins cleanly');
    rawSync.value = { ...rawSync.value, phase: 'reconnecting', lastSyncedAt: 12_000 };
    assert.equal(fires, 3);
    assert.equal('lastSyncedAt' in ps.value, false, 'non-offline phases keep lastSyncedAt omitted');
    rawSync.value = { ...rawSync.value, phase: 'offline', lastSyncedAt: 12_000 };
    assert.equal(fires, 4);
    assert.equal(ps.value.lastSyncedAt, 12_000, 'offline phase exposes frozen lastSyncedAt');
    rawSync.value = { ...rawSync.value, phase: 'offline', lastSeq: 130, lastSyncedAt: 15_000 };
    assert.equal(fires, 5, 'offline lastSyncedAt advance updates staleness clock');
    assert.equal(ps.value.lastSyncedAt, 15_000);
    assert.equal('lastSeq' in ps.value, false);
    rawSync.value = { ...rawSync.value, phase: 'live', lastSeq: 131, lastSyncedAt: 16_000 };
    assert.equal(fires, 6);
    assert.equal('lastSyncedAt' in ps.value, false, 'returning live strips lastSyncedAt again');
    off();
    const gs = guardState({ sync: rawSync, mutate: async () => ({}), local: (_s, _k, fb) => signal(fb) }, { capabilities: ['ui.read'] });
    assert.equal('lastSeq' in gs.sync!.value, false);
    void mountDocument;

    // 2b. P2-1/P2-2/P2-3 & P1-3 regressions: stream/manual-redirect exclusions, pre-es monotone init,
    //     pre-connect `fence()`, `chrome_summary` + in-flight read wipe on `auth_required`/`pause_auth`,
    //     and `delete_node.tags` + `set_tags.delta` propagation.
    const { buildReadCoalesceKey, createSharedReadCoalescer } = await import('../core/host/dist/client.js');
    const createPortPair = () => {
      const client = {
        onmessage: null as ((ev: MessageEvent) => void) | null,
        postMessage(data: unknown) { worker.onmessage?.({ data } as MessageEvent); },
        start() {},
        close() { client.onmessage = null; },
      };
      const worker: MuxPort = {
        onmessage: null,
        postMessage(data: SseWorkerMsg) { client.onmessage?.({ data } as MessageEvent); },
        start() {},
        close() { worker.onmessage = null; },
      };
      return { client, worker, close() { client.close(); worker.close?.(); } };
    };
    assert.equal(buildReadCoalesceKey('/api/dev/rebuild/stream', undefined, 'http://localhost', undefined, '/api'), null);
    assert.equal(buildReadCoalesceKey('/api/v1/dev/rebuild/stream', undefined, 'http://localhost', undefined, '/api'), null);
    assert.equal(buildReadCoalesceKey('/api/tasks', { redirect: 'manual' }, 'http://localhost', undefined, '/api'), null);
    {
      // Multi-tab pre-subscribe `init`: `chromeSummary` stays `true` (never downgraded by a second tab)
      // and mismatched `watchFilter` widens to unfiltered before the first EventSource opens.
      const preStreams: FakeEventSource[] = [];
      const preHub = createSseMuxHub({
        createEventSource: (u) => { const es = new FakeEventSource(u); preStreams.push(es); return es; },
        probeAuth: async () => false,
        heartbeatMs: 0,
      });
      const [pa, pb] = [createPortPair(), createPortPair()];
      preHub.attachPort(pa.worker);
      preHub.attachPort(pb.worker);
      pa.client.postMessage({ type: 'init', chromeSummary: true, watchFilter: { excludePrefixes: ['agent:'] } });
      pb.client.postMessage({ type: 'init', chromeSummary: false, watchFilter: { excludePrefixes: ['blob:'] } });
      pa.client.postMessage({ type: 'subscribe', tabId: 'ta', cursors: [{ storeId: 'default', storeUid: 'u1', sinceSeq: 1 }] });
      assert.equal(preStreams.length, 1);
      assert.match(preStreams[0]!.url, /chrome_summary=1/, 'second pre-es init must not downgrade chromeSummary');
      assert.doesNotMatch(preStreams[0]!.url, /exclude_prefixes=/, 'mismatched pre-es watchFilter must widen to unfiltered');
      preHub.dispose();
      pa.close();
      pb.close();
    }
    {
      // Pre-connect `fence()` (`!cn`): Tab B mutates before its first GET, so its first GET sends `rfence`
      // before `rget` and never joins Tab A's stale pre-mutation in-flight GET.
      let originCalls = 0;
      const resolvers: Array<(body: string) => void> = [];
      const fHub = createSseMuxHub({
        baseOrigin: 'http://localhost',
        heartbeatMs: 0,
        fetch: (async () => {
          originCalls++;
          const body = await new Promise<string>((r) => resolvers.push(r));
          return new Response(body, { status: 200 });
        }) as typeof fetch,
      });
      const fPorts: Array<ReturnType<typeof createPortPair>> = [];
      const mkSw = () => { const p = createPortPair(); fPorts.push(p); fHub.attachPort(p.worker); return { port: p.client }; };
      const tabA = createSharedReadCoalescer({ baseOrigin: 'http://localhost', createSharedWorker: mkSw });
      const tabB = createSharedReadCoalescer({ baseOrigin: 'http://localhost', createSharedWorker: mkSw });
      const pA = tabA.fetch('http://localhost/api/tasks').then((r) => r.text());
      await new Promise((r) => setTimeout(r, 5));
      assert.equal(originCalls, 1);
      tabB.fence(); // `!cn` on tabB — must latch and emit `rfence` before tabB's first `rget`
      const pB = tabB.fetch('http://localhost/api/tasks').then((r) => r.text());
      await new Promise((r) => setTimeout(r, 5));
      assert.equal(originCalls, 2, 'latched pre-connect fence must prevent joining stale in-flight GET');
      resolvers[0]!('stale-v1');
      resolvers[1]!('fresh-v2');
      assert.deepEqual([await pA, await pB], ['stale-v1', 'fresh-v2']);
      tabA.dispose();
      tabB.dispose();
      fHub.dispose();
      for (const p of fPorts) p.close();
    }
    {
      // P1-3: `auth_required` (via `probeAuth`) AND `pause_auth` both wipe cached `chrome_summary` and
      // fence in-flight reads so a new session never sees the prior principal's summary or in-flight GET.
      let needAuth = true;
      let readCalls = 0;
      const readGates: Array<(body: string) => void> = [];
      const authStreams: FakeEventSource[] = [];
      const aHub = createSseMuxHub({
        baseOrigin: 'http://localhost',
        createEventSource: (u) => { const es = new FakeEventSource(u); authStreams.push(es); return es; },
        probeAuth: async () => needAuth,
        fetch: (async () => {
          readCalls++;
          const body = await new Promise<string>((r) => readGates.push(r));
          return new Response(body, { status: 200 });
        }) as typeof fetch,
        heartbeatMs: 0,
      });
      const [p1, p2, p3] = [createPortPair(), createPortPair(), createPortPair()];
      const recv = (p: ReturnType<typeof createPortPair>): unknown[] => {
        const out: unknown[] = [];
        p.client.onmessage = (ev) => out.push(ev.data);
        return out;
      };
      const [m1, m2, m3] = [recv(p1), recv(p2), recv(p3)];
      aHub.attachPort(p1.worker);
      aHub.attachPort(p2.worker);
      aHub.attachPort(p3.worker);
      p1.client.postMessage({ type: 'init', chromeSummary: true });
      p1.client.postMessage({ type: 'subscribe', tabId: 't1', cursors: [{ storeId: 'default', storeUid: 'u1', sinceSeq: 1 }] });
      authStreams[0]!.open();
      authStreams[0]!.emit('chrome_summary', {
        seq: 2, store_id: 'default', waiting_count: 3, waiting_for_me_count: 2, open_approvals: 1, active_tasks: 4,
        tasks: { count: 2, viewer: 'human:alice' },
      });
      assert.equal(m1.filter((m) => (m as { type?: string }).type === 'chrome_summary').length, 1);
      // Start an in-flight GET before auth drops, then trigger `needAuth` on SSE error.
      p1.client.postMessage({ type: 'rget', id: 'r1', tabId: 't1', u: 'http://localhost/api/tasks/summary', i: { method: 'GET', credentials: 'same-origin' } });
      await new Promise((r) => setTimeout(r, 5));
      assert.equal(readCalls, 1);
      authStreams[0]!.fail();
      await new Promise((r) => setTimeout(r, 10));
      p2.client.postMessage({ type: 'rget', id: 'r2', tabId: 't2', u: 'http://localhost/api/tasks/summary', i: { method: 'GET', credentials: 'same-origin' } });
      await new Promise((r) => setTimeout(r, 5));
      assert.equal(readCalls, 2, 'auth_required must fence pre-auth in-flight GETs');
      readGates[0]!('alice-secret');
      readGates[1]!('bob-fresh');
      // Resume auth as Bob: subscribing p2 before new `chrome_summary` arrives must replay 0 stale summaries.
      needAuth = false;
      p1.client.postMessage({ type: 'resume_auth' });
      authStreams[1]!.open();
      p2.client.postMessage({ type: 'subscribe', tabId: 't2', cursors: [{ storeId: 'default', storeUid: 'u1', sinceSeq: 2 }] });
      assert.equal(m2.filter((m) => (m as { type?: string }).type === 'chrome_summary').length, 0, 'auth_required must wipe cached chrome_summary');
      // Seed summary again, then send explicit `pause_auth` (logout / 401 commit) -> also wipes summary & fences reads.
      authStreams[1]!.emit('chrome_summary', {
        seq: 3, store_id: 'default', waiting_count: 1, waiting_for_me_count: 1, open_approvals: 0, active_tasks: 1,
        tasks: { count: 1, viewer: 'human:bob' },
      });
      p2.client.postMessage({ type: 'rget', id: 'r3', tabId: 't2', u: 'http://localhost/api/waiting', i: { method: 'GET', credentials: 'same-origin' } });
      await new Promise((r) => setTimeout(r, 5));
      assert.equal(readCalls, 3);
      p2.client.postMessage({ type: 'pause_auth' });
      p3.client.postMessage({ type: 'rget', id: 'r4', tabId: 't3', u: 'http://localhost/api/waiting', i: { method: 'GET', credentials: 'same-origin' } });
      await new Promise((r) => setTimeout(r, 5));
      assert.equal(readCalls, 4, 'pause_auth must fence pre-logout in-flight GETs');
      readGates[2]!('bob-waiting');
      readGates[3]!('carol-waiting');
      p2.client.postMessage({ type: 'resume_auth' });
      authStreams[2]!.open();
      p3.client.postMessage({ type: 'subscribe', tabId: 't3', cursors: [{ storeId: 'default', storeUid: 'u1', sinceSeq: 3 }] });
      assert.equal(m3.filter((m) => (m as { type?: string }).type === 'chrome_summary').length, 0, 'pause_auth must wipe cached chrome_summary');
      aHub.dispose();
      p1.close(); p2.close(); p3.close();
    }
    {
      // P1-1/P1-4 transport propagation: `node.tags_removed` carries `delta` and `node.deleted` carries inline `tags`.
      const opStreams: FakeEventSource[] = [];
      const got: InboundSyncEvent[] = [];
      const opAc = new AbortController();
      const opTr = createStoreTransport({
        useSharedWorker: false,
        createEventSource: (u) => { const es = new FakeEventSource(u); opStreams.push(es); return es; },
        probeAuth: async () => false,
      });
      opTr.connect({ storeId: 'default', storeUid: 'u1', sinceSeq: 1 }, (ev) => got.push(ev), opAc.signal);
      opStreams[0]!.open();
      opStreams[0]!.emit('store_event', {
        store_id: 'default', seq: 2, kind: 'node.tags_removed', actor: 'human:a', target: 'agent:w1',
        payload: { id: 'agent:w1', tags: ['actor', 'agent'], delta: ['waiting:human'], version: 3 }, created_at: 20,
      });
      opStreams[0]!.emit('store_event', {
        store_id: 'default', seq: 3, kind: 'node.deleted', actor: 'human:a', target: 'card-9',
        payload: { id: 'card-9', tags: ['task', 'status:todo'], version: 4 }, created_at: 21,
      });
      await new Promise((r) => setTimeout(r, 15));
      const ops = got.flatMap((e) => (e.kind === 'delta' ? e.ops : []));
      assert.deepEqual(ops, [
        { kind: 'set_tags', id: 'agent:w1', tags: ['actor', 'agent'], delta: ['waiting:human'], version: 3, updated_at: 20 },
        { kind: 'delete_node', id: 'card-9', tags: ['task', 'status:todo'], version: 4 },
      ]);
      opAc.abort();
      opTr.close();
    }

    // 3. Structural repo scan (Edge Case 4): 0 first-party plugin UI source files read raw `sync.lastSeq` / `lastSyncedAt`.
    const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..', '..');
    const pluginsDir = join(repoRoot, 'packages');
    const offenders: string[] = [];
    const walk = (dir: string): void => {
      for (const ent of readdirSync(dir, { withFileTypes: true })) {
        if (ent.name === 'dist' || ent.name === 'tests' || ent.name === 'node_modules') continue;
        const full = join(dir, ent.name);
        if (ent.isDirectory()) walk(full);
        else if (ent.name.endsWith('.ts') && !ent.name.endsWith('.test.ts')) {
          const src = readFileSync(full, 'utf8');
          if (/\.sync\b[^\n;]{0,60}\.\s*(?:lastSeq|lastSyncedAt)\b|\b(?:lastSeq|lastSyncedAt)\s*[:}]?\s*=\s*[^\n;]*\.sync\b/.test(src)) {
            offenders.push(full.slice(repoRoot.length + 1));
          }
        }
      }
    };
    // `workbench` is the host shell managing internal `SyncStatus`; `flywheel` is scoped separately (`task-6765`)
    // and receives the redacted `PluginSyncStatus` (`lastSeq: undefined`) at runtime via `pluginUiState`/`guardState`.
    try { walk(join(repoRoot, 'agent', 'ui')); } catch { /* plugin has no ui/ */ }
    for (const ent of readdirSync(pluginsDir, { withFileTypes: true })) {
      if (!ent.isDirectory() || ent.name === 'workbench' || ent.name === 'flywheel') continue;
      const uiDir = join(pluginsDir, ent.name, 'ui');
      try { walk(uiDir); } catch { /* plugin has no ui/ */ }
    }
    assert.deepEqual(offenders, [], `first-party plugin UIs must never subscribe to raw sync.lastSeq: ${offenders.join(', ')}`);
  });
});

describe('task-6791 R2 regressions: bodyOmitted set_tags, causal eviction & split-chunk cold-boot gap_exceeded', () => {
  it('emits bodyOmitted set_tags, evicts unwatched nodes/rows in strict causal seq order, and dedupes split-chunk boot resync', async () => {
    const { createState } = await import('../core/dist/state.js');
    const { effect } = await import('../core/dist/reactive.js');
    const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
    const reads: unknown[] = [];
    const streams: FakeEventSource[] = [];
    const rawDeltas: InboundSyncEvent[] = [];
    let headSeq = 2500;
    const serverNodes = new Map<string, Record<string, unknown>>([
      ['art:1', { id: 'art:1', tags: ['artifact'], owner: 'human:a', body: { title: 'v1' }, version: 1, updated_at: 10 }],
      ['n:watch', { id: 'n:watch', tags: ['note'], owner: 'human:a', body: { text: 'watched' }, version: 1, updated_at: 11 }],
    ]);
    let snapGate: Promise<void> | null = null;
    const evalOne = (q: Record<string, unknown>): unknown => {
      if ('Nodes' in q) return { Nodes: [...serverNodes.values()].filter((n) => (n['tags'] as string[]).includes('artifact')) };
      if ('Node' in q) {
        const id = (q['Node'] as { id: string }).id;
        return { Node: serverNodes.get(id) ?? null };
      }
      if ('TableQuery' in q) return { TableRows: [] };
      return {};
    };
    const baseTr = createStoreTransport({
      useSharedWorker: false,
      createEventSource: (u) => { const es = new FakeEventSource(u); streams.push(es); return es; },
      probeAuth: async () => false,
      fetch: (async (_u: RequestInfo | URL, init?: RequestInit) => {
        const body = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
        reads.push(body);
        if (snapGate) await snapGate;
        const headers = {
          'content-type': 'application/json',
          'x-imp-store-seq': String(headSeq),
          'x-imp-store-uid': 'uid-r2',
          'x-imp-store-schema-version': '1',
          'x-imp-store-floor-seq': '500',
        };
        if ('Snapshot' in body) {
          const subs = (body['Snapshot'] as { reads: Record<string, unknown>[] }).reads;
          return new Response(JSON.stringify({
            Snapshot: { store_uid: 'uid-r2', schema_version: 1, seq: headSeq, events_floor_seq: 500, results: subs.map(evalOne) },
          }), { status: 200, headers });
        }
        return new Response(JSON.stringify(evalOne(body)), { status: 200, headers });
      }) as typeof fetch,
    });
    const tr: typeof baseTr = {
      ...baseTr,
      connect(cur, onEv, sig) {
        baseTr.connect(cur, (ev) => { if (ev.kind === 'delta') rawDeltas.push(ev); onEv(ev); }, sig);
      },
    };
    const qAc = new AbortController();
    const state = createState({ instanceId: 'r2-a', storeId: 'default', transport: tr });
    const qArt = state.query({ kind: 'nodes', tags: ['artifact'], limit: 20 }, { signal: qAc.signal });
    let watchedVal: unknown = null;
    const stopNode = effect(() => { watchedVal = state.node('n:watch').value?.body['text'] ?? null; });
    try {
    await sleep(0);
    assert.equal(streams.length, 1);
    streams[0]!.open();

    // P1-3: Cold-boot hello(head_seq=2500, max_gap=2000) finishes Snapshot #1 BEFORE trailing split-chunk
    // resync(gap_exceeded, head_seq=2500) arrives — must still issue only 1 Snapshot and load watched handles.
    streams[0]!.emit('hello', {
      store_id: 'default', store_uid: 'uid-r2', schema_version: 1,
      head_seq: 2500, events_floor_seq: 500, max_gap: 2000,
    });
    await sleep(15);
    assert.equal(reads.length, 1, `expected 1 boot Snapshot, got ${JSON.stringify(reads)}`);
    assert.equal(watchedVal, 'watched', 'cold-boot hello must also load watched node handles');
    assert.deepEqual(qArt.value.items.map((n) => n.id), ['art:1']);
    streams[0]!.emit('resync', {
      store_id: 'default', reason: 'gap_exceeded', store_uid: 'uid-r2',
      schema_version: 1, head_seq: 2500, events_floor_seq: 500,
    });
    await sleep(15);
    assert.equal(reads.length, 1, 'trailing split-chunk same-head resync(gap_exceeded) must not trigger Snapshot #2');

    // P1-1 + P1-2: Same-microtask inline put followed by body_omitted tag-strip evicts in strict causal order
    // (0 /api/read Node fetches, 0 stale zombies) AND emits metadata-only set_tags(bodyOmitted: true) for
    // subscribeStoreDelta consumers (Swarm/Tasks/Views/Waiting).
    streams[0]!.emit('store_event', {
      store_id: 'default', seq: 2501, kind: 'node.put', actor: 'agent:w1', target: 'art:zombie',
      payload: { id: 'art:zombie', tags: ['artifact'], owner: 'agent:w1', body: { title: 'v1' }, version: 1 }, created_at: 100,
    });
    streams[0]!.emit('store_event', {
      store_id: 'default', seq: 2502, kind: 'node.put', actor: 'agent:w1', target: 'art:zombie',
      payload: { id: 'art:zombie', tags: ['archived_only'], owner: 'agent:w1', body_omitted: true, version: 2 }, created_at: 101,
    });
    streams[0]!.emit('store_event', {
      store_id: 'default', seq: 2503, kind: 'node.put', actor: 'human:a', target: 'art:1',
      payload: { id: 'art:1', tags: ['artifact'], owner: 'human:a', body: { title: 'v2' }, version: 2 }, created_at: 102,
    });
    streams[0]!.emit('store_event', {
      store_id: 'default', seq: 2504, kind: 'node.put', actor: 'human:a', target: 'art:1',
      payload: { id: 'art:1', tags: ['archived_only'], owner: 'human:a', body_omitted: true, version: 3 }, created_at: 103,
    });
    // Large >16 KiB chat post (unwatched by state.query) emits set_tags(bodyOmitted: true) with 0 core /api/read fetches.
    streams[0]!.emit('store_event', {
      store_id: 'default', seq: 2505, kind: 'node.put', actor: 'human:a', target: 'msg:big',
      payload: { id: 'msg:big', tags: ['message', 'channel:main'], owner: 'human:a', body_omitted: true, version: 1, updated_at: 104 }, created_at: 104,
    });
    // Reverse order: body_omitted tag-strip followed by inline re-add must NOT tombstone-suppress v2.
    streams[0]!.emit('store_event', {
      store_id: 'default', seq: 2506, kind: 'node.put', actor: 'human:a', target: 'art:readd',
      payload: { id: 'art:readd', tags: ['archived_only'], owner: 'human:a', body_omitted: true, version: 1 }, created_at: 105,
    });
    streams[0]!.emit('store_event', {
      store_id: 'default', seq: 2507, kind: 'node.put', actor: 'human:a', target: 'art:readd',
      payload: { id: 'art:readd', tags: ['artifact'], owner: 'human:a', body: { title: 'back' }, version: 2 }, created_at: 106,
    });
    // Same-batch unwatched table row: inline put then row-less unwatched put evicts cleanly with 0 table_get reads.
    streams[0]!.emit('store_event', {
      store_id: 'default', seq: 2508, kind: 'table.put', actor: 'agent:w1', target: 'misc:1',
      payload: { table: 'misc', pk: '1', row: { columns: { id: { Text: '1' }, v: { Text: 'a' } }, version: 1 } }, created_at: 107,
    });
    streams[0]!.emit('store_event', {
      store_id: 'default', seq: 2509, kind: 'table.put', actor: 'agent:w1', target: 'misc:1',
      payload: { table: 'misc', pk: '1', version: 2 }, created_at: 108,
    });
    await sleep(15);
    assert.equal(reads.length, 1, `unwatched body_omitted/table events must issue 0 /api/read fetches: ${JSON.stringify(reads)}`);
    assert.deepEqual(qArt.value.items.map((n) => n.id), ['art:readd'], 'art:zombie and art:1 must be evicted in causal order');
    assert.equal(state.row('misc', '1').peek() ?? null, null, 'unwatched row-less table.put must evict stale cached row in causal order');
    const bigOp = rawDeltas.flatMap((d) => (d.kind === 'delta' ? d.ops : [])).find((o) => o.kind === 'set_tags' && o.id === 'msg:big');
    assert.deepEqual(bigOp, {
      kind: 'set_tags', id: 'msg:big', tags: ['message', 'channel:main'],
      version: 1, updated_at: 104, owner: 'human:a', bodyOmitted: true,
    });

    // Mid-resync body_omitted tag-strip buffered in `ef` evicts AFTER resync snapshot commits (plus second resync isn't swallowed).
    headSeq = 2510;
    serverNodes.set('art:1', { id: 'art:1', tags: ['artifact'], owner: 'human:a', body: { title: 'snap' }, version: 4, updated_at: 200 });
    let releaseSnap!: () => void;
    snapGate = new Promise<void>((r) => { releaseSnap = r; });
    streams[0]!.emit('resync', {
      store_id: 'default', reason: 'gap_exceeded', store_uid: 'uid-r2',
      schema_version: 1, head_seq: 2510, events_floor_seq: 500,
    });
    await sleep(5);
    assert.equal(reads.length, 2, 'subsequent higher-head resync(gap_exceeded) must not be swallowed');
    streams[0]!.emit('store_event', {
      store_id: 'default', seq: 2511, kind: 'node.put', actor: 'human:a', target: 'art:1',
      payload: { id: 'art:1', tags: ['archived_only'], owner: 'human:a', body_omitted: true, version: 5 }, created_at: 201,
    });
    await sleep(5);
    snapGate = null;
    releaseSnap();
    await sleep(20);
    assert.equal(qArt.value.items.some((n) => n.id === 'art:1'), false, 'mid-resync body_omitted tag-strip must evict after snapshot');
    assert.equal(reads.length, 2, 'mid-resync unwatched body_omitted must issue 0 Node reads');

    } finally {
      qAc.abort();
      stopNode();
      state.dispose();
      baseTr.close();
    }
    {
      const qAc2 = new AbortController();
      const r2: unknown[] = [];
      const s2: FakeEventSource[] = [];
      const tr2 = createStoreTransport({
        useSharedWorker: false,
        createEventSource: (u) => { const es = new FakeEventSource(u); s2.push(es); return es; },
        probeAuth: async () => false,
        fetch: (async () => {
          r2.push(1);
          return new Response(JSON.stringify({ Nodes: [] }), {
            status: 200,
            headers: { 'content-type': 'application/json', 'x-imp-store-seq': '5', 'x-imp-store-uid': 'u0', 'x-imp-store-schema-version': '1', 'x-imp-store-floor-seq': '0' },
          });
        }) as typeof fetch,
      });
      const st2 = createState({ instanceId: 'r2-b', storeId: 'default', transport: tr2 });
      const q2 = st2.query({ kind: 'nodes', tags: ['artifact'] }, { signal: qAc2.signal });
      const stop2 = effect(() => { void q2.value; });
      try {
        await sleep(0);
        s2[0]!.open();
        // maxGap: 0 => floor = max(0, 5 - 0) = 5 (not 0): first same-head gap_exceeded dedupes, second re-fetches, store_changed re-fetches.
        s2[0]!.emit('hello', { store_id: 'default', store_uid: 'u0', schema_version: 1, head_seq: 5, events_floor_seq: 0, max_gap: 0 });
        await sleep(10);
        assert.equal(st2.sync.value.lastSeq, 5, 'maxGap: 0 must compute floor=headSeq and advance cold-boot lastSeq');
        assert.equal(r2.length, 1);
        s2[0]!.emit('resync', { store_id: 'default', reason: 'gap_exceeded', store_uid: 'u0', schema_version: 1, head_seq: 5 });
        await sleep(10);
        assert.equal(r2.length, 1, 'first same-head gap_exceeded deduped');
        s2[0]!.emit('resync', { store_id: 'default', reason: 'gap_exceeded', store_uid: 'u0', schema_version: 1, head_seq: 5 });
        await sleep(10);
        assert.equal(r2.length, 2, 'second same-head gap_exceeded must not be swallowed');
        s2.at(-1)!.emit('resync', { store_id: 'default', reason: 'store_changed', store_uid: 'u1', schema_version: 1, head_seq: 5 });
        await sleep(10);
        assert.equal(r2.length, 3, 'store_changed must never be swallowed');
        // Even immediately after cold-boot-armed hello (y === 5), store_changed at same head_seq=5 is NOT swallowed.
        s2.at(-1)!.open();
        s2.at(-1)!.emit('hello', { store_id: 'default', store_uid: 'u2', schema_version: 1, head_seq: 5, events_floor_seq: 0, max_gap: 0 });
        await sleep(10);
        assert.equal(r2.length, 4);
        s2.at(-1)!.emit('resync', { store_id: 'default', reason: 'store_changed', store_uid: 'u3', schema_version: 1, head_seq: 5 });
        await sleep(10);
        assert.equal(r2.length, 5, 'store_changed with new storeUid at same headSeq must never be swallowed');
      } finally {
        stop2();
        qAc2.abort();
        st2.dispose();
        tr2.close();
      }
    }
  });

  it('forwards trimmed rev_epoch on SSE hello without multi-store bleed, replays cached x.m.revEpoch, and updates/drops on resync & rollback', async () => {
    const streams: FakeEventSource[] = [];
    const hub = createSseMuxHub({
      createEventSource: (u) => { const s = new FakeEventSource(u); streams.push(s); return s; },
      probeAuth: async () => false,
      heartbeatMs: 0,
    });
    const tMulti = makeMuxPortPair();
    const tOnlyB = makeMuxPortPair();
    hub.attachPort(tMulti.worker);
    hub.attachPort(tOnlyB.worker);
    tMulti.client.send({
      type: 'subscribe',
      tabId: 'tab-multi',
      cursors: [
        { storeId: 'a', storeUid: 'uid-a', sinceSeq: 1, schemaVersion: 1 },
        { storeId: 'b', storeUid: 'uid-b', sinceSeq: 1, schemaVersion: 1 },
        { storeId: 'c', storeUid: 'uid-c', sinceSeq: 1, schemaVersion: 1 },
        { storeId: 'd', storeUid: 'uid-d', sinceSeq: 1, schemaVersion: 1 },
      ],
    });
    tOnlyB.client.send({
      type: 'subscribe',
      tabId: 'tab-b',
      cursors: [{ storeId: 'b', storeUid: 'uid-b', sinceSeq: 1, schemaVersion: 1 }],
    });
    const s0 = streams[0]!;
    s0.emit('hello', {
      store_id: 'a', store_uid: 'uid-a', schema_version: 1, head_seq: 1, events_floor_seq: 0,
      rev_epoch: '  ep-a  ', boot_id: 'boot-1',
      stores: [
        { store_id: 'a', store_uid: 'uid-a', schema_version: 1, head_seq: 1, events_floor_seq: 0, rev_epoch: '  ep-a  ' },
        { store_id: 'b', store_uid: 'uid-b', schema_version: 1, head_seq: 1, events_floor_seq: 0 },
        { store_id: 'c', store_uid: 'uid-c', schema_version: 1, head_seq: 1, events_floor_seq: 0, rev_epoch: '   ' },
        { store_id: 'd', store_uid: 'uid-d', schema_version: 1, head_seq: 1, events_floor_seq: 0, rev_epoch: 'ep-d' },
      ],
    });

    // Secondary-only tab 'b' must NOT receive primary's revEpoch and must omit the key entirely.
    const onlyBHello = tOnlyB.client.msgs.find((m): m is Extract<SseWorkerMsg, { type: 'hello' }> => m.type === 'hello');
    assert.ok(onlyBHello);
    assert.equal(onlyBHello.hello.storeId, 'b');
    assert.equal('revEpoch' in onlyBHello.hello, false, 'secondary store omitting rev_epoch must not inherit primary revEpoch');

    // Late joiner (SharedWorker replay via x.m) gets cached revEpoch for 'a'/'d' and omitted key for 'b'/'c'.
    const lateA = makeMuxPortPair();
    hub.attachPort(lateA.worker);
    lateA.client.send({ type: 'subscribe', tabId: 'late-a', cursors: [{ storeId: 'a', storeUid: 'uid-a', sinceSeq: 1, schemaVersion: 1 }] });
    const lateAHello = lateA.client.msgs.find((m): m is Extract<SseWorkerMsg, { type: 'hello' }> => m.type === 'hello');
    assert.equal((lateAHello?.hello as { revEpoch?: string } | undefined)?.revEpoch, 'ep-a');
    lateA.client.send({ type: 'close', tabId: 'late-a' });

    const lateB = makeMuxPortPair();
    hub.attachPort(lateB.worker);
    lateB.client.send({ type: 'subscribe', tabId: 'late-b', cursors: [{ storeId: 'b', storeUid: 'uid-b', sinceSeq: 1, schemaVersion: 1 }] });
    const lateBHello = lateB.client.msgs.find((m): m is Extract<SseWorkerMsg, { type: 'hello' }> => m.type === 'hello');
    assert.ok(lateBHello);
    assert.equal('revEpoch' in lateBHello.hello, false, 'replayed x.m for store b must omit revEpoch');
    lateB.client.send({ type: 'close', tabId: 'late-b' });

    // Resync cache rules on x.m:
    // 1) gap_exceeded & cursor_ahead omitting rev_epoch preserve x.m.revEpoch.
    s0.emit('resync', { store_id: 'a', reason: 'gap_exceeded', store_uid: 'uid-a', schema_version: 1, head_seq: 5, events_floor_seq: 1 });
    s0.emit('resync', { store_id: 'a', reason: 'cursor_ahead', store_uid: 'uid-a', schema_version: 1, head_seq: 6, events_floor_seq: 1 });
    const lateAfterGap = makeMuxPortPair();
    hub.attachPort(lateAfterGap.worker);
    lateAfterGap.client.send({ type: 'subscribe', tabId: 'late-gap', cursors: [{ storeId: 'a', storeUid: 'uid-a', sinceSeq: 6, schemaVersion: 1 }] });
    const gapHello = lateAfterGap.client.msgs.find((m): m is Extract<SseWorkerMsg, { type: 'hello' }> => m.type === 'hello');
    assert.equal((gapHello?.hello as { revEpoch?: string } | undefined)?.revEpoch, 'ep-a');
    lateAfterGap.client.send({ type: 'close', tabId: 'late-gap' });

    // 2) resync carrying non-empty rev_epoch adopts it.
    s0.emit('resync', { store_id: 'a', reason: 'gap_exceeded', store_uid: 'uid-a', schema_version: 1, head_seq: 7, events_floor_seq: 1, rev_epoch: ' ep-a2 ' });
    const lateAfterAdopt = makeMuxPortPair();
    hub.attachPort(lateAfterAdopt.worker);
    lateAfterAdopt.client.send({ type: 'subscribe', tabId: 'late-adopt', cursors: [{ storeId: 'a', storeUid: 'uid-a', sinceSeq: 7, schemaVersion: 1 }] });
    const adoptHello = lateAfterAdopt.client.msgs.find((m): m is Extract<SseWorkerMsg, { type: 'hello' }> => m.type === 'hello');
    assert.equal((adoptHello?.hello as { revEpoch?: string } | undefined)?.revEpoch, 'ep-a2');
    lateAfterAdopt.client.send({ type: 'close', tabId: 'late-adopt' });

    // 3) store_changed and schema_changed omitting rev_epoch drop x.m.revEpoch.
    s0.emit('resync', { store_id: 'a', reason: 'store_changed', store_uid: 'uid-a2', schema_version: 1, head_seq: 8, events_floor_seq: 0 });
    const lateAfterStore = makeMuxPortPair();
    hub.attachPort(lateAfterStore.worker);
    lateAfterStore.client.send({ type: 'subscribe', tabId: 'late-store', cursors: [{ storeId: 'a', storeUid: 'uid-a2', sinceSeq: 8, schemaVersion: 1 }] });
    const storeHello = lateAfterStore.client.msgs.find((m): m is Extract<SseWorkerMsg, { type: 'hello' }> => m.type === 'hello');
    assert.ok(storeHello);
    assert.equal('revEpoch' in storeHello.hello, false, 'store_changed without rev_epoch must drop x.m.revEpoch');
    lateAfterStore.client.send({ type: 'close', tabId: 'late-store' });

    s0.emit('resync', { store_id: 'd', reason: 'schema_changed', store_uid: 'uid-d', schema_version: 2, head_seq: 9, events_floor_seq: 0 });
    const lateAfterSchema = makeMuxPortPair();
    hub.attachPort(lateAfterSchema.worker);
    lateAfterSchema.client.send({ type: 'subscribe', tabId: 'late-schema', cursors: [{ storeId: 'd', storeUid: 'uid-d', sinceSeq: 9, schemaVersion: 2 }] });
    const schemaHello = lateAfterSchema.client.msgs.find((m): m is Extract<SseWorkerMsg, { type: 'hello' }> => m.type === 'hello');
    assert.ok(schemaHello);
    assert.equal('revEpoch' in schemaHello.hello, false, 'schema_changed without rev_epoch must drop x.m.revEpoch');
    lateAfterSchema.client.send({ type: 'close', tabId: 'late-schema' });

    // 4) Subsequent hello omitting rev_epoch (LKG rollback) drops cached revEpoch.
    s0.emit('hello', {
      store_id: 'a', store_uid: 'uid-a2', schema_version: 1, head_seq: 10, events_floor_seq: 0, rev_epoch: 'ep-pre-rb',
    });
    s0.emit('hello', {
      store_id: 'a', store_uid: 'uid-a2', schema_version: 1, head_seq: 10, events_floor_seq: 0,
    });
    const lateAfterRb = makeMuxPortPair();
    hub.attachPort(lateAfterRb.worker);
    lateAfterRb.client.send({ type: 'subscribe', tabId: 'late-rb', cursors: [{ storeId: 'a', storeUid: 'uid-a2', sinceSeq: 10, schemaVersion: 1 }] });
    const rbHello = lateAfterRb.client.msgs.find((m): m is Extract<SseWorkerMsg, { type: 'hello' }> => m.type === 'hello');
    assert.ok(rbHello);
    assert.equal('revEpoch' in rbHello.hello, false, 'rollback hello omitting rev_epoch must drop x.m.revEpoch');
    lateAfterRb.client.send({ type: 'close', tabId: 'late-rb' });
    hub.dispose();

    // StoreTransport connectMany: primary revEpoch must NOT bleed onto secondary stores lacking rev_epoch.
    const stStreams: FakeEventSource[] = [];
    const tr = createStoreTransport({
      useSharedWorker: false,
      createEventSource: (u) => { const es = new FakeEventSource(u); stStreams.push(es); return es; },
      probeAuth: async () => false,
    });
    const evs: InboundSyncEvent[] = [];
    const ac = new AbortController();
    tr.connectMany(
      [
        { storeId: 'a', storeUid: 'uid-a', sinceSeq: 0, schemaVersion: 1 },
        { storeId: 'b', storeUid: 'uid-b', sinceSeq: 0, schemaVersion: 1 },
        { storeId: 'c', storeUid: 'uid-c', sinceSeq: 0, schemaVersion: 1 },
        { storeId: 'd', storeUid: 'uid-d', sinceSeq: 0, schemaVersion: 1 },
      ],
      (ev) => evs.push(ev),
      ac.signal,
    );
    stStreams[0]!.emit('hello', {
      store_id: 'a', store_uid: 'uid-a', schema_version: 1, head_seq: 2, events_floor_seq: 0,
      rev_epoch: 'ep-a', boot_id: 'boot-2',
      stores: [
        { store_id: 'a', store_uid: 'uid-a', schema_version: 1, head_seq: 2, events_floor_seq: 0, rev_epoch: 'ep-a' },
        { store_id: 'b', store_uid: 'uid-b', schema_version: 1, head_seq: 2, events_floor_seq: 0 },
        { store_id: 'c', store_uid: 'uid-c', schema_version: 1, head_seq: 2, events_floor_seq: 0, rev_epoch: '  ' },
        { store_id: 'd', store_uid: 'uid-d', schema_version: 1, head_seq: 2, events_floor_seq: 0, rev_epoch: 'ep-d' },
      ],
    });
    const hellos = evs.filter((e): e is Extract<InboundSyncEvent, { kind: 'hello' }> => e.kind === 'hello');
    assert.equal(hellos.length, 4);
    const byId = new Map(hellos.map((h) => [h.storeId, h]));
    assert.equal((byId.get('a') as { revEpoch?: string }).revEpoch, 'ep-a');
    assert.equal('revEpoch' in byId.get('b')!, false, 'store.ts must not bleed primary revEpoch onto store b');
    assert.equal('revEpoch' in byId.get('c')!, false, 'store.ts must omit blank revEpoch on store c');
    assert.equal((byId.get('d') as { revEpoch?: string }).revEpoch, 'ep-d');
    ac.abort();
    tr.close();
  });
});
