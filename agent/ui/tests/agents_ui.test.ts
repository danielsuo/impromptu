// Behavioral unit tests for `agent/ui/` models, write-only secret transport, unified
// `effective_bucket_key` quota pills, inline interaction decisions, and SSE tape coalescing.

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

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

const mod = await import('../agents_model.ts');
const { createImpClient } = await import('@imp/core/host/client');

describe('agent/ui behavioral model & transport', () => {
  it('maps all 6 PluginSetupState variants and distinguishes opt-in disabled runtimes', () => {
    const readyOn = mod.setupStateMeta('ready', true);
    assert.equal(readyOn.label, 'Ready');
    assert.equal(readyOn.tone, 'ok');
    assert.equal(readyOn.needsAttention, false);
    assert.equal(readyOn.optInDisabled, false);

    const readyOff = mod.setupStateMeta('ready', false);
    assert.equal(readyOff.tone, 'neutral');
    assert.equal(readyOff.optInDisabled, true);

    for (const [state, label, tone] of [
      ['needs_binary', 'Needs CLI', 'warn'],
      ['outdated', 'Outdated CLI', 'warn'],
      ['needs_auth', 'Needs Auth', 'warn'],
      ['needs_secret', 'Needs API Key', 'warn'],
      ['error', 'Setup Error', 'danger'],
    ] as const) {
      const m = mod.setupStateMeta(state, false);
      assert.equal(m.label, label);
      assert.equal(m.tone, tone);
      assert.equal(m.needsAttention, true);
      assert.equal(m.optInDisabled, true);
    }
  });

  it('formats verified reset_at_ms countdowns and never fabricates one when absent', () => {
    const now = 1_700_000_000_000;
    assert.equal(mod.formatResetCountdown(null, now), null);
    assert.equal(mod.formatResetCountdown(undefined, now), null);
    assert.equal(mod.formatResetCountdown(0, now), null);
    assert.equal(mod.formatResetCountdown(Number.NaN, now), null);
    assert.equal(mod.formatResetCountdown(now - 500, now), 'due now');
    assert.equal(mod.formatResetCountdown(now + 42_000, now), '42s');
    assert.equal(mod.formatResetCountdown(now + (14 * 60 + 5) * 1000, now), '14m 5s');
    assert.equal(mod.formatResetCountdown(now + (2 * 3600 + 18 * 60) * 1000, now), '2h 18m');
    assert.equal(mod.formatResetCountdown(now + (27 * 3600) * 1000, now), '1d 3h');
  });

  it('merges effective_bucket_key quota pills with reset_at_ms auto-resume and no-reset buckets', () => {
    const now = 1_700_000_000_000;
    const pills = mod.mergeQuotaPills(
      {
        ok: true,
        now_ms: now,
        total_events: 4,
        billed_usd: 1.25,
        shadow_usd: 3.4,
        buckets: [
          {
            effective_bucket_key: 'anthropic:subscription:acct_9f21a0',
            is_subscription: true,
            event_count: 2,
            totals: { uncached_input_tokens: 12_000, cache_read_tokens: 48_000, output_tokens: 4_000 },
            billed_usd: 0,
            shadow_usd: 3.4,
          },
          {
            effective_bucket_key: 'openai:api_key:fp8_12ab34cd',
            is_subscription: false,
            event_count: 2,
            totals: { uncached_input_tokens: 8_000, output_tokens: 2_500 },
            billed_usd: 1.25,
            shadow_usd: 0,
          },
          {
            effective_bucket_key: 'google:oauth:unknown_window',
            is_subscription: true,
            event_count: 1,
            totals: { total_tokens: 5_000 },
            billed_usd: 0,
            shadow_usd: 0,
          },
        ],
        quota_profiles: [],
        quota_snapshots: [
          {
            id: 's1',
            bucket_key: 'anthropic:subscription:acct_9f21a0',
            constraint_id: 'five_hour',
            ts_ms: now - 1_000,
            remaining_fraction: 0,
            reset_at_ms: now + 900_000,
            errors_429: 2,
          },
          {
            id: 's2',
            bucket_key: 'openai:api_key:fp8_12ab34cd',
            constraint_id: 'rpm',
            ts_ms: now - 500,
            remaining_fraction: 0.72,
            errors_429: 0,
          },
          {
            id: 's3',
            bucket_key: 'google:oauth:unknown_window',
            constraint_id: 'daily',
            ts_ms: now - 500,
            errors_429: 1,
          },
        ],
        quota_wakes: [
          {
            trigger_id: 'trig-1',
            session_id: 'sess-1',
            effective_bucket_key: 'anthropic:subscription:acct_9f21a0',
            constraint_id: 'five_hour',
            reset_at_ms: now + 900_000,
            jitter_ms: 3_000,
            wake_at_ms: now + 903_000,
            attempt: 1,
            attempts_used: 0,
            max_retries: 3,
            status: 'active',
          },
        ],
      },
      now,
    );

    assert.equal(pills.length, 3);
    const claude = pills.find((p) => p.bucketKey.startsWith('anthropic:'));
    assert.ok(claude);
    assert.equal(claude.tone, 'danger');
    assert.equal(claude.exhausted, true);
    assert.equal(claude.resetCountdown, '15m');
    assert.equal(claude.activeWake?.attempt, 1);
    assert.equal(claude.activeWake?.max_retries, 3);
    assert.equal(claude.wakeCountdown, '15m 3s');

    const noReset = pills.find((p) => p.bucketKey.startsWith('google:'));
    assert.ok(noReset);
    assert.equal(noReset.exhausted, true);
    assert.equal(noReset.resetAtMs, null);
    assert.equal(noReset.resetCountdown, null, 'must never fabricate countdown without reset_at_ms');
    assert.equal(noReset.activeWake, null);

    const codex = pills.find((p) => p.bucketKey.startsWith('openai:'));
    assert.ok(codex);
    assert.equal(codex.tone, 'ok');
    assert.equal(codex.remainingPct, 72);
    assert.equal(codex.totalTokens, 10_500);
    assert.equal(codex.billedUsd, 1.25);
  });

  it('builds fail-closed Permission, AskUserQuestion, and MCP Elicitation decisions', () => {
    assert.deepEqual(mod.buildPermissionDecision('i-1', 'allow_once'), {
      interaction_id: 'i-1',
      verdict: 'allow_once',
    });
    assert.deepEqual(mod.buildPermissionDecision('i-1', 'always_allow', ' trusted '), {
      interaction_id: 'i-1',
      verdict: 'always_allow',
      reason: 'trusted',
    });
    assert.deepEqual(mod.buildPermissionDecision('i-1', 'deny', 'outside scope'), {
      interaction_id: 'i-1',
      verdict: 'deny',
      reason: 'outside scope',
    });

    const qs = [
      {
        id: 'env',
        prompt: 'Target environment?',
        options: [
          { id: 'staging', label: 'Staging' },
          { id: 'prod', label: 'Production' },
        ],
      },
    ];
    assert.throws(() => mod.buildQuestionDecision('i-2', qs, {}, {}), /Answer required/);
    assert.deepEqual(mod.buildQuestionDecision('i-2', qs, { env: ['staging'] }, {}), {
      interaction_id: 'i-2',
      verdict: 'answer',
      answers: { env: ['staging'] },
    });

    const fields = mod.extractElicitationFields({
      type: 'object',
      required: ['repo', 'retries'],
      properties: {
        repo: { type: 'string', title: 'Repository' },
        retries: { type: 'integer', title: 'Retries' },
        dry_run: { type: 'boolean', title: 'Dry run' },
        tier: { type: 'string', title: 'Tier', enum: ['fast', 'thorough'] },
      },
    });
    assert.equal(fields.length, 4);
    assert.throws(
      () => mod.buildElicitationDecision('i-3', 'accept', fields, { repo: 'impromptu' }),
      /Retries.*required/,
    );
    assert.throws(
      () => mod.buildElicitationDecision('i-3', 'accept', fields, { repo: 'impromptu', retries: '1.5' }),
      /integer/,
    );
    assert.deepEqual(
      mod.buildElicitationDecision('i-3', 'accept', fields, {
        repo: 'impromptu',
        retries: '2',
        dry_run: true,
        tier: 'fast',
      }),
      {
        interaction_id: 'i-3',
        verdict: 'accept',
        content: { repo: 'impromptu', retries: 2, dry_run: true, tier: 'fast' },
      },
    );
    assert.deepEqual(mod.buildElicitationDecision('i-3', 'decline', fields, {}), {
      interaction_id: 'i-3',
      verdict: 'decline',
    });
  });

  it('enforces write-only secret PUT/DELETE transport with zero GET secret reads', async () => {
    assert.throws(() => mod.buildSecretWriteRequest('ANTHROPIC_API_KEY', '   '), /Enter a value/);
    assert.deepEqual(
      mod.buildSecretWriteRequest('OPENAI_API_KEY', '', { grantExisting: true }),
      { key: 'OPENAI_API_KEY', global: true, grant_existing: true, confirmed: true },
    );

    const calls: Array<{ method: string; url: string; body: string | null }> = [];
    const client = createImpClient({
      baseUrl: 'http://127.0.0.1:7700',
      fetch: (async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        const body = typeof init?.body === 'string' ? init.body : null;
        calls.push({ method, url, body });
        return new Response(
          JSON.stringify({ ok: true, plugin: 'claude', key: 'ANTHROPIC_API_KEY', present: true, fingerprint: 'a1b2c3d4' }),
          { status: 200, headers: { 'content-type': 'application/json', 'cache-control': 'no-store' } },
        );
      }) as typeof fetch,
    });
    const transport = mod.createHttpAgentsTransport(client);
    const res = await transport.putSecret(
      'claude',
      mod.buildSecretWriteRequest('ANTHROPIC_API_KEY', 'sk-ant-test-only'),
    );
    assert.equal(res.present, true);
    assert.equal(res.fingerprint, 'a1b2c3d4');
    assert.equal('value' in res, false);
    await transport.deleteSecret('claude', 'ANTHROPIC_API_KEY');
    assert.equal(calls.length, 2);
    assert.equal(calls[0]?.method, 'PUT');
    assert.ok(calls[0]?.url.endsWith('/api/plugins/claude/secrets'));
    assert.equal(calls[1]?.method, 'DELETE');
    assert.ok(calls[1]?.url.endsWith('/api/plugins/claude/secrets?key=ANTHROPIC_API_KEY'));
    assert.equal(
      calls.some((c) => c.method === 'GET' && c.url.includes('/secrets')),
      false,
      'transport must never perform GET on /secrets',
    );
  });

  it('supports dual-track CLI login/device-code/cancel/logout, per-track verify, and credential_mode PATCH transport', async () => {
    const calls: Array<{ method: string; url: string; body: string | null }> = [];
    const client = createImpClient({
      baseUrl: 'http://127.0.0.1:7700',
      fetch: (async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        const body = typeof init?.body === 'string' ? init.body : null;
        calls.push({ method, url, body });
        if (url.includes('/api/settings') && method === 'GET') {
          return new Response(JSON.stringify({ file: { baseHash: 'bh-9' }, values: {} }), {
            status: 200,
            headers: { 'content-type': 'application/json' },
          });
        }
        return new Response(
          JSON.stringify({ ok: true, plugin: 'codex', status: 'verified', latency_ms: 12, message: 'ok', checks: [] }),
          { status: 200, headers: { 'content-type': 'application/json', 'cache-control': 'no-store' } },
        );
      }) as typeof fetch,
    });
    const transport = mod.createHttpAgentsTransport(client);
    await transport.startAuth!('codex', { action: 'device_login', confirmed: true });
    await transport.getAuthStatus!('codex');
    await transport.cancelAuth!('codex', 'auth-7');
    await transport.verifySetup!('codex', { target: 'both' });
    await transport.setCredentialMode!('codex', 'api_key');

    assert.equal(calls.length, 6);
    assert.equal(calls[0]?.method, 'POST');
    assert.ok(calls[0]?.url.endsWith('/api/plugins/codex/setup/auth'));
    assert.equal(calls[0]?.body, '{"action":"device_login","confirmed":true}');
    assert.equal(calls[1]?.method, 'GET');
    assert.ok(calls[1]?.url.endsWith('/api/plugins/codex/setup/auth'));
    assert.equal(calls[2]?.method, 'POST');
    assert.ok(calls[2]?.url.endsWith('/api/plugins/codex/setup/auth/cancel'));
    assert.equal(calls[2]?.body, '{"confirmed":true,"session_id":"auth-7"}');
    assert.equal(calls[3]?.method, 'POST');
    assert.ok(calls[3]?.url.endsWith('/api/plugins/codex/setup/verify'));
    assert.equal(calls[3]?.body, '{"target":"both"}');
    assert.equal(calls[4]?.method, 'GET');
    assert.ok(calls[4]?.url.endsWith('/api/settings?view=values'));
    assert.equal(calls[5]?.method, 'PATCH');
    assert.ok(calls[5]?.url.endsWith('/api/settings'));
    const patchBody = JSON.parse(calls[5]!.body!) as { baseHash: string; ops: unknown[] };
    assert.equal(patchBody.baseHash, 'bh-9');
    assert.deepEqual(patchBody.ops, [{ op: 'set', path: 'plugins.codex.credential_mode', value: 'api_key' }]);

    assert.equal(mod.safeHttpsUrl('https://auth.example.com/device'), 'https://auth.example.com/device');
    assert.equal(mod.safeHttpsUrl('http://auth.example.com/device'), null);
    assert.equal(mod.safeHttpsUrl('javascript:alert(1)'), null);
    assert.equal(mod.safeHttpsUrl('https://u:p@auth.example.com/device'), null);

    const dual = mod.resolveDualTrack({
      plugin: 'codex',
      enabled: true,
      has_setup: true,
      state: 'ready',
      badge: 'Ready',
      summary: 'Ready',
      cli_access: { declared: true, authenticated: true, has_login: true, has_device_login: true, has_logout: true },
      api_access: { declared: true, configured: true, configured_keys: ['OPENAI_API_KEY'], backends: ['keychain'], has_stored_key: true },
      both_configured: true,
      credential_mode: 'cli_login',
      effective_access: 'cli_login',
      checked_at_ms: 1,
    });
    assert.equal(dual.both_configured, true);
    assert.equal(dual.effective_access, 'cli_login');
    assert.equal(mod.dualTrackBadgeMeta(dual, 'ready', true).label, 'CLI + API ready');
  });

  it('deduplicates monotonic SSE tape envelopes and surfaces structured revert errors', async () => {
    const merged = mod.mergeTapeEnvelopes(
      [
        { seq: 1, session_id: 's1', runtime_id: 'claude', origin: 'claude', ts_ms: 10, event: { kind: 'message_delta', role: 'assistant', delta: 'Hello ' } },
      ],
      [
        { seq: 1, session_id: 's1', runtime_id: 'claude', origin: 'claude', ts_ms: 10, event: { kind: 'message_delta', role: 'assistant', delta: 'Hello ' } },
        { seq: 2, session_id: 's1', runtime_id: 'claude', origin: 'claude', ts_ms: 12, event: { kind: 'message_delta', role: 'assistant', delta: 'world!' } },
        { seq: 3, session_id: 's1', runtime_id: 'claude', origin: 'claude', ts_ms: 20, event: { kind: 'turn_completed', turn_id: 't1', status: 'completed' } },
      ],
    );
    assert.equal(merged.length, 3);
    const summary = mod.summarizeTape(merged);
    assert.equal(summary.length, 2);
    assert.equal(summary[0]?.body, 'Hello world!');
    assert.equal(summary[1]?.badge, 'Turn completed');

    // All 8 canonical Rust SessionStatus variants map distinctly (none fall through to green Ready).
    assert.deepEqual(mod.sessionStatusMeta('creating'), { label: 'Creating', tone: 'accent' });
    assert.deepEqual(mod.sessionStatusMeta('ready'), { label: 'Ready', tone: 'ok' });
    assert.deepEqual(mod.sessionStatusMeta('running'), { label: 'Running', tone: 'accent' });
    assert.deepEqual(mod.sessionStatusMeta('waiting_interaction'), { label: 'Needs Input', tone: 'warn' });
    assert.deepEqual(mod.sessionStatusMeta('interrupted'), { label: 'Interrupted', tone: 'info' });
    assert.deepEqual(mod.sessionStatusMeta('disconnected'), { label: 'Disconnected', tone: 'warn' });
    assert.deepEqual(mod.sessionStatusMeta('failed'), { label: 'Failed', tone: 'danger' });
    assert.deepEqual(mod.sessionStatusMeta('closed'), { label: 'Closed', tone: 'neutral' });

    const errClient = createImpClient({
      baseUrl: 'http://127.0.0.1:7700',
      fetch: (async () =>
        new Response(
          JSON.stringify({ ok: false, code: 'superseded', error: 'checkpoint cp-1 was superseded by cp-2' }),
          { status: 409, headers: { 'content-type': 'application/json' } },
        )) as typeof fetch,
    });
    const transport = mod.createHttpAgentsTransport(errClient);
    await assert.rejects(
      () => transport.revertSession('s1', 'cp-1'),
      (err: unknown) =>
        err instanceof mod.AgentsApiError && err.status === 409 && err.code === 'superseded',
    );
  });

  it('keeps agents.css 100% on canonical --imp-* tokens with zero raw color literals or !important', () => {
    const css = readFileSync(resolve(AGENTS_UI, 'agents.css'), 'utf8');
    assert.equal(/#[0-9a-fA-F]{3,8}\b/.test(css), false, 'agents.css must contain zero hex colors');
    assert.equal(/\b(?:rgb|rgba|hsl|hsla|oklch|oklab)\s*\(/i.test(css), false, 'agents.css must contain zero raw color functions');
    assert.equal(/!important/.test(css), false, 'agents.css must contain zero !important overrides');
  });

  it('classifies action errors (abort/401/offline/409/E_TAINT_BLOCKED/404/500) and sync offline states (task-365)', () => {
    assert.equal(mod.classifyAgentsError(new mod.AgentsApiError(409, 'superseded', 'stale')).kind, 'conflict');
    assert.equal(mod.classifyAgentsError(new mod.AgentsApiError(409, 'http_error', 'HTTP 409')).kind, 'conflict');
    assert.equal(mod.classifyAgentsError(Object.assign(new Error('cas'), { code: 'E_CAS_CONFLICT' })).kind, 'conflict');
    assert.equal(mod.classifyAgentsError(Object.assign(new Error('cfg'), { code: 'E_CONFIG_CHANGED' })).kind, 'conflict');
    assert.equal(mod.classifyAgentsError(new mod.AgentsApiError(401, 'http_error', 'HTTP 401')).kind, 'auth');
    assert.equal(mod.classifyAgentsError(Object.assign(new Error('login'), { name: 'AuthRequiredError' })).kind, 'auth');
    assert.equal(mod.classifyAgentsError(Object.assign(new Error('login'), { code: 'auth_required' })).kind, 'auth');
    assert.equal(mod.classifyAgentsError(Object.assign(new Error('off'), { code: mod.AGENTS_OFFLINE_CODE })).kind, 'offline');
    assert.equal(mod.classifyAgentsError(new mod.AgentsApiError(403, 'E_TAINT_BLOCKED', 'tainted')).kind, 'taint');
    assert.equal(mod.classifyAgentsError(new mod.AgentsApiError(404, 'not_found', 'gone')).kind, 'not_found');
    assert.equal(mod.classifyAgentsError(Object.assign(new Error('stop'), { name: 'AbortError' })).kind, 'abort');
    assert.equal(mod.classifyAgentsError(Object.assign(new Error('stop'), { code: 'E_ABORTED' })).kind, 'abort');
    assert.equal(mod.classifyAgentsError(new mod.AgentsApiError(500, 'http_error', 'boom')).kind, 'error');
    assert.deepEqual(mod.classifyAgentsError('raw failure'), { kind: 'error', code: '', message: 'raw failure' });

    assert.equal(mod.isAgentsSyncOffline({ phase: 'live' }), false);
    assert.equal(mod.isAgentsSyncOffline({ state: 'live' }), false);
    assert.equal(mod.isAgentsSyncOffline({ phase: 'offline' }), true);
    assert.equal(mod.isAgentsSyncOffline({ state: 'offline' }), true);
    assert.equal(mod.isAgentsSyncOffline({ phase: 'reconnecting' }), true);
    assert.equal(mod.isAgentsSyncOffline({ phase: 'paused_auth' }), true);
    assert.equal(mod.isAgentsSyncOffline({ phase: 'live', authRequired: true }), true);
    assert.equal(mod.isAgentsSyncAuthRequired({ phase: 'paused_auth' }), true);
    assert.equal(mod.isAgentsSyncAuthRequired({ phase: 'offline' }), false);
    assert.deepEqual(mod.sessionStatusMeta('toString' as never), { label: 'Unknown', tone: 'neutral' });
    assert.equal(
      mod.summarizeTape([{ seq: 1, session_id: 's1', runtime_id: 'r', origin: 'r', ts_ms: 1, event: { kind: 'interaction_requested' } }])[0]?.body,
      'Interaction requested',
    );
  });

  it('applies 0ms per-action busy, overlays, #promptDraft recovery, 409/500/taint rollback, offline & 401/unmount reset (task-365)', async () => {
    const prevHtmlEl = (globalThis as Record<string, unknown>)['HTMLElement'];
    const prevEl = (globalThis as Record<string, unknown>)['Element'];
    class FakeNode {
      tagName: string;
      ownerDocument: FakeDoc | null = null;
      parentElement: FakeNode | null = null;
      parentNode: FakeNode | null = null;
      children: FakeNode[] = [];
      attrs = new Map<string, string>();
      dataset: Record<string, string> = {};
      style = { setProperty() {} };
      className = '';
      textContent = '';
      value = '';
      checked = false;
      disabled = false;
      hidden = false;
      options: unknown[] = [];
      isConnected = false;
      tone = 'neutral';
      message = '';
      description = '';
      action = '';
      undo = false;
      undoLabel = 'Undo';
      duration = 6000;
      onAction: (() => void | Promise<void>) | null = null;
      onUndo: (() => void | Promise<void>) | null = null;
      repeatCount = 1;
      dismissed = false;
      listeners = new Map<string, Array<(ev: unknown) => void>>();
      constructor(tag = 'div') { this.tagName = tag.toUpperCase(); }
      setAttribute(k: string, v: string): void { this.attrs.set(k, String(v)); }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      hasAttribute(k: string): boolean { return this.attrs.has(k); }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      toggleAttribute(k: string, on?: boolean): void { if (on ?? !this.hasAttribute(k)) this.setAttribute(k, ''); else this.removeAttribute(k); }
      closest(): null { return null; }
      matches(): boolean { return false; }
      contains(other: unknown): boolean {
        if (other === this) return true;
        return this.children.some((c) => c.contains(other));
      }
      addEventListener(type: string, fn: (ev: unknown) => void, opts?: { signal?: AbortSignal }): void {
        const list = this.listeners.get(type) ?? [];
        list.push(fn);
        this.listeners.set(type, list);
        opts?.signal?.addEventListener('abort', () => this.removeEventListener(type, fn), { once: true });
      }
      removeEventListener(type: string, fn: (ev: unknown) => void): void {
        const list = this.listeners.get(type);
        if (list) this.listeners.set(type, list.filter((f) => f !== fn));
      }
      dispatch(type: string, ev: Record<string, unknown> = {}): void {
        for (const fn of [...(this.listeners.get(type) ?? [])]) fn(ev);
      }
      append(...items: unknown[]): void {
        for (const it of items) {
          const isDom = Boolean(it && typeof it === 'object' && 'children' in it && 'tagName' in it);
          const node = isDom ? (it as FakeNode) : Object.assign(new FakeNode('#text'), { textContent: String(it) });
          node.parentElement = this;
          node.parentNode = this;
          node.ownerDocument = this.ownerDocument;
          this.children.push(node);
          node.isConnected = this.isConnected;
          const propConn = (n: FakeNode, v: boolean): void => {
            n.isConnected = v;
            for (const c of n.children) propConn(c, v);
          };
          propConn(node, this.isConnected);
        }
      }
      appendChild<T extends FakeNode>(n: T): T { this.append(n); return n; }
      replaceChildren(...items: unknown[]): void {
        const disc = (n: FakeNode): void => {
          n.isConnected = false;
          for (const c of n.children) disc(c);
        };
        for (const c of this.children) { c.parentElement = null; c.parentNode = null; disc(c); }
        this.children = [];
        this.append(...items);
      }
      remove(): void {
        if (!this.parentElement) return;
        this.parentElement.children = this.parentElement.children.filter((c) => c !== this);
        this.parentElement = null;
        this.parentNode = null;
        const disc = (n: FakeNode): void => {
          n.isConnected = false;
          for (const c of n.children) disc(c);
        };
        disc(this);
      }
      bumpDuplicate(dur?: number): void { this.repeatCount += 1; if (dur !== undefined) this.duration = dur; }
      dismiss(): void { this.dismissed = true; this.remove(); }
      querySelectorAll(sel: string): FakeNode[] {
        const out: FakeNode[] = [];
        const attrMatch = /^\[([a-z0-9-]+)(?:="([^"]*)")?\]$/i.exec(sel);
        const walk = (n: FakeNode): void => {
          for (const c of n.children) {
            const hit = attrMatch
              ? (attrMatch[2] !== undefined ? c.getAttribute(attrMatch[1]!) === attrMatch[2] : c.hasAttribute(attrMatch[1]!))
              : c.tagName === sel.toUpperCase();
            if (hit) out.push(c);
            walk(c);
          }
        };
        walk(this);
        return out;
      }
      querySelector(sel: string): FakeNode | null { return this.querySelectorAll(sel)[0] ?? null; }
      allText(): string { return this.textContent + this.children.map((c) => c.allText()).join(''); }
    }
    class FakeDoc {
      body = new FakeNode('body');
      documentElement = new FakeNode('html');
      activeElement: FakeNode | null = null;
      nav = { onLine: true };
      defaultView = {
        innerWidth: 1280,
        innerHeight: 800,
        navigator: this.nav,
        getComputedStyle: () => ({ direction: 'ltr', getPropertyValue: () => '' }),
        addEventListener() {},
        removeEventListener() {},
      };
      constructor() {
        this.body.ownerDocument = this;
        this.body.isConnected = true;
        this.documentElement.ownerDocument = this;
      }
      createElement(tag: string): FakeNode {
        const n = new FakeNode(tag);
        n.ownerDocument = this;
        return n;
      }
      addEventListener() {}
      removeEventListener() {}
      querySelectorAll(sel: string): FakeNode[] { return this.body.querySelectorAll(sel); }
      querySelector(sel: string): FakeNode | null { return this.body.querySelector(sel); }
    }

    (globalThis as Record<string, unknown>)['HTMLElement'] = FakeNode;
    (globalThis as Record<string, unknown>)['Element'] = FakeNode;
    const { ImpAgentsView } = await import('../agents_panel.ts');
    const mkDef = <T,>() => {
      let resolve!: (v: T) => void;
      let reject!: (e: unknown) => void;
      const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej; });
      return { promise, resolve, reject };
    };
    const flush = async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); };

    const doc = new FakeDoc();
    let rtEnabled = false;
    let wakeOn = true;
    let fetchRuntimesCount = 0;
    let revertCount = 0;
    let sseEmit: ((env: unknown) => void) | null = null;
    const turnCalls: Array<{ prompt: string; d: ReturnType<typeof mkDef<{ turn_id?: string }>> }> = [];
    const toggleCalls: Array<{ enabled: boolean; d: ReturnType<typeof mkDef<void>> }> = [];
    const wakeCalls: Array<ReturnType<typeof mkDef<number>>> = [];
    const serverTape = [
      { seq: 1, session_id: 's1', runtime_id: 'codex', origin: 'codex', ts_ms: 10, event: { kind: 'message_delta', role: 'assistant', delta: 'Initial' } },
    ];
    const mkSession = () => ({
      session_id: 's1',
      agent_id: 'codex',
      runtime_id: 'codex',
      title: 'Session One',
      status: 'ready' as const,
      turn_count: 1,
      checkpoints: [{ checkpoint_id: 'cp-1', label: 'Base', created_at_ms: 10 }],
    });
    const mkWakes = () => wakeOn ? [{
      trigger_id: 'w1', session_id: 's1', effective_bucket_key: 'openai:api_key:k1',
      constraint_id: 'rpm', reset_at_ms: 2_000_000, jitter_ms: 0, wake_at_ms: 2_000_000,
      attempt: 1, attempts_used: 0, max_retries: 3, status: 'active' as const,
    }] : [];
    const view = new ImpAgentsView() as unknown as FakeNode & InstanceType<typeof ImpAgentsView>;
    view.ownerDocument = doc;
    view.autoLoad = false;
    view.clock = () => 1_900_000;
    view.transport = {
      fetchRuntimes: async () => {
        fetchRuntimesCount += 1;
        return {
          ok: true,
          runtimes: [{
            runtime_id: 'codex', plugin_id: 'codex', display_name: 'Codex',
            enabled: rtEnabled, registered: rtEnabled, running: rtEnabled,
            models: ['m1'], presets: [], capabilities: { revert: true },
            setup: { plugin: 'codex', enabled: rtEnabled, has_setup: true, state: 'ready', badge: 'Ready', summary: '', binaries: [], secrets: [], checked_at_ms: 1 },
          }],
        } as never;
      },
      fetchPluginsSetup: async () => ({ ok: true, plugins: [] }),
      fetchSessions: async () => ({ ok: true, sessions: [mkSession()], pending_interactions: [], quota_wakes: mkWakes() }) as never,
      fetchSession: async () => ({ ok: true, session: mkSession(), file_checkpoints: [], pending_interactions: [], quota_wakes: mkWakes() }) as never,
      fetchTape: async () => [...serverTape],
      fetchQuota: async () => ({ ok: true, now_ms: 1_900_000, total_events: 0, billed_usd: 0, shadow_usd: 0, buckets: [], quota_profiles: [], quota_snapshots: [], quota_wakes: mkWakes() }),
      togglePlugin: (_p, enabled) => { const d = mkDef<void>(); toggleCalls.push({ enabled, d }); return d.promise; },
      startTurn: (_s, prompt) => { const d = mkDef<{ turn_id?: string }>(); turnCalls.push({ prompt, d }); return d.promise; },
      cancelQuotaWake: () => { const d = mkDef<number>(); wakeCalls.push(d); return d.promise; },
      revertSession: async () => { revertCount += 1; return { ok: true, session: mkSession() } as never; },
      openEvents: () => ({
        addEventListener: (_t: string, fn: (ev: { data: string }) => void) => { sseEmit = (env) => fn({ data: JSON.stringify(env) }); },
        close() { sseEmit = null; },
      }) as never,
    } as never;

    const byId = (id: string): FakeNode | null => view.querySelector(`[data-testid="${id}"]`);
    const activeToasts = (): FakeNode[] => doc.body.querySelectorAll('imp-toast').filter((t) => !t.dismissed);
    const setPrompt = (val: string): void => {
      const ta = byId('session-prompt-input')!;
      ta.value = val;
      ta.dispatch('input');
    };

    try {
      doc.body.appendChild(view);
      view.connectedCallback();
      await view.refreshAll();
      assert.equal(byId('runtime-setup-banner')?.getAttribute('data-tone'), 'neutral');

      // 1. Gated prompt send: 0ms busy + pending tape + working toast; sibling toggle stays enabled;
      //    busy re-submit keeps exact draft; 500 restores exact draft & keeps newer SSE event.
      setPrompt('  first draft\nline 2  ');
      byId('session-prompt-submit')!.dispatch('click');
      assert.equal(turnCalls.length, 1);
      assert.equal(byId('session-prompt-input')!.value, '');
      assert.equal(byId('session-prompt-submit')!.disabled, true);
      assert.equal(byId('session-prompt-submit')!.getAttribute('aria-busy'), 'true');
      assert.equal(byId('session-prompt-submit')!.textContent, 'Sending…');
      assert.equal(byId('runtime-enable-toggle')!.disabled, false, 'sibling action must not be blocked by prompt send');
      assert.ok(byId('session-tape-pending')?.allText().includes('first draft\nline 2'));
      const promptToast = activeToasts()[0]!;
      assert.equal(promptToast.tone, 'info');
      assert.equal(promptToast.duration, 0);

      // SSE event arrives while prompt is in flight.
      sseEmit!({ seq: 2, session_id: 's1', runtime_id: 'codex', origin: 'codex', ts_ms: 20, event: { kind: 'message_delta', role: 'assistant', delta: ' + live SSE' } });
      assert.ok(byId('session-tape')!.allText().includes('Initial + live SSE'));
      assert.ok(byId('session-tape-pending'), 'pending prompt survives SSE re-render');

      // 500 failure rolls back pending prompt, restores exact whitespace draft, keeps SSE, morphs same toast to danger.
      turnCalls[0]!.d.reject(new mod.AgentsApiError(500, 'http_error', 'turn boom 500'));
      await flush();
      assert.equal(byId('session-prompt-input')!.value, '  first draft\nline 2  ');
      assert.equal(byId('session-tape-pending'), null);
      assert.ok(byId('session-tape')!.allText().includes('Initial + live SSE'));
      assert.equal(byId('session-prompt-submit')!.disabled, false);
      assert.equal(promptToast.tone, 'danger');
      assert.equal(promptToast.message, 'turn boom 500');
      assert.equal(promptToast.duration, 5000);
      assert.equal(activeToasts().length, 1);
      promptToast.dismiss();

      // 2. Submitting while busy drops the duplicate without wiping the newly typed draft.
      setPrompt('in-flight one');
      const staleBtn = byId('session-prompt-submit')!;
      staleBtn.dispatch('click');
      setPrompt('  keep while busy  ');
      staleBtn.dispatch('click');
      byId('session-prompt-submit')!.dispatch('click');
      assert.equal(turnCalls.length, 2);
      assert.equal(byId('session-prompt-input')!.value, '  keep while busy  ');
      turnCalls[1]!.d.resolve({ turn_id: 't2' });
      await flush();
      assert.equal(byId('session-prompt-input')!.value, '  keep while busy  ');
      assert.equal(byId('session-tape-pending'), null);
      assert.equal(activeToasts()[0]?.tone, 'ok');
      assert.equal(activeToasts()[0]?.message, 'Prompt sent.');
      activeToasts().forEach((t) => t.dismiss());

      // 3. Toggle 0ms overlay -> 409 rollback + warn toast + re-sync; E_TAINT_BLOCKED -> danger + rollback; ok -> Undo.
      const beforeGets = fetchRuntimesCount;
      byId('runtime-enable-toggle')!.dispatch('click');
      assert.equal(byId('runtime-setup-banner')?.getAttribute('data-tone'), 'ok');
      assert.equal(byId('runtime-enable-toggle')?.getAttribute('aria-busy'), 'true');
      const togToast = activeToasts()[0]!;
      assert.equal(togToast.tone, 'info');
      assert.equal(togToast.duration, 0);
      toggleCalls[0]!.d.reject(new mod.AgentsApiError(409, 'E_CAS_CONFLICT', 'config conflict'));
      await flush();
      assert.equal(byId('runtime-setup-banner')?.getAttribute('data-tone'), 'neutral');
      assert.equal(togToast.tone, 'warn');
      assert.equal(togToast.message, 'config conflict');
      assert.equal(byId('agents-notice')?.getAttribute('data-code'), 'E_CAS_CONFLICT');
      assert.equal(fetchRuntimesCount, beforeGets + 1, '409 must re-sync via refreshAll');
      togToast.dismiss();

      byId('runtime-enable-toggle')!.dispatch('click');
      const taintToast = activeToasts()[0]!;
      toggleCalls[1]!.d.reject(new mod.AgentsApiError(403, 'E_TAINT_BLOCKED', 'tainted caller'));
      await flush();
      assert.equal(byId('runtime-setup-banner')?.getAttribute('data-tone'), 'neutral');
      assert.equal(taintToast.tone, 'danger');
      assert.equal(taintToast.description, 'E_TAINT_BLOCKED');
      assert.equal(byId('agents-notice')?.getAttribute('data-code'), 'E_TAINT_BLOCKED');
      taintToast.dismiss();

      // Wake cancel 0ms hide + 500 rollback.
      byId('quota-autoresume-cancel')!.dispatch('click');
      assert.equal(byId('quota-autoresume-badge'), null);
      assert.equal(byId('session-wake-banner'), null);
      wakeCalls[0]!.reject(new mod.AgentsApiError(500, 'http_error', 'wake fail'));
      await flush();
      assert.ok(byId('quota-autoresume-badge'));
      assert.ok(byId('session-wake-banner'));
      assert.equal(activeToasts()[0]?.tone, 'danger');
      activeToasts().forEach((t) => t.dismiss());

      // Toggle success morphs to ok + Undo.
      byId('runtime-enable-toggle')!.dispatch('click');
      const okToast = activeToasts()[0]!;
      rtEnabled = true;
      toggleCalls[2]!.d.resolve();
      await flush();
      assert.equal(okToast.tone, 'ok');
      assert.equal(okToast.undo, true);
      assert.equal(typeof okToast.onUndo, 'function');
      okToast.dismiss();

      // 4. Offline fails fast with E_OFFLINE_ONE_WAY without faking completion or clearing draft.
      doc.nav.onLine = false;
      setPrompt('offline draft');
      byId('session-prompt-submit')!.dispatch('click');
      assert.equal(turnCalls.length, 2);
      assert.equal(byId('session-prompt-input')!.value, 'offline draft');
      assert.equal(byId('agents-notice')?.getAttribute('data-code'), 'E_OFFLINE_ONE_WAY');
      assert.equal(activeToasts()[0]?.tone, 'warn');
      assert.equal(activeToasts()[0]?.description, 'E_OFFLINE_ONE_WAY');
      byId('checkpoint-revert-cp-1')!.dispatch('click');
      byId('checkpoint-confirm-cp-1')!.dispatch('click');
      assert.equal(revertCount, 0);
      assert.equal(byId('checkpoint-revert-receipt'), null);
      activeToasts().forEach((t) => t.dismiss());
      doc.nav.onLine = true;

      // 5. 401 dismisses persistent working toast, clears overlays, and restores draft.
      setPrompt('auth draft');
      byId('session-prompt-submit')!.dispatch('click');
      const authToast = activeToasts()[0]!;
      assert.equal(authToast.duration, 0);
      turnCalls[2]!.d.reject(new mod.AgentsApiError(401, 'auth_required', 'session expired'));
      await flush();
      assert.equal(authToast.dismissed, true);
      assert.equal(activeToasts().length, 0);
      assert.equal(byId('session-tape-pending'), null);
      assert.equal(byId('session-prompt-input')!.value, 'auth draft');

      // 6. Unmount dismisses persistent working toast and ignores stale completion.
      byId('runtime-enable-toggle')!.dispatch('click');
      const unmountToast = activeToasts()[0]!;
      assert.equal(unmountToast.duration, 0);
      view.remove();
      view.disconnectedCallback();
      assert.equal(unmountToast.dismissed, true);
      toggleCalls[3]!.d.reject(new mod.AgentsApiError(500, 'http_error', 'late'));
      await flush();
      assert.equal(activeToasts().length, 0);

      // 7. createAgentsCtrl confirm-gate (ask): offline blocks, cancel skips RPC, confirm executes, unmount aborts.
      const openedGates: Array<{
        el: FakeNode & {
          title?: string;
          confirmLabel?: string;
          cancelLabel?: string;
          reversibility?: string;
          requireTrusted?: boolean;
          open?: boolean;
        };
        resolve: (ok: boolean) => void;
      }> = [];
      class GateFakeNode extends FakeNode {
        title = '';
        confirmLabel = '';
        cancelLabel = '';
        reversibility = '';
        requireTrusted = false;
        open = false;
        private resolver: ((ok: boolean) => void) | null = null;
        waitForDecision(): Promise<boolean> {
          return new Promise<boolean>((r) => {
            this.resolver = r;
            openedGates.push({
              el: this,
              resolve: (ok) => { const fn = this.resolver; this.resolver = null; fn?.(ok); },
            });
          });
        }
        override remove(): void {
          super.remove();
          const fn = this.resolver;
          this.resolver = null;
          fn?.(false);
        }
      }
      const gDoc = new FakeDoc();
      const origCreate = gDoc.createElement.bind(gDoc);
      gDoc.createElement = (tag: string): FakeNode => {
        if (tag.toLowerCase() === 'imp-confirm-gate') {
          const g = new GateFakeNode(tag);
          g.ownerDocument = gDoc;
          return g;
        }
        return origCreate(tag);
      };
      const deletedSecrets: Array<[string, string]> = [];
      const grantedSecrets: Array<[string, unknown]> = [];
      const gView = new ImpAgentsView() as unknown as FakeNode & InstanceType<typeof ImpAgentsView>;
      gView.ownerDocument = gDoc;
      gView.autoLoad = false;
      gView.clock = () => 1_900_000;
      gView.transport = {
        fetchRuntimes: async () => ({
          ok: true,
          runtimes: [{
            runtime_id: 'codex', plugin_id: 'codex', display_name: 'Codex',
            enabled: true, registered: true, running: true,
            models: ['m1'], presets: [], capabilities: {},
            setup: {
              plugin: 'codex', enabled: true, has_setup: true, state: 'ready', badge: 'Ready', summary: '',
              binaries: [],
              secrets: [
                { key: 'OPENAI_API_KEY', env_var: 'OPENAI_API_KEY', present: true, backend: 'vault' },
                { key: 'SHARED_KEY', env_var: 'SHARED_KEY', present: false, grant_required: true, shareable_from: 'other' },
              ],
              checked_at_ms: 1,
            },
          }],
        }),
        fetchPluginsSetup: async () => ({ ok: true, plugins: [] }),
        fetchSessions: async () => ({ ok: true, sessions: [], pending_interactions: [], quota_wakes: [] }),
        fetchQuota: async () => ({ ok: true, now_ms: 1_900_000, total_events: 0, billed_usd: 0, shadow_usd: 0, buckets: [], quota_profiles: [], quota_snapshots: [], quota_wakes: [] }),
        deleteSecret: async (pid: string, key: string) => { deletedSecrets.push([pid, key]); return { ok: true }; },
        putSecret: async (pid: string, req: unknown) => { grantedSecrets.push([pid, req]); return { ok: true }; },
        openEvents: () => ({ addEventListener() {}, close() {} }),
      } as unknown as typeof gView.transport;
      const prevDoc = (globalThis as Record<string, unknown>)['document'];
      (globalThis as Record<string, unknown>)['document'] = gDoc;
      try {
        gDoc.body.appendChild(gView);
        gView.connectedCallback();
        await gView.refreshAll();
        gView.querySelector('[data-testid="runtime-setup-toggle"]')!.dispatch('click');
        await flush();
        const delBtn = () => gView.querySelector('[data-testid="secret-delete-OPENAI_API_KEY"]')!;
        const grantBtn = () => gView.querySelector('[data-testid="secret-grant-SHARED_KEY"]')!;
        assert.ok(delBtn(), 'expected secret-delete button');
        assert.ok(grantBtn(), 'expected secret-grant button');

        // Offline blocks before opening <imp-confirm-gate>.
        gDoc.nav.onLine = false;
        delBtn().dispatch('click');
        await flush();
        assert.equal(openedGates.length, 0, 'createAgentsCtrl must not open imp-confirm-gate while offline');
        assert.equal(deletedSecrets.length, 0);
        gDoc.nav.onLine = true;

        // Cancel delete -> 0 deleteSecret calls and gate removed.
        delBtn().dispatch('click');
        await flush();
        assert.equal(openedGates.length, 1);
        assert.equal(openedGates[0]!.el.reversibility, 'one-way');
        assert.equal(openedGates[0]!.el.requireTrusted, true);
        assert.equal(openedGates[0]!.el.tone, 'danger');
        assert.equal(openedGates[0]!.el.confirmLabel, 'Delete key');
        openedGates[0]!.resolve(false);
        await flush();
        assert.equal(deletedSecrets.length, 0);
        assert.equal(gDoc.querySelector('imp-confirm-gate'), null);

        // Confirm delete -> invokes deleteSecret once and removes gate.
        delBtn().dispatch('click');
        await flush();
        assert.equal(openedGates.length, 2);
        openedGates[1]!.resolve(true);
        await flush();
        assert.deepEqual(deletedSecrets, [['codex', 'OPENAI_API_KEY']]);
        assert.equal(gDoc.querySelector('imp-confirm-gate'), null);

        // Unmount/abort while share (two-way) confirm-gate is open -> dismisses gate and skips putSecret.
        grantBtn().dispatch('click');
        await flush();
        assert.equal(openedGates.length, 3);
        assert.equal(openedGates[2]!.el.reversibility, 'two-way');
        gView.remove();
        gView.disconnectedCallback();
        await flush();
        assert.equal(grantedSecrets.length, 0);
        assert.equal(gDoc.querySelector('imp-confirm-gate'), null);
      } finally {
        if (gView.isConnected) { gView.remove(); gView.disconnectedCallback(); }
        if (prevDoc === undefined) delete (globalThis as Record<string, unknown>)['document'];
        else (globalThis as Record<string, unknown>)['document'] = prevDoc;
      }
    } finally {
      if (view.isConnected) { view.remove(); view.disconnectedCallback(); }
      if (prevHtmlEl === undefined) delete (globalThis as Record<string, unknown>)['HTMLElement'];
      else (globalThis as Record<string, unknown>)['HTMLElement'] = prevHtmlEl;
      if (prevEl === undefined) delete (globalThis as Record<string, unknown>)['Element'];
      else (globalThis as Record<string, unknown>)['Element'] = prevEl;
    }
  });

  it('task-512: adopts @imp/components/section sticky headers across Launch Session, Sessions, File Checkpoints & Setup groups', () => {
    const panelSrc = readFileSync(resolve(AGENTS_UI, 'agents_panel.ts'), 'utf8');
    const css = readFileSync(resolve(AGENTS_UI, 'agents.css'), 'utf8');
    const sectionCss = readFileSync(resolve(AGENTS_UI, '../../clients/web/components/section.css'), 'utf8');
    assert.match(panelSrc, /attachStickySections/);
    assert.match(panelSrc, /ag-card-head imp-section-sticky-head/);
    assert.match(panelSrc, /ag-checkpoints-head imp-section-sticky-head/);
    assert.match(panelSrc, /ag-group-title imp-section-sticky-head/);
    assert.match(css, /scroll-padding-block-start:\s*calc\(var\(--_sticky-base,\s*0px\)\s*\+\s*var\(--_sticky-stack-h,\s*0px\)/);
    // The iOS-only reserve mask is gone; the folded breadcrumb comes solely from the shared section primitive.
    assert.doesNotMatch(css, /data-imp-sticky-trail/);
    assert.doesNotMatch(css, /data-imp-host/);
    assert.doesNotMatch(css, /\.imp-section-sticky-head[^{},]*::(?:before|after)/);
    assert.match(
      sectionCss,
      /&\[data-imp-sticky-stuck='true'\]\[data-imp-sticky-trail\]::before\s*\{\s*content:\s*attr\(data-imp-sticky-trail\) ' \\203a ';/,
    );
    assert.match(css, /\.ag-group-title\.imp-section-sticky-head\s*\{[^}]*--_sticky-bg:\s*var\(--imp-surface-2\)/s);
    const segFv = css.indexOf('.ag-seg-btn:focus-visible');
    const stickyFv = css.indexOf('.imp-section-sticky-head :focus-visible');
    assert.ok(segFv >= 0 && stickyFv > segFv, 'sticky :focus-visible rule must follow .ag-seg-btn:focus-visible');
    assert.match(css, /forced-colors:\s*active/);
  });

  it('task-7069: routes agents UI over /api/v1/* + agent_command in Direct-Store mode with Rust wire shapes, since_seq, dedupe/hash CAS, error propagation, and legacy fallback', async () => {
    const { createHash } = await import('node:crypto');
    const calls: Array<{ readonly method: string; readonly path: string; readonly body: unknown }> = [];
    const sseUrls: string[] = [];
    const seenOps = new Map<string, string>();
    const canon = (v: unknown): string => {
      if (v === null || typeof v !== 'object') return JSON.stringify(v);
      if (Array.isArray(v)) return `[${v.map((x) => canon(x === undefined ? null : x)).join(',')}]`;
      const r = v as Record<string, unknown>;
      return `{${Object.keys(r).filter((k) => r[k] !== undefined).sort().map((k) => `${JSON.stringify(k)}:${canon(r[k])}`).join(',')}}`;
    };
    const mockClient = {
      baseUrl: '',
      instanceId: 'test',
      resolveUrl: (p: string) => p,
      isPluginAssetUrl: () => false,
      openSse: (p: string) => {
        sseUrls.push(p);
        return { url: p, close: () => {}, addEventListener: () => {}, removeEventListener: () => {} } as unknown as import('@imp/core/host/client').EventSourceLike;
      },
      fetchBlobObjectUrl: async () => '',
      async json<T>(p: string, init?: RequestInit): Promise<T> {
        const r = await this.fetch(p, init);
        return r.json() as Promise<T>;
      },
      async fetch(p: string, init?: RequestInit): Promise<Response> {
        const method = (init?.method ?? 'GET').toUpperCase();
        const rawBody = typeof init?.body === 'string' ? JSON.parse(init.body) as unknown : null;
        calls.push({ method, path: p, body: rawBody });
        if (p === '/config.json') {
          return new Response(JSON.stringify({ stores: [{ id: 's1', url: '/stores/s1' }], activeStoreId: 's1' }), { status: 200 });
        }
        if (p === '/stores/s1/api/v1/read') {
          assert.equal((rawBody as Record<string, unknown>)['op'], 'read');
          const read = (rawBody as { readonly read: Record<string, unknown> }).read;
          if ('TableQuery' in read) {
            const tbl = (read['TableQuery'] as { readonly table: string }).table;
            if (tbl === 'plugins') {
              return new Response(JSON.stringify({ result: { TableRows: [{ columns: { name: { Text: 'codex' }, enabled: { Bool: true }, removed: { Bool: false }, capabilities: { Json: ['agent_runtime'] } } }] } }), { status: 200 });
            }
            if (tbl === 'quota_snapshots') {
              return new Response(JSON.stringify({ result: { TableRows: [{ columns: { id: { Text: 'q1' }, bucket_key: { Text: 'b1' }, constraint_id: { Text: 'c1' }, ts_ms: { Int: 1000 }, remaining_fraction: { Real: 0.7 } } }] } }), { status: 200 });
            }
            if (tbl === 'usage_events') {
              return new Response(JSON.stringify({ result: { TableRows: [{ columns: { effective_bucket_key: { Text: 'b1' }, billed_usd: { Real: 0.5 }, shadow_usd: { Real: 0.5 }, uncached_input_tokens: { Int: 100 }, output_tokens: { Int: 50 } } }] } }), { status: 200 });
            }
            return new Response(JSON.stringify({ result: { TableRows: [] } }), { status: 200 });
          }
          if ('Node' in read) {
            const id = (read['Node'] as { readonly id: string }).id;
            if (id === 's1' || id === 'agent_session:s1') {
              return new Response(JSON.stringify({ result: { Node: { id: 's1', owner: 'agent:agents', tags: ['agent_session', 'status:ready'], body: { session_id: 's1', agent_id: 'codex', runtime_id: 'codex', status: 'ready' }, version: 3, updated_at: 2000 } } }), { status: 200 });
            }
            if (id === 'inbox:i1') {
              return new Response(JSON.stringify({ result: { Node: { id: 'inbox:i1', owner: 'agent:agents', tags: ['inbox', 'status:open'], body: { interaction_id: 'i1', session_id: 's1', agent_id: 'codex', runtime_id: 'codex', request: { interaction_id: 'i1', title: 'Approve', payload: { kind: 'permission', tool_name: 'bash' } } }, version: 2, updated_at: 1500 } } }), { status: 200 });
            }
            return new Response(JSON.stringify({ result: { Node: null } }), { status: 200 });
          }
        }
        if (p === '/stores/s1/api/v1/query') {
          const q = (rawBody as { readonly query: { readonly tag?: string; readonly require_tags?: readonly string[]; readonly limit?: number; readonly include_out_edges?: boolean } }).query;
          assert.ok((q.limit ?? 0) <= 200);
          assert.equal(q.include_out_edges, true);
          assert.equal(typeof q.tag, 'string');
          if (q.tag === 'agent_runtime') {
            return new Response(JSON.stringify({ result: { items: [{ node: { id: 'agent_runtime:codex', owner: 'agent:agents', tags: ['agent_runtime'], body: { runtime_id: 'codex', plugin_id: 'codex', display_name: 'Codex', models: ['gpt-5'] }, version: 1, updated_at: 1000 }, out_edges: [] }], exhausted: true } }), { status: 200 });
          }
          if (q.tag === 'plugin_setup') {
            return new Response(JSON.stringify({ result: { items: [{ node: { id: 'plugin_setup:codex', owner: 'agent:agents', tags: ['plugin_setup'], body: { plugin: 'codex', state: 'ready', summary: 'Ready' }, version: 1, updated_at: 1000 }, out_edges: [] }], exhausted: true } }), { status: 200 });
          }
          if (q.tag === 'agent_session') {
            return new Response(JSON.stringify({ result: { items: [{ node: { id: 's1', owner: 'agent:agents', tags: ['agent_session', 'status:ready'], body: { session_id: 's1', agent_id: 'codex', runtime_id: 'codex', status: 'ready' }, version: 3, updated_at: 2000 }, out_edges: [] }], exhausted: true } }), { status: 200 });
          }
          if (q.tag === 'agent_tape') {
            return new Response(JSON.stringify({ result: { items: [{ node: { id: 'tape:1', owner: 'agent:agents', tags: ['agent_tape', 'agent_session:s1'], body: { seq: 5, session_id: 's1', runtime_id: 'codex', ts_ms: 2100, event: { kind: 'message_delta', delta: 'hi' } }, version: 1, updated_at: 2100 }, out_edges: [] }], exhausted: true } }), { status: 200 });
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
          }
          const reqHash = createHash('sha256').update(canon({ preconditions: cb.preconditions ?? [], ops: cb.ops })).digest('hex');
          const prevHash = seenOps.get(cb.client_op_id);
          if (prevHash !== undefined) {
            if (prevHash !== reqHash) return new Response(JSON.stringify({ ok: false, code: 'E_CONFLICT', error: 'client_op_id hash mismatch' }), { status: 409 });
            return new Response(JSON.stringify({ head_seq: 42, deduped: true }), { status: 200 });
          }
          seenOps.set(cb.client_op_id, reqHash);
          return new Response(JSON.stringify({ head_seq: 42, deduped: false }), { status: 200 });
        }
        if (p === '/stores/s1/api/v1/ops/op-1') {
          return new Response(JSON.stringify({ record: { status: 'committed', seq: 42 } }), { status: 200 });
        }
        if (p === '/stores/s1/api/v1/ops/op-unknown') {
          return new Response(JSON.stringify({ ok: false, code: 'E_OP_UNKNOWN', error: 'op expired' }), { status: 409 });
        }
        if (p === '/stores/s1/api/v1/ops/op-rejected') {
          return new Response(JSON.stringify({ record: { status: 'rejected', code: 'E_POLICY', error: 'denied' } }), { status: 200 });
        }
        if (p === '/stores/s1/api/v1/ops/op-403') {
          return new Response(JSON.stringify({ ok: false, code: 'E_FORBIDDEN', error: 'forbidden' }), { status: 403 });
        }
        return new Response(JSON.stringify({ error: `unexpected path ${p}` }), { status: 404 });
      },
    } as unknown as import('@imp/core/host/client').ImpClient;

    // 1. Empty stores: [] never activates Direct-Store mode!
    const emptyClient = {
      ...mockClient,
      async fetch(p: string): Promise<Response> {
        if (p === '/config.json') return new Response(JSON.stringify({ stores: [] }), { status: 200 });
        if (p === '/api/agents/runtimes') return new Response(JSON.stringify({ ok: true, agents_plugin_running: true, contract_group: 'agent_runtimes', contract_group_title: 'Agent Runtimes', runtimes: [], profiles: [], warnings: [] }), { status: 200 });
        return new Response('{}', { status: 404 });
      },
    } as unknown as import('@imp/core/host/client').ImpClient;
    const prevDoc = (globalThis as Record<string, unknown>)['document'];
    (globalThis as Record<string, unknown>)['document'] = { querySelector: () => null };
    try {
      const legacyTr = mod.createHttpAgentsTransport(emptyClient);
      const legacyRt = await legacyTr.fetchRuntimes();
      assert.equal(legacyRt.ok, true);

      // 2. Cold openEvents() before async methods resolves Direct-Store (since_seq) without hitting legacy /api/agents/*
      const coldTr = mod.createHttpAgentsTransport(mockClient, { autoDetect: true, principal: 'human:alice' });
      coldTr.openEvents?.('s1', 3, new AbortController().signal);
      await new Promise((r) => setTimeout(r, 20));
      assert.equal(sseUrls[0], '/stores/s1/api/v1/events?since_seq=3');

      // 3. Direct-Store active via /config.json non-empty stores & TablePatch uses fields + tagged SqlVal
      const dsTr = mod.createHttpAgentsTransport(mockClient, { autoDetect: true, principal: 'human:alice' });
      const rts = await dsTr.fetchRuntimes();
      assert.equal(rts.runtimes[0]?.runtime_id, 'codex');
      const setup = await dsTr.fetchPluginsSetup();
      assert.equal(setup.plugins[0]?.state, 'ready');
      await dsTr.togglePlugin('codex', false);
      const toggleCommit = calls.find((c) => c.path === '/stores/s1/api/v1/commit' && JSON.stringify(c.body).includes('TablePatch'));
      assert.deepEqual(((toggleCommit?.body as { ops: Array<{ TablePatch: unknown }> }).ops[0]!.TablePatch), {
        table: 'plugins',
        pk: { Text: 'codex' },
        fields: { enabled: { Bool: false } },
      });
      const sessList = await dsTr.fetchSessions();
      assert.equal(sessList.sessions[0]?.session_id, 's1');
      const sess = await dsTr.fetchSession('s1');
      assert.equal(sess.session.session_id, 's1');
      const tape = await dsTr.fetchTape('s1', 1);
      assert.equal(tape.length, 1);
      assert.equal(tape[0]!.seq, 5);
      const quota = await dsTr.fetchQuota('s1');
      assert.equal(quota.buckets[0]?.effective_bucket_key, 'b1');
      await dsTr.installBinary('codex', { binary: 'codex', recipe_id: 'npm', confirmed: true });
      await dsTr.replyInteraction('i1', { interaction_id: 'i1', verdict: 'allow_once' });
      dsTr.openEvents?.('s1', 0, new AbortController().signal);
      assert.equal(sseUrls[1], '/stores/s1/api/v1/events?since_seq=0');

      // 4. Assert ZERO legacy calls in Direct-Store mode
      assert.equal(calls.some((c) => c.path.startsWith('/api/agents') || c.path.startsWith('/api/plugins') || c.path.startsWith('/api/settings')), false);

      // 5. One-way approval node includes op + params_sha256 (verified via node:crypto), and client_op_id retries are byte-identical & deduped!
      const dsCfg = await mod.resolveAgentsDirectStore(mockClient, { autoDetect: true, principal: 'human:alice' });
      assert.ok(dsCfg);
      const kParams = { plugin: 'codex', binary: 'codex' };
      const c1 = await mod.dispatchAgentsDirectCommand(mockClient, dsCfg!, 'plugin.setup.install', 'one_way', kParams, { clientOpId: 'retry-1' });
      const c2 = await mod.dispatchAgentsDirectCommand(mockClient, dsCfg!, 'plugin.setup.install', 'one_way', kParams, { clientOpId: 'retry-1' });
      assert.equal(c1.headSeq, 42);
      assert.equal(c1.deduped, false);
      assert.equal(c2.deduped, true);
      const commitBodies = calls.filter((c) => c.path === '/stores/s1/api/v1/commit' && (c.body as { client_op_id?: string }).client_op_id === 'retry-1');
      assert.equal(commitBodies.length, 2);
      assert.equal(JSON.stringify((commitBodies[0]!.body as { ops: unknown }).ops), JSON.stringify((commitBodies[1]!.body as { ops: unknown }).ops));
      const opsArr = (commitBodies[0]!.body as { ops: Array<Record<string, unknown>> }).ops;
      const approvalPut = opsArr[0]!['PutNode'] as { body: Record<string, unknown> };
      assert.equal(approvalPut.body['op'], 'plugin.setup.install');
      const expectedSha = createHash('sha256').update(canon(kParams)).digest('hex');
      assert.equal(approvalPut.body['params_sha256'], expectedSha);
      const assignedEdge = opsArr
        .map((o) => o['PutEdge'] as Record<string, unknown> | undefined)
        .find((e) => e && e['kind'] === 'assigned_to');
      assert.equal(assignedEdge?.['dst'], 'agent:lead');
      await mod.dispatchAgentsDirectCommand(mockClient, dsCfg!, 'session.turn_cancel', 'two_way', { session_id: 's1' }, { clientOpId: 'custom-assignee-1', assignedTo: '  agent:custom  ' });
      const customCommit = calls.find((c) => c.path === '/stores/s1/api/v1/commit' && (c.body as { client_op_id?: string }).client_op_id === 'custom-assignee-1');
      const customOps = (customCommit!.body as { ops: Array<Record<string, unknown>> }).ops;
      const customEdge = customOps
        .map((o) => o['PutEdge'] as Record<string, unknown> | undefined)
        .find((e) => e && e['kind'] === 'assigned_to');
      assert.equal(customEdge?.['dst'], 'agent:custom');

      // 6. GET /api/v1/ops/{id} unwraps { record }, handles 409 E_OP_UNKNOWN + rejected, and throws 403
      const opOk = await mod.probeAgentsDirectOp(mockClient, dsCfg!, 'op-1');
      assert.equal(opOk.committed, true);
      assert.equal(opOk.headSeq, 42);
      const opUnk = await mod.probeAgentsDirectOp(mockClient, dsCfg!, 'op-unknown');
      assert.equal(opUnk.status, 'unknown');
      assert.equal(opUnk.code, 'E_OP_UNKNOWN');
      const opRej = await mod.probeAgentsDirectOp(mockClient, dsCfg!, 'op-rejected');
      assert.equal(opRej.status, 'rejected');
      assert.equal(opRej.committed, false);
      await assert.rejects(
        () => mod.probeAgentsDirectOp(mockClient, dsCfg!, 'op-403'),
        (err: unknown) => err instanceof mod.AgentsApiError && err.status === 403,
      );

      // 7. Plaintext secrets NEVER written to Store, and 401/403 propagate cleanly!
      await assert.rejects(
        () => dsTr.putSecret('codex', { key: 'OPENAI_API_KEY', value: 'sk-super-secret' }),
        (err: unknown) => err instanceof mod.AgentsApiError && err.status === 403 && err.code === 'E_DIRECT_STORE_SECRET_FORBIDDEN',
      );
      assert.equal(calls.some((c) => JSON.stringify(c.body).includes('sk-super-secret')), false);

      const err401Client = {
        ...mockClient,
        directStore: { mode: 'direct' as const, storeBaseUrl: '/stores/s1', principal: 'human:alice' },
        fetch: async () => new Response(JSON.stringify({ code: 'E_AUTH', error: 'auth required' }), { status: 401 }),
      } as unknown as import('@imp/core/host/client').ImpClient;
      await assert.rejects(
        () => mod.createHttpAgentsTransport(err401Client).fetchSessions(),
        (err: unknown) => err instanceof mod.AgentsApiError && err.status === 401,
      );
    } finally {
      if (prevDoc === undefined) delete (globalThis as Record<string, unknown>)['document'];
      else (globalThis as Record<string, unknown>)['document'] = prevDoc;
    }
  });

  it('task-740 (RC S8f): frame-0 partitioned OfflineCache SWR, late-L2 race, offline/fresh skip, 401/403/purge/scope isolation, and overlay safety', async () => {
    const prevHtmlEl = (globalThis as Record<string, unknown>)['HTMLElement'];
    const prevEl = (globalThis as Record<string, unknown>)['Element'];
    const prevCustomEls = (globalThis as Record<string, unknown>)['customElements'];
    const CACHE_SYM = Symbol.for('imp.offlineCache.v1');
    const prevGlobalCache = (globalThis as Record<symbol, unknown>)[CACHE_SYM];

    class FakeNode {
      tagName: string;
      ownerDocument: FakeDoc | null = null;
      parentElement: FakeNode | null = null;
      parentNode: FakeNode | null = null;
      children: FakeNode[] = [];
      attrs = new Map<string, string>();
      dataset: Record<string, string> = {};
      style = { setProperty() {} };
      className = '';
      textContent = '';
      value = '';
      checked = false;
      disabled = false;
      hidden = false;
      options: unknown[] = [];
      isConnected = false;
      tone = 'neutral';
      message = '';
      description = '';
      action = '';
      undo = false;
      undoLabel = 'Undo';
      duration = 6000;
      onAction: (() => void | Promise<void>) | null = null;
      onUndo: (() => void | Promise<void>) | null = null;
      repeatCount = 1;
      dismissed = false;
      listeners = new Map<string, Array<(ev: unknown) => void>>();
      constructor(tag = 'div') { this.tagName = tag.toUpperCase(); }
      setAttribute(k: string, v: string): void { this.attrs.set(k, String(v)); }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      hasAttribute(k: string): boolean { return this.attrs.has(k); }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      toggleAttribute(k: string, on?: boolean): void { if (on ?? !this.hasAttribute(k)) this.setAttribute(k, ''); else this.removeAttribute(k); }
      closest(): null { return null; }
      matches(): boolean { return false; }
      contains(other: unknown): boolean { return other === this || this.children.some((c) => c.contains(other)); }
      addEventListener(type: string, fn: (ev: unknown) => void, opts?: { signal?: AbortSignal }): void {
        const list = this.listeners.get(type) ?? [];
        list.push(fn);
        this.listeners.set(type, list);
        opts?.signal?.addEventListener('abort', () => this.removeEventListener(type, fn), { once: true });
      }
      removeEventListener(type: string, fn: (ev: unknown) => void): void {
        const list = this.listeners.get(type);
        if (list) this.listeners.set(type, list.filter((f) => f !== fn));
      }
      dispatch(type: string, ev: Record<string, unknown> = {}): void {
        for (const fn of [...(this.listeners.get(type) ?? [])]) fn(ev);
      }
      append(...items: unknown[]): void {
        for (const it of items) {
          const isDom = Boolean(it && typeof it === 'object' && 'children' in it && 'tagName' in it);
          const node = isDom ? (it as FakeNode) : Object.assign(new FakeNode('#text'), { textContent: String(it) });
          node.parentElement = this;
          node.parentNode = this;
          node.ownerDocument = this.ownerDocument;
          this.children.push(node);
          const setConn = (n: FakeNode, v: boolean): void => {
            const was = n.isConnected;
            n.isConnected = v;
            for (const c of n.children) setConn(c, v);
            if (v && !was) (n as unknown as { connectedCallback?: () => void }).connectedCallback?.();
            if (!v && was) (n as unknown as { disconnectedCallback?: () => void }).disconnectedCallback?.();
          };
          setConn(node, this.isConnected);
        }
      }
      appendChild<T extends FakeNode>(n: T): T { this.append(n); return n; }
      replaceChildren(...items: unknown[]): void {
        const disconnect = (n: FakeNode): void => {
          const was = n.isConnected;
          n.isConnected = false;
          for (const c of n.children) disconnect(c);
          if (was) (n as unknown as { disconnectedCallback?: () => void }).disconnectedCallback?.();
        };
        for (const c of this.children) { c.parentElement = null; c.parentNode = null; disconnect(c); }
        this.children = [];
        this.append(...items);
      }
      remove(): void {
        if (!this.parentElement) return;
        this.parentElement.children = this.parentElement.children.filter((c) => c !== this);
        this.parentElement = null;
        this.parentNode = null;
        const disconnect = (n: FakeNode): void => {
          const was = n.isConnected;
          n.isConnected = false;
          for (const c of n.children) disconnect(c);
          if (was) (n as unknown as { disconnectedCallback?: () => void }).disconnectedCallback?.();
        };
        disconnect(this);
      }
      bumpDuplicate(dur?: number): void { this.repeatCount += 1; if (dur !== undefined) this.duration = dur; }
      dismiss(): void { this.dismissed = true; this.remove(); }
      querySelectorAll(sel: string): FakeNode[] {
        const out: FakeNode[] = [];
        const attrMatch = /^\[([a-z0-9-]+)(?:="([^"]*)")?\]$/i.exec(sel);
        const walk = (n: FakeNode): void => {
          for (const c of n.children) {
            const hit = attrMatch
              ? (attrMatch[2] !== undefined ? c.getAttribute(attrMatch[1]!) === attrMatch[2] : c.hasAttribute(attrMatch[1]!))
              : c.tagName === sel.toUpperCase();
            if (hit) out.push(c);
            walk(c);
          }
        };
        walk(this);
        return out;
      }
      querySelector(sel: string): FakeNode | null { return this.querySelectorAll(sel)[0] ?? null; }
      allText(): string { return this.textContent + this.children.map((c) => c.allText()).join(''); }
    }
    const ceRegistry = new Map<string, new () => FakeNode>();
    class FakeDoc {
      body = new FakeNode('body');
      documentElement = new FakeNode('html');
      activeElement: FakeNode | null = null;
      nav = { onLine: true };
      defaultView = {
        innerWidth: 1280,
        innerHeight: 800,
        navigator: this.nav,
        getComputedStyle: () => ({ direction: 'ltr', getPropertyValue: () => '' }),
        addEventListener() {},
        removeEventListener() {},
      };
      constructor() {
        this.body.ownerDocument = this;
        this.body.isConnected = true;
        this.documentElement.ownerDocument = this;
      }
      createElement(tag: string): FakeNode {
        const Ctor = ceRegistry.get(tag.toLowerCase());
        const n = Ctor ? new Ctor() : new FakeNode(tag);
        if (!n.tagName) n.tagName = tag.toUpperCase();
        n.ownerDocument = this;
        if (Ctor) {
          const origRemove = n.remove.bind(n);
          n.remove = () => {
            const was = n.isConnected;
            origRemove();
            if (was) (n as unknown as { disconnectedCallback?: () => void }).disconnectedCallback?.();
          };
        }
        return n;
      }
      addEventListener() {}
      removeEventListener() {}
      querySelectorAll(sel: string): FakeNode[] { return this.body.querySelectorAll(sel); }
      querySelector(sel: string): FakeNode | null { return this.body.querySelector(sel); }
    }

    (globalThis as Record<string, unknown>)['HTMLElement'] = FakeNode;
    (globalThis as Record<string, unknown>)['Element'] = FakeNode;
    (globalThis as Record<string, unknown>)['customElements'] = {
      define(name: string, ctor: new () => FakeNode) {
        if (name.toLowerCase() === 'imp-agents-view') ceRegistry.set(name.toLowerCase(), ctor);
      },
      get(name: string) { return ceRegistry.get(name.toLowerCase()); },
    };

    const reactive = await import('@imp/core/reactive');
    const idbMod = await import('@imp/core/idb');
    const panelMod = await import('../agents_panel.ts');
    const { mountAgentsView } = panelMod;
    ceRegistry.set(panelMod.IMP_AGENTS_VIEW_TAG, panelMod.ImpAgentsView as unknown as new () => FakeNode);

    const mkDef = <T,>() => {
      let resolve!: (v: T) => void;
      let reject!: (e: unknown) => void;
      const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej; });
      return { promise, resolve, reject };
    };
    const flush = async () => { for (let i = 0; i < 16; i++) await Promise.resolve(); };

    const mkRt = (id: string, name: string, enabled = true) => ({
      runtime_id: id,
      plugin_id: id,
      display_name: name,
      description: `${name} runtime`,
      provider_family: id,
      contract_version: 1,
      contract_group: 'agent_runtimes',
      contract_group_title: 'Agent Runtimes',
      enabled,
      registered: enabled,
      running: enabled,
      models: [`${id}-model-1`],
      presets: [],
      capabilities: { resume: true, fork: true, revert: true },
    });
    const mkSetup = (plugin: string, summary = `${plugin} ready`, enabled = true) => ({
      plugin,
      enabled,
      has_setup: true,
      state: 'ready' as const,
      badge: 'Ready',
      summary,
      binaries: [],
      secrets: [],
      checked_at_ms: 1000,
    });
    const mkSess = (id: string, rt: string, title: string) => ({
      session_id: id,
      agent_id: rt,
      runtime_id: rt,
      title,
      status: 'ready' as const,
      turn_count: 1,
      checkpoints: [],
    });
    const mkQuota = (bucket: string) => ({
      ok: true,
      now_ms: 2_000_000,
      total_events: 1,
      billed_usd: 0.25,
      shadow_usd: 0,
      buckets: [{
        effective_bucket_key: bucket,
        is_subscription: false,
        event_count: 1,
        totals: { uncached_input_tokens: 100, output_tokens: 50, total_tokens: 150 },
        billed_usd: 0.25,
        shadow_usd: 0,
      }],
      quota_profiles: [],
      quota_snapshots: [],
      quota_wakes: [],
    });

    interface FakeCacheOpts {
      partition?: { instanceId: string; principalHash: string; storeId: string; dbName?: string };
      freshUrls?: ReadonlySet<string>;
      throwPeek?: boolean;
      delayGet?: () => Promise<void>;
      delayPut?: () => Promise<void>;
    }
    const mkFakeCache = (o: FakeCacheOpts = {}) => {
      const l1 = new Map<string, { payload: unknown; stale?: boolean }>();
      const idb = new Map<string, { payload: unknown; stale?: boolean; kind: string; scopeKey: string }>();
      const counts = { peek: 0, get: 0, put: 0, del: 0, clearMem: 0, authReq: 0 };
      const peekArgs: Array<{ key: string; opts?: Record<string, unknown> }> = [];
      const deletedKeys: string[] = [];
      const partition = o.partition;
      const cache = {
        ...(partition ? { partition } : {}),
        peekPage<T = unknown>(key: string, po?: Record<string, unknown>) {
          counts.peek += 1;
          peekArgs.push({ key, ...(po ? { opts: po } : {}) });
          if (o.throwPeek) throw new Error('peek boom');
          if (partition) {
            if (po?.['instanceId'] !== undefined && po['instanceId'] !== partition.instanceId) return null;
            if (po?.['principalHash'] !== undefined && po['principalHash'] !== partition.principalHash) return null;
            if (po?.['storeId'] !== undefined && po['storeId'] !== partition.storeId) return null;
          }
          const hit = l1.get(key) ?? null;
          if (hit?.stale && po?.['allowStale'] === false) return null;
          return hit as { readonly payload: T; readonly stale?: boolean } | null;
        },
        async getPage<T = unknown>(key: string) {
          counts.get += 1;
          if (o.delayGet) await o.delayGet();
          const hit = idb.get(key) ?? null;
          return hit as { readonly payload: T; readonly stale?: boolean } | null;
        },
        async putPage(input: { readonly key: string; readonly scopeKey: string; readonly kind: string; readonly payload: unknown; readonly stale?: boolean }) {
          counts.put += 1;
          if (o.delayPut) await o.delayPut();
          const rec = { payload: input.payload, ...(input.stale !== undefined ? { stale: input.stale } : {}), kind: input.kind, scopeKey: input.scopeKey };
          l1.set(input.key, { payload: input.payload, ...(input.stale !== undefined ? { stale: input.stale } : {}) });
          idb.set(input.key, rec);
          return true;
        },
        async deletePage(key: string) {
          counts.del += 1;
          deletedKeys.push(key);
          l1.delete(key);
          idb.delete(key);
        },
        clearMemory() {
          counts.clearMem += 1;
          l1.clear();
        },
        async handleAuthRequired() {
          counts.authReq += 1;
          l1.clear();
          idb.clear();
        },
        ...(o.freshUrls ? { isUrlFresh: (u: string) => o.freshUrls!.has(u) } : {}),
      };
      return { cache, l1, idb, counts, peekArgs, deletedKeys };
    };

    const aborts: AbortController[] = [];
    const mkCtx = (syncInit: Record<string, unknown> = {}) => {
      const sync = reactive.signal({
        storeId: 'default',
        phase: 'live' as const,
        pendingCount: 0,
        conflictCount: 0,
        unknownCount: 0,
        uiUpdateAvailable: null,
        authRequired: false,
        ...syncInit,
      });
      const paramsSig = reactive.signal<Record<string, unknown>>({});
      const params = {
        get value() { return paramsSig.value; },
        peek: () => paramsSig.peek(),
        subscribe: (fn: (v: Record<string, unknown>) => void) => reactive.effect(() => { fn(paramsSig.value); }),
      };
      const ac = new AbortController();
      aborts.push(ac);
      const ctx = {
        paneId: 'pane:agents',
        params,
        state: { sync },
        theme: reactive.signal({ id: 'default', scheme: 'light', contrast: 'normal', density: 1, textScale: 1, motionScale: 1, reducedMotion: false, forcedColors: false }),
        owner: { id: 'test', onError() {} },
        signal: ac.signal,
        registerCommand() {},
        dispatch: async () => ({ ok: false }),
      };
      return { sync, params, ac, ctx };
    };

    const mkCounts = () => ({ rt: 0, su: 0, se: 0, q: 0, det: 0, tp: 0 });

    try {
      // 1. Frame-0 L1 hit via peekPage (allowStale: true + partition check) BEFORE fetchRuntimes resolves,
      //    then SWR settles and persists validated { v: 1, saved_at_ms, runtimes, plugins, sessions, quota }.
      {
        const doc = new FakeDoc();
        const root = doc.createElement('div');
        doc.body.appendChild(root);
        const fc = mkFakeCache({ partition: { instanceId: 'inst-1', principalHash: 'ph-alice', storeId: 'default', dbName: 'imp-ui-v2:inst-1:ph-alice:default' } });
        fc.l1.set('snap:agents_runtimes', {
          stale: true,
          payload: {
            v: 1,
            saved_at_ms: 1000,
            runtimes: [mkRt('codex', 'Cached Codex')],
            plugins: [mkSetup('codex', 'Cached setup summary')],
            sessions: [mkSess('s-cached', 'codex', 'Cached Session Title')],
            quota: mkQuota('openai:api_key:cached1'),
          },
        });
        const gate = mkDef<void>();
        const calls = mkCounts();
        const { ac, ctx } = mkCtx();
        mountAgentsView(root as unknown as HTMLElement, ctx as never, {
          offlineCache: fc.cache as never,
          transport: {
            fetchRuntimes: async () => { calls.rt++; await gate.promise; return { ok: true, runtimes: [mkRt('claude', 'Live Claude')] }; },
            fetchPluginsSetup: async () => { calls.su++; await gate.promise; return { ok: true, plugins: [mkSetup('claude', 'Live setup')] }; },
            fetchSessions: async () => { calls.se++; await gate.promise; return { ok: true, sessions: [mkSess('s-live', 'claude', 'Live Session Title')], pending_interactions: [] }; },
            fetchSession: async (id) => { calls.det++; return { ok: true, session: mkSess(id, 'claude', 'Live Session Title'), file_checkpoints: [], pending_interactions: [], quota_wakes: [] }; },
            fetchTape: async () => { calls.tp++; return []; },
            fetchQuota: async () => { calls.q++; await gate.promise; return mkQuota('anthropic:api_key:live1'); },
          } as never,
        });
        // Frame 0 synchronously painted cached data BEFORE gate resolves!
        assert.ok(root.allText().includes('Cached Session Title'), 'frame-0 L1 hit renders cached session immediately');
        assert.ok(root.allText().includes('Cached setup summary'), 'frame-0 L1 hit renders cached plugin setup');
        assert.ok(root.allText().includes('cached1'), 'frame-0 L1 hit renders cached quota pill');
        assert.equal(fc.counts.get, 0, 'warm L1 hit skips async getPage');
        assert.equal(fc.peekArgs[0]?.opts?.['allowStale'], true, 'peekPage passes allowStale: true');
        assert.equal(fc.peekArgs[0]?.opts?.['instanceId'], 'inst-1');
        assert.equal(fc.peekArgs[0]?.opts?.['principalHash'], 'ph-alice');
        assert.equal(fc.peekArgs[0]?.opts?.['storeId'], 'default');
        assert.equal(calls.det, 0, 'frame-0 cache hydration does not call hydrateSess before network settles');

        // Resolve network -> updates DOM and persists validated v:1 snapshot.
        gate.resolve();
        await flush();
        assert.ok(root.allText().includes('Live Session Title'), 'SWR replaces cached session with live response');
        assert.equal(fc.counts.put, 1, 'persisted snapshot after successful refresh');
        const saved = fc.idb.get('snap:agents_runtimes');
        assert.ok(saved);
        assert.equal(saved.kind, 'snap');
        assert.equal(saved.scopeKey, 'snap');
        const sp = saved.payload as Record<string, unknown>;
        assert.equal(sp['v'], 1);
        assert.equal(typeof sp['saved_at_ms'], 'number');
        assert.equal((sp['runtimes'] as Array<{ runtime_id: string }>)[0]?.runtime_id, 'claude');
        assert.equal((sp['plugins'] as Array<{ plugin: string }>)[0]?.plugin, 'claude');
        assert.equal((sp['sessions'] as Array<{ session_id: string }>)[0]?.session_id, 's-live');
        assert.ok(sp['quota']);
        ac.abort();
      }

      // 2. Late L2 race (slow getPage resolving AFTER network settlement or AFTER abort is ignored)
      //    + Symbol.for('imp.offlineCache.v1') discovery + offlineCache: null opt-out.
      {
        const slowGet = mkDef<void>();
        const fc = mkFakeCache({
          partition: { instanceId: 'inst-2', principalHash: 'ph-2', storeId: 'default' },
          delayGet: () => slowGet.promise,
        });
        fc.idb.set('snap:agents_runtimes', {
          kind: 'snap',
          scopeKey: 'snap',
          payload: {
            v: 1,
            saved_at_ms: 500,
            runtimes: [mkRt('stale-rt', 'Stale L2 Runtime')],
            plugins: [],
            sessions: [mkSess('s-stale-l2', 'stale-rt', 'Stale L2 Session')],
            quota: null,
          },
        });
        const doc = new FakeDoc();
        const root = doc.createElement('div');
        doc.body.appendChild(root);
        const { ac, ctx } = mkCtx();
        mountAgentsView(root as unknown as HTMLElement, ctx as never, {
          offlineCache: fc.cache as never,
          transport: {
            fetchRuntimes: async () => ({ ok: true, runtimes: [mkRt('fresh-rt', 'Fresh Net Runtime')] }),
            fetchPluginsSetup: async () => ({ ok: true, plugins: [] }),
            fetchSessions: async () => ({ ok: true, sessions: [mkSess('s-fresh', 'fresh-rt', 'Fresh Net Session')], pending_interactions: [] }),
            fetchSession: async (id) => ({ ok: true, session: mkSess(id, 'fresh-rt', 'Fresh Net Session'), file_checkpoints: [], pending_interactions: [], quota_wakes: [] }),
            fetchTape: async () => [],
            fetchQuota: async () => mkQuota('openai:api_key:fresh1'),
          } as never,
        });
        await flush();
        assert.ok(root.allText().includes('Fresh Net Session'), 'network settled first');
        // Now release slow L2 getPage -> must NOT clobber newer network response!
        slowGet.resolve();
        await flush();
        assert.ok(root.allText().includes('Fresh Net Session'), 'late L2 getPage ignored after network settlement');
        assert.equal(root.allText().includes('Stale L2 Session'), false);
        ac.abort();

        // Late L2 resolving after abort/unmount is ignored.
        const slowGet2 = mkDef<void>();
        const fc2 = mkFakeCache({ delayGet: () => slowGet2.promise });
        fc2.idb.set('snap:agents_runtimes', {
          kind: 'snap',
          scopeKey: 'snap',
          payload: { v: 1, saved_at_ms: 500, runtimes: [mkRt('after-abort', 'After Abort')], plugins: [], sessions: [mkSess('s-ab', 'after-abort', 'After Abort Session')], quota: null },
        });
        const root2 = doc.createElement('div');
        doc.body.appendChild(root2);
        const hold = mkDef<void>();
        const m2 = mkCtx();
        mountAgentsView(root2 as unknown as HTMLElement, m2.ctx as never, {
          offlineCache: fc2.cache as never,
          transport: {
            fetchRuntimes: async () => { await hold.promise; return { ok: true, runtimes: [] }; },
            fetchPluginsSetup: async () => ({ ok: true, plugins: [] }),
            fetchSessions: async () => { await hold.promise; return { ok: true, sessions: [], pending_interactions: [] }; },
            fetchSession: async () => { await hold.promise; return { ok: true, session: mkSess('x', 'x', 'x') }; },
            fetchTape: async () => [],
            fetchQuota: async () => { await hold.promise; return mkQuota('b'); },
          } as never,
        });
        m2.ac.abort();
        slowGet2.resolve();
        await flush();
        assert.equal(root2.allText().includes('After Abort Session'), false, 'late L2 after abort ignored');

        // Symbol.for('imp.offlineCache.v1') discovery vs explicit offlineCache: null opt-out.
        const globalFc = mkFakeCache({ partition: { instanceId: 'inst-g', principalHash: 'ph-g', storeId: 'default' } });
        globalFc.l1.set('snap:agents_runtimes', {
          payload: { v: 1, saved_at_ms: 1000, runtimes: [mkRt('g-rt', 'Global Cache RT')], plugins: [], sessions: [mkSess('s-g', 'g-rt', 'Global Symbol Session')], quota: null },
        });
        (globalThis as Record<symbol, unknown>)[CACHE_SYM] = globalFc.cache;
        try {
          const rootOptOut = doc.createElement('div');
          doc.body.appendChild(rootOptOut);
          const mOptOut = mkCtx();
          mountAgentsView(rootOptOut as unknown as HTMLElement, mOptOut.ctx as never, {
            offlineCache: null,
            transport: {
              fetchRuntimes: async () => { await hold.promise; return { ok: true, runtimes: [] }; },
              fetchPluginsSetup: async () => ({ ok: true, plugins: [] }),
              fetchSessions: async () => { await hold.promise; return { ok: true, sessions: [], pending_interactions: [] }; },
              fetchSession: async () => ({ ok: true, session: mkSess('x', 'x', 'x') }),
              fetchTape: async () => [],
              fetchQuota: async () => { await hold.promise; return mkQuota('b'); },
            } as never,
          });
          assert.equal(rootOptOut.allText().includes('Global Symbol Session'), false, 'offlineCache: null ignores global Symbol cache');
          assert.equal(globalFc.counts.peek, 0);
          assert.equal(globalFc.counts.get, 0);
          mOptOut.ac.abort();

          const rootSym = doc.createElement('div');
          doc.body.appendChild(rootSym);
          const mSym = mkCtx();
          mountAgentsView(rootSym as unknown as HTMLElement, mSym.ctx as never, {
            transport: {
              fetchRuntimes: async () => { await hold.promise; return { ok: true, runtimes: [] }; },
              fetchPluginsSetup: async () => ({ ok: true, plugins: [] }),
              fetchSessions: async () => { await hold.promise; return { ok: true, sessions: [], pending_interactions: [] }; },
              fetchSession: async () => ({ ok: true, session: mkSess('x', 'x', 'x') }),
              fetchTape: async () => [],
              fetchQuota: async () => { await hold.promise; return mkQuota('b'); },
            } as never,
          });
          assert.ok(rootSym.allText().includes('Global Symbol Session'), 'omitted offlineCache discovers Symbol.for("imp.offlineCache.v1")');
          mSym.ac.abort();
        } finally {
          if (prevGlobalCache === undefined) delete (globalThis as Record<symbol, unknown>)[CACHE_SYM];
          else (globalThis as Record<symbol, unknown>)[CACHE_SYM] = prevGlobalCache;
        }
      }

      // 3. Malformed/stale-version payloads, offline 0-fetch render (no hydrateSess),
      //    isUrlFresh skip (all 4 monolith URLs, bypassed by explicit Refresh or directStore),
      //    and transient fetchPluginsSetup error preserving valid cached setup.
      {
        const doc = new FakeDoc();
        for (const bad of [
          null,
          'corrupt',
          { v: 2, saved_at_ms: 1000, runtimes: [], plugins: [], sessions: [], quota: null },
          { v: 1, saved_at_ms: Number.NaN, runtimes: [], plugins: [], sessions: [], quota: null },
          { v: 1, saved_at_ms: 1000, runtimes: [{ runtime_id: 42 }], plugins: [], sessions: [], quota: null },
          { v: 1, saved_at_ms: 1000, runtimes: [], plugins: [], sessions: [], quota: { buckets: 'not-array' } },
        ]) {
          const fcBad = mkFakeCache();
          fcBad.l1.set('snap:agents_runtimes', { payload: bad });
          const rBad = doc.createElement('div');
          doc.body.appendChild(rBad);
          const mBad = mkCtx();
          mountAgentsView(rBad as unknown as HTMLElement, mBad.ctx as never, {
            offlineCache: fcBad.cache as never,
            isOffline: () => true,
            transport: {
              fetchRuntimes: async () => ({ ok: true, runtimes: [] }),
              fetchPluginsSetup: async () => ({ ok: true, plugins: [] }),
              fetchSessions: async () => ({ ok: true, sessions: [], pending_interactions: [] }),
              fetchSession: async () => ({ ok: true, session: mkSess('x', 'x', 'x') }),
              fetchTape: async () => [],
              fetchQuota: async () => mkQuota('b'),
            } as never,
          });
          await flush();
          assert.ok(rBad.allText().includes('no saved runtimes are available'), 'corrupt/stale-version payload ignored without throwing');
          mBad.ac.abort();
        }

        // Offline with cached snap: 0 fetch calls (including 0 hydrateSess calls).
        const fcOff = mkFakeCache();
        fcOff.l1.set('snap:agents_runtimes', {
          payload: {
            v: 1,
            saved_at_ms: 1000,
            runtimes: [mkRt('codex', 'Offline Codex')],
            plugins: [mkSetup('codex', 'Offline setup')],
            sessions: [mkSess('s-off', 'codex', 'Offline Cached Session')],
            quota: mkQuota('openai:api_key:off1'),
          },
        });
        const offCalls = mkCounts();
        const rOff = doc.createElement('div');
        doc.body.appendChild(rOff);
        const mOff = mkCtx({ phase: 'offline' });
        mountAgentsView(rOff as unknown as HTMLElement, mOff.ctx as never, {
          offlineCache: fcOff.cache as never,
          isOffline: () => true,
          transport: {
            fetchRuntimes: async () => { offCalls.rt++; return { ok: true, runtimes: [] }; },
            fetchPluginsSetup: async () => { offCalls.su++; return { ok: true, plugins: [] }; },
            fetchSessions: async () => { offCalls.se++; return { ok: true, sessions: [], pending_interactions: [] }; },
            fetchSession: async () => { offCalls.det++; return { ok: true, session: mkSess('s-off', 'codex', 'x') }; },
            fetchTape: async () => { offCalls.tp++; return []; },
            fetchQuota: async () => { offCalls.q++; return mkQuota('b'); },
          } as never,
        });
        await flush();
        assert.ok(rOff.allText().includes('Offline Cached Session'), 'offline renders cached session');
        assert.deepEqual(offCalls, { rt: 0, su: 0, se: 0, q: 0, det: 0, tp: 0 }, 'offline makes 0 network requests');
        mOff.ac.abort();

        // isUrlFresh === true for all 4 monolith endpoints skips redundant background refresh,
        // while explicit user Refresh button and directStore mode still revalidate.
        const all4Fresh = new Set(['/api/agents/runtimes', '/api/plugins/setup', '/api/agents/sessions', '/api/agents/quota']);
        const fcFresh = mkFakeCache({ freshUrls: all4Fresh });
        fcFresh.l1.set('snap:agents_runtimes', {
          payload: {
            v: 1,
            saved_at_ms: 1000,
            runtimes: [mkRt('codex', 'Fresh Codex')],
            plugins: [mkSetup('codex', 'Cached Fresh Setup')],
            sessions: [mkSess('s-fr', 'codex', 'Fresh Cached Session')],
            quota: mkQuota('openai:api_key:fr1'),
          },
        });
        const freshCalls = mkCounts();
        const rFresh = doc.createElement('div');
        doc.body.appendChild(rFresh);
        const mFresh = mkCtx();
        mountAgentsView(rFresh as unknown as HTMLElement, mFresh.ctx as never, {
          offlineCache: fcFresh.cache as never,
          transport: {
            fetchRuntimes: async () => { freshCalls.rt++; return { ok: true, runtimes: [mkRt('codex', 'Fresh Codex')] }; },
            fetchPluginsSetup: async () => { freshCalls.su++; throw new mod.AgentsApiError(500, 'http_error', 'transient setup 500'); },
            fetchSessions: async () => { freshCalls.se++; return { ok: true, sessions: [mkSess('s-fr', 'codex', 'Revalidated Session')], pending_interactions: [] }; },
            fetchSession: async (id) => { freshCalls.det++; return { ok: true, session: mkSess(id, 'codex', 'Revalidated Session'), file_checkpoints: [], pending_interactions: [], quota_wakes: [] }; },
            fetchTape: async () => { freshCalls.tp++; return []; },
            fetchQuota: async () => { freshCalls.q++; return mkQuota('openai:api_key:fr1'); },
          } as never,
        });
        await flush();
        assert.ok(rFresh.allText().includes('Fresh Cached Session'));
        assert.deepEqual(freshCalls, { rt: 0, su: 0, se: 0, q: 0, det: 0, tp: 0 }, 'isUrlFresh=true on all 4 monolith URLs skips redundant refresh');

        // Explicit user Refresh click still revalidates AND transient 500 on fetchPluginsSetup preserves cached setup.
        rFresh.querySelector('[data-testid="agents-refresh"]')!.dispatch('click');
        await flush();
        assert.equal(freshCalls.rt, 1, 'explicit Refresh button revalidates even when isUrlFresh=true');
        assert.ok(rFresh.allText().includes('Revalidated Session'));
        assert.ok(rFresh.allText().includes('Cached Fresh Setup'), 'transient fetchPluginsSetup 500 preserves valid cached setup');
        mFresh.ac.abort();

        // Direct-store mode still revalidates even when isUrlFresh reports true for monolith URLs.
        const dsCalls = mkCounts();
        const rDs = doc.createElement('div');
        doc.body.appendChild(rDs);
        const mDs = mkCtx();
        mountAgentsView(rDs as unknown as HTMLElement, mDs.ctx as never, {
          offlineCache: fcFresh.cache as never,
          directStore: true,
          transport: {
            fetchRuntimes: async () => { dsCalls.rt++; return { ok: true, runtimes: [mkRt('codex', 'DS Codex')] }; },
            fetchPluginsSetup: async () => { dsCalls.su++; return { ok: true, plugins: [] }; },
            fetchSessions: async () => { dsCalls.se++; return { ok: true, sessions: [mkSess('s-ds', 'codex', 'Direct Store Live')], pending_interactions: [] }; },
            fetchSession: async (id) => { dsCalls.det++; return { ok: true, session: mkSess(id, 'codex', 'Direct Store Live'), file_checkpoints: [], pending_interactions: [], quota_wakes: [] }; },
            fetchTape: async () => { dsCalls.tp++; return []; },
            fetchQuota: async () => { dsCalls.q++; return mkQuota('openai:api_key:ds1'); },
          } as never,
        });
        await flush();
        assert.equal(dsCalls.rt, 1, 'direct-store mode bypasses monolith isUrlFresh skip and revalidates');
        assert.ok(rDs.allText().includes('Direct Store Live'));
        mDs.ac.abort();
      }

      // 4. 401, 403, isAgentsSyncAuthRequired, onCrossTabPurge (including blocking in-flight putPage),
      //    and cross-store / cross-partition isolation (a -> b never leaks a or deletes a).
      {
        const doc = new FakeDoc();
        // 4a. 401 wipes in-memory state + deletes snap + blocks in-flight stale putPage.
        const putGate = mkDef<void>();
        const fc401 = mkFakeCache({
          partition: { instanceId: 'inst-sec', principalHash: 'ph-sec', storeId: 'default', dbName: 'imp-ui-v2:inst-sec:ph-sec:default' },
          delayPut: () => putGate.promise,
        });
        fc401.l1.set('snap:agents_runtimes', {
          payload: {
            v: 1,
            saved_at_ms: 1000,
            runtimes: [mkRt('codex', 'Secret Codex')],
            plugins: [mkSetup('codex', 'Secret setup')],
            sessions: [mkSess('s-sec', 'codex', 'Secret Session')],
            quota: mkQuota('openai:api_key:sec1'),
          },
        });
        let failMode: 'ok' | '401' | '403' = 'ok';
        const rSec = doc.createElement('div');
        doc.body.appendChild(rSec);
        const mSec = mkCtx();
        mountAgentsView(rSec as unknown as HTMLElement, mSec.ctx as never, {
          offlineCache: fc401.cache as never,
          transport: {
            fetchRuntimes: async () => {
              if (failMode === '401') throw new mod.AgentsApiError(401, 'auth_required', 'unauthorized');
              if (failMode === '403') throw new mod.AgentsApiError(403, 'E_FORBIDDEN', 'store denied');
              return { ok: true, runtimes: [mkRt('codex', 'Secret Codex')] };
            },
            fetchPluginsSetup: async () => ({ ok: true, plugins: [mkSetup('codex', 'Secret setup')] }),
            fetchSessions: async () => ({ ok: true, sessions: [mkSess('s-sec', 'codex', 'Secret Session')], pending_interactions: [] }),
            fetchSession: async (id) => ({ ok: true, session: mkSess(id, 'codex', 'Secret Session'), file_checkpoints: [], pending_interactions: [], quota_wakes: [] }),
            fetchTape: async () => [],
            fetchQuota: async () => mkQuota('openai:api_key:sec1'),
          } as never,
        });
        // Initial refresh completes fetch and starts slow putPage.
        await flush();
        assert.equal(fc401.counts.put, 1, 'initial putPage started and held');
        // Now trigger authRequired while putPage is still in flight!
        mSec.sync.value = { ...mSec.sync.peek(), authRequired: true };
        assert.equal(rSec.allText().includes('Secret Session'), false, 'sync.authRequired synchronously wipes DOM');
        assert.equal(fc401.l1.size, 0, 'sync.authRequired wipes L1');
        // Release the stale in-flight putPage -> must be evicted immediately after settling!
        putGate.resolve();
        await flush();
        assert.equal(fc401.l1.has('snap:agents_runtimes'), false, 'stale in-flight putPage blocked/evicted after auth wipe');
        assert.equal(fc401.idb.has('snap:agents_runtimes'), false, 'stale in-flight putPage evicted from IDB');

        // Re-auth, re-seed, then test HTTP 401 from refreshAll.
        const fc401b = mkFakeCache({ partition: { instanceId: 'inst-sec', principalHash: 'ph-sec', storeId: 'default', dbName: 'imp-ui-v2:inst-sec:ph-sec:default' } });
        fc401b.l1.set('snap:agents_runtimes', {
          payload: { v: 1, saved_at_ms: 1000, runtimes: [mkRt('codex', 'Codex 401')], plugins: [], sessions: [mkSess('s-401', 'codex', 'Session 401')], quota: mkQuota('openai:api_key:q401') },
        });
        fc401b.idb.set('snap:agents_runtimes', { kind: 'snap', scopeKey: 'snap', payload: fc401b.l1.get('snap:agents_runtimes')!.payload });
        failMode = '401';
        const r401 = doc.createElement('div');
        doc.body.appendChild(r401);
        const m401 = mkCtx();
        mountAgentsView(r401 as unknown as HTMLElement, m401.ctx as never, {
          offlineCache: fc401b.cache as never,
          transport: {
            fetchRuntimes: async () => { throw new mod.AgentsApiError(401, 'auth_required', 'expired'); },
            fetchPluginsSetup: async () => ({ ok: true, plugins: [] }),
            fetchSessions: async () => ({ ok: true, sessions: [], pending_interactions: [] }),
            fetchSession: async () => ({ ok: true, session: mkSess('x', 'x', 'x') }),
            fetchTape: async () => [],
            fetchQuota: async () => mkQuota('b'),
          } as never,
        });
        await flush();
        assert.equal(r401.allText().includes('Session 401'), false, '401 wipes in-memory sessions from DOM');
        assert.equal(r401.allText().includes('q401'), false, '401 wipes in-memory quota from DOM');
        assert.equal(fc401b.l1.size, 0, '401 deletes snap from L1');
        assert.equal(fc401b.idb.size, 0, '401 deletes snap from IDB');
        assert.ok(fc401b.counts.del >= 1 || fc401b.counts.authReq >= 1);
        m401.ac.abort();
        mSec.ac.abort();

        // 4b. HTTP 403 evicts the denied store snap without calling handleAuthRequired.
        const fc403 = mkFakeCache({ partition: { instanceId: 'inst-403', principalHash: 'ph-403', storeId: 'store-denied' } });
        fc403.l1.set('snap:agents_runtimes:store-denied', {
          payload: { v: 1, saved_at_ms: 1000, runtimes: [mkRt('codex', 'Revoked Codex')], plugins: [], sessions: [mkSess('s-rev', 'codex', 'Revoked Session')], quota: mkQuota('openai:api_key:rev1') },
        });
        fc403.idb.set('snap:agents_runtimes:store-denied', { kind: 'snap', scopeKey: 'snap', payload: fc403.l1.get('snap:agents_runtimes:store-denied')!.payload });
        const r403 = doc.createElement('div');
        doc.body.appendChild(r403);
        const m403 = mkCtx({ storeId: 'store-denied' });
        mountAgentsView(r403 as unknown as HTMLElement, m403.ctx as never, {
          offlineCache: fc403.cache as never,
          storeId: 'store-denied',
          transport: {
            fetchRuntimes: async () => ({ ok: true, runtimes: [mkRt('codex', 'Revoked Codex')] }),
            fetchPluginsSetup: async () => { throw new mod.AgentsApiError(403, 'E_FORBIDDEN', 'revoked'); },
            fetchSessions: async () => ({ ok: true, sessions: [], pending_interactions: [] }),
            fetchSession: async () => ({ ok: true, session: mkSess('x', 'x', 'x') }),
            fetchTape: async () => [],
            fetchQuota: async () => mkQuota('b'),
          } as never,
        });
        await flush();
        assert.equal(r403.allText().includes('Revoked Session'), false, '403 clears revoked in-memory data from DOM');
        assert.equal(fc403.deletedKeys.includes('snap:agents_runtimes:store-denied'), true, '403 evicts current store snap key');
        assert.equal(fc403.counts.authReq, 0, '403 does not trigger global handleAuthRequired');
        m403.ac.abort();

        // 4c. Matching onCrossTabPurge wipes state & deletes snap; non-matching purge leaves it intact.
        const fcPurge = mkFakeCache({ partition: { instanceId: 'inst-p1', principalHash: 'ph-p1', storeId: 'default', dbName: 'imp-ui-v2:inst-p1:ph-p1:default' } });
        fcPurge.l1.set('snap:agents_runtimes', {
          payload: { v: 1, saved_at_ms: 1000, runtimes: [mkRt('codex', 'Purge Codex')], plugins: [], sessions: [mkSess('s-p', 'codex', 'Purgeable Session')], quota: mkQuota('openai:api_key:p1') },
        });
        fcPurge.idb.set('snap:agents_runtimes', { kind: 'snap', scopeKey: 'snap', payload: fcPurge.l1.get('snap:agents_runtimes')!.payload });
        const holdP = mkDef<void>();
        const rPurge = doc.createElement('div');
        doc.body.appendChild(rPurge);
        const mPurge = mkCtx();
        mountAgentsView(rPurge as unknown as HTMLElement, mPurge.ctx as never, {
          offlineCache: fcPurge.cache as never,
          transport: {
            fetchRuntimes: async () => { await holdP.promise; return { ok: true, runtimes: [] }; },
            fetchPluginsSetup: async () => ({ ok: true, plugins: [] }),
            fetchSessions: async () => { await holdP.promise; return { ok: true, sessions: [], pending_interactions: [] }; },
            fetchSession: async () => ({ ok: true, session: mkSess('x', 'x', 'x') }),
            fetchTape: async () => [],
            fetchQuota: async () => { await holdP.promise; return mkQuota('b'); },
          } as never,
        });
        assert.ok(rPurge.allText().includes('Purgeable Session'));
        await idbMod.purgeInstance('inst-other', { indexedDB: null });
        assert.ok(rPurge.allText().includes('Purgeable Session'), 'non-matching cross-tab purge leaves state intact');
        await idbMod.purgeInstance('inst-p1', { indexedDB: null });
        assert.equal(rPurge.allText().includes('Purgeable Session'), false, 'matching cross-tab purge wipes DOM');
        assert.equal(fcPurge.l1.has('snap:agents_runtimes'), false, 'matching cross-tab purge deletes snap');
        mPurge.ac.abort();

        // 4d. Store switch a -> b resets in-memory state, never leaks a into b, never deletes a;
        //     mismatched cache.partition (instanceId/principalHash/storeId) is rejected fail-closed.
        const fcStoreA = mkFakeCache({ partition: { instanceId: 'inst-sw', principalHash: 'ph-a', storeId: 'store-a' } });
        fcStoreA.l1.set('snap:agents_runtimes:store-a', {
          payload: { v: 1, saved_at_ms: 1000, runtimes: [mkRt('codex', 'Store A Codex')], plugins: [], sessions: [mkSess('s-a', 'codex', 'Store A Session')], quota: mkQuota('openai:api_key:sa1') },
        });
        fcStoreA.idb.set('snap:agents_runtimes:store-a', { kind: 'snap', scopeKey: 'snap', payload: fcStoreA.l1.get('snap:agents_runtimes:store-a')!.payload });
        const holdB = mkDef<void>();
        const rSw = doc.createElement('div');
        doc.body.appendChild(rSw);
        const mSw = mkCtx({ storeId: 'store-a' });
        let curFetchStore = 'store-a';
        mountAgentsView(rSw as unknown as HTMLElement, mSw.ctx as never, {
          offlineCache: fcStoreA.cache as never,
          transport: {
            fetchRuntimes: async () => { if (curFetchStore === 'store-b') await holdB.promise; return { ok: true, runtimes: [mkRt('codex', `Codex ${curFetchStore}`)] }; },
            fetchPluginsSetup: async () => ({ ok: true, plugins: [] }),
            fetchSessions: async () => { if (curFetchStore === 'store-b') await holdB.promise; return { ok: true, sessions: [mkSess(`s-${curFetchStore}`, 'codex', `Session ${curFetchStore}`)], pending_interactions: [] }; },
            fetchSession: async (id) => ({ ok: true, session: mkSess(id, 'codex', `Session ${curFetchStore}`), file_checkpoints: [], pending_interactions: [], quota_wakes: [] }),
            fetchTape: async () => [],
            fetchQuota: async () => mkQuota(`openai:api_key:${curFetchStore}`),
          } as never,
        });
        assert.ok(rSw.allText().includes('Store A Session'), 'store-a hydrated on frame 0');
        curFetchStore = 'store-b';
        mSw.sync.value = { ...mSw.sync.peek(), storeId: 'store-b' };
        assert.equal(rSw.allText().includes('Store A Session'), false, 'store switch a->b clears store-a DOM immediately');
        assert.equal(fcStoreA.deletedKeys.length, 0, 'store switch a->b never deletes store-a cached page');
        assert.ok(fcStoreA.l1.has('snap:agents_runtimes:store-a'), 'store-a cached page preserved');
        mSw.ac.abort();

        // Mismatched instanceId on client vs cache.partition never reads or writes.
        const rMis = doc.createElement('div');
        doc.body.appendChild(rMis);
        const mMis = mkCtx({ storeId: 'store-a' });
        mountAgentsView(rMis as unknown as HTMLElement, mMis.ctx as never, {
          client: { instanceId: 'inst-different', baseUrl: '' } as never,
          offlineCache: fcStoreA.cache as never,
          transport: {
            fetchRuntimes: async () => ({ ok: true, runtimes: [mkRt('codex', 'Different Inst')] }),
            fetchPluginsSetup: async () => ({ ok: true, plugins: [] }),
            fetchSessions: async () => ({ ok: true, sessions: [mkSess('s-diff', 'codex', 'Different Inst Session')], pending_interactions: [] }),
            fetchSession: async (id) => ({ ok: true, session: mkSess(id, 'codex', 'Different Inst Session'), file_checkpoints: [], pending_interactions: [], quota_wakes: [] }),
            fetchTape: async () => [],
            fetchQuota: async () => mkQuota('openai:api_key:diff1'),
          } as never,
        });
        const putsBeforeMis = fcStoreA.counts.put;
        assert.equal(rMis.allText().includes('Store A Session'), false, 'mismatched instanceId never reads store-a cache');
        await flush();
        assert.equal(fcStoreA.counts.put, putsBeforeMis, 'mismatched instanceId never writes into store-a cache');
        mMis.ac.abort();
      }

      // 5. Pending optimistic overlays remain intact across cache hydration and SWR settlement.
      {
        const doc = new FakeDoc();
        const rOv = doc.createElement('div');
        doc.body.appendChild(rOv);
        const fcOv = mkFakeCache();
        fcOv.l1.set('snap:agents_runtimes', {
          stale: true,
          payload: {
            v: 1,
            saved_at_ms: 1000,
            runtimes: [mkRt('codex', 'Overlay Codex', false)],
            plugins: [mkSetup('codex', 'Disabled cached', false)],
            sessions: [mkSess('s-ov', 'codex', 'Overlay Session')],
            quota: null,
          },
        });
        const swrGate = mkDef<void>();
        const togGate = mkDef<void>();
        const mOv = mkCtx();
        mountAgentsView(rOv as unknown as HTMLElement, mOv.ctx as never, {
          offlineCache: fcOv.cache as never,
          transport: {
            fetchRuntimes: async () => { await swrGate.promise; return { ok: true, runtimes: [mkRt('codex', 'Overlay Codex', false)] }; },
            fetchPluginsSetup: async () => { await swrGate.promise; return { ok: true, plugins: [mkSetup('codex', 'Disabled server', false)] }; },
            fetchSessions: async () => { await swrGate.promise; return { ok: true, sessions: [mkSess('s-ov', 'codex', 'Overlay Session')], pending_interactions: [] }; },
            fetchSession: async (id) => ({ ok: true, session: mkSess(id, 'codex', 'Overlay Session'), file_checkpoints: [], pending_interactions: [], quota_wakes: [] }),
            fetchTape: async () => [],
            fetchQuota: async () => { await swrGate.promise; return mkQuota('openai:api_key:ov1'); },
            togglePlugin: () => togGate.promise,
          } as never,
        });
        // Frame-0 cached runtime is disabled ('neutral'); user clicks Enable immediately while SWR is still in flight.
        assert.equal(rOv.querySelector('[data-testid="runtime-setup-banner"]')?.getAttribute('data-tone'), 'neutral');
        rOv.querySelector('[data-testid="runtime-enable-toggle"]')!.dispatch('click');
        assert.equal(rOv.querySelector('[data-testid="runtime-setup-banner"]')?.getAttribute('data-tone'), 'ok', 'optimistic overlay applied immediately on frame-0 hydrated view');
        // Background SWR settles with pre-toggle enabled: false -> must NOT drop the active optimistic overlay!
        swrGate.resolve();
        await flush();
        assert.equal(rOv.querySelector('[data-testid="runtime-setup-banner"]')?.getAttribute('data-tone'), 'ok', 'SWR settlement preserves active optimistic overlay');
        mOv.ac.abort();
      }

      // 6. WidgetRegistry mount with workbench-projected params ({ view, store, selfId, ... }),
      //    abort/unmount + remount cleanly, and zero-400 empty direct-store table_revs probe.
      {
        const { createWidgetRegistry } = await import('@imp/core/widgets');
        const entryMod = await import('../index.ts');
        const storeCalls: Array<{ readonly path: string; readonly body: unknown }> = [];
        const emptyDirectClient = {
          baseUrl: '',
          instanceId: 'empty-ds',
          resolveUrl: (p: string) => p,
          isPluginAssetUrl: () => false,
          openSse: (p: string) => ({ url: p, close: () => {}, addEventListener: () => {}, removeEventListener: () => {} } as unknown as import('@imp/core/host/client').EventSourceLike),
          fetchBlobObjectUrl: async () => '',
          async json<T>(p: string, init?: RequestInit): Promise<T> {
            return (await this.fetch(p, init)).json() as Promise<T>;
          },
          async fetch(p: string, init?: RequestInit): Promise<Response> {
            const rawBody = typeof init?.body === 'string' ? JSON.parse(init.body) as unknown : null;
            storeCalls.push({ path: p, body: rawBody });
            if (p === '/config.json') {
              return new Response(JSON.stringify({ stores: [{ id: 'default', url: '/stores/default' }], activeStoreId: 'default' }), { status: 200 });
            }
            if (p === '/stores/default/api/v1/table_revs') {
              return new Response(JSON.stringify({ revs: {} }), { status: 200 });
            }
            if (p === '/stores/default/api/v1/query') {
              return new Response(JSON.stringify({ result: { items: [], exhausted: true } }), { status: 200 });
            }
            if (p === '/stores/default/api/v1/read') {
              return new Response(JSON.stringify({ ok: false, code: 'E_BAD_REQUEST', error: 'unknown table' }), { status: 400 });
            }
            throw new Error(`unexpected request: ${p}`);
          },
        } as unknown as import('@imp/core/host/client').ImpClient;

        const directTransport = panelMod.createDirectAgentsTransport(emptyDirectClient, {
          storeId: 'default',
          storeBaseUrl: '/stores/default',
          principal: 'human:owner',
        });
        const [rts, setup, sessions, quota] = await Promise.all([
          directTransport.fetchRuntimes(),
          directTransport.fetchPluginsSetup(),
          directTransport.fetchSessions(),
          directTransport.fetchQuota(),
        ]);
        assert.deepEqual(rts.runtimes, []);
        assert.deepEqual(setup.plugins, []);
        assert.deepEqual(sessions.sessions, []);
        assert.deepEqual(quota.buckets, []);
        assert.equal(
          storeCalls.filter((c) => c.path.endsWith('/api/v1/read')).length,
          0,
          'unregistered tables absent from table_revs emit 0 TableQuery reads (0 HTTP 400s)',
        );
        assert.equal(
          storeCalls.filter((c) => c.path.endsWith('/api/v1/commit')).length,
          0,
          'read-only open emits 0 store writes',
        );
        assert.ok(
          storeCalls.some((c) => c.path === '/stores/default/api/v1/table_revs'),
          'direct transport probes table_revs before querying optional plugin tables',
        );

        const syncSig = reactive.signal({ phase: 'live', state: 'live', storeId: 'default', authRequired: false });
        const themeSig = reactive.signal({ id: 'default', scheme: 'light', contrast: 'normal', density: 1, textScale: 1, motionScale: 1, reducedMotion: false, forcedColors: false });
        const reg = createWidgetRegistry({ state: { sync: syncSig } as never, theme: themeSig as never });
        entryMod.registerWidgets(reg, {
          client: emptyDirectClient,
          directStore: { mode: 'direct', storeId: 'default', storeBaseUrl: '/stores/default' },
          offlineCache: null,
          getStoreId: () => 'default',
          getViewerUserName: () => 'human:owner',
        });

        const doc = new FakeDoc();
        const rReg = doc.createElement('div');
        doc.body.appendChild(rReg);

        const settle = async (): Promise<void> => {
          for (let i = 0; i < 50 && rReg.querySelector('[data-testid="agents-loading"]'); i++) await new Promise((r) => { setImmediate(r); });
        };
        const ac1 = new AbortController();
        aborts.push(ac1);
        const mounted = await reg.mount({
          kind: entryMod.AGENTS_RUNTIMES_VIEW_ID,
          paneId: 'slot:agents.runtimes',
          root: rReg as unknown as HTMLElement,
          signal: ac1.signal,
          params: { view: 'runtimes', store: 'default', selfId: 'human:owner', session: '', runtime: '' },
        });
        assert.equal(rReg.children.length, 1, 'agents.runtimes mounts imp-agents-view with host-projected params');
        assert.equal(rReg.querySelectorAll('[data-testid="agents-loading"]').length, 1, 'shows loading, not an empty state, before the first read');
        await settle();
        assert.equal(rReg.querySelectorAll('[data-testid="agents-runtime-card"]').length, 1, 'mounted view renders agents-runtime-card');
        mounted.setParams({ view: 'runtimes', store: 'default', selfId: 'human:owner', runtime: 'codex', q: '' });

        ac1.abort();
        assert.equal(rReg.children.length, 0, 'abort unmounts view cleanly');

        const ac2 = new AbortController();
        aborts.push(ac2);
        const remounted = await reg.mount({
          kind: entryMod.AGENTS_RUNTIMES_VIEW_ID,
          paneId: 'slot:agents.runtimes',
          root: rReg as unknown as HTMLElement,
          signal: ac2.signal,
          params: { view: 'runtimes', session: 'sess-1', runtime: 'codex', selfId: 'human:owner' },
        });
        assert.equal(rReg.children.length, 1, 'remount produces exactly one imp-agents-view');
        await settle();
        assert.equal(rReg.querySelectorAll('[data-testid="agents-runtime-card"]').length, 1, 'remounted view renders agents-runtime-card');
        remounted.unmount();
        assert.equal(rReg.children.length, 0, 'explicit unmount cleans root');
        ac2.abort();
      }

      // 7. task-7684: Active unlisted ACP/standing runtime sessions (e.g. lead-agy) count toward
      //    the ready-runtimes header and suppress the misleading "No agent runtime plugins enabled yet." copy.
      {
        const renderCase = async (
          rts: ReadonlyArray<ReturnType<typeof mkRt>>,
          sess: ReadonlyArray<Record<string, unknown>>,
        ) => {
          const doc = new FakeDoc();
          const root = doc.createElement('div');
          doc.body.appendChild(root);
          const m = mkCtx();
          mountAgentsView(root as unknown as HTMLElement, m.ctx as unknown as Parameters<typeof mountAgentsView>[1], {
            offlineCache: null,
            transport: {
              fetchRuntimes: async () => ({ ok: true, runtimes: rts }),
              fetchPluginsSetup: async () => ({ ok: true, plugins: [] }),
              fetchSessions: async () => ({ ok: true, sessions: sess, pending_interactions: [] }),
              fetchSession: async (id: string) => ({
                ok: true,
                session: sess.find((s) => s['session_id'] === id) ?? sess[0],
                file_checkpoints: [],
                pending_interactions: [],
                quota_wakes: [],
              }),
              fetchTape: async () => [],
              fetchQuota: async () => mkQuota('agy:provider:quota'),
            } as unknown as NonNullable<NonNullable<Parameters<typeof mountAgentsView>[2]>['transport']>,
          });
          await flush();
          const headerText = root.querySelector('header')?.allText() ?? '';
          const card = root.querySelector('[data-testid="agents-runtime-card"]');
          const cardText = card?.allText() ?? '';
          const noteText = root.querySelector('[data-testid="agents-active-runtime-note"]')?.allText() ?? null;
          const setupText = root.querySelector('[data-testid="open-provider-setup"]')?.allText() ?? null;
          const hasToggle = Boolean(root.querySelector('[data-testid="runtime-enable-toggle"]'));
          m.ac.abort();
          return { headerText, cardText, noteText, setupText, hasToggle };
        };

        const leadAgy = { ...mkSess('asess-1', 'acp', ''), agent_id: 'lead-agy', status: 'waiting_interaction' };
        const c1 = await renderCase([], [leadAgy]);
        assert.ok(c1.headerText.includes('1/1 runtime ready · 1 active session'), c1.headerText);
        assert.equal(c1.cardText.includes('No agent runtime plugins enabled yet.'), false, c1.cardText);
        assert.equal(c1.noteText, 'Active runtime running: acp (lead-agy). Configure or add providers in Settings \u2192 Providers.');
        assert.equal(c1.setupText, 'Manage providers');
        assert.equal(c1.hasToggle, false, 'unlisted session runtime must not render a synthetic plugin toggle');

        // Two active sessions sharing the same runtime_id deduplicate to 1/1.
        const workerAgy = { ...mkSess('asess-2', 'acp', ''), agent_id: 'worker-agy', status: 'running' };
        const c2 = await renderCase([], [leadAgy, workerAgy]);
        assert.ok(c2.headerText.includes('1/1 runtime ready · 2 active sessions'), c2.headerText);
        assert.ok(c2.noteText?.includes('acp (lead-agy, worker-agy)'), String(c2.noteText));

        // Catalog-present runtime is not double-counted; distinct unlisted runtime adds cleanly.
        const claudeSess = { ...mkSess('asess-3', 'claude', ''), agent_id: 'claude', status: 'ready' };
        const c3 = await renderCase([mkRt('claude', 'Claude')], [claudeSess, leadAgy]);
        assert.ok(c3.headerText.includes('2/2 runtimes ready · 2 active sessions'), c3.headerText);
        assert.equal(c3.noteText, null);

        // Failed/disconnected non-closed session counts as 0/1 ready (not falsely ready).
        const failedAgy = { ...leadAgy, status: 'failed' };
        const c4 = await renderCase([], [failedAgy]);
        assert.ok(c4.headerText.includes('0/1 runtime ready · 1 active session'), c4.headerText);
        assert.equal(c4.cardText.includes('No agent runtime plugins enabled yet.'), false, c4.cardText);
        assert.ok(c4.noteText?.includes('disconnected or failed: acp (lead-agy)'), String(c4.noteText));

        // Mixed ready + disconnected unlisted runtimes label the unavailable one clearly.
        const discCodex = { ...mkSess('asess-4', 'codex', ''), agent_id: 'codex', status: 'disconnected' };
        const c5 = await renderCase([], [leadAgy, discCodex]);
        assert.ok(c5.headerText.includes('1/2 runtimes ready · 2 active sessions'), c5.headerText);
        assert.ok(c5.noteText?.includes('codex \u2014 unavailable'), String(c5.noteText));

        // Closed-only session keeps 0/0 and the original empty-state copy.
        const closedAgy = { ...leadAgy, status: 'closed' };
        const c6 = await renderCase([], [closedAgy]);
        assert.ok(c6.headerText.includes('0/0 runtimes ready · 0 active sessions'), c6.headerText);
        assert.ok(c6.cardText.includes('No agent runtime plugins enabled yet.'), c6.cardText);
        assert.equal(c6.setupText, 'Set up providers');
      }
    } finally {
      for (const a of aborts) if (!a.signal.aborted) a.abort();
      if (prevGlobalCache === undefined) delete (globalThis as Record<symbol, unknown>)[CACHE_SYM];
      else (globalThis as Record<symbol, unknown>)[CACHE_SYM] = prevGlobalCache;
      if (prevHtmlEl === undefined) delete (globalThis as Record<string, unknown>)['HTMLElement'];
      else (globalThis as Record<string, unknown>)['HTMLElement'] = prevHtmlEl;
      if (prevEl === undefined) delete (globalThis as Record<string, unknown>)['Element'];
      else (globalThis as Record<string, unknown>)['Element'] = prevEl;
      if (prevCustomEls === undefined) delete (globalThis as Record<string, unknown>)['customElements'];
      else (globalThis as Record<string, unknown>)['customElements'] = prevCustomEls;
    }
  });
});
