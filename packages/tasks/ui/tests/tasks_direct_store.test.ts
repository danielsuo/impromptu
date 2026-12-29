// Behavioral tests for Direct-Store (/api/v1/{read,query,commit,table_revs}) mode in packages/tasks/ui.
import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const TASKS_UI = resolve(HERE, '..');
const REPO_ROOT = resolve(TASKS_UI, '..', '..', '..');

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
  (globalThis as Record<string, unknown>)['HTMLElement'] = class HTMLElement {};
}

const tasksMod = await import('../index.ts');

interface MockNode {
  id: string;
  owner: string;
  tags: string[];
  body: Record<string, unknown>;
  version: number;
  updated_at: number;
}

interface MockEdge {
  src: string;
  dst: string;
  kind: string;
  created_at: number;
}

function createMockDirectStore() {
  let seq = 10;
  let tableRevs: Record<string, number> = { channel_acls: 2, store_members: 3 };
  const nodes = new Map<string, MockNode>();
  const edges: MockEdge[] = [];
  const seenClientOps = new Map<string, { readonly hash: string; readonly res: Record<string, unknown> }>();
  const requestedPaths: string[] = [];
  const committedRequests: Array<{ client_op_id: string; preconditions: unknown[]; ops: unknown[] }> = [];
  let nextStatusOverride: number | null = null;
  let configOverride: { status: number; body: unknown } | null = null;

  const seedTask = (n: MockNode) => {
    nodes.set(n.id, { ...n, tags: [...n.tags], body: { ...n.body } });
  };
  const seedEdge = (e: MockEdge) => {
    edges.push({ ...e });
  };

  seedTask({
    id: 'task-parent',
    owner: 'human:alice',
    tags: ['task', 'status:in_progress', 'priority:0'],
    body: {
      id: 'task-parent',
      title: 'Parent Epic',
      status: 'in_progress',
      priority: 0,
      owner: 'lead-1',
      channel: 'general',
      created_ms: 1_000,
    },
    version: 3,
    updated_at: 3_000,
  });
  seedTask({
    id: 'task-prereq',
    owner: 'human:alice',
    tags: ['task', 'status:done', 'priority:1'],
    body: {
      id: 'task-prereq',
      title: 'Completed Prerequisite',
      status: 'done',
      priority: 1,
      owner: 'worker1',
      channel: 'general',
      created_ms: 1_100,
      completed_at_ms: 2_500,
    },
    version: 2,
    updated_at: 2_500,
  });
  seedTask({
    id: 'task-ready-dep',
    owner: 'agent:worker1',
    tags: ['task', 'status:todo', 'priority:2'],
    body: {
      id: 'task-ready-dep',
      title: 'Ready after prereq done',
      status: 'todo',
      priority: 2,
      owner: 'worker1',
      channel: 'general',
      created_ms: 1_150,
    },
    version: 1,
    updated_at: 2_600,
  });
  seedTask({
    id: 'task-review',
    owner: 'agent:worker-a',
    tags: ['task', 'status:in_review', 'priority:1', 'w4a-tasks'],
    body: {
      id: 'task-review',
      title: 'Migrate tasks UI to pure store',
      status: 'in_review',
      priority: 1,
      owner: 'worker-a',
      channel: 'general',
      reviewers: ['reviewer-1'],
      discussion_thread_id: 'thr-task-review',
      created_ms: 1_200,
    },
    version: 4,
    updated_at: 4_000,
  });
  seedTask({
    id: 'task-blocked',
    owner: 'agent:worker2',
    tags: ['task', 'status:blocked', 'priority:2', 'waiting:human:alice'],
    body: {
      id: 'task-blocked',
      title: 'Needs owner decision',
      status: 'blocked',
      priority: 2,
      owner: 'worker2',
      channel: 'ops',
      blocked_reason: 'Waiting for owner input',
      decision: {
        id: 'dec-1',
        kind: 'question',
        question: 'Choose Option A or B?',
        options: ['Option A', 'Option B'],
        requested_by: 'worker2',
        requested_at_ms: 3_500,
        resume_status: 'in_progress',
      },
      created_ms: 1_300,
    },
    version: 2,
    updated_at: 3_500,
  });
  seedTask({
    id: 'prop-1',
    owner: 'agent:worker2',
    tags: ['task_proposal', 'status:pending'],
    body: { title: 'Proposed follow-up task', status: 'pending' },
    version: 1,
    updated_at: 2_000,
  });
  seedTask({
    id: 'inbox-1',
    owner: 'agent:worker2',
    tags: ['inbox'],
    body: { kind: 'tool_access_request', title: 'Allow cargo test', status: 'pending' },
    version: 1,
    updated_at: 2_100,
  });
  seedTask({
    id: 'thr-task-review',
    owner: 'agent:worker-a',
    tags: ['thread'],
    body: { title: 'Thread root' },
    version: 1,
    updated_at: 1_250,
  });
  seedTask({
    id: 'msg-1',
    owner: 'human:alice',
    tags: ['message'],
    body: { author: 'alice', body: 'Please keep legacy fallback intact.' },
    version: 1,
    updated_at: 3_100,
  });

  seedEdge({ src: 'task-review', dst: 'node:task-parent', kind: 'subtask_of', created_at: 1_210 });
  seedEdge({ src: 'task-review', dst: 'node:task-prereq', kind: 'depends_on', created_at: 1_220 });
  seedEdge({ src: 'task-ready-dep', dst: 'node:task-prereq', kind: 'depends_on', created_at: 1_225 });
  seedEdge({ src: 'msg-1', dst: 'node:thr-task-review', kind: 'replies_to', created_at: 3_100 });
  seedEdge({ src: 'human:reviewer-1', dst: 'node:task-review', kind: 'approves', created_at: 3_900 });

  const jsonRes = (body: unknown, status = 200): Response =>
    new Response(JSON.stringify(body), {
      status,
      headers: {
        'content-type': 'application/json',
        'x-imp-store-seq': String(seq),
      },
    });

  const client = {
    directStore: { mode: 'direct' as const, storeId: 'default', principal: 'reviewer-1' },
    async fetch(input: RequestInfo | URL, init?: RequestInit): Promise<Response> {
      const urlStr = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
      const u = new URL(urlStr, 'http://imp.local');
      requestedPaths.push(u.pathname);

      // Guard: ZERO legacy endpoints allowed in Direct-Store mode!
      if (
        u.pathname.startsWith('/api/tasks')
        || u.pathname.startsWith('/api/nodes')
        || u.pathname.startsWith('/api/feed')
        || u.pathname.startsWith('/api/reply')
        || u.pathname.startsWith('/api/inbox')
        || u.pathname.startsWith('/api/flywheel')
      ) {
        throw new Error(`Legacy endpoint called in Direct-Store mode: ${u.pathname}`);
      }

      if (nextStatusOverride !== null) {
        const st = nextStatusOverride;
        nextStatusOverride = null;
        return jsonRes({ error: `Forced HTTP ${st}`, code: st === 409 ? 'E_CAS_CONFLICT' : 'E_FORCED' }, st);
      }

      if (u.pathname === '/config.json') {
        if (configOverride) return jsonRes(configOverride.body, configOverride.status);
        return jsonRes({
          activeStoreId: 'store-main',
          stores: [{ id: 'store-main', url: 'http://store.local:9900' }],
        });
      }

      const rawBody = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : {};

      if (u.pathname.endsWith('/api/v1/table_revs')) {
        return jsonRes({ revs: tableRevs });
      }

      if (u.pathname.endsWith('/api/v1/query')) {
        const op = rawBody['op'];
        const q = (rawBody['query'] ?? {}) as Record<string, unknown>;
        if (op === 'tagged_page') {
          const tag = String(q['tag'] ?? '');
          const excl = (q['exclusion'] ?? {}) as { exclude_tags?: string[] };
          const excludeSet = new Set(excl.exclude_tags ?? []);
          const items = [...nodes.values()]
            .filter((n) => n.tags.includes(tag) && !n.tags.some((t) => excludeSet.has(t)))
            .map((n) => ({
              created_at: n.updated_at,
              node: n,
              out_edges: edges.filter((e) => e.src === n.id),
            }));
          return jsonRes({ result: { items, exhausted: true } });
        }
        if (op === 'incoming_tree') {
          const rootId = String(q['root_id'] ?? '');
          const kinds = Array.isArray(q['edge_kinds']) ? q['edge_kinds'].map(String) : [];
          const items = edges
            .filter((e) => (e.dst === `node:${rootId}` || e.dst === rootId) && (kinds.length === 0 || kinds.includes(e.kind)))
            .map((e) => ({ edge: e, node: nodes.get(e.src) }))
            .filter((x): x is { edge: MockEdge; node: MockNode } => Boolean(x.node));
          return jsonRes({ result: { items, has_more: false } });
        }
        return jsonRes({ error: 'unknown query op' }, 400);
      }

      if (u.pathname.endsWith('/api/v1/read')) {
        if (rawBody['op'] !== 'read') {
          return jsonRes({ error: "missing field 'op'" }, 400);
        }
        const evalRead = (r: Record<string, unknown>): Record<string, unknown> => {
          if (r['Node']) {
            const id = String((r['Node'] as Record<string, unknown>)['id']);
            return { Node: nodes.get(id) ?? null };
          }
          if (r['Edges']) {
            const e = r['Edges'] as Record<string, unknown>;
            const matched = edges.filter((ed) =>
              (e['src'] ? ed.src === e['src'] : true)
              && (e['dst'] ? ed.dst === e['dst'] : true)
              && (e['kind'] ? ed.kind === e['kind'] : true));
            return { Edges: matched };
          }
          return {};
        };
        const read = rawBody['read'] as Record<string, unknown>;
        if (read['Snapshot']) {
          const snap = read['Snapshot'] as { reads?: Array<Record<string, unknown>> };
          const reads = snap?.reads ?? [];
          return jsonRes({ result: { Snapshot: { seq, results: reads.map(evalRead) } } });
        }
        return jsonRes({ result: evalRead(read) });
      }

      if (u.pathname.endsWith('/api/v1/commit')) {
        const clientOpId = String(rawBody['client_op_id'] ?? '');
        const preconditions = Array.isArray(rawBody['preconditions']) ? rawBody['preconditions'] : [];
        const ops = Array.isArray(rawBody['ops']) ? rawBody['ops'] as Array<Record<string, unknown>> : [];
        const reqHash = JSON.stringify({ preconditions, ops });

        const prevOp = seenClientOps.get(clientOpId);
        if (prevOp) {
          if (prevOp.hash !== reqHash) {
            return jsonRes({ ok: false, kind: 'idempotency', code: 'E_IDEMPOTENCY_MISMATCH', message: 'Request hash mismatch' }, 409);
          }
          return jsonRes({ ...prevOp.res, deduped: true });
        }

        for (const p of preconditions) {
          const nv = (p as Record<string, unknown>)['NodeVersion'] as { id: string; expected: number } | undefined;
          if (nv) {
            const cur = nodes.get(nv.id);
            if (!cur || cur.version !== nv.expected) {
              return jsonRes({ ok: false, kind: 'precondition', code: 'E_CAS_CONFLICT', message: 'Version mismatch' }, 409);
            }
          }
        }

        seq += 1;
        committedRequests.push({ client_op_id: clientOpId, preconditions, ops });

        for (const op of ops) {
          if (op['PutNode']) {
            const pn = op['PutNode'] as { id: string; tags?: string[]; body: Record<string, unknown> };
            nodes.set(pn.id, {
              id: pn.id,
              owner: 'human:user',
              tags: [...(pn.tags ?? [])],
              body: { ...pn.body },
              version: 1,
              updated_at: seq * 1_000,
            });
          } else if (op['PatchNode']) {
            const pn = op['PatchNode'] as { id: string; patch: Record<string, unknown> };
            const cur = nodes.get(pn.id);
            if (cur) {
              cur.body = { ...cur.body, ...pn.patch };
              cur.version += 1;
              cur.updated_at = seq * 1_000;
            }
          } else if (op['AddTags']) {
            const at = op['AddTags'] as { id: string; tags: string[] };
            const cur = nodes.get(at.id);
            if (cur) {
              cur.tags = [...new Set([...cur.tags, ...at.tags])];
              cur.version += 1;
            }
          } else if (op['RemoveTags']) {
            const rt = op['RemoveTags'] as { id: string; tags: string[] };
            const cur = nodes.get(rt.id);
            if (cur) {
              const rm = new Set(rt.tags);
              cur.tags = cur.tags.filter((t) => !rm.has(t));
              cur.version += 1;
            }
          } else if (op['PutEdge']) {
            const pe = op['PutEdge'] as { src: string; dst: string; kind: string };
            edges.push({ src: pe.src, dst: pe.dst, kind: pe.kind, created_at: seq * 1_000 });
          } else if (op['DeleteEdge']) {
            const de = op['DeleteEdge'] as { src: string; dst: string; kind?: string };
            for (let i = edges.length - 1; i >= 0; i -= 1) {
              const ed = edges[i]!;
              if (ed.src === de.src && ed.dst === de.dst && (!de.kind || ed.kind === de.kind)) {
                edges.splice(i, 1);
              }
            }
          }
        }

        const res = { ok: true, head_seq: seq };
        seenClientOps.set(clientOpId, { hash: reqHash, res });
        return jsonRes(res);
      }

      return jsonRes({ error: `Unhandled path ${u.pathname}` }, 404);
    },
  };

  return {
    client,
    nodes,
    edges,
    requestedPaths,
    committedRequests,
    bumpSeqWithEdge: (e: MockEdge) => { seq += 1; edges.push(e); },
    bumpTableRev: (table: string) => { tableRevs = { ...tableRevs, [table]: (tableRevs[table] ?? 0) + 1 }; },
    forceNextStatus: (status: number) => { nextStatusOverride = status; },
    setConfigOverride: (ov: { status: number; body: unknown } | null) => { configOverride = ov; },
  };
}

describe('packages/tasks/ui Direct-Store (/api/v1/*) transport', () => {
  it('routes list, filters (status/owner/channel/priority), DAG projection, table_revs ETag/304, pipeline, and summary via /api/v1/* with zero legacy calls', async () => {
    const mock = createMockDirectStore();

    const listRes = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?status=in_review&owner=worker-a&channel=general&priority=1');
    assert.equal(listRes.status, 200);
    assert.ok(listRes.etag?.includes('store_members=3'));

    const parsed = tasksMod.parseTasksListResponse(listRes.raw);
    assert.ok(parsed);
    assert.equal(parsed.tasks.length, 1);
    const revTask = parsed.tasks[0]!;
    assert.equal(revTask.id, 'task-review');
    assert.equal(revTask.parent_id, 'task-parent');
    assert.deepEqual(revTask.depends_on, ['task-prereq']);
    assert.equal(revTask.prerequisites[0]?.resolved, true);

    // Conditional ETag returns 304 when table_revs & seq unchanged; busts when table_revs increments.
    const notMod = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?status=in_review&owner=worker-a&channel=general&priority=1', {
      etag: listRes.etag,
      cachedRaw: listRes.raw,
    });
    assert.equal(notMod.status, 304);
    assert.equal(notMod.notModified, true);

    mock.bumpTableRev('store_members');
    const busted = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?status=in_review&owner=worker-a&channel=general&priority=1', {
      etag: listRes.etag,
      cachedRaw: listRes.raw,
    });
    assert.equal(busted.status, 200);
    assert.equal(busted.notModified, false);

    // Summary projection via /api/v1/query.
    const sumRes = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks/summary');
    const sumParsed = tasksMod.parseTasksSummaryPayload(sumRes.raw);
    assert.ok(sumParsed);
    assert.equal(sumParsed.blockedCount, 1);
    assert.equal(sumParsed.inProgressCount, 1);

    // Pipeline projection: task-ready-dep has only done prereq, so counts as ready (not dag_waiting).
    const pipeRes = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks/pipeline?window=24h');
    const pipeRaw = pipeRes.raw as Record<string, unknown>;
    const pipeSum = pipeRaw['summary'] as Record<string, unknown>;
    assert.equal(pipeSum['ready'], 1);
    assert.equal(pipeSum['dag_waiting'], 0);

    // Explore horizon=now vs horizon=all + fields=summary + has_more in Direct-Store mode.
    const expNowRes = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?view=explore&fields=summary&include_proposals=false&horizon=now&limit=500');
    const expNow = tasksMod.parseTasksListResponse(expNowRes.raw, { summaryOnly: true })!;
    assert.equal(expNow.has_more, false);
    assert.equal(expNow.tasks.some((t) => t.status === 'done'), false, 'horizon=now excludes done tasks');
    assert.equal(expNow.tasks[0]?.description, undefined, 'fields=summary omits description');

    const expAllRes = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?view=explore&fields=summary&include_proposals=false&horizon=all&limit=500');
    const expAll = tasksMod.parseTasksListResponse(expAllRes.raw, { summaryOnly: true })!;
    assert.equal(expAll.tasks.some((t) => t.status === 'done'), true, 'horizon=all includes done tasks');

    // Direct-Store Asks projection degrades cleanly when server origin previews are absent (100% N/N coverage, 0 errors).
    const exploreMod = await import('../tasks_explore.ts');
    const asksDirect = exploreMod.projectAsksView(expAll.tasks, { horizon: '24h', nowMs: 10_000 });
    assert.equal(asksDirect.coveredOpen, asksDirect.openTotal, 'direct-Store Asks achieves exact N/N open-leaf coverage');
    assert.equal(asksDirect.screenshotCount, 0, 'absent server origin previews degrade cleanly with 0 screenshots');
    assert.equal(
      asksDirect.walksLeafCount + asksDirect.threadsLeafCount + asksDirect.initiativesLeafCount + asksDirect.soloLeafCount,
      asksDirect.openTotal,
    );

    // Zero legacy paths emitted!
    assert.ok(mock.requestedPaths.every((p) => p.startsWith('/api/v1/')), `Unexpected paths: ${mock.requestedPaths.join(', ')}`);
    assert.ok(mock.requestedPaths.includes('/api/v1/query'));
    assert.ok(mock.requestedPaths.includes('/api/v1/table_revs'));
  });

  it('loads task detail with /api/v1/read op=read + incoming_tree thread + review_history, and busts ETag on seq advance even when updated_at >> seq', async () => {
    const mock = createMockDirectStore();

    const detail = await tasksMod.requestTaskDetail(mock.client, 'task-review');
    assert.equal(detail.parsed.task.id, 'task-review');
    assert.equal(detail.serverSeq, 10);
    assert.equal(detail.parsed.ancestors.length, 1);
    assert.equal(detail.parsed.ancestors[0]?.id, 'task-parent');
    assert.equal(detail.parsed.thread.length, 1);
    assert.equal(detail.parsed.thread[0]?.body, 'Please keep legacy fallback intact.');
    assert.equal(detail.parsed.review_history.length, 1);
    assert.equal(detail.parsed.review_history[0]?.verdict, 'approve');

    // Advance seq via an edge without changing task-review.updated_at (4_000 >> 10).
    mock.bumpSeqWithEdge({ src: 'human:alice', dst: 'node:task-review', kind: 'approves', created_at: 4_100 });
    const detailRefreshed = await tasksMod.requestTaskDetail(mock.client, 'task-review', undefined, undefined, {
      etag: detail.etag,
      cachedRaw: detail.raw,
    });
    assert.equal(detailRefreshed.notModified, false);
    assert.equal(detailRefreshed.serverSeq, 11);
    assert.equal(detailRefreshed.parsed.review_history.length, 2);

    const prereqDetail = await tasksMod.requestTaskDetail(mock.client, 'task-prereq');
    assert.equal(prereqDetail.parsed.unblocks.length, 2);
    assert.ok(mock.requestedPaths.includes('/api/v1/read'));
    assert.ok(mock.requestedPaths.every((p) => p.startsWith('/api/v1/')));
  });

  it('creates, updates, links, clears wait, decides, resolves proposals/inbox, and records verdict edges via /api/v1/commit with deterministic client_op_id', async () => {
    const mock = createMockDirectStore();

    // 1. Create task without explicit id + replay exact same client_op_id after >= 3ms delay (must match request_hash!).
    const createInput = {
      title: 'Direct-store created task',
      priority: 0,
      parent_id: 'task-parent',
      depends_on: ['task-prereq'],
      client_op_id: 'op-create-1',
    };
    const createRes = await tasksMod.submitTaskCreate({ client: mock.client, input: createInput });
    assert.equal(createRes.taskId, 'task-op-create-1');
    assert.equal(createRes.data?.['seq'], 11);
    assert.equal(mock.nodes.get('task-op-create-1')?.tags.includes('priority:0'), true);
    assert.ok(mock.edges.some((e) => e.src === 'task-op-create-1' && e.dst === 'node:task-parent' && e.kind === 'subtask_of'));
    assert.ok(mock.edges.some((e) => e.src === 'task-op-create-1' && e.dst === 'node:task-prereq' && e.kind === 'depends_on'));

    await new Promise((r) => setTimeout(r, 5));
    const dupRes = await tasksMod.submitTaskCreate({ client: mock.client, input: createInput });
    assert.equal(dupRes.data?.['deduped'], true);

    // 2. /link: add_depends_on, remove_depends_on, and parent_id unlink.
    await tasksMod.submitTaskUpdate({
      client: mock.client,
      taskId: 'task-op-create-1',
      input: { add_depends_on: ['task-review'], remove_depends_on: ['task-prereq'], parent_id: '' },
    });
    assert.ok(mock.edges.some((e) => e.src === 'task-op-create-1' && e.dst === 'node:task-review' && e.kind === 'depends_on'));
    assert.ok(!mock.edges.some((e) => e.src === 'task-op-create-1' && e.dst === 'node:task-prereq' && e.kind === 'depends_on'));
    assert.ok(!mock.edges.some((e) => e.src === 'task-op-create-1' && e.kind === 'subtask_of'));

    // 3. Review verdict 'changes' replaces 'approves' edge with 'requests_changes' and reverts status -> in_progress.
    await tasksMod.postTaskJson(mock.client, 'PATCH', '/api/tasks/task-review', {
      expected_version: 4,
      verdict: 'changes',
      reply: 'Add a table_revs ETag assertion.',
    });
    const revNode = mock.nodes.get('task-review')!;
    assert.equal(revNode.body['status'], 'in_progress');
    assert.ok(revNode.tags.includes('status:in_progress'));
    assert.ok(!revNode.tags.includes('status:in_review'));
    assert.ok(mock.edges.some((e) => e.dst === 'node:task-review' && e.kind === 'requests_changes'));
    assert.ok(!mock.edges.some((e) => e.dst === 'node:task-review' && e.kind === 'approves'));

    // 4. Review verdict 'approve' swaps back to 'approves' edge and transitions -> approved.
    await tasksMod.postTaskJson(mock.client, 'PATCH', '/api/tasks/task-review', {
      expected_version: revNode.version,
      verdict: 'approve',
    });
    assert.equal(mock.nodes.get('task-review')?.body['status'], 'approved');
    assert.ok(mock.edges.some((e) => e.dst === 'node:task-review' && e.kind === 'approves'));
    assert.ok(!mock.edges.some((e) => e.dst === 'node:task-review' && e.kind === 'requests_changes'));

    // 5. Clear wait removes waiting:human:alice tag, and decision resolve preserves resume_status.
    await tasksMod.postTaskJson(mock.client, 'PATCH', '/api/tasks/task-blocked', {
      expected_version: 2,
      waiting_on: { remove: ['human:alice'], reason: 'cleared' },
    });
    assert.ok(!mock.nodes.get('task-blocked')?.tags.includes('waiting:human:alice'));

    await tasksMod.submitTaskDecide({
      client: mock.client,
      taskId: 'task-blocked',
      input: { action: 'resolve', answer: 'Option A', expected_version: 3, resume_status: 'todo' },
    });
    assert.equal(mock.nodes.get('task-blocked')?.body['status'], 'todo');
    assert.equal(mock.nodes.get('task-blocked')?.body['decision'], null);

    // 6. Proposal resolve swaps status:* tag, inbox respond updates status, nudge & pipeline control commit cleanly.
    await tasksMod.submitTaskProposalResolve({
      client: mock.client,
      proposalId: 'prop-1',
      input: { action: 'accept', title: 'Accepted task', expected_version: 1 },
    });
    assert.ok(mock.nodes.get('prop-1')?.tags.includes('status:accepted'));
    assert.ok(!mock.nodes.get('prop-1')?.tags.includes('status:pending'));

    await tasksMod.postTaskJson(mock.client, 'POST', '/api/inbox/inbox-1/approve', { expected_version: 1 });
    assert.equal(mock.nodes.get('inbox-1')?.body['status'], 'approved');

    await tasksMod.nudgeTask(mock.client, 'task-op-create-1');
    assert.ok(typeof mock.nodes.get('task-op-create-1')?.body['last_nudged_at_ms'] === 'number');
    const nudgeCmd = [...mock.nodes.values()].find((n) => n.tags.includes('tasks_nudge'));
    assert.ok(nudgeCmd && nudgeCmd.id.startsWith('cmd:'));
    assert.ok(nudgeCmd.tags.includes('agent_command') && nudgeCmd.tags.includes('status:queued'));
    assert.equal(nudgeCmd.body['door'], 'two_way');
    assert.equal((nudgeCmd.body['params'] as Record<string, unknown>)['task_id'], 'task-op-create-1');

    await tasksMod.requestTaskJson(mock.client, 'POST', tasksMod.TASKS_PIPELINE_CONTROL_PATH, { action: 'pause_dispatch' });
    const ctrlCmd = [...mock.nodes.values()].find((n) => n.tags.includes('tasks_pipeline_control'));
    assert.ok(ctrlCmd && ctrlCmd.id.startsWith('cmd:'));
    assert.ok(ctrlCmd.tags.includes('agent_command') && ctrlCmd.tags.includes('status:queued'));
    assert.equal(ctrlCmd.body['door'], 'two_way');
    assert.equal((ctrlCmd.body['params'] as Record<string, unknown>)['action'], 'pause_dispatch');

    assert.ok(mock.requestedPaths.every((p) => p.startsWith('/api/v1/')));
  });

  it('handles 401, 403, and 409 CAS conflict cleanly in Direct-Store mode', async () => {
    const mock = createMockDirectStore();

    // 409 CAS conflict via stale expected_version
    await assert.rejects(
      () => tasksMod.postTaskJson(mock.client, 'PATCH', '/api/tasks/task-review', { expected_version: 999, status: 'done' }),
      (err: unknown) => err instanceof tasksMod.TaskApiError && err.status === 409 && err.code === 'E_CAS_CONFLICT',
    );

    // 401 auth wipe
    mock.forceNextStatus(401);
    await assert.rejects(
      () => tasksMod.singleFlightTasksGet(mock.client, '/api/tasks'),
      (err: unknown) => err instanceof tasksMod.TaskApiError && err.status === 401,
    );

    // 403 permission denied
    mock.forceNextStatus(403);
    await assert.rejects(
      () => tasksMod.singleFlightTasksGet(mock.client, '/api/tasks'),
      (err: unknown) => err instanceof tasksMod.TaskApiError && err.status === 403,
    );
  });

  it('auto-detects store URL via /config.json, caches 404/empty stores cleanly, fails closed on unknown storeId, and honors legacy override', async () => {
    const mock = createMockDirectStore();
    const probedUrls: string[] = [];
    const autoClient = {
      directStore: { autoDetect: true as const },
      async fetch(input: RequestInfo | URL, init?: RequestInit): Promise<Response> {
        const urlStr = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
        probedUrls.push(urlStr);
        return mock.client.fetch(input, init);
      },
    };
    const res = await tasksMod.singleFlightTasksGet(autoClient, '/api/tasks');
    assert.equal(res.status, 200);
    assert.ok(probedUrls.includes('/config.json'));
    assert.ok(probedUrls.some((u) => u.startsWith('http://store.local:9900/api/v1/')));

    // Unknown explicit storeId must fail closed (never silently fall back to stores[0]).
    await assert.rejects(
      () => tasksMod.singleFlightTasksGet(autoClient, '/api/tasks?store_id=nonexistent', {
        directStore: { mode: 'direct', autoDetect: true, storeId: 'nonexistent' },
      }),
      (err: unknown) => err instanceof tasksMod.TaskApiError && err.status === 404 && err.code === 'E_UNKNOWN_STORE',
    );

    // /config.json returning 404 caches negative (only 1 /config.json call across repeated GETs) and stays legacy.
    let cfgProbeCount = 0;
    const legacyPaths: string[] = [];
    const shell404Client = {
      directStore: { autoDetect: true as const },
      async fetch(input: RequestInfo | URL): Promise<Response> {
        const urlStr = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
        if (urlStr === '/config.json') {
          cfgProbeCount += 1;
          return new Response('not found', { status: 404 });
        }
        legacyPaths.push(urlStr);
        return new Response(JSON.stringify({ ok: true, tasks: [], total: 0 }), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        });
      },
    };
    await tasksMod.singleFlightTasksGet(shell404Client, '/api/tasks');
    await tasksMod.singleFlightTasksGet(shell404Client, '/api/tasks');
    assert.equal(cfgProbeCount, 1);
    assert.deepEqual(legacyPaths, ['/api/tasks', '/api/tasks']);

    // configureTasksDirectStore(client, false) overrides a client.directStore property.
    const overrideClient = {
      directStore: { mode: 'direct' as const },
      async fetch(input: RequestInfo | URL): Promise<Response> {
        const urlStr = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
        return new Response(JSON.stringify({ ok: true, tasks: [{ id: urlStr, title: 'legacy' }], total: 1 }), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        });
      },
    };
    tasksMod.configureTasksDirectStore(overrideClient, false);
    const overRes = await tasksMod.singleFlightTasksGet(overrideClient, '/api/tasks');
    assert.equal(overRes.status, 200);
  });
});

interface DeltaMockEvent {
  seq: number;
  kind: string;
  actor: string;
  target: string;
  payload: Record<string, unknown>;
  created_at: number;
}

function createDeltaMockDirectStore(opts: {
  storeUid?: string;
  schemaVersion?: number;
  revEpoch?: string;
  aclEpoch?: number;
  viewerScope?: string;
} = {}) {
  let seq = 20;
  let storeUid = opts.storeUid ?? '0123456789abcdef0123456789abcdef';
  let schemaVersion = opts.schemaVersion ?? 1;
  let revEpoch = opts.revEpoch ?? 'ep_delta_v1';
  let aclEpoch = opts.aclEpoch ?? 1;
  let viewerScope = opts.viewerScope ?? 'aabbccdd11223344';
  let taskDomainRev = 10;
  let propDomainRev = 5;
  let inboxDomainRev = 3;
  let tableRevs: Record<string, number> = { store_members: 3 };
  let taskPageExhausted = true;
  let taskPageNextBeforeTs: number | null = null;
  let taskPageNextBeforeId: string | null = null;
  let forceEventsStatus: number | null = null;
  let forceNextReadStatus: number | null = null;
  let forceResyncReason: string | null = null;
  let forceTruncated = false;
  let eventsPageBatchSize: number | null = null;
  let skewTaggedSeqs: Record<string, number> | null = null;
  let eventsPageMetaOverride: Partial<{ store_uid: string; schema_version: number; rev_epoch: string; acl_epoch: number; viewerScope: string }> | null = null;
  let eventsPageHook: ((req: Record<string, unknown>) => Promise<void> | void) | null = null;
  let taggedPageHook: ((tag: string, req: Record<string, unknown>) => Promise<void> | void) | null = null;

  const nodes = new Map<string, MockNode>();
  const edges: MockEdge[] = [];
  const events: DeltaMockEvent[] = [];
  const calls = {
    tagged_page: [] as Array<{ tag: string; query: Record<string, unknown> }>,
    events_page: [] as Array<Record<string, unknown>>,
    read: [] as Array<Record<string, unknown>>,
    table_revs: 0,
  };

  const seed = (n: MockNode) => nodes.set(n.id, { ...n, tags: [...n.tags], body: { ...n.body } });
  const seedEdge = (e: MockEdge) => edges.push({ ...e });

  seed({
    id: 'task-p',
    owner: 'human:alice',
    tags: ['task', 'status:in_progress', 'priority:0'],
    body: { id: 'task-p', title: 'Parent', status: 'in_progress', priority: 0, owner: 'alice', channel: 'general' },
    version: 2,
    updated_at: 2_000,
  });
  seed({
    id: 'task-c1',
    owner: 'agent:w1',
    tags: ['task', 'status:in_progress', 'priority:1'],
    body: { id: 'task-c1', title: 'Child 1', status: 'in_progress', priority: 1, owner: 'w1', channel: 'general' },
    version: 2,
    updated_at: 2_100,
  });
  seed({
    id: 'task-pre',
    owner: 'agent:w1',
    tags: ['task', 'status:in_progress', 'priority:1'],
    body: { id: 'task-pre', title: 'Prereq', status: 'in_progress', priority: 1, owner: 'w1', channel: 'general' },
    version: 1,
    updated_at: 2_050,
  });
  seed({
    id: 'task-dep',
    owner: 'agent:w2',
    tags: ['task', 'status:todo', 'priority:2'],
    body: { id: 'task-dep', title: 'Dependent', status: 'todo', priority: 2, owner: 'w2', channel: 'general', reviewers: ['rev-1', 'rev-2'] },
    version: 1,
    updated_at: 2_200,
  });
  seed({
    id: 'prop-d1',
    owner: 'agent:w1',
    tags: ['task_proposal', 'status:pending'],
    body: { title: 'Proposal 1', status: 'pending' },
    version: 1,
    updated_at: 2_010,
  });
  seed({
    id: 'inbox-d1',
    owner: 'agent:w1',
    tags: ['inbox'],
    body: { kind: 'tool_access_request', title: 'Approve net', status: 'pending' },
    version: 1,
    updated_at: 2_020,
  });
  seedEdge({ src: 'task-c1', dst: 'node:task-p', kind: 'subtask_of', created_at: 2_100 });
  seedEdge({ src: 'task-dep', dst: 'node:task-pre', kind: 'depends_on', created_at: 2_200 });

  const makeEtag = (domain: string, domRev: number, vScope = viewerScope, aEpoch = aclEpoch, qhash = '0123456789abcdef') =>
    `W/"${domain}:${storeUid.slice(0, 12)}:${vScope}:${domRev}:${aEpoch}:${qhash}"`;

  const syncHeaders = (hdrSeq: number, etag?: string): Record<string, string> => ({
    'content-type': 'application/json',
    'x-imp-store-uid': storeUid,
    'x-imp-store-schema-version': String(schemaVersion),
    'x-imp-rev-epoch': revEpoch,
    'x-imp-store-seq': String(hdrSeq),
    'x-imp-store-floor-seq': '0',
    ...(etag ? { etag } : {}),
  });

  const emitEvent = (kind: string, target: string, payload: Record<string, unknown>, actor = 'human:alice', forcedSeq?: number): number => {
    seq = forcedSeq !== undefined ? Math.max(seq, forcedSeq) : seq + 1;
    const evSeq = forcedSeq ?? seq;
    events.push({ seq: evSeq, kind, actor, target, payload, created_at: evSeq * 1_000 });
    return evSeq;
  };

  const upsertTaskNode = (n: MockNode, optsPut: { bodyOmitted?: boolean; emit?: boolean; forcedSeq?: number } = {}) => {
    nodes.set(n.id, { ...n, tags: [...n.tags], body: { ...n.body } });
    if (n.tags.includes('task')) taskDomainRev = (optsPut.forcedSeq ?? seq + 1);
    if (n.tags.includes('task_proposal')) propDomainRev = (optsPut.forcedSeq ?? seq + 1);
    if (n.tags.includes('inbox')) inboxDomainRev = (optsPut.forcedSeq ?? seq + 1);
    if (optsPut.emit !== false) {
      const pl: Record<string, unknown> = {
        id: n.id,
        tags: [...n.tags],
        owner: n.owner,
        version: n.version,
        ...(optsPut.bodyOmitted ? { body_omitted: true } : { body: { ...n.body } }),
      };
      emitEvent('node.put', n.id, pl, n.owner, optsPut.forcedSeq);
    }
  };

  const client = {
    directStore: { mode: 'direct' as const, storeId: 'default', principal: 'alice' },
    async fetch(input: RequestInfo | URL, init?: RequestInit): Promise<Response> {
      const urlStr = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
      const u = new URL(urlStr, 'http://imp.local');
      const rawBody = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : {};

      if (u.pathname.endsWith('/api/v1/table_revs')) {
        calls.table_revs += 1;
        return new Response(JSON.stringify({ revs: tableRevs }), { status: 200, headers: syncHeaders(seq) });
      }

      if (u.pathname.endsWith('/api/v1/read')) {
        calls.read.push(rawBody);
        if (forceNextReadStatus !== null) {
          const st = forceNextReadStatus;
          forceNextReadStatus = null;
          return new Response(JSON.stringify({ error: `HTTP ${st}` }), { status: st, headers: syncHeaders(seq) });
        }
        const evalRead = (r: Record<string, unknown>): Record<string, unknown> => {
          if (r['Node']) {
            const id = String((r['Node'] as Record<string, unknown>)['id']);
            return { Node: nodes.get(id) ?? null };
          }
          if (r['Edges']) {
            const e = r['Edges'] as Record<string, unknown>;
            const matched = edges.filter((ed) =>
              (e['src'] ? ed.src === e['src'] : true)
              && (e['dst'] ? ed.dst === e['dst'] : true)
              && (e['kind'] ? ed.kind === e['kind'] : true));
            return { Edges: matched };
          }
          return {};
        };
        const read = rawBody['read'] as Record<string, unknown>;
        if (read['Snapshot']) {
          const snap = read['Snapshot'] as { reads?: Array<Record<string, unknown>> };
          const reads = snap.reads ?? [];
          if (reads.length > 64) {
            return new Response(JSON.stringify({ error: 'snapshot exceeds 64 reads' }), { status: 400, headers: syncHeaders(seq) });
          }
          return new Response(
            JSON.stringify({ result: { Snapshot: { seq, results: reads.map(evalRead) } } }),
            { status: 200, headers: syncHeaders(seq, makeEtag('read', seq)) },
          );
        }
        return new Response(JSON.stringify({ result: evalRead(read) }), { status: 200, headers: syncHeaders(seq) });
      }

      if (u.pathname.endsWith('/api/v1/query')) {
        const op = rawBody['op'];
        const q = (rawBody['query'] ?? {}) as Record<string, unknown>;
        if (op === 'tagged_page') {
          const tag = String(q['tag'] ?? '');
          calls.tagged_page.push({ tag, query: q });
          if (taggedPageHook) await taggedPageHook(tag, q);
          const excl = (q['exclusion'] ?? {}) as { exclude_tags?: string[] };
          const excludeSet = new Set(excl.exclude_tags ?? []);
          const items = [...nodes.values()]
            .filter((n) => n.tags.includes(tag) && !n.tags.some((t) => excludeSet.has(t)))
            .map((n) => ({
              created_at: n.updated_at,
              node: { ...n, tags: [...n.tags], body: { ...n.body } },
              out_edges: q['include_out_edges'] !== false ? edges.filter((e) => e.src === n.id) : [],
            }));
          const domRev = tag === 'task' ? taskDomainRev : tag === 'task_proposal' ? propDomainRev : inboxDomainRev;
          const hdrSeq = skewTaggedSeqs && tag in skewTaggedSeqs ? skewTaggedSeqs[tag]! : seq;
          const exhausted = tag === 'task' ? taskPageExhausted : true;
          return new Response(
            JSON.stringify({
              result: {
                items,
                exhausted,
                ...(tag === 'task' && !exhausted && taskPageNextBeforeTs !== null ? { next_before_ts: taskPageNextBeforeTs } : {}),
                ...(tag === 'task' && !exhausted && taskPageNextBeforeId !== null ? { next_before_id: taskPageNextBeforeId } : {}),
              },
            }),
            { status: 200, headers: syncHeaders(hdrSeq, makeEtag('query', domRev)) },
          );
        }
        if (op === 'events_page') {
          calls.events_page.push(q);
          if (eventsPageHook) await eventsPageHook(q);
          if (forceEventsStatus !== null) {
            const st = forceEventsStatus;
            forceEventsStatus = null;
            return new Response(JSON.stringify({ error: `HTTP ${st}` }), { status: st, headers: syncHeaders(seq) });
          }
          const sinceSeq = Number(q['since_seq'] ?? 0);
          const kinds = Array.isArray(q['kinds']) ? new Set(q['kinds'].map(String)) : null;
          const resMetaUid = eventsPageMetaOverride?.store_uid ?? storeUid;
          const resMetaSchema = eventsPageMetaOverride?.schema_version ?? schemaVersion;
          const resMetaEpoch = eventsPageMetaOverride?.rev_epoch ?? revEpoch;
          const resMetaAcl = eventsPageMetaOverride?.acl_epoch ?? aclEpoch;
          const resViewerScope = eventsPageMetaOverride?.viewerScope ?? viewerScope;
          if (forceResyncReason !== null) {
            const reason = forceResyncReason;
            forceResyncReason = null;
            return new Response(
              JSON.stringify({
                result: {
                  store_uid: resMetaUid,
                  schema_version: resMetaSchema,
                  rev_epoch: resMetaEpoch,
                  acl_epoch: resMetaAcl,
                  since_seq: sinceSeq,
                  head_seq: seq,
                  events_floor_seq: 0,
                  next_since: seq,
                  has_more: false,
                  truncated: false,
                  resync_required: true,
                  resync_reason: reason,
                  events: [],
                },
              }),
              { status: 200, headers: syncHeaders(seq, makeEtag('query', seq, resViewerScope, resMetaAcl)) },
            );
          }
          if (typeof q['rev_epoch'] === 'string' && q['rev_epoch'] !== resMetaEpoch) {
            return new Response(
              JSON.stringify({
                result: {
                  store_uid: resMetaUid, schema_version: resMetaSchema, rev_epoch: resMetaEpoch, acl_epoch: resMetaAcl,
                  since_seq: sinceSeq, head_seq: seq, events_floor_seq: 0, next_since: seq,
                  has_more: false, truncated: false, resync_required: true, resync_reason: 'rev_epoch_changed', events: [],
                },
              }),
              { status: 200, headers: syncHeaders(seq, makeEtag('query', seq, resViewerScope, resMetaAcl)) },
            );
          }
          if (typeof q['acl_epoch'] === 'number' && q['acl_epoch'] !== resMetaAcl) {
            return new Response(
              JSON.stringify({
                result: {
                  store_uid: resMetaUid, schema_version: resMetaSchema, rev_epoch: resMetaEpoch, acl_epoch: resMetaAcl,
                  since_seq: sinceSeq, head_seq: seq, events_floor_seq: 0, next_since: seq,
                  has_more: false, truncated: false, resync_required: true, resync_reason: 'acl_changed', events: [],
                },
              }),
              { status: 200, headers: syncHeaders(seq, makeEtag('query', seq, resViewerScope, resMetaAcl)) },
            );
          }
          const matching = events
            .filter((ev) => ev.seq > sinceSeq && (!kinds || kinds.size === 0 || kinds.has(ev.kind)))
            .sort((a, b) => a.seq - b.seq);
          const batchCap = eventsPageBatchSize ?? Number(q['limit'] ?? 500);
          const pageEvents = matching.slice(0, batchCap);
          const hasMore = matching.length > pageEvents.length;
          const nextSince = hasMore ? pageEvents[pageEvents.length - 1]!.seq : seq;
          const truncated = forceTruncated;
          forceTruncated = false;
          return new Response(
            JSON.stringify({
              result: {
                store_uid: resMetaUid,
                schema_version: resMetaSchema,
                rev_epoch: resMetaEpoch,
                acl_epoch: resMetaAcl,
                since_seq: sinceSeq,
                head_seq: seq,
                events_floor_seq: 0,
                next_since: nextSince,
                has_more: hasMore,
                truncated,
                resync_required: false,
                events: pageEvents,
              },
            }),
            { status: 200, headers: syncHeaders(seq, makeEtag('query', seq, resViewerScope, resMetaAcl)) },
          );
        }
        return new Response(JSON.stringify({ error: 'unknown query op' }), { status: 400, headers: syncHeaders(seq) });
      }
      return new Response(JSON.stringify({ error: `Unhandled ${u.pathname}` }), { status: 404 });
    },
  };

  return {
    client,
    nodes,
    edges,
    events,
    calls,
    getSeq: () => seq,
    emitEvent,
    upsertTaskNode,
    addEdge: (e: MockEdge) => {
      edges.push({ ...e });
      emitEvent('edge.put', e.dst, { src: e.src, dst: e.dst, kind: e.kind });
      taskDomainRev = seq;
    },
    deleteEdge: (src: string, dst: string, kind: string) => {
      for (let i = edges.length - 1; i >= 0; i -= 1) {
        if (edges[i]!.src === src && edges[i]!.dst === dst && edges[i]!.kind === kind) edges.splice(i, 1);
      }
      emitEvent('edge.deleted', dst, { src, dst, kind });
      taskDomainRev = seq;
    },
    deleteNode: (id: string) => {
      const cur = nodes.get(id);
      nodes.delete(id);
      emitEvent('node.deleted', id, { id, tags: cur?.tags ?? ['task'], owner: cur?.owner ?? 'human:alice' });
      taskDomainRev = seq;
    },
    addTags: (id: string, delta: string[]) => {
      const cur = nodes.get(id)!;
      cur.tags = [...new Set([...cur.tags, ...delta])];
      cur.version += 1;
      cur.updated_at = (seq + 1) * 1_000;
      emitEvent('node.tags_added', id, { id, delta, tags: [...cur.tags], version: cur.version });
      taskDomainRev = seq;
    },
    removeTags: (id: string, delta: string[]) => {
      const cur = nodes.get(id)!;
      const rm = new Set(delta);
      cur.tags = cur.tags.filter((t) => !rm.has(t));
      cur.version += 1;
      cur.updated_at = (seq + 1) * 1_000;
      emitEvent('node.tags_removed', id, { id, delta, tags: [...cur.tags], version: cur.version });
      taskDomainRev = seq;
    },
    bumpTableRev: (t: string) => { tableRevs = { ...tableRevs, [t]: (tableRevs[t] ?? 0) + 1 }; },
    setCappedWindow: (nextTs: number | null, nextId: string | null) => {
      taskPageExhausted = nextTs === null;
      taskPageNextBeforeTs = nextTs;
      taskPageNextBeforeId = nextId;
    },
    setForceEventsStatus: (st: number | null) => { forceEventsStatus = st; },
    setForceNextReadStatus: (st: number | null) => { forceNextReadStatus = st; },
    setForceResyncReason: (r: string | null) => { forceResyncReason = r; },
    setForceTruncated: (v: boolean) => { forceTruncated = v; },
    setEventsPageBatchSize: (n: number | null) => { eventsPageBatchSize = n; },
    setSkewTaggedSeqs: (m: Record<string, number> | null) => { skewTaggedSeqs = m; },
    setEventsPageMetaOverride: (m: typeof eventsPageMetaOverride) => { eventsPageMetaOverride = m; },
    setEventsPageHook: (fn: typeof eventsPageHook) => { eventsPageHook = fn; },
    setTaggedPageHook: (fn: typeof taggedPageHook) => { taggedPageHook = fn; },
    setRevEpoch: (ep: string) => { revEpoch = ep; },
    setAclEpoch: (ae: number) => { aclEpoch = ae; },
    setStoreUid: (uid: string) => { storeUid = uid; },
    setSchemaVersion: (sv: number) => { schemaVersion = sv; },
    setViewerScope: (vs: string) => { viewerScope = vs; },
  };
}

describe('packages/tasks/ui RC S8d: Direct-Store incremental events_page delta merge & scoped ETag/304', () => {
  it('uses events_page on repeat uncursored refreshes, ignores unrelated message/usage churn with 0 tagged_page calls + 304, and falls back on bypassEtag', async () => {
    const mock = createDeltaMockDirectStore();
    const r1 = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500');
    assert.equal(r1.status, 200);
    assert.equal(mock.calls.tagged_page.length, 3);
    assert.equal(mock.calls.events_page.length, 0);
    assert.ok(r1.etag?.includes('store_members=3'));

    // Unrelated message & usage events + unrelated message edge advance head_seq.
    mock.emitEvent('node.put', 'msg-99', { id: 'msg-99', tags: ['message'], owner: 'human:alice', version: 1, body: { text: 'hello' } });
    mock.emitEvent('node.put', 'usage-99', { id: 'usage-99', tags: ['usage'], owner: 'agent:w1', version: 1, body: { tokens: 42 } });
    mock.emitEvent('edge.put', 'node:thr-99', { src: 'msg-99', dst: 'node:thr-99', kind: 'replies_to' });

    const r2 = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500', {
      etag: r1.etag,
      cachedRaw: r1.raw,
    });
    assert.equal(r2.status, 304);
    assert.equal(r2.notModified, true);
    assert.equal(r2.raw, r1.raw);
    assert.equal(r2.etag, r1.etag);
    assert.equal(mock.calls.tagged_page.length, 3, '0 additional tagged_page calls on 0-delta refresh');
    assert.equal(mock.calls.events_page.length, 1);
    assert.equal(mock.calls.events_page[0]!['since_seq'], 20);
    assert.equal(mock.calls.events_page[0]!['rev_epoch'], 'ep_delta_v1');
    assert.equal(mock.calls.events_page[0]!['acl_epoch'], 1);
    assert.deepEqual(mock.calls.events_page[0]!['kinds'], [
      'node.put', 'node.deleted', 'node.tags_added', 'node.tags_removed', 'edge.put', 'edge.deleted',
    ]);

    // Next refresh must pass the advanced since_seq (23).
    const r3 = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500', {
      etag: r2.etag,
      cachedRaw: r1.raw,
    });
    assert.equal(r3.status, 304);
    assert.equal(mock.calls.events_page.length, 2);
    assert.equal(mock.calls.events_page[1]!['since_seq'], 23);
    assert.equal(mock.calls.tagged_page.length, 3);

    // bypassEtag forces full tagged_page reload.
    const r4 = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500', {
      etag: r3.etag,
      cachedRaw: r1.raw,
      bypassEtag: true,
    });
    assert.equal(r4.status, 200);
    assert.equal(mock.calls.tagged_page.length, 6);
  });

  it('Edge Case 1: backfills body_omitted & unseen tags_added via /api/v1/read, removes superseded/untagged/deleted tasks updating parent rollups, ignores stale lower-version events, and merges proposals/inbox', async () => {
    const mock = createDeltaMockDirectStore();
    const r1 = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500');
    assert.equal(r1.status, 200);
    const taggedBefore = mock.calls.tagged_page.length;

    // 1. body_omitted: true on a large task (>16 KiB) must backfill full body via /api/v1/read.
    const largeDesc = 'x'.repeat(18_000);
    mock.upsertTaskNode(
      {
        id: 'task-large',
        owner: 'agent:w1',
        tags: ['task', 'status:in_progress', 'priority:0'],
        body: { id: 'task-large', title: 'Large Task', description: largeDesc, status: 'in_progress', priority: 0, owner: 'w1', channel: 'general' },
        version: 1,
        updated_at: 21_000,
      },
      { bodyOmitted: true },
    );
    mock.addEdge({ src: 'task-large', dst: 'node:task-p', kind: 'subtask_of', created_at: 21_000 });

    // 2. node.tags_added adding 'task' to a previously unseen node must backfill full node + outEdges.
    mock.nodes.set('task-unseen', {
      id: 'task-unseen',
      owner: 'agent:w2',
      tags: ['draft'],
      body: { id: 'task-unseen', title: 'Promoted From Draft', status: 'todo', priority: 2, owner: 'w2', channel: 'general' },
      version: 1,
      updated_at: 21_500,
    });
    mock.edges.push({ src: 'task-unseen', dst: 'node:task-p', kind: 'subtask_of', created_at: 21_500 });
    mock.addTags('task-unseen', ['task', 'status:todo']);

    // 3. Stale lower-version event on task-c1 (current version 2 -> stale version 1) must be ignored.
    mock.emitEvent('node.put', 'task-c1', {
      id: 'task-c1',
      tags: ['task', 'status:archived'],
      owner: 'agent:w1',
      version: 1,
      body: { id: 'task-c1', title: 'STALE OVERWRITE', status: 'archived', priority: 4 },
    });

    // 4. Proposal & inbox delta updates.
    mock.upsertTaskNode({
      id: 'prop-d2',
      owner: 'agent:w2',
      tags: ['task_proposal', 'status:pending'],
      body: { title: 'Proposal 2', status: 'pending' },
      version: 1,
      updated_at: 22_000,
    });
    mock.upsertTaskNode({
      id: 'inbox-d2',
      owner: 'agent:w2',
      tags: ['inbox'],
      body: { kind: 'tool_access_request', title: 'Approve exec', status: 'pending' },
      version: 1,
      updated_at: 22_100,
    });

    const r2 = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500', {
      etag: r1.etag,
      cachedRaw: r1.raw,
    });
    assert.equal(r2.status, 200);
    assert.equal(mock.calls.tagged_page.length, taggedBefore, '0 tagged_page calls during delta + backfill');
    assert.ok(mock.calls.read.length >= 1, 'backfilled via /api/v1/read');

    const p2 = tasksMod.parseTasksListResponse(r2.raw)!;
    const largeRow = p2.tasks.find((t) => t.id === 'task-large')!;
    assert.equal(largeRow.title, 'Large Task');
    assert.equal(largeRow.description, largeDesc);
    assert.equal(largeRow.parent_id, 'task-p');

    const unseenRow = p2.tasks.find((t) => t.id === 'task-unseen')!;
    assert.equal(unseenRow.title, 'Promoted From Draft');
    assert.equal(unseenRow.parent_id, 'task-p');

    const c1Row = p2.tasks.find((t) => t.id === 'task-c1')!;
    assert.equal(c1Row.title, 'Child 1', 'stale lower-version event ignored');
    assert.equal(c1Row.status, 'in_progress');

    const parent2 = p2.tasks.find((t) => t.id === 'task-p')!;
    assert.equal(parent2.rollup?.leaf_total, 3);
    assert.equal(p2.proposals.length, 2);
    assert.equal(p2.pending_tool_access_count, 2);

    // 5. Drop 'task' via node.tags_removed, add 'superseded' via node.put, and delete via node.deleted.
    mock.removeTags('task-unseen', ['task']);
    mock.upsertTaskNode({
      ...mock.nodes.get('task-large')!,
      tags: ['task', 'status:in_progress', 'superseded'],
      version: 2,
      updated_at: 25_000,
    });
    mock.deleteNode('task-c1');

    const r3 = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500', {
      etag: r2.etag,
      cachedRaw: r2.raw,
    });
    assert.equal(r3.status, 200);
    assert.equal(mock.calls.tagged_page.length, taggedBefore);

    const p3 = tasksMod.parseTasksListResponse(r3.raw)!;
    assert.equal(p3.tasks.some((t) => t.id === 'task-unseen'), false);
    assert.equal(p3.tasks.some((t) => t.id === 'task-large'), false);
    assert.equal(p3.tasks.some((t) => t.id === 'task-c1'), false);
    const parent3 = p3.tasks.find((t) => t.id === 'task-p')!;
    assert.deepEqual(parent3.children_ids, []);
    assert.equal(parent3.rollup, null);

    // Full reload parity check.
    const full = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500', { bypassEtag: true });
    const pFull = tasksMod.parseTasksListResponse(full.raw)!;
    assert.deepEqual(p3.tasks.map((t) => t.id).sort(), pFull.tasks.map((t) => t.id).sort());
    assert.deepEqual(p3.tasks.find((t) => t.id === 'task-p')?.rollup, pFull.tasks.find((t) => t.id === 'task-p')?.rollup);
  });

  it('Edge Case 2: falls back to full tagged_page on removal when capped (nextBeforeTs !== null), and always uses tagged_page on cursored pages', async () => {
    const mock = createDeltaMockDirectStore();
    mock.setCappedWindow(1_500, 'task-500');

    const r1 = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500');
    assert.equal(r1.status, 200);
    assert.equal(mock.calls.tagged_page.length, 3);

    // Unrelated event on capped page still uses events_page -> 304 (0 tagged_page).
    mock.emitEvent('node.put', 'msg-cap', { id: 'msg-cap', tags: ['message'], owner: 'human:alice', version: 1, body: { text: 'noop' } });
    const r2 = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500', { etag: r1.etag, cachedRaw: r1.raw });
    assert.equal(r2.status, 304);
    assert.equal(mock.calls.tagged_page.length, 3);

    // Deleting a task while nextBeforeTs !== null must fall back to full fetchStoreTaggedNodes so task-501 slides in.
    mock.nodes.set('task-501', {
      id: 'task-501',
      owner: 'agent:w1',
      tags: ['task', 'status:todo', 'priority:2'],
      body: { id: 'task-501', title: 'Slid into window', status: 'todo', priority: 2, owner: 'w1', channel: 'general' },
      version: 1,
      updated_at: 1_400,
    });
    mock.deleteNode('task-c1');

    const r3 = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500', { etag: r2.etag, cachedRaw: r1.raw });
    assert.equal(r3.status, 200);
    assert.equal(mock.calls.tagged_page.length, 6, 'capped-window delete triggered full tagged_page reload');
    const p3 = tasksMod.parseTasksListResponse(r3.raw)!;
    assert.ok(p3.tasks.some((t) => t.id === 'task-501'), '501st task slid into view');

    // Cursored pages always bypass events_page and use fetchStoreTaggedNodes.
    const evBefore = mock.calls.events_page.length;
    const tpBefore = mock.calls.tagged_page.length;
    await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500&before_ts=1500&before_id=task-500');
    assert.equal(mock.calls.events_page.length, evBefore);
    assert.equal(mock.calls.tagged_page.length, tpBefore + 3);

    await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500&cursor_ts=1500&cursor_id=task-500');
    assert.equal(mock.calls.events_page.length, evBefore);
    assert.equal(mock.calls.tagged_page.length, tpBefore + 6);
  });

  it('Edge Case 3: edge.put / edge.deleted (subtask_of, depends_on, approves with node: prefix) and child/prereq moving to done match full reload identically', async () => {
    const mock = createDeltaMockDirectStore();
    const r1 = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500');
    const p1 = tasksMod.parseTasksListResponse(r1.raw)!;
    assert.equal(p1.tasks.find((t) => t.id === 'task-p')?.rollup?.leaf_done, 0);
    assert.equal(p1.tasks.find((t) => t.id === 'task-dep')?.prerequisites[0]?.resolved, false);
    assert.equal(p1.tasks.find((t) => t.id === 'task-dep')?.review?.approvals, 0);

    // Move child & prereq to done, add new child via subtask_of edge, add approves edge (with node: prefix).
    mock.upsertTaskNode({
      ...mock.nodes.get('task-c1')!,
      tags: ['task', 'status:done', 'priority:1'],
      body: { ...mock.nodes.get('task-c1')!.body, status: 'done', completed_at_ms: 21_000 },
      version: 3,
      updated_at: 21_000,
    });
    mock.upsertTaskNode({
      ...mock.nodes.get('task-pre')!,
      tags: ['task', 'status:done', 'priority:1'],
      body: { ...mock.nodes.get('task-pre')!.body, status: 'done', completed_at_ms: 21_500 },
      version: 2,
      updated_at: 21_500,
    });
    mock.addEdge({ src: 'task-dep', dst: 'node:task-p', kind: 'subtask_of', created_at: 22_000 });
    mock.addEdge({ src: 'human:rev-1', dst: 'node:task-dep', kind: 'approves', created_at: 22_100 });

    const r2 = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500', { etag: r1.etag, cachedRaw: r1.raw });
    assert.equal(r2.status, 200);
    assert.equal(mock.calls.tagged_page.length, 3);
    const p2 = tasksMod.parseTasksListResponse(r2.raw)!;
    const parent2 = p2.tasks.find((t) => t.id === 'task-p')!;
    assert.equal(parent2.rollup?.leaf_total, 2);
    assert.equal(parent2.rollup?.leaf_done, 1);
    assert.equal(parent2.rollup?.active_leaves, 0);
    assert.equal(parent2.rollup?.live, false);
    const dep2 = p2.tasks.find((t) => t.id === 'task-dep')!;
    assert.equal(dep2.parent_id, 'task-p');
    assert.equal(dep2.prerequisites[0]?.resolved, true);
    assert.equal(dep2.review?.approvals, 1);

    // Delete depends_on and approves edges.
    mock.deleteEdge('task-dep', 'node:task-pre', 'depends_on');
    mock.deleteEdge('human:rev-1', 'node:task-dep', 'approves');
    const r3 = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500', { etag: r2.etag, cachedRaw: r2.raw });
    assert.equal(r3.status, 200);
    assert.equal(mock.calls.tagged_page.length, 3);
    const p3 = tasksMod.parseTasksListResponse(r3.raw)!;
    const dep3 = p3.tasks.find((t) => t.id === 'task-dep')!;
    assert.deepEqual(dep3.depends_on, []);
    assert.deepEqual(dep3.prerequisites, []);
    assert.equal(dep3.review?.approvals, 0);

    // Verify exact parity with a full bypassEtag reload.
    const full = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500', { bypassEtag: true });
    const pFull = tasksMod.parseTasksListResponse(full.raw)!;
    assert.deepEqual(p3.tasks.find((t) => t.id === 'task-p')?.rollup, pFull.tasks.find((t) => t.id === 'task-p')?.rollup);
    assert.deepEqual(p3.tasks.find((t) => t.id === 'task-dep')?.prerequisites, pFull.tasks.find((t) => t.id === 'task-dep')?.prerequisites);
    assert.deepEqual(p3.tasks.find((t) => t.id === 'task-pre')?.unblocks_count, pFull.tasks.find((t) => t.id === 'task-pre')?.unblocks_count);
  });

  it('Edge Case 4: fails closed on all 7 resync_reasons, truncated, has_more past cap, >50 backfills, header/revTag mismatch, 400, and clears/evicts on 401, 403, purge & scope switch', async () => {
    const { purgeInstance } = await import('@imp/core/idb');
    const mock = createDeltaMockDirectStore();

    // Arm initial cursor.
    let res = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500');
    assert.equal(mock.calls.tagged_page.length, 3);

    // All 7 resync_required reasons must fall back to full tagged_page.
    for (const reason of ['compacted', 'cursor_ahead', 'gap_exceeded', 'rev_epoch_changed', 'acl_changed', 'store_changed', 'schema_changed']) {
      const before = mock.calls.tagged_page.length;
      mock.setForceResyncReason(reason);
      res = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500', { etag: res.etag, cachedRaw: res.raw });
      assert.equal(mock.calls.tagged_page.length, before + 3, `resync_reason=${reason} fell back to tagged_page`);
    }

    // truncated: true falls back.
    {
      const before = mock.calls.tagged_page.length;
      mock.setForceTruncated(true);
      res = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500', { etag: res.etag, cachedRaw: res.raw });
      assert.equal(mock.calls.tagged_page.length, before + 3, 'truncated=true fell back to tagged_page');
    }

    // has_more past bounded page cap (4) falls back.
    {
      const before = mock.calls.tagged_page.length;
      for (let i = 0; i < 6; i += 1) {
        mock.emitEvent('node.put', `msg-hm-${i}`, { id: `msg-hm-${i}`, tags: ['message'], owner: 'human:alice', version: 1, body: {} });
      }
      mock.setEventsPageBatchSize(1);
      res = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500', { etag: res.etag, cachedRaw: res.raw });
      mock.setEventsPageBatchSize(null);
      assert.equal(mock.calls.tagged_page.length, before + 3, 'has_more past cap fell back to tagged_page');
    }

    // >50 backfills falls back without issuing unbounded /api/v1/read calls.
    {
      const before = mock.calls.tagged_page.length;
      const readsBefore = mock.calls.read.length;
      for (let i = 0; i < 51; i += 1) {
        mock.emitEvent('node.put', `task-bf-${i}`, {
          id: `task-bf-${i}`,
          tags: ['task', 'status:todo'],
          owner: 'agent:w1',
          version: 1,
          body_omitted: true,
        });
      }
      res = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500', { etag: res.etag, cachedRaw: res.raw });
      assert.equal(mock.calls.tagged_page.length, before + 3, '>50 backfills fell back to tagged_page');
      assert.equal(mock.calls.read.length, readsBefore, '0 /api/v1/read calls when backfill count > 50');
    }

    // store_members revTag change falls back.
    {
      const before = mock.calls.tagged_page.length;
      mock.bumpTableRev('store_members');
      res = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500', { etag: res.etag, cachedRaw: res.raw });
      assert.equal(res.status, 200);
      assert.ok(res.etag?.includes('store_members=4'));
      assert.equal(mock.calls.tagged_page.length, before + 3, 'store_members revTag change fell back to tagged_page');
    }

    // viewerScope mismatch on events_page response ETag falls back fail-closed.
    {
      const before = mock.calls.tagged_page.length;
      mock.setEventsPageMetaOverride({ viewerScope: 'ffff000011112222' });
      res = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500', { etag: res.etag, cachedRaw: res.raw });
      mock.setEventsPageMetaOverride(null);
      assert.equal(mock.calls.tagged_page.length, before + 3, 'viewerScope mismatch fell back to tagged_page');
    }

    // 400 unsupported events_page falls back cleanly.
    {
      const before = mock.calls.tagged_page.length;
      mock.setForceEventsStatus(400);
      res = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500', { etag: res.etag, cachedRaw: res.raw });
      assert.equal(mock.calls.tagged_page.length, before + 3, '400 on events_page fell back to tagged_page');
    }

    // Strict keying per (instanceId, principalHash, storeId, viewerScope, includeProps):
    const deletedKeys: string[] = [];
    const pages = new Map<string, { payload: import('@imp/core/state').JsonValue }>();
    const makeCache = (instanceId: string, principalHash: string, storeId = 'default'): tasksMod.TasksOfflineCacheLike => ({
      partition: { instanceId, principalHash, storeId, dbName: `imp-ui-v2:${instanceId}:${principalHash}:${storeId}` },
      peekPage: (k) => (pages.has(k) ? { payload: pages.get(k)!.payload as never } : null),
      getPage: async (k) => (pages.has(k) ? { payload: pages.get(k)!.payload as never } : null),
      putPage: async (i) => { pages.set(i.key, { payload: i.payload }); return true; },
      deletePage: async (k) => { deletedKeys.push(k); pages.delete(k); },
    });
    const cacheA = makeCache('inst-delta-a', 'ph-alice', 'default');
    const scopeA = tasksMod.resolveTasksCacheScope({ client: mock.client, cache: cacheA, storeId: 'default', viewer: 'alice' });
    const cacheB = makeCache('inst-delta-b', 'ph-bob', 'default');
    const scopeB = tasksMod.resolveTasksCacheScope({ client: mock.client, cache: cacheB, storeId: 'default', viewer: 'bob' });

    const tpA0 = mock.calls.tagged_page.length;
    const rA0 = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?view=all&include_archived=false&include_proposals=true&limit=500', { scope: scopeA, cache: cacheA });
    assert.equal(mock.calls.tagged_page.length, tpA0 + 3);
    // Different partition/viewer must NOT reuse scopeA's delta state and clears prior scope's delta state!
    await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?view=all&include_archived=false&include_proposals=true&limit=500', { scope: scopeB, cache: cacheB });
    assert.equal(mock.calls.tagged_page.length, tpA0 + 6, 'different scope did not reuse delta state');
    // Returning to scopeA must re-fetch (scope switch cleared scopeA delta state).
    const rA = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?view=all&include_archived=false&include_proposals=true&limit=500', { scope: scopeA, cache: cacheA });
    assert.equal(mock.calls.tagged_page.length, tpA0 + 9, 'scope switch cleared prior scope delta state');
    assert.equal(rA.etag, rA0.etag);
    // Different includeProps (false) under same scope must NOT reuse includeProps=true delta state (and preserves includeProps=true)!
    await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?view=all&include_archived=false&include_proposals=false&limit=500', { scope: scopeA, cache: cacheA });
    assert.equal(mock.calls.tagged_page.length, tpA0 + 10, 'include_proposals=false armed its own delta state');

    // Persist a cached page for scopeA, then force 403 on events_page -> must evict cached page and clear delta state.
    const fkA = tasksMod.tasksListFilterKey(false, 'default');
    const pkA = tasksMod.tasksListPageKey(fkA, 500, null);
    await tasksMod.putTasksPage(mock.client, cacheA, scopeA, {
      key: pkA, scopeKey: tasksMod.tasksListScopeKey(fkA), kind: 'tasks', raw: rA.raw, etag: rA.etag,
    });
    assert.ok(pages.has(pkA));
    mock.setForceEventsStatus(403);
    await assert.rejects(
      () => tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?view=all&include_archived=false&include_proposals=true&limit=500', {
        scope: scopeA, cache: cacheA, etag: rA.etag, cachedRaw: rA.raw,
      }),
      (err: unknown) => err instanceof tasksMod.TaskApiError && err.status === 403,
    );
    assert.equal(pages.has(pkA), false, '403 evicted denied cached task page');
    assert.ok(deletedKeys.includes(pkA));

    // Next call after 403 must do a full tagged_page fetch (delta cursor was cleared).
    const tpAfter403 = mock.calls.tagged_page.length;
    const rAfter403 = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?view=all&include_archived=false&include_proposals=true&limit=500', { scope: scopeA, cache: cacheA });
    assert.equal(mock.calls.tagged_page.length, tpAfter403 + 3, 'delta cleared by 403');

    // onCrossTabPurge (purgeInstance) clears delta state for matching instance.
    await purgeInstance('inst-delta-a', { indexedDB: null, localStorage: null, sessionStorage: null });
    const tpAfterPurge = mock.calls.tagged_page.length;
    await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?view=all&include_archived=false&include_proposals=true&limit=500', { scope: scopeA, cache: cacheA });
    assert.equal(mock.calls.tagged_page.length, tpAfterPurge + 3, 'delta cleared by onCrossTabPurge');

    // 401 clears delta state.
    mock.setForceEventsStatus(401);
    await assert.rejects(
      () => tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?view=all&include_archived=false&include_proposals=true&limit=500', { scope: scopeA, cache: cacheA, etag: rAfter403.etag, cachedRaw: rAfter403.raw }),
      (err: unknown) => err instanceof tasksMod.TaskApiError && err.status === 401,
    );
    const tpAfter401 = mock.calls.tagged_page.length;
    await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?view=all&include_archived=false&include_proposals=true&limit=500', { scope: scopeA, cache: cacheA });
    assert.equal(mock.calls.tagged_page.length, tpAfter401 + 3, 'delta cleared by 401');
  });

  it('Edge Case 5: uses min x-imp-store-seq across initial parallel fetches and prevents older in-flight refresh from overwriting newer snapshot/epoch', async () => {
    const mock = createDeltaMockDirectStore();

    // 1. Initial parallel seq skew: task fetched at seq 20, inbox at seq 21, task_proposal at seq 22;
    //    task-c1 was updated at seq 21 (after task sub-read, before prop sub-read).
    mock.setSkewTaggedSeqs({ task: 20, inbox: 21, task_proposal: 22 });
    const r1 = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500');
    mock.setSkewTaggedSeqs(null);
    assert.equal(r1.status, 200);

    // Record the mutation that occurred at seq 21 (between task@20 and proposal@22).
    mock.upsertTaskNode(
      {
        ...mock.nodes.get('task-c1')!,
        body: { ...mock.nodes.get('task-c1')!.body, title: 'Updated During Skew' },
        version: 3,
        updated_at: 21_000,
      },
      { forcedSeq: 21 },
    );

    const r2 = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500', { etag: r1.etag, cachedRaw: r1.raw });
    assert.equal(mock.calls.events_page[0]!['since_seq'], 20, 'uses minimum x-imp-store-seq across initial parallel fetches');
    assert.equal(tasksMod.parseTasksListResponse(r2.raw)!.tasks.find((t) => t.id === 'task-c1')?.title, 'Updated During Skew');

    // 2. Concurrent in-flight refresh guard: slow older refresh vs fast newer epoch refresh.
    let releaseSlow!: () => void;
    const slowGate = new Promise<void>((r) => { releaseSlow = r; });
    let slowStarted!: () => void;
    const slowStartedP = new Promise<void>((r) => { slowStarted = r; });

    let firstEventsCall = true;
    mock.setEventsPageHook(async () => {
      if (firstEventsCall) {
        firstEventsCall = false;
        slowStarted();
        await slowGate;
      }
    });

    const slowP = tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500', {
      bypassInFlight: true,
      etag: r2.etag,
      cachedRaw: r2.raw,
    });
    await slowStartedP;

    // While slowP is paused on ep_delta_v1, server advances to ep_delta_v2 and a fast bypassEtag refresh lands!
    mock.setRevEpoch('ep_delta_v2');
    mock.upsertTaskNode({
      ...mock.nodes.get('task-c1')!,
      body: { ...mock.nodes.get('task-c1')!.body, title: 'Epoch 2 Title' },
      version: 4,
      updated_at: 30_000,
    });
    const fastRes = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500', {
      bypassInFlight: true,
      bypassEtag: true,
    });
    assert.equal(tasksMod.parseTasksListResponse(fastRes.raw)!.tasks.find((t) => t.id === 'task-c1')?.title, 'Epoch 2 Title');

    // Now release the slow older refresh; it must NOT overwrite the newer ep_delta_v2 snapshot!
    mock.setEventsPageHook(null);
    releaseSlow();
    await slowP;

    const afterBoth = await tasksMod.singleFlightTasksGet(mock.client, '/api/tasks?limit=500', {
      etag: fastRes.etag,
      cachedRaw: fastRes.raw,
    });
    assert.equal(afterBoth.status, 304, 'newer ep_delta_v2 delta state was preserved (not clobbered by slow older refresh)');
    assert.equal(mock.calls.events_page.at(-1)!['rev_epoch'], 'ep_delta_v2');
  });
});
