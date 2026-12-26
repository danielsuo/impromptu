// Behavioral unit tests for `plugins/agents/ui/` models, write-only secret transport, unified
// `effective_bucket_key` quota pills, inline interaction decisions, and SSE tape coalescing.

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const AGENTS_UI = resolve(HERE, '..');
const REPO_ROOT = resolve(AGENTS_UI, '..', '..', '..');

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

const mod = await import('../agents_model.ts');
const { createImpClient } = await import('@imp/core/host/client');

describe('plugins/agents/ui behavioral model & transport', () => {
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
      #setConn(on: boolean): void {
        this.isConnected = on;
        for (const c of this.children) c.#setConn(on);
      }
      append(...items: unknown[]): void {
        for (const it of items) {
          const node = it instanceof FakeNode ? it : Object.assign(new FakeNode('#text'), { textContent: String(it) });
          node.parentElement = this;
          node.parentNode = this;
          node.ownerDocument = this.ownerDocument;
          this.children.push(node);
          node.#setConn(this.isConnected);
        }
      }
      appendChild<T extends FakeNode>(n: T): T { this.append(n); return n; }
      replaceChildren(...items: unknown[]): void {
        for (const c of this.children) { c.parentElement = null; c.parentNode = null; c.#setConn(false); }
        this.children = [];
        this.append(...items);
      }
      remove(): void {
        if (!this.parentElement) return;
        this.parentElement.children = this.parentElement.children.filter((c) => c !== this);
        this.parentElement = null;
        this.parentNode = null;
        this.#setConn(false);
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
    } finally {
      if (view.isConnected) { view.remove(); view.disconnectedCallback(); }
      if (prevHtmlEl === undefined) delete (globalThis as Record<string, unknown>)['HTMLElement'];
      else (globalThis as Record<string, unknown>)['HTMLElement'] = prevHtmlEl;
      if (prevEl === undefined) delete (globalThis as Record<string, unknown>)['Element'];
      else (globalThis as Record<string, unknown>)['Element'] = prevEl;
    }
  });
});
