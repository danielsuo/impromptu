// Unit tests for RC S9b lazy single-leader progressive sync engine (EC1-EC5).
import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '..', '..', '..', '..');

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
  (globalThis as Record<string, unknown>)['HTMLElement'] = class {};
}

const { createLeaderLock, createIdbStorage } = await import('@imp/core/idb');
const {
  createOfflineCache,
  createReadCache,
  FORCE_REVALIDATE_HEADER,
} = await import('../offline_cache.ts');
import type {
  OfflineCache,
  ReadCache,
  DomainInvalidationEvent,
} from '../offline_cache.ts';
import type { DirectStoreBinding } from '../direct_store.ts';
const {
  createSyncEngine,
  classifyChannelTiering,
  isVolatileHeartbeatEvent,
  PLUGIN_PRIMARY_THREAD_CAP,
} = await import('../sync_engine.ts');
import type {
  SyncEngine,
  SyncEngineChannelInfo,
  SyncEngineOptions,
} from '../sync_engine.ts';

function jsonRes(body: unknown, status = 200, headers: Record<string, string> = {}): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json; charset=utf-8', ...headers },
  });
}

function makeStorage(): Storage {
  const map = new Map<string, string>();
  return {
    get length() { return map.size; },
    clear() { map.clear(); },
    getItem(k: string) { return map.get(k) ?? null; },
    key(i: number) { return [...map.keys()][i] ?? null; },
    removeItem(k: string) { map.delete(k); },
    setItem(k: string, v: string) { map.set(k, String(v)); },
  };
}

class MockBroadcastHub {
  private readonly peers = new Map<string, Set<MockBroadcastChannel>>();
  factory = (name: string): MockBroadcastChannel => {
    const ch = new MockBroadcastChannel(name, this);
    let set = this.peers.get(name);
    if (!set) { set = new Set(); this.peers.set(name, set); }
    set.add(ch);
    return ch;
  };
  broadcast(sender: MockBroadcastChannel, data: unknown): void {
    const set = this.peers.get(sender.name);
    if (!set) return;
    for (const peer of [...set]) {
      if (peer !== sender && !peer.closed) {
        queueMicrotask(() => {
          if (!peer.closed) peer.onmessage?.({ data });
        });
      }
    }
  }
  remove(ch: MockBroadcastChannel): void {
    this.peers.get(ch.name)?.delete(ch);
  }
}

class MockBroadcastChannel {
  onmessage: ((ev: { readonly data: unknown }) => void) | null = null;
  closed = false;
  readonly name: string;
  private readonly hub: MockBroadcastHub;
  constructor(name: string, hub: MockBroadcastHub) {
    this.name = name;
    this.hub = hub;
  }
  postMessage(data: unknown): void {
    if (!this.closed) this.hub.broadcast(this, data);
  }
  close(): void {
    this.closed = true;
    this.hub.remove(this);
  }
}

function makeEtag(domain: string, uid = 'u12345678901', vs = 'anon', dr = 1, vr = 1, q = 'q1'): string {
  return `W/"${encodeURIComponent(domain)}:${uid}:${vs}:${dr}:${vr}:${q}"`;
}

function makeDirectBinding(
  storeId = 'default',
  url = 'http://127.0.0.1:7710',
  extra: Partial<Pick<DirectStoreBinding, 'authForStore' | 'onAuthRequired'>> = {},
): DirectStoreBinding {
  return {
    config: { stores: [{ id: storeId, url }], activeStoreId: storeId },
    basePath: '',
    activeStoreId: storeId,
    ...extra,
  };
}

interface MockTaggedItem {
  readonly created_at: number;
  readonly node: {
    readonly id: string;
    readonly tags: readonly string[];
    readonly body: Record<string, unknown>;
    readonly version: number;
    readonly updated_at: number;
  };
}

function makeTaggedItem(
  id: string,
  tags: readonly string[],
  body: Record<string, unknown>,
  createdAt: number,
  updatedAt = 999_999,
): MockTaggedItem {
  return {
    created_at: createdAt,
    node: { id, tags, body, version: 1, updated_at: updatedAt },
  };
}

function paginateTaggedItems(
  all: readonly MockTaggedItem[],
  q: Record<string, unknown>,
  maxPageSize?: number,
): { items: MockTaggedItem[]; exhausted: boolean; next_before_ts?: number; next_before_id?: string } {
  const beforeTs = typeof q['before_ts'] === 'number' ? q['before_ts'] : undefined;
  const beforeId = typeof q['before_id'] === 'string' ? q['before_id'] : '';
  const reqTags = Array.isArray(q['require_tags']) ? (q['require_tags'] as string[]) : [];
  const exclObj = typeof q['exclusion'] === 'object' && q['exclusion'] !== null ? (q['exclusion'] as Record<string, unknown>) : null;
  const exclTags = exclObj && Array.isArray(exclObj['exclude_tags']) ? new Set(exclObj['exclude_tags'] as string[]) : new Set<string>();
  const filtered = all.filter((it) => {
    if (reqTags.some((t) => !it.node.tags.includes(t))) return false;
    if (it.node.tags.some((t) => exclTags.has(t))) return false;
    if (beforeTs !== undefined) {
      if (it.created_at > beforeTs) return false;
      if (it.created_at === beforeTs && (!beforeId || it.node.id >= beforeId)) return false;
    }
    return true;
  });
  const reqLim = typeof q['limit'] === 'number' && q['limit'] > 0 ? Math.trunc(q['limit']) : 100;
  const lim = maxPageSize !== undefined ? Math.min(reqLim, maxPageSize) : reqLim;
  const items = filtered.slice(0, lim);
  const exhausted = filtered.length <= lim;
  const last = items[items.length - 1];
  return {
    items,
    exhausted,
    ...(!exhausted && last ? { next_before_ts: last.created_at, next_before_id: last.node.id } : {}),
  };
}

async function waitFor(pred: () => boolean, label: string, timeoutMs = 4_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (pred()) return;
    await new Promise((r) => setTimeout(r, 15));
  }
  throw new Error(`timeout waiting for: ${label}`);
}

function makeTestCaches(opts: {
  readonly transport: (url: string, init?: RequestInit) => Promise<Response>;
  readonly storeBases?: readonly { readonly id: string; readonly url: string }[];
  readonly archiveHeadroom?: () => boolean;
  readonly signal: AbortSignal;
}): { readonly l2: OfflineCache; readonly rc: ReadCache } {
  const idb = createIdbStorage({ instanceId: 'test', principalHash: 'p1', storeId: 'default', indexedDB: null, signal: opts.signal });
  const baseL2 = createOfflineCache({ idb, storeId: 'default', signal: opts.signal });
  const l2: OfflineCache = opts.archiveHeadroom
    ? { ...baseL2, archiveHeadroomOk: opts.archiveHeadroom }
    : baseL2;
  const rc = createReadCache({
    transport: opts.transport,
    defaultStoreId: 'default',
    ...(opts.storeBases ? { storeBases: opts.storeBases } : {}),
    l2,
    signal: opts.signal,
  });
  return { l2, rc };
}

describe('RC S9b sync_engine', () => {
  it('enforces G8-clean channel tiering (main & unmuted non-plugin all primary; plugin/muted newest 150 primary + archive)', () => {
    assert.equal(PLUGIN_PRIMARY_THREAD_CAP, 150);
    const channels: SyncEngineChannelInfo[] = [
      { id: 'main', isPlugin: false, muted: false },
      { id: 'team-ops', isPlugin: false, muted: false },
      { id: 'quiet-room', isPlugin: false, muted: true },
      { id: 'imp::auto', isPlugin: true, muted: false },
      { id: 'imp::tiny', isPlugin: true, muted: false },
    ];
    const classified = classifyChannelTiering(channels);
    assert.equal(classified.get('main')?.primaryLimit, Infinity);
    assert.equal(classified.get('main')?.allowArchive, false);
    assert.equal(classified.get('team-ops')?.primaryLimit, Infinity);
    assert.equal(classified.get('team-ops')?.allowArchive, false);
    assert.equal(classified.get('quiet-room')?.primaryLimit, 150);
    assert.equal(classified.get('quiet-room')?.allowArchive, true);
    assert.equal(classified.get('imp::auto')?.primaryLimit, 150);
    assert.equal(classified.get('imp::auto')?.allowArchive, true);
    assert.equal(classified.get('imp::tiny')?.primaryLimit, 150);
  });

  it('EC1: enforces single-leader multi-tab sync and seamless failover resuming from persisted cursor without duplicate chunks', async (t) => {
    const ac = new AbortController();
    t.after(() => ac.abort());
    const storage = makeStorage();
    const hub = new MockBroadcastHub();
    const binding = makeDirectBinding('default', 'http://127.0.0.1:7710');
    const fetchedRoots: Array<{ tab: string; roots: string[] }> = [];
    const allRoots = ['th-1', 'th-2', 'th-3', 'th-4', 'th-5', 'th-6'];

    let pauseSecondChunk: (() => void) | null = null;
    let firstLeaderTab: string | null = null;
    let chunkCount = 0;

    const mkTransport = (tab: string) => async (url: string, init?: RequestInit): Promise<Response> => {
      const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as Record<string, unknown>) : {};
      assert.equal(url.includes('/api/boot') || url.includes('/api/feed'), false, 'direct-store must never hit /api/boot or /api/feed');
      if (url.endsWith('/api/v1/query')) {
        const op = body['op'];
        if (op === 'events_page') {
          return jsonRes({
            result: {
              store_uid: 'u12345678901',
              schema_version: 9,
              rev_epoch: 'ep_1',
              acl_epoch: 1,
              since_seq: Number((body['query'] as Record<string, unknown>)?.['since_seq'] ?? 0),
              head_seq: 100,
              events_floor_seq: 1,
              next_since: 100,
              has_more: false,
              truncated: false,
              resync_required: false,
              events: [],
            },
          });
        }
        if (op === 'tagged_page') {
          const q = (body['query'] ?? {}) as Record<string, unknown>;
          const tag = String(q['tag'] ?? '');
          if (tag === 'message') {
            const all = allRoots.map((id, i) =>
              makeTaggedItem(id, ['message', 'channel:main'], { body: `root ${id}`, channel: 'main' }, 1000 - i * 10),
            );
            const page = paginateTaggedItems(all, q);
            return jsonRes(
              { result: page },
              200,
              { etag: makeEtag('query', 'u12345678901', 'anon', 100, 1, `${tag}-${String(q['before_ts'] ?? 'h')}`), 'x-imp-rev-epoch': 'ep_1', 'x-imp-store-uid': 'u12345678901', 'x-imp-store-schema-version': '9', 'x-imp-store-seq': '100' },
            );
          }
          return jsonRes(
            { result: { items: [], exhausted: true } },
            200,
            { etag: makeEtag('query', 'u12345678901', 'anon', 100, 1, tag), 'x-imp-rev-epoch': 'ep_1', 'x-imp-store-uid': 'u12345678901', 'x-imp-store-schema-version': '9', 'x-imp-store-seq': '100' },
          );
        }
        if (op === 'incoming_trees') {
          const q = body['query'] as Record<string, unknown>;
          const roots = (q['root_ids'] as string[]) ?? [];
          chunkCount++;
          if (chunkCount === 1) firstLeaderTab = tab;
          if (chunkCount === 2 && tab === firstLeaderTab) {
            await new Promise<void>((resolve, reject) => {
              pauseSecondChunk = resolve;
              init?.signal?.addEventListener('abort', () => reject(new DOMException('Aborted', 'AbortError')), { once: true });
            });
          }
          fetchedRoots.push({ tab, roots });
          return jsonRes({
            result: {
              store_uid: 'u12345678901',
              schema_version: 9,
              rev_epoch: 'ep_1',
              acl_epoch: 1,
              head_seq: 100,
              trees: roots.map((root_id) => ({
                root_id,
                result: {
                  items: [{
                    edge: { src: `rep-${root_id}`, dst: `node:${root_id}`, kind: 'replies_to', created_at: 1001 },
                    node: { id: `rep-${root_id}`, tags: ['message'], body: { body: 'ok' }, version: 1, updated_at: 1001 },
                  }],
                  has_more: false,
                },
                etag: makeEtag('query', 'u12345678901', 'anon', 100, 1, root_id),
                body_truncated: false,
              })),
              missing: [],
              has_more: false,
              truncated: false,
              remaining_root_ids: [],
            },
          });
        }
      }
      return jsonRes({ ok: true });
    };

    const mkTab = (tab: string): SyncEngine => {
      const { l2, rc } = makeTestCaches({
        transport: mkTransport(tab),
        storeBases: binding.config.stores,
        signal: ac.signal,
      });
      const lock = createLeaderLock({ locks: null, storage, leaseTtlMs: 1_500, tabId: tab });
      const opts: SyncEngineOptions = {
        instanceId: 'inst1',
        principalHash: 'p1',
        storeId: 'default',
        client: { fetch: (u, i) => rc.request(u, i) },
        readCache: rc,
        offlineCache: l2,
        leaderLock: lock,
        storage,
        channelFactory: hub.factory,
        getDirectBinding: () => binding,
        getActiveView: () => 'chat',
        getActiveChannel: () => 'main',
        getChannels: () => [{ id: 'main', isPlugin: false, muted: false }],
        getEnabledPages: () => [],
        getPinnedNavPages: () => [],
        getDisabledPlugins: () => [],
        isOnline: () => true,
        isHidden: () => false,
        tier2StartDelayMs: 5,
        tier3BatchSize: 2,
        tier3aPaceMs: 5,
        tier3bPaceMs: 5,
        signal: ac.signal,
      };
      return createSyncEngine(opts);
    };

    const e1 = mkTab('tab1');
    const e2 = mkTab('tab2');
    const e3 = mkTab('tab3');
    e1.start();
    e2.start();
    e3.start();

    await waitFor(() => fetchedRoots.length >= 1 && pauseSecondChunk !== null, 'first leader completed first chunk and entered second');
    // Strictly 1 leader ran background fetches while all 3 tabs were alive.
    assert.equal(new Set(fetchedRoots.map((f) => f.tab)).size, 1);
    const firstLeader = fetchedRoots[0]!.tab;
    const firstBatch = [...fetchedRoots[0]!.roots];

    // Simulate leader crash/close -> follower takes over and resumes from persisted cursor without re-fetching firstBatch.
    if (firstLeader === 'tab1') e1.dispose();
    else if (firstLeader === 'tab2') e2.dispose();
    else e3.dispose();

    await waitFor(() => {
      const seen = new Set(fetchedRoots.flatMap((f) => f.roots));
      return allRoots.every((id) => seen.has(id));
    }, 'failover leader finished remaining threads');

    const failoverCalls = fetchedRoots.filter((f) => f.tab !== firstLeader);
    assert.ok(failoverCalls.length >= 1, 'follower must take over leadership');
    for (const call of failoverCalls) {
      for (const r of call.roots) {
        assert.equal(firstBatch.includes(r), false, `failover leader must not re-fetch already-synced thread ${r}`);
      }
    }
    e1.dispose();
    e2.dispose();
    e3.dispose();
    ac.abort();
  });

  it('EC2: preempts on tap/write, jumps tapped thread ahead, handles resync_required/backoff, and stops Tier 3b cleanly on !archiveHeadroomOk or QuotaExceededError', async (t) => {
    const ac = new AbortController();
    t.after(() => ac.abort());
    const storage = makeStorage();
    const binding = makeDirectBinding('default', 'http://127.0.0.1:7710');

    // Part A: Plugin channel with 165 threads across 3 pages (100, 60, 5) -> newest 150 primary, older 15 archive;
    // stop archive when !archiveHeadroomOk() without advancing cursor/done, then resume cleanly after reload.
    let headroomOk = true;
    let pauseAfterFirstArchive = true;
    const seededTiers = new Map<string, string>();
    const archiveFetched: string[] = [];
    const pluginItems = Array.from({ length: 165 }, (_, i) =>
      makeTaggedItem(`p-th-${i + 1}`, ['message', 'channel:imp::auto'], { body: `m p-th-${i + 1}`, channel: 'imp::auto' }, 10_000 - i),
    );
    const fetchedOrder: string[] = [];
    let totalQueriesA = 0;

    const transportA = async (url: string, init?: RequestInit): Promise<Response> => {
      const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as Record<string, unknown>) : {};
      if (url.endsWith('/api/v1/query')) {
        totalQueriesA++;
        const op = body['op'];
        if (op === 'events_page') {
          return jsonRes({
            result: {
              store_uid: 'u12345678901', schema_version: 9, rev_epoch: 'ep_1', acl_epoch: 1,
              since_seq: Number((body['query'] as Record<string, unknown>)?.['since_seq'] ?? 0),
              head_seq: 50, events_floor_seq: 1, next_since: 50,
              has_more: false, truncated: false, resync_required: false, events: [],
            },
          });
        }
        if (op === 'tagged_page') {
          const q = (body['query'] ?? {}) as Record<string, unknown>;
          const tag = String(q['tag'] ?? '');
          if (tag === 'message') {
            const pageCap = q['before_ts'] === undefined ? 100 : 60;
            const page = paginateTaggedItems(pluginItems, q, pageCap);
            return jsonRes(
              { result: page },
              200,
              { etag: makeEtag('query', 'u12345678901', 'anon', 50, 1, `${tag}-${String(q['before_ts'] ?? 'h')}`), 'x-imp-rev-epoch': 'ep_1', 'x-imp-store-uid': 'u12345678901', 'x-imp-store-schema-version': '9', 'x-imp-store-seq': '50' },
            );
          }
          return jsonRes({ result: { items: [], exhausted: true } }, 200, { etag: makeEtag('query', 'u12345678901', 'anon', 50, 1, tag), 'x-imp-rev-epoch': 'ep_1', 'x-imp-store-uid': 'u12345678901', 'x-imp-store-schema-version': '9', 'x-imp-store-seq': '50' });
        }
        if (op === 'incoming_trees') {
          const q = body['query'] as Record<string, unknown>;
          assert.deepEqual(q['edge_kinds'], ['replies_to']);
          assert.deepEqual(q['exclusion'], { exclude_tags: ['superseded'] });
          assert.equal(q['limit'], 75);
          const roots = (q['root_ids'] as string[]) ?? [];
          fetchedOrder.push(...roots);
          for (const r of roots) {
            const idx = Number(r.replace('p-th-', ''));
            if (idx > 150 && r !== 'p-th-158') {
              archiveFetched.push(r);
              if (pauseAfterFirstArchive) {
                // Drop headroom after first archive chunk to prove zero fetch-evict spin.
                headroomOk = false;
              }
            }
          }
          return jsonRes({
            result: {
              store_uid: 'u12345678901', schema_version: 9, rev_epoch: 'ep_1', acl_epoch: 1, head_seq: 50,
              trees: roots.map((root_id) => ({
                root_id,
                result: { items: [], has_more: false },
                etag: makeEtag('query', 'u12345678901', 'anon', 50, 1, root_id),
                body_truncated: false,
              })),
              missing: [], has_more: false, truncated: false, remaining_root_ids: [],
            },
          });
        }
      }
      return jsonRes({ ok: true });
    };

    const { l2, rc } = makeTestCaches({
      transport: transportA,
      storeBases: binding.config.stores,
      archiveHeadroom: () => headroomOk,
      signal: ac.signal,
    });
    const origSeed = rc.seedIncomingTrees.bind(rc);
    const wrappedRc: ReadCache = {
      ...rc,
      seedIncomingTrees: async (res, q, opts) => {
        for (const t of res.trees) seededTiers.set(t.root_id, opts?.tier ?? 'primary');
        if (opts?.tier === 'archive') {
          assert.equal(opts.promoteL1, false, 'Tier 3b archive must set promoteL1: false');
        }
        return origSeed(res, q, opts);
      },
    };

    const eng = createSyncEngine({
      instanceId: 'inst2',
      principalHash: 'p2',
      storeId: 'default',
      client: { fetch: (u, i) => wrappedRc.request(u, i) },
      readCache: wrappedRc,
      offlineCache: l2,
      leaderLock: createLeaderLock({ locks: null, storage }),
      storage,
      getDirectBinding: () => binding,
      getActiveView: () => 'chat',
      getActiveChannel: () => 'main',
      getChannels: () => [{ id: 'imp::auto', isPlugin: true, muted: false }],
      getEnabledPages: () => [],
      getPinnedNavPages: () => [],
      getDisabledPlugins: () => [],
      isOnline: () => true,
      isHidden: () => false,
      tier2StartDelayMs: 5,
      tier3BatchSize: 5,
      tier3aPaceMs: 1,
      tier3bPaceMs: 1,
      preemptYieldMs: 10,
      signal: ac.signal,
    });

    // Tap an unsynced thread ahead of the queue.
    eng.noteUserActivity({ threadId: 'p-th-158' });
    eng.start();

    await waitFor(() => eng.stats().archivePausedForHeadroom, 'archive paused cleanly when headroom drops');
    assert.equal(seededTiers.get('p-th-1'), 'primary');
    assert.equal(seededTiers.get('p-th-150'), 'primary');
    assert.equal(seededTiers.get('p-th-151'), 'archive');
    // Tapped thread jumped ahead of normal queue order.
    assert.ok(fetchedOrder.indexOf('p-th-158') >= 0 && fetchedOrder.indexOf('p-th-158') < 10, `tapped thread should jump ahead, got index ${fetchedOrder.indexOf('p-th-158')}`);
    // Archive stopped after first chunk (5 items) instead of spinning through remaining archive threads.
    assert.deepEqual(archiveFetched, ['p-th-151', 'p-th-152', 'p-th-153', 'p-th-154', 'p-th-155']);
    const pausedCur = eng.stats().cursor.channelCursors['imp::auto'];
    assert.equal(pausedCur?.done, false, 'channel must not be marked done while archive roots remain unseeded');
    assert.equal(pausedCur?.beforeTs, 9_901, 'beforeTs must not advance past page 2 before its archive roots seed');
    const queriesAtPause = totalQueriesA;
    await new Promise((r) => setTimeout(r, 60));
    assert.equal(totalQueriesA, queriesAtPause, 'must emit 0 extra queries while archive is paused for headroom');
    eng.dispose();

    // Reload after headroom recovers -> resumes remaining page-2 + page-3 archive roots without duplicating prior ones.
    const fetchedBeforeReload = new Set(fetchedOrder);
    const reloadStartIdx = fetchedOrder.length;
    pauseAfterFirstArchive = false;
    headroomOk = true;
    const { l2: l2R, rc: rcR } = makeTestCaches({
      transport: transportA,
      storeBases: binding.config.stores,
      archiveHeadroom: () => headroomOk,
      signal: ac.signal,
    });
    const origSeedR = rcR.seedIncomingTrees.bind(rcR);
    const wrappedRcR: ReadCache = {
      ...rcR,
      seedIncomingTrees: async (res, q, opts) => {
        for (const t of res.trees) seededTiers.set(t.root_id, opts?.tier ?? 'primary');
        assert.equal(opts?.tier, 'archive', 'resumed roots must all seed as archive');
        assert.equal(opts?.promoteL1, false, 'resumed archive roots must set promoteL1: false');
        return origSeedR(res, q, opts);
      },
    };
    const engReload = createSyncEngine({
      instanceId: 'inst2',
      principalHash: 'p2',
      storeId: 'default',
      client: { fetch: (u, i) => wrappedRcR.request(u, i) },
      readCache: wrappedRcR,
      offlineCache: l2R,
      leaderLock: createLeaderLock({ locks: null, storage }),
      storage,
      getDirectBinding: () => binding,
      getActiveView: () => 'chat',
      getActiveChannel: () => 'main',
      getChannels: () => [{ id: 'imp::auto', isPlugin: true, muted: false }],
      getEnabledPages: () => [],
      getPinnedNavPages: () => [],
      getDisabledPlugins: () => [],
      isOnline: () => true,
      isHidden: () => false,
      tier2StartDelayMs: 5,
      tier3BatchSize: 5,
      tier3aPaceMs: 1,
      tier3bPaceMs: 1,
      preemptYieldMs: 10,
      signal: ac.signal,
    });
    engReload.start();
    await waitFor(() => engReload.stats().cursor.channelCursors['imp::auto']?.done === true, 'reloaded engine finished remaining archive');
    const reloadedRoots = fetchedOrder.slice(reloadStartIdx);
    assert.deepEqual(
      reloadedRoots,
      ['p-th-156', 'p-th-157', 'p-th-159', 'p-th-160', 'p-th-161', 'p-th-162', 'p-th-163', 'p-th-164', 'p-th-165'],
    );
    for (const r of reloadedRoots) {
      assert.equal(fetchedBeforeReload.has(r), false, `reload must not re-fetch ${r}`);
    }
    engReload.dispose();

    // Part B: resync_required: true with acl_changed clears store & restarts cleanly with bounded retry (no infinite spin).
    let eventsCalls = 0;
    let storeCleared = 0;
    const storageB = makeStorage();
    const { l2: l2B, rc: rcB } = makeTestCaches({
      transport: async (url: string, init?: RequestInit) => {
        const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as Record<string, unknown>) : {};
        if (url.endsWith('/api/v1/query') && body['op'] === 'events_page') {
          eventsCalls++;
          if (eventsCalls === 1) {
            return jsonRes({
              result: {
                store_uid: 'u12345678901', schema_version: 9, rev_epoch: 'ep_2', acl_epoch: 2,
                since_seq: 0, head_seq: 120, events_floor_seq: 100, next_since: 120,
                has_more: false, truncated: false, resync_required: true, resync_reason: 'acl_changed', events: [],
              },
            });
          }
          return jsonRes({
            result: {
              store_uid: 'u12345678901', schema_version: 9, rev_epoch: 'ep_2', acl_epoch: 2,
              since_seq: 120, head_seq: 120, events_floor_seq: 100, next_since: 120,
              has_more: false, truncated: false, resync_required: false, events: [],
            },
          });
        }
        return jsonRes({ result: { items: [], exhausted: true } });
      },
      storeBases: binding.config.stores,
      signal: ac.signal,
    });
    const origClearStore = rcB.clearStore.bind(rcB);
    const rcBWrapped: ReadCache = {
      ...rcB,
      clearStore: (s) => { storeCleared++; origClearStore(s); },
    };
    const engB = createSyncEngine({
      instanceId: 'inst2b',
      principalHash: 'p2',
      storeId: 'default',
      client: { fetch: (u, i) => rcBWrapped.request(u, i) },
      readCache: rcBWrapped,
      offlineCache: l2B,
      leaderLock: createLeaderLock({ locks: null, storage: storageB }),
      storage: storageB,
      getDirectBinding: () => binding,
      getActiveView: () => 'chat',
      getActiveChannel: () => 'main',
      getChannels: () => [],
      getEnabledPages: () => [],
      getPinnedNavPages: () => [],
      getDisabledPlugins: () => [],
      isOnline: () => true,
      isHidden: () => false,
      tier2StartDelayMs: 5,
      signal: ac.signal,
    });
    engB.start();
    await waitFor(() => engB.stats().resyncCount >= 1 && eventsCalls >= 2, 'acl_changed resync handled');
    assert.equal(storeCleared >= 1, true, 'acl_changed must clear store');
    await new Promise((r) => setTimeout(r, 80));
    assert.equal(eventsCalls, 2, 'must not infinite-loop after resync completes');
    engB.dispose();

    // Part C: unbound cold cursor seeds `since_seq` from `getInitialSinceSeq` (live SSE watermark)
    // so historical pre-boot ACL events are not replayed over a fresh same-boot IDB checkpoint,
    // while a persisted cursor still wins over `getInitialSinceSeq`.
    const seenSinceC: number[] = [];
    let clearedC = 0;
    const storageC = makeStorage();
    const { l2: l2C, rc: rcC } = makeTestCaches({
      transport: async (url: string, init?: RequestInit) => {
        const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as Record<string, unknown>) : {};
        if (url.endsWith('/api/v1/query') && body['op'] === 'events_page') {
          const since = Number((body['query'] as Record<string, unknown>)?.['since_seq'] ?? -1);
          seenSinceC.push(since);
          if (since === 0) {
            return jsonRes({
              result: {
                store_uid: 'u12345678901', schema_version: 9, rev_epoch: 'ep_3', acl_epoch: 4,
                since_seq: 0, head_seq: 80, events_floor_seq: 0, next_since: 80,
                has_more: false, truncated: false, resync_required: true, resync_reason: 'acl_changed', events: [],
              },
            });
          }
          return jsonRes({
            result: {
              store_uid: 'u12345678901', schema_version: 9, rev_epoch: 'ep_3', acl_epoch: 4,
              since_seq: since, head_seq: 80, events_floor_seq: 0, next_since: 80,
              has_more: false, truncated: false, resync_required: false, events: [],
            },
          });
        }
        return jsonRes({ result: { items: [], exhausted: true } });
      },
      storeBases: binding.config.stores,
      signal: ac.signal,
    });
    const rcCWrapped: ReadCache = {
      ...rcC,
      clearStore: (s) => { clearedC++; rcC.clearStore(s); },
    };
    const engC = createSyncEngine({
      instanceId: 'inst2c',
      principalHash: 'p2',
      storeId: 'default',
      client: { fetch: (u, i) => rcCWrapped.request(u, i) },
      readCache: rcCWrapped,
      offlineCache: l2C,
      leaderLock: createLeaderLock({ locks: null, storage: storageC }),
      storage: storageC,
      getDirectBinding: () => binding,
      getInitialSinceSeq: (sid) => (sid === 'default' ? 80 : 0),
      getActiveView: () => 'chat',
      getActiveChannel: () => 'main',
      getChannels: () => [],
      getEnabledPages: () => [],
      getPinnedNavPages: () => [],
      getDisabledPlugins: () => [],
      isOnline: () => true,
      isHidden: () => false,
      tier2StartDelayMs: 5,
      signal: ac.signal,
    });
    engC.start();
    await waitFor(() => seenSinceC.length >= 1 && engC.stats().cursor.eventsSeq === 80, 'cold cursor seeded at 80');
    assert.deepEqual(seenSinceC, [80], 'unbound cold cursor must start at live SSE watermark');
    assert.equal(clearedC, 0, 'cold cursor at live watermark must not wipe readCache/IDB');
    assert.equal(engC.stats().cursor.aclEpoch, 4);
    engC.dispose();

    const engC2 = createSyncEngine({
      instanceId: 'inst2c',
      principalHash: 'p2',
      storeId: 'default',
      client: { fetch: (u, i) => rcCWrapped.request(u, i) },
      readCache: rcCWrapped,
      offlineCache: l2C,
      leaderLock: createLeaderLock({ locks: null, storage: storageC }),
      storage: storageC,
      getDirectBinding: () => binding,
      getInitialSinceSeq: () => 999,
      getActiveView: () => 'chat',
      getActiveChannel: () => 'main',
      getChannels: () => [],
      getEnabledPages: () => [],
      getPinnedNavPages: () => [],
      getDisabledPlugins: () => [],
      isOnline: () => true,
      isHidden: () => false,
      tier2StartDelayMs: 5,
      signal: ac.signal,
    });
    engC2.start();
    await waitFor(() => seenSinceC.length >= 2, 'persisted cursor polled');
    assert.equal(seenSinceC[1], 80, 'persisted cursor must take precedence over getInitialSinceSeq');
    engC2.dispose();
    ac.abort();
  });

  it('EC3 & EC4: monolith mode obeys 0 /api/v1/* + stop on 404, filters heartbeats, coalesces inactive/hidden refreshes with >10m telemetry backoff, and honors constrained-network/frame/demo guards', async (t) => {
    const ac = new AbortController();
    t.after(() => ac.abort());
    const storage = makeStorage();
    const seenUrls: string[] = [];
    let hidden = false;
    let fakeNow = 1_000_000;

    // Heartbeat filter oracle
    assert.equal(isVolatileHeartbeatEvent({ kind: 'agent.heartbeat', target: 'agent:w1' }, new Map()), true);
    assert.equal(isVolatileHeartbeatEvent({ kind: 'lease.renewed', target: 'task:1' }, new Map()), true);
    assert.equal(isVolatileHeartbeatEvent({ kind: 'trace.step', target: 'agent:w1' }, new Map()), true);
    const digests = new Map<string, string>();
    // First semantic observation sets baseline; second with only heartbeat_ms changed is pure heartbeat noise.
    assert.equal(
      isVolatileHeartbeatEvent({ kind: 'node.put', target: 'agent:w1', payload: { id: 'agent:w1', tags: ['actor', 'agent'], body: { name: 'w1', status: 'working', last_heartbeat_at: 100 } } }, digests),
      false,
    );
    assert.equal(
      isVolatileHeartbeatEvent({ kind: 'node.put', target: 'agent:w1', payload: { id: 'agent:w1', tags: ['actor', 'agent'], body: { name: 'w1', status: 'working', last_heartbeat_at: 200 } } }, digests),
      true,
    );

    const { l2, rc } = makeTestCaches({
      transport: async (url: string) => {
        seenUrls.push(url);
        assert.equal(url.includes('/api/v1/'), false, 'monolith mode must emit 0 /api/v1/*');
        assert.equal(url.includes('/api/state') || url.includes('/api/mvp/plugins'), false, 'must never call /api/state or /api/mvp/plugins');
        if (url.includes('thread_root_id=th-missing')) {
          return jsonRes({ error: 'not found' }, 404);
        }
        return jsonRes({ ok: true, items: [], tasks: [], posts: [], reply_summaries: {}, has_more: false }, 200, { etag: makeEtag('tasks') });
      },
      signal: ac.signal,
    });

    const eng = createSyncEngine({
      instanceId: 'inst3',
      principalHash: 'p3',
      storeId: 'default',
      client: { fetch: (u, i) => rc.request(u, i) },
      readCache: rc,
      offlineCache: l2,
      leaderLock: createLeaderLock({ locks: null, storage }),
      storage,
      getDirectBinding: () => null,
      getActiveView: () => 'chat',
      getActiveChannel: () => 'main',
      getChannels: () => [{ id: 'main', isPlugin: false, muted: false, threadIds: ['th-missing', 'th-after-404'] }],
      getEnabledPages: () => [
        { id: 'chat', plugin: 'swarm' },
        { id: 'tasks', plugin: 'tasks' },
        { id: 'agents', plugin: 'swarm' },
        { id: 'diff', plugin: 'diff' },
      ],
      getPinnedNavPages: () => [
        { id: 'tasks', plugin: 'tasks', entryUrl: '/plugin-assets/tasks/0123456789abcdef/ui/dist/entry.bundle.js', styleBundleUrl: '/plugin-assets/tasks/0123456789abcdef/ui/dist/style.bundle.css' },
      ],
      getDisabledPlugins: () => ['diff'],
      isOnline: () => true,
      isHidden: () => hidden,
      now: () => fakeNow,
      tier2StartDelayMs: 5,
      tier3aPaceMs: 2,
      coalesceMs: { fastActive: 15, mediumActive: 25, slowActive: 35, fastHidden: 25, mediumHidden: 35, slowHidden: 45 },
      hiddenTelemetryStopMs: 600_000,
      signal: ac.signal,
    });

    eng.start();
    await waitFor(() => seenUrls.some((u) => u.includes('thread_root_id=th-missing')), 'monolith T3a hit 404 thread');
    await new Promise((r) => setTimeout(r, 40));
    // Stopped on 404 (never fetched th-after-404) and skipped disabled plugin 'diff'.
    assert.equal(seenUrls.some((u) => u.includes('th-after-404')), false, 'monolith T3a must stop on 404');
    assert.equal(seenUrls.some((u) => u.includes('/api/diff/')), false, 'must skip disabled plugin');
    assert.equal(seenUrls.some((u) => u.includes('/plugin-assets/tasks/')), true, 'pinned-nav JS/CSS warmed');

    // Inactive-view SSE invalidation coalesces multiple events into 1 refresh.
    const beforeCoalesce = seenUrls.length;
    const inv: DomainInvalidationEvent = { storeId: 'default', storeUid: 'u1', asOfSeq: 10, domains: ['tasks'], viewerDomains: [], resync: false };
    eng.onDomainInvalidated(inv);
    eng.onDomainInvalidated({ ...inv, asOfSeq: 11 });
    eng.onDomainInvalidated({ ...inv, asOfSeq: 12 });
    await waitFor(() => seenUrls.slice(beforeCoalesce).some((u) => u.startsWith('/api/tasks')), 'coalesced tasks refresh');
    assert.equal(seenUrls.slice(beforeCoalesce).filter((u) => u.startsWith('/api/tasks')).length, 1, '3 rapid SSE invalidations must coalesce to 1 refresh');

    // Hidden > 10 min stops noisy telemetry (agents/quota), catches up once on visible.
    hidden = true;
    eng.onVisibilityChange(true);
    fakeNow += 610_000;
    const beforeHiddenTel = seenUrls.length;
    eng.onDomainInvalidated({ storeId: 'default', storeUid: 'u1', asOfSeq: 20, domains: ['agents', 'quota'], viewerDomains: [], resync: false });
    await new Promise((r) => setTimeout(r, 80));
    assert.equal(seenUrls.length, beforeHiddenTel, 'telemetry refreshes must stop when hidden > 10 min');

    hidden = false;
    eng.onVisibilityChange(false);
    await waitFor(() => seenUrls.slice(beforeHiddenTel).some((u) => u.includes('/api/roles/pools') || u.includes('/api/quota/summary')), 'telemetry catches up on visible');
    eng.dispose();

    // Constrained-network / frame / demo guards emit 0 requests.
    for (const guardCase of [
      { label: 'saveData', patch: { getConnection: () => ({ saveData: true }) } },
      { label: '2g', patch: { getConnection: () => ({ effectiveType: '2g' }) } },
      { label: 'slow-2g', patch: { getConnection: () => ({ effectiveType: 'slow-2g' }) } },
      { label: 'lowData', patch: { getHostConstraints: () => ({ lowData: true }) } },
      { label: 'lowPower', patch: { getHostConstraints: () => ({ lowPower: true }) } },
      { label: 'offline', patch: { isOnline: () => false } },
      { label: 'frame', patch: { isFrame: () => true } },
      { label: 'demo', patch: { demoMode: true } },
    ] as const) {
      let guardCalls = 0;
      const gStorage = makeStorage();
      const { l2: gL2, rc: gRc } = makeTestCaches({
        transport: async () => { guardCalls++; return jsonRes({ ok: true }); },
        signal: ac.signal,
      });
      const gEng = createSyncEngine({
        instanceId: `g-${guardCase.label}`,
        principalHash: 'pg',
        storeId: 'default',
        client: { fetch: (u, i) => gRc.request(u, i) },
        readCache: gRc,
        offlineCache: gL2,
        leaderLock: createLeaderLock({ locks: null, storage: gStorage }),
        storage: gStorage,
        getDirectBinding: () => null,
        getActiveView: () => 'chat',
        getActiveChannel: () => 'main',
        getChannels: () => [{ id: 'main', isPlugin: false, muted: false, threadIds: ['t1'] }],
        getEnabledPages: () => [{ id: 'tasks', plugin: 'tasks' }],
        getPinnedNavPages: () => [],
        getDisabledPlugins: () => [],
        isOnline: () => true,
        isHidden: () => false,
        tier2StartDelayMs: 1,
        ...guardCase.patch,
        signal: ac.signal,
      });
      gEng.start();
      gEng.onDomainInvalidated({ storeId: 'default', storeUid: 'u1', asOfSeq: 1, domains: ['tasks'], viewerDomains: [], resync: false });
      await new Promise((r) => setTimeout(r, 40));
      assert.equal(guardCalls, 0, `guard ${guardCase.label} must emit 0 requests`);
      gEng.dispose();
    }

    ac.abort();
  });

  it('EC5: cross-restart identical rev_epoch runs bounded delta with 0 thread re-download, and 401/store-switch/purge aborts & wipes cursor', async (t) => {
    const ac = new AbortController();
    t.after(() => ac.abort());
    const storage = makeStorage();
    const binding = makeDirectBinding('default', 'http://127.0.0.1:7710');
    let eventsPages = 0;
    let treeBatches = 0;
    let authStatus = 200;

    const { l2, rc } = makeTestCaches({
      transport: async (url: string, init?: RequestInit) => {
        if (authStatus === 401) return jsonRes({ error: 'unauthorized' }, 401);
        const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as Record<string, unknown>) : {};
        if (url.endsWith('/api/v1/query')) {
          if (body['op'] === 'events_page') {
            eventsPages++;
            return jsonRes({
              result: {
                store_uid: 'u12345678901', schema_version: 9, rev_epoch: 'ep_same', acl_epoch: 1,
                since_seq: Number((body['query'] as Record<string, unknown>)?.['since_seq'] ?? 0),
                head_seq: 100 + eventsPages,
                events_floor_seq: 1,
                next_since: 100 + eventsPages,
                has_more: false, truncated: false, resync_required: false, events: [],
              },
            });
          }
          if (body['op'] === 'tagged_page') {
            const q = (body['query'] ?? {}) as Record<string, unknown>;
            const tag = String(q['tag'] ?? '');
            const page = tag === 'message'
              ? paginateTaggedItems([makeTaggedItem('th-keep', ['message', 'channel:main'], { body: 'hi' }, 500)], q)
              : { items: [], exhausted: true };
            return jsonRes({ result: page }, 200, { etag: makeEtag('query', 'u12345678901', 'anon', 101, 1, tag), 'x-imp-rev-epoch': 'ep_same', 'x-imp-store-uid': 'u12345678901', 'x-imp-store-schema-version': '9', 'x-imp-store-seq': '101' });
          }
          if (body['op'] === 'incoming_trees') {
            treeBatches++;
            return jsonRes({
              result: {
                store_uid: 'u12345678901', schema_version: 9, rev_epoch: 'ep_same', acl_epoch: 1, head_seq: 101,
                trees: [{
                  root_id: 'th-keep',
                  result: { items: [], has_more: false },
                  etag: makeEtag('query', 'u12345678901', 'anon', 101, 1, 'th-keep'),
                  body_truncated: false,
                }],
                missing: [], has_more: false, truncated: false, remaining_root_ids: [],
              },
            });
          }
        }
        return jsonRes({ ok: true });
      },
      storeBases: binding.config.stores,
      signal: ac.signal,
    });

    const eng = createSyncEngine({
      instanceId: 'inst5',
      principalHash: 'p5',
      storeId: 'default',
      client: { fetch: (u, i) => rc.request(u, i) },
      readCache: rc,
      offlineCache: l2,
      leaderLock: createLeaderLock({ locks: null, storage }),
      storage,
      getDirectBinding: () => binding,
      getActiveView: () => 'chat',
      getActiveChannel: () => 'main',
      getChannels: () => [{ id: 'main', isPlugin: false, muted: false }],
      getEnabledPages: () => [],
      getPinnedNavPages: () => [],
      getDisabledPlugins: () => [],
      isOnline: () => true,
      isHidden: () => false,
      tier2StartDelayMs: 5,
      tier3aPaceMs: 2,
      signal: ac.signal,
    });

    eng.start();
    await waitFor(() => treeBatches === 1 && eng.stats().cursor.eventsSeq >= 101, 'initial sync done');
    assert.ok(storage.length >= 1, 'cursor persisted');

    // Cross-restart reconnect with identical rev_epoch -> runs 1 bounded events_page delta, 0 thread re-download.
    const prevEvents = eventsPages;
    eng.onReconnect('default', 'hello_reconnect');
    await waitFor(() => eventsPages > prevEvents, 'reconnect delta ran');
    await new Promise((r) => setTimeout(r, 40));
    assert.equal(treeBatches, 1, 'untouched cached threads must not re-download on identical rev_epoch reconnect');

    // 401 pauses sync and purges persisted cursor.
    authStatus = 401;
    eng.onReconnect('default', 'auth_probe');
    await waitFor(() => eng.stats().authPaused, '401 paused sync engine');
    assert.equal(storage.length, 0, '401 must purge persisted sync cursor');

    eng.dispose();
    ac.abort();
  });

  it('R2-1: unwraps TaggedPageItem envelopes, uses next_before_ts/id across >20 pages, discovers channels & cacheable view_class, and includes untagged main roots', async (t) => {
    const ac = new AbortController();
    t.after(() => ac.abort());
    const storage = makeStorage();
    const binding = makeDirectBinding('default', 'http://127.0.0.1:7710');
    const seenTags: string[] = [];
    const seenMessageQueries: Array<Record<string, unknown>> = [];
    const syncedRoots: string[] = [];

    // 23 main items (including untagged main + 1 unlisted-channel item that must be skipped) + 1 discovered plugin + 1 user channel item.
    // Every node has updated_at = 999_999 while created_at decreases so paginating on updated_at would stall.
    const mainItems: MockTaggedItem[] = Array.from({ length: 23 }, (_, i) =>
      makeTaggedItem(
        `m-${i + 1}`,
        i === 0 ? ['message'] : ['message', 'channel:main'],
        { body: `main ${i + 1}` },
        5_000 - i,
        999_999,
      ),
    );
    const allMessages: MockTaggedItem[] = [
      ...mainItems,
      makeTaggedItem('hidden-1', ['message', 'channel:unlisted-bg'], { body: 'skip me' }, 4_900, 999_999),
      makeTaggedItem('pl-1', ['message', 'channel:imp::bot'], { body: 'bot 1' }, 4_800, 999_999),
      makeTaggedItem('us-1', ['message', 'channel:design'], { body: 'design 1' }, 4_700, 999_999),
    ];

    const hdrs = (q: string) => ({
      etag: makeEtag('query', 'u12345678901', 'anon', 10, 1, q),
      'x-imp-rev-epoch': 'ep_r2',
      'x-imp-store-uid': 'u12345678901',
      'x-imp-store-schema-version': '9',
      'x-imp-store-seq': '10',
    });

    const { l2, rc } = makeTestCaches({
      transport: async (url: string, init?: RequestInit) => {
        const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as Record<string, unknown>) : {};
        if (!url.endsWith('/api/v1/query')) return jsonRes({ ok: true });
        const op = body['op'];
        const q = (body['query'] ?? {}) as Record<string, unknown>;
        if (op === 'events_page') {
          return jsonRes({
            result: {
              store_uid: 'u12345678901', schema_version: 9, rev_epoch: 'ep_r2', acl_epoch: 1,
              since_seq: Number(q['since_seq'] ?? 0), head_seq: 10, events_floor_seq: 0, next_since: 10,
              has_more: false, truncated: false, resync_required: false, events: [],
            },
          });
        }
        if (op === 'tagged_page') {
          const tag = String(q['tag'] ?? '');
          seenTags.push(tag);
          if (tag === 'plugin_channel') {
            return jsonRes({
              result: {
                items: [
                  makeTaggedItem('channel:imp::bot', ['channel', 'plugin_channel'], { id: 'imp::bot', plugin: 'bot' }, 100),
                  makeTaggedItem('channel:imp::off', ['channel', 'plugin_channel'], { id: 'imp::off', plugin: 'off', enabled: false }, 99),
                ],
                exhausted: true,
              },
            }, 200, hdrs('pc'));
          }
          if (tag === 'user_channel') {
            return jsonRes({
              result: {
                items: [makeTaggedItem('channel:design', ['channel', 'user_channel'], { id: 'design' }, 100)],
                exhausted: true,
              },
            }, 200, hdrs('uc'));
          }
          if (tag === 'view_class') {
            return jsonRes({
              result: {
                items: [
                  makeTaggedItem('vc-bad', ['view_class'], { tainted: true, lifecycle: 'active' }, 200),
                  makeTaggedItem('vc-ok', ['view_class'], { tainted: false, ring: 'ring2', lifecycle: 'active' }, 199),
                ],
                exhausted: true,
              },
            }, 200, hdrs('vc'));
          }
          if (tag === 'message') {
            seenMessageQueries.push(q);
            // Force 1 item per page so main spans > 20 pages (24 items incl. hidden-1).
            const page = paginateTaggedItems(allMessages, q, 1);
            const reqKey = Array.isArray(q['require_tags']) ? (q['require_tags'] as string[]).join(',') : 'main';
            return jsonRes({ result: page }, 200, hdrs(`msg-${reqKey}-${String(q['before_ts'] ?? 'h')}-${String(q['before_id'] ?? '')}`));
          }
          return jsonRes({ result: { items: [], exhausted: true } }, 200, hdrs(tag));
        }
        if (op === 'incoming_trees') {
          const roots = (q['root_ids'] as string[]) ?? [];
          syncedRoots.push(...roots);
          return jsonRes({
            result: {
              store_uid: 'u12345678901', schema_version: 9, rev_epoch: 'ep_r2', acl_epoch: 1, head_seq: 10,
              trees: roots.map((root_id) => ({
                root_id,
                result: { items: [], has_more: false },
                etag: makeEtag('query', 'u12345678901', 'anon', 10, 1, root_id),
                body_truncated: false,
              })),
              missing: [], has_more: false, truncated: false, remaining_root_ids: [],
            },
          });
        }
        return jsonRes({ ok: true });
      },
      storeBases: binding.config.stores,
      signal: ac.signal,
    });

    const eng = createSyncEngine({
      instanceId: 'inst-r2-1',
      principalHash: 'p1',
      storeId: 'default',
      client: { fetch: (u, i) => rc.request(u, i) },
      readCache: rc,
      offlineCache: l2,
      leaderLock: createLeaderLock({ locks: null, storage }),
      storage,
      getDirectBinding: () => binding,
      getActiveView: () => 'chat',
      getActiveChannel: () => 'main',
      getChannels: () => [{ id: 'main' }],
      getEnabledPages: () => [{ id: 'views', plugin: 'views' }],
      getPinnedNavPages: () => [],
      getDisabledPlugins: () => [],
      isOnline: () => true,
      isHidden: () => false,
      tier2StartDelayMs: 1,
      tier3BatchSize: 10,
      tier3aPaceMs: 1,
      tier3bPaceMs: 1,
      signal: ac.signal,
    });
    eng.start();

    await waitFor(() => {
      const cc = eng.stats().cursor.channelCursors;
      return cc['main']?.done === true && cc['imp::bot']?.done === true && cc['design']?.done === true;
    }, 'all 23+ main pages and discovered channels synced');

    for (let i = 1; i <= 23; i++) {
      assert.equal(syncedRoots.includes(`m-${i}`), true, `expected m-${i} synced (incl. untagged m-1 and >20 pages)`);
    }
    assert.equal(syncedRoots.includes('pl-1'), true, 'discovered plugin_channel thread synced');
    assert.equal(syncedRoots.includes('us-1'), true, 'discovered user_channel thread synced');
    assert.equal(syncedRoots.includes('hidden-1'), false, 'unlisted non-main channel thread excluded from main');
    assert.equal(eng.stats().cursor.channelCursors['imp::off'], undefined, 'disabled plugin_channel skipped');
    assert.equal(seenTags.includes('view_instance'), true, 'cacheable view_class envelope warmed view_instance');

    const mainQ = seenMessageQueries.find((q) => !q['require_tags']);
    assert.ok(mainQ, 'main query omits require_tags to include untagged messages');
    assert.deepEqual(mainQ['exclude_out_edge_kinds'], ['replies_to', 'forked_from']);
    const mainExcl = ((mainQ['exclusion'] as Record<string, unknown>)['exclude_tags'] as string[]) ?? [];
    for (const want of ['superseded', 'ephemeral', 'deleted', 'channel:imp::bot', 'channel:design']) {
      assert.equal(mainExcl.includes(want), true, `main exclude_tags should include ${want}`);
    }
    assert.equal(seenMessageQueries.some((q) => q['before_ts'] === 5_000 && q['before_id'] === 'm-1'), true, 'paginated using next_before_ts/next_before_id, not updated_at');
    assert.equal(seenMessageQueries.some((q) => q['before_ts'] === 999_999), false, 'must never paginate on node.updated_at');

    eng.dispose();
    ac.abort();
  });

  it('R2-2: stops without 0ms spin on terminal 4xx / outcome.rejected / 429, and restarts Tier 1-3 on post-sync resync_required', async (t) => {
    const ac = new AbortController();
    t.after(() => ac.abort());
    const binding = makeDirectBinding('default', 'http://127.0.0.1:7710');
    const hdrs = (q: string, re = 'ep_1', seq = 10) => ({
      etag: makeEtag('query', 'u12345678901', 'anon', seq, 1, q),
      'x-imp-rev-epoch': re,
      'x-imp-store-uid': 'u12345678901',
      'x-imp-store-schema-version': '9',
      'x-imp-store-seq': String(seq),
    });

    for (const mode of ['events_403', 'events_429', 'tagged_t3_403', 'trees_400', 'trees_404', 'trees_rejected_epoch', 'trees_rejected_fence', 'trees_quota'] as const) {
      const storage = makeStorage();
      if (mode === 'tagged_t3_403' || mode.startsWith('trees_')) {
        storage.setItem(
          `imp-ui-v2:sync:inst-${mode}:p1:default`,
          JSON.stringify({
            v: 1, storeUid: 'u12345678901', schemaVersion: 9, revEpoch: 'ep_1', aclEpoch: 1,
            eventsSeq: 10, tier1Done: true, tier2Done: true, syncedThreads: [], channelCursors: {}, archivePaused: false,
          }),
        );
      }
      const counts = { events: 0, msgTagged: 0, trees: 0 };
      const { l2, rc } = makeTestCaches({
        transport: async (url: string, init?: RequestInit) => {
          const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as Record<string, unknown>) : {};
          if (!url.endsWith('/api/v1/query')) return jsonRes({ ok: true });
          const op = body['op'];
          const q = (body['query'] ?? {}) as Record<string, unknown>;
          if (op === 'events_page') {
            counts.events++;
            if (mode === 'events_403') return jsonRes({ error: 'forbidden' }, 403);
            if (mode === 'events_429') return jsonRes({ error: 'rate limited' }, 429);
            return jsonRes({
              result: {
                store_uid: 'u12345678901', schema_version: 9, rev_epoch: 'ep_1', acl_epoch: 1,
                since_seq: 10, head_seq: 10, events_floor_seq: 0, next_since: 10,
                has_more: false, truncated: false, resync_required: false, events: [],
              },
            });
          }
          if (op === 'tagged_page') {
            const tag = String(q['tag'] ?? '');
            if (tag === 'message' || tag === 'channel:main') {
              counts.msgTagged++;
              if (mode === 'tagged_t3_403') return jsonRes({ error: 'forbidden' }, 403);
              return jsonRes({
                result: { items: [makeTaggedItem('th-err', ['message', 'channel:main'], { body: 'x' }, 100)], exhausted: true },
              }, 200, hdrs('m'));
            }
            return jsonRes({ result: { items: [], exhausted: true } }, 200, hdrs(tag));
          }
          if (op === 'incoming_trees') {
            counts.trees++;
            if (mode === 'trees_400') return jsonRes({ error: 'bad request' }, 400);
            if (mode === 'trees_404') return jsonRes({ error: 'not found' }, 404);
            return jsonRes({
              result: {
                store_uid: 'u12345678901', schema_version: 9, rev_epoch: 'ep_1', acl_epoch: 1, head_seq: 10,
                trees: [{ root_id: 'th-err', result: { items: [], has_more: false }, etag: makeEtag('query', 'u12345678901', 'anon', 10, 1, 'th-err'), body_truncated: false }],
                missing: [], has_more: false, truncated: false, remaining_root_ids: [],
              },
            });
          }
          return jsonRes({ ok: true });
        },
        storeBases: binding.config.stores,
        signal: ac.signal,
      });
      const origSeed = rc.seedIncomingTrees.bind(rc);
      const wrappedRc: ReadCache = {
        ...rc,
        seedIncomingTrees: async (res, q, opts) => {
          if (mode === 'trees_rejected_epoch') return { seeded: 0, evicted: 0, rejected: true, reason: 'rev_epoch' };
          if (mode === 'trees_rejected_fence') return { seeded: 0, evicted: 0, rejected: true, reason: 'missing_fence' };
          if (mode === 'trees_quota') throw new DOMException('quota exceeded', 'QuotaExceededError');
          return origSeed(res, q, opts);
        },
      };
      const eng = createSyncEngine({
        instanceId: `inst-${mode}`,
        principalHash: 'p1',
        storeId: 'default',
        client: { fetch: (u, i) => wrappedRc.request(u, i) },
        readCache: wrappedRc,
        offlineCache: l2,
        leaderLock: createLeaderLock({ locks: null, storage }),
        storage,
        getDirectBinding: () => binding,
        getActiveView: () => 'chat',
        getActiveChannel: () => 'main',
        getChannels: () => [{ id: 'main' }, { id: 'ops' }],
        getEnabledPages: () => [],
        getPinnedNavPages: () => [],
        getDisabledPlugins: () => [],
        isOnline: () => true,
        isHidden: () => false,
        tier2StartDelayMs: 1,
        tier3aPaceMs: 1,
        signal: ac.signal,
      });
      eng.start();
      await waitFor(
        () => (mode.startsWith('events_') ? counts.events >= 1 : mode === 'tagged_t3_403' ? counts.msgTagged >= 1 : counts.trees >= 1),
        `${mode} first request`,
        1_500,
      );
      await new Promise((r) => setTimeout(r, 120));
      if (mode === 'events_403') {
        assert.equal(counts.events, 1, 'events_403 must not retry');
        assert.equal(counts.msgTagged, 0, 'events_403 must fail closed before progressive sync');
        assert.equal(eng.stats().consecutiveErrors, 0);
      } else if (mode === 'events_429') {
        assert.equal(counts.events, 1, 'events_429 must back off');
        assert.equal(eng.stats().consecutiveErrors, 1);
      } else if (mode === 'tagged_t3_403') {
        assert.equal(counts.msgTagged, 1, 'tagged_t3_403 must not spin');
      } else {
        assert.equal(counts.trees, 1, `${mode} must not spin`);
        assert.equal(eng.stats().cursor.syncedThreads.includes('th-err'), false, `${mode} must not mark thread synced`);
        if (mode === 'trees_rejected_epoch') assert.equal(eng.stats().consecutiveErrors, 1, 'rejected epoch must back off');
        if (mode === 'trees_quota') assert.equal(eng.stats().archivePausedForHeadroom, true);
      }
      eng.dispose();
    }

    // Post-sync reconnect resync_required must re-arm needsProgressivePass and restart Tier 1-3.
    const storageRs = makeStorage();
    let phase: 'initial' | 'resync_once' | 'after' = 'initial';
    let rsEvents = 0;
    const rsTrees: string[] = [];
    const { l2: l2Rs, rc: rcRs } = makeTestCaches({
      transport: async (url: string, init?: RequestInit) => {
        const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as Record<string, unknown>) : {};
        if (!url.endsWith('/api/v1/query')) return jsonRes({ ok: true });
        const op = body['op'];
        const q = (body['query'] ?? {}) as Record<string, unknown>;
        const re = phase === 'initial' ? 'ep_1' : 'ep_2';
        const seq = phase === 'initial' ? 10 : 25;
        if (op === 'events_page') {
          rsEvents++;
          if (phase === 'resync_once') {
            phase = 'after';
            return jsonRes({
              result: {
                store_uid: 'u12345678901', schema_version: 9, rev_epoch: 'ep_2', acl_epoch: 1,
                since_seq: Number(q['since_seq'] ?? 0), head_seq: 25, events_floor_seq: 20, next_since: 25,
                has_more: false, truncated: false, resync_required: true, resync_reason: 'rev_epoch_changed', events: [],
              },
            });
          }
          return jsonRes({
            result: {
              store_uid: 'u12345678901', schema_version: 9, rev_epoch: re, acl_epoch: 1,
              since_seq: Number(q['since_seq'] ?? 0), head_seq: seq, events_floor_seq: 0, next_since: seq,
              has_more: false, truncated: false, resync_required: false, events: [],
            },
          });
        }
        if (op === 'tagged_page') {
          const tag = String(q['tag'] ?? '');
          if (tag === 'message') {
            const ids = phase === 'initial' ? ['th-1'] : ['th-1', 'th-2'];
            const page = paginateTaggedItems(ids.map((id, i) => makeTaggedItem(id, ['message', 'channel:main'], { body: id }, 500 - i)), q);
            return jsonRes({ result: page }, 200, hdrs(`m-${re}`, re, seq));
          }
          return jsonRes({ result: { items: [], exhausted: true } }, 200, hdrs(`${tag}-${re}`, re, seq));
        }
        if (op === 'incoming_trees') {
          const roots = (q['root_ids'] as string[]) ?? [];
          rsTrees.push(...roots);
          return jsonRes({
            result: {
              store_uid: 'u12345678901', schema_version: 9, rev_epoch: re, acl_epoch: 1, head_seq: seq,
              trees: roots.map((root_id) => ({
                root_id,
                result: { items: [], has_more: false },
                etag: makeEtag('query', 'u12345678901', 'anon', seq, 1, `${root_id}-${re}`),
                body_truncated: false,
              })),
              missing: [], has_more: false, truncated: false, remaining_root_ids: [],
            },
          });
        }
        return jsonRes({ ok: true });
      },
      storeBases: binding.config.stores,
      signal: ac.signal,
    });
    const engRs = createSyncEngine({
      instanceId: 'inst-r2-rs',
      principalHash: 'p1',
      storeId: 'default',
      client: { fetch: (u, i) => rcRs.request(u, i) },
      readCache: rcRs,
      offlineCache: l2Rs,
      leaderLock: createLeaderLock({ locks: null, storage: storageRs }),
      storage: storageRs,
      getDirectBinding: () => binding,
      getActiveView: () => 'chat',
      getActiveChannel: () => 'main',
      getChannels: () => [{ id: 'main' }],
      getEnabledPages: () => [],
      getPinnedNavPages: () => [],
      getDisabledPlugins: () => [],
      isOnline: () => true,
      isHidden: () => false,
      tier2StartDelayMs: 1,
      tier3aPaceMs: 1,
      signal: ac.signal,
    });
    engRs.start();
    await waitFor(() => engRs.stats().cursor.channelCursors['main']?.done === true, 'initial sync completed');
    assert.deepEqual(rsTrees, ['th-1']);

    phase = 'resync_once';
    engRs.onReconnect('default', 'hello');
    await waitFor(() => {
      const s = engRs.stats();
      return s.resyncCount === 1 && s.cursor.revEpoch === 'ep_2' && s.cursor.tier1Done && s.cursor.tier2Done && s.cursor.channelCursors['main']?.done === true;
    }, 'post-sync resync_required restarted and completed Tier 1-3');
    assert.deepEqual(rsTrees, ['th-1', 'th-1', 'th-2']);
    const settledEvents = rsEvents;
    await new Promise((r) => setTimeout(r, 60));
    assert.equal(rsEvents, settledEvents, 'no loop after post-sync resync finishes');
    engRs.dispose();
    ac.abort();
  });

  it('R2-3: forwards authForStore bearer/cookie auth, gates SSE eventsSeq to contiguous live events, and flushes fast bucket while slow timer is pending', async (t) => {
    const ac = new AbortController();
    t.after(() => ac.abort());
    const storage = makeStorage();
    const seenSince: number[] = [];
    const seenAuthOps: string[] = [];
    const authRequiredStores: string[] = [];
    let authMode: 'bearer' | 'cookie' = 'bearer';
    let force401 = false;
    let headSeq = 100;
    const binding = makeDirectBinding('default', 'http://127.0.0.1:7710', {
      authForStore: () => (authMode === 'bearer' ? { kind: 'bearer', token: 'tok-test-99' } : { kind: 'cookie' }),
      onAuthRequired: (sid) => authRequiredStores.push(sid),
    });

    const { l2, rc } = makeTestCaches({
      transport: async (url: string, init?: RequestInit) => {
        if (!url.endsWith('/api/v1/query')) return jsonRes({ ok: true });
        if (force401) return jsonRes({ error: 'unauthorized' }, 401);
        const h = new Headers(init?.headers);
        if (authMode === 'bearer') {
          if (h.get('authorization') !== 'Bearer tok-test-99' || init?.credentials !== 'omit') {
            return jsonRes({ error: 'missing bearer' }, 401);
          }
        } else if (h.has('authorization') || init?.credentials !== 'same-origin') {
          return jsonRes({ error: 'bad cookie creds' }, 401);
        }
        const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as Record<string, unknown>) : {};
        const op = String(body['op'] ?? '');
        const q = (body['query'] ?? {}) as Record<string, unknown>;
        seenAuthOps.push(`${authMode}:${op}`);
        if (op === 'events_page') {
          const since = Number(q['since_seq'] ?? 0);
          seenSince.push(since);
          return jsonRes({
            result: {
              store_uid: 'u12345678901', schema_version: 9, rev_epoch: 'ep_a', acl_epoch: 1,
              since_seq: since, head_seq: headSeq, events_floor_seq: 0, next_since: headSeq,
              has_more: false, truncated: false, resync_required: false, events: [],
            },
          });
        }
        if (op === 'tagged_page') {
          const tag = String(q['tag'] ?? '');
          const page = tag === 'message'
            ? paginateTaggedItems([makeTaggedItem('th-auth', ['message', 'channel:main'], { body: 'ok' }, 10)], q)
            : { items: [], exhausted: true };
          return jsonRes({ result: page }, 200, {
            etag: makeEtag('query', 'u12345678901', 'anon', headSeq, 1, tag),
            'x-imp-rev-epoch': 'ep_a', 'x-imp-store-uid': 'u12345678901', 'x-imp-store-schema-version': '9', 'x-imp-store-seq': String(headSeq),
          });
        }
        if (op === 'incoming_trees') {
          return jsonRes({
            result: {
              store_uid: 'u12345678901', schema_version: 9, rev_epoch: 'ep_a', acl_epoch: 1, head_seq: headSeq,
              trees: [{ root_id: 'th-auth', result: { items: [], has_more: false }, etag: makeEtag('query', 'u12345678901', 'anon', headSeq, 1, 'th-auth'), body_truncated: false }],
              missing: [], has_more: false, truncated: false, remaining_root_ids: [],
            },
          });
        }
        return jsonRes({ ok: true });
      },
      storeBases: binding.config.stores,
      signal: ac.signal,
    });

    const eng = createSyncEngine({
      instanceId: 'inst-r2-3',
      principalHash: 'p1',
      storeId: 'default',
      client: { fetch: (u, i) => rc.request(u, i) },
      readCache: rc,
      offlineCache: l2,
      leaderLock: createLeaderLock({ locks: null, storage }),
      storage,
      getDirectBinding: () => binding,
      getActiveView: () => 'chat',
      getActiveChannel: () => 'main',
      getChannels: () => [{ id: 'main' }],
      getEnabledPages: () => [],
      getPinnedNavPages: () => [],
      getDisabledPlugins: () => [],
      isOnline: () => true,
      isHidden: () => false,
      tier2StartDelayMs: 1,
      tier3aPaceMs: 1,
      coalesceMs: { fastActive: 500, mediumActive: 500, slowActive: 500 },
      signal: ac.signal,
    });

    // Before initial delta completes (needsDeltaPass === true), SSE events must not advance eventsSeq.
    eng.onStoreEvent('default', { seq: 1, kind: 'node.put', target: 'node:x', payload: { id: 'x', tags: ['note'] } });
    assert.equal(eng.stats().cursor.eventsSeq, 0, 'must not advance eventsSeq while initial needsDeltaPass is true');

    eng.start();
    await waitFor(() => eng.stats().cursor.channelCursors['main']?.done === true, 'bearer-authed sync completed', 1_500);
    assert.equal(eng.stats().authPaused, false);
    assert.equal(seenAuthOps.includes('bearer:events_page'), true);
    assert.equal(seenAuthOps.includes('bearer:tagged_page'), true);
    assert.equal(seenAuthOps.includes('bearer:incoming_trees'), true);
    assert.equal(eng.stats().cursor.eventsSeq, 100);

    // Contiguous volatile heartbeat (101) advances with 0 refreshes; contiguous live event (102) advances;
    // gapped event (105) does NOT; contiguous event (103) after onReconnect does NOT.
    const opsBeforeHb = seenAuthOps.length;
    eng.onStoreEvent('default', { seq: 101, kind: 'agent.heartbeat', target: 'agent:w1' });
    assert.equal(eng.stats().cursor.eventsSeq, 101, 'contiguous volatile heartbeat advances eventsSeq without stalling');
    assert.equal(seenAuthOps.length, opsBeforeHb, 'volatile heartbeat triggers 0 requests');
    eng.onStoreEvent('default', { seq: 102, kind: 'node.put', target: 'node:n1', payload: { id: 'n1', tags: ['note'] } });
    assert.equal(eng.stats().cursor.eventsSeq, 102, 'contiguous live event advances eventsSeq');
    eng.onStoreEvent('default', { seq: 105, kind: 'node.put', target: 'node:n5', payload: { id: 'n5', tags: ['note'] } });
    assert.equal(eng.stats().cursor.eventsSeq, 102, 'gapped SSE event must not skip cursor.eventsSeq');

    authMode = 'cookie';
    headSeq = 105;
    const prevSinceLen = seenSince.length;
    eng.onReconnect('default', 'gap_check');
    eng.onStoreEvent('default', { seq: 103, kind: 'node.put', target: 'node:n2', payload: { id: 'n2', tags: ['note'] } });
    assert.equal(eng.stats().cursor.eventsSeq, 102, 'must not advance eventsSeq while reconnect needsDeltaPass is true');
    await waitFor(() => seenSince.length > prevSinceLen, 'cookie-authed reconnect delta ran');
    assert.equal(seenSince[prevSinceLen], 102, 'reconnect events_page must start at 102 without skipping 103..105');
    assert.equal(seenAuthOps.includes('cookie:events_page'), true);

    force401 = true;
    eng.onReconnect('default', 'real_401');
    await waitFor(() => eng.stats().authPaused, 'real 401 pauses engine');
    assert.deepEqual(authRequiredStores, ['default'], 'storeFetch forwards 401 to binding.onAuthRequired');
    eng.dispose();

    // Per-bucket coalescing: fast refresh flushes immediately while slow timer is still pending.
    const storageC = makeStorage();
    const seenUrls: Array<{ url: string; at: number }> = [];
    const { l2: l2C, rc: rcC } = makeTestCaches({
      transport: async (url: string) => {
        seenUrls.push({ url, at: Date.now() });
        return jsonRes({ ok: true, items: [] });
      },
      signal: ac.signal,
    });
    const engC = createSyncEngine({
      instanceId: 'inst-r2-3c',
      principalHash: 'p1',
      storeId: 'default',
      client: { fetch: (u, i) => rcC.request(u, i) },
      readCache: rcC,
      offlineCache: l2C,
      leaderLock: createLeaderLock({ locks: null, storage: storageC }),
      storage: storageC,
      getDirectBinding: () => null,
      getActiveView: () => 'chat',
      getActiveChannel: () => 'main',
      getChannels: () => [{ id: 'main', threadIds: [] }],
      getEnabledPages: () => [
        { id: 'chat', plugin: 'swarm' },
        { id: 'inbox', plugin: 'swarm' },
        { id: 'agents', plugin: 'swarm' },
      ],
      getPinnedNavPages: () => [],
      getDisabledPlugins: () => [],
      isOnline: () => true,
      isHidden: () => false,
      tier2StartDelayMs: 1,
      coalesceMs: { fastActive: 20, mediumActive: 200, slowActive: 450 },
      signal: ac.signal,
    });
    engC.start();
    await waitFor(() => engC.stats().cursor.tier2Done, 'monolith T2 done');
    seenUrls.length = 0;
    const t0 = Date.now();
    engC.onDomainInvalidated({ storeId: 'default', storeUid: 'u1', asOfSeq: 1, domains: ['agents'], viewerDomains: [], resync: false });
    engC.onDomainInvalidated({ storeId: 'default', storeUid: 'u1', asOfSeq: 2, domains: ['inbox'], viewerDomains: [], resync: false });
    await waitFor(() => seenUrls.some((e) => e.url.startsWith('/api/inbox')), 'fast inbox flushed', 350);
    assert.equal(seenUrls.some((e) => e.url.includes('/api/roles/pools')), false, 'slow agents must remain pending while its timer runs');
    const inboxAt = seenUrls.find((e) => e.url.startsWith('/api/inbox'))!.at;
    assert.ok(inboxAt - t0 < 350, `fast inbox should not wait for 450ms slow timer (took ${inboxAt - t0}ms)`);
    await waitFor(() => seenUrls.some((e) => e.url.includes('/api/roles/pools')), 'slow agents flushed after its timer', 1_000);
    engC.dispose();
    ac.abort();
  });

  it('RC S9c EC4: seeds in-memory tagged_page roots with 0 /api/v1/read calls, batches >32 resumed pendingArchive roots into <=64-sub-read Snapshot calls with authForStore, and stops without spinning on 403/Node:null', async (t) => {
    const ac = new AbortController();
    t.after(() => ac.abort());

    const uid = 'u12345678901';
    const revEpoch = 'ep_s9c';
    const binding = makeDirectBinding('default', 'http://127.0.0.1:7710', {
      authForStore: () => ({ kind: 'bearer', token: 'tok-s9c-snap' }),
    });

    // Part A: Fresh tagged_page sync seeds root Node + Edges with 0 /api/v1/read requests.
    const storageA = makeStorage();
    let readCallsA = 0;
    const { l2: l2A, rc: rcA } = makeTestCaches({
      transport: async (url: string, init?: RequestInit) => {
        if (url.endsWith('/api/v1/read')) {
          readCallsA++;
          return jsonRes({ error: 'unexpected read' }, 500);
        }
        const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as Record<string, unknown>) : {};
        const op = String(body['op'] ?? '');
        const q = (body['query'] ?? {}) as Record<string, unknown>;
        const hdrs = (tag: string) => ({
          etag: makeEtag('query', uid, 'anon', 60, 1, tag),
          'x-imp-rev-epoch': revEpoch,
          'x-imp-store-uid': uid,
          'x-imp-store-schema-version': '9',
          'x-imp-store-seq': '60',
        });
        if (op === 'events_page') {
          return jsonRes({
            result: {
              store_uid: uid, schema_version: 9, rev_epoch: revEpoch, acl_epoch: 1,
              since_seq: 0, head_seq: 60, events_floor_seq: 0, next_since: 60,
              has_more: false, truncated: false, resync_required: false, events: [],
            },
          });
        }
        if (op === 'tagged_page') {
          const tag = String(q['tag'] ?? '');
          const items = tag === 'message'
            ? [makeTaggedItem('th-mem-1', ['message', 'channel:main'], { body: 'from tagged_page' }, 500)]
            : [];
          return jsonRes({ result: { items, exhausted: true } }, 200, hdrs(tag));
        }
        if (op === 'incoming_trees') {
          const roots = (q['root_ids'] as string[]) ?? [];
          return jsonRes({
            result: {
              store_uid: uid, schema_version: 9, rev_epoch: revEpoch, acl_epoch: 1, head_seq: 60,
              trees: roots.map((root_id) => ({
                root_id,
                result: { items: [], has_more: false },
                etag: makeEtag('query', uid, 'anon', 60, 1, root_id),
                body_truncated: false,
              })),
              missing: [], has_more: false, truncated: false, remaining_root_ids: [],
            },
          });
        }
        return jsonRes({ ok: true });
      },
      storeBases: binding.config.stores,
      signal: ac.signal,
    });
    const engA = createSyncEngine({
      instanceId: 'inst-s9c-a',
      principalHash: 'p1',
      storeId: 'default',
      client: { fetch: (u, i) => rcA.request(u, i) },
      readCache: rcA,
      offlineCache: l2A,
      leaderLock: createLeaderLock({ locks: null, storage: storageA }),
      storage: storageA,
      getDirectBinding: () => binding,
      getActiveView: () => 'chat',
      getActiveChannel: () => 'main',
      getChannels: () => [{ id: 'main' }],
      getEnabledPages: () => [],
      getPinnedNavPages: () => [],
      getDisabledPlugins: () => [],
      isOnline: () => true,
      isHidden: () => false,
      tier2StartDelayMs: 1,
      tier3aPaceMs: 1,
      signal: ac.signal,
    });
    engA.start();
    await waitFor(() => engA.stats().cursor.channelCursors['main']?.done === true, 'Part A sync completed');
    assert.equal(readCallsA, 0, 'in-memory tagged_page roots must seed Node + Edges with 0 /api/v1/read calls');
    const cachedNodeA = await rcA.request('http://127.0.0.1:7710/api/v1/read', {
      method: 'POST', cache: 'only-if-cached', body: JSON.stringify({ op: 'read', read: { Node: { id: 'th-mem-1' } } }),
    });
    const cachedEdgeA = await rcA.request('http://127.0.0.1:7710/api/v1/read', {
      method: 'POST', cache: 'only-if-cached', body: JSON.stringify({ op: 'read', read: { Edges: { src: 'th-mem-1', dst: null, kind: 'replies_to' } } }),
    });
    assert.equal(cachedNodeA.status, 200, 'root Node seeded from tagged_page');
    assert.equal(cachedEdgeA.status, 200, 'root Edges seeded from tagged_page exclude_out_edge_kinds');
    assert.equal(readCallsA, 0);
    // Persisted cursor must not contain Node bodies.
    const rawCursorA = storageA.getItem('imp-ui-v2:sync:inst-s9c-a:p1:default') ?? '';
    assert.equal(rawCursorA.includes('from tagged_page'), false, 'sync cursor must never persist full Node bodies');
    engA.dispose();

    // Part B: Resumed pendingArchive with 36 roots (1 pre-cached, 35 uncached incl. 1 returning Node: null)
    //         sends exactly 2 batched Snapshot requests (<= 64 sub-reads each) with authForStore + cache:'no-store'.
    const storageB = makeStorage();
    const resumedIds = Array.from({ length: 36 }, (_, i) => `arch-r-${i + 1}`);
    const cursorKeyB = 'imp-ui-v2:sync:inst-s9c-b:p1:default';
    storageB.setItem(cursorKeyB, JSON.stringify({
      v: 1,
      storeUid: uid,
      schemaVersion: 9,
      revEpoch,
      aclEpoch: 1,
      eventsSeq: 80,
      tier1Done: true,
      tier2Done: true,
      syncedThreads: [],
      channelCursors: {
        'imp::auto': {
          primaryCount: 150,
          primaryDone: true,
          pendingArchive: resumedIds,
          pendingExhausted: true,
          done: false,
        },
      },
      archivePaused: false,
    }));

    const snapReqs: Array<{ count: number; auth: string | null; cache: RequestCache | undefined; creds: RequestCredentials | undefined }> = [];
    const dbsB = new Map<string, Map<string, Map<string, unknown>>>();
    const mkReqB = <T,>(fn: () => T) => {
      const r: Record<string, unknown> = { result: undefined, error: null, onsuccess: null, onerror: null };
      queueMicrotask(() => {
        try { r['result'] = fn(); (r['onsuccess'] as ((ev: unknown) => void) | null)?.({ target: r }); }
        catch (e) { r['error'] = e; (r['onerror'] as ((ev: unknown) => void) | null)?.({ target: r }); }
      });
      return r;
    };
    const mkStoreB = (m: Map<string, unknown>, kp: string) => ({
      keyPath: kp,
      createIndex: () => {},
      get: (k: string) => mkReqB(() => m.get(k)),
      getAll: () => mkReqB(() => [...m.values()].map((v) => structuredClone(v))),
      getAllKeys: () => mkReqB(() => [...m.keys()]),
      put: (v: Record<string, unknown>) => mkReqB(() => { const k = String(v[kp]); m.set(k, structuredClone(v)); return k; }),
      delete: (k: string) => mkReqB(() => { m.delete(k); }),
      clear: () => mkReqB(() => { m.clear(); }),
      openCursor: () => {
        const vals = [...m.values()];
        let idx = 0;
        const r: Record<string, unknown> = { result: null, onsuccess: null, onerror: null };
        const step = () => queueMicrotask(() => {
          r['result'] = idx < vals.length ? { value: structuredClone(vals[idx]!), continue: () => { idx++; step(); } } : null;
          (r['onsuccess'] as ((ev: unknown) => void) | null)?.({ target: r });
        });
        step();
        return r;
      },
    });
    const memIdbB = {
      open: (name: string) => {
        const r: Record<string, unknown> = { result: undefined, error: null, onupgradeneeded: null, onsuccess: null, onerror: null };
        queueMicrotask(() => {
          let stores = dbsB.get(name);
          const fresh = !stores;
          if (!stores) { stores = new Map(); dbsB.set(name, stores); }
          const kps = new Map<string, string>([['pages', 'key'], ['meta', 'key'], ['blobs', 'id'], ['drafts', 'key'], ['outbox', 'clientOpId'], ['boot_snapshot', 'viewId'], ['records', 'key']]);
          const db = {
            name,
            objectStoreNames: { contains: (s: string) => stores!.has(s), [Symbol.iterator]: () => stores!.keys() },
            createObjectStore: (s: string, o?: { keyPath?: string }) => { const m = new Map<string, unknown>(); stores!.set(s, m); if (o?.keyPath) kps.set(s, o.keyPath); return mkStoreB(m, o?.keyPath ?? 'key'); },
            transaction: (names: string | string[]) => {
              const list = Array.isArray(names) ? names : [names];
              const tx: Record<string, unknown> = { oncomplete: null, onerror: null, onabort: null, objectStore: (s: string) => mkStoreB(stores!.get(s)!, kps.get(s) ?? 'key') };
              if (list.length) queueMicrotask(() => queueMicrotask(() => (tx['oncomplete'] as (() => void) | null)?.()));
              return tx;
            },
            close: () => {},
          };
          r['result'] = db;
          if (fresh) (r['onupgradeneeded'] as ((ev: unknown) => void) | null)?.({ target: r });
          (r['onsuccess'] as ((ev: unknown) => void) | null)?.({ target: r });
        });
        return r;
      },
      deleteDatabase: (name: string) => mkReqB(() => { dbsB.delete(name); }),
    } as unknown as IDBFactory;
    const idbB = createIdbStorage({ instanceId: 'inst-s9c-b', principalHash: 'p1', storeId: 'default', indexedDB: memIdbB, signal: ac.signal });
    const baseL2B = createOfflineCache({ idb: idbB, storeId: 'default', signal: ac.signal });
    const l2B: OfflineCache = { ...baseL2B, archiveHeadroomOk: () => true };
    const rcB = createReadCache({
      transport: async (url: string, init?: RequestInit) => {
        const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as Record<string, unknown>) : {};
        const h = new Headers(init?.headers);
        if (url.endsWith('/api/v1/read')) {
          const rd = (body['read'] ?? {}) as Record<string, unknown>;
          if ('Snapshot' in rd) {
            const reads = ((rd['Snapshot'] as { reads?: Record<string, unknown>[] }).reads) ?? [];
            snapReqs.push({ count: reads.length, auth: h.get('authorization'), cache: init?.cache, creds: init?.credentials });
            assert.ok(reads.length <= 64, `Snapshot must stay <= 64 sub-reads, got ${reads.length}`);
            const results = reads.map((sub) => {
              if ('Node' in sub) {
                const id = String((sub['Node'] as { id?: string }).id ?? '');
                if (id === 'arch-r-35') return { Node: null };
                return { Node: { id, owner: 'human:alice', tags: ['message', 'channel:imp::auto'], body: { text: `snap-${id}` }, version: 1, updated_at: 500 } };
              }
              return { Edges: [] };
            });
            return jsonRes(
              { result: { Snapshot: { store_uid: uid, schema_version: 9, seq: 80, events_floor_seq: 0, results } } },
              200,
              {
                etag: makeEtag('read', uid, 'anon', 80, 1, `snap-${snapReqs.length}`),
                'x-imp-rev-epoch': revEpoch,
                'x-imp-store-uid': uid,
                'x-imp-store-schema-version': '9',
                'x-imp-store-seq': '80',
              },
            );
          }
          // Pre-warm call for arch-r-1 only.
          return jsonRes(
            'Node' in rd
              ? { result: { Node: { id: 'arch-r-1', owner: 'human:alice', tags: ['message'], body: { text: 'pre' }, version: 1, updated_at: 500 } } }
              : { result: { Edges: [] } },
            200,
            {
              etag: makeEtag('read', uid, 'anon', 80, 1, 'Node' in rd ? 'pre-n' : 'pre-e'),
              'x-imp-rev-epoch': revEpoch,
              'x-imp-store-uid': uid,
              'x-imp-store-schema-version': '9',
              'x-imp-store-seq': '80',
            },
          );
        }
        const op = String(body['op'] ?? '');
        const q = (body['query'] ?? {}) as Record<string, unknown>;
        if (op === 'events_page') {
          return jsonRes({
            result: {
              store_uid: uid, schema_version: 9, rev_epoch: revEpoch, acl_epoch: 1,
              since_seq: 80, head_seq: 80, events_floor_seq: 0, next_since: 80,
              has_more: false, truncated: false, resync_required: false, events: [],
            },
          });
        }
        if (op === 'incoming_trees') {
          const roots = (q['root_ids'] as string[]) ?? [];
          return jsonRes({
            result: {
              store_uid: uid, schema_version: 9, rev_epoch: revEpoch, acl_epoch: 1, head_seq: 80,
              trees: roots.map((root_id) => ({
                root_id,
                result: { items: [], has_more: false },
                etag: makeEtag('query', uid, 'anon', 80, 1, root_id),
                body_truncated: false,
              })),
              missing: [], has_more: false, truncated: false, remaining_root_ids: [],
            },
          });
        }
        return jsonRes({ result: { items: [], exhausted: true } });
      },
      defaultStoreId: 'default',
      storeBases: binding.config.stores,
      l2: l2B,
      signal: ac.signal,
    });
    // Confirm fence and pre-warm arch-r-1 so only 35 roots need Snapshot fallback.
    await rcB.applyStoreEvents({
      store_uid: uid, schema_version: 9, rev_epoch: revEpoch, acl_epoch: 1,
      since_seq: 0, head_seq: 80, has_more: false, resync_required: false, events: [],
    });
    await rcB.request('http://127.0.0.1:7710/api/v1/read', { method: 'POST', body: JSON.stringify({ op: 'read', read: { Node: { id: 'arch-r-1' } } }) });
    await rcB.request('http://127.0.0.1:7710/api/v1/read', { method: 'POST', body: JSON.stringify({ op: 'read', read: { Edges: { src: 'arch-r-1', dst: null, kind: 'replies_to' } } }) });

    const engB = createSyncEngine({
      instanceId: 'inst-s9c-b',
      principalHash: 'p1',
      storeId: 'default',
      client: { fetch: (u, i) => rcB.request(u, i) },
      readCache: rcB,
      offlineCache: l2B,
      leaderLock: createLeaderLock({ locks: null, storage: storageB }),
      storage: storageB,
      getDirectBinding: () => binding,
      getActiveView: () => 'chat',
      getActiveChannel: () => 'main',
      getChannels: () => [{ id: 'imp::auto', isPlugin: true, muted: false }],
      getEnabledPages: () => [],
      getPinnedNavPages: () => [],
      getDisabledPlugins: () => [],
      isOnline: () => true,
      isHidden: () => false,
      tier2StartDelayMs: 1,
      tier3BatchSize: 50,
      tier3aPaceMs: 1,
      tier3bPaceMs: 1,
      signal: ac.signal,
    });
    engB.start();
    await waitFor(() => engB.stats().cursor.channelCursors['imp::auto']?.done === true, 'resumed 36 archive roots synced');
    assert.equal(snapReqs.length, 2, '35 uncached roots must batch into exactly 2 Snapshot calls (32 + 3)');
    assert.equal(snapReqs[0]!.count, 64, 'first Snapshot carries 32 roots * 2 sub-reads = 64');
    assert.equal(snapReqs[1]!.count, 6, 'second Snapshot carries 3 roots * 2 sub-reads = 6');
    for (const s of snapReqs) {
      assert.equal(s.auth, 'Bearer tok-s9c-snap', 'Snapshot routed through storeFetch carries authForStore Authorization');
      assert.equal(s.cache, 'no-store', 'Snapshot uses cache: no-store');
      assert.equal(s.creds, 'omit', 'bearer auth sets credentials: omit');
    }
    const snapHit = await rcB.request('http://127.0.0.1:7710/api/v1/read', {
      method: 'POST', cache: 'only-if-cached', body: JSON.stringify({ op: 'read', read: { Node: { id: 'arch-r-36' } } }),
    });
    assert.equal(snapHit.status, 200, 'Snapshot-fetched root seeded into ReadCache');
    const nullMiss = await rcB.request('http://127.0.0.1:7710/api/v1/read', {
      method: 'POST', cache: 'only-if-cached', body: JSON.stringify({ op: 'read', read: { Node: { id: 'arch-r-35' } } }),
    });
    assert.equal(nullMiss.status, 504, 'Node: null in Snapshot is skipped cleanly');
    engB.dispose();

    // Part C: Snapshot 403 stops cleanly without spinning (1 call, 0 consecutiveErrors).
    const storageC = makeStorage();
    storageC.setItem('imp-ui-v2:sync:inst-s9c-c:p1:default', JSON.stringify({
      v: 1, storeUid: uid, schemaVersion: 9, revEpoch, aclEpoch: 1, eventsSeq: 80,
      tier1Done: true, tier2Done: true, syncedThreads: [],
      channelCursors: { 'imp::auto': { primaryCount: 150, primaryDone: true, pendingArchive: ['arch-403'], pendingExhausted: true, done: false } },
      archivePaused: false,
    }));
    let snap403Count = 0;
    const { l2: l2C, rc: rcC } = makeTestCaches({
      transport: async (url: string, init?: RequestInit) => {
        if (url.endsWith('/api/v1/read')) {
          snap403Count++;
          return jsonRes({ error: 'forbidden' }, 403);
        }
        const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as Record<string, unknown>) : {};
        if (body['op'] === 'events_page') {
          return jsonRes({
            result: {
              store_uid: uid, schema_version: 9, rev_epoch: revEpoch, acl_epoch: 1,
              since_seq: 80, head_seq: 80, events_floor_seq: 0, next_since: 80,
              has_more: false, truncated: false, resync_required: false, events: [],
            },
          });
        }
        if (body['op'] === 'incoming_trees') {
          return jsonRes({
            result: {
              store_uid: uid, schema_version: 9, rev_epoch: revEpoch, acl_epoch: 1, head_seq: 80,
              trees: [{ root_id: 'arch-403', result: { items: [], has_more: false }, etag: makeEtag('query', uid, 'anon', 80, 1, 'arch-403'), body_truncated: false }],
              missing: [], has_more: false, truncated: false, remaining_root_ids: [],
            },
          });
        }
        return jsonRes({ result: { items: [], exhausted: true } });
      },
      storeBases: binding.config.stores,
      archiveHeadroom: () => true,
      signal: ac.signal,
    });
    const engC = createSyncEngine({
      instanceId: 'inst-s9c-c',
      principalHash: 'p1',
      storeId: 'default',
      client: { fetch: (u, i) => rcC.request(u, i) },
      readCache: rcC,
      offlineCache: l2C,
      leaderLock: createLeaderLock({ locks: null, storage: storageC }),
      storage: storageC,
      getDirectBinding: () => binding,
      getActiveView: () => 'chat',
      getActiveChannel: () => 'main',
      getChannels: () => [{ id: 'imp::auto', isPlugin: true, muted: false }],
      getEnabledPages: () => [],
      getPinnedNavPages: () => [],
      getDisabledPlugins: () => [],
      isOnline: () => true,
      isHidden: () => false,
      tier2StartDelayMs: 1,
      tier3aPaceMs: 1,
      tier3bPaceMs: 1,
      signal: ac.signal,
    });
    engC.start();
    await waitFor(() => snap403Count >= 1, 'Snapshot 403 issued');
    await new Promise((r) => setTimeout(r, 120));
    assert.equal(snap403Count, 1, 'Snapshot 403 must stop without spinning');
    assert.equal(engC.stats().consecutiveErrors, 0);
    engC.dispose();
    ac.abort();
  });

  it('RC S9d EC1: resolves boot-seeded /api/channels string[] via single FORCE_REVALIDATE fetch, skips only-main & visible:false, ignores read-marker channels invalidation, and fails closed on missing items/403', async (t) => {
    const ac = new AbortController();
    t.after(() => ac.abort());

    // (a) Boot-seeded { channels: ['main'] } -> 0 extra /api/channels GETs.
    {
      const storage = makeStorage();
      const reqs: string[] = [];
      const { l2, rc } = makeTestCaches({
        transport: async (url: string) => {
          reqs.push(url);
          if (url.startsWith('/api/boot')) {
            return jsonRes({
              as_of_seq: 10, store_uid: 'u12345678901', schema_version: 9, rev_epoch: 'ep_m1',
              domain_revs: { channels: 1, 'feed:main': 1, plugins: 1, settings: 1 },
              viewer_revs: { channels: 1, 'feed:main': 1, plugins: 1, settings: 1 },
              chrome_summary: null,
              active_seed: {
                view: 'chat', store_id: 'default', channel: 'main',
                channels: ['main'],
                feed: { ok: true, channel: 'main', posts: [], reply_summaries: {}, has_more: false, next_cursor: null },
              },
            });
          }
          return jsonRes({ ok: true });
        },
        signal: ac.signal,
      });
      await rc.fetchBoot({ view: 'chat', channel: 'main' });
      rc.noteSseConnected('default', { revEpoch: 'ep_m1', headSeq: 10 });
      const eng = createSyncEngine({
        instanceId: 'inst-s9d-1a', principalHash: 'p1', storeId: 'default',
        client: { fetch: (u, i) => rc.request(u, i) }, readCache: rc, offlineCache: l2,
        leaderLock: createLeaderLock({ locks: null, storage }), storage,
        getDirectBinding: () => null, getActiveView: () => 'chat', getActiveChannel: () => 'main',
        getChannels: () => [{ id: 'main' }], getEnabledPages: () => [], getPinnedNavPages: () => [], getDisabledPlugins: () => [],
        isOnline: () => true, isHidden: () => false, tier2StartDelayMs: 1, tier3aPaceMs: 1, signal: ac.signal,
      });
      eng.start();
      await waitFor(() => eng.stats().cursor.tier2Done && eng.stats().cursor.monoChannelCursors['main']?.primaryDone === true, '1a done');
      await new Promise((r) => setTimeout(r, 40));
      assert.equal(reqs.filter((u) => u.startsWith('/api/channels')).length, 0, '{ channels: [main] } must emit 0 /api/channels GETs');
      eng.dispose();
    }

    // (b) Boot-seeded { channels: ['main', 'ops', 'imp::plug'] } -> exactly 1 FORCE_REVALIDATE /api/channels GET,
    //     classifies ops unbounded & imp::plug capped at 150, skips visible:false, ignores read-marker `channels`,
    //     re-fetches ONLY on `channels:registry`.
    {
      const storage = makeStorage();
      let chFetchCount = 0;
      const clientRevalidateHeaders: Array<string | null> = [];
      const feedReqChannels: string[] = [];
      const { l2, rc } = makeTestCaches({
        transport: async (url: string) => {
          if (url.startsWith('/api/boot')) {
            return jsonRes({
              as_of_seq: 20, store_uid: 'u12345678901', schema_version: 9, rev_epoch: 'ep_m2',
              domain_revs: { channels: 1, 'feed:main': 1, 'feed:ops': 1, 'feed:imp::plug': 1, plugins: 1, settings: 1 },
              viewer_revs: { channels: 1, 'feed:main': 1, 'feed:ops': 1, 'feed:imp::plug': 1, plugins: 1, settings: 1 },
              chrome_summary: null,
              active_seed: {
                view: 'chat', store_id: 'default', channel: 'main',
                channels: ['main', 'ops', 'imp::plug'],
                feed: { ok: true, channel: 'main', posts: [], reply_summaries: {}, has_more: false, next_cursor: null },
              },
            });
          }
          if (url.startsWith('/api/channels')) {
            chFetchCount++;
            return jsonRes({
              ok: true, default: 'main',
              channels: ['main', 'ops', 'imp::plug', 'imp::hidden'],
              items: [
                { id: 'main', label: 'main', source: 'builtin', visible: true },
                { id: 'ops', label: 'ops', source: 'user', visible: true },
                { id: 'imp::plug', label: 'plug', source: 'plugin', plugin: 'demo', visible: true },
                { id: 'imp::hidden', label: 'hidden', source: 'plugin', plugin: 'demo', visible: false },
              ],
            }, 200, { etag: makeEtag('channels', 'u12345678901', 'anon', 1, 1, `ch-${chFetchCount}`), 'x-imp-rev-epoch': 'ep_m2' });
          }
          if (url.startsWith('/api/feed')) {
            const u = new URL(url, 'http://imp.local');
            const ch = u.searchParams.get('channel') ?? '';
            if (ch) feedReqChannels.push(ch);
            return jsonRes({ ok: true, channel: ch || 'main', posts: [], reply_summaries: {}, has_more: false, next_cursor: null }, 200, {
              etag: makeEtag(`feed:${ch || 'main'}`, 'u12345678901', 'anon', 1, 1, ch || 'main'),
              'x-imp-rev-epoch': 'ep_m2',
            });
          }
          return jsonRes({ ok: true });
        },
        signal: ac.signal,
      });
      await rc.fetchBoot({ view: 'chat', channel: 'main' });
      rc.noteSseConnected('default', { revEpoch: 'ep_m2', headSeq: 20 });
      const eng = createSyncEngine({
        instanceId: 'inst-s9d-1b', principalHash: 'p1', storeId: 'default',
        client: {
          fetch: (u, i) => {
            if (u.startsWith('/api/channels')) {
              clientRevalidateHeaders.push(new Headers(i?.headers).get(FORCE_REVALIDATE_HEADER));
            }
            return rc.request(u, i);
          },
        },
        readCache: rc, offlineCache: l2,
        leaderLock: createLeaderLock({ locks: null, storage }), storage,
        getDirectBinding: () => null, getActiveView: () => 'chat', getActiveChannel: () => 'main',
        getChannels: () => [{ id: 'main' }], getEnabledPages: () => [], getPinnedNavPages: () => [], getDisabledPlugins: () => [],
        isOnline: () => true, isHidden: () => false, tier2StartDelayMs: 1, tier3aPaceMs: 1,
        coalesceMs: { fastActive: 15, mediumActive: 20, slowActive: 30, fastHidden: 20, mediumHidden: 30, slowHidden: 40 },
        signal: ac.signal,
      });
      eng.start();
      await waitFor(() => eng.stats().cursor.monoChannelCursors['imp::plug']?.primaryDone === true, '1b all visible channels synced');
      assert.equal(chFetchCount, 1, 'boot-seeded multi-channel list triggers exactly 1 /api/channels GET');
      assert.deepEqual(clientRevalidateHeaders, ['1'], 'single /api/channels GET uses FORCE_REVALIDATE_HEADER=1');
      assert.equal(feedReqChannels.includes('ops'), true, 'discovered user channel ops');
      assert.equal(feedReqChannels.includes('imp::plug'), true, 'discovered plugin channel imp::plug');
      assert.equal(feedReqChannels.includes('imp::hidden'), false, 'skipped visible:false channel');
      assert.ok(feedReqChannels.indexOf('ops') < feedReqChannels.indexOf('imp::plug'), 'user channel ordered before plugin channel');

      // Read-marker `channels` invalidation must NOT re-fetch /api/channels.
      eng.onDomainInvalidated({ storeId: 'default', storeUid: 'u12345678901', asOfSeq: 21, domains: ['channels'], viewerDomains: ['channels'], resync: false });
      await new Promise((r) => setTimeout(r, 60));
      assert.equal(chFetchCount, 1, 'read-marker channels invalidation must not re-fetch /api/channels');

      // `channels:registry` invalidation resets flag, re-arms progressive pass, and re-fetches /api/channels once.
      eng.onDomainInvalidated({ storeId: 'default', storeUid: 'u12345678901', asOfSeq: 22, domains: ['channels:registry'], viewerDomains: [], resync: false });
      await waitFor(() => chFetchCount === 2, 'channels:registry triggers single /api/channels re-fetch');
      await new Promise((r) => setTimeout(r, 50));
      assert.equal(chFetchCount, 2, 'channels:registry re-fetches exactly once without looping');
      eng.dispose();
    }

    // (c) Unverified non-main string ID (omitted from items or /api/channels 403/404) fails closed at 150 cap
    //     unless provided explicitly set isPlugin:false, with 0 retry loop; 503 uses bounded backoff.
    {
      const storage = makeStorage();
      let chCalls = 0;
      const fetchedByChannel = new Map<string, string[]>();
      const makePosts = (prefix: string, n: number) => {
        const posts: Record<string, unknown>[] = [];
        const reply_summaries: Record<string, { count: number }> = {};
        for (let i = 0; i < n; i++) {
          const id = `${prefix}-${String(i + 1).padStart(3, '0')}`;
          posts.push({ id, tags: ['message', `channel:${prefix}`], body: { body: id }, created_at: 1000 + i });
          reply_summaries[id] = { count: 1 };
        }
        return { posts, reply_summaries };
      };
      const mysteryData = makePosts('mystery', 160);
      const { l2, rc } = makeTestCaches({
        transport: async (url: string) => {
          if (url.startsWith('/api/boot')) {
            return jsonRes({
              as_of_seq: 30, store_uid: 'u12345678901', schema_version: 9, rev_epoch: 'ep_m3',
              domain_revs: { channels: 1, 'feed:main': 1, plugins: 1, settings: 1 },
              viewer_revs: { channels: 1, 'feed:main': 1, plugins: 1, settings: 1 },
              chrome_summary: null,
              active_seed: {
                view: 'chat', store_id: 'default', channel: 'main',
                channels: ['main', 'mystery'],
                feed: { ok: true, channel: 'main', posts: [], reply_summaries: {}, has_more: false, next_cursor: null },
              },
            });
          }
          if (url.startsWith('/api/channels')) {
            chCalls++;
            return jsonRes({ error: 'forbidden' }, 403);
          }
          if (url.startsWith('/api/feed')) {
            const u = new URL(url, 'http://imp.local');
            const tr = u.searchParams.get('thread_root_id');
            if (tr) {
              const key = tr.split('-')[0]!;
              const arr = fetchedByChannel.get(key) ?? [];
              arr.push(tr);
              fetchedByChannel.set(key, arr);
              return jsonRes({ ok: true, posts: [{ id: tr, body: { body: tr } }], has_more: false });
            }
            const ch = u.searchParams.get('channel') ?? 'main';
            if (ch === 'mystery') {
              return jsonRes({ ok: true, channel: 'mystery', ...mysteryData, has_more: false, next_cursor: null });
            }
            return jsonRes({ ok: true, channel: ch, posts: [], reply_summaries: {}, has_more: false, next_cursor: null });
          }
          return jsonRes({ ok: true });
        },
        signal: ac.signal,
      });
      await rc.fetchBoot({ view: 'chat', channel: 'main' });
      rc.noteSseConnected('default', { revEpoch: 'ep_m3', headSeq: 30 });
      const eng = createSyncEngine({
        instanceId: 'inst-s9d-1c', principalHash: 'p1', storeId: 'default',
        client: { fetch: (u, i) => rc.request(u, i) }, readCache: rc, offlineCache: l2,
        leaderLock: createLeaderLock({ locks: null, storage }), storage,
        getDirectBinding: () => null, getActiveView: () => 'chat', getActiveChannel: () => 'main',
        getChannels: () => [{ id: 'main' }], getEnabledPages: () => [], getPinnedNavPages: () => [], getDisabledPlugins: () => [],
        isOnline: () => true, isHidden: () => false, tier2StartDelayMs: 1, tier3aPaceMs: 0, signal: ac.signal,
      });
      eng.start();
      await waitFor(() => eng.stats().cursor.monoChannelCursors['mystery']?.primaryDone === true, '1c mystery capped at 150');
      await new Promise((r) => setTimeout(r, 40));
      assert.equal(chCalls, 1, '403 on /api/channels must not retry loop');
      assert.equal(eng.stats().consecutiveErrors, 0, '403 on /api/channels is non-retryable fail-closed');
      assert.equal(fetchedByChannel.get('mystery')?.length, PLUGIN_PRIMARY_THREAD_CAP, 'unverified non-main channel fails closed at 150 cap');
      eng.dispose();

      // Explicit provided isPlugin:false overrides fail-closed cap when items are absent.
      const storageU = makeStorage();
      const explicitFetched: string[] = [];
      const explicitData = makePosts('explicit', 155);
      const { l2: l2U, rc: rcU } = makeTestCaches({
        transport: async (url: string) => {
          if (url.startsWith('/api/boot')) {
            return jsonRes({
              as_of_seq: 31, store_uid: 'u12345678901', schema_version: 9, rev_epoch: 'ep_m3u',
              domain_revs: { channels: 1, 'feed:main': 1, plugins: 1, settings: 1 },
              viewer_revs: { channels: 1, 'feed:main': 1, plugins: 1, settings: 1 },
              chrome_summary: null,
              active_seed: {
                view: 'chat', store_id: 'default', channel: 'main',
                channels: ['main', 'explicit'],
                feed: { ok: true, channel: 'main', posts: [], reply_summaries: {}, has_more: false, next_cursor: null },
              },
            });
          }
          if (url.startsWith('/api/feed')) {
            const u = new URL(url, 'http://imp.local');
            const tr = u.searchParams.get('thread_root_id');
            if (tr) {
              explicitFetched.push(tr);
              return jsonRes({ ok: true, posts: [{ id: tr, body: { body: tr } }], has_more: false });
            }
            if (u.searchParams.get('channel') === 'explicit') {
              return jsonRes({ ok: true, channel: 'explicit', ...explicitData, has_more: false, next_cursor: null });
            }
            return jsonRes({ ok: true, posts: [], reply_summaries: {}, has_more: false, next_cursor: null });
          }
          return jsonRes({ ok: true });
        },
        signal: ac.signal,
      });
      await rcU.fetchBoot({ view: 'chat', channel: 'main' });
      rcU.noteSseConnected('default', { revEpoch: 'ep_m3u', headSeq: 31 });
      const engU = createSyncEngine({
        instanceId: 'inst-s9d-1c-u', principalHash: 'p1', storeId: 'default',
        client: { fetch: (u, i) => rcU.request(u, i) }, readCache: rcU, offlineCache: l2U,
        leaderLock: createLeaderLock({ locks: null, storage: storageU }), storage: storageU,
        getDirectBinding: () => null, getActiveView: () => 'chat', getActiveChannel: () => 'main',
        getChannels: () => [{ id: 'main', isPlugin: false }, { id: 'explicit', isPlugin: false }],
        getEnabledPages: () => [], getPinnedNavPages: () => [], getDisabledPlugins: () => [],
        isOnline: () => true, isHidden: () => false, tier2StartDelayMs: 1, tier3aPaceMs: 0, signal: ac.signal,
      });
      engU.start();
      await waitFor(() => engU.stats().cursor.monoChannelCursors['explicit']?.primaryDone === true, 'explicit isPlugin:false synced');
      assert.equal(explicitFetched.length, 155, 'provided isPlugin:false stays unbounded');
      engU.dispose();

      // Non-chat boot (no /api/channels in cache) with 503 uses existing bounded backoff.
      const storage503 = makeStorage();
      let calls503 = 0;
      const { l2: l2503, rc: rc503 } = makeTestCaches({
        transport: async (url: string) => {
          if (url.startsWith('/api/channels')) {
            calls503++;
            return jsonRes({ error: 'unavailable' }, 503);
          }
          return jsonRes({ ok: true });
        },
        signal: ac.signal,
      });
      const eng503 = createSyncEngine({
        instanceId: 'inst-s9d-1c-503', principalHash: 'p1', storeId: 'default',
        client: { fetch: (u, i) => rc503.request(u, i) }, readCache: rc503, offlineCache: l2503,
        leaderLock: createLeaderLock({ locks: null, storage: storage503 }), storage: storage503,
        getDirectBinding: () => null, getActiveView: () => 'tasks', getActiveChannel: () => 'main',
        getChannels: () => [{ id: 'main' }], getEnabledPages: () => [], getPinnedNavPages: () => [], getDisabledPlugins: () => [],
        isOnline: () => true, isHidden: () => false, tier2StartDelayMs: 1, tier3aPaceMs: 1, signal: ac.signal,
      });
      eng503.start();
      await waitFor(() => calls503 >= 1 && eng503.stats().consecutiveErrors >= 1, '503 triggers backoff');
      await new Promise((r) => setTimeout(r, 80));
      assert.equal(calls503, 1, '503 on /api/channels backs off instead of hot-spinning');
      eng503.dispose();
    }
    ac.abort();
  });

  it('RC S9d EC2: walks oldest-first posts in reverse (newest-first), checks reply_summaries with Object.hasOwn, skips non-roots and prototype keys', async (t) => {
    const ac = new AbortController();
    t.after(() => ac.abort());
    const storage = makeStorage();
    const fetchedThreads: string[] = [];
    const fetchedChannels: string[] = [];
    const { l2, rc } = makeTestCaches({
      transport: async (url: string) => {
        if (url.startsWith('/api/channels')) {
          return jsonRes({
            ok: true, default: 'main',
            channels: ['main', '__proto__', 'constructor', 'prototype'],
            items: [
              { id: 'main', source: 'builtin', visible: true },
              { id: '__proto__', source: 'user', visible: true },
              { id: 'constructor', source: 'user', visible: true },
              { id: 'prototype', source: 'user', visible: true },
            ],
          });
        }
        if (url.startsWith('/api/feed')) {
          const u = new URL(url, 'http://imp.local');
          const tr = u.searchParams.get('thread_root_id');
          if (tr) {
            fetchedThreads.push(tr);
            return jsonRes({ ok: true, posts: [{ id: tr, body: { body: tr } }], has_more: false });
          }
          const ch = u.searchParams.get('channel') ?? '';
          fetchedChannels.push(ch);
          return jsonRes({
            ok: true, channel: 'main',
            posts: [
              { id: 'p1', tags: ['message', 'channel:main'], body: { body: 'oldest' }, created_at: 100 },
              { id: 'p2', tags: ['message', 'channel:main'], body: { body: 'no replies' }, created_at: 200 },
              { id: 'p3', tags: ['message', 'channel:main'], body: { body: 'newest' }, created_at: 300 },
              { id: 'rep1', tags: ['message', 'channel:main'], body: { body: 'reply via reply_to', reply_to: 'p1' }, created_at: 350 },
              { id: 'rep2', tags: ['message', 'channel:main'], body: { body: 'reply via thread_id', thread_id: 'p1' }, created_at: 360 },
              { id: 'constructor', tags: ['message', 'channel:main'], body: { body: 'proto key' }, created_at: 400 },
            ],
            reply_summaries: {
              p1: { count: 2 },
              p2: { count: 0 },
              p3: { count: 1 },
              rep1: { count: 1 },
              rep2: { count: 1 },
            },
            has_more: false,
            next_cursor: null,
          });
        }
        return jsonRes({ ok: true });
      },
      signal: ac.signal,
    });
    const eng = createSyncEngine({
      instanceId: 'inst-s9d-ec2', principalHash: 'p1', storeId: 'default',
      client: { fetch: (u, i) => rc.request(u, i) }, readCache: rc, offlineCache: l2,
      leaderLock: createLeaderLock({ locks: null, storage }), storage,
      getDirectBinding: () => null, getActiveView: () => 'chat', getActiveChannel: () => 'main',
      getChannels: () => [{ id: 'main' }], getEnabledPages: () => [], getPinnedNavPages: () => [], getDisabledPlugins: () => [],
      isOnline: () => true, isHidden: () => false, tier2StartDelayMs: 1, tier3aPaceMs: 1, signal: ac.signal,
    });
    eng.start();
    await waitFor(() => eng.stats().cursor.monoChannelCursors['main']?.primaryDone === true, 'EC2 main done');
    assert.deepEqual(fetchedThreads, ['p3', 'p1'], 'must fetch newest-first and skip p2/replies/prototype keys');
    assert.deepEqual(fetchedChannels, ['main'], 'must skip __proto__/constructor/prototype channel IDs');
    eng.dispose();
    ac.abort();
  });

  it('RC S9d EC3: paginates 25-post boot seed past MAX_CHANNEL_PAGES_PER_PASS, finishes main & user before plugin, caps plugin at 150 incl. syncedSet & fresh L2, and terminates on non-advancing/empty cursors', async (t) => {
    const ac = new AbortController();
    t.after(() => ac.abort());

    // Build 22 pages for main (boot seed has 25 posts -> 21 cursored pages of 2 posts each),
    // 1 page for user channel `ops` (2 threads), and 3 pages for plugin channel `imp::plug` (60 + 60 + 60 = 180 threads).
    const storage = makeStorage();
    const plugSynced = ['plug-180', 'plug-179', 'plug-178', 'plug-177', 'plug-176'];
    storage.setItem('imp-ui-v2:sync:inst-s9d-ec3:p1:default', JSON.stringify({
      v: 1, storeUid: 'u12345678901', schemaVersion: 9, revEpoch: '', aclEpoch: 0, eventsSeq: 0,
      tier1Done: false, tier2Done: true,
      syncedThreads: plugSynced,
      channelCursors: {}, monoChannelCursors: {}, archivePaused: false,
    }));

    const events: string[] = [];
    const mainFeedUrls: string[] = [];
    const plugFeedUrls: string[] = [];
    const plugThreadGets: string[] = [];

    const makePage = (ch: string, idsAsc: readonly string[], hasMore: boolean, nextCursor: { before_ts: number; before_id: string } | null) => {
      const reply_summaries: Record<string, { count: number }> = {};
      const posts = idsAsc.map((id, i) => {
        reply_summaries[id] = { count: 1 };
        return { id, tags: ['message', `channel:${ch}`], body: { body: id }, created_at: 1000 + i };
      });
      return { ok: true, channel: ch, posts, reply_summaries, has_more: hasMore, next_cursor: nextCursor };
    };

    // Main boot seed: 25 posts (only 1 threaded root m-p0-1 + 24 plain posts) so it satisfies boot seed >= 25 posts rule.
    const mainSeedPosts: Record<string, unknown>[] = [];
    for (let i = 0; i < 25; i++) {
      mainSeedPosts.push({ id: `m-seed-${i + 1}`, tags: ['message', 'channel:main'], body: { body: `seed ${i}` }, created_at: 50_000 + i });
    }
    const mainSeedSummaries = { 'm-seed-25': { count: 2 } };

    // Plugin channel: 180 threaded posts (newest = plug-180 .. oldest = plug-001), 3 pages of 60.
    const plugPage1Ids = Array.from({ length: 60 }, (_, i) => `plug-${String(121 + i).padStart(3, '0')}`); // oldest=plug-121 .. newest=plug-180
    const plugPage2Ids = Array.from({ length: 60 }, (_, i) => `plug-${String(61 + i).padStart(3, '0')}`);  // oldest=plug-061 .. newest=plug-120
    const plugPage3Ids = Array.from({ length: 60 }, (_, i) => `plug-${String(1 + i).padStart(3, '0')}`);   // oldest=plug-001 .. newest=plug-060
    const plugL2Prewarmed = ['plug-175', 'plug-174', 'plug-173', 'plug-172', 'plug-171'];

    const transportEc3 = async (url: string) => {
        if (url.startsWith('/api/boot')) {
          return jsonRes({
            as_of_seq: 50, store_uid: 'u12345678901', schema_version: 9, rev_epoch: 'ep_ec3',
            domain_revs: {
              channels: 1, 'feed:main': 1, 'feed:ops': 1, 'feed:imp::plug': 1, plugins: 1, settings: 1,
              ...Object.fromEntries(plugL2Prewarmed.map((id) => [`thread:${id}`, 1])),
            },
            viewer_revs: {
              channels: 1, 'feed:main': 1, 'feed:ops': 1, 'feed:imp::plug': 1, plugins: 1, settings: 1,
              ...Object.fromEntries(plugL2Prewarmed.map((id) => [`thread:${id}`, 1])),
            },
            chrome_summary: null,
            active_seed: {
              view: 'chat', store_id: 'default', channel: 'main',
              channels: ['main', 'ops', 'imp::plug'],
              feed: {
                ok: true, channel: 'main',
                posts: mainSeedPosts,
                reply_summaries: mainSeedSummaries,
                has_more: true,
                next_cursor: { before_ts: 50_000, before_id: 'm-seed-1' },
              },
            },
          });
        }
        if (url.startsWith('/api/channels')) {
          return jsonRes({
            ok: true, default: 'main',
            channels: ['main', 'ops', 'imp::plug'],
            items: [
              { id: 'main', source: 'builtin', visible: true },
              { id: 'ops', source: 'user', visible: true },
              { id: 'imp::plug', source: 'plugin', plugin: 'demo', visible: true },
            ],
          }, 200, { etag: makeEtag('channels', 'u12345678901', 'anon', 1, 1, 'ch'), 'x-imp-rev-epoch': 'ep_ec3' });
        }
        if (url.startsWith('/api/feed')) {
          const u = new URL(url, 'http://imp.local');
          const tr = u.searchParams.get('thread_root_id');
          if (tr) {
            events.push(`th:${tr}`);
            if (tr.startsWith('plug-')) plugThreadGets.push(tr);
            return jsonRes({ ok: true, posts: [{ id: tr, body: { body: tr } }], has_more: false }, 200, {
              etag: makeEtag(`thread:${tr}`, 'u12345678901', 'anon', 1, 1, tr),
              'x-imp-rev-epoch': 'ep_ec3',
            });
          }
          const ch = u.searchParams.get('channel') ?? 'main';
          const bts = u.searchParams.get('before_ts');
          events.push(`feed:${ch}:${bts ?? 'head'}`);
          if (ch === 'main') {
            mainFeedUrls.push(url);
            const curTs = bts ? Number(bts) : 50_000;
            // 21 cursored pages: 50000 -> 49000 -> ... -> 30000 (last page has_more:false).
            const pageNum = Math.round((50_000 - curTs) / 1000) + 1;
            const nextTs = curTs - 1000;
            const hasMore = pageNum < 21;
            return jsonRes(makePage('main', [`m-p${pageNum}`], hasMore, hasMore ? { before_ts: nextTs, before_id: `m-p${pageNum}` } : null));
          }
          if (ch === 'ops') {
            return jsonRes(makePage('ops', ['ops-1', 'ops-2'], false, null));
          }
          if (ch === 'imp::plug') {
            plugFeedUrls.push(url);
            if (!bts) return jsonRes(makePage('imp::plug', plugPage1Ids, true, { before_ts: 3000, before_id: 'plug-121' }));
            if (bts === '3000') return jsonRes(makePage('imp::plug', plugPage2Ids, true, { before_ts: 2000, before_id: 'plug-061' }));
            if (bts === '2000') return jsonRes(makePage('imp::plug', plugPage3Ids, true, { before_ts: 1000, before_id: 'plug-001' }));
            return jsonRes(makePage('imp::plug', [], false, null));
          }
        }
        return jsonRes({ ok: true });
      };

    // Populate 5 plugin threads into L2 using a warm-up ReadCache, then mount a fresh ReadCache sharing only L2
    // so those 5 threads miss L1 peek() and must be discovered fresh via getReadCache() (L2).
    const { l2, rc: rcSeed } = makeTestCaches({ transport: transportEc3, signal: ac.signal });
    await rcSeed.fetchBoot({ view: 'chat', channel: 'main' });
    rcSeed.noteSseConnected('default', { revEpoch: 'ep_ec3', headSeq: 50 });
    for (const id of plugL2Prewarmed) {
      await rcSeed.request(`/api/feed?limit=75&thread_root_id=${id}`);
    }
    await new Promise((r) => setTimeout(r, 40));
    rcSeed.dispose();

    const rc = createReadCache({ transport: transportEc3, defaultStoreId: 'default', l2, signal: ac.signal });
    await rc.fetchBoot({ view: 'chat', channel: 'main' });
    rc.noteSseConnected('default', { revEpoch: 'ep_ec3', headSeq: 50 });
    assert.equal(rc.peek(`/api/feed?limit=75&thread_root_id=${plugL2Prewarmed[0]}`), null, 'prewarmed threads absent from L1');
    events.length = 0;
    plugThreadGets.length = 0;

    const eng = createSyncEngine({
      instanceId: 'inst-s9d-ec3', principalHash: 'p1', storeId: 'default',
      client: { fetch: (u, i) => rc.request(u, i) }, readCache: rc, offlineCache: l2,
      leaderLock: createLeaderLock({ locks: null, storage }), storage,
      getDirectBinding: () => null, getActiveView: () => 'chat', getActiveChannel: () => 'main',
      getChannels: () => [{ id: 'main' }], getEnabledPages: () => [], getPinnedNavPages: () => [], getDisabledPlugins: () => [],
      isOnline: () => true, isHidden: () => false, tier2StartDelayMs: 1, tier3aPaceMs: 0, signal: ac.signal,
    });
    eng.start();
    await waitFor(
      () => eng.stats().cursor.monoChannelCursors['main']?.primaryDone === true
        && eng.stats().cursor.monoChannelCursors['ops']?.primaryDone === true
        && eng.stats().cursor.monoChannelCursors['imp::plug']?.primaryDone === true,
      'EC3 all channels done',
      10_000,
    );

    assert.equal(mainFeedUrls.length, 21, 'main paginated all 21 cursored pages past MAX_CHANNEL_PAGES_PER_PASS');
    assert.equal(mainFeedUrls[0], '/api/feed?before_id=m-seed-1&before_ts=50000&channel=main&limit=75', 'canonical sorted query params');
    const lastMainIdx = events.lastIndexOf('th:m-p21');
    const lastOpsIdx = Math.max(events.lastIndexOf('th:ops-1'), events.lastIndexOf('th:ops-2'));
    const firstPlugIdx = events.findIndex((e) => e.startsWith('feed:imp::plug:') || e.startsWith('th:plug-'));
    assert.ok(lastMainIdx >= 0 && lastOpsIdx > lastMainIdx && firstPlugIdx > lastOpsIdx, `main & ops must finish before plugin (main=${lastMainIdx}, ops=${lastOpsIdx}, plug=${firstPlugIdx})`);
    assert.equal(plugThreadGets.length, 140, '150 cap minus 5 syncedSet minus 5 fresh cache = 140 HTTP thread GETs');
    assert.equal(plugThreadGets[0], 'plug-170', 'first fetched plugin thread is newest uncached (plug-170)');
    assert.equal(plugThreadGets[plugThreadGets.length - 1], 'plug-031', 'stops at exact 150th newest thread (plug-031)');
    assert.equal(plugFeedUrls.length, 3, 'stops on page 3 with 0 extra page GET after hitting 150 cap');
    eng.dispose();

    // Non-advancing / missing / non-finite next_cursor and empty posts terminate cleanly without looping.
    for (const [label, responder] of [
      ['repeated_cursor', (bts: string | null) => makePage('main', [bts ? 'p-rep-2' : 'p-rep-1'], true, { before_ts: 500, before_id: 'same' })],
      ['missing_cursor', () => ({ ok: true, channel: 'main', posts: [{ id: 'p-mc', body: { body: 'x' } }], reply_summaries: { 'p-mc': { count: 1 } }, has_more: true, next_cursor: null })],
      ['empty_posts', () => ({ ok: true, channel: 'main', posts: [], reply_summaries: {}, has_more: true, next_cursor: { before_ts: 100, before_id: 'x' } })],
    ] as const) {
      const sTerm = makeStorage();
      let feedGets = 0;
      const { l2: l2T, rc: rcT } = makeTestCaches({
        transport: async (url: string) => {
          if (url.startsWith('/api/channels')) return jsonRes({ ok: true, channels: ['main'], items: [{ id: 'main', source: 'builtin', visible: true }] });
          if (url.startsWith('/api/feed')) {
            const u = new URL(url, 'http://imp.local');
            if (u.searchParams.get('thread_root_id')) return jsonRes({ ok: true, posts: [], has_more: false });
            feedGets++;
            return jsonRes(responder(u.searchParams.get('before_ts')));
          }
          return jsonRes({ ok: true });
        },
        signal: ac.signal,
      });
      const engT = createSyncEngine({
        instanceId: `inst-s9d-term-${label}`, principalHash: 'p1', storeId: 'default',
        client: { fetch: (u, i) => rcT.request(u, i) }, readCache: rcT, offlineCache: l2T,
        leaderLock: createLeaderLock({ locks: null, storage: sTerm }), storage: sTerm,
        getDirectBinding: () => null, getActiveView: () => 'chat', getActiveChannel: () => 'main',
        getChannels: () => [{ id: 'main' }], getEnabledPages: () => [], getPinnedNavPages: () => [], getDisabledPlugins: () => [],
        isOnline: () => true, isHidden: () => false, tier2StartDelayMs: 1, tier3aPaceMs: 0, signal: ac.signal,
      });
      engT.start();
      await waitFor(() => engT.stats().cursor.monoChannelCursors['main']?.primaryDone === true, `term ${label}`);
      assert.ok(feedGets <= 2, `${label} must terminate cleanly without looping (got ${feedGets})`);
      engT.dispose();
    }
    ac.abort();
  });

  it('RC S9d EC4: mid-page abort preserves monoChannelCursors, reload head-scans without re-walking older pages, direct-store channelCursors stay isolated, and storeUid/schemaVersion change resets state', async (t) => {
    const ac = new AbortController();
    t.after(() => ac.abort());

    // Part A: Mid-page abort leaves monoChannelCursors[main] unadvanced; resume warms remaining roots without re-fetching synced ones.
    {
      const storage = makeStorage();
      const threadGets: string[] = [];
      let abortNow: (() => void) | null = null;
      let eng1Ref: SyncEngine | null = null;
      const makeTransport = () => async (url: string) => {
        if (url.startsWith('/api/channels')) {
          return jsonRes({ ok: true, channels: ['main'], items: [{ id: 'main', source: 'builtin', visible: true }] });
        }
        if (url.startsWith('/api/feed')) {
          const u = new URL(url, 'http://imp.local');
          const tr = u.searchParams.get('thread_root_id');
          if (tr) {
            threadGets.push(tr);
            if (tr === 'p2-b' && abortNow) {
              const fn = abortNow;
              abortNow = null;
              fn();
              return new Promise<Response>((_, rej) => setTimeout(() => rej(new DOMException('Aborted', 'AbortError')), 5));
            }
            return jsonRes({ ok: true, posts: [{ id: tr, body: { body: tr } }], has_more: false });
          }
          const bts = u.searchParams.get('before_ts');
          if (!bts) {
            return jsonRes({
              ok: true, channel: 'main',
              posts: [{ id: 'p1-a', body: { body: 'a' } }],
              reply_summaries: { 'p1-a': { count: 1 } },
              has_more: true, next_cursor: { before_ts: 900, before_id: 'p1-a' },
            });
          }
          return jsonRes({
            ok: true, channel: 'main',
            posts: [
              { id: 'p2-a', body: { body: 'a' } },
              { id: 'p2-b', body: { body: 'b' } },
              { id: 'p2-c', body: { body: 'c' } },
            ],
            reply_summaries: { 'p2-a': { count: 1 }, 'p2-b': { count: 1 }, 'p2-c': { count: 1 } },
            has_more: false, next_cursor: null,
          });
        }
        return jsonRes({ ok: true });
      };
      const { l2, rc } = makeTestCaches({ transport: makeTransport(), signal: ac.signal });
      const eng1 = createSyncEngine({
        instanceId: 'inst-s9d-4a', principalHash: 'p1', storeId: 'default',
        client: { fetch: (u, i) => rc.request(u, i) }, readCache: rc, offlineCache: l2,
        leaderLock: createLeaderLock({ locks: null, storage }), storage,
        getDirectBinding: () => null, getActiveView: () => 'chat', getActiveChannel: () => 'main',
        getChannels: () => [{ id: 'main' }], getEnabledPages: () => [], getPinnedNavPages: () => [], getDisabledPlugins: () => [],
        isOnline: () => true, isHidden: () => false, tier2StartDelayMs: 1, tier3aPaceMs: 1, signal: ac.signal,
      });
      eng1Ref = eng1;
      abortNow = () => eng1Ref?.dispose();
      eng1.start();
      await waitFor(() => eng1.stats().disposed, 'eng1 disposed mid-page-2');
      // p2-c was synced (newest-first), p2-b aborted -> monoChannelCursors.main still at beforeTs=900, primaryDone unset.
      const savedAfterAbort = JSON.parse(storage.getItem('imp-ui-v2:sync:inst-s9d-4a:p1:default')!) as {
        syncedThreads: string[];
        monoChannelCursors: Record<string, { beforeTs?: number; primaryDone?: boolean }>;
      };
      assert.equal(savedAfterAbort.monoChannelCursors['main']?.beforeTs, 900, 'mid-page abort must not advance beforeTs');
      assert.notEqual(savedAfterAbort.monoChannelCursors['main']?.primaryDone, true, 'mid-page abort must not mark primaryDone');
      assert.equal(savedAfterAbort.syncedThreads.includes('p2-c'), true, 'already-synced root on aborted page recorded');

      // Resume in new engine: warms p2-b and p2-a without re-fetching p1-a or p2-c!
      const getsBeforeResume = threadGets.length;
      const { l2: l2R, rc: rcR } = makeTestCaches({ transport: makeTransport(), signal: ac.signal });
      const eng2 = createSyncEngine({
        instanceId: 'inst-s9d-4a', principalHash: 'p1', storeId: 'default',
        client: { fetch: (u, i) => rcR.request(u, i) }, readCache: rcR, offlineCache: l2R,
        leaderLock: createLeaderLock({ locks: null, storage }), storage,
        getDirectBinding: () => null, getActiveView: () => 'chat', getActiveChannel: () => 'main',
        getChannels: () => [{ id: 'main' }], getEnabledPages: () => [], getPinnedNavPages: () => [], getDisabledPlugins: () => [],
        isOnline: () => true, isHidden: () => false, tier2StartDelayMs: 1, tier3aPaceMs: 1, signal: ac.signal,
      });
      eng2.start();
      await waitFor(() => eng2.stats().cursor.monoChannelCursors['main']?.primaryDone === true, 'eng2 resumed & finished');
      assert.deepEqual(threadGets.slice(getsBeforeResume), ['p2-b', 'p2-a'], 'resume warms only remaining roots on aborted page');
      eng2.dispose();
    }

    // Part B: Reload with primaryDone:true warms new thread on head page without re-walking older cursored pages,
    //         and switching to direct-store sees cursor.channelCursors untouched.
    {
      const storage = makeStorage();
      storage.setItem('imp-ui-v2:sync:inst-s9d-4b:p1:default', JSON.stringify({
        v: 1, storeUid: 'u12345678901', schemaVersion: 9, revEpoch: '', aclEpoch: 0, eventsSeq: 0,
        tier1Done: false, tier2Done: true,
        syncedThreads: ['th-old'],
        channelCursors: {},
        monoChannelCursors: { main: { beforeTs: 500, beforeId: 'th-old', primaryCount: 30, primaryDone: true } },
        archivePaused: false,
      }));
      const feedUrls: string[] = [];
      const threadGets: string[] = [];
      const { l2, rc } = makeTestCaches({
        transport: async (url: string) => {
          if (url.startsWith('/api/channels')) {
            return jsonRes({ ok: true, channels: ['main'], items: [{ id: 'main', source: 'builtin', visible: true }] });
          }
          if (url.startsWith('/api/feed')) {
            const u = new URL(url, 'http://imp.local');
            const tr = u.searchParams.get('thread_root_id');
            if (tr) {
              threadGets.push(tr);
              return jsonRes({ ok: true, posts: [{ id: tr, body: { body: tr } }], has_more: false });
            }
            feedUrls.push(url);
            return jsonRes({
              ok: true, channel: 'main',
              posts: [
                { id: 'th-old', body: { body: 'old' }, created_at: 900 },
                { id: 'th-brand-new', body: { body: 'new' }, created_at: 1100 },
              ],
              reply_summaries: { 'th-old': { count: 2 }, 'th-brand-new': { count: 1 } },
              has_more: true,
              next_cursor: { before_ts: 900, before_id: 'th-old' },
            });
          }
          return jsonRes({ ok: true });
        },
        signal: ac.signal,
      });
      const eng = createSyncEngine({
        instanceId: 'inst-s9d-4b', principalHash: 'p1', storeId: 'default',
        client: { fetch: (u, i) => rc.request(u, i) }, readCache: rc, offlineCache: l2,
        leaderLock: createLeaderLock({ locks: null, storage }), storage,
        getDirectBinding: () => null, getActiveView: () => 'chat', getActiveChannel: () => 'main',
        getChannels: () => [{ id: 'main' }], getEnabledPages: () => [], getPinnedNavPages: () => [], getDisabledPlugins: () => [],
        isOnline: () => true, isHidden: () => false, tier2StartDelayMs: 1, tier3aPaceMs: 1, signal: ac.signal,
      });
      eng.start();
      await waitFor(() => threadGets.includes('th-brand-new'), 'reload head-scan warmed new thread');
      await new Promise((r) => setTimeout(r, 40));
      assert.deepEqual(threadGets, ['th-brand-new'], 'only newly posted head thread warmed');
      assert.equal(feedUrls.some((u) => u.includes('before_ts=')), false, 'must not re-walk older cursored pages when primaryDone:true');
      assert.deepEqual(eng.stats().cursor.channelCursors, {}, 'direct-store cursor.channelCursors untouched by monolith T3a');
      eng.dispose();

      // Switching to direct-store runs direct T3a because cursor.channelCursors is empty.
      const binding = makeDirectBinding('default', 'http://127.0.0.1:7710');
      let directTreeCalls = 0;
      const { l2: l2D, rc: rcD } = makeTestCaches({
        transport: async (url: string, init?: RequestInit) => {
          const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as Record<string, unknown>) : {};
          const op = String(body['op'] ?? '');
          const hdrs = {
            etag: makeEtag('query', 'u12345678901', 'anon', 50, 1, op),
            'x-imp-rev-epoch': 'ep_ds', 'x-imp-store-uid': 'u12345678901', 'x-imp-store-schema-version': '9', 'x-imp-store-seq': '50',
          };
          if (op === 'events_page') {
            return jsonRes({
              result: {
                store_uid: 'u12345678901', schema_version: 9, rev_epoch: 'ep_ds', acl_epoch: 1,
                since_seq: 0, head_seq: 50, events_floor_seq: 0, next_since: 50,
                has_more: false, truncated: false, resync_required: false, events: [],
              },
            });
          }
          if (op === 'tagged_page') {
            const tag = String((body['query'] as Record<string, unknown>)?.['tag'] ?? '');
            return jsonRes({
              result: {
                items: tag === 'message' ? [makeTaggedItem('ds-th-1', ['message', 'channel:main'], { body: 'ds' }, 100)] : [],
                exhausted: true,
              },
            }, 200, hdrs);
          }
          if (op === 'incoming_trees') {
            directTreeCalls++;
            return jsonRes({
              result: {
                store_uid: 'u12345678901', schema_version: 9, rev_epoch: 'ep_ds', acl_epoch: 1, head_seq: 50,
                trees: [{ root_id: 'ds-th-1', result: { items: [], has_more: false }, etag: makeEtag('query', 'u12345678901', 'anon', 50, 1, 'ds-th-1'), body_truncated: false }],
                missing: [], has_more: false, truncated: false, remaining_root_ids: [],
              },
            });
          }
          return jsonRes({ ok: true });
        },
        storeBases: binding.config.stores,
        signal: ac.signal,
      });
      const engD = createSyncEngine({
        instanceId: 'inst-s9d-4b', principalHash: 'p1', storeId: 'default',
        client: { fetch: (u, i) => rcD.request(u, i) }, readCache: rcD, offlineCache: l2D,
        leaderLock: createLeaderLock({ locks: null, storage }), storage,
        getDirectBinding: () => binding, getActiveView: () => 'chat', getActiveChannel: () => 'main',
        getChannels: () => [{ id: 'main' }], getEnabledPages: () => [], getPinnedNavPages: () => [], getDisabledPlugins: () => [],
        isOnline: () => true, isHidden: () => false, tier2StartDelayMs: 1, tier3aPaceMs: 1, signal: ac.signal,
      });
      engD.start();
      await waitFor(() => engD.stats().cursor.channelCursors['main']?.done === true, 'direct-store ran T3a');
      assert.ok(directTreeCalls >= 1, 'direct-store T3a was not skipped after monolith T3a');
      engD.dispose();
    }

    // Part C: storeUid / schemaVersion change resets syncedSet, monoChannelCursors, and tier2Done.
    {
      const storage = makeStorage();
      storage.setItem('imp-ui-v2:sync:inst-s9d-4c:p1:default', JSON.stringify({
        v: 1, storeUid: 'u-old-store', schemaVersion: 9, revEpoch: '', aclEpoch: 0, eventsSeq: 0,
        tier1Done: false, tier2Done: true,
        syncedThreads: ['th-stale-1'],
        channelCursors: {},
        monoChannelCursors: { main: { primaryCount: 10, primaryDone: true } },
        archivePaused: false,
      }));
      let tasksGets = 0;
      const threadGets: string[] = [];
      const { l2, rc } = makeTestCaches({
        transport: async (url: string) => {
          const fenceHdrs = { 'x-imp-store-uid': 'u-new-store', 'x-imp-store-schema-version': '10' };
          if (url.startsWith('/api/tasks')) {
            tasksGets++;
            return jsonRes({ ok: true, tasks: [] }, 200, fenceHdrs);
          }
          if (url.startsWith('/api/channels')) {
            return jsonRes({ ok: true, channels: ['main'], items: [{ id: 'main', source: 'builtin', visible: true }] }, 200, fenceHdrs);
          }
          if (url.startsWith('/api/feed')) {
            const u = new URL(url, 'http://imp.local');
            const tr = u.searchParams.get('thread_root_id');
            if (tr) {
              threadGets.push(tr);
              return jsonRes({ ok: true, posts: [{ id: tr, body: { body: tr } }], has_more: false }, 200, fenceHdrs);
            }
            return jsonRes({
              ok: true, channel: 'main',
              posts: [{ id: 'th-stale-1', body: { body: 're-synced' }, created_at: 100 }],
              reply_summaries: { 'th-stale-1': { count: 1 } },
              has_more: false, next_cursor: null,
            }, 200, fenceHdrs);
          }
          return jsonRes({ ok: true }, 200, fenceHdrs);
        },
        signal: ac.signal,
      });
      const eng = createSyncEngine({
        instanceId: 'inst-s9d-4c', principalHash: 'p1', storeId: 'default',
        client: { fetch: (u, i) => rc.request(u, i) }, readCache: rc, offlineCache: l2,
        leaderLock: createLeaderLock({ locks: null, storage }), storage,
        getDirectBinding: () => null, getActiveView: () => 'chat', getActiveChannel: () => 'main',
        getChannels: () => [{ id: 'main' }],
        getEnabledPages: () => [{ id: 'chat', plugin: 'swarm' }, { id: 'tasks', plugin: 'tasks' }],
        getPinnedNavPages: () => [], getDisabledPlugins: () => [],
        isOnline: () => true, isHidden: () => false, tier2StartDelayMs: 1, tier3aPaceMs: 1, signal: ac.signal,
      });
      eng.start();
      await waitFor(
        () => eng.stats().cursor.storeUid === 'u-new-store'
          && eng.stats().cursor.schemaVersion === 10
          && tasksGets >= 1
          && threadGets.includes('th-stale-1')
          && eng.stats().cursor.monoChannelCursors['main']?.primaryDone === true,
        'fence reset re-ran T2 and re-synced threads',
      );
      assert.equal(eng.stats().cursor.tier2Done, true);
      assert.equal(eng.stats().cursor.monoChannelCursors['main']?.primaryDone, true);
      eng.dispose();
    }
    ac.abort();
  });

  it('RC S9d EC5: 403 skips only that channel, 404 latches monolithThread404, thread:<tid> deletes syncedSet & refreshes, and threadIds:[] emits 0 /api/feed or /api/channels GETs', async (t) => {
    const ac = new AbortController();
    t.after(() => ac.abort());

    // Part A: 403 on `secret` skips only `secret` and still warms `ops`; thread:<tid> invalidation deletes syncedSet & refreshes.
    {
      const storage = makeStorage();
      const threadGets: string[] = [];
      const { l2, rc } = makeTestCaches({
        transport: async (url: string) => {
          if (url.startsWith('/api/channels')) {
            return jsonRes({
              ok: true, channels: ['main', 'secret', 'ops'],
              items: [
                { id: 'main', source: 'builtin', visible: true },
                { id: 'secret', source: 'user', visible: true },
                { id: 'ops', source: 'user', visible: true },
              ],
            });
          }
          if (url.startsWith('/api/feed')) {
            const u = new URL(url, 'http://imp.local');
            const tr = u.searchParams.get('thread_root_id');
            if (tr) {
              threadGets.push(tr);
              return jsonRes({ ok: true, posts: [{ id: tr, body: { body: tr } }], has_more: false });
            }
            const ch = u.searchParams.get('channel') ?? 'main';
            if (ch === 'secret') return jsonRes({ error: 'forbidden' }, 403);
            if (ch === 'ops') {
              return jsonRes({
                ok: true, channel: 'ops',
                posts: [{ id: 'ops-hot', body: { body: 'hot' } }],
                reply_summaries: { 'ops-hot': { count: 1 } },
                has_more: false, next_cursor: null,
              });
            }
            return jsonRes({ ok: true, channel: 'main', posts: [], reply_summaries: {}, has_more: false, next_cursor: null });
          }
          return jsonRes({ ok: true });
        },
        signal: ac.signal,
      });
      const eng = createSyncEngine({
        instanceId: 'inst-s9d-5a', principalHash: 'p1', storeId: 'default',
        client: { fetch: (u, i) => rc.request(u, i) }, readCache: rc, offlineCache: l2,
        leaderLock: createLeaderLock({ locks: null, storage }), storage,
        getDirectBinding: () => null, getActiveView: () => 'chat', getActiveChannel: () => 'main',
        getChannels: () => [{ id: 'main' }], getEnabledPages: () => [], getPinnedNavPages: () => [], getDisabledPlugins: () => [],
        isOnline: () => true, isHidden: () => false, tier2StartDelayMs: 1, tier3aPaceMs: 1,
        coalesceMs: { fastActive: 15, mediumActive: 25, slowActive: 35, fastHidden: 25, mediumHidden: 35, slowHidden: 45 },
        signal: ac.signal,
      });
      eng.start();
      await waitFor(() => threadGets.includes('ops-hot'), '403 on secret did not block ops');
      assert.equal(eng.stats().cursor.syncedThreads.includes('ops-hot'), true);
      assert.equal(eng.stats().consecutiveErrors, 0);

      // Invalidate thread:ops-hot -> deletes from syncedSet immediately and queues fast refresh.
      eng.onDomainInvalidated({ storeId: 'default', storeUid: 'u1', asOfSeq: 5, domains: ['thread:ops-hot'], viewerDomains: [], resync: false });
      assert.equal(eng.stats().cursor.syncedThreads.includes('ops-hot'), false, 'thread:<tid> immediately deletes tid from syncedSet');
      await waitFor(() => threadGets.filter((id) => id === 'ops-hot').length === 2, 'thread:<tid> queued fast refresh');
      eng.dispose();
    }

    // Part B: 404 on /api/feed head latches monolithThread404 and stops further channels.
    {
      const storage = makeStorage();
      const feedUrls: string[] = [];
      const { l2, rc } = makeTestCaches({
        transport: async (url: string) => {
          if (url.startsWith('/api/channels')) {
            return jsonRes({
              ok: true, channels: ['main', 'ops'],
              items: [{ id: 'main', source: 'builtin', visible: true }, { id: 'ops', source: 'user', visible: true }],
            });
          }
          if (url.startsWith('/api/feed')) {
            feedUrls.push(url);
            return jsonRes({ error: 'not found' }, 404);
          }
          return jsonRes({ ok: true });
        },
        signal: ac.signal,
      });
      const eng = createSyncEngine({
        instanceId: 'inst-s9d-5b', principalHash: 'p1', storeId: 'default',
        client: { fetch: (u, i) => rc.request(u, i) }, readCache: rc, offlineCache: l2,
        leaderLock: createLeaderLock({ locks: null, storage }), storage,
        getDirectBinding: () => null, getActiveView: () => 'chat', getActiveChannel: () => 'main',
        getChannels: () => [{ id: 'main' }], getEnabledPages: () => [], getPinnedNavPages: () => [], getDisabledPlugins: () => [],
        isOnline: () => true, isHidden: () => false, tier2StartDelayMs: 1, tier3aPaceMs: 1, signal: ac.signal,
      });
      eng.start();
      await waitFor(() => feedUrls.length >= 1, '404 feed hit');
      await new Promise((r) => setTimeout(r, 40));
      assert.equal(feedUrls.length, 1, '404 on /api/feed must latch monolithThread404 and stop');
      eng.dispose();
    }

    // Part C: ch.threadIds: [] emits 0 /api/feed or /api/channels GETs.
    {
      const storage = makeStorage();
      const seen: string[] = [];
      const { l2, rc } = makeTestCaches({
        transport: async (url: string) => {
          seen.push(url);
          return jsonRes({ ok: true });
        },
        signal: ac.signal,
      });
      const eng = createSyncEngine({
        instanceId: 'inst-s9d-5c', principalHash: 'p1', storeId: 'default',
        client: { fetch: (u, i) => rc.request(u, i) }, readCache: rc, offlineCache: l2,
        leaderLock: createLeaderLock({ locks: null, storage }), storage,
        getDirectBinding: () => null, getActiveView: () => 'chat', getActiveChannel: () => 'main',
        getChannels: () => [{ id: 'main', threadIds: [] }], getEnabledPages: () => [], getPinnedNavPages: () => [], getDisabledPlugins: () => [],
        isOnline: () => true, isHidden: () => false, tier2StartDelayMs: 1, tier3aPaceMs: 1, signal: ac.signal,
      });
      eng.start();
      await waitFor(() => eng.stats().cursor.tier2Done, '5c T2 done');
      await new Promise((r) => setTimeout(r, 40));
      assert.deepEqual(seen.filter((u) => u.startsWith('/api/feed') || u.startsWith('/api/channels')), [], 'threadIds:[] emits 0 /api/feed or /api/channels GETs');
      eng.dispose();
    }
    ac.abort();
  });
});
