// S5f Instant Loads regression suite (task-363):
// 1. offline_cache.acquireBlobUrl({ thumbWidth: 320 | 640, element | target }) partitioning,
//    SHA-256 full-res integrity, 422 fallback, offline full-res fallback, 32 MiB cap/eviction
//    preserving staged/outbox/drafts, and <=100 ms memory-warning/store-switch/401/BC wipe.
// 2. Approval GET /api/inbox single-flight + boot/hello/reconnect dedup with in-flight SSE
//    invalidation and forceProbe preservation.
// 3. Cold-first-boot unbound schemaVersion snap:* preservation vs genuine cross-boot bump wipe.
// 4. Headless Chrome CDP: coalesced scoped StoreRead::Snapshot incident edges (0 full-store
//    Edges dump, <=2 /api/read, <=64 chunking, node:/agent:/human:/role: prefixes, seq-fenced
//    in-flight SSE edge.put/edge.deleted/node.deleted replay, optimistic outbox DeleteEdge,
//    cold-first-boot snap:* preservation across warm F5, seq-gated warm skip, gap resync,
//    bounded snap:edges LRU, 0 dup /api/inbox, and store/401/sign-out wipe).
// 5. Live `imp ui` CDP (via local proxy capturing SharedWorker + page traffic): 0 full-store
//    Edges dump, 0 duplicate GET /api/inbox on cold/warm boot, and real /api/blobs/{id}?w=320
//    isolation + non-inline SVG + 422 fallback.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import {
  type IncomingMessage,
  type ServerResponse,
  createServer,
  request as httpRequest,
} from 'node:http';
import { registerHooks } from 'node:module';
import { type AddressInfo, createServer as createNetServer } from 'node:net';
import { dirname, extname, join, resolve } from 'node:path';
import { performance } from 'node:perf_hooks';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

import type { OutboxEntry } from '@imp/core/idb';
import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import type { BlobUrlElementLike } from '../offline_cache.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '../../../..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme') {
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/core', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/components', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const stem = specifier.endsWith('.js') ? specifier.slice(0, -3) : !extname(specifier) ? specifier : '';
      if (stem) {
        const candidate = resolve(dirname(fileURLToPath(context.parentURL)), `${stem}.ts`);
        if (existsSync(candidate)) return nextResolve(pathToFileURL(candidate).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

if (typeof globalThis.HTMLElement === 'undefined') {
  (globalThis as Record<string, unknown>)['HTMLElement'] = class HTMLElement {};
}

const [{ createImpClient }, { createIdbStorage, purgeInstance }, oc, ap] = await Promise.all([
  import('@imp/core/host/client'),
  import('@imp/core/idb'),
  import('../offline_cache.ts'),
  import('../approvals.ts'),
]);

const MIME: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
};

const sha256Hex = (buf: Uint8Array): string => createHash('sha256').update(buf).digest('hex');
const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

function makeBytes(len: number, seed: number): Uint8Array {
  const out = new Uint8Array(len);
  for (let i = 0; i < len; i += 1) out[i] = (seed + i * 31) & 0xff;
  return out;
}

function makeOutboxEntry(clientOpId: string, blobRefs: readonly string[] = []): OutboxEntry {
  return {
    clientOpId,
    storeId: 'default',
    door: 'two-way',
    dependsOn: [],
    preconditions: [],
    ops: [],
    baseSnapshot: {},
    status: 'queued',
    attempts: 0,
    createdAt: 1,
    ...(blobRefs.length > 0 ? { blobRefs } : {}),
  };
}

class FakeReq<T = unknown> {
  result!: T;
  error: DOMException | null = null;
  onsuccess: ((ev: Event) => void) | null = null;
  onerror: ((ev: Event) => void) | null = null;
}

class FakeCursor {
  private readonly items: Array<[string, unknown]>;
  private idx: number;
  private readonly req: FakeReq<FakeCursor | null>;
  private readonly map: Map<string, unknown>;
  private readonly tx: FakeTx;
  constructor(
    items: Array<[string, unknown]>,
    idx: number,
    req: FakeReq<FakeCursor | null>,
    map: Map<string, unknown>,
    tx: FakeTx,
  ) {
    this.items = items;
    this.idx = idx;
    this.req = req;
    this.map = map;
    this.tx = tx;
  }
  get key(): string { return this.items[this.idx]![0]; }
  get primaryKey(): string { return this.items[this.idx]![0]; }
  get value(): unknown { return structuredClone(this.items[this.idx]![1]); }
  delete(): FakeReq<undefined> {
    const r = new FakeReq<undefined>();
    this.map.delete(this.items[this.idx]![0]);
    this.tx.enqueue(() => { r.result = undefined; r.onsuccess?.(new Event('success')); });
    return r;
  }
  continue(): void {
    this.idx += 1;
    this.tx.enqueue(() => {
      this.req.result = this.idx < this.items.length ? this : null;
      this.req.onsuccess?.(new Event('success'));
    });
  }
}

class FakeStore {
  private readonly map: Map<string, unknown>;
  private readonly keyPath: string | null;
  private readonly tx: FakeTx;
  private readonly indexes: Map<string, string>;
  constructor(map: Map<string, unknown>, keyPath: string | null, indexes: Map<string, string>, tx: FakeTx) {
    this.map = map;
    this.keyPath = keyPath;
    this.indexes = indexes;
    this.tx = tx;
  }
  get indexNames(): DOMStringList {
    return { contains: (n: string) => this.indexes.has(n) } as unknown as DOMStringList;
  }
  createIndex(name: string, kp: string): IDBIndex {
    this.indexes.set(name, kp);
    return this.index(name);
  }
  index(name: string): IDBIndex {
    const kp = this.indexes.get(name);
    return {
      openCursor: () => {
        const r = new FakeReq<FakeCursor | null>();
        const items = [...this.map.entries()];
        if (kp) {
          items.sort((a, b) => {
            const av = (a[1] as Record<string, unknown>)[kp];
            const bv = (b[1] as Record<string, unknown>)[kp];
            if (typeof av === 'number' && typeof bv === 'number') return av - bv;
            return String(av ?? '').localeCompare(String(bv ?? ''));
          });
        }
        this.tx.enqueue(() => {
          r.result = items.length > 0 ? new FakeCursor(items, 0, r, this.map, this.tx) : null;
          r.onsuccess?.(new Event('success'));
        });
        return r;
      },
      getAll: () => this.getAll(),
    } as unknown as IDBIndex;
  }
  private keyOf(val: unknown, key?: IDBValidKey): string {
    if (key !== undefined) return String(key);
    if (this.keyPath && typeof val === 'object' && val !== null) {
      return String((val as Record<string, unknown>)[this.keyPath]);
    }
    throw new Error('missing key');
  }
  put(val: unknown, key?: IDBValidKey): FakeReq<IDBValidKey> {
    const r = new FakeReq<IDBValidKey>();
    const k = this.keyOf(val, key);
    this.map.set(k, structuredClone(val));
    this.tx.enqueue(() => { r.result = k; r.onsuccess?.(new Event('success')); });
    return r;
  }
  get(key: IDBValidKey): FakeReq<unknown> {
    const r = new FakeReq<unknown>();
    const hit = this.map.get(String(key));
    this.tx.enqueue(() => { r.result = hit === undefined ? undefined : structuredClone(hit); r.onsuccess?.(new Event('success')); });
    return r;
  }
  getAll(): FakeReq<unknown[]> {
    const r = new FakeReq<unknown[]>();
    const vals = [...this.map.values()].map((v) => structuredClone(v));
    this.tx.enqueue(() => { r.result = vals; r.onsuccess?.(new Event('success')); });
    return r;
  }
  delete(key: IDBValidKey): FakeReq<undefined> {
    const r = new FakeReq<undefined>();
    this.map.delete(String(key));
    this.tx.enqueue(() => { r.result = undefined; r.onsuccess?.(new Event('success')); });
    return r;
  }
  clear(): FakeReq<undefined> {
    const r = new FakeReq<undefined>();
    this.map.clear();
    this.tx.enqueue(() => { r.result = undefined; r.onsuccess?.(new Event('success')); });
    return r;
  }
  openCursor(): FakeReq<FakeCursor | null> {
    const r = new FakeReq<FakeCursor | null>();
    const items = [...this.map.entries()];
    this.tx.enqueue(() => {
      r.result = items.length > 0 ? new FakeCursor(items, 0, r, this.map, this.tx) : null;
      r.onsuccess?.(new Event('success'));
    });
    return r;
  }
}

class FakeTx {
  oncomplete: ((ev: Event) => void) | null = null;
  onerror: ((ev: Event) => void) | null = null;
  onabort: ((ev: Event) => void) | null = null;
  error: DOMException | null = null;
  private pending = 0;
  private scheduled = false;
  private readonly db: FakeDb;
  constructor(db: FakeDb) {
    this.db = db;
    queueMicrotask(() => {
      if (this.pending === 0 && !this.scheduled) {
        this.scheduled = true;
        this.oncomplete?.(new Event('complete'));
      }
    });
  }
  enqueue(fn: () => void): void {
    this.pending += 1;
    queueMicrotask(() => {
      fn();
      this.pending -= 1;
      if (this.pending === 0 && !this.scheduled) {
        this.scheduled = true;
        queueMicrotask(() => this.oncomplete?.(new Event('complete')));
      }
    });
  }
  objectStore(name: string): IDBObjectStore {
    const entry = this.db.stores.get(name);
    if (!entry) throw new Error(`no store ${name}`);
    return new FakeStore(entry.map, entry.keyPath, entry.indexes, this) as unknown as IDBObjectStore;
  }
  abort(): void { this.onabort?.(new Event('abort')); }
}

class FakeDb {
  readonly name: string;
  version = 0;
  onversionchange: (() => void) | null = null;
  readonly stores = new Map<string, { map: Map<string, unknown>; keyPath: string | null; indexes: Map<string, string> }>();
  constructor(name: string) {
    this.name = name;
  }
  get objectStoreNames(): DOMStringList {
    const names = [...this.stores.keys()];
    return {
      length: names.length,
      contains: (n: string) => this.stores.has(n),
      item: (i: number) => names[i] ?? null,
      [Symbol.iterator]: () => names[Symbol.iterator](),
    } as unknown as DOMStringList;
  }
  createObjectStore(name: string, opts?: IDBObjectStoreParameters): IDBObjectStore {
    const kp = typeof opts?.keyPath === 'string' ? opts.keyPath : null;
    const entry = { map: new Map<string, unknown>(), keyPath: kp, indexes: new Map<string, string>() };
    this.stores.set(name, entry);
    return new FakeStore(entry.map, kp, entry.indexes, new FakeTx(this)) as unknown as IDBObjectStore;
  }
  transaction(names: string | string[]): IDBTransaction {
    void names;
    return new FakeTx(this) as unknown as IDBTransaction;
  }
  close(): void {}
}

function createFakeIdb(): { factory: IDBFactory; dbs: Map<string, FakeDb> } {
  const dbs = new Map<string, FakeDb>();
  const factory = {
    open(name: string, version?: number): IDBOpenDBRequest {
      const req = new FakeReq<IDBDatabase>() as unknown as IDBOpenDBRequest & {
        onupgradeneeded: ((ev: IDBVersionChangeEvent) => void) | null;
        result: IDBDatabase;
        transaction: IDBTransaction | null;
      };
      req.onupgradeneeded = null;
      req.transaction = null;
      queueMicrotask(() => {
        let db = dbs.get(name);
        if (!db) { db = new FakeDb(name); dbs.set(name, db); }
        const target = version ?? Math.max(1, db.version);
        req.result = db as unknown as IDBDatabase;
        if (target > db.version) {
          const oldVersion = db.version;
          db.version = target;
          req.transaction = new FakeTx(db) as unknown as IDBTransaction;
          req.onupgradeneeded?.({ oldVersion, newVersion: target } as IDBVersionChangeEvent);
        }
        req.onsuccess?.(new Event('success'));
      });
      return req;
    },
    deleteDatabase(name: string): IDBOpenDBRequest {
      const req = new FakeReq<undefined>() as unknown as IDBOpenDBRequest;
      queueMicrotask(() => {
        const db = dbs.get(name);
        db?.onversionchange?.();
        dbs.delete(name);
        req.onsuccess?.(new Event('success'));
      });
      return req;
    },
    databases: async () => [...dbs.values()].map((d) => ({ name: d.name, version: d.version })),
  } as unknown as IDBFactory;
  return { factory, dbs };
}

function makeMemStorage(): Storage {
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

function makeFakeDoc(): Document {
  type Listener = (ev: Event) => void;
  const listeners = new Map<string, Set<Listener>>();
  return {
    visibilityState: 'visible',
    createElement: (tag: string) => {
      const attrs = new Map<string, string>();
      const dataset: Record<string, string> = {};
      const children: unknown[] = [];
      return {
        tagName: tag.toUpperCase(),
        id: '',
        type: '',
        autocomplete: '',
        variant: '',
        size: '',
        hidden: false,
        disabled: false,
        open: false,
        value: '',
        title: '',
        textContent: '',
        placeholder: '',
        className: '',
        dataset,
        children,
        setAttribute: (k: string, v: string) => { attrs.set(k, v); },
        getAttribute: (k: string) => attrs.get(k) ?? null,
        appendChild: (x: unknown) => { children.push(x); return x; },
        append: (...xs: unknown[]) => { children.push(...xs); },
        addEventListener: () => {},
        removeEventListener: () => {},
        remove: () => {},
        focus: () => {},
        dispatchEvent: () => true,
        querySelector: () => null,
      };
    },
    addEventListener: (type: string, fn: Listener, opts?: { signal?: AbortSignal }) => {
      let set = listeners.get(type);
      if (!set) { set = new Set(); listeners.set(type, set); }
      set.add(fn);
      opts?.signal?.addEventListener('abort', () => set!.delete(fn), { once: true });
    },
    removeEventListener: (type: string, fn: Listener) => { listeners.get(type)?.delete(fn); },
    dispatchEvent: (ev: Event) => {
      for (const fn of [...(listeners.get(ev.type) ?? [])]) fn(ev);
      return true;
    },
    body: { querySelector: () => null },
    defaultView: null,
  } as unknown as Document;
}

interface CdpClient {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(event: string, fn: (params: Record<string, unknown>) => void): void;
  close(): void;
}

function allocPort(): Promise<number> {
  return new Promise((res, rej) => {
    const s = createNetServer();
    s.once('error', rej);
    s.listen(0, '127.0.0.1', () => {
      const port = (s.address() as AddressInfo).port;
      s.close(() => res(port));
    });
  });
}

async function openCdp(wsUrl: string): Promise<CdpClient> {
  const ws = new WebSocket(wsUrl);
  await new Promise<void>((res, rej) => {
    ws.addEventListener('open', () => res(), { once: true });
    ws.addEventListener('error', (e) => rej(new Error(`CDP WS error: ${String(e)}`)), { once: true });
  });
  let seq = 0;
  const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
  const listeners = new Map<string, Array<(p: Record<string, unknown>) => void>>();
  ws.addEventListener('message', (ev) => {
    const msg = JSON.parse(String(ev.data)) as {
      id?: number;
      method?: string;
      params?: Record<string, unknown>;
      result?: Record<string, unknown>;
      error?: { message?: string };
    };
    if (typeof msg.id === 'number') {
      const p = pending.get(msg.id);
      if (!p) return;
      pending.delete(msg.id);
      if (msg.error) p.rej(new Error(msg.error.message ?? 'CDP error'));
      else p.res(msg.result ?? {});
    } else if (msg.method) {
      for (const fn of listeners.get(msg.method) ?? []) fn(msg.params ?? {});
    }
  });
  ws.addEventListener('close', () => {
    for (const p of pending.values()) p.rej(new Error('CDP closed'));
    pending.clear();
  });
  return {
    send(method, params = {}) {
      const id = ++seq;
      return new Promise((res, rej) => {
        pending.set(id, { res, rej });
        ws.send(JSON.stringify({ id, method, params }));
      });
    },
    on(event, fn) {
      const arr = listeners.get(event) ?? [];
      arr.push(fn);
      listeners.set(event, arr);
    },
    close() { try { ws.close(); } catch { /* ignore */ } },
  };
}

async function launchChrome(chromeBin: string, prefix: string): Promise<{
  cdp: CdpClient;
  close: () => Promise<void>;
}> {
  const cPort = await allocPort();
  const userDir = mkdtempSync(join(resolveTmpParent(), prefix));
  const chr: ChildProcess = spawn(
    chromeBin,
    ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', `--remote-debugging-port=${cPort}`, `--user-data-dir=${userDir}`, 'about:blank'],
    { stdio: 'ignore' },
  );
  let wsUrl = '';
  for (let i = 0; i < 120 && !wsUrl; i += 1) {
    try {
      const list = (await (await fetch(`http://127.0.0.1:${cPort}/json/list`)).json()) as Array<{ type?: string; webSocketDebuggerUrl?: string }>;
      wsUrl = list.find((t) => t.type === 'page')?.webSocketDebuggerUrl ?? '';
    } catch { /* retry */ }
    if (!wsUrl) await sleep(50);
  }
  assert.ok(wsUrl, 'DevTools WS missing');
  const cdp = await openCdp(wsUrl);
  return {
    cdp,
    close: async () => {
      cdp.close();
      if (chr.exitCode === null) {
        chr.kill('SIGTERM');
        await Promise.race([new Promise((r) => chr.once('exit', r)), sleep(1500)]);
        if (chr.exitCode === null) {
          chr.kill('SIGKILL');
          await Promise.race([new Promise((r) => chr.once('exit', r)), sleep(1500)]);
        }
      }
      rmSync(userDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
    },
  };
}

async function evalJs<T = unknown>(cdp: CdpClient, expression: string, timeoutMs = 10_000): Promise<T> {
  const out = await Promise.race([
    cdp.send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true }),
    new Promise<never>((_, rej) => {
      const tm = setTimeout(() => rej(new Error(`CDP eval timeout (${timeoutMs}ms): ${expression.slice(0, 120)}`)), timeoutMs);
      tm.unref?.();
    }),
  ]);
  if (out['exceptionDetails']) {
    throw new Error(`CDP eval error: ${JSON.stringify(out['exceptionDetails'])}`);
  }
  return (out['result'] as { value?: T } | undefined)?.value as T;
}

async function waitUntil(fn: () => Promise<boolean> | boolean, label: string, timeoutMs = 8_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      if (await fn()) return;
    } catch { /* retry across navigation context swap */ }
    await sleep(20);
  }
  throw new Error(`Timed out waiting for ${label}`);
}

function isFullEdgeDump(body: unknown): boolean {
  if (!body || typeof body !== 'object') return false;
  const rec = body as { Edges?: { src?: unknown; dst?: unknown; kind?: unknown }; Snapshot?: { reads?: unknown[] } };
  if (rec.Edges && rec.Edges.src == null && rec.Edges.dst == null && rec.Edges.kind == null) return true;
  if (Array.isArray(rec.Snapshot?.reads)) return rec.Snapshot.reads.some(isFullEdgeDump);
  return false;
}

function readBody(req: IncomingMessage): Promise<string> {
  return new Promise((res, rej) => {
    const chunks: Buffer[] = [];
    req.on('data', (c: Buffer) => chunks.push(c));
    req.on('end', () => res(Buffer.concat(chunks).toString('utf8')));
    req.on('error', rej);
  });
}

function resolveImpBinary(): string | null {
  for (const cand of [
    process.env['IMP_BIN'],
    resolve(REPO_ROOT, 'target/debug/imp'),
    resolve(REPO_ROOT, 'target/release/imp'),
  ]) {
    if (cand && existsSync(cand)) return cand;
  }
  return null;
}

describe('packages/workbench — S5f instant loads (task-363)', () => {
  it('1. acquireBlobUrl({ thumbWidth: 320 | 640 }) isolates full-res SHA-256, falls back on 422 & offline, enforces 32 MiB cap + target/element revoke & <=100ms wipes', async () => {
    const { factory, dbs } = createFakeIdb();
    const ac = new AbortController();
    const fullPng = makeBytes(48 * 1024, 7);
    const thumb320 = makeBytes(3 * 1024, 19);
    const thumb640 = makeBytes(6 * 1024, 37);
    const pngId = sha256Hex(fullPng);
    const svgBytes = new TextEncoder().encode('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 8"/>');
    const svgId = sha256Hex(svgBytes);
    const uncached422Bytes = makeBytes(8 * 1024, 91);
    const uncached422Id = sha256Hex(uncached422Bytes);
    const cached422Bytes = makeBytes(4 * 1024, 103);
    const cached422Id = sha256Hex(cached422Bytes);
    const bigThumbBytes = makeBytes(70 * 1024, 131);
    const bigThumbId = sha256Hex(makeBytes(90 * 1024, 137));

    let online = true;
    let dropNet = false;
    let clock = 1_000;
    const blobHits: string[] = [];
    const client = createImpClient({
      useSharedWorker: false,
      fetch: (async (input: RequestInfo | URL) => {
        const u = new URL(typeof input === 'string' ? input : input.toString(), 'http://127.0.0.1');
        blobHits.push(`${u.pathname}${u.search}`);
        if (!online || dropNet) throw new TypeError('offline');
        const id = u.pathname.split('/').pop() ?? '';
        const w = u.searchParams.get('w');
        if (id === pngId) {
          const body = w === '320' ? thumb320 : w === '640' ? thumb640 : fullPng;
          return new Response(body, { status: 200, headers: { 'content-type': w ? 'image/webp' : 'image/png' } });
        }
        if (id === svgId) {
          if (w) return new Response(JSON.stringify({ error: 'non-raster' }), { status: 422, headers: { 'content-type': 'application/json' } });
          return new Response(svgBytes, { status: 200, headers: { 'content-type': 'image/svg+xml' } });
        }
        if (id === uncached422Id) {
          if (w) return new Response(JSON.stringify({ error: 'non-raster' }), { status: 422, headers: { 'content-type': 'application/json' } });
          return new Response(uncached422Bytes, { status: 200, headers: { 'content-type': 'image/png' } });
        }
        if (id === cached422Id && w) {
          return new Response(JSON.stringify({ error: 'non-raster' }), { status: 422, headers: { 'content-type': 'application/json' } });
        }
        if (id === bigThumbId && w) {
          return new Response(bigThumbBytes, { status: 200, headers: { 'content-type': 'image/webp' } });
        }
        return new Response('missing', { status: 404 });
      }) as typeof fetch,
    });

    assert.equal(oc.MAX_MOBILE_CACHED_BLOBS_BYTES, 32 * 1024 * 1024);
    assert.equal(oc.MAX_CACHED_BLOBS_BYTES, 64 * 1024 * 1024);
    const idb = createIdbStorage({ instanceId: 's5f-blob', principalHash: 'alice', storeId: 'default', indexedDB: factory, signal: ac.signal });
    const defaultMob = oc.createOfflineCache({ idb, isMobile: true, document: null });
    assert.equal(defaultMob.maxBlobsBytes, 32 * 1024 * 1024);
    defaultMob.dispose();

    const created = new Map<string, Blob>();
    const revoked = new Set<string>();
    let seq = 0;
    const cache = oc.createOfflineCache({
      idb,
      client,
      storeUid: 'uid-1',
      isMobile: true,
      maxBlobsBytes: 96 * 1024,
      now: () => (clock += 10),
      isOnline: () => online,
      document: null,
      createObjectUrl: (b: Blob) => { const u = `blob:s5f/${++seq}`; created.set(u, b); return u; },
      revokeObjectUrl: (u: string) => { revoked.add(u); },
    });

    // Preserve staged blob + outbox + draft across all thumbnail fetches, evictions, and wipes.
    const stagedBytes = makeBytes(10 * 1024, 55);
    const staged = await cache.stageBlob(new Blob([stagedBytes], { type: 'image/png' }), {
      pinRef: 'op:op-staged',
      mime: 'image/png',
      filename: 'staged.png',
    });
    await idb.saveOutbox([makeOutboxEntry('op-staged', [staged.id])]);
    await cache.putDraft('composer:main', { text: 'keep draft' });

    const offscreenImg: BlobUrlElementLike = {
      tagName: 'IMG',
      isConnected: true,
      getBoundingClientRect: () => ({ top: 2400, bottom: 2600, left: 0, right: 200, width: 200, height: 200 }),
    };
    const onscreenImg: BlobUrlElementLike = {
      tagName: 'IMG',
      isConnected: true,
      getBoundingClientRect: () => ({ top: 40, bottom: 240, left: 0, right: 200, width: 200, height: 200 }),
    };

    // Fetch 320 thumbnail: stored under thumb:320:<id>, never pollutes full-res getBlob(id).
    const l320 = await cache.acquireBlobUrl(pngId, { thumbWidth: 320, target: offscreenImg });
    await sleep(15);
    assert.equal(created.get(l320.url)?.size, thumb320.byteLength);
    assert.equal(await cache.getBlob(pngId), null, 'thumbnail must never pollute full-res getBlob(id)');
    const blobStore = dbs.get(idb.dbName)!.stores.get('blobs')!.map;
    assert.equal(blobStore.has(`thumb:320:${pngId}`), true);

    // Full-res fetch verifies exact SHA-256 and returns original bytes.
    const lFull = await cache.acquireBlobUrl(pngId, { element: onscreenImg });
    await sleep(15);
    assert.equal(created.get(lFull.url)?.size, fullPng.byteLength);
    const storedFull = await cache.getBlob(pngId);
    assert.equal(storedFull?.size, fullPng.byteLength);
    assert.equal(sha256Hex(new Uint8Array(await storedFull!.data.arrayBuffer())), pngId);

    // Offline fallback: uncached 640 thumb returns cached full-res with 0 network.
    online = false;
    const hitsBeforeOffline = blobHits.length;
    const lOff640 = await cache.acquireBlobUrl(pngId, { thumbWidth: 640 });
    assert.equal(blobHits.length, hitsBeforeOffline);
    assert.equal(created.get(lOff640.url)?.size, fullPng.byteLength);
    lOff640.release();

    // Mid-flight network drop (E_OFFLINE_UNCACHED) also falls back to cached full-res.
    online = true;
    dropNet = true;
    const lDrop640 = await cache.acquireBlobUrl(pngId, { thumbWidth: 640 });
    assert.equal(created.get(lDrop640.url)?.size, fullPng.byteLength);
    lDrop640.release();
    dropNet = false;

    // Online HTTP 422 fallback: cached full-res (0 extra full GET), uncached raster, and SVG (non-inline).
    await cache.putBlob(cached422Id, new Blob([cached422Bytes], { type: 'image/png' }), { mime: 'image/png' });
    const hitsBeforeCached422 = blobHits.length;
    const lCached422 = await cache.acquireBlobUrl(cached422Id, { thumbWidth: 320 });
    assert.deepEqual(blobHits.slice(hitsBeforeCached422), [`/api/blobs/${cached422Id}?w=320`]);
    assert.equal(created.get(lCached422.url)?.size, cached422Bytes.byteLength);
    lCached422.release();

    const l422 = await cache.acquireBlobUrl(uncached422Id, { thumbWidth: 320 });
    assert.equal(created.get(l422.url)?.size, uncached422Bytes.byteLength);
    assert.equal(l422.safeInline, true);
    l422.release();

    const lSvg = await cache.acquireBlobUrl(svgId, { thumbWidth: 640 });
    assert.equal(created.get(lSvg.url)?.size, svgBytes.byteLength);
    assert.equal(lSvg.safeInline, false, 'SVG stays non-inline for attachment safety');
    lSvg.release();
    await sleep(15);

    // Memory warning revokes off-screen `target` lease while keeping visible `element` lease.
    const t0 = performance.now();
    const revokedCount = cache.handleMemoryWarning({ viewport: { width: 443, height: 862 } });
    assert.ok(performance.now() - t0 <= 100);
    assert.equal(revokedCount, 1);
    assert.equal(revoked.has(l320.url), true, 'off-screen target thumb revoked on memory warning');
    assert.equal(revoked.has(lFull.url), false, 'visible element lease preserved on memory warning');

    // Quota/LRU eviction: 70 KiB thumb fits inside 96 KiB cap by evicting oldest cached blobs, keeping staged/outbox/draft.
    const lBig = await cache.acquireBlobUrl(bigThumbId, { thumbWidth: 640, target: onscreenImg });
    await sleep(20);
    const statsAfterEvict = await cache.stats();
    assert.ok(statsAfterEvict.cachedBlobs.bytes <= 96 * 1024, `expected <= 96 KiB, got ${statsAfterEvict.cachedBlobs.bytes}`);
    assert.equal(blobStore.has(`thumb:640:${bigThumbId}`), true);
    assert.equal(blobStore.has(`thumb:320:${pngId}`), false, 'oldest unpinned thumb evicted');
    assert.equal((await cache.getBlob(staged.id))?.size, stagedBytes.byteLength);
    assert.deepEqual(await cache.getDraft('composer:main'), { text: 'keep draft' });
    assert.equal((await idb.loadOutbox()).length, 1);

    // Visible `target` lease also survives memory warning (proving `target` wires to viewport check).
    assert.equal(cache.handleMemoryWarning({ viewport: { width: 443, height: 862 } }), 0);
    assert.equal(revoked.has(lBig.url), false);

    // Store switch wipes cached thumbs/blobs & revokes URLs in <=100 ms while preserving staged/outbox/drafts.
    const tStore = performance.now();
    await cache.syncStoreFence({ storeUid: 'uid-2' });
    assert.ok(performance.now() - tStore <= 100);
    assert.equal(revoked.has(lBig.url), true);
    assert.equal(revoked.has(lFull.url), true);
    assert.equal(blobStore.has(`thumb:640:${bigThumbId}`), false);
    assert.equal((await cache.getBlob(staged.id))?.size, stagedBytes.byteLength);

    // 401 wipe clears thumbs & revokes URLs in <=100 ms while preserving staged/outbox/drafts.
    const l640 = await cache.acquireBlobUrl(pngId, { thumbWidth: 640, element: onscreenImg });
    await sleep(15);
    assert.equal(blobStore.has(`thumb:640:${pngId}`), true);
    const t401 = performance.now();
    await cache.handleAuthRequired();
    assert.ok(performance.now() - t401 <= 100);
    assert.equal(revoked.has(l640.url), true);
    assert.equal(blobStore.has(`thumb:640:${pngId}`), false);
    assert.equal((await cache.getBlob(staged.id))?.size, stagedBytes.byteLength);
    assert.deepEqual(await cache.getDraft('composer:main'), { text: 'keep draft' });
    assert.equal((await idb.loadOutbox()).length, 1);

    // Cross-tab purgeInstance (BroadcastChannel) revokes live thumb URL and drops DB in <=100 ms.
    const lPurge = await cache.acquireBlobUrl(pngId, { thumbWidth: 320 });
    await sleep(15);
    const tPurge = performance.now();
    await purgeInstance('s5f-blob', { indexedDB: factory, localStorage: makeMemStorage(), sessionStorage: makeMemStorage() });
    assert.ok(performance.now() - tPurge <= 100);
    assert.equal(revoked.has(lPurge.url), true);
    assert.equal(dbs.has(idb.dbName), false);
    cache.dispose();
    ac.abort();
  });

  it('2. fetchPendingApprovalsHttp + createWorkbenchApprovals dedup concurrent GET /api/inbox, preserve forceProbe, and refresh once after in-flight SSE event', async () => {
    let inboxHits = 0;
    let releaseFirst!: () => void;
    const firstGate = new Promise<void>((r) => { releaseFirst = r; });
    const seenCaches: Array<string | undefined> = [];
    let serverItems: unknown[] = [];

    const client = createImpClient({
      useSharedWorker: false,
      fetch: (async (input: RequestInfo | URL, init?: RequestInit) => {
        const u = typeof input === 'string' ? input : input.toString();
        assert.ok(u.startsWith('/api/inbox?status=pending&kind=tool_access_request'));
        seenCaches.push(init?.cache);
        inboxHits += 1;
        if (inboxHits === 1) await firstGate;
        return new Response(JSON.stringify({ ok: true, items: serverItems }), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        });
      }) as typeof fetch,
    });

    const ac = new AbortController();
    const [rA, rB] = await Promise.all([
      ap.fetchPendingApprovalsHttp(client, { storeId: 'default', signal: ac.signal }),
      ap.fetchPendingApprovalsHttp(client, { storeId: 'default', signal: ac.signal }),
      (async () => { await Promise.resolve(); releaseFirst(); })(),
    ]);
    assert.equal(inboxHits, 1, 'client.json single-flight must dedup concurrent /api/inbox GETs');
    assert.deepEqual(seenCaches, ['no-cache']);
    assert.equal(rA.ok && rB.ok, true);

    // Error status & abort mapping through client.json.
    const errClient = createImpClient({
      useSharedWorker: false,
      fetch: (async () => new Response('missing', { status: 404 })) as typeof fetch,
    });
    const r404 = await ap.fetchPendingApprovalsHttp(errClient, { storeId: 'default', signal: ac.signal });
    assert.deepEqual(r404, { ok: false, status: 404, items: [] });
    const abortedAc = new AbortController();
    abortedAc.abort();
    const rAb = await ap.fetchPendingApprovalsHttp(errClient, { storeId: 'default', signal: abortedAc.signal });
    assert.deepEqual(rAb, { ok: false, status: 0, items: [] });

    // Controller coalesces overlapping boot/hello/reconnect refreshes to 1 GET.
    let gate2Resolve!: () => void;
    let gate2: Promise<void> | null = new Promise<void>((r) => { gate2Resolve = r; });
    let ctrlHits = 0;
    const ctrlClient = createImpClient({
      useSharedWorker: false,
      fetch: (async () => {
        ctrlHits += 1;
        const snapshot = [...serverItems];
        const g = gate2;
        gate2 = null;
        if (g) await g;
        return new Response(JSON.stringify({ ok: true, items: snapshot }), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        });
      }) as typeof fetch,
    });
    const ctrl = ap.createWorkbenchApprovals({
      doc: makeFakeDoc(),
      signal: ac.signal,
      enabled: true,
      notify: () => {},
      getStoreId: () => 'default',
      fetchPending: (req) => ap.fetchPendingApprovalsHttp(ctrlClient, req),
      respond: async () => ({ ok: true, item: null }),
    });

    const p1 = ctrl.refresh();
    const p2 = ctrl.refresh();
    const p3 = ctrl.refresh();
    gate2Resolve();
    await Promise.all([p1, p2, p3]);
    assert.equal(ctrlHits, 1, '3 overlapping boot/reconnect refreshes coalesce to 1 GET /api/inbox');

    // In-flight SSE tool_access.requested triggers exactly 1 trailing refresh and surfaces the new item.
    let gate3Resolve!: () => void;
    gate2 = new Promise<void>((r) => { gate3Resolve = r; });
    const pInflight = ctrl.refresh();
    await Promise.resolve();
    serverItems = [{
      id: 'inbox-live-1',
      kind: 'tool_access_request',
      inbox_kind: 'tool_access_request',
      status: 'pending',
      agent: 'agent:worker-1',
      tool: 'run_shell_command',
      scope: 'net:example.com',
      action: 'net',
      target: 'example.com',
      domain: 'example.com',
      reason: 'verify',
      ttl_secs: 1800,
      choices: ['allow_once', 'allow_session', 'amend', 'deny'],
      node_version: 1,
      updated_ms: 1000,
    }];
    ctrl.handleEvent('tool_access.requested', 'node:inbox-live-1', { inbox_node_id: 'inbox-live-1' });
    ctrl.handleEvent('tool_access.requested', 'node:inbox-live-1', { inbox_node_id: 'inbox-live-1' });
    gate3Resolve();
    await pInflight;
    assert.equal(ctrlHits, 3, 'in-flight GET + 1 coalesced post-settle refresh for SSE events');
    assert.deepEqual(ctrl.items.peek().map((x) => x.id), ['inbox-live-1']);

    // forceProbe during an in-flight non-force 404 still re-probes once.
    let status404 = true;
    let gate4Resolve!: () => void;
    let gate4: Promise<void> | null = new Promise<void>((r) => { gate4Resolve = r; });
    let probeHits = 0;
    const ctrl404 = ap.createWorkbenchApprovals({
      doc: makeFakeDoc(),
      signal: ac.signal,
      enabled: true,
      notify: () => {},
      getStoreId: () => 'default',
      fetchPending: async () => {
        probeHits += 1;
        const is404 = status404;
        const g = gate4;
        gate4 = null;
        if (g) await g;
        return is404
          ? { ok: false, status: 404, items: [] }
          : { ok: true, status: 200, items: ap.parsePendingApprovalsPayload({ items: serverItems }) };
      },
      respond: async () => ({ ok: true, item: null }),
    });
    const pf1 = ctrl404.refresh();
    await Promise.resolve();
    status404 = false;
    const pf2 = ctrl404.refresh({ forceProbe: true });
    gate4Resolve();
    await Promise.all([pf1, pf2]);
    assert.equal(probeHits, 2, 'forceProbe must not be dropped when coalesced behind non-force refresh');
    assert.equal(ctrl404.items.peek().length, 1);

    ctrl.dispose();
    ctrl404.dispose();
    ac.abort();
  });

  it('3. cold-first-boot adoptUnboundPages preserves & re-stamps fresh same-boot snap:* pages in IDB while dropping stale prior-boot pages and wiping genuine cross-boot bumps', async () => {
    const { factory, dbs } = createFakeIdb();
    const ac = new AbortController();
    const client = createImpClient({ useSharedWorker: false, fetch: (async () => new Response('{}')) as typeof fetch });
    const idb = createIdbStorage({ instanceId: 's5f-schema', principalHash: 'alice', storeId: 'default', indexedDB: factory, signal: ac.signal });

    // Seed a leftover prior-boot schema-7 page plus stale meta/records/boot_snapshot rows.
    const prior = oc.createOfflineCache({ idb, client, isOnline: () => true, schemaVersion: 7 });
    await prior.putPage({ key: 'snap:prior_stale', scopeKey: 'snap', kind: 'snap', payload: { old: true } });
    prior.dispose();
    await idb.runWrite(async (wd) => {
      wd.transaction('meta', 'readwrite').objectStore('meta').put({ key: 'm', v: { stale: true } });
      wd.transaction('records', 'readwrite').objectStore('records').put({ key: 'node:old', value: {} });
      wd.transaction('boot_snapshot', 'readwrite').objectStore('boot_snapshot').put({ viewId: 'v', b: new Uint8Array(1) });
    });

    // Cold boot: no schemaVersion passed to createOfflineCache.
    const cold = oc.createOfflineCache({ idb, client, isOnline: () => true });
    await cold.putPage({ key: 'snap:probe_board', scopeKey: 'snap', kind: 'snap', payload: { rows: ['t1'] }, asOfSeq: 12 });
    await cold.putPage({ key: 'snap:settings', scopeKey: 'snap', kind: 'snap', schemaVersion: 1, payload: { sections: [] } });
    const staged = await cold.stageBlob(new Blob([makeBytes(512, 3)], { type: 'image/png' }), {
      pinRef: 'op:op-1',
      mime: 'image/png',
      filename: 's.png',
    });
    await cold.putDraft('d1', { text: 'hello' });
    await idb.saveLocal('pref.k', 'keep');
    await idb.saveOutbox([makeOutboxEntry('op-1', [staged.id])]);

    // First SSE hello reports schemaVersion = 8 (pagesAndBlobsOnly: false matches shell.ts clearRemoteCache).
    const wipedStale = await cold.syncStoreFence({
      storeUid: 'uid-1',
      schemaVersion: 8,
      pagesAndBlobsOnly: false,
      adoptUnboundPages: true,
    });
    assert.equal(wipedStale, true, 'prior-boot schema-7 page must be dropped');
    const db = dbs.get(idb.dbName)!;
    assert.equal(db.stores.get('meta')!.map.has('m'), false, 'stale meta.m cleared');
    assert.equal(
      [...db.stores.get('meta')!.map.keys()].filter((k) => !k.startsWith('pm:')).length,
      0,
      'only adopted pm: page-metadata rows remain in meta',
    );
    assert.equal(db.stores.get('meta')!.map.size, 2, '2 adopted pages retain pm: metadata');
    assert.equal(db.stores.get('records')!.map.size, 0);
    assert.equal(db.stores.get('boot_snapshot')!.map.size, 0);
    assert.equal(cold.peekPage('snap:prior_stale'), null);
    const l1Hit = cold.peekPage<{ rows: string[] }>('snap:probe_board', { storeUid: 'uid-1', schemaVersion: 8 });
    assert.deepEqual(l1Hit?.payload, { rows: ['t1'] });
    assert.equal(l1Hit?.schemaVersion, 8);
    assert.equal(cold.peekPage('snap:settings', { schemaVersion: 8 })?.schemaVersion, 8);
    cold.dispose();

    // Warm F5 reload against schemaVersion = 8 hits IDB cleanly (and does not see prior_stale).
    const warm = oc.createOfflineCache({ idb, client, isOnline: () => true, schemaVersion: 8 });
    const warmHit = await warm.getPage<{ rows: string[] }>('snap:probe_board');
    assert.deepEqual(warmHit?.payload, { rows: ['t1'] });
    assert.equal(warmHit?.schemaVersion, 8);
    assert.equal(warmHit?.storeUid, 'uid-1');
    assert.equal(await warm.getPage('snap:prior_stale'), null);

    // Genuine cross-boot bump 8 -> 9 wipes unpinned snap:* pages and preserves outbox/drafts/local/staged.
    const wiped = await warm.syncStoreFence({ storeUid: 'uid-1', schemaVersion: 9 });
    assert.equal(wiped, true);
    assert.equal(warm.peekPage('snap:probe_board'), null);
    assert.equal(await warm.getPage('snap:probe_board'), null);
    assert.deepEqual(await warm.getDraft('d1'), { text: 'hello' });
    assert.equal((await warm.getBlob(staged.id))?.size, 512);
    assert.equal((await idb.loadOutbox()).length, 1);
    assert.equal((await idb.load()).localPersisted['pref.k'], 'keep');
    warm.dispose();
    ac.abort();
  });

  it('4. CDP: coalesces 50 widgetUiState.edges queries into 1 scoped Snapshot (0 full-store Edges, 0 dup /api/inbox), preserves cold-boot snap:*, replays in-flight SSE, skips warm same-seq, bounds snap:edges, and wipes on store/401/sign-out', async (t) => {
    const chromeBin = findChromeBin();
    if (!chromeBin) {
      if (process.env['IMP_REQUIRE_CDP'] === '1') assert.fail('Chrome unavailable');
      t.skip('Chrome unavailable');
      return;
    }

    const readBodies: unknown[] = [];
    let inboxGets = 0;
    let storeUid = 'uid-s5f-1';
    let headSeq = 100;
    let schemaVersion = 8;
    let holdFirstHello = true;
    let releaseFirstHello: (() => void) | null = null;
    let return401OnRead = false;
    let read401Count = 0;
    let releaseCommit: (() => void) | null = null;
    const sseClients = new Set<ServerResponse>();
    const edgeDb: Array<{ src: string; dst: string; kind: string; created_at: number }> = [
      { src: 'msg-1', dst: 'node:msg-0', kind: 'replies_to', created_at: 10 },
      { src: 'msg-2', dst: 'agent:builder', kind: 'mentions', created_at: 11 },
      { src: 'msg-3', dst: 'human:owner', kind: 'mentions', created_at: 12 },
      { src: 'msg-4', dst: 'role:reviewer', kind: 'mentions', created_at: 13 },
      { src: 'agent:builder', dst: 'node:task-9', kind: 'working_on', created_at: 14 },
      { src: 'task-9', dst: 'node:msg-0', kind: 'derived_from', created_at: 15 },
      { src: 'msg-stale', dst: 'node:msg-0', kind: 'replies_to', created_at: 16 },
    ];
    let holdNextEdgeSnap: (() => void) | null = null;
    let armHold = false;

    const queryEdges = (q: { src?: string | null; dst?: string | null; kind?: string | null }) =>
      edgeDb.filter((e) =>
        (q.src == null || e.src === q.src)
        && (q.dst == null || e.dst === q.dst)
        && (q.kind == null || e.kind === q.kind));

    const sendSse = (event: string, data: unknown, id?: number): void => {
      const frame = `${id !== undefined ? `id: ${id}\n` : ''}event: ${event}\ndata: ${JSON.stringify(data)}\n\n`;
      for (const c of sseClients) c.write(frame);
    };

    const psha = '1111111111111111';
    const manifest = {
      ok: true,
      ui_version: 's5f-v1',
      asset_manifest_hash: '0123456789abcdef',
      user_name: 'tester',
      disabled: [],
      attachmentSources: [],
      enabled: [
        {
          name: 'workbench', sha16: psha, trust: 'first-party', ring: 'ring1a',
          bootUrl: `/plugin-assets/workbench/${psha}/ui/dist/boot.js`,
          entryUrl: `/plugin-assets/workbench/${psha}/ui/dist/index.js`,
          assetUrls: [],
          omnibox: { enabled: true },
          pages: [],
        },
        {
          name: 'probe', sha16: psha, trust: 'first-party', ring: 'ring1a',
          entryUrl: `/plugin-assets/probe/${psha}/ui/dist/index.js`,
          assetUrls: [`/plugin-assets/probe/${psha}/ui/dist/index.js`],
          omnibox: { enabled: false },
          pages: [{
            id: 'probe', plugin: 'probe', title: 'Probe', description: 'Probe',
            icon: 'message-square', ariaLabel: 'Probe', nav: 'primary', navOrder: 10, defaultPriority: 10,
            mode: 'module', layout: 'pane', widget: 'probe.main', omnibox: true, focus: true,
          }],
        },
      ],
    };

    const probeMod = `
      export function registerWidgets(_reg, host) {
        window.__s5fHost = host;
      }
      export function registerWorkbenchPlugin(wb) {
        wb.registerWidget('probe.main', (el) => {
          const d = document.createElement('div');
          d.dataset.s5f = 'ready';
          el.append(d);
        });
      }
    `;

    // Deliberately omit `imp-schema-version` so cold boot exercises unbound 1 -> 8 schema adoption.
    const html = `<!doctype html><html><head><meta charset="utf-8">
      <meta name="imp-instance-id" content="s5f-cdp">
      <meta name="imp-user-name" content="tester">
      <meta name="imp-ui-build-id" content="s5f-v1">
      <link rel="stylesheet" href="/ui/dist/theme.css">
      <script type="importmap">${JSON.stringify({
        imports: {
          '@imp/theme': '/assets/ui/theme/index.js',
          '@imp/theme/': '/assets/ui/theme/',
          '@imp/core/': '/assets/ui/core/',
          '@imp/components/': '/assets/ui/components/',
        },
      })}</script>
      <script type="application/json" id="imp-mvp-plugins">${JSON.stringify(manifest)}</script>
    </head><body><div id="imp-root"></div>
    <script type="module">
      delete window.SharedWorker;
      import { mountWorkbench, createMemoryUrlDriver } from '/packages/workbench/ui/dist/index.js';
      const wb = mountWorkbench(document.getElementById('imp-root'), {
        url: createMemoryUrlDriver('/?view=probe'),
        connectEvents: true,
        loadPlugins: true,
      });
      window.__s5fWb = wb;
    </script></body></html>`;

    const server = createServer(async (req, res) => {
      const u = new URL(req.url ?? '/', 'http://127.0.0.1');
      const p = u.pathname;
      if (p === '/') {
        res.writeHead(200, { 'content-type': MIME['.html']!, 'cache-control': 'no-store' });
        res.end(html);
        return;
      }
      if (p === '/api/events') {
        res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache', connection: 'keep-alive' });
        res.write(': open\n\n');
        sseClients.add(res);
        res.on('close', () => sseClients.delete(res));
        const emitHello = (): void => {
          res.write(`event: hello\ndata: ${JSON.stringify({
            store_id: 'default', store_uid: storeUid, schema_version: schemaVersion,
            head_seq: headSeq, events_floor_seq: 0, max_gap: 2000,
          })}\n\n`);
          res.write(`event: chrome_summary\ndata: ${JSON.stringify({
            seq: headSeq, store_id: 'default', waiting_count: 0, waiting_for_me_count: 0,
            open_approvals: 1, active_tasks: 0, tasks: null,
          })}\n\n`);
        };
        if (holdFirstHello) {
          holdFirstHello = false;
          releaseFirstHello = () => {
            emitHello();
            res.write(`event: resync\ndata: ${JSON.stringify({
              store_id: 'default', reason: 'schema_changed', store_uid: storeUid,
              schema_version: schemaVersion, head_seq: headSeq, requested_since: 0,
            })}\n\n`);
          };
        } else {
          emitHello();
        }
        return;
      }
      if (p === '/api/inbox' && req.method === 'GET') {
        inboxGets += 1;
        res.writeHead(200, { 'content-type': MIME['.json']! });
        res.end(JSON.stringify({ ok: true, store_id: 'default', pending_count: 0, by_kind: {}, count: 0, items: [] }));
        return;
      }
      if (p === '/api/auth/status') {
        res.writeHead(return401OnRead ? 401 : 200, { 'content-type': MIME['.json']! });
        res.end(JSON.stringify({ auth_required: return401OnRead, authenticated: !return401OnRead }));
        return;
      }
      if (p === '/api/commit' && req.method === 'POST') {
        await readBody(req);
        await new Promise<void>((r) => { releaseCommit = r; });
        const ackSeq = ++headSeq;
        res.writeHead(200, { 'content-type': MIME['.json']! });
        res.end(JSON.stringify({ ok: true, head_seq: ackSeq, seq: ackSeq, last_seq: ackSeq, events: [] }));
        return;
      }
      if (p === '/api/read' && req.method === 'POST') {
        const parsed = JSON.parse(await readBody(req)) as Record<string, unknown>;
        readBodies.push(parsed);
        if (return401OnRead) {
          read401Count += 1;
          res.writeHead(401, { 'content-type': MIME['.json']! });
          res.end(JSON.stringify({ error: 'unauthorized' }));
          return;
        }
        // Capture snapshot seq & rows before holding so in-flight SSE deltas arrive strictly after snapSeq.
        const capSeq = headSeq;
        const capUid = storeUid;
        const headers = {
          'content-type': MIME['.json']!,
          'x-imp-store-uid': capUid,
          'x-imp-store-schema-version': String(schemaVersion),
          'x-imp-store-seq': String(capSeq),
          'x-imp-store-floor-seq': '0',
        };
        if (parsed['Snapshot'] && typeof parsed['Snapshot'] === 'object') {
          const reads = ((parsed['Snapshot'] as { reads?: Array<Record<string, unknown>> }).reads ?? []);
          const results = reads.map((r) => {
            if (r['Edges']) return { Edges: queryEdges(r['Edges'] as { src?: string; dst?: string; kind?: string }) };
            if (r['TableQuery']) return { TableRows: [] };
            return { Nodes: [] };
          });
          if (armHold && reads.some((r) => 'Edges' in r)) {
            armHold = false;
            await new Promise<void>((r) => { holdNextEdgeSnap = r; });
          }
          res.writeHead(200, headers);
          res.end(JSON.stringify({
            Snapshot: { store_uid: capUid, schema_version: schemaVersion, seq: capSeq, events_floor_seq: 0, results },
          }));
          return;
        }
        if (parsed['Edges']) {
          res.writeHead(200, headers);
          res.end(JSON.stringify({ Edges: queryEdges(parsed['Edges'] as { src?: string; dst?: string; kind?: string }) }));
          return;
        }
        res.writeHead(200, headers);
        res.end(JSON.stringify({ Nodes: [] }));
        return;
      }
      if (p === '/api/mvp/plugins') {
        res.writeHead(200, { 'content-type': MIME['.json']! });
        res.end(JSON.stringify(manifest));
        return;
      }
      if (p === '/api/settings') {
        res.writeHead(200, { 'content-type': MIME['.json']! });
        res.end(JSON.stringify({ file: { path: '/tmp/c.toml', exists: true, writable: true, baseHash: 'h', overrideCount: 0 }, pendingRestartKeys: [], allowRestart: false, unmodeledSections: [], sections: [] }));
        return;
      }
      if (p === '/api/auth/logout') {
        res.writeHead(200, { 'content-type': MIME['.json']! });
        res.end('{"ok":true}');
        return;
      }
      if (p === '/api/version') {
        res.writeHead(200, { 'content-type': MIME['.json']! });
        res.end(JSON.stringify({ ui_version: 's5f-v1', asset_manifest_hash: '0123456789abcdef', schema_version: schemaVersion }));
        return;
      }
      if (p === `/plugin-assets/probe/${psha}/ui/dist/index.js`) {
        res.writeHead(200, { 'content-type': MIME['.js']! });
        res.end(probeMod);
        return;
      }
      if (p.startsWith('/assets/ui/')) {
        let rel = `clients/web/${decodeURIComponent(p.slice('/assets/ui/'.length))}`;
        if (!rel.endsWith('.js')) rel += '.js';
        const slash = rel.lastIndexOf('/');
        const abs = slash > 0 ? resolve(REPO_ROOT, rel.slice(0, slash), 'dist', rel.slice(slash + 1)) : '';
        if (abs.startsWith(REPO_ROOT + '/') && existsSync(abs)) {
          res.writeHead(200, { 'content-type': MIME['.js']! });
          res.end(readFileSync(abs));
          return;
        }
      }
      if (p.startsWith('/ui/') || p.startsWith('/packages/workbench/ui/')) {
        const abs = resolve(REPO_ROOT, p.startsWith('/ui/') ? `clients/web/${p.slice(4)}` : p.slice(1));
        if (abs.startsWith(REPO_ROOT + '/') && existsSync(abs)) {
          res.writeHead(200, { 'content-type': MIME[extname(abs)] ?? 'application/octet-stream' });
          res.end(readFileSync(abs));
          return;
        }
      }
      res.writeHead(404);
      res.end('not found');
    });
    await new Promise<void>((r) => server.listen(0, '127.0.0.1', () => r()));
    const baseUrl = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;

    const { cdp, close: closeChrome } = await launchChrome(chromeBin, 'imp-s5f-cdp-');
    const pageErrors: string[] = [];
    try {
      await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable')]);
      cdp.on('Runtime.exceptionThrown', (ev) => pageErrors.push(JSON.stringify(ev['exceptionDetails'])));
      await cdp.send('Page.navigate', { url: `${baseUrl}/` });
      await waitUntil(() => evalJs<boolean>(cdp, 'Boolean(window.__s5fWb && window.__s5fHost)'), 'probe host mount');
      await waitUntil(() => releaseFirstHello !== null, 'initial SSE open');

      // Write a fresh same-boot snap:* page BEFORE first hello(schema_version=8).
      const wroteCold = await evalJs<boolean>(cdp, `window.__s5fWb.offlineCache.putPage({
        key: 'snap:probe_cold', scopeKey: 'snap', kind: 'snap', payload: { warm: 'yes' }, asOfSeq: 100,
      })`);
      assert.equal(wroteCold, true);
      releaseFirstHello!();
      releaseFirstHello = null;
      await sleep(180);

      // Cold boot: 0 full-store Edges dump, <=2 /api/read, 1 GET /api/inbox, cold snap:* preserved & re-stamped.
      assert.equal(readBodies.some(isFullEdgeDump), false, '0 full-store Edges dump on cold boot');
      assert.ok(readBodies.length <= 2, `cold boot /api/read <= 2, got ${readBodies.length}: ${JSON.stringify(readBodies)}`);
      assert.equal(inboxGets, 1, `cold boot GET /api/inbox must fire once, got ${inboxGets}`);
      const coldSnap = await evalJs<{ schemaVersion: number; payload: { warm: string } } | null>(
        cdp,
        `window.__s5fWb.offlineCache.peekPage('snap:probe_cold', { schemaVersion: 8 })`,
      );
      assert.equal(coldSnap?.schemaVersion, 8, 'cold-boot snap:* re-stamped to schemaVersion 8');
      assert.equal(coldSnap?.payload.warm, 'yes');

      // Query 50 distinct scopes in one frame -> coalesces into 1 StoreRead::Snapshot (<=64 reads).
      const before50 = readBodies.length;
      await evalJs(cdp, `(() => {
        const st = window.__s5fHost.state;
        for (let i = 1; i <= 44; i++) void st.edges('msg-' + i, 'out').value;
        void st.edges('msg-0', 'in').value;
        void st.edges('node:msg-0', 'in', 'derived_from').value;
        void st.edges('agent:builder', 'in', 'mentions').value;
        void st.edges('human:owner', 'in', 'mentions').value;
        void st.edges('role:reviewer', 'in', 'mentions').value;
        void st.edges('agent:builder', 'out', 'working_on').value;
      })()`);
      await waitUntil(() => evalJs<boolean>(cdp, `window.__s5fHost.state.edges('msg-0', 'in').peek().length === 3`), 'coalesced scoped edges');
      const edgeSnaps50 = readBodies.slice(before50);
      assert.equal(edgeSnaps50.length, 1, `50 scopes in one frame must coalesce into 1 Snapshot, got ${edgeSnaps50.length}`);
      assert.equal(readBodies.some(isFullEdgeDump), false);

      // Verify prefix handling + repeat query issues 0 additional /api/read.
      const prefixCheck = await evalJs<Record<string, number>>(cdp, `(() => {
        const st = window.__s5fHost.state;
        return {
          out1: st.edges('msg-1', 'out').peek().length,
          inBare: st.edges('msg-0', 'in').peek().length,
          inDerived: st.edges('msg-0', 'in', 'derived_from').peek().length,
          inAgent: st.edges('agent:builder', 'in', 'mentions').peek().length,
          inHuman: st.edges('human:owner', 'in', 'mentions').peek().length,
          inRole: st.edges('role:reviewer', 'in', 'mentions').peek().length,
          workOn: st.edges('agent:builder', 'out', 'working_on').peek().length,
        };
      })()`);
      assert.deepEqual(prefixCheck, { out1: 1, inBare: 3, inDerived: 1, inAgent: 1, inHuman: 1, inRole: 1, workOn: 1 });
      await sleep(100);
      assert.equal(readBodies.length, before50 + 1, 'repeat reads of loaded scopes issue 0 /api/read');

      // Unhydrated `table.put`/`table.patch` SSE events (no inline row JSON; declined by `shouldHydrate`)
      // invalidate `models`, `quota_profiles`, `agents`, `plugins`, and `subscribeScopedDelta({ tables })`
      // with 0 spurious `TableGet` `/api/read` fetches (task-398).
      const beforeTblReads = readBodies.length;
      const tblBase = await evalJs<{ cat: number; quota: number }>(cdp, `(async () => {
        const h = window.__s5fHost;
        window.__s5fTblOps = [];
        window.__s5fTblUnsub = h.subscribeScopedDelta(
          { tables: ['plugins', 'models'], excludePrefixes: ['agent:'] },
          (ev) => {
            if (ev.kind === 'delta') {
              for (const op of ev.ops) {
                if (op.kind === 'emit_event') window.__s5fTblOps.push(op.eventKind + ':' + op.payload?.table);
              }
            }
          },
        );
        await window.__s5fWb.offlineCache.putPage({
          key: 'snap:settings_aux', scopeKey: 'snap', kind: 'snap', schemaVersion: 8,
          payload: { v: 1, providers: { data: { ok: true, plugins: [], providers: [] }, etag: 'W/"p1"', savedAt: 1 } },
        });
        return { cat: h.catalogVersion.peek(), quota: h.quotaVersion.peek() };
      })()`);
      sendSse('store_event', { store_id: 'default', seq: ++headSeq, kind: 'table.put', actor: 'a', target: 'models:m1', payload: { table: 'models', pk: 'm1' }, created_at: 99 });
      sendSse('store_event', { store_id: 'default', seq: ++headSeq, kind: 'table.patch', actor: 'a', target: 'quota_profiles:q1', payload: { table: 'quota_profiles', pk: 'q1', fields: ['limit'] }, created_at: 99 });
      sendSse('store_event', { store_id: 'default', seq: ++headSeq, kind: 'table.patch', actor: 'a', target: 'agent:w1', payload: { table: 'agents', pk: 'agent:w1', fields: ['status'] }, created_at: 99 });
      sendSse('store_event', { store_id: 'default', seq: ++headSeq, kind: 'table.put', actor: 'a', target: 'plugins:tasks', payload: { table: 'plugins', pk: 'tasks' }, created_at: 99 });
      sendSse('store_event', { store_id: 'default', seq: ++headSeq, kind: 'table.patch', actor: 'a', target: 'plugins:views', payload: { table: 'plugins', pk: 'views', fields: ['enabled'] }, created_at: 99 });
      await waitUntil(
        () => evalJs<boolean>(cdp, `window.__s5fHost.catalogVersion.peek() === ${tblBase.cat + 3} && window.__s5fHost.quotaVersion.peek() === ${tblBase.quota + 3}`),
        'unhydrated table.put/table.patch cache invalidation',
        3_000,
      );
      const tblAfter = await evalJs<{ ops: string[]; providersCleared: boolean }>(cdp, `(() => {
        window.__s5fTblUnsub?.();
        const aux = window.__s5fWb.offlineCache.peekPage('snap:settings_aux', { schemaVersion: 8 })?.payload;
        return { ops: window.__s5fTblOps, providersCleared: !aux?.providers };
      })()`);
      assert.deepEqual(tblAfter, {
        ops: ['table.put:models', 'table.put:plugins', 'table.patch:plugins'],
        providersCleared: true,
      });
      assert.equal(readBodies.length, beforeTblReads, 'unhydrated table.put/table.patch must issue 0 TableGet /api/read fetches');

      // In-flight SSE replay: hold Snapshot (captured at seq=100) for `msg-race`, stream edge.put + edge.deleted + node.deleted.
      armHold = true;
      await evalJs(cdp, `void window.__s5fHost.state.edges('msg-race', 'out').value`);
      await waitUntil(() => holdNextEdgeSnap !== null, 'in-flight Snapshot armed', 3_000);
      sendSse('store_event', {
        store_id: 'default', seq: ++headSeq, kind: 'edge.put', actor: 'a', target: 'msg-race',
        payload: { src: 'msg-race', dst: 'node:msg-0', kind: 'replies_to', created_at: 99 }, created_at: 99,
      }, headSeq);
      sendSse('store_event', {
        store_id: 'default', seq: ++headSeq, kind: 'edge.deleted', actor: 'a', target: 'msg-1',
        payload: { src: 'msg-1', dst: 'node:msg-0', kind: 'replies_to' }, created_at: 100,
      }, headSeq);
      sendSse('store_event', {
        store_id: 'default', seq: ++headSeq, kind: 'node.deleted', actor: 'a', target: 'msg-stale',
        payload: { id: 'msg-stale' }, created_at: 101,
      }, headSeq);
      await sleep(60);
      const releaseSnap = holdNextEdgeSnap!;
      holdNextEdgeSnap = null;
      releaseSnap();
      await waitUntil(
        () => evalJs<boolean>(
          cdp,
          `window.__s5fHost.state.edges('msg-race', 'out').peek().length === 1 && window.__s5fHost.state.edges('msg-1', 'out').peek().length === 0 && window.__s5fHost.state.edges('msg-0', 'in').peek().length === 2`,
        ),
        'in-flight SSE edge replay',
        5_000,
      );
      await sleep(160); // flush debounced snap:edges

      // Warm F5 reload at identical headSeq: 0 dup /api/inbox, 0 full-store dump, cold snap:* & snap:edges hydrated from IDB.
      readBodies.length = 0;
      inboxGets = 0;
      await cdp.send('Page.navigate', { url: `${baseUrl}/` });
      await waitUntil(() => evalJs<boolean>(cdp, 'Boolean(window.__s5fWb && window.__s5fHost)'), 'warm reload mount');
      await sleep(180);
      assert.equal(inboxGets, 1, `warm reload GET /api/inbox must fire once, got ${inboxGets}`);
      assert.equal(readBodies.some(isFullEdgeDump), false);
      const warmColdSnap = await evalJs<{ schemaVersion: number; payload: { warm: string } } | null>(
        cdp,
        `window.__s5fWb.offlineCache.getPage('snap:probe_cold')`,
      );
      assert.equal(warmColdSnap?.schemaVersion, 8, 'cold-boot snap:* must survive warm F5 in IDB');
      assert.equal(warmColdSnap?.payload.warm, 'yes');
      const readsBeforeWarmQuery = readBodies.length;
      const warmLen = await evalJs<number>(cdp, `window.__s5fHost.state.edges('msg-race', 'out').peek().length`);
      assert.equal(warmLen, 1, 'warm snap:edges hydrates prior edges immediately');
      await sleep(100);
      assert.equal(readBodies.length, readsBeforeWarmQuery, 'warm edgeLoadedSeq === headSeq skips repeat Snapshot read');

      // Live mid-stream `schema_changed` bump wipes stale unpinned pages without dropping freshly loaded scoped edges.
      await evalJs(cdp, `void window.__s5fHost.state.edges('msg-2', 'out').value`);
      await waitUntil(
        () => evalJs<boolean>(cdp, `window.__s5fHost.state.edges('msg-2', 'out').peek().length === 1`),
        'fresh scoped edge before live schema_changed',
        3_000,
      );
      schemaVersion = 9;
      sendSse('resync', {
        store_id: 'default', reason: 'schema_changed', store_uid: storeUid, schema_version: schemaVersion, head_seq: headSeq,
      });
      await waitUntil(
        () => evalJs<boolean>(cdp, `!window.__s5fWb.offlineCache.peekPage('snap:probe_cold')`),
        'live schema_changed evicts stale snap:* page',
        3_000,
      );
      assert.equal(
        await evalJs<number>(cdp, `window.__s5fHost.state.edges('msg-2', 'out').peek().length`),
        1,
        'live schema_changed preserves freshly loaded scoped edges',
      );

      // Gap resync invalidates and re-fetches active scope.
      edgeDb.push({ src: 'msg-race', dst: 'node:msg-gap', kind: 'cites', created_at: 200 });
      edgeDb.push({ src: 'msg-race', dst: 'node:msg-0', kind: 'replies_to', created_at: 99 });
      headSeq = 500;
      sendSse('resync', {
        store_id: 'default', reason: 'gap_exceeded', store_uid: storeUid,
        schema_version: schemaVersion, head_seq: headSeq, events_floor_seq: 400,
      });
      await waitUntil(() => evalJs<boolean>(cdp, `window.__s5fHost.state.edges('msg-race', 'out').peek().length === 2`), 'gap resync edge refresh', 5_000);

      // Optimistic outbox DeleteEdge hides cached snapshot edge immediately while pending.
      await evalJs(cdp, `void (window.__s5fMut = window.__s5fWb.state.mutate({
        clientOpId: 'op-del-edge',
        door: 'two-way',
        ops: [{ DeleteEdge: { src: 'msg-race', dst: 'node:msg-gap', kind: 'cites' } }],
      }).catch(() => null))`);
      await waitUntil(() => evalJs<boolean>(cdp, `window.__s5fHost.state.edges('msg-race', 'out').peek().length === 1`), 'pending outbox DeleteEdge masks snapshot edge', 3_000);
      await waitUntil(() => releaseCommit !== null, 'commit in flight', 3_000);
      releaseCommit!();
      releaseCommit = null;
      await evalJs(cdp, `Promise.resolve(window.__s5fMut).then((r) => Boolean(r))`);
      // Acked-but-unseen DeleteEdge stays masked until SSE advances past ackSeq.
      assert.equal(await evalJs<number>(cdp, `window.__s5fHost.state.edges('msg-race', 'out').peek().length`), 1);

      // >64 scopes chunk into bounded <=64-read Snapshot batches; >512 edges persist bounded snap:edges.
      for (let i = 0; i < 600; i += 1) {
        edgeDb.push({ src: 'msg-bulk', dst: `node:b-${i}`, kind: 'cites', created_at: 300 + i });
      }
      const before70 = readBodies.length;
      await evalJs(cdp, `(() => {
        const st = window.__s5fHost.state;
        void st.edges('msg-bulk', 'out').value;
        for (let i = 0; i < 69; i++) void st.edges('chunk-' + i, 'out').value;
      })()`);
      await waitUntil(() => readBodies.length >= before70 + 2, '2 bounded Snapshot chunks', 5_000);
      await waitUntil(() => evalJs<boolean>(cdp, `window.__s5fHost.state.edges('msg-bulk', 'out').peek().length === 600`), 'bulk edges loaded', 5_000);
      const chunkSizes = readBodies.slice(before70).map((b) => ((b as { Snapshot: { reads: unknown[] } }).Snapshot.reads.length));
      assert.deepEqual(chunkSizes, [64, 6]);
      await sleep(160);
      const boundedSnap = await evalJs<{ edges: number; scopes: number }>(cdp, `(() => {
        const p = window.__s5fWb.offlineCache.peekPage('snap:edges')?.payload;
        return { edges: p?.edges?.length ?? -1, scopes: p?.scopes?.length ?? -1 };
      })()`);
      assert.equal(boundedSnap.edges, 512, 'snap:edges capped at 512 edges');
      assert.equal(boundedSnap.scopes, 0, 'truncated snap:edges omits incomplete scope watermarks');

      // Store rotation wipes prior-store edges.
      storeUid = 'uid-s5f-2';
      headSeq = 5;
      edgeDb.length = 0;
      edgeDb.push({ src: 'msg-new', dst: 'node:msg-0', kind: 'replies_to', created_at: 1 });
      sendSse('store_changed', { store_id: 'default', reason: 'store_changed', store_uid: storeUid, schema_version: schemaVersion, head_seq: headSeq });
      await waitUntil(() => evalJs<boolean>(cdp, `window.__s5fHost.state.edges('msg-race', 'out').peek().length === 0`), 'store rotation edge wipe', 5_000);

      // Load one edge on new store, then verify 401 wipes edges + snap:edges without looping 401s.
      await evalJs(cdp, `void window.__s5fHost.state.edges('msg-new', 'out').value`);
      await waitUntil(() => evalJs<boolean>(cdp, `window.__s5fHost.state.edges('msg-new', 'out').peek().length === 1`), 'new store edge loaded', 5_000);
      await sleep(140);
      return401OnRead = true;
      await evalJs(cdp, `void window.__s5fHost.state.edges('msg-401', 'out').value`);
      await waitUntil(() => evalJs<boolean>(cdp, `window.__s5fHost.state.edges('msg-new', 'out').peek().length === 0 && !window.__s5fWb.offlineCache.peekPage('snap:edges')`), '401 edge wipe', 5_000);
      await sleep(120);
      assert.equal(read401Count, 1, '401 must pause edge flush instead of looping');
      return401OnRead = false;

      // Sign-out wipes L1 + IDB + edges cleanly.
      await evalJs(cdp, `window.__s5fWb.signOut({ navigate: false })`);
      const postSignOut = await evalJs<{ hasSnap: boolean; hasCold: boolean }>(cdp, `({
        hasSnap: Boolean(window.__s5fWb.offlineCache?.peekPage('snap:edges')),
        hasCold: Boolean(window.__s5fWb.offlineCache?.peekPage('snap:probe_cold')),
      })`);
      assert.deepEqual(postSignOut, { hasSnap: false, hasCold: false });
      assert.deepEqual(pageErrors, []);
    } finally {
      releaseCommit?.();
      await closeChrome();
      for (const c of sseClients) c.destroy();
      server.closeAllConnections?.();
      await new Promise<void>((r) => server.close(() => r()));
    }
  });

  it('5. live imp ui CDP: 0 full-store Edges dump, 0 duplicate GET /api/inbox on cold/warm boot, and real /api/blobs/{id}?w=320 isolation + non-inline SVG + 422 fallback', async (t) => {
    const chromeBin = findChromeBin();
    const impBin = resolveImpBinary();
    if (!chromeBin || !impBin) {
      if (process.env['IMP_REQUIRE_CDP'] === '1') assert.fail('requires headless Chrome and IMP_BIN');
      t.skip('requires headless Chrome and prebuilt imp binary');
      return;
    }

    const tmp = mkdtempSync(join(resolveTmpParent(), 'imp-s5f-live-'));
    for (const d of ['home', 'xdg', 'state', 'data']) mkdirSync(join(tmp, d), { recursive: true });
    const cfg = join(tmp, 'xdg', 'config.toml');
    writeFileSync(cfg, '[ui]\ndeveloper_mode = true\nuser_name = "tester"\nhot_reload = false\npoll_ms = 250\n', { mode: 0o600 });
    const upstreamPort = await allocPort();
    const upstreamUrl = `http://127.0.0.1:${upstreamPort}`;
    const env: NodeJS.ProcessEnv = { ...process.env };
    for (const k of Object.keys(env)) if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
    Object.assign(env, {
      HOME: join(tmp, 'home'),
      XDG_CONFIG_HOME: join(tmp, 'xdg'),
      XDG_STATE_HOME: join(tmp, 'state'),
      IMP_REPO_ROOT: REPO_ROOT,
      IMP_UI_ASSETS_ROOT: REPO_ROOT,
      IMP_STORE_NO_DAEMON: '1',
    });
    const srv = spawn(
      impBin,
      ['serve', 'ui', '--config', cfg, '--state', join(tmp, 'data', 'store.db'), '--bind', '127.0.0.1', '--port', String(upstreamPort), '--no-auth', '--no-hot-reload'],
      { cwd: REPO_ROOT, env, stdio: ['ignore', 'pipe', 'pipe'] },
    );

    const log: Array<{ method: string; url: string; body: string; status: number }> = [];
    const proxy = createServer((req, res) => {
      const chunks: Buffer[] = [];
      req.on('data', (c: Buffer) => chunks.push(c));
      req.on('end', () => {
        const raw = Buffer.concat(chunks);
        const method = req.method ?? 'GET';
        const url = req.url ?? '/';
        const headers = { ...req.headers, host: `127.0.0.1:${upstreamPort}` };
        if (headers['origin']) headers['origin'] = upstreamUrl;
        const up = httpRequest({ hostname: '127.0.0.1', port: upstreamPort, path: url, method, headers }, (upRes) => {
          if (url.startsWith('/api/')) {
            log.push({ method, url, body: url.startsWith('/api/read') ? raw.toString('utf8') : '', status: upRes.statusCode ?? 0 });
          }
          res.writeHead(upRes.statusCode ?? 502, upRes.headers);
          upRes.pipe(res);
        });
        up.on('error', () => { if (!res.headersSent) res.writeHead(502); res.end(); });
        res.on('close', () => { if (!res.writableEnded) up.destroy(); });
        up.end(raw);
      });
    });
    await new Promise<void>((r) => proxy.listen(0, '127.0.0.1', () => r()));
    const proxyUrl = `http://127.0.0.1:${(proxy.address() as AddressInfo).port}`;

    let closeChrome: (() => Promise<void>) | null = null;
    try {
      await waitUntil(async () => { try { return (await fetch(`${upstreamUrl}/readyz`)).ok; } catch { return false; } }, 'live imp ready', 15_000);
      const now = Date.now();
      const seedRes = await fetch(`${upstreamUrl}/api/commit`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({
          client_op_id: 's5f-seed-1',
          ops: [
            { PutNode: { id: 'msg-s5f-root', tags: ['message'], body: { author: 'human:tester', body: 'S5f root message', created_at: now - 5_000 } } },
            { PutNode: { id: 'msg-s5f-reply', tags: ['message'], body: { author: 'agent:builder', body: 'S5f reply message', thread_id: 'msg-s5f-root', created_at: now - 2_000 } } },
            { PutEdge: { src: 'msg-s5f-reply', dst: 'node:msg-s5f-root', kind: 'replies_to' } },
          ],
        }),
      });
      assert.equal(seedRes.status, 200, await seedRes.text());

      const launched = await launchChrome(chromeBin, 'imp-s5f-live-c-');
      const cdp = launched.cdp;
      closeChrome = launched.close;
      await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable')]);
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });

      const countFullDumps = () => log.filter((e) => {
        if (!e.url.startsWith('/api/read') || !e.body) return false;
        try { return isFullEdgeDump(JSON.parse(e.body)); } catch { return false; }
      }).length;
      const countInboxGets = () => log.filter((e) => e.method === 'GET' && e.url.startsWith('/api/inbox')).length;
      const countEdgeSnaps = () => log.filter((e) => e.url.startsWith('/api/read') && e.body.includes('"Snapshot"') && e.body.includes('"Edges"')).length;

      // Cold boot.
      log.length = 0;
      await cdp.send('Page.navigate', { url: `${proxyUrl}/` });
      await waitUntil(
        () => evalJs<boolean>(cdp, `Boolean(window.__impWorkbench?.pluginsSettled?.peek() && document.querySelector('[data-surface="swarm.feed"] article.swarm-entry'))`),
        'live cold boot feed',
        12_000,
      );
      await sleep(300);
      const coldFull = countFullDumps();
      const coldInbox = countInboxGets();
      const coldEdgeSnaps = countEdgeSnaps();
      assert.equal(coldFull, 0, `live cold boot must issue 0 full-store Edges dumps, got ${coldFull}`);
      assert.ok(coldInbox <= 1, `live cold boot must issue <= 1 GET /api/inbox, got ${coldInbox}`);
      assert.ok(coldEdgeSnaps <= 2, `live cold boot must issue <= 2 scoped Edge Snapshots, got ${coldEdgeSnaps}`);

      // Upload blobs after cold-boot idle prefetch so recent-attachment warming does not pre-cache full-res.
      const png1x1 = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBASc4220AAAAASUVORK5CYII=', 'base64');
      const pngUp = (await (await fetch(`${upstreamUrl}/api/blobs?filename=dot.png`, {
        method: 'POST', headers: { 'content-type': 'image/png' }, body: png1x1,
      })).json()) as { id: string };
      const svgBuf = Buffer.from('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 4 4"/>', 'utf8');
      const svgUp = (await (await fetch(`${upstreamUrl}/api/blobs?filename=icon.svg`, {
        method: 'POST', headers: { 'content-type': 'image/svg+xml' }, body: svgBuf,
      })).json()) as { id: string };
      const badPngBuf = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, 0x49, 0x48, 0x44, 0x52, 0, 0, 0, 0]);
      const badPngUp = (await (await fetch(`${upstreamUrl}/api/blobs?filename=bad.png`, {
        method: 'POST', headers: { 'content-type': 'image/png' }, body: badPngBuf,
      })).json()) as { id: string };
      assert.ok(pngUp.id && svgUp.id && badPngUp.id, `uploaded blobs: ${JSON.stringify({ pngUp, svgUp, badPngUp })}`);

      // Real thumbnail isolation, non-inline SVG, and real HTTP 422 fallback through offlineCache.
      const blobCheck = await evalJs<{
        pngThumbSafe: boolean;
        pngFullBefore: boolean;
        pngFullSize: number;
        svgSafe: boolean;
        svgSize: number;
        badPngSize: number;
      }>(cdp, `(async () => {
        const oc = window.__impWorkbench.offlineCache;
        const t = await oc.acquireBlobUrl(${JSON.stringify(pngUp.id)}, { thumbWidth: 320 });
        const fullBefore = Boolean(await oc.getBlob(${JSON.stringify(pngUp.id)}));
        const f = await oc.acquireBlobUrl(${JSON.stringify(pngUp.id)});
        const s = await oc.acquireBlobUrl(${JSON.stringify(svgUp.id)}, { thumbWidth: 320 });
        const b = await oc.acquireBlobUrl(${JSON.stringify(badPngUp.id)}, { thumbWidth: 320 });
        const out = { pngThumbSafe: t.safeInline, pngFullBefore: fullBefore, pngFullSize: f.size, svgSafe: s.safeInline, svgSize: s.size, badPngSize: b.size };
        t.release(); f.release(); s.release(); b.release();
        return out;
      })()`);
      assert.deepEqual(blobCheck, {
        pngThumbSafe: true,
        pngFullBefore: false,
        pngFullSize: png1x1.byteLength,
        svgSafe: false,
        svgSize: svgBuf.byteLength,
        badPngSize: badPngBuf.byteLength,
      });
      const svgThumbStatus = log.find((e) => e.url.startsWith(`/api/blobs/${svgUp.id}?w=320`))?.status;
      const badThumbStatus = log.find((e) => e.url.startsWith(`/api/blobs/${badPngUp.id}?w=320`))?.status;
      assert.equal(svgThumbStatus, 200, 'real server serves original SVG (kept non-inline)');
      assert.equal(badThumbStatus, 422, 'real server returns 422 for rejected raster ?w=320 before full-res fallback');

      // Warm F5 reload.
      await evalJs(cdp, `window.__s5fOldDoc = true`);
      log.length = 0;
      await cdp.send('Page.reload', { ignoreCache: false });
      await waitUntil(
        () => evalJs<boolean>(cdp, `Boolean(!window.__s5fOldDoc && window.__impWorkbench?.pluginsSettled?.peek() && document.querySelector('[data-surface="swarm.feed"] article.swarm-entry'))`),
        'live warm reload feed',
        12_000,
      );
      await sleep(300);
      const warmFull = countFullDumps();
      const warmInbox = countInboxGets();
      const warmEdgeSnaps = countEdgeSnaps();
      assert.equal(warmFull, 0, `live warm reload must issue 0 full-store Edges dumps, got ${warmFull}`);
      assert.ok(warmInbox <= 1, `live warm reload must issue <= 1 GET /api/inbox, got ${warmInbox}`);
      assert.ok(warmEdgeSnaps <= 2, `live warm reload must issue <= 2 scoped Edge Snapshots, got ${warmEdgeSnaps}`);
      console.log('[S5F_LIVE_RECEIPT]', JSON.stringify({ coldFull, coldInbox, coldEdgeSnaps, warmFull, warmInbox, warmEdgeSnaps, svgThumbStatus, badThumbStatus }));
    } finally {
      if (closeChrome) await closeChrome();
      proxy.closeAllConnections?.();
      await new Promise<void>((r) => proxy.close(() => r()));
      if (srv.exitCode === null) {
        srv.kill('SIGTERM');
        await Promise.race([new Promise((r) => srv.once('exit', r)), sleep(2000)]);
        if (srv.exitCode === null) srv.kill('SIGKILL');
      }
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});
