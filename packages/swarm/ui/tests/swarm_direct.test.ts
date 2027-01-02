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
const actionsMod = await import('../swarm_actions.ts');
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

        if (p === '/stores/s1/api/v1/table_revs') {
          const tables = (rawBody as { readonly tables?: readonly string[] })?.tables ?? [];
          const revs: Record<string, number> = {};
          for (const t of tables) if (t === 'ui_read_markers') revs[t] = 3;
          return new Response(JSON.stringify({ revs }), { status: 200 });
        }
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
            if (id.startsWith('cmd:')) {
              const result = { role: 'reviewer', model: 'gpt-5-mini', pool: { role: 'reviewer', lifecycle: 'scoped', effective_model: 'gpt-5-mini' } };
              return new Response(JSON.stringify({ result: { Node: { id, owner: 'human:alice', tags: ['agent_command', 'status:succeeded'], body: { result }, version: 2, updated_at: 1000 } } }), { status: 200 });
            }
            if (id === 'channel:ops') {
              return new Response(JSON.stringify({ result: { Node: { id, owner: 'human:alice', tags: ['channel', 'user_channel', id], body: { name: 'ops', label: 'ops' }, version: 2, updated_at: 1000 } } }), { status: 200 });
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
          if (q.tag === 'role_pools') {
            return new Response(JSON.stringify({ result: { items: [{ node: { id: 'state:agent:lead:swarm.role_pools', owner: 'agent:lead', tags: ['role_pools', 'state'], body: { enabled: true, pools: [{ role: 'reviewer', lifecycle: 'scoped', effective_model: 'gpt-5', config_writable: true }] }, version: 1, updated_at: 1000 }, out_edges: [] }], exhausted: true } }), { status: 200 });
          }
          if (q.tag === 'agent_runtime') {
            return new Response(JSON.stringify({ result: { items: [{ node: { id: 'agent_runtime:codex', owner: 'agent:agents', tags: ['agent_runtime'], body: { runtime_id: 'codex', plugin_id: 'codex', display_name: 'Codex', models: ['gpt-5'] }, version: 1, updated_at: 1000 }, out_edges: [] }], exhausted: true } }), { status: 200 });
          }
          if (q.tag === 'task') {
            return new Response(JSON.stringify({ result: { items: [{ node: { id: 'task-1', owner: 'agent:tasks', tags: ['task', 'waiting:human:alice'], body: { title: 'Approve', status: 'in_review', priority: 1, origin_message_id: 'msg-1' }, version: 1, updated_at: 1000 }, out_edges: [] }], exhausted: true } }), { status: 200 });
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

      // Brief reply stamps `view:brief` tag + clears the replier's wait on the target node.
      const beforeBriefCalls = calls.length;
      const rBrief = await req('POST', '/api/reply', {
        node_id: 'msg-1',
        thread_id: 'msg-1',
        body: 'Ship it',
        source_view: 'brief',
        client_op_id: 'brief-rep-1',
      });
      assert.equal(rBrief.ok, true);
      const briefCommits = calls.slice(beforeBriefCalls).filter((c) => c.path === '/stores/s1/api/v1/commit');
      const briefPut = (briefCommits[0]!.body as { ops: Array<{ PutNode: { tags: string[]; body: Record<string, unknown> } }> }).ops[0]!.PutNode;
      assert.ok(briefPut.tags.includes('view:brief'));
      assert.equal(briefPut.body['source_view'], 'brief');
      assert.ok(
        briefCommits.some((c) => JSON.stringify(c.body).includes('"RemoveTags"') && JSON.stringify(c.body).includes('waiting:human:alice')),
        'Brief reply must clear waiting:human:alice on target node',
      );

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
      assert.deepEqual(delOps[0], { DeleteNode: { id: 'actor:worker1' } });
      assert.deepEqual((delCommit!.body as { preconditions: unknown }).preconditions, [
        { NodeVersion: { id: 'actor:worker1', expected: 1 } },
      ]);
      assert.deepEqual(delOps[1], { EmitEvent: { kind: 'agent.delete', target: 'supervisor:lead', payload: { principal: 'worker1' } } });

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
        if (p.endsWith('/api/v1/table_revs')) {
          const tables = Array.isArray(body['tables']) ? body['tables'] as string[] : [];
          const revs: Record<string, number> = {};
          for (const t of tables) if (t === 'ui_read_markers') revs[t] = 1;
          return new Response(JSON.stringify({ revs }), { status: 200 });
        }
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
        if (p.endsWith('/api/v1/table_revs')) {
          const tables = Array.isArray(body['tables']) ? body['tables'] as string[] : [];
          const revs: Record<string, number> = {};
          for (const t of tables) if (t === 'ui_read_markers') revs[t] = 1;
          return new Response(JSON.stringify({ revs }), { status: 200, headers: mkHdrs('W/"tr:1"', { seq: '28' }) });
        }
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
                node: { id: `tk-${i}`, owner: 'agent:t', tags: ['task', 'waiting:human:alice'], body: { title: `T${i}`, status: 'in_review', origin_message_id: `msg-${i}` }, version: 1, updated_at: 2000 - i },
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
          if (q['tag'] === 'role_pools') {
            return new Response(JSON.stringify({ result: { items: [{ node: { id: 'state:agent:lead:swarm.role_pools', owner: 'agent:lead', tags: ['role_pools', 'state'], body: { enabled: true, pools: [{ role: 'reviewer', lifecycle: 'scoped' }] }, version: 1, updated_at: 10 }, out_edges: [] }], exhausted: true } }), { status: 200, headers: mkHdrs('W/"q:pool:1"', { seq: '33' }) });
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
    const idbMod = await import('../../../../clients/web/core/idb.ts');
    const histCacheMod = await import('../history_cache.ts');
    const histMod = await import('../history.ts');
    const clientMod = await import('../../../../clients/web/core/host/client.ts');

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

  it('bounds /api/brief and /api/waiting, includes pending inbox decision:v1 nodes + composite ETag, and maps valid BriefDecideItems', async () => {
    const { isCanonicalDecision } = await import('../../../../clients/web/components/decision_card.ts');
    const { parseBriefRoute, resolveBriefCard } = await import('../brief_detail.ts');
    const { isBriefDecideItemId } = await import('../mention_mask.ts');
    const calls: Array<{ readonly path: string; readonly body: Record<string, unknown> }> = [];
    let inboxEtag = 'W/"q:inbox:1"';
    let inboxSeq = '51';
    let endlessTasks = false;
    let overlayBody: Record<string, unknown> = { snoozed: {}, dismissed: {} };
    let inboxNodes: Array<Record<string, unknown>> = [
      {
        id: 'inb-dec-1',
        owner: 'agent:lead',
        tags: ['inbox', 'status:pending', 'decision:v1', 'attention:decision'],
        body: {
          inbox_kind: 'decision_request',
          status: 'pending',
          decision_status: 'open',
          title: 'Promote lane halted',
          prompt: 'Promote lane halted',
          context: 'Two changes are queued waiting on a decision.',
          requested_by: 'agent:lead',
          thread_id: 'th-alert-1',
          target_ref: 'lane:promote',
          created_at: 900_000,
          metadata: { source: 'flywheel', since_ms: 850_000, waiting_count: 2 },
          decision_packet: {
            headline: 'Promote lane halted — how should we proceed?',
            context: 'Two changes are queued waiting on a decision.',
            if_ignored: 'Serving remains on the last known good revision.',
            evidence: [{ kind: 'error', label: 'lane output', snippet: 'check failed' }],
            technical_details: 'exit code 1',
            options: [
              { id: 'diagnose', label: 'Diagnose first', summary: 'Keep paused.', door: 'two_way' },
              { id: 'retry', label: 'Retry now', summary: 'Re-run checks.', door: 'two_way' },
            ],
            recommended_option_id: 'diagnose',
            recommendation_rationale: 'Avoids repeating a failing run.',
          },
          clarifications: [{ id: 'q-1', question: 'Is it flaky?', asked_by: 'human:alice', asked_at_ms: 910_000 }],
        },
        version: 2,
        updated_at: 920_000,
      },
      {
        id: 'inb-answered',
        owner: 'agent:lead',
        tags: ['inbox', 'status:pending', 'decision:v1'],
        body: {
          inbox_kind: 'decision_request',
          status: 'pending',
          decision_status: 'answered',
          title: 'Already answered',
          decision_packet: { headline: 'Already answered', context: 'Done.', options: [] },
        },
        version: 3,
        updated_at: 930_000,
      },
      {
        id: 'inb-snoozed-node',
        owner: 'agent:lead',
        tags: ['inbox', 'status:pending', 'decision:v1'],
        body: {
          inbox_kind: 'decision_request',
          status: 'pending',
          decision_status: 'open',
          title: 'Snoozed on node',
          snoozed_until_ms: 1_050_000,
          decision_packet: { headline: 'Snoozed on node', context: 'Later.', options: [] },
        },
        version: 1,
        updated_at: 940_000,
      },
      {
        id: 'inb-appr-1',
        owner: 'agent:worker-1',
        tags: ['inbox', 'status:pending'],
        body: {
          inbox_kind: 'tool_access_request',
          status: 'pending',
          title: 'Allow network call',
          reason: 'Fetch release metadata',
          tool: 'run_shell_command',
          target: 'example.com',
          command: 'curl https://example.com',
          requested_by: 'agent:worker-1',
          thread_id: 'th-appr-1',
          created_at: 950_000,
        },
        version: 1,
        updated_at: 950_000,
      },
    ];
    const mkHdrs = (etag: string, seq: string): Record<string, string> => ({
      'content-type': 'application/json',
      'cache-control': 'private, no-cache',
      'x-imp-rev-epoch': 'ep-b',
      'x-imp-store-uid': 'uid-b',
      'x-imp-store-schema-version': '12',
      'x-imp-store-seq': seq,
      etag,
    });
    const dsClient = {
      baseUrl: '/stores/s1',
      directStore: { mode: 'direct' as const, storeBaseUrl: '/stores/s1', storeId: 's1', principal: 'human:alice', briefSources: ['chat_tasks', 'all_tasks', 'flywheel', 'inbox'] },
      async fetch(p: string, init?: RequestInit): Promise<Response> {
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : {};
        calls.push({ path: p, body });
        if (p.endsWith('/api/v1/read')) {
          const id = ((body['read'] as Record<string, unknown>)['Node'] as { id: string }).id;
          const node = id === 'state:human:alice:swarm.brief.default'
            ? { id, owner: 'human:alice', tags: ['state'], body: overlayBody, version: 1, updated_at: 800_000 }
            : null;
          return new Response(JSON.stringify({ result: { Node: node } }), { status: 200, headers: mkHdrs('W/"r:ov:1"', '50') });
        }
        if (p.endsWith('/api/v1/query')) {
          const q = body['query'] as Record<string, unknown>;
          if (q['tag'] === 'task') {
            if (endlessTasks) {
              const cur = typeof q['before_ts'] === 'number' ? q['before_ts'] : 10_000;
              const items = Array.from({ length: 200 }, (_, i) => ({
                node: { id: `et-${cur}-${i}`, owner: 'agent:t', tags: ['task', 'status:blocked'], body: { title: `T${i}`, status: 'blocked' }, version: 1, updated_at: cur - i },
                out_edges: [],
              }));
              return new Response(JSON.stringify({ result: { items, exhausted: false, next_before_ts: cur - 200, next_before_id: `et-${cur}-199` } }), { status: 200, headers: mkHdrs(`W/"q:t:${cur}"`, '50') });
            }
            return new Response(JSON.stringify({
              result: {
                items: [
                  { node: { id: 't-wait', owner: 'agent:lead', tags: ['task', 'status:needs_decision', 'waiting:human:alice', 'channel:ops'], body: { title: 'Pick retention', description: '30d or 90d', status: 'needs_decision', priority: 1, thread_id: 'th-wait', blocks_count: 3, updated_at_ms: 960_000 }, version: 4, updated_at: 960_000 }, out_edges: [] },
                  { node: { id: 't-blk', owner: 'agent:lead', tags: ['task', 'status:blocked'], body: { title: 'Blocked deploy', blocked_reason: 'Missing secret', status: 'blocked', priority: 1, updated_at_ms: 970_000 }, version: 2, updated_at: 970_000 }, out_edges: [] },
                  { node: { id: 't-cancel', owner: 'agent:lead', tags: ['task', 'status:cancelled', 'waiting:human:alice'], body: { title: 'Cancelled', status: 'cancelled' }, version: 1, updated_at: 975_000 }, out_edges: [] },
                ],
                exhausted: true,
              },
            }), { status: 200, headers: mkHdrs('W/"q:task:1"', '50') });
          }
          if (q['tag'] === 'triage:pending') {
            return new Response(JSON.stringify({
              result: {
                items: [
                  { node: { id: 'b-1', owner: 'agent:fw', tags: ['triage:pending'], body: { status: 'pending', source: 'flywheel', title: 'Flaky check', summary: 'Timed out twice', context: { why_it_matters: 'Slows merges' }, updated_at_ms: 980_000 }, version: 5, updated_at: 980_000 }, out_edges: [] },
                ],
                exhausted: true,
              },
            }), { status: 200, headers: mkHdrs('W/"q:triage:1"', '50') });
          }
          if (q['tag'] === 'inbox') {
            return new Response(JSON.stringify({
              result: { items: inboxNodes.map((node) => ({ node, out_edges: [] })), exhausted: true },
            }), { status: 200, headers: mkHdrs(inboxEtag, inboxSeq) });
          }
          if (q['tag'] === 'message') {
            const cur = typeof q['before_ts'] === 'number' ? q['before_ts'] : 10_000;
            const items = endlessTasks
              ? Array.from({ length: 200 }, (_, i) => ({ node: { id: `em-${cur}-${i}`, owner: 'human:alice', tags: ['message'], body: { text: 'hi' }, version: 1, updated_at: cur - i }, out_edges: [] }))
              : [{ node: { id: 'm-w', owner: 'human:alice', tags: ['message', 'waiting:human:alice'], body: { text: 'ping' }, version: 1, updated_at: 990_000 }, out_edges: [] }];
            return new Response(JSON.stringify({
              result: { items, exhausted: !endlessTasks, ...(endlessTasks ? { next_before_ts: cur - 200, next_before_id: `em-${cur}-199` } : {}) },
            }), { status: 200, headers: mkHdrs(`W/"q:msg:${cur}"`, '50') });
          }
        }
        return new Response(JSON.stringify({ error: `unexpected ${p}` }), { status: 404 });
      },
    } as unknown as import('@imp/core/host/client').ImpClient;

    const origNow = Date.now;
    const g = globalThis as Record<string, unknown>;
    const hadBoot = Object.hasOwn(g, '__impBootPlugins');
    const prevBoot = g['__impBootPlugins'];
    Date.now = () => 1_000_000;
    try {
      g['__impBootPlugins'] = { enabled: ['swarm', 'tasks', 'flywheel', 'models', 'diff', 'views'] };
      const res1 = await directMod.swarmDirectFetch(dsClient, '/api/brief');
      assert.equal(res1?.status, 200);
      const et1 = res1!.headers.get('etag');
      assert.ok(et1 && et1.startsWith('W/"sw:'));
      assert.equal(res1!.headers.get('x-imp-store-seq'), '51');

      const taskQ = calls.find((c) => (c.body['query'] as Record<string, unknown> | undefined)?.['tag'] === 'task')!;
      assert.deepEqual((taskQ.body['query'] as Record<string, unknown>)['exclusion'], {
        exclude_tags: ['status:done', 'status:archived', 'status:cancelled'],
      });
      assert.equal(taskQ.body['max_body_bytes'], 1_048_576);
      assert.equal('max_body_bytes' in (taskQ.body['query'] as Record<string, unknown>), false);

      const triageQ = calls.find((c) => (c.body['query'] as Record<string, unknown> | undefined)?.['tag'] === 'triage:pending')!;
      assert.deepEqual((triageQ.body['query'] as Record<string, unknown>)['exclusion'], {
        exclude_tags: ['phase:landed', 'phase:cancelled'],
      });

      const inboxQ = calls.find((c) => (c.body['query'] as Record<string, unknown> | undefined)?.['tag'] === 'inbox');
      assert.ok(inboxQ, '/api/brief must query pending inbox nodes');
      assert.deepEqual((inboxQ.body['query'] as Record<string, unknown>)['require_tags'], ['status:pending']);
      assert.equal(inboxQ.body['max_body_bytes'], 1_048_576);

      const snap = await res1!.json() as import('../brief.ts').BriefSnapshot;
      assert.equal(snap.store_id, 's1');
      assert.equal(snap.viewer_principal, 'human:alice');
      assert.equal(snap.head_seq, 51);
      assert.equal(snap.snoozed_count, 1);
      assert.equal(snap.next_expiry_ms, 1_050_000);
      assert.equal(snap.plugins.swarm, true);
      assert.equal(snap.plugins.tasks, true);
      assert.equal(snap.plugins.flywheel, true);
      assert.equal(snap.decide_count, 5);
      for (const item of snap.decide) {
        assert.equal(isBriefDecideItemId(item.id), true, `canonical decide id: ${item.id}`);
        assert.equal(typeof item.route, 'string');
        assert.ok(parseBriefRoute(item.route, snap.plugins), `parseable route: ${item.route}`);
        assert.equal(typeof item.since_ms, 'number');
        assert.equal(typeof item.age_ms, 'number');
        assert.equal(typeof item.blocks_count, 'number');
        assert.ok(item.links && typeof item.links === 'object');
        assert.ok(item.detail && typeof item.detail === 'object');
        assert.ok(Array.isArray(item.actions));
        assert.equal(item.actions.some((a) => a.path.startsWith('/api/inbox/')), false, 'must not emit unwired /api/inbox/* actions');
        assert.doesNotThrow(() => resolveBriefCard(item));
      }
      const decItem = snap.decide.find((d) => d.links.inbox_id === 'inb-dec-1');
      assert.ok(decItem && isCanonicalDecision(decItem.decision));
      assert.equal(decItem.decision.decision_id, 'inb-dec-1');
      assert.equal(decItem.decision.recommended_option_id, 'diagnose');
      assert.equal(decItem.blocks_count, 2);
      assert.equal(decItem.since_ms, 850_000);
      assert.equal(decItem.route, '/?view=chat&thread=th-alert-1');
      assert.equal(resolveBriefCard(decItem).title, 'Promote lane halted — how should we proceed?');

      const waitItem = snap.decide.find((d) => d.links.task_id === 't-wait')!;
      assert.equal(waitItem.route, '/?view=tasks&task=t-wait');
      assert.equal(waitItem.links.channel, 'ops');
      assert.equal(waitItem.blocks_count, 3);
      assert.equal(waitItem.reply_target?.path, '/api/reply');

      const triItem = snap.decide.find((d) => d.links.binding_id === 'b-1')!;
      assert.equal(triItem.route, '/?view=flywheel');
      assert.equal(resolveBriefCard(triItem).why, 'Slows merges');

      // Inbox ETag change invalidates /api/brief composite ETag.
      assert.equal((await directMod.swarmDirectFetch(dsClient, '/api/brief', { headers: { 'If-None-Match': et1 } }))?.status, 304);
      inboxEtag = 'W/"q:inbox:2"';
      inboxSeq = '52';
      inboxNodes = inboxNodes.filter((n) => n['id'] !== 'inb-appr-1');
      const res2 = await directMod.swarmDirectFetch(dsClient, '/api/brief', { headers: { 'If-None-Match': et1 } });
      assert.equal(res2?.status, 200);
      assert.notEqual(res2!.headers.get('etag'), et1);
      assert.equal((await res2!.json() as import('../brief.ts').BriefSnapshot).decide_count, 4);

      // Overlay snooze/dismiss applies to inbox (canonical or raw ID) and triage bindings; __impBootPlugins narrows plugins.
      overlayBody = {
        snoozed: { 'decision:inbox:inb-dec-1': { until_ms: 1_020_000 }, 'b-1': { until_ms: 1_030_000 } },
        dismissed: { 't-blk': { revision: '2' } },
      };
      g['__impBootPlugins'] = { enabled: [{ name: 'swarm' }, { name: 'tasks' }], disabled: ['flywheel', 'diff', 'views'] };
      const res3 = await directMod.swarmDirectFetch(dsClient, '/api/brief');
      const snap3 = await res3!.json() as import('../brief.ts').BriefSnapshot;
      assert.deepEqual(snap3.decide.map((d) => d.links.task_id), ['t-wait']);
      assert.equal(snap3.next_expiry_ms, 1_020_000);
      assert.deepEqual(snap3.plugins, { swarm: true, tasks: true, flywheel: false, models: false, diff: false, views: false });

      // /api/brief and /api/waiting cap pagination and exclude terminal task statuses.
      endlessTasks = true;
      calls.length = 0;
      const bCap = await directMod.swarmDirectFetch(dsClient, '/api/brief');
      assert.equal(bCap?.status, 200);
      const bTaskPages = calls.filter((c) => (c.body['query'] as Record<string, unknown> | undefined)?.['tag'] === 'task');
      assert.equal(bTaskPages.length, 2, '/api/brief task scan must stop at maxPages=2');
      calls.length = 0;
      const wCap = await directMod.swarmDirectFetch(dsClient, '/api/waiting');
      assert.equal(wCap?.status, 200);
      const wTaskPages = calls.filter((c) => (c.body['query'] as Record<string, unknown> | undefined)?.['tag'] === 'task');
      const wMsgPages = calls.filter((c) => (c.body['query'] as Record<string, unknown> | undefined)?.['tag'] === 'message');
      assert.equal(wTaskPages.length, 2, '/api/waiting task scan must stop at maxPages=2');
      assert.equal(wMsgPages.length, 2, '/api/waiting message scan must stop at maxPages=2');
      assert.deepEqual((wTaskPages[0]!.body['query'] as Record<string, unknown>)['exclusion'], {
        exclude_tags: ['status:done', 'status:archived', 'status:cancelled'],
      });
    } finally {
      Date.now = origNow;
      if (hadBoot) g['__impBootPlugins'] = prevBoot;
      else delete g['__impBootPlugins'];
    }
  });

  it('reads /api/models/catalog from models table via table_revs (295 SqlVal rows, empty store, revs: null, 401/403/5xx, runtime dedupe)', async () => {
    const modelRows = Array.from({ length: 295 }, (_, i) => ({
      columns: {
        id: { Text: `model-${String(i).padStart(3, '0')}` },
        display_name: { Text: i === 0 ? 'Alpha Zero' : `Model ${i}` },
        provider: { Text: i % 2 === 0 ? 'acme' : 'beta' },
        tier: { Text: i % 3 === 0 ? 'pro' : 'fast' },
        status: { Text: i === 5 ? 'cooldown' : 'active' },
        available: { Bool: i !== 5 && i !== 294 },
        surface: { Text: 'api' },
        meta: { Json: i === 0 ? { source_plugin: 'models-ext' } : {} },
      },
      version: 1,
    }));
    const mkCatalogClient = (mode: 'present' | 'empty' | 'null_revs' | 'err401' | 'err403' | 'err503' | 'tq403' | 'tq400') => {
      const calls: Array<{ readonly path: string; readonly body: Record<string, unknown> }> = [];
      const client = {
        baseUrl: '/stores/s1',
        directStore: { mode: 'direct' as const, storeBaseUrl: '/stores/s1', storeId: 's1', principal: 'human:alice' },
        async fetch(p: string, init?: RequestInit): Promise<Response> {
          const body = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : {};
          calls.push({ path: p, body });
          if (p.endsWith('/api/v1/table_revs')) {
            assert.deepEqual(Object.keys(body), ['tables'], 'table_revs must not carry max_body_bytes');
            if (mode === 'err401') return new Response(JSON.stringify({ error: 'unauth' }), { status: 401 });
            if (mode === 'err403') return new Response(JSON.stringify({ error: 'forbidden' }), { status: 403 });
            if (mode === 'err503') return new Response(JSON.stringify({ error: 'down' }), { status: 503 });
            if (mode === 'empty') return new Response(JSON.stringify({ revs: {} }), { status: 200 });
            if (mode === 'null_revs' || mode === 'tq400') return new Response(JSON.stringify({ revs: null }), { status: 200 });
            return new Response(JSON.stringify({ revs: { models: 17 } }), { status: 200 });
          }
          if (p.endsWith('/api/v1/read')) {
            if (mode === 'tq403') return new Response(JSON.stringify({ error: 'table forbidden' }), { status: 403 });
            if (mode === 'tq400') return new Response(JSON.stringify({ error: 'not registered' }), { status: 400 });
            return new Response(JSON.stringify({ result: { TableRows: modelRows } }), { status: 200 });
          }
          if (p.endsWith('/api/v1/query')) {
            return new Response(JSON.stringify({
              result: {
                items: [{
                  node: {
                    id: 'agent_runtime:rt1',
                    owner: 'agent:agents',
                    tags: ['agent_runtime'],
                    body: { runtime_id: 'rt1', plugin_id: 'rt-plugin', models: ['model-000', 'rt-only-model'] },
                    version: 1,
                    updated_at: 100,
                  },
                  out_edges: [],
                }],
                exhausted: true,
              },
            }), { status: 200 });
          }
          return new Response(JSON.stringify({ error: `unexpected ${p}` }), { status: 404 });
        },
      } as unknown as import('@imp/core/host/client').ImpClient;
      return { client, calls };
    };

    // 1. 295 SqlVal rows + runtime dedupe (model-000 merged once, rt-only-model appended).
    const p1 = mkCatalogClient('present');
    const r1 = await directMod.swarmDirectFetch(p1.client, '/api/models/catalog');
    assert.equal(r1?.status, 200);
    const tqCall = p1.calls.find((c) => c.path.endsWith('/api/v1/read'));
    assert.ok(tqCall);
    assert.deepEqual(tqCall.body['read'], { TableQuery: { table: 'models', query: { limit: 1000 } } });
    const j1 = await r1!.json() as { ok: boolean; models: Array<Record<string, unknown>> };
    assert.equal(j1.ok, true);
    assert.equal(j1.models.length, 296);
    const m0 = j1.models.find((m) => m['id'] === 'model-000')!;
    assert.equal(m0['label'], 'Alpha Zero');
    assert.equal(m0['provider'], 'acme');
    assert.equal(m0['tier'], 'pro');
    assert.equal(m0['status'], 'active');
    assert.equal(m0['available'], true);
    assert.equal(m0['source_plugin'], 'models-ext');
    assert.deepEqual(m0['sources'], ['models-ext', 'rt-plugin']);
    const m1 = j1.models.find((m) => m['id'] === 'model-001')!;
    assert.equal(m1['source_plugin'], 'models');
    const m5 = j1.models.find((m) => m['id'] === 'model-005')!;
    assert.equal(m5['available'], false);
    assert.equal(m5['status'], 'cooldown');
    assert.equal(j1.models.find((m) => m['id'] === 'model-294')?.['available'], false);
    const rtOnly = j1.models.find((m) => m['id'] === 'rt-only-model')!;
    assert.equal(rtOnly['source_plugin'], 'rt-plugin');

    // createHttpAgentsApi.getModelCatalog parses all 294 available models (dropping the 2 available: false rows).
    const agApi = agentCrudMod.createHttpAgentsApi({ client: p1.client, cache: null });
    const parsedCat = await agApi.getModelCatalog();
    assert.equal(parsedCat.ok, true);
    if (parsedCat.ok) {
      assert.equal(parsedCat.data.models.length, 294);
      assert.equal(parsedCat.data.models.some((m) => m.id === 'model-005' || m.id === 'model-294'), false);
    }

    // 2. Empty store (table_revs: { revs: {} }) emits 0 TableQuery calls and keeps agent_runtime fallback.
    const pEmpty = mkCatalogClient('empty');
    const rEmpty = await directMod.swarmDirectFetch(pEmpty.client, '/api/models/catalog');
    assert.equal(rEmpty?.status, 200);
    assert.equal(pEmpty.calls.some((c) => c.path.endsWith('/api/v1/read')), false, '0 TableQuery when models absent from table_revs');
    const jEmpty = await rEmpty!.json() as { models: Array<{ id: string }> };
    assert.deepEqual(jEmpty.models.map((m) => m.id), ['model-000', 'rt-only-model']);

    // 3. revs: null falls through to TableQuery (and 400 on unregistered table keeps runtime fallback).
    const pNull = mkCatalogClient('null_revs');
    const rNull = await directMod.swarmDirectFetch(pNull.client, '/api/models/catalog');
    assert.equal(rNull?.status, 200);
    assert.equal(pNull.calls.some((c) => c.path.endsWith('/api/v1/read')), true);
    assert.equal((await rNull!.json() as { models: unknown[] }).models.length, 296);

    const p400 = mkCatalogClient('tq400');
    const r400 = await directMod.swarmDirectFetch(p400.client, '/api/models/catalog');
    assert.equal(r400?.status, 200);
    assert.deepEqual((await r400!.json() as { models: Array<{ id: string }> }).models.map((m) => m.id), ['model-000', 'rt-only-model']);

    // 4. 401/403/5xx on table_revs or TableQuery propagate without masking.
    for (const [mode, code] of [['err401', 401], ['err403', 403], ['err503', 503], ['tq403', 403]] as const) {
      const pe = mkCatalogClient(mode);
      const re = await directMod.swarmDirectFetch(pe.client, '/api/models/catalog');
      assert.equal(re?.status, code, `${mode} must propagate HTTP ${code}`);
    }
  });

  it('resolves /api/agents/<id> via agent: before actor:, passes top-level max_body_bytes, and excludes non-actor tags in queryActors & omnibox', async () => {
    const auxMod = await import('../swarm_aux.ts');
    const { queryActors } = await import('../bus.ts');
    const { createSwarmStoreOmnibox } = await import('../search_tags.ts');
    const { signal } = await import('../../../../clients/web/core/reactive.ts');
    const calls: Array<{ readonly path: string; readonly body: Record<string, unknown> }> = [];
    const bigPrompt = 'x'.repeat(20_000);
    const dsClient = {
      baseUrl: '/stores/s1',
      directStore: { mode: 'direct' as const, storeBaseUrl: '/stores/s1', storeId: 's1', principal: 'human:alice' },
      async fetch(p: string, init?: RequestInit): Promise<Response> {
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : {};
        calls.push({ path: p, body });
        const hasFullCap = typeof body['max_body_bytes'] === 'number' && body['max_body_bytes'] >= 1_048_576;
        if (p.endsWith('/api/v1/read')) {
          const rd = body['read'] as Record<string, unknown>;
          if ('Edges' in rd) return new Response(JSON.stringify({ result: { Edges: [] } }), { status: 200 });
          const id = (rd['Node'] as { id: string }).id;
          if (id === 'agent:lead') {
            const nodeBody = hasFullCap
              ? { id: 'lead', role: 'lead', model: 'model-001', spec: { role: 'lead', prompt: bigPrompt } }
              : { body_truncated: true, body_bytes: 20_100 };
            return new Response(JSON.stringify({
              result: { Node: { id: 'agent:lead', owner: 'human:alice', tags: ['actor', 'agent', 'role:lead'], body: nodeBody, version: 3, updated_at: 100 } },
              ...(hasFullCap ? {} : { body_truncated: true }),
            }), { status: 200 });
          }
          if (id === 'actor:legacy') {
            return new Response(JSON.stringify({
              result: { Node: { id: 'actor:legacy', owner: 'human:alice', tags: ['actor', 'role:worker'], body: { id: 'legacy', role: 'worker', model: 'model-002' }, version: 1, updated_at: 100 } },
            }), { status: 200 });
          }
          if (id === 'th-big') {
            const nodeBody = hasFullCap ? { text: bigPrompt, channel: 'main', created_at: 100 } : { body_truncated: true, body_bytes: 20_050 };
            return new Response(JSON.stringify({
              result: { Node: { id: 'th-big', owner: 'human:alice', tags: ['message'], body: nodeBody, version: 1, updated_at: 100 } },
              ...(hasFullCap ? {} : { body_truncated: true }),
            }), { status: 200 });
          }
          return new Response(JSON.stringify({ result: { Node: null } }), { status: 200 });
        }
        if (p.endsWith('/api/v1/query')) {
          if (body['op'] === 'incoming_tree') {
            const repBody = hasFullCap ? { text: bigPrompt, channel: 'main', created_at: 200 } : { body_truncated: true, body_bytes: 20_050 };
            return new Response(JSON.stringify({
              result: {
                items: [{
                  edge: { src: 'rep-big', dst: 'node:th-big', kind: 'replies_to', created_at: 200 },
                  node: { id: 'rep-big', owner: 'human:alice', tags: ['message'], body: repBody, version: 1, updated_at: 200 },
                }],
                has_more: false,
              },
              ...(hasFullCap ? {} : { body_truncated: true }),
            }), { status: 200 });
          }
          return new Response(JSON.stringify({ result: { items: [], exhausted: true } }), { status: 200 });
        }
        return new Response(JSON.stringify({ error: `unexpected ${p}` }), { status: 404 });
      },
    } as unknown as import('@imp/core/host/client').ImpClient;

    // 1. /api/agents/lead hits agent:lead directly with top-level max_body_bytes and preserves >16 KiB body.
    const leadRes = await directMod.swarmDirectFetch(dsClient, '/api/agents/lead');
    assert.equal(leadRes?.status, 200);
    assert.equal(calls.length, 1);
    assert.deepEqual(calls[0]!.body, { op: 'read', read: { Node: { id: 'agent:lead' } }, max_body_bytes: 1_048_576 });
    const leadJson = await leadRes!.json() as { agent: { id: string; model: string; spec: { prompt: string } } };
    assert.equal(leadJson.agent.id, 'lead');
    assert.equal(leadJson.agent.model, 'model-001');
    assert.equal(leadJson.agent.spec.prompt.length, 20_000);

    // 2. /api/agents/legacy checks agent:legacy first, then falls back to actor:legacy.
    calls.length = 0;
    const legRes = await directMod.swarmDirectFetch(dsClient, '/api/agents/legacy');
    assert.equal(legRes?.status, 200);
    assert.deepEqual(calls.map((c) => ((c.body['read'] as Record<string, unknown>)['Node'] as { id: string }).id), ['agent:legacy', 'actor:legacy']);

    // 3. v1QueryIncomingTree defaults to top-level max_body_bytes, and thread /api/feed upgrades truncated >16 KiB nodes.
    calls.length = 0;
    const ds = { storeId: 's1', storeBaseUrl: '/stores/s1', principal: 'human:alice' };
    const treeDirect = await auxMod.v1QueryIncomingTree(dsClient, ds, { root_id: 'th-big', edge_kinds: ['replies_to'], limit: 20 });
    assert.equal(calls[0]!.body['max_body_bytes'], 1_048_576);
    assert.equal('max_body_bytes' in (calls[0]!.body['query'] as Record<string, unknown>), false);
    assert.equal((treeDirect.nodes[0]!.body['text'] as string).length, 20_000);

    calls.length = 0;
    const bigTh = await directMod.swarmDirectFetch(dsClient, '/api/feed?thread_root_id=th-big&limit=20');
    assert.equal(bigTh?.status, 200);
    const bigThJson = await bigTh!.json() as { root: { body: { text: string } }; replies: Array<{ body: { text: string } }> };
    assert.equal(bigThJson.root.body.text.length, 20_000);
    assert.equal(bigThJson.replies[0]!.body.text.length, 20_000);

    // 4. queryActors excludes ['task', 'goal', 'message'] while keeping agent:lead, human:*, and legacy ['agent'] fixtures.
    const ac = new AbortController();
    const rawItems = [
      { id: 'agent:lead', owner: 'human:alice', tags: ['actor', 'agent', 'role:lead'], body: { role: 'lead' }, version: 1, updated_at: 10 },
      { id: 'human:alice', owner: 'human:alice', tags: ['actor', 'human'], body: { name: 'alice' }, version: 1, updated_at: 20 },
      { id: 'legacy-bot', owner: 'human:alice', tags: ['agent'], body: { role: 'worker' }, version: 1, updated_at: 30 },
      { id: 'task-101', owner: 'agent:lead', tags: ['agent', 'task'], body: { title: 'Topology task', status: 'blocked' }, version: 1, updated_at: 40 },
      { id: 'goal-102', owner: 'agent:lead', tags: ['agent', 'goal'], body: { title: 'Agent goal' }, version: 1, updated_at: 50 },
      { id: 'msg-103', owner: 'agent:lead', tags: ['agent', 'message'], body: { text: 'Agent note' }, version: 1, updated_at: 60 },
    ];
    const qSig = signal({
      items: rawItems,
      completeness: 'complete' as const,
      totalKnown: rawItems.length,
      totalExact: rawItems.length,
      hasMore: false,
      asOfSeq: 1,
      nextCursor: null,
      loadMore: async () => undefined,
    });
    const fakeState = { query: () => qSig } as unknown as import('../bus.ts').AnyUiState;
    const actors = queryActors(fakeState, ac.signal);
    assert.deepEqual(actors.peek().items.map((n) => n.id), ['agent:lead', 'human:alice', 'legacy-bot']);
    assert.equal(actors.peek().totalKnown, 3);
    assert.equal(actors.peek().totalExact, 3);

    // 5. swarm.omnibox.store indexes ['agent', 'task'] as a task, never as an @task-* agent.
    const emptySig = signal({
      items: [], completeness: 'complete' as const, totalKnown: 0, totalExact: 0,
      hasMore: false, asOfSeq: 1, nextCursor: null, loadMore: async () => undefined,
    });
    const omniState = {
      query: (spec: { anyTags?: readonly string[] }) => (spec.anyTags?.includes('task') ? qSig : emptySig),
    } as unknown as import('../bus.ts').AnyUiState;
    const omni = createSwarmStoreOmnibox(omniState, { signal: ac.signal, omniboxConfig: { enabled: true } });
    const omniItems = await omni.query({ trigger: '?', query: '', signal: ac.signal });
    const taskHit = omniItems.find((it) => it.id === 'swarm.store:task-101');
    assert.ok(taskHit);
    assert.equal(taskHit.category, 'Tasks');
    assert.equal(taskHit.label, 'Topology task');
    assert.equal(omniItems.find((it) => it.id === 'swarm.store:legacy-bot')?.category, 'Agents');
    ac.abort();
  });

  it('task-998: routes POST /api/inbox/{id}/respond for decision:v1 via lazy decision_card commit builder with untruncated read, CAS, ask_question, and fail-closed errors', async () => {
    const bigTech = 't'.repeat(20_000);
    const nodes = new Map<string, { id: string; owner: string; tags: string[]; body: Record<string, unknown>; version: number; updated_at: number }>();
    const seed = (n: { id: string; owner: string; tags: string[]; body: Record<string, unknown>; version: number; updated_at: number }) => {
      nodes.set(n.id, { ...n, tags: [...n.tags], body: structuredClone(n.body) });
    };
    seed({
      id: 'inb-dec-998',
      owner: 'agent:lead',
      tags: ['inbox', 'status:pending', 'attention:decision', 'decision:v1', 'waiting:human:alice', 'channel:ops'],
      version: 3,
      updated_at: 10_000,
      body: {
        inbox_kind: 'decision_request',
        status: 'pending',
        attention_reason: 'decision',
        blocked_kind: 'decision_request',
        decision_status: 'open',
        requested_by: 'agent:lead',
        title: 'Choose deploy mode',
        prompt: 'Choose deploy mode',
        context: 'Blue/green vs rolling.',
        decision_packet: {
          headline: 'Choose deploy mode',
          context: 'Blue/green vs rolling.',
          technical_details: bigTech,
          options: [
            { id: 'bg', label: 'Blue/green deploy', door: 'two_way' },
            { id: 'roll', label: 'Rolling deploy', door: 'two_way' },
          ],
          recommended_option_id: 'bg',
        },
      },
    });
    seed({
      id: 'inb-quorum',
      owner: 'agent:lead',
      tags: ['inbox', 'status:pending', 'attention:decision', 'decision:v1'],
      version: 1,
      updated_at: 10_000,
      body: {
        inbox_kind: 'decision_request',
        status: 'pending',
        attention_reason: 'decision',
        decision_status: 'open',
        command_id: 'cmd-42',
        decision_packet: { headline: 'Quorum gated', context: 'No direct respond.', options: [{ id: 'a', label: 'A', door: 'two_way' }] },
      },
    });

    const readCalls: Array<Record<string, unknown>> = [];
    const commits: Array<Record<string, unknown>> = [];
    let seq = 80;
    const dsClient = {
      baseUrl: '',
      instanceId: 'test',
      directStore: { mode: 'direct' as const, storeId: 's1', storeBaseUrl: '/stores/s1', principal: 'human:alice' },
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
        if (p === '/stores/s1/api/v1/read') {
          readCalls.push(body);
          const id = ((body['read'] as Record<string, unknown>)['Node'] as { id: string }).id;
          const n = nodes.get(id) ?? null;
          if (!n) return new Response(JSON.stringify({ result: { Node: null } }), { status: 200 });
          const rawLen = Buffer.byteLength(JSON.stringify(n.body), 'utf8');
          const cap = typeof body['max_body_bytes'] === 'number' ? body['max_body_bytes'] : 16_384;
          if (rawLen > cap) {
            return new Response(JSON.stringify({
              result: { Node: { ...n, body: { body_truncated: true, body_bytes: rawLen } } },
              body_truncated: true,
            }), { status: 200 });
          }
          return new Response(JSON.stringify({ result: { Node: structuredClone(n) } }), { status: 200 });
        }
        if (p === '/stores/s1/api/v1/commit') {
          const pre = (body['preconditions'] ?? []) as Array<Record<string, unknown>>;
          for (const pr of pre) {
            const nv = pr['NodeVersion'] as { id: string; expected: number } | undefined;
            if (nv && nodes.get(nv.id)?.version !== nv.expected) {
              return new Response(JSON.stringify({ ok: false, kind: 'precondition', code: 'E_CAS_CONFLICT', error: 'version mismatch' }), { status: 409 });
            }
          }
          seq += 1;
          commits.push(body);
          const ops = (body['ops'] ?? []) as Array<Record<string, unknown>>;
          for (const op of ops) {
            const put = op['PutNode'] as { id: string; owner?: string; tags: string[]; body: Record<string, unknown> } | undefined;
            if (put) {
              const cur = nodes.get(put.id);
              nodes.set(put.id, {
                id: put.id,
                owner: put.owner ?? cur?.owner ?? 'human:alice',
                tags: [...put.tags],
                body: structuredClone(put.body),
                version: (cur?.version ?? 0) + 1,
                updated_at: seq * 1000,
              });
            }
          }
          return new Response(JSON.stringify({ ok: true, head_seq: seq }), { status: 200 });
        }
        return new Response(JSON.stringify({ error: `unexpected ${p}` }), { status: 404 });
      },
    } as unknown as import('@imp/core/host/client').ImpClient;

    // 1. ask_question preserves >16 KiB technical_details (v1ReadNode with maxBodyBytes=null retries full cap on truncation), keeps status:pending + attention:decision + waiting:human:alice.
    const askRes = await directMod.swarmDirectFetch(dsClient, '/api/inbox/inb-dec-998/respond', {
      method: 'POST',
      body: JSON.stringify({ action: 'ask_question', question: 'Does blue/green double RAM?', expected_version: 3, client_op_id: 'op-ask-1' }),
    });
    assert.equal(askRes?.status, 200);
    const askJson = await askRes!.json() as Record<string, unknown>;
    assert.equal(askJson['decision_status'], 'clarifying');
    assert.equal(askJson['status'], 'pending');
    assert.equal(askJson['head_seq'], 81);
    const afterAsk = nodes.get('inb-dec-998')!;
    assert.equal(afterAsk.owner, 'agent:lead');
    assert.equal(afterAsk.version, 4);
    assert.ok(afterAsk.tags.includes('status:pending') && afterAsk.tags.includes('attention:decision') && afterAsk.tags.includes('waiting:human:alice'));
    assert.equal((afterAsk.body['decision_packet'] as Record<string, unknown>)['technical_details'], bigTech);
    assert.equal(((commits[0]!['ops'] as Array<Record<string, unknown>>)[1]!['EmitEvent'] as { kind: string }).kind, 'decision.clarifying');

    // 2. CAS conflict returns 409 without issuing a commit.
    const casRes = await directMod.swarmDirectFetch(dsClient, '/api/inbox/inb-dec-998/respond', {
      method: 'POST',
      body: JSON.stringify({ action: 'decide', option_id: 'bg', expected_version: 3 }),
    });
    assert.equal(casRes?.status, 409);
    assert.equal(commits.length, 1);

    // 3. clarifying -> answered (option + note): sets status='responded', strips attention:*, preserves owner & >16 KiB technical_details, emits decision.answered + decision.resolved.
    const decRes = await directMod.swarmDirectFetch(dsClient, '/api/inbox/inb-dec-998/respond', {
      method: 'POST',
      body: JSON.stringify({ action: 'decide', option_id: 'bg', note: 'Use staging pool', expected_version: 4, client_op_id: 'op-dec-1' }),
    });
    assert.equal(decRes?.status, 200);
    const decJson = await decRes!.json() as Record<string, unknown>;
    assert.equal(decJson['decision_status'], 'answered');
    assert.equal(decJson['status'], 'responded');
    const afterDec = nodes.get('inb-dec-998')!;
    assert.equal(afterDec.owner, 'agent:lead');
    assert.equal(afterDec.body['status'], 'responded');
    assert.equal(afterDec.body['decision_status'], 'answered');
    assert.equal(afterDec.body['chosen_option_id'], 'bg');
    assert.equal(afterDec.body['answer_text'], 'Use staging pool');
    assert.equal(afterDec.body['answer'], 'Blue/green deploy');
    assert.equal((afterDec.body['decision_packet'] as Record<string, unknown>)['technical_details'], bigTech);
    assert.ok(afterDec.tags.includes('status:responded') && afterDec.tags.includes('decision:v1'));
    assert.equal(afterDec.tags.some((t) => t === 'status:pending' || t.startsWith('attention:')), false);
    const decOps = commits[1]!['ops'] as Array<Record<string, unknown>>;
    assert.equal(decOps.length, 3);
    assert.equal((decOps[1]!['EmitEvent'] as { kind: string }).kind, 'decision.answered');
    assert.equal((decOps[2]!['EmitEvent'] as { kind: string }).kind, 'decision.resolved');
    assert.equal(((decOps[2]!['EmitEvent'] as { payload: Record<string, unknown> }).payload)['cancelled'], false);

    // 4. Missing (404), already answered (409), and command_id quorum node (400) fail closed.
    const missRes = await directMod.swarmDirectFetch(dsClient, '/api/inbox/inb-missing/respond', {
      method: 'POST',
      body: JSON.stringify({ action: 'decide', option_id: 'bg' }),
    });
    assert.equal(missRes?.status, 404);

    const againRes = await directMod.swarmDirectFetch(dsClient, '/api/inbox/inb-dec-998/respond', {
      method: 'POST',
      body: JSON.stringify({ action: 'decide', option_id: 'roll' }),
    });
    assert.equal(againRes?.status, 409);

    const qRes = await directMod.swarmDirectFetch(dsClient, '/api/inbox/inb-quorum/respond', {
      method: 'POST',
      body: JSON.stringify({ action: 'decide', option_id: 'a' }),
    });
    assert.equal(qRes?.status, 400);
    assert.equal(commits.length, 2);
    assert.ok(readCalls.length >= 2);
  });

  it('excludes deferred, externally held, parked, dependency-blocked, and non-viewer in_review tasks from Brief decide_count while preserving genuine human attention and snooze dedup', async () => {
    const auxMod = await import('../swarm_aux.ts');
    const NOW = 1_700_000_000_000;
    const mkTask = (
      id: string,
      tags: readonly string[],
      body: Record<string, unknown>,
      version = 1,
    ): import('../swarm_aux.ts').StoreRawNode => ({
      id,
      owner: 'agent:tasks',
      tags: ['task', ...tags],
      body: { title: `Task ${id}`, status: 'blocked', ...body },
      version,
      updated_at: NOW - 10_000,
      outEdges: [],
      inEdges: [],
    });
    const mkInbox = (
      id: string,
      body: Record<string, unknown>,
      tags: readonly string[] = [],
      version = 1,
    ): import('../swarm_aux.ts').StoreRawNode => ({
      id,
      owner: 'agent:lead',
      tags: ['inbox', 'status:pending', 'decision:v1', ...tags],
      body: {
        inbox_kind: 'decision_request',
        status: 'pending',
        decision_status: 'open',
        title: `Decision ${id}`,
        decision_packet: {
          headline: `Decision ${id}`,
          context: 'Needs human input',
          options: [{ id: 'a', label: 'Proceed', door: 'two_way' }],
        },
        ...body,
      },
      version,
      updated_at: NOW - 5_000,
      outEdges: [],
      inEdges: [],
    });
    const extractWaits = (n: import('../swarm_aux.ts').StoreRawNode): Record<string, unknown>[] => {
      if (Array.isArray(n.body['waiting_on'])) return (n.body['waiting_on'] as unknown[]).filter((x): x is Record<string, unknown> => Boolean(x) && typeof x === 'object');
      return n.tags.filter((t) => t.startsWith('waiting:')).map((t) => {
        const raw = t.slice('waiting:'.length);
        const c = raw.indexOf(':');
        return { kind: c > 0 ? raw.slice(0, c) : 'human', id: c > 0 ? raw.slice(c + 1) : raw, wait_target: raw };
      });
    };
    const ctx = { storeId: 's1', principal: 'human:alice', headSeq: 100, sources: ['chat_tasks', 'all_tasks', 'inbox'] };

    // 1. Comprehensive task hold / deferral / review / blocked_kind matrix.
    const tasks: import('../swarm_aux.ts').StoreRawNode[] = [
      // Excluded: deferred_until_ms > now (even with waiting:human:alice) -> counts in snoozed_count & next_expiry_ms.
      mkTask('t-def-future', ['status:needs_decision', 'waiting:human:alice'], { status: 'needs_decision', deferred_until_ms: NOW + 60_000 }),
      // Excluded & deduped: deferred_until_ms > now AND already in overlay snoozedIds -> counts ONCE in snoozed_count.
      mkTask('t-def-dup-raw', ['status:blocked', 'waiting:human:alice'], { status: 'blocked', blocked_kind: 'owner', deferred_until_ms: NOW + 90_000 }),
      mkTask('t-def-dup-canon', ['status:needs_decision'], { status: 'needs_decision', deferred_until_ms: NOW + 120_000 }),
      // Excluded & dismissed: deferred_until_ms > now AND dismissed at current revision -> counts as dismissed, NOT snoozed.
      mkTask('t-def-dismissed', ['status:needs_decision'], { status: 'needs_decision', deferred_until_ms: NOW + 30_000 }, 3),
      // Included: deferred_until_ms <= now (boundary == now and past) or invalid (<= 0, NaN, Infinity, non-numeric).
      mkTask('t-def-eq-now', ['status:needs_decision'], { status: 'needs_decision', deferred_until_ms: NOW }),
      mkTask('t-def-past', ['status:needs_decision'], { status: 'needs_decision', deferred_until_ms: NOW - 1 }),
      mkTask('t-def-zero', ['status:needs_decision'], { status: 'needs_decision', deferred_until_ms: 0 }),
      mkTask('t-def-neg', ['status:needs_decision'], { status: 'needs_decision', deferred_until_ms: -500 }),
      mkTask('t-def-nan', ['status:needs_decision'], { status: 'needs_decision', deferred_until_ms: Number.NaN }),
      mkTask('t-def-inf', ['status:needs_decision'], { status: 'needs_decision', deferred_until_ms: Number.POSITIVE_INFINITY }),
      mkTask('t-def-str', ['status:needs_decision'], { status: 'needs_decision', deferred_until_ms: String(NOW + 500_000) }),
      // Excluded: external_hold (non-expiring) -> NOT in decide, NOT in snoozed_count, NOT affecting next_expiry_ms.
      mkTask('t-ext-hold', ['status:blocked'], {
        status: 'blocked',
        blocked_kind: 'external',
        external_hold: { target: 'upstream-release-v2', reason: 'Waiting for upstream release', set_at_ms: NOW - 1000 },
      }),
      mkTask('t-ext-hold-plain', ['status:blocked'], {
        status: 'blocked',
        external_hold: { target: 'vendor-api', reason: 'Awaiting external rollout' },
      }),
      // Excluded: operator-stopped task even with waiting:human:alice.
      mkTask('t-stopped', ['status:blocked', 'stopped', 'waiting:human:alice'], {
        status: 'blocked',
        parked_stage: 'stopped',
        parked_reason: 'Stopped by operator',
      }),
      // Excluded: parked via tag or blocked_kind='parked' (without human wait).
      mkTask('t-parked-tag', ['status:blocked', 'parked'], { status: 'blocked', blocked_reason: 'Parked for Q3' }),
      mkTask('t-parked-kind', ['status:blocked'], { status: 'blocked', blocked_kind: 'parked', blocked_reason: 'Sequenced later' }),
      // Excluded: blocked_kind='dependency' without human wait.
      mkTask('t-dep-only', ['status:blocked'], { status: 'blocked', blocked_kind: 'dependency', blocked_reason: 'Depends on task-99' }),
      // Included: blocked_kind='dependency' WITH explicit human wait targeting viewer.
      mkTask('t-dep-human-wait', ['status:blocked', 'waiting:human:owner'], { status: 'blocked', blocked_kind: 'dependency', blocked_reason: 'Need priority call' }),
      // Excluded: pool in_review (no human wait, no human reviewer matching viewer).
      mkTask('t-review-pool', ['status:in_review'], { status: 'in_review', reviewers: ['agent:reviewer-1'] }),
      // Included: in_review with human wait OR viewer listed in reviewers.
      mkTask('t-review-human-wait', ['status:in_review', 'waiting:human:alice'], { status: 'in_review' }),
      mkTask('t-review-role-human', ['status:in_review', 'waiting:role:human'], { status: 'in_review' }),
      mkTask('t-review-reviewer', ['status:in_review'], { status: 'in_review', reviewers: ['human:alice'] }),
      // Included: blocked_kind='owner' (genuine owner blocker).
      mkTask('t-blk-owner', ['status:blocked'], { status: 'blocked', blocked_kind: 'owner', blocked_reason: 'Approve rollout scope' }),
      // Excluded: blocked_kind='owner' already covered by a linked open inbox decision (avoid double-counting).
      mkTask('t-blk-owner-linked', ['status:blocked'], { status: 'blocked', blocked_kind: 'owner', blocked_reason: 'See decision card' }),
      // Included: blocked_kind='external' WITHOUT external_hold and without autonomous wait (genuine external blocker).
      mkTask('t-blk-ext-real', ['status:blocked'], { status: 'blocked', blocked_kind: 'external', blocked_reason: 'Quota exhausted' }),
      // Excluded: blocked_kind='external' with autonomous wait (agent handling it).
      mkTask('t-blk-ext-auto', ['status:blocked', 'waiting:agent:worker-2'], { status: 'blocked', blocked_kind: 'external', blocked_reason: 'Retrying' }),
      // Excluded: container task (`task:container` or `rollup` object) without viewer wait.
      mkTask('t-container', ['task:container', 'status:needs_decision'], { status: 'needs_decision', rollup: { total: 3, done: 1 } }),
      // Excluded: waiting only on another human (not viewer).
      mkTask('t-other-human', ['status:in_review', 'waiting:human:bob'], { status: 'in_review', reviewers: ['human:bob'] }),
    ];

    const inbox: import('../swarm_aux.ts').StoreRawNode[] = [
      mkInbox('inb-linked-1', { task_id: 't-blk-owner-linked' }),
    ];
    const overlay: import('../swarm_aux.ts').StoreRawNode = {
      id: 'state:human:alice:swarm.brief.default',
      owner: 'human:alice',
      tags: ['state'],
      body: {
        snoozed: {
          't-def-dup-raw': { until_ms: NOW + 150_000 },
          'decision:task:t-def-dup-canon': { until_ms: NOW + 200_000 },
          'other-item': { until_ms: NOW + 180_000 },
        },
        dismissed: {
          't-def-dismissed': { revision: '3' },
        },
      },
      version: 2,
      updated_at: NOW - 1_000,
      outEdges: [],
      inEdges: [],
    };

    const snz = auxMod.collectActiveSnoozes(overlay, NOW, inbox);
    const snap = auxMod.buildBriefPayload(tasks, [], inbox, overlay, NOW, snz.ids, snz.nextExpiryMs, extractWaits, ctx);

    const gotIds = snap.decide.map((d) => d.id).sort();
    const expectedIds = [
      'blocked:task:t-blk-ext-real',
      'blocked:task:t-blk-owner',
      'decision:inbox:inb-linked-1',
      'decision:task:t-def-eq-now',
      'decision:task:t-def-inf',
      'decision:task:t-def-nan',
      'decision:task:t-def-neg',
      'decision:task:t-def-past',
      'decision:task:t-def-str',
      'decision:task:t-def-zero',
      'decision:task:t-dep-human-wait',
      'review:task:t-review-human-wait',
      'review:task:t-review-reviewer',
      'review:task:t-review-role-human',
    ].sort();
    assert.deepEqual(gotIds, expectedIds);
    assert.equal(snap.decide_count, snap.decide.length);
    assert.equal(snap.decide_count, expectedIds.length);
    // Snoozed: overlay has 3 ('t-def-dup-raw', 'decision:task:t-def-dup-canon', 'other-item')
    // + 1 newly deferred task ('t-def-future') = 4 total (t-def-dup-raw & t-def-dup-canon deduped,
    // t-def-dismissed counted as dismissed not snoozed, t-ext-hold NOT counted as snoozed).
    assert.equal(snap.snoozed_count, 4);
    assert.equal(snap.dismissed_count, 1);
    // Earliest future expiry: t-def-future (NOW + 60_000) beats overlay's NOW + 150_000;
    // t-def-dismissed's NOW + 30_000 is dismissed and ignored.
    assert.equal(snap.next_expiry_ms, NOW + 60_000);

    // 2. Live-like parity fixture mirroring real store snapshot: 4 genuine human-attention items,
    // 11 snoozed/deferred items (mix of inbox snoozes + deferred tasks + overlay snoozes), plus
    // parked, external_hold, dependency-blocked, and pool in_review noise tasks.
    const liveTasks: import('../swarm_aux.ts').StoreRawNode[] = [
      mkTask('live-owner-1', ['status:blocked'], { status: 'blocked', blocked_kind: 'owner', blocked_reason: 'Need owner sign-off' }),
      // 7 deferred tasks (2 overlap with overlay snoozedIds to verify dedup)
      ...Array.from({ length: 7 }, (_, i) =>
        mkTask(`live-def-${i}`, ['status:needs_decision', 'waiting:human:alice'], {
          status: 'needs_decision',
          deferred_until_ms: NOW + (i + 1) * 60_000,
        }),
      ),
      // Non-attention holds that previously inflated decide_count
      mkTask('live-ext-1', ['status:blocked'], { status: 'blocked', blocked_kind: 'external', external_hold: { target: 'ext-1', reason: 'External wait' } }),
      mkTask('live-parked-1', ['status:blocked', 'parked'], { status: 'blocked', blocked_kind: 'parked', blocked_reason: 'Parked' }),
      mkTask('live-dep-1', ['status:blocked'], { status: 'blocked', blocked_kind: 'dependency', blocked_reason: 'Upstream dep' }),
      mkTask('live-pool-rev-1', ['status:in_review'], { status: 'in_review', reviewers: ['agent:reviewer-warm-1'] }),
      mkTask('live-pool-rev-2', ['status:in_review'], { status: 'in_review' }),
    ];
    const liveInbox: import('../swarm_aux.ts').StoreRawNode[] = [
      mkInbox('live-dec-1', {}),
      mkInbox('live-dec-2', {}),
      mkInbox('live-dec-3', {}),
      mkInbox('live-inb-snz-1', { snoozed_until_ms: NOW + 300_000 }),
      mkInbox('live-inb-snz-2', { snoozed_until_ms: NOW + 400_000 }),
    ];
    const liveOverlay: import('../swarm_aux.ts').StoreRawNode = {
      id: 'state:human:alice:swarm.brief.default',
      owner: 'human:alice',
      tags: ['state'],
      body: {
        snoozed: {
          'live-def-0': { until_ms: NOW + 500_000 },
          'decision:task:live-def-1': { until_ms: NOW + 500_000 },
          'triage:binding:live-tri-snz-1': { until_ms: NOW + 600_000 },
          'triage:binding:live-tri-snz-2': { until_ms: NOW + 700_000 },
        },
        dismissed: {},
      },
      version: 1,
      updated_at: NOW - 1_000,
      outEdges: [],
      inEdges: [],
    };
    const liveSnz = auxMod.collectActiveSnoozes(liveOverlay, NOW, liveInbox);
    const liveSnap = auxMod.buildBriefPayload(liveTasks, [], liveInbox, liveOverlay, NOW, liveSnz.ids, liveSnz.nextExpiryMs, extractWaits, ctx);
    assert.equal(liveSnap.decide_count, 4);
    assert.equal(liveSnap.decide.length, 4);
    assert.equal(liveSnap.snoozed_count, 11);
    assert.equal(liveSnap.next_expiry_ms, NOW + 60_000);
  });

  it('excludes terminal triage bindings, dedupes inbox_for/binding decisions (even when snoozed), and emits canonical RemoveTags/DeleteEdge/wait.resolved on POST /api/nodes/{id}/waiting', async () => {
    const auxMod = await import('../swarm_aux.ts');
    const NOW = 1_700_000_000_000;
    const extractWaits = (n: import('../swarm_aux.ts').StoreRawNode): Record<string, unknown>[] =>
      n.tags.filter((t) => t.startsWith('waiting:')).map((t) => {
        const raw = t.slice('waiting:'.length);
        const c = raw.indexOf(':');
        return { kind: c > 0 ? raw.slice(0, c) : 'human', id: c > 0 ? raw.slice(c + 1) : raw, wait_target: raw };
      });
    const ctx = { storeId: 's1', principal: 'human:alice', headSeq: 200, sources: ['chat_tasks', 'all_tasks', 'flywheel', 'inbox'] };

    const inbox: import('../swarm_aux.ts').StoreRawNode[] = [
      {
        id: 'inb-edge-task',
        owner: 'agent:lead',
        tags: ['inbox', 'status:pending', 'decision:v1', 'waiting:human:alice'],
        body: { inbox_kind: 'decision_request', status: 'pending', decision_status: 'open', title: 'Cut over?', thread_id: 'th-1', target_ref: 'th-1' },
        version: 2,
        updated_at: NOW - 5_000,
        outEdges: [
          { src: 'inb-edge-task', dst: 'node:th-1', kind: 'inbox_for' },
          { src: 'inb-edge-task', dst: 'node:task-979', kind: 'inbox_for' },
        ],
        inEdges: [],
      },
      {
        id: 'inb-health-open',
        owner: 'agent:lead',
        tags: ['inbox', 'status:pending', 'decision:v1', 'waiting:role:owner'],
        body: {
          inbox_kind: 'decision_request', status: 'pending', decision_status: 'open',
          title: 'Health finding 1', target_ref: 'flywheel_binding:b-cov-1',
          metadata: { source: 'flywheel', binding_id: 'flywheel_binding:b-cov-1' },
        },
        version: 1,
        updated_at: NOW - 4_000,
        outEdges: [],
        inEdges: [],
      },
      {
        id: 'inb-health-snoozed',
        owner: 'agent:lead',
        tags: ['inbox', 'status:pending', 'decision:v1', 'waiting:role:owner'],
        body: {
          inbox_kind: 'decision_request', status: 'pending', decision_status: 'open',
          title: 'Health finding 2', target_ref: 'flywheel_binding:b-cov-snz',
          snoozed_until_ms: NOW + 120_000,
        },
        version: 1,
        updated_at: NOW - 3_000,
        outEdges: [{ src: 'inb-health-snoozed', dst: 'node:task-snz-cov', kind: 'inbox_for' }],
        inEdges: [],
      },
      {
        id: 'inb-responded',
        owner: 'agent:lead',
        tags: ['inbox', 'status:responded', 'decision:v1'],
        body: { inbox_kind: 'decision_request', status: 'pending', decision_status: 'open', title: 'Stale tag', target_ref: 'flywheel_binding:b-real' },
        version: 4,
        updated_at: NOW - 2_000,
        outEdges: [],
        inEdges: [],
      },
    ];
    const tasks: import('../swarm_aux.ts').StoreRawNode[] = [
      { id: 'task-979', owner: 'agent:lead', tags: ['task', 'status:blocked'], body: { title: 'Bootstrap', status: 'blocked', blocked_kind: 'owner' }, version: 1, updated_at: NOW - 1_000, outEdges: [], inEdges: [] },
      { id: 'task-snz-cov', owner: 'agent:lead', tags: ['task', 'status:blocked'], body: { title: 'Covered by snoozed', status: 'blocked', blocked_kind: 'owner' }, version: 1, updated_at: NOW - 1_000, outEdges: [], inEdges: [] },
    ];
    const mkBind = (id: string, tags: readonly string[], body: Record<string, unknown>): import('../swarm_aux.ts').StoreRawNode => ({
      id, owner: 'agent:fw', tags: ['flywheel_binding', 'triage:pending', ...tags], body: { title: id, ...body }, version: 1, updated_at: NOW - 1_000, outEdges: [], inEdges: [],
    });
    const bindings: import('../swarm_aux.ts').StoreRawNode[] = [
      mkBind('flywheel_binding:b-landed-tag', ['phase:landed'], { triage_state: { state: 'pending' } }),
      mkBind('flywheel_binding:b-cancelled-tag', ['phase:cancelled'], {}),
      mkBind('flywheel_binding:b-landed-body', [], { execution_phase: 'landed', triage_state: { state: 'pending' } }),
      mkBind('flywheel_binding:b-rejected-state', ['phase:awaiting_triage'], { triage_state: { state: 'rejected' } }),
      mkBind('flywheel_binding:b-resolved-tag', ['triage:resolved'], {}),
      mkBind('flywheel_binding:b-cov-1', ['phase:awaiting_triage'], { triage_state: { state: 'pending' } }),
      mkBind('flywheel_binding:b-cov-snz', ['phase:awaiting_triage'], { triage_state: { state: 'pending' } }),
      mkBind('flywheel_binding:b-real', ['phase:awaiting_triage'], { triage_state: { state: 'pending' } }),
    ];
    const snz = auxMod.collectActiveSnoozes(null, NOW, inbox);
    const g = globalThis as Record<string, unknown>;
    const hadBoot = Object.hasOwn(g, '__impBootPlugins');
    const prevBoot = g['__impBootPlugins'];
    g['__impBootPlugins'] = { enabled: ['swarm', 'tasks', 'flywheel', 'models', 'diff', 'views'] };
    let snap: import('../brief.ts').BriefSnapshot;
    try {
      snap = auxMod.buildBriefPayload(tasks, bindings, inbox, null, NOW, snz.ids, snz.nextExpiryMs, extractWaits, ctx);
    } finally {
      if (hadBoot) g['__impBootPlugins'] = prevBoot;
      else delete g['__impBootPlugins'];
    }
    assert.deepEqual(snap.decide.map((d) => d.id).sort(), [
      'decision:inbox:inb-edge-task',
      'decision:inbox:inb-health-open',
      'triage:binding:flywheel_binding:b-real',
    ]);
    assert.equal(snap.decide.find((d) => d.id === 'decision:inbox:inb-edge-task')?.links.task_id, 'task-979');
    assert.equal(snap.decide.find((d) => d.id === 'decision:inbox:inb-health-open')?.links.binding_id, 'flywheel_binding:b-cov-1');

    // Direct-store POST /api/nodes/{id}/waiting parity.
    const nodes = new Map<string, { id: string; owner: string; tags: string[]; body: Record<string, unknown>; version: number; updated_at: number }>([
      ['m-ask', { id: 'm-ask', owner: 'agent:lead', tags: ['message', 'waiting:human:alice', 'attention:decision'], body: { body: 'Confirm?' }, version: 1, updated_at: 100 }],
      ['t-stalled', { id: 't-stalled', owner: 'agent:lead', tags: ['task', 'waiting:human:alice', 'waiting:agent:w1', 'attention:stalled'], body: { title: 'T' }, version: 2, updated_at: 100 }],
      ['t-two-h', { id: 't-two-h', owner: 'agent:lead', tags: ['task', 'waiting:human:alice', 'waiting:human:bob', 'attention:decision'], body: { title: 'T2' }, version: 4, updated_at: 100 }],
      ['t-ext', { id: 't-ext', owner: 'store', tags: ['task', 'waiting:external:dep-1'], body: { title: 'Ext', waiting_on: [{ kind: 'external', id: 'dep-1', wait_target: 'external:dep-1' }] }, version: 5, updated_at: 100 }],
    ]);
    const commits: Array<Record<string, unknown>> = [];
    const dsClient = {
      baseUrl: '',
      instanceId: 'test',
      directStore: { mode: 'direct' as const, storeId: 's1', storeBaseUrl: '/stores/s1', principal: 'human:alice' },
      resolveUrl: (p: string) => p,
      isPluginAssetUrl: () => false,
      openSse: () => ({ close: () => {}, addEventListener: () => {} }) as unknown as import('@imp/core/host/client').EventSourceLike,
      fetchBlobObjectUrl: async () => '',
      async json<T>(p: string, init?: RequestInit): Promise<T> {
        const r = await this.fetch(p, init);
        return r.json() as Promise<T>;
      },
      async fetch(p: string, init?: RequestInit): Promise<Response> {
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : {};
        if (p === '/stores/s1/api/v1/read') {
          const id = ((body['read'] as Record<string, unknown>)['Node'] as { id: string }).id;
          return new Response(JSON.stringify({ result: { Node: nodes.get(id) ?? null } }), { status: 200 });
        }
        if (p === '/stores/s1/api/v1/commit') {
          commits.push(body);
          return new Response(JSON.stringify({ ok: true, head_seq: 90 + commits.length }), { status: 200 });
        }
        return new Response(JSON.stringify({ error: 'unexpected' }), { status: 404 });
      },
    };
    const postWait = async (id: string, payload: Record<string, unknown>) => {
      const res = await directMod.swarmDirectFetch(dsClient, `/api/nodes/${id}/waiting`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(payload),
      });
      assert.equal(res?.status, 200);
      return res!.json() as Promise<Record<string, unknown>>;
    };

    const rAsk = await postWait('m-ask', { remove: ['human:alice'], reason: 'cleared' });
    assert.deepEqual(rAsk, { ok: true, version: 2, changed: true, waiting_on: [] });
    assert.deepEqual(commits[0]!['ops'], [
      { RemoveTags: { id: 'm-ask', tags: ['waiting:human:alice', 'attention:decision'], actor: 'human:alice' } },
      { DeleteEdge: { actor: 'human:alice', src: 'm-ask', dst: 'human:alice', kind: 'awaits' } },
      {
        EmitEvent: {
          kind: 'wait.resolved',
          actor: 'human:alice',
          target: 'm-ask',
          payload: {
            node_id: 'm-ask', tag: 'waiting:human:alice', wait_target: 'human:alice',
            target_kind: 'human', resolved_by: 'human:alice', reason: 'cleared', requester: 'agent:lead',
          },
        },
      },
    ]);

    // Preserves attention:stalled when autonomous wait remains.
    await postWait('t-stalled', { remove: ['human:alice'] });
    assert.deepEqual((commits[1]!['ops'] as Array<Record<string, unknown>>)[0], {
      RemoveTags: { id: 't-stalled', tags: ['waiting:human:alice'], actor: 'human:alice' },
    });

    // Preserves attention:decision when another human wait remains.
    await postWait('t-two-h', { remove: ['human:alice'] });
    assert.deepEqual((commits[2]!['ops'] as Array<Record<string, unknown>>)[0], {
      RemoveTags: { id: 't-two-h', tags: ['waiting:human:alice'], actor: 'human:alice' },
    });

    // External wait skips DeleteEdge, omits 'store' requester, and patches legacy body.waiting_on.
    const rExt = await postWait('t-ext', { remove: ['waiting:external:dep-1'] });
    assert.equal(rExt['version'], 7);
    const extOps = commits[3]!['ops'] as Array<Record<string, unknown>>;
    assert.equal(extOps.some((o) => 'DeleteEdge' in o), false);
    assert.equal(extOps.some((o) => 'PatchNode' in o), true);
    const extEv = extOps.find((o) => 'EmitEvent' in o)!['EmitEvent'] as { payload: Record<string, unknown> };
    assert.equal('requester' in extEv.payload, false);

    // Idempotent no-op when target is absent (0 commits).
    const rNoop = await postWait('m-ask', { remove: ['human:bob'] });
    assert.deepEqual(rNoop, {
      ok: true, version: 1, changed: false,
      waiting_on: [{ kind: 'human', id: 'alice', wait_target: 'human:alice' }],
    });
    assert.equal(commits.length, 4);
  });

  it('task-7478: default Brief surfaces ONLY user-from-chat tasks (post-156654), routes snooze/dismiss canonically with 0 swarm.brief writes, guards linked-decision wait clears, and syncs task status tags', async () => {
    const briefSrc = await import('../brief_sources.ts');
    const auxMod = await import('../swarm_aux.ts');
    const NOW = Date.now();
    const nodes = new Map<string, Record<string, unknown>>([
      // User-from-chat task (human-created with chat channel/thread):
      ['task-chat', { id: 'task-chat', owner: 'human:alice', tags: ['task', 'status:blocked', 'channel:ops'], body: { title: 'Chat task', status: 'blocked', created_by: 'human:alice', thread_id: 'msg-1', channel: 'ops' }, version: 3, updated_at: NOW - 1000 }],
      // User-from-chat task gated by open decision:v1:
      ['task-chat-dec', { id: 'task-chat-dec', owner: 'human:alice', tags: ['task', 'status:needs_decision', 'channel:ops'], body: { title: 'Chat gated', status: 'needs_decision', created_by: 'human:alice', origin_message_id: 'msg-2' }, version: 2, updated_at: NOW - 900 }],
      ['inb-chat', { id: 'inb-chat', owner: 'agent:lead', tags: ['inbox', 'status:pending', 'decision:v1', 'waiting:human:alice'], body: { title: 'Pick option', status: 'pending', inbox_kind: 'decision_request', decision_status: 'open', task_id: 'task-chat-dec', decision_packet: { headline: 'Pick', options: [{ id: 'a', label: 'A', door: 'two_way' }] } }, version: 4, updated_at: NOW - 800 }],
      // Excluded from default Brief:
      ['task-fw', { id: 'task-fw', owner: 'human:alice', tags: ['task', 'status:blocked', 'flywheel', 'channel:ops'], body: { title: 'FW spoof', status: 'blocked', created_by: 'human:alice', thread_id: 'msg-3', source: 'chat_tasks' }, version: 1, updated_at: NOW - 700 }],
      ['task-cos', { id: 'task-cos', owner: 'human:alice', tags: ['task', 'status:blocked', 'cos', 'channel:ops'], body: { title: 'CoS task', status: 'blocked', created_by: 'human:alice', thread_id: 'msg-4' }, version: 1, updated_at: NOW - 600 }],
      ['task-sys', { id: 'task-sys', owner: 'human:alice', tags: ['task', 'status:blocked', 'channel:imp::system'], body: { title: 'Sys task', status: 'blocked', created_by: 'human:alice', thread_id: 'msg-5' }, version: 1, updated_at: NOW - 500 }],
      ['task-bot', { id: 'task-bot', owner: 'agent:lead', tags: ['task', 'status:blocked', 'channel:ops'], body: { title: 'Bot task', status: 'blocked', created_by: 'agent:lead', thread_id: 'msg-6' }, version: 1, updated_at: NOW - 400 }],
      ['inb-orphan', { id: 'inb-orphan', owner: 'agent:fw', tags: ['inbox', 'status:pending', 'decision:v1'], body: { title: 'FW decision', status: 'pending', decision_status: 'open', task_id: 'task-fw' }, version: 1, updated_at: NOW - 300 }],
      ['flywheel_binding:b1', { id: 'flywheel_binding:b1', owner: 'agent:fw', tags: ['flywheel_binding', 'triage:pending'], body: { title: 'FW bug', status: 'pending', source: 'flywheel' }, version: 5, updated_at: NOW - 200 }],
      ['cos:draft:a:d1', { id: 'cos:draft:a:d1', owner: 'agent:cos', tags: ['cos.draft', 'scope_id:a'], body: { scope_id: 'a' }, version: 2, updated_at: NOW - 100 }],
      ['cos:commitment:a:c1', { id: 'cos:commitment:a:c1', owner: 'agent:cos', tags: ['cos.commitment', 'scope_id:a'], body: { scope_id: 'a' }, version: 6, updated_at: NOW - 100 }],
      ['msg-linked', { id: 'msg-linked', owner: 'agent:lead', tags: ['message', 'waiting:human:alice'], body: { text: 'Decide', decision_id: 'inb-chat' }, version: 1, updated_at: NOW - 50 }],
    ]);
    const queriedTags: string[] = [];
    const commits: Array<Record<string, unknown>> = [];
    const mkClient = (principal = 'human:alice', briefSources?: string[]) => ({
      baseUrl: '/stores/s1',
      directStore: { mode: 'direct' as const, storeBaseUrl: '/stores/s1', storeId: 's1', principal, ...(briefSources ? { briefSources } : {}) },
      async fetch(u: string, init?: RequestInit) {
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : {};
        if (u.endsWith('/api/v1/query')) {
          const q = (body['query'] ?? {}) as Record<string, unknown>;
          const tag = String(q['tag'] ?? '');
          queriedTags.push(tag);
          const items = [...nodes.values()].filter((n) => (n['tags'] as string[]).includes(tag)).map((node) => ({ node, out_edges: [] }));
          return new Response(JSON.stringify({ result: { items, exhausted: true } }), { status: 200 });
        }
        if (u.endsWith('/api/v1/read')) {
          const rd = (body['read'] ?? {}) as Record<string, unknown>;
          if (rd['Node']) {
            const id = (rd['Node'] as { id: string }).id;
            return new Response(JSON.stringify({ result: { Node: nodes.get(id) ?? null } }), { status: 200 });
          }
          if (rd['Edges']) {
            return new Response(JSON.stringify({ result: { Edges: [] } }), { status: 200 });
          }
          if (rd['Snapshot']) {
            const reads = (rd['Snapshot'] as { reads: Array<Record<string, unknown>> }).reads;
            const results = reads.map((r) => r['Node'] ? { Node: nodes.get((r['Node'] as { id: string }).id) ?? null } : { Edges: [] });
            return new Response(JSON.stringify({ result: { Snapshot: { results } } }), { status: 200 });
          }
        }
        if (u.endsWith('/api/v1/commit')) {
          commits.push(body);
          return new Response(JSON.stringify({ ok: true, head_seq: 100 + commits.length }), { status: 200 });
        }
        return new Response('{}', { status: 404 });
      },
    });

    // 1. Default Brief: 0 triage:pending queries, ONLY chat tasks + gating decision.
    assert.deepEqual([...briefSrc.resolveBriefSources()], ['chat_tasks']);
    const defRes = await directMod.swarmDirectFetch(mkClient(), '/api/brief');
    assert.equal(defRes?.status, 200);
    assert.equal(queriedTags.includes('triage:pending'), false, 'default Brief must not query triage:pending');
    const defJson = await defRes!.json() as { decide: Array<{ id: string }> };
    const allDefIds = JSON.stringify(defJson);
    for (const forbidden of ['task-fw', 'task-cos', 'task-sys', 'task-bot', 'inb-orphan', 'flywheel_binding:b1']) {
      assert.equal(allDefIds.includes(forbidden), false, `default Brief leaked ${forbidden}`);
    }
    assert.ok(allDefIds.includes('inb-chat'), 'default Brief must include decision gating chat task');
    assert.ok(allDefIds.includes('task-chat'), 'default Brief must include user-from-chat task');

    // 2. Opt-in via ?sources= + registerBriefSource contributor.
    const unreg = briefSrc.registerBriefSource('ext_loop', {
      enabled: false,
      contribute: () => [{ id: 'ext-1', kind: 'triage', source: 'ext_loop', title: 'Ext item', summary: '', created_at_ms: NOW, updated_at_ms: NOW, route: { view: 'tasks' }, links: {}, actions: [] } as never],
    });
    const g = globalThis as Record<string, unknown>;
    const hadBoot = Object.hasOwn(g, '__impBootPlugins');
    const prevBoot = g['__impBootPlugins'];
    try {
      // Flywheel stays blocked when its package is not enabled (default), even if requested via config or ?sources=.
      delete g['__impBootPlugins'];
      const blockedFw = await directMod.swarmDirectFetch(mkClient('human:alice', ['flywheel']), '/api/brief');
      assert.equal((await blockedFw!.text()).includes('flywheel_binding:b1'), false, 'disabled flywheel must stay out of Brief');
      // Once the flywheel package is enabled, explicit opt-in surfaces it (while default stays chat_tasks only).
      g['__impBootPlugins'] = { enabled: ['swarm', 'tasks', 'flywheel', 'models', 'diff', 'views'] };
      const stillDef = await directMod.swarmDirectFetch(mkClient('human:alice'), '/api/brief');
      assert.equal((await stillDef!.text()).includes('flywheel_binding:b1'), false, 'enabled flywheel must stay out of default Brief');
      const cfgRes = await directMod.swarmDirectFetch(mkClient('human:alice', ['flywheel']), '/api/brief');
      assert.ok((await cfgRes!.text()).includes('flywheel_binding:b1'), 'config briefSources flywheel must appear');
      const optRes = await directMod.swarmDirectFetch(mkClient('human:alice'), '/api/brief?sources=flywheel,ext_loop');
      const optText = await optRes!.text();
      assert.ok(optText.includes('flywheel_binding:b1'), 'opted-in flywheel must appear');
      assert.ok(optText.includes('ext-1'), 'opted-in plugin contributor must appear');
    } finally {
      if (hadBoot) g['__impBootPlugins'] = prevBoot;
      else delete g['__impBootPlugins'];
      unreg();
    }

    // 3. Canonical snooze/dismiss via POST /api/brief/actions (0 writes to state:*:swarm.brief.*).
    const postAct = (payload: Record<string, unknown>) =>
      directMod.swarmDirectFetch(mkClient(), '/api/brief/actions', { method: 'POST', body: JSON.stringify(payload) });
    assert.equal((await postAct({ action: 'dismiss', item_id: 'task-chat' }))?.status, 200);
    const disPatch = ((commits.at(-1)!['ops'] as Array<Record<string, unknown>>)[0]!['PatchNode']) as { id: string; patch: Record<string, unknown> };
    assert.equal(disPatch.id, 'task-chat');
    assert.equal(disPatch.patch['dismissed_rev'], 4, 'dismissed_rev must be V + 1');
    assert.equal(auxMod.isNoticeDismissed({ dismissed_at_ms: 1000, dismissed_rev: 4 }, 4), true);
    assert.equal(auxMod.isNoticeDismissed({ dismissed_at_ms: 1000, dismissed_rev: 4 }, 5), false);
    assert.equal(auxMod.isNoticeDismissed({ dismissed_at_ms: 1000, dismissed_rev: 4, stage_entered_ms: 1001 }, 4), false);

    assert.equal((await postAct({ action: 'snooze', item_id: 'inb-chat', until_ms: NOW + 30_000 }))?.status, 200);
    assert.equal((await postAct({ action: 'dismiss', item_id: 'inb-chat', reason: 'not needed' }))?.status, 200);
    assert.equal((await postAct({ action: 'dismiss', item_id: 'flywheel_binding:b1' }))?.status, 200);
    assert.equal((await postAct({ action: 'dismiss', item_id: 'cos:draft:a:d1' }))?.status, 200);
    assert.equal((await postAct({ action: 'dismiss', item_id: 'cos:commitment:a:c1' }))?.status, 200);
    assert.equal(JSON.stringify(commits).includes('swarm.brief.'), false, 'ZERO writes to state:*:swarm.brief.*');

    // 4. Linked-decision guard on POST /api/nodes/:id/waiting.
    const beforeWait = commits.length;
    const bare = await directMod.swarmDirectFetch(mkClient(), '/api/nodes/msg-linked/waiting', {
      method: 'POST', body: JSON.stringify({ remove: ['human:alice'] }),
    });
    assert.equal(bare?.status, 409);
    assert.equal(((await bare!.json()) as { decision_id: string }).decision_id, 'inb-chat');
    assert.equal(commits.length, beforeWait);

    const botClr = await directMod.swarmDirectFetch(mkClient('agent:lead'), '/api/nodes/msg-linked/waiting', {
      method: 'POST', body: JSON.stringify({ remove: ['human:alice'], cancel_linked_decision: true, reason: 'no' }),
    });
    assert.equal(botClr?.status, 403);

    const humClr = await directMod.swarmDirectFetch(mkClient('human:alice'), '/api/nodes/msg-linked/waiting', {
      method: 'POST', body: JSON.stringify({ remove: ['human:alice'], cancel_linked_decision: true, reason: 'resolved offline' }),
    });
    assert.equal(humClr?.status, 200);
    assert.ok(JSON.stringify(commits.at(-1)).includes('decision.closed'));

    // 5. PATCH /api/tasks/:id syncs body.status and status:* tag together and preserves owner.
    const pt = await directMod.swarmDirectFetch(mkClient('human:bob'), '/api/tasks/task-chat', {
      method: 'PATCH', body: JSON.stringify({ status: 'done' }),
    });
    assert.equal(pt?.status, 200);
    const ptPut = ((commits.at(-1)!['ops'] as Array<Record<string, unknown>>)[0]!['PutNode']) as { owner?: string; tags: string[]; body: Record<string, unknown> };
    assert.equal(ptPut.owner, 'human:alice');
    assert.equal(ptPut.body['status'], 'done');
    assert.ok(ptPut.tags.includes('status:done'));
    assert.equal(ptPut.tags.includes('status:blocked'), false);

    // 6. P2 guards: non-chat source_view excluded; node:-prefixed decision_id & terminal status:* tag handled.
    assert.equal(briefSrc.isUserChatTask({
      id: 'task-from-tasks-view', owner: 'human:alice', tags: ['task', 'channel:ops'],
      body: { created_by: 'human:alice', channel: 'ops', source_view: 'tasks' }, version: 1, updatedAt: NOW, outEdges: [],
    }), false);
    nodes.set('msg-prefixed', { id: 'msg-prefixed', owner: 'agent:lead', tags: ['message', 'waiting:human:alice'], body: { decision_id: 'node:inb-chat' }, version: 1, updated_at: NOW });
    assert.equal((await directMod.swarmDirectFetch(mkClient(), '/api/nodes/msg-prefixed/waiting', { method: 'POST', body: JSON.stringify({ remove: ['human:alice'] }) }))?.status, 409);
    nodes.set('inb-term', { id: 'inb-term', owner: 'agent:lead', tags: ['inbox', 'decision:v1', 'status:resolved'], body: { status: 'pending', decision_status: 'open', metadata: { message_id: 'node:msg-term' } }, version: 2, updated_at: NOW });
    nodes.set('msg-term', { id: 'msg-term', owner: 'agent:lead', tags: ['message', 'waiting:human:alice'], body: { decision_id: 'node:inb-term' }, version: 1, updated_at: NOW });
    assert.equal((await directMod.swarmDirectFetch(mkClient(), '/api/nodes/msg-term/waiting', { method: 'POST', body: JSON.stringify({ remove: ['human:alice'] }) }))?.status, 200);
  });

  it('task-7493: blocks exogenous sources by default, projects Active rows, supports ?sources=none, and clears Needs you bidirectionally between Brief and Chat', async () => {
    const NOW = Date.now();
    const nodes = new Map<string, Record<string, unknown>>([
      // Active chat tasks (sorted: in_progress -> in_review -> todo); parked/deferred/container excluded.
      ['task-todo', { id: 'task-todo', owner: 'agent:w3', tags: ['task', 'status:todo', 'channel:ops'], body: { title: 'Archive snapshots', status: 'todo', priority: 3, created_by: 'human:alice', thread_id: 'msg-todo', channel: 'ops', updated_at_ms: NOW - 9000 }, version: 1, updated_at: NOW - 9000 }],
      ['task-run', { id: 'task-run', owner: 'agent:w1', tags: ['task', 'status:in_progress', 'channel:main'], body: { title: 'Retry backoff', active_form: 'Running stress suite', status: 'in_progress', priority: 1, created_by: 'human:alice', thread_id: 'msg-run', channel: 'main', updated_at_ms: NOW - 2000 }, version: 2, updated_at: NOW - 2000 }],
      ['task-rev', { id: 'task-rev', owner: 'agent:w2', tags: ['task', 'status:in_review', 'channel:design'], body: { title: 'Shortcut hints', status: 'in_review', priority: 2, created_by: 'human:alice', channel: 'design', updated_at_ms: NOW - 4000 }, version: 1, updated_at: NOW - 4000 }],
      ['task-parked', { id: 'task-parked', owner: 'agent:w4', tags: ['task', 'status:todo', 'parked', 'channel:main'], body: { title: 'Parked item', status: 'todo', created_by: 'human:alice', thread_id: 'msg-p', channel: 'main' }, version: 1, updated_at: NOW - 1000 }],
      ['task-def', { id: 'task-def', owner: 'agent:w4', tags: ['task', 'status:in_progress', 'channel:main'], body: { title: 'Deferred item', status: 'in_progress', snoozed_until_ms: NOW + 60_000, created_by: 'human:alice', thread_id: 'msg-d', channel: 'main' }, version: 1, updated_at: NOW - 1000 }],
      // Exogenous tasks (blocked by default without hardcoding connector names).
      ['task-slack', { id: 'task-slack', owner: 'human:alice', tags: ['task', 'status:blocked', 'source:slack', 'channel:ops'], body: { title: 'Slack ping', status: 'blocked', source: 'slack', created_by: 'human:alice', thread_id: 'sl-1', channel: 'ops' }, version: 1, updated_at: NOW - 500 }],
      ['task-bridge', { id: 'task-bridge', owner: 'human:alice', tags: ['task', 'status:in_progress', 'origin:ext_bridge', 'channel:ops'], body: { title: 'Bridge task', status: 'in_progress', created_by: 'human:alice', thread_id: 'br-1', channel: 'ops' }, version: 1, updated_at: NOW - 500 }],
      // Chat task waiting on human directly (for Chat -> Brief clear).
      ['task-wait', { id: 'task-wait', owner: 'agent:lead', tags: ['task', 'status:in_progress', 'waiting:human:alice', 'channel:main'], body: { title: 'Confirm format', status: 'in_progress', created_by: 'human:alice', thread_id: 'msg-wait', channel: 'main' }, version: 1, updated_at: NOW - 3000 }],
      // Chat task + canonical decision:v1 linked to Chat message with waiting:human:alice (for Brief -> Chat clear).
      ['task-dec-1', { id: 'task-dec-1', owner: 'human:alice', tags: ['task', 'status:in_progress', 'channel:main'], body: { title: 'Rollout window', status: 'in_progress', created_by: 'human:alice', origin_message_id: 'msg-dec-1', thread_id: 'msg-dec-1', channel: 'main' }, version: 1, updated_at: NOW - 1500 }],
      ['inb-dec-1', { id: 'inb-dec-1', owner: 'agent:lead', tags: ['inbox', 'status:pending', 'decision:v1', 'waiting:human:alice'], body: { title: 'Pick window', status: 'pending', inbox_kind: 'decision_request', decision_status: 'open', task_id: 'task-dec-1', thread_id: 'msg-dec-1', metadata: { message_id: 'msg-dec-1' }, decision_packet: { headline: 'Pick window', options: [{ id: 'am', label: 'Morning', door: 'two_way' }] } }, version: 2, updated_at: NOW - 1500 }],
      ['msg-dec-1', { id: 'msg-dec-1', owner: 'agent:lead', tags: ['message', 'waiting:human:alice', 'attention:human:alice', 'channel:main'], body: { text: 'Pick window?', decision_id: 'inb-dec-1', channel: 'main' }, version: 3, updated_at: NOW - 1500 }],
      // Second decision:v1 linked to Chat message (for Chat -> Brief cancel_linked_decision clear).
      ['task-dec-2', { id: 'task-dec-2', owner: 'human:alice', tags: ['task', 'status:in_progress', 'channel:main'], body: { title: 'Pick schema', status: 'in_progress', created_by: 'human:alice', origin_message_id: 'msg-dec-2', thread_id: 'msg-dec-2', channel: 'main' }, version: 1, updated_at: NOW - 1200 }],
      ['inb-dec-2', { id: 'inb-dec-2', owner: 'agent:lead', tags: ['inbox', 'status:pending', 'decision:v1', 'waiting:human:alice'], body: { title: 'Pick schema', status: 'pending', inbox_kind: 'decision_request', decision_status: 'open', task_id: 'task-dec-2', thread_id: 'msg-dec-2', metadata: { message_id: 'msg-dec-2' }, decision_packet: { headline: 'Pick schema', options: [{ id: 'v2', label: 'V2', door: 'two_way' }] } }, version: 1, updated_at: NOW - 1200 }],
      ['msg-dec-2', { id: 'msg-dec-2', owner: 'agent:lead', tags: ['message', 'waiting:human:alice', 'channel:main'], body: { text: 'Pick schema?', decision_id: 'inb-dec-2', channel: 'main' }, version: 1, updated_at: NOW - 1200 }],
    ]);
    let seq = 1;
    const commits: Array<Record<string, unknown>> = [];
    const applyOps = (ops: Array<Record<string, unknown>>) => {
      for (const op of ops) {
        const put = op['PutNode'] as { id: string; tags?: string[]; body?: Record<string, unknown>; owner?: string } | undefined;
        if (put) {
          const cur = nodes.get(put.id);
          nodes.set(put.id, { ...cur, id: put.id, owner: put.owner ?? cur?.['owner'], tags: put.tags ?? cur?.['tags'] ?? [], body: put.body ?? cur?.['body'] ?? {}, version: Number(cur?.['version'] ?? 0) + 1, updated_at: NOW });
        }
        const patch = op['PatchNode'] as { id: string; patch: Record<string, unknown> } | undefined;
        if (patch && nodes.has(patch.id)) {
          const cur = nodes.get(patch.id)!;
          nodes.set(patch.id, { ...cur, body: { ...(cur['body'] as Record<string, unknown>), ...patch.patch }, version: Number(cur['version']) + 1 });
        }
        const rm = op['RemoveTags'] as { id: string; tags: string[] } | undefined;
        if (rm && nodes.has(rm.id)) {
          const cur = nodes.get(rm.id)!;
          nodes.set(rm.id, { ...cur, tags: (cur['tags'] as string[]).filter((t) => !rm.tags.includes(t)), version: Number(cur['version']) + 1 });
        }
        const add = op['AddTags'] as { id: string; tags: string[] } | undefined;
        if (add && nodes.has(add.id)) {
          const cur = nodes.get(add.id)!;
          nodes.set(add.id, { ...cur, tags: [...new Set([...(cur['tags'] as string[]), ...add.tags])], version: Number(cur['version']) + 1 });
        }
      }
    };
    const client = {
      baseUrl: '/stores/s1',
      directStore: { mode: 'direct' as const, storeBaseUrl: '/stores/s1', storeId: 's1', principal: 'human:alice' },
      async fetch(u: string, init?: RequestInit) {
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : {};
        if (u.endsWith('/api/v1/query')) {
          const q = (body['query'] ?? {}) as Record<string, unknown>;
          const tag = String(q['tag'] ?? '');
          const reqTags = Array.isArray(q['require_tags']) ? q['require_tags'] as string[] : [];
          const items = [...nodes.values()]
            .filter((n) => { const ts = n['tags'] as string[]; return ts.includes(tag) && reqTags.every((rt) => ts.includes(rt)); })
            .map((node) => ({ node, out_edges: [] }));
          return new Response(JSON.stringify({ result: { items, exhausted: true } }), { status: 200, headers: { 'x-imp-store-seq': String(seq) } });
        }
        if (u.endsWith('/api/v1/read')) {
          const rd = (body['read'] ?? {}) as Record<string, unknown>;
          if (rd['Node']) return new Response(JSON.stringify({ result: { Node: nodes.get((rd['Node'] as { id: string }).id) ?? null } }), { status: 200 });
          if (rd['Edges']) return new Response(JSON.stringify({ result: { Edges: [] } }), { status: 200 });
          if (rd['Snapshot']) {
            const reads = (rd['Snapshot'] as { reads: Array<Record<string, unknown>> }).reads;
            const results = reads.map((r) => r['Node'] ? { Node: nodes.get((r['Node'] as { id: string }).id) ?? null } : { Edges: [] });
            return new Response(JSON.stringify({ result: { Snapshot: { results } } }), { status: 200 });
          }
        }
        if (u.endsWith('/api/v1/commit')) {
          commits.push(body);
          applyOps((body['ops'] ?? []) as Array<Record<string, unknown>>);
          return new Response(JSON.stringify({ ok: true, head_seq: ++seq }), { status: 200 });
        }
        return new Response('{}', { status: 404 });
      },
    };
    const getBrief = async (qs = '') => (await (await directMod.swarmDirectFetch(client, `/api/brief${qs}`))!.json()) as import('../brief.ts').BriefSnapshot;
    const getWaitingIds = async () => ((await (await directMod.swarmDirectFetch(client, '/api/waiting'))!.json()) as { items: Array<{ id: string }> }).items.map((x) => x.id).sort();

    // 1. Default Brief: strictly chat_tasks; exogenous slack & ext_bridge excluded; Active sorted & excludes parked/deferred/covered.
    const b0 = await getBrief();
    assert.deepEqual(b0.sources, ['chat_tasks']);
    assert.equal(b0.plugins.flywheel, false);
    assert.deepEqual(b0.decide.map((d) => d.id).sort(), ['decision:inbox:inb-dec-1', 'decision:inbox:inb-dec-2', 'decision:task:task-wait']);
    assert.equal(b0.decide_count, 3);
    assert.deepEqual(b0.active?.map((a) => a.id), ['task-run', 'task-rev', 'task-todo']);
    assert.equal(b0.active?.[0]?.route, '/?view=chat&thread=msg-run&channel=main');
    assert.equal(b0.active?.[0]?.note, 'Running stress suite');
    assert.equal(b0.active?.[1]?.route, '/?view=tasks&task=task-rev');

    // 2. Opting into slack surfaces task-slack; ?sources=none and ?sources= clear everything.
    const bSlack = await getBrief('?sources=chat_tasks,slack');
    assert.ok(bSlack.decide.some((d) => d.id === 'blocked:task:task-slack'));
    assert.equal(bSlack.active?.some((a) => a.id === 'task-bridge'), false);
    for (const emptyQs of ['?sources=none', '?sources=']) {
      const bNone = await getBrief(emptyQs);
      assert.deepEqual(bNone.sources, []);
      assert.equal(bNone.decide_count, 0);
      assert.equal(bNone.active, undefined);
    }

    // 3. Brief -> Chat: answering inb-dec-1 atomically clears waiting:human:alice on linked Chat message msg-dec-1.
    assert.deepEqual(await getWaitingIds(), ['msg-dec-1', 'msg-dec-2', 'task-wait']);
    const ansRes = await directMod.swarmDirectFetch(client, '/api/inbox/inb-dec-1/respond', {
      method: 'POST', body: JSON.stringify({ action: 'decide', option_id: 'am', expected_version: 2 }),
    });
    assert.equal(ansRes?.status, 200);
    const ansOps = commits.at(-1)!['ops'] as Array<Record<string, unknown>>;
    assert.ok(ansOps.some((o) => (o['EmitEvent'] as { kind?: string; target?: string } | undefined)?.kind === 'wait.resolved' && (o['EmitEvent'] as { target?: string }).target === 'msg-dec-1'));
    assert.deepEqual(await getWaitingIds(), ['msg-dec-2', 'task-wait']);
    const b1 = await getBrief();
    assert.equal(b1.decide.some((d) => d.id === 'decision:inbox:inb-dec-1'), false);
    assert.ok(b1.active?.some((a) => a.id === 'task-dec-1'), 'answered in-progress task moves cleanly into Active');

    // 4. Chat -> Brief: clearing wait on msg-dec-2 (with cancel_linked_decision) & task-wait clears Brief Waiting on you.
    const clrMsg = await directMod.swarmDirectFetch(client, '/api/nodes/msg-dec-2/waiting', {
      method: 'POST', body: JSON.stringify({ remove: ['human:alice'], cancel_linked_decision: true, reason: 'handled in chat' }),
    });
    assert.equal(clrMsg?.status, 200);
    const clrTask = await directMod.swarmDirectFetch(client, '/api/nodes/task-wait/waiting', {
      method: 'POST', body: JSON.stringify({ remove: ['human:alice'], reason: 'replied in chat' }),
    });
    assert.equal(clrTask?.status, 200);
    assert.deepEqual(await getWaitingIds(), []);
    const b2 = await getBrief();
    assert.equal(b2.decide_count, 0);
    assert.ok(b2.active?.some((a) => a.id === 'task-wait'));
    assert.ok(b2.active?.some((a) => a.id === 'task-dec-2'));
    assert.equal(JSON.stringify(commits).includes('swarm.brief.default'), false, 'zero writes to retired overlay silo');
  });

  it('sha256HexCanonicalJson matches @imp/core/commands.js on Object.prototype keys', async () => {
    const { sha256HexCanonicalJson: coreHash } = await import('@imp/core/commands.js');
    const payload = JSON.parse('{"b":2,"a":1,"__proto__":{"x":1},"constructor":1,"prototype":2,"toString":3,"valueOf":4,"hasOwnProperty":5}') as Record<string, unknown>;
    assert.equal(await directMod.sha256HexCanonicalJson(payload), await coreHash(payload));
    assert.equal(await directMod.sha256HexCanonicalJson(payload), await coreHash({ a: 1, b: 2 }));
  });

  it('task-7591: /api/models/catalog merges ready agent:lead plugin_setup models without collisions and drops disabled providers', async () => {
    let agyEnabled = true;
    const seenSetupMaxBytes: unknown[] = [];
    const client = {
      baseUrl: '/stores/s1',
      directStore: { mode: 'direct' as const, storeBaseUrl: '/stores/s1', storeId: 's1', principal: 'human:owner' },
      async fetch(p: string, init?: RequestInit): Promise<Response> {
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : {};
        if (p.endsWith('/api/v1/table_revs')) {
          return new Response(JSON.stringify({ revs: { models: 3 } }), { status: 200 });
        }
        if (p.endsWith('/api/v1/read')) {
          return new Response(JSON.stringify({
            result: {
              TableRows: [
                { columns: { id: { Text: 'shared-cat-1' }, display_name: { Text: 'Shared 1' }, provider: { Text: 'gemini' }, available: { Bool: true } }, version: 1 },
                { columns: { id: { Text: 'claude/stale' }, display_name: { Text: 'Stale' }, source_plugin: { Text: 'claude' }, available: { Bool: true } }, version: 1 },
              ],
            },
          }), { status: 200 });
        }
        if (p.endsWith('/api/v1/query')) {
          const tag = (body['query'] as { tag?: string } | undefined)?.tag;
          if (tag === 'agent_runtime') {
            return new Response(JSON.stringify({
              result: {
                items: [
                  { node: { id: 'agent_runtime:claude', owner: 'agent:agents', tags: ['agent_runtime'], body: { plugin_id: 'claude', models: ['claude/rt-stale'] }, version: 1, updated_at: 1 }, out_edges: [] },
                ],
                exhausted: true,
              },
            }), { status: 200 });
          }
          if (tag === 'plugin_setup') {
            seenSetupMaxBytes.push(body['max_body_bytes']);
            const mk = (id: string, owner: string, b: Record<string, unknown>) => ({
              node: { id, owner, tags: ['plugin_setup'], body: b, version: 1, updated_at: 1 },
              out_edges: [],
            });
            return new Response(JSON.stringify({
              result: {
                items: [
                  mk('plugin_setup:gemini', 'agent:lead', {
                    plugin: 'gemini', display_name: 'Gemini', enabled: true, state: 'ready', models_exposed: true,
                    models: [
                      { id: 'gemini/gemini-2.5-flash', label: 'Gemini 2.5 Flash', source: 'builtin', is_default: true },
                      { id: 'gemini/gemini-2.5-pro', label: 'Gemini 2.5 Pro', source: 'builtin' },
                    ],
                  }),
                  mk('plugin_setup:agy', 'agent:lead', {
                    plugin: 'agy', display_name: 'AGY', enabled: agyEnabled, state: 'ready', models_exposed: agyEnabled,
                    models: [
                      { id: 'agy/gemini-2.5-pro', label: 'Gemini 2.5 Pro', source: 'builtin' },
                      { id: 'agy/custom-1', label: 'custom-1', source: 'custom' },
                    ],
                  }),
                  mk('plugin_setup:claude', 'agent:lead', {
                    plugin: 'claude', display_name: 'Claude', enabled: false, state: 'ready', models_exposed: false,
                    models: [{ id: 'claude/sonnet', label: 'Claude Sonnet', source: 'builtin' }],
                  }),
                  mk('plugin_setup:muse', 'agent:lead', {
                    plugin: 'muse', display_name: 'Muse', enabled: true, state: 'needs_auth', models_exposed: false,
                    models: [{ id: 'muse/muse-spark-1.2', label: 'Muse Spark 1.2', source: 'builtin' }],
                  }),
                  mk('plugin_setup:opencode', 'agent:peer', {
                    plugin: 'opencode', display_name: 'OpenCode', enabled: true, state: 'ready', models_exposed: true,
                    models: [{ id: 'opencode/spoofed', label: 'Spoofed', source: 'custom' }],
                  }),
                  mk('plugin_setup:codex', 'agent:lead', {
                    plugin: 'other', enabled: true, state: 'ready',
                    models: [{ id: 'codex/mismatch', label: 'Mismatch', source: 'custom' }],
                  }),
                  mk('plugin_setup:acp', 'agent:lead', { body_truncated: true, body_bytes: 99999 }),
                ],
                exhausted: true,
              },
            }), { status: 200 });
          }
        }
        return new Response(JSON.stringify({ error: `unexpected ${p}` }), { status: 404 });
      },
    } as unknown as Parameters<typeof directMod.swarmDirectFetch>[0];

    const r1 = await directMod.swarmDirectFetch(client, '/api/models/catalog');
    assert.equal(r1?.status, 200);
    assert.deepEqual(seenSetupMaxBytes, [1_048_576]);
    const j1 = await r1!.json() as { models: Array<{ id: string; provider?: string; source_plugin: string }> };
    assert.deepEqual(
      j1.models.map((m) => [m.id, m.provider, m.source_plugin]),
      [
        ['shared-cat-1', 'gemini', 'models'],
        ['gemini/gemini-2.5-flash', 'Gemini', 'gemini'],
        ['gemini/gemini-2.5-pro', 'Gemini', 'gemini'],
        ['agy/gemini-2.5-pro', 'AGY', 'agy'],
        ['agy/custom-1', 'AGY', 'agy'],
      ],
    );

    // Disabling agy immediately removes its models while keeping gemini and shared models table rows.
    agyEnabled = false;
    const r2 = await directMod.swarmDirectFetch(client, '/api/models/catalog');
    const j2 = await r2!.json() as { models: Array<{ id: string }> };
    assert.deepEqual(j2.models.map((m) => m.id), [
      'shared-cat-1',
      'gemini/gemini-2.5-flash',
      'gemini/gemini-2.5-pro',
    ]);
  });

  it('task-1059: allowBriefInbox admits store_reply metadata.source swarm.reply only for chat-native tasks without bypassing Flywheel/CoS/unbound policy', async () => {
    const briefSrc = await import('../brief_sources.ts');
    const NOW = Date.now();
    const mkDecision = (
      id: string,
      source: string,
      extra: Record<string, unknown> = {},
    ): Record<string, unknown> => ({
      id,
      owner: 'agent:lead',
      tags: ['inbox', 'status:pending', 'decision:v1', 'waiting:human:alice'],
      body: {
        title: `Decision ${id}`,
        status: 'pending',
        inbox_kind: 'decision_request',
        decision_status: 'open',
        metadata: { source, message_id: `msg-${id}` },
        decision_packet: { headline: `Decide ${id}`, options: [{ id: 'a', label: 'A', door: 'two_way' }] },
        ...extra,
      },
      version: 1,
      updated_at: NOW - 100,
    });

    const nodes = new Map<string, Record<string, unknown>>([
      ['task-chat', { id: 'task-chat', owner: 'human:alice', tags: ['task', 'status:needs_decision', 'channel:ops'], body: { title: 'Chat task', status: 'needs_decision', created_by: 'human:alice', origin_message_id: 'msg-chat', thread_id: 'msg-chat', channel: 'ops' }, version: 1, updated_at: NOW - 500 }],
      ['task-fw-tag', { id: 'task-fw-tag', owner: 'human:alice', tags: ['task', 'status:needs_decision', 'flywheel', 'channel:ops'], body: { title: 'FW tagged task', status: 'needs_decision', created_by: 'human:alice', origin_message_id: 'msg-fw1' }, version: 1, updated_at: NOW - 400 }],
      ['task-fw-ch', { id: 'task-fw-ch', owner: 'human:alice', tags: ['task', 'status:needs_decision', 'channel:imp::flywheel'], body: { title: 'FW channel task', status: 'needs_decision', created_by: 'human:alice', origin_message_id: 'msg-fw2', channel: 'imp::flywheel' }, version: 1, updated_at: NOW - 350 }],
      ['task-cos', { id: 'task-cos', owner: 'human:alice', tags: ['task', 'status:needs_decision', 'cos', 'channel:ops'], body: { title: 'CoS task', status: 'needs_decision', created_by: 'human:alice', origin_message_id: 'msg-cos' }, version: 1, updated_at: NOW - 300 }],
      // (a) swarm.reply gating a user-from-chat task or linked to a chat thread -> admitted under default ['chat_tasks'].
      ['inb-reply-chat', mkDecision('inb-reply-chat', 'swarm.reply', { task_id: 'task-chat', thread_id: 'msg-chat' })],
      ['inb-reply-thread', mkDecision('inb-reply-thread', 'swarm.reply', { thread_id: 'msg-chat-2', channel: 'main' })],
      ['inb-reply-thread-fw-ch', mkDecision('inb-reply-thread-fw-ch', 'swarm.reply', { thread_id: 'msg-fw-3', channel: 'imp::flywheel' })],
      ['inb-reply-thread-cos-ch', mkDecision('inb-reply-thread-cos-ch', 'swarm.reply', { thread_id: 'msg-cos-3', channel: 'cos' })],
      // (b) swarm.reply pointing at flywheel-tagged, channel:imp::flywheel, CoS task, or CoS draft -> excluded under ['chat_tasks'].
      ['inb-reply-fw-tag', mkDecision('inb-reply-fw-tag', 'swarm.reply', { task_id: 'task-fw-tag' })],
      ['inb-reply-fw-ch', mkDecision('inb-reply-fw-ch', 'swarm.reply', { task_id: 'task-fw-ch' })],
      ['inb-reply-cos-task', mkDecision('inb-reply-cos-task', 'swarm.reply', { task_id: 'task-cos' })],
      ['inb-reply-cos-draft', mkDecision('inb-reply-cos-draft', 'swarm.reply', { task_id: 'task-chat', draft_id: 'cos:draft:a:d1' })],
      // (c) swarm.reply unbound (no task_id) -> excluded under ['chat_tasks'], admitted under ['inbox'].
      ['inb-reply-unbound', mkDecision('inb-reply-unbound', 'swarm.reply')],
      // (d) non-allowlisted swarm.* / cos.draft sources even on a chat task -> excluded under ['chat_tasks'].
      ['inb-swarm-other', mkDecision('inb-swarm-other', 'swarm.other', { task_id: 'task-chat' })],
      ['inb-swarm-cron', mkDecision('inb-swarm-cron', 'swarm.cron', { task_id: 'task-chat' })],
      ['inb-cos-draft-src', mkDecision('inb-cos-draft-src', 'cos.draft', { task_id: 'task-chat' })],
    ]);

    const chatOnly = new Set(['chat_tasks']);
    const emptySources = new Set<string>();
    const inboxOnly = new Set(['inbox']);
    const chatTaskIds = new Set(['task-chat']);
    const asRaw = (id: string) => ({ ...(nodes.get(id)!), outEdges: [] }) as unknown as Parameters<typeof briefSrc.allowBriefInbox>[2];

    // Direct allowBriefInbox contract checks.
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-reply-chat'), 'decision', 'swarm.reply', 'task-chat', '', ''), true);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-reply-thread'), 'decision', 'swarm.reply', '', '', 'msg-chat-2'), true);
    assert.equal(briefSrc.allowBriefInbox(emptySources, chatTaskIds, asRaw('inb-reply-thread'), 'decision', 'swarm.reply', '', '', 'msg-chat-2'), false);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-reply-thread-fw-ch'), 'decision', 'swarm.reply', '', '', 'msg-fw-3'), false);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-reply-thread-cos-ch'), 'decision', 'swarm.reply', '', '', 'msg-cos-3'), false);
    assert.equal(briefSrc.allowBriefInbox(emptySources, chatTaskIds, asRaw('inb-reply-chat'), 'decision', 'swarm.reply', 'task-chat', '', ''), false);
    assert.equal(briefSrc.allowBriefInbox(inboxOnly, chatTaskIds, asRaw('inb-reply-chat'), 'decision', 'swarm.reply', 'task-chat', '', ''), true);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-reply-fw-tag'), 'decision', 'swarm.reply', 'task-fw-tag', '', ''), false);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-reply-fw-ch'), 'decision', 'swarm.reply', 'task-fw-ch', '', ''), false);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-reply-cos-task'), 'decision', 'swarm.reply', 'task-cos', '', ''), false);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-reply-cos-draft'), 'decision', 'swarm.reply', 'task-chat', '', ''), false);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-reply-unbound'), 'decision', 'swarm.reply', '', '', ''), false);
    assert.equal(briefSrc.allowBriefInbox(emptySources, chatTaskIds, asRaw('inb-reply-unbound'), 'decision', 'swarm.reply', '', '', ''), false);
    assert.equal(briefSrc.allowBriefInbox(inboxOnly, chatTaskIds, asRaw('inb-reply-unbound'), 'decision', 'swarm.reply', '', '', ''), true);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-swarm-other'), 'decision', 'swarm.other', 'task-chat', '', ''), false);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-swarm-cron'), 'decision', 'swarm.cron', 'task-chat', '', ''), false);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-cos-draft-src'), 'decision', 'cos.draft', 'task-chat', '', ''), false);

    // End-to-end /api/brief read path through swarm_aux meta.source -> allowBriefInbox.
    const client = {
      baseUrl: '/stores/s1',
      directStore: { mode: 'direct' as const, storeBaseUrl: '/stores/s1', storeId: 's1', principal: 'human:alice' },
      async fetch(u: string, init?: RequestInit) {
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : {};
        if (u.endsWith('/api/v1/query')) {
          const q = (body['query'] ?? {}) as Record<string, unknown>;
          const tag = String(q['tag'] ?? '');
          const reqTags = Array.isArray(q['require_tags']) ? q['require_tags'] as string[] : [];
          const items = [...nodes.values()]
            .filter((n) => { const ts = n['tags'] as string[]; return ts.includes(tag) && reqTags.every((rt) => ts.includes(rt)); })
            .map((node) => ({ node, out_edges: [] }));
          return new Response(JSON.stringify({ result: { items, exhausted: true } }), { status: 200 });
        }
        if (u.endsWith('/api/v1/read')) {
          const rd = (body['read'] ?? {}) as Record<string, unknown>;
          if (rd['Node']) return new Response(JSON.stringify({ result: { Node: nodes.get((rd['Node'] as { id: string }).id) ?? null } }), { status: 200 });
          if (rd['Edges']) return new Response(JSON.stringify({ result: { Edges: [] } }), { status: 200 });
          if (rd['Snapshot']) {
            const reads = (rd['Snapshot'] as { reads: Array<Record<string, unknown>> }).reads;
            const results = reads.map((r) => r['Node'] ? { Node: nodes.get((r['Node'] as { id: string }).id) ?? null } : { Edges: [] });
            return new Response(JSON.stringify({ result: { Snapshot: { results } } }), { status: 200 });
          }
        }
        return new Response('{}', { status: 404 });
      },
    };
    const getBrief = async (qs = '') =>
      (await (await directMod.swarmDirectFetch(client, `/api/brief${qs}`))!.json()) as import('../brief.ts').BriefSnapshot;

    const bDefault = await getBrief();
    assert.deepEqual(bDefault.sources, ['chat_tasks']);
    assert.deepEqual(bDefault.decide.map((d) => d.id).sort(), ['decision:inbox:inb-reply-chat', 'decision:inbox:inb-reply-thread']);

    const bNone = await getBrief('?sources=none');
    assert.deepEqual(bNone.sources, []);
    assert.deepEqual(bNone.decide, []);

    const bInbox = await getBrief('?sources=inbox');
    assert.deepEqual(bInbox.sources, ['inbox']);
    assert.ok(bInbox.decide.some((d) => d.id === 'decision:inbox:inb-reply-chat'));
    assert.ok(bInbox.decide.some((d) => d.id === 'decision:inbox:inb-reply-unbound'));
    assert.equal(bInbox.decide.some((d) => d.id === 'decision:inbox:inb-reply-cos-draft'), false);
  });

  it('task-7684: allowBriefInbox surfaces standing lead and chat-thread tool_access_request prompts without leaking internal/flywheel/unbound noise', async () => {
    const briefSrc = await import('../brief_sources.ts');
    const NOW = Date.now();
    const mkBrokerPerm = (
      id: string,
      extraBody: Record<string, unknown> = {},
      extraTags: readonly string[] = [],
      owner = 'agent:lead',
    ): Record<string, unknown> => ({
      id,
      owner,
      tags: [
        'inbox',
        'decision:v1',
        'inbox_kind:decision_request',
        'status:pending',
        'attention:decision',
        'agent_session:asess-000001',
        'runtime:acp',
        ...extraTags,
      ],
      body: {
        inbox_kind: 'decision_request',
        status: 'pending',
        attention_reason: 'decision',
        blocked_kind: 'tool_access_request',
        decision_kind: 'approval',
        title: `Allow run_shell (${id})`,
        prompt: `Allow run_shell (${id})`,
        principal: owner,
        requested_by: owner,
        decision_status: 'open',
        decision_packet: {
          headline: `Allow run_shell (${id})`,
          options: [
            { id: 'allow_once', label: 'Allow once', door: 'one_way' },
            { id: 'deny', label: 'Deny', door: 'two_way' },
          ],
        },
        target_ref: 'asess-000001',
        interaction_id: `ix-${id}`,
        session_id: 'asess-000001',
        agent_id: 'lead-agy',
        runtime_id: 'acp',
        origin: 'agent:acp',
        metadata: {
          interaction_id: `ix-${id}`,
          interaction_kind: 'permission',
          session_id: 'asess-000001',
          agent_id: 'lead-agy',
          runtime_id: 'acp',
        },
        ...extraBody,
      },
      version: 1,
      updated_at: NOW - 100,
    });

    const nodes = new Map<string, Record<string, unknown>>([
      ['task-chat', { id: 'task-chat', owner: 'human:alice', tags: ['task', 'status:in_progress', 'channel:main'], body: { title: 'Chat task', status: 'in_progress', created_by: 'human:alice', origin_message_id: 'msg-chat', thread_id: 'msg-chat', channel: 'main' }, version: 1, updated_at: NOW - 500 }],
      ['task-fw', { id: 'task-fw', owner: 'human:alice', tags: ['task', 'status:in_progress', 'flywheel', 'channel:ops'], body: { title: 'FW task', status: 'in_progress', created_by: 'human:alice', origin_message_id: 'msg-fw' }, version: 1, updated_at: NOW - 400 }],
      // Admitted under default ['chat_tasks']:
      ['inb-lead-agy', mkBrokerPerm('inb-lead-agy')],
      ['inb-lead-plugin-host', mkBrokerPerm('inb-lead-plugin-host', { agent_id: 'lead', metadata: { interaction_kind: 'permission', agent_id: 'lead' } }, [], 'agent:agents')],
      ['inb-worker-thread', mkBrokerPerm('inb-worker-thread', { agent_id: 'worker-docs', thread_id: 'msg-123', metadata: { interaction_kind: 'permission', agent_id: 'worker-docs' } }, [], 'agent:worker-docs')],
      ['inb-worker-channel', mkBrokerPerm('inb-worker-channel', { agent_id: 'worker-docs', channel: 'main', metadata: { interaction_kind: 'permission', agent_id: 'worker-docs' } }, ['channel:main'], 'agent:worker-docs')],
      ['inb-aod-lead', {
        id: 'inb-aod-lead',
        owner: 'agent:lead',
        tags: ['inbox', 'status:pending', 'inbox_kind:tool_access_request'],
        body: { kind: 'tool_access_request', inbox_kind: 'tool_access_request', blocked_kind: 'tool_access_request', status: 'pending', principal: 'agent:lead', tool: 'net', title: 'Allow net' },
        version: 1,
        updated_at: NOW - 90,
      }],
      ['inb-aod-chat-task', {
        id: 'inb-aod-chat-task',
        owner: 'agent:worker-1',
        tags: ['inbox', 'status:pending', 'inbox_kind:agent_permission'],
        body: { inbox_kind: 'agent_permission', status: 'pending', principal: 'agent:worker-1', task_id: 'task-chat', title: 'Allow exec on chat task' },
        version: 1,
        updated_at: NOW - 80,
      }],
      // Rejected under default ['chat_tasks']:
      ['inb-lead-question', mkBrokerPerm('inb-lead-question', { blocked_kind: 'input_request', decision_kind: 'choice', metadata: { interaction_kind: 'question', agent_id: 'lead-agy' } })],
      ['inb-lead-fw-task', mkBrokerPerm('inb-lead-fw-task', { task_id: 'task-fw' })],
      ['inb-lead-fw-tag', mkBrokerPerm('inb-lead-fw-tag', {}, ['flywheel'])],
      ['inb-lead-fw-ch', mkBrokerPerm('inb-lead-fw-ch', { channel: 'imp::flywheel', thread_id: 'msg-fw' }, ['channel:imp::flywheel'])],
      ['inb-lead-cos-ch', mkBrokerPerm('inb-lead-cos-ch', { channel: 'cos', thread_id: 'msg-cos' })],
      ['inb-fw-agent', mkBrokerPerm('inb-fw-agent', { agent_id: 'flywheel-runner', thread_id: 'msg-9', metadata: { agent_id: 'flywheel-runner' } })],
      ['inb-lead-fw-actor', mkBrokerPerm('inb-lead-fw-actor', { agent_id: 'lead-flywheel', metadata: { agent_id: 'lead-flywheel' } })],
      ['inb-cos-owner', mkBrokerPerm('inb-cos-owner', { thread_id: 'msg-10' }, [], 'agent:cos')],
      ['inb-sys-actor', mkBrokerPerm('inb-sys-actor', { thread_id: 'msg-11' }, [], 'system:cron')],
      ['inb-worker-unbound', mkBrokerPerm('inb-worker-unbound', { agent_id: 'worker-bg', metadata: { agent_id: 'worker-bg' } })],
      ['inb-human-lead', {
        id: 'inb-human-lead',
        owner: 'human:lead',
        tags: ['inbox', 'status:pending', 'inbox_kind:tool_access_request'],
        body: { inbox_kind: 'tool_access_request', status: 'pending', principal: 'human:lead', title: 'Not an agent' },
        version: 1,
        updated_at: NOW - 70,
      }],
      ['inb-ext-src', mkBrokerPerm('inb-ext-src', { metadata: { source: 'swarm.cron', agent_id: 'lead-agy' } })],
      ['inb-ext-origin', mkBrokerPerm('inb-ext-origin', { origin: 'ext_bridge' })],
      ['inb-ext-tag', mkBrokerPerm('inb-ext-tag', {}, ['source:slack'])],
      ['inb-synthetic', mkBrokerPerm('inb-synthetic', { synthetic: true })],
      ['inb-aod-fw-task', {
        id: 'inb-aod-fw-task',
        owner: 'agent:lead',
        tags: ['inbox', 'status:pending', 'inbox_kind:tool_access_request'],
        body: { inbox_kind: 'tool_access_request', status: 'pending', principal: 'agent:lead', task_id: 'task-fw', title: 'FW AoD' },
        version: 1,
        updated_at: NOW - 60,
      }],
      ['inb-elev-unbound', {
        id: 'inb-elev-unbound',
        owner: 'agent:lead',
        tags: ['inbox', 'status:pending', 'inbox_kind:elevation_request'],
        body: { inbox_kind: 'elevation_request', status: 'pending', principal: 'agent:lead', title: 'Elevate' },
        version: 1,
        updated_at: NOW - 50,
      }],
    ]);

    const chatOnly = new Set(['chat_tasks']);
    const emptySources = new Set<string>();
    const chatTaskIds = new Set(['task-chat']);
    const asRaw = (id: string) => ({ ...(nodes.get(id)!), outEdges: [] }) as unknown as Parameters<typeof briefSrc.allowBriefInbox>[2];

    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-lead-agy'), 'decision', 'inbox', '', '', 'asess-000001'), true);
    assert.equal(briefSrc.allowBriefInbox(emptySources, chatTaskIds, asRaw('inb-lead-agy'), 'decision', 'inbox', '', '', 'asess-000001'), false);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-lead-plugin-host'), 'decision', 'inbox', '', '', 'asess-000001'), true);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-worker-thread'), 'decision', 'inbox', '', '', 'asess-000001'), true);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-worker-channel'), 'decision', 'inbox', '', '', 'asess-000001'), true);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-aod-lead'), 'approval', 'inbox', '', '', ''), true);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-aod-chat-task'), 'approval', 'inbox', 'task-chat', '', ''), true);

    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-lead-question'), 'decision', 'inbox', '', '', 'asess-000001'), false);
    const threadQuestion = {
      ...mkBrokerPerm('inb-lead-question-thread', {
        blocked_kind: 'input_request', decision_kind: 'choice', thread_id: 'msg-q1', channel: 'main',
        metadata: { interaction_kind: 'question', agent_id: 'lead-agy', thread_id: 'msg-q1' },
      }),
      outEdges: [],
    } as unknown as Parameters<typeof briefSrc.allowBriefInbox>[2];
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, threadQuestion, 'decision', 'inbox', '', '', 'asess-000001'), true);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-lead-fw-task'), 'decision', 'inbox', 'task-fw', '', 'asess-000001'), false);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-lead-fw-tag'), 'decision', 'inbox', '', '', 'asess-000001'), false);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-lead-fw-ch'), 'decision', 'inbox', '', '', 'asess-000001'), false);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-lead-cos-ch'), 'decision', 'inbox', '', '', 'asess-000001'), false);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-fw-agent'), 'decision', 'inbox', '', '', 'asess-000001'), false);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-lead-fw-actor'), 'decision', 'inbox', '', '', 'asess-000001'), false);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-cos-owner'), 'decision', 'inbox', '', '', 'asess-000001'), false);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-sys-actor'), 'decision', 'inbox', '', '', 'asess-000001'), false);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-worker-unbound'), 'decision', 'inbox', '', '', 'asess-000001'), false);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-human-lead'), 'approval', 'inbox', '', '', ''), false);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-ext-src'), 'decision', 'swarm.cron', '', '', 'asess-000001'), false);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-ext-origin'), 'decision', 'inbox', '', '', 'asess-000001'), false);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-ext-tag'), 'decision', 'inbox', '', '', 'asess-000001'), false);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-synthetic'), 'decision', 'inbox', '', '', 'asess-000001'), false);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-aod-fw-task'), 'approval', 'inbox', 'task-fw', '', ''), false);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, asRaw('inb-elev-unbound'), 'approval', 'inbox', '', '', ''), false);
    const wrapRaw = (n: Record<string, unknown>) => ({ ...n, outEdges: [] }) as unknown as Parameters<typeof briefSrc.allowBriefInbox>[2];
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, wrapRaw(mkBrokerPerm('inb-empty-origin', { origin: 'agent:' })), 'decision', 'inbox', '', '', 'asess-000001'), false);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, wrapRaw(mkBrokerPerm('inb-src-override', { source: 'github', metadata: { source: 'inbox', agent_id: 'lead-agy' } })), 'decision', 'inbox', '', '', 'asess-000001'), false);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, wrapRaw(mkBrokerPerm('inb-fw-prefix', { agent_id: 'lead-flywheel-2', metadata: { agent_id: 'lead-flywheel-2' } })), 'decision', 'inbox', '', '', 'asess-000001'), false);
    assert.equal(briefSrc.allowBriefInbox(chatOnly, chatTaskIds, wrapRaw({
      id: 'inb-tag-prec',
      owner: 'agent:lead',
      tags: ['inbox', 'status:pending', 'inbox_kind:tool_access_request'],
      body: { kind: 'inbox', status: 'pending', principal: 'agent:lead', title: 'Allow via tag' },
      version: 1,
      updated_at: NOW,
    }), 'approval', 'inbox', '', '', ''), true);

    // End-to-end /api/brief read path through swarm_aux -> allowBriefInbox.
    const client = {
      baseUrl: '/stores/s1',
      directStore: { mode: 'direct' as const, storeBaseUrl: '/stores/s1', storeId: 's1', principal: 'human:alice' },
      async fetch(u: string, init?: RequestInit) {
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : {};
        if (u.endsWith('/api/v1/query')) {
          const q = (body['query'] ?? {}) as Record<string, unknown>;
          const tag = String(q['tag'] ?? '');
          const reqTags = Array.isArray(q['require_tags']) ? q['require_tags'] as string[] : [];
          const items = [...nodes.values()]
            .filter((n) => { const ts = n['tags'] as string[]; return ts.includes(tag) && reqTags.every((rt) => ts.includes(rt)); })
            .map((node) => ({ node, out_edges: [] }));
          return new Response(JSON.stringify({ result: { items, exhausted: true } }), { status: 200 });
        }
        if (u.endsWith('/api/v1/read')) {
          const rd = (body['read'] ?? {}) as Record<string, unknown>;
          if (rd['Node']) return new Response(JSON.stringify({ result: { Node: nodes.get((rd['Node'] as { id: string }).id) ?? null } }), { status: 200 });
          if (rd['Edges']) return new Response(JSON.stringify({ result: { Edges: [] } }), { status: 200 });
        }
        return new Response('{}', { status: 404 });
      },
    };
    const getBrief = async (qs = '') =>
      (await (await directMod.swarmDirectFetch(client, `/api/brief${qs}`))!.json()) as {
        decide: ReadonlyArray<{ id: string; decision?: { options: ReadonlyArray<{ id: string }> } }>;
      };

    const bDefault = await getBrief();
    assert.deepEqual(bDefault.decide.map((d) => d.id).sort(), [
      'approval:inbox:inb-aod-chat-task',
      'approval:inbox:inb-aod-lead',
      'decision:inbox:inb-lead-agy',
      'decision:inbox:inb-lead-plugin-host',
      'decision:inbox:inb-worker-channel',
      'decision:inbox:inb-worker-thread',
    ]);
    const leadItem = bDefault.decide.find((d) => d.id === 'decision:inbox:inb-lead-agy');
    assert.deepEqual(leadItem?.decision?.options.map((o) => o.id), ['allow_once', 'deny']);

    const bNone = await getBrief('?sources=none');
    assert.deepEqual(bNone.decide, []);
  });
  it('hides disabled/hidden plugin channels from /api/channels while still excluding them from main feed (task-7622)', async () => {
    const nodes = new Map<string, Record<string, unknown>>([
      ['channel:ops', { id: 'channel:ops', owner: 'human:alice', tags: ['channel', 'user_channel', 'channel:ops'], body: { name: 'ops', label: 'ops', source: 'user' }, version: 1, updated_at: 10 }],
      ['channel:imp::flywheel', { id: 'channel:imp::flywheel', owner: 'store', tags: ['channel', 'plugin_channel', 'channel:imp::flywheel'], body: { name: 'imp::flywheel', label: 'imp::flywheel', plugin: 'flywheel', source: 'plugin', enabled: true, show_in_chat: true, visible: true }, version: 2, updated_at: 10 }],
      ['channel:imp::custom', { id: 'channel:imp::custom', owner: 'store', tags: ['channel', 'plugin_channel', 'channel:imp::custom'], body: { name: 'imp::custom', label: 'imp::custom', plugin: 'custom', source: 'plugin', enabled: true, show_in_chat: true, visible: true }, version: 1, updated_at: 10 }],
      ['channel:imp::quiet', { id: 'channel:imp::quiet', owner: 'store', tags: ['channel', 'plugin_channel', 'channel:imp::quiet'], body: { name: 'imp::quiet', label: 'imp::quiet', plugin: 'quiet', source: 'plugin', enabled: true, show_in_chat: false, visible: false }, version: 1, updated_at: 10 }],
    ]);
    const seenMsgExcludes: string[][] = [];
    const client = {
      baseUrl: '/stores/s1',
      directStore: { mode: 'direct' as const, storeBaseUrl: '/stores/s1', storeId: 's1', principal: 'human:alice' },
      async fetch(u: string, init?: RequestInit) {
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : {};
        if (u.endsWith('/api/v1/query')) {
          const q = (body['query'] ?? {}) as Record<string, unknown>;
          const tag = String(q['tag'] ?? '');
          if (tag === 'message') {
            const ex = (q['exclusion'] as { exclude_tags?: string[] } | undefined)?.exclude_tags ?? [];
            seenMsgExcludes.push(ex);
          }
          const items = [...nodes.values()]
            .filter((n) => (n['tags'] as string[]).includes(tag))
            .map((node) => ({ node, out_edges: [] }));
          return new Response(JSON.stringify({ result: { items, exhausted: true } }), { status: 200 });
        }
        if (u.endsWith('/api/v1/read')) {
          const rd = (body['read'] ?? {}) as Record<string, unknown>;
          if (rd['Node']) return new Response(JSON.stringify({ result: { Node: nodes.get((rd['Node'] as { id: string }).id) ?? null } }), { status: 200 });
          if (rd['Table']) return new Response(JSON.stringify({ result: { Table: { rows: [], version: 0 } } }), { status: 200 });
          return new Response(JSON.stringify({ result: { Edges: [] } }), { status: 200 });
        }
        return new Response('{}', { status: 404 });
      },
    };
    const g = globalThis as Record<string, unknown>;
    const hadBoot = Object.hasOwn(g, '__impBootPlugins');
    const prevBoot = g['__impBootPlugins'];
    try {
      g['__impBootPlugins'] = { enabled: [{ name: 'swarm' }], disabled: ['flywheel'] };
      const disJson = (await (await directMod.swarmDirectFetch(client, '/api/channels'))!.json()) as { channels: Array<{ id: string }> };
      assert.deepEqual(disJson.channels.map((c) => c.id), ['main', 'ops', 'imp::custom']);
      const fwGet = await directMod.swarmDirectFetch(client, '/api/channels/imp%3A%3Aflywheel');
      assert.equal(fwGet?.status, 404);
      const feedRes = await directMod.swarmDirectFetch(client, '/api/feed?channel=main');
      assert.equal(feedRes?.status, 200);
      assert.ok(seenMsgExcludes[0]?.includes('channel:imp::flywheel'), 'disabled plugin channel stays excluded from main feed');

      g['__impBootPlugins'] = { enabled: [{ name: 'swarm' }, { name: 'flywheel' }], disabled: [] };
      const enJson = (await (await directMod.swarmDirectFetch(client, '/api/channels'))!.json()) as { channels: Array<{ id: string }> };
      assert.deepEqual(enJson.channels.map((c) => c.id), ['main', 'ops', 'imp::flywheel', 'imp::custom']);
      const fwGetEn = await directMod.swarmDirectFetch(client, '/api/channels/imp%3A%3Aflywheel');
      assert.equal(fwGetEn?.status, 200);
    } finally {
      if (hadBoot) g['__impBootPlugins'] = prevBoot;
      else delete g['__impBootPlugins'];
    }
  });
  it('task-7621: /api/models/catalog surfaces default_model/providers & drops disabled models; agent create/update/model persist via CAS and sync lead via setup.models', async () => {
    const nodes = new Map<string, Record<string, unknown>>();
    nodes.set('plugin_setup:claude', {
      id: 'plugin_setup:claude',
      owner: 'agent:lead',
      tags: ['plugin_setup', 'system'],
      version: 1,
      updated_at: 100,
      body: {
        plugin: 'claude',
        display_name: 'Claude',
        sort_order: 10,
        enabled: true,
        state: 'ready',
        is_harness_provider: true,
        models_exposed: true,
        models: [
          { id: 'claude/sonnet', label: 'Claude Sonnet', source: 'builtin', is_default: true },
          { id: 'claude/opus', label: 'Claude Opus', source: 'builtin' },
          { id: 'claude/haiku', label: 'Claude Haiku', source: 'builtin', enabled: false },
        ],
      },
    });
    nodes.set('plugin_setup:gemini', {
      id: 'plugin_setup:gemini',
      owner: 'agent:lead',
      tags: ['plugin_setup', 'system'],
      version: 1,
      updated_at: 100,
      body: {
        plugin: 'gemini',
        display_name: 'Gemini',
        sort_order: 30,
        enabled: true,
        state: 'ready',
        is_harness_provider: true,
        models_exposed: true,
        models: [
          { id: 'gemini/gemini-2.5-flash', label: 'Gemini 2.5 Flash', source: 'builtin', is_default: true },
          { id: 'gemini/gemini-2.5-pro', label: 'Gemini 2.5 Pro', source: 'builtin', is_active_default: true },
        ],
      },
    });
    nodes.set('agent_runtime:claude', {
      id: 'agent_runtime:claude',
      owner: 'agent:lead',
      tags: ['agent_runtime'],
      version: 1,
      updated_at: 100,
      body: { plugin_id: 'claude', models: ['claude/sonnet', 'claude/haiku'] },
    });
    nodes.set('agent:lead', {
      id: 'agent:lead',
      owner: 'agent:lead',
      tags: ['actor', 'agent', 'role:lead', 'model:stale'],
      version: 5,
      updated_at: 200,
      body: {
        model: 'stale-top',
        spec: { role: 'lead', model: 'claude/sonnet', cwd: '/work' },
        meta: { status: 'idle', pid: 99, model: 'claude/sonnet' },
        endpoints: ['local://lead'],
        heartbeat_ms: 999,
      },
    });

    let seq = 10;
    const commits: Array<Record<string, unknown>> = [];
    const client = {
      baseUrl: '/stores/default',
      directStore: { mode: 'direct', storeBaseUrl: 'http://store.test/stores/default', storeId: 'default', principal: 'human:owner' },
      fetch: async (input: RequestInfo | URL, init?: RequestInit) => {
        const u = String(input);
        const body = typeof init?.body === 'string' && init.body ? JSON.parse(init.body) as Record<string, unknown> : {};
        if (u.endsWith('/api/auth/status')) {
          return new Response(JSON.stringify({ authenticated: true, principal: 'human:owner' }), { status: 200 });
        }
        if (u.endsWith('/api/v1/table_revs')) {
          return new Response(JSON.stringify({ revs: {} }), { status: 200 });
        }
        if (u.endsWith('/api/v1/query')) {
          const q = (body['query'] ?? {}) as { tag?: string };
          const items = [...nodes.values()]
            .filter((n) => (n['tags'] as string[]).includes(q.tag ?? ''))
            .map((node) => ({ node, out_edges: [] }));
          return new Response(JSON.stringify({ result: { items, exhausted: true } }), { status: 200 });
        }
        if (u.endsWith('/api/v1/read')) {
          const rd = (body['read'] ?? {}) as { Node?: { id: string } };
          if (rd.Node) {
            return new Response(JSON.stringify({ head_seq: seq, result: { Node: nodes.get(rd.Node.id) ?? null } }), { status: 200 });
          }
        }
        if (u.endsWith('/api/v1/commit')) {
          commits.push(body);
          seq += 1;
          const ops = (body['ops'] ?? []) as Array<Record<string, unknown>>;
          for (const op of ops) {
            if (op['PutNode']) {
              const pn = op['PutNode'] as { id: string; tags?: string[]; body: Record<string, unknown> };
              if (pn.id.startsWith('cmd:')) {
                const params = (pn.body['params'] ?? {}) as Record<string, unknown>;
                if (params['model'] === 'bad-model') {
                  nodes.set(pn.id, {
                    id: pn.id, owner: 'human:owner', tags: ['agent_command', 'status:failed'],
                    version: 2, updated_at: 300,
                    body: { ...pn.body, error: { code: 'E_INVALID', message: 'invalid model', details: { status: 422 } } },
                  });
                } else {
                  const p = String(params['plugin']);
                  const raw = String(params['model'] ?? '');
                  const canon = raw.startsWith(`${p}/`) ? raw : `${p}/${raw}`;
                  nodes.set(pn.id, {
                    id: pn.id, owner: 'human:owner', tags: ['agent_command', 'status:succeeded'],
                    version: 2, updated_at: 300,
                    body: { ...pn.body, result: { ok: true, plugin: p, action: params['action'], model: canon } },
                  });
                }
              } else {
                nodes.set(pn.id, { id: pn.id, owner: 'human:owner', tags: pn.tags ?? [], version: 1, updated_at: 300, body: pn.body });
              }
            }
          }
          return new Response(JSON.stringify({ ok: true, head_seq: seq }), { status: 200 });
        }
        return new Response('{}', { status: 404 });
      },
    } as unknown as import('@imp/core/host/client').ImpClient;

    // 1. Catalog excludes disabled claude/haiku (even from agent_runtime), prefers is_active_default, returns providers.
    const catRes = await directMod.swarmDirectFetch(client, '/api/models/catalog');
    assert.equal(catRes?.status, 200);
    const cat = await catRes!.json() as { models: Array<{ id: string }>; default_model: string; providers: Array<{ id: string; label: string }> };
    assert.equal(cat.default_model, 'gemini/gemini-2.5-pro');
    assert.deepEqual(cat.providers, [{ id: 'claude', label: 'Claude' }, { id: 'gemini', label: 'Gemini' }]);
    assert.equal(cat.models.some((m) => m.id === 'claude/haiku'), false);
    assert.ok(cat.models.some((m) => m.id === 'claude/opus'));

    // 2. POST /api/agents creates actor with CAS NodeVersion 0, NO offline tag, strips managed tags.
    const crRes = await directMod.swarmDirectFetch(client, '/api/agents', {
      method: 'POST',
      body: JSON.stringify({ id: 'worker-1', role: 'worker', model: 'claude/sonnet', host: 'h1', tags: ['rust', 'offline', 'role:admin'] }),
    });
    assert.equal(crRes?.status, 201);
    const cr = await crRes!.json() as { agent: Record<string, unknown> };
    assert.equal(cr.agent['model'], 'claude/sonnet');
    assert.equal(cr.agent['version'], 1);
    assert.deepEqual(cr.agent['spec'], { role: 'worker', keep_alive: false, model: 'claude/sonnet', host: 'h1' });
    const crTags = cr.agent['tags'] as string[];
    assert.equal(crTags.includes('offline'), false);
    assert.equal(crTags.includes('role:admin'), false);
    assert.ok(crTags.includes('rust') && crTags.includes('role:worker') && crTags.includes('host:h1'));
    assert.deepEqual(commits[0]!['preconditions'], [{ NodeVersion: { id: 'agent:worker-1', expected: 0 } }]);

    // 3. POST /api/agents/lead/model patches spec/meta/legacy model, strips model:stale, preserves endpoints/heartbeat,
    //    and dispatches setup.models set_default addressed to agent:lead (never agent:swarm).
    commits.length = 0;
    const lmRes = await directMod.swarmDirectFetch(client, '/api/agents/lead/model', {
      method: 'POST',
      body: JSON.stringify({ model: 'claude/opus' }),
    });
    assert.equal(lmRes?.status, 200);
    const lm = await lmRes!.json() as { agent: Record<string, unknown>; warning?: string };
    assert.equal(lm.warning, undefined);
    assert.equal(lm.agent['version'], 7);
    assert.equal(lm.agent['owner'], 'agent:lead');
    assert.equal(lm.agent['model'], 'claude/opus');
    assert.deepEqual(lm.agent['spec'], { role: 'lead', model: 'claude/opus', cwd: '/work' });
    assert.deepEqual(lm.agent['meta'], { status: 'idle', pid: 99, model: 'claude/opus' });
    assert.deepEqual(lm.agent['endpoints'], ['local://lead']);
    assert.equal(lm.agent['heartbeat_ms'], 999);
    assert.equal((lm.agent['tags'] as string[]).includes('model:stale'), false);
    assert.equal(commits.length, 2);
    assert.deepEqual(commits[0]!['preconditions'], [{ NodeVersion: { id: 'agent:lead', expected: 5 } }]);
    assert.deepEqual(commits[0]!['ops'], [
      { PatchNode: { id: 'agent:lead', patch: { spec: { model: 'claude/opus' }, model: 'claude/opus', meta: { model: 'claude/opus' } } } },
      { RemoveTags: { id: 'agent:lead', tags: ['model:stale'] } },
    ]);
    const cmdOps = commits[1]!['ops'] as Array<Record<string, unknown>>;
    const cmdPut = cmdOps.find((o) => o['PutNode'])!['PutNode'] as { body: Record<string, unknown> };
    assert.equal(cmdPut.body['op'], 'setup.models');
    assert.deepEqual(cmdPut.body['params'], { action: 'set_default', model: 'claude/opus', plugin: 'claude' });
    const cmdEdge = cmdOps.find((o) => o['PutEdge'])!['PutEdge'] as { dst: unknown };
    assert.equal(cmdEdge.dst, 'agent:lead');

    // 4. PATCH /api/agents/worker-1 updates model/role/tags without syncing global lead default.
    commits.length = 0;
    const upRes = await directMod.swarmDirectFetch(client, '/api/agents/worker-1', {
      method: 'PATCH',
      body: JSON.stringify({ role: 'reviewer', model: 'gemini/gemini-2.5-pro', tags: ['ui'] }),
    });
    assert.equal(upRes?.status, 200);
    assert.equal(commits.length, 1);
    const up = await upRes!.json() as { agent: Record<string, unknown> };
    assert.equal(up.agent['model'], 'gemini/gemini-2.5-pro');
    assert.equal(up.agent['role'], 'reviewer');
    assert.equal(up.agent['version'], 4);
    assert.ok((up.agent['tags'] as string[]).includes('ui') && !(up.agent['tags'] as string[]).includes('rust'));

    // 5. POST /api/plugins/agy/setup/models forces URL plugin over body plugin and propagates error status.
    const addRes = await directMod.swarmDirectFetch(client, '/api/plugins/agy/setup/models', {
      method: 'POST',
      body: JSON.stringify({ plugin: 'claude', action: 'add', model: 'custom-1' }),
    });
    assert.equal(addRes?.status, 200);
    const addJ = await addRes!.json() as { plugin: string; model: string };
    assert.equal(addJ.plugin, 'agy');
    assert.equal(addJ.model, 'agy/custom-1');

    const badRes = await directMod.swarmDirectFetch(client, '/api/plugins/agy/setup/models', {
      method: 'POST',
      body: JSON.stringify({ action: 'add', model: 'bad-model' }),
    });
    assert.equal(badRes?.status, 422);

    // 6. task-7637: AGENT_ID_RE rejects '.', isManagedAgentTag is case-insensitive, display_name_custom
    //    tracks renames/clears (ignoring unchanged), DELETE co-commits CAS DeleteNode (403 for managed),
    //    and commitAgentMutation prefers authoritative max cr.data.nodes version.
    const dotRes = await directMod.swarmDirectFetch(client, '/api/agents', {
      method: 'POST',
      body: JSON.stringify({ id: 'bad.id', role: 'worker' }),
    });
    assert.equal(dotRes?.status, 400);
    const caseRes = await directMod.swarmDirectFetch(client, '/api/agents', {
      method: 'POST',
      body: JSON.stringify({ id: 'worker-2', role: 'worker', display_name: 'Worker Two', tags: ['OFFLINE', 'Role:admin', 'UI'] }),
    });
    assert.equal(caseRes?.status, 201);
    const caseTags = ((await caseRes!.json() as { agent: { tags: string[] } }).agent).tags;
    assert.equal(caseTags.includes('OFFLINE'), false);
    assert.equal(caseTags.includes('Role:admin'), false);
    assert.ok(caseTags.includes('UI'));

    commits.length = 0;
    const sameNameRes = await directMod.swarmDirectFetch(client, '/api/agents/worker-2', {
      method: 'PATCH',
      body: JSON.stringify({ display_name: 'Worker Two', description: 'same name' }),
    });
    assert.equal(sameNameRes?.status, 200);
    const samePatch = ((commits[0]!['ops'] as Array<{ PatchNode: { patch: Record<string, unknown> } }>)[0]!).PatchNode.patch;
    assert.equal(samePatch['meta'], undefined);

    commits.length = 0;
    const renRes = await directMod.swarmDirectFetch(client, '/api/agents/worker-2', {
      method: 'PATCH',
      body: JSON.stringify({ display_name: 'Renamed Two' }),
    });
    assert.equal(renRes?.status, 200);
    const renAgent = (await renRes!.json() as { agent: { meta: Record<string, unknown>; spec: Record<string, unknown> } }).agent;
    assert.equal(renAgent.spec['display_name'], 'Renamed Two');
    assert.equal(renAgent.meta['display_name_custom'], true);

    nodes.set('agent:worker-2', {
      ...nodes.get('agent:worker-2')!,
      version: 9,
      body: { spec: { role: 'worker', display_name: 'Renamed Two' }, meta: { status: 'offline', display_name_custom: true } },
    });
    commits.length = 0;
    const clrRes = await directMod.swarmDirectFetch(client, '/api/agents/worker-2', {
      method: 'PATCH',
      body: JSON.stringify({ display_name: '   ' }),
    });
    assert.equal(clrRes?.status, 200);
    const clrPatch = ((commits[0]!['ops'] as Array<{ PatchNode: { patch: Record<string, unknown> } }>)[0]!).PatchNode.patch;
    assert.deepEqual(clrPatch, { spec: { display_name: null }, meta: { display_name_custom: null } });
    const clrAgent = (await clrRes!.json() as { agent: { meta: Record<string, unknown> } }).agent;
    assert.equal('display_name_custom' in clrAgent.meta, false);

    // Authoritative max version from cr.data.nodes + actor without prior meta + E_COMMAND_TIMEOUT message.
    const auxMod = await import('../swarm_aux.ts');
    const authVerRes = await auxMod.commitAgentMutation({
      storeId: 's1',
      principal: 'human:owner',
      clientOpId: 'op-ver',
      tsMs: 500,
      readNode: async () => ({
        resp: new Response('{}', { status: 200 }),
        data: { head_seq: 10 },
        node: { id: 'agent:bare', owner: 'human:owner', tags: ['actor', 'agent', 'role:worker'], body: { spec: { role: 'worker' } }, version: 1, updated_at: 100, outEdges: [], inEdges: [] },
      }),
      commit: async () => ({
        resp: new Response('{}', { status: 200 }),
        data: { head_seq: 12, nodes: [{ id: 'agent:bare', version: 2 }, { id: 'agent:other', version: 99 }, { id: 'agent:bare', version: 7 }] },
      }),
    } as unknown as Parameters<typeof auxMod.commitAgentMutation>[0], 'update', 'bare', { display_name: 'Bare Custom' });
    const authVerJ = await authVerRes.json() as { agent: { version: number; meta: Record<string, unknown> } };
    assert.equal(authVerJ.agent.version, 7);
    assert.deepEqual(authVerJ.agent.meta, { display_name_custom: true });

    const toRes = await actionsMod.dispatchSetupModels({
      storeId: 's1',
      principal: 'human:owner',
      clientOpId: 'op-timeout',
      tsMs: 500,
      signal: new AbortController().signal,
      readNode: async () => ({ resp: new Response('{}', { status: 200 }), data: { head_seq: 1 }, node: null }),
      commit: async () => ({ resp: new Response('{}', { status: 200 }), data: { head_seq: 1 } }),
    } as unknown as Parameters<typeof actionsMod.dispatchSetupModels>[0], 'claude', { action: 'set_default', model: 'claude/opus' }, 20);
    assert.equal(toRes.status, 504);
    assert.equal((await toRes.json() as { error: string }).error, 'Timed out waiting for setup.models.');

    // DELETE: supervisor-managed refused with 403 E_MANAGED_AGENT (0 commits); user-created commits DeleteNode; absent is a 404.
    nodes.set('agent:managed-1', {
      id: 'agent:managed-1', owner: 'agent:managed-1', tags: ['actor', 'agent', 'standing'],
      version: 3, updated_at: 100, body: { spec: { role: 'lead' }, meta: { managed_by: 'agents', standing_deploy: 'alpha-lead' } },
    });
    commits.length = 0;
    const mgDel = await directMod.swarmDirectFetch(client, '/api/agents/managed-1', { method: 'DELETE' });
    assert.equal(mgDel?.status, 403);
    assert.equal((await mgDel!.json() as { code: string }).code, 'E_MANAGED_AGENT');
    assert.equal(commits.length, 0);

    const w2Del = await directMod.swarmDirectFetch(client, '/api/agents/worker-2', { method: 'DELETE' });
    assert.equal(w2Del?.status, 200);
    assert.deepEqual(commits[0]!['preconditions'], [{ NodeVersion: { id: 'agent:worker-2', expected: 9 } }]);
    assert.deepEqual((commits[0]!['ops'] as Array<Record<string, unknown>>)[0], { DeleteNode: { id: 'agent:worker-2' } });

    commits.length = 0;
    const ghostDel = await directMod.swarmDirectFetch(client, '/api/agents/ghost', { method: 'DELETE' });
    assert.equal(ghostDel?.status, 404);

    nodes.set('agent:not-actor', {
      id: 'agent:not-actor', owner: 'human:owner', tags: ['note'], version: 1, updated_at: 100, body: {},
    });
    commits.length = 0;
    const nonActorDel = await directMod.swarmDirectFetch(client, '/api/agents/not-actor', { method: 'DELETE' });
    assert.equal(nonActorDel?.status, 404);
    assert.equal(commits.length, 0);
  });

  /** In-memory Direct-Store: nodes, `subscribes` edges, CAS commits; agents only answer if `onCommand` does. */
  const mkMemStore = (onCommand?: (cmd: Record<string, unknown>) => Record<string, unknown> | null) => {
    type N = { id: string; owner: string; tags: string[]; body: Record<string, unknown>; version: number; updated_at: number };
    type Rec = Record<string, never>;
    const nodes = new Map<string, N>();
    const edges: Array<{ src: string; dst: string; kind: string }> = [];
    const events: Array<Record<string, unknown>> = [];
    let seq = 10;
    let rejectNext = 0;
    const put = (id: string, tags: string[], body: Record<string, unknown> = {}): void => {
      nodes.set(id, { id, owner: 'human:alice', tags, body, version: (nodes.get(id)?.version ?? 0) + 1, updated_at: 100 });
    };
    const json = (b: unknown, status = 200): Response => new Response(JSON.stringify(b), { status });
    const client = {
      baseUrl: '',
      directStore: { mode: 'direct' as const, storeBaseUrl: '/stores/s1', principal: 'human:alice' },
      async fetch(p: string, init?: RequestInit): Promise<Response> {
        const b = JSON.parse(String(init?.body ?? '{}')) as Record<string, Rec>;
        if (p.endsWith('/read')) {
          const rd = b['read'] as unknown as { Node?: { id: string }; Edges?: { dst: string } };
          if (rd.Edges) return json({ result: { Edges: edges.filter((e) => e.dst === rd.Edges!.dst) } });
          return json({ result: { Node: nodes.get(rd.Node?.id ?? '') ?? null }, head_seq: seq });
        }
        if (p.endsWith('/query')) {
          const tag = (b['query'] as unknown as { tag: string }).tag;
          return json({ result: { items: [...nodes.values()].filter((n) => n.tags.includes(tag)).map((node) => ({ node, out_edges: [] })), exhausted: true } });
        }
        if (!p.endsWith('/commit')) return json({ error: 'unexpected' }, 404);
        if (rejectNext > 0) { rejectNext--; return json({ ok: false, error: 'version mismatch' }, 409); }
        for (const pre of (b['preconditions'] ?? []) as unknown as Array<{ NodeVersion: { id: string; expected: number } }>) {
          if ((nodes.get(pre.NodeVersion.id)?.version ?? 0) !== pre.NodeVersion.expected) return json({ ok: false, error: 'version mismatch' }, 409);
        }
        for (const op of b['ops'] as unknown as Array<Record<string, { id: string; tags: string[]; body: Record<string, unknown>; patch: Record<string, unknown>; src: string; dst: string; kind: string }>>) {
          const [kind, o] = Object.entries(op)[0]!;
          const n = nodes.get(o.id);
          if (kind === 'PutNode') {
            put(o.id, o.tags, o.body);
            if (o.id.startsWith('cmd:')) {
              const result = onCommand?.(o.body);
              if (result) put(o.id, ['agent_command', 'status:succeeded'], { ...o.body, result });
            }
          } else if (kind === 'PatchNode') {
            const meta = { ...(n!.body['meta'] as object | undefined), ...(o.patch['meta'] as object | undefined) } as Record<string, unknown>;
            for (const k of Object.keys(meta)) if (meta[k] === null) delete meta[k];
            put(o.id, n!.tags, { ...n!.body, ...o.patch, ...(o.patch['meta'] ? { meta } : {}) });
          } else if (kind === 'AddTags') n!.tags = [...n!.tags, ...o.tags];
          else if (kind === 'RemoveTags') n!.tags = n!.tags.filter((t) => !o.tags.includes(t));
          else if (kind === 'DeleteNode') nodes.delete(o.id);
          else if (kind === 'PutEdge') edges.push(o);
          else if (kind === 'DeleteEdge') edges.splice(edges.findIndex((e) => e.src === o.src && e.dst === o.dst), 1);
          else if (kind === 'EmitEvent') events.push(o);
        }
        return json({ head_seq: ++seq });
      },
    } as unknown as Parameters<typeof directMod.swarmDirectFetch>[0];
    const call = async (method: string, path: string, body?: Record<string, unknown>): Promise<{ status: number; data: Record<string, unknown> }> => {
      const res = await directMod.swarmDirectFetch(client, path, { method, ...(body ? { body: JSON.stringify(body) } : {}) });
      return { status: res!.status, data: await res!.json() as Record<string, unknown> };
    };
    return { nodes, edges, events, put, call, rejectCommits: (n: number) => { rejectNext = n; } };
  };

  it('renames and deletes channels by moving their messages and tasks in one commit', async () => {
    const st = mkMemStore();
    st.put('channel:design', ['channel', 'user_channel', 'channel:design'], { name: 'design', description: 'Old', created_at: 1 });
    st.put('channel:ops', ['channel', 'user_channel', 'channel:ops'], { name: 'ops' });
    st.put('channel:plug', ['channel', 'channel:plug'], { name: 'plug' });
    st.put('m1', ['message', 'channel:design'], { text: 'hi', channel: 'design', created_at: 5 });
    st.put('t1', ['task', 'channel:design'], { title: 'T', channel: 'design' });
    st.edges.push({ src: 'human:alice', dst: 'node:channel:design', kind: 'subscribes' }, { src: 'agent:w1', dst: 'node:channel:design', kind: 'subscribes' });

    st.rejectCommits(1);
    const ren = await st.call('PATCH', '/api/channels/design', { name: ' #Design-V2 ', description: 'New' });
    assert.equal(ren.status, 200, 'a version conflict is retried');
    assert.deepEqual(
      [ren.data['migrated_messages'], ren.data['migrated_tasks'], ren.data['migrated_subscriptions']],
      [1, 1, 2],
    );
    assert.equal((ren.data['channel'] as Record<string, unknown>)['id'], 'design-v2');
    assert.equal(st.nodes.has('channel:design'), false);
    assert.equal(st.nodes.get('channel:design-v2')?.body['renamed_from'], 'design');
    const names = (id: string): unknown[] => (st.nodes.get(id)?.body['previous_names'] as Array<Record<string, unknown>>).map((p) => p['name']);
    assert.deepEqual(names('channel:design-v2'), ['design'], 'agents that followed the old name are still found');
    const m1 = st.nodes.get('m1')!;
    assert.deepEqual([m1.tags, m1.body['channel'], m1.body['created_at']], [['message', 'channel:design-v2'], 'design-v2', 5]);
    assert.equal(st.nodes.get('t1')!.body['created_at'], 100, 'keeps its place in history');
    assert.deepEqual(st.edges, [
      { src: 'agent:w1', dst: 'node:channel:design', kind: 'subscribes' },
      { src: 'human:alice', dst: 'node:channel:design-v2', kind: 'subscribes' },
    ]);

    assert.equal((await st.call('PATCH', '/api/channels/design-v2', { name: 'ops' })).status, 409);
    assert.equal((await st.call('PATCH', '/api/channels/design-v2', { name: 'main' })).status, 400);
    assert.equal((await st.call('PATCH', '/api/channels/design-v2', { name: 'bad name' })).status, 400);
    assert.equal((await st.call('PATCH', '/api/channels/plug', { name: 'x' })).status, 403);
    const desc = await st.call('PATCH', '/api/channels/design-v2', { name: 'design-v2', description: 'Only' });
    assert.deepEqual([desc.status, desc.data['renamed']], [200, false]);
    assert.equal((await st.call('PATCH', '/api/channels/gone', { description: 'x' })).status, 404);

    assert.equal((await st.call('PATCH', '/api/channels/design-v2', { name: 'design' })).status, 200);
    assert.deepEqual(names('channel:design'), ['design-v2'], 'renaming back drops the name now in use');
    assert.equal((await st.call('PATCH', '/api/channels/design', { name: 'design-v2' })).status, 200);

    const del = await st.call('DELETE', '/api/channels/design-v2');
    assert.deepEqual([del.status, del.data['moved_messages'], del.data['moved_tasks']], [200, 1, 1]);
    assert.deepEqual(st.nodes.get('m1')!.tags, ['message', 'channel:main']);
    assert.equal((await st.call('DELETE', '/api/channels/design-v2')).status, 404);
    assert.deepEqual(st.events.map((e) => e['kind']), ['channel.renamed', 'channel.renamed', 'channel.renamed', 'channel.deleted']);
  });

  it('stops and resumes agents and pools, and reports failure when nothing acts on the request', async () => {
    const st = mkMemStore((cmd) => cmd['op'] === 'role_pool.delete' ? { role: 'worker', deleted: true, suppressed_legacy_default: true } : null);
    st.put('agent:w1', ['actor', 'standing'], { meta: { status: 'idle' } });
    const stop = await st.call('POST', '/api/agents/w1/stop', { reason: 'r' });
    assert.deepEqual([stop.status, stop.data['stopped'], stop.data['already_in_state']], [200, true, false]);
    assert.deepEqual(st.nodes.get('agent:w1')!.body['meta'], { status: 'idle', manually_stopped: true });
    assert.equal((await st.call('POST', '/api/agents/w1/stop')).data['already_in_state'], true);
    assert.equal((await st.call('POST', '/api/agents/w1/resume')).status, 200);
    assert.deepEqual(st.nodes.get('agent:w1')!.body['meta'], { status: 'idle' });
    assert.equal((await st.call('POST', '/api/agents/none/stop')).status, 404);
    assert.equal((await st.call('POST', '/api/agents/w1/bogus')).status, 404);

    const ctl = 'policy:swarm.pool.stopped';
    assert.equal((await st.call('POST', '/api/roles/pools/Worker/stop', { reason: 'busy' })).status, 200);
    const entry = (st.nodes.get(ctl)!.body['stopped'] as Record<string, Record<string, unknown>>)['worker']!;
    assert.deepEqual([entry['reason'], entry['stopped_by']], ['busy', 'human:alice']);
    assert.equal((await st.call('DELETE', '/api/roles/pools/worker')).status, 200);
    assert.deepEqual(st.nodes.get(ctl)!.body, { stopped: {}, deleted_legacy: ['worker'] });

    const aux = await import('../swarm_actions.ts');
    const put: string[] = [];
    const dead = await aux.runAgentCommand({
      storeId: 's1', principal: 'human:alice', clientOpId: 'op-dead', tsMs: 1, signal: new AbortController().signal,
      readNode: async (id: string) => ({
        resp: new Response('{}'), data: {},
        node: { id, owner: 'human:alice', tags: ['agent_command', 'status:queued'], body: {}, version: 1, updated_at: 1 },
      }),
      commit: async (b: Record<string, unknown>) => { put.push(JSON.stringify(b['ops'])); return { resp: new Response('{}'), data: { head_seq: 1 } }; },
    } as unknown as Parameters<typeof aux.runAgentCommand>[0], { op: 'role_pool.model', door: 'two_way', params: {}, timeoutMs: 20 });
    assert.equal(dead.status, 504);
    assert.match((await dead.json() as { error: string }).error, /nothing changed/);
    assert.match(put.at(-1)!, /DeleteNode/, 'an unclaimed command is withdrawn');

    assert.equal((await st.call('POST', '/api/brief/actions', { action: 'approve', item_id: 'x' })).status, 400);
  });

  it('merges actor, agent, and active lease:actor:* nodes in GET /api/agents and degrades 403 on swarm.pool.stopped in /api/roles/pools', async () => {
    const now = Date.now();
    let poolStopStatus = 403;
    let poolStops: Record<string, unknown> = {};
    let leaseStatus = 200;
    const byTag: Record<string, Array<Record<string, unknown>>> = {
      actor: [
        {
          id: 'agent:worker1', owner: 'agent:worker1', tags: ['actor', 'agent', 'role:worker'],
          body: { spec: { role: 'worker', model: 'model-a' }, meta: { status: 'working' }, heartbeat_ms: now - 1000 },
          version: 4, updated_at: now - 1000,
        },
        {
          id: 'task-actor', owner: 'agent:lead', tags: ['actor', 'task'],
          body: { title: 'Not an agent' }, version: 1, updated_at: now,
        },
      ],
      agent: [
        {
          id: 'agent:worker1', owner: 'agent:worker1', tags: ['actor', 'agent', 'role:worker'],
          body: { spec: { role: 'worker', model: 'model-a' }, meta: { status: 'working' }, heartbeat_ms: now - 1000 },
          version: 4, updated_at: now - 1000,
        },
        {
          id: 'agent:solo', owner: 'agent:solo', tags: ['agent', 'role:reviewer'],
          body: { spec: { role: 'reviewer', model: 'model-b' }, heartbeat_ms: now - 500 },
          version: 2, updated_at: now - 500,
        },
        {
          id: 'task-459', owner: 'agent:lead', tags: ['task', 'agent'],
          body: { title: 'Agent task' }, version: 1, updated_at: now,
        },
        {
          id: 'msg-1', owner: 'agent:lead', tags: ['message', 'agent'],
          body: { text: 'hi' }, version: 1, updated_at: now,
        },
      ],
      lease: [
        {
          id: 'lease:actor:lead', owner: 'agent:lead', tags: ['lease'],
          body: { holder_principal: 'agent:lead', holder_boot_id: 'boot_1', fencing_token: 1, acquired_at_ms: now - 5000, expires_at_ms: now + 25_000, ttl_ms: 30_000 },
          version: 3, updated_at: now - 200,
        },
        {
          id: 'lease:actor:worker1', owner: 'agent:worker1', tags: ['lease'],
          body: { holder_principal: 'agent:worker1', holder_boot_id: 'boot_w1', fencing_token: 2, acquired_at_ms: now - 5000, expires_at_ms: now + 25_000, ttl_ms: 30_000 },
          version: 9, updated_at: now - 100,
        },
        {
          id: 'lease:actor:peer2', owner: 'agent:peer2', tags: ['lease'],
          body: { holder_principal: 'agent:peer2', holder_boot_id: 'boot_p2', fencing_token: 1, acquired_at_ms: now - 4000, expires_at_ms: now + 20_000, ttl_ms: 30_000 },
          version: 1, updated_at: now - 300,
        },
        {
          id: 'lease:store:after_loop', owner: 'store', tags: ['lease'],
          body: { holder_principal: 'agent:store', holder_boot_id: 'boot_s', fencing_token: 1, acquired_at_ms: now - 1000, expires_at_ms: now + 25_000, ttl_ms: 30_000 },
          version: 1, updated_at: now,
        },
        {
          id: 'lease:actor:expired', owner: 'agent:expired', tags: ['lease'],
          body: { holder_principal: 'agent:expired', holder_boot_id: 'boot_e', fencing_token: 1, acquired_at_ms: now - 60_000, expires_at_ms: now - 1, ttl_ms: 30_000 },
          version: 1, updated_at: now - 30_000,
        },
        {
          id: 'lease:actor:released', owner: 'agent:released', tags: ['lease'],
          body: { holder_principal: 'agent:released', holder_boot_id: '', fencing_token: 1, acquired_at_ms: now - 1000, expires_at_ms: now + 25_000, ttl_ms: 30_000 },
          version: 2, updated_at: now,
        },
        {
          id: 'lease:actor:done-tag', owner: 'agent:done-tag', tags: ['lease', 'status:completed'],
          body: { holder_principal: 'agent:done-tag', holder_boot_id: 'boot_d', fencing_token: 1, acquired_at_ms: now - 1000, expires_at_ms: now + 25_000, ttl_ms: 30_000 },
          version: 2, updated_at: now,
        },
        {
          id: 'lease:actor:done-ts', owner: 'agent:done-ts', tags: ['lease'],
          body: { holder_principal: 'agent:done-ts', holder_boot_id: 'boot_dt', fencing_token: 1, acquired_at_ms: now - 1000, expires_at_ms: now + 25_000, ttl_ms: 30_000, completed_at_ms: now - 10 },
          version: 2, updated_at: now,
        },
        {
          id: 'lease:actor:alice', owner: 'human:alice', tags: ['lease'],
          body: { holder_principal: 'human:alice', holder_boot_id: 'boot_h', fencing_token: 1, acquired_at_ms: now - 1000, expires_at_ms: now + 25_000, ttl_ms: 30_000 },
          version: 1, updated_at: now,
        },
      ],
      agent_runtime: [
        { id: 'rt:acp', owner: 'store', tags: ['agent_runtime'], body: { runtime_id: 'acp', display_name: 'ACP', ui_order: 1 }, version: 1, updated_at: now },
      ],
      role_pools: [
        { id: 'state:agent:lead:swarm.role_pools', owner: 'agent:lead', tags: ['role_pools', 'state'], body: { enabled: true, pools: [{ role: 'reviewer', lifecycle: 'scoped' }] }, version: 1, updated_at: 10 },
      ],
    };
    const dsClient = {
      baseUrl: '/stores/primary',
      directStore: { mode: 'direct' as const, storeBaseUrl: '/stores/primary', storeId: 'primary', principal: 'human:guest' },
      async fetch(p: string, init?: RequestInit): Promise<Response> {
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : {};
        if (p.endsWith('/api/v1/query')) {
          const tag = String((body['query'] as Record<string, unknown>)['tag'] ?? '');
          if (tag === 'lease' && leaseStatus !== 200) {
            return new Response(JSON.stringify({ ok: false, code: 'E_LEASE', error: 'lease err' }), { status: leaseStatus });
          }
          const items = (byTag[tag] ?? []).map((node) => ({ node, out_edges: [] }));
          return new Response(JSON.stringify({ result: { items, exhausted: true } }), {
            status: 200,
            headers: { etag: `W/"q:${tag}:1"`, 'x-imp-store-uid': 'u1', 'x-imp-rev-epoch': 'ep1', 'x-imp-store-schema-version': '1', 'x-imp-store-seq': '10' },
          });
        }
        if (p.endsWith('/api/v1/read')) {
          const rd = body['read'] as Record<string, unknown>;
          const id = (rd['Node'] as { id?: string } | undefined)?.id;
          if (id === 'policy:swarm.pool.stopped') {
            if (poolStopStatus === 200) {
              return new Response(JSON.stringify({ result: { Node: { id, owner: 'human:alice', tags: ['kind:policy'], body: { stopped: poolStops }, version: 1, updated_at: 5 } } }), { status: 200 });
            }
            return new Response(JSON.stringify({ ok: false, code: 'E_PERMISSION_DENIED', error: 'permission denied' }), { status: poolStopStatus });
          }
        }
        return new Response(JSON.stringify({ error: `unexpected ${p}` }), { status: 404 });
      },
    } as unknown as import('@imp/core/host/client').ImpClient;

    const res = await directMod.swarmDirectFetch(dsClient, '/api/agents');
    assert.equal(res?.status, 200);
    const payload = await res!.json() as {
      ok: boolean;
      agents: Array<{ id: string; actor_id: string; role: string; model: string; version: number; meta?: Record<string, unknown> }>;
      agent_types: Array<{ id: string }>;
    };
    assert.equal(payload.ok, true);
    assert.deepEqual(payload.agents.map((a) => a.id).sort(), ['lead', 'peer2', 'solo', 'worker1']);
    const lead = payload.agents.find((a) => a.id === 'lead')!;
    assert.equal(lead.actor_id, 'agent:lead');
    assert.equal(lead.role, 'lead');
    assert.equal(lead.meta?.['lease_only'], true);
    const peer2 = payload.agents.find((a) => a.id === 'peer2')!;
    assert.equal(peer2.role, 'worker');
    assert.equal(peer2.meta?.['lease_only'], true);
    // Real actor node wins over matching active lease (no duplicate, preserves model & version).
    const w1 = payload.agents.find((a) => a.id === 'worker1')!;
    assert.equal(w1.model, 'model-a');
    assert.equal(w1.version, 4);
    assert.equal(w1.meta?.['lease_only'], undefined);
    assert.deepEqual(payload.agent_types.map((t) => t.id), ['acp']);

    // Lease 403 degrades gracefully to actor+agent; lease 500 still propagates.
    leaseStatus = 403;
    const resNoLease = await directMod.swarmDirectFetch(dsClient, '/api/agents');
    assert.equal(resNoLease?.status, 200);
    assert.deepEqual(
      ((await resNoLease!.json()) as { agents: Array<{ id: string }> }).agents.map((a) => a.id).sort(),
      ['solo', 'worker1'],
    );
    leaseStatus = 500;
    assert.equal((await directMod.swarmDirectFetch(dsClient, '/api/agents'))?.status, 500);

    // /api/roles/pools treats 403 on policy:swarm.pool.stopped as uncached stopped:{}, propagates 500.
    const pools403 = await directMod.swarmDirectFetch(dsClient, '/api/roles/pools');
    assert.equal(pools403?.status, 200);
    assert.equal(pools403!.headers.get('etag'), null);
    assert.match(pools403!.headers.get('cache-control') ?? '', /no-store/);
    const poolsJson = await pools403!.json() as { ok: boolean; enabled: boolean; pools: Array<{ role: string }>; stopped: Record<string, unknown> };
    assert.equal(poolsJson.ok, true);
    assert.deepEqual(poolsJson.pools.map((p) => p.role), ['reviewer']);
    assert.deepEqual(poolsJson.stopped, {});
    // `enabled` comes from the lead's snapshot: without it the Agents page lists no pools.
    assert.equal(poolsJson.enabled, true);
    // A stop or resume shows before the lead republishes.
    const row = async (): Promise<unknown> => {
      const r = await (await directMod.swarmDirectFetch(dsClient, '/api/roles/pools'))!.json() as { pools: Array<Record<string, unknown>> };
      return [r.pools[0]!['stopped'], r.pools[0]!['paused']];
    };
    poolStopStatus = 200;
    poolStops = { reviewer: { reason: 'busy' } };
    assert.deepEqual(await row(), [true, true]);
    poolStops = {};
    (byTag['role_pools']![0]!['body'] as { pools: Array<Record<string, unknown>> }).pools[0]!['stopped'] = true;
    assert.deepEqual(await row(), [false, false]);
    poolStopStatus = 500;
    assert.equal((await directMod.swarmDirectFetch(dsClient, '/api/roles/pools'))?.status, 500);
  });

  it('includes open pending permission inbox nodes in /api/waiting, attaches waiting_on on /api/feed, and guards bare clear with 409 decision_id', async () => {
    const inboxNodes: Array<Record<string, unknown>> = [
      {
        id: 'inbox-s1-perm-untagged',
        owner: 'agent:lead',
        tags: ['inbox', 'decision:v1', 'inbox_kind:decision_request', 'status:pending', 'attention:decision', 'thread:msg-1'],
        body: {
          inbox_kind: 'decision_request',
          blocked_kind: 'tool_access_request',
          status: 'pending',
          decision_status: 'open',
          agent_id: 'lead-claude',
          origin: 'agent:claude',
          thread_id: 'msg-1',
          origin_message_id: 'reply-unopened',
          channel: 'ops',
        },
        version: 1,
        updated_at: 2000,
      },
      {
        id: 'inbox-s1-perm-shared',
        owner: 'agent:lead',
        tags: ['inbox', 'decision:v1', 'inbox_kind:decision_request', 'status:pending', 'waiting:role:owner', 'thread:msg-2'],
        body: {
          inbox_kind: 'decision_request',
          blocked_kind: 'tool_access_request',
          status: 'pending',
          decision_status: 'open',
          agent_id: 'lead-codex',
          origin: 'agent:codex',
          thread_id: 'msg-2',
          channel: 'main',
        },
        version: 2,
        updated_at: 2100,
      },
      {
        id: 'inbox-s1-perm-task',
        owner: 'agent:worker1',
        tags: ['inbox', 'status:pending', 'inbox_kind:tool_access_request', 'waiting:human:alice'],
        body: {
          inbox_kind: 'tool_access_request',
          status: 'pending',
          principal: 'agent:worker1',
          task_id: 'task-9',
        },
        version: 1,
        updated_at: 2200,
      },
      {
        id: 'inbox-s1-perm-expired',
        owner: 'agent:lead',
        tags: ['inbox', 'status:pending', 'status:expired'],
        body: { inbox_kind: 'decision_request', blocked_kind: 'tool_access_request', status: 'pending', thread_id: 'msg-3' },
        version: 2,
        updated_at: 2300,
      },
      {
        id: 'inbox-s1-perm-answered',
        owner: 'agent:lead',
        tags: ['inbox', 'status:pending'],
        body: { inbox_kind: 'decision_request', blocked_kind: 'tool_access_request', status: 'pending', decision_status: 'answered', thread_id: 'msg-4' },
        version: 2,
        updated_at: 2400,
      },
      {
        id: 'inbox-s1-plain-dec',
        owner: 'agent:lead',
        tags: ['inbox', 'decision:v1', 'status:pending'],
        body: { inbox_kind: 'decision_request', status: 'pending', decision_status: 'open', thread_id: 'msg-5' },
        version: 1,
        updated_at: 2500,
      },
      {
        id: 'inbox_decision_fw_1',
        owner: 'agent:flywheel',
        tags: ['inbox', 'status:pending'],
        body: { inbox_kind: 'decision_request', blocked_kind: 'tool_access_request', status: 'pending', source: 'flywheel', thread_id: 'msg-6' },
        version: 1,
        updated_at: 2600,
      },
    ];
    let inboxPages = 0;
    const dsClient = {
      baseUrl: '/stores/s1',
      directStore: { mode: 'direct' as const, storeBaseUrl: '/stores/s1', storeId: 's1', principal: 'human:alice' },
      async fetch(input: string | URL | Request, init?: RequestInit): Promise<Response> {
        const p = new URL(typeof input === 'string' ? input : input instanceof URL ? input.href : input.url, 'http://localhost').pathname;
        const rawBody = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : {};
        if (p === '/config.json') {
          return new Response(JSON.stringify({ mode: 'static', default_store: 's1', stores: [{ id: 's1', url: '/stores/s1', label: 'S1' }] }), { status: 200 });
        }
        if (p.endsWith('/api/v1/query')) {
          const q = rawBody['query'] as { tag?: string; require_tags?: string[] };
          if (q.tag === 'task') {
            return new Response(JSON.stringify({ result: { items: [{ node: { id: 'task-9', owner: 'agent:lead', tags: ['task'], body: { status: 'in_progress', origin_message_id: 'msg-9', channel: 'dev' }, version: 1, updated_at: 1000 }, out_edges: [] }], exhausted: true } }), { status: 200 });
          }
          if (q.tag === 'message') {
            return new Response(JSON.stringify({ result: { items: [{ node: { id: 'msg-1', owner: 'human:alice', tags: ['message', 'waiting:human:alice'], body: { text: 'hi', channel: 'main', created_at: 1000 }, version: 1, updated_at: 1000 }, out_edges: [] }], exhausted: true } }), { status: 200 });
          }
          if (q.tag === 'inbox') {
            inboxPages++;
            assert.deepEqual(q.require_tags, ['status:pending']);
            return new Response(JSON.stringify({ result: { items: inboxNodes.map((node) => ({ node, out_edges: [] })), exhausted: true } }), { status: 200 });
          }
          return new Response(JSON.stringify({ result: { items: [], exhausted: true } }), { status: 200 });
        }
        if (p.endsWith('/api/v1/read')) {
          const rd = (rawBody['read'] ?? rawBody) as Record<string, unknown>;
          if ('Node' in rd) {
            const id = (rd['Node'] as { id: string }).id;
            const found = inboxNodes.find((n) => n['id'] === id) ?? null;
            return new Response(JSON.stringify({ result: { Node: found } }), { status: 200 });
          }
          return new Response(JSON.stringify({ result: { TableRows: [] } }), { status: 200 });
        }
        return new Response(JSON.stringify({ error: `unexpected ${p}` }), { status: 404 });
      },
    } as unknown as import('@imp/core/host/client').ImpClient;

    const wRes = await directMod.swarmDirectFetch(dsClient, '/api/waiting');
    assert.equal(wRes?.status, 200);
    assert.equal(inboxPages, 1, '/api/waiting must query [inbox, status:pending]');
    const wItems = ((await wRes!.json()) as { items: Array<Record<string, unknown>> }).items;
    const byId = new Map(wItems.map((it) => [String(it['node_id']), it]));
    assert.deepEqual([...byId.keys()].sort(), ['inbox-s1-perm-shared', 'inbox-s1-perm-task', 'inbox-s1-perm-untagged', 'msg-1']);
    assert.equal(byId.get('inbox-s1-perm-untagged')!['kind'], 'other');
    assert.equal(byId.get('inbox-s1-perm-untagged')!['channel'], 'ops');
    assert.deepEqual(byId.get('inbox-s1-perm-untagged')!['linked_message_ids'], ['msg-1'], 'must anchor to thread root without double-counting unopened reply');
    assert.deepEqual(byId.get('inbox-s1-perm-untagged')!['waiting_on'], [{ kind: 'role', id: 'human', wait_target: 'role:human' }]);
    assert.deepEqual(byId.get('inbox-s1-perm-shared')!['waiting_on'], [{ kind: 'role', id: 'human', wait_target: 'role:human' }]);
    assert.deepEqual(byId.get('inbox-s1-perm-task')!['linked_message_ids'], ['msg-9']);
    assert.equal(byId.get('inbox-s1-perm-task')!['channel'], 'dev');
    assert.deepEqual(byId.get('inbox-s1-perm-task')!['waiting_on'], [{ kind: 'human', id: 'alice', wait_target: 'human:alice' }]);

    const fRes = await directMod.swarmDirectFetch(dsClient, '/api/feed?channel=main');
    assert.equal(fRes?.status, 200);
    const posts = ((await fRes!.json()) as { posts: Array<Record<string, unknown>> }).posts;
    assert.deepEqual(posts[0]!['waiting_on'], [{ kind: 'human', id: 'alice', wait_target: 'human:alice' }]);

    const clrRes = await directMod.swarmDirectFetch(dsClient, '/api/nodes/inbox-s1-perm-untagged/waiting', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ remove: ['role:human'], reason: 'cleared' }),
    });
    assert.equal(clrRes?.status, 409);
    const clrBody = await clrRes!.json() as Record<string, unknown>;
    assert.equal(clrBody['decision_id'], 'inbox-s1-perm-untagged');
    assert.equal(clrBody['code'], 'E_LINKED_DECISION_OPEN');
  });
});
