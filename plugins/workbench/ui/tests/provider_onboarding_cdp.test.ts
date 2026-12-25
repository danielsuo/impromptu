// Headless-Chrome CDP verification for the guided, declarative Harness Provider Onboarding &
// API-Key Update flow (task-6796, goal-1455 Step 2) across Desktop (1440x900) & Mobile (390x844)
// in Light & Dark themes under strict CSP (`style-src 'self' 'nonce-...'`).

import assert from 'node:assert/strict';
import {type ChildProcess, spawn} from 'node:child_process';
import {existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {createServer, type Server} from 'node:http';
import type {AddressInfo} from 'node:net';
import {dirname, extname, join, resolve} from 'node:path';
import {after, before, describe, it} from 'node:test';
import {fileURLToPath} from 'node:url';

import {findChromeBin, resolveTmpParent} from '../../../../ui/tests/craft_tier_a.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const UI_DIR = join(REPO_ROOT, 'ui');
const WB_UI_DIR = join(REPO_ROOT, 'plugins', 'workbench', 'ui');
const WB_DIST_DIR = join(WB_UI_DIR, 'dist');
const AG_UI_DIR = join(REPO_ROOT, 'plugins', 'agents', 'ui');
const AG_DIST_DIR = join(AG_UI_DIR, 'dist');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const SHOT_DIR = process.env['IMP_SAVE_SCREENSHOTS'] ?? '';
const CHROME = findChromeBin();
const SKIP_CDP = !CHROME && !REQUIRE_CDP ? 'Chrome binary unavailable (set IMP_REQUIRE_CDP=1 to fail closed)' : false;
const NONCE = 'imp-cdp-nonce-6796';

const MANIFEST = JSON.parse(readFileSync(join(UI_DIR, 'dist', 'asset_manifest.json'), 'utf8')) as {
  asset_manifest_hash: string;
  assets: Record<string, { mime: string }>;
};
const MH = MANIFEST.asset_manifest_hash;
const MIME: Record<string, string> = {
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.json': 'application/json; charset=utf-8',
};

function resolveUiAsset(logical: string): string | null {
  if (logical === 'ui/theme.css') return join(UI_DIR, 'dist', 'theme.css');
  if (logical === 'ui/boot.css') return join(UI_DIR, 'dist', 'boot.css');
  if (logical === 'ui/boot.js') return join(UI_DIR, 'dist', 'boot.js');
  if (!logical.startsWith('ui/')) return null;
  const rel = logical.slice(3);
  if (rel.endsWith('.css')) {
    const p = resolve(UI_DIR, rel);
    return p.startsWith(`${UI_DIR}/`) && existsSync(p) ? p : null;
  }
  if (rel.endsWith('.js')) {
    const parts = rel.split('/');
    if (parts.length < 2) return null;
    const p = resolve(UI_DIR, [parts[0]!, 'dist', ...parts.slice(1)].join('/'));
    if (p.startsWith(`${UI_DIR}/`) && existsSync(p)) return p;
    const slash = rel.lastIndexOf('/');
    const alt = resolve(UI_DIR, `${rel.slice(0, slash)}/dist/${rel.slice(slash + 1)}`);
    return alt.startsWith(`${UI_DIR}/`) && existsSync(alt) ? alt : null;
  }
  return null;
}

function buildHtml(origin: string): string {
  const base = `${origin}/assets/${MH}/ui`;
  const imports: Record<string, string> = {
    '@imp/theme': `${base}/theme/index.js`,
    '@imp/theme/': `${base}/theme/`,
    '@imp/core/': `${base}/core/`,
    '@imp/components/': `${base}/components/`,
    '@plugin/workbench/': `${origin}/plugin-assets/workbench/`,
    '@plugin/agents/': `${origin}/plugin-assets/agents/`,
  };
  for (const k of Object.keys(MANIFEST.assets)) {
    if (k.startsWith('ui/core/') && k.endsWith('.js')) {
      const r = k.slice('ui/core/'.length);
      imports[`@imp/core/${r}`] = `${base}/core/${r}`;
      imports[`@imp/core/${r.slice(0, -3)}`] = `${base}/core/${r}`;
    } else if (k.startsWith('ui/components/') && k.endsWith('.js')) {
      const r = k.slice('ui/components/'.length);
      imports[`@imp/components/${r}`] = `${base}/components/${r}`;
      imports[`@imp/components/${r.slice(0, -3)}`] = `${base}/components/${r}`;
    }
  }
  const compCss = Object.keys(MANIFEST.assets)
    .filter((k) => k.startsWith('ui/components/') && k.endsWith('.css'))
    .sort()
    .map((k) => `<link rel="stylesheet" href="${base}/${k.slice(3)}">`)
    .join('\n');
  const wbCss = ['shell.css', 'topbar.css', 'bottombar.css', 'omnibox.css', 'feedback.css', 'settings.css']
    .map((c) => `<link rel="stylesheet" href="${origin}/plugin-assets/workbench/${c}">`)
    .join('\n');
  return `<!doctype html>
<html lang="en" data-theme="warm-paper" data-scheme="light" data-contrast="normal" dir="ltr">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<link rel="stylesheet" href="${base}/theme.css">
<link rel="stylesheet" href="${base}/theme/themes/terminal-one-dark.css">
<link rel="stylesheet" href="${base}/theme/themes/warm-paper.css">
<link rel="stylesheet" href="${base}/boot.css">
${compCss}
${wbCss}
<style nonce="${NONCE}">html, body, #host { margin: 0; inline-size: 100%; block-size: 100dvh; overflow: hidden; }</style>
<script type="importmap" nonce="${NONCE}">${JSON.stringify({ imports }).replace(/</g, '\\u003c')}</script>
</head>
<body>
<div id="host"></div>
<script type="module" nonce="${NONCE}">
import { signal } from '@imp/core/reactive.js';
import { createImpClient } from '@imp/core/host/client.js';
import { createHttpDeviceAuthApi, mountWorkbenchSettings } from '@plugin/workbench/settings.js';
import { defineAgentsView } from '@plugin/agents/index.js';
window.__cspViolations = [];
document.addEventListener('securitypolicyviolation', (e) => {
  window.__cspViolations.push(e.violatedDirective + ':' + e.blockedURI);
});
window.__mod = { signal, createImpClient, createHttpDeviceAuthApi, mountWorkbenchSettings, defineAgentsView };
window.__ready = true;
</script>
</body>
</html>`;
}

interface Cdp {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  evalJs<T>(expr: string): Promise<T>;
  close(): void;
}

describe('Harness Provider Onboarding & Key-Update CDP (task-6796)', { skip: SKIP_CDP }, () => {
  let srv: Server;
  let origin = '';
  let chr: ChildProcess;
  let tmpDir = '';
  let cdp: Cdp;
  const pageErrors: string[] = [];
  const consoleErrors: string[] = [];

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required when IMP_REQUIRE_CDP=1');
    srv = createServer((req, res) => {
      const u = (req.url ?? '/').split('?')[0] ?? '/';
      if (u === '/') {
        res.writeHead(200, {
          'content-type': 'text/html; charset=utf-8',
          'content-security-policy': `default-src 'self'; script-src 'self' 'nonce-${NONCE}'; style-src 'self' 'nonce-${NONCE}'; img-src 'self' data:;`,
        });
        res.end(buildHtml(origin));
        return;
      }
      if (u === '/favicon.ico') {
        res.writeHead(204);
        res.end();
        return;
      }
      let fp: string | null = null;
      if (u.startsWith(`/assets/${MH}/`)) {
        fp = resolveUiAsset(u.slice(`/assets/${MH}/`.length));
      } else if (u.startsWith('/plugin-assets/workbench/')) {
        const rel = u.slice('/plugin-assets/workbench/'.length);
        const dir = rel.endsWith('.css') ? WB_UI_DIR : WB_DIST_DIR;
        const cand = resolve(dir, rel);
        if (cand.startsWith(`${dir}/`) && existsSync(cand)) fp = cand;
      } else if (u.startsWith('/plugin-assets/agents/')) {
        const rel = u.slice('/plugin-assets/agents/'.length);
        const dir = rel.endsWith('.css') ? AG_UI_DIR : AG_DIST_DIR;
        const cand = resolve(dir, rel);
        if (cand.startsWith(`${dir}/`) && existsSync(cand)) fp = cand;
      }
      if (fp && existsSync(fp)) {
        res.writeHead(200, { 'content-type': MIME[extname(fp)] ?? 'application/octet-stream' });
        res.end(readFileSync(fp));
        return;
      }
      res.writeHead(404);
      res.end('not found');
    });
    await new Promise<void>((r) => srv.listen(0, '127.0.0.1', r));
    origin = `http://127.0.0.1:${(srv.address() as AddressInfo).port}`;

    tmpDir = mkdtempSync(join(resolveTmpParent(), 'imp-prov-cdp-'));
    chr = spawn(
      CHROME,
      [
        '--headless=new',
        '--no-sandbox',
        '--disable-gpu',
        '--disable-dev-shm-usage',
        '--no-first-run',
        `--user-data-dir=${tmpDir}`,
        '--remote-debugging-port=0',
        'about:blank',
      ],
      { stdio: ['ignore', 'ignore', 'pipe'] },
    );
    const wsUrl = await new Promise<string>((res, rej) => {
      let buf = '';
      const t = setTimeout(() => rej(new Error(`Chrome startup timed out: ${buf}`)), 15_000);
      chr.stderr?.on('data', (c) => {
        buf += String(c);
        const m = /DevTools listening on (ws:\/\/\S+)/.exec(buf);
        if (m) {
          clearTimeout(t);
          res(m[1]!);
        }
      });
    });
    const httpBase = wsUrl.replace(/^ws:/, 'http:').replace(/\/devtools\/.*$/, '');
    const targets = (await (await fetch(`${httpBase}/json/list`)).json()) as Array<{ type: string; webSocketDebuggerUrl: string }>;
    const page = targets.find((t) => t.type === 'page');
    assert.ok(page, 'Chrome must expose a page target');
    const ws = new WebSocket(page.webSocketDebuggerUrl);
    await new Promise<void>((r, rej) => {
      ws.addEventListener('open', () => r(), { once: true });
      ws.addEventListener('error', rej, { once: true });
    });
    let seq = 0;
    const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
    ws.addEventListener('message', (ev) => {
      const m = JSON.parse(String(ev.data)) as {
        id?: number;
        method?: string;
        params?: Record<string, unknown>;
        result?: Record<string, unknown>;
        error?: { message?: string };
      };
      if (typeof m.id === 'number') {
        const p = pending.get(m.id);
        if (!p) return;
        pending.delete(m.id);
        if (m.error) p.rej(new Error(m.error.message ?? 'CDP error'));
        else p.res(m.result ?? {});
      } else if (m.method === 'Runtime.exceptionThrown') {
        const det = m.params?.['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
        pageErrors.push(det?.exception?.description ?? det?.text ?? 'runtime exception');
      } else if (m.method === 'Runtime.consoleAPICalled' && m.params?.['type'] === 'error') {
        const args = (m.params['args'] as Array<{ value?: unknown; description?: string }> | undefined) ?? [];
        consoleErrors.push(args.map((a) => String(a.description ?? a.value ?? '')).join(' '));
      }
    });
    const send = (method: string, params: Record<string, unknown> = {}): Promise<Record<string, unknown>> =>
      new Promise((res, rej) => {
        const id = ++seq;
        pending.set(id, { res, rej });
        ws.send(JSON.stringify({ id, method, params }));
      });
    cdp = {
      send,
      async evalJs<T>(expression: string): Promise<T> {
        const r = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
        const ex = r['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
        if (ex) throw new Error(ex.exception?.description ?? ex.text ?? 'eval error');
        return (r['result'] as { value?: T } | undefined)?.value as T;
      },
      close: () => ws.close(),
    };
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp.send('Page.navigate', { url: origin });
    await cdp.evalJs(`new Promise((r, j) => {
      const t = setTimeout(() => j(new Error('boot timeout')), 15000);
      const tick = () => window.__ready ? (clearTimeout(t), r(true)) : setTimeout(tick, 20);
      tick();
    })`);
    if (SHOT_DIR) mkdirSync(SHOT_DIR, { recursive: true });
  });

  after(async () => {
    cdp?.close();
    if (chr && chr.exitCode === null) {
      const exited = new Promise<void>((r) => chr.once('exit', () => r()));
      chr.kill('SIGKILL');
      await Promise.race([exited, new Promise<void>((r) => setTimeout(r, 2_000))]);
    }
    await new Promise<void>((r) => (srv ? srv.close(() => r()) : r()));
    if (tmpDir) rmSync(tmpDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
  });

  it('runs full OFF -> ON -> format hint -> 401 recovery -> save -> verify -> update -> Escape -> OFF (keeps key) + auto-detect + 4 viewport/theme overflow checks', async () => {
    const setupRes = await cdp.evalJs<Record<string, unknown>>(`(async () => {
      const { signal, createImpClient, createHttpDeviceAuthApi, mountWorkbenchSettings } = window.__mod;
      const state = {
        enabled: { acp: false, claude: false, codex: false, gemini: false },
        vault: {},
        verifyMode: 'reject_401',
        deleteCalls: 0,
        patchCalls: [],
        toggleCalls: [],
        putCalls: [],
      };
      window.__state = state;

      const buildReports = () => {
        const gemKey = state.vault['gemini:GEMINI_API_KEY'];
        const claudeKey = state.vault['claude:ANTHROPIC_API_KEY'];
        return [
          {
            plugin: 'claude',
            enabled: state.enabled.claude,
            default_enabled: false,
            is_harness_provider: true,
            has_setup: true,
            state: 'ready',
            badge: 'Ready',
            summary: 'Signed in via CLI.',
            auth: { label: 'Claude CLI', authenticated: true, login_cmd: ['claude', 'auth', 'login'] },
            secrets: [{
              key: 'ANTHROPIC_API_KEY',
              label: 'API key override',
              optional: true,
              present: Boolean(claudeKey),
              ...(claudeKey ? { backend: 'vault', fingerprint: 'key_fp8:c1a2b3d4' } : {}),
              satisfied_by_auth: true,
              can_override: true,
              help_url: 'https://keys.example.com/claude',
              key_prefix: 'sk-ex-',
              format_hint: 'Starts with sk-ex- with no spaces.',
              find_instructions: 'Create a key in the fixture console.',
              update_instructions: 'Generate a new override key in the fixture console and save it here.',
              validate: { kind: 'http_get', url: 'https://api.example.com/v1/models' },
            }],
            onboarding: {
              docs_url: 'https://docs.example.com/claude',
              update_instructions: 'Rotate your override key anytime.',
              freshness: { status: 'fresh', last_verified: '2026-12-24', age_days: 0, max_age_days: 90 },
              auto_detected: {
                already_authenticated: true,
                binaries_ready: true,
                detected_binaries: ['claude'],
                sources: claudeKey ? ['cli_auth', 'vault'] : ['cli_auth'],
                can_override_key: true,
              },
              steps: [
                { id: 'detect', kind: 'detect', title: 'Check existing setup', body: 'Checking.', status: 'complete' },
                { id: 'auth', kind: 'auth', title: 'Sign in with account', body: 'Run login.', status: 'complete' },
                { id: 'secret', kind: 'secret', secret_key: 'ANTHROPIC_API_KEY', title: 'Or add an API key', body: 'Optional.', url: 'https://keys.example.com/claude', url_label: 'Open key console', status: 'skipped', can_override: true },
                { id: 'verify', kind: 'verify', title: 'Verify connection', body: 'Confirm live access.', status: 'pending' },
              ],
            },
          },
          {
            plugin: 'gemini',
            enabled: state.enabled.gemini,
            default_enabled: false,
            is_harness_provider: true,
            has_setup: true,
            state: gemKey ? 'ready' : 'needs_secret',
            badge: gemKey ? 'Ready' : 'Secret Required',
            summary: gemKey ? 'Ready (vault key configured).' : 'Add GEMINI_API_KEY to continue.',
            secrets: [{
              key: 'GEMINI_API_KEY',
              label: 'Gemini API key',
              optional: false,
              present: Boolean(gemKey),
              ...(gemKey ? { backend: 'vault', fingerprint: gemKey.startsWith('gm-rot') ? 'key_fp8:99887766' : 'key_fp8:11223344' } : {}),
              can_override: Boolean(gemKey),
              help_url: 'https://keys.example.com/gemini',
              placeholder: 'gm-...',
              key_prefix: 'gm-',
              format_hint: 'Starts with gm- with no spaces or quotes.',
              find_instructions: 'Open the fixture key console, click Create API key, and paste it below.',
              update_instructions: 'Create a replacement key in the fixture console, save it here, then revoke the old key.',
              validate: { kind: 'http_get', url: 'https://api.example.com/v1/models' },
            }],
            onboarding: {
              docs_url: 'https://docs.example.com/gemini',
              update_instructions: 'Rotate the key in the fixture console.',
              freshness: { status: 'fresh', last_verified: '2026-12-24', age_days: 0, max_age_days: 90 },
              auto_detected: {
                already_authenticated: Boolean(gemKey),
                binaries_ready: true,
                sources: gemKey ? ['vault'] : [],
                can_override_key: Boolean(gemKey),
              },
              steps: [
                { id: 'detect', kind: 'detect', title: 'Check existing key', body: 'Checking.', status: gemKey ? 'complete' : 'skipped' },
                { id: 'secret', kind: 'secret', secret_key: 'GEMINI_API_KEY', title: 'Get and save your API key', body: 'Create a key.', url: 'https://keys.example.com/gemini', url_label: 'Open Gemini key console', status: gemKey ? 'complete' : 'action_required' },
                { id: 'verify', kind: 'verify', title: 'Verify and enable', body: 'Run a quick read-only check.', status: 'pending' },
              ],
            },
          },
          {
            plugin: 'codex',
            enabled: state.enabled.codex,
            default_enabled: false,
            is_harness_provider: true,
            has_setup: true,
            state: 'error',
            badge: 'Setup Error',
            summary: 'CLI probe failed.',
            onboarding: {
              docs_url: 'javascript:alert(1)',
              freshness: { status: 'stale', last_verified: '2026-06-01', age_days: 206, max_age_days: 90, stale: true },
              auto_detected: { already_authenticated: false, binaries_ready: false },
              steps: [{ id: 'verify', kind: 'verify', title: 'Verify connection', body: 'Retry check.', status: 'pending' }],
            },
          },
          {
            plugin: 'acp',
            enabled: state.enabled.acp,
            default_enabled: false,
            is_harness_provider: true,
            has_setup: true,
            state: 'needs_binary',
            badge: 'Needs CLI',
            summary: 'Install one compatible CLI.',
            onboarding: {
              docs_url: 'https://docs.example.com/acp',
              freshness: { status: 'fresh', last_verified: '2026-12-24', age_days: 0, max_age_days: 90 },
              auto_detected: { already_authenticated: false, binaries_ready: false },
              steps: [
                { id: 'install', kind: 'install', title: 'Install one CLI', body: 'Pick a preset CLI.', url: 'https://docs.example.com/acp', url_label: 'ACP docs', status: 'action_required' },
                { id: 'verify', kind: 'verify', title: 'Verify connection', body: 'Check readiness.', status: 'pending' },
              ],
            },
          },
        ];
      };

      const makeSnap = () => ({
        file: { path: '/tmp/config.toml', exists: true, writable: true, baseHash: 'h1', overrideCount: 0 },
        pendingRestartKeys: [],
        allowRestart: true,
        unmodeledSections: [],
        sections: ['claude', 'gemini', 'codex'].map((id, i) => ({
          id: 'plugins.' + id,
          category: 'plugins',
          title: id === 'claude' ? 'Claude Code' : id === 'codex' ? 'Codex' : 'Gemini',
          order: i,
          plugin: id,
          enabledField: {
            path: 'plugins.' + id + '.enabled',
            key: 'enabled',
            title: 'Enable ' + id,
            description: 'Enable ' + id + ' provider plugin.',
            owner: { kind: 'plugin', id, groupKind: 'capability' },
            tags: [],
            control: 'boolean',
            defaultValue: false,
            effectiveValue: state.enabled[id],
            source: state.enabled[id] ? 'user' : 'default',
            modified: state.enabled[id],
            locked: false,
            reload: 'hot',
            pendingRestart: false,
            schema: { type: 'boolean' },
          },
          fields: [],
        })),
      });

      const jsonResp = (obj, status = 200) =>
        new Response(JSON.stringify(obj), { status, headers: { 'content-type': 'application/json' } });

      const client = createImpClient({
        fetch: async (input, init) => {
          const url = new URL(String(input), location.origin).pathname;
          const method = init?.method ?? 'GET';
          if (url === '/api/hello') return jsonResp({ capabilities: [] });
          if (url === '/api/plugins/setup' && method === 'GET') {
            state.setupGets = (state.setupGets ?? 0) + 1;
            return jsonResp({ plugins: buildReports(), secret_store: { default_backend: 'vault' } });
          }
          const secM = /^\\/api\\/plugins\\/([^/]+)\\/secrets/.exec(url);
          if (secM && method === 'DELETE') {
            state.deleteCalls += 1;
            return jsonResp({ ok: true });
          }
          if (secM && method === 'PUT') {
            const p = secM[1];
            const body = JSON.parse(String(init.body));
            state.putCalls.push({ plugin: p, key: body.key, value: body.value });
            state.vault[p + ':' + body.key] = body.value;
            const rep = buildReports().find((r) => r.plugin === p);
            const warn = p === 'gemini' && !body.value.startsWith('gm-')
              ? "GEMINI_API_KEY does not match the expected 'gm-' prefix."
              : undefined;
            return jsonResp({ ok: true, plugin: p, key: body.key, ...(warn ? { format_warning: warn } : {}), setup: rep });
          }
          const verM = /^\\/api\\/plugins\\/([^/]+)\\/setup\\/verify$/.exec(url);
          if (verM && method === 'POST') {
            const p = verM[1];
            const rep = buildReports().find((r) => r.plugin === p);
            if (state.verifyMode === 'offline') throw new Error('Network unreachable');
            if (state.verifyMode === 'reject_400') {
              return jsonResp({
                ok: false,
                plugin: p,
                status: 'upstream_error',
                secret_key: 'GEMINI_API_KEY',
                http_status: 400,
                latency_ms: 39,
                message: 'Provider returned HTTP 400.',
                recovery: 'Double-check your API key.',
                help_url: 'https://keys.example.com/gemini',
                setup: rep,
              });
            }
            if (state.verifyMode === 'reject_401') {
              return jsonResp({
                ok: false,
                plugin: p,
                status: 'key_rejected',
                secret_key: 'GEMINI_API_KEY',
                http_status: 401,
                latency_ms: 42,
                message: 'Key rejected \\u2014 double-check or generate a new key.',
                recovery: 'Open the provider console to create a replacement key.',
                help_url: 'https://keys.example.com/gemini',
                setup: rep,
              });
            }
            return jsonResp({
              ok: true,
              plugin: p,
              status: 'verified',
              secret_key: p === 'gemini' ? 'GEMINI_API_KEY' : undefined,
              http_status: 200,
              latency_ms: 37,
              message: 'Connection verified (HTTP 200).',
              setup: rep,
            });
          }
          const togM = /^\\/api\\/plugins\\/([^/]+)\\/toggle$/.exec(url);
          if (togM && method === 'POST') {
            const p = togM[1];
            const body = JSON.parse(String(init.body));
            state.enabled[p] = Boolean(body.enabled);
            state.toggleCalls.push({ plugin: p, enabled: state.enabled[p] });
            return jsonResp({ ok: true });
          }
          return jsonResp({ error: 'not found' }, 404);
        },
      });

      const snapSig = signal(makeSnap());
      const querySig = signal('');
      const modSig = signal(false);
      const secSig = signal('');
      const ac = new AbortController();
      window.__sigs = { snapSig, querySig, modSig, secSig, ac };

      const mounted = mountWorkbenchSettings(document.getElementById('host'), {
        api: {
          ...createHttpDeviceAuthApi(client),
          getSettings: async () => makeSnap(),
          getRawSettings: async () => ({ path: '/tmp/config.toml', content: '', baseHash: 'h1', exists: true }),
          patchSettings: async (_h, ops) => {
            for (const op of ops) {
              const m = /^plugins\\.([^.]+)\\.enabled$/.exec(op.path);
              if (m) {
                state.enabled[m[1]] = Boolean(op.value);
                state.patchCalls.push({ path: op.path, value: op.value });
              }
            }
            return { ok: true, snapshot: makeSnap(), changedPaths: ops.map((o) => o.path), requiresRestart: [] };
          },
          requestRestart: async () => true,
        },
        snapshot: snapSig,
        query: querySig,
        modifiedOnly: modSig,
        section: secSig,
        setQuery: (q) => { querySig.value = q; },
        setModifiedOnly: (m) => { modSig.value = m; },
        setSection: (s) => { secSig.value = s; },
        onSnapshotCommitted: () => {},
        signal: ac.signal,
      });
      window.__mounted = mounted;
      await new Promise((r) => setTimeout(r, 80));
      const provBtn0 = document.querySelector('[data-disc-key="cat:providers"]');
      const initialCollapsed = {
        visible: !document.querySelector('[data-part="provider-onboarding"]').hidden,
        expanded: provBtn0?.getAttribute('aria-expanded'),
        setupGets: state.setupGets ?? 0,
        chunkLoaded: performance.getEntriesByType('resource').some((e) => e.name.includes('provider_onboarding.js')),
        cards: document.querySelectorAll('article[data-provider]').length,
      };
      secSig.value = 'providers';
      await mounted.refreshProviders();

      const waitFor = (fn, label) => new Promise((r, j) => {
        const t = setTimeout(() => j(new Error('timeout: ' + label)), 5000);
        const tick = () => { const v = fn(); if (v) { clearTimeout(t); r(v); } else setTimeout(tick, 15); };
        tick();
      });
      window.__waitFor = waitFor;

      const sec = document.querySelector('[data-part="provider-onboarding"]');
      const cards = [...sec.querySelectorAll('[data-provider]')].filter((e) => e.tagName === 'ARTICLE');
      const emptyCard = document.querySelector('.imp-wb-settings-body > div.imp-wb-settings-cat');
      return {
        initialCollapsed,
        expandedAfterFilter: provBtn0?.getAttribute('aria-expanded'),
        countCue: provBtn0?.querySelector('[data-part="disc-count"]')?.textContent ?? null,
        hasCategoryAttr: sec.hasAttribute('data-category'),
        visible: !sec.hidden,
        emptyContentHidden: emptyCard ? emptyCard.hidden : null,
        adoptedCount: document.adoptedStyleSheets.length,
        cardDisplay: getComputedStyle(cards[0]).display,
        cards: cards.map((c) => ({
          id: c.dataset.provider,
          title: c.querySelector('.imp-wb-prov-title')?.textContent,
          status: c.dataset.status,
          badge: c.querySelector('[data-part="provider-status"]')?.textContent,
          badgeTone: c.querySelector('[data-part="provider-status"]')?.tone,
          stale: c.querySelector('[data-part="freshness-badge"]')?.textContent ?? null,
          hasGuide: Boolean(c.querySelector('[data-part="provider-guide"]')),
        })),
      };
    })()`);

    assert.deepEqual(setupRes['initialCollapsed'], {
      visible: true,
      expanded: 'false',
      setupGets: 0,
      chunkLoaded: false,
      cards: 0,
    });
    assert.equal(setupRes['expandedAfterFilter'], 'true');
    assert.equal(setupRes['countCue'], '4');
    assert.equal(setupRes['hasCategoryAttr'], false);
    assert.equal(setupRes['visible'], true);
    assert.equal(setupRes['emptyContentHidden'], true, 'hides No matching settings on section=providers');
    assert.ok((setupRes['adoptedCount'] as number) >= 1, 'adoptedStyleSheets loaded under strict CSP');
    assert.equal(setupRes['cardDisplay'], 'flex');
    const cards = setupRes['cards'] as Array<Record<string, unknown>>;
    assert.equal(cards.length, 4);
    for (const c of cards) {
      assert.equal(c['status'], 'off');
      assert.equal(c['badge'], 'Off');
      assert.equal(c['badgeTone'], 'neutral', `OFF card ${String(c['id'])} must have quiet neutral badge`);
      assert.equal(c['hasGuide'], false, 'OFF card stays collapsed');
    }
    assert.equal(cards.find((c) => c['id'] === 'codex')?.['stale'], 'Guide stale \u00b7 2026-06-01');
    assert.equal(cards.find((c) => c['id'] === 'gemini')?.['stale'], null);
    assert.equal(cards.find((c) => c['id'] === 'acp')?.['title'], 'ACP');
    assert.equal(cards.find((c) => c['id'] === 'claude')?.['title'], 'Claude Code');

    // Toggle Gemini ON -> check walkthrough, external link, masked input, format hints, 401 & offline recovery, save, verify, update, Escape, OFF.
    const flow = await cdp.evalJs<Record<string, unknown>>(`(async () => {
      const waitFor = window.__waitFor;
      const card = (id) => document.querySelector('article[data-provider="' + id + '"]');
      const toggle = (id) => {
        const sw = card(id).querySelector('imp-switch[data-action="toggle-provider"]');
        sw.click();
      };
      const typeKey = (id, val) => {
        const impInp = card(id).querySelector('imp-input[data-secret="1"]');
        const inner = impInp.inputElement;
        inner.value = val;
        inner.dispatchEvent(new Event('input', { bubbles: true }));
      };

      // 1. Toggle Gemini ON -> guide opens & focuses password input.
      toggle('gemini');
      await waitFor(() => card('gemini').querySelector('[data-part="provider-guide"]'), 'gemini guide');
      const gInp = card('gemini').querySelector('imp-input[data-secret="1"]');
      const focusedOnOpen = document.activeElement === gInp.inputElement || document.activeElement === gInp;
      const link = card('gemini').querySelector('[data-part="console-link"]');
      const linkInfo = { href: link?.getAttribute('href'), target: link?.getAttribute('target'), rel: link?.getAttribute('rel'), text: link?.textContent };
      const findText = card('gemini').querySelector('[data-part="find-instructions"]')?.textContent;
      const inputType = gInp.inputElement?.type;
      const autocomplete = gInp.getAttribute('autocomplete');

      // 2. Non-blocking format hint on unexpected prefix (zero secret echo).
      const badSecret = 'bad-prefix-secret-994411';
      typeKey('gemini', badSecret);
      const warnHint = card('gemini').querySelector('[data-part="format-hint"]');
      const warnInfo = { tone: warnHint?.dataset.tone, text: warnHint?.textContent };
      const saveDisabled = card('gemini').querySelector('[data-action="save-secret"]').disabled;
      const leakedWhileTyping = document.body.textContent.includes(badSecret) || document.body.innerHTML.includes(badSecret);

      // 3. Save unexpected-prefix key -> succeeds, shows server format_warning & Update key button.
      card('gemini').querySelector('[data-action="save-secret"]').click();
      await waitFor(() => card('gemini').querySelector('[data-part="format-warning"]'), 'server format_warning');
      const serverWarn = card('gemini').querySelector('[data-part="format-warning"]').textContent;
      const hasUpdateBtnAfterSave = Boolean(card('gemini').querySelector('[data-action="update-key"]'));

      // 4a. Verify -> 400 upstream_error (e.g. API_KEY_INVALID) also re-opens editor & keeps draft.
      window.__state.verifyMode = 'reject_400';
      card('gemini').querySelector('[data-action="verify-provider"]').click();
      await waitFor(() => card('gemini').querySelector('[data-part="verify-receipt"][data-status="upstream_error"]'), '400 receipt');
      const preserved400 = card('gemini').querySelector('imp-input[data-secret="1"]')?.value;
      const secretHead = card('gemini').querySelector('.imp-wb-prov-secret-head');
      const labelClasses = {
        label: secretHead?.querySelector('.imp-wb-prov-step-title')?.textContent ?? null,
        key: secretHead?.querySelector('.imp-wb-prov-key.imp-wb-prov-key-muted')?.textContent ?? null,
      };
      // Re-save to close editor before checking 401 re-open.
      card('gemini').querySelector('[data-action="save-secret"]').click();
      await waitFor(() => card('gemini').querySelector('[data-action="update-key"]'), 'resaved before 401');

      // 4. Verify -> 401 key_rejected: clear message + console link + provider stays ON + input NOT cleared!
      window.__state.verifyMode = 'reject_401';
      card('gemini').querySelector('[data-action="verify-provider"]').click();
      await waitFor(() => card('gemini').querySelector('[data-part="verify-receipt"][data-status="key_rejected"]'), '401 receipt');
      const r401 = card('gemini').querySelector('[data-part="verify-receipt"]');
      const r401Help = r401.querySelector('[data-part="verify-help-link"]');
      const r401Info = {
        text: r401.textContent,
        helpHref: r401Help?.getAttribute('href'),
        helpTarget: r401Help?.getAttribute('target'),
        helpRel: r401Help?.getAttribute('rel'),
        stillEnabled: card('gemini').dataset.enabled,
        preservedInput: card('gemini').querySelector('imp-input[data-secret="1"]')?.value,
        leakedInDom: document.body.textContent.includes(badSecret) || document.body.innerHTML.includes(badSecret),
      };

      // 5. Offline verify error also preserves input.
      window.__state.verifyMode = 'offline';
      const goodSecret = 'gm-valid-secret-772200';
      typeKey('gemini', goodSecret);
      const okHintTone = card('gemini').querySelector('[data-part="format-hint"]')?.dataset.tone;
      card('gemini').querySelector('[data-action="verify-provider"]').click();
      await waitFor(() => card('gemini').querySelector('[data-part="verify-receipt"][data-status="network_error"]'), 'offline receipt');
      const preservedOffline = card('gemini').querySelector('imp-input[data-secret="1"]')?.value;

      // 6. Save valid key + Verify -> 200 verified.
      card('gemini').querySelector('[data-action="save-secret"]').click();
      await waitFor(() => card('gemini').querySelector('[data-action="update-key"]'), 'saved good key');
      window.__state.verifyMode = 'ok';
      card('gemini').querySelector('[data-action="verify-provider"]').click();
      await waitFor(() => card('gemini').querySelector('[data-part="verify-receipt"][data-status="verified"]'), '200 receipt');
      const r200Text = card('gemini').querySelector('[data-part="verify-receipt"]').textContent;
      const readyBadge = card('gemini').querySelector('[data-part="provider-status"]').textContent;

      // 7. Click Update key -> shows update_instructions & fresh empty input; Escape closes editor & restores focus.
      card('gemini').querySelector('[data-action="update-key"]').click();
      await waitFor(() => card('gemini').querySelector('[data-part="update-instructions"]'), 'update instructions');
      const updateText = card('gemini').querySelector('[data-part="update-instructions"]').textContent;
      const freshUpdateVal = card('gemini').querySelector('imp-input[data-secret="1"]').value;
      card('gemini').querySelector('imp-input[data-secret="1"]').inputElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
      const updBtn = card('gemini').querySelector('[data-action="update-key"]');
      const escClosedEditorOnly = Boolean(updBtn) && Boolean(card('gemini').querySelector('[data-part="provider-guide"]'));
      const escFocusedUpdate = updBtn === document.activeElement || updBtn?.contains(document.activeElement);

      // 8. Rotate key (atomic overwrite) + re-verify in 1 click.
      const rotSecret = 'gm-rot-secret-331199';
      updBtn.click();
      typeKey('gemini', rotSecret);
      card('gemini').querySelector('[data-action="save-secret"]').click();
      await waitFor(() => card('gemini').textContent.includes('key_fp8:99887766'), 'rotated fp');
      card('gemini').querySelector('[data-action="verify-provider"]').click();
      await waitFor(() => card('gemini').querySelector('[data-part="verify-receipt"][data-status="verified"]'), 're-verify 200');

      // 9a. Clicking Hide while Update key editor has a typed draft clears draft & closes editor.
      card('gemini').querySelector('[data-action="update-key"]').click();
      await waitFor(() => card('gemini').querySelector('imp-input[data-secret="1"]'), 'open editor before hide');
      typeKey('gemini', 'gm-hide-draft-112233');
      card('gemini').querySelector('[data-action="toggle-provider-guide"]').click();
      await waitFor(() => !card('gemini').querySelector('[data-part="provider-guide"]'), 'hidden via button');
      card('gemini').querySelector('[data-action="toggle-provider-guide"]').click();
      await waitFor(() => card('gemini').querySelector('[data-part="provider-guide"]'), 'reopened after hide');
      const hideClearedEditor = !card('gemini').querySelector('imp-input[data-secret="1"]') && Boolean(card('gemini').querySelector('[data-action="update-key"]'));

      // 9. Escape inside walkthrough collapses guide & focuses Manage button.
      card('gemini').querySelector('[data-action="verify-provider"]').dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
      const guideBtn = card('gemini').querySelector('[data-action="toggle-provider-guide"]');
      const escCollapsedGuide = !card('gemini').querySelector('[data-part="provider-guide"]') && guideBtn?.textContent === 'Manage';
      const escFocusedManage = guideBtn === document.activeElement || guideBtn?.contains(document.activeElement);

      // 10. Toggle OFF while snapshot is null -> awaits getSettings() and uses PATCH (not /toggle),
      //     keeps vault secret (0 DELETE calls), toggle back ON -> straight to Ready!
      const togglesBeforeNullSnap = window.__state.toggleCalls.length;
      const patchesBeforeNullSnap = window.__state.patchCalls.length;
      window.__sigs.snapSig.value = null;
      toggle('gemini');
      await waitFor(() => card('gemini').dataset.enabled === 'false', 'gemini off');
      const nullSnapUsedPatch =
        window.__state.patchCalls.length === patchesBeforeNullSnap + 1 &&
        window.__state.toggleCalls.length === togglesBeforeNullSnap;
      const offSub = card('gemini').querySelector('.imp-wb-prov-sub').textContent;
      const deleteCalls = window.__state.deleteCalls;
      const vaultStillHas = window.__state.vault['gemini:GEMINI_API_KEY'] === rotSecret;
      toggle('gemini');
      await waitFor(() => card('gemini').dataset.enabled === 'true' && card('gemini').querySelector('[data-part="provider-guide"]'), 'gemini back on');
      const backOnBadge = card('gemini').querySelector('[data-part="provider-status"]').textContent;

      // 11. Smart skip on auto-detected Claude (cli_auth).
      toggle('claude');
      await waitFor(() => card('claude').querySelector('[data-part="auto-detected-banner"]'), 'claude auto banner');
      const claudeBanner = card('claude').querySelector('[data-part="auto-detected-banner"]');
      const claudeInfo = {
        badge: card('claude').querySelector('[data-part="provider-status"]').textContent,
        title: claudeBanner.title,
        text: claudeBanner.textContent,
        stepKinds: [...card('claude').querySelectorAll('[data-step-kind]')].map((e) => e.dataset.stepKind),
        overrideLabel: card('claude').querySelector('[data-action="update-key"]')?.textContent,
      };

      // 12. Unsafe javascript: docs_url is dropped on Codex (and Error badge shows once enabled).
      toggle('codex');
      await waitFor(() => card('codex').querySelector('[data-part="provider-guide"]'), 'codex guide');
      const codexInfo = {
        badge: card('codex').querySelector('[data-part="provider-status"]').textContent,
        hasDocsLink: Boolean(card('codex').querySelector('[data-part="docs-link"]')),
      };
      toggle('codex');
      await waitFor(() => card('codex').dataset.enabled === 'false', 'codex off');

      // 13. OOP fallback toggle for ACP (no plugins.acp.enabled in SettingsSnapshot).
      toggle('acp');
      await waitFor(() => card('acp').dataset.enabled === 'true', 'acp on');
      const acpBadge = card('acp').querySelector('[data-part="provider-status"]').textContent;
      toggle('acp');
      await waitFor(() => card('acp').dataset.enabled === 'false', 'acp off');

      // 14. Section filtering: plugins, models, agent-runtimes, appearance, plugin-specific, providers.
      const sec = document.querySelector('[data-part="provider-onboarding"]');
      const vis = {};
      for (const s of ['plugins', 'models', 'agent-runtimes', 'appearance', 'gemini', 'providers']) {
        window.__sigs.secSig.value = s;
        vis[s] = { hidden: sec.hidden, count: sec.querySelectorAll('article[data-provider]').length };
      }

      // Open Gemini Update key editor for rich screenshot inspection (no secret typed).
      card('gemini').querySelector('[data-action="update-key"]').click();
      await waitFor(() => card('gemini').querySelector('[data-part="update-instructions"]'), 'shot update open');

      const anyLeak = [badSecret, goodSecret, rotSecret].some(
        (s) => document.body.textContent.includes(s) || document.body.innerHTML.includes(s),
      );

      return {
        focusedOnOpen, linkInfo, findText, inputType, autocomplete,
        warnInfo, saveDisabled, leakedWhileTyping, serverWarn, hasUpdateBtnAfterSave,
        preserved400, labelClasses, r401Info, okHintTone, preservedOffline, r200Text, readyBadge,
        updateText, freshUpdateVal, escClosedEditorOnly, escFocusedUpdate,
        hideClearedEditor, escCollapsedGuide, escFocusedManage, nullSnapUsedPatch,
        offSub, deleteCalls, vaultStillHas, backOnBadge,
        claudeInfo, codexInfo, acpBadge, toggleCalls: window.__state.toggleCalls.length,
        vis, anyLeak,
      };
    })()`);

    assert.equal(flow['focusedOnOpen'], true);
    assert.deepEqual(flow['linkInfo'], {
      href: 'https://keys.example.com/gemini',
      target: '_blank',
      rel: 'noopener noreferrer',
      text: 'Open Gemini key console',
    });
    assert.ok(String(flow['findText']).includes('Create API key'));
    assert.equal(flow['inputType'], 'password');
    assert.equal(flow['autocomplete'], 'off');
    assert.equal((flow['warnInfo'] as Record<string, unknown>)['tone'], 'warn');
    assert.equal(flow['saveDisabled'], false, 'format hint must never block save');
    assert.equal(flow['leakedWhileTyping'], false);
    assert.ok(String(flow['serverWarn']).includes('gm-'));
    assert.equal(flow['hasUpdateBtnAfterSave'], true);

    assert.equal(flow['preserved400'], 'bad-prefix-secret-994411', 'HTTP 400 must re-open editor and keep draft');
    assert.deepEqual(flow['labelClasses'], { label: 'Gemini API key', key: 'GEMINI_API_KEY' });
    const r401 = flow['r401Info'] as Record<string, unknown>;
    assert.ok(String(r401['text']).includes('Key rejected \u2014 double-check or generate a new key.'));
    assert.equal(r401['helpHref'], 'https://keys.example.com/gemini');
    assert.equal(r401['helpTarget'], '_blank');
    assert.equal(r401['helpRel'], 'noopener noreferrer');
    assert.equal(r401['stillEnabled'], 'true');
    assert.equal(r401['preservedInput'], 'bad-prefix-secret-994411', '401 must not clear user input');
    assert.equal(r401['leakedInDom'], false);

    assert.equal(flow['okHintTone'], 'ok');
    assert.equal(flow['preservedOffline'], 'gm-valid-secret-772200', 'offline verify must not clear input');
    assert.ok(String(flow['r200Text']).includes('37 ms'));
    assert.equal(flow['readyBadge'], 'Ready');
    assert.ok(String(flow['updateText']).includes('replacement key'));
    assert.equal(flow['freshUpdateVal'], '');
    assert.equal(flow['escClosedEditorOnly'], true);
    assert.equal(flow['escFocusedUpdate'], true);
    assert.equal(flow['hideClearedEditor'], true, 'Hide must clear draft and close editor');
    assert.equal(flow['escCollapsedGuide'], true);
    assert.equal(flow['escFocusedManage'], true);
    assert.equal(flow['nullSnapUsedPatch'], true, 'null snapshot must await getSettings() and PATCH instead of /toggle');
    assert.ok(String(flow['offSub']).includes('saved key kept in vault'));
    assert.equal(flow['deleteCalls'], 0, 'toggle OFF must never delete vault secret');
    assert.equal(flow['vaultStillHas'], true);
    assert.equal(flow['backOnBadge'], 'Ready');

    const claude = flow['claudeInfo'] as Record<string, unknown>;
    assert.equal(claude['badge'], 'Auto-detected');
    assert.equal(claude['title'], 'Already authenticated via CLI sign-in \u2014 Ready to use');
    assert.deepEqual(claude['stepKinds'], ['secret', 'verify'], 'detect and auth steps smart-skipped');
    assert.equal(claude['overrideLabel'], 'Update / override API key');

    assert.deepEqual(flow['codexInfo'], { badge: 'Error', hasDocsLink: false });
    assert.equal(flow['acpBadge'], 'Needs CLI');
    assert.equal(flow['toggleCalls'], 2);
    assert.deepEqual(flow['vis'], {
      plugins: { hidden: false, count: 4 },
      models: { hidden: false, count: 4 },
      'agent-runtimes': { hidden: false, count: 4 },
      appearance: { hidden: true, count: 4 },
      gemini: { hidden: false, count: 1 },
      providers: { hidden: false, count: 4 },
    });
    assert.equal(flow['anyLeak'], false);

    // Desktop (1440x900) & Mobile (390x844) x Light & Dark overflow + screenshot check.
    const matrix = [
      { name: 'desktop_light', width: 1440, height: 900, mobile: false, theme: 'warm-paper', scheme: 'light' },
      { name: 'desktop_dark', width: 1440, height: 900, mobile: false, theme: 'terminal-one-dark', scheme: 'dark' },
      { name: 'mobile_light', width: 390, height: 844, mobile: true, theme: 'warm-paper', scheme: 'light' },
      { name: 'mobile_dark', width: 390, height: 844, mobile: true, theme: 'terminal-one-dark', scheme: 'dark' },
    ];
    for (const m of matrix) {
      await cdp.send('Emulation.setDeviceMetricsOverride', {
        width: m.width,
        height: m.height,
        deviceScaleFactor: 1,
        mobile: m.mobile,
      });
      const ov = await cdp.evalJs<{ doc: boolean; page: boolean; sec: boolean; details: string }>(`(async () => {
        document.documentElement.dataset.theme = ${JSON.stringify(m.theme)};
        document.documentElement.dataset.scheme = ${JSON.stringify(m.scheme)};
        const page = document.querySelector('.imp-wb-settings');
        if (page) page.scrollTop = 0;
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const de = document.documentElement;
        const sec = document.querySelector('[data-part="provider-onboarding"]');
        const cards = [...sec.querySelectorAll('article[data-provider]')];
        const cardOver = cards.filter((c) => c.scrollWidth > c.clientWidth + 1).map((c) => c.dataset.provider + ':' + c.scrollWidth + '>' + c.clientWidth);
        return {
          doc: de.scrollWidth <= de.clientWidth + 1,
          page: page.scrollWidth <= page.clientWidth + 1,
          sec: sec.scrollWidth <= sec.clientWidth + 1 && cardOver.length === 0,
          details: JSON.stringify({ de: [de.scrollWidth, de.clientWidth], page: [page.scrollWidth, page.clientWidth], sec: [sec.scrollWidth, sec.clientWidth], cardOver }),
        };
      })()`);
      assert.ok(ov.doc && ov.page && ov.sec, `horizontal overflow in ${m.name}: ${ov.details}`);
      if (SHOT_DIR) {
        const shot = await cdp.send('Page.captureScreenshot', { format: 'png' });
        writeFileSync(join(SHOT_DIR, `provider_onboarding_${m.name}.png`), Buffer.from(String(shot['data']), 'base64'));
        if (m.name === 'desktop_light' || m.name === 'mobile_dark') {
          await cdp.evalJs(`(async () => {
            document.querySelector('article[data-provider="gemini"]')?.scrollIntoView({ block: 'start' });
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          })()`);
          const gShot = await cdp.send('Page.captureScreenshot', { format: 'png' });
          writeFileSync(join(SHOT_DIR, `provider_onboarding_editor_${m.name}.png`), Buffer.from(String(gShot['data']), 'base64'));
        }
      }
    }

    // Clearing section=providers restores collapsed L1 with enabled/count cues; click expands.
    const restoreRes = await cdp.evalJs<Record<string, unknown>>(`(() => {
      const btn = document.querySelector('[data-disc-key="cat:providers"]');
      window.__sigs.secSig.value = '';
      const collapsed = btn.getAttribute('aria-expanded');
      const panelHidden = document.getElementById(btn.getAttribute('aria-controls')).hidden;
      const statusCue = btn.querySelector('[data-part="disc-status"]')?.textContent ?? null;
      const countCue = btn.querySelector('[data-part="disc-count"]')?.textContent ?? null;
      btn.click();
      return { collapsed, panelHidden, statusCue, countCue, reopened: btn.getAttribute('aria-expanded') };
    })()`);
    assert.deepEqual(restoreRes, {
      collapsed: 'false',
      panelHidden: true,
      statusCue: '2 on',
      countCue: '4',
      reopened: 'true',
    });

    // Also verify Agents empty-state & setup-banner links navigate straight to Settings -> Providers.
    const agLinks = await cdp.evalJs<Record<string, unknown>>(`(async () => {
      window.__sigs.ac.abort();
      window.__mod.defineAgentsView();
      const navs = [];
      const host = document.getElementById('host');
      const v = document.createElement('imp-agents-view');
      v.autoLoad = false;
      v.onOpenSettings = (section, href) => navs.push({ section, href });
      v.transport = {
        fetchRuntimes: async () => ({ ok: true, runtimes: [] }),
        fetchPluginsSetup: async () => ({ ok: true, plugins: [] }),
        fetchSessions: async () => ({ ok: true, sessions: [], pending_interactions: [] }),
        fetchQuota: async () => ({ ok: true, buckets: [], profiles: [] }),
      };
      host.replaceChildren(v);
      await v.refreshAll();
      const emptyLink = v.querySelector('[data-testid="open-provider-setup"]');
      const emptyHref = emptyLink?.getAttribute('href');
      emptyLink?.click();
      return { emptyHref, navs };
    })()`);
    assert.equal(agLinks['emptyHref'], '?view=settings&section=providers');
    assert.deepEqual(agLinks['navs'], [{ section: 'providers', href: '?view=settings&section=providers' }]);

    const csp = await cdp.evalJs<string[]>('window.__cspViolations');
    assert.deepEqual(csp, [], `unexpected CSP violations: ${JSON.stringify(csp)}`);
    assert.deepEqual(pageErrors, [], `unexpected page errors: ${JSON.stringify(pageErrors)}`);
    assert.deepEqual(consoleErrors, [], `unexpected console errors: ${JSON.stringify(consoleErrors)}`);
  });
});
