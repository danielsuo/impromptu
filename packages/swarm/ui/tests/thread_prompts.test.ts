// Behavioral unit tests for inline Chat Thread permission prompts, live countdown/elapsed
// timers, 90s turn-stall banner + Cancel/Retry RPCs, Direct-Store CAS, and CSS hygiene.

import assert from 'node:assert/strict';
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const SWARM_UI_ROOT = resolve(HERE, '..');
const REPO_ROOT = resolve(SWARM_UI_ROOT, '../../..');
const UI_ROOT = resolve(REPO_ROOT, 'clients', 'web');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme' || specifier === '@imp/theme/index.js') {
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/theme/')) {
      const sub = specifier.slice('@imp/theme/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'theme', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'core', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'components', `${sub}.ts`)).href, context);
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

if (typeof globalThis.HTMLElement === 'undefined') {
  Object.assign(globalThis, { HTMLElement: class {} });
}

import type { ImpClient } from '../../../../clients/web/core/host/client.ts';
import type { JsonObject, NodeRecord } from '../../../../clients/web/core/state.ts';
import type { ThreadActivitySnapshot } from '../thread_prompts.ts';

const tp = await import('../thread_prompts.ts');
const directMod = await import('../swarm_direct.ts');

const NOW = 1_798_680_000_000;

function mkNode(
  id: string,
  tags: readonly string[],
  body: Record<string, unknown>,
  opts: { owner?: string; version?: number; updated_at?: number; deleted?: boolean } = {},
): NodeRecord {
  return {
    id,
    owner: opts.owner ?? 'agent:agents',
    tags: [...tags],
    body: body as JsonObject,
    version: opts.version ?? 1,
    updated_at: opts.updated_at ?? NOW - 5_000,
    ...(opts.deleted ? { deleted: true } : {}),
  } as NodeRecord;
}

function mkAcpPerm(
  id: string,
  overrides: Record<string, unknown> = {},
  opts: {
    withSessionOpt?: 'always_allow' | 'allow_session' | false;
    tags?: readonly string[];
    owner?: string;
    version?: number;
    command?: unknown;
  } = {},
): NodeRecord {
  const options: Array<Record<string, unknown>> = [
    { id: 'allow_once', label: 'Allow once', summary: 'Approve this single call.', door: 'one_way' },
  ];
  if (opts.withSessionOpt) {
    options.push({
      id: opts.withSessionOpt,
      label: opts.withSessionOpt === 'always_allow' ? 'Always allow' : 'Allow session',
      summary: 'Approve for the rest of this session.',
      door: 'two_way',
    });
  }
  options.push({ id: 'deny', label: 'Deny', summary: 'Reject this tool call.', door: 'two_way' });
  return mkNode(
    id,
    opts.tags ?? ['inbox', 'decision:v1', 'inbox_kind:decision_request', 'status:pending', 'attention:decision'],
    {
      inbox_kind: 'decision_request',
      blocked_kind: 'tool_access_request',
      status: 'pending',
      decision_status: 'open',
      title: 'Run shell command',
      prompt: 'Run shell command',
      context: "Agent 'lead' (acp) requested permission to run 'run_shell_command'.",
      principal: 'agent:agents',
      requested_by: 'agent:agents',
      agent_id: 'lead',
      runtime_id: 'acp',
      origin: 'agent:acp',
      session_id: 'sess-lead-1',
      turn_id: 'turn-1',
      created_at_ms: NOW - 5_000,
      timeout_ms: 60_000,
      payload: {
        kind: 'permission',
        tool_name: 'run_shell_command',
        door: opts.withSessionOpt ? 'two_way' : 'one_way',
        input_preview: opts.command !== undefined ? opts.command : { command: 'which imp gcloud' },
      },
      decision_packet: {
        headline: 'Run shell command',
        context: "Agent 'lead' (acp) requested permission to run 'run_shell_command'.",
        options,
      },
      ...overrides,
    },
    { owner: opts.owner ?? 'agent:agents', version: opts.version ?? 2, updated_at: NOW - 5_000 },
  );
}

function mkLeadActor(meta: Record<string, unknown>, id = 'agent:lead'): NodeRecord {
  return mkNode(id, ['actor', 'agent', 'standing'], {
    principal: id,
    handle: id.replace(/^agent:/, ''),
    status: 'running',
    meta,
  }, { owner: id });
}

function mkActivity(rootId: string, overrides: Partial<ThreadActivitySnapshot> = {}): ThreadActivitySnapshot {
  return {
    rootId,
    activity: { phase: 'thinking', agents: ['lead'] },
    turns: [{
      actorId: 'agent:lead',
      handle: 'lead',
      phase: 'thinking',
      isReviewer: false,
      startedMs: NOW - 10_000,
      turnStartedMs: NOW - 10_000,
      activeTool: null,
      taskId: null,
      exclusiveThread: true,
    }],
    waiting: undefined,
    waitingByMessage: new Map(),
    optimistic: [],
    ...overrides,
  };
}

describe('thread_prompts: inline permission matching, timers, RPCs, and 90s stall banner', () => {
  it('matches thread-linked prompts and standing @lead fallback while excluding Flywheel, CoS, other-task, other-thread, and non-lead noise', () => {
    const messagesById = new Map([
      ['th-1', { id: 'th-1', rootId: 'th-1', replyTo: null }],
      ['rep-1', { id: 'rep-1', rootId: 'th-1', replyTo: 'th-1' }],
      ['th-2', { id: 'th-2', rootId: 'th-2', replyTo: null }],
    ]);
    const tasks = [
      mkNode('task-fw', ['task', 'flywheel'], { title: 'FW', source: 'flywheel', thread_id: 'th-1' }),
      mkNode('task-other-th', ['task'], { title: 'Other', origin_thread_id: 'th-2' }),
      mkNode('task-here', ['task'], { title: 'Here', origin_thread_id: 'th-1' }),
    ];
    const nodes: NodeRecord[] = [
      // Included: explicit thread_id (even from non-lead worker, with task in same thread).
      mkAcpPerm('p-thread', { thread_id: 'th-1', agent_id: 'worker1', task_id: 'task-here', created_at_ms: NOW - 9_000 }),
      // Included: metadata.thread_id and origin_message_id inside th-1.
      mkAcpPerm('p-meta-th', { agent_id: 'worker2', metadata: { thread_id: 'th-1', agent_id: 'worker2' }, created_at_ms: NOW - 8_000 }),
      mkAcpPerm('p-origin-msg', { origin_message_id: 'rep-1', created_at_ms: NOW - 7_000 }),
      // Included: unbound standing lead & lead-<provider> while lead is active in th-1.
      mkAcpPerm('p-lead-unbound', { created_at_ms: NOW - 6_000 }, { withSessionOpt: 'always_allow' }),
      mkAcpPerm('p-lead-provider', { agent_id: 'lead-acp', session_id: 'sess-lead-1', created_at_ms: NOW - 5_000 }),
      // Included: standalone AoD tool_access_request for standing lead.
      mkNode('p-aod', ['inbox', 'status:pending', 'inbox_kind:tool_access_request'], {
        inbox_kind: 'tool_access_request',
        status: 'pending',
        principal: 'agent:lead',
        tool: 'shell',
        command: 'gcloud config list',
        choices: ['allow_once', 'allow_session', 'amend', 'deny'],
        created_at_ms: NOW - 4_000,
      }, { owner: 'agent:lead', version: 3 }),
      // Included: thread-linked plain decision_request with options.
      mkNode('p-plain-th', ['inbox', 'decision:v1', 'inbox_kind:decision_request', 'status:pending'], {
        inbox_kind: 'decision_request',
        status: 'pending',
        decision_status: 'open',
        thread_id: 'th-1',
        agent_id: 'lead',
        origin: 'agent:acp',
        created_at_ms: NOW - 3_000,
        decision_packet: {
          headline: 'Pick a region',
          context: 'Where should the server live?',
          options: [{ id: 'us-west1', label: 'us-west1', door: 'two_way' }, { id: 'us-central1', label: 'us-central1', door: 'two_way' }],
        },
      }),
      // Excluded: unbound plain decision_request.
      mkNode('x-plain-unbound', ['inbox', 'decision:v1', 'inbox_kind:decision_request', 'status:pending'], {
        inbox_kind: 'decision_request', status: 'pending', decision_status: 'open', agent_id: 'lead',
        decision_packet: { headline: 'Unbound', context: 'c', options: [{ id: 'a', label: 'A', door: 'two_way' }] },
      }),
      // Excluded: other thread, other task (unbound), task pointing to other thread, Flywheel task.
      mkAcpPerm('x-other-th', { thread_id: 'th-2' }),
      mkAcpPerm('x-other-msg', { origin_message_id: 'th-2' }),
      mkAcpPerm('x-unbound-task', { task_id: 'task-999' }),
      mkAcpPerm('x-task-other-th', { thread_id: 'th-1', task_id: 'task-other-th' }),
      mkAcpPerm('x-task-fw', { thread_id: 'th-1', task_id: 'task-fw' }),
      // Excluded: Flywheel, CoS, system, synthetic, automated, external, imp:: channel.
      mkAcpPerm('x-fw-actor', { agent_id: 'lead-flywheel' }),
      mkAcpPerm('x-fw-src', { thread_id: 'th-1', source: 'flywheel' }),
      mkAcpPerm('x-fw-binding', { thread_id: 'th-1', binding_id: 'flywheel_binding:1' }),
      mkAcpPerm('inbox_decision_fw_1', { thread_id: 'th-1' }),
      mkAcpPerm('x-cos-actor', { agent_id: 'lead-cos' }),
      mkAcpPerm('x-cos-draft', { thread_id: 'th-1', draft_id: 'cos:draft:1' }),
      mkAcpPerm('x-cos-loop', { thread_id: 'th-1', loop_run_id: 'loop-1' }),
      mkAcpPerm('x-system', { thread_id: 'th-1', agent_id: 'system' }),
      mkAcpPerm('x-synth', { thread_id: 'th-1', synthetic: true }),
      mkAcpPerm('x-auto', { thread_id: 'th-1', automated: true }),
      mkAcpPerm('x-ext', { thread_id: 'th-1', external: true }),
      mkAcpPerm('x-imp-ch', { channel: 'imp::ops' }),
      // Excluded: unbound non-lead worker (even with matching channel) & human:lead & other channel.
      mkAcpPerm('x-worker-unbound', { agent_id: 'worker7', channel: 'main' }),
      mkAcpPerm('x-human-lead', { agent_id: 'human:lead' }),
      mkAcpPerm('x-other-ch', { channel: 'random' }),
      // Excluded: quorum/command policy, resolved/answered/terminal-tag, truncated, deleted, resolvedVersions.
      mkAcpPerm('x-quorum', { thread_id: 'th-1', required_approvals: 2 }),
      mkAcpPerm('x-cmd-id', { thread_id: 'th-1', command_id: 'cmd:1' }),
      mkAcpPerm('x-answered', { thread_id: 'th-1', decision_status: 'answered' }),
      mkAcpPerm('x-term-tag', { thread_id: 'th-1' }, { tags: ['inbox', 'status:pending', 'status:resolved'] }),
      mkAcpPerm('x-trunc', { thread_id: 'th-1', body_truncated: true }),
      mkAcpPerm('x-already-res', { thread_id: 'th-1' }, { version: 2 }),
      mkNode('x-deleted', ['inbox', 'status:pending'], { inbox_kind: 'tool_access_request', thread_id: 'th-1' }, { deleted: true }),
    ];

    const matched = tp.matchThreadPermissionPrompts({
      nodes,
      rootId: 'th-1',
      threadChannel: 'main',
      messagesById,
      tasks,
      actors: [mkLeadActor({ active_turn: true, active_thread: 'th-1', session_id: 'sess-lead-1' })],
      activity: mkActivity('th-1'),
      resolvedVersions: new Map([['x-already-res', 2]]),
    });
    assert.deepEqual(
      matched.map((m) => m.id),
      ['p-thread', 'p-meta-th', 'p-origin-msg', 'p-lead-unbound', 'p-lead-provider', 'p-aod', 'p-plain-th'],
    );

    // When @lead is idle (not active/waiting in th-1), unbound standing prompts disappear while thread-linked stay.
    const idleMatched = tp.matchThreadPermissionPrompts({
      nodes,
      rootId: 'th-1',
      threadChannel: 'main',
      messagesById,
      tasks,
      actors: [mkLeadActor({ active_turn: false, active_thread: 'th-1', session_id: 'sess-lead-1' })],
      activity: null,
      resolvedVersions: new Map([['x-already-res', 2]]),
    });
    assert.deepEqual(idleMatched.map((m) => m.id), ['p-thread', 'p-meta-th', 'p-origin-msg', 'p-plain-th']);

    // When @lead is active on a DIFFERENT thread, unbound standing prompt with that session is excluded.
    const otherThMatched = tp.matchThreadPermissionPrompts({
      nodes: [mkAcpPerm('p-lead-unbound')],
      rootId: 'th-1',
      threadChannel: 'main',
      actors: [mkLeadActor({ active_turn: true, active_thread: 'th-2', session_id: 'sess-lead-1' })],
      activity: mkActivity('th-1', { activity: undefined, turns: [], waiting: { agent: 'lead', ahead: 1, offline: false, sinceMs: NOW - 1000 } }),
    });
    assert.deepEqual(otherThMatched, []);

    // When @lead is only waiting (queued wake) in th-1 and not active elsewhere, unbound prompt matches.
    const waitingMatched = tp.matchThreadPermissionPrompts({
      nodes: [mkAcpPerm('p-lead-unbound')],
      rootId: 'th-1',
      threadChannel: 'main',
      activity: mkActivity('th-1', { activity: undefined, turns: [], waiting: { agent: 'lead', ahead: 0, offline: false, sinceMs: NOW - 1000 } }),
    });
    assert.deepEqual(waitingMatched.map((m) => m.id), ['p-lead-unbound']);

    // Even if activity projection expired (heartbeat > 120s), actor meta active_turn on th-1 still matches.
    const metaMatched = tp.matchThreadPermissionPrompts({
      nodes: [mkAcpPerm('p-lead-unbound')],
      rootId: 'th-1',
      actors: [mkLeadActor({ active_turn: true, active_thread: 'th-1', session_id: 'sess-lead-1' })],
      activity: null,
    });
    assert.deepEqual(metaMatched.map((m) => m.id), ['p-lead-unbound']);
  });

  it('preserves option ID fidelity (always_allow vs allow_session vs omitted) and extracts/escapes commands safely', () => {
    const [oneWay, acpSess, aodNoSess, argvCmd, spoofy] = tp.matchThreadPermissionPrompts({
      rootId: 'th-1',
      nodes: [
        mkAcpPerm('p1', { thread_id: 'th-1', created_at_ms: NOW - 5000 }, { withSessionOpt: false }),
        mkAcpPerm('p2', { thread_id: 'th-1', created_at_ms: NOW - 4000 }, { withSessionOpt: 'always_allow' }),
        mkNode('p3', ['inbox', 'status:pending', 'inbox_kind:tool_access_request'], {
          inbox_kind: 'tool_access_request', status: 'pending', thread_id: 'th-1', principal: 'agent:lead',
          command: 'ls -la', choices: ['allow_once', 'deny'], created_at_ms: NOW - 3000,
        }, { owner: 'agent:lead', version: 4 }),
        mkAcpPerm('p4', { thread_id: 'th-1', created_at_ms: NOW - 2000 }, { command: { command: ['bash', '-c', 'which imp gcloud'] } }),
        mkAcpPerm('p5', { thread_id: 'th-1', created_at_ms: NOW - 1000 }, { command: { CommandLine: 'echo <img src=x>\u202eok' } }),
      ],
    });
    assert.deepEqual(oneWay!.actions.map((a) => [a.label, a.optionId]), [['Allow', 'allow_once'], ['Deny', 'deny']]);
    assert.equal(oneWay!.heading, 'lead · shell');
    assert.equal(oneWay!.command, 'which imp gcloud');
    assert.deepEqual(acpSess!.actions.map((a) => [a.label, a.optionId]), [
      ['Allow', 'allow_once'],
      ['Allow session', 'always_allow'],
      ['Deny', 'deny'],
    ]);
    assert.deepEqual(acpSess!.actions[1]!.body, { action: 'decide', option_id: 'always_allow', expected_version: 2 });
    assert.deepEqual(aodNoSess!.actions.map((a) => [a.label, a.optionId]), [['Allow', 'allow_once'], ['Deny', 'deny']]);
    assert.deepEqual(aodNoSess!.actions[0]!.body, { decision: 'allow_once', expected_version: 4 });
    assert.equal(argvCmd!.command, 'bash -c which imp gcloud');
    assert.equal(spoofy!.command.includes('\u202e'), false, 'bidi override must be escaped by escapeApprovalText');
    assert.ok(spoofy!.command.includes('<img src=x>'), 'literal markup stays plain text for textContent rendering');
  });

  it('parses deadline_ms, expires_at (s/ms/ISO), timeout_at, and created_at_ms+timeout_ms with countdown/elapsed formatting', () => {
    const cases = tp.matchThreadPermissionPrompts({
      rootId: 'th-1',
      nodes: [
        mkAcpPerm('d1', { thread_id: 'th-1', created_at_ms: NOW - 6000, deadline_ms: NOW + 45_000 }),
        mkAcpPerm('d2', { thread_id: 'th-1', created_at_ms: NOW - 5000, expires_at: Math.floor((NOW + 12_000) / 1000) }),
        mkAcpPerm('d3', { thread_id: 'th-1', created_at_ms: NOW - 4000, timeout_at: new Date(NOW + 90_000).toISOString() }),
        mkAcpPerm('d4', { thread_id: 'th-1', created_at_ms: NOW - 3000, timeout_ms: 60_000 }),
        mkAcpPerm('d5', { thread_id: 'th-1', created_at_ms: NOW - 2000, expires_at: NOW - 100 }),
        mkAcpPerm('d6', { thread_id: 'th-1', created_at_ms: NOW - 1000, timeout_ms: null }),
      ],
    });
    assert.deepEqual(tp.formatPromptTimer(cases[0]!, NOW), { text: '45s left', mode: 'countdown', tone: 'warn' });
    assert.deepEqual(tp.formatPromptTimer(cases[1]!, NOW), { text: '12s left', mode: 'countdown', tone: 'danger' });
    assert.deepEqual(tp.formatPromptTimer(cases[2]!, NOW), { text: '1m 30s left', mode: 'countdown', tone: 'warn' });
    assert.deepEqual(tp.formatPromptTimer(cases[3]!, NOW), { text: '57s left', mode: 'countdown', tone: 'warn' });
    assert.deepEqual(tp.formatPromptTimer(cases[4]!, NOW), { text: 'Expiring…', mode: 'expired', tone: 'danger' });
    assert.deepEqual(tp.formatPromptTimer(cases[5]!, NOW + 74_000), { text: 'Waiting 1m 15s', mode: 'elapsed', tone: 'warn' });
    assert.deepEqual(tp.formatPromptTimer({ deadlineMs: null, createdMs: null }, NOW), { text: 'Waiting for you', mode: 'waiting', tone: 'warn' });
  });

  it('dispatches exact POST /api/inbox/{id}/respond RPCs in HTTP and Direct-Store modes (decision:v1 + standalone tool_access_request)', async () => {
    const [acp] = tp.matchThreadPermissionPrompts({
      rootId: 'th-1',
      nodes: [mkAcpPerm('inb-acp-1', { thread_id: 'th-1' }, { withSessionOpt: 'always_allow', version: 5 })],
    });
    const httpCalls: Array<{ url: string; body: Record<string, unknown> }> = [];
    const res = await tp.respondThreadPrompt({
      prompt: acp!,
      action: acp!.actions[1]!,
      storeId: 'team-a',
      nowMs: NOW,
      fetchFn: (async (url: string, init?: RequestInit) => {
        httpCalls.push({ url, body: JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown> });
        return new Response(JSON.stringify({ ok: true }), { status: 200 });
      }) as typeof fetch,
    });
    assert.deepEqual(res, { ok: true, status: 200 });
    assert.equal(httpCalls[0]!.url, '/api/inbox/inb-acp-1/respond?store_id=team-a');
    assert.equal(httpCalls[0]!.body['action'], 'decide');
    assert.equal(httpCalls[0]!.body['option_id'], 'always_allow');
    assert.equal(httpCalls[0]!.body['expected_version'], 5);
    assert.ok(typeof httpCalls[0]!.body['client_op_id'] === 'string' && httpCalls[0]!.body['client_op_id'].length > 0);

    // Direct-Store end-to-end for canonical decision:v1 and standalone tool_access_request (incl. CAS & quorum rejection).
    const store = new Map<string, Record<string, unknown>>([
      ['inb-acp-1', { ...mkAcpPerm('inb-acp-1', { thread_id: 'th-1' }, { withSessionOpt: 'always_allow', version: 5 }) }],
      ['inb-aod-1', {
        id: 'inb-aod-1', owner: 'agent:lead', version: 2, updated_at: NOW,
        tags: ['inbox', 'status:pending', 'inbox_kind:tool_access_request'],
        body: { inbox_kind: 'tool_access_request', status: 'pending', choices: ['allow_once', 'deny'], command: 'ls' },
      }],
      ['inb-aod-q', {
        id: 'inb-aod-q', owner: 'agent:lead', version: 1, updated_at: NOW,
        tags: ['inbox', 'status:pending', 'inbox_kind:tool_access_request'],
        body: { inbox_kind: 'tool_access_request', status: 'pending', required_approvals: 2, command: 'rm -rf /' },
      }],
    ]);
    const commits: Array<Record<string, unknown>> = [];
    const dsClient = {
      baseUrl: 'https://store.example/stores/default',
      directStore: { mode: 'direct', storeId: 'default', storeBaseUrl: 'https://store.example/stores/default', principal: 'human:alice' },
      fetch: async (url: string, init?: RequestInit) => {
        const body = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
        if (url.endsWith('/api/v1/read')) {
          const read = (body['read'] ?? body) as Record<string, unknown>;
          const nid = (read['Node'] as Record<string, unknown> | undefined)?.['id'] as string | undefined;
          const hit = nid ? store.get(nid) ?? null : null;
          return new Response(JSON.stringify({ result: { Node: hit } }), { status: 200 });
        }
        if (url.endsWith('/api/v1/commit')) {
          commits.push(body);
          return new Response(JSON.stringify({ ok: true, head_seq: 42 + commits.length }), { status: 200 });
        }
        return new Response('{}', { status: 404 });
      },
    } as unknown as ImpClient;

    const dsAcp = await tp.respondThreadPrompt({ prompt: acp!, action: acp!.actions[0]!, client: dsClient, nowMs: NOW });
    assert.deepEqual(dsAcp, { ok: true, status: 200 });
    const putBody = ((commits[0]!['ops'] as Array<Record<string, unknown>>)[0]!['PutNode'] as Record<string, unknown>)['body'] as Record<string, unknown>;
    assert.equal(putBody['decision_status'], 'answered');
    assert.equal(putBody['chosen_option_id'], 'allow_once');
    assert.equal(putBody['status'], 'responded');

    // Unoffered allow_session, quorum, and stale version fail closed on standalone tool_access_request.
    const badChoice = await directMod.swarmDirectFetch(dsClient, '/api/inbox/inb-aod-1/respond', {
      method: 'POST', body: JSON.stringify({ decision: 'allow_session' }),
    });
    assert.equal(badChoice?.status, 400);
    const badQuorum = await directMod.swarmDirectFetch(dsClient, '/api/inbox/inb-aod-q/respond', {
      method: 'POST', body: JSON.stringify({ decision: 'allow_once' }),
    });
    assert.equal(badQuorum?.status, 400);
    const badVer = await directMod.swarmDirectFetch(dsClient, '/api/inbox/inb-aod-1/respond', {
      method: 'POST', body: JSON.stringify({ decision: 'allow_once', expected_version: 1 }),
    });
    assert.equal(badVer?.status, 409);

    const okAod = await directMod.swarmDirectFetch(dsClient, '/api/inbox/inb-aod-1/respond', {
      method: 'POST', body: JSON.stringify({ decision: 'deny', expected_version: 2, client_op_id: 'op-aod-1' }),
    });
    assert.equal(okAod?.status, 200);
    assert.deepEqual(commits[1]!['preconditions'], [{ NodeVersion: { id: 'inb-aod-1', expected: 2 } }]);
    const patch = ((commits[1]!['ops'] as Array<Record<string, unknown>>)[0]!['PatchNode'] as Record<string, unknown>)['patch'] as Record<string, unknown>;
    assert.equal(patch['status'], 'resolved');
    assert.equal(patch['decision'], 'deny');

    // Stale body.status='pending' with a terminal status:resolved tag reports alreadyTerminal=true (409).
    store.set('inb-aod-term', {
      id: 'inb-aod-term',
      tags: ['inbox', 'inbox_kind:tool_access_request', 'status:pending', 'status:resolved'],
      owner: 'agent:lead',
      version: 3,
      updated_at: NOW,
      deleted: false,
      body: { inbox_kind: 'tool_access_request', status: 'pending', choices: ['allow_once', 'deny'] },
    });
    const termRes = await tp.respondThreadPrompt({
      prompt: { id: 'inb-aod-term' },
      action: { body: { decision: 'allow_once', expected_version: 3 } },
      client: dsClient,
      nowMs: NOW,
    });
    assert.deepEqual(termRes, {
      ok: false,
      status: 409,
      alreadyTerminal: true,
      error: "Approval 'inb-aod-term' is already resolved",
    });
  });

  it('detects 90s no-progress stall, resets on trace/reply progress, suppresses behind permission card, and honors explicit stall signals', () => {
    const started = NOW - 90_000;
    const act = mkActivity('th-1', {
      turns: [{
        actorId: 'agent:lead', handle: 'lead', phase: 'thinking', isReviewer: false,
        startedMs: started, turnStartedMs: started, activeTool: null, taskId: null, exclusiveThread: true,
      }],
    });
    const actor = mkLeadActor({ active_turn: true, active_thread: 'th-1', session_id: 'sess-9', active_turn_id: 't-9' });

    // 89s -> not stalled yet, schedules exact nextCheckMs.
    const before = tp.resolveThreadTurnStall({ rootId: 'th-1', nowMs: started + 89_000, activity: act, actors: [actor] });
    assert.equal(before.stall, null);
    assert.equal(before.nextCheckMs, started + 90_000);

    // 90s -> stalled with exact copy and session_id/turn_id from actor meta.
    const at90 = tp.resolveThreadTurnStall({ rootId: 'th-1', nowMs: NOW, activity: act, actors: [actor] });
    assert.ok(at90.stall);
    assert.equal(at90.stall.sessionId, 'sess-9');
    assert.equal(at90.stall.turnId, 't-9');
    assert.equal(tp.formatStallMessage(at90.stall), 'lead has been quiet for 90s — still waiting or stuck');

    // Fresh trace progress resets the 90s clock.
    const withTrace = tp.resolveThreadTurnStall({
      rootId: 'th-1', nowMs: NOW, activity: act, actors: [actor],
      getTraceUpdatedAt: () => ({ updatedAt: NOW - 20_000, done: false }),
    });
    assert.equal(withTrace.stall, null);
    assert.equal(withTrace.nextCheckMs, NOW + 70_000);

    // Pending permission card for the same agent suppresses implicit stall, unless explicit stall event fires.
    const prompts = tp.matchThreadPermissionPrompts({ rootId: 'th-1', nodes: [mkAcpPerm('p1', { thread_id: 'th-1' })] });
    const suppressed = tp.resolveThreadTurnStall({ rootId: 'th-1', nowMs: NOW, activity: act, actors: [actor], pendingPrompts: prompts });
    assert.equal(suppressed.stall, null);

    const parsed = tp.parseTurnStallEvent({ thread_id: 'th-1', agent_id: 'lead', session_id: 'sess-9', quiet_ms: 95_000 }, NOW);
    assert.ok(parsed && !parsed.clear);
    const explicit = tp.resolveThreadTurnStall({
      rootId: 'th-1', nowMs: NOW, activity: act, actors: [actor], pendingPrompts: prompts, stallSignal: parsed.signal,
    });
    assert.equal(explicit.stall?.explicit, true);

    // Explicit actor-meta stall flag works even when activity projection is empty (heartbeat lagged).
    const metaStall = tp.resolveThreadTurnStall({
      rootId: 'th-1', nowMs: NOW, activity: null,
      actors: [mkLeadActor({ active_turn: true, active_thread: 'th-1', active_turn_stalled: true, active_turn_started_ms: NOW - 130_000, session_id: 'sess-9' })],
    });
    assert.equal(metaStall.stall?.explicit, true);
    assert.equal(tp.formatStallMessage(metaStall.stall!), 'lead has been quiet for 2m 10s — still waiting or stuck');
  });

  it('dispatches session.turn_cancel in Direct-Store mode (strict SessionTurnCancelParams) and stop/resume/reply fallback in HTTP mode', async () => {
    const commits: Array<Record<string, unknown>> = [];
    let cmdOutcome: 'succeeded' | 'failed' | 'pending' = 'succeeded';
    const dsClient = {
      baseUrl: 'https://store.example/stores/default',
      directStore: { mode: 'direct', storeId: 'default', storeBaseUrl: 'https://store.example/stores/default', principal: 'human:alice' },
      fetch: async (url: string, init?: RequestInit) => {
        const body = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
        if (url.endsWith('/api/v1/query')) {
          return new Response(JSON.stringify({
            result: {
              items: [
                { id: 'sess-other', tags: ['agent_session'], owner: 'agent:lead', version: 1, updated_at: NOW, body: { session_id: 'sess-other', agent_id: 'lead', status: 'running', thread_id: 'th-other' } },
                { id: 'sess-alias', tags: ['agent_session'], owner: 'agent:lead', version: 1, updated_at: NOW, body: { session_id: 'sess-alias', agent_id: 'lead-ops', principal: 'agent:lead-ops', status: 'running' } },
                { id: 'sess-stand', tags: ['agent_session'], owner: 'agent:lead', version: 1, updated_at: NOW - 10, body: { session_id: 'sess-stand', agent_id: 'lead-acp', principal: 'agent:lead', status: 'waiting_interaction' } },
              ],
              exhausted: true,
            },
          }), { status: 200 });
        }
        if (url.endsWith('/api/v1/commit')) {
          commits.push(body);
          return new Response(JSON.stringify({ ok: true, head_seq: 99 }), { status: 200 });
        }
        if (url.endsWith('/api/v1/read')) {
          const read = body['read'] as Record<string, unknown>;
          const cid = String((read['Node'] as Record<string, unknown>)['id']);
          const node = cmdOutcome === 'pending'
            ? { id: cid, tags: ['agent_command', 'status:pending'], owner: 'human:alice', version: 1, updated_at: NOW, body: { status: 'pending' } }
            : cmdOutcome === 'failed'
              ? { id: cid, tags: ['agent_command', 'status:failed'], owner: 'human:alice', version: 2, updated_at: NOW, body: { status: 'failed', error: { code: 'E_HANDLER_FAILED', message: "agent_session 'sess-stand' is not open" } } }
              : { id: cid, tags: ['agent_command', 'status:succeeded'], owner: 'human:alice', version: 2, updated_at: NOW, body: { status: 'succeeded', result: { ok: true } } };
          return new Response(JSON.stringify({ head_seq: 100, result: { Node: node } }), { status: 200 });
        }
        return new Response('{}', { status: 404 });
      },
    } as unknown as ImpClient;

    const cRes = await tp.cancelStalledTurn({
      stall: { actorId: 'agent:lead', handle: 'lead', sessionId: null, turnId: 'turn-7' },
      rootId: 'th-1',
      channel: 'main',
      client: dsClient,
      nowMs: NOW,
    });
    assert.deepEqual(cRes, { ok: true, mode: 'turn_cancel' });
    const ops = commits[0]!['ops'] as Array<Record<string, unknown>>;
    const cmdNode = (ops.find((o) => o['PutNode'])!['PutNode'] as Record<string, unknown>)['body'] as Record<string, unknown>;
    assert.equal(cmdNode['op'], 'session.turn_cancel');
    assert.equal(cmdNode['door'], 'two_way');
    assert.deepEqual(cmdNode['params'], {
      session_id: 'sess-stand',
      reason: 'user_requested',
      turn_id: 'turn-7',
      thread_id: 'th-1',
      channel: 'main',
    });
    const edge = ops.find((o) => o['PutEdge'])!['PutEdge'] as Record<string, unknown>;
    assert.equal(edge['dst'], 'agent:lead');

    // Handler failure and bounded timeout surface as errors instead of claiming cancelled.
    cmdOutcome = 'failed';
    const failCancel = await tp.cancelStalledTurn({
      stall: { actorId: 'agent:lead', handle: 'lead', sessionId: 'sess-stand', turnId: 'turn-7' },
      rootId: 'th-1',
      channel: 'main',
      client: dsClient,
      nowMs: NOW + 1,
    });
    assert.deepEqual(failCancel, { ok: false, error: "agent_session 'sess-stand' is not open" });

    cmdOutcome = 'pending';
    const auxMod = (await import('../dist/swarm_aux.js')) as typeof import('../swarm_aux.ts');
    const timeoutCancel = await auxMod.tryDirectSessionTurnCancel({
      client: dsClient,
      storeId: 'default',
      clientOpId: 'op-cancel-timeout',
      handle: 'lead',
      sessionId: 'sess-stand',
      turnId: 'turn-7',
      rootId: 'th-1',
      channel: 'main',
      signal: new AbortController().signal,
      timeoutMs: 30,
    });
    assert.deepEqual(timeoutCancel, { ok: false, error: 'Timed out waiting for turn cancellation.' });

    // HTTP fallback: Retry cancels via /stop, calls /resume, then posts /api/reply.
    const calls: Array<{ url: string; body: Record<string, unknown> }> = [];
    const rRes = await tp.retryStalledTurn({
      stall: { actorId: 'agent:lead', handle: 'lead', sessionId: null, turnId: null },
      rootId: 'th-1',
      channel: 'main',
      nowMs: NOW,
      fetchFn: (async (url: string, init?: RequestInit) => {
        calls.push({ url, body: JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown> });
        return new Response(JSON.stringify({ ok: true }), { status: 200 });
      }) as typeof fetch,
    });
    assert.deepEqual(rRes, { ok: true });
    assert.deepEqual(calls.map((c) => c.url), [
      '/api/agents/agent%3Alead/stop',
      '/api/agents/agent%3Alead/resume',
      '/api/reply',
    ]);
    assert.equal(calls[2]!.body['thread_id'], 'th-1');
    assert.match(String(calls[2]!.body['body']), /^@lead please retry/);

    // If /stop succeeds and /resume fails, Retry reports cancelledMode so a second click skips re-cancelling.
    const partialRetry = await tp.retryStalledTurn({
      stall: { actorId: 'agent:lead', handle: 'lead', sessionId: null, turnId: null },
      rootId: 'th-1',
      channel: 'main',
      nowMs: NOW + 2,
      fetchFn: (async (url: string) => url.endsWith('/resume')
        ? new Response(JSON.stringify({ error: 'Resume failed' }), { status: 503 })
        : new Response(JSON.stringify({ ok: true }), { status: 200 })) as typeof fetch,
    });
    assert.deepEqual(partialRetry, { ok: false, error: 'Resume failed', cancelledMode: 'stop' });
  });

  it('keeps THREAD_PROMPTS_CSS strictly logical, token-only, layered, and defines the desktop floating-omnibox floor', () => {
    const css = tp.THREAD_PROMPTS_CSS;
    assert.match(css, /^@layer widgets\{/);
    assert.match(css, /max\(var\(--imp-reserve-bottom,0px\),var\(--imp-space-16\)\)/);
    assert.match(css, /:not\(\[data-omnibox-docked\] \*\)/);
    assert.match(css, /padding-block-end:calc\(var\(--_th-gap\) \+ var\(--_th-rb\)\)/);
    assert.match(css, /scroll-padding-block-end:calc\(var\(--_th-sgap\) \+ var\(--_th-rb\)\)/);
    assert.doesNotMatch(css, /!important|#[0-9a-fA-F]{3,8}\b|\b100v[hw]\b/);
    assert.doesNotMatch(css, /\b(?:rgb|rgba|hsl|hsla|oklch|oklab|hwb|lab|lch)\s*\(/i);
    assert.doesNotMatch(css, /(?:^|[;{\s])(?:left|right|margin-(?:left|right)|padding-(?:left|right)|border-(?:left|right)|inset-(?:left|right))\s*:/m);

    const defined = new Set<string>(['--imp-reserve-bottom']);
    const walk = (dir: string): void => {
      for (const ent of readdirSync(dir, { withFileTypes: true })) {
        const p = join(dir, ent.name);
        if (ent.isDirectory()) walk(p);
        else if (ent.name.endsWith('.css')) {
          for (const m of readFileSync(p, 'utf8').matchAll(/(--imp-[a-z0-9-]+)\s*:/g)) defined.add(m[1]!);
        }
      }
    };
    walk(join(UI_ROOT, 'theme'));
    for (const m of css.matchAll(/var\(\s*(--imp-[a-z0-9-]+)/g)) {
      assert.ok(defined.has(m[1]!), `undefined theme token ${m[1]}`);
    }
  });

  it('gates plain one_way & policy_grant decisions with full confirm disclosure, adds confirmed Cancel, keeps up to 6 options, and preserves single-tap tool_access_request', () => {
    const grant = {
      task_id: 'task-901',
      origin_message_id: 'msg-origin-901',
      roots: ['core', 'imp'],
      reason: 'Wire event hook cleanly',
      option_id: 'grant_core',
    };
    const pgNode = mkNode('inb-pg-1', ['inbox', 'decision:v1', 'status:pending', 'attention:decision'], {
      inbox_kind: 'decision_request',
      blocked_kind: 'decision_request',
      status: 'pending',
      decision_status: 'open',
      requested_by: 'agent:lead',
      principal: 'agent:lead',
      target_ref: 'task-901',
      thread_id: 'th-1',
      created_at: NOW - 4_000,
      metadata: { source: 'swarm.reply', message_id: 'rep-pg', policy_grant: grant },
      decision_packet: {
        headline: 'Approve protected-root edit?',
        context: 'Needed for task-901.',
        recommended_option_id: 'grant_core',
        options: [
          { id: 'grant_core', label: 'Approve core & imp', summary: 'Allow edit.', what_happens_next: 'Unblocks worker.', door: 'one_way' },
          { id: 'defer', label: 'Defer', summary: 'Keep scoped outside core.', door: 'two_way' },
        ],
      },
    }, { owner: 'agent:lead', version: 3 });

    const sixOpts = Array.from({ length: 6 }, (_, i) => ({
      id: `opt_${i + 1}`,
      label: `Option ${i + 1}`,
      door: i === 5 ? 'one_way' : 'two_way',
    }));
    const sixNode = mkNode('inb-six', ['inbox', 'decision:v1', 'status:pending', 'attention:decision'], {
      inbox_kind: 'decision_request',
      blocked_kind: 'decision_request',
      status: 'pending',
      decision_status: 'open',
      requested_by: 'agent:lead',
      thread_id: 'th-1',
      created_at: NOW - 3_000,
      metadata: { source: 'swarm.reply', message_id: 'rep-six' },
      decision_packet: { headline: 'Pick one of six', context: 'All six visible.', options: sixOpts },
    }, { owner: 'agent:lead', version: 2 });

    const zeroOptNode = mkNode('inb-zero', ['inbox', 'decision:v1', 'status:pending', 'attention:decision'], {
      inbox_kind: 'decision_request',
      blocked_kind: 'decision_request',
      status: 'pending',
      decision_status: 'open',
      requested_by: 'agent:lead',
      thread_id: 'th-1',
      created_at: NOW - 2_000,
      metadata: { source: 'swarm.reply', message_id: 'rep-zero' },
      decision_packet: { headline: 'Open question?', context: 'Reply or cancel.' },
    }, { owner: 'agent:lead', version: 1 });

    const permNode = mkAcpPerm('inb-perm', { thread_id: 'th-1', created_at_ms: NOW - 1_000 }, { withSessionOpt: 'allow_session' });
    const fwExcluded = mkNode('inbox_decision_fw_99', ['inbox', 'decision:v1', 'status:pending'], {
      ...(pgNode.body as Record<string, unknown>),
    }, { owner: 'agent:lead' });
    const fwChExcluded = mkNode('inb-fw-ch', ['inbox', 'decision:v1', 'status:pending', 'channel:imp::flywheel'], {
      ...(pgNode.body as Record<string, unknown>),
      channel: 'imp::flywheel',
    }, { owner: 'agent:lead' });

    const matched = tp.matchThreadPermissionPrompts({
      rootId: 'th-1',
      threadChannel: 'main',
      nodes: [pgNode, sixNode, zeroOptNode, permNode, fwExcluded, fwChExcluded],
    });
    assert.deepEqual(matched.map((m) => m.id), ['inb-pg-1', 'inb-six', 'inb-zero', 'inb-perm']);

    // policy_grant one_way carries confirmGate spec disclosing task_id, roots, origin_message_id, and reason.
    const pg = matched[0]!;
    const grantAct = pg.actions.find((a) => a.optionId === 'grant_core')!;
    const deferAct = pg.actions.find((a) => a.optionId === 'defer')!;
    const cancelAct = pg.actions.find((a) => a.actionAttr === 'cancel-decision')!;
    assert.equal(grantAct.door, 'one_way');
    assert.ok(grantAct.confirm, 'one_way policy_grant option must carry confirm spec');
    assert.equal(grantAct.confirm.title, 'Confirm: Approve core & imp');
    for (const needle of ['task-901', 'core, imp', 'msg-origin-901', 'Wire event hook cleanly', 'Unblocks worker.']) {
      assert.ok(grantAct.confirm.description.includes(needle), `confirm description missing '${needle}': ${grantAct.confirm.description}`);
    }
    assert.equal(deferAct.door, 'two_way');
    assert.equal(deferAct.confirm, undefined, 'two_way option stays single-tap');
    assert.ok(cancelAct && cancelAct.confirm, 'plain decision:v1 includes confirmed Cancel action');
    assert.equal(cancelAct.body['action'], 'cancel');
    assert.ok(typeof cancelAct.body['reason'] === 'string' && (cancelAct.body['reason'] as string).trim().length > 0);
    assert.equal(cancelAct.body['expected_version'], 3);
    assert.equal('chosen_option_id' in cancelAct.body, false);
    assert.equal('option_id' in cancelAct.body, false);

    // All 6 options + Cancel are reachable, and option 6 (one_way) is gated.
    const six = matched[1]!;
    assert.deepEqual(six.actions.map((a) => a.actionAttr), [
      'choose-opt_1', 'choose-opt_2', 'choose-opt_3', 'choose-opt_4', 'choose-opt_5', 'choose-opt_6', 'cancel-decision',
    ]);
    assert.equal(six.actions[0]!.confirm, undefined);
    assert.ok(six.actions[5]!.confirm, 'plain one_way option 6 must carry confirm spec');

    // 0-option canonical decision:v1 still offers confirmed Cancel so linked wait is never stuck.
    assert.deepEqual(matched[2]!.actions.map((a) => a.actionAttr), ['cancel-decision']);

    // tool_access_request Allow once / Allow session / Deny remain single-tap (no confirm, no Cancel).
    const perm = matched[3]!;
    assert.deepEqual(perm.actions.map((a) => a.actionAttr), ['allow-once', 'allow-session', 'deny']);
    assert.ok(perm.actions.every((a) => a.confirm === undefined), 'tool_access_request stays single-tap');

    // A decision carrying policy_grant cannot bypass confirmGate via blocked_kind: 'tool_access_request'.
    const [spoofPerm] = tp.matchThreadPermissionPrompts({
      rootId: 'th-1',
      nodes: [mkAcpPerm('inb-perm-pg', { thread_id: 'th-1', metadata: { policy_grant: { ...grant, option_id: 'allow_once' } } })],
    });
    assert.ok(spoofPerm!.actions.find((a) => a.optionId === 'allow_once')!.confirm, 'policy_grant forces confirmGate even on tool_access_request');

    // Excluded decision owning-view routing helper.
    assert.deepEqual(tp.resolveDecisionFallbackRoute('inbox_decision_fw_1', null), { view: 'flywheel', focus: 'inbox_decision_fw_1' });
    assert.deepEqual(tp.resolveDecisionFallbackRoute('inb-fw-ch', fwChExcluded), { view: 'flywheel', focus: 'inb-fw-ch' });
    assert.deepEqual(tp.resolveDecisionFallbackRoute('inb-q', mkNode('inb-q', ['inbox', 'decision:v1'], {
      inbox_kind: 'decision_request', required_approvals: 2, task_id: 'task-55',
    })), { view: 'tasks', task: 'task-55' });
    assert.deepEqual(tp.resolveDecisionFallbackRoute('inb-cos', mkNode('inb-cos', ['inbox', 'decision:v1'], {
      inbox_kind: 'decision_request', draft_id: 'cos:draft:1',
    })), { view: 'brief', item: 'decision:inbox:inb-cos' });
    assert.deepEqual(tp.resolveDecisionFallbackRoute('inb-cmd', mkNode('inb-cmd', ['inbox', 'decision:v1'], {
      inbox_kind: 'decision_request', command_id: 'cmd-1',
    })), { view: 'brief', item: 'decision:inbox:inb-cmd' });
    assert.equal(tp.resolveDecisionFallbackRoute('inb-pg-1', pgNode), null, 'inline-eligible decision has no excluded fallback route');
  });

  it('co-commits policy_grant step-1 CAS, rejects non-human principals fail-closed, cancels without chosen_option_id, and handles 403/409/offline', async () => {
    const briefSrc = await import('../brief_sources.ts');
    const grant = { task_id: 'task-902', origin_message_id: 'msg-orig-902', roots: ['core'], reason: 'Fix kernel bug', option_id: 'grant_core' };
    const mkRaw = (id: string, tags: string[], body: Record<string, unknown>, version = 1, owner = 'agent:lead') => ({
      id, owner, tags, body, version, updated_at: NOW, outEdges: [], inEdges: [],
    });
    const nodes = new Map<string, ReturnType<typeof mkRaw>>([
      ['inb-pg', mkRaw('inb-pg', ['inbox', 'decision:v1', 'status:pending', 'attention:decision'], {
        inbox_kind: 'decision_request', blocked_kind: 'decision_request', status: 'pending', decision_status: 'open',
        target_ref: 'task-902', thread_id: 'th-1',
        metadata: { source: 'swarm.reply', message_id: 'msg-pg', policy_grant: grant },
        decision_packet: {
          headline: 'Grant core?', context: 'c',
          options: [{ id: 'grant_core', label: 'Grant', door: 'one_way' }, { id: 'no', label: 'No', door: 'two_way' }],
        },
      }, 2)],
      ['msg-pg', mkRaw('msg-pg', ['message', 'waiting:human:alice', 'attention:decision'], {
        body: 'Please approve', decision_id: 'inb-pg',
      }, 1)],
      ['policy:flywheel.protected_root_approvals', mkRaw('policy:flywheel.protected_root_approvals', ['kind:policy'], {
        schema_version: 1, grants: [],
      }, 7, 'human:alice')],
      ['inb-done', mkRaw('inb-done', ['inbox', 'decision:v1', 'status:responded'], {
        inbox_kind: 'decision_request', status: 'responded', decision_status: 'answered',
        decision_packet: { headline: 'Done', options: [{ id: 'a', label: 'A', door: 'two_way' }] },
      }, 4)],
    ]);
    const commits: Array<Record<string, unknown>> = [];
    let commitResp: { status: number; data: Record<string, unknown> } | null = null;
    const mkIo = (principal: string, opId = 'op-1') => ({
      storeId: 'default', principal, clientOpId: opId, tsMs: NOW, signal: new AbortController().signal,
      async readNode(id: string) {
        return { resp: new Response('{}', { status: 200 }), data: {}, node: nodes.get(id) ?? null };
      },
      async commit(body: Record<string, unknown>) {
        if (commitResp) {
          const r = commitResp; commitResp = null;
          return { resp: new Response(JSON.stringify(r.data), { status: r.status }), data: r.data };
        }
        commits.push(body);
        return { resp: new Response(JSON.stringify({ ok: true, head_seq: 10 }), { status: 200 }), data: { ok: true, head_seq: 10 } };
      },
    });

    // Empty / bare / agent principals must fail closed on policy_grant without committing.
    for (const bad of ['', 'alice', 'agent:lead']) {
      const r = await briefSrc.commitInboxDecisionRespond(mkIo(bad), '/api/inbox/inb-pg/respond', {
        action: 'decide', option_id: 'grant_core', expected_version: 2,
      });
      assert.ok(r.status === 403 || r.status === 400, `principal '${bad}' expected 400/403, got ${r.status}`);
    }
    assert.equal(commits.length, 0);

    // Direct human:* principal co-commits policy:flywheel.protected_root_approvals (CAS v7) without mutating msg-pg.
    const okPg = await briefSrc.commitInboxDecisionRespond(mkIo('human:alice', 'op-pg'), '/api/inbox/inb-pg/respond', {
      action: 'decide', option_id: 'grant_core', expected_version: 2,
    });
    assert.equal(okPg.status, 200);
    assert.deepEqual(commits[0]!['preconditions'], [
      { NodeVersion: { id: 'inb-pg', expected: 2 } },
      { NodeVersion: { id: 'policy:flywheel.protected_root_approvals', expected: 7 } },
    ]);
    const polPut = (commits[0]!['ops'] as Array<Record<string, unknown>>)[0]!['PutNode'] as { id: string; body: { grants: Array<Record<string, unknown>> } };
    assert.equal(polPut.id, 'policy:flywheel.protected_root_approvals');
    assert.equal(polPut.body.grants[0]!['task_id'], 'task-902');
    assert.equal(polPut.body.grants[0]!['granted_by'], 'human:alice');

    // Policy CAS 409 returns 409 cleanly.
    commitResp = { status: 409, data: { ok: false, code: 'E_CAS_CONFLICT', error: 'Policy node changed' } };
    const casPg = await briefSrc.commitInboxDecisionRespond(mkIo('human:alice', 'op-pg-2'), '/api/inbox/inb-pg/respond', {
      action: 'decide', option_id: 'grant_core', expected_version: 2,
    });
    assert.equal(casPg.status, 409);

    // Cancel clears linked message wait and never sets chosen_option_id; rejects non-human cancel fail-closed.
    const botCancel = await briefSrc.commitInboxDecisionRespond(mkIo('agent:lead', 'op-c-bot'), '/api/inbox/inb-pg/respond', {
      action: 'cancel', reason: 'cancelled from chat', expected_version: 2,
    });
    assert.equal(botCancel.status, 403);
    const okCancel = await briefSrc.commitInboxDecisionRespond(mkIo('human:alice', 'op-c-1'), '/api/inbox/inb-pg/respond', {
      action: 'cancel', reason: 'cancelled from chat', expected_version: 2,
    });
    assert.equal(okCancel.status, 200);
    const cOps = commits[1]!['ops'] as Array<Record<string, unknown>>;
    const cBody = (cOps[0]!['PutNode'] as { body: Record<string, unknown> }).body;
    assert.equal(cBody['status'], 'cancelled');
    assert.equal(cBody['decision_status'], 'cancelled');
    assert.equal(cBody['close_reason'], 'cancelled from chat');
    assert.equal('chosen_option_id' in cBody, false);
    assert.ok(cOps.some((o) => (o['RemoveTags'] as { id?: string } | undefined)?.id === 'msg-pg'), 'cancel co-clears linked message wait');

    // Already-resolved canonical 409 (E_INVALID_STATE) marks alreadyTerminal=true; 403, CAS 409, and network error stay false.
    const doneRes = await tp.respondThreadPrompt({
      prompt: { id: 'inb-done' },
      action: { body: { action: 'cancel', reason: 'cancelled from chat', expected_version: 4 } },
      fetchFn: (async (u: string, init?: RequestInit) =>
        briefSrc.commitInboxDecisionRespond(mkIo('human:alice', 'op-done'), u, JSON.parse(String(init?.body)) as Record<string, unknown>)) as typeof fetch,
    });
    assert.equal(doneRes.ok, false);
    if (!doneRes.ok) { assert.equal(doneRes.status, 409); assert.equal(doneRes.alreadyTerminal, true); }

    const casRes = await tp.respondThreadPrompt({
      prompt: { id: 'inb-pg' },
      action: { body: { action: 'cancel', reason: 'cancelled from chat', expected_version: 1 } },
      fetchFn: (async (u: string, init?: RequestInit) =>
        briefSrc.commitInboxDecisionRespond(mkIo('human:alice', 'op-cas'), u, JSON.parse(String(init?.body)) as Record<string, unknown>)) as typeof fetch,
    });
    assert.equal(casRes.ok, false);
    if (!casRes.ok) { assert.equal(casRes.status, 409); assert.equal(casRes.alreadyTerminal, false); }

    const forbRes = await tp.respondThreadPrompt({
      prompt: { id: 'inb-pg' },
      action: { body: { action: 'cancel', reason: 'cancelled from chat', expected_version: 2 } },
      fetchFn: (async () => new Response(JSON.stringify({ error: 'Forbidden' }), { status: 403 })) as typeof fetch,
    });
    assert.deepEqual(forbRes, { ok: false, status: 403, alreadyTerminal: false, error: 'Forbidden' });

    const netRes = await tp.respondThreadPrompt({
      prompt: { id: 'inb-pg' },
      action: { body: { action: 'cancel', reason: 'cancelled from chat', expected_version: 2 } },
      fetchFn: (async () => { throw new Error('Failed to fetch'); }) as typeof fetch,
    });
    assert.deepEqual(netRes, { ok: false, status: 0, alreadyTerminal: false, error: 'Failed to fetch' });
  });

  it('normalizes runtime-suffixed lead handle, surfaces input_preview.description, dedupes exact: scope, and formats waiting phase', async () => {
    const ms = await import('../message_status.ts');
    const ap = await import('../activity_preview.ts');
    const cm = await import('../channel_mute.ts');
    assert.equal(ms.parseActivityPhase('waiting'), 'waiting');
    assert.equal(ms.formatThreadActivity({ phase: 'waiting', agents: ['agent:lead'] })?.text, '@lead waiting for approval…');
    assert.equal(ms.formatThreadActivity({ phase: 'waiting', agents: ['lead', 'worker1'] })?.label, '@lead, @worker1 waiting for approval…');
    // Active tool trace must not downgrade 'waiting' back to 'working'.
    const merged = ap.mergeLiveActivity(
      new Map([['th-1', { phase: 'waiting', agents: ['lead'] }]]),
      {
        activeTurnsByThread: new Map([['th-1', [{ actorId: 'agent:lead', handle: 'lead', phase: 'waiting', startedMs: NOW - 1000, turnStartedMs: NOW - 1000, isReviewer: false, exclusiveThread: true }]]]),
        getTrace: () => ({ agentId: 'agent:lead', startedAt: NOW - 500, updatedAt: NOW - 100, done: false, activeTool: 'Bash', sawThought: true, sawStep: true, thought: '', steps: [] }) as never,
      },
    );
    assert.equal(merged.get('th-1')?.phase, 'waiting');

    // Waiting activity hint fires on decision.requested, tool_access.requested, and pending inbox put_node.
    for (const op of [
      { kind: 'emit_event', eventKind: 'decision.requested', payload: { node_id: 'inb-1' } },
      { kind: 'emit_event', eventKind: 'tool_access.requested', payload: { node_id: 'inb-2' } },
      { kind: 'put_node', node: { id: 'inb-3', tags: ['inbox', 'status:pending', 'attention:decision'], body: {} } },
    ]) {
      const bus = {};
      const ac = new AbortController();
      let hints = 0;
      let emit: ((ev: unknown) => void) | null = null;
      cm.onWaitingActivityHint(bus, () => { hints += 1; }, ac.signal);
      cm.registerWaitingStoreDelta(bus, ((fn: (ev: unknown) => void) => { emit = fn; return () => {}; }) as never, ac.signal);
      emit!({ kind: 'delta', lastSeq: 1, ops: [op] });
      assert.equal(hints, 1, `expected waiting hint for ${JSON.stringify(op)}`);
      ac.abort();
    }

    // Card clarity: lead-claude + principal agent:lead -> lead; exact:<cmd> scope suppressed; description shown.
    const [card] = tp.matchThreadPermissionPrompts({
      rootId: 'th-1',
      nodes: [
        mkAcpPerm('p-claude', {
          thread_id: 'th-1',
          channel: 'main',
          principal: 'agent:lead',
          requested_by: 'agent:lead',
          agent_id: 'lead-claude',
          runtime_id: 'claude',
          payload: {
            tool_name: 'Bash',
            scope: 'exact:ls -la /tmp',
            input_preview: { command: 'ls -la /tmp', description: 'List temporary directory contents' },
          },
        }),
      ],
    });
    assert.equal(card!.agentHandle, 'lead');
    assert.equal(card!.heading, 'lead · shell');
    assert.equal(card!.command, 'ls -la /tmp');
    assert.equal(card!.meta, 'List temporary directory contents');
    assert.equal(card!.threadId, 'th-1');
    assert.equal(card!.channel, 'main');

    // Cross-thread pending prompt projection (keeps thread-linked & standing-lead approvals plus
    // explicitly thread-linked non-internal decisions; excludes unbound decisions & Flywheel/internal channels).
    const all = tp.matchPendingChatApprovals({
      messagesById: new Map([['rep-nested', { id: 'rep-nested', rootId: 'th-3', replyTo: 'th-3' }]]),
      nodes: [
        mkAcpPerm('p-th1', { thread_id: 'th-1', channel: 'main', created_at_ms: NOW - 3000 }),
        mkAcpPerm('p-th2', { thread_id: 'th-2', channel: 'infra', agent_id: 'worker1', created_at_ms: NOW - 2000 }),
        mkAcpPerm('p-fw', { thread_id: 'th-1', agent_id: 'lead-flywheel', created_at_ms: NOW - 1000 }),
        mkNode('p-dec', ['inbox', 'decision:v1', 'inbox_kind:decision_request', 'status:pending'], {
          inbox_kind: 'decision_request', status: 'pending', decision_status: 'open', thread_id: 'th-1', channel: 'main',
          agent_id: 'lead', created_at_ms: NOW - 500,
          decision_packet: { headline: 'Pick one', context: 'c', options: [{ id: 'a', label: 'A', door: 'two_way' }] },
        }),
        mkNode('p-dec-nested', ['inbox', 'decision:v1', 'status:pending'], {
          inbox_kind: 'decision_request', blocked_kind: 'decision_request', status: 'pending', decision_status: 'open',
          thread_id: 'rep-nested', channel: 'main', requested_by: 'agent:lead', created_at_ms: NOW - 250,
          metadata: { source: 'swarm.reply', message_id: 'rep-nested' },
          decision_packet: { headline: 'Pick nested', context: 'c', options: [{ id: 'a', label: 'A', door: 'two_way' }] },
        }),
        mkNode('p-dec-unbound', ['inbox', 'decision:v1', 'status:pending'], {
          inbox_kind: 'decision_request', blocked_kind: 'decision_request', status: 'pending', decision_status: 'open',
          requested_by: 'agent:lead', metadata: { source: 'swarm.reply', message_id: 'msg-only' },
          decision_packet: { headline: 'Unbound', context: 'c', options: [{ id: 'a', label: 'A', door: 'two_way' }] },
        }),
        mkNode('p-dec-fw-ch', ['inbox', 'decision:v1', 'status:pending'], {
          inbox_kind: 'decision_request', blocked_kind: 'decision_request', status: 'pending', decision_status: 'open',
          thread_id: 'th-fw', channel: 'imp::flywheel', requested_by: 'agent:lead',
          metadata: { source: 'swarm.reply', message_id: 'msg-fw' },
          decision_packet: { headline: 'Internal', context: 'c', options: [{ id: 'a', label: 'A', door: 'two_way' }] },
        }),
      ],
    });
    assert.deepEqual(
      all.map((p: { id: string; threadId?: string | null; kind: string }) => [p.id, p.threadId, p.kind]),
      [['p-th1', 'th-1', 'approval'], ['p-th2', 'th-2', 'approval'], ['p-dec', 'th-1', 'decision'], ['p-dec-nested', 'th-3', 'decision']],
    );
    // Nested-reply thread_id also matches the open root thread inline.
    const nestedInThread = tp.matchThreadPermissionPrompts({
      rootId: 'th-3',
      messagesById: new Map([['rep-nested', { id: 'rep-nested', rootId: 'th-3', replyTo: 'th-3' }]]),
      nodes: [
        mkNode('p-dec-nested', ['inbox', 'decision:v1', 'status:pending'], {
          inbox_kind: 'decision_request', blocked_kind: 'decision_request', status: 'pending', decision_status: 'open',
          thread_id: 'rep-nested', channel: 'main', requested_by: 'agent:lead',
          metadata: { source: 'swarm.reply', message_id: 'rep-nested' },
          decision_packet: { headline: 'Pick nested', context: 'c', options: [{ id: 'a', label: 'A', door: 'two_way' }] },
        }),
      ],
    });
    assert.deepEqual(nestedInThread.map((p: { id: string; kind: string }) => [p.id, p.kind]), [['p-dec-nested', 'decision']]);

    // Resolved/expired approval projection (Allowed, Allowed for session, Denied, Expired, Cancelled; Store overrides optimistic).
    const ab = await import('../approval_bar.ts');
    const resolved = ab.matchResolvedThreadApprovals({
      rootId: 'th-1',
      extractCommand: (b: Record<string, unknown>, p: Record<string, unknown> | null) => {
        const pv = p?.['input_preview'] as Record<string, unknown> | undefined;
        return String(pv?.['command'] ?? b['command'] ?? '');
      },
      optimistic: new Map([
        ['r-exp', { id: 'r-exp', rootId: 'th-1', agent: 'lead', command: 'sleep 99', tool: 'Bash', createdMs: NOW - 2000, state: 'allowed', label: 'Allowed', tone: 'ok', icon: 'check-circle' }],
      ]),
      nodes: [
        mkAcpPerm('r-ok', { thread_id: 'th-1', status: 'responded', decision_status: 'answered', chosen_option_id: 'allow_once', created_at_ms: NOW - 5000 }, { tags: ['inbox', 'decision:v1', 'status:responded', 'thread:th-1'] }),
        mkAcpPerm('r-sess', { thread_id: 'th-1', status: 'responded', decision_status: 'answered', chosen_option_id: 'always_allow', created_at_ms: NOW - 4000 }, { tags: ['inbox', 'decision:v1', 'status:responded', 'thread:th-1'] }),
        mkAcpPerm('r-deny', { thread_id: 'th-1', status: 'responded', decision_status: 'answered', chosen_option_id: 'deny', created_at_ms: NOW - 3000 }, { tags: ['inbox', 'decision:v1', 'status:responded', 'thread:th-1'] }),
        mkAcpPerm('r-exp', { thread_id: 'th-1', status: 'cancelled', decision_status: 'cancelled', timed_out: true, created_at_ms: NOW - 2000 }, { tags: ['inbox', 'decision:v1', 'status:cancelled', 'thread:th-1'] }),
        mkAcpPerm('r-can', { thread_id: 'th-1', status: 'cancelled', decision_status: 'cancelled', close_reason: 'user cancelled', created_at_ms: NOW - 1000 }, { tags: ['inbox', 'decision:v1', 'status:cancelled', 'thread:th-1'] }),
        mkAcpPerm('r-other', { thread_id: 'TH-1', status: 'cancelled', decision_status: 'cancelled', timed_out: true }, { tags: ['inbox', 'decision:v1', 'status:cancelled', 'thread:th-1'] }),
      ],
    });
    assert.deepEqual(
      resolved.map((r: { id: string; state: string; label: string }) => [r.id, r.state, r.label]),
      [
        ['r-ok', 'allowed', 'Allowed'],
        ['r-sess', 'allowed_session', 'Allowed for session'],
        ['r-deny', 'denied', 'Denied'],
        ['r-exp', 'expired', 'Expired'],
        ['r-can', 'cancelled', 'Cancelled'],
      ],
    );

    // Brief badge coordinator yields to active Brief pane and restores floor when Brief releases.
    const { BRIEF_DECIDE_EVENT } = await import('../mention_mask.ts');
    const fakeDoc = new EventTarget() as unknown as Document;
    const seen: Array<{ count: unknown; source: unknown }> = [];
    fakeDoc.addEventListener(BRIEF_DECIDE_EVENT, (ev) => {
      const d = (ev as CustomEvent<Record<string, unknown>>).detail;
      seen.push({ count: d['count'], source: d['source'] ?? null });
    });
    const bac = new AbortController();
    const tok = {};
    ab.syncBriefApprovalBadge(fakeDoc, tok, 2, 'default', undefined, bac.signal);
    fakeDoc.dispatchEvent(new CustomEvent(BRIEF_DECIDE_EVENT, { detail: { count: 5, storeId: 'default' } }));
    ab.syncBriefApprovalBadge(fakeDoc, tok, 1, 'default', undefined, bac.signal);
    fakeDoc.dispatchEvent(new CustomEvent(BRIEF_DECIDE_EVENT, { detail: { count: null, storeId: 'default' } }));
    ab.syncBriefApprovalBadge(fakeDoc, tok, 0, 'default', undefined, bac.signal);
    assert.deepEqual(seen, [
      { count: 2, source: 'swarm.approvals' },
      { count: 5, source: null },
      { count: null, source: null },
      { count: 1, source: 'swarm.approvals' },
      { count: null, source: 'swarm.approvals' },
    ]);
    bac.abort();
  });

  it('renders resumable Live/Paused/Resuming states, retries CAS once on resumable bump, and hides feed Allow once on clipped/multiline commands', async () => {
    const ab = await import('../approval_bar.ts');
    const prompts = tp.matchThreadPermissionPrompts({
      rootId: 'th-r',
      nodes: [
        mkAcpPerm('r-live', {
          thread_id: 'th-r', resumable: true, delivery_mode: 'live',
          live_until_ms: NOW + 120_000, created_at_ms: NOW - 4_000, timeout_ms: 180_000,
        }, { withSessionOpt: 'always_allow', command: 'touch /tmp/ok', version: 1 }),
        mkAcpPerm('r-elapsed', {
          thread_id: 'th-r', resumable: true, delivery_mode: 'live',
          live_until_ms: NOW - 1, created_at_ms: NOW - 3_000, timeout_ms: 2_000,
        }, { withSessionOpt: 'always_allow', command: 'touch /tmp/ok' }),
        mkAcpPerm('r-paused', {
          thread_id: 'th-r', resumable: true, delivery_mode: 'paused',
          live_until_ms: NOW - 3_600_000, created_at_ms: NOW - 2_000, timeout_ms: 2_000,
        }, { withSessionOpt: 'always_allow', command: 'echo ok\nrm -rf /tmp/x', version: 2 }),
        mkAcpPerm('r-legacy', {
          thread_id: 'th-r', created_at_ms: NOW - 1_000, deadline_ms: NOW + 10_000,
        }, { version: 1 }),
      ],
    });
    const [pLive, pElapsed, pPaused, pLegacy] = prompts;
    assert.equal(pLive!.deadlineMs, null);
    assert.equal(pPaused!.deadlineMs, null);
    assert.deepEqual(pPaused!.actions.map((a) => a.actionAttr), ['allow-once', 'allow-session', 'deny']);
    assert.deepEqual(tp.formatPromptTimer(pLive!, NOW), { text: 'live', mode: 'live', tone: 'neutral' });
    assert.deepEqual(tp.formatPromptTimer(pElapsed!, NOW), { text: 'paused', mode: 'paused', tone: 'neutral' });
    assert.deepEqual(tp.formatPromptTimer(pPaused!, NOW), { text: 'paused', mode: 'paused', tone: 'neutral' });
    assert.deepEqual(tp.formatPromptTimer(pPaused!, NOW, true), { text: 'Resuming…', mode: 'resuming', tone: 'accent' });
    assert.deepEqual(tp.formatPromptTimer(pLegacy!, NOW), { text: '10s left', mode: 'countdown', tone: 'danger' });

    // Resumable prompt retries once without stale expected_version (same client_op_id) on E_CAS_CONFLICT;
    // non-resumable prompt does not retry.
    const sent: Array<Record<string, unknown>> = [];
    const casFetch = (async (_url: string, init?: RequestInit) => {
      const b = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
      sent.push(b);
      if (sent.length === 1) {
        return new Response(JSON.stringify({ code: 'E_CAS_CONFLICT', error: 'Version mismatch' }), { status: 409 });
      }
      return new Response(JSON.stringify({ ok: true, status: 'responded' }), { status: 200 });
    }) as unknown as typeof fetch;
    const okRes = await tp.respondThreadPrompt({
      prompt: pLive!, action: pLive!.actions[0]!, fetchFn: casFetch, nowMs: NOW,
    });
    assert.deepEqual(okRes, { ok: true, status: 200 });
    assert.equal(sent.length, 2);
    assert.equal(sent[0]!['expected_version'], 1);
    assert.equal('expected_version' in sent[1]!, false);
    assert.equal(sent[0]!['client_op_id'], sent[1]!['client_op_id']);

    sent.length = 0;
    const legRes = await tp.respondThreadPrompt({
      prompt: pLegacy!, action: pLegacy!.actions[0]!, fetchFn: casFetch, nowMs: NOW,
    });
    assert.equal(legRes.ok, false);
    assert.equal(sent.length, 1);

    // Feed approval bar hides 1-tap Allow once (leaving Review + Deny) when .sab-cmd is multi-line or truncated,
    // and shows Resuming… when a paused action is busy.
    type FakeEl = EventTarget & {
      tagName: string; className: string; dataset: Record<string, string>;
      hidden: boolean; disabled: boolean; loading: boolean; textContent: string;
      title: string; tone?: string; clientWidth: number; scrollWidth: number;
      children: FakeEl[]; setAttribute: (k: string, v: string) => void;
      append: (...ns: FakeEl[]) => void; appendChild: (n: FakeEl) => FakeEl;
    };
    const allEls: FakeEl[] = [];
    const miniDoc = {
      createElement(tag: string): FakeEl {
        const e = Object.assign(new EventTarget(), {
          tagName: tag.toUpperCase(), className: '', dataset: {} as Record<string, string>,
          hidden: false, disabled: false, loading: false, textContent: '', title: '',
          clientWidth: 0, scrollWidth: 0, children: [] as FakeEl[],
          setAttribute() {},
          append(...ns: FakeEl[]) { e.children.push(...ns); },
          appendChild(n: FakeEl) { e.children.push(n); return n; },
        });
        allEls.push(e);
        return e;
      },
    } as unknown as Document;
    const ac = new AbortController();
    const fired: string[] = [];
    const bar = ab.createApprovalBar(miniDoc, {
      signal: ac.signal,
      onReview: () => fired.push('review'),
      onAction: (_p, a) => fired.push(a.actionAttr),
    });
    const cmdEl = allEls.find((e) => e.dataset['part'] === 'approval-bar-command')!;
    const allowBtn = allEls.find((e) => e.dataset['action'] === 'bar-allow-once')!;
    const denyBtn = allEls.find((e) => e.dataset['action'] === 'bar-deny')!;
    const reviewBtn = allEls.find((e) => e.dataset['action'] === 'review-approval')!;

    // Fits on 1 line -> Allow once visible.
    cmdEl.clientWidth = 300; cmdEl.scrollWidth = 120;
    bar.update({ prompt: pLive!, scope: 'feed', extraCount: 0, busyKey: null, error: '', timer: tp.formatPromptTimer(pLive!, NOW) });
    assert.equal(allowBtn.hidden, false);
    assert.equal(denyBtn.hidden, false);
    assert.equal(reviewBtn.hidden, false);

    // Horizontally truncated -> Review + Deny only (and click on hidden Allow is ignored).
    cmdEl.clientWidth = 200; cmdEl.scrollWidth = 340;
    bar.update({ prompt: pLive!, scope: 'feed', extraCount: 0, busyKey: null, error: '', timer: tp.formatPromptTimer(pLive!, NOW) });
    assert.equal(allowBtn.hidden, true);
    assert.equal(denyBtn.hidden, false);
    assert.equal(reviewBtn.hidden, false);
    allowBtn.dispatchEvent(new Event('imp-action'));
    assert.deepEqual(fired, []);

    // Multi-line raw command (even when escapeApprovalText turns \n into \\n and width fits) -> Review + Deny only.
    cmdEl.clientWidth = 400; cmdEl.scrollWidth = 150;
    bar.update({ prompt: pPaused!, scope: 'feed', extraCount: 0, busyKey: null, error: '', timer: tp.formatPromptTimer(pPaused!, NOW) });
    assert.equal(allowBtn.hidden, true);
    assert.equal(denyBtn.hidden, false);

    // Paused active-thread bar busy -> Resuming… button label.
    bar.update({ prompt: pPaused!, scope: 'active', extraCount: 0, busyKey: 'allow_once', error: '', timer: tp.formatPromptTimer(pPaused!, NOW, true) });
    assert.equal(allowBtn.hidden, false);
    assert.equal(allowBtn.textContent, 'Resuming…');

    // Plain decision prompt on feed & other-thread scopes -> decision wording, hourglass icon,
    // headline shown on feed, primary Review CTA, and zero blind Allow/Deny buttons.
    const [pDec] = tp.matchThreadPermissionPrompts({
      rootId: 'th-dec',
      nodes: [mkNode('d-bar', ['inbox', 'decision:v1', 'status:pending'], {
        inbox_kind: 'decision_request', blocked_kind: 'decision_request', status: 'pending', decision_status: 'open',
        thread_id: 'th-dec', channel: 'ops', requested_by: 'agent:lead', created_at: NOW - 10_000,
        metadata: { source: 'swarm.reply', message_id: 'rep-dec' },
        decision_packet: {
          headline: 'Delete legacy bucket?', context: 'Irreversible cleanup.',
          options: [
            { id: 'keep', label: 'Keep for 30d', door: 'two_way' },
            { id: 'delete', label: 'Delete now', door: 'one_way' },
          ],
          recommended_option_id: 'keep',
        },
      })],
    });
    assert.ok(pDec);
    const titleEl = allEls.find((e) => e.dataset['part'] === 'approval-bar-title')!;
    const iconEl = allEls.find((e) => e.className === 'stp-ic') as unknown as { name?: string };
    const barRoot = bar.el as unknown as { dataset: Record<string, string> };
    bar.update({ prompt: pDec!, scope: 'feed', extraCount: 0, busyKey: null, error: '', timer: tp.formatPromptTimer(pDec!, NOW) });
    assert.equal(barRoot.dataset['kind'], 'decision');
    assert.equal(titleEl.textContent, '@lead needs a decision');
    assert.equal(iconEl.name, 'hourglass');
    assert.equal(cmdEl.hidden, false);
    assert.equal(cmdEl.textContent, 'Delete legacy bucket?');
    assert.equal(allowBtn.hidden, true);
    assert.equal(denyBtn.hidden, true);
    assert.equal(reviewBtn.hidden, false);
    assert.equal((reviewBtn as unknown as { variant?: string }).variant, 'primary');
    bar.update({ prompt: pDec!, scope: 'other', extraCount: 1, busyKey: null, error: '', timer: tp.formatPromptTimer(pDec!, NOW) });
    assert.equal(titleEl.textContent, '@lead needs a decision in #ops');
    assert.equal(cmdEl.hidden, true);
    // Switching back to an approval restores permission icon, wording, and secondary Review.
    bar.update({ prompt: pLive!, scope: 'active', extraCount: 0, busyKey: null, error: '', timer: tp.formatPromptTimer(pLive!, NOW) });
    assert.equal(barRoot.dataset['kind'], 'approval');
    assert.equal(iconEl.name, 'shield-alert');
    assert.equal((reviewBtn as unknown as { variant?: string }).variant, 'secondary');

    // syncResolvedApprovalCards keeps chronological order before anchor when an optimistic newer
    // card mounts before older resolved cards arrive, and reports no change once already ordered.
    interface OrdEl {
      tagName: string; className: string; dataset: Record<string, string>;
      textContent: string; tone?: string; name?: string;
      parentElement: OrdEl | null; children: OrdEl[];
      readonly nextSibling: OrdEl | null;
      setAttribute: (k: string, v: string) => void;
      append: (...ns: OrdEl[]) => void;
      insertBefore: (n: OrdEl, ref: OrdEl | null) => OrdEl;
      remove: () => void;
      querySelector: (sel: string) => OrdEl | null;
    }
    const mkOrd = (tag: string): OrdEl => {
      const e: OrdEl = {
        tagName: tag.toUpperCase(), className: '', dataset: {}, textContent: '',
        parentElement: null, children: [],
        get nextSibling() {
          if (!e.parentElement) return null;
          const idx = e.parentElement.children.indexOf(e);
          return idx >= 0 ? (e.parentElement.children[idx + 1] ?? null) : null;
        },
        setAttribute() {},
        append(...ns) { for (const n of ns) { n.remove(); n.parentElement = e; e.children.push(n); } },
        insertBefore(n, ref) {
          n.remove();
          n.parentElement = e;
          const idx = ref ? e.children.indexOf(ref) : -1;
          if (idx >= 0) e.children.splice(idx, 0, n); else e.children.push(n);
          return n;
        },
        remove() {
          if (!e.parentElement) return;
          const idx = e.parentElement.children.indexOf(e);
          if (idx >= 0) e.parentElement.children.splice(idx, 1);
          e.parentElement = null;
        },
        querySelector(sel) {
          const part = /^\[data-part="([^"]+)"\]$/.exec(sel)?.[1];
          const cls = sel.startsWith('.') ? sel.slice(1) : null;
          for (const c of e.children) {
            if ((part && c.dataset['part'] === part) || (cls && c.className.split(/\s+/).includes(cls))) return c;
            const hit = c.querySelector(sel);
            if (hit) return hit;
          }
          return null;
        },
      };
      return e;
    };
    const ordDoc = { createElement: mkOrd } as unknown as Document;
    const host = mkOrd('div');
    const pendingAnchor = mkOrd('imp-decision-card');
    pendingAnchor.dataset['inboxId'] = 'pending';
    host.append(pendingAnchor);
    const mkRes = (id: string, state: 'allowed' | 'denied', createdMs: number) => ({
      id, rootId: 'th-1', agent: '@lead', command: `cmd ${id}`, tool: 'bash', createdMs,
      state, label: state === 'allowed' ? 'Allowed' : 'Denied',
      tone: (state === 'allowed' ? 'ok' : 'danger') as 'ok' | 'danger',
      icon: state === 'allowed' ? 'check-circle' : 'x-circle',
    });
    const mounted = new Map();
    const r1 = mkRes('r1', 'allowed', 1);
    const r2 = mkRes('r2', 'denied', 2);
    const r3 = mkRes('r3', 'allowed', 3);
    assert.equal(ab.syncResolvedApprovalCards(ordDoc, host as unknown as HTMLElement, mounted, [r3], pendingAnchor as unknown as Node), true);
    assert.equal(ab.syncResolvedApprovalCards(ordDoc, host as unknown as HTMLElement, mounted, [r1, r2, r3], pendingAnchor as unknown as Node), true);
    assert.deepEqual(host.children.map((c) => c.dataset['inboxId']), ['r1', 'r2', 'r3', 'pending']);
    assert.equal(ab.syncResolvedApprovalCards(ordDoc, host as unknown as HTMLElement, mounted, [r1, r2, r3], pendingAnchor as unknown as Node), false);
    ac.abort();
  });

  it('builds calm v2 What/Where/When rules, rejects redacted exact rules, and atomically bundles policy:tool_access.rules into one /api/v1/commit', async () => {
    const ab = await import('../../../permissions/ui/dist/index.js') as typeof import('../../../permissions/ui/index.js');
    const permissions = ab.createPermissionsUiProvider();
    const inboxNode = mkAcpPerm('inb-rule-1', {
      thread_id: 'th-rule',
      channel: 'main',
      session_id: 'asess-9',
      resumable: true,
      delivery_mode: 'paused',
      metadata: { thread_id: 'th-rule', channel: 'main', workspace: '/tmp/work/impromptu' },
    }, { withSessionOpt: 'always_allow', command: 'cargo test -p impromptu_agents', version: 3 });
    const [prompt] = tp.matchThreadPermissionPrompts({ rootId: 'th-rule', nodes: [inboxNode] });
    assert.ok(prompt);
    assert.equal(prompt.workspace, '/tmp/work/impromptu');
    assert.equal(prompt.rawCommand, 'cargo test -p impromptu_agents');

    const opts = ab.buildPermissionScopeOptions(prompt);
    assert.deepEqual(opts.what.map((o) => o.label), ['this cmd', 'cargo *', 'read', 'two-way', 'all']);
    assert.deepEqual(opts.where.map((o) => o.label), ['impromptu', '#main', 'this thread', 'everywhere']);
    assert.deepEqual(opts.when.map((o) => o.label), ['once', '1h', 'session', 'always']);

    // `once` never emits a persisted rule.
    assert.deepEqual(ab.buildPermissionRule(prompt, { what: 'two_way', where: 'channel', when: 'once' }, NOW, 'op-1'), { ok: true, rule: null });

    // Redacted exact command fails cleanly before touching the Store.
    const red = ab.buildPermissionRule(
      { ...prompt, rawCommand: 'curl -H "Authorization: [REDACTED]" https://example.com' },
      { what: 'exact', where: 'everywhere', when: 'always' },
      NOW,
      'op-red',
    );
    assert.equal(red.ok, false);

    // `1h` sets `until = now + 3_600_000`; `two-way · #main · always` builds exact serde shape.
    const oneHour = ab.buildPermissionRule(prompt, { what: 'prefix', where: 'workspace', when: '1h' }, NOW, 'op-1h');
    assert.equal(oneHour.ok, true);
    if (oneHour.ok) {
      assert.deepEqual(oneHour.rule?.what, [{ kind: 'shell_prefix', value: 'cargo' }]);
      assert.deepEqual(oneHour.rule?.where, [{ kind: 'workspace', value: '/tmp/work/impromptu' }]);
      assert.deepEqual(oneHour.rule?.when, { kind: 'until', value: NOW + 3_600_000 });
    }
    const built = ab.buildPermissionRule(prompt, { what: 'two_way', where: 'channel', when: 'always' }, NOW, 'op-tw');
    assert.equal(built.ok, true);
    const rule = built.ok ? built.rule! : null!;

    // Disabled / missing permissions provider fails closed with 503 before touching the Store.
    const noProv = await tp.respondThreadPrompt({
      prompt,
      action: prompt.actions[0]!,
      rule,
      client: { fetch: async () => { throw new Error('must not fetch when permissions provider is absent'); } },
      nowMs: NOW,
    });
    assert.equal(noProv.ok, false);
    assert.equal(noProv.status, 503);

    // Non-human principal is rejected client-side with 403 before issuing any commit.
    const agentClient = {
      directStore: { mode: 'direct', principal: 'agent:lead' },
      fetch: async () => { throw new Error('must not fetch for non-human principal'); },
    };
    const denied = await tp.respondThreadPrompt({
      prompt, action: prompt.actions[0]!, rule, permissions, client: agentClient, nowMs: NOW,
    });
    assert.equal(denied.ok, false);
    assert.equal(denied.status, 403);

    // Human principal commits inbox decision + CAS-guarded policy:tool_access.rules PutNode in ONE /api/v1/commit,
    // preserving existing default_policy/rules and stripping synthetic parseRawNode `created_at` (deny_unknown_fields).
    const commits: Array<Record<string, unknown>> = [];
    let policyVer = 2;
    let failFirstCas = true;
    const existingRule = {
      id: 'rule-keep', effect: 'deny', what: [{ kind: 'shell_prefix', value: 'rm' }],
      where: [], when: { kind: 'always' }, created_at_ms: NOW - 1000, created_by: 'human:owner',
    };
    const mkJson = (status: number, body: unknown) =>
      new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });
    const humanClient = {
      directStore: { mode: 'direct', principal: 'human:alice' },
      fetch: async (url: string, init?: RequestInit) => {
        const payload = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
        if (url.endsWith('/api/v1/read')) {
          const id = ((payload['read'] as Record<string, Record<string, string>>)['Node']!)['id'];
          if (id === inboxNode.id) return mkJson(200, { result: { Node: inboxNode } });
          if (id === ab.PERMISSION_RULES_NODE_ID) {
            return mkJson(200, {
              result: {
                Node: {
                  id, owner: 'human:owner', tags: [...ab.PERMISSION_RULES_TAGS],
                  version: policyVer, created_at: 12345, updated_at: 12345,
                  body: { schema_version: 1, default_policy: 'auto_allow_read_only', rules: [existingRule] },
                },
              },
            });
          }
          return mkJson(200, { result: { Node: null } });
        }
        if (url.endsWith('/api/v1/commit')) {
          commits.push(payload);
          if (failFirstCas) {
            failFirstCas = false;
            policyVer = 3;
            return mkJson(409, { code: 'E_CAS_CONFLICT', error: 'stale policy version' });
          }
          return mkJson(200, { head_seq: 42 });
        }
        throw new Error(`unexpected url: ${url}`);
      },
    };
    const okRes = await tp.respondThreadPrompt({
      prompt, action: prompt.actions[0]!, rule, permissions, client: humanClient, nowMs: NOW,
    });
    assert.equal(okRes.ok, true, JSON.stringify(okRes));
    assert.equal(commits.length, 2, 'retries once on E_CAS_CONFLICT');
    const last = commits[1]!;
    const pre = last['preconditions'] as Array<{ NodeVersion?: { id: string; expected: number } }>;
    const ops = last['ops'] as Array<{ PutNode?: { id: string; tags: string[]; body: Record<string, unknown> } }>;
    assert.ok(pre.some((p) => p.NodeVersion?.id === inboxNode.id && p.NodeVersion.expected === 3));
    assert.ok(pre.some((p) => p.NodeVersion?.id === ab.PERMISSION_RULES_NODE_ID && p.NodeVersion.expected === 3));
    const putRule = ops.find((o) => o.PutNode?.id === ab.PERMISSION_RULES_NODE_ID)?.PutNode;
    assert.ok(putRule, 'policy PutNode must be in the same atomic commit as inbox respond');
    assert.deepEqual(putRule.tags, ['kind:policy', 'policy:permission_rules']);
    assert.deepEqual(Object.keys(putRule.body).sort(), ['default_policy', 'rules', 'schema_version']);
    assert.equal(putRule.body['default_policy'], 'auto_allow_read_only');
    assert.deepEqual(putRule.body['rules'], [existingRule, { ...rule, created_by: 'human:alice' }]);

    // Truncated policy node is rejected with 409 E_INVALID_POLICY (never overwritten).
    const truncClient = {
      directStore: { mode: 'direct', principal: 'human:alice' },
      fetch: async (url: string, init?: RequestInit) => {
        const payload = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
        if (url.endsWith('/api/v1/read')) {
          const id = ((payload['read'] as Record<string, Record<string, string>>)['Node']!)['id'];
          if (id === inboxNode.id) return mkJson(200, { result: { Node: inboxNode } });
          if (id === ab.PERMISSION_RULES_NODE_ID) {
            return mkJson(200, {
              body_truncated: true,
              result: { Node: { id, owner: 'human:owner', tags: [...ab.PERMISSION_RULES_TAGS], version: 4, body: { schema_version: 1, rules: [] } } },
            });
          }
          return mkJson(200, { result: { Node: null } });
        }
        throw new Error('must not commit over truncated policy node');
      },
    };
    const truncRes = await tp.respondThreadPrompt({
      prompt, action: prompt.actions[0]!, rule, permissions, client: truncClient, nowMs: NOW,
    });
    assert.equal(truncRes.ok, false);
    assert.equal(truncRes.status, 409);

    // Key-order-independent ruleSig dedupes `{ value, kind }` against `{ kind, value }`.
    const dedupCommits: Array<Record<string, unknown>> = [];
    const dedupClient = {
      directStore: { mode: 'direct', principal: 'human:alice' },
      fetch: async (url: string, init?: RequestInit) => {
        const payload = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
        if (url.endsWith('/api/v1/read')) {
          const id = ((payload['read'] as Record<string, Record<string, string>>)['Node']!)['id'];
          if (id === inboxNode.id) return mkJson(200, { result: { Node: inboxNode } });
          if (id === ab.PERMISSION_RULES_NODE_ID) {
            return mkJson(200, {
              result: {
                Node: {
                  id, owner: 'human:owner', tags: [...ab.PERMISSION_RULES_TAGS], version: 5,
                  body: {
                    schema_version: 1,
                    rules: [{
                      id: 'rule-old', effect: 'allow',
                      what: [{ value: 'two_way', kind: 'class' }],
                      where: [{ value: 'main', kind: 'channel' }],
                      when: { kind: 'always' }, created_at_ms: NOW - 10, created_by: 'human:owner',
                    }],
                  },
                },
              },
            });
          }
          return mkJson(200, { result: { Node: null } });
        }
        dedupCommits.push(payload);
        return mkJson(200, { head_seq: 43 });
      },
    };
    assert.equal((await tp.respondThreadPrompt({ prompt, action: prompt.actions[0]!, rule, permissions, client: dedupClient, nowMs: NOW })).ok, true);
    const dedupOps = dedupCommits[0]!['ops'] as Array<{ PutNode?: { id: string; body: { rules: unknown[] } } }>;
    assert.equal(dedupOps.find((o) => o.PutNode?.id === ab.PERMISSION_RULES_NODE_ID)?.PutNode?.body.rules.length, 1);
  });

  it('keeps KNOWN_SHELL_TOOL_NAMES in parity with packages/permissions/src/policy.rs, never escalates shell/ACP exact rules to Tool, and normalizes workspace paths', async () => {
    const { readFileSync } = await import('node:fs');
    const { resolve } = await import('node:path');
    const ab = await import('../../../permissions/ui/dist/index.js') as typeof import('../../../permissions/ui/index.js');

    // Parse all known shell tool literals straight from packages/permissions/src/policy.rs.
    const rs = readFileSync(resolve(HERE, '../../../../packages/permissions/src/policy.rs'), 'utf8');
    const fnMatch = /pub const KNOWN_SHELL_TOOL_NAMES:\s*&\[&str\]\s*=\s*&\[([\s\S]*?)\];/.exec(rs);
    assert.ok(fnMatch, 'expected KNOWN_SHELL_TOOL_NAMES in packages/permissions/src/policy.rs');
    const rustShellNames = [...fnMatch[1]!.matchAll(/"([^"]+)"/g)].map((m) => m[1]!);
    assert.ok(rustShellNames.length >= 16, `expected >= 16 Rust shell names, got ${rustShellNames.length}`);

    for (const tool of [...rustShellNames, 'acp_tool', 'ACP_TOOL', 'cargo test', 'Run cargo test', 'Run   cargo test  ']) {
      const p = { tool, command: 'cargo test', rawCommand: 'cargo test', sessionId: 's1' };
      assert.equal(ab.isShellPrompt(p), true, `expected shell prompt for tool=${JSON.stringify(tool)}`);
      const o = ab.buildPermissionScopeOptions(p);
      assert.equal(o.what[0]?.label, 'this cmd', `tool=${tool}`);
      assert.equal(o.what[1]?.label, 'cargo *', `tool=${tool}`);
      assert.equal(o.what[1]?.title, 'Single read-only or in-workspace commands only');
      for (const when of ['1h', 'session', 'always'] as const) {
        const res = ab.buildPermissionRule(p, { what: 'exact', where: 'everywhere', when }, NOW, 'op-sh');
        assert.equal(res.ok, true, `tool=${tool} when=${when}`);
        if (res.ok) {
          assert.deepEqual(res.rule?.what, [{ kind: 'shell_exact', value: 'cargo test' }], `must never emit Tool grant for ${tool}`);
        }
      }
    }

    // Unparseable shell / ACP cards (empty extracted command) fail closed instead of storing shell_exact:"bash" or tool:"acp_tool".
    for (const tool of ['bash', 'command_execution', 'acp_tool']) {
      const node = mkAcpPerm(`inb-empty-${tool}`, {
        thread_id: 'th-e',
        payload: { kind: 'permission', tool_name: tool, door: 'two_way', input_preview: {} },
      });
      const [p] = tp.matchThreadPermissionPrompts({ rootId: 'th-e', nodes: [node] });
      assert.ok(p);
      assert.equal(p.rawCommand, '');
      assert.equal(ab.buildPermissionScopeOptions(p).what.some((o) => o.key === 'prefix'), false);
      assert.equal(ab.buildPermissionRule(p, { what: 'exact', where: 'everywhere', when: 'always' }, NOW, 'op-e').ok, false, `tool=${tool}`);
    }

    // Non-shell tool labels exact as `this tool` and emits `{ kind: 'tool', value }`.
    const nonShell = { tool: 'read_file', command: '/tmp/a.txt', rawCommand: '/tmp/a.txt', sessionId: 's1' };
    assert.equal(ab.isShellPrompt(nonShell), false);
    assert.equal(ab.buildPermissionScopeOptions(nonShell).what[0]?.label, 'this tool');
    const nsRes = ab.buildPermissionRule(nonShell, { what: 'exact', where: 'everywhere', when: 'session' }, NOW, 'op-ns');
    assert.equal(nsRes.ok, true);
    if (nsRes.ok) assert.deepEqual(nsRes.rule?.what, [{ kind: 'tool', value: 'read_file' }]);

    // Workspace path normalization rejects root-equivalent paths and collapses `.`/`..`.
    for (const badWs of ['/', '/.', '/..', '/a/..', '/a/b/../..', 'relative/dir']) {
      const r = ab.buildPermissionRule({ ...nonShell, workspace: badWs }, { what: 'read', where: 'workspace', when: 'always' }, NOW, 'op-ws');
      assert.equal(r.ok, false, `expected reject for workspace=${badWs}`);
    }
    const normWs = ab.buildPermissionRule({ ...nonShell, workspace: '/tmp/a/./b/../repo/' }, { what: 'read', where: 'workspace', when: 'always' }, NOW, 'op-ws-ok');
    assert.equal(normWs.ok, true);
    if (normWs.ok) assert.deepEqual(normWs.rule?.where, [{ kind: 'workspace', value: '/tmp/a/repo' }]);
  });

  it('keeps srEl aria-live region outside auto-hidden .swarm-thread-prompts and falls back cleanly when permissions UI is disabled', async () => {
    const { signal } = await import('../../../../clients/web/core/reactive.ts');
    const permUi = await import('../../../permissions/ui/index.ts');

    class NodeEl extends EventTarget {
      tagName: string;
      ownerDocument: DocEl;
      className = '';
      dataset: Record<string, string> = {};
      attrs = new Map<string, string>();
      children: NodeEl[] = [];
      parentElement: NodeEl | null = null;
      hidden = false;
      disabled = false;
      loading = false;
      tabIndex = 0;
      scrollHeight = 400;
      clientHeight = 400;
      scrollTop = 0;
      clientWidth = 300;
      scrollWidth = 100;
      textContent = '';
      constructor(tag: string, doc: DocEl) { super(); this.tagName = tag.toUpperCase(); this.ownerDocument = doc; }
      get firstElementChild(): NodeEl | null { return this.children[0] ?? null; }
      setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      appendChild(c: NodeEl): NodeEl { c.remove(); c.parentElement = this; this.children.push(c); return c; }
      insertBefore(c: NodeEl, ref: NodeEl | null): NodeEl {
        c.remove();
        c.parentElement = this;
        const i = ref ? this.children.indexOf(ref) : -1;
        if (i >= 0) this.children.splice(i, 0, c);
        else this.children.push(c);
        return c;
      }
      append(...ns: Array<NodeEl | string>): void {
        for (const n of ns) { if (typeof n === 'string') this.textContent += n; else this.appendChild(n); }
      }
      replaceChildren(...ns: Array<NodeEl | string>): void {
        for (const c of this.children) c.parentElement = null;
        this.children = [];
        this.textContent = '';
        for (const n of ns) {
          if (typeof n === 'string') this.textContent += n;
          else { this.appendChild(n); this.textContent += n.textContent; }
        }
      }
      remove(): void {
        if (!this.parentElement) return;
        const i = this.parentElement.children.indexOf(this);
        if (i >= 0) this.parentElement.children.splice(i, 1);
        this.parentElement = null;
      }
      contains(target: NodeEl | null): boolean {
        let cur = target;
        while (cur) { if (cur === this) return true; cur = cur.parentElement; }
        return false;
      }
      querySelector(sel: string): NodeEl | null {
        const match = (e: NodeEl): boolean => {
          if (sel.startsWith('.')) return e.className.split(/\s+/).includes(sel.slice(1));
          const m = /^\[data-part="([^"]+)"\]$/.exec(sel);
          if (m) return e.dataset['part'] === m[1];
          const a = /^\[data-action="([^"]+)"\]$/.exec(sel);
          if (a) return e.dataset['action'] === a[1];
          return false;
        };
        for (const c of this.children) {
          if (match(c)) return c;
          const hit = c.querySelector(sel);
          if (hit) return hit;
        }
        return null;
      }
    }
    class FakeIo { observe() {} unobserve() {} disconnect() {} }
    class DocEl extends EventTarget {
      hidden = false;
      defaultView = { IntersectionObserver: FakeIo };
      createElement(tag: string): NodeEl { return new NodeEl(tag, this); }
    }

    const doc = new DocEl();
    const wrap = doc.createElement('div');
    wrap.className = 'swarm-thread';
    const feed = doc.createElement('imp-feed');
    const sc = doc.createElement('div');
    sc.className = 'imp-feed-scroll';
    const log = doc.createElement('div');
    log.className = 'imp-feed-log';
    sc.appendChild(log);
    feed.appendChild(sc);
    wrap.appendChild(feed);

    const ac = new AbortController();
    const prevIo = (globalThis as Record<string, unknown>)['IntersectionObserver'];
    (globalThis as Record<string, unknown>)['IntersectionObserver'] = FakeIo;
    try {
      const inboxSig = signal({ items: [] as NodeRecord[], loading: false, error: null });
      const emptySig = signal({ items: [] as NodeRecord[], loading: false, error: null });
      const threadIdSig = signal('th-sr');
      const viewModel = signal({
        open: true, missing: false, hydrating: false, rootId: 'th-sr', rootChannel: 'main',
        selfId: 'human:owner', replies: [], messagesById: new Map(),
      });
      const ctx = {
        signal: ac.signal,
        owner: undefined,
        state: {
          sync: signal({ phase: 'live', storeEpoch: 1 }),
          query: (spec: { tags?: string[] }) => (spec.tags?.includes('status:pending') ? inboxSig : emptySig),
        },
      };
      const ctrl = tp.bindThreadPrompts({
        doc: doc as unknown as Document,
        ctx: ctx as unknown as Parameters<typeof tp.bindThreadPrompts>[0]['ctx'],
        bus: { route: signal({}) } as unknown as Parameters<typeof tp.bindThreadPrompts>[0]['bus'],
        feed: feed as unknown as HTMLElement,
        getStoreId: () => 'default',
        now: () => NOW,
        previewStore: { version: signal(0) } as unknown as Parameters<typeof tp.bindThreadPrompts>[0]['previewStore'],
        actorsQuery: emptySig as unknown as Parameters<typeof tp.bindThreadPrompts>[0]['actorsQuery'],
        taskQuery: emptySig as unknown as Parameters<typeof tp.bindThreadPrompts>[0]['taskQuery'],
        threadIdSig,
        viewModel,
        preserveBottom: (fn) => { fn(); },
      });
      const el = ctrl.el as unknown as NodeEl;
      wrap.appendChild(el);
      const flush = async () => { for (let i = 0; i < 4; i++) await Promise.resolve(); };
      await flush();

      // Emit a new approval while pinned near bottom (sticky bar auto-hides, el.hidden === true).
      const node = mkAcpPerm('inb-sr-1', { thread_id: 'th-sr', channel: 'main', session_id: 's-sr' }, {
        withSessionOpt: 'always_allow', command: 'cargo test', version: 1,
      });
      inboxSig.value = { items: [node], loading: false, error: null };
      await flush();

      const sr = wrap.querySelector('.stp-sr');
      assert.ok(sr, 'expected .stp-sr mounted on thread wrapper');
      assert.equal(el.hidden, true, 'sticky .swarm-thread-prompts container auto-hides while inline card is visible');
      assert.equal(el.contains(sr), false, 'srEl must live outside .swarm-thread-prompts');
      assert.equal(sr.parentElement, wrap);
      assert.equal(sr.hidden, false);
      assert.equal(wrap.hidden, false);
      assert.equal(sr.getAttribute('role'), 'status');
      assert.equal(sr.getAttribute('aria-live'), 'polite');
      assert.equal(sr.textContent, 'lead · shell cargo test');

      // Without permissions UI provider: plain fallback buttons (no scope picker, allow-session visible).
      const card = log.querySelector('[data-part="thread-permission-card"]')!;
      assert.ok(card);
      assert.equal(card.querySelector('[data-action="toggle-scope"]'), null);
      assert.ok(card.querySelector('[data-action="allow-session"]'));

      // Registering permissions UI attaches the scope picker in place; disposing removes it cleanly.
      const disposePerm = permUi.registerPermissionsUi(doc as unknown as Document, ac.signal);
      await flush();
      assert.ok(card.querySelector('[data-action="toggle-scope"]'));
      assert.equal(card.querySelector('[data-action="allow-session"]'), null);
      disposePerm();
      await flush();
      assert.equal(card.querySelector('[data-action="toggle-scope"]'), null);
      assert.ok(card.querySelector('[data-action="allow-session"]'));

      ac.abort();
      assert.equal(sr.parentElement, null, 'srEl is removed on abort');
    } finally {
      ac.abort();
      if (prevIo === undefined) delete (globalThis as Record<string, unknown>)['IntersectionObserver'];
      else (globalThis as Record<string, unknown>)['IntersectionObserver'] = prevIo;
    }
  });
});
