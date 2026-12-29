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
const { createHttpQuotaTransport } = await import('../quota_model.ts');

function jsonRes(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json' },
  });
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
});
