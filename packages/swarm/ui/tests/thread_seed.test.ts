// Deterministic unit tests for frame-0 feed-root thread seeding, 0-reply
// domain_rev freshness gating, ReadCache L1 peek, and lossless truncated-body
// hydration (task-6964).

import assert from 'node:assert/strict';
import {existsSync} from 'node:fs';
import {registerHooks} from 'node:module';
import {dirname, extname, resolve} from 'node:path';
import {describe, it} from 'node:test';
import {fileURLToPath, pathToFileURL} from 'node:url';

import type {EdgeRecord, NodeRecord} from '../../../../clients/web/core/state.ts';
import type {FeedThreadSeed, SwarmReadCacheLike, SwarmReadCachePeek} from '../history.ts';
import type {SwarmOfflineCacheLike} from '../history_cache.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const SWARM_UI_ROOT = resolve(HERE, '..');
const REPO_ROOT = resolve(SWARM_UI_ROOT, '../../..');
const UI_ROOT = resolve(REPO_ROOT, 'clients', 'web');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('@imp/core/')) {
      const raw = specifier.slice('@imp/core/'.length);
      const sub = raw.endsWith('.js') ? raw.replace(/\.js$/, '.ts') : (extname(raw) ? raw : `${raw}.ts`);
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'core', sub)).href, context);
    }
    if (specifier === '@imp/theme' || specifier === '@imp/theme/index.js') {
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/theme/')) {
      const sub = specifier.slice('@imp/theme/'.length).replace(/\.js$/, '.ts');
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'theme', sub)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '.ts');
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'components', sub)).href, context);
    }
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const baseDir = dirname(fileURLToPath(context.parentURL));
      if (specifier.endsWith('.js')) {
        const ts = resolve(baseDir, specifier.replace(/\.js$/, '.ts'));
        if (existsSync(ts)) return nextResolve(pathToFileURL(ts).href, context);
      } else if (!extname(specifier)) {
        const ts = resolve(baseDir, `${specifier}.ts`);
        if (existsSync(ts)) return nextResolve(pathToFileURL(ts).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

Object.assign(globalThis, { HTMLElement: class {} });

const {
  applyHydratedNodeBody,
  bindBusReadCache,
  buildFeedThreadSeed,
  clearHydratedThreads,
  createHistoryPager,
  createHttpHistoryApi,
  getBusReadCache,
  isFeedThreadSeedFresh,
  isNodeBodyTruncated,
  lookupFeedThreadSeed,
  markNodeBodyTruncated,
  readFeedNodeRev,
  recordFeedThreadSeed,
  registerFeedSeedSource,
  resolveFeedHydration,
  resolveFeedSeedPartKey,
  scheduleHistoryBackfill,
} = await import('../history.ts');
const { parseFeedNode, refreshFeedNodeRevs } = await import('../history_cache.ts');
const { SWARM_DETAIL_LRU_MAX, readNodeWaiting } = await import('../channel_mute.ts');
const { projectStoreGraph } = await import('../graph.ts');
const { createReadCache } = await import('../../../workbench/ui/offline_cache.ts');

const ETAG_MAIN_7 = 'W/"feed:main:uid_abc12345:0123456789abcdef:7:2:fedcba9876543210"';
const ETAG_MAIN_8 = 'W/"feed:main:uid_abc12345:0123456789abcdef:8:2:fedcba9876543211"';
const ETAG_FW_3 = 'W/"feed:imp::flywheel:uid_abc12345:0123456789abcdef:3:0:0123456789abcdef"';

function mkNode(id: string, overrides: Partial<NodeRecord> = {}): NodeRecord {
  return {
    id,
    tags: ['message', 'channel:main'],
    owner: 'human:alice',
    body: { author: 'alice', author_kind: 'human', text: `Hello from ${id}`, created_at: 1_700_000_000_000 },
    version: 1,
    updated_at: 1_700_000_000_000,
    ...overrides,
  };
}

function mkRawPost(id: string, extra: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    id,
    tags: ['message', 'channel:main'],
    owner: 'human:alice',
    body: { author: 'alice', author_kind: 'human', text: `Body ${id}`, created_at: 1_700_000_000_000 },
    version: 1,
    updated_at: 1_700_000_000_000,
    ...extra,
  };
}

function mkReadCache(opts: {
  revs?: Record<string, number>;
  revConfirmed?: boolean;
  sseConnected?: boolean;
  peeks?: Record<string, SwarmReadCachePeek>;
} = {}): SwarmReadCacheLike {
  const revs = new Map(Object.entries(opts.revs ?? {}));
  return {
    peek: (url) => opts.peeks?.[url] ?? null,
    domainRev: (domain) => revs.get(domain),
    stats: () => ({
      revConfirmed: opts.revConfirmed ?? true,
      sseConnected: opts.sseConnected ?? true,
    }),
  };
}

async function flushTicks(n = 4): Promise<void> {
  for (let i = 0; i < n; i++) await new Promise<void>((r) => setImmediate(r));
}

describe('task-6964: frame-0 feed-root thread seeding & 0-reply fast path', () => {
  it('tracks body_truncated without extra enumerable keys and applies lossless hydrated body safely', () => {
    const raw = mkRawPost('big-1', {
      body: { author: 'alice', text: 'preview...' },
      created_at: 1_700_000_005_000,
      version: 2,
      updated_at: 1_700_000_006_000,
      body_truncated: true,
      waiting_on: [{ target: 'human:alice', kind: 'decision' }],
    });
    const parsed = parseFeedNode(raw);
    assert.ok(parsed);
    assert.equal(isNodeBodyTruncated(parsed), true);
    assert.equal(Object.prototype.hasOwnProperty.call(parsed, 'body_truncated'), false);
    assert.deepEqual(Object.keys(parsed).sort(), ['body', 'id', 'owner', 'tags', 'updated_at', 'version']);

    // Stale version and mismatched ID are no-ops.
    assert.equal(
      applyHydratedNodeBody(parsed, { id: 'big-1', version: 1, updatedAt: 1, body: { text: 'old' } }),
      parsed,
    );
    assert.equal(
      applyHydratedNodeBody(parsed, { id: 'other', version: 2, updatedAt: 1, body: { text: 'wrong' } }),
      parsed,
    );

    // Same-version overlay keeps node.updated_at, preserves synthesized created_at & waiting_on, clears truncated flag.
    const sameVer = applyHydratedNodeBody(parsed, {
      id: 'big-1',
      version: 2,
      updatedAt: 1_700_000_009_000,
      body: { author: 'alice', text: 'full lossless body' },
    });
    assert.notEqual(sameVer, parsed);
    assert.equal(isNodeBodyTruncated(sameVer), false);
    assert.equal(sameVer.body['text'], 'full lossless body');
    assert.equal(sameVer.body['created_at'], 1_700_000_005_000);
    assert.equal(sameVer.updated_at, 1_700_000_006_000);
    assert.deepEqual(readNodeWaiting(sameVer), readNodeWaiting(parsed));

    // Applying again to a non-truncated node is a no-op.
    assert.equal(
      applyHydratedNodeBody(sameVer, { id: 'big-1', version: 3, updatedAt: 99, body: { text: 'again' } }),
      sameVer,
    );

    // Newer-version overlay advances version & updated_at and respects explicit body timestamp.
    const newer = applyHydratedNodeBody(parsed, {
      id: 'big-1',
      version: 3,
      updatedAt: 1_700_000_010_000,
      body: { author: 'alice', text: 'edited full', createdAt: 1_700_000_007_000 },
    });
    assert.equal(newer.version, 3);
    assert.equal(newer.updated_at, 1_700_000_010_000);
    assert.equal(newer.body['created_at'], undefined);
    assert.equal(newer.body['createdAt'], 1_700_000_007_000);

    const manual = markNodeBodyTruncated(mkNode('m-man'));
    assert.equal(isNodeBodyTruncated(manual), true);
    assert.equal(isNodeBodyTruncated(null), false);
  });

  it('stamps channel feed ETag domain_rev + threadRev and advances retained nodes on revalidation', async () => {
    const ac = new AbortController();
    const rc = mkReadCache({ revs: { 'feed:main': 7, 'thread:m-2': 4, 'feed:imp::flywheel': 3 } });
    let rev = 7;
    let includeSummaries = true;
    const api = createHttpHistoryApi({
      cache: null,
      getReadCache: () => rc,
      fetchFn: async (input) => {
        const u = new URL(String(input), 'http://localhost');
        const ch = u.searchParams.get('channel') ?? 'main';
        if (ch === 'imp::flywheel') {
          return new Response(JSON.stringify({
            channel: 'imp::flywheel',
            posts: [mkRawPost('fw-1', { tags: ['message', 'channel:imp::flywheel'] })],
            edges: [],
            reply_summaries: {},
            has_more: false,
            next_cursor: null,
          }), { status: 200, headers: { 'content-type': 'application/json', etag: ETAG_FW_3 } });
        }
        return new Response(JSON.stringify({
          channel: 'main',
          posts: [mkRawPost('m-1'), mkRawPost('m-2')],
          edges: [],
          ...(includeSummaries ? { reply_summaries: { 'm-2': { count: 2, latest_at: 1_700_000_001_000 } } } : {}),
          has_more: false,
          next_cursor: null,
        }), { status: 200, headers: { 'content-type': 'application/json', etag: rev === 7 ? ETAG_MAIN_7 : ETAG_MAIN_8 } });
      },
    });

    const p1 = await api.fetchPage({ scope: { kind: 'channel', channel: 'main' }, cursor: null, limit: 75, signal: ac.signal });
    const m1 = p1.items.find((n) => n.id === 'm-1')!;
    const m2 = p1.items.find((n) => n.id === 'm-2')!;
    assert.deepEqual(readFeedNodeRev(m1), {
      hasReplySummaries: true,
      domain: 'feed:main',
      domainRev: 7,
      storeUid: 'uid_abc12345',
      feedUrl: '/api/feed?channel=main&limit=75',
    });
    assert.deepEqual(readFeedNodeRev(m2), {
      hasReplySummaries: true,
      domain: 'feed:main',
      domainRev: 7,
      storeUid: 'uid_abc12345',
      feedUrl: '/api/feed?channel=main&limit=75',
      threadRev: 4,
    });

    rev = 8;
    const p2 = await api.fetchPage({ scope: { kind: 'channel', channel: 'main' }, cursor: null, limit: 75, signal: ac.signal });
    refreshFeedNodeRevs([m1, m2], p2.items);
    assert.equal(readFeedNodeRev(m1)?.domainRev, 8);
    // Older revision must not regress a retained node.
    refreshFeedNodeRevs(p2.items, [m1]);
    assert.equal(readFeedNodeRev(p2.items[0]!)?.domainRev, 8);

    // Colon-scoped domain parses intact.
    const fw = await api.fetchPage({ scope: { kind: 'channel', channel: 'imp::flywheel' }, cursor: null, limit: 75, signal: ac.signal });
    assert.equal(readFeedNodeRev(fw.items[0]!)?.domain, 'feed:imp::flywheel');
    assert.equal(readFeedNodeRev(fw.items[0]!)?.domainRev, 3);

    // Missing reply_summaries leaves provenance null so 0-reply cannot be assumed.
    includeSummaries = false;
    const p3 = await api.fetchPage({ scope: { kind: 'channel', channel: 'main' }, cursor: null, limit: 75, signal: ac.signal });
    assert.equal(readFeedNodeRev(p3.items[0]!), null);
    ac.abort();
  });

  it('builds scoped FeedThreadSeed without leaking active paged channel onto cross-channel live nodes', async () => {
    const ac = new AbortController();
    const rc = mkReadCache({ revs: { 'feed:main': 7 } });
    const api = createHttpHistoryApi({
      cache: null,
      getReadCache: () => rc,
      fetchFn: async () => new Response(JSON.stringify({
        channel: 'main',
        posts: [mkRawPost('p-1', { version: 2, body_truncated: true }), mkRawPost('p-2')],
        edges: [],
        reply_summaries: { 'p-2': { count: 3, latest_at: 1_700_000_002_000 } },
        derived_goals: { 'p-2': [{ id: 'task-77', kind: 'task', status: 'in_progress', title: 'Follow-up', updated_at: 1_700_000_002_000 }] },
        has_more: false,
        next_cursor: null,
      }), { status: 200, headers: { 'content-type': 'application/json', etag: ETAG_MAIN_7 } }),
    });
    const page = await api.fetchPage({ scope: { kind: 'channel', channel: 'main' }, cursor: null, limit: 75, signal: ac.signal });
    const liveOnly = mkNode('live-main', { tags: ['message'] });
    const replyToP2 = mkNode('r-1', {
      body: { author: 'lead', author_kind: 'agent', text: 'reply', thread_id: 'p-2', created_at: 1_700_000_001_000 },
    });
    const orphanReply = mkNode('r-orphan', {
      body: { author: 'lead', author_kind: 'agent', text: 'orphan', thread_id: 'missing-root', created_at: 1_700_000_001_000 },
    });
    const branch = mkNode('br-1', { tags: ['message', 'branch'] });
    const edges: EdgeRecord[] = [
      { src: 'p-2', kind: 'about', dst: 'node:task-1' },
      { src: 'r-1', kind: 'replies_to', dst: 'node:p-2' },
      { src: 'other', kind: 'about', dst: 'node:task-9' },
    ];
    const graph = projectStoreGraph([...page.items, liveOnly, replyToP2, orphanReply, branch], edges, { selfId: 'alice' });
    const sums = page.replySummaries ?? new Map();

    // Paged root carries channel, max replyCount, filtered edges, and ETag rev.
    const s2 = buildFeedThreadSeed({
      id: 'r-1', // resolves reply ID to loaded root p-2
      messagesById: graph.messagesById,
      pagedNodes: page.items,
      liveNodes: [replyToP2],
      pagedEdges: edges,
      replySummaries: sums,
      derivedGoals: page.derivedGoals,
      channel: 'main',
      storeId: 'default',
      viewer: 'alice',
      resyncGen: 2,
    });
    assert.ok(s2);
    assert.equal(s2.node.id, 'p-2');
    assert.equal(s2.channel, 'main');
    assert.equal(s2.replyCount, 3);
    assert.equal(s2.edges.length, 2);
    assert.equal(s2.hasReplySummaries, true);
    assert.equal(s2.domainRev, 7);
    assert.equal(s2.feedUrl, '/api/feed?channel=main&limit=75');
    assert.equal(s2.derivedGoals?.length, 1);
    assert.equal(s2.derivedGoals?.[0]?.id, 'task-77');

    // Cross-channel live-only node opened while viewing `ops` MUST keep channel '' (no ops bleed).
    const sLive = buildFeedThreadSeed({
      id: 'live-main',
      messagesById: graph.messagesById,
      pagedNodes: [],
      liveNodes: [liveOnly],
      pagedEdges: [],
      replySummaries: new Map(),
      channel: 'ops',
      storeId: 'default',
      viewer: 'alice',
      resyncGen: 2,
    });
    assert.ok(sLive);
    assert.equal(sLive.channel, '');
    assert.equal(sLive.hasReplySummaries, false);

    // Same-version non-truncated live node wins body while retaining paged rev; newer version drops stale rev.
    const liveP1Same = mkNode('p-1', { version: 2, body: { author: 'alice', text: 'full live', created_at: 1_700_000_000_000 } });
    const sSame = buildFeedThreadSeed({
      id: 'p-1', messagesById: graph.messagesById, pagedNodes: page.items, liveNodes: [liveP1Same],
      pagedEdges: [], replySummaries: sums, channel: 'main', storeId: 'default', viewer: 'alice', resyncGen: 0,
    });
    assert.equal(sSame?.bodyTruncated, false);
    assert.equal(sSame?.domainRev, 7);

    const liveP1New = mkNode('p-1', { version: 3 });
    const sNew = buildFeedThreadSeed({
      id: 'p-1', messagesById: graph.messagesById, pagedNodes: page.items, liveNodes: [liveP1New],
      pagedEdges: [], replySummaries: sums, channel: 'main', storeId: 'default', viewer: 'alice', resyncGen: 0,
    });
    assert.equal(sNew?.hasReplySummaries, false);
    assert.equal(sNew?.domainRev, undefined);

    // Deleted live node, branch, unresolved reply, and auth-blocked all return null.
    assert.equal(buildFeedThreadSeed({
      id: 'p-1', messagesById: graph.messagesById, pagedNodes: page.items, liveNodes: [mkNode('p-1', { deleted: true })],
      pagedEdges: [], replySummaries: sums, channel: 'main', storeId: 'default', viewer: 'alice', resyncGen: 0,
    }), null);
    assert.equal(buildFeedThreadSeed({
      id: 'br-1', messagesById: graph.messagesById, pagedNodes: [branch], liveNodes: [],
      pagedEdges: [], replySummaries: sums, channel: 'main', storeId: 'default', viewer: 'alice', resyncGen: 0,
    }), null);
    assert.equal(buildFeedThreadSeed({
      id: 'r-orphan', messagesById: graph.messagesById, pagedNodes: [orphanReply], liveNodes: [],
      pagedEdges: [], replySummaries: sums, channel: 'main', storeId: 'default', viewer: 'alice', resyncGen: 0,
    }), null);
    assert.equal(buildFeedThreadSeed({
      id: 'p-2', messagesById: graph.messagesById, pagedNodes: page.items, liveNodes: [],
      pagedEdges: [], replySummaries: sums, channel: 'main', storeId: 'default', viewer: 'alice', resyncGen: 0, blocked: true,
    }), null);
    ac.abort();
  });

  it('fences bus seed lookup by store/viewer, bounds LRU, clears on wipe, and unbinds on abort', () => {
    const bus = {};
    const ac = new AbortController();
    const rc = mkReadCache();
    bindBusReadCache(bus, rc, ac.signal);
    assert.equal(getBusReadCache(bus), rc);

    const pkA = resolveFeedSeedPartKey('default', 'alice');
    const pkB = resolveFeedSeedPartKey('store-b', 'alice');
    const pkBob = resolveFeedSeedPartKey('default', 'bob');
    const mkSeed = (id: string, partKey = pkA, storeId = 'default'): FeedThreadSeed => ({
      node: mkNode(id),
      edges: [],
      channel: 'main',
      replyCount: 0,
      hasReplySummaries: true,
      bodyTruncated: false,
      storeId,
      partKey,
      resyncGen: 0,
      domain: 'feed:main',
      domainRev: 7,
      storeUid: 'uid_abc12345',
    });

    registerFeedSeedSource(bus, (id) => (id === 'src-1' ? mkSeed('src-1') : null), ac.signal);
    assert.equal(lookupFeedThreadSeed(bus, 'src-1', pkA)?.node.id, 'src-1');
    assert.equal(lookupFeedThreadSeed(bus, 'src-1', pkB), null);
    assert.equal(lookupFeedThreadSeed(bus, 'src-1', pkBob), null);

    // Snapshot into LRU survives source abort, and evicts oldest past SWARM_DETAIL_LRU_MAX.
    assert.equal(recordFeedThreadSeed(bus, 'src-1')?.node.id, 'src-1');
    ac.abort();
    assert.equal(getBusReadCache(bus), null);
    assert.equal(lookupFeedThreadSeed(bus, 'src-1', pkA)?.node.id, 'src-1');
    for (let i = 0; i < SWARM_DETAIL_LRU_MAX; i++) recordFeedThreadSeed(bus, mkSeed(`ev-${i}`));
    assert.equal(lookupFeedThreadSeed(bus, 'src-1', pkA), null);
    assert.equal(lookupFeedThreadSeed(bus, `ev-${SWARM_DETAIL_LRU_MAX - 1}`, pkA)?.node.id, `ev-${SWARM_DETAIL_LRU_MAX - 1}`);

    clearHydratedThreads(bus);
    assert.equal(lookupFeedThreadSeed(bus, `ev-${SWARM_DETAIL_LRU_MAX - 1}`, pkA), null);
  });

  it('gates isFeedThreadSeedFresh strictly on confirmed SSE domain_rev and thread_rev', () => {
    const base: FeedThreadSeed = {
      node: mkNode('m-0'),
      edges: [],
      channel: 'main',
      replyCount: 0,
      hasReplySummaries: true,
      bodyTruncated: false,
      storeId: 'default',
      partKey: resolveFeedSeedPartKey('default', 'alice'),
      resyncGen: 1,
      domain: 'feed:main',
      domainRev: 7,
      storeUid: 'uid_abc12345',
    };
    const okOpts = { storeId: 'default', syncPhase: 'live', resyncGen: 1, storeUid: 'uid_abc12345' };
    const freshRc = mkReadCache({ revs: { 'feed:main': 7 }, revConfirmed: true, sseConnected: true });

    assert.equal(isFeedThreadSeedFresh(base, freshRc, okOpts), true);
    assert.equal(
      isFeedThreadSeedFresh({ ...base, threadRev: 2 }, mkReadCache({ revs: { 'feed:main': 7, 'thread:m-0': 2 } }), okOpts),
      true,
    );

    // Every single staleness / unconfirmed / mismatch condition must fail closed.
    assert.equal(isFeedThreadSeedFresh(base, null, okOpts), false);
    assert.equal(isFeedThreadSeedFresh(base, mkReadCache({ revs: { 'feed:main': 7 }, revConfirmed: false }), okOpts), false);
    assert.equal(isFeedThreadSeedFresh(base, mkReadCache({ revs: { 'feed:main': 7 }, sseConnected: false }), okOpts), false);
    assert.equal(isFeedThreadSeedFresh(base, mkReadCache({ revs: { 'feed:main': 8 } }), okOpts), false);
    assert.equal(isFeedThreadSeedFresh(base, mkReadCache({ revs: { 'feed:main': 7, 'thread:m-0': 1 } }), okOpts), false);
    assert.equal(isFeedThreadSeedFresh(base, freshRc, { ...okOpts, syncPhase: 'offline' }), false);
    assert.equal(isFeedThreadSeedFresh(base, freshRc, { ...okOpts, resyncGen: 2 }), false);
    assert.equal(isFeedThreadSeedFresh(base, freshRc, { ...okOpts, storeId: 'store-b' }), false);
    assert.equal(isFeedThreadSeedFresh(base, freshRc, { ...okOpts, storeUid: 'uid_other' }), false);
    assert.equal(isFeedThreadSeedFresh(base, freshRc, { ...okOpts, hasCommittedReplies: true }), false);
    assert.equal(isFeedThreadSeedFresh(base, freshRc, { ...okOpts, bodyTruncated: true }), false);
    assert.equal(isFeedThreadSeedFresh({ ...base, replyCount: 1 }, freshRc, okOpts), false);
    assert.equal(isFeedThreadSeedFresh({ ...base, hasReplySummaries: false }, freshRc, okOpts), false);
    assert.equal(isFeedThreadSeedFresh({ ...base, bodyTruncated: true }, freshRc, okOpts), false);
    assert.equal(isFeedThreadSeedFresh({ ...base, node: mkNode('m-0', { deleted: true }) }, freshRc, okOpts), false);
    assert.equal(isFeedThreadSeedFresh({ ...base, node: mkNode('m-0', { tags: ['message', 'branch'] }) }, freshRc, okOpts), false);
    assert.equal(isFeedThreadSeedFresh({ ...base, domainRev: -1 }, freshRc, okOpts), false);

    // Work-linked roots must fail closed so thread_origins quietly background-revalidates.
    for (const tag of ['task', 'goal']) {
      assert.equal(isFeedThreadSeedFresh({ ...base, node: mkNode('m-0', { tags: ['message', tag] }) }, freshRc, okOpts), false);
    }
    for (const key of ['node_id', 'nodeId', 'task_id', 'taskId', 'goal_id', 'goalId', 'about']) {
      assert.equal(
        isFeedThreadSeedFresh({ ...base, node: mkNode('m-0', { body: { text: 'hi', [key]: 'node:task-1' } }) }, freshRc, okOpts),
        false,
        `expected ${key} work ref to trigger background thread_origins revalidation`,
      );
      assert.equal(
        isFeedThreadSeedFresh({ ...base, node: mkNode('m-0', { body: { text: 'hi', [key]: ' node:m-0 ' } }) }, freshRc, okOpts),
        true,
      );
      assert.equal(
        isFeedThreadSeedFresh({ ...base, node: mkNode('m-0', { body: { text: 'hi', [key]: '  ' } }) }, freshRc, okOpts),
        true,
      );
    }

    // When feedUrl is set and rc.peek exists, require a fresh matching L1 entry (with 12-char prefix storeUid parity).
    const feedUrl = '/api/feed?channel=main&limit=75';
    const fullUid = 'uid_abc12345_full_store_uid';
    const withUrl: FeedThreadSeed = { ...base, feedUrl };
    const mkPeekRc = (peek?: SwarmReadCachePeek) =>
      mkReadCache({ revs: { 'feed:main': 7 }, ...(peek ? { peeks: { [feedUrl]: peek } } : {}) });
    const okPeek: SwarmReadCachePeek = { data: {}, fresh: true, domain: 'feed:main', domainRev: 7, storeUid: fullUid };
    assert.equal(isFeedThreadSeedFresh(withUrl, mkPeekRc(okPeek), okOpts), true);
    assert.equal(
      isFeedThreadSeedFresh({ ...withUrl, storeUid: fullUid }, mkPeekRc({ ...okPeek, storeUid: 'uid_abc12345' }), { ...okOpts, storeUid: fullUid }),
      true,
    );
    assert.equal(isFeedThreadSeedFresh(withUrl, mkPeekRc(), okOpts), false);
    assert.equal(isFeedThreadSeedFresh(withUrl, mkPeekRc({ ...okPeek, fresh: false }), okOpts), false);
    assert.equal(isFeedThreadSeedFresh(withUrl, mkPeekRc({ ...okPeek, domain: 'feed:ops' }), okOpts), false);
    assert.equal(isFeedThreadSeedFresh(withUrl, mkPeekRc({ ...okPeek, domainRev: 6 }), okOpts), false);
    assert.equal(isFeedThreadSeedFresh(withUrl, mkPeekRc({ ...okPeek, storeUid: '' }), okOpts), false);
    assert.equal(isFeedThreadSeedFresh(withUrl, mkPeekRc({ ...okPeek, storeUid: 'uid_other999_full' }), okOpts), false);
    assert.equal(
      isFeedThreadSeedFresh({ ...withUrl, storeUid: fullUid }, mkPeekRc({ ...okPeek, storeUid: 'uid_abc12345_different_full' }), { ...okOpts, storeUid: fullUid }),
      false,
    );
  });

  it('honors real ReadCache unconfirmed-domain, reconnect, mutation-dirty, and boot active_seed fences', async () => {
    const ac = new AbortController();
    const fullUid = 'uid_boot1234_full_store_99';
    const shortUid = 'uid_boot1234';
    const mainUrl = '/api/feed?channel=main&limit=75';
    const opsUrl = '/api/feed?channel=ops&limit=75';
    const mainFeed = {
      ok: true, channel: 'main', posts: [mkRawPost('r-1')], edges: [],
      reply_summaries: {}, has_more: false, next_cursor: null,
    };
    const opsFeed = {
      ok: true, channel: 'ops', posts: [mkRawPost('o-1', { tags: ['message', 'channel:ops'] })], edges: [],
      reply_summaries: {}, has_more: false, next_cursor: null,
    };
    let releaseReply: (() => void) | null = null;
    let omitMainEtag = false;
    let bootSeq = 10;
    const jRes = (body: unknown, headers: Record<string, string> = {}) =>
      new Response(JSON.stringify(body), { status: 200, headers: { 'content-type': 'application/json', ...headers } });
    const rc = createReadCache({
      baseOrigin: 'http://localhost',
      defaultStoreId: 'default',
      signal: ac.signal,
      transport: async (url, init) => {
        const u = new URL(url, 'http://localhost');
        if (u.pathname === '/api/boot') {
          const view = u.searchParams.get('view') ?? 'chat';
          const ch = u.searchParams.get('channel') ?? 'main';
          return jRes({
            as_of_seq: bootSeq,
            store_uid: fullUid,
            schema_version: 1,
            domain_revs: { channels: 0, plugins: 0, [`feed:${ch}`]: 0 },
            viewer_revs: { channels: 0, [`feed:${ch}`]: 0 },
            chrome_summary: {},
            active_seed: view === 'chat' ? { view: 'chat', channel: ch, channels: [], feed: mainFeed } : null,
          });
        }
        if (u.pathname === '/api/feed' && u.searchParams.get('channel') === 'ops') {
          return jRes(opsFeed, { etag: `W/"feed:ops:${shortUid}:0123456789abcdef:0:0:aaaaaaaaaaaaaaaa"` });
        }
        if (u.pathname === '/api/feed' && u.searchParams.get('channel') === 'main') {
          return jRes(mainFeed, omitMainEtag ? {} : { etag: `W/"feed:main:${shortUid}:0123456789abcdef:0:0:bbbbbbbbbbbbbbbb"` });
        }
        if (u.pathname === '/api/nodes/m-1/reply' && init?.method === 'POST') {
          await new Promise<void>((r) => { releaseReply = r; });
          return jRes({ ok: true });
        }
        return new Response('not found', { status: 404 });
      },
    });
    const api = createHttpHistoryApi({
      cache: null,
      getReadCache: () => rc,
      fetchFn: (input, init) => rc.request(String(input), init),
    });
    const seedOf = (id: string, channel: string, items: readonly NodeRecord[]) => {
      const g = projectStoreGraph(items, [], { selfId: 'alice' });
      const s = buildFeedThreadSeed({
        id, messagesById: g.messagesById, pagedNodes: items, liveNodes: [], pagedEdges: [],
        replySummaries: new Map(), channel, storeId: 'default', viewer: 'alice', resyncGen: 0,
      });
      assert.ok(s);
      return s;
    };
    const liveOpts = { storeId: 'default', syncPhase: 'live', resyncGen: 0 };

    // 4. Cold-boot active_seed (etag: '', !has_more): both peekPage and fetchPage stamp from ReadCache L1.
    await rc.fetchBoot({ view: 'chat', channel: 'main' });
    rc.noteSseConnected('default', { headSeq: 10 });
    const bootPeek = rc.peek(mainUrl);
    assert.ok(bootPeek && bootPeek.fresh === true && bootPeek.etag === '');
    const peekedMain = api.peekPage!({ scope: { kind: 'channel', channel: 'main' }, cursor: null, limit: 75 });
    assert.ok(peekedMain);
    const peekedSeed = seedOf('r-1', 'main', peekedMain.page.items);
    assert.equal(peekedSeed.feedUrl, mainUrl);
    assert.equal(peekedSeed.storeUid, fullUid);
    assert.equal(isFeedThreadSeedFresh(peekedSeed, rc, liveOpts), true);
    const fetchedMain = await api.fetchPage({ scope: { kind: 'channel', channel: 'main' }, cursor: null, limit: 75, signal: ac.signal });
    const mainSeed = seedOf('r-1', 'main', fetchedMain.items);
    assert.equal(isFeedThreadSeedFresh(mainSeed, rc, liveOpts), true);

    // Un-ETagged bypassCache response must not inherit a pre-existing L1 boot-seed rev.
    omitMainEtag = true;
    const bypassed = await api.fetchPage({ scope: { kind: 'channel', channel: 'main' }, cursor: null, limit: 75, bypassCache: true, signal: ac.signal });
    assert.equal(readFeedNodeRev(bypassed.items[0]!)?.domain, undefined);
    omitMainEtag = false;

    // 1. Lagged domain_rev resync at domainRev === 0 (core domains only, no feed:*/thread:*).
    rc.applyDomainRevEvent({
      store_id: 'default', store_uid: fullUid, schema_version: 1, as_of_seq: 11,
      resync: true, revs: { channels: 0, plugins: 0 },
    });
    assert.equal(rc.peek(mainUrl)?.fresh, false);
    assert.equal(rc.domainRev('feed:main', 'default'), 0);
    assert.equal(rc.stats('default').revConfirmed, true);
    assert.equal(rc.stats('default').sseConnected, true);
    assert.equal(isFeedThreadSeedFresh(mainSeed, rc, liveOpts), false);

    // 2. Load #ops at domainRev === 0 (12-char ETag storeUid vs full boot store_uid), then disconnect + reconnect on #main.
    const opsPage = await api.fetchPage({ scope: { kind: 'channel', channel: 'ops' }, cursor: null, limit: 75, signal: ac.signal });
    const opsSeed = seedOf('o-1', 'ops', opsPage.items);
    assert.equal(opsSeed.storeUid, shortUid);
    assert.equal(rc.peek(opsUrl)?.storeUid, fullUid);
    assert.equal(isFeedThreadSeedFresh(opsSeed, rc, liveOpts), true);
    rc.noteSseDisconnect('default');
    bootSeq = 12;
    rc.noteSseConnected('default', { headSeq: 12 });
    await rc.handleSseReconnect({ view: 'none', channel: 'main' });
    assert.equal(rc.peek(mainUrl)?.fresh, true);
    assert.equal(rc.peek(opsUrl)?.fresh, false);
    assert.equal(isFeedThreadSeedFresh(mainSeed, rc, liveOpts), true);
    assert.equal(isFeedThreadSeedFresh(opsSeed, rc, liveOpts), false);

    // 3. Mutation-dirty window (in-flight b.mf and post-200 b.dt before SSE domain_rev arrives).
    const replyP = rc.request('/api/nodes/m-1/reply', { method: 'POST', body: '{}' });
    assert.equal(rc.peek(mainUrl)?.fresh, false);
    assert.equal(isFeedThreadSeedFresh(mainSeed, rc, liveOpts), false);
    assert.ok(releaseReply);
    releaseReply();
    await replyP;
    assert.equal(rc.peek(mainUrl)?.fresh, false);
    assert.equal(isFeedThreadSeedFresh(mainSeed, rc, liveOpts), false);

    // Also verify re-peeking a cached L1 payload does not overwrite its captured threadRev after thread:r-1 bumps.
    rc.applyDomainRevEvent({
      store_id: 'default', store_uid: fullUid, schema_version: 1, as_of_seq: 13,
      resync: true, revs: { channels: 0, plugins: 0, 'feed:main': 0, 'thread:r-1': 1 },
    });
    assert.equal(rc.peek(mainUrl)?.fresh, true);
    const repeeked = api.peekPage!({ scope: { kind: 'channel', channel: 'main' }, cursor: null, limit: 75 });
    assert.ok(repeeked);
    assert.equal(isFeedThreadSeedFresh(seedOf('r-1', 'main', repeeked.page.items), rc, liveOpts), false);
    ac.abort();
  });

  it('prefers fresh ReadCache L1 thread snapshot (0 network fetch), revalidates stale L1, and validates fetchNodeBody', async () => {
    const ac = new AbortController();
    const freshPayload = {
      channel: 'main',
      thread_root_id: 'th-fresh',
      root: mkRawPost('th-fresh'),
      replies: [mkRawPost('th-fresh-r1', { body: { author: 'lead', text: 'fresh reply', thread_id: 'th-fresh', created_at: 1_700_000_001_000 } })],
      edges: [],
      has_more: false,
      next_cursor: null,
    };
    const olderOfflinePayload = {
      channel: 'main',
      thread_root_id: 'th-fresh',
      root: mkRawPost('th-fresh'),
      replies: [],
      edges: [],
      has_more: false,
      next_cursor: null,
    };
    const stalePayload = {
      channel: 'main',
      thread_root_id: 'th-stale',
      root: mkRawPost('th-stale'),
      replies: [],
      edges: [],
      has_more: false,
      next_cursor: null,
    };
    const offlineCache: SwarmOfflineCacheLike = {
      storeId: 'default',
      peekPage: (key: string) => (key.includes('th-fresh') ? { payload: olderOfflinePayload, stale: false, fetchedAt: 1 } : null),
      getPage: async () => null,
      putPage: async () => {},
    } as unknown as SwarmOfflineCacheLike;

    let freshPeeks = 0;
    const rc: SwarmReadCacheLike = {
      peek: (url) => {
        if (url.includes('thread_root_id=th-fresh')) {
          freshPeeks++;
          return { data: freshPayload, fresh: true, etag: 'W/"thread:th-fresh:u:v:5:0:q"' };
        }
        if (url.includes('thread_root_id=th-stale')) return { data: stalePayload, fresh: false, etag: 'W/"thread:th-stale:u:v:1:0:q"' };
        return null;
      },
      domainRev: () => 5,
      stats: () => ({ revConfirmed: true, sseConnected: true }),
    };

    const calls: string[] = [];
    const api = createHttpHistoryApi({
      cache: offlineCache,
      getReadCache: () => rc,
      fetchFn: async (input) => {
        const u = new URL(String(input), 'http://localhost');
        calls.push(u.pathname + u.search);
        if (u.pathname === '/api/feed' && u.searchParams.get('thread_root_id') === 'th-stale') {
          return new Response(JSON.stringify({
            ...stalePayload,
            replies: [mkRawPost('th-stale-r1', { body: { author: 'lead', text: 'reval reply', thread_id: 'th-stale', created_at: 1_700_000_002_000 } })],
          }), { status: 200, headers: { 'content-type': 'application/json' } });
        }
        if (u.pathname === '/api/nodes/ok-1/body') {
          return new Response(JSON.stringify({ ok: true, id: 'ok-1', version: 2, updated_at: 42, body_truncated: false, body: { text: 'complete' } }), { status: 200 });
        }
        if (u.pathname === '/api/nodes/still-trunc/body') {
          return new Response(JSON.stringify({ ok: true, id: 'still-trunc', version: 1, updated_at: 1, body_truncated: true, body: { text: 'cut' } }), { status: 200 });
        }
        if (u.pathname === '/api/nodes/wrong-id/body') {
          return new Response(JSON.stringify({ ok: true, id: 'other', version: 1, updated_at: 1, body_truncated: false, body: { text: 'nope' } }), { status: 200 });
        }
        return new Response('not found', { status: 404 });
      },
    });

    const pager = createHistoryPager({ api, cache: offlineCache, getReadCache: () => rc, isOnline: () => true, signal: ac.signal });
    pager.setScope({ kind: 'thread', threadRootId: 'th-fresh' });
    assert.equal(freshPeeks, 1, 'warm thread open must reuse seedWarm peek hit without double-parsing');
    assert.deepEqual(pager.state.peek().nodes.map((n) => n.id).sort(), ['th-fresh', 'th-fresh-r1']);
    await flushTicks();
    assert.deepEqual(calls, [], 'fresh ReadCache L1 thread snapshot must skip network revalidation');

    pager.setScope({ kind: 'thread', threadRootId: 'th-stale' });
    assert.deepEqual(pager.state.peek().nodes.map((n) => n.id), ['th-stale']);
    await flushTicks();
    assert.equal(calls.filter((c) => c.includes('thread_root_id=th-stale')).length, 1);
    assert.deepEqual(pager.state.peek().nodes.map((n) => n.id).sort(), ['th-stale', 'th-stale-r1']);

    assert.deepEqual(
      await api.fetchNodeBody!({ id: 'ok-1', storeId: 's2', signal: ac.signal }),
      { id: 'ok-1', version: 2, updatedAt: 42, body: { text: 'complete' } },
    );
    assert.ok(calls.includes('/api/nodes/ok-1/body?store_id=s2'));
    assert.deepEqual(
      await api.fetchNodeBody!({ id: 'ok-1', storeId: 'default', signal: ac.signal }),
      { id: 'ok-1', version: 2, updatedAt: 42, body: { text: 'complete' } },
    );
    assert.ok(calls.includes('/api/nodes/ok-1/body'), 'default storeId must omit ?store_id=default');
    assert.equal(calls.includes('/api/nodes/ok-1/body?store_id=default'), false);
    assert.equal(await api.fetchNodeBody!({ id: 'still-trunc', signal: ac.signal }), null);
    assert.equal(await api.fetchNodeBody!({ id: 'wrong-id', signal: ac.signal }), null);
    assert.equal(await api.fetchNodeBody!({ id: 'missing', signal: ac.signal }), null);
    ac.abort();
  });

  it('stops offlineUncached/TypeError/AbortError backfill hangs during restart and retries once on reconnect (task-6973)', async () => {
    const ac = new AbortController();
    const { effect, signal } = await import('../../../../clients/web/core/reactive.ts');

    // 1. resolveFeedHydration probes cache once while reconnecting, then pauses (still hydrating)
    //    until syncPhase returns to 'live'.
    const baseHyd = {
      snap: null,
      syncPhase: 'reconnecting',
      completeness: 'complete',
      channelResolving: false,
      hasFilter: false,
      freshChannel: true,
      totalCount: 0,
      channelCount: 0,
      rowCount: 0,
      hasRenderedRows: false,
      queryHasMore: true,
      queryNextCursor: null,
      hasCache: true,
    };
    const firstProbe = resolveFeedHydration(baseHyd);
    assert.equal(firstProbe.wantBackfill, true);
    assert.equal(firstProbe.isHydrating, true);
    const uncachedSnap = {
      scopeKey: 'ch:\0main',
      nodes: [],
      edges: [],
      replySummaries: new Map(),
      cursor: null,
      hasMore: null,
      fetched: false,
      loading: false,
      error: false,
      notFound: false,
      offlineUncached: true,
    };
    const paused = resolveFeedHydration({ ...baseHyd, snap: uncachedSnap });
    assert.equal(paused.wantBackfill, false, 'reconnecting after offlineUncached must not re-schedule backfill');
    assert.equal(paused.isHydrating, true, 'reconnecting uncached feed must stay hydrating instead of flashing empty');
    assert.equal(paused.isEmpty, false);
    const resumed = resolveFeedHydration({ ...baseHyd, syncPhase: 'live', snap: uncachedSnap });
    assert.equal(resumed.wantBackfill, true, 'returning to live must resume backfill');

    // 2. Pager with offline cache while isOnline() === false probes cache once even if a reactive
    //    caller invokes scheduleHistoryBackfill(..., offline=false) (no infinite spin loop).
    const phase = signal<'reconnecting' | 'live'>('reconnecting');
    let getPageCalls = 0;
    let netCalls = 0;
    let nextMode: 'ok' | 'typeerror' | '502' | 'abort' = 'ok';
    const cache: SwarmOfflineCacheLike = {
      storeId: 'default',
      peekPage: () => null,
      getPage: async () => { getPageCalls++; return null; },
      putPage: async () => {},
    } as unknown as SwarmOfflineCacheLike;
    const isOnline = (): boolean => phase.peek() === 'live';
    const api = createHttpHistoryApi({
      cache,
      isOnline,
      fetchFn: async (input) => {
        netCalls++;
        if (nextMode === 'typeerror') throw new TypeError('Failed to fetch');
        if (nextMode === '502') return new Response('bad gateway', { status: 502 });
        if (nextMode === 'abort') throw Object.assign(new Error('external abort'), { name: 'AbortError' });
        const u = new URL(String(input), 'http://127.0.0.1');
        const tid = u.searchParams.get('thread_root_id') ?? 'th-1';
        return new Response(JSON.stringify({
          ok: true,
          channel: 'main',
          thread_root_id: tid,
          root: mkRawPost(tid),
          replies: [mkRawPost(`${tid}-r1`)],
          edges: [{ src: `${tid}-r1`, kind: 'replies_to', dst: `node:${tid}`, created_at: 2 }],
          has_more: false,
          next_cursor: null,
        }), { status: 200, headers: { 'content-type': 'application/json' } });
      },
    });
    const pager = createHistoryPager({ api, cache, isOnline, signal: ac.signal });
    const scope = { kind: 'thread' as const, threadRootId: 'th-reconn' };
    pager.setScope(scope);
    let effectRuns = 0;
    const stop = effect(() => {
      const st = pager.state.value;
      const ph = phase.value;
      if (++effectRuns > 20 || (st.fetched && ph === 'live')) return;
      scheduleHistoryBackfill(pager, scope, false, ac.signal);
    }, { signal: ac.signal });
    await flushTicks(30);
    assert.equal(pager.state.peek().offlineUncached, true);
    assert.equal(pager.state.peek().loading, false);
    assert.equal(netCalls, 0);
    assert.ok(effectRuns <= 4, `expected no reactive spin loop while reconnecting, got ${effectRuns} runs`);
    const probesAfterFirst = getPageCalls;
    assert.equal(await pager.loadMore(), false);
    assert.equal(getPageCalls, probesAfterFirst, 'repeat loadMore while !isOnline and offlineUncached must not re-probe cache');
    stop();

    // Flipping back to live lets loadMore fetch cleanly.
    phase.value = 'live';
    assert.equal(await pager.loadMore(), true);
    assert.equal(pager.state.peek().fetched, true);
    assert.equal(netCalls, 1);

    // 3. TypeError while isOnline() === true records error: true (not offlineUncached) and retries via revalidate().
    nextMode = 'typeerror';
    pager.setScope({ kind: 'thread', threadRootId: 'th-neterr' });
    assert.equal(await pager.loadMore(), false);
    assert.equal(pager.state.peek().loading, false);
    assert.equal(pager.state.peek().error, true, 'TypeError while live must set error: true to avoid spin loop');
    assert.equal(pager.state.peek().offlineUncached, false);
    nextMode = 'ok';
    assert.equal(await pager.revalidate(), true, 'revalidate() on reconnect must retry failed initial load');
    assert.equal(pager.state.peek().fetched, true);
    assert.equal(pager.state.peek().error, false);

    // 4. HTTP 502 during restart sets error: true and retries once on revalidate() (even without force).
    nextMode = '502';
    pager.setScope({ kind: 'thread', threadRootId: 'th-502' });
    await assert.rejects(pager.loadMore(), /502/);
    assert.equal(pager.state.peek().fetched, false);
    assert.equal(pager.state.peek().error, true);
    phase.value = 'reconnecting';
    assert.equal(await pager.revalidate(), false, 'must not retry while still !isOnline');
    phase.value = 'live';
    nextMode = 'ok';
    assert.equal(await pager.revalidate(), true);
    assert.equal(pager.state.peek().fetched, true);
    assert.deepEqual(pager.state.peek().nodes.map((n) => n.id).sort(), ['th-502', 'th-502-r1']);

    // 5. External AbortError (scope/pager not aborted) clears loading: true -> error: true and recovers on revalidate().
    nextMode = 'abort';
    pager.setScope({ kind: 'thread', threadRootId: 'th-abort' });
    assert.equal(await pager.loadMore(), false);
    assert.equal(pager.state.peek().loading, false, 'external AbortError must not leave loading stuck true');
    assert.equal(pager.state.peek().error, true);
    nextMode = 'ok';
    assert.equal(await pager.revalidate({ force: true }), true);
    assert.equal(pager.state.peek().fetched, true);

    ac.abort();
  });

  it('renders 25-post has_more /api/boot feed seed on frame 0 and paginates older posts with zero gaps or duplicates', async () => {
    const ac = new AbortController();
    const uid = 'uid_bootpage_full_store_01';
    const shortUid = 'uid_bootpage';
    const all = Array.from({ length: 120 }, (_, i) => {
      const n = i + 1;
      const id = `msg-${String(n).padStart(3, '0')}`;
      return mkRawPost(id, { created_at: n * 1000, updated_at: n * 1000, body: { author: 'alice', text: `post ${n}` } });
    });
    const calls: string[] = [];
    const jRes = (body: unknown, headers: Record<string, string> = {}) =>
      new Response(JSON.stringify(body), { status: 200, headers: { 'content-type': 'application/json', ...headers } });
    const rc = createReadCache({
      baseOrigin: 'http://localhost',
      defaultStoreId: 'default',
      signal: ac.signal,
      transport: async (url) => {
        calls.push(url);
        const u = new URL(url, 'http://localhost');
        if (u.pathname === '/api/boot') {
          const seed = all.slice(95); // newest 25: msg-096..msg-120
          return jRes({
            as_of_seq: 120,
            store_uid: uid,
            schema_version: 1,
            domain_revs: { channels: 1, plugins: 0, 'feed:main': 1 },
            viewer_revs: {},
            chrome_summary: {},
            active_seed: {
              view: 'chat',
              channel: 'main',
              channels: [{ id: 'main' }],
              feed: {
                ok: true, channel: 'main', posts: seed, edges: [], reply_summaries: {},
                has_more: true, next_cursor: { before_ts: 96_000, before_id: 'msg-096' },
              },
            },
          });
        }
        if (u.pathname === '/api/feed') {
          const bts = Number(u.searchParams.get('before_ts') ?? Infinity);
          const bid = u.searchParams.get('before_id') ?? '';
          const lim = Number(u.searchParams.get('limit') ?? 75);
          const older = all.filter((p) => (p.created_at as number) < bts || (p.created_at === bts && (p.id as string) < bid));
          const slice = older.slice(Math.max(0, older.length - lim));
          const hasMore = older.length > slice.length;
          return jRes(
            {
              ok: true, channel: 'main', posts: slice, edges: [], reply_summaries: {},
              has_more: hasMore,
              next_cursor: hasMore && slice[0] ? { before_ts: slice[0].created_at, before_id: slice[0].id } : null,
            },
            { etag: `W/"feed:main:${shortUid}:0123456789abcdef:1:0:aaaaaaaaaaaaaaaa"` },
          );
        }
        return new Response('not found', { status: 404 });
      },
    });
    rc.noteSseConnected();
    await rc.fetchBoot({ view: 'chat', channel: 'main' });
    calls.length = 0;

    const api = createHttpHistoryApi({
      cache: null,
      getReadCache: () => rc,
      fetchFn: (input, init) => rc.request(String(input), init),
    });
    const pager = createHistoryPager({ api, signal: ac.signal });
    pager.setScope({ kind: 'channel', channel: 'main' });
    // Frame 0: 25-post boot seed is synchronously visible with exact hasMore + cursor and 0 /api/feed RTTs.
    assert.equal(pager.state.peek().nodes.length, 25);
    assert.equal(pager.state.peek().hasMore, true);
    assert.deepEqual(pager.state.peek().cursor, { beforeTs: 96_000, beforeId: 'msg-096' });
    await flushTicks();
    assert.deepEqual(calls, [], 'frame-0 25-post boot seed must not trigger a serial /api/feed?limit=75 RTT');

    // Scroll up twice (75 + 20) -> all 120 posts with 0 duplicates and 0 missing gap.
    assert.equal(await pager.loadMore(), true);
    assert.equal(pager.state.peek().nodes.length, 100);
    assert.equal(pager.state.peek().hasMore, true);
    assert.deepEqual(pager.state.peek().cursor, { beforeTs: 21_000, beforeId: 'msg-021' });
    assert.equal(await pager.loadMore(), true);
    assert.equal(pager.state.peek().hasMore, false);
    const ids = pager.state.peek().nodes.map((n) => n.id).sort();
    assert.equal(ids.length, 120);
    assert.equal(new Set(ids).size, 120);
    assert.deepEqual(ids, all.map((p) => p.id));
    assert.deepEqual(calls, [
      '/api/feed?before_id=msg-096&before_ts=96000&channel=main&limit=75',
      '/api/feed?before_id=msg-021&before_ts=21000&channel=main&limit=75',
    ]);
    ac.abort();
  });
});
