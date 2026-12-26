// M1.2 deterministic unit + real Chromium CDP integration suite for the unified
// 3-tier client cache (L1 sync 16 MiB byte-accounted LRU -> L2 scoped IndexedDB
// imp-ui-v2 <= 24 MiB data + <= 32 MiB thumb-only blobs with <= 8 ms P2 idle
// slices -> L3 Service Worker CacheStorage <= 12 MiB with auth/hot-reload and
// dev-safe immutable-only fencing), single-RTT GET /api/boot hydration, and SSE
// domain_rev coherence through SharedWorker + direct EventSource fallback.

import assert from 'node:assert/strict';
import { spawn, type ChildProcess } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, type Server, type ServerResponse } from 'node:http';
import { registerHooks } from 'node:module';
import { createServer as createNetServer } from 'node:net';
import { dirname, extname, join, resolve } from 'node:path';
import { performance } from 'node:perf_hooks';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

import { connectCdp, findChromeBin, resolveTmpParent, type CdpClient } from '../../../../ui/tests/craft_tier_a.ts';
import type { EventSourceLike, MuxPort, SseClientMsg, SseWorkerMsg } from '@imp/core/host/sse_worker';
import type { BootResponsePayload } from '../offline_cache.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '..', '..', '..', '..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme' || specifier.startsWith('@imp/theme/')) {
      const sub = specifier === '@imp/theme' ? 'index' : specifier.slice('@imp/theme/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'ui/theme', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'ui/core', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'ui/components', `${sub}.ts`)).href, context);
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

const [
  { createImpClient },
  idbMod,
  swMod,
  stateMod,
  sseMod,
  storeMod,
  oc,
] = await Promise.all([
  import('@imp/core/host/client'),
  import('@imp/core/idb'),
  import('@imp/core/sw'),
  import('@imp/core/state'),
  import('@imp/core/host/sse_worker'),
  import('@imp/core/host/store'),
  import('../offline_cache.ts'),
]);

const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));
const sanitizeUidTok = (uid: string): string => uid.replace(/[^A-Za-z0-9_-]/g, '').slice(0, 12) || '0';
const qhashOf = (...parts: string[]): string =>
  createHash('sha256').update(parts.join('\0')).digest('hex').slice(0, 16);

function makeWeakEtag(
  domain: string,
  storeUid: string,
  viewerScope: string,
  drev: number,
  vrev: number,
  ...qparts: string[]
): string {
  const esc = domain.replace(/[^!-~]|["\\%]/g, (c) => `%${c.charCodeAt(0).toString(16).toUpperCase().padStart(2, '0')}`);
  return `W/"${esc}:${sanitizeUidTok(storeUid)}:${viewerScope}:${drev}:${vrev}:${qhashOf(domain, storeUid, ...qparts)}"`;
}

function weakMatch(inm: string | null, etag: string): boolean {
  if (!inm) return false;
  if (inm.trim() === '*') return true;
  const strip = (s: string): string => s.trim().replace(/^W\//i, '');
  const target = strip(etag);
  return inm.split(',').some((c) => strip(c) === target);
}

function jsonRes(body: unknown, etag?: string, status = 200): Response {
  const headers: Record<string, string> = {
    'content-type': 'application/json; charset=utf-8',
    'cache-control': 'private, no-cache',
    vary: 'Authorization, Cookie, X-Impromptu-Principal',
  };
  if (etag) headers['etag'] = etag;
  return new Response(JSON.stringify(body), { status, headers });
}

function notModifiedRes(etag: string): Response {
  return new Response(null, {
    status: 304,
    headers: {
      'cache-control': 'private, no-cache',
      vary: 'Authorization, Cookie, X-Impromptu-Principal',
      etag,
    },
  });
}

// Deterministic in-memory IDBFactory with optional QuotaExceededError / SecurityError injection.
class MemReq<T = unknown> {
  result!: T;
  error: DOMException | null = null;
  onsuccess: ((ev: Event) => void) | null = null;
  onerror: ((ev: Event) => void) | null = null;
}

class MemObjectStore {
  readonly keyPath: string;
  private readonly map: Map<string, unknown>;
  private readonly tx: MemTx;
  private readonly shouldFailPut: (storeName: string, value: unknown) => DOMException | null;
  private readonly name: string;
  constructor(
    name: string,
    keyPath: string,
    map: Map<string, unknown>,
    tx: MemTx,
    shouldFailPut: (storeName: string, value: unknown) => DOMException | null,
  ) {
    this.name = name;
    this.keyPath = keyPath;
    this.map = map;
    this.tx = tx;
    this.shouldFailPut = shouldFailPut;
  }
  createIndex(): void {}
  private run<T>(fn: () => T, err?: DOMException | null): MemReq<T> {
    const r = new MemReq<T>();
    this.tx.enqueue(() => {
      if (err) {
        r.error = err;
        r.onerror?.(new Event('error'));
        this.tx.fail(err);
        return;
      }
      r.result = fn();
      r.onsuccess?.(new Event('success'));
    });
    return r;
  }
  get(key: string): MemReq<unknown> {
    return this.run(() => (this.map.has(key) ? structuredClone(this.map.get(key)) : undefined));
  }
  getAll(): MemReq<unknown[]> {
    return this.run(() => [...this.map.values()].map((v) => structuredClone(v)));
  }
  getAllKeys(): MemReq<string[]> {
    return this.run(() => [...this.map.keys()]);
  }
  put(value: Record<string, unknown>): MemReq<string> {
    const err = this.shouldFailPut(this.name, value);
    return this.run(() => {
      const k = String(value[this.keyPath]);
      this.map.set(k, structuredClone(value));
      return k;
    }, err);
  }
  delete(key: string): MemReq<undefined> {
    return this.run(() => { this.map.delete(key); return undefined; });
  }
  clear(): MemReq<undefined> {
    return this.run(() => { this.map.clear(); return undefined; });
  }
  openCursor(): MemReq<unknown> {
    const r = new MemReq<unknown>();
    this.tx.enqueue(() => {
      const entries = [...this.map.entries()];
      let idx = 0;
      const emit = (): void => {
        if (idx >= entries.length) {
          r.result = null;
          r.onsuccess?.(new Event('success'));
          return;
        }
        const [k, v] = entries[idx]!;
        r.result = {
          key: k,
          primaryKey: k,
          value: structuredClone(v),
          delete: () => this.delete(k),
          continue: () => { idx += 1; this.tx.enqueue(emit); },
        };
        r.onsuccess?.(new Event('success'));
      };
      emit();
    });
    return r;
  }
}

class MemTx {
  error: DOMException | null = null;
  oncomplete: ((ev: Event) => void) | null = null;
  onerror: ((ev: Event) => void) | null = null;
  onabort: ((ev: Event) => void) | null = null;
  private pending = 0;
  private failed = false;
  private scheduled = false;
  private readonly db: MemDb;
  constructor(db: MemDb) { this.db = db; this.scheduleComplete(); }
  private scheduleComplete(): void {
    if (this.scheduled) return;
    this.scheduled = true;
    queueMicrotask(() => {
      this.scheduled = false;
      if (this.failed) return;
      if (this.pending === 0) this.oncomplete?.(new Event('complete'));
    });
  }
  enqueue(fn: () => void): void {
    this.pending += 1;
    queueMicrotask(() => {
      this.pending -= 1;
      if (!this.failed) fn();
      if (!this.failed && this.pending === 0) this.scheduleComplete();
    });
  }
  fail(err: DOMException): void {
    if (this.failed) return;
    this.failed = true;
    this.error = err;
    this.onerror?.(new Event('error'));
    this.onabort?.(new Event('abort'));
  }
  abort(): void {
    this.fail(new DOMException('AbortError', 'AbortError'));
  }
  objectStore(name: string): MemObjectStore {
    return this.db.getStore(name, this);
  }
}

class MemDb {
  readonly name: string;
  version: number;
  onversionchange: ((ev: Event) => void) | null = null;
  onclose: ((ev: Event) => void) | null = null;
  readonly stores = new Map<string, { keyPath: string; rows: Map<string, unknown> }>();
  readonly shouldFailPut: (storeName: string, value: unknown) => DOMException | null;
  readonly objectStoreNames = {
    contains: (name: string): boolean => this.stores.has(name),
  };
  constructor(
    name: string,
    version: number,
    shouldFailPut: (storeName: string, value: unknown) => DOMException | null,
  ) {
    this.name = name;
    this.version = version;
    this.shouldFailPut = shouldFailPut;
  }
  createObjectStore(name: string, opts?: { keyPath?: string }): MemObjectStore {
    const keyPath = opts?.keyPath ?? 'key';
    const rows = new Map<string, unknown>();
    this.stores.set(name, { keyPath, rows });
    return new MemObjectStore(name, keyPath, rows, new MemTx(this), this.shouldFailPut);
  }
  getStore(name: string, tx: MemTx): MemObjectStore {
    const s = this.stores.get(name);
    if (!s) throw new DOMException(`Missing store ${name}`, 'NotFoundError');
    return new MemObjectStore(name, s.keyPath, s.rows, tx, this.shouldFailPut);
  }
  transaction(): MemTx { return new MemTx(this); }
  close(): void {}
}

function createMemIdb(opts?: {
  readonly openError?: DOMException;
  readonly failPut?: (storeName: string, value: unknown) => DOMException | null;
}): { readonly factory: IDBFactory; readonly dbs: Map<string, MemDb> } {
  const dbs = new Map<string, MemDb>();
  const failPut = opts?.failPut ?? (() => null);
  const factory = {
    open(name: string, version = 1) {
      if (opts?.openError?.name === 'SecurityError') throw opts.openError;
      const req = new MemReq<MemDb>() as MemReq<MemDb> & { onupgradeneeded: ((ev: Event) => void) | null; transaction: MemTx | null };
      req.onupgradeneeded = null;
      req.transaction = null;
      queueMicrotask(() => {
        if (opts?.openError) {
          req.error = opts.openError;
          req.onerror?.(new Event('error'));
          return;
        }
        let db = dbs.get(name);
        const upgrade = !db || db.version < version;
        if (!db) {
          db = new MemDb(name, version, failPut);
          dbs.set(name, db);
        } else {
          db.version = version;
        }
        req.result = db;
        if (upgrade) req.onupgradeneeded?.(new Event('upgradeneeded'));
        req.onsuccess?.(new Event('success'));
      });
      return req;
    },
    deleteDatabase(name: string) {
      const req = new MemReq<undefined>();
      queueMicrotask(() => {
        dbs.delete(name);
        req.onsuccess?.(new Event('success'));
      });
      return req;
    },
    async databases() {
      return [...dbs.values()].map((d) => ({ name: d.name, version: d.version }));
    },
  } as unknown as IDBFactory;
  return { factory, dbs };
}

// Deterministic in-memory CacheStorage for L3 Service Worker verification.
function createMemCacheStorage(): { readonly caches: CacheStorage; readonly raw: Map<string, Map<string, Response>> } {
  const raw = new Map<string, Map<string, Response>>();
  const keyOf = (req: RequestInfo | URL): string =>
    typeof req === 'string' ? req : req instanceof URL ? req.href : req.url;
  const wrap = (m: Map<string, Response>): Cache => ({
    async match(req: RequestInfo | URL) { return m.get(keyOf(req))?.clone(); },
    async put(req: RequestInfo | URL, res: Response) { m.set(keyOf(req), res.clone()); },
    async delete(req: RequestInfo | URL) { return m.delete(keyOf(req)); },
    async keys() { return [...m.keys()].map((u) => new Request(u)); },
    async matchAll() { return [...m.values()].map((r) => r.clone()); },
    async add() { throw new Error('unused'); },
    async addAll() { throw new Error('unused'); },
  } as unknown as Cache);
  const caches = {
    async open(name: string) {
      let m = raw.get(name);
      if (!m) raw.set(name, m = new Map());
      return wrap(m);
    },
    async has(name: string) { return raw.has(name); },
    async delete(name: string) { return raw.delete(name); },
    async keys() { return [...raw.keys()]; },
    async match(req: RequestInfo | URL) {
      for (const m of raw.values()) {
        const r = m.get(keyOf(req));
        if (r) return r.clone();
      }
      return undefined;
    },
  } as unknown as CacheStorage;
  return { caches, raw };
}

async function allocPort(): Promise<number> {
  return new Promise((resolvePort, reject) => {
    const srv = createNetServer();
    srv.on('error', reject);
    srv.listen(0, '127.0.0.1', () => {
      const addr = srv.address();
      const port = typeof addr === 'object' && addr ? addr.port : 0;
      srv.close(() => resolvePort(port));
    });
  });
}

async function waitUntil(fn: () => Promise<boolean> | boolean, label: string, timeoutMs = 10_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (await fn()) return;
    await sleep(20);
  }
  throw new Error(`timed out waiting for ${label}`);
}

const CHROME_BIN = process.env['IMP_SKIP_CDP'] === '1' ? null : findChromeBin();

describe('M1.2 unified 3-tier client cache (L1/L2/L3), /api/boot hydration & SSE domain_rev coherence', () => {
  it('1. enforces exact L1 16 MiB byte-accounted LRU (multi-byte UTF-8), L2 24/32 MiB & L3 12 MiB budgets, and 0 ms sync frame-0 peek', async () => {
    assert.equal(stateMod.MAX_L1_CACHE_BYTES, 16 * 1024 * 1024);
    assert.equal(oc.MAX_L1_PAGES_BYTES, 16 * 1024 * 1024);
    assert.equal(idbMod.MAX_IDB_DATA_BYTES, 24 * 1024 * 1024);
    assert.equal(oc.MAX_THUMB_BLOBS_BYTES, 32 * 1024 * 1024);
    assert.equal(idbMod.MAX_IDB_THUMB_BLOBS_BYTES, 32 * 1024 * 1024);
    assert.equal(swMod.SW_MAX_CACHE_BYTES, 12 * 1024 * 1024);
    assert.equal(idbMod.MAX_P2_CHECKPOINT_SLICE_MS, 8);
    assert.equal(idbMod.IDB_PREFIX, 'imp-ui-v2');

    // Clamp even if caller requests > 16 MiB.
    const clamped = oc.createReadCache({ maxL1Bytes: 64 * 1024 * 1024 });
    assert.equal(clamped.maxL1Bytes, oc.MAX_L1_PAGES_BYTES);
    clamped.dispose();

    // Multi-byte UTF-8 accounting (ASCII + 2-byte + 3-byte CJK + 4-byte surrogate pair).
    const utf8Sample = 'imp-\u00e9-\u6f22-\u{1f680}-cache';
    assert.equal(idbMod.utf8ByteLength(utf8Sample), Buffer.byteLength(utf8Sample, 'utf8'));

    // Push 18 MiB across 36 x ~512 KiB multi-byte JSON projections and verify hard 16 MiB LRU cap.
    const uid = '01945f2c-8a1b-7000-8000-112233445566';
    const vs = 'a1b2c3d4e5f60708';
    const chunk = '\u6f22'.repeat(170_000); // 510,000 UTF-8 bytes (3 bytes/char, 170k UTF-16 units)
    let originHits = 0;
    const rc = oc.createReadCache({
      baseOrigin: 'http://imp.test',
      maxEntryBytes: 1024 * 1024,
      transport: async (url) => {
        originHits += 1;
        const u = new URL(url, 'http://imp.test');
        const idx = (u.searchParams.get('thread_root_id') ?? 't0').slice(1);
        const body = { id: idx, pad: chunk };
        return jsonRes(body, makeWeakEtag(`thread:t${idx}`, uid, vs, 1, 0, idx));
      },
    });
    const revs: Record<string, number> = { channels: 1, plugins: 1 };
    for (let i = 0; i < 36; i += 1) revs[`thread:t${i}`] = 1;
    rc.applyBootPayload({
      as_of_seq: 10,
      store_uid: uid,
      schema_version: 5,
      domain_revs: revs,
      viewer_revs: {},
      chrome_summary: null,
      active_seed: null,
    }, { etag: makeWeakEtag('boot', uid, vs, 10, 0, 'init') });
    rc.noteSseConnected();

    for (let i = 0; i < 36; i += 1) {
      const r = await rc.request(`/api/feed?thread_root_id=t${i}`);
      assert.equal(r.status, 200);
      assert.ok(
        rc.l1Bytes <= oc.MAX_L1_PAGES_BYTES,
        `L1 bytes ${rc.l1Bytes} exceeded 16 MiB cap at entry ${i}`,
      );
      // Keep t0 hot on every step to prove true LRU retention (not FIFO).
      if (i > 0) {
        const t0 = performance.now();
        const hot = rc.peek<{ id: string }>('/api/feed?thread_root_id=t0');
        const dt = performance.now() - t0;
        assert.equal(hot?.fresh, true);
        assert.equal(hot?.data.id, '0');
        assert.ok(dt < 5, `sync L1 peek took ${dt.toFixed(3)} ms`);
      }
    }
    const st = rc.stats();
    assert.equal(originHits, 36);
    assert.ok(st.l1Bytes <= oc.MAX_L1_PAGES_BYTES && st.l1Bytes > 15 * 1024 * 1024);
    assert.ok(st.l1Evictions >= 4, `expected >= 4 LRU evictions, got ${st.l1Evictions}`);
    assert.equal(rc.peek('/api/feed?thread_root_id=t0')?.fresh, true, 'recently touched t0 must survive LRU');
    assert.equal(rc.peek('/api/feed?thread_root_id=t1'), null, 'coldest t1 must be evicted');
    assert.equal(rc.peek('/api/feed?thread_root_id=t35')?.fresh, true, 'newest t35 must remain in L1');

    // Revisiting retained t0 & t35 issues zero HTTP requests.
    originHits = 0;
    assert.equal((await (await rc.request('/api/feed?thread_root_id=t0')).json() as { id: string }).id, '0');
    assert.equal((await (await rc.request('/api/feed?thread_root_id=t35')).json() as { id: string }).id, '35');
    assert.equal(originHits, 0);
    rc.dispose();
  });

  it('2. hydrates single-RTT GET /api/boot (200 + warm 304), serves 0-HTTP revisits, and reconciles 12-char ETag uid with 36-char store_uid', async () => {
    const uid = '01945f2c-8a1b-7000-8000-112233445566';
    const uidSamePrefixRotated = '01945f2c-8a1b-7000-8000-999999999999';
    const vs = '1122334455667788';
    const calls: Array<{ url: string; inm: string | null }> = [];
    const revs: Record<string, number> = {
      channels: 3,
      'feed:main': 5,
      'thread:m1': 2,
      tasks: 4,
      inbox: 2,
      waiting: 1,
      flywheel: 1,
      plugins: 1,
      settings: 2,
      models: 1,
      agents: 1,
      quota: 1,
      views: 1,
      shell: 1,
      diff: 1,
    };
    const viewerRevs: Record<string, number> = { channels: 2, 'feed:main': 0, tasks: 0 };
    const bootEtag = (): string =>
      makeWeakEtag('boot', uid, vs, 12, 2, JSON.stringify(revs), JSON.stringify(viewerRevs));

    const memIdb = createMemIdb();
    const idb = idbMod.createIdbStorage({
      instanceId: 'local',
      principalHash: 'ph-alice',
      storeId: 'default',
      indexedDB: memIdb.factory,
    });
    const l2 = oc.createOfflineCache({ idb: idb });
    const bootSummaries: unknown[] = [];
    const fenceResets: string[] = [];

    const rc = oc.createReadCache({
      baseOrigin: 'http://imp.test',
      l2,
      scheduleIdle: (cb) => { const id = setTimeout(cb, 0); return () => clearTimeout(id); },
      onBootPayload: (p) => bootSummaries.push(p.chrome_summary),
      onFenceReset: (ev) => fenceResets.push(`${ev.reason}:${ev.prevStoreUid}->${ev.nextStoreUid}`),
      transport: async (url, init) => {
        const u = new URL(url, 'http://imp.test');
        const inm = new Headers(init?.headers).get('if-none-match');
        calls.push({ url: `${u.pathname}${u.search}`, inm });
        if (u.pathname === '/api/boot') {
          const et = bootEtag();
          if (weakMatch(inm, et)) return notModifiedRes(et);
          const payload: BootResponsePayload = {
            as_of_seq: 42,
            store_uid: uid,
            schema_version: 7,
            domain_revs: { ...revs },
            viewer_revs: { ...viewerRevs },
            chrome_summary: { seq: 42, store_id: 'default', waiting_count: 1, waiting_for_me_count: 1, open_approvals: 0, active_tasks: 2, tasks: null },
            active_seed: {
              view: 'chat',
              channel: 'main',
              channels: [{ id: 'main', unread: 0 }],
              feed: { channel: 'main', limit: 50, has_more: false, messages: [{ id: 'm1', body: 'hello' }] },
            },
          };
          return jsonRes(payload, et);
        }
        if (u.pathname === '/api/tasks') {
          const et = makeWeakEtag('tasks', uid, vs, revs['tasks']!, 0, 'list');
          return weakMatch(inm, et) ? notModifiedRes(et) : jsonRes({ tasks: [{ id: 'task-1', rev: revs['tasks'] }] }, et);
        }
        if (u.pathname === '/api/feed' && u.searchParams.get('thread_root_id') === 'm1') {
          const et = makeWeakEtag('thread:m1', uid, vs, revs['thread:m1']!, viewerRevs['thread:m1'] ?? 0, 'thread');
          return weakMatch(inm, et) ? notModifiedRes(et) : jsonRes({ messages: [{ id: 'm1' }, { id: 'm2' }] }, et);
        }
        if (u.pathname === '/api/inbox') {
          const et = makeWeakEtag('inbox', uid, vs, revs['inbox']!, 0, 'inbox');
          return weakMatch(inm, et) ? notModifiedRes(et) : jsonRes({ ok: true, count: 0, items: [] }, et);
        }
        throw new Error(`unexpected URL ${url}`);
      },
    });

    // Single-RTT cold boot hydrates chrome_summary + active chat seed (channels + feed:main).
    const bootRes = await rc.fetchBoot({ view: 'chat', channel: 'main' });
    rc.noteSseConnected();
    assert.equal(bootRes.ok, true);
    assert.equal(bootRes.notModified, false);
    assert.equal(calls.length, 1);
    assert.equal(bootSummaries.length, 1);

    // Boot-seeded /api/channels & /api/feed?channel=main&limit=50 revisit with 0 HTTP requests.
    calls.length = 0;
    for (let i = 0; i < 4; i += 1) {
      const ch = await (await rc.request('/api/channels')).json() as { channels: Array<{ id: string }> };
      const fd = await (await rc.request('/api/feed?channel=main&limit=50')).json() as { messages: Array<{ id: string }> };
      assert.equal(ch.channels[0]?.id, 'main');
      assert.equal(fd.messages[0]?.id, 'm1');
    }
    assert.equal(calls.length, 0, 'boot-seeded chat/channel revisits must issue 0 HTTP requests');

    // First visit to tasks/thread/inbox returns 12-char ETag uid; must NOT false-reset 36-char fence,
    // and all subsequent revisits must issue 0 HTTP requests.
    await rc.request('/api/tasks');
    await rc.request('/api/feed?thread_root_id=m1');
    await rc.request('/api/inbox');
    assert.equal(calls.length, 3);
    assert.deepEqual(fenceResets, [], '12-char ETag uid matching 36-char store_uid must not trigger fence reset');

    calls.length = 0;
    for (let i = 0; i < 5; i += 1) {
      await rc.request('/api/tasks');
      await rc.request('/api/tasks?store_id=default'); // canonicalized to /api/tasks
      await rc.request('/api/feed?thread_root_id=m1');
      await rc.request('/api/inbox');
      await rc.request('/api/channels');
    }
    assert.equal(calls.length, 0, 'matching (domain_rev, viewer_rev) revisits must issue 0 HTTP requests');
    await rc.flushIdle();

    // Warm reload on a fresh L1 attached to same imp-ui-v2 L2: /api/boot returns 304 and L2 serves routes with 0 GETs.
    rc.dispose();
    const rcWarm = oc.createReadCache({
      baseOrigin: 'http://imp.test',
      l2,
      scheduleIdle: (cb) => { const id = setTimeout(cb, 0); return () => clearTimeout(id); },
      onFenceReset: (ev) => fenceResets.push(`${ev.reason}:${ev.prevStoreUid}->${ev.nextStoreUid}`),
      transport: async (url, init) => {
        const u = new URL(url, 'http://imp.test');
        const inm = new Headers(init?.headers).get('if-none-match');
        calls.push({ url: `${u.pathname}${u.search}`, inm });
        if (u.pathname === '/api/boot') {
          const et = bootEtag();
          assert.ok(weakMatch(inm, et), 'warm /api/boot must send persisted If-None-Match');
          return notModifiedRes(et);
        }
        throw new Error(`unexpected route fetch on warm L2 hit: ${url}`);
      },
    });
    const warmBoot = await rcWarm.fetchBoot({ view: 'chat', channel: 'main' });
    rcWarm.noteSseConnected();
    assert.equal(warmBoot.ok, true);
    assert.equal(warmBoot.notModified, true);
    assert.equal(calls.length, 1);
    calls.length = 0;
    const warmTasks = await (await rcWarm.request('/api/tasks')).json() as { tasks: Array<{ id: string }> };
    const warmThread = await (await rcWarm.request('/api/feed?thread_root_id=m1')).json() as { messages: Array<{ id: string }> };
    const warmChannels = await (await rcWarm.request('/api/channels')).json() as { channels: Array<{ id: string }> };
    assert.equal(warmTasks.tasks[0]?.id, 'task-1');
    assert.equal(warmThread.messages.length, 2);
    assert.equal(warmChannels.channels[0]?.id, 'main');
    assert.equal(calls.length, 0, 'warm L2 hits after 304 /api/boot must issue 0 route HTTP requests');
    assert.equal(rcWarm.stats().l2Hits, 3);
    assert.equal(rcWarm.stats().boot304, 1);

    // Reverse order: ETag 12-char uid first -> upgraded cleanly by 36-char /api/boot -> hard-reset on same-12-prefix UUID change.
    const rcRev = oc.createReadCache({
      baseOrigin: 'http://imp.test',
      onFenceReset: (ev) => fenceResets.push(`${ev.reason}:${ev.prevStoreUid}->${ev.nextStoreUid}`),
      transport: async () => jsonRes({ tasks: [{ id: 't-pre' }] }, makeWeakEtag('tasks', uid, vs, 4, 0, 'list')),
    });
    await rcRev.request('/api/tasks');
    rcRev.applyBootPayload({
      as_of_seq: 42,
      store_uid: uid,
      schema_version: 7,
      domain_revs: { tasks: 4, plugins: 0, settings: 0 },
      viewer_revs: { tasks: 0 },
      chrome_summary: null,
      active_seed: null,
    }, { etag: bootEtag() });
    rcRev.noteSseConnected();
    assert.deepEqual(fenceResets, [], 'upgrading 12-char ETag uid to matching 36-char store_uid must preserve L1');
    assert.equal(rcRev.peek('/api/tasks')?.fresh, true);
    assert.equal(rcRev.syncFence({ storeUid: uidSamePrefixRotated, schemaVersion: 7 }), true);
    assert.equal(rcRev.peek('/api/tasks'), null, 'same-12-prefix UUID rotation must wipe L1');
    assert.equal(fenceResets.length, 1);

    rcRev.dispose();
    rcWarm.dispose();
    l2.dispose();
    await idb.purge();
  });

  it('3. paints frame-0 from L1 and coalesces 1 conditional GET on domain_rev & viewer_revs bumps via SharedWorker + direct EventSource', async () => {
    const uid = '01945f2c-8a1b-7000-8000-abcdef123456';
    const etagViewerScope = 'aaaa1111bbbb2222';
    const principalHash = '9988776655443322'; // distinct from compute_viewer_etag_scope, matching Rust server
    const revs: Record<string, number> = { tasks: 2, channels: 1, 'feed:main': 1, plugins: 1, settings: 1, diff: 1, waiting: 1 };
    const vrevs: Record<string, number> = { channels: 1 };
    let taskTitle = 'v2';
    let unread = 0;
    let gateTasks: (() => void) | null = null;
    const calls: Array<{ method: string; path: string; inm: string | null }> = [];

    // Wire real SseMuxHub + StoreTransport in SharedWorker mode AND direct EventSource fallback mode.
    class FakeEs implements EventSourceLike {
      onopen: ((ev: Event) => void) | null = null;
      onerror: ((ev: Event) => void) | null = null;
      private readonly ls = new Map<string, Array<(ev: MessageEvent) => void>>();
      addEventListener(type: string, fn: (ev: MessageEvent) => void): void {
        let a = this.ls.get(type);
        if (!a) this.ls.set(type, a = []);
        a.push(fn);
      }
      emit(type: string, data: unknown, lastEventId = ''): void {
        const ev = { data: JSON.stringify(data), lastEventId } as MessageEvent;
        for (const fn of this.ls.get(type) ?? []) fn(ev);
      }
      open(): void { this.onopen?.(new Event('open')); }
      close(): void {}
    }
    let activeEs: FakeEs | null = null;
    const hub = sseMod.createSseMuxHub({
      baseOrigin: 'http://imp.test',
      createEventSource: () => (activeEs = new FakeEs()),
      probeAuth: async () => false,
    });
    const makeChannel = (): { readonly clientPort: { onmessage: ((ev: MessageEvent) => void) | null; postMessage(m: SseClientMsg): void; start(): void; close(): void }; readonly hubPort: MuxPort } => {
      const clientPort = {
        onmessage: null as ((ev: MessageEvent) => void) | null,
        postMessage(msg: SseClientMsg) { queueMicrotask(() => hubPort.onmessage?.({ data: msg } as MessageEvent)); },
        start() {},
        close() {},
      };
      const hubPort: MuxPort = {
        onmessage: null,
        postMessage(msg: SseWorkerMsg) { queueMicrotask(() => clientPort.onmessage?.({ data: msg } as MessageEvent)); },
        start() {},
        close() {},
      };
      return { clientPort, hubPort };
    };

    const rc = oc.createReadCache({
      baseOrigin: 'http://imp.test',
      transport: async (url, init) => {
        const u = new URL(url, 'http://imp.test');
        const method = (init?.method ?? 'GET').toUpperCase();
        const inm = new Headers(init?.headers).get('if-none-match');
        calls.push({ method, path: `${u.pathname}${u.search}`, inm });
        if (method === 'POST' && u.pathname === '/api/tasks') {
          revs['tasks'] = (revs['tasks'] ?? 0) + 1;
          taskTitle = `post-${revs['tasks']}`;
          return jsonRes({ ok: true, id: 'task-2' });
        }
        if (u.pathname === '/api/tasks') {
          if (gateTasks) await new Promise<void>((r) => { gateTasks = r; });
          const et = makeWeakEtag('tasks', uid, etagViewerScope, revs['tasks']!, 0, taskTitle);
          return weakMatch(inm, et) ? notModifiedRes(et) : jsonRes({ tasks: [{ id: 'task-1', title: taskTitle }] }, et);
        }
        if (u.pathname === '/api/channels') {
          const et = makeWeakEtag('channels', uid, etagViewerScope, revs['channels']!, vrevs['channels']!, String(unread));
          return weakMatch(inm, et) ? notModifiedRes(et) : jsonRes({ channels: [{ id: 'main', unread }] }, et);
        }
        if (u.pathname === '/api/diff') {
          const et = makeWeakEtag('diff', uid, etagViewerScope, revs['diff']!, 0, `w${revs['waiting']}`);
          return weakMatch(inm, et) ? notModifiedRes(et) : jsonRes({ runs: [], w: revs['waiting'] }, et);
        }
        throw new Error(`unexpected ${method} ${url}`);
      },
    });

    const swTr = storeMod.createStoreTransport({
      baseUrl: 'http://imp.test',
      createSharedWorker: () => {
        const ch = makeChannel();
        hub.attachPort(ch.hubPort);
        return { port: ch.clientPort };
      },
      onDomainRev: (d) => { rc.applyDomainRevEvent(d); },
      onConnectionState: (s) => { rc.noteSseConnectionState(s); },
    });
    assert.equal(swTr.mode, 'shared-worker');
    const subAc = new AbortController();
    swTr.connect({ storeId: 'default', storeUid: uid, sinceSeq: 1, schemaVersion: 3 }, () => {}, subAc.signal);
    await waitUntil(() => activeEs !== null, 'SharedWorker EventSource');
    activeEs!.open();
    activeEs!.emit('hello', { store_id: 'default', store_uid: uid, schema_version: 3, head_seq: 10, events_floor_seq: 0 });
    await sleep(15);

    rc.applyBootPayload({
      as_of_seq: 10,
      store_uid: uid,
      schema_version: 3,
      domain_revs: { ...revs },
      viewer_revs: { ...vrevs },
      chrome_summary: null,
      active_seed: null,
    }, { etag: makeWeakEtag('boot', uid, etagViewerScope, 10, 1, 'b0') });
    rc.noteSseConnected();

    await rc.request('/api/tasks');
    await rc.request('/api/channels');
    await rc.request('/api/diff');
    calls.length = 0;

    // Emit tasks domain_rev bump over SharedWorker SSE: frame-0 read returns stale v2 immediately
    // and 8 concurrent requests coalesce into 1 conditional If-None-Match GET.
    const prevTasksEtag = rc.peek('/api/tasks')!.etag;
    revs['tasks'] = 3;
    taskTitle = 'v3';
    activeEs!.emit('domain_rev', { store_id: 'default', store_uid: uid, as_of_seq: 11, revs: { tasks: 3 } });
    await waitUntil(() => rc.domainRev('tasks') === 3, 'tasks domain_rev=3');
    assert.equal(rc.isUrlFresh('/api/tasks'), false);
    assert.equal(rc.isUrlFresh('/api/channels'), true, 'unrelated domain stays fresh');

    gateTasks = () => {};
    let updatedTitle = '';
    const swr = await rc.read<{ tasks: Array<{ title: string }> }>('/api/tasks', {
      onUpdate: (next) => { updatedTitle = next.data.tasks[0]?.title ?? ''; },
    });
    assert.equal(swr.fresh, false);
    assert.equal(swr.source, 'l1');
    assert.equal(swr.data.tasks[0]?.title, 'v2', 'frame-0 SWR must return held L1 projection synchronously');
    assert.ok(swr.revalidating);

    const fanout = Array.from({ length: 7 }, () => rc.request('/api/tasks'));
    await waitUntil(() => calls.length === 1, 'single coalesced conditional GET');
    assert.equal(calls[0]?.inm, prevTasksEtag, 'conditional GET must carry held weak ETag');
    const release = gateTasks as () => void;
    gateTasks = null;
    release();
    const [reval, ...fanoutRes] = await Promise.all([swr.revalidating, ...fanout]);
    assert.equal(calls.length, 1, '8 concurrent readers must coalesce into exactly 1 origin GET');
    assert.equal(updatedTitle, 'v3');
    assert.equal(reval?.data.tasks[0]?.title, 'v3');
    for (const r of fanoutRes) {
      assert.equal(((await r.json()) as { tasks: Array<{ title: string }> }).tasks[0]?.title, 'v3');
    }
    assert.equal(rc.stats().coalescedJoins, 7);

    // Subsequent revisits drop back to 0 HTTP; domain_rev bump with unchanged slice yields 304 (0 body).
    calls.length = 0;
    await rc.request('/api/tasks');
    await rc.request('/api/channels');
    assert.equal(calls.length, 0);

    // Viewer-scoped domain_rev (distinct viewer_principal_hash) invalidates channels only; foreign viewer rejected.
    vrevs['channels'] = 2;
    unread = 4;
    activeEs!.emit('domain_rev', {
      store_id: 'default',
      store_uid: uid,
      as_of_seq: 12,
      viewer: principalHash,
      viewer_revs: { channels: 2 },
    });
    await waitUntil(() => rc.viewerRev('channels') === 2, 'viewer_revs.channels=2');
    assert.equal(
      rc.applyDomainRevEvent({ store_id: 'default', store_uid: uid, viewer: 'deadbeefcafef00d', viewer_revs: { channels: 99 } }),
      null,
      'foreign viewer principal hash must be rejected',
    );
    assert.equal(rc.viewerRev('channels'), 2);

    calls.length = 0;
    await rc.request('/api/tasks'); // unaffected -> 0 HTTP
    const chUpdated = await (await rc.request('/api/channels')).json() as { channels: Array<{ unread: number }> };
    assert.equal(calls.length, 1);
    assert.equal(calls[0]?.path, '/api/channels');
    assert.ok(calls[0]?.inm?.startsWith('W/"channels:'));
    assert.equal(chUpdated.channels[0]?.unread, 4);

    // Direct EventSource fallback (useSharedWorker: false) relays domain_rev (waiting -> invalidates /api/diff).
    subAc.abort();
    swTr.close();
    let directEs: FakeEs | null = null;
    const directTr = storeMod.createStoreTransport({
      baseUrl: 'http://imp.test',
      useSharedWorker: false,
      createEventSource: () => (directEs = new FakeEs()),
      probeAuth: async () => false,
      onDomainRev: (d) => { rc.applyDomainRevEvent(d); },
      onConnectionState: (s) => { rc.noteSseConnectionState(s); },
    });
    assert.equal(directTr.mode, 'direct');
    const directAc = new AbortController();
    directTr.connect({ storeId: 'default', storeUid: uid, sinceSeq: 12, schemaVersion: 3 }, () => {}, directAc.signal);
    await waitUntil(() => directEs !== null, 'direct EventSource');
    directEs!.open();
    revs['waiting'] = 2;
    directEs!.emit('domain_rev', { store_id: 'default', store_uid: uid, as_of_seq: 13, revs: { waiting: 2 } });
    await waitUntil(() => rc.domainRev('waiting') === 2, 'direct waiting rev=2');
    assert.equal(rc.isUrlFresh('/api/diff'), false, 'waiting bump must revalidate /api/diff');
    calls.length = 0;
    const diffRes = await (await rc.request('/api/diff')).json() as { w: number };
    assert.equal(diffRes.w, 2);
    assert.equal(calls.length, 1);

    // POST mutation marks domain dirty so next GET revalidates instead of serving pre-POST state.
    const wrapped = oc.wrapImpClientWithReadCache(createImpClient({ fetch: rc.request }), rc);
    calls.length = 0;
    await wrapped.fetch('/api/tasks', { method: 'POST', body: JSON.stringify({ title: 'new' }) });
    const postTasks = await (await wrapped.fetch('/api/tasks')).json() as { tasks: Array<{ title: string }> };
    assert.equal(postTasks.tasks[0]?.title, 'post-4');
    assert.equal(calls.length, 2);

    directAc.abort();
    directTr.close();
    hub.dispose();
    rc.dispose();
  });

  it('4. blocks 0-HTTP hits on SSE disconnect/resync/server-restart and restores coherence via 1 single-flight /api/boot catch-up', async () => {
    const uid = '01945f2c-8a1b-7000-8000-555566667777';
    const vs = 'abcd1234ef567890';
    let online = true;
    let revs: Record<string, number> = { tasks: 10, channels: 4, plugins: 1, settings: 1 };
    let tasksBody = 'before-drop';
    const calls: string[] = [];

    const rc = oc.createReadCache({
      baseOrigin: 'http://imp.test',
      isOnline: () => online,
      transport: async (url, init) => {
        const u = new URL(url, 'http://imp.test');
        const inm = new Headers(init?.headers).get('if-none-match');
        calls.push(`${u.pathname}${inm ? ':inm' : ''}`);
        if (!online) throw new TypeError('Failed to fetch');
        if (u.pathname === '/api/boot') {
          const et = makeWeakEtag('boot', uid, vs, revs['tasks']! + revs['channels']!, 0, JSON.stringify(revs));
          return weakMatch(inm, et) ? notModifiedRes(et) : jsonRes({
            as_of_seq: 50,
            store_uid: uid,
            schema_version: 2,
            domain_revs: { ...revs },
            viewer_revs: { channels: 0 },
            chrome_summary: null,
            active_seed: null,
          }, et);
        }
        if (u.pathname === '/api/tasks') {
          const et = makeWeakEtag('tasks', uid, vs, revs['tasks']!, 0, tasksBody);
          return weakMatch(inm, et) ? notModifiedRes(et) : jsonRes({ value: tasksBody }, et);
        }
        if (u.pathname === '/api/channels') {
          const et = makeWeakEtag('channels', uid, vs, revs['channels']!, 0, 'ch');
          return weakMatch(inm, et) ? notModifiedRes(et) : jsonRes({ channels: ['main'] }, et);
        }
        throw new Error(`unexpected ${url}`);
      },
    });

    await rc.fetchBoot({ view: 'none', channel: 'main' });
    rc.noteSseConnected();
    await rc.request('/api/tasks');
    await rc.request('/api/channels');
    calls.length = 0;

    // Disconnect immediately disables 0-HTTP local hits (never serves stale data silently).
    rc.noteSseDisconnect();
    assert.equal(rc.stats().sseConnected, false);
    assert.equal(rc.stats().revConfirmed, false);
    assert.equal(rc.isUrlFresh('/api/tasks'), false);
    await rc.request('/api/tasks');
    assert.deepEqual(calls, ['/api/tasks:inm']);

    // While disconnected, tasks advances to 11 on server; channels stays at 4.
    revs = { tasks: 11, channels: 4, plugins: 1, settings: 1 };
    tasksBody = 'after-drop';
    calls.length = 0;
    // 5 concurrent handleSseReconnect calls coalesce into 1 single-flight GET /api/boot.
    const catchups = await Promise.all(Array.from({ length: 5 }, () => rc.handleSseReconnect({ view: 'none', channel: 'main' })));
    assert.ok(catchups.every((c) => c.ok));
    assert.deepEqual(calls, ['/api/boot:inm']);
    assert.equal(rc.stats().sseConnected, true);
    assert.equal(rc.stats().revConfirmed, true);

    // Unchanged channels is immediately 0-HTTP; bumped tasks revalidates once with If-None-Match.
    calls.length = 0;
    await rc.request('/api/channels');
    assert.equal(calls.length, 0);
    const refreshed = await (await rc.request('/api/tasks')).json() as { value: string };
    assert.equal(refreshed.value, 'after-drop');
    assert.deepEqual(calls, ['/api/tasks:inm']);

    // Server restart resets in-memory domain_revs downward (11 -> 1): held rev=11 MUST revalidate (not 11 >= 1 stale hit!).
    revs = { tasks: 1, channels: 1, plugins: 1, settings: 1 };
    tasksBody = 'post-restart';
    rc.noteSseDisconnect();
    await rc.handleSseReconnect({ view: 'none', channel: 'main' });
    calls.length = 0;
    const postRestart = await (await rc.request('/api/tasks')).json() as { value: string };
    assert.equal(postRestart.value, 'post-restart');
    assert.deepEqual(calls, ['/api/tasks'], 'post-restart fetch must omit stale pre-restart If-None-Match');

    // SSE resync frame also fences 0-HTTP hits until revalidated.
    rc.applyDomainRevEvent({ store_id: 'default', store_uid: uid, as_of_seq: 55, revs: {}, resync: true });
    assert.equal(rc.isUrlFresh('/api/tasks'), false);
    calls.length = 0;
    await rc.request('/api/tasks');
    assert.deepEqual(calls, ['/api/tasks:inm']);

    // Offline fallback returns cached entry cleanly when network is down.
    online = false;
    rc.noteSseDisconnect();
    const offRes = await rc.request('/api/tasks');
    assert.equal(offRes.headers.get('x-imp-read-cache'), 'offline');
    assert.equal(((await offRes.json()) as { value: string }).value, 'post-restart');
    rc.dispose();
  });

  it('5. enforces L2 imp-ui-v2 <= 24 MiB data + <= 32 MiB thumb-only blobs, <= 8 ms P2 idle slices with P0 deferral, and store/schema/viewer/401 isolation', async () => {
    const memIdb = createMemIdb();
    // (a) Bounded <= 8 ms P2 idle slices & P0 deferral on both ReadCache and IdbStorage.saveCheckpoint.
    let clock = 0;
    let inputPending = false;
    const idleQueue: Array<() => void> = [];
    const storage = idbMod.createIdbStorage({
      instanceId: 'inst-a',
      principalHash: 'ph-alice',
      storeId: 'default',
      indexedDB: memIdb.factory,
      scheduleIdle: (fn) => { idleQueue.push(fn); },
      sliceBudgetMs: 8,
      now: () => { clock += 3; return clock; },
      isInputPending: () => inputPending,
    });
    assert.ok(storage.dbName.startsWith('imp-ui-v2:inst-a:ph-alice:default'));
    const l2 = oc.createOfflineCache({ idb: storage, maxBlobsBytes: oc.MAX_THUMB_BLOBS_BYTES });

    // Checkpoint 200 nodes with simulated 3 ms steps -> yields across multiple <= 8 ms idle slices.
    const cpPromise = storage.saveCheckpoint({
      meta: { storeId: 'default', storeUid: 'uid-alice-1', schemaVersion: 4, lastSeq: 20, lastTxSeq: 0, updatedAt: 1 },
      nodes: Array.from({ length: 200 }, (_, i) => ({
        id: `n-${i}`,
        parent_id: null,
        body: `node-${i}`,
        body_mime: 'text/plain',
        metadata: {},
        created_at: i + 1,
        updated_at: i + 1,
        tags: ['msg'],
      })),
      rows: [],
      edges: [],
    });
    await sleep(5);
    let cpSlices = 0;
    while (idleQueue.length > 0) {
      cpSlices += 1;
      idleQueue.shift()!();
      await sleep(5);
    }
    await cpPromise;
    assert.ok(cpSlices >= 2, `expected multi-slice <= 8 ms idle checkpoint, got ${cpSlices}`);

    // ReadCache P2 idle writer defers while P0 fetch is in flight and yields when slice >= 8 ms.
    let p0Release: (() => void) | null = null;
    const p2Queue: Array<() => void> = [];
    let rcClock = 0;
    const rc = oc.createReadCache({
      baseOrigin: 'http://imp.test',
      l2,
      now: () => rcClock,
      isInputPending: () => inputPending,
      scheduleIdle: (cb) => {
        let live = true;
        p2Queue.push(() => { if (live) cb(); });
        return () => { live = false; };
      },
      transport: async (url) => {
        const u = new URL(url, 'http://imp.test');
        if (u.pathname === '/api/inbox' && p0Release) {
          await new Promise<void>((r) => { p0Release = r; });
        }
        if (u.pathname === '/api/agents') {
          return jsonRes({ who: 'secret-alice' }, makeWeakEtag('agents', 'uid-alice-1', 'vs-alice', 1, 0, 'a'));
        }
        const sid = u.searchParams.get('store_id') ?? 'default';
        const uid = sid === 'beta' ? 'uid-beta-1' : 'uid-alice-1';
        return jsonRes({ store: sid, path: u.pathname }, makeWeakEtag(u.pathname.slice(5), uid, 'vs-alice', 1, 0, sid));
      },
    });
    // Enqueue 4 idle writes where each takes 5 ms -> must yield after 2 items (10 ms >= 8 ms budget).
    let ranWrites = 0;
    for (let i = 0; i < 4; i += 1) {
      rc.scheduleIdleWrite(() => { ranWrites += 1; rcClock += 5; }, `w:${i}`);
    }
    // Start a P0 request -> cancels queued P2 callback and increments p2DeferredForP0.
    p0Release = () => {};
    const p0Req = rc.request('/api/inbox');
    await sleep(2);
    assert.ok(rc.stats().p2DeferredForP0 >= 1, 'P2 idle work must defer while P0 fetch is active');
    const rel = p0Release as () => void;
    p0Release = null;
    rel();
    await p0Req;
    while (p2Queue.length > 0) {
      p2Queue.shift()!();
      await sleep(2);
    }
    assert.equal(ranWrites, 4);
    assert.ok(rc.stats().p2Yields >= 1, 'P2 idle queue must yield at 8 ms slice boundary');

    // (b) Multi-store isolation (default vs beta), viewer rotation (vs-alice -> vs-bob), schema bump, store_uid rotation & 401 purge.
    await rc.request('/api/agents');
    await rc.request('/api/tasks?store_id=default');
    await rc.request('/api/tasks?store_id=beta');
    rc.syncFence({ storeId: 'default', storeUid: 'uid-alice-1', schemaVersion: 4 });
    rc.syncFence({ storeId: 'beta', storeUid: 'uid-beta-1', schemaVersion: 4 });
    assert.equal((rc.peek<{ store: string }>('/api/tasks')?.data.store), 'default');
    assert.equal((rc.peek<{ store: string }>('/api/tasks?store_id=beta')?.data.store), 'beta');
    while (p2Queue.length > 0) { p2Queue.shift()!(); await sleep(2); }

    // Viewer rotation wipes default store L1 + remote L2 pages without leaking vs-alice data or touching store beta.
    rc.setViewerScope('vs-bob', 'default');
    assert.equal(rc.peek('/api/agents'), null, 'viewer rotation must wipe alice L1 entries');
    assert.equal(rc.peek('/api/tasks'), null);
    assert.equal(rc.peek<{ store: string }>('/api/tasks?store_id=beta')?.data.store, 'beta', 'store beta remains isolated');
    await sleep(10);
    assert.equal(await l2.getPage('rc:v1:/api/agents'), null, 'viewer rotation must wipe alice L2 pages');

    // Schema bump & store_uid rotation each increment fenceResets and wipe cached entries.
    await rc.request('/api/tasks');
    assert.equal(rc.syncFence({ storeId: 'default', storeUid: 'uid-alice-1', schemaVersion: 5 }), true);
    assert.equal(rc.peek('/api/tasks'), null, 'schema_version bump must wipe stale L1');
    await rc.request('/api/tasks');
    assert.equal(rc.syncFence({ storeId: 'default', storeUid: 'uid-alice-2', schemaVersion: 5 }), true);
    assert.equal(rc.peek('/api/tasks'), null, 'store_uid rotation must wipe stale L1');

    // (c) L2 <= 24 MiB combined data cap & <= 32 MiB thumb-only blob cap.
    const capIdb = idbMod.createIdbStorage({
      instanceId: 'inst-cap',
      principalHash: 'ph-cap',
      storeId: 'default',
      maxBytes: 16_384,
      indexedDB: memIdb.factory,
    });
    const capL2 = oc.createOfflineCache({
      idb: capIdb,
      maxPagesBytes: 16_384,
      maxBlobsBytes: 8_192,
    });
    for (let i = 0; i < 6; i += 1) {
      await capL2.putPage({
        key: `rc:/api/feed?thread_root_id=c${i}`,
        scopeKey: 'rc:thread',
        kind: 'read_cache',
        storeUid: 'uid-cap',
        schemaVersion: 1,
        asOfSeq: i + 1,
        payload: { pad: 'x'.repeat(4_500) },
      });
    }
    const capStats = await capIdb.stats();
    const totalData = capStats.records.bytes + capStats.bootSnapshots.bytes + capStats.pages.bytes;
    assert.ok(totalData <= 16_384, `L2 data bytes ${totalData} exceeded budget`);
    for (let i = 0; i < 4; i += 1) {
      const id = `${String(i).repeat(64)}:w320`;
      await capL2.putBlob(new Blob([new Uint8Array(3_000)]), { id, mime: 'image/webp', filename: `t${i}.webp`, state: 'cached' });
    }
    assert.ok((await capIdb.stats()).cachedBlobs.bytes <= 8_192, 'L2 thumb blob bytes exceeded cap');

    // (d) 401 response triggers purgeAuth and wipes L1 + L2 across all stores.
    let authPurges = 0;
    const rc401 = oc.createReadCache({
      baseOrigin: 'http://imp.test',
      l2: capL2,
      onAuthPurged: () => { authPurges += 1; },
      transport: async (url) => url.includes('/api/inbox')
        ? new Response('{"error":"unauthorized"}', { status: 401, headers: { 'content-type': 'application/json' } })
        : jsonRes({ secret: 1 }, makeWeakEtag('tasks', 'uid-cap', 'vs-1', 1, 0, 's')),
    });
    await rc401.request('/api/tasks');
    assert.ok(rc401.peek('/api/tasks'));
    const r401 = await rc401.request('/api/inbox');
    assert.equal(r401.status, 401);
    assert.equal(authPurges, 1);
    assert.equal(rc401.peek('/api/tasks'), null);
    assert.equal(rc401.l1Bytes, 0);
    assert.equal((await capIdb.stats()).pages.count, 0, '401 must wipe L2 cached pages');

    rc401.dispose();
    rc.dispose();
    capL2.dispose();
    l2.dispose();
    await capIdb.purge();
    await storage.purge();
  });

  it('6. degrades gracefully to L1-only on unavailable IndexedDB, SecurityError & QuotaExceededError with 0 unhandled rejections', async () => {
    const unhandled: unknown[] = [];
    const onRej = (reason: unknown): void => { unhandled.push(reason); };
    process.on('unhandledRejection', onRej);
    try {
      const modes = [
        { name: 'null-idb', factory: null },
        { name: 'security-error', factory: createMemIdb({ openError: new DOMException('Private mode', 'SecurityError') }).factory },
        {
          name: 'quota-exceeded',
          factory: createMemIdb({
            failPut: (store) => (store === 'pages' ? new DOMException('Quota exceeded', 'QuotaExceededError') : null),
          }).factory,
        },
      ] as const;

      for (const mode of modes) {
        const uid = `uid-${mode.name}-000000000000`;
        const vs = 'f0e1d2c3b4a59687';
        let hits = 0;
        const st = idbMod.createIdbStorage({
          instanceId: 'priv',
          principalHash: 'ph',
          storeId: 'default',
          indexedDB: mode.factory,
        });
        const l2 = oc.createOfflineCache({ idb: st });
        const rc = oc.createReadCache({
          baseOrigin: 'http://imp.test',
          l2,
          scheduleIdle: (cb) => { const id = setTimeout(cb, 0); return () => clearTimeout(id); },
          transport: async (url) => {
            hits += 1;
            if (url.includes('/api/boot')) {
              return jsonRes({
                as_of_seq: 5,
                store_uid: uid,
                schema_version: 1,
                domain_revs: { tasks: 2, plugins: 1, settings: 1 },
                viewer_revs: {},
                chrome_summary: null,
                active_seed: null,
              }, makeWeakEtag('boot', uid, vs, 2, 0, mode.name));
            }
            return jsonRes({ ok: true, mode: mode.name }, makeWeakEtag('tasks', uid, vs, 2, 0, mode.name));
          },
        });
        const b = await rc.fetchBoot({ view: 'tasks', channel: 'main' });
        assert.equal(b.ok, true, `${mode.name}: boot succeeded`);
        rc.noteSseConnected();
        await rc.request('/api/tasks');
        await rc.flushIdle();
        await sleep(10);
        assert.equal(rc.degraded, true, `${mode.name}: degraded flag must be true`);
        hits = 0;
        const cached = await (await rc.request('/api/tasks')).json() as { mode: string };
        assert.equal(cached.mode, mode.name);
        assert.equal(hits, 0, `${mode.name}: L1-only 0-HTTP hit must still work`);
        rc.dispose();
        l2.dispose();
      }
      assert.deepEqual(unhandled, [], 'zero unhandled rejections across all IDB failure modes');
    } finally {
      process.off('unhandledRejection', onRej);
    }
  });

  it('7. enforces L3 SW <= 12 MiB cap + superseded-hash eviction, 401/logout/authScope fencing, hot_reload_watching refusal & dev-safe immutableOnly caching', async () => {
    const origin = 'https://imp.example';
    const H1 = '0123456789abcdef';
    const H2 = 'fedcba9876543210';
    const events: unknown[] = [];
    let netHits: string[] = [];
    let authFail = false;
    let shellVer = H1;
    let shellBody = '<!doctype html><title>shell-v1</title>';

    // (a) Production mode: caches hashed assets + auth-fenced shell HTML, purges on 401 preload, authScope rotation & /api/auth/logout.
    const cs1 = createMemCacheStorage();
    const sw1 = swMod.createSwController({
      origin,
      instanceId: 'local',
      caches: cs1.caches,
      authScope: 'alice-hash',
      broadcast: (m) => events.push(m),
      fetch: async (input) => {
        const u = new URL(typeof input === 'string' ? input : input instanceof URL ? input.href : input.url, origin);
        netHits.push(u.pathname);
        if (u.pathname === '/api/auth/logout') return new Response('{"ok":true}', { status: 200 });
        if (u.pathname.startsWith('/api/')) return new Response('{"live":true}', { status: 200 });
        if (authFail) return new Response('unauthorized', { status: 401, headers: { 'x-imp-auth-required': '1' } });
        if (u.pathname === '/shell.html' || u.pathname === '/') {
          return new Response(shellBody, { status: 200, headers: { 'content-type': 'text/html', 'x-imp-ui-build-id': shellVer } });
        }
        return new Response(`/* ${u.pathname} */`, {
          status: 200,
          headers: { 'content-type': 'text/javascript', 'cache-control': 'public, max-age=31536000, immutable' },
        });
      },
    });
    const hasCachedShell = async (cs: CacheStorage, ver: string, inst: string): Promise<boolean> =>
      Boolean(await (await cs.open(swMod.versionCacheName(ver, inst))).match(`${origin}/shell.html`));
    const ack1 = await sw1.precache(H1, [`/assets/${H1}/boot.js`], '/shell.html');
    assert.equal(ack1.ok, true);
    assert.equal(await hasCachedShell(cs1.caches, H1, 'local'), true);
    netHits = [];

    // Warm navigation + hashed asset hit cache; /api/* strictly bypasses SW cache.
    const navHit = await sw1.handleFetch(Object.defineProperty(new Request(`${origin}/`), 'mode', { value: 'navigate' }))!;
    assert.equal(await navHit.text(), '<!doctype html><title>shell-v1</title>');
    const jsHit = await sw1.handleFetch(new Request(`${origin}/assets/${H1}/boot.js`))!;
    assert.match(await jsHit.text(), /boot\.js/);
    assert.equal(sw1.handleFetch(new Request(`${origin}/api/tasks`)), null, '/api/* must never touch SW');
    assert.equal(sw1.handleFetch(new Request(`${origin}/api/frame/cap-1`)), null, '/api/frame/* must never touch SW');
    assert.equal(sw1.handleFetch(new Request(`${origin}/auth/callback`)), null, '/auth/* must never touch SW');
    assert.deepEqual(netHits, []);

    // Navigation preload returning 401 evicts cached shell immediately and returns the 401 (never stale HTML).
    const preload401 = Promise.resolve(new Response('expired', { status: 401 }));
    const nav401 = await sw1.handleFetch(Object.defineProperty(new Request(`${origin}/`), 'mode', { value: 'navigate' }), '', 'tab-1', preload401)!;
    assert.equal(nav401.status, 401);
    assert.equal((await cs1.caches.keys()).length, 0, '401 navigation preload must purge all SW caches');
    assert.ok(events.some((e) => (e as { type?: string }).type === 'AUTH_PURGED'));

    // Re-precache -> logout POST purges synchronously before forwarding.
    await sw1.precache(H1, [`/assets/${H1}/boot.js`], '/shell.html');
    assert.equal((await cs1.caches.keys()).length, 1);
    const logoutRes = await sw1.handleFetch(new Request(`${origin}/api/auth/logout`, { method: 'POST' }))!;
    assert.equal(logoutRes.status, 200);
    assert.equal((await cs1.caches.keys()).length, 0, 'logout must synchronously wipe SW caches');

    // Re-precache -> authScope rotation (alice -> bob) wipes prior user's cached shell.
    await sw1.precache(H1, [`/assets/${H1}/boot.js`], '/shell.html');
    await sw1.setMode({ authScope: 'bob-hash' });
    assert.equal((await cs1.caches.keys()).length, 0, 'authScope rotation must wipe prior viewer cache');

    // Re-precache -> enabling hot_reload_watching keeps cached shell (SWR), revalidates in background,
    // still bypasses unhashed assets, and evicts the stale shell before UPDATE_READY when ui_version advances.
    await sw1.precache(H1, [`/assets/${H1}/boot.js`, '/theme.css'], '/shell.html');
    assert.equal(await hasCachedShell(cs1.caches, H1, 'local'), true);
    await sw1.setMode({ hotReload: true });
    assert.equal(await hasCachedShell(cs1.caches, H1, 'local'), true, 'hot_reload_watching retains cached shell for SWR');
    netHits = [];
    const hrNav1 = await sw1.handleFetch(Object.defineProperty(new Request(`${origin}/`), 'mode', { value: 'navigate' }))!;
    assert.equal(await hrNav1.text(), '<!doctype html><title>shell-v1</title>', 'SWR serves cached shell immediately');
    await sw1.handleFetch(new Request(`${origin}/theme.css`))!;
    await sleep(25);
    assert.deepEqual(netHits, ['/shell.html', '/theme.css'], 'hot_reload_watching revalidates shell in background and bypasses unhashed assets');
    assert.equal(await hasCachedShell(cs1.caches, H1, 'local'), true, 'same ui_version keeps cached shell');

    // Promote H1 -> H2: SWR returns cached H1 once, background reval sees x-imp-ui-build-id=H2,
    // evicts stale H1 shell (preserving H1 immutable asset), emits UPDATE_READY, and next refresh gets H2.
    shellVer = H2;
    shellBody = '<!doctype html><title>shell-v2</title>';
    events.length = 0;
    netHits = [];
    const hrNavStale = await sw1.handleFetch(Object.defineProperty(new Request(`${origin}/`), 'mode', { value: 'navigate' }))!;
    assert.equal(await hrNavStale.text(), '<!doctype html><title>shell-v1</title>');
    await sleep(30);
    assert.equal(await hasCachedShell(cs1.caches, H1, 'local'), false, 'ui_version advance must evict stale cached shell');
    assert.ok(events.some((e) => (e as { type?: string; uiVersion?: string }).type === 'UPDATE_READY' && (e as { uiVersion?: string }).uiVersion === H2));
    const pinnedJs = await (await cs1.caches.open(swMod.versionCacheName(H1, 'local'))).match(`${origin}/assets/${H1}/boot.js`);
    assert.ok(pinnedJs, 'evicting stale shell must keep H1 immutable assets for the active tab');
    const hrNavFresh = await sw1.handleFetch(Object.defineProperty(new Request(`${origin}/`), 'mode', { value: 'navigate' }))!;
    assert.equal(await hrNavFresh.text(), '<!doctype html><title>shell-v2</title>', 'refresh after promote must serve new H2 shell');

    // Explicit immutableOnly: true still strips cached shell immediately.
    await sw1.precache(H2, [`/assets/${H2}/boot.js`], '/shell.html');
    assert.equal(await hasCachedShell(cs1.caches, H2, 'local'), true);
    await sw1.setMode({ immutableOnly: true });
    assert.equal(await hasCachedShell(cs1.caches, H2, 'local'), false, 'explicit immutableOnly must strip cached shell HTML');
    assert.equal(authFail, false);

    // (b) Dev-safe immutableOnly path (hot_reload_watching off): caches hashed immutable JS/CSS/fonts/icons only, never HTML.
    const csDev = createMemCacheStorage();
    netHits = [];
    const swDev = swMod.createSwController({
      origin,
      instanceId: 'dev',
      caches: csDev.caches,
      immutableOnly: true,
      hotReload: false,
      fetch: async (input) => {
        const u = new URL(typeof input === 'string' ? input : input instanceof URL ? input.href : input.url, origin);
        netHits.push(u.pathname);
        if (u.pathname === '/' || u.pathname === '/shell.html') {
          return new Response(`<html>dev-${netHits.length}</html>`, { status: 200, headers: { 'content-type': 'text/html' } });
        }
        const immutable = /^\/(assets|plugin-assets)\//.test(u.pathname);
        return new Response(`asset:${u.pathname}`, {
          status: 200,
          headers: {
            'content-type': u.pathname.endsWith('.woff2') ? 'font/woff2' : 'text/javascript',
            'cache-control': immutable ? 'public, max-age=31536000, immutable' : 'public, max-age=60',
          },
        });
      },
    });
    // Runtime cache on immutable hashed asset + font; navigation HTML & unhashed JS always hit network.
    await swDev.handleFetch(Object.defineProperty(new Request(`${origin}/`), 'mode', { value: 'navigate' }))!;
    await swDev.handleFetch(new Request(`${origin}/assets/${H1}/core.js`))!;
    await swDev.handleFetch(new Request(`${origin}/plugin-assets/workbench/${H1}/ui/dist/font.woff2`))!;
    await swDev.handleFetch(new Request(`${origin}/unhashed.js`))!;
    await sleep(20);
    netHits = [];
    await swDev.handleFetch(new Request(`${origin}/assets/${H1}/core.js`))!;
    await swDev.handleFetch(new Request(`${origin}/plugin-assets/workbench/${H1}/ui/dist/font.woff2`))!;
    assert.deepEqual(netHits, [], 'immutableOnly dev SW must serve hashed immutable JS/fonts with 0 network hits');
    const devNav = await swDev.handleFetch(Object.defineProperty(new Request(`${origin}/`), 'mode', { value: 'navigate' }))!;
    assert.equal(await devNav.text(), '<html>dev-1</html>');
    await swDev.handleFetch(new Request(`${origin}/unhashed.js`))!;
    assert.deepEqual(netHits, ['/', '/unhashed.js'], 'immutableOnly dev SW must never cache HTML or unhashed assets');

    // Precaching H2 ignores shellUrl in immutableOnly mode and evicts superseded H1 cache.
    const devAck = await swDev.precache(H2, [`/assets/${H2}/core.js`], '/shell.html');
    assert.equal(devAck.ok, true);
    assert.equal(await hasCachedShell(csDev.caches, H2, 'dev'), false);
    assert.deepEqual(await csDev.caches.keys(), [swMod.versionCacheName(H2, 'dev')]);

    // (c) Hard 12 MiB cap + superseded version eviction (and rejects single precache > 12 MiB).
    const csCap = createMemCacheStorage();
    const swCap = swMod.createSwController({
      origin,
      instanceId: 'cap',
      caches: csCap.caches,
      maxCacheBytes: 99 * 1024 * 1024, // clamped to SW_MAX_CACHE_BYTES (12 MiB)
      fetch: async (input) => {
        const u = new URL(typeof input === 'string' ? input : input instanceof URL ? input.href : input.url, origin);
        const bytes = u.pathname.includes('huge') ? 13 * 1024 * 1024 : 7 * 1024 * 1024;
        return new Response(new Uint8Array(bytes), {
          status: 200,
          headers: { 'content-type': 'text/javascript', 'cache-control': 'public, max-age=31536000, immutable' },
        });
      },
    });
    assert.equal(swCap.maxCacheBytes, swMod.SW_MAX_CACHE_BYTES, 'maxCacheBytes clamped to 12 MiB');
    const over = await swCap.precache('v0', [`/assets/${H1}/huge.js`], null);
    assert.equal(over.ok, false, 'precache > 12 MiB must be rejected');
    assert.equal((await swCap.precache(H1, [`/assets/${H1}/a.js`], null)).ok, true);
    assert.ok(swCap.cachedBytes <= swMod.SW_MAX_CACHE_BYTES);
    assert.equal((await swCap.precache(H2, [`/assets/${H2}/b.js`], null)).ok, true);
    assert.ok(swCap.cachedBytes <= swMod.SW_MAX_CACHE_BYTES, `SW bytes ${swCap.cachedBytes} exceeded 12 MiB`);
    assert.deepEqual(await csCap.caches.keys(), [swMod.versionCacheName(H2, 'cap')], 'superseded version evicted under 12 MiB cap');
  });

  it('8. live Chromium CDP: mountWorkbench /api/boot + real SharedWorker domain_rev + imp-ui-v2 L2 warm reload + real L3 Service Worker', { skip: !CHROME_BIN }, async () => {
    const uid = '01945f2c-8a1b-7000-8000-c0ffee001234';
    const vs = '1234abcd5678ef90';
    const vh = 'fedc9876ba543210';
    const H1 = 'abcdef0123456789';
    const revs: Record<string, number> = {
      channels: 1,
      'feed:main': 2,
      tasks: 1,
      inbox: 1,
      waiting: 1,
      flywheel: 1,
      plugins: 1,
      settings: 1,
      'settings:schema': 1,
      models: 1,
      agents: 1,
      quota: 1,
      views: 1,
      shell: 1,
      diff: 1,
    };
    const vrevs: Record<string, number> = { channels: 1, 'feed:main': 0, tasks: 0 };
    let taskTitle = 'initial-task';
    let channelUnread = 0;
    let waitingCount = 2;
    let bootSeq = 20;
    let bootEtagSalt = '';
    let bootChromeOverride: Record<string, unknown> | null = null;
    let authStatus = 200;
    const apiHits: string[] = [];
    const assetHits: string[] = [];
    const sseClients = new Set<ServerResponse>();
    const MIME: Record<string, string> = {
      '.html': 'text/html; charset=utf-8',
      '.js': 'text/javascript; charset=utf-8',
      '.css': 'text/css; charset=utf-8',
      '.json': 'application/json; charset=utf-8',
      '.svg': 'image/svg+xml',
    };
    const swJs = readFileSync(resolve(REPO_ROOT, 'ui/core/host/dist/sw.js'));
    const swCoreJs = readFileSync(resolve(REPO_ROOT, 'ui/core/dist/sw.js'));
    const sseWorkerJs = readFileSync(resolve(REPO_ROOT, 'ui/core/host/dist/sse_worker.js'));
    const compCss = readdirSync(resolve(REPO_ROOT, 'ui/components'))
      .filter((f) => f.endsWith('.css') && f !== 'canvas_annotator.css')
      .sort()
      .map((f) => `<link rel="stylesheet" href="/repo/ui/components/${f}">`)
      .join('');
    const wbCss = readdirSync(resolve(REPO_ROOT, 'plugins/workbench/ui'))
      .filter((f) => f.endsWith('.css'))
      .sort()
      .map((f) => `<link rel="stylesheet" href="/repo/plugins/workbench/ui/${f}">`)
      .join('');
    const pageHtml = (extraMeta = ''): string => `<!doctype html>
<html lang="en" data-theme="default" data-scheme="dark" data-motion="reduce">
<head>
<meta charset="utf-8">
<meta name="imp-instance-id" content="m12">
<meta name="imp-schema-version" content="9">
${extraMeta}
<link rel="stylesheet" href="/repo/ui/dist/theme.css">
<link rel="stylesheet" href="/repo/ui/dist/boot.css">${compCss}${wbCss}
<script type="importmap">{"imports":{"@imp/theme":"/assets/ui/theme/index.js","@imp/theme/":"/assets/ui/theme/","@imp/core/":"/assets/ui/core/","@imp/components/":"/assets/ui/components/"}}</script>
</head>
<body><div id="imp-root"></div>
<script type="module">
window.__errs = [];
window.addEventListener('error', (e) => window.__errs.push(String(e.message || e)));
window.addEventListener('unhandledrejection', (e) => window.__errs.push(String(e.reason || e)));
import * as wb from '/repo/plugins/workbench/ui/dist/index.js';
import * as sw from '/assets/ui/core/sw.js';
window.__wb = wb;
window.__sw = sw;
window.__h = wb.mountWorkbench(document.getElementById('imp-root'), {
  connectEvents: true,
  loadPlugins: false,
  initialPages: [
    { id: 'chat', plugin: 'swarm', title: 'Chat', icon: 'message-circle', nav: 'primary', layout: 'pane', widget: 'swarm.chat', defaultPriority: 10, navOrder: 10 },
    { id: 'tasks', plugin: 'tasks', title: 'Tasks', icon: 'check-square', nav: 'primary', layout: 'pane', widget: 'tasks.board', navOrder: 20 },
    { id: 'flywheel', plugin: 'flywheel', title: 'Flywheel', icon: 'pinwheel', nav: 'primary', layout: 'pane', widget: 'flywheel.dashboard', navOrder: 30 },
    { id: 'quota', plugin: 'models', title: 'Quota', icon: 'gauge', nav: 'primary', layout: 'pane', widget: 'models.quota', navOrder: 40 },
  ],
});
window.__h.registerWidget('swarm.chat', (host) => { const d = document.createElement('div'); d.textContent = 'chat-ready'; host.append(d); });
window.__ready = true;
</script></body></html>`;

    const sendEtagJson = (req: { headers: Record<string, string | string[] | undefined> }, res: ServerResponse, etag: string, body: unknown): void => {
      const inm = typeof req.headers['if-none-match'] === 'string' ? req.headers['if-none-match'] : null;
      if (weakMatch(inm, etag)) {
        res.writeHead(304, { etag, 'cache-control': 'private, no-cache', vary: 'Authorization, Cookie, X-Impromptu-Principal' });
        res.end();
        return;
      }
      const buf = Buffer.from(JSON.stringify(body));
      res.writeHead(200, {
        etag,
        'content-type': 'application/json; charset=utf-8',
        'content-length': String(buf.length),
        'cache-control': 'private, no-cache',
        vary: 'Authorization, Cookie, X-Impromptu-Principal',
      });
      res.end(buf);
    };

    const server: Server = createServer((req, res) => {
      const u = new URL(req.url ?? '/', 'http://127.0.0.1');
      const p = u.pathname;
      if (p === '/' || p === '/shell.html') {
        if (authStatus !== 200) {
          res.writeHead(authStatus, { 'content-type': 'text/plain', 'x-imp-auth-required': '1' });
          res.end('unauthorized');
          return;
        }
        const buf = Buffer.from(pageHtml(u.searchParams.get('imm') === '1' ? '<meta name="imp-sw-immutable-only" content="1">' : ''));
        res.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'content-length': String(buf.length) });
        res.end(buf);
        return;
      }
      if (p === '/sw.js' || p === '/core/host/sw.js') {
        res.writeHead(200, { 'content-type': 'text/javascript; charset=utf-8', 'cache-control': 'no-cache', 'service-worker-allowed': '/' });
        res.end(swJs);
        return;
      }
      if (p === '/core/sw.js') {
        res.writeHead(200, { 'content-type': 'text/javascript; charset=utf-8', 'cache-control': 'no-cache' });
        res.end(swCoreJs);
        return;
      }
      if (p === '/sse_worker.js' || p === '/core/host/sse_worker.js') {
        res.writeHead(200, { 'content-type': 'text/javascript; charset=utf-8', 'cache-control': 'no-cache' });
        res.end(sseWorkerJs);
        return;
      }
      if (p === `/assets/${H1}/probe.js`) {
        assetHits.push(p);
        res.writeHead(200, { 'content-type': 'text/javascript; charset=utf-8', 'cache-control': 'public, max-age=31536000, immutable' });
        res.end('export const PROBE = 1;');
        return;
      }
      if (p.startsWith('/assets/ui/')) {
        const rel = decodeURIComponent(p.slice('/assets/'.length));
        const slash = rel.lastIndexOf('/');
        const abs = slash > 0 ? resolve(REPO_ROOT, rel.slice(0, slash), 'dist', rel.slice(slash + 1)) : '';
        if (!abs.startsWith(`${REPO_ROOT}/`) || !existsSync(abs)) { res.writeHead(404); res.end(); return; }
        res.writeHead(200, { 'content-type': MIME[extname(abs)] ?? 'application/octet-stream' });
        res.end(readFileSync(abs));
        return;
      }
      if (p.startsWith('/repo/')) {
        const abs = resolve(REPO_ROOT, decodeURIComponent(p.slice('/repo/'.length)));
        if (!abs.startsWith(`${REPO_ROOT}/`) || !existsSync(abs)) { res.writeHead(404); res.end(); return; }
        res.writeHead(200, { 'content-type': MIME[extname(abs)] ?? 'application/octet-stream' });
        res.end(readFileSync(abs));
        return;
      }
      if (p === '/api/auth/logout') {
        apiHits.push('POST /api/auth/logout');
        res.writeHead(200, { 'content-type': 'application/json' });
        res.end('{"ok":true}');
        return;
      }
      if (p === '/api/auth/status') {
        res.writeHead(authStatus, { 'content-type': 'application/json' });
        res.end(JSON.stringify({ ok: authStatus === 200, auth_required: authStatus !== 200 }));
        return;
      }
      if (p === '/api/events') {
        if (authStatus !== 200) { res.writeHead(authStatus); res.end(); return; }
        res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache', connection: 'keep-alive' });
        res.write(`event: hello\ndata: ${JSON.stringify({ store_id: 'default', store_uid: uid, schema_version: 9, head_seq: 20, events_floor_seq: 0 })}\n\n`);
        sseClients.add(res);
        req.on('close', () => sseClients.delete(res));
        return;
      }
      if (p === '/api/boot') {
        const inm = typeof req.headers['if-none-match'] === 'string' ? ':inm' : '';
        apiHits.push(`GET /api/boot${inm}`);
        const view = u.searchParams.get('view') ?? 'chat';
        const ch = u.searchParams.get('channel') ?? 'main';
        const pagedPosts = Array.from({ length: 60 }, (_, i) => ({ id: `p-${String(i + 1).padStart(2, '0')}`, created_at: (i + 1) * 1000, body: { text: `post ${i + 1}` } }));
        const et = makeWeakEtag('boot', uid, vs, 20, vrevs['channels']!, view, ch, JSON.stringify(revs), JSON.stringify(vrevs), bootEtagSalt);
        sendEtagJson(req, res, et, {
          as_of_seq: bootSeq,
          store_uid: uid,
          schema_version: 9,
          domain_revs: { ...revs, 'feed:paged': 1 },
          viewer_revs: { ...vrevs },
          chrome_summary: bootChromeOverride ?? {
            seq: 20,
            store_id: 'default',
            waiting_count: waitingCount,
            waiting_for_me_count: waitingCount,
            open_approvals: 0,
            active_tasks: 1,
            tasks: {
              count: 12, cap: 99, preset: 'in_progress', tone: 'accent',
              aria_label: 'Tasks · 12 in progress', blocked_count: 1, pending_tool_access_count: 0,
            },
            flywheel_needs_you: 5,
            quota_top: { pct: 11, window: '5m', health: 'ok' },
            agents_counts: { working: 2, idle: 1, online: 3 },
            diff_attention: 0,
          },
          active_seed: view === 'chat'
            ? {
                view: 'chat',
                channel: ch,
                channels: [{ id: 'main', unread: channelUnread }],
                feed: ch === 'paged'
                  ? { ok: true, channel: 'paged', has_more: true, next_cursor: { before_ts: 36000, before_id: 'p-36' }, posts: pagedPosts.slice(35) }
                  : { channel: 'main', limit: 50, has_more: false, messages: [{ id: 'm-1', body: 'instant' }] },
              }
            : null,
        });
        return;
      }
      if (p === '/api/feed' && u.searchParams.get('channel') === 'paged') {
        apiHits.push(`GET /api/feed${u.search}`);
        const bts = Number(u.searchParams.get('before_ts') ?? Infinity);
        const bid = u.searchParams.get('before_id') ?? '';
        const lim = Number(u.searchParams.get('limit') ?? 75);
        const all = Array.from({ length: 60 }, (_, i) => ({ id: `p-${String(i + 1).padStart(2, '0')}`, created_at: (i + 1) * 1000, body: { text: `post ${i + 1}` } }));
        const older = all.filter((x) => x.created_at < bts || (x.created_at === bts && x.id < bid));
        const slice = older.slice(Math.max(0, older.length - lim));
        const hasMore = older.length > slice.length;
        sendEtagJson(req, res, makeWeakEtag('feed:paged', uid, vs, 1, 0, u.search), {
          ok: true,
          channel: 'paged',
          posts: slice,
          has_more: hasMore,
          next_cursor: hasMore && slice[0] ? { before_ts: slice[0].created_at, before_id: slice[0].id } : null,
        });
        return;
      }
      if (p === '/api/tasks') {
        apiHits.push(`GET /api/tasks${req.headers['if-none-match'] ? ':inm' : ''}`);
        sendEtagJson(req, res, makeWeakEtag('tasks', uid, vs, revs['tasks']!, 0, taskTitle), { tasks: [{ id: 't-1', title: taskTitle }] });
        return;
      }
      if (p === '/api/channels') {
        apiHits.push(`GET /api/channels${req.headers['if-none-match'] ? ':inm' : ''}`);
        sendEtagJson(req, res, makeWeakEtag('channels', uid, vs, revs['channels']!, vrevs['channels']!, String(channelUnread)), {
          channels: [{ id: 'main', unread: channelUnread }],
        });
        return;
      }
      if (p === '/api/settings') {
        const view = u.searchParams.get('view') ?? 'full';
        const dom = view === 'schema' ? 'settings:schema' : 'settings';
        sendEtagJson(req, res, makeWeakEtag(dom, uid, vs, revs[dom]!, 0, view), {
          view: 'values',
          file: { path: '/tmp/config.toml', baseHash: 'h1', readOnly: false },
          pendingRestartKeys: [],
          allowRestart: false,
          unmodeledSections: [],
          values: {},
        });
        return;
      }
      if (p === '/api/inbox') {
        sendEtagJson(req, res, makeWeakEtag('inbox', uid, vs, revs['inbox']!, 0, 'inb'), { ok: true, store_id: 'default', pending_count: 0, by_kind: {}, count: 0, items: [] });
        return;
      }
      if (p === '/api/read') {
        const buf = Buffer.from(JSON.stringify({ ok: true, nodes: [], edges: [], rows: [], head_seq: 20, store_uid: uid, schema_version: 9 }));
        res.writeHead(200, { 'content-type': 'application/json', 'content-length': String(buf.length) });
        res.end(buf);
        return;
      }
      res.writeHead(404);
      res.end('not found');
    });

    const srvPort = await allocPort();
    await new Promise<void>((r) => server.listen(srvPort, '127.0.0.1', r));
    const baseUrl = `http://127.0.0.1:${srvPort}`;
    const cdpPort = await allocPort();
    const profileDir = mkdtempSync(resolve(resolveTmpParent(), 'imp-m12-cdp-'));
    const chrome: ChildProcess = spawn(CHROME_BIN!, [
      '--headless=new',
      '--no-sandbox',
      '--disable-gpu',
      '--disable-dev-shm-usage',
      '--no-first-run',
      `--remote-debugging-port=${cdpPort}`,
      `--user-data-dir=${profileDir}`,
      'about:blank',
    ], { stdio: 'ignore' });

    let cdp: CdpClient | null = null;
    const pageErrors: string[] = [];
    const evalAsync = async <T>(body: string): Promise<T> => {
      const r = await cdp!.send('Runtime.evaluate', {
        expression: `(async () => { ${body} })()`,
        awaitPromise: true,
        returnByValue: true,
      }) as { result?: { value: T }; exceptionDetails?: { text?: string; exception?: { description?: string } } };
      if (r.exceptionDetails) {
        throw new Error(r.exceptionDetails.exception?.description ?? r.exceptionDetails.text ?? 'CDP eval failed');
      }
      return r.result!.value;
    };

    try {
      let wsUrl = '';
      await waitUntil(async () => {
        try {
          const tabs = (await (await fetch(`http://127.0.0.1:${cdpPort}/json/list`)).json()) as Array<{ type?: string; webSocketDebuggerUrl?: string }>;
          wsUrl = tabs.find((t) => t.type === 'page')?.webSocketDebuggerUrl ?? '';
        } catch { /* retry */ }
        return Boolean(wsUrl);
      }, 'Chrome CDP ready');
      cdp = await connectCdp(wsUrl);
      await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable')]);

      // 1. Cold boot: single-RTT GET /api/boot + live SharedWorker SSE + 0-HTTP seeded revisits.
      await cdp.send('Page.navigate', { url: `${baseUrl}/` });
      await waitUntil(async () => {
        try {
          return await evalAsync<boolean>(`return Boolean(window.__ready && window.__h?.inspect().readCache?.sseConnected && window.__h?.inspect().readCache?.revConfirmed);`);
        } catch { return false; }
      }, 'workbench boot + SSE + readCache ready');
      assert.equal(apiHits.filter((h) => h.startsWith('GET /api/boot')).length, 1, 'exactly 1 single-RTT GET /api/boot on boot');
      assert.equal(sseClients.size, 1, 'single SharedWorker SSE connection');

      // Seeded /api/channels & /api/feed revisit with 0 HTTP; /api/tasks caches on 1st GET (12-char ETag uid) then 0 HTTP.
      const beforeSeed = apiHits.length;
      const seeded = await evalAsync<{ ch: number; msg: string; t1: string; t2: string; dbs: string[] }>(`
        const c = window.__h.client;
        const ch = (await (await c.fetch('/api/channels')).json()).channels[0].unread;
        const msg = (await (await c.fetch('/api/feed?channel=main&limit=50')).json()).messages[0].body;
        const t1 = (await (await c.fetch('/api/tasks')).json()).tasks[0].title;
        const t2 = (await (await c.fetch('/api/tasks')).json()).tasks[0].title;
        await window.__h.readCache.flushIdle();
        const dbs = (await indexedDB.databases()).map((d) => d.name || '').filter((n) => n.startsWith('imp-ui-v2:'));
        return { ch, msg, t1, t2, dbs };
      `);
      assert.equal(seeded.ch, 0);
      assert.equal(seeded.msg, 'instant');
      assert.equal(seeded.t1, 'initial-task');
      assert.equal(seeded.t2, 'initial-task');
      assert.ok(seeded.dbs.length >= 1, 'scoped imp-ui-v2 IndexedDB created');
      assert.deepEqual(apiHits.slice(beforeSeed), ['GET /api/tasks'], '0 HTTP for seeded routes + 0 HTTP for 2nd /api/tasks');

      // 1b. CDP 25-post has_more:true /api/boot seed serves limit=75 with 0 serial /api/feed RTT and paginates seamlessly.
      apiHits.length = 0;
      const paged = await evalAsync<{ p1Len: number; p1Src: string | null; p1More: boolean; p2More: boolean; ids: string[] }>(`
        await window.__h.readCache.fetchBoot({ view: 'chat', channel: 'paged' });
        const r1 = await window.__h.client.fetch('/api/feed?channel=paged&limit=75');
        const p1 = await r1.json();
        const cur = p1.next_cursor;
        const r2 = await window.__h.client.fetch('/api/feed?channel=paged&limit=75&before_ts=' + cur.before_ts + '&before_id=' + encodeURIComponent(cur.before_id));
        const p2 = await r2.json();
        return {
          p1Len: p1.posts.length,
          p1Src: r1.headers.get('x-imp-read-cache'),
          p1More: p1.has_more,
          p2More: p2.has_more,
          ids: [...p2.posts, ...p1.posts].map((x) => x.id),
        };
      `);
      assert.equal(paged.p1Len, 25);
      assert.equal(paged.p1Src, 'l1');
      assert.equal(paged.p1More, true);
      assert.equal(paged.p2More, false);
      assert.deepEqual(paged.ids, Array.from({ length: 60 }, (_, i) => `p-${String(i + 1).padStart(2, '0')}`));
      assert.deepEqual(
        apiHits,
        ['GET /api/boot', 'GET /api/feed?before_id=p-36&before_ts=36000&channel=paged&limit=75'],
        'CDP 25-post boot seed must skip head /api/feed?limit=75 and fetch only the older cursor page',
      );

      // 2. Real SharedWorker relays SSE domain_rev (tasks=2) + viewer_revs (channels=2) -> single If-None-Match GET each.
      revs['tasks'] = 2;
      taskTitle = 'live-rev-2';
      for (const s of sseClients) {
        s.write(`event: domain_rev\ndata: ${JSON.stringify({ store_id: 'default', store_uid: uid, as_of_seq: 21, revs: { tasks: 2 } })}\n\n`);
      }
      await waitUntil(() => evalAsync<boolean>(`return window.__h.readCache.domainRev('tasks') === 2;`), 'SharedWorker domain_rev tasks=2');
      apiHits.length = 0;
      const afterRev = await evalAsync<{ frame0: string; updated: string; cachedAgain: string }>(`
        const swr = await window.__h.readCache.read('/api/tasks');
        const upd = await swr.revalidating;
        const again = (await (await window.__h.client.fetch('/api/tasks')).json()).tasks[0].title;
        await window.__h.readCache.flushIdle();
        return { frame0: swr.data.tasks[0].title, updated: upd.data.tasks[0].title, cachedAgain: again };
      `);
      assert.equal(afterRev.frame0, 'initial-task');
      assert.equal(afterRev.updated, 'live-rev-2');
      assert.equal(afterRev.cachedAgain, 'live-rev-2');
      assert.deepEqual(apiHits, ['GET /api/tasks:inm']);

      vrevs['channels'] = 2;
      channelUnread = 3;
      for (const s of sseClients) {
        s.write(`event: domain_rev\ndata: ${JSON.stringify({ store_id: 'default', store_uid: uid, as_of_seq: 22, viewer: vh, viewer_revs: { channels: 2 } })}\n\n`);
      }
      await waitUntil(() => evalAsync<boolean>(`return window.__h.readCache.viewerRev('channels') === 2;`), 'viewer_revs channels=2');
      apiHits.length = 0;
      const unreadAfter = await evalAsync<number>(`
        await window.__h.client.fetch('/api/tasks');
        const u = (await (await window.__h.client.fetch('/api/channels')).json()).channels[0].unread;
        await window.__h.readCache.flushIdle();
        return u;
      `);
      assert.equal(unreadAfter, 3);
      assert.deepEqual(apiHits, ['GET /api/channels'], 'only viewer-bumped boot-seeded /api/channels fetches');
      // Second viewer_revs bump now carries conditional If-None-Match from the route ETag.
      vrevs['channels'] = 3;
      channelUnread = 4;
      for (const s of sseClients) {
        s.write(`event: domain_rev\ndata: ${JSON.stringify({ store_id: 'default', store_uid: uid, as_of_seq: 23, viewer: vh, viewer_revs: { channels: 3 } })}\n\n`);
      }
      await waitUntil(() => evalAsync<boolean>(`return window.__h.readCache.viewerRev('channels') === 3;`), 'viewer_revs channels=3');
      apiHits.length = 0;
      const unreadAfter2 = await evalAsync<number>(`
        await window.__h.client.fetch('/api/tasks');
        const u = (await (await window.__h.client.fetch('/api/channels')).json()).channels[0].unread;
        await window.__h.readCache.flushIdle();
        return u;
      `);
      assert.equal(unreadAfter2, 4);
      assert.deepEqual(apiHits, ['GET /api/channels:inm'], 'second viewer bump sends conditional If-None-Match');

      // 3. Abrupt SSE drop -> reconnect triggers single catch-up GET /api/boot:inm and catches missed write.
      apiHits.length = 0;
      revs['tasks'] = 3;
      taskTitle = 'after-reconnect';
      waitingCount = 5;
      for (const s of [...sseClients]) s.end();
      await waitUntil(
        () => Promise.resolve(apiHits.some((h) => h.startsWith('GET /api/boot')) && sseClients.size === 1),
        'SSE reconnect /api/boot catch-up',
      );
      assert.equal(apiHits.filter((h) => h.startsWith('GET /api/boot')).length, 1, 'single catch-up /api/boot on reconnect');
      await waitUntil(() => evalAsync<boolean>(`return window.__h.readCache.domainRev('tasks') === 3;`), 'tasks=3 after reconnect');
      apiHits.length = 0;
      const postRecon = await evalAsync<string>(`
        await window.__h.client.fetch('/api/channels');
        const t = (await (await window.__h.client.fetch('/api/tasks')).json()).tasks[0].title;
        await window.__h.readCache.flushIdle();
        return t;
      `);
      assert.equal(postRecon, 'after-reconnect');
      assert.deepEqual(apiHits, ['GET /api/tasks:inm'], 'unchanged channels 0-HTTP + bumped tasks 1 conditional GET');

      // 4. Warm page reload: /api/boot gets 304 from imp-ui-v2 L2 and cached /api/tasks + /api/channels serve with 0 GETs.
      apiHits.length = 0;
      await cdp.send('Page.navigate', { url: `${baseUrl}/` });
      await waitUntil(async () => {
        try {
          return await evalAsync<boolean>(`return Boolean(window.__ready && window.__h?.inspect().readCache?.sseConnected && window.__h?.inspect().readCache?.revConfirmed);`);
        } catch { return false; }
      }, 'warm reload ready');
      assert.ok(apiHits.includes('GET /api/boot:inm'), `expected conditional warm /api/boot:inm, got ${apiHits.join(',')}`);
      apiHits.length = 0;
      const warmL2 = await evalAsync<{ title: string; unread: number; boot304: number; l2Hits: number }>(`
        const title = (await (await window.__h.client.fetch('/api/tasks')).json()).tasks[0].title;
        const unread = (await (await window.__h.client.fetch('/api/channels')).json()).channels[0].unread;
        const s = window.__h.inspect().readCache;
        return { title, unread, boot304: s.boot304, l2Hits: s.l2Hits };
      `);
      assert.equal(warmL2.title, 'after-reconnect');
      assert.equal(warmL2.unread, 4);
      assert.ok(warmL2.l2Hits >= 1, '/api/tasks served from L2 (+ /api/channels from boot seed L1)');
      assert.deepEqual(apiHits, [], 'warm L2 hits issue 0 route HTTP requests');

      // 4b. Second unchanged warm reload hits O(1) 304 Not Modified on /api/boot + 0 route GETs from imp-ui-v2 L2.
      await evalAsync<void>(`await window.__h.readCache.flushIdle();`);
      apiHits.length = 0;
      await cdp.send('Page.navigate', { url: `${baseUrl}/` });
      await waitUntil(async () => {
        try {
          return await evalAsync<boolean>(`return Boolean(window.__ready && window.__h?.inspect().readCache?.sseConnected && window.__h?.inspect().readCache?.revConfirmed);`);
        } catch { return false; }
      }, 'warm 304 reload ready');
      assert.ok(apiHits.includes('GET /api/boot:inm'));
      apiHits.length = 0;
      const warm304 = await evalAsync<{ title: string; unread: number; boot304: number; l2Hits: number; l2Ms: number }>(`
        const t0 = performance.now();
        const title = (await (await window.__h.client.fetch('/api/tasks')).json()).tasks[0].title;
        const unread = (await (await window.__h.client.fetch('/api/channels')).json()).channels[0].unread;
        const l2Ms = performance.now() - t0;
        const s = window.__h.inspect().readCache;
        return { title, unread, boot304: s.boot304, l2Hits: s.l2Hits, l2Ms };
      `);
      assert.equal(warm304.title, 'after-reconnect');
      assert.equal(warm304.unread, 4);
      assert.equal(warm304.boot304, 1, 'unchanged warm reload must hit 304 Not Modified on /api/boot');
      assert.ok(warm304.l2Hits >= 2);
      assert.deepEqual(apiHits, [], 'warm 304 reload serves L2 routes with 0 HTTP requests');

      // 4c. task-6973: /api/boot chrome_summary preserves top-level rail extras, reads tasks.blocked_count
      //     (matching tasks plugin aria-label/preset/hidden), rejects stale seq < lastChromeSeq (even after
      //     an equal-payload higher-seq SSE frame), allows equal-seq refreshes, and causes 0 badge DOM
      //     mutations across stale /api/boot + SSE reconnect; cursor_ahead resync resets the seq watermark.
      const readNavBadges = () => evalAsync<Record<string, { pri: string; sec: string; secTone: string; aria: string }>>(`
        const out = {};
        for (const id of ['tasks', 'flywheel', 'quota']) {
          const btn = document.querySelector('[data-slot-id="' + id + '"], [data-chrome-id="' + id + '"]');
          const p = btn?.querySelector('imp-badge[data-part="count"]');
          const s = btn?.querySelector('imp-badge[data-part="secondary-count"]');
          out[id] = {
            pri: p && !p.hidden ? (p.textContent || '').trim() : '',
            sec: s && !s.hidden ? (s.textContent || '').trim() : '',
            secTone: s && !s.hidden ? (s.getAttribute('data-tone') || '') : '',
            aria: btn?.getAttribute('aria-label') || '',
          };
        }
        return out;
      `);
      const mkCs = (
        seq: number,
        tasks: Record<string, unknown> | null,
        fw: number,
        pct: number,
      ): Record<string, unknown> => ({
        seq,
        store_id: 'default',
        waiting_count: waitingCount,
        waiting_for_me_count: waitingCount,
        open_approvals: 0,
        active_tasks: 1,
        tasks,
        flywheel_needs_you: fw,
        quota_top: { pct, window: '5m', health: 'ok' },
        agents_counts: { working: 2, idle: 1, online: 3 },
        diff_attention: 0,
      });
      const pushSse = (event: string, data: unknown): void => {
        const frame = `event: ${event}\ndata: ${JSON.stringify(data)}\n\n`;
        for (const s of sseClients) s.write(frame);
      };
      const bootBadges = await readNavBadges();
      assert.deepEqual(bootBadges['tasks'], {
        pri: '12', sec: '1', secTone: 'danger', aria: 'Tasks · 12 in progress, 1 task blocked',
      }, `boot tasks badge must render blocked_count: ${JSON.stringify(bootBadges)}`);
      assert.equal(bootBadges['flywheel']?.pri, '5', `boot must keep top-level flywheel_needs_you: ${JSON.stringify(bootBadges)}`);
      assert.match(bootBadges['quota']?.aria ?? '', /11% used \(5m\)/, `boot must keep top-level quota_top: ${JSON.stringify(bootBadges)}`);

      const tasks14 = {
        count: 14, cap: 99, preset: 'in_progress', tone: 'accent',
        aria_label: 'Tasks · 14 in progress', blocked_count: 2, pending_tool_access_count: 0,
      };
      pushSse('chrome_summary', mkCs(30, tasks14, 6, 15));
      await waitUntil(async () => (await readNavBadges())['tasks']?.pri === '14', 'SSE seq=30 tasks=14');
      assert.deepEqual((await readNavBadges())['tasks'], {
        pri: '14', sec: '2', secTone: 'danger', aria: 'Tasks · 14 in progress, 2 tasks blocked',
      });
      // Advance seq watermark to 35 with identical payload (no chromeSummary signal re-emit).
      pushSse('chrome_summary', mkCs(35, tasks14, 6, 15));
      await new Promise((r) => setTimeout(r, 50));
      await evalAsync<void>(`
        window.__badgeMuts = [];
        const mo = new MutationObserver((list) => {
          for (const m of list) {
            if (m.type === 'attributes' && m.oldValue === m.target.getAttribute(m.attributeName)) continue;
            const el = m.target.nodeType === 1 ? m.target : m.target.parentElement;
            window.__badgeMuts.push([m.type, el?.id || el?.tagName, m.attributeName, m.oldValue]);
          }
        });
        for (const id of ['tasks', 'flywheel', 'quota']) {
          const btn = document.querySelector('[data-slot-id="' + id + '"], [data-chrome-id="' + id + '"]');
          if (btn) mo.observe(btn, { subtree: true, childList: true, attributes: true, attributeOldValue: true, characterData: true, characterDataOldValue: true });
        }
        window.__badgeMo = mo;
      `);
      // Stale slow /api/boot at seq=32 (between 30 and 35) must be ignored with 0 DOM mutations.
      bootSeq = 32;
      bootEtagSalt = 'stale-32';
      bootChromeOverride = mkCs(32, {
        count: 9, cap: 99, preset: 'in_progress', tone: 'accent',
        aria_label: 'Tasks · 9 in progress', blocked_count: 0, pending_tool_access_count: 0,
      }, 1, 4);
      const staleRes = await evalAsync<{ ok: boolean; status: number }>(
        `const r = await window.__h.readCache.fetchBoot({ view: 'none', channel: 'main' }); return { ok: r.ok, status: r.status };`,
      );
      assert.equal(staleRes.status, 200);
      assert.deepEqual(await evalAsync<unknown[]>(`return window.__badgeMuts;`), [], 'stale /api/boot seq=32 must cause 0 badge mutations');

      // SSE drop -> reconnect /api/boot at seq=35 with identical top-level extras must cause 0 wipe/restore flicker.
      apiHits.length = 0;
      bootSeq = 35;
      bootEtagSalt = 'reconn-35';
      bootChromeOverride = mkCs(35, tasks14, 6, 15);
      for (const s of [...sseClients]) s.end();
      await waitUntil(
        () => Promise.resolve(apiHits.some((h) => h.startsWith('GET /api/boot')) && sseClients.size === 1),
        'SSE reconnect /api/boot seq=35',
      );
      await new Promise((r) => setTimeout(r, 80));
      assert.deepEqual(await evalAsync<unknown[]>(`return window.__badgeMuts;`), [], 'reconnect /api/boot must not blink rail badges');
      await evalAsync<void>(`window.__badgeMo?.disconnect();`);

      // Equal-seq refresh (e.g. quota telemetry tick) still applies.
      pushSse('chrome_summary', mkCs(35, tasks14, 6, 18));
      await waitUntil(async () => /18% used/.test((await readNavBadges())['quota']?.aria ?? ''), 'equal-seq quota=18%');

      // preset='none' hides both badges; hidden=true hides primary while keeping blocked secondary.
      pushSse('chrome_summary', mkCs(36, { count: 5, cap: 99, preset: 'none', blocked_count: 1 }, 6, 18));
      await waitUntil(async () => {
        const tb = (await readNavBadges())['tasks'];
        return tb?.pri === '' && tb?.sec === '';
      }, 'preset=none hides tasks badges');
      pushSse('chrome_summary', mkCs(37, { count: 5, cap: 99, preset: 'in_progress', hidden: true, blocked_count: 1 }, 6, 18));
      await waitUntil(async () => (await readNavBadges())['tasks']?.sec === '1', 'hidden=true keeps blocked secondary');
      assert.deepEqual((await readNavBadges())['tasks'], {
        pri: '', sec: '1', secTone: 'danger', aria: 'Tasks · 1 task blocked',
      });

      // cursor_ahead resync resets lastChromeSeq so lower seq=5 is accepted.
      bootSeq = 5;
      bootEtagSalt = 'reset-5';
      bootChromeOverride = mkCs(5, { count: 3, cap: 99, preset: 'in_progress', tone: 'accent', aria_label: 'Tasks · 3 in progress', blocked_count: 0 }, 2, 7);
      pushSse('resync', { store_id: 'default', store_uid: uid, schema_version: 9, reason: 'cursor_ahead', head_seq: 5 });
      pushSse('chrome_summary', bootChromeOverride);
      await waitUntil(async () => {
        const b = await readNavBadges();
        return b['tasks']?.pri === '3' && b['flywheel']?.pri === '2';
      }, 'cursor_ahead resets chrome_summary seq watermark');

      // 5. Real L3 Service Worker: immutableOnly dev caching (0-net hashed asset, 0 cached shell) + prod shell logout purge.
      assetHits.length = 0;
      const ackOk = await evalAsync<boolean>(`
        const h = await window.__sw.registerServiceWorker({
          scriptUrl: '/core/host/sw.js', scope: '/', immutableOnly: true, uiVersion: '${H1}',
        });
        window.__swDevH = h;
        await navigator.serviceWorker.ready;
        return await h.precache('${H1}', ['/assets/${H1}/probe.js'], '/shell.html');
      `);
      assert.equal(ackOk, true);
      const hitsBeforePageFetch = assetHits.length;
      assert.equal(hitsBeforePageFetch, 1, `expected 1 origin hit from initial precache, got ${hitsBeforePageFetch}`);
      const devHasShell = await evalAsync<boolean>(`
        await fetch('/assets/${H1}/probe.js');
        const c1 = await caches.open(window.__sw.versionCacheName('${H1}'));
        const has = Boolean(await c1.match(location.origin + '/shell.html'));
        window.__swDevH.dispose();
        delete window.__swDevH;
        return has;
      `);
      assert.equal(assetHits.length, hitsBeforePageFetch, 'page fetch of precached immutable asset must produce 0 origin hits');
      const swRes = await evalAsync<{ prodHadShell: boolean; keysAfterLogout: number }>(`
        const h2 = await window.__sw.registerServiceWorker({
          scriptUrl: '/core/host/sw.js', scope: '/', immutableOnly: false, authScope: 'alice', uiVersion: '${H1}',
        });
        await h2.precache('${H1}', ['/assets/${H1}/probe.js'], '/shell.html');
        const c2 = await caches.open(window.__sw.versionCacheName('${H1}'));
        const prodHadShell = Boolean(await c2.match(location.origin + '/shell.html'));
        await fetch('/api/auth/logout', { method: 'POST' });
        const keysAfterLogout = (await caches.keys()).length;
        await h2.purgeAuth(true);
        return { prodHadShell, keysAfterLogout };
      `);
      assert.equal(devHasShell, false, 'immutableOnly SW must not cache shell.html');
      assert.equal(swRes.prodHadShell, true, 'prod SW caches auth-fenced shell.html');
      assert.equal(swRes.keysAfterLogout, 0, 'real SW must wipe all caches on /api/auth/logout');
      assert.ok(assetHits.length >= 1 && assetHits.length <= 2, `expected 1-2 total precache origin hits (immutable HTTP cache reuse allowed), got ${assetHits.length}`);
      assert.deepEqual(await evalAsync<string[]>(`return window.__errs;`), [], 'zero runtime exceptions in Chromium');
      assert.deepEqual(pageErrors, []);
    } finally {
      try { cdp?.close(); } catch { /* ignore */ }
      for (const s of [...sseClients]) { try { s.destroy(); } catch { /* ignore */ } }
      chrome.kill('SIGKILL');
      await new Promise<void>((r) => { chrome.once('exit', () => r()); setTimeout(r, 2_000); });
      await new Promise<void>((r) => server.close(() => r()));
      try { rmSync(profileDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 }); } catch { /* ignore */ }
    }
  });

  it('9. live imp ui + Chromium CDP: single-RTT /api/boot 200->304, 0-HTTP revisit, live SSE domain_rev conditional GET, L2 imp-ui-v2 & L3 SW', async (t) => {
    const chromeBin = findChromeBin();
    const impCandidates = [
      process.env['IMP_BIN'] ?? '',
      resolve(REPO_ROOT, 'target/release/imp'),
      resolve(REPO_ROOT, 'target/debug/imp'),
    ].filter(Boolean);
    const impBin = impCandidates.find((p) => existsSync(p)) ?? null;
    if (!chromeBin || !impBin) { t.skip('Chromium or imp binary unavailable'); return; }

    const tmpParent = resolveTmpParent();
    const srvTmp = mkdtempSync(join(tmpParent, 'imp-m12-live-'));
    const profileDir = mkdtempSync(join(tmpParent, 'imp-m12-live-chr-'));
    for (const d of ['data', 'home', 'xdg', 'state']) mkdirSync(join(srvTmp, d), { recursive: true });
    const cfg = join(srvTmp, 'xdg', 'config.toml');
    writeFileSync(cfg, '[ui]\ndeveloper_mode = true\nuser_name = "tester"\n', { mode: 0o600 });

    const port = await new Promise<number>((res, rej) => {
      const s = createServer();
      s.once('error', rej);
      s.listen(0, '127.0.0.1', () => {
        const a = s.address();
        s.close(() => (a && typeof a === 'object' ? res(a.port) : rej(new Error('no port'))));
      });
    });
    const baseUrl = `http://127.0.0.1:${port}`;
    const env: NodeJS.ProcessEnv = { ...process.env };
    for (const k of Object.keys(env)) if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
    Object.assign(env, {
      HOME: join(srvTmp, 'home'),
      XDG_CONFIG_HOME: join(srvTmp, 'xdg'),
      XDG_STATE_HOME: join(srvTmp, 'state'),
      XDG_DATA_HOME: join(srvTmp, 'data'),
      IMP_REPO_ROOT: REPO_ROOT,
      IMP_UI_ASSETS_ROOT: REPO_ROOT,
      IMP_STORE_NO_DAEMON: '1',
    });
    let srvLog = '';
    const srv: ChildProcess = spawn(
      impBin,
      ['ui', '--config', cfg, '--store', join(srvTmp, 'data', 'store.db'), '--bind', '127.0.0.1', '--port', String(port), '--no-auth', '--no-hot-reload'],
      { cwd: REPO_ROOT, env, stdio: ['ignore', 'pipe', 'pipe'] },
    );
    srv.stdout?.on('data', (c: Buffer) => { srvLog += c.toString('utf8'); });
    srv.stderr?.on('data', (c: Buffer) => { srvLog += c.toString('utf8'); });
    let chrome: ChildProcess | null = null;
    let rawWs: WebSocket | null = null;
    try {
      let ready = false;
      for (let i = 0; i < 120 && !ready; i++) {
        if (srv.exitCode !== null) throw new Error(`imp ui exited ${srv.exitCode}: ${srvLog}`);
        try { ready = (await fetch(`${baseUrl}/readyz`)).ok; } catch { /* wait */ }
        if (!ready) await new Promise((r) => setTimeout(r, 100));
      }
      assert.equal(ready, true, `imp ui did not become ready: ${srvLog}`);

      const seedRes = await fetch(`${baseUrl}/api/tasks`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ title: 'M1.2 seed task', status: 'in_progress', priority: 1 }),
      });
      assert.equal(seedRes.ok, true, `seed POST /api/tasks failed: ${seedRes.status}`);

      chrome = spawn(chromeBin, [
        '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
        '--no-first-run', '--no-default-browser-check', '--remote-debugging-port=0',
        `--user-data-dir=${profileDir}`, 'about:blank',
      ], { stdio: ['ignore', 'ignore', 'pipe'] });
      const wsUrl = await new Promise<string>((res, rej) => {
        let buf = '';
        const to = setTimeout(() => rej(new Error(`DevTools timeout: ${buf}`)), 15_000);
        chrome!.stderr!.on('data', (c: Buffer) => {
          buf += c.toString('utf8');
          const m = /DevTools listening on (ws:\/\/[^\s]+)/.exec(buf);
          if (m?.[1]) { clearTimeout(to); res(m[1]); }
        });
        chrome!.once('exit', (code) => { clearTimeout(to); rej(new Error(`Chrome exited ${code}`)); });
      });
      const brPort = Number(new URL(wsUrl).port);
      const targets = await (await fetch(`http://127.0.0.1:${brPort}/json/list`)).json() as Array<{ type: string; webSocketDebuggerUrl: string }>;
      const page = targets.find((x) => x.type === 'page');
      assert.ok(page);
      const listeners = new Map<string, Array<(p: Record<string, unknown>) => void>>();
      const pending = new Map<number, { res: (v: unknown) => void; rej: (e: Error) => void }>();
      let nextId = 1;
      rawWs = new WebSocket(page.webSocketDebuggerUrl);
      await new Promise<void>((res, rej) => {
        rawWs!.addEventListener('open', () => res(), { once: true });
        rawWs!.addEventListener('error', (e) => rej(new Error(String(e))), { once: true });
      });
      rawWs.addEventListener('message', (ev) => {
        const msg = JSON.parse(String(ev.data)) as { id?: number; result?: unknown; error?: { message?: string }; method?: string; params?: Record<string, unknown> };
        if (typeof msg.id === 'number') {
          const h = pending.get(msg.id);
          if (h) { pending.delete(msg.id); msg.error ? h.rej(new Error(msg.error.message ?? 'cdp')) : h.res(msg.result ?? {}); }
        } else if (msg.method) {
          for (const fn of listeners.get(msg.method) ?? []) fn(msg.params ?? {});
        }
      });
      const cdp = {
        send: (method: string, params: Record<string, unknown> = {}): Promise<unknown> => new Promise((res, rej) => {
          const id = nextId++;
          pending.set(id, { res, rej });
          rawWs!.send(JSON.stringify({ id, method, params }));
        }),
        on: (method: string, fn: (p: Record<string, unknown>) => void): void => {
          const arr = listeners.get(method) ?? [];
          arr.push(fn);
          listeners.set(method, arr);
        },
      };

      interface NetEntry { id: string; url: string; method: string; inm: string; status: number; }
      const net: NetEntry[] = [];
      const byId = new Map<string, NetEntry>();
      const pageErrors: string[] = [];
      const sseEvents: Array<{ name: string; data: string }> = [];
      await cdp.send('Page.enable');
      await cdp.send('Runtime.enable');
      await cdp.send('Network.enable');
      cdp.on('Runtime.exceptionThrown', (p) => {
        pageErrors.push(String((p['exceptionDetails'] as { text?: string } | undefined)?.text ?? 'exception'));
      });
      cdp.on('Network.requestWillBeSent', (p) => {
        const id = String(p['requestId'] ?? '');
        const req = p['request'] as { url?: string; method?: string; headers?: Record<string, string> } | undefined;
        if (!req?.url) return;
        const hdrs = req.headers ?? {};
        const inm = hdrs['if-none-match'] ?? hdrs['If-None-Match'] ?? '';
        const row: NetEntry = { id, url: req.url, method: req.method ?? 'GET', inm, status: 0 };
        net.push(row);
        byId.set(id, row);
      });
      cdp.on('Network.responseReceived', (p) => {
        const row = byId.get(String(p['requestId'] ?? ''));
        const resp = p['response'] as { status?: number } | undefined;
        if (row && resp?.status) row.status = resp.status;
      });
      cdp.on('Network.eventSourceMessageReceived', (p) => {
        sseEvents.push({ name: String(p['eventName'] ?? ''), data: String(p['data'] ?? '') });
      });
      // Disable SharedWorker on this single-tab wire audit so Page Network captures every /api/* + SSE frame directly.
      await cdp.send('Page.addScriptToEvaluateOnNewDocument', { source: 'try { delete window.SharedWorker; } catch {}' });

      const evalAsync = async <T>(body: string): Promise<T> => {
        const r = await cdp.send('Runtime.evaluate', {
          expression: `(async () => { ${body} })()`,
          awaitPromise: true,
          returnByValue: true,
        }) as { result?: { value?: T }; exceptionDetails?: unknown };
        if (r.exceptionDetails) throw new Error(`CDP eval failed: ${JSON.stringify(r.exceptionDetails)}`);
        return r.result?.value as T;
      };
      const waitFor = async (expr: string, label: string, ms = 15_000): Promise<void> => {
        const dl = Date.now() + ms;
        while (Date.now() < dl) {
          try { if (await evalAsync<boolean>(`return Boolean(${expr});`)) return; } catch { /* retry */ }
          await new Promise((r) => setTimeout(r, 30));
        }
        throw new Error(`timeout waiting for ${label}`);
      };

      // 1. Cold boot on `/?view=tasks`: 1 single-RTT `/api/boot` (200), 0 `/api/settings` GETs, tasks rendered from boot seed.
      await cdp.send('Page.navigate', { url: `${baseUrl}/?view=tasks` });
      await waitFor(
        `window.__impWorkbench?.pluginsSettled.peek() && window.__impWorkbench?.settingsSnapshot.peek() && document.body.textContent?.includes('M1.2 seed task')`,
        'cold tasks boot + settings hydrated from /api/boot',
      );
      await waitFor(
        `window.__impWorkbench?.inspect().readCache?.sseConnected && window.__impWorkbench?.inspect().readCache?.revConfirmed`,
        'live SSE domain_rev coherence',
      );
      const coldBoots = net.filter((r) => r.url.includes('/api/boot'));
      const coldSettings = net.filter((r) => r.url.includes('/api/settings'));
      assert.equal(coldBoots.length, 1, `expected 1 cold /api/boot GET, got ${JSON.stringify(coldBoots)}`);
      assert.equal(coldBoots[0]!.status, 200);
      assert.equal(coldSettings.length, 1, `expected 1 deferred P2 /api/settings?view=values GET, got ${JSON.stringify(coldSettings)}`);
      // Reading boot-seeded `/api/tasks` issues 0 HTTP requests.
      const beforeBootSeedRead = net.length;
      const bootSeedTasks = await evalAsync<number>(`
        const t = await (await window.__impWorkbench.client.fetch('/api/tasks')).json();
        return Array.isArray(t?.tasks) ? t.tasks.length : 0;
      `);
      assert.equal(bootSeedTasks, 1);
      assert.deepEqual(net.slice(beforeBootSeedRead).filter((r) => r.url.includes('/api/tasks')), [], 'boot-seeded /api/tasks must be 0 HTTP');

      // 2. View revisit `tasks -> chat -> tasks` + repeat `client.fetch` while `(held_rev, held_vrev) === (live_rev, live_vrev)` -> 0 HTTP!
      // (Non-boot-seeded task reads initiated before `/api/boot` hydrated `extraDomains` fail closed with `-1` and stamp via 1 O(1) 304.)
      await evalAsync<void>(`
        await window.__impWorkbench.client.fetch('/api/tasks/summary');
        await window.__impWorkbench.client.fetch('/api/tasks?include_archived=false&include_proposals=true&limit=500&view=all');
      `);
      await evalAsync<void>(`window.__impWorkbench.navigateView('chat');`);
      await waitFor(`window.__impWorkbench.view.peek() === 'chat'`, 'switch to chat');
      await new Promise((r) => setTimeout(r, 150));
      const beforeRevisit = net.length;
      await evalAsync<void>(`window.__impWorkbench.navigateView('tasks');`);
      await waitFor(`window.__impWorkbench.view.peek() === 'tasks'`, 'revisit tasks');
      const revisitCheck = await evalAsync<{ taskCount: number; fullListCount: number; summaryCount: number; hasValues: boolean }>(`
        const t = await (await window.__impWorkbench.client.fetch('/api/tasks')).json();
        const full = await (await window.__impWorkbench.client.fetch('/api/tasks?include_archived=false&include_proposals=true&limit=500&view=all')).json();
        const sum = await (await window.__impWorkbench.client.fetch('/api/tasks/summary')).json();
        const s = await (await window.__impWorkbench.client.fetch('/api/settings?view=values')).json();
        return {
          taskCount: Array.isArray(t?.tasks) ? t.tasks.length : 0,
          fullListCount: Array.isArray(full?.tasks) ? full.tasks.length : 0,
          summaryCount: Number(sum?.count ?? 0),
          hasValues: Boolean(s?.values),
        };
      `);
      assert.equal(revisitCheck.taskCount, 1);
      assert.equal(revisitCheck.fullListCount, 1);
      assert.equal(revisitCheck.summaryCount, 1);
      assert.equal(revisitCheck.hasValues, true);
      const revisitApiGets = net.slice(beforeRevisit).filter((r) => r.url.includes('/api/tasks') || r.url.includes('/api/settings') || r.url.includes('/api/boot'));
      assert.deepEqual(revisitApiGets, [], `expected 0 HTTP GETs on fresh revisit, got ${JSON.stringify(revisitApiGets)}`);

      // 3. Server mutation emits real `domain_rev` SSE frame -> 1 conditional GET (`If-None-Match: W/"tasks:..."`) -> next read 0 HTTP.
      const domainRevBefore = sseEvents.filter((e) => e.name === 'domain_rev').length;
      const mutRes = await fetch(`${baseUrl}/api/tasks`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ title: 'M1.2 live SSE task', status: 'in_progress', priority: 1 }),
      });
      assert.equal(mutRes.ok, true, `mutation POST /api/tasks failed: ${mutRes.status}`);
      const dl = Date.now() + 10_000;
      while (Date.now() < dl && sseEvents.filter((e) => e.name === 'domain_rev').length <= domainRevBefore) {
        await new Promise((r) => setTimeout(r, 25));
      }
      assert.ok(sseEvents.filter((e) => e.name === 'domain_rev').length > domainRevBefore, 'expected real SSE domain_rev frame');
      const liveFetchTitles = await evalAsync<string[]>(`
        const t = await (await window.__impWorkbench.client.fetch('/api/tasks?include_archived=false&include_proposals=true&limit=500&view=all')).json();
        return Array.isArray(t?.tasks) ? t.tasks.map((x) => String(x?.title ?? '')) : [];
      `);
      assert.ok(liveFetchTitles.includes('M1.2 live SSE task'), `expected fresh task after domain_rev, got ${JSON.stringify(liveFetchTitles)}`);
      const condTaskGets = net.slice(beforeRevisit).filter((r) => r.url.includes('/api/tasks'));
      assert.ok(condTaskGets.length >= 1 && condTaskGets.every((r) => r.inm.startsWith('W/"tasks:')), `expected conditional If-None-Match W/"tasks:...", got ${JSON.stringify(condTaskGets)}`);
      const afterMut = net.length;
      const postMutCount = await evalAsync<number>(`
        const t = await (await window.__impWorkbench.client.fetch('/api/tasks?include_archived=false&include_proposals=true&limit=500&view=all')).json();
        return Array.isArray(t?.tasks) ? t.tasks.length : 0;
      `);
      assert.equal(postMutCount, 2);
      assert.deepEqual(net.slice(afterMut).filter((r) => r.url.includes('/api/tasks')), [], 'post-refresh read at matching rev must be 0 HTTP');

      // 4. Flush P2 L2 checkpoint -> verify `imp-ui-v2` + live L3 SW (`shell.html` cached, never dynamic `/`) -> warm reload hits `/api/boot` 304!
      const preReload = await evalAsync<{ idbName: string; hasRcSettings: boolean; hasRcTasks: boolean; swCaches: string[]; swHasRootHtml: boolean; swHasShellHtml: boolean; swAssetCount: number }>(`
        await window.__impWorkbench.readCache.flushIdle();
        const dbs = (await indexedDB.databases()).map((d) => d.name ?? '');
        const idbName = dbs.find((n) => n === 'imp-ui-v2' || n.startsWith('imp-ui-v2:')) ?? '';
        const oc = window.__impWorkbench.offlineCache;
        const hasRcSettings = Boolean(await oc.getPage('rc:v1:/api/settings?view=values'));
        const hasRcTasks = Boolean(await oc.getPage('rc:v1:/api/tasks?include_archived=false&include_proposals=true&limit=500&view=all'));
        let swCaches = [];
        let swHasRootHtml = false;
        let swHasShellHtml = false;
        let swAssetCount = 0;
        for (let i = 0; i < 120; i++) {
          swCaches = (await caches.keys()).filter((k) => k.startsWith('imp-sw-v2:'));
          swHasRootHtml = false;
          swHasShellHtml = false;
          swAssetCount = 0;
          for (const k of swCaches) {
            const c = await caches.open(k);
            if (await c.match(location.origin + '/')) swHasRootHtml = true;
            if (await c.match(location.origin + '/shell.html')) swHasShellHtml = true;
            swAssetCount += (await c.keys()).filter((q) => q.url.includes('/assets/') || q.url.includes('/plugin-assets/')).length;
          }
          if (swCaches.length > 0 && swHasShellHtml && swAssetCount >= 4) break;
          await new Promise((r) => setTimeout(r, 50));
        }
        return { idbName, hasRcSettings, hasRcTasks, swCaches, swHasRootHtml, swHasShellHtml, swAssetCount };
      `);
      assert.ok(preReload.idbName.startsWith('imp-ui-v2'), `expected imp-ui-v2 IndexedDB, got ${JSON.stringify(preReload)}`);
      assert.equal(preReload.hasRcSettings, true, `expected rc:v1:/api/settings?view=values in imp-ui-v2, got ${JSON.stringify(preReload)}`);
      assert.equal(preReload.hasRcTasks, true, `expected rc:v1:/api/tasks?... in imp-ui-v2, got ${JSON.stringify(preReload)}`);
      assert.ok(preReload.swCaches.length >= 1 && preReload.swAssetCount >= 4, `expected live L3 imp-sw-v2 immutable assets, got ${JSON.stringify(preReload)}`);
      assert.equal(preReload.swHasShellHtml, true, 'when hot_reload_watching is off, L3 SW caches auth-fenced /shell.html');
      assert.equal(preReload.swHasRootHtml, false, 'L3 SW never caches dynamic / route HTML directly');

      // First reload after POST /api/tasks: sends conditional If-None-Match W/"boot:..." -> 200 (tasks rev advanced),
      // persists refreshed boot ETag, and still serves unchanged /api/settings?view=values from L2 imp-ui-v2 in 0 HTTP!
      const beforeReload1 = net.length;
      await cdp.send('Page.navigate', { url: `${baseUrl}/?view=tasks` });
      await waitFor(
        `window.__impWorkbench?.pluginsSettled.peek() && window.__impWorkbench?.settingsSnapshot.peek() && document.body.textContent?.includes('M1.2 live SSE task')`,
        'post-mutation warm reload',
      );
      await evalAsync<void>(`await window.__impWorkbench.readCache.flushIdle();`);
      const r1Net = net.slice(beforeReload1);
      const r1Boots = r1Net.filter((r) => r.url.includes('/api/boot'));
      assert.equal(r1Boots.length, 1);
      assert.ok(r1Boots[0]!.inm.startsWith('W/"boot:'), `expected If-None-Match W/"boot:..." on reload #1, got ${JSON.stringify(r1Boots[0])}`);
      assert.equal(r1Boots[0]!.status, 200, 'post-mutation /api/boot refreshes changed rev vector');
      const r1Settings = r1Net.filter((r) => r.url.includes('/api/settings'));
      assert.ok(r1Settings.every((r) => r.status === 304 && r.inm.startsWith('W/"settings:')), `expected 0 or 304-only /api/settings on reload #1, got ${JSON.stringify(r1Settings)}`);

      // Second reload with zero mutations: /api/boot returns O(1) pre-query 304 Not Modified + zero 200 payload GETs on tasks/settings + 0 HTTP once SSE live!
      const beforeReload = net.length;
      await cdp.send('Page.navigate', { url: `${baseUrl}/?view=tasks` });
      await waitFor(
        `window.__impWorkbench?.pluginsSettled.peek() && window.__impWorkbench?.settingsSnapshot.peek() && document.body.textContent?.includes('M1.2 live SSE task')`,
        'warm reload tasks + settings from L2 + /api/boot 304',
      );
      await waitFor(
        `window.__impWorkbench?.inspect().readCache?.sseConnected && window.__impWorkbench?.inspect().readCache?.revConfirmed`,
        'warm reload SSE live',
      );
      const warmNet = net.slice(beforeReload);
      const warmBoots = warmNet.filter((r) => r.url.includes('/api/boot'));
      const warmTasks = warmNet.filter((r) => r.url.includes('/api/tasks'));
      const warmSettings = warmNet.filter((r) => r.url.includes('/api/settings'));
      assert.equal(warmBoots.length, 1, `expected 1 warm /api/boot GET, got ${JSON.stringify(warmBoots)}`);
      assert.ok(warmBoots[0]!.inm.startsWith('W/"boot:'), `expected If-None-Match W/"boot:..." on warm /api/boot, got ${JSON.stringify(warmBoots[0])}`);
      assert.equal(warmBoots[0]!.status, 304, `expected 304 Not Modified on unchanged warm /api/boot, got ${JSON.stringify(warmBoots[0])}`);
      assert.ok(warmTasks.every((r) => r.status === 304 && r.inm.startsWith('W/"tasks:')), `expected 0 or 304-only /api/tasks on warm reload, got ${JSON.stringify(warmTasks)}`);
      assert.ok(warmSettings.every((r) => r.status === 304 && r.inm.startsWith('W/"settings:')), `expected 0 or 304-only /api/settings on warm reload, got ${JSON.stringify(warmSettings)}`);
      // Once warm `/api/boot` 304 + SSE `hello` settle, reading an untouched L2-persisted key issues 0 HTTP requests!
      const beforeWarmL2 = net.length;
      const warmL2Settings = await evalAsync<boolean>(`
        const s = await (await window.__impWorkbench.client.fetch('/api/settings?view=values')).json();
        const t = await (await window.__impWorkbench.client.fetch('/api/tasks')).json();
        return Boolean(s?.values) && Array.isArray(t?.tasks) && t.tasks.length === 2;
      `);
      assert.equal(warmL2Settings, true);
      assert.deepEqual(
        net.slice(beforeWarmL2).filter((r) => r.url.includes('/api/settings') || r.url.includes('/api/tasks') || r.url.includes('/api/boot')),
        [],
        'post-304 warm L2/L1 reads must issue 0 HTTP requests',
      );
      assert.deepEqual(pageErrors, [], `expected 0 runtime errors, got ${JSON.stringify(pageErrors)}`);
    } finally {
      try { rawWs?.close(); } catch { /* ignore */ }
      if (chrome) {
        chrome.kill('SIGKILL');
        await new Promise<void>((r) => { chrome!.once('exit', () => r()); setTimeout(r, 2_000); });
      }
      srv.kill('SIGKILL');
      await new Promise<void>((r) => { srv.once('exit', () => r()); setTimeout(r, 2_000); });
      try { rmSync(profileDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 }); } catch { /* ignore */ }
      try { rmSync(srvTmp, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 }); } catch { /* ignore */ }
    }
  });

  it('10. R1 regressions: truncated /api/boot seeds, subpath baseUrl, restart/bootId/hello-gap/TOCTOU, thread viewerDomains & mutation fences, SW setMode/blockedHr, and principal-switch re-coherence', async () => {
    const uid = '01950000-0000-7000-8000-00000000a101';
    const vs = 'u_1122334455667788';
    const vh = '1122334455667788';

    const mkL2 = (instanceId: string, factory = createMemIdb().factory) =>
      oc.createOfflineCache({ idb: idbMod.createIdbStorage({ instanceId, principalHash: 'ph-r1', storeId: 'default', indexedDB: factory }) });

    // [P1-1] Budget-truncated /api/boot active_seed (tasks/inbox/chat/waiting/models) never poisons L1 or L2.
    {
      let hits = 0;
      const l2 = mkL2('p1-1');
      const rc = oc.createReadCache({
        l2,
        transport: async (url) => {
          hits++;
          const u = new URL(url, 'http://imp.local');
          if (u.pathname === '/api/tasks') {
            return jsonRes({ tasks: [{ id: 't1' }, { id: 't2' }, { id: 't3' }] }, makeWeakEtag('tasks', uid, vs, 2, 0, u.search));
          }
          if (u.pathname === '/api/channels') {
            return jsonRes({ channels: [{ id: 'main' }, { id: 'dev' }, { id: 'ops' }] }, makeWeakEtag('channels', uid, vs, 3, 0));
          }
          if (u.pathname === '/api/feed') {
            return jsonRes({ posts: [{ id: 'p1' }, { id: 'p2' }], channels: [{ id: 'main' }, { id: 'dev' }, { id: 'ops' }] }, makeWeakEtag('feed:main', uid, vs, 4, 0, u.search));
          }
          if (u.pathname === '/api/waiting') {
            return jsonRes({ items: [{ id: 'w1' }, { id: 'w2' }] }, makeWeakEtag('waiting', uid, vs, 1, 0));
          }
          throw new Error(`unexpected ${url}`);
        },
      });
      rc.noteSseConnected();
      rc.applyBootPayload({
        store_id: 'default', store_uid: uid, schema_version: 5, as_of_seq: 10,
        domain_revs: { tasks: 2, channels: 3, 'feed:main': 4, waiting: 1, plugins: 0, settings: 0 },
        viewer_revs: {},
        active_seed: { view: 'tasks', seed_truncated: true, tasks: { tasks: [{ id: 't1' }], truncated: true } },
      }, { etag: makeWeakEtag('boot', uid, vs, 10, 0, 'tasks') });
      await rc.flushIdle();
      assert.equal(rc.peek('/api/tasks'), null);
      assert.equal(rc.peek('/api/tasks?limit=40'), null);
      assert.equal(await l2.getPage('rc:v1:/api/tasks'), null);
      const fullTasks = await (await rc.request('/api/tasks')).json() as { tasks: unknown[] };
      const limTasks = await (await rc.request('/api/tasks?limit=40')).json() as { tasks: unknown[] };
      assert.equal(fullTasks.tasks.length, 3);
      assert.equal(limTasks.tasks.length, 3);
      assert.equal(hits, 2);
      // Domain revs ARE still committed, so post-fetch revisit is 0 HTTP.
      await rc.request('/api/tasks');
      assert.equal(hits, 2);

      // Truncated chat channels/feed and truncated rDR waiting view (even if only sub.truncated is set).
      rc.applyBootPayload({
        store_id: 'default', store_uid: uid, schema_version: 5, as_of_seq: 10,
        domain_revs: { tasks: 2, channels: 3, 'feed:main': 4, waiting: 1, plugins: 0, settings: 0 },
        viewer_revs: {},
        active_seed: { view: 'chat', channel: 'main', seed_truncated: true, channels: [{ id: 'main' }], feed: { posts: [{ id: 'p1' }], has_more: false } },
      }, { etag: makeWeakEtag('boot', uid, vs, 10, 0, 'chat') });
      assert.equal(((await (await rc.request('/api/channels')).json()) as { channels: unknown[] }).channels.length, 3);
      assert.equal(((await (await rc.request('/api/feed?channel=main&limit=25')).json()) as { posts: unknown[] }).posts.length, 2);
      assert.equal(hits, 4);

      rc.applyBootPayload({
        store_id: 'default', store_uid: uid, schema_version: 5, as_of_seq: 10,
        domain_revs: { tasks: 2, channels: 3, 'feed:main': 4, waiting: 1, plugins: 0, settings: 0 },
        viewer_revs: {},
        active_seed: { view: 'waiting', waiting: { items: [{ id: 'w1' }], truncated: true } },
      }, { etag: makeWeakEtag('boot', uid, vs, 10, 0, 'waiting') });
      assert.equal(((await (await rc.request('/api/waiting')).json()) as { items: unknown[] }).items.length, 2);
      assert.equal(hits, 5);
      rc.dispose();
      l2.dispose();
    }

    // [P1-2] Non-empty baseUrl subpath (createImpClient + wrapImpClientWithReadCache + raw transport) never double-prefixes or bypasses.
    {
      const seen: string[] = [];
      let taskRev = 1;
      const rawFetch: typeof fetch = async (input) => {
        const rawUrl = input instanceof Request ? input.url : String(input);
        seen.push(rawUrl);
        assert.equal(rawUrl.includes('/sub/sub/'), false, `double-prefixed URL: ${rawUrl}`);
        const u = new URL(rawUrl, 'http://imp.local');
        assert.equal(u.pathname.startsWith('/sub/api/'), true, `missing /sub prefix: ${rawUrl}`);
        if (u.pathname === '/sub/api/boot') {
          return jsonRes({
            store_id: 'default', store_uid: uid, schema_version: 5, as_of_seq: 5,
            domain_revs: { tasks: taskRev, plugins: 0, settings: 0 }, viewer_revs: {},
          }, makeWeakEtag('boot', uid, vs, taskRev, 0));
        }
        if (u.pathname === '/sub/api/tasks' && taskRev >= 1) {
          return jsonRes({ tasks: [{ id: `t-${taskRev}` }] }, makeWeakEtag('tasks', uid, vs, taskRev, 0));
        }
        return jsonRes({ ok: true });
      };
      const raw = createImpClient({ baseUrl: '/sub', fetch: rawFetch, readCoalescer: false });
      const rc = oc.createReadCache({ client: raw, baseUrl: '/sub', baseOrigin: 'http://imp.local' });
      const wrapped = oc.wrapImpClientWithReadCache(raw, rc);
      rc.noteSseConnected();
      const boot = await rc.fetchBoot({ view: 'tasks' });
      assert.equal(boot.ok, true);
      assert.equal(seen[0], '/sub/api/boot?view=tasks');
      const d1 = await wrapped.json<{ tasks: Array<{ id: string }> }>('/api/tasks');
      assert.deepEqual(d1.tasks, [{ id: 't-1' }]);
      assert.equal(seen.length, 2);
      // Both wrapped.json('/api/tasks') and wrapped.fetch('/sub/api/tasks') and absolute URL hit L1 at 0 HTTP.
      assert.deepEqual((await wrapped.json<{ tasks: Array<{ id: string }> }>('/api/tasks')).tasks, [{ id: 't-1' }]);
      assert.deepEqual(((await (await wrapped.fetch('/sub/api/tasks')).json()) as { tasks: Array<{ id: string }> }).tasks, [{ id: 't-1' }]);
      assert.deepEqual(((await (await wrapped.fetch('http://imp.local/sub/api/tasks')).json()) as { tasks: Array<{ id: string }> }).tasks, [{ id: 't-1' }]);
      assert.equal(seen.length, 2);
      // Mutations under both /api/tasks and /sub/api/tasks send /sub/api/tasks once and dirty tasks.
      taskRev = 2;
      await wrapped.fetch('/sub/api/tasks', { method: 'POST', body: '{}' });
      assert.equal(seen.at(-1), '/sub/api/tasks');
      assert.deepEqual((await wrapped.json<{ tasks: Array<{ id: string }> }>('/api/tasks')).tasks, [{ id: 't-2' }]);
      assert.equal(seen.length, 4);
      rc.dispose();

      // Raw transport with baseUrl: '/sub' still sends /sub/api/...
      const tSeen: string[] = [];
      const rcT = oc.createReadCache({
        baseUrl: '/sub', baseOrigin: 'http://imp.local',
        transport: async (u) => {
          tSeen.push(u);
          return u.startsWith('/sub/api/boot')
            ? jsonRes({ store_id: 'default', store_uid: uid, schema_version: 5, as_of_seq: 1, domain_revs: { tasks: 1, plugins: 0, settings: 0 }, viewer_revs: {} }, makeWeakEtag('boot', uid, vs, 1, 0))
            : jsonRes({ tasks: [{ id: 'tr' }] }, makeWeakEtag('tasks', uid, vs, 1, 0));
        },
      });
      rcT.noteSseConnected();
      await rcT.fetchBoot({ view: 'none' });
      await rcT.request('/api/tasks');
      await rcT.request('/sub/api/tasks');
      assert.deepEqual(tSeen, ['/sub/api/boot?view=none', '/sub/api/tasks']);
      rcT.dispose();

      // Even basePath: '/api' (/api/api/tasks) normalizes without stripping '/api/tasks' into '/tasks'.
      assert.equal(oc.classifyReadRoute('/api/tasks', { basePath: '/api' })?.canonicalUrl, '/api/tasks');
      assert.equal(oc.classifyReadRoute('/api/api/tasks', { basePath: '/api' })?.canonicalUrl, '/api/tasks');
    }

    // [P1-3.1] Server restart (same store_uid): rollback AND rs >= e.rs + bootId rotation across L1 & L2 omit stale If-None-Match.
    {
      const idb = createMemIdb().factory;
      let era = 'pre';
      const inms: Array<string | null> = [];
      const mkTransport = () => async (url: string, init?: RequestInit) => {
        const inm = new Headers(init?.headers).get('if-none-match');
        inms.push(inm);
        const u = new URL(url, 'http://imp.local');
        // Deliberately reuse identical colliding ETag across eras to prove stale If-None-Match is suppressed.
        const taskEt = makeWeakEtag('tasks', uid, vs, 1, 0);
        if (u.pathname === '/api/boot') {
          const revs = era === 'pre'
            ? { tasks: 1, agents: 2, plugins: 0, settings: 0 }
            : era === 'rollback'
              ? { tasks: 1, agents: 0, plugins: 0, settings: 0 }
              : { tasks: 1, channels: 2, 'feed:main': 2, plugins: 0, settings: 0 };
          const et = makeWeakEtag('boot', uid, vs, 1, 0);
          if (weakMatch(inm, et)) return notModifiedRes(et);
          return jsonRes({ store_id: 'default', store_uid: uid, schema_version: 5, as_of_seq: 12, domain_revs: revs, viewer_revs: {} }, et);
        }
        if (weakMatch(inm, taskEt)) return notModifiedRes(taskEt);
        return jsonRes({ tasks: [{ id: `task-${era}` }] }, taskEt);
      };
      const l2a = mkL2('p1-3', idb);
      const rca = oc.createReadCache({ l2: l2a, transport: mkTransport() });
      rca.noteSseConnected('default', { headSeq: 12, bootId: 'boot-1' });
      await rca.fetchBoot({ view: 'none' });
      assert.deepEqual(((await (await rca.request('/api/tasks')).json()) as { tasks: Array<{ id: string }> }).tasks, [{ id: 'task-pre' }]);
      await rca.flushIdle();

      // Same-session rollback ({ tasks:1, agents:2 } -> { tasks:1, agents:0 }) invalidates L1 and strips If-None-Match.
      era = 'rollback';
      inms.length = 0;
      rca.applyBootPayload({
        store_id: 'default', store_uid: uid, schema_version: 5, as_of_seq: 13,
        domain_revs: { tasks: 1, agents: 0, plugins: 0, settings: 0 }, viewer_revs: {},
      }, { etag: makeWeakEtag('boot', uid, vs, 1, 0) });
      assert.deepEqual(((await (await rca.request('/api/tasks')).json()) as { tasks: Array<{ id: string }> }).tasks, [{ id: 'task-rollback' }]);
      assert.deepEqual(inms, [null]);
      // Revisit after confirming post-restart entry is 0 HTTP again.
      await rca.request('/api/tasks');
      assert.equal(inms.length, 1);

      // Same-session rs >= e.rs ({ tasks:1, channels:2, feed:main:2 }, sum 5 > 1) caught by hello.bootId rotation.
      era = 'boot2';
      inms.length = 0;
      assert.equal(rca.noteSseConnected('default', { headSeq: 15, bootId: 'boot-2' }), true);
      await rca.handleSseReconnect({ view: 'none' });
      assert.deepEqual(((await (await rca.request('/api/tasks')).json()) as { tasks: Array<{ id: string }> }).tasks, [{ id: 'task-boot2' }]);
      assert.deepEqual(inms, [null, null]);
      await rca.flushIdle();
      rca.dispose();
      l2a.dispose();

      // Warm reload from L2 after another restart (boot-3) with rs >= e.rs & colliding ETag never false-304s.
      era = 'boot3';
      inms.length = 0;
      const l2b = mkL2('p1-3', idb);
      const rcb = oc.createReadCache({ l2: l2b, transport: mkTransport() });
      rcb.noteSseConnected('default', { headSeq: 16, bootId: 'boot-3' });
      await rcb.fetchBoot({ view: 'none' });
      assert.deepEqual(((await (await rcb.request('/api/tasks')).json()) as { tasks: Array<{ id: string }> }).tasks, [{ id: 'task-boot3' }]);
      assert.deepEqual(inms, [null, null]);
      rcb.dispose();
      l2b.dispose();
    }

    // [P1-3.2] Cold-boot [fetchBoot(N), SSE hello(N+1)] gap in both arrival orders + [P1-3.3] mid-flight extraDomains & viewerDomains TOCTOU.
    {
      let seq = 10;
      let taskRev = 1;
      let hits = 0;
      const rc = oc.createReadCache({
        transport: async (url) => {
          hits++;
          const u = new URL(url, 'http://imp.local');
          if (u.pathname === '/api/boot') {
            return jsonRes({
              store_id: 'default', store_uid: uid, schema_version: 5, as_of_seq: seq,
              domain_revs: { tasks: taskRev, inbox: 4, waiting: 0, flywheel: 0, channels: 1, 'feed:main': 1, plugins: 0, settings: 0 },
              viewer_revs: { 'feed:main': 0, channels: 2 },
              ...(u.searchParams.get('view') === 'tasks' ? { active_seed: { view: 'tasks', tasks: { tasks: [{ id: `t-${taskRev}` }], has_more: false } } } : {}),
            }, makeWeakEtag('boot', uid, vs, taskRev, 2, String(seq)));
          }
          if (u.pathname === '/api/tasks') {
            return jsonRes({ tasks: [{ id: `t-${taskRev}` }] }, makeWeakEtag('tasks', uid, vs, taskRev, 0));
          }
          throw new Error(`unexpected ${url}`);
        },
      });
      // Order A: fetchBoot(10) commits, then write bumps (seq=11, taskRev=2), then hello(headSeq=11) arrives.
      await rc.fetchBoot({ view: 'tasks' });
      seq = 11; taskRev = 2;
      assert.equal(rc.noteSseConnected('default', { headSeq: 11, bootId: 'b1' }), true);
      assert.equal(rc.stats().revConfirmed, false);
      assert.equal(rc.peek('/api/tasks')?.fresh, false);
      await rc.handleSseReconnect({ view: 'none' });
      assert.equal(rc.stats().revConfirmed, true);
      assert.deepEqual(((await (await rc.request('/api/tasks')).json()) as { tasks: Array<{ id: string }> }).tasks, [{ id: 't-2' }]);
      const afterCatchup = hits;
      await rc.request('/api/tasks');
      assert.equal(hits, afterCatchup);
      rc.dispose();

      // Order B: hello(headSeq=11) arrives before stale fetchBoot(as_of_seq=10) commits.
      const rcB = oc.createReadCache({ transport: async () => jsonRes({ tasks: [{ id: 't-fresh' }] }, makeWeakEtag('tasks', uid, vs, 2, 0)) });
      rcB.noteSseConnected('default', { headSeq: 11, bootId: 'b1' });
      rcB.applyBootPayload({
        store_id: 'default', store_uid: uid, schema_version: 5, as_of_seq: 10,
        domain_revs: { tasks: 1, plugins: 0, settings: 0 }, viewer_revs: {},
        active_seed: { view: 'tasks', tasks: { tasks: [{ id: 't-stale' }], has_more: false } },
      }, { etag: makeWeakEtag('boot', uid, vs, 1, 0) });
      assert.equal(rcB.stats().revConfirmed, false);
      assert.deepEqual(((await (await rcB.request('/api/tasks')).json()) as { tasks: Array<{ id: string }> }).tasks, [{ id: 't-fresh' }]);
      rcB.dispose();

      // [P1-3.3] Mid-flight extraDomains (inbox 4->5 on /api/tasks/summary) and viewerDomains (channels 2->3 on /api/feed) TOCTOU.
      let inboxRev = 4;
      let chVrev = 2;
      let releaseSum!: () => void;
      let releaseFeed!: () => void;
      let firstSum = true;
      let firstFeed = true;
      let netCalls = 0;
      const rcT = oc.createReadCache({
        transport: async (url) => {
          netCalls++;
          const u = new URL(url, 'http://imp.local');
          if (u.pathname === '/api/tasks/summary') {
            const snapInbox = inboxRev;
            if (firstSum) { firstSum = false; await new Promise<void>((r) => { releaseSum = r; }); }
            return jsonRes({ inbox: snapInbox }, makeWeakEtag('tasks', uid, vs, 2, 0, `inbox=${snapInbox}`));
          }
          const snapV = chVrev;
          if (firstFeed) { firstFeed = false; await new Promise<void>((r) => { releaseFeed = r; }); }
          return jsonRes({ unreadRev: snapV }, makeWeakEtag('feed:main', uid, vs, 1, snapV, `v=${snapV}`));
        },
      });
      rcT.noteSseConnected();
      rcT.applyBootPayload({
        store_id: 'default', store_uid: uid, schema_version: 5, as_of_seq: 20,
        domain_revs: { tasks: 2, inbox: 4, waiting: 0, flywheel: 0, channels: 1, 'feed:main': 1, plugins: 0, settings: 0 },
        viewer_revs: { 'feed:main': 0, channels: 2 },
      }, { etag: makeWeakEtag('boot', uid, vs, 2, 2) });
      const sumP = rcT.request('/api/tasks/summary');
      await sleep(0);
      inboxRev = 5;
      rcT.applyDomainRevEvent({ storeId: 'default', storeUid: uid, asOfSeq: 21, revs: { inbox: 5 } });
      releaseSum();
      assert.equal(((await (await sumP).json()) as { inbox: number }).inbox, 4);
      assert.equal(rcT.peek('/api/tasks/summary')?.fresh, false);
      assert.equal(((await (await rcT.request('/api/tasks/summary')).json()) as { inbox: number }).inbox, 5);
      await rcT.request('/api/tasks/summary');
      assert.equal(netCalls, 2);

      const feedP = rcT.request('/api/feed?channel=main');
      await sleep(0);
      chVrev = 3;
      rcT.applyDomainRevEvent({ storeId: 'default', storeUid: uid, asOfSeq: 22, viewer: vh, viewerRevs: { channels: 3 } });
      releaseFeed();
      assert.equal(((await (await feedP).json()) as { unreadRev: number }).unreadRev, 2);
      assert.equal(rcT.peek('/api/feed?channel=main')?.fresh, false);
      assert.equal(((await (await rcT.request('/api/feed?channel=main')).json()) as { unreadRev: number }).unreadRev, 3);
      await rcT.request('/api/feed?channel=main');
      assert.equal(netCalls, 4);
      rcT.dispose();
    }

    // [P1-4] Thread/cursor feed 0-HTTP revisits when viewer_revs.channels > 0 + anonymous/untrusted feed head + all 4 mutation fences.
    {
      let net = 0;
      let phase = 'old';
      let tasksVal = 'old';
      let settingsVal = 'old';
      const rc = oc.createReadCache({
        transport: async (url, init) => {
          net++;
          const m = (init?.method ?? 'GET').toUpperCase();
          if (m !== 'GET') return jsonRes({ ok: true });
          const u = new URL(url, 'http://imp.local');
          if (u.pathname === '/api/feed' && u.searchParams.get('thread_root_id') === 'r1') {
            return jsonRes({ phase }, makeWeakEtag('thread:r1', uid, vs, 1, 0, phase));
          }
          if (u.pathname === '/api/feed' && u.searchParams.get('before_ts')) {
            return jsonRes({ page: 1 }, makeWeakEtag('feed:main', uid, vs, 1, 0, 'bts=99'));
          }
          if (u.pathname === '/api/feed') {
            // viewer.is_none()/untrusted feed head omits channels from viewer_rev (vrev = 0).
            return jsonRes({ head: true }, makeWeakEtag('feed:main', uid, vs, 1, 0, 'rm=0'));
          }
          if (u.pathname === '/api/tasks') {
            return jsonRes({ val: tasksVal }, makeWeakEtag('tasks', uid, vs, 1, 0, tasksVal));
          }
          if (u.pathname === '/api/settings') {
            return jsonRes({ val: settingsVal }, makeWeakEtag('settings', uid, vs, 1, 0, settingsVal));
          }
          return jsonRes({ ok: true });
        },
      });
      rc.noteSseConnected();
      rc.applyBootPayload({
        store_id: 'default', store_uid: uid, schema_version: 5, as_of_seq: 30,
        domain_revs: { tasks: 1, settings: 1, channels: 1, 'feed:main': 1, 'feed:other': 1, 'thread:r1': 1, plugins: 0 },
        viewer_revs: { channels: 4, tasks: 0, settings: 0 },
      }, { etag: makeWeakEtag('boot', uid, vs, 1, 4) });

      // (1) Thread, cursor, and rm=0 head all revisit at 0 HTTP despite viewer_revs.channels === 4.
      await rc.request('/api/feed?thread_root_id=r1');
      await rc.request('/api/feed?channel=main&before_ts=99');
      await rc.request('/api/feed?channel=main');
      await rc.request('/api/tasks');
      await rc.request('/api/settings');
      assert.equal(net, 5);
      await rc.request('/api/feed?thread_root_id=r1');
      await rc.request('/api/feed?thread_root_id=r1');
      await rc.request('/api/feed?channel=main&before_ts=99');
      await rc.request('/api/feed?channel=main');
      assert.equal(net, 5, 'thread, cursor, and rm=0 head revisits must be 0 HTTP');

      // (2.i) POST /api/tasks/t1/decide dirties thread:r1 (even after unrelated feed:other SSE frame), leaving /api/settings at 0 HTTP.
      phase = 'decided';
      await rc.request('/api/tasks/t1/decide', { method: 'POST', body: '{}' });
      rc.applyDomainRevEvent({ storeId: 'default', storeUid: uid, asOfSeq: 31, revs: { 'feed:other': 2 } });
      const beforeDecideCheck = net;
      await rc.request('/api/settings');
      assert.equal(net, beforeDecideCheck, 'settings stays 0 HTTP after task decide');
      assert.equal(((await (await rc.request('/api/feed?thread_root_id=r1')).json()) as { phase: string }).phase, 'decided');
      assert.equal(net, beforeDecideCheck + 1);

      // (2.ii) POST /api/feedback & plugins/widgets/*/action & views/action are NOT exempt; (2.iv) unrelated SSE delta does not clear '*'.
      for (const [mutUrl, nextVal] of [
        ['/api/feedback', 'after-fb'],
        ['/api/plugins/widgets/demo/action', 'after-widget'],
        ['/api/views/action', 'after-view'],
        ['/api/node', 'after-node'],
      ] as const) {
        tasksVal = nextVal;
        await rc.request(mutUrl, { method: 'POST', body: '{}' });
        rc.applyDomainRevEvent({ storeId: 'default', storeUid: uid, asOfSeq: 32, revs: { 'feed:other': net + 10 } });
        assert.equal(((await (await rc.request('/api/tasks')).json()) as { val: string }).val, nextVal, `${mutUrl} must fence /api/tasks`);
        const n0 = net;
        await rc.request('/api/tasks');
        assert.equal(net, n0, `confirmed /api/tasks after ${mutUrl} returns to 0 HTTP`);
      }

      // Prime thread:r1 after '*' fence, then verify (2.iii) POST /api/commit ui_read_markers (both Rust-tagged TablePut & flat)
      // scopes tasks & settings/prefs accurately without touching unrelated threads.
      await rc.request('/api/feed?thread_root_id=r1');
      tasksVal = 'rm-tasks';
      settingsVal = 'rm-prefs';
      await rc.request('/api/commit', {
        method: 'POST',
        body: JSON.stringify({
          ops: [
            { TablePut: { table: 'ui_read_markers', pk: { Text: 'rm:5:alice:tasks' }, values: { scope: { Text: 'tasks' } } } },
            { table: 'ui_read_markers', pk: 'rm:5:alice:prefs:ui', value: { scope: 'prefs:ui' } },
          ],
        }),
      });
      const beforeRm = net;
      await rc.request('/api/feed?thread_root_id=r1');
      assert.equal(net, beforeRm, 'unrelated thread stays 0 HTTP on tasks/prefs read markers');
      assert.equal(((await (await rc.request('/api/tasks')).json()) as { val: string }).val, 'rm-tasks');
      assert.equal(((await (await rc.request('/api/settings')).json()) as { val: string }).val, 'rm-prefs');
      rc.dispose();
    }

    // [P2-1] registerServiceWorker updates mutable authScope/immutableOnly on setMode() and purges pre-existing shell on blockedHr.
    {
      const msgs: Array<Record<string, unknown>> = [];
      const worker = {
        state: 'activated',
        postMessage(msg: Record<string, unknown>, transfer?: Transferable[]) {
          msgs.push(msg);
          const port = transfer?.[0] as MessagePort | undefined;
          const t = String(msg['type'] ?? '');
          const ack = t === 'PRECACHE_VERSION' ? 'PRECACHE_ACK' : t === 'PURGE_AUTH' ? 'PURGE_AUTH_ACK' : `${t}_ACK`;
          port?.postMessage({ type: ack, ok: true });
        },
        addEventListener() {},
        removeEventListener() {},
      } as unknown as ServiceWorker;
      let unregistered = 0;
      const reg = {
        scope: 'http://imp.local/',
        active: worker, waiting: null, installing: null,
        unregister: async () => { unregistered++; return true; },
      } as unknown as ServiceWorkerRegistration;
      const swc = {
        controller: worker,
        register: async () => reg,
        getRegistrations: async () => [reg],
        addEventListener() {},
        removeEventListener() {},
      } as unknown as ServiceWorkerContainer;
      const h = await swMod.registerServiceWorker({
        serviceWorker: swc, caches: null, origin: 'http://imp.local', authScope: 'scope-alice', immutableOnly: false,
      });
      await h.setMode!({ authScope: 'scope-bob', immutableOnly: true });
      assert.equal(h.mode, 'immutable-only');
      msgs.length = 0;
      await h.precache('0123456789abcdef', ['/assets/0123456789abcdef/app.js'], '/');
      assert.equal(msgs[0]?.['authScope'], 'scope-bob');
      assert.equal(msgs[0]?.['immutableOnly'], true);
      assert.equal(msgs[0]?.['shellUrl'], null);
      h.dispose();

      // blockedHr strips pre-existing controller + unregisters + deletes cached shells.
      msgs.length = 0;
      const store = new Map<string, Set<string>>([[`${swMod.instanceCachePrefix()}v:0123456789abcdef`, new Set(['http://imp.local/'])]]);
      const fakeCaches = {
        keys: async () => [...store.keys()],
        delete: async (k: string) => store.delete(k),
      } as unknown as CacheStorage;
      const hrH = await swMod.registerServiceWorker({
        serviceWorker: swc, caches: fakeCaches, origin: 'http://imp.local', hotReload: true,
      });
      assert.equal(hrH.supported, false);
      assert.equal(hrH.mode, 'hot-reload');
      assert.equal(msgs.some((m) => m['type'] === 'SET_MODE' && m['hotReload'] === true && m['immutableOnly'] === true), true);
      assert.equal(msgs.some((m) => m['type'] === 'PURGE_AUTH'), true);
      assert.equal(store.size, 0);
      assert.equal(unregistered, 1);
    }

    // [P2-2] Principal switch purgeAuth() followed by live SSE re-note + handleSseReconnect restores 0-HTTP coherence for new principal.
    {
      let who = 'alice';
      let calls = 0;
      const l2 = mkL2('p2-2');
      const rc = oc.createReadCache({
        l2,
        transport: async (url) => {
          calls++;
          const v = who === 'alice' ? 'u_aaaaaaaaaaaaaaaa' : 'u_bbbbbbbbbbbbbbbb';
          return url.startsWith('/api/boot')
            ? jsonRes({ store_id: 'default', store_uid: uid, schema_version: 5, as_of_seq: 40, domain_revs: { tasks: 1, plugins: 0, settings: 0 }, viewer_revs: {} }, makeWeakEtag('boot', uid, v, 1, 0))
            : jsonRes({ owner: who }, makeWeakEtag('tasks', uid, v, 1, 0));
        },
      });
      rc.noteSseConnected('default', { headSeq: 40, bootId: 'boot-p' });
      await rc.fetchBoot({ view: 'none' });
      assert.equal(((await (await rc.request('/api/tasks')).json()) as { owner: string }).owner, 'alice');
      await rc.flushIdle();
      who = 'bob';
      await rc.purgeAuth();
      assert.equal(await l2.getPage('rc:v1:/api/tasks'), null);
      rc.noteSseConnected('default', { bootId: 'boot-p' });
      await rc.handleSseReconnect({ view: 'none' });
      assert.equal(rc.stats().revConfirmed, true);
      assert.equal(((await (await rc.request('/api/tasks')).json()) as { owner: string }).owner, 'bob');
      const c0 = calls;
      assert.equal(((await (await rc.request('/api/tasks')).json()) as { owner: string }).owner, 'bob');
      assert.equal(calls, c0, 'new principal regains 0-HTTP coherence after handleSseReconnect');
      rc.dispose();
      l2.dispose();
    }
  });

  it('11. Pillar 2 regressions: zero-drop 25-post has_more boot seed aliasing + cursor guard, and loadL2 before await bf.p (warm/slow/offline)', async () => {
    const uid = '01950000-0000-7000-8000-00000000b202';
    const vs = 'u_2233445566778899';
    const mkL2 = (instanceId: string, factory = createMemIdb().factory) =>
      oc.createOfflineCache({ idb: idbMod.createIdbStorage({ instanceId, principalHash: 'ph-p2', storeId: 'default', indexedDB: factory }) });
    const mkPosts = (n: number, start = 1) =>
      Array.from({ length: n }, (_, i) => ({ id: `m-${start + i}`, created_at: (start + i) * 1000, body: { text: `msg ${start + i}` } }));

    // (a) Cold boot with 25-post has_more:true + valid next_cursor aliases limit=25/default/50/75 with 0 serial /api/feed RTT.
    {
      const calls: string[] = [];
      let releaseBoot!: () => void;
      const bootGate = new Promise<void>((r) => { releaseBoot = r; });
      const l2 = mkL2('p2-seed');
      const rc = oc.createReadCache({
        l2,
        scheduleIdle: (cb) => { const id = setTimeout(cb, 0); return () => clearTimeout(id); },
        transport: async (url) => {
          calls.push(url);
          if (url.startsWith('/api/boot')) {
            await bootGate;
            return jsonRes({
              store_id: 'default', store_uid: uid, schema_version: 5, as_of_seq: 100,
              domain_revs: { channels: 1, 'feed:main': 2, plugins: 0, settings: 0 },
              viewer_revs: {},
              active_seed: {
                view: 'chat', channel: 'main', channels: [{ id: 'main' }],
                feed: { ok: true, channel: 'main', posts: mkPosts(25, 76), has_more: true, next_cursor: { before_ts: 76000, before_id: 'm-76' } },
              },
            }, makeWeakEtag('boot', uid, vs, 100, 0, 'chat'));
          }
          throw new Error(`unexpected serial fetch: ${url}`);
        },
      });
      rc.noteSseConnected('default', { bootId: 'b1' });
      const bp = rc.fetchBoot({ view: 'chat', channel: 'main' });
      const fp = rc.request('/api/feed?channel=main&limit=75');
      releaseBoot();
      const [, fr] = await Promise.all([bp, fp]);
      assert.equal(fr.headers.get('x-imp-read-cache'), 'l1');
      const body = await fr.json() as { posts: Array<{ id: string }>; has_more: boolean; next_cursor: { before_ts: number; before_id: string } };
      assert.equal(body.posts.length, 25);
      assert.equal(body.has_more, true);
      assert.deepEqual(body.next_cursor, { before_ts: 76000, before_id: 'm-76' });
      for (const q of ['', '&limit=25', '&limit=50', '&limit=75']) {
        const r = await rc.request(`/api/feed?channel=main${q}`);
        assert.equal(r.headers.get('x-imp-read-cache'), 'l1');
      }
      assert.deepEqual(calls, ['/api/boot?view=chat&channel=main']);
      rc.dispose();
      l2.dispose();
    }

    // (b) has_more:true with missing/invalid next_cursor or <25 posts never aliases limit=75.
    {
      const rc = oc.createReadCache({ transport: async () => jsonRes({ posts: [] }) });
      rc.noteSseConnected();
      rc.applyBootPayload({
        store_uid: uid, schema_version: 5, as_of_seq: 10,
        domain_revs: { channels: 1, 'feed:nocursor': 1, 'feed:short': 1, plugins: 0 },
        viewer_revs: {},
        active_seed: { view: 'chat', channel: 'nocursor', feed: { posts: mkPosts(25), has_more: true, next_cursor: { before_ts: 1000, before_id: '  ' } } },
      });
      assert.ok(rc.peek('/api/feed?channel=nocursor&limit=25'));
      assert.equal(rc.peek('/api/feed?channel=nocursor&limit=75'), null);
      rc.applyBootPayload({
        store_uid: uid, schema_version: 5, as_of_seq: 10,
        domain_revs: { channels: 1, 'feed:nocursor': 1, 'feed:short': 1, plugins: 0 },
        viewer_revs: {},
        active_seed: { view: 'chat', channel: 'short', feed: { posts: mkPosts(10), has_more: true, next_cursor: { before_ts: 1000, before_id: 'm-1' } } },
      });
      assert.equal(rc.peek('/api/feed?channel=short&limit=25'), null);
      assert.equal(rc.peek('/api/feed?channel=short&limit=75'), null);
      rc.dispose();
    }

    // (c) Warm L2 is checked BEFORE await bf.p: fresh L2, offline L2, and unconfirmed warm L2 never stall on slow /api/boot.
    {
      const l2 = mkL2('p2-l2-first');
      const chEtag = makeWeakEtag('channels', uid, vs, 3, 0, 'ch');
      const seedRc = oc.createReadCache({
        l2,
        scheduleIdle: (cb) => { const id = setTimeout(cb, 0); return () => clearTimeout(id); },
        transport: async (url) => url.startsWith('/api/boot')
          ? jsonRes({ store_uid: uid, schema_version: 5, as_of_seq: 20, domain_revs: { channels: 3, 'feed:main': 1, plugins: 0 }, viewer_revs: {} }, makeWeakEtag('boot', uid, vs, 20, 0, 'none'))
          : jsonRes({ channels: [{ id: 'main', label: 'cached-main' }] }, chEtag),
      });
      seedRc.noteSseConnected('default', { bootId: 'b-warm', headSeq: 20 });
      await seedRc.fetchBoot({ view: 'none' });
      await seedRc.request('/api/channels');
      await seedRc.flushIdle();
      seedRc.dispose();

      // (c1) Rev-confirmed warm L2 returns immediately (0 route HTTP) while a chat fetchBoot hangs.
      let releaseSlow1!: () => void;
      const calls1: string[] = [];
      const rc1 = oc.createReadCache({
        l2,
        transport: async (url) => {
          calls1.push(url);
          if (url.startsWith('/api/boot')) {
            await new Promise<void>((r) => { releaseSlow1 = r; });
            return jsonRes({ store_uid: uid, schema_version: 5, as_of_seq: 20, domain_revs: { channels: 3, 'feed:main': 1, plugins: 0 }, viewer_revs: {} }, makeWeakEtag('boot', uid, vs, 20, 0, 'chat'));
          }
          throw new Error(`unexpected route fetch: ${url}`);
        },
      });
      rc1.noteSseConnected('default', { bootId: 'b-warm', headSeq: 20 });
      rc1.applyBootPayload({ store_uid: uid, schema_version: 5, as_of_seq: 20, domain_revs: { channels: 3, 'feed:main': 1, plugins: 0 }, viewer_revs: {} }, { viewerScope: vs });
      const slowBoot1 = rc1.fetchBoot({ view: 'chat', channel: 'main' });
      const r1 = await rc1.request('/api/channels');
      assert.equal(r1.headers.get('x-imp-read-cache'), 'l2');
      assert.equal(((await r1.json()) as { channels: Array<{ label: string }> }).channels[0]?.label, 'cached-main');
      assert.equal(calls1.some((c) => c.startsWith('/api/channels')), false);
      releaseSlow1();
      await slowBoot1;
      rc1.dispose();

      // (c2) Offline warm L2 (unconfirmed b.ok=false) returns cached 'offline' immediately while /api/boot hangs.
      let releaseSlow2!: () => void;
      const rc2 = oc.createReadCache({
        l2,
        isOnline: () => false,
        transport: async (url) => {
          if (url.startsWith('/api/boot')) {
            await new Promise<void>((r) => { releaseSlow2 = r; });
            throw new TypeError('offline');
          }
          throw new Error(`offline L2 should not await route fetch during boot: ${url}`);
        },
      });
      const slowBoot2 = rc2.fetchBoot({ view: 'chat', channel: 'main' }).catch(() => null);
      const r2 = await rc2.request('/api/channels');
      assert.equal(r2.headers.get('x-imp-read-cache'), 'offline');
      assert.equal(((await r2.json()) as { channels: Array<{ label: string }> }).channels[0]?.label, 'cached-main');
      assert.equal(rc2.peek('/api/channels'), null, 'unverified offline L2 must not be promoted into L1');
      releaseSlow2();
      await slowBoot2;
      rc2.dispose();

      // (c3) Online unconfirmed warm L2: rc.read() paints L2 immediately and rc.request() sends conditional INM without awaiting bf.p.
      let releaseSlow3!: () => void;
      const seenInm: Array<string | null> = [];
      const rc3 = oc.createReadCache({
        l2,
        transport: async (url, init) => {
          if (url.startsWith('/api/boot')) {
            await new Promise<void>((r) => { releaseSlow3 = r; });
            return jsonRes({ store_uid: uid, schema_version: 5, as_of_seq: 20, domain_revs: { channels: 3, 'feed:main': 1, plugins: 0 }, viewer_revs: {} }, makeWeakEtag('boot', uid, vs, 20, 0, 'chat'));
          }
          seenInm.push(new Headers(init?.headers).get('if-none-match'));
          return notModifiedRes(chEtag);
        },
      });
      const slowBoot3 = rc3.fetchBoot({ view: 'chat', channel: 'main' });
      const swr = await rc3.read<{ channels: Array<{ label: string }> }>('/api/channels');
      assert.equal(swr.source, 'l2');
      assert.equal(swr.data.channels[0]?.label, 'cached-main');
      await swr.revalidating;
      assert.deepEqual(seenInm, [chEtag]);
      releaseSlow3();
      await slowBoot3;
      rc3.dispose();
      l2.dispose();
    }
  });

  it('12. Pillar 1 SW: throttles PRECACHE_VERSION to 1 concurrent fetch after settle, pauses on nav/API burst, wakes on purgeAuth, and revalidates preload ui_version', async () => {
    const origin = 'https://imp.example';
    const H1 = '1111111111111111';
    const H2 = '2222222222222222';
    const cs = createMemCacheStorage();
    let inFlight = 0;
    let peakInFlight = 0;
    const fetched: string[] = [];
    let releaseNav: (() => void) | null = null;
    let releaseFirst: (() => void) | null = null;
    const events: Array<{ type?: string; uiVersion?: string }> = [];
    const sw = swMod.createSwController({
      origin,
      instanceId: 'p1-throttle',
      caches: cs.caches,
      hotReload: true,
      precacheSettleMs: 60,
      precachePauseMs: 80,
      broadcast: (m) => events.push(m as { type?: string; uiVersion?: string }),
      fetch: async (input) => {
        const u = new URL(typeof input === 'string' ? input : input instanceof URL ? input.href : input.url, origin);
        if (u.pathname === '/slow-nav') {
          await new Promise<void>((r) => { releaseNav = r; });
          return new Response('<html>nav</html>', { status: 200, headers: { 'content-type': 'text/html' } });
        }
        inFlight++;
        peakInFlight = Math.max(peakInFlight, inFlight);
        fetched.push(u.pathname);
        try {
          if (u.pathname === '/shell.html' && releaseFirst === null) {
            await new Promise<void>((r) => { releaseFirst = r; });
          } else {
            await sleep(5);
          }
          if (u.pathname === '/shell.html') {
            return new Response('<html>shell-h1</html>', { status: 200, headers: { 'content-type': 'text/html', 'x-imp-ui-build-id': H1 } });
          }
          return new Response(`/* ${u.pathname} */`, {
            status: 200,
            headers: { 'content-type': 'text/javascript', 'cache-control': 'public, max-age=31536000, immutable' },
          });
        } finally {
          inFlight--;
        }
      },
    });

    const assets = Array.from({ length: 8 }, (_, i) => `/assets/${H1}/c${i}.js`);
    const t0 = performance.now();
    const p = sw.precache(H1, assets, '/shell.html');
    await sleep(25);
    assert.equal(fetched.length, 0, 'precache must wait for settle window before first network fetch');
    while (!releaseFirst && performance.now() - t0 < 2_000) await sleep(10);
    assert.ok(releaseFirst, 'first precache fetch started after settle');
    assert.equal(fetched.length, 1, 'only 1 precache fetch in flight');

    // Start an active navigation while the first fetch finishes: next precache item must stay paused.
    const navP = sw.handleFetch(Object.defineProperty(new Request(`${origin}/slow-nav`), 'mode', { value: 'navigate' }))!;
    (releaseFirst as () => void)();
    await sleep(120);
    assert.equal(fetched.length, 1, 'precache must pause while navigation is in flight');
    assert.ok(releaseNav);
    (releaseNav as () => void)();
    await navP;

    // An /api/* burst extends the pause while still bypassing SW (returns null).
    await sleep(40);
    assert.equal(sw.handleFetch(new Request(`${origin}/api/feed?channel=main`)), null);
    await sleep(40);
    assert.equal(fetched.length, 1, 'precache must stay paused during active /api/* burst');

    const ack = await p;
    assert.equal(ack.ok, true);
    assert.equal(peakInFlight, 1, 'PRECACHE_VERSION must never exceed 1 concurrent background fetch');
    assert.equal(fetched.length, 9);

    // navigationPreload reporting a newer x-imp-ui-build-id evicts stale H1 shell and broadcasts UPDATE_READY.
    let shellEvictedOnBroadcast: boolean | null = null;
    const origPush = events.push.bind(events);
    events.push = (...items) => {
      if (items.some((x) => x.type === 'UPDATE_READY' && x.uiVersion === H2)) {
        void cs.caches.open(swMod.versionCacheName(H1, 'p1-throttle')).then((c) => c.match(`${origin}/shell.html`)).then((m) => {
          shellEvictedOnBroadcast = !m;
        });
      }
      return origPush(...items);
    };
    const preloadH2 = Promise.resolve(new Response('<html>shell-h2</html>', {
      status: 200,
      headers: { 'content-type': 'text/html', 'x-imp-ui-build-id': H2 },
    }));
    const swrRes = await sw.handleFetch(Object.defineProperty(new Request(`${origin}/`), 'mode', { value: 'navigate' }), '', 't1', preloadH2)!;
    assert.equal(await swrRes.text(), '<html>shell-h1</html>');
    await sleep(30);
    assert.equal(shellEvictedOnBroadcast, true, 'stale shell must be evicted before UPDATE_READY');

    // purgeAuth wakes a paused precache immediately (well under 100 ms).
    const cs2 = createMemCacheStorage();
    const sw2 = swMod.createSwController({
      origin,
      instanceId: 'p1-purge',
      caches: cs2.caches,
      precacheSettleMs: 4_000,
      fetch: async () => new Response('ok', { status: 200 }),
    });
    const pausedP = sw2.precache(H1, [`/assets/${H1}/a.js`], '/shell.html');
    await sleep(10);
    const tp = performance.now();
    await sw2.purgeAuth();
    const pausedAck = await pausedP;
    assert.equal(pausedAck.ok, false);
    assert.ok(performance.now() - tp < 250, 'purgeAuth must immediately wake paused precache');

    // P1-2: after reval strips H1's shell on H1 -> H2 promote, a stale precache(H1) seeing
    // x-imp-ui-build-id: H2 on /shell.html must abort (ok: false) without poisoning ver:H1.
    const cs3 = createMemCacheStorage();
    let liveBuild = H1;
    const seen3: string[] = [];
    const ev3: Array<{ type?: string; uiVersion?: string }> = [];
    const sw3 = swMod.createSwController({
      origin,
      instanceId: 'p1-mismatch',
      caches: cs3.caches,
      hotReload: true,
      precachePauseMs: 0,
      broadcast: (m) => ev3.push(m as { type?: string; uiVersion?: string }),
      fetch: async (input) => {
        const u = new URL(typeof input === 'string' ? input : input instanceof URL ? input.href : input.url, origin);
        seen3.push(u.pathname);
        if (u.pathname === '/shell.html') {
          return new Response(`<html>${liveBuild}</html>`, {
            status: 200,
            headers: { 'content-type': 'text/html', 'x-imp-ui-build-id': liveBuild },
          });
        }
        return new Response(`js:${u.pathname}`, { status: 200, headers: { 'cache-control': 'public, max-age=31536000, immutable' } });
      },
    });
    assert.equal((await sw3.precache(H1, [`/assets/${H1}/a.js`], '/shell.html', 'c1')).ok, true);
    liveBuild = H2;
    const warmHit = await sw3.handleFetch(
      { url: `${origin}/`, method: 'GET', mode: 'navigate', headers: new Headers() } as unknown as Request,
      '',
      'c2',
    );
    assert.equal(await warmHit?.text(), `<html>${H1}</html>`);
    for (let i = 0; i < 40 && !ev3.some((e) => e.type === 'UPDATE_READY' && e.uiVersion === H2); i++) await sleep(5);
    assert.ok(ev3.some((e) => e.type === 'UPDATE_READY' && e.uiVersion === H2), 'background SWR must announce H2');
    seen3.length = 0;
    const staleAck = await sw3.precache(H1, [`/assets/${H1}/a.js`], '/shell.html', 'c2');
    assert.equal(staleAck.ok, false, 'precache(H1) must reject /shell.html carrying x-imp-ui-build-id: H2');
    assert.deepEqual(seen3, ['/shell.html'], 'precache(H1) must abort on mismatched /shell.html before fetching assets');
    const c3 = await cs3.caches.open(swMod.versionCacheName(H1, 'p1-mismatch'));
    assert.equal(await c3.match(`${origin}/shell.html`), undefined, 'ver:H1 must stay shell-less');
    assert.equal(await (await c3.match(`${origin}/assets/${H1}/a.js`))?.text(), `js:/assets/${H1}/a.js`, 'ver:H1 assets must stay intact');
  });

  it('13. Pillar 1 Chromium CDP: static #imp-root skeleton paints at FP/FCP before boot.js, matches light/dark tokens & geometry, 0 CSP violations, CLS == 0', { skip: !CHROME_BIN }, async () => {
    const assetPackRs = readFileSync(resolve(REPO_ROOT, 'ui/src/asset_pack.rs'), 'utf8');
    const extractRustConst = (name: string): string => {
      const m = new RegExp(`const ${name}: &str = "([\\s\\S]*?)";`).exec(assetPackRs);
      assert.ok(m, `missing ${name} in ui/src/asset_pack.rs`);
      return m[1]!.replace(/\\\n[ \t]*/g, '').replace(/\\"/g, '"');
    };
    const skelCss = extractRustConst('SHELL_SKELETON_CSS');
    const skelHtml = extractRustConst('SHELL_SKELETON_HTML');
    const themeCss = readFileSync(resolve(REPO_ROOT, 'ui/dist/theme.css'), 'utf8');
    const oneDarkCss = readFileSync(resolve(REPO_ROOT, 'ui/theme/themes/terminal-one-dark.css'), 'utf8');
    const shellCss = readFileSync(resolve(REPO_ROOT, 'ui/components/shell.css'), 'utf8');
    const wbShellCss = readFileSync(resolve(REPO_ROOT, 'plugins/workbench/ui/shell.css'), 'utf8');
    const wbTopCss = readFileSync(resolve(REPO_ROOT, 'plugins/workbench/ui/topbar.css'), 'utf8');
    const wbBotCss = readFileSync(resolve(REPO_ROOT, 'plugins/workbench/ui/bottombar.css'), 'utf8');
    const nonce = 'p1SkelNonce0123456789A==';
    const skelHash = `'sha256-${createHash('sha256').update(skelCss).digest('base64')}'`;
    const probeJs = `
      window.__cls = 0;
      window.__csp = [];
      document.addEventListener('securitypolicyviolation', (e) => window.__csp.push(e.violatedDirective));
      new PerformanceObserver((list) => {
        for (const e of list.getEntries()) if (!e.hadRecentInput) window.__cls += e.value;
      }).observe({ type: 'layout-shift', buffered: true });
    `;
    const probeHash = `'sha256-${createHash('sha256').update(probeJs).digest('base64')}'`;
    const server = createServer((req, res) => {
      const u = new URL(req.url ?? '/', 'http://127.0.0.1');
      if (u.pathname === '/bundle.css') {
        res.writeHead(200, { 'content-type': 'text/css; charset=utf-8' });
        res.end([themeCss, oneDarkCss, shellCss, wbShellCss, wbTopCss, wbBotCss].join('\n'));
        return;
      }
      if (u.pathname === '/boot-delayed.js') {
        setTimeout(() => {
          res.writeHead(200, { 'content-type': 'text/javascript; charset=utf-8' });
          res.end(`
            window.__preBootPaints = performance.getEntriesByType('paint').map((e) => ({ name: e.name, t: e.startTime }));
            const sk = document.querySelector('[data-imp-boot-skeleton="1"]');
            const rail = sk?.querySelector('[data-part="rail"]');
            const top = sk?.querySelector('[data-part="topbar"]');
            const main = sk?.querySelector('[data-part="main"]');
            const bot = sk?.querySelector('[data-part="bottombar"]');
            window.__pre = {
              hasSkel: Boolean(sk),
              railW: rail ? rail.getBoundingClientRect().width : -1,
              topH: top ? top.getBoundingClientRect().height : -1,
              botH: bot ? bot.getBoundingClientRect().height : -1,
              railBg: rail ? getComputedStyle(rail).backgroundColor : '',
              mainBg: main ? getComputedStyle(main).backgroundColor : '',
            };
            const root = document.getElementById('imp-root');
            const sh = document.createElement('imp-shell');
            sh.id = 'shell';
            sh.dataset.widget = 'workbench.shell';
            const isMobile = window.innerWidth <= 768;
            if (!isMobile) {
              sh.dataset.hasRailStart = '';
              const r = document.createElement('div');
              r.id = 'pane-rail';
              r.dataset.slot = 'rail';
              if (window.innerWidth >= 1024) r.dataset.expanded = 'true';
              const rh = document.createElement('div');
              rh.className = 'imp-wb-rail-header';
              r.appendChild(rh);
              sh.appendChild(r);
            }
            const tb = document.createElement('div');
            tb.id = 'pane-topbar';
            tb.dataset.slot = 'topbar';
            const mn = document.createElement('div');
            mn.className = 'imp-wb-page-pane';
            mn.dataset.slot = 'main';
            const bb = document.createElement('div');
            bb.id = 'pane-bottombar';
            bb.dataset.slot = 'bottombar';
            sh.append(tb, mn, bb);
            root.replaceChildren(sh);
            window.__hydrated = true;
          `);
        }, 120);
        return;
      }
      const scheme = u.searchParams.get('scheme') === 'light' ? 'light' : 'dark';
      const hashed = u.pathname === '/shell.html';
      const csp = hashed
        ? `default-src 'self'; script-src 'self' ${probeHash}; style-src 'self' ${skelHash}; object-src 'none'`
        : `default-src 'self'; script-src 'self' 'nonce-${nonce}'; style-src 'self' 'nonce-${nonce}'; object-src 'none'`;
      const sAttr = hashed ? '' : ` nonce="${nonce}"`;
      res.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'content-security-policy': csp });
      res.end(`<!doctype html><html lang="en" data-theme="terminal-one-dark" data-scheme="${scheme}"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover"><meta name="color-scheme" content="${scheme}"><script${sAttr}>${probeJs}</script><style${sAttr}>${skelCss}</style><link rel="stylesheet" href="/bundle.css"></head><body><div id="imp-root" data-imp-shell="mvp">${skelHtml}</div><script type="module" src="/boot-delayed.js"></script></body></html>`);
    });
    const srvPort = await allocPort();
    await new Promise<void>((r) => server.listen(srvPort, '127.0.0.1', r));
    const baseUrl = `http://127.0.0.1:${srvPort}`;
    const cdpPort = await allocPort();
    const profileDir = mkdtempSync(resolve(resolveTmpParent(), 'imp-p1-skel-'));
    const chrome: ChildProcess = spawn(CHROME_BIN!, [
      '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', '--no-first-run',
      `--remote-debugging-port=${cdpPort}`, `--user-data-dir=${profileDir}`, 'about:blank',
    ], { stdio: 'ignore' });
    let cdp: CdpClient | null = null;
    try {
      let wsUrl = '';
      for (let i = 0; i < 80 && !wsUrl; i++) {
        try {
          const list = await (await fetch(`http://127.0.0.1:${cdpPort}/json/list`)).json() as Array<{ type?: string; webSocketDebuggerUrl?: string }>;
          wsUrl = list.find((x) => x.type === 'page')?.webSocketDebuggerUrl ?? '';
        } catch { /* wait */ }
        if (!wsUrl) await sleep(50);
      }
      assert.ok(wsUrl, 'Chrome CDP endpoint ready');
      cdp = await connectCdp(wsUrl);
      await cdp.send('Page.enable');
      await cdp.send('Runtime.enable');
      const cases = [
        { path: '/?scheme=dark', width: 1440, height: 900 },
        { path: '/?scheme=light', width: 1440, height: 900 },
        { path: '/shell.html?scheme=dark', width: 900, height: 700 },
        { path: '/?scheme=light', width: 375, height: 812 },
      ];
      const bgs: Record<string, string> = {};
      for (const tc of cases) {
        await cdp.send('Emulation.setDeviceMetricsOverride', { width: tc.width, height: tc.height, deviceScaleFactor: 1, mobile: tc.width <= 768 });
        await cdp.send('Page.navigate', { url: `${baseUrl}${tc.path}` });
        const r = await cdp.send('Runtime.evaluate', {
          expression: `(async () => {
            const t0 = performance.now();
            while (!window.__hydrated && performance.now() - t0 < 5000) await new Promise((r) => setTimeout(r, 15));
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            const rail = document.getElementById('pane-rail');
            const top = document.getElementById('pane-topbar');
            const main = document.querySelector('.imp-wb-page-pane');
            const bot = document.getElementById('pane-bottombar');
            return {
              hydrated: Boolean(window.__hydrated),
              skelLeft: Boolean(document.querySelector('[data-imp-boot-skeleton="1"]')),
              paints: window.__preBootPaints ?? [],
              pre: window.__pre,
              post: {
                railW: rail ? rail.getBoundingClientRect().width : 0,
                topH: top ? top.getBoundingClientRect().height : -1,
                botH: bot ? bot.getBoundingClientRect().height : -1,
                railBg: top ? getComputedStyle(top).backgroundColor : '',
                mainBg: main ? getComputedStyle(main).backgroundColor : '',
              },
              cls: window.__cls,
              csp: window.__csp,
            };
          })()`,
          awaitPromise: true,
          returnByValue: true,
        }) as { result: { value: { hydrated: boolean; skelLeft: boolean; paints: Array<{ name: string; t: number }>; pre: { hasSkel: boolean; railW: number; topH: number; botH: number; railBg: string; mainBg: string }; post: { railW: number; topH: number; botH: number; railBg: string; mainBg: string }; cls: number; csp: string[] } } };
        const v = r.result.value;
        assert.equal(v.hydrated, true, tc.path);
        assert.equal(v.pre.hasSkel, true, `${tc.path}: skeleton present before boot.js`);
        assert.equal(v.skelLeft, false, `${tc.path}: skeleton replaced on hydration`);
        assert.deepEqual(v.csp, [], `${tc.path}: zero CSP violations`);
        assert.equal(v.cls, 0, `${tc.path} (${tc.width}x${tc.height}): CLS must be 0, got ${v.cls}`);
        assert.ok(v.paints.some((p) => p.name === 'first-paint'), `${tc.path}: FP before boot.js (${JSON.stringify(v.paints)})`);
        assert.ok(v.paints.some((p) => p.name === 'first-contentful-paint'), `${tc.path}: FCP before boot.js (${JSON.stringify(v.paints)})`);
        assert.equal(v.pre.railW, v.post.railW, `${tc.path} (${tc.width}): rail width mismatch`);
        assert.equal(v.pre.topH, v.post.topH, `${tc.path} (${tc.width}): topbar height mismatch`);
        if (tc.width <= 768) assert.equal(v.pre.botH, v.post.botH, `${tc.path}: mobile bottombar height mismatch`);
        assert.equal(v.pre.railBg, v.post.railBg, `${tc.path}: surface-1 token mismatch`);
        assert.equal(v.pre.mainBg, v.post.mainBg, `${tc.path}: surface-2 token mismatch`);
        bgs[`${tc.path}@${tc.width}`] = v.pre.railBg;
      }
      assert.notEqual(bgs['/?scheme=dark@1440'], bgs['/?scheme=light@1440'], 'light and dark skeletons must resolve distinct surface-1 colors');
    } finally {
      try { cdp?.close(); } catch { /* ignore */ }
      chrome.kill('SIGKILL');
      await new Promise<void>((r) => { chrome.once('exit', () => r()); setTimeout(r, 2_000); });
      await new Promise<void>((r) => server.close(() => r()));
      try { rmSync(profileDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 }); } catch { /* ignore */ }
    }
  });
});
