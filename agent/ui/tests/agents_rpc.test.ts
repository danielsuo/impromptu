// Behavioral unit tests for agent/ui Direct-Store command RPCs and legacy HTTP
// interaction reply transport (exact payloads, doors, one-way approvals, guards,
// optimistic inbox resolution, and error propagation).

import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {existsSync} from 'node:fs';
import {registerHooks} from 'node:module';
import {dirname, extname, resolve} from 'node:path';
import {describe, it} from 'node:test';
import {fileURLToPath, pathToFileURL} from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const AGENTS_UI = resolve(HERE, '..');
const REPO_ROOT = resolve(AGENTS_UI, '..', '..');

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

const g = globalThis as Record<string, unknown>;
if (typeof g['Element'] !== 'function') g['Element'] = class {};
if (typeof g['HTMLElement'] !== 'function') g['HTMLElement'] = class extends (g['Element'] as new () => object) {};
if (!g['customElements']) {
  const defs = new Map<string, unknown>();
  g['customElements'] = {
    get: (k: string) => defs.get(k),
    define: (k: string, v: unknown) => { defs.set(k, v); },
  };
}

const modelMod = await import(pathToFileURL(resolve(AGENTS_UI, 'agents_model.ts')).href);
const panelMod = await import(pathToFileURL(resolve(AGENTS_UI, 'agents_panel.ts')).href);
const { createImpClient } = await import(pathToFileURL(resolve(REPO_ROOT, 'clients/web/core/host/client.ts')).href);

function canonicalJson(v: unknown): string {
  if (v === null || typeof v !== 'object') return JSON.stringify(v);
  if (Array.isArray(v)) return `[${v.map(canonicalJson).join(',')}]`;
  const rec = v as Record<string, unknown>;
  const keys = Object.keys(rec).filter((k) => rec[k] !== undefined).sort();
  return `{${keys.map((k) => `${JSON.stringify(k)}:${canonicalJson(rec[k])}`).join(',')}}`;
}

function sha256Hex(v: unknown): string {
  return createHash('sha256').update(canonicalJson(v)).digest('hex');
}

function jsonResp(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });
}

interface RecordedCommit {
  readonly client_op_id: string;
  readonly preconditions: ReadonlyArray<Record<string, unknown>>;
  readonly ops: ReadonlyArray<Record<string, unknown>>;
}

interface PutNodePayload {
  readonly id: string;
  readonly tags: readonly string[];
  readonly body: Record<string, unknown>;
}

function extractPutNodes(commit: RecordedCommit): PutNodePayload[] {
  const out: PutNodePayload[] = [];
  for (const op of commit.ops) {
    if ('PutNode' in op && op['PutNode']) out.push(op['PutNode'] as PutNodePayload);
  }
  return out;
}

function extractCommand(commit: RecordedCommit): {
  readonly cmd: PutNodePayload;
  readonly approval?: PutNodePayload;
} {
  const puts = extractPutNodes(commit);
  const cmd = puts.find((p) => p.tags.includes('command') || p.id.startsWith('cmd:'));
  assert.ok(cmd, `expected command PutNode in commit: ${JSON.stringify(commit.ops)}`);
  const approval = puts.find((p) => p.tags.includes('approval') || p.id.startsWith('approval:'));
  return approval ? { cmd, approval } : { cmd };
}

describe('agent/ui Direct-Store & HTTP RPC action contracts', () => {
  it('dispatches all plugin, secret, auth, session, quota-wake, and interaction Direct-Store commands with exact payloads, doors, guards & errors', async () => {
    const urls: string[] = [];
    const commits: RecordedCommit[] = [];
    let seq = 10;
    let failNextCommit: { readonly status: number; readonly code: string; readonly error: string } | null = null;
    const nodes = new Map<string, Record<string, unknown>>([
      ['s1', {
        id: 's1',
        owner: 'agent:agents',
        tags: ['agent_session', 'status:ready'],
        body: { session_id: 's1', agent_id: 'codex', runtime_id: 'codex', status: 'ready' },
        version: 3,
        updated_at: 2000,
      }],
      ['inbox:i1', {
        id: 'inbox:i1',
        owner: 'agent:agents',
        tags: ['inbox', 'status:open'],
        body: { interaction_id: 'i1', session_id: 's1', agent_id: 'codex', runtime_id: 'codex' },
        version: 2,
        updated_at: 1500,
      }],
      ['plugin_auth_session:codex', {
        id: 'plugin_auth_session:codex',
        owner: 'agent:agents',
        tags: ['plugin_auth_session'],
        body: {
          session: {
            session_id: 'auth-1',
            plugin: 'codex',
            action: 'login',
            effective_action: 'login',
            state: 'succeeded',
          },
        },
        version: 1,
        updated_at: 1800,
      }],
      ['plugin_setup:codex', {
        id: 'plugin_setup:codex',
        owner: 'agent:agents',
        tags: ['plugin_setup'],
        body: { plugin: 'codex', state: 'ready', summary: 'Ready' },
        version: 1,
        updated_at: 1800,
      }],
    ]);

    const client = createImpClient({
      baseUrl: '',
      fetch: async (input: string | URL | Request, init?: RequestInit) => {
        const url = String(input);
        urls.push(url);
        const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as Record<string, unknown>) : {};
        if (url === '/stores/s1/api/v1/read') {
          const read = (body['read'] ?? {}) as Record<string, unknown>;
          if ('Node' in read) {
            const id = String((read['Node'] as Record<string, unknown>)['id'] ?? '');
            return jsonResp({ result: { Node: nodes.get(id) ?? null } });
          }
          return jsonResp({ result: { TableRows: [] } });
        }
        if (url === '/stores/s1/api/v1/commit') {
          if (failNextCommit) {
            const f = failNextCommit;
            failNextCommit = null;
            return jsonResp({ ok: false, code: f.code, error: f.error }, f.status);
          }
          commits.push({
            client_op_id: String(body['client_op_id'] ?? ''),
            preconditions: (body['preconditions'] ?? []) as ReadonlyArray<Record<string, unknown>>,
            ops: (body['ops'] ?? []) as ReadonlyArray<Record<string, unknown>>,
          });
          seq += 1;
          return jsonResp({ head_seq: seq, deduped: false });
        }
        return jsonResp({ error: `unexpected ${url}` }, 404);
      },
    });

    const tr = panelMod.createDirectAgentsTransport(client, {
      storeId: 's1',
      storeBaseUrl: '/stores/s1',
      principal: 'human:alice',
    });

    // 1. plugin.toggle: TablePatch followed by two_way command.
    await tr.togglePlugin('codex', false);
    assert.deepEqual(commits.at(-2)?.ops[0], {
      TablePatch: { table: 'plugins', pk: { Text: 'codex' }, fields: { enabled: { Bool: false } } },
    });
    const toggle = extractCommand(commits.at(-1)!);
    assert.equal(toggle.cmd.body['op'], 'plugin.toggle');
    assert.equal(toggle.cmd.body['door'], 'two_way');
    assert.deepEqual(toggle.cmd.body['params'], { plugin: 'codex', enabled: false });
    assert.equal(toggle.approval, undefined);

    // 2. plugin.setup.uninstall: confirmation guard + one_way approval hash.
    const beforeUninstall = commits.length;
    await assert.rejects(
      () => tr.uninstallBinary('codex', { binary: 'codex', confirmed: false }),
      (err: unknown) => err instanceof modelMod.AgentsApiError && err.status === 400 && err.code === 'E_CONFIRM_REQUIRED',
    );
    assert.equal(commits.length, beforeUninstall);
    const uninstallParams = { plugin: 'codex', binary: 'codex', recipe_id: 'npm', confirmed: true };
    const uninstallRes = await tr.uninstallBinary('codex', { binary: 'codex', recipe_id: 'npm', confirmed: true });
    const uninstall = extractCommand(commits.at(-1)!);
    assert.equal(uninstall.cmd.body['op'], 'plugin.setup.uninstall');
    assert.equal(uninstall.cmd.body['door'], 'one_way');
    assert.deepEqual(uninstall.cmd.body['params'], uninstallParams);
    assert.equal(uninstall.approval?.body['op'], 'plugin.setup.uninstall');
    assert.equal(uninstall.approval?.body['params_sha256'], sha256Hex(uninstallParams));
    assert.deepEqual(uninstallRes, { ok: true, executed: true, command: uninstall.cmd.id });

    // 3. plugin.secret.grant: blocks plaintext & ungranted writes; grants existing.
    const beforeSecret = commits.length;
    await assert.rejects(
      () => tr.putSecret('codex', { key: 'OPENAI_API_KEY', value: 'sk-never-store' }),
      (err: unknown) => err instanceof modelMod.AgentsApiError && err.status === 403 && err.code === 'E_DIRECT_STORE_SECRET_FORBIDDEN',
    );
    await assert.rejects(
      () => tr.putSecret('codex', { key: 'OPENAI_API_KEY', grant_existing: false }),
      (err: unknown) => err instanceof modelMod.AgentsApiError && err.status === 400 && err.code === 'E_INVALID_SECRET_OP',
    );
    assert.equal(commits.length, beforeSecret);
    const grantRes = await tr.putSecret('codex', { key: 'OPENAI_API_KEY', global: true, grant_existing: true });
    assert.deepEqual(grantRes, { ok: true, plugin: 'codex', key: 'OPENAI_API_KEY', present: true });
    const grant = extractCommand(commits.at(-1)!);
    assert.equal(grant.cmd.body['op'], 'plugin.secret.grant');
    assert.equal(grant.cmd.body['door'], 'two_way');
    assert.deepEqual(grant.cmd.body['params'], {
      plugin: 'codex',
      key: 'OPENAI_API_KEY',
      global: true,
      grant_existing: true,
    });

    // 4. plugin.secret.delete: one_way approval + default/explicit global flag.
    const delParams = { plugin: 'codex', key: 'OPENAI_API_KEY', global: true };
    const delRes = await tr.deleteSecret('codex', 'OPENAI_API_KEY', true);
    assert.deepEqual(delRes, { ok: true, plugin: 'codex', key: 'OPENAI_API_KEY', present: false });
    const del = extractCommand(commits.at(-1)!);
    assert.equal(del.cmd.body['op'], 'plugin.secret.delete');
    assert.equal(del.cmd.body['door'], 'one_way');
    assert.deepEqual(del.cmd.body['params'], delParams);
    assert.equal(del.approval?.body['params_sha256'], sha256Hex(delParams));

    // 5. plugin.setup.auth.status: refresh=false emits 0 commits; refresh=true emits read cmd.
    const beforeAuth = commits.length;
    const cachedAuth = await tr.getAuthStatus('codex', false);
    assert.equal(commits.length, beforeAuth);
    assert.equal(cachedAuth.ok, true);
    assert.equal(cachedAuth.session?.session_id, 'auth-1');
    assert.equal(cachedAuth.setup?.state, 'ready');
    const refreshedAuth = await tr.getAuthStatus('codex', true);
    assert.equal(refreshedAuth.session?.state, 'succeeded');
    const authStatus = extractCommand(commits.at(-1)!);
    assert.equal(authStatus.cmd.body['op'], 'plugin.setup.auth.status');
    assert.equal(authStatus.cmd.body['door'], 'read');
    assert.deepEqual(authStatus.cmd.body['params'], { plugin: 'codex' });

    // 6. plugin.credential_mode.set
    await tr.setCredentialMode('codex', 'api_key');
    const credMode = extractCommand(commits.at(-1)!);
    assert.equal(credMode.cmd.body['op'], 'plugin.credential_mode.set');
    assert.equal(credMode.cmd.body['door'], 'two_way');
    assert.deepEqual(credMode.cmd.body['params'], { plugin: 'codex', mode: 'api_key' });

    // 7. session.turn_start (with and without model_override)
    const turnRes = await tr.startTurn('s1', 'Run tests', 'gpt-5');
    const turnStart = extractCommand(commits.at(-1)!);
    assert.equal(turnStart.cmd.body['op'], 'session.turn_start');
    assert.equal(turnStart.cmd.body['door'], 'two_way');
    assert.deepEqual(turnStart.cmd.body['params'], {
      session_id: 's1',
      prompt: 'Run tests',
      model_override: 'gpt-5',
    });
    assert.deepEqual(turnRes, { turn_id: turnStart.cmd.id });
    await tr.startTurn('s1', 'Continue');
    assert.deepEqual(extractCommand(commits.at(-1)!).cmd.body['params'], {
      session_id: 's1',
      prompt: 'Continue',
    });

    // 8. session.turn_steer (with and without turn_id)
    await tr.steerTurn('s1', 'Focus on unit tests', 't-1');
    const steer = extractCommand(commits.at(-1)!);
    assert.equal(steer.cmd.body['op'], 'session.turn_steer');
    assert.equal(steer.cmd.body['door'], 'two_way');
    assert.deepEqual(steer.cmd.body['params'], {
      session_id: 's1',
      prompt: 'Focus on unit tests',
      turn_id: 't-1',
    });
    await tr.steerTurn('s1', 'Keep going');
    assert.deepEqual(extractCommand(commits.at(-1)!).cmd.body['params'], {
      session_id: 's1',
      prompt: 'Keep going',
    });

    // 9. session.turn_cancel (existing node mapped + missing node fallback)
    const cancelledExisting = await tr.cancelTurn('s1', 'user_stop');
    assert.equal(cancelledExisting.session_id, 's1');
    assert.equal(cancelledExisting.status, 'ready');
    const cancel = extractCommand(commits.at(-1)!);
    assert.equal(cancel.cmd.body['op'], 'session.turn_cancel');
    assert.equal(cancel.cmd.body['door'], 'two_way');
    assert.deepEqual(cancel.cmd.body['params'], { session_id: 's1', reason: 'user_stop' });
    const cancelledMissing = await tr.cancelTurn('s-missing');
    assert.equal(cancelledMissing.status, 'interrupted');
    assert.deepEqual(extractCommand(commits.at(-1)!).cmd.body['params'], { session_id: 's-missing' });

    // 10. session.revert (one_way approval + fallback & existing node)
    const revParams = { session_id: 's-missing', checkpoint_id: 'cp-7' };
    const revMissing = await tr.revertSession('s-missing', 'cp-7');
    assert.equal(revMissing.ok, true);
    assert.equal(revMissing.session.reverted_to_checkpoint, 'cp-7');
    assert.deepEqual(revMissing.checkpoint, { checkpoint_id: 'cp-7' });
    const revert = extractCommand(commits.at(-1)!);
    assert.equal(revert.cmd.body['op'], 'session.revert');
    assert.equal(revert.cmd.body['door'], 'one_way');
    assert.deepEqual(revert.cmd.body['params'], revParams);
    assert.equal(revert.approval?.body['params_sha256'], sha256Hex(revParams));
    const revExisting = await tr.revertSession('s1', 'cp-8');
    assert.equal(revExisting.session.runtime_id, 'codex');

    // 11. session.close (one_way approval)
    const closeParams = { session_id: 's1' };
    const closed = await tr.closeSession('s1');
    assert.deepEqual(closed, { session_id: 's1', agent_id: '', runtime_id: '', status: 'closed' });
    const close = extractCommand(commits.at(-1)!);
    assert.equal(close.cmd.body['op'], 'session.close');
    assert.equal(close.cmd.body['door'], 'one_way');
    assert.deepEqual(close.cmd.body['params'], closeParams);
    assert.equal(close.approval?.body['params_sha256'], sha256Hex(closeParams));

    // 12. quota_wake.cancel
    assert.equal(await tr.cancelQuotaWake('s1'), 1);
    const wake = extractCommand(commits.at(-1)!);
    assert.equal(wake.cmd.body['op'], 'quota_wake.cancel');
    assert.equal(wake.cmd.body['door'], 'two_way');
    assert.deepEqual(wake.cmd.body['params'], { session_id: 's1' });

    // 13. interaction.reply (optimistic inbox PutNode with NodeVersion + command, and missing inbox)
    const decision = { interaction_id: 'i1', verdict: 'allow_once', reason: 'verified' };
    await tr.replyInteraction('i1', decision);
    const inboxCommit = commits.at(-2)!;
    assert.deepEqual(inboxCommit.preconditions, [{ NodeVersion: { id: 'inbox:i1', expected: 2 } }]);
    const inboxPut = extractPutNodes(inboxCommit)[0]!;
    assert.equal(inboxPut.id, 'inbox:i1');
    assert.deepEqual(inboxPut.tags, ['inbox', 'status:resolved']);
    assert.equal(inboxPut.body['resolved'], true);
    assert.equal(inboxPut.body['verdict'], 'allow_once');
    assert.equal(inboxPut.body['reason'], 'verified');
    const reply = extractCommand(commits.at(-1)!);
    assert.equal(reply.cmd.body['op'], 'interaction.reply');
    assert.equal(reply.cmd.body['door'], 'two_way');
    assert.deepEqual(reply.cmd.body['params'], { interaction_id: 'i1', decision });

    const beforeMissingReply = commits.length;
    await tr.replyInteraction('i-missing', { interaction_id: 'i-missing', verdict: 'deny' });
    assert.equal(commits.length, beforeMissingReply + 1);
    assert.equal(extractCommand(commits.at(-1)!).cmd.body['op'], 'interaction.reply');

    // Error propagation on Direct-Store commit failures.
    for (const invoke of [
      () => tr.togglePlugin('codex', true),
      () => tr.setCredentialMode('codex', 'cli_login'),
      () => tr.startTurn('s1', 'fail'),
      () => tr.cancelQuotaWake('s1'),
      () => tr.closeSession('s1'),
      () => tr.replyInteraction('i-missing', { interaction_id: 'i-missing', verdict: 'deny' }),
    ]) {
      failNextCommit = { status: 409, code: 'E_CONFLICT', error: 'stale commit' };
      await assert.rejects(
        invoke,
        (err: unknown) => err instanceof modelMod.AgentsApiError && err.status === 409 && err.code === 'E_CONFLICT',
      );
    }

    // Zero legacy HTTP endpoints hit in Direct-Store mode.
    assert.equal(
      urls.some((u) => u.startsWith('/api/agents') || u.startsWith('/api/plugins') || u.startsWith('/api/settings')),
      false,
    );
  });

  it('posts legacy HTTP /api/agents/interactions/:id/reply with URL encoding and propagates errors', async () => {
    const reqs: Array<{ readonly url: string; readonly method: string; readonly body: unknown }> = [];
    let failStatus = 0;
    const httpClient = createImpClient({
      baseUrl: '',
      fetch: async (input: string | URL | Request, init?: RequestInit) => {
        const url = String(input);
        const method = (init?.method ?? 'GET').toUpperCase();
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) : undefined;
        reqs.push({ url, method, body });
        if (failStatus) {
          return jsonResp({ ok: false, code: 'E_INTERACTION_GONE', error: 'already resolved' }, failStatus);
        }
        return jsonResp({ ok: true });
      },
    });

    const tr = modelMod.createHttpAgentsTransport(httpClient, { directStore: false });
    const d1 = { interaction_id: 'int-1', verdict: 'allow_once', reason: 'safe' };
    await tr.replyInteraction('int-1', d1);
    assert.deepEqual(reqs.at(-1), {
      url: '/api/agents/interactions/int-1/reply',
      method: 'POST',
      body: d1,
    });

    const d2 = { interaction_id: 'int/2?x=1', verdict: 'deny', reason: 'unsafe' };
    await tr.replyInteraction('int/2?x=1', d2);
    assert.deepEqual(reqs.at(-1), {
      url: '/api/agents/interactions/int%2F2%3Fx%3D1/reply',
      method: 'POST',
      body: d2,
    });

    failStatus = 500;
    await assert.rejects(
      () => tr.replyInteraction('int-1', d1),
      (err: unknown) => err instanceof modelMod.AgentsApiError && err.status === 500 && err.code === 'E_INTERACTION_GONE',
    );
  });
});
