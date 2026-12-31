// Headless-Chrome CDP verification for the guided, declarative Harness Provider Onboarding &
// API-Key Update flow (task-6796, goal-1455 Step 2) across Desktop (1440x900) & Mobile (390x844)
// in Light & Dark themes under strict CSP (`style-src 'self' 'nonce-...'`).

import assert from 'node:assert/strict';
import {type ChildProcess, spawn} from 'node:child_process';
import {existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {createServer, type IncomingMessage, type Server, type ServerResponse} from 'node:http';
import type {AddressInfo} from 'node:net';
import {dirname, extname, join, resolve} from 'node:path';
import {after, before, describe, it} from 'node:test';
import {fileURLToPath} from 'node:url';

import {findChromeBin, resolveTmpParent} from '../../../../clients/web/tests/craft_tier_a.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const UI_DIR = join(REPO_ROOT, 'clients', 'web');
const WB_UI_DIR = join(REPO_ROOT, 'packages', 'workbench', 'ui');
const WB_DIST_DIR = join(WB_UI_DIR, 'dist');
const AG_UI_DIR = join(REPO_ROOT, 'agent', 'ui');
const AG_DIST_DIR = join(AG_UI_DIR, 'dist');
const SW_UI_DIR = join(REPO_ROOT, 'packages', 'swarm', 'ui');
const SW_DIST_DIR = join(SW_UI_DIR, 'dist');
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
    '@plugin/swarm/': `${origin}/plugin-assets/swarm/`,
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
import { defineAgentsView } from '@plugin/agents/agents_panel.js';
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
  let dsHandler: ((req: IncomingMessage, res: ServerResponse, path: string) => boolean) | null = null;

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required when IMP_REQUIRE_CDP=1');
    srv = createServer((req, res) => {
      const u = (req.url ?? '/').split('?')[0] ?? '/';
      if (dsHandler?.(req, res, u)) return;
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
      } else if (u.startsWith('/plugin-assets/swarm/')) {
        const rel = u.slice('/plugin-assets/swarm/'.length);
        const dir = rel.endsWith('.css') ? SW_UI_DIR : SW_DIST_DIR;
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
          if (url.startsWith('/api/plugins/setup') && method === 'GET') {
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

      // 11. Dual-track Claude (CLI signed in still exposes API-key setup & active mode selector, zero masking).
      toggle('claude');
      await waitFor(() => card('claude').querySelector('[data-part="cli-access-track"]'), 'claude dual-track');
      const claudeInfo = {
        badge: card('claude').querySelector('[data-part="provider-status"]').textContent,
        hasCliTrack: Boolean(card('claude').querySelector('[data-part="cli-access-track"]')),
        hasApiTrack: Boolean(card('claude').querySelector('[data-part="api-access-track"]')),
        hasModeBar: Boolean(card('claude').querySelector('[data-part="credential-mode-bar"]')),
        addKeyLabel: card('claude').querySelector('[data-action="add-key"]')?.textContent,
        hasVerifyCli: Boolean(card('claude').querySelector('[data-action="verify-cli"]')),
        hasVerifyApi: Boolean(card('claude').querySelector('[data-action="verify-api"]')),
        verifyBothLabel: card('claude').querySelector('[data-action="verify-provider"]')?.textContent,
      };
      // API-only Gemini renders zero CLI controls.
      const geminiHasCliTrack = Boolean(card('gemini').querySelector('[data-part="cli-access-track"]'));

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
        claudeInfo, geminiHasCliTrack, codexInfo, acpBadge, toggleCalls: window.__state.toggleCalls.length,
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
    assert.equal(flow['readyBadge'], 'API key saved');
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
    assert.equal(flow['backOnBadge'], 'API key saved');

    assert.equal(flow['geminiHasCliTrack'], false, 'API-only provider must omit CLI track');
    const claude = flow['claudeInfo'] as Record<string, unknown>;
    assert.equal(claude['badge'], 'CLI signed in');
    assert.equal(claude['hasCliTrack'], true);
    assert.equal(claude['hasApiTrack'], true);
    assert.equal(claude['hasModeBar'], true);
    assert.equal(claude['addKeyLabel'], 'Add API key');
    assert.equal(claude['hasVerifyCli'], true);
    assert.equal(claude['hasVerifyApi'], true);
    assert.equal(claude['verifyBothLabel'], 'Verify both');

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

    // Desktop (1440x900) & Mobile (443x862, 375x812) x Light/Dark x LTR/RTL overflow check.
    const matrix = [
      { name: 'desktop_light', width: 1440, height: 900, mobile: false, theme: 'warm-paper', scheme: 'light', dir: 'ltr' },
      { name: 'desktop_dark_rtl', width: 1440, height: 900, mobile: false, theme: 'terminal-one-dark', scheme: 'dark', dir: 'rtl' },
      { name: 'mobile_443_light', width: 443, height: 862, mobile: true, theme: 'warm-paper', scheme: 'light', dir: 'ltr' },
      { name: 'mobile_375_dark_rtl', width: 375, height: 812, mobile: true, theme: 'terminal-one-dark', scheme: 'dark', dir: 'rtl' },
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
        document.documentElement.dir = ${JSON.stringify(m.dir)};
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

  it('task-443: dual-track CLI/API flows, confirm-gate, device-code poll/wipe, Share, mode rollback, Verify both, offline & 44px LTR/RTL', async () => {
    pageErrors.length = 0;
    consoleErrors.length = 0;
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await cdp.send('Page.navigate', { url: origin });
    await cdp.evalJs(`new Promise((r, j) => {
      const t = setTimeout(() => j(new Error('boot timeout')), 15000);
      const tick = () => window.__ready ? (clearTimeout(t), r(true)) : setTimeout(tick, 20);
      tick();
    })`);

    const waitExpr = async (expr: string, label: string, timeoutMs = 6_000): Promise<void> => {
      const deadline = Date.now() + timeoutMs;
      while (Date.now() < deadline) {
        if (await cdp.evalJs<boolean>(`Boolean(${expr})`)) return;
        await new Promise((r) => setTimeout(r, 25));
      }
      assert.fail(`timeout waiting for ${label}`);
    };

    const trustedClick = async (selector: string): Promise<void> => {
      await waitExpr(`document.querySelector(${JSON.stringify(selector)})`, `selector ${selector}`);
      const pt = await cdp.evalJs<{ x: number; y: number; w: number; h: number }>(`(async () => {
        const el = document.querySelector(${JSON.stringify(selector)});
        el.scrollIntoView({ block: 'center', inline: 'center' });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const r = el.getBoundingClientRect();
        return { x: r.left + r.width / 2, y: r.top + r.height / 2, w: r.width, h: r.height };
      })()`);
      assert.ok(pt.w > 0 && pt.h > 0, `expected visible rect for ${selector}: ${JSON.stringify(pt)}`);
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: pt.x, y: pt.y });
      await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
    };

    const assertNoStuckOverlay = async (label: string): Promise<void> => {
      const st = await cdp.evalJs<{ gates: number; inert: string[]; locks: string[]; bodyPe: string; hostPe: string; bodyOv: string; docOv: string }>(`(() => ({
        gates: document.querySelectorAll('imp-confirm-gate[open]').length,
        inert: [...document.querySelectorAll('[inert]')]
          .filter((e) => !e.hidden && !e.closest('[hidden]') && getComputedStyle(e).display !== 'none' && !e.matches('imp-toast[data-state="exiting"]'))
          .map((e) => e.tagName + '#' + e.id + '.' + e.className + (e.dataset.state ? '[state=' + e.dataset.state + ']' : '')),
        locks: [...document.documentElement.attributes, ...document.body.attributes]
          .filter((a) => /scroll-?lock|modal-open/i.test(a.name))
          .map((a) => a.name),
        bodyPe: document.body.style.pointerEvents,
        hostPe: document.getElementById('host').style.pointerEvents,
        bodyOv: document.body.style.overflow,
        docOv: document.documentElement.style.overflow,
      }))()`);
      assert.deepEqual(st, { gates: 0, inert: [], locks: [], bodyPe: '', hostPe: '', bodyOv: '', docOv: '' }, `${label}: stuck overlay state`);
    };

    const confirmGateTrusted = async (expectedTitlePart: string, expectedRev: 'two-way' | 'one-way' = 'one-way'): Promise<void> => {
      await waitExpr(`document.querySelector('imp-confirm-gate[open]')`, `confirm gate (${expectedTitlePart})`);
      const meta = await cdp.evalJs<{ title: string; rev: string; text: string }>(`(() => {
        const g = document.querySelector('imp-confirm-gate[open]');
        return { title: g.title, rev: g.reversibility, text: g.textContent || '' };
      })()`);
      assert.ok(meta.title.includes(expectedTitlePart), `expected gate title containing "${expectedTitlePart}", got "${meta.title}"`);
      assert.equal(meta.rev, expectedRev, `expected reversibility "${expectedRev}" for "${meta.title}", got "${meta.rev}"`);
      if (expectedRev === 'two-way') {
        assert.equal(/one[-_ ]?way|cannot undo|irreversible/i.test(meta.text), false, `unexpected one-way copy in "${meta.text}"`);
      }
      await trustedClick('imp-confirm-gate[open] [data-part="confirm"]');
      await waitExpr(`!document.querySelector('imp-confirm-gate[open]')`, `confirm gate closed (${expectedTitlePart})`);
      await assertNoStuckOverlay(`after confirm ${expectedTitlePart}`);
    };

    await cdp.evalJs(`(async () => {
      const { signal, createImpClient, createHttpDeviceAuthApi, mountWorkbenchSettings } = window.__mod;
      localStorage.clear();
      sessionStorage.clear();
      const cacheSaves = [];
      let cached = null;
      const st = {
        codexCli: false,
        codexKey: true,
        codexMode: 'auto',
        acpShared: false,
        acpMode: 'auto',
        claudeMode: 'auto',
        authSession: null,
        nextAuthMode: 'insecure_login',
        verifyMode: 'partial',
        baseHash: 'bh-1',
        authPosts: [],
        authPollUrls: [],
        cancelPosts: [],
        putCalls: [],
        deleteCalls: [],
        verifyCalls: [],
        patchCalls: [],
        patchGate: null,
        cacheSaves,
        cacheClears: 0,
      };
      window.__dt = st;

      const effOf = (mode, cli, stored, env) => {
        if (mode === 'cli_login') return cli ? 'cli_login' : 'unconfigured';
        if (mode === 'api_key') return (stored || env) ? 'api_key' : 'unconfigured';
        return stored ? 'api_key' : cli ? 'cli_login' : env ? 'api_key' : 'unconfigured';
      };

      const buildReports = () => {
        const codexReady = st.codexCli || st.codexKey;
        const codexEff = effOf(st.codexMode, st.codexCli, st.codexKey, false);
        const claudeEff = effOf(st.claudeMode, true, false, true);
        const acpEff = effOf(st.acpMode, false, st.acpShared, false);
        return [
          {
            plugin: 'acp',
            enabled: true,
            is_harness_provider: true,
            has_setup: true,
            state: st.acpShared ? 'ready' : 'needs_auth',
            badge: st.acpShared ? 'Ready' : 'Sign-in Required',
            summary: 'Multi-preset ACP runtime.',
            require_any_binary: true,
            binaries: [
              { name: 'Gemini CLI', binary: 'gemini', optional: true, state: 'ready', detected_version: '0.9.2' },
              { name: 'OpenCode', binary: 'opencode', optional: true, state: 'needs_binary' },
              { name: 'Muse', binary: 'muse', optional: true, state: 'needs_binary' },
            ],
            cli_access: {
              declared: true,
              authenticated: false,
              label: 'ACP preset CLI',
              has_login: false,
              has_device_login: false,
              has_logout: false,
              help: 'Sign in with \`gemini\`, \`opencode auth login\`, or \`muse login\`.',
            },
            api_access: {
              declared: true,
              configured: st.acpShared,
              configured_keys: st.acpShared ? ['ANTHROPIC_API_KEY'] : [],
              backends: st.acpShared ? ['vault'] : [],
              has_stored_key: st.acpShared,
              has_env_key: false,
              ungranted_shareable_keys: st.acpShared ? [] : ['ANTHROPIC_API_KEY'],
              shareable_from: st.acpShared ? {} : { ANTHROPIC_API_KEY: 'claude' },
            },
            both_configured: false,
            credential_mode: st.acpMode,
            effective_access: acpEff,
            secrets: [
              {
                key: 'ANTHROPIC_API_KEY',
                label: 'Anthropic key',
                optional: true,
                present: st.acpShared,
                ...(st.acpShared
                  ? { backend: 'vault', fingerprint: 'key_fp8:aa11bb22' }
                  : { grant_required: true, shareable_from: 'claude' }),
              },
              {
                key: 'OPENAI_API_KEY',
                label: 'OpenAI key',
                optional: true,
                present: false,
                grant_required: true,
                shareable_from: 'codex',
              },
            ],
            onboarding: {
              docs_url: 'https://docs.example.com/acp',
              freshness: { status: 'fresh', last_verified: '2026-12-24', max_age_days: 90 },
              auto_detected: { already_authenticated: st.acpShared, binaries_ready: true },
            },
            checked_at_ms: Date.now(),
          },
          {
            plugin: 'claude',
            enabled: true,
            is_harness_provider: true,
            has_setup: true,
            state: 'ready',
            badge: 'Ready',
            summary: 'CLI signed in; ambient env key present.',
            cli_access: {
              declared: true,
              authenticated: true,
              label: 'Claude CLI',
              login_cmd: ['claude', 'auth', 'login'],
              logout_cmd: ['claude', 'auth', 'logout'],
              has_login: true,
              has_device_login: false,
              has_logout: true,
            },
            api_access: {
              declared: true,
              configured: true,
              configured_keys: ['ANTHROPIC_API_KEY'],
              backends: ['environment'],
              has_stored_key: false,
              has_env_key: true,
            },
            both_configured: true,
            credential_mode: st.claudeMode,
            effective_access: claudeEff,
            secrets: [{
              key: 'ANTHROPIC_API_KEY',
              optional: true,
              present: true,
              backend: 'environment',
              fingerprint: 'key_fp8:ee001122',
              can_override: true,
            }],
            onboarding: {
              docs_url: 'https://docs.example.com/claude',
              freshness: { status: 'fresh', last_verified: '2026-12-24', max_age_days: 90 },
              auto_detected: { already_authenticated: true, binaries_ready: true, sources: ['cli_auth', 'environment'] },
            },
            checked_at_ms: Date.now(),
          },
          {
            plugin: 'cli_only',
            enabled: true,
            is_harness_provider: true,
            has_setup: true,
            state: 'ready',
            badge: 'Ready',
            summary: 'CLI-only runtime.',
            cli_access: {
              declared: true,
              authenticated: true,
              label: 'CLI Only',
              login_cmd: ['clionly', 'login'],
              logout_cmd: ['clionly', 'logout'],
              has_login: true,
              has_logout: true,
            },
            api_access: { declared: false, configured: false },
            both_configured: false,
            credential_mode: 'auto',
            effective_access: 'cli_login',
            secrets: [],
            checked_at_ms: Date.now(),
          },
          {
            plugin: 'codex',
            enabled: true,
            is_harness_provider: true,
            has_setup: true,
            state: codexReady ? 'ready' : 'needs_auth',
            badge: codexReady ? 'Ready' : 'Sign-in Required',
            summary: 'Codex dual-track runtime.',
            cli_access: {
              declared: true,
              authenticated: st.codexCli,
              label: 'Codex CLI',
              login_cmd: ['codex', 'login'],
              device_login_cmd: ['codex', 'login', '--device-auth'],
              logout_cmd: ['codex', 'logout'],
              has_login: true,
              has_device_login: true,
              has_logout: true,
              device_auth_recommended: true,
              docs_url: 'https://docs.example.com/codex-cli',
            },
            api_access: {
              declared: true,
              configured: st.codexKey,
              configured_keys: st.codexKey ? ['OPENAI_API_KEY'] : [],
              backends: st.codexKey ? ['vault'] : [],
              has_stored_key: st.codexKey,
              has_env_key: false,
            },
            both_configured: st.codexCli && st.codexKey,
            credential_mode: st.codexMode,
            effective_access: codexEff,
            secrets: [{
              key: 'OPENAI_API_KEY',
              label: 'OpenAI API key',
              optional: true,
              present: st.codexKey,
              ...(st.codexKey ? { backend: 'vault', fingerprint: 'key_fp8:99aa88bb' } : {}),
              help_url: 'https://keys.example.com/codex',
              validate: { kind: 'http_get', url: 'https://api.example.com/v1/models' },
            }],
            onboarding: {
              docs_url: 'https://docs.example.com/codex',
              freshness: { status: 'fresh', last_verified: '2026-12-24', max_age_days: 90 },
              auto_detected: { already_authenticated: codexReady, binaries_ready: true },
            },
            checked_at_ms: Date.now(),
          },
          {
            plugin: 'gemini',
            enabled: true,
            is_harness_provider: true,
            has_setup: true,
            state: 'ready',
            badge: 'Ready',
            summary: 'API-only provider.',
            cli_access: { declared: false, authenticated: false },
            api_access: {
              declared: true,
              configured: true,
              configured_keys: ['GEMINI_API_KEY'],
              backends: ['keychain'],
              has_stored_key: true,
            },
            both_configured: false,
            credential_mode: 'auto',
            effective_access: 'api_key',
            secrets: [{
              key: 'GEMINI_API_KEY',
              present: true,
              backend: 'keychain',
              fingerprint: 'key_fp8:77665544',
              help_url: 'https://keys.example.com/gemini',
            }],
            checked_at_ms: Date.now(),
          },
        ];
      };

      const jsonResp = (obj, status = 200) =>
        new Response(JSON.stringify(obj), { status, headers: { 'content-type': 'application/json' } });

      const client = createImpClient({
        fetch: async (input, init) => {
          const parsed = new URL(String(input), location.origin);
          const url = parsed.pathname + parsed.search;
          const method = init?.method ?? 'GET';
          if (parsed.pathname === '/api/hello') return jsonResp({ capabilities: [] });
          if (url.startsWith('/api/plugins/setup') && method === 'GET') {
            return jsonResp({ plugins: buildReports(), secret_store: { default_backend: 'vault' } });
          }
          if (url === '/api/settings?view=values' && method === 'GET') {
            return jsonResp({ view: 'values', file: { baseHash: st.baseHash }, values: {} });
          }
          if (url === '/api/settings' && method === 'PATCH') {
            const body = JSON.parse(String(init.body));
            st.patchCalls.push(body);
            if (st.patchGate) {
              const g = st.patchGate;
              st.patchGate = null;
              const rep = await g;
              if (rep.status >= 400) return jsonResp(rep.body, rep.status);
            }
            for (const op of body.ops ?? []) {
              if (op.path === 'plugins.codex.credential_mode') st.codexMode = op.value;
            }
            st.baseHash = 'bh-' + (st.patchCalls.length + 1);
            return jsonResp({ ok: true, changedPaths: (body.ops ?? []).map((o) => o.path) });
          }
          const authM = /^\\/api\\/plugins\\/([^/]+)\\/setup\\/auth(\\?.*)?$/.exec(url);
          if (authM && method === 'POST') {
            const p = authM[1];
            const body = JSON.parse(String(init.body));
            st.authPosts.push({ plugin: p, body });
            if (body.action === 'logout') {
              st.codexCli = false;
              st.authSession = null;
              return jsonResp({
                ok: true,
                plugin: p,
                message: 'Signed out of CLI. Stored API keys remain intact.',
                setup: buildReports().find((r) => r.plugin === p),
              });
            }
            if (st.nextAuthMode === 'immediate_ok') {
              st.codexCli = true;
              st.authSession = null;
              return jsonResp({
                ok: true,
                plugin: p,
                session: { session_id: 's-ok', plugin: p, action: body.action, effective_action: body.action, state: 'completed', command: 'codex login', started_at_ms: 1, updated_at_ms: 2, expires_at_ms: 9 },
                setup: buildReports().find((r) => r.plugin === p),
              });
            }
            const isInsec = st.nextAuthMode === 'insecure_login';
            const code = isInsec ? 'BAD-1111' : st.nextAuthMode === 'collapse' ? 'COLL-2222' : st.nextAuthMode === 'wipe' ? 'WIPE-5555' : 'WXYZ-9876';
            const vUrl = isInsec ? 'http://insecure.example.com/phish' : 'https://auth.example.com/device';
            st.authSession = {
              session_id: 's-' + code,
              plugin: p,
              action: body.action,
              effective_action: body.action,
              state: 'awaiting_user',
              command: body.action === 'device_login' ? 'codex login --device-auth' : 'codex login',
              started_at_ms: 1,
              updated_at_ms: 1,
              expires_at_ms: 999999,
              challenge: { verification_url: vUrl, user_code: code },
              message: 'Approve in your browser.',
            };
            return jsonResp({ ok: true, plugin: p, session: st.authSession });
          }
          if (authM && method === 'GET') {
            const p = authM[1];
            st.authPollUrls.push(url);
            const active = st.authSession && (st.authSession.state === 'running' || st.authSession.state === 'awaiting_user');
            return jsonResp({
              ok: true,
              plugin: p,
              ...(st.authSession ? { session: st.authSession } : {}),
              ...(!active ? { setup: buildReports().find((r) => r.plugin === p) } : {}),
            });
          }
          const cancelM = /^\\/api\\/plugins\\/([^/]+)\\/setup\\/auth\\/cancel$/.exec(url);
          if (cancelM && method === 'POST') {
            const p = cancelM[1];
            const body = JSON.parse(String(init.body));
            st.cancelPosts.push({ plugin: p, body });
            st.authSession = null;
            return jsonResp({ ok: true, plugin: p, setup: buildReports().find((r) => r.plugin === p) });
          }
          const secM = /^\\/api\\/plugins\\/([^/]+)\\/secrets(\\?.*)?$/.exec(url);
          if (secM && method === 'PUT') {
            const p = secM[1];
            const body = JSON.parse(String(init.body));
            st.putCalls.push({ plugin: p, body });
            if (p === 'acp' && body.key === 'ANTHROPIC_API_KEY' && body.grant_existing && body.confirmed) st.acpShared = true;
            if (p === 'codex' && body.key === 'OPENAI_API_KEY') st.codexKey = true;
            return jsonResp({ ok: true, plugin: p, key: body.key, setup: buildReports().find((r) => r.plugin === p) });
          }
          if (secM && method === 'DELETE') {
            const p = secM[1];
            st.deleteCalls.push({ plugin: p, url });
            if (p === 'codex') st.codexKey = false;
            return jsonResp({ ok: true, plugin: p, key: 'OPENAI_API_KEY', deleted: true, setup: buildReports().find((r) => r.plugin === p) });
          }
          const verM = /^\\/api\\/plugins\\/([^/]+)\\/setup\\/verify$/.exec(url);
          if (verM && method === 'POST') {
            const p = verM[1];
            const body = JSON.parse(String(init.body));
            st.verifyCalls.push({ plugin: p, body });
            const rep = buildReports().find((r) => r.plugin === p);
            if (body.target === 'auth') {
              return jsonResp({ ok: true, plugin: p, status: 'verified', target: 'auth', latency_ms: 14, message: 'CLI verified.', checks: [{ ok: true, status: 'verified', track: 'cli', latency_ms: 14, message: 'CLI session valid.' }], setup: rep });
            }
            if (body.target === 'secret') {
              return jsonResp({ ok: true, plugin: p, status: 'verified', target: 'secret', secret_key: 'OPENAI_API_KEY', latency_ms: 21, message: 'API key verified.', checks: [{ ok: true, status: 'verified', track: 'api', secret_key: 'OPENAI_API_KEY', latency_ms: 21, message: 'HTTP 200.' }], setup: rep });
            }
            if (st.verifyMode === 'partial') {
              return jsonResp({
                ok: false,
                plugin: p,
                status: 'key_rejected',
                target: 'both',
                latency_ms: 33,
                message: 'CLI passed; API key rejected.',
                checks: [
                  { ok: true, status: 'verified', track: 'cli', latency_ms: 10, message: 'CLI session valid.' },
                  { ok: false, status: 'key_rejected', track: 'api', secret_key: 'OPENAI_API_KEY', http_status: 401, latency_ms: 23, message: 'HTTP 401 invalid key.' },
                ],
                setup: rep,
              });
            }
            return jsonResp({
              ok: true,
              plugin: p,
              status: 'verified',
              target: 'both',
              latency_ms: 28,
              message: 'Both CLI and API key verified.',
              checks: [
                { ok: true, status: 'verified', track: 'cli', latency_ms: 9, message: 'CLI session valid.' },
                { ok: true, status: 'verified', track: 'api', secret_key: 'OPENAI_API_KEY', latency_ms: 19, message: 'HTTP 200.' },
              ],
              setup: rep,
            });
          }
          return jsonResp({ error: 'not found' }, 404);
        },
      });

      const snap = { file: { path: '/tmp/config.toml', exists: true, writable: true, baseHash: 'bh-1', overrideCount: 0 }, pendingRestartKeys: [], allowRestart: true, unmodeledSections: [], sections: [] };
      const offlineSig = signal(false);
      const ac = new AbortController();
      window.__dtOffline = offlineSig;
      window.__dtAc = ac;
      window.__dtMounted = mountWorkbenchSettings(document.getElementById('host'), {
        api: {
          ...createHttpDeviceAuthApi(client),
          getSettings: async () => snap,
          getRawSettings: async () => ({ path: '/tmp/config.toml', content: '', baseHash: 'bh-1', exists: true }),
          patchSettings: async () => ({ ok: true, snapshot: snap, changedPaths: [], requiresRestart: [] }),
          requestRestart: async () => true,
        },
        providerCache: {
          peek: () => cached,
          save: (ov) => { cached = ov; cacheSaves.push(JSON.stringify(ov)); },
          clear: () => { cached = null; st.cacheClears += 1; },
        },
        snapshot: signal(snap),
        query: signal(''),
        modifiedOnly: signal(false),
        section: signal('providers'),
        offline: offlineSig,
        setQuery: () => {},
        setModifiedOnly: () => {},
        onSnapshotCommitted: () => {},
        signal: ac.signal,
      });
      await window.__dtMounted.refreshProviders();
      const dl = Date.now() + 5000;
      while (!document.querySelector('article[data-provider="acp"] [data-action="toggle-provider-guide"]') && Date.now() < dl) {
        await new Promise((r) => setTimeout(r, 20));
      }
      if (!document.querySelector('article[data-provider="acp"]')) {
        const btn = document.querySelector('[data-disc-key="cat:providers"]');
        throw new Error('no acp card; disc=' + btn?.getAttribute('aria-expanded') + ' secHidden=' + document.querySelector('[data-part="provider-onboarding"]')?.hidden + ' html=' + document.querySelector('[data-part="provider-onboarding"]')?.textContent?.slice(0, 200));
      }
      for (const id of ['acp', 'claude', 'cli_only', 'codex', 'gemini']) {
        document.querySelector('article[data-provider="' + id + '"] [data-action="toggle-provider-guide"]').click();
      }
    })()`);

    // 1. Track separation: CLI-only, API-only, ambient-env + CLI, API-saved without CLI (zero masking), ACP presets.
    const shapes = await cdp.evalJs<Record<string, unknown>>(`(() => {
      const c = (id) => document.querySelector('article[data-provider="' + id + '"]');
      return {
        cliOnly: {
          badge: c('cli_only').querySelector('[data-part="provider-status"]').textContent,
          cli: Boolean(c('cli_only').querySelector('[data-part="cli-access-track"]')),
          api: Boolean(c('cli_only').querySelector('[data-part="api-access-track"]')),
          mode: Boolean(c('cli_only').querySelector('[data-part="credential-mode-bar"]')),
          verify: c('cli_only').querySelector('[data-action="verify-provider"]').textContent,
        },
        gemini: {
          badge: c('gemini').querySelector('[data-part="provider-status"]').textContent,
          cli: Boolean(c('gemini').querySelector('[data-part="cli-access-track"]')),
          deadCli: c('gemini').querySelectorAll('[data-action="cli-sign-in"],[data-action="cli-device-login"],[data-action="cli-sign-out"],[data-action="verify-cli"]').length,
          mode: Boolean(c('gemini').querySelector('[data-part="credential-mode-bar"]')),
        },
        claude: {
          badge: c('claude').querySelector('[data-part="provider-status"]').textContent,
          sub: c('claude').querySelector('.imp-wb-prov-sub').textContent,
          envNote: c('claude').querySelector('[data-part="ambient-env-note"]')?.textContent ?? '',
          upd: c('claude').querySelector('[data-action="update-key"]')?.textContent,
          hasDel: Boolean(c('claude').querySelector('[data-action="delete-secret"]')),
          hasSignOut: Boolean(c('claude').querySelector('[data-action="cli-sign-out"]')),
        },
        codex: {
          badge: c('codex').querySelector('[data-part="provider-status"]').textContent,
          devVariant: c('codex').querySelector('[data-action="cli-device-login"]')?.variant,
          hasDevHint: Boolean(c('codex').querySelector('[data-part="device-auth-hint"]')),
          signInLabel: c('codex').querySelector('[data-action="cli-sign-in"]')?.textContent,
          cmds: [...c('codex').querySelectorAll('.imp-wb-prov-cmd code')].map((e) => e.textContent),
        },
        acpPresets: [...c('acp').querySelectorAll('[data-part="preset-cli-list"] [data-preset-binary]')].map((r) => ({
          bin: r.dataset.presetBinary,
          cmd: r.querySelector('.imp-wb-prov-cmd code')?.textContent ?? null,
          badge: r.querySelector('imp-badge')?.textContent,
        })),
      };
    })()`);
    assert.deepEqual(shapes['cliOnly'], { badge: 'CLI signed in', cli: true, api: false, mode: false, verify: 'Verify CLI' });
    assert.deepEqual(shapes['gemini'], { badge: 'API key saved', cli: false, deadCli: 0, mode: false });
    const cl = shapes['claude'] as Record<string, unknown>;
    assert.equal(cl['badge'], 'CLI + API ready');
    assert.match(String(cl['sub']), /ambient env overridden/);
    assert.match(String(cl['envNote']), /overridden by active CLI sign-in/);
    assert.equal(cl['upd'], 'Override in vault');
    assert.equal(cl['hasDel'], false, 'ambient env key must not offer vault Delete key');
    assert.equal(cl['hasSignOut'], true);
    assert.deepEqual(shapes['codex'], {
      badge: 'API key saved',
      devVariant: 'primary',
      hasDevHint: true,
      signInLabel: 'Sign in',
      cmds: ['codex login', 'codex login --device-auth'],
    });
    assert.deepEqual(shapes['acpPresets'], [
      { bin: 'gemini', cmd: 'gemini', badge: 'CLI installed' },
      { bin: 'opencode', cmd: 'opencode auth login', badge: 'Not installed' },
      { bin: 'muse', cmd: 'muse login', badge: 'Not installed' },
    ]);

    // 2. Sign in is reversible (two-way): zero one-way confirm gate or badge in DOM,
    //    rejects non-HTTPS challenge URL, Escape cancels & wipes challenge.
    assert.equal(
      await cdp.evalJs<boolean>(`/one[-_ ]?way|irreversible/i.test([...document.querySelectorAll('article[data-provider]')].map((e) => e.textContent || '').join(' '))`),
      false,
      'provider cards must carry zero one-way/irreversible tags',
    );
    await trustedClick('article[data-provider="codex"] [data-action="cli-sign-in"]');
    assert.equal(await cdp.evalJs<number>(`document.querySelectorAll('imp-confirm-gate[open]').length`), 0, 'sign-in must not open a confirm gate');
    await waitExpr(`document.querySelector('article[data-provider="codex"] [data-part="auth-challenge"]')`, 'insecure challenge shown');
    assert.equal(
      await cdp.evalJs<boolean>(`Boolean(document.querySelector('article[data-provider="codex"] [data-part="auth-challenge-link"]'))`),
      false,
      'non-HTTPS verification_url must be dropped by safeHttpsUrl',
    );
    await cdp.evalJs(`document.querySelector('article[data-provider="codex"] [data-action="cancel-auth"]').dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))`);
    await waitExpr(`window.__dt.cancelPosts.length === 1 && !document.querySelector('article[data-provider="codex"] [data-part="auth-challenge"]')`, 'Escape cancelled challenge');
    const afterEsc = await cdp.evalJs<{ guideOpen: boolean; leaked: boolean; focused: boolean }>(`(() => {
      const c = document.querySelector('article[data-provider="codex"]');
      const b = c.querySelector('[data-action="cli-device-login"]');
      return {
        guideOpen: Boolean(c.querySelector('[data-part="provider-guide"]')),
        leaked: document.body.textContent.includes('BAD-1111'),
        focused: b === document.activeElement || Boolean(b?.contains(document.activeElement)),
      };
    })()`);
    assert.deepEqual(afterEsc, { guideOpen: true, leaked: false, focused: true });

    // 3. Device-code flow: HTTPS link, Copy code, zero cache/storage/URL persistence,
    //    preserveDom across refresh & active poll (no ?refresh=1), auto-refresh to CLI + API ready.
    await cdp.evalJs(`window.__dt.nextAuthMode = 'device';`);
    await trustedClick('article[data-provider="codex"] [data-action="cli-device-login"]');
    assert.equal(await cdp.evalJs<number>(`document.querySelectorAll('imp-confirm-gate[open]').length`), 0, 'device-code sign-in must not open a confirm gate');
    await waitExpr(`document.querySelector('article[data-provider="codex"] [data-part="auth-user-code"]')?.textContent === 'WXYZ-9876'`, 'device code shown');
    if (SHOT_DIR) {
      await new Promise((r) => setTimeout(r, 120));
      const sh = await cdp.send('Page.captureScreenshot', { format: 'png' });
      writeFileSync(join(SHOT_DIR, 'after_signin_no_gate.png'), Buffer.from(String(sh['data']), 'base64'));
    }
    const chAudit = await cdp.evalJs<Record<string, unknown>>(`(async () => {
      const c = document.querySelector('article[data-provider="codex"]');
      const a = c.querySelector('[data-part="auth-challenge-link"]');
      c.querySelector('[data-action="copy-auth-code"]').click();
      c.querySelector('[data-action="update-key"]').click();
      const c2 = document.querySelector('article[data-provider="codex"]');
      const inp = c2.querySelector('imp-input[data-secret-key="OPENAI_API_KEY"]');
      inp.inputElement.focus();
      inp.inputElement.value = 'sk-draft-keep-42';
      inp.inputElement.dispatchEvent(new Event('input', { bubbles: true }));
      window.__keepInp = inp;
      window.__keepCh = c2.querySelector('[data-part="auth-challenge"]');
      await window.__dtMounted.refreshProviders();
      const ls = JSON.stringify(Object.entries(localStorage));
      const ss = JSON.stringify(Object.entries(sessionStorage));
      const cs = window.__dt.cacheSaves.join('\\n');
      return {
        href: a?.getAttribute('href'),
        target: a?.getAttribute('target'),
        rel: a?.getAttribute('rel'),
        persisted: [ls, ss, cs, location.href].some((s) => s.includes('WXYZ-9876') || s.includes('auth.example.com/device')),
      };
    })()`);
    assert.deepEqual(chAudit, {
      href: 'https://auth.example.com/device',
      target: '_blank',
      rel: 'noopener noreferrer',
      persisted: false,
    });
    await waitExpr(`window.__dt.authPollUrls.length >= 1`, 'first active auth poll');
    const afterPoll = await cdp.evalJs<Record<string, unknown>>(`(() => {
      const c = document.querySelector('article[data-provider="codex"]');
      const inp = c.querySelector('imp-input[data-secret-key="OPENAI_API_KEY"]');
      return {
        pollUrls: window.__dt.authPollUrls.slice(),
        sameInp: inp === window.__keepInp,
        sameCh: c.querySelector('[data-part="auth-challenge"]') === window.__keepCh,
        draftVal: inp?.value,
        focused: document.activeElement === inp?.inputElement,
        code: c.querySelector('[data-part="auth-user-code"]')?.textContent,
      };
    })()`);
    assert.equal((afterPoll['pollUrls'] as string[]).some((u) => u.includes('refresh=1')), false, 'active auth poll must omit ?refresh=1');
    assert.equal(afterPoll['sameInp'], true, 'preserveDom must keep password input node across refresh & unchanged poll');
    assert.equal(afterPoll['sameCh'], true, 'preserveDom must keep active challenge node across refresh & unchanged poll');
    assert.equal(afterPoll['draftVal'], 'sk-draft-keep-42');
    assert.equal(afterPoll['focused'], true);
    assert.equal(afterPoll['code'], 'WXYZ-9876');

    // Complete device-code session -> auto-refresh to CLI + API ready & wipe challenge.
    await cdp.evalJs(`(() => {
      window.__dt.codexCli = true;
      window.__dt.authSession = { ...window.__dt.authSession, state: 'completed', message: 'Signed in via device code.' };
    })()`);
    await waitExpr(`document.querySelector('article[data-provider="codex"] [data-part="provider-status"]')?.textContent === 'CLI + API ready'`, 'auto-refresh CLI + API ready');
    assert.deepEqual(
      await cdp.evalJs(`(() => { const c = document.querySelector('article[data-provider="codex"]'); return [c.dataset.status, c.dataset.accessStatus]; })()`),
      ['ready', 'both_ready'],
    );
    assert.equal(await cdp.evalJs<boolean>(`!document.querySelector('article[data-provider="codex"] [data-part="auth-challenge"]') && !document.body.textContent.includes('WXYZ-9876')`), true);
    await cdp.evalJs(`document.querySelector('article[data-provider="codex"] [data-action="cancel-secret"]')?.click()`);

    // 4. Draft wipe on Add API key Cancel (no resurrection) + symmetric open/close wiping active challenge.
    const draftWipe = await cdp.evalJs<string>(`(() => {
      const c = () => document.querySelector('article[data-provider="acp"]');
      c().querySelector('[data-action="add-key"][data-secret-key="OPENAI_API_KEY"]').click();
      const inp = c().querySelector('imp-input[data-secret-key="OPENAI_API_KEY"]');
      inp.inputElement.value = 'sk-cancel-leak';
      inp.inputElement.dispatchEvent(new Event('input', { bubbles: true }));
      c().querySelector('[data-action="cancel-secret"]').click();
      c().querySelector('[data-action="add-key"][data-secret-key="OPENAI_API_KEY"]').click();
      const reopened = c().querySelector('imp-input[data-secret-key="OPENAI_API_KEY"]').value;
      c().querySelector('[data-action="cancel-secret"]').click();
      return reopened;
    })()`);
    assert.equal(draftWipe, '', 'cancelled Add API key draft must not resurrect on reopen');

    await cdp.evalJs(`window.__dt.nextAuthMode = 'collapse';`);
    await trustedClick('article[data-provider="codex"] [data-action="cli-device-login"]');
    await waitExpr(`document.querySelector('article[data-provider="codex"] [data-part="auth-user-code"]')?.textContent === 'COLL-2222'`, 'collapse challenge shown');
    const sym = await cdp.evalJs<Record<string, unknown>>(`(() => {
      const c = () => document.querySelector('article[data-provider="codex"]');
      const e1 = c().querySelector('[data-action="toggle-provider-guide"]').getAttribute('aria-expanded');
      c().querySelector('[data-action="toggle-provider-guide"]').click();
      const e2 = c().querySelector('[data-action="toggle-provider-guide"]').getAttribute('aria-expanded');
      const goneClosed = !c().querySelector('[data-part="provider-guide"]') && !document.body.textContent.includes('COLL-2222');
      c().querySelector('[data-action="toggle-provider-guide"]').click();
      const e3 = c().querySelector('[data-action="toggle-provider-guide"]').getAttribute('aria-expanded');
      const goneReopen = !c().querySelector('[data-part="auth-challenge"]') && !document.body.textContent.includes('COLL-2222');
      return { e1, e2, e3, goneClosed, goneReopen };
    })()`);
    assert.deepEqual(sym, { e1: 'true', e2: 'false', e3: 'true', goneClosed: true, goneReopen: true });
    await waitExpr(`window.__dt.cancelPosts.length === 2`, 'collapse cancelled remote auth session');

    // 5. Share from <plugin> behind reversible (two-way) <imp-confirm-gate>.
    await trustedClick('article[data-provider="acp"] [data-action="grant-secret"][data-secret-key="ANTHROPIC_API_KEY"]');
    await confirmGateTrusted('Share ANTHROPIC_API_KEY from claude', 'two-way');
    await waitExpr(`document.querySelector('article[data-provider="acp"] [data-secret-key="ANTHROPIC_API_KEY"] [data-part="secret-status"]')?.textContent?.includes('Saved')`, 'shared key saved');
    assert.deepEqual(await cdp.evalJs('window.__dt.putCalls'), [
      { plugin: 'acp', body: { key: 'ANTHROPIC_API_KEY', grant_existing: true, confirmed: true } },
    ]);

    // 6. credential_mode 0ms optimistic switch + working toast morph + 500 rollback.
    await cdp.evalJs(`for (const t of document.querySelectorAll('imp-toast')) { t.dismiss?.(); t.remove(); }`);
    const mode0 = await cdp.evalJs<Record<string, unknown>>(`(() => {
      window.__dt.patchGate = new Promise((r) => { window.__dtResolvePatch = r; });
      document.querySelector('article[data-provider="codex"] [data-action="set-credential-mode"][data-mode="cli_login"]').click();
      const c = document.querySelector('article[data-provider="codex"]');
      const wt = [...document.querySelectorAll('imp-toast')].find((t) => !t.dismissed);
      window.__dtWt = wt;
      return {
        pressed: c.querySelector('[data-mode="cli_login"]').getAttribute('aria-pressed'),
        eff: c.querySelector('[data-part="effective-access-badge"]').textContent,
        toastDur: wt?.duration,
      };
    })()`);
    assert.deepEqual(mode0, { pressed: 'true', eff: 'Active: CLI login (subscription)', toastDur: 0 });
    await cdp.evalJs(`window.__dtResolvePatch({ status: 200, body: { ok: true } })`);
    await waitExpr(`window.__dtWt?.tone === 'ok' && !document.querySelector('article[data-provider="codex"] [data-mode="api_key"]').disabled`, 'mode switch settled ok');
    const lastPatch = await cdp.evalJs<Record<string, unknown>>('window.__dt.patchCalls[0]');
    assert.equal(lastPatch['baseHash'], 'bh-1');
    assert.deepEqual(lastPatch['ops'], [{ op: 'set', path: 'plugins.codex.credential_mode', value: 'cli_login' }]);

    await cdp.evalJs(`(() => {
      for (const t of document.querySelectorAll('imp-toast')) { t.dismiss?.(); t.remove(); }
      window.__dt.patchGate = new Promise((r) => { window.__dtResolvePatch = r; });
      document.querySelector('article[data-provider="codex"] [data-action="set-credential-mode"][data-mode="api_key"]').click();
      window.__dtWt = [...document.querySelectorAll('imp-toast')].find((t) => !t.dismissed);
    })()`);
    assert.equal(await cdp.evalJs<string>(`document.querySelector('article[data-provider="codex"] [data-mode="api_key"]').getAttribute('aria-pressed')`), 'true');
    await cdp.evalJs(`window.__dtResolvePatch({ status: 500, body: { ok: false, error: 'disk full' } })`);
    await waitExpr(`window.__dtWt?.tone === 'danger' && document.querySelector('article[data-provider="codex"] [data-mode="cli_login"]').getAttribute('aria-pressed') === 'true'`, 'mode rollback on 500');
    assert.equal(await cdp.evalJs<boolean>(`Boolean(document.querySelector('article[data-provider="codex"] [data-part="provider-error"]'))`), true);

    // 7. Verify CLI, Verify API key, Verify both (partial pass -> full pass).
    await cdp.evalJs(`document.querySelector('article[data-provider="codex"] [data-action="verify-cli"]').click()`);
    await waitExpr(`document.querySelector('article[data-provider="codex"] [data-part="verify-receipt"][data-target="auth"]')`, 'verify cli');
    await cdp.evalJs(`document.querySelector('article[data-provider="codex"] [data-action="verify-api"]').click()`);
    await waitExpr(`document.querySelector('article[data-provider="codex"] [data-part="verify-receipt"][data-target="secret"]')`, 'verify api');
    await cdp.evalJs(`document.querySelector('article[data-provider="codex"] [data-action="verify-provider"]').click()`);
    await waitExpr(`document.querySelector('article[data-provider="codex"] [data-part="verify-receipt"][data-target="both"][data-status="key_rejected"]')`, 'verify both partial');
    const partial = await cdp.evalJs<{ badges: string[]; editorOpen: boolean }>(`(() => {
      const c = document.querySelector('article[data-provider="codex"]');
      return {
        badges: [...c.querySelectorAll('[data-part="verify-check-badge"]')].map((e) => e.textContent),
        editorOpen: Boolean(c.querySelector('imp-input[data-secret-key="OPENAI_API_KEY"]')),
      };
    })()`);
    assert.deepEqual(partial, { badges: ['CLI: OK', 'OPENAI_API_KEY: Failed'], editorOpen: true });
    await cdp.evalJs(`window.__dt.verifyMode = 'full'; document.querySelector('article[data-provider="codex"] [data-action="verify-provider"]').click();`);
    await waitExpr(`document.querySelector('article[data-provider="codex"] [data-part="verify-receipt"][data-target="both"][data-status="verified"]')`, 'verify both full');
    assert.deepEqual(
      await cdp.evalJs<string[]>(`[...document.querySelectorAll('article[data-provider="codex"] [data-part="verify-check-badge"]')].map((e) => e.textContent)`),
      ['CLI: OK', 'OPENAI_API_KEY: OK'],
    );
    assert.deepEqual(
      await cdp.evalJs<string[]>(`window.__dt.verifyCalls.map((v) => v.body.target)`),
      ['auth', 'secret', 'both', 'both'],
    );

    // 8. Offline disablement (E_OFFLINE_ONE_WAY) while both tracks are configured.
    const offState = await cdp.evalJs<Record<string, unknown>>(`(() => {
      window.__dtOffline.value = true;
      const c = document.querySelector('article[data-provider="codex"]');
      const acp = document.querySelector('article[data-provider="acp"]');
      const dis = (el) => Boolean(el && el.disabled);
      const res = {
        noteCode: c.querySelector('[data-part="offline-note"]')?.dataset.code ?? null,
        signIn: dis(c.querySelector('[data-action="cli-sign-in"]')),
        device: dis(c.querySelector('[data-action="cli-device-login"]')),
        signOut: dis(c.querySelector('[data-action="cli-sign-out"]')),
        del: dis(c.querySelector('[data-action="delete-secret"]')),
        mode: dis(c.querySelector('[data-mode="auto"]')),
        verCli: dis(c.querySelector('[data-action="verify-cli"]')),
        verApi: dis(c.querySelector('[data-action="verify-api"]')),
        verBoth: dis(c.querySelector('[data-action="verify-provider"]')),
        share: dis(acp.querySelector('[data-action="grant-secret"][data-secret-key="OPENAI_API_KEY"]')),
      };
      window.__dtOffline.value = false;
      return { ...res, reEnabled: !document.querySelector('article[data-provider="codex"] [data-action="cli-sign-out"]').disabled };
    })()`);
    assert.deepEqual(offState, {
      noteCode: 'E_OFFLINE_ONE_WAY',
      signIn: true, device: true, signOut: true, del: true, mode: true,
      verCli: true, verApi: true, verBoth: true, share: true, reEnabled: true,
    });

    // 8b. EC4: Card borders (uniform 1px, no 3px stripe), flattened guide nesting, status badge dot,
    //     and disabled segmented-button opaque WCAG AA contrast (>= 4.5:1) across terminal-one-dark & default light/dark.
    const contrastThemes = [
      { theme: 'terminal-one-dark', scheme: 'dark' },
      { theme: 'default', scheme: 'light' },
      { theme: 'default', scheme: 'dark' },
    ];
    for (const ct of contrastThemes) {
      const styleAudit = await cdp.evalJs<{
        borderWidths: string[];
        boxSideBorders: string[];
        secretSideBorders: string[];
        badgeDot: boolean;
        maxBadgeHeight: number;
        leakedHidden: string[];
        primaryPerCard: number[];
        segDisabled: Array<{ mode: string; pressed: string; opacity: string; cr: number }>;
      }>(`(async () => {
        document.documentElement.dataset.theme = ${JSON.stringify(ct.theme)};
        document.documentElement.dataset.scheme = ${JSON.stringify(ct.scheme)};
        window.__dtOffline.value = true;
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const cv = document.createElement('canvas');
        cv.width = 1; cv.height = 1;
        const cx = cv.getContext('2d', { willReadFrequently: true });
        const parseColor = (s) => {
          cx.clearRect(0, 0, 1, 1);
          cx.fillStyle = s;
          cx.fillRect(0, 0, 1, 1);
          const d = cx.getImageData(0, 0, 1, 1).data;
          return [d[0], d[1], d[2], d[3] / 255];
        };
        const toLin = (c) => { const v = c / 255; return v <= 0.04045 ? v / 12.92 : Math.pow((v + 0.055) / 1.055, 2.4); };
        const lum = ([r, g, b]) => 0.2126 * toLin(r) + 0.7152 * toLin(g) + 0.0722 * toLin(b);
        const effBg = (el) => {
          let cur = el;
          while (cur) {
            const bg = parseColor(getComputedStyle(cur).backgroundColor);
            if (bg[3] > 0.95) return bg;
            cur = cur.parentElement;
          }
          return [255, 255, 255, 1];
        };
        const ratio = (fg, bg) => {
          const l1 = lum(fg), l2 = lum(bg);
          return +((Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05)).toFixed(2);
        };
        const sec = document.querySelector('[data-part="provider-onboarding"]');
        const c = document.querySelector('article[data-provider="codex"]');
        const cs = getComputedStyle(c);
        const borderWidths = [cs.borderTopWidth, cs.borderRightWidth, cs.borderBottomWidth, cs.borderLeftWidth];
        const box = c.querySelector('.imp-wb-prov-box');
        const bcs = getComputedStyle(box);
        const boxSideBorders = [bcs.borderLeftWidth, bcs.borderRightWidth];
        const sc = c.querySelector('.imp-wb-prov-secret');
        const scs = getComputedStyle(sc);
        const secretSideBorders = [scs.borderLeftWidth, scs.borderRightWidth];
        const stBadge = c.querySelector('[data-part="provider-status"]');
        const badges = [...sec.querySelectorAll('imp-badge')].filter((b) => b.getBoundingClientRect().height > 0);
        const leakedHidden = [...sec.querySelectorAll('[hidden]:not([hidden="until-found"])')]
          .filter((el) => getComputedStyle(el).display !== 'none')
          .map((el) => el.dataset.part || el.tagName);
        const primaryPerCard = [...sec.querySelectorAll('article[data-provider]')].map(
          (card) => [...card.querySelectorAll('imp-button[variant="primary"]')].filter((b) => b.getBoundingClientRect().height > 0).length,
        );
        const segDisabled = [...c.querySelectorAll('.imp-wb-prov-seg-btn')].map((b) => {
          const s = getComputedStyle(b);
          return {
            mode: b.dataset.mode,
            pressed: b.getAttribute('aria-pressed'),
            opacity: s.opacity,
            cr: ratio(parseColor(s.color), effBg(b)),
          };
        });
        window.__dtOffline.value = false;
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        return {
          borderWidths,
          boxSideBorders,
          secretSideBorders,
          badgeDot: Boolean(stBadge && stBadge.hasAttribute('dot')),
          maxBadgeHeight: Math.max(0, ...badges.map((b) => Math.round(b.getBoundingClientRect().height))),
          leakedHidden,
          primaryPerCard,
          segDisabled,
        };
      })()`);
      assert.deepEqual(styleAudit.borderWidths, ['1px', '1px', '1px', '1px'], `${ct.theme}/${ct.scheme}: uniform 1px card border`);
      assert.deepEqual(styleAudit.boxSideBorders, ['0px', '0px'], `${ct.theme}/${ct.scheme}: flattened guide box`);
      assert.deepEqual(styleAudit.secretSideBorders, ['0px', '0px'], `${ct.theme}/${ct.scheme}: flattened secret box`);
      assert.equal(styleAudit.badgeDot, true, `${ct.theme}/${ct.scheme}: provider status badge dot`);
      assert.ok(styleAudit.maxBadgeHeight <= 24, `${ct.theme}/${ct.scheme}: badge height ${styleAudit.maxBadgeHeight} <= 24`);
      assert.deepEqual(styleAudit.leakedHidden, [], `${ct.theme}/${ct.scheme}: 0 leaked [hidden]`);
      for (const n of styleAudit.primaryPerCard) assert.ok(n <= 1, `${ct.theme}/${ct.scheme}: <= 1 primary CTA per card`);
      for (const sb of styleAudit.segDisabled) {
        assert.equal(sb.opacity, '1', `${ct.theme}/${ct.scheme} seg ${sb.mode}: opaque disabled button`);
        assert.ok(sb.cr >= 4.5, `${ct.theme}/${ct.scheme} seg ${sb.mode} (pressed=${sb.pressed}): contrast ${sb.cr} < 4.5`);
      }
    }

    // 9. EC1: 375/443/767/768/1024c/1024f/1440 x LTR & RTL + 600px split pane:
    //    0px overflow, >= 44x44px coarse hits, 0 overlaps, and coarse decoupled from narrow stacking on 768/1024 touch tablets.
    await cdp.evalJs(`document.querySelector('article[data-provider="codex"] [data-action="update-key"]').click();`);
    for (const vp of [
      { name: 'd1440_default_dark', width: 1440, height: 900, mobile: false, theme: 'default', scheme: 'dark', expectStack: false },
      { name: 't1024f_fine', width: 1024, height: 768, mobile: false, theme: 'default', scheme: 'light', expectStack: false },
      { name: 't1024c_coarse', width: 1024, height: 768, mobile: true, theme: 'default', scheme: 'light', expectStack: false },
      { name: 't768_coarse', width: 768, height: 1024, mobile: true, theme: 'terminal-one-dark', scheme: 'dark', expectStack: false },
      { name: 't767_seam', width: 767, height: 1024, mobile: true, theme: 'terminal-one-dark', scheme: 'dark', expectStack: true },
      { name: 'm443_onedark', width: 443, height: 862, mobile: true, theme: 'terminal-one-dark', scheme: 'dark', expectStack: true },
      { name: 'm375_onedark', width: 375, height: 812, mobile: true, theme: 'terminal-one-dark', scheme: 'dark', expectStack: true },
    ]) {
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: vp.width, height: vp.height, deviceScaleFactor: 1, mobile: vp.mobile });
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: vp.mobile });
      for (const dir of ['ltr', 'rtl'] as const) {
        const res = await cdp.evalJs<{ overflow: string[]; small: string[]; clippedPh: string[]; inpBasis: string; headAlign: string }>(`(async () => {
          document.documentElement.dataset.theme = ${JSON.stringify(vp.theme)};
          document.documentElement.dataset.scheme = ${JSON.stringify(vp.scheme)};
          document.documentElement.dir = ${JSON.stringify(dir)};
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const de = document.documentElement;
          const page = document.querySelector('.imp-wb-settings');
          const sec = document.querySelector('[data-part="provider-onboarding"]');
          const overflow = [];
          for (const [k, el] of [['doc', de], ['page', page], ['sec', sec]]) {
            if (el.scrollWidth > el.clientWidth) overflow.push(k + ':' + el.scrollWidth + '>' + el.clientWidth);
          }
          for (const c of sec.querySelectorAll('article[data-provider]')) {
            if (c.scrollWidth > c.clientWidth) overflow.push(c.dataset.provider + ':' + c.scrollWidth + '>' + c.clientWidth);
          }
          const small = [];
          if (${vp.mobile}) {
            const hitSize = (el) => {
              const r = el.getBoundingClientRect();
              let w = r.width, h = r.height;
              const af = getComputedStyle(el, '::after');
              if (af.content && af.content !== 'none' && af.position === 'absolute') {
                const aw = parseFloat(af.width), ah = parseFloat(af.height);
                if (Number.isFinite(aw)) w = Math.max(w, aw);
                if (Number.isFinite(ah)) h = Math.max(h, ah);
              }
              return [w, h];
            };
            for (const el of sec.querySelectorAll('imp-button, button, a[href], imp-input, imp-switch')) {
              if (el.closest('[hidden]') || (el.tagName === 'BUTTON' && el.closest('imp-button, imp-input, imp-switch'))) continue;
              const r = el.getBoundingClientRect();
              if (r.width === 0 && r.height === 0) continue;
              const [w, h] = hitSize(el);
              if (w < 43.5 || h < 43.5) {
                small.push((el.dataset.action || el.dataset.part || el.tagName) + ':' + Math.round(w) + 'x' + Math.round(h));
              }
            }
          }
          const mcv = document.createElement('canvas').getContext('2d');
          const clippedPh = [];
          for (const hostInp of sec.querySelectorAll('imp-input')) {
            const nativeInp = hostInp.querySelector('input');
            if (!nativeInp || !nativeInp.placeholder) continue;
            const ir = nativeInp.getBoundingClientRect();
            if (ir.width <= 0 || ir.height <= 0) continue;
            const ics = getComputedStyle(nativeInp);
            mcv.font = ics.font || (ics.fontSize + ' ' + ics.fontFamily);
            const phW = mcv.measureText(nativeInp.placeholder).width;
            const availW = ir.width - parseFloat(ics.paddingLeft) - parseFloat(ics.paddingRight);
            if (phW > availW + 1) clippedPh.push(nativeInp.placeholder + ':' + Math.round(phW) + '>' + Math.round(availW));
          }
          const inp = document.querySelector('article[data-provider="codex"] .imp-wb-prov-row > imp-input');
          const head = document.querySelector('article[data-provider="codex"] .imp-wb-prov-head');
          return {
            overflow,
            small,
            clippedPh,
            inpBasis: inp ? getComputedStyle(inp).flexBasis : '',
            headAlign: head ? getComputedStyle(head).alignItems : '',
          };
        })()`);
        assert.deepEqual(res.overflow, [], `overflow at ${vp.name} ${dir}`);
        assert.deepEqual(res.small, [], `hit targets < 44x44px at ${vp.name} ${dir}`);
        assert.deepEqual(res.clippedPh, [], `clipped placeholders at ${vp.name} ${dir}`);
        if (vp.expectStack) {
          assert.equal(res.inpBasis, '100%', `${vp.name}: narrow width stacks input full-width`);
          assert.ok(res.headAlign === 'flex-start' || res.headAlign === 'flow-start', `${vp.name}: narrow width aligns card head start (got ${res.headAlign})`);
        } else {
          assert.notEqual(res.inpBasis, '100%', `${vp.name}: wide/tablet (incl. coarse) must not prematurely stack input`);
          assert.equal(res.headAlign, 'center', `${vp.name}: wide/tablet centers card head`);
        }
        if (SHOT_DIR && dir === 'ltr' && (vp.name === 'd1440_default_dark' || vp.name === 't1024c_coarse' || vp.name === 't768_coarse' || vp.name === 'm443_onedark')) {
          await cdp.evalJs(`(async () => {
            document.querySelectorAll('imp-toast').forEach((t) => t.remove());
            document.querySelector('article[data-provider="codex"]')?.scrollIntoView({ block: 'start' });
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          })()`);
          const shot = await cdp.send('Page.captureScreenshot', { format: 'png' });
          writeFileSync(join(SHOT_DIR, `dual_track_codex_${vp.name}.png`), Buffer.from(String(shot['data']), 'base64'));
        }
      }
    }
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    // EC1: 600px split-pane container at 1440x900 triggers @container (max-inline-size: 40rem).
    const splitProv = await cdp.evalJs<{ inpBasis: string; headAlign: string; secOv: number }>(`(async () => {
      document.documentElement.dir = 'ltr';
      const host = document.getElementById('host');
      const prev = host.style.inlineSize;
      host.style.inlineSize = '600px';
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const sec = document.querySelector('[data-part="provider-onboarding"]');
      const inp = document.querySelector('article[data-provider="codex"] .imp-wb-prov-row > imp-input');
      const head = document.querySelector('article[data-provider="codex"] .imp-wb-prov-head');
      const out = {
        inpBasis: getComputedStyle(inp).flexBasis,
        headAlign: getComputedStyle(head).alignItems,
        secOv: sec.scrollWidth - sec.clientWidth,
      };
      host.style.inlineSize = prev;
      document.querySelector('article[data-provider="codex"] [data-action="cancel-secret"]')?.click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      return out;
    })()`);
    assert.equal(splitProv.inpBasis, '100%', '600px split pane stacks provider input via @container');
    assert.ok(splitProv.headAlign === 'flex-start' || splitProv.headAlign === 'flow-start', `600px split pane aligns provider head start via @container (got ${splitProv.headAlign})`);
    assert.ok(splitProv.secOv <= 0, `600px split pane provider overflow: ${splitProv.secOv}`);

    // 10. Sign out (two-way) leaves stored API key intact; Delete key (one-way) rejects synthetic
    //     clicks, supports Cancel, and leaves CLI sign-in intact.
    await trustedClick('article[data-provider="codex"] [data-action="cli-sign-out"]');
    await confirmGateTrusted('Sign out of codex', 'two-way');
    await waitExpr(`document.querySelector('article[data-provider="codex"] [data-part="cli-track-status"]')?.textContent === 'Not signed in'`, 'signed out of CLI');
    assert.equal(await cdp.evalJs<string>(`document.querySelector('article[data-provider="codex"] [data-part="api-track-status"]').textContent`), 'API key saved');
    assert.equal(await cdp.evalJs<number>('window.__dt.deleteCalls.length'), 0);

    await cdp.evalJs(`window.__dt.nextAuthMode = 'immediate_ok';`);
    await trustedClick('article[data-provider="codex"] [data-action="cli-sign-in"]');
    await waitExpr(`document.querySelector('article[data-provider="codex"] [data-part="provider-status"]')?.textContent === 'CLI + API ready'`, 're-signed in');

    await trustedClick('article[data-provider="codex"] [data-action="delete-secret"][data-secret-key="OPENAI_API_KEY"]');
    await waitExpr(`document.querySelector('imp-confirm-gate[open]')`, 'delete confirm gate');
    await cdp.evalJs(`document.querySelector('imp-confirm-gate[open] [data-part="confirm"]').click()`);
    await new Promise((r) => setTimeout(r, 40));
    assert.equal(await cdp.evalJs<number>('window.__dt.deleteCalls.length'), 0, 'untrusted confirm click must be rejected');
    await trustedClick('imp-confirm-gate[open] [data-part="cancel"]');
    await waitExpr(`!document.querySelector('imp-confirm-gate[open]')`, 'delete gate cancelled');
    await assertNoStuckOverlay('after delete cancel');
    assert.equal(await cdp.evalJs<number>('window.__dt.deleteCalls.length'), 0);

    await trustedClick('article[data-provider="codex"] [data-action="delete-secret"][data-secret-key="OPENAI_API_KEY"]');
    await confirmGateTrusted('Delete OPENAI_API_KEY', 'one-way');
    await waitExpr(`document.querySelector('article[data-provider="codex"] [data-part="api-track-status"]')?.textContent === 'Not configured'`, 'deleted API key');
    assert.equal(await cdp.evalJs<string>(`document.querySelector('article[data-provider="codex"] [data-part="cli-track-status"]').textContent`), 'CLI signed in');
    assert.deepEqual(await cdp.evalJs('window.__dt.deleteCalls'), [
      { plugin: 'codex', url: '/api/plugins/codex/secrets?key=OPENAI_API_KEY' },
    ]);

    // 11. Sign-out / resetRemoteState wipes active challenge and stops polling.
    await cdp.evalJs(`window.__dt.nextAuthMode = 'wipe';`);
    await trustedClick('article[data-provider="codex"] [data-action="cli-device-login"]');
    await waitExpr(`document.querySelector('article[data-provider="codex"] [data-part="auth-user-code"]')?.textContent === 'WIPE-5555'`, 'wipe challenge shown');
    const pollsBefore = await cdp.evalJs<number>(`(() => {
      window.__dtMounted.resetRemoteState();
      return window.__dt.authPollUrls.length;
    })()`);
    assert.equal(
      await cdp.evalJs<boolean>(`!document.querySelector('[data-part="auth-challenge"]') && !document.body.textContent.includes('WIPE-5555') && !window.__dt.cacheSaves.join('\\n').includes('WIPE-5555') && !JSON.stringify(Object.entries(localStorage)).includes('WIPE-5555')`),
      true,
      'resetRemoteState must immediately wipe active challenge',
    );
    await new Promise((r) => setTimeout(r, 1_350));
    assert.equal(await cdp.evalJs<number>('window.__dt.authPollUrls.length'), pollsBefore, 'resetRemoteState must stop auth polling');
    await cdp.evalJs(`window.__dtAc.abort();`);

    assert.deepEqual(await cdp.evalJs<string[]>('window.__cspViolations'), []);
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  });

  it('task-7515: Direct-Store zero-provider fresh install discovers, enables, seals API key & persists claude/codex/gemini/acp across reload', async () => {
    const kp = await globalThis.crypto.subtle.generateKey({ name: 'ECDH', namedCurve: 'P-256' }, true, ['deriveBits']);
    const pubB64 = Buffer.from(new Uint8Array(await globalThis.crypto.subtle.exportKey('raw', kp.publicKey))).toString('base64url');
    const secretVal = 'example-gemini-key-7515-never-echo';
    const enabled: Record<string, boolean> = { acp: false, claude: false, codex: false, gemini: false };
    let geminiKeySaved = false;
    let seq = 10;
    const cmdNodes = new Map<string, Record<string, unknown>>();
    const legacyHits: string[] = [];
    const seenOps: Array<{ op: string; door: string; assignedTo: string | undefined; raw: string }> = [];

    const buildReports = (): Array<Record<string, unknown>> => [
      {
        plugin: 'acp',
        enabled: enabled['acp'],
        default_enabled: false,
        has_setup: true,
        is_harness_provider: true,
        state: 'ready',
        badge: 'Ready',
        summary: 'ACP agent runtime (presets: agy, gemini, opencode, muse)',
        binaries: [
          { name: 'AGY ACP CLI (agy preset)', binary: 'agy', found: true, optional: true, resolved_path: '/usr/local/bin/agy', version: '1.0.0' },
          { name: 'Gemini CLI', binary: 'gemini', found: false, optional: true },
          { name: 'OpenCode CLI', binary: 'opencode', found: false, optional: true },
          { name: 'Muse CLI', binary: 'muse', found: false, optional: true },
        ],
        secrets: [],
        onboarding: {
          docs_url: 'https://docs.example.com/acp',
          freshness: { last_verified: '2026-12-29', stale: false },
          steps: [{ id: 'detect', kind: 'detect', title: 'Detect ACP CLI', body: 'Checks agy, gemini, opencode, and muse on PATH.' }],
        },
      },
      {
        plugin: 'claude',
        enabled: enabled['claude'],
        default_enabled: false,
        has_setup: true,
        is_harness_provider: true,
        state: 'ready',
        badge: 'Ready',
        summary: 'Claude Code CLI signed in',
        credential_mode: 'auto',
        effective_access: 'cli_login',
        binaries: [{ name: 'Claude CLI', binary: 'claude', found: true, resolved_path: '/usr/local/bin/claude', version: '2.1.0' }],
        auth: { label: 'Claude login', authenticated: true, status: 'authenticated', summary: 'Signed in via claude CLI', satisfies_secrets: ['ANTHROPIC_API_KEY'] },
        secrets: [{ key: 'ANTHROPIC_API_KEY', label: 'Anthropic API Key', present: false, required: true, source: 'none', satisfied_by_auth: true }],
        onboarding: {
          docs_url: 'https://docs.example.com/claude',
          freshness: { last_verified: '2026-12-29', stale: false },
          steps: [
            { id: 'detect', kind: 'detect', title: 'Detect Claude CLI', body: 'Uses existing claude login when present.' },
            { id: 'secret', kind: 'secret', title: 'Add API key', body: 'Optional Anthropic API key.', secret_key: 'ANTHROPIC_API_KEY' },
          ],
        },
      },
      {
        plugin: 'codex',
        enabled: enabled['codex'],
        default_enabled: false,
        has_setup: true,
        is_harness_provider: true,
        state: 'needs_auth',
        badge: 'Needs auth',
        summary: 'Sign in with codex login or add OPENAI_API_KEY',
        credential_mode: 'auto',
        effective_access: 'none',
        binaries: [{ name: 'Codex CLI', binary: 'codex', found: true, resolved_path: '/usr/local/bin/codex', version: '0.9.0' }],
        auth: { label: 'Codex login', authenticated: false, status: 'unauthenticated', summary: 'Not signed in', login_cmd: ['codex', 'login'], satisfies_secrets: ['OPENAI_API_KEY'] },
        secrets: [{ key: 'OPENAI_API_KEY', label: 'OpenAI API Key', present: false, required: true, source: 'none' }],
        onboarding: {
          docs_url: 'https://docs.example.com/codex',
          freshness: { last_verified: '2026-12-29', stale: false },
          steps: [
            { id: 'detect', kind: 'detect', title: 'Detect Codex CLI', body: 'Checks codex CLI login.' },
            { id: 'secret', kind: 'secret', title: 'Add API key', body: 'Paste OPENAI_API_KEY.', secret_key: 'OPENAI_API_KEY' },
          ],
        },
      },
      {
        plugin: 'gemini',
        enabled: enabled['gemini'],
        default_enabled: false,
        has_setup: true,
        is_harness_provider: true,
        state: geminiKeySaved ? 'ready' : 'needs_secret',
        badge: geminiKeySaved ? 'Ready' : 'Needs key',
        summary: geminiKeySaved ? 'GEMINI_API_KEY stored in vault' : 'Add GEMINI_API_KEY to connect',
        binaries: [],
        secrets: [{
          key: 'GEMINI_API_KEY',
          label: 'Gemini API Key',
          present: geminiKeySaved,
          required: true,
          source: geminiKeySaved ? 'vault' : 'none',
          ...(geminiKeySaved ? { backend: 'vault', fingerprint: 'sha256:abcd1234' } : {}),
        }],
        onboarding: {
          docs_url: 'https://docs.example.com/gemini',
          freshness: { last_verified: '2026-12-29', stale: false },
          steps: [
            { id: 'detect', kind: 'detect', title: 'Detect key', body: 'Checks secret store.' },
            { id: 'secret', kind: 'secret', title: 'Add API key', body: 'Paste your Gemini API key.', url: 'https://keys.example.com/gemini', url_label: 'Get key', secret_key: 'GEMINI_API_KEY' },
            { id: 'verify', kind: 'verify', title: 'Verify', body: 'Test API access.' },
          ],
        },
      },
    ];

    const sendJson = (res: ServerResponse, status: number, body: unknown, extra: Record<string, string> = {}) => {
      res.writeHead(status, { 'content-type': 'application/json', 'x-imp-store-seq': String(seq), 'x-imp-store-uid': 'uid-cdp-7515', ...extra });
      res.end(JSON.stringify(body));
    };
    const readBody = (req: IncomingMessage): Promise<string> =>
      new Promise((r) => {
        let out = '';
        req.setEncoding('utf8');
        req.on('data', (c: string) => { out += c; });
        req.on('end', () => r(out));
      });

    dsHandler = (req, res, path) => {
      if (path.startsWith('/api/plugins/') || path === '/api/settings') {
        legacyHits.push(path);
        sendJson(res, 404, { error: 'not found' });
        return true;
      }
      if (path === '/stores/default/api/auth/status') {
        sendJson(res, 200, { authenticated: true, principal: 'human:owner', scope: 'owner' });
        return true;
      }
      if (path === '/stores/default/api/v1/read' && req.method === 'POST') {
        void readBody(req).then((raw) => {
          const rd = (JSON.parse(raw) as { read?: Record<string, unknown> }).read ?? {};
          const nodesQ = rd['Nodes'] as { tags?: string[] } | undefined;
          const nodeQ = rd['Node'] as { id?: string } | undefined;
          if (nodesQ?.tags?.includes('plugin_setup')) {
            sendJson(res, 200, {
              result: {
                Nodes: buildReports().map((rep) => ({
                  id: `plugin_setup:${String(rep['plugin'])}`,
                  tags: ['plugin_setup', 'system'],
                  owner: 'agent:lead',
                  body: rep,
                  version: seq,
                  updated_at: Date.now(),
                })),
              },
            });
            return;
          }
          if (nodeQ?.id === 'system:host_seal_key') {
            sendJson(res, 200, {
              result: {
                Node: {
                  id: 'system:host_seal_key',
                  owner: 'agent:lead',
                  tags: ['kind:system', 'kind:host_seal_key', 'visibility:owner_only'],
                  body: {
                    key_id: 'kid-cdp-1',
                    boot_id: 'boot-cdp-1',
                    alg: 'hpke-p256-hkdf-sha256-aes256gcm',
                    public_key_b64: pubB64,
                    expires_at_ms: Date.now() + 600_000,
                  },
                  version: 1,
                  updated_at: Date.now(),
                },
              },
            });
            return;
          }
          if (nodeQ?.id && cmdNodes.has(nodeQ.id)) {
            sendJson(res, 200, { result: { Node: cmdNodes.get(nodeQ.id) } });
            return;
          }
          sendJson(res, 200, { result: nodeQ ? { Node: null } : { Nodes: [] } });
        });
        return true;
      }
      if (path === '/stores/default/api/v1/commit' && req.method === 'POST') {
        void readBody(req).then((raw) => {
          const parsed = JSON.parse(raw) as {
            ops?: Array<{
              PutNode?: { id: string; tags: string[]; body: Record<string, unknown> };
              PutEdge?: { src: string; dst: string; kind?: string };
            }>;
          };
          const ops = parsed.ops ?? [];
          const cmd = ops.find((o) => o.PutNode?.id.startsWith('cmd:'))?.PutNode;
          if (cmd) {
            const op = String(cmd.body['op']);
            const door = String(cmd.body['door']);
            const params = (cmd.body['params'] ?? {}) as Record<string, unknown>;
            const assignedTo = ops.find((o) => o.PutEdge?.src === cmd.id && o.PutEdge?.kind === 'assigned_to')?.PutEdge?.dst;
            seenOps.push({ op, door, assignedTo, raw });
            seq += 1;
            if (assignedTo !== 'agent:lead') {
              // Mirror CommandExecutor skipping unaddressed commands.
              cmdNodes.set(cmd.id, { id: cmd.id, tags: ['agent_command', 'status:queued'], body: cmd.body, version: 1, updated_at: Date.now() });
            } else if (op === 'setup.toggle_plugin') {
              const p = String(params['plugin']);
              enabled[p] = Boolean(params['enabled']);
              const setup = buildReports().find((r) => r['plugin'] === p);
              cmdNodes.set(cmd.id, {
                id: cmd.id,
                tags: ['agent_command', 'status:succeeded'],
                body: { ...cmd.body, result: { ok: true, plugin: p, enabled: enabled[p], hot_reloaded: false, activation: 'saved_for_next_run', setup } },
                version: 2,
                updated_at: Date.now(),
              });
            } else if (op === 'setup.secret_set_sealed') {
              assert.equal(params['alg'], 'hpke-p256-hkdf-sha256-aes256gcm');
              assert.equal(raw.includes(secretVal), false, 'plaintext secret must never hit /api/v1/commit');
              geminiKeySaved = true;
              const setup = buildReports().find((r) => r['plugin'] === 'gemini');
              cmdNodes.set(cmd.id, {
                id: cmd.id,
                tags: ['agent_command', 'status:succeeded'],
                body: { ...cmd.body, result: { ok: true, plugin: 'gemini', key: 'GEMINI_API_KEY', setup } },
                version: 2,
                updated_at: Date.now(),
              });
            } else if (op === 'setup.list') {
              cmdNodes.set(cmd.id, {
                id: cmd.id,
                tags: ['agent_command', 'status:succeeded'],
                body: { ...cmd.body, result: { plugins: buildReports() } },
                version: 2,
                updated_at: Date.now(),
              });
            }
          }
          sendJson(res, 200, { head_seq: seq, nodes: [] });
        });
        return true;
      }
      return false;
    };

    const reloadAndMount = async (initialSection: string) => {
      await cdp.send('Page.reload', { ignoreCache: true });
      const readyDeadline = Date.now() + 10_000;
      while (!(await cdp.evalJs<boolean>('Boolean(window.__ready)').catch(() => false))) {
        assert.ok(Date.now() < readyDeadline, 'timed out waiting for window.__ready after reload');
        await new Promise((r) => setTimeout(r, 25));
      }
      await cdp.evalJs(`(async () => {
        const { signal, createImpClient, createHttpDeviceAuthApi, mountWorkbenchSettings } = window.__mod;
        const { bindDirectStoreConfig } = await import('@plugin/workbench/direct_store.js');
        const client = createImpClient();
        const binding = bindDirectStoreConfig(client, {
          stores: [{ id: 'default', url: location.origin + '/stores/default' }],
          activeStoreId: 'default',
        });
        window.__impDirectStoreConfig = binding.config;
        const emptySnap = {
          file: { path: 'policy:store.settings', exists: false, writable: true, baseHash: 'v0', overrideCount: 0 },
          pendingRestartKeys: [],
          allowRestart: false,
          unmodeledSections: [],
          sections: [],
        };
        const snapSig = signal(emptySnap);
        const querySig = signal('');
        const modSig = signal(false);
        const secSig = signal(${JSON.stringify(initialSection)});
        const ac = new AbortController();
        window.__dsSigs = { snapSig, querySig, modSig, secSig, ac };
        const host = document.getElementById('host');
        host.replaceChildren();
        window.__dsMounted = mountWorkbenchSettings(host, {
          api: {
            ...createHttpDeviceAuthApi(client),
            getSettings: async () => emptySnap,
            getRawSettings: async () => ({ path: 'policy:store.settings', content: '', baseHash: 'v0', exists: false }),
            patchSettings: async () => { throw new Error('unexpected patchSettings'); },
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
        window.__dsWait = (fn, label) => new Promise((r, j) => {
          const t = setTimeout(() => j(new Error('timeout: ' + label)), 8000);
          const tick = () => { const v = fn(); if (v) { clearTimeout(t); r(v); } else setTimeout(tick, 20); };
          tick();
        });
        await window.__dsWait(() => document.querySelectorAll('article[data-provider]').length === 4, '4 provider cards');
      })()`);
    };

    const viewports = [
      { name: '1440x900_light', width: 1440, height: 900, mobile: false, theme: 'warm-paper', scheme: 'light' },
      { name: '1440x900_dark', width: 1440, height: 900, mobile: false, theme: 'terminal-one-dark', scheme: 'dark' },
      { name: '390x844_light', width: 390, height: 844, mobile: true, theme: 'warm-paper', scheme: 'light' },
      { name: '390x844_dark', width: 390, height: 844, mobile: true, theme: 'terminal-one-dark', scheme: 'dark' },
    ];
    const checkAndShoot = async (phase: 'before' | 'after') => {
      for (const vp of viewports) {
        await cdp.send('Emulation.setDeviceMetricsOverride', { width: vp.width, height: vp.height, deviceScaleFactor: 1, mobile: vp.mobile });
        const ov = await cdp.evalJs<{ ok: boolean; details: string }>(`(async () => {
          document.documentElement.dataset.theme = ${JSON.stringify(vp.theme)};
          document.documentElement.dataset.scheme = ${JSON.stringify(vp.scheme)};
          document.documentElement.dir = 'ltr';
          const page = document.querySelector('.imp-wb-settings');
          if (page) page.scrollTop = 0;
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const de = document.documentElement;
          const sec = document.querySelector('[data-part="provider-onboarding"]');
          const cards = [...sec.querySelectorAll('article[data-provider]')];
          const cardOver = cards.filter((c) => c.scrollWidth > c.clientWidth + 1).map((c) => c.dataset.provider + ':' + c.scrollWidth + '>' + c.clientWidth);
          const ok = de.scrollWidth <= de.clientWidth + 1 && page.scrollWidth <= page.clientWidth + 1 && sec.scrollWidth <= sec.clientWidth + 1 && cardOver.length === 0;
          return { ok, details: JSON.stringify({ de: [de.scrollWidth, de.clientWidth], page: [page.scrollWidth, page.clientWidth], sec: [sec.scrollWidth, sec.clientWidth], cardOver }) };
        })()`);
        assert.ok(ov.ok, `horizontal overflow (${phase} ${vp.name}): ${ov.details}`);
        if (SHOT_DIR) {
          const shot = await cdp.send('Page.captureScreenshot', { format: 'png' });
          writeFileSync(join(SHOT_DIR, `ds_providers_${phase}_${vp.name}.png`), Buffer.from(String(shot['data']), 'base64'));
        }
      }
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    };

    try {
      await reloadAndMount('models');
      const initial = await cdp.evalJs<{
        ids: string[];
        badges: string[];
        expanded: string | null;
        packagesCount: number;
        opencodeIds: string[];
        agyIds: string[];
        hasV2Copy: boolean;
      }>(`(async () => {
        const readIds = () => [...document.querySelectorAll('article[data-provider]')].map((c) => c.dataset.provider).sort();
        const ids = readIds();
        const badges = [...document.querySelectorAll('article[data-provider] [data-part="provider-status"]')].map((b) => b.textContent);
        const expanded = document.querySelector('[data-disc-key="cat:providers"]')?.getAttribute('aria-expanded') ?? null;
        window.__dsSigs.secSig.value = 'packages';
        await new Promise((r) => setTimeout(r, 40));
        const packagesCount = readIds().length;
        window.__dsSigs.secSig.value = '';
        window.__dsSigs.querySig.value = 'opencode';
        await new Promise((r) => setTimeout(r, 40));
        const opencodeIds = readIds();
        window.__dsSigs.querySig.value = 'agy';
        await new Promise((r) => setTimeout(r, 40));
        const agyIds = readIds();
        window.__dsSigs.querySig.value = '';
        window.__dsSigs.secSig.value = 'models';
        await window.__dsWait(() => readIds().length === 4, 'restore 4 cards');
        const hasV2Copy = /\\bv2\\s+packages?\\b/i.test(document.body.textContent ?? '');
        return { ids, badges, expanded, packagesCount, opencodeIds, agyIds, hasV2Copy };
      })()`);
      assert.deepEqual(initial.ids, ['acp', 'claude', 'codex', 'gemini']);
      assert.deepEqual(initial.badges, ['Off', 'Off', 'Off', 'Off']);
      assert.equal(initial.expanded, 'true');
      assert.equal(initial.packagesCount, 4);
      assert.deepEqual(initial.opencodeIds, ['acp']);
      assert.deepEqual(initial.agyIds, ['acp']);
      assert.equal(initial.hasV2Copy, false);

      await checkAndShoot('before');

      const afterEnable = await cdp.evalJs<{
        statuses: Record<string, string>;
        activations: Record<string, string>;
        inputType: string;
        geminiAfterSave: string;
        leakedInDom: boolean;
        leakedInStorage: boolean;
      }>(`(async () => {
        const wait = window.__dsWait;
        const card = (id) => document.querySelector('article[data-provider="' + id + '"]');
        for (const id of ['claude', 'codex', 'gemini', 'acp']) {
          card(id).querySelector('imp-switch[data-action="toggle-provider"]').click();
          await wait(() => card(id).querySelector('[data-part="provider-activation"]'), id + ' activation');
        }
        const statuses = {};
        const activations = {};
        for (const id of ['acp', 'claude', 'codex', 'gemini']) {
          statuses[id] = card(id).querySelector('[data-part="provider-status"]')?.textContent ?? '';
          activations[id] = card(id).querySelector('[data-part="provider-activation"]')?.textContent ?? '';
        }
        const gInp = card('gemini').querySelector('imp-input[data-secret="1"]').inputElement;
        const inputType = gInp.type;
        gInp.value = ${JSON.stringify(secretVal)};
        gInp.dispatchEvent(new Event('input', { bubbles: true }));
        card('gemini').querySelector('[data-action="save-secret"]').click();
        await wait(() => card('gemini').querySelector('[data-action="update-key"]'), 'gemini key saved');
        const geminiAfterSave = card('gemini').querySelector('[data-part="provider-status"]')?.textContent ?? '';
        const leakedInDom = (document.body.textContent ?? '').includes(${JSON.stringify(secretVal)});
        const leakedInStorage = JSON.stringify(Object.entries(localStorage)).includes(${JSON.stringify(secretVal)});
        return { statuses, activations, inputType, geminiAfterSave, leakedInDom, leakedInStorage };
      })()`);
      assert.equal(afterEnable.statuses['claude'], 'CLI signed in');
      assert.equal(afterEnable.statuses['gemini'], 'Needs API key');
      assert.notEqual(afterEnable.statuses['codex'], 'Off');
      assert.notEqual(afterEnable.statuses['acp'], 'Off');
      for (const id of ['acp', 'claude', 'codex', 'gemini']) {
        assert.match(afterEnable.activations[id] ?? '', /saved to config\.toml/);
      }
      assert.equal(afterEnable.inputType, 'password');
      assert.equal(afterEnable.geminiAfterSave, 'API key saved');
      assert.equal(afterEnable.leakedInDom, false);
      assert.equal(afterEnable.leakedInStorage, false);

      // Collapse ACP, Claude, and Codex guides and dismiss transient toasts so the AFTER
      // screenshot frames all 4 enabled readiness badges alongside Gemini's expanded
      // activation callout and saved-key row without overlay occlusion.
      await cdp.evalJs(`(() => {
        for (const id of ['acp', 'claude', 'codex']) {
          document.querySelector('article[data-provider="' + id + '"] [data-action="toggle-provider-guide"]')?.click();
        }
        for (const btn of document.querySelectorAll('imp-toast button, .imp-toast-close, [aria-label="Dismiss notification"], [aria-label="Dismiss"]')) {
          btn.click();
        }
      })()`);
      await checkAndShoot('after');

      // Full browser reload: all 4 remain enabled with persisted readiness from Direct-Store.
      await reloadAndMount('models');
      const reloaded = await cdp.evalJs<Record<string, string>>(`(() => {
        const out = {};
        for (const c of document.querySelectorAll('article[data-provider]')) {
          out[c.dataset.provider] = c.querySelector('[data-part="provider-status"]')?.textContent ?? '';
        }
        return out;
      })()`);
      assert.equal(reloaded['claude'], 'CLI signed in');
      assert.equal(reloaded['gemini'], 'API key saved');
      assert.notEqual(reloaded['codex'], 'Off');
      assert.notEqual(reloaded['acp'], 'Off');

      assert.deepEqual(legacyHits, [], 'zero legacy /api/plugins/* or /api/settings requests in Direct-Store mode');
      assert.deepEqual(
        seenOps.map((o) => [o.op, o.door, o.assignedTo]),
        [
          ['setup.toggle_plugin', 'two_way', 'agent:lead'],
          ['setup.toggle_plugin', 'two_way', 'agent:lead'],
          ['setup.toggle_plugin', 'two_way', 'agent:lead'],
          ['setup.toggle_plugin', 'two_way', 'agent:lead'],
          ['setup.secret_set_sealed', 'two_way', 'agent:lead'],
        ],
      );
      assert.ok(seenOps.every((o) => !o.raw.includes(secretVal)));
      await cdp.evalJs(`window.__dsSigs.ac.abort();`);
      assert.deepEqual(await cdp.evalJs<string[]>('window.__cspViolations'), []);
      assert.deepEqual(pageErrors, []);
      assert.deepEqual(consoleErrors, []);
    } finally {
      dsHandler = null;
    }
  });

  it('task-7587: >16 KiB Direct-Store setup.list keeps Providers open on mode switch/refresh/error/disable-last and offers 1-click escape from empty state', async () => {
    const DEFAULT_CAP = 16 * 1024;
    // Matches real OSS v0.0.2580 setup.list (~26.6 KiB across 4 built-in providers) without bloating visible card text.
    const docPad = 'Rotate keys via the provider console and re-verify access. '.repeat(120);
    const enabled: Record<string, boolean> = { acp: false, claude: false, codex: false, gemini: false };
    const modes: Record<string, string> = { acp: 'auto', claude: 'auto', codex: 'auto', gemini: 'auto' };
    let seq = 20;
    let emptyStore = false;
    let failNextMode = false;
    let malformedNextList = false;
    let omitToggleSetup = false;
    const httpErrors: string[] = [];
    const cmdNodes = new Map<string, Record<string, unknown>>();
    const seenCmdMaxBytes: unknown[] = [];

    const buildReports = (): Array<Record<string, unknown>> => {
      if (emptyStore) return [];
      return (['acp', 'claude', 'codex', 'gemini'] as const).map((plugin) => {
        const dual = plugin !== 'gemini';
        const mode = modes[plugin]!;
        return {
          plugin,
          enabled: enabled[plugin],
          default_enabled: false,
          has_setup: true,
          is_harness_provider: true,
          state: dual ? 'needs_auth' : 'needs_secret',
          badge: dual ? 'Sign in' : 'Needs key',
          summary: dual ? `Sign in or add a key for ${plugin}.` : 'Add GEMINI_API_KEY to connect.',
          credential_mode: mode,
          effective_access: 'unconfigured',
          both_configured: false,
          cli_access: dual ? { declared: true, authenticated: false, has_login: true, has_device_login: false, has_logout: false } : { declared: false, authenticated: false },
          api_access: { declared: true, configured: false },
          binaries: dual ? [{ name: `${plugin} CLI`, binary: plugin, state: 'ready' }] : [],
          secrets: [{ key: `${plugin.toUpperCase()}_API_KEY`, label: `${plugin.toUpperCase()} API Key`, present: false, optional: dual }],
          onboarding: {
            docs_url: `https://docs.example.com/${plugin}`,
            update_instructions: docPad,
            freshness: { status: 'fresh', last_verified: '2026-12-29', stale: false, max_age_days: 90 },
            auto_detected: { already_authenticated: false, binaries_ready: true },
            steps: [
              { id: 'verify', kind: 'verify', title: 'Verify', body: 'Check provider readiness.', status: 'pending' },
            ],
          },
        };
      });
    };
    assert.ok(Buffer.byteLength(JSON.stringify({ plugins: buildReports() })) > 26_000);

    const projectNode = (node: Record<string, unknown>, cap: number): { node: Record<string, unknown>; truncated: boolean } => {
      const bytes = Buffer.byteLength(JSON.stringify(node['body'] ?? {}));
      if (bytes > cap) {
        return { node: { ...node, body: { body_truncated: true, body_bytes: bytes } }, truncated: true };
      }
      return { node, truncated: false };
    };
    const sendJson = (res: ServerResponse, status: number, body: unknown, path = '') => {
      if (status >= 400) httpErrors.push(`${status} ${path}`);
      res.writeHead(status, { 'content-type': 'application/json', 'x-imp-store-seq': String(seq), 'x-imp-store-uid': 'uid-cdp-7587' });
      res.end(JSON.stringify(body));
    };
    const readBody = (req: IncomingMessage): Promise<string> =>
      new Promise((r) => {
        let out = '';
        req.setEncoding('utf8');
        req.on('data', (c: string) => { out += c; });
        req.on('end', () => r(out));
      });

    dsHandler = (req, res, path) => {
      if (path === '/stores/default/api/auth/status') {
        sendJson(res, 200, { authenticated: true, principal: 'human:owner', scope: 'owner' }, path);
        return true;
      }
      if (path === '/stores/default/api/v1/read' && req.method === 'POST') {
        void readBody(req).then((raw) => {
          const parsed = JSON.parse(raw) as { read?: Record<string, unknown>; max_body_bytes?: unknown };
          const cap = typeof parsed.max_body_bytes === 'number' ? parsed.max_body_bytes : DEFAULT_CAP;
          const rd = parsed.read ?? {};
          const nodesQ = rd['Nodes'] as { tags?: string[] } | undefined;
          const nodeQ = rd['Node'] as { id?: string } | undefined;
          if (nodesQ?.tags?.includes('plugin_setup')) {
            let anyTrunc = false;
            const nodes = buildReports().map((rep) => {
              const p = projectNode({
                id: `plugin_setup:${String(rep['plugin'])}`,
                tags: ['plugin_setup', 'system'],
                owner: 'agent:lead',
                body: rep,
                version: seq,
                updated_at: Date.now(),
              }, cap);
              if (p.truncated) anyTrunc = true;
              return p.node;
            });
            sendJson(res, 200, { result: { Nodes: nodes }, ...(anyTrunc ? { body_truncated: true } : {}) }, path);
            return;
          }
          if (nodeQ?.id && cmdNodes.has(nodeQ.id)) {
            seenCmdMaxBytes.push(parsed.max_body_bytes);
            const p = projectNode(cmdNodes.get(nodeQ.id)!, cap);
            sendJson(res, 200, { result: { Node: p.node }, ...(p.truncated ? { body_truncated: true } : {}) }, path);
            return;
          }
          sendJson(res, 200, { result: nodeQ ? { Node: null } : { Nodes: [] } }, path);
        });
        return true;
      }
      if (path === '/stores/default/api/v1/commit' && req.method === 'POST') {
        void readBody(req).then((raw) => {
          const parsed = JSON.parse(raw) as { ops?: Array<{ PutNode?: { id: string; body: Record<string, unknown> } }> };
          const cmd = (parsed.ops ?? []).find((o) => o.PutNode?.id.startsWith('cmd:'))?.PutNode;
          if (cmd) {
            const op = String(cmd.body['op']);
            const params = (cmd.body['params'] ?? {}) as Record<string, unknown>;
            seq += 1;
            if (op === 'setup.toggle_plugin') {
              const p = String(params['plugin']);
              enabled[p] = Boolean(params['enabled']);
              const setup = omitToggleSetup ? undefined : buildReports().find((r) => r['plugin'] === p);
              cmdNodes.set(cmd.id, {
                id: cmd.id,
                tags: ['agent_command', 'status:succeeded'],
                body: { ...cmd.body, result: { ok: true, plugin: p, enabled: enabled[p], hot_reloaded: false, activation: 'saved_for_next_run', ...(setup ? { setup } : {}) } },
                version: 2,
                updated_at: Date.now(),
              });
            } else if (op === 'plugin.group.config') {
              const g = String(params['group']);
              const cfg = (params['config'] ?? {}) as Record<string, unknown>;
              if (failNextMode) {
                failNextMode = false;
                cmdNodes.set(cmd.id, {
                  id: cmd.id,
                  tags: ['agent_command', 'status:failed'],
                  body: { ...cmd.body, error: { code: 'E_INVALID_COMMAND', message: 'invalid config for group: rejected by schema' } },
                  version: 2,
                  updated_at: Date.now(),
                });
              } else {
                modes[g] = String(cfg['credential_mode'] ?? 'auto');
                cmdNodes.set(cmd.id, {
                  id: cmd.id,
                  tags: ['agent_command', 'status:succeeded'],
                  body: { ...cmd.body, result: { ok: true, group: g, scope: 'agent', config: { credential_mode: modes[g] } } },
                  version: 2,
                  updated_at: Date.now(),
                });
              }
            } else if (op === 'setup.list') {
              const result = malformedNextList ? { ok: true } : { plugins: buildReports() };
              malformedNextList = false;
              cmdNodes.set(cmd.id, {
                id: cmd.id,
                tags: ['agent_command', 'status:succeeded'],
                body: { ...cmd.body, result },
                version: 2,
                updated_at: Date.now(),
              });
            }
          }
          sendJson(res, 200, { head_seq: seq, nodes: [] }, path);
        });
        return true;
      }
      return false;
    };

    const reloadAndMount = async (initialSection: string) => {
      await cdp.send('Page.reload', { ignoreCache: true });
      const readyDeadline = Date.now() + 10_000;
      while (!(await cdp.evalJs<boolean>('Boolean(window.__ready)').catch(() => false))) {
        assert.ok(Date.now() < readyDeadline, 'timed out waiting for window.__ready after reload');
        await new Promise((r) => setTimeout(r, 25));
      }
      await cdp.evalJs(`(async () => {
        const { signal, createImpClient, createHttpDeviceAuthApi, mountWorkbenchSettings } = window.__mod;
        const { bindDirectStoreConfig } = await import('@plugin/workbench/direct_store.js');
        const client = createImpClient();
        const binding = bindDirectStoreConfig(client, {
          stores: [{ id: 'default', url: location.origin + '/stores/default' }],
          activeStoreId: 'default',
        });
        window.__impDirectStoreConfig = binding.config;
        const emptySnap = {
          file: { path: 'policy:store.settings', exists: false, writable: true, baseHash: 'v0', overrideCount: 0 },
          pendingRestartKeys: [],
          allowRestart: false,
          unmodeledSections: [],
          sections: [],
        };
        const snapSig = signal(emptySnap);
        const querySig = signal('');
        const modSig = signal(false);
        const secSig = signal(${JSON.stringify(initialSection)});
        const ac = new AbortController();
        const cacheSaves = [];
        let cached = null;
        window.__p7587 = {
          snapSig, querySig, modSig, secSig, ac, cacheSaves,
          wait: (fn, label) => new Promise((r, j) => {
            const t = setTimeout(() => j(new Error('timeout: ' + label)), 8000);
            const tick = () => { const v = fn(); if (v) { clearTimeout(t); r(v); } else setTimeout(tick, 20); };
            tick();
          }),
        };
        const host = document.getElementById('host');
        host.replaceChildren();
        mountWorkbenchSettings(host, {
          api: {
            ...createHttpDeviceAuthApi(client),
            getSettings: async () => emptySnap,
            getRawSettings: async () => ({ path: 'policy:store.settings', content: '', baseHash: 'v0', exists: false }),
            patchSettings: async () => { throw new Error('unexpected patchSettings'); },
            requestRestart: async () => true,
          },
          providerCache: {
            peek: () => cached,
            save: (v) => { cached = v; cacheSaves.push(v.plugins.length); },
            clear: () => { cached = null; },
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
      })()`);
    };

    const viewports = [
      { name: '1440x900_light', width: 1440, height: 900, mobile: false, theme: 'warm-paper', scheme: 'light' },
      { name: '1440x900_dark', width: 1440, height: 900, mobile: false, theme: 'terminal-one-dark', scheme: 'dark' },
      { name: '390x844_light', width: 390, height: 844, mobile: true, theme: 'warm-paper', scheme: 'light' },
      { name: '390x844_dark', width: 390, height: 844, mobile: true, theme: 'terminal-one-dark', scheme: 'dark' },
    ];
    const checkOverflowAndShoot = async (tag: string) => {
      for (const vp of viewports) {
        await cdp.send('Emulation.setDeviceMetricsOverride', { width: vp.width, height: vp.height, deviceScaleFactor: 1, mobile: vp.mobile });
        const ov = await cdp.evalJs<{ ok: boolean; details: string }>(`(async () => {
          document.documentElement.dataset.theme = ${JSON.stringify(vp.theme)};
          document.documentElement.dataset.scheme = ${JSON.stringify(vp.scheme)};
          const page = document.querySelector('.imp-wb-settings');
          if (page) page.scrollTop = 0;
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const de = document.documentElement;
          const sec = document.querySelector('[data-part="provider-onboarding"]');
          const ok = de.scrollWidth <= de.clientWidth + 1 && page.scrollWidth <= page.clientWidth + 1 && sec.scrollWidth <= sec.clientWidth + 1;
          return { ok, details: JSON.stringify({ de: [de.scrollWidth, de.clientWidth], page: [page.scrollWidth, page.clientWidth], sec: [sec.scrollWidth, sec.clientWidth] }) };
        })()`);
        assert.ok(ov.ok, `horizontal overflow (${tag} ${vp.name}): ${ov.details}`);
        if (SHOT_DIR) {
          const shot = await cdp.send('Page.captureScreenshot', { format: 'png' });
          writeFileSync(join(SHOT_DIR, `p7587_${tag}_${vp.name}.png`), Buffer.from(String(shot['data']), 'base64'));
        }
      }
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    };

    try {
      // 1. Enable ACP, switch credential mode (triggers >26 KiB setup.list), and click Refresh.
      await reloadAndMount('providers');
      const afterMode = await cdp.evalJs<{
        listHidden: boolean;
        stateHidden: boolean;
        cliPressed: string | null;
        cardCount: number;
        cacheSaves: number[];
      }>(`(async () => {
        const { wait, cacheSaves } = window.__p7587;
        await wait(() => document.querySelectorAll('article[data-provider]').length === 4, '4 initial cards');
        const acp = () => document.querySelector('article[data-provider="acp"]');
        acp().querySelector('imp-switch[data-action="toggle-provider"]').click();
        await wait(() => acp().querySelector('[data-action="set-credential-mode"][data-mode="cli_login"]'), 'acp mode bar');
        acp().querySelector('[data-action="set-credential-mode"][data-mode="cli_login"]').click();
        await wait(() => {
          const b = acp().querySelector('[data-action="set-credential-mode"][data-mode="cli_login"]');
          const sc = document.querySelector('[data-part="providers-state"]');
          return (sc && !sc.hidden) || (b && !b.disabled && b.getAttribute('aria-pressed') === 'true');
        }, 'mode switch settled');
        const refBtn = document.querySelector('[data-action="refresh-providers"]');
        refBtn.click();
        await wait(() => !refBtn.disabled, 'refresh settled');
        await new Promise((r) => setTimeout(r, 60));
        return {
          listHidden: document.querySelector('[data-part="providers-list"]').hidden,
          stateHidden: document.querySelector('[data-part="providers-state"]').hidden,
          cliPressed: acp().querySelector('[data-action="set-credential-mode"][data-mode="cli_login"]')?.getAttribute('aria-pressed') ?? null,
          cardCount: document.querySelectorAll('article[data-provider]').length,
          cacheSaves: [...cacheSaves],
        };
      })()`);
      assert.equal(afterMode.stateHidden, true, 'must not show No provider packages found after >16 KiB setup.list');
      assert.equal(afterMode.listHidden, false, 'provider list must stay visible after mode switch + Refresh');
      assert.equal(afterMode.cliPressed, 'true');
      assert.equal(afterMode.cardCount, 4);
      assert.ok(afterMode.cacheSaves.every((n) => n === 4), `cache must never be wiped to []: ${JSON.stringify(afterMode.cacheSaves)}`);
      assert.ok(seenCmdMaxBytes.length > 0 && seenCmdMaxBytes.every((m) => typeof m === 'number' && m >= 1_048_576));

      await checkOverflowAndShoot('mode_switched');

      // 2. Failed credential-mode mutation shows inline error, reverts selection, keeps all 4 cards visible.
      failNextMode = true;
      const afterFail = await cdp.evalJs<{ err: string; listHidden: boolean; stateHidden: boolean; cliPressed: string | null }>(`(async () => {
        const { wait } = window.__p7587;
        const acp = () => document.querySelector('article[data-provider="acp"]');
        acp().querySelector('[data-action="set-credential-mode"][data-mode="api_key"]').click();
        const errEl = await wait(() => acp().querySelector('[data-part="provider-error"]'), 'inline provider error');
        return {
          err: errEl.textContent?.trim() ?? '',
          listHidden: document.querySelector('[data-part="providers-list"]').hidden,
          stateHidden: document.querySelector('[data-part="providers-state"]').hidden,
          cliPressed: acp().querySelector('[data-action="set-credential-mode"][data-mode="cli_login"]')?.getAttribute('aria-pressed') ?? null,
        };
      })()`);
      assert.match(afterFail.err, /rejected by schema/);
      assert.equal(afterFail.listHidden, false);
      assert.equal(afterFail.stateHidden, true);
      assert.equal(afterFail.cliPressed, 'true');

      // 3. Malformed setup.list refresh keeps LKG cards + cache and shows warm inline error with working Retry.
      malformedNextList = true;
      const afterMalformed = await cdp.evalJs<{ banner: string; listHidden: boolean; stateHidden: boolean; cleared: boolean; cacheSaves: number[] }>(`(async () => {
        const { wait, cacheSaves } = window.__p7587;
        document.querySelector('[data-action="refresh-providers"]').click();
        const co = await wait(() => {
          const el = document.querySelector('[data-part="providers-refresh-error"]');
          return el && !el.hidden ? el : null;
        }, 'warm inline refresh error');
        const banner = co.textContent?.trim() ?? '';
        const listHidden = document.querySelector('[data-part="providers-list"]').hidden;
        const stateHidden = document.querySelector('[data-part="providers-state"]').hidden;
        co.querySelector('[data-action="retry-providers-inline"]').click();
        await wait(() => document.querySelector('[data-part="providers-refresh-error"]').hidden, 'inline error cleared');
        return { banner, listHidden, stateHidden, cleared: true, cacheSaves: [...cacheSaves] };
      })()`);
      assert.match(afterMalformed.banner, /Invalid provider setup response/);
      assert.equal(afterMalformed.listHidden, false);
      assert.equal(afterMalformed.stateHidden, true);
      assert.equal(afterMalformed.cleared, true);
      assert.ok(afterMalformed.cacheSaves.every((n) => n === 4));

      // 4. Disable the only enabled provider (forcing post-toggle setup.list refresh) -> stays open & usable.
      omitToggleSetup = true;
      const afterDisable = await cdp.evalJs<{ listHidden: boolean; stateHidden: boolean; enabledStates: string[]; expanded: string | null }>(`(async () => {
        const { wait } = window.__p7587;
        const acp = () => document.querySelector('article[data-provider="acp"]');
        acp().querySelector('imp-switch[data-action="toggle-provider"]').click();
        await wait(() => acp().dataset.enabled === 'false' && !acp().querySelector('imp-switch[data-action="toggle-provider"]').disabled, 'acp disabled');
        return {
          listHidden: document.querySelector('[data-part="providers-list"]').hidden,
          stateHidden: document.querySelector('[data-part="providers-state"]').hidden,
          enabledStates: [...document.querySelectorAll('article[data-provider]')].map((c) => c.dataset.enabled),
          expanded: document.querySelector('[data-disc-key="cat:providers"]')?.getAttribute('aria-expanded') ?? null,
        };
      })()`);
      omitToggleSetup = false;
      assert.equal(afterDisable.listHidden, false);
      assert.equal(afterDisable.stateHidden, true);
      assert.deepEqual(afterDisable.enabledStates, ['false', 'false', 'false', 'false']);
      assert.equal(afterDisable.expanded, 'true');

      // 5. Reload with 0 enabled providers -> re-enable gemini in 1 click without restarting.
      await reloadAndMount('providers');
      const afterReloadReenable = await cdp.evalJs<{ geminiEnabled: string; listHidden: boolean }>(`(async () => {
        const { wait } = window.__p7587;
        await wait(() => document.querySelectorAll('article[data-provider]').length === 4, '4 cards after 0-enabled reload');
        const gem = () => document.querySelector('article[data-provider="gemini"]');
        gem().querySelector('imp-switch[data-action="toggle-provider"]').click();
        await wait(() => gem().dataset.enabled === 'true', 'gemini re-enabled');
        return { geminiEnabled: gem().dataset.enabled, listHidden: document.querySelector('[data-part="providers-list"]').hidden };
      })()`);
      assert.equal(afterReloadReenable.geminiEnabled, 'true');
      assert.equal(afterReloadReenable.listHidden, false);

      // 6. True zero-provider state ('No provider packages found') always offers 1-click Reload + Back to Settings.
      emptyStore = true;
      enabled['gemini'] = false;
      await reloadAndMount('providers');
      const emptyInfo = await cdp.evalJs<{
        title: string;
        retryVisible: boolean;
        retryLabel: string;
        escapeVisible: boolean;
        escapeLabel: string;
        obReloadVisible: boolean;
        sectionAfterBack: string;
        escapeHiddenUnscoped: boolean;
        filterLabel: string;
        queryAfterClear: string;
      }>(`(async () => {
        const { wait, secSig, querySig } = window.__p7587;
        const sc = await wait(() => {
          const el = document.querySelector('[data-part="providers-state"]');
          return el && !el.hidden ? el : null;
        }, 'empty state card');
        const isVis = (el) => Boolean(el && !el.hidden && el.getBoundingClientRect().width > 0);
        const retry = sc.querySelector('[data-action="retry-providers"]');
        const esc = sc.querySelector('[data-action="providers-open-settings"]');
        const info = {
          title: sc.title,
          retryVisible: isVis(retry),
          retryLabel: retry?.textContent?.trim() ?? '',
          escapeVisible: isVis(esc),
          escapeLabel: esc?.textContent?.trim() ?? '',
        };
        // Check Setup guide empty state also has Reload providers + Dismiss.
        document.querySelector('[data-action="open-onboarding"]').click();
        const obReload = await wait(() => document.querySelector('[data-action="onboarding-reload-providers"]'), 'onboarding reload btn');
        const obReloadVisible = isVis(obReload);
        document.querySelector('[data-action="onboarding-dismiss"]').click();
        await new Promise((r) => setTimeout(r, 40));
        // Back to Settings clears scoped section; expanding Providers unscoped keeps Reload and hides Back.
        esc.click();
        await new Promise((r) => setTimeout(r, 40));
        const sectionAfterBack = secSig.peek();
        const discBtn = document.querySelector('[data-disc-key="cat:providers"]');
        if (discBtn && discBtn.getAttribute('aria-expanded') !== 'true') {
          discBtn.click();
          await new Promise((r) => setTimeout(r, 40));
        }
        const escapeHiddenUnscoped = esc.hidden && isVis(retry);
        // Filtered scoped state shows Clear filters and clears query + section.
        secSig.value = 'providers';
        querySig.value = 'zzz';
        await new Promise((r) => setTimeout(r, 40));
        const filterLabel = esc.textContent?.trim() ?? '';
        esc.click();
        await new Promise((r) => setTimeout(r, 40));
        const queryAfterClear = querySig.peek();
        secSig.value = 'providers';
        await wait(() => !sc.hidden && isVis(retry) && isVis(esc), 'empty state restored for screenshot');
        return { ...info, obReloadVisible, sectionAfterBack, escapeHiddenUnscoped, filterLabel, queryAfterClear };
      })()`);
      assert.equal(emptyInfo.title, 'No provider packages found');
      assert.equal(emptyInfo.retryVisible, true);
      assert.equal(emptyInfo.retryLabel, 'Reload providers');
      assert.equal(emptyInfo.escapeVisible, true);
      assert.equal(emptyInfo.escapeLabel, 'Back to Settings');
      assert.equal(emptyInfo.obReloadVisible, true);
      assert.equal(emptyInfo.sectionAfterBack, '');
      assert.equal(emptyInfo.escapeHiddenUnscoped, true);
      assert.equal(emptyInfo.filterLabel, 'Clear filters');
      assert.equal(emptyInfo.queryAfterClear, '');

      await checkOverflowAndShoot('empty_escape');

      // 7. Restore providers in store -> 1-click Reload providers brings back all 4 cards & lets user enable one.
      emptyStore = false;
      const recovered = await cdp.evalJs<{ count: number; stateHidden: boolean; acpEnabled: string }>(`(async () => {
        const { wait } = window.__p7587;
        document.querySelector('[data-part="providers-state"] [data-action="retry-providers"]').click();
        await wait(() => !document.querySelector('[data-part="providers-list"]').hidden && document.querySelectorAll('article[data-provider]').length === 4, 'recovered 4 cards');
        const acp = () => document.querySelector('article[data-provider="acp"]');
        acp().querySelector('imp-switch[data-action="toggle-provider"]').click();
        await wait(() => acp().dataset.enabled === 'true', 'acp re-enabled after recovery');
        return {
          count: document.querySelectorAll('article[data-provider]').length,
          stateHidden: document.querySelector('[data-part="providers-state"]').hidden,
          acpEnabled: acp().dataset.enabled,
        };
      })()`);
      assert.equal(recovered.count, 4);
      assert.equal(recovered.stateHidden, true);
      assert.equal(recovered.acpEnabled, 'true');

      // 8. Embedded mount (no container, e.g. Cloud Launcher) renders working 'Open Provider Settings' button.
      const embedded = await cdp.evalJs<{ label: string; clicked: number }>(`(async () => {
        const { mountProviderOnboarding } = await import('@plugin/workbench/provider_onboarding.js');
        const sec = document.createElement('section');
        document.body.append(sec);
        const ac = new AbortController();
        let clicked = 0;
        mountProviderOnboarding(sec, {
          api: {
            listSetup: async () => ({ plugins: [] }),
            putSecret: async () => ({ ok: true }),
            verifySetup: async () => ({ ok: true, plugin: 'x', status: 'verified', latency_ms: 1, message: 'ok' }),
            togglePlugin: async () => undefined,
          },
          getFilter: () => ({ query: '', modifiedOnly: false, section: 'providers' }),
          isOffline: () => false,
          setEnabled: async () => true,
          onOpenSettings: () => { clicked += 1; },
          signal: ac.signal,
        });
        const btn = await window.__p7587.wait(() => {
          const el = sec.querySelector('[data-action="providers-open-settings"]');
          return el && !el.hidden ? el : null;
        }, 'embedded open settings btn');
        const label = btn.textContent?.trim() ?? '';
        btn.click();
        ac.abort();
        sec.remove();
        return { label, clicked };
      })()`);
      assert.equal(embedded.label, 'Open Provider Settings');
      assert.equal(embedded.clicked, 1);

      await cdp.evalJs(`window.__p7587.ac.abort();`);
      assert.deepEqual(httpErrors, []);
      assert.deepEqual(await cdp.evalJs<string[]>('window.__cspViolations'), []);
      assert.deepEqual(pageErrors, []);
      assert.deepEqual(consoleErrors, []);
    } finally {
      dsHandler = null;
    }
  });

  it('task-7591: renders 7 independent Model Providers (incl. AGY & Generic ACP) and auto-exposes models to Add agent modal live', async () => {
    const DEFAULT_CAP = 16 * 1024;
    const docPad = 'Rotate keys via the provider console and re-verify access. '.repeat(80);
    interface ModelItem { id: string; label: string; source: 'builtin' | 'custom' | 'discovered'; is_default?: boolean; }
    const order = ['claude', 'codex', 'gemini', 'agy', 'opencode', 'muse', 'acp'] as const;
    type Pid = (typeof order)[number];
    const enabled: Record<Pid, boolean> = {
      claude: false, codex: false, gemini: false, agy: false, opencode: false, muse: false, acp: false,
    };
    const modes: Record<Pid, string> = {
      claude: 'auto', codex: 'auto', gemini: 'auto', agy: 'auto', opencode: 'auto', muse: 'auto', acp: 'auto',
    };
    const acpCmd: { command?: string; args?: string[]; child_env?: Record<string, string> } = {};
    let lastAcpPatch: Record<string, unknown> | null = null;
    const modelsByProv: Record<Pid, ModelItem[]> = {
      claude: [
        { id: 'claude/sonnet', label: 'Claude Sonnet', source: 'builtin', is_default: true },
        { id: 'claude/opus', label: 'Claude Opus', source: 'builtin' },
      ],
      codex: [{ id: 'codex/gpt-5.4', label: 'GPT-5.4', source: 'builtin', is_default: true }],
      gemini: [
        { id: 'gemini/gemini-2.5-flash', label: 'Gemini 2.5 Flash', source: 'builtin', is_default: true },
        { id: 'gemini/gemini-2.5-pro', label: 'Gemini 2.5 Pro', source: 'builtin' },
      ],
      agy: [
        { id: 'agy/default', label: 'AGY Default', source: 'builtin', is_default: true },
        { id: 'agy/gemini-2.5-pro', label: 'Gemini 2.5 Pro', source: 'builtin' },
      ],
      opencode: [{ id: 'opencode/default', label: 'OpenCode Default', source: 'builtin', is_default: true }],
      muse: [{ id: 'muse/muse-spark-1.2', label: 'Muse Spark 1.2', source: 'builtin', is_default: true }],
      acp: [{ id: 'acp/default', label: 'Generic ACP Default', source: 'builtin', is_default: true }],
    };
    const meta: Record<Pid, { display: string; sort: number; transport?: string; backing?: string; secrets: string[]; cliReady: boolean; apiReady: boolean; binReady: boolean }> = {
      claude: { display: 'Claude', sort: 10, secrets: ['ANTHROPIC_API_KEY'], cliReady: true, apiReady: false, binReady: true },
      codex: { display: 'Codex', sort: 20, secrets: ['OPENAI_API_KEY'], cliReady: false, apiReady: false, binReady: true },
      gemini: { display: 'Gemini', sort: 30, secrets: ['GEMINI_API_KEY'], cliReady: false, apiReady: true, binReady: true },
      agy: { display: 'AGY', sort: 40, transport: 'acp', backing: 'acp', secrets: ['GEMINI_API_KEY'], cliReady: true, apiReady: false, binReady: true },
      opencode: { display: 'OpenCode', sort: 50, transport: 'acp', backing: 'acp', secrets: ['ANTHROPIC_API_KEY', 'OPENAI_API_KEY', 'GEMINI_API_KEY'], cliReady: false, apiReady: false, binReady: false },
      muse: { display: 'Muse', sort: 60, transport: 'acp', backing: 'acp', secrets: ['META_API_KEY'], cliReady: false, apiReady: false, binReady: true },
      acp: { display: 'Generic ACP', sort: 70, transport: 'acp', secrets: ['GEMINI_API_KEY', 'ANTHROPIC_API_KEY'], cliReady: false, apiReady: false, binReady: false },
    };

    let seq = 40;
    const httpErrors: string[] = [];
    const cmdNodes = new Map<string, Record<string, unknown>>();
    const buildReports = (): Array<Record<string, unknown>> =>
      // Intentionally return in reverse order to prove UI sorts by sort_order.
      [...order].reverse().map((p) => {
        const m = meta[p];
        const isAcp = p === 'acp';
        const isGem = p === 'gemini';
        const ready = isAcp ? Boolean(acpCmd.command) : (m.cliReady || m.apiReady);
        const state = ready ? 'ready' : (!m.binReady ? 'needs_binary' : (isGem ? 'needs_secret' : 'needs_auth'));
        const badge = ready ? 'Ready' : (isAcp ? 'Needs command' : (!m.binReady ? 'Install CLI' : 'Sign in'));
        const en = enabled[p];
        return {
          plugin: p,
          display_name: m.display,
          sort_order: m.sort,
          ...(m.transport ? { transport: m.transport } : {}),
          ...(m.backing ? { backing_plugin: m.backing } : {}),
          enabled: en,
          default_enabled: false,
          has_setup: true,
          is_harness_provider: true,
          state,
          badge,
          summary: isAcp
            ? (acpCmd.command ? `Custom ACP command ${acpCmd.command} ready.` : 'Set a custom ACP v1 stdio command.')
            : (ready ? `${m.display} is ready.` : `Configure ${m.display} to expose models.`),
          credential_mode: modes[p],
          effective_access: m.cliReady ? 'cli_login' : (m.apiReady ? 'api_key' : 'unconfigured'),
          both_configured: false,
          cli_access: (!isGem && !isAcp)
            ? { declared: true, authenticated: m.cliReady, has_login: true, has_device_login: false, has_logout: false }
            : { declared: false, authenticated: false },
          api_access: { declared: true, configured: m.apiReady, has_stored_key: m.apiReady },
          binaries: isAcp
            ? (acpCmd.command ? [{ name: 'Custom ACP command', binary: acpCmd.command, state: 'ready' }] : [])
            : (isGem ? [] : [{ name: `${m.display} CLI`, binary: p, state: m.binReady ? 'ready' : 'missing' }]),
          secrets: m.secrets.map((k) => {
            const lbl = k === 'GEMINI_API_KEY' ? 'Gemini API Key'
              : k === 'ANTHROPIC_API_KEY' ? 'Anthropic API Key'
              : k === 'OPENAI_API_KEY' ? 'OpenAI API Key'
              : 'Meta API Key';
            return { key: k, label: lbl, present: m.apiReady, optional: !isGem, ...(m.apiReady ? { backend: 'vault' } : {}) };
          }),
          ...(isAcp ? { custom_command: { ...acpCmd } } : {}),
          models: modelsByProv[p].map((x) => ({ ...x })),
          models_exposed: en && ready,
          onboarding: {
            docs_url: `https://docs.example.com/${p}`,
            update_instructions: docPad,
            freshness: { status: 'fresh', last_verified: '2026-12-29', stale: false, max_age_days: 90 },
            auto_detected: { already_authenticated: m.cliReady || m.apiReady, binaries_ready: isAcp ? Boolean(acpCmd.command) : m.binReady },
            steps: [
              ...(isAcp ? [{ id: 'acp_command', kind: 'install', title: 'Configure ACP command', body: 'Set command.', status: acpCmd.command ? 'complete' : 'action_required' }] : []),
              { id: 'verify', kind: 'verify', title: 'Verify', body: 'Check provider readiness.', status: ready ? 'complete' : 'pending' },
            ],
          },
        };
      });
    assert.ok(Buffer.byteLength(JSON.stringify({ plugins: buildReports() })) > 30_000);

    const projectNode = (node: Record<string, unknown>, cap: number) => {
      const bytes = Buffer.byteLength(JSON.stringify(node['body'] ?? {}));
      return bytes > cap
        ? { node: { ...node, body: { body_truncated: true, body_bytes: bytes } }, truncated: true }
        : { node, truncated: false };
    };
    const sendJson = (res: ServerResponse, status: number, body: unknown, path = '') => {
      if (status >= 400) httpErrors.push(`${status} ${path}`);
      res.writeHead(status, { 'content-type': 'application/json', 'x-imp-store-seq': String(seq), 'x-imp-store-uid': 'uid-cdp-7591' });
      res.end(JSON.stringify(body));
    };
    const readBody = (req: IncomingMessage): Promise<string> =>
      new Promise((r) => { let out = ''; req.setEncoding('utf8'); req.on('data', (c: string) => { out += c; }); req.on('end', () => r(out)); });

    dsHandler = (req, res, path) => {
      if (path === '/stores/default/api/auth/status') {
        sendJson(res, 200, { authenticated: true, principal: 'human:owner', scope: 'owner' }, path);
        return true;
      }
      if (path === '/stores/default/api/v1/table_revs' && req.method === 'POST') {
        sendJson(res, 200, { revs: {} }, path);
        return true;
      }
      if (path === '/stores/default/api/v1/query' && req.method === 'POST') {
        void readBody(req).then((raw) => {
          const parsed = JSON.parse(raw) as { query?: { tag?: string }; max_body_bytes?: unknown };
          const cap = typeof parsed.max_body_bytes === 'number' ? parsed.max_body_bytes : DEFAULT_CAP;
          if (parsed.query?.tag === 'plugin_setup') {
            const items = buildReports().map((rep) => ({
              node: projectNode({
                id: `plugin_setup:${String(rep['plugin'])}`,
                tags: ['plugin_setup', 'system'],
                owner: 'agent:lead',
                body: rep,
                version: seq,
                updated_at: Date.now(),
              }, cap).node,
              out_edges: [],
            }));
            sendJson(res, 200, { result: { items, exhausted: true } }, path);
            return;
          }
          sendJson(res, 200, { result: { items: [], exhausted: true } }, path);
        });
        return true;
      }
      if (path === '/stores/default/api/v1/read' && req.method === 'POST') {
        void readBody(req).then((raw) => {
          const parsed = JSON.parse(raw) as { read?: Record<string, unknown>; max_body_bytes?: unknown };
          const cap = typeof parsed.max_body_bytes === 'number' ? parsed.max_body_bytes : DEFAULT_CAP;
          const rd = parsed.read ?? {};
          const nodesQ = rd['Nodes'] as { tags?: string[] } | undefined;
          const nodeQ = rd['Node'] as { id?: string } | undefined;
          if (nodesQ?.tags?.includes('plugin_setup')) {
            const nodes = buildReports().map((rep) => projectNode({
              id: `plugin_setup:${String(rep['plugin'])}`,
              tags: ['plugin_setup', 'system'],
              owner: 'agent:lead',
              body: rep,
              version: seq,
              updated_at: Date.now(),
            }, cap).node);
            sendJson(res, 200, { result: { Nodes: nodes } }, path);
            return;
          }
          if (nodeQ?.id && cmdNodes.has(nodeQ.id)) {
            const p = projectNode(cmdNodes.get(nodeQ.id)!, cap);
            sendJson(res, 200, { result: { Node: p.node }, ...(p.truncated ? { body_truncated: true } : {}) }, path);
            return;
          }
          sendJson(res, 200, { result: nodeQ ? { Node: null } : { Nodes: [] } }, path);
        });
        return true;
      }
      if (path === '/stores/default/api/v1/commit' && req.method === 'POST') {
        void readBody(req).then((raw) => {
          const parsed = JSON.parse(raw) as { ops?: Array<{ PutNode?: { id: string; body: Record<string, unknown> } }> };
          const cmd = (parsed.ops ?? []).find((o) => o.PutNode?.id.startsWith('cmd:'))?.PutNode;
          if (cmd) {
            const op = String(cmd.body['op']);
            const params = (cmd.body['params'] ?? {}) as Record<string, unknown>;
            seq += 1;
            const finish = (result: Record<string, unknown>) => {
              cmdNodes.set(cmd.id, {
                id: cmd.id, tags: ['agent_command', 'status:succeeded'],
                body: { ...cmd.body, result }, version: 2, updated_at: Date.now(),
              });
            };
            if (op === 'setup.toggle_plugin') {
              const p = String(params['plugin']) as Pid;
              enabled[p] = Boolean(params['enabled']);
              finish({ ok: true, plugin: p, enabled: enabled[p], activation: 'hot_reloaded', setup: buildReports().find((r) => r['plugin'] === p) });
            } else if (op === 'plugin.group.config') {
              const g = String(params['group']) as Pid;
              const cfg = (params['config'] ?? {}) as Record<string, unknown>;
              if (typeof cfg['credential_mode'] === 'string') modes[g] = cfg['credential_mode'];
              if (g === 'acp') {
                lastAcpPatch = { ...cfg };
                if ('command' in cfg) { if (typeof cfg['command'] === 'string') acpCmd.command = cfg['command']; else delete acpCmd.command; }
                if ('args' in cfg) { if (Array.isArray(cfg['args'])) acpCmd.args = cfg['args'].map(String); else delete acpCmd.args; }
                if (cfg['child_env'] && typeof cfg['child_env'] === 'object') acpCmd.child_env = cfg['child_env'] as Record<string, string>;
              }
              finish({ ok: true, group: g, config: cfg });
            } else if (op === 'setup.models') {
              const p = String(params['plugin']) as Pid;
              const action = String(params['action']);
              let modelId: string | undefined;
              let discoveredCount: number | undefined;
              if (action === 'add') {
                const rawM = String(params['model'] ?? '').trim();
                const slug = rawM.startsWith(`${p}/`) ? rawM.slice(p.length + 1) : rawM;
                modelId = `${p}/${slug}`;
                if (!modelsByProv[p].some((m) => m.id === modelId)) {
                  modelsByProv[p].push({ id: modelId, label: slug, source: 'custom' });
                }
              } else if (action === 'remove') {
                modelId = String(params['model'] ?? '').trim();
                modelsByProv[p] = modelsByProv[p].filter((m) => !(m.source === 'custom' && m.id === modelId));
              } else if (action === 'refresh') {
                const discId = `${p}/gemini-2.5-flash`;
                if (p === 'agy' && !modelsByProv[p].some((m) => m.id === discId)) {
                  modelsByProv[p].push({ id: discId, label: 'Gemini 2.5 Flash', source: 'discovered' });
                }
                discoveredCount = 1;
              }
              finish({
                ok: true, plugin: p, action,
                ...(modelId ? { model: modelId } : {}),
                ...(discoveredCount !== undefined ? { discovered_count: discoveredCount } : {}),
                setup: buildReports().find((r) => r['plugin'] === p),
              });
            } else if (op === 'setup.list') {
              finish({ plugins: buildReports() });
            }
          }
          sendJson(res, 200, { head_seq: seq, nodes: [] }, path);
        });
        return true;
      }
      return false;
    };

    const viewports = [
      { name: '1440x900_light', width: 1440, height: 900, mobile: false, theme: 'warm-paper', scheme: 'light' },
      { name: '1440x900_dark', width: 1440, height: 900, mobile: false, theme: 'terminal-one-dark', scheme: 'dark' },
      { name: '390x844_light', width: 390, height: 844, mobile: true, theme: 'warm-paper', scheme: 'light' },
      { name: '390x844_dark', width: 390, height: 844, mobile: true, theme: 'terminal-one-dark', scheme: 'dark' },
    ];
    const checkOverflowAndShoot = async (tag: string, scrollSel?: string) => {
      for (const vp of viewports) {
        await cdp.send('Emulation.setDeviceMetricsOverride', { width: vp.width, height: vp.height, deviceScaleFactor: 1, mobile: vp.mobile });
        const ov = await cdp.evalJs<{ ok: boolean; details: string }>(`(async () => {
          document.documentElement.dataset.theme = ${JSON.stringify(vp.theme)};
          document.documentElement.dataset.scheme = ${JSON.stringify(vp.scheme)};
          const page = document.querySelector('.imp-wb-settings');
          const target = ${scrollSel ? `document.querySelector(${JSON.stringify(scrollSel)})` : 'null'};
          if (target) target.scrollIntoView({ block: 'start' });
          else if (page) page.scrollTop = 0;
          for (const b of document.querySelectorAll('imp-toast button, .imp-toast button, [aria-label="Dismiss notification"], [aria-label="Dismiss"]')) b.click();
          const openSel = document.querySelector('imp-dialog[data-part="agent-form-dialog"][open] imp-select[data-field="model"]');
          if (openSel && openSel.open) { openSel.open = false; openSel.open = true; }
          await new Promise((r) => setTimeout(r, 220));
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const de = document.documentElement;
          const sec = document.querySelector('[data-part="provider-onboarding"]');
          const ok = de.scrollWidth <= de.clientWidth + 1 && (!page || page.scrollWidth <= page.clientWidth + 1) && (!sec || sec.scrollWidth <= sec.clientWidth + 1);
          return { ok, details: JSON.stringify({ de: [de.scrollWidth, de.clientWidth], page: page && [page.scrollWidth, page.clientWidth], sec: sec && [sec.scrollWidth, sec.clientWidth] }) };
        })()`);
        assert.ok(ov.ok, `horizontal overflow (${tag} ${vp.name}): ${ov.details}`);
        if (SHOT_DIR) {
          const shot = await cdp.send('Page.captureScreenshot', { format: 'png' });
          writeFileSync(join(SHOT_DIR, `t7591_${tag}_${vp.name}.png`), Buffer.from(String(shot['data']), 'base64'));
        }
      }
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    };

    try {
      await cdp.send('Page.reload', { ignoreCache: true });
      const readyDeadline = Date.now() + 10_000;
      while (!(await cdp.evalJs<boolean>('Boolean(window.__ready)').catch(() => false))) {
        assert.ok(Date.now() < readyDeadline, 'timed out waiting for window.__ready');
        await new Promise((r) => setTimeout(r, 25));
      }
      await cdp.evalJs(`(async () => {
        const { signal, createImpClient, createHttpDeviceAuthApi, mountWorkbenchSettings } = window.__mod;
        const { bindDirectStoreConfig } = await import('@plugin/workbench/direct_store.js');
        const { createAgentCrudController, createHttpAgentsApi, EMPTY_MODEL_CATALOG } = await import('@plugin/swarm/agent_crud.js');
        const { swarmDirectFetch } = await import('@plugin/swarm/swarm_direct.js');
        const client = createImpClient();
        const binding = bindDirectStoreConfig(client, {
          stores: [{ id: 'default', url: location.origin + '/stores/default' }],
          activeStoreId: 'default',
        });
        window.__impDirectStoreConfig = binding.config;
        const swarmClient = {
          baseUrl: '/stores/default',
          directStore: { mode: 'direct', storeBaseUrl: location.origin + '/stores/default', storeId: 'default', principal: 'human:owner' },
          fetch: (u, init) => fetch(u, init),
        };
        const agentsApi = createHttpAgentsApi({
          fetch: async (u, init) => {
            const url = String(u);
            const path = url.startsWith('http') ? new URL(url).pathname + new URL(url).search : url;
            const r = await swarmDirectFetch(swarmClient, path, init);
            return r ?? fetch(u, init);
          },
          cache: null,
          getStoreId: () => 'default',
        });
        let catalog = EMPTY_MODEL_CATALOG;
        const refreshCatalog = async () => {
          const res = await agentsApi.getModelCatalog();
          if (res.ok) catalog = res.data;
          return catalog;
        };
        const emptySnap = {
          file: { path: 'policy:store.settings', exists: false, writable: true, baseHash: 'v0', overrideCount: 0 },
          pendingRestartKeys: [], allowRestart: false, unmodeledSections: [], sections: [],
        };
        const secSig = signal('');
        const querySig = signal('');
        const modSig = signal(false);
        const ac = new AbortController();
        const host = document.getElementById('host');
        host.replaceChildren();
        mountWorkbenchSettings(host, {
          api: {
            ...createHttpDeviceAuthApi(client),
            getSettings: async () => emptySnap,
            getRawSettings: async () => ({ path: 'policy:store.settings', content: '', baseHash: 'v0', exists: false }),
            patchSettings: async () => { throw new Error('unexpected patchSettings'); },
            requestRestart: async () => true,
          },
          snapshot: signal(emptySnap),
          query: querySig,
          modifiedOnly: modSig,
          section: secSig,
          setQuery: (q) => { querySig.value = q; },
          setModifiedOnly: (m) => { modSig.value = m; },
          setSection: (s) => { secSig.value = s; },
          onSnapshotCommitted: () => {},
          signal: ac.signal,
        });
        const crud = createAgentCrudController(document, ac.signal, {
          api: agentsApi,
          getCatalog: () => catalog,
          refreshCatalog,
          getExistingIds: () => [],
          getStoreId: () => 'default',
          onUpserted: () => {},
          onDeleted: () => {},
          onInspect: () => {},
          onMention: () => {},
          onOpenQuota: () => {},
          onOpenProviders: () => { secSig.value = 'providers'; },
        });
        for (const el of crud.elements) host.appendChild(el);
        window.__p7591 = {
          crud, secSig, ac,
          wait: (fn, label) => new Promise((r, j) => {
            const t = setTimeout(() => j(new Error('timeout: ' + label)), 8000);
            const tick = () => { const v = fn(); if (v) { clearTimeout(t); r(v); } else setTimeout(tick, 20); };
            tick();
          }),
        };
      })()`);

      // 1. Zero-provider Add agent modal -> 1-click Configure Model Providers jumps to Settings -> Model Providers.
      const zeroOpen = await cdp.evalJs<{ empty: string | undefined; btnText: string }>(`(async () => {
        const { crud, wait } = window.__p7591;
        crud.openCreate();
        const dlg = await wait(() => {
          const d = document.querySelector('imp-dialog[data-part="agent-form-dialog"]');
          return d && d.open ? d : null;
        }, 'agent modal open');
        const sel = dlg.querySelector('imp-select[data-field="model"]');
        const btn = dlg.querySelector('[data-action="configure-model-providers"]');
        return { empty: sel.dataset.emptyCatalog, btnText: btn.textContent?.trim() ?? '' };
      })()`);
      assert.equal(zeroOpen.empty, 'true');
      assert.equal(zeroOpen.btnText, 'Configure Model Providers');
      await checkOverflowAndShoot('agent_modal_empty');
      const zeroState = await cdp.evalJs<{ dlgClosed: boolean; section: string; cards: Array<[string, string]> }>(`(async () => {
        const { secSig, wait } = window.__p7591;
        const dlg = document.querySelector('imp-dialog[data-part="agent-form-dialog"]');
        dlg.querySelector('[data-action="configure-model-providers"]').click();
        await wait(() => document.querySelectorAll('article[data-provider]').length === 7, '7 provider cards');
        const cards = [...document.querySelectorAll('article[data-provider]')].map((c) => [
          c.dataset.provider,
          c.querySelector('h4')?.textContent?.trim() ?? '',
        ]);
        return { dlgClosed: !dlg.open, section: secSig.peek(), cards };
      })()`);
      assert.equal(zeroState.dlgClosed, true);
      assert.equal(zeroState.section, 'providers');
      assert.deepEqual(zeroState.cards, [
        ['claude', 'Claude'],
        ['codex', 'Codex'],
        ['gemini', 'Gemini'],
        ['agy', 'AGY'],
        ['opencode', 'OpenCode'],
        ['muse', 'Muse'],
        ['acp', 'Generic ACP'],
      ]);

      // 2. Enable claude, gemini, agy, and acp (keeping codex, opencode, muse disabled & isolated);
      //    configure Generic ACP custom command/args/env; add + refresh AGY models.
      const configured = await cdp.evalJs<{
        enabledMap: Record<string, string>;
        agyModels: string[];
        agyExposed: string | undefined;
        acpStatus: string;
        acpExposed: string | undefined;
        agySecrets: string[];
        acpSecrets: string[];
      }>(`(async () => {
        const { wait } = window.__p7591;
        const card = (p) => document.querySelector('article[data-provider="' + p + '"]');
        for (const p of ['claude', 'gemini', 'agy', 'acp']) {
          card(p).querySelector('imp-switch[data-action="toggle-provider"]').click();
          await wait(() => card(p).dataset.enabled === 'true' && !card(p).querySelector('imp-switch[data-action="toggle-provider"]').disabled, p + ' enabled');
        }
        // Collapse claude and gemini guides so the 7-card overview + AGY & Generic ACP stay crisp.
        for (const p of ['claude', 'gemini']) {
          const g = card(p).querySelector('[data-action="toggle-provider-guide"]');
          if (g && g.getAttribute('aria-expanded') === 'true') g.click();
        }
        // Add custom model & refresh inside AGY.
        const addInp = card('agy').querySelector('imp-input[data-part="add-model-input"]');
        addInp.value = 'custom-reasoning-1';
        addInp.dispatchEvent(new CustomEvent('imp-input', { bubbles: true }));
        card('agy').querySelector('[data-action="add-provider-model"]').click();
        await wait(() => card('agy').querySelector('[data-part="provider-model-row"][data-model-id="agy/custom-reasoning-1"]'), 'custom model added');
        card('agy').querySelector('[data-action="refresh-provider-models"]').click();
        await wait(() => card('agy').querySelector('[data-part="provider-model-row"][data-model-id="agy/gemini-2.5-flash"]'), 'refreshed model added');

        // Configure Generic ACP custom command, args, and non-secret env.
        const setInp = (part, val) => {
          const el = card('acp').querySelector('imp-input[data-part="' + part + '"]');
          el.value = val;
          el.dispatchEvent(new CustomEvent('imp-input', { bubbles: true }));
        };
        setInp('acp-command-input', 'my-agent-acp');
        setInp('acp-args-input', 'acp --stdio');
        setInp('acp-env-input', 'ACP_LOG=info');
        card('acp').querySelector('[data-action="save-acp-command"]').click();
        await wait(() => card('acp').querySelector('[data-part="acp-command-status"]')?.textContent?.includes('Binary found'), 'acp command saved');

        const enabledMap = Object.fromEntries([...document.querySelectorAll('article[data-provider]')].map((c) => [c.dataset.provider, c.dataset.enabled]));
        const agyModels = [...card('agy').querySelectorAll('[data-part="provider-model-row"]')].map((r) => r.dataset.modelId);
        const agySecrets = [...card('agy').querySelectorAll('[data-part="provider-secret"]')].map((r) => r.dataset.secretKey ?? '');
        const acpSecrets = [...card('acp').querySelectorAll('[data-part="provider-secret"]')].map((r) => r.dataset.secretKey ?? '');
        return {
          enabledMap,
          agyModels,
          agyExposed: card('agy').querySelector('[data-part="models-section"]')?.dataset.exposed,
          acpStatus: card('acp').querySelector('[data-part="acp-command-status"]')?.textContent?.trim() ?? '',
          acpExposed: card('acp').querySelector('[data-part="models-section"]')?.dataset.exposed,
          agySecrets,
          acpSecrets,
        };
      })()`);
      assert.deepEqual(configured.enabledMap, {
        claude: 'true', codex: 'false', gemini: 'true', agy: 'true', opencode: 'false', muse: 'false', acp: 'true',
      });
      assert.deepEqual(configured.agyModels, [
        'agy/default', 'agy/gemini-2.5-pro', 'agy/custom-reasoning-1', 'agy/gemini-2.5-flash',
      ]);
      assert.equal(configured.agyExposed, 'true');
      assert.equal(configured.acpStatus, 'Binary found');
      assert.equal(configured.acpExposed, 'true');
      assert.ok(configured.agySecrets.some((s) => s.includes('GEMINI_API_KEY')), JSON.stringify(configured.agySecrets));
      assert.equal(configured.agySecrets.some((s) => s.includes('ANTHROPIC_API_KEY')), false);
      assert.ok(configured.acpSecrets.some((s) => s.includes('ANTHROPIC_API_KEY')), JSON.stringify(configured.acpSecrets));
      assert.deepEqual(acpCmd, { command: 'my-agent-acp', args: ['acp', '--stdio'], child_env: { ACP_LOG: 'info' } });
      assert.deepEqual(lastAcpPatch, { preset: 'custom', command: 'my-agent-acp', args: ['acp', '--stdio'], child_env: { ACP_LOG: 'info' } });

      await checkOverflowAndShoot('providers_top');
      await checkOverflowAndShoot('providers_agy_acp', 'article[data-provider="agy"]');
      await checkOverflowAndShoot('providers_generic_acp', 'article[data-provider="opencode"]');

      // 3. Open Add agent modal (zero reload/restart) -> grouped models from claude, gemini, agy, acp immediately selectable!
      const modalGroups = await cdp.evalJs<Array<{ label: string; values: string[] }>>(`(async () => {
        const { crud, wait } = window.__p7591;
        crud.openCreate();
        const dlg = document.querySelector('imp-dialog[data-part="agent-form-dialog"]');
        const sel = dlg.querySelector('imp-select[data-field="model"]');
        await wait(() => sel.dataset.emptyCatalog === 'false' && sel.options.length >= 4, 'modal catalog populated');
        sel.value = 'agy/custom-reasoning-1';
        sel.open = true;
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        return sel.options.filter((e) => Array.isArray(e.options)).map((g) => ({
          label: g.label,
          values: g.options.map((o) => o.value),
        }));
      })()`);
      const byGroup = Object.fromEntries(modalGroups.map((g) => [g.label, g.values]));
      assert.deepEqual(Object.keys(byGroup).sort(), ['AGY', 'Claude', 'Gemini', 'Generic ACP · acp']);
      assert.ok(byGroup['AGY']!.includes('agy/custom-reasoning-1'));
      assert.ok(byGroup['AGY']!.includes('agy/gemini-2.5-pro'));
      assert.ok(byGroup['Gemini']!.includes('gemini/gemini-2.5-pro'));
      assert.ok(byGroup['Claude']!.includes('claude/sonnet'));
      assert.deepEqual(byGroup['Generic ACP · acp'], ['acp/default']);

      await checkOverflowAndShoot('agent_modal_populated');

      // 4. While modal stays open, disable claude and remove agy custom model -> modal updates live!
      const afterLive = await cdp.evalJs<{ groups: string[]; agyValues: string[] }>(`(async () => {
        const { wait } = window.__p7591;
        const dlg = document.querySelector('imp-dialog[data-part="agent-form-dialog"]');
        const sel = dlg.querySelector('imp-select[data-field="model"]');
        sel.open = false;
        document.querySelector('article[data-provider="claude"] imp-switch[data-action="toggle-provider"]').click();
        await wait(() => !sel.options.some((e) => e.label === 'Claude'), 'claude removed live from open modal');
        document.querySelector('article[data-provider="agy"] [data-action="remove-provider-model"][data-model-id="agy/custom-reasoning-1"]').click();
        await wait(() => {
          const g = sel.options.find((e) => e.label === 'AGY');
          return g && !g.options.some((o) => o.value === 'agy/custom-reasoning-1');
        }, 'custom model removed live from open modal');
        return {
          groups: sel.options.filter((e) => Array.isArray(e.options)).map((g) => g.label).sort(),
          agyValues: sel.options.find((e) => e.label === 'AGY').options.map((o) => o.value),
        };
      })()`);
      assert.deepEqual(afterLive.groups, ['AGY', 'Gemini', 'Generic ACP · acp']);
      assert.equal(afterLive.agyValues.includes('agy/custom-reasoning-1'), false);

      await cdp.evalJs(`window.__p7591.ac.abort();`);
      assert.deepEqual(httpErrors, []);
      assert.deepEqual(await cdp.evalJs<string[]>('window.__cspViolations'), []);
      assert.deepEqual(pageErrors, []);
      assert.deepEqual(consoleErrors, []);
    } finally {
      dsHandler = null;
    }
  });

  it('task-7621: fresh-install Claude/Codex/Gemini/AGY sign-in -> toggle/set-default/add models -> Add Agent & @lead persist with zero Select model dead-end', async () => {
    interface ModelItem {
      id: string;
      label: string;
      source: 'builtin' | 'custom' | 'discovered';
      enabled?: boolean;
      is_default?: boolean;
    }
    const order = ['claude', 'codex', 'gemini', 'agy'] as const;
    type Pid = (typeof order)[number];
    const enabled: Record<Pid, boolean> = { claude: false, codex: false, gemini: false, agy: false };
    const meta: Record<Pid, { display: string; sort: number; secret: string; cli: boolean }> = {
      claude: { display: 'Claude', sort: 10, secret: 'ANTHROPIC_API_KEY', cli: true },
      codex: { display: 'Codex', sort: 20, secret: 'OPENAI_API_KEY', cli: true },
      gemini: { display: 'Gemini', sort: 30, secret: 'GEMINI_API_KEY', cli: false },
      agy: { display: 'AGY', sort: 40, secret: 'GEMINI_API_KEY', cli: true },
    };
    const modelsByProv: Record<Pid, ModelItem[]> = {
      claude: [
        { id: 'claude/sonnet', label: 'Claude Sonnet', source: 'builtin', is_default: true },
        { id: 'claude/opus', label: 'Claude Opus', source: 'builtin' },
        { id: 'claude/haiku', label: 'Claude Haiku', source: 'builtin' },
      ],
      codex: [
        { id: 'codex/gpt-5.4', label: 'GPT-5.4', source: 'builtin', is_default: true },
        { id: 'codex/gpt-5.3-codex', label: 'GPT-5.3 Codex', source: 'builtin' },
      ],
      gemini: [
        { id: 'gemini/gemini-2.5-flash', label: 'Gemini 2.5 Flash', source: 'builtin', is_default: true },
        { id: 'gemini/gemini-2.5-pro', label: 'Gemini 2.5 Pro', source: 'builtin' },
      ],
      agy: [
        { id: 'agy/default', label: 'AGY Default', source: 'builtin', is_default: true },
        { id: 'agy/gemini-2.5-pro', label: 'Gemini 2.5 Pro', source: 'builtin' },
      ],
    };
    let activeDefault: string | undefined;
    let seq = 10;
    const httpErrors: string[] = [];
    const cmdNodes = new Map<string, Record<string, unknown>>();
    const actorNodes = new Map<string, Record<string, unknown>>();
    const setupCmdAssignees: Array<{ op: string; action: string; dst: unknown }> = [];
    const pickFirstEnabled = (p: Pid): string | undefined =>
      modelsByProv[p].find((m) => m.enabled !== false && m.is_default)?.id
      ?? modelsByProv[p].find((m) => m.enabled !== false)?.id;
    const pickAnyEnabled = (): string | undefined => {
      for (const p of order) {
        if (!enabled[p]) continue;
        const m = pickFirstEnabled(p);
        if (m) return m;
      }
      return undefined;
    };
    const buildReports = (): Array<Record<string, unknown>> =>
      order.map((p) => {
        const m = meta[p];
        const en = enabled[p];
        const models = modelsByProv[p].map((md) => ({
          id: md.id,
          label: md.label,
          source: md.source,
          ...(md.enabled === false ? { enabled: false } : {}),
          ...(md.is_default ? { is_default: true } : {}),
          ...(activeDefault === md.id ? { is_active_default: true } : {}),
        }));
        return {
          plugin: p,
          display_name: m.display,
          sort_order: m.sort,
          enabled: en,
          default_enabled: false,
          has_setup: true,
          is_harness_provider: true,
          state: 'ready',
          badge: 'Ready',
          summary: `${m.display} is ready.`,
          credential_mode: 'auto',
          effective_access: m.cli ? 'cli_login' : 'api_key',
          both_configured: false,
          cli_access: m.cli
            ? { declared: true, authenticated: true, has_login: true, has_device_login: false, has_logout: false }
            : { declared: false, authenticated: false },
          api_access: { declared: true, configured: !m.cli, has_stored_key: !m.cli },
          binaries: m.cli ? [{ name: `${m.display} CLI`, binary: p, state: 'ready' }] : [],
          secrets: [{ key: m.secret, label: m.secret, present: !m.cli, optional: m.cli, ...(!m.cli ? { backend: 'vault' } : {}) }],
          models,
          models_exposed: en && models.some((md) => md.enabled !== false),
        };
      });
    const sendJson = (res: ServerResponse, status: number, body: unknown, path = '') => {
      if (status >= 400) httpErrors.push(`${status} ${path}`);
      res.writeHead(status, { 'content-type': 'application/json', 'x-imp-store-seq': String(seq), 'x-imp-store-uid': 'uid-cdp-7621' });
      res.end(JSON.stringify(body));
    };
    const readBody = (req: IncomingMessage): Promise<string> =>
      new Promise((r) => { let out = ''; req.setEncoding('utf8'); req.on('data', (c: string) => { out += c; }); req.on('end', () => r(out)); });

    actorNodes.set('agent:lead', {
      id: 'agent:lead',
      owner: 'agent:lead',
      tags: ['actor', 'agent', 'role:lead', 'standing'],
      version: 3,
      updated_at: Date.now(),
      body: { spec: { role: 'lead', model: 'claude/sonnet' }, meta: { status: 'idle', pid: 101, model: 'claude/sonnet' } },
    });

    dsHandler = (req, res, path) => {
      if (path === '/stores/default/api/auth/status') {
        sendJson(res, 200, { authenticated: true, principal: 'human:owner', scope: 'owner' }, path);
        return true;
      }
      if (path === '/stores/default/api/v1/table_revs' && req.method === 'POST') {
        sendJson(res, 200, { revs: {} }, path);
        return true;
      }
      if (path === '/stores/default/api/v1/query' && req.method === 'POST') {
        void readBody(req).then((raw) => {
          const parsed = JSON.parse(raw) as { query?: { tag?: string } };
          if (parsed.query?.tag === 'plugin_setup') {
            const items = buildReports().map((rep) => ({
              node: {
                id: `plugin_setup:${String(rep['plugin'])}`,
                tags: ['plugin_setup', 'system'],
                owner: 'agent:lead',
                body: rep,
                version: seq,
                updated_at: Date.now(),
              },
              out_edges: [],
            }));
            sendJson(res, 200, { result: { items, exhausted: true } }, path);
            return;
          }
          if (parsed.query?.tag === 'actor') {
            const items = [...actorNodes.values()].map((node) => ({ node, out_edges: [] }));
            sendJson(res, 200, { result: { items, exhausted: true } }, path);
            return;
          }
          sendJson(res, 200, { result: { items: [], exhausted: true } }, path);
        });
        return true;
      }
      if (path === '/stores/default/api/v1/read' && req.method === 'POST') {
        void readBody(req).then((raw) => {
          const parsed = JSON.parse(raw) as { read?: Record<string, unknown> };
          const rd = parsed.read ?? {};
          const nodesQ = rd['Nodes'] as { tags?: string[] } | undefined;
          const nodeQ = rd['Node'] as { id?: string } | undefined;
          if (nodesQ?.tags?.includes('plugin_setup')) {
            const nodes = buildReports().map((rep) => ({
              id: `plugin_setup:${String(rep['plugin'])}`,
              tags: ['plugin_setup', 'system'],
              owner: 'agent:lead',
              body: rep,
              version: seq,
              updated_at: Date.now(),
            }));
            sendJson(res, 200, { head_seq: seq, result: { Nodes: nodes } }, path);
            return;
          }
          if (nodeQ?.id) {
            if (cmdNodes.has(nodeQ.id)) {
              sendJson(res, 200, { head_seq: seq, result: { Node: cmdNodes.get(nodeQ.id) } }, path);
              return;
            }
            if (actorNodes.has(nodeQ.id)) {
              sendJson(res, 200, { head_seq: seq, result: { Node: actorNodes.get(nodeQ.id) } }, path);
              return;
            }
            if (nodeQ.id.startsWith('plugin_setup:')) {
              const p = nodeQ.id.slice('plugin_setup:'.length);
              const rep = buildReports().find((r) => r['plugin'] === p);
              sendJson(res, 200, {
                head_seq: seq,
                result: {
                  Node: rep ? { id: nodeQ.id, tags: ['plugin_setup', 'system'], owner: 'agent:lead', body: rep, version: seq, updated_at: Date.now() } : null,
                },
              }, path);
              return;
            }
          }
          sendJson(res, 200, { head_seq: seq, result: nodeQ ? { Node: null } : { Nodes: [] } }, path);
        });
        return true;
      }
      if (path === '/stores/default/api/v1/commit' && req.method === 'POST') {
        void readBody(req).then((raw) => {
          const parsed = JSON.parse(raw) as { ops?: Array<Record<string, unknown>> };
          const ops = parsed.ops ?? [];
          seq += 1;
          const cmd = ops.find((o) => (o['PutNode'] as { id?: string } | undefined)?.id?.startsWith('cmd:'))?.['PutNode'] as { id: string; body: Record<string, unknown> } | undefined;
          if (cmd) {
            const op = String(cmd.body['op']);
            const params = (cmd.body['params'] ?? {}) as Record<string, unknown>;
            const edge = ops.find((o) => o['PutEdge'])?.['PutEdge'] as { dst?: unknown } | undefined;
            const finish = (result: Record<string, unknown>) => {
              cmdNodes.set(cmd.id, {
                id: cmd.id, tags: ['agent_command', 'status:succeeded'],
                body: { ...cmd.body, result }, version: 2, updated_at: Date.now(),
              });
            };
            if (op === 'setup.toggle_plugin') {
              const p = String(params['plugin']) as Pid;
              enabled[p] = Boolean(params['enabled']);
              if (enabled[p] && !activeDefault) activeDefault = pickFirstEnabled(p);
              if (!enabled[p] && activeDefault?.startsWith(`${p}/`)) activeDefault = pickAnyEnabled();
              finish({ ok: true, plugin: p, enabled: enabled[p], activation: 'hot_reloaded', active_default_model: activeDefault ?? null, setup: buildReports().find((r) => r['plugin'] === p) });
            } else if (op === 'setup.models') {
              const p = String(params['plugin']) as Pid;
              const action = String(params['action']);
              setupCmdAssignees.push({ op, action, dst: edge?.dst });
              let modelId: string | undefined;
              if (action === 'add') {
                const rawM = String(params['model'] ?? '').trim();
                const slug = rawM.startsWith(`${p}/`) ? rawM.slice(p.length + 1) : rawM;
                modelId = `${p}/${slug}`;
                if (!modelsByProv[p].some((m) => m.id === modelId)) {
                  modelsByProv[p].push({ id: modelId, label: slug, source: 'custom' });
                }
                if (enabled[p] && !activeDefault) activeDefault = modelId;
              } else if (action === 'toggle') {
                modelId = String(params['model'] ?? '').trim();
                const on = Boolean(params['enabled']);
                const item = modelsByProv[p].find((m) => m.id === modelId);
                if (item) item.enabled = on;
                if (!on && activeDefault === modelId) activeDefault = pickFirstEnabled(p) ?? pickAnyEnabled();
              } else if (action === 'set_default') {
                modelId = String(params['model'] ?? '').trim();
                for (const m of modelsByProv[p]) m.is_default = m.id === modelId;
                if (enabled[p]) activeDefault = modelId;
              }
              finish({
                ok: true, plugin: p, action,
                ...(modelId ? { model: modelId } : {}),
                ...(activeDefault ? { active_default_model: activeDefault } : {}),
                setup: buildReports().find((r) => r['plugin'] === p),
              });
            } else if (op === 'setup.list') {
              finish({ ok: true, plugins: buildReports() });
            }
          } else {
            for (const o of ops) {
              if (o['PutNode']) {
                const pn = o['PutNode'] as { id: string; tags?: string[]; body: Record<string, unknown> };
                actorNodes.set(pn.id, { id: pn.id, owner: 'human:owner', tags: pn.tags ?? [], version: 1, updated_at: Date.now(), body: pn.body });
              } else if (o['PatchNode']) {
                const pn = o['PatchNode'] as { id: string; patch: Record<string, unknown> };
                const prev = actorNodes.get(pn.id);
                if (prev) {
                  const pb = { ...(prev['body'] as Record<string, unknown>) };
                  for (const [k, v] of Object.entries(pn.patch)) {
                    if (v && typeof v === 'object' && !Array.isArray(v) && pb[k] && typeof pb[k] === 'object') {
                      pb[k] = { ...(pb[k] as Record<string, unknown>), ...(v as Record<string, unknown>) };
                    } else {
                      pb[k] = v;
                    }
                  }
                  actorNodes.set(pn.id, { ...prev, body: pb, version: Number(prev['version'] ?? 1) + 1, updated_at: Date.now() });
                }
              }
            }
          }
          sendJson(res, 200, { ok: true, head_seq: seq }, path);
        });
        return true;
      }
      return false;
    };

    const shoot = async (tag: string, scrollSel?: string) => {
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      const ov = await cdp.evalJs<{ ok: boolean; details: string }>(`(async () => {
        document.documentElement.dataset.theme = 'light';
        const target = ${scrollSel ? `document.querySelector(${JSON.stringify(scrollSel)})` : 'null'};
        if (target) target.scrollIntoView({ block: 'start' });
        for (const b of document.querySelectorAll('imp-toast button, .imp-toast button, [aria-label="Dismiss notification"], [aria-label="Dismiss"]')) b.click();
        await new Promise((r) => setTimeout(r, 180));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const de = document.documentElement;
        const sec = document.querySelector('[data-part="provider-onboarding"]');
        const ok = de.scrollWidth <= de.clientWidth + 1 && (!sec || sec.scrollWidth <= sec.clientWidth + 1);
        return { ok, details: JSON.stringify({ de: [de.scrollWidth, de.clientWidth], sec: sec && [sec.scrollWidth, sec.clientWidth] }) };
      })()`);
      assert.ok(ov.ok, `horizontal overflow (${tag}): ${ov.details}`);
      if (SHOT_DIR) {
        const shot = await cdp.send('Page.captureScreenshot', { format: 'png' });
        writeFileSync(join(SHOT_DIR, `t7621_${tag}.png`), Buffer.from(String(shot['data']), 'base64'));
      }
    };

    try {
      await cdp.send('Page.reload', { ignoreCache: true });
      const readyDeadline = Date.now() + 10_000;
      while (!(await cdp.evalJs<boolean>('Boolean(window.__ready)').catch(() => false))) {
        assert.ok(Date.now() < readyDeadline, 'timed out waiting for window.__ready');
        await new Promise((r) => setTimeout(r, 25));
      }
      await cdp.evalJs(`(async () => {
        const { signal, createImpClient, createHttpDeviceAuthApi, mountWorkbenchSettings } = window.__mod;
        const { bindDirectStoreConfig } = await import('@plugin/workbench/direct_store.js');
        const { agentRecordToNode, createAgentCrudController, createHttpAgentsApi, EMPTY_MODEL_CATALOG } = await import('@plugin/swarm/agent_crud.js');
        const { swarmDirectFetch } = await import('@plugin/swarm/swarm_direct.js');
        const client = createImpClient();
        const binding = bindDirectStoreConfig(client, {
          stores: [{ id: 'default', url: location.origin + '/stores/default' }],
          activeStoreId: 'default',
        });
        window.__impDirectStoreConfig = binding.config;
        const swarmClient = {
          baseUrl: '/stores/default',
          directStore: { mode: 'direct', storeBaseUrl: location.origin + '/stores/default', storeId: 'default', principal: 'human:owner' },
          fetch: (u, init) => fetch(u, init),
        };
        const agentsApi = createHttpAgentsApi({
          fetch: async (u, init) => {
            const url = String(u);
            const path = url.startsWith('http') ? new URL(url).pathname + new URL(url).search : url;
            const r = await swarmDirectFetch(swarmClient, path, init);
            return r ?? fetch(u, init);
          },
          cache: null,
          getStoreId: () => 'default',
        });
        let catalog = EMPTY_MODEL_CATALOG;
        const refreshCatalog = async () => {
          const res = await agentsApi.getModelCatalog();
          if (res.ok) catalog = res.data;
          return catalog;
        };
        const upserted = [];
        const emptySnap = {
          file: { path: 'policy:store.settings', exists: false, writable: true, baseHash: 'v0', overrideCount: 0 },
          pendingRestartKeys: [], allowRestart: false, unmodeledSections: [], sections: [],
        };
        const secSig = signal('providers');
        const ac = new AbortController();
        const host = document.getElementById('host');
        host.replaceChildren();
        mountWorkbenchSettings(host, {
          api: {
            ...createHttpDeviceAuthApi(client),
            getSettings: async () => emptySnap,
            getRawSettings: async () => ({ path: 'policy:store.settings', content: '', baseHash: 'v0', exists: false }),
            patchSettings: async () => { throw new Error('unexpected patchSettings'); },
            requestRestart: async () => true,
          },
          snapshot: signal(emptySnap),
          query: signal(''),
          modifiedOnly: signal(false),
          section: secSig,
          setQuery: () => {},
          setModifiedOnly: () => {},
          setSection: (s) => { secSig.value = s; },
          onSnapshotCommitted: () => {},
          signal: ac.signal,
        });
        const crud = createAgentCrudController(document, ac.signal, {
          api: agentsApi,
          getCatalog: () => catalog,
          refreshCatalog,
          getExistingIds: () => ['lead'],
          getStoreId: () => 'default',
          onUpserted: (p, kind) => { upserted.push({ kind, node: agentRecordToNode(p.agent) }); },
          onDeleted: () => {},
          onInspect: () => {},
          onMention: () => {},
          onOpenQuota: () => {},
          onOpenProviders: () => { secSig.value = 'providers'; },
        });
        for (const el of crud.elements) host.appendChild(el);
        window.__p7621 = {
          crud, agentsApi, upserted, ac,
          wait: (fn, label) => new Promise((r, j) => {
            const t = setTimeout(() => j(new Error('timeout: ' + label)), 8000);
            const tick = () => { const v = fn(); if (v) { clearTimeout(t); r(v); } else setTimeout(tick, 20); };
            tick();
          }),
        };
      })()`);

      // 1. Fresh install: enable Claude, Codex, Gemini, AGY -> Claude auto-defaults; toggle off haiku;
      //    set Claude Opus as active default; add custom model in Settings; verify sibling active badge clears.
      const settingsRes = await cdp.evalJs<{
        claudeStatus: string;
        activeBadges: string[];
        haikuEnabled: string | undefined;
        codexAfterSwitch: string[];
      }>(`(async () => {
        const { wait } = window.__p7621;
        const card = (p) => document.querySelector('article[data-provider="' + p + '"]');
        await wait(() => document.querySelectorAll('article[data-provider]').length === 4, '4 provider cards');
        for (const p of ['claude', 'codex', 'gemini', 'agy']) {
          card(p).querySelector('imp-switch[data-action="toggle-provider"]').click();
          await wait(() => card(p).dataset.enabled === 'true' && !card(p).querySelector('imp-switch[data-action="toggle-provider"]').disabled, p + ' enabled');
        }
        for (const p of ['gemini', 'agy']) {
          const g = card(p).querySelector('[data-action="toggle-provider-guide"]');
          if (g && g.getAttribute('aria-expanded') === 'true') g.click();
        }
        await wait(() => card('claude').querySelector('[data-model-id="claude/sonnet"] [data-part="provider-model-default"]')?.textContent?.includes('Active default'), 'claude/sonnet auto active default');
        // Toggle off claude/haiku.
        card('claude').querySelector('imp-switch[data-action="toggle-provider-model"][data-model-id="claude/haiku"]').click();
        await wait(() => card('claude').querySelector('[data-part="provider-model-row"][data-model-id="claude/haiku"]')?.dataset.modelEnabled === 'false', 'haiku disabled');
        // Add custom model in Claude.
        const inp = card('claude').querySelector('imp-input[data-part="add-model-input"]');
        inp.value = 'claude-custom-1';
        inp.dispatchEvent(new CustomEvent('imp-input', { bubbles: true }));
        card('claude').querySelector('[data-action="add-provider-model"]').click();
        await wait(() => card('claude').querySelector('[data-part="provider-model-row"][data-model-id="claude/claude-custom-1"]'), 'claude custom added');
        // Switch active default to codex/gpt-5.4 and verify claude's Active default clears.
        card('codex').querySelector('[data-action="set-default-provider-model"][data-model-id="codex/gpt-5.4"]').click();
        await wait(() => card('codex').querySelector('[data-model-id="codex/gpt-5.4"] [data-part="provider-model-default"]')?.textContent?.includes('Active default'), 'codex active default');
        const readActive = () => [...document.querySelectorAll('[data-part="provider-model-default"]')]
          .filter((b) => b.textContent?.includes('Active default'))
          .map((b) => b.closest('[data-part="provider-model-row"]')?.dataset.modelId ?? '');
        const codexAfterSwitch = readActive();
        // Switch active default to claude/opus so Claude card displays Active default + disabled row + custom row.
        card('claude').querySelector('[data-action="set-default-provider-model"][data-model-id="claude/opus"]').click();
        await wait(() => card('claude').querySelector('[data-model-id="claude/opus"] [data-part="provider-model-default"]')?.textContent?.includes('Active default'), 'claude/opus active default');
        return {
          claudeStatus: card('claude').querySelector('[data-part="provider-models-status"]')?.textContent?.trim() ?? '',
          activeBadges: readActive(),
          haikuEnabled: card('claude').querySelector('[data-part="provider-model-row"][data-model-id="claude/haiku"]')?.dataset.modelEnabled,
          codexAfterSwitch,
        };
      })()`);
      assert.equal(settingsRes.claudeStatus, '3 exposed');
      assert.equal(settingsRes.haikuEnabled, 'false');
      assert.deepEqual(settingsRes.codexAfterSwitch, ['codex/gpt-5.4']);
      assert.deepEqual(settingsRes.activeBadges, ['claude/opus']);
      await shoot('settings_models', 'article[data-provider="claude"]');

      // 2. Open Add Agent modal -> claude/opus pre-selected, all 4 providers present, haiku excluded;
      //    add custom model inline inside modal; capture screenshot; create agent & update @lead model.
      const modalRes = await cdp.evalJs<{
        initialValue: string;
        groups: string[];
        hasHaiku: boolean;
        afterAddValue: string;
      }>(`(async () => {
        const { crud, wait } = window.__p7621;
        crud.openCreate();
        const dlg = document.querySelector('imp-dialog[data-part="agent-form-dialog"]');
        const sel = dlg.querySelector('imp-select[data-field="model"]');
        await wait(() => sel.dataset.emptyCatalog === 'false' && sel.options.length === 4, '4 provider groups in modal');
        const initialValue = sel.value;
        const groups = sel.options.filter((e) => Array.isArray(e.options)).map((g) => g.label).sort();
        const hasHaiku = sel.options.some((g) => Array.isArray(g.options) && g.options.some((o) => o.value === 'claude/haiku'));
        dlg.querySelector('[data-action="toggle-add-custom-model"]').click();
        const cInp = dlg.querySelector('imp-input[data-field="custom-model-id"]');
        cInp.value = 'agy/modal-custom-1';
        cInp.dispatchEvent(new CustomEvent('imp-input', { bubbles: true }));
        dlg.querySelector('[data-action="add-custom-model"]').click();
        await wait(() => sel.value === 'agy/modal-custom-1', 'inline custom model selected');
        sel.open = true;
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        return { initialValue, groups, hasHaiku, afterAddValue: sel.value };
      })()`);
      assert.equal(modalRes.initialValue, 'claude/opus');
      assert.deepEqual(modalRes.groups, ['AGY', 'Claude', 'Codex', 'Gemini']);
      assert.equal(modalRes.hasHaiku, false);
      assert.equal(modalRes.afterAddValue, 'agy/modal-custom-1');
      await shoot('agent_picker');

      // 3. Submit new agent and switch @lead model -> both persist via CAS and keep spec.model populated.
      const persistRes = await cdp.evalJs<{
        upserted: Array<{ kind: string; id: string; model: string; version: number; tags: string[] }>;
        leadGetModel: string;
      }>(`(async () => {
        const { crud, agentsApi, upserted, wait } = window.__p7621;
        const dlg = document.querySelector('imp-dialog[data-part="agent-form-dialog"]');
        const sel = dlg.querySelector('imp-select[data-field="model"]');
        sel.open = false;
        const idInp = dlg.querySelector('imp-input[name="id"]');
        idInp.value = 'helper-1';
        idInp.dispatchEvent(new CustomEvent('imp-input', { bubbles: true }));
        dlg.querySelector('form').dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
        await wait(() => upserted.length === 1 && !dlg.open, 'agent created');

        crud.openModel({ id: 'lead', role: 'lead', model: 'claude/sonnet', host: '', tags: ['actor', 'agent', 'role:lead'] }, null);
        await wait(() => dlg.open && sel.dataset.emptyCatalog === 'false', 'lead model dialog open');
        sel.value = 'gemini/gemini-2.5-pro';
        dlg.querySelector('form').dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
        await wait(() => upserted.length === 2 && !dlg.open, 'lead model updated');

        const got = await agentsApi.getAgent('lead');
        return {
          upserted: upserted.map((u) => ({ kind: u.kind, id: u.node.id, model: u.node.body.spec.model, version: u.node.version, tags: u.node.tags })),
          leadGetModel: got.ok ? (got.data.agent.spec?.model ?? '') : '',
        };
      })()`);
      assert.equal(persistRes.upserted[0]!.id, 'agent:helper-1');
      assert.equal(persistRes.upserted[0]!.model, 'agy/modal-custom-1');
      assert.equal(persistRes.upserted[0]!.tags.includes('offline'), false);
      assert.equal(persistRes.upserted[1]!.id, 'agent:lead');
      assert.equal(persistRes.upserted[1]!.model, 'gemini/gemini-2.5-pro');
      assert.equal(persistRes.upserted[1]!.version, 4);
      assert.equal(persistRes.leadGetModel, 'gemini/gemini-2.5-pro');
      assert.equal(activeDefault, 'gemini/gemini-2.5-pro');
      assert.ok(setupCmdAssignees.length >= 5);
      assert.ok(setupCmdAssignees.every((c) => c.dst === 'agent:lead'), JSON.stringify(setupCmdAssignees));

      await cdp.evalJs(`window.__p7621.ac.abort();`);
      assert.deepEqual(httpErrors, []);
      assert.deepEqual(await cdp.evalJs<string[]>('window.__cspViolations'), []);
      assert.deepEqual(pageErrors, []);
      assert.deepEqual(consoleErrors, []);
    } finally {
      dsHandler = null;
    }
  });

  it('task-7620: all 7 providers render zero one-way sign-in tags, agy no-browser OOB + stderr output, opencode terminal hint', async () => {
    pageErrors.length = 0;
    consoleErrors.length = 0;
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await cdp.send('Page.navigate', { url: origin });
    await cdp.evalJs(`new Promise((r, j) => {
      const t = setTimeout(() => j(new Error('boot timeout')), 15000);
      const tick = () => window.__ready ? (clearTimeout(t), r(true)) : setTimeout(tick, 20);
      tick();
    })`);

    const audit = await cdp.evalJs<Record<string, unknown>>(`(async () => {
      const { signal, createImpClient, createHttpDeviceAuthApi, mountWorkbenchSettings } = window.__mod;
      localStorage.clear();
      const now = Date.now();
      const mk = (plugin, display, cli, secretKey) => ({
        plugin, display_name: display, enabled: true, default_enabled: false,
        has_setup: true, is_harness_provider: true, state: 'needs_auth', badge: 'Needs auth',
        summary: 'Sign in or add an API key.', credential_mode: 'auto',
        effective_access: 'unconfigured', both_configured: false,
        cli_access: cli,
        api_access: { declared: true, configured: false, has_stored_key: false },
        binaries: cli.declared && plugin !== 'acp' ? [{ name: display + ' CLI', binary: plugin, state: 'ready' }] : [],
        secrets: [{ key: secretKey, label: secretKey, present: false, optional: plugin !== 'gemini' }],
      });
      const plugins = [
        mk('agy', 'AGY', { declared: true, authenticated: false, door: 'two_way', has_login: true, has_device_login: true, has_logout: true, device_auth_recommended: true, login_cmd: ['agy', 'login'], device_login_cmd: ['agy', 'login', '--no-browser'], logout_cmd: ['agy', 'logout'] }, 'GEMINI_API_KEY'),
        mk('opencode', 'OpenCode', { declared: true, authenticated: false, door: 'two_way', requires_terminal: true, has_login: true, has_device_login: false, has_logout: false, login_cmd: ['opencode', 'auth', 'login'] }, 'ANTHROPIC_API_KEY'),
        mk('muse', 'Muse', { declared: true, authenticated: false, door: 'two_way', has_login: true, has_device_login: false, has_logout: true, login_cmd: ['muse', 'login'], logout_cmd: ['muse', 'logout'] }, 'META_API_KEY'),
        mk('claude', 'Claude', { declared: true, authenticated: false, door: 'two_way', has_login: true, has_device_login: false, has_logout: true, login_cmd: ['claude', 'auth', 'login'], logout_cmd: ['claude', 'auth', 'logout'] }, 'ANTHROPIC_API_KEY'),
        mk('codex', 'Codex', { declared: true, authenticated: false, door: 'two_way', has_login: true, has_device_login: true, has_logout: true, login_cmd: ['codex', 'login'], device_login_cmd: ['codex', 'login', '--device-auth'], logout_cmd: ['codex', 'logout'] }, 'OPENAI_API_KEY'),
        mk('gemini', 'Gemini', { declared: false, authenticated: false }, 'GEMINI_API_KEY'),
        mk('acp', 'Generic ACP', { declared: true, authenticated: false, door: 'two_way', has_login: false, has_device_login: false, has_logout: false }, 'GEMINI_API_KEY'),
      ];
      const agySess = {
        session_id: 'agy-s1', plugin: 'agy', action: 'device_login', effective_action: 'device_login',
        state: 'awaiting_code', command: 'agy login --no-browser',
        started_at_ms: now, updated_at_ms: now, expires_at_ms: now + 60000,
        message: 'Open the sign-in link, then paste the one-time authorization code.',
        challenge: { verification_url: 'https://auth.example.com/o/oauth2/v2/auth?state=ST1', callback_mode: 'oob_code', remaining_attempts: 3 },
      };
      const jsonRes = (b, status = 200) => new Response(JSON.stringify(b), { status, headers: { 'content-type': 'application/json' } });
      const client = createImpClient({
        baseUrl: location.origin,
        fetch: async (input, init) => {
          const u = new URL(String(input), location.origin).pathname;
          const m = (init?.method || 'GET').toUpperCase();
          if (u === '/api/plugins/setup') return jsonRes({ plugins });
          if (u === '/api/plugins/agy/setup/auth' && m === 'POST') {
            return jsonRes({ ok: true, plugin: 'agy', session: agySess });
          }
          if (u === '/api/plugins/agy/setup/auth' && m === 'GET') {
            return jsonRes({ ok: true, plugin: 'agy', session: agySess });
          }
          if (u === '/api/plugins/muse/setup/auth' && m === 'POST') {
            return jsonRes({
              ok: false, plugin: 'muse',
              session: {
                session_id: 'muse-s1', plugin: 'muse', action: 'login', effective_action: 'login',
                state: 'failed', command: 'muse login', exit_code: 1,
                started_at_ms: now, updated_at_ms: now, finished_at_ms: now, expires_at_ms: now + 60000,
                message: 'CLI login exited with status 1: Error: OAuth consent cancelled by user',
                guidance: 'Retry sign-in and finish approving in your browser, or run \`muse login\` directly in a terminal.',
                output_lines: ['Opening browser for Muse OAuth...', 'Error: OAuth consent cancelled by user'],
              },
            });
          }
          if (u.startsWith('/api/plugins/') && u.endsWith('/setup/auth/cancel')) return jsonRes({ ok: true });
          return jsonRes({}, 404);
        },
      });
      const snap = { file: { path: '/tmp/config.toml', exists: true, writable: true, baseHash: 'bh-1', overrideCount: 0 }, pendingRestartKeys: [], allowRestart: true, unmodeledSections: [], sections: [] };
      const ac = new AbortController();
      window.__t7620Ac = ac;
      const mounted = mountWorkbenchSettings(document.getElementById('host'), {
        api: {
          ...createHttpDeviceAuthApi(client),
          getSettings: async () => snap,
          getRawSettings: async () => ({ path: '/tmp/config.toml', content: '', baseHash: 'bh-1', exists: true }),
          patchSettings: async () => ({ ok: true, snapshot: snap, changedPaths: [], requiresRestart: [] }),
          requestRestart: async () => true,
        },
        snapshot: signal(snap), query: signal(''), modifiedOnly: signal(false),
        section: signal('providers'), offline: signal(false),
        setQuery: () => {}, setModifiedOnly: () => {}, onSnapshotCommitted: () => {},
        signal: ac.signal,
      });
      await mounted.refreshProviders();
      const wait = async (fn, lbl) => {
        const dl = Date.now() + 5000;
        while (Date.now() < dl) { const v = fn(); if (v) return v; await new Promise((r) => setTimeout(r, 20)); }
        throw new Error('timeout: ' + lbl);
      };
      await wait(() => document.querySelectorAll('article[data-provider]').length === 7, '7 cards');
      for (const p of plugins) {
        document.querySelector('article[data-provider="' + p.plugin + '"] [data-action="toggle-provider-guide"]')?.click();
      }
      await wait(() => document.querySelector('article[data-provider="agy"] [data-action="cli-device-login"]'), 'agy guide');
      const card = (id) => document.querySelector('article[data-provider="' + id + '"]');
      const agyDevLabel = card('agy').querySelector('[data-action="cli-device-login"]').textContent;
      const ocHasSignIn = Boolean(card('opencode').querySelector('[data-action="cli-sign-in"]'));
      const ocTermHint = card('opencode').querySelector('[data-part="terminal-auth-hint"]')?.textContent || '';
      const ocHasVerify = Boolean(card('opencode').querySelector('[data-action="verify-cli"]'));
      const allTextBefore = [...document.querySelectorAll('article[data-provider]')].map((e) => e.textContent || '').join(' ');

      // Click AGY No-browser sign-in -> opens OOB challenge directly (0 confirm gates) with
      // visible paste input + Complete Sign-In button accepting raw code or full callback URL.
      card('agy').querySelector('[data-action="cli-device-login"]').click();
      const gatesAfterAgy = document.querySelectorAll('imp-confirm-gate[open]').length;
      const cbInp = await wait(() => card('agy').querySelector('[data-part="auth-callback-input"]'), 'agy oob input');
      const cbBtn = card('agy').querySelector('[data-action="submit-auth-callback"]');
      const inpRect = cbInp.getBoundingClientRect();
      const btnRect = cbBtn?.getBoundingClientRect() || { width: 0, height: 0 };
      cbInp.inputElement.value = '4/0AbCdEfGhIjKlMnOp';
      cbInp.inputElement.dispatchEvent(new Event('input', { bubbles: true }));
      const rawCodeValid = card('agy').querySelector('[data-part="auth-callback-hint"]')?.dataset?.valid;
      cbInp.inputElement.value = 'https://auth.example.com/callback?code=4%2F0AbCdEfGhIj&state=ST1';
      cbInp.inputElement.dispatchEvent(new Event('input', { bubbles: true }));
      const cbValid = card('agy').querySelector('[data-part="auth-callback-hint"]')?.dataset?.valid;

      // Click Muse Sign in -> surfaces exit-1 stderr diagnostic, guidance & extra output_lines.
      card('muse').querySelector('[data-action="cli-sign-in"]').click();
      const museNotice = await wait(() => card('muse').querySelector('[data-part="auth-notice"]'), 'muse notice');
      const museOut = card('muse').querySelector('[data-part="auth-output"]')?.textContent || '';
      card('agy').scrollIntoView({ block: 'start' });
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      return {
        agyDevLabel, ocHasSignIn, ocTermHint, ocHasVerify, gatesAfterAgy, rawCodeValid, cbValid,
        cbInpVisible: inpRect.width > 0 && inpRect.height > 0,
        cbBtnVisible: btnRect.width > 0 && btnRect.height > 0,
        cbBtnLabel: cbBtn?.textContent || '',
        hasOneWayBefore: /one[-_ ]?way|irreversible/i.test(allTextBefore),
        hasOneWayAfter: /one[-_ ]?way|irreversible/i.test([...document.querySelectorAll('article[data-provider]')].map((e) => e.textContent || '').join(' ')),
        museNoticeText: museNotice.textContent || '',
        museOut,
      };
    })()`);

    assert.equal(audit['agyDevLabel'], 'No-browser sign-in');
    assert.equal(audit['ocHasSignIn'], false, 'opencode requires_terminal must hide piped Sign in button');
    assert.ok(String(audit['ocTermHint']).includes('interactive terminal'));
    assert.equal(audit['ocHasVerify'], true);
    assert.equal(audit['gatesAfterAgy'], 0, 'AGY sign-in must not open a one-way confirm gate');
    assert.equal(audit['cbInpVisible'], true, 'AGY OOB paste input must be visibly rendered');
    assert.equal(audit['cbBtnVisible'], true, 'AGY OOB submit button must be visibly rendered');
    assert.equal(audit['cbBtnLabel'], 'Complete Sign-In');
    assert.equal(audit['rawCodeValid'], 'true', 'raw authorization code must validate in OOB mode');
    assert.equal(audit['cbValid'], 'true', 'hosted https:// callback URL must validate in OOB mode');
    assert.equal(audit['hasOneWayBefore'], false);
    assert.equal(audit['hasOneWayAfter'], false);
    assert.ok(String(audit['museNoticeText']).includes('OAuth consent cancelled by user'));
    assert.ok(String(audit['museNoticeText']).includes('Retry sign-in'));
    assert.ok(String(audit['museOut']).includes('Opening browser for Muse OAuth...'));

    if (SHOT_DIR) {
      const sh = await cdp.send('Page.captureScreenshot', { format: 'png' });
      writeFileSync(join(SHOT_DIR, 'after_agy_oob_and_opencode.png'), Buffer.from(String(sh['data']), 'base64'));
    }
    await cdp.evalJs(`window.__t7620Ac.abort();`);
    assert.deepEqual(await cdp.evalJs<string[]>('window.__cspViolations'), []);
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  });

  it('task-7688: sibling Active default sync on disable, binary error diagnostics, API-only delete copy, and honest first-run onboarding', async () => {
    pageErrors.length = 0;
    consoleErrors.length = 0;
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await cdp.send('Page.navigate', { url: origin });
    await cdp.evalJs(`new Promise((r, j) => {
      const t = setTimeout(() => j(new Error('boot timeout')), 15000);
      const tick = () => window.__ready ? (clearTimeout(t), r(true)) : setTimeout(tick, 20);
      tick();
    })`);

    const res = await cdp.evalJs<Record<string, unknown>>(`(async () => {
      const { mountProviderOnboarding, mountFirstRunOnboardingSheet } = await import('@plugin/workbench/provider_onboarding.js');
      localStorage.clear();
      const host = document.getElementById('host');
      host.replaceChildren();
      const sec = document.createElement('section');
      host.append(sec);
      const ac = new AbortController();
      window.__t7688Ac = ac;
      const wait = async (fn, lbl) => {
        const dl = Date.now() + 5000;
        while (Date.now() < dl) { const v = fn(); if (v) return v; await new Promise((r) => setTimeout(r, 20)); }
        throw new Error('timeout: ' + lbl);
      };

      const plugins = [
        {
          plugin: 'claude', display_name: 'Claude', sort_order: 10, enabled: true, has_setup: true,
          is_harness_provider: true, state: 'ready', summary: 'Ready', credential_mode: 'auto',
          effective_access: 'cli_login', both_configured: false,
          cli_access: { declared: true, authenticated: true, has_login: true, login_cmd: ['claude', 'auth', 'login'] },
          api_access: { declared: true, configured: false, has_stored_key: false },
          binaries: [{ name: 'Claude CLI', binary: 'claude', state: 'ready', detected_version: '2.1.12' }],
          secrets: [{ key: 'ANTHROPIC_API_KEY', label: 'Anthropic API key', present: false, optional: true }],
          models_exposed: true,
          models: [{ id: 'claude/sonnet', label: 'Claude Sonnet', source: 'builtin', is_default: true, is_active_default: true }],
        },
        {
          plugin: 'codex', display_name: 'Codex', sort_order: 20, enabled: true, has_setup: true,
          is_harness_provider: true, state: 'error', summary: 'Unexpected codex binary',
          credential_mode: 'auto', effective_access: 'unconfigured', both_configured: false,
          cli_access: { declared: true, authenticated: false, has_login: true, login_cmd: ['codex', 'login'] },
          api_access: { declared: true, configured: false, has_stored_key: false },
          binaries: [{
            name: 'Codex CLI', binary: 'codex', state: 'error',
            diagnostic: 'Found /usr/bin/codex, but --version did not match OpenAI Codex CLI.',
            install_recipes: [{ id: 'npm', label: 'npm', manager: 'npm', command: 'npm i -g @openai/codex', prerequisite_present: true }],
          }],
          secrets: [{ key: 'OPENAI_API_KEY', label: 'OpenAI API key', present: false, optional: true }],
        },
        {
          plugin: 'gemini', display_name: 'Gemini', sort_order: 30, enabled: true, has_setup: true,
          is_harness_provider: true, state: 'ready', summary: 'Ready',
          credential_mode: 'auto', effective_access: 'api_key', both_configured: false,
          cli_access: { declared: false, authenticated: false },
          api_access: { declared: true, configured: true, has_stored_key: true },
          binaries: [],
          secrets: [{ key: 'GEMINI_API_KEY', label: 'Gemini API key', present: true, backend: 'vault', fingerprint: 'sha256:abcd' }],
          models_exposed: true,
          models: [{ id: 'gemini/gemini-2.5-flash', label: 'Gemini 2.5 Flash', source: 'builtin', is_default: true }],
        },
        {
          plugin: 'acp', display_name: 'Generic ACP', sort_order: 70, enabled: true, has_setup: true,
          is_harness_provider: true, state: 'error', summary: 'Invalid ACP command',
          credential_mode: 'auto', effective_access: 'unconfigured', both_configured: false,
          cli_access: { declared: false, authenticated: false },
          api_access: { declared: false, configured: false, has_stored_key: false },
          custom_command: { command: '/tmp/not-exec-acp' },
          binaries: [{ name: 'Custom ACP', binary: '/tmp/not-exec-acp', state: 'error', diagnostic: '/tmp/not-exec-acp is not executable.' }],
          secrets: [],
        },
      ];
      let listCalls = 0;
      const mounted = mountProviderOnboarding(sec, {
        api: {
          listSetup: async () => { listCalls += 1; return { plugins: structuredClone(plugins) }; },
          putSecret: async () => ({ ok: true }),
          deleteSecret: async (p, k) => {
            const g = plugins.find((x) => x.plugin === p);
            const next = {
              ...g, state: 'needs_secret', summary: 'Add GEMINI_API_KEY to enable Gemini.', effective_access: 'unconfigured',
              api_access: { declared: true, configured: false, has_stored_key: false },
              secrets: [{ key: k, label: 'Gemini API key', present: false }],
              models_exposed: false,
              models: [{ id: 'gemini/gemini-2.5-flash', label: 'Gemini 2.5 Flash', source: 'builtin', is_default: true }],
            };
            return { ok: true, plugin: p, key: k, setup: next };
          },
          verifySetup: async () => ({ ok: true, plugin: 'gemini', status: 'verified', latency_ms: 1, message: 'ok' }),
          togglePlugin: async () => undefined,
        },
        getFilter: () => ({ query: '', modifiedOnly: false, section: 'providers' }),
        isOffline: () => false,
        setEnabled: async (p, enabled) => {
          const cur = plugins.find((x) => x.plugin === p);
          const next = { ...cur, enabled, models: (cur.models ?? []).map(({ is_active_default, ...m }) => m) };
          // Use colon form to also verify plugin:slug normalization on sibling sync.
          return { ok: true, plugin: p, enabled, activation: 'hot_reloaded', active_default_model: 'gemini:gemini-2.5-flash', setup: next };
        },
        signal: ac.signal,
      });
      await mounted.refresh();
      await wait(() => sec.querySelector('[data-provider="acp"]'), 'cards mounted');

      for (const p of ['codex', 'gemini', 'acp']) {
        const card = sec.querySelector('[data-provider="' + p + '"]');
        if (!card.querySelector('[data-part="provider-guide"]')) {
          card.querySelector('[data-action="toggle-provider-guide"]').click();
        }
      }
      await wait(() => sec.querySelector('[data-provider="acp"] [data-part="acp-command-status"]'), 'acp open');
      const acpBadge = sec.querySelector('[data-provider="acp"] [data-part="acp-command-status"]').textContent.trim();
      const acpDiag = sec.querySelector('[data-provider="acp"] [data-part="acp-command-diagnostic"]')?.textContent?.trim() ?? '';
      const codexDiag = sec.querySelector('[data-provider="codex"] [data-part="binary-diagnostic"]')?.textContent?.trim() ?? '';

      // Disable claude -> gemini receives Active default badge live without re-calling listSetup.
      const callsBefore = listCalls;
      const clSw = sec.querySelector('[data-provider="claude"] imp-switch[data-action="toggle-provider"]');
      clSw.checked = false;
      clSw.dispatchEvent(new CustomEvent('imp-change', { bubbles: true }));
      const gemBadgeEl = await wait(() => {
        const el = sec.querySelector('[data-provider="gemini"] [data-part="provider-model-default"]');
        return el && el.textContent.includes('Active default') ? el : null;
      }, 'gemini active default');
      const gemActiveBadge = gemBadgeEl.textContent.trim();
      const callsAfter = listCalls;

      // Open Gemini delete-key confirm gate (confirmed via trusted CDP mouse click below).
      sec.querySelector('[data-provider="gemini"] [data-action="delete-secret"]').click();
      const gateEl = await wait(() => document.querySelector('imp-confirm-gate[open]'), 'gemini delete gate');
      const gateText = gateEl.textContent.trim();

      let failEnableOnce = false;
      window.__t7688OpenOnboarding = async () => {
        const obPlugins = [
          {
            plugin: 'claude', display_name: 'Claude', sort_order: 10, enabled: false, has_setup: true, is_harness_provider: true,
            state: 'needs_binary', summary: 'Install claude CLI',
            cli_access: { declared: true, authenticated: false },
            api_access: { declared: true, configured: true, has_env_key: true, has_stored_key: false },
            effective_access: 'api_key',
            binaries: [{ name: 'Claude CLI', binary: 'claude', state: 'needs_binary' }],
            secrets: [{ key: 'ANTHROPIC_API_KEY', present: true, backend: 'environment' }],
          },
          {
            plugin: 'gemini', display_name: 'Gemini', sort_order: 30, enabled: false, has_setup: true, is_harness_provider: true,
            state: 'needs_secret', summary: 'Add key',
            cli_access: { declared: false, authenticated: false },
            api_access: { declared: true, configured: false, has_stored_key: false },
            effective_access: 'unconfigured',
            binaries: [],
            secrets: [{ key: 'GEMINI_API_KEY', present: false }],
          },
          {
            plugin: 'acp', display_name: 'Generic ACP', sort_order: 70, enabled: false, has_setup: true, is_harness_provider: true,
            state: 'needs_binary', summary: 'Configure command',
            custom_command: {},
            binaries: [],
            secrets: [],
          },
        ];
        const ob = mountFirstRunOnboardingSheet(document.body, {
          api: {
            listSetup: async () => ({ plugins: structuredClone(obPlugins) }),
            putSecret: async (p, req) => {
              if (!failEnableOnce) throw new Error('upstream echoed ' + req.value);
              return { ok: true, plugin: p, key: req.key, setup: { ...obPlugins[1], enabled: false, state: 'ready', effective_access: 'api_key', api_access: { declared: true, configured: true, has_stored_key: true }, secrets: [{ key: 'GEMINI_API_KEY', present: true }] } };
            },
            verifySetup: async () => failEnableOnce
              ? { ok: true, plugin: 'gemini', status: 'verified', latency_ms: 1, message: 'ok' }
              : { ok: false, plugin: 'gemini', status: 'key_rejected', latency_ms: 1, message: 'bad' },
            togglePlugin: async (p, enabled) => (failEnableOnce && p === 'gemini')
              ? { ok: false, plugin: p, enabled: false }
              : { ok: true, plugin: p, enabled },
          },
          signal: ac.signal,
        });
        ob.open();
        const sh = await wait(() => document.querySelector('[data-part="first-run-onboarding-sheet"] [data-provider="claude"]') && document.querySelector('[data-part="first-run-onboarding-sheet"]'), 'ob sheet');
        const clBefore = sh.querySelector('[data-provider="claude"]').textContent;
        const acpBefore = sh.querySelector('[data-provider="acp"]').textContent;
        sh.querySelector('[data-action="onboarding-use-detected"][data-provider="claude"]').click();
        const noticeEl = await wait(() => sh.querySelector('imp-callout'), 'ob notice');
        const useNotice = noticeEl.textContent.trim();
        const clAfter = sh.querySelector('[data-provider="claude"]').textContent;
        const clHasUseBtn = Boolean(sh.querySelector('[data-action="onboarding-use-detected"][data-provider="claude"]'));
        const clHasAddBtn = Boolean(sh.querySelector('[data-action="onboarding-select-provider"][data-provider="claude"]'));
        return { clBefore, acpBefore, useNotice, clAfter, clHasUseBtn, clHasAddBtn };
      };

      window.__t7688TestSecretRedact = async () => {
        const sh = document.querySelector('[data-part="first-run-onboarding-sheet"]');
        sh.querySelector('[data-action="onboarding-select-provider"][data-provider="gemini"]').click();
        const inp = await wait(() => sh.querySelector('[data-part="onboarding-key-input"]'), 'key inp');
        const secret = 'AIzaLeakSentinel7688XYZ';
        inp.value = secret;
        inp.dispatchEvent(new CustomEvent('imp-input', { bubbles: true }));
        sh.querySelector('[data-action="onboarding-save-key"][data-provider="gemini"]').click();
        const errEl = await wait(() => {
          const c = sh.querySelector('imp-callout');
          return c && c.textContent.includes('upstream echoed') ? c : null;
        }, 'redact notice');
        const redactText = errEl.textContent.trim();
        const leaked = sh.textContent.includes(secret);
        failEnableOnce = true;
        const inp2 = await wait(() => sh.querySelector('[data-part="onboarding-key-input"]'), 'key inp 2');
        inp2.value = 'AIzaValidTestKey7688';
        inp2.dispatchEvent(new CustomEvent('imp-input', { bubbles: true }));
        sh.querySelector('[data-action="onboarding-save-key"][data-provider="gemini"]').click();
        const warnEl = await wait(() => {
          const c = sh.querySelector('imp-callout');
          return c && !c.textContent.includes('upstream echoed') ? c : null;
        }, 'enable-failed notice');
        return { text: redactText, leaked, enableFailText: warnEl.textContent.trim() };
      };

      return { acpBadge, acpDiag, codexDiag, gemActiveBadge, callsBefore, callsAfter, gateText };
    })()`);

    assert.equal(res['acpBadge'], 'Invalid binary');
    assert.equal(res['acpDiag'], '/tmp/not-exec-acp is not executable.');
    assert.ok(String(res['codexDiag']).includes('did not match OpenAI Codex CLI'));
    assert.equal(res['gemActiveBadge'], 'Active default');
    assert.equal(res['callsAfter'], res['callsBefore'], 'sibling Active default must sync without extra listSetup');
    assert.ok(!String(res['gateText']).includes('CLI sign-in'), `unexpected CLI copy in Gemini confirm gate: ${res['gateText']}`);

    const confirmPt = await cdp.evalJs<{ x: number; y: number }>(`(async () => {
      const el = document.querySelector('imp-confirm-gate[open] [data-part="confirm"]');
      el.scrollIntoView({ block: 'center', inline: 'center' });
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const r = el.getBoundingClientRect();
      return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
    })()`);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: confirmPt.x, y: confirmPt.y });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: confirmPt.x, y: confirmPt.y, button: 'left', clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: confirmPt.x, y: confirmPt.y, button: 'left', clickCount: 1 });
    const gemDeleteNotice = await cdp.evalJs<string>(`(async () => {
      const dl = Date.now() + 5000;
      while (Date.now() < dl) {
        const el = document.querySelector('[data-provider="gemini"] [data-part="secret-notice"]');
        if (el) return el.textContent.trim();
        await new Promise((r) => setTimeout(r, 20));
      }
      throw new Error('timeout: gemini delete notice');
    })()`);
    assert.equal(gemDeleteNotice, 'Deleted GEMINI_API_KEY.');

    for (const [w, h, mobile, theme] of [
      [1440, 900, false, 'dark'],
      [1440, 900, false, 'light'],
      [390, 844, true, 'dark'],
      [390, 844, true, 'light'],
    ] as const) {
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 1, mobile });
      await cdp.evalJs(`(async () => {
        document.documentElement.dataset.theme = '${theme === 'dark' ? 'terminal-one-dark' : 'warm-paper'}';
        document.documentElement.dataset.scheme = '${theme}';
        for (const b of document.querySelectorAll('imp-toast button, .imp-toast button, [aria-label="Dismiss notification"]')) b.click();
        await new Promise((r) => setTimeout(r, 240));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      })()`);
      const ov = await cdp.evalJs<number>('document.documentElement.scrollWidth - document.documentElement.clientWidth');
      assert.ok(ov <= 0, `providers overflow ${ov}px at ${w}x${h} ${theme}`);
      if (SHOT_DIR) {
        const sh = await cdp.send('Page.captureScreenshot', { format: 'png' });
        writeFileSync(join(SHOT_DIR, `t7688_providers_${w}x${h}_${theme}.png`), Buffer.from(String(sh['data']), 'base64'));
      }
    }

    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    const obRes = await cdp.evalJs<Record<string, unknown>>('window.__t7688OpenOnboarding()');
    assert.ok(String(obRes['clBefore']).includes('Detected') && String(obRes['clBefore']).includes('Needs CLI'));
    assert.ok(String(obRes['acpBefore']).includes('Needs command'));
    assert.ok(String(obRes['useNotice']).includes('finish setup in Settings') && String(obRes['useNotice']).includes('Needs CLI'));
    assert.ok(!String(obRes['clAfter']).includes('Connected'), 'needs_binary must never show Connected');
    assert.equal(obRes['clHasUseBtn'], false);
    assert.equal(obRes['clHasAddBtn'], false);

    for (const [w, h, mobile, theme] of [
      [1440, 900, false, 'dark'],
      [1440, 900, false, 'light'],
      [390, 844, true, 'dark'],
      [390, 844, true, 'light'],
    ] as const) {
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 1, mobile });
      await cdp.evalJs(`(async () => {
        document.documentElement.dataset.theme = '${theme === 'dark' ? 'terminal-one-dark' : 'warm-paper'}';
        document.documentElement.dataset.scheme = '${theme}';
        for (const b of document.querySelectorAll('imp-toast button, .imp-toast button, [aria-label="Dismiss notification"]')) b.click();
        await new Promise((r) => setTimeout(r, 240));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      })()`);
      const ov = await cdp.evalJs<number>('document.documentElement.scrollWidth - document.documentElement.clientWidth');
      assert.ok(ov <= 0, `onboarding overflow ${ov}px at ${w}x${h} ${theme}`);
      if (SHOT_DIR) {
        const sh = await cdp.send('Page.captureScreenshot', { format: 'png' });
        writeFileSync(join(SHOT_DIR, `t7688_onboarding_${w}x${h}_${theme}.png`), Buffer.from(String(sh['data']), 'base64'));
      }
    }

    const redRes = await cdp.evalJs<{ text: string; leaked: boolean; enableFailText: string }>('window.__t7688TestSecretRedact()');
    assert.equal(redRes.leaked, false, 'onboarding error must never echo raw API key');
    assert.ok(redRes.text.includes('[REDACTED]'));
    assert.ok(redRes.enableFailText.includes('Finish setup in Settings'), redRes.enableFailText);
    assert.equal(redRes.enableFailText.includes('connected and verified'), false);

    await cdp.evalJs(`window.__t7688Ac.abort();`);
    assert.deepEqual(await cdp.evalJs<string[]>('window.__cspViolations'), []);
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  });

  it('task-7701: Grok (xAI) renders API-key-only in Settings, Onboarding, and Add agent model picker with zero CLI copy or secret echo', async () => {
    pageErrors.length = 0;
    consoleErrors.length = 0;
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await cdp.send('Page.navigate', { url: origin });
    await cdp.evalJs(`new Promise((r, j) => {
      const t = setTimeout(() => j(new Error('boot timeout')), 15000);
      const tick = () => window.__ready ? (clearTimeout(t), r(true)) : setTimeout(tick, 20);
      tick();
    })`);

    const shootMatrix = async (tag: string, scrollSel?: string): Promise<void> => {
      for (const [w, h, mobile, theme] of [
        [1440, 900, false, 'dark'],
        [1440, 900, false, 'light'],
        [390, 844, true, 'dark'],
        [390, 844, true, 'light'],
      ] as const) {
        await cdp.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 1, mobile });
        await cdp.evalJs(`(async () => {
          document.documentElement.dataset.theme = '${theme === 'dark' ? 'terminal-one-dark' : 'warm-paper'}';
          document.documentElement.dataset.scheme = '${theme}';
          for (const b of document.querySelectorAll('imp-toast button, .imp-toast button, [aria-label="Dismiss notification"]')) b.click();
          ${scrollSel ? `const el = document.querySelector(${JSON.stringify(scrollSel)}); if (el) el.scrollIntoView({ block: 'start', inline: 'nearest' });` : ''}
          const openSel = document.querySelector('imp-dialog[open] imp-select[data-field="model"]');
          if (openSel && openSel.open) {
            openSel.open = false;
            await new Promise((r) => requestAnimationFrame(r));
            openSel.open = true;
          }
          await new Promise((r) => setTimeout(r, 200));
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        })()`);
        const ov = await cdp.evalJs<number>('document.documentElement.scrollWidth - document.documentElement.clientWidth');
        assert.ok(ov <= 0, `${tag} overflow ${ov}px at ${w}x${h} ${theme}`);
        if (SHOT_DIR) {
          const sh = await cdp.send('Page.captureScreenshot', { format: 'png' });
          writeFileSync(join(SHOT_DIR, `t7701_${tag}_${w}x${h}_${theme}.png`), Buffer.from(String(sh['data']), 'base64'));
        }
      }
    };

    const settingsRes = await cdp.evalJs<Record<string, unknown>>(`(async () => {
      const { mountProviderOnboarding, mountFirstRunOnboardingSheet } = await import('@plugin/workbench/provider_onboarding.js');
      const { createAgentCrudController, createHttpAgentsApi, EMPTY_MODEL_CATALOG } = await import('@plugin/swarm/agent_crud.js');
      const { buildModelCatalogPayload } = await import('@plugin/swarm/brief_sources.js');
      localStorage.clear();
      const host = document.getElementById('host');
      host.replaceChildren();
      const sec = document.createElement('section');
      host.append(sec);
      const ac = new AbortController();
      const wait = async (fn, lbl) => {
        const dl = Date.now() + 6000;
        while (Date.now() < dl) { const v = fn(); if (v) return v; await new Promise((r) => setTimeout(r, 20)); }
        throw new Error('timeout: ' + lbl);
      };

      const st = {
        enabled: false,
        hasKey: false,
        fp: 'key_fp8:7701abcd',
        activeDefault: 'grok/grok-4.7',
        models: [
          { id: 'grok/grok-4.7', label: 'Grok 4.7', source: 'builtin', enabled: true, is_default: true, is_active_default: false },
          { id: 'grok/grok-4.6', label: 'Grok 4.6', source: 'builtin', enabled: true },
          { id: 'grok/grok-4.5', label: 'Grok 4.5', source: 'builtin', enabled: true },
          { id: 'grok/grok-4.3', label: 'Grok 4.3', source: 'builtin', enabled: true },
          { id: 'grok/grok-4.20-reasoning', label: 'Grok 4.20 Reasoning', source: 'builtin', enabled: true },
          { id: 'grok/grok-4.20-non-reasoning', label: 'Grok 4.20 Non-Reasoning', source: 'builtin', enabled: true },
        ],
      };
      const mkGrok = () => ({
        plugin: 'grok',
        display_name: 'Grok (xAI)',
        sort_order: 35,
        enabled: st.enabled,
        default_enabled: false,
        has_setup: true,
        is_harness_provider: true,
        state: st.hasKey ? 'ready' : 'needs_secret',
        summary: st.hasKey ? 'Ready' : 'Add XAI_API_KEY to use Grok (xAI).',
        credential_mode: 'auto',
        effective_access: st.hasKey ? 'api_key' : 'unconfigured',
        both_configured: false,
        cli_access: { declared: false, authenticated: false },
        api_access: {
          declared: true,
          configured: st.hasKey,
          configured_keys: st.hasKey ? ['XAI_API_KEY'] : [],
          backends: st.hasKey ? ['vault'] : [],
          has_stored_key: st.hasKey,
          has_env_key: false,
        },
        binaries: [],
        secrets: [{
          key: 'XAI_API_KEY',
          label: 'xAI API Key',
          env_var: 'XAI_API_KEY',
          optional: false,
          present: st.hasKey,
          ...(st.hasKey ? { backend: 'vault', fingerprint: st.fp } : {}),
          placeholder: 'xai-...',
          key_prefix: 'xai-',
          format_hint: 'Starts with xai- with no spaces or quotes.',
          help_url: 'https://console.x.ai/team/default/api-keys',
          find_instructions: 'Sign in to the xAI Console, open API Keys, click Create API key, and copy the generated key.',
          update_instructions: 'Create a new key in the xAI Console and save it here or via imp secret set XAI_API_KEY --pkg grok.',
          validate: { kind: 'http_get', url: 'https://api.x.ai/v1/models', header: 'Authorization: Bearer' },
        }],
        onboarding: {
          docs_url: 'https://docs.grok.com/developers/quickstart',
          last_verified: '2026-12-30',
          freshness: { status: 'fresh', last_verified: '2026-12-30', age_days: 0, max_age_days: 90 },
          auto_detected: { already_authenticated: st.hasKey, can_override_key: st.hasKey },
          steps: [
            { id: 'detect', kind: 'detect', title: 'Check for an existing xAI API key (API-only)', body: 'API-only provider.', status: st.hasKey ? 'complete' : 'info' },
            { id: 'secret', kind: 'secret', secret_key: 'XAI_API_KEY', title: 'Get and save your xAI API key', body: 'Create a key in the xAI Console.', url: 'https://console.x.ai/team/default/api-keys', url_label: 'Open xAI Console API keys', status: st.hasKey ? 'complete' : 'action_required' },
            { id: 'verify', kind: 'verify', title: 'Verify and enable', body: 'Verify XAI_API_KEY and enable Grok (xAI).', status: st.hasKey && st.enabled ? 'complete' : 'pending' },
          ],
        },
        models_exposed: st.enabled && st.hasKey,
        models: st.models.map((m) => ({
          ...m,
          is_default: m.id === st.activeDefault,
          is_active_default: st.enabled && st.hasKey && m.id === st.activeDefault,
        })),
      });
      const mkStub = (plugin, display_name, sort_order, secretKey) => ({
        plugin, display_name, sort_order, enabled: false, default_enabled: false,
        has_setup: true, is_harness_provider: true, state: 'needs_secret', summary: 'Not configured',
        credential_mode: 'auto', effective_access: 'unconfigured', both_configured: false,
        cli_access: { declared: plugin !== 'gemini', authenticated: false },
        api_access: { declared: true, configured: false, has_stored_key: false },
        binaries: [],
        secrets: [{ key: secretKey, label: secretKey, present: false }],
        models_exposed: false,
        models: [],
      });
      const allPlugins = () => [
        mkStub('acp', 'Generic ACP', 70, 'GEMINI_API_KEY'),
        mkStub('muse', 'Muse', 60, 'META_API_KEY'),
        mkStub('opencode', 'OpenCode', 50, 'OPENAI_API_KEY'),
        mkStub('agy', 'AGY', 40, 'GEMINI_API_KEY'),
        mkGrok(),
        mkStub('gemini', 'Gemini', 30, 'GEMINI_API_KEY'),
        mkStub('codex', 'Codex', 20, 'OPENAI_API_KEY'),
        mkStub('claude', 'Claude', 10, 'ANTHROPIC_API_KEY'),
      ];

      const mounted = mountProviderOnboarding(sec, {
        api: {
          listSetup: async () => ({ plugins: allPlugins() }),
          putSecret: async (p, body) => {
            st.hasKey = true;
            const warn = !String(body.value).startsWith('xai-') ? 'Starts with xai- with no spaces or quotes.' : undefined;
            return { ok: true, plugin: p, key: body.key, ...(warn ? { format_warning: warn } : {}), setup: mkGrok() };
          },
          deleteSecret: async (p, k) => {
            st.hasKey = false;
            return { ok: true, plugin: p, key: k, setup: mkGrok() };
          },
          verifySetup: async (p) => ({
            ok: true, plugin: p, status: 'verified', http_status: 200, latency_ms: 42,
            message: 'Connection verified for XAI_API_KEY (HTTP 200).',
            secret_key: 'XAI_API_KEY', setup: mkGrok(),
          }),
          updateModels: async (p, body) => {
            if (body.action === 'refresh') {
              if (!st.models.some((m) => m.id === 'grok/grok-4.20-multi-agent')) {
                st.models.push({ id: 'grok/grok-4.20-multi-agent', label: 'Grok 4.20 Multi-Agent', source: 'discovered', enabled: true });
              }
              return { ok: true, plugin: p, action: 'refresh', discovered_count: 1, note: 'Discovered 1 models from provider API.', setup: mkGrok() };
            }
            if (body.action === 'add') {
              const id = String(body.model).startsWith('grok/') ? String(body.model) : 'grok/' + body.model;
              st.models.push({ id, label: String(body.model), source: 'custom', enabled: true });
              return { ok: true, plugin: p, action: 'add', model: id, setup: mkGrok() };
            }
            if (body.action === 'set_default') {
              st.activeDefault = String(body.model);
              return { ok: true, plugin: p, action: 'set_default', model: st.activeDefault, active_default_model: st.activeDefault, setup: mkGrok() };
            }
            if (body.action === 'toggle') {
              const item = st.models.find((m) => m.id === body.model);
              if (item) item.enabled = body.enabled !== false;
              return { ok: true, plugin: p, action: 'toggle', model: body.model, active_default_model: st.activeDefault, setup: mkGrok() };
            }
            return { ok: true, plugin: p, action: body.action, setup: mkGrok() };
          },
          togglePlugin: async () => undefined,
        },
        getFilter: () => ({ query: '', modifiedOnly: false, section: 'providers' }),
        isOffline: () => false,
        setEnabled: async (p, enabled) => {
          st.enabled = enabled;
          return { ok: true, plugin: p, enabled, activation: 'hot_reloaded', active_default_model: st.enabled && st.hasKey ? st.activeDefault : undefined, setup: mkGrok() };
        },
        signal: ac.signal,
      });
      await mounted.refresh();
      await wait(() => sec.querySelectorAll('article[data-provider]').length === 8, '8 provider cards');
      const cardOrder = [...sec.querySelectorAll('article[data-provider]')].map((c) => [
        c.dataset.provider,
        c.querySelector('h4')?.textContent?.trim() ?? '',
      ]);
      const card = () => sec.querySelector('article[data-provider="grok"]');
      card().querySelector('imp-switch[data-action="toggle-provider"]').click();
      await wait(() => card().dataset.enabled === 'true' && card().querySelector('[data-part="provider-guide"]'), 'grok enabled + guide');

      // Check xai- format hint on non-matching input, then save valid key & verify.
      const badKey = 'wrong-prefix-7701-secret';
      const goodKey = 'xai-' + 'cdp-valid-secret-7701-xyz';
      const inp = card().querySelector('imp-input[data-secret="1"]');
      inp.value = badKey;
      inp.dispatchEvent(new CustomEvent('imp-input', { bubbles: true }));
      const hintText = card().querySelector('[data-part="format-hint"]')?.textContent?.trim() ?? '';
      inp.value = goodKey;
      inp.dispatchEvent(new CustomEvent('imp-input', { bubbles: true }));
      card().querySelector('[data-action="save-secret"]').click();
      await wait(() => card().querySelector('[data-action="update-key"]'), 'grok key saved');
      card().querySelector('[data-action="verify-provider"]').click();
      await wait(() => card().querySelector('[data-part="verify-receipt"][data-status="verified"]'), 'grok verified');

      // Refresh + add custom model.
      card().querySelector('[data-action="refresh-provider-models"]').click();
      await wait(() => card().querySelector('[data-part="provider-model-row"][data-model-id="grok/grok-4.20-multi-agent"]'), 'grok refreshed');
      const addInp = card().querySelector('imp-input[data-part="add-model-input"]');
      addInp.value = 'grok-4.7-latest';
      addInp.dispatchEvent(new CustomEvent('imp-input', { bubbles: true }));
      card().querySelector('[data-action="add-provider-model"]').click();
      await wait(() => card().querySelector('[data-part="provider-model-row"][data-model-id="grok/grok-4.7-latest"]'), 'grok custom added');

      const cardText = card().textContent ?? '';
      const hasCliTrack = Boolean(card().querySelector('[data-part="cli-track"], [data-action="auth-login"]'));
      const activeBadge = card().querySelector('[data-part="provider-model-default"]')?.textContent?.trim() ?? '';
      const modelIds = [...card().querySelectorAll('[data-part="provider-model-row"]')].map((r) => r.dataset.modelId);

      // Prepare Add agent modal controller wired through real createHttpAgentsApi + buildModelCatalogPayload.
      const agentsApi = createHttpAgentsApi({
        fetch: async (u) => {
          const path = String(u);
          if (path.includes('/api/models/catalog')) {
            const nodes = allPlugins().map((b) => ({
              id: 'plugin_setup:' + b.plugin,
              owner: 'agent:lead',
              body: b.plugin === 'gemini'
                ? {
                    ...b,
                    enabled: true,
                    state: 'ready',
                    models_exposed: true,
                    models: [{ id: 'gemini/gemini-2.5-flash', label: 'Gemini 2.5 Flash', source: 'builtin', enabled: true, is_default: true }],
                  }
                : b,
            }));
            return new Response(JSON.stringify({ ok: true, ...buildModelCatalogPayload([], [], nodes) }), {
              status: 200,
              headers: { 'content-type': 'application/json' },
            });
          }
          return new Response(JSON.stringify({ ok: true, agents: [], agent_types: [] }), {
            status: 200,
            headers: { 'content-type': 'application/json' },
          });
        },
        cache: null,
        getStoreId: () => 'default',
      });
      let catalog = EMPTY_MODEL_CATALOG;
      const refreshCatalog = async () => {
        const res = await agentsApi.getModelCatalog();
        if (res.ok) catalog = res.data;
        return catalog;
      };
      const crud = createAgentCrudController(document, ac.signal, {
        api: agentsApi,
        getCatalog: () => catalog,
        refreshCatalog,
        getExistingIds: () => [],
        getStoreId: () => 'default',
        onUpserted: () => {},
        onDeleted: () => {},
        onInspect: () => {},
        onMention: () => {},
        onOpenQuota: () => {},
        onOpenProviders: () => {},
      });
      for (const el of crud.elements) host.appendChild(el);

      window.__t7701 = {
        ac,
        wait,
        goodKey,
        openAgentPicker: async () => {
          crud.openCreate();
          const dlg = await wait(() => {
            const d = document.querySelector('imp-dialog[data-part="agent-form-dialog"]');
            return d && d.open ? d : null;
          }, 'agent dlg open');
          const sel = dlg.querySelector('imp-select[data-field="model"]');
          await wait(() => sel.dataset.emptyCatalog === 'false' && sel.options.length >= 1, 'grok models in picker');
          sel.value = 'grok/grok-4.7';
          sel.open = true;
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          return {
            groups: sel.options.filter((e) => Array.isArray(e.options)).map((g) => ({
              label: g.label,
              values: g.options.map((o) => o.value),
            })),
            hasBadText: /\\b(?:NaN|undefined)\\b/.test(dlg.textContent ?? ''),
          };
        },
        closeAgentPicker: () => {
          const dlg = document.querySelector('imp-dialog[data-part="agent-form-dialog"]');
          if (dlg) {
            const sel = dlg.querySelector('imp-select[data-field="model"]');
            if (sel) sel.open = false;
            dlg.open = false;
          }
        },
        openDeleteGate: async () => {
          card().querySelector('[data-action="delete-secret"]').click();
          const gate = await wait(() => document.querySelector('imp-confirm-gate[open]'), 'grok delete gate');
          return gate.textContent?.trim() ?? '';
        },
        openOnboarding: async () => {
          const ob = mountFirstRunOnboardingSheet(document.body, {
            api: {
              listSetup: async () => ({ plugins: allPlugins() }),
              putSecret: async (_p, req) => { throw new Error('xAI rejected ' + req.value); },
              verifySetup: async () => ({ ok: false, plugin: 'grok', status: 'key_rejected', latency_ms: 1, message: 'rejected' }),
              togglePlugin: async (p, enabled) => ({ ok: true, plugin: p, enabled }),
            },
            signal: ac.signal,
          });
          ob.open();
          const sh = await wait(() => document.querySelector('[data-part="first-run-onboarding-sheet"] [data-provider="grok"]') && document.querySelector('[data-part="first-run-onboarding-sheet"]'), 'grok ob sheet');
          const rowText = sh.querySelector('[data-provider="grok"]').textContent?.trim() ?? '';
          const order = [...sh.querySelectorAll('[data-provider]')].map((el) => el.dataset.provider).filter((v, i, a) => a.indexOf(v) === i);
          return { rowText, order, hasBadText: /\\b(?:NaN|undefined)\\b/.test(sh.textContent ?? '') };
        },
        testOnboardingRedact: async () => {
          const sh = document.querySelector('[data-part="first-run-onboarding-sheet"]');
          sh.querySelector('[data-action="onboarding-select-provider"][data-provider="grok"]').click();
          const kInp = await wait(() => sh.querySelector('[data-part="onboarding-key-input"]'), 'ob key inp');
          const leak = 'xai-' + 'LeakSentinel7701Secret';
          kInp.value = leak;
          kInp.dispatchEvent(new CustomEvent('imp-input', { bubbles: true }));
          sh.querySelector('[data-action="onboarding-save-key"][data-provider="grok"]').click();
          const errEl = await wait(() => {
            const c = sh.querySelector('imp-callout');
            return c && c.textContent.includes('xAI rejected') ? c : null;
          }, 'ob redact callout');
          return { text: errEl.textContent.trim(), leaked: (sh.textContent ?? '').includes(leak) };
        },
      };

      return {
        cardOrder,
        hintText,
        hasCliTrack,
        activeBadge,
        modelIds,
        leaked: cardText.includes(goodKey) || cardText.includes(badKey),
        hasBadText: /\\b(?:NaN|undefined)\\b/.test(cardText),
      };
    })()`);

    assert.deepEqual(settingsRes['cardOrder'], [
      ['claude', 'Claude'],
      ['codex', 'Codex'],
      ['gemini', 'Gemini'],
      ['grok', 'Grok (xAI)'],
      ['agy', 'AGY'],
      ['opencode', 'OpenCode'],
      ['muse', 'Muse'],
      ['acp', 'Generic ACP'],
    ]);
    assert.ok(String(settingsRes['hintText']).includes('xai-'), String(settingsRes['hintText']));
    assert.equal(settingsRes['hasCliTrack'], false, 'Grok must not render a CLI track');
    assert.equal(settingsRes['activeBadge'], 'Active default');
    assert.equal(settingsRes['leaked'], false, 'Grok card must never echo XAI_API_KEY');
    assert.equal(settingsRes['hasBadText'], false, 'Grok card must have zero NaN/undefined');
    assert.ok((settingsRes['modelIds'] as string[]).includes('grok/grok-4.7'));
    assert.ok((settingsRes['modelIds'] as string[]).includes('grok/grok-4.20-multi-agent'));
    assert.ok((settingsRes['modelIds'] as string[]).includes('grok/grok-4.7-latest'));

    await shootMatrix('settings', 'article[data-provider="grok"]');

    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    const pickerRes = await cdp.evalJs<{ groups: Array<{ label: string; values: string[] }>; hasBadText: boolean }>('window.__t7701.openAgentPicker()');
    assert.equal(pickerRes.hasBadText, false);
    const grokGroup = pickerRes.groups.find((g) => g.label.includes('Grok (xAI)'));
    assert.ok(grokGroup, `expected Grok (xAI) group in ${JSON.stringify(pickerRes.groups)}`);
    assert.ok(grokGroup.values.includes('grok/grok-4.7'));
    assert.ok(grokGroup.values.includes('grok/grok-4.7-latest'));

    await shootMatrix('agent_picker');
    await cdp.evalJs('window.__t7701.closeAgentPicker()');

    // API-key-only secret delete confirm gate & notice omit "CLI sign-in unchanged.".
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    const gateText = await cdp.evalJs<string>('window.__t7701.openDeleteGate()');
    assert.ok(!gateText.includes('CLI sign-in'), `unexpected CLI copy in Grok confirm gate: ${gateText}`);
    const confirmPt = await cdp.evalJs<{ x: number; y: number }>(`(async () => {
      const el = document.querySelector('imp-confirm-gate[open] [data-part="confirm"]');
      el.scrollIntoView({ block: 'center', inline: 'center' });
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const r = el.getBoundingClientRect();
      return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
    })()`);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: confirmPt.x, y: confirmPt.y });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: confirmPt.x, y: confirmPt.y, button: 'left', clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: confirmPt.x, y: confirmPt.y, button: 'left', clickCount: 1 });
    const delNotice = await cdp.evalJs<string>(`(async () => {
      const el = await window.__t7701.wait(() => document.querySelector('[data-provider="grok"] [data-part="secret-notice"]'), 'grok delete notice');
      return el.textContent.trim();
    })()`);
    assert.equal(delNotice, 'Deleted XAI_API_KEY.');

    // First-run onboarding sheet shows Grok (xAI) in sort order and redacts echoed keys.
    const obRes = await cdp.evalJs<{ rowText: string; order: string[]; hasBadText: boolean }>('window.__t7701.openOnboarding()');
    assert.ok(obRes.rowText.includes('Grok (xAI)'), obRes.rowText);
    assert.equal(obRes.hasBadText, false);
    assert.ok(obRes.order.indexOf('gemini') < obRes.order.indexOf('grok') && obRes.order.indexOf('grok') < obRes.order.indexOf('agy'), JSON.stringify(obRes.order));

    await shootMatrix('onboarding');

    const redRes = await cdp.evalJs<{ text: string; leaked: boolean }>('window.__t7701.testOnboardingRedact()');
    assert.equal(redRes.leaked, false, 'onboarding must never echo raw XAI_API_KEY');
    assert.ok(redRes.text.includes('[REDACTED]'), redRes.text);

    await cdp.evalJs('window.__t7701.ac.abort();');
    assert.deepEqual(await cdp.evalJs<string[]>('window.__cspViolations'), []);
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  });
});
