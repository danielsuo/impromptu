// SP-3 Views outbox-first writes & immediate (0 ms) Pending unit tests (specs/offline.md, specs/views.md).
// Covers:
//   - Outbox-first routing for all reversible Views mutations (instance create/move/resize/reorder/update/
//     select/soft-close/restore/pin-to-nav, annotation save/delete, saved filter save/delete, record save/delete)
//   - Frame-0 immediate Pending -> Queued on stall/offline -> Needs review on 409 CAS / unknown -> clear on commit
//   - Causal create -> 3x coalesced move/resize -> reload persistence -> deterministic ID substitution -> 0 dupes
//   - Black-holed socket timeout + dropped-ack probeOp dedupe (0 duplicate instances/records)
//   - Pre-send Undo cancellation (0 POSTs) + causal inverse when already inflight/sent
//   - Safety gates: one-way class delete & staged widening fail closed offline (E_OFFLINE_ONE_WAY),
//     Ring 3b / tainted views enqueue 0 mutations (E_TAINT_BLOCKED), and sign-out/store switch isolation.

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

const [stateMod, memMod, viewsApi, viewsDialogs, viewsDom, viewsModel] = await Promise.all([
  import('@imp/core/state'),
  import('@imp/core/transports/memory'),
  import('../../../packages/views/ui/views_api.ts'),
  import('../../../packages/views/ui/views_dialogs.ts'),
  import('../../../packages/views/ui/views_dom.ts'),
  import('../../../packages/views/ui/views_model.ts'),
]);

type ViewClassRecord = import('../../../packages/views/ui/views_types.ts').ViewClassRecord;
type ViewInstanceRecord = import('../../../packages/views/ui/views_types.ts').ViewInstanceRecord;
type ViewsHttpClient = import('../../../packages/views/ui/views_types.ts').ViewsHttpClient;
type ViewsOfflineCacheLike = import('../../../packages/views/ui/views_types.ts').ViewsOfflineCacheLike;
type OutboxEntry = import('@imp/core/state').OutboxEntry;
type StateStorage = import('@imp/core/state').StateStorage;
type JsonValue = import('@imp/core/state').JsonValue;

const jsonRes = (status: number, body: unknown, headers?: Record<string, string>) =>
  new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json', ...headers },
  });

async function waitUntil(pred: () => boolean | Promise<boolean>, label: string, timeoutMs = 2_500): Promise<void> {
  const dl = Date.now() + timeoutMs;
  while (!(await pred())) {
    if (Date.now() >= dl) throw new Error(`Timed out waiting for: ${label}`);
    await new Promise((r) => setTimeout(r, 5));
  }
}

function makeFakeDoc(): Document {
  return {
    visibilityState: 'visible',
    defaultView: null,
    activeElement: null,
    addEventListener() {},
    removeEventListener() {},
    dispatchEvent: () => true,
    querySelector: () => null,
    querySelectorAll: () => [],
  } as unknown as Document;
}

function makeMemStorage() {
  const outbox = new Map<string, OutboxEntry>();
  const local: Record<string, JsonValue> = {};
  let purged = false;
  const storage: StateStorage = {
    async load() {
      return { meta: null, nodes: [], rows: [], edges: [], outbox: [...outbox.values()], localPersisted: { ...local } };
    },
    async loadOutbox() {
      return [...outbox.values()];
    },
    async saveCheckpoint() {},
    async saveOutbox(entries, opts) {
      if (opts?.rename) outbox.delete(opts.rename[0]);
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
  return { storage, outbox, local, isPurged: () => purged };
}

function makeMemPageCache(): ViewsOfflineCacheLike {
  const pages = new Map<string, { payload: unknown; stale?: boolean }>();
  return {
    peekPage: <T>(k: string) => (pages.get(k) as { payload: T; stale?: boolean } | undefined) ?? null,
    getPage: async <T>(k: string) => (pages.get(k) as { payload: T; stale?: boolean } | undefined) ?? null,
    putPage: async (inp) => { pages.set(inp.key, { payload: structuredClone(inp.payload), ...(inp.stale !== undefined && { stale: inp.stale }) }); return true; },
    deletePage: async (k) => { pages.delete(k); },
    clearMemory: () => { pages.clear(); },
  };
}

function mkClass(overrides: Partial<ViewClassRecord['class']> = {}): ViewClassRecord {
  const slug = overrides.slug ?? 'ops-grid';
  const id = overrides.id ?? `vc_${slug}`;
  return {
    node_version: 1,
    owner: 'human:owner',
    updated_at_ms: 1_700_000_000_000,
    class: {
      id,
      slug,
      title: overrides.title ?? 'Ops Grid',
      description: 'Test view',
      icon: 'eye',
      origin: 'user',
      paradigm: 'imp.view@1',
      class_version: 1,
      lkg_version: 1,
      spec: { title: 'Ops Grid', sources: [{ id: 's1', kind: 'nodes', tags: ['task'], limit: 20 }] },
      spec_sha256: 'a'.repeat(64),
      params_schema: { scope: { type: 'string', default: 'all' } },
      capabilities: { capabilities: ['ui.read', 'state.read:task'] },
      granted_manifest: { capabilities: ['ui.read', 'state.read:task'] },
      data_ownership: {
        shared_reads: [{ kind: 'nodes', tags: ['task'] }],
        owned_data: {
          annotations_enabled: true,
          saved_filters_enabled: true,
          record_collections: [{ name: 'items', schema_version: 1, fields: { title: 'string' } }],
        },
      },
      supported_surfaces: ['grid', 'pane', 'page'],
      default_size_slot: 'md',
      ring: 'ring3a',
      trust: 'sandboxed',
      tainted: false,
      lifecycle: 'active',
      ...overrides,
    },
  };
}

function mkInstance(
  id: string,
  placement: Partial<ViewInstanceRecord['instance']['placement']> = {},
  inst: Partial<ViewInstanceRecord['instance']> = {},
  nodeVersion = 1,
): ViewInstanceRecord {
  return {
    node_version: nodeVersion,
    owner: 'human:owner',
    updated_at_ms: 1_700_000_000_000,
    instance: {
      id,
      class_id: 'vc_ops-grid',
      upgrade_policy: 'follow_latest',
      surface: 'grid',
      placement: { workbench_id: 'default', order: 0, size_slot: 'md', pinned: false, ...placement },
      param_values: { scope: 'all' },
      filter_state: {},
      lifecycle: 'active',
      ...inst,
    },
  };
}

interface MockServerState {
  classes: ViewClassRecord[];
  instances: Map<string, ViewInstanceRecord>;
  annotations: Map<string, import('../../../packages/views/ui/views_types.ts').ViewAnnotationItem>;
  savedFilters: Map<string, import('../../../packages/views/ui/views_types.ts').ViewSavedFilterItem>;
  records: Map<string, { node_version: number; owner: string; record: Record<string, unknown> }>;
  ops: Map<string, { status: 'committed' | 'rejected' | 'unknown'; seq: number; code?: string; error?: string; outcome?: unknown }>;
  posts: Array<{ url: string; opId: string; body: Record<string, unknown> }>;
  gets: string[];
  probes: string[];
  seq: number;
  forceProbeSeq: number | null;
  nextInstNum: number;
  mode: 'live' | 'hang' | 'drop-after-commit' | 'offline' | 'op-unknown' | 'forbidden';
}

function makeMockViewsServer(initialClasses: ViewClassRecord[], initialInstances: ViewInstanceRecord[] = []) {
  const srv: MockServerState = {
    classes: [...initialClasses],
    instances: new Map(initialInstances.map((r) => [r.instance.id, structuredClone(r)])),
    annotations: new Map(),
    savedFilters: new Map(),
    records: new Map(),
    ops: new Map(),
    posts: [],
    gets: [],
    probes: [],
    seq: 10,
    forceProbeSeq: null,
    nextInstNum: 1,
    mode: 'live',
  };

  const applyPost = (pathname: string, opId: string, body: Record<string, unknown>): { status: number; json: unknown } => {
    const existingOp = opId ? srv.ops.get(opId) : undefined;
    if (existingOp) {
      if (existingOp.status === 'committed') {
        return { status: 200, json: { ...(existingOp.outcome as Record<string, unknown>), deduped: true, seq: existingOp.seq } };
      }
      return { status: 409, json: existingOp.outcome };
    }
    const commit = (outcome: Record<string, unknown>) => {
      const seq = ++srv.seq;
      const out = { ...outcome, seq, client_op_id: opId, deduped: false };
      if (opId) srv.ops.set(opId, { status: 'committed', seq, outcome: out });
      return { status: 200, json: out };
    };
    const rejectCas = (curVer: number, msg: string) => {
      const out = { ok: false, code: 'E_CAS_CONFLICT', error: msg, server_version: curVer, http_status: 409 };
      if (opId) srv.ops.set(opId, { status: 'rejected', seq: srv.seq, code: 'E_CAS_CONFLICT', error: msg, outcome: out });
      return { status: 409, json: out };
    };

    if (pathname === '/api/views/instances') {
      const id = `vi_srv_${srv.nextInstNum++}`;
      const rec = mkInstance(
        id,
        {
          workbench_id: String(body['workbench_id'] ?? 'default'),
          order: typeof body['order'] === 'number' ? body['order'] : 0,
          ...(typeof body['page_slug'] === 'string' && { page_slug: body['page_slug'] }),
          ...(typeof body['page_nav'] === 'string' && { page_nav: body['page_nav'] as 'primary' | 'none' }),
          ...(body['tier_deltas'] && { tier_deltas: body['tier_deltas'] as ViewInstanceRecord['instance']['placement']['tier_deltas'] }),
        },
        {
          class_id: String(body['class_id'] ?? 'vc_ops-grid'),
          surface: (body['surface'] as ViewInstanceRecord['instance']['surface']) ?? 'grid',
        },
        1,
      );
      srv.instances.set(id, rec);
      return commit(rec as unknown as Record<string, unknown>);
    }

    const mvMatch = /^\/api\/views\/instances\/([^/]+)\/move$/.exec(pathname);
    if (mvMatch) {
      const id = decodeURIComponent(mvMatch[1]!);
      const cur = srv.instances.get(id);
      if (!cur) return { status: 404, json: { ok: false, error: `instance ${id} not found` } };
      if (typeof body['expected_version'] === 'number' && body['expected_version'] !== cur.node_version) {
        return rejectCas(cur.node_version, `CAS conflict on node '${id}': expected version ${body['expected_version']}, got ${cur.node_version}`);
      }
      const next: ViewInstanceRecord = {
        ...cur,
        node_version: cur.node_version + 1,
        instance: {
          ...cur.instance,
          ...(typeof body['surface'] === 'string' && { surface: body['surface'] as ViewInstanceRecord['instance']['surface'] }),
          placement: {
            ...cur.instance.placement,
            ...(typeof body['page_slug'] === 'string' && { page_slug: body['page_slug'] }),
            ...(typeof body['page_nav'] === 'string' && { page_nav: body['page_nav'] as 'primary' | 'none' }),
            ...(body['tier_deltas'] && {
              tier_deltas: {
                ...cur.instance.placement.tier_deltas,
                ...(body['tier_deltas'] as Record<string, Record<string, unknown>>),
              },
            }),
          },
        },
      };
      srv.instances.set(id, next);
      return commit({ record: next });
    }

    const delInstMatch = /^\/api\/views\/instances\/([^/]+)\/delete$/.exec(pathname);
    if (delInstMatch) {
      const id = decodeURIComponent(delInstMatch[1]!);
      const cur = srv.instances.get(id);
      if (!cur) return { status: 404, json: { ok: false, error: `instance ${id} not found` } };
      if (typeof body['expected_version'] === 'number' && body['expected_version'] !== cur.node_version) {
        return rejectCas(cur.node_version, `CAS conflict on node '${id}': expected version ${body['expected_version']}, got ${cur.node_version}`);
      }
      const next: ViewInstanceRecord = {
        ...cur,
        node_version: cur.node_version + 1,
        instance: {
          ...cur.instance,
          lifecycle: body['restore'] ? 'active' : body['force_close'] ? 'closed' : 'soft_closed',
        },
      };
      srv.instances.set(id, next);
      return commit({ record: next, paused_trigger_ids: [], reaped_trigger_ids: [] });
    }

    const selInstMatch = /^\/api\/views\/instances\/([^/]+)\/select$/.exec(pathname);
    if (selInstMatch) {
      const id = decodeURIComponent(selInstMatch[1]!);
      const cur = srv.instances.get(id);
      if (!cur) return { status: 404, json: { ok: false, error: `instance ${id} not found` } };
      if (typeof body['expected_version'] === 'number' && body['expected_version'] !== cur.node_version) {
        return rejectCas(cur.node_version, `CAS conflict on node '${id}': expected version ${body['expected_version']}, got ${cur.node_version}`);
      }
      const sel = { ...cur.instance.selection };
      if (body['clear'] === true) delete sel['human:owner'];
      else if (Array.isArray(body['selection'])) sel['human:owner'] = body['selection'] as NonNullable<ViewInstanceRecord['instance']['selection']>[string];
      const next: ViewInstanceRecord = {
        ...cur,
        node_version: cur.node_version + 1,
        instance: { ...cur.instance, selection: sel },
      };
      srv.instances.set(id, next);
      return commit({ record: next });
    }

    const updInstMatch = /^\/api\/views\/instances\/([^/]+)$/.exec(pathname);
    if (updInstMatch) {
      const id = decodeURIComponent(updInstMatch[1]!);
      const cur = srv.instances.get(id);
      if (!cur) return { status: 404, json: { ok: false, error: `instance ${id} not found` } };
      if (typeof body['expected_version'] === 'number' && body['expected_version'] !== cur.node_version) {
        return rejectCas(cur.node_version, `CAS conflict on node '${id}': expected version ${body['expected_version']}, got ${cur.node_version}`);
      }
      const next: ViewInstanceRecord = {
        ...cur,
        node_version: cur.node_version + 1,
        instance: {
          ...cur.instance,
          ...(typeof body['title_override'] === 'string' && { title_override: body['title_override'] }),
          ...(body['param_values'] && { param_values: body['param_values'] as Record<string, JsonValue> }),
          ...(body['filter_state'] && { filter_state: body['filter_state'] as Record<string, JsonValue> }),
        },
      };
      srv.instances.set(id, next);
      return commit(next as unknown as Record<string, unknown>);
    }

    if (pathname === '/api/views/annotations') {
      const aid = typeof body['annotation_id'] === 'string' ? body['annotation_id'] : `vann_${srv.seq + 1}`;
      const cur = srv.annotations.get(aid);
      const item = {
        node_version: (cur?.node_version ?? 0) + 1,
        owner: 'human:owner',
        annotation: {
          id: aid,
          class_id: String(body['class_id']),
          ...(typeof body['instance_id'] === 'string' && { instance_id: body['instance_id'] }),
          target_id: String(body['target_id']),
          ...(typeof body['note'] === 'string' && { note: body['note'] }),
          ...(typeof body['starred'] === 'boolean' && { starred: body['starred'] }),
          lifecycle: 'active' as const,
          created_at_ms: Date.now(),
          updated_at_ms: Date.now(),
        },
      };
      srv.annotations.set(aid, item);
      return commit({ item, created: !cur });
    }

    const delAnnMatch = /^\/api\/views\/annotations\/([^/]+)\/delete$/.exec(pathname);
    if (delAnnMatch) {
      const aid = decodeURIComponent(delAnnMatch[1]!);
      srv.annotations.delete(aid);
      return commit({ annotation_id: aid, deleted: true });
    }

    if (pathname === '/api/views/saved-filters') {
      const fid = typeof body['filter_id'] === 'string' ? body['filter_id'] : `vsf_${srv.seq + 1}`;
      const cur = srv.savedFilters.get(fid);
      const item = {
        node_version: (cur?.node_version ?? 0) + 1,
        owner: 'human:owner',
        saved_filter: {
          id: fid,
          class_id: String(body['class_id']),
          ...(typeof body['instance_id'] === 'string' && { instance_id: body['instance_id'] }),
          name: String(body['name']),
          filters: (body['filters'] as Record<string, JsonValue>) ?? {},
          lifecycle: 'active' as const,
          created_at_ms: Date.now(),
          updated_at_ms: Date.now(),
        },
      };
      srv.savedFilters.set(fid, item);
      return commit({ item, created: !cur });
    }

    const delSfMatch = /^\/api\/views\/saved-filters\/([^/]+)\/delete$/.exec(pathname);
    if (delSfMatch) {
      const fid = decodeURIComponent(delSfMatch[1]!);
      srv.savedFilters.delete(fid);
      return commit({ filter_id: fid, deleted: true });
    }

    if (pathname === '/api/views/records') {
      const rid = typeof body['record_id'] === 'string' ? body['record_id'] : `vrec_${srv.seq + 1}`;
      const cur = srv.records.get(rid);
      if (cur && typeof body['expected_version'] === 'number' && body['expected_version'] !== cur.node_version) {
        return rejectCas(cur.node_version, `CAS conflict on node '${rid}': expected version ${body['expected_version']}, got ${cur.node_version}`);
      }
      const item = {
        node_version: (cur?.node_version ?? 0) + 1,
        owner: 'human:owner',
        record: {
          id: rid,
          class_id: String(body['class_id']),
          collection: String(body['collection']),
          schema_version: 1,
          data: (body['data'] as Record<string, JsonValue>) ?? {},
          lifecycle: 'active',
          created_at_ms: Date.now(),
          updated_at_ms: Date.now(),
        },
      };
      srv.records.set(rid, item);
      return commit({ item, created: !cur, total_class_rows: srv.records.size });
    }

    const delRecMatch = /^\/api\/views\/records\/([^/]+)\/delete$/.exec(pathname);
    if (delRecMatch) {
      const rid = decodeURIComponent(delRecMatch[1]!);
      srv.records.delete(rid);
      return commit({ record_id: rid, deleted: true });
    }

    return { status: 404, json: { ok: false, error: `unhandled ${pathname}` } };
  };

  const fetchImpl = async (url: string, init?: RequestInit): Promise<Response> => {
    const u = new URL(url, 'http://127.0.0.1:1');
    const method = (init?.method ?? 'GET').toUpperCase();
    if (u.pathname.startsWith('/api/ops/')) {
      const opId = decodeURIComponent(u.pathname.slice('/api/ops/'.length));
      const rec = srv.ops.get(opId);
      if (!rec) return jsonRes(404, { ok: false, code: 'E_OP_NOT_FOUND' });
      return jsonRes(200, { ok: true, client_op_id: opId, ...rec });
    }
    if (method === 'GET') {
      srv.gets.push(u.pathname);
      if (u.pathname === '/api/views/classes') return jsonRes(200, { classes: srv.classes, truncated: false });
      if (u.pathname === '/api/views/instances') {
        const inc = u.searchParams.get('include_closed') === 'true';
        const list = [...srv.instances.values()].filter((r) => inc || r.instance.lifecycle === 'active' || r.instance.lifecycle === 'constructing');
        return jsonRes(200, { instances: list, truncated: false });
      }
      if (u.pathname === '/api/views/annotations') return jsonRes(200, { annotations: [...srv.annotations.values()], total_class_annotations: srv.annotations.size, truncated: false });
      if (u.pathname === '/api/views/saved-filters') return jsonRes(200, { saved_filters: [...srv.savedFilters.values()], total_class_saved_filters: srv.savedFilters.size, truncated: false });
      if (u.pathname === '/api/views/records') return jsonRes(200, { records: [...srv.records.values()], total_class_rows: srv.records.size, truncated: false });
      return jsonRes(200, { ok: true });
    }
    const headers = (init?.headers ?? {}) as Record<string, string>;
    const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as Record<string, unknown>) : {};
    const opId = String(headers['Idempotency-Key'] ?? body['client_op_id'] ?? '');
    srv.posts.push({ url, opId, body });

    if (srv.mode === 'offline') {
      throw new TypeError('Failed to fetch');
    }
    if (srv.mode === 'hang') {
      return await new Promise<Response>((_res, rej) => {
        init?.signal?.addEventListener('abort', () => {
          rej(Object.assign(new Error('Aborted'), { name: 'AbortError' }));
        }, { once: true });
      });
    }
    if (srv.mode === 'op-unknown') {
      const error = 'operation outcome is unknown after disconnect or server restart';
      if (opId) srv.ops.set(opId, { status: 'unknown', seq: srv.seq, code: 'E_OP_UNKNOWN', error });
      return jsonRes(409, { ok: false, code: 'E_OP_UNKNOWN', status: 'unknown', client_op_id: opId, error });
    }
    if (srv.mode === 'forbidden') {
      return jsonRes(403, { ok: false, code: 'E_FORBIDDEN', error: 'permission denied: read-only scope' });
    }
    const applied = applyPost(u.pathname, opId, body);
    if (srv.mode === 'drop-after-commit') {
      throw new TypeError('socket hang up after server commit');
    }
    return jsonRes(applied.status, applied.json);
  };

  const client: ViewsHttpClient = {
    baseUrl: 'http://127.0.0.1:1',
    resolveUrl: (u) => u,
    fetch: fetchImpl,
    json: async <T>(url: string, init?: RequestInit): Promise<T> => {
      const r = await fetchImpl(url, init);
      const data = (await r.json().catch(() => ({}))) as Record<string, unknown>;
      if (!r.ok) {
        throw Object.assign(new Error(String(data['error'] ?? `HTTP ${r.status}`)), {
          status: r.status,
          code: data['code'],
        });
      }
      return data as T;
    },
  };

  const probeOp = async (_storeId: string, clientOpId: string) => {
    srv.probes.push(clientOpId);
    const rec = srv.ops.get(clientOpId);
    if (!rec) return { status: 'not_found' as const, committed: false };
    return {
      status: rec.status,
      committed: rec.status === 'committed',
      headSeq: srv.forceProbeSeq ?? rec.seq,
      ...(rec.code && { code: rec.code }),
      ...(rec.error && { error: rec.error }),
      ...(rec.outcome !== undefined && { outcome: rec.outcome as JsonValue }),
    };
  };

  return { srv, client, probeOp };
}

describe('SP-3 Views outbox-first writes & immediate 0 ms Pending', () => {
  it('1. causal create -> 3x coalesced move/resize on stalled net, frame-0 Pending, survives reload, substitutes ID with 0 dupes', async () => {
    const cls = mkClass();
    const { srv, client, probeOp } = makeMockViewsServer([cls]);
    const mem = makeMemStorage();
    const pageCache = makeMemPageCache();
    const base = memMod.createMemoryTransport({ storeId: 'default' });
    const transport = { ...base, probeOp };

    const st1 = stateMod.createState({
      transport, storage: mem.storage, channelFactory: null, url: null,
      attemptTimeoutMs: 40, retryBaseMs: 30, random: () => 0.2,
    });
    const ac1 = new AbortController();
    await st1.ready;
    await waitUntil(() => st1.sync.peek().phase === 'live', 'st1 live');

    const doc1 = makeFakeDoc();
    const hub1 = viewsApi.acquireViewsHub(doc1, st1, {
      client, state: st1, offlineCache: pageCache,
      registerActionExecutor: st1.registerActionExecutor.bind(st1),
    }, ac1.signal);
    await hub1.refresh({ force: true });

    try {
      // Stall the network while sync.phase is STILL 'live'.
      srv.mode = 'hang';
      const created = await Promise.race([
        viewsDialogs.addDashboardInstance({
          doc: doc1, hub: hub1, cls, workbenchId: 'default', signal: ac1.signal,
        }),
        new Promise<null>((_, rej) => setTimeout(() => rej(new Error('addDashboardInstance stalled on black-holed network')), 400)),
      ]);
      assert.ok(created, 'addDashboardInstance returns immediately at 0 ms via durable outbox');
      const tempId = created.instance.id;
      assert.ok(tempId.startsWith('vi_pending_'), `expected deterministic vi_pending_ id, got ${tempId}`);

      // Frame-0 immediate Pending badge on the newly placed tile & topbar count.
      const hubWithBadge = hub1 as unknown as {
        commitBadgeFor?: (targetId: string) => import('@imp/core/state').CommitBadge | null;
        enqueueMove?: (req: import('../../../packages/views/ui/views_types.ts').ViewInstanceMoveReq, label?: string) => Promise<OutboxEntry | null>;
      };
      assert.equal(typeof hubWithBadge.commitBadgeFor, 'function', 'hub.commitBadgeFor must exist');
      assert.equal(typeof hubWithBadge.enqueueMove, 'function', 'hub.enqueueMove must exist');
      assert.equal(hubWithBadge.commitBadgeFor!(tempId)?.label, 'Pending', 'frame-0 Pending badge on tile');
      assert.equal(st1.sync.peek().visiblePendingCount, 1, 'topbar visiblePendingCount at 0 ms');

      // Drag/resize 3 times while stalled -> coalesced into 1 queued move linked via dependsOn to create.
      for (const [col, row, ord] of [[2, 1, 1], [2, 2, 2], [3, 2, 0]] as const) {
        await hubWithBadge.enqueueMove!({
          instance_id: tempId,
          tier_deltas: { wide: { order: ord, grid: { col_span: col, row_span: row } } },
        }, 'Resize tile');
      }
      const obBeforeReload = st1.outbox.peek().filter((e) => e.action?.kind === 'views.op');
      assert.equal(obBeforeReload.length, 2, '1 create + 1 coalesced move (3 intermediate moves coalesced)');
      const createOp = obBeforeReload[0]!;
      const moveOp = obBeforeReload[1]!;
      assert.ok(moveOp.dependsOn.includes(createOp.clientOpId), 'move dependsOn pending create');

      // Wait for black-holed create to time out -> transitions Pending -> Queued.
      await waitUntil(() => {
        const e = st1.outbox.peek().find((x) => x.clientOpId === createOp.clientOpId);
        return Boolean(e && e.status === 'queued' && e.attempts >= 1 && e.needsProbe);
      }, 'stalled create times out and parks');
      assert.equal(hubWithBadge.commitBadgeFor!(tempId)?.label, 'Queued', 'badge transitions to Queued on stall');

      // Simulate full browser reload mid-stall: dispose st1/hub1, create fresh st2/hub2 from same IDB storage.
      ac1.abort();
      st1.dispose();

      const st2 = stateMod.createState({
        transport, storage: mem.storage, channelFactory: null, url: null,
        attemptTimeoutMs: 500, retryBaseMs: 25, random: () => 0.1,
      });
      const ac2 = new AbortController();
      try {
        await st2.ready;
        const doc2 = makeFakeDoc();
        const hub2 = viewsApi.acquireViewsHub(doc2, st2, {
          client, state: st2, offlineCache: pageCache,
          registerActionExecutor: st2.registerActionExecutor.bind(st2),
        }, ac2.signal);
        const hub2Ext = hub2 as unknown as typeof hubWithBadge;

        // Immediately after reload, optimistic tile + final coalesced 3x2 geometry is projected!
        const reloadedTile = hub2.snapshot.peek().instances.find((r) => r.instance.id === tempId);
        assert.ok(reloadedTile, 'pending tile survives reload');
        const eff = viewsModel.resolveTierPlacement(reloadedTile.instance.placement, 'wide');
        assert.equal(eff.grid.col_span, 3);
        assert.equal(eff.grid.row_span, 2);
        assert.equal(eff.order, 0);

        // Recover network -> drains create then move in order, substituting vi_pending_* -> vi_srv_1.
        srv.mode = 'live';
        st2.retryNow();
        await waitUntil(() => st2.outbox.peek().every((e) => e.status === 'acked'), 'outbox drains cleanly');
        await waitUntil(() => hub2.snapshot.peek().instances.some((r) => r.instance.id === 'vi_srv_1'), 'hub reflects server ID');

        assert.equal(srv.instances.size, 1, '0 duplicate instances created on server');
        const srvInst = srv.instances.get('vi_srv_1')!;
        const srvEff = viewsModel.resolveTierPlacement(srvInst.instance.placement, 'wide');
        assert.equal(srvEff.grid.col_span, 3);
        assert.equal(srvEff.grid.row_span, 2);
        assert.equal(srvEff.order, 0);
        assert.equal(hub2Ext.commitBadgeFor!('vi_srv_1'), null, 'Pending/Queued badge clears on server commit');
      } finally {
        ac2.abort();
        st2.dispose();
      }
    } finally {
      ac1.abort();
      st1.dispose();
    }
  });

  it('2. dropped-ack probeOp dedupe (0 duplicate instances/records), 409 CAS Needs review, and pre-send Undo', async () => {
    const cls = mkClass();
    const inst = mkInstance('vi_1', { order: 0 }, { class_id: cls.class.id }, 1);
    const { srv, client, probeOp } = makeMockViewsServer([cls], [inst]);
    const mem = makeMemStorage();
    const base = memMod.createMemoryTransport({ storeId: 'default' });
    const transport = { ...base, probeOp };

    const st = stateMod.createState({
      transport, storage: mem.storage, channelFactory: null, url: null,
      attemptTimeoutMs: 200, retryBaseMs: 20, random: () => 0.1,
    });
    const ac = new AbortController();
    await st.ready;
    await waitUntil(() => st.sync.peek().phase === 'live', 'live');

    const doc = makeFakeDoc();
    const hub = viewsApi.acquireViewsHub(doc, st, {
      client, state: st, offlineCache: makeMemPageCache(),
      registerActionExecutor: st.registerActionExecutor.bind(st),
    }, ac.signal);
    await hub.refresh({ force: true });

    const hExt = hub as unknown as {
      enqueueRecordSave?: (req: { class_id: string; collection: string; record_id?: string; data: Record<string, JsonValue>; expected_version?: number }) => Promise<OutboxEntry | null>;
      enqueueMove?: (req: import('../../../packages/views/ui/views_types.ts').ViewInstanceMoveReq, label?: string) => Promise<OutboxEntry | null>;
      cancelPendingOp?: (opId: string, cascade?: boolean) => Promise<boolean>;
      commitBadgeFor?: (targetId: string) => import('@imp/core/state').CommitBadge | null;
    };
    assert.equal(typeof hExt.enqueueRecordSave, 'function', 'hub.enqueueRecordSave must exist');

    // (a) Dropped ack after server commit on record.save -> probeOp dedupes with 0 duplicate rows.
    srv.mode = 'drop-after-commit';
    const recOp = await hExt.enqueueRecordSave!({
      class_id: cls.class.id, collection: 'items', data: { title: 'Once only' },
    });
    assert.ok(recOp);
    await waitUntil(() => st.outbox.peek().every((e) => e.status === 'acked'), 'probeOp settles dropped-ack record.save');
    assert.equal(srv.records.size, 1, '0 duplicate records after dropped ack');
    assert.equal(srv.posts.filter((p) => p.url.includes('/api/views/records')).length, 1, 'probeOp avoided resending committed POST');
    await waitUntil(
      () => (hub.getCachedOverlays(cls.class.id)?.records ?? []).some((r) => r.record.data['title'] === 'Once only' && r.node_version === 1),
      'dropped-ack record.save hydrates overlaysCache from server',
    );
    const projRecs = hub.projectOverlays('rec', cls.class.id, hub.getCachedOverlays(cls.class.id)?.records ?? [], (x) => x.record.id);
    assert.equal(projRecs.length, 1, 'dropped-ack record stays projected after probeOp ack');

    // (b) 409 CAS conflict pauses in Needs review without overwriting server state.
    srv.mode = 'live';
    const curSrv = srv.instances.get('vi_1')!;
    srv.instances.set('vi_1', {
      ...curSrv,
      node_version: 5,
      instance: { ...curSrv.instance, placement: { ...curSrv.instance.placement, tier_deltas: { wide: { order: 9 } } } },
    });
    const staleMv = await hExt.enqueueMove!({
      instance_id: 'vi_1', expected_version: 1, tier_deltas: { wide: { order: 2 } },
    }, 'Stale move');
    assert.ok(staleMv);
    await waitUntil(() => st.outbox.peek().some((e) => e.clientOpId === staleMv.clientOpId && e.status === 'conflict'), '409 pauses in conflict');
    assert.equal(hExt.commitBadgeFor!('vi_1')?.label, 'Needs review', '409 shows Needs review badge');
    assert.equal(srv.instances.get('vi_1')!.instance.placement.tier_deltas?.wide?.order, 9, 'server state untouched');

    // Resolve via take-server clears Needs review.
    await st.resolveConflict(staleMv.clientOpId, 'take-server');
    assert.equal(hExt.commitBadgeFor!('vi_1'), null);

    // (c) Pre-send Undo while offline cancels queued op with 0 HTTP POSTs.
    base.setFaults({ offline: true });
    await waitUntil(() => st.sync.peek().phase === 'offline', 'offline');
    const postsBeforeUndo = srv.posts.length;
    const queuedOp = await hExt.enqueueMove!({
      instance_id: 'vi_1', expected_version: 5, tier_deltas: { wide: { order: 3 } },
    }, 'Offline move');
    assert.ok(queuedOp);
    assert.equal(hExt.commitBadgeFor!('vi_1')?.label, 'Queued');
    assert.equal(await hExt.cancelPendingOp!(queuedOp.clientOpId, true), true, 'pre-send Undo cancels queued op');
    assert.equal(srv.posts.length, postsBeforeUndo, '0 POSTs after pre-send Undo');
    assert.equal(hExt.commitBadgeFor!('vi_1'), null);

    ac.abort();
    st.dispose();
  });

  it('3. safety & isolation: one-way class delete/widening blocked offline, Ring 3b/tainted enqueues 0 ops, sign-out/store switch isolates', async () => {
    const taintedCls = mkClass({ id: 'vc_tainted', slug: 'tainted', origin: 'workspace_repo', ring: 'ring3b', tainted: true });
    const okCls = mkClass();
    const { srv, client, probeOp } = makeMockViewsServer([okCls, taintedCls]);
    const memA = makeMemStorage();
    const memB = makeMemStorage();
    const base = memMod.createMemoryTransport({ storeId: 's1' });
    const transport = { ...base, probeOp };

    const stA = stateMod.createState({
      transport, storage: memA.storage, instanceId: 'i1', principalHash: 'alice', storeId: 's1',
      channelFactory: null, url: null,
    });
    const stB = stateMod.createState({
      transport, storage: memB.storage, instanceId: 'i1', principalHash: 'bob', storeId: 's1',
      channelFactory: null, url: null,
    });
    const ac = new AbortController();
    await Promise.all([stA.ready, stB.ready]);
    await waitUntil(() => stA.sync.peek().phase === 'live' && stB.sync.peek().phase === 'live', 'both live');

    const docA = makeFakeDoc();
    const docB = makeFakeDoc();
    const hubA = viewsApi.acquireViewsHub(docA, stA, {
      client, state: stA, offlineCache: makeMemPageCache(),
      registerActionExecutor: stA.registerActionExecutor.bind(stA),
    }, ac.signal);
    const hubB = viewsApi.acquireViewsHub(docB, stB, {
      client, state: stB, offlineCache: makeMemPageCache(),
      registerActionExecutor: stB.registerActionExecutor.bind(stB),
    }, ac.signal);
    await Promise.all([hubA.refresh({ force: true }), hubB.refresh({ force: true })]);

    const hA = hubA as unknown as {
      enqueueAnnotationSave?: (req: { class_id: string; target_id: string; note: string }) => Promise<OutboxEntry | null>;
      enqueueSavedFilterSave?: (req: { class_id: string; name: string; filters: Record<string, JsonValue> }) => Promise<OutboxEntry | null>;
      enqueueRecordSave?: (req: { class_id: string; collection: string; data: Record<string, JsonValue> }) => Promise<OutboxEntry | null>;
    };
    const hB = hubB as unknown as typeof hA;

    // Ring 3b / tainted class rejects annotation, saved filter, and record writes with E_TAINT_BLOCKED and 0 outbox ops.
    for (const fn of [
      () => hA.enqueueAnnotationSave!({ class_id: 'vc_tainted', target_id: 'n1', note: 'no' }),
      () => hA.enqueueSavedFilterSave!({ class_id: 'vc_tainted', name: 'bad', filters: {} }),
      () => hA.enqueueRecordSave!({ class_id: 'vc_tainted', collection: 'items', data: { title: 'no' } }),
    ]) {
      await assert.rejects(fn, (e: unknown) => (e as { code?: string }).code === viewsModel.ERR_TAINT_BLOCKED);
    }
    assert.equal(stA.outbox.peek().length, 0, 'tainted class enqueued 0 mutations');

    // Offline one-way gates fail closed with E_OFFLINE_ONE_WAY and 0 outbox ops.
    base.setFaults({ offline: true });
    await waitUntil(() => stA.sync.peek().phase === 'offline' && stB.sync.peek().phase === 'offline', 'both offline');
    await assert.rejects(
      () => hubA.api.deleteClass({ class_id: okCls.class.id, plan_hash: '0'.repeat(64) }, ac.signal),
      (e: unknown) => (e as { code?: string }).code === viewsModel.ERR_OFFLINE_ONE_WAY,
    );
    await assert.rejects(
      () => hubA.api.approveStagedClass({ class_id: okCls.class.id, staged_version: 2 }, ac.signal),
      (e: unknown) => (e as { code?: string }).code === viewsModel.ERR_OFFLINE_ONE_WAY,
    );
    assert.equal(stA.outbox.peek().length, 0, 'one-way actions never queued offline');

    // Sign-out / principal isolation: queue in A and B, purge A -> A wiped, B untouched.
    await hA.enqueueRecordSave!({ class_id: okCls.class.id, collection: 'items', data: { title: 'Alice' } });
    await hB.enqueueRecordSave!({ class_id: okCls.class.id, collection: 'items', data: { title: 'Bob' } });
    assert.equal(stA.outbox.peek().length, 1);
    assert.equal(stB.outbox.peek().length, 1);
    await stA.purgeAll();
    assert.equal(memA.isPurged(), true);
    assert.equal(stA.outbox.peek().length, 0);
    assert.equal(stB.outbox.peek().length, 1, 'sibling principal outbox untouched');

    ac.abort();
    stA.dispose();
    stB.dispose();
  });

  it('4. 409 E_OP_UNKNOWN -> unknown Needs review, offline move->update->move->move coalescing, and dropped-ack overlay refresh on immediate retirement', async () => {
    const cls = mkClass();
    const inst = mkInstance('vi_1', { order: 0 }, { class_id: cls.class.id }, 1);
    const { srv, client, probeOp } = makeMockViewsServer([cls], [inst]);
    const mem = makeMemStorage();
    const base = memMod.createMemoryTransport({ storeId: 'default' });
    const transport = { ...base, probeOp };

    const st = stateMod.createState({
      transport, storage: mem.storage, channelFactory: null, url: null,
      attemptTimeoutMs: 120, retryBaseMs: 20, random: () => 0.1,
    });
    const ac = new AbortController();
    await st.ready;
    await waitUntil(() => st.sync.peek().phase === 'live', 'live');

    const doc = makeFakeDoc();
    const hub = viewsApi.acquireViewsHub(doc, st, {
      client, state: st, offlineCache: makeMemPageCache(),
      registerActionExecutor: st.registerActionExecutor.bind(st),
    }, ac.signal);
    await hub.refresh({ force: true });

    try {
      // (a) 409 E_OP_UNKNOWN stays 'unknown' (never misclassified as 'conflict') and shows Needs review.
      srv.mode = 'op-unknown';
      const unkOp = await hub.enqueueUpdate({ instance_id: 'vi_1', expected_version: 1, title_override: 'Maybe' }, 'Unknown update');
      assert.ok(unkOp);
      await waitUntil(
        () => st.outbox.peek().some((e) => e.clientOpId === unkOp.clientOpId && (e.status === 'unknown' || e.status === 'conflict')),
        '409 E_OP_UNKNOWN settles',
      );
      const unkEntry = st.outbox.peek().find((e) => e.clientOpId === unkOp.clientOpId)!;
      assert.equal(unkEntry.status, 'unknown', '409 E_OP_UNKNOWN must map to unknown, not CAS conflict');
      assert.equal(unkEntry.conflict, undefined, 'unknown op must not carry CAS conflict metadata');
      await waitUntil(() => srv.probes.includes(unkOp.clientOpId), 'state probes unknown op');
      assert.equal(st.outbox.peek().find((e) => e.clientOpId === unkOp.clientOpId)?.status, 'unknown');
      const unkBadge = hub.commitBadgeFor('vi_1');
      assert.equal(unkBadge?.state, 'review');
      assert.equal(unkBadge?.label, 'Needs review');
      assert.equal(unkBadge?.tone, 'warn');
      st.dismissOp(unkOp.clientOpId);
      await waitUntil(() => hub.commitBadgeFor('vi_1') === null, 'dismissed unknown clears badge');

      // Also verify needsProbe -> probeOp returning status: 'unknown' pauses in unknown / Needs review.
      srv.mode = 'offline';
      const probeUnk = await hub.enqueueUpdate({ instance_id: 'vi_1', expected_version: 1, title_override: 'ProbeMaybe' }, 'Probe unknown');
      assert.ok(probeUnk);
      srv.ops.set(probeUnk.clientOpId, { status: 'unknown', seq: srv.seq, code: 'E_OP_UNKNOWN' });
      await waitUntil(
        () => st.outbox.peek().some((e) => e.clientOpId === probeUnk.clientOpId && e.status === 'unknown'),
        'probeOp unknown pauses in unknown',
      );
      assert.equal(hub.commitBadgeFor('vi_1')?.label, 'Needs review');
      st.dismissOp(probeUnk.clientOpId);
      await waitUntil(() => hub.commitBadgeFor('vi_1') === null, 'dismissed probe-unknown clears badge');

      // (b) Offline move -> update -> move -> move and select -> update -> select -> select coalesce without E_CYCLE_DEP.
      base.setFaults({ offline: true });
      await waitUntil(() => st.sync.peek().phase === 'offline', 'offline');
      const m1 = await hub.enqueueMove({ instance_id: 'vi_1', expected_version: 1, tier_deltas: { wide: { order: 1, grid: { col_span: 2, row_span: 1 } } } }, 'M1');
      const u1 = await hub.enqueueUpdate({ instance_id: 'vi_1', expected_version: 1, title_override: 'Mid' }, 'U1');
      const m2 = await hub.enqueueMove({ instance_id: 'vi_1', expected_version: 1, tier_deltas: { wide: { order: 2, grid: { col_span: 3, row_span: 1 } } } }, 'M2');
      const m3 = await hub.enqueueMove({ instance_id: 'vi_1', expected_version: 1, tier_deltas: { wide: { order: 4, grid: { col_span: 3, row_span: 2 } } } }, 'M3');
      assert.ok(m1 && u1 && m2 && m3);
      assert.notEqual(m2.clientOpId, m1.clientOpId, 'M2 must not fold across intervening U1 into M1');
      assert.equal(m3.clientOpId, m2.clientOpId, 'M3 must coalesce into M2, not M1');
      const obAfterMoves = st.outbox.peek().filter((e) => e.status === 'queued');
      assert.deepEqual(obAfterMoves.map((e) => e.clientOpId), [m1.clientOpId, u1.clientOpId, m2.clientOpId]);
      assert.deepEqual(obAfterMoves[0]!.dependsOn, []);
      assert.deepEqual(obAfterMoves[1]!.dependsOn, [m1.clientOpId]);
      assert.deepEqual(obAfterMoves[2]!.dependsOn, [m1.clientOpId, u1.clientOpId]);
      assert.equal(((viewsModel.parseViewsOp(obAfterMoves[0]!)!.body['tier_deltas'] as Record<string, Record<string, unknown>>)['wide']!)['order'], 1);
      assert.equal(((viewsModel.parseViewsOp(obAfterMoves[2]!)!.body['tier_deltas'] as Record<string, Record<string, unknown>>)['wide']!)['order'], 4);

      const s1 = await hub.enqueueSelect({ instance_id: 'vi_1', selection: [{ id: 'row-1' }] }, 'human:owner', 'S1');
      const u2 = await hub.enqueueUpdate({ instance_id: 'vi_1', expected_version: 1, title_override: 'After' }, 'U2');
      const s2 = await hub.enqueueSelect({ instance_id: 'vi_1', selection: [{ id: 'row-2' }] }, 'human:owner', 'S2');
      const s3 = await hub.enqueueSelect({ instance_id: 'vi_1', selection: [{ id: 'row-3' }] }, 'human:owner', 'S3');
      assert.ok(s1 && u2 && s2 && s3);
      assert.notEqual(s2.clientOpId, s1.clientOpId, 'S2 must not fold across intervening U2 into S1');
      assert.equal(s3.clientOpId, s2.clientOpId, 'S3 must coalesce into S2');

      // Cancel an unsent record save while offline -> 0 overlay GETs and 0 cached rows.
      const getsBeforeCancel = srv.gets.filter((g) => g === '/api/views/records').length;
      const unsentRec = await hub.enqueueRecordSave({ class_id: cls.class.id, collection: 'items', data: { title: 'CancelMe' } });
      assert.ok(unsentRec);
      assert.equal(await hub.cancelPendingOp(unsentRec.clientOpId, true), true);
      assert.equal(srv.gets.filter((g) => g === '/api/views/records').length, getsBeforeCancel);
      assert.equal(hub.getCachedOverlays(cls.class.id)?.records?.length ?? 0, 0);

      // Reconnect and verify all 6 causal ops drain in exact order with 0 CAS conflicts.
      const postStart = srv.posts.length;
      srv.mode = 'live';
      base.clearFaults();
      await waitUntil(() => st.outbox.peek().every((e) => e.status === 'acked'), 'interleaved moves/selects drain');
      assert.deepEqual(
        srv.posts.slice(postStart).map((p) => p.opId),
        [m1.clientOpId, u1.clientOpId, m2.clientOpId, s1.clientOpId, u2.clientOpId, s2.clientOpId],
      );
      const afterInst = srv.instances.get('vi_1')!;
      assert.equal(afterInst.instance.title_override, 'After');
      assert.equal(afterInst.instance.selection?.['human:owner']?.[0]?.id, 'row-3');
      const eff = viewsModel.resolveTierPlacement(afterInst.instance.placement, 'wide');
      assert.equal(eff.order, 4);
      assert.equal(eff.grid.col_span, 3);
      assert.equal(eff.grid.row_span, 2);

      // (c) Dropped-ack probeOp with BOTH acked retention (r < ackSeq) AND immediate retirement (r >= ackSeq).
      srv.mode = 'drop-after-commit';
      srv.forceProbeSeq = null;
      const ann1 = await hub.enqueueAnnotationSave({ class_id: cls.class.id, instance_id: 'vi_1', target_id: 't-1', note: 'Keep ann', starred: true });
      const sf1 = await hub.enqueueSavedFilterSave({ class_id: cls.class.id, instance_id: 'vi_1', name: 'Keep sf', filters: { scope: 'a' } });
      assert.ok(ann1 && sf1);
      await waitUntil(
        () => (hub.getCachedOverlays(cls.class.id)?.annotations ?? []).some((x) => x.annotation.target_id === 't-1' && x.node_version === 1)
          && (hub.getCachedOverlays(cls.class.id)?.saved_filters ?? []).some((x) => x.saved_filter.name === 'Keep sf' && x.node_version === 1),
        'dropped-ack ann/sf refreshed on acked',
      );

      // Immediate retirement: headSeq 0 <= state lastSeq 0 removes entry from outbox directly via ret().
      srv.forceProbeSeq = 0;
      const recRet = await hub.enqueueRecordSave({ class_id: cls.class.id, collection: 'items', data: { title: 'Retired keep' } });
      const annRet = await hub.enqueueAnnotationSave({ class_id: cls.class.id, instance_id: 'vi_1', target_id: 't-2', note: 'Retired ann' });
      const sfRet = await hub.enqueueSavedFilterSave({ class_id: cls.class.id, instance_id: 'vi_1', name: 'Retired sf', filters: { scope: 'b' } });
      const updRet = await hub.enqueueUpdate({ instance_id: 'vi_1', expected_version: afterInst.node_version, title_override: 'Retired Title' }, 'Retired upd');
      assert.ok(recRet && annRet && sfRet && updRet);
      await waitUntil(
        () => [recRet, annRet, sfRet, updRet].every((o) => !st.outbox.peek().some((e) => e.clientOpId === o.clientOpId)),
        'probeOp immediately retires entries when r >= ackSeq',
      );
      await waitUntil(
        () => (hub.getCachedOverlays(cls.class.id)?.records ?? []).some((x) => x.record.data['title'] === 'Retired keep' && x.node_version === 1)
          && (hub.getCachedOverlays(cls.class.id)?.annotations ?? []).some((x) => x.annotation.target_id === 't-2' && x.node_version === 1)
          && (hub.getCachedOverlays(cls.class.id)?.saved_filters ?? []).some((x) => x.saved_filter.name === 'Retired sf' && x.node_version === 1)
          && hub.snapshot.peek().instances.find((r) => r.instance.id === 'vi_1')?.instance.title_override === 'Retired Title',
        'immediately retired dropped-ack overlays and instance refresh from server',
      );
      const recId = viewsModel.parseViewsOp(recRet)!.targetId;
      const delRet = await hub.enqueueRecordDelete({ class_id: cls.class.id, record_id: recId, expected_version: 1 });
      assert.ok(delRet);
      await waitUntil(
        () => !st.outbox.peek().some((e) => e.clientOpId === delRet.clientOpId)
          && !(hub.getCachedOverlays(cls.class.id)?.records ?? []).some((x) => x.record.id === recId),
        'immediately retired dropped-ack record.delete refreshes cache',
      );
      assert.equal(srv.posts.filter((p) => p.opId === recRet.clientOpId).length, 1);
      assert.equal(srv.posts.filter((p) => p.opId === delRet.clientOpId).length, 1);
    } finally {
      ac.abort();
      st.dispose();
    }
  });

  it('5. restoreInstance after committed soft-close + refresh, cycle-safe chained reorder moves, and promoteViewToNav/syncNav settle semantics', async () => {
    const cls = mkClass({ supported_surfaces: ['grid', 'page'] });
    const instA = mkInstance('vi_a', { order: 0 }, { class_id: cls.class.id }, 1);
    const instB = mkInstance('vi_b', { order: 1 }, { class_id: cls.class.id }, 1);
    const { srv, client, probeOp } = makeMockViewsServer([cls], [instA, instB]);
    const mem = makeMemStorage();
    const base = memMod.createMemoryTransport({ storeId: 'default' });
    const st = stateMod.createState({
      transport: { ...base, probeOp }, storage: mem.storage, channelFactory: null, url: null,
      attemptTimeoutMs: 500, retryBaseMs: 20, random: () => 0.1,
    });
    const ac = new AbortController();
    await st.ready;
    await waitUntil(() => st.sync.peek().phase === 'live', 'live');

    const doc = makeFakeDoc();
    let refreshedPages: Array<{ slug: string; nav: string }> = [];
    const host = {
      document: doc,
      client,
      state: st,
      offlineCache: makeMemPageCache(),
      registerActionExecutor: st.registerActionExecutor.bind(st),
      refreshPages: async () => {
        refreshedPages = [...srv.instances.values()]
          .filter((r) => r.instance.lifecycle === 'active' && r.instance.surface === 'page' && r.instance.placement.page_slug)
          .map((r) => ({ slug: r.instance.placement.page_slug!, nav: r.instance.placement.page_nav ?? 'none' }));
      },
    };
    const hub = viewsApi.acquireViewsHub(doc, st, host, ac.signal);
    await hub.refresh({ force: true });

    try {
      // (a) restoreInstance with the pre-commit onSoftClosed record uses committed v2 even after refresh omits soft_closed.
      let closedSnap: ViewInstanceRecord | null = null;
      await viewsDialogs.softCloseInstance(doc, hub, instA, 'A', ac.signal, (c) => { closedSnap = c; });
      assert.ok(closedSnap);
      await waitUntil(() => srv.instances.get('vi_a')?.instance.lifecycle === 'soft_closed' && st.outbox.peek().every((e) => e.status === 'acked'), 'soft-close committed');
      assert.equal(srv.instances.get('vi_a')!.node_version, 2);
      await hub.refresh({ force: true });
      assert.equal(hub.snapshot.peek().instances.some((r) => r.instance.id === 'vi_a'), false, 'refresh omits soft_closed');
      await viewsDialogs.restoreInstance(doc, hub, closedSnap!, 'A', ac.signal);
      await waitUntil(() => st.outbox.peek().every((e) => e.status === 'acked'), 'restore committed without 409');
      assert.equal(srv.instances.get('vi_a')!.instance.lifecycle, 'active');
      assert.equal(srv.instances.get('vi_a')!.node_version, 3);

      // (b) Offline soft-close undo callback cancels pre-send with 0 POSTs.
      base.setFaults({ offline: true });
      await waitUntil(() => st.sync.peek().phase === 'offline', 'offline');
      const postsBefore = srv.posts.length;
      let closedUndo: (() => Promise<boolean>) | undefined;
      const curA = hub.snapshot.peek().instances.find((r) => r.instance.id === 'vi_a')!;
      await viewsDialogs.softCloseInstance(doc, hub, curA, 'A', ac.signal, ((_c: ViewInstanceRecord, u?: () => Promise<boolean>) => { closedUndo = u; }) as (c: ViewInstanceRecord) => void);
      assert.equal(typeof closedUndo, 'function', 'onSoftClosed exposes pre-send undo callback');
      assert.equal(await closedUndo!(), true);
      assert.equal(st.outbox.peek().filter((e) => e.status !== 'acked').length, 0);
      assert.equal(srv.posts.length, postsBefore, '0 POSTs on offline undo');

      // (c) Cycle-safe chained reorder moves coalesce on reverse swap; 409 on M0 blocks & rolls back M1.
      const enqMv = hub.enqueueMove as (req: import('../../../packages/views/ui/views_types.ts').ViewInstanceMoveReq, label?: string, extraDeps?: readonly string[]) => Promise<OutboxEntry | null>;
      const m0 = await enqMv({ instance_id: 'vi_b', expected_version: 1, tier_deltas: { wide: { order: 0 } } }, 'Reorder tiles');
      assert.ok(m0);
      const m1 = await enqMv({ instance_id: 'vi_a', expected_version: 3, tier_deltas: { wide: { order: 1 } } }, 'Reorder tiles', [m0.clientOpId]);
      assert.ok(m1);
      assert.deepEqual(m1.dependsOn, [m0.clientOpId]);
      const r1 = await enqMv({ instance_id: 'vi_a', expected_version: 3, tier_deltas: { wide: { order: 0 } } }, 'Reorder tiles');
      const r0 = await enqMv({ instance_id: 'vi_b', expected_version: 1, tier_deltas: { wide: { order: 1 } } }, 'Reorder tiles', [r1!.clientOpId]);
      assert.equal(r1?.clientOpId, m1.clientOpId, 'reverse reorder folds vi_a into M1');
      assert.equal(r0?.clientOpId, m0.clientOpId, 'reverse reorder folds vi_b into M0 without E_CYCLE_DEP');
      // Swap once more and force 409 on vi_b when reconnecting.
      await enqMv({ instance_id: 'vi_b', expected_version: 1, tier_deltas: { wide: { order: 0 } } }, 'Reorder tiles');
      await enqMv({ instance_id: 'vi_a', expected_version: 3, tier_deltas: { wide: { order: 1 } } }, 'Reorder tiles', [m0.clientOpId]);
      srv.instances.set('vi_b', { ...srv.instances.get('vi_b')!, node_version: 9 });
      base.clearFaults();
      await waitUntil(() => st.outbox.peek().some((e) => e.clientOpId === m0.clientOpId && e.status === 'conflict'), 'M0 conflicts');
      assert.equal(srv.posts.some((p) => p.opId === m1.clientOpId), false, 'M1 stays unsent behind conflicted M0');
      const projOrder = viewsModel.sortInstancesForTier(hub.snapshot.peek().instances, 'wide').map((r) => r.instance.id);
      assert.deepEqual(projOrder, ['vi_a', 'vi_b'], 'both chained reorder moves roll back in projection');
      await waitUntil(async () => (await st.cancelQueued(m1.clientOpId, { cascade: true })).ok, 'cancel M1');
      await st.resolveConflict(m0.clientOpId, 'take-server');

      // (d) promoteViewToNav rejects on 403, holds while offline until reconnect commit + refreshPages; syncNav waits online & resolves queued offline.
      srv.mode = 'forbidden';
      await assert.rejects(
        () => viewsDom.promoteViewToNav(hub, host, { classId: cls.class.id, pageSlug: 'v_ops-grid', workbenchId: 'default' }, ac.signal),
        /read-only scope/,
      );
      for (const e of st.outbox.peek()) if (e.status === 'failed') st.dismissOp(e.clientOpId);

      srv.mode = 'live';
      base.setFaults({ offline: true });
      await waitUntil(() => st.sync.peek().phase === 'offline', 'offline for promote');
      let promoDone = false;
      const promoP = viewsDom.promoteViewToNav(hub, host, { classId: cls.class.id, pageSlug: 'v_ops-grid', workbenchId: 'default' }, ac.signal)
        .then((u) => { promoDone = true; return u; });
      await waitUntil(() => st.outbox.peek().some((e) => e.status === 'queued' && viewsModel.parseViewsOp(e)?.op === 'inst.create'), 'promote queued offline');
      await new Promise((r) => setTimeout(r, 40));
      assert.equal(promoDone, false, 'promoteViewToNav holds provisional page while offline');
      base.clearFaults();
      const promoUndo = await promoP;
      assert.deepEqual(refreshedPages, [{ slug: 'v_ops-grid', nav: 'primary' }], 'promoteViewToNav resolves after commit + refreshPages');

      // Online syncNav waits for commit + refreshPages.
      assert.equal(await viewsApi.syncNav(host, 'v_ops-grid', false, ac.signal), true);
      assert.deepEqual(refreshedPages, [{ slug: 'v_ops-grid', nav: 'none' }], 'online syncNav commits before resolving');

      // Offline syncNav resolves immediately while queued, then drains on reconnect.
      base.setFaults({ offline: true });
      await waitUntil(() => st.sync.peek().phase === 'offline', 'offline for syncNav');
      assert.equal(await viewsApi.syncNav(host, 'v_ops-grid', true, ac.signal), true);
      assert.deepEqual(refreshedPages, [{ slug: 'v_ops-grid', nav: 'none' }], 'still none on server while offline');
      assert.equal(st.outbox.peek().some((e) => e.status === 'queued' && viewsModel.parseViewsOp(e)?.op === 'inst.move'), true);
      base.clearFaults();
      await waitUntil(() => refreshedPages.some((p) => p.slug === 'v_ops-grid' && p.nav === 'primary'), 'offline syncNav drains on reconnect');

      await promoUndo(ac.signal);
      assert.deepEqual(refreshedPages, [], 'promote undo closes page and refreshes manifest');
    } finally {
      ac.abort();
      st.dispose();
    }
  });
});
