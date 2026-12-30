// SP-1 spotty-network outbox-first & immediate (0 ms) Pending unit tests (specs/offline.md).
// Covers bounded per-attempt timeouts (commit, probeOp, action executors, response body), dropped-ack probeOp
// dedupe, 503 backoff, causal chains, coalescing (never into inflight), Undo cancel-or-inverse, CAS/unknown
// Needs review (preserving server state), quiet read markers, outbox-first live writes across Swarm (chat,
// reactions, channels), Tasks (create, update, decide, defer, proposal resolve/defer), Feedback, Flywheel,
// topbar Sync & Queue, and sign-out/principal/store isolation.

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
  stateMod,
  storeMod,
  memMod,
  wbTopbar,
  wbFeedback,
  swarmOutbox,
  swarmBus,
  swarmCh,
  swarmRx,
  tasksOffline,
  tasksDetail,
  fwOffline,
] = await Promise.all([
  import('@imp/core/state'),
  import('@imp/core/host/store'),
  import('@imp/core/transports/memory'),
  import('../../../packages/workbench/ui/topbar.ts'),
  import('../../../packages/workbench/ui/feedback.ts'),
  import('../../../packages/swarm/ui/outbox.ts'),
  import('../../../packages/swarm/ui/bus.ts'),
  import('../../../packages/swarm/ui/channels.ts'),
  import('../../../packages/swarm/ui/reactions.ts'),
  import('../../../packages/tasks/ui/tasks_offline.ts'),
  import('../../../packages/tasks/ui/tasks_detail.ts'),
  import('../../../packages/flywheel/ui/flywheel_offline.ts'),
]);

const jsonRes = (status: number, body: unknown, headers?: Record<string, string>) =>
  new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json', ...headers },
  });

async function waitUntil(pred: () => boolean, label: string, timeoutMs = 2_500): Promise<void> {
  const dl = Date.now() + timeoutMs;
  while (!pred()) {
    if (Date.now() >= dl) throw new Error(`Timed out waiting for: ${label}`);
    await new Promise((r) => setTimeout(r, 5));
  }
}

function makeDocStub(): Document {
  return {
    defaultView: null,
    addEventListener: () => {},
    removeEventListener: () => {},
    dispatchEvent: () => true,
  } as unknown as Document;
}

function makeHostStub(): HTMLElement {
  return {
    ownerDocument: makeDocStub(),
    addEventListener: () => {},
    removeEventListener: () => {},
    querySelector: () => null,
    querySelectorAll: () => [],
  } as unknown as HTMLElement;
}

function makeMemStorage() {
  const outbox = new Map<string, import('@imp/core/state').OutboxEntry>();
  const local: Record<string, import('@imp/core/state').JsonValue> = {};
  let purged = false;
  const storage: import('@imp/core/state').StateStorage = {
    async load() {
      return { meta: null, nodes: [], rows: [], edges: [], outbox: [...outbox.values()], localPersisted: { ...local } };
    },
    async loadOutbox() {
      return [...outbox.values()];
    },
    async saveCheckpoint() {},
    async saveOutbox(entries, opts) {
      if (opts?.touch) {
        const byId = new Map(entries.map((e) => [e.clientOpId, e]));
        for (const id of opts.touch) {
          const hit = byId.get(id);
          if (hit) outbox.set(id, structuredClone(hit));
          else outbox.delete(id);
        }
      } else {
        outbox.clear();
        for (const e of entries) outbox.set(e.clientOpId, structuredClone(e));
      }
    },
    async saveLocal(k, v) {
      if (v === undefined) delete local[k];
      else local[k] = structuredClone(v);
    },
    async clearRemoteCache() {},
    async purge() {
      purged = true;
      outbox.clear();
      for (const k of Object.keys(local)) delete local[k];
    },
    close() {},
  };
  return { storage, outbox, isPurged: () => purged };
}

describe('SP-1 spotty-network outbox-first & immediate Pending', () => {
  it('1. shared resolveCommitBadge & formatSyncChipState distinguish Pending, Queued, and Needs review', () => {
    const sm = stateMod as Record<string, unknown>;
    assert.equal(sm['DEFAULT_ATTEMPT_TIMEOUT_MS'], 10_000);
    const resolve = sm['resolveCommitBadge'] as (
      status: string | null | undefined,
      ctx?: { offline?: boolean; attempts?: number; needsProbe?: boolean },
    ) => { state: string; label: string; tone: string } | null;
    assert.equal(typeof resolve, 'function');
    assert.equal(resolve(null), null);
    assert.equal(resolve('acked'), null);
    assert.deepEqual(resolve('queued'), { state: 'pending', label: 'Pending', tone: 'neutral' });
    assert.deepEqual(resolve('queued', { offline: false, attempts: 0 }), { state: 'pending', label: 'Pending', tone: 'neutral' });
    assert.deepEqual(resolve('inflight', { offline: false, attempts: 1 }), { state: 'pending', label: 'Pending', tone: 'neutral' });
    assert.deepEqual(resolve('queued', { offline: true, attempts: 0 }), { state: 'queued', label: 'Queued', tone: 'neutral' });
    assert.deepEqual(resolve('queued', { offline: false, attempts: 1 }), { state: 'queued', label: 'Queued', tone: 'neutral' });
    assert.deepEqual(resolve('queued', { offline: false, needsProbe: true }), { state: 'queued', label: 'Queued', tone: 'neutral' });
    assert.deepEqual(resolve('conflict'), { state: 'review', label: 'Needs review', tone: 'warn' });
    assert.deepEqual(resolve('unknown'), { state: 'review', label: 'Needs review', tone: 'warn' });
    assert.deepEqual(resolve('failed'), { state: 'review', label: 'Needs review', tone: 'danger' });

    const base = {
      storeId: 'default', phase: 'live' as const, lastSeq: 1,
      pendingCount: 0, visiblePendingCount: 0, conflictCount: 0, unknownCount: 0, failedCount: 0,
      uiUpdateAvailable: null,
    };
    assert.equal(wbTopbar.formatSyncChipState({ ...base, pendingCount: 2, visiblePendingCount: 0 }), null);
    const pend = wbTopbar.formatSyncChipState({ ...base, pendingCount: 2, visiblePendingCount: 2 })!;
    assert.equal(pend.fullLabel, '2 pending');
    assert.equal(pend.spinning, true);
    const parked = wbTopbar.formatSyncChipState({
      ...base, pendingCount: 2, visiblePendingCount: 2, visibleQueuedCount: 2,
    } as import('@imp/core/state').SyncStatus)!;
    assert.equal(parked.fullLabel, '2 queued');
    assert.equal(parked.spinning, false);
    assert.equal(parked.tone, 'neutral');
    const rev = wbTopbar.formatSyncChipState({
      ...base, conflictCount: 1, pendingCount: 1, visiblePendingCount: 1,
    })!;
    assert.equal(rev.fullLabel, '1 need review');
    assert.match(rev.tooltip, /1 pending/);
  });

  it('2. StoreTransport bounds hung /api/commit (headers + body) and /api/ops/{id} probeOp with sent:true', async () => {
    const abortedUrls: string[] = [];
    let mode: 'hang-headers' | 'hang-body' | 'hang-probe' = 'hang-headers';
    const tr = storeMod.createStoreTransport({
      baseUrl: 'http://127.0.0.1:1',
      useSharedWorker: false,
      attemptTimeoutMs: 40,
      fetch: (async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        init?.signal?.addEventListener('abort', () => abortedUrls.push(url), { once: true });
        if (mode === 'hang-body') {
          return {
            ok: true,
            status: 200,
            headers: new Headers(),
            json: () => new Promise(() => {}),
          } as unknown as Response;
        }
        return new Promise<Response>(() => {});
      }) as typeof fetch,
    } as import('@imp/core/host/store').StoreTransportOptions);

    try {
      const ac = new AbortController();
      const t0 = Date.now();
      const r1 = await tr.commit({
        storeId: 'default', clientOpId: 'op-hang-1', preconditions: [],
        ops: [{ PutNode: { id: 'n1', tags: ['message'], body: { body: 'hi' } } }],
      }, ac.signal);
      assert.ok(Date.now() - t0 < 500, 'commit aborted promptly');
      assert.equal(r1.ok, false);
      if (!r1.ok) {
        assert.equal(r1.kind, 'network');
        assert.equal(r1.sent, true);
      }
      assert.ok(abortedUrls.some((u) => u.endsWith('/api/commit')));

      mode = 'hang-body';
      const r2 = await tr.commit({
        storeId: 'default', clientOpId: 'op-hang-2', preconditions: [],
        ops: [{ PutNode: { id: 'n2', tags: ['message'], body: { body: 'hi' } } }],
      }, ac.signal);
      assert.equal(r2.ok, false);
      if (!r2.ok) {
        assert.equal(r2.kind, 'network');
        assert.equal(r2.sent, true);
      }

      mode = 'hang-probe';
      await assert.rejects(() => tr.probeOp!('default', 'op-hang-1', ac.signal), { name: 'TimeoutError' });
      assert.ok(abortedUrls.some((u) => u.endsWith('/api/ops/op-hang-1')));

      // Pre-aborted caller signal remains sent:false.
      const dead = new AbortController();
      dead.abort();
      const r3 = await tr.commit({
        storeId: 'default', clientOpId: 'op-dead', preconditions: [],
        ops: [{ PutNode: { id: 'n3', tags: ['message'], body: { body: 'hi' } } }],
      }, dead.signal);
      assert.equal(r3.ok, false);
      if (!r3.ok) assert.equal(r3.sent, false);
    } finally {
      tr.close();
    }
  });

  it('3. createState aborts black-holed commit/executor/probeOp, parks Queued, probes before retry (0 dupes), and surfaces unknown', async () => {
    const base = memMod.createMemoryTransport({ storeId: 'default' });
    const commitCalls: string[] = [];
    const probeCalls: string[] = [];
    const serverCommitted = new Map<string, number>();
    let probeMode: 'hang' | 'committed' | 'unknown' = 'hang';
    let commitMode: 'blackhole-commit' | 'blackhole-drop' | '503' | 'ok' = 'blackhole-commit';
    let seenAbort = false;

    const transport: import('@imp/core/state').SyncTransport = {
      connect: (c, cb, sig) => base.connect(c, cb, sig),
      read: (sid, q, sig) => base.read(sid, q, sig),
      async commit(req, sig) {
        commitCalls.push(req.clientOpId);
        if (req.clientOpId === 'op-drop-ack' && commitMode === 'blackhole-commit') {
          serverCommitted.set(req.clientOpId, 10);
          sig.addEventListener('abort', () => { seenAbort = true; }, { once: true });
          return new Promise(() => {});
        }
        if (req.clientOpId === 'op-503' && commitMode === '503') {
          return { ok: false, kind: 'backend', message: '503 Service Unavailable', sent: true };
        }
        if (req.clientOpId === 'op-unk' && commitMode === 'blackhole-drop') {
          return new Promise(() => {});
        }
        return base.commit(req, sig);
      },
      async probeOp(_sid, id) {
        probeCalls.push(id);
        if (id === 'op-drop-ack') {
          if (probeMode === 'hang') return new Promise(() => {});
          return { status: 'committed', committed: true, headSeq: serverCommitted.get(id) ?? 10 };
        }
        if (id === 'op-unk') return { status: 'unknown', committed: false };
        if (id === 'op-exec-hang') return { status: 'committed', committed: true, headSeq: 12 };
        return { status: 'not_found', committed: false };
      },
    };

    const st = stateMod.createState({
      transport,
      channelFactory: null,
      url: null,
      attemptTimeoutMs: 45,
      retryBaseMs: 80,
      random: () => 0.9,
    } as import('@imp/core/state').StateOptions);
    try {
      await st.ready;
      await waitUntil(() => st.sync.peek().phase === 'live', 'live');

      // Black-holed commit returns from enqueue at 0 ms, child reply waits causally.
      const enqP = st.enqueue({
        clientOpId: 'op-drop-ack', door: 'two-way',
        ops: [{ PutNode: { id: 'msg-p', tags: ['message'], body: { body: 'parent' } } }],
      });
      // Synchronous frame-0 visibility before awaiting enqueue.
      assert.equal(st.sync.peek().visiblePendingCount, 1);
      assert.equal((st.sync.peek() as { visibleQueuedCount?: number }).visibleQueuedCount ?? 0, 0);
      await enqP;
      await st.enqueue({
        clientOpId: 'op-child', door: 'two-way', dependsOn: ['op-drop-ack'],
        ops: [{ PutNode: { id: 'msg-c', tags: ['message'], body: { body: 'child' } } }],
      });

      // After stall timeout, op-drop-ack is parked queued with attempts=1, needsProbe=true, visibleQueuedCount>=1.
      await waitUntil(() => {
        const e = st.outbox.peek().find((x) => x.clientOpId === 'op-drop-ack');
        return Boolean(e && e.status === 'queued' && e.attempts === 1 && e.needsProbe);
      }, 'op-drop-ack parked after timeout');
      assert.equal(seenAbort, true, 'attempt signal aborted on timeout');
      assert.equal((st.sync.peek() as { visibleQueuedCount?: number }).visibleQueuedCount, 2, 'parent + dependent child both count as queued');
      assert.equal(commitCalls.includes('op-child'), false, 'dependent child held while parent unacked');

      // Hung probeOp also times out without blindingly resending commit.
      await waitUntil(() => probeCalls.includes('op-drop-ack'), 'first probe fired');
      await new Promise((r) => setTimeout(r, 60));
      assert.equal(commitCalls.filter((x) => x === 'op-drop-ack').length, 1, 'no blind resend after hung probe');

      // Probe returns committed -> settles acked with 0 duplicate commits, then child drains.
      probeMode = 'committed';
      st.retryNow();
      await waitUntil(() => commitCalls.includes('op-child'), 'child drained after parent probe ack');
      assert.equal(commitCalls.filter((x) => x === 'op-drop-ack').length, 1, 'zero duplicate commit on dropped ack');

      // Registered action executor that ignores ctx.signal still times out and does not wedge drain.
      let execCalls = 0;
      st.registerActionExecutor('test.hang', async () => {
        execCalls++;
        return new Promise(() => {});
      });
      await st.enqueue({
        clientOpId: 'op-exec-hang', door: 'two-way', ops: [],
        action: { kind: 'test.hang', payload: { a: 1 } },
      });
      await waitUntil(() => {
        const e = st.outbox.peek().find((x) => x.clientOpId === 'op-exec-hang');
        return Boolean(e && e.status === 'queued' && e.needsProbe);
      }, 'signal-ignoring executor timed out');
      st.retryNow();
      await waitUntil(() => {
        const e = st.outbox.peek().find((x) => x.clientOpId === 'op-exec-hang');
        return !e || e.status === 'acked';
      }, 'executor op settled via probeOp');
      assert.equal(execCalls, 1);

      // 503 parks queued with needsProbe, then recovers on retry after probe=not_found.
      commitMode = '503';
      await st.enqueue({
        clientOpId: 'op-503', door: 'two-way',
        ops: [{ PutNode: { id: 'msg-503', tags: ['message'], body: { body: 'retry' } } }],
      });
      await waitUntil(() => {
        const e = st.outbox.peek().find((x) => x.clientOpId === 'op-503');
        return Boolean(e && e.status === 'queued' && e.attempts === 1 && e.needsProbe);
      }, '503 parked');
      commitMode = 'ok';
      st.retryNow();
      await waitUntil(() => !st.outbox.peek().some((x) => x.clientOpId === 'op-503' && x.status !== 'acked'), '503 acked');
      assert.ok(probeCalls.includes('op-503'));

      // Timeout followed by probe=unknown pauses as unknown (Needs review).
      commitMode = 'blackhole-drop';
      await st.enqueue({
        clientOpId: 'op-unk', door: 'two-way',
        ops: [{ PutNode: { id: 'msg-unk', tags: ['message'], body: { body: 'unk' } } }],
      });
      await waitUntil(() => st.outbox.peek().find((x) => x.clientOpId === 'op-unk')?.status === 'unknown', 'unknown paused');
      assert.equal(st.sync.peek().unknownCount, 1);
    } finally {
      st.dispose();
    }
  });

  it('4. live Swarm chat, reactions, channels & quiet read markers commit outbox-first at 0 ms without blocking', async () => {
    const base = memMod.createMemoryTransport({ storeId: 'default' });
    const held = new Map<string, () => void>();
    const order: string[] = [];
    const transport: import('@imp/core/state').SyncTransport = {
      connect: (c, cb, sig) => base.connect(c, cb, sig),
      read: (sid, q, sig) => base.read(sid, q, sig),
      async commit(req, sig) {
        order.push(`commit:${req.clientOpId}`);
        await new Promise<void>((r) => held.set(req.clientOpId, r));
        return base.commit(req, sig);
      },
      probeOp: async () => ({ status: 'not_found', committed: false }),
    };
    const st = stateMod.createState({ transport, channelFactory: null, url: null, attemptTimeoutMs: 5_000 } as import('@imp/core/state').StateOptions);
    const ac = new AbortController();
    const bus = swarmBus.acquireSwarmBus(makeDocStub(), ac.signal);
    try {
      await st.ready;
      await waitUntil(() => st.sync.peek().phase === 'live', 'live');

      // Live chat message returns immediately even while /api/commit is held indefinitely.
      const msgP = swarmBus.enqueueSwarmMessage(st, bus, { text: 'Live instant', clientOpId: 'm-live-1' });
      assert.equal(st.sync.peek().visiblePendingCount, 1, 'frame-0 outbox count');
      const msgEntry = await Promise.race([
        msgP,
        new Promise<never>((_, no) => setTimeout(() => no(new Error('enqueueSwarmMessage blocked on live commit')), 200)),
      ]);
      assert.equal(msgEntry.status, 'queued');

      // Live reaction toggle updates outbox synchronously at 0 ms and returns without waiting on commit.
      const rx = swarmRx.createSwarmReactionsController({
        host: makeHostStub(), state: st, getSelfId: () => 'alice', signal: ac.signal,
      });
      const rxP = rx.toggle('msg-m-live-1', '👍');
      assert.equal(swarmOutbox.collectPendingReactionKeys(st, false).has('rx:msg-m-live-1:👍'), true, 'frame-0 reaction pending');
      assert.equal(await Promise.race([
        rxP,
        new Promise<never>((_, no) => setTimeout(() => no(new Error('rx.toggle blocked on live commit')), 200)),
      ]), true);

      // Live channel create & description update go outbox-first without calling base synchronously.
      let chCalls = 0;
      const chBase = swarmOutbox.createChannelsApiClient({
        fetchFn: async (url, init) => {
          chCalls++;
          const body = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
          order.push(`ch:${init?.method}:${String(url)}`);
          return jsonRes(200, {
            ok: true, seq: 5,
            channel: { id: 'ops', label: 'ops', description: String(body['description'] ?? ''), source: 'user', version: 2 },
          });
        },
      });
      swarmOutbox.registerChannelOutboxExecutors({ state: st, api: chBase, toNode: swarmCh.channelRecordToNode, signal: ac.signal });
      const chApi = swarmOutbox.wrapChannelsApiWithOutbox(chBase, st, swarmCh.channelRecordToNode);
      const chRes = await chApi.createChannel({ name: 'ops', description: 'v1', client_op_id: 'ch-1' });
      assert.equal(chRes.ok, true);
      assert.equal(chRes.status, 202);
      assert.equal(chCalls, 0, 'enqueued outbox-first while m-live-1 holds drain');
      assert.equal(swarmOutbox.getChannelPendingLabel(st, 'ops'), 'Pending');
      const chUpd = await chApi.updateChannel('ops', { description: 'v2', client_op_id: 'ch-2' });
      assert.equal(chUpd.ok, true);
      assert.equal(chUpd.status, 202);
      assert.equal(chCalls, 0, 'description update enqueued outbox-first');

      // Quiet read marker never bumps visiblePendingCount.
      const visBefore = st.sync.peek().visiblePendingCount;
      await swarmOutbox.enqueueReadMarker(st, { principal: 'alice', scopeKey: 'main', lastReadSeq: 9 });
      assert.equal(st.sync.peek().visiblePendingCount, visBefore);

      // Going offline flips unsent channel label from Pending -> Queued.
      base.setFaults({ offline: true });
      await waitUntil(() => st.sync.peek().phase === 'offline', 'offline');
      assert.equal(swarmOutbox.getChannelPendingLabel(st, 'ops'), 'Queued');
      base.clearFaults();
      await waitUntil(() => st.sync.peek().phase === 'live', 'live again');

      // Release held commits in order; reaction stays strictly after parent message.
      await waitUntil(() => held.has('m-live-1'), 'm-live-1 held');
      held.get('m-live-1')!();
      const rxOpId = st.outbox.peek().find((e) => e.coalesceKey === 'rx:msg-m-live-1:👍')!.clientOpId;
      await waitUntil(() => held.has(rxOpId), 'rx held');
      held.get(rxOpId)!();
      await waitUntil(() => chCalls === 2, 'channel create + update drained');
      const rmOp = st.outbox.peek().find((e) => e.quiet);
      if (rmOp) {
        await waitUntil(() => held.has(rmOp.clientOpId), 'rm held');
        held.get(rmOp.clientOpId)!();
      }
      assert.ok(order.indexOf('commit:m-live-1') < order.indexOf(`commit:${rxOpId}`));
      await waitUntil(() => swarmOutbox.getChannelPendingLabel(st, 'ops') === '', 'channel settled');
    } finally {
      ac.abort();
      st.dispose();
    }
  });

  it('5. live Tasks create/update/decide/defer/proposal-defer commit outbox-first, coalesce safely, and preserve server state on 409', async () => {
    const base = memMod.createMemoryTransport({ storeId: 'default' });
    const st = stateMod.createState({ transport: base, channelFactory: null, url: null });
    const ac = new AbortController();
    const calls: Array<{ method: string; url: string; body: Record<string, unknown>; resolve: (r: Response) => void }> = [];
    const client = {
      fetch: (url: string, init?: RequestInit) => new Promise<Response>((resolve) => {
        calls.push({
          method: init?.method ?? 'GET',
          url,
          body: init?.body ? JSON.parse(String(init.body)) as Record<string, unknown> : {},
          resolve,
        });
      }),
    };
    tasksOffline.registerTaskOutboxExecutors({ state: st, client, signal: ac.signal });
    try {
      await st.ready;
      await waitUntil(() => st.sync.peek().phase === 'live', 'live');

      // Live create returns queued:true at 0 ms without waiting for POST response.
      const created = await tasksOffline.submitTaskCreate({ client, outbox: st, input: { title: 'Spotty task' } });
      assert.equal(created.queued, true);
      await waitUntil(() => calls.length === 1 && calls[0]!.method === 'POST', 'create POST inflight');

      // Back-to-back updates on t-1 while create is inflight coalesce into 1 queued op.
      const u1 = await tasksOffline.submitTaskUpdate({ client, outbox: st, taskId: 't-1', input: { expected_version: 2, title: 'A' } });
      const u2 = await tasksOffline.submitTaskUpdate({ client, outbox: st, taskId: 't-1', input: { expected_version: 2, priority: 1 } });
      assert.equal(u1.queued, true);
      assert.equal(u2.clientOpId, u1.clientOpId, 'queued edits coalesce');

      // Task defer & proposal defer route through outbox with deferred_until_ms.
      const sampleTask = {
        id: 't-2', title: 'Server title', status: 'todo' as const, priority: 2, is_container: false,
        tags: ['task', 'status:todo'], version: 3, updated_at: 100, parent_id: null, children_ids: [],
        depends_on: [], derived_from: [], origins: [], prerequisites: [], decision: null,
      };
      const defRes = await (tasksDetail.deferTask as (...a: unknown[]) => Promise<{ queued: boolean; entry?: import('@imp/core/state').OutboxEntry }>)(
        client, sampleTask, 600_000, 'default', ac.signal, st,
      );
      assert.equal(defRes?.queued, true);
      const propRes = await tasksDetail.resolveTaskProposal(client, 'p-1', 'defer', 'default', undefined, ac.signal, {
        expectedVersion: 1, outbox: st, deferredUntilMs: 1_900_000_000_000,
      });
      assert.equal(propRes?.queued, true);
      const propBody = (propRes?.entry?.action?.payload['body'] as Record<string, unknown>);
      assert.equal(propBody['action'], 'defer');
      assert.equal(propBody['deferred_until_ms'], 1_900_000_000_000);
      const decRes = await tasksOffline.submitTaskDecide({
        client, outbox: st, taskId: 't-3',
        input: { action: 'resolve', decision_id: 'd-1', answer: 'Ship it', expected_version: 1 },
      });
      assert.equal(decRes.queued, true);
      // Dependent link on pending task.create chains causally after create.
      const linkRes = await tasksOffline.submitTaskUpdate({
        client, outbox: st, taskId: created.taskId!, input: { add_depends_on: ['t-2'] },
      });
      assert.equal(linkRes.queued, true);
      assert.ok(linkRes.entry?.dependsOn.includes(created.clientOpId));

      // Overlay shows deferred_until_ms while queued, and Pending badge when live.
      const ovLive = tasksOffline.applyTasksOutboxOverlay([sampleTask], [{
        id: 'p-1', title: 'Group', area: null, rule: 'r', member_ids: [], members: [], node_version: 1, updated_at: 100,
      }], st.outbox.peek());
      assert.ok((ovLive.tasks.find((t) => t.id === 't-2')?.deferred_until_ms ?? 0) > 0);
      assert.equal(ovLive.proposals.length, 0);
      assert.equal(tasksOffline.outboxStatusBadge('queued')?.label, 'Pending');
      assert.equal((tasksOffline.outboxStatusBadge as (s: string, c?: object) => { label: string } | null)('queued', { attempts: 1 })?.label, 'Queued');

      // Release create -> u1 becomes inflight; a third edit u3 MUST NOT coalesce into inflight u1.
      calls[0]!.resolve(jsonRes(201, { ok: true, seq: 1, task: { id: created.taskId } }));
      await waitUntil(() => calls.length === 2 && calls[1]!.url.endsWith('/api/tasks/t-1'), 'u1 inflight');
      const u3 = await tasksOffline.submitTaskUpdate({ client, outbox: st, taskId: 't-1', input: { expected_version: 2, title: 'B' } });
      assert.notEqual(u3.clientOpId, u1.clientOpId, 'never coalesce into inflight op');
      assert.ok(u3.entry?.dependsOn.includes(u1.clientOpId));

      // 409 CAS on u1 preserves newer server task row in overlay (never clobbers) and marks conflict.
      const serverT1 = { ...sampleTask, id: 't-1', title: 'Newer server', version: 5 };
      calls[1]!.resolve(jsonRes(409, {
        ok: false, code: 'E_CAS_CONFLICT', error: 'stale', server_version: 5,
        server_record: tasksOffline.taskRowToNodeRecord(serverT1),
      }));
      await waitUntil(() => st.outbox.peek().find((e) => e.clientOpId === u1.clientOpId)?.status === 'conflict', 'u1 conflict');
      const ovCf = tasksOffline.applyTasksOutboxOverlay([serverT1], [], st.outbox.peek());
      assert.equal(ovCf.tasks.find((t) => t.id === 't-1')?.title, 'Newer server', 'conflict + dependent u3 must not clobber server state');
      assert.equal(ovCf.pendingById.get('t-1'), 'conflict');
    } finally {
      ac.abort();
      st.dispose();
    }
  });

  it('6. Feedback executor forwards AbortSignal as retryable on timeout; Flywheel Undo cancels queued or enqueues inverse; purge isolates', async () => {
    const base = memMod.createMemoryTransport({ storeId: 'default' });
    const memA = makeMemStorage();
    const memB = makeMemStorage();
    const stA = stateMod.createState({
      transport: base, storage: memA.storage, instanceId: 'i1', principalHash: 'alice', storeId: 's1',
      channelFactory: null, url: null, attemptTimeoutMs: 40, retryBaseMs: 200, random: () => 1,
    } as import('@imp/core/state').StateOptions);
    const stB = stateMod.createState({
      transport: base, storage: memB.storage, instanceId: 'i1', principalHash: 'bob', storeId: 's1',
      channelFactory: null, url: null,
    });
    const ac = new AbortController();
    try {
      await Promise.all([stA.ready, stB.ready]);
      await waitUntil(() => stA.sync.peek().phase === 'live' && stB.sync.peek().phase === 'live', 'both live');

      let fbAborted = false;
      let fbRetryable = 0;
      let fbFailed = 0;
      stA.registerActionExecutor('feedback.submit', wbFeedback.createFeedbackSubmitExecutor({
        submit: ((_req: unknown, sig?: AbortSignal) => new Promise((_ok, no) => {
          sig?.addEventListener('abort', () => {
            fbAborted = true;
            no(Object.assign(new Error('aborted'), { name: 'AbortError' }));
          }, { once: true });
        })) as Parameters<typeof wbFeedback.createFeedbackSubmitExecutor>[0]['submit'],
        getLastSeq: () => 0,
        onRetryable: () => { fbRetryable++; },
        onFailed: () => { fbFailed++; },
      }), ac.signal);

      await wbFeedback.enqueueFeedbackSubmit({
        state: stA,
        cache: { stageBlob: async () => { throw new Error('unused'); }, releaseBlobPin: async () => {} },
        req: { clientOpId: 'fb-1', title: 'Spotty bug', body: 'details', images: [], context: null },
      });
      await waitUntil(() => {
        const e = stA.outbox.peek().find((x) => x.clientOpId === 'fb-1');
        return Boolean(e && e.status === 'queued' && e.attempts === 1 && e.needsProbe);
      }, 'fb-1 timed out and parked');
      assert.equal(fbAborted, true, 'feedback submit received aborted ctx.signal');
      assert.equal(fbRetryable, 1);
      assert.equal(fbFailed, 0, 'timeout must not fire onFailed');

      // Flywheel: cancel still-queued op before send (0 POSTs), and enqueue inverse with dependsOn when already sent.
      let fwPosts = 0;
      const fwHold: Array<(r: Response) => void> = [];
      const stFw = stateMod.createState({ transport: base, channelFactory: null, url: null, attemptTimeoutMs: 5_000 } as import('@imp/core/state').StateOptions);
      await stFw.ready;
      await waitUntil(() => stFw.sync.peek().phase === 'live', 'fw live');
      base.setFaults({ offline: true });
      await waitUntil(() => stFw.sync.peek().phase === 'offline', 'fw offline');
      const q1 = await fwOffline.enqueueFlywheelTriage({
        state: stFw, req: { bindingId: 'b-1', action: 'defer', expectedRevision: 'r1' },
      });
      assert.equal(await fwOffline.undoQueuedFlywheelTriage(stFw, q1.clientOpId), true);
      assert.equal(stFw.outbox.peek().length, 0);

      fwOffline.registerFlywheelOutboxExecutor({
        state: stFw,
        client: { fetch: () => { fwPosts++; return new Promise<Response>((r) => fwHold.push(r)); } },
        signal: ac.signal,
      });
      base.clearFaults();
      await waitUntil(() => stFw.sync.peek().phase === 'live', 'fw live 2');
      const q2 = await fwOffline.enqueueFlywheelTriage({
        state: stFw, req: { bindingId: 'b-2', action: 'defer', expectedRevision: 'r2' },
      });
      await waitUntil(() => fwPosts === 1, 'q2 inflight');
      // Without inverse, cancel returns false; with inverse, enqueues reopen chained after inflight q2.
      assert.equal(await fwOffline.undoQueuedFlywheelTriage(stFw, q2.clientOpId), false);
      const undone = await (fwOffline.undoQueuedFlywheelTriage as (...a: unknown[]) => Promise<boolean>)(
        stFw, q2.clientOpId, { inverse: { bindingId: 'b-2', action: 'reopen', expectedRevision: 'r2' } },
      );
      assert.equal(undone, true);
      const inv = stFw.outbox.peek().find((e) => e.clientOpId !== q2.clientOpId);
      assert.equal(inv?.action?.payload['action'], 'reopen');
      assert.ok(inv?.dependsOn.includes(q2.clientOpId), 'inverse waits on inflight op');
      fwHold[0]!(jsonRes(200, { ok: true, seq: 2 }));
      await waitUntil(() => fwPosts === 2, 'inverse drained after q2');
      fwHold[1]!(jsonRes(200, { ok: true, seq: 3 }));
      stFw.dispose();

      // Principal/store isolation on sign-out purge.
      base.setFaults({ offline: true });
      await waitUntil(() => stB.sync.peek().phase === 'offline', 'bob offline');
      await stB.enqueue({ clientOpId: 'bob-1', door: 'two-way', ops: [{ PutNode: { id: 'nb', tags: ['message'], body: { body: 'b' } } }] });
      await stA.purgeAll();
      assert.equal(memA.isPurged(), true);
      assert.equal(memA.outbox.size, 0);
      assert.equal(memB.outbox.size, 1, 'sibling principal outbox untouched');
    } finally {
      ac.abort();
      stA.dispose();
      stB.dispose();
    }
  });
});
