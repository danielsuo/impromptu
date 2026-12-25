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

  it('computeProviderStatus stays quiet while OFF and distinguishes Auto-detected vs Ready vs Needs key vs Error', () => {
    assert.deepEqual(mod.computeProviderStatus(makeReport({ enabled: false, state: 'error' })), {
      code: 'off',
      label: 'Off',
      tone: 'neutral',
    });
    assert.deepEqual(mod.computeProviderStatus(makeReport({ enabled: true, state: 'needs_secret' })), {
      code: 'needs_key',
      label: 'Needs key',
      tone: 'warn',
    });
    assert.deepEqual(mod.computeProviderStatus(makeReport({ enabled: true, state: 'needs_auth' })), {
      code: 'needs_key',
      label: 'Needs key',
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
          onboarding: {
            freshness: { status: 'fresh', max_age_days: 90 },
            auto_detected: { already_authenticated: true, binaries_ready: true, sources: ['cli_auth'] },
          },
        }),
      ),
      { code: 'auto_detected', label: 'Auto-detected', tone: 'ok' },
    );
    assert.deepEqual(
      mod.computeProviderStatus(
        makeReport({
          enabled: true,
          state: 'ready',
          onboarding: {
            freshness: { status: 'fresh', max_age_days: 90 },
            auto_detected: { already_authenticated: true, binaries_ready: true, sources: ['vault'] },
          },
        }),
      ),
      { code: 'ready', label: 'Ready', tone: 'ok' },
    );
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
    for (const sec of ['', 'providers', 'plugins', 'models', 'agent-runtimes', 'agent_runtimes', 'onboarding']) {
      assert.equal(mod.filterProviders(rows, '', false, sec).length, 2, sec);
    }
    assert.equal(mod.filterProviders(rows, '', false, 'appearance').length, 0);
    assert.equal(mod.filterProviders(rows, '', true, 'providers').length, 0);
    assert.deepEqual(mod.filterProviders(rows, '', false, 'plugins.beta').map((r) => r.plugin), ['beta']);
    assert.deepEqual(mod.filterProviders(rows, 'ALPHA_API_KEY', false, '').map((r) => r.plugin), ['alpha']);
    assert.equal(mod.filterProviders(rows, 'api key', false, '').length, 2);
  });

  it('formatProviderTitle and isProviderReport respect declarative metadata', () => {
    assert.equal(mod.formatProviderTitle('acp'), 'ACP');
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
    await api.verifySetup('alpha', 'ALPHA_API_KEY');
    await api.verifySetup('alpha');
    await api.togglePlugin('alpha', true);
    assert.deepEqual(calls, [
      { url: '/api/plugins/setup', method: 'GET', cache: 'no-cache' },
      { url: '/api/plugins/setup?refresh=1', method: 'GET', cache: 'no-store' },
      { url: '/api/plugins/alpha/secrets', method: 'PUT', cache: 'no-store', body: '{"key":"ALPHA_API_KEY","value":"al-123"}' },
      { url: '/api/plugins/alpha/setup/verify', method: 'POST', cache: 'no-store', body: '{"secret_key":"ALPHA_API_KEY"}' },
      { url: '/api/plugins/alpha/setup/verify', method: 'POST', cache: 'no-store', body: '{}' },
      { url: '/api/plugins/alpha/toggle', method: 'POST', cache: 'no-store', body: '{"enabled":true}' },
    ]);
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
            docs_url: 'http://insecure.example.com',
          },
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
      'raw-auth-diag-secret', '/private/secrets.vault', '/private/bin/alpha',
      'leak-issue', 'user:pass', 'insecure.example.com', 'Bearer x', 'Not a provider',
    ]) {
      assert.equal(json.includes(forbidden), false, `must strip ${forbidden}`);
    }
    const list = clean['plugins'] as Array<Record<string, unknown>>;
    assert.equal(list.length, 1);
    assert.equal(list[0]!['plugin'], 'alpha');
    assert.deepEqual(clean['secret_store'], { default_backend: 'vault' });
  });

  it('provider_onboarding.ts contains zero hardcoded colors, 100vw, unsafe HTML sinks, or static import from settings.js', () => {
    const src = readFileSync(resolve(WB_UI, 'provider_onboarding.ts'), 'utf8');
    assert.equal(/#[0-9a-fA-F]{3,8}\b/.test(src), false, 'no hardcoded hex colors');
    assert.equal(/\b(?:rgb|rgba|hsl|hsla)\s*\(/.test(src), false, 'no hardcoded rgb/hsl colors');
    assert.equal(/\b100vw\b/.test(src), false, 'no 100vw');
    assert.equal(/\b(?:innerHTML|outerHTML|insertAdjacentHTML|document\.write)\b/.test(src), false, 'no unsafe sinks');
    assert.equal(/https:\/\/[a-z0-9.-]+/i.test(src), false, 'no hardcoded https URLs');
    const settingsDist = readFileSync(resolve(WB_UI, 'dist/settings.js'), 'utf8');
    assert.equal(/^import\s+.*provider_onboarding/m.test(settingsDist), false, 'must stay lazy-imported');
    assert.ok(settingsDist.includes("import('./provider_onboarding.js')"), 'must dynamically import lazy chunk');
  });
});
