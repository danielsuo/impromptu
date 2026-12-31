// Failing-first unit regression tests for task-497:
// instant 0 ms pending message appearance on Enter & zero post-send/ack disappearance gaps.

import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const SWARM_UI_ROOT = resolve(HERE, '..');
const REPO_ROOT = resolve(SWARM_UI_ROOT, '../../..');
const UI_ROOT = resolve(REPO_ROOT, 'clients', 'web');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '.ts');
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

if (typeof globalThis.HTMLElement === 'undefined') {
  Object.assign(globalThis, { HTMLElement: class {} });
}

import type { InboundSyncEvent, NodeRecord, OutboxEntry, TransportCommitResult } from '../../../../clients/web/core/state.ts';
const { signal } = await import('../../../../clients/web/core/reactive.ts');
const { createState } = await import('../../../../clients/web/core/state.ts');
const { createMemoryTransport } = await import('../../../../clients/web/core/transports/memory.ts');
const busMod = await import('../bus.ts');
const graphMod = await import('../graph.ts');
const historyMod = await import('../history.ts');
const searchTagsMod = await import('../search_tags.ts');

describe('task-497: Swarm instant 0ms send & zero post-ack disappearance gaps', () => {
  it('keeps acked message rendered when HTTP 200 retires outbox before SSE delta or across SSE resync, and cleans up on confirm/delete/reset', async () => {
    const ac = new AbortController();
    const doc = { defaultView: null } as unknown as Document;
    const bus = busMod.acquireSwarmBus(doc, ac.signal);

    // Wire a live stream whose SSE delta is deliberately held back until after commit ack + seq advance.
    let emitDelta: ((ev: InboundSyncEvent) => void) | null = null;
    busMod.attachSwarmLiveStream(
      bus,
      ((fn: (ev: InboundSyncEvent) => void) => {
        emitDelta = fn;
        return () => { emitDelta = null; };
      }) as never,
      ac.signal,
    );

    const baseTransport = createMemoryTransport({ storeId: 'default' });
    // Intercept subscribe so we can stall the message's SSE delta while still letting commit ack succeed.
    let stateListener: ((ev: InboundSyncEvent) => void) | null = null;
    let ackSeqToReturn = 11;
    let nextTx = 0;
    const customTransport = {
      ...baseTransport,
      connect(cursor: Parameters<typeof baseTransport.connect>[0], onEvent: (ev: InboundSyncEvent) => void, sig: AbortSignal) {
        stateListener = onEvent;
        queueMicrotask(() => {
          if (sig.aborted) return;
          onEvent({ kind: 'hello', storeId: 'default', storeUid: 'uid-default', schemaVersion: 1, headSeq: 10, eventsFloorSeq: 0, uiVersion: 'test-v1' });
          onEvent({ kind: 'status', state: 'live' });
        });
        baseTransport.connect(cursor, () => {}, sig);
      },
      async commit(req: Parameters<typeof baseTransport.commit>[0], sig: AbortSignal): Promise<TransportCommitResult> {
        const res = await baseTransport.commit(req, sig);
        if (!res.ok) return res;
        return { ...res, headSeq: ackSeqToReturn };
      },
    };
    const state = createState({
      transport: customTransport,
      storeId: 'default',
      storage: null,
      channelFactory: null,
      url: null,
      retryBaseMs: 5,
    });
    await state.ready;

    // Track every reactive projection snapshot across the entire send -> ack -> resync -> confirm lifecycle.
    const counts: number[] = [];
    const projectNow = (pagedNodes: readonly NodeRecord[] = []) => {
      const merged = historyMod.mergeHistoryNodes(pagedNodes, bus.liveMessages.value.items);
      const ob = busMod.collectOutboxEntries(state, bus);
      return graphMod.projectStoreGraph(merged, bus.liveEdges.value, { outbox: ob, selfId: 'alice' });
    };

    const sendPromise = busMod.enqueueSwarmMessage(state, bus, {
      id: 'msg-gap-1',
      clientOpId: 'op-gap-1',
      text: 'Must never vanish after ack',
      author: 'human:alice',
      createdAt: 10_000,
    });

    // Synchronous frame 0 (before any await): message is immediately present with pending=true.
    const g0 = projectNow();
    assert.equal(g0.omniMessages.length, 1, 'frame-0 pending message must be projected synchronously');
    assert.equal(g0.omniMessages[0]!.pending, true);
    counts.push(g0.omniMessages.length);

    await sendPromise;
    // Wait for outbox commit to reach acked, then advance state.lastSeq via an unrelated SSE event
    // (e.g. heartbeat / bodyOmitted hydration still in flight) so state.outbox retires the slot
    // BEFORE bus.liveMessages receives the message's put_node!
    for (let i = 0; i < 40 && state.outbox.peek().some((e) => e.status !== 'acked'); i++) {
      await new Promise((r) => setTimeout(r, 5));
    }
    stateListener!({ kind: 'delta', storeId: 'default', txSeq: ++nextTx, lastSeq: ackSeqToReturn, ops: [] });
    for (let i = 0; i < 40 && state.outbox.peek().length > 0; i++) {
      await new Promise((r) => setTimeout(r, 5));
    }
    assert.equal(state.outbox.peek().length, 0, 'state.outbox retired the acked op because lastSeq >= ackSeq');
    assert.equal(bus.liveMessages.peek().items.length, 0, 'SSE delta has NOT arrived yet');

    // CRITICAL: message MUST still be rendered with 0 disappearance gap even though state.outbox is empty and SSE lagged!
    const gAfterAck = projectNow();
    assert.equal(gAfterAck.omniMessages.length, 1, 'message must NOT vanish after ack before SSE delta');
    assert.equal(gAfterAck.omniMessages[0]!.id, 'msg-gap-1');
    assert.equal(gAfterAck.omniMessages[0]!.status, 'sent');
    assert.equal(gAfterAck.omniMessages[0]!.pending, false);

    // Stale pre-send /api/feed response (only older message, missing msg-gap-1) must NOT drop msg-gap-1.
    const olderNode: NodeRecord = {
      id: 'msg-older-0',
      version: 1,
      updated_at: 5_000,
      owner: 'human:alice',
      deleted: false,
      tags: ['message'],
      body: { body: 'Older history', author: 'human:alice', created_at: 5_000, seq: 1 },
    };
    const gStaleFeed = projectNow([olderNode]);
    assert.deepEqual(
      gStaleFeed.omniMessages.map((m) => m.id),
      ['msg-older-0', 'msg-gap-1'],
      'stale pre-send /api/feed must merge older history above acked message without dropping it',
    );

    // SSE gap_exceeded resync clears bus.liveMessages: message must STILL stay rendered (0 gap across reconnect).
    emitDelta!({ kind: 'resync', storeId: 'default', reason: 'gap_exceeded', headSeq: 12 });
    const gResync = projectNow([olderNode]);
    assert.deepEqual(gResync.omniMessages.map((m) => m.id), ['msg-older-0', 'msg-gap-1']);

    // Confirmed SSE delta arrives -> 1:1 reconciliation with 0 duplicates.
    const confirmedNode: NodeRecord = {
      id: 'msg-gap-1',
      version: 1,
      updated_at: 10_050,
      owner: 'human:alice',
      deleted: false,
      tags: ['message'],
      body: { body: 'Must never vanish after ack', author: 'human:alice', created_at: 10_000, client_op_id: 'op-gap-1', seq: 11 },
    };
    emitDelta!({ kind: 'delta', storeId: 'default', txSeq: 11, lastSeq: 11, ops: [{ kind: 'put_node', node: confirmedNode }] });
    const gConfirmed = projectNow([olderNode]);
    assert.deepEqual(gConfirmed.omniMessages.map((m) => m.id), ['msg-older-0', 'msg-gap-1'], '0 duplicates on SSE confirm');

    // Genuine server deletion via SSE delete_node removes the message cleanly with 0 ghost resurrection.
    emitDelta!({ kind: 'delta', storeId: 'default', txSeq: 12, lastSeq: 12, ops: [{ kind: 'delete_node', id: 'msg-gap-1' }] });
    const gDeleted = projectNow([olderNode]);
    assert.deepEqual(gDeleted.omniMessages.map((m) => m.id), ['msg-older-0'], 'server delete must remove acked message cleanly');

    // Store rotation (store_changed resync) wipes retained acked sends with 0 cross-store leakage.
    ackSeqToReturn = 8;
    await busMod.enqueueSwarmMessage(state, bus, {
      id: 'msg-store-a',
      clientOpId: 'op-store-a',
      text: 'Store A only',
      author: 'human:alice',
      createdAt: 20_000,
    });
    for (let i = 0; i < 40 && state.outbox.peek().length > 0; i++) await new Promise((r) => setTimeout(r, 5));
    assert.equal(projectNow().omniMessages.some((m) => m.id === 'msg-store-a'), true);
    emitDelta!({ kind: 'resync', storeId: 'default', storeUid: 'uid-new', reason: 'store_changed', headSeq: 1 });
    assert.equal(projectNow().omniMessages.some((m) => m.id === 'msg-store-a'), false, 'store_changed must wipe acked sends');

    void stateListener;
    ac.abort();
    state.dispose();
  });

  it('mounts pending attachment message synchronously on frame 0 BEFORE async prepare() finishes and rolls back on prepare error', async () => {
    const ac = new AbortController();
    const bus = busMod.acquireSwarmBus({ defaultView: null } as unknown as Document, ac.signal);
    const transport = createMemoryTransport({ storeId: 'default' });
    const state = createState({ transport, storeId: 'default', storage: null, channelFactory: null, url: null });
    await state.ready;

    let resolvePrep!: () => void;
    const prepGate = new Promise<void>((r) => { resolvePrep = r; });
    const blobId = 'a'.repeat(64);
    const att = { blobId, name: 'photo.png', mime: 'image/png', size: 128 };

    const sendP = busMod.enqueueSwarmMessage(state, bus, {
      id: 'msg-att-0',
      clientOpId: 'op-att-0',
      text: 'With image',
      attachments: [att],
      author: 'human:alice',
      createdAt: 30_000,
      prepare: async () => {
        await prepGate;
        // Simulate prepareStagedAttachmentsForSend re-enqueuing blob.upload before durable commit.
        await state.enqueue({
          clientOpId: 'op-blob-up-0',
          door: 'two-way',
          ops: [],
          action: { kind: 'blob.upload', payload: { blobId, filename: 'photo.png', mime: 'image/png', size: 128 } },
          blobRefs: [blobId],
          mergePolicy: 'additive',
          quiet: true,
        });
      },
    });

    // Synchronous frame 0 (while prepare() is still pending!): row + attachment preview are ALREADY visible!
    const ob0 = busMod.collectOutboxEntries(state, bus);
    const g0 = graphMod.projectStoreGraph([], [], { outbox: ob0, selfId: 'alice' });
    assert.equal(g0.omniMessages.length, 1, 'attachment message must render on frame 0 before prepare resolves');
    assert.equal(g0.omniMessages[0]!.pending, true);
    assert.equal(g0.omniMessages[0]!.attachments.length, 1);
    assert.equal(g0.omniMessages[0]!.attachments[0]!.blobId, blobId);

    resolvePrep();
    const entry = await sendP;
    assert.equal(entry.dependsOn.includes('op-blob-up-0'), true, 'durable tx must chain onto blob.upload added during prepare');

    // If prepare throws, optimistic row rolls back cleanly with 0 ghost rows.
    await assert.rejects(
      () => busMod.enqueueSwarmMessage(state, bus, {
        id: 'msg-att-fail',
        clientOpId: 'op-att-fail',
        text: 'Will fail prep',
        attachments: [att],
        prepare: async () => { throw new Error('disk full'); },
      }),
      /disk full/,
    );
    assert.equal(bus.pendingSends.peek().some((p) => p.entry.clientOpId === 'op-att-fail'), false);

    ac.abort();
    state.dispose();
  });

  it('resolveFeedHydration reveals pending local message immediately even while channelResolving or initial /api/feed is loading', () => {
    const snap: historyMod.HistorySnapshot = {
      scopeKey: 'ch:\0ops',
      nodes: [],
      edges: [],
      replySummaries: new Map(),
      cursor: null,
      hasMore: null,
      fetched: false,
      loading: true,
      error: false,
      notFound: false,
    };
    const hyd = historyMod.resolveFeedHydration({
      snap,
      syncPhase: 'live',
      completeness: 'complete',
      channelResolving: true,
      hasFilter: false,
      freshChannel: true,
      totalCount: 1,
      channelCount: 1,
      rowCount: 1,
      hasRenderedRows: false,
      queryHasMore: true,
      queryNextCursor: null,
      hasCache: false,
      hasPendingLocal: true,
    });
    assert.equal(hyd.isHydrating, false, 'channelResolving must not hide a freshly sent local pending message');
    assert.equal(hyd.showLoader, false, 'loader must not obscure local pending message');
    assert.equal(hyd.isEmpty, false);
  });

  it('/btw live ack retains message in bus ackedSends so side-question thread renders immediately before SSE/feed arrive', async () => {
    const ac = new AbortController();
    const bus = busMod.acquireSwarmBus({ defaultView: null } as unknown as Document, ac.signal);
    const transport = createMemoryTransport({ storeId: 'default' });
    const state = createState({ transport, storeId: 'default', storage: null, channelFactory: null, url: null });
    await state.ready;
    const navs: Record<string, unknown>[] = [];
    const client = {
      fetch: async () => new Response(JSON.stringify({
        ok: true,
        branch: {
          id: 'branch-op-btw-0',
          tags: ['branch'],
          node_version: 1,
          owner: 'human:alice',
          updated_ms: 50_000,
          isolated: true,
          side_question: true,
          read_only: true,
          origin_channel: 'main',
          title: 'Quick question',
        },
        message: {
          id: 'msg-btw-srv-1',
          tags: ['message'],
          version: 1,
          owner: 'human:alice',
          updated_at: 50_000,
          body: { body: 'Quick question', author: 'human:alice', thread_id: 'branch-op-btw-0', created_at: 50_000, client_op_id: 'op-btw-0' },
        },
        event: { seq: 77, kind: 'message' },
      }), { status: 201, headers: { 'content-type': 'application/json' } }),
    };

    await searchTagsMod.runBtwCommand(
      { body: 'Quick question', clientOpId: 'op-btw-0', sourceView: 'chat' },
      { clientOpId: 'op-btw-0', signal: ac.signal },
      { state, bus, client: client as never },
      { view: signal('chat'), navigate: (dst) => navs.push(dst), getViewerUserName: () => 'alice' },
      () => ({ registered: [], userChannels: [], visible: [{ id: 'main', label: 'main', description: '', source: 'builtin', order: 0 }] }),
    );

    assert.equal(navs[0]?.['thread'], 'branch-op-btw-0');
    // Before SSE delta or /api/feed resolves, bus.liveMessages is empty: projectStoreGraph with collectOutboxEntries MUST still render the /btw message under branch-op-btw-0!
    const ob = busMod.collectOutboxEntries(state, bus);
    const g = graphMod.projectStoreGraph([], [], { outbox: ob, selfId: 'alice' });
    const replies = g.repliesByRoot.get('branch-op-btw-0') ?? [];
    assert.equal(replies.length, 1, '/btw question must be visible immediately after ack before SSE arrives');
    assert.equal(replies[0]!.body, 'Quick question');

    ac.abort();
    state.dispose();
  });

  it('clears inflight bus.pendingSends and sendCache on purgeAll (E_DISPOSED) and store_changed rotation with 0 acked ghost resurrection on same storeId', async () => {
    const ac = new AbortController();
    const bus = busMod.acquireSwarmBus({ defaultView: null } as unknown as Document, ac.signal);
    let emitDelta: ((ev: InboundSyncEvent) => void) | null = null;
    busMod.attachSwarmLiveStream(
      bus,
      ((fn: (ev: InboundSyncEvent) => void) => {
        emitDelta = fn;
        return () => { emitDelta = null; };
      }) as never,
      ac.signal,
    );

    const baseTransport = createMemoryTransport({ storeId: 'default' });
    let holdCommit!: () => void;
    let commitStarted!: () => void;
    const commitStartedP = new Promise<void>((r) => { commitStarted = r; });
    const commitHoldP = new Promise<void>((r) => { holdCommit = r; });
    const state = createState({
      transport: {
        ...baseTransport,
        async commit(req, sig) {
          commitStarted();
          await commitHoldP;
          return baseTransport.commit(req, sig);
        },
      },
      storeId: 'default',
      storage: null,
      channelFactory: null,
      url: null,
      retryBaseMs: 5,
    });
    await state.ready;

    // 1. Send enters inflight in state.outbox and is observed by collectOutboxEntries (seenInOutbox=true, lastOutboxEntry.status='inflight').
    await busMod.enqueueSwarmMessage(state, bus, {
      id: 'msg-inflight-purge',
      clientOpId: 'op-inflight-purge',
      text: 'Inflight before sign-out',
      author: 'human:alice',
      createdAt: 60_000,
    });
    await commitStartedP;
    for (let i = 0; i < 40 && state.outbox.peek()[0]?.status !== 'inflight'; i++) {
      await new Promise((r) => setTimeout(r, 5));
    }
    assert.equal(state.outbox.peek()[0]?.status, 'inflight');
    assert.equal(busMod.collectOutboxEntries(state, bus).length, 1);

    // Sign-out / purgeAll wipes state.outbox with E_DISPOSED on same storeId='default'.
    await state.purgeAll();
    // Give E_DISPOSED rejection microtask a turn, and verify collectOutboxEntries synthesizes 0 acked ghosts.
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(bus.pendingSends.peek().length, 0, 'E_DISPOSED must roll back bus.pendingSends');
    assert.equal(bus.sendCache.has('op-inflight-purge'), false, 'E_DISPOSED must clear sendCache entry');
    assert.deepEqual(busMod.collectOutboxEntries(state, bus), [], 'purgeAll must not resurrect inflight send as acked ghost');
    holdCommit();
    state.dispose();

    // 2. Same-storeId store_changed rotation clears inflight bus.pendingSends, bus.ackedSends, and bus.sendCache.
    const state2 = createState({
      transport: {
        ...createMemoryTransport({ storeId: 'default' }),
        async commit() { return new Promise<TransportCommitResult>(() => {}); },
      },
      storeId: 'default',
      storage: null,
      channelFactory: null,
      url: null,
      retryBaseMs: 5,
    });
    await state2.ready;
    await busMod.enqueueSwarmMessage(state2, bus, {
      id: 'msg-inflight-rot',
      clientOpId: 'op-inflight-rot',
      text: 'Inflight before store rotation',
      author: 'human:alice',
      createdAt: 61_000,
    });
    for (let i = 0; i < 40 && state2.outbox.peek()[0]?.status !== 'inflight'; i++) {
      await new Promise((r) => setTimeout(r, 5));
    }
    assert.equal(busMod.collectOutboxEntries(state2, bus).length, 1);

    emitDelta!({ kind: 'resync', storeId: 'default', storeUid: 'uid-rotated-same-store', reason: 'store_changed', headSeq: 1 });
    assert.equal(bus.pendingSends.peek().length, 0, 'store_changed must clear bus.pendingSends');
    assert.equal(bus.ackedSends.peek().length, 0, 'store_changed must clear bus.ackedSends');
    assert.equal(bus.sendCache.size, 0, 'store_changed must clear bus.sendCache');

    ac.abort();
    state2.dispose();
  });

  it('does not retain or resurrect an acked send when SSE put_node/delete_node or /api/feed arrives before commit settles', async () => {
    const ac = new AbortController();
    const bus = busMod.acquireSwarmBus({ defaultView: null } as unknown as Document, ac.signal);
    type DeltaListener = Parameters<Parameters<typeof busMod.attachSwarmLiveStream>[1]>[0];
    let emitDelta: DeltaListener | null = null;
    busMod.attachSwarmLiveStream(
      bus,
      (fn) => {
        emitDelta = fn;
        return () => { emitDelta = null; };
      },
      ac.signal,
    );

    const baseTransport = createMemoryTransport({ storeId: 'default' });
    let stateListener: ((ev: InboundSyncEvent) => void) | null = null;
    const gates = new Map<string, () => void>();
    let nextSeq = 10;
    const state = createState({
      transport: {
        ...baseTransport,
        connect(cursor: Parameters<typeof baseTransport.connect>[0], onEvent: (ev: InboundSyncEvent) => void, sig: AbortSignal) {
          stateListener = onEvent;
          queueMicrotask(() => {
            if (sig.aborted) return;
            onEvent({ kind: 'hello', storeId: 'default', storeUid: 'uid-race', schemaVersion: 1, headSeq: 10, eventsFloorSeq: 0, uiVersion: 'test-v1' });
            onEvent({ kind: 'status', state: 'live' });
          });
          baseTransport.connect(cursor, () => {}, sig);
        },
        async commit(req: Parameters<typeof baseTransport.commit>[0], sig: AbortSignal): Promise<TransportCommitResult> {
          const res = await baseTransport.commit(req, sig);
          await new Promise<void>((r) => { gates.set(req.clientOpId, r); });
          if (!res.ok) return res;
          return { ...res, ackSeq: nextSeq };
        },
      },
      storeId: 'default',
      storage: null,
      channelFactory: null,
      url: null,
      retryBaseMs: 5,
    });
    await state.ready;

    const projectNow = (pagedNodes: readonly NodeRecord[] = []) => {
      const merged = historyMod.mergeHistoryNodes(pagedNodes, bus.liveMessages.value.items);
      const ob = busMod.collectOutboxEntries(state, bus);
      return graphMod.projectStoreGraph(merged, bus.liveEdges.value, { outbox: ob, selfId: 'alice' });
    };
    const mkNode = (id: string, opId: string, text: string, ts: number): NodeRecord => ({
      id, version: 1, updated_at: ts, owner: 'human:alice', deleted: false,
      tags: ['message'], body: { body: text, author: 'human:alice', created_at: ts, client_op_id: opId },
    });

    // 1. SSE put_node lands BEFORE HTTP commit ack settles (e.g. server broadcasts SSE before 200).
    await busMod.enqueueSwarmMessage(state, bus, {
      id: 'msg-sse-first', clientOpId: 'op-sse-first', text: 'SSE beat ack', author: 'human:alice', createdAt: 70_000,
    });
    for (let i = 0; i < 40 && !gates.has('op-sse-first'); i++) await new Promise((r) => setTimeout(r, 5));
    assert.ok(gates.has('op-sse-first'), 'commit entered flight');
    nextSeq = 11;
    const node1 = mkNode('msg-sse-first', 'op-sse-first', 'SSE beat ack', 70_000);
    emitDelta!({ kind: 'delta', storeId: 'default', txSeq: 1, lastSeq: 11, ops: [{ kind: 'put_node', node: node1 }] });
    stateListener!({ kind: 'delta', storeId: 'default', txSeq: 1, lastSeq: 11, ops: [] });
    gates.get('op-sse-first')!();
    for (let i = 0; i < 40 && (state.outbox.peek().length > 0 || bus.pendingSends.peek().length > 0); i++) {
      await new Promise((r) => setTimeout(r, 5));
    }
    assert.equal(bus.pendingSends.peek().length, 0);
    assert.equal(bus.ackedSends.peek().length, 0, 'SSE-confirmed send must not be retained in ackedSends when ack settles later');
    assert.deepEqual(projectNow().omniMessages.map((m) => m.id), ['msg-sse-first']);

    // Direct retainAckedSend (e.g. /btw) after SSE already recorded the node or tombstone is also a no-op.
    const directEntry: OutboxEntry = {
      clientOpId: 'op-sse-first', storeId: 'default', door: 'two-way', dependsOn: [], preconditions: [],
      ops: [{ PutNode: { id: 'msg-sse-first', tags: ['message'], body: node1.body } }],
      baseSnapshot: {}, status: 'acked', ackSeq: 11, attempts: 1, createdAt: 70_000, mergePolicy: 'additive',
    };
    busMod.retainAckedSend(bus, directEntry);
    assert.equal(bus.ackedSends.peek().length, 0, 'retainAckedSend skips nodes already present in liveMessages');

    // A later gap_exceeded resync after a missed remote delete must NOT resurrect msg-sse-first.
    emitDelta!({ kind: 'resync', storeId: 'default', storeUid: 'uid-race', reason: 'gap_exceeded', headSeq: 12 });
    assert.deepEqual(projectNow([]).omniMessages.map((m) => m.id), [], 'deleted message must not resurrect from ackedSends after resync');

    // 2. /api/feed confirms a pending send while ackedSends is empty, before commit ack settles.
    await busMod.enqueueSwarmMessage(state, bus, {
      id: 'msg-feed-first', clientOpId: 'op-feed-first', text: 'Feed beat ack', author: 'human:alice', createdAt: 71_000,
    });
    for (let i = 0; i < 40 && !gates.has('op-feed-first'); i++) await new Promise((r) => setTimeout(r, 5));
    nextSeq = 13;
    busMod.pruneConfirmedAckedSends(bus, [mkNode('msg-feed-first', 'op-feed-first', 'Feed beat ack', 71_000)]);
    stateListener!({ kind: 'delta', storeId: 'default', txSeq: 2, lastSeq: 13, ops: [] });
    gates.get('op-feed-first')!();
    for (let i = 0; i < 40 && (state.outbox.peek().length > 0 || bus.pendingSends.peek().length > 0); i++) {
      await new Promise((r) => setTimeout(r, 5));
    }
    assert.equal(bus.ackedSends.peek().length, 0, 'feed-confirmed pending send must not be retained when ack settles later');

    // 3. SSE delete_node + gap_exceeded resync before commit ack settles leaves zero ghost.
    await busMod.enqueueSwarmMessage(state, bus, {
      id: 'msg-del-first', clientOpId: 'op-del-first', text: 'Deleted before ack', author: 'human:alice', createdAt: 72_000,
    });
    for (let i = 0; i < 40 && !gates.has('op-del-first'); i++) await new Promise((r) => setTimeout(r, 5));
    nextSeq = 14;
    emitDelta!({ kind: 'delta', storeId: 'default', txSeq: 3, lastSeq: 14, ops: [{ kind: 'delete_node', id: 'msg-del-first' }] });
    emitDelta!({ kind: 'resync', storeId: 'default', storeUid: 'uid-race', reason: 'gap_exceeded', headSeq: 15 });
    stateListener!({ kind: 'delta', storeId: 'default', txSeq: 4, lastSeq: 15, ops: [] });
    gates.get('op-del-first')!();
    for (let i = 0; i < 40 && (state.outbox.peek().length > 0 || bus.pendingSends.peek().length > 0); i++) {
      await new Promise((r) => setTimeout(r, 5));
    }
    assert.equal(bus.ackedSends.peek().length, 0, 'deleted pending send must not resurrect when ack settles after resync');
    assert.deepEqual(projectNow([]).omniMessages.map((m) => m.id), []);

    ac.abort();
    state.dispose();
  });
});
