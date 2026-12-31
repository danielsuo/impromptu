// Unit tests for declarative harness-provider onboarding helpers, zero-echo format guidance,
// filtering, HTTP API contract, and static hygiene (zero hardcoded colors/100vw/unsafe sinks).

import assert from 'node:assert/strict';
import {existsSync, readFileSync} from 'node:fs';
import {registerHooks} from 'node:module';
import {dirname, extname, resolve} from 'node:path';
import {describe, it} from 'node:test';
import {fileURLToPath, pathToFileURL} from 'node:url';

import type {ProviderSetupReport} from '../provider_onboarding.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const WB_UI = resolve(HERE, '..');
const REPO_ROOT = resolve(WB_UI, '..', '..', '..');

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
  (globalThis as Record<string, unknown>)['HTMLElement'] = class {};
}

const mod = await import('../provider_onboarding.ts');
const { createImpClient } = await import('@imp/core/host/client');

function makeReport(over: Partial<ProviderSetupReport> = {}): ProviderSetupReport {
  return {
    plugin: 'alpha',
    enabled: false,
    default_enabled: false,
    is_harness_provider: true,
    has_setup: true,
    state: 'needs_secret',
    badge: 'Secret Required',
    summary: 'Missing ALPHA_API_KEY.',
    secrets: [{ key: 'ALPHA_API_KEY', label: 'Alpha key', present: false, key_prefix: 'al-' }],
    onboarding: {
      docs_url: 'https://docs.example.com/alpha',
      freshness: { status: 'fresh', last_verified: '2026-12-24', max_age_days: 90 },
      auto_detected: { already_authenticated: false, binaries_ready: true },
      steps: [{ id: 'secret', kind: 'secret', title: 'Add Alpha key', body: 'Paste it.', status: 'action_required' }],
    },
    ...over,
  };
}

describe('provider_onboarding pure contracts', () => {
  it('safeHttpsUrl accepts only strict https URLs without whitespace or credentials', () => {
    assert.equal(mod.safeHttpsUrl('https://console.example.com/keys'), 'https://console.example.com/keys');
    assert.equal(mod.safeHttpsUrl('http://console.example.com/keys'), null);
    assert.equal(mod.safeHttpsUrl('javascript:alert(1)'), null);
    assert.equal(mod.safeHttpsUrl('data:text/html,hi'), null);
    assert.equal(mod.safeHttpsUrl('https://user:pass@console.example.com/keys'), null);
    assert.equal(mod.safeHttpsUrl('https://console.example.com/a b'), null);
    assert.equal(mod.safeHttpsUrl(''), null);
    assert.equal(mod.safeHttpsUrl(undefined), null);
  });

  it('computeProviderStatus stays quiet while OFF and distinguishes CLI signed in, API key saved, CLI + API ready, API-only, Needs sign-in, Needs API key, and Error', () => {
    assert.deepEqual(mod.computeProviderStatus(makeReport({ enabled: false, state: 'error' })), {
      code: 'off',
      label: 'Off',
      tone: 'neutral',
    });
    assert.deepEqual(mod.computeProviderStatus(makeReport({ enabled: true, state: 'needs_secret' })), {
      code: 'needs_key',
      label: 'Needs API key',
      tone: 'warn',
    });
    assert.deepEqual(mod.computeProviderStatus(makeReport({ enabled: true, state: 'needs_auth' })), {
      code: 'needs_auth',
      label: 'Needs sign-in',
      tone: 'warn',
    });
    assert.deepEqual(mod.computeProviderStatus(makeReport({ enabled: true, state: 'needs_binary' })), {
      code: 'needs_cli',
      label: 'Needs CLI',
      tone: 'warn',
    });
    assert.deepEqual(mod.computeProviderStatus(makeReport({ enabled: true, state: 'error' })), {
      code: 'error',
      label: 'Error',
      tone: 'danger',
    });
    assert.deepEqual(
      mod.computeProviderStatus(
        makeReport({
          enabled: true,
          state: 'ready',
          cli_access: { declared: true, authenticated: true, has_login: true },
          api_access: { declared: true, configured: false },
          both_configured: false,
          credential_mode: 'auto',
          effective_access: 'cli_login',
        }),
      ),
      { code: 'cli_ready', label: 'CLI signed in', tone: 'ok' },
    );
    assert.deepEqual(
      mod.computeProviderStatus(
        makeReport({
          enabled: true,
          state: 'ready',
          cli_access: { declared: false, authenticated: false },
          api_access: { declared: true, configured: true, configured_keys: ['GEMINI_API_KEY'], backends: ['vault'], has_stored_key: true },
          both_configured: false,
          credential_mode: 'auto',
          effective_access: 'api_key',
        }),
      ),
      { code: 'api_ready', label: 'API key saved', tone: 'ok' },
    );
    assert.deepEqual(
      mod.computeProviderStatus(
        makeReport({
          enabled: true,
          state: 'ready',
          cli_access: { declared: true, authenticated: false, has_login: true },
          api_access: { declared: true, configured: true, configured_keys: ['OPENAI_API_KEY'], backends: ['environment'], has_env_key: true },
          both_configured: false,
          credential_mode: 'auto',
          effective_access: 'api_key',
        }),
      ),
      { code: 'api_ready', label: 'API key (env)', tone: 'ok' },
    );
    assert.deepEqual(
      mod.computeProviderStatus(
        makeReport({
          enabled: true,
          state: 'ready',
          cli_access: { declared: true, authenticated: true, has_login: true, has_device_login: true, has_logout: true },
          api_access: { declared: true, configured: true, configured_keys: ['OPENAI_API_KEY'], backends: ['keychain'], has_stored_key: true },
          both_configured: true,
          credential_mode: 'cli_login',
          effective_access: 'cli_login',
        }),
      ),
      { code: 'both_ready', label: 'CLI + API ready', tone: 'ok' },
    );
  });

  it('resolveDualTrack derives accurate dual-track projection, API-only detection, and ACP preset login commands', () => {
    const dual = mod.resolveDualTrack(
      makeReport({
        enabled: true,
        state: 'ready',
        cli_access: {
          declared: true,
          authenticated: true,
          has_login: true,
          has_device_login: true,
          has_logout: true,
          device_auth_recommended: true,
          login_cmd: ['codex', 'login'],
          device_login_cmd: ['codex', 'login', '--device-auth'],
          logout_cmd: ['codex', 'logout'],
        },
        api_access: {
          declared: true,
          configured: true,
          configured_keys: ['OPENAI_API_KEY'],
          backends: ['environment'],
          has_env_key: true,
        },
        both_configured: true,
        credential_mode: 'auto',
        effective_access: 'cli_login',
      }),
    );
    assert.equal(dual.both_configured, true);
    assert.equal(dual.effective_access, 'cli_login');
    assert.equal(dual.cli_access.device_auth_recommended, true);
    assert.equal(dual.api_access.has_env_key, true);
    assert.equal(dual.api_access.has_stored_key, false);

    const apiOnly = mod.resolveDualTrack(
      makeReport({
        plugin: 'gemini',
        enabled: true,
        state: 'needs_secret',
        cli_access: { declared: false, authenticated: false },
        api_access: { declared: true, configured: false },
      }),
    );
    assert.equal(apiOnly.cli_access.declared, false);
    assert.equal(apiOnly.api_access.declared, true);

    const acpPresets = mod.extractPresetCliRows(
      makeReport({
        plugin: 'acp',
        binaries: [
          { name: 'Gemini CLI (gemini preset)', binary: 'gemini', optional: true, state: 'ready', detected_version: '0.9.2' },
          { name: 'OpenCode CLI (opencode preset)', binary: 'opencode', optional: true, state: 'needs_binary' },
        ],
        cli_access: {
          declared: true,
          authenticated: false,
          help: 'Sign in with your selected ACP CLI (`agy login`, `gemini`, `opencode auth login`, or `muse login`).',
        },
      }),
    );
    assert.deepEqual(acpPresets, [
      { name: 'Gemini CLI (gemini preset)', binary: 'gemini', installed: true, version: '0.9.2', command: 'gemini' },
      { name: 'OpenCode CLI (opencode preset)', binary: 'opencode', installed: false, command: 'opencode auth login' },
    ]);
  });

  it('checkKeyFormatHint is advisory and never echoes any secret bytes or length', () => {
    const decl = { key: 'ALPHA_API_KEY', key_prefix: 'al-', format_hint: 'Starts with al-.' };
    assert.deepEqual(mod.checkKeyFormatHint(decl, ''), { tone: 'neutral', text: 'Starts with al-.' });

    const secret = 'zx-super-secret-value-918273645';
    const mismatch = mod.checkKeyFormatHint(decl, secret)!;
    assert.equal(mismatch.tone, 'warn');
    assert.ok(mismatch.text.includes('al-'));
    assert.ok(!mismatch.text.includes('zx-'));
    assert.ok(!mismatch.text.includes(String(secret.length)));

    const ws = mod.checkKeyFormatHint(decl, `al-abc ${secret}`)!;
    assert.equal(ws.tone, 'warn');
    assert.ok(ws.text.includes('whitespace'));
    assert.ok(!ws.text.includes('abc'));

    const quoted = mod.checkKeyFormatHint(decl, `"al-${secret}"`)!;
    assert.equal(quoted.tone, 'warn');
    assert.ok(quoted.text.includes('quotes'));
    assert.ok(!quoted.text.includes(secret));

    const ok = mod.checkKeyFormatHint(decl, `al-${secret}`)!;
    assert.equal(ok.tone, 'ok');
    assert.ok(!ok.text.includes(secret));
  });

  it('filterProviders handles broad sections, plugin-specific sections, modifiedOnly, and search', () => {
    const rows = [makeReport({ plugin: 'alpha' }), makeReport({ plugin: 'beta', summary: 'Beta runtime', secrets: [] })];
    for (const sec of ['', 'providers', 'plugins', 'packages', 'package', 'models', 'agent-runtimes', 'agent_runtimes', 'onboarding']) {
      assert.equal(mod.filterProviders(rows, '', false, sec).length, 2, sec);
    }
    assert.equal(mod.filterProviders(rows, '', false, 'appearance').length, 0);
    assert.equal(mod.filterProviders(rows, '', true, 'providers').length, 0);
    assert.deepEqual(mod.filterProviders(rows, '', false, 'plugins.beta').map((r) => r.plugin), ['beta']);
    assert.deepEqual(mod.filterProviders(rows, 'ALPHA_API_KEY', false, '').map((r) => r.plugin), ['alpha']);
    assert.equal(mod.filterProviders(rows, 'api key', false, '').length, 2);
    assert.equal(mod.filterProviders(rows, 'packages', false, '').length, 2);
    const acp = makeReport({
      plugin: 'acp',
      summary: 'ACP agent runtime',
      secrets: [],
      binaries: [
        { name: 'AGY ACP CLI (agy preset)', binary: 'agy', found: false, optional: true },
        { name: 'Gemini CLI', binary: 'gemini', found: false, optional: true },
        { name: 'OpenCode', binary: 'opencode', found: false, optional: true },
      ],
    });
    for (const q of ['agy', 'opencode', 'gemini']) {
      assert.deepEqual(mod.filterProviders([...rows, acp], q, false, '').map((r) => r.plugin), ['acp'], q);
    }
  });

  it('formatProviderTitle and isProviderReport respect declarative metadata', () => {
    assert.equal(mod.formatProviderTitle('acp'), 'ACP');
    assert.equal(mod.formatProviderTitle('openai'), 'OpenAI');
    assert.equal(mod.formatProviderTitle('openai_api'), 'OpenAI API');
    assert.equal(mod.formatProviderTitle('openai', { title: 'Enable Custom OpenAI' }), 'Custom OpenAI');
    assert.equal(mod.formatProviderTitle('my_runtime'), 'MY Runtime');
    assert.equal(mod.formatProviderTitle('alpha', { title: 'Enable Alpha Runtime' }), 'Alpha Runtime');
    assert.equal(mod.isProviderReport(makeReport()), true);
    assert.equal(
      mod.isProviderReport({ plugin: 'plain', enabled: true, has_setup: true, state: 'ready', badge: 'Ready', summary: '' }),
      false,
    );
  });

  it('createHttpProviderSetupApi uses no-cache for setup GET, no-store for explicit refresh and mutations', async () => {
    const calls: Array<{ url: string; method: string; cache?: string; body?: string }> = [];
    const client = createImpClient({
      fetch: async (input, init) => {
        calls.push({
          url: String(input),
          method: init?.method ?? 'GET',
          ...(init?.cache ? { cache: init.cache } : {}),
          ...(typeof init?.body === 'string' ? { body: init.body } : {}),
        });
        return new Response(JSON.stringify({ ok: true, plugins: [], status: 'verified', latency_ms: 5, message: 'ok' }), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        });
      },
    });
    const api = mod.createHttpProviderSetupApi(client);
    await api.listSetup();
    await (api.listSetup as (s?: AbortSignal, o?: { refresh?: boolean }) => Promise<unknown>)(undefined, { refresh: true });
    await api.putSecret('alpha', { key: 'ALPHA_API_KEY', value: 'al-123' });
    await api.deleteSecret!('alpha', 'ALPHA_API_KEY');
    await api.startAuth!('alpha', { action: 'device_login', confirmed: true });
    await api.getAuthStatus!('alpha');
    await api.cancelAuth!('alpha', 'auth-1');
    await api.verifySetup('alpha', 'ALPHA_API_KEY');
    await api.verifySetup('alpha', { target: 'both' });
    await api.verifySetup('alpha');
    await api.togglePlugin('alpha', true);
    assert.deepEqual(calls, [
      { url: '/api/plugins/setup', method: 'GET', cache: 'no-cache' },
      { url: '/api/plugins/setup?refresh=1', method: 'GET', cache: 'no-store' },
      { url: '/api/plugins/alpha/secrets', method: 'PUT', cache: 'no-store', body: '{"key":"ALPHA_API_KEY","value":"al-123"}' },
      { url: '/api/plugins/alpha/secrets?key=ALPHA_API_KEY', method: 'DELETE', cache: 'no-store' },
      { url: '/api/plugins/alpha/setup/auth', method: 'POST', cache: 'no-store', body: '{"action":"device_login","confirmed":true}' },
      { url: '/api/plugins/alpha/setup/auth', method: 'GET', cache: 'no-store' },
      { url: '/api/plugins/alpha/setup/auth/cancel', method: 'POST', cache: 'no-store', body: '{"confirmed":true,"session_id":"auth-1"}' },
      { url: '/api/plugins/alpha/setup/verify', method: 'POST', cache: 'no-store', body: '{"secret_key":"ALPHA_API_KEY"}' },
      { url: '/api/plugins/alpha/setup/verify', method: 'POST', cache: 'no-store', body: '{"target":"both"}' },
      { url: '/api/plugins/alpha/setup/verify', method: 'POST', cache: 'no-store', body: '{}' },
      { url: '/api/plugins/alpha/toggle', method: 'POST', cache: 'no-store', body: '{"enabled":true}' },
    ]);
  });

  it('createHttpProviderSetupApi.setCredentialMode patches [plugins.<id>].credential_mode via baseHash CAS', async () => {
    const calls: Array<{ url: string; method: string; body?: Record<string, unknown> }> = [];
    const client = createImpClient({
      fetch: async (input, init) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as Record<string, unknown>) : undefined;
        calls.push({ url, method, ...(body ? { body } : {}) });
        if (url.startsWith('/api/settings') && method === 'GET') {
          return new Response(JSON.stringify({ view: 'values', file: { baseHash: 'sha-base-1' }, values: {} }), {
            status: 200,
            headers: { 'content-type': 'application/json' },
          });
        }
        return new Response(JSON.stringify({ ok: true, changedPaths: ['plugins.codex.credential_mode'] }), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        });
      },
    });
    const api = mod.createHttpProviderSetupApi(client);
    await api.setCredentialMode!('codex', 'cli_login');
    assert.equal(calls.length, 2);
    assert.equal(calls[0]?.url, '/api/settings?view=values');
    assert.equal(calls[0]?.method, 'GET');
    assert.equal(calls[1]?.url, '/api/settings');
    assert.equal(calls[1]?.method, 'PATCH');
    assert.equal(calls[1]?.body?.['baseHash'], 'sha-base-1');
    assert.deepEqual(calls[1]?.body?.['ops'], [{ op: 'set', path: 'plugins.codex.credential_mode', value: 'cli_login' }]);
  });

  it('sanitizeProviderSetupForCache strips raw secrets, diagnostics, vault paths, unsafe URLs, and non-providers', () => {
    const sanitize = (mod as Record<string, unknown>)['sanitizeProviderSetupForCache'] as
      | ((raw: unknown) => Record<string, unknown> | null)
      | undefined;
    assert.equal(typeof sanitize, 'function', 'sanitizeProviderSetupForCache must be exported');
    const clean = sanitize!({
      secret_store: { default_backend: 'vault', vault_path: '/private/secrets.vault', issues: ['leak-issue'] },
      plugins: [
        {
          ...makeReport({ plugin: 'alpha', enabled: true }),
          token: 'raw-top-token',
          binaries: [{
            name: 'Alpha CLI',
            binary: 'alpha',
            state: 'needs_binary',
            resolved_path: '/private/bin/alpha',
            diagnostic: 'stderr leaked sk-secret-diag',
            docs_url: 'https://user:pass@docs.example.com/bad',
            install_recipes: [{ id: 'r1', command: 'install-alpha', docs_url: 'https://docs.example.com/ok', extra: 'drop' }],
          }],
          auth: {
            label: 'Alpha Auth',
            authenticated: false,
            diagnostic: 'raw-auth-diag-secret',
            login_cmd: ['alpha', 'login'],
            device_login_cmd: ['alpha', 'login', '--device-auth'],
            logout_cmd: ['alpha', 'logout'],
            docs_url: 'http://insecure.example.com',
          },
          cli_access: {
            declared: true,
            authenticated: true,
            has_login: true,
            has_device_login: true,
            has_logout: true,
            device_auth_recommended: true,
            login_cmd: ['alpha', 'login'],
            device_login_cmd: ['alpha', 'login', '--device-auth'],
            logout_cmd: ['alpha', 'logout'],
            diagnostic: 'raw-cli-diag-secret',
            docs_url: 'javascript:alert(2)',
            challenge: { verification_url: 'https://auth.example.com/device', user_code: 'LEAK-CODE-99' },
          },
          api_access: {
            declared: true,
            configured: true,
            configured_keys: ['ALPHA_API_KEY'],
            backends: ['vault'],
            has_stored_key: true,
            shareable_from: { OTHER_KEY: 'beta' },
          },
          both_configured: true,
          credential_mode: 'cli_login',
          effective_access: 'cli_login',
          precedence_note: 'CLI login active.',
          auth_session: { session_id: 's-leak', challenge: { user_code: 'LEAK-CODE-99' } },
          secrets: [{
            key: 'ALPHA_API_KEY',
            present: true,
            backend: 'vault',
            fingerprint: 'sha256:abcd',
            value: 'raw-secret-val',
            rawValue: 'raw-secret-val-2',
            userValue: 'raw-secret-val-3',
            token: 'raw-secret-tok',
            help_url: 'https://docs.example.com/keys',
            validate: { kind: 'http_get', url: 'https://api.example.com/v1', header: 'Authorization: Bearer x' },
          }],
        },
        { plugin: 'plain', enabled: true, has_setup: true, state: 'ready', badge: 'Ready', summary: 'Not a provider' },
      ],
    });
    assert.ok(clean);
    const json = JSON.stringify(clean);
    for (const forbidden of [
      'raw-top-token', 'raw-secret-val', 'raw-secret-tok', 'sk-secret-diag',
      'raw-auth-diag-secret', 'raw-cli-diag-secret', 'LEAK-CODE-99', 's-leak',
      '/private/secrets.vault', '/private/bin/alpha',
      'leak-issue', 'user:pass', 'insecure.example.com', 'Bearer x', 'Not a provider',
    ]) {
      assert.equal(json.includes(forbidden), false, `must strip ${forbidden}`);
    }
    const list = clean['plugins'] as Array<Record<string, unknown>>;
    assert.equal(list.length, 1);
    assert.equal(list[0]!['plugin'], 'alpha');
    assert.equal(list[0]!['both_configured'], true);
    assert.equal(list[0]!['credential_mode'], 'cli_login');
    assert.equal(list[0]!['effective_access'], 'cli_login');
    assert.deepEqual(clean['secret_store'], { default_backend: 'vault' });
  });

  it('appendInlineCode renders paired backticks as safe <code> nodes without raw backticks or HTML parsing', () => {
    type FakeNode = { kind: 'text'; text: string } | { kind: 'el'; tag: string; textContent: string };
    const fakeDoc = {
      createTextNode: (text: string): FakeNode => ({ kind: 'text', text }),
      createElement: (tag: string): FakeNode => ({ kind: 'el', tag, textContent: '' }),
    } as unknown as Document;
    const run = (input: string) => {
      const children: FakeNode[] = [];
      const host = {
        textContent: '',
        append: (...nodes: FakeNode[]) => { children.push(...nodes); },
      };
      mod.appendInlineCode(fakeDoc, host as unknown as HTMLElement, input);
      return { textContent: host.textContent, children };
    };

    assert.deepEqual(run('Plain guide text.'), { textContent: 'Plain guide text.', children: [] });
    assert.deepEqual(
      run('Re-run `imp pkg setup gemini` to run `gemini/*` models.').children,
      [
        { kind: 'text', text: 'Re-run ' },
        { kind: 'el', tag: 'code', textContent: 'imp pkg setup gemini' },
        { kind: 'text', text: ' to run ' },
        { kind: 'el', tag: 'code', textContent: 'gemini/*' },
        { kind: 'text', text: ' models.' },
      ],
    );
    assert.deepEqual(
      run('Set `[agents.<id>]` and `<script>alert(1)</script>` safely.').children,
      [
        { kind: 'text', text: 'Set ' },
        { kind: 'el', tag: 'code', textContent: '[agents.<id>]' },
        { kind: 'text', text: ' and ' },
        { kind: 'el', tag: 'code', textContent: '<script>alert(1)</script>' },
        { kind: 'text', text: ' safely.' },
      ],
    );
    assert.deepEqual(run('Unmatched `tick and `` empty').children, [
      { kind: 'text', text: 'Unmatched ' },
      { kind: 'el', tag: 'code', textContent: 'tick and ' },
      { kind: 'text', text: '` empty' },
    ]);
    assert.deepEqual(run('Lone `tick').children, [{ kind: 'text', text: 'Lone `tick' }]);
    assert.deepEqual(run('Empty `` span').children, [{ kind: 'text', text: 'Empty `` span' }]);
  });

  it('createHttpProviderSetupApi.listSetup rejects truncated or malformed HTTP payloads', async () => {
    let payload: unknown = { body_truncated: true, body_bytes: 26_628 };
    const client = createImpClient({
      fetch: async () => new Response(JSON.stringify(payload), { status: 200, headers: { 'content-type': 'application/json' } }),
    });
    const api = mod.createHttpProviderSetupApi(client);
    await assert.rejects(
      () => api.listSetup(undefined, { refresh: true }),
      (err: unknown) => {
        const rec = err as { status?: number; code?: string };
        return rec?.status === 409 && rec?.code === 'E_BODY_TRUNCATED';
      },
    );
    for (const bad of [{}, { plugins: 'nope' }, null, []]) {
      payload = bad;
      await assert.rejects(
        () => api.listSetup(),
        (err: unknown) => {
          const rec = err as { status?: number; code?: string };
          return rec?.status === 502 && rec?.code === 'E_INVALID_SETUP_RESPONSE';
        },
      );
    }
    payload = { plugins: [makeReport()] };
    const ok = await api.listSetup();
    assert.equal(ok.plugins.length, 1);
  });

  it('OSS provider manifests reference `imp pkg setup` with zero stale `imp plugin` copy', () => {
    for (const name of ['acp', 'claude', 'codex', 'computer', 'gemini', 'grok']) {
      const toml = readFileSync(resolve(REPO_ROOT, 'packages', name, 'plugin.toml'), 'utf8');
      assert.equal(/\bimp plugin\b/.test(toml), false, `${name}/plugin.toml must not reference removed imp plugin`);
      assert.ok(toml.includes(`imp pkg setup ${name}`), `${name}/plugin.toml must reference imp pkg setup ${name}`);
    }
    const setupRs = readFileSync(resolve(REPO_ROOT, 'packages/services/src/plugin_setup.rs'), 'utf8');
    assert.equal(/\bimp plugin\b/.test(setupRs), false, 'plugin_setup.rs must not reference removed imp plugin');
  });

  it('provider_onboarding.ts contains zero hardcoded colors, 100vw, unsafe HTML sinks, or static import from settings.js', () => {
    const src = readFileSync(resolve(WB_UI, 'provider_onboarding.ts'), 'utf8');
    assert.equal(/#[0-9a-fA-F]{3,8}\b/.test(src), false, 'no hardcoded hex colors');
    assert.equal(/\b(?:rgb|rgba|hsl|hsla)\s*\(/.test(src), false, 'no hardcoded rgb/hsl colors');
    assert.equal(/\b100vw\b/.test(src), false, 'no 100vw');
    assert.equal(/\b(?:innerHTML|outerHTML|insertAdjacentHTML|document\.write)\b/.test(src), false, 'no unsafe sinks');
    assert.equal(/https:\/\/[a-z0-9.-]+/i.test(src), false, 'no hardcoded https URLs');
    assert.equal(/border-inline-start\s*:\s*3px/.test(src), false, 'no 3px one-sided stripe on rounded cards');
    assert.equal(/\.imp-wb-prov\[hidden\]|\.imp-wb-ob-sheet\[hidden\]/.test(src), false, 'redundant [hidden] rules pruned');
    assert.equal(/\.imp-wb-prov-seg-btn:disabled\{[^}]*opacity\s*:\s*\.?46/.test(src), false, 'no opacity .46 on disabled seg-btn');
    assert.equal(/@media\s*\(\s*any-pointer\s*:\s*coarse\s*\)\s*,\s*\(\s*max-width\s*:\s*520px\s*\)/.test(src), false, 'coarse decoupled from narrow width');
    assert.match(src, /@media\s*\(\s*max-width\s*:\s*767\.98px\s*\)/, 'harmonized 767.98px breakpoint');
    assert.match(src, /@container\s*\(\s*max-inline-size\s*:\s*40rem\s*\)/, 'split-pane container query present');
    assert.match(src, /forced-colors\s*:\s*active[\s\S]*GrayText/, 'forced-colors GrayText preserved for disabled seg-btn');
    assert.match(src, /imp-section-sticky-head/, 'sticky section head preserved');
    assert.equal(/\bv2\s+packages?\b/i.test(src), false, 'no user-facing v2 package copy');
    const settingsDist = readFileSync(resolve(WB_UI, 'dist/settings.js'), 'utf8');
    assert.equal(/^import\s+.*provider_onboarding/m.test(settingsDist), false, 'must stay lazy-imported');
    assert.ok(settingsDist.includes("import('./provider_onboarding.js')"), 'must dynamically import lazy chunk');
  });

  it('task-7591: parses custom ACP args/env, formats titles, filters by display_name/models, sanitizes cache, and wires updateModels/setCustomCommand', async () => {
    assert.equal(mod.formatProviderTitle('opencode'), 'OpenCode');
    assert.equal(mod.formatProviderTitle('agy'), 'AGY');

    assert.deepEqual(mod.parseCommandArgs('acp --stdio --name "my agent" --flag \'a b\''), [
      'acp', '--stdio', '--name', 'my agent', '--flag', 'a b',
    ]);
    assert.deepEqual(mod.parseCommandArgs('   '), []);
    assert.deepEqual(mod.parseCommandArgs('--quote "hi \\"there\\""'), ['--quote', 'hi "there"']);

    assert.deepEqual(mod.parseChildEnv('ACP_LOG=info, FOO_BAR=1\nBAZ=a=b'), {
      env: { ACP_LOG: 'info', FOO_BAR: '1', BAZ: 'a=b' },
    });
    assert.match(mod.parseChildEnv('NO_EQUALS').error ?? '', /KEY=value/);
    assert.match(mod.parseChildEnv('1BAD=val').error ?? '', /Invalid environment variable/);

    const agy = makeReport({
      plugin: 'agy',
      display_name: 'AGY',
      sort_order: 40,
      transport: 'acp',
      backing_plugin: 'acp',
      enabled: true,
      state: 'ready',
      models_exposed: true,
      models: [
        { id: 'agy/default', label: 'AGY Default', source: 'builtin', is_default: true },
        { id: 'agy/custom-1', label: 'custom-1', source: 'custom' },
        { id: 'agy/bad', label: 'bad', source: 'bogus' as 'builtin' },
      ],
    });
    const acp = makeReport({
      plugin: 'acp',
      display_name: 'Generic ACP',
      sort_order: 70,
      transport: 'acp',
      state: 'needs_binary',
      summary: "Custom ACP binary '/opt/custom/bin/private-acp' was not found.",
      next_action: "Check '/opt/custom/bin/private-acp' and save again.",
      binaries: [{ name: 'Custom ACP CLI', binary: '/opt/custom/bin/private-acp', state: 'needs_binary' }],
      custom_command: { command: '/opt/custom/bin/private-acp', args: ['--stdio'], child_env: { FOO: 'bar' } },
      models: [{ id: 'acp/default', label: 'Generic ACP Default', source: 'builtin', is_default: true }],
    });
    const acpReady = makeReport({
      plugin: 'acp_ready',
      display_name: 'Generic ACP',
      enabled: true,
      state: 'ready',
      summary: "Custom ACP command '/opt/custom/bin/private-acp' ready.",
      binaries: [{ name: 'Custom ACP CLI', binary: '/opt/custom/bin/private-acp', state: 'ready' }],
      custom_command: { command: '/opt/custom/bin/private-acp', args: [] },
    });

    assert.deepEqual(
      mod.filterProviders([agy, acp], 'custom-1', false, 'providers').map((p) => p.plugin),
      ['agy'],
    );
    assert.deepEqual(
      mod.filterProviders([agy, acp], 'generic acp', false, 'providers').map((p) => p.plugin),
      ['acp'],
    );

    const clean = mod.sanitizeProviderSetupForCache({ plugins: [agy, acp, acpReady] });
    assert.ok(clean);
    const cleanAgy = clean.plugins.find((p) => p.plugin === 'agy')!;
    assert.equal(cleanAgy.display_name, 'AGY');
    assert.equal(cleanAgy.sort_order, 40);
    assert.equal(cleanAgy.transport, 'acp');
    assert.equal(cleanAgy.backing_plugin, 'acp');
    assert.equal(cleanAgy.models_exposed, true);
    assert.deepEqual(cleanAgy.models?.map((m) => m.id), ['agy/default', 'agy/custom-1']);
    const cleanAcp = clean.plugins.find((p) => p.plugin === 'acp')!;
    assert.deepEqual(cleanAcp.custom_command, {}, 'local executable path/args/env must not enter cache');
    assert.deepEqual(cleanAcp.binaries, [{ name: 'Custom ACP CLI', binary: 'custom-acp', state: 'needs_binary' }]);
    assert.equal(cleanAcp.summary, 'Configure a custom ACP command.');
    assert.equal(cleanAcp.next_action, undefined);
    const cleanAcpReady = clean.plugins.find((p) => p.plugin === 'acp_ready')!;
    assert.equal(cleanAcpReady.summary, 'Custom ACP command configured.');
    assert.equal(JSON.stringify(clean).includes('private-acp'), false);
    assert.equal(JSON.stringify(clean).includes('/opt/custom'), false);

    // HTTP fallback contract for setCustomCommand (preset='custom' + [] on save, unset all on clear) & updateModels.
    const calls: Array<{ url: string; method: string; body?: unknown }> = [];
    const client = createImpClient({
      fetch: async (input, init) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) : undefined;
        calls.push({ url, method, body });
        if (url === '/api/settings?view=values') {
          return new Response(JSON.stringify({ file: { baseHash: 'h1' } }), { status: 200 });
        }
        return new Response(JSON.stringify({ ok: true, plugin: 'agy', action: 'add', model: 'agy/x' }), { status: 200 });
      },
    });
    const api = mod.createHttpProviderSetupApi(client);
    await api.setCustomCommand!('acp', { command: ' my-agent-acp ', args: [], child_env: { ACP_LOG: 'info' } });
    await api.setCustomCommand!('acp', { command: '  ', args: [], child_env: { ACP_LOG: 'warn' } });
    await api.updateModels!('agy', { action: 'add', model: 'x' });
    const patches = calls.filter((c) => c.url === '/api/settings' && c.method === 'PATCH').map((c) => c.body as { ops: unknown[] });
    assert.deepEqual(patches[0]!.ops, [
      { op: 'set', path: 'plugins.acp.preset', value: 'custom' },
      { op: 'set', path: 'plugins.acp.command', value: 'my-agent-acp' },
      { op: 'set', path: 'plugins.acp.args', value: [] },
      { op: 'set', path: 'plugins.acp.child_env', value: { ACP_LOG: 'info' } },
    ]);
    assert.deepEqual(patches[1]!.ops, [
      { op: 'unset', path: 'plugins.acp.preset' },
      { op: 'unset', path: 'plugins.acp.command' },
      { op: 'unset', path: 'plugins.acp.args' },
      { op: 'set', path: 'plugins.acp.child_env', value: { ACP_LOG: 'warn' } },
    ]);
    const modCall = calls.find((c) => c.url === '/api/plugins/agy/setup/models')!;
    assert.equal(modCall.method, 'POST');
    assert.deepEqual(modCall.body, { action: 'add', model: 'x' });
  });

  it('preserves two_way auth door and requires_terminal across cache sanitization and resolveDualTrack', () => {
    const ov = mod.sanitizeProviderSetupForCache({
      plugins: [
        {
          plugin: 'opencode',
          enabled: true,
          has_setup: true,
          is_harness_provider: true,
          state: 'needs_auth',
          badge: 'Needs auth',
          summary: 'Sign in.',
          auth: {
            authenticated: false,
            door: 'two_way',
            requires_terminal: true,
            login_cmd: ['opencode', 'auth', 'login'],
          },
        },
        {
          plugin: 'agy',
          enabled: true,
          has_setup: true,
          is_harness_provider: true,
          state: 'needs_auth',
          badge: 'Needs auth',
          summary: 'Sign in.',
          cli_access: {
            declared: true,
            authenticated: false,
            door: 'bogus',
            requires_terminal: false,
            login_cmd: ['agy', 'login'],
            device_login_cmd: ['agy', 'login', '--no-browser'],
            logout_cmd: ['agy', 'logout'],
          },
        },
      ],
    });
    assert.ok(ov);
    const oc = mod.resolveDualTrack(ov.plugins[0]!);
    assert.equal(oc.cli_access.door, 'two_way');
    assert.equal(oc.cli_access.requires_terminal, true);
    const agy = mod.resolveDualTrack(ov.plugins[1]!);
    assert.equal(agy.cli_access.door, undefined);
    assert.equal(agy.cli_access.requires_terminal, false);
    assert.deepEqual(agy.cli_access.device_login_cmd, ['agy', 'login', '--no-browser']);
  });

  it('task-7621: sanitizes model enabled/is_active_default flags and wires set_default/toggle in updateModels', async () => {
    const { createImpClient } = await import('../../../../clients/web/core/host/client.ts');
    const clean = mod.sanitizeProviderSetupForCache({
      plugins: [{
        plugin: 'claude',
        enabled: true,
        has_setup: true,
        is_harness_provider: true,
        state: 'ready',
        badge: 'Ready',
        summary: 'Ready',
        models_exposed: true,
        models: [
          { id: 'claude/sonnet', label: 'Claude Sonnet', source: 'builtin', is_default: true, is_active_default: true, secret: 'drop-me' },
          { id: 'claude/haiku', label: 'Claude Haiku', source: 'builtin', enabled: false },
        ],
      }],
    });
    assert.ok(clean);
    assert.deepEqual(clean.plugins[0]!.models, [
      { id: 'claude/sonnet', label: 'Claude Sonnet', source: 'builtin', is_default: true, is_active_default: true },
      { id: 'claude/haiku', label: 'Claude Haiku', source: 'builtin', enabled: false },
    ]);

    const calls: Array<{ url: string; method: string; body: unknown }> = [];
    const client = createImpClient({
      fetch: async (input, init) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) : undefined;
        calls.push({ url, method, body });
        return new Response(JSON.stringify({ ok: true, plugin: 'claude', action: (body as { action?: string })?.action ?? 'toggle' }), { status: 200 });
      },
    });
    const api = mod.createHttpProviderSetupApi(client);
    await api.updateModels!('claude', { action: 'set_default', model: 'claude/opus' });
    await api.updateModels!('claude', { action: 'toggle', model: 'claude/haiku', enabled: false });
    const modCalls = calls.filter((c) => c.url === '/api/plugins/claude/setup/models');
    assert.equal(modCalls.length, 2);
    assert.deepEqual(modCalls[0]!.body, { action: 'set_default', model: 'claude/opus' });
    assert.deepEqual(modCalls[1]!.body, { action: 'toggle', model: 'claude/haiku', enabled: false });
  });
});
