// S3d regression tests: lazy settings.ts/feedback.ts split from Workbench boot (including S3c packed ESM),
// active hot-reload Service Worker rollover + loop-guarded onVersionMiss + <=100ms purge, and generic
// [[ui.pages]] 80ms dwell / 0ms pointerdown / omnibox `>` nav-chunk intent prefetch (task-362).

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { type Server, type ServerResponse, createServer as createHttpServer } from 'node:http';
import { type AddressInfo, createServer as createNetServer } from 'node:net';
import { registerHooks } from 'node:module';
import { dirname, extname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const WB_UI = resolve(TEST_DIR, '..');
const REPO_ROOT = resolve(TEST_DIR, '../../../..');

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
      const stem = specifier.endsWith('.js') ? specifier.slice(0, -3) : !extname(specifier) ? specifier : '';
      if (stem) {
        const candidate = resolve(dirname(fileURLToPath(context.parentURL)), `${stem}.ts`);
        if (existsSync(candidate)) return nextResolve(pathToFileURL(candidate).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

if (typeof globalThis.HTMLElement === 'undefined') {
  (globalThis as Record<string, unknown>)['HTMLElement'] = class HTMLElement {};
}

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

async function waitUntil(fn: () => Promise<boolean>, label: string, timeoutMs = 8_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (await fn()) return;
    await new Promise((r) => setTimeout(r, 25));
  }
  throw new Error(`Timed out waiting for ${label}`);
}

const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

function resolveImpBinary(): string | null {
  for (const cand of [
    process.env['IMP_BIN'],
    resolve(REPO_ROOT, 'target/debug/imp'),
    resolve(REPO_ROOT, 'target/release/imp'),
  ]) {
    if (cand && existsSync(cand)) return cand;
  }
  return null;
}

function collectStaticDistClosure(entryFile: string): Set<string> {
  const distDir = resolve(WB_UI, 'dist');
  const seen = new Set<string>();
  const queue = [entryFile];
  const staticRe = /(?:^|\n)\s*(?:import|export)\s+(?:[^'"\n]*?\s+from\s+)?['"](\.[^'"]+)['"]/g;
  while (queue.length > 0) {
    const cur = queue.shift()!;
    if (seen.has(cur)) continue;
    seen.add(cur);
    const src = readFileSync(resolve(distDir, cur), 'utf8');
    for (const m of src.matchAll(staticRe)) {
      let rel = m[1]!.replace(/^\.\//, '');
      if (!rel.endsWith('.js')) rel += '.js';
      if (existsSync(resolve(distDir, rel))) queue.push(rel);
    }
  }
  return seen;
}

describe('Instant Loads S3d (task-362)', () => {
  it('1. excludes settings.js, feedback.js & provider_onboarding.js from boot.js and index.js static closures while keeping direct module exports intact', async () => {
    const closure = collectStaticDistClosure('boot.js');
    assert.ok(closure.has('boot.js') && closure.has('shell.js'), 'boot.js loads shell.js');
    for (const lazy of ['settings.js', 'feedback.js', 'omnibox.js', 'provider_onboarding.js', 'versions.js', 'index.js']) {
      assert.equal(closure.has(lazy), false, `${lazy} must stay outside boot.js eager closure`);
    }
    const shellJs = readFileSync(resolve(WB_UI, 'dist/shell.js'), 'utf8');
    assert.match(shellJs, /import\(['"]\.\/settings\.js['"]\)/);
    assert.match(shellJs, /import\(['"]\.\/feedback\.js['"]\)/);
    const omniboxBarJs = readFileSync(resolve(WB_UI, 'dist/omnibox_bar.js'), 'utf8');
    assert.match(omniboxBarJs, /import\(['"]\.\/omnibox\.js['"]\)/);
    assert.ok(
      Buffer.byteLength(omniboxBarJs, 'utf8') < 12 * 1024,
      `omnibox_bar.js stub must stay < 12 KiB, got ${Buffer.byteLength(omniboxBarJs, 'utf8')} B`,
    );

    const indexClosure = collectStaticDistClosure('index.js');
    assert.ok(indexClosure.has('index.js') && indexClosure.has('shell.js'), 'index.js re-exports shell.js');
    for (const lazy of ['settings.js', 'feedback.js', 'provider_onboarding.js']) {
      assert.equal(indexClosure.has(lazy), false, `${lazy} must stay outside index.js eager closure`);
    }
    const indexJs = readFileSync(resolve(WB_UI, 'dist/index.js'), 'utf8');
    assert.doesNotMatch(indexJs, /['"]\.\/(?:settings|feedback)(?:\.js)?['"]/);

    const [wb, settingsMod, feedbackMod] = await Promise.all([
      import('../index.ts'),
      import('../settings.ts'),
      import('../feedback.ts'),
    ]);
    assert.equal(typeof wb.mountWorkbench, 'function');
    assert.equal('mountWorkbenchSettings' in wb, false);
    assert.equal('createWorkbenchFeedback' in wb, false);
    assert.equal(typeof settingsMod.mountWorkbenchSettings, 'function');
    assert.equal(typeof feedbackMod.createWorkbenchFeedback, 'function');
    assert.equal(typeof feedbackMod.scrubSecrets, 'function');
    assert.equal(typeof settingsMod.applyLiveSnapshotEffects, 'function');
    assert.equal(typeof settingsMod.resolveFeedbackEnabled, 'function');
    assert.equal(typeof wb.canPrefetchNavChunk, 'function');
    assert.equal(typeof wb.createVersionMissReloadGuard, 'function');
    assert.equal(wb.NAV_INTENT_DWELL_MS, 80);
  });

  it('2. gates canPrefetchNavChunk and loop-guards createVersionMissReloadGuard (<=1 reload per uiVersion, zero localStorage)', async () => {
    const {
      SW_VERSION_MISS_PARAM,
      canPrefetchNavChunk,
      createVersionMissReloadGuard,
    } = await import('../shell.ts');

    assert.equal(canPrefetchNavChunk({ online: true, hidden: false, connection: { effectiveType: '4g', saveData: false } }), true);
    assert.equal(canPrefetchNavChunk({ online: false, hidden: false }), false);
    assert.equal(canPrefetchNavChunk({ online: true, hidden: true }), false);
    assert.equal(canPrefetchNavChunk({ online: true, hidden: false, authRequired: true }), false);
    assert.equal(canPrefetchNavChunk({ online: true, hidden: false, signedOut: true }), false);
    assert.equal(canPrefetchNavChunk({ online: true, hidden: false, aborted: true }), false);
    assert.equal(canPrefetchNavChunk({ online: true, hidden: false, connection: { saveData: true, effectiveType: '4g' } }), false);
    for (const slow of ['slow-2g', '2g', '3g', 'SLOW-2G', '3G']) {
      assert.equal(canPrefetchNavChunk({ online: true, hidden: false, connection: { effectiveType: slow } }), false, slow);
    }

    const g1 = createVersionMissReloadGuard({ initialHref: 'http://127.0.0.1:8765/?view=alpha#top' });
    const url1 = g1.claim('build-v1', 'http://127.0.0.1:8765/?view=alpha#top');
    assert.ok(url1 && url1.includes(`${SW_VERSION_MISS_PARAM}=build-v1`) && url1.includes('view=alpha') && url1.endsWith('#top'));
    assert.equal(g1.hasSeen('build-v1'), true);
    assert.equal(g1.claim('build-v1', 'http://127.0.0.1:8765/?view=alpha'), null);

    const replaced: string[] = [];
    const g2 = createVersionMissReloadGuard({
      initialHref: url1!,
      replaceUrl: (clean) => replaced.push(clean),
    });
    assert.deepEqual(replaced, ['/?view=alpha#top']);
    assert.equal(g2.claim('build-v1', 'http://127.0.0.1:8765/?view=alpha#top'), null);
    const url2 = g2.claim('build-v2', 'http://127.0.0.1:8765/?view=alpha#top');
    assert.ok(url2 && url2.includes(`${SW_VERSION_MISS_PARAM}=build-v2`));
    assert.equal(g2.claim('build-v2', 'http://127.0.0.1:8765/?view=alpha#top'), null);
    assert.equal(g2.claim('bad version/with spaces', 'http://127.0.0.1:8765/'), null);
  });

  it('3. headless CDP: 0B settings/feedback on cold boot, lazy open + CLS<=0.01, nav <80ms vs >=80ms/pointerdown/omnibox `>` & gates, hot-reload SW v1->v2 rollover, loop-guarded onVersionMiss preserving IDB outbox/drafts/blobs, and <=100ms purge', async () => {
    const chromeBin = findChromeBin();
    assert.ok(chromeBin, 'headless Chromium required for S3d CDP verification');

    const port = await allocPort();
    const origin = `http://127.0.0.1:${port}`;
    let activeVersion = 's3d-build-v1';
    let shellReloads = 0;
    const shellUrls: string[] = [];
    const assetHits: string[] = [];
    const swScriptBase = readFileSync(resolve(REPO_ROOT, 'clients/web/core/dist/sw.js'), 'utf8');

    const importMap = {
      imports: {
        '@imp/theme': '/assets/0123456789abcdef/ui/theme/index.js',
        '@imp/core/': '/assets/0123456789abcdef/ui/core/',
        '@imp/components/': '/assets/0123456789abcdef/ui/components/',
      },
    };

    const pluginModules: Record<string, string> = {
      alpha: `export function registerWorkbenchPlugin(wb) { wb.registerWidget('alpha.main', (el) => { const d = document.createElement('div'); d.dataset.s3d = 'alpha'; d.textContent = 'Alpha ready'; el.append(d); }); }`,
      beta: `export function registerWorkbenchPlugin(wb) { wb.registerWidget('beta.main', (el) => { const d = document.createElement('div'); d.dataset.s3d = 'beta'; d.textContent = 'Beta ready'; el.append(d); }); }`,
      gamma: `export function registerWorkbenchPlugin(wb) { wb.registerWidget('gamma.main', (el) => { const d = document.createElement('div'); d.dataset.s3d = 'gamma'; d.textContent = 'Gamma ready'; el.append(d); }); }`,
      delta: `export function registerWorkbenchPlugin(wb) { wb.registerWidget('delta.main', (el) => { const d = document.createElement('div'); d.dataset.s3d = 'delta'; d.textContent = 'Delta ready'; el.append(d); }); }`,
      framed: `export default {};`,
      offmod: `export default {};`,
    };

    const shaFor = (ver: string): string => (ver === 's3d-build-v1' ? '1111111111111111' : '2222222222222222');

    const buildManifest = (ver: string) => {
      const psha = shaFor(ver);
      return {
        ok: true,
        ui_version: ver,
        asset_manifest_hash: '0123456789abcdef',
        shell_url: '/shell.html',
        user_name: 'tester',
        ui_assets: ['/assets/0123456789abcdef/ui/theme/index.js'],
        disabled: ['offmod'],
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
              omnibox: true, focus: true, search: { enabled: true, label: 'Settings', placeholder: 'Search settings', icon: 'settings' },
            }],
          },
          {
            name: 'alpha', sha16: psha, trust: 'first-party', ring: 'ring1a',
            entryUrl: `/plugin-assets/alpha/${psha}/ui/dist/index.js`,
            assetUrls: [`/plugin-assets/alpha/${psha}/ui/dist/index.js`],
            omnibox: { enabled: true },
            pages: [{
              id: 'alpha', plugin: 'alpha', title: 'Alpha', description: 'Alpha page',
              icon: 'message-square', ariaLabel: 'Alpha', nav: 'primary', navOrder: 10, defaultPriority: 10,
              mode: 'module', layout: 'pane', widget: 'alpha.main', omnibox: true, focus: true,
            }],
          },
          {
            name: 'beta', sha16: psha, trust: 'first-party', ring: 'ring1a',
            entryUrl: `/plugin-assets/beta/${psha}/ui/dist/index.js`,
            assetUrls: [`/plugin-assets/beta/${psha}/ui/dist/index.js`],
            omnibox: { enabled: true },
            pages: [{
              id: 'beta', plugin: 'beta', title: 'Beta', description: 'Beta page',
              icon: 'check-square', ariaLabel: 'Beta', nav: 'primary', navOrder: 20, defaultPriority: 20,
              mode: 'module', layout: 'pane', widget: 'beta.main', omnibox: true, focus: true,
            }],
          },
          {
            name: 'gamma', sha16: psha, trust: 'first-party', ring: 'ring1a',
            entryUrl: `/plugin-assets/gamma/${psha}/ui/dist/index.js`,
            assetUrls: [`/plugin-assets/gamma/${psha}/ui/dist/index.js`],
            omnibox: { enabled: true },
            pages: [{
              id: 'gamma', plugin: 'gamma', title: 'Gamma', description: 'Gamma page',
              icon: 'layers', ariaLabel: 'Gamma', nav: 'primary', navOrder: 30, defaultPriority: 30,
              mode: 'module', layout: 'pane', widget: 'gamma.main', omnibox: true, focus: true,
            }],
          },
          {
            name: 'delta', sha16: psha, trust: 'first-party', ring: 'ring1a',
            entryUrl: `/plugin-assets/delta/${psha}/ui/dist/index.js`,
            assetUrls: [`/plugin-assets/delta/${psha}/ui/dist/index.js`],
            omnibox: { enabled: true },
            pages: [{
              id: 'delta', plugin: 'delta', title: 'Delta', description: 'Delta page',
              icon: 'activity', ariaLabel: 'Delta', nav: 'primary', navOrder: 40, defaultPriority: 40,
              mode: 'module', layout: 'pane', widget: 'delta.main', omnibox: true, focus: true,
            }],
          },
          {
            name: 'framed', sha16: psha, trust: 'sandboxed', ring: 'ring3a',
            assetUrls: [],
            pages: [{
              id: 'framed', plugin: 'framed', title: 'Framed', description: 'Sandboxed page',
              icon: 'box', ariaLabel: 'Framed', nav: 'primary', navOrder: 50, defaultPriority: 50,
              mode: 'frame', layout: 'pane', frameUrl: `/plugin-assets/framed/${psha}/ui/dist/page.js`,
              omnibox: false, focus: true,
            }],
          },
        ],
      };
    };

    const renderShellHtml = (ver: string, staticShell = false): string => {
      const psha = shaFor(ver);
      const mf = buildManifest(ver);
      return `<!doctype html><html><head><meta charset="utf-8">
<meta name="imp-ui-build-id" content="${ver}">
<meta name="imp-asset-manifest" content="0123456789abcdef">
<meta name="imp-instance-id" content="s3d-inst">
<meta name="imp-hot-reload" content="1">
<meta name="imp-user-name" content="tester">
<meta name="imp-feedback-enabled" content="1">
${staticShell ? '<meta name="imp-static-shell" content="1">' : ''}
<link rel="icon" type="image/svg+xml" href="/favicon.svg">
<link rel="stylesheet" href="/ui/dist/theme.css">
<link rel="stylesheet" href="/ui/dist/boot.css">
<link rel="stylesheet" href="/packages/workbench/ui/shell.css">
<link rel="stylesheet" href="/packages/workbench/ui/topbar.css">
<link rel="stylesheet" href="/packages/workbench/ui/bottombar.css">
<link rel="stylesheet" href="/packages/workbench/ui/omnibox.css">
<link rel="stylesheet" href="/packages/workbench/ui/settings.css">
<link rel="stylesheet" href="/packages/workbench/ui/feedback.css">
<script type="importmap">${JSON.stringify(importMap)}</script>
<script type="application/json" id="imp-mvp-plugins">${JSON.stringify(mf)}</script>
</head><body><div id="imp-root"></div>
<script>
window.__s3dHoldIdle = true;
window.__s3dIdleQueue = [];
window.requestIdleCallback = (cb) => {
  if (window.__s3dHoldIdle) { window.__s3dIdleQueue.push(cb); return window.__s3dIdleQueue.length; }
  return setTimeout(() => cb({ didTimeout: false, timeRemaining: () => 20 }), 10);
};
window.cancelIdleCallback = () => {};
window.__s3dFlushIdle = () => { while (window.__s3dIdleQueue.length) window.__s3dIdleQueue.shift()({ didTimeout: false, timeRemaining: () => 20 }); };
</script>
<script type="module" src="/plugin-assets/workbench/${psha}/ui/dist/boot.js"></script>
</body></html>`;
    };

    const settingsPayload = {
      file: { path: '/tmp/config.toml', exists: true, writable: true, baseHash: 'h1', overrideCount: 0 },
      sections: [{
        id: 'ui', category: 'appearance', title: 'Appearance', description: 'Theme & chrome', order: 10,
        fields: [{
          path: 'ui.color_scheme', key: 'color_scheme', title: 'Color scheme', description: 'Color theme',
          owner: { kind: 'host', id: 'ui' }, control: 'enum',
          schema: { type: 'string', enum: ['system', 'light', 'dark'] },
          defaultValue: 'system', effectiveValue: 'dark', source: 'default',
          modified: false, locked: false, reload: 'hot', pendingRestart: false, door: 'two-way', advanced: false,
        }],
      }],
      pendingRestartKeys: [],
      allowRestart: false,
      unmodeledSections: [],
    };

    const sseClients = new Set<ServerResponse>();
    const httpSrv: Server = createHttpServer((req, res) => {
      const u = new URL(req.url ?? '/', origin);
      const p = u.pathname;
      if (p === '/' || p === '/shell.html') {
        if (p === '/') { shellReloads++; shellUrls.push(u.pathname + u.search); }
        const cc = p === '/shell.html' ? 'public, max-age=0, must-revalidate' : 'private, max-age=0, must-revalidate';
        res.writeHead(200, { 'content-type': MIME['.html']!, 'cache-control': cc });
        res.end(renderShellHtml(activeVersion, p === '/shell.html'));
        return;
      }
      if (p === '/sw.js') {
        const body = swScriptBase
          .replace(/^export\s+(?=(?:const|let|var|function|async\s+function|class)\b)/gm, '')
          .replace(/^export\s*\{[^}]*\};?\s*$/gm, '')
          .replace('__IMP_UI_VERSION__', activeVersion)
          .replace('__IMP_ASSET_MANIFEST_HASH__', '0123456789abcdef')
          .replace('__IMP_INSTANCE_ID__', 's3d-inst')
          .replace('__IMP_BASE_PATH__', '');
        res.writeHead(200, { 'content-type': MIME['.js']!, 'cache-control': 'no-cache, no-store, must-revalidate', 'service-worker-allowed': '/' });
        res.end(body);
        return;
      }
      if (p === '/favicon.svg') {
        res.writeHead(200, { 'content-type': MIME['.svg']!, 'cache-control': 'public, max-age=3600' });
        res.end('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 8"/>');
        return;
      }
      if (p.startsWith('/api/')) {
        if (p === '/api/events') {
          res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-store', connection: 'keep-alive' });
          res.write(`event: hello\ndata: ${JSON.stringify({ store_uid: 's3d-uid', seq: 1, schema_version: 1, ui_version: activeVersion })}\n\n`);
          sseClients.add(res);
          req.on('close', () => sseClients.delete(res));
          return;
        }
        res.setHeader('content-type', MIME['.json']!);
        res.setHeader('cache-control', 'no-store');
        if (p === '/api/version') {
          res.end(JSON.stringify({ ui_version: activeVersion, asset_manifest_hash: '0123456789abcdef', build_id: activeVersion, schema_version: 1, min_client_schema_version: 1 }));
        } else if (p === '/api/mvp/plugins') {
          res.end(JSON.stringify(buildManifest(activeVersion)));
        } else if (p === '/api/settings') {
          res.end(JSON.stringify(settingsPayload));
        } else if (p === '/api/hello') {
          res.end(JSON.stringify({ ok: true, capabilities: [], auth_required: false, principal: 'tester', instance_id: 's3d-inst' }));
        } else if (p === '/api/read') {
          res.end(JSON.stringify({ ok: true, seq: 1, results: [], nodes: [], edges: [] }));
        } else {
          res.end(JSON.stringify({ ok: true, items: [], messages: [], channels: [], stores: [], has_more: false }));
        }
        return;
      }
      if (p === '/assets/0123456789abcdef/ui/theme/index.js') {
        assetHits.push(p);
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
          assetHits.push(p);
          res.writeHead(200, { 'content-type': MIME['.js']!, 'cache-control': 'public, max-age=31536000, immutable' });
          res.end(readFileSync(fp));
          return;
        }
      }
      const wbM = /^\/plugin-assets\/workbench\/([0-9a-f]{16})\/ui\/dist\/(.+)$/.exec(p);
      if (wbM) {
        assetHits.push(p);
        if (wbM[2] === 'evicted-lazy.js') {
          res.writeHead(404, { 'content-type': 'text/plain', 'cache-control': 'no-store' });
          res.end('evicted');
          return;
        }
        let sub = wbM[2]!;
        if (!sub.endsWith('.js')) sub += '.js';
        const fp = resolve(WB_UI, 'dist', sub);
        if (existsSync(fp)) {
          res.writeHead(200, { 'content-type': MIME['.js']!, 'cache-control': 'private, max-age=31536000, immutable' });
          res.end(readFileSync(fp));
          return;
        }
      }
      const plugM = /^\/plugin-assets\/([a-z0-9_]+)\/([0-9a-f]{16})\/ui\/dist\/index\.js$/.exec(p);
      if (plugM && plugM[1]! in pluginModules) {
        assetHits.push(p);
        res.writeHead(200, { 'content-type': MIME['.js']!, 'cache-control': 'private, max-age=31536000, immutable' });
        res.end(pluginModules[plugM[1]!]!);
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
    });
    await new Promise<void>((res) => httpSrv.listen(port, '127.0.0.1', res));

    const cPort = await allocPort();
    const userDir = mkdtempSync(join(resolveTmpParent(), 'imp-s3d-cdp-'));
    const chr: ChildProcess = spawn(
      chromeBin,
      ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', `--remote-debugging-port=${cPort}`, `--user-data-dir=${userDir}`, 'about:blank'],
      { stdio: 'ignore' },
    );
    let cdp: CdpClient | null = null;
    const pageErrors: string[] = [];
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
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      cdp.on('Runtime.exceptionThrown', (ev) => pageErrors.push(JSON.stringify(ev['exceptionDetails'])));

      // A. Cold non-settings boot: 0B of settings.js, feedback.js, provider_onboarding.js, index.js, or sibling plugins.
      await cdp.send('Page.navigate', { url: `${origin}/` });
      await waitUntil(async () => evalJs<boolean>(cdp!, `Boolean(document.querySelector('[data-s3d="alpha"]'))`), 'alpha mounted');
      await sleep(120);
      for (const forbidden of ['/settings.js', '/feedback.js', '/workbench/1111111111111111/ui/dist/omnibox.js', '/provider_onboarding.js', '/versions.js', '/workbench/1111111111111111/ui/dist/index.js', '/beta/', '/gamma/', '/delta/', '/framed/', '/offmod/']) {
        assert.equal(assetHits.some((u) => u.includes(forbidden)), false, `cold boot must not fetch ${forbidden}`);
      }
      const favHref = await evalJs<string>(cdp, `document.querySelector('link[rel="icon"]')?.getAttribute('href') ?? ''`);
      assert.match(favHref, /^\/favicon\.svg\?v=[0-9a-f]{6}-[0-9a-f]{6}-[0-9a-f]{6}-r\d+$/);

      // B. Nav-chunk intent prefetch gates & triggers.
      await evalJs(cdp, `(() => {
        for (const id of ['beta', 'gamma', 'framed', 'settings']) {
          const btn = document.querySelector('button[data-slot-id="' + id + '"]');
          btn.dispatchEvent(new PointerEvent('pointerover', { bubbles: true, isPrimary: true }));
          btn.dispatchEvent(new PointerEvent('pointerout', { bubbles: true, isPrimary: true }));
        }
        const fb = document.getElementById('imp-wb-feedback-btn');
        fb.dispatchEvent(new PointerEvent('pointerenter', { bubbles: false, isPrimary: true }));
        fb.dispatchEvent(new PointerEvent('pointerleave', { bubbles: false, isPrimary: true }));
      })()`);
      await sleep(130);
      assert.equal(assetHits.some((u) => u.includes('/beta/') || u.includes('/gamma/') || u.includes('/framed/') || u.includes('/settings.js') || u.includes('/feedback.js')), false, '<80ms sweep fires 0 imports');

      // Ring 2/3 frame page fires 0 main-frame imports.
      await evalJs(cdp, `document.querySelector('button[data-slot-id="framed"]').dispatchEvent(new PointerEvent('pointerover', { bubbles: true, isPrimary: true }))`);
      await sleep(120);
      await evalJs(cdp, `(() => {
        const btn = document.querySelector('button[data-slot-id="framed"]');
        btn.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, button: 0 }));
        btn.dispatchEvent(new PointerEvent('pointerout', { bubbles: true, isPrimary: true }));
      })()`);
      await sleep(60);
      assert.equal(assetHits.some((u) => u.includes('/framed/')), false, 'mode:frame page fires 0 main-frame imports');

      // saveData, 3g, and offline suppress dwell & pointerdown.
      for (const conn of [{ saveData: true, effectiveType: '4g' }, { saveData: false, effectiveType: '3g' }, { saveData: false, effectiveType: 'slow-2g' }]) {
        await evalJs(cdp, `(() => {
          const btn = document.querySelector('button[data-slot-id="beta"]');
          btn.dispatchEvent(new PointerEvent('pointerout', { bubbles: true, isPrimary: true }));
          Object.defineProperty(navigator, 'connection', { configurable: true, value: ${JSON.stringify(conn)} });
          btn.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, button: 0 }));
          btn.dispatchEvent(new PointerEvent('pointerover', { bubbles: true, isPrimary: true }));
        })()`);
        await sleep(110);
        assert.equal(assetHits.some((u) => u.includes('/beta/')), false, `${JSON.stringify(conn)} must suppress prefetch`);
      }
      await evalJs(cdp, `(() => {
        const btn = document.querySelector('button[data-slot-id="beta"]');
        btn.dispatchEvent(new PointerEvent('pointerout', { bubbles: true, isPrimary: true }));
        Object.defineProperty(navigator, 'connection', { configurable: true, value: { saveData: false, effectiveType: '4g' } });
        Object.defineProperty(navigator, 'onLine', { configurable: true, value: false });
        window.dispatchEvent(new Event('offline'));
        btn.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, button: 0 }));
      })()`);
      await sleep(80);
      assert.equal(assetHits.some((u) => u.includes('/beta/')), false, 'offline suppresses prefetch');
      await evalJs(cdp, `(() => { Object.defineProperty(navigator, 'onLine', { configurable: true, value: true }); window.dispatchEvent(new Event('online')); })()`);

      // >=80ms dwell on beta warms once & coalesces with click.
      await evalJs(cdp, `document.querySelector('button[data-slot-id="beta"]').dispatchEvent(new PointerEvent('pointerover', { bubbles: true, isPrimary: true }))`);
      await waitUntil(async () => assetHits.filter((u) => u.includes('/beta/')).length === 1, 'beta dwell prefetch');
      await evalJs(cdp, `document.querySelector('button[data-slot-id="beta"]').click()`);
      await waitUntil(async () => evalJs<boolean>(cdp!, `Boolean(document.querySelector('[data-s3d="beta"]'))`), 'beta mounted');
      assert.equal(assetHits.filter((u) => u.includes('/beta/')).length, 1, 'beta imported strictly once');

      // 0ms pointerdown on gamma warms immediately (once).
      await evalJs(cdp, `document.querySelector('button[data-slot-id="gamma"]').dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, button: 0 }))`);
      await waitUntil(async () => assetHits.filter((u) => u.includes('/gamma/')).length === 1, 'gamma pointerdown prefetch');

      // Omnibox `>` page highlight >=80ms dwell warms delta once (while <80ms closes without warming).
      await evalJs(cdp, `(() => {
        const om = window.__impWorkbench.omnibox.element;
        const inp = om.inputElement;
        inp.focus();
        om.value = '>delta';
        inp.setSelectionRange?.(6, 6);
        inp.dispatchEvent(new InputEvent('input', { bubbles: true, data: '>delta', inputType: 'insertText' }));
      })()`);
      await waitUntil(async () => assetHits.filter((u) => u.includes('/delta/')).length === 1, 'delta omnibox > dwell prefetch');
      await evalJs(cdp, `window.__impWorkbench.omnibox.element.inputElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))`);

      // C. Lazy settings.js & feedback.js open parity + CLS <= 0.01.
      assert.equal(assetHits.some((u) => u.includes('/settings.js') || u.includes('/feedback.js')), false, 'settings/feedback still 0B before open');
      await evalJs(cdp, `(() => {
        window.__s3dCls = 0;
        new PerformanceObserver((list) => {
          for (const e of list.getEntries()) { if (!e.hadRecentInput) window.__s3dCls += e.value; }
        }).observe({ type: 'layout-shift', buffered: false });
        document.querySelector('button[data-slot-id="settings"]').click();
      })()`);
      await waitUntil(
        async () => evalJs<boolean>(cdp!, `Boolean(document.querySelector('[data-widget="workbench.settings"]')?.textContent?.includes('Appearance'))`),
        'lazy settings rendered',
      );
      assert.equal(assetHits.filter((u) => u.endsWith('/settings.js')).length, 1, 'settings.js imported once');

      await evalJs(cdp, `window.__impWorkbench.dispatcher.dispatch('workbench.feedback.open', undefined, { source: 'keyboard' })`);
      await waitUntil(
        async () => evalJs<boolean>(cdp!, `Boolean(document.getElementById('workbench-feedback-dialog')?.open)`),
        'lazy feedback dialog opened',
      );
      assert.equal(assetHits.filter((u) => u.endsWith('/feedback.js')).length, 1, 'feedback.js imported once');
      await evalJs(cdp, `document.getElementById('workbench-feedback-dialog').dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))`);
      const cls = await evalJs<number>(cdp, `window.__s3dCls ?? 0`);
      assert.ok(cls <= 0.01, `CLS must be <= 0.01, got ${cls}`);

      // D. Hot-reload SW registration, /api/* exclusion, v1->v2 rollover, loop-guarded onVersionMiss preserving IDB outbox/drafts/blobs, and <=100ms purge.
      await evalJs(cdp, `window.__s3dHoldIdle = false; window.__s3dFlushIdle();`);
      await waitUntil(
        async () => evalJs<boolean>(cdp!, `(async () => Boolean(navigator.serviceWorker.controller) && (await caches.keys()).includes('imp-sw-v2:s3d-inst:ver:s3d-build-v1'))()`),
        'hot-reload SW registered & precached v1',
      );
      const apiCached = await evalJs<boolean>(cdp, `(async () => {
        await fetch('/api/version');
        for (const k of await caches.keys()) {
          const c = await caches.open(k);
          for (const r of await c.keys()) { if (new URL(r.url).pathname.startsWith('/api/')) return true; }
        }
        return false;
      })()`);
      assert.equal(apiCached, false, 'SW never caches /api/*');

      await evalJs(cdp, `(async () => {
        await new Promise((res, rej) => {
          const req = indexedDB.open('imp-s3d-user-work', 1);
          req.onupgradeneeded = () => {
            const db = req.result;
            for (const s of ['outbox', 'drafts', 'blobs']) db.createObjectStore(s);
          };
          req.onsuccess = () => {
            const db = req.result;
            const tx = db.transaction(['outbox', 'drafts', 'blobs'], 'readwrite');
            tx.objectStore('outbox').put({ op: 'reply-1' }, 'op1');
            tx.objectStore('drafts').put({ text: 'unsent draft' }, 'omni');
            tx.objectStore('blobs').put(new Blob(['staged-bytes'], { type: 'text/plain' }), 'b1');
            tx.oncomplete = () => { db.close(); res(true); };
            tx.onerror = () => rej(tx.error);
          };
          req.onerror = () => rej(req.error);
        });
      })()`);

      // Roll server build to v2, evict pinned v1 bucket, request evicted v1 chunk -> VERSION_MISS -> single reload onto v2 (no loop).
      activeVersion = 's3d-build-v2';
      const reloadsBefore = shellReloads;
      await evalJs(cdp, `(async () => {
        await caches.delete('imp-sw-v2:s3d-inst:ver:s3d-build-v1');
        await fetch('/plugin-assets/workbench/1111111111111111/ui/dist/evicted-lazy.js').catch(() => null);
      })()`);
      await waitUntil(
        async () => evalJs<boolean>(cdp!, `document.querySelector('meta[name="imp-ui-build-id"]')?.getAttribute('content') === 's3d-build-v2' && !location.search.includes('_imp_vmiss')`),
        'onVersionMiss reloaded once onto v2 and stripped _imp_vmiss',
      );
      assert.equal(shellReloads - reloadsBefore, 1, 'onVersionMiss reloaded strictly once');

      await evalJs(cdp, `window.__s3dHoldIdle = false; window.__s3dFlushIdle();`);
      await waitUntil(
        async () => evalJs<boolean>(cdp!, `(async () => (await caches.keys()).includes('imp-sw-v2:s3d-inst:ver:s3d-build-v2'))()`),
        'hot-reload SW rolled over to v2',
      );

      // Verify same-version loop guard blocks a second reload when `_imp_vmiss=s3d-build-v2` was already consumed.
      let guardedNavs = 0;
      cdp.on('Page.frameNavigated', (ev) => {
        const f = ev['frame'] as { parentId?: string } | undefined;
        if (!f?.parentId) guardedNavs++;
      });
      await cdp.send('Page.navigate', { url: `${origin}/?_imp_vmiss=s3d-build-v2` });
      await waitUntil(async () => evalJs<boolean>(cdp!, `Boolean(document.querySelector('[data-s3d="alpha"]')) && !location.search.includes('_imp_vmiss')`), 'guarded v2 loaded');
      await evalJs(cdp, `window.__s3dHoldIdle = false; window.__s3dFlushIdle();`);
      await waitUntil(async () => evalJs<boolean>(cdp!, `(async () => (await caches.keys()).includes('imp-sw-v2:s3d-inst:ver:s3d-build-v2'))()`), 'v2 pinned');
      const navsBefore = guardedNavs;
      await evalJs(cdp, `(async () => {
        await caches.delete('imp-sw-v2:s3d-inst:ver:s3d-build-v2');
        await fetch('/plugin-assets/workbench/2222222222222222/ui/dist/evicted-lazy.js').catch(() => null);
      })()`);
      await sleep(300);
      assert.equal(guardedNavs, navsBefore, `loop guard prevents second reload for same uiVersion (${JSON.stringify(shellUrls)})`);
      assert.equal(shellUrls.filter((u) => u.includes('_imp_vmiss=s3d-build-v2')).length <= 1, true, `no repeat _imp_vmiss=s3d-build-v2 reload: ${JSON.stringify(shellUrls)}`);

      const preserved = await evalJs<{ outbox: string; draft: string; blobSize: number }>(cdp, `(async () => {
        return await new Promise((res, rej) => {
          const req = indexedDB.open('imp-s3d-user-work', 1);
          req.onsuccess = () => {
            const db = req.result;
            const tx = db.transaction(['outbox', 'drafts', 'blobs'], 'readonly');
            const r1 = tx.objectStore('outbox').get('op1');
            const r2 = tx.objectStore('drafts').get('omni');
            const r3 = tx.objectStore('blobs').get('b1');
            tx.oncomplete = () => { db.close(); res({ outbox: r1.result?.op ?? '', draft: r2.result?.text ?? '', blobSize: r3.result?.size ?? 0 }); };
            tx.onerror = () => rej(tx.error);
          };
          req.onerror = () => rej(req.error);
        });
      })()`);
      assert.deepEqual(preserved, { outbox: 'reply-1', draft: 'unsent draft', blobSize: 12 });

      // Direct /?view=settings cold boot loads settings.js immediately without feedback.js.
      assetHits.length = 0;
      await cdp.send('Page.navigate', { url: `${origin}/?view=settings` });
      await waitUntil(
        async () => evalJs<boolean>(cdp!, `Boolean(document.querySelector('[data-widget="workbench.settings"]')?.textContent?.includes('Appearance'))`),
        'direct /?view=settings rendered',
      );
      assert.equal(assetHits.some((u) => u.endsWith('/feedback.js')), false, 'direct /?view=settings skips feedback.js');

      // Re-warm and assert <=100ms sign-out/auth purge.
      await evalJs(cdp, `window.__s3dHoldIdle = false; window.__s3dFlushIdle();`);
      await waitUntil(async () => evalJs<boolean>(cdp!, `(async () => (await caches.keys()).includes('imp-sw-v2:s3d-inst:ver:s3d-build-v2'))()`), 'v2 rewarmed');
      const purgeMs = await evalJs<number>(cdp, `(async () => {
        const { purgeServiceWorkerCaches } = await import('/assets/0123456789abcdef/ui/core/sw.js');
        const t0 = performance.now();
        await purgeServiceWorkerCaches({ instanceId: 's3d-inst', scope: '${origin}/' });
        return performance.now() - t0;
      })()`);
      const remaining = await evalJs<string[]>(cdp, `caches.keys()`);
      assert.deepEqual(remaining.filter((k) => k.startsWith('imp-sw-')), []);
      assert.ok(purgeMs <= 100, `SW auth purge must settle <= 100ms, got ${purgeMs.toFixed(1)}ms`);
      assert.deepEqual(pageErrors, [], `unexpected page errors: ${pageErrors.join('\n')}`);
    } finally {
      cdp?.close();
      for (const r of sseClients) { try { r.end(); } catch { /* ignore */ } }
      await new Promise<void>((res) => httpSrv.close(() => res()));
      if (chr.exitCode === null) {
        chr.kill('SIGTERM');
        await Promise.race([new Promise((r) => chr.once('exit', r)), sleep(1500)]);
        if (chr.exitCode === null) chr.kill('SIGKILL');
      }
      rmSync(userDir, { recursive: true, force: true });
    }
  });

  it('4. live imp server (S3c ESM pack + --hot-reload): excludes settings.js & feedback.js from packed boot.js, lazy-loads with 0 duplicate instantiation, and activates hot-reload SW', async (t) => {
    const chromeBin = findChromeBin();
    const impBin = resolveImpBinary();
    if (!chromeBin || !impBin) {
      if (process.env['IMP_REQUIRE_CDP'] === '1') {
        assert.fail(
          `IMP_REQUIRE_CDP=1 requires headless Chrome (${chromeBin ?? 'missing'}) and IMP_BIN (${impBin ?? 'missing'})`,
        );
      }
      t.skip('requires headless Chrome and prebuilt imp binary');
      return;
    }
    const tmp = mkdtempSync(join(resolveTmpParent(), 'imp-s3d-live-'));
    for (const d of ['home', 'xdg', 'state', 'data']) mkdirSync(join(tmp, d), { recursive: true });
    const cfg = join(tmp, 'xdg', 'config.toml');
    writeFileSync(cfg, '[ui]\ndeveloper_mode = true\nuser_name = "tester"\nhot_reload = true\npoll_ms = 250\n[ui.feedback]\nchannel = "feedback"\n', { mode: 0o600 });
    const port = await allocPort();
    const baseUrl = `http://127.0.0.1:${port}`;
    const env: NodeJS.ProcessEnv = { ...process.env };
    for (const k of Object.keys(env)) if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
    Object.assign(env, {
      HOME: join(tmp, 'home'),
      XDG_CONFIG_HOME: join(tmp, 'xdg'),
      XDG_STATE_HOME: join(tmp, 'state'),
      IMP_REPO_ROOT: REPO_ROOT,
      IMP_UI_ASSETS_ROOT: REPO_ROOT,
      IMP_STORE_NO_DAEMON: '1',
    });
    const srv = spawn(impBin, ['serve', 'ui', '--config', cfg, '--state', join(tmp, 'data', 'store.db'), '--bind', '127.0.0.1', '--port', String(port), '--no-auth'], {
      cwd: REPO_ROOT, env, stdio: ['ignore', 'pipe', 'pipe'],
    });
    const cPort = await allocPort();
    const cDir = mkdtempSync(join(resolveTmpParent(), 'imp-s3d-live-c-'));
    const chr = spawn(chromeBin, ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', `--remote-debugging-port=${cPort}`, `--user-data-dir=${cDir}`, 'about:blank'], { stdio: 'ignore' });
    let cdp: CdpClient | null = null;
    try {
      await waitUntil(async () => { try { return (await fetch(`${baseUrl}/readyz`)).ok; } catch { return false; } }, 'live imp ready', 15_000);
      const mf = (await (await fetch(`${baseUrl}/api/mvp/plugins`)).json()) as {
        ui_version: string;
        enabled: Array<{ name: string; bootUrl?: string }>;
      };
      assert.ok(mf.ui_version, 'ui_version present');
      const wbEntry = mf.enabled.find((e) => e.name === 'workbench');
      assert.ok(wbEntry?.bootUrl, 'workbench bootUrl present');
      const bootBody = await (await fetch(`${baseUrl}${wbEntry!.bootUrl}`)).text();
      assert.doesNotMatch(
        bootBody,
        /function\s+mountWorkbenchSettings\b|export\s*\{[^}]*\bmountWorkbenchSettings\b/,
        'S3c packed boot.js excludes settings.ts definition/export',
      );
      assert.doesNotMatch(
        bootBody,
        /function\s+createWorkbenchFeedback\b|export\s*\{[^}]*\bcreateWorkbenchFeedback\b/,
        'S3c packed boot.js excludes feedback.ts definition/export',
      );

      let wsUrl = '';
      for (let i = 0; i < 120 && !wsUrl; i++) {
        try {
          const list = (await (await fetch(`http://127.0.0.1:${cPort}/json/list`)).json()) as Array<{ type?: string; webSocketDebuggerUrl?: string }>;
          wsUrl = list.find((x) => x.type === 'page')?.webSocketDebuggerUrl ?? '';
        } catch { /* retry */ }
        if (!wsUrl) await sleep(50);
      }
      cdp = await openCdp(wsUrl);
      const requested: string[] = [];
      const errs: string[] = [];
      await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable'), cdp.send('Network.enable')]);
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      cdp.on('Network.requestWillBeSent', (ev) => {
        const req = ev['request'] as { url?: string } | undefined;
        if (req?.url) requested.push(req.url);
      });
      cdp.on('Runtime.exceptionThrown', (ev) => errs.push(JSON.stringify(ev['exceptionDetails'])));

      await cdp.send('Page.navigate', { url: `${baseUrl}/` });
      await waitUntil(async () => evalJs<boolean>(cdp!, `Boolean(window.__impWorkbench && document.querySelector('button[data-slot-id="settings"]'))`), 'live shell mounted', 12_000);
      const eagerLazyUrls = requested.filter((u) => u.endsWith('/ui/dist/settings.js') || u.endsWith('/ui/dist/feedback.js'));
      assert.deepEqual(
        eagerLazyUrls,
        [],
        `cold live boot fetches 0 settings.js/feedback.js (impBin=${impBin}, matched=${JSON.stringify(eagerLazyUrls)})`,
      );

      await waitUntil(
        async () => evalJs<boolean>(cdp!, `(async () => Boolean(navigator.serviceWorker.controller) && (await caches.keys()).some((k) => k.endsWith(':ver:${mf.ui_version}')))()`),
        'live hot-reload SW precached current uiVersion',
        12_000,
      );

      await evalJs(cdp, `(() => {
        window.__s3dCls = 0;
        new PerformanceObserver((list) => {
          for (const e of list.getEntries()) { if (!e.hadRecentInput) window.__s3dCls += e.value; }
        }).observe({ type: 'layout-shift', buffered: false });
        document.querySelector('button[data-slot-id="settings"]').click();
      })()`);
      await waitUntil(async () => evalJs<boolean>(cdp!, `Boolean(document.querySelector('[data-widget="workbench.settings"]'))`), 'live settings mounted');
      assert.equal(requested.filter((u) => u.endsWith('/ui/dist/settings.js')).length, 1, 'packed settings.js loaded once');
      await evalJs(cdp, `window.__impWorkbench.dispatcher.dispatch('workbench.feedback.open', undefined, { source: 'keyboard' })`);
      await waitUntil(async () => evalJs<boolean>(cdp!, `Boolean(document.getElementById('workbench-feedback-dialog')?.open)`), 'live feedback mounted');
      assert.equal(requested.filter((u) => u.endsWith('/ui/dist/feedback.js')).length, 1, 'packed feedback.js loaded once');
      const liveCls = await evalJs<number>(cdp, `window.__s3dCls ?? 0`);
      assert.ok(liveCls <= 0.01, `live packed CLS must be <= 0.01, got ${liveCls}`);
      assert.deepEqual(errs, [], `0 runtime errors under packed S3c + hot-reload SW: ${errs.join('\n')}`);
    } finally {
      cdp?.close();
      for (const proc of [chr, srv]) {
        if (proc.exitCode === null) {
          proc.kill('SIGTERM');
          await Promise.race([new Promise((r) => proc.once('exit', r)), sleep(1500)]);
          if (proc.exitCode === null) proc.kill('SIGKILL');
        }
      }
      rmSync(cDir, { recursive: true, force: true });
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it('5. M0.4 CDP: lazy omnibox submit/focus/open-change during upgrade, fresh split /api/settings on refresh/persist/clearOfflineCache, and active-filter pill on /?q= deep-link', async () => {
    const chromeBin = findChromeBin();
    assert.ok(chromeBin, 'headless Chromium required for M0.4 CDP verification');

    const port = await allocPort();
    const origin = `http://127.0.0.1:${port}`;
    const psha = '3333333333333333';
    const importMap = {
      imports: {
        '@imp/theme': '/assets/0123456789abcdef/ui/theme/index.js',
        '@imp/core/': '/assets/0123456789abcdef/ui/core/',
        '@imp/components/': '/assets/0123456789abcdef/ui/components/',
      },
    };
    const manifest = {
      ok: true,
      ui_version: 'm04-v1',
      asset_manifest_hash: '0123456789abcdef',
      shell_url: '/shell.html',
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
            omnibox: true, focus: true, search: { enabled: true, label: 'Settings', placeholder: 'Search settings', icon: 'settings' },
          }],
        },
        {
          name: 'alpha', sha16: psha, trust: 'first-party', ring: 'ring1a',
          entryUrl: `/plugin-assets/alpha/${psha}/ui/dist/index.js`,
          assetUrls: [`/plugin-assets/alpha/${psha}/ui/dist/index.js`],
          omnibox: { enabled: true },
          pages: [{
            id: 'alpha', plugin: 'alpha', title: 'Alpha', description: 'Alpha page',
            icon: 'message-square', ariaLabel: 'Alpha', nav: 'primary', navOrder: 10, defaultPriority: 10,
            mode: 'module', layout: 'pane', widget: 'alpha.main',
            params: ['q', 'filter'], filterParams: ['q', 'filter'],
            omnibox: true, focus: true, search: { enabled: true, label: 'Alpha', placeholder: 'Search alpha', icon: 'search' },
          }],
        },
      ],
    };
    const alphaSrc = `
      import { registerPageSearch } from '@imp/components/omnibox.js';
      export function registerWorkbenchPlugin(wb) {
        window.__m04Sent = window.__m04Sent || [];
        if (!location.search.includes('nocomposer=1')) {
          wb.registerPlugin({
            plugin: 'alpha',
            composer: { commandId: 'alpha.message.send', targetPageId: 'alpha' },
            commands: [{
              id: 'alpha.message.send', title: 'Send', description: 'Send', category: 'Alpha',
              door: 'two-way', capabilities: [],
              run: async (args) => { window.__m04Sent.push(args); return { ok: true }; },
            }],
          });
        }
        wb.registerWidget('alpha.main', (el) => {
          const d = document.createElement('div');
          d.dataset.m04 = 'alpha';
          d.textContent = 'Alpha ready';
          el.append(d);
          registerPageSearch(el, {
            getFilter: () => wb.params.peek().q || '',
            applyFilter: (q) => wb.setParams({ q }, { history: 'replace' }),
            clearFilter: () => wb.setParams({ q: '' }, { history: 'replace' }),
            getItems: () => [],
          });
        });
      }
    `;
    const shellHtml = `<!doctype html><html><head><meta charset="utf-8">
<meta name="imp-ui-build-id" content="m04-v1">
<meta name="imp-asset-manifest" content="0123456789abcdef">
<meta name="imp-instance-id" content="m04-inst">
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
<script type="module" src="/plugin-assets/workbench/${psha}/ui/dist/boot.js"></script>
</body></html>`;

    let srvHash = 'h1';
    let srvScheme = 'dark';
    const schemaHash = 'deadbeef00000001';
    const makeSchemaField = () => ({
      path: 'ui.color_scheme', key: 'color_scheme', title: 'Color scheme', description: 'Color theme',
      owner: { kind: 'core', id: 'ui' }, control: 'enum',
      schema: { type: 'string', enum: ['system', 'light', 'dark'] },
      defaultValue: 'system', reload: 'hot', door: 'two-way', advanced: false,
    });
    const makeFull = () => ({
      file: { path: '/tmp/config.toml', exists: true, writable: true, baseHash: srvHash, overrideCount: 1 },
      sections: [{
        id: 'ui', category: 'appearance', title: 'Appearance', description: 'Theme', order: 10,
        fields: [{
          ...makeSchemaField(),
          effectiveValue: srvScheme, userValue: srvScheme, source: 'user',
          modified: true, locked: false, pendingRestart: false,
        }],
      }],
      pendingRestartKeys: [], allowRestart: false, unmodeledSections: [],
    });

    let omniMode: 'pass' | 'hold' | 'fail' = 'pass';
    let heldOmni: Array<() => void> = [];
    let omniReqs = 0;
    const settingsHits: string[] = [];
    const sseClients = new Set<ServerResponse>();

    const httpSrv: Server = createHttpServer((req, res) => {
      const u = new URL(req.url ?? '/', origin);
      const p = u.pathname;
      if (p === '/' || p === '/shell.html') {
        res.writeHead(200, { 'content-type': MIME['.html']!, 'cache-control': 'no-store' });
        res.end(shellHtml);
        return;
      }
      if (p.startsWith('/api/')) {
        if (p === '/api/events') {
          res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-store', connection: 'keep-alive' });
          res.write(`event: hello\ndata: ${JSON.stringify({ store_uid: 'm04-uid', seq: 1, schema_version: 1, ui_version: 'm04-v1' })}\n\n`);
          sseClients.add(res);
          req.on('close', () => sseClients.delete(res));
          return;
        }
        res.setHeader('content-type', MIME['.json']!);
        res.setHeader('cache-control', 'no-store');
        if (p === '/api/settings' && req.method === 'PATCH') {
          let raw = '';
          req.on('data', (c) => { raw += String(c); });
          req.on('end', () => {
            const body = JSON.parse(raw) as { ops?: Array<{ path: string; value?: string }> };
            const op = body.ops?.[0];
            if (op?.path === 'ui.color_scheme' && typeof op.value === 'string') srvScheme = op.value;
            srvHash = 'h3';
            settingsHits.push('PATCH /api/settings');
            res.end(JSON.stringify({ ok: true, snapshot: makeFull(), changedPaths: ['ui.color_scheme'], pendingRestartKeys: [] }));
          });
          return;
        }
        if (p === '/api/settings') {
          const view = u.searchParams.get('view') ?? '';
          settingsHits.push(`GET ${p}${u.search}`);
          if (view === 'values') {
            res.end(JSON.stringify({
              view: 'values', schemaHash,
              file: { path: '/tmp/config.toml', exists: true, writable: true, baseHash: srvHash, overrideCount: 1 },
              pendingRestartKeys: [], allowRestart: false,
              values: { ui: { color_scheme: srvScheme } },
            }));
          } else if (view === 'schema') {
            res.end(JSON.stringify({
              view: 'schema', schemaHash,
              sections: [{ id: 'ui', category: 'appearance', title: 'Appearance', description: 'Theme', order: 10, fields: [makeSchemaField()] }],
            }));
          } else {
            res.end(JSON.stringify(makeFull()));
          }
          return;
        }
        if (p === '/api/version') {
          res.end(JSON.stringify({ ui_version: 'm04-v1', asset_manifest_hash: '0123456789abcdef', build_id: 'm04-v1', schema_version: 1, min_client_schema_version: 1 }));
        } else if (p === '/api/mvp/plugins') {
          res.end(JSON.stringify(manifest));
        } else if (p === '/api/hello') {
          res.end(JSON.stringify({ ok: true, capabilities: [], auth_required: false, principal: 'tester', instance_id: 'm04-inst' }));
        } else if (p === '/api/read') {
          res.end(JSON.stringify({ ok: true, seq: 1, results: [], nodes: [], edges: [] }));
        } else {
          res.end(JSON.stringify({ ok: true, items: [], messages: [], channels: [], stores: [], has_more: false }));
        }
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
          res.writeHead(200, { 'content-type': MIME['.js']!, 'cache-control': 'no-store' });
          res.end(readFileSync(fp));
          return;
        }
      }
      const wbM = /^\/plugin-assets\/workbench\/[0-9a-f]{16}\/ui\/dist\/(.+)$/.exec(p);
      if (wbM) {
        let sub = wbM[1]!;
        if (!sub.endsWith('.js')) sub += '.js';
        const fp = resolve(WB_UI, 'dist', sub);
        if (existsSync(fp)) {
          const send = (): void => {
            res.writeHead(200, { 'content-type': MIME['.js']!, 'cache-control': 'no-store' });
            res.end(readFileSync(fp));
          };
          if (sub === 'omnibox.js') {
            omniReqs++;
            if (omniMode === 'fail') { res.writeHead(503, { 'cache-control': 'no-store' }); res.end('offline'); return; }
            if (omniMode === 'hold') { heldOmni.push(send); return; }
          }
          send();
          return;
        }
      }
      if (p === `/plugin-assets/alpha/${psha}/ui/dist/index.js`) {
        res.writeHead(200, { 'content-type': MIME['.js']!, 'cache-control': 'no-store' });
        res.end(alphaSrc);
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
    });
    await new Promise<void>((res) => httpSrv.listen(port, '127.0.0.1', res));

    const cPort = await allocPort();
    const userDir = mkdtempSync(join(resolveTmpParent(), 'imp-m04-cdp-'));
    const chr: ChildProcess = spawn(
      chromeBin,
      ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', `--remote-debugging-port=${cPort}`, `--user-data-dir=${userDir}`, 'about:blank'],
      { stdio: 'ignore' },
    );
    let cdp: CdpClient | null = null;
    const releaseOmni = (): void => { omniMode = 'pass'; for (const fn of heldOmni.splice(0)) fn(); };
    try {
      let wsUrl = '';
      for (let i = 0; i < 120 && !wsUrl; i++) {
        try {
          const list = (await (await fetch(`http://127.0.0.1:${cPort}/json/list`)).json()) as Array<{ type?: string; webSocketDebuggerUrl?: string }>;
          wsUrl = list.find((t) => t.type === 'page')?.webSocketDebuggerUrl ?? '';
        } catch { /* retry */ }
        if (!wsUrl) await sleep(50);
      }
      assert.ok(wsUrl, 'CDP page target');
      cdp = await openCdp(wsUrl);
      await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable')]);

      // (a) P1-1: submit-during-upgrade preserves draft while held, replays & clears once omnibox.js loads.
      omniMode = 'hold'; omniReqs = 0; heldOmni = [];
      await cdp.send('Page.navigate', { url: `${origin}/` });
      await waitUntil(() => evalJs<boolean>(cdp!, `Boolean(window.__impWorkbench && document.querySelector('[data-m04="alpha"]'))`), 'alpha boot');
      assert.equal(omniReqs, 0, 'clean cold / must not request omnibox.js');
      await evalJs(cdp, `(() => {
        const box = document.getElementById('workbench-omnibox');
        box.inputElement.focus();
        box.value = 'hello queued';
        box.inputElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }));
      })()`);
      await waitUntil(() => Promise.resolve(heldOmni.length > 0), 'omnibox.js held');
      assert.equal(await evalJs<string>(cdp, `document.getElementById('workbench-omnibox').value`), 'hello queued', 'Enter during in-flight import must not wipe draft');
      await evalJs(cdp, `window.__impWorkbench.setParams({ view: 'settings' })`);
      releaseOmni();
      await waitUntil(() => evalJs<boolean>(cdp!, `Boolean(document.querySelector('.imp-wb-omnibox-meta'))`), 'omnibox upgraded');
      await waitUntil(() => evalJs<boolean>(cdp!, `(window.__m04Sent?.length ?? 0) === 1`), 'queued submit dispatched');
      const sent0 = await evalJs<Record<string, unknown>>(cdp, `window.__m04Sent[0]`);
      assert.equal(sent0['text'] ?? sent0['body'] ?? sent0['value'], 'hello queued');
      assert.equal(sent0['sourceView'], 'alpha', 'submit-during-upgrade preserves submit-time sourceView');
      assert.equal(await evalJs<string>(cdp, `document.getElementById('workbench-omnibox').value`), '', 'accepted replay clears omnibox');

      // (b) P1-1: focus(true) + typing during upgrade does NOT select-all; imp-open-change triggers load.
      omniMode = 'hold'; omniReqs = 0; heldOmni = [];
      await cdp.send('Page.navigate', { url: `${origin}/` });
      await waitUntil(() => evalJs<boolean>(cdp!, `Boolean(window.__impWorkbench && document.querySelector('[data-m04="alpha"]'))`), 'alpha boot 2');
      await evalJs(cdp, `document.getElementById('workbench-omnibox').dispatchEvent(new CustomEvent('imp-open-change', { bubbles: true, detail: { open: true } }))`);
      await waitUntil(() => Promise.resolve(heldOmni.length > 0), 'imp-open-change triggers omnibox.js');
      await evalJs(cdp, `(() => {
        const wb = window.__impWorkbench;
        wb.omnibox.focus(true);
        wb.omnibox.element.value = 'abc';
        wb.omnibox.element.inputElement.setSelectionRange(3, 3);
      })()`);
      releaseOmni();
      await waitUntil(() => evalJs<boolean>(cdp!, `Boolean(document.querySelector('.imp-wb-omnibox-meta'))`), 'omnibox upgraded 2');
      const sel = await evalJs<[number, number, string]>(cdp, `(() => {
        const el = document.getElementById('workbench-omnibox').inputElement;
        return [el.selectionStart, el.selectionEnd, el.value];
      })()`);
      assert.deepEqual(sel, [3, 3, 'abc'], 'focus(true) must not select-all text typed during upgrade');

      // (c) P1-1: failed omnibox.js import preserves draft on Enter; rejected submit (no composer) preserves draft.
      omniMode = 'fail'; omniReqs = 0;
      await cdp.send('Page.navigate', { url: `${origin}/` });
      await waitUntil(() => evalJs<boolean>(cdp!, `Boolean(window.__impWorkbench && document.querySelector('[data-m04="alpha"]'))`), 'alpha boot 3');
      await evalJs(cdp, `(() => {
        const box = document.getElementById('workbench-omnibox');
        box.value = 'keep on fail';
        box.inputElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }));
      })()`);
      await waitUntil(() => Promise.resolve(omniReqs > 0), 'omnibox.js failed req');
      await sleep(100);
      assert.equal(await evalJs<string>(cdp, `document.getElementById('workbench-omnibox').value`), 'keep on fail');

      omniMode = 'hold'; omniReqs = 0; heldOmni = [];
      await cdp.send('Page.navigate', { url: `${origin}/?nocomposer=1` });
      await waitUntil(() => evalJs<boolean>(cdp!, `Boolean(window.__impWorkbench && document.querySelector('[data-m04="alpha"]'))`), 'alpha boot nocomposer');
      await evalJs(cdp, `(() => {
        const box = document.getElementById('workbench-omnibox');
        box.value = 'keep on reject';
        box.dispatchEvent(new CustomEvent('imp-action', { bubbles: true, cancelable: true, detail: { id: 'submit', value: 'keep on reject' } }));
      })()`);
      await waitUntil(() => Promise.resolve(heldOmni.length > 0), 'omnibox.js held nocomposer');
      releaseOmni();
      await waitUntil(() => evalJs<boolean>(cdp!, `Boolean(document.querySelector('.imp-wb-omnibox-meta'))`), 'omnibox upgraded nocomposer');
      assert.equal(await evalJs<string>(cdp, `document.getElementById('workbench-omnibox').value`), 'keep on reject');

      // (d) P1-4: filtered deep-link /?view=alpha&q=needle renders .imp-wb-active-filter without opening omnibox.
      omniMode = 'pass'; omniReqs = 0;
      await cdp.send('Page.navigate', { url: `${origin}/?view=alpha&q=needle` });
      await waitUntil(() => evalJs<boolean>(cdp!, `Boolean(document.querySelector('.imp-wb-active-filter'))`), 'active filter pill on deep-link');
      const pillText = await evalJs<string>(cdp, `document.querySelector('.imp-wb-active-filter')?.textContent ?? ''`);
      assert.ok(pillText.includes('needle'), `expected filter pill to include needle, got ${pillText}`);
      assert.ok(omniReqs >= 1);

      // (e) P1-3 + P2-4: split /api/settings refresh, persistSetting, hydrateSettings, and clearOfflineCache.
      srvHash = 'h1'; srvScheme = 'dark'; settingsHits.length = 0;
      await cdp.send('Page.navigate', { url: `${origin}/` });
      await waitUntil(() => evalJs<boolean>(cdp!, `Boolean(window.__impWorkbench?.settingsSnapshot.peek())`), 'boot settings values');
      await waitUntil(() => Promise.resolve(settingsHits.includes('GET /api/settings?view=values')), 'values GET');
      assert.equal(settingsHits.includes('GET /api/settings?view=schema'), false, 'schema must stay lazy before Settings opens');

      settingsHits.length = 0;
      await evalJs(cdp, `window.__impWorkbench.setParams({ view: 'settings' })`);
      await waitUntil(() => evalJs<boolean>(cdp!, `Boolean(document.querySelector('[data-widget="workbench.settings"]'))`), 'settings mounted');
      await waitUntil(() => Promise.resolve(settingsHits.includes('GET /api/settings?view=schema')), 'schema GET on open');
      assert.equal(settingsHits.filter((h) => h === 'GET /api/settings?view=values').length, 0, 'ensureSettingsHydrated reuses boot values');

      // External edit -> workbench.refresh must fetch fresh ?view=values (not 0-request stale cache).
      srvHash = 'h2'; srvScheme = 'light'; settingsHits.length = 0;
      await evalJs(cdp, `window.__impWorkbench.dispatcher.dispatch('workbench.refresh', undefined, { source: 'keyboard' })`);
      assert.equal(settingsHits.filter((h) => h === 'GET /api/settings?view=values').length, 1, 'workbench.refresh fetches fresh values');
      assert.equal(await evalJs<string>(cdp, `window.__impWorkbench.settingsSnapshot.peek().file.baseHash`), 'h2');

      // persistSetting -> h3, then handle.hydrateSettings() fetches fresh values and does NOT revert to h2.
      const patchRes = await evalJs<{ ok: boolean }>(cdp, `window.__impWorkbench.persistSetting('ui.color_scheme', 'dark')`);
      assert.equal(patchRes.ok, true);
      settingsHits.length = 0;
      await evalJs(cdp, `window.__impWorkbench.hydrateSettings()`);
      assert.equal(settingsHits.filter((h) => h === 'GET /api/settings?view=values').length, 1, 'handle.hydrateSettings fetches fresh values');
      assert.equal(await evalJs<string>(cdp, `window.__impWorkbench.settingsSnapshot.peek().file.baseHash`), 'h3');
      assert.equal(await evalJs<string>(cdp, `window.__impWorkbench.settingsSnapshot.peek().sections[0].fields[0].effectiveValue`), 'dark');

      // clearOfflineCache clears settingsSchemaCache + latestSettingsValues + badge L1 key and re-fetches both.
      srvHash = 'h4'; srvScheme = 'light'; settingsHits.length = 0;
      const beforeBadges = await evalJs<string[]>(cdp, `(async () => {
        const { computePrincipalHash } = await import('/plugin-assets/workbench/${psha}/ui/dist/offline_cache.js');
        const key = 'imp-ui-v2:badges:m04-inst:' + computePrincipalHash('tester', false) + ':default';
        localStorage.setItem(key, JSON.stringify({ alpha: { text: '9', tone: 'neutral', variant: 'soft', kind: 'count' } }));
        document.querySelector('[data-disc-key="cat:offline-storage"]')?.click();
        return Object.keys(localStorage).filter((k) => k.startsWith('imp-ui-v2:badges:'));
      })()`);
      assert.ok(beforeBadges.length >= 1, 'expected seeded imp-ui-v2:badges:* key before clearOfflineCache');
      await waitUntil(() => evalJs<boolean>(cdp!, `Boolean(document.querySelector('[data-action="clear-offline-cache"]'))`), 'clear-offline-cache btn');
      await evalJs(cdp, `document.querySelector('[data-action="clear-offline-cache"]').click()`);
      await waitUntil(() => Promise.resolve(
        settingsHits.includes('GET /api/settings?view=values') && settingsHits.includes('GET /api/settings?view=schema'),
      ), 'clearOfflineCache re-fetches values + schema');
      await waitUntil(() => evalJs<boolean>(cdp!, `window.__impWorkbench.settingsSnapshot.peek()?.file.baseHash === 'h4'`), 'settings updated to h4');
      const leftoverBadges = await evalJs<string[]>(cdp, `Object.keys(localStorage).filter((k) => k.startsWith('imp-ui-v2:badges:'))`);
      assert.deepEqual(leftoverBadges, [], 'clearOfflineCache removes imp-ui-v2:badges:* L1 key');
    } finally {
      releaseOmni();
      cdp?.close();
      for (const s of sseClients) s.end();
      httpSrv.close();
      if (chr.exitCode === null) {
        chr.kill('SIGTERM');
        await Promise.race([new Promise((r) => chr.once('exit', r)), sleep(1500)]);
        if (chr.exitCode === null) chr.kill('SIGKILL');
      }
      rmSync(userDir, { recursive: true, force: true });
    }
  });
});
