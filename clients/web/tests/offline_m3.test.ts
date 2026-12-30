// Offline M3.1-M3.3 deterministic unit tests (specs/offline.md).
// Covers sync-chip formatting, conflict diff/rebase, IdbStorage.stats(), Clear offline cache,
// QuotaExceededError cascade + rollback, mid-flight drop probeOp, E_OFFLINE_ONE_WAY gating,
// and 401 AUTH_EXPIRED (preserving IDB + principal isolation) vs sibling-safe Sign out wipe.

import assert from 'node:assert/strict';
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
  swMod,
  dispatchMod,
  doorsMod,
  memMod,
  wb,
  wbSettings,
  swarmOutbox,
  swarmCh,
  swarmAgentCrud,
  s2t,
] = await Promise.all([
  import('@imp/core/idb'),
  import('@imp/core/state'),
  import('@imp/core/sw'),
  import('@imp/core/dispatch'),
  import('@imp/core/doors'),
  import('@imp/core/transports/memory'),
  import('../../../packages/workbench/ui/index.ts'),
  import('../../../packages/workbench/ui/settings.ts'),
  import('../../../packages/swarm/ui/outbox.ts'),
  import('../../../packages/swarm/ui/channel_crud.ts'),
  import('../../../packages/swarm/ui/agent_crud.ts'),
  import('../../../packages/speech2text/ui/dictation.ts'),
]);

import type { OutboxEntry } from '../core/idb.ts';
import type { InboundSyncEvent, SyncStatus, SyncTransport, TransportCommitResult } from '../core/state.ts';

type StoreBag = { keyPath: string | null; idx: Map<string, string>; rows: Map<string, unknown> };

function makeFakeIdb() {
  const dbs = new Map<string, { stores: Map<string, StoreBag>; conns: Set<IDBDatabase> }>();
  let quotaFailStore: string | null = null;
  let quotaFailRemaining = 0;

  const mkReq = <T>(run: () => T, onDone: () => void, onFail: (err: DOMException) => void): IDBRequest<T> => {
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
        onDone();
      } catch (e) {
        const de = e instanceof DOMException ? e : new DOMException(String(e), 'UnknownError');
        req.error = de;
        req.onerror?.(new Event('error'));
        onFail(de);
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
      const req = {
        result: undefined as unknown as IDBDatabase,
        error: null as DOMException | null,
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
          transaction(names: string | string[], mode: IDBTransactionMode = 'readonly') {
            const list = Array.isArray(names) ? names : [names];
            // Snapshot rows for atomic rollback on aborted readwrite transactions (like real IDB).
            const backup = mode === 'readwrite'
              ? new Map(list.map((n) => [n, new Map(dbEntry.stores.get(n)!.rows)]))
              : null;
            let pending = 0;
            let settled = false;
            const tx = {
              error: null as DOMException | null,
              oncomplete: null as ((ev: Event) => void) | null,
              onerror: null as ((ev: Event) => void) | null,
              onabort: null as ((ev: Event) => void) | null,
              objectStore(sn: string) {
                if (!list.includes(sn)) throw new Error(`store ${sn} not in tx`);
                const st = dbEntry.stores.get(sn)!;
                const done = () => {
                  if (--pending === 0 && !settled) {
                    queueMicrotask(() => {
                      if (pending === 0 && !settled) {
                        settled = true;
                        tx.oncomplete?.(new Event('complete'));
                      }
                    });
                  }
                };
                const fail = (err: DOMException) => {
                  pending--;
                  if (settled) return;
                  settled = true;
                  if (backup) {
                    for (const [bn, rows] of backup) dbEntry.stores.get(bn)!.rows = rows;
                  }
                  tx.error = err;
                  tx.onabort?.(new Event('abort'));
                };
                const wrap = <T>(fn: () => T) => { pending++; return mkReq(fn, done, fail); };
                return {
                  get: (k: unknown) => wrap(() => structuredClone(st.rows.get(String(k)))),
                  getAll: () => wrap(() => [...st.rows.values()].map((v) => structuredClone(v))),
                  getAllKeys: () => wrap(() => [...st.rows.keys()]),
                  put: (v: unknown, explicitKey?: unknown) => wrap(() => {
                    if (settled) throw new DOMException('Transaction aborted', 'AbortError');
                    if (quotaFailStore === sn && quotaFailRemaining > 0) {
                      quotaFailRemaining--;
                      throw new DOMException('Disk quota exceeded', 'QuotaExceededError');
                    }
                    const key = st.keyPath !== null
                      ? (v as Record<string, unknown>)[st.keyPath]
                      : explicitKey;
                    st.rows.set(String(key), structuredClone(v));
                    return key;
                  }),
                  delete: (k: unknown) => wrap(() => { if (!settled) st.rows.delete(String(k)); }),
                  clear: () => wrap(() => { if (!settled) st.rows.clear(); }),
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
              if (pending === 0 && !settled) {
                settled = true;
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
        req.onsuccess?.(new Event('success'));
      });
      return req as unknown as IDBOpenDBRequest;
    },
  } as unknown as IDBFactory;

  return {
    factory,
    dbs,
    failQuota(store: string | null, count: number) {
      quotaFailStore = store;
      quotaFailRemaining = count;
    },
  };
}

function makeFakeStorage(): Storage {
  const m = new Map<string, string>();
  return {
    get length() { return m.size; },
    clear() { m.clear(); },
    getItem: (k: string) => m.get(k) ?? null,
    key: (i: number) => [...m.keys()][i] ?? null,
    removeItem: (k: string) => { m.delete(k); },
    setItem: (k: string, v: string) => { m.set(k, String(v)); },
  };
}

function makeFakeCaches(): CacheStorage {
  const buckets = new Map<string, Map<string, Response>>();
  const keyOf = (r: RequestInfo | URL): string => typeof r === 'string' ? r : r instanceof URL ? r.href : r.url;
  return {
    async has(name: string) { return buckets.has(name); },
    async keys() { return [...buckets.keys()]; },
    async delete(name: string) { return buckets.delete(name); },
    async open(name: string) {
      let b = buckets.get(name);
      if (!b) buckets.set(name, b = new Map());
      const bag = b;
      return {
        async match(req: RequestInfo | URL) { return bag.get(keyOf(req))?.clone(); },
        async put(req: RequestInfo | URL, res: Response) { bag.set(keyOf(req), res.clone()); },
        async delete(req: RequestInfo | URL) { return bag.delete(keyOf(req)); },
        async keys() { return [...bag.keys()].map((u) => new Request(u)); },
      } as unknown as Cache;
    },
    async match() { return undefined; },
  } as unknown as CacheStorage;
}

function baseSync(over: Partial<SyncStatus> = {}): SyncStatus {
  return {
    phase: 'live',
    storeId: 'default',
    storeUid: 'u1',
    schemaVersion: 1,
    lastSeq: 10,
    lastTxSeq: 10,
    pendingCount: 0,
    visiblePendingCount: 0,
    conflictCount: 0,
    unknownCount: 0,
    failedCount: 0,
    authRequired: false,
    uiUpdateAvailable: false,
    lastSyncedAt: null,
    storageDegraded: false,
    ...over,
  };
}

function makeOp(over: Partial<OutboxEntry> & { clientOpId: string }): OutboxEntry {
  return {
    storeId: 'default',
    door: 'two-way',
    dependsOn: [],
    preconditions: [],
    ops: [],
    baseSnapshot: {},
    status: 'queued',
    attempts: 0,
    createdAt: 1_000,
    ...over,
  };
}

const flush = (ms = 15) => new Promise<void>((r) => setTimeout(r, ms));

describe('Offline M3.1–M3.3 unit tests', () => {
  it('M3.1: formats quiet sync chip states, conflict diffs, dependents & nested expected_version rebase', () => {
    const now = 1_700_000_000_000;
    assert.equal(wb.MAX_TOP_STATUS_SLOTS, 2);
    // Healthy (including quiet-only read markers) stays hidden.
    assert.equal(wb.formatSyncChipState(baseSync(), now), null);
    assert.equal(wb.formatSyncChipState(baseSync({ pendingCount: 3, visiblePendingCount: 0 }), now), null);

    // Offline never synced vs synced 12m ago + queued writes.
    const off0 = wb.formatSyncChipState(baseSync({ phase: 'offline' }), now)!;
    assert.equal(off0.fullLabel, 'Offline');
    assert.equal(off0.compactLabel, 'Offline');
    assert.equal(off0.needsTick, false);
    assert.equal(off0.badgeCount, 0);

    const off12 = wb.formatSyncChipState(
      baseSync({ phase: 'offline', lastSyncedAt: now - 12 * 60_000, pendingCount: 5, visiblePendingCount: 2 }),
      now,
    )!;
    assert.match(off12.fullLabel, /^Offline · updated .+ · 2 queued$/);
    assert.match(off12.compactLabel, /^Offline · 12/);
    assert.equal(off12.badgeCount, 2);
    assert.equal(off12.needsTick, true);
    assert.ok(off12.ariaLabel.includes(off12.fullLabel));

    // Reconnecting, authRequired, N pending, and N need review (persists when live).
    const rec = wb.formatSyncChipState(baseSync({ phase: 'reconnecting', visiblePendingCount: 1 }), now)!;
    assert.equal(rec.fullLabel, 'Reconnecting…');
    assert.equal(rec.spinning, true);
    const recAuth = wb.formatSyncChipState(baseSync({ phase: 'reconnecting', authRequired: true }), now)!;
    assert.equal(recAuth.tone, 'warn');
    assert.equal(recAuth.spinning, false);
    assert.match(recAuth.tooltip, /Session expired/);
    const offAuth = wb.formatSyncChipState(baseSync({ phase: 'offline', authRequired: true }), now)!;
    assert.equal(offAuth.tone, 'warn');
    assert.equal(offAuth.icon, 'alert-triangle');
    assert.match(offAuth.tooltip, /Session expired/);

    const syncing = wb.formatSyncChipState(baseSync({ phase: 'live', visiblePendingCount: 4 }), now)!;
    assert.equal(syncing.fullLabel, '4 pending');
    assert.equal(syncing.tone, 'accent');

    const review = wb.formatSyncChipState(
      baseSync({ phase: 'live', conflictCount: 1, unknownCount: 1, failedCount: 1, visiblePendingCount: 2 }),
      now,
    )!;
    assert.equal(review.fullLabel, '3 need review');
    assert.equal(review.compactLabel, '');
    assert.equal(review.badgeCount, 3);
    assert.equal(review.icon, 'alert-triangle');
    assert.equal(review.tone, 'warn');
    assert.equal(review.ariaLabel, '3 need review · 2 pending. Open Sync & Queue');
    assert.match(review.tooltip, /2 pending/);

    // Transitive dependents ignore acked items.
    const dag = [
      makeOp({ clientOpId: 'a' }),
      makeOp({ clientOpId: 'b', dependsOn: ['a'] }),
      makeOp({ clientOpId: 'c', dependsOn: ['b'] }),
      makeOp({ clientOpId: 'd', dependsOn: ['a'], status: 'acked' }),
      makeOp({ clientOpId: 'e' }),
    ];
    assert.deepEqual(wb.collectOutboxDependents(dag, 'a'), ['b', 'c']);
    assert.deepEqual(swarmOutbox.collectSwarmDependents(dag, 'a'), ['b', 'c']);

    // Conflict diffs + Keep mine rebase for channel.update (top-level) and task.update (nested body).
    const chConf = makeOp({
      clientOpId: 'ch-1',
      status: 'conflict',
      action: { kind: 'channel.update', payload: { id: 'ops', description: 'mine', expected_version: 2 } },
      conflict: { serverVersion: 5, serverFields: { id: 'ops', description: 'theirs' }, reason: 'CAS' },
    });
    assert.deepEqual(wb.buildConflictDiffRows(chConf), [{ field: 'description', local: 'mine', server: 'theirs' }]);
    const chChoice = wb.buildKeepMineChoice(chConf);
    assert.ok(typeof chChoice === 'object' && chChoice.payload?.['expected_version'] === 5);

    const taskConf = makeOp({
      clientOpId: 'tk-1',
      status: 'conflict',
      action: { kind: 'task.update', payload: { id: 't-1', body: { title: 'Local', expected_version: 2 } } },
      conflict: { serverVersion: 7, serverFields: { title: 'Server' }, reason: 'CAS' },
    });
    assert.deepEqual(wb.buildConflictDiffRows(taskConf), [{ field: 'title', local: 'Local', server: 'Server' }]);
    const tkChoice = wb.buildKeepMineChoice(taskConf);
    assert.ok(typeof tkChoice === 'object');
    assert.equal((tkChoice.payload?.['body'] as Record<string, unknown>)['expected_version'], 7);

    const delConf = makeOp({
      clientOpId: 'del-1',
      status: 'conflict',
      ops: [{ PatchNode: { id: 'n1', patch: { title: 'x' } } }],
      conflict: { serverVersion: 3, serverFields: { __deleted: true }, reason: 'deleted' },
    });
    assert.deepEqual(wb.buildConflictDiffRows(delConf), [{ field: 'status', local: 'Modified', server: 'Deleted on server' }]);
    assert.equal(wb.buildKeepMineChoice(delConf), 'keep-mine');

    // Swarm inline badge & channel/reaction helpers (SP-1: Pending live, Queued offline/parked, Needs review).
    assert.deepEqual(swarmOutbox.formatPendingBadge('queued'), { state: 'pending', label: 'Pending', tone: 'neutral' });
    assert.deepEqual(swarmOutbox.formatPendingBadge('queued', { offline: true }), { state: 'queued', label: 'Queued', tone: 'neutral' });
    assert.deepEqual(swarmOutbox.formatPendingBadge('queued', { attempts: 1 }), { state: 'queued', label: 'Queued', tone: 'neutral' });
    assert.deepEqual(swarmOutbox.formatPendingBadge('inflight'), { state: 'pending', label: 'Pending', tone: 'neutral' });
    assert.deepEqual(swarmOutbox.formatPendingBadge('conflict'), { state: 'review', label: 'Needs review', tone: 'warn' });
    assert.deepEqual(swarmOutbox.formatPendingBadge('unknown'), { state: 'review', label: 'Needs review', tone: 'warn' });
    assert.deepEqual(swarmOutbox.formatPendingBadge('failed'), { state: 'review', label: 'Needs review', tone: 'danger' });

    // iOS warm status & SW status formatting.
    assert.match(
      wbSettings.formatOfflineShellStatus({ phase: 'deferred', warmedUiVersion: 'v1', reason: 'constrained', warmedAtMs: null, assetCount: 0, decodedBytes: 0, skippedOptional: 0 }, false),
      /Low Data Mode/,
    );
    assert.match(
      wbSettings.formatOfflineShellStatus({ phase: 'failed', warmedUiVersion: 'v1', reason: 'decoded_budget_exceeded', warmedAtMs: null, assetCount: 0, decodedBytes: 0, skippedOptional: 0 }, true),
      /exceeded cache budget/,
    );
    assert.match(wbSettings.formatSwShellStatus({ phase: 'ready', uiVersion: 'abc123' }, false), /Ready for offline launch/);
    assert.match(wbSettings.formatSwShellStatus({ phase: 'skipped', uiVersion: null, reason: 'hot_reload' }, false), /hot reload/);
    assert.equal(wbSettings.matchesOfflineShellFilter('quota', false, ''), true);
    assert.equal(wbSettings.matchesOfflineShellFilter('sign out', false, ''), true);
    assert.equal(wbSettings.matchesOfflineShellFilter('', true, ''), false);
    assert.equal(wbSettings.matchesOfflineShellFilter('', false, 'models'), false);
  });

  it('M3.3: IdbStorage.stats(), Clear offline cache, clearDraftsAndStagedBlobs & durable-write persist hook', async () => {
    const fake = makeFakeIdb();
    const idb = idbMod.createIdbStorage({ instanceId: 'inst_s', principalHash: 'a'.repeat(32), storeId: 'default', indexedDB: fake.factory });
    let durableWrites = 0;
    const cache = wb.createOfflineCache({ idb, onDurableWrite: () => { durableWrites++; } });
    const adapter = wb.createWorkbenchIdbStateStorage({
      idb,
      offlineCache: cache,
      storeId: 'default',
      onDurableWrite: () => { durableWrites++; },
    });

    await adapter.saveOutbox([]);
    assert.equal(durableWrites, 0, 'empty outbox save must not trigger persist()');

    await idb.saveCheckpoint({
      meta: { storeId: 'default', storeUid: 'u1', schemaVersion: 2, lastSeq: 9, lastTxSeq: 9, updatedAt: 100 },
      nodes: [{ id: 'n1', tags: ['message'], owner: 'human:alice', body: { body: 'hi' }, version: 1, updated_at: 100 }],
      rows: [],
      edges: [],
    });
    await idb.saveBootSnapshot({
      viewId: 'chat',
      meta: { storeId: 'default', storeUid: 'u1', schemaVersion: 2, lastSeq: 9, lastTxSeq: 9, updatedAt: 100 },
      nodes: [],
      rows: [],
      edges: [],
    });
    await idb.saveLocal('pref.key', 'keep-me');
    await cache.putPage({ key: 'snap:mvp_plugins:v1', scopeKey: 'snap', kind: 'snap', pinned: 1, payload: { v: 1 } });
    await cache.putPage({ key: 'feed:main:head', scopeKey: 'feed:main', kind: 'feed', payload: { items: [1, 2] } });
    const cachedBlobId = '1'.repeat(64);
    await cache.putBlob(cachedBlobId, new Blob([new Uint8Array(10)]), { mime: 'image/png', filename: 'c.png' });
    const stagedA = await cache.stageBlob(new Blob([new Uint8Array(12)]), { mime: 'image/png', filename: 'a.png', pinRef: 'draft:omni' });
    const stagedKeep = await cache.stageBlob(new Blob([new Uint8Array([1, 2, 3, 4])]), { mime: 'image/png', filename: 'k.png', pinRef: 'op:inf-1' });
    await cache.putDraft('omni', { text: 'unsent draft' });
    assert.equal(durableWrites, 1);
    await adapter.saveOutbox([
      makeOp({ clientOpId: 'op-1', blobRefs: [stagedA.id] }),
      makeOp({ clientOpId: 'inf-1', status: 'inflight', attempts: 1, blobRefs: [stagedKeep.id] }),
    ]);
    assert.equal(durableWrites, 2);

    const before = await idb.stats();
    assert.equal(before.records.count, 1);
    assert.equal(before.bootSnapshots.count, 1);
    assert.equal(before.pages.count, 2);
    assert.equal(before.cachedBlobs.count, 1);
    assert.equal(before.cachedBlobs.bytes, 10);
    assert.equal(before.stagedBlobs.count, 2);
    assert.equal(before.stagedBlobs.bytes, 16);
    assert.equal(before.outbox.count, 2);
    assert.equal(before.drafts.count, 1);

    // Offline clear spares pinned snap:mvp_plugins*, outbox, drafts, local, and staged blobs.
    await cache.clearRemoteCache({ includePinnedPages: false });
    const afterOff = await idb.stats();
    assert.equal(afterOff.records.count, 0);
    assert.equal(afterOff.bootSnapshots.count, 0);
    assert.equal(afterOff.pages.count, 1);
    assert.equal(afterOff.cachedBlobs.count, 0);
    assert.equal(afterOff.stagedBlobs.count, 2);
    assert.equal(afterOff.outbox.count, 2);
    assert.equal(afterOff.drafts.count, 1);
    assert.ok(await cache.getPage('snap:mvp_plugins:v1'));
    const dump = await idb.load();
    assert.equal(dump.meta, null);
    assert.equal(dump.localPersisted['pref.key'], 'keep-me');

    // Online clear also drops pinned pages.
    await cache.clearRemoteCache({ includePinnedPages: true });
    assert.equal((await idb.stats()).pages.count, 0);

    // clearDraftsAndStagedBlobs deletes drafts & non-kept staged blobs, keeping in-flight blob.
    await cache.clearDraftsAndStagedBlobs({ keepBlobIds: new Set([stagedKeep.id]) });
    const afterReset = await idb.stats();
    assert.equal(afterReset.drafts.count, 0);
    assert.equal(afterReset.stagedBlobs.count, 1);
    assert.ok(await idb.getBlob(stagedKeep.id));
    assert.equal(await idb.getBlob(stagedA.id), null);
    idb.close();
  });

  it('M3.3: QuotaExceededError evicts cache before failing, rolls back enqueue(), and sets storageDegraded', async () => {
    const fake = makeFakeIdb();
    const idb = idbMod.createIdbStorage({ instanceId: 'inst_q', principalHash: 'b'.repeat(32), storeId: 'default', indexedDB: fake.factory });
    const cache = wb.createOfflineCache({ idb });
    const storage = wb.createWorkbenchIdbStateStorage({ idb, offlineCache: cache, storeId: 'default' });
    await idb.saveLocal('keep', 42);
    await cache.putDraft('omni', { text: 'precious' });
    await cache.putPage({ key: 'snap:mvp_plugins', scopeKey: 'snap', kind: 'snap', pinned: 1, payload: { ok: true } });
    await cache.putPage({ key: 'feed:main', scopeKey: 'feed:main', kind: 'feed', payload: { items: [1] } });
    await cache.putBlob('2'.repeat(64), new Blob([new Uint8Array(20)]), { mime: 'image/png', filename: 'u.png' });
    const staged = await cache.stageBlob(new Blob([new Uint8Array(7)]), { mime: 'image/png', filename: 's.png', pinRef: 'draft:omni' });
    await idb.saveCheckpoint({
      meta: { storeId: 'default', storeUid: 'u1', schemaVersion: 1, lastSeq: 1, lastTxSeq: 1, updatedAt: 10 },
      nodes: [{ id: 'unpinned', tags: ['message'], owner: 'human:a', body: { body: 'old' }, version: 1, updated_at: 10 }],
      rows: [],
      edges: [],
    });

    const mem = memMod.createMemoryTransport({ storeId: 'default', storeUid: 'u1', faults: { offline: true } });
    const st = stateMod.createState({ storeId: 'default', instanceId: 'inst_q', principalHash: 'b'.repeat(32), transport: mem, storage, channelFactory: null });
    await st.ready;
    await flush(5);
    mem.setFaults({ offline: true });

    // 3 transient QuotaExceededErrors trigger eviction cascade (steps 1..3) and succeed on retry.
    fake.failQuota('outbox', 3);
    const saved = await st.enqueue({
      clientOpId: 'q-ok',
      door: 'two-way',
      ops: [{ PutNode: { id: 'msg-q-ok', tags: ['message'], body: { body: 'first' } } }],
      blobRefs: [staged.id],
    });
    assert.equal(saved.status, 'queued');
    assert.equal(st.sync.value.storageDegraded, false);
    const mid = await idb.stats();
    assert.equal(mid.cachedBlobs.count, 0);
    assert.equal(mid.pages.count, 1, 'pinned snap:mvp_plugins survives cascade');
    assert.equal(mid.stagedBlobs.count, 1);
    assert.equal(mid.drafts.count, 1);
    assert.equal(mid.outbox.count, 1);

    // Persistent QuotaExceededError (all 5 attempts) rejects, rolls back optimistic slot, preserves prior outbox/drafts/local/staged.
    fake.failQuota('outbox', 20);
    await assert.rejects(
      () => st.enqueue({
        clientOpId: 'q-fail',
        door: 'two-way',
        ops: [{ PutNode: { id: 'msg-q-fail', tags: ['message'], body: { body: 'lost?' } } }],
      }),
      (e: unknown) => e instanceof Error && /Quota/i.test(e.name),
    );
    fake.failQuota(null, 0);
    assert.equal(st.sync.value.storageDegraded, true);
    assert.deepEqual(st.outbox.value.map((e) => e.clientOpId), ['q-ok']);
    assert.equal(st.node('msg-q-fail').value, undefined);

    // Re-open fresh handle to verify raw IDB preserved outbox, drafts, local, and pinned blob.
    const check = idbMod.createIdbStorage({ instanceId: 'inst_q', principalHash: 'b'.repeat(32), storeId: 'default', indexedDB: fake.factory });
    const endStats = await check.stats();
    assert.equal(endStats.outbox.count, 1);
    assert.equal(endStats.drafts.count, 1);
    assert.equal(endStats.stagedBlobs.count, 1);
    assert.equal((await check.load()).localPersisted['keep'], 42);
    check.close();
    st.dispose();
    idb.close();
  });

  it('M3.1: action conflict Keep mine / Edit & retry / Take server, forced cancelQueued & mid-flight drop probeOp', async () => {
    let clockOffset = 0;
    const now = () => Date.now() + clockOffset;
    let seq = 1;
    let emit: ((ev: InboundSyncEvent) => void) | null = null;
    const commits: string[] = [];
    const probes: string[] = [];
    const probeMap = new Map<string, { status: 'committed' | 'not_found'; seq?: number }>();
    let dropNextCommit = false;
    let onCommitDrop: (() => void) | null = null;

    const transport: SyncTransport = {
      connect(_cursor, onEvent) {
        emit = onEvent;
        onEvent({ kind: 'hello', storeId: 'default', storeUid: 'u1', schemaVersion: 1, headSeq: seq, lastTxSeq: seq });
      },
      async read() { return { kind: 'nodes', items: [], totalExact: 0, hasMore: false, nextCursor: null, asOfSeq: seq }; },
      async commit(req): Promise<TransportCommitResult> {
        commits.push(req.clientOpId);
        if (dropNextCommit) {
          dropNextCommit = false;
          const cb = onCommitDrop;
          onCommitDrop = null;
          cb?.();
          return { ok: false, kind: 'network', message: 'dropped', sent: true };
        }
        seq++;
        emit?.({ kind: 'delta', storeId: 'default', txSeq: seq, lastSeq: seq, ops: [], echoedOpIds: [req.clientOpId] });
        return { ok: true, headSeq: seq, clientOpId: req.clientOpId };
      },
      async probeOp(_storeId, cid) {
        probes.push(cid);
        const hit = probeMap.get(cid);
        if (hit?.status === 'committed') return { status: 'committed', headSeq: hit.seq ?? seq, seq: hit.seq ?? seq };
        return { status: 'not_found' };
      },
    };

    const st = stateMod.createState({
      storeId: 'default',
      instanceId: 'inst_c',
      principalHash: 'c'.repeat(32),
      transport,
      now,
      retryBaseMs: 5,
      channelFactory: null,
    });
    const seenActions: Array<{ cid: string; payload: Record<string, unknown> }> = [];
    st.registerActionExecutor('task.update', async (entry) => {
      seenActions.push({ cid: entry.clientOpId, payload: entry.action!.payload as Record<string, unknown> });
      const body = entry.action!.payload['body'] as Record<string, unknown>;
      if (body['expected_version'] !== 6) {
        return {
          ok: false,
          kind: 'precondition',
          code: 'E_CAS_CONFLICT',
          message: 'CAS mismatch',
          serverVersion: 6,
          serverNode: { id: String(entry.action!.payload['id']), tags: ['task'], owner: 'human:a', body: { title: 'Server v6' }, version: 6, updated_at: now() },
        };
      }
      seq++;
      emit?.({ kind: 'delta', storeId: 'default', txSeq: seq, lastSeq: seq, ops: [], echoedOpIds: [entry.clientOpId] });
      return { ok: true, headSeq: seq, clientOpId: entry.clientOpId };
    });
    st.setActionsSettled(true);
    await st.ready;

    // 1. Keep mine rebases nested expected_version onto 6 with a fresh clientOpId.
    const r1 = await st.mutate({
      clientOpId: 'tk-op-1',
      door: 'two-way',
      ops: [],
      action: { kind: 'task.update', payload: { id: 't1', body: { title: 'Mine', expected_version: 2 } } },
    });
    assert.equal(r1.status, 'conflict');
    const c1 = st.outbox.value.find((e) => e.clientOpId === 'tk-op-1')!;
    await st.resolveConflict('tk-op-1', wb.buildKeepMineChoice(c1));
    assert.equal(seenActions.length, 2);
    assert.notEqual(seenActions[1]!.cid, 'tk-op-1');
    assert.equal((seenActions[1]!.payload['body'] as Record<string, unknown>)['expected_version'], 6);

    // 2. Edit & retry supplies merged payload + fresh clientOpId.
    const r2 = await st.mutate({
      clientOpId: 'tk-op-2',
      door: 'two-way',
      ops: [],
      action: { kind: 'task.update', payload: { id: 't2', body: { title: 'Old', expected_version: 1 } } },
    });
    assert.equal(r2.status, 'conflict');
    await st.resolveConflict('tk-op-2', {
      merged: [],
      payload: { id: 't2', body: { title: 'Merged', expected_version: 6 } },
    });
    assert.notEqual(seenActions[3]!.cid, 'tk-op-2');
    assert.equal((seenActions[3]!.payload['body'] as Record<string, unknown>)['title'], 'Merged');

    // 2b. Take server drops the conflicting op without re-dispatching.
    const r3 = await st.mutate({
      clientOpId: 'tk-op-3',
      door: 'two-way',
      ops: [],
      action: { kind: 'task.update', payload: { id: 't3', body: { title: 'Drop', expected_version: 1 } } },
    });
    assert.equal(r3.status, 'conflict');
    const seenBeforeTake = seenActions.length;
    await st.resolveConflict('tk-op-3', 'take-server');
    assert.equal(seenActions.length, seenBeforeTake);
    assert.equal(st.outbox.value.some((e) => e.clientOpId === 'tk-op-3'), false);

    // 3. Mid-flight drop -> probeOp committed (zero duplicate POST).
    dropNextCommit = true;
    probeMap.set('drop-1', { status: 'committed', seq });
    const pDrop = st.mutate({
      clientOpId: 'drop-1',
      door: 'two-way',
      ops: [{ PutNode: { id: 'msg-drop-1', tags: ['message'], body: { body: 'once' } } }],
    });
    await flush(30);
    const dRes = await pDrop;
    assert.equal(dRes.status, 'acked');
    assert.equal(commits.filter((c) => c === 'drop-1').length, 1);
    assert.ok(probes.includes('drop-1'));

    // 4. Mid-flight drop -> offline > 6d -> not_found transitions to unknown -> checkUnknown resolves.
    dropNextCommit = true;
    onCommitDrop = () => { clockOffset += 7 * 86_400_000; };
    probeMap.set('drop-old', { status: 'not_found' });
    const pOld = st.mutate({
      clientOpId: 'drop-old',
      door: 'two-way',
      ops: [{ PutNode: { id: 'msg-drop-old', tags: ['message'], body: { body: 'stale' } } }],
    });
    const oldRes = await pOld;
    assert.equal(oldRes.status, 'unknown');
    assert.equal(commits.filter((c) => c === 'drop-old').length, 1);
    probeMap.set('drop-old', { status: 'committed', seq });
    await st.checkUnknown('drop-old');
    assert.equal(st.sync.value.unknownCount, 0);

    // 5. cancelQueued rejects attempts > 0 unless force: true (used by confirmed queue reset).
    dropNextCommit = true;
    onCommitDrop = () => { emit?.({ kind: 'status', state: 'offline' }); };
    probeMap.set('drop-force', { status: 'not_found' });
    await st.enqueue({
      clientOpId: 'drop-force',
      door: 'two-way',
      ops: [{ PutNode: { id: 'msg-df', tags: ['message'], body: { body: 'x' } } }],
    });
    await flush(15);
    const df = st.outbox.value.find((e) => e.clientOpId === 'drop-force');
    assert.ok(df && df.status === 'queued' && df.attempts > 0, 'dropped op stays queued with attempts > 0');
    const noForce = await st.cancelQueued('drop-force');
    assert.equal(noForce.ok, false);
    const forced = await st.cancelQueued('drop-force', { force: true });
    assert.equal(forced.ok, true);
    assert.equal(st.outbox.value.some((e) => e.clientOpId === 'drop-force'), false);
    st.dispose();
  });

  it('M3.2: enforces §6.1 E_OFFLINE_ONE_WAY across dispatcher, swarm APIs, and speech2text with 0 network/enqueue', async () => {
    let offline = true;
    let calls = 0;
    const ac = new AbortController();
    const confirmSeal = doorsMod.createConfirmSeal({ present: async () => ({ confirmed: true }) });
    const disp = dispatchMod.createDispatcher({ confirmSeal, isOffline: () => offline });
    disp.registerCommand(null, {
      id: 'test.one_way',
      title: 'Destructive',
      description: 'One-way test',
      door: 'one-way',
      capabilities: [],
      confirm: () => ({ title: 'Delete', summary: 'Permanent', tone: 'danger' }),
      run: () => { calls++; return { ok: true }; },
    }, ac.signal);
    disp.registerCommand(null, {
      id: 'test.live_only',
      title: 'Live only',
      description: 'Throws E_OFFLINE_ONE_WAY offline',
      door: 'two-way',
      capabilities: [],
      run: () => {
        if (offline) throw wb.makeOfflineOneWayError();
        calls++;
        return { ok: true };
      },
    }, ac.signal);

    const rOw = await disp.dispatch('test.one_way');
    assert.equal(rOw.ok, false);
    if (!rOw.ok) assert.equal(rOw.code, 'E_OFFLINE_ONE_WAY');
    const rLo = await disp.dispatch('test.live_only');
    assert.equal(rLo.ok, false);
    if (!rLo.ok) assert.equal(rLo.code, 'E_OFFLINE_ONE_WAY');
    assert.equal(calls, 0);

    // Swarm Agents HTTP API blocks every mutation offline without calling fetch.
    let fetches = 0;
    const fakeFetch: typeof fetch = async () => {
      fetches++;
      return new Response(JSON.stringify({ ok: true, id: 'a1', agent: { id: 'a1' } }), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      });
    };
    const agentsApi = swarmAgentCrud.createHttpAgentsApi({ fetch: fakeFetch, isOffline: () => offline });
    const agentResults = await Promise.all([
      agentsApi.createAgent({ id: 'a1', role: 'worker' }),
      agentsApi.updateAgent('a1', { role: 'reviewer' }),
      agentsApi.setAgentModel('a1', 'm1'),
      agentsApi.deleteAgent('a1'),
      agentsApi.stopAgent!('a1'),
      agentsApi.resumeAgent!('a1'),
      agentsApi.setRolePoolModel!('worker', 'm1'),
    ]);
    for (const r of agentResults) {
      assert.equal(r.ok, false);
      if (!r.ok) {
        assert.equal(r.code, 'E_OFFLINE_ONE_WAY');
        assert.equal(r.error, 'Unavailable offline');
      }
    }
    assert.equal(fetches, 0);

    // Swarm Channels: delete + server-side rename reject with E_OFFLINE_ONE_WAY; description-only queues.
    const mem = memMod.createMemoryTransport({ storeId: 'default' });
    const st = stateMod.createState({ storeId: 'default', transport: mem, channelFactory: null });
    await st.ready;
    await flush(5);
    mem.setFaults({ offline: true });
    const chApi = swarmOutbox.wrapChannelsApiWithOutbox(
      swarmCh.createChannelsApiClient({ fetch: fakeFetch }),
      st,
      swarmCh.channelRecordToNode,
    );
    const delRes = await chApi.deleteChannel('ops');
    assert.equal(delRes.ok, false);
    if (!delRes.ok) assert.equal(delRes.code, 'E_OFFLINE_ONE_WAY');
    const renRes = await chApi.updateChannel('ops', { name: 'ops-2' });
    assert.equal(renRes.ok, false);
    if (!renRes.ok) assert.equal(renRes.code, 'E_OFFLINE_ONE_WAY');
    assert.equal(fetches, 0);
    assert.equal(st.outbox.value.length, 0);

    const descRes = await chApi.updateChannel('ops', { description: 'new topic', expected_version: 1 });
    assert.equal(descRes.ok, true);
    assert.equal(st.outbox.value.length, 1);
    assert.equal(swarmOutbox.getChannelPendingLabel(st, 'ops'), 'Queued');

    const menu = swarmCh.buildChannelRowMenuItems(
      { id: 'ops', label: 'ops', description: '', source: 'user', kind: 'user' } as Parameters<typeof swarmCh.buildChannelRowMenuItems>[0],
      { offline: true, onEdit: () => {}, onDelete: () => {} },
    );
    const delItem = menu.find((i) => 'id' in i && i.id === 'delete') as { disabled?: boolean; label?: string } | undefined;
    assert.equal(delItem?.disabled, true);
    assert.match(delItem?.label ?? '', /Unavailable offline/);

    // Speech2Text blocks start() and /api/transcribe* offline, then clears on live.
    let text = '';
    const ctrl = s2t.createSpeech2TextController({
      surface: {
        getValue: () => text,
        setValue: (n) => { text = n; },
        getSelection: () => ({ start: 0, end: 0 }),
        focus: () => {},
      },
      initialConfig: { ...s2t.DEFAULT_SPEECH2TEXT_CONFIG, provider: 'server' },
      env: {
        speechRecognitionCtor: null,
        isSecureContext: true,
        hasMediaRecorder: true,
        getUserMedia: async () => ({ getTracks: () => [] }),
        fetch: fakeFetch,
      },
      onStateChange: () => {},
    });
    ctrl.setOffline(true);
    ctrl.start();
    await flush(5);
    assert.equal(ctrl.getState().phase, 'error');
    assert.equal(ctrl.getState().message, 'Unavailable offline');
    assert.equal(ctrl.getState().offline, true);
    assert.equal(fetches, 0);
    ctrl.setOffline(false);
    assert.equal(ctrl.getState().phase, 'idle');
    assert.equal(ctrl.getState().offline, false);
    ctrl.destroy();

    // Re-enable on live.
    offline = false;
    const rLive = await disp.dispatch('test.live_only');
    assert.equal(rLive.ok, true);
    assert.equal(calls, 1);
    const aLive = await agentsApi.setAgentModel('a1', 'm1');
    assert.equal(fetches, 1);
    assert.ok(aLive.status === 200);
    st.dispose();
    ac.abort();
  });

  it('M3.3: 401 AUTH_EXPIRED preserves IDB & isolates new principal; Sign out wipes instance <=100ms & spares sibling', async () => {
    const fake = makeFakeIdb();
    const ls = makeFakeStorage();
    const ss = makeFakeStorage();
    const caches = makeFakeCaches();
    const origin = 'https://imp.example';

    const aliceHash = wb.computePrincipalHash('alice', true);
    const bobHash = wb.computePrincipalHash('bob', true);
    assert.notEqual(aliceHash, bobHash);

    const aliceDb = idbMod.createIdbStorage({ instanceId: 'inst_a', principalHash: aliceHash, storeId: 'default', indexedDB: fake.factory });
    const aliceCache = wb.createOfflineCache({ idb: aliceDb });
    await aliceDb.saveCheckpoint({
      meta: { storeId: 'default', storeUid: 'ua', schemaVersion: 1, lastSeq: 3, lastTxSeq: 3, updatedAt: 10 },
      nodes: [{ id: 'secret-a', tags: ['message'], owner: 'human:alice', body: { body: 'alice only' }, version: 1, updated_at: 10 }],
      rows: [],
      edges: [],
    });
    await aliceDb.saveOutbox([makeOp({ clientOpId: 'alice-op' })]);
    await aliceCache.putDraft('omni', { text: 'alice draft' });
    wb.writeBootSession(ls, 'inst_a', {
      principalHash: aliceHash, userName: 'alice', storeId: 'default', schemaVersion: 1, uiVersion: 'v1', authRequired: true, bootUrl: '/a/boot.js',
    });
    ls.setItem('imp.wb.v2:inst_a:dbs', JSON.stringify([aliceDb.dbName]));
    ls.setItem('imp.wb.v2:inst_a:layout', '{"feedRatio":0.5}');
    ls.setItem('imp-ui-v2:lock:inst_a:x', '["t",1]');
    ls.setItem('imp:theme:inst_a', 'terminal');
    ss.setItem('imp.wb.v2:inst_a:lastAutoReloadBuildId', 'v1');

    // Sibling instance inst_b on same origin + legacy SW cache.
    const sibDb = idbMod.createIdbStorage({ instanceId: 'inst_b', principalHash: aliceHash, storeId: 'default', indexedDB: fake.factory });
    await sibDb.saveOutbox([makeOp({ clientOpId: 'sib-op' })]);
    ls.setItem('imp.wb.v2:inst_b:session', '{"keep":true}');
    ls.setItem('imp:theme:inst_b', 'warm-paper');
    ss.setItem('imp.wb.v2:inst_b:tab', 'alive');
    ss.setItem('unrelated-key', 'stay');

    const okFetch: typeof fetch = async () => new Response('ok', { status: 200, headers: { 'cache-control': 'public, max-age=31536000, immutable' } });
    const swA = swMod.createSwController({ origin, caches, instanceId: 'inst_a', basePath: '/a', fetch: okFetch });
    const swB = swMod.createSwController({ origin, caches, instanceId: 'inst_b', basePath: '/b', fetch: okFetch });
    assert.equal((await swA.precache('v1', ['/a/assets/0123456789abcdef/app.js'], '/a/shell.html')).ok, true);
    assert.equal((await swB.precache('v1', ['/b/assets/0123456789abcdef/app.js'], '/b/shell.html')).ok, true);
    await caches.open('imp-sw-v1:legacy');

    // Transport error during auth probe must NEVER wipe SW or IDB.
    const ac = new AbortController();
    let expiredCalls = 0;
    let reloads = 0;
    let authMode: 'net_err' | '401' = 'net_err';
    const onAuthReq = wb.createAuthRequiredHandler({
      signal: ac.signal,
      fetchFn: async () => {
        if (authMode === 'net_err') throw new TypeError('Failed to fetch');
        return new Response('', { status: 401 });
      },
      resumeAuth: () => {},
      onAuthExpired: async () => {
        expiredCalls++;
        await swA.authExpired();
      },
      reload: () => { reloads++; },
    });
    onAuthReq();
    await flush(15);
    assert.equal(expiredCalls, 0);
    assert.equal(await caches.has(swMod.versionCacheName('v1', 'inst_a')), true);

    // Confirmed online 401 sends AUTH_EXPIRED: wipes inst_a SW cache & forces network-only, keeps IDB & inst_b.
    authMode = '401';
    onAuthReq();
    await flush(15);
    assert.equal(expiredCalls, 1);
    assert.equal(reloads, 1);
    assert.equal(await caches.has(swMod.versionCacheName('v1', 'inst_a')), false);
    assert.equal(swA.handleFetch(new Request(`${origin}/a/shell.html`)), null, 'network-only after AUTH_EXPIRED');
    assert.equal(await caches.has(swMod.versionCacheName('v1', 'inst_b')), true);
    const aliceDump = await aliceDb.load();
    assert.equal(aliceDump.nodes.length, 1);
    assert.equal(aliceDump.outbox.length, 1);
    assert.ok(await aliceCache.getDraft('omni'));

    // Re-login as bob opens a distinct, empty partition on inst_a.
    const bobDb = idbMod.createIdbStorage({ instanceId: 'inst_a', principalHash: bobHash, storeId: 'default', indexedDB: fake.factory });
    const bobDump = await bobDb.load();
    assert.equal(bobDump.nodes.length, 0);
    assert.equal(bobDump.outbox.length, 0);
    await bobDb.saveOutbox([makeOp({ clientOpId: 'bob-op' })]);

    // Re-populate inst_a SW cache + legacy cache, then explicit offline Sign out with hanging logout fetch.
    assert.equal((await swA.precache('v2', ['/a/assets/0123456789abcdef/app.js'], '/a/shell.html')).ok, true);
    await caches.open('imp-sw-v1:legacy2');
    const swMsgs: string[] = [];
    const fakeSw = {
      controller: {
        postMessage(msg: { type: string }, ports?: MessagePort[]) {
          swMsgs.push(msg.type);
          ports?.[0]?.postMessage({ type: 'PURGE_AUTH_ACK', ok: true, deleted: 1 });
        },
      },
      async getRegistrations() { return []; },
    } as unknown as ServiceWorkerContainer;

    let localWipedMs = -1;
    const t0 = performance.now();
    await wb.performInstanceSignOut({
      instanceId: 'inst_a',
      basePath: '/a',
      indexedDB: fake.factory,
      localStorage: ls,
      sessionStorage: ss,
      serviceWorker: fakeSw,
      caches,
      offlineCache: aliceCache,
      waitForLogout: false,
      logoutTimeoutMs: 500,
      logoutFetch: (sig) => new Promise((_res, rej) => {
        sig.addEventListener('abort', () => rej(new Error('aborted')), { once: true });
      }),
      onLocalWiped: () => { localWipedMs = performance.now() - t0; },
    });
    const totalMs = performance.now() - t0;
    assert.ok(localWipedMs >= 0 && localWipedMs <= 100, `expected local wipe <= 100ms, got ${localWipedMs.toFixed(1)}ms`);
    assert.ok(totalMs <= 100, `offline sign-out must not wait on logout fetch, got ${totalMs.toFixed(1)}ms`);
    assert.ok(swMsgs.includes('PURGE_AUTH'));

    // inst_a (both alice & bob) and legacy caches are gone; inst_b and unrelated sessionStorage survive.
    assert.equal(fake.dbs.has(aliceDb.dbName), false);
    assert.equal(fake.dbs.has(bobDb.dbName), false);
    assert.equal(fake.dbs.has(sibDb.dbName), true);
    assert.equal((await sibDb.load()).outbox.length, 1);
    assert.equal(await caches.has(swMod.versionCacheName('v2', 'inst_a')), false);
    assert.equal(await caches.has('imp-sw-v1:legacy2'), false);
    assert.equal(await caches.has(swMod.versionCacheName('v1', 'inst_b')), true);
    assert.equal(ls.getItem('imp.wb.v2:inst_a:session'), null);
    assert.equal(ls.getItem('imp.wb.v2:inst_a:dbs'), null);
    assert.equal(ls.getItem('imp.wb.v2:inst_a:layout'), null);
    assert.equal(ls.getItem('imp-ui-v2:lock:inst_a:x'), null);
    assert.equal(ls.getItem('imp:theme:inst_a'), null);
    assert.equal(ss.getItem('imp.wb.v2:inst_a:lastAutoReloadBuildId'), null);
    assert.equal(ls.getItem('imp.wb.v2:inst_b:session'), '{"keep":true}');
    assert.equal(ls.getItem('imp:theme:inst_b'), 'warm-paper');
    assert.equal(ss.getItem('imp.wb.v2:inst_b:tab'), 'alive');
    assert.equal(ss.getItem('unrelated-key'), 'stay');

    aliceDb.close();
    bobDb.close();
    sibDb.close();
    ac.abort();
  });
});
