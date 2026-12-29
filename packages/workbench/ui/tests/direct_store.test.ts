// Unit tests for packages/workbench/ui Direct-Store (Option B 6-primitive) adapter.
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
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'ui/theme/index.ts')).href, context);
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

const { createImpClient } = await import('@imp/core/host/client');
const {
  bindDirectStoreConfig,
  createDirectStoreSyncTransport,
  directStoreCommit,
  directStoreRead,
  dispatchAgentCommand,
  loadStoreConfigJson,
  parseStoreConfigJson,
  runComputerDirect,
} = await import('../direct_store.ts');
const { createHttpWorkbenchBackend } = await import('../shell.ts');
const { createHttpProviderSetupApi } = await import('../provider_onboarding.ts');
const { createHttpVersionsApi } = await import('../versions.ts');

function jsonRes(body: unknown, status = 200, headers: Record<string, string> = {}): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json', ...headers },
  });
}

describe('workbench Direct-Store adapter (Option B)', () => {
  it('validates /config.json fail-closed and stays inactive on empty stores or 404', async () => {
    assert.equal(parseStoreConfigJson({ stores: [] }), null);
    assert.equal(parseStoreConfigJson({ stores: [{ id: 'bad id!', url: 'http://127.0.0.1:7710' }] }), null);
    assert.equal(parseStoreConfigJson({ stores: [{ id: 'main', url: 'javascript:alert(1)' }] }), null);
    assert.equal(parseStoreConfigJson({ stores: [{ id: 'main', url: 'https://user:pass@evil.test' }] }), null);

    const cfg = parseStoreConfigJson({
      stores: [{ id: 'main', url: '/stores/main', label: 'Primary' }],
      default_store: 'main',
    });
    assert.deepEqual(cfg, {
      stores: [{ id: 'main', url: '/stores/main', label: 'Primary' }],
      activeStoreId: 'main',
    });

    const emptyLoad = await loadStoreConfigJson({
      fetch: async () => jsonRes({ stores: [] }, 200),
    });
    assert.equal(emptyLoad, null);

    const missingLoad = await loadStoreConfigJson({
      fetch: async () => new Response('not found', { status: 404 }),
    });
    assert.equal(missingLoad, null);
  });

  it('sends byte-identical commit retries, reads head_seq, and isolates 403 E_VETOED from 401 auth expiry', async () => {
    const bodies: string[] = [];
    let authCalls = 0;
    let attempt = 0;
    const client = createImpClient({
      fetch: async (input, init) => {
        const u = String(input);
        if (u.endsWith('/api/v1/commit')) {
          bodies.push(String(init?.body ?? ''));
          attempt++;
          if (attempt === 1) throw new TypeError('network reset');
          return jsonRes({ head_seq: 42, deduped: true, nodes: [] }, 200);
        }
        return jsonRes({ error: 'unexpected' }, 500);
      },
    });
    const binding = bindDirectStoreConfig(
      client,
      { stores: [{ id: 'main', url: 'http://127.0.0.1:7710' }], activeStoreId: 'main' },
      { onAuthRequired: () => { authCalls++; } },
    );

    const ok = await directStoreCommit(client, binding, {
      clientOpId: 'op-retry-1',
      preconditions: [{ NodeVersion: { id: 'msg:1', expected: 0 } }],
      ops: [{ PutNode: { id: 'msg:1', tags: ['message'], body: { ts: Date.now() } } }],
      maxRetries: 1,
    });
    assert.equal(ok.ok, true);
    assert.equal(ok.headSeq, 42);
    assert.equal(ok.deduped, true);
    assert.equal(bodies.length, 2);
    assert.equal(bodies[0], bodies[1], 'retry must send byte-identical serialized JSON');
    assert.equal(authCalls, 0);

    // 403 E_VETOED must map to vetoed and NEVER trigger auth logout.
    const vetoClient = createImpClient({
      fetch: async () => jsonRes({ error: 'policy vetoed', code: 'E_VETOED' }, 403),
    });
    const vetoBinding = bindDirectStoreConfig(
      vetoClient,
      { stores: [{ id: 'main', url: 'http://127.0.0.1:7710' }] },
      { onAuthRequired: () => { authCalls++; } },
    );
    const vetoed = await directStoreCommit(vetoClient, vetoBinding, {
      clientOpId: 'op-veto-1',
      ops: [{ PutNode: { id: 'x', tags: [], body: {} } }],
    });
    assert.equal(vetoed.ok, false);
    assert.equal(vetoed.kind, 'vetoed');
    assert.equal(authCalls, 0);

    // 409 E_IDEMPOTENCY_MISMATCH maps cleanly to idempotency.
    const idemClient = createImpClient({
      fetch: async () => jsonRes({ error: 'payload mismatch', code: 'E_IDEMPOTENCY_MISMATCH' }, 409),
    });
    const idemBinding = bindDirectStoreConfig(idemClient, { stores: [{ id: 'main', url: 'http://127.0.0.1:7710' }] });
    const idem = await directStoreCommit(idemClient, idemBinding, {
      clientOpId: 'op-idem-1',
      ops: [{ PutNode: { id: 'x', tags: [], body: {} } }],
    });
    assert.equal(idem.ok, false);
    assert.equal(idem.kind, 'idempotency');
  });

  it('reads x-imp-store-seq strictly and dispatches + awaits agent_command lifecycle', async () => {
    let readCount = 0;
    const seen: Array<{ url: string; body: unknown }> = [];
    const client = createImpClient({
      fetch: async (input, init) => {
        const u = String(input);
        const b = init?.body ? JSON.parse(String(init.body)) : null;
        seen.push({ url: u, body: b });
        if (u.endsWith('/api/v1/read')) {
          readCount++;
          if (readCount === 1) {
            return jsonRes(
              { result: { Node: { id: 'n1', tags: ['message'], owner: 'u', body: { ok: true }, version: 3, updated_at: 1700000000000 } } },
              200,
              { 'x-imp-store-seq': '19' },
            );
          }
          return jsonRes({
            result: {
              Node: {
                id: b.read.Node.id,
                tags: ['agent_command', 'status:succeeded', 'op:upgrade.check'],
                owner: 'host',
                body: { result: { up_to_date: true } },
                version: 2,
                updated_at: 1700000001000,
              },
            },
          }, 200, { 'x-imp-store-seq': '25' });
        }
        if (u.endsWith('/api/v1/commit')) {
          return jsonRes({ head_seq: 20, nodes: [] }, 200);
        }
        return jsonRes({}, 404);
      },
    });
    const binding = bindDirectStoreConfig(client, { stores: [{ id: 'main', url: 'http://127.0.0.1:7710' }] });

    const rd = await directStoreRead(client, binding, { Node: { id: 'n1' } });
    assert.equal(rd.asOfSeq, 19);

    const cmd = await dispatchAgentCommand<{ up_to_date: boolean }>(client, binding, {
      op: 'upgrade.check',
      door: 'read',
      params: {},
      clientOpId: 'cmd-test-1',
    });
    assert.equal(cmd.result.up_to_date, true);
    assert.equal(cmd.headSeq, 25);
    const commitCall = seen.find((s) => s.url.endsWith('/api/v1/commit'))!;
    assert.deepEqual((commitCall.body as { preconditions: unknown[] }).preconditions, [{ NodeVersion: { id: 'cmd:cmd-test-1', expected: 0 } }]);
  });

  it('routes createHttpWorkbenchBackend, provider setup (fail-closed secrets), versions, computer, and sync transport', async () => {
    const reqs: Array<{ url: string; method: string; body: unknown }> = [];
    const sseUrls: string[] = [];
    let onSseOpened: (() => void) | null = null;
    const ssePromise = new Promise<void>((resolve) => { onSseOpened = resolve; });
    const client = createImpClient({
      fetch: async (input, init) => {
        const u = String(input);
        const m = init?.method ?? 'GET';
        const b = typeof init?.body === 'string' ? JSON.parse(init.body) : null;
        reqs.push({ url: u, method: m, body: b });
        if (u === 'http://127.0.0.1:7710/api/v1/read') {
          const rd = b.read;
          if (rd?.Snapshot) {
            return jsonRes({
              result: {
                Snapshot: {
                  seq: 55,
                  results: [
                    { Nodes: [{ id: 'agent:alpha', tags: ['actor', 'agent'], body: { role: 'worker', status: 'idle' }, version: 1, updated_at: 1000 }] },
                    { Nodes: [{ id: 'msg:1', tags: ['message', 'channel:main'], owner: 'human:alice', body: { body: 'hello direct store', channel: 'main' }, version: 1, updated_at: 2000 }] },
                    { Nodes: [] },
                  ],
                },
              },
            }, 200, { 'x-imp-store-seq': '55' });
          }
          if (rd?.Nodes?.tags?.includes('actor')) {
            return jsonRes({ result: { Nodes: [{ id: 'actor:gemini', tags: ['actor'], body: { plugin: 'gemini', setup_status: 'ready' }, version: 1, updated_at: 100 }] } });
          }
          if (rd?.Node?.id === 'policy:store.settings') {
            return jsonRes({ result: { Node: { id: 'policy:store.settings', tags: ['policy'], body: { 'models.default': 'gemini-2.5-pro' }, version: 7, updated_at: 100 } } });
          }
          if (rd?.Node?.id?.startsWith('cmd:')) {
            return jsonRes({
              result: {
                Node: {
                  id: rd.Node.id,
                  tags: ['agent_command', 'status:succeeded'],
                  body: { result: { ok: true, latest_version: '1.2.3' } },
                  version: 2,
                  updated_at: 200,
                },
              },
            });
          }
          return jsonRes({ result: { Nodes: [] } });
        }
        if (u === 'http://127.0.0.1:7710/api/v1/commit') {
          return jsonRes({ head_seq: 56, nodes: [] }, 200);
        }
        if (u === 'http://127.0.0.1:7710/api/hello') {
          return jsonRes({ instance_id: 'inst-1', capabilities: ['auth.device_tokens'] }, 200);
        }
        if (u === 'http://127.0.0.1:7710/api/v1/ops/op-probe-1') {
          return jsonRes({ record: { status: 'committed', seq: 77, outcome: { ok: true } } }, 200);
        }
        return jsonRes({ error: `unexpected ${m} ${u}` }, 500);
      },
      createEventSource: (url) => {
        sseUrls.push(url);
        onSseOpened?.();
        return {
          onopen: null,
          onerror: null,
          onmessage: null,
          addEventListener() {},
          removeEventListener() {},
          close() {},
        };
      },
    });
    const binding = bindDirectStoreConfig(client, { stores: [{ id: 'main', url: 'http://127.0.0.1:7710' }], activeStoreId: 'main' });

    const backend = createHttpWorkbenchBackend(client, binding.config);
    const boot = await backend.fetchBootstrap({ includeMessages: true });
    assert.equal(boot.lastSeq, 55);
    assert.equal(boot.messages.length, 1);
    assert.equal(boot.messages[0]?.body, 'hello direct store');
    assert.ok(boot.mentions.some((m) => m.id === 'alpha'));

    const reply = await backend.commitReply({
      clientOpId: 'reply-ds-1',
      target: { kind: 'main' },
      body: 'ship it',
      mentions: ['alpha'],
      attachments: [],
      channel: 'main',
    });
    assert.equal(reply.ok, true);
    if (reply.ok) assert.equal(reply.seq, 56);

    const vals = await backend.settings.getSettingsValues!();
    assert.equal('view' in vals && vals.view, 'values');

    const patched = await backend.settings.patchSettings!('v7', [{ op: 'set', path: 'models.default', value: 'gpt-5' }]);
    assert.equal(patched.ok, true);

    const sseAc = new AbortController();
    try {
      backend.subscribeEvents({ onOpen() {}, onError() {}, onEvent() {} }, sseAc.signal);
      await ssePromise;
      assert.equal(sseUrls[0], 'http://127.0.0.1:7710/api/v1/events');
    } finally {
      sseAc.abort();
    }

    // Settings /hello routes to storeBase in Direct-Store mode when global/meta is active.
    (globalThis as Record<string, unknown>)['__impDirectStoreConfig'] = binding.config;
    try {
      const hello = await backend.settings.getHello!();
      assert.equal(hello.instance_id, 'inst-1');

      const provApi = createHttpProviderSetupApi(client);
      const setup = await provApi.listSetup();
      assert.equal(setup.plugins[0]?.plugin, 'gemini');
      await assert.rejects(() => provApi.putSecret('gemini', { key: 'k', value: 'secret' }), /Direct-Store/i);
      await assert.rejects(() => provApi.deleteSecret!('gemini', 'k'), /Direct-Store/i);

      const verApi = createHttpVersionsApi(client);
      const upd = (await verApi.checkUpdates()) as { latest_version: string };
      assert.equal(upd.latest_version, '1.2.3');
    } finally {
      delete (globalThis as Record<string, unknown>)['__impDirectStoreConfig'];
    }

    // StoreTransport + probeOp
    const tr = createDirectStoreSyncTransport({ client, binding });
    const probe = await tr.probeOp!('main', 'op-probe-1', new AbortController().signal);
    assert.equal(probe.committed, true);
    assert.equal(probe.headSeq, 77);
    assert.deepEqual(probe.outcome, { ok: true });

    // runComputerDirect maps latest_frame_blob_id -> /api/v1/blobs/<sha256>
    const sha = 'a'.repeat(64);
    const cuClient = createImpClient({
      fetch: async () =>
        jsonRes({
          result: {
            Snapshot: {
              results: [
                { Nodes: [{ id: 'cu:s1', tags: ['computer_session'], body: { session_id: 's1', backend: 'browser', state: 'active', latest_frame_blob_id: sha }, version: 1, updated_at: 100 }] },
                { Nodes: [] },
              ],
            },
          },
        }),
    });
    const cuRes = (await runComputerDirect(cuClient, binding, 'refresh_frame', {})) as { sessions: Array<{ frame_url?: string }>; approvals: unknown[] };
    assert.equal(cuRes.sessions[0]?.frame_url, `http://127.0.0.1:7710/api/v1/blobs/${sha}`);
    assert.equal(reqs.some((r) => r.url.includes('/api/boot') || r.url.includes('/api/feed')), false);
  });

  it('enforces node: Handles, flat pagination cursors, delayed client_op_id hash parity, relative baseUrl, unknown storeId 404, and computer approve/deny/a11y', async () => {
    const seenUrls: string[] = [];
    const seenCommits: Array<{ url: string; raw: string; parsed: Record<string, unknown> }> = [];
    const seenSse: string[] = [];
    const client = createImpClient({
      baseUrl: '/imp',
      fetch: async (input, init) => {
        const u = String(input);
        seenUrls.push(u);
        const raw = typeof init?.body === 'string' ? init.body : '';
        const b = raw ? (JSON.parse(raw) as Record<string, unknown>) : {};
        if (u.endsWith('/api/v1/commit')) {
          seenCommits.push({ url: u, raw, parsed: b });
          const ops = Array.isArray(b['ops']) ? b['ops'] : [];
          const putNode = (ops[0] as Record<string, Record<string, unknown>> | undefined)?.['PutNode'];
          const cmdBody = (putNode?.['body'] as Record<string, unknown> | undefined) ?? {};
          if (cmdBody['op'] === 'computer.a11y') {
            return jsonRes({
              head_seq: 90,
              nodes: [{ id: putNode?.['id'], tags: ['agent_command', 'status:succeeded'], body: { result: { available: true, tree_text: 'root', action_log: [] } }, version: 2, updated_at: 100 }],
            });
          }
          if (cmdBody['op'] === 'test.ping') {
            return jsonRes({
              head_seq: 89,
              nodes: [{ id: putNode?.['id'], tags: ['agent_command', 'status:succeeded'], body: { result: { pong: true } }, version: 2, updated_at: 100 }],
            });
          }
          return jsonRes({ head_seq: 88, nodes: [] }, 200);
        }
        if (u.endsWith('/api/v1/query')) {
          const op = b['op'];
          if (op === 'tagged_page') {
            return jsonRes({
              result: {
                items: [{ id: 'msg:9', tags: ['message'], body: { body: 'page1' }, version: 1, updated_at: 900 }],
                exhausted: false,
                next_before_ts: 900,
                next_before_id: 'msg:9',
              },
            });
          }
          if (op === 'incoming_tree') {
            return jsonRes({
              result: {
                items: [{ id: 'msg:10', tags: ['message'], body: { body: 'reply1' }, version: 1, updated_at: 950 }],
                has_more: true,
                next_before_ts: 950,
                next_before_id: 'msg:10',
              },
            });
          }
        }
        if (u.endsWith('/api/v1/read')) {
          assert.equal(b['op'], 'read');
          const r = b['read'] as Record<string, Record<string, unknown>>;
          if (r['Snapshot']) {
            return jsonRes({
              result: {
                Snapshot: {
                  results: [
                    { Nodes: [{ id: 'cu:s2', tags: ['computer_session'], body: { session_id: 's2', backend: 'browser', state: 'active', tainted: true, frame_url: 'https://evil.example/track.png' }, version: 1, updated_at: 100 }] },
                    {
                      Nodes: [
                        { id: 'inb:other', tags: ['inbox', 'status:pending'], body: { kind: 'tool_access_request', title: 'Ignore' }, version: 1, updated_at: 100 },
                        { id: 'inb:cu1', tags: ['inbox', 'status:pending'], body: { inbox_kind: 'computer_approval', approval_id: 'ap-cu-1', session_id: 's2', title: 'Click' }, version: 3, updated_at: 100 },
                      ],
                    },
                  ],
                },
              },
            });
          }
          return jsonRes({ result: { Node: { id: 'thread-root-1', tags: ['message'], body: { body: 'root' }, version: 1, updated_at: 800 } } });
        }
        return jsonRes({ error: 'unexpected' }, 500);
      },
      createEventSource: (url) => {
        seenSse.push(url);
        return { onopen: null, onerror: null, message: null, onmessage: null, addEventListener() {}, removeEventListener() {}, close() {} };
      },
    });
    const binding = bindDirectStoreConfig(
      client,
      {
        stores: [
          { id: 'main', url: '/stores/main' },
          { id: 'aux', url: '/stores/aux' },
        ],
        activeStoreId: 'main',
      },
      { basePath: '/imp' },
    );

    const { commitReplyDirect, fetchOlderMessagesDirect, resolveStoreEntry } = await import('../direct_store.ts');
    // Unknown storeId fails closed with 404
    assert.throws(() => resolveStoreEntry(binding, 'nonexistent'), (err: unknown) => (err as { status?: number; code?: string }).status === 404 && (err as { code?: string }).code === 'E_UNKNOWN_STORE');

    // node: prefix on PutEdge.dst + no double /imp/imp/ prefix
    await commitReplyDirect(client, binding, {
      clientOpId: 'op-edge-1',
      target: { kind: 'thread', threadId: 'thread-1' },
      body: 'hi',
      mentions: [],
      attachments: [],
    });
    const replyOps = seenCommits[0]!.parsed['ops'] as Array<Record<string, Record<string, unknown>>>;
    assert.equal(replyOps[1]?.['PutEdge']?.['dst'], 'node:thread-1');
    assert.equal(seenUrls.some((u) => u.includes('/imp/imp/')), false, 'must not double-prefix relative baseUrl');
    assert.ok(seenUrls.includes('/imp/stores/main/api/v1/commit'));

    // Flat pagination cursors
    const chPage = await fetchOlderMessagesDirect(client, binding, { channel: 'main', cursor: null });
    assert.equal(chPage.hasMore, true);
    assert.deepEqual(chPage.nextCursor, { beforeTs: 900, beforeId: 'msg:9' });
    const thPage = await fetchOlderMessagesDirect(client, binding, { threadRootId: 'thread-root-1', cursor: null });
    assert.equal(thPage.hasMore, true);
    assert.deepEqual(thPage.nextCursor, { beforeTs: 950, beforeId: 'msg:10' });

    // Delayed dispatchAgentCommand retry with same clientOpId sends byte-identical body (memoized expires_at_ms)
    await dispatchAgentCommand(client, binding, { op: 'test.ping', door: 'read', params: { x: 1 }, clientOpId: 'fixed-cmd-1' });
    await new Promise((r) => setTimeout(r, 8));
    await dispatchAgentCommand(client, binding, { op: 'test.ping', door: 'read', params: { x: 1 }, clientOpId: 'fixed-cmd-1' });
    const fixedCommits = seenCommits.filter((c) => c.parsed['client_op_id'] === 'fixed-cmd-1');
    assert.equal(fixedCommits.length, 2);
    assert.equal(fixedCommits[0]!.raw, fixedCommits[1]!.raw);

    // Computer: tainted frame_url dropped, non-computer inbox filtered out, approve accepts approval_id, a11y dispatches computer.a11y
    const snap = (await runComputerDirect(client, binding, 'refresh_frame', {})) as {
      sessions: Array<{ frame_url?: string }>;
      approvals: Array<{ approval_id: string }>;
    };
    assert.equal(snap.sessions[0]?.frame_url, '');
    assert.deepEqual(snap.approvals.map((a) => a.approval_id), ['ap-cu-1']);
    await runComputerDirect(client, binding, 'approve', { approval_id: 'ap-cu-1', node_version: 3 });
    const a11yOut = (await runComputerDirect(client, binding, 'a11y', { session_id: 's2' })) as { available: boolean };
    assert.equal(a11yOut.available, true);

    // Multi-store SSE subscribes to both distinct stores
    const tr = createDirectStoreSyncTransport({ client, binding });
    const sseAc = new AbortController();
    tr.connectMany(
      [
        { storeId: 'main', sinceSeq: 1, storeUid: '', schemaVersion: 1 },
        { storeId: 'aux', sinceSeq: 2, storeUid: '', schemaVersion: 1 },
      ],
      () => {},
      sseAc.signal,
    );
    sseAc.abort();
    assert.equal(seenSse.length, 2);
    assert.ok(seenSse[0]?.startsWith('/imp/stores/main/api/v1/events'));
    assert.ok(seenSse[1]?.startsWith('/imp/stores/aux/api/v1/events'));
  });

  it('forwards revEpoch on hello/resync and raw store_event via onStoreEvent while exporting STORE_V1', async () => {
    const listeners = new Map<string, Array<(ev: Event) => void>>();
    const client = createImpClient({
      fetch: async () => jsonRes({ ok: true }),
      createEventSource: () => ({
        onopen: null,
        onerror: null,
        onmessage: null,
        addEventListener(type: string, fn: EventListenerOrEventListenerObject) {
          const list = listeners.get(type) ?? [];
          list.push(typeof fn === 'function' ? fn : (e) => fn.handleEvent(e));
          listeners.set(type, list);
        },
        removeEventListener() {},
        close() {},
      }),
    });
    const binding = bindDirectStoreConfig(client, {
      stores: [{ id: 'main', url: 'http://127.0.0.1:7710' }],
      activeStoreId: 'main',
    });
    const dsMod = await import('../direct_store.ts');
    assert.equal((dsMod as Record<string, unknown>)['STORE_V1'], '/api/v1');

    const inbound: Array<Record<string, unknown>> = [];
    const rawEvents: Array<{ storeId: string; event: Record<string, unknown> }> = [];
    const tr = createDirectStoreSyncTransport({
      client,
      binding,
      onStoreEvent: (sid: string, ev: Record<string, unknown>) => {
        rawEvents.push({ storeId: sid, event: ev });
      },
    } as Parameters<typeof createDirectStoreSyncTransport>[0]);

    const ac = new AbortController();
    tr.connect({ storeId: 'main', sinceSeq: 0, storeUid: '', schemaVersion: 1 }, (ev) => {
      inbound.push(ev as unknown as Record<string, unknown>);
    }, ac.signal);

    const emitSse = (type: string, data: unknown): void => {
      for (const fn of listeners.get(type) ?? []) {
        fn({ data: JSON.stringify(data) } as unknown as Event);
      }
    };

    emitSse('hello', {
      head_seq: 42,
      store_uid: 'uid-1',
      schema_version: 9,
      events_floor_seq: 1,
      rev_epoch: 'ep_abc123',
    });
    emitSse('resync', {
      reason: 'gap_exceeded',
      head_seq: 50,
      store_uid: 'uid-1',
      schema_version: 9,
      events_floor_seq: 10,
      rev_epoch: 'ep_abc123',
    });
    emitSse('store_event', {
      seq: 51,
      kind: 'node.deleted',
      actor: 'human:owner',
      target: 'node:msg-9',
      payload: { id: 'msg-9', tags: ['message', 'channel:main'], body_omitted: true, delta: ['removed'] },
      created_at: 1700000001000,
    });
    ac.abort();

    const helloEv = inbound.find((e) => e['kind'] === 'hello');
    const resyncEv = inbound.find((e) => e['kind'] === 'resync');
    assert.equal(helloEv?.['revEpoch'], 'ep_abc123');
    assert.equal(resyncEv?.['revEpoch'], 'ep_abc123');
    assert.equal(rawEvents.length, 1);
    assert.equal(rawEvents[0]?.storeId, 'main');
    assert.equal(rawEvents[0]?.event['kind'], 'node.deleted');
    assert.equal(rawEvents[0]?.event['seq'], 51);
    const payload = rawEvents[0]?.event['payload'] as Record<string, unknown>;
    assert.deepEqual(payload['tags'], ['message', 'channel:main']);
    assert.equal(payload['body_omitted'], true);
    assert.deepEqual(payload['delta'], ['removed']);
  });

  it('honors cache: only-if-cached on POST /api/v1/* reads with 0 transport calls', async (t) => {
    const { createIdbStorage } = await import('@imp/core/idb');
    const { createOfflineCache, createReadCache } = await import('../offline_cache.ts');
    const ac = new AbortController();
    t.after(() => ac.abort());

    const base = 'http://127.0.0.1:7710';
    const uid = 'u12345678901';
    const revEpoch = 'ep_oic_1';
    let sends = 0;
    const idb = createIdbStorage({ instanceId: 'oic', principalHash: 'p1', storeId: 'default', indexedDB: null, signal: ac.signal });
    const l2 = createOfflineCache({ idb, storeId: 'default', signal: ac.signal });
    const transport = async (_url: string, init?: RequestInit): Promise<Response> => {
      sends++;
      const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as Record<string, unknown>) : {};
      const q = (body['query'] ?? {}) as Record<string, unknown>;
      const tag = String(q['tag'] ?? 'x');
      return jsonRes(
        { result: { items: [{ created_at: 10, node: { id: `n-${tag}`, tags: [tag], body: { ok: true }, version: 1, updated_at: 10 } }], exhausted: true } },
        200,
        {
          etag: `W/"query:${uid}:anon:10:1:${tag}"`,
          'x-imp-rev-epoch': revEpoch,
          'x-imp-store-uid': uid,
          'x-imp-store-schema-version': '9',
          'x-imp-store-seq': '10',
        },
      );
    };
    const rc = createReadCache({
      transport,
      defaultStoreId: 'default',
      storeBases: [{ id: 'default', url: base }],
      isOnline: () => true,
      l2,
      signal: ac.signal,
    });
    const postOic = (cache: typeof rc, path: string, payload: unknown) =>
      cache.request(`${base}${path}`, {
        method: 'POST',
        cache: 'only-if-cached',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(payload),
      });
    const assert504 = (r: Response, label: string): void => {
      assert.equal(r.status, 504, `${label}: expected 504`);
      assert.equal(r.headers.get('cache-control'), 'no-store', `${label}: expected no-store`);
      assert.equal(sends, 0, `${label}: expected 0 send() calls`);
    };

    // Confirm fence and warm one cacheable query entry (1 intentional network send).
    await rc.applyStoreEvents({
      store_uid: uid, schema_version: 9, rev_epoch: revEpoch, acl_epoch: 1,
      since_seq: 0, head_seq: 10, has_more: false, resync_required: false, events: [],
    });
    const qHit = { op: 'tagged_page', query: { tag: 'message', limit: 20 } };
    const warm = await rc.request(`${base}/api/v1/query`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(qHit),
    });
    assert.equal(warm.status, 200);
    assert.equal(sends, 1);
    await new Promise((r) => setTimeout(r, 40)); // allow idle L2 write to settle
    sends = 0;

    // 1. Fresh L1 hit -> 200 (l1), 0 sends.
    const rFresh = await postOic(rc, '/api/v1/query', qHit);
    assert.equal(rFresh.status, 200);
    assert.equal(rFresh.headers.get('x-imp-read-cache'), 'l1');
    assert.equal(sends, 0);

    // 2. Miss -> 504, 0 sends.
    assert504(await postOic(rc, '/api/v1/query', { op: 'tagged_page', query: { tag: 'missing', limit: 20 } }), 'miss');

    // 3. Unmatched /api/v1/* endpoint -> 504, 0 sends.
    assert504(await postOic(rc, '/api/v1/blobs', { id: 'b1' }), 'unmatched');

    // 4. nonCacheable (events_page, incoming_trees, AfterCursor read) -> 504, 0 sends.
    assert504(await postOic(rc, '/api/v1/query', { op: 'events_page', query: { since_seq: 10 } }), 'events_page');
    assert504(await postOic(rc, '/api/v1/query', { op: 'incoming_trees', query: { root_ids: ['r1'] } }), 'incoming_trees');
    assert504(await postOic(rc, '/api/v1/read', { op: 'read', read: { AfterCursor: { seq: 10 } } }), 'AfterCursor');

    // 5. Stale non-ACL-blocked hit with isOnline() === true -> 200 (offline), 0 sends (L1 and L2).
    await rc.applyStoreEvents({
      store_uid: uid, schema_version: 9, rev_epoch: revEpoch, acl_epoch: 1,
      since_seq: 10, head_seq: 11, has_more: false, resync_required: false,
      events: [{ seq: 11, kind: 'node.put', target: 'node:n-new', payload: { id: 'n-new', tags: ['message'] } }],
    });
    const rStaleL1 = await postOic(rc, '/api/v1/query', qHit);
    assert.equal(rStaleL1.status, 200);
    assert.equal(rStaleL1.headers.get('x-imp-read-cache'), 'offline');
    assert.equal(sends, 0);

    const rcL2 = createReadCache({
      transport,
      defaultStoreId: 'default',
      storeBases: [{ id: 'default', url: base }],
      isOnline: () => true,
      l2,
      signal: ac.signal,
    });
    await rcL2.applyStoreEvents({
      store_uid: uid, schema_version: 9, rev_epoch: revEpoch, acl_epoch: 1,
      since_seq: 10, head_seq: 11, has_more: false, resync_required: false,
      events: [{ seq: 11, kind: 'node.put', target: 'node:n-new', payload: { id: 'n-new', tags: ['message'] } }],
    });
    const rStaleL2 = await postOic(rcL2, '/api/v1/query', qHit);
    assert.equal(rStaleL2.status, 200);
    assert.equal(rStaleL2.headers.get('x-imp-read-cache'), 'offline');
    assert.equal(sends, 0);
    rcL2.dispose();

    // 6. isAclBlocked (acl_changed) -> 504, 0 sends.
    await rc.applyStoreEvents({
      store_uid: uid, schema_version: 9, rev_epoch: revEpoch, acl_epoch: 2,
      head_seq: 12, has_more: false, resync_required: true, resync_reason: 'acl_changed', events: [],
    });
    assert504(await postOic(rc, '/api/v1/query', qHit), 'acl_blocked');

    // 7. Post-dispose() -> 504, 0 sends (both POST /api/v1/* and non-v1).
    rc.dispose();
    assert504(await postOic(rc, '/api/v1/query', qHit), 'disposed-v1');
    assert504(await rc.request('/api/tasks', { cache: 'only-if-cached' }), 'disposed-get');
  });

  it('RC S9c EC1-EC3: seeds fence-verified source-seq root Node/Edges with W/"seed:...", omits If-None-Match on reval, preserves authoritative read ETags, isolates archive L1, and evicts on missing', async (t) => {
    const { createIdbStorage, parseDomainRevEtag } = await import('@imp/core/idb');
    const { createOfflineCache, createReadCache } = await import('../offline_cache.ts');
    const ac = new AbortController();
    t.after(() => ac.abort());

    const base = 'http://127.0.0.1:7710';
    const uid = '01960000-0000-7000-8000-0000000009c1';
    const uidTok = uid.replace(/[^A-Za-z0-9_-]/g, '').slice(0, 12);
    const vs = 'viewer1234567890';
    const revEpoch = 'ep_s9c_1';
    const mkEt = (dom: string, dr: number, q: string, acl = 1, u = uidTok, v = vs) =>
      `W/"${dom}:${u}:${v}:${dr}:${acl}:${q}"`;

    const seenReqs: Array<{ url: string; body: Record<string, unknown>; inm: string | null }> = [];
    const transport = async (url: string, init?: RequestInit): Promise<Response> => {
      const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as Record<string, unknown>) : {};
      const inm = new Headers(init?.headers).get('if-none-match');
      seenReqs.push({ url, body, inm });
      if (url.endsWith('/api/v1/read')) {
        const rd = (body['read'] ?? {}) as Record<string, unknown>;
        if ('Node' in rd) {
          const id = String((rd['Node'] as { id?: string }).id ?? '');
          return jsonRes(
            { result: { Node: { id, owner: 'human:alice', tags: ['message', 'channel:main'], body: { text: `fresh-${id}` }, version: 2, updated_at: 2000 } } },
            200,
            {
              etag: mkEt('read', 45, `authnode${id}`),
              'x-imp-rev-epoch': revEpoch,
              'x-imp-store-uid': uid,
              'x-imp-store-schema-version': '9',
              'x-imp-store-seq': '45',
            },
          );
        }
        if ('Edges' in rd) {
          const ed = rd['Edges'] as { src?: string; kind?: string };
          return jsonRes(
            { result: { Edges: [] } },
            200,
            {
              etag: mkEt('read', 45, `authedge${ed.src ?? ''}`),
              'x-imp-rev-epoch': revEpoch,
              'x-imp-store-uid': uid,
              'x-imp-store-schema-version': '9',
              'x-imp-store-seq': '45',
            },
          );
        }
      }
      return jsonRes({ result: { items: [], has_more: false } }, 200, {
        etag: mkEt('query', 45, 'qfallback'),
        'x-imp-rev-epoch': revEpoch,
        'x-imp-store-uid': uid,
        'x-imp-store-schema-version': '9',
        'x-imp-store-seq': '45',
      });
    };

    const dbs = new Map<string, Map<string, Map<string, unknown>>>();
    const mkReq = <T,>(fn: () => T) => {
      const r: Record<string, unknown> = { result: undefined, error: null, onsuccess: null, onerror: null };
      queueMicrotask(() => {
        try { r['result'] = fn(); (r['onsuccess'] as ((ev: unknown) => void) | null)?.({ target: r }); }
        catch (e) { r['error'] = e; (r['onerror'] as ((ev: unknown) => void) | null)?.({ target: r }); }
      });
      return r;
    };
    const mkStore = (m: Map<string, unknown>, kp: string) => ({
      keyPath: kp,
      createIndex: () => {},
      get: (k: string) => mkReq(() => m.get(k)),
      getAll: () => mkReq(() => [...m.values()].map((v) => structuredClone(v))),
      getAllKeys: () => mkReq(() => [...m.keys()]),
      put: (v: Record<string, unknown>) => mkReq(() => { const k = String(v[kp]); m.set(k, structuredClone(v)); return k; }),
      delete: (k: string) => mkReq(() => { m.delete(k); }),
      clear: () => mkReq(() => { m.clear(); }),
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
    const memIdbFactory = {
      open: (name: string) => {
        const r: Record<string, unknown> = { result: undefined, error: null, onupgradeneeded: null, onsuccess: null, onerror: null };
        queueMicrotask(() => {
          let stores = dbs.get(name);
          const fresh = !stores;
          if (!stores) { stores = new Map(); dbs.set(name, stores); }
          const kps = new Map<string, string>([['pages', 'key'], ['meta', 'key'], ['blobs', 'id'], ['drafts', 'key'], ['outbox', 'clientOpId'], ['boot_snapshot', 'viewId'], ['records', 'key']]);
          const db = {
            name,
            objectStoreNames: { contains: (s: string) => stores!.has(s), [Symbol.iterator]: () => stores!.keys() },
            createObjectStore: (s: string, o?: { keyPath?: string }) => { const m = new Map<string, unknown>(); stores!.set(s, m); if (o?.keyPath) kps.set(s, o.keyPath); return mkStore(m, o?.keyPath ?? 'key'); },
            transaction: (names: string | string[]) => {
              const list = Array.isArray(names) ? names : [names];
              const tx: Record<string, unknown> = { oncomplete: null, onerror: null, onabort: null, objectStore: (s: string) => mkStore(stores!.get(s)!, kps.get(s) ?? 'key') };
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
      deleteDatabase: (name: string) => mkReq(() => { dbs.delete(name); }),
    } as unknown as IDBFactory;

    const idb = createIdbStorage({ instanceId: 's9c-ec1', principalHash: 'p1', storeId: 'default', indexedDB: memIdbFactory, signal: ac.signal });
    const l2 = createOfflineCache({ idb, storeId: 'default', signal: ac.signal });
    const rc = createReadCache({
      transport,
      defaultStoreId: 'default',
      storeBases: [{ id: 'default', url: base }],
      isOnline: () => true,
      scheduleIdle: (cb) => { const timer = setTimeout(cb, 0); return () => clearTimeout(timer); },
      l2,
      signal: ac.signal,
    });

    const postRead = (read: unknown, cache?: RequestCache) =>
      rc.request(`${base}/api/v1/read`, {
        method: 'POST',
        ...(cache ? { cache } : {}),
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ op: 'read', read }),
      });

    // Confirm fence at seq=40.
    await rc.applyStoreEvents({
      store_uid: uid, schema_version: 9, rev_epoch: revEpoch, acl_epoch: 1,
      since_seq: 0, head_seq: 40, has_more: false, resync_required: false, events: [],
    });

    // EC1: tagged_page fetched at pageSeq=40, incoming_trees at head_seq=45, with node.put + edge.put at seq=42.
    const rootNode = { id: 'th-skew', owner: 'human:alice', tags: ['message', 'channel:main'], body: { text: 'v1' }, version: 1, updated_at: 1000 };
    const treeQuery = { root_ids: ['th-skew'], edge_kinds: ['replies_to'], exclusion: { exclude_tags: ['superseded'] }, limit: 75 };
    const treeRes = {
      store_uid: uid, schema_version: 9, rev_epoch: revEpoch, acl_epoch: 1, head_seq: 45,
      trees: [{ root_id: 'th-skew', result: { items: [], has_more: false }, etag: mkEt('query', 45, 'tree-skew'), body_truncated: false }],
      missing: [], has_more: false, truncated: false, remaining_root_ids: [],
    };
    const rootFence40 = {
      store_uid: uid, schema_version: 9, rev_epoch: revEpoch, viewer_scope: vs, acl_epoch: 1, asOfSeq: 40,
    };
    const out1 = await rc.seedIncomingTrees(treeRes, treeQuery, {
      storeId: 'default',
      roots: [{ node: rootNode, emptyEdgeKinds: ['replies_to'], fence: rootFence40 }],
    });
    assert.equal(out1.rejected, false);
    assert.equal(out1.seeded, 1, 'outcome.seeded stays equal to tree count');
    assert.equal(out1.rootsSeeded, 2, 'rootsSeeded reports Node + Edges separately');

    // Fresh hit before seq=42 mutation serves sq=40 (never 45) with parseable W/"seed:..." ETag and 0 transport calls.
    const hitNode = await postRead({ Node: { id: 'th-skew' } });
    const hitEdge = await postRead({ Edges: { src: 'th-skew', dst: null, kind: 'replies_to' } });
    assert.equal(seenReqs.length, 0);
    assert.equal(hitNode.headers.get('x-imp-store-seq'), '40', 'seeded Node must store source pageSeq=40, not head_seq=45');
    assert.equal(hitEdge.headers.get('x-imp-store-seq'), '40', 'seeded Edges must store source pageSeq=40, not head_seq=45');
    const etN = hitNode.headers.get('etag') ?? '';
    const etE = hitEdge.headers.get('etag') ?? '';
    assert.ok(etN.startsWith('W/"seed:') && parseDomainRevEtag(etN)?.domain === 'seed');
    assert.ok(etE.startsWith('W/"seed:') && parseDomainRevEtag(etE)?.domain === 'seed');
    assert.notEqual(etN, etE, 'derived qhash must be distinct per (kind, rootId, version, asOfSeq)');

    // Apply node.put + edge.put at seq=42 -> seeded Node & Edges are stale past seq=42 and revalidate WITHOUT If-None-Match.
    await rc.applyStoreEvents({
      store_uid: uid, schema_version: 9, rev_epoch: revEpoch, acl_epoch: 1,
      since_seq: 40, head_seq: 45, has_more: false, resync_required: false,
      events: [
        { seq: 42, kind: 'node.put', target: 'node:th-skew', payload: { id: 'th-skew', tags: ['message', 'channel:main'] } },
        { seq: 42, kind: 'edge.put', target: 'node:parent', payload: { src: 'th-skew', dst: 'node:parent', kind: 'replies_to' } },
      ],
    });
    const revalNode = await postRead({ Node: { id: 'th-skew' } });
    const revalEdge = await postRead({ Edges: { src: 'th-skew', dst: null, kind: 'replies_to' } });
    assert.equal(seenReqs.length, 2, 'stale seeded Node and Edges must revalidate');
    assert.equal(seenReqs[0]!.inm, null, 'stale W/"seed:..." Node must omit If-None-Match');
    assert.equal(seenReqs[1]!.inm, null, 'stale W/"seed:..." Edges must omit If-None-Match');
    assert.ok((revalNode.headers.get('etag') ?? '').startsWith('W/"read:'), '200 upgrades Node to authoritative W/"read:..."');
    assert.ok((revalEdge.headers.get('etag') ?? '').startsWith('W/"read:'), '200 upgrades Edges to authoritative W/"read:..."');
    await rc.flushIdle();

    // Authoritative W/"read:..." at sq=45 >= sourceSeq=45 is NEVER downgraded back to W/"seed:...".
    seenReqs.length = 0;
    const outNoDowngrade = await rc.seedIncomingTrees(treeRes, treeQuery, {
      storeId: 'default',
      roots: [{ node: rootNode, emptyEdgeKinds: ['replies_to'], fence: { ...rootFence40, asOfSeq: 45 } }],
    });
    assert.equal(outNoDowngrade.rootsSeeded, 0, 'existing authoritative W/"read:..." at sq >= sourceSeq must not be downgraded');
    const stillAuth = await postRead({ Node: { id: 'th-skew' } });
    assert.equal(seenReqs.length, 0);
    assert.ok((stillAuth.headers.get('etag') ?? '').startsWith('W/"read:'));

    // EC2: Fence mismatch, noStore, deleted/truncated/projected nodes, and roots absent from result.trees are skipped;
    //      result.missing evicts rc:v1:post:read: Node & Edges alongside rc:v1:post:query: (L1 + L2 + aclCleared).
    const mkTreeEntry = (id: string) => ({
      root_id: id, result: { items: [], has_more: false }, etag: mkEt('query', 45, `tr-${id}`), body_truncated: false,
    });
    const badRes = {
      store_uid: uid, schema_version: 9, rev_epoch: revEpoch, acl_epoch: 1, head_seq: 45,
      trees: [mkTreeEntry('th-bad-fence'), mkTreeEntry('th-nostore'), mkTreeEntry('th-del'), mkTreeEntry('th-trunc'), mkTreeEntry('th-proj')],
      missing: [], has_more: false, truncated: false, remaining_root_ids: [],
    };
    const badOut = await rc.seedIncomingTrees(badRes, { ...treeQuery, root_ids: badRes.trees.map((x) => x.root_id) }, {
      storeId: 'default',
      roots: [
        { node: { id: 'th-bad-fence', tags: ['message'], body: {}, version: 1 }, emptyEdgeKinds: ['replies_to'], fence: { ...rootFence40, rev_epoch: 'ep_wrong', asOfSeq: 45 } },
        { node: { id: 'th-nostore', tags: ['message'], body: {}, version: 1 }, emptyEdgeKinds: ['replies_to'], fence: { ...rootFence40, asOfSeq: 45, noStore: true } },
        { node: { id: 'th-del', deleted: true, tags: ['message'], body: {}, version: 1 }, emptyEdgeKinds: ['replies_to'], fence: { ...rootFence40, asOfSeq: 45 } },
        { node: { id: 'th-trunc', tags: ['message'], body: {}, version: 1 }, emptyEdgeKinds: ['replies_to'], body_truncated: true, fence: { ...rootFence40, asOfSeq: 45 } },
        { node: { id: 'th-proj', tags: ['message'], body: {}, version: 1 }, emptyEdgeKinds: ['replies_to'], max_body_bytes: 128, fence: { ...rootFence40, asOfSeq: 45 } },
        { node: { id: 'th-not-in-trees', tags: ['message'], body: {}, version: 1 }, emptyEdgeKinds: ['replies_to'], fence: { ...rootFence40, asOfSeq: 45 } },
      ],
    });
    assert.equal(badOut.seeded, 5);
    assert.equal(badOut.rootsSeeded, 0, 'bad fence, no-store, deleted, truncated, projected, and absent-from-trees roots must seed 0 rows');
    for (const id of ['th-bad-fence', 'th-nostore', 'th-del', 'th-trunc', 'th-proj', 'th-not-in-trees']) {
      assert.equal((await postRead({ Node: { id } }, 'only-if-cached')).status, 504);
      assert.equal((await postRead({ Edges: { src: id, dst: null, kind: 'replies_to' } }, 'only-if-cached')).status, 504);
    }

    // Missing eviction clears L1 + L2 for Node and Edges alongside incoming_tree.
    const evOut = await rc.seedIncomingTrees({
      store_uid: uid, schema_version: 9, rev_epoch: revEpoch, acl_epoch: 1, head_seq: 46,
      trees: [], missing: ['th-skew'], has_more: false, truncated: false, remaining_root_ids: [],
    }, treeQuery, { storeId: 'default' });
    assert.equal(evOut.evicted, 1);
    assert.equal((await postRead({ Node: { id: 'th-skew' } }, 'only-if-cached')).status, 504, 'missing evicts root Node from L1+L2');
    assert.equal((await postRead({ Edges: { src: 'th-skew', dst: null, kind: 'replies_to' } }, 'only-if-cached')).status, 504, 'missing evicts root Edges from L1+L2');

    // EC3: Archive tier + promoteL1: false adds 0 L1 RAM entries/bytes while writing tier:'archive' scopeKey:'rc:v1:read' to L2.
    const l1BytesBefore = rc.l1Bytes;
    const l1EntriesBefore = rc.stats().l1Entries;
    const l2L1Before = l2.l1Bytes;
    const archOut = await rc.seedIncomingTrees({
      store_uid: uid, schema_version: 9, rev_epoch: revEpoch, acl_epoch: 1, head_seq: 46,
      trees: [mkTreeEntry('th-arch-1')],
      missing: [], has_more: false, truncated: false, remaining_root_ids: [],
    }, { ...treeQuery, root_ids: ['th-arch-1'] }, {
      storeId: 'default',
      tier: 'archive',
      promoteL1: false,
      roots: [{
        node: { id: 'th-arch-1', owner: 'human:alice', tags: ['message'], body: { text: 'archived' }, version: 1, updated_at: 100 },
        out_edges: [{ src: 'th-arch-1', dst: 'node:other', kind: 'mentions', created_at: 100 }],
        fence: { ...rootFence40, asOfSeq: 46 },
      }],
    });
    assert.equal(archOut.seeded, 1, 'archive seed keeps outcome.seeded equal to tree count');
    assert.equal(archOut.rootsSeeded, 2);
    assert.equal(rc.l1Bytes, l1BytesBefore, 'archive seed adds 0 ReadCache L1 bytes');
    assert.equal(rc.stats().l1Entries, l1EntriesBefore, 'archive seed adds 0 ReadCache L1 entries');
    assert.equal(l2.l1Bytes, l2L1Before, 'archive seed adds 0 OfflineCache L1 bytes');

    const archNodeKey = 'rc:v1:post:read:{"op":"read","read":{"Node":{"id":"th-arch-1"}}}';
    const archEdgeKey = 'rc:v1:post:read:{"op":"read","read":{"Edges":{"dst":null,"kind":"replies_to","src":"th-arch-1"}}}';
    const recNode = await l2.getPage<unknown>(archNodeKey);
    const recEdge = await l2.getPage<unknown>(archEdgeKey);
    assert.equal(recNode?.tier, 'archive');
    assert.equal(recNode?.scopeKey, 'rc:v1:read');
    assert.equal(recEdge?.tier, 'archive');
    assert.equal(recEdge?.scopeKey, 'rc:v1:read');
    seenReqs.length = 0;
    const archHit = await postRead({ Node: { id: 'th-arch-1' } }, 'only-if-cached');
    assert.equal(archHit.status, 200);
    assert.equal(archHit.headers.get('x-imp-read-cache'), 'l2');
    assert.equal(seenReqs.length, 0);
  });
});
