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

import { connectCdp, findChromeBin, resolveTmpParent, type CdpClient } from '../../../../clients/web/tests/craft_tier_a.ts';
import type { EventSourceLike, MuxPort, SseClientMsg, SseWorkerMsg } from '@imp/core/host/sse_worker';
import type { BootResponsePayload } from '../offline_cache.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '..', '..', '..', '..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme' || specifier.startsWith('@imp/theme/')) {
      const sub = specifier === '@imp/theme' ? 'index' : specifier.slice('@imp/theme/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/theme', `${sub}.ts`)).href, context);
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
    const swCoreJs = readFileSync(resolve(REPO_ROOT, 'clients/web/core/dist/sw.js'));
    const sseWorkerJs = readFileSync(resolve(REPO_ROOT, 'clients/web/core/host/dist/sse_worker.js'));
    const compCss = readdirSync(resolve(REPO_ROOT, 'clients/web/components'))
      .filter((f) => f.endsWith('.css') && f !== 'canvas_annotator.css')
      .sort()
      .map((f) => `<link rel="stylesheet" href="/repo/clients/web/components/${f}">`)
      .join('');
    const wbCss = readdirSync(resolve(REPO_ROOT, 'packages/workbench/ui'))
      .filter((f) => f.endsWith('.css'))
      .sort()
      .map((f) => `<link rel="stylesheet" href="/repo/packages/workbench/ui/${f}">`)
      .join('');
    const pageHtml = (extraMeta = ''): string => `<!doctype html>
<html lang="en" data-theme="default" data-scheme="dark" data-motion="reduce">
<head>
<meta charset="utf-8">
<meta name="imp-instance-id" content="m12">
<meta name="imp-schema-version" content="9">
${extraMeta}
<link rel="stylesheet" href="/repo/clients/web/dist/theme.css">
<link rel="stylesheet" href="/repo/clients/web/dist/boot.css">${compCss}${wbCss}
<script type="importmap">{"imports":{"@imp/theme":"/assets/ui/theme/index.js","@imp/theme/":"/assets/ui/theme/","@imp/core/":"/assets/ui/core/","@imp/components/":"/assets/ui/components/"}}</script>
</head>
<body><div id="imp-root"></div>
<script type="module">
window.__errs = [];
window.addEventListener('error', (e) => window.__errs.push(String(e.message || e)));
window.addEventListener('unhandledrejection', (e) => window.__errs.push(String(e.reason || e)));
import * as wb from '/repo/packages/workbench/ui/dist/index.js';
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
      if (p === '/sw.js' || p === '/core/sw.js') {
        res.writeHead(200, { 'content-type': 'text/javascript; charset=utf-8', 'cache-control': 'no-cache', 'service-worker-allowed': '/' });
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
        const rel = `clients/web/${decodeURIComponent(p.slice('/assets/ui/'.length))}`;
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
        pri: '12', sec: '', secTone: '', aria: 'Tasks · 12 in progress',
      }, `boot tasks badge must omit secondary blocked_count pill (S6): ${JSON.stringify(bootBadges)}`);
      assert.equal(bootBadges['flywheel']?.pri, '', `boot must ignore retired flywheel_needs_you badge: ${JSON.stringify(bootBadges)}`);
      assert.match(bootBadges['quota']?.aria ?? '', /11% used \(5m\)/, `boot must keep top-level quota_top: ${JSON.stringify(bootBadges)}`);

      const tasks14 = {
        count: 14, cap: 99, preset: 'in_progress', tone: 'accent',
        aria_label: 'Tasks · 14 in progress', blocked_count: 2, pending_tool_access_count: 0,
      };
      pushSse('chrome_summary', mkCs(30, tasks14, 6, 15));
      await waitUntil(async () => (await readNavBadges())['tasks']?.pri === '14', 'SSE seq=30 tasks=14');
      assert.deepEqual((await readNavBadges())['tasks'], {
        pri: '14', sec: '', secTone: '', aria: 'Tasks · 14 in progress',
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

      // preset='none' and hidden=true both keep Tasks unbadged (no red blocked secondary pill; Brief owns attention).
      pushSse('chrome_summary', mkCs(36, { count: 5, cap: 99, preset: 'none', blocked_count: 1 }, 6, 18));
      await waitUntil(async () => {
        const tb = (await readNavBadges())['tasks'];
        return tb?.pri === '' && tb?.sec === '';
      }, 'preset=none hides tasks badges');
      pushSse('chrome_summary', mkCs(37, { count: 5, cap: 99, preset: 'in_progress', hidden: true, blocked_count: 1 }, 6, 19));
      await waitUntil(async () => /19% used/.test((await readNavBadges())['quota']?.aria ?? ''), 'seq=37 applied');
      assert.deepEqual((await readNavBadges())['tasks'], {
        pri: '', sec: '', secTone: '', aria: 'Tasks',
      });

      // cursor_ahead resync resets lastChromeSeq so lower seq=5 is accepted.
      bootSeq = 5;
      bootEtagSalt = 'reset-5';
      bootChromeOverride = mkCs(5, { count: 3, cap: 99, preset: 'in_progress', tone: 'accent', aria_label: 'Tasks · 3 in progress', blocked_count: 0 }, 2, 7);
      pushSse('resync', { store_id: 'default', store_uid: uid, schema_version: 9, reason: 'cursor_ahead', head_seq: 5 });
      pushSse('chrome_summary', bootChromeOverride);
      await waitUntil(async () => {
        const b = await readNavBadges();
        return b['tasks']?.pri === '3' && /7% used/.test(b['quota']?.aria ?? '');
      }, 'cursor_ahead resets chrome_summary seq watermark');

      // 5. Real L3 Service Worker: immutableOnly dev caching (0-net hashed asset, 0 cached shell) + prod shell logout purge.
      assetHits.length = 0;
      const ackOk = await evalAsync<boolean>(`
        const h = await window.__sw.registerServiceWorker({
          scriptUrl: '/sw.js', scope: '/', immutableOnly: true, uiVersion: '${H1}',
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
          scriptUrl: '/sw.js', scope: '/', immutableOnly: false, authScope: 'alice', uiVersion: '${H1}',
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
      ['serve', 'ui', '--config', cfg, '--state', join(srvTmp, 'data', 'store.db'), '--bind', '127.0.0.1', '--port', String(port), '--no-auth', '--no-hot-reload'],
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
    const assetPackRs = readFileSync(resolve(REPO_ROOT, 'clients/web/src/asset_pack.rs'), 'utf8');
    const extractRustConst = (name: string): string => {
      const m = new RegExp(`const ${name}: &str = "([\\s\\S]*?)";`).exec(assetPackRs);
      assert.ok(m, `missing ${name} in clients/web/src/asset_pack.rs`);
      return m[1]!.replace(/\\\n[ \t]*/g, '').replace(/\\"/g, '"');
    };
    const skelCss = extractRustConst('SHELL_SKELETON_CSS');
    const skelHtml = extractRustConst('SHELL_SKELETON_HTML');
    const themeCss = readFileSync(resolve(REPO_ROOT, 'clients/web/dist/theme.css'), 'utf8');
    const oneDarkCss = readFileSync(resolve(REPO_ROOT, 'clients/web/theme/themes/terminal-one-dark.css'), 'utf8');
    const shellCss = readFileSync(resolve(REPO_ROOT, 'clients/web/components/shell.css'), 'utf8');
    const wbShellCss = readFileSync(resolve(REPO_ROOT, 'packages/workbench/ui/shell.css'), 'utf8');
    const wbTopCss = readFileSync(resolve(REPO_ROOT, 'packages/workbench/ui/topbar.css'), 'utf8');
    const wbBotCss = readFileSync(resolve(REPO_ROOT, 'packages/workbench/ui/bottombar.css'), 'utf8');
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

  it('14. RC S6: partial boot/resync ETag survival, rev_epoch continuity & rollback, narrow registry/gate deps, prefix-dirty seq clearing & 403 eviction', async () => {
    const uid = '01960000-0000-7000-8000-00000000c602';
    const vs = 'u_66778899aabbccdd';
    const vh = '66778899aabbccdd';
    const mkL2 = (instanceId: string, factory = createMemIdb().factory) =>
      oc.createOfflineCache({ idb: idbMod.createIdbStorage({ instanceId, principalHash: 'ph-s6', storeId: 'default', indexedDB: factory }) });

    // (1) Edge Case 1: Partial /api/boot & SSE resync preserve omitted thread:t1 / feed:ops ETags
    //     and L2 entries with e.rs > b.rs; genuine regression still resets and strips ETags.
    {
      const idb = createMemIdb().factory;
      const l2a = mkL2('s6-ec1', idb);
      let bootRevs: Record<string, number> = { channels: 5, 'feed:main': 10, tasks: 2, plugins: 0, settings: 0 };
      let bootViewerRevs: Record<string, number> = { channels: 1, 'thread:t1': 2 };
      let bootSeq = 50;
      let bootTag = 'b1';
      let t1Rev = 3;
      let t1Vrev = 2;
      const reqs: Array<{ url: string; inm: string | null }> = [];
      const mkTransport = () => async (url: string, init?: RequestInit) => {
        const u = new URL(url, 'http://imp.local');
        const inm = new Headers(init?.headers).get('if-none-match');
        reqs.push({ url: `${u.pathname}${u.search}`, inm });
        if (u.pathname === '/api/boot') {
          const et = makeWeakEtag('boot', uid, vs, bootSeq, 0, bootTag);
          return jsonRes({
            as_of_seq: bootSeq, store_uid: uid, schema_version: 6,
            domain_revs: { ...bootRevs }, viewer_revs: { ...bootViewerRevs },
            chrome_summary: null, active_seed: null,
          }, et);
        }
        if (u.pathname === '/api/feed' && u.searchParams.get('thread_root_id') === 't1') {
          const et = makeWeakEtag('thread:t1', uid, vs, t1Rev, t1Vrev, 't1');
          return weakMatch(inm, et) ? notModifiedRes(et) : jsonRes({ root: 't1', rev: t1Rev }, et);
        }
        if (u.pathname === '/api/feed' && u.searchParams.get('channel') === 'ops') {
          const et = makeWeakEtag('feed:ops', uid, vs, 4, 0, 'ops');
          return weakMatch(inm, et) ? notModifiedRes(et) : jsonRes({ channel: 'ops' }, et);
        }
        if (u.pathname === '/api/tasks') {
          const et = makeWeakEtag('tasks', uid, vs, bootRevs['tasks']!, 0, 'tasks');
          return weakMatch(inm, et) ? notModifiedRes(et) : jsonRes({ tasks: [{ id: 'tk-1' }] }, et);
        }
        throw new Error(`unexpected ${url}`);
      };

      const rca = oc.createReadCache({ l2: l2a, transport: mkTransport() });
      rca.noteSseConnected('default', { headSeq: 50, bootId: 'b-ec1' });
      await rca.fetchBoot({ view: 'none', channel: 'main' });
      await rca.request('/api/feed?thread_root_id=t1');
      await rca.request('/api/feed?channel=ops');
      // Fetch /api/tasks AFTER thread:t1 & feed:ops so its persisted L2 e.rs (24) > partial boot b.rs (17).
      await rca.request('/api/tasks');
      await rca.flushIdle();
      const t1Etag = rca.peek('/api/feed?thread_root_id=t1')!.etag;
      assert.ok(t1Etag.startsWith('W/"thread:t1:'));

      // Partial 200 /api/boot omitting thread:t1 & feed:ops (and omitting thread:t1 from viewer_revs)
      // must NOT trigger onRst and must preserve thread:t1's ETag for If-None-Match -> 304.
      bootTag = 'b2';
      bootSeq = 51;
      bootViewerRevs = { channels: 1 };
      rca.noteSseDisconnect('default');
      rca.noteSseConnected('default', { headSeq: 51, bootId: 'b-ec1' });
      await rca.handleSseReconnect({ view: 'none', channel: 'main' });
      assert.equal(rca.peek('/api/feed?thread_root_id=t1')?.etag, t1Etag, 'partial /api/boot must not strip omitted thread ETag');
      assert.equal(rca.isUrlFresh('/api/feed?thread_root_id=t1'), false, 'omitted thread marked uncertain on reconnect');
      assert.equal(rca.isUrlFresh('/api/tasks'), true, 'present unchanged tasks stays 0-HTTP fresh');
      reqs.length = 0;
      const t1Reval = await rca.request('/api/feed?thread_root_id=t1');
      assert.equal(t1Reval.headers.get('x-imp-read-cache'), '304');
      assert.deepEqual(reqs, [{ url: '/api/feed?thread_root_id=t1', inm: t1Etag }]);

      // SSE resync omitting thread:t1 & feed:ops must NOT trigger onRst and keeps thread:t1 ETag -> 304.
      bootSeq = 52;
      rca.applyDomainRevEvent({
        store_id: 'default', store_uid: uid, as_of_seq: 52, resync: true,
        revs: { channels: 5, 'feed:main': 10, tasks: 2, plugins: 0, settings: 0 },
      });
      assert.equal(rca.peek('/api/feed?thread_root_id=t1')?.etag, t1Etag, 'SSE resync must not strip omitted thread ETag');
      assert.equal(rca.isUrlFresh('/api/feed?thread_root_id=t1'), false);
      assert.equal(rca.isUrlFresh('/api/tasks'), true);
      reqs.length = 0;
      const t1Resync = await rca.request('/api/feed?thread_root_id=t1');
      assert.equal(t1Resync.headers.get('x-imp-read-cache'), '304');
      assert.deepEqual(reqs, [{ url: '/api/feed?thread_root_id=t1', inm: t1Etag }]);

      // Warm L2 reload where saved e.rs (24) > b.rs (17) still serves /api/tasks from L2 at 0-HTTP
      // and sends If-None-Match -> 304 for omitted thread:t1.
      await rca.flushIdle();
      rca.dispose();
      l2a.dispose();
      const l2b = mkL2('s6-ec1', idb);
      const rcb = oc.createReadCache({ l2: l2b, transport: mkTransport() });
      rcb.noteSseConnected('default', { headSeq: 52, bootId: 'b-ec1' });
      await rcb.fetchBoot({ view: 'none', channel: 'main' });
      reqs.length = 0;
      const tasksL2 = await rcb.request('/api/tasks');
      assert.equal(tasksL2.headers.get('x-imp-read-cache'), 'l2');
      assert.equal(reqs.length, 0, 'L2 entry with e.rs > b.rs stays 0-HTTP fresh when present keys match');
      const t1L2 = await rcb.request('/api/feed?thread_root_id=t1');
      assert.equal(t1L2.headers.get('x-imp-read-cache'), '304');
      assert.deepEqual(reqs, [{ url: '/api/feed?thread_root_id=t1', inm: t1Etag }]);

      // Genuine regression on a present key ({ channels: 4 } or { channels: 0 }) MUST call onRst and strip ETags.
      rcb.applyDomainRevEvent({
        store_id: 'default', store_uid: uid, as_of_seq: 53, resync: true,
        revs: { channels: 4, 'feed:main': 10 },
      });
      assert.equal(rcb.peek('/api/feed?thread_root_id=t1')?.etag, '', 'strict regression on present key must strip ETag');
      reqs.length = 0;
      await rcb.request('/api/feed?thread_root_id=t1');
      assert.deepEqual(reqs, [{ url: '/api/feed?thread_root_id=t1', inm: null }]);

      // Also test { channels: 0, feed:main: 0 } regression via /api/boot.
      bootRevs = { channels: 0, 'feed:main': 0, tasks: 0, plugins: 0, settings: 0 };
      bootTag = 'b-zero';
      bootSeq = 54;
      await rcb.fetchBoot({ view: 'none', channel: 'main' });
      assert.equal(rcb.peek('/api/feed?thread_root_id=t1')?.etag, '');
      reqs.length = 0;
      await rcb.request('/api/feed?thread_root_id=t1');
      assert.deepEqual(reqs, [{ url: '/api/feed?thread_root_id=t1', inm: null }]);
      rcb.dispose();
      l2b.dispose();
    }

    // (2) Edge Case 2: rev_epoch continuity across boot_id rotation (with & without meta.revEpoch),
    //     rev_epoch rotation / rollback to pre-RC-S3 fail-closed, legacy 10-elem & 4-elem L2 tuples,
    //     and pre-RC-S3 boot_id + all-zero guards.
    {
      const idb = createMemIdb().factory;
      let serverRevEpoch: string | undefined = 'ep-1';
      let serverEra = 'e1';
      const reqs: Array<{ url: string; inm: string | null }> = [];
      const mkTransport = () => async (url: string, init?: RequestInit) => {
        const u = new URL(url, 'http://imp.local');
        const inm = new Headers(init?.headers).get('if-none-match');
        reqs.push({ url: `${u.pathname}${u.search}`, inm });
        if (u.pathname === '/api/boot') {
          const et = makeWeakEtag('boot', uid, vs, 10, 0, serverRevEpoch ?? 'legacy');
          if (weakMatch(inm, et)) return notModifiedRes(et);
          return jsonRes({
            as_of_seq: 60, store_uid: uid, schema_version: 6,
            ...(serverRevEpoch !== undefined ? { rev_epoch: serverRevEpoch } : {}),
            domain_revs: { channels: 2, 'feed:main': 3, tasks: 4, plugins: 0, settings: 0 },
            viewer_revs: {}, chrome_summary: null, active_seed: null,
          }, et);
        }
        if (u.pathname === '/api/feed' && u.searchParams.get('thread_root_id') === 't1') {
          const et = makeWeakEtag('thread:t1', uid, vs, 7, 0, 't1');
          return weakMatch(inm, et) ? notModifiedRes(et) : jsonRes({ root: 't1', era: serverEra }, et);
        }
        if (u.pathname === '/api/tasks') {
          const et = makeWeakEtag('tasks', uid, vs, 4, 0, 'tasks');
          return weakMatch(inm, et) ? notModifiedRes(et) : jsonRes({ era: serverEra }, et);
        }
        throw new Error(`unexpected ${url}`);
      };

      const l2a = mkL2('s6-ec2', idb);
      const rca = oc.createReadCache({ l2: l2a, transport: mkTransport() });
      rca.noteSseConnected('default', { headSeq: 60, bootId: 'boot-1', revEpoch: 'ep-1' });
      await rca.fetchBoot({ view: 'none', channel: 'main' });
      await rca.request('/api/tasks');
      await rca.request('/api/feed?thread_root_id=t1');
      await rca.flushIdle();
      const t1Et = rca.peek('/api/feed?thread_root_id=t1')!.etag;

      // (2a-i) Same rev_epoch, new boot_id WITH meta.revEpoch passed -> ETags stay intact!
      assert.equal(rca.noteSseConnected('default', { headSeq: 60, bootId: 'boot-2', revEpoch: 'ep-1' }), true);
      assert.equal(rca.peek('/api/feed?thread_root_id=t1')?.etag, t1Et);
      await rca.handleSseReconnect({ view: 'none', channel: 'main' });
      reqs.length = 0;
      await rca.request('/api/tasks');
      assert.equal(reqs.length, 0, 'same rev_epoch across boot_id rotation keeps boot-confirmed route 0-HTTP');
      const r304a = await rca.request('/api/feed?thread_root_id=t1');
      assert.equal(r304a.headers.get('x-imp-read-cache'), '304');
      assert.deepEqual(reqs, [{ url: '/api/feed?thread_root_id=t1', inm: t1Et }]);

      // (2a-ii) Same rev_epoch, new boot_id WITHOUT meta.revEpoch -> mark uncertain, fetchBoot confirms ep-1 -> ETags intact!
      assert.equal(rca.noteSseConnected('default', { headSeq: 60, bootId: 'boot-3' }), true);
      assert.equal(rca.peek('/api/feed?thread_root_id=t1')?.etag, t1Et, 'must not strip ETag prematurely before fetchBoot');
      assert.equal(rca.isUrlFresh('/api/tasks'), false, 'must mark uncertain until fetchBoot confirms rev_epoch');
      await rca.handleSseReconnect({ view: 'none', channel: 'main' });
      reqs.length = 0;
      await rca.request('/api/tasks');
      assert.equal(reqs.length, 0);
      const r304b = await rca.request('/api/feed?thread_root_id=t1');
      assert.equal(r304b.headers.get('x-imp-read-cache'), '304');
      assert.deepEqual(reqs, [{ url: '/api/feed?thread_root_id=t1', inm: t1Et }]);
      await rca.flushIdle();
      rca.dispose();
      l2a.dispose();

      // (2a-iii) Warm reload: prewarmL1 runs after noteSseConnected({ bootId: 'boot-4' }) (omitting revEpoch)
      //          and BEFORE fetchBoot returns rev_epoch: 'ep-1' -> ETags still survive!
      const l2b = mkL2('s6-ec2', idb);
      const rcb = oc.createReadCache({ l2: l2b, transport: mkTransport() });
      rcb.noteSseConnected('default', { headSeq: 60, bootId: 'boot-4' });
      await l2b.prewarmL1!();
      await rcb.fetchBoot({ view: 'none', channel: 'main' });
      reqs.length = 0;
      await rcb.request('/api/tasks');
      assert.equal(reqs.length, 0, 'prewarmed L2 entry with matching rev_epoch stays 0-HTTP across boot_id');
      const r304c = await rcb.request('/api/feed?thread_root_id=t1');
      assert.equal(r304c.headers.get('x-imp-read-cache'), '304');
      assert.deepEqual(reqs, [{ url: '/api/feed?thread_root_id=t1', inm: t1Et }]);

      // (2b-i) New rev_epoch ('ep-2') -> fail-closed onRst strips ETags (no false 304 on colliding ETag).
      serverRevEpoch = 'ep-2';
      serverEra = 'e2';
      assert.equal(rcb.noteSseConnected('default', { headSeq: 61, bootId: 'boot-5' }), true);
      await rcb.handleSseReconnect({ view: 'none', channel: 'main' });
      reqs.length = 0;
      const tasksEp2 = await (await rcb.request('/api/tasks')).json() as { era: string };
      assert.equal(tasksEp2.era, 'e2');
      assert.deepEqual(reqs, [{ url: '/api/tasks', inm: null }]);
      await rcb.request('/api/feed?thread_root_id=t1');
      await rcb.flushIdle();

      // (2b-ii) Rollback to pre-RC-S3 server omitting rev_epoch after b.re='ep-2' -> fail-closed onRst!
      serverRevEpoch = undefined;
      serverEra = 'rollback-legacy';
      assert.equal(rcb.noteSseConnected('default', { headSeq: 62, bootId: 'boot-6' }), true);
      await rcb.handleSseReconnect({ view: 'none', channel: 'main' });
      reqs.length = 0;
      const tasksRb = await (await rcb.request('/api/tasks')).json() as { era: string };
      assert.equal(tasksRb.era, 'rollback-legacy');
      assert.deepEqual(reqs, [{ url: '/api/tasks', inm: null }]);
      rcb.dispose();
      l2b.dispose();

      // (2b-iii & 2d) Legacy 10-element read_cache tuple & 4-element boot_snapshot tuple:
      //               decode cleanly without crashing, work on pre-RC-S3 server, and fail-closed (strip ETag)
      //               when current server has rev_epoch set.
      const legIdb = createMemIdb().factory;
      const l2Leg = mkL2('s6-leg', legIdb);
      const legTaskEt = makeWeakEtag('tasks', uid, vs, 4, 0, 'tasks');
      const legBootEt = makeWeakEtag('boot', uid, vs, 10, 0, 'legacy');
      await l2Leg.putPage({
        key: 'rc:v1:/api/tasks',
        scopeKey: 'rc:tasks',
        kind: 'read_cache',
        storeUid: uid,
        schemaVersion: 6,
        asOfSeq: 60,
        payload: ['tasks', vs, legTaskEt, 0, { tasks: 4, settings: 0, plugins: 0 }, { tasks: 0 }, true, 4, { era: 'legacy-10' }, 'boot-leg'],
      });
      await l2Leg.putPage({
        key: 'rc:boot:v1:none:',
        scopeKey: 'rc:boot',
        kind: 'boot_snapshot',
        storeUid: uid,
        schemaVersion: 6,
        asOfSeq: 60,
        payload: [legBootEt, vs, {
          as_of_seq: 60, store_uid: uid, schema_version: 6,
          domain_revs: { channels: 2, 'feed:main': 3, tasks: 4, plugins: 0, settings: 0 },
          viewer_revs: {}, chrome_summary: null, active_seed: null,
        }, 'boot-leg'],
      });
      // First: pre-RC-S3 server with matching boot_id decodes both legacy tuples cleanly (304 boot + 0-HTTP L2).
      serverRevEpoch = undefined;
      serverEra = 'legacy-server';
      reqs.length = 0;
      const rcLeg = oc.createReadCache({ l2: l2Leg, transport: mkTransport() });
      rcLeg.noteSseConnected('default', { headSeq: 60, bootId: 'boot-leg' });
      const legBoot = await rcLeg.fetchBoot({ view: 'none' });
      assert.equal(legBoot.status, 304);
      const legTasks = await (await rcLeg.request('/api/tasks')).json() as { era: string };
      assert.equal(legTasks.era, 'legacy-10');
      assert.equal(reqs.length, 1, 'only 304 /api/boot; legacy 10-elem L2 hit at 0-HTTP');
      rcLeg.dispose();
      l2Leg.dispose();

      // Second: RC-S3 server (rev_epoch='ep-9') against legacy 10-elem L2 record lacking rev_epoch -> fail-closed (no If-None-Match)!
      serverRevEpoch = 'ep-9';
      serverEra = 'ep9-fresh';
      const l2Upg = mkL2('s6-leg', legIdb);
      reqs.length = 0;
      const rcUpg = oc.createReadCache({ l2: l2Upg, transport: mkTransport() });
      rcUpg.noteSseConnected('default', { headSeq: 60, bootId: 'boot-leg', revEpoch: 'ep-9' });
      await rcUpg.fetchBoot({ view: 'none' });
      const upgTasks = await (await rcUpg.request('/api/tasks')).json() as { era: string };
      assert.equal(upgTasks.era, 'ep9-fresh');
      assert.deepEqual(reqs, [{ url: '/api/boot?view=none', inm: null }, { url: '/api/tasks', inm: null }]);
      rcUpg.dispose();
      l2Upg.dispose();

      // (2c) Pre-RC-S3 all-zero boot with !b.bid and b.sq !== e.sq strips L2 ETag fail-closed.
      const zIdb = createMemIdb().factory;
      const l2Z = mkL2('s6-zero', zIdb);
      const zEt = makeWeakEtag('tasks', uid, vs, 0, 0, 'z');
      await l2Z.putPage({
        key: 'rc:v1:/api/tasks', scopeKey: 'rc:tasks', kind: 'read_cache',
        storeUid: uid, schemaVersion: 6, asOfSeq: 10,
        payload: ['tasks', vs, zEt, 0, { tasks: 0, settings: 0, plugins: 0 }, { tasks: 0 }, true, 0, { era: 'old-zero' }, ''],
      });
      const zInms: Array<string | null> = [];
      const rcZ = oc.createReadCache({
        l2: l2Z,
        transport: async (url, init) => {
          const inm = new Headers(init?.headers).get('if-none-match');
          zInms.push(inm);
          if (url.includes('/api/boot')) {
            return jsonRes({ as_of_seq: 11, store_uid: uid, schema_version: 6, domain_revs: { tasks: 0, settings: 0, plugins: 0 }, viewer_revs: {}, chrome_summary: null, active_seed: null }, makeWeakEtag('boot', uid, vs, 0, 0));
          }
          return weakMatch(inm, zEt) ? notModifiedRes(zEt) : jsonRes({ era: 'new-zero' }, zEt);
        },
      });
      rcZ.noteSseConnected('default');
      await rcZ.fetchBoot({ view: 'none' });
      const zData = await (await rcZ.request('/api/tasks')).json() as { era: string };
      assert.equal(zData.era, 'new-zero');
      assert.deepEqual(zInms, [null, null]);
      rcZ.dispose();
      l2Z.dispose();

      // (2e) Live pre-RC-S3 -> RC-S3 upgrade must fail closed via onRst (never stamp the new
      //      rev_epoch onto stale pre-upgrade L1 entries or boot snapshots).
      {
        const mkUpgHarness = (instanceId: string) => {
          const l2 = mkL2(instanceId);
          const state: { revEpoch: string | undefined; era: string; bootTag: string } = {
            revEpoch: undefined, era: 'pre', bootTag: 'same-boot',
          };
          const seen: Array<{ url: string; inm: string | null }> = [];
          const rc = oc.createReadCache({
            l2,
            transport: async (url, init) => {
              const u = new URL(url, 'http://imp.local');
              const inm = new Headers(init?.headers).get('if-none-match');
              seen.push({ url: `${u.pathname}${u.search}`, inm });
              if (u.pathname === '/api/boot') {
                const et = makeWeakEtag('boot', uid, vs, 1, 0, state.bootTag);
                if (weakMatch(inm, et)) return notModifiedRes(et);
                return jsonRes({
                  as_of_seq: 60, store_uid: uid, schema_version: 6,
                  ...(state.revEpoch !== undefined ? { rev_epoch: state.revEpoch } : {}),
                  domain_revs: { channels: 1, 'feed:main': 1, tasks: 1, plugins: 0, settings: 0 },
                  viewer_revs: {}, chrome_summary: null, active_seed: null,
                }, et);
              }
              if (u.pathname === '/api/feed' && u.searchParams.get('thread_root_id') === 't1') {
                const et = makeWeakEtag('thread:t1', uid, vs, 1, 0, 't1-collide');
                return weakMatch(inm, et) ? notModifiedRes(et) : jsonRes({ era: state.era }, et);
              }
              if (u.pathname === '/api/tasks') {
                const et = makeWeakEtag('tasks', uid, vs, 1, 0, 'tasks-collide');
                return weakMatch(inm, et) ? notModifiedRes(et) : jsonRes({ era: state.era }, et);
              }
              throw new Error(`unexpected ${url}`);
            },
          });
          return { l2, state, seen, rc };
        };

        // (2e-i) Live upgrade via noteSseConnected({ bootId: 'boot-2', revEpoch: 'ep-1' }) with colliding revs/ETags.
        const u1 = mkUpgHarness('s6-upg-sse');
        u1.rc.noteSseConnected('default', { headSeq: 60, bootId: 'boot-1' });
        await u1.rc.fetchBoot({ view: 'none' });
        assert.deepEqual(await (await u1.rc.request('/api/tasks')).json(), { era: 'pre' });
        assert.deepEqual(await (await u1.rc.request('/api/feed?thread_root_id=t1')).json(), { era: 'pre' });
        await u1.rc.flushIdle();
        assert.ok(await u1.l2.getPage('rc:boot:v1:none:'));

        u1.state.revEpoch = 'ep-1';
        u1.state.era = 'ep1-boot2';
        assert.equal(u1.rc.noteSseConnected('default', { headSeq: 60, bootId: 'boot-2', revEpoch: 'ep-1' }), true);
        assert.equal(u1.rc.peek('/api/tasks')?.etag, '', 'SSE upgrade must strip stale boot-1 task ETag');
        assert.equal(u1.rc.peek('/api/feed?thread_root_id=t1')?.etag, '', 'SSE upgrade must strip stale boot-1 thread ETag');
        assert.equal(u1.rc.isUrlFresh('/api/tasks'), false);
        await u1.rc.flushIdle();
        const u1TaskRec = await u1.l2.getPage<unknown[]>('rc:v1:/api/tasks');
        assert.equal(u1TaskRec?.payload?.[10], '', 'SSE upgrade must not re-stamp stale L2 entry with ep-1');
        assert.equal(await u1.l2.getPage('rc:boot:v1:none:'), null, 'SSE upgrade must delete stale boot snapshot');

        u1.seen.length = 0;
        await u1.rc.handleSseReconnect({ view: 'none' });
        assert.equal(u1.rc.isUrlFresh('/api/tasks'), false, 'matching rev after SSE upgrade must not serve 0-HTTP stale hit');
        assert.deepEqual(await (await u1.rc.request('/api/tasks')).json(), { era: 'ep1-boot2' });
        assert.deepEqual(await (await u1.rc.request('/api/feed?thread_root_id=t1')).json(), { era: 'ep1-boot2' });
        assert.deepEqual(u1.seen, [
          { url: '/api/boot?view=none', inm: null },
          { url: '/api/tasks', inm: null },
          { url: '/api/feed?thread_root_id=t1', inm: null },
        ]);
        u1.rc.dispose();
        u1.l2.dispose();

        // (2e-ii) Live upgrade via direct 200 /api/boot without bootId.
        const u2 = mkUpgHarness('s6-upg-boot');
        u2.state.bootTag = 'pre-boot';
        u2.rc.noteSseConnected('default');
        await u2.rc.fetchBoot({ view: 'none' });
        assert.deepEqual(await (await u2.rc.request('/api/tasks')).json(), { era: 'pre' });
        await u2.rc.flushIdle();

        u2.state.revEpoch = 'ep-1';
        u2.state.era = 'ep1-nobid';
        u2.state.bootTag = 'ep1-boot';
        const u2Boot = await u2.rc.fetchBoot({ view: 'none' });
        assert.equal(u2Boot.status, 200);
        assert.equal(u2.rc.peek('/api/tasks')?.etag, '', 'direct 200 /api/boot upgrade must strip pre-upgrade ETag');
        assert.equal(u2.rc.isUrlFresh('/api/tasks'), false, 'direct 200 /api/boot upgrade must not serve 0-HTTP stale hit');
        await u2.rc.flushIdle();
        const u2TaskRec = await u2.l2.getPage<unknown[]>('rc:v1:/api/tasks');
        assert.equal(u2TaskRec?.payload?.[10], '', 'direct 200 /api/boot upgrade must not re-stamp stale L2 entry with ep-1');
        u2.seen.length = 0;
        assert.deepEqual(await (await u2.rc.request('/api/tasks')).json(), { era: 'ep1-nobid' });
        assert.deepEqual(u2.seen, [{ url: '/api/tasks', inm: null }]);
        u2.rc.dispose();
        u2.l2.dispose();

        // (2e-iii) Pre-boot boot_id rotation (boot-1 -> boot-2 with revEpoch) also resets fail-closed.
        const u3 = mkUpgHarness('s6-upg-preboot');
        u3.rc.noteSseConnected('default', { bootId: 'boot-1' });
        assert.deepEqual(await (await u3.rc.request('/api/tasks')).json(), { era: 'pre' });
        u3.state.revEpoch = 'ep-1';
        u3.state.era = 'ep1-preboot';
        assert.equal(u3.rc.noteSseConnected('default', { bootId: 'boot-2', revEpoch: 'ep-1' }), true);
        assert.equal(u3.rc.peek('/api/tasks')?.etag, '');
        u3.seen.length = 0;
        await u3.rc.handleSseReconnect({ view: 'none' });
        assert.deepEqual(await (await u3.rc.request('/api/tasks')).json(), { era: 'ep1-preboot' });
        assert.deepEqual(u3.seen, [
          { url: '/api/boot?view=none', inm: null },
          { url: '/api/tasks', inm: null },
        ]);
        u3.rc.dispose();
        u3.l2.dispose();
      }

      // (2f) In-flight fetchBoot / handleSseReconnect overlapping noteSseConnected({ bootId: 'boot-2' })
      //      (without meta.revEpoch) must not coalesce or let a late 304/200 from boot-1 clear b.pbr
      //      or retain/restore ep-1 ETags; cold-start initial boot_id binding still commits normally.
      {
        const bootPayload = (revEpoch: string | undefined) => ({
          as_of_seq: 60, store_uid: uid, schema_version: 6,
          ...(revEpoch !== undefined ? { rev_epoch: revEpoch } : {}),
          domain_revs: { channels: 2, 'feed:main': 3, tasks: 4, plugins: 0, settings: 0 },
          viewer_revs: {}, chrome_summary: null, active_seed: null,
        });
        const cases: ReadonlyArray<{
          readonly lateKind: '304' | '200';
          readonly nextEpoch: string | undefined;
          readonly order: 'late-first' | 'boot2-first';
          readonly viaReconnect: boolean;
        }> = [
          { lateKind: '304', nextEpoch: 'ep-2', order: 'late-first', viaReconnect: false },
          { lateKind: '200', nextEpoch: 'ep-2', order: 'late-first', viaReconnect: false },
          { lateKind: '304', nextEpoch: undefined, order: 'late-first', viaReconnect: false },
          { lateKind: '200', nextEpoch: undefined, order: 'late-first', viaReconnect: false },
          { lateKind: '200', nextEpoch: 'ep-2', order: 'boot2-first', viaReconnect: false },
          { lateKind: '304', nextEpoch: 'ep-2', order: 'late-first', viaReconnect: true },
        ];
        for (const tc of cases) {
          const label = `${tc.lateKind}/${tc.nextEpoch ?? 'legacy'}/${tc.order}/${tc.viaReconnect ? 'cu' : 'bf'}`;
          const boot1Et = makeWeakEtag('boot', uid, vs, 10, 0, 'ep-1');
          const boot2Et = makeWeakEtag('boot', uid, vs, 10, 0, tc.nextEpoch ?? 'legacy');
          const taskEt = makeWeakEtag('tasks', uid, vs, 4, 0, 'tasks-collide');
          const threadEt = makeWeakEtag('thread:t1', uid, vs, 7, 0, 't1-collide');
          let era = 'ep1';
          let holdBoots = false;
          const pendingBoots: Array<{ inm: string | null; resolve: (r: Response) => void }> = [];
          const routeReqs: Array<{ url: string; inm: string | null }> = [];
          const rc = oc.createReadCache({
            transport: async (url, init) => {
              const u = new URL(url, 'http://imp.local');
              const inm = new Headers(init?.headers).get('if-none-match');
              if (u.pathname === '/api/boot') {
                if (holdBoots) {
                  return new Promise<Response>((resolve) => { pendingBoots.push({ inm, resolve }); });
                }
                return jsonRes(bootPayload('ep-1'), boot1Et);
              }
              routeReqs.push({ url: `${u.pathname}${u.search}`, inm });
              if (u.pathname === '/api/tasks') {
                return weakMatch(inm, taskEt) ? notModifiedRes(taskEt) : jsonRes({ era }, taskEt);
              }
              if (u.pathname === '/api/feed' && u.searchParams.get('thread_root_id') === 't1') {
                return weakMatch(inm, threadEt) ? notModifiedRes(threadEt) : jsonRes({ era }, threadEt);
              }
              throw new Error(`unexpected ${url}`);
            },
          });

          rc.noteSseConnected('default', { headSeq: 60, bootId: 'boot-1', revEpoch: 'ep-1' });
          await rc.fetchBoot({ view: 'none', channel: 'main' });
          assert.deepEqual(await (await rc.request('/api/tasks')).json(), { era: 'ep1' });
          assert.deepEqual(await (await rc.request('/api/feed?thread_root_id=t1')).json(), { era: 'ep1' });

          holdBoots = true;
          if (tc.viaReconnect) rc.noteSseDisconnect('default');
          const p1 = tc.viaReconnect
            ? rc.handleSseReconnect({ view: 'none', channel: 'main' })
            : rc.fetchBoot({ view: 'none', channel: 'main' });
          assert.equal(pendingBoots.length, 1, `${label}: boot-1 request dispatched`);
          assert.equal(pendingBoots[0]!.inm, boot1Et, `${label}: boot-1 request carries ep-1 If-None-Match`);

          era = 'boot2';
          assert.equal(rc.noteSseConnected('default', { headSeq: 60, bootId: 'boot-2' }), true, label);
          const p2 = rc.handleSseReconnect({ view: 'none', channel: 'main' });
          assert.equal(pendingBoots.length, 2, `${label}: handleSseReconnect must not coalesce onto pre-rotation boot`);
          assert.equal(pendingBoots[1]!.inm, null, `${label}: post-rotation /api/boot must be unconditional`);

          const lateResp = tc.lateKind === '304'
            ? notModifiedRes(boot1Et)
            : jsonRes(bootPayload('ep-1'), makeWeakEtag('boot', uid, vs, 10, 0, 'ep-1-drain'));
          const boot2Resp = jsonRes(bootPayload(tc.nextEpoch), boot2Et);

          if (tc.order === 'late-first') {
            pendingBoots[0]!.resolve(lateResp);
            await p1;
            assert.equal(rc.stats().revConfirmed, false, `${label}: late boot-1 must not confirm revs`);
            assert.equal(rc.isUrlFresh('/api/tasks'), false, `${label}: late boot-1 must not mark tasks fresh`);
            const p2Join = rc.handleSseReconnect({ view: 'none', channel: 'main' });
            assert.equal(pendingBoots.length, 2, `${label}: late boot-1 settle must not detach active boot-2 catchup`);
            routeReqs.length = 0;
            assert.deepEqual(await (await rc.request('/api/feed?thread_root_id=t1')).json(), { era: 'boot2' });
            assert.deepEqual(routeReqs, [{ url: '/api/feed?thread_root_id=t1', inm: null }], `${label}: b.pbr stays set so If-None-Match is suppressed`);

            pendingBoots[1]!.resolve(boot2Resp);
            await Promise.all([p2, p2Join]);
            assert.equal(rc.stats().revConfirmed, true, label);
            assert.equal(rc.peek('/api/tasks')?.etag, '', `${label}: boot-2 must strip ep-1 task ETag`);
            assert.equal(rc.isUrlFresh('/api/tasks'), false, label);
            routeReqs.length = 0;
            assert.deepEqual(await (await rc.request('/api/tasks')).json(), { era: 'boot2' });
            assert.deepEqual(routeReqs, [{ url: '/api/tasks', inm: null }], `${label}: no stale ep-1 If-None-Match`);
          } else {
            pendingBoots[1]!.resolve(boot2Resp);
            await p2;
            assert.equal(rc.peek('/api/tasks')?.etag, '', `${label}: boot-2 must strip ep-1 task ETag`);
            routeReqs.length = 0;
            assert.deepEqual(await (await rc.request('/api/tasks')).json(), { era: 'boot2' });
            assert.deepEqual(routeReqs, [{ url: '/api/tasks', inm: null }]);
            assert.equal(rc.isUrlFresh('/api/tasks'), true);

            pendingBoots[0]!.resolve(lateResp);
            await p1;
            assert.equal(rc.isUrlFresh('/api/tasks'), true, `${label}: late boot-1 200 must not reset confirmed boot-2`);
            assert.equal(rc.peek('/api/tasks')?.etag, taskEt);
            assert.equal(rc.noteSseConnected('default', { headSeq: 60, bootId: 'boot-3', revEpoch: 'ep-2' }), true);
            assert.equal(rc.peek('/api/tasks')?.etag, taskEt, `${label}: rev_epoch must remain ep-2`);
          }
          rc.dispose();
        }

        // Even an unexpected 304 to a post-rotation unconditional /api/boot must not clear b.pbr.
        const spEt = makeWeakEtag('boot', uid, vs, 10, 0, 'ep-1');
        const spTaskEt = makeWeakEtag('tasks', uid, vs, 4, 0, 'sp-tasks');
        let spBootStep = 0;
        const spTaskInms: Array<string | null> = [];
        const rcSp = oc.createReadCache({
          transport: async (url, init) => {
            const u = new URL(url, 'http://imp.local');
            const inm = new Headers(init?.headers).get('if-none-match');
            if (u.pathname === '/api/boot') {
              spBootStep++;
              if (spBootStep === 1) return jsonRes(bootPayload('ep-1'), spEt);
              if (spBootStep === 2) return notModifiedRes(spEt);
              return jsonRes(bootPayload('ep-1'), spEt);
            }
            spTaskInms.push(inm);
            return weakMatch(inm, spTaskEt) ? notModifiedRes(spTaskEt) : jsonRes({ step: spBootStep }, spTaskEt);
          },
        });
        rcSp.noteSseConnected('default', { headSeq: 60, bootId: 'boot-1', revEpoch: 'ep-1' });
        await rcSp.fetchBoot({ view: 'none', channel: 'main' });
        await rcSp.request('/api/tasks');
        assert.equal(rcSp.noteSseConnected('default', { headSeq: 60, bootId: 'boot-2' }), true);
        await rcSp.handleSseReconnect({ view: 'none', channel: 'main' });
        assert.equal(rcSp.stats().revConfirmed, false, 'unexpected 304 while b.pbr is set must not confirm revs');
        spTaskInms.length = 0;
        await rcSp.request('/api/tasks');
        assert.deepEqual(spTaskInms, [null], 'unexpected 304 must leave b.pbr active');
        await rcSp.handleSseReconnect({ view: 'none', channel: 'main' });
        assert.equal(rcSp.stats().revConfirmed, true);
        assert.equal(rcSp.isUrlFresh('/api/tasks'), true);
        rcSp.dispose();

        // Cold-start fetchBoot (sbid === '') overlapping initial SSE hello still commits cleanly.
        let resolveCold!: (r: Response) => void;
        const rcCold = oc.createReadCache({
          transport: async () => new Promise<Response>((resolve) => { resolveCold = resolve; }),
        });
        const pCold = rcCold.fetchBoot({ view: 'none', channel: 'main' });
        assert.equal(rcCold.noteSseConnected('default', { headSeq: 60, bootId: 'boot-1', revEpoch: 'ep-1' }), false);
        resolveCold(jsonRes(bootPayload('ep-1'), makeWeakEtag('boot', uid, vs, 10, 0, 'cold')));
        await pCold;
        assert.equal(rcCold.stats().revConfirmed, true, 'initial boot_id binding must not reject cold-start fetchBoot');
        rcCold.dispose();

        // Cold-start 304 backed by a legacy 4-tuple L2 boot snapshot (no rev_epoch) must not commit
        // if SSE hello binds revEpoch mid-flight.
        const l2ColdLeg = mkL2('s6-cold-leg-304');
        const coldLegEt = makeWeakEtag('boot', uid, vs, 10, 0, 'legacy-cold');
        await l2ColdLeg.putPage({
          key: 'rc:boot:v1:none:', scopeKey: 'rc:boot', kind: 'boot_snapshot',
          storeUid: uid, schemaVersion: 6, asOfSeq: 60,
          payload: [coldLegEt, vs, bootPayload(undefined), 'boot-1'],
        });
        let resolveColdLeg!: (r: Response) => void;
        let markSent!: () => void;
        const sent = new Promise<void>((r) => { markSent = r; });
        const rcColdLeg = oc.createReadCache({
          l2: l2ColdLeg,
          transport: async () => {
            markSent();
            return new Promise<Response>((resolve) => { resolveColdLeg = resolve; });
          },
        });
        const pColdLeg = rcColdLeg.fetchBoot({ view: 'none' });
        await sent;
        assert.equal(rcColdLeg.noteSseConnected('default', { headSeq: 60, bootId: 'boot-1', revEpoch: 'ep-1' }), false);
        resolveColdLeg(notModifiedRes(coldLegEt));
        const coldLegRes = await pColdLeg;
        assert.equal(coldLegRes.ok, true);
        assert.equal(rcColdLeg.stats().revConfirmed, false, 'legacy L2 304 must not commit after revEpoch binds mid-flight');
        rcColdLeg.dispose();
        l2ColdLeg.dispose();
      }
    }

    // (3) Edge Case 3: Narrow channels:registry & plugins:gate invalidation + /api/plugins* safety
    //     + viewerDomains read-marker preservation + pre-RC-S3 fallback.
    {
      const revs: Record<string, number> = {
        channels: 1, 'channels:registry': 1, plugins: 1, 'plugins:gate': 1,
        'feed:main': 1, 'thread:t1': 1, tasks: 1, settings: 1, shell: 1,
      };
      const vrevs: Record<string, number> = { channels: 1, 'feed:main': 0, tasks: 0 };
      const hits: string[] = [];
      const rc = oc.createReadCache({
        transport: async (url) => {
          const u = new URL(url, 'http://imp.local');
          hits.push(`${u.pathname}${u.search}`);
          const d = oc.classifyReadRoute(url)!.domain;
          const v = d === 'feed:main' ? vrevs['channels']! : (vrevs[d] ?? 0);
          return jsonRes({ d, r: revs[d] ?? 0, v }, makeWeakEtag(d, uid, vs, revs[d] ?? 0, v, `${revs['channels:registry']}:${revs['plugins:gate']}`));
        },
      });
      rc.noteSseConnected('default', { headSeq: 70, bootId: 'b-nar', revEpoch: 'ep-nar' });
      rc.applyBootPayload({
        as_of_seq: 70, store_uid: uid, schema_version: 6, rev_epoch: 'ep-nar',
        domain_revs: { ...revs }, viewer_revs: { ...vrevs }, chrome_summary: null, active_seed: null,
      }, { etag: makeWeakEtag('boot', uid, vs, 70, 1) });

      for (const u of ['/api/feed?thread_root_id=t1', '/api/feed?channel=main', '/api/tasks', '/api/channels', '/api/plugins', '/api/plugins/setup', '/api/mvp/plugins']) {
        await rc.request(u);
      }
      hits.length = 0;

      // Bumping channels (unrelated channel message) keeps thread:t1 & feed:main fresh, invalidates /api/channels.
      revs['channels'] = 2;
      rc.applyDomainRevEvent({ store_id: 'default', store_uid: uid, as_of_seq: 71, revs: { channels: 2 } });
      assert.equal(rc.isUrlFresh('/api/feed?thread_root_id=t1'), true);
      assert.equal(rc.isUrlFresh('/api/feed?channel=main'), true);
      assert.equal(rc.isUrlFresh('/api/channels'), false);

      // Bumping plugins (without plugins:gate) keeps thread:t1, feed:main & tasks fresh, invalidates all /api/*plugins*.
      revs['plugins'] = 2;
      rc.applyDomainRevEvent({ store_id: 'default', store_uid: uid, as_of_seq: 72, revs: { plugins: 2 } });
      assert.equal(rc.isUrlFresh('/api/feed?thread_root_id=t1'), true);
      assert.equal(rc.isUrlFresh('/api/feed?channel=main'), true);
      assert.equal(rc.isUrlFresh('/api/tasks'), true);
      assert.equal(rc.isUrlFresh('/api/plugins'), false);
      assert.equal(rc.isUrlFresh('/api/plugins/setup'), false);
      assert.equal(rc.isUrlFresh('/api/mvp/plugins'), false);

      // Bumping viewer_revs.channels invalidates /api/feed?channel=main (read markers) without touching thread:t1.
      vrevs['channels'] = 2;
      rc.applyDomainRevEvent({ store_id: 'default', store_uid: uid, as_of_seq: 73, viewer: vh, viewer_revs: { channels: 2 } });
      assert.equal(rc.isUrlFresh('/api/feed?channel=main'), false);
      assert.equal(rc.isUrlFresh('/api/feed?thread_root_id=t1'), true);
      await rc.request('/api/feed?channel=main');

      // Bumping channels:registry invalidates thread:t1 & feed:main, leaves tasks fresh.
      revs['channels:registry'] = 2;
      rc.applyDomainRevEvent({ store_id: 'default', store_uid: uid, as_of_seq: 74, revs: { 'channels:registry': 2 } });
      assert.equal(rc.isUrlFresh('/api/feed?thread_root_id=t1'), false);
      assert.equal(rc.isUrlFresh('/api/feed?channel=main'), false);
      assert.equal(rc.isUrlFresh('/api/tasks'), true);
      await rc.request('/api/feed?thread_root_id=t1');

      // Bumping plugins:gate invalidates thread:t1 & tasks.
      revs['plugins:gate'] = 2;
      rc.applyDomainRevEvent({ store_id: 'default', store_uid: uid, as_of_seq: 75, revs: { 'plugins:gate': 2 } });
      assert.equal(rc.isUrlFresh('/api/feed?thread_root_id=t1'), false);
      assert.equal(rc.isUrlFresh('/api/tasks'), false);
      rc.dispose();

      // Fallback on older server omitting channels:registry & plugins:gate.
      const rcOld = oc.createReadCache({
        transport: async (url) => {
          const d = oc.classifyReadRoute(url)!.domain;
          return jsonRes({ d }, makeWeakEtag(d, uid, vs, 1, 0));
        },
      });
      rcOld.noteSseConnected('default', { headSeq: 70, bootId: 'b-old' });
      rcOld.applyBootPayload({
        as_of_seq: 70, store_uid: uid, schema_version: 6,
        domain_revs: { channels: 1, plugins: 1, 'thread:t1': 1, tasks: 1, settings: 1 },
        viewer_revs: {}, chrome_summary: null, active_seed: null,
      }, { etag: makeWeakEtag('boot', uid, vs, 70, 0) });
      await rcOld.request('/api/feed?thread_root_id=t1');
      await rcOld.request('/api/tasks');
      rcOld.applyDomainRevEvent({ store_id: 'default', store_uid: uid, as_of_seq: 71, revs: { channels: 2 } });
      assert.equal(rcOld.isUrlFresh('/api/feed?thread_root_id=t1'), false, 'fallback: channels bump invalidates thread');
      assert.equal(rcOld.isUrlFresh('/api/tasks'), true);
      rcOld.applyDomainRevEvent({ store_id: 'default', store_uid: uid, as_of_seq: 72, revs: { plugins: 2 } });
      assert.equal(rcOld.isUrlFresh('/api/tasks'), false, 'fallback: plugins bump invalidates tasks');
      rcOld.dispose();
    }

    // (4) Edge Case 4: Read-your-writes & prefix-dirty clearing via mutation_seq, overlapping concurrent writes,
    //     r.clone() stream safety on JSON/non-JSON/error responses, targeted /api/reply, and 403 GET L1+L2 eviction.
    {
      const l2 = mkL2('s6-ec4');
      let t1Rev = 1;
      let t2Rev = 1;
      let denyT2 = false;
      let holdPost: (() => void) | null = null;
      const postQueue: Array<() => void> = [];
      let nextPostResp: () => Response = () => jsonRes({ ok: true, seq: 81 });
      const gets: string[] = [];

      const rc = oc.createReadCache({
        l2,
        transport: async (url, init) => {
          const m = (init?.method ?? 'GET').toUpperCase();
          const u = new URL(url, 'http://imp.local');
          if (m !== 'GET') {
            if (holdPost) {
              const p = new Promise<void>((r) => { postQueue.push(r); });
              holdPost = null;
              await p;
            }
            return nextPostResp();
          }
          gets.push(`${u.pathname}${u.search}`);
          if (u.pathname === '/api/feed' && u.searchParams.get('thread_root_id') === 't1') {
            return jsonRes({ root: 't1', rev: t1Rev }, makeWeakEtag('thread:t1', uid, vs, t1Rev, 0));
          }
          if (u.pathname === '/api/feed' && u.searchParams.get('thread_root_id') === 't2') {
            if (denyT2) return new Response(JSON.stringify({ error: 'forbidden' }), { status: 403, headers: { 'content-type': 'application/json' } });
            return jsonRes({ root: 't2', rev: t2Rev }, makeWeakEtag('thread:t2', uid, vs, t2Rev, 0));
          }
          if (u.pathname === '/api/feed' && u.searchParams.get('channel') === 'ops') {
            return jsonRes({ channel: 'ops' }, makeWeakEtag('feed:ops', uid, vs, 1, 0));
          }
          return jsonRes({ tasks: [] }, makeWeakEtag('tasks', uid, vs, 1, 0));
        },
      });
      rc.noteSseConnected('default', { headSeq: 80, bootId: 'b-mut', revEpoch: 'ep-mut' });
      rc.applyBootPayload({
        as_of_seq: 80, store_uid: uid, schema_version: 6, rev_epoch: 'ep-mut',
        domain_revs: {
          channels: 1, 'channels:registry': 1, plugins: 1, 'plugins:gate': 1,
          'feed:main': 1, 'feed:ops': 1, 'thread:t1': 1, 'thread:t2': 1, tasks: 1, settings: 1,
        },
        viewer_revs: {}, chrome_summary: null, active_seed: null,
      }, { etag: makeWeakEtag('boot', uid, vs, 80, 0) });

      await rc.request('/api/feed?thread_root_id=t1');
      await rc.request('/api/feed?thread_root_id=t2');
      await rc.request('/api/feed?channel=ops');
      await rc.request('/api/tasks');
      await rc.flushIdle();
      gets.length = 0;

      // (4a) POST /api/tasks with seq=81: dirty while in-flight and before as_of_seq>=81; clears on as_of_seq=81!
      holdPost = () => {};
      nextPostResp = () => jsonRes({ ok: true, seq: 81 });
      const pTask = rc.request('/api/tasks', { method: 'POST', body: JSON.stringify({ title: 'x' }) });
      assert.equal(rc.isUrlFresh('/api/feed?thread_root_id=t2'), false, 'dirty while in-flight');
      postQueue.shift()!();
      const taskRes = await pTask;
      assert.deepEqual(await taskRes.json(), { ok: true, seq: 81 }, 'r.clone() must not consume caller response body');
      assert.equal(rc.isUrlFresh('/api/feed?thread_root_id=t2'), false, 'dirty before as_of_seq >= 81');
      t1Rev = 2;
      rc.applyDomainRevEvent({ store_id: 'default', store_uid: uid, as_of_seq: 81, revs: { tasks: 2, 'thread:t1': 2 } });
      assert.equal(rc.isUrlFresh('/api/feed?thread_root_id=t2'), true, 'untouched thread:t2 clears prefix-dirty on as_of_seq >= 81');
      assert.equal(rc.isUrlFresh('/api/feed?thread_root_id=t1'), false, 'bumped thread:t1 stays invalidated');
      await rc.request('/api/feed?thread_root_id=t2');
      assert.equal(gets.length, 0);

      // (4b) POST /api/read?channel=main with head_seq=83: clears on as_of_seq >= 83; non-JSON & 400 safe.
      nextPostResp = () => jsonRes({ ok: true, head_seq: 83 });
      const readRes = await rc.request('/api/read?channel=main', { method: 'POST', body: '{}' });
      assert.deepEqual(await readRes.json(), { ok: true, head_seq: 83 });
      assert.equal(rc.isUrlFresh('/api/feed?thread_root_id=t2'), false);
      rc.applyDomainRevEvent({ store_id: 'default', store_uid: uid, as_of_seq: 82, revs: { 'feed:main': 2 } });
      assert.equal(rc.isUrlFresh('/api/feed?thread_root_id=t2'), false, 'as_of_seq 82 < 83 must not clear');
      rc.applyDomainRevEvent({ store_id: 'default', store_uid: uid, as_of_seq: 83, revs: { channels: 2 } });
      assert.equal(rc.isUrlFresh('/api/feed?thread_root_id=t2'), true, 'as_of_seq 83 clears thread: prefix-dirty');

      // (4c) Targeted POST /api/reply with { channel: 'main', thread_id: 't1' } does not dirty thread:t2 or feed:ops.
      nextPostResp = () => jsonRes({ ok: true, event: { seq: 84 } }, undefined, 201);
      const repRes = await rc.request('/api/reply', { method: 'POST', body: JSON.stringify({ channel: 'main', thread_id: 't1', body: 'hi' }) });
      assert.equal(repRes.status, 201);
      assert.deepEqual(await repRes.json(), { ok: true, event: { seq: 84 } });
      assert.equal(rc.isUrlFresh('/api/feed?thread_root_id=t2'), true, 'targeted /api/reply keeps untouched thread:t2 fresh');
      assert.equal(rc.isUrlFresh('/api/feed?channel=ops'), true, 'targeted /api/reply keeps untouched feed:ops fresh');

      // (4d) Concurrent overlapping writes: Write A (seq=90) finishes while Write B (seq=86) is still in-flight;
      //      arriving as_of_seq=86 must NOT clear thread: until as_of_seq >= 90 and b.mf === 0!
      holdPost = () => {};
      nextPostResp = () => jsonRes({ ok: true, seq: 90 });
      const wA = rc.request('/api/tasks', { method: 'POST', body: '{}' });
      holdPost = () => {};
      const wB = rc.request('/api/read?channel=main', { method: 'POST', body: '{}' });
      // Release A first (seq=90).
      postQueue.shift()!();
      await wA;
      // SSE at 86 arrives while B is still in-flight -> nothing clears.
      rc.applyDomainRevEvent({ store_id: 'default', store_uid: uid, as_of_seq: 86, revs: { channels: 3 } });
      assert.equal(rc.isUrlFresh('/api/feed?thread_root_id=t2'), false);
      // Release B with lower seq=86 -> merged max seq on thread: is STILL 90, so thread: stays dirty!
      nextPostResp = () => jsonRes({ ok: true, head_seq: 86 });
      postQueue.shift()!();
      await wB;
      assert.equal(rc.isUrlFresh('/api/feed?thread_root_id=t2'), false, 'concurrent overlapping write keeps max seq=90');
      rc.applyDomainRevEvent({ store_id: 'default', store_uid: uid, as_of_seq: 90, revs: { tasks: 3 } });
      assert.equal(rc.isUrlFresh('/api/feed?thread_root_id=t2'), true, 'as_of_seq=90 clears merged marker');

      // (4e) Reverse arrival order: SSE domain_rev(92) arrives while POST /api/tasks is in-flight,
      //      then HTTP 200 returns seq=92 -> clears cleanly when b.mf drops to 0!
      holdPost = () => {};
      nextPostResp = () => jsonRes({ ok: true, as_of_seq: 92 });
      const wRev = rc.request('/api/tasks', { method: 'POST', body: '{}' });
      rc.applyDomainRevEvent({ store_id: 'default', store_uid: uid, as_of_seq: 92, revs: { tasks: 4 } });
      assert.equal(rc.isUrlFresh('/api/feed?thread_root_id=t2'), false, 'still dirty while b.mf > 0');
      postQueue.shift()!();
      await wRev;
      assert.equal(rc.isUrlFresh('/api/feed?thread_root_id=t2'), true, 'clears on settle when confirmed csq >= 92');

      // (4f) Non-JSON 200 text/plain, 204 No Content, and 400 error JSON never break or consume caller stream.
      nextPostResp = () => new Response('validation failed', { status: 400, headers: { 'content-type': 'application/json' } });
      const r400 = await rc.request('/api/tasks', { method: 'POST', body: '{}' });
      assert.equal(r400.status, 400);
      assert.equal(await r400.text(), 'validation failed');
      assert.equal(rc.isUrlFresh('/api/feed?thread_root_id=t2'), true, '400 validation error clears its own tentative dirty marker');

      nextPostResp = () => new Response('plain-ok', { status: 200, headers: { 'content-type': 'text/plain' } });
      const rTxt = await rc.request('/api/read?channel=main', { method: 'POST', body: '{}' });
      assert.equal(await rTxt.text(), 'plain-ok');
      assert.equal(rc.isUrlFresh('/api/feed?thread_root_id=t2'), false, 'non-JSON 200 without seq keeps strict dirty');
      // Boot clears strict dirty.
      rc.applyBootPayload({
        as_of_seq: 93, store_uid: uid, schema_version: 6, rev_epoch: 'ep-mut',
        domain_revs: {
          channels: 3, 'channels:registry': 1, plugins: 1, 'plugins:gate': 1,
          'feed:main': 2, 'feed:ops': 1, 'thread:t1': 2, 'thread:t2': 1, tasks: 4, settings: 1,
        },
        viewer_revs: {}, chrome_summary: null, active_seed: null,
      }, { etag: makeWeakEtag('boot', uid, vs, 93, 0) });
      assert.equal(rc.isUrlFresh('/api/feed?thread_root_id=t2'), true);

      // (4g) 403 GET evicts both L1 and L2 entries (ACL revocation).
      assert.ok(rc.peek('/api/feed?thread_root_id=t2'));
      assert.ok(await l2.getPage('rc:v1:/api/feed?thread_root_id=t2'));
      denyT2 = true;
      rc.applyDomainRevEvent({ store_id: 'default', store_uid: uid, as_of_seq: 94, revs: { 'channels:registry': 2 } });
      const r403 = await rc.request('/api/feed?thread_root_id=t2');
      assert.equal(r403.status, 403);
      assert.equal(rc.peek('/api/feed?thread_root_id=t2'), null, '403 GET must evict L1 entry');
      assert.equal(await l2.getPage('rc:v1:/api/feed?thread_root_id=t2'), null, '403 GET must evict L2 entry');

      rc.dispose();
      l2.dispose();
    }
  });

  it('15. RC S8a: getReadCache L1/L2 tombstone-fenced read, plugin:swarm:wakes channel-head fence & hidden-tab setTimeout IDB flush', async () => {
    const uid = '01960000-0000-7000-8000-00000000c8a1';
    const vs = 'u_8899aabbccddeeff';
    const mkL2 = (instanceId: string, factory = createMemIdb().factory) =>
      oc.createOfflineCache({ idb: idbMod.createIdbStorage({ instanceId, principalHash: 'ph-s8a', storeId: 'default', indexedDB: factory }) });

    // (1) getReadCache cold-L1 reload with 0 network GETs, L1 promotion, tombstone scrubbing, and fence/preRst enforcement.
    {
      const idb = createMemIdb().factory;
      const l2a = mkL2('s8a-get', idb);
      let netGets = 0;
      const rcA = oc.createReadCache({
        l2: l2a,
        scheduleIdle: (cb) => { const t = setTimeout(cb, 0); return () => clearTimeout(t); },
        transport: async (url) => {
          netGets += 1;
          const d = oc.classifyReadRoute(url)!.domain;
          return jsonRes(
            {
              channel: 'main',
              thread_root_id: 'th-1',
              root: { id: 'th-1', tags: ['message'], owner: 'human:alice', body: { text: 'root' }, version: 1, updated_at: 10 },
              replies: [
                { id: 'r-keep', tags: ['message'], owner: 'human:alice', body: { text: 'keep' }, version: 1, updated_at: 11 },
                { id: 'r-del', tags: ['message'], owner: 'human:alice', body: { text: 'gone' }, version: 1, updated_at: 12 },
              ],
              edges: [],
              has_more: false,
              next_cursor: null,
            },
            makeWeakEtag(d, uid, vs, 3, 0, 'th1'),
          );
        },
      });
      rcA.noteSseConnected('default', { headSeq: 20, bootId: 'b-s8a', revEpoch: 'ep-s8a' });
      rcA.applyBootPayload({
        as_of_seq: 20, store_uid: uid, schema_version: 7, rev_epoch: 'ep-s8a',
        domain_revs: { channels: 1, 'channels:registry': 1, plugins: 1, 'plugins:gate': 1, 'thread:th-1': 3 },
        viewer_revs: {}, chrome_summary: null, active_seed: null,
      }, { etag: makeWeakEtag('boot', uid, vs, 20, 0) });

      const thUrl = '/api/feed?thread_root_id=th-1&limit=75';
      const r0 = await rcA.request(thUrl);
      assert.equal(r0.status, 200);
      await rcA.flushIdle();
      assert.equal(netGets, 1);

      // Persist an RC S7 tombstone for r-del at seq 25 (unhinted delete on L2).
      await l2a.stripDeletedNode('r-del', { seq: 25 });
      rcA.dispose();
      l2a.dispose();

      // Reload: cold L1, populated L2 -> getReadCache on both OfflineCache and ReadCache returns scrubbed payload with 0 network GETs.
      const l2b = mkL2('s8a-get', idb);
      let reloadGets = 0;
      const rcB = oc.createReadCache({
        l2: l2b,
        transport: async () => { reloadGets += 1; throw new Error('must not hit network'); },
      });
      rcB.noteSseConnected('default', { headSeq: 25, bootId: 'b-s8a-2', revEpoch: 'ep-s8a' });
      rcB.applyBootPayload({
        as_of_seq: 25, store_uid: uid, schema_version: 7, rev_epoch: 'ep-s8a',
        domain_revs: { channels: 1, 'channels:registry': 1, plugins: 1, 'plugins:gate': 1, 'thread:th-1': 3 },
        viewer_revs: {}, chrome_summary: null, active_seed: null,
      }, { etag: makeWeakEtag('boot', uid, vs, 25, 0) });

      assert.equal(rcB.peek(thUrl), null, 'L1 starts cold after reload');
      const got = await l2b.getReadCache!<{ replies: Array<{ id: string }> }>(thUrl);
      assert.ok(got, 'OfflineCache.getReadCache serves persisted rc:v1: entry');
      assert.equal(got.fresh, true, 'matching rev_epoch + domain_rev is fresh');
      assert.deepEqual(got.data.replies.map((r) => r.id), ['r-keep'], 'RC S7 deleted tombstone scrubbed on L2 load');
      assert.equal(reloadGets, 0, 'getReadCache issues 0 network GETs');
      assert.ok(rcB.peek(thUrl)?.fresh, 'getReadCache promotes L2 hit into L1');

      // Epoch rotation invalidates L2 freshness (preRst strips ETag and marks stale).
      const l2c = mkL2('s8a-get', idb);
      const rcC = oc.createReadCache({
        l2: l2c,
        transport: async () => { throw new Error('must not hit network'); },
      });
      rcC.noteSseConnected('default', { headSeq: 26, bootId: 'b-s8a-3', revEpoch: 'ep-s8a-NEW' });
      rcC.applyBootPayload({
        as_of_seq: 26, store_uid: uid, schema_version: 7, rev_epoch: 'ep-s8a-NEW',
        domain_revs: { channels: 1, 'channels:registry': 1, plugins: 1, 'plugins:gate': 1, 'thread:th-1': 3 },
        viewer_revs: {}, chrome_summary: null, active_seed: null,
      }, { etag: makeWeakEtag('boot', uid, vs, 26, 0) });
      const rotated = await rcC.getReadCache(thUrl);
      assert.ok(rotated);
      assert.equal(rotated.fresh, false, 'rotated rev_epoch marks L2 entry stale via preRst');
      assert.equal(rotated.etag, '', 'preRst strips stale ETag');

      // Store UID mismatch fails okF closed and returns null.
      const l2d = mkL2('s8a-get', idb);
      const rcD = oc.createReadCache({
        l2: l2d,
        transport: async () => { throw new Error('must not hit network'); },
      });
      rcD.syncFence({ storeId: 'default', storeUid: '01960000-0000-7000-8000-999999999999', schemaVersion: 7, skipL2: true });
      assert.equal(await rcD.getReadCache(thUrl), null, 'mismatched storeUid fails okF closed');

      rcB.dispose(); l2b.dispose();
      rcC.dispose(); l2c.dispose();
      rcD.dispose(); l2d.dispose();
    }

    // (2) plugin:swarm:wakes channel-head fence & pre-S3b compatibility.
    {
      const revs: Record<string, number> = {
        channels: 1, 'channels:registry': 1, plugins: 1, 'plugins:gate': 1,
        'feed:main': 2, 'thread:t1': 2, 'plugin:swarm:wakes': 1,
      };
      const hits: string[] = [];
      const rc = oc.createReadCache({
        transport: async (url) => {
          const u = new URL(url, 'http://imp.local');
          hits.push(`${u.pathname}${u.search}`);
          const d = oc.classifyReadRoute(url)!.domain;
          return jsonRes(
            { d, wakesRev: revs['plugin:swarm:wakes'] ?? 0 },
            makeWeakEtag(d, uid, vs, revs[d] ?? 0, 0, `w=${revs['plugin:swarm:wakes'] ?? 0}`),
          );
        },
      });
      rc.noteSseConnected('default', { headSeq: 30, bootId: 'b-wakes', revEpoch: 'ep-wakes' });
      rc.applyBootPayload({
        as_of_seq: 30, store_uid: uid, schema_version: 7, rev_epoch: 'ep-wakes',
        domain_revs: { ...revs }, viewer_revs: { channels: 1, 'feed:main': 0, 'thread:t1': 0 },
        chrome_summary: null, active_seed: null,
      }, { etag: makeWeakEtag('boot', uid, vs, 30, 0) });

      const headUrl = '/api/feed?channel=main&limit=75';
      const curUrl = '/api/feed?channel=main&limit=75&before_ts=100&before_id=m1';
      const thUrl = '/api/feed?thread_root_id=t1&limit=75';
      await rc.request(headUrl);
      await rc.request(curUrl);
      await rc.request(thUrl);
      assert.equal(rc.isUrlFresh(headUrl), true);
      assert.equal(rc.isUrlFresh(curUrl), true);
      assert.equal(rc.isUrlFresh(thUrl), true);

      // Bumping plugin:swarm:wakes invalidates ONLY uncursored channel-head /api/feed.
      revs['plugin:swarm:wakes'] = 2;
      rc.applyDomainRevEvent({ store_id: 'default', store_uid: uid, as_of_seq: 31, revs: { 'plugin:swarm:wakes': 2 } });
      assert.equal(rc.isUrlFresh(headUrl), false, 'uncursored channel-head /api/feed invalidated by plugin:swarm:wakes');
      assert.equal(rc.isUrlFresh(curUrl), true, 'cursored channel /api/feed stays fresh on plugin:swarm:wakes bump');
      assert.equal(rc.isUrlFresh(thUrl), true, 'thread /api/feed stays fresh on plugin:swarm:wakes bump');

      // Revalidation stamps new plugin:swarm:wakes rev and restores freshness.
      hits.length = 0;
      const reval = await rc.request(headUrl);
      assert.equal((await reval.json() as { wakesRev: number }).wakesRev, 2);
      assert.equal(rc.isUrlFresh(headUrl), true);
      rc.dispose();

      // Pre-S3b compatibility: cached BEFORE plugin:swarm:wakes enters b.dr -> revalidates cleanly once it appears.
      const preRevs: Record<string, number> = {
        channels: 1, 'channels:registry': 1, plugins: 1, 'plugins:gate': 1, 'feed:main': 2, 'thread:t1': 2,
      };
      let preCalls = 0;
      const rcPre = oc.createReadCache({
        transport: async (url) => {
          preCalls += 1;
          const d = oc.classifyReadRoute(url)!.domain;
          return jsonRes({ d, w: preRevs['plugin:swarm:wakes'] ?? -1 }, makeWeakEtag(d, uid, vs, preRevs[d] ?? 0, 0, `w=${preRevs['plugin:swarm:wakes'] ?? -1}`));
        },
      });
      rcPre.noteSseConnected('default', { headSeq: 40, bootId: 'b-pre', revEpoch: 'ep-pre' });
      rcPre.applyBootPayload({
        as_of_seq: 40, store_uid: uid, schema_version: 7, rev_epoch: 'ep-pre',
        domain_revs: { ...preRevs }, viewer_revs: { channels: 0, 'feed:main': 0 },
        chrome_summary: null, active_seed: null,
      }, { etag: makeWeakEtag('boot', uid, vs, 40, 0) });
      // classifyReadRoute does not mutate extraDomains with plugin:swarm:wakes when absent from b.dr.
      assert.equal(oc.classifyReadRoute(headUrl)?.extraDomains.includes('plugin:swarm:wakes'), false);
      await rcPre.request(headUrl);
      await rcPre.request(thUrl);
      assert.equal(rcPre.isUrlFresh(headUrl), true, 'pre-S3b head fresh without plugin:swarm:wakes');
      // Now plugin:swarm:wakes enters b.dr -> old entry missing key in e.drs revalidates once and becomes fresh again.
      preRevs['plugin:swarm:wakes'] = 1;
      rcPre.applyDomainRevEvent({ store_id: 'default', store_uid: uid, as_of_seq: 41, revs: { 'plugin:swarm:wakes': 1 } });
      assert.equal(rcPre.isUrlFresh(headUrl), false, 'pre-wakes cached head revalidates when plugin:swarm:wakes enters b.dr');
      assert.equal(rcPre.isUrlFresh(thUrl), true, 'thread route unaffected when plugin:swarm:wakes enters b.dr');
      const before = preCalls;
      await rcPre.request(headUrl);
      assert.equal(preCalls, before + 1);
      assert.equal(rcPre.isUrlFresh(headUrl), true, 'post-revalidation head is fresh and never stuck stale');
      rcPre.dispose();
    }

    // (3) Hidden-tab setTimeout IDB flush & visibilitychange reschedule + clean dispose (0 leaked listeners/timers).
    {
      const g = globalThis as Record<string, unknown>;
      const prevRic = g['requestIdleCallback'];
      const prevCic = g['cancelIdleCallback'];
      const prevDoc = g['document'];
      try {
        let visState: 'visible' | 'hidden' = 'hidden';
        const visListeners = new Set<() => void>();
        const fakeDoc = {
          get visibilityState() { return visState; },
          addEventListener(type: string, fn: () => void) { if (type === 'visibilitychange') visListeners.add(fn); },
          removeEventListener(type: string, fn: () => void) { if (type === 'visibilitychange') visListeners.delete(fn); },
        };
        let ricCalls = 0;
        let cicCalls = 0;
        const ricMap = new Map<number, () => void>();
        let nextRic = 1;
        g['requestIdleCallback'] = (cb: () => void) => {
          ricCalls += 1;
          const id = nextRic++;
          ricMap.set(id, cb);
          return id;
        };
        g['cancelIdleCallback'] = (id: number) => {
          if (ricMap.delete(id)) cicCalls += 1;
        };
        g['document'] = fakeDoc;

        // (3a) When already hidden, default scheduleIdle uses setTimeout and NEVER calls requestIdleCallback.
        const l2Hid = mkL2('s8a-hidden');
        const rcHid = oc.createReadCache({ l2: l2Hid });
        let ranHidden = 0;
        rcHid.scheduleIdleWrite(() => { ranHidden += 1; }, 'hid-1');
        await rcHid.flushIdle();
        assert.equal(ranHidden, 1, 'hidden-tab write flushed via setTimeout');
        assert.equal(ricCalls, 0, 'requestIdleCallback must never be called while document.visibilityState === hidden');
        assert.equal(visListeners.size, 0);
        rcHid.dispose();
        l2Hid.dispose();

        // (3b) Queued while visible -> pending rIC; visibilitychange -> hidden cancels rIC and flushes via setTimeout.
        visState = 'visible';
        const l2Swap = mkL2('s8a-swap');
        const rcSwap = oc.createReadCache({ l2: l2Swap });
        let ranSwap = 0;
        rcSwap.scheduleIdleWrite(() => { ranSwap += 1; }, 'swap-1');
        assert.equal(ricCalls, 1, 'visible tab schedules via requestIdleCallback');
        assert.equal(ricMap.size, 1);
        assert.equal(visListeners.size, 1, 'registers visibilitychange while rIC is pending');
        assert.equal(ranSwap, 0);
        visState = 'hidden';
        for (const fn of [...visListeners]) fn();
        assert.equal(cicCalls, 1, 'visibilitychange -> hidden cancels pending requestIdleCallback');
        assert.equal(ricMap.size, 0);
        assert.equal(visListeners.size, 0, 'listener removed on reschedule');
        await rcSwap.flushIdle();
        assert.equal(ranSwap, 1, 'rescheduled write flushed via setTimeout');
        rcSwap.dispose();
        l2Swap.dispose();

        // (3c) P0 deferral cancels pending rIC + listener; dispose() while pending leaks 0 listeners/timers.
        visState = 'visible';
        let releaseP0: (() => void) | null = null;
        const rcDisp = oc.createReadCache({
          transport: async () => {
            await new Promise<void>((r) => { releaseP0 = r; });
            return jsonRes({ ok: true }, makeWeakEtag('tasks', uid, vs, 1, 0));
          },
        });
        let ranAfterDisp = 0;
        rcDisp.scheduleIdleWrite(() => { ranAfterDisp += 1; }, 'disp-1');
        assert.equal(visListeners.size, 1);
        const p0 = rcDisp.request('/api/tasks');
        await sleep(2);
        assert.equal(visListeners.size, 0, 'P0 deferral cancels pending rIC and removes visibilitychange listener');
        assert.equal(ricMap.size, 0);
        releaseP0!();
        await p0;
        assert.equal(visListeners.size, 1, 'rIC re-armed after P0 settles');
        rcDisp.dispose();
        assert.equal(visListeners.size, 0, 'dispose() removes pending visibilitychange listener');
        assert.equal(ricMap.size, 0, 'dispose() cancels pending requestIdleCallback');
        await sleep(30);
        assert.equal(ranAfterDisp, 0, 'disposed queue never fires stray timer');

        // (3d) SSR / worker without document falls back cleanly without throwing.
        delete g['document'];
        const rcSsr = oc.createReadCache({});
        let ranSsr = 0;
        rcSsr.scheduleIdleWrite(() => { ranSsr += 1; }, 'ssr-1');
        assert.equal(ricMap.size, 1);
        for (const [id, cb] of [...ricMap]) { ricMap.delete(id); cb(); }
        await rcSsr.flushIdle();
        assert.equal(ranSsr, 1);
        rcSsr.dispose();

        // (3e) Custom o.scheduleIdle remains completely untouched.
        g['document'] = fakeDoc;
        visState = 'hidden';
        let customCalls = 0;
        const rcCustom = oc.createReadCache({
          scheduleIdle: (cb) => { customCalls += 1; const t = setTimeout(cb, 0); return () => clearTimeout(t); },
        });
        rcCustom.scheduleIdleWrite(() => {}, 'custom-1');
        await rcCustom.flushIdle();
        assert.equal(customCalls, 1);
        assert.equal(visListeners.size, 0);
        rcCustom.dispose();
      } finally {
        if (prevRic === undefined) delete g['requestIdleCallback']; else g['requestIdleCallback'] = prevRic;
        if (prevCic === undefined) delete g['cancelIdleCallback']; else g['cancelIdleCallback'] = prevCic;
        if (prevDoc === undefined) delete g['document']; else g['document'] = prevDoc;
      }
    }
  });

  it('16. RC S8b: ReadCache POST /api/v1/* ETag/L2, rev_epoch/acl_epoch, events_page selective invalidation & seedIncomingTrees', async () => {
    const uid = '01960000-0000-7000-8000-00000000c8b1';
    const uid2 = '01960000-0000-7000-8000-00000000c8b2';
    const vs = 'aabbccdd11223344';
    const vsOther = 'ffeeddcc55667788';
    const v1Pfx = ['', 'api', 'v1'].join('/');
    const mkL2 = (instanceId: string, storeId = 'default', factory = createMemIdb().factory) =>
      oc.createOfflineCache({ idb: idbMod.createIdbStorage({ instanceId, principalHash: 'ph-s8b', storeId, indexedDB: factory }) });
    const v1Res = (
      body: unknown,
      opts: {
        status?: number;
        etag?: string;
        revEpoch?: string;
        storeUid?: string;
        schemaVersion?: number;
        seq?: number;
        cacheControl?: string;
      } = {},
    ): Response => {
      const headers: Record<string, string> = {
        'content-type': 'application/json; charset=utf-8',
        'cache-control': opts.cacheControl ?? 'private, no-cache',
      };
      if (opts.etag) headers['etag'] = opts.etag;
      if (opts.revEpoch !== undefined) headers['x-imp-rev-epoch'] = opts.revEpoch;
      if (opts.storeUid !== undefined) headers['x-imp-store-uid'] = opts.storeUid;
      if (opts.schemaVersion !== undefined) headers['x-imp-store-schema-version'] = String(opts.schemaVersion);
      if (opts.seq !== undefined) headers['x-imp-store-seq'] = String(opts.seq);
      const status = opts.status ?? 200;
      return new Response(status === 304 ? null : JSON.stringify(body), { status, headers });
    };

    // (1) Edge Case 1: RevSource / shared `domain` collision & false preRst, non-mutating v1 POSTs,
    //     canonical JSON keying, 304 + header echoing, offline without bf, commit ui_read_markers narrowing,
    //     subpath/stores/<id>/storeBases routing, and wrapImpClientWithReadCache.
    {
      const idb = createMemIdb().factory;
      const l2a = mkL2('s8b-ec1', 'default', idb);
      let online = true;
      let revEpoch = 'ep-v1-1';
      let aclEpoch = 1;
      let headSeq = 10;
      let tagARev = 100;
      let tagBRev = 500;
      let rmRev = 1;
      let otherTblRev = 1;
      let tasksGets = 0;
      const v1Calls: Array<{ url: string; inm: string | null; forceHdr: string | null; body: unknown }> = [];

      const mkTransport = () => async (url: string, init?: RequestInit) => {
        const u = new URL(url, 'http://imp.local');
        const m = (init?.method ?? 'GET').toUpperCase();
        const hdrs = new Headers(init?.headers);
        const inm = hdrs.get('if-none-match');
        if (m === 'GET' && u.pathname === '/api/tasks') {
          tasksGets += 1;
          return jsonRes({ tasks: [{ id: 'tk-mono' }] }, makeWeakEtag('tasks', uid, vs, 1, 0, 'tk'));
        }
        const parsedBody = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : null;
        v1Calls.push({ url, inm, forceHdr: hdrs.get(oc.FORCE_REVALIDATE_HEADER), body: parsedBody });
        if (u.pathname.endsWith(`${v1Pfx}/query`)) {
          const q = parsedBody?.['query'] as Record<string, unknown> | undefined;
          if (parsedBody?.['op'] === 'tagged_page' && q?.['tag'] === 'a') {
            const et = makeWeakEtag('query', uid, vs, tagARev, aclEpoch, 'qa', revEpoch);
            if (weakMatch(inm, et)) {
              return v1Res(null, { status: 304, etag: et, revEpoch, storeUid: uid, schemaVersion: 5, seq: headSeq });
            }
            return v1Res(
              { result: { items: [{ created_at: 1, node: { id: 'n-a1', tags: ['a', 'shared'], owner: 'human:alice', body: { v: tagARev }, version: 1, updated_at: 1 } }], exhausted: true } },
              { etag: et, revEpoch, storeUid: uid, schemaVersion: 5, seq: headSeq },
            );
          }
          if (parsedBody?.['op'] === 'tagged_page' && q?.['tag'] === 'b') {
            const et = makeWeakEtag('query', uid, vs, tagBRev, aclEpoch, 'qb', revEpoch);
            if (weakMatch(inm, et)) {
              return v1Res(null, { status: 304, etag: et, revEpoch, storeUid: uid, schemaVersion: 5, seq: headSeq });
            }
            return v1Res(
              { result: { items: [{ created_at: 2, node: { id: 'n-b1', tags: ['b'], owner: 'human:alice', body: { v: tagBRev }, version: 1, updated_at: 2 } }], exhausted: true } },
              { etag: et, revEpoch, storeUid: uid, schemaVersion: 5, seq: headSeq },
            );
          }
        }
        if (u.pathname.endsWith(`${v1Pfx}/read`)) {
          const rd = parsedBody?.['read'] as Record<string, unknown> | undefined;
          const tq = rd?.['TableQuery'] as Record<string, unknown> | undefined;
          const tbl = String(tq?.['table'] ?? '');
          const rev = tbl === 'ui_read_markers' ? rmRev : otherTblRev;
          const et = makeWeakEtag('read', uid, vs, rev, aclEpoch, tbl, revEpoch);
          if (weakMatch(inm, et)) {
            return v1Res(null, { status: 304, etag: et, revEpoch, storeUid: uid, schemaVersion: 5, seq: headSeq });
          }
          return v1Res(
            { result: { TableRows: [{ columns: { id: { Text: `${tbl}-${rev}` } }, version: rev }] } },
            { etag: et, revEpoch, storeUid: uid, schemaVersion: 5, seq: headSeq },
          );
        }
        if (u.pathname.endsWith(`${v1Pfx}/table_revs`)) {
          const et = makeWeakEtag('table_revs', uid, vs, otherTblRev, aclEpoch, 'tr', revEpoch);
          if (weakMatch(inm, et)) {
            return v1Res(null, { status: 304, etag: et, revEpoch, storeUid: uid, schemaVersion: 5, seq: headSeq });
          }
          return v1Res(
            { revs: { alpha_tbl: otherTblRev } },
            { etag: et, revEpoch, storeUid: uid, schemaVersion: 5, seq: headSeq },
          );
        }
        if (u.pathname.endsWith(`${v1Pfx}/commit`)) {
          headSeq += 1;
          return v1Res({ ok: true, head_seq: headSeq, seq: headSeq }, { storeUid: uid, schemaVersion: 5, seq: headSeq });
        }
        throw new Error(`unexpected ${m} ${url}`);
      };

      const rcA = oc.createReadCache({
        l2: l2a,
        isOnline: () => online,
        scheduleIdle: (cb) => { const t = setTimeout(cb, 0); return () => clearTimeout(t); },
        transport: mkTransport(),
      });
      // Prime monolith /api/tasks so we can prove POST /api/v1/query never bumps b.mg or dirties monolith entries.
      rcA.noteSseConnected('default', { headSeq: 10, bootId: 'b-s8b', revEpoch: 'ep-mono' });
      rcA.applyBootPayload({
        as_of_seq: 10, store_uid: uid, schema_version: 5, rev_epoch: 'ep-mono',
        domain_revs: { tasks: 1, settings: 0, plugins: 0, 'plugins:gate': 0 },
        viewer_revs: {}, chrome_summary: null, active_seed: null,
      }, { etag: makeWeakEtag('boot', uid, vs, 10, 0) });
      await rcA.request('/api/tasks');
      assert.equal(tasksGets, 1);

      // Confirm direct-store freshness via applyStoreEvents (no /api/boot needed for v1).
      await rcA.applyStoreEvents({
        store_uid: uid, schema_version: 5, rev_epoch: revEpoch, acl_epoch: aclEpoch,
        since_seq: 10, head_seq: 10, events_floor_seq: 0, next_since: 10,
        has_more: false, truncated: false, resync_required: false, events: [],
      });

      // Fetch Query A (domainRev=100) then Query B (domainRev=500).
      const qABody = JSON.stringify({ op: 'tagged_page', query: { tag: 'a', limit: 25 } });
      const qAReordered = JSON.stringify({ query: { limit: 25, tag: 'a' }, op: 'tagged_page' });
      const qBBody = JSON.stringify({ op: 'tagged_page', query: { tag: 'b', limit: 25 } });
      const rA1 = await rcA.request(`${v1Pfx}/query`, { method: 'POST', body: qABody });
      assert.equal(rA1.status, 200);
      const rB1 = await rcA.request(`${v1Pfx}/query`, { method: 'POST', body: qBBody });
      assert.equal(rB1.status, 200);
      await rcA.request(`${v1Pfx}/read`, { method: 'POST', body: JSON.stringify({ op: 'read', read: { TableQuery: { table: 'ui_read_markers', query: {} } } }) });
      await rcA.request(`${v1Pfx}/read`, { method: 'POST', body: JSON.stringify({ op: 'read', read: { TableQuery: { table: 'alpha_tbl', query: {} } } }) });
      await rcA.request(`${v1Pfx}/table_revs`, { method: 'POST', body: JSON.stringify({ tables: ['alpha_tbl'] }) });
      await rcA.flushIdle();

      // Monolith /api/tasks must still be 0-net fresh (v1 POSTs never bumped b.mg/b.mf/b.dt).
      await rcA.request('/api/tasks');
      assert.equal(tasksGets, 1, 'POST /api/v1/* must not dirty monolith GET entries');

      // Re-request Query A with reordered JSON keys -> 0-net L1 hit with full echoed headers!
      v1Calls.length = 0;
      const rA2 = await rcA.request(`${v1Pfx}/query`, { method: 'POST', body: qAReordered });
      assert.equal(v1Calls.length, 0, 'Query B (domainRev=500) must NOT invalidate Query A (domainRev=100)');
      assert.equal(rA2.headers.get('x-imp-read-cache'), 'l1');
      assert.equal(rA2.headers.get('x-imp-rev-epoch'), revEpoch);
      assert.equal(rA2.headers.get('x-imp-store-uid'), uid);
      assert.equal(rA2.headers.get('x-imp-store-schema-version'), '5');
      assert.equal(rA2.headers.get('x-imp-store-seq'), '10');
      assert.ok(rA2.headers.get('etag')?.startsWith('W/"query:'));

      // wrapImpClientWithReadCache routes client.json through rc.request for POST /api/v1/query -> 0-net L1 hit.
      const wrapped = oc.wrapImpClientWithReadCache(createImpClient({ fetch: mkTransport() as typeof fetch, readCoalescer: false }), rcA);
      const jB = await wrapped.json<{ result: { items: Array<{ node: { id: string } }> } }>(`${v1Pfx}/query`, { method: 'POST', body: qBBody });
      assert.equal(jB.result.items[0]?.node.id, 'n-b1');
      assert.equal(v1Calls.length, 0, 'wrapped client.json reuses ReadCache L1 for POST /api/v1/*');

      // POST /api/v1/commit narrowed to ui_read_markers only invalidates ui_read_markers, leaving alpha_tbl & Query A 0-net fresh!
      rmRev = 2;
      await rcA.request(`${v1Pfx}/commit`, {
        method: 'POST',
        body: JSON.stringify({
          ops: [{ TablePut: { table: 'ui_read_markers', pk: { Text: 'rm:5:alice:tasks' }, values: { scope: { Text: 'tasks' } } } }],
        }),
      });
      v1Calls.length = 0;
      const rAStillFresh = await rcA.request(`${v1Pfx}/query`, { method: 'POST', body: qABody });
      assert.equal(rAStillFresh.headers.get('x-imp-read-cache'), 'l1');
      const rAlphaStillFresh = await rcA.request(`${v1Pfx}/read`, { method: 'POST', body: JSON.stringify({ op: 'read', read: { TableQuery: { table: 'alpha_tbl', query: {} } } }) });
      assert.equal(rAlphaStillFresh.headers.get('x-imp-read-cache'), 'l1');
      assert.equal(v1Calls.length, 0, 'ui_read_markers-only commit must leave unrelated v1 reads 0-net fresh');
      const rRmRefresh = await rcA.request(`${v1Pfx}/read`, { method: 'POST', body: JSON.stringify({ op: 'read', read: { TableQuery: { table: 'ui_read_markers', query: {} } } }) });
      assert.equal(v1Calls.length, 1, 'ui_read_markers commit must invalidate ui_read_markers read');
      assert.equal(((await rRmRefresh.json()) as { result: { TableRows: Array<{ version: number }> } }).result.TableRows[0]?.version, 2);
      rcA.dispose();
      l2a.dispose();

      // Reload cold L1 / warm L2: load B (domainRev=500) BEFORE A (domainRev=100) — no false preRst, preserves If-None-Match -> 304!
      const l2b = mkL2('s8b-ec1', 'default', idb);
      const rcB = oc.createReadCache({
        l2: l2b,
        isOnline: () => online,
        transport: mkTransport(),
      });
      v1Calls.length = 0;
      // Without applyStoreEvents (unconfirmed), B then A should both send If-None-Match and get 304!
      const rBReload = await rcB.request(`${v1Pfx}/query`, { method: 'POST', body: qBBody });
      const rAReload = await rcB.request(`${v1Pfx}/query`, { method: 'POST', body: qABody });
      assert.equal(rBReload.headers.get('x-imp-read-cache'), '304');
      assert.equal(rAReload.headers.get('x-imp-read-cache'), '304');
      assert.equal(v1Calls.length, 2);
      assert.ok(v1Calls[0]!.inm?.includes(':500:'), 'B sends its If-None-Match');
      assert.ok(v1Calls[1]!.inm?.includes(':100:'), 'A sends its If-None-Match even after loading B (domainRev=500)');
      assert.equal(rAReload.headers.get('x-imp-rev-epoch'), revEpoch);
      assert.equal(rAReload.headers.get('x-imp-store-uid'), uid);
      assert.equal(rAReload.headers.get('x-imp-store-schema-version'), '5');
      assert.equal(rAReload.headers.get('x-imp-store-seq'), String(headSeq));

      // Offline serve without /api/boot (bf === null): serves cached L1/L2 with echoed headers!
      online = false;
      v1Calls.length = 0;
      const rOffline = await rcB.request(`${v1Pfx}/table_revs`, { method: 'POST', body: JSON.stringify({ tables: ['alpha_tbl'] }) });
      assert.equal(v1Calls.length, 0, 'offline POST /api/v1/* serves L2 without bf');
      assert.equal(rOffline.headers.get('x-imp-read-cache'), 'offline');
      assert.equal(rOffline.headers.get('x-imp-rev-epoch'), revEpoch);
      assert.equal(rOffline.headers.get('x-imp-store-uid'), uid);
      assert.equal(rOffline.headers.get('x-imp-store-schema-version'), '5');
      online = true;
      rcB.dispose();
      l2b.dispose();
    }

    // (2) Edge Case 2: Tag-dropping node.put, incoming_tree descendant & edge (node: stripped) invalidation,
    //     table.* invalidation, has_more/resync_required, and pre-load FIFO applyStoreEvents ordering.
    {
      const l2 = mkL2('s8b-ec2', 's1');
      let seq = 20;
      const netBodies: unknown[] = [];
      const rc = oc.createReadCache({
        l2,
        storeBases: { s1: 'http://127.0.0.1:7711' },
        transport: async (url, init) => {
          const b = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
          netBodies.push({ url, op: b['op'], q: b['query'] ?? b['read'] ?? b['tables'] });
          if (b['op'] === 'tagged_page') {
            const tag = String((b['query'] as Record<string, unknown>)['tag']);
            const items = tag === 'a'
              ? [{ created_at: 1, node: { id: 'n1', tags: ['a', 'x'], owner: 'human:alice', body: { s: seq }, version: 1, updated_at: 1 } }]
              : [{ created_at: 2, node: { id: 'n2', tags: ['b'], owner: 'human:alice', body: { s: seq }, version: 1, updated_at: 2 } }];
            return v1Res({ result: { items, exhausted: true } }, {
              etag: makeWeakEtag('query', uid, vs, seq, 1, tag),
              revEpoch: 'ep-ec2', storeUid: uid, schemaVersion: 5, seq,
            });
          }
          if (b['op'] === 'incoming_tree') {
            const rootId = String((b['query'] as Record<string, unknown>)['root_id']);
            const childId = rootId === 't1' ? 'r1' : 'r2';
            return v1Res({
              result: {
                items: [{
                  edge: { src: childId, dst: `node:${rootId}`, kind: 'replies_to', created_at: 5 },
                  node: { id: childId, tags: ['message'], owner: 'human:alice', body: { s: seq }, version: 1, updated_at: 5 },
                }],
                has_more: false,
              },
            }, {
              etag: makeWeakEtag('query', uid, vs, seq, 1, rootId),
              revEpoch: 'ep-ec2', storeUid: uid, schemaVersion: 5, seq,
            });
          }
          return v1Res({ revs: { tbl_a: seq } }, {
            etag: makeWeakEtag('table_revs', uid, vs, seq, 1, 'tbl'),
            revEpoch: 'ep-ec2', storeUid: uid, schemaVersion: 5, seq,
          });
        },
      });
      rc.attachL2(l2, 's1');
      // Call applyStoreEvents BEFORE any POST (exercises synchronous FIFO queue before lazy module resolves).
      void rc.applyStoreEvents({
        store_uid: uid, schema_version: 5, rev_epoch: 'ep-ec2', acl_epoch: 1,
        since_seq: 20, head_seq: 20, events_floor_seq: 0, next_since: 20,
        has_more: false, truncated: false, resync_required: false, events: [],
      }, { storeId: 's1' });

      const base = `http://127.0.0.1:7711${v1Pfx}/query`;
      const qA = JSON.stringify({ op: 'tagged_page', query: { tag: 'a', limit: 20 } });
      const qB = JSON.stringify({ op: 'tagged_page', query: { tag: 'b', limit: 20 } });
      const qT1 = JSON.stringify({ op: 'incoming_tree', query: { root_id: 't1', edge_kinds: ['replies_to'], exclusion: { exclude_tags: ['superseded'] }, limit: 75 } });
      const qT2 = JSON.stringify({ op: 'incoming_tree', query: { root_id: 't2', edge_kinds: ['replies_to'], exclusion: { exclude_tags: ['superseded'] }, limit: 75 } });

      await rc.request(base, { method: 'POST', body: qA });
      await rc.request(base, { method: 'POST', body: qB });
      await rc.request(base, { method: 'POST', body: qT1 });
      await rc.request(base, { method: 'POST', body: qT2 });
      netBodies.length = 0;

      // All 4 are 0-net fresh immediately because pre-load applyStoreEvents drained FIFO before requests.
      await rc.request(base, { method: 'POST', body: qA });
      await rc.request(base, { method: 'POST', body: qB });
      await rc.request(base, { method: 'POST', body: qT1 });
      await rc.request(base, { method: 'POST', body: qT2 });
      assert.equal(netBodies.length, 0);

      // (2a) Tag-dropping node.put on n1 (carries only new tags: ['x'], dropping 'a') invalidates tag 'a' ONLY.
      seq = 21;
      await rc.applyStoreEvents([{
        seq: 21, kind: 'node.put', target: 'n1',
        payload: { id: 'n1', tags: ['x'], owner: 'human:alice', version: 2, body: {} },
      }], { storeId: 's1', store_uid: uid, schema_version: 5, rev_epoch: 'ep-ec2', acl_epoch: 1, head_seq: 21 });
      await rc.request(base, { method: 'POST', body: qB });
      await rc.request(base, { method: 'POST', body: qT1 });
      await rc.request(base, { method: 'POST', body: qT2 });
      assert.equal(netBodies.length, 0, 'unrelated tag b and trees t1/t2 stay 0-net fresh');
      await rc.request(base, { method: 'POST', body: qA });
      assert.equal(netBodies.length, 1, 'tag-dropping node.put invalidates tagged_page(tag: a)');
      netBodies.length = 0;

      // (2b) edge.put targeting dst: "node:t1" (node: prefix stripped) invalidates t1 ONLY, leaving t2 fresh.
      seq = 22;
      await rc.applyStoreEvents([{
        seq: 22, kind: 'edge.put', target: 'node:t1',
        payload: { src: 'r3', dst: 'node:t1', kind: 'replies_to' },
      }], { storeId: 's1', store_uid: uid, schema_version: 5, rev_epoch: 'ep-ec2', acl_epoch: 1, head_seq: 22 });
      await rc.request(base, { method: 'POST', body: qT2 });
      assert.equal(netBodies.length, 0, 'unrelated tree t2 stays 0-net fresh on edge.put to node:t1');
      await rc.request(base, { method: 'POST', body: qT1 });
      assert.equal(netBodies.length, 1, 'edge.put(dst: node:t1) invalidates incoming_tree(t1)');
      netBodies.length = 0;

      // (2c) Descendant node.put on r1 invalidates t1 ONLY, leaving t2 fresh.
      seq = 23;
      await rc.applyStoreEvents([{
        seq: 23, kind: 'node.put', target: 'r1',
        payload: { id: 'r1', tags: ['message'], version: 2, body: { text: 'edited' } },
      }], { storeId: 's1', store_uid: uid, schema_version: 5, rev_epoch: 'ep-ec2', acl_epoch: 1, head_seq: 23 });
      await rc.request(base, { method: 'POST', body: qT2 });
      assert.equal(netBodies.length, 0, 'unrelated tree t2 stays 0-net fresh on descendant r1 edit');
      await rc.request(base, { method: 'POST', body: qT1 });
      assert.equal(netBodies.length, 1, 'descendant node.put(r1) invalidates incoming_tree(t1)');
      netBodies.length = 0;

      // (2d) Missing tags on node.put fails closed (invalidates tag pages conservatively).
      seq = 24;
      await rc.applyStoreEvents([{
        seq: 24, kind: 'node.put', target: 'n-unknown',
        payload: { id: 'n-unknown', version: 2 },
      }], { storeId: 's1', store_uid: uid, schema_version: 5, rev_epoch: 'ep-ec2', acl_epoch: 1, head_seq: 24 });
      await rc.request(base, { method: 'POST', body: qB });
      assert.equal(netBodies.length, 1, 'missing tags on node.put invalidates tagged_page conservatively');
      netBodies.length = 0;

      // (2e) has_more: true blocks 0-net fresh until caught up.
      await rc.applyStoreEvents({
        store_uid: uid, schema_version: 5, rev_epoch: 'ep-ec2', acl_epoch: 1,
        since_seq: 24, head_seq: 30, events_floor_seq: 0, next_since: 26,
        has_more: true, truncated: false, resync_required: false, events: [],
      }, { storeId: 's1' });
      await rc.request(base, { method: 'POST', body: qT2 });
      assert.equal(netBodies.length, 1, 'has_more: true must block 0-net serve');
      rc.dispose();
      l2.dispose();
    }

    // (3) Edge Case 3: rev_epoch rotation, acl_epoch advance, acl_changed (blocks 0-net & offline, no full IDB wipe),
    //     401 -> purgeAuth, 403/404 -> L1+L2 eviction, and store_uid/schema_version fence reset.
    {
      const idb = createMemIdb().factory;
      const l2 = mkL2('s8b-ec3', 'default', idb);
      let online = true;
      let revEpoch = 'ep-3a';
      let aclEpoch = 1;
      let statusMode: 200 | 304 | 401 | 403 | 404 = 200;
      let fenceResets = 0;
      let authPurges = 0;
      const seenInm: Array<string | null> = [];
      const qBody = JSON.stringify({ op: 'tagged_page', query: { tag: 'sec', limit: 10 } });
      const qOther = JSON.stringify({ op: 'tagged_page', query: { tag: 'keep', limit: 10 } });

      const rc = oc.createReadCache({
        l2,
        isOnline: () => online,
        scheduleIdle: (cb) => { const t = setTimeout(cb, 0); return () => clearTimeout(t); },
        onFenceReset: () => { fenceResets += 1; },
        onAuthPurged: () => { authPurges += 1; },
        transport: async (_url, init) => {
          const inm = new Headers(init?.headers).get('if-none-match');
          seenInm.push(inm);
          if (statusMode === 401) return v1Res({ error: 'unauthorized' }, { status: 401 });
          if (statusMode === 403) return v1Res({ error: 'forbidden' }, { status: 403 });
          if (statusMode === 404) return v1Res({ error: 'not found' }, { status: 404 });
          const et = makeWeakEtag('query', uid, vs, 10, aclEpoch, 'sec', revEpoch);
          if (statusMode === 304 && weakMatch(inm, et)) {
            return v1Res(null, { status: 304, etag: et, revEpoch, storeUid: uid, schemaVersion: 5, seq: 30 });
          }
          return v1Res({ result: { items: [], exhausted: true } }, {
            etag: et, revEpoch, storeUid: uid, schemaVersion: 5, seq: 30,
          });
        },
      });
      await rc.applyStoreEvents({
        store_uid: uid, schema_version: 5, rev_epoch: revEpoch, acl_epoch: aclEpoch,
        head_seq: 30, has_more: false, resync_required: false, events: [],
      });
      await rc.request(`${v1Pfx}/query`, { method: 'POST', body: qBody });
      await rc.request(`${v1Pfx}/query`, { method: 'POST', body: qOther });
      await rc.flushIdle();
      const l2BeforeAcl = (await l2.stats()).pages.count;
      assert.ok(l2BeforeAcl >= 2);

      // (3a) acl_epoch bump forces conditional revalidation WITHOUT wiping IDB.
      seenInm.length = 0;
      aclEpoch = 2;
      await rc.applyStoreEvents({
        store_uid: uid, schema_version: 5, rev_epoch: revEpoch, acl_epoch: 2,
        head_seq: 31, has_more: false, resync_required: false, events: [],
      });
      assert.equal((await l2.stats()).pages.count, l2BeforeAcl, 'acl_epoch bump must not wipe whole IDB');
      const rAclReval = await rc.request(`${v1Pfx}/query`, { method: 'POST', body: qBody });
      assert.equal(rAclReval.status, 200);
      assert.equal(seenInm.length, 1, 'acl_epoch bump forces conditional network revalidation');
      assert.ok(seenInm[0]?.includes(':1:'), 'sends prior ETag on conditional revalidation');

      // (3b) resync_reason === 'acl_changed' blocks BOTH 0-net AND offline serve until revalidated, without wiping IDB.
      aclEpoch = 3;
      await rc.applyStoreEvents({
        store_uid: uid, schema_version: 5, rev_epoch: revEpoch, acl_epoch: 3,
        head_seq: 32, has_more: false, resync_required: true, resync_reason: 'acl_changed', events: [],
      });
      assert.equal((await l2.stats()).pages.count, l2BeforeAcl, 'acl_changed must not wipe whole IDB');
      online = false;
      seenInm.length = 0;
      // Offline request MUST NOT return cached offline response; it must reach transport (fail/network).
      const rBlockedOffline = await rc.request(`${v1Pfx}/query`, { method: 'POST', body: qOther });
      assert.equal(seenInm.length, 1, 'acl_changed blocks offline serve until revalidated');
      assert.notEqual(rBlockedOffline.headers.get('x-imp-read-cache'), 'offline');
      online = true;

      // (3c) rev_epoch rotation drops stale If-None-Match and blocks 0-net fresh.
      seenInm.length = 0;
      revEpoch = 'ep-3b';
      await rc.applyStoreEvents({
        store_uid: uid, schema_version: 5, rev_epoch: revEpoch, acl_epoch: 3,
        head_seq: 33, has_more: false, resync_required: false, events: [],
      });
      await rc.request(`${v1Pfx}/query`, { method: 'POST', body: qBody });
      assert.equal(seenInm.length, 1, 'rev_epoch rotation blocks 0-net fresh');
      assert.equal(seenInm[0], null, 'rev_epoch rotation drops stale If-None-Match');
      await rc.flushIdle();

      // (3d) 403 and 404 evict L1 + L2.
      statusMode = 403;
      const r403 = await rc.request(`${v1Pfx}/query`, {
        method: 'POST',
        headers: { [oc.FORCE_REVALIDATE_HEADER]: '1' },
        body: qBody,
      });
      assert.equal(r403.status, 403);
      seenInm.length = 0;
      statusMode = 200;
      await rc.request(`${v1Pfx}/query`, { method: 'POST', body: qBody });
      assert.equal(seenInm[0], null, '403 evicted L1+L2 so next request has no If-None-Match');
      await rc.flushIdle();
      statusMode = 404;
      const r404 = await rc.request(`${v1Pfx}/query`, {
        method: 'POST',
        headers: { [oc.FORCE_REVALIDATE_HEADER]: '1' },
        body: qBody,
      });
      assert.equal(r404.status, 404);
      seenInm.length = 0;
      statusMode = 200;
      await rc.request(`${v1Pfx}/query`, { method: 'POST', body: qBody });
      assert.equal(seenInm[0], null, '404 evicted L1+L2');

      // (3e) store_uid mismatch triggers fence reset; 401 triggers purgeAuth.
      const prevFence = fenceResets;
      await rc.applyStoreEvents({
        store_uid: uid2, schema_version: 5, rev_epoch: 'ep-3c', acl_epoch: 1,
        head_seq: 1, has_more: false, resync_required: false, events: [],
      });
      assert.equal(fenceResets, prevFence + 1, 'store_uid mismatch triggers fence reset');

      statusMode = 401;
      const r401 = await rc.request(`${v1Pfx}/query`, { method: 'POST', body: qBody });
      assert.equal(r401.status, 401);
      assert.equal(authPurges, 1, '401 triggers purgeAuth');
      rc.dispose();
      l2.dispose();
    }

    // (4) Edge Case 4: seedIncomingTrees parity, archive tier (0 L1), missing eviction & fence rejection.
    {
      const idb = createMemIdb().factory;
      const l2 = mkL2('s8b-ec4', 'default', idb);
      let netCount = 0;
      const seenInm: Array<string | null> = [];
      const etT1 = makeWeakEtag('query', uid, vs, 42, 1, 'seed-t1');
      const etT2 = makeWeakEtag('query', uid, vs, 42, 1, 'seed-t2');
      const rc = oc.createReadCache({
        l2,
        scheduleIdle: (cb) => { const t = setTimeout(cb, 0); return () => clearTimeout(t); },
        transport: async (_url, init) => {
          netCount += 1;
          const inm = new Headers(init?.headers).get('if-none-match');
          seenInm.push(inm);
          if (weakMatch(inm, etT1)) {
            return v1Res(null, { status: 304, etag: etT1, revEpoch: 'ep-seed', storeUid: uid, schemaVersion: 6, seq: 45 });
          }
          return v1Res({ result: { items: [], has_more: false } }, {
            etag: etT2, revEpoch: 'ep-seed', storeUid: uid, schemaVersion: 6, seq: 45,
          });
        },
      });
      await rc.applyStoreEvents({
        store_uid: uid, schema_version: 6, rev_epoch: 'ep-seed', acl_epoch: 1,
        head_seq: 42, has_more: false, resync_required: false, events: [],
      });

      const batchQuery = {
        root_ids: ['th-seed-1', 'th-seed-2', 'th-gone'],
        edge_kinds: ['replies_to'],
        exclusion: { exclude_tags: ['superseded'] },
        limit: 75,
      };
      const seedRes = await rc.seedIncomingTrees({
        store_uid: uid,
        schema_version: 6,
        rev_epoch: 'ep-seed',
        acl_epoch: 1,
        head_seq: 42,
        trees: [
          {
            root_id: 'th-seed-1',
            result: {
              items: [{
                edge: { src: 'rep-1', dst: 'node:th-seed-1', kind: 'replies_to', created_at: 100 },
                node: { id: 'rep-1', tags: ['message'], owner: 'human:alice', body: { text: 'seeded' }, version: 1, updated_at: 100 },
              }],
              has_more: false,
            },
            etag: etT1,
            body_truncated: false,
          },
          {
            root_id: 'th-seed-2',
            result: { items: [], has_more: false },
            etag: etT2,
            body_truncated: true,
          },
        ],
        missing: [],
        has_more: false,
        truncated: false,
        remaining_root_ids: [],
      }, batchQuery, { tier: 'archive', promoteL1: false });
      assert.equal(seedRes.seeded, 2);
      assert.equal(seedRes.rejected, false);
      assert.equal(rc.l1Bytes, 0, 'archive seed with promoteL1: false adds 0 ReadCache L1 bytes');
      assert.equal(rc.stats().l1Entries, 0, 'archive seed adds 0 ReadCache L1 entries');
      assert.equal(l2.l1Bytes, 0, 'archive seed adds 0 OfflineCache L1 bytes');

      // Single incoming_tree POST with differing key order, whitespace around root_id, and explicit default fields hits 0-net L2!
      const singleT1 = JSON.stringify({
        query: {
          limit: 75,
          root_id: ' th-seed-1 ',
          before_ts: null,
          before_id: null,
          include_tag_entries: false,
          max_nodes: 2000,
          exclusion: { exclude_tags: ['superseded'], conditional_exclude_tags: [], unless_tag: null },
          edge_kinds: ['replies_to'],
        },
        fields: [],
        max_body_bytes: null,
        op: 'incoming_tree',
      });
      const hitT1 = await rc.request(`${v1Pfx}/query`, { method: 'POST', body: singleT1 });
      assert.equal(netCount, 0, 'seeded incoming_tree serves 0-net when caught up');
      assert.equal(hitT1.headers.get('x-imp-read-cache'), 'l2');
      assert.equal(hitT1.headers.get('etag'), etT1);
      assert.equal(hitT1.headers.get('x-imp-rev-epoch'), 'ep-seed');
      assert.equal(hitT1.headers.get('x-imp-store-uid'), uid);
      assert.equal(hitT1.headers.get('x-imp-store-schema-version'), '6');
      assert.equal(hitT1.headers.get('x-imp-store-seq'), '42');
      const hitT1Json = await hitT1.json() as Record<string, unknown>;
      assert.equal('body_truncated' in hitT1Json, false, 'handlers.rs omits body_truncated when false');
      assert.equal(((hitT1Json['result'] as { items: Array<{ node: { id: string } }> }).items[0]?.node.id), 'rep-1');

      // body_truncated: true preserves exact handlers.rs envelope.
      const singleT2 = JSON.stringify({
        op: 'incoming_tree',
        query: { root_id: 'th-seed-2', edge_kinds: ['replies_to'], exclusion: { exclude_tags: ['superseded'] }, limit: 75 },
      });
      const hitT2 = await rc.request(`${v1Pfx}/query`, { method: 'POST', body: singleT2 });
      assert.equal(netCount, 0);
      assert.equal(((await hitT2.json()) as { body_truncated?: boolean }).body_truncated, true);

      // When invalidated (stale), seeded ETag is sent on If-None-Match -> 304!
      await rc.applyStoreEvents([{
        seq: 43, kind: 'edge.put', target: 'node:th-seed-1',
        payload: { src: 'rep-2', dst: 'node:th-seed-1', kind: 'replies_to' },
      }], { store_uid: uid, schema_version: 6, rev_epoch: 'ep-seed', acl_epoch: 1, head_seq: 43 });
      const revalT1 = await rc.request(`${v1Pfx}/query`, { method: 'POST', body: singleT1 });
      assert.equal(netCount, 1);
      assert.equal(seenInm[0], etT1, 'stale seeded entry sends seeded ETag on If-None-Match');
      assert.equal(revalT1.headers.get('x-imp-read-cache'), '304');
      assert.equal(revalT1.headers.get('x-imp-store-seq'), '45');

      // Evicting missing root removes it from both L1 and L2.
      const evRes = await rc.seedIncomingTrees({
        store_uid: uid, schema_version: 6, rev_epoch: 'ep-seed', acl_epoch: 1, head_seq: 45,
        trees: [], missing: ['th-seed-2'], has_more: false, truncated: false, remaining_root_ids: [],
      }, batchQuery);
      assert.equal(evRes.evicted, 1);
      netCount = 0;
      seenInm.length = 0;
      await rc.request(`${v1Pfx}/query`, { method: 'POST', body: singleT2 });
      assert.equal(netCount, 1, 'evicted missing root must not serve cached entry');
      assert.equal(seenInm[0], null, 'evicted missing root cleared from L1+L2');

      // Fence mismatches (store_uid, rev_epoch, viewer_scope) are rejected without touching existing entries.
      const badUid = await rc.seedIncomingTrees({
        store_uid: uid2, schema_version: 6, rev_epoch: 'ep-seed', acl_epoch: 1, head_seq: 50,
        trees: [{ root_id: 'th-seed-1', result: { items: [], has_more: false }, etag: makeWeakEtag('query', uid2, vs, 50, 1, 'bad'), body_truncated: false }],
        missing: ['th-seed-1'], has_more: false, truncated: false, remaining_root_ids: [],
      }, batchQuery);
      assert.equal(badUid.rejected, true);
      assert.equal(badUid.seeded, 0);
      assert.equal(badUid.evicted, 0);

      const badEpoch = await rc.seedIncomingTrees({
        store_uid: uid, schema_version: 6, rev_epoch: 'ep-wrong', acl_epoch: 1, head_seq: 50,
        trees: [{ root_id: 'th-seed-1', result: { items: [], has_more: false }, etag: etT1, body_truncated: false }],
        missing: ['th-seed-1'], has_more: false, truncated: false, remaining_root_ids: [],
      }, batchQuery);
      assert.equal(badEpoch.rejected, true);

      const badViewer = await rc.seedIncomingTrees({
        store_uid: uid, schema_version: 6, rev_epoch: 'ep-seed', acl_epoch: 1, head_seq: 50,
        trees: [{ root_id: 'th-seed-1', result: { items: [], has_more: false }, etag: makeWeakEtag('query', uid, vsOther, 50, 1, 'v'), body_truncated: false }],
        missing: [], has_more: false, truncated: false, remaining_root_ids: [],
      }, batchQuery);
      assert.equal(badViewer.seeded, 0);
      assert.equal(badViewer.rejected, true);
      rc.dispose();
      l2.dispose();
    }

    // (5) Edge Case 5: response Cache-Control: no-store (GET + POST), init.cache === 'no-store' (POST only),
    //     non-cacheable ops (AfterCursor, events_page, incoming_trees), x-imp-force-revalidate stripping,
    //     and untrusted cross-origin POST /api/v1/query passthrough.
    {
      const l2 = mkL2('s8b-ec5', 'default');
      const seen: Array<{ url: string; method: string; forceHdr: string | null }> = [];
      let getNoStoreCalls = 0;
      let getInitNoStoreCalls = 0;
      let postNoStoreCalls = 0;
      const rc = oc.createReadCache({
        l2,
        scheduleIdle: (cb) => { const t = setTimeout(cb, 0); return () => clearTimeout(t); },
        transport: async (url, init) => {
          const m = (init?.method ?? 'GET').toUpperCase();
          const h = new Headers(init?.headers);
          seen.push({ url, method: m, forceHdr: h.get(oc.FORCE_REVALIDATE_HEADER) });
          if (url.startsWith('https://untrusted.example/')) {
            return v1Res({ ok: 'cross-origin' }, { etag: makeWeakEtag('query', uid, vs, 1, 1, 'x'), revEpoch: 'ep-x', storeUid: uid, schemaVersion: 5, seq: 1 });
          }
          if (m === 'GET' && url.includes('/api/waiting')) {
            getNoStoreCalls += 1;
            return v1Res({ items: [] }, { etag: makeWeakEtag('waiting', uid, vs, 1, 0, 'w'), cacheControl: 'private, no-store' });
          }
          if (m === 'GET' && url.includes('/api/tasks')) {
            getInitNoStoreCalls += 1;
            return jsonRes({ tasks: [] }, makeWeakEtag('tasks', uid, vs, 1, 0, 't'));
          }
          const b = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
          if (b['op'] === 'read' && b['read'] === 'AfterCursor') {
            return v1Res({ result: { AfterCursor: 12 } }, { cacheControl: 'no-store', revEpoch: 'ep-5', storeUid: uid, schemaVersion: 5, seq: 12 });
          }
          if (b['op'] === 'events_page' || b['op'] === 'incoming_trees') {
            return v1Res({ result: { store_uid: uid, schema_version: 5, rev_epoch: 'ep-5', acl_epoch: 1, head_seq: 12, events: [], trees: [], missing: [] } }, {
              etag: makeWeakEtag('query', uid, vs, 12, 1, String(b['op'])), revEpoch: 'ep-5', storeUid: uid, schemaVersion: 5, seq: 12,
            });
          }
          if (b['op'] === 'tagged_page' && (b['query'] as Record<string, unknown>)['tag'] === 'nostore') {
            postNoStoreCalls += 1;
            return v1Res({ result: { items: [], exhausted: true } }, {
              etag: makeWeakEtag('query', uid, vs, 12, 1, 'ns'),
              revEpoch: 'ep-5', storeUid: uid, schemaVersion: 5, seq: 12, cacheControl: 'no-store',
            });
          }
          return v1Res({ result: { items: [], exhausted: true } }, {
            etag: makeWeakEtag('query', uid, vs, 12, 1, 'ok'),
            revEpoch: 'ep-5', storeUid: uid, schemaVersion: 5, seq: 12,
          });
        },
      });
      rc.noteSseConnected('default', { headSeq: 12, bootId: 'b-5', revEpoch: 'ep-5' });
      rc.applyBootPayload({
        as_of_seq: 12, store_uid: uid, schema_version: 5, rev_epoch: 'ep-5',
        domain_revs: { waiting: 1, tasks: 1, settings: 0, plugins: 0, 'plugins:gate': 0 },
        viewer_revs: {}, chrome_summary: null, active_seed: null,
      }, { etag: makeWeakEtag('boot', uid, vs, 12, 0) });
      await rc.applyStoreEvents({
        store_uid: uid, schema_version: 5, rev_epoch: 'ep-5', acl_epoch: 1,
        head_seq: 12, has_more: false, resync_required: false, events: [],
      });

      // Response Cache-Control: no-store is never cached on GET or POST.
      await rc.request('/api/waiting');
      await rc.request('/api/waiting');
      assert.equal(getNoStoreCalls, 2, 'GET response Cache-Control: no-store must never be cached');
      assert.equal(rc.peek('/api/waiting'), null);

      // Monolith GET with init.cache: 'no-store' still caches normally (flywheel/ui/index.ts compat).
      await rc.request('/api/tasks', { cache: 'no-store' });
      await rc.request('/api/tasks', { cache: 'no-store' });
      assert.equal(getInitNoStoreCalls, 1, 'monolith GET ignores init.cache: no-store');

      // POST /api/v1/query response Cache-Control: no-store is never cached.
      const nsBody = JSON.stringify({ op: 'tagged_page', query: { tag: 'nostore', limit: 5 } });
      await rc.request(`${v1Pfx}/query`, { method: 'POST', body: nsBody });
      await rc.request(`${v1Pfx}/query`, { method: 'POST', body: nsBody });
      assert.equal(postNoStoreCalls, 2, 'POST response Cache-Control: no-store must never be cached');

      // POST /api/v1/query with init.cache: 'no-store' bypasses cache without storing in L2.
      await rc.flushIdle();
      const okBody = JSON.stringify({ op: 'tagged_page', query: { tag: 'ok-ns', limit: 5 } });
      const beforeL2 = (await l2.stats()).pages.count;
      await rc.request(`${v1Pfx}/query`, { method: 'POST', cache: 'no-store', body: okBody });
      await rc.flushIdle();
      assert.equal((await l2.stats()).pages.count, beforeL2, 'POST init.cache: no-store must not store in L2');

      // AfterCursor, events_page, and incoming_trees batches are never stored in L2.
      await rc.request(`${v1Pfx}/read`, { method: 'POST', body: JSON.stringify({ op: 'read', read: 'AfterCursor' }) });
      await rc.request(`${v1Pfx}/query`, { method: 'POST', body: JSON.stringify({ op: 'events_page', query: { since_seq: 0 } }) });
      await rc.request(`${v1Pfx}/query`, { method: 'POST', body: JSON.stringify({ op: 'incoming_trees', query: { root_ids: ['t1'] } }) });
      await rc.flushIdle();
      assert.equal((await l2.stats()).pages.count, beforeL2, 'AfterCursor, events_page & incoming_trees must never store in L2');

      // x-imp-force-revalidate is stripped on outbound POST /api/v1/*.
      seen.length = 0;
      await rc.request(`${v1Pfx}/query`, {
        method: 'POST',
        headers: { [oc.FORCE_REVALIDATE_HEADER]: '1' },
        body: okBody,
      });
      assert.equal(seen.length, 1);
      assert.equal(seen[0]!.forceHdr, null, 'x-imp-force-revalidate must be stripped before send on POST /api/v1/*');

      // Untrusted cross-origin POST /api/v1/query passes through uncached and does not dirty monolith state.
      await rc.flushIdle();
      seen.length = 0;
      const beforeCrossL2 = (await l2.stats()).pages.count;
      await rc.request(`https://untrusted.example${v1Pfx}/query`, { method: 'POST', body: okBody });
      await rc.request(`https://untrusted.example${v1Pfx}/query`, { method: 'POST', body: okBody });
      await rc.flushIdle();
      assert.equal(seen.length, 2, 'untrusted cross-origin POST /api/v1/query passes through uncached');
      assert.equal((await l2.stats()).pages.count, beforeCrossL2, 'untrusted cross-origin POST never stored in L2');
      assert.equal(rc.isUrlFresh('/api/tasks'), true, 'untrusted cross-origin POST never dirties monolith entries');
      rc.dispose();
      l2.dispose();
    }
  });

  it('17. pre-boot in-flight GETs snapshot candidate narrow deps (plugins:gate, channels:registry, plugin:swarm:wakes) while keeping fail-closed boundaries', async () => {
    const uid = '01960000-0000-7000-8000-00000000c824';
    const vs = 'u_1122334455667788';
    const settingsUrl = '/api/settings?view=values';
    const pluginsUrl = '/api/plugins';
    const threadUrl = '/api/feed?thread_root_id=t1&limit=75';
    const headUrl = '/api/feed?channel=main&limit=75';
    const curUrl = '/api/feed?channel=main&limit=75&before_ts=100&before_id=m1';
    const canon = (u: string) => oc.classifyReadRoute(u)!.canonicalUrl;
    const mkGate = () => {
      let release!: () => void;
      const p = new Promise<void>((r) => { release = r; });
      return { p, release };
    };
    const mkL2 = (instanceId: string) =>
      oc.createOfflineCache({ idb: idbMod.createIdbStorage({ instanceId, principalHash: 'ph-824', storeId: 'default', indexedDB: createMemIdb().factory }) });
    const bootPayload = (seq: number, revs: Record<string, number>, epoch = 'ep-824'): BootResponsePayload => ({
      as_of_seq: seq,
      store_uid: uid,
      schema_version: 7,
      rev_epoch: epoch,
      domain_revs: { ...revs },
      viewer_revs: { settings: 0, plugins: 0, 'thread:t1': 0, 'feed:main': 0, channels: 0 },
      chrome_summary: null,
      active_seed: null,
    });

    // Edge Case 1: In-flight /api/boot populates narrow keys before GET settles (zero & non-zero revs).
    for (const [label, gateRev, regRev, wakesRev] of [
      ['zero-gate', 0, 2, 3],
      ['nonzero-all', 5, 7, 9],
    ] as const) {
      const revs: Record<string, number> = {
        settings: 0,
        plugins: gateRev,
        'plugins:gate': gateRev,
        channels: regRev,
        'channels:registry': regRev,
        'thread:t1': 1,
        'feed:main': 4,
        'plugin:swarm:wakes': wakesRev,
      };
      const bootGate = mkGate();
      const bootStarted = mkGate();
      const getGates = new Map<string, ReturnType<typeof mkGate>>([
        [canon(settingsUrl), mkGate()],
        [canon(threadUrl), mkGate()],
        [canon(headUrl), mkGate()],
      ]);
      const getStarted = new Map<string, ReturnType<typeof mkGate>>([
        [canon(settingsUrl), mkGate()],
        [canon(threadUrl), mkGate()],
        [canon(headUrl), mkGate()],
      ]);
      const hits: string[] = [];
      const rc = oc.createReadCache({
        transport: async (url) => {
          const u = new URL(url, 'http://imp.local');
          if (u.pathname === '/api/boot') {
            hits.push(`${u.pathname}${u.search}`);
            bootStarted.release();
            await bootGate.p;
            return jsonRes(bootPayload(10, revs), makeWeakEtag('boot', uid, vs, 10, 0));
          }
          const rd = oc.classifyReadRoute(url)!;
          hits.push(rd.canonicalUrl);
          getStarted.get(rd.canonicalUrl)?.release();
          await getGates.get(rd.canonicalUrl)?.p;
          return jsonRes({ ok: true, d: rd.domain }, makeWeakEtag(rd.domain, uid, vs, revs[rd.domain] ?? 0, 0, label));
        },
      });
      rc.noteSseConnected('default', { headSeq: 10, bootId: `b-ec1-${label}`, revEpoch: 'ep-824' });
      const bootP = rc.fetchBoot({ view: 'tasks' });
      await bootStarted.p;
      const gSettings = rc.request(settingsUrl);
      const gThread = rc.request(threadUrl);
      const gHead = rc.request(headUrl);
      await Promise.all([...getStarted.values()].map((g) => g.p));
      bootGate.release();
      const br = await bootP;
      assert.equal(br.ok, true, `${label}: boot ok`);
      for (const g of getGates.values()) g.release();
      await Promise.all([gSettings, gThread, gHead]);

      assert.equal(rc.isUrlFresh(settingsUrl), true, `${label}: settings fresh after pre-boot GET + boot plugins:gate=${gateRev}`);
      assert.equal(rc.isUrlFresh(threadUrl), true, `${label}: thread fresh after pre-boot GET + boot channels:registry=${regRev}`);
      assert.equal(rc.isUrlFresh(headUrl), true, `${label}: feed head fresh after pre-boot GET + boot plugin:swarm:wakes=${wakesRev}`);
      const beforeRevisit = hits.length;
      const r1 = await rc.request(settingsUrl);
      const r2 = await rc.request(threadUrl);
      const r3 = await rc.request(headUrl);
      assert.equal(hits.length, beforeRevisit, `${label}: 0 HTTP GETs on revisit`);
      assert.equal(r1.headers.get('x-imp-read-cache'), 'l1');
      assert.equal(r2.headers.get('x-imp-read-cache'), 'l1');
      assert.equal(r3.headers.get('x-imp-read-cache'), 'l1');
      rc.dispose();
    }

    // Edge Case 2: Concurrent SSE domain_rev bump mid-flight (normal increment + resync setting 0 when absent).
    for (const [narrowKey, targetUrl, mode] of [
      ['plugins:gate', settingsUrl, 'bump'],
      ['channels:registry', threadUrl, 'bump'],
      ['plugin:swarm:wakes', headUrl, 'bump'],
      ['plugins:gate', settingsUrl, 'resync-zero'],
      ['channels:registry', threadUrl, 'resync-zero'],
      ['plugin:swarm:wakes', headUrl, 'resync-zero'],
    ] as const) {
      const revs: Record<string, number> = {
        settings: 0,
        plugins: 0,
        'plugins:gate': 0,
        channels: 0,
        'channels:registry': 0,
        'thread:t1': 1,
        'feed:main': 1,
        'plugin:swarm:wakes': 0,
      };
      const bootGate = mkGate();
      const bootStarted = mkGate();
      const getGate = mkGate();
      const getStarted = mkGate();
      const seen: Array<{ url: string; inm: string | null }> = [];
      let getCount = 0;
      const rc = oc.createReadCache({
        transport: async (url, init) => {
          const u = new URL(url, 'http://imp.local');
          const key = `${u.pathname}${u.search}`;
          const inm = new Headers(init?.headers).get('if-none-match');
          seen.push({ url: key, inm });
          if (u.pathname === '/api/boot') {
            bootStarted.release();
            await bootGate.p;
            return jsonRes(bootPayload(20, revs), makeWeakEtag('boot', uid, vs, 20, 0));
          }
          getCount += 1;
          if (getCount === 1) {
            getStarted.release();
            await getGate.p;
          }
          const d = oc.classifyReadRoute(url)!.domain;
          return jsonRes({ ok: true, n: getCount }, makeWeakEtag(d, uid, vs, revs[d] ?? 0, 0, `c${getCount}`));
        },
      });
      rc.noteSseConnected('default', { headSeq: 20, bootId: `b-ec2-${narrowKey}-${mode}`, revEpoch: 'ep-824' });
      const bootP = rc.fetchBoot({ view: 'tasks' });
      await bootStarted.p;
      const getP = rc.request(targetUrl);
      await getStarted.p;

      if (mode === 'resync-zero') {
        // Resync sets 0 while key is absent from b.dr -> bumps b.dc before /api/boot commits.
        rc.applyDomainRevEvent({
          store_id: 'default',
          store_uid: uid,
          as_of_seq: 20,
          resync: true,
          revs: { ...revs, [narrowKey]: 0 },
        });
        bootGate.release();
        await bootP;
      } else {
        bootGate.release();
        await bootP;
        revs[narrowKey] = 1;
        rc.applyDomainRevEvent({
          store_id: 'default',
          store_uid: uid,
          as_of_seq: 21,
          revs: { [narrowKey]: 1 },
        });
      }
      getGate.release();
      await getP;

      assert.equal(rc.isUrlFresh(targetUrl), false, `${narrowKey} (${mode}): concurrent SSE dc bump must fail closed`);
      seen.length = 0;
      await rc.request(targetUrl);
      assert.equal(seen.length, 1, `${narrowKey} (${mode}): 1 conditional revalidation GET`);
      assert.ok(seen[0]!.inm?.startsWith('W/"'), `${narrowKey} (${mode}): revalidation carries If-None-Match`);
      assert.equal(rc.isUrlFresh(targetUrl), true, `${narrowKey} (${mode}): fresh after conditional revalidation`);
      rc.dispose();
    }

    // Edge Case 3: Post-boot (b.ok === true) or no-boot-in-flight (!b.bf) narrow-key introduction stays fail-closed.
    for (const [narrowKey, targetUrl, mode] of [
      ['plugins:gate', settingsUrl, 'post-boot-midflight'],
      ['channels:registry', threadUrl, 'post-boot-midflight'],
      ['plugin:swarm:wakes', headUrl, 'post-boot-midflight'],
      ['plugins:gate', settingsUrl, 'no-boot-midflight'],
      ['channels:registry', threadUrl, 'no-boot-midflight'],
      ['plugin:swarm:wakes', headUrl, 'no-boot-midflight'],
    ] as const) {
      const baseRevs: Record<string, number> = {
        settings: 1,
        plugins: 1,
        channels: 1,
        'thread:t1': 1,
        'feed:main': 1,
      };
      const getGate = mkGate();
      const getStarted = mkGate();
      const seen: Array<{ inm: string | null }> = [];
      let getCount = 0;
      const rc = oc.createReadCache({
        transport: async (url, init) => {
          getCount += 1;
          seen.push({ inm: new Headers(init?.headers).get('if-none-match') });
          if (getCount === 1) {
            getStarted.release();
            await getGate.p;
          }
          const d = oc.classifyReadRoute(url)!.domain;
          return jsonRes({ ok: true, n: getCount }, makeWeakEtag(d, uid, vs, baseRevs[d] ?? 0, 0, `m${getCount}`));
        },
      });
      rc.noteSseConnected('default', { headSeq: 30, bootId: `b-ec3-${narrowKey}-${mode}`, revEpoch: 'ep-824' });
      if (mode === 'post-boot-midflight') {
        rc.applyBootPayload(bootPayload(30, baseRevs), { etag: makeWeakEtag('boot', uid, vs, 30, 0) });
      }
      const getP = rc.request(targetUrl);
      await getStarted.p;
      // Introduce narrow key via applyBootPayload (no b.dc increment) while GET is mid-flight.
      rc.applyBootPayload(
        bootPayload(31, { ...baseRevs, [narrowKey]: 0 }),
        { etag: makeWeakEtag('boot', uid, vs, 31, 0) },
      );
      getGate.release();
      await getP;

      assert.equal(rc.isUrlFresh(targetUrl), false, `${narrowKey} (${mode}): narrow key introduced outside !b.ok&&b.bf stays fail-closed`);
      seen.length = 0;
      await rc.request(targetUrl);
      assert.equal(seen.length, 1, `${narrowKey} (${mode}): revalidates once`);
      assert.ok(seen[0]!.inm?.startsWith('W/"'), `${narrowKey} (${mode}): sends If-None-Match`);
      assert.equal(rc.isUrlFresh(targetUrl), true, `${narrowKey} (${mode}): fresh after revalidation`);
      rc.dispose();
    }

    // Edge Case 3b: Narrow key enters b.dr AFTER caching (post-boot) for all 3 narrow keys -> fail-closed, 1 reval, then fresh.
    for (const [narrowKey, targetUrl] of [
      ['plugins:gate', settingsUrl],
      ['channels:registry', threadUrl],
      ['plugin:swarm:wakes', headUrl],
    ] as const) {
      const baseRevs: Record<string, number> = {
        settings: 1, plugins: 1, channels: 1, 'thread:t1': 1, 'feed:main': 1,
      };
      let calls = 0;
      const rc = oc.createReadCache({
        transport: async (url) => {
          calls += 1;
          const d = oc.classifyReadRoute(url)!.domain;
          return jsonRes({ ok: true, n: calls }, makeWeakEtag(d, uid, vs, baseRevs[d] ?? 0, 0, `ac${calls}`));
        },
      });
      rc.noteSseConnected('default', { headSeq: 35, bootId: `b-ec3b-${narrowKey}`, revEpoch: 'ep-824' });
      rc.applyBootPayload(bootPayload(35, baseRevs), { etag: makeWeakEtag('boot', uid, vs, 35, 0) });
      await rc.request(targetUrl);
      assert.equal(rc.isUrlFresh(targetUrl), true, `${narrowKey} (after-caching): fresh before key enters b.dr`);
      rc.applyBootPayload(
        bootPayload(36, { ...baseRevs, [narrowKey]: 0 }),
        { etag: makeWeakEtag('boot', uid, vs, 36, 0) },
      );
      assert.equal(rc.isUrlFresh(targetUrl), false, `${narrowKey} (after-caching): fails closed when key enters b.dr`);
      const before = calls;
      await rc.request(targetUrl);
      assert.equal(calls, before + 1, `${narrowKey} (after-caching): revalidates once`);
      assert.equal(rc.isUrlFresh(targetUrl), true, `${narrowKey} (after-caching): fresh after revalidation`);
      rc.dispose();
    }

    // Edge Case 4: Reconnect after disc() with existing b.dr narrow key advancing during /api/boot.
    for (const [narrowKey, targetUrl, initRev, nextRev] of [
      ['plugins:gate', settingsUrl, 4, 5],
      ['channels:registry', threadUrl, 1, 2],
      ['plugin:swarm:wakes', headUrl, 1, 2],
    ] as const) {
      const revs: Record<string, number> = {
        settings: 2,
        plugins: 4,
        'plugins:gate': 4,
        channels: 1,
        'channels:registry': 1,
        'thread:t1': 2,
        'feed:main': 2,
        'plugin:swarm:wakes': 1,
      };
      let bootGate: ReturnType<typeof mkGate> | null = null;
      let bootStarted: ReturnType<typeof mkGate> | null = null;
      let getGate: ReturnType<typeof mkGate> | null = null;
      let getStarted: ReturnType<typeof mkGate> | null = null;
      const seen: Array<{ url: string; inm: string | null }> = [];
      const rc = oc.createReadCache({
        transport: async (url, init) => {
          const u = new URL(url, 'http://imp.local');
          const key = `${u.pathname}${u.search}`;
          seen.push({ url: key, inm: new Headers(init?.headers).get('if-none-match') });
          if (u.pathname === '/api/boot') {
            bootStarted?.release();
            if (bootGate) await bootGate.p;
            return jsonRes(bootPayload(45, revs), makeWeakEtag('boot', uid, vs, 45, 0));
          }
          getStarted?.release();
          if (getGate) await getGate.p;
          const d = oc.classifyReadRoute(url)!.domain;
          return jsonRes({ ok: true, r: revs[narrowKey] }, makeWeakEtag(d, uid, vs, revs[d] ?? 0, 0, `r${revs[narrowKey]}`));
        },
      });
      rc.noteSseConnected('default', { headSeq: 40, bootId: `b-ec4-${narrowKey}`, revEpoch: 'ep-824' });
      rc.applyBootPayload(bootPayload(40, revs), { etag: makeWeakEtag('boot', uid, vs, 40, 0) });
      await rc.request(targetUrl);
      assert.equal(rc.isUrlFresh(targetUrl), true, `${narrowKey}: initially fresh at rev ${initRev}`);

      // Simulate SSE drop (disc() sets b.ok = false while preserving b.dr) + reconnect boot advancing narrowKey.
      rc.noteSseDisconnect('default');
      rc.noteSseConnected('default', { headSeq: 45, bootId: `b-ec4-${narrowKey}`, revEpoch: 'ep-824' });
      bootGate = mkGate();
      bootStarted = mkGate();
      getGate = mkGate();
      getStarted = mkGate();
      const bootP = rc.fetchBoot({ view: 'tasks' });
      await bootStarted.p;
      const getP = rc.request(targetUrl);
      await getStarted.p;

      // Advance ONLY narrowKey in the reconnecting /api/boot response before GET settles.
      revs[narrowKey] = nextRev;
      bootGate.release();
      await bootP;
      getGate.release();
      await getP;

      assert.equal(rc.isUrlFresh(targetUrl), false, `${narrowKey}: sn.drs kept ${initRev}, so advancing to ${nextRev} fails closed`);
      bootGate = null; bootStarted = null; getGate = null; getStarted = null;
      seen.length = 0;
      await rc.request(targetUrl);
      assert.equal(seen.length, 1, `${narrowKey}: revalidates once after reconnect advance`);
      assert.ok(seen[0]!.inm?.startsWith('W/"'), `${narrowKey}: sends If-None-Match`);
      assert.equal(rc.isUrlFresh(targetUrl), true, `${narrowKey}: fresh after revalidation`);
      rc.dispose();
    }

    // Edge Case 5: Older server omitting narrow keys & route scoping (/api/plugins, thread, cursored feed).
    {
      // classifyReadRoute stays unchanged (no narrow keys injected into extraDomains).
      assert.deepEqual(oc.classifyReadRoute(settingsUrl)?.extraDomains, ['plugins']);
      assert.deepEqual(oc.classifyReadRoute(pluginsUrl)?.extraDomains, ['settings', 'shell']);
      assert.deepEqual(oc.classifyReadRoute(threadUrl)?.extraDomains, ['channels', 'plugins']);
      assert.deepEqual(oc.classifyReadRoute(curUrl)?.extraDomains, ['channels', 'plugins']);
      assert.equal(oc.classifyReadRoute(curUrl)?.viewerDomains.length, 1);
      assert.deepEqual(oc.classifyReadRoute(headUrl)?.extraDomains, ['channels', 'plugins']);
      assert.equal(oc.classifyReadRoute(headUrl)?.viewerDomains.length, 2);

      // (5a) Older server omits plugins:gate, channels:registry, plugin:swarm:wakes during in-flight pre-boot GETs.
      const legacyRevs: Record<string, number> = {
        settings: 1, shell: 1, plugins: 2, channels: 3, 'thread:t1': 1, 'feed:main': 2,
      };
      const l2Old = mkL2('ec5-old');
      const bootGate = mkGate();
      const bootStarted = mkGate();
      const urlsOld = [settingsUrl, pluginsUrl, threadUrl, curUrl, headUrl] as const;
      const getGates = new Map(urlsOld.map((u) => [canon(u), mkGate()]));
      const getStarted = new Map(urlsOld.map((u) => [canon(u), mkGate()]));
      let oldHits = 0;
      const rcOld = oc.createReadCache({
        l2: l2Old,
        scheduleIdle: (cb) => { const t = setTimeout(cb, 0); return () => clearTimeout(t); },
        transport: async (url) => {
          const u = new URL(url, 'http://imp.local');
          oldHits += 1;
          if (u.pathname === '/api/boot') {
            bootStarted.release();
            await bootGate.p;
            return jsonRes(bootPayload(50, legacyRevs), makeWeakEtag('boot', uid, vs, 50, 0));
          }
          const rd = oc.classifyReadRoute(url)!;
          getStarted.get(rd.canonicalUrl)?.release();
          await getGates.get(rd.canonicalUrl)?.p;
          return jsonRes({ ok: true, d: rd.domain }, makeWeakEtag(rd.domain, uid, vs, legacyRevs[rd.domain] ?? 0, 0, 'old'));
        },
      });
      rcOld.noteSseConnected('default', { headSeq: 50, bootId: 'b-ec5-old', revEpoch: 'ep-824' });
      const bootP = rcOld.fetchBoot({ view: 'tasks' });
      await bootStarted.p;
      const reqs = urlsOld.map((u) => rcOld.request(u));
      await Promise.all([...getStarted.values()].map((g) => g.p));
      bootGate.release();
      await bootP;
      for (const g of getGates.values()) g.release();
      await Promise.all(reqs);
      await rcOld.flushIdle();

      const beforeOldRevisit = oldHits;
      for (const u of urlsOld) {
        assert.equal(rcOld.isUrlFresh(u), true, `older server: ${u} fresh`);
        await rcOld.request(u);
      }
      assert.equal(oldHits, beforeOldRevisit, 'older server: 0 HTTP GETs on revisit');
      for (const u of [settingsUrl, pluginsUrl, threadUrl, headUrl]) {
        const rec = await l2Old.getPage<unknown[]>(`rc:v1:${canon(u)}`);
        assert.ok(rec && Array.isArray(rec.payload), `older server L2 record present for ${u}`);
        const drs = rec.payload[4] as Record<string, number>;
        assert.equal('plugins:gate' in drs, false, `older server: no spurious plugins:gate in ${u} drs`);
        assert.equal('channels:registry' in drs, false, `older server: no spurious channels:registry in ${u} drs`);
        assert.equal('plugin:swarm:wakes' in drs, false, `older server: no spurious plugin:swarm:wakes in ${u} drs`);
      }
      rcOld.dispose();
      l2Old.dispose();

      // (5b) Modern server route scoping: /api/plugins has no plugins:gate in drs, and plugin:swarm:wakes bumps
      // do not invalidate /api/plugins, threads, or cursored feeds.
      const modRevs: Record<string, number> = {
        settings: 1, shell: 1, plugins: 2, 'plugins:gate': 2, channels: 2, 'channels:registry': 2,
        'thread:t1': 1, 'feed:main': 2, 'plugin:swarm:wakes': 2,
      };
      const l2Mod = mkL2('ec5-mod');
      const mBootGate = mkGate();
      const mBootStarted = mkGate();
      const scopedUrls = [pluginsUrl, threadUrl, curUrl] as const;
      const mGetGates = new Map(scopedUrls.map((u) => [canon(u), mkGate()]));
      const mGetStarted = new Map(scopedUrls.map((u) => [canon(u), mkGate()]));
      const rcMod = oc.createReadCache({
        l2: l2Mod,
        scheduleIdle: (cb) => { const t = setTimeout(cb, 0); return () => clearTimeout(t); },
        transport: async (url) => {
          const u = new URL(url, 'http://imp.local');
          if (u.pathname === '/api/boot') {
            mBootStarted.release();
            await mBootGate.p;
            return jsonRes(bootPayload(60, modRevs), makeWeakEtag('boot', uid, vs, 60, 0));
          }
          const rd = oc.classifyReadRoute(url)!;
          mGetStarted.get(rd.canonicalUrl)?.release();
          await mGetGates.get(rd.canonicalUrl)?.p;
          return jsonRes({ ok: true, d: rd.domain }, makeWeakEtag(rd.domain, uid, vs, modRevs[rd.domain] ?? 0, 0, 'mod'));
        },
      });
      rcMod.noteSseConnected('default', { headSeq: 60, bootId: 'b-ec5-mod', revEpoch: 'ep-824' });
      const mBootP = rcMod.fetchBoot({ view: 'tasks' });
      await mBootStarted.p;
      const mReqs = scopedUrls.map((u) => rcMod.request(u));
      await Promise.all([...mGetStarted.values()].map((g) => g.p));
      mBootGate.release();
      await mBootP;
      for (const g of mGetGates.values()) g.release();
      await Promise.all(mReqs);
      await rcMod.flushIdle();

      for (const u of scopedUrls) assert.equal(rcMod.isUrlFresh(u), true, `modern server: ${u} fresh`);
      const pluginsRec = await l2Mod.getPage<unknown[]>(`rc:v1:${pluginsUrl}`);
      assert.ok(pluginsRec && Array.isArray(pluginsRec.payload));
      const pluginsDrs = pluginsRec.payload[4] as Record<string, number>;
      assert.equal('plugins:gate' in pluginsDrs, false, '/api/plugins drs must not contain plugins:gate');
      assert.equal('plugin:swarm:wakes' in pluginsDrs, false, '/api/plugins drs must not contain plugin:swarm:wakes');

      rcMod.applyDomainRevEvent({ store_id: 'default', store_uid: uid, as_of_seq: 61, revs: { 'plugin:swarm:wakes': 3 } });
      assert.equal(rcMod.isUrlFresh(pluginsUrl), true, 'plugin:swarm:wakes bump does not invalidate /api/plugins');
      assert.equal(rcMod.isUrlFresh(threadUrl), true, 'plugin:swarm:wakes bump does not invalidate thread');
      assert.equal(rcMod.isUrlFresh(curUrl), true, 'plugin:swarm:wakes bump does not invalidate cursored feed');

      rcMod.applyDomainRevEvent({ store_id: 'default', store_uid: uid, as_of_seq: 62, revs: { 'plugins:gate': 3 } });
      assert.equal(rcMod.isUrlFresh(pluginsUrl), true, 'plugins:gate bump does not invalidate /api/plugins');
      rcMod.dispose();
      l2Mod.dispose();
    }
  });
});
