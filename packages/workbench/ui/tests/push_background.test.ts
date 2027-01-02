// Deterministic unit tests for BG-2 adaptive UI background updates:
// - SW push, notificationclick deep-link validation, pushsubscriptionchange,
//   sync (imp-outbox-flush w/ probeOp dedupe), periodicsync (imp-delta-refresh),
//   partitioned IDB monotonic delta pre-warm, and <= 100 ms PURGE_AUTH wipe
// - Lazy push_client.ts tier selection (PWA vs browser vs native ImpHost with zero
//   dual subscription), VAPID subscribe/unsubscribe, frame-0 staged-delta ingestion
//   skipping redundant refetch, and sign-out teardown
// - Settings Notifications & Background Updates section (optimistic toggle, rollback,
//   native e2ee/wake mode selector, server-disabled/iOS-Safari guidance).

import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const WB_UI = resolve(HERE, '..');
const REPO_ROOT = resolve(WB_UI, '..', '..', '..');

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
      const base = specifier.endsWith('.js') ? specifier.slice(0, -3) : !extname(specifier) ? specifier : '';
      if (base) {
        const candidate = resolve(dirname(fileURLToPath(context.parentURL)), `${base}.ts`);
        if (existsSync(candidate)) return nextResolve(pathToFileURL(candidate).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

if (typeof globalThis.HTMLElement === 'undefined') {
  (globalThis as Record<string, unknown>)['HTMLElement'] = class HTMLElement {};
}

const [swMod, platformMod, pushClientMod, clientMod, offlineMod] = await Promise.all([
  import('@imp/core/sw'),
  import('@imp/core/host/platform'),
  import('../push_client.ts'),
  import('@imp/core/host/client'),
  import('../offline_cache.ts'),
]);

function makeFakeCaches(): CacheStorage {
  const buckets = new Map<string, Map<string, Response>>();
  const mkCache = (m: Map<string, Response>): Cache => ({
    match: async (rq: RequestInfo | URL) => m.get(typeof rq === 'string' ? rq : rq instanceof URL ? rq.href : rq.url)?.clone(),
    put: async (rq: RequestInfo | URL, r: Response) => { m.set(typeof rq === 'string' ? rq : rq instanceof URL ? rq.href : rq.url, r.clone()); },
    delete: async (rq: RequestInfo | URL) => m.delete(typeof rq === 'string' ? rq : rq instanceof URL ? rq.href : rq.url),
    keys: async () => [...m.keys()].map((u) => new Request(u)),
    add: async () => {},
    addAll: async () => {},
    matchAll: async () => [],
  } as unknown as Cache);
  return {
    keys: async () => [...buckets.keys()],
    has: async (k: string) => buckets.has(k),
    open: async (k: string) => { let m = buckets.get(k); if (!m) { m = new Map(); buckets.set(k, m); } return mkCache(m); },
    delete: async (k: string) => buckets.delete(k),
    match: async () => undefined,
  } as unknown as CacheStorage;
}

function makeFakeIdb(): { factory: IDBFactory; dbs: Map<string, Map<string, Map<string, unknown>>> } {
  const dbs = new Map<string, Map<string, Map<string, unknown>>>();
  const mkReq = <T>(compute: () => T): IDBRequest<T> => {
    const req: Record<string, unknown> = { result: undefined, error: null, onsuccess: null, onerror: null };
    queueMicrotask(() => {
      try {
        req['result'] = compute();
        (req['onsuccess'] as ((ev: unknown) => void) | null)?.({ target: req });
      } catch (e) {
        req['error'] = e;
        (req['onerror'] as ((ev: unknown) => void) | null)?.({ target: req });
      }
    });
    return req as unknown as IDBRequest<T>;
  };
  const factory = {
    open(name: string) {
      const req: Record<string, unknown> = { result: undefined, error: null, onsuccess: null, onerror: null, onupgradeneeded: null, onblocked: null };
      queueMicrotask(() => {
        const isNew = !dbs.has(name);
        let stores = dbs.get(name);
        if (!stores) {
          stores = new Map();
          dbs.set(name, stores);
        }
        const db = {
          name,
          objectStoreNames: {
            contains: (s: string) => stores!.has(s),
          },
          createObjectStore(s: string) {
            if (!stores!.has(s)) stores!.set(s, new Map());
            return { createIndex() {} };
          },
          transaction(names: string | string[]) {
            const list = Array.isArray(names) ? names : [names];
            let pending = 0;
            let done = false;
            const scheduleComplete = (): void => {
              queueMicrotask(() => {
                if (!done && pending === 0) {
                  done = true;
                  (tx['oncomplete'] as (() => void) | null)?.();
                }
              });
            };
            const mkTxReq = <T>(compute: () => T): IDBRequest<T> => {
              pending += 1;
              const r: Record<string, unknown> = { result: undefined, error: null, onsuccess: null, onerror: null };
              queueMicrotask(() => {
                try {
                  r['result'] = compute();
                  (r['onsuccess'] as ((ev: unknown) => void) | null)?.({ target: r });
                } catch (e) {
                  r['error'] = e;
                  (r['onerror'] as ((ev: unknown) => void) | null)?.({ target: r });
                } finally {
                  pending -= 1;
                  scheduleComplete();
                }
              });
              return r as unknown as IDBRequest<T>;
            };
            const tx: Record<string, unknown> = {
              oncomplete: null,
              onerror: null,
              onabort: null,
              objectStore(s: string) {
                if (!list.includes(s)) throw new Error(`store ${s} not in tx`);
                const map = stores!.get(s) ?? (stores!.set(s, new Map()), stores!.get(s)!);
                const keyOf = (v: unknown): string => {
                  const r = v as Record<string, unknown>;
                  if (s === 'outbox') return String(r['order']);
                  if (s === 'boot_snapshot') return String(r['viewId']);
                  if (s === 'blobs') return String(r['id']);
                  return String(r['key']);
                };
                return {
                  get: (k: unknown) => mkTxReq(() => map.get(String(k))),
                  getAll: () => mkTxReq(() => [...map.values()]),
                  put: (v: unknown) => mkTxReq(() => { map.set(keyOf(v), structuredClone(v)); return keyOf(v); }),
                  delete: (k: unknown) => mkTxReq(() => { map.delete(String(k)); }),
                  clear: () => mkTxReq(() => { map.clear(); }),
                };
              },
            };
            scheduleComplete();
            return tx;
          },
          close() {},
        };
        req['result'] = db;
        if (isNew) (req['onupgradeneeded'] as ((ev: unknown) => void) | null)?.({ target: req });
        (req['onsuccess'] as ((ev: unknown) => void) | null)?.({ target: req });
      });
      return req;
    },
    deleteDatabase(name: string) {
      dbs.delete(name);
      return mkReq(() => undefined);
    },
    databases: async () => [...dbs.keys()].map((name) => ({ name, version: 1 })),
  } as unknown as IDBFactory;
  return { factory, dbs };
}

describe('BG-2 Service Worker push, delta pre-warm, deep-link, sync outbox & purge', () => {
  it('validates notification deep links fail-closed (same-origin + basePath, rejects smuggling)', () => {
    const ok = swMod.validateNotificationDeepLink(
      { view: 'chat', channel: 'imp::flywheel', thread: 'msg-123' },
      'https://imp.example.test',
      '/sub',
    );
    assert.ok(ok);
    assert.equal(ok.url, 'https://imp.example.test/sub/?view=chat&channel=imp%3A%3Aflywheel&thread=msg-123');
    assert.equal(ok.route?.view, 'chat');

    for (const bad of [
      'https://evil.example.org/?view=chat',
      'javascript:alert(1)',
      'data:text/html,<script>',
      'impromptu://open?view=chat',
      'https://user:pass@imp.example.test/sub/?view=chat',
      'https://imp.example.test/other/?view=chat',
      'https://imp.example.test/sub/../other/?view=chat',
      { view: 'bad/view' },
      { view: 'chat', channel: 'bad\nchan' },
    ]) {
      assert.equal(
        swMod.validateNotificationDeepLink(bad, 'https://imp.example.test', '/sub'),
        null,
        `expected rejection for ${JSON.stringify(bad)}`,
      );
    }
  });

  it('handles SW push -> tag-collapsed notification + badge + partitioned monotonic /api/push/delta IDB pre-warm + click focus/open', async () => {
    const caches = makeFakeCaches();
    const { factory, dbs } = makeFakeIdb();
    const shown: Array<{ title: string; opts: Record<string, unknown> }> = [];
    const badges: Array<number | 'clear'> = [];
    const closedNotifs: string[] = [];
    const focusedMsgs: unknown[] = [];
    const openedUrls: string[] = [];
    const broadcasts: unknown[] = [];
    let deltaResponseSeq = 25;
    let deltaCalls = 0;

    const fakeReg = {
      showNotification: async (title: string, opts?: Record<string, unknown>) => {
        shown.push({ title, opts: opts ?? {} });
      },
      getNotifications: async () => [
        { tag: 'imp:inst_a:mention:main:msg-1', data: { instanceId: 'inst_a' }, close: () => { closedNotifs.push('n1'); } },
      ],
      pushManager: {
        getSubscription: async () => ({
          endpoint: 'https://push.example.test/s1',
          unsubscribe: async () => true,
        }),
      },
      periodicSync: {
        register: async () => {},
        unregister: async () => {},
      },
    };

    const sw = swMod.createSwController({
      origin: 'https://imp.example.test',
      basePath: '/imp',
      instanceId: 'inst_a',
      caches,
      indexedDB: factory,
      registration: fakeReg,
      setAppBadge: async (n?: number) => { badges.push(n ?? 0); },
      clearAppBadge: async () => { badges.push('clear'); },
      broadcast: (m) => { broadcasts.push(m); },
      listClients: async () => [
        {
          id: 'c1',
          url: 'https://imp.example.test/imp/?view=tasks',
          visibilityState: 'hidden',
          focused: false,
          focus: async () => {},
          postMessage: (m: unknown) => { focusedMsgs.push(m); },
        },
      ],
      openWindow: async (u: string) => { openedUrls.push(u); },
      fetch: (async (input: RequestInfo | URL) => {
        const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
        if (url.includes('/api/push/delta')) {
          deltaCalls += 1;
          return new Response(JSON.stringify({
            v: 1,
            instance_id: 'inst_a',
            store_id: 'default',
            store_uid: 'suid_1',
            schema_version: 2,
            since_seq: 10,
            head_seq: deltaResponseSeq,
            events_floor_seq: 1,
            next_since: deltaResponseSeq,
            has_more: false,
            truncated: false,
            resync_required: false,
            badges: { unread: 3, mentions: 1, waiting: 2, decide: 1 },
            messages: [{ id: 'msg-25', channel: 'main', author: 'agent:lead', body: 'Ready', seq: deltaResponseSeq, created_at: 2000 }],
            threads: [],
            inbox: [],
            brief: [],
          }), { status: 200, headers: { 'content-type': 'application/json' } });
        }
        return new Response('not found', { status: 404 });
      }) as typeof fetch,
    });

    await sw.setPushContext({ principalHash: 'ph_alice', storeId: 'default', subscriptionId: 'sub_1', lastSeq: 10 });
    const res = await sw.handlePush({
      v: 1,
      kind: 'mention',
      title: 'lead in #main',
      body: 'Ready for review',
      route: { view: 'chat', channel: 'main', thread: 'msg-25' },
      seq: 25,
      badge: 5,
    });
    assert.equal(res.shown, true);
    assert.equal(res.deltaPrewarmed, true);
    assert.equal(deltaCalls, 1);
    assert.equal(shown.length, 1);
    assert.equal(shown[0]!.title, 'lead in #main');
    assert.equal(typeof shown[0]!.opts['tag'], 'string');
    assert.ok(badges.includes(5));

    // Staged delta persisted in partitioned IDB (`imp-ui-v2:inst_a:ph_alice:default`) and NOT in any other partition.
    const staged = await sw.drainStagedDeltas('ph_alice', 'default');
    assert.ok(staged);
    assert.equal(staged['head_seq'], 25);
    assert.equal(await sw.drainStagedDeltas('ph_bob', 'default'), null);
    assert.equal(dbs.has('imp-ui-v2:inst_a:ph_alice:default'), true);

    // Monotonicity: an older delta (head_seq 20 < 25) must NOT overwrite newer staged delta (25).
    await sw.setPushContext({ principalHash: 'ph_alice', storeId: 'default', subscriptionId: 'sub_1', lastSeq: 25 });
    await sw.handlePush({ v: 1, kind: 'mention', title: 'New', body: 'hi', route: { view: 'chat', channel: 'main' }, seq: 25, badge: 5 });
    deltaResponseSeq = 20;
    await sw.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG);
    const afterStale = await sw.drainStagedDeltas('ph_alice', 'default');
    assert.equal(afterStale?.['head_seq'], 25);

    // notificationclick focuses existing same-instance tab & delivers PUSH_DEEP_LINK; rejects off-origin URL.
    const clickOk = await sw.handleNotificationClick({
      data: { route: { view: 'chat', channel: 'main', thread: 'msg-25' } },
      close: () => {},
    });
    assert.equal(clickOk.action, 'focused');
    assert.equal(focusedMsgs.length, 1);
    const clickBad = await sw.handleNotificationClick({
      data: { url: 'https://evil.example.org/phish' },
      close: () => {},
    });
    assert.equal(clickBad.action, 'rejected');
    assert.equal(openedUrls.length, 0);

    // PURGE_AUTH unsubscribes, clears badge & notifications, and wipes staged deltas in <= 100 ms.
    const t0 = performance.now();
    await sw.purgeAuth();
    assert.ok(performance.now() - t0 < 100, 'purgeAuth must complete within <= 100 ms');
    assert.ok(badges.includes('clear'));
    assert.deepEqual(closedNotifs, ['n1']);
    assert.equal(await sw.drainStagedDeltas('ph_alice', 'default'), null);
  });

  it('flushes queued outbox ops on SW sync with probeOp dedupe and zero duplicate POSTs', async () => {
    const caches = makeFakeCaches();
    const { factory, dbs } = makeFakeIdb();
    const dbName = 'imp-ui-v2:inst_s:ph_u:default';
    const outboxMap = new Map<string, unknown>([
      ['0', {
        order: 0,
        entry: {
          clientOpId: 'op-already-committed',
          storeId: 'default',
          door: 'two-way',
          dependsOn: [],
          preconditions: [],
          ops: [{ PutNode: { id: 'msg-1', tags: ['message'], body: { body: 'first' } } }],
          baseSnapshot: {},
          status: 'inflight',
          attempts: 1,
          createdAt: Date.now(),
          needsProbe: true,
        },
      }],
      ['1', {
        order: 1,
        entry: {
          clientOpId: 'op-fresh-queued',
          storeId: 'default',
          door: 'two-way',
          dependsOn: ['op-already-committed'],
          preconditions: [],
          ops: [{ PutNode: { id: 'msg-2', tags: ['message'], body: { body: 'second' } } }],
          baseSnapshot: {},
          status: 'queued',
          attempts: 0,
          createdAt: Date.now(),
        },
      }],
    ]);
    dbs.set(dbName, new Map([['outbox', outboxMap], ['local', new Map()], ['meta', new Map()]]));

    const probed: string[] = [];
    const committed: string[] = [];
    const sw = swMod.createSwController({
      origin: 'https://imp.example.test',
      instanceId: 'inst_s',
      caches,
      indexedDB: factory,
      fetch: (async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
        if (url.includes('/api/ops/op-already-committed')) {
          probed.push('op-already-committed');
          return new Response(JSON.stringify({ status: 'committed', seq: 41 }), { status: 200 });
        }
        if (url.includes('/api/commit')) {
          const rawBody = input instanceof Request ? await input.text() : String(init?.body ?? '{}');
          const body = JSON.parse(rawBody) as { client_op_id: string };
          committed.push(body.client_op_id);
          return new Response(JSON.stringify({ head_seq: 42 }), { status: 200 });
        }
        return new Response('not found', { status: 404 });
      }) as typeof fetch,
    });

    await sw.setPushContext({ principalHash: 'ph_u', storeId: 'default' });
    const res = await sw.handleSync(swMod.SW_OUTBOX_SYNC_TAG);
    assert.equal(res.ok, true);
    assert.equal(res.deduped, 1);
    assert.equal(res.flushed, 1);
    assert.equal(res.remaining, 0);
    assert.deepEqual(probed, ['op-already-committed']);
    assert.deepEqual(committed, ['op-fresh-queued']);

    // Direct-Store StaticUiHost: before storeApiBase is set, a retired /api/commit 404 keeps the
    // op queued (never permanently failed); once storeApiBase is set, handleSync probes
    // ${storeApiBase}/api/v1/ops/{id} (unwrapping `record`) and commits to ${storeApiBase}/api/v1/commit.
    outboxMap.clear();
    outboxMap.set('0', {
      order: 0,
      entry: {
        clientOpId: 'op-ds-fresh',
        storeId: 'default',
        door: 'two-way',
        dependsOn: [],
        preconditions: [],
        ops: [{ PutNode: { id: 'msg-ds', tags: ['message'], body: { body: 'offline' } } }],
        baseSnapshot: {},
        status: 'queued',
        attempts: 0,
        createdAt: Date.now(),
      },
    });
    const dsUrls: string[] = [];
    const dsSw = swMod.createSwController({
      origin: 'https://imp.example.test',
      instanceId: 'inst_s',
      caches,
      indexedDB: factory,
      fetch: (async (input: RequestInfo | URL) => {
        const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
        dsUrls.push(url);
        if (url === 'https://imp.example.test/stores/default/api/v1/ops/op-ds-done') {
          return new Response(JSON.stringify({ record: { status: 'committed', seq: 51 } }), { status: 200 });
        }
        if (url === 'https://imp.example.test/stores/default/api/v1/commit') {
          return new Response(JSON.stringify({ head_seq: 52 }), { status: 200 });
        }
        return new Response('not found', { status: 404 });
      }) as typeof fetch,
    });
    await dsSw.setPushContext({ principalHash: 'ph_u', storeId: 'default' });
    const preRes = await dsSw.handleSync(swMod.SW_OUTBOX_SYNC_TAG);
    assert.equal(preRes.flushed, 0);
    assert.equal(preRes.remaining, 1, 'retired /api/commit 404 without storeApiBase must keep op queued');
    const queuedRow = (outboxMap.get('0') as { entry: Record<string, unknown> }).entry;
    assert.equal(queuedRow['status'], 'queued');
    outboxMap.set('1', {
      order: 1,
      entry: {
        clientOpId: 'op-ds-done',
        storeId: 'default',
        door: 'two-way',
        dependsOn: [],
        preconditions: [],
        ops: [],
        baseSnapshot: {},
        status: 'inflight',
        attempts: 1,
        createdAt: Date.now(),
        needsProbe: true,
      },
    });
    await dsSw.setPushContext({ principalHash: 'ph_u', storeId: 'default', storeApiBase: '/stores/default/' });
    const dsRes = await dsSw.handleSync(swMod.SW_OUTBOX_SYNC_TAG);
    assert.equal(dsRes.ok, true);
    assert.equal(dsRes.flushed, 1);
    assert.equal(dsRes.deduped, 1);
    assert.equal(dsRes.remaining, 0);
    assert.ok(dsUrls.includes('https://imp.example.test/stores/default/api/v1/commit'));
    assert.ok(dsUrls.includes('https://imp.example.test/stores/default/api/v1/ops/op-ds-done'));
  });
});

describe('BG-2 push_client adaptive tier selection, VAPID subscribe/unsubscribe, frame-0 delta & logout purge', () => {
  it('suppresses Web Push & SW sync inside native ImpHost while routing enable/disable/mode/badge natively', async () => {
    let webPushSubscribeCalls = 0;
    let swSyncCalls = 0;
    const nativeCalls: string[] = [];
    let nativeStatus: 'prompt' | 'granted' = 'prompt';

    const host = Object.freeze({
      kind: 'ios',
      protocol: 'imp-host-v1',
      version: 1,
      bridgeVersion: 1,
      capabilities: new Set(['push.relay_e2ee_v1', 'push.relay_wake_v1', 'background.delta_v1', 'background.outbox_v1']),
      push: {
        getStatus: async () => nativeStatus,
        enable: async (mode: string) => { nativeCalls.push(`enable:${mode}`); nativeStatus = 'granted'; return true; },
        disable: async () => { nativeCalls.push('disable'); nativeStatus = 'prompt'; },
      },
      background: {
        setBadge: async (n: number) => { nativeCalls.push(`badge:${n}`); return true; },
        clearBadge: async () => { nativeCalls.push('clearBadge'); return true; },
        drainStagedDeltas: async () => [],
        onStagedDelta: () => () => {},
        handoffOutbox: async () => { nativeCalls.push('handoffOutbox'); return true; },
        clearStagedDeltas: async () => { nativeCalls.push('clearStaged'); },
      },
    });
    const platform = platformMod.createPlatformAdapter({ host, window: null, document: null, navigator: null });
    const fakeReg = {
      pushManager: {
        getSubscription: async () => null,
        subscribe: async () => { webPushSubscribeCalls += 1; return { endpoint: 'https://x.test' }; },
      },
      sync: { register: async () => { swSyncCalls += 1; } },
    } as unknown as ServiceWorkerRegistration;

    const ctrl = pushClientMod.createPushController({
      platform,
      instanceId: 'inst_n',
      principalHash: 'ph_n',
      storeId: 'default',
      getRegistration: async () => fakeReg,
      getHello: async () => ({
        capabilities: ['push.relay_e2ee_v1', 'push.relay_wake_v1', 'push.webpush_v1'],
        push: { enabled: true, modes: ['e2ee', 'wake'], webpush_vapid_pubkey: 'B'.repeat(87) },
      }),
      fetch: (async () => new Response(JSON.stringify({ ok: true }), { status: 200 })) as typeof fetch,
    });

    const st0 = await ctrl.refresh();
    assert.equal(st0.surface, 'native');
    assert.equal(st0.runtimeLabel, 'Native app');
    assert.equal(st0.tier, 'native');
    assert.equal(await ctrl.enable('wake'), true);
    assert.equal(webPushSubscribeCalls, 0, 'native ImpHost must NEVER register a competing VAPID Web Push subscription');
    await ctrl.requestBackgroundOutboxSync([
      { clientOpId: 'op-n1', storeId: 'default', door: 'two-way', kind: 'commit', createdAt: 1 },
    ]);
    assert.equal(swSyncCalls, 0, 'native ImpHost must NEVER register SW Background Sync');
    assert.deepEqual(nativeCalls, ['enable:wake', 'handoffOutbox']);
    await ctrl.disable();
    assert.ok(nativeCalls.includes('disable'));
  });

  it('subscribes/unsubscribes VAPID Web Push on PWA, ingests frame-0 staged delta monotonically, and purges on logout', async () => {
    const putCalls: Array<{ url: string; method: string; body?: unknown }> = [];
    let unsubCalled = 0;
    let activeSub: { endpoint: string; unsubscribe(): Promise<boolean>; toJSON(): Record<string, unknown> } | null = null;
    const vapidKey = pushClientMod.uint8ArrayToBase64Url(new Uint8Array(65).fill(4));
    const enableOrder: string[] = [];
    const fakeWin = {
      origin: 'https://imp.example.test',
      PushManager: function PushManager() {},
      Notification: {
        permission: 'default',
        requestPermission: async () => { enableOrder.push('requestPermission'); return 'granted'; },
      },
      matchMedia: (q: string) => ({ matches: q.includes('standalone') }),
    } as unknown as Window;
    (fakeWin as unknown as Record<string, unknown>)['top'] = fakeWin;
    let badgeCleared = 0;
    const fakeNav = {
      userAgent: 'Mozilla/5.0 Chrome/130.0.0.0',
      serviceWorker: {},
      setAppBadge: async () => {},
      clearAppBadge: async () => { badgeCleared += 1; },
    } as unknown as Navigator;
    const fakeReg = {
      pushManager: {
        getSubscription: async () => activeSub,
        subscribe: async () => {
          activeSub = {
            endpoint: 'https://push.example.test/v1/abc',
            unsubscribe: async () => { unsubCalled += 1; activeSub = null; return true; },
            toJSON: () => ({
              endpoint: 'https://push.example.test/v1/abc',
              keys: {
                p256dh: pushClientMod.uint8ArrayToBase64Url(new Uint8Array(65).fill(2)),
                auth: pushClientMod.uint8ArrayToBase64Url(new Uint8Array(16).fill(3)),
              },
            }),
          };
          return activeSub;
        },
      },
      sync: { register: async () => {} },
      periodicSync: { register: async () => {}, unregister: async () => {} },
      getNotifications: async () => [],
    } as unknown as ServiceWorkerRegistration;

    const platform = platformMod.createPlatformAdapter({ host: null, window: fakeWin, document: null, navigator: fakeNav });
    const ctrl = pushClientMod.createPushController({
      platform,
      window: fakeWin,
      navigator: fakeNav,
      instanceId: 'inst_p',
      principalHash: 'ph_p',
      storeId: 'default',
      getRegistration: async () => fakeReg,
      getHello: async () => {
        enableOrder.push('getHello');
        return {
          capabilities: ['push.webpush_v1'],
          push: { enabled: true, modes: [], webpush_vapid_pubkey: vapidKey },
        };
      },
      fetch: (async (url: string, init?: RequestInit) => {
        putCalls.push({
          url,
          method: init?.method ?? 'GET',
          ...(init?.body ? { body: JSON.parse(String(init.body)) } : {}),
        });
        return new Response(JSON.stringify({ ok: true }), { status: init?.method === 'PUT' ? 201 : 200 });
      }) as typeof fetch,
    });

    const st0 = await ctrl.refresh();
    assert.equal(st0.runtimeLabel, 'Installed PWA');
    assert.equal(st0.tier, 'webpush');
    enableOrder.length = 0;
    const enableP = ctrl.enable();
    // Safari/iOS PWA requires Notification.requestPermission() synchronously inside the gesture,
    // before awaiting SW registration or /api/hello discovery.
    assert.deepEqual(enableOrder, ['requestPermission']);
    assert.equal(await enableP, true);
    assert.equal(enableOrder.filter((e) => e === 'requestPermission').length, 1);
    assert.equal(enableOrder[1], 'getHello');
    assert.equal(putCalls.some((c) => c.method === 'PUT' && c.url.startsWith('/api/push/subscriptions/')), true);

    // Frame-0 staged delta ingestion: rejects cross-partition, skips stale, applies newer & signals skipRefetch.
    const badPart = pushClientMod.evaluateStagedDelta(
      {
        v: 1, instanceId: 'inst_OTHER', principalHash: 'ph_p', storeId: 'default',
        sinceSeq: 1, headSeq: 10, eventsFloorSeq: 1, resyncRequired: false,
        badges: { unread: 1, mentions: 0, waiting: 0, decide: 0 }, messages: [], threads: [], inbox: [], brief: [],
      },
      { instanceId: 'inst_p', principalHash: 'ph_p', storeId: 'default', currentHeadSeq: 5 },
    );
    assert.equal(badPart.accepted, false);

    const stale = pushClientMod.evaluateStagedDelta(
      {
        v: 1, instanceId: 'inst_p', principalHash: 'ph_p', storeId: 'default',
        sinceSeq: 1, headSeq: 4, eventsFloorSeq: 1, resyncRequired: false,
        badges: { unread: 1, mentions: 0, waiting: 0, decide: 0 }, messages: [], threads: [], inbox: [], brief: [],
      },
      { instanceId: 'inst_p', principalHash: 'ph_p', storeId: 'default', currentHeadSeq: 5 },
    );
    assert.equal(stale.accepted, false);

    const fresh = pushClientMod.evaluateStagedDelta(
      {
        v: 1, instanceId: 'inst_p', principalHash: 'ph_p', storeId: 'default',
        sinceSeq: 5, headSeq: 12, eventsFloorSeq: 1, resyncRequired: false,
        badges: { unread: 4, mentions: 1, waiting: 1, decide: 0 }, messages: [], threads: [], inbox: [], brief: [],
      },
      { instanceId: 'inst_p', principalHash: 'ph_p', storeId: 'default', currentHeadSeq: 5 },
    );
    assert.equal(fresh.accepted, true);
    assert.equal(fresh.skipRefetch, true);
    assert.equal(fresh.appBadge, 5);

    // Sign-out wipe unsubscribes, deletes server sub, and clears badge within <= 100 ms.
    const t0 = performance.now();
    await ctrl.purgeOnSignOut();
    assert.ok(performance.now() - t0 < 100);
    assert.equal(unsubCalled, 1);
    assert.equal(badgeCleared >= 1, true);
    assert.equal(putCalls.some((c) => c.method === 'DELETE' && c.url.startsWith('/api/push/subscriptions/')), true);
  });

  it('rejects empty principalHash, respects has_more/truncated/resync, avoids badge double-count, and skips redundant /api/push/delta refetch', async () => {
    const fence = { instanceId: 'inst_f', principalHash: 'ph_f', storeId: 'default', currentHeadSeq: 5 };
    const base = {
      v: 1, instanceId: 'inst_f', principalHash: 'ph_f', storeId: 'default',
      sinceSeq: 5, headSeq: 12, eventsFloorSeq: 1, resyncRequired: false,
      badges: { unread: 3, mentions: 1, waiting: 2, decide: 1 },
      messages: [{ id: 'm12', body: 'hi', seq: 12 }], threads: [], inbox: [], brief: [],
    };
    assert.equal(pushClientMod.evaluateStagedDelta({ ...base, principalHash: '' }, fence).accepted, false);
    assert.equal(pushClientMod.evaluateStagedDelta({ ...base, principalHash: '   ' }, fence).accepted, false);
    assert.equal(pushClientMod.evaluateStagedDelta(base, { ...fence, principalHash: '' }).accepted, false);

    // Badge uses unread + needsYou when present, else unread + max(waiting, decide) to avoid double-counting.
    const ok = pushClientMod.evaluateStagedDelta(base, fence);
    assert.equal(ok.accepted, true);
    assert.equal(ok.skipRefetch, true);
    assert.equal(ok.appBadge, 5);
    const withNeedsYou = pushClientMod.evaluateStagedDelta({ ...base, badges: { ...base.badges, needs_you: 3 } }, fence);
    assert.equal(withNeedsYou.appBadge, 6);

    // Incomplete deltas (has_more / truncated / resync_required) must not signal skipRefetch.
    for (const extra of [{ has_more: true, next_since: 9 }, { truncated: true, next_since: 9 }, { resyncRequired: true }]) {
      const ev = pushClientMod.evaluateStagedDelta({ ...base, ...extra }, fence);
      assert.equal(ev.accepted, true);
      assert.equal(ev.skipRefetch, false, `expected skipRefetch=false for ${JSON.stringify(extra)}`);
    }

    // Native frame-0 staged delta skips redundant /api/push/delta for covered head_seq, fetches when incomplete or newer.
    let stagedQueue: unknown[] = [base];
    const deltaUrls: string[] = [];
    const applied: Array<{ headSeq: number; skip: boolean }> = [];
    const mkNative = (caps: string[]) => platformMod.createPlatformAdapter({
      host: Object.freeze({
        kind: 'ios', protocol: 'imp-host-v1', version: 1, bridgeVersion: 1,
        capabilities: new Set(caps),
        push: { getStatus: async () => 'prompt', enable: async () => true, disable: async () => {} },
        background: {
          setBadge: async () => true,
          clearBadge: async () => true,
          drainStagedDeltas: async () => stagedQueue,
          onStagedDelta: () => () => {},
          handoffOutbox: async () => true,
          clearStagedDeltas: async () => {},
        },
      }),
      window: null, document: null, navigator: null,
    });
    const ctrl = pushClientMod.createPushController({
      platform: mkNative(['background.delta_v1']),
      instanceId: 'inst_f',
      principalHash: 'ph_f',
      storeId: 'default',
      getHello: async () => ({
        capabilities: ['push.relay_e2ee_v1', 'push.relay_wake_v1'],
        push: { enabled: true, modes: ['e2ee', 'wake'], webpush_vapid_pubkey: null },
      }),
      onStagedDelta: (d, skip) => { applied.push({ headSeq: d.headSeq, skip }); },
      fetch: (async (url: string) => {
        deltaUrls.push(url);
        return new Response(JSON.stringify({
          v: 1, instance_id: 'inst_f', store_id: 'default',
          since_seq: 12, head_seq: 18, events_floor_seq: 1, next_since: 18,
          has_more: false, truncated: false, resync_required: false,
          badges: { unread: 1, mentions: 0, waiting: 1, decide: 1 },
          messages: [{ id: 'm18', body: 'next', seq: 18 }], threads: [], inbox: [], brief: [],
        }), { status: 200, headers: { 'content-type': 'application/json' } });
      }) as typeof fetch,
    });

    // Native host with zero matching push.relay_* caps must NOT expose discovery.modes.
    const snap = await ctrl.refresh();
    assert.deepEqual(snap.supportedModes, []);
    assert.equal(snap.canToggle, false);

    // Frame-0 drain covers seq 12 -> fetchDeltaIfNeeded(12) skips HTTP; fetchDeltaIfNeeded(18) fetches once.
    const drained = await ctrl.drainStagedDeltas(5);
    assert.equal(drained[0]?.accepted, true);
    assert.equal(drained[0]?.skipRefetch, true);
    assert.equal(ctrl.getStagedDelta()?.headSeq, 12);
    const skipRes = await ctrl.fetchDeltaIfNeeded(12, 5);
    assert.equal(skipRes.fetched, false);
    assert.equal(skipRes.skipped, true);
    assert.equal(deltaUrls.length, 0);
    const fetchRes = await ctrl.fetchDeltaIfNeeded(18, 12);
    assert.equal(fetchRes.fetched, true);
    assert.equal(fetchRes.delta?.headSeq, 18);
    assert.equal(deltaUrls.length, 1);
    assert.deepEqual(applied, [{ headSeq: 12, skip: true }, { headSeq: 18, skip: true }]);

    // Truncated frame-0 delta must NOT skip /api/push/delta refetch for the same head_seq.
    stagedQueue = [{ ...base, headSeq: 18, has_more: true, truncated: true, next_since: 9 }];
    const truncUrls: string[] = [];
    const ctrlTrunc = pushClientMod.createPushController({
      platform: mkNative(['background.delta_v1']),
      instanceId: 'inst_f',
      principalHash: 'ph_f',
      storeId: 'default',
      fetch: (async (url: string) => {
        truncUrls.push(url);
        return new Response(JSON.stringify({
          v: 1, instance_id: 'inst_f', store_id: 'default',
          since_seq: 5, head_seq: 18, events_floor_seq: 1, next_since: 18,
          has_more: false, truncated: false, resync_required: false,
          badges: { unread: 0, mentions: 0, waiting: 0, decide: 0 },
          messages: [], threads: [], inbox: [], brief: [],
        }), { status: 200 });
      }) as typeof fetch,
    });
    const td = await ctrlTrunc.drainStagedDeltas(5);
    assert.equal(td[0]?.accepted, true);
    assert.equal(td[0]?.skipRefetch, false);
    const tr = await ctrlTrunc.fetchDeltaIfNeeded(18, 5);
    assert.equal(tr.fetched, true);
    assert.equal(tr.skipped, false);
    assert.equal(truncUrls.length, 1);
  });

  it('single-prefixes subpath basePath (/sub/api/...) for default ImpClient, explicit ImpClient, and raw fetch', async () => {
    const vapidKey = pushClientMod.uint8ArrayToBase64Url(new Uint8Array(65).fill(4));
    const p256dh = pushClientMod.uint8ArrayToBase64Url(new Uint8Array(65).fill(2));
    const auth = pushClientMod.uint8ArrayToBase64Url(new Uint8Array(16).fill(3));
    const fakeWin = {
      origin: 'https://imp.example.test',
      PushManager: function PushManager() {},
      Notification: { permission: 'granted', requestPermission: async () => 'granted' },
      matchMedia: () => ({ matches: true }),
    } as unknown as Window;
    (fakeWin as unknown as Record<string, unknown>)['top'] = fakeWin;
    const fakeNav = { userAgent: 'Chrome/130', serviceWorker: {}, setAppBadge: async () => {}, clearAppBadge: async () => {} } as unknown as Navigator;
    const platform = platformMod.createPlatformAdapter({ host: null, window: fakeWin, document: null, navigator: fakeNav });
    const mkReg = () => {
      let sub: { endpoint: string; unsubscribe(): Promise<boolean>; toJSON(): Record<string, unknown> } | null = null;
      return {
        pushManager: {
          getSubscription: async () => sub,
          subscribe: async () => (sub = {
            endpoint: 'https://push.example.test/sub',
            unsubscribe: async () => { sub = null; return true; },
            toJSON: () => ({ endpoint: 'https://push.example.test/sub', keys: { p256dh, auth } }),
          }),
        },
        getNotifications: async () => [],
      } as unknown as ServiceWorkerRegistration;
    };
    const mkHandler = (seen: string[]): typeof fetch => (async (input: RequestInfo | URL, init?: RequestInit) => {
      const u = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
      seen.push(`${init?.method ?? 'GET'} ${u}`);
      if (u.endsWith('/api/hello')) {
        return new Response(JSON.stringify({
          capabilities: ['push.webpush_v1'],
          push: { enabled: true, modes: [], webpush_vapid_pubkey: vapidKey },
        }), { status: 200, headers: { 'content-type': 'application/json' } });
      }
      return new Response(JSON.stringify({ ok: true }), { status: 200, headers: { 'content-type': 'application/json' } });
    }) as typeof fetch;

    const assertSinglePrefix = (label: string, seen: string[]): void => {
      assert.ok(seen.some((s) => s === 'GET /sub/api/hello'), `${label}: missing GET /sub/api/hello in ${JSON.stringify(seen)}`);
      assert.ok(seen.some((s) => s.startsWith('PUT /sub/api/push/subscriptions/')), `${label}: missing PUT in ${JSON.stringify(seen)}`);
      assert.equal(seen.filter((s) => s.startsWith('DELETE /sub/api/push/subscriptions/')).length, 2, `${label}: expected 2 DELETEs in ${JSON.stringify(seen)}`);
      assert.equal(seen.some((s) => s.includes('/sub/sub/')), false, `${label}: double-prefixed URL in ${JSON.stringify(seen)}`);
    };

    // 1. Default internal ImpClient (no opts.fetch / opts.client).
    const origFetch = globalThis.fetch;
    const seenDefault: string[] = [];
    globalThis.fetch = mkHandler(seenDefault);
    try {
      const reg1 = mkReg();
      const c1 = pushClientMod.createPushController({
        platform, window: fakeWin, navigator: fakeNav, storage: null,
        instanceId: 'inst_sub1', principalHash: 'ph_1', storeId: 'default', basePath: '/sub/',
        getRegistration: async () => reg1,
      });
      assert.equal(await c1.enable(), true);
      await c1.disable();
      assert.equal(await c1.enable(), true);
      await c1.purgeOnSignOut();
    } finally {
      globalThis.fetch = origFetch;
    }
    assertSinglePrefix('default ImpClient', seenDefault);

    // 2. Explicit ImpClient configured with baseUrl: '/sub' (matches shell.ts).
    const seenClient: string[] = [];
    const reg2 = mkReg();
    const c2 = pushClientMod.createPushController({
      platform, window: fakeWin, navigator: fakeNav, storage: null,
      instanceId: 'inst_sub2', principalHash: 'ph_1', storeId: 'default', basePath: '/sub',
      client: clientMod.createImpClient({ baseUrl: '/sub', fetch: mkHandler(seenClient), readCoalescer: false }),
      getRegistration: async () => reg2,
    });
    assert.equal(await c2.enable(), true);
    await c2.disable();
    assert.equal(await c2.enable(), true);
    await c2.purgeOnSignOut();
    assertSinglePrefix('explicit ImpClient', seenClient);

    // 3. Raw opts.fetch.
    const seenRaw: string[] = [];
    const reg3 = mkReg();
    const c3 = pushClientMod.createPushController({
      platform, window: fakeWin, navigator: fakeNav, storage: null,
      instanceId: 'inst_sub3', principalHash: 'ph_1', storeId: 'default', basePath: '/sub',
      fetch: mkHandler(seenRaw),
      getRegistration: async () => reg3,
    });
    assert.equal(await c3.enable(), true);
    await c3.disable();
    assert.equal(await c3.enable(), true);
    await c3.purgeOnSignOut();
    assertSinglePrefix('raw fetch', seenRaw);
  });
});

describe('BG-2 R1 regression: SW cold-wake persistence, principal switch, badAuth wipe, SqlVal & concurrent outbox', () => {
  it('persists SW push context across cold restart for push, sync, pushsubscriptionchange, and purgeAuth, and resets on authScope switch & badAuth', async () => {
    const caches = makeFakeCaches();
    const { factory, dbs } = makeFakeIdb();
    const vapidKey = pushClientMod.uint8ArrayToBase64Url(new Uint8Array(65).fill(4));
    const p256dh = pushClientMod.uint8ArrayToBase64Url(new Uint8Array(65).fill(2));
    const auth = pushClientMod.uint8ArrayToBase64Url(new Uint8Array(16).fill(3));
    const reqs: Array<{ method: string; url: string; body?: unknown }> = [];
    const badges: Array<number | 'clear'> = [];
    let closed = 0;
    let unsubbed = 0;
    let deltaSeq = 20;
    let failNav401 = false;

    const mkSw = (authScope?: string) => swMod.createSwController({
      origin: 'https://imp.example.test',
      instanceId: 'inst_cold',
      ...(authScope ? { authScope } : {}),
      caches,
      indexedDB: factory,
      setAppBadge: async (n?: number) => { badges.push(n ?? 0); },
      clearAppBadge: async () => { badges.push('clear'); },
      registration: {
        showNotification: async () => {},
        getNotifications: async () => [{ tag: 't1', data: { instanceId: 'inst_cold' }, close: () => { closed += 1; } }],
        pushManager: {
          getSubscription: async () => ({ endpoint: 'https://push.example.test/old', unsubscribe: async () => { unsubbed += 1; return true; } }),
          subscribe: async () => ({
            endpoint: 'https://push.example.test/rotated',
            toJSON: () => ({ endpoint: 'https://push.example.test/rotated', keys: { p256dh, auth } }),
          }),
        },
        periodicSync: { unregister: async () => {} },
      },
      fetch: (async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
        const method = input instanceof Request ? input.method : (init?.method ?? 'GET');
        const rawBody = method === 'POST' || method === 'PUT'
          ? (input instanceof Request ? await input.text() : String(init?.body ?? ''))
          : '';
        reqs.push({ method, url, ...(rawBody ? { body: JSON.parse(rawBody) } : {}) });
        if (url.includes('/api/push/delta')) {
          return new Response(JSON.stringify({
            v: 1, instance_id: 'inst_cold', store_id: 'default',
            since_seq: 10, head_seq: deltaSeq, events_floor_seq: 1, next_since: deltaSeq,
            has_more: false, truncated: false, resync_required: false,
            badges: { unread: 3, mentions: 0, waiting: 2, decide: 1 },
            messages: [{ id: `m-${deltaSeq}`, seq: deltaSeq }], threads: [], inbox: [], brief: [],
          }), { status: 200, headers: { 'content-type': 'application/json' } });
        }
        if (url.includes('/api/commit')) return new Response(JSON.stringify({ head_seq: 21 }), { status: 200 });
        if (url.includes('/api/push/subscriptions/')) return new Response(JSON.stringify({ ok: true }), { status: 200 });
        if (failNav401) return new Response('expired', { status: 401 });
        return new Response('<!doctype html>', { status: 200, headers: { 'content-type': 'text/html' } });
      }) as typeof fetch,
    });

    // Warm SW sets context once (without calling precache); CacheStorage stays free of non-ver buckets.
    const sw1 = mkSw();
    await sw1.setPushContext({
      principalHash: 'ph_alice', storeId: 'default', subscriptionId: 'sub_cold', lastSeq: 10, vapidPublicKey: vapidKey,
    });
    assert.deepEqual(await caches.keys(), []);
    assert.equal([...dbs.keys()].some((k) => k.startsWith('imp-ui-v2:')), false, 'push context DB must not pollute imp-ui-v2: namespace');

    // Cold SW #2 wakes on push with NO setPushContext call.
    const sw2 = mkSw();
    const pRes = await sw2.handlePush({ kind: 'mention', title: 'Hi', body: 'Wake', seq: 20 });
    assert.equal(pRes.deltaPrewarmed, true);
    assert.equal(pRes.badge, 5, 'badge must be unread + max(waiting, decide) = 5, not 6');
    assert.ok(reqs.some((r) => r.url.includes('/api/push/delta?since=10') && r.url.includes('subscription_id=sub_cold')));
    // Duplicate push for already-covered seq skips redundant /api/push/delta fetch.
    const deltaBefore = reqs.filter((r) => r.url.includes('/api/push/delta')).length;
    await sw2.handlePush({ kind: 'mention', title: 'Dup', body: 'Same', seq: 20 });
    assert.equal(reqs.filter((r) => r.url.includes('/api/push/delta')).length, deltaBefore);

    // Cold SW #3 drains staged delta, flushes outbox on sync, and rotates subscription on pushsubscriptionchange.
    const aliceDb = dbs.get('imp-ui-v2:inst_cold:ph_alice:default')!;
    aliceDb.get('outbox')!.set('0', {
      order: 0,
      entry: {
        clientOpId: 'op-cold-1', storeId: 'default', door: 'two-way', dependsOn: [],
        preconditions: [], ops: [{ PutNode: { id: 'n1', body: { ok: true } } }],
        baseSnapshot: {}, status: 'queued', attempts: 0, createdAt: 1,
      },
    });
    const sw3 = mkSw();
    assert.equal((await sw3.drainStagedDeltas())?.['head_seq'], 20);
    const sRes = await sw3.handleSync(swMod.SW_OUTBOX_SYNC_TAG);
    assert.equal(sRes.flushed, 1);
    const rotated = await mkSw().handlePushSubscriptionChange({});
    assert.equal(rotated, true);
    assert.ok(reqs.some((r) => r.method === 'PUT' && r.url.endsWith('/api/push/subscriptions/sub_cold')));

    // Cold SW #4 runs purgeAuth with NO setPushContext call -> wipes Alice's staged delta & persisted context.
    const sw4 = mkSw();
    await sw4.purgeAuth();
    assert.equal(await mkSw().drainStagedDeltas('ph_alice', 'default'), null);
    assert.equal(await mkSw().handlePushSubscriptionChange({}), false);
    assert.ok(unsubbed >= 1 && closed >= 1 && badges.includes('clear'));

    // Principal switch via setMode(authScope) resets pushPh/pushSubId/pushLastSeq/memStaged and wipes Alice's staged delta.
    deltaSeq = 30;
    const sw5 = mkSw('ph_alice');
    await sw5.setPushContext({ principalHash: 'ph_alice', storeId: 'default', subscriptionId: 'sub_alice', lastSeq: 25, vapidPublicKey: vapidKey });
    assert.equal((await sw5.handlePush({ kind: 'mention', title: 'A', body: 'a', seq: 30 })).deltaPrewarmed, true);
    await sw5.setMode({ authScope: 'ph_bob' });
    assert.equal(await sw5.drainStagedDeltas('ph_alice', 'default'), null);
    assert.equal(await sw5.handlePushSubscriptionChange({}), false);
    deltaSeq = 5;
    reqs.length = 0;
    assert.equal((await sw5.handlePush({ kind: 'mention', title: 'B', body: 'b', seq: 5 })).deltaPrewarmed, true);
    assert.ok(reqs.some((r) => r.url.includes('since=0') && !r.url.includes('sub_alice')));
    assert.equal((await sw5.drainStagedDeltas('ph_bob', 'default'))?.['head_seq'], 5);
    assert.equal(await sw5.drainStagedDeltas('ph_alice', 'default'), null);

    // badAuth (401 navigation) also invokes wipePushState() and prevents live SW from reusing stale asc.
    failNav401 = true;
    const closedBefore = closed;
    const navReq = Object.defineProperty(new Request('https://imp.example.test/'), 'mode', { value: 'navigate' });
    const navRes = await sw5.handleFetch(navReq, '', 'c-nav')!;
    assert.equal(navRes.status, 401);
    assert.ok(closed > closedBefore);
    assert.equal(await sw5.drainStagedDeltas('ph_bob', 'default'), null);
    const reqsAfter401 = reqs.length;
    assert.equal((await sw5.handlePush({ kind: 'mention', title: 'Stale', body: 's', seq: 9 })).deltaPrewarmed, false);
    assert.equal(reqs.length, reqsAfter401, 'post-purge live SW must not fetch delta using stale asc');

    // badAuth (401 precache shell) also invokes wipePushState().
    failNav401 = false;
    deltaSeq = 12;
    await sw5.setPushContext({ principalHash: 'ph_bob', storeId: 'default', lastSeq: 10 });
    assert.equal((await sw5.handlePush({ kind: 'mention', title: 'B2', body: 'b2', seq: 12 })).deltaPrewarmed, true);
    failNav401 = true;
    const closedBeforePre = closed;
    const preAck = await sw5.precache('v401', ['/shell.html'], '/shell.html');
    assert.equal(preAck.type === 'PRECACHE_ACK' && preAck.error, 'Auth');
    assert.ok(closed > closedBeforePre);
    assert.equal(await sw5.drainStagedDeltas('ph_bob', 'default'), null);
  });

  it('encodes Table* CommitOps/Preconditions as tagged SqlVal and preserves concurrent IDB outbox enqueues during handleSync', async () => {
    const caches = makeFakeCaches();
    const { factory, dbs } = makeFakeIdb();
    const dbName = 'imp-ui-v2:inst_tbl:ph_u:default';
    const outboxMap = new Map<string, unknown>([
      ['0', {
        order: 0,
        entry: {
          clientOpId: 'op-table-1',
          storeId: 'default',
          door: 'two-way',
          dependsOn: [],
          preconditions: [
            { TableVersion: { table: 'ui_read_markers', pk: 'rm:1', expected: 2 } },
            { NodeVersion: { id: 'n-1', expected: 1 } },
          ],
          ops: [
            {
              TablePut: {
                table: 'ui_read_markers',
                pk: 'rm:1',
                values: { id: 'rm:1', last_read_seq: 42, ratio: 1.5, pinned: true, note: null, lit: 'Null' },
                silent: true,
              },
            },
            { TablePatch: { table: 'ui_read_markers', pk: 7, fields: { pinned: false } } },
            { TableDelete: { table: 'ui_read_markers', pk: 'rm:old', silent: false } },
          ],
          baseSnapshot: {},
          status: 'queued',
          attempts: 0,
          createdAt: 1,
        },
      }],
    ]);
    dbs.set(dbName, new Map([['outbox', outboxMap], ['local', new Map()], ['meta', new Map()]]));

    const bodies: unknown[] = [];
    const sw = swMod.createSwController({
      origin: 'https://imp.example.test',
      instanceId: 'inst_tbl',
      caches,
      indexedDB: factory,
      fetch: (async (input: RequestInfo | URL) => {
        const req = input as Request;
        if (req.url.includes('/api/commit')) {
          bodies.push(JSON.parse(await req.text()));
          // Simulate concurrent foreground state.enqueue() while SW awaits POST /api/commit.
          outboxMap.set('1', {
            order: 1,
            entry: {
              clientOpId: 'op-concurrent-fg',
              storeId: 'default',
              door: 'two-way',
              dependsOn: [],
              preconditions: [],
              ops: [{ PutNode: { id: 'msg-fg', body: { body: 'do not drop' } } }],
              baseSnapshot: {},
              status: 'queued',
              attempts: 0,
              createdAt: 2,
            },
          });
          return new Response(JSON.stringify({ head_seq: 99 }), { status: 200 });
        }
        return new Response('not found', { status: 404 });
      }) as typeof fetch,
    });

    await sw.setPushContext({ principalHash: 'ph_u', storeId: 'default' });
    const res = await sw.handleSync(swMod.SW_OUTBOX_SYNC_TAG);
    assert.equal(res.ok, true);
    assert.equal(res.flushed, 1);
    assert.equal(res.remaining, 1);
    assert.deepEqual(bodies, [{
      client_op_id: 'op-table-1',
      preconditions: [
        { TableVersion: { table: 'ui_read_markers', pk: { Text: 'rm:1' }, expected: 2 } },
        { NodeVersion: { id: 'n-1', expected: 1 } },
      ],
      ops: [
        {
          TablePut: {
            table: 'ui_read_markers',
            pk: { Text: 'rm:1' },
            values: {
              id: { Text: 'rm:1' },
              last_read_seq: { Int: 42 },
              ratio: { Real: 1.5 },
              pinned: { Bool: true },
              note: 'Null',
              lit: { Text: 'Null' },
            },
            silent: true,
          },
        },
        { TablePatch: { table: 'ui_read_markers', pk: { Int: 7 }, fields: { pinned: { Bool: false } } } },
        { TableDelete: { table: 'ui_read_markers', pk: { Text: 'rm:old' }, silent: false } },
      ],
    }]);

    const rows = [...outboxMap.values()] as Array<{ order: number; entry: Record<string, unknown> }>;
    rows.sort((a, b) => a.order - b.order);
    assert.deepEqual(rows.map((r) => [r.entry['clientOpId'], r.entry['status']]), [
      ['op-table-1', 'acked'],
      ['op-concurrent-fg', 'queued'],
    ]);
  });

  it('aligns server-stamped principal_hash across SW, push_client, and native staged deltas while rejecting mismatches and anon drift', async () => {
    // Cross-language SHA-256 prefix-32 vectors matching Rust delta.rs and iOS PrincipalHash.
    const phAlice = offlineMod.computePrincipalHash('alice', true);
    const phBob = offlineMod.computePrincipalHash('bob', true);
    const phOwner = offlineMod.computePrincipalHash('human:owner', true);
    const phAliceEmail = offlineMod.computePrincipalHash('human:Alice@Example.com', true);
    const phAnon = offlineMod.computePrincipalHash('', false);
    assert.equal(phAlice, 'eda95b9f20dd32b1a4734df3d71c5e0b');
    assert.equal(offlineMod.computePrincipalHash('alice', false), phAlice);
    assert.equal(phBob, '982d33977f5f6cfdccab746598853f11');
    assert.equal(phOwner, '3e42b57309fcaff36495f8aa68182fc5');
    assert.equal(offlineMod.computePrincipalHash('', true), phOwner);
    assert.equal(phAliceEmail, 'ba8c64e9692a4b9cff66361e710f5930');
    assert.equal(phAnon, '5430eeed859cad61d925097ec4f53246');

    const mkDelta = (overrides: Record<string, unknown> = {}): Record<string, unknown> => ({
      v: 1,
      instance_id: 'inst_align',
      principal_hash: phAlice,
      store_id: 'default',
      store_uid: 'uid_1',
      schema_version: 1,
      since_seq: 10,
      head_seq: 15,
      events_floor_seq: 0,
      next_since: 15,
      has_more: false,
      truncated: false,
      resync_required: false,
      badges: { unread: 1, mentions: 0, waiting: 0, decide: 0 },
      messages: [{ id: 'm15', body: 'ok', seq: 15 }],
      threads: [],
      inbox: [],
      brief: [],
      ...overrides,
    });

    const aliceFence = { instanceId: 'inst_align', principalHash: phAlice, storeId: 'default', currentHeadSeq: 10 };
    assert.equal(pushClientMod.evaluateStagedDelta(mkDelta(), aliceFence).accepted, true);
    // Legacy native fallback (raw human:owner or raw human:Alice@Example.com), distinct bob,
    // anon, wrong instanceId, and wrong storeId all fail closed as partition_mismatch.
    for (const bad of [
      mkDelta({ principal_hash: phOwner }),
      mkDelta({ principal_hash: phAliceEmail }),
      mkDelta({ principal_hash: phBob }),
      mkDelta({ principal_hash: phAnon }),
      mkDelta({ principal_hash: null }),
      mkDelta({ instance_id: 'inst_other' }),
      mkDelta({ store_id: 'extra' }),
    ]) {
      const ev = pushClientMod.evaluateStagedDelta(bad, aliceFence);
      assert.equal(ev.accepted, false);
      assert.equal(ev.reason, 'partition_mismatch');
    }

    // authRequired = false empty-user (`anon`) fence accepts only anon and rejects alice/owner.
    const anonFence = { instanceId: 'inst_align', principalHash: phAnon, storeId: 'default', currentHeadSeq: 10 };
    assert.equal(pushClientMod.evaluateStagedDelta(mkDelta({ principal_hash: phAnon }), anonFence).accepted, true);
    assert.equal(pushClientMod.evaluateStagedDelta(mkDelta({ principal_hash: phAlice }), anonFence).reason, 'partition_mismatch');
    assert.equal(pushClientMod.evaluateStagedDelta(mkDelta({ principal_hash: phOwner }), anonFence).reason, 'partition_mismatch');

    // push_client.fetchDeltaIfNeeded honors server-stamped principal_hash, rejects bob/null, and
    // still supports older servers omitting principal_hash.
    const legacy = mkDelta({ since_seq: 15, head_seq: 20, next_since: 20 });
    delete legacy['principal_hash'];
    const responses = [
      mkDelta({ principal_hash: phBob }),
      mkDelta({ principal_hash: null }),
      mkDelta({ principal_hash: phAlice }),
      legacy,
    ];
    let idx = 0;
    const ctrl = pushClientMod.createPushController({
      platform: platformMod.createPlatformAdapter({ host: null, window: null, document: null, navigator: null }),
      instanceId: 'inst_align',
      principalHash: phAlice,
      storeId: 'default',
      fetch: (async () => new Response(JSON.stringify(responses[idx++]), { status: 200 })) as typeof fetch,
    });
    assert.equal((await ctrl.fetchDeltaIfNeeded(15, 10)).delta, null);
    assert.equal((await ctrl.fetchDeltaIfNeeded(15, 10)).delta, null);
    assert.equal((await ctrl.fetchDeltaIfNeeded(15, 10)).delta?.headSeq, 15);
    assert.equal((await ctrl.fetchDeltaIfNeeded(20, 15)).delta?.headSeq, 20);
    ctrl.dispose();

    // PWA SW setPushContext accepts matching server principal_hash and rejects bob/owner/store mismatch.
    const { factory } = makeFakeIdb();
    const swResponses = [
      mkDelta({ principal_hash: phBob }),
      mkDelta({ principal_hash: phOwner }),
      mkDelta({ store_id: 'extra' }),
      mkDelta({ principal_hash: phAlice }),
    ];
    let swIdx = 0;
    const sw = swMod.createSwController({
      origin: 'https://imp.example.test',
      instanceId: 'inst_align',
      caches: makeFakeCaches(),
      indexedDB: factory,
      fetch: (async () => new Response(JSON.stringify(swResponses[swIdx++]), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      })) as typeof fetch,
    });
    await sw.setPushContext({ principalHash: phAlice, storeId: 'default', lastSeq: 10 });
    assert.equal(await sw.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), false);
    assert.equal(await sw.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), false);
    assert.equal(await sw.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), false);
    assert.equal(await sw.drainStagedDeltas(phAlice, 'default'), null);
    assert.equal(await sw.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), true);
    const staged = await sw.drainStagedDeltas(phAlice, 'default');
    assert.equal(staged?.['head_seq'], 15);
    assert.equal(staged?.['principal_hash'], phAlice);
    assert.equal(await sw.drainStagedDeltas(phBob, 'default'), null);
    assert.equal(await sw.drainStagedDeltas(phOwner, 'default'), null);
  });
});

describe('Native ImpHost outbox payload shaping, paginated receipt drain & idempotent reconciliation', () => {
  const mkEntry = (overrides: Record<string, unknown> = {}) => ({
    clientOpId: 'op-1',
    storeId: 'default',
    door: 'two-way' as const,
    dependsOn: [] as readonly string[],
    preconditions: [] as readonly unknown[],
    ops: [{ PatchNode: { id: 'n-1', patch: { title: 'ok' } } }] as readonly unknown[],
    baseSnapshot: {},
    status: 'queued' as const,
    attempts: 0,
    createdAt: 1_000_000,
    ...overrides,
  });

  it('shapes wire-encoded commit & blob payloads within 64 KiB and downgrades one-way, oversized, tainted, and dep-blocked ops to probe-only hints', async () => {
    const blobId = 'c'.repeat(64);
    const bigBlobId = 'd'.repeat(64);
    const blobs = new Map<string, { id: string; mime: string; filename: string; size: number; data: Blob; state: 'staged'; pinned: 1; pinRefs: string[]; createdAt: number; touchedAt: number }>([
      [blobId, {
        id: blobId, mime: 'text/plain; charset=utf-8', filename: 'dir/hello.txt', size: 5,
        data: new Blob(['hello'], { type: 'text/plain' }), state: 'staged', pinned: 1, pinRefs: ['op:op-blob'], createdAt: 1, touchedAt: 1,
      }],
      [bigBlobId, {
        id: bigBlobId, mime: 'application/octet-stream', filename: 'huge.bin', size: 52_000,
        data: new Blob([new Uint8Array(52_000)]), state: 'staged', pinned: 1, pinRefs: ['op:op-blob-big'], createdAt: 1, touchedAt: 1,
      }],
    ]);

    const shaped = await pushClientMod.shapeNativeOutboxHandoff([
      mkEntry({
        clientOpId: 'op-tbl',
        preconditions: [{ TableVersion: { table: 'ui_read_markers', pk: 'rm:1', expected: 2 } }],
        ops: [{ TablePut: { table: 'ui_read_markers', pk: 'rm:1', values: { id: 'rm:1', seq: 7, note: null, ok: true }, silent: true } }],
      }),
      mkEntry({
        clientOpId: 'op-blob',
        ops: [],
        action: { kind: 'blob.upload', payload: { blobId, filename: 'dir/hello.txt', mime: 'text/plain; charset=utf-8', size: 5 } },
        blobRefs: [blobId],
      }),
      mkEntry({
        clientOpId: 'op-blob-big',
        ops: [],
        action: { kind: 'blob.upload', payload: { blobId: bigBlobId, filename: 'huge.bin', mime: 'application/octet-stream', size: 52_000 } },
        blobRefs: [bigBlobId],
      }),
      mkEntry({
        clientOpId: 'op-dep-blocked',
        dependsOn: ['op-blob-big'],
        ops: [{ PatchNode: { id: 'n-dep', patch: { ready: true } } }],
      }),
      mkEntry({
        clientOpId: 'op-oneway',
        door: 'one-way',
        status: 'inflight',
        ops: [{ DeleteNode: { id: 'n-del' } }],
      }),
      mkEntry({
        clientOpId: 'op-oversized',
        ops: [{ PutNode: { id: 'n-big', body: { text: 'z'.repeat(66_000) } } }],
      }),
      mkEntry({
        clientOpId: 'op-tier1',
        ops: [{ PutNode: { id: 'n-sec', body: { refresh_token: 'nope' } } }],
      }),
      mkEntry({
        clientOpId: 'op-other-store',
        storeId: 'extra',
      }),
    ] as never, {
      storeId: 'default',
      getBlob: async (id: string) => blobs.get(id) ?? null,
    });

    const byId = new Map(shaped.map((it) => [it.clientOpId, it]));
    assert.equal(byId.has('op-other-store'), false, 'mismatched storeId must be excluded');

    // Table commit is wire-encoded with tagged SqlVal.
    const tbl = byId.get('op-tbl')!;
    assert.deepEqual(tbl.preconditions, [{ TableVersion: { table: 'ui_read_markers', pk: { Text: 'rm:1' }, expected: 2 } }]);
    assert.deepEqual(tbl.ops, [{
      TablePut: {
        table: 'ui_read_markers',
        pk: { Text: 'rm:1' },
        values: { id: { Text: 'rm:1' }, seq: { Int: 7 }, note: 'Null', ok: { Bool: true } },
        silent: true,
      },
    }]);

    // Small blob has standard base64 + sanitized mimeType (no ; charset) + sanitized filename (no /).
    const bl = byId.get('op-blob')!;
    assert.equal(bl.blobBase64, 'aGVsbG8=');
    assert.equal(bl.mimeType, 'text/plain');
    assert.equal(bl.filename, 'hello.txt');
    assert.equal(bl.blobId, blobId);

    // Oversized blob, dep-blocked commit, one-way op, oversized commit, and Tier-1 tainted commit all become probe-only hints.
    assert.equal(byId.get('op-blob-big')?.blobBase64, undefined);
    assert.equal(byId.get('op-dep-blocked')?.ops, undefined);
    assert.equal(byId.get('op-oneway')?.ops, undefined);
    assert.equal(byId.get('op-oneway')?.needsProbe, true);
    assert.equal(byId.get('op-oversized')?.ops, undefined);
    assert.equal(byId.get('op-tier1')?.ops, undefined);
  });

  it('drains paginated receipts with bounded loop, deduplicates live+drained receipts, reconciles all 5 statuses idempotently, and drops store-mismatch / post-signOut receipts', async () => {
    const pages: Array<Array<Record<string, unknown>>> = [
      [
        { clientOpId: 'op-ack', storeId: 'default', kind: 'commit', status: 'acked', deduped: false, seq: 33, httpStatus: 200, settledAtMs: 100 },
        { clientOpId: 'op-cf', storeId: 'default', kind: 'commit', status: 'conflict', deduped: false, httpStatus: 409, settledAtMs: 101 },
      ],
      [
        { clientOpId: 'op-rej', storeId: 'default', kind: 'commit', status: 'failed', deduped: false, httpStatus: 200, settledAtMs: 102 },
        { clientOpId: 'op-403', storeId: 'default', kind: 'commit', status: 'failed', deduped: false, httpStatus: 403, settledAtMs: 103 },
        { clientOpId: 'op-unk', storeId: 'default', kind: 'commit', status: 'unknown', deduped: false, settledAtMs: 104 },
      ],
      [
        { clientOpId: 'op-nf-2w', storeId: 'default', kind: 'commit', status: 'not_found', deduped: false, httpStatus: 404, settledAtMs: 105 },
        { clientOpId: 'op-nf-1w', storeId: 'default', kind: 'commit', status: 'not_found', deduped: false, httpStatus: 404, settledAtMs: 106 },
        { clientOpId: 'op-blob', storeId: 'default', kind: 'blob.upload', status: 'acked', deduped: true, blobId: 'e'.repeat(64), httpStatus: 200, settledAtMs: 107 },
        { clientOpId: 'op-wrong-store', storeId: 'other', kind: 'commit', status: 'acked', deduped: false, seq: 99, settledAtMs: 108 },
        { clientOpId: 'op-missing', storeId: 'default', kind: 'commit', status: 'acked', deduped: false, seq: 99, settledAtMs: 109 },
      ],
    ];
    let drainCalls = 0;
    const listeners = new Set<(x: unknown) => void>();
    const host = Object.freeze({
      kind: 'ios', protocol: 'imp-host-v1', version: 1, bridgeVersion: 1,
      capabilities: new Set(['background.outbox_v1']),
      background: {
        handoffOutbox: async () => true,
        drainOutboxReceipts: async () => { drainCalls += 1; return pages.shift() ?? []; },
        onOutboxReceipts: (fn: (x: unknown) => void) => { listeners.add(fn); return () => listeners.delete(fn); },
      },
    });
    const platform = platformMod.createPlatformAdapter({ host, window: null, document: null, navigator: null });

    let stopped = false;
    let outbox = [
      mkEntry({ clientOpId: 'op-ack', status: 'queued' }),
      mkEntry({ clientOpId: 'op-cf', status: 'queued' }),
      mkEntry({ clientOpId: 'op-rej', status: 'inflight' }),
      mkEntry({ clientOpId: 'op-403', status: 'queued' }),
      mkEntry({ clientOpId: 'op-unk', status: 'inflight' }),
      mkEntry({ clientOpId: 'op-nf-2w', status: 'inflight', needsProbe: true, createdAt: 999_000 }),
      mkEntry({ clientOpId: 'op-nf-1w', door: 'one-way', status: 'inflight', createdAt: 999_000 }),
      mkEntry({ clientOpId: 'op-blob', ops: [], action: { kind: 'blob.upload', payload: { blobId: 'e'.repeat(64) } }, blobRefs: ['e'.repeat(64)] }),
      mkEntry({ clientOpId: 'op-wrong-store', status: 'queued' }),
      mkEntry({ clientOpId: 'op-late', status: 'queued' }),
    ];
    const promoted: string[] = [];
    const notified: string[] = [];
    const bridge = pushClientMod.createNativeOutboxBridge({
      platform,
      storeId: 'default',
      getOutbox: () => outbox as never,
      getLastSeq: () => 20,
      loadOutbox: async () => outbox as never,
      saveOutbox: async (next, so) => {
        outbox = [...next] as typeof outbox;
        if (so?.promoteBlobs) promoted.push(...so.promoteBlobs);
      },
      notifyStateOutbox: (changed) => { notified.push(...changed.map((c) => `${c.clientOpId}:${c.status}`)); },
      isStopped: () => stopped,
      now: () => 1_000_000,
    });

    // Deliver op-ack first via onOutboxReceipts, then drain all 3 pages (op-ack must deduplicate!).
    for (const fn of listeners) {
      fn([{ clientOpId: 'op-ack', storeId: 'default', kind: 'commit', status: 'acked', deduped: false, seq: 33, httpStatus: 200, settledAtMs: 100 }]);
    }
    await new Promise((r) => setTimeout(r, 10));
    await bridge.drainAndReconcile();
    assert.equal(drainCalls, 4, 'must loop drainOutboxReceipts through all 3 pages plus terminating empty page');

    const byId = new Map(outbox.map((e) => [e.clientOpId, e]));
    assert.equal(byId.get('op-ack')?.status, 'acked');
    assert.equal((byId.get('op-ack') as { ackSeq?: number })?.ackSeq, 33);
    assert.equal(byId.get('op-cf')?.status, 'conflict');
    assert.equal(byId.get('op-rej')?.status, 'failed');
    assert.equal((byId.get('op-rej') as { error?: { kind: string } })?.error?.kind, 'backend');
    assert.equal(byId.get('op-403')?.status, 'failed');
    assert.equal((byId.get('op-403') as { error?: { kind: string } })?.error?.kind, 'permission');
    assert.equal(byId.get('op-unk')?.status, 'unknown');
    assert.equal(byId.get('op-nf-2w')?.status, 'queued');
    assert.equal((byId.get('op-nf-2w') as { needsProbe?: boolean })?.needsProbe, false);
    assert.equal(byId.get('op-nf-1w')?.status, 'unknown', 'one-way op must NEVER be auto-requeued on not_found');
    assert.equal(byId.get('op-blob')?.status, 'acked');
    assert.deepEqual(promoted, ['e'.repeat(64)]);
    assert.equal(byId.get('op-wrong-store')?.status, 'queued', 'receipt for another storeId must be ignored');
    assert.equal(notified.filter((x) => x === 'op-ack:acked').length, 1, 'duplicate live+drained receipt must apply only once');

    // Late receipts after sign-out/abort must be dropped completely.
    stopped = true;
    for (const fn of listeners) {
      fn([{ clientOpId: 'op-late', storeId: 'default', kind: 'commit', status: 'acked', deduped: false, seq: 88, settledAtMs: 200 }]);
    }
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(byId.get('op-late')?.status, 'queued');
    bridge.dispose();

    // Buggy host returning infinite pages must terminate at maxPages without hanging.
    let buggyCalls = 0;
    const buggyPlatform = platformMod.createPlatformAdapter({
      host: Object.freeze({
        kind: 'ios', protocol: 'imp-host-v1', version: 1, bridgeVersion: 1,
        capabilities: new Set(['background.outbox_v1']),
        background: {
          drainOutboxReceipts: async () => {
            buggyCalls += 1;
            return [{ clientOpId: `op-inf-${buggyCalls}`, storeId: 'default', kind: 'commit', status: 'acked', deduped: false, seq: buggyCalls, settledAtMs: buggyCalls }];
          },
        },
      }),
      window: null, document: null, navigator: null,
    });
    const bounded = await pushClientMod.drainAllOutboxReceipts(buggyPlatform, { maxPages: 4 });
    assert.equal(buggyCalls, 4);
    assert.equal(bounded.length, 4);
  });
});

describe('RC S10b: SW bounded Option B wake staging & shared ReadCache ingestion', () => {
  const mkTreeEtag = (uid: string, vs: string, dr: number, vr: number, qh = 'q1'): string =>
    `W/"query:${uid}:${vs}:${dr}:${vr}:${qh}"`;

  const mkPushDelta = (overrides: Record<string, unknown> = {}): Record<string, unknown> => ({
    v: 1,
    instance_id: 'inst_s10b',
    store_id: 'default',
    store_uid: 'uid_s10b_0001',
    schema_version: 2,
    since_seq: 10,
    head_seq: 25,
    events_floor_seq: 1,
    next_since: 25,
    has_more: false,
    truncated: false,
    resync_required: false,
    badges: { unread: 2, mentions: 1, waiting: 1, decide: 0 },
    messages: [],
    threads: [],
    inbox: [],
    brief: [],
    events: [],
    ...overrides,
  });

  const mkEventsPage = (overrides: Record<string, unknown> = {}): Record<string, unknown> => ({
    store_uid: 'uid_s10b_0001',
    schema_version: 2,
    rev_epoch: 'ep_s10b_1',
    acl_epoch: 3,
    since_seq: 10,
    head_seq: 25,
    events_floor_seq: 1,
    next_since: 25,
    has_more: false,
    truncated: false,
    resync_required: false,
    events: [
      { seq: 21, kind: 'edge.put', payload: { kind: 'replies_to', src: 'node:msg-21', dst: 'node:root-ev1' } },
      { seq: 22, kind: 'edge.deleted', payload: { kind: 'replies_to', src: 'node:msg-22', dst: 'root-ev2' } },
      { seq: 23, kind: 'edge.put', payload: { kind: 'other_kind', src: 'node:msg-23', dst: 'node:root-ignored' } },
      { seq: 24, kind: 'node.put', target: 'node:msg-24', payload: { id: 'msg-24', tags: ['message'] } },
    ],
    ...overrides,
  });

  const mkIncomingTrees = (roots: readonly string[], overrides: Record<string, unknown> = {}): Record<string, unknown> => ({
    store_uid: 'uid_s10b_0001',
    schema_version: 2,
    rev_epoch: 'ep_s10b_1',
    acl_epoch: 3,
    head_seq: 25,
    trees: roots.map((r, i) => ({
      root_id: r,
      result: { items: [{ id: `rep-${r}`, body: { body: `reply for ${r}` }, tags: ['message'] }], has_more: false },
      etag: mkTreeEtag('uid_s10b_0001', 'vs_alice', 25, 3, `h${i}`),
      body_truncated: false,
    })),
    missing: [],
    has_more: false,
    truncated: false,
    remaining_root_ids: [],
    ...overrides,
  });

  it('runs showNotification/badge before Option B POSTs, prioritizes route.thread, caps roots <=25 & payload <=256 KiB, and skips on visible/saveData/2g/low-quota', async () => {
    const { factory } = makeFakeIdb();
    const order: string[] = [];
    const postBodies: Array<Record<string, unknown>> = [];
    let releasePosts!: () => void;
    const postGate = new Promise<void>((r) => { releasePosts = r; });

    const sw = swMod.createSwController({
      origin: 'https://imp.example.test',
      instanceId: 'inst_s10b',
      caches: makeFakeCaches(),
      indexedDB: factory,
      registration: {
        showNotification: async () => { order.push('showNotification'); },
        getNotifications: async () => [],
      },
      setAppBadge: async (n) => { order.push(`badge:${n}`); },
      listClients: async () => [
        { id: 'c-hidden', url: 'https://imp.example.test/?view=chat', visibilityState: 'hidden', focused: false, postMessage: () => {} },
      ],
      estimateStorage: async () => ({ quota: 200_000_000, usage: 20_000_000 }),
      fetch: (async (input: RequestInfo | URL) => {
        const req = input instanceof Request ? input : new Request(String(input));
        if (req.url.includes('/api/push/delta')) {
          order.push('delta');
          return new Response(JSON.stringify(mkPushDelta()), { status: 200, headers: { 'content-type': 'application/json' } });
        }
        if (req.url === 'https://imp.example.test/stores/default/api/v1/query' && req.method === 'POST') {
          const body = JSON.parse(await req.text()) as Record<string, unknown>;
          postBodies.push(body);
          order.push(`query:${String(body['op'])}`);
          await postGate;
          if (body['op'] === 'events_page') {
            // Emit 30 edge.put destinations so we verify <= 25 root cap + route.thread first + dedup.
            const evs = [
              { seq: 20, kind: 'edge.put', payload: { kind: 'replies_to', dst: 'node:th-target' } },
              ...Array.from({ length: 30 }, (_, i) => ({
                seq: 21 + i, kind: 'edge.put', payload: { kind: 'replies_to', dst: `node:th-${i}` },
              })),
              { seq: 99, kind: 'edge.put', payload: { kind: 'unrelated_edge', dst: 'node:th-skip' } },
            ];
            return new Response(JSON.stringify({ result: mkEventsPage({ head_seq: 55, next_since: 55, events: evs }) }), { status: 200 });
          }
          if (body['op'] === 'incoming_trees') {
            const q = body['query'] as { root_ids: string[] };
            return new Response(JSON.stringify({ result: mkIncomingTrees(q.root_ids.slice(0, 2), { head_seq: 55 }) }), { status: 200 });
          }
        }
        return new Response('not found', { status: 404 });
      }) as typeof fetch,
    });

    await sw.setPushContext({
      principalHash: 'ph_alice',
      storeId: 'default',
      lastSeq: 10,
      storeApiBase: '/stores/default/',
      storeUid: 'uid_s10b_0001',
      schemaVersion: 2,
      revEpoch: 'ep_s10b_1',
      aclEpoch: 3,
      viewerScope: 'vs_alice',
      treeQuery: pushClientMod.STAGED_TREE_QUERY_DEFAULTS,
    });

    const pushPromise = sw.handlePush({
      v: 1, kind: 'mention', title: 'Ping', body: 'Hello', badge: 4, seq: 55,
      route: { view: 'chat', channel: 'main', thread: 'th-target' },
    });
    // Wait briefly for showNotification + badge + delta before unblocking POSTs.
    await new Promise((r) => setTimeout(r, 20));
    assert.ok(order.includes('badge:4'), 'badge must run immediately before POSTs');
    assert.ok(order.includes('showNotification'), 'showNotification must run before POSTs');
    assert.ok(order.indexOf('showNotification') < order.indexOf('query:events_page'));
    releasePosts();
    const res = await pushPromise;
    assert.equal(res.shown, true);
    assert.equal(res.deltaPrewarmed, true);

    const itReq = postBodies.find((b) => b['op'] === 'incoming_trees');
    assert.ok(itReq, 'expected incoming_trees POST');
    const rootIds = (itReq['query'] as { root_ids: string[] }).root_ids;
    assert.equal(rootIds[0], 'th-target', 'route.thread must be first in root_ids');
    assert.equal(rootIds.length, 25, 'root_ids must be capped at <= 25');
    assert.equal(rootIds.includes('th-skip'), false, 'non-matching edge_kinds must be filtered out');
    assert.equal(new Set(rootIds).size, rootIds.length, 'root_ids must be deduplicated');

    const staged = await sw.drainStagedDeltas('ph_alice', 'default');
    assert.ok(staged);
    assert.equal(staged['head_seq'], 55);
    assert.equal(typeof staged['staged_sync_json'], 'string');
    assert.ok(Buffer.byteLength(String(staged['staged_sync_json']), 'utf8') <= 262_144);
    const parsed = pushClientMod.parseStagedSyncJson(staged['staged_sync_json']);
    assert.ok(parsed?.eventsPage);
    assert.ok(parsed?.incomingTrees);
    assert.equal(parsed.incomingTrees.trees[0]?.root_id, 'th-target');

    // Skip POST pull on visible same-instance tab, saveData, 2g/slow-2g, low quota, or timeout abort.
    for (const [label, opts] of [
      ['visible-tab', { listClients: async () => [{ id: 'c-vis', url: 'https://imp.example.test/?view=chat', visibilityState: 'visible', focused: false, postMessage: () => {} }] }],
      ['saveData', { connection: { saveData: true, effectiveType: '4g' } }],
      ['slow-2g', { connection: { saveData: false, effectiveType: 'slow-2g' } }],
      ['2g', { connection: { saveData: false, effectiveType: '2g' } }],
      ['low-quota', { estimateStorage: async () => ({ quota: 10_000_000, usage: 9_000_000 }) }],
    ] as const) {
      let queryPosts = 0;
      const gSw = swMod.createSwController({
        origin: 'https://imp.example.test',
        instanceId: `inst_g_${label}`,
        caches: makeFakeCaches(),
        indexedDB: makeFakeIdb().factory,
        ...opts,
        fetch: (async (input: RequestInfo | URL) => {
          const req = input instanceof Request ? input : new Request(String(input));
          if (req.url.includes('/api/v1/query')) { queryPosts += 1; return new Response('{}', { status: 200 }); }
          return new Response(JSON.stringify(mkPushDelta({ instance_id: `inst_g_${label}` })), { status: 200 });
        }) as typeof fetch,
      });
      await gSw.setPushContext({
        principalHash: 'ph_alice', storeId: 'default', lastSeq: 10,
        storeApiBase: '/stores/default', treeQuery: pushClientMod.STAGED_TREE_QUERY_DEFAULTS,
      });
      assert.equal(await gSw.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), true, `${label}: /api/push/delta must still stage`);
      assert.equal(queryPosts, 0, `${label}: full-payload POST pull must be skipped`);
    }

    // Timeout abort (syncTimeoutMs) falls back cleanly to base /api/push/delta without hanging.
    let abortedSeen = false;
    const tSw = swMod.createSwController({
      origin: 'https://imp.example.test',
      instanceId: 'inst_to',
      caches: makeFakeCaches(),
      indexedDB: makeFakeIdb().factory,
      syncTimeoutMs: 50,
      fetch: (async (input: RequestInfo | URL) => {
        const req = input instanceof Request ? input : new Request(String(input));
        if (req.url.includes('/api/v1/query')) {
          return new Promise<Response>((_res, rej) => {
            req.signal.addEventListener('abort', () => { abortedSeen = true; rej(new DOMException('Aborted', 'AbortError')); });
          });
        }
        return new Response(JSON.stringify(mkPushDelta({ instance_id: 'inst_to' })), { status: 200 });
      }) as typeof fetch,
    });
    await tSw.setPushContext({ principalHash: 'ph_alice', storeId: 'default', lastSeq: 10, storeApiBase: '/stores/default' });
    assert.equal(await tSw.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), true);
    assert.equal(abortedSeen, true, 'hung POST /api/v1/query must abort via AbortController');
    const tStaged = await tSw.drainStagedDeltas('ph_alice', 'default');
    assert.equal(tStaged?.['head_seq'], 25);
    assert.equal(tStaged?.['staged_sync_json'], undefined);
  });

  it('fails closed on monolith (unset storeApiBase) and cross-origin storeApiBase with 0 /api/v1/query POSTs', async () => {
    for (const badBase of [undefined, '', 'https://evil.example.org/stores/default', 'http://imp.example.test/stores/default', 'https://user:pass@imp.example.test/stores/default']) {
      const seenUrls: string[] = [];
      const sw = swMod.createSwController({
        origin: 'https://imp.example.test',
        instanceId: 'inst_s10b',
        caches: makeFakeCaches(),
        indexedDB: makeFakeIdb().factory,
        fetch: (async (input: RequestInfo | URL) => {
          const req = input instanceof Request ? input : new Request(String(input));
          seenUrls.push(`${req.method} ${req.url}`);
          return new Response(JSON.stringify(mkPushDelta()), { status: 200 });
        }) as typeof fetch,
      });
      await sw.setPushContext({
        principalHash: 'ph_alice',
        storeId: 'default',
        lastSeq: 10,
        ...(badBase !== undefined ? { storeApiBase: badBase } : {}),
        treeQuery: pushClientMod.STAGED_TREE_QUERY_DEFAULTS,
      });
      assert.equal(await sw.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), true);
      assert.equal(seenUrls.some((u) => u.includes('/api/v1/query')), false, `must emit 0 query POSTs for storeApiBase=${String(badBase)}`);
      assert.equal(seenUrls.some((u) => u.includes('evil.example.org')), false, 'must never send request cross-origin');
      assert.equal(seenUrls[0]?.startsWith('GET https://imp.example.test/api/push/delta'), true);
    }
  });

  it('ingests stagedSyncJson into ReadCache (0-network incoming_tree hit + pm: parity), drops bad/oversized/proto/mismatched syncJson, defers resync_required, and enforces monotonicity + native pagination <=8', async () => {
    const { factory, dbs } = makeFakeIdb();
    const idb = (await import('@imp/core/idb')).createIdbStorage({
      instanceId: 'inst_s10b', principalHash: 'ph_alice', storeId: 'default', indexedDB: factory,
    });
    const offlineCache = offlineMod.createOfflineCache({
      idb,
      isOnline: () => true,
      client: clientMod.createImpClient({ baseUrl: '', fetch: async () => new Response('{}', { status: 200 }) }),
    });
    let netCalls = 0;
    const readCache = offlineMod.createReadCache({
      baseOrigin: 'https://imp.example.test',
      storeBases: [{ id: 'default', url: '/stores/default' }],
      l2: offlineCache,
      isOnline: () => true,
      transport: async () => { netCalls += 1; return new Response('unexpected network', { status: 500 }); },
    });

    const syncPayload = JSON.stringify({
      v: 1,
      eventsPage: mkEventsPage({ head_seq: 25, next_since: 25 }),
      incomingTrees: mkIncomingTrees(['root-1'], { head_seq: 25 }),
      treeQuery: pushClientMod.STAGED_TREE_QUERY_DEFAULTS,
    });
    const delta = platformMod.normalizeStagedDelta({
      ...mkPushDelta({ principal_hash: 'ph_alice', rev_epoch: 'ep_s10b_1', acl_epoch: 3, viewer_scope: 'vs_alice', staged_sync_json: syncPayload }),
    })!;

    const r1 = await pushClientMod.ingestStagedSyncIntoReadCache(delta, readCache, {
      storeId: 'default',
      storeBase: '/stores/default',
      storeUid: 'uid_s10b_0001',
      schemaVersion: 2,
      revEpoch: 'ep_s10b_1',
      aclEpoch: 3,
      viewerScope: 'vs_alice',
      currentHeadSeq: 10,
    });
    assert.equal(r1.ingested, true);
    assert.equal(r1.treesSeeded, 1);
    assert.equal(r1.eventsApplied, 4);

    // Subsequent incoming_tree POST read hits ReadCache with 0 network calls.
    const hit = await readCache.request('/stores/default/api/v1/query', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        op: 'incoming_tree',
        query: { root_id: 'root-1', ...pushClientMod.STAGED_TREE_QUERY_DEFAULTS },
      }),
    });
    assert.equal(hit.status, 200);
    assert.equal(netCalls, 0, 'seeded incoming_tree must serve from ReadCache with 0 network calls');
    const hitBody = await hit.json() as { result: { items: Array<{ id: string }> } };
    assert.equal(hitBody.result.items[0]?.id, 'rep-root-1');

    // Verify single-copy rc:v1:post:query:... + matching pm: metadata in IDB (0 drift).
    const dbStores = dbs.get('imp-ui-v2:inst_s10b:ph_alice:default')!;
    const pageKeys = [...dbStores.get('pages')!.keys()].filter((k) => k.startsWith('rc:v1:post:query:'));
    const pmKeys = [...dbStores.get('meta')!.keys()].filter((k) => k.startsWith('pm:rc:v1:post:query:'));
    assert.equal(pageKeys.length, 1);
    assert.equal(pmKeys.length, 1);
    assert.equal(pmKeys[0], `pm:${pageKeys[0]}`);

    // stripStagedSyncJson removes stagedSyncJson while keeping base badges/seqs.
    const stripped = pushClientMod.stripStagedSyncJson(delta);
    assert.equal(stripped.stagedSyncJson, undefined);
    assert.equal(stripped.headSeq, 25);
    assert.equal(stripped.badges.unread, 2);

    // Monotonicity: stale stagedSyncJson (older head_seq / older domainRev) must NOT regress cached ReadCache entry.
    const staleSync = JSON.stringify({
      v: 1,
      eventsPage: mkEventsPage({ head_seq: 20, next_since: 20, events: [] }),
      incomingTrees: mkIncomingTrees(['root-1'], {
        head_seq: 20,
        trees: [{
          root_id: 'root-1',
          result: { items: [{ id: 'STALE-REP' }], has_more: false },
          etag: mkTreeEtag('uid_s10b_0001', 'vs_alice', 20, 3, 'h0'),
          body_truncated: false,
        }],
      }),
      treeQuery: pushClientMod.STAGED_TREE_QUERY_DEFAULTS,
    });
    const staleDelta = platformMod.normalizeStagedDelta({
      ...mkPushDelta({ principal_hash: 'ph_alice', head_seq: 20, rev_epoch: 'ep_s10b_1', acl_epoch: 3, viewer_scope: 'vs_alice', staged_sync_json: staleSync }),
    })!;
    const staleRes = await pushClientMod.ingestStagedSyncIntoReadCache(staleDelta, readCache, {
      storeId: 'default', storeBase: '/stores/default', storeUid: 'uid_s10b_0001', schemaVersion: 2, revEpoch: 'ep_s10b_1', aclEpoch: 3, viewerScope: 'vs_alice',
    });
    assert.equal(staleRes.ingested, false);
    const stillFresh = await readCache.request('/stores/default/api/v1/query', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ op: 'incoming_tree', query: { root_id: 'root-1', ...pushClientMod.STAGED_TREE_QUERY_DEFAULTS } }),
    });
    const stillBody = await stillFresh.json() as { result: { items: Array<{ id: string }> } };
    assert.equal(stillBody.result.items[0]?.id, 'rep-root-1', 'stale stagedSyncJson must never overwrite newer cached entry');

    // Malformed, prototype-key, secret-key, viewer_scope-mismatch, rev_epoch-mismatch, and resync_required all fail closed.
    assert.equal(pushClientMod.parseStagedSyncJson('not-json'), null);
    assert.equal(pushClientMod.parseStagedSyncJson('{"v":1,"__proto__":{"polluted":true},"eventsPage":{"store_uid":"u","schema_version":1,"rev_epoch":"e","acl_epoch":0,"head_seq":1,"events":[]}}'), null);
    for (const badKey of ['access_token', 'imp_ui_session', 'imp_ui_device', '__Host-imp_ui_session', '__Host-imp_ui_device']) {
      assert.equal(pushClientMod.parseStagedSyncJson(JSON.stringify({ v: 1, eventsPage: mkEventsPage({ [badKey]: 'leak' }) })), null, badKey);
    }

    const wrongVs = await pushClientMod.ingestStagedSyncIntoReadCache(delta, readCache, {
      storeId: 'default', storeBase: '/stores/default', storeUid: 'uid_s10b_0001', schemaVersion: 2, revEpoch: 'ep_s10b_1', aclEpoch: 3, viewerScope: 'vs_bob',
    });
    assert.equal(wrongVs.ingested, false);
    assert.equal(wrongVs.reason, 'viewer_scope');

    const resyncDelta = platformMod.normalizeStagedDelta({
      ...mkPushDelta({ principal_hash: 'ph_alice', resync_required: true, staged_sync_json: syncPayload }),
    })!;
    const resyncRes = await pushClientMod.ingestStagedSyncIntoReadCache(resyncDelta, readCache, { storeId: 'default', storeBase: '/stores/default' });
    assert.equal(resyncRes.ingested, false);
    assert.equal(resyncRes.deferredResync, true);

    // Paginated native drain caps at <= 8 pages when stagedSyncJson is present.
    let drainCalls = 0;
    const natPlat = platformMod.createPlatformAdapter({
      host: Object.freeze({
        kind: 'ios', protocol: 'imp-host-v1', version: 1, bridgeVersion: 1,
        capabilities: new Set(['background.delta_v1']),
        background: {
          drainStagedDeltas: async () => {
            drainCalls += 1;
            return [{
              ...mkPushDelta({ principal_hash: 'ph_alice', head_seq: 30 + drainCalls, staged_sync_json: syncPayload }),
            }];
          },
        },
      }),
      window: null, document: null, navigator: null,
    });
    const drainedPages = await pushClientMod.drainNativeStagedDeltaPages(natPlat);
    assert.equal(drainCalls, 8, 'native drain pagination must cap at <= 8 calls');
    assert.equal(drainedPages.length, 8);

    readCache.dispose();
    offlineCache.dispose();
    idb.close();
  });

  it('purges on 401 in events_page/incoming_trees and drops in-flight Option B responses on PURGE_AUTH or storeId/principalHash switch without touching sibling partitions', async () => {
    // 1. 401 on events_page and 401 on incoming_trees both call purgeAllSw(true) and never stage HTML/error.
    for (const failOn of ['events_page', 'incoming_trees'] as const) {
      const { factory } = makeFakeIdb();
      const sw = swMod.createSwController({
        origin: 'https://imp.example.test',
        instanceId: 'inst_s10b',
        caches: makeFakeCaches(),
        indexedDB: factory,
        fetch: (async (input: RequestInfo | URL) => {
          const req = input instanceof Request ? input : new Request(String(input));
          if (req.url.includes('/api/push/delta')) return new Response(JSON.stringify(mkPushDelta()), { status: 200 });
          const body = JSON.parse(await req.text()) as { op: string };
          if (body.op === failOn) return new Response('<html>SSO login</html>', { status: 401, headers: { 'content-type': 'text/html' } });
          return new Response(JSON.stringify({ result: mkEventsPage() }), { status: 200 });
        }) as typeof fetch,
      });
      await sw.setPushContext({
        principalHash: 'ph_alice', storeId: 'default', lastSeq: 10,
        storeApiBase: '/stores/default', treeQuery: pushClientMod.STAGED_TREE_QUERY_DEFAULTS,
      });
      assert.equal(await sw.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), false);
      assert.equal(await sw.drainStagedDeltas('ph_alice', 'default'), null, `401 on ${failOn} must purge staged state`);
    }

    // 2. PURGE_AUTH / principalHash switch mid-fetch drops in-flight response (myP !== pEp) and leaves sibling partitions intact.
    const { factory, dbs } = makeFakeIdb();
    // Seed a sibling instance partition to prove wipe never touches it.
    dbs.set('imp-ui-v2:inst_sibling:ph_bob:default', new Map([['local', new Map([[swMod.SW_STAGED_DELTA_KEY, { key: swMod.SW_STAGED_DELTA_KEY, value: { head_seq: 99 } }]])]]));
    let releaseEp!: () => void;
    const epGate = new Promise<void>((r) => { releaseEp = r; });
    const swRace = swMod.createSwController({
      origin: 'https://imp.example.test',
      instanceId: 'inst_s10b',
      caches: makeFakeCaches(),
      indexedDB: factory,
      fetch: (async (input: RequestInfo | URL) => {
        const req = input instanceof Request ? input : new Request(String(input));
        if (req.url.includes('/api/push/delta')) return new Response(JSON.stringify(mkPushDelta()), { status: 200 });
        await epGate;
        return new Response(JSON.stringify({ result: mkEventsPage() }), { status: 200 });
      }) as typeof fetch,
    });
    await swRace.setPushContext({
      principalHash: 'ph_alice', storeId: 'default', lastSeq: 10,
      storeApiBase: '/stores/default', storeUid: 'uid_s10b_0001', revEpoch: 'ep_s10b_1',
      treeQuery: pushClientMod.STAGED_TREE_QUERY_DEFAULTS,
    });
    const inFlight = swRace.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG);
    await new Promise((r) => setTimeout(r, 15));
    await swRace.purgeAuth();
    releaseEp();
    assert.equal(await inFlight, false, 'mid-fetch purgeAuth must drop in-flight Option B response');
    assert.equal(await swRace.drainStagedDeltas('ph_alice', 'default'), null);
    assert.equal(dbs.has('imp-ui-v2:inst_sibling:ph_bob:default'), true, 'sibling instance partition must stay intact');

    // 3. storeId switch mid-fetch drops in-flight response and clears sync context (0 POSTs until new storeApiBase set).
    let releaseSwitch!: () => void;
    const swGate = new Promise<void>((r) => { releaseSwitch = r; });
    let postCount = 0;
    const swSwitch = swMod.createSwController({
      origin: 'https://imp.example.test',
      instanceId: 'inst_s10b',
      caches: makeFakeCaches(),
      indexedDB: makeFakeIdb().factory,
      fetch: (async (input: RequestInfo | URL) => {
        const req = input instanceof Request ? input : new Request(String(input));
        if (req.url.includes('/api/push/delta')) {
          const sid = new URL(req.url).searchParams.get('store_id') ?? 'default';
          return new Response(JSON.stringify(mkPushDelta({ store_id: sid })), { status: 200 });
        }
        postCount += 1;
        await swGate;
        return new Response(JSON.stringify({ result: mkEventsPage() }), { status: 200 });
      }) as typeof fetch,
    });
    await swSwitch.setPushContext({
      principalHash: 'ph_alice', storeId: 'default', lastSeq: 10,
      storeApiBase: '/stores/default', treeQuery: pushClientMod.STAGED_TREE_QUERY_DEFAULTS,
    });
    const p1 = swSwitch.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG);
    await new Promise((r) => setTimeout(r, 15));
    await swSwitch.setPushContext({ principalHash: 'ph_alice', storeId: 'team_b', lastSeq: 1 });
    releaseSwitch();
    assert.equal(await p1, false, 'mid-fetch storeId switch must drop in-flight response');
    assert.equal(await swSwitch.drainStagedDeltas('ph_alice', 'default'), null);
    const postsBefore = postCount;
    assert.equal(await swSwitch.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), true);
    assert.equal(postCount, postsBefore, 'storeId switch must clear prior storeApiBase');
  });

  it('RC S10d #1: resets push cursor fences on acl_epoch resync so cold restart + reopen omitting aclEpoch recovers on next wake', async () => {
    const { factory } = makeFakeIdb();
    const caches = makeFakeCaches();
    let serverAcl = 3;
    let serverSeq = 20;
    const epQueries: Array<Record<string, unknown>> = [];
    let deltaCalls = 0;

    const mkFetch = (): typeof fetch => (async (input: RequestInfo | URL) => {
      const req = input instanceof Request ? input : new Request(String(input));
      if (req.url.includes('/api/push/delta')) {
        deltaCalls += 1;
        return new Response(JSON.stringify(mkPushDelta({
          head_seq: serverSeq,
          next_since: serverSeq,
          rev_epoch: 'ep_s10b_1',
          acl_epoch: 3,
          viewer_scope: 'vs_alice',
        })), { status: 200 });
      }
      const body = JSON.parse(await req.text()) as { op: string; query: Record<string, unknown> };
      if (body.op === 'events_page') {
        epQueries.push(body.query);
        const sentAcl = body.query['acl_epoch'];
        if (typeof sentAcl === 'number' && sentAcl !== serverAcl) {
          return new Response(JSON.stringify({
            result: mkEventsPage({
              acl_epoch: serverAcl,
              head_seq: serverSeq,
              next_since: serverSeq,
              resync_required: true,
              resync_reason: 'acl_changed',
              events: [],
            }),
          }), { status: 200 });
        }
        return new Response(JSON.stringify({
          result: mkEventsPage({ acl_epoch: serverAcl, head_seq: serverSeq, next_since: serverSeq }),
        }), { status: 200 });
      }
      const q = body.query as { root_ids: string[] };
      return new Response(JSON.stringify({
        result: mkIncomingTrees(q.root_ids, {
          acl_epoch: serverAcl,
          head_seq: serverSeq,
          trees: q.root_ids.map((r, i) => ({
            root_id: r,
            result: { items: [{ id: `rep-${r}` }], has_more: false },
            etag: mkTreeEtag('uid_s10b_0001', 'vs_alice', serverSeq, serverAcl, `h${i}`),
            body_truncated: false,
          })),
        }),
      }), { status: 200 });
    }) as typeof fetch;

    const sw1 = swMod.createSwController({
      origin: 'https://imp.example.test',
      instanceId: 'inst_s10b',
      caches,
      indexedDB: factory,
      fetch: mkFetch(),
    });
    await sw1.setPushContext({
      principalHash: 'ph_alice',
      storeId: 'default',
      lastSeq: 10,
      storeApiBase: '/stores/default',
      storeUid: 'uid_s10b_0001',
      schemaVersion: 2,
      revEpoch: 'ep_s10b_1',
      viewerScope: 'vs_alice',
      treeQuery: pushClientMod.STAGED_TREE_QUERY_DEFAULTS,
    });

    // Wake 1 stages acl_epoch: 3, head_seq: 20.
    assert.equal(await sw1.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), true);
    const w1 = await sw1.drainStagedDeltas('ph_alice', 'default');
    assert.equal(w1?.['head_seq'], 20);
    assert.equal(w1?.['acl_epoch'], 3);
    assert.equal(typeof w1?.['staged_sync_json'], 'string');

    // Server bumps acl_epoch to 4 at head_seq: 25 -> Wake 2 defers with resync_required marker.
    serverAcl = 4;
    serverSeq = 25;
    assert.equal(await sw1.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), true);
    assert.equal(epQueries[1]?.['acl_epoch'], 3, 'Wake 2 must send latched acl_epoch: 3');
    const w2 = await sw1.drainStagedDeltas('ph_alice', 'default');
    assert.equal(w2?.['resync_required'], true);
    assert.equal(w2?.['head_seq'], 25);
    assert.equal(w2?.['staged_sync_json'], undefined, 'resync marker must omit staged_sync_json');
    assert.equal(w2?.['rev_epoch'], undefined, 'resync marker must strip rev_epoch');
    assert.equal(w2?.['acl_epoch'], undefined, 'resync marker must strip acl_epoch');
    assert.equal(w2?.['viewer_scope'], undefined, 'resync marker must strip viewer_scope');

    // Cold SW restart + foreground reopen calling setPushContext WITHOUT aclEpoch / viewerScope.
    const sw2 = swMod.createSwController({
      origin: 'https://imp.example.test',
      instanceId: 'inst_s10b',
      caches,
      indexedDB: factory,
      fetch: mkFetch(),
    });
    await sw2.setPushContext({
      principalHash: 'ph_alice',
      storeId: 'default',
      lastSeq: 25,
      storeApiBase: '/stores/default',
      storeUid: 'uid_s10b_0001',
      schemaVersion: 2,
      revEpoch: 'ep_s10b_1',
      treeQuery: pushClientMod.STAGED_TREE_QUERY_DEFAULTS,
    });

    // Wake 3 (push at seq: 25 while server is now at head_seq: 30, acl_epoch: 4):
    // pushCovSeq was reset to 0 so seq: 25 is NOT skipped, and events_page omits stale acl_epoch: 3.
    serverSeq = 30;
    const callsBeforeW3 = deltaCalls;
    const w3Res = await sw2.handlePush({
      v: 1, kind: 'mention', title: 'Recovered', body: 'ok', seq: 25,
      route: { view: 'chat', channel: 'main', thread: 'root-ev1' },
    });
    assert.equal(deltaCalls, callsBeforeW3 + 1, 'Wake 3 must not be skipped by stale pushCovSeq');
    assert.equal(w3Res.deltaPrewarmed, true);
    assert.equal('acl_epoch' in (epQueries[2] ?? {}), false, 'Wake 3 must omit stale acl_epoch after resync');
    assert.equal(epQueries[2]?.['since_seq'], 25);
    const w3 = await sw2.drainStagedDeltas('ph_alice', 'default');
    assert.equal(w3?.['resync_required'], false);
    assert.equal(w3?.['head_seq'], 30);
    assert.equal(w3?.['acl_epoch'], 4);
    assert.equal(typeof w3?.['staged_sync_json'], 'string');
    const parsed = pushClientMod.parseStagedSyncJson(w3?.['staged_sync_json']);
    assert.equal(parsed?.eventsPage?.acl_epoch, 4);
  });

  it('RC S10d #2: allows acl_epoch 5->1 on rev_epoch/schemaVersion rotation (closed-app & foreground, snake/camelCase IDB) while rejecting same-epoch 4<5 & lower head_seq', async () => {
    // (a) Closed-app rev_epoch rotation (ep_1/acl 5 -> ep_2/acl 1) via Wake 2 resync -> Wake 3.
    {
      const { factory } = makeFakeIdb();
      let srvRe = 'ep_1';
      let srvAcl = 5;
      let srvSeq = 20;
      const epQueries: Array<Record<string, unknown>> = [];
      const sw = swMod.createSwController({
        origin: 'https://imp.example.test',
        instanceId: 'inst_s10b',
        caches: makeFakeCaches(),
        indexedDB: factory,
        fetch: (async (input: RequestInfo | URL) => {
          const req = input instanceof Request ? input : new Request(String(input));
          if (req.url.includes('/api/push/delta')) {
            return new Response(JSON.stringify(mkPushDelta({ head_seq: srvSeq, next_since: srvSeq })), { status: 200 });
          }
          const body = JSON.parse(await req.text()) as { op: string; query: Record<string, unknown> };
          if (body.op === 'events_page') {
            epQueries.push(body.query);
            const mismatch = (typeof body.query['rev_epoch'] === 'string' && body.query['rev_epoch'] !== srvRe)
              || (typeof body.query['acl_epoch'] === 'number' && body.query['acl_epoch'] !== srvAcl);
            return new Response(JSON.stringify({
              result: mkEventsPage({
                rev_epoch: srvRe, acl_epoch: srvAcl, head_seq: srvSeq, next_since: srvSeq,
                resync_required: mismatch, events: mismatch ? [] : mkEventsPage()['events'],
              }),
            }), { status: 200 });
          }
          const q = body.query as { root_ids: string[] };
          return new Response(JSON.stringify({
            result: mkIncomingTrees(q.root_ids, { rev_epoch: srvRe, acl_epoch: srvAcl, head_seq: srvSeq }),
          }), { status: 200 });
        }) as typeof fetch,
      });
      await sw.setPushContext({
        principalHash: 'ph_alice', storeId: 'default', lastSeq: 10,
        storeApiBase: '/stores/default', storeUid: 'uid_s10b_0001', schemaVersion: 2,
        revEpoch: 'ep_1', treeQuery: pushClientMod.STAGED_TREE_QUERY_DEFAULTS,
      });
      assert.equal(await sw.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), true);
      assert.equal((await sw.drainStagedDeltas('ph_alice', 'default'))?.['acl_epoch'], 5);

      srvRe = 'ep_2'; srvAcl = 1; srvSeq = 25;
      assert.equal(await sw.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), true);
      assert.equal((await sw.drainStagedDeltas('ph_alice', 'default'))?.['resync_required'], true);

      srvSeq = 30;
      assert.equal(await sw.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), true);
      assert.equal('rev_epoch' in (epQueries[2] ?? {}), false, 'Wake 3 must omit stale rev_epoch');
      assert.equal('acl_epoch' in (epQueries[2] ?? {}), false, 'Wake 3 must omit stale acl_epoch');
      const w3 = await sw.drainStagedDeltas('ph_alice', 'default');
      assert.equal(w3?.['rev_epoch'], 'ep_2');
      assert.equal(w3?.['acl_epoch'], 1);
      assert.equal(w3?.['head_seq'], 30);
      assert.equal(typeof w3?.['staged_sync_json'], 'string');
    }

    // (b1) Foreground setPushContext rotating revEpoch without aclEpoch while IDB/memory hold ep_1/acl 5;
    // same-epoch downgrade (ep_1/acl 4 < 5) and lower head_seq are still rejected.
    {
      const { factory } = makeFakeIdb();
      let srvRe = 'ep_1';
      let srvAcl = 5;
      let srvSeq = 20;
      let deltaAcl: number | undefined;
      const epQueries: Array<Record<string, unknown>> = [];
      const sw = swMod.createSwController({
        origin: 'https://imp.example.test',
        instanceId: 'inst_s10b',
        caches: makeFakeCaches(),
        indexedDB: factory,
        fetch: (async (input: RequestInfo | URL) => {
          const req = input instanceof Request ? input : new Request(String(input));
          if (req.url.includes('/api/push/delta')) {
            return new Response(JSON.stringify(mkPushDelta({
              head_seq: srvSeq, next_since: srvSeq,
              ...(deltaAcl !== undefined ? { rev_epoch: srvRe, acl_epoch: deltaAcl } : {}),
            })), { status: 200 });
          }
          const body = JSON.parse(await req.text()) as { op: string; query: Record<string, unknown> };
          if (body.op === 'events_page') {
            epQueries.push(body.query);
            return new Response(JSON.stringify({
              result: mkEventsPage({ rev_epoch: srvRe, acl_epoch: srvAcl, head_seq: srvSeq, next_since: srvSeq }),
            }), { status: 200 });
          }
          const q = body.query as { root_ids: string[] };
          return new Response(JSON.stringify({
            result: mkIncomingTrees(q.root_ids, { rev_epoch: srvRe, acl_epoch: srvAcl, head_seq: srvSeq }),
          }), { status: 200 });
        }) as typeof fetch,
      });
      await sw.setPushContext({
        principalHash: 'ph_alice', storeId: 'default', lastSeq: 10,
        storeApiBase: '/stores/default', storeUid: 'uid_s10b_0001', schemaVersion: 2,
        revEpoch: 'ep_1', treeQuery: pushClientMod.STAGED_TREE_QUERY_DEFAULTS,
      });
      assert.equal(await sw.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), true);

      // Same-epoch acl_epoch downgrade (ep_1 / 4 < 5) must be rejected.
      srvAcl = 4; srvSeq = 22; deltaAcl = 4;
      assert.equal(await sw.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), false, 'same-epoch acl downgrade must be rejected');
      assert.equal((await sw.drainStagedDeltas('ph_alice', 'default'))?.['head_seq'], 20);

      // Lower head_seq (19 < 20) must be rejected.
      srvAcl = 5; srvSeq = 19; deltaAcl = 5;
      assert.equal(await sw.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), false, 'lower head_seq must be rejected');
      assert.equal((await sw.drainStagedDeltas('ph_alice', 'default'))?.['head_seq'], 20);

      // Rotate revEpoch via setPushContext omitting aclEpoch -> ep_2/acl 1 succeeds despite ep_1/acl 5 in IDB/memory.
      deltaAcl = undefined;
      await sw.setPushContext({
        principalHash: 'ph_alice', storeId: 'default',
        storeUid: 'uid_s10b_0001', schemaVersion: 2, revEpoch: 'ep_2',
      });
      srvRe = 'ep_2'; srvAcl = 1; srvSeq = 25;
      assert.equal(await sw.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), true);
      const lastQ = epQueries[epQueries.length - 1]!;
      assert.equal(lastQ['rev_epoch'], 'ep_2');
      assert.equal('acl_epoch' in lastQ, false);
      const staged = await sw.drainStagedDeltas('ph_alice', 'default');
      assert.equal(staged?.['rev_epoch'], 'ep_2');
      assert.equal(staged?.['acl_epoch'], 1);
      assert.equal(staged?.['head_seq'], 25);
      assert.equal(typeof staged?.['staged_sync_json'], 'string');
    }

    // (b2) Foreground setPushContext rotating schemaVersion without aclEpoch while IDB holds camelCase ep_1/aclEpoch 5.
    {
      const { factory, dbs } = makeFakeIdb();
      dbs.set('imp-ui-v2:inst_s10b:ph_alice:default', new Map([
        ['local', new Map([[swMod.SW_STAGED_DELTA_KEY, {
          key: swMod.SW_STAGED_DELTA_KEY,
          value: {
            v: 1, instanceId: 'inst_s10b', storeId: 'default', principalHash: 'ph_alice',
            storeUid: 'uid_s10b_0001', schemaVersion: 2, revEpoch: 'ep_1', aclEpoch: 5,
            sinceSeq: 10, headSeq: 20, eventsFloorSeq: 1, resyncRequired: false,
          },
        }]])],
        ['meta', new Map()],
      ]));
      let srvSv = 3;
      let srvRe = 'ep_2';
      let srvAcl = 1;
      let srvSeq = 25;
      const epQueries: Array<Record<string, unknown>> = [];
      const sw = swMod.createSwController({
        origin: 'https://imp.example.test',
        instanceId: 'inst_s10b',
        caches: makeFakeCaches(),
        indexedDB: factory,
        fetch: (async (input: RequestInfo | URL) => {
          const req = input instanceof Request ? input : new Request(String(input));
          if (req.url.includes('/api/push/delta')) {
            return new Response(JSON.stringify(mkPushDelta({
              schema_version: srvSv, head_seq: srvSeq, next_since: srvSeq,
            })), { status: 200 });
          }
          const body = JSON.parse(await req.text()) as { op: string; query: Record<string, unknown> };
          if (body.op === 'events_page') {
            epQueries.push(body.query);
            return new Response(JSON.stringify({
              result: mkEventsPage({ schema_version: srvSv, rev_epoch: srvRe, acl_epoch: srvAcl, head_seq: srvSeq, next_since: srvSeq }),
            }), { status: 200 });
          }
          const q = body.query as { root_ids: string[] };
          return new Response(JSON.stringify({
            result: mkIncomingTrees(q.root_ids, { schema_version: srvSv, rev_epoch: srvRe, acl_epoch: srvAcl, head_seq: srvSeq }),
          }), { status: 200 });
        }) as typeof fetch,
      });
      await sw.setPushContext({
        principalHash: 'ph_alice', storeId: 'default', lastSeq: 20,
        storeApiBase: '/stores/default', storeUid: 'uid_s10b_0001', schemaVersion: 2,
        revEpoch: 'ep_1', aclEpoch: 5, treeQuery: pushClientMod.STAGED_TREE_QUERY_DEFAULTS,
      });
      await sw.setPushContext({
        principalHash: 'ph_alice', storeId: 'default',
        storeUid: 'uid_s10b_0001', schemaVersion: 3,
      });
      assert.equal(await sw.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), true);
      assert.equal('rev_epoch' in (epQueries[0] ?? {}), false);
      assert.equal('acl_epoch' in (epQueries[0] ?? {}), false);
      const staged = await sw.drainStagedDeltas('ph_alice', 'default');
      assert.equal(staged?.['schema_version'], 3);
      assert.equal(staged?.['acl_epoch'], 1);
      assert.equal(staged?.['head_seq'], 25);
      assert.equal(typeof staged?.['staged_sync_json'], 'string');

      // Lower head_seq (24 < 25) is still rejected after schemaVersion rotation.
      srvSeq = 24;
      assert.equal(await sw.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), false);
    }
  });

  it('RC S10d #3: same-storeId storeUid rotation resets 5000->5, drops in-flight uid_a wake, clears old staged delta, ignores stale meta[m], and preserves storeApiBase/treeQuery', async () => {
    const { factory, dbs } = makeFakeIdb();
    let srvUid = 'uid_a';
    let srvSeq = 5000;
    let srvAcl = 5;
    let srvRe = 'ep_a';
    let gateInFlight = false;
    let releaseInFlight!: () => void;
    const inFlightGate = new Promise<void>((r) => { releaseInFlight = r; });
    const seenDeltaUrls: string[] = [];
    const seenOps: Array<{ op: string; query: Record<string, unknown> }> = [];

    const sw = swMod.createSwController({
      origin: 'https://imp.example.test',
      instanceId: 'inst_s10b',
      caches: makeFakeCaches(),
      indexedDB: factory,
      fetch: (async (input: RequestInfo | URL) => {
        const req = input instanceof Request ? input : new Request(String(input));
        if (req.url.includes('/api/push/delta')) {
          seenDeltaUrls.push(req.url);
          const snapUid = srvUid, snapSeq = srvSeq;
          return new Response(JSON.stringify(mkPushDelta({
            store_uid: snapUid, since_seq: 0, head_seq: snapSeq, next_since: snapSeq,
          })), { status: 200 });
        }
        const body = JSON.parse(await req.text()) as { op: string; query: Record<string, unknown> };
        seenOps.push(body);
        const snapUid = srvUid, snapSeq = srvSeq, snapAcl = srvAcl, snapRe = srvRe;
        if (gateInFlight && body.op === 'events_page') {
          gateInFlight = false;
          await inFlightGate;
        }
        if (body.op === 'events_page') {
          return new Response(JSON.stringify({
            result: mkEventsPage({ store_uid: snapUid, rev_epoch: snapRe, acl_epoch: snapAcl, head_seq: snapSeq, next_since: snapSeq }),
          }), { status: 200 });
        }
        const q = body.query as { root_ids: string[] };
        return new Response(JSON.stringify({
          result: mkIncomingTrees(q.root_ids, {
            store_uid: snapUid, rev_epoch: snapRe, acl_epoch: snapAcl, head_seq: snapSeq,
            trees: q.root_ids.map((r, i) => ({
              root_id: r,
              result: { items: [{ id: `rep-${r}` }], has_more: false },
              etag: mkTreeEtag(snapUid, 'vs_alice', snapSeq, snapAcl, `h${i}`),
              body_truncated: false,
            })),
          }),
        }), { status: 200 });
      }) as typeof fetch,
    });

    await sw.setPushContext({
      principalHash: 'ph_alice', storeId: 'default', lastSeq: 4990,
      storeApiBase: '/stores/default', storeUid: 'uid_a', schemaVersion: 2,
      revEpoch: 'ep_a', treeQuery: pushClientMod.STAGED_TREE_QUERY_DEFAULTS,
    });
    assert.equal(await sw.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), true);
    assert.equal((await sw.drainStagedDeltas('ph_alice', 'default'))?.['head_seq'], 5000);

    // Seed stale meta['m'] still holding uid_a / lastSeq: 5000.
    const partDb = dbs.get('imp-ui-v2:inst_s10b:ph_alice:default')!;
    partDb.get('meta')!.set('m', {
      key: 'm',
      v: { storeId: 'default', storeUid: 'uid_a', schemaVersion: 2, lastSeq: 5000, lastTxSeq: 5000, updatedAt: 1 },
    });

    // deltaFenceOk must remain fail-closed on mismatched store_uid before foreground calls setPushContext.
    srvUid = 'uid_b'; srvSeq = 5;
    assert.equal(await sw.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), false, 'mismatched store_uid must fail closed before setPushContext');
    assert.equal((await sw.drainStagedDeltas('ph_alice', 'default'))?.['store_uid'], 'uid_a');

    // Start an in-flight uid_a wake and rotate storeUid to uid_b (lastSeq: 5) mid-fetch.
    srvUid = 'uid_a'; srvSeq = 5001; gateInFlight = true;
    const inFlight = sw.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG);
    await new Promise((r) => setTimeout(r, 15));
    await sw.setPushContext({
      principalHash: 'ph_alice', storeId: 'default', storeUid: 'uid_b', lastSeq: 5,
    });
    releaseInFlight();
    assert.equal(await inFlight, false, 'in-flight uid_a wake must be dropped on same-storeId storeUid rotation');
    assert.equal(await sw.drainStagedDeltas('ph_alice', 'default'), null, 'old uid_a staged delta must be cleared from memory and IDB');

    // Next wake on uid_b fetches since=5, keeps storeApiBase & treeQuery, ignores stale meta['m'], and stages head_seq: 8.
    srvUid = 'uid_b'; srvSeq = 8; srvAcl = 1; srvRe = 'ep_b';
    seenOps.length = 0;
    assert.equal(await sw.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), true);
    assert.equal(new URL(seenDeltaUrls[seenDeltaUrls.length - 1]!).searchParams.get('since'), '5');
    assert.equal(seenOps.some((o) => o.op === 'events_page' && o.query['since_seq'] === 5), true, 'pushStoreBase must remain intact');
    assert.equal(seenOps.some((o) => o.op === 'incoming_trees'), true, 'pushTreeQuery must remain intact');
    const staged = await sw.drainStagedDeltas('ph_alice', 'default');
    assert.equal(staged?.['store_uid'], 'uid_b');
    assert.equal(staged?.['head_seq'], 8);
    assert.equal(staged?.['acl_epoch'], 1);
    assert.equal(typeof staged?.['staged_sync_json'], 'string');
  });

  it('RC S10d #4: advances pushLastSeq to max(dHs, sr.headSeq) on resync, never downgrades on lower resync head_seq, and isolates non-active storeId', async () => {
    const { factory } = makeFakeIdb();
    const seenDeltaUrls: string[] = [];
    const seenEpQueries: Array<{ url: string; query: Record<string, unknown> }> = [];
    let mode: 'sr_ahead' | 'delta_lower_resync' | 'normal' = 'sr_ahead';

    const sw = swMod.createSwController({
      origin: 'https://imp.example.test',
      instanceId: 'inst_s10b',
      caches: makeFakeCaches(),
      indexedDB: factory,
      fetch: (async (input: RequestInfo | URL) => {
        const req = input instanceof Request ? input : new Request(String(input));
        if (req.url.includes('/api/push/delta')) {
          seenDeltaUrls.push(req.url);
          const sid = new URL(req.url).searchParams.get('store_id') ?? 'default';
          if (mode === 'sr_ahead') {
            return new Response(JSON.stringify(mkPushDelta({ store_id: sid, head_seq: 24, next_since: 24 })), { status: 200 });
          }
          if (mode === 'delta_lower_resync') {
            return new Response(JSON.stringify(mkPushDelta({ store_id: sid, head_seq: 18, next_since: 18, resync_required: true })), { status: 200 });
          }
          return new Response(JSON.stringify(mkPushDelta({ store_id: sid, store_uid: sid === 'team_b' ? 'uid_tb' : 'uid_s10b_0001', head_seq: 45, next_since: 45 })), { status: 200 });
        }
        const body = JSON.parse(await req.text()) as { op: string; query: Record<string, unknown> };
        if (body.op === 'events_page') {
          seenEpQueries.push({ url: req.url, query: body.query });
          if (mode === 'sr_ahead') {
            return new Response(JSON.stringify({
              result: mkEventsPage({ head_seq: 26, next_since: 26, acl_epoch: 4, resync_required: true, events: [] }),
            }), { status: 200 });
          }
          const isTb = req.url.includes('/stores/team_b/');
          return new Response(JSON.stringify({
            result: mkEventsPage({ store_uid: isTb ? 'uid_tb' : 'uid_s10b_0001', rev_epoch: isTb ? 'ep_tb' : 'ep_s10b_1', acl_epoch: isTb ? 6 : 4, head_seq: 45, next_since: 45 }),
          }), { status: 200 });
        }
        const q = body.query as { root_ids: string[] };
        const isTb = req.url.includes('/stores/team_b/');
        return new Response(JSON.stringify({
          result: mkIncomingTrees(q.root_ids, {
            store_uid: isTb ? 'uid_tb' : 'uid_s10b_0001', rev_epoch: isTb ? 'ep_tb' : 'ep_s10b_1', acl_epoch: isTb ? 6 : 4, head_seq: 45,
          }),
        }), { status: 200 });
      }) as typeof fetch,
    });

    await sw.setPushContext({
      principalHash: 'ph_alice', storeId: 'default', lastSeq: 20,
      storeApiBase: '/stores/default', storeUid: 'uid_s10b_0001', schemaVersion: 2,
      revEpoch: 'ep_s10b_1', aclEpoch: 3, treeQuery: pushClientMod.STAGED_TREE_QUERY_DEFAULTS,
    });

    // sr.resync headSeq: 26 > dHs: 24 advances marker & pushLastSeq to 26.
    assert.equal(await sw.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), true);
    const m1 = await sw.drainStagedDeltas('ph_alice', 'default');
    assert.equal(m1?.['resync_required'], true);
    assert.equal(m1?.['head_seq'], 26);

    // Subsequent same-store resync_required with head_seq: 18 < 26 must NOT downgrade pushLastSeq.
    mode = 'delta_lower_resync';
    assert.equal(await sw.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), true);
    assert.equal(new URL(seenDeltaUrls[seenDeltaUrls.length - 1]!).searchParams.get('since'), '26');

    mode = 'normal';
    assert.equal(await sw.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), true);
    assert.equal(new URL(seenDeltaUrls[seenDeltaUrls.length - 1]!).searchParams.get('since'), '26', 'lower resync head_seq must not downgrade pushLastSeq');

    // Non-active storeId in-flight resync must not mutate active team_b cursor fields.
    let releaseDef!: () => void;
    const defGate = new Promise<void>((r) => { releaseDef = r; });
    let holdDefault = true;
    const isoUrls: string[] = [];
    const isoEp: Array<Record<string, unknown>> = [];
    const swIso = swMod.createSwController({
      origin: 'https://imp.example.test',
      instanceId: 'inst_s10b',
      caches: makeFakeCaches(),
      indexedDB: makeFakeIdb().factory,
      fetch: (async (input: RequestInfo | URL) => {
        const req = input instanceof Request ? input : new Request(String(input));
        if (req.url.includes('/api/push/delta')) {
          isoUrls.push(req.url);
          const sid = new URL(req.url).searchParams.get('store_id') ?? 'default';
          if (sid === 'default' && holdDefault) {
            holdDefault = false;
            await defGate;
            return new Response(JSON.stringify(mkPushDelta({ store_id: 'default', head_seq: 999, resync_required: true })), { status: 200 });
          }
          return new Response(JSON.stringify(mkPushDelta({ store_id: sid, store_uid: 'uid_tb', head_seq: 42, next_since: 42 })), { status: 200 });
        }
        const body = JSON.parse(await req.text()) as { op: string; query: Record<string, unknown> };
        if (body.op === 'events_page') {
          isoEp.push(body.query);
          return new Response(JSON.stringify({
            result: mkEventsPage({ store_uid: 'uid_tb', rev_epoch: 'ep_tb', acl_epoch: 6, head_seq: 42, next_since: 42 }),
          }), { status: 200 });
        }
        return new Response(JSON.stringify({
          result: mkIncomingTrees([], { store_uid: 'uid_tb', rev_epoch: 'ep_tb', acl_epoch: 6, head_seq: 42 }),
        }), { status: 200 });
      }) as typeof fetch,
    });
    await swIso.setPushContext({
      principalHash: 'ph_alice', storeId: 'default', lastSeq: 10,
      storeApiBase: '/stores/default', storeUid: 'uid_s10b_0001', schemaVersion: 2,
    });
    const defWake = swIso.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG);
    await new Promise((r) => setTimeout(r, 15));
    await swIso.setPushContext({
      principalHash: 'ph_alice', storeId: 'team_b', lastSeq: 40,
      storeApiBase: '/stores/team_b', storeUid: 'uid_tb', schemaVersion: 2,
      revEpoch: 'ep_tb', aclEpoch: 6, viewerScope: 'vs_tb',
    });
    releaseDef();
    assert.equal(await defWake, false);
    assert.equal(await swIso.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), true);
    const tbUrl = new URL(isoUrls[isoUrls.length - 1]!);
    assert.equal(tbUrl.searchParams.get('store_id'), 'team_b');
    assert.equal(tbUrl.searchParams.get('since'), '40');
    assert.equal(isoEp[0]?.['rev_epoch'], 'ep_tb');
    assert.equal(isoEp[0]?.['acl_epoch'], 6);
  });

  it('RC S10d #5: preserves cursor on partial/empty/repeated setPushContext and retains explicit same-call overrides across cold reload', async () => {
    const { factory } = makeFakeIdb();
    const caches = makeFakeCaches();
    let srvUid = 'uid_a';
    let srvRe = 'ep_1';
    let srvAcl = 3;
    let srvVs = 'vs_1';
    let srvSeq = 25;
    const seenDeltaUrls: string[] = [];
    const seenEp: Array<Record<string, unknown>> = [];

    const mkFetch = (): typeof fetch => (async (input: RequestInfo | URL) => {
      const req = input instanceof Request ? input : new Request(String(input));
      if (req.url.includes('/api/push/delta')) {
        seenDeltaUrls.push(req.url);
        return new Response(JSON.stringify(mkPushDelta({
          store_uid: srvUid, since_seq: 0, head_seq: srvSeq, next_since: srvSeq,
        })), { status: 200 });
      }
      const body = JSON.parse(await req.text()) as { op: string; query: Record<string, unknown> };
      if (body.op === 'events_page') {
        seenEp.push(body.query);
        return new Response(JSON.stringify({
          result: mkEventsPage({ store_uid: srvUid, rev_epoch: srvRe, acl_epoch: srvAcl, head_seq: srvSeq, next_since: srvSeq }),
        }), { status: 200 });
      }
      const q = body.query as { root_ids: string[] };
      return new Response(JSON.stringify({
        result: mkIncomingTrees(q.root_ids, {
          store_uid: srvUid, rev_epoch: srvRe, acl_epoch: srvAcl, head_seq: srvSeq,
          trees: q.root_ids.map((r, i) => ({
            root_id: r,
            result: { items: [{ id: `rep-${r}` }], has_more: false },
            etag: mkTreeEtag(srvUid, srvVs, srvSeq, srvAcl, `h${i}`),
            body_truncated: false,
          })),
        }),
      }), { status: 200 });
    }) as typeof fetch;

    const sw1 = swMod.createSwController({
      origin: 'https://imp.example.test', instanceId: 'inst_s10b', caches, indexedDB: factory, fetch: mkFetch(),
    });
    await sw1.setPushContext({
      principalHash: 'ph_alice', storeId: 'default', subscriptionId: 'sub_1', lastSeq: 10,
      storeApiBase: '/stores/default', storeUid: 'uid_a', schemaVersion: 2,
      revEpoch: 'ep_1', aclEpoch: 3, viewerScope: 'vs_1', treeQuery: pushClientMod.STAGED_TREE_QUERY_DEFAULTS,
    });
    assert.equal(await sw1.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), true);

    // Partial, empty, and repeated setPushContext calls must NOT reset lastSeq/covSeq/aclEpoch/revEpoch.
    await sw1.setPushContext({ subscriptionId: '' });
    await sw1.setPushContext({ principalHash: 'ph_alice', storeId: 'default', lastSeq: 12 });
    await sw1.setPushContext({ principalHash: 'ph_alice', storeId: 'default', storeUid: '' });
    await sw1.setPushContext({ principalHash: 'ph_alice', storeId: 'default', storeUid: 'uid_a', schemaVersion: 2, revEpoch: 'ep_1' });

    // Cold reload: pushCovSeq=25 skips duplicate push seq:25, and periodicSync sends since=25, ep_1, acl_epoch: 3.
    const sw2 = swMod.createSwController({
      origin: 'https://imp.example.test', instanceId: 'inst_s10b', caches, indexedDB: factory, fetch: mkFetch(),
    });
    const deltasBeforeDup = seenDeltaUrls.length;
    const dupPush = await sw2.handlePush({ v: 1, kind: 'mention', title: 'Dup', body: 'hi', seq: 25, route: { view: 'chat' } });
    assert.equal(dupPush.deltaPrewarmed, false);
    assert.equal(seenDeltaUrls.length, deltasBeforeDup, 'pushCovSeq must be preserved across partial/empty setPushContext & cold reload');

    srvSeq = 30;
    assert.equal(await sw2.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), true);
    assert.equal(new URL(seenDeltaUrls[seenDeltaUrls.length - 1]!).searchParams.get('since'), '25');
    const epAfterPartial = seenEp[seenEp.length - 1]!;
    assert.equal(epAfterPartial['rev_epoch'], 'ep_1');
    assert.equal(epAfterPartial['acl_epoch'], 3);

    // Explicit same-call overrides during storeUid rotation must be retained across cold reload.
    await sw2.setPushContext({
      principalHash: 'ph_alice', storeId: 'default', storeUid: 'uid_b', lastSeq: 7,
      revEpoch: 'ep_2', aclEpoch: 7, viewerScope: 'vs_2',
    });
    const sw3 = swMod.createSwController({
      origin: 'https://imp.example.test', instanceId: 'inst_s10b', caches, indexedDB: factory, fetch: mkFetch(),
    });
    srvUid = 'uid_b'; srvRe = 'ep_2'; srvAcl = 7; srvVs = 'vs_2'; srvSeq = 9;
    assert.equal(await sw3.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), true);
    assert.equal(new URL(seenDeltaUrls[seenDeltaUrls.length - 1]!).searchParams.get('since'), '7');
    const epAfterUidRot = seenEp[seenEp.length - 1]!;
    assert.equal(epAfterUidRot['since_seq'], 7);
    assert.equal(epAfterUidRot['rev_epoch'], 'ep_2');
    assert.equal(epAfterUidRot['acl_epoch'], 7);
    const d3 = await sw3.drainStagedDeltas('ph_alice', 'default');
    assert.equal(d3?.['viewer_scope'], 'vs_2');
    assert.equal(d3?.['acl_epoch'], 7);
    assert.equal(d3?.['head_seq'], 9);

    // Explicit same-call overrides during revEpoch rotation must also be retained across cold reload.
    await sw3.setPushContext({
      principalHash: 'ph_alice', storeId: 'default', revEpoch: 'ep_3', aclEpoch: 8, viewerScope: 'vs_3',
    });
    const sw4 = swMod.createSwController({
      origin: 'https://imp.example.test', instanceId: 'inst_s10b', caches, indexedDB: factory, fetch: mkFetch(),
    });
    srvRe = 'ep_3'; srvAcl = 8; srvVs = 'vs_3'; srvSeq = 11;
    assert.equal(await sw4.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG), true);
    const epAfterReRot = seenEp[seenEp.length - 1]!;
    assert.equal(epAfterReRot['since_seq'], 9);
    assert.equal(epAfterReRot['rev_epoch'], 'ep_3');
    assert.equal(epAfterReRot['acl_epoch'], 8);
    const d4 = await sw4.drainStagedDeltas('ph_alice', 'default');
    assert.equal(d4?.['viewer_scope'], 'vs_3');
    assert.equal(d4?.['acl_epoch'], 8);
    assert.equal(d4?.['rev_epoch'], 'ep_3');
    assert.equal(d4?.['head_seq'], 11);
  });

  it('M6.1c: validates SW route.store strictly, scopes tags, omits cross-space targetThread, and preserves c.url matching', async () => {
    const invalidStores: readonly unknown[] = [
      '', '   ', 'all', 'ALL', 'Team-Core', ' team-core ', '../x', '.a', '-a', 'a'.repeat(65), 123, {}, [],
    ];
    const validStores = ['team-core', 'default', 'a', 'a.b_c-1'] as const;
    const origin = 'https://imp.example.test';

    for (const store of validStores) {
      const dl = swMod.validateNotificationDeepLink({ view: 'chat', store, channel: 'ops', thread: 't-1' }, origin);
      assert.ok(dl, `expected valid route for ${store}`);
      assert.deepEqual(dl.route, { view: 'chat', store, channel: 'ops', thread: 't-1' });
      assert.equal(new URL(dl.url).searchParams.get('store'), store);
      const fromUrl = swMod.validateNotificationDeepLink(`${origin}/?view=chat&store=${encodeURIComponent(store)}&thread=t-1`, origin);
      assert.deepEqual(fromUrl?.route, { view: 'chat', store, thread: 't-1' });
    }
    const nullStore = swMod.validateNotificationDeepLink({ view: 'chat', store: null }, origin);
    assert.deepEqual(nullStore, { url: `${origin}/?view=chat`, route: { view: 'chat' } });
    const undefStore = swMod.validateNotificationDeepLink({ view: 'chat', store: undefined }, origin);
    assert.deepEqual(undefStore, { url: `${origin}/?view=chat`, route: { view: 'chat' } });

    for (const store of invalidStores) {
      assert.equal(
        swMod.validateNotificationDeepLink({ view: 'chat', store, thread: 't-1' }, origin),
        null,
        `expected null for route.store=${JSON.stringify(store)}`,
      );
    }

    // Same-origin client URL with ?store=all (or invalid ?store=) retains { url } without route for sameInst matching.
    const allUrl = swMod.validateNotificationDeepLink(`${origin}/?view=chat&store=all`, origin);
    assert.deepEqual(allUrl, { url: `${origin}/?view=chat&store=all` });
    assert.equal('route' in allUrl!, false);
    const emptyUrl = swMod.validateNotificationDeepLink(`${origin}/?view=chat&store=`, origin);
    assert.deepEqual(emptyUrl, { url: `${origin}/?view=chat&store=` });
    const upperUrl = swMod.validateNotificationDeepLink(`${origin}/?view=chat&store=Team-Core`, origin);
    assert.deepEqual(upperUrl, { url: `${origin}/?view=chat&store=Team-Core` });

    // Tag scoping, cross-space targetThread omission, and notificationclick focus with ?store=all client.
    const { factory } = makeFakeIdb();
    const shown: Array<Record<string, unknown>> = [];
    const treeRoots: string[][] = [];
    const posted: Array<Record<string, unknown>> = [];
    let srvSeq = 20;
    const sw = swMod.createSwController({
      origin,
      instanceId: 'inst_s10b',
      caches: makeFakeCaches(),
      indexedDB: factory,
      registration: {
        showNotification: async (_t, opts) => { shown.push(opts ?? {}); },
        getNotifications: async () => [],
      },
      listClients: async () => [{
        id: 'c-all',
        url: `${origin}/?view=chat&store=all`,
        visibilityState: 'hidden',
        focused: false,
        focus: async () => {},
        postMessage: (m) => { posted.push(m as Record<string, unknown>); },
      }],
      fetch: (async (input: RequestInfo | URL) => {
        const req = input instanceof Request ? input : new Request(String(input));
        if (req.url.includes('/api/push/delta')) {
          return new Response(JSON.stringify(mkPushDelta({ head_seq: srvSeq, next_since: srvSeq, events: [] })), { status: 200 });
        }
        const body = JSON.parse(await req.text()) as { op: string; query: Record<string, unknown> };
        if (body.op === 'events_page') {
          return new Response(JSON.stringify({
            result: mkEventsPage({ head_seq: srvSeq, next_since: srvSeq, events: [] }),
          }), { status: 200 });
        }
        if (body.op === 'incoming_trees') {
          const roots = body.query['root_ids'] as string[];
          treeRoots.push(roots);
          return new Response(JSON.stringify({ result: mkIncomingTrees(roots, { head_seq: srvSeq }) }), { status: 200 });
        }
        return new Response('not found', { status: 404 });
      }) as typeof fetch,
    });
    await sw.setPushContext({
      principalHash: 'ph_alice',
      storeId: 'default',
      lastSeq: 10,
      storeApiBase: '/stores/default',
      storeUid: 'uid_s10b_0001',
      schemaVersion: 2,
      revEpoch: 'ep_s10b_1',
      treeQuery: pushClientMod.STAGED_TREE_QUERY_DEFAULTS,
    });

    // Cross-space pushes (team-a, team-b) omit targetThread when pushSid === 'default'.
    await sw.handlePush({ kind: 'mention', title: 'A', body: 'a', seq: 20, route: { view: 'chat', store: 'team-a', thread: 'th-1' } });
    srvSeq = 21;
    await sw.handlePush({ kind: 'mention', title: 'B', body: 'b', seq: 21, route: { view: 'chat', store: 'team-b', thread: 'th-1' } });
    assert.deepEqual(treeRoots, [], 'cross-space push must omit targetThread from fetchAndStageDelta');

    // Unscoped and same-space ('default') pushes forward targetThread.
    srvSeq = 22;
    await sw.handlePush({ kind: 'mention', title: 'U', body: 'u', seq: 22, route: { view: 'chat', thread: 'th-1' } });
    srvSeq = 23;
    await sw.handlePush({ kind: 'mention', title: 'D', body: 'd', seq: 23, route: { view: 'chat', store: 'default', thread: 'th-def' } });
    assert.deepEqual(treeRoots, [['th-1'], ['th-def']]);

    assert.equal(shown[0]?.['tag'], 'imp:inst_s10b:team-a:mention:th-1');
    assert.equal(shown[1]?.['tag'], 'imp:inst_s10b:team-b:mention:th-1');
    assert.equal(shown[2]?.['tag'], 'imp:inst_s10b:mention:th-1');
    assert.equal(shown[3]?.['tag'], 'imp:inst_s10b:default:mention:th-def');

    // handleNotificationClick matches ?store=all client, forwards valid route.store, rejects invalid route object,
    // and omits route for URL carrying invalid ?store=.
    const clickValid = await sw.handleNotificationClick({ data: { route: { view: 'chat', store: 'team-a', thread: 'th-1' } } });
    assert.equal(clickValid.action, 'focused');
    assert.deepEqual(posted[0]?.['route'], { view: 'chat', store: 'team-a', thread: 'th-1' });
    const clickBadObj = await sw.handleNotificationClick({ data: { route: { view: 'chat', store: 'all', thread: 'th-1' } } });
    assert.equal(clickBadObj.action, 'rejected');
    assert.equal(posted.length, 1);
    const clickBadUrl = await sw.handleNotificationClick({ data: { url: `${origin}/?view=chat&store=all` } });
    assert.equal(clickBadUrl.action, 'focused');
    assert.equal('route' in posted[1]!, false);

    // registerServiceWorker PUSH_DEEP_LINK listener rejects invalid route.store via parseRoute.
    const msgTarget = new EventTarget();
    const fakeSwc = Object.assign(msgTarget, {
      controller: null,
      register: async () => ({ active: null, waiting: null, installing: null }),
    }) as unknown as ServiceWorkerContainer;
    const seenLinks: Array<{ url: string; route?: unknown }> = [];
    const handle = await swMod.registerServiceWorker({
      origin,
      serviceWorker: fakeSwc,
      caches: null,
      onDeepLink: (m) => { seenLinks.push(m); },
    });
    msgTarget.dispatchEvent(new MessageEvent('message', {
      data: { type: 'PUSH_DEEP_LINK', url: `${origin}/?store=team-core&view=chat`, route: { view: 'chat', store: 'team-core', thread: 't-9' } },
    }));
    for (const store of invalidStores) {
      msgTarget.dispatchEvent(new MessageEvent('message', {
        data: { type: 'PUSH_DEEP_LINK', url: `${origin}/?view=chat`, route: { view: 'chat', store, thread: 't-bad' } },
      }));
    }
    handle.dispose();
    assert.deepEqual(seenLinks[0]?.route, { view: 'chat', store: 'team-core', thread: 't-9' });
    for (let i = 1; i < seenLinks.length; i++) {
      assert.equal('route' in seenLinks[i]!, false, `expected no route for invalid index ${i - 1}`);
    }
  });

  it('M6.1c: PushController.purgeSpace isolates single-space wipe on native and web without sign-out', async () => {
    const invalidStores: readonly unknown[] = [
      null, undefined, '', '   ', 'all', 'ALL', 'Team-Core', ' team-core ', '../x', '.a', '-a', 'a'.repeat(65), 123, {}, [],
    ];
    const mkDelta = (storeId: string, headSeq = 20) => platformMod.normalizeStagedDelta({
      v: 1, instanceId: 'inst_p', principalHash: 'ph_1', storeId,
      sinceSeq: 0, headSeq, eventsFloorSeq: 0, resyncRequired: false,
      badges: { unread: 1, mentions: 0, waiting: 0, decide: 0 },
      messages: [], threads: [], inbox: [], brief: [],
    })!;
    const mkStorage = (init: Record<string, string> = {}) => {
      const map = new Map(Object.entries(init));
      return {
        map,
        storage: {
          getItem: (k: string) => map.get(k) ?? null,
          setItem: (k: string, v: string) => { map.set(k, v); },
          removeItem: (k: string) => { map.delete(k); },
        } as unknown as Storage,
      };
    };
    // 1. Native: calls clearStagedDeltas('team-a') only (never clearBadge, never 0 args), caps at ~85 ms,
    //    preserves subId & non-matching stagedDelta, clears matching stagedDelta/coveredHeadSeq/lastKnownSeq case-insensitively.
    const natClearCalls: unknown[][] = [];
    let natClearBadge = 0;
    let hangClear = false;
    const natPlatform = platformMod.createPlatformAdapter({
      host: Object.freeze({
        kind: 'ios', protocol: 'imp-host-v1', version: 1, bridgeVersion: 1,
        capabilities: new Set(['background.delta_v1']),
        background: {
          clearBadge: async () => { natClearBadge += 1; return true; },
          clearStagedDeltas: async (...args: unknown[]) => {
            natClearCalls.push(args);
            if (hangClear) await new Promise<void>(() => {});
          },
        },
      }),
      window: null, document: null, navigator: null,
    });
    const natStore = mkStorage({ 'imp.wb.v2:inst_p:push_sub_id': 'sub_keep' });
    const natFetches: string[] = [];
    const natCtrl = pushClientMod.createPushController({
      platform: natPlatform, window: null, navigator: null, storage: natStore.storage,
      instanceId: 'inst_p', principalHash: 'ph_1', storeId: 'Team-A',
      initialStagedDelta: mkDelta('Team-A', 20),
      fetch: (async (u: RequestInfo | URL) => {
        natFetches.push(String(u));
        return new Response('nope', { status: 500 });
      }) as typeof fetch,
    });
    for (const bad of invalidStores) {
      await natCtrl.purgeSpace(bad as string);
    }
    assert.deepEqual(natClearCalls, []);
    assert.equal(natCtrl.getStagedDelta()?.headSeq, 20);

    // Purging sibling team-b keeps Team-A stagedDelta and coveredHeadSeq intact.
    await natCtrl.purgeSpace('team-b');
    assert.equal(natCtrl.getStagedDelta()?.headSeq, 20);
    assert.equal((await natCtrl.fetchDeltaIfNeeded(20)).skipped, true);

    // Purging team-a clears Team-A stagedDelta, coveredHeadSeq, and lastKnownSeq (so fetch uses since=0 & keeps subId),
    // and resolves within the 85 ms cap even when the host promise hangs.
    hangClear = true;
    const t0 = performance.now();
    await natCtrl.purgeSpace('team-a');
    const elapsed = performance.now() - t0;
    assert.ok(elapsed < 400, `expected 85 ms cap, got ${elapsed} ms`);
    assert.equal(natCtrl.getStagedDelta(), null);
    assert.equal(natClearBadge, 0);
    assert.deepEqual(natClearCalls, [['team-b'], ['team-a']]);
    assert.equal(natStore.map.get('imp.wb.v2:inst_p:push_sub_id'), 'sub_keep');
    const afterFetch = await natCtrl.fetchDeltaIfNeeded(20);
    assert.equal(afterFetch.fetched, true);
    assert.equal(natFetches.length, 1);
    const q = new URL(natFetches[0]!, 'https://imp.example.test').searchParams;
    assert.equal(q.get('since'), '0');
    assert.equal(q.get('subscription_id'), 'sub_keep');
    natCtrl.dispose();

    // 2. Web (non-frame): closes only same-instance notifications with data.route.store === 'team-a',
    //    leaving subId, subscription, periodicSync, badge, default stagedDelta, and sibling notifications untouched.
    const closed: string[] = [];
    let unsubbed = 0;
    let periodicUnreg = 0;
    let webClearBadge = 0;
    const webFetches: string[] = [];
    const webWin: Record<string, unknown> = { origin: 'https://imp.example.test', matchMedia: () => ({ matches: false }) };
    webWin['top'] = webWin;
    const webNav = {
      userAgent: 'Mozilla/5.0',
      serviceWorker: {},
      setAppBadge: async () => {},
      clearAppBadge: async () => { webClearBadge += 1; },
    } as unknown as Navigator;
    const webReg = {
      pushManager: { getSubscription: async () => ({ unsubscribe: async () => { unsubbed += 1; return true; } }) },
      periodicSync: { unregister: async () => { periodicUnreg += 1; } },
      getNotifications: async () => [
        { data: { instanceId: 'inst_p', route: { view: 'chat', store: 'team-a' } }, close: () => closed.push('a-same') },
        { data: { route: { view: 'chat', store: 'team-a' } }, close: () => closed.push('a-no-iid') },
        { data: { instanceId: 'inst_other', route: { view: 'chat', store: 'team-a' } }, close: () => closed.push('a-other-iid') },
        { data: { instanceId: 'inst_p', route: { view: 'chat', store: 'team-b' } }, close: () => closed.push('b-same') },
        { data: { instanceId: 'inst_p', route: { view: 'chat', store: 'default' } }, close: () => closed.push('def-same') },
        { data: { instanceId: 'inst_p', route: { view: 'chat' } }, close: () => closed.push('unscoped') },
        { data: null, close: () => closed.push('null-data') },
      ],
    } as unknown as ServiceWorkerRegistration;
    const webStore = mkStorage({ 'imp.wb.v2:inst_p:push_sub_id': 'sub_web' });
    const webPlatform = platformMod.createPlatformAdapter({ host: null, window: webWin as unknown as Window, document: null, navigator: webNav });
    const webCtrl = pushClientMod.createPushController({
      platform: webPlatform, window: webWin as unknown as Window, navigator: webNav, storage: webStore.storage,
      instanceId: 'inst_p', principalHash: 'ph_1', storeId: 'default',
      initialStagedDelta: mkDelta('default', 15),
      getRegistration: async () => webReg,
      fetch: (async (u: RequestInfo | URL) => { webFetches.push(String(u)); return new Response('{}', { status: 200 }); }) as typeof fetch,
    });
    for (const bad of invalidStores) {
      await webCtrl.purgeSpace(bad as string);
    }
    assert.deepEqual(closed, []);
    await webCtrl.purgeSpace('team-a');
    assert.deepEqual(closed, ['a-same', 'a-no-iid']);
    assert.equal(unsubbed, 0);
    assert.equal(periodicUnreg, 0);
    assert.equal(webClearBadge, 0);
    assert.deepEqual(webFetches, []);
    assert.equal(webStore.map.get('imp.wb.v2:inst_p:push_sub_id'), 'sub_web');
    assert.equal(webCtrl.getStagedDelta()?.headSeq, 15);
    assert.equal((await webCtrl.fetchDeltaIfNeeded(15)).skipped, true);
    webCtrl.dispose();

    // 3. Web subframe: does not resolve registration or close notifications.
    let frameRegCalls = 0;
    const frameWin = { top: {}, origin: 'https://imp.example.test' } as unknown as Window;
    const framePlatform = platformMod.createPlatformAdapter({ host: null, window: frameWin, document: null, navigator: webNav });
    const frameCtrl = pushClientMod.createPushController({
      platform: framePlatform, window: frameWin, navigator: webNav, storage: null,
      instanceId: 'inst_p', principalHash: 'ph_1', storeId: 'default',
      getRegistration: async () => { frameRegCalls += 1; return webReg; },
    });
    await frameCtrl.purgeSpace('team-a');
    assert.equal(frameRegCalls, 0);
    frameCtrl.dispose();
  });
});
