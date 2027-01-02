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

const tasksMod = await import('../index.ts');
const modelMod = await import('../tasks_model.ts');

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
          const requireTags = Array.isArray(q['require_tags']) ? q['require_tags'].map(String) : [];
          const excl = (q['exclusion'] ?? {}) as { exclude_tags?: string[] };
          const excludeSet = new Set(excl.exclude_tags ?? []);
          const limit = typeof q['limit'] === 'number' && Number.isFinite(q['limit'])
            ? Math.max(1, Math.min(500, Math.trunc(q['limit'])))
            : 100;
          const matched = [...nodes.values()]
            .filter((n) =>
              n.tags.includes(tag)
              && requireTags.every((rt) => n.tags.includes(rt))
              && !n.tags.some((t) => excludeSet.has(t)))
            .sort((a, b) => (b.updated_at - a.updated_at) || b.id.localeCompare(a.id));
          const items = matched
            .slice(0, limit)
            .map((n) => ({
              created_at: n.updated_at,
              node: n,
              out_edges: q['include_out_edges'] === false ? [] : edges.filter((e) => e.src === n.id),
            }));
          const exhausted = matched.length <= limit;
          const last = items.at(-1);
          return jsonRes({
            result: {
              items,
              exhausted,
              ...(!exhausted && last ? { next_before_ts: last.created_at, next_before_id: last.node.id } : {}),
            },
          });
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
            if ((cur?.version ?? 0) !== nv.expected) {
              return jsonRes({ ok: false, kind: 'precondition', code: 'E_CAS_CONFLICT', message: 'Version mismatch' }, 409);
            }
          }
        }

        seq += 1;
        committedRequests.push({ client_op_id: clientOpId, preconditions, ops });

        for (const op of ops) {
          if (op['PutNode']) {
            const pn = op['PutNode'] as { id: string; owner?: string; tags?: string[]; body: Record<string, unknown> };
            const prev = nodes.get(pn.id);
            nodes.set(pn.id, {
              id: pn.id,
              owner: pn.owner ?? prev?.owner ?? 'human:user',
              tags: [...(pn.tags ?? [])],
              body: { ...pn.body },
              version: (prev?.version ?? 0) + 1,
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
    seedTask,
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

  it('shows only what the system itself ran as evidence, and labels the worker receipt as a claim', async () => {
    const mock = createMockDirectStore();
    const task = (body: Record<string, unknown>) => mock.seedTask({
      id: 'task-proof', owner: 'agent:lead', tags: ['task', 'status:in_review'], version: 2, updated_at: 5_000,
      body: { title: 'Proof', status: 'in_review', ...body },
    });
    const receipt = { verified_receipt_sha: '0'.repeat(64), passed: true };
    const load = async () => (await tasksMod.requestTaskDetail(mock.client, 'task-proof')).parsed.evidence!;

    task({ verified_receipt: receipt });
    assert.deepEqual(await load(), { commands: [], run: null, worker_claim: true });

    task({ checks: ['npm test', 'npm run lint'], verified_receipt: receipt });
    const waiting = await load();
    assert.equal(waiting.run, null);
    assert.equal(modelMod.taskEvidenceLabel(waiting, 'in_review'), 'Checks (2) · waiting to run');
    assert.equal(modelMod.taskEvidenceLabel(waiting, 'done'), 'Checks (2) · never run');

    const run = {
      task_id: 'task-proof', run: 2, passed: false, finished_at_ms: 9_000, previous: [{ run: 1, passed: true }],
      checks: [
        { command: 'npm test', outcome: 'failed', exit_code: 1, started_at_ms: 1_000, finished_at_ms: 3_000, output_tail: 'boom' },
        { command: 'npm run lint', outcome: 'passed', exit_code: 0, started_at_ms: 3_000, finished_at_ms: 4_000 },
      ],
    };
    const record = (body: Record<string, unknown>) => mock.seedTask({
      id: 'state:agent:lead:swarm.check_run.task-proof', owner: 'agent:lead', tags: ['state', 'check_run'], version: 1, updated_at: 9_000, body,
    });
    record(run);
    const failed = await load();
    assert.equal(failed.run?.checks[0]?.duration_ms, 2_000);
    assert.equal(modelMod.taskEvidenceLabel(failed, 'in_progress'), 'Checks (2) · 1 of 2 failed');

    record({ ...run, passed: true, checks: [], superseded_reason: 'The files changed.' });
    assert.equal(modelMod.taskEvidenceLabel(await load(), 'in_review'), 'Checks (2) · earlier work passed');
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

describe('packages/tasks/ui Direct-Store max_body_bytes projection & body_truncated guards', () => {
  const DEFAULT_INLINE_CAP = 16 * 1024;
  const EXPECTED_MAX_BODY_BYTES = 1_048_576;

  function projectNode(node: MockNode, maxBodyBytes: unknown): { node: MockNode; truncated: boolean } {
    const cap = typeof maxBodyBytes === 'number' && Number.isSafeInteger(maxBodyBytes) && maxBodyBytes >= 0
      ? maxBodyBytes
      : DEFAULT_INLINE_CAP;
    const encodedLen = Buffer.byteLength(JSON.stringify(node.body), 'utf8');
    if (encodedLen > cap) {
      return {
        node: { ...node, tags: [...node.tags], body: { body_truncated: true, body_bytes: encodedLen } },
        truncated: true,
      };
    }
    return { node: { ...node, tags: [...node.tags], body: { ...node.body } }, truncated: false };
  }

  function wrapStrictProjection(
    baseClient: { readonly directStore?: unknown; fetch: (input: RequestInfo | URL, init?: RequestInit) => Promise<Response> },
    opts: { readonly forceTruncateIds?: ReadonlySet<string> } = {},
  ) {
    const recorded: Array<{ readonly path: string; readonly body: Record<string, unknown> }> = [];
    const applyToNode = (raw: unknown, maxBodyBytes: unknown): { value: unknown; truncated: boolean } => {
      if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return { value: raw, truncated: false };
      const n = raw as MockNode;
      if (typeof n.id !== 'string' || !n.body || typeof n.body !== 'object') return { value: raw, truncated: false };
      if (opts.forceTruncateIds?.has(n.id)) {
        return {
          value: { ...n, body: { body_truncated: true, body_bytes: EXPECTED_MAX_BODY_BYTES + 4096 } },
          truncated: true,
        };
      }
      const p = projectNode(n, maxBodyBytes);
      return { value: p.node, truncated: p.truncated };
    };
    const client = {
      ...(baseClient.directStore !== undefined ? { directStore: baseClient.directStore } : {}),
      async fetch(input: RequestInfo | URL, init?: RequestInit): Promise<Response> {
        const urlStr = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
        const u = new URL(urlStr, 'http://imp.local');
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : {};
        recorded.push({ path: u.pathname, body });

        // Mirror store_http deny_unknown_fields on TableRevsRequest and absence of ReadProjectionOpts on EventsPage.
        if (u.pathname.endsWith('/api/v1/table_revs')) {
          const unknown = Object.keys(body).filter((k) => k !== 'tables');
          if (unknown.length > 0) {
            return new Response(JSON.stringify({ error: `unknown field ${unknown[0]}` }), {
              status: 400,
              headers: { 'content-type': 'application/json' },
            });
          }
          return baseClient.fetch(input, init);
        }
        if (u.pathname.endsWith('/api/v1/query') && body['op'] === 'events_page') {
          if (Object.hasOwn(body, 'max_body_bytes') || (body['query'] && typeof body['query'] === 'object' && Object.hasOwn(body['query'] as object, 'max_body_bytes'))) {
            return new Response(JSON.stringify({ error: 'unknown field max_body_bytes' }), {
              status: 400,
              headers: { 'content-type': 'application/json' },
            });
          }
          return baseClient.fetch(input, init);
        }
        // Guard TaggedPageQuery wire keys against silent serde-default drops (core/src/state/wire.rs).
        if (u.pathname.endsWith('/api/v1/query') && body['op'] === 'tagged_page') {
          const allowedTaggedKeys = new Set([
            'tag', 'require_tags', 'exclusion', 'exclude_out_edge_kinds', 'exclude_out_edge_to_tagged',
            'before_ts', 'before_id', 'limit', 'include_out_edges', 'include_tag_entries', 'incoming_summary',
          ]);
          const q = body['query'];
          if (q && typeof q === 'object' && !Array.isArray(q)) {
            const unknown = Object.keys(q).filter((k) => !allowedTaggedKeys.has(k));
            if (unknown.length > 0) {
              return new Response(JSON.stringify({ error: `unknown TaggedPageQuery field ${unknown[0]}` }), {
                status: 400,
                headers: { 'content-type': 'application/json' },
              });
            }
          }
        }

        const res = await baseClient.fetch(input, init);
        if (!res.ok) return res;
        if (!u.pathname.endsWith('/api/v1/query') && !u.pathname.endsWith('/api/v1/read')) return res;

        const maxBodyBytes = body['max_body_bytes'];
        const json = await res.json() as Record<string, unknown>;
        const result = json['result'] as Record<string, unknown> | undefined;
        let truncated = false;
        if (result && Array.isArray(result['items'])) {
          result['items'] = (result['items'] as Array<Record<string, unknown>>).map((it) => {
            const p = applyToNode(it['node'], maxBodyBytes);
            truncated = truncated || p.truncated;
            return { ...it, node: p.value };
          });
        } else if (result && result['Snapshot'] && typeof result['Snapshot'] === 'object') {
          const snap = result['Snapshot'] as { results?: Array<Record<string, unknown>> };
          if (Array.isArray(snap.results)) {
            snap.results = snap.results.map((sub) => {
              if (!Object.hasOwn(sub, 'Node')) return sub;
              const p = applyToNode(sub['Node'], maxBodyBytes);
              truncated = truncated || p.truncated;
              return { ...sub, Node: p.value };
            });
          }
        } else if (result && Object.hasOwn(result, 'Node')) {
          const p = applyToNode(result['Node'], maxBodyBytes);
          truncated = truncated || p.truncated;
          result['Node'] = p.value;
        }
        if (truncated) json['body_truncated'] = true;
        return new Response(JSON.stringify(json), { status: res.status, headers: res.headers });
      },
    };
    return { client, recorded };
  }

  it('sends top-level max_body_bytes on tagged_page, Snapshot (delta + detail), incoming_tree, and nodeRead, omits it on table_revs/events_page, and preserves >16 KiB tasks', async () => {
    const mock = createMockDirectStore();
    const bigDesc = 'd'.repeat(24_000);
    const bigReply = 'r'.repeat(20_000);
    mock.nodes.set('task-big', {
      id: 'task-big',
      owner: 'agent:worker-a',
      tags: ['task', 'status:approved', 'priority:1'],
      body: {
        id: 'task-big',
        title: 'Large Task Preserved Title',
        status: 'approved',
        priority: 1,
        owner: 'worker-a',
        channel: 'general',
        description: bigDesc,
        acceptance: ['Keep full body above 16 KiB'],
        submitted_change: 'rev-4242',
        discussion_thread_id: 'thr-custom-big',
      },
      version: 5,
      updated_at: 5_000,
    });
    mock.nodes.set('msg-big', {
      id: 'msg-big',
      owner: 'human:alice',
      tags: ['message'],
      body: { author: 'human:alice', body: bigReply },
      version: 1,
      updated_at: 5_100,
    });
    mock.edges.push({ src: 'msg-big', dst: 'node:thr-custom-big', kind: 'replies_to', created_at: 5_100 });

    const { client, recorded } = wrapStrictProjection(mock.client);

    // 1. List (tagged_page + table_revs)
    const listRes = await tasksMod.singleFlightTasksGet(client, '/api/tasks?limit=500');
    assert.equal(listRes.status, 200);
    assert.ok(listRes.etag?.includes('store_members=3'), 'table_revs succeeded without unknown-field 400');
    const rawListTasks = (listRes.raw as { tasks: Array<Record<string, unknown>> }).tasks;
    const rawBig = rawListTasks.find((t) => t['id'] === 'task-big')!;
    assert.equal(rawBig['title'], 'Large Task Preserved Title');
    assert.equal(rawBig['status'], 'approved');
    assert.equal(rawBig['description'], bigDesc);
    assert.deepEqual(rawBig['acceptance'], ['Keep full body above 16 KiB']);
    assert.equal(rawBig['submitted_change'], 'rev-4242');
    assert.equal(rawBig['body_truncated'], undefined);
    const parsedBig = tasksMod.parseTasksListResponse(listRes.raw)!.tasks.find((t) => t.id === 'task-big')!;
    assert.equal(parsedBig.title, 'Large Task Preserved Title');
    assert.equal(parsedBig.description, bigDesc);
    assert.deepEqual(parsedBig.acceptance, ['Keep full body above 16 KiB']);
    assert.equal(parsedBig.change?.submitted_change, 'rev-4242');

    // 2. Detail (Snapshot + incoming_tree)
    const detail = await tasksMod.requestTaskDetail(client, 'task-big');
    assert.equal(detail.parsed.task.title, 'Large Task Preserved Title');
    assert.equal(detail.parsed.task.description, bigDesc);
    assert.equal(detail.parsed.task.change?.submitted_change, 'rev-4242');
    assert.equal(detail.parsed.thread.length, 1);
    assert.equal(detail.parsed.thread[0]?.body, bigReply);

    // 3. Reply without explicit thread_id (nodeRead) preserves existing discussion_thread_id on >16 KiB task.
    const replyRes = await tasksMod.postTaskJson(client, 'PATCH', '/api/tasks/task-big', {
      expected_version: 5,
      reply: 'Follow-up on existing thread.',
    });
    assert.equal(replyRes['discussion_thread_id'], 'thr-custom-big');
    assert.equal(mock.nodes.get('task-big')?.body['discussion_thread_id'], 'thr-custom-big');

    // 4. Pipeline keeps >16 KiB title and leaves lane_health null (no fabricated metrics).
    const pipeRes = await tasksMod.singleFlightTasksGet(client, '/api/tasks/pipeline?window=24h');
    const pipeRaw = pipeRes.raw as { items: Array<Record<string, unknown>>; lane_health: Record<string, unknown> };
    assert.equal(pipeRaw.items.find((i) => i['task_id'] === 'task-big')?.['title'], 'Large Task Preserved Title');
    assert.deepEqual(pipeRaw.lane_health, {
      circuit_breaker: null,
      submit_lane: null,
      promote_lane: null,
      merge_train: null,
    });

    // Verify request shapes on every recorded endpoint.
    const taggedReqs = recorded.filter((r) => r.path.endsWith('/api/v1/query') && r.body['op'] === 'tagged_page');
    const treeReqs = recorded.filter((r) => r.path.endsWith('/api/v1/query') && r.body['op'] === 'incoming_tree');
    const tableRevReqs = recorded.filter((r) => r.path.endsWith('/api/v1/table_revs'));
    const snapReqs = recorded.filter((r) => r.path.endsWith('/api/v1/read') && Boolean((r.body['read'] as Record<string, unknown>)?.['Snapshot']));
    const nodeReqs = recorded.filter((r) => r.path.endsWith('/api/v1/read') && Boolean((r.body['read'] as Record<string, unknown>)?.['Node']));
    assert.ok(taggedReqs.length >= 1 && treeReqs.length === 1 && tableRevReqs.length >= 1 && snapReqs.length === 1 && nodeReqs.length === 1);
    for (const r of [...taggedReqs, ...treeReqs]) {
      assert.equal(r.body['max_body_bytes'], EXPECTED_MAX_BODY_BYTES);
      assert.equal(Object.hasOwn(r.body['query'] as object, 'max_body_bytes'), false, 'max_body_bytes must be top-level, not inside query');
    }
    for (const r of [...snapReqs, ...nodeReqs]) {
      assert.equal(r.body['max_body_bytes'], EXPECTED_MAX_BODY_BYTES);
      assert.equal(Object.hasOwn(r.body['read'] as object, 'max_body_bytes'), false, 'max_body_bytes must be top-level, not inside read');
    }
    for (const r of tableRevReqs) {
      assert.deepEqual(Object.keys(r.body), ['tables']);
    }

    // 5. Delta events_page omits max_body_bytes, while delta backfill Snapshot includes it and preserves >16 KiB task.
    const dMock = createDeltaMockDirectStore();
    const dWrap = wrapStrictProjection(dMock.client);
    const dr1 = await tasksMod.singleFlightTasksGet(dWrap.client, '/api/tasks?limit=500');
    const taggedBefore = dMock.calls.tagged_page.length;
    dMock.upsertTaskNode(
      {
        id: 'task-delta-big',
        owner: 'agent:w1',
        tags: ['task', 'status:done', 'priority:1'],
        body: {
          id: 'task-delta-big',
          title: 'Delta Backfill Large Task',
          status: 'done',
          priority: 1,
          description: bigDesc,
          submitted_change: 'rev-9001',
        },
        version: 1,
        updated_at: 21_000,
      },
      { bodyOmitted: true },
    );
    const dr2 = await tasksMod.singleFlightTasksGet(dWrap.client, '/api/tasks?limit=500', { etag: dr1.etag, cachedRaw: dr1.raw });
    assert.equal(dMock.calls.tagged_page.length, taggedBefore, 'events_page did not 400 and fall back to tagged_page');
    const deltaBig = tasksMod.parseTasksListResponse(dr2.raw)!.tasks.find((t) => t.id === 'task-delta-big')!;
    assert.equal(deltaBig.title, 'Delta Backfill Large Task');
    assert.equal(deltaBig.description, bigDesc);
    assert.equal(deltaBig.change?.submitted_change, 'rev-9001');
    const evReqs = dWrap.recorded.filter((r) => r.path.endsWith('/api/v1/query') && r.body['op'] === 'events_page');
    const dSnapReqs = dWrap.recorded.filter((r) => r.path.endsWith('/api/v1/read') && Boolean((r.body['read'] as Record<string, unknown>)?.['Snapshot']));
    assert.ok(evReqs.length >= 1 && dSnapReqs.length >= 1);
    for (const r of evReqs) {
      assert.equal(Object.hasOwn(r.body, 'max_body_bytes'), false);
      assert.equal(Object.hasOwn(r.body['query'] as object, 'max_body_bytes'), false);
    }
    for (const r of dSnapReqs) {
      assert.equal(r.body['max_body_bytes'], EXPECTED_MAX_BODY_BYTES);
    }
  });

  it('surfaces oversized body_truncated tasks cleanly and fails closed before writing truncated state', async () => {
    const mock = createMockDirectStore();
    mock.nodes.set('task-huge', {
      id: 'task-huge',
      owner: 'agent:worker-a',
      tags: ['task', 'status:in_review', 'priority:0'],
      body: {
        id: 'task-huge',
        title: 'Original Huge Title',
        status: 'in_review',
        priority: 0,
        description: 'Original huge body',
        discussion_thread_id: 'thr-existing-huge',
      },
      version: 7,
      updated_at: 7_000,
    });
    const { client } = wrapStrictProjection(mock.client, { forceTruncateIds: new Set(['task-huge']) });

    // Oversized node (> max_body_bytes) is never rendered as a blank task: keeps tag status/priority and explicit truncation notice.
    const listRes = await tasksMod.singleFlightTasksGet(client, '/api/tasks?limit=500');
    const rawHuge = (listRes.raw as { tasks: Array<Record<string, unknown>> }).tasks.find((t) => t['id'] === 'task-huge')!;
    assert.equal(rawHuge['body_truncated'], true);
    const parsedHuge = tasksMod.parseTasksListResponse(listRes.raw)!.tasks.find((t) => t.id === 'task-huge')!;
    assert.equal(parsedHuge.status, 'in_review');
    assert.equal(parsedHuge.priority, 0);
    assert.match(parsedHuge.title, /task-huge.*truncated/i);
    assert.match(parsedHuge.description ?? '', /truncated/i);

    const commitsBefore = mock.committedRequests.length;

    // 1. Reply read-modify-write (nodeRead) must fail closed when node.body.body_truncated === true instead of clobbering discussion_thread_id.
    await assert.rejects(
      () => tasksMod.postTaskJson(client, 'PATCH', '/api/tasks/task-huge', {
        expected_version: 7,
        reply: 'Should not clobber thread.',
      }),
      (err: unknown) => err instanceof tasksMod.TaskApiError && err.status === 409 && err.code === 'E_BODY_TRUNCATED',
    );
    assert.equal(mock.nodes.get('task-huge')?.body['discussion_thread_id'], 'thr-existing-huge');
    assert.equal(mock.nodes.get('task-huge')?.body['title'], 'Original Huge Title');

    // 2. PATCH / POST / inbox payloads carrying body_truncated: true must fail closed before committing.
    await assert.rejects(
      () => tasksMod.postTaskJson(client, 'PATCH', '/api/tasks/task-huge', {
        ...rawHuge,
        expected_version: 7,
        status: 'approved',
      }),
      (err: unknown) => err instanceof tasksMod.TaskApiError && err.status === 409 && err.code === 'E_BODY_TRUNCATED',
    );
    await assert.rejects(
      () => tasksMod.postTaskJson(client, 'POST', '/api/tasks', {
        id: 'task-huge',
        body_truncated: true,
        body_bytes: EXPECTED_MAX_BODY_BYTES + 4096,
      }),
      (err: unknown) => err instanceof tasksMod.TaskApiError && err.status === 409 && err.code === 'E_BODY_TRUNCATED',
    );
    await assert.rejects(
      () => tasksMod.postTaskJson(client, 'POST', '/api/inbox/inbox-1/approve', {
        body_truncated: true,
        body_bytes: 99_999,
      }),
      (err: unknown) => err instanceof tasksMod.TaskApiError && err.status === 409 && err.code === 'E_BODY_TRUNCATED',
    );

    assert.equal(mock.committedRequests.length, commitsBefore, 'zero commits issued for truncated writes');
    assert.equal(mock.nodes.get('task-huge')?.body['body_truncated'], undefined);
    assert.equal(mock.nodes.get('inbox-1')?.body['body_truncated'], undefined);

    // 3. Delta node.put carrying inline body_truncated: true backfills via Snapshot with max_body_bytes.
    const dMock = createDeltaMockDirectStore();
    const dWrap = wrapStrictProjection(dMock.client);
    const dr1 = await tasksMod.singleFlightTasksGet(dWrap.client, '/api/tasks?limit=500');
    const readsBefore = dMock.calls.read.length;
    const restoredDesc = 'z'.repeat(20_000);
    dMock.nodes.set('task-c1', {
      ...dMock.nodes.get('task-c1')!,
      version: 3,
      updated_at: 25_000,
      body: { id: 'task-c1', title: 'Restored After Truncated Delta', status: 'in_progress', priority: 1, description: restoredDesc },
    });
    dMock.emitEvent('node.put', 'task-c1', {
      id: 'task-c1',
      tags: ['task', 'status:in_progress', 'priority:1'],
      owner: 'agent:w1',
      version: 3,
      body: { body_truncated: true, body_bytes: 20_100 },
    });
    const dr2 = await tasksMod.singleFlightTasksGet(dWrap.client, '/api/tasks?limit=500', { etag: dr1.etag, cachedRaw: dr1.raw });
    assert.ok(dMock.calls.read.length > readsBefore, 'inline body_truncated delta triggered Snapshot backfill');
    const c1 = tasksMod.parseTasksListResponse(dr2.raw)!.tasks.find((t) => t.id === 'task-c1')!;
    assert.equal(c1.title, 'Restored After Truncated Delta');
    assert.equal(c1.description, restoredDesc);
  });

  it('task-998: fetches linked decision:v1 via /api/v1/query and commits canonical decide/ask_question without breaking non-decision inbox items', async () => {
    const modelMod = await import('../tasks_model.ts');
    const mock = createMockDirectStore();
    const bigTech = 'k'.repeat(20_000);
    mock.nodes.set('inb-task-dec-1', {
      id: 'inb-task-dec-1',
      owner: 'agent:lead',
      tags: ['inbox', 'status:pending', 'attention:decision', 'decision:v1', 'waiting:human:reviewer-1'],
      body: {
        inbox_kind: 'decision_request',
        status: 'pending',
        attention_reason: 'decision',
        blocked_kind: 'decision_request',
        decision_status: 'open',
        requested_by: 'agent:lead',
        target_ref: 'node:task-blocked',
        title: 'Choose migration path',
        prompt: 'Choose migration path',
        context: 'Online backfill vs maintenance window.',
        decision_packet: {
          headline: 'Choose migration path',
          context: 'Online backfill vs maintenance window.',
          technical_details: bigTech,
          options: [
            { id: 'online', label: 'Online dual-write backfill', door: 'two_way' },
            { id: 'window', label: 'Maintenance window cutover', door: 'one_way' },
          ],
          recommended_option_id: 'online',
        },
      },
      version: 5,
      updated_at: 8_000,
    });
    mock.nodes.set('inb-task-quorum', {
      id: 'inb-task-quorum',
      owner: 'agent:lead',
      tags: ['inbox', 'status:pending', 'attention:decision', 'decision:v1'],
      body: {
        inbox_kind: 'decision_request',
        status: 'pending',
        attention_reason: 'decision',
        decision_status: 'open',
        approval_policy: { rule: 'quorum', quorum_count: 2 },
        decision_packet: {
          headline: 'Quorum policy item',
          context: 'Must fail closed.',
          options: [{ id: 'yes', label: 'Yes', door: 'one_way' }],
        },
      },
      version: 1,
      updated_at: 8_100,
    });
    // Seed >100 newer responded inbox nodes so only canonical server-side `require_tags: ['status:pending']`
    // (not a silently ignored `required_tags` + client-side filter) surfaces the older pending decision under limit=100.
    for (let i = 0; i < 120; i += 1) {
      const id = `inb-hist-${String(i).padStart(3, '0')}`;
      mock.nodes.set(id, {
        id,
        owner: 'agent:lead',
        tags: ['inbox', 'status:responded', 'decision:v1'],
        body: {
          inbox_kind: 'decision_request',
          status: 'responded',
          decision_status: 'answered',
          target_ref: 'node:task-other',
          decision_packet: { headline: `Old ${i}`, context: 'Done.', options: [] },
        },
        version: 2,
        updated_at: 50_000 + i,
      });
    }
    const { client, recorded } = wrapStrictProjection(mock.client);
    const ac = new AbortController();

    // 1. fetchTaskCanonicalDecision uses Direct-Store /api/v1/query with canonical require_tags (0 calls to /api/inbox)
    // and still returns the pending canonical decision + version despite >100 newer responded inbox nodes.
    const hit = await modelMod.fetchTaskCanonicalDecision(client, 'task-blocked', '', 'default', ac.signal);
    assert.ok(hit);
    assert.equal(hit.data.decision_id, 'inb-task-dec-1');
    assert.equal(hit.data.decision_status, 'open');
    assert.equal(hit.data.technical_details, bigTech);
    assert.equal(hit.version, 5);
    assert.ok(mock.requestedPaths.every((p) => p.startsWith('/api/v1/')));
    const inboxQueryReq = recorded.find((r) => r.path.endsWith('/api/v1/query') && r.body['op'] === 'tagged_page');
    assert.ok(inboxQueryReq);
    const inboxQuery = inboxQueryReq.body['query'] as Record<string, unknown>;
    assert.equal(inboxQuery['tag'], 'inbox');
    assert.deepEqual(inboxQuery['require_tags'], ['status:pending']);
    assert.equal(Object.hasOwn(inboxQuery, 'required_tags'), false);

    // 2. ask_question commits canonical clarifying state + decision.clarifying event and preserves >16 KiB technical_details.
    const askRes = await tasksMod.postTaskJson(client, 'POST', '/api/inbox/inb-task-dec-1/respond', {
      action: 'ask_question',
      question: 'Will dual-write increase latency?',
      expected_version: 5,
    });
    assert.equal(askRes['decision_status'], 'clarifying');
    assert.equal(askRes['status'], 'pending');
    const afterAsk = mock.nodes.get('inb-task-dec-1')!;
    assert.equal(afterAsk.owner, 'agent:lead');
    assert.equal(afterAsk.body['status'], 'pending');
    assert.equal(afterAsk.body['decision_status'], 'clarifying');
    assert.ok(afterAsk.tags.includes('status:pending') && afterAsk.tags.includes('attention:decision') && afterAsk.tags.includes('waiting:human:reviewer-1'));
    assert.equal((afterAsk.body['decision_packet'] as Record<string, unknown>)['technical_details'], bigTech);
    const askCommitOps = mock.committedRequests.at(-1)!.ops as Array<Record<string, unknown>>;
    assert.equal((askCommitOps[1]!['EmitEvent'] as { kind: string }).kind, 'decision.clarifying');

    // 3. Re-fetching linked decision sees clarifying state and updated version.
    const hitClar = await modelMod.fetchTaskCanonicalDecision(client, 'task-blocked', 'inb-task-dec-1', 'default', ac.signal);
    assert.equal(hitClar?.data.decision_status, 'clarifying');
    assert.equal(hitClar?.data.clarifications.length, 1);
    assert.equal(hitClar?.version, 6);

    // 4. Stale expected_version -> 409; missing node -> 404; quorum policy -> 400.
    await assert.rejects(
      () => tasksMod.postTaskJson(client, 'POST', '/api/inbox/inb-task-dec-1/respond', {
        action: 'decide',
        option_id: 'online',
        expected_version: 5,
      }),
      (err: unknown) => err instanceof tasksMod.TaskApiError && err.status === 409,
    );
    await assert.rejects(
      () => tasksMod.postTaskJson(client, 'POST', '/api/inbox/inb-does-not-exist/respond', {
        action: 'decide',
        option_id: 'online',
      }),
      (err: unknown) => err instanceof tasksMod.TaskApiError && err.status === 404,
    );
    await assert.rejects(
      () => tasksMod.postTaskJson(client, 'POST', '/api/inbox/inb-task-quorum/respond', {
        action: 'decide',
        option_id: 'yes',
      }),
      (err: unknown) => err instanceof tasksMod.TaskApiError && err.status === 400,
    );

    // 4b. Truncated (>1 MiB) decision:v1 node fails closed with 409 E_BODY_TRUNCATED even when `action` is omitted
    // (must never fall through to the legacy PatchNode path).
    const { client: truncClient } = wrapStrictProjection(mock.client, {
      forceTruncateIds: new Set(['inb-task-dec-1']),
    });
    const commitsBeforeTrunc = mock.committedRequests.length;
    await assert.rejects(
      () => tasksMod.postTaskJson(truncClient, 'POST', '/api/inbox/inb-task-dec-1/respond', {
        option_id: 'online',
        expected_version: 6,
      }),
      (err: unknown) => err instanceof tasksMod.TaskApiError && err.status === 409 && err.code === 'E_BODY_TRUNCATED',
    );
    assert.equal(mock.committedRequests.length, commitsBeforeTrunc);
    assert.equal(mock.nodes.get('inb-task-dec-1')?.body['status'], 'pending');

    // 5. clarifying -> answered (other_direction): sets status='responded', strips attention:*, clears chosen_option_id, emits decision.answered + decision.resolved.
    const decRes = await tasksMod.postTaskJson(client, 'POST', '/api/inbox/inb-task-dec-1/respond', {
      action: 'decide',
      other_direction: 'Pause migration until Q2',
      expected_version: 6,
    });
    assert.equal(decRes['decision_status'], 'answered');
    assert.equal(decRes['status'], 'responded');
    const afterDec = mock.nodes.get('inb-task-dec-1')!;
    assert.equal(afterDec.owner, 'agent:lead');
    assert.equal(afterDec.body['status'], 'responded');
    assert.equal(afterDec.body['decision_status'], 'answered');
    assert.equal(Object.hasOwn(afterDec.body, 'chosen_option_id'), false);
    assert.equal(afterDec.body['answer_text'], 'Pause migration until Q2');
    assert.equal(afterDec.body['answer'], 'Pause migration until Q2');
    assert.equal((afterDec.body['decision_packet'] as Record<string, unknown>)['technical_details'], bigTech);
    assert.ok(afterDec.tags.includes('status:responded') && afterDec.tags.includes('decision:v1'));
    assert.equal(afterDec.tags.some((t) => t === 'status:pending' || t.startsWith('attention:')), false);
    const decCommitOps = mock.committedRequests.at(-1)!.ops as Array<Record<string, unknown>>;
    assert.equal(decCommitOps.length, 3);
    assert.equal((decCommitOps[1]!['EmitEvent'] as { kind: string }).kind, 'decision.answered');
    assert.equal((decCommitOps[2]!['EmitEvent'] as { kind: string }).kind, 'decision.resolved');
    assert.equal(((decCommitOps[2]!['EmitEvent'] as { payload: Record<string, unknown> }).payload)['cancelled'], false);

    // After answering, fetchTaskCanonicalDecision returns null (no longer pending).
    const hitAfter = await modelMod.fetchTaskCanonicalDecision(client, 'task-blocked', 'inb-task-dec-1', 'default', ac.signal);
    assert.equal(hitAfter, null);

    // 6. Non-decision:v1 inbox items (e.g. tool_access_request) remain on the existing PatchNode path.
    await tasksMod.postTaskJson(client, 'POST', '/api/inbox/inbox-1/approve', { expected_version: 1 });
    assert.equal(mock.nodes.get('inbox-1')?.body['status'], 'approved');
  });

  it('task-1058: supports policy_grant step-1 co-commit, explicit human:* principal resolution, one_way confirmation, linkedMessage cleanup, and 409 dedup', async () => {
    const [modelMod, dcMod] = await Promise.all([
      import('../tasks_model.ts'),
      import('@imp/components/decision_card'),
    ]);
    const policyId = dcMod.PROTECTED_ROOT_APPROVALS_NODE_ID;
    const ac = new AbortController();

    const makeGrantDecision = (
      id: string,
      overrides: {
        readonly targetRef?: string;
        readonly taskId?: string;
        readonly originMsgId?: string;
        readonly messageId?: string;
        readonly discussionThreadId?: string;
        readonly withGrant?: boolean;
        readonly version?: number;
      } = {},
    ): MockNode => ({
      id,
      owner: 'agent:lead',
      tags: ['inbox', 'status:pending', 'attention:decision', 'decision:v1', 'waiting:human:owner'],
      body: {
        inbox_kind: 'decision_request',
        status: 'pending',
        attention_reason: 'decision',
        blocked_kind: 'decision_request',
        decision_status: 'open',
        requested_by: 'agent:lead',
        target_ref: overrides.targetRef ?? `node:${overrides.taskId ?? 'task-grant-1'}`,
        ...(overrides.discussionThreadId ? { discussion_thread_id: overrides.discussionThreadId } : {}),
        metadata: {
          source: 'swarm.reply',
          ...(overrides.messageId ? { message_id: overrides.messageId } : {}),
          ...(overrides.withGrant === false
            ? {}
            : {
                policy_grant: {
                  task_id: overrides.taskId ?? 'task-grant-1',
                  origin_message_id: overrides.originMsgId ?? 'msg-origin-1',
                  roots: ['core', 'imp'],
                  option_id: 'approve',
                  reason: 'Scoped kernel hook',
                },
              }),
        },
        decision_packet: {
          headline: 'Approve protected-root edit',
          context: 'Needed to wire scoped kernel hook.',
          options: [
            { id: 'approve', label: 'Approve grant', what_happens_next: 'Unblocks patch.', door: 'one_way' },
            { id: 'decline', label: 'Decline', door: 'two_way' },
          ],
        },
      },
      version: overrides.version ?? 3,
      updated_at: 9_000,
    });

    const wrapWithAuth = (
      mock: ReturnType<typeof createMockDirectStore>,
      cfg: {
        readonly directStore: Record<string, unknown>;
        readonly baseUrl?: string;
        readonly auth?: () => Response | Promise<Response>;
        readonly onCommit?: (body: Record<string, unknown>) => Response | null;
      },
    ) => {
      const seenUrls: string[] = [];
      const commitAttempts: Array<Record<string, unknown>> = [];
      const client = {
        directStore: cfg.directStore,
        ...(cfg.baseUrl !== undefined ? { baseUrl: cfg.baseUrl } : {}),
        async fetch(input: RequestInfo | URL, init?: RequestInit): Promise<Response> {
          const urlStr = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
          seenUrls.push(urlStr);
          const u = new URL(urlStr, 'http://imp.local');
          if (u.pathname.endsWith('/api/auth/status')) {
            if (!cfg.auth) return new Response(JSON.stringify({ error: 'no auth' }), { status: 404 });
            return cfg.auth();
          }
          if (u.pathname.endsWith('/api/v1/commit')) {
            const body = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : {};
            commitAttempts.push(body);
            const ov = cfg.onCommit?.(body);
            if (ov) return ov;
          }
          return mock.client.fetch(input, init);
        },
      };
      return { client, seenUrls, commitAttempts };
    };

    const json = (body: unknown, status = 200) =>
      new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });

    // 1. Projection via projectCanonicalDecisionNode: policy_grant + discussion_thread_id, plus matching via
    //    metadata.policy_grant.task_id and inbox_for edge when target_ref points elsewhere (and legacy /api/inbox).
    {
      const mock = createMockDirectStore();
      mock.nodes.set('inb-by-grant', makeGrantDecision('inb-by-grant', {
        targetRef: 'node:msg-thread-1',
        taskId: 'task-grant-1',
        discussionThreadId: 'thr-dec-1',
      }));
      mock.nodes.set('inb-by-edge', makeGrantDecision('inb-by-edge', {
        targetRef: 'node:msg-thread-2',
        taskId: 'task-other',
        withGrant: false,
      }));
      mock.edges.push({ src: 'inb-by-edge', dst: 'node:task-edge-1', kind: 'inbox_for', created_at: 9_100 });
      // Spoofed decision_packet.policy_grant without metadata.policy_grant must not leak through.
      (mock.nodes.get('inb-by-edge')!.body['decision_packet'] as Record<string, unknown>)['policy_grant'] = {
        task_id: 'task-spoof', origin_message_id: 'msg-spoof', roots: ['core'],
      };
      const { client } = wrapStrictProjection(mock.client);
      const grantHit = await modelMod.fetchTaskCanonicalDecision(client, 'task-grant-1', '', 'default', ac.signal);
      assert.ok(grantHit);
      assert.equal(grantHit.data.decision_id, 'inb-by-grant');
      assert.equal(grantHit.data.discussion_thread_id, 'thr-dec-1');
      assert.deepEqual(grantHit.data.policy_grant, {
        task_id: 'task-grant-1',
        origin_message_id: 'msg-origin-1',
        roots: ['core', 'imp'],
        option_id: 'approve',
        reason: 'Scoped kernel hook',
      });
      const spec = dcMod.buildCanonicalDecisionAction(
        grantHit.data,
        { kind: 'choose', option: grantHit.data.options[0]! },
        grantHit.version,
      );
      assert.equal(spec.door, 'one_way');
      assert.ok(spec.confirm?.message.includes(`Grants protected roots core, imp for task-grant-1 in ${policyId}.`));

      const edgeHit = await modelMod.fetchTaskCanonicalDecision(client, 'task-edge-1', '', 'default', ac.signal);
      assert.equal(edgeHit?.data.decision_id, 'inb-by-edge');
      assert.equal(edgeHit?.data.policy_grant, undefined);

      // Legacy /api/inbox also preserves policy_grant, discussion_thread_id, inbox_for, and snoozed_until_ms.
      const legacyClient = {
        directStore: false as const,
        async fetch(): Promise<Response> {
          return json({
            items: [{
              ...makeGrantDecision('inb-legacy-1', {
                targetRef: 'node:msg-legacy',
                taskId: 'task-legacy-1',
                discussionThreadId: 'thr-legacy-1',
              }).body,
              id: 'inb-legacy-1',
              node_version: 7,
              snoozed_until_ms: 0,
              inbox_for: ['node:task-legacy-1'],
            }],
          });
        },
      };
      const legHit = await modelMod.fetchTaskCanonicalDecision(legacyClient, 'task-legacy-1', '', 'default', ac.signal);
      assert.equal(legHit?.version, 7);
      assert.equal(legHit?.data.discussion_thread_id, 'thr-legacy-1');
      assert.equal(legHit?.data.snoozed_until_ms, 0);
      assert.deepEqual(legHit?.data.policy_grant?.roots, ['core', 'imp']);
    }

    // 2. Unconfirmed one_way (with & without grant) -> 403 E_CONFIRM_REQUIRED (0 commits);
    //    confirmed one_way with existing policyNode v14 preserves prior grants, emits expected: 14,
    //    does NOT mutate task_id or origin_message_id/linkedMessage, and leaves no stray `confirmed` field.
    {
      const mock = createMockDirectStore();
      const priorGrant = {
        task_id: 'task-prior',
        origin_message_id: 'msg-prior',
        roots: ['core'],
        granted_by: 'human:owner',
        granted_at_ms: 1_000,
      };
      mock.nodes.set(policyId, {
        id: policyId,
        owner: 'human:owner',
        tags: ['kind:policy'],
        body: { schema_version: 1, grants: [priorGrant] },
        version: 14,
        updated_at: 2_000,
      });
      mock.nodes.set('task-grant-1', {
        id: 'task-grant-1',
        owner: 'agent:worker',
        tags: ['task', 'status:blocked', 'waiting:external:core-root-grant'],
        body: { id: 'task-grant-1', title: 'Grant task', status: 'blocked' },
        version: 4,
        updated_at: 3_000,
      });
      mock.nodes.set('msg-origin-1', {
        id: 'msg-origin-1',
        owner: 'human:owner',
        tags: ['message', 'waiting:human:owner', 'attention:decision'],
        body: { body: 'Please approve', decision_id: 'inb-g1' },
        version: 2,
        updated_at: 3_100,
      });
      mock.nodes.set('inb-g1', makeGrantDecision('inb-g1', { messageId: 'msg-origin-1', version: 3 }));
      mock.nodes.set('inb-plain-1w', makeGrantDecision('inb-plain-1w', { withGrant: false, version: 2 }));
      mock.nodes.set('inb-2w', makeGrantDecision('inb-2w', { messageId: 'msg-linked-2w', version: 2 }));
      mock.nodes.set('msg-linked-2w', {
        id: 'msg-linked-2w',
        owner: 'agent:lead',
        tags: ['message', 'waiting:human:owner', 'attention:decision'],
        body: { body: 'Choose option', decision_id: 'inb-2w' },
        version: 5,
        updated_at: 3_200,
      });
      mock.edges.push({ src: 'msg-linked-2w', dst: 'human:owner', kind: 'awaits', created_at: 3_200 });
      mock.nodes.set('inb-cancel', makeGrantDecision('inb-cancel', { withGrant: false, messageId: 'msg-linked-c', version: 1 }));
      mock.nodes.set('msg-linked-c', {
        id: 'msg-linked-c',
        owner: 'agent:lead',
        tags: ['message', 'waiting:human:owner', 'attention:decision'],
        body: { body: 'Cancel me', decision_id: 'inb-cancel' },
        version: 6,
        updated_at: 3_300,
      });

      const { client, seenUrls, commitAttempts } = wrapWithAuth(mock, {
        directStore: { mode: 'direct', storeId: 'default', storeBaseUrl: '/stores/default', principal: 'human:owner' },
      });

      await assert.rejects(
        () => tasksMod.postTaskJson(client, 'POST', '/api/inbox/inb-plain-1w/respond', {
          action: 'decide', option_id: 'approve', expected_version: 2,
        }),
        (err: unknown) => err instanceof tasksMod.TaskApiError && err.status === 403 && err.code === 'E_CONFIRM_REQUIRED',
      );
      await assert.rejects(
        () => tasksMod.postTaskJson(client, 'POST', '/api/inbox/inb-g1/respond', {
          action: 'decide', option_id: 'approve', expected_version: 3,
        }),
        (err: unknown) => err instanceof tasksMod.TaskApiError && err.status === 403 && err.code === 'E_CONFIRM_REQUIRED',
      );
      assert.equal(commitAttempts.length, 0);

      // Even if a caller puts `confirmed: true` in payload instead of opts, it stays rejected (403 E_CONFIRM_REQUIRED).
      await assert.rejects(
        () => tasksMod.postTaskJson(client, 'POST', '/api/inbox/inb-plain-1w/respond', {
          action: 'decide', option_id: 'approve', expected_version: 2, confirmed: true,
        }),
        (err: unknown) => err instanceof tasksMod.TaskApiError && err.status === 403 && err.code === 'E_CONFIRM_REQUIRED',
      );
      assert.equal(commitAttempts.length, 0);

      // Confirmed one_way policy_grant succeeds without probing /api/auth/status when cfg.principal is explicit human:*.
      const spBody = { action: 'decide', option_id: 'approve', expected_version: 3 };
      const res = await tasksMod.postTaskJson(
        client, 'POST', '/api/inbox/inb-g1/respond', { ...spBody }, 'default', ac.signal, undefined, { confirmed: true },
      ) as Record<string, unknown>;
      assert.equal(res['decision_status'], 'answered');
      assert.equal(seenUrls.some((u) => u.includes('/api/auth/status')), false);
      assert.equal(commitAttempts.length, 1);
      const req = commitAttempts[0]!;
      assert.equal(JSON.stringify(req).includes('"confirmed"'), false, 'no stray confirmed field in Store commit');
      assert.deepEqual(req['preconditions'], [
        { NodeVersion: { id: 'inb-g1', expected: 3 } },
        { NodeVersion: { id: policyId, expected: 14 } },
      ]);
      const policyAfter = mock.nodes.get(policyId)!;
      assert.equal(policyAfter.version, 15);
      const grants = policyAfter.body['grants'] as Array<Record<string, unknown>>;
      assert.equal(grants.length, 2);
      assert.deepEqual(grants[0], priorGrant);
      assert.equal(grants[1]!['task_id'], 'task-grant-1');
      assert.equal(grants[1]!['origin_message_id'], 'msg-origin-1');
      assert.equal(grants[1]!['granted_by'], 'human:owner');
      assert.deepEqual(grants[1]!['roots'], ['core', 'imp']);
      // Step 1 must not mutate task_id or origin_message_id.
      assert.equal(mock.nodes.get('task-grant-1')!.version, 4);
      assert.equal(mock.nodes.get('msg-origin-1')!.version, 2);
      assert.ok(mock.nodes.get('msg-origin-1')!.tags.includes('waiting:human:owner'));

      // two_way option (decline, non-grant) works without confirmed and co-clears metadata.message_id wait.
      await tasksMod.postTaskJson(client, 'POST', '/api/inbox/inb-2w/respond', {
        action: 'decide', option_id: 'decline', expected_version: 2,
      });
      assert.equal(mock.nodes.get('msg-linked-2w')!.tags.includes('waiting:human:owner'), false);
      assert.equal(mock.nodes.get('msg-linked-2w')!.tags.includes('attention:decision'), false);
      assert.equal(mock.edges.some((e) => e.src === 'msg-linked-2w' && e.kind === 'awaits'), false);

      // cancel also co-clears metadata.message_id wait without confirmed.
      await tasksMod.postTaskJson(client, 'POST', '/api/inbox/inb-cancel/respond', {
        action: 'cancel', expected_version: 1,
      });
      assert.equal(mock.nodes.get('msg-linked-c')!.tags.includes('waiting:human:owner'), false);
      assert.equal(mock.nodes.get('msg-linked-c')!.tags.includes('attention:decision'), false);
    }

    // 3. Principal resolution: null cfg.principal with undefined or display-name getViewerUserName (and bare
    //    cfg.principal, plus client.baseUrl suffix dedup) probes /api/auth/status; rejects 401/403/unauth/agent:*.
    for (const tc of [
      { label: 'no viewer', viewer: undefined, baseUrl: undefined, principal: undefined, expectAuthUrl: '/stores/default/api/auth/status' },
      { label: 'display name', viewer: 'alice-display', baseUrl: undefined, principal: undefined, expectAuthUrl: '/stores/default/api/auth/status' },
      { label: 'spoofed display name', viewer: 'human:spoof', baseUrl: undefined, principal: undefined, expectAuthUrl: '/stores/default/api/auth/status' },
      { label: 'bare principal + baseUrl prefix', viewer: undefined, baseUrl: 'http://imp.local/stores/default/', principal: 'reviewer-1', expectAuthUrl: '/api/auth/status' },
    ]) {
      const mock = createMockDirectStore();
      mock.nodes.set('inb-absent', makeGrantDecision('inb-absent', { version: 1 }));
      const { client, seenUrls, commitAttempts } = wrapWithAuth(mock, {
        directStore: {
          mode: 'direct',
          storeId: 'default',
          storeBaseUrl: '/stores/default',
          ...(tc.principal ? { principal: tc.principal } : {}),
        },
        ...(tc.baseUrl ? { baseUrl: tc.baseUrl } : {}),
        auth: () => json({ authenticated: true, principal: 'human:owner', kind: 'human' }),
      });
      const regAc = new AbortController();
      if (tc.viewer !== undefined) {
        const fakeReg = { register: () => () => {} } as unknown as import('@imp/core/widgets').WidgetRegistry;
        tasksMod.registerWidgets(fakeReg, {
          client: client as unknown as import('@imp/core/host/client').ImpClient,
          getViewerUserName: () => tc.viewer!,
          signal: regAc.signal,
        });
      }
      await tasksMod.postTaskJson(
        client, 'POST', '/api/inbox/inb-absent/respond',
        { action: 'decide', option_id: 'approve', expected_version: 1 },
        'default', ac.signal, undefined, { confirmed: true },
      );
      regAc.abort();
      assert.ok(seenUrls.includes(tc.expectAuthUrl), `${tc.label}: expected ${tc.expectAuthUrl} in ${seenUrls.join(', ')}`);
      // Absent policyNode emits NodeVersion { expected: 0 } and records granted_by + actor = human:owner.
      assert.deepEqual(commitAttempts[0]!['preconditions'], [
        { NodeVersion: { id: 'inb-absent', expected: 1 } },
        { NodeVersion: { id: policyId, expected: 0 } },
      ]);
      const created = mock.nodes.get(policyId)!;
      assert.equal(created.version, 1);
      assert.equal((created.body['grants'] as Array<Record<string, unknown>>)[0]!['granted_by'], 'human:owner');
      const ops = commitAttempts[0]!['ops'] as Array<Record<string, unknown>>;
      const answeredEv = ops.find((o) => (o['EmitEvent'] as { kind?: string } | undefined)?.kind === 'decision.answered')!['EmitEvent'] as Record<string, unknown>;
      assert.equal(answeredEv['actor'], 'human:owner');
      assert.equal(mock.nodes.get('inb-absent')!.body['answered_by'], 'human:owner');
    }

    for (const bad of [
      { label: '401', principal: undefined, auth: () => json({ error: 'unauth' }, 401), status: 401, code: undefined },
      { label: '403', principal: undefined, auth: () => json({ error: 'denied' }, 403), status: 403, code: 'E_FORBIDDEN' },
      { label: 'authenticated:false', principal: undefined, auth: () => json({ authenticated: false, principal: 'human:owner' }), status: 403, code: 'E_PRINCIPAL_UNKNOWN' },
      { label: 'auth agent:*', principal: undefined, auth: () => json({ authenticated: true, principal: 'agent:worker' }), status: 403, code: 'E_FORBIDDEN' },
      { label: 'auth bare', principal: undefined, auth: () => json({ authenticated: true, principal: 'owner' }), status: 403, code: 'E_FORBIDDEN' },
      { label: 'auth human: a', principal: undefined, auth: () => json({ authenticated: true, principal: 'human: a' }), status: 403, code: 'E_FORBIDDEN' },
      { label: 'auth human:alice bob', principal: undefined, auth: () => json({ authenticated: true, principal: 'human:alice bob' }), status: 403, code: 'E_FORBIDDEN' },
      { label: 'auth 503', principal: undefined, auth: () => json({ error: 'down' }, 503), status: 403, code: 'E_PRINCIPAL_UNKNOWN' },
      { label: 'cfg agent:worker', principal: 'agent:worker', auth: () => json({ authenticated: true, principal: 'human:owner' }), status: 403, code: 'E_FORBIDDEN' },
      { label: 'cfg human: a', principal: 'human: a', auth: () => json({ authenticated: true, principal: 'human:owner' }), status: 403, code: 'E_FORBIDDEN' },
      { label: 'cfg human:alice bob', principal: 'human:alice bob', auth: () => json({ authenticated: true, principal: 'human:owner' }), status: 403, code: 'E_FORBIDDEN' },
    ]) {
      const mock = createMockDirectStore();
      mock.nodes.set('inb-bad', makeGrantDecision('inb-bad', { version: 1 }));
      const { client, seenUrls, commitAttempts } = wrapWithAuth(mock, {
        directStore: {
          mode: 'direct',
          storeId: 'default',
          storeBaseUrl: '/stores/default',
          ...(bad.principal ? { principal: bad.principal } : {}),
        },
        auth: bad.auth,
      });
      await assert.rejects(
        () => tasksMod.postTaskJson(
          client, 'POST', '/api/inbox/inb-bad/respond',
          { action: 'decide', option_id: 'approve', expected_version: 1 },
          'default', ac.signal, undefined, { confirmed: true },
        ),
        (err: unknown) => err instanceof tasksMod.TaskApiError
          && err.status === bad.status
          && (bad.code === undefined || err.code === bad.code),
        bad.label,
      );
      assert.equal(commitAttempts.length, 0, `${bad.label}: 0 commits`);
      if (bad.principal?.includes(':')) {
        assert.equal(seenUrls.some((u) => u.includes('/api/auth/status')), false, `${bad.label}: no auth probe`);
      }
    }

    // 4. Truncated and malformed policyNode fail closed with 0 commits.
    {
      const mock = createMockDirectStore();
      mock.nodes.set('inb-trunc', makeGrantDecision('inb-trunc', { version: 1 }));
      mock.nodes.set(policyId, {
        id: policyId,
        owner: 'human:owner',
        tags: ['kind:policy'],
        body: { schema_version: 1, grants: [{ task_id: 'task-keep', origin_message_id: 'm1', roots: ['core'] }] },
        version: 14,
        updated_at: 2_000,
      });
      const base = wrapWithAuth(mock, {
        directStore: { mode: 'direct', storeId: 'default', principal: 'human:owner' },
      });
      const { client: truncClient } = wrapStrictProjection(base.client, { forceTruncateIds: new Set([policyId]) });
      await assert.rejects(
        () => tasksMod.postTaskJson(
          truncClient, 'POST', '/api/inbox/inb-trunc/respond',
          { action: 'decide', option_id: 'approve', expected_version: 1 },
          'default', ac.signal, undefined, { confirmed: true },
        ),
        (err: unknown) => err instanceof tasksMod.TaskApiError && err.status === 409 && err.code === 'E_BODY_TRUNCATED',
      );
      assert.equal(base.commitAttempts.length, 0);

      // Non-object policyNode body must not be coerced to {} by parseStoreRawNode.
      mock.nodes.set(policyId, {
        id: policyId,
        owner: 'human:owner',
        tags: ['kind:policy'],
        body: 'corrupt' as unknown as Record<string, unknown>,
        version: 14,
        updated_at: 2_000,
      });
      await assert.rejects(
        () => tasksMod.postTaskJson(
          base.client, 'POST', '/api/inbox/inb-trunc/respond',
          { action: 'decide', option_id: 'approve', expected_version: 1 },
          'default', ac.signal, undefined, { confirmed: true },
        ),
        (err: unknown) => err instanceof tasksMod.TaskApiError && err.status === 400 && err.code === 'E_VALIDATION',
      );
      assert.equal(base.commitAttempts.length, 0);
    }

    // 5. 409 idempotent replay (matching client_op_id -> deduped) vs genuine 409 (policyNode bump -> TaskApiError(409), no retry).
    {
      const mock = createMockDirectStore();
      mock.nodes.set('inb-replay', makeGrantDecision('inb-replay', { version: 3 }));
      mock.nodes.set(policyId, {
        id: policyId,
        owner: 'human:owner',
        tags: ['kind:policy'],
        body: { schema_version: 1, grants: [] },
        version: 14,
        updated_at: 2_000,
      });
      const opId = 'op-grant-replay-1';
      const replay = wrapWithAuth(mock, {
        directStore: { mode: 'direct', storeId: 'default', principal: 'human:owner' },
        onCommit: () => {
          const cur = mock.nodes.get('inb-replay')!;
          mock.nodes.set('inb-replay', {
            ...cur,
            version: 4,
            tags: ['inbox', 'decision:v1', 'status:responded'],
            body: {
              ...cur.body,
              status: 'responded',
              decision_status: 'answered',
              chosen_option_id: 'approve',
              answer: 'Approve grant',
              response: { option_id: 'approve', label: 'Approve grant' },
              resolution_client_op_id: opId,
            },
          });
          return json({ ok: false, kind: 'precondition', code: 'E_CAS_CONFLICT', message: 'Concurrent commit' }, 409);
        },
      });
      const dedupRes = await tasksMod.postTaskJson(
        replay.client, 'POST', '/api/inbox/inb-replay/respond',
        { action: 'decide', option_id: 'approve', expected_version: 3, client_op_id: opId },
        'default', ac.signal, undefined, { confirmed: true },
      ) as Record<string, unknown>;
      assert.equal(dedupRes['ok'], true);
      assert.equal(dedupRes['changed'], false);
      assert.equal(dedupRes['deduped'], true);
      assert.equal(dedupRes['decision_status'], 'answered');
      assert.equal(replay.commitAttempts.length, 1);

      // Genuine 409 from concurrent policyNode bump (v14 -> v15) throws 409 with zero silent retry.
      mock.nodes.set('inb-conflict', makeGrantDecision('inb-conflict', { version: 3 }));
      const conflict = wrapWithAuth(mock, {
        directStore: { mode: 'direct', storeId: 'default', principal: 'human:owner' },
        onCommit: () => {
          mock.nodes.get(policyId)!.version = 15;
          return null;
        },
      });
      await assert.rejects(
        () => tasksMod.postTaskJson(
          conflict.client, 'POST', '/api/inbox/inb-conflict/respond',
          { action: 'decide', option_id: 'approve', expected_version: 3, client_op_id: 'op-grant-conflict-1' },
          'default', ac.signal, undefined, { confirmed: true },
        ),
        (err: unknown) => err instanceof tasksMod.TaskApiError && err.status === 409,
      );
      assert.equal(conflict.commitAttempts.length, 1);
      assert.equal(mock.committedRequests.length, 0);
      assert.equal(mock.nodes.get('inb-conflict')!.body['status'], 'pending');
    }
  });

  it('includes in-window landed rows in direct-store Tasks Pipeline with accurate window/filter/ETag semantics', async () => {
    const pipelineMod = await import('../tasks_pipeline.ts');
    const mock = createMockDirectStore();
    mock.nodes.clear();
    mock.edges.length = 0;

    const fixedNow = 1_800_000_000_000;
    const origDateNow = Date.now;
    Date.now = () => fixedNow;
    try {
      const H = 3_600_000;
      const D = 86_400_000;

      // Active task with pending_change.
      mock.nodes.set('task-active', {
        id: 'task-active',
        owner: 'agent:worker-a',
        tags: ['task', 'status:in_review', 'priority:1'],
        body: {
          id: 'task-active',
          title: 'Active in-review task',
          status: 'in_review',
          priority: 1,
          owner: 'worker-a',
          channel: 'imp::flywheel',
          pending_change: 'rev-1001',
        },
        version: 2,
        updated_at: fixedNow - 10 * 60_000,
      });

      // Landed 30m ago via promoted_at_ms (takes precedence over stale updated_at).
      mock.nodes.set('task-landed-30m', {
        id: 'task-landed-30m',
        owner: 'agent:worker-a',
        tags: ['task', 'status:done', 'priority:1', 'oss'],
        body: {
          id: 'task-landed-30m',
          title: 'Recently promoted task',
          status: 'done',
          priority: 1,
          owner: 'worker-a',
          channel: 'imp::flywheel',
          promoted_at_ms: fixedNow - 30 * 60_000,
          submitted_change: 'rev-2001',
        },
        version: 3,
        updated_at: fixedNow - 3 * D,
      });

      // Landed exactly on the 6h boundary (completedAt === nowMs - 6h) via completed_at_ms.
      mock.nodes.set('task-landed-6h-edge', {
        id: 'task-landed-6h-edge',
        owner: 'agent:worker-b',
        tags: ['task', 'status:done', 'priority:2'],
        body: {
          id: 'task-landed-6h-edge',
          title: 'Exact 6h boundary task',
          status: 'done',
          priority: 2,
          owner: 'worker-b',
          channel: 'general',
          completed_at_ms: fixedNow - 6 * H,
          submitted_change: 'rev-2002',
        },
        version: 2,
        updated_at: fixedNow - 2 * D,
      });

      // Landed 12h ago via updated_at fallback (outside 6h, inside 24h / landedToday).
      mock.nodes.set('task-landed-12h', {
        id: 'task-landed-12h',
        owner: 'agent:worker-a',
        tags: ['task', 'status:done', 'priority:2'],
        body: {
          id: 'task-landed-12h',
          title: '12h fallback updated_at task',
          status: 'done',
          priority: 2,
          owner: 'worker-a',
          channel: 'imp::flywheel',
          submitted_change: 'rev-2003',
        },
        version: 2,
        updated_at: fixedNow - 12 * H,
      });

      // Landed 3d ago (outside 24h, inside 4d and 7d).
      mock.nodes.set('task-landed-3d', {
        id: 'task-landed-3d',
        owner: 'agent:worker-b',
        tags: ['task', 'status:done', 'priority:3'],
        body: {
          id: 'task-landed-3d',
          title: '3d landed task',
          status: 'done',
          priority: 3,
          owner: 'worker-b',
          channel: 'general',
          completed_at_ms: fixedNow - 3 * D,
        },
        version: 2,
        updated_at: fixedNow - 3 * D,
      });

      // Landed 6d ago (outside 4d, inside 7d).
      mock.nodes.set('task-landed-6d', {
        id: 'task-landed-6d',
        owner: 'agent:worker-a',
        tags: ['task', 'status:done', 'priority:3'],
        body: {
          id: 'task-landed-6d',
          title: '6d landed task',
          status: 'done',
          priority: 3,
          owner: 'worker-a',
          channel: 'imp::flywheel',
          completed_at_ms: fixedNow - 6 * D,
        },
        version: 2,
        updated_at: fixedNow - 6 * D,
      });

      // Landed 10d ago (outside all windows).
      mock.nodes.set('task-landed-10d', {
        id: 'task-landed-10d',
        owner: 'agent:worker-a',
        tags: ['task', 'status:done', 'priority:4'],
        body: {
          id: 'task-landed-10d',
          title: '10d old task',
          status: 'done',
          priority: 4,
          owner: 'worker-a',
          channel: 'imp::flywheel',
          completed_at_ms: fixedNow - 10 * D,
        },
        version: 2,
        updated_at: fixedNow - 10 * D,
      });

      const checkWindow = async (win: '6h' | '24h' | '4d' | '7d', expectedIds: string[]) => {
        const res = await tasksMod.singleFlightTasksGet(mock.client, `${tasksMod.TASKS_PIPELINE_PATH}?window=${win}`);
        const raw = res.raw as Record<string, unknown>;
        const stages = raw['stages'] as Array<Record<string, unknown>>;
        const landedStage = stages.find((s) => s['id'] === 'landed');
        const rawItems = raw['items'] as Array<Record<string, unknown>>;
        const landedItems = rawItems.filter((i) => i['stage'] === 'landed');
        const summary = raw['summary'] as Record<string, unknown>;

        assert.equal(landedStage?.['count'], expectedIds.length, `window=${win} stages.landed`);
        assert.equal(summary['landed_in_window'], expectedIds.length, `window=${win} summary.landed_in_window`);
        assert.equal(summary['landed_today'], 3, `window=${win} landed_today stays 24h count`);
        assert.equal(summary['landed_last_1h'], 1, `window=${win} landed_last_1h`);
        assert.deepEqual(
          landedItems.map((i) => i['task_id']).sort(),
          [...expectedIds].sort(),
          `window=${win} landed item IDs`,
        );

        // Verify tasks_pipeline.ts parser + projection parity (filter pill count === funnel count).
        const parsed = pipelineMod.parseTasksPipelineResponse(raw);
        assert.ok(parsed);
        const proj = pipelineMod.projectPipelineItems(parsed, { stage: '', q: '' });
        assert.equal(proj.tabs.find((t) => t.id === 'landed')?.count, expectedIds.length, `window=${win} Landed pill`);
        return { res, raw, rawItems };
      };

      const w6 = await checkWindow('6h', ['task-landed-30m', 'task-landed-6h-edge']);
      const w24 = await checkWindow('24h', ['task-landed-30m', 'task-landed-6h-edge', 'task-landed-12h']);
      await checkWindow('4d', ['task-landed-30m', 'task-landed-6h-edge', 'task-landed-12h', 'task-landed-3d']);
      await checkWindow('7d', ['task-landed-30m', 'task-landed-6h-edge', 'task-landed-12h', 'task-landed-3d', 'task-landed-6d']);

      // ETag must include window so switching 6h <-> 24h never hits a stale 304.
      assert.notEqual(w6.res.etag, w24.res.etag);
      const switched = await tasksMod.singleFlightTasksGet(mock.client, `${tasksMod.TASKS_PIPELINE_PATH}?window=24h`, {
        etag: w6.res.etag,
        cachedRaw: w6.res.raw,
      });
      assert.equal(switched.notModified, false);
      assert.equal((switched.raw as { summary: Record<string, unknown> }).summary['landed_in_window'], 3);

      // Verify landed row fields & active row change_ref.
      const promotedItem = w24.rawItems.find((i) => i['task_id'] === 'task-landed-30m')!;
      assert.equal(promotedItem['stage'], 'landed');
      assert.equal(promotedItem['stage_entered_ms'], fixedNow - 30 * 60_000);
      assert.equal(promotedItem['landed_ms'], fixedNow - 30 * 60_000);
      assert.equal(promotedItem['needs_action'], false);
      assert.equal(promotedItem['waiting_reason'], null);
      assert.equal(promotedItem['change_ref'], 'rev-2001');
      assert.equal(promotedItem['source'], 'imp::flywheel');
      assert.equal(promotedItem['executor'], 'worker-a');

      const activeItem = w24.rawItems.find((i) => i['task_id'] === 'task-active')!;
      assert.equal(activeItem['change_ref'], 'rev-1001');
      assert.deepEqual(
        w24.rawItems.map((i) => i['task_id']),
        ['task-active', 'task-landed-30m', 'task-landed-6h-edge', 'task-landed-12h'],
        'active items sort ahead of landed rows, with landed rows newest-first',
      );

      // Source and executor query params filter both counts and items (including landed rows).
      const srcFiltered = await tasksMod.singleFlightTasksGet(
        mock.client,
        `${tasksMod.TASKS_PIPELINE_PATH}?window=24h&source=general`,
      );
      const srcRaw = srcFiltered.raw as {
        summary: Record<string, unknown>;
        items: Array<Record<string, unknown>>;
      };
      assert.equal(srcRaw.summary['landed_in_window'], 1);
      assert.deepEqual(srcRaw.items.map((i) => i['task_id']), ['task-landed-6h-edge']);

      const execFiltered = await tasksMod.singleFlightTasksGet(
        mock.client,
        `${tasksMod.TASKS_PIPELINE_PATH}?window=24h&executor=worker-b`,
      );
      const execRaw = execFiltered.raw as {
        summary: Record<string, unknown>;
        items: Array<Record<string, unknown>>;
      };
      assert.equal(execRaw.summary['landed_in_window'], 1);
      assert.deepEqual(execRaw.items.map((i) => i['task_id']), ['task-landed-6h-edge']);
      assert.notEqual(srcFiltered.etag, w24.res.etag);
      assert.notEqual(execFiltered.etag, w24.res.etag);
    } finally {
      Date.now = origDateNow;
    }
  });

  it('hydrates linked task neighbors missing from the newest-500 page with <=64 Snapshot chunking, 0 extra RPC when warm, and clean Deleted/Unavailable handling', async () => {
    const mock = createMockDirectStore();
    mock.nodes.clear();
    mock.edges.length = 0;

    // 1. Warm store: target + all neighbors already within newest-500 -> exactly 1 /api/v1/read (0 extra hydration calls).
    mock.nodes.set('task-warm-dep', {
      id: 'task-warm-dep',
      owner: 'human:alice',
      tags: ['task', 'status:done', 'priority:1'],
      body: { id: 'task-warm-dep', title: 'Warm Prereq', status: 'done', priority: 1 },
      version: 1,
      updated_at: 2_000_000,
    });
    mock.nodes.set('task-warm-target', {
      id: 'task-warm-target',
      owner: 'human:alice',
      tags: ['task', 'status:in_progress', 'priority:1'],
      body: { id: 'task-warm-target', title: 'Warm Target', status: 'in_progress', priority: 1, depends_on: ['task-warm-dep'] },
      version: 1,
      updated_at: 2_000_010,
    });
    mock.edges.push({ src: 'task-warm-target', dst: 'node:task-warm-dep', kind: 'depends_on', created_at: 2_000_010 });

    const { client: warmClient, recorded: warmRecorded } = wrapStrictProjection(mock.client);
    const warmDetail = await tasksMod.requestTaskDetail(warmClient, 'task-warm-target');
    assert.equal(warmDetail.parsed.task.prerequisites.length, 1);
    assert.equal(warmDetail.parsed.task.prerequisites[0]?.exists, true);
    assert.equal(warmDetail.parsed.task.prerequisites[0]?.title, 'Warm Prereq');
    const warmReads = warmRecorded.filter((r) => r.path.endsWith('/api/v1/read'));
    assert.equal(warmReads.length, 1, '0 extra /api/v1/read calls when all neighbors are already in taskPage');

    // 2. Large store (>500 newer tasks push older linked neighbors off the newest-500 tagged_page).
    mock.nodes.clear();
    mock.edges.length = 0;

    for (let i = 0; i < 510; i += 1) {
      mock.nodes.set(`task-new-${i}`, {
        id: `task-new-${i}`,
        owner: 'agent:w1',
        tags: ['task', 'status:todo', 'priority:2'],
        body: { id: `task-new-${i}`, title: `New Task ${i}`, status: 'todo', priority: 2 },
        version: 1,
        updated_at: 10_000_000 + i,
      });
    }

    const bigNeighborDesc = 'N'.repeat(24_000);
    // Older target + parent + child + relates_to + 40 deps + 30 unblocks (>64 total missing -> requires chunking).
    mock.nodes.set('task-old-parent', {
      id: 'task-old-parent',
      owner: 'human:alice',
      tags: ['task', 'status:in_progress', 'priority:0'],
      body: { id: 'task-old-parent', title: 'Old Parent Epic', status: 'in_progress', priority: 0 },
      version: 2,
      updated_at: 100,
    });
    mock.nodes.set('task-old-child', {
      id: 'task-old-child',
      owner: 'agent:w1',
      tags: ['task', 'status:todo', 'priority:2'],
      body: { id: 'task-old-child', title: 'Old Subtask Child', status: 'todo', priority: 2 },
      version: 1,
      updated_at: 101,
    });
    mock.nodes.set('task-old-rel', {
      id: 'task-old-rel',
      owner: 'agent:w1',
      tags: ['task', 'status:in_review', 'priority:1'],
      body: { id: 'task-old-rel', title: 'Old Related Task', status: 'in_review', priority: 1, description: bigNeighborDesc },
      version: 1,
      updated_at: 102,
    });
    mock.nodes.set('task-old-target', {
      id: 'task-old-target',
      owner: 'agent:w1',
      tags: ['task', 'status:in_progress', 'priority:1'],
      body: {
        id: 'task-old-target',
        title: 'Older Target Task',
        status: 'in_progress',
        priority: 1,
        depends_on: ['task-old-body-dep', 'node:task-missing-404', 'task-deleted-tomb', 'doc-non-task'],
      },
      version: 3,
      updated_at: 150,
    });
    mock.nodes.set('task-old-body-dep', {
      id: 'task-old-body-dep',
      owner: 'agent:w1',
      tags: ['task', 'status:done', 'priority:1'],
      body: { id: 'task-old-body-dep', title: 'Old Body Dep (>16KiB)', status: 'done', priority: 1, description: bigNeighborDesc },
      version: 2,
      updated_at: 103,
    });
    mock.nodes.set('task-deleted-tomb', {
      id: 'task-deleted-tomb',
      owner: 'agent:w1',
      tags: ['task', 'status:todo', 'priority:2'],
      body: { id: 'task-deleted-tomb', title: 'Deleted Tombstone', status: 'todo', priority: 2 },
      version: 2,
      updated_at: 104,
      deleted: true,
    } as MockNode & { deleted: boolean });
    mock.nodes.set('doc-non-task', {
      id: 'doc-non-task',
      owner: 'human:alice',
      tags: ['doc'],
      body: { id: 'doc-non-task', title: 'Design Doc (not a task)' },
      version: 1,
      updated_at: 105,
    });

    mock.edges.push(
      { src: 'task-old-target', dst: 'node:task-old-parent', kind: 'subtask_of', created_at: 151 },
      { src: 'task-old-child', dst: 'node:task-old-target', kind: 'subtask_of', created_at: 152 },
      { src: 'task-old-target', dst: 'node:task-old-rel', kind: 'relates_to', created_at: 153 },
      // Non-node actor/message handles and incoming relates_to must be skipped during hydration.
      { src: 'task-old-target', dst: 'agent:worker-1', kind: 'assigned_to', created_at: 154 },
      { src: 'human:reviewer-1', dst: 'node:task-old-target', kind: 'approves', created_at: 155 },
      { src: 'task-old-target', dst: 'node:msg-origin-1', kind: 'derived_from', created_at: 156 },
      { src: 'task-old-in-rel', dst: 'node:task-old-target', kind: 'relates_to', created_at: 157 },
    );

    for (let i = 0; i < 40; i += 1) {
      const id = `task-old-dep-${i}`;
      mock.nodes.set(id, {
        id,
        owner: 'agent:w1',
        tags: ['task', 'status:done', 'priority:2'],
        body: { id, title: `Old Dep ${i}`, status: 'done', priority: 2 },
        version: 1,
        updated_at: 200 + i,
      });
      mock.edges.push({ src: 'task-old-target', dst: `node:${id}`, kind: 'depends_on', created_at: 200 + i });
    }
    for (let i = 0; i < 30; i += 1) {
      const id = `task-old-unb-${i}`;
      mock.nodes.set(id, {
        id,
        owner: 'agent:w1',
        tags: ['task', 'status:todo', 'priority:2'],
        body: { id, title: `Old Unblocks ${i}`, status: 'todo', priority: 2 },
        version: 1,
        updated_at: 300 + i,
      });
      mock.edges.push({ src: id, dst: 'node:task-old-target', kind: 'depends_on', created_at: 300 + i });
    }

    // Wrap client to enforce MAX_SNAPSHOT_READS = 64 server-side and record reads.
    const { client: strictClient, recorded: largeRecorded } = wrapStrictProjection(mock.client);
    const guardClient = {
      ...strictClient,
      async fetch(input: RequestInfo | URL, init?: RequestInit): Promise<Response> {
        if (typeof init?.body === 'string') {
          const parsed = JSON.parse(init.body) as Record<string, unknown>;
          const reads = ((parsed['read'] as Record<string, unknown> | undefined)?.['Snapshot'] as { reads?: unknown[] } | undefined)?.reads;
          if (Array.isArray(reads) && reads.length > 64) {
            return new Response(JSON.stringify({ error: `snapshot read count ${reads.length} exceeds maximum 64` }), { status: 400 });
          }
        }
        return strictClient.fetch(input, init);
      },
    };

    const detail = await tasksMod.requestTaskDetail(guardClient, 'task-old-target');
    assert.equal(detail.parsed.task.id, 'task-old-target');
    assert.equal(detail.parsed.task.parent_id, 'task-old-parent');
    assert.equal(detail.parsed.task.parent_title, 'Old Parent Epic');
    assert.equal(detail.parsed.ancestors.length, 1);
    assert.equal(detail.parsed.ancestors[0]?.title, 'Old Parent Epic');
    assert.equal(detail.parsed.children.length, 1);
    assert.equal(detail.parsed.children[0]?.id, 'task-old-child');
    assert.equal(detail.parsed.children[0]?.title, 'Old Subtask Child');

    // Hydrated >16 KiB body dep + 40 edge deps.
    const bodyDep = detail.parsed.task.prerequisites.find((p) => p.id === 'task-old-body-dep');
    assert.equal(bodyDep?.exists, true);
    assert.equal(bodyDep?.deleted, false);
    assert.equal(bodyDep?.title, 'Old Body Dep (>16KiB)');
    assert.equal(bodyDep?.resolved, true);
    assert.equal(detail.parsed.task.prerequisites.find((p) => p.id === 'task-old-dep-39')?.title, 'Old Dep 39');
    assert.equal(detail.parsed.task.prerequisites.find((p) => p.id === 'task-old-dep-39')?.exists, true);

    // Hydrated 30 unblocks from incoming depends_on edges.
    assert.equal(detail.parsed.unblocks.length, 30);
    assert.equal(detail.parsed.unblocks.find((u) => u.id === 'task-old-unb-29')?.exists, true);
    assert.equal(detail.parsed.unblocks.find((u) => u.id === 'task-old-unb-29')?.title, 'Old Unblocks 29');

    // Hydrated relates_to -> related entry with >16 KiB title intact.
    assert.deepEqual(detail.parsed.relates_to, ['task-old-rel']);
    assert.equal(detail.parsed.related.length, 1);
    assert.equal(detail.parsed.related[0]?.exists, true);
    assert.equal(detail.parsed.related[0]?.title, 'Old Related Task');

    // Truly missing, deleted tombstone, and non-task nodes surface cleanly without throwing.
    const missingDep = detail.parsed.task.prerequisites.find((p) => p.id === 'task-missing-404');
    assert.equal(missingDep?.exists, false);
    assert.equal(missingDep?.deleted, false);

    const deletedDep = detail.parsed.task.prerequisites.find((p) => p.id === 'task-deleted-tomb');
    assert.equal(deletedDep?.exists, false);
    assert.equal(deletedDep?.deleted, true);

    const nonTaskDep = detail.parsed.task.prerequisites.find((p) => p.id === 'doc-non-task');
    assert.equal(nonTaskDep?.exists, false);
    assert.equal(nonTaskDep?.deleted, false);

    // Verify chunking strictly respected <= 64 reads per Snapshot, sent max_body_bytes, and skipped non-task actor/origin edges.
    const snapReads = largeRecorded.filter(
      (r) => r.path.endsWith('/api/v1/read') && Boolean((r.body['read'] as Record<string, unknown>)?.['Snapshot']),
    );
    assert.ok(snapReads.length >= 3, `expected initial read + >=2 hydration chunks, got ${snapReads.length}`);
    const hydratedIds: string[] = [];
    for (const r of snapReads.slice(1)) {
      const reads = ((r.body['read'] as Record<string, unknown>)['Snapshot'] as { reads: Array<Record<string, unknown>> }).reads;
      assert.ok(reads.length > 0 && reads.length <= 64, `chunk size ${reads.length} must be in 1..=64`);
      assert.equal(r.body['max_body_bytes'], EXPECTED_MAX_BODY_BYTES);
      for (const item of reads) {
        hydratedIds.push(String((item['Node'] as Record<string, unknown>)['id']));
      }
    }
    assert.equal(hydratedIds.includes('agent:worker-1'), false);
    assert.equal(hydratedIds.includes('human:reviewer-1'), false);
    assert.equal(hydratedIds.includes('msg-origin-1'), false);
    assert.equal(hydratedIds.includes('task-old-in-rel'), false);

    // 3. Batch failure fallback: when a hydration Snapshot fails, detail still resolves cleanly with Unavailable stubs.
    const failingHydrateClient = {
      ...strictClient,
      async fetch(input: RequestInfo | URL, init?: RequestInit): Promise<Response> {
        const urlStr = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
        if (urlStr.includes('/api/v1/read') && typeof init?.body === 'string') {
          const parsed = JSON.parse(init.body) as Record<string, unknown>;
          const reads = ((parsed['read'] as Record<string, unknown> | undefined)?.['Snapshot'] as { reads?: Array<Record<string, unknown>> } | undefined)?.reads;
          // Fail only neighbor hydration batches (which have only Node reads and no Edges reads).
          if (Array.isArray(reads) && reads.length > 0 && reads.every((x) => Boolean(x['Node']))) {
            return new Response(JSON.stringify({ error: 'simulated hydration batch failure' }), { status: 500 });
          }
        }
        return strictClient.fetch(input, init);
      },
    };
    const degraded = await tasksMod.requestTaskDetail(failingHydrateClient, 'task-old-target');
    assert.equal(degraded.parsed.task.id, 'task-old-target');
    assert.equal(degraded.etag, null, 'degraded hydration must not emit a reusable ETag');
    const degradedDep = degraded.parsed.task.prerequisites.find((p) => p.id === 'task-old-dep-0');
    assert.equal(degradedDep?.exists, false);
    assert.equal(degradedDep?.deleted, false);
    assert.equal(degraded.parsed.unblocks.length, 30);
    assert.equal(degraded.parsed.unblocks[0]?.exists, false);

    // 4. Subsequent healthy fetch after degraded hydration returns 200 (not stale 304) and 401/abort propagate.
    const recovered = await tasksMod.requestTaskDetail(guardClient, 'task-old-target', undefined, undefined, {
      etag: degraded.etag,
      cachedRaw: degraded.raw,
    });
    assert.equal(recovered.notModified, false);
    assert.equal(recovered.parsed.task.prerequisites.find((p) => p.id === 'task-old-dep-0')?.title, 'Old Dep 0');

    const unauthHydrateClient = {
      ...strictClient,
      async fetch(input: RequestInfo | URL, init?: RequestInit): Promise<Response> {
        const urlStr = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
        if (urlStr.includes('/api/v1/read') && typeof init?.body === 'string') {
          const parsed = JSON.parse(init.body) as Record<string, unknown>;
          const reads = ((parsed['read'] as Record<string, unknown> | undefined)?.['Snapshot'] as { reads?: Array<Record<string, unknown>> } | undefined)?.reads;
          if (Array.isArray(reads) && reads.length > 0 && reads.every((x) => Boolean(x['Node']))) {
            return new Response(JSON.stringify({ error: 'unauthorized' }), { status: 401 });
          }
        }
        return strictClient.fetch(input, init);
      },
    };
    await assert.rejects(
      () => tasksMod.requestTaskDetail(unauthHydrateClient, 'task-old-target'),
      (err: unknown) => err instanceof tasksMod.TaskApiError && err.status === 401,
    );

    const abortAc = new AbortController();
    const abortHydrateClient = {
      ...strictClient,
      async fetch(input: RequestInfo | URL, init?: RequestInit): Promise<Response> {
        const urlStr = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
        if (urlStr.includes('/api/v1/read') && typeof init?.body === 'string') {
          const parsed = JSON.parse(init.body) as Record<string, unknown>;
          const reads = ((parsed['read'] as Record<string, unknown> | undefined)?.['Snapshot'] as { reads?: Array<Record<string, unknown>> } | undefined)?.reads;
          if (Array.isArray(reads) && reads.length > 0 && reads.every((x) => Boolean(x['Node']))) {
            abortAc.abort();
            throw new DOMException('Aborted', 'AbortError');
          }
        }
        return strictClient.fetch(input, init);
      },
    };
    await assert.rejects(
      () => tasksMod.requestTaskDetail(abortHydrateClient, 'task-old-target', undefined, abortAc.signal),
      (err: unknown) => err instanceof tasksMod.TaskApiError && err.aborted === true,
    );

    // 5. Huge container fan-out is capped at 192 hydrated neighbors (3 chunks of 64).
    for (let i = 0; i < 160; i += 1) {
      const id = `task-old-cap-${i}`;
      mock.edges.push({ src: 'task-old-target', dst: `node:${id}`, kind: 'depends_on', created_at: 400 + i });
    }
    const { client: capClient, recorded: capRecorded } = wrapStrictProjection(mock.client);
    await tasksMod.requestTaskDetail(capClient, 'task-old-target');
    const capHydrateReads = capRecorded
      .filter((r) => r.path.endsWith('/api/v1/read') && Boolean((r.body['read'] as Record<string, unknown>)?.['Snapshot']))
      .slice(1)
      .map((r) => ((r.body['read'] as Record<string, unknown>)['Snapshot'] as { reads: unknown[] }).reads.length);
    assert.deepEqual(capHydrateReads, [64, 64, 64]);
  });

  it('hydrates incoming inbox_for canonical decisions on non-terminal task detail with CAS version, ETag updates, and zero extra reads otherwise', async () => {
    const dcMod = await import('@imp/components/decision_card');
    const policyId = dcMod.PROTECTED_ROOT_APPROVALS_NODE_ID;
    const ac = new AbortController();

    const makeDec = (
      id: string,
      opts: {
        readonly targetRef?: string;
        readonly taskId?: string;
        readonly status?: string;
        readonly decisionStatus?: string;
        readonly tags?: string[];
        readonly version?: number;
        readonly updatedAt?: number;
        readonly withGrant?: boolean;
        readonly snoozedUntilMs?: number;
        readonly extraBody?: Record<string, unknown>;
        readonly extraPacket?: Record<string, unknown>;
        readonly deleted?: boolean;
      } = {},
    ): MockNode & { deleted?: boolean } => ({
      id,
      owner: 'agent:lead',
      tags: opts.tags ?? ['inbox', 'status:pending', 'attention:decision', 'decision:v1'],
      body: {
        inbox_kind: 'decision_request',
        status: opts.status ?? 'pending',
        attention_reason: 'decision',
        decision_status: opts.decisionStatus ?? 'open',
        requested_by: 'agent:lead',
        target_ref: opts.targetRef ?? `node:${opts.taskId ?? 't-parked'}`,
        ...(opts.snoozedUntilMs !== undefined ? { snoozed_until_ms: opts.snoozedUntilMs } : {}),
        metadata: {
          source: 'swarm.reply',
          ...(opts.withGrant === false
            ? {}
            : {
                policy_grant: {
                  task_id: opts.taskId ?? 't-parked',
                  origin_message_id: 'msg-orig-1',
                  roots: ['core', 'imp'],
                  option_id: 'approve',
                  reason: 'Scoped contract hook',
                },
              }),
        },
        decision_packet: {
          headline: `Decision ${id}`,
          context: 'Approve scoped change.',
          options: [
            { id: 'approve', label: 'Approve grant', what_happens_next: 'Unblocks patch.', door: 'one_way' },
            { id: 'decline', label: 'Decline', door: 'two_way' },
          ],
          ...(opts.extraPacket ?? {}),
        },
        ...(opts.extraBody ?? {}),
      },
      version: opts.version ?? 4,
      updated_at: opts.updatedAt ?? 10_000,
      ...(opts.deleted ? { deleted: true } : {}),
    });

    const isHydrationRead = (body: Record<string, unknown>): boolean => {
      const reads = ((body['read'] as Record<string, unknown> | undefined)?.['Snapshot'] as { reads?: Array<Record<string, unknown>> } | undefined)?.reads;
      return Array.isArray(reads) && reads.length > 0 && reads.every((x) => Boolean(x['Node']));
    };

    // 1. Zero extra reads on a non-decision task with 0 incoming inbox_for edges.
    {
      const mock = createMockDirectStore();
      mock.nodes.set('t-plain', {
        id: 't-plain', owner: 'agent:worker', tags: ['task', 'status:todo', 'priority:2'],
        body: { id: 't-plain', title: 'Plain task', status: 'todo', priority: 2 },
        version: 1, updated_at: 5_000,
      });
      const { client, recorded } = wrapStrictProjection(mock.client);
      const res = await tasksMod.requestTaskDetail(client, 't-plain');
      assert.equal(recorded.filter((r) => r.path.endsWith('/api/v1/read')).length, 1);
      assert.equal(recorded.filter((r) => isHydrationRead(r.body)).length, 0);
      assert.equal(res.parsed.canonical_decision, undefined);
      assert.equal(res.parsed.canonical_decision_version, undefined);
      assert.equal(res.parsed.readiness_block_category, undefined);
      assert.equal(res.parsed.task.block_category, undefined);
      assert.equal(res.parsed.readiness_ready, true);
      assert.equal(res.parsed.readiness_unblocks_count, 0);
    }

    // 2. blocked/parked (open) and todo dep-waiting (clarifying) tasks without body.block_category/decision
    //    hydrate canonical_decision (+ policy_grant, snoozed_until_ms: 0), version, and awaiting_decision,
    //    enforce CAS expected_version on confirm, and clear after decide with unchanged task.version.
    {
      const mock = createMockDirectStore();
      mock.nodes.set('t-parked', {
        id: 't-parked', owner: 'agent:worker', tags: ['task', 'status:blocked', 'parked', 'priority:1'],
        body: { id: 't-parked', title: 'Parked task', status: 'blocked', blocked_kind: 'parked', parked_reason: 'Needs sign-off', priority: 1 },
        version: 7, updated_at: 5_000,
      });
      mock.nodes.set('t-dep-open', {
        id: 't-dep-open', owner: 'agent:worker', tags: ['task', 'status:in_progress', 'priority:1'],
        body: { id: 't-dep-open', title: 'Upstream dep', status: 'in_progress', priority: 1 },
        version: 1, updated_at: 4_000,
      });
      mock.nodes.set('t-todo', {
        id: 't-todo', owner: 'agent:worker', tags: ['task', 'status:todo', 'priority:1'],
        body: { id: 't-todo', title: 'Queued task', status: 'todo', priority: 1 },
        version: 3, updated_at: 5_100,
      });
      mock.nodes.set('inb-parked', makeDec('inb-parked', {
        taskId: 't-parked', targetRef: 'node:msg-ask-1', version: 6, updatedAt: 12_000, snoozedUntilMs: 0,
      }));
      mock.nodes.set('inb-todo', makeDec('inb-todo', {
        taskId: 't-todo', targetRef: 't-todo', decisionStatus: 'clarifying', version: 9, updatedAt: 13_000,
        withGrant: false, snoozedUntilMs: 0,
        extraPacket: { policy_grant: { task_id: 't-spoof', origin_message_id: 'msg-spoof', roots: ['core'] } },
      }));
      mock.edges.push(
        { src: 'inb-parked', dst: 'node:t-parked', kind: 'inbox_for', created_at: 12_000 },
        { src: 't-todo', dst: 'node:t-dep-open', kind: 'depends_on', created_at: 5_100 },
        { src: 'inb-todo', dst: 'node:t-todo', kind: 'inbox_for', created_at: 13_000 },
      );

      const commits: Array<Record<string, unknown>> = [];
      const humanClient = {
        directStore: { mode: 'direct' as const, storeId: 'default', principal: 'human:owner' },
        async fetch(input: RequestInfo | URL, init?: RequestInit): Promise<Response> {
          const urlStr = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
          if (urlStr.includes('/api/v1/commit') && typeof init?.body === 'string') {
            commits.push(JSON.parse(init.body) as Record<string, unknown>);
          }
          return mock.client.fetch(input, init);
        },
      };
      const { client } = wrapStrictProjection(humanClient);

      const parked = await tasksMod.requestTaskDetail(client, 't-parked');
      assert.equal(parked.parsed.canonical_decision?.decision_id, 'inb-parked');
      assert.equal(parked.parsed.canonical_decision?.snoozed_until_ms, 0);
      assert.deepEqual(parked.parsed.canonical_decision?.policy_grant?.roots, ['core', 'imp']);
      assert.equal(parked.parsed.canonical_decision_version, 6);
      assert.equal(parked.parsed.readiness_block_category, 'awaiting_decision');
      assert.equal(parked.parsed.task.block_category, 'awaiting_decision');
      assert.equal(parked.parsed.readiness_ready, false);
      assert.equal(parked.parsed.readiness_deps_ready, true);
      assert.equal(parked.parsed.readiness_reason, 'Awaiting decision');
      assert.equal(parked.parsed.readiness_unblocks_count, 0);
      // Inbox node must not pollute the task graph.
      assert.deepEqual(parked.parsed.children, []);
      assert.deepEqual(parked.parsed.ancestors, []);
      assert.deepEqual(parked.parsed.relates_to, []);
      assert.deepEqual(parked.parsed.unblocks, []);
      assert.deepEqual(parked.parsed.task.depends_on, []);

      const todo = await tasksMod.requestTaskDetail(client, 't-todo');
      assert.equal(todo.parsed.canonical_decision?.decision_id, 'inb-todo');
      assert.equal(todo.parsed.canonical_decision?.decision_status, 'clarifying');
      assert.equal(todo.parsed.canonical_decision?.policy_grant, undefined, 'spoofed packet policy_grant stripped');
      assert.equal(todo.parsed.canonical_decision?.snoozed_until_ms, 0);
      assert.equal(todo.parsed.canonical_decision_version, 9);
      assert.equal(todo.parsed.readiness_block_category, 'awaiting_decision');
      assert.equal(todo.parsed.task.block_category, 'awaiting_decision');
      assert.equal(todo.parsed.readiness_ready, false);
      assert.equal(todo.parsed.readiness_deps_ready, false);
      assert.equal(todo.parsed.readiness_reason, 'Awaiting decision');
      assert.equal(todo.parsed.readiness_unblocks_count, 0);
      assert.equal(todo.parsed.task.prerequisites[0]?.id, 't-dep-open');
      assert.equal(todo.parsed.task.prerequisites[0]?.resolved, false);

      // Confirm using hydrated canonical_decision_version; task.version stays 7 and detail clears.
      const spec = dcMod.buildCanonicalDecisionAction(
        parked.parsed.canonical_decision!,
        { kind: 'choose', option: parked.parsed.canonical_decision!.options[0]! },
        parked.parsed.canonical_decision_version,
      );
      assert.equal(spec.body['expected_version'], 6);
      await tasksMod.postTaskJson(client, 'POST', spec.path, { ...spec.body }, 'default', ac.signal, undefined, { confirmed: true });
      assert.deepEqual(commits[0]!['preconditions'], [
        { NodeVersion: { id: 'inb-parked', expected: 6 } },
        { NodeVersion: { id: policyId, expected: 0 } },
      ]);
      assert.equal(mock.nodes.get('t-parked')!.version, 7);

      const after = await tasksMod.requestTaskDetail(client, 't-parked', undefined, undefined, {
        etag: parked.etag,
        cachedRaw: parked.raw,
      });
      assert.equal(after.notModified, false);
      assert.equal(after.parsed.task.version, 7);
      assert.equal(after.parsed.canonical_decision, undefined);
      assert.equal(after.parsed.canonical_decision_version, undefined);
      assert.equal(after.parsed.readiness_block_category, undefined);
      assert.equal(after.parsed.task.block_category, undefined);
    }

    // 3. Multiple inbox_for edges: filters stale/non-decision/deleted/truncated/tool_access nodes,
    //    prefers target_ref === taskId then newest updated_at, and folds inbox updated_at into fallback ETag/304.
    {
      const mock = createMockDirectStore();
      mock.nodes.set('t-multi', {
        id: 't-multi', owner: 'agent:worker', tags: ['task', 'status:blocked', 'priority:1'],
        body: { id: 't-multi', title: 'Multi inbox', status: 'blocked', priority: 1 },
        version: 2, updated_at: 5_000,
      });
      const addEdge = (n: MockNode & { deleted?: boolean }) => {
        mock.nodes.set(n.id, n);
        mock.edges.push({ src: n.id, dst: 'node:t-multi', kind: 'inbox_for', created_at: 6_000 });
      };
      addEdge(makeDec('inb-answered', { taskId: 't-multi', decisionStatus: 'answered', updatedAt: 90_000 }));
      addEdge(makeDec('inb-cancelled', { taskId: 't-multi', decisionStatus: 'cancelled', updatedAt: 91_000 }));
      addEdge(makeDec('inb-resolved', { taskId: 't-multi', decisionStatus: 'resolved', updatedAt: 92_000 }));
      addEdge(makeDec('inb-resolved-flag', { taskId: 't-multi', extraBody: { resolved: true }, updatedAt: 92_500 }));
      addEdge(makeDec('inb-non-pending', { taskId: 't-multi', status: 'responded', updatedAt: 93_000 }));
      addEdge(makeDec('inb-tag-responded', { taskId: 't-multi', tags: ['inbox', 'decision:v1', 'status:responded'], updatedAt: 94_000 }));
      addEdge(makeDec('inb-tag-answered', { taskId: 't-multi', tags: ['inbox', 'decision:v1', 'status:answered'], updatedAt: 94_500 }));
      addEdge(makeDec('inb-no-v1-tag', { taskId: 't-multi', tags: ['inbox', 'status:pending'], updatedAt: 94_700 }));
      addEdge(makeDec('inb-tool-access', {
        taskId: 't-multi',
        extraBody: { inbox_kind: 'tool_access_request', kind: 'tool_access_request' },
        updatedAt: 95_000,
      }));
      addEdge(makeDec('inb-tool-kind', {
        taskId: 't-multi',
        extraBody: { kind: 'tool_access_request' },
        updatedAt: 95_500,
      }));
      addEdge(makeDec('inb-deleted', { taskId: 't-multi', deleted: true, updatedAt: 96_000 }));
      addEdge(makeDec('inb-trunc', { taskId: 't-multi', updatedAt: 97_000 }));
      addEdge(makeDec('inb-trunc-inline', { taskId: 't-multi', extraBody: { body_truncated: true }, updatedAt: 97_500 }));

      // Strip server seq headers/fields so ETag exercises fallbackTs (maxHydratedUpdated).
      const stripSeq = (base: { readonly directStore?: unknown; fetch: (i: RequestInfo | URL, init?: RequestInit) => Promise<Response> }) => ({
        ...(base.directStore !== undefined ? { directStore: base.directStore } : {}),
        async fetch(input: RequestInfo | URL, init?: RequestInit): Promise<Response> {
          const res = await base.fetch(input, init);
          const data = await res.json() as Record<string, unknown>;
          const r = data['result'] as Record<string, unknown> | undefined;
          if (r && r['Snapshot'] && typeof r['Snapshot'] === 'object') {
            delete (r['Snapshot'] as Record<string, unknown>)['seq'];
          }
          return new Response(JSON.stringify(data), { status: res.status, headers: { 'content-type': 'application/json' } });
        },
      });
      const { client: strict } = wrapStrictProjection(mock.client, { forceTruncateIds: new Set(['inb-trunc']) });
      const noSeqClient = stripSeq(strict);

      // With zero live open decisions, canonical_decision and awaiting_decision are omitted.
      const noneOpen = await tasksMod.requestTaskDetail(noSeqClient, 't-multi');
      assert.equal(noneOpen.parsed.canonical_decision, undefined);
      assert.equal(noneOpen.parsed.canonical_decision_version, undefined);
      assert.equal(noneOpen.parsed.readiness_block_category, undefined);
      assert.equal(noneOpen.parsed.task.block_category, undefined);
      assert.ok(noneOpen.etag?.includes('ts:97500'), `expected inbox updated_at in ETag, got ${noneOpen.etag}`);

      // Add two non-target_ref open decisions (newer wins), then an older target_ref match (target_ref wins),
      // then a newer target_ref match (newest target_ref wins).
      addEdge(makeDec('inb-edge-old', { taskId: 't-multi', targetRef: 'node:msg-1', version: 1, updatedAt: 100_000 }));
      addEdge(makeDec('inb-edge-new', { taskId: 't-multi', targetRef: 'node:msg-2', version: 2, updatedAt: 120_000 }));
      const edgePick = await tasksMod.requestTaskDetail(noSeqClient, 't-multi');
      assert.equal(edgePick.parsed.canonical_decision?.decision_id, 'inb-edge-new');
      assert.equal(edgePick.parsed.canonical_decision_version, 2);

      addEdge(makeDec('inb-tgt-old', { taskId: 't-multi', targetRef: 'node:t-multi', version: 3, updatedAt: 110_000 }));
      addEdge(makeDec('inb-tgt-new', { taskId: 't-multi', targetRef: 't-multi', version: 5, updatedAt: 115_000 }));
      const tgtPick = await tasksMod.requestTaskDetail(noSeqClient, 't-multi');
      assert.equal(tgtPick.parsed.canonical_decision?.decision_id, 'inb-tgt-new');
      assert.equal(tgtPick.parsed.canonical_decision_version, 5);
      assert.ok(tgtPick.etag?.includes('ts:120000'));

      // Unchanged -> 304; updating only the inbox node's updated_at busts ETag -> 200.
      const hit304 = await tasksMod.requestTaskDetail(noSeqClient, 't-multi', undefined, undefined, {
        etag: tgtPick.etag, cachedRaw: tgtPick.raw, cachedParsed: tgtPick.parsed,
      });
      assert.equal(hit304.notModified, true);

      mock.nodes.set('inb-tgt-new', makeDec('inb-tgt-new', {
        taskId: 't-multi', targetRef: 't-multi', status: 'responded', decisionStatus: 'answered',
        tags: ['inbox', 'decision:v1', 'status:responded'], version: 6, updatedAt: 130_000,
      }));
      const busted = await tasksMod.requestTaskDetail(noSeqClient, 't-multi', undefined, undefined, {
        etag: tgtPick.etag, cachedRaw: tgtPick.raw, cachedParsed: tgtPick.parsed,
      });
      assert.equal(busted.notModified, false);
      assert.ok(busted.etag?.includes('ts:130000'));
      assert.equal(busted.parsed.canonical_decision?.decision_id, 'inb-tgt-old');

      // Deleting an inbox node with a newer tombstone updated_at also busts ETag.
      mock.nodes.set('inb-tgt-old', makeDec('inb-tgt-old', {
        taskId: 't-multi', targetRef: 'node:t-multi', deleted: true, version: 4, updatedAt: 140_000,
      }));
      const afterDel = await tasksMod.requestTaskDetail(noSeqClient, 't-multi', undefined, undefined, {
        etag: busted.etag, cachedRaw: busted.raw, cachedParsed: busted.parsed,
      });
      assert.equal(afterDel.notModified, false);
      assert.ok(afterDel.etag?.includes('ts:140000'));
      assert.equal(afterDel.parsed.canonical_decision?.decision_id, 'inb-edge-new');
    }

    // 4. Terminal tasks skip inbox_for hydration; existing taskJson.block_category is preserved;
    //    needs_decision hydrates; 192 cap, degraded ETag=null, 401, and abort are enforced.
    {
      const mock = createMockDirectStore();
      for (const st of ['done', 'cancelled', 'archived'] as const) {
        const tid = `t-${st}`;
        mock.nodes.set(tid, {
          id: tid, owner: 'agent:worker', tags: ['task', `status:${st}`, 'priority:2'],
          body: { id: tid, title: `Task ${st}`, status: st, priority: 2 },
          version: 2, updated_at: 5_000,
        });
        mock.nodes.set(`inb-${st}`, makeDec(`inb-${st}`, { taskId: tid }));
        mock.edges.push({ src: `inb-${st}`, dst: `node:${tid}`, kind: 'inbox_for', created_at: 6_000 });
      }
      mock.nodes.set('t-needs', {
        id: 't-needs', owner: 'agent:worker', tags: ['task', 'status:needs_decision', 'priority:1'],
        body: { id: 't-needs', title: 'Needs decision', status: 'needs_decision', priority: 1 },
        version: 1, updated_at: 5_000,
      });
      mock.nodes.set('inb-needs', makeDec('inb-needs', { taskId: 't-needs', version: 2 }));
      mock.edges.push({ src: 'inb-needs', dst: 'node:t-needs', kind: 'inbox_for', created_at: 6_000 });

      mock.nodes.set('t-preset', {
        id: 't-preset', owner: 'agent:worker', tags: ['task', 'status:blocked', 'priority:1'],
        body: { id: 't-preset', title: 'Preset hold', status: 'blocked', block_category: 'held_external', priority: 1 },
        version: 1, updated_at: 5_000,
      });
      mock.nodes.set('inb-preset', makeDec('inb-preset', { taskId: 't-preset', version: 3 }));
      mock.edges.push({ src: 'inb-preset', dst: 'node:t-preset', kind: 'inbox_for', created_at: 6_000 });

      const { client, recorded } = wrapStrictProjection(mock.client);
      for (const st of ['done', 'cancelled', 'archived'] as const) {
        recorded.length = 0;
        const r = await tasksMod.requestTaskDetail(client, `t-${st}`);
        assert.equal(recorded.filter((x) => isHydrationRead(x.body)).length, 0, `${st}: 0 hydration reads`);
        assert.equal(r.parsed.canonical_decision, undefined);
        assert.equal(r.parsed.canonical_decision_version, undefined);
        assert.equal(r.parsed.readiness_block_category, undefined);
        assert.equal(r.parsed.task.block_category, undefined);
      }

      const needs = await tasksMod.requestTaskDetail(client, 't-needs');
      assert.equal(needs.parsed.canonical_decision?.decision_id, 'inb-needs');
      assert.equal(needs.parsed.canonical_decision_version, 2);
      assert.equal(needs.parsed.readiness_block_category, 'awaiting_decision');
      assert.equal(needs.parsed.task.block_category, 'awaiting_decision');

      const preset = await tasksMod.requestTaskDetail(client, 't-preset');
      assert.equal(preset.parsed.canonical_decision?.decision_id, 'inb-preset');
      assert.equal(preset.parsed.readiness_block_category, 'awaiting_decision');
      assert.equal(preset.parsed.task.block_category, 'held_external');

      // Transient 500 sets hydrateDegraded (etag: null, no canonical_decision/awaiting_decision); 401 & abort rethrow.
      const interceptHydrate = (onHydrate: () => Response | never) => ({
        ...client,
        async fetch(input: RequestInfo | URL, init?: RequestInit): Promise<Response> {
          const urlStr = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
          if (urlStr.includes('/api/v1/read') && typeof init?.body === 'string' && isHydrationRead(JSON.parse(init.body) as Record<string, unknown>)) {
            return onHydrate();
          }
          return client.fetch(input, init);
        },
      });
      const degraded = await tasksMod.requestTaskDetail(
        interceptHydrate(() => new Response(JSON.stringify({ error: 'boom' }), { status: 500 })),
        't-needs',
      );
      assert.equal(degraded.etag, null);
      assert.equal(degraded.parsed.canonical_decision, undefined);
      assert.equal(degraded.parsed.readiness_block_category, undefined);
      assert.equal(degraded.parsed.task.block_category, undefined);

      await assert.rejects(
        () => tasksMod.requestTaskDetail(
          interceptHydrate(() => new Response(JSON.stringify({ error: 'unauth' }), { status: 401 })),
          't-needs',
        ),
        (err: unknown) => err instanceof tasksMod.TaskApiError && err.status === 401,
      );
      const abortAc = new AbortController();
      await assert.rejects(
        () => tasksMod.requestTaskDetail(
          interceptHydrate(() => { abortAc.abort(); throw new DOMException('Aborted', 'AbortError'); }),
          't-needs',
          undefined,
          abortAc.signal,
        ),
        (err: unknown) => err instanceof tasksMod.TaskApiError && err.aborted === true,
      );

      // inbox_for shares the 192-read cap and is not starved by >192 missing task deps.
      for (let i = 0; i < 210; i += 1) {
        mock.edges.push({ src: 't-needs', dst: `node:t-missing-dep-${i}`, kind: 'depends_on', created_at: 100 + i });
      }
      recorded.length = 0;
      const capped = await tasksMod.requestTaskDetail(client, 't-needs');
      const chunkLens = recorded
        .filter((x) => x.path.endsWith('/api/v1/read') && isHydrationRead(x.body))
        .map((x) => ((x.body['read'] as Record<string, unknown>)['Snapshot'] as { reads: unknown[] }).reads.length);
      assert.deepEqual(chunkLens, [64, 64, 64]);
      assert.equal(capped.parsed.canonical_decision?.decision_id, 'inb-needs');
    }
  });

  it('populates readiness (ready, deps_ready, reason, unblocks_count) in Direct-Store detail with zero extra reads', async () => {
    const mock = createMockDirectStore();
    const isHydrationRead = (body: Record<string, unknown>): boolean => {
      const reads = ((body['read'] as Record<string, unknown> | undefined)?.['Snapshot'] as { reads?: Array<Record<string, unknown>> } | undefined)?.reads;
      return Array.isArray(reads) && reads.length > 0 && reads.every((x) => Boolean(x['Node']));
    };

    // Edge case 1: blocked/parked with 0 deps, waiting_on, external_hold, failed_parked, plain blocked, and linked decision.
    mock.nodes.set('t-wait-ext', {
      id: 't-wait-ext', owner: 'agent:worker', tags: ['task', 'status:blocked', 'waiting:external:foo', 'priority:1'],
      body: { id: 't-wait-ext', title: 'Waiting external', status: 'blocked', priority: 1 },
      version: 1, updated_at: 5_000,
    });
    mock.nodes.set('t-ext-hold', {
      id: 't-ext-hold', owner: 'agent:worker', tags: ['task', 'status:blocked', 'priority:1'],
      body: {
        id: 't-ext-hold', title: 'Held externally', status: 'blocked', priority: 1,
        external_hold: { target: 'v2', reason: 'Awaiting v2 cut', set_at_ms: 4_000 },
      },
      version: 1, updated_at: 5_000,
    });
    mock.nodes.set('t-failed-parked', {
      id: 't-failed-parked', owner: 'agent:worker', tags: ['task', 'status:blocked', 'parked', 'priority:1'],
      body: { id: 't-failed-parked', title: 'Failed parked', status: 'blocked', block_category: 'failed_parked', priority: 1 },
      version: 1, updated_at: 5_000,
    });
    mock.nodes.set('t-plain-blocked', {
      id: 't-plain-blocked', owner: 'agent:worker', tags: ['task', 'status:blocked', 'priority:1'],
      body: { id: 't-plain-blocked', title: 'Plain blocked', status: 'blocked', priority: 1 },
      version: 1, updated_at: 5_000,
    });
    mock.nodes.set('t-wait-human', {
      id: 't-wait-human', owner: 'agent:worker', tags: ['task', 'status:blocked', 'waiting:human:owner', 'priority:1'],
      body: { id: 't-wait-human', title: 'Waiting human', status: 'blocked', priority: 1 },
      version: 1, updated_at: 5_000,
    });
    mock.nodes.set('t-parked-plain', {
      id: 't-parked-plain', owner: 'agent:worker', tags: ['task', 'status:blocked', 'parked', 'priority:1'],
      body: { id: 't-parked-plain', title: 'Parked no decision', status: 'blocked', blocked_kind: 'parked', priority: 1 },
      version: 1, updated_at: 5_000,
    });
    mock.nodes.set('t-blocked-dec', {
      id: 't-blocked-dec', owner: 'agent:worker', tags: ['task', 'status:blocked', 'priority:1'],
      body: { id: 't-blocked-dec', title: 'Blocked with decision', status: 'blocked', priority: 1 },
      version: 1, updated_at: 5_000,
    });
    mock.nodes.set('inb-blocked-dec', {
      id: 'inb-blocked-dec', owner: 'agent:lead',
      tags: ['inbox', 'status:pending', 'attention:decision', 'decision:v1'],
      body: {
        inbox_kind: 'decision_request', status: 'pending', decision_status: 'open',
        target_ref: 'node:t-blocked-dec',
        decision_packet: { headline: 'Pick path', context: 'Need ruling', options: [{ id: 'a', label: 'A', door: 'two_way' }] },
      },
      version: 2, updated_at: 6_000,
    });
    mock.edges.push({ src: 'inb-blocked-dec', dst: 'node:t-blocked-dec', kind: 'inbox_for', created_at: 6_000 });

    // Edge case 2: dep-waiting todo, unblocked todo or in_progress, and unblocks_count filtering live non-terminal tasks.
    mock.nodes.set('t-dep-done', {
      id: 't-dep-done', owner: 'agent:worker', tags: ['task', 'status:done', 'priority:2'],
      body: { id: 't-dep-done', title: 'Done dep', status: 'done', priority: 2 },
      version: 1, updated_at: 4_000,
    });
    mock.nodes.set('t-dep-active', {
      id: 't-dep-active', owner: 'agent:worker', tags: ['task', 'status:in_progress', 'priority:2'],
      body: { id: 't-dep-active', title: 'Active dep', status: 'in_progress', priority: 2 },
      version: 1, updated_at: 4_100,
    });
    mock.nodes.set('t-dep-waiting', {
      id: 't-dep-waiting', owner: 'agent:worker', tags: ['task', 'status:todo', 'priority:2'],
      body: { id: 't-dep-waiting', title: 'Dep waiting', status: 'todo', priority: 2 },
      version: 1, updated_at: 4_200,
    });
    mock.nodes.set('t-unblocked-todo', {
      id: 't-unblocked-todo', owner: 'agent:worker', tags: ['task', 'status:todo', 'priority:2'],
      body: { id: 't-unblocked-todo', title: 'Unblocked todo', status: 'todo', priority: 2 },
      version: 1, updated_at: 4_300,
    });
    mock.nodes.set('t-unblocks-root', {
      id: 't-unblocks-root', owner: 'agent:worker', tags: ['task', 'status:in_progress', 'priority:1'],
      body: { id: 't-unblocks-root', title: 'Upstream root', status: 'in_progress', priority: 1 },
      version: 1, updated_at: 4_400,
    });
    mock.nodes.set('t-down-todo', {
      id: 't-down-todo', owner: 'agent:worker', tags: ['task', 'status:todo', 'priority:2'],
      body: { id: 't-down-todo', title: 'Downstream live todo', status: 'todo', priority: 2 },
      version: 1, updated_at: 4_500,
    });
    mock.nodes.set('t-down-done', {
      id: 't-down-done', owner: 'agent:worker', tags: ['task', 'status:done', 'priority:2'],
      body: { id: 't-down-done', title: 'Downstream done', status: 'done', priority: 2 },
      version: 1, updated_at: 4_600,
    });
    mock.nodes.set('t-down-del', {
      id: 't-down-del', owner: 'agent:worker', tags: ['task', 'status:todo', 'priority:2'],
      body: { id: 't-down-del', title: 'Downstream deleted', status: 'todo', priority: 2 },
      version: 1, updated_at: 4_700,
      deleted: true,
    } as MockNode & { deleted: boolean });
    mock.edges.push(
      { src: 't-dep-waiting', dst: 'node:t-dep-active', kind: 'depends_on', created_at: 4_200 },
      { src: 't-unblocked-todo', dst: 'node:t-dep-done', kind: 'depends_on', created_at: 4_300 },
      { src: 't-down-todo', dst: 'node:t-unblocks-root', kind: 'depends_on', created_at: 4_500 },
      { src: 't-down-done', dst: 'node:t-unblocks-root', kind: 'depends_on', created_at: 4_600 },
      { src: 't-down-del', dst: 'node:t-unblocks-root', kind: 'depends_on', created_at: 4_700 },
    );

    // Edge case 3: terminal statuses.
    for (const st of ['done', 'cancelled', 'archived'] as const) {
      mock.nodes.set(`t-term-${st}`, {
        id: `t-term-${st}`, owner: 'agent:worker', tags: ['task', `status:${st}`, 'priority:2'],
        body: { id: `t-term-${st}`, title: `Term ${st}`, status: st, priority: 2 },
        version: 1, updated_at: 5_000,
      });
    }

    const { client, recorded } = wrapStrictProjection(mock.client);

    const rWaitExt = await tasksMod.requestTaskDetail(client, 't-wait-ext');
    assert.equal(rWaitExt.parsed.readiness_ready, false);
    assert.equal(rWaitExt.parsed.readiness_deps_ready, true);
    assert.equal(rWaitExt.parsed.readiness_reason, 'Waiting on external:foo');
    assert.equal(rWaitExt.parsed.readiness_block_category, undefined);

    const rExtHold = await tasksMod.requestTaskDetail(client, 't-ext-hold');
    assert.equal(rExtHold.parsed.readiness_ready, false);
    assert.equal(rExtHold.parsed.readiness_deps_ready, true);
    assert.equal(rExtHold.parsed.readiness_reason, 'Held externally on v2');

    const rFailedParked = await tasksMod.requestTaskDetail(client, 't-failed-parked');
    assert.equal(rFailedParked.parsed.readiness_ready, false);
    assert.equal(rFailedParked.parsed.readiness_deps_ready, true);
    assert.equal(rFailedParked.parsed.readiness_reason, 'Parked after repeated failures');
    assert.equal(rFailedParked.parsed.readiness_block_category, 'failed_parked');

    const rPlainBlocked = await tasksMod.requestTaskDetail(client, 't-plain-blocked');
    assert.equal(rPlainBlocked.parsed.readiness_ready, false);
    assert.equal(rPlainBlocked.parsed.readiness_deps_ready, true);
    assert.equal(rPlainBlocked.parsed.readiness_reason, 'Blocked');
    assert.equal(rPlainBlocked.parsed.readiness_block_category, undefined);

    const rBlockedDec = await tasksMod.requestTaskDetail(client, 't-blocked-dec');
    assert.equal(rBlockedDec.parsed.readiness_ready, false);
    assert.equal(rBlockedDec.parsed.readiness_deps_ready, true);
    assert.equal(rBlockedDec.parsed.readiness_reason, 'Awaiting decision');
    assert.equal(rBlockedDec.parsed.readiness_block_category, 'awaiting_decision');

    const rDepWaiting = await tasksMod.requestTaskDetail(client, 't-dep-waiting');
    assert.equal(rDepWaiting.parsed.readiness_ready, false);
    assert.equal(rDepWaiting.parsed.readiness_deps_ready, false);
    assert.equal(rDepWaiting.parsed.readiness_reason, 'Blocked by 1 task');

    const rUnblockedTodo = await tasksMod.requestTaskDetail(client, 't-unblocked-todo');
    assert.equal(rUnblockedTodo.parsed.readiness_ready, true);
    assert.equal(rUnblockedTodo.parsed.readiness_deps_ready, true);
    assert.equal(rUnblockedTodo.parsed.readiness_reason, undefined);

    const rUnblocksRoot = await tasksMod.requestTaskDetail(client, 't-unblocks-root');
    assert.equal(rUnblocksRoot.parsed.readiness_ready, true);
    assert.equal(rUnblocksRoot.parsed.readiness_deps_ready, true);
    assert.equal(rUnblocksRoot.parsed.readiness_reason, undefined);
    assert.equal(rUnblocksRoot.parsed.readiness_unblocks_count, 1);

    for (const [st, expectedReason] of [['done', 'Done'], ['cancelled', 'Cancelled'], ['archived', 'Archived']] as const) {
      recorded.length = 0;
      const rTerm = await tasksMod.requestTaskDetail(client, `t-term-${st}`);
      assert.equal(recorded.filter((x) => isHydrationRead(x.body)).length, 0, `${st}: 0 extra reads`);
      assert.equal(rTerm.parsed.readiness_ready, false);
      assert.equal(rTerm.parsed.readiness_reason, expectedReason);
      assert.equal(rTerm.parsed.readiness_block_category, undefined);
    }

    for (const [id, expectedReason] of [['t-wait-human', 'Waiting on human:owner'], ['t-parked-plain', 'Blocked']] as const) {
      recorded.length = 0;
      const r = await tasksMod.requestTaskDetail(client, id);
      assert.equal(recorded.filter((x) => x.path.endsWith('/api/v1/read')).length, 1, `${id}: single snapshot read`);
      assert.equal(recorded.filter((x) => isHydrationRead(x.body)).length, 0, `${id}: 0 hydration reads`);
      assert.equal(recorded.filter((x) => x.path.includes('/api/inbox')).length, 0, `${id}: 0 /api/inbox GETs`);
      assert.equal(r.parsed.readiness_ready, false);
      assert.equal(r.parsed.readiness_deps_ready, true);
      assert.equal(r.parsed.readiness_reason, expectedReason);
      assert.equal(r.parsed.readiness_block_category, undefined);
      assert.equal(r.parsed.task.block_category, undefined);
    }
  });

  it('task-7478: computeTaskSummaryCounts round-trips losslessly with parseNeedsYouCounts/parseStageCounts, excludes hidden/container rows, dedups inbox_for, and collapses halted lanes', () => {
    const NOW = 1_700_000_000_000;
    const tasks: Array<Record<string, unknown>> = [
      // Excluded from open attention & tone=danger:
      { id: 't-container', status: 'blocked', is_container: true, version: 1 },
      { id: 't-parked', status: 'blocked', parked: true, version: 1 },
      { id: 't-deferred', status: 'needs_decision', deferred_until_ms: NOW + 50_000, version: 1 },
      { id: 't-snoozed', status: 'blocked', snoozed_until_ms: NOW + 20_000, version: 1 },
      { id: 't-dismissed', status: 'blocked', dismissed_at_ms: NOW - 100, dismissed_rev: 3, version: 3 },
      // Resurfaced dismissal (version 4 > dismissed_rev 3):
      { id: 't-resurfaced', status: 'todo', tags: ['triage'], dismissed_at_ms: NOW - 100, dismissed_rev: 3, version: 4 },
      // Covered by open (and snoozed!) inbox decisions -> suppressed from double-counting:
      { id: 't-cov-open', status: 'needs_decision', version: 1 },
      { id: 't-cov-snz', status: 'todo', tags: ['triage'], binding_id: 'flywheel_binding:b-snz', version: 1 },
      // in_review: 1 viewer-actionable, 1 autonomous agent-only:
      { id: 't-rev-me', status: 'in_review', reviewers: ['human:alice'], version: 1 },
      { id: 't-rev-bot', status: 'in_review', reviewers: ['agent:reviewer'], version: 1 },
      // Other stages:
      { id: 't-ip', status: 'in_progress', version: 1 },
      { id: 't-done', status: 'done', completed_at_ms: NOW - 1_000, version: 1 },
      { id: 't-cancel', status: 'cancelled', version: 1 },
      // 25 submitted tasks queued behind halted lane:promote (must NOT inflate stalled):
      ...Array.from({ length: 25 }, (_, i) => ({
        id: `t-sub-${i}`, status: 'submitted', tags: ['attention:stalled'], version: 1,
      })),
    ];
    const inbox: Array<Record<string, unknown>> = [
      { id: 'inb-open', status: 'pending', tags: ['inbox', 'decision:v1'], decision_status: 'open', inbox_for: ['t-cov-open'] },
      { id: 'inb-snz', status: 'pending', tags: ['inbox', 'decision:v1'], decision_status: 'open', snoozed_until_ms: NOW + 10_000, metadata: { binding_id: 'flywheel_binding:b-snz' } },
      { id: 'inb-lane', status: 'pending', tags: ['inbox', 'decision:v1'], decision_status: 'open', target_ref: 'lane:promote' },
    ];
    const sum = tasksMod.computeTaskSummaryCounts(tasks, [], inbox, { nowMs: NOW, viewerPrincipal: 'human:alice' });
    const ny = tasksMod.parseNeedsYouCounts(sum['needs_you_counts']);
    const sc = tasksMod.parseStageCounts(sum['stage_counts']);
    assert.deepEqual(ny, sum['needs_you_counts']);
    assert.deepEqual(sc, sum['stage_counts']);
    assert.deepEqual(ny, { total: 4, decision: 2, review: 1, triage: 1, stalled: 0 });
    assert.equal(ny!.total, ny!.decision + ny!.review + ny!.triage + ny!.stalled);
    assert.deepEqual(sc, {
      blocked: 4, in_progress: 1, in_review: 2, approved: 0, submitted: 25,
      todo: 2, needs_decision: 2, done: 1, cancelled: 1,
    });
    assert.equal(sum['tone'], 'warn', 'excluded blocked rows must not trigger danger tone');
    assert.equal(sum['next_expiry_ms'], NOW + 10_000);
    assert.deepEqual(sum['halted_lane_blocks'], { 'lane:promote': 25 });
    assert.equal(sum['halted_lane_blocks_count'], 25);
  });
});
