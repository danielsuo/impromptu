// Behavioral mock-HTTP tests for packages/swarm/ui Direct-Store (/api/v1/* + agent_command) migration (task-7069).

import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const SWARM_UI_ROOT = resolve(HERE, '..');
const REPO_ROOT = resolve(SWARM_UI_ROOT, '../../..');
const UI_ROOT = resolve(REPO_ROOT, 'ui');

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

if (typeof (globalThis as Record<string, unknown>)['HTMLElement'] === 'undefined') {
  Object.assign(globalThis, { HTMLElement: class {} });
}

const directMod = await import('../channel_crud.ts');
const muteMod = await import('../channel_mute.ts');
const outboxMod = await import('../outbox.ts');
const agentCrudMod = await import('../agent_crud.ts');

describe('packages/swarm/ui Direct-Store (/api/v1/* + agent_command)', () => {
  it('task-7069: routes channels, feed, reply, waiting, brief, agents, roles/pools & /api/read over /api/v1/* with Rust wire shapes, request_hash dedupe/conflict, monotonic read markers, prefetch forwarding, and legacy fallback', async () => {
    const { createHash } = await import('node:crypto');
    const calls: Array<{ readonly method: string; readonly path: string; readonly body: unknown }> = [];
    let commitSeq = 50;
    const seenCommits = new Map<string, { readonly hash: string; readonly seq: number }>();
    const canon = (v: unknown): string => {
      if (v === null || typeof v !== 'object') return JSON.stringify(v);
      if (Array.isArray(v)) return `[${v.map((x) => canon(x === undefined ? null : x)).join(',')}]`;
      const r = v as Record<string, unknown>;
      return `{${Object.keys(r).filter((k) => r[k] !== undefined).sort().map((k) => `${JSON.stringify(k)}:${canon(r[k])}`).join(',')}}`;
    };
    const mkClient = (mode: 'direct' | 'empty' | 'err401' | 'err403' | 'err409') => ({
      baseUrl: '',
      instanceId: 'test',
      ...(mode !== 'empty' ? { directStore: { mode: 'auto' as const, autoDetect: true, principal: 'human:alice' } } : {}),
      resolveUrl: (p: string) => p,
      isPluginAssetUrl: () => false,
      openSse: () => ({ close: () => {}, addEventListener: () => {} }) as unknown as import('@imp/core/host/client').EventSourceLike,
      fetchBlobObjectUrl: async () => '',
      async json<T>(p: string, init?: RequestInit): Promise<T> {
        const r = await this.fetch(p, init);
        if (!r.ok) throw new Error(`HTTP ${r.status}`);
        return r.json() as Promise<T>;
      },
      async fetch(p: string, init?: RequestInit): Promise<Response> {
        const method = (init?.method ?? 'GET').toUpperCase();
        const rawBody = typeof init?.body === 'string' ? JSON.parse(init.body) as unknown : null;
        calls.push({ method, path: p, body: rawBody });
        if (p === '/config.json') {
          return new Response(JSON.stringify(mode === 'empty' ? { stores: [] } : { stores: [{ id: 's1', url: '/stores/s1' }], activeStoreId: 's1' }), { status: 200 });
        }
        if (mode === 'empty' && p.startsWith('/api/')) {
          return new Response(JSON.stringify({ ok: true, legacy: true, channels: [] }), { status: 200 });
        }
        if (mode === 'err401') return new Response(JSON.stringify({ error: 'auth required' }), { status: 401 });
        if (mode === 'err403') return new Response(JSON.stringify({ error: 'forbidden' }), { status: 403 });
        if (mode === 'err409' && p === '/stores/s1/api/v1/commit') return new Response(JSON.stringify({ code: 'E_CAS_CONFLICT', error: 'version mismatch' }), { status: 409 });

        if (p === '/stores/s1/api/v1/read') {
          assert.equal((rawBody as Record<string, unknown>)['op'], 'read');
          const rd = (rawBody as { readonly read: Record<string, unknown> }).read;
          if ('TableQuery' in rd) {
            return new Response(JSON.stringify({ result: { TableRows: [{ columns: { id: { Text: 'rm:11:human:alice:main' }, principal: { Text: 'human:alice' }, scope_key: { Text: 'main' }, last_read_seq: { Int: 12 } }, version: 3 }] } }), { status: 200 });
          }
          if ('Edges' in rd) {
            const ed = rd['Edges'] as { readonly src?: string | null; readonly dst?: string | null; readonly kind?: string | null };
            if (ed.src === 'reply-1' && (!ed.kind || ed.kind === 'replies_to')) {
              return new Response(JSON.stringify({ result: { Edges: [{ src: 'reply-1', dst: 'node:msg-1', kind: 'replies_to', created_at: 1100 }] } }), { status: 200 });
            }
            return new Response(JSON.stringify({ result: { Edges: [] } }), { status: 200 });
          }
          if ('Node' in rd) {
            const id = (rd['Node'] as { readonly id: string }).id;
            if (id === 'msg-1') {
              return new Response(JSON.stringify({ result: { Node: { id: 'msg-1', owner: 'human:alice', tags: ['message', 'waiting:human:alice'], body: { text: 'hello', channel: 'main', created_at: 1000, waiting_on: [{ kind: 'human', id: 'alice', wait_target: 'human:alice' }] }, version: 3, updated_at: 1000 } } }), { status: 200 });
            }
            if (id === 'reply-1') {
              return new Response(JSON.stringify({ result: { Node: { id: 'reply-1', owner: 'human:alice', tags: ['message'], body: { text: 'sub', channel: 'main', thread_id: 'msg-1', reply_to: 'msg-1', seq: 15, created_at: 1100 }, version: 1, updated_at: 1100 } } }), { status: 200 });
            }
            if (id === 'actor:worker1') {
              return new Response(JSON.stringify({ result: { Node: { id: 'actor:worker1', owner: 'agent:swarm', tags: ['actor', 'role:worker', 'type:codex'], body: { id: 'worker1', role: 'worker', agent_type: 'codex', model: 'gpt-5' }, version: 1, updated_at: 1000 } } }), { status: 200 });
            }
            return new Response(JSON.stringify({ result: { Node: null } }), { status: 200 });
          }
          if ('Snapshot' in rd) {
            return new Response(JSON.stringify({ result: { Snapshot: { results: [{ Node: { id: 'task-1', owner: 'agent:tasks', tags: ['task'], body: { title: 'T1' }, version: 1, updated_at: 1000 } }, { Edges: [] }, { Edges: [] }] } } }), { status: 200 });
          }
        }
        if (p === '/stores/s1/api/v1/query') {
          const reqObj = rawBody as { readonly op?: string; readonly query: Record<string, unknown> };
          if (reqObj.op === 'incoming_tree') {
            const rid = String(reqObj.query['root_id'] ?? '');
            if (rid === 'msg-1') {
              return new Response(JSON.stringify({
                result: {
                  items: [{
                    edge: { src: 'reply-1', dst: 'node:msg-1', kind: 'replies_to', created_at: 1100 },
                    node: { id: 'reply-1', owner: 'human:alice', tags: ['message'], body: { text: 'r1', channel: 'main', seq: 15, created_at: 1100 }, version: 1, updated_at: 1100 },
                  }],
                  has_more: false,
                },
              }), { status: 200 });
            }
            return new Response(JSON.stringify({ result: { items: [], has_more: false } }), { status: 200 });
          }
          const q = reqObj.query as { readonly tag?: string; readonly require_tags?: readonly string[]; readonly limit?: number; readonly include_out_edges?: boolean };
          assert.ok((q.limit ?? 0) <= 200);
          assert.equal(q.include_out_edges, true);
          assert.equal(typeof q.tag, 'string');
          if (q.tag === 'user_channel') {
            return new Response(JSON.stringify({ result: { items: [{ node: { id: 'channel:ops', owner: 'human:alice', tags: ['channel', 'user_channel', 'channel:ops'], body: { name: 'ops', label: 'ops', description: 'Ops channel', source: 'user' }, version: 2, updated_at: 1000 }, out_edges: [] }], exhausted: true } }), { status: 200 });
          }
          if (q.tag === 'message') {
            return new Response(JSON.stringify({
              result: {
                items: [
                  { node: { id: 'msg-1', owner: 'human:alice', tags: ['message', 'waiting:human:alice'], body: { text: 'hello', channel: 'main', created_at: 1000 }, version: 3, updated_at: 1000 }, out_edges: [] },
                  { node: { id: 'reply-1', owner: 'human:alice', tags: ['message'], body: { text: 'r1', channel: 'main', seq: 15, created_at: 1100 }, version: 1, updated_at: 1100 }, out_edges: [{ src: 'reply-1', dst: 'node:msg-1', kind: 'replies_to', created_at: 1100 }] },
                ],
                exhausted: true,
              },
            }), { status: 200 });
          }
          if (q.tag === 'actor') {
            return new Response(JSON.stringify({ result: { items: [{ node: { id: 'actor:worker1', owner: 'agent:swarm', tags: ['actor', 'role:worker', 'type:codex'], body: { id: 'worker1', role: 'worker', agent_type: 'codex', model: 'gpt-5' }, version: 1, updated_at: 1000 }, out_edges: [] }], exhausted: true } }), { status: 200 });
          }
          if (q.tag === 'role_pool') {
            return new Response(JSON.stringify({ result: { items: [{ node: { id: 'pool:reviewer', owner: 'agent:swarm', tags: ['role_pool'], body: { role: 'reviewer', lifecycle: 'scoped', effective_model: 'gpt-5', config_writable: true }, version: 1, updated_at: 1000 }, out_edges: [] }], exhausted: true } }), { status: 200 });
          }
          if (q.tag === 'agent_runtime') {
            return new Response(JSON.stringify({ result: { items: [{ node: { id: 'agent_runtime:codex', owner: 'agent:agents', tags: ['agent_runtime'], body: { runtime_id: 'codex', plugin_id: 'codex', display_name: 'Codex', models: ['gpt-5'] }, version: 1, updated_at: 1000 }, out_edges: [] }], exhausted: true } }), { status: 200 });
          }
          if (q.tag === 'task') {
            return new Response(JSON.stringify({ result: { items: [{ node: { id: 'task-1', owner: 'agent:tasks', tags: ['task', 'waiting:human:alice'], body: { title: 'Approve', status: 'in_review', priority: 1 }, version: 1, updated_at: 1000 }, out_edges: [] }], exhausted: true } }), { status: 200 });
          }
          return new Response(JSON.stringify({ result: { items: [], exhausted: true } }), { status: 200 });
        }
        if (p === '/stores/s1/api/v1/commit') {
          const cb = rawBody as { readonly client_op_id: string; readonly preconditions?: readonly Record<string, unknown>[]; readonly ops: readonly Record<string, unknown>[] };
          for (const pre of cb.preconditions ?? []) {
            if ('NodeVersion' in pre) {
              const nv = pre['NodeVersion'] as Record<string, unknown>;
              assert.equal(typeof nv['expected'], 'number');
              assert.equal('version' in nv, false);
            }
            if ('TableVersion' in pre) {
              const tv = pre['TableVersion'] as Record<string, unknown>;
              assert.equal(typeof tv['expected'], 'number');
              assert.equal(typeof (tv['pk'] as Record<string, unknown>)['Text'], 'string');
            }
          }
          const reqHash = createHash('sha256').update(canon({ preconditions: cb.preconditions ?? [], ops: cb.ops })).digest('hex');
          const prev = seenCommits.get(cb.client_op_id);
          if (prev) {
            if (prev.hash !== reqHash) return new Response(JSON.stringify({ ok: false, code: 'E_CONFLICT', error: 'client_op_id hash mismatch' }), { status: 409 });
            return new Response(JSON.stringify({ head_seq: prev.seq, deduped: true }), { status: 200 });
          }
          const nextSeq = ++commitSeq;
          seenCommits.set(cb.client_op_id, { hash: reqHash, seq: nextSeq });
          return new Response(JSON.stringify({ head_seq: nextSeq, deduped: false }), { status: 200 });
        }
        if (p === '/stores/s1/api/v1/ops/op-sw-1') {
          return new Response(JSON.stringify({ record: { status: 'committed', seq: 51 } }), { status: 200 });
        }
        if (p === '/stores/s1/api/v1/ops/op-sw-unk') {
          return new Response(JSON.stringify({ ok: false, code: 'E_OP_UNKNOWN', record: { status: 'unknown' } }), { status: 409 });
        }
        if (p === '/stores/s1/api/v1/ops/op-sw-rej') {
          return new Response(JSON.stringify({ record: { status: 'rejected', code: 'E_POLICY', error: 'rejected' } }), { status: 200 });
        }
        if (p === '/stores/s1/api/v1/ops/op-sw-403') {
          return new Response(JSON.stringify({ ok: false, code: 'E_FORBIDDEN', error: 'forbidden' }), { status: 403 });
        }
        return new Response(JSON.stringify({ error: `unexpected path ${p}` }), { status: 404 });
      },
    }) as unknown as import('@imp/core/host/client').ImpClient;

    const prevDoc = (globalThis as Record<string, unknown>)['document'];
    (globalThis as Record<string, unknown>)['document'] = { querySelector: () => null };
    try {
      // 1. Empty stores: [] never activates Direct-Store mode -> falls back to legacy /api/channels
      const emptyClient = mkClient('empty');
      const legacyRes = await muteMod.swarmFetch(emptyClient, '/api/channels');
      const legacyJson = await legacyRes.json() as { legacy?: boolean };
      assert.equal(legacyJson.legacy, true);

      // 2. Direct-Store active: channels, feed (with replies_to + real seq, never epoch-ms), node body, waiting, brief, agents, roles/pools, /api/read
      const dsClient = mkClient('direct');
      const chRes = await muteMod.singleFlightGet(dsClient, '/api/channels');
      assert.equal(chRes.ok, true);
      assert.equal(((chRes.json as { channels: Array<{ id: string }> }).channels).some((c) => c.id === 'ops'), true);

      // Prefetch custom fetch forwarding still routes through Direct-Store!
      let pfInvoked = 0;
      const pfGet = await muteMod.singleFlightGet(dsClient, '/api/channels', {
        bypassCache: true,
        fetch: (u, init) => {
          pfInvoked += 1;
          return dsClient.fetch(u, init);
        },
      });
      assert.equal(pfGet.ok, true);
      assert.ok(pfInvoked > 0);

      const feedRes = await muteMod.singleFlightGet(dsClient, '/api/feed?channel=main&limit=50');
      assert.equal(feedRes.ok, true);
      const feedBody = feedRes.json as { posts: unknown[]; reply_summaries: Record<string, { count: number; replies: Array<{ id: string; seq: number }> }> };
      assert.equal(feedBody.posts.length, 1);
      assert.equal(feedBody.reply_summaries['msg-1']?.count, 1);
      assert.equal(feedBody.reply_summaries['msg-1']?.replies[0]?.seq, 15);

      const bodyRes = await muteMod.singleFlightGet(dsClient, '/api/nodes/msg-1/body');
      assert.equal((bodyRes.json as { text: string }).text, 'hello');

      const waitRes = await muteMod.singleFlightGet(dsClient, '/api/waiting');
      assert.equal((waitRes.json as { items: unknown[] }).items.length, 2);

      const briefRes = await muteMod.singleFlightGet(dsClient, '/api/brief');
      assert.equal((briefRes.json as { decide_count: number }).decide_count, 1);

      const req = outboxMod.createChannelHttpRequester({ client: dsClient });
      const createCh = await req('POST', '/api/channels', { name: 'design', description: 'Design', client_op_id: 'op-ch-1' });
      assert.equal(createCh.ok, true);
      assert.equal(createCh.seq, 51);

      // Monotonic read marker clamps max(existing=12, incoming=5) -> 12 with tagged SqlVal + TableVersion CAS
      const markRead = await req('POST', '/api/channels/main/read', { last_read_seq: 5, client_op_id: 'op-rm-1' });
      assert.equal(markRead.ok, true);
      const rmCommit = calls.find((c) => c.path === '/stores/s1/api/v1/commit' && (c.body as { client_op_id?: string }).client_op_id === 'op-rm-1');
      const rmOp = ((rmCommit?.body as { ops: Array<{ TablePut: { values: Record<string, unknown> } }> }).ops[0]!.TablePut);
      assert.deepEqual(rmOp.values['last_read_seq'], { Int: 12 });

      const delCh = await req('DELETE', '/api/channels/ops', { client_op_id: 'op-ch-del-1' });
      assert.equal(delCh.ok, true);

      // Nested reply keeps thread_id ('msg-1') distinct from reply_to ('reply-1') + retries dedupe!
      const r1 = await req('POST', '/api/reply', { node_id: 'reply-1', body: 'Ack', client_op_id: 'retry-sw-1' });
      const r2 = await req('POST', '/api/reply', { node_id: 'reply-1', body: 'Ack', client_op_id: 'retry-sw-1' });
      assert.equal(r1.ok, true);
      assert.equal(r2.ok, true);
      const replyCommits = calls.filter((c) => c.path === '/stores/s1/api/v1/commit' && (c.body as { client_op_id?: string }).client_op_id === 'retry-sw-1');
      assert.equal(replyCommits.length, 2);
      assert.equal(JSON.stringify((replyCommits[0]!.body as { ops: unknown }).ops), JSON.stringify((replyCommits[1]!.body as { ops: unknown }).ops));
      const replyPut = ((replyCommits[0]!.body as { ops: Array<{ PutNode: { body: Record<string, unknown> } }> }).ops[0]!.PutNode.body);
      assert.equal(replyPut['thread_id'], 'msg-1');
      assert.equal(replyPut['reply_to'], 'reply-1');

      const agApi = agentCrudMod.createHttpAgentsApi({ client: dsClient });
      const agList = await agApi.getAgentTypes();
      assert.equal(agList.ok, true);
      const pools = await agApi.getRolePools();
      assert.equal(pools.ok, true);
      const setPool = await agApi.setRolePoolModel('reviewer', 'gpt-5-mini');
      assert.equal(setPool.ok, true);
      const delAg = await agApi.deleteAgent('worker1', { force: true });
      assert.equal(delAg.ok, true);
      const delCommit = calls.findLast((c) => c.path === '/stores/s1/api/v1/commit');
      const delOps = (delCommit!.body as { ops: Array<Record<string, unknown>> }).ops;
      const approvalPut = delOps[0]!['PutNode'] as { body: Record<string, unknown> };
      assert.equal(approvalPut.body['op'], 'agent.delete');
      const expectedSha = createHash('sha256').update(canon({ id: 'worker1' })).digest('hex');
      assert.equal(approvalPut.body['params_sha256'], expectedSha);

      // /api/read translation preserves Snapshot envelope
      const readSnap = await muteMod.swarmJson<{ Snapshot: { results: unknown[] } }>(dsClient, '/api/read', {
        method: 'POST',
        body: JSON.stringify({ Snapshot: { reads: [{ Node: { id: 'task-1' } }] } }),
      });
      assert.equal(readSnap.Snapshot.results.length, 3);

      // GET /api/v1/ops/{id} unwraps { record }, handles 409 E_OP_UNKNOWN + rejected, and preserves 403
      const dsCfg = await directMod.resolveSwarmDirectStore(dsClient);
      assert.ok(dsCfg);
      const opOk = await directMod.probeSwarmDirectOp(dsClient, dsCfg!, 'op-sw-1');
      assert.equal(opOk.committed, true);
      assert.equal(opOk.headSeq, 51);
      const opUnk = await directMod.probeSwarmDirectOp(dsClient, dsCfg!, 'op-sw-unk');
      assert.equal(opUnk.status, 'unknown');
      assert.equal(opUnk.code, 'E_OP_UNKNOWN');
      const opRej = await directMod.probeSwarmDirectOp(dsClient, dsCfg!, 'op-sw-rej');
      assert.equal(opRej.status, 'rejected');
      assert.equal(opRej.committed, false);
      const op403 = await directMod.probeSwarmDirectOp(dsClient, dsCfg!, 'op-sw-403');
      assert.equal(op403.httpStatus, 403);

      // Fail-closed 404 on unsupported Direct-Store route & zero legacy monolith calls under Direct-Store
      const unsup = await muteMod.singleFlightGet(dsClient, '/api/unknown-route');
      assert.equal(unsup.status, 404);
      const directCalls = calls.slice(2); // skip initial emptyClient /config.json + /api/channels
      assert.equal(directCalls.some((c) => /^\/api\/(channels|feed|reply|waiting|brief|agents|roles|nodes|read|unknown-route)/.test(c.path)), false);

      // 401 / 403 / 409 handling
      const c401 = await muteMod.singleFlightGet(mkClient('err401'), '/api/channels');
      assert.equal(c401.status, 401);
      const c403 = await muteMod.singleFlightGet(mkClient('err403'), '/api/channels');
      assert.equal(c403.status, 403);
      const c409 = await outboxMod.createChannelHttpRequester({ client: mkClient('err409') })('POST', '/api/channels', { name: 'dup' });
      assert.equal(c409.ok, false);
      assert.equal(c409.status, 409);
    } finally {
      if (prevDoc === undefined) delete (globalThis as Record<string, unknown>)['document'];
      else (globalThis as Record<string, unknown>)['document'] = prevDoc;
    }
  });

  it('RC S8c EC1: scopes channel tagged_page (main vs channel:<id>, cursored wakes omission) and uses incoming_tree + bounded cycle-safe root walk for threads in a >1,200-msg store', async () => {
    const queries: Array<{ readonly path: string; readonly body: Record<string, unknown> }> = [];
    const nodes = new Map<string, Record<string, unknown>>([
      ['root-deep', { id: 'root-deep', owner: 'human:alice', tags: ['message', 'channel:ops'], body: { text: 'Deep root in 1500-msg store', channel: 'ops', created_at: 500 }, version: 1, updated_at: 500 }],
      ['rep-hop-1', { id: 'rep-hop-1', owner: 'human:alice', tags: ['message', 'channel:ops'], body: { text: 'Hop 1', channel: 'ops', created_at: 510 }, version: 1, updated_at: 510 }],
      ['rep-hop-2', { id: 'rep-hop-2', owner: 'human:alice', tags: ['message', 'channel:ops'], body: { text: 'Hop 2', channel: 'ops', created_at: 520 }, version: 1, updated_at: 520 }],
      ['cyc-a', { id: 'cyc-a', owner: 'human:alice', tags: ['message'], body: { text: 'Cycle A', created_at: 600 }, version: 1, updated_at: 600 }],
      ['cyc-b', { id: 'cyc-b', owner: 'human:alice', tags: ['message'], body: { text: 'Cycle B', created_at: 601 }, version: 1, updated_at: 601 }],
      ['del-root', { id: 'del-root', owner: 'human:alice', tags: ['message'], body: { text: 'Deleted' }, version: 2, updated_at: 700, deleted: true }],
    ]);
    const outEdges = new Map<string, Array<Record<string, unknown>>>([
      ['rep-hop-2', [{ src: 'rep-hop-2', dst: 'node:rep-hop-1', kind: 'replies_to', created_at: 520 }]],
      ['rep-hop-1', [{ src: 'rep-hop-1', dst: 'node:root-deep', kind: 'replies_to', created_at: 510 }]],
      ['cyc-a', [{ src: 'cyc-a', dst: 'node:cyc-b', kind: 'replies_to', created_at: 600 }]],
      ['cyc-b', [{ src: 'cyc-b', dst: 'node:cyc-a', kind: 'replies_to', created_at: 601 }]],
    ]);

    const dsClient = {
      baseUrl: '/stores/s1',
      instanceId: 's8c-ec1',
      directStore: { mode: 'direct' as const, storeBaseUrl: '/stores/s1', storeId: 's1', principal: 'human:alice' },
      resolveUrl: (p: string) => p,
      isPluginAssetUrl: () => false,
      openSse: () => ({ close: () => {}, addEventListener: () => {} }) as unknown as import('@imp/core/host/client').EventSourceLike,
      fetchBlobObjectUrl: async () => '',
      async json<T>(p: string, init?: RequestInit): Promise<T> {
        const r = await this.fetch(p, init);
        if (!r.ok) throw new Error(`HTTP ${r.status}`);
        return r.json() as Promise<T>;
      },
      async fetch(p: string, init?: RequestInit): Promise<Response> {
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : {};
        queries.push({ path: p, body });
        if (p.endsWith('/api/v1/read')) {
          const rd = body['read'] as Record<string, unknown>;
          if ('Node' in rd) {
            const id = (rd['Node'] as { id: string }).id;
            return new Response(JSON.stringify({ result: { Node: nodes.get(id) ?? null } }), { status: 200 });
          }
          if ('Edges' in rd) {
            const ed = rd['Edges'] as { src?: string | null; kind?: string | null };
            const list = (ed.src ? outEdges.get(ed.src) : []) ?? [];
            return new Response(JSON.stringify({ result: { Edges: ed.kind ? list.filter((e) => e['kind'] === ed.kind) : list } }), { status: 200 });
          }
          if ('TableQuery' in rd) {
            return new Response(JSON.stringify({ result: { TableRows: [{ columns: { id: { Text: 'rm:11:human:alice:main' }, principal: { Text: 'human:alice' }, scope_key: { Text: 'main' }, last_read_seq: { Int: 9 } }, version: 1 }] } }), { status: 200 });
          }
        }
        if (p.endsWith('/api/v1/query')) {
          const op = body['op'];
          const q = body['query'] as Record<string, unknown>;
          if (op === 'incoming_tree') {
            const rid = String(q['root_id'] ?? '');
            if (rid === 'root-deep') {
              return new Response(JSON.stringify({
                result: {
                  items: [
                    { edge: { src: 'rep-hop-1', dst: 'node:root-deep', kind: 'replies_to', created_at: 510 }, node: nodes.get('rep-hop-1') },
                    { edge: { src: 'rep-hop-2', dst: 'node:rep-hop-1', kind: 'replies_to', created_at: 520 }, node: nodes.get('rep-hop-2') },
                  ],
                  has_more: true,
                  next_before_ts: 510,
                  next_before_id: 'rep-hop-1',
                },
              }), { status: 200 });
            }
            return new Response(JSON.stringify({ result: { items: [], has_more: false } }), { status: 200 });
          }
          if (op === 'tagged_page') {
            if (q['tag'] === 'user_channel') {
              return new Response(JSON.stringify({
                result: {
                  items: [{ node: { id: 'channel:ops', owner: 'human:alice', tags: ['channel', 'user_channel', 'channel:ops'], body: { name: 'ops', label: 'ops' }, version: 1, updated_at: 10 }, out_edges: [] }],
                  exhausted: true,
                },
              }), { status: 200 });
            }
            if (q['tag'] === 'plugin_channel') {
              return new Response(JSON.stringify({
                result: {
                  items: [{ node: { id: 'channel:imp::flywheel', owner: 'agent:fw', tags: ['channel', 'plugin_channel', 'channel:imp::flywheel'], body: { label: 'flywheel' }, version: 1, updated_at: 10 }, out_edges: [] }],
                  exhausted: true,
                },
              }), { status: 200 });
            }
            if (q['tag'] === 'swarm_wake') {
              return new Response(JSON.stringify({
                result: {
                  items: [{ node: { id: 'wake-1', owner: 'agent:swarm', tags: ['swarm_wake'], body: { target: 'agent:lead' }, version: 1, updated_at: 100 }, out_edges: [] }],
                  exhausted: false,
                  next_before_ts: 100,
                  next_before_id: 'wake-1',
                },
              }), { status: 200 });
            }
            if (q['tag'] === 'message') {
              const reqTags = (q['require_tags'] as string[] | undefined) ?? [];
              if (reqTags.includes('channel:ops')) {
                return new Response(JSON.stringify({
                  result: {
                    items: [{
                      created_at: 500,
                      node: nodes.get('root-deep'),
                      out_edges: [],
                      incoming_summary: { count: 2, last_created_at: 520, last_id: 'rep-hop-2', owners: ['human:alice'] },
                    }],
                    exhausted: false,
                    next_before_ts: 550,
                    next_before_id: 'idx-cursor-550',
                  },
                }), { status: 200 });
              }
              return new Response(JSON.stringify({
                result: {
                  items: [
                    { created_at: 200, node: { id: 'm-main-tag', owner: 'human:alice', tags: ['message', 'channel:main'], body: { text: 'Main tagged', created_at: 200 }, version: 1, updated_at: 200 }, out_edges: [] },
                    { created_at: 100, node: { id: 'm-untagged', owner: 'human:alice', tags: ['message'], body: { text: 'Main untagged', created_at: 100 }, version: 1, updated_at: 100 }, out_edges: [] },
                  ],
                  exhausted: true,
                },
              }), { status: 200 });
            }
          }
        }
        return new Response(JSON.stringify({ error: `unexpected ${p}` }), { status: 404 });
      },
    } as unknown as import('@imp/core/host/client').ImpClient;

    // 1. Thread open by canonical root: strictly root + incoming_tree (limit=75), 0 message/branch/swarm_wake/read_markers scans.
    queries.length = 0;
    const thRes = await directMod.swarmDirectFetch(dsClient, '/api/feed?thread_root_id=root-deep&limit=75');
    assert.equal(thRes?.status, 200);
    const thJson = await thRes!.json() as { thread_root_id: string; channel: string; root: { id: string }; replies: Array<{ id: string }>; has_more: boolean; next_cursor: { before_ts: number; before_id: string } | null };
    assert.equal(thJson.thread_root_id, 'root-deep');
    assert.equal(thJson.channel, 'ops');
    assert.equal(thJson.root.id, 'root-deep');
    assert.deepEqual(thJson.replies.map((r) => r.id), ['rep-hop-1', 'rep-hop-2']);
    assert.equal(thJson.has_more, true);
    assert.deepEqual(thJson.next_cursor, { before_ts: 510, before_id: 'rep-hop-1' });
    assert.equal(queries.some((q) => q.body['op'] === 'tagged_page'), false, 'thread open must run 0 tagged_page scans (message/branch/swarm_wake)');
    assert.equal(queries.some((q) => 'TableQuery' in ((q.body['read'] as Record<string, unknown>) ?? {})), false, 'thread open omits ui_read_markers');
    const treeCall = queries.find((q) => q.body['op'] === 'incoming_tree');
    assert.deepEqual(treeCall?.body, {
      op: 'incoming_tree',
      query: {
        root_id: 'root-deep',
        edge_kinds: ['replies_to'],
        exclusion: { exclude_tags: ['superseded'] },
        limit: 75,
      },
    });

    // 2. Reply-ID thread_root_id follows replies_to edges (2 hops) to canonical root-deep for alias:th:.
    queries.length = 0;
    const repRes = await directMod.swarmDirectFetch(dsClient, '/api/feed?thread_root_id=rep-hop-2&limit=75');
    assert.equal(repRes?.status, 200);
    const repJson = await repRes!.json() as { thread_root_id: string; root: { id: string }; replies: Array<{ id: string }> };
    assert.equal(repJson.thread_root_id, 'root-deep');
    assert.equal(repJson.root.id, 'root-deep');
    assert.equal(repJson.replies.length, 2);
    const repTreeCalls = queries.filter((q) => q.body['op'] === 'incoming_tree');
    assert.equal(repTreeCalls.length, 1);
    assert.equal((repTreeCalls[0]!.body['query'] as Record<string, unknown>)['root_id'], 'root-deep');

    // 3. Cycle-safe reply walk terminates cleanly without looping.
    queries.length = 0;
    const cycRes = await directMod.swarmDirectFetch(dsClient, '/api/feed?thread_root_id=cyc-a&limit=75');
    assert.equal(cycRes?.status, 200);
    assert.ok(queries.length <= 6, `cycle walk must stay bounded, ran ${queries.length} calls`);

    // 4. Missing & deleted thread roots return clean 404 with 0 incoming_tree calls.
    queries.length = 0;
    const missRes = await directMod.swarmDirectFetch(dsClient, '/api/feed?thread_root_id=no-such-node&limit=75');
    assert.equal(missRes?.status, 404);
    const delRes = await directMod.swarmDirectFetch(dsClient, '/api/feed?thread_root_id=del-root&limit=75');
    assert.equal(delRes?.status, 404);
    assert.equal(queries.some((q) => q.body['op'] === 'incoming_tree'), false);

    // 5. Channel main excludes other channel:* tags, keeps channel:main + untagged, sends exclude_out_edge_kinds + incoming_summary, and bounds swarm_wake to 1 page <= 100 on head.
    queries.length = 0;
    const mainRes = await directMod.swarmDirectFetch(dsClient, '/api/feed?channel=main&limit=50');
    assert.equal(mainRes?.status, 200);
    const mainJson = await mainRes!.json() as { posts: Array<{ id: string }>; queued_wakes: unknown[]; read_markers: Record<string, number> };
    assert.deepEqual(mainJson.posts.map((p) => p.id), ['m-main-tag', 'm-untagged']);
    assert.equal(mainJson.queued_wakes.length, 1);
    assert.equal(mainJson.read_markers['main'], 9);
    const mainMsgQ = queries.find((q) => q.body['op'] === 'tagged_page' && (q.body['query'] as Record<string, unknown>)['tag'] === 'message')?.body['query'] as Record<string, unknown>;
    assert.ok(mainMsgQ);
    assert.equal('require_tags' in mainMsgQ, false, 'main must keep untagged messages');
    const exTags = ((mainMsgQ['exclusion'] as { exclude_tags: string[] }).exclude_tags);
    assert.ok(exTags.includes('channel:ops') && exTags.includes('channel:imp::flywheel') && exTags.includes('superseded'));
    assert.deepEqual(mainMsgQ['exclude_out_edge_kinds'], ['replies_to', 'forked_from']);
    assert.ok(mainMsgQ['incoming_summary']);
    const wakeCalls = queries.filter((q) => q.body['op'] === 'tagged_page' && (q.body['query'] as Record<string, unknown>)['tag'] === 'swarm_wake');
    assert.equal(wakeCalls.length, 1, 'swarm_wake bounded to 1 page even when exhausted=false');
    assert.ok(Number((wakeCalls[0]!.body['query'] as Record<string, unknown>)['limit']) <= 100);

    // 6. Non-main channel scopes require_tags: ['channel:ops'], maps incoming_summary -> reply_summaries; cursored page omits swarm_wake & ui_read_markers.
    queries.length = 0;
    const opsRes = await directMod.swarmDirectFetch(dsClient, '/api/feed?channel=ops&limit=25&before_ts=600&before_id=m-z');
    assert.equal(opsRes?.status, 200);
    const opsJson = await opsRes!.json() as {
      posts: Array<{ id: string }>;
      has_more: boolean;
      next_cursor: { before_ts: number; before_id: string } | null;
      reply_summaries: Record<string, { count: number; last_reply_at: number; last_reply_id: string; authors: string[] }>;
    };
    assert.deepEqual(opsJson.posts.map((p) => p.id), ['root-deep']);
    assert.equal(opsJson.has_more, true);
    assert.deepEqual(opsJson.next_cursor, { before_ts: 550, before_id: 'idx-cursor-550' }, 'prefers server next_before_ts/id when filtered.length <= limit');
    assert.deepEqual(opsJson.reply_summaries['root-deep'], {
      count: 2, last_reply_at: 520, latest_at: 520, last_reply_id: 'rep-hop-2', authors: ['human:alice'],
    });
    const opsMsgQ = queries.find((q) => q.body['op'] === 'tagged_page' && (q.body['query'] as Record<string, unknown>)['tag'] === 'message')?.body['query'] as Record<string, unknown>;
    assert.deepEqual(opsMsgQ['require_tags'], ['channel:ops']);
    assert.equal(opsMsgQ['before_ts'], 600);
    assert.equal(opsMsgQ['before_id'], 'm-z');
    assert.equal(queries.some((q) => q.body['op'] === 'tagged_page' && (q.body['query'] as Record<string, unknown>)['tag'] === 'swarm_wake'), false, 'cursored channel page omits swarm_wake');
    assert.equal(queries.some((q) => 'TableQuery' in ((q.body['read'] as Record<string, unknown>) ?? {})), false, 'cursored channel page omits ui_read_markers');

    // 7. Fractional limit is truncated before incoming_tree, and filtered.length > limit falls back to last post cursor.
    queries.length = 0;
    const fracRes = await directMod.swarmDirectFetch(dsClient, '/api/feed?thread_root_id=root-deep&limit=12.9');
    assert.equal(fracRes?.status, 200);
    const fracTreeQ = queries.find((q) => q.body['op'] === 'incoming_tree')?.body['query'] as Record<string, unknown>;
    assert.equal(fracTreeQ['limit'], 12, 'fractional limit must be truncated');
    const mainOver = await directMod.swarmDirectFetch(dsClient, '/api/feed?channel=main&limit=1');
    const mainOverJson = await mainOver!.json() as { next_cursor: { before_ts: number; before_id: string } | null };
    assert.deepEqual(mainOverJson.next_cursor, { before_ts: 200, before_id: 'm-main-tag' });
  });

  it('RC S8c EC2: emits deterministic composite weak ETags + sync headers and null-body 304 on /api/feed, /api/brief & /api/roles/pools, failing closed on missing/no-store/mismatched headers', async () => {
    let page2Etag = 'W/"q:uid-1:vs:2:0:p2a"';
    let page2Mode: 'ok' | 'missing_etag' | 'no_store' | 'bad_epoch' | 'bad_uid' | 'bad_sv' = 'ok';
    let rmFailWithEtag = false;
    let briefOverlay: Record<string, unknown> | null = null;
    const mkHdrs = (etag: string | null, opts: { cc?: string; ep?: string; uid?: string; sv?: string; seq?: string } = {}): Record<string, string> => ({
      'content-type': 'application/json',
      'cache-control': opts.cc ?? 'private, no-cache',
      'x-imp-rev-epoch': opts.ep ?? 'ep-1',
      'x-imp-store-uid': opts.uid ?? 'uid-1',
      'x-imp-store-schema-version': opts.sv ?? '7',
      'x-imp-store-seq': opts.seq ?? '29',
      ...(etag ? { etag } : {}),
    });

    const dsClient = {
      baseUrl: '/stores/s1',
      instanceId: 's8c-ec2',
      directStore: { mode: 'direct' as const, storeBaseUrl: '/stores/s1', storeId: 's1', principal: 'human:alice' },
      resolveUrl: (p: string) => p,
      isPluginAssetUrl: () => false,
      openSse: () => ({ close: () => {}, addEventListener: () => {} }) as unknown as import('@imp/core/host/client').EventSourceLike,
      fetchBlobObjectUrl: async () => '',
      async json<T>(p: string, init?: RequestInit): Promise<T> {
        const r = await this.fetch(p, init);
        if (!r.ok) throw new Error(`HTTP ${r.status}`);
        return r.json() as Promise<T>;
      },
      async fetch(p: string, init?: RequestInit): Promise<Response> {
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : {};
        if (p.endsWith('/api/v1/read')) {
          const rd = body['read'] as Record<string, unknown>;
          if ('Node' in rd) {
            const id = (rd['Node'] as { id: string }).id;
            const node = id === 'th-1'
              ? { id: 'th-1', owner: 'human:alice', tags: ['message', 'channel:ops'], body: { text: 'Root', channel: 'ops', created_at: 100 }, version: 1, updated_at: 100 }
              : (id === 'state:human:alice:swarm.brief.default' ? briefOverlay : null);
            return new Response(JSON.stringify({ result: { Node: node } }), { status: 200, headers: mkHdrs(`W/"r:${id}:1"`, { seq: '31' }) });
          }
          if ('Edges' in rd) {
            return new Response(JSON.stringify({ result: { Edges: [] } }), { status: 200, headers: mkHdrs('W/"e:th-1:1"', { seq: '30' }) });
          }
          if ('TableQuery' in rd) {
            if (rmFailWithEtag) return new Response(JSON.stringify({ error: 'boom' }), { status: 500, headers: mkHdrs('W/"rm:err"', { seq: '28' }) });
            return new Response(JSON.stringify({ result: { TableRows: [] } }), { status: 200, headers: mkHdrs('W/"rm:1"', { seq: '28' }) });
          }
        }
        if (p.endsWith('/api/v1/query')) {
          const q = body['query'] as Record<string, unknown>;
          if (body['op'] === 'incoming_tree') {
            return new Response(JSON.stringify({ result: { items: [], has_more: false } }), { status: 200, headers: mkHdrs('W/"tree:th-1:1"', { seq: '35' }) });
          }
          if (q['tag'] === 'task') {
            // 2-page multi-page query to verify every page's ETag is hashed and fail-closed checks apply to page 2.
            if (!q['before_ts']) {
              const items = Array.from({ length: 200 }, (_, i) => ({
                node: { id: `tk-${i}`, owner: 'agent:t', tags: ['task', 'waiting:human:alice'], body: { title: `T${i}`, status: 'in_review' }, version: 1, updated_at: 2000 - i },
                out_edges: [],
              }));
              return new Response(JSON.stringify({ result: { items, exhausted: false, next_before_ts: 1800, next_before_id: 'tk-199' } }), { status: 200, headers: mkHdrs('W/"q:uid-1:vs:1:0:p1"', { seq: '40' }) });
            }
            const p2Hdrs = page2Mode === 'missing_etag' ? mkHdrs(null)
              : page2Mode === 'no_store' ? mkHdrs(page2Etag, { cc: 'private, no-store' })
              : page2Mode === 'bad_epoch' ? mkHdrs(page2Etag, { ep: 'ep-2' })
              : page2Mode === 'bad_uid' ? mkHdrs(page2Etag, { uid: 'uid-2' })
              : page2Mode === 'bad_sv' ? mkHdrs(page2Etag, { sv: '8' })
              : mkHdrs(page2Etag, { seq: '44' });
            return new Response(JSON.stringify({ result: { items: [], exhausted: true } }), { status: 200, headers: p2Hdrs });
          }
          if (q['tag'] === 'role_pool') {
            return new Response(JSON.stringify({ result: { items: [{ node: { id: 'pool:rev', owner: 'agent:s', tags: ['role_pool'], body: { role: 'reviewer' }, version: 1, updated_at: 10 }, out_edges: [] }], exhausted: true } }), { status: 200, headers: mkHdrs('W/"q:pool:1"', { seq: '33' }) });
          }
          return new Response(JSON.stringify({ result: { items: [], exhausted: true } }), { status: 200, headers: mkHdrs(`W/"q:${String(q['tag'])}:1"`, { seq: '29' }) });
        }
        return new Response(JSON.stringify({ error: `unexpected ${p}` }), { status: 404 });
      },
    } as unknown as import('@imp/core/host/client').ImpClient;

    // 1. Thread /api/feed, channel /api/feed, /api/brief, and /api/roles/pools all emit composite weak ETag + sync headers + null-body 304.
    for (const [route, expectedSeq] of [
      ['/api/feed?thread_root_id=th-1&limit=75', '35'],
      ['/api/feed?channel=ops&limit=50', '29'],
      ['/api/brief', '44'],
      ['/api/roles/pools', '33'],
    ] as const) {
      const r1 = await directMod.swarmDirectFetch(dsClient, route);
      assert.equal(r1?.status, 200, route);
      const etag = r1!.headers.get('etag');
      assert.ok(etag && etag.startsWith('W/"sw:'), `${route} composite weak ETag: ${etag}`);
      assert.equal(r1!.headers.get('cache-control'), 'private, no-cache');
      assert.equal(r1!.headers.get('x-imp-rev-epoch'), 'ep-1');
      assert.equal(r1!.headers.get('x-imp-store-uid'), 'uid-1');
      assert.equal(r1!.headers.get('x-imp-store-schema-version'), '7');
      assert.equal(r1!.headers.get('x-imp-store-seq'), expectedSeq);

      // Comma-separated If-None-Match with W/ and strong equivalent returns null-body 304 (never throws TypeError).
      const r304 = await directMod.swarmDirectFetch(dsClient, route, { headers: { 'If-None-Match': `W/"other", ${etag}` } });
      assert.equal(r304?.status, 304, `${route} 304`);
      assert.equal(r304?.body, null);
      assert.equal(await r304!.text(), '');
      assert.equal(r304!.headers.get('etag'), etag);
      assert.equal(r304!.headers.get('x-imp-store-seq'), expectedSeq);

      const rStrong304 = await directMod.swarmDirectFetch(dsClient, route, { headers: { 'If-None-Match': etag.slice(2) } });
      assert.equal(rStrong304?.status, 304);
      assert.equal(rStrong304?.body, null);

      const rStar = await directMod.swarmDirectFetch(dsClient, route, { headers: { 'If-None-Match': '*' } });
      assert.equal(rStar?.status, 200, `${route} wildcard * must not return 304`);
    }

    // 2. Multi-page ETag change on page 2 changes composite ETag.
    const brief1 = await directMod.swarmDirectFetch(dsClient, '/api/brief');
    const etag1 = brief1!.headers.get('etag')!;
    page2Etag = 'W/"q:uid-1:vs:3:0:p2b"';
    const brief2 = await directMod.swarmDirectFetch(dsClient, '/api/brief', { headers: { 'If-None-Match': etag1 } });
    assert.equal(brief2?.status, 200);
    assert.notEqual(brief2!.headers.get('etag'), etag1);

    // 3. Fail-closed on missing ETag, no-store, or mismatched rev_epoch/store_uid/schema_version (never 304).
    for (const mode of ['missing_etag', 'no_store', 'bad_epoch', 'bad_uid', 'bad_sv'] as const) {
      page2Mode = mode;
      const r = await directMod.swarmDirectFetch(dsClient, '/api/brief', { headers: { 'If-None-Match': etag1 } });
      assert.equal(r?.status, 200, `fail-closed ${mode} must return 200`);
      assert.equal(r!.headers.get('etag'), null, `fail-closed ${mode} must omit ETag`);
      if (mode === 'no_store') assert.equal(r!.headers.get('cache-control'), 'no-store');
    }
    page2Mode = 'ok';

    // 4. Non-OK ui_read_markers response carrying an ETag fails closed to null composite ETag.
    rmFailWithEtag = true;
    const opsRmErr = await directMod.swarmDirectFetch(dsClient, '/api/feed?channel=ops&limit=50');
    assert.equal(opsRmErr?.status, 200);
    assert.equal(opsRmErr!.headers.get('etag'), null, 'non-OK sub-response must fail closed even with an ETag header');
    rmFailWithEtag = false;

    // 5. /api/brief composite ETag includes active snoozes and populates next_expiry_ms (expiry breaks 304 with no store write).
    const origNow = Date.now;
    let fakeNow = 1_000_000;
    Date.now = () => fakeNow;
    try {
      briefOverlay = {
        id: 'state:human:alice:swarm.brief.default',
        owner: 'human:alice',
        tags: ['state'],
        body: { snoozed: { 'tk-0': { until_ms: 1_005_000 }, 'tk-1': { until_ms: 1_020_000 } } },
        version: 1,
        updated_at: 999_000,
      };
      const bSnz1 = await directMod.swarmDirectFetch(dsClient, '/api/brief');
      const bSnz1Etag = bSnz1!.headers.get('etag')!;
      const bSnz1Json = await bSnz1!.json() as { decide_count: number; next_expiry_ms: number | null };
      assert.equal(bSnz1Json.decide_count, 198);
      assert.equal(bSnz1Json.next_expiry_ms, 1_005_000);
      fakeNow = 1_004_999;
      assert.equal((await directMod.swarmDirectFetch(dsClient, '/api/brief', { headers: { 'If-None-Match': bSnz1Etag } }))?.status, 304);
      fakeNow = 1_005_000;
      const bSnz2 = await directMod.swarmDirectFetch(dsClient, '/api/brief', { headers: { 'If-None-Match': bSnz1Etag } });
      assert.equal(bSnz2?.status, 200, 'expired snooze must return 200 without intervening store writes');
      assert.notEqual(bSnz2!.headers.get('etag'), bSnz1Etag);
      const bSnz2Json = await bSnz2!.json() as { decide_count: number; next_expiry_ms: number | null };
      assert.equal(bSnz2Json.decide_count, 199);
      assert.equal(bSnz2Json.next_expiry_ms, 1_020_000);
    } finally {
      Date.now = origNow;
    }
  });

  it('RC S8c EC3: seeded ReadCache incoming_tree serves warm thread tap with 0 network requests, 0 duplicate feed:th: storage, alias:th: support, and conditional 304 revalidation when stale', async () => {
    const oc = await import('../../../workbench/ui/offline_cache.ts');
    const idbMod = await import('../../../../ui/core/idb.ts');
    const histCacheMod = await import('../history_cache.ts');
    const histMod = await import('../history.ts');
    const clientMod = await import('../../../../ui/core/host/client.ts');

    // Minimal in-memory IDB factory matching m1_2_client_cache.test.ts.
    const dbs = new Map<string, Map<string, Map<string, unknown>>>();
    const mkReq = <T,>(fn: () => T) => {
      const req: Record<string, unknown> = { result: undefined, error: null, onsuccess: null, onerror: null, onupgradeneeded: null };
      queueMicrotask(() => {
        try {
          req['result'] = fn();
          if (typeof req['onsuccess'] === 'function') (req['onsuccess'] as () => void)();
        } catch (err) {
          req['error'] = err;
          if (typeof req['onerror'] === 'function') (req['onerror'] as () => void)();
        }
      });
      return req;
    };
    const idbFactory = {
      open(name: string) {
        const req: Record<string, unknown> = { result: undefined, error: null, onsuccess: null, onerror: null, onupgradeneeded: null };
        queueMicrotask(() => {
          let stores = dbs.get(name);
          const fresh = !stores;
          if (!stores) { stores = new Map(); dbs.set(name, stores); }
          const st = stores;
          const db = {
            name,
            objectStoreNames: { contains: (s: string) => st.has(s) },
            createObjectStore: (s: string) => { if (!st.has(s)) st.set(s, new Map()); return { createIndex: () => {} }; },
            close: () => {},
            transaction(names: string | string[]) {
              const list = Array.isArray(names) ? names : [names];
              const tx: Record<string, unknown> = {
                oncomplete: null, onerror: null, onabort: null,
                objectStore(s: string) {
                  if (!st.has(s)) st.set(s, new Map());
                  const m = st.get(s)!;
                  return {
                    get: (k: string) => mkReq(() => m.get(k)),
                    put: (v: Record<string, unknown>, k?: string) => mkReq(() => { const key = String(k ?? v['key'] ?? v['id'] ?? v['clientOpId'] ?? ''); m.set(key, structuredClone(v)); return key; }),
                    delete: (k: string) => mkReq(() => { m.delete(String(k)); }),
                    clear: () => mkReq(() => { m.clear(); }),
                    getAll: () => mkReq(() => [...m.values()].map((v) => structuredClone(v))),
                    getAllKeys: () => mkReq(() => [...m.keys()]),
                  };
                },
              };
              for (const n of list) if (!st.has(n)) st.set(n, new Map());
              queueMicrotask(() => { if (typeof tx['oncomplete'] === 'function') (tx['oncomplete'] as () => void)(); });
              return tx;
            },
          };
          req['result'] = db;
          if (fresh && typeof req['onupgradeneeded'] === 'function') (req['onupgradeneeded'] as (e: unknown) => void)({ target: req });
          if (typeof req['onsuccess'] === 'function') (req['onsuccess'] as () => void)();
        });
        return req;
      },
      deleteDatabase: (name: string) => mkReq(() => { dbs.delete(name); }),
    } as unknown as IDBFactory;

    const uid = '01960000-0000-7000-8000-00000000c8c3';
    const vs = '1122334455667788';
    const revEpoch = 'ep-s8c';
    const mkEtag = (dom: string, rev: number, tag: string) => `W/"${dom}:${uid.slice(0, 12)}:${vs}:${rev}:1:${tag.padEnd(16, '0').slice(0, 16)}"`;
    const etTree = mkEtag('query', 42, 'tree1');
    const etRoot = mkEtag('read', 42, 'root1');
    const etEdge = mkEtag('read', 42, 'edge1');
    const etRepNode = mkEtag('read', 42, 'rep1');
    const etRepEdge = mkEtag('read', 42, 'repedge1');

    let transportCalls = 0;
    const seenTreeInm: Array<string | null> = [];
    let rcOnline = true;
    let apiOnline = true;
    let authBlocked = false;
    const v1Hdrs = (etag: string, seq = 42) => ({
      'content-type': 'application/json; charset=utf-8',
      'cache-control': 'private, no-cache',
      etag,
      'x-imp-rev-epoch': revEpoch,
      'x-imp-store-uid': uid,
      'x-imp-store-schema-version': '6',
      'x-imp-store-seq': String(seq),
    });

    const ac = new AbortController();
    const storage = idbMod.createIdbStorage({ instanceId: 's8c-ec3', principalHash: 'ph-alice', storeId: 's1', indexedDB: idbFactory });
    const l2 = oc.createOfflineCache({ idb: storage, isOnline: () => rcOnline });
    const serveTransport = async (url: string, init?: RequestInit): Promise<Response> => {
      transportCalls += 1;
      const body = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : {};
      const inm = new Headers(init?.headers).get('if-none-match');
      if (url.endsWith('/api/v1/read')) {
        const rd = body['read'] as Record<string, unknown>;
        if ('Node' in rd) {
          const id = (rd['Node'] as { id: string }).id;
          if (id === 'th-seeded') {
            if (inm === etRoot) return new Response(null, { status: 304, headers: v1Hdrs(etRoot, 44) });
            return new Response(JSON.stringify({ result: { Node: { id: 'th-seeded', owner: 'human:alice', tags: ['message', 'channel:main'], body: { text: 'Seeded root', channel: 'main', created_at: 1000 }, version: 1, updated_at: 1000 } } }), { status: 200, headers: v1Hdrs(etRoot) });
          }
          if (id === 'rep-seeded') {
            if (inm === etRepNode) return new Response(null, { status: 304, headers: v1Hdrs(etRepNode, 44) });
            return new Response(JSON.stringify({ result: { Node: { id: 'rep-seeded', owner: 'human:alice', tags: ['message', 'channel:main'], body: { text: 'Seeded reply', channel: 'main', created_at: 1100 }, version: 1, updated_at: 1100 } } }), { status: 200, headers: v1Hdrs(etRepNode) });
          }
          if (id === 'th-never-cached' || id === 'th-race') {
            return new Response(JSON.stringify({ result: { Node: { id, owner: 'human:alice', tags: ['message', 'channel:main'], body: { text: `Live ${id}`, channel: 'main', created_at: 1500 }, version: 1, updated_at: 1500 } } }), { status: 200, headers: v1Hdrs(mkEtag('read', 42, id)) });
          }
        }
        if ('Edges' in rd) {
          const ed = rd['Edges'] as { src?: string | null };
          if (ed.src === 'rep-seeded') {
            if (inm === etRepEdge) return new Response(null, { status: 304, headers: v1Hdrs(etRepEdge, 44) });
            return new Response(JSON.stringify({ result: { Edges: [{ src: 'rep-seeded', dst: 'node:th-seeded', kind: 'replies_to', created_at: 1100 }] } }), { status: 200, headers: v1Hdrs(etRepEdge) });
          }
          if (inm === etEdge) return new Response(null, { status: 304, headers: v1Hdrs(etEdge, 44) });
          return new Response(JSON.stringify({ result: { Edges: [] } }), { status: 200, headers: v1Hdrs(etEdge) });
        }
      }
      if (url.endsWith('/api/v1/query') && body['op'] === 'incoming_tree') {
        const rid = (body['query'] as { root_id?: string })?.root_id;
        if (rid === 'th-never-cached' || rid === 'th-race') {
          return new Response(JSON.stringify({ result: { items: [], has_more: false } }), { status: 200, headers: v1Hdrs(mkEtag('query', 42, `t-${rid}`)) });
        }
        seenTreeInm.push(inm);
        if (inm === etTree) return new Response(null, { status: 304, headers: v1Hdrs(etTree, 44) });
        return new Response(JSON.stringify({
          result: {
            items: [{
              edge: { src: 'rep-seeded', dst: 'node:th-seeded', kind: 'replies_to', created_at: 1100 },
              node: { id: 'rep-seeded', owner: 'human:alice', tags: ['message', 'channel:main'], body: { text: 'Seeded reply', channel: 'main', created_at: 1100 }, version: 1, updated_at: 1100 },
            }],
            has_more: false,
          },
        }), { status: 200, headers: v1Hdrs(etTree, 44) });
      }
      throw new Error(`unexpected ${url}`);
    };
    const rc = oc.createReadCache({
      l2,
      defaultStoreId: 's1',
      storeBases: { s1: '/stores/s1' },
      isOnline: () => rcOnline,
      scheduleIdle: (cb) => { const t = setTimeout(cb, 0); return () => clearTimeout(t); },
      transport: serveTransport,
    });

    await rc.applyStoreEvents({
      store_uid: uid, schema_version: 6, rev_epoch: revEpoch, acl_epoch: 1,
      head_seq: 42, has_more: false, resync_required: false, events: [],
    }, { storeId: 's1' });

    // Seed incoming_tree + canonical root Node & Edges together via RC S9c seedIncomingTrees
    // (0 manual Node/Edges pre-warming calls).
    const seededRootNode = {
      id: 'th-seeded',
      owner: 'human:alice',
      tags: ['message', 'channel:main'],
      body: { text: 'Seeded root', channel: 'main', created_at: 1000 },
      version: 1,
      updated_at: 1000,
    };
    const seedOut = await rc.seedIncomingTrees({
      store_uid: uid, schema_version: 6, rev_epoch: revEpoch, acl_epoch: 1, head_seq: 42,
      trees: [{
        root_id: 'th-seeded',
        result: {
          items: [{
            edge: { src: 'rep-seeded', dst: 'node:th-seeded', kind: 'replies_to', created_at: 1100 },
            node: { id: 'rep-seeded', owner: 'human:alice', tags: ['message', 'channel:main'], body: { text: 'Seeded reply', channel: 'main', created_at: 1100 }, version: 1, updated_at: 1100 },
          }],
          has_more: false,
        },
        etag: etTree,
        body_truncated: false,
      }],
      missing: [], has_more: false, truncated: false, remaining_root_ids: [],
    }, {
      root_ids: ['th-seeded'], edge_kinds: ['replies_to'], exclusion: { exclude_tags: ['superseded'] }, limit: 75,
    }, {
      storeId: 's1',
      roots: [{ node: seededRootNode, emptyEdgeKinds: ['replies_to'] }],
      rootFence: { store_uid: uid, schema_version: 6, rev_epoch: revEpoch, viewer_scope: vs, acl_epoch: 1, asOfSeq: 42 },
    });
    assert.equal(seedOut.seeded, 1);
    assert.equal(seedOut.rootsSeeded, 2);
    assert.equal(seedOut.rejected, false);
    assert.equal(transportCalls, 0, 'no manual Node/Edges pre-warm calls needed');

    const seenRcCalls: Array<{ url: string; cache: RequestCache | undefined }> = [];
    const spyRequest = (u: string, i?: RequestInit): Promise<Response> => {
      seenRcCalls.push({ url: u, cache: i?.cache });
      return rc.request(u, i);
    };
    const spyRc = Object.freeze({ ...rc, request: spyRequest });
    const rawClient = clientMod.createImpClient({ baseUrl: '/stores/s1', fetch: spyRequest as typeof fetch });
    const baseClient = {
      ...rawClient,
      directStore: { mode: 'direct' as const, storeBaseUrl: '/stores/s1', storeId: 's1', principal: 'human:alice' },
    } as unknown as import('@imp/core/host/client').ImpClient;
    assert.equal(oc.wrapImpClientWithReadCache(baseClient, rc).fetch, rc.request);
    const wrapped = oc.wrapImpClientWithReadCache(baseClient, spyRc);
    const pendingOutboxNode: import('@imp/core/state').NodeRecord = {
      id: 'msg-pending-outbox',
      owner: 'human:alice',
      tags: ['message', 'channel:main'],
      body: { text: 'Queued outbox reply', thread_id: 'th-seeded', channel: 'main', created_at: 1200 },
      version: 0,
      updated_at: 1200,
    };
    const liveNodes: import('@imp/core/state').NodeRecord[] = [];
    const api = histCacheMod.createHttpHistoryApi({ client: wrapped, cache: l2, getReadCache: () => spyRc, isOnline: () => apiOnline });
    const mkPager = () => histMod.createHistoryPager({
      api, cache: l2, getReadCache: () => spyRc,
      isOnline: () => apiOnline, isAuthBlocked: () => authBlocked,
      getKnownNodes: () => liveNodes, pageSize: 75, signal: ac.signal,
    });
    const pager = mkPager();

    // 1. Warm seeded thread tap -> 0 outbound transport calls, 0 duplicate feed:th: storage.
    pager.setScope({ kind: 'thread', threadRootId: 'th-seeded', storeId: 's1' });
    await pager.loadMore();
    await rc.flushIdle();
    assert.equal(transportCalls, 0, 'warm seeded thread tap must issue 0 outbound transport calls');
    assert.deepEqual(pager.state.peek().nodes.map((n) => n.id).sort(), ['rep-seeded', 'th-seeded']);
    const pageKeys = [...(dbs.get(storage.dbName)?.get('pages')?.keys() ?? [])];
    assert.equal(pageKeys.some((k) => k.startsWith('rc:v1:post:query:')), true, 'ReadCache owns canonical incoming_tree under rc:v1:post:');
    assert.equal(pageKeys.includes('feed:th:th-seeded:l75:chead'), false, 'must not duplicate full thread payload into feed:th:');

    // 2. Reply-ID deep-link: cold-200 walk hops retain fallback feed:th: + write alias:th:rep-seeded;
    //    subsequent full ReadCache hit (even via composite 304) prunes feed:th: with 0 transport calls.
    const pAlias = mkPager();
    pAlias.setScope({ kind: 'thread', threadRootId: 'rep-seeded', storeId: 's1' });
    await pAlias.loadMore();
    await rc.flushIdle();
    assert.equal(pAlias.state.peek().rootId, 'th-seeded');
    const keysAfterColdAlias = [...(dbs.get(storage.dbName)?.get('pages')?.keys() ?? [])];
    assert.equal(keysAfterColdAlias.includes('alias:th:rep-seeded'), true);
    assert.equal(keysAfterColdAlias.includes('feed:th:th-seeded:l75:chead'), true, 'cold-200 walk hops without x-imp-read-cache retain fallback feed:th:');
    transportCalls = 0;
    await pAlias.revalidate({ force: false, fromDomainRev: true });
    await rc.flushIdle();
    assert.equal(transportCalls, 0);
    const keysAfterWarmAlias = [...(dbs.get(storage.dbName)?.get('pages')?.keys() ?? [])];
    assert.equal(keysAfterWarmAlias.includes('alias:th:rep-seeded'), true);
    assert.equal(keysAfterWarmAlias.includes('feed:th:th-seeded:l75:chead'), false, 'full ReadCache hit prunes fallback feed:th: duplicate');

    // 3. Offline tap (cacheOnly: true, reachable server simulating forcedOffline):
    //    warm thread resolves via ReadCache with cache: 'only-if-cached' and 0 transport calls;
    //    uncached thread returns offlineUncached with 0 transport calls (never hits send()).
    rcOnline = false;
    apiOnline = false;
    transportCalls = 0;
    seenRcCalls.length = 0;
    const pOff = mkPager();
    pOff.setScope({ kind: 'thread', threadRootId: 'th-seeded', storeId: 's1' });
    await pOff.loadMore({ cacheOnly: true });
    assert.equal(transportCalls, 0);
    assert.equal(seenRcCalls.length, 3);
    assert.ok(seenRcCalls.every((c) => c.cache === 'only-if-cached'), 'cache-only path forwards cache: only-if-cached to rc.request');
    assert.deepEqual(pOff.state.peek().nodes.map((n) => n.id).sort(), ['rep-seeded', 'th-seeded']);
    seenRcCalls.length = 0;
    const pOffMiss = mkPager();
    pOffMiss.setScope({ kind: 'thread', threadRootId: 'th-never-cached', storeId: 's1' });
    assert.equal(await pOffMiss.loadMore({ cacheOnly: true }), false);
    assert.equal(pOffMiss.state.peek().offlineUncached, true);
    assert.equal(transportCalls, 0, 'offline cacheOnly miss must issue 0 transport calls even when server is reachable');
    assert.equal(seenRcCalls.length, 1, 'miss delegates directly to rc.request with cache: only-if-cached -> 504');
    assert.equal(seenRcCalls[0]?.cache, 'only-if-cached');

    // 3b. Non-POST /api/v1/{read,query} (e.g. autoDetect /config.json probe) and v1CacheOnlyFetch return 504 with 0 calls.
    seenRcCalls.length = 0;
    const autoBase = { ...rawClient, baseUrl: '', directStore: { mode: 'direct' as const, autoDetect: true } } as unknown as import('@imp/core/host/client').ImpClient;
    const autoWrapped = oc.wrapImpClientWithReadCache(autoBase, spyRc);
    const autoApi = histCacheMod.createHttpHistoryApi({ client: autoWrapped, cache: l2, getReadCache: () => spyRc, isOnline: () => false });
    await assert.rejects(
      () => autoApi.fetchPage({ scope: { kind: 'thread', threadRootId: 'th-seeded', storeId: 's1' }, cursor: null, limit: 75, cacheOnly: true, signal: ac.signal }),
      (e: unknown) => histCacheMod.isOfflineUncachedErr(e),
    );
    assert.equal(transportCalls, 0, 'autoDetect /config.json probe must not hit transport on cacheOnly');
    const auxMod = await import('../swarm_aux.ts') as { v1CacheOnlyFetch?: (c: unknown, req: typeof spyRequest, u: string, i?: RequestInit) => Promise<Response> };
    assert.equal(typeof auxMod.v1CacheOnlyFetch, 'function');
    assert.equal((await auxMod.v1CacheOnlyFetch!(l2, spyRequest, '/config.json', { method: 'GET' })).status, 504);
    assert.equal((await auxMod.v1CacheOnlyFetch!(l2, spyRequest, '/api/v1/commit', { method: 'POST', body: '{}' })).status, 504);
    assert.equal((await auxMod.v1CacheOnlyFetch!(l2, spyRequest, '/api/v1/query', { method: 'POST', body: JSON.stringify({ op: 'events_page' }) })).status, 504);
    assert.equal(seenRcCalls.length, 0);

    // 3c. syncPhase !== 'live' (apiOnline=false, rcOnline=true, no cacheOnly) and isAuthBlocked=true issue 0 transport calls.
    rcOnline = true;
    apiOnline = false;
    transportCalls = 0;
    const pReconn = mkPager();
    pReconn.setScope({ kind: 'thread', threadRootId: 'th-never-cached', storeId: 's1' });
    assert.equal(await pReconn.loadMore(), false);
    assert.equal(pReconn.state.peek().offlineUncached, true);
    assert.equal(transportCalls, 0, 'reconnecting/connecting (apiOnline=false, rcOnline=true) must not fetch');
    authBlocked = true;
    const pAuth = mkPager();
    pAuth.setScope({ kind: 'thread', threadRootId: 'th-seeded', storeId: 's1' });
    assert.equal(await pAuth.loadMore(), false);
    assert.equal(await pAuth.loadMore({ cacheOnly: true }), false);
    assert.equal(pAuth.state.peek().nodes.length, 0);
    assert.equal(transportCalls, 0, 'isAuthBlocked must block loadMore before any cache/network read');
    authBlocked = false;

    // 3d. Cache-only call does not coalesce with or poison a concurrent normal online fetch in singleFlightGet.
    let releaseGate!: () => void;
    let markEntered!: () => void;
    const gate = new Promise<void>((r) => { releaseGate = r; });
    const gateEntered = new Promise<void>((r) => { markEntered = r; });
    const gatedRcReq = async (u: string, i?: RequestInit): Promise<Response> => {
      if (i?.cache === 'only-if-cached' && typeof i.body === 'string' && i.body.includes('th-race')) {
        const res = await spyRequest(u, i);
        markEntered();
        await gate;
        return res;
      }
      return spyRequest(u, i);
    };
    const gatedRc = Object.freeze({ ...rc, request: gatedRcReq });
    const gatedWrapped = oc.wrapImpClientWithReadCache(baseClient, gatedRc);
    const raceOffApi = histCacheMod.createHttpHistoryApi({ client: gatedWrapped, cache: l2, getReadCache: () => gatedRc, isOnline: () => false });
    const raceOnApi = histCacheMod.createHttpHistoryApi({ client: wrapped, cache: l2, getReadCache: () => spyRc, isOnline: () => true });
    const offP = raceOffApi.fetchPage({ scope: { kind: 'thread', threadRootId: 'th-race', storeId: 's1' }, cursor: null, limit: 75, cacheOnly: true, signal: ac.signal });
    const offSettled = offP.then(() => 'ok', (e: unknown) => (histCacheMod.isOfflineUncachedErr(e) ? 'offline' : 'err'));
    await gateEntered;
    const onP = raceOnApi.fetchPage({ scope: { kind: 'thread', threadRootId: 'th-race', storeId: 's1' }, cursor: null, limit: 75, signal: ac.signal });
    const onRes = await onP;
    releaseGate();
    assert.equal(onRes.root?.id, 'th-race', 'online fetch must not coalesce onto in-flight cacheOnly 504');
    assert.equal(await offSettled, 'offline', 'cacheOnly miss stays isolated from concurrent online fetch');
    await rc.flushIdle();

    // 3e. 401/403 while !isOnline() are NOT masked as offlineUncachedErr.
    for (const code of [403, 401] as const) {
      const authStorage = idbMod.createIdbStorage({ instanceId: `s8c-auth-${code}`, principalHash: `ph-${code}`, storeId: 's1', indexedDB: idbFactory });
      const authL2 = oc.createOfflineCache({ idb: authStorage, isOnline: () => false });
      const nodeKey = 'rc:v1:post:read:{"op":"read","read":{"Node":{"id":"th-auth"}}}';
      await authL2.putPage({ key: nodeKey, scopeKey: 'rc:v1:read', kind: 'read_cache', payload: ['read'] });
      const errReq = async () => new Response(JSON.stringify({ error: 'denied' }), { status: code, headers: { 'content-type': 'application/json' } });
      const errClient = { ...baseClient, fetch: errReq } as unknown as import('@imp/core/host/client').ImpClient;
      const errApi = histCacheMod.createHttpHistoryApi({ client: errClient, cache: authL2, getReadCache: () => ({ request: errReq }), isOnline: () => false });
      await assert.rejects(
        () => errApi.fetchPage({ scope: { kind: 'thread', threadRootId: 'th-auth', storeId: 's1' }, cursor: null, limit: 75, cacheOnly: true, signal: ac.signal }),
        (e: unknown) => !histCacheMod.isOfflineUncachedErr(e) && e instanceof Error && e.message.includes(`(${code})`),
      );
      authL2.dispose();
    }

    // 4. Stale revalidation (after edge.put) sends conditional If-None-Match on seeded incoming_tree -> 304,
    //    preserving pending local/outbox replies (both seeded in pager state and live via mergeHistoryNodes).
    rcOnline = true;
    apiOnline = false;
    transportCalls = 0;
    seenTreeInm.length = 0;
    await rc.applyStoreEvents([{
      seq: 43, kind: 'edge.put', target: 'node:th-seeded',
      payload: { src: 'rep-other', dst: 'node:th-seeded', kind: 'replies_to' },
    }], { storeId: 's1', store_uid: uid, schema_version: 6, rev_epoch: revEpoch, acl_epoch: 1, head_seq: 43 });
    // Even with stale entry present in L2, reconnecting (apiOnline=false, rcOnline=true, no cacheOnly) fires 0 transport calls,
    // while explicit cacheOnly: true serves the stale non-ACL-blocked entry with 0 transport calls even when rcOnline === true.
    const pReconnStale = mkPager();
    pReconnStale.setScope({ kind: 'thread', threadRootId: 'th-seeded', storeId: 's1' });
    assert.equal(await pReconnStale.loadMore(), false);
    assert.equal(transportCalls, 0);
    const pStaleCacheOnly = mkPager();
    pStaleCacheOnly.setScope({ kind: 'thread', threadRootId: 'th-seeded', storeId: 's1' });
    assert.equal(await pStaleCacheOnly.loadMore({ cacheOnly: true }), true);
    assert.deepEqual(pStaleCacheOnly.state.peek().nodes.map((n) => n.id).sort(), ['rep-seeded', 'th-seeded']);
    assert.equal(transportCalls, 0, 'stale non-ACL-blocked cacheOnly hit with rcOnline=true emits 0 transport calls');

    apiOnline = true;
    liveNodes.push(pendingOutboxNode);
    const localSeededNode: import('@imp/core/state').NodeRecord = { ...pendingOutboxNode, id: 'msg-local-seeded' };
    const pWithLocal = mkPager();
    pWithLocal.seedPage({ kind: 'thread', threadRootId: 'th-seeded', storeId: 's1' }, {
      root: null, items: [localSeededNode], edges: [], hasMore: false, nextCursor: null, rootId: 'th-seeded',
    });
    pWithLocal.setScope({ kind: 'thread', threadRootId: 'th-seeded', storeId: 's1' });
    await pWithLocal.revalidate({ force: false, fromDomainRev: true });
    await rc.flushIdle();
    assert.equal(seenTreeInm.length, 1);
    assert.equal(seenTreeInm[0], etTree, 'stale seeded incoming_tree revalidates conditionally with seeded ETag');
    assert.deepEqual(
      pWithLocal.state.peek().nodes.map((n) => n.id).sort(),
      ['msg-local-seeded', 'rep-seeded', 'th-seeded'],
      'revalidate preserves local node in pager snapshot',
    );
    assert.deepEqual(
      histMod.mergeHistoryNodes(pWithLocal.state.peek().nodes, liveNodes).map((n) => n.id).sort(),
      ['msg-local-seeded', 'msg-pending-outbox', 'rep-seeded', 'th-seeded'],
      'pending outbox reply survives stale revalidation merge',
    );
    const keysAfterReval = [...(dbs.get(storage.dbName)?.get('pages')?.keys() ?? [])];
    assert.equal(keysAfterReval.includes('feed:th:th-seeded:l75:chead'), false);

    // 5. P1-1: Standalone OfflineCache (no ReadCache attached) retains pre-existing feed:th: and issues 0 transport calls offline.
    const soloStorage = idbMod.createIdbStorage({ instanceId: 's8c-solo', principalHash: 'ph-alice', storeId: 's1', indexedDB: idbFactory });
    const soloL2 = oc.createOfflineCache({ idb: soloStorage, isOnline: () => true });
    await soloL2.putPage({
      key: 'feed:th:th-seeded:l75:chead',
      scopeKey: 'th:th-seeded',
      kind: 'thread',
      payload: { ok: true, thread_root_id: 'th-seeded', channel: 'main', root: null, replies: [], edges: [], has_more: false, next_cursor: null },
    });
    const soloRaw = clientMod.createImpClient({ baseUrl: '/stores/s1', fetch: ((u, i) => serveTransport(String(u), i)) as typeof fetch });
    const soloClient = {
      ...soloRaw,
      directStore: { mode: 'direct' as const, storeBaseUrl: '/stores/s1', storeId: 's1', principal: 'human:alice' },
    } as unknown as import('@imp/core/host/client').ImpClient;
    let soloOnline = true;
    const soloApi = histCacheMod.createHttpHistoryApi({ client: soloClient, cache: soloL2, isOnline: () => soloOnline });
    await soloApi.fetchPage({ scope: { kind: 'thread', threadRootId: 'th-seeded', storeId: 's1' }, cursor: null, limit: 75, priority: 'low', signal: ac.signal });
    const soloKeys = [...(dbs.get(soloStorage.dbName)?.get('pages')?.keys() ?? [])];
    assert.equal(soloKeys.includes('feed:th:th-seeded:l75:chead'), true, 'standalone OfflineCache without ReadCache must retain feed:th:');
    soloOnline = false;
    transportCalls = 0;
    await assert.rejects(
      () => soloApi.fetchPage({ scope: { kind: 'thread', threadRootId: 'th-never-cached', storeId: 's1' }, cursor: null, limit: 75, cacheOnly: true, signal: ac.signal }),
      (e: unknown) => histCacheMod.isOfflineUncachedErr(e),
    );
    assert.equal(transportCalls, 0, 'standalone OfflineCache offline miss must issue 0 transport calls');
    soloL2.dispose();

    // 6. RC S9c EC5: isAclBlocked (acl_changed) and post-rc.dispose() with cacheOnly: true emit 0 transport calls,
    //    and normal online post-rc.dispose() retains/persists feed:th: (never deletes to 0 copies).
    await rc.applyStoreEvents({
      store_uid: uid, schema_version: 6, rev_epoch: revEpoch, acl_epoch: 2,
      head_seq: 45, has_more: false, resync_required: true, resync_reason: 'acl_changed', events: [],
    }, { storeId: 's1' });
    apiOnline = false;
    transportCalls = 0;
    const pAclOff = mkPager();
    pAclOff.setScope({ kind: 'thread', threadRootId: 'th-seeded', storeId: 's1' });
    assert.equal(await pAclOff.loadMore({ cacheOnly: true }), false);
    assert.equal(pAclOff.state.peek().offlineUncached, true);
    assert.equal(transportCalls, 0, 'isAclBlocked cacheOnly tap must emit 0 transport calls');

    rc.dispose();
    const pDispOff = mkPager();
    pDispOff.setScope({ kind: 'thread', threadRootId: 'th-seeded', storeId: 's1' });
    assert.equal(await pDispOff.loadMore({ cacheOnly: true }), false);
    assert.equal(pDispOff.state.peek().offlineUncached, true);
    assert.equal(transportCalls, 0, 'post-rc.dispose() cacheOnly tap must emit 0 transport calls');

    apiOnline = true;
    await api.fetchPage({ scope: { kind: 'thread', threadRootId: 'th-seeded', storeId: 's1' }, cursor: null, limit: 75, signal: ac.signal });
    const keysAfterDispose = [...(dbs.get(storage.dbName)?.get('pages')?.keys() ?? [])];
    assert.equal(keysAfterDispose.includes('feed:th:th-seeded:l75:chead'), true, 'post-dispose fetch must persist feed:th: instead of dropping to 0 copies');

    ac.abort();
    l2.dispose();
  });
});
