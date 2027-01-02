// Unit tests for packages/models/ui Direct-Store (Option B 6-primitive) adapter.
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

const { createImpClient } = await import('@imp/core/host/client');
const { createHttpQuotaTransport } = await import('../quota_model.ts');

function jsonRes(body: unknown, status = 200, extraHeaders?: Record<string, string>): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json', ...extraHeaders },
  });
}

function collectTableQueries(read: unknown): string[] {
  if (!read || typeof read !== 'object') return [];
  const r = read as Record<string, unknown>;
  if (r['TableQuery'] && typeof r['TableQuery'] === 'object') {
    const t = (r['TableQuery'] as Record<string, unknown>)['table'];
    return typeof t === 'string' ? [t] : [];
  }
  if (r['TableGet'] && typeof r['TableGet'] === 'object') {
    const t = (r['TableGet'] as Record<string, unknown>)['table'];
    return typeof t === 'string' ? [t] : [];
  }
  if (r['Snapshot'] && typeof r['Snapshot'] === 'object') {
    const reads = (r['Snapshot'] as Record<string, unknown>)['reads'];
    return Array.isArray(reads) ? reads.flatMap(collectTableQueries) : [];
  }
  return [];
}

describe('models Direct-Store adapter (Option B)', () => {
  it('reads quota_profiles/models/quota_snapshots/usage_rollup_1m via POST /api/v1/read and refreshes via agent_command', async () => {
    const urls: string[] = [];
    const commits: Array<{ raw: string; body: Record<string, unknown> }> = [];
    const client = createImpClient({
      fetch: async (input, init) => {
        const u = String(input);
        urls.push(u);
        const raw = typeof init?.body === 'string' ? init.body : '';
        const b = raw ? JSON.parse(raw) : null;
        if (u === 'http://127.0.0.1:7710/api/v1/table_revs') {
          assert.ok(Array.isArray(b?.tables), 'POST /api/v1/table_revs MUST carry tables array');
          assert.deepEqual(Object.keys(b), ['tables']);
          const revs: Record<string, number> = {};
          for (const t of b.tables as string[]) revs[t] = 1;
          return jsonRes({ revs }, 200, { 'x-imp-store-seq': '30' });
        }
        if (u === 'http://127.0.0.1:7710/api/v1/read') {
          assert.equal(b.op, 'read', 'POST /api/v1/read MUST carry op: "read"');
          const reads = b.read?.Snapshot?.reads ?? [];
          const firstTable = reads[0]?.TableQuery?.table;
          if (firstTable === 'quota_profiles') {
            return jsonRes({
              result: {
                Snapshot: {
                  seq: 30,
                  results: [
                    { TableRows: [{ columns: { bucket_key: { Text: 'b1' }, display_name: { Text: 'Slot 1' }, pool_kind: { Text: 'shared_slot' }, sharing_scope: { Text: 'shared' } } }] },
                    { Node: { id: 'policy:store.settings', tags: ['policy'], body: { 'models.default': 'gemini-2.5-pro' }, version: 1, updated_at: 100 } },
                    { Nodes: [] },
                  ],
                },
              },
            });
          }
          if (firstTable === 'models') {
            return jsonRes({
              result: {
                Snapshot: {
                  seq: 30,
                  results: [
                    { TableRows: [{ columns: { id: { Text: 'gemini-2.5-pro' }, provider: { Text: 'gemini' }, available: { Bool: true } } }] },
                    { Node: { id: 'policy:store.settings', tags: ['policy'], body: { 'models.default': 'gemini-2.5-pro' }, version: 1, updated_at: 100 } },
                    { Nodes: [] },
                  ],
                },
              },
            });
          }
          if (firstTable === 'quota_snapshots') {
            return jsonRes({
              result: {
                Snapshot: {
                  seq: 31,
                  results: [
                    { TableRows: [{ columns: { id: { Text: 's1' }, bucket_key: { Text: 'b1' }, ts_ms: { Int: Date.now() }, remaining_fraction: { Real: 0.8 } } }] },
                    { TableRows: [{ columns: { bucket_key: { Text: 'b1' }, display_name: { Text: 'Slot 1' } } }] },
                    { TableRows: [] },
                  ],
                },
              },
            });
          }
        }
        if (u === 'http://127.0.0.1:7710/api/v1/commit') {
          commits.push({ raw, body: b });
          assert.equal(b.ops?.[0]?.PutNode?.body?.op, 'models.refresh');
          assert.ok(b.ops?.some((o: { PutEdge?: { dst?: string; kind?: string } }) => o.PutEdge?.kind === 'assigned_to' && o.PutEdge.dst === 'agent:lead'), 'refresh is addressed to the lead');
          return jsonRes({ head_seq: 32, nodes: [] }, 200);
        }
        return jsonRes({ error: `unexpected ${u}` }, 500);
      },
    });

    (globalThis as Record<string, unknown>)['__impDirectStoreConfig'] = {
      stores: [{ id: 'main', url: 'http://127.0.0.1:7710' }],
      activeStoreId: 'main',
    };
    try {
      const tr = createHttpQuotaTransport({ client, getStoreId: () => 'main' });
      const loaded = await tr.load('5m');
      assert.equal(loaded.profiles.length, 1);
      assert.equal(loaded.models.length, 1);
      assert.equal(loaded.routing?.defaultModel, 'gemini-2.5-pro');

      const hist = await tr.loadBucketHistory('b1', '5m');
      assert.equal(hist.snapshots.length, 1);
      assert.equal(hist.profiles.length, 1);

      await tr.refresh();

      // Delayed clientOpId retry on refreshModelsViaDirectStore produces byte-identical body; unknown storeId fails closed.
      const { refreshModelsViaDirectStore, getModelsViaDirectStore } = await import('../quota_direct_store.ts');
      const cfg = (globalThis as Record<string, unknown>)['__impDirectStoreConfig'] as Parameters<typeof refreshModelsViaDirectStore>[1];
      await refreshModelsViaDirectStore(client, cfg, { clientOpId: 'op-models-fixed-1' });
      await new Promise((r) => setTimeout(r, 8));
      await refreshModelsViaDirectStore(client, cfg, { clientOpId: 'op-models-fixed-1' });
      const fixed = commits.filter((c) => c.body['client_op_id'] === 'op-models-fixed-1');
      assert.equal(fixed.length, 2);
      assert.equal(fixed[0]!.raw, fixed[1]!.raw);

      await assert.rejects(
        () => getModelsViaDirectStore(client, cfg, '/api/quota/summary?store_id=unknown'),
        (err: unknown) => (err as { status?: number }).status === 404,
      );
      assert.equal(urls.some((u) => u.includes('/api/quota/') || u.includes('/api/models/') || u.includes('/api/usage/')), false);
    } finally {
      delete (globalThis as Record<string, unknown>)['__impDirectStoreConfig'];
    }
  });

  it('emits 0 TableQuery requests on an empty store (revs: {}) and skips /api/v1/read when all Snapshot sub-reads are absent', async () => {
    const { getModelsViaDirectStore } = await import('../quota_direct_store.ts');
    const cfg = { stores: [{ id: 'main', url: 'http://127.0.0.1:7710' }], activeStoreId: 'main' };
    const queriedTables: string[] = [];
    const revProbes: string[][] = [];
    let readCalls = 0;
    const client = createImpClient({
      fetch: async (input, init) => {
        const u = String(input);
        const b = typeof init?.body === 'string' && init.body ? JSON.parse(init.body) : null;
        if (u === 'http://127.0.0.1:7710/api/v1/table_revs') {
          assert.deepEqual(Object.keys(b), ['tables']);
          revProbes.push(b.tables);
          return jsonRes({ revs: {} }, 200, { 'x-imp-store-seq': '42' });
        }
        if (u === 'http://127.0.0.1:7710/api/v1/read') {
          readCalls += 1;
          const tbls = collectTableQueries(b.read);
          queriedTables.push(...tbls);
          if (tbls.length > 0) {
            return jsonRes({ ok: false, code: 'E_VALIDATION', error: `table '${tbls[0]}' is not registered; call ensure_table first` }, 400);
          }
          const reads = (b.read?.Snapshot?.reads ?? []) as Array<Record<string, unknown>>;
          return jsonRes({
            result: {
              Snapshot: {
                seq: 42,
                results: reads.map((r) => {
                  if (r['Node']) {
                    return { Node: { id: 'policy:store.settings', tags: ['policy'], body: { 'models.default': 'alpha:m1' } } };
                  }
                  return { Nodes: [] };
                }),
              },
            },
          });
        }
        return jsonRes({ error: `unexpected ${u}` }, 500);
      },
    });

    const summary = await getModelsViaDirectStore(client, cfg, '/api/quota/summary?window=5m');
    assert.deepEqual(summary, { window: '5m', quota_profiles: [], default_model: 'alpha:m1', as_of_seq: 42 });

    const catalog = await getModelsViaDirectStore(client, cfg, '/api/models/catalog?include_unavailable=true');
    assert.deepEqual(catalog, { models: [], default_model: 'alpha:m1', as_of_seq: 42 });

    const readsBeforeSeries = readCalls;
    const series = await getModelsViaDirectStore(client, cfg, '/api/usage/series?window=7d&bucket=b1');
    assert.equal(readCalls, readsBeforeSeries, 'all-absent series Snapshot must skip /api/v1/read');
    assert.deepEqual(series, {
      window: '7d',
      quota_snapshots: [],
      quota_profiles: [],
      samples: [],
      bucket_rows: [],
      rollups: [],
      as_of_seq: 0,
    });
    assert.deepEqual(queriedTables, []);
    assert.deepEqual(revProbes, [
      ['quota_profiles'],
      ['models'],
      ['quota_snapshots', 'quota_profiles', 'usage_rollup_1h'],
    ]);
  });

  it('queries only registered tables, preserves Snapshot index alignment, and does not truncate >200 models rows', async () => {
    const { getModelsViaDirectStore } = await import('../quota_direct_store.ts');
    const cfg = { stores: [{ id: 'main', url: 'http://127.0.0.1:7710' }], activeStoreId: 'main' };
    const allModels = Array.from({ length: 293 }, (_, i) => ({
      columns: { id: { Text: `m-${String(i).padStart(3, '0')}` }, provider: { Text: 'alpha' }, available: { Bool: true } },
    }));
    let registered = new Set<string>(['models']);
    const queriedTables: string[] = [];
    let observedModelsLimit = 0;

    const client = createImpClient({
      fetch: async (input, init) => {
        const u = String(input);
        const b = typeof init?.body === 'string' && init.body ? JSON.parse(init.body) : null;
        if (u === 'http://127.0.0.1:7710/api/v1/table_revs') {
          const revs: Record<string, number> = {};
          for (const t of b.tables as string[]) {
            if (registered.has(t)) revs[t] = 0;
          }
          return jsonRes({ revs }, 200, { 'x-imp-store-seq': '55' });
        }
        if (u === 'http://127.0.0.1:7710/api/v1/read') {
          const reads = (b.read?.Snapshot?.reads ?? []) as Array<Record<string, unknown>>;
          const results = reads.map((r) => {
            const tq = r['TableQuery'] as { table: string; query?: { limit?: number } } | undefined;
            if (tq) {
              queriedTables.push(tq.table);
              assert.ok(registered.has(tq.table), `unexpected query for unregistered table ${tq.table}`);
              if (tq.table === 'models') {
                observedModelsLimit = tq.query?.limit ?? 0;
                return { TableRows: allModels.slice(0, observedModelsLimit) };
              }
              if (tq.table === 'quota_profiles') {
                return { TableRows: [{ columns: { bucket_key: { Text: 'b-mid' }, display_name: { Text: 'Mid Slot' } } }] };
              }
              if (tq.table === 'usage_rollup_1m') {
                return { TableRows: [{ columns: { row_key: { Text: 'r-tail' }, requests: { Int: 9 } } }] };
              }
              return { TableRows: [] };
            }
            if (r['Node']) {
              return { Node: { id: 'policy:store.settings', body: { 'models.default': 'm-292' } } };
            }
            const nodes = r['Nodes'] as { tags?: string[] } | undefined;
            if (nodes?.tags?.includes('quota_profile')) {
              return { Nodes: [{ id: 'qp:node', body: { bucket_key: 'b-node', display_name: 'Node Slot' } }] };
            }
            return { Nodes: [] };
          });
          return jsonRes({ result: { Snapshot: { seq: 55, results } } });
        }
        return jsonRes({ error: `unexpected ${u}` }, 500);
      },
    });

    // models registered (even at rev 0), quota_profiles absent -> summary aligns Node (slot 1) & Nodes (slot 2).
    const summary = await getModelsViaDirectStore(client, cfg, '/api/quota/summary?window=5m');
    assert.equal(summary['default_model'], 'm-292');
    assert.deepEqual(summary['quota_profiles'], [{ bucket_key: 'b-node', display_name: 'Node Slot' }]);

    const catalog = await getModelsViaDirectStore(client, cfg, '/api/models/catalog');
    assert.ok(observedModelsLimit >= 293 && observedModelsLimit <= 5000, `unexpected models limit: ${observedModelsLimit}`);
    assert.equal((catalog['models'] as unknown[]).length, 293);
    assert.equal(catalog['default_model'], 'm-292');
    assert.deepEqual(queriedTables, ['models']);

    // Partial series Snapshot: slot 0 (quota_snapshots) absent, slot 1 (quota_profiles) absent, slot 2 (usage_rollup_1m) present.
    registered = new Set(['usage_rollup_1m']);
    const seriesTail = await getModelsViaDirectStore(client, cfg, '/api/usage/series?window=5m&bucket=b-mid');
    assert.deepEqual(seriesTail['quota_snapshots'], []);
    assert.deepEqual(seriesTail['quota_profiles'], []);
    assert.deepEqual(seriesTail['rollups'], [{ row_key: 'r-tail', requests: 9 }]);

    // Later-registered table (quota_profiles now present at slot 1, slot 0 still absent) is picked up immediately and stays aligned.
    registered = new Set(['quota_profiles', 'usage_rollup_1m']);
    const seriesMid = await getModelsViaDirectStore(client, cfg, '/api/usage/series?window=5m&bucket=b-mid');
    assert.deepEqual(seriesMid['quota_snapshots'], []);
    assert.deepEqual(seriesMid['quota_profiles'], [{ bucket_key: 'b-mid', display_name: 'Mid Slot' }]);
    assert.deepEqual(seriesMid['rollups'], [{ row_key: 'r-tail', requests: 9 }]);
    assert.deepEqual(queriedTables, ['models', 'usage_rollup_1m', 'quota_profiles', 'usage_rollup_1m']);
  });

  it('scopes table_revs per storeBase, falls through on revs: null, and propagates 401/403/5xx and AbortError', async () => {
    const { getModelsViaDirectStore } = await import('../quota_direct_store.ts');
    const multiCfg = {
      stores: [
        { id: 'empty', url: 'http://127.0.0.1:7711' },
        { id: 'full', url: 'http://127.0.0.1:7712' },
      ],
      activeStoreId: 'empty',
    };
    const seenByStore: string[] = [];
    const multiClient = createImpClient({
      fetch: async (input, init) => {
        const u = String(input);
        const b = typeof init?.body === 'string' && init.body ? JSON.parse(init.body) : null;
        if (u === 'http://127.0.0.1:7711/api/v1/table_revs') return jsonRes({ revs: {} });
        if (u === 'http://127.0.0.1:7712/api/v1/table_revs') return jsonRes({ revs: { models: 3 } });
        if (u.endsWith('/api/v1/read')) {
          const tbls = collectTableQueries(b.read);
          seenByStore.push(`${new URL(u).port}:${tbls.join(',')}`);
          const reads = (b.read?.Snapshot?.reads ?? []) as Array<Record<string, unknown>>;
          return jsonRes({
            result: {
              Snapshot: {
                seq: 7,
                results: reads.map((r) =>
                  r['TableQuery']
                    ? { TableRows: [{ columns: { id: { Text: 'full-m1' }, provider: { Text: 'alpha' } } }] }
                    : r['Node'] ? { Node: null } : { Nodes: [] },
                ),
              },
            },
          });
        }
        return jsonRes({ error: `unexpected ${u}` }, 500);
      },
    });
    const emptyCat = await getModelsViaDirectStore(multiClient, multiCfg, '/api/models/catalog?store_id=empty');
    const fullCat = await getModelsViaDirectStore(multiClient, multiCfg, '/api/models/catalog?store_id=full');
    assert.deepEqual(emptyCat['models'], []);
    assert.equal((fullCat['models'] as unknown[]).length, 1);
    assert.deepEqual(seenByStore, ['7711:', '7712:models']);

    // revs: null (backend without table_revs support) falls through to TableQuery, and works with json-only clients.
    const nullCfg = { stores: [{ id: 'main', url: 'http://127.0.0.1:7713' }], activeStoreId: 'main' };
    const nullTables: string[] = [];
    const jsonOnlyClient = {
      baseUrl: '',
      async json<T>(input: string, init?: RequestInit): Promise<T> {
        const b = typeof init?.body === 'string' && init.body ? JSON.parse(init.body) : null;
        if (input.endsWith('/api/v1/table_revs')) return { revs: null } as T;
        if (input.endsWith('/api/v1/read')) {
          nullTables.push(...collectTableQueries(b.read));
          return {
            result: {
              Snapshot: {
                seq: 9,
                results: [
                  { TableRows: [{ columns: { id: { Text: 'null-m1' }, provider: { Text: 'alpha' } } }] },
                  { Node: null },
                  { Nodes: [] },
                ],
              },
            },
          } as T;
        }
        throw new Error(`unexpected ${input}`);
      },
    };
    const nullCat = await getModelsViaDirectStore(jsonOnlyClient, nullCfg, '/api/models/catalog');
    assert.deepEqual(nullTables, ['models']);
    assert.equal((nullCat['models'] as unknown[]).length, 1);

    // json-only client on all-absent Snapshot returns headSeq 0 and skips /api/v1/read.
    let jsonOnlyReads = 0;
    const emptyJsonOnly = {
      baseUrl: '',
      async json<T>(input: string): Promise<T> {
        if (input.endsWith('/api/v1/table_revs')) return { revs: {} } as T;
        jsonOnlyReads += 1;
        throw new Error(`unexpected ${input}`);
      },
    };
    const emptySeries = await getModelsViaDirectStore(emptyJsonOnly, nullCfg, '/api/usage/series?window=5m');
    assert.equal(jsonOnlyReads, 0);
    assert.equal(emptySeries['as_of_seq'], 0);

    // 401/403/500/503 on table_revs propagate without masking as empty or calling /api/v1/read.
    for (const status of [401, 403, 500, 503]) {
      let readHit = false;
      const errClient = createImpClient({
        fetch: async (input) => {
          if (String(input).endsWith('/api/v1/table_revs')) {
            return jsonRes({ ok: false, code: status === 401 ? 'auth_required' : 'E_FAIL', error: `err ${status}` }, status);
          }
          readHit = true;
          return jsonRes({ result: {} }, 200);
        },
      });
      for (const path of ['/api/quota/summary?window=5m', '/api/models/catalog', '/api/usage/series?window=5m']) {
        await assert.rejects(
          () => getModelsViaDirectStore(errClient, nullCfg, path),
          (err: unknown) => {
            const e = err as { status?: number; name?: string };
            return e.status === status && (status !== 401 || e.name === 'AuthRequiredError');
          },
        );
      }
      assert.equal(readHit, false, `status ${status} must not fall through to /api/v1/read`);
    }

    // AbortError propagates cleanly.
    const ac = new AbortController();
    const abortClient = createImpClient({
      fetch: async (_input, init) => {
        ac.abort();
        if (init?.signal?.aborted) throw Object.assign(new Error('Aborted'), { name: 'AbortError' });
        return jsonRes({ revs: {} });
      },
    });
    await assert.rejects(
      () => getModelsViaDirectStore(abortClient, nullCfg, '/api/quota/summary?window=5m', ac.signal),
      { name: 'AbortError' },
    );
  });

  it('merges quota_summary state-node profiles with quota_profiles rows by newest updated_ms and skips deleted nodes', async () => {
    const { getModelsViaDirectStore } = await import('../quota_direct_store.ts');
    const cfg = { stores: [{ id: 'merge-test', url: 'http://127.0.0.1:19999' }], activeStoreId: 'merge-test' };
    const client = createImpClient({
      fetch: async (input) => {
        const url = String(input);
        if (url.endsWith('/api/v1/table_revs')) {
          return jsonRes({ revs: { quota_profiles: 3 } });
        }
        return jsonRes({
          head_seq: 42,
          result: {
            Snapshot: {
              seq: 42,
              results: [
                {
                  TableRows: [
                    { bucket_key: 'claude:provider:quota', provider: 'claude', updated_ms: 100, display_name: 'Old Claude' },
                    { bucket_key: 'codex:provider:quota', provider: 'codex', updated_ms: 500, display_name: 'Fresh Codex' },
                  ],
                },
                { Node: null },
                { Nodes: [] },
                {
                  Nodes: [
                    {
                      id: 'state:models.quota_summary',
                      deleted: false,
                      body: {
                        profiles: [
                          { bucket_key: 'claude:provider:quota', provider: 'claude', updated_ms: 300, display_name: 'Fresh Claude' },
                          { bucket_key: 'codex:provider:quota', provider: 'codex', updated_ms: 200, display_name: 'Stale Codex' },
                          { bucket_key: 'gemini:provider:quota', provider: 'gemini', updated_ms: 400, display_name: 'Gemini' },
                        ],
                      },
                    },
                    {
                      id: 'state:models.quota_summary.deleted',
                      deleted: true,
                      body: {
                        profiles: [
                          { bucket_key: 'ghost:provider:quota', provider: 'ghost', updated_ms: 999, display_name: 'Ghost' },
                        ],
                      },
                    },
                  ],
                },
              ],
            },
          },
        });
      },
    });
    const out = (await getModelsViaDirectStore(client, cfg, '/api/quota/summary?window=5m')) as {
      quota_profiles: Array<Record<string, unknown>>;
    };
    const byKey = new Map(out.quota_profiles.map((p) => [p['bucket_key'], p['display_name']]));
    assert.equal(byKey.size, 3);
    assert.equal(byKey.get('claude:provider:quota'), 'Fresh Claude');
    assert.equal(byKey.get('codex:provider:quota'), 'Fresh Codex');
    assert.equal(byKey.get('gemini:provider:quota'), 'Gemini');
    assert.equal(byKey.has('ghost:provider:quota'), false);
  });

  it('propagates quota_dial from newest non-deleted quota_top/quota_summary node and lets policy override', async () => {
    const { getModelsViaDirectStore } = await import('../quota_direct_store.ts');
    const cfg = { stores: [{ id: 'dial-test', url: 'http://127.0.0.1:19999' }], activeStoreId: 'dial-test' };

    // 1. No policy:store.settings -> picks newest non-deleted quota_dial across quota_top & quota_summary.
    let policyNode: Record<string, unknown> | null = null;
    const client = createImpClient({
      fetch: async (input) => {
        const url = String(input);
        if (url.endsWith('/api/v1/table_revs')) return jsonRes({ revs: { quota_profiles: 1 } });
        return jsonRes({
          head_seq: 50,
          result: {
            Snapshot: {
              seq: 50,
              results: [
                { TableRows: [] },
                { Node: policyNode },
                { Nodes: [] },
                {
                  Nodes: [
                    { id: 'state:old:summary', deleted: false, updated_at: 100, body: { updated_at_ms: 100, quota_dial: 'old-dial', profiles: [] } },
                    { id: 'state:del:summary', deleted: true, updated_at: 999, body: { updated_at_ms: 999, quota_dial: 'ghost-dial', profiles: [] } },
                  ],
                },
                {
                  Nodes: [
                    { id: 'state:new:top', deleted: false, updated_at: 500, body: { updated_at_ms: 500, quota_dial: 'slot-max', quota_top: { pct: 10.5, window: '5m', health: 'ok' } } },
                    { id: 'state:older:top', deleted: false, updated_at: 200, body: { updated_at_ms: 200, quota_dial: 'stale-dial', quota_top: { pct: 4.0, window: '5m', health: 'ok' } } },
                  ],
                },
              ],
            },
          },
        });
      },
    });

    const out1 = (await getModelsViaDirectStore(client, cfg, '/api/quota/summary?window=5m')) as Record<string, unknown>;
    assert.equal(out1['quota_dial'], 'slot-max');

    // 2. Explicit policy:store.settings models.quota_dial overrides summary/top quota_dial.
    policyNode = { id: 'policy:store.settings', deleted: false, body: { models: { quota_dial: 'default' } } };
    const out2 = (await getModelsViaDirectStore(client, cfg, '/api/quota/summary?window=5m')) as Record<string, unknown>;
    assert.equal(out2['quota_dial'], 'default');
  });

  it('preserves quota_endpoints.ts and quota_slots.ts re-export entrypoint parity with quota_model.ts', async () => {
    const [modelMod, endpointsMod, slotsMod] = await Promise.all([
      import('../quota_model.ts'),
      import('../quota_endpoints.ts'),
      import('../quota_slots.ts'),
    ]);
    const expectedKeys = Object.keys(modelMod).sort();
    assert.deepEqual(Object.keys(endpointsMod).sort(), expectedKeys);
    assert.deepEqual(Object.keys(slotsMod).sort(), expectedKeys);
    assert.equal(endpointsMod.createHttpQuotaTransport, modelMod.createHttpQuotaTransport);
    assert.equal(slotsMod.DEFAULT_QUOTA_WINDOW, '5m');
    assert.equal(endpointsMod.isRecord({ ok: true }), true);
    assert.equal(slotsMod.isRecord(null), false);
  });
});
