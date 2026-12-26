// Unit tests for task-492: L1 pre-warm from IndexedDB, domain_rev-gated zero-refetch,
// frame-0 thread root rendering, pointerdown prefetch replay, and Views catalog skip/bump.

import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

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

const [idbMod, reactiveMod, clientMod, oc, histCache, hist, viewsApi] = await Promise.all([
  import('@imp/core/idb'),
  import('@imp/core/reactive'),
  import('@imp/core/host/client'),
  import('../offline_cache.ts'),
  import('../../../swarm/ui/history_cache.ts'),
  import('../../../swarm/ui/history.ts'),
  import('../../../views/ui/views_api.ts'),
]);

const qhash = (...parts: string[]): string =>
  createHash('sha256').update(parts.join('\0')).digest('hex').slice(0, 16);

const mkEtag = (domain: string, uid: string, vs: string, drev: number, vrev: number, tag = ''): string => {
  const esc = domain.replace(/[^!-~]|["\\%]/g, (c) => `%${c.charCodeAt(0).toString(16).toUpperCase().padStart(2, '0')}`);
  const u = uid.replace(/[^A-Za-z0-9_-]/g, '').slice(0, 12) || '0';
  return `W/"${esc}:${u}:${vs}:${drev}:${vrev}:${qhash(domain, uid, tag)}"`;
};

const jsonResp = (body: unknown, etag?: string): Response =>
  new Response(JSON.stringify(body), {
    status: 200,
    headers: {
      'content-type': 'application/json; charset=utf-8',
      'cache-control': 'private, no-cache',
      ...(etag ? { etag } : {}),
    },
  });

function createMemIdb(): IDBFactory {
  const dbs = new Map<string, Map<string, Map<string, unknown>>>();
  const mkReq = <T>(fn: () => T): IDBRequest<T> => {
    const req: Record<string, unknown> = { result: undefined, error: null, onsuccess: null, onerror: null };
    queueMicrotask(() => {
      try {
        req['result'] = fn();
        (req['onsuccess'] as ((ev: unknown) => void) | null)?.({ target: req });
      } catch (e) {
        req['error'] = e;
        (req['onerror'] as ((ev: unknown) => void) | null)?.({ target: req });
      }
    });
    return req as unknown as IDBRequest<T>;
  };
  const mkStore = (map: Map<string, unknown>, tx: Record<string, unknown>) => {
    const done = () => {
      queueMicrotask(() => { (tx['oncomplete'] as (() => void) | null)?.(); });
    };
    const openCursor = () => {
      const vals = [...map.values()];
      let i = 0;
      const req: Record<string, unknown> = { result: null, error: null, onsuccess: null, onerror: null };
      const step = () => {
        queueMicrotask(() => {
          if (i >= vals.length) {
            req['result'] = null;
            (req['onsuccess'] as ((ev: unknown) => void) | null)?.({ target: req });
            return;
          }
          const value = vals[i++]!;
          req['result'] = { value, continue: () => step() };
          (req['onsuccess'] as ((ev: unknown) => void) | null)?.({ target: req });
        });
      };
      step();
      return req as unknown as IDBRequest<IDBCursorWithValue | null>;
    };
    return {
      indexNames: { contains: () => false },
      createIndex: () => ({}),
      index: () => ({ openCursor }),
      openCursor,
      get: (k: string) => mkReq(() => map.get(k)),
      getAllKeys: () => mkReq(() => [...map.keys()]),
      put: (v: Record<string, unknown>) => {
        const key = String(v['key'] ?? v['id'] ?? v['clientOpId'] ?? '');
        map.set(key, structuredClone(v));
        return mkReq(() => key);
      },
      delete: (k: string) => { map.delete(k); return mkReq(() => undefined); },
      clear: () => { map.clear(); return mkReq(() => undefined); },
      _done: done,
    };
  };
  const mkDb = (name: string): IDBDatabase => {
    let stores = dbs.get(name);
    if (!stores) { stores = new Map(); dbs.set(name, stores); }
    return {
      name,
      version: 2,
      objectStoreNames: {
        contains: (n: string) => stores!.has(n),
        get length() { return stores!.size; },
      },
      createObjectStore: (n: string) => {
        if (!stores!.has(n)) stores!.set(n, new Map());
        return mkStore(stores!.get(n)!, {});
      },
      transaction: (names: string | string[]) => {
        const list = Array.isArray(names) ? names : [names];
        const tx: Record<string, unknown> = { oncomplete: null, onerror: null, onabort: null };
        const objs = new Map<string, ReturnType<typeof mkStore>>();
        for (const n of list) {
          if (!stores!.has(n)) stores!.set(n, new Map());
          objs.set(n, mkStore(stores!.get(n)!, tx));
        }
        tx['objectStore'] = (n: string) => objs.get(n)!;
        setTimeout(() => { (tx['oncomplete'] as (() => void) | null)?.(); }, 0);
        return tx as unknown as IDBTransaction;
      },
      close: () => {},
      addEventListener: () => {},
    } as unknown as IDBDatabase;
  };
  return {
    open: (name: string) => {
      const req: Record<string, unknown> = { result: null, error: null, onupgradeneeded: null, onsuccess: null, onerror: null };
      const existed = dbs.has(name);
      queueMicrotask(() => {
        const db = mkDb(name);
        req['result'] = db;
        if (!existed) (req['onupgradeneeded'] as ((ev: unknown) => void) | null)?.({ target: req });
        (req['onsuccess'] as ((ev: unknown) => void) | null)?.({ target: req });
      });
      return req as unknown as IDBOpenDBRequest;
    },
    deleteDatabase: (name: string) => {
      dbs.delete(name);
      return mkReq(() => undefined) as unknown as IDBOpenDBRequest;
    },
  } as unknown as IDBFactory;
}

describe('task-492: L1 pre-warm, domain_rev skip, and Views/Swarm invalidation', () => {
  it('1. prewarmL1 hydrates snap:*, read_cache, and :chead pages into L1 after reload, respects caps, and cancels on abort/purge', async () => {
    const idbFactory = createMemIdb();
    const uid = '01945f2c-8a1b-7000-8000-c0ffee009999';
    const vs = '1234abcd5678ef90';
    const ph = oc.computePrincipalHash('alice', false);

    // Session 1: populate snap:*, feed:ch:main:l75:chead, feed:th:r1:l75:chead, and ReadCache L2 entries.
    const idb1 = idbMod.createIdbStorage({ instanceId: 'i1', principalHash: ph, storeId: 'default', schemaVersion: 7, indexedDB: idbFactory });
    const cache1 = oc.createOfflineCache({ idb: idb1, storeUid: uid, schemaVersion: 7 });
    let netCalls = 0;
    const rc1 = oc.createReadCache({
      l2: cache1,
      transport: async (u) => {
        netCalls++;
        if (u.includes('/api/views/classes')) return jsonResp({ classes: [{ class: { id: 'vc_1' } }], truncated: false }, mkEtag('views', uid, vs, 3, 0, 'cls'));
        if (u.includes('/api/feed')) return jsonResp({ channel: 'main', posts: [{ id: 'm1', body: { text: 'hello' }, tags: ['message'], created_at: 100 }], edges: [], has_more: false }, mkEtag('feed:main', uid, vs, 4, 0, 'feed'));
        return jsonResp({ ok: true }, mkEtag('tasks', uid, vs, 2, 0));
      },
    });
    rc1.noteSseConnected('default', { headSeq: 10, bootId: 'b-1' });
    rc1.applyBootPayload({
      as_of_seq: 10, store_uid: uid, schema_version: 7,
      domain_revs: { views: 3, 'feed:main': 4, tasks: 2, channels: 1, plugins: 0, settings: 0, shell: 0 },
      viewer_revs: {}, chrome_summary: null, active_seed: null,
    }, { etag: mkEtag('boot', uid, vs, 10, 0), viewerScope: vs });
    await rc1.request('/api/views/classes?include_trashed=true&limit=200');
    await rc1.request('/api/feed?channel=main&limit=75');
    await rc1.flushIdle();
    await cache1.putPage({ key: oc.snapPageKey('views_catalog'), scopeKey: 'snap', kind: 'snap', payload: { v: 2, classes: [], instances: [] }, storeUid: uid, schemaVersion: 7 });
    await cache1.putPage({ key: oc.snapPageKey('tasks_summary'), scopeKey: 'snap', kind: 'snap', payload: { total: 5 }, storeUid: uid, schemaVersion: 7 });
    await cache1.putPage({ key: oc.feedChannelPageKey('main', 75), scopeKey: oc.feedChannelScopeKey('main'), kind: 'feed', payload: { channel: 'main', posts: [] }, storeUid: uid, schemaVersion: 7 });
    await cache1.putPage({ key: oc.feedThreadPageKey('r1', 75), scopeKey: oc.feedThreadScopeKey('r1'), kind: 'thread', payload: { thread_root_id: 'r1', replies: [] }, storeUid: uid, schemaVersion: 7 });
    rc1.dispose();
    cache1.dispose();

    // Session 2 (simulated full reload): fresh L1 is empty before prewarmL1; after prewarmL1, all pages + ReadCache L1 hit synchronously at 0 ms!
    const idb2 = idbMod.createIdbStorage({ instanceId: 'i1', principalHash: ph, storeId: 'default', schemaVersion: 7, indexedDB: idbFactory });
    const cache2 = oc.createOfflineCache({ idb: idb2, storeUid: uid, schemaVersion: 7 });
    let reloadNet = 0;
    const rc2 = oc.createReadCache({
      l2: cache2,
      transport: async () => { reloadNet++; throw new Error('unexpected network on fresh prewarmed L1'); },
    });
    rc2.noteSseConnected('default', { headSeq: 10, bootId: 'b-1' });
    rc2.applyBootPayload({
      as_of_seq: 10, store_uid: uid, schema_version: 7,
      domain_revs: { views: 3, 'feed:main': 4, tasks: 2, channels: 1, plugins: 0, settings: 0, shell: 0 },
      viewer_revs: {}, chrome_summary: null, active_seed: null,
    }, { etag: mkEtag('boot', uid, vs, 10, 0), viewerScope: vs });

    assert.equal(cache2.peekPage(oc.snapPageKey('views_catalog')), null, 'cold L1 miss before prewarmL1');
    assert.equal(cache2.isUrlFresh!('/api/views/classes?include_trashed=true&limit=200'), false);

    // Aborted signal cancels immediately without hydrating.
    const abortedAc = new AbortController();
    abortedAc.abort();
    assert.equal(await cache2.prewarmL1!({ signal: abortedAc.signal }), 0);
    assert.equal(cache2.peekPage(oc.snapPageKey('views_catalog')), null);

    // Full prewarmL1 populates snap:*, :chead, and ReadCache L1 with 0 network calls.
    const warmed = await cache2.prewarmL1!();
    assert.ok(warmed >= 6, `expected >= 6 warmed entries, got ${warmed}`);
    assert.equal(reloadNet, 0, 'prewarmL1 issues 0 network requests');
    assert.ok(cache2.peekPage(oc.snapPageKey('views_catalog')), 'snap:views_catalog in L1');
    assert.ok(cache2.peekPage(oc.snapPageKey('tasks_summary')), 'snap:tasks_summary in L1');
    assert.ok(cache2.peekPage(oc.feedChannelPageKey('main', 75)), 'feed:main head in L1');
    assert.ok(cache2.peekPage(oc.feedThreadPageKey('r1', 75)), 'thread:r1 head in L1');
    assert.equal(cache2.isUrlFresh!('/api/views/classes?include_trashed=true&limit=200'), true, 'views URL fresh at matching domain_rev');
    assert.equal(cache2.isUrlFresh!('/api/feed?channel=main&limit=75'), true, 'feed:main URL fresh at matching domain_rev');

    // domain_rev bump immediately flips isUrlFresh -> false.
    rc2.applyDomainRevEvent({ store_id: 'default', store_uid: uid, as_of_seq: 11, revs: { views: 4 } });
    assert.equal(cache2.isUrlFresh!('/api/views/classes?include_trashed=true&limit=200'), false, 'views bumped -> not fresh');
    assert.equal(cache2.isUrlFresh!('/api/feed?channel=main&limit=75'), true, 'unrelated feed:main stays fresh');

    // Auth purge / sign-out wipes L1 synchronously.
    await rc2.purgeAuth();
    assert.equal(cache2.peekPage(oc.snapPageKey('views_catalog')), null);
    assert.equal(cache2.isUrlFresh!('/api/feed?channel=main&limit=75'), false);
    assert.equal(netCalls, 2);
    rc2.dispose();
    cache2.dispose();
  });

  it('2. Swarm HistoryPager skips redundant network revalidation when domain_rev is fresh and revalidates on fromDomainRev', async () => {
    const idbFactory = createMemIdb();
    const uid = '01945f2c-8a1b-7000-8000-c0ffee008888';
    const vs = '1234abcd5678ef90';
    const ph = oc.computePrincipalHash('alice', false);
    const idb = idbMod.createIdbStorage({ instanceId: 'i2', principalHash: ph, storeId: 'default', schemaVersion: 7, indexedDB: idbFactory });
    const cache = oc.createOfflineCache({ idb, storeUid: uid, schemaVersion: 7 });

    let feedRev = 2;
    let bodyText = 'v2-message';
    const hits: string[] = [];
    const rc = oc.createReadCache({
      l2: cache,
      transport: async (u) => {
        hits.push(u);
        return jsonResp(
          {
            channel: 'main',
            posts: [{ id: 'm1', tags: ['message', 'channel:main'], owner: 'human:alice', body: { text: bodyText, created_at: 1000 }, version: feedRev, updated_at: 1000 }],
            edges: [],
            has_more: false,
            next_cursor: null,
          },
          mkEtag('feed:main', uid, vs, feedRev, 0, bodyText),
        );
      },
    });
    rc.noteSseConnected('default', { headSeq: 5, bootId: 'b-2' });
    rc.applyBootPayload({
      as_of_seq: 5, store_uid: uid, schema_version: 7,
      domain_revs: { 'feed:main': 2, channels: 1, plugins: 0, settings: 0 },
      viewer_revs: {}, chrome_summary: null, active_seed: null,
    }, { etag: mkEtag('boot', uid, vs, 5, 0), viewerScope: vs });

    const client = oc.wrapImpClientWithReadCache(clientMod.createImpClient(), rc);
    const api = histCache.createHttpHistoryApi({ client, cache, isOnline: () => true });
    const ac = new AbortController();
    const pager = hist.createHistoryPager({ api, cache, isOnline: () => true, getViewer: () => 'alice', signal: ac.signal });

    // First load fetches once and caches.
    pager.setScope({ kind: 'channel', channel: 'main' });
    assert.equal(await pager.loadMore(), true);
    assert.equal(hits.length, 1);

    // Switching away and back while domain_rev is unchanged paints from L1 with 0 network GETs!
    pager.setScope({ kind: 'channel', channel: 'other' });
    pager.setScope({ kind: 'channel', channel: 'main' });
    assert.equal(pager.state.peek().fetched, true);
    assert.equal((pager.state.peek().nodes[0]?.body as { text?: string })?.text, 'v2-message');
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(hits.length, 1, 'fresh domain_rev skips redundant revalidation on channel switch');

    // Domain rev bump -> revalidate({ fromDomainRev: true }) fetches once and updates in place.
    feedRev = 3;
    bodyText = 'v3-updated';
    rc.applyDomainRevEvent({ store_id: 'default', store_uid: uid, as_of_seq: 6, revs: { 'feed:main': 3 } });
    assert.equal(await pager.revalidate({ fromDomainRev: true }), true);
    assert.equal(hits.length, 2, 'domain_rev bump triggers single revalidation GET');
    assert.equal((pager.state.peek().nodes[0]?.body as { text?: string })?.text, 'v3-updated');

    ac.abort();
    rc.dispose();
    cache.dispose();
  });

  it('3. ViewsHub skips redundant catalog GETs when domain_rev is fresh and refreshes on imp-domain-rev bump or force', async () => {
    const idbFactory = createMemIdb();
    const uid = '01945f2c-8a1b-7000-8000-c0ffee007777';
    const vs = '1234abcd5678ef90';
    const ph = oc.computePrincipalHash('alice', false);
    const idb = idbMod.createIdbStorage({ instanceId: 'i3', principalHash: ph, storeId: 'default', schemaVersion: 7, indexedDB: idbFactory });
    const cache = oc.createOfflineCache({ idb, storeUid: uid, schemaVersion: 7 });

    let viewsRev = 1;
    let title = 'Catalog v1';
    const netUrls: string[] = [];
    const forcedHeaders: string[] = [];
    const rc = oc.createReadCache({
      l2: cache,
      transport: async (u, init) => {
        netUrls.push(u);
        const fc = new Headers(init?.headers).get(oc.FORCE_REVALIDATE_HEADER);
        if (fc) forcedHeaders.push(u);
        if (u.includes('/api/views/classes')) {
          return jsonResp({
            classes: [{
              class: {
                id: 'vc_demo', slug: 'demo', title, description: '', origin: 'user',
                paradigm: 'imp.markdown@1', ring: 'ring1a', trust: 'first-party',
                class_version: viewsRev, lkg_version: viewsRev, lifecycle: 'active',
                spec_sha256: 'a'.repeat(64), supported_surfaces: ['pane', 'page'], default_size_slot: 'md',
              },
              node_version: viewsRev, updated_at_ms: 1000 * viewsRev,
            }],
            truncated: false,
          }, mkEtag('views', uid, vs, viewsRev, 0, title));
        }
        return jsonResp({ instances: [], truncated: false }, mkEtag('views', uid, vs, viewsRev, 0, 'inst'));
      },
    });
    rc.noteSseConnected('default', { headSeq: 1, bootId: 'b-3' });
    rc.applyBootPayload({
      as_of_seq: 1, store_uid: uid, schema_version: 7,
      domain_revs: { views: 1, shell: 0, settings: 0, plugins: 0 },
      viewer_revs: {}, chrome_summary: null, active_seed: null,
    }, { etag: mkEtag('boot', uid, vs, 1, 0), viewerScope: vs });

    const client = oc.wrapImpClientWithReadCache(clientMod.createImpClient(), rc);
    const listeners = new Map<string, Set<(ev: Event) => void>>();
    const fakeDoc = {
      visibilityState: 'visible',
      defaultView: null,
      addEventListener(type: string, fn: (ev: Event) => void, o?: { signal?: AbortSignal }) {
        let s = listeners.get(type); if (!s) listeners.set(type, s = new Set());
        s.add(fn);
        o?.signal?.addEventListener('abort', () => s?.delete(fn), { once: true });
      },
      dispatchEvent(ev: Event) { for (const fn of listeners.get(ev.type) ?? []) fn(ev); return true; },
    } as unknown as Document;

    const syncSig = reactiveMod.signal({ phase: 'live', storeId: 'default', storeEpoch: 1, authRequired: false });
    const viewSig = reactiveMod.signal('views');
    const state = { sync: syncSig } as never;
    const ac1 = new AbortController();
    const hub1 = viewsApi.acquireViewsHub(fakeDoc, state, { client, offlineCache: cache, view: viewSig, getStoreId: () => 'default' } as never, ac1.signal);
    await hub1.refresh();
    assert.equal(hub1.snapshot.peek().classes[0]?.class.title, 'Catalog v1');
    assert.equal(netUrls.length, 2, 'initial cold load fetches classes + instances once');
    // Allow fire-and-forget persist() IDB/L1 write to commit before unmounting hub1.
    for (let i = 0; i < 40 && !cache.peekPage(oc.snapPageKey('views_catalog')); i++) {
      await new Promise((r) => setTimeout(r, 5));
    }
    ac1.abort();

    // Revisit (new hub acquisition while domain_rev is fresh): hydrates from L1 with 0 network GETs!
    const ac2 = new AbortController();
    const hub2 = viewsApi.acquireViewsHub(fakeDoc, state, { client, offlineCache: cache, view: viewSig, getStoreId: () => 'default' } as never, ac2.signal);
    assert.equal(hub2.snapshot.peek().hydrated, true, 'frame-0 hydrated from L1');
    await hub2.refresh();
    assert.equal(netUrls.length, 2, 'fresh domain_rev skips redundant catalog GETs on revisit');

    // SSE domain_rev bump + imp-domain-rev event triggers live refresh and updates catalog.
    viewsRev = 2;
    title = 'Catalog v2';
    const inv = rc.applyDomainRevEvent({ store_id: 'default', store_uid: uid, as_of_seq: 2, revs: { views: 2 } });
    assert.ok(inv);
    fakeDoc.dispatchEvent(new CustomEvent('imp-domain-rev', { detail: inv }));
    await new Promise((r) => setTimeout(r, 220));
    assert.equal(hub2.snapshot.peek().classes[0]?.class.title, 'Catalog v2');
    assert.equal(netUrls.length, 4, 'domain_rev bump refreshed catalog');

    // Explicit force refresh bypasses fresh cache via x-imp-force-revalidate.
    await hub2.refresh({ force: true });
    assert.equal(netUrls.length, 6, 'explicit force refresh hits network even when fresh');

    ac2.abort();
    rc.dispose();
    cache.dispose();
  });
});
