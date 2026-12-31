// Headless CDP regression tests for instant frame-0 Settings, Providers & Paired Devices SWR,
// ETag/304 revalidation, mutation/SSE invalidation, offline cached read, <=100ms wipe, and
// 0 eager settings.js/provider_onboarding.js on cold non-settings boot (443x862, 375x812, 1440x900).

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import { type IncomingMessage, type Server, type ServerResponse, createServer as createHttpServer } from 'node:http';
import { type AddressInfo, createServer as createNetServer } from 'node:net';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const WB_UI = resolve(TEST_DIR, '..');
const REPO_ROOT = resolve(TEST_DIR, '../../../..');
const CHROME = findChromeBin();
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';

const MIME: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
};

interface CdpClient {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(event: string, fn: (params: Record<string, unknown>) => void): void;
  close(): void;
}

const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

function allocPort(): Promise<number> {
  return new Promise((res, rej) => {
    const s = createNetServer();
    s.on('error', rej);
    s.listen(0, '127.0.0.1', () => {
      const p = (s.address() as AddressInfo).port;
      s.close((e) => (e ? rej(e) : res(p)));
    });
  });
}

async function openCdp(wsUrl: string): Promise<CdpClient> {
  const ws = new WebSocket(wsUrl);
  await new Promise<void>((res, rej) => {
    ws.addEventListener('open', () => res(), { once: true });
    ws.addEventListener('error', (e) => rej(e), { once: true });
  });
  let seq = 0;
  const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
  const listeners = new Map<string, Array<(p: Record<string, unknown>) => void>>();
  ws.addEventListener('message', (ev) => {
    const msg = JSON.parse(String(ev.data)) as {
      id?: number;
      method?: string;
      params?: Record<string, unknown>;
      result?: Record<string, unknown>;
      error?: { message?: string };
    };
    if (typeof msg.id === 'number') {
      const slot = pending.get(msg.id);
      if (!slot) return;
      pending.delete(msg.id);
      if (msg.error) slot.rej(new Error(msg.error.message ?? 'CDP error'));
      else slot.res(msg.result ?? {});
    } else if (msg.method) {
      for (const fn of listeners.get(msg.method) ?? []) fn(msg.params ?? {});
    }
  });
  return {
    send(method, params = {}) {
      const id = ++seq;
      return new Promise((res, rej) => {
        pending.set(id, { res, rej });
        ws.send(JSON.stringify({ id, method, params }));
      });
    },
    on(event, fn) {
      const arr = listeners.get(event) ?? [];
      arr.push(fn);
      listeners.set(event, arr);
    },
    close() {
      try { ws.close(); } catch { /* ignore */ }
    },
  };
}

async function evalJs<T = unknown>(cdp: CdpClient, expression: string): Promise<T> {
  const out = await cdp.send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true });
  if (out['exceptionDetails']) {
    throw new Error(`CDP eval error: ${JSON.stringify(out['exceptionDetails'])}`);
  }
  const r = out['result'] as { value?: T } | undefined;
  return r?.value as T;
}

async function waitUntil(fn: () => Promise<boolean>, label: string, timeoutMs = 10_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (await fn()) return;
    await sleep(20);
  }
  throw new Error(`Timed out waiting for ${label}`);
}

function readBody(req: IncomingMessage): Promise<string> {
  return new Promise((res) => {
    const chunks: Buffer[] = [];
    req.on('data', (c: Buffer) => chunks.push(c));
    req.on('end', () => res(Buffer.concat(chunks).toString('utf8')));
  });
}

const FLASH_OBSERVER_JS = `(() => {
  const st = {
    cls: 0,
    clsSources: [],
    sawLoadingSettings: false,
    sawSkeleton: false,
    sawLoadingProviders: false,
    sawLoadingDevices: false,
    sawOfflineCard: false,
    firstVisible: null,
  };
  window.__sil = st;
  window.__silReset = () => {
    st.cls = 0;
    st.clsSources = [];
    st.sawLoadingSettings = false;
    st.sawSkeleton = false;
    st.sawLoadingProviders = false;
    st.sawLoadingDevices = false;
    st.sawOfflineCard = false;
    st.firstVisible = null;
  };
  let clsPo = null;
  const recordShifts = (entries) => {
    for (const e of entries) {
      if (!e.hadRecentInput) {
        st.cls += e.value || 0;
        st.clsSources.push({
          v: e.value,
          s: (e.sources || []).map((x) => x.node ? (x.node.tagName + '.' + (x.node.className || '')) : 'null'),
        });
      }
    }
  };
  window.__silFlushCls = () => {
    if (clsPo) recordShifts(clsPo.takeRecords());
    return st.cls;
  };
  try {
    clsPo = new PerformanceObserver((list) => recordShifts(list.getEntries()));
    clsPo.observe({ type: 'layout-shift', buffered: true });
  } catch {}
  const isShown = (el) => Boolean(el && !el.hidden && !el.closest('[hidden]'));
  const sample = () => {
    const page = document.querySelector('.imp-wb-settings[data-widget="workbench.settings"]');
    if (!isShown(page)) return;
    const cap = page.querySelector('[data-part="file-caption"]')?.textContent || '';
    if (cap.includes('Loading settings')) st.sawLoadingSettings = true;
    if (isShown(page.querySelector('[data-part="loading"]'))) st.sawSkeleton = true;
    const prov = page.querySelector('[data-part="provider-onboarding"]');
    if (prov) {
      for (const p of prov.querySelectorAll('.imp-wb-devices-loading')) {
        if (isShown(p) && (p.textContent || '').includes('Loading providers')) st.sawLoadingProviders = true;
      }
    }
    if (isShown(page.querySelector('[data-part="devices-loading"]'))) st.sawLoadingDevices = true;
    const sc = page.querySelector('[data-part="sections"] imp-state-card');
    if (isShown(sc) && (sc.title || '').includes('Settings not available offline')) st.sawOfflineCard = true;
    if (!st.firstVisible) {
      const provBtn = page.querySelector('[data-disc-key="cat:providers"]');
      const devSec = page.querySelector('[data-part="paired-devices"]');
      const devBtn = page.querySelector('[data-disc-key="cat:paired-devices"]');
      const appBtn = page.querySelector('[data-disc-key="cat:appearance"]');
      st.firstVisible = {
        caption: cap,
        providers: isShown(prov) ? prov.querySelectorAll('article[data-provider]').length : 0,
        providerCount: isShown(prov) ? (provBtn?.querySelector('[data-part="disc-count"]')?.textContent ?? null) : null,
        providersExpanded: provBtn?.getAttribute('aria-expanded') ?? null,
        devices: isShown(devSec) ? page.querySelectorAll('[data-device-id]').length : 0,
        deviceCount: isShown(devSec) ? (devBtn?.querySelector('[data-part="disc-count"]')?.textContent ?? null) : null,
        devicesExpanded: devBtn?.getAttribute('aria-expanded') ?? null,
        hasAppearance: isShown(appBtn),
        appearanceExpanded: appBtn?.getAttribute('aria-expanded') ?? null,
        hasTheme: Boolean(page.querySelector('[data-setting-path="ui.color_scheme"]')),
      };
    }
  };
  const mo = new MutationObserver(sample);
  mo.observe(document, { subtree: true, childList: true, attributes: true, characterData: true });
  const tick = () => { sample(); requestAnimationFrame(tick); };
  requestAnimationFrame(tick);
})();`;

const VIEWPORTS = [
  { name: 'm443', width: 443, height: 862, mobile: true },
  { name: 'm375', width: 375, height: 812, mobile: true },
  { name: 'd1440', width: 1440, height: 900, mobile: false },
] as const;

describe('Settings instant frame-0 load & SWR (CDP)', () => {
  it(
    'renders cached Settings, Providers & Paired Devices on frame 0 across 443/375/1440 with 0 flash, CLS<=0.01, 304, invalidation, offline read & <=100ms wipe',
    { skip: !CHROME && !REQUIRE_CDP },
    async () => {
      assert.ok(CHROME, 'headless Chromium required');
      const port = await allocPort();
      const origin = `http://127.0.0.1:${port}`;
      const psha = '1111111111111111';

      let settingsRev = 1;
      let setupRev = 1;
      let userNote = 'initial';
      let provEnabled = false;
      let provSecretPresent = false;
      let settingsDelayMs = 0;
      let setupDelayMs = 0;
      let holdIdle = true;
      let sseSeq = 1;
      let storeUid = 'sil-uid-1';
      let offlineApi = false;
      let setupStarts = 0;
      const assetHits: string[] = [];
      const apiLog: Array<{ method: string; url: string; status: number; inm: string }> = [];
      const sseClients = new Set<ServerResponse>();

      const sendSse = (event: string, data: unknown): void => {
        const frame = `event: ${event}\ndata: ${JSON.stringify(data)}\n\n`;
        for (const r of sseClients) {
          try { r.write(frame); } catch { /* ignore */ }
        }
      };

      const buildSettings = () => ({
        file: { path: '/tmp/config.toml', exists: true, writable: true, baseHash: `h${settingsRev}`, overrideCount: 2 },
        pendingRestartKeys: [],
        allowRestart: false,
        unmodeledSections: [],
        sections: [
          {
            id: 'ui',
            category: 'appearance',
            title: 'Appearance & UI',
            description: 'Theme and chrome.',
            order: 10,
            fields: [
              {
                path: 'ui.color_scheme', key: 'color_scheme', title: 'Color scheme', description: 'Color mode',
                owner: { kind: 'core', id: 'ui' }, control: 'enum',
                schema: { type: 'string', enum: ['system', 'light', 'dark'] },
                defaultValue: 'system', effectiveValue: 'dark', source: 'user',
                modified: true, locked: false, reload: 'hot', pendingRestart: false, door: 'two-way',
              },
              {
                path: 'ui.note', key: 'note', title: 'Workspace note', description: 'Free-text label',
                owner: { kind: 'core', id: 'ui' }, control: 'string',
                schema: { type: 'string' },
                defaultValue: '', effectiveValue: userNote, userValue: userNote, source: 'user',
                modified: true, locked: false, reload: 'hot', pendingRestart: false, door: 'two-way',
              },
              {
                path: 'ui.api_token', key: 'api_token', title: 'API token', description: 'Secret',
                owner: { kind: 'core', id: 'ui' }, control: 'secret',
                schema: { type: 'string' },
                defaultValue: '', effectiveValue: 'raw-eff-secret', userValue: 'raw-user-secret',
                secretState: { configured: true, source: 'user' }, source: 'user',
                modified: false, locked: false, reload: 'hot', pendingRestart: false, door: 'one-way',
              },
            ],
          },
          {
            id: 'plugins.prov_alpha',
            category: 'plugins',
            plugin: 'prov_alpha',
            title: 'Alpha Runtime',
            order: 50,
            enabledField: {
              path: 'plugins.prov_alpha.enabled', key: 'enabled', title: 'Enable Alpha Runtime', description: '',
              owner: { kind: 'plugin', id: 'prov_alpha' }, control: 'boolean',
              schema: { type: 'boolean' }, defaultValue: false, effectiveValue: provEnabled,
              source: provEnabled ? 'user' : 'default', modified: provEnabled, locked: false,
              reload: 'hot', pendingRestart: false, door: 'two-way',
            },
            fields: [],
          },
        ],
      });

      const buildSetup = () => ({
        secret_store: { default_backend: 'vault', vault_path: '/private/vault.bin', issues: ['drop-issue'] },
        plugins: ['prov_alpha', 'prov_beta', 'prov_gamma'].map((id) => ({
          plugin: id,
          enabled: id === 'prov_alpha' ? provEnabled : false,
          default_enabled: false,
          is_harness_provider: true,
          has_setup: true,
          state: id === 'prov_alpha' && provSecretPresent ? 'ready' : 'needs_secret',
          badge: id === 'prov_alpha' && provSecretPresent ? 'Ready' : 'Secret Required',
          summary: id === 'prov_alpha' && provSecretPresent ? 'Ready to run.' : 'Missing API key.',
          auth: { label: `${id} CLI`, authenticated: false, diagnostic: 'drop-auth-diagnostic' },
          secrets: [{
            key: `${id.toUpperCase()}_KEY`,
            label: `${id} key`,
            present: id === 'prov_alpha' ? provSecretPresent : false,
            ...(id === 'prov_alpha' && provSecretPresent ? { backend: 'vault', fingerprint: 'sha256:1234' } : {}),
            value: 'drop-raw-secret-value',
          }],
          onboarding: {
            docs_url: 'https://docs.example.com/setup',
            freshness: { status: 'fresh', last_verified: '2026-12-24', max_age_days: 90 },
            auto_detected: { already_authenticated: false, binaries_ready: true },
            steps: [{ id: 's1', kind: 'secret', title: 'Add key', body: 'Paste your key.', status: 'action_required' }],
          },
          checked_at_ms: Date.now(),
        })),
      });

      const manifest = {
        ok: true,
        ui_version: 'sil-v1',
        asset_manifest_hash: '0123456789abcdef',
        user_name: 'tester',
        ui_assets: ['/assets/0123456789abcdef/ui/theme/index.js'],
        disabled: [],
        enabled: [
          {
            name: 'workbench', sha16: psha, trust: 'first-party', ring: 'ring1a',
            bootUrl: `/plugin-assets/workbench/${psha}/ui/dist/boot.js`,
            entryUrl: `/plugin-assets/workbench/${psha}/ui/dist/index.js`,
            assetUrls: [`/plugin-assets/workbench/${psha}/ui/dist/boot.js`],
            omnibox: { enabled: true },
            pages: [{
              id: 'settings', plugin: 'workbench', title: 'Settings', description: 'Settings',
              icon: 'settings', ariaLabel: 'Settings', nav: 'actions', navOrder: 100, defaultPriority: 1000,
              mode: 'module', layout: 'pane', widget: 'workbench.settings',
              params: ['section', 'q', 'modified'], filterParams: ['q', 'modified'],
              unwindParams: ['section'], slash: 'settings', slashArgParam: 'section',
              omnibox: true, focus: true,
            }],
          },
          {
            name: 'alpha', sha16: psha, trust: 'first-party', ring: 'ring1a',
            entryUrl: `/plugin-assets/alpha/${psha}/ui/dist/index.js`,
            assetUrls: [`/plugin-assets/alpha/${psha}/ui/dist/index.js`],
            omnibox: { enabled: true },
            pages: [{
              id: 'alpha', plugin: 'alpha', title: 'Alpha', description: 'Home',
              icon: 'message-square', ariaLabel: 'Alpha', nav: 'primary', navOrder: 10, defaultPriority: 10,
              mode: 'module', layout: 'pane', widget: 'alpha.main',
              params: [], filterParams: [], unwindParams: [], slash: 'alpha', omnibox: true, focus: true,
            }],
          },
        ],
      };

      const importMap = {
        imports: {
          '@imp/theme': '/assets/0123456789abcdef/ui/theme/index.js',
          '@imp/core/': '/assets/0123456789abcdef/ui/core/',
          '@imp/components/': '/assets/0123456789abcdef/ui/components/',
        },
      };

      const renderHtml = (): string => `<!doctype html><html data-theme="terminal-one-dark" data-scheme="dark"><head><meta charset="utf-8">
<meta name="imp-ui-build-id" content="sil-v1">
<meta name="imp-asset-manifest" content="0123456789abcdef">
<meta name="imp-instance-id" content="sil-inst">
<meta name="imp-schema-version" content="1">
<meta name="imp-user-name" content="tester">
<link rel="stylesheet" href="/ui/dist/theme.css">
<link rel="stylesheet" href="/ui/dist/boot.css">
<link rel="stylesheet" href="/packages/workbench/ui/shell.css">
<link rel="stylesheet" href="/packages/workbench/ui/topbar.css">
<link rel="stylesheet" href="/packages/workbench/ui/bottombar.css">
<link rel="stylesheet" href="/packages/workbench/ui/omnibox.css">
<link rel="stylesheet" href="/packages/workbench/ui/settings.css">
<script type="importmap">${JSON.stringify(importMap)}</script>
<script type="application/json" id="imp-mvp-plugins">${JSON.stringify(manifest)}</script>
</head><body><div id="imp-root"></div>
<script>
window.__silHoldIdle = ${holdIdle ? 'true' : 'false'};
window.__silIdleQ = [];
window.requestIdleCallback = (cb) => {
  if (window.__silHoldIdle) { window.__silIdleQ.push(cb); return window.__silIdleQ.length; }
  return setTimeout(() => cb({ didTimeout: false, timeRemaining: () => 25 }), 5);
};
window.cancelIdleCallback = () => {};
window.__silFlushIdle = () => {
  window.__silHoldIdle = false;
  while (window.__silIdleQ.length) window.__silIdleQ.shift()({ didTimeout: false, timeRemaining: () => 25 });
};
</script>
<script type="module" src="/plugin-assets/workbench/${psha}/ui/dist/boot.js"></script>
</body></html>`;

      const sendEtagJson = (req: IncomingMessage, res: ServerResponse, url: string, etag: string, body: unknown): void => {
        const inm = String(req.headers['if-none-match'] ?? '');
        res.setHeader('cache-control', 'private, no-cache');
        res.setHeader('vary', 'Accept-Encoding, Cookie, Authorization');
        res.setHeader('etag', etag);
        if (inm === etag) {
          apiLog.push({ method: req.method ?? 'GET', url, status: 304, inm });
          res.writeHead(304);
          res.end();
          return;
        }
        apiLog.push({ method: req.method ?? 'GET', url, status: 200, inm });
        res.writeHead(200, { 'content-type': MIME['.json']! });
        res.end(JSON.stringify(body));
      };

      const httpSrv: Server = createHttpServer((req, res) => {
        void (async () => {
          const u = new URL(req.url ?? '/', origin);
          const p = u.pathname;
          const m = req.method ?? 'GET';
          if (p === '/') {
            res.writeHead(200, { 'content-type': MIME['.html']!, 'cache-control': 'no-store' });
            res.end(renderHtml());
            return;
          }
          if (p === '/favicon.svg' || p === '/favicon.ico') {
            res.writeHead(204);
            res.end();
            return;
          }
          if (offlineApi && p.startsWith('/api/')) {
            apiLog.push({ method: m, url: p + u.search, status: 0, inm: '' });
            req.destroy();
            return;
          }
          if (p === '/api/events') {
            res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-store', connection: 'keep-alive' });
            res.write(`event: hello\ndata: ${JSON.stringify({ store_uid: storeUid, seq: sseSeq, schema_version: 1, ui_version: 'sil-v1' })}\n\n`);
            sseClients.add(res);
            req.on('close', () => sseClients.delete(res));
            return;
          }
          if (p === '/api/settings' && m === 'GET') {
            if (settingsDelayMs > 0) await sleep(settingsDelayMs);
            sendEtagJson(req, res, p, `W/"settings:${storeUid}:${settingsRev}"`, buildSettings());
            return;
          }
          if (p === '/api/settings' && m === 'PATCH') {
            const raw = JSON.parse(await readBody(req)) as { ops?: Array<{ path: string; value?: unknown }> };
            const changed: string[] = [];
            for (const op of raw.ops ?? []) {
              changed.push(op.path);
              if (op.path === 'plugins.prov_alpha.enabled') {
                provEnabled = Boolean(op.value);
                setupRev++;
              } else if (op.path === 'ui.note') {
                userNote = String(op.value ?? '');
              }
            }
            settingsRev++;
            apiLog.push({ method: m, url: p, status: 200, inm: '' });
            res.writeHead(200, { 'content-type': MIME['.json']!, 'cache-control': 'no-store' });
            res.end(JSON.stringify({ ok: true, wrote: true, changedPaths: changed, snapshot: buildSettings() }));
            return;
          }
          if (p === '/api/plugins/setup' && m === 'GET') {
            setupStarts++;
            if (setupDelayMs > 0) await sleep(setupDelayMs);
            sendEtagJson(req, res, p + u.search, `W/"setup:${storeUid}:${setupRev}"`, buildSetup());
            return;
          }
          if (p === '/api/plugins/prov_alpha/secrets' && m === 'PUT') {
            await readBody(req);
            provSecretPresent = true;
            setupRev++;
            apiLog.push({ method: m, url: p, status: 200, inm: '' });
            res.writeHead(200, { 'content-type': MIME['.json']!, 'cache-control': 'no-store' });
            res.end(JSON.stringify({
              ok: true, plugin: 'prov_alpha', key: 'PROV_ALPHA_KEY',
              setup: buildSetup().plugins[0],
            }));
            return;
          }
          if (p === '/api/hello') {
            res.writeHead(200, { 'content-type': MIME['.json']!, 'cache-control': 'no-store' });
            res.end(JSON.stringify({ ok: true, capabilities: ['auth.device_tokens'], auth_required: false, principal: 'tester', instance_id: 'sil-inst' }));
            return;
          }
          if (p === '/api/auth/devices') {
            if (setupDelayMs > 0) await sleep(Math.min(setupDelayMs, 200));
            res.writeHead(200, { 'content-type': MIME['.json']!, 'cache-control': 'no-store' });
            res.end(JSON.stringify({
              devices: [{
                device_id: 'dev-phone', label: 'Pocket Phone', platform: 'ios', app_version: '1.0',
                principal: 'human:tester', scopes: ['owner'], created_at_ms: 1_700_000_000_000,
                last_seen_ms: 1_700_000_001_000, refresh_expires_at_ms: 1_702_000_000_000,
                revoked_at_ms: null, revoke_reason: null, current: true, code: 'DROP-PAIR-CODE',
              }],
            }));
            return;
          }
          if (p.startsWith('/api/')) {
            res.writeHead(200, { 'content-type': MIME['.json']!, 'cache-control': 'no-store' });
            if (p === '/api/version') {
              res.end(JSON.stringify({ ui_version: 'sil-v1', asset_manifest_hash: '0123456789abcdef', schema_version: 1 }));
            } else if (p === '/api/mvp/plugins') {
              res.end(JSON.stringify(manifest));
            } else if (p === '/api/read') {
              res.end(JSON.stringify({ ok: true, seq: sseSeq, results: [], nodes: [], edges: [] }));
            } else {
              res.end(JSON.stringify({ ok: true, items: [], messages: [], channels: [], stores: [], has_more: false }));
            }
            return;
          }
          if (p === '/assets/0123456789abcdef/ui/theme/index.js') {
            res.writeHead(200, { 'content-type': MIME['.js']!, 'cache-control': 'public, max-age=31536000, immutable' });
            res.end(readFileSync(resolve(REPO_ROOT, 'clients/web/theme/dist/index.js')));
            return;
          }
          const coreM = /^\/assets\/0123456789abcdef\/ui\/(theme|core|components)\/(.+)$/.exec(p);
          if (coreM) {
            let sub = coreM[2]!;
            if (!sub.endsWith('.js')) sub += '.js';
            const slash = sub.lastIndexOf('/');
            const fp = slash >= 0
              ? resolve(REPO_ROOT, 'clients', 'web', coreM[1]!, sub.slice(0, slash), 'dist', sub.slice(slash + 1))
              : resolve(REPO_ROOT, 'clients', 'web', coreM[1]!, 'dist', sub);
            if (existsSync(fp)) {
              res.writeHead(200, { 'content-type': MIME['.js']!, 'cache-control': 'public, max-age=31536000, immutable' });
              res.end(readFileSync(fp));
              return;
            }
          }
          const wbM = /^\/plugin-assets\/workbench\/[0-9a-f]{16}\/ui\/dist\/(.+)$/.exec(p);
          if (wbM) {
            assetHits.push(p);
            let sub = wbM[1]!;
            if (!sub.endsWith('.js')) sub += '.js';
            const fp = resolve(WB_UI, 'dist', sub);
            if (existsSync(fp)) {
              res.writeHead(200, { 'content-type': MIME['.js']!, 'cache-control': 'private, max-age=31536000, immutable' });
              res.end(readFileSync(fp));
              return;
            }
          }
          if (p === `/plugin-assets/alpha/${psha}/ui/dist/index.js`) {
            res.writeHead(200, { 'content-type': MIME['.js']!, 'cache-control': 'private, max-age=31536000, immutable' });
            res.end(`export function registerWorkbenchPlugin(wb){wb.registerWidget('alpha.main',(el)=>{const d=document.createElement('div');d.dataset.sil='alpha';d.textContent='Alpha';el.append(d);});}`);
            return;
          }
          if (p.startsWith('/ui/') || p.startsWith('/packages/workbench/ui/')) {
            const fp = resolve(REPO_ROOT, p.startsWith('/ui/') ? `clients/web/${p.slice(4)}` : p.slice(1));
            if (existsSync(fp)) {
              res.writeHead(200, { 'content-type': MIME[extname(fp)] ?? 'application/octet-stream' });
              res.end(readFileSync(fp));
              return;
            }
          }
          res.writeHead(404);
          res.end('not found');
        })();
      });
      await new Promise<void>((res) => httpSrv.listen(port, '127.0.0.1', res));

      const cPort = await allocPort();
      const userDir = mkdtempSync(resolve(resolveTmpParent(), 'imp-sil-cdp-'));
      const chr: ChildProcess = spawn(
        CHROME,
        ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', `--remote-debugging-port=${cPort}`, `--user-data-dir=${userDir}`, 'about:blank'],
        { stdio: 'ignore' },
      );
      let cdp: CdpClient | null = null;
      const pageErrors: string[] = [];
      let cleanupErr: unknown;
      try {
        let wsUrl = '';
        for (let i = 0; i < 120 && !wsUrl; i++) {
          try {
            const list = (await (await fetch(`http://127.0.0.1:${cPort}/json/list`)).json()) as Array<{ type?: string; webSocketDebuggerUrl?: string }>;
            wsUrl = list.find((t) => t.type === 'page')?.webSocketDebuggerUrl ?? '';
          } catch { /* retry */ }
          if (!wsUrl) await sleep(50);
        }
        assert.ok(wsUrl, 'DevTools WS missing');
        cdp = await openCdp(wsUrl);
        await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable'), cdp.send('Network.enable')]);
        await cdp.send('Page.addScriptToEvaluateOnNewDocument', { source: FLASH_OBSERVER_JS });
        cdp.on('Runtime.exceptionThrown', (ev) => pageErrors.push(JSON.stringify(ev['exceptionDetails'])));

        // 1. Cold non-settings boot: 0 eager settings.js / provider_onboarding.js; idle flush co-warms both.
        await cdp.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
        await cdp.send('Page.navigate', { url: `${origin}/` });
        await waitUntil(() => evalJs<boolean>(cdp!, `Boolean(document.querySelector('[data-sil="alpha"]'))`), 'alpha mounted');
        await sleep(500);
        assert.equal(assetHits.some((u) => u.endsWith('/settings.js') || u.endsWith('/provider_onboarding.js')), false, '0 eager settings/provider chunks before idle');

        // Flush P2 idle -> still deferred before the >=5s post-first-content gate, then co-warms
        // settings.js + provider_onboarding.js once (and never feedback.js).
        await evalJs(cdp, `window.__silFlushIdle()`);
        await sleep(600);
        assert.equal(assetHits.some((u) => u.endsWith('/settings.js') || u.endsWith('/provider_onboarding.js')), false, 'settings chunk stays deferred past +1s before >=5s idle gate');
        await waitUntil(
          async () => assetHits.some((u) => u.endsWith('/settings.js')) && assetHits.some((u) => u.endsWith('/provider_onboarding.js')),
          'idle co-warmed settings.js + provider_onboarding.js',
          12_000,
        );
        assert.equal(assetHits.some((u) => u.endsWith('/feedback.js')), false, 'idle must not warm feedback.js');

        // 2. Open Settings (Providers starts collapsed with 0 setup GETs), expand Providers to seed
        //    snap:settings + snap:settings_aux, and verify strict redaction in cache.
        setupStarts = 0;
        await evalJs(cdp, `window.__impWorkbench.navigateView('settings')`);
        await waitUntil(
          () => evalJs<boolean>(cdp!, `Boolean(document.querySelector('[data-widget="workbench.settings"] [data-disc-key="cat:providers"]'))`),
          'settings providers disclosure mounted',
        );
        assert.equal(setupStarts, 0, '0 /api/plugins/setup GETs while Providers is collapsed');
        await evalJs(cdp, `document.querySelector('[data-disc-key="cat:providers"][aria-expanded="false"]')?.click()`);
        await waitUntil(
          () => evalJs<boolean>(cdp!, `(() => {
            const oc = window.__impWorkbench?.offlineCache;
            const s = oc?.peekPage('snap:settings');
            const a = oc?.peekPage('snap:settings_aux');
            return Boolean(s && a?.payload?.providers?.plugins?.length === 3 && a?.payload?.devices?.devices?.length === 1);
          })()`),
          'settings + aux cached in L1/IDB',
        );
        const cachedDump = await evalJs<string>(cdp, `JSON.stringify({
          s: window.__impWorkbench.offlineCache.peekPage('snap:settings')?.payload,
          a: window.__impWorkbench.offlineCache.peekPage('snap:settings_aux')?.payload,
        })`);
        for (const leak of ['raw-eff-secret', 'raw-user-secret', 'drop-raw-secret-value', 'drop-auth-diagnostic', '/private/vault.bin', 'drop-issue', 'DROP-PAIR-CODE']) {
          assert.equal(cachedDump.includes(leak), false, `cache leaked ${leak}`);
        }

        // 3. Warm /?view=settings reload across 443x862, 375x812, 1440x900 with slow (450ms) server:
        //    frame-0 collapsed L1 headers + cached cues (0 setup GETs while collapsed), sync frame-0
        //    cached paint on expand, 0 loading/skeleton flashes, CLS <= 0.01, 304 on both endpoints, 0px overflow.
        holdIdle = false;
        settingsDelayMs = 450;
        setupDelayMs = 450;
        for (const vp of VIEWPORTS) {
          apiLog.length = 0;
          setupStarts = 0;
          await cdp.send('Emulation.setDeviceMetricsOverride', { width: vp.width, height: vp.height, deviceScaleFactor: 1, mobile: vp.mobile });
          await cdp.send('Page.navigate', { url: `${origin}/?view=settings` });
          await waitUntil(
            () => evalJs<boolean>(cdp!, `Boolean(document.querySelector('[data-widget="workbench.settings"] [data-disc-key="cat:appearance"]'))`),
            `${vp.name} cached settings painted`,
          );
          // Must have painted BEFORE the 450ms /api/settings response settled, with 0 setup GETs while collapsed.
          assert.equal(apiLog.filter((e) => e.url === '/api/settings').length, 0, `${vp.name}: settings painted from cache before slow /api/settings settled`);
          if (vp.name !== 'd1440') {
            await waitUntil(async () => apiLog.some((e) => e.url === '/api/settings'), `${vp.name} /api/settings SWR settled`);
          }
          const loadCls = await evalJs<{ cls: number; sources: unknown[] }>(cdp, `(async () => {
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            return { cls: window.__silFlushCls(), sources: [...window.__sil.clsSources] };
          })()`);
          assert.equal(setupStarts, 0, `${vp.name}: 0 /api/plugins/setup GETs while Providers is collapsed`);
          assert.ok(loadCls.cls <= 0.01, `${vp.name} load CLS <= 0.01, got ${loadCls.cls} ${JSON.stringify(loadCls.sources)}`);

          // Expanding Providers, Paired Devices, and Appearance -> UI paints cached DOM synchronously on the click frame.
          const syncExpand = await evalJs<{ providers: number; devices: number; hasTheme: boolean }>(cdp, `(() => {
            for (const k of ['cat:providers', 'cat:paired-devices', 'cat:appearance', 'sec:ui']) {
              document.querySelector('[data-disc-key="' + k + '"][aria-expanded="false"]')?.click();
            }
            const pg = document.querySelector('.imp-wb-settings[data-widget="workbench.settings"]');
            return {
              providers: pg ? pg.querySelectorAll('article[data-provider]').length : 0,
              devices: pg ? pg.querySelectorAll('[data-device-id]').length : 0,
              hasTheme: Boolean(pg?.querySelector('[data-setting-path="ui.color_scheme"]')),
            };
          })()`);
          assert.deepEqual(syncExpand, { providers: 3, devices: 1, hasTheme: true }, `${vp.name} sync frame-0 expand`);
          // Must have painted BEFORE the 450ms /api/plugins/setup response settled!
          const beforeNet = apiLog.filter((e) => e.url === '/api/plugins/setup').length;
          assert.equal(beforeNet, 0, `${vp.name}: providers painted from cache before slow /api/plugins/setup settled`);
          // Wait for both background SWR 304s to settle and check dirty-edit preservation on d1440.
          if (vp.name === 'd1440') {
            await evalJs(cdp, `(() => {
              const inp = document.querySelector('[data-setting-input="ui.note"]');
              const el = inp?.inputElement || inp?.querySelector('input');
              if (el) { el.focus(); el.value = 'unsaved-draft'; el.dispatchEvent(new Event('input', { bubbles: true })); }
            })()`);
          }
          const clsAfterExpand = await evalJs<number>(cdp, `(async () => {
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            return window.__silFlushCls();
          })()`);
          await waitUntil(
            async () => apiLog.some((e) => e.url === '/api/settings') && apiLog.some((e) => e.url === '/api/plugins/setup'),
            `${vp.name} SWR settled`,
          );
          await sleep(80);
          const rep = await evalJs<{
            cls: number;
            clsSources: unknown[];
            sawLoadingSettings: boolean;
            sawSkeleton: boolean;
            sawLoadingProviders: boolean;
            sawLoadingDevices: boolean;
            sawOfflineCard: boolean;
            firstVisible: Record<string, unknown> | null;
            overflow: number;
            noteVal: string;
            provExpanded: string | null;
          }>(cdp, `(() => {
            window.__silFlushCls();
            const pg = document.querySelector('.imp-wb-settings');
            const inp = document.querySelector('[data-setting-input="ui.note"]');
            const el = inp?.inputElement || inp?.querySelector('input');
            return {
              ...window.__sil,
              overflow: pg ? pg.scrollWidth - pg.clientWidth : 0,
              noteVal: el?.value ?? '',
              provExpanded: pg?.querySelector('[data-disc-key="cat:providers"]')?.getAttribute('aria-expanded') ?? null,
            };
          })()`);
          assert.deepEqual(rep.firstVisible, {
            caption: '/tmp/config.toml',
            providers: 0,
            providerCount: '3',
            providersExpanded: 'false',
            devices: 0,
            deviceCount: '1',
            devicesExpanded: 'false',
            hasAppearance: true,
            appearanceExpanded: 'false',
            hasTheme: false,
          }, `${vp.name} frame-0`);
          assert.equal(rep.sawLoadingSettings, false, `${vp.name} 0 Loading settings flash`);
          assert.equal(rep.sawSkeleton, false, `${vp.name} 0 skeleton flash`);
          assert.equal(rep.sawLoadingProviders, false, `${vp.name} 0 Loading providers flash`);
          assert.equal(rep.sawLoadingDevices, false, `${vp.name} 0 Loading paired devices flash`);
          assert.equal(rep.sawOfflineCard, false, `${vp.name} 0 offline flash`);
          assert.ok(rep.cls - clsAfterExpand <= 0.01, `${vp.name} post-expand SWR CLS <= 0.01, got ${rep.cls - clsAfterExpand} ${JSON.stringify(rep.clsSources)}`);
          assert.equal(rep.provExpanded, 'true', `${vp.name} SWR preserved expanded Providers state`);
          assert.ok(rep.overflow <= 0, `${vp.name} 0px overflow, got ${rep.overflow}`);
          if (vp.name === 'd1440') assert.equal(rep.noteVal, 'unsaved-draft', 'SWR preserved dirty focused input');
          const sHit = apiLog.find((e) => e.url === '/api/settings' && e.method === 'GET');
          const pHit = apiLog.find((e) => e.url === '/api/plugins/setup' && e.method === 'GET');
          assert.equal(sHit?.status, 304, `${vp.name} /api/settings 304: ${JSON.stringify(sHit)}`);
          assert.equal(pHit?.status, 304, `${vp.name} /api/plugins/setup 304: ${JSON.stringify(pHit)}`);
        }

        // 4. Warm view switch from / (after idle warm) mounts collapsed Settings + cached cues synchronously
        //    on frame 0 (0 setup GETs), and expands Providers + Devices + Appearance -> UI synchronously.
        await cdp.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
        await cdp.send('Page.navigate', { url: `${origin}/` });
        await waitUntil(
          () => evalJs<boolean>(cdp!, `Boolean(window.__impWorkbench?.offlineCache?.peekPage('snap:settings_aux') && window.__impWorkbench?.settingsSnapshot?.peek())`),
          'idle warmed L1 settings + aux',
        );
        // Trigger hover/focus intent on Settings (or wait for >=5s post-boot idle warm) so chunks load.
        await evalJs(cdp, `(() => {
          const b = document.querySelector('#imp-wb-btn-settings, button[data-slot-id="view:settings"]');
          if (b) b.dispatchEvent(new PointerEvent('pointerover', { bubbles: true }));
        })()`);
        await waitUntil(
          () => evalJs<boolean>(cdp!, `performance.getEntriesByType('resource').some((e) => e.name.endsWith('/settings.js')) && performance.getEntriesByType('resource').some((e) => e.name.endsWith('/provider_onboarding.js'))`),
          'settings + provider chunks warmed before switch',
          10_000,
        );
        await sleep(600);
        setupStarts = 0;
        const syncSwitch = await evalJs<Record<string, unknown>>(cdp, `(() => {
          window.__silReset();
          window.__impWorkbench.navigateView('settings');
          const pg = document.querySelector('.imp-wb-settings[data-widget="workbench.settings"]');
          const cue = (k) => pg?.querySelector('[data-disc-key="' + k + '"] [data-part="disc-count"]')?.textContent ?? null;
          return {
            providers: pg ? pg.querySelectorAll('article[data-provider]').length : 0,
            providerCount: cue('cat:providers'),
            devices: pg ? pg.querySelectorAll('[data-device-id]').length : 0,
            deviceCount: cue('cat:paired-devices'),
            hasAppearance: Boolean(pg?.querySelector('[data-disc-key="cat:appearance"]')),
            hasTheme: Boolean(pg?.querySelector('[data-setting-path="ui.color_scheme"]')),
            caption: pg?.querySelector('[data-part="file-caption"]')?.textContent ?? '',
          };
        })()`);
        assert.deepEqual(syncSwitch, {
          providers: 0, providerCount: '3', devices: 0, deviceCount: '1',
          hasAppearance: true, hasTheme: false, caption: '/tmp/config.toml',
        }, 'sync frame-0 collapsed view switch');
        assert.equal(setupStarts, 0, '0 /api/plugins/setup GETs on collapsed warm view switch');
        const syncSwitchExpand = await evalJs<{ providers: number; devices: number; hasTheme: boolean }>(cdp, `(() => {
          for (const k of ['cat:providers', 'cat:paired-devices', 'cat:appearance', 'sec:ui']) {
            document.querySelector('[data-disc-key="' + k + '"][aria-expanded="false"]')?.click();
          }
          const pg = document.querySelector('.imp-wb-settings[data-widget="workbench.settings"]');
          return {
            providers: pg ? pg.querySelectorAll('article[data-provider]').length : 0,
            devices: pg ? pg.querySelectorAll('[data-device-id]').length : 0,
            hasTheme: Boolean(pg?.querySelector('[data-setting-path="ui.color_scheme"]')),
          };
        })()`);
        assert.deepEqual(syncSwitchExpand, { providers: 3, devices: 1, hasTheme: true }, 'sync frame-0 expand after view switch');

        // 5. Mutation invalidation: toggle provider ON + explicit Refresh (?refresh=1) + SSE plugin.setup_updated.
        settingsDelayMs = 0;
        setupDelayMs = 0;
        apiLog.length = 0;
        await evalJs(cdp, `(() => {
          const sw = document.querySelector('article[data-provider="prov_alpha"] [data-action="toggle-provider"]');
          sw.checked = true;
          sw.dispatchEvent(new CustomEvent('imp-change', { detail: { checked: true }, bubbles: true }));
        })()`);
        await waitUntil(
          () => evalJs<boolean>(cdp!, `(() => {
            const p = window.__impWorkbench.offlineCache.peekPage('snap:settings_aux')?.payload?.providers?.plugins?.find((x) => x.plugin === 'prov_alpha');
            return p?.enabled === true;
          })()`),
          'toggle updated cached provider overview',
        );
        await waitUntil(async () => apiLog.some((e) => e.url === '/api/plugins/setup' && e.status === 200), 'post-toggle setup returned 200');

        // Explicit Refresh hits ?refresh=1 (wait for post-toggle response to clear button loading state).
        await waitUntil(
          () => evalJs<boolean>(cdp!, `(() => { const b = document.querySelector('[data-action="refresh-providers"]'); return Boolean(b && !b.disabled); })()`),
          'refresh-providers enabled after post-toggle setup',
        );
        apiLog.length = 0;
        await evalJs(cdp, `document.querySelector('[data-action="refresh-providers"]').click()`);
        await waitUntil(async () => apiLog.some((e) => e.url === '/api/plugins/setup?refresh=1' && e.status === 200), 'explicit refresh=1');

        // SSE plugin.setup_updated refreshes cached provider state (e.g. secret saved/deleted elsewhere).
        provSecretPresent = true;
        setupRev++;
        sseSeq++;
        sendSse('store_event', { seq: sseSeq, kind: 'plugin.setup_updated', actor: 'human:tester', target: 'plugin:prov_alpha', payload: { plugin: 'prov_alpha', action: 'secret_put' } });
        await waitUntil(
          () => evalJs<boolean>(cdp!, `(() => {
            const p = window.__impWorkbench?.offlineCache?.peekPage('snap:settings_aux')?.payload?.providers?.plugins?.find((x) => x.plugin === 'prov_alpha');
            return document.querySelector('article[data-provider="prov_alpha"]')?.dataset.status === 'ready' && p?.state === 'ready';
          })()`),
          'SSE plugin.setup_updated refreshed provider card & cache',
        );

        // 6. Offline cached read: navigate to /?view=settings with navigator.onLine=false and API unreachable -> cached data, 0 offline card, 0 GETs.
        offlineApi = true;
        const offScript = await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
          source: `Object.defineProperty(navigator, 'onLine', { configurable: true, get: () => false });`,
        });
        apiLog.length = 0;
        await cdp.send('Page.navigate', { url: `${origin}/?view=settings` });
        await waitUntil(
          () => evalJs<boolean>(cdp!, `Boolean(document.querySelector('[data-disc-key="cat:providers"]') && document.querySelector('[data-disc-key="cat:paired-devices"]') && document.querySelector('[data-disc-key="cat:appearance"]'))`),
          'offline cached settings disclosures',
        );
        const offlineExpand = await evalJs<Record<string, unknown>>(cdp, `(() => {
          const provCue = document.querySelector('[data-disc-key="cat:providers"] [data-part="disc-count"]')?.textContent ?? null;
          const provStatus = document.querySelector('[data-disc-key="cat:providers"] [data-part="disc-status"]')?.textContent ?? null;
          const devCue = document.querySelector('[data-disc-key="cat:paired-devices"] [data-part="disc-count"]')?.textContent ?? null;
          for (const k of ['cat:providers', 'cat:paired-devices']) {
            document.querySelector('[data-disc-key="' + k + '"][aria-expanded="false"]')?.click();
          }
          return {
            provCue,
            provStatus,
            devCue,
            alphaStatus: document.querySelector('article[data-provider="prov_alpha"]')?.dataset.status ?? null,
            hasPhone: Boolean(document.querySelector('[data-device-id="dev-phone"]')),
          };
        })()`);
        assert.deepEqual(offlineExpand, { provCue: '3', provStatus: '1 on', devCue: '1', alphaStatus: 'ready', hasPhone: true }, 'offline cached providers + devices on expand');
        assert.equal(apiLog.filter((e) => e.url === '/api/settings' || e.url.startsWith('/api/plugins/setup')).length, 0, '0 network GETs while offline');
        assert.equal(await evalJs<boolean>(cdp, `window.__sil.sawOfflineCard`), false, '0 offline card flash when cached');
        await cdp.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: offScript['identifier'] });
        offlineApi = false;

        // 7. <= 100ms wipe on 401/handleAuthRequired, store_uid rotation, and signOut.
        await cdp.send('Page.navigate', { url: `${origin}/?view=settings` });
        await waitUntil(
          () => evalJs<boolean>(cdp!, `Boolean(window.__impWorkbench?.offlineCache?.peekPage('snap:settings_aux') && document.querySelector('[data-disc-key="cat:providers"]'))`),
          're-warmed before wipe',
        );
        const provsBefore401 = await evalJs<number>(cdp, `(() => {
          document.querySelector('[data-disc-key="cat:providers"][aria-expanded="false"]')?.click();
          return document.querySelectorAll('article[data-provider]').length;
        })()`);
        assert.equal(provsBefore401, 3, 'providers expanded before 401 wipe');
        const wipeMs = await evalJs<number>(cdp, `(async () => {
          const t0 = performance.now();
          await window.__impWorkbench.offlineCache.handleAuthRequired();
          return performance.now() - t0;
        })()`);
        assert.ok(wipeMs <= 100, `401 cache wipe <= 100ms, got ${wipeMs.toFixed(1)}ms`);
        const after401 = await evalJs<{ s: unknown; a: unknown; live: boolean; provs: number; provCount: string | null }>(cdp, `(async () => ({
          s: await window.__impWorkbench.offlineCache.getPage('snap:settings'),
          a: await window.__impWorkbench.offlineCache.getPage('snap:settings_aux'),
          live: window.__impWorkbench.settingsSnapshot.peek() !== null,
          provs: document.querySelectorAll('article[data-provider]').length,
          provCount: document.querySelector('[data-disc-key="cat:providers"] [data-part="disc-count"]')?.textContent ?? null,
        }))()`);
        assert.deepEqual(after401, { s: null, a: null, live: false, provs: 0, provCount: null }, '401 wiped L1, IDB & live Settings/Providers');

        // Cold offline after wipe shows 'Settings not available offline'.
        await evalJs(cdp, `window.__impWorkbench.setOnline(false)`);
        await waitUntil(
          () => evalJs<boolean>(cdp!, `(document.querySelector('[data-part="sections"] imp-state-card')?.title || '') === 'Settings not available offline'`),
          'cold offline state card',
        );

        // Re-seed, then verify store_uid rotation wipes prior store's cached settings + aux, and signOut wipes <= 100ms.
        await cdp.send('Page.navigate', { url: `${origin}/?view=settings` });
        await waitUntil(
          () => evalJs<boolean>(cdp!, `Boolean(document.querySelector('[data-disc-key="cat:providers"]'))`),
          'providers disclosure ready before re-seed',
        );
        await evalJs(cdp, `document.querySelector('[data-disc-key="cat:providers"][aria-expanded="false"]')?.click()`);
        await waitUntil(
          () => evalJs<boolean>(cdp!, `Boolean(window.__impWorkbench?.offlineCache?.peekPage('snap:settings_aux')?.payload?.providers?.plugins?.length === 3)`),
          're-seeded before store rotation',
        );
        storeUid = 'sil-uid-2';
        sseSeq++;
        sendSse('resync', { reason: 'store_changed', store_uid: storeUid, seq: sseSeq, schema_version: 1 });
        await waitUntil(
          () => evalJs<boolean>(cdp!, `window.__impWorkbench.offlineCache.peekPage('snap:settings', { storeUid: 'sil-uid-1' }) === null && window.__impWorkbench.offlineCache.peekPage('snap:settings_aux', { storeUid: 'sil-uid-1' }) === null`),
          'store_uid rotation dropped old store cache',
        );
        const signOutMs = await evalJs<number>(cdp, `(async () => {
          const t0 = performance.now();
          await window.__impWorkbench.signOut({ navigate: false });
          return performance.now() - t0;
        })()`);
        assert.ok(signOutMs <= 100, `signOut wipe <= 100ms, got ${signOutMs.toFixed(1)}ms`);
        assert.deepEqual(pageErrors, [], `unexpected page errors: ${pageErrors.join('\n')}`);
      } finally {
        cdp?.close();
        for (const r of sseClients) { try { r.end(); } catch { /* ignore */ } }
        await new Promise<void>((res) => httpSrv.close(() => res()));
        if (chr.exitCode === null && chr.signalCode === null) {
          const exited = new Promise<void>((r) => chr.once('exit', () => r()));
          try { chr.kill('SIGTERM'); } catch { /* already exited */ }
          const killTimer = setTimeout(() => { try { chr.kill('SIGKILL'); } catch { /* already exited */ } }, 3_000);
          killTimer.unref();
          let giveUp: ReturnType<typeof setTimeout> | undefined;
          await Promise.race([exited, new Promise<void>((r) => { giveUp = setTimeout(r, 5_000); giveUp.unref(); })]);
          clearTimeout(killTimer);
          clearTimeout(giveUp);
        }
        // Async fs.rm re-reads directories on ENOTEMPTY (Node 22 rmSync only retries rmdirSync).
        try {
          await rm(userDir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
        } catch (rmErr) {
          cleanupErr = rmErr;
        }
      }
      if (cleanupErr !== undefined) throw cleanupErr;
    },
  );
});
