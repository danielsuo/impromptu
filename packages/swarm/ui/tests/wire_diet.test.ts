// Deterministic unit tests for Pillar 4 wire diet (task-6989):
// - 0 TableQuery('models') on Agents sync; live store-scoped domain_rev + scoped-delta refresh
// - Deduplicated, bounded, spec-projected actor/agent reads + same-version omitBody merge safety
// - Lazy full-spec GET /api/agents/{id} hydration in openEdit with zero empty-spec overwrite

import assert from 'node:assert/strict';
import {existsSync} from 'node:fs';
import {registerHooks} from 'node:module';
import {dirname, extname, resolve} from 'node:path';
import {describe, it} from 'node:test';
import {fileURLToPath, pathToFileURL} from 'node:url';

import type {NodeRecord, SyncTransport, TransportReadQuery, TransportReadResult} from '../../../../clients/web/core/state.ts';
import type {AgentDetailPayload, AgentsApiResult, AgentUpdateInput, ModelCatalogSnapshot} from '../agent_crud.ts';
import type {ClassifiedAgent} from '../graph.ts';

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

const flush = async (n = 6): Promise<void> => {
  for (let i = 0; i < n; i++) await Promise.resolve();
};

const mkCat = (ids: readonly string[]): ModelCatalogSnapshot => ({
  models: ids.map((id) => ({ id, label: id, source_plugin: 'models' })),
  defaultModel: ids[0] ?? '',
  sourcePlugins: ids.length ? ['models'] : [],
  loaded: true,
  error: '',
});

describe('task-6989 wire diet', () => {
  it('never issues TableQuery(models) and refreshes catalog on store-scoped domain_rev + scoped delta', async () => {
    const [{ batch, signal }, { createPluginSyncSignal }, { createAgentsSyncController }, { acquireSwarmBus }, { bindBusReadCache }] = await Promise.all([
      import('../../../../clients/web/core/reactive.ts'),
      import('../../../../clients/web/core/mount.ts'),
      import('../agent_sync.ts'),
      import('../bus.ts'),
      import('../mentions.ts'),
    ]);

    const ac = new AbortController();
    const queriedTables: Array<{ table: string; limit?: number }> = [];
    const scopedFilters: unknown[] = [];
    let scopedCb: ((ev: { kind: string; storeId?: string; ops: unknown[] }) => void) | null = null;
    const syncSig = signal({ storeId: 'store-a', phase: 'live' as const, lastSeq: 1, authRequired: false });
    const pluginSync = createPluginSyncSignal(syncSig as never);
    const paramsSig = signal<Record<string, string>>({ view: 'agents', store_id: 'store-a' });
    const actorsQuery = signal<{ items: readonly NodeRecord[]; completeness: string }>({ items: [], completeness: 'complete' });

    const docTarget = new EventTarget();
    const fakeDoc = Object.assign(docTarget, { visibilityState: 'visible' }) as unknown as Document;
    const bus = acquireSwarmBus(fakeDoc, ac.signal);
    let revConfirmed = true;
    const revs = new Map<string, number>([['store-a', 1], ['store-b', 1]]);
    bindBusReadCache(bus, {
      domainRev: (d, sid) => (d === 'models' ? revs.get(sid || 'default') : undefined),
      stats: () => ({ revConfirmed, sseConnected: true }),
    }, ac.signal);

    const pending: Array<{ store: string; resolve: (r: AgentsApiResult<ModelCatalogSnapshot>) => void }> = [];
    let autoIds: string[] | null = ['m-1'];
    const calls: string[] = [];
    const ctrl = createAgentsSyncController({
      ctx: {
        signal: ac.signal,
        owner: { id: 'test:agents', onError(e: unknown) { throw e; } },
        state: {
          sync: pluginSync,
          queryTable(spec: { table: string; limit?: number }) {
            queriedTables.push({ table: spec.table, ...(spec.limit !== undefined ? { limit: spec.limit } : {}) });
            return signal({ items: [], completeness: 'complete', totalKnown: 0, totalExact: 0, hasMore: false, asOfSeq: 1, nextCursor: null, loadMore: async () => undefined });
          },
        },
        subscribeScopedDelta(filter: unknown, cb: (ev: { kind: string; storeId?: string; ops: unknown[] }) => void) {
          scopedFilters.push(filter);
          scopedCb = cb;
          return () => { scopedCb = null; };
        },
      } as never,
      doc: fakeDoc,
      api: {
        getModelCatalog: () => {
          const store = syncSig.peek().storeId;
          calls.push(store);
          if (autoIds !== null) return Promise.resolve({ ok: true, status: 200, data: mkCat(autoIds) });
          return new Promise((resolve) => pending.push({ store, resolve }));
        },
      } as never,
      autoLoadCatalog: true,
      onCatalog: () => {},
    });

    ctrl.bind({ actorsQuery, paramsSig, readActiveView: () => 'agents', bus });
    await flush();

    // Only bounded plugins table is queried; zero TableQuery('models').
    assert.deepEqual(queriedTables, [{ table: 'plugins', limit: 200 }]);
    assert.deepEqual(scopedFilters, [{ tables: ['models'] }]);
    assert.equal(calls.length, 0);

    // Unrelated domain and other-store domain_rev events are ignored.
    docTarget.dispatchEvent(new CustomEvent('imp-domain-rev', {
      detail: { storeId: 'store-a', domains: ['tasks'], resync: false },
    }));
    docTarget.dispatchEvent(new CustomEvent('imp-domain-rev', {
      detail: { storeId: 'store-b', domains: ['models'], resync: false },
    }));
    await flush();
    assert.equal(calls.length, 0);

    // When readCache is revConfirmed, raw scoped delta does not double-fetch before domain_rev.
    scopedCb!({ kind: 'delta', storeId: 'store-a', ops: [] });
    await flush();
    assert.equal(calls.length, 0);

    // Matching store domain_rev bump for `models` refreshes catalog cleanly.
    autoIds = ['m-1', 'm-2'];
    revs.set('store-a', 2);
    docTarget.dispatchEvent(new CustomEvent('imp-domain-rev', {
      detail: { storeId: 'store-a', domains: ['models'], resync: false },
    }));
    await flush();
    assert.equal(calls.length, 1);
    assert.deepEqual(ctrl.catalog.peek().models.map((m) => m.id), ['m-1', 'm-2']);

    // Resync and plugins domain_rev also refresh.
    autoIds = ['m-2'];
    docTarget.dispatchEvent(new CustomEvent('imp-domain-rev', {
      detail: { storeId: 'store-a', domains: [], resync: true },
    }));
    await flush();
    assert.equal(calls.length, 2);
    assert.deepEqual(ctrl.catalog.peek().models.map((m) => m.id), ['m-2']);

    // When readCache is unconfirmed, scoped delta fallback triggers refresh (still store-scoped).
    revConfirmed = false;
    scopedCb!({ kind: 'delta', storeId: 'store-b', ops: [] });
    await flush();
    assert.equal(calls.length, 2);
    autoIds = ['m-3'];
    scopedCb!({ kind: 'delta', storeId: 'store-a', ops: [] });
    await flush();
    assert.equal(calls.length, 3);
    assert.deepEqual(ctrl.catalog.peek().models.map((m) => m.id), ['m-3']);

    // Auth block suppresses refresh; recovery refreshes once.
    syncSig.value = { storeId: 'store-a', phase: 'live', lastSeq: 2, authRequired: true };
    await flush();
    assert.deepEqual(ctrl.catalog.peek().models, []);
    docTarget.dispatchEvent(new CustomEvent('imp-domain-rev', {
      detail: { storeId: 'store-a', domains: ['models'], resync: false },
    }));
    await flush();
    assert.equal(calls.length, 3);
    autoIds = ['m-4'];
    syncSig.value = { storeId: 'store-a', phase: 'live', lastSeq: 3, authRequired: false };
    await flush();
    assert.equal(calls.length, 4);
    assert.deepEqual(ctrl.catalog.peek().models.map((m) => m.id), ['m-4']);

    // Stale in-flight store-a catalog response is discarded across switch to store-b.
    autoIds = null;
    const p = ctrl.refreshCatalog();
    assert.equal(pending.length, 1);
    const staleA = pending.shift()!;
    batch(() => {
      syncSig.value = { storeId: 'store-b', phase: 'live', lastSeq: 1, authRequired: false };
      paramsSig.value = { view: 'agents', store_id: 'store-b' };
    });
    await flush();
    staleA.resolve({ ok: true, status: 200, data: mkCat(['stale-a']) });
    await flush();
    assert.deepEqual(ctrl.catalog.peek().models, []);
    assert.equal(pending.length, 1);
    assert.equal(pending[0]!.store, 'store-b');
    pending.shift()!.resolve({ ok: true, status: 200, data: mkCat(['fresh-b']) });
    await p;
    assert.deepEqual(ctrl.catalog.peek().models.map((m) => m.id), ['fresh-b']);
    assert.equal(queriedTables.filter((t) => t.table === 'models').length, 0);

    ac.abort();
  });

  it('deduplicates projected actor/agent reads, isolates omitBody cache keys, and preserves full same-version nodes', async () => {
    const [{ createStoreTransport }, { createState }, { stateOps }, { ACTOR_OMIT_BODY, ACTOR_QUERY_LIMIT, queryActors }, { createSwarmMentionsProvider }] = await Promise.all([
      import('../../../../clients/web/core/host/store.ts'),
      import('../../../../clients/web/core/state.ts'),
      import('../../../../clients/web/core/state_ops.ts'),
      import('../bus.ts'),
      import('../feed.ts'),
    ]);

    // 1. StoreTransport coalesces identical projected actor reads across shell + swarm,
    //    omits `omit_body` when unset, and keeps `store_id` scoped.
    const sent: Array<{ url: string; body: Record<string, unknown> }> = [];
    const tr = createStoreTransport({
      useSharedWorker: false,
      fetch: (async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const body = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
        sent.push({ url, body });
        const snap = body['Snapshot'] as { reads?: unknown[] } | undefined;
        const payload = snap?.reads
          ? { Snapshot: { seq: 5, store_uid: 'u1', schema_version: 8, events_floor_seq: 0, results: snap.reads.map(() => ({ Nodes: [] })) } }
          : { Nodes: [] };
        return new Response(JSON.stringify(payload), {
          status: 200,
          headers: { 'content-type': 'application/json', 'x-imp-store-seq': '5', 'x-imp-store-uid': 'u1' },
        });
      }) as typeof fetch,
    });
    const ac = new AbortController();
    await Promise.all([
      tr.read('default', { kind: 'nodes', anyTags: ['actor', 'agent'], limit: ACTOR_QUERY_LIMIT, omitBody: [...ACTOR_OMIT_BODY].reverse() }, ac.signal),
      tr.read('default', { kind: 'nodes', anyTags: ['actor', 'agent'], limit: ACTOR_QUERY_LIMIT, omitBody: ACTOR_OMIT_BODY }, ac.signal),
      tr.read('store-b', { kind: 'nodes', anyTags: ['actor', 'agent'], limit: ACTOR_QUERY_LIMIT, omitBody: ACTOR_OMIT_BODY }, ac.signal),
      tr.read('default', { kind: 'nodes', tags: ['channel'], limit: 50 }, ac.signal),
    ]);
    assert.equal(sent.length, 2);
    const defReq = sent.find((s) => s.url === '/api/read')!;
    const defReads = (defReq.body['Snapshot'] as { reads: Array<{ Nodes: Record<string, unknown> }> }).reads;
    assert.equal(defReads.length, 2, 'two projected actor reads must coalesce into one sub-read');
    assert.deepEqual(defReads[0], {
      Nodes: { any_tags: ['actor', 'agent'], omit_body: [...ACTOR_OMIT_BODY], limit: 201 },
    });
    assert.equal('omit_body' in defReads[1]!.Nodes, false);
    const secReq = sent.find((s) => s.url === '/api/read?store_id=store-b')!;
    assert.deepEqual(secReq.body, {
      Nodes: { any_tags: ['actor', 'agent'], omit_body: [...ACTOR_OMIT_BODY], limit: 201 },
    });
    tr.close();

    // 2. createState shares one query between shell boot spec, queryActors, and mentions provider,
    //    keeps unprojected query distinct, and never clobbers a full same-version node.
    const fullV1: NodeRecord = {
      id: 'agent:lead',
      tags: ['actor', 'agent', 'role:lead'],
      owner: 'human:owner',
      version: 1,
      updated_at: 100,
      body: { spec: { role: 'lead', model: 'm-1', prompt: 'FULL-PROMPT', description: 'FULL-DESC' }, meta: { status: 'idle' } },
    };
    const slimV1: NodeRecord = {
      ...fullV1,
      body: { spec: { role: 'lead', model: 'm-1' }, meta: { status: 'idle' } },
    };
    const slimV2: NodeRecord = {
      ...fullV1,
      version: 2,
      updated_at: 200,
      body: { spec: { role: 'lead', model: 'm-2' }, meta: { status: 'idle' } },
    };
    let nextSlim = slimV1;
    const stateReads: TransportReadQuery[] = [];
    let emit: ((ev: unknown) => void) | null = null;
    const fakeTransport: SyncTransport = {
      connect(_c, onEv) { emit = onEv as (ev: unknown) => void; },
      async read(_sid, q): Promise<TransportReadResult> {
        stateReads.push(q);
        const isProj = q.kind === 'nodes' && Boolean(q.omitBody?.length);
        return { kind: 'nodes', items: [isProj ? nextSlim : fullV1], totalExact: 1, hasMore: false, nextCursor: null, asOfSeq: 1 };
      },
      async commit() { return { ok: true, headSeq: 1 }; },
    };
    const st = createState({ transport: fakeTransport, storeId: 'default', url: null });
    await st.ready;
    emit!({ kind: 'hello', storeId: 'default', storeUid: 'u1', headSeq: 1, schemaVersion: 8 });
    await flush();

    // Shell-equivalent boot query runs first.
    const shellQ = st.query({ kind: 'nodes', anyTags: ['actor', 'agent'], limit: 200, omitBody: [...ACTOR_OMIT_BODY] }, { signal: ac.signal });
    await flush();
    assert.equal(stateReads.length, 1);
    assert.equal(shellQ.peek().completeness, 'complete');

    // Swarm queryActors + createSwarmMentionsProvider hit the already-loaded query (0 extra reads).
    const swarmQ = queryActors(st, ac.signal);
    const mentions = createSwarmMentionsProvider(st, { signal: ac.signal });
    await flush();
    assert.equal(stateReads.length, 1);
    assert.equal(swarmQ.peek().items.length, 1);
    assert.ok(mentions.candidates('').some((c) => c.handle === 'lead' || c.id === 'lead'));

    // Unprojected query has a distinct qk and fetches the full node, upgrading the cached v1 body.
    const fullAc = new AbortController();
    st.query({ kind: 'nodes', anyTags: ['actor', 'agent'], limit: 200 }, { signal: fullAc.signal });
    await flush();
    assert.equal(stateReads.length, 2);
    assert.equal((st.node('agent:lead').peek()?.body['spec'] as Record<string, unknown>)['prompt'], 'FULL-PROMPT');

    // A subsequent projected read at the same version preserves omitted fields.
    const proj2Ac = new AbortController();
    st.query({ kind: 'nodes', anyTags: ['actor', 'agent'], limit: 100, omitBody: ['spec.prompt', 'spec.description'] }, { signal: proj2Ac.signal });
    await flush();
    assert.equal(stateReads.length, 3);
    assert.equal((st.node('agent:lead').peek()?.body['spec'] as Record<string, unknown>)['prompt'], 'FULL-PROMPT');
    assert.equal((st.node('agent:lead').peek()?.body['spec'] as Record<string, unknown>)['description'], 'FULL-DESC');

    // A newer version does NOT resurrect stale omitted fields from v1.
    nextSlim = slimV2;
    const proj3Ac = new AbortController();
    st.query({ kind: 'nodes', anyTags: ['actor', 'agent'], limit: 50, omitBody: ['spec.prompt', 'spec.description'] }, { signal: proj3Ac.signal });
    await flush();
    assert.equal((st.node('agent:lead').peek()?.body['spec'] as Record<string, unknown>)['model'], 'm-2');
    assert.equal((st.node('agent:lead').peek()?.body['spec'] as Record<string, unknown>)['prompt'], undefined);

    // Prototype-pollution guard & unchanged qk when omitBody is absent.
    const kept = stateOps.keepOmit(fullV1, slimV1, ['__proto__.polluted', 'spec.__proto__']);
    assert.equal(kept, slimV1);
    assert.equal(
      stateOps.mkQ({ kind: 'nodes', tags: ['task'], limit: 10 }).qk,
      stateOps.mkQ({ kind: 'nodes', tags: ['task'], limit: 10, omitBody: [] }).qk,
    );

    fullAc.abort(); proj2Ac.abort(); proj3Ac.abort(); ac.abort();
    st.dispose();
  });

  it('lazily hydrates full body.spec in openEdit and never overwrites unloaded spec fields on failure', async () => {
    const { createAgentCrudController, createHttpAgentsApi, EMPTY_MODEL_CATALOG } = await import('../agent_crud.ts');

    // 1. HTTP client getAgent preserves store_id and parses agent + agent_types.
    const httpUrls: string[] = [];
    const httpApi = createHttpAgentsApi({
      getStoreId: () => 'store-b',
      fetch: (async (input: RequestInfo | URL) => {
        httpUrls.push(String(input));
        return new Response(JSON.stringify({
          store_id: 'store-b',
          principal: 'worker1',
          agent: { id: 'worker1', spec: { role: 'reviewer', model: 'm-2', description: 'Full desc', prompt: 'Big' } },
          agent_types: [{ id: 'worker', label: 'Worker' }, { id: 'reviewer', label: 'Reviewer' }],
        }), { status: 200, headers: { 'content-type': 'application/json' } });
      }) as typeof fetch,
    });
    const got = await httpApi.getAgent!('worker1');
    assert.equal(got.ok, true);
    assert.deepEqual(httpUrls, ['/api/agents/worker1?store_id=store-b']);
    if (got.ok) {
      assert.equal((got.data.agent.spec as Record<string, unknown>)['description'], 'Full desc');
      assert.deepEqual(got.data.agentTypes?.map((t) => t.id), ['reviewer', 'worker']);
    }

    // 2. Fake DOM controller for openEdit hydration, early submit, failure safety, and store-switch race.
    class FakeEl {
      readonly tagName: string;
      readonly dataset: Record<string, string> = {};
      readonly listeners = new Map<string, Array<(ev: Event) => void>>();
      hidden = false; disabled = false; loading = false; open = false; checked = false;
      value = ''; textContent = ''; label = ''; hint = ''; error = ''; title = '';
      description = ''; placeholder = ''; name = ''; size = ''; type = ''; variant = '';
      tone = ''; noValidate = false; required = false; clearable = false; rows = 0;
      direction = ''; gap = ''; justify = ''; wrap = false; placement = ''; trigger = '';
      anchor: unknown = null; items: unknown[] = []; options: readonly unknown[] = [];
      constructor(tag: string) { this.tagName = tag.toUpperCase(); }
      setAttribute(): void {}
      appendChild(c: unknown): unknown { return c; }
      append(): void {}
      addEventListener(t: string, fn: (ev: Event) => void): void {
        const list = this.listeners.get(t) ?? [];
        list.push(fn);
        this.listeners.set(t, list);
      }
      dispatch(t: string): void {
        const ev = { preventDefault() {}, stopPropagation() {} } as unknown as Event;
        for (const fn of this.listeners.get(t) ?? []) fn(ev);
      }
    }
    const els: FakeEl[] = [];
    const fakeDoc = {
      createElement(tag: string) { const el = new FakeEl(tag); els.push(el); return el; },
      createTextNode(text: string) { return { text }; },
    } as unknown as Document;

    const pendingGet: Array<{ id: string; store: string; resolve: (r: AgentsApiResult<AgentDetailPayload>) => void }> = [];
    const patches: Array<{ id: string; patch: AgentUpdateInput }> = [];
    let typesCalls = 0;
    let storeId = 'store-a';
    const cat = mkCat(['m-1', 'm-2']);
    const ac = new AbortController();

    const ctrl = createAgentCrudController(fakeDoc, ac.signal, {
      api: {
        getModelCatalog: async () => ({ ok: true, status: 200, data: cat }),
        getAgent: (id) => new Promise((resolve) => pendingGet.push({ id, store: storeId, resolve })),
        getAgentTypes: async () => { typesCalls++; return { ok: true, status: 200, data: [] }; },
        createAgent: async (input) => ({ ok: true, status: 201, data: { agent: { id: input.id } } }),
        updateAgent: async (id, patch) => {
          patches.push({ id, patch });
          return { ok: true, status: 200, data: { agent: { id, spec: { ...patch } } } };
        },
        setAgentModel: async (id, model) => ({ ok: true, status: 200, data: { agent: { id, spec: { model } } } }),
        deleteAgent: async () => ({ ok: true, status: 200, data: { deleted: true } }),
      },
      getCatalog: () => cat,
      refreshCatalog: async () => cat,
      getExistingIds: () => [],
      getStoreId: () => storeId,
      onUpserted: () => {},
      onDeleted: () => {},
      onInspect: () => {},
      onMention: () => {},
      onOpenQuota: () => {},
    });

    const form = els.find((e) => e.tagName === 'FORM')!;
    const field = (k: string) => els.find((e) => e.dataset['field'] === k)!;
    const baseAgent = { id: 'worker1', role: 'worker', model: '', host: '', tags: ['actor', 'agent', 'rust'] } as unknown as ClassifiedAgent;
    const strippedNode: NodeRecord = {
      id: 'agent:worker1', tags: ['actor', 'agent', 'rust'], owner: 'human:owner', version: 3, updated_at: 10,
      body: { meta: { status: 'idle' } },
    };

    // Case A: Early submit while getAgent is in flight preserves user edit + hydrates full spec.
    ctrl.openEdit(baseAgent, strippedNode);
    assert.equal(pendingGet.length, 1);
    assert.equal(field('description').value, '');
    field('display_name').value = 'User Edited Name';
    form.dispatch('submit');
    await flush();
    assert.equal(patches.length, 0, 'submit must wait for in-flight full-spec hydration');

    pendingGet.shift()!.resolve({
      ok: true,
      status: 200,
      data: {
        agent: {
          id: 'worker1',
          tags: ['actor', 'agent', 'role:reviewer', 'rust', 'ui'],
          spec: {
            role: 'reviewer',
            model: 'm-2',
            display_name: 'Server Name',
            description: 'Server description kept',
            cwd: '/srv/work',
            host: 'node-a',
            keep_alive: false,
            prompt: 'Huge prompt',
          },
        },
        agentTypes: [
          { id: 'worker', label: 'Worker', description: '', ui_order: 1 },
          { id: 'reviewer', label: 'Reviewer', description: '', ui_order: 2 },
        ],
      },
    });
    await flush(10);
    assert.equal(typesCalls, 0, 'getAgent returning agentTypes skips redundant GET /api/agents');
    assert.equal(patches.length, 1);
    assert.deepEqual(patches[0]!.patch, {
      role: 'reviewer',
      display_name: 'User Edited Name',
      description: 'Server description kept',
      cwd: '/srv/work',
      host: 'node-a',
      tags: ['rust', 'ui'],
      keep_alive: false,
    });
    assert.equal(field('model').value, 'm-2');

    // Case B: getAgent fails -> untouched spec fields are omitted from PATCH (no empty overwrite).
    const projectedNode: NodeRecord = {
      ...strippedNode,
      body: { spec: { role: 'worker', model: 'm-1', cwd: '/srv/work', keep_alive: true }, meta: {} },
    };
    ctrl.openEdit({ ...baseAgent, model: 'm-1' } as ClassifiedAgent, projectedNode);
    pendingGet.shift()!.resolve({ ok: false, status: 500, error: 'boom' });
    await flush();
    assert.equal(typesCalls, 1, 'falls back to getAgentTypes when getAgent fails');
    field('display_name').value = 'Only Name Changed';
    form.dispatch('submit');
    await flush(10);
    assert.equal(patches.length, 2);
    assert.deepEqual(patches[1]!.patch, {
      display_name: 'Only Name Changed',
      tags: ['rust'],
    });
    assert.equal('description' in patches[1]!.patch, false);
    assert.equal('cwd' in patches[1]!.patch, false);
    assert.equal('host' in patches[1]!.patch, false);
    assert.equal('keep_alive' in patches[1]!.patch, false);

    // Case C: Stale getAgent response after store switch is ignored.
    ctrl.openEdit(baseAgent, strippedNode);
    const stale = pendingGet.shift()!;
    storeId = 'store-b';
    stale.resolve({
      ok: true,
      status: 200,
      data: { agent: { id: 'worker1', spec: { description: 'WRONG STORE' } } },
    });
    await flush();
    assert.equal(field('description').value, '');
    assert.ok(EMPTY_MODEL_CATALOG.models.length === 0);

    ac.abort();
  });

  it('projects active lease:actor:* nodes, gates swarm.pool.stopped watch on enabled pools, and falls back to listAgents when SSE stalls', async () => {
    const [{ batch, signal }, { createPluginSyncSignal }, { createAgentsSyncController }, rolePoolMod] = await Promise.all([
      import('../../../../clients/web/core/reactive.ts'),
      import('../../../../clients/web/core/mount.ts'),
      import('../agent_sync.ts'),
      import('../role_pool.ts'),
    ]);

    // 1. Pure lease projection: only active, non-completed, agent-held lease:actor:<name> nodes fill missing actors.
    const now = 1_700_000_000_000;
    const mkLease = (id: string, body: Record<string, unknown>, tags: string[] = ['lease'], deleted = false): NodeRecord => ({
      id, tags, owner: String(body['holder_principal'] ?? 'agent:lead'), version: 2, updated_at: now - 500, deleted,
      body: body as NodeRecord['body'],
    });
    const realWorker: NodeRecord = {
      id: 'agent:worker1', tags: ['actor', 'agent', 'role:worker', 'offline'], owner: 'agent:worker1',
      version: 5, updated_at: now - 10_000, deleted: false,
      body: { spec: { role: 'worker', model: 'm-real' }, meta: { manually_stopped: true } },
    };
    const leases: NodeRecord[] = [
      mkLease('lease:actor:lead', { holder_principal: 'agent:lead', holder_boot_id: 'b1', acquired_at_ms: now - 2000, expires_at_ms: now + 25_000, ttl_ms: 30_000 }),
      mkLease('lease:actor:worker1', { holder_principal: 'agent:worker1', holder_boot_id: 'b2', expires_at_ms: now + 25_000, ttl_ms: 30_000 }),
      mkLease('lease:actor:deleted-peer', { holder_principal: 'agent:deleted-peer', holder_boot_id: 'b3', expires_at_ms: now + 25_000, ttl_ms: 30_000 }),
      mkLease('lease:actor:soft-del', { holder_principal: 'agent:soft-del', holder_boot_id: 'b4', expires_at_ms: now + 25_000, ttl_ms: 30_000 }, ['lease'], true),
      mkLease('lease:actor:expired', { holder_principal: 'agent:expired', holder_boot_id: 'b5', expires_at_ms: now, ttl_ms: 30_000 }),
      mkLease('lease:actor:released', { holder_principal: 'agent:released', holder_boot_id: '', expires_at_ms: now + 25_000, ttl_ms: 30_000 }),
      mkLease('lease:actor:done', { holder_principal: 'agent:done', holder_boot_id: 'b6', expires_at_ms: now + 25_000 }, ['lease', 'status:completed']),
      mkLease('lease:actor:human', { holder_principal: 'human:owner', holder_boot_id: 'b7', expires_at_ms: now + 25_000 }),
      mkLease('lease:actor:bad:key', { holder_principal: 'agent:bad', holder_boot_id: 'b8', expires_at_ms: now + 25_000 }),
      mkLease('lease:store:after_loop', { holder_principal: 'agent:lead', holder_boot_id: 'b9', expires_at_ms: now + 25_000 }),
    ];
    const mergeLease = (rolePoolMod as { mergeLeaseActorNodes?: (a: readonly NodeRecord[], l: readonly NodeRecord[], t: number, d?: ReadonlyMap<string, number>) => readonly NodeRecord[] }).mergeLeaseActorNodes;
    assert.equal(typeof mergeLease, 'function', 'role_pool must export mergeLeaseActorNodes');
    const merged = mergeLease!([realWorker], leases, now, new Map([['agent:deleted-peer', 1]]));
    assert.deepEqual(merged.map((n) => n.id), ['agent:worker1', 'agent:lead']);
    assert.equal(merged[0], realWorker, 'real offline actor node must take precedence over active lease');
    assert.deepEqual(merged[1]!.tags, ['actor', 'agent', 'standing', 'role:lead']);
    assert.equal((merged[1]!.body['meta'] as Record<string, unknown>)['lease_only'], true);
    // Once the lease expires, both live leases and stale lease_only fallback entries drop out.
    assert.deepEqual(mergeLease!(merged, leases, now + 25_000).map((n) => n.id), ['agent:worker1']);

    // 2. swarm.pool.stopped is NOT subscribed while rolePools.enabled !== true, and IS subscribed once enabled.
    const ac = new AbortController();
    const watchedNodes: string[] = [];
    const poolStopSig = signal<{ version: number } | undefined>(undefined);
    const syncSig = signal<{ storeId: string; phase: 'live' | 'reconnecting' | 'offline'; lastSeq: number; authRequired: boolean }>({
      storeId: 'store-a', phase: 'live', lastSeq: 1, authRequired: false,
    });
    const pluginSync = createPluginSyncSignal(syncSig as never);
    const paramsSig = signal<Record<string, string>>({ view: 'agents', store_id: 'store-a' });
    const actorsQuery = signal<{ items: readonly NodeRecord[]; completeness: string }>({ items: [], completeness: 'complete' });
    const fakeDoc = Object.assign(new EventTarget(), { visibilityState: 'visible' }) as unknown as Document;
    let poolCalls = 0;
    const listCalls: string[] = [];
    const pendingList: Array<{ resolve: (r: AgentsApiResult<readonly NodeRecord[]>) => void }> = [];
    const ctrl = createAgentsSyncController({
      ctx: {
        signal: ac.signal,
        owner: { id: 'test:agents-sync', onError(e: unknown) { throw e; } },
        state: {
          sync: pluginSync,
          node(id: string) {
            watchedNodes.push(id);
            return poolStopSig;
          },
        },
      } as never,
      doc: fakeDoc,
      api: {
        getModelCatalog: async () => ({ ok: true, status: 200, data: mkCat([]) }),
        getRolePools: async () => {
          poolCalls++;
          return { ok: true, status: 200, data: { enabled: false, pools: [] } };
        },
        listAgents: () => {
          listCalls.push(syncSig.peek().storeId);
          return new Promise((resolve) => pendingList.push({ resolve }));
        },
      } as never,
      autoLoadCatalog: true,
      onCatalog: () => {},
    });
    ctrl.bind({ actorsQuery, paramsSig, readActiveView: () => 'agents' });
    await flush();
    assert.deepEqual(watchedNodes, [], 'must not watch state:human:owner:swarm.pool.stopped while pools are disabled');
    assert.deepEqual(listCalls, [], 'must not call listAgents when live actorsQuery is complete');

    // Enabling role pools lazily subscribes to state:human:owner:swarm.pool.stopped and refreshes on version bump.
    ctrl.recordRolePools({ enabled: true, pools: [] } as never);
    await flush();
    assert.deepEqual(watchedNodes, ['state:human:owner:swarm.pool.stopped']);
    const poolsBefore = poolCalls;
    poolStopSig.value = { version: 2 };
    await flush();
    assert.ok(poolCalls > poolsBefore, 'pool stop version bump must refresh enabled role pools');

    // 3. Stalled SSE (reconnecting + incomplete actorsQuery) triggers listAgents fallback;
    // stale response across store switch is dropped; live completion clears fallback.
    const fbSig = (ctrl as { fallbackAgents?: { peek(): readonly NodeRecord[] | null } }).fallbackAgents;
    assert.ok(fbSig, 'AgentsSyncController must expose fallbackAgents');
    batch(() => {
      syncSig.value = { storeId: 'store-a', phase: 'reconnecting', lastSeq: 1, authRequired: false };
      actorsQuery.value = { items: [], completeness: 'loading' };
    });
    await new Promise((r) => setTimeout(r, 450));
    assert.deepEqual(listCalls, ['store-a']);
    const staleReq = pendingList.shift()!;

    // Switch to store-b before store-a resolves -> stale store-a response must not leak.
    batch(() => {
      syncSig.value = { storeId: 'store-b', phase: 'reconnecting', lastSeq: 0, authRequired: false };
      paramsSig.value = { view: 'agents', store_id: 'store-b' };
    });
    staleReq.resolve({ ok: true, status: 200, data: [realWorker] });
    await flush();
    assert.equal(fbSig!.peek(), null, 'stale store-a fallback must be discarded after store switch');

    await new Promise((r) => setTimeout(r, 450));
    assert.deepEqual(listCalls, ['store-a', 'store-b']);
    const leadNode: NodeRecord = {
      id: 'agent:lead', tags: ['actor', 'agent', 'role:lead'], owner: 'agent:lead',
      version: 1, updated_at: now, deleted: false, body: { spec: { role: 'lead' } },
    };
    pendingList.shift()!.resolve({ ok: true, status: 200, data: [leadNode] });
    await flush();
    assert.deepEqual(fbSig!.peek()?.map((n) => n.id), ['agent:lead']);

    // Once live SSE completes actorsQuery, fallback clears cleanly.
    batch(() => {
      syncSig.value = { storeId: 'store-b', phase: 'live', lastSeq: 2, authRequired: false };
      actorsQuery.value = { items: [leadNode], completeness: 'complete' };
    });
    await flush();
    assert.equal(fbSig!.peek(), null);

    // Failed fallback does not hot-loop or claim empty.
    batch(() => {
      syncSig.value = { storeId: 'store-b', phase: 'reconnecting', lastSeq: 2, authRequired: false };
      actorsQuery.value = { items: [], completeness: 'loading' };
    });
    await new Promise((r) => setTimeout(r, 450));
    assert.equal(listCalls.length, 3);
    pendingList.shift()!.resolve({ ok: false, status: 500, error: 'boom' });
    await new Promise((r) => setTimeout(r, 450));
    assert.equal(fbSig!.peek(), null);
    assert.equal(listCalls.length, 3, 'failed fallback must not hot-loop');

    ac.abort();
  });
});
