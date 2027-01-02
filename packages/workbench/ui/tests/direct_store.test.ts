// Unit tests for packages/workbench/ui Direct-Store (Option B 6-primitive) adapter.
import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '..', '..', '..', '..');

let approvalsResolveCount = 0;
let directStoreOpsResolveCount = 0;
let hostStoreResolveCount = 0;
let confirmGateResolveCount = 0;
registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme') {
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      if (sub === 'host/store') hostStoreResolveCount += 1;
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/core', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '');
      if (sub === 'confirm_gate') confirmGateResolveCount += 1;
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/components', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const base = specifier.endsWith('.js') ? specifier.slice(0, -3) : !extname(specifier) ? specifier : '';
      if (base) {
        const candidate = resolve(dirname(fileURLToPath(context.parentURL)), `${base}.ts`);
        if (existsSync(candidate)) {
          if (candidate === resolve(HERE, '..', 'approvals.ts')) approvalsResolveCount += 1;
          if (candidate === resolve(HERE, '..', 'direct_store_ops.ts')) directStoreOpsResolveCount += 1;
          return nextResolve(pathToFileURL(candidate).href, context);
        }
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
  fetchProviderSetupDirect,
  getDirectStoreBinding,
  handleDirectStoreAuthExpired,
  loadStoreConfigJson,
  parseStoreConfigJson,
  resolveWorkbenchDirectStore,
  runComputerDirect,
  storeFetch,
} = await import('../direct_store.ts');
const { clearSwCachesAndReload, createHttpWorkbenchBackend } = await import('../shell.ts');
const coldBootResolves = {
  directStoreOps: directStoreOpsResolveCount,
  hostStore: hostStoreResolveCount,
  confirmGate: confirmGateResolveCount,
};
const { createHttpProviderSetupApi } = await import('../provider_onboarding.ts');
const { createHttpVersionsApi } = await import('../versions.ts');

function jsonRes(body: unknown, status = 200, headers: Record<string, string> = {}): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json', ...headers },
  });
}

describe('workbench Direct-Store adapter (Option B)', () => {
  it('keeps direct_store_ops, host/store, and confirm_gate off cold shell + Direct-Store boot reads', async () => {
    assert.deepEqual(coldBootResolves, { directStoreOps: 0, hostStore: 0, confirmGate: 0 });
    assert.equal(existsSync(resolve(HERE, '..', 'direct_store_ops.ts')), true, 'direct_store_ops.ts must exist');
    const { fetchSettingsValuesDirect, syncShellNavRail } = await import('../direct_store.ts');
    const client = createImpClient({
      fetch: async () => jsonRes({
        result: {
          Snapshot: {
            results: [
              { Node: { id: 'policy:store.settings', version: 1, body: {} } },
              { Nodes: [] },
              { Node: null },
              { Nodes: [] },
            ],
          },
        },
      }, 200, { 'x-imp-store-seq': '5' }),
    });
    const binding = bindDirectStoreConfig(client, { stores: [{ id: 'main', url: '/stores/main' }] });
    const vals = await fetchSettingsValuesDirect(client, binding);
    const ac = new AbortController();
    await syncShellNavRail(
      client,
      binding,
      ac.signal,
      () => false,
      null,
      { hintKey: 'imp.nav', layout: { peek: () => null }, applyConfigured: () => false },
      { desktopCollapsed: { peek: () => false }, setDesktopCollapsed: () => {} },
      { peek: () => null, value: null },
      () => {},
      (fn) => fn(),
      Promise.resolve(),
      { s: (vals.values['ui'] as Record<string, unknown> | undefined)?.['nav_rail'] },
    );
    let offlineHits = 0;
    await clearSwCachesAndReload({ offline: true, onOffline: () => { offlineHits += 1; }, reload: () => { throw new Error('unexpected reload'); } });
    assert.equal(offlineHits, 1);
    assert.equal(directStoreOpsResolveCount, 0, 'cold settings + no-op nav sync + offline reload must not load direct_store_ops');
    assert.equal(hostStoreResolveCount, 0, 'cold Direct-Store boot must not load @imp/core/host/store');

    // First non-boot commit lazily resolves direct_store_ops.ts once (still without host/store).
    const bad = await directStoreCommit(client, binding, { ops: [], clientOpId: '..' });
    assert.equal(bad.ok, false);
    assert.equal(bad.kind, 'validation');
    assert.equal(directStoreOpsResolveCount, 1);
    assert.equal(hostStoreResolveCount, 0);

    // ui_construct SSE frames parse lastEventId synchronously via @imp/core/host/client
    // without pulling @imp/core/host/store.
    const sseListeners = new Map<string, Array<(ev: MessageEvent) => void>>();
    const sseClient = {
      ...client,
      openSse: () => ({
        onopen: null,
        onerror: null,
        addEventListener: (t: string, fn: (ev: MessageEvent) => void) => {
          const list = sseListeners.get(t) ?? [];
          list.push(fn);
          sseListeners.set(t, list);
        },
        removeEventListener: () => {},
        close: () => {},
      }) as never,
    };
    const backend = createHttpWorkbenchBackend(sseClient, false);
    const seen: Array<{ id: unknown; seq: number | undefined }> = [];
    backend.subscribeEvents({
      onOpen: () => {},
      onError: () => {},
      onEvent: (ev) => {
        if (ev.kind === 'ui_construct') seen.push({ id: ev.payload?.['id'], seq: ev.seq });
      },
    }, ac.signal);
    for (const fn of sseListeners.get('ui_construct') ?? []) {
      fn({ data: JSON.stringify({ id: 'first', store_id: 'alpha' }), lastEventId: 'alpha.ua.4' } as MessageEvent);
      fn({ data: JSON.stringify({ id: 'second' }), lastEventId: '' } as MessageEvent);
      fn({ data: JSON.stringify({ id: 'third' }), lastEventId: ' 9 ' } as MessageEvent);
    }
    assert.deepEqual(seen, [
      { id: 'first', seq: 4 },
      { id: 'second', seq: undefined },
      { id: 'third', seq: 9 },
    ]);
    assert.equal(hostStoreResolveCount, 0);
    ac.abort();
  });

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

    // Timed-out dispatchAgentCommand surfaces a human-readable message, never raw `cmd:<id>`.
    const stallClient = createImpClient({
      fetch: async (input) => {
        const u = String(input);
        if (u.endsWith('/api/v1/commit')) return jsonRes({ ok: true, head_seq: 30 });
        return jsonRes({
          result: { Node: { id: 'cmd:stall-1', tags: ['agent_command', 'status:queued'], owner: 'human:owner', body: { op: 'cloud.health' }, version: 1, updated_at: 1 } },
        });
      },
    });
    const stallBinding = bindDirectStoreConfig(stallClient, { stores: [{ id: 'default', url: 'http://127.0.0.1:7710' }] });
    await assert.rejects(
      () => dispatchAgentCommand(stallClient, stallBinding, {
        op: 'cloud.health',
        door: 'read',
        params: {},
        targetActor: 'agent:lead',
        clientOpId: 'stall-1',
        waitTimeoutMs: 500,
      }),
      (e: unknown) => {
        const err = e as Error & {
          code?: string; status?: number; commandId?: string;
          commandStatus?: string; targetActor?: string; waitTimeoutMs?: number;
        };
        return err.code === 'E_COMMAND_TIMEOUT'
          && err.status === 504
          && err.commandId === 'cmd:stall-1'
          && err.commandStatus === 'queued'
          && err.targetActor === 'agent:lead'
          && err.waitTimeoutMs === 500
          && err.message.includes('cloud.health')
          && err.message.includes('timed out')
          && !err.message.includes('cmd:');
      },
    );

    // dispatchAgentCommand forwards timeoutMs and surfaces error.details.logs + commandId on failure.
    let failCommitBody: Record<string, unknown> | null = null;
    const failClient = createImpClient({
      fetch: async (input, init) => {
        const u = String(input);
        if (u.endsWith('/api/v1/commit')) {
          failCommitBody = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
          return jsonRes({ ok: true, head_seq: 31 });
        }
        return jsonRes({
          result: {
            Node: {
              id: 'cmd:fail-logs-1',
              tags: ['agent_command', 'status:failed'],
              owner: 'human:owner',
              body: {
                op: 'upgrade.apply',
                error: {
                  code: 'E_HANDLER_FAILED',
                  message: 'checksum mismatch',
                  details: { logs: ['[staging] probing v0.0.2716', '[failed] checksum mismatch'] },
                },
              },
              version: 4,
              updated_at: 2,
            },
          },
        });
      },
    });
    const failBinding = bindDirectStoreConfig(failClient, { stores: [{ id: 'default', url: 'http://127.0.0.1:7710' }] });
    await assert.rejects(
      () => dispatchAgentCommand(failClient, failBinding, {
        op: 'upgrade.apply',
        door: 'one_way',
        params: { target_rev: '0.0.2716', force: false },
        targetActor: 'agent:lead',
        approval: { approvedBy: 'human:owner' },
        clientOpId: 'fail-logs-1',
        timeoutMs: 300_000,
        ttlMs: 300_000,
      }),
      (e: unknown) => {
        const err = e as Error & { code?: string; status?: number; commandId?: string; logs?: string[] };
        return err.code === 'E_HANDLER_FAILED'
          && err.status === 500
          && err.commandId === 'cmd:fail-logs-1'
          && Array.isArray(err.logs)
          && err.logs.length === 2
          && err.logs[1] === '[failed] checksum mismatch';
      },
    );
    const failOps = (failCommitBody as unknown as { ops: Array<{ PutNode?: { body: Record<string, unknown> } }> }).ops;
    assert.equal(failOps[1]?.PutNode?.body['timeout_ms'], 300_000);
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
          if (rd?.Nodes?.tags?.includes('plugin_setup')) {
            return jsonRes({
              result: {
                Nodes: [
                  {
                    id: 'plugin_setup:gemini',
                    owner: 'agent:lead',
                    tags: ['plugin_setup', 'system'],
                    body: { plugin: 'gemini', enabled: false, has_setup: true, is_harness_provider: true, state: 'needs_secret', badge: 'Needs key', summary: 'Needs GEMINI_API_KEY' },
                    version: 1,
                    updated_at: 100,
                  },
                  {
                    id: 'plugin_setup:spoof_owner',
                    owner: 'agent:peer',
                    tags: ['plugin_setup', 'system'],
                    body: { plugin: 'spoof_owner', enabled: true, has_setup: true, is_harness_provider: true, state: 'ready' },
                    version: 1,
                    updated_at: 100,
                  },
                  {
                    id: 'note:spoof_id',
                    owner: 'agent:lead',
                    tags: ['plugin_setup', 'system'],
                    body: { plugin: 'spoof_id', enabled: true, has_setup: true, is_harness_provider: true, state: 'ready' },
                    version: 1,
                    updated_at: 100,
                  },
                  {
                    id: 'plugin_setup:mismatch',
                    owner: 'agent:lead',
                    tags: ['plugin_setup', 'system'],
                    body: { plugin: 'other', enabled: true, has_setup: true, is_harness_provider: true, state: 'ready' },
                    version: 1,
                    updated_at: 100,
                  },
                ],
              },
            });
          }
          if (rd?.Node?.id === 'system:host_seal_key') {
            return jsonRes({ result: { Node: null } });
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
      assert.deepEqual(setup.plugins.map((p) => p.plugin), ['gemini'], 'rejects spoofed owner, id prefix, and mismatched plugin_setup nodes');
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

    // Initial `hello` with `sinceSeq: 0` lifts `eventsFloorSeq` to `head_seq`; once an event
    // has been seen (`Last-Event-ID` active), a subsequent `hello` preserves the server floor.
    assert.equal(inbound.find((e) => e['kind'] === 'hello')?.['eventsFloorSeq'], 42);
    emitSse('hello', {
      head_seq: 55,
      store_uid: 'uid-1',
      schema_version: 9,
      events_floor_seq: 10,
      rev_epoch: 'ep_abc123',
    });
    assert.equal(inbound.filter((e) => e['kind'] === 'hello')[1]?.['eventsFloorSeq'], 10);

    // Non-core SSE resync reasons (e.g. `acl_changed`) normalize to `gap_exceeded` so `createState`
    // re-reads active queries without bumping `storeEpoch` or misclassifying as `schema_changed`.
    const resyncBefore = inbound.filter((e) => e['kind'] === 'resync').length;
    for (const reason of ['acl_changed', 'unknown_reason', '', 'store_changed', 'schema_changed', 'cursor_ahead']) {
      emitSse('resync', {
        reason,
        head_seq: 56,
        store_uid: 'uid-1',
        schema_version: 9,
        events_floor_seq: 10,
        rev_epoch: 'ep_abc123',
      });
    }
    assert.deepEqual(
      inbound.filter((e) => e['kind'] === 'resync').slice(resyncBefore).map((e) => e['reason']),
      ['gap_exceeded', 'gap_exceeded', 'gap_exceeded', 'store_changed', 'schema_changed', 'cursor_ahead'],
    );

    // `node.tags_added` / `node.tags_removed` translate to `set_tags` SyncDeltaOps (matching host/store.ts).
    emitSse('store_event', {
      seq: 52,
      kind: 'node.tags_removed',
      actor: 'human:owner',
      target: 'task-c3',
      payload: { id: 'task-c3', delta: ['sprint'], tags: ['status:todo', 'task'], version: 2 },
      created_at: 1700000002000,
    });
    const tagDelta = inbound.find((e) => e['kind'] === 'delta' && e['lastSeq'] === 52);
    assert.deepEqual(tagDelta?.['ops'], [{
      kind: 'set_tags',
      id: 'task-c3',
      tags: ['status:todo', 'task'],
      delta: ['sprint'],
      version: 2,
      updated_at: 1700000002000,
    }]);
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

  it('guards TableQuery/TableGet via /api/v1/table_revs per storeId with coalescing, TTL/SSE re-probe, revs:null fallthrough, and error propagation', async () => {
    const revCalls: Array<{ store: string; tables: string[] }> = [];
    const readCalls: Array<{ store: string; body: Record<string, unknown> }> = [];
    const listenersByUrl = new Map<string, Map<string, Array<(ev: Event) => void>>>();
    const presentByStore: Record<string, Set<string>> = {
      main: new Set<string>(),
      aux: new Set<string>(['agents']),
    };
    let mode: 'normal' | 'null_revs' | 'err_401' | 'err_403' | 'err_500' = 'normal';
    let releaseProbe: (() => void) | null = null;
    let holdFirstProbe = false;
    let nowMs = 1_000_000;

    const client = createImpClient({
      fetch: async (input, init) => {
        const u = String(input);
        const store = u.includes('/stores/aux/') ? 'aux' : 'main';
        const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as Record<string, unknown>) : {};
        if (u.endsWith('/api/v1/table_revs')) {
          const tables = Array.isArray(body['tables']) ? (body['tables'] as string[]) : [];
          revCalls.push({ store, tables });
          if (holdFirstProbe) {
            holdFirstProbe = false;
            await new Promise<void>((resolve) => { releaseProbe = resolve; });
          }
          if (mode === 'err_401') return jsonRes({ error: 'unauthorized' }, 401);
          if (mode === 'err_403') return jsonRes({ error: 'forbidden', code: 'E_FORBIDDEN' }, 403);
          if (mode === 'err_500') return jsonRes({ error: 'backend boom' }, 500);
          if (mode === 'null_revs') return jsonRes({ revs: null }, 200, { 'x-imp-store-seq': '12' });
          const revs: Record<string, number> = {};
          for (const t of tables) {
            if (presentByStore[store]?.has(t)) revs[t] = 3;
          }
          return jsonRes({ revs }, 200, {
            'x-imp-store-seq': '12',
            'x-imp-store-uid': `uid-${store}`,
            'x-imp-store-schema-version': '9',
          });
        }
        if (u.endsWith('/api/v1/read')) {
          readCalls.push({ store, body });
          const rd = body['read'] as Record<string, Record<string, unknown>>;
          if (rd['TableQuery']) {
            const tbl = String(rd['TableQuery']['table']);
            if (mode === 'normal' && !presentByStore[store]?.has(tbl)) {
              return jsonRes({ error: `table '${tbl}' is not registered; call ensure_table first`, code: 'E_VALIDATION' }, 400);
            }
            return jsonRes(
              { result: { TableRows: [{ columns: { id: { Text: `${store}-${tbl}-1` } }, version: 1 }] } },
              200,
              { 'x-imp-store-seq': '20' },
            );
          }
          if (rd['TableGet']) {
            const tbl = String(rd['TableGet']['table']);
            if (mode === 'normal' && !presentByStore[store]?.has(tbl)) {
              return jsonRes({ error: `table '${tbl}' is not registered; call ensure_table first`, code: 'E_VALIDATION' }, 400);
            }
            return jsonRes(
              { result: { TableRow: { columns: { id: { Text: `${store}-${tbl}-pk` } }, version: 2 } } },
              200,
              { 'x-imp-store-seq': '21' },
            );
          }
        }
        return jsonRes({ error: `unexpected ${u}` }, 500);
      },
      createEventSource: (url) => {
        const map = new Map<string, Array<(ev: Event) => void>>();
        listenersByUrl.set(url, map);
        return {
          onopen: null,
          onerror: null,
          onmessage: null,
          addEventListener(type: string, fn: EventListenerOrEventListenerObject) {
            const arr = map.get(type) ?? [];
            arr.push(typeof fn === 'function' ? fn : (e) => fn.handleEvent(e));
            map.set(type, arr);
          },
          removeEventListener() {},
          close() {},
        };
      },
    });
    const binding = bindDirectStoreConfig(client, {
      stores: [
        { id: 'main', url: '/stores/main' },
        { id: 'aux', url: '/stores/aux' },
      ],
      activeStoreId: 'main',
    });

    const tr = createDirectStoreSyncTransport({ client, binding, now: () => nowMs });
    const ac = new AbortController();

    // 1. Concurrent reads for absent 'agents' on 'main' coalesce into 1 table_revs probe and 0 TableQuery calls.
    holdFirstProbe = true;
    const p1 = tr.read('main', { kind: 'table', table: 'agents' }, ac.signal);
    const p2 = tr.read('main', { kind: 'table_get', table: 'agents', pk: 'a1' }, ac.signal);
    await new Promise((r) => setTimeout(r, 5));
    releaseProbe?.();
    const [r1, r2] = await Promise.all([p1, p2]);
    assert.deepEqual(r1.items, []);
    assert.equal(r1.totalExact, 0);
    assert.deepEqual(r2.items, []);
    assert.equal(r2.totalExact, 0);
    assert.equal(readCalls.length, 0, 'absent table must issue 0 TableQuery/TableGet calls');
    assert.equal(revCalls.filter((c) => c.store === 'main' && c.tables.includes('agents')).length, 1, 'concurrent probes must coalesce');

    // Absent 'config' on 'main' also returns empty rows with 0 TableQuery calls.
    const rCfg = await tr.read('main', { kind: 'table', table: 'config' }, ac.signal);
    assert.deepEqual(rCfg.items, []);
    assert.equal(readCalls.length, 0);

    // 2. Multi-store isolation: 'agents' present on 'aux' still reads from 'aux' while cached absent on 'main'.
    const rAux = await tr.read('aux', { kind: 'table', table: 'agents' }, ac.signal);
    assert.equal(rAux.items.length, 1);
    assert.equal(rAux.items[0]?.fields['id'], 'aux-agents-1');
    assert.equal(readCalls.length, 1);

    // 3. Within TTL, absent 'agents' on 'main' serves empty without re-probing.
    const revCountBefore = revCalls.length;
    const rCachedAbsent = await tr.read('main', { kind: 'table', table: 'agents' }, ac.signal);
    assert.deepEqual(rCachedAbsent.items, []);
    assert.equal(revCalls.length, revCountBefore);

    // 4. After >5s TTL, newly registered 'agents' on 'main' is discovered and queried.
    presentByStore['main']!.add('agents');
    nowMs += 5_500;
    const rNowPresent = await tr.read('main', { kind: 'table', table: 'agents' }, ac.signal);
    assert.equal(rNowPresent.items.length, 1);
    assert.equal(rNowPresent.items[0]?.fields['id'], 'main-agents-1');

    // 5. SSE invalidation: absent 'config' & 'models' invalidate immediately on resync & table.* events before TTL expires.
    const sseAc = new AbortController();
    tr.connect({ storeId: 'main', sinceSeq: 0, storeUid: '', schemaVersion: 9 }, () => {}, sseAc.signal);
    const rCfgStillAbsent = await tr.read('main', { kind: 'table', table: 'config' }, ac.signal);
    const rModelsAbsent = await tr.read('main', { kind: 'table', table: 'models' }, ac.signal);
    assert.deepEqual(rCfgStillAbsent.items, []);
    assert.deepEqual(rModelsAbsent.items, []);
    const mainEntry = [...listenersByUrl.entries()].find(([u]) => u.startsWith('/stores/main/api/v1/events'));
    assert.ok(mainEntry, 'expected SSE subscription for main store');
    presentByStore['main']!.add('config');
    for (const fn of mainEntry[1].get('resync') ?? []) {
      fn({ data: JSON.stringify({ reason: 'gap_exceeded', head_seq: 30, store_uid: 'uid-main', schema_version: 9, events_floor_seq: 1 }) } as unknown as Event);
    }
    const rCfgAfterResync = await tr.read('main', { kind: 'table', table: 'config' }, ac.signal);
    assert.equal(rCfgAfterResync.items.length, 1);
    assert.equal(rCfgAfterResync.items[0]?.fields['id'], 'main-config-1');

    // Re-cache 'models' as absent, then emit table.put for 'models' and confirm immediate pickup without advancing clock.
    assert.deepEqual((await tr.read('main', { kind: 'table', table: 'models' }, ac.signal)).items, []);
    presentByStore['main']!.add('models');
    for (const fn of mainEntry[1].get('store_event') ?? []) {
      fn({ data: JSON.stringify({ seq: 31, kind: 'table.put', target: 'table:models:m1', payload: { table: 'models' }, created_at: 1000 }) } as unknown as Event);
    }
    const rModelsAfterEvent = await tr.read('main', { kind: 'table', table: 'models' }, ac.signal);
    assert.equal(rModelsAfterEvent.items.length, 1);
    assert.equal(rModelsAfterEvent.items[0]?.fields['id'], 'main-models-1');
    sseAc.abort();

    // 5b. AbortError propagates and never poisons absent cache.
    const abortAc = new AbortController();
    abortAc.abort(new DOMException('Aborted', 'AbortError'));
    await assert.rejects(() => tr.read('main', { kind: 'table', table: 'unprobed_tbl' }, abortAc.signal), (e: unknown) => (e as Error)?.name === 'AbortError');
    presentByStore['main']!.add('unprobed_tbl');
    const rAfterAbort = await tr.read('main', { kind: 'table', table: 'unprobed_tbl' }, ac.signal);
    assert.equal(rAfterAbort.items.length, 1);

    // 5c. Nested snapshot of absent tables short-circuits with 0 /api/v1/read calls.
    const readsBeforeSnap = readCalls.length;
    const rSnapAbsent = await tr.read('main', {
      kind: 'snapshot',
      reads: [
        { kind: 'table', table: 'ghost_a' },
        { kind: 'snapshot', reads: [{ kind: 'table_get', table: 'ghost_b', pk: 'k1' }] },
      ],
    }, ac.signal);
    assert.equal(readCalls.length, readsBeforeSnap);
    assert.equal(rSnapAbsent.results[0]?.kind, 'table');
    if (rSnapAbsent.results[0]?.kind === 'table') assert.deepEqual(rSnapAbsent.results[0].items, []);
    assert.equal(rSnapAbsent.results[1]?.kind, 'snapshot');
    if (rSnapAbsent.results[1]?.kind === 'snapshot' && rSnapAbsent.results[1].results[0]?.kind === 'table') {
      assert.deepEqual(rSnapAbsent.results[1].results[0].items, []);
    }

    // 6. revs === null falls through directly to TableQuery.
    const trNull = createDirectStoreSyncTransport({ client, binding, now: () => nowMs });
    mode = 'null_revs';
    const rFallback = await trNull.read('main', { kind: 'table', table: 'legacy_tbl' }, ac.signal);
    assert.equal(rFallback.items.length, 1);
    assert.equal(rFallback.items[0]?.fields['id'], 'main-legacy_tbl-1');

    // 7. 401/403/500 reject and are never cached as absent (401 latches authPaused until resumeAuth).
    const trErr = createDirectStoreSyncTransport({ client, binding, now: () => nowMs });
    mode = 'err_401';
    await assert.rejects(() => trErr.read('main', { kind: 'table', table: 'secret_tbl' }, ac.signal), (e: unknown) => (e as { status?: number }).status === 401);
    trErr.resumeAuth();
    mode = 'err_403';
    await assert.rejects(() => trErr.read('main', { kind: 'table', table: 'secret_tbl' }, ac.signal), (e: unknown) => (e as { status?: number }).status === 403);
    mode = 'err_500';
    await assert.rejects(() => trErr.read('main', { kind: 'table', table: 'secret_tbl' }, ac.signal), (e: unknown) => (e as { status?: number }).status === 500);
    // Subsequent healthy probe is not poisoned by prior errors.
    mode = 'normal';
    presentByStore['main']!.add('secret_tbl');
    const rRecovered = await trErr.read('main', { kind: 'table', table: 'secret_tbl' }, ac.signal);
    assert.equal(rRecovered.items.length, 1);
    assert.equal(rRecovered.items[0]?.fields['id'], 'main-secret_tbl-1');
  });

  it('passes max_body_bytes on node/nodes/snapshot transport reads and strips omitBody dotted paths without mutating unrelated keys', async () => {
    const readPayloads: Array<Record<string, unknown>> = [];
    const bigPrompt = 'x'.repeat(20_000);
    const client = createImpClient({
      fetch: async (input, init) => {
        const u = String(input);
        const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as Record<string, unknown>) : {};
        if (u.endsWith('/api/v1/read')) {
          readPayloads.push(body);
          const rd = body['read'] as Record<string, unknown>;
          const maxBytes = typeof body['max_body_bytes'] === 'number' ? body['max_body_bytes'] : 16_384;
          const makeBody = () => {
            const full = {
              role: 'pm',
              keep_alive: true,
              spec: {
                role: 'pm',
                model: 'gemini-2.5-pro',
                prompt: bigPrompt,
                system_prompt: 'secret-sys',
                nested: { drop_me: 'gone', keep_me: 'stay' },
              },
              other: { intact: 42 },
            };
            const bytes = JSON.stringify(full).length;
            return bytes > maxBytes ? { body_truncated: true, body_bytes: bytes } : full;
          };
          if (rd['Node']) {
            return jsonRes({
              result: {
                Node: { id: 'agent:pm-large', tags: ['actor', 'agent'], owner: 'host', body: makeBody(), version: 4, updated_at: 1000 },
              },
            }, 200, { 'x-imp-store-seq': '30' });
          }
          if (rd['Nodes']) {
            return jsonRes({
              result: {
                Nodes: [
                  { id: 'agent:pm-large', tags: ['actor', 'agent'], owner: 'host', body: makeBody(), version: 4, updated_at: 1000 },
                ],
              },
            }, 200, { 'x-imp-store-seq': '31' });
          }
          if (rd['Snapshot']) {
            return jsonRes({
              result: {
                Snapshot: {
                  seq: 32,
                  results: [
                    { Node: { id: 'agent:pm-large', tags: ['actor', 'agent'], owner: 'host', body: makeBody(), version: 4, updated_at: 1000 } },
                  ],
                },
              },
            }, 200, { 'x-imp-store-seq': '32' });
          }
        }
        return jsonRes({ error: 'unexpected' }, 500);
      },
    });
    const binding = bindDirectStoreConfig(client, { stores: [{ id: 'main', url: 'http://127.0.0.1:7710' }], activeStoreId: 'main' });
    const tr = createDirectStoreSyncTransport({ client, binding });
    const sig = new AbortController().signal;

    // 1. Single node read >16 KiB receives full body (not {body_truncated: true}).
    const single = await tr.read('main', { kind: 'node', id: 'agent:pm-large' }, sig);
    assert.equal(typeof readPayloads[0]?.['max_body_bytes'], 'number');
    assert.ok((readPayloads[0]!['max_body_bytes'] as number) >= 1_048_576);
    assert.equal(single.node?.body['body_truncated'], undefined);
    assert.equal((single.node?.body['spec'] as Record<string, unknown>)['prompt'], bigPrompt);

    // 2. Nodes query sends max_body_bytes and strips omitBody dotted paths while preserving unrelated keys.
    const list = await tr.read('main', {
      kind: 'nodes',
      anyTags: ['actor', 'agent'],
      omitBody: ['spec.prompt', 'spec.system_prompt', 'spec.nested.drop_me', 'missing.path'],
    }, sig);
    assert.equal(typeof readPayloads[1]?.['max_body_bytes'], 'number');
    assert.ok((readPayloads[1]!['max_body_bytes'] as number) >= 1_048_576);
    assert.equal(list.items.length, 1);
    const body = list.items[0]!.body;
    assert.equal(body['body_truncated'], undefined);
    assert.equal(body['role'], 'pm');
    assert.equal(body['keep_alive'], true);
    assert.deepEqual(body['other'], { intact: 42 });
    const spec = body['spec'] as Record<string, unknown>;
    assert.equal(spec['role'], 'pm');
    assert.equal(spec['model'], 'gemini-2.5-pro');
    assert.equal('prompt' in spec, false);
    assert.equal('system_prompt' in spec, false);
    assert.deepEqual(spec['nested'], { keep_me: 'stay' });

    // 3. Snapshot read containing node sub-read also sends max_body_bytes.
    const snap = await tr.read('main', { kind: 'snapshot', reads: [{ kind: 'node', id: 'agent:pm-large' }] }, sig);
    assert.ok((readPayloads[2]!['max_body_bytes'] as number) >= 1_048_576);
    assert.equal(snap.results[0]?.kind, 'node');
    if (snap.results[0]?.kind === 'node') {
      assert.equal(snap.results[0].node?.body['body_truncated'], undefined);
    }
  });

  it('submitFeedbackDirect commits registered message-kind node with channel resolution, canonical attachments, relates_to edge, EmitEvent, and error propagation', async () => {
    const { submitFeedbackDirect } = await import('../direct_store.ts');
    const sha = 'b'.repeat(64);
    const commits: Array<Record<string, unknown>> = [];
    const blobCalls: Array<{ url: string; ct: string | null }> = [];
    let policyChannel: string | null = null;
    let failBlob = false;

    const client = createImpClient({
      baseUrl: '/imp',
      fetch: async (input, init) => {
        const u = String(input);
        if (u.endsWith('/api/v1/blobs')) {
          const hdrs = new Headers(init?.headers);
          blobCalls.push({ url: u, ct: hdrs.get('content-type') });
          if (failBlob) return jsonRes({ error: 'blob store full' }, 507);
          return jsonRes({ id: sha, sha256: sha, mime_type: 'image/png', size_bytes: 68, created: true }, 201);
        }
        if (u.endsWith('/api/v1/read')) {
          const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as Record<string, unknown>) : {};
          const rd = body['read'] as Record<string, Record<string, unknown>>;
          if (rd['Node']?.['id'] === 'policy:store.settings') {
            return jsonRes({
              result: {
                Node: policyChannel
                  ? { id: 'policy:store.settings', tags: ['policy'], body: { 'ui.feedback.channel': policyChannel }, version: 1, updated_at: 100 }
                  : null,
              },
            });
          }
        }
        if (u.endsWith('/api/v1/commit')) {
          const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as Record<string, unknown>) : {};
          commits.push(body);
          return jsonRes({ head_seq: 99, nodes: [] }, 200);
        }
        return jsonRes({ error: `unexpected ${u}` }, 500);
      },
    });
    const binding = bindDirectStoreConfig(
      client,
      { stores: [{ id: 'main', url: '/stores/main' }], activeStoreId: 'main' },
      { basePath: '/imp' },
    );

    // 1x1 transparent PNG base64
    const png1x1 = 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=';

    // Case A: Image attachment + channel from __impBootPlugins.feedback_channel.
    const g = globalThis as Record<string, unknown>;
    const prevBoot = g['__impBootPlugins'];
    g['__impBootPlugins'] = { enabled: [], disabled: [], feedback_channel: 'custom-fb' };
    try {
      const res = await submitFeedbackDirect(client, binding, {
        title: 'Quota 400 on load',
        body: 'Details here',
        images: [{ name: 'shot.png', data_url: png1x1, width: 1, height: 1 }],
        clientOpId: 'fb-op-1',
        context: { url: 'http://localhost/?view=quota', viewport: { width: 1440, height: 900 } },
      });
      assert.equal(res.ok, true);
      if (res.ok) assert.equal(res.id, 'fb:fb-op-1');
    } finally {
      if (prevBoot === undefined) delete g['__impBootPlugins'];
      else g['__impBootPlugins'] = prevBoot;
    }

    assert.equal(blobCalls.length, 1);
    assert.equal(commits.length, 1);
    const opsA = commits[0]!['ops'] as Array<Record<string, Record<string, unknown>>>;
    const putA = opsA[0]!['PutNode']!;
    const tagsA = putA['tags'] as string[];
    assert.ok(tagsA.includes('message'), 'must carry registered message kind tag');
    assert.ok(tagsA.includes('feedback'));
    assert.ok(tagsA.includes('status:open'));
    assert.ok(tagsA.includes('has-attachments'));
    assert.ok(tagsA.includes('channel:custom-fb'));

    const bodyA = putA['body'] as Record<string, unknown>;
    assert.equal(bodyA['title'], 'Quota 400 on load');
    assert.equal(bodyA['body'], 'Details here');
    assert.equal(bodyA['status'], 'open');
    assert.equal(bodyA['channel'], 'custom-fb');
    assert.equal(bodyA['client_op_id'], 'fb-op-1');
    assert.equal(typeof bodyA['text'], 'string');
    assert.ok((bodyA['text'] as string).includes('**Feedback: Quota 400 on load**'));
    assert.ok((bodyA['text'] as string).includes('Details here'));
    assert.equal(typeof bodyA['created_at'], 'number');
    assert.equal(typeof bodyA['created_ms'], 'number');
    assert.equal(typeof bodyA['updated_ms'], 'number');
    const attsA = bodyA['attachments'] as Array<Record<string, unknown>>;
    assert.equal(attsA.length, 1);
    assert.equal(attsA[0]!['blob_id'], sha);
    assert.equal(attsA[0]!['sha256'], sha);
    assert.equal(attsA[0]!['filename'], 'shot.png');
    assert.equal(attsA[0]!['mime_type'], 'image/png');
    assert.equal(attsA[0]!['size_bytes'], 68);
    assert.equal(attsA[0]!['url'], `/imp/stores/main/api/v1/blobs/${sha}`);
    assert.equal(attsA[0]!['width'], 1);
    assert.equal(attsA[0]!['height'], 1);

    const edgeA = opsA.find((o) => 'PutEdge' in o)?.['PutEdge'];
    assert.deepEqual(edgeA, { src: 'fb:fb-op-1', dst: `node:blob:${sha}`, kind: 'relates_to' });
    const emitA = opsA.find((o) => 'EmitEvent' in o)?.['EmitEvent'];
    assert.equal(emitA?.['kind'], 'message');
    assert.equal(emitA?.['target'], 'fb:fb-op-1');

    // Case B: Text-only feedback falls back to policy:store.settings ui.feedback.channel, then 'main'.
    policyChannel = 'ops-triage';
    const resB = await submitFeedbackDirect(client, binding, {
      title: 'Text only',
      body: '',
      images: [],
      clientOpId: 'fb-op-2',
      context: null,
    });
    assert.equal(resB.ok, true);
    const opsB = commits[1]!['ops'] as Array<Record<string, Record<string, unknown>>>;
    const tagsB = opsB[0]!['PutNode']!['tags'] as string[];
    assert.ok(tagsB.includes('message'));
    assert.ok(tagsB.includes('feedback'));
    assert.ok(tagsB.includes('status:open'));
    assert.ok(tagsB.includes('channel:ops-triage'));
    assert.equal(tagsB.includes('has-attachments'), false);

    // Case C: No boot channel, no binding channel, no policy channel -> defaults to 'main'.
    policyChannel = null;
    const resC = await submitFeedbackDirect(client, binding, {
      title: 'Default channel',
      body: 'hi',
      images: [],
      clientOpId: 'fb-op-3',
      context: null,
    });
    assert.equal(resC.ok, true);
    const opsC = commits[2]!['ops'] as Array<Record<string, Record<string, unknown>>>;
    const tagsC = opsC[0]!['PutNode']!['tags'] as string[];
    assert.ok(tagsC.includes('channel:main'));

    // Case C2: Retry with same clientOpId after a tick sends byte-identical timestamps/payload.
    await new Promise((r) => setTimeout(r, 5));
    const resCRetry = await submitFeedbackDirect(client, binding, {
      title: 'Default channel',
      body: 'hi',
      images: [],
      clientOpId: 'fb-op-3',
      context: null,
    });
    assert.equal(resCRetry.ok, true);
    assert.equal(JSON.stringify(commits[3]), JSON.stringify(commits[2]));

    // Case C3: binding.feedbackChannel (including namespaced channel) resolves without policy read.
    const boundWithCh = bindDirectStoreConfig(
      client,
      { stores: [{ id: 'main', url: '/stores/main' }], activeStoreId: 'main', feedbackChannel: 'imp::triage' },
      { basePath: '/imp' },
    );
    const resCh = await submitFeedbackDirect(client, boundWithCh, {
      title: 'Bound channel',
      body: 'ok',
      images: [],
      clientOpId: 'fb-op-3b',
      context: null,
    });
    assert.equal(resCh.ok, true);
    const opsCh = commits[4]!['ops'] as Array<Record<string, Record<string, unknown>>>;
    assert.ok((opsCh[0]!['PutNode']!['tags'] as string[]).includes('channel:imp::triage'));

    // Case D: uploadBlobDirect failure propagates rather than being silently dropped.
    failBlob = true;
    await assert.rejects(
      () => submitFeedbackDirect(client, binding, {
        title: 'Should fail blob',
        body: '',
        images: [{ name: 'bad.png', data_url: png1x1 }],
        clientOpId: 'fb-op-4',
        context: null,
      }),
      (e: unknown) => (e as { status?: number }).status === 507,
    );
  });

  it('fetchAttachmentSourcesDirect preserves full descriptor fields (description, icon, group, browse, upload, accept, maxBytes, order)', async () => {
    const { fetchAttachmentSourcesDirect } = await import('../direct_store.ts');
    let nodesResponse: unknown[] = [
      {
        id: 'att-src:notes:snippets',
        tags: ['attachment_source'],
        body: {
          plugin: 'notes',
          id: 'snippets',
          label: 'Snippets',
          description: 'Reusable snippets',
          icon: 'code',
          group: 'notes',
          browse: true,
          upload: false,
          accept: 'text/plain',
          maxBytes: 65536,
          order: 20,
        },
      },
      {
        id: 'att-src:deleted',
        tags: ['attachment_source'],
        deleted: true,
        body: { plugin: 'gone', id: 'x', label: 'Gone' },
      },
      {
        id: 'att-src:minimal',
        tags: ['attachment_source'],
        body: { plugin: 'docs', id: 'wiki' },
      },
    ];
    const client = createImpClient({
      fetch: async (input) => {
        const u = String(input);
        if (u.endsWith('/api/v1/read')) {
          return jsonRes({ result: { Nodes: nodesResponse } }, 200, { 'x-imp-store-seq': '10' });
        }
        return new Response('not found', { status: 404 });
      },
    });
    const binding = bindDirectStoreConfig(
      client,
      { stores: [{ id: 'main', url: '/stores/main' }], activeStoreId: 'main' },
      { basePath: '/imp' },
    );

    const sources = await fetchAttachmentSourcesDirect(client, binding);
    assert.equal(sources.length, 2);
    assert.deepEqual(sources[0], {
      plugin: 'notes',
      id: 'snippets',
      label: 'Snippets',
      description: 'Reusable snippets',
      icon: 'code',
      group: 'notes',
      browse: true,
      upload: false,
      accept: 'text/plain',
      maxBytes: 65536,
      order: 20,
    });
    assert.deepEqual(sources[1], {
      plugin: 'docs',
      id: 'wiki',
      label: 'docs:wiki',
    });

    // Empty Store returns [] cleanly.
    nodesResponse = [];
    assert.deepEqual(await fetchAttachmentSourcesDirect(client, binding), []);
  });

  it('reads and CAS-patches user-scoped ui.nav_rail in state:human:<id>:ui.prefs fail-closed (task-7492)', async () => {
    const { fetchSettingsValuesDirect, fetchSettingsSnapshotDirect, patchSettingsDirect } = await import('../direct_store.ts');
    let selfNodes: unknown[] = [];
    const nodesById = new Map<string, Record<string, unknown>>();
    let authBody: Record<string, unknown> = { authenticated: true, principal: 'human:owner' };
    let authStatus = 200;
    let authCalls = 0;
    let forceConflict = false;
    const commits: Array<Record<string, unknown>> = [];

    const client = createImpClient({
      fetch: async (input, init) => {
        const u = String(input);
        if (u.endsWith('/api/auth/status')) {
          authCalls += 1;
          return jsonRes(authBody, authStatus);
        }
        if (u.endsWith('/api/v1/read')) {
          const payload = JSON.parse(String(init?.body ?? '{}')) as { read?: Record<string, unknown> };
          const rd = payload.read ?? {};
          if (rd['Snapshot']) {
            return jsonRes({
              result: {
                Snapshot: {
                  results: [
                    { Node: null },
                    { Nodes: selfNodes },
                    { Nodes: [] },
                  ],
                },
              },
            });
          }
          const nodeReq = rd['Node'] as { id?: string } | undefined;
          if (nodeReq?.id) {
            return jsonRes({ result: { Node: nodesById.get(nodeReq.id) ?? null } });
          }
        }
        if (u.endsWith('/api/v1/commit')) {
          const payload = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
          commits.push(payload);
          if (forceConflict) {
            return jsonRes({ ok: false, code: 'E_CONFLICT', error: 'version mismatch' }, 409);
          }
          const ops = payload['ops'] as Array<{ PutNode: Record<string, unknown> }>;
          const put = ops[0]!.PutNode;
          const id = String(put['id']);
          const prevVer = Number(nodesById.get(id)?.['version'] ?? 0);
          const saved = { ...put, version: prevVer + 1, updated_at: 1000 };
          nodesById.set(id, saved);
          selfNodes = [saved];
          return jsonRes({ ok: true, head_seq: 1, nodes: [saved] });
        }
        return new Response('not found', { status: 404 });
      },
    });
    const binding = bindDirectStoreConfig(
      client,
      { stores: [{ id: 'default', url: '/stores/default' }], activeStoreId: 'default' },
      { basePath: '' },
    );

    // 1. Fresh user: 0 overrides, default meta, 0 /api/auth/status calls.
    const fresh = await fetchSettingsValuesDirect(client, binding);
    assert.equal(fresh.file.overrideCount, 0);
    assert.equal(fresh.values['ui'], undefined);
    assert.deepEqual(fresh.meta['ui.nav_rail'], { source: 'default', modified: false });
    assert.equal(authCalls, 0);

    // 2. Spoofed owner is ignored; valid node strips invalid/reserved/duplicate/overlapping IDs.
    selfNodes = [
      { id: 'state:human:owner:ui.prefs', owner: 'human:other', tags: ['state', 'visibility:self'], body: { nav_rail: { order: ['tasks'] } }, version: 1 },
    ];
    assert.equal((await fetchSettingsValuesDirect(client, binding)).values['ui'], undefined);

    selfNodes = [
      {
        id: 'state:human:owner:ui.prefs',
        owner: 'human:owner',
        tags: ['state', 'visibility:self'],
        body: { theme: 'terminal', nav_rail: { collapsed: true, order: ['chat', 'back', 'BAD', 'chat', 'tasks', 'settings'], unpinned: ['chat', 'brief'] } },
        version: 2,
      },
    ];
    const snap = await fetchSettingsSnapshotDirect(client, binding);
    assert.equal((snap['file'] as { overrideCount: number }).overrideCount, 1);
    assert.deepEqual((snap['values'] as Record<string, unknown>)['ui'], {
      nav_rail: { collapsed: true, order: ['chat', 'tasks', 'settings'], unpinned: ['brief'] },
    });
    assert.deepEqual((snap['meta'] as Record<string, unknown>)['ui.nav_rail'], { source: 'user', modified: true });
    assert.equal(authCalls, 0);

    // 3. Multiple matches disambiguate via /api/auth/status; >= 64 scan falls back to direct Node read.
    authBody = { authenticated: true, principal: 'human:bob' };
    selfNodes = [
      { id: 'state:human:alice:ui.prefs', owner: 'human:alice', tags: ['state', 'visibility:self'], body: { nav_rail: { order: ['chat', 'quota'] } }, version: 1 },
      { id: 'state:human:bob:ui.prefs', owner: 'human:bob', tags: ['state', 'visibility:self'], body: { nav_rail: { order: ['chat', 'agents'] } }, version: 1 },
    ];
    assert.deepEqual((await fetchSettingsValuesDirect(client, binding)).values['ui'], { nav_rail: { order: ['chat', 'agents'] } });
    assert.equal(authCalls, 1);

    selfNodes = Array.from({ length: 64 }, (_, i) => ({ id: `state:human:bob:other.${i}`, owner: 'human:bob', body: {} }));
    nodesById.set('state:human:bob:ui.prefs', {
      id: 'state:human:bob:ui.prefs', owner: 'human:bob', tags: ['state', 'visibility:self'],
      body: { theme: 'warm-paper', nav_rail: { collapsed: true, order: ['chat', 'views'] } }, version: 3,
    });
    assert.deepEqual((await fetchSettingsValuesDirect(client, binding)).values['ui'], { nav_rail: { collapsed: true, order: ['chat', 'views'] } });

    // 4. patchSettingsDirect rejects malformed patches fail-closed with 0 commits.
    for (const bad of [
      { op: 'merge', path: 'ui.nav_rail', value: { order: ['chat'] } },
      { op: 'set', path: 'ui.nav_rail', value: 'nope' },
      { op: 'set', path: 'ui.nav_rail', value: { extra: true } },
      { op: 'set', path: 'ui.nav_rail', value: { collapsed: 'yes' } },
      { op: 'set', path: 'ui.nav_rail', value: { order: ['chat', 'chat'] } },
      { op: 'set', path: 'ui.nav_rail', value: { order: ['back'] } },
      { op: 'set', path: 'ui.nav_rail', value: { order: ['BAD/ID'] } },
      { op: 'set', path: 'ui.nav_rail', value: { order: ['chat', 'brief'], unpinned: ['brief'] } },
    ]) {
      const r = await patchSettingsDirect(client, binding, 'v0', [bad]);
      assert.equal(r.ok, false, JSON.stringify(bad));
      assert.equal(r.status, 400);
      assert.equal(r.code, 'E_VALIDATION');
    }
    assert.equal(commits.length, 0);

    // 5. validateOnly skips commit; non-human/unauthenticated gets 403; foreign owner gets 403.
    const valOnly = await patchSettingsDirect(client, binding, 'v0', [{ op: 'set', path: 'ui.nav_rail', value: { order: ['chat', 'tasks'] } }], { validateOnly: true });
    assert.deepEqual(valOnly, { ok: true, changedPaths: ['ui.nav_rail'], wrote: false });
    assert.equal(commits.length, 0);

    authBody = { authenticated: true, principal: 'agent:worker1' };
    assert.equal((await patchSettingsDirect(client, binding, 'v0', [{ op: 'set', path: 'ui.nav_rail', value: { order: ['chat', 'tasks'] } }])).status, 403);
    authStatus = 403;
    assert.equal((await patchSettingsDirect(client, binding, 'v0', [{ op: 'set', path: 'ui.nav_rail', value: { order: ['chat', 'tasks'] } }])).status, 403);
    authStatus = 200;
    authBody = { authenticated: true, principal: 'human:alice' };
    nodesById.set('state:human:alice:ui.prefs', { id: 'state:human:alice:ui.prefs', owner: 'human:bob', body: {}, version: 1 });
    assert.equal((await patchSettingsDirect(client, binding, 'v0', [{ op: 'set', path: 'ui.nav_rail', value: { order: ['chat', 'tasks'] } }])).status, 403);

    // 6. CAS PutNode preserves sibling keys + nav_rail.collapsed; unset strips order/unpinned; 409 propagates.
    authBody = { authenticated: true, principal: 'human:bob' };
    const setRes = await patchSettingsDirect(client, binding, 'v0', [
      { op: 'set', path: 'ui.nav_rail', value: { order: ['chat', 'brief', 'tasks', 'agents', 'quota', 'settings'] } },
    ]);
    assert.equal(setRes.ok, true);
    assert.deepEqual(commits[0]!['preconditions'], [{ NodeVersion: { id: 'state:human:bob:ui.prefs', expected: 3 } }]);
    const bobSaved = nodesById.get('state:human:bob:ui.prefs')!;
    assert.deepEqual(bobSaved['tags'], ['state', 'visibility:self']);
    assert.deepEqual(bobSaved['body'], {
      theme: 'warm-paper',
      nav_rail: { collapsed: true, order: ['chat', 'brief', 'tasks', 'agents', 'quota', 'settings'] },
    });

    const unsetRes = await patchSettingsDirect(client, binding, 'v0', [{ op: 'unset', path: 'ui.nav_rail' }]);
    assert.equal(unsetRes.ok, true);
    assert.deepEqual(nodesById.get('state:human:bob:ui.prefs')!['body'], { theme: 'warm-paper', nav_rail: { collapsed: true } });

    forceConflict = true;
    const conflictRes = await patchSettingsDirect(client, binding, 'v0', [{ op: 'set', path: 'ui.nav_rail', value: { order: ['chat', 'tasks'] } }]);
    assert.equal(conflictRes.ok, false);
    assert.equal(conflictRes.status, 409);

    // 7. Unset on absent node is a clean no-op; collapsed-only patch preserves order/unpinned and drops false.
    forceConflict = false;
    authBody = { authenticated: true, principal: 'human:carol' };
    const beforeCount = commits.length;
    assert.equal((await patchSettingsDirect(client, binding, 'v0', [{ op: 'unset', path: 'ui.nav_rail' }])).ok, true);
    assert.equal((await patchSettingsDirect(client, binding, 'v0', [{ op: 'set', path: 'ui.nav_rail', value: { collapsed: false } }])).ok, true);
    assert.equal(commits.length, beforeCount);

    authBody = { authenticated: true, principal: 'human:bob' };
    assert.equal((await patchSettingsDirect(client, binding, 'v0', [{ op: 'set', path: 'ui.nav_rail', value: { order: ['chat', 'agents'] } }])).ok, true);
    assert.equal((await patchSettingsDirect(client, binding, 'v0', [{ op: 'set', path: 'ui.nav_rail', value: { collapsed: false } }])).ok, true);
    assert.deepEqual(nodesById.get('state:human:bob:ui.prefs')!['body'], { theme: 'warm-paper', nav_rail: { order: ['chat', 'agents'] } });
    assert.equal((await patchSettingsDirect(client, binding, 'v0', [{ op: 'set', path: 'ui.nav_rail', value: { collapsed: true } }])).ok, true);
    assert.deepEqual(nodesById.get('state:human:bob:ui.prefs')!['body'], { theme: 'warm-paper', nav_rail: { collapsed: true, order: ['chat', 'agents'] } });
  });

  it('coalesces, CAS-retries, reconciles, cancels, and guards truncated ui.nav_rail sync (task-7637)', async () => {
    const {
      fetchSettingsValuesDirect,
      patchSettingsDirect,
      patchSettingsOutcomeDirect,
      handleUserNavRailSync,
      cancelUserNavRailSync,
    } = await import('../direct_store.ts');
    const { normalizeWorkbenchNavLayout, sameWorkbenchNavLayout } = await import('../pages.ts');
    interface NL { readonly pinned: readonly string[]; readonly unpinned: readonly string[]; }

    let serverNode: Record<string, unknown> | null = null;
    let snapshotOverride: Record<string, unknown> | null = null;
    let directTruncated = false;
    let authBody: Record<string, unknown> = { authenticated: true, principal: 'human:owner', read_only: false };
    let conflictsLeft = 0;
    let commitStatusOverride = 0;
    interface Gate { entered: Promise<void>; markEntered: () => void; wait: Promise<void>; release: () => void; }
    const mkGate = (): Gate => {
      let markEntered!: () => void;
      let release!: () => void;
      const entered = new Promise<void>((r) => { markEntered = r; });
      const wait = new Promise<void>((r) => { release = r; });
      return { entered, markEntered, wait, release };
    };
    let gateCommit: Gate | null = null;
    let gateSnapshot: Gate | null = null;
    let gateAuth: Gate | null = null;
    let readStatusOverride = 0;
    const commits: Array<{ body: Record<string, unknown>; keepalive: boolean | undefined }> = [];
    const readMaxBytes: Array<number | undefined> = [];

    const client = createImpClient({
      fetch: async (input, init) => {
        const u = String(input);
        if (u.endsWith('/api/auth/status')) {
          const snapAuth = structuredClone(authBody);
          if (gateAuth) {
            const g = gateAuth;
            gateAuth = null;
            g.markEntered();
            await g.wait;
          }
          return jsonRes(snapAuth, 200);
        }
        if (u.endsWith('/api/v1/read')) {
          const payload = JSON.parse(String(init?.body ?? '{}')) as { read?: Record<string, unknown>; max_body_bytes?: number };
          const rd = payload.read ?? {};
          if (rd['Snapshot']) {
            const snapNodes = snapshotOverride ? [snapshotOverride] : (serverNode ? [structuredClone(serverNode)] : []);
            if (gateSnapshot) {
              const g = gateSnapshot;
              gateSnapshot = null;
              g.markEntered();
              await g.wait;
            }
            return jsonRes({ result: { Snapshot: { results: [{ Node: null }, { Nodes: snapNodes }, { Nodes: [] }] } } });
          }
          readMaxBytes.push(payload.max_body_bytes);
          if (readStatusOverride) {
            return jsonRes({ ok: false, code: readStatusOverride === 401 ? 'E_UNAUTH' : 'E_FORBIDDEN', error: 'read denied' }, readStatusOverride);
          }
          if (directTruncated && serverNode) {
            return jsonRes({ result: { Node: { ...serverNode, body: { body_truncated: true, body_bytes: 70000 } } }, body_truncated: true });
          }
          return jsonRes({ result: { Node: serverNode ? structuredClone(serverNode) : null } });
        }
        if (u.endsWith('/api/v1/commit')) {
          if (gateCommit) {
            const g = gateCommit;
            gateCommit = null;
            g.markEntered();
            await g.wait;
          }
          if (init?.signal?.aborted) throw new DOMException('Aborted', 'AbortError');
          const payload = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
          commits.push({ body: payload, keepalive: init?.keepalive });
          if (commitStatusOverride) return jsonRes({ ok: false, code: 'E_FORBIDDEN', error: 'denied' }, commitStatusOverride);
          if (conflictsLeft > 0) {
            conflictsLeft -= 1;
            const prevVer = Number(serverNode?.['version'] ?? 0);
            serverNode = {
              id: 'state:human:owner:ui.prefs',
              owner: 'human:owner',
              tags: ['state', 'visibility:self'],
              body: { theme: 'concurrent', ...(serverNode?.['body'] as Record<string, unknown> ?? {}) },
              version: prevVer + 1,
            };
            return jsonRes({ ok: false, code: 'E_CONFLICT', error: 'stale' }, 409);
          }
          const put = (payload['ops'] as Array<{ PutNode: Record<string, unknown> }>)[0]!.PutNode;
          const prevVer = Number(serverNode?.['version'] ?? 0);
          serverNode = { ...put, version: prevVer + 1, updated_at: 2000 };
          return jsonRes({ ok: true, head_seq: prevVer + 1, nodes: [serverNode] });
        }
        return new Response('not found', { status: 404 });
      },
    });
    const mkBinding = () => bindDirectStoreConfig(
      client,
      { stores: [{ id: 'primary', url: '/stores/primary' }], activeStoreId: 'primary' },
      { basePath: '' },
    );
    const mkHost = (binding: ReturnType<typeof mkBinding>, initialLayout: NL | null = null, initialCollapsed = false) => {
      const mem = new Map<string, string>();
      const storage = {
        getItem: (k: string) => mem.get(k) ?? null,
        setItem: (k: string, v: string) => { mem.set(k, v); },
        removeItem: (k: string) => { mem.delete(k); },
      };
      const hintKey = 'imp.wb.v2:default:nav:p1:default';
      let cur: NL | null = normalizeWorkbenchNavLayout(initialLayout);
      let lastCfg: NL | null = null;
      let collapsed = initialCollapsed;
      let offline = false;
      let snap: Record<string, unknown> | null = { values: {}, meta: { 'ui.nav_rail': { source: 'default', modified: false } } };
      const ac = new AbortController();
      return {
        mem,
        ac,
        setCur: (n: NL | null) => { cur = normalizeWorkbenchNavLayout(n); },
        getCur: () => cur,
        setLastCfg: (n: NL | null) => {
          lastCfg = normalizeWorkbenchNavLayout(n);
          if (lastCfg) mem.set(`${hintKey}:cfg`, JSON.stringify(lastCfg));
          else mem.delete(`${hintKey}:cfg`);
        },
        setOffline: (v: boolean) => { offline = v; },
        getCollapsed: () => collapsed,
        setCollapsedLocal: (v: boolean) => { collapsed = v; },
        getSnap: () => snap,
        host: {
          client,
          binding,
          signal: ac.signal,
          isOffline: () => offline,
          hintKey,
          storage,
          getLayout: () => cur,
          applyLayout: (next: NL | null, force = false) => {
            const clean = normalizeWorkbenchNavLayout(next);
            if (!force && sameWorkbenchNavLayout(clean, lastCfg)) return false;
            const prev = lastCfg;
            lastCfg = clean;
            if (clean) mem.set(`${hintKey}:cfg`, JSON.stringify(clean));
            else mem.delete(`${hintKey}:cfg`);
            if ((force || cur === null || sameWorkbenchNavLayout(cur, prev)) && !sameWorkbenchNavLayout(cur, clean)) {
              cur = clean;
              return true;
            }
            return false;
          },
          getCollapsed: () => collapsed,
          setCollapsed: (c: boolean) => { collapsed = c; },
          getSnap: () => snap,
          setSnap: (s: Record<string, unknown>) => { snap = s; },
          ready: Promise.resolve(),
        },
      };
    };

    // 1. Rapid edits coalesce into latest-wins with keepalive: true, update snapshot & :cfg/:rcfg, and skip no-op.
    const b1 = mkBinding();
    const h1 = mkHost(b1);
    const l1 = { pinned: ['chat', 'agents', 'settings'], unpinned: [] };
    const l2 = { pinned: ['agents', 'chat', 'settings'], unpinned: ['brief'] };
    h1.setCur(l1);
    const p1 = handleUserNavRailSync(h1.host, { l: l1 });
    h1.setCur(l2);
    h1.setCollapsedLocal(true);
    const p2 = handleUserNavRailSync(h1.host, { l: l2 });
    const p3 = handleUserNavRailSync(h1.host, { c: true });
    await Promise.all([p1, p2, p3]);
    assert.equal(commits.length, 1, 'rapid edits before auth/read coalesce into 1 commit');
    assert.equal(commits[0]!.keepalive, true);
    assert.deepEqual(serverNode?.['body'], { nav_rail: { collapsed: true, order: ['agents', 'chat', 'settings'], unpinned: ['brief'] } });
    assert.equal(h1.mem.get(`${h1.host.hintKey}:rcfg`), '1');
    assert.deepEqual((h1.getSnap()!['values'] as Record<string, unknown>)['ui'], {
      nav_rail: { collapsed: true, order: ['agents', 'chat', 'settings'], unpinned: ['brief'] },
    });
    await handleUserNavRailSync(h1.host, { l: l2, c: true });
    assert.equal(commits.length, 1, 'unchanged nav_rail skips redundant commit');

    // 2. CAS 409 retries and preserves concurrently added sibling keys.
    conflictsLeft = 1;
    const l3 = { pinned: ['chat', 'tasks', 'settings'], unpinned: [] };
    h1.setCur(l3);
    await handleUserNavRailSync(h1.host, { l: l3 });
    assert.deepEqual(serverNode?.['body'], { theme: 'concurrent', nav_rail: { collapsed: true, order: ['chat', 'tasks', 'settings'] } });

    // 3. Reset to null while an earlier commit is in flight is NOT clobbered back to the earlier layout.
    const cg1 = mkGate();
    gateCommit = cg1;
    h1.setCur(l1);
    const inflight = handleUserNavRailSync(h1.host, { l: l1 });
    await cg1.entered;
    h1.setCur(null);
    const resetP = handleUserNavRailSync(h1.host, { l: null });
    cg1.release();
    await Promise.all([inflight, resetP]);
    assert.equal(h1.getCur(), null);
    assert.deepEqual(serverNode?.['body'], { theme: 'concurrent', nav_rail: { collapsed: true } });

    // 4. Stale in-flight fetchSettingsValuesDirect does not overwrite a newer committed nav edit.
    const sg1 = mkGate();
    gateSnapshot = sg1;
    const staleFetch = fetchSettingsValuesDirect(client, b1);
    await sg1.entered;
    h1.setCur(l2);
    await handleUserNavRailSync(h1.host, { l: l2 });
    sg1.release();
    const staleVals = await staleFetch;
    await handleUserNavRailSync(h1.host, { s: (staleVals.values['ui'] as Record<string, unknown> | undefined)?.['nav_rail'] ?? null });
    assert.deepEqual(h1.getCur(), l2, 'stale snapshot ignored after newer write');

    // 4b. Snapshot started WHILE a nav write is in flight (after enqueue, before PutNode) does not
    //     revert the just-committed layout/collapsed, even if a newer read finishes during await host.ready.
    serverNode = { id: 'state:human:owner:ui.prefs', owner: 'human:owner', tags: ['state', 'visibility:self'], body: { theme: 'concurrent', nav_rail: { order: ['chat', 'agents', 'settings'] } }, version: 3 };
    const cgMid = mkGate();
    gateCommit = cgMid;
    h1.setCur(l2);
    const midWrite = handleUserNavRailSync(h1.host, { l: l2, c: true });
    await cgMid.entered;
    const sgMid = mkGate();
    gateSnapshot = sgMid;
    const midFetch = fetchSettingsValuesDirect(client, b1);
    await sgMid.entered;
    cgMid.release();
    await midWrite;
    sgMid.release();
    const midVals = await midFetch;
    const midNav = (midVals.values['ui'] as Record<string, unknown> | undefined)?.['nav_rail'] ?? null;
    await handleUserNavRailSync(h1.host, { s: midNav });
    assert.deepEqual(h1.getCur(), l2, 'mid-flight snapshot must not revert committed layout');
    assert.equal(h1.getCollapsed(), true, 'mid-flight snapshot must not revert committed collapsed');
    let releaseReady!: () => void;
    const readyGate = new Promise<void>((r) => { releaseReady = r; });
    const queuedStale = handleUserNavRailSync({ ...h1.host, ready: readyGate }, { s: midNav });
    await fetchSettingsValuesDirect(client, b1);
    releaseReady();
    await queuedStale;
    assert.deepEqual(h1.getCur(), l2, 'newer read during await ready must not un-stale older snapshot');
    assert.equal(h1.getCollapsed(), true);

    // 5. Fresh browser / post-401 wipe restores both layout and collapsed from Store.
    const b2 = mkBinding();
    const h2 = mkHost(b2);
    const freshVals = await fetchSettingsValuesDirect(client, b2);
    await handleUserNavRailSync(h2.host, { s: (freshVals.values['ui'] as Record<string, unknown>)['nav_rail'] });
    assert.deepEqual(h2.getCur(), l2);
    assert.equal(h2.getCollapsed(), true);

    // 6. Legacy/offline local-only edit migrates up when server === prevCfg; cross-device change does not get clobbered.
    serverNode = null;
    const b3 = mkBinding();
    const h3 = mkHost(b3, l1, true);
    const emptyVals = await fetchSettingsValuesDirect(client, b3);
    await handleUserNavRailSync(h3.host, { s: emptyVals.values['ui'] ?? null });
    assert.deepEqual(serverNode!['body'], { nav_rail: { collapsed: true, order: ['chat', 'agents', 'settings'] } });

    // Diverged local edit vs changed server stays local without overwriting server.
    const beforeDiv = commits.length;
    h3.setCur(l3);
    serverNode = { id: 'state:human:owner:ui.prefs', owner: 'human:owner', tags: ['state', 'visibility:self'], body: { nav_rail: { order: ['agents', 'chat', 'settings'] } }, version: 2 };
    const divVals = await fetchSettingsValuesDirect(client, b3);
    await handleUserNavRailSync(h3.host, { s: (divVals.values['ui'] as Record<string, unknown>)['nav_rail'] });
    assert.deepEqual(h3.getCur(), l3);
    assert.equal(h3.getCollapsed(), false, 'non-diverged collapsed follows cross-device expand');
    assert.equal(commits.length, beforeDiv);
    // A second snapshot carrying the same cross-device layout must still not push the diverged local layout.
    const divVals2 = await fetchSettingsValuesDirect(client, b3);
    await handleUserNavRailSync(h3.host, { s: (divVals2.values['ui'] as Record<string, unknown>)['nav_rail'] });
    assert.deepEqual(h3.getCur(), l3);
    assert.equal(commits.length, beforeDiv, 'second diverged snapshot does not clobber server');

    // 7. Offline edit defers until reconnect; read_only and 403 stay fail-closed; cancel drops in-flight commit.
    const b4 = mkBinding();
    const h4 = mkHost(b4);
    h4.setOffline(true);
    h4.setCur(l1);
    await handleUserNavRailSync(h4.host, { l: l1 });
    assert.equal(commits.length, beforeDiv, 'offline defers commit');
    h4.setOffline(false);
    await handleUserNavRailSync(h4.host, { s: null });
    assert.equal(commits.length, beforeDiv + 1, 'reconnect flushes pending edit');

    const b5 = mkBinding();
    const h5 = mkHost(b5);
    authBody = { authenticated: true, principal: 'human:owner', read_only: true };
    const beforeRo = commits.length;
    await handleUserNavRailSync(h5.host, { l: l2 });
    assert.equal(commits.length, beforeRo, 'read-only principal emits 0 commits');

    const b6 = mkBinding();
    const h6 = mkHost(b6, l2);
    authBody = { authenticated: true, principal: 'human:guest', read_only: false };
    commitStatusOverride = 403;
    serverNode = null;
    await handleUserNavRailSync(h6.host, { l: l2 });
    assert.deepEqual(h6.getCur(), l2, '403 keeps local layout intact');
    const after403 = commits.length;
    await handleUserNavRailSync(h6.host, { l: l3 });
    assert.equal(commits.length, after403, '403 stops further sync attempts until reset');
    commitStatusOverride = 0;

    const b7 = mkBinding();
    const h7 = mkHost(b7);
    authBody = { authenticated: true, principal: 'human:owner', read_only: false };
    const cg2 = mkGate();
    gateCommit = cg2;
    const cancelledP = handleUserNavRailSync(h7.host, { l: l1 });
    await cg2.entered;
    cancelUserNavRailSync(b7);
    cg2.release();
    await cancelledP;
    assert.equal(commits.length, after403, 'cancelUserNavRailSync aborts in-flight commit');

    // 7b. Cancelled /api/auth/status resolving late must not leak old principal into the new epoch.
    const b8 = mkBinding();
    const h8 = mkHost(b8);
    serverNode = null;
    authBody = { authenticated: true, principal: 'human:alice', read_only: false };
    const ag1 = mkGate();
    gateAuth = ag1;
    const aliceP = handleUserNavRailSync(h8.host, { l: l1 });
    await ag1.entered;
    cancelUserNavRailSync(b8);
    ag1.release();
    await aliceP;
    authBody = { authenticated: true, principal: 'human:bob', read_only: false };
    await handleUserNavRailSync(h8.host, { l: l2 });
    const bobPut = (commits.at(-1)!.body['ops'] as Array<{ PutNode: { id: string; owner: string } }>)[0]!.PutNode;
    assert.equal(bobPut.id, 'state:human:bob:ui.prefs');
    assert.equal(bobPut.owner, 'human:bob');

    // 7c. directStoreRead 403 latches forbidden (no endless retry) and 401 drops pending + re-reads auth.
    const b9 = mkBinding();
    const h9 = mkHost(b9);
    authBody = { authenticated: true, principal: 'human:guest', read_only: false };
    readStatusOverride = 403;
    readMaxBytes.length = 0;
    await handleUserNavRailSync(h9.host, { l: l1 });
    assert.equal(readMaxBytes.length, 1);
    await handleUserNavRailSync(h9.host, { l: l2 });
    await handleUserNavRailSync(h9.host, { s: null });
    assert.equal(readMaxBytes.length, 1, 'read 403 stops further reads/retries');

    const b10 = mkBinding();
    const h10 = mkHost(b10);
    authBody = { authenticated: true, principal: 'human:alice', read_only: false };
    readStatusOverride = 401;
    readMaxBytes.length = 0;
    await handleUserNavRailSync(h10.host, { l: l1 });
    assert.equal(readMaxBytes.length, 1);
    readStatusOverride = 0;
    serverNode = null;
    await handleUserNavRailSync(h10.host, { s: null });
    assert.equal(readMaxBytes.length, 1, 'read 401 clears pending instead of requeueing');
    authBody = { authenticated: true, principal: 'human:owner', read_only: false };
    await handleUserNavRailSync(h10.host, { l: l1 });
    const ownerPut = (commits.at(-1)!.body['ops'] as Array<{ PutNode: { id: string } }>)[0]!.PutNode;
    assert.equal(ownerPut.id, 'state:human:owner:ui.prefs', 'read 401 clears cached auth');

    // 8. Truncated ui.prefs re-reads with max_body_bytes=65536; still-truncated omits meta & fails patch closed.
    serverNode = { id: 'state:human:owner:ui.prefs', owner: 'human:owner', tags: ['state', 'visibility:self'], body: { nav_rail: { order: ['chat', 'agents'] } }, version: 5 };
    snapshotOverride = { id: 'state:human:owner:ui.prefs', owner: 'human:owner', tags: ['state', 'visibility:self'], body: { body_truncated: true, body_bytes: 20000 }, version: 5 };
    readMaxBytes.length = 0;
    const recovered = await fetchSettingsValuesDirect(client, b7);
    assert.deepEqual(readMaxBytes, [65536]);
    assert.deepEqual(recovered.values['ui'], { nav_rail: { order: ['chat', 'agents'] } });
    directTruncated = true;
    const stillTrunc = await fetchSettingsValuesDirect(client, b7);
    assert.equal(stillTrunc.values['ui'], undefined);
    assert.equal(Object.hasOwn(stillTrunc.meta, 'ui.nav_rail'), false);
    const truncPatch = await patchSettingsDirect(client, b7, 'v0', [{ op: 'set', path: 'ui.nav_rail', value: { order: ['chat'] } }]);
    assert.equal(truncPatch.ok, false);
    assert.equal(truncPatch.code, 'E_BODY_TRUNCATED');
    const truncOutcome = await patchSettingsOutcomeDirect(client, b7, 'v0', [{ op: 'set', path: 'ui.nav_rail', value: { order: ['chat'] } }]);
    assert.equal(truncOutcome['ok'], false);
    assert.equal(truncOutcome['code'], 'E_BODY_TRUNCATED');
  });

  it('replaces a live stream that errors for good, resuming from its last event', async (t) => {
    t.mock.timers.enable({ apis: ['setTimeout'] });
    const { createDirectStoreSyncTransport } = await import('../direct_store.ts');
    interface FakeEs { url: string; closed: boolean; onopen: (() => void) | null; onerror: (() => void) | null; fns: Map<string, (ev: Event) => void> }
    const streams: FakeEs[] = [];
    const client = createImpClient({
      fetch: async () => jsonRes({ auth_required: false, authenticated: true }),
      createEventSource: (url) => {
        const es: FakeEs = { url, closed: false, onopen: null, onerror: null, fns: new Map() };
        streams.push(es);
        return Object.assign(es, {
          addEventListener: (k: string, fn: (ev: Event) => void) => { es.fns.set(k, fn); },
          close: () => { es.closed = true; },
        }) as never;
      },
    });
    const binding = bindDirectStoreConfig(client, { stores: [{ id: 'main', url: '/stores/main' }], activeStoreId: 'main' });
    const ac = new AbortController();
    const tr = createDirectStoreSyncTransport({ client, binding });
    const states: string[] = [];
    tr.connectMany([], (ev) => { if (ev.kind === 'status') states.push(ev.state); }, ac.signal);
    const send = (kind: string, data: object): void => streams.at(-1)!.fns.get(kind)!({ data: JSON.stringify(data) } as unknown as Event);

    streams[0]!.onopen!();
    send('hello', { head_seq: 40, store_uid: 'u1', schema_version: 1 });
    send('store_event', { seq: 41, kind: 'task.updated', target: 't' });
    streams[0]!.onerror!();
    t.mock.timers.tick(3_000);
    assert.equal(streams.length, 2, 'one replacement stream');
    assert.equal(streams[0]!.closed, true);
    assert.match(streams[1]!.url, /since_seq=41/);
    streams[1]!.onopen!();
    assert.deepEqual(states, ['live', 'reconnecting', 'live']);

    // A stream that reopens by itself is left alone, and abort cancels a pending replacement.
    streams[1]!.onerror!();
    streams[1]!.onopen!();
    t.mock.timers.tick(60_000);
    assert.equal(streams.length, 2);
    streams[1]!.onerror!();
    ac.abort();
    t.mock.timers.tick(60_000);
    assert.equal(streams.length, 2);
  });

  it('readRawSettingsDirect renders stored settings as TOML and redacts secrets', async () => {
    const { readRawSettingsDirect } = await import('../direct_store.ts');
    const body = { schema_hash: 'x', 'models.default': 'a "b"', 'plugins.my.plugin': { on: true, n: 2, api_key: 'sk-1' }, 'x.token': 'sk-2', list: [1, 'two'], gone: null };
    const client = createImpClient({
      fetch: async () => jsonRes({
        result: { Snapshot: { results: [{ Node: { id: 'policy:store.settings', version: 1, body } }, { Nodes: [] }, { Nodes: [] }, { Nodes: [] }] } },
      }, 200, { 'x-imp-store-seq': '5' }),
    });
    const { toml } = await readRawSettingsDirect(client, bindDirectStoreConfig(client, { stores: [{ id: 'main', url: '/stores/main' }] }));
    assert.equal(toml, [
      'list = [1, "two"]',
      'models.default = "a \\"b\\""',
      'plugins.my.plugin.api_key = "[REDACTED]"',
      'plugins.my.plugin.n = 2',
      'plugins.my.plugin.on = true',
      'x.token = "[REDACTED]"',
      '',
    ].join('\n'));
  });

  it('skips loading approvals.js on zero-pending or failed direct-store fetchPendingApprovals and loads it when pending', async () => {
    let mode: 'empty' | 'error' | 'pending' = 'empty';
    const client = createImpClient({
      fetch: async (input) => {
        if (String(input) === 'http://127.0.0.1:7710/api/v1/read') {
          if (mode === 'error') return jsonRes({ error: 'unavailable' }, 503);
          if (mode === 'empty') {
            return jsonRes({
              result: {
                Nodes: [
                  { id: 'inb-other', version: 1, updated_at: 10, body: { kind: 'input_request' } },
                ],
              },
            });
          }
          return jsonRes({
            result: {
              Nodes: [
                {
                  id: 'inb-apr-1',
                  version: 2,
                  updated_at: 20,
                  body: {
                    kind: 'tool_access_request',
                    tool: 'run_shell_command',
                    action: 'net',
                    target: 'example.com',
                    domain: 'example.com',
                    reason: 'fetch docs',
                    requester: 'agent:worker-1',
                  },
                },
              ],
            },
          });
        }
        return jsonRes({ error: 'not found' }, 404);
      },
    });
    const binding = bindDirectStoreConfig(client, { stores: [{ id: 'main', url: 'http://127.0.0.1:7710' }], activeStoreId: 'main' });
    const backend = createHttpWorkbenchBackend(client, binding.config);
    const ac = new AbortController();

    assert.equal(approvalsResolveCount, 0, 'approvals.ts must not be loaded before probe');
    const empty = await backend.fetchPendingApprovals!({ storeId: 'main', signal: ac.signal });
    assert.deepEqual(empty, { ok: true, status: 200, items: [] });
    assert.equal(approvalsResolveCount, 0, 'zero pending approvals must skip importing approvals.ts');

    mode = 'error';
    const failed = await backend.fetchPendingApprovals!({ storeId: 'main', signal: ac.signal });
    assert.equal(failed.ok, false);
    assert.deepEqual(failed.items, []);
    assert.equal(approvalsResolveCount, 0, 'failed probe must skip importing approvals.ts');

    mode = 'pending';
    const pending = await backend.fetchPendingApprovals!({ storeId: 'main', signal: ac.signal });
    assert.equal(pending.ok, true);
    assert.equal(pending.items.length, 1);
    assert.equal(pending.items[0]?.id, 'inb-apr-1');
    assert.equal(approvalsResolveCount, 1, 'non-empty pending approvals must load approvals.ts');
  });

  it('resolveWorkbenchDirectStore mirrors binding onto wrappedClient and chains onAuthRequired', async () => {
    const calls: string[] = [];
    const raw = createImpClient({
      fetch: async (input) => {
        const u = String(input);
        if (u.endsWith('/config.json')) {
          return jsonRes({ stores: [{ id: 'primary', url: '/stores/primary' }], default_store: 'primary' });
        }
        return jsonRes({ error: 'unauthorized' }, 401);
      },
    });
    const wrapped = { ...raw };
    const b = await resolveWorkbenchDirectStore(
      raw,
      wrapped,
      {
        config: { stores: [{ id: 'primary', url: '/stores/primary' }], activeStoreId: 'primary' },
        onAuthRequired: (sid) => calls.push(`caller:${sid}`),
      },
      true,
      '',
      (sid) => calls.push(`shell:${sid}`),
    );
    assert.ok(b);
    assert.equal(getDirectStoreBinding(wrapped), b, 'wrapped client must share binding without global config');
    const r = await storeFetch(wrapped, b, undefined, '/api/v1/read', { method: 'POST' });
    assert.equal(r.status, 401);
    assert.deepEqual(calls, ['caller:primary', 'shell:primary']);
  });

  it('createDirectStoreSyncTransport stops SSE & fetch retries on 401 (read, table_revs, probeOp, commit, SSE) while keeping transient errors reconnecting', async () => {
    const flush = (): Promise<void> => new Promise((r) => setTimeout(r, 15));
    // (a) 401 on read() pauses auth, closes SSE, emits auth_required once, and blocks follow-up traffic until resumeAuth().
    {
      let status = 401;
      const hits: string[] = [];
      const streams: Array<{ closed: boolean; onopen: (() => void) | null; onerror: (() => void) | null }> = [];
      const client = createImpClient({
        fetch: async (input) => {
          const u = String(input);
          hits.push(u);
          if (status === 401) return jsonRes({ error: 'unauthorized' }, 401);
          return jsonRes({ result: { SyncMeta: { store_uid: 'u1', schema_version: 1, head_seq: 2, events_floor_seq: 0 } } });
        },
        createEventSource: () => {
          const es = { closed: false, onopen: null, onerror: null, addEventListener() {}, close() { this.closed = true; } };
          streams.push(es);
          return es;
        },
      });
      const binding = bindDirectStoreConfig(client, { stores: [{ id: 'primary', url: '/stores/primary' }], activeStoreId: 'primary' });
      const connStates: string[] = [];
      const evStates: string[] = [];
      let authCalls = 0;
      const ac = new AbortController();
      const tr = createDirectStoreSyncTransport({
        client,
        binding,
        signal: ac.signal,
        onAuthRequired: () => { authCalls++; },
        onConnectionState: (s) => connStates.push(s),
      });
      tr.connect({ storeId: 'primary', sinceSeq: 0, schemaVersion: 1 }, (ev) => {
        if (ev.kind === 'status') evStates.push(ev.state);
      }, ac.signal);
      assert.equal(streams.length, 1);

      await assert.rejects(() => tr.read('primary', { kind: 'sync_meta' }, ac.signal), (e: { status?: number }) => e.status === 401);
      assert.equal(streams[0]!.closed, true, '401 read must close active SSE stream');
      assert.deepEqual(connStates, ['auth_required']);
      assert.deepEqual(evStates, ['auth_required']);
      assert.equal(authCalls, 1);

      // Subsequent read/probeOp/commit/connect must not touch the network while authPaused.
      const hitsBefore = hits.length;
      await assert.rejects(() => tr.read('primary', { kind: 'sync_meta' }, ac.signal), (e: { name?: string }) => e.name === 'AuthRequiredError');
      await assert.rejects(() => tr.probeOp!('primary', 'op-1234', ac.signal), (e: { name?: string }) => e.name === 'AuthRequiredError');
      const cm = await tr.commit({ storeId: 'primary', clientOpId: 'op-1234', preconditions: [], ops: [] }, ac.signal);
      assert.equal(cm.ok, false);
      if (!cm.ok) { assert.equal(cm.kind, 'auth_required'); assert.equal(cm.sent, false); }
      tr.reopen();
      assert.equal(hits.length, hitsBefore, 'authPaused must emit zero extra network requests');
      assert.equal(streams.length, 1, 'reopen() must not restart SSE while authPaused');

      // resumeAuth() reopens SSE and allows reads again.
      status = 200;
      tr.resumeAuth();
      assert.equal(streams.length, 2);
      const ok = await tr.read('primary', { kind: 'sync_meta' }, ac.signal);
      assert.equal(ok.kind, 'sync_meta');
      tr.close();
      ac.abort();
    }

    // (b) SSE onerror: transient network error / 403 / 200-authed stay reconnecting; 401 probes single-flight and trips auth_required.
    {
      let mode: 'net' | '403' | 'ok' | '401' = 'net';
      let probes = 0;
      let hold401: (() => void) | null = null;
      const streams: Array<{ closed: boolean; onopen: (() => void) | null; onerror: (() => void) | null }> = [];
      const client = createImpClient({
        fetch: async () => {
          probes++;
          if (mode === 'net') throw new TypeError('Failed to fetch');
          if (mode === '403') return jsonRes({ error: 'forbidden' }, 403);
          if (mode === 'ok') return jsonRes({ authenticated: true });
          await new Promise<void>((r) => { hold401 = r; });
          return jsonRes({ error: 'unauthorized' }, 401);
        },
        createEventSource: () => {
          const es = { closed: false, onopen: null, onerror: null, addEventListener() {}, close() { this.closed = true; } };
          streams.push(es);
          return es;
        },
      });
      const binding = bindDirectStoreConfig(client, { stores: [{ id: 'primary', url: '/stores/primary' }], activeStoreId: 'primary' });
      const states: string[] = [];
      let authCalls = 0;
      const ac = new AbortController();
      const tr = createDirectStoreSyncTransport({
        client,
        binding,
        signal: ac.signal,
        onAuthRequired: () => { authCalls++; },
        onConnectionState: (s) => states.push(s),
      });
      tr.connect({ storeId: 'primary', sinceSeq: 0 }, () => {}, ac.signal);

      for (const m of ['net', '403', 'ok'] as const) {
        mode = m;
        streams[0]!.onerror?.();
        await flush();
        assert.equal(authCalls, 0, `${m} must not trip auth_required`);
        assert.equal(streams[0]!.closed, false, `${m} must keep SSE open`);
      }

      mode = '401';
      const before = probes;
      streams[0]!.onerror?.();
      streams[0]!.onerror?.();
      assert.equal(probes - before, 1, 'concurrent SSE errors must coalesce into 1 auth probe');
      hold401!();
      await flush();
      assert.equal(authCalls, 1);
      assert.equal(streams[0]!.closed, true);
      assert.equal(states.at(-1), 'auth_required');
      tr.close();
      ac.abort();
    }
  });

  it('handleDirectStoreAuthExpired performs one-shot stale-cookie recovery and never loops on persistent 401', async () => {
    const makeFakeDoc = () => {
      const makeEl = (tag: string): Record<string, unknown> => {
        const children: unknown[] = [];
        const listeners = new Map<string, Array<() => void>>();
        const el: Record<string, unknown> = {
          tagName: tag.toUpperCase(),
          className: '',
          id: '',
          href: '',
          type: '',
          textContent: '',
          hidden: false,
          disabled: false,
          dataset: {} as Record<string, string>,
          children,
          ownerDocument: doc,
          setAttribute() {},
          append(...xs: unknown[]) { children.push(...xs); },
          appendChild(x: unknown) { children.push(x); return x; },
          replaceChildren(...xs: unknown[]) { children.length = 0; children.push(...xs); },
          contains(x: unknown) { return children.includes(x); },
          addEventListener(t: string, fn: () => void) {
            const arr = listeners.get(t) ?? [];
            arr.push(fn);
            listeners.set(t, arr);
          },
          click() { for (const fn of listeners.get('click') ?? []) fn(); },
          focus() {},
        };
        return el;
      };
      const doc: Record<string, unknown> = { createElement: makeEl, defaultView: null };
      return { root: makeEl('div') as unknown as HTMLElement };
    };
    const makeWin = () => {
      const map = new Map<string, string>();
      return {
        sessionStorage: {
          getItem: (k: string) => map.get(k) ?? null,
          setItem: (k: string, v: string) => { map.set(k, v); },
          removeItem: (k: string) => { map.delete(k); },
        },
      } as unknown as Window;
    };

    const win = makeWin();
    const { root } = makeFakeDoc();
    const hits: string[] = [];
    const navs: string[] = [];
    let teardowns = 0;
    let staleCookie = true;
    const client = createImpClient({
      fetch: async (input, init) => {
        const u = String(input);
        hits.push(`${init?.method ?? 'GET'} ${u}`);
        if (u.endsWith('/api/auth/logout')) { staleCookie = false; return jsonRes({ ok: true }); }
        return staleCookie ? jsonRes({ error: 'unauthorized' }, 401) : jsonRes({ authenticated: true });
      },
    });
    const binding = bindDirectStoreConfig(client, { stores: [{ id: 'primary', url: '/stores/primary' }], activeStoreId: 'primary' });

    const first = await handleDirectStoreAuthExpired({
      root, client, binding, basePath: '', win,
      teardown: () => { teardowns++; },
      navigate: (u) => navs.push(u),
    });
    assert.equal(first, 'recovered');
    assert.equal(teardowns, 1);
    assert.deepEqual(navs, ['/']);
    assert.deepEqual(hits, ['POST /stores/primary/api/auth/logout', 'GET /stores/primary/api/auth/status']);

    // Second expiry in the same session (before a live SSE clears the flag) must NOT auto-logout or navigate again.
    hits.length = 0;
    const second = await handleDirectStoreAuthExpired({
      root, client, binding, basePath: '/imp', win,
      navigate: (u) => navs.push(u),
    });
    assert.equal(second, 'prompted');
    assert.deepEqual(hits, [], 'session guard must prevent repeated auto-rebootstrap');
    assert.deepEqual(navs, ['/'], 'must never loop navigate()');
    const gate = (root as unknown as { children: Array<{ dataset: Record<string, string> }> }).children[0]!;
    assert.equal(gate.dataset['impAuthRequired'], '1');
  });

  it('routes Direct-Store provider setup ops, empty fallback, one-way approvals, and HPKE-sealed secrets', async () => {
    const kp = await globalThis.crypto.subtle.generateKey({ name: 'ECDH', namedCurve: 'P-256' }, true, ['deriveBits']);
    const rawPub = new Uint8Array(await globalThis.crypto.subtle.exportKey('raw', kp.publicKey));
    const pubB64 = Buffer.from(rawPub).toString('base64url');
    let sealOwner = 'agent:lead';
    let listForbidden = false;
    const commits: Array<{ op: string; door: string; params: Record<string, unknown>; hasApproval: boolean; assignedTo: string | undefined; raw: string }> = [];
    const results = new Map<string, Record<string, unknown>>();

    const client = createImpClient({
      fetch: async (input, init) => {
        const u = String(input);
        const raw = typeof init?.body === 'string' ? init.body : '';
        const b = raw ? JSON.parse(raw) : null;
        if (u === 'http://127.0.0.1:7712/api/auth/status') {
          return jsonRes({ authenticated: true, principal: 'human:owner', scope: 'owner' });
        }
        if (u === 'http://127.0.0.1:7712/api/v1/read') {
          const rd = b.read;
          if (rd?.Nodes?.tags?.includes('plugin_setup')) {
            return jsonRes({ result: { Nodes: [] } });
          }
          if (rd?.Node?.id === 'system:host_seal_key') {
            return jsonRes({
              result: {
                Node: {
                  id: 'system:host_seal_key',
                  owner: sealOwner,
                  tags: ['kind:system', 'kind:host_seal_key', 'visibility:owner_only'],
                  body: {
                    key_id: 'kid-1',
                    boot_id: 'boot-1',
                    alg: 'hpke-p256-hkdf-sha256-aes256gcm',
                    public_key_b64: pubB64,
                    expires_at_ms: Date.now() + 600_000,
                  },
                  version: 1,
                  updated_at: Date.now(),
                },
              },
            }, 200, { 'x-imp-store-uid': 'store-uid-7515' });
          }
          if (rd?.Node?.id?.startsWith('cmd:')) {
            return jsonRes({
              result: {
                Node: {
                  id: rd.Node.id,
                  tags: ['agent_command', 'status:succeeded'],
                  body: { result: results.get(rd.Node.id) ?? { ok: true } },
                  version: 2,
                  updated_at: Date.now(),
                },
              },
            });
          }
          return jsonRes({ result: { Node: null } });
        }
        if (u === 'http://127.0.0.1:7712/api/v1/commit') {
          const ops = (b.ops ?? []) as Array<{
            PutNode?: { id: string; tags: string[]; body: Record<string, unknown> };
            PutEdge?: { src: string; dst: string; kind?: string };
          }>;
          const cmdOp = ops.find((o) => o.PutNode?.id?.startsWith('cmd:'))?.PutNode;
          const hasApproval = ops.some((o) => o.PutNode?.id?.startsWith('approval:') && o.PutNode.body['op'] === cmdOp?.body['op']);
          const assignedTo = ops.find((o) => o.PutEdge?.src === cmdOp?.id && o.PutEdge?.kind === 'assigned_to')?.PutEdge?.dst;
          if (cmdOp) {
            const op = String(cmdOp.body['op']);
            if (op === 'setup.list' && listForbidden) {
              return jsonRes({ ok: false, code: 'E_APPROVAL_REQUIRED', error: 'forbidden' }, 403);
            }
            commits.push({ op, door: String(cmdOp.body['door']), params: cmdOp.body['params'] as Record<string, unknown>, hasApproval, assignedTo, raw });
            if (op === 'setup.list') {
              results.set(cmdOp.id, { plugins: [{ plugin: 'claude', enabled: false, has_setup: true, is_harness_provider: true, state: 'needs_binary', badge: 'Needs CLI', summary: 'Install claude' }] });
            } else if (op === 'setup.toggle_plugin') {
              results.set(cmdOp.id, { ok: true, plugin: 'claude', enabled: true, hot_reloaded: false, activation: 'saved_for_next_run' });
            } else {
              results.set(cmdOp.id, { ok: true, plugin: 'gemini', key: 'GEMINI_API_KEY' });
            }
          }
          return jsonRes({ head_seq: commits.length + 1, nodes: [] }, 200);
        }
        return jsonRes({ error: `unexpected ${u}` }, 500);
      },
    });
    const binding = bindDirectStoreConfig(client, { stores: [{ id: 'main', url: 'http://127.0.0.1:7712' }], activeStoreId: 'main' });
    (globalThis as Record<string, unknown>)['__impDirectStoreConfig'] = binding.config;
    try {
      const api = createHttpProviderSetupApi(client);
      const list = await api.listSetup();
      assert.equal(list.plugins[0]?.plugin, 'claude');

      listForbidden = true;
      const empty = await api.listSetup();
      assert.deepEqual(empty.plugins, []);
      listForbidden = false;

      const toggled = await api.togglePlugin('claude', true);
      assert.equal(toggled?.activation, 'saved_for_next_run');
      await api.verifySetup('gemini', { target: 'secret' });
      await api.setCredentialMode!('claude', 'cli_login');
      await api.startAuth!('codex', { action: 'device_login', confirmed: true });
      await api.getAuthStatus!('codex', undefined, { refresh: true });
      await api.cancelAuth!('codex', 'sess-1');
      await api.deleteSecret!('gemini', 'GEMINI_API_KEY');

      const secret = 'example-test-key-7515-never-leak';
      await api.putSecret('gemini', { key: 'GEMINI_API_KEY', value: secret });
      await assert.rejects(
        () => api.putSecret('acp', { key: 'GEMINI_API_KEY', grant_existing: true, confirmed: true }),
        /imp secret set GEMINI_API_KEY --plugin acp --grant/,
      );
      sealOwner = 'agent:worker1';
      await assert.rejects(
        () => api.putSecret('gemini', { key: 'GEMINI_API_KEY', value: secret }),
        /untrusted/i,
      );

      assert.deepEqual(
        commits.map((c) => [c.op, c.door, c.hasApproval, c.assignedTo]),
        [
          ['setup.list', 'read', false, 'agent:lead'],
          ['setup.toggle_plugin', 'two_way', false, 'agent:lead'],
          ['plugin.setup.verify', 'two_way', false, 'agent:lead'],
          ['plugin.group.config', 'two_way', false, 'agent:lead'],
          ['plugin.setup.auth', 'two_way', false, 'agent:lead'],
          ['setup.auth_status', 'read', false, 'agent:lead'],
          ['plugin.setup.auth.cancel', 'two_way', false, 'agent:lead'],
          ['setup.secret_delete', 'one_way', true, 'agent:lead'],
          ['setup.secret_set_sealed', 'two_way', false, 'agent:lead'],
        ],
      );
      const modeCommit = commits.find((c) => c.op === 'plugin.group.config')!;
      assert.deepEqual(modeCommit.params, { group: 'claude', config: { credential_mode: 'cli_login' } });
      const sealedCommit = commits.find((c) => c.op === 'setup.secret_set_sealed')!;
      assert.equal(sealedCommit.params['alg'], 'hpke-p256-hkdf-sha256-aes256gcm');
      assert.equal(sealedCommit.raw.includes(secret), false, 'plaintext secret must never enter Store commit');
    } finally {
      delete (globalThis as Record<string, unknown>)['__impDirectStoreConfig'];
    }
  });

  it('requests max_body_bytes for >16 KiB command results and plugin_setup reads, and fails closed on truncation', async () => {
    const DEFAULT_CAP = 16 * 1024;
    const pad = 'x'.repeat(7_000);
    const makeReports = () => ['acp', 'claude', 'codex', 'gemini'].map((plugin) => ({
      plugin,
      enabled: plugin === 'acp',
      has_setup: true,
      is_harness_provider: true,
      state: 'needs_binary',
      badge: 'Needs CLI',
      summary: `Setup ${plugin}`,
      credential_mode: plugin === 'acp' ? 'cli_login' : 'auto',
      onboarding: { docs_url: `https://docs.example.com/${plugin}`, update_instructions: pad, steps: [] },
    }));
    const fullReports = makeReports();
    assert.ok(Buffer.byteLength(JSON.stringify({ plugins: fullReports })) > 26_000);

    let forceTruncateCmd = false;
    let forceTruncateNode = false;
    let inlineTruncated = false;
    let cmdMode: 'ok' | 'payload_too_large' | 'malformed' = 'ok';
    let projected: Array<Record<string, unknown>> = fullReports;
    const cmdNodes = new Map<string, { tags: string[]; body: Record<string, unknown> }>();
    const seenMaxBytes: Array<{ kind: string; max: unknown }> = [];

    const client = createImpClient({
      fetch: async (input, init) => {
        const u = String(input);
        const raw = typeof init?.body === 'string' ? init.body : '';
        const b = raw ? JSON.parse(raw) : null;
        if (u === 'http://127.0.0.1:7713/api/v1/read') {
          const cap = typeof b?.max_body_bytes === 'number' ? b.max_body_bytes : DEFAULT_CAP;
          const rd = b?.read;
          if (rd?.Nodes?.tags?.includes('plugin_setup')) {
            seenMaxBytes.push({ kind: 'plugin_setup', max: b?.max_body_bytes });
            let anyTrunc = false;
            const nodes = projected.map((rep) => {
              const bytes = Buffer.byteLength(JSON.stringify(rep));
              const trunc = forceTruncateNode || bytes > cap;
              if (trunc) anyTrunc = true;
              return {
                id: `plugin_setup:${String(rep['plugin'])}`,
                owner: 'agent:lead',
                tags: ['plugin_setup', 'system'],
                body: trunc ? { body_truncated: true, body_bytes: bytes } : rep,
                version: 1,
                updated_at: 100,
              };
            });
            return jsonRes({ result: { Nodes: nodes }, ...(anyTrunc ? { body_truncated: true } : {}) });
          }
          if (rd?.Node?.id?.startsWith('cmd:')) {
            seenMaxBytes.push({ kind: 'cmd', max: b?.max_body_bytes });
            const entry = cmdNodes.get(rd.Node.id);
            if (!entry) return jsonRes({ result: { Node: null } });
            const bytes = Buffer.byteLength(JSON.stringify(entry.body));
            const trunc = forceTruncateCmd || bytes > cap;
            return jsonRes({
              result: {
                Node: {
                  id: rd.Node.id,
                  owner: 'human:owner',
                  tags: entry.tags,
                  body: trunc ? { body_truncated: true, body_bytes: bytes } : entry.body,
                  version: 2,
                  updated_at: 100,
                },
              },
              ...(trunc ? { body_truncated: true } : {}),
            });
          }
          return jsonRes({ result: { Node: null } });
        }
        if (u === 'http://127.0.0.1:7713/api/v1/commit') {
          const ops = (b?.ops ?? []) as Array<{ PutNode?: { id: string; body: Record<string, unknown> } }>;
          const cmd = ops.find((o) => o.PutNode?.id?.startsWith('cmd:'))!.PutNode!;
          if (cmdMode === 'payload_too_large') {
            cmdNodes.set(cmd.id, {
              tags: ['agent_command', 'status:failed'],
              body: { ...cmd.body, error: { code: 'E_PAYLOAD_TOO_LARGE', message: 'result exceeds 256 KiB' } },
            });
          } else if (cmdMode === 'malformed') {
            cmdNodes.set(cmd.id, {
              tags: ['agent_command', 'status:succeeded'],
              body: { ...cmd.body, result: { ok: true } },
            });
          } else {
            cmdNodes.set(cmd.id, {
              tags: ['agent_command', 'status:succeeded'],
              body: { ...cmd.body, result: { plugins: fullReports } },
            });
          }
          const inline = inlineTruncated
            ? [{ id: cmd.id, owner: 'human:owner', tags: ['agent_command', 'status:succeeded'], body: { body_truncated: true, body_bytes: 28_000 }, version: 2, updated_at: 100 }]
            : [];
          return jsonRes({ head_seq: 2, nodes: inline });
        }
        return jsonRes({ error: `unexpected ${u}` }, 500);
      },
    });

    const binding = bindDirectStoreConfig(client, { stores: [{ id: 'main', url: 'http://127.0.0.1:7713' }], activeStoreId: 'main' });
    (globalThis as Record<string, unknown>)['__impDirectStoreConfig'] = binding.config;
    try {
      const api = createHttpProviderSetupApi(client);

      // 1. >26 KiB setup.list succeeds against a 16 KiB default-truncating Store HTTP server.
      const refreshed = await api.listSetup(undefined, { refresh: true });
      assert.deepEqual(refreshed.plugins?.map((p) => p.plugin), ['acp', 'claude', 'codex', 'gemini']);
      assert.equal(refreshed.plugins[0]?.credential_mode, 'cli_login');
      assert.ok((seenMaxBytes[0]?.max as number) >= 1_048_576, 'dispatchAgentCommand must request >= 1 MiB max_body_bytes');

      // 2. Truncated inline commit node is skipped and re-read with max_body_bytes.
      inlineTruncated = true;
      const fromFullRead = await api.listSetup(undefined, { refresh: true });
      assert.equal(fromFullRead.plugins.length, 4);
      inlineTruncated = false;

      // 3. dispatchAgentCommand fails closed with 409 E_BODY_TRUNCATED instead of returning { body_truncated: true }.
      forceTruncateCmd = true;
      await assert.rejects(
        () => dispatchAgentCommand(client, binding, { op: 'setup.list', door: 'read', params: { refresh: true }, targetActor: 'agent:lead' }),
        (err: unknown) => {
          const rec = err as { status?: number; code?: string };
          return rec?.status === 409 && rec?.code === 'E_BODY_TRUNCATED';
        },
      );

      // 4. listSetup({ refresh: true }) recovers from projected plugin_setup:* nodes on E_BODY_TRUNCATED / E_PAYLOAD_TOO_LARGE,
      //    and throws loudly when zero projected nodes exist (never returning an empty list).
      const recoveredTrunc = await api.listSetup(undefined, { refresh: true });
      assert.equal(recoveredTrunc.plugins.length, 4);
      projected = [];
      await assert.rejects(
        () => api.listSetup(undefined, { refresh: true }),
        (err: unknown) => (err as { code?: string })?.code === 'E_BODY_TRUNCATED',
      );
      // 4b. A failed command whose body is truncated keeps E_AGENT_COMMAND_FAILED (never masked by stale projections).
      projected = fullReports;
      cmdMode = 'payload_too_large';
      await assert.rejects(
        () => api.listSetup(undefined, { refresh: true }),
        (err: unknown) => {
          const rec = err as { code?: string; message?: string };
          return rec?.code === 'E_AGENT_COMMAND_FAILED' && /truncated/i.test(rec.message ?? '');
        },
      );
      forceTruncateCmd = false;

      const recoveredLarge = await api.listSetup(undefined, { refresh: true });
      assert.equal(recoveredLarge.plugins.length, 4);

      // 5. Malformed setup.list payload missing plugins[] is rejected loudly.
      cmdMode = 'malformed';
      await assert.rejects(
        () => api.listSetup(undefined, { refresh: true }),
        (err: unknown) => (err as { code?: string })?.code === 'E_INVALID_SETUP_RESPONSE',
      );
      cmdMode = 'ok';

      // 6. fetchProviderSetupDirect requests max_body_bytes (handles >16 KiB single node) and rejects truncated nodes.
      projected = [{ ...fullReports[0]!, onboarding: { docs_url: 'https://docs.example.com/acp', update_instructions: 'y'.repeat(20_000), steps: [] } }];
      const bigDirect = await fetchProviderSetupDirect(client, binding);
      assert.equal(bigDirect.plugins.length, 1);
      assert.equal(bigDirect.plugins[0]?.['has_setup'], true);
      assert.ok(seenMaxBytes.filter((s) => s.kind === 'plugin_setup').every((s) => typeof s.max === 'number' && s.max >= 1_048_576));

      forceTruncateNode = true;
      await assert.rejects(
        () => fetchProviderSetupDirect(client, binding),
        (err: unknown) => {
          const rec = err as { status?: number; code?: string };
          return rec?.status === 409 && rec?.code === 'E_BODY_TRUNCATED';
        },
      );
    } finally {
      delete (globalThis as Record<string, unknown>)['__impDirectStoreConfig'];
    }
  });

  it('routes settings.patch, host.restart, plugin.widget_action, attachments.source_*, and /api/settings/raw with error handling', async () => {
    const cmds: Array<{ op: string; door: string; params: Record<string, unknown>; clientOpId: string }> = [];
    const patches: Array<Record<string, unknown>> = [];
    const blobUploads: Array<{ contentType: string | null; size: number }> = [];
    const sha = 'a'.repeat(64);
    let failOp = '';
    let failBlob = false;
    let failStorePatch = false;
    const dsClient = createImpClient({
      fetch: async (input, init) => {
        const u = String(input);
        const m = (init?.method ?? 'GET').toUpperCase();
        if (u === 'http://127.0.0.1:7710/api/v1/blobs' && m === 'POST') {
          if (failBlob) return jsonRes({ error: 'quota exceeded' }, 413, { 'retry-after': '5' });
          const ct = new Headers(init?.headers).get('content-type');
          const file = init?.body as Blob | undefined;
          const size = file?.size ?? 0;
          blobUploads.push({ contentType: ct, size });
          return jsonRes({ id: sha, sha256: sha, mime_type: ct ?? 'application/octet-stream', size_bytes: size }, 200);
        }
        if (u === `http://127.0.0.1:7710/api/v1/blobs/${sha}` && m === 'HEAD') {
          return new Response(null, { status: 200 });
        }
        if (u === 'http://127.0.0.1:7710/api/v1/read') {
          const b = JSON.parse(String(init?.body ?? '{}')) as { read?: Record<string, unknown> };
          const nodeId = (b.read?.['Node'] as { id?: string } | undefined)?.id;
          if (nodeId === 'policy:store.settings') {
            return jsonRes({
              result: {
                Node: { id: 'policy:store.settings', tags: ['policy'], body: { 'models.default': 'claude/opus' }, version: 3, updated_at: 1000 },
              },
            }, 200, { 'x-imp-store-seq': '60' });
          }
          const tags = (b.read?.['Nodes'] as { tags?: string[] } | undefined)?.tags ?? [];
          if (tags.includes('blob_ref')) {
            return jsonRes({
              result: {
                Nodes: [
                  { id: `blob:${sha}`, body: { sha256: sha, mime_type: 'text/plain', name: 'note.txt', size_bytes: 5 }, updated_at: 1234 },
                  { id: 'blob:bad', body: { sha256: 'not-hex' } },
                  { id: `blob:${'b'.repeat(64)}`, deleted: true, body: { sha256: 'b'.repeat(64) } },
                ],
              },
            });
          }
          if (tags.includes('attachment_source')) {
            return jsonRes({
              result: {
                Nodes: [
                  { id: 'src:1', body: { plugin: 'fs', id: 'workspace' } },
                  { id: 'src:bad', body: { plugin: 'fs' } },
                ],
              },
            });
          }
          return jsonRes({ result: { Node: null, Nodes: [] } }, 200, { 'x-imp-store-seq': '60' });
        }
        if (u === 'http://127.0.0.1:7710/api/v1/commit') {
          const b = JSON.parse(String(init?.body ?? '{}')) as { client_op_id: string; ops: Array<Record<string, unknown>> };
          const patchOp = b.ops.find((o) => 'PatchNode' in o)?.['PatchNode'] as Record<string, unknown> | undefined;
          if (patchOp) {
            if (failStorePatch) return jsonRes({ error: 'stale hash', code: 'E_CAS_CONFLICT', server_version: 9 }, 409);
            patches.push(patchOp);
            return jsonRes({ head_seq: 61, nodes: [] }, 200);
          }
          const cmdPut = b.ops
            .map((o) => o['PutNode'] as { id: string; tags?: string[]; body: Record<string, unknown> } | undefined)
            .find((p) => p && (p.id.startsWith('cmd:') || p.tags?.includes('agent_command')))!;
          const op = String(cmdPut.body['op']);
          const door = String(cmdPut.body['door']);
          const params = (cmdPut.body['params'] as Record<string, unknown>) ?? {};
          cmds.push({ op, door, params, clientOpId: b.client_op_id });
          if (failOp === op) {
            return jsonRes({
              head_seq: 62,
              nodes: [{
                id: cmdPut.id,
                tags: ['agent_command', 'status:failed', `op:${op}`],
                owner: 'host',
                body: { error: { code: 'E_CMD_DENIED', message: `${op} rejected` } },
                version: 2,
                updated_at: 2000,
              }],
            });
          }
          let result: unknown = { ok: true };
          if (op === 'plugin.widget_action') result = { echoed: params['action'], door };
          else if (op === 'attachments.source_items') result = { path: params['path'], items: [{ id: 'item-1', name: 'README.md' }] };
          else if (op === 'attachments.source_attach') result = { blobId: sha, name: 'README.md', mime: 'text/markdown', sizeBytes: 12 };
          else if (op === 'attachments.source_upload') result = { blobId: params['blobId'], name: params['name'], mime: params['mime'], sizeBytes: params['sizeBytes'] };
          return jsonRes({
            head_seq: 63,
            nodes: [{
              id: cmdPut.id,
              tags: ['agent_command', 'status:succeeded', `op:${op}`],
              owner: 'host',
              body: { result },
              version: 2,
              updated_at: 2000,
            }],
          });
        }
        return jsonRes({ error: `unexpected ${m} ${u}` }, 404);
      },
    });

    const binding = bindDirectStoreConfig(dsClient, { stores: [{ id: 'main', url: 'http://127.0.0.1:7710' }], activeStoreId: 'main' });
    const backend = createHttpWorkbenchBackend(dsClient, binding.config);
    const sig = new AbortController().signal;

    // 1. settings.patch (mixed store + host op, validateOnly, store 409 conflict, and failed host command).
    const patched = await backend.settings.patchSettings('v3', [
      { op: 'set', path: 'models.default', value: 'claude/sonnet' },
      { op: 'set', path: 'ui.theme', value: 'warm-paper' },
    ], { signal: sig });
    assert.equal(patched.ok, true);
    if (patched.ok) {
      assert.equal(patched.wrote, true);
      assert.deepEqual(patched.changedPaths, ['models.default', 'ui.theme']);
    }
    assert.deepEqual(patches[0], { id: 'policy:store.settings', patch: { 'models.default': 'claude/sonnet' } });
    assert.equal(cmds.at(-1)?.op, 'settings.patch');
    assert.equal(cmds.at(-1)?.door, 'two_way');
    assert.deepEqual(cmds.at(-1)?.params, {
      baseHash: 'v3',
      ops: [{ op: 'set', path: 'ui.theme', value: 'warm-paper' }],
    });

    const validated = await backend.settings.patchSettings('v3', [
      { op: 'set', path: 'ui.density', value: 'compact' },
    ], { validateOnly: true, signal: sig });
    assert.equal(validated.ok, true);
    if (validated.ok) assert.equal(validated.wrote, false);
    assert.equal(cmds.at(-1)?.params['validateOnly'], true);

    failStorePatch = true;
    const conflict = await backend.settings.patchSettings('v2', [{ op: 'unset', path: 'store.label' }], { signal: sig });
    assert.equal(conflict.ok, false);
    if (!conflict.ok) {
      assert.equal(conflict.status, 409);
      assert.equal(conflict.currentBaseHash, 'v9');
    }
    failStorePatch = false;

    failOp = 'settings.patch';
    await assert.rejects(
      () => backend.settings.patchSettings('v3', [{ op: 'set', path: 'ui.theme', value: 'default' }], { signal: sig }),
      (err: unknown) => (err as { code?: string }).code === 'E_CMD_DENIED',
    );
    failOp = '';

    // 2. host.restart over Direct-Store (success -> true, failed command -> false).
    assert.equal(await backend.settings.requestRestart!(), true);
    assert.equal(cmds.at(-1)?.op, 'host.restart');
    assert.equal(cmds.at(-1)?.door, 'one_way');
    assert.deepEqual(cmds.at(-1)?.params, {});
    failOp = 'host.restart';
    assert.equal(await backend.settings.requestRestart!(), false);
    failOp = '';

    // 3. plugin.widget_action (read, default two_way, one-way normalization, optional fields, and error).
    const waRead = await backend.callAction!({
      clientOpId: 'op-wa-1',
      plugin: 'cos',
      action: 'inspect',
      commandId: 'cos.inspect',
      method: 'cos/control',
      blockKind: 'cos.cockpit',
      scopeId: 'proj-alpha',
      door: 'read',
      args: { id: 'd-1' },
      signal: sig,
    });
    assert.deepEqual(waRead, { echoed: 'inspect', door: 'read' });
    assert.equal(cmds.at(-1)?.op, 'plugin.widget_action');
    assert.equal(cmds.at(-1)?.clientOpId, 'op-wa-1');
    assert.deepEqual(cmds.at(-1)?.params, {
      plugin: 'cos',
      action: 'inspect',
      commandId: 'cos.inspect',
      method: 'cos/control',
      blockKind: 'cos.cockpit',
      scopeId: 'proj-alpha',
      args: { id: 'd-1' },
    });
    const waOneWay = await backend.callAction!({ plugin: 'cos', action: 'purge', door: 'one-way', signal: sig });
    assert.deepEqual(waOneWay, { echoed: 'purge', door: 'one_way' });
    const waDefault = await backend.callAction!({ plugin: 'cos', action: 'toggle', signal: sig });
    assert.deepEqual(waDefault, { echoed: 'toggle', door: 'two_way' });
    failOp = 'plugin.widget_action';
    await assert.rejects(
      () => backend.callAction!({ plugin: 'cos', action: 'toggle', signal: sig }),
      /plugin\.widget_action rejected/,
    );
    failOp = '';

    // 4. attachments.source_items, attachments.source_attach, attachments.source_upload (+ blob/source helpers).
    const src: Parameters<NonNullable<typeof backend.listAttachmentSourceItems>>[0] = { plugin: 'fs', id: 'workspace', label: 'Workspace' };
    const items = await backend.listAttachmentSourceItems!(src, { path: '/docs', query: 'read', limit: 15, signal: sig });
    assert.deepEqual(items, { path: '/docs', items: [{ id: 'item-1', name: 'README.md' }] });
    assert.equal(cmds.at(-1)?.op, 'attachments.source_items');
    assert.equal(cmds.at(-1)?.door, 'read');
    assert.deepEqual(cmds.at(-1)?.params, { plugin: 'fs', id: 'workspace', path: '/docs', query: 'read', limit: 15 });

    const attached = await backend.attachSourceItem!(src, 'item-1', sig);
    assert.deepEqual(attached, { blobId: sha, name: 'README.md', mime: 'text/markdown', sizeBytes: 12 });
    assert.equal(cmds.at(-1)?.op, 'attachments.source_attach');
    assert.equal(cmds.at(-1)?.door, 'two_way');
    assert.deepEqual(cmds.at(-1)?.params, { plugin: 'fs', id: 'workspace', itemId: 'item-1' });

    const file = new File(['hello'], 'hello.txt', { type: 'text/plain' });
    const uploaded = await backend.uploadSourceAttachment!(src, file, sig);
    assert.deepEqual(uploaded, { blobId: sha, name: 'hello.txt', mime: 'text/plain', sizeBytes: 5 });
    assert.deepEqual(blobUploads, [{ contentType: 'text/plain', size: 5 }]);
    assert.equal(cmds.at(-1)?.op, 'attachments.source_upload');
    assert.equal(cmds.at(-1)?.door, 'two_way');
    assert.deepEqual(cmds.at(-1)?.params, {
      plugin: 'fs', id: 'workspace', blobId: sha, name: 'hello.txt', mime: 'text/plain', sizeBytes: 5,
    });

    failBlob = true;
    const cmdsBeforeFail = cmds.length;
    await assert.rejects(
      () => backend.uploadSourceAttachment!(src, file, sig),
      (err: unknown) => (err as { status?: number; retryAfterMs?: number }).status === 413
        && (err as { retryAfterMs?: number }).retryAfterMs === 5000,
    );
    assert.equal(cmds.length, cmdsBeforeFail, 'failed blob upload must not dispatch attachments.source_upload');
    failBlob = false;

    failOp = 'attachments.source_attach';
    await assert.rejects(() => backend.attachSourceItem!(src, 'item-1', sig), /attachments\.source_attach rejected/);
    failOp = '';

    const { checkBlobExistsDirect, fetchRecentAttachmentsDirect, fetchAttachmentSourcesDirect } = await import('../direct_store.ts');
    assert.equal(await checkBlobExistsDirect(dsClient, binding, 'not-a-sha', { signal: sig }), false);
    assert.equal(await checkBlobExistsDirect(dsClient, binding, sha, { signal: sig }), true);
    const recent = await fetchRecentAttachmentsDirect(dsClient, binding, { limit: 500, signal: sig });
    assert.equal(recent.length, 1);
    assert.equal(recent[0]?.name, 'note.txt');
    const sources = await fetchAttachmentSourcesDirect(dsClient, binding, { signal: sig });
    assert.deepEqual(sources, [{ plugin: 'fs', id: 'workspace', label: 'fs:workspace' }]);

    // 5. getRawSettings renders Store settings in Direct-Store mode (never the host's config.toml)
    //    and fetches GET /api/settings/raw in HTTP mode.
    assert.equal((await backend.settings.getRawSettings()).file.path, 'policy:store.settings');

    const httpSeen: Array<{ url: string; method: string; cache?: string }> = [];
    let rawOk = true;
    let restartOk = true;
    const httpBackend = createHttpWorkbenchBackend(async (input, init) => {
      const url = String(input);
      const method = (init?.method ?? 'GET').toUpperCase();
      httpSeen.push({ url, method, ...(init?.cache ? { cache: init.cache } : {}) });
      if (url === '/api/settings/raw') {
        return rawOk
          ? jsonRes({ path: '/etc/impromptu/config.toml', baseHash: 'h-raw', content: '[ui]\ntheme = "default"\n' })
          : jsonRes({ error: 'raw settings forbidden' }, 403);
      }
      if (url === '/api/restart' && method === 'POST') {
        return new Response('{}', { status: restartOk ? 200 : 503 });
      }
      return jsonRes({ error: 'unexpected' }, 404);
    }, false);

    const raw = await httpBackend.settings.getRawSettings();
    assert.equal((raw as unknown as Record<string, unknown>)['baseHash'], 'h-raw');
    assert.deepEqual(httpSeen[0], { url: '/api/settings/raw', method: 'GET' });
    rawOk = false;
    await assert.rejects(() => httpBackend.settings.getRawSettings(), /raw settings forbidden/);
    assert.equal(await httpBackend.settings.requestRestart!(), true);
    restartOk = false;
    assert.equal(await httpBackend.settings.requestRestart!(), false);
  });

  it('EC2-EC5: hydrates compact quota_top in Direct-Store, refreshes race-safely, enforces client-side staleness, isolates stores/auth/offline, and preserves non-quota chromeSummary counts', async () => {
    const { signal } = await import('@imp/core/reactive');
    const {
      applyDirectQuotaTopToSignal,
      fetchBootstrapDirect,
      mergeQuotaTopIntoChromeSummary,
      normalizeQuotaTopPayload,
      selectNewestQuotaTopFromNodes,
    } = await import('../direct_store.ts');
    const { formatQuotaSummaryIndicator } = await import('../shell.ts');

    const nowMs = 1_750_000_000_000;
    const binding = {
      config: {
        stores: [
          { id: 'main', url: 'http://127.0.0.1:19991' },
          { id: 'other', url: 'http://127.0.0.1:19992' },
        ],
        activeStoreId: 'main',
      },
      activeStoreId: 'main',
      basePath: '',
    };

    // EC2: deleted & older updated_at_ms quota_top nodes are ignored; newest wins.
    const picked = selectNewestQuotaTopFromNodes(
      [
        { id: 'state:a:quota_top', deleted: false, updated_at: 100, body: { kind: 'quota_top', updated_at_ms: 100, quota_dial: 'lsp', quota_top: { pct: 4.2, window: '5m', health: 'ok', ts_ms: nowMs, stale_after_ms: 900_000 } } },
        { id: 'state:b:quota_top', deleted: true, updated_at: 999, body: { kind: 'quota_top', updated_at_ms: 999, quota_dial: 'lsp', quota_top: { pct: 99, window: '5m', health: 'danger', ts_ms: nowMs, stale_after_ms: 900_000 } } },
        { id: 'state:c:quota_top', deleted: false, updated_at: 500, body: { kind: 'quota_top', updated_at_ms: 500, quota_dial: 'lsp', quota_top: { pct: 10.5, window: '5m', health: 'ok', ts_ms: nowMs, stale_after_ms: 900_000 } } },
      ],
      nowMs,
    );
    assert.equal(picked.quotaTop?.pct, 10.5);
    assert.equal(picked.quotaTop?.health, 'ok');
    assert.equal(picked.quotaTop?.window, '5m');

    // EC4: missing node -> null (-> '—'), expired ts_ms + stale_after_ms < now -> stale ring with null pct.
    assert.equal(selectNewestQuotaTopFromNodes([], nowMs).quotaTop, null);
    assert.equal(formatQuotaSummaryIndicator(null, 'Quota').gauge, null);
    const expired = normalizeQuotaTopPayload(
      { pct: 10.5, window: '5m', health: 'ok', ts_ms: nowMs - 950_000, stale_after_ms: 900_000 },
      nowMs,
    );
    assert.equal(expired?.health, 'stale');
    assert.equal(expired?.pct, null);
    const staleInd = formatQuotaSummaryIndicator(expired, 'Quota');
    assert.equal(staleInd.gauge, null);
    assert.equal(staleInd.glyph, 'ring');
    assert.equal(staleInd.tone, 'neutral');

    // EC5: mergeQuotaTopIntoChromeSummary preserves existing non-quota counts/tasks/extras without zeroing.
    const existingCs = Object.freeze({
      seq: 10,
      storeId: 'main',
      waitingCount: 3,
      waitingForMeCount: 2,
      openApprovals: 1,
      activeTasks: 7,
      tasks: { count: 7 },
      extras: { diff_attention: 4 },
    });
    const merged = mergeQuotaTopIntoChromeSummary(existingCs, {
      storeId: 'main',
      seq: 12,
      quotaTop: picked.quotaTop,
      updatedAtMs: 500,
    }) as Record<string, unknown>;
    assert.equal(merged['waitingCount'], 3);
    assert.equal(merged['waitingForMeCount'], 2);
    assert.equal(merged['openApprovals'], 1);
    assert.equal(merged['activeTasks'], 7);
    assert.deepEqual(merged['tasks'], { count: 7 });
    assert.equal((merged['extras'] as Record<string, unknown>)['diff_attention'], 4);
    assert.equal(((merged['extras'] as Record<string, unknown>)['quota_top'] as Record<string, unknown>)['pct'], 10.5);

    // EC4: store switch, offline, and authPaused reject stale updates cleanly.
    const csSig = signal<Readonly<Record<string, unknown>> | null>(existingCs);
    assert.equal(
      applyDirectQuotaTopToSignal(csSig, { storeId: 'other', seq: 20, quotaTop: { pct: 88, window: '5m', health: 'warn' }, updatedAtMs: 900 }, { activeStoreId: 'main', binding }),
      false,
    );
    assert.equal(
      applyDirectQuotaTopToSignal(csSig, { storeId: 'main', seq: 21, quotaTop: { pct: 88, window: '5m', health: 'warn' }, updatedAtMs: 900 }, { activeStoreId: 'main', binding, authPaused: true }),
      false,
    );
    assert.equal(
      applyDirectQuotaTopToSignal(csSig, { storeId: 'main', seq: 22, quotaTop: { pct: 88, window: '5m', health: 'warn' }, updatedAtMs: 900 }, { activeStoreId: 'main', binding, offline: true }),
      false,
    );

    // EC3: fetchBootstrapDirect piggybacks { Nodes: { tags: ['quota_top'], limit: 4 } } and never pulls quota_summary.
    const readBodies: unknown[] = [];
    let quotaTopReadCount = 0;
    let delayedNodeReady = false;
    const sseHandlers = new Map<string, Array<(ev: MessageEvent<string>) => void>>();
    const dsClient = createImpClient({
      fetch: async (input, init) => {
        const u = String(input);
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) : null;
        const read = body?.read ?? body;
        readBodies.push(read);
        if (u.endsWith('/api/v1/read') && read?.Snapshot) {
          return jsonRes({
            head_seq: 100,
            result: {
              Snapshot: {
                seq: 100,
                results: [
                  { Nodes: [] },
                  { Nodes: [] },
                  {
                    Nodes: [
                      {
                        id: 'state:agent:discover:models.quota_top',
                        tags: ['state', 'quota_top'],
                        version: 1,
                        updated_at: nowMs,
                        deleted: false,
                        body: { kind: 'quota_top', updated_at_ms: nowMs, quota_dial: 'lsp', quota_top: { pct: 10.5, window: '5m', health: 'ok', ts_ms: nowMs, stale_after_ms: 900_000 } },
                      },
                    ],
                  },
                ],
              },
            },
          });
        }
        if (u.endsWith('/api/v1/read') && read?.Nodes?.tags?.includes('quota_top')) {
          quotaTopReadCount += 1;
          const pct = delayedNodeReady ? 33.2 : 10.5;
          const upd = delayedNodeReady ? nowMs + 5_000 : nowMs;
          return jsonRes({
            head_seq: delayedNodeReady ? 105 : 101,
            result: {
              Nodes: [
                {
                  id: 'state:agent:discover:models.quota_top',
                  tags: ['state', 'quota_top'],
                  version: delayedNodeReady ? 2 : 1,
                  updated_at: upd,
                  deleted: false,
                  body: { kind: 'quota_top', updated_at_ms: upd, quota_dial: 'lsp', quota_top: { pct, window: '5m', health: 'ok', ts_ms: upd, stale_after_ms: 900_000 } },
                },
              ],
            },
          });
        }
        return jsonRes({ error: 'unexpected' }, 404);
      },
      createEventSource: () => ({
        onopen: null,
        onerror: null,
        addEventListener(type, fn) {
          const arr = sseHandlers.get(type) ?? [];
          arr.push(fn as (ev: MessageEvent<string>) => void);
          sseHandlers.set(type, arr);
        },
        close() {},
      }),
    });

    const boot = await fetchBootstrapDirect(dsClient, binding, { includeMessages: false, now: () => nowMs });
    assert.equal(boot.quotaTop?.pct, 10.5);
    const snapReads = (readBodies[0] as { Snapshot: { reads: Array<{ Nodes?: { tags?: string[]; limit?: number } }> } }).Snapshot.reads;
    assert.ok(snapReads.some((r) => r.Nodes?.tags?.includes('quota_top') && r.Nodes.limit === 4));
    assert.equal(snapReads.some((r) => r.Nodes?.tags?.includes('quota_summary')), false);

    // EC3: race-safe refresh when `quota.updated` precedes `PutNode` commit (bounded follow-up read catches 33.2%).
    let clockMs = nowMs;
    const liveCs = signal<Readonly<Record<string, unknown>> | null>(null);
    const syncSig = signal({ storeId: 'main', phase: 'live', authRequired: false });
    const ac = new AbortController();
    const tr = createDirectStoreSyncTransport({
      client: dsClient,
      binding,
      signal: ac.signal,
      now: () => clockMs,
      chromeSummary: liveCs,
      sync: syncSig,
    });
    tr.connect({ storeId: 'main', sinceSeq: 0 }, () => {}, ac.signal);
    for (const fn of sseHandlers.get('hello') ?? []) {
      fn({ data: JSON.stringify({ head_seq: 100, store_uid: 'uid-1', schema_version: 1, events_floor_seq: 1 }) } as MessageEvent<string>);
    }
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(((liveCs.peek()?.['extras'] as Record<string, unknown>)?.['quota_top'] as Record<string, unknown>)?.['pct'], 10.5);
    assert.equal(quotaTopReadCount, 0, 'cold hello reuses fetchBootstrapDirect quota_top seed without extra read');

    // Emit `quota.updated` BEFORE the new node lands; flip delayedNodeReady right after the first read.
    for (const fn of sseHandlers.get('store_event') ?? []) {
      fn({ data: JSON.stringify({ seq: 102, kind: 'quota.updated', target: 'quota', payload: {} }) } as MessageEvent<string>);
    }
    await new Promise((r) => setTimeout(r, 20));
    delayedNodeReady = true;
    await new Promise((r) => setTimeout(r, 320));
    assert.ok(quotaTopReadCount >= 2, `expected follow-up read, got ${quotaTopReadCount}`);
    assert.equal(((liveCs.peek()?.['extras'] as Record<string, unknown>)?.['quota_top'] as Record<string, unknown>)?.['pct'], 33.2);

    // Direct `node.put` SSE frame updates immediately without extra read.
    const readsBeforePut = quotaTopReadCount;
    for (const fn of sseHandlers.get('store_event') ?? []) {
      fn({
        data: JSON.stringify({
          seq: 106,
          kind: 'node.put',
          target: 'node:state:agent:discover:models.quota_top',
          payload: {
            node: {
              id: 'state:agent:discover:models.quota_top',
              tags: ['state', 'quota_top'],
              version: 3,
              updated_at: nowMs + 10_000,
              body: { kind: 'quota_top', updated_at_ms: nowMs + 10_000, quota_dial: 'lsp', quota_top: { pct: 77.4, window: '5m', health: 'warn', ts_ms: nowMs + 10_000, stale_after_ms: 900_000 } },
            },
          },
        }),
      } as MessageEvent<string>);
    }
    assert.equal(quotaTopReadCount, readsBeforePut);
    assert.equal(((liveCs.peek()?.['extras'] as Record<string, unknown>)?.['quota_top'] as Record<string, unknown>)?.['pct'], 77.4);
    assert.equal(((liveCs.peek()?.['extras'] as Record<string, unknown>)?.['quota_top'] as Record<string, unknown>)?.['health'], 'warn');

    ac.abort();
    tr.close();
  });

  it('skips standalone quota_top read on warm hello, seeds from fetchSettingsValuesDirect, and clears seed on pauseAuth', async () => {
    const { signal } = await import('@imp/core/reactive');
    const { fetchSettingsValuesDirect } = await import('../direct_store.ts');

    const nowMs = 1_750_000_000_000;
    const binding = {
      config: { stores: [{ id: 'main', url: 'http://127.0.0.1:19993' }], activeStoreId: 'main' },
      activeStoreId: 'main',
      basePath: '',
    };
    let standaloneReads = 0;
    let snapSeq = 200;
    let snapPct = 42.5;
    const snapReadsSeen: unknown[][] = [];
    const sseHandlers = new Map<string, Array<(ev: MessageEvent<string>) => void>>();
    const dsClient = createImpClient({
      fetch: async (input, init) => {
        const u = String(input);
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) : null;
        const read = body?.read ?? body;
        if (u.endsWith('/api/v1/read') && read?.Snapshot) {
          snapReadsSeen.push(read.Snapshot.reads);
          return jsonRes({
            head_seq: snapSeq,
            result: {
              Snapshot: {
                seq: snapSeq,
                results: [
                  { Node: null },
                  { Nodes: [] },
                  { Nodes: [] },
                  {
                    Nodes: [{
                      id: 'state:agent:discover:models.quota_top',
                      tags: ['state', 'quota_top'],
                      version: 1,
                      updated_at: nowMs,
                      deleted: false,
                      body: { kind: 'quota_top', updated_at_ms: nowMs, quota_top: { pct: snapPct, window: '5m', health: 'ok', ts_ms: nowMs, stale_after_ms: 900_000 } },
                    }],
                  },
                ],
              },
            },
          });
        }
        if (u.endsWith('/api/v1/read') && read?.Nodes?.tags?.includes('quota_top')) {
          standaloneReads += 1;
          return jsonRes({ head_seq: 210, result: { Nodes: [] } });
        }
        return jsonRes({ error: 'unexpected' }, 404);
      },
      createEventSource: () => ({
        onopen: null,
        onerror: null,
        addEventListener(type, fn) {
          const arr = sseHandlers.get(type) ?? [];
          arr.push(fn as (ev: MessageEvent<string>) => void);
          sseHandlers.set(type, arr);
        },
        close() {},
      }),
    });

    const liveCs = signal<Readonly<Record<string, unknown>> | null>(null);
    const syncSig = signal({ storeId: 'main', phase: 'live', authRequired: false });
    const ac = new AbortController();
    const tr = createDirectStoreSyncTransport({
      client: dsClient,
      binding,
      signal: ac.signal,
      now: () => nowMs,
      chromeSummary: liveCs,
      sync: syncSig,
    });
    tr.connect({ storeId: 'main', sinceSeq: 200 }, () => {}, ac.signal);
    for (const fn of sseHandlers.get('hello') ?? []) {
      fn({ data: JSON.stringify({ head_seq: 200, store_uid: 'uid-w', schema_version: 1, events_floor_seq: 1 }) } as MessageEvent<string>);
    }
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(standaloneReads, 0, 'warm hello must not issue a standalone quota_top read');

    await fetchSettingsValuesDirect(dsClient, binding);
    assert.equal(standaloneReads, 0);
    assert.ok((snapReadsSeen[0] as Array<{ Nodes?: { tags?: string[]; limit?: number } }>).some(
      (r) => r.Nodes?.tags?.includes('quota_top') && r.Nodes.limit === 4,
    ));
    assert.equal(((liveCs.peek()?.['extras'] as Record<string, unknown>)?.['quota_top'] as Record<string, unknown>)?.['pct'], 42.5);

    // Newer node.deleted (seq 205) must not be clobbered by a stale snapshot seed (seq 202).
    for (const fn of sseHandlers.get('store_event') ?? []) {
      fn({
        data: JSON.stringify({ seq: 205, kind: 'node.deleted', target: 'node:state:agent:discover:models.quota_top', payload: { id: 'state:agent:discover:models.quota_top' } }),
      } as MessageEvent<string>);
    }
    assert.equal((liveCs.peek()?.['extras'] as Record<string, unknown> | undefined)?.['quota_top'], undefined);
    snapSeq = 202;
    snapPct = 99;
    await fetchSettingsValuesDirect(dsClient, binding);
    assert.equal((liveCs.peek()?.['extras'] as Record<string, unknown> | undefined)?.['quota_top'], undefined);

    // pauseAuth clears the shared binding seed so a subsequent cold connect cannot reuse it.
    tr.pauseAuth();
    sseHandlers.clear();
    liveCs.value = null;
    tr.resumeAuth();
    tr.connect({ storeId: 'main', sinceSeq: 0 }, () => {}, ac.signal);
    for (const fn of sseHandlers.get('hello') ?? []) {
      fn({ data: JSON.stringify({ head_seq: 202, store_uid: 'uid-w', schema_version: 1, events_floor_seq: 1 }) } as MessageEvent<string>);
    }
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(standaloneReads, 1, 'cold hello after pauseAuth refreshes instead of reusing stale seed');
    assert.equal((liveCs.peek()?.['extras'] as Record<string, unknown> | undefined)?.['quota_top'], undefined);

    ac.abort();
    tr.close();
  });

  it('re-reads quota_top when a commit lands between the cold seed and the SSE hello', async () => {
    const { signal } = await import('@imp/core/reactive');
    const { fetchSettingsValuesDirect } = await import('../direct_store.ts');

    const nowMs = 1_750_000_000_000;
    const binding = {
      config: { stores: [{ id: 'main', url: 'http://127.0.0.1:19992' }], activeStoreId: 'main' },
      activeStoreId: 'main',
      basePath: '',
    };
    const headline = (pct: number) => ({
      id: 'quota-top:primary', tags: ['state', 'quota_top'], version: 1, updated_at: nowMs, deleted: false,
      body: { kind: 'quota_top', updated_at_ms: nowMs, quota_top: { pct, window: '5m', health: 'ok', ts_ms: nowMs, stale_after_ms: 900_000 } },
    });
    let standaloneReads = 0;
    const hello: Array<(ev: MessageEvent<string>) => void> = [];
    const dsClient = createImpClient({
      fetch: async (_input, init) => {
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) : null;
        const read = body?.read ?? body;
        if (read?.Snapshot) {
          return jsonRes({ head_seq: 200, result: { Snapshot: { seq: 200, results: [{ Node: null }, { Nodes: [] }, { Nodes: [] }, { Nodes: [] }] } } });
        }
        if (read?.Nodes?.tags?.includes('quota_top')) {
          standaloneReads += 1;
          return jsonRes({ head_seq: 203, result: { Nodes: [headline(12.5)] } });
        }
        return jsonRes({ error: 'unexpected' }, 404);
      },
      createEventSource: () => ({
        onopen: null,
        onerror: null,
        addEventListener(type, fn) { if (type === 'hello') hello.push(fn as (ev: MessageEvent<string>) => void); },
        close() {},
      }),
    });
    const cs = signal<Readonly<Record<string, unknown>> | null>(null);
    const ac = new AbortController();
    const tr = createDirectStoreSyncTransport({
      client: dsClient, binding, signal: ac.signal, now: () => nowMs, chromeSummary: cs,
      sync: signal({ storeId: 'main', phase: 'live', authRequired: false }),
    });
    tr.connect({ storeId: 'main', sinceSeq: 0 }, () => {}, ac.signal);
    // Seeded (empty) at seq 200. The headline commits at 203, then the stream opens at head 203 without replaying it.
    await fetchSettingsValuesDirect(dsClient, binding);
    const sayHello = (head: number): void => {
      for (const fn of hello) fn({ data: JSON.stringify({ head_seq: head, store_uid: 'uid-c', schema_version: 1, events_floor_seq: 1 }) } as MessageEvent<string>);
    };
    sayHello(200);
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(standaloneReads, 0, 'an up-to-date seed needs no extra read');
    sayHello(203);
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(standaloneReads, 1);
    assert.equal(((cs.peek()?.['extras'] as Record<string, unknown>)?.['quota_top'] as Record<string, unknown>)?.['pct'], 12.5);
    ac.abort();
    tr.close();
  });

  it('re-reads quota_top when a store reset discards the read in flight', async () => {
    const { signal } = await import('@imp/core/reactive');

    const nowMs = 1_750_000_000_000;
    const binding = {
      config: { stores: [{ id: 'main', url: 'http://127.0.0.1:19992' }], activeStoreId: 'main' },
      activeStoreId: 'main',
      basePath: '',
    };
    let reads = 0;
    let releaseFirst!: () => void;
    const firstHeld = new Promise<void>((r) => { releaseFirst = r; });
    const listeners = new Map<string, Array<(ev: MessageEvent<string>) => void>>();
    const dsClient = createImpClient({
      fetch: async (_input, init) => {
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) : null;
        const read = body?.read ?? body;
        if (!read?.Nodes?.tags?.includes('quota_top')) return jsonRes({ error: 'unexpected' }, 404);
        reads += 1;
        if (reads === 1) await firstHeld;
        return jsonRes({
          head_seq: 20,
          result: { Nodes: [{
            id: 'quota-top:primary', tags: ['state', 'quota_top'], version: 1, updated_at: nowMs, deleted: false,
            body: { kind: 'quota_top', updated_at_ms: nowMs, quota_top: { pct: 0, window: '5m', health: 'ok', ts_ms: nowMs, stale_after_ms: 900_000 } },
          }] },
        });
      },
      createEventSource: () => ({
        onopen: null,
        onerror: null,
        addEventListener(type, fn) { listeners.set(type, [...(listeners.get(type) ?? []), fn as (ev: MessageEvent<string>) => void]); },
        close() {},
      }),
    });
    const cs = signal<Readonly<Record<string, unknown>> | null>(null);
    const ac = new AbortController();
    const tr = createDirectStoreSyncTransport({
      client: dsClient, binding, signal: ac.signal, now: () => nowMs, chromeSummary: cs,
      sync: signal({ storeId: 'main', phase: 'live', authRequired: false }),
    });
    tr.connect({ storeId: 'main', sinceSeq: 0 }, () => {}, ac.signal);
    const say = (type: string, data: Record<string, unknown>): void => {
      for (const fn of listeners.get(type) ?? []) fn({ data: JSON.stringify(data) } as MessageEvent<string>);
    };
    // A client with an older schema hint gets `hello` and then `resync` back to back, while the read for `hello` is out.
    say('hello', { head_seq: 20, store_uid: 'uid-c', schema_version: 2, events_floor_seq: 1 });
    say('resync', { reason: 'schema_changed', head_seq: 20, store_uid: 'uid-c', schema_version: 2 });
    releaseFirst();
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(reads, 2);
    assert.equal(((cs.peek()?.['extras'] as Record<string, unknown>)?.['quota_top'] as Record<string, unknown>)?.['pct'], 0);
    ac.abort();
    tr.close();
  });

  it('does not emit unhandled rejections or strand quota_top inflight when /api/v1/read omits result', async () => {
    const { signal } = await import('@imp/core/reactive');
    const { fetchBootstrapDirect, fetchSettingsValuesDirect } = await import('../direct_store.ts');

    const binding = {
      config: { stores: [{ id: 'main', url: 'http://127.0.0.1:19994' }], activeStoreId: 'main' },
      activeStoreId: 'main',
      basePath: '',
    };
    let standaloneReads = 0;
    const sseHandlers = new Map<string, Array<(ev: MessageEvent<string>) => void>>();
    const dsClient = createImpClient({
      fetch: async (input, init) => {
        const u = String(input);
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) : null;
        const read = body?.read ?? body;
        if (u.endsWith('/api/v1/read') && read?.Snapshot) {
          return jsonRes({ ok: true, seq: 1, head_seq: 1, results: [] });
        }
        if (u.endsWith('/api/v1/read') && read?.Nodes?.tags?.includes('quota_top')) {
          standaloneReads++;
          return jsonRes({ head_seq: 1, result: { Nodes: [] } });
        }
        return jsonRes({ ok: true, result: {} });
      },
      createEventSource: () => ({
        onopen: null,
        onerror: null,
        addEventListener(type, fn) {
          const arr = sseHandlers.get(type) ?? [];
          arr.push(fn as (ev: MessageEvent<string>) => void);
          sseHandlers.set(type, arr);
        },
        close() {},
      }),
    });

    const unhandled: unknown[] = [];
    const onUnhandled = (reason: unknown): void => { unhandled.push(reason); };
    process.on('unhandledRejection', onUnhandled);
    const ac = new AbortController();
    const tr = createDirectStoreSyncTransport({
      client: dsClient,
      binding,
      signal: ac.signal,
      chromeSummary: signal<Readonly<Record<string, unknown>> | null>(null),
      sync: signal({ storeId: 'main', phase: 'live', authRequired: false }),
    });
    try {
      await assert.rejects(() => fetchBootstrapDirect(dsClient, binding));
      await assert.rejects(() => fetchSettingsValuesDirect(dsClient, binding));
      tr.connect({ storeId: 'main', sinceSeq: 0 }, () => {}, ac.signal);
      for (const fn of sseHandlers.get('hello') ?? []) {
        fn({ data: JSON.stringify({ head_seq: 1, store_uid: 'uid-m', schema_version: 1, events_floor_seq: 1 }) } as MessageEvent<string>);
      }
      await new Promise((r) => setTimeout(r, 25));
      assert.deepEqual(unhandled, [], `unexpected unhandled rejections: ${unhandled.map(String).join(', ')}`);
      assert.equal(standaloneReads, 1, 'cold hello still refreshes quota_top after malformed snapshot read clears inflight');
    } finally {
      process.off('unhandledRejection', onUnhandled);
      ac.abort();
      tr.close();
    }
  });

  it('rebinds outbox ui_read_markers TablePut to authenticated /api/auth/status principal with single-flight, abort, 403, and epoch guards', async () => {
    const mkRmOp = (principal: string, scopeKey: string, seq: number, pkOverride?: string, idOverride?: string) => {
      const pk = pkOverride ?? `rm:${Buffer.byteLength(principal, 'utf8')}:${principal}:${scopeKey}`;
      return {
        TablePut: {
          table: 'ui_read_markers',
          pk,
          values: { id: idOverride ?? pk, principal, scope_key: scopeKey, last_read_seq: seq },
          silent: true,
        },
      };
    };
    const mkOpId = (n: number): string => `01a2d423-0000-7000-8000-${String(n).padStart(12, '0')}`;

    let authCalls = 0;
    let authMode: 'owner' | 'alice' | 'bob' | 'missing' | 'fail' = 'owner';
    let commitStatus = 200;
    let holdAuth: (() => void) | null = null;
    let onAuthStart: (() => void) | null = null;
    let shouldHoldAuth = false;
    const authSignals: Array<AbortSignal | undefined> = [];
    const committed: Array<{ readonly preconditions: unknown[]; readonly ops: Array<Record<string, unknown>> }> = [];

    const client = createImpClient({
      fetch: async (input, init) => {
        const u = String(input);
        if (u.endsWith('/api/auth/status')) {
          authCalls += 1;
          authSignals.push(init?.signal ?? undefined);
          const mode = authMode;
          if (shouldHoldAuth) {
            shouldHoldAuth = false;
            const gate = new Promise<void>((r) => { holdAuth = r; });
            onAuthStart?.();
            onAuthStart = null;
            await gate;
          }
          if (mode === 'fail') throw new TypeError('offline');
          if (mode === 'missing') return jsonRes({ authenticated: true });
          return jsonRes({ authenticated: true, principal: `human:${mode}`, read_only: false });
        }
        if (u.endsWith('/api/v1/commit')) {
          committed.push(JSON.parse(String(init?.body ?? '{}')) as { preconditions: unknown[]; ops: Array<Record<string, unknown>> });
          if (commitStatus === 403) return jsonRes({ ok: false, code: 'E_PERMISSION_DENIED', error: 'permission denied' }, 403);
          if (commitStatus === 401) return jsonRes({ ok: false, code: 'E_UNAUTHORIZED', error: 'unauthorized' }, 401);
          return jsonRes({ ok: true, head_seq: committed.length });
        }
        return jsonRes({ error: 'unexpected' }, 500);
      },
      createEventSource: () => ({ onopen: null, onerror: null, addEventListener() {}, close() {} }),
    });
    const binding = bindDirectStoreConfig(client, { stores: [{ id: 'primary', url: '/stores/primary' }], activeStoreId: 'primary' });
    const ac = new AbortController();
    const tr = createDirectStoreSyncTransport({ client, binding, signal: ac.signal });
    try {
      // 1. Non-read-marker, malformed PK, mismatched id, and TableVersion-pinned commits skip /api/auth/status and stay untouched.
      const rNode = await tr.commit({ storeId: 'primary', clientOpId: mkOpId(1), preconditions: [], ops: [{ PutNode: { id: 'n1', body: { ok: true } } }] }, ac.signal);
      assert.equal(rNode.ok, true);
      const rBad = await tr.commit({
        storeId: 'primary',
        clientOpId: mkOpId(2),
        preconditions: [{ TableVersion: { table: 'ui_read_markers', pk: 'rm:12:human:tester:pinned', expected: 3 } }],
        ops: [
          mkRmOp('human:tester', 'main', 1, 'rm:1'),
          mkRmOp('human:tester', 'main', 2, undefined, 'rm:wrong'),
          mkRmOp('human:tester', 'pinned', 3),
        ],
      }, ac.signal);
      assert.equal(rBad.ok, true);
      assert.equal(authCalls, 0, 'non-rebindable commits must not probe /api/auth/status');
      assert.deepEqual(
        committed[1]!.ops.map((o) => (o['TablePut'] as { pk: unknown }).pk),
        [{ Text: 'rm:1' }, { Text: 'rm:12:human:tester:main' }, { Text: 'rm:12:human:tester:pinned' }],
      );

      // 2. Transient failure and missing principal leave op untouched and are not cached.
      authMode = 'fail';
      assert.equal((await tr.commit({ storeId: 'primary', clientOpId: mkOpId(3), preconditions: [], ops: [mkRmOp('human:tester', 'main', 4)] }, ac.signal)).ok, true);
      assert.deepEqual((committed[2]!.ops[0]!['TablePut'] as { pk: unknown }).pk, { Text: 'rm:12:human:tester:main' });
      authMode = 'missing';
      assert.equal((await tr.commit({ storeId: 'primary', clientOpId: mkOpId(4), preconditions: [], ops: [mkRmOp('human:tester', 'main', 5)] }, ac.signal)).ok, true);
      assert.deepEqual((committed[3]!.ops[0]!['TablePut'] as { pk: unknown }).pk, { Text: 'rm:12:human:tester:main' });
      assert.equal(authCalls, 2, 'null /api/auth/status results must not be cached');

      // 3. Concurrent commits single-flight; aborting caller A does not abort caller B; display name rebinds to human:owner.
      authMode = 'owner';
      shouldHoldAuth = true;
      const started1 = new Promise<void>((r) => { onAuthStart = r; });
      const acA = new AbortController();
      const pA = tr.commit({ storeId: 'primary', clientOpId: mkOpId(5), preconditions: [], ops: [mkRmOp('human:tester', 'main', 6)] }, acA.signal);
      const pB = tr.commit({ storeId: 'default', clientOpId: mkOpId(6), preconditions: [], ops: [mkRmOp('human:tester', 'thread:t1', 7)] }, ac.signal);
      await started1;
      acA.abort();
      const rA = await pA;
      assert.equal(rA.ok, false);
      if (!rA.ok) { assert.equal(rA.kind, 'network'); assert.equal(rA.sent, false); }
      assert.equal(authSignals[2]?.aborted, false, 'aborting one waiter must keep shared probe alive');
      holdAuth!();
      const rB = await pB;
      assert.equal(rB.ok, true);
      assert.equal(authCalls, 3, 'concurrent primary/default commits share one /api/auth/status probe');
      assert.deepEqual(committed[4]!.ops[0], {
        TablePut: {
          table: 'ui_read_markers',
          pk: { Text: 'rm:11:human:owner:thread:t1' },
          values: {
            id: { Text: 'rm:11:human:owner:thread:t1' },
            principal: { Text: 'human:owner' },
            scope_key: { Text: 'thread:t1' },
            last_read_seq: { Int: 7 },
          },
          silent: true,
        },
      });

      // 4. Subsequent commit reuses cached principal (0 extra GETs), including UTF-8 byte-length display handles.
      assert.equal((await tr.commit({ storeId: 'primary', clientOpId: mkOpId(7), preconditions: [], ops: [mkRmOp('human:rené', 'main', 8)] }, ac.signal)).ok, true);
      assert.equal(authCalls, 3, 'cached principal avoids duplicate /api/auth/status GETs');
      assert.deepEqual((committed[5]!.ops[0]!['TablePut'] as { pk: unknown }).pk, { Text: 'rm:11:human:owner:main' });

      // 5. 403 invalidates the cached principal so the next commit re-probes.
      commitStatus = 403;
      const r403 = await tr.commit({ storeId: 'primary', clientOpId: mkOpId(8), preconditions: [], ops: [mkRmOp('human:tester', 'main', 9)] }, ac.signal);
      assert.equal(r403.ok, false);
      commitStatus = 200;
      authMode = 'alice';
      assert.equal((await tr.commit({ storeId: 'primary', clientOpId: mkOpId(9), preconditions: [], ops: [mkRmOp('human:tester', 'main', 10)] }, ac.signal)).ok, true);
      assert.equal(authCalls, 4, '403 clears cached read-marker principal');
      assert.deepEqual((committed[7]!.ops[0]!['TablePut'] as { pk: unknown }).pk, { Text: 'rm:11:human:alice:main' });

      // 6. pauseAuth()/resumeAuth() blocks a late-resolving probe from committing or leaking into the new epoch.
      tr.pauseAuth();
      tr.resumeAuth();
      authMode = 'alice';
      shouldHoldAuth = true;
      const started2 = new Promise<void>((r) => { onAuthStart = r; });
      const pStale = tr.commit({ storeId: 'primary', clientOpId: mkOpId(10), preconditions: [], ops: [mkRmOp('human:tester', 'main', 11)] }, ac.signal);
      await started2;
      const releaseStale = holdAuth!;
      const committedBefore = committed.length;
      tr.pauseAuth();
      tr.resumeAuth();
      authMode = 'bob';
      releaseStale();
      const rStale = await pStale;
      assert.equal(rStale.ok, false);
      if (!rStale.ok) { assert.equal(rStale.kind, 'auth_required'); assert.equal(rStale.sent, false); }
      assert.equal(committed.length, committedBefore, 'stale-epoch probe must not send commit');
      assert.equal((await tr.commit({ storeId: 'primary', clientOpId: mkOpId(11), preconditions: [], ops: [mkRmOp('human:tester', 'main', 12)] }, ac.signal)).ok, true);
      assert.equal(authCalls, 6, 'new epoch re-probes /api/auth/status instead of reusing stale principal');
      assert.deepEqual((committed[8]!.ops[0]!['TablePut'] as { pk: unknown }).pk, { Text: 'rm:9:human:bob:main' });
    } finally {
      ac.abort();
      tr.close();
    }
  });

  it('tracks brokered and legacy pending permission requests in chromeSummary.openApprovals across bootstrap, fetchPendingApprovalsDirect, and SSE without double-counting waitingForMeCount', async () => {
    const { signal } = await import('@imp/core/reactive');
    const { fetchBootstrapDirect, fetchPendingApprovalsDirect } = await import('../direct_store.ts');
    const sseHandlers = new Map<string, Array<(ev: MessageEvent<string>) => void>>();
    const brokered = {
      id: 'inbox-s1-perm1',
      owner: 'agent:lead',
      tags: ['inbox', 'decision:v1', 'status:pending', 'attention:decision'],
      version: 1,
      updated_at: 1000,
      deleted: false,
      body: { inbox_kind: 'decision_request', blocked_kind: 'tool_access_request', status: 'pending', decision_status: 'open' },
    };
    const legacy = {
      id: 'inbox-aod-1',
      owner: 'agent:worker1',
      tags: ['inbox', 'status:pending'],
      version: 1,
      updated_at: 1001,
      deleted: false,
      body: { inbox_kind: 'tool_access_request', status: 'pending', tool: 'run_shell_command' },
    };
    const plainDec = {
      id: 'inbox-dec-1',
      owner: 'agent:lead',
      tags: ['inbox', 'decision:v1', 'status:pending'],
      version: 1,
      updated_at: 1002,
      deleted: false,
      body: { inbox_kind: 'decision_request', status: 'pending', decision_status: 'open' },
    };
    let pendingInbox: unknown[] = [brokered, plainDec];
    let inboxSeq = 12;
    const dsClient = createImpClient({
      fetch: async (input, init) => {
        const u = String(input);
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) : null;
        const read = body?.read ?? body;
        if (u.endsWith('/api/v1/read') && read?.Snapshot) {
          const reads = read.Snapshot.reads as Array<{ Nodes?: { tags?: string[] } }>;
          return jsonRes({
            head_seq: 10,
            result: {
              Snapshot: {
                seq: 10,
                results: reads.map((r) => (r.Nodes?.tags?.includes('inbox') ? { Nodes: pendingInbox } : { Nodes: [] })),
              },
            },
          });
        }
        if (u.endsWith('/api/v1/read') && read?.Nodes?.tags?.includes('inbox')) {
          return jsonRes({ head_seq: inboxSeq, result: { Nodes: pendingInbox } }, 200, { 'x-imp-store-seq': String(inboxSeq) });
        }
        if (u.endsWith('/api/v1/read') && read?.Nodes?.tags?.includes('quota_top')) {
          return jsonRes({ head_seq: 10, result: { Nodes: [] } });
        }
        return jsonRes({ error: 'unexpected' }, 404);
      },
      createEventSource: () => ({
        onopen: null,
        onerror: null,
        addEventListener(type, fn) {
          const arr = sseHandlers.get(type) ?? [];
          arr.push(fn as (ev: MessageEvent<string>) => void);
          sseHandlers.set(type, arr);
        },
        close() {},
      }),
    });
    const binding = bindDirectStoreConfig(dsClient, { stores: [{ id: 'main', url: '/stores/main' }], activeStoreId: 'main' });
    const liveCs = signal<Readonly<Record<string, unknown>> | null>(null);
    const syncSig = signal({ storeId: binding.activeStoreId, phase: 'live', authRequired: false });
    const ac = new AbortController();
    await fetchBootstrapDirect(dsClient, binding, { includeMessages: false });
    const tr = createDirectStoreSyncTransport({
      client: dsClient,
      binding,
      signal: ac.signal,
      chromeSummary: liveCs,
      sync: syncSig,
    });
    try {
      tr.connect({ storeId: binding.activeStoreId, sinceSeq: 0 }, () => {}, ac.signal);
      for (const fn of sseHandlers.get('hello') ?? []) {
        fn({ data: JSON.stringify({ head_seq: 10, store_uid: 'uid-1', schema_version: 1 }) } as MessageEvent<string>);
      }
      await new Promise((r) => setTimeout(r, 15));
      assert.equal(liveCs.peek()?.['openApprovals'], 1, 'bootstrap must seed brokered permission into openApprovals');
      assert.equal(liveCs.peek()?.['waitingForMeCount'], 0, 'must not double-count into waitingForMeCount');

      // fetchPendingApprovalsDirect returns only legacy tool_access_request items while updating openApprovals to 2.
      pendingInbox = [brokered, legacy, plainDec];
      const appr = await fetchPendingApprovalsDirect(dsClient, binding, binding.activeStoreId, ac.signal);
      assert.equal(appr.ok, true);
      assert.deepEqual(appr.items.map((i) => i['id']), ['inbox-aod-1']);
      assert.equal(liveCs.peek()?.['openApprovals'], 2);

      // Stale read (x-imp-store-seq: 5 < 12) must not clobber newer openApprovals count.
      pendingInbox = [];
      inboxSeq = 5;
      await fetchPendingApprovalsDirect(dsClient, binding, binding.activeStoreId, ac.signal);
      assert.equal(liveCs.peek()?.['openApprovals'], 2);

      // SSE resolve (node.put -> status:responded) and delete drop openApprovals cleanly to 0.
      const emit = (data: Record<string, unknown>) => {
        for (const fn of sseHandlers.get('store_event') ?? []) {
          fn({ data: JSON.stringify(data) } as MessageEvent<string>);
        }
      };
      emit({
        seq: 13,
        kind: 'node.put',
        target: 'inbox-s1-perm1',
        payload: {
          node: {
            ...brokered,
            version: 2,
            tags: ['inbox', 'decision:v1', 'status:responded'],
            body: { ...brokered.body, status: 'responded', decision_status: 'answered' },
          },
        },
      });
      assert.equal(liveCs.peek()?.['openApprovals'], 1);
      emit({ seq: 14, kind: 'node.deleted', target: 'inbox-aod-1', payload: { id: 'inbox-aod-1' } });
      assert.equal(liveCs.peek()?.['openApprovals'], 0);
      emit({ seq: 15, kind: 'node.put', target: 'inbox-s1-perm2', payload: { node: { ...brokered, id: 'inbox-s1-perm2' } } });
      assert.equal(liveCs.peek()?.['openApprovals'], 1);
      emit({ seq: 16, kind: 'node.tags_removed', target: 'inbox-s1-perm2', payload: { id: 'inbox-s1-perm2', version: 2, tags: ['inbox', 'status:expired'] } });
      assert.equal(liveCs.peek()?.['openApprovals'], 0);
    } finally {
      ac.abort();
      tr.close();
    }
  });
});
