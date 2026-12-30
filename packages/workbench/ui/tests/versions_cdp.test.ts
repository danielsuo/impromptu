// Headless-Chrome CDP verification for Settings Versions & Updates above Providers
// across 375x812, 443x862, 1024x768, and 1440x900 (LTR/RTL, dark/light, strict CSP).

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const UI_DIR = join(REPO_ROOT, 'clients', 'web');
const WB_UI_DIR = join(REPO_ROOT, 'packages', 'workbench', 'ui');
const WB_DIST_DIR = join(WB_UI_DIR, 'dist');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const SHOT_DIR = process.env['IMP_SAVE_SCREENSHOTS'] ?? '';
const CHROME = findChromeBin();
const SKIP_CDP = !CHROME && !REQUIRE_CDP ? 'Chrome binary unavailable (set IMP_REQUIRE_CDP=1 to fail closed)' : false;
const NONCE = 'imp-cdp-nonce-versions';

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
<html lang="en" data-theme="terminal-one-dark" data-scheme="dark" data-contrast="normal" dir="ltr">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="imp-ui-build-id" content="1111222233334444">
<meta name="imp-asset-manifest" content="1111222233334444">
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
import * as settingsMod from '@plugin/workbench/settings.js';
import * as versionsMod from '@plugin/workbench/versions.js';
window.__cspViolations = [];
document.addEventListener('securitypolicyviolation', (e) => {
  window.__cspViolations.push(e.violatedDirective + ':' + e.blockedURI);
});
window.__mod = { signal, createImpClient, settingsMod, versionsMod };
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

describe('Settings Versions & Updates CDP', { skip: SKIP_CDP }, () => {
  let srv: Server;
  let origin = '';
  let chr: ChildProcess;
  let tmpDir = '';
  let cdp: Cdp;
  const pageErrors: string[] = [];
  const consoleErrors: string[] = [];

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required when IMP_REQUIRE_CDP=1');
    if (SHOT_DIR) mkdirSync(SHOT_DIR, { recursive: true });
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

    tmpDir = mkdtempSync(join(resolveTmpParent(), 'imp-ver-cdp-'));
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
      const t = setTimeout(() => rej(new Error(`Chrome startup timed out: ${buf}`)), 20_000);
      chr.stderr?.on('data', (c) => {
        buf += String(c);
        const m = /DevTools listening on (ws:\/\/\S+)/.exec(buf);
        if (m) { clearTimeout(t); res(m[1]!); }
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
      if (m.id !== undefined) {
        const p = pending.get(m.id);
        if (!p) return;
        pending.delete(m.id);
        if (m.error) p.rej(new Error(m.error.message ?? 'CDP error'));
        else p.res(m.result ?? {});
      } else if (m.method === 'Runtime.exceptionThrown') {
        pageErrors.push(JSON.stringify(m.params?.['exceptionDetails'] ?? m.params));
      } else if (m.method === 'Runtime.consoleAPICalled' && m.params?.['type'] === 'error') {
        consoleErrors.push(JSON.stringify(m.params['args']));
      }
    });
    const send = (method: string, params: Record<string, unknown> = {}): Promise<Record<string, unknown>> =>
      new Promise((res, rej) => {
        const id = ++seq;
        pending.set(id, { res, rej });
        ws.send(JSON.stringify({ id, method, params }));
      });
    const evalJs = async <T>(expr: string): Promise<T> => {
      const r = await send('Runtime.evaluate', { expression: expr, awaitPromise: true, returnByValue: true });
      if (r['exceptionDetails']) throw new Error(JSON.stringify(r['exceptionDetails']));
      return (r['result'] as { value: T }).value;
    };
    cdp = { send, evalJs, close: () => ws.close() };
    await Promise.all([send('Page.enable'), send('Runtime.enable')]);
  });

  after(async () => {
    cdp?.close();
    if (chr && chr.exitCode === null) {
      chr.kill('SIGTERM');
      await Promise.race([new Promise((r) => chr.once('exit', r)), new Promise((r) => setTimeout(r, 1500))]);
      if (chr.exitCode === null) chr.kill('SIGKILL');
    }
    if (srv) await new Promise<void>((r) => srv.close(() => r()));
    if (tmpDir) rmSync(tmpDir, { recursive: true, force: true });
  });

  it('renders directly above Providers with zero-CLS hydration, drift/update/plugin/filter/offline/read-only flows, and responsive density', async () => {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await cdp.send('Page.navigate', { url: `${origin}/` });
    const deadline = Date.now() + 10_000;
    let ready = false;
    while (Date.now() < deadline) {
      ready = await cdp.evalJs<boolean>('Boolean(window.__ready)').catch(() => false);
      if (ready) break;
      await new Promise((r) => setTimeout(r, 50));
    }
    assert.equal(ready, true, `harness failed to load versions.js: ${pageErrors.join(' | ')}`);

    const flow = await cdp.evalJs<Record<string, unknown>>(`(async () => {
      const { signal, createImpClient, settingsMod, versionsMod } = window.__mod;
      settingsMod.bindVersionsModule(versionsMod);

      const waitFor = (fn, label) => new Promise((res, rej) => {
        const t = setTimeout(() => rej(new Error('timeout: ' + label)), 5000);
        const tick = () => { const v = fn(); if (v) { clearTimeout(t); res(v); } else setTimeout(tick, 15); };
        tick();
      });
      const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

      let releaseFirstGet = null;
      let releaseCheck = null;
      const state = {
        getCalls: 0,
        checkCalls: 0,
        reloadCalls: 0,
        payload: {
          build_id: '0.0.1-1111222233334444',
          server_version: '0.0.1',
          server_update: {
            configured: true,
            available: false,
            status: 'up_to_date',
            current_version: 'rev/100',
            available_version: 'rev/100',
            channel: 'stable',
            can_check: true,
            can_apply: false,
          },
          ui_version: '1111222233334444',
          ui_build_id: '1111222233334444',
          asset_manifest_hash: '1111222233334444',
          read_only: false,
          plugins: [
            { name: 'alpha', label: 'Alpha Notes', enabled: true, source: 'config', version: '1.0.0', available_version: null, update_available: false, status: 'up_to_date', registered: true },
            { name: 'beta', enabled: false, source: 'builtin', version: '0.4.0', available_version: null, update_available: false, status: 'unconfigured', registered: false },
            { name: 'gamma', enabled: true, source: 'builtin', version: '0.2.0', available_version: null, update_available: false, status: 'unconfigured', registered: false },
          ],
        },
      };
      const jsonResp = (obj, status = 200) =>
        new Response(JSON.stringify(obj), { status, headers: { 'content-type': 'application/json' } });

      const client = createImpClient({
        fetch: async (input, init) => {
          const url = new URL(String(input), location.origin).pathname;
          const method = init?.method ?? 'GET';
          if (url === '/api/version' && method === 'GET') {
            state.getCalls += 1;
            if (state.getCalls === 1) await new Promise((r) => { releaseFirstGet = r; });
            return jsonResp(state.payload);
          }
          if (url === '/api/update/check' && method === 'POST') {
            state.checkCalls += 1;
            if (releaseCheck === 'arm') await new Promise((r) => { releaseCheck = r; });
            return jsonResp({ ok: true });
          }
          if (url === '/api/plugins/setup' && method === 'GET') {
            return jsonResp({
              plugins: [{
                plugin: 'sample-provider',
                enabled: false,
                default_enabled: false,
                is_harness_provider: true,
                has_setup: true,
                state: 'ready',
                badge: 'Ready',
                summary: 'Ready.',
                onboarding: { auto_detected: { already_authenticated: false, binaries_ready: true }, steps: [] },
              }],
              secret_store: { default_backend: 'vault' },
            });
          }
          if (url === '/api/hello') return jsonResp({ capabilities: [] });
          return jsonResp({ error: 'not found' }, 404);
        },
      });

      const snap = signal({
        file: { path: '/tmp/config.toml', exists: true, writable: true, baseHash: 'h1', overrideCount: 0 },
        pendingRestartKeys: [],
        allowRestart: true,
        unmodeledSections: [],
        sections: [{
          id: 'ui',
          category: 'appearance',
          title: 'Appearance',
          order: 0,
          fields: [{
            path: 'ui.theme',
            key: 'theme',
            title: 'Theme',
            description: 'Active theme.',
            owner: { kind: 'core', id: 'ui' },
            tags: [],
            control: 'string',
            defaultValue: 'terminal-one-dark',
            effectiveValue: 'terminal-one-dark',
            source: 'default',
            modified: false,
            locked: false,
            reload: 'hot',
            pendingRestart: false,
            schema: { type: 'string' },
          }],
        }],
      });
      const q = signal(''), modOnly = signal(false), sec = signal('');
      const offline = signal(false), updateAvail = signal(null);
      const swState = signal({ phase: 'ready', uiVersion: '1111222233334444' });
      const ac = new AbortController();

      const mounted = settingsMod.mountWorkbenchSettings(document.getElementById('host'), {
        api: {
          ...settingsMod.createHttpDeviceAuthApi(client),
          getSettings: async () => snap.peek(),
          getRawSettings: async () => ({ path: '/tmp/config.toml', content: '', baseHash: 'h1', exists: true }),
          patchSettings: async () => ({ ok: true, snapshot: snap.peek(), changedPaths: [], requiresRestart: [] }),
          requestRestart: async () => true,
        },
        snapshot: snap,
        query: q,
        modifiedOnly: modOnly,
        section: sec,
        offline,
        versions: {
          ...versionsMod.createHttpVersionsApi(client),
          getLoadedUiVersion: () => '1111222233334444',
          updateAvailable: updateAvail,
          swState,
          reloadUi: async () => { state.reloadCalls += 1; },
        },
        setQuery: (v) => { q.value = v; },
        setModifiedOnly: (v) => { modOnly.value = v; },
        setSection: (v) => { sec.value = v; },
        onSnapshotCommitted: () => {},
        signal: ac.signal,
      });
      const verSec = document.querySelector('[data-part="versions-updates"]');
      const provSec = document.querySelector('[data-part="provider-onboarding"]');
      const verBtn = document.querySelector('[data-disc-key="cat:versions"]');
      const verPanel = document.getElementById(verBtn.getAttribute('aria-controls'));
      const immediatelyAbove = verSec?.nextElementSibling === provSec;
      await raf2();
      // Collapsed by default with 0 version rows and 0 /api/version GETs (even on background refreshVersions).
      await mounted.refreshVersions();
      const initialCollapsed = {
        visible: !verSec.hidden,
        expanded: verBtn.getAttribute('aria-expanded'),
        panelHidden: verPanel.hidden,
        rows: verSec.querySelectorAll('imp-row').length,
        getCalls: state.getCalls,
        hasCategoryAttr: verSec.hasAttribute('data-category'),
      };

      // Expanding mounts synchronously (pre-bound module); concurrent refreshVersions coalesces into 1 GET.
      verBtn.click();
      const syncMountedOnExpand = Boolean(verSec.querySelector('[data-part="version-server"]'));
      const dupPromise = mounted.refreshVersions();
      await mounted.refreshProviders();
      await raf2();

      const hasCategoryAttrAfterMount = verSec.hasAttribute('data-category');
      const beforeH = verSec.getBoundingClientRect().height;
      const beforeProvTop = provSec.getBoundingClientRect().top;
      const srvRowBefore = verSec.querySelector('[data-part="version-server"]');
      const uiRowBefore = verSec.querySelector('[data-part="version-ui"]');

      let cls = 0;
      const po = new PerformanceObserver((list) => {
        for (const e of list.getEntries()) if (!e.hadRecentInput) cls += e.value;
      });
      po.observe({ type: 'layout-shift', buffered: false });

      releaseFirstGet();
      await dupPromise;
      await waitFor(() => verSec.querySelector('[data-part="version-server-badge"]')?.textContent === 'Up to date', 'initial hydrate');
      await raf2();
      const afterH = verSec.getBoundingClientRect().height;
      const afterProvTop = provSec.getBoundingClientRect().top;
      const getCallsAfterInit = state.getCalls;

      // Lazy collapsed plugins: 0 plugin rows mounted before opening disclosure; Reload truly hidden when aligned.
      const disc = verSec.querySelector('[data-part="version-plugins-disclosure"]');
      const discOpenInit = disc.open;
      const lazyRowsInit = verSec.querySelectorAll('[data-plugin]').length;
      const reloadBtn = verSec.querySelector('[data-action="reload-ui-version"]');
      const reloadInitDisplay = getComputedStyle(reloadBtn).display;
      const reloadInitW = reloadBtn.getBoundingClientRect().width;

      // Live SW/hot-reload update signal flips UI to Update available in place (preserveDom, 0px row shift).
      updateAvail.value = '5555666677778888';
      await raf2();
      const uiDriftBadge = verSec.querySelector('[data-part="version-ui-badge"]').textContent;
      const uiDriftSub = verSec.querySelector('[data-part="version-ui"] [data-part="subtitle"]').textContent;
      const reloadDriftDisplay = getComputedStyle(reloadBtn).display;
      const reloadDriftW = reloadBtn.getBoundingClientRect().width;
      const afterDriftH = verSec.getBoundingClientRect().height;
      const sameRows = verSec.querySelector('[data-part="version-server"]') === srvRowBefore
        && verSec.querySelector('[data-part="version-ui"]') === uiRowBefore;
      po.disconnect();

      // Click Reload -> 0ms working feedback & invokes reloadUi.
      reloadBtn.click();
      await waitFor(() => state.reloadCalls === 1, 'reload called');

      // Check for updates with server update + plugin update + morphing <imp-toast>.
      state.payload = {
        ...state.payload,
        server_update: {
          configured: true,
          available: true,
          status: 'update_available',
          current_version: 'rev/100',
          available_version: 'rev/108',
          summary: 'Faster startup',
          channel: 'stable',
          can_check: true,
          can_apply: false,
        },
        ui_version: '5555666677778888',
        ui_build_id: '5555666677778888',
        plugins: [
          { name: 'alpha', label: 'Alpha Notes', enabled: true, source: 'config', version: '1.0.0', available_version: '1.3.0', update_available: true, status: 'update_available', summary: 'New shortcuts', release_url: 'https://example.com/alpha/1.3.0', registered: true },
          { name: 'beta', enabled: false, source: 'builtin', version: '0.4.0', available_version: null, update_available: false, status: 'unconfigured', registered: false },
          { name: 'gamma', enabled: true, source: 'builtin', version: '0.2.0', available_version: null, update_available: false, status: 'up_to_date', release_url: 'javascript:alert(1)', registered: true },
        ],
      };
      releaseCheck = 'arm';
      const checkBtn = verSec.querySelector('[data-action="check-updates"]');
      checkBtn.click();
      const busyImmediate = checkBtn.getAttribute('aria-busy') === 'true';
      const workingToast = [...document.querySelectorAll('imp-toast')].find((t) => !t.dismissed && t.message.includes('Checking'));
      const workingTone = workingToast?.tone ?? null;
      await waitFor(() => typeof releaseCheck === 'function', 'check armed');
      releaseCheck();
      await waitFor(() => checkBtn.getAttribute('aria-busy') !== 'true', 'check settled');
      await raf2();
      const morphedSameToast = Boolean(workingToast && workingToast.message.includes('3 updates available'));
      const srvUpdBadge = verSec.querySelector('[data-part="version-server-badge"]').textContent;
      const srvUpdSub = verSec.querySelector('[data-part="version-server"] [data-part="subtitle"]').textContent;
      const surfacedAlpha = verSec.querySelector('[data-part="version-plugin-updates"] [data-plugin="alpha"]');
      const alphaLink = surfacedAlpha?.querySelector('a[data-part="release-link"]');
      const alphaLinkInfo = alphaLink ? { href: alphaLink.href, rel: alphaLink.rel, target: alphaLink.target } : null;

      // Expand collapsed disclosure -> shows disabled beta + up-to-date gamma (no unsafe link).
      disc.querySelector('[data-part="trigger"]').click();
      await waitFor(() => disc.open && verSec.querySelector('[data-plugin="beta"]'), 'disclosure open');
      const betaBadge = verSec.querySelector('[data-plugin="beta"] imp-badge')?.textContent;
      const gammaBadge = verSec.querySelector('[data-plugin="gamma"] imp-badge')?.textContent;
      const gammaHasLink = Boolean(verSec.querySelector('[data-plugin="gamma"] a'));
      disc.querySelector('[data-part="trigger"]').click();
      await waitFor(() => !disc.open, 'disclosure closed');

      // Filters: ?q=gamma auto-expands L1 & L2, clearing restores prior user state; ?section=versions hides empty card; modifiedOnly hides.
      q.value = 'gamma';
      await raf2();
      const qGammaOpen = disc.open && !verSec.hidden && verSec.querySelector('[data-part="version-server"]').hidden;
      q.value = 'no-match-zzz';
      await raf2();
      const qMissHidden = verSec.hidden && getComputedStyle(verSec).display === 'none';
      q.value = '';
      await raf2();
      const qClearRestoredClosed = !disc.open && !verSec.hidden && verBtn.getAttribute('aria-expanded') === 'true';
      verBtn.click();
      await raf2();
      const statusCueEl = verBtn.querySelector('[data-part="disc-status"]');
      const collapsedCues = {
        expanded: verBtn.getAttribute('aria-expanded'),
        panelHidden: verPanel.hidden,
        status: statusCueEl?.textContent ?? null,
        tone: statusCueEl?.dataset.tone ?? null,
        count: verBtn.querySelector('[data-part="disc-count"]')?.textContent ?? null,
      };
      q.value = 'gamma';
      await raf2();
      const qGammaExpandedL1 = verBtn.getAttribute('aria-expanded') === 'true' && !verPanel.hidden && disc.open;
      q.value = '';
      await raf2();
      const qClearRestoredL1Closed = verBtn.getAttribute('aria-expanded') === 'false' && verPanel.hidden;
      sec.value = 'versions';
      await raf2();
      const contentEl = document.querySelector('.imp-wb-settings-body > div.imp-wb-settings-cat');
      const secVersionsOk = !verSec.hidden && verBtn.getAttribute('aria-expanded') === 'true' && provSec.hidden && contentEl.hidden;
      sec.value = 'providers';
      await raf2();
      const secProvidersHidden = verSec.hidden;
      sec.value = '';
      await raf2();
      const secClearRestoredL1Closed = verBtn.getAttribute('aria-expanded') === 'false' && verPanel.hidden;
      verBtn.click();
      await raf2();
      const reopenDiscClosed = verBtn.getAttribute('aria-expanded') === 'true' && !disc.open;
      modOnly.value = true;
      await raf2();
      const modOnlyHidden = verSec.hidden;
      modOnly.value = false;
      await raf2();

      // Read-only device skips POST /api/update/check on manual check.
      state.payload = { ...state.payload, read_only: true, server_update: { ...state.payload.server_update, can_check: false } };
      await mounted.refreshVersions();
      const checksBeforeRo = state.checkCalls;
      const roAttr = verSec.dataset.readOnly;
      checkBtn.click();
      await waitFor(() => checkBtn.getAttribute('aria-busy') !== 'true', 'ro check done');
      const checksAfterRo = state.checkCalls;

      // Offline honesty: gates Check for updates and Reload; marks staged SW update as ready on reconnect.
      offline.value = true;
      await raf2();
      const offCheckDisabled = checkBtn.disabled;
      const offSrvBadge = verSec.querySelector('[data-part="version-server-badge"]').textContent;
      const offReloadUnstagedDisabled = reloadBtn.disabled;
      const offReloadUnstagedTitle = reloadBtn.title;
      swState.value = { phase: 'ready', uiVersion: '5555666677778888' };
      await raf2();
      const offReloadStagedDisabled = reloadBtn.disabled;
      const offReloadStagedTitle = reloadBtn.title;
      offline.value = false;
      state.payload = { ...state.payload, read_only: false, server_update: { ...state.payload.server_update, can_check: true } };
      await mounted.refreshVersions();
      await raf2();
      const onReloadEnabled = !reloadBtn.disabled;
      const discBadgeText = verSec.querySelector('[data-part="version-plugins-badge"]')?.textContent;

      window.__verCtx = { verSec, provSec, disc, ac, state, mounted, updateAvail };
      return {
        initialCollapsed, syncMountedOnExpand, hasCategoryAttrAfterMount,
        immediatelyAbove,
        beforeH, afterH, afterDriftH,
        provTopDelta: +(afterProvTop - beforeProvTop).toFixed(2),
        cls: +cls.toFixed(4),
        getCallsAfterInit,
        discOpenInit, lazyRowsInit,
        reloadInitDisplay, reloadInitW, reloadDriftDisplay, reloadDriftW,
        uiDriftBadge, uiDriftSub, sameRows,
        busyImmediate, workingTone, morphedSameToast,
        srvUpdBadge, srvUpdSub, alphaLinkInfo,
        betaBadge, gammaBadge, gammaHasLink,
        qGammaOpen, qMissHidden, qClearRestoredClosed,
        collapsedCues, qGammaExpandedL1, qClearRestoredL1Closed,
        secVersionsOk, secProvidersHidden, secClearRestoredL1Closed, reopenDiscClosed, modOnlyHidden,
        roAttr, checksBeforeRo, checksAfterRo,
        offCheckDisabled, offSrvBadge, offReloadUnstagedDisabled, offReloadUnstagedTitle,
        offReloadStagedDisabled, offReloadStagedTitle, onReloadEnabled, discBadgeText,
        visualAbove: verSec.getBoundingClientRect().bottom <= provSec.getBoundingClientRect().top,
      };
    })()`);

    assert.deepEqual(flow['initialCollapsed'], {
      visible: true,
      expanded: 'false',
      panelHidden: true,
      rows: 0,
      getCalls: 0,
      hasCategoryAttr: false,
    }, 'Versions & Updates starts collapsed and defers rows + GET /api/version');
    assert.equal(flow['syncMountedOnExpand'], true, 'pre-bound versions.js mounts synchronously on expand');
    assert.equal(flow['hasCategoryAttrAfterMount'], false, 'versionsSection does not shadow data-category="general"');
    assert.equal(flow['immediatelyAbove'], true, 'versionsSection immediately precedes providersSection');
    assert.equal(flow['visualAbove'], true, 'versionsSection renders visually above providersSection');
    assert.equal(flow['beforeH'], flow['afterH'], '0px height shift on /api/version hydration');
    assert.equal(flow['afterH'], flow['afterDriftH'], '0px height shift when UI Reload appears');
    assert.equal(flow['provTopDelta'], 0, '0px shift on Providers top');
    assert.ok((flow['cls'] as number) <= 0.01, `CLS <= 0.01, got ${String(flow['cls'])}`);
    assert.equal(flow['getCallsAfterInit'], 1, '0 duplicate /api/version GETs');
    assert.equal(flow['discOpenInit'], false, 'up-to-date plugins collapsed by default');
    assert.equal(flow['lazyRowsInit'], 0, '0 collapsed plugin rows mounted before expand');
    assert.equal(flow['reloadInitDisplay'], 'none', 'Reload must be display:none when UI is up to date');
    assert.equal(flow['reloadInitW'], 0, 'Reload must take 0px width when UI is up to date');
    assert.notEqual(flow['reloadDriftDisplay'], 'none', 'Reload becomes visible on UI drift');
    assert.ok((flow['reloadDriftW'] as number) > 0, 'Reload has non-zero width on UI drift');
    assert.equal(flow['uiDriftBadge'], 'Update available');
    assert.equal(flow['uiDriftSub'], '1111222233334444 \u2192 5555666677778888');
    assert.equal(flow['sameRows'], true, 'preserveDom keeps Server/UI <imp-row> identity');
    assert.equal(flow['busyImmediate'], true, '0ms aria-busy on Check for updates');
    assert.equal(flow['workingTone'], 'info', '0ms working toast opens with info tone');
    assert.equal(flow['morphedSameToast'], true, 'same <imp-toast> morphs in place on settle');
    assert.equal(flow['srvUpdBadge'], 'Update available');
    assert.match(String(flow['srvUpdSub']), /rev\/100 \u2192 rev\/108.*Faster startup/);
    assert.deepEqual(flow['alphaLinkInfo'], {
      href: 'https://example.com/alpha/1.3.0',
      rel: 'noopener noreferrer',
      target: '_blank',
    });
    assert.equal(flow['betaBadge'], 'Disabled');
    assert.equal(flow['gammaBadge'], 'Up to date');
    assert.equal(flow['gammaHasLink'], false, 'unsafe release_url omitted');
    assert.equal(flow['qGammaOpen'], true);
    assert.equal(flow['qMissHidden'], true);
    assert.equal(flow['qClearRestoredClosed'], true);
    assert.deepEqual(flow['collapsedCues'], {
      expanded: 'false',
      panelHidden: true,
      status: '3 updates',
      tone: 'warn',
      count: '5',
    });
    assert.equal(flow['qGammaExpandedL1'], true);
    assert.equal(flow['qClearRestoredL1Closed'], true);
    assert.equal(flow['secVersionsOk'], true);
    assert.equal(flow['secProvidersHidden'], true);
    assert.equal(flow['secClearRestoredL1Closed'], true);
    assert.equal(flow['reopenDiscClosed'], true);
    assert.equal(flow['modOnlyHidden'], true);
    assert.equal(flow['roAttr'], 'true');
    assert.equal(flow['checksAfterRo'], flow['checksBeforeRo'], 'read-only skips POST /api/update/check');
    assert.equal(flow['offCheckDisabled'], true);
    assert.equal(flow['offSrvBadge'], 'Offline');
    assert.equal(flow['offReloadUnstagedDisabled'], true);
    assert.equal(flow['offReloadUnstagedTitle'], 'Unavailable offline');
    assert.equal(flow['offReloadStagedDisabled'], true);
    assert.equal(flow['offReloadStagedTitle'], 'Staged; reconnect to reload');
    assert.equal(flow['onReloadEnabled'], true);
    assert.equal(flow['discBadgeText'], '1 update above');

    const matrix = [
      { name: 'm375_dark_ltr', width: 375, height: 812, mobile: true, theme: 'terminal-one-dark', scheme: 'dark', dir: 'ltr', maxRow: 56, expectCol: true },
      { name: 'm443_dark_ltr', width: 443, height: 862, mobile: true, theme: 'terminal-one-dark', scheme: 'dark', dir: 'ltr', maxRow: 56, expectCol: true },
      { name: 'm443_default_light_rtl', width: 443, height: 862, mobile: true, theme: 'default', scheme: 'light', dir: 'rtl', maxRow: 56, expectCol: true },
      { name: 't767_seam_coarse', width: 767, height: 1024, mobile: true, theme: 'terminal-one-dark', scheme: 'dark', dir: 'ltr', maxRow: 56, expectCol: true },
      { name: 't768_tablet_coarse', width: 768, height: 1024, mobile: true, theme: 'terminal-one-dark', scheme: 'dark', dir: 'ltr', maxRow: 44, expectCol: false },
      { name: 't1024c_coarse_ltr', width: 1024, height: 768, mobile: true, theme: 'default', scheme: 'dark', dir: 'ltr', maxRow: 44, expectCol: false },
      { name: 't1024f_fine_ltr', width: 1024, height: 768, mobile: false, theme: 'default', scheme: 'light', dir: 'ltr', maxRow: 40, expectCol: false },
      { name: 'd1440_dark_ltr', width: 1440, height: 900, mobile: false, theme: 'terminal-one-dark', scheme: 'dark', dir: 'ltr', maxRow: 40, expectCol: false },
      { name: 'd1440_default_dark', width: 1440, height: 900, mobile: false, theme: 'default', scheme: 'dark', dir: 'ltr', maxRow: 40, expectCol: false },
    ];
    for (const m of matrix) {
      await cdp.send('Emulation.setDeviceMetricsOverride', {
        width: m.width,
        height: m.height,
        deviceScaleFactor: 1,
        mobile: m.mobile,
      });
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: m.mobile });
      const metrics = await cdp.evalJs<{
        overflow: number;
        secOverflow: number;
        rowHeights: number[];
        rowBodyDir: string;
        badgeHeights: number[];
        minFontPx: number;
        smallHits: string[];
        overlaps: string[];
        leakedHidden: string[];
        primaryCount: number;
        titleLeft: number;
        btnLeft: number;
        contentRatio: number;
      }>(`(async () => {
        const de = document.documentElement;
        de.dataset.theme = ${JSON.stringify(m.theme)};
        de.dataset.scheme = ${JSON.stringify(m.scheme)};
        de.dir = ${JSON.stringify(m.dir)};
        const page = document.querySelector('.imp-wb-settings');
        page.scrollTop = 0;
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const sec = document.querySelector('[data-part="versions-updates"]');
        const head = document.querySelector('.imp-wb-settings-head');
        const rows = [...sec.querySelectorAll('imp-row')].filter((r) => r.getBoundingClientRect().height > 0);
        const badges = [...sec.querySelectorAll('imp-badge')].filter((b) => b.getBoundingClientRect().height > 0);
        const firstBody = rows[0]?.querySelector('[data-part="body"]');
        const rowBodyDir = firstBody ? getComputedStyle(firstBody).flexDirection : '';
        let minFontPx = 999;
        for (const el of sec.querySelectorAll('*')) {
          if (el.getBoundingClientRect().height <= 0) continue;
          const hasText = [...el.childNodes].some((n) => n.nodeType === 3 && n.textContent.trim().length > 0);
          if (!hasText) continue;
          minFontPx = Math.min(minFontPx, parseFloat(getComputedStyle(el).fontSize));
        }
        const smallHits = [];
        const hitRects = [];
        for (const el of sec.querySelectorAll('imp-button, button, a[href]')) {
          if (el.closest('[hidden]') || (el.tagName === 'BUTTON' && el.closest('imp-button'))) continue;
          const r = el.getBoundingClientRect();
          if (r.width === 0 && r.height === 0) continue;
          const lbl = el.dataset.action || el.dataset.part || el.tagName;
          hitRects.push({ lbl, r });
          if (r.width < 44 || r.height < 44) {
            smallHits.push(lbl + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
          }
        }
        const overlaps = [];
        for (let i = 0; i < hitRects.length; i++) {
          for (let j = i + 1; j < hitRects.length; j++) {
            const a = hitRects[i].r, b = hitRects[j].r;
            const ox = Math.min(a.right, b.right) - Math.max(a.left, b.left);
            const oy = Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top);
            if (ox > 1 && oy > 1) overlaps.push(hitRects[i].lbl + '<->' + hitRects[j].lbl);
          }
        }
        const leakedHidden = [...sec.querySelectorAll('[hidden]:not([hidden="until-found"])')]
          .filter((el) => getComputedStyle(el).display !== 'none')
          .map((el) => el.dataset.part || el.dataset.action || el.tagName);
        const primaryCount = [...sec.querySelectorAll('imp-button[variant="primary"]')]
          .filter((el) => el.getBoundingClientRect().height > 0).length;
        const titleRect = sec.querySelector('.imp-wb-disc-title').getBoundingClientRect();
        const btnRect = sec.querySelector('[data-action="check-updates"]').getBoundingClientRect();
        return {
          overflow: Math.max(de.scrollWidth - de.clientWidth, page.scrollWidth - page.clientWidth),
          secOverflow: sec.scrollWidth - sec.clientWidth,
          rowHeights: rows.map((r) => Math.round(r.getBoundingClientRect().height)),
          rowBodyDir,
          badgeHeights: badges.map((b) => Math.round(b.getBoundingClientRect().height)),
          minFontPx,
          smallHits,
          overlaps,
          leakedHidden,
          primaryCount,
          titleLeft: titleRect.left,
          btnLeft: btnRect.left,
          contentRatio: +((window.innerHeight - head.getBoundingClientRect().height) / window.innerHeight).toFixed(3),
        };
      })()`);
      assert.ok(metrics.overflow <= 0, `${m.name}: page overflow ${metrics.overflow}`);
      assert.ok(metrics.secOverflow <= 0, `${m.name}: section overflow ${metrics.secOverflow}`);
      assert.deepEqual(metrics.leakedHidden, [], `${m.name}: 0 leaked [hidden]`);
      assert.ok(metrics.primaryCount <= 1, `${m.name}: <= 1 primary CTA, got ${metrics.primaryCount}`);
      assert.equal(metrics.rowBodyDir, m.expectCol ? 'column' : 'row', `${m.name}: row body flex-direction`);
      for (const h of metrics.rowHeights) {
        assert.ok(h <= m.maxRow, `${m.name}: row height ${h} > ${m.maxRow} (${JSON.stringify(metrics.rowHeights)})`);
      }
      for (const bh of metrics.badgeHeights) {
        assert.ok(bh <= 24, `${m.name}: badge height ${bh} > 24`);
      }
      assert.ok(metrics.minFontPx >= 11, `${m.name}: font floor ${metrics.minFontPx} < 11`);
      if (m.mobile) {
        assert.deepEqual(metrics.smallHits, [], `${m.name}: coarse hit targets < 44px`);
        assert.deepEqual(metrics.overlaps, [], `${m.name}: coarse hit overlaps`);
        assert.ok(metrics.contentRatio >= 0.65, `${m.name}: content ratio ${metrics.contentRatio}`);
      } else {
        assert.ok(metrics.contentRatio >= 0.75, `${m.name}: content ratio ${metrics.contentRatio}`);
      }
      if (m.dir === 'rtl') {
        assert.ok(metrics.btnLeft < metrics.titleLeft, `${m.name}: RTL mirrors header action inline-end`);
      } else {
        assert.ok(metrics.titleLeft < metrics.btnLeft, `${m.name}: LTR places header action inline-end`);
      }
      if (SHOT_DIR && (m.name === 'm375_dark_ltr' || m.name === 'm443_dark_ltr' || m.name === 't768_tablet_coarse' || m.name === 't1024f_fine_ltr' || m.name === 'd1440_dark_ltr' || m.name === 'd1440_default_dark')) {
        await cdp.evalJs(`document.querySelectorAll('imp-toast').forEach((t) => t.remove())`);
        const shot = await cdp.send('Page.captureScreenshot', { format: 'png' });
        writeFileSync(join(SHOT_DIR, `versions_${m.name}.png`), Buffer.from(String(shot['data']), 'base64'));
      }
    }

    // EC1: 600px split-pane container at 1440x900 desktop triggers @container (max-inline-size: 40rem).
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    const split600 = await cdp.evalJs<{ rowBodyDir: string; secOv: number; rowH: number }>(`(async () => {
      const host = document.getElementById('host');
      const prev = host.style.inlineSize;
      host.style.inlineSize = '600px';
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const sec = document.querySelector('[data-part="versions-updates"]');
      const row = sec.querySelector('imp-row');
      const out = {
        rowBodyDir: getComputedStyle(row.querySelector('[data-part="body"]')).flexDirection,
        secOv: sec.scrollWidth - sec.clientWidth,
        rowH: Math.round(row.getBoundingClientRect().height),
      };
      host.style.inlineSize = prev;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      return out;
    })()`);
    assert.equal(split600.rowBodyDir, 'column', '600px split pane uses @container stacked row body');
    assert.ok(split600.secOv <= 0, `600px split pane overflow: ${split600.secOv}`);
    assert.ok(split600.rowH <= 56, `600px split pane row height ${split600.rowH} <= 56`);

    await cdp.evalJs('window.__verCtx.ac.abort()');
    assert.deepEqual(await cdp.evalJs<string[]>('window.__cspViolations'), []);
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  });
});
