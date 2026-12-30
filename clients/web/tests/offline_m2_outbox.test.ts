// Offline M2.3-M2.5 deterministic unit tests across Workbench, Swarm, and Tasks
// over real createState + createIdbStorage + createOfflineCache (specs/offline.md).

import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '..', '..', '..');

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

const [
  idbMod,
  stateMod,
  memMod,
  widgetsMod,
  wbIndex,
  wbOmnibox,
  wbFeedback,
  swarm,
  swarmBus,
  swarmRx,
  swarmEmoji,
  swarmHist,
  swarmStatus,
  tasksMod,
] = await Promise.all([
  import('@imp/core/idb'),
  import('@imp/core/state'),
  import('@imp/core/transports/memory'),
  import('@imp/core/widgets'),
  import('../../../packages/workbench/ui/index.ts'),
  import('../../../packages/workbench/ui/omnibox.ts'),
  import('../../../packages/workbench/ui/feedback.ts'),
  import('../../../packages/swarm/ui/index.ts'),
  import('../../../packages/swarm/ui/bus.ts'),
  import('../../../packages/swarm/ui/reactions.ts'),
  import('../../../packages/swarm/ui/emoji_catalog.ts'),
  import('../../../packages/swarm/ui/history.ts'),
  import('../../../packages/swarm/ui/message_status.ts'),
  import('../../../packages/tasks/ui/index.ts'),
]);
const wb = { ...wbIndex, ...wbOmnibox };

type StoreBag = { keyPath: string | null; idx: Map<string, string>; rows: Map<string, unknown> };

function makeFakeIdb() {
  const dbs = new Map<string, { stores: Map<string, StoreBag>; conns: Set<IDBDatabase> }>();
  const mkReq = <T>(run: () => T, onDone?: () => void): IDBRequest<T> => {
    const req = {
      result: undefined as unknown as T,
      error: null as DOMException | null,
      onsuccess: null as ((ev: Event) => void) | null,
      onerror: null as ((ev: Event) => void) | null,
    };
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
      const req = {
        onsuccess: null as ((ev: Event) => void) | null,
        onerror: null as ((ev: Event) => void) | null,
        onblocked: null as ((ev: Event) => void) | null,
      };
      queueMicrotask(() => {
        const entry = dbs.get(name);
        if (entry) {
          for (const c of [...entry.conns]) {
            (c as { onversionchange?: ((ev: Event) => void) | null }).onversionchange?.(new Event('versionchange'));
          }
          dbs.delete(name);
        }
        req.onsuccess?.(new Event('success'));
      });
      return req as unknown as IDBOpenDBRequest;
    },
    open(name: string) {
      let upgradeAborted = false;
      const req = {
        result: undefined as unknown as IDBDatabase,
        error: null as DOMException | null,
        transaction: { abort: () => { upgradeAborted = true; } },
        onupgradeneeded: null as ((ev: Event) => void) | null,
        onsuccess: null as ((ev: Event) => void) | null,
        onerror: null as ((ev: Event) => void) | null,
        onblocked: null as ((ev: Event) => void) | null,
      };
      queueMicrotask(() => {
        let entry = dbs.get(name);
        const created = !entry;
        if (!entry) dbs.set(name, entry = { stores: new Map(), conns: new Set() });
        const dbEntry = entry;
        const db = {
          onversionchange: null as ((ev: Event) => void) | null,
          onclose: null as ((ev: Event) => void) | null,
          objectStoreNames: { contains: (n: string) => dbEntry.stores.has(n) },
          createObjectStore(n: string, cfg?: { keyPath?: string }) {
            const st: StoreBag = { keyPath: cfg?.keyPath ?? null, idx: new Map(), rows: new Map() };
            dbEntry.stores.set(n, st);
            return { createIndex: (iname: string, kp: string) => { st.idx.set(iname, kp); } };
          },
          transaction(names: string | string[]) {
            const list = Array.isArray(names) ? names : [names];
            let pending = 0;
            let completed = false;
            const tx = {
              error: null as DOMException | null,
              oncomplete: null as ((ev: Event) => void) | null,
              onerror: null as ((ev: Event) => void) | null,
              onabort: null as ((ev: Event) => void) | null,
              objectStore(sn: string) {
                if (!list.includes(sn)) throw new Error(`store ${sn} not in tx`);
                const st = dbEntry.stores.get(sn)!;
                const done = () => {
                  if (--pending === 0) {
                    queueMicrotask(() => {
                      if (pending === 0 && !completed) {
                        completed = true;
                        tx.oncomplete?.(new Event('complete'));
                      }
                    });
                  }
                };
                const wrap = <T>(fn: () => T) => { pending++; return mkReq(fn, done); };
                return {
                  get: (k: unknown) => wrap(() => structuredClone(st.rows.get(String(k)))),
                  getAll: () => wrap(() => [...st.rows.values()].map((v) => structuredClone(v))),
                  getAllKeys: () => wrap(() => [...st.rows.keys()]),
                  put: (v: unknown, explicitKey?: unknown) => wrap(() => {
                    const key = st.keyPath !== null
                      ? (v as Record<string, unknown>)[st.keyPath]
                      : explicitKey;
                    st.rows.set(String(key), structuredClone(v));
                    return key;
                  }),
                  delete: (k: unknown) => wrap(() => { st.rows.delete(String(k)); }),
                  clear: () => wrap(() => { st.rows.clear(); }),
                  index: (iname: string) => {
                    const kp = st.idx.get(iname)!;
                    return {
                      getAll: (val: unknown) => wrap(() =>
                        [...st.rows.values()].filter((r) => (r as Record<string, unknown>)[kp] === val).map((v) => structuredClone(v)),
                      ),
                    };
                  },
                };
              },
            };
            queueMicrotask(() => {
              if (pending === 0 && !completed) {
                completed = true;
                tx.oncomplete?.(new Event('complete'));
              }
            });
            return tx as unknown as IDBTransaction;
          },
          close() { dbEntry.conns.delete(db as unknown as IDBDatabase); },
        } as unknown as IDBDatabase;
        dbEntry.conns.add(db);
        req.result = db;
        if (created) req.onupgradeneeded?.(new Event('upgradeneeded'));
        if (upgradeAborted) {
          dbEntry.conns.delete(db);
          if (created) dbs.delete(name);
          req.error = new DOMException('Aborted', 'AbortError');
          req.onerror?.(new Event('error'));
          return;
        }
        req.onsuccess?.(new Event('success'));
      });
      return req as unknown as IDBOpenDBRequest;
    },
  } as unknown as IDBFactory;

  const seedLegacyWorkbench = (drafts: unknown, outbox: unknown) => {
    const kv: StoreBag = { keyPath: null, idx: new Map(), rows: new Map() };
    if (drafts !== undefined) kv.rows.set('workbench.drafts', structuredClone(drafts));
    if (outbox !== undefined) kv.rows.set('workbench.outbox', structuredClone(outbox));
    dbs.set('impromptu-workbench-v1', { stores: new Map([['kv', kv]]), conns: new Set() });
  };

  return { factory, dbs, seedLegacyWorkbench };
}

function makeFakeCaches(initial: readonly string[]) {
  const set = new Set(initial);
  const caches = {
    keys: async () => [...set],
    delete: async (k: string) => set.delete(k),
  } as unknown as CacheStorage;
  return { caches, set };
}

function makeDocStub(): Document {
  const noop = () => undefined;
  return { defaultView: null, addEventListener: noop, removeEventListener: noop } as unknown as Document;
}

function makeHostStub(): HTMLElement {
  const noop = () => undefined;
  return { ownerDocument: makeDocStub(), addEventListener: noop, removeEventListener: noop } as unknown as HTMLElement;
}

async function waitUntil(fn: () => boolean | Promise<boolean>, label: string, timeoutMs = 2_500): Promise<void> {
  const dl = Date.now() + timeoutMs;
  while (Date.now() < dl) {
    if (await fn()) return;
    await new Promise((r) => setTimeout(r, 10));
  }
  assert.fail(`timed out waiting for ${label}`);
}

const jsonRes = (status: number, body: unknown, headers?: Record<string, string>) =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json', ...headers } });

const UUIDV7_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const sha256 = (buf: Uint8Array): string => createHash('sha256').update(buf).digest('hex');

async function openSession(opts: {
  readonly factory: IDBFactory;
  readonly instanceId: string;
  readonly principalHash?: string;
  readonly transport: import('@imp/core/state').SyncTransport;
  readonly caches?: CacheStorage;
  readonly allowLegacyMigration?: boolean;
  readonly legacySweepDelayMs?: number;
  readonly authRequired?: boolean;
  readonly maxStagedBlobs?: number;
  readonly maxStagedBlobsBytes?: number;
}) {
  const ac = new AbortController();
  const principalHash = opts.principalHash ?? wb.computePrincipalHash('alice', false);
  const idb = idbMod.createIdbStorage({
    instanceId: opts.instanceId,
    principalHash,
    storeId: 'default',
    indexedDB: opts.factory,
    signal: ac.signal,
  });
  const cache = wb.createOfflineCache({
    idb,
    ...(opts.maxStagedBlobs !== undefined ? { maxStagedBlobs: opts.maxStagedBlobs } : {}),
    ...(opts.maxStagedBlobsBytes !== undefined ? { maxStagedBlobsBytes: opts.maxStagedBlobsBytes } : {}),
  });
  const storage = wb.createWorkbenchIdbStateStorage({
    idb,
    indexedDB: opts.factory,
    ...(opts.caches ? { caches: opts.caches } : {}),
    offlineCache: cache,
    storeId: 'default',
    ...(opts.authRequired !== undefined ? { authRequired: opts.authRequired } : {}),
    ...(opts.allowLegacyMigration !== undefined ? { allowLegacyMigration: opts.allowLegacyMigration } : {}),
    ...(opts.legacySweepDelayMs !== undefined ? { legacySweepDelayMs: opts.legacySweepDelayMs } : {}),
    signal: ac.signal,
    getActiveViewId: () => 'chat',
  });
  const state = stateMod.createState({
    storeId: 'default',
    instanceId: opts.instanceId,
    principalHash,
    transport: opts.transport,
    storage,
    locks: idbMod.createLeaderLock({ locks: null, storage: null }),
    channelFactory: null,
    url: null,
    retryBaseMs: 10,
  });
  await state.ready;
  return {
    ac,
    idb,
    cache,
    storage,
    state,
    principalHash,
    close() {
      ac.abort();
      state.dispose();
      cache.clearMemory();
    },
  };
}

describe('Offline M2.3–M2.5 unified causal outbox integration', () => {
  it('1. removes legacy outbox exports and performs one-time impromptu-workbench-v1 migration + deletion', async () => {
    assert.equal('createMessageOutbox' in wb, false);
    assert.equal('createBrowserOutboxPersistence' in wb, false);

    const fake = makeFakeIdb();
    fake.seedLegacyWorkbench(
      {
        omni: { text: 'legacy omni', attachments: [], selectionStart: 11, selectionEnd: 11, updatedMs: 100 },
        'thread:msg-9': { text: 'legacy reply', attachments: [], selectionStart: 0, selectionEnd: 0, updatedMs: 200 },
      },
      [
        { clientOpId: 'leg-2', target: { kind: 'thread', threadId: 'msg-9', shortId: '9' }, body: 'second', mentions: [], attachments: [], status: 'sending', createdMs: 2_000 },
        { clientOpId: 'leg-1', target: { kind: 'omni' }, body: 'first', mentions: ['lead'], attachments: [], status: 'queued', createdMs: 1_000 },
      ],
    );
    fake.dbs.set('imp-ui-v1:old:default', { stores: new Map(), conns: new Set() });
    const fc = makeFakeCaches(['imp-sw-v1:ver:old', 'imp-sw-v2:inst_mig:ver:keep']);

    // Degraded target IDB must preserve legacy DB rather than dropping uncopied user data.
    const degIdb = idbMod.createIdbStorage({ instanceId: 'inst_deg', principalHash: 'p0', storeId: 'default', indexedDB: null });
    await degIdb.open();
    assert.equal(degIdb.degraded, true);
    await wb.migrateLegacyWorkbenchDb({
      idb: degIdb,
      indexedDB: fake.factory,
      allowCopy: true,
      existingOutbox: [],
    });
    assert.equal(fake.dbs.has('impromptu-workbench-v1'), true, 'degraded IDB must not wipe uncopied legacy DB');
    degIdb.close();

    const tr = memMod.createMemoryTransport();
    tr.setFaults({ offline: true });
    const s1 = await openSession({
      factory: fake.factory,
      instanceId: 'inst_mig',
      transport: tr,
      caches: fc.caches,
      allowLegacyMigration: true,
      legacySweepDelayMs: 0,
    });
    assert.equal(fake.dbs.has('impromptu-workbench-v1'), false);
    assert.equal(fake.dbs.has('imp-ui-v1:old:default'), false);
    assert.deepEqual([...fc.set], ['imp-sw-v2:inst_mig:ver:keep']);
    assert.deepEqual(s1.state.outbox.peek().map((e) => e.clientOpId), ['leg-1', 'leg-2']);
    assert.equal(s1.state.outbox.peek()[0]?.action?.kind, 'reply.send');
    assert.equal(s1.state.outbox.peek()[1]?.needsProbe, true);
    const migratedDrafts = await s1.cache.listDrafts();
    assert.equal((migratedDrafts['omni'] as { text: string }).text, 'legacy omni');
    assert.equal((migratedDrafts['thread:msg-9'] as { text: string }).text, 'legacy reply');
    s1.close();

    // Second authenticated principal (allowLegacyMigration: false) deletes legacy DB without copying.
    const fake2 = makeFakeIdb();
    fake2.seedLegacyWorkbench(
      { omni: { text: 'private', attachments: [], updatedMs: 1 } },
      [{ clientOpId: 'priv-1', target: { kind: 'omni' }, body: 'secret', status: 'queued', createdMs: 1 }],
    );
    const s2 = await openSession({
      factory: fake2.factory,
      instanceId: 'inst_mig2',
      transport: tr,
      authRequired: true,
      allowLegacyMigration: false,
      legacySweepDelayMs: 0,
    });
    assert.equal(fake2.dbs.has('impromptu-workbench-v1'), false);
    assert.equal(s2.state.outbox.peek().length, 0);
    assert.deepEqual(Object.keys(await s2.cache.listDrafts()), []);
    s2.close();
  });

  it('1b. defers indexedDB.databases() legacy sweep to >= 5s requestIdleCallback with setTimeout fallback and clean dispose', async () => {
    assert.ok(wb.LEGACY_IDB_SWEEP_DELAY_MS >= 5_000);
    const wrapFactory = (base: IDBFactory) => {
      let calls = 0;
      const orig = base.databases.bind(base);
      const factory = Object.assign(Object.create(Object.getPrototypeOf(base)), base, {
        databases: async () => { calls++; return orig(); },
      }) as IDBFactory;
      return { factory, getCalls: () => calls };
    };

    // (a) Default delay schedules >= 5000ms timer, 0 eager databases() calls on load(),
    //     and dispose() cancels before it ever runs.
    const seenDelays: number[] = [];
    const clearedIds = new Set<unknown>();
    const origSetTimeout = globalThis.setTimeout;
    const origClearTimeout = globalThis.clearTimeout;
    const fakeA = makeFakeIdb();
    const wA = wrapFactory(fakeA.factory);
    const acA = new AbortController();
    const idbA = idbMod.createIdbStorage({ instanceId: 'inst_idle_a', principalHash: 'a'.repeat(32), storeId: 'default', indexedDB: wA.factory, signal: acA.signal });
    const stA = wb.createWorkbenchIdbStateStorage({
      idb: idbA,
      indexedDB: wA.factory,
      storeId: 'default',
      signal: acA.signal,
      getActiveViewId: () => 'chat',
    });
    let sweepHandle: unknown = null;
    globalThis.setTimeout = ((fn: (...args: unknown[]) => void, ms?: number, ...rest: unknown[]) => {
      const h = origSetTimeout(fn, ms, ...rest);
      if (typeof ms === 'number' && ms >= 5_000) { seenDelays.push(ms); sweepHandle = h; }
      return h;
    }) as typeof globalThis.setTimeout;
    globalThis.clearTimeout = ((h?: ReturnType<typeof setTimeout>) => {
      clearedIds.add(h);
      return origClearTimeout(h);
    }) as typeof globalThis.clearTimeout;
    try {
      await stA.load('chat');
      assert.equal(wA.getCalls(), 0, 'load() must not call indexedDB.databases() eagerly');
      assert.deepEqual(seenDelays, [wb.LEGACY_IDB_SWEEP_DELAY_MS]);
      stA.dispose();
      assert.equal(clearedIds.has(sweepHandle), true, 'dispose() must clear pending sweep timer');
      assert.equal(wA.getCalls(), 0);
    } finally {
      globalThis.setTimeout = origSetTimeout;
      globalThis.clearTimeout = origClearTimeout;
      acA.abort();
      idbA.close();
    }

    // (b) After delay, runs inside requestIdleCallback; aborting while idle-queued cancels it.
    const fakeB = makeFakeIdb();
    const wB = wrapFactory(fakeB.factory);
    const acB = new AbortController();
    let idleCb: (() => void) | null = null;
    const cancelledIdle: number[] = [];
    const idbB = idbMod.createIdbStorage({ instanceId: 'inst_idle_b', principalHash: 'b'.repeat(32), storeId: 'default', indexedDB: wB.factory, signal: acB.signal });
    const stB = wb.createWorkbenchIdbStateStorage({
      idb: idbB,
      indexedDB: wB.factory,
      storeId: 'default',
      legacySweepDelayMs: 15,
      idleTarget: {
        requestIdleCallback: (cb) => { idleCb = cb; return 42; },
        cancelIdleCallback: (id) => { cancelledIdle.push(id); },
      },
      signal: acB.signal,
      getActiveViewId: () => 'chat',
    });
    await stB.load('chat');
    assert.equal(wB.getCalls(), 0);
    await new Promise((r) => setTimeout(r, 35));
    assert.equal(typeof idleCb, 'function', 'expected requestIdleCallback scheduling');
    assert.equal(wB.getCalls(), 0, 'must wait for idle callback');
    acB.abort();
    assert.deepEqual(cancelledIdle, [42], 'abort must cancel queued idle callback');
    idleCb!();
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(wB.getCalls(), 0, 'cancelled idle callback must not sweep');
    idbB.close();

    // (c) Without requestIdleCallback (Safari/WebKit/Node), falls back to setTimeout and sweeps
    //     without clobbering outbox entries enqueued during the delay window.
    const fakeC = makeFakeIdb();
    fakeC.seedLegacyWorkbench(
      { omni: { text: 'late draft', attachments: [], updatedMs: 1 } },
      [{ clientOpId: 'leg-late', target: { kind: 'omni' }, body: 'old', status: 'queued', createdMs: 1 }],
    );
    fakeC.dbs.set('imp-ui-v1:orphan', { stores: new Map(), conns: new Set() });
    const wC = wrapFactory(fakeC.factory);
    const idbC = idbMod.createIdbStorage({ instanceId: 'inst_idle_c', principalHash: 'c'.repeat(32), storeId: 'default', indexedDB: wC.factory });
    const stC = wb.createWorkbenchIdbStateStorage({
      idb: idbC,
      indexedDB: wC.factory,
      storeId: 'default',
      allowLegacyMigration: true,
      legacySweepDelayMs: 15,
      idleTarget: null,
      getActiveViewId: () => 'chat',
    });
    await stC.load('chat');
    assert.equal(wC.getCalls(), 0);
    await idbC.saveOutbox([{
      clientOpId: 'fresh-1',
      storeId: 'default',
      door: 'two-way',
      dependsOn: [],
      preconditions: [],
      ops: [],
      baseSnapshot: {},
      status: 'queued',
      attempts: 0,
      createdAt: 500,
      label: 'fresh',
    }]);
    for (let i = 0; i < 40 && fakeC.dbs.has('imp-ui-v1:orphan'); i++) {
      await new Promise((r) => setTimeout(r, 10));
    }
    assert.equal(wC.getCalls(), 1);
    assert.equal(fakeC.dbs.has('imp-ui-v1:orphan'), false);
    assert.equal(fakeC.dbs.has('impromptu-workbench-v1'), false);
    assert.deepEqual((await idbC.loadOutbox()).map((e) => e.clientOpId), ['fresh-1']);
    stC.close();
  });

  it('2. persists drafts in drafts store across reload, preserves feedback:active, merges pre-hydration writes, and scopes BC', async () => {
    const fake = makeFakeIdb();
    const tr = memMod.createMemoryTransport();
    tr.setFaults({ offline: true });
    const seenChannels: string[] = [];

    const s1 = await openSession({ factory: fake.factory, instanceId: 'inst_dr', transport: tr });
    await s1.cache.putDraft('feedback:active', { title: 'keep me', savedAtMs: Date.now() });
    const p1 = wb.createBrowserDraftPersistence({
      cache: s1.cache,
      instanceId: 'inst_dr',
      principalHash: s1.principalHash,
      storeId: 'default',
      ready: s1.state.ready,
      channelFactory: (name) => { seenChannels.push(name); return null; },
    });
    const d1 = wb.createDraftStore(p1);
    d1.set('omni', { text: 'hello omni', attachments: [], updatedMs: 10 });
    d1.set('channel:ops', { text: 'hello ops', attachments: [], updatedMs: 20 });
    d1.set('thread:msg-1', { text: 'hello thread', attachments: [], updatedMs: 30 });
    d1.dispose();
    await waitUntil(async () => Object.keys(await s1.cache.listDrafts()).length === 4, 'drafts written');
    assert.deepEqual(seenChannels, [`imp-wb-v2:inst_dr:${s1.principalHash}:default:drafts`]);
    s1.close();

    // Reload and save a new draft BEFORE loadAsync completes -> existing keys + feedback:active stay intact.
    const s2 = await openSession({ factory: fake.factory, instanceId: 'inst_dr', transport: tr });
    const p2 = wb.createBrowserDraftPersistence({
      cache: s2.cache,
      instanceId: 'inst_dr',
      principalHash: s2.principalHash,
      storeId: 'default',
      channelFactory: null,
    });
    p2.save({
      'thread:msg-2': { text: 'early', attachments: [], selectionStart: 5, selectionEnd: 5, updatedMs: 40 },
    });
    const loaded = await p2.loadAsync!();
    assert.ok(loaded);
    assert.equal(loaded['omni']?.text, 'hello omni');
    assert.equal(loaded['channel:ops']?.text, 'hello ops');
    assert.equal(loaded['thread:msg-1']?.text, 'hello thread');
    assert.equal(loaded['thread:msg-2']?.text, 'early');
    assert.equal('feedback:active' in loaded, false);
    assert.equal((await s2.cache.getDraft<{ title: string }>('feedback:active'))?.title, 'keep me');
    s2.close();
  });

  it('3. M2.3: staged blob.upload + message + cross-reload reply drain upload-first, promote to cached, suppress wakes, and dedup on drop', async () => {
    const fake = makeFakeIdb();
    const base = memMod.createMemoryTransport();
    base.setFaults({ offline: true });

    const s1 = await openSession({
      factory: fake.factory,
      instanceId: 'inst_m23',
      transport: base,
      maxStagedBlobs: 2,
      maxStagedBlobsBytes: 128,
    });
    await waitUntil(() => s1.state.sync.peek().phase === 'offline', 's1 offline');

    // Enforce per-file & staged quota caps.
    await assert.rejects(
      () => wb.stageDraftAttachment({
        state: s1.state,
        cache: s1.cache,
        file: new File([new Uint8Array(200)], 'big.png', { type: 'image/png' }),
        draftKey: 'omni',
      }),
      { code: 'E_STAGED_QUOTA' },
    );

    const pngBytes = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 1, 2, 3, 4]);
    const expectedId = sha256(pngBytes);
    const drafts = wb.createDraftStore({ loadSync: () => ({}), save: () => {} });
    const att = await wb.stageDraftAttachment({
      state: s1.state,
      cache: s1.cache,
      file: new File([pngBytes], 'shot.png', { type: 'image/png' }),
      draftKey: 'omni',
    });
    assert.equal(att.blobId, expectedId);
    const uploadOp = s1.state.outbox.peek().find((e) => e.action?.kind === 'blob.upload');
    assert.ok(uploadOp);
    assert.equal(uploadOp.quiet, true);
    const stagedBefore = await s1.cache.getBlob(expectedId);
    assert.equal(stagedBefore?.state, 'staged');
    assert.equal(stagedBefore?.pinned, 1);
    assert.deepEqual([...(stagedBefore?.pinRefs ?? [])].sort(), ['draft:omni', `op:${uploadOp.clientOpId}`].sort());

    // Stage and remove a second chip before sending -> cancels orphaned blob.upload & deletes staged blob.
    const dropBytes = new Uint8Array([9, 8, 7, 6]);
    const dropAtt = await wb.stageDraftAttachment({
      state: s1.state,
      cache: s1.cache,
      file: new File([dropBytes], 'drop.bin', { type: 'application/octet-stream' }),
      draftKey: 'omni',
    });
    await wb.removeStagedDraftAttachment(s1.state, s1.cache, drafts, 'omni', dropAtt.blobId);
    assert.equal(await s1.cache.getBlob(dropAtt.blobId), null, 'removed draft attachment blob must be deleted');
    assert.equal(s1.state.outbox.peek().filter((e) => e.action?.kind === 'blob.upload').length, 1);

    // Offline optimistic wake is suppressed.
    assert.equal(
      swarm.canRecordOptimisticWake(s1.state, 'human:alice', { clientOpId: 'msg-op-1', attachments: [att] }),
      false,
    );
    assert.deepEqual(swarm.filterLiveOptimisticWakes(s1.state, [{ messageId: 'msg-msg-op-1' }]), []);

    // Send parent message with staged attachment and transfer pin from draft:omni to op:<msg>.
    const bus1 = swarmBus.acquireSwarmBus(makeDocStub(), s1.ac.signal);
    const parent = await swarmBus.enqueueSwarmMessage(s1.state, bus1, {
      text: 'See screenshot @lead',
      clientOpId: 'msg-op-1',
      author: 'human:alice',
      attachments: [att],
      createdAt: 10_000,
    });
    assert.equal(parent.status, 'queued');
    assert.equal(parent.mergePolicy, 'additive');
    assert.deepEqual(parent.preconditions, [{ NodeVersion: { id: 'msg-msg-op-1', expected: 0 } }]);
    assert.deepEqual(parent.dependsOn, [uploadOp.clientOpId]);
    assert.deepEqual(parent.blobRefs, [expectedId]);
    drafts.clear('omni');
    await wb.releaseDraftAttachmentPins(s1.cache, drafts, 'omni', [att]);
    const pinnedAfterSend = await s1.cache.getBlob(expectedId);
    assert.deepEqual([...(pinnedAfterSend?.pinRefs ?? [])].sort(), ['op:msg-op-1', `op:${uploadOp.clientOpId}`].sort());
    drafts.dispose();
    s1.close();

    // Reload offline with a brand-new bus (empty pendingSends) and reply to the queued parent.
    const s2 = await openSession({ factory: fake.factory, instanceId: 'inst_m23', transport: base });
    await waitUntil(() => s2.state.sync.peek().phase === 'offline', 's2 offline');
    const bus2 = swarmBus.acquireSwarmBus(makeDocStub(), s2.ac.signal);
    assert.equal(bus2.pendingSends.peek().length, 0);
    const reply = await swarmBus.enqueueSwarmMessage(s2.state, bus2, {
      text: 'Follow-up reply',
      replyTo: 'msg-msg-op-1',
      clientOpId: 'msg-op-2',
      author: 'human:alice',
      createdAt: 11_000,
    });
    assert.deepEqual(reply.dependsOn, ['msg-op-1'], 'reply must resolve queued parent from state.outbox after reload');

    // Stage + send + cancel a separate message -> orphaned blob.upload & staged blob are deleted.
    const cancelBytes = new Uint8Array([4, 3, 2, 1]);
    const cancelAtt = await wb.stageDraftAttachment({
      state: s2.state,
      cache: s2.cache,
      file: new File([cancelBytes], 'cancel.png', { type: 'image/png' }),
      draftKey: 'thread:x',
    });
    const drafts2 = wb.createDraftStore({ loadSync: () => ({}), save: () => {} });
    await swarmBus.enqueueSwarmMessage(s2.state, bus2, {
      text: 'Will cancel',
      clientOpId: 'msg-op-cancel',
      attachments: [cancelAtt],
    });
    await wb.releaseDraftAttachmentPins(s2.cache, drafts2, 'thread:x', [cancelAtt]);
    const cancelled = await s2.state.cancelQueued('msg-op-cancel');
    assert.equal(cancelled.ok, true);
    assert.equal(await s2.cache.getBlob(cancelAtt.blobId), null, 'cancelled message releases orphaned staged blob');
    drafts2.dispose();
    s2.close();

    // Reload online; simulate mid-flight drop on parent commit AFTER server commits -> probeOp avoids duplicate wake.
    const liveBase = memMod.createMemoryTransport();
    const order: string[] = [];
    const wakeEvents: string[] = [];
    const committedSeq = new Map<string, number>();
    let droppedParent = false;
    const wrapped: import('@imp/core/state').SyncTransport = {
      connect: (c, cb, sig) => liveBase.connect(c, cb, sig),
      read: (sid, q, sig) => liveBase.read(sid, q, sig),
      async commit(req, sig) {
        order.push(`commit:${req.clientOpId}`);
        const res = await liveBase.commit(req, sig);
        if (res.ok) {
          committedSeq.set(req.clientOpId, res.headSeq);
          for (const op of req.ops) {
            if ('EmitEvent' in op && op.EmitEvent.kind === 'message') {
              wakeEvents.push(`${String(op.EmitEvent.payload?.['message_id'] ?? '')}->${op.EmitEvent.target}`);
            }
          }
          if (req.clientOpId === 'msg-op-1' && !droppedParent) {
            droppedParent = true;
            return { ok: false, kind: 'network', message: 'dropped after commit', sent: true };
          }
        }
        return res;
      },
      async probeOp(_sid, clientOpId) {
        order.push(`probe:${clientOpId}`);
        const seq = committedSeq.get(clientOpId);
        return seq !== undefined ? { status: 'committed', seq, headSeq: seq } : { status: 'not_found' };
      },
    };
    const s3 = await openSession({ factory: fake.factory, instanceId: 'inst_m23', transport: wrapped });
    await waitUntil(() => s3.state.sync.peek().phase === 'live', 's3 live');
    // Even while live, a message still waiting on an unacked blob.upload suppresses optimistic wake.
    assert.equal(
      swarm.canRecordOptimisticWake(s3.state, 'human:alice', { clientOpId: 'msg-op-3', attachments: [att] }),
      false,
    );
    assert.deepEqual(swarm.filterLiveOptimisticWakes(s3.state, [{ messageId: 'msg-msg-op-1' }]), []);

    s3.state.registerActionExecutor(
      wb.ACTION_BLOB_UPLOAD,
      wb.createBlobUploadExecutor({
        getLastSeq: () => s3.state.sync.peek().lastSeq,
        async uploadBlob(file) {
          const bytes = new Uint8Array(await file.arrayBuffer());
          const id = sha256(bytes);
          order.push(`upload:${id}`);
          return { blobId: id, name: file.name, mime: file.type, size: file.size };
        },
      }),
    );
    await waitUntil(() => s3.state.outbox.peek().length === 0, 'm23 outbox drained');
    await waitUntil(async () => (await s3.cache.getBlob(expectedId))?.pinned === 0, 'blob unpinned');
    assert.deepEqual(order, [
      `upload:${expectedId}`,
      'commit:msg-op-1',
      'probe:msg-op-1',
      'commit:msg-op-2',
    ]);
    assert.deepEqual(
      wakeEvents,
      ['msg-msg-op-1->msg-msg-op-1', 'msg-msg-op-2->msg-msg-op-1'],
      'single message event/wake per queued send',
    );
    const finalBlob = await s3.cache.getBlob(expectedId);
    assert.equal(finalBlob?.state, 'cached');
    assert.equal(finalBlob?.pinned, 0);
    assert.deepEqual(finalBlob?.pinRefs, []);
    s3.close();
  });

  it('4. M2.4: feedback.submit pins screenshots with zero base64 in outbox, survives reload, dedups on drop, and cleans up blobs', async () => {
    const fake = makeFakeIdb();
    const offTr = memMod.createMemoryTransport();
    offTr.setFaults({ offline: true });
    const imgBytes = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 42]);
    const dataUrl = `data:image/png;base64,${imgBytes.toString('base64')}`;
    const imgId = sha256(imgBytes);

    const s1 = await openSession({ factory: fake.factory, instanceId: 'inst_fb', transport: offTr });
    const entry = await wbFeedback.enqueueFeedbackSubmit({
      state: s1.state,
      cache: s1.cache,
      req: {
        clientOpId: 'fb-op-1',
        title: 'Offline bug report',
        body: 'Button clipped',
        images: [{ name: 'viewport.png', data_url: dataUrl }],
        context: null,
      },
    });
    assert.equal(entry.action?.kind, 'feedback.submit');
    assert.deepEqual(entry.blobRefs, [imgId]);
    assert.equal(JSON.stringify(entry).includes('data:image/png'), false, 'no base64 bloat in outbox');
    const pinned = await s1.cache.getBlob(imgId);
    assert.equal(pinned?.pinned, 1);
    assert.deepEqual(pinned?.pinRefs, ['op:fb-op-1']);

    // Cancel releases a separate feedback's pinned screenshot.
    const cBytes = Buffer.from([1, 2, 3, 99]);
    const cId = sha256(cBytes);
    await wbFeedback.enqueueFeedbackSubmit({
      state: s1.state,
      cache: s1.cache,
      req: {
        clientOpId: 'fb-op-cancel',
        title: 'Discard me',
        body: '',
        images: [{ name: 'c.png', data_url: `data:image/png;base64,${cBytes.toString('base64')}` }],
        context: null,
      },
    });
    await s1.state.cancelQueued('fb-op-cancel');
    assert.equal(await s1.cache.getBlob(cId), null);
    s1.close();

    // Reload online: first POST hits server then drops; probeOp reports committed -> zero duplicate POST.
    const liveBase = memMod.createMemoryTransport();
    const received: Array<{ body: Record<string, unknown>; idem: string | null }> = [];
    const committed = new Set<string>();
    const wrapped: import('@imp/core/state').SyncTransport = {
      connect: (c, cb, sig) => liveBase.connect(c, cb, sig),
      read: (sid, q, sig) => liveBase.read(sid, q, sig),
      commit: (req, sig) => liveBase.commit(req, sig),
      async probeOp(_sid, id) {
        return committed.has(id) ? { status: 'committed', seq: 0, headSeq: 0 } : { status: 'not_found' };
      },
    };
    const backend = wb.createHttpWorkbenchBackend(async (_url, init) => {
      const body = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
      const hdrs = new Headers(init?.headers);
      received.push({ body, idem: hdrs.get('idempotency-key') });
      committed.add(String(body['client_op_id']));
      throw new TypeError('socket dropped after commit');
    });
    const s2 = await openSession({ factory: fake.factory, instanceId: 'inst_fb', transport: wrapped });
    s2.state.registerActionExecutor(
      wb.ACTION_FEEDBACK_SUBMIT,
      wbFeedback.createFeedbackSubmitExecutor({
        submit: (req) => backend.submitFeedback(req),
        getLastSeq: () => s2.state.sync.peek().lastSeq,
      }),
    );
    await waitUntil(() => s2.state.outbox.peek().length === 0, 'feedback drained via probeOp');
    await waitUntil(async () => (await s2.cache.getBlob(imgId)) === null, 'feedback screenshot blob cleaned up');
    assert.equal(received.length, 1, 'mid-flight drop must not duplicate feedback POST');
    assert.equal(received[0]?.idem, 'fb-op-1');
    assert.equal(received[0]?.body['client_op_id'], 'fb-op-1');
    assert.deepEqual(received[0]?.body['images'], [{ name: 'viewport.png', data_url: dataUrl }]);
    s2.close();
  });

  it('5. M2.4: reactions use UUIDv7 + coalesceKey toggle collapse and chain onto queued messages across reload', async () => {
    const fake = makeFakeIdb();
    const base = memMod.createMemoryTransport();
    const existingPk = swarmEmoji.reactionRowPk('msg-existing', 'human:alice', '❤️');
    await base.commit({
      storeId: 'default',
      clientOpId: 'seed-rx',
      preconditions: [],
      ops: [{
        TablePut: {
          table: 'message_reactions',
          pk: existingPk,
          values: {
            id: existingPk, message_id: 'msg-existing', actor: 'human:alice',
            reaction_key: '❤️', label: '', image_url: '', source: 'local', external_id: '', created_at: 100,
          },
          silent: false,
        },
      }],
    }, new AbortController().signal);

    const s1 = await openSession({ factory: fake.factory, instanceId: 'inst_rx', transport: base });
    await waitUntil(() => s1.state.sync.peek().phase === 'live', 's1 live');
    const guarded = widgetsMod.wrapCapabilityState(
      s1.state as unknown as import('@imp/core/mount').UiState,
      () => swarm.SWARM_FEED_MANIFEST.capabilities,
      'widget:swarm.feed',
    );
    const rx = swarmRx.createSwarmReactionsController({
      host: makeHostStub(),
      state: guarded,
      getSelfId: () => 'alice',
      signal: s1.ac.signal,
    });
    await waitUntil(() => s1.state.row('message_reactions', existingPk).peek() !== undefined, 'seeded rx loaded');

    base.setFaults({ offline: true });
    await waitUntil(() => s1.state.sync.peek().phase === 'offline', 's1 offline');

    const bus = swarmBus.acquireSwarmBus(makeDocStub(), s1.ac.signal);
    await swarmBus.enqueueSwarmMessage(guarded, bus, { text: 'Queue me', clientOpId: 'qmsg-1', createdAt: 500 });

    // Toggle ON then OFF on queued message -> annihilates cleanly to 0 entries.
    assert.equal(await rx.toggle('msg-qmsg-1', '👍'), true);
    const rxOn = s1.state.outbox.peek().find((e) => e.coalesceKey === 'rx:msg-qmsg-1:👍');
    assert.ok(rxOn);
    assert.match(rxOn.clientOpId, UUIDV7_RE);
    assert.equal(rxOn.mergePolicy, 'additive');
    assert.deepEqual(rxOn.preconditions, []);
    assert.deepEqual(rxOn.dependsOn, ['qmsg-1']);
    assert.equal(await rx.toggle('msg-qmsg-1', '👍'), false);
    assert.equal(s1.state.outbox.peek().some((e) => e.coalesceKey === 'rx:msg-qmsg-1:👍'), false);

    // Keep one reaction on queued message.
    assert.equal(await rx.toggle('msg-qmsg-1', '🚀'), true);
    const rocketOp = s1.state.outbox.peek().find((e) => e.coalesceKey === 'rx:msg-qmsg-1:🚀')!;
    assert.deepEqual(rocketOp.dependsOn, ['qmsg-1']);

    // Toggle OFF then ON on existing server reaction -> coalesces into 1 TablePut entry.
    assert.equal(await rx.toggle('msg-existing', '❤️'), false);
    assert.equal(await rx.toggle('msg-existing', '❤️'), true);
    const heartOps = s1.state.outbox.peek().filter((e) => e.coalesceKey === 'rx:msg-existing:❤️');
    assert.equal(heartOps.length, 1);
    assert.ok('TablePut' in heartOps[0]!.ops[0]!);
    s1.close();

    // Reload online and verify message commits strictly before its reaction, with zero 👍 commits.
    base.clearFaults();
    const order: string[] = [];
    const wrapped: import('@imp/core/state').SyncTransport = {
      connect: (c, cb, sig) => base.connect(c, cb, sig),
      read: (sid, q, sig) => base.read(sid, q, sig),
      async commit(req, sig) {
        const op0 = req.ops[0]!;
        if ('PutNode' in op0) order.push(`msg:${op0.PutNode.id}`);
        else if ('TablePut' in op0) order.push(`rx:${String(op0.TablePut.values['reaction_key'])}`);
        else order.push(`other:${req.clientOpId}`);
        return base.commit(req, sig);
      },
    };
    const s2 = await openSession({ factory: fake.factory, instanceId: 'inst_rx', transport: wrapped });
    await waitUntil(() => s2.state.outbox.peek().length === 0, 'rx outbox drained');
    assert.ok(order.indexOf('msg:msg-qmsg-1') >= 0);
    assert.ok(order.indexOf('msg:msg-qmsg-1') < order.indexOf('rx:🚀'));
    assert.equal(order.includes('rx:👍'), false);
    assert.equal(order.filter((x) => x === 'rx:❤️').length, 1);
    s2.close();
  });

  it('6. M2.4: channel.create + in-place rename rewrites queued posts, chains drain, and CAS channel.update pauses in conflict', async () => {
    const fake = makeFakeIdb();
    const base = memMod.createMemoryTransport();
    base.setFaults({ offline: true });

    const s1 = await openSession({ factory: fake.factory, instanceId: 'inst_ch', transport: base });
    await waitUntil(() => s1.state.sync.peek().phase === 'offline', 's1 offline');
    const failBase = swarm.createChannelsApiClient({ fetchFn: async () => { throw new TypeError('offline'); } });
    const api = swarm.wrapChannelsApiWithOutbox(failBase, s1.state, swarm.channelRecordToNode);

    const created = await api.createChannel({ name: 'draft-ch', description: 'v1' });
    assert.equal(created.ok, true);
    assert.equal(s1.state.node('channel:draft-ch').peek()?.id, 'channel:draft-ch');
    const createOpId = s1.state.outbox.peek().find((e) => e.action?.kind === 'channel.create')!.clientOpId;

    const bus = swarmBus.acquireSwarmBus(makeDocStub(), s1.ac.signal);
    const post = await swarmBus.enqueueSwarmMessage(s1.state, bus, {
      text: 'First post in new channel',
      channel: 'draft-ch',
      clientOpId: 'ch-msg-1',
    });
    assert.deepEqual(post.dependsOn, [createOpId]);

    // Editing an unsent channel.create renames in place and rewrites queued dependent message.
    const renamed = await api.updateChannel('draft-ch', { name: 'launch', description: 'v2' });
    assert.equal(renamed.ok, true);
    const editedPost = s1.state.outbox.peek().find((e) => e.clientOpId === 'ch-msg-1')!;
    const put = editedPost.ops.find((o) => 'PutNode' in o) as { PutNode: { tags: string[]; body: Record<string, unknown> } };
    assert.ok(put.PutNode.tags.includes('channel:launch'));
    assert.equal(put.PutNode.tags.includes('channel:draft-ch'), false);
    assert.equal(put.PutNode.body['channel'], 'launch');

    // Renaming an existing server channel offline is rejected without enqueueing.
    const denyRename = await api.updateChannel('ops', { name: 'ops-2', expected_version: 3 });
    assert.equal(denyRename.ok, false);

    // Two offline description-only updates coalesce and preserve original expected_version.
    assert.equal((await api.updateChannel('ops', { description: 'first', expected_version: 3 })).ok, true);
    assert.equal((await api.updateChannel('ops', { description: 'second', expected_version: 4 })).ok, true);
    const updOps = s1.state.outbox.peek().filter((e) => e.action?.kind === 'channel.update');
    assert.equal(updOps.length, 1);
    assert.deepEqual(updOps[0]?.action?.payload, { id: 'ops', description: 'second', expected_version: 3 });
    s1.close();

    // Reload online: channel.create drains before ch-msg-1; stale ops update pauses in conflict.
    base.clearFaults();
    const order: string[] = [];
    const wrapped: import('@imp/core/state').SyncTransport = {
      connect: (c, cb, sig) => base.connect(c, cb, sig),
      read: (sid, q, sig) => base.read(sid, q, sig),
      async commit(req, sig) {
        order.push(`commit:${req.clientOpId}`);
        return base.commit(req, sig);
      },
    };
    const liveApi = swarm.createChannelsApiClient({
      fetchFn: async (input, init) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        const body = init?.body ? JSON.parse(String(init.body)) as Record<string, unknown> : {};
        if (method === 'POST' && url === '/api/channels') {
          assert.equal(new Headers(init?.headers).get('idempotency-key'), body['client_op_id']);
          order.push(`create:${String(body['name'])}:${String(body['description'])}`);
          return jsonRes(201, {
            ok: true,
            channel: { id: body['name'], label: body['name'], description: body['description'], source: 'user', editable: true, version: 1, created_at: 1, updated_at: 1 },
          });
        }
        if (method === 'PATCH' && url === '/api/channels/ops') {
          order.push(`patch:ops:v${String(body['expected_version'])}`);
          return jsonRes(409, { ok: false, code: 'E_CAS_CONFLICT', error: 'channel version conflict: expected 3, got 7' });
        }
        if (method === 'GET' && url === '/api/channels/ops') {
          return jsonRes(200, {
            ok: true,
            channel: { id: 'ops', label: 'ops', description: 'server desc', source: 'user', editable: true, version: 7, created_at: 1, updated_at: 9 },
          });
        }
        return jsonRes(404, { error: 'not found' });
      },
    });
    const s2 = await openSession({ factory: fake.factory, instanceId: 'inst_ch', transport: wrapped });
    swarm.registerChannelOutboxExecutors({ state: s2.state, api: liveApi, toNode: swarm.channelRecordToNode, signal: s2.ac.signal });
    await waitUntil(
      () => s2.state.outbox.peek().length === 1 && s2.state.outbox.peek()[0]?.status === 'conflict',
      'channel drain + conflict',
    );
    assert.deepEqual(order, ['create:launch:v2', 'commit:ch-msg-1', 'patch:ops:v3']);
    assert.equal(s2.state.outbox.peek()[0]?.conflict?.serverVersion, 7);
    assert.equal(s2.state.outbox.peek()[0]?.conflict?.serverFields['description'], 'server desc');

    // Retryable live create marks attempted:true so a later offline rename cannot mutate its sent client_op_id.
    const dropApi = swarm.wrapChannelsApiWithOutbox(
      swarm.createChannelsApiClient({
        fetchFn: async () => {
          base.setFaults({ offline: true });
          await waitUntil(() => s2.state.sync.peek().phase === 'offline', 'dropped offline');
          throw new TypeError('network drop');
        },
      }),
      s2.state,
      swarm.channelRecordToNode,
    );
    assert.equal((await dropApi.createChannel({ name: 'maybe-sent', description: 'a', client_op_id: 'ch-drop-1' })).ok, true);
    assert.equal((await dropApi.updateChannel('maybe-sent', { name: 'renamed-after-drop' })).ok, false);
    assert.equal(s2.state.outbox.peek().find((e) => e.clientOpId === 'ch-drop-1')?.action?.payload['name'], 'maybe-sent');
    s2.close();
  });

  it('7. M2.4: ui_read_markers coalesce monotonically, stay quiet/silent, match UTF-8 PK, and survive reload', async () => {
    assert.equal(swarm.readMarkerRowPk('human:alice', 'main'), 'rm:11:human:alice:main');
    assert.equal(swarm.readMarkerRowPk('human:é', 'channel:ops'), 'rm:8:human:é:channel:ops');

    const fake = makeFakeIdb();
    const base = memMod.createMemoryTransport();
    base.setFaults({ offline: true });

    const s1 = await openSession({ factory: fake.factory, instanceId: 'inst_rm', transport: base });
    await waitUntil(() => s1.state.sync.peek().phase === 'offline', 's1 offline');

    await swarm.enqueueReadMarker(s1.state, { principal: 'alice', scopeKey: 'main', lastReadSeq: 5 });
    await swarm.enqueueReadMarker(s1.state, { principal: 'alice', scopeKey: 'main', lastReadSeq: 12 });
    assert.equal(await swarm.enqueueReadMarker(s1.state, { principal: 'alice', scopeKey: 'main', lastReadSeq: 8 }), null);

    // Also exercise attachReadMarkerSync from ThreadReadStore cursor advances (ignoring initial seed).
    const bus = swarmBus.acquireSwarmBus(makeDocStub(), s1.ac.signal);
    const chRead = swarmHist.acquireChannelReadStore(bus);
    const thRead = swarmStatus.acquireThreadReadStore(bus);
    swarm.attachReadMarkerSync({
      state: s1.state,
      channelRead: chRead,
      threadRead: thRead,
      getViewerUserName: () => 'alice',
      signal: s1.ac.signal,
    });
    thRead.seed({ storeId: 'default', messagesById: new Map(), headSeq: 1, complete: true });
    thRead.markThreadRead('msg-t1', [{ id: 'r-1', seq: 20, author: 'agent:lead', pending: false }]);
    thRead.markThreadRead('msg-t1', [{ id: 'r-2', seq: 35, author: 'agent:lead', pending: false }]);
    await waitUntil(() => {
      const e = s1.state.outbox.peek().find((x) => x.coalesceKey === 'read:thread:msg-t1');
      const op = e?.ops[0];
      return Boolean(op && 'TablePut' in op && op.TablePut.values['last_read_seq'] === 35);
    }, 'thread read marker coalesced');

    assert.equal(s1.state.outbox.peek().length, 2);
    assert.equal(s1.state.sync.peek().pendingCount, 2);
    assert.equal(s1.state.sync.peek().visiblePendingCount, 0, 'quiet read markers excluded from visiblePendingCount');
    assert.deepEqual(s1.state.local('persisted', 'swarm.read.v1', {}).peek(), { main: 12, 'thread:msg-t1': 35 });
    await new Promise((r) => setTimeout(r, 20));
    s1.close();

    base.clearFaults();
    const puts: Array<{ pk: unknown; seq: unknown; silent: unknown }> = [];
    const wrapped: import('@imp/core/state').SyncTransport = {
      connect: (c, cb, sig) => base.connect(c, cb, sig),
      read: (sid, q, sig) => base.read(sid, q, sig),
      async commit(req, sig) {
        const op = req.ops[0]!;
        if ('TablePut' in op && op.TablePut.table === 'ui_read_markers') {
          puts.push({ pk: op.TablePut.pk, seq: op.TablePut.values['last_read_seq'], silent: op.TablePut.silent });
        }
        return base.commit(req, sig);
      },
    };
    const s2 = await openSession({ factory: fake.factory, instanceId: 'inst_rm', transport: wrapped });
    await waitUntil(() => s2.state.outbox.peek().length === 0, 'read markers drained');
    assert.deepEqual(puts, [
      { pk: 'rm:11:human:alice:main', seq: 12, silent: true },
      { pk: 'rm:11:human:alice:thread:msg-t1', seq: 35, silent: true },
    ]);
    assert.deepEqual(s2.state.local('persisted', 'swarm.read.v1', {}).peek(), { main: 12, 'thread:msg-t1': 35 });
    s2.close();
  });

  it('8. M2.5: task.{create,update,decide,proposal_resolve} chain causally across reload and pause CAS/cycle in conflict', async () => {
    const fake = makeFakeIdb();
    const base = memMod.createMemoryTransport();
    base.setFaults({ offline: true });
    const offClient = { fetch: async () => { throw new TypeError('offline'); } };

    const s1 = await openSession({ factory: fake.factory, instanceId: 'inst_tk', transport: base });
    await waitUntil(() => s1.state.sync.peek().phase === 'offline', 's1 offline');

    const bus = swarmBus.acquireSwarmBus(makeDocStub(), s1.ac.signal);
    await swarmBus.enqueueSwarmMessage(s1.state, bus, { text: 'Origin ask', clientOpId: 'orig-1' });

    const parent = await tasksMod.submitTaskCreate({
      client: offClient,
      outbox: s1.state,
      input: { title: 'Parent', origin_message_id: 'msg-orig-1', tags: ['area:ui', 'wl:secret'] },
    });
    assert.match(parent.taskId!.slice(5), UUIDV7_RE);
    assert.deepEqual(parent.entry?.dependsOn, ['orig-1']);
    assert.deepEqual((parent.entry?.action?.payload['body'] as Record<string, unknown>)['tags'], ['area:ui']);

    const child = await tasksMod.submitTaskCreate({
      client: offClient,
      outbox: s1.state,
      input: { title: 'Child', parent_id: parent.taskId!, depends_on: [parent.taskId!] },
    });
    assert.deepEqual(child.entry?.dependsOn, [parent.clientOpId]);

    // Coalesced PATCH updates preserve initial expected_version and strip wl:* tags.
    await tasksMod.submitTaskUpdate({
      client: offClient,
      outbox: s1.state,
      taskId: 't-cas',
      input: { expected_version: 2, status: 'in_progress', add_tags: ['urgent', 'wl:skip'] },
    });
    await tasksMod.submitTaskUpdate({
      client: offClient,
      outbox: s1.state,
      taskId: 't-cas',
      input: { expected_version: 3, priority: 0 },
    });
    // Dependent decide on t-cas must stay blocked when t-cas pauses in conflict.
    const blockedDecide = await tasksMod.submitTaskDecide({
      client: offClient,
      outbox: s1.state,
      taskId: 't-cas',
      input: { action: 'resolve', decision_id: 'd-cas', answer: 'Wait', expected_version: 3 },
    });

    // Cycle-producing link update pauses in conflict.
    await tasksMod.submitTaskUpdate({
      client: offClient,
      outbox: s1.state,
      taskId: 't-cyc',
      input: { expected_version: 1, add_depends_on: ['t-cyc-child'] },
    });

    // Unrelated decide & proposal_resolve still commit cleanly.
    await tasksMod.submitTaskDecide({
      client: offClient,
      outbox: s1.state,
      taskId: 't-ok',
      input: { action: 'resolve', decision_id: 'd-1', answer: 'Ship', expected_version: 5 },
    });
    await tasksMod.submitTaskProposalResolve({
      client: offClient,
      outbox: s1.state,
      proposalId: 'prop-1',
      input: { action: 'accept', expected_version: 2, member_ids: [parent.taskId!] },
    });

    // Also verify tasks:* cache markPagesStale and stripDeletedNode.
    const listKey = tasksMod.tasksListPageKey(tasksMod.tasksListFilterKey(false), 500, null);
    await s1.cache.putPage({
      key: listKey,
      scopeKey: tasksMod.tasksListScopeKey(tasksMod.tasksListFilterKey(false)),
      kind: 'tasks',
      payload: { ok: true, tasks: [{ id: 't-del' }, { id: 't-keep' }], proposals: [] },
    });
    await s1.cache.putPage({
      key: tasksMod.tasksDetailCacheKey('t-del'),
      scopeKey: 'tasks:detail',
      kind: 'tasks',
      payload: { ok: true, task: { id: 't-del' } },
    });
    await s1.cache.putPage({
      key: tasksMod.tasksDetailCacheKey('t-keep'),
      scopeKey: 'tasks:detail',
      kind: 'tasks',
      payload: { ok: true, task: { id: 't-keep' } },
    });
    await s1.cache.markPagesStale();
    assert.equal((await s1.cache.getPage(listKey))?.stale, true);
    assert.equal((await s1.cache.getPage('tasks:detail:t-keep'))?.stale, true);
    await s1.cache.stripDeletedNode('t-del');
    assert.equal(await s1.cache.getPage('tasks:detail:t-del'), null);
    assert.deepEqual(
      (await s1.cache.getPage<{ tasks: Array<{ id: string }> }>(listKey))?.payload.tasks,
      [{ id: 't-keep' }],
    );
    s1.close();

    // Reload online and drain.
    base.clearFaults();
    const order: string[] = [];
    const wrapped: import('@imp/core/state').SyncTransport = {
      connect: (c, cb, sig) => base.connect(c, cb, sig),
      read: (sid, q, sig) => base.read(sid, q, sig),
      async commit(req, sig) {
        order.push(`msg:${req.clientOpId}`);
        return base.commit(req, sig);
      },
    };
    const mkDetail = (id: string, version: number) => ({
      ok: true,
      store_id: 'default',
      task: { id, title: id, status: 'todo', priority: 2, tags: ['task', 'status:todo'], version, updated_at: 10 },
      ancestors: [], children: [], origins: [], prerequisites: [], readiness: { ready: true, unblocks_count: 0 }, timeline: [],
    });
    const s2 = await openSession({ factory: fake.factory, instanceId: 'inst_tk', transport: wrapped });
    tasksMod.registerTaskOutboxExecutors({
      state: s2.state,
      signal: s2.ac.signal,
      client: {
        fetch: async (url, init) => {
          const method = init?.method ?? 'GET';
          const body = init?.body ? JSON.parse(String(init.body)) as Record<string, unknown> : {};
          if (method !== 'GET') {
            assert.equal(new Headers(init?.headers).get('idempotency-key'), body['client_op_id']);
          }
          if (method === 'POST' && url === '/api/tasks') {
            order.push(`create:${String(body['id'])}`);
            return jsonRes(201, { ok: true, task: { id: body['id'] } });
          }
          if (method === 'PATCH' && url === '/api/tasks/t-cas') {
            assert.equal(body['expected_version'], 2);
            assert.equal(body['status'], 'in_progress');
            assert.equal(body['priority'], 0);
            assert.deepEqual(body['add_tags'], ['urgent']);
            order.push('patch:t-cas');
            return jsonRes(409, { ok: false, code: 'E_CAS_CONFLICT', error: 'CAS version conflict on t-cas' });
          }
          if (method === 'POST' && url === '/api/tasks/t-cyc/link') {
            order.push('link:t-cyc');
            return jsonRes(409, { ok: false, error: 'depends_on cycle detected' });
          }
          if (method === 'POST' && url === '/api/tasks/t-ok/decide') {
            assert.equal(body['expected_version'], 5);
            order.push('decide:t-ok');
            return jsonRes(200, { ok: true });
          }
          if (method === 'POST' && url === '/api/tasks/proposals/prop-1/resolve') {
            assert.equal(body['expected_version'], 2);
            order.push('prop:prop-1');
            return jsonRes(200, { ok: true });
          }
          if (method === 'GET' && url === '/api/tasks/t-cas') return jsonRes(200, mkDetail('t-cas', 9));
          if (method === 'GET' && url === '/api/tasks/t-cyc') return jsonRes(200, mkDetail('t-cyc', 1));
          return jsonRes(404, { error: 'unexpected ' + method + ' ' + url });
        },
      },
    });

    await waitUntil(() => {
      const ob = s2.state.outbox.peek();
      return ob.length === 3 && ob.filter((e) => e.status === 'conflict').length === 2;
    }, 'tasks drained with 2 conflicts + 1 blocked dependent');
    assert.deepEqual(order, [
      'msg:orig-1',
      `create:${parent.taskId}`,
      `create:${child.taskId}`,
      'patch:t-cas',
      'link:t-cyc',
      'decide:t-ok',
      'prop:prop-1',
    ]);
    const ob = s2.state.outbox.peek();
    const casCf = ob.find((e) => e.action?.payload['id'] === 't-cas' && e.status === 'conflict')!;
    assert.equal(casCf.conflict?.serverVersion, 9);
    assert.match(casCf.conflict?.reason ?? '', /CAS version conflict/);
    const cycCf = ob.find((e) => e.action?.payload['id'] === 't-cyc')!;
    assert.equal(cycCf.status, 'conflict');
    assert.match(cycCf.conflict?.reason ?? '', /cycle detected/);
    const held = ob.find((e) => e.clientOpId === blockedDecide.clientOpId)!;
    assert.equal(held.status, 'queued');
    s2.close();
  });
});
