// Unit & structural-hygiene tests for @imp/core/commands (specs/packages.md, FB-6, T-PKG-13).
import assert from 'node:assert/strict';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(TEST_DIR, '../../..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const stem = specifier.endsWith('.js') ? specifier.slice(0, -3) : !extname(specifier) ? specifier : '';
      if (stem) {
        const cand = resolve(dirname(fileURLToPath(context.parentURL)), `${stem}.ts`);
        if (existsSync(cand)) return nextResolve(pathToFileURL(cand).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

const {
  MAX_SNOOZE_HORIZON_MS,
  PROTOCOL_VERBS,
  awaitCommandResult,
  commitProtocolMove,
  dispatchCommand,
  dispatchProtocolVerb,
  isCanonicalTargetRef,
  isProtocolVerb,
  sha256HexCanonicalJson,
} = await import('../core/commands.ts');
import type { CommandAwaitTransport, CommandCommitTransport } from '../core/commands.ts';
import type { InboundSyncEvent, NodeRecord, TransportCommitRequest, TransportCommitResult } from '../core/state.ts';

describe('@imp/core/commands (T-PKG-13 & FB-6)', () => {
  it('1. dispatchCommand emits canonical cmd:<clientOpId> + status:queued + door + params + storeId + assigned_to + memoized expires_at_ms', async () => {
    const commits: TransportCommitRequest[] = [];
    const transport: CommandCommitTransport = {
      async commit(req): Promise<TransportCommitResult> {
        commits.push(req);
        return { ok: true, headSeq: commits.length };
      },
    };
    const ac = new AbortController();
    const res1 = await dispatchCommand(transport, {
      storeId: 'space-alpha',
      op: 'tasks.nudge',
      door: 'two_way',
      params: { task_id: 't-1', b: 2, a: 1 },
      clientOpId: 'op-canon-1',
      assignee: 'agent:tasks',
      extraTags: ['op:tasks.nudge'],
      timeoutMs: 45_000,
    }, ac.signal);

    assert.equal(res1.commandId, 'cmd:op-canon-1');
    assert.equal(res1.clientOpId, 'op-canon-1');
    assert.equal(res1.commit.ok, true);
    assert.equal(commits.length, 1);
    assert.equal(commits[0]!.storeId, 'space-alpha');
    assert.deepEqual(commits[0]!.preconditions, [{ NodeVersion: { id: 'cmd:op-canon-1', expected: 0 } }]);
    assert.equal(commits[0]!.ops.length, 2);

    const putCmd = commits[0]!.ops[0] as { PutNode: { id: string; tags: string[]; body: Record<string, unknown> } };
    assert.equal(putCmd.PutNode.id, 'cmd:op-canon-1');
    assert.deepEqual(putCmd.PutNode.tags, ['agent_command', 'status:queued', 'op:tasks.nudge']);
    assert.equal(putCmd.PutNode.body['op'], 'tasks.nudge');
    assert.equal(putCmd.PutNode.body['door'], 'two_way');
    assert.deepEqual(putCmd.PutNode.body['params'], { task_id: 't-1', b: 2, a: 1 });
    assert.equal(putCmd.PutNode.body['client_op_id'], 'op-canon-1');
    assert.equal(putCmd.PutNode.body['timeout_ms'], 45_000);
    assert.equal(typeof putCmd.PutNode.body['expires_at_ms'], 'number');

    const putEdge = commits[0]!.ops[1] as { PutEdge: { src: string; dst: string; kind: string } };
    assert.deepEqual(putEdge.PutEdge, { src: 'cmd:op-canon-1', dst: 'agent:tasks', kind: 'assigned_to' });

    // Delayed retry with same clientOpId emits byte-identical body (memoized expires_at_ms).
    await new Promise((r) => setTimeout(r, 10));
    await dispatchCommand(transport, {
      storeId: 'space-alpha',
      op: 'tasks.nudge',
      door: 'two_way',
      params: { task_id: 't-1', b: 2, a: 1 },
      clientOpId: 'op-canon-1',
      assignee: 'agent:tasks',
      extraTags: ['op:tasks.nudge'],
      timeoutMs: 45_000,
    }, ac.signal);
    assert.equal(JSON.stringify(commits[0]), JSON.stringify(commits[1]));
  });

  it('2. dispatchCommand builds inline human:* one_way approval with canonical params_sha256 (and honors explicit approvalRef)', async () => {
    const commits: TransportCommitRequest[] = [];
    const transport: CommandCommitTransport = {
      async commit(req): Promise<TransportCommitResult> {
        commits.push(req);
        return { ok: true, headSeq: commits.length };
      },
    };
    const ac = new AbortController();
    const params = { z: 9, nested: { b: true, a: 'ok' } };
    const expectedSha = await sha256HexCanonicalJson(params);

    const r1 = await dispatchCommand(transport, {
      storeId: 'default',
      op: 'flywheel.control',
      door: 'one_way',
      params,
      clientOpId: 'op-oneway-1',
      approval: { approvedBy: 'alice' },
    }, ac.signal);
    assert.equal(r1.approvalRef, 'approval:op-oneway-1');
    const ops1 = commits[0]!.ops;
    assert.equal(ops1.length, 2);
    const putAp = ops1[0] as { PutNode: { id: string; tags: string[]; body: Record<string, unknown> } };
    assert.equal(putAp.PutNode.id, 'approval:op-oneway-1');
    assert.deepEqual(putAp.PutNode.tags, ['approval', 'status:approved']);
    assert.equal(putAp.PutNode.body['command_id'], 'cmd:op-oneway-1');
    assert.equal(putAp.PutNode.body['params_sha256'], expectedSha);
    assert.equal(putAp.PutNode.body['approved_by'], 'human:alice');
    const putCmd = ops1[1] as { PutNode: { body: { approval: Record<string, unknown> } } };
    assert.equal(putCmd.PutNode.body.approval['approval_ref'], 'approval:op-oneway-1');
    assert.equal(putCmd.PutNode.body.approval['approved_by'], 'human:alice');

    // Explicit approvalRef omits redundant approval node PutNode.
    const r2 = await dispatchCommand(transport, {
      storeId: 'default',
      op: 'tasks.pipeline.control',
      door: 'one_way',
      params: { action: 'reset_breaker', confirmed: true },
      clientOpId: 'op-oneway-2',
      approval: { approvedBy: 'human:bob', approvalRef: 'inline-confirmed', approvedAtMs: 12345 },
    }, ac.signal);
    assert.equal(r2.approvalRef, 'inline-confirmed');
    assert.equal(commits[1]!.ops.length, 1);

    // Rejects non-human or empty approver on one_way.
    await assert.rejects(
      () => dispatchCommand(transport, {
        storeId: 'default',
        op: 'tasks.pipeline.control',
        door: 'one_way',
        params: {},
        clientOpId: 'op-oneway-bad',
        approval: { approvedBy: 'agent:rogue' },
      }, ac.signal),
      /human:/,
    );
  });

  it('3. awaitCommandResult correlates SSE cmd_result:<clientOpId>, polling fallback, terminal error/cancel, abort & timeout', async () => {
    const ac = new AbortController();

    // (a) Immediate terminal read.
    const immediateNode: NodeRecord = {
      id: 'cmd:imm-1',
      tags: ['agent_command', 'status:succeeded'],
      owner: 'human:alice',
      body: { result: { ok: true, count: 3 } },
      version: 2,
      updated_at: 100,
    };
    const immTransport: CommandAwaitTransport = {
      async read() { return { kind: 'node', node: immediateNode, asOfSeq: 42 }; },
    };
    const immOut = await awaitCommandResult(immTransport, 'default', 'cmd:imm-1', ac.signal);
    assert.equal(immOut.status, 'succeeded');
    assert.deepEqual(immOut.result, { ok: true, count: 3 });
    assert.equal(immOut.headSeq, 42);

    // (b) SSE delta cmd_result:<clientOpId> wakeup without waiting on poll delay.
    let emitSse: ((ev: InboundSyncEvent) => void) | null = null;
    const sseTransport: CommandAwaitTransport = {
      async read() {
        return {
          kind: 'node',
          node: { id: 'cmd:sse-1', tags: ['agent_command', 'status:queued'], owner: '', body: {}, version: 1, updated_at: 1 },
          asOfSeq: 10,
        };
      },
      connect(_cursor, onEvent) { emitSse = onEvent as (ev: InboundSyncEvent) => void; },
    };
    const ssePromise = awaitCommandResult(sseTransport, 'space-b', 'cmd:sse-1', ac.signal, { timeoutMs: 2000 });
    await new Promise((r) => setTimeout(r, 15));
    assert.ok(emitSse, 'connect registered listener');
    emitSse!({
      kind: 'delta',
      storeId: 'space-b',
      txSeq: 11,
      lastSeq: 11,
      ops: [{
        kind: 'emit_event',
        eventKind: 'cmd_result:sse-1',
        target: 'cmd:sse-1',
        payload: { status: 'succeeded', result: { via: 'sse' }, seq: 11 },
      }],
    });
    const sseOut = await ssePromise;
    assert.equal(sseOut.status, 'succeeded');
    assert.deepEqual(sseOut.result, { via: 'sse' });
    assert.equal(sseOut.headSeq, 11);

    // (c) Poll fallback resolves terminal failed status.
    let reads = 0;
    const pollTransport: CommandAwaitTransport = {
      async read() {
        reads += 1;
        return {
          kind: 'node',
          node: {
            id: 'cmd:poll-1',
            tags: ['agent_command', reads >= 2 ? 'status:failed' : 'status:running'],
            owner: '',
            body: reads >= 2 ? { code: 'E_BOOM', error: 'boom' } : {},
            version: reads,
            updated_at: 10,
          },
          asOfSeq: 20 + reads,
        };
      },
    };
    const pollOut = await awaitCommandResult(pollTransport, 'default', 'cmd:poll-1', ac.signal, { timeoutMs: 2000 });
    assert.equal(pollOut.status, 'failed');
    assert.equal(pollOut.error?.['code'], 'E_BOOM');

    // (d) Timeout produces E_COMMAND_TIMEOUT (status 504), and AbortSignal produces AbortError.
    const neverTransport: CommandAwaitTransport = {
      async read() { return { kind: 'node', node: null, asOfSeq: 1 }; },
    };
    await assert.rejects(
      () => awaitCommandResult(neverTransport, 'default', 'cmd:tmo-1', ac.signal, { timeoutMs: 30 }),
      (e: unknown) => (e as { code?: string; status?: number }).code === 'E_COMMAND_TIMEOUT' && (e as { status?: number }).status === 504,
    );
    const abAc = new AbortController();
    abAc.abort();
    await assert.rejects(
      () => awaitCommandResult(neverTransport, 'default', 'cmd:ab-1', abAc.signal),
      (e: unknown) => (e as { name?: string }).name === 'AbortError',
    );
  });

  it('4. commitProtocolMove commits typed ac.move with CAS on ac_sstate:<scope> and fails closed on invalid inputs', async () => {
    const commits: TransportCommitRequest[] = [];
    const transport: CommandCommitTransport = {
      async commit(req): Promise<TransportCommitResult> {
        commits.push(req);
        return { ok: true, headSeq: 99 };
      },
    };
    const ac = new AbortController();
    const res = await commitProtocolMove(transport, {
      storeId: 'default',
      scopeId: 'thread-42',
      protocolRef: 'ac.protocol:swarm@1',
      moveKind: 'propose',
      role: 'proposer',
      payload: { claim: 'ship it' },
      expectedScopeStateVersion: 7,
      clientOpId: 'mv-1',
    }, ac.signal);

    assert.equal(res.ok, true);
    assert.equal(commits.length, 1);
    assert.deepEqual(commits[0]!.preconditions, [
      { NodeVersion: { id: 'ac_sstate:thread-42', expected: 7 } },
      { NodeVersion: { id: 'ac_move:mv-1', expected: 0 } },
    ]);
    const putMove = commits[0]!.ops[0] as { PutNode: { id: string; tags: string[]; body: Record<string, unknown> } };
    assert.equal(putMove.PutNode.id, 'ac_move:mv-1');
    assert.deepEqual(putMove.PutNode.tags, ['ac.move', 'ac_scope:thread-42', 'move:propose', 'role:proposer']);
    assert.equal(putMove.PutNode.body['scope_id'], 'thread-42');
    assert.equal(putMove.PutNode.body['protocol_ref'], 'ac.protocol:swarm@1');
    assert.deepEqual(putMove.PutNode.body['payload'], { claim: 'ship it' });
    const putEdge = commits[0]!.ops[1] as { PutEdge: { src: string; dst: string; kind: string } };
    assert.deepEqual(putEdge.PutEdge, { src: 'ac_move:mv-1', dst: 'node:ac_scope:thread-42', kind: 'child_of' });

    const bad = await commitProtocolMove(transport, {
      storeId: 'default',
      scopeId: 'thread-42',
      protocolRef: 'ac.protocol:swarm@1',
      moveKind: 'propose',
      role: 'proposer',
      payload: {},
      expectedScopeStateVersion: -1,
      clientOpId: 'mv-bad',
    }, ac.signal);
    assert.equal(bad.ok, false);
    if (!bad.ok) assert.equal(bad.kind, 'validation');
  });

  it('5. structural hygiene: 0 duplicate agent_command builders or cmd-/cmd_ drift in packages/*/ui and 0 /api/computer/ or runComputerDirect in aux_views.ts', () => {
    const pluginsDir = resolve(REPO_ROOT, 'packages');
    const offenders: string[] = [];
    const walk = (dir: string, rel: string): void => {
      for (const entry of readdirSync(dir, { withFileTypes: true })) {
        if (entry.isDirectory()) {
          if (entry.name !== 'dist' && entry.name !== 'tests') walk(resolve(dir, entry.name), `${rel}/${entry.name}`);
          continue;
        }
        if (!entry.isFile() || !entry.name.endsWith('.ts') || entry.name.endsWith('.d.ts') || entry.name.endsWith('.test.ts')) continue;
        const src = readFileSync(resolve(dir, entry.name), 'utf8');
        const noComments = src.replace(/\/\/[^\n]*/g, '').replace(/\/\*[\s\S]*?\*\//g, '');
        if (/['"`]agent_command['"`]/.test(noComments) || /`cmd[-_]\$\{/.test(noComments)) {
          offenders.push(`${rel}/${entry.name}`);
        }
      }
    };
    const agentUiDir = resolve(REPO_ROOT, 'agent', 'ui');
    if (existsSync(agentUiDir)) walk(agentUiDir, 'agent/ui');
    for (const plugin of readdirSync(pluginsDir)) {
      const uiDir = resolve(pluginsDir, plugin, 'ui');
      if (existsSync(uiDir)) walk(uiDir, `packages/${plugin}/ui`);
    }
    assert.deepEqual(offenders, [], `duplicate agent_command emitters or cmd-/cmd_ drift found: ${offenders.join(', ')}`);

    const auxViews = readFileSync(resolve(REPO_ROOT, 'packages/workbench/ui/aux_views.ts'), 'utf8');
    assert.equal(auxViews.includes('/api/computer/'), false, 'aux_views.ts must contain 0 /api/computer/ URLs');
    assert.equal(auxViews.includes('runComputerDirect'), false, 'aux_views.ts must contain 0 runComputerDirect calls');

    // Frame-safety: commands.ts must never import host-only ui/core/host/* modules.
    const cmdSrc = readFileSync(resolve(REPO_ROOT, 'clients/web/core/commands.ts'), 'utf8');
    assert.equal(/from\s+['"]\.\/host\//.test(cmdSrc), false, 'commands.ts must stay outside ui/core/host/');
  });

  it('6. T-PKG-13: dispatchCommand works over both StoreTransport and FrameTransport (tasks.pipeline.control one_way & tasks.nudge)', async () => {
    const { createStoreTransport } = await import('../core/host/store.ts');
    const { createFrameTransport } = await import('../core/transports/frame.ts');
    const ac = new AbortController();

    // (a) StoreTransport with multi-space storeId & tasks.pipeline.control (reset_breaker, bulk unpark_all) + tasks.nudge.
    const storeCalls: Array<{ url: string; body: Record<string, unknown> }> = [];
    const store = createStoreTransport({
      baseUrl: 'https://imp.example.test',
      useSharedWorker: false,
      signal: ac.signal,
      fetch: (async (input: RequestInfo | URL, init?: RequestInit) => {
        storeCalls.push({ url: String(input), body: JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown> });
        return new Response(JSON.stringify({ ok: true, head_seq: storeCalls.length }), {
          status: 200,
          headers: { 'content-type': 'application/json', 'x-imp-store-uid': 'uid-space-9' },
        });
      }) as typeof fetch,
    });
    try {
      for (const [opId, op, door, params] of [
        ['op-st-1', 'tasks.pipeline.control', 'one_way', { action: 'reset_breaker', confirmed: true }],
        ['op-st-2', 'tasks.pipeline.control', 'one_way', { action: 'unpark_all', task_ids: ['t1', 't2', 't3', 't4'], confirmed: true }],
        ['op-st-3', 'tasks.nudge', 'two_way', { task_id: 't1', actor: 'human:alice' }],
      ] as const) {
        const out = await dispatchCommand(store, {
          storeId: 'space-9',
          op,
          door,
          params,
          clientOpId: opId,
          ...(door === 'one_way' ? { approval: { approvedBy: 'human:alice', approvalRef: 'inline-confirmed', approvedAtMs: 99 } } : {}),
        }, ac.signal);
        assert.equal(out.commandId, `cmd:${opId}`);
        assert.equal(out.commit.ok, true);
      }
      assert.equal(storeCalls.length, 3);
      for (const [i, call] of storeCalls.entries()) {
        assert.ok(call.url.includes('space-9'), `expected storeId in URL: ${call.url}`);
        const ops = call.body['ops'] as Array<{ PutNode: { id: string; tags: string[]; body: Record<string, unknown> } }>;
        assert.equal(ops[0]!.PutNode.id, `cmd:op-st-${i + 1}`);
        assert.deepEqual(ops[0]!.PutNode.tags, ['agent_command', 'status:queued']);
        assert.equal(ops[0]!.PutNode.body['door'], i < 2 ? 'one_way' : 'two_way');
      }
    } finally {
      store.close();
    }

    // (b) FrameTransport over MessageChannel (frame.state 'commit' + 'read' round-trip).
    const ch = new MessageChannel();
    const frameCommits: TransportCommitRequest[] = [];
    let frameReads = 0;
    ch.port2.onmessage = (ev) => {
      const msg = ev.data as { type: string; reqId: string; method?: string; payload?: unknown };
      if (msg.type === 'frame.state' && msg.method === 'commit') {
        frameCommits.push(msg.payload as TransportCommitRequest);
        ch.port2.postMessage({ v: 1, type: 'host.rpc_result', reqId: msg.reqId, ok: true, data: { ok: true, headSeq: 12 } });
      } else if (msg.type === 'frame.state' && msg.method === 'read') {
        frameReads++;
        const node = frameReads >= 2
          ? { id: 'cmd:op-fr-1', tags: ['agent_command', 'status:succeeded'], owner: 'agent:tasks', body: { result: { nudged: true } }, version: 2, updated_at: 20 }
          : { id: 'cmd:op-fr-1', tags: ['agent_command', 'status:queued'], owner: 'human:alice', body: {}, version: 1, updated_at: 10 };
        ch.port2.postMessage({ v: 1, type: 'host.rpc_result', reqId: msg.reqId, ok: true, data: { kind: 'node', node, asOfSeq: 13 } });
      }
    };
    ch.port2.start();
    const frame = createFrameTransport(ch.port1, { signal: ac.signal });
    try {
      const fr = await dispatchCommand(frame, {
        storeId: 'space-9',
        op: 'tasks.nudge',
        door: 'two_way',
        params: { task_id: 't1' },
        clientOpId: 'op-fr-1',
      }, ac.signal);
      assert.equal(fr.commandId, 'cmd:op-fr-1');
      assert.equal(fr.commit.ok, true);
      assert.equal(frameCommits.length, 1);
      assert.equal(frameCommits[0]!.storeId, 'space-9');
      const put = frameCommits[0]!.ops[0] as { PutNode: { id: string; tags: string[]; body: Record<string, unknown> } };
      assert.equal(put.PutNode.id, 'cmd:op-fr-1');
      assert.deepEqual(put.PutNode.tags, ['agent_command', 'status:queued']);
      assert.equal(put.PutNode.body['op'], 'tasks.nudge');
      assert.equal(put.PutNode.body['door'], 'two_way');

      const frRes = await awaitCommandResult(frame, 'space-9', fr.commandId, ac.signal, { timeoutMs: 2000 });
      assert.equal(frRes.status, 'succeeded');
      assert.deepEqual(frRes.result, { nudged: true });
      assert.equal(frRes.headSeq, 13);
    } finally {
      frame.close();
      ch.port2.close();
      ac.abort();
    }
  });

  it('7. dispatchProtocolVerb enforces canonical targets, CAS pinning, 409 refresh (no retry), taint/door gates, snooze bounds & command verbs', async () => {
    const ac = new AbortController();
    const NOW = 1_700_000_000_000;
    assert.equal(PROTOCOL_VERBS.length, 12);
    assert.equal(isProtocolVerb('flywheel.triage'), true);
    assert.equal(isProtocolVerb('brief.snooze'), false);
    assert.equal(isCanonicalTargetRef('task-1'), true);
    assert.equal(isCanonicalTargetRef('view_overlay:v1:abc'), false);
    assert.equal(isCanonicalTargetRef('node:view_overlay:v1:abc'), false);
    assert.equal(isCanonicalTargetRef('state:human:alice:swarm.brief.default'), false);

    const commits: TransportCommitRequest[] = [];
    const reads: string[] = [];
    let nextCommit: TransportCommitResult | 'throw409' = { ok: true, headSeq: 10 };
    const refreshed: NodeRecord = { id: 'task-1', owner: 'human:alice', tags: ['task'], body: { title: 'Fresh' }, version: 5, updated_at: NOW };
    const tx = {
      async commit(req: TransportCommitRequest): Promise<TransportCommitResult> {
        commits.push(req);
        if (nextCommit === 'throw409') throw Object.assign(new Error('stale'), { status: 409, code: 'E_PRECONDITION_FAILED' });
        return nextCommit;
      },
      async read(_s: string, q: { readonly kind: 'node'; readonly id: string }) {
        reads.push(q.id);
        return { kind: 'node' as const, node: refreshed, asOfSeq: 10 };
      },
    };

    // Local fail-closed rejections (0 commits).
    for (const bad of ['view_overlay:v1:abc', 'node:view_overlay:v1:abc', 'state:human:alice:swarm.brief.default', '']) {
      const r = await dispatchProtocolVerb(tx, { storeId: 's1', verb: 'task.snooze', target_ref: bad, expected_rev: 1, door: 'two_way', params: { snoozed_until_ms: null } }, ac.signal);
      assert.equal(r.ok, false);
      if (!r.ok) assert.equal(r.code, 'E_INVALID_TARGET');
    }
    for (const badRev of [0, -1, 1.5, Number.NaN]) {
      const r = await dispatchProtocolVerb(tx, { storeId: 's1', verb: 'task.snooze', target_ref: 'task-1', expected_rev: badRev, door: 'two_way', params: { snoozed_until_ms: null } }, ac.signal);
      assert.equal(r.ok, false);
      if (!r.ok) assert.equal(r.code, 'E_INVALID_REV');
    }
    const rTaint = await dispatchProtocolVerb(tx, { storeId: 's1', verb: 'task.snooze', target_ref: 'task-1', expected_rev: 3, door: 'two_way', tainted: true, params: { snoozed_until_ms: null } }, ac.signal);
    assert.equal(rTaint.ok, false);
    if (!rTaint.ok) { assert.equal(rTaint.status, 403); assert.equal(rTaint.code, 'E_TAINT_BLOCKED'); }

    const rDoor = await dispatchProtocolVerb(tx, { storeId: 's1', verb: 'cos.control', target_ref: 'cos:draft:a:1', expected_rev: 2, door: 'two_way', params: { action: 'approve_draft' } }, ac.signal);
    assert.equal(rDoor.ok, false);
    if (!rDoor.ok) assert.equal(rDoor.code, 'E_DOOR_MISMATCH');

    const rUnconf = await dispatchProtocolVerb(tx, { storeId: 's1', verb: 'cos.control', target_ref: 'cos:draft:a:1', expected_rev: 2, door: 'one_way', params: { action: 'approve_draft' } }, ac.signal);
    assert.equal(rUnconf.ok, false);
    if (!rUnconf.ok) { assert.equal(rUnconf.status, 403); assert.equal(rUnconf.code, 'E_CONFIRM_REQUIRED'); }

    // Snooze horizon & paired dismissed_at_ms/dismissed_rev checks.
    const rFar = await dispatchProtocolVerb(tx, { storeId: 's1', verb: 'decision.snooze', target_ref: 'inb-1', expected_rev: 2, door: 'two_way', nowMs: NOW, params: { snoozed_until_ms: NOW + MAX_SNOOZE_HORIZON_MS + 1 } }, ac.signal);
    assert.equal(rFar.ok, false);
    const rUnpaired = await dispatchProtocolVerb(tx, { storeId: 's1', verb: 'task.snooze', target_ref: 'task-1', expected_rev: 2, door: 'two_way', nowMs: NOW, params: { dismissed_at_ms: NOW } }, ac.signal);
    assert.equal(rUnpaired.ok, false);
    const rDecDis = await dispatchProtocolVerb(tx, { storeId: 's1', verb: 'decision.snooze', target_ref: 'inb-1', expected_rev: 2, door: 'two_way', nowMs: NOW, params: { dismissed_at_ms: NOW, dismissed_rev: 3 } }, ac.signal);
    assert.equal(rDecDis.ok, false);
    assert.equal(commits.length, 0);

    // Valid task.snooze + dismiss pins NodeVersion to expected_rev.
    const rOk = await dispatchProtocolVerb(tx, { storeId: 's1', verb: 'task.snooze', target_ref: 'node:task-1', expected_rev: 3, door: 'two_way', nowMs: NOW, clientOpId: 'op-snz-1', params: { dismissed_at_ms: NOW, dismissed_rev: 4 } }, ac.signal);
    assert.equal(rOk.ok, true);
    assert.deepEqual(commits[0]!.preconditions, [{ NodeVersion: { id: 'task-1', expected: 3 } }]);
    assert.deepEqual(commits[0]!.ops, [{ PatchNode: { id: 'task-1', patch: { dismissed_at_ms: NOW, dismissed_rev: 4 } } }]);

    // Command verb pins both target NodeVersion and cmd:<id> expected: 0.
    const rCmd = await dispatchProtocolVerb(tx, { storeId: 's1', verb: 'flywheel.triage', target_ref: 'flywheel_binding:b1', expected_rev: 7, door: 'two_way', clientOpId: 'op-fw-t1', assignee: 'agent:flywheel', params: { binding_id: 'flywheel_binding:b1', action: 'reject' } }, ac.signal);
    assert.equal(rCmd.ok, true);
    assert.deepEqual(commits[1]!.preconditions, [
      { NodeVersion: { id: 'flywheel_binding:b1', expected: 7 } },
      { NodeVersion: { id: 'cmd:op-fw-t1', expected: 0 } },
    ]);

    // 409 (returned and thrown) refreshes canonical node once without retrying.
    nextCommit = { ok: false, kind: 'precondition', code: 'E_PRECONDITION_FAILED', message: 'conflict', sent: true };
    const r409a = await dispatchProtocolVerb(tx, { storeId: 's1', verb: 'task.snooze', target_ref: 'task-1', expected_rev: 3, door: 'two_way', params: { snoozed_until_ms: null } }, ac.signal);
    assert.equal(r409a.ok, false);
    if (!r409a.ok) { assert.equal(r409a.status, 409); assert.equal(r409a.refreshedNode?.version, 5); }
    assert.equal(commits.length, 3);
    assert.equal(reads.length, 1);

    nextCommit = 'throw409';
    const r409b = await dispatchProtocolVerb(tx, { storeId: 's1', verb: 'task.snooze', target_ref: 'task-1', expected_rev: 3, door: 'two_way', params: { snoozed_until_ms: null } }, ac.signal);
    assert.equal(r409b.ok, false);
    if (!r409b.ok) { assert.equal(r409b.status, 409); assert.equal(r409b.refreshedNode?.version, 5); }
    assert.equal(commits.length, 4);
    assert.equal(reads.length, 2);
  });
});
