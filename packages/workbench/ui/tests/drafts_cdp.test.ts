// Headless CDP regression tests for the lazy Omnibox Drafts view (/?view=drafts, task-371):
// 0B cold boot, /drafts + > Drafts + affordance, multi-view/channel/thread/task + attachment-only
// + chipDismissedToOmni drafts, click/Enter-to-resume (flush, exact route, focus & caret),
// reload & cross-tab sync, 0ms Discard + Undo + staged blob pin lifecycle, send auto-clear,
// legacy & unavailable-view fallback, sign-out/401/BC-purge/store-switch isolation, and
// 375x812 / 443x862 / 1440x900 density, >=44px coarse hit targets, 0px overflow, CLS <= 0.01.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readdirSync, readFileSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import { type Server, type ServerResponse, createServer as createHttpServer } from 'node:http';
import { type AddressInfo, createServer as createNetServer } from 'node:net';
import { dirname, extname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const WB_UI = resolve(TEST_DIR, '..');
const REPO_ROOT = resolve(TEST_DIR, '../../../..');
const SHA = '1111111111111111';
const NONCE = 'drafts-test-nonce-01';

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

async function waitUntil(fn: () => Promise<boolean> | boolean, label: string, timeoutMs = 12_000): Promise<void> {
  const end = Date.now() + timeoutMs;
  while (Date.now() < end) {
    if (await fn()) return;
    await sleep(30);
  }
  throw new Error(`timed out waiting for ${label}`);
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
      id?: number; method?: string; params?: Record<string, unknown>;
      result?: Record<string, unknown>; error?: { message?: string };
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
    send: (method, params) => new Promise((res, rej) => {
      const id = ++seq;
      const timer = setTimeout(() => {
        if (pending.delete(id)) rej(new Error(`CDP timeout: ${method} ${JSON.stringify(params ?? {}).slice(0, 120)}`));
      }, 20_000);
      pending.set(id, {
        res: (v) => { clearTimeout(timer); res(v); },
        rej: (e) => { clearTimeout(timer); rej(e); },
      });
      ws.send(JSON.stringify({ id, method, params }));
    }),
    on: (event, fn) => {
      const arr = listeners.get(event) ?? [];
      arr.push(fn);
      listeners.set(event, arr);
    },
    close: () => { try { ws.close(); } catch { /* ignore */ } },
  };
}

async function evalJs<T>(cdp: CdpClient, expression: string): Promise<T> {
  const out = await cdp.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
  if (out['exceptionDetails']) {
    throw new Error(`eval failed: ${JSON.stringify(out['exceptionDetails'])}`);
  }
  return (out['result'] as { value: T } | undefined)?.value as T;
}

async function setVp(c: CdpClient, width: number, height: number, mobile: boolean): Promise<void> {
  await c.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: mobile ? 2 : 1, mobile });
  await c.send('Emulation.setTouchEmulationEnabled', mobile ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
  await evalJs(c, 'new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
}

describe('Omnibox Drafts view CDP (task-371)', () => {
  it('covers lazy load, multi-context capture/resume, reload, cross-tab, discard+Undo pins, send clear, fallbacks, 3 viewports, and isolation', async () => {
    const chromeBin = findChromeBin();
    assert.ok(chromeBin, 'headless Chromium required for drafts CDP test');

    const port = await allocPort();
    const origin = `http://127.0.0.1:${port}`;
    let boardEnabled = true;
    let activeInstance = 'drafts-inst-a';
    let activeUser = 'alice';
    const assetHits: string[] = [];
    const pluginHits: string[] = [];
    const compCss = readdirSync(resolve(REPO_ROOT, 'clients/web/components'))
      .filter((f) => f.endsWith('.css') && f !== 'canvas_annotator.css' && f !== 'diff_view.css')
      .sort();

    const pluginModules: Record<string, string> = {
      comm: `export function registerWorkbenchPlugin(wb) {
        window.__sent = window.__sent || [];
        wb.registerPlugin({
          plugin: 'comm',
          commands: [{
            id: 'comm.send', title: 'Send', description: 'Send message', category: 'Comm', door: 'two-way', capabilities: [],
            run: (args) => { window.__sent.push(args); return { ok: true }; },
          }],
          composer: { commandId: 'comm.send', targetPageId: 'stream', detailParam: 'thread', supportsAttachments: true },
          widgets: {
            'comm.feed': (el) => { const d = document.createElement('div'); d.dataset.test = 'stream-feed'; d.textContent = 'Stream'; el.append(d); },
            'comm.thread': (el) => { const d = document.createElement('div'); d.dataset.test = 'stream-thread'; d.textContent = 'Thread'; el.append(d); },
          },
        });
      }`,
      work: `export function registerWorkbenchPlugin(wb) {
        wb.registerPlugin({
          plugin: 'work',
          pageHooks: [{ id: 'board', getContextPrefill: (p) => p.tab === 'prefill' ? '@helper ' : '' }],
          widgets: {
            'work.list': (el) => { const d = document.createElement('div'); d.dataset.test = 'board-list'; d.textContent = 'Board'; el.append(d); },
            'work.detail': (el) => { const d = document.createElement('div'); d.dataset.test = 'board-detail'; d.textContent = 'Task'; el.append(d); },
          },
        });
      }`,
    };

    const buildManifest = () => ({
      ok: true,
      ui_version: 'drafts-v1',
      asset_manifest_hash: SHA,
      user_name: activeUser,
      disabled: boardEnabled ? [] : ['work'],
      enabled: [
        {
          name: 'workbench', sha16: SHA, trust: 'first-party', ring: 'ring1a',
          bootUrl: `/plugin-assets/workbench/${SHA}/ui/dist/boot.js`,
          entryUrl: `/plugin-assets/workbench/${SHA}/ui/dist/index.js`,
          omnibox: { enabled: true },
          pages: [
            {
              id: 'settings', plugin: 'workbench', title: 'Settings', description: 'Open Settings.',
              icon: 'settings', ariaLabel: 'Settings', nav: 'actions', navOrder: 100, defaultPriority: 1000,
              mode: 'module', layout: 'pane', widget: 'workbench.settings',
              params: ['section', 'q', 'modified'], filterParams: ['q', 'modified'],
              unwindParams: ['section'], slash: 'settings', slashArgParam: 'section', omnibox: true, focus: true,
            },
            {
              id: 'drafts', plugin: 'workbench', title: 'Drafts', description: 'Browse unsent Omnibox drafts.',
              icon: 'edit', ariaLabel: 'Drafts', nav: 'none', navOrder: 22, defaultPriority: 999,
              mode: 'module', layout: 'pane', widget: 'workbench.drafts',
              params: ['q'], filterParams: ['q'], slash: 'drafts', slashArgParam: 'q', omnibox: true, focus: true,
            },
          ],
        },
        {
          name: 'comm', sha16: SHA, trust: 'first-party', ring: 'ring1a',
          entryUrl: `/plugin-assets/comm/${SHA}/ui/dist/index.js`,
          omnibox: { enabled: true },
          pages: [{
            id: 'stream', plugin: 'comm', title: 'Stream', description: 'Stream page',
            icon: 'message-circle', ariaLabel: 'Stream', nav: 'primary', navOrder: 20, defaultPriority: 10,
            mode: 'module', layout: 'split', widget: 'comm.feed', detailWidget: 'comm.thread',
            detailParam: 'thread', scopeParam: 'channel', params: ['channel', 'thread', 'q'],
            filterParams: ['q'], unwindParams: ['thread'], slash: 'stream', omnibox: true, focus: true,
          }],
        },
        ...(boardEnabled ? [{
          name: 'work', sha16: SHA, trust: 'first-party', ring: 'ring1a',
          entryUrl: `/plugin-assets/work/${SHA}/ui/dist/index.js`,
          omnibox: { enabled: true },
          pages: [{
            id: 'board', plugin: 'work', title: 'Board', description: 'Board page',
            icon: 'check-square', ariaLabel: 'Board', nav: 'primary', navOrder: 30, defaultPriority: 20,
            mode: 'module', layout: 'split', widget: 'work.list', detailWidget: 'work.detail',
            detailParam: 'task', params: ['task', 'tab', 'status', 'q'], paramDefaults: { status: 'all' },
            filterParams: ['tab', 'status', 'q'], unwindParams: ['task'], slash: 'board', omnibox: true, focus: true,
          }],
        }] : []),
      ],
    });

    const importMap = {
      imports: {
        '@imp/theme': `/assets/${SHA}/ui/theme/index.js`,
        '@imp/core/': `/assets/${SHA}/ui/core/`,
        '@imp/components/': `/assets/${SHA}/ui/components/`,
      },
    };

    const renderHtml = (): string => `<!doctype html><html><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="imp-ui-build-id" content="drafts-v1">
<meta name="imp-asset-manifest" content="${SHA}">
<meta name="imp-instance-id" content="${activeInstance}">
<meta name="imp-user-name" content="${activeUser}">
<meta name="imp-feedback-enabled" content="1">
<link rel="stylesheet" href="/ui/dist/theme.css">
<link rel="stylesheet" href="/ui/dist/boot.css">
${compCss.map((c) => `<link rel="stylesheet" href="/ui/components/${c}">`).join('\n')}
${['shell', 'topbar', 'bottombar', 'omnibox', 'settings', 'feedback'].map((c) => `<link rel="stylesheet" href="/packages/workbench/ui/${c}.css">`).join('\n')}
<script type="importmap" nonce="${NONCE}">${JSON.stringify(importMap)}</script>
<script type="application/json" id="imp-mvp-plugins">${JSON.stringify(buildManifest())}</script>
<script nonce="${NONCE}">
window.__cls = 0;
new PerformanceObserver((l) => { for (const e of l.getEntries()) if (!e.hadRecentInput) window.__cls += e.value; }).observe({ type: 'layout-shift', buffered: true });
</script>
</head><body><div id="imp-root"></div>
<script type="module" nonce="${NONCE}" src="/plugin-assets/workbench/${SHA}/ui/dist/boot.js"></script>
</body></html>`;

    const sseClients = new Set<ServerResponse>();
    const httpSrv: Server = createHttpServer((req, res) => {
      const u = new URL(req.url ?? '/', origin);
      const p = u.pathname;
      if (p === '/') {
        res.writeHead(200, {
          'content-type': MIME['.html']!,
          'cache-control': 'no-store',
          'content-security-policy': `default-src 'self'; script-src 'self' 'nonce-${NONCE}'; style-src 'self' 'nonce-${NONCE}'; img-src 'self' blob: data:; connect-src 'self'`,
        });
        res.end(renderHtml());
        return;
      }
      if (p.startsWith('/api/')) {
        if (p === '/api/events') {
          res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-store', connection: 'keep-alive' });
          res.write(`event: hello\ndata: ${JSON.stringify({ store_uid: `uid-${activeInstance}`, seq: 1, schema_version: 1, ui_version: 'drafts-v1' })}\n\n`);
          sseClients.add(res);
          req.on('close', () => sseClients.delete(res));
          return;
        }
        res.setHeader('content-type', MIME['.json']!);
        res.setHeader('cache-control', 'no-store');
        if (p === '/api/mvp/plugins') res.end(JSON.stringify(buildManifest()));
        else if (p === '/api/settings') res.end(JSON.stringify({ file: { path: '/tmp/c.toml', exists: true, writable: true, baseHash: 'h1', overrideCount: 0 }, sections: [], pendingRestartKeys: [], allowRestart: false, unmodeledSections: [] }));
        else if (p === '/api/hello') res.end(JSON.stringify({ ok: true, capabilities: [], auth_required: true, principal: activeUser, instance_id: activeInstance }));
        else if (p === '/api/version') res.end(JSON.stringify({ ui_version: 'drafts-v1', asset_manifest_hash: SHA, build_id: 'drafts-v1', schema_version: 1, min_client_schema_version: 1 }));
        else if (p === '/api/blobs') { res.writeHead(503); res.end(JSON.stringify({ error: 'offline' })); }
        else res.end(JSON.stringify({ ok: true, seq: 1, results: [], nodes: [], edges: [], items: [], messages: [], channels: [], stores: [], has_more: false }));
        return;
      }
      const coreM = new RegExp(`^/assets/${SHA}/ui/(theme|core|components)/(.+)$`).exec(p);
      if (coreM) {
        let sub = coreM[2]!;
        if (!sub.endsWith('.js')) sub += '.js';
        const slash = sub.lastIndexOf('/');
        const fp = slash >= 0
          ? resolve(REPO_ROOT, 'clients', 'web', coreM[1]!, sub.slice(0, slash), 'dist', sub.slice(slash + 1))
          : resolve(REPO_ROOT, 'clients', 'web', coreM[1]!, 'dist', sub);
        if (existsSync(fp)) { res.writeHead(200, { 'content-type': MIME['.js']! }); res.end(readFileSync(fp)); return; }
      }
      const wbM = /^\/plugin-assets\/workbench\/[0-9a-f]{16}\/ui\/dist\/(.+)$/.exec(p);
      if (wbM) {
        let sub = wbM[1]!;
        if (!sub.endsWith('.js')) sub += '.js';
        assetHits.push(sub);
        const fp = resolve(WB_UI, 'dist', sub);
        if (existsSync(fp)) { res.writeHead(200, { 'content-type': MIME['.js']! }); res.end(readFileSync(fp)); return; }
      }
      const plugM = /^\/plugin-assets\/([a-z0-9_]+)\/[0-9a-f]{16}\/ui\/dist\/index\.js$/.exec(p);
      if (plugM && plugM[1]! in pluginModules) {
        pluginHits.push(plugM[1]!);
        res.writeHead(200, { 'content-type': MIME['.js']!, 'cache-control': 'no-store' });
        res.end(pluginModules[plugM[1]!]!);
        return;
      }
      if (p.startsWith('/ui/') || p.startsWith('/packages/workbench/ui/')) {
        const fp = resolve(REPO_ROOT, p.startsWith('/ui/') ? `clients/web/${p.slice(4)}` : p.slice(1));
        if (existsSync(fp)) { res.writeHead(200, { 'content-type': MIME[extname(fp)] ?? 'application/octet-stream' }); res.end(readFileSync(fp)); return; }
      }
      res.writeHead(404);
      res.end('not found');
    });
    await new Promise<void>((res) => httpSrv.listen(port, '127.0.0.1', res));

    const cPort = await allocPort();
    const userDir = mkdtempSync(join(resolveTmpParent(), 'imp-drafts-cdp-'));
    const chr: ChildProcess = spawn(
      chromeBin,
      ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', `--remote-debugging-port=${cPort}`, `--user-data-dir=${userDir}`, 'about:blank'],
      { stdio: 'ignore' },
    );
    let cdp: CdpClient | null = null;
    let cdp2: CdpClient | null = null;
    const errors: string[] = [];

    let cleanupErr: unknown;
    try {
      let wsUrl = '';
      await waitUntil(async () => {
        try {
          const list = (await (await fetch(`http://127.0.0.1:${cPort}/json/list`)).json()) as Array<{ type: string; webSocketDebuggerUrl?: string }>;
          wsUrl = list.find((t) => t.type === 'page')?.webSocketDebuggerUrl ?? '';
          return Boolean(wsUrl);
        } catch { return false; }
      }, 'chrome debugger');
      cdp = await openCdp(wsUrl);
      await cdp.send('Page.enable');
      await cdp.send('Runtime.enable');
      cdp.on('Runtime.exceptionThrown', (p) => errors.push(JSON.stringify(p)));
      const consoleErrs: string[] = [];
      cdp.on('Runtime.consoleAPICalled', (p) => { if (p['type'] === 'error') consoleErrs.push(JSON.stringify(p['args'])); });

      await setVp(cdp, 1440, 900, false);
      await cdp.send('Page.navigate', { url: `${origin}/` });
      try {
        await waitUntil(() => evalJs<boolean>(cdp!, `Boolean(window.__impWorkbench && document.querySelector('[data-widget="workbench.omnibox"]')?.dataset.composerMode === 'compose' && window.__impWorkbench.pluginsSettled.peek())`), 'boot ready', 6_000);
      } catch (e) {
        const diag = await evalJs<unknown>(cdp, `({ wb: Boolean(window.__impWorkbench), mode: document.querySelector('[data-widget="workbench.omnibox"]')?.dataset.composerMode, settled: window.__impWorkbench?.pluginsSettled.peek(), pages: window.__impWorkbench?.pages.peek().map(p => p.id), errs: window.__impWorkbench?.inspect?.() })`);
        throw new Error(`${String(e)} diag=${JSON.stringify(diag)} errors=${errors.join(';')} console=${consoleErrs.join(';')}`);
      }

      // 1. Zero eager drafts.js/omnibox.js bytes on cold non-drafts boot; drafts is omitted from default nav
      //    (nav = "none") while staying reachable via /drafts and > Drafts; pinning mounts it with badge hidden at 0.
      assert.equal(assetHits.includes('drafts.js'), false, `drafts.js must not load eagerly: ${assetHits.join(',')}`);
      assert.equal(assetHits.includes('omnibox.js'), false, `omnibox.js must not load eagerly on empty cold boot: ${assetHits.join(',')}`);
      const bootInfo = await evalJs<Record<string, unknown>>(cdp, `(() => {
        const wb = window.__impWorkbench;
        const defaultSlots = [...document.querySelectorAll('[data-widget="workbench.nav"] button[data-slot-id]')].map((b) => b.dataset.slotId);
        const offDyn = wb.registerPage({ id: 'dyn25', plugin: 'dyn', title: 'Dyn', icon: 'file', nav: 'primary', navOrder: 25, mode: 'module', layout: 'pane', widget: 'dyn.main' });
        const slotsWithDyn = [...document.querySelectorAll('[data-widget="workbench.nav"] button[data-slot-id]')].map((b) => b.dataset.slotId);
        offDyn();
        wb.nav.setPinned('drafts', true, { index: 1, silent: true });
        const navBtn = document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="drafts"]');
        const badge = navBtn?.querySelector('[data-part="count"]');
        const pinnedSlots = [...document.querySelectorAll('[data-widget="workbench.nav"] button[data-slot-id]')].map((b) => b.dataset.slotId);
        const provs = wb.omnibox.element.providers;
        const ctx = (trigger, query) => ({ trigger, query, target: null, signal: new AbortController().signal });
        const sl = provs.find((p) => p.id === 'workbench.omnibox.slash')?.query(ctx('/', 'drafts')) || [];
        const go = provs.find((p) => p.id === 'workbench.omnibox.go')?.query(ctx('>', 'drafts')) || [];
        return Promise.all([sl, go]).then(([s, g]) => ({
          view: wb.view.peek(),
          hasLegacyTrigger: Boolean(document.querySelector('[data-part="drafts-trigger"], .imp-wb-drafts-btn')),
          hasSlash: s.some((i) => i.id === 'slash:drafts'),
          hasGo: g.some((i) => i.id === 'go:view:drafts'),
          defaultSlots,
          slotsWithDyn,
          pinnedSlots,
          badgeHidden: Boolean(badge?.hidden),
          ariaLabel: navBtn?.getAttribute('aria-label') ?? null,
          ariaCurrent: navBtn?.getAttribute('aria-current') ?? null,
        }));
      })()`);
      assert.deepEqual(bootInfo, {
        view: 'stream',
        hasLegacyTrigger: false,
        hasSlash: true,
        hasGo: true,
        defaultSlots: ['stream', 'board', 'settings'],
        slotsWithDyn: ['stream', 'dyn25', 'board', 'settings'],
        pinnedSlots: ['stream', 'drafts', 'board', 'settings'],
        badgeHidden: true,
        ariaLabel: 'Drafts',
        ariaCurrent: null,
      });

      // 2. Untouched prefill, transient commands, and feedback:active never create visible drafts.
      await evalJs(cdp, `(async () => {
        const wb = window.__impWorkbench;
        const inp = wb.omnibox.element.inputElement;
        const setVal = (v) => { inp.focus(); inp.value = v; inp.dispatchEvent(new Event('input', { bubbles: true })); };
        await wb.offlineCache.putDraft('feedback:active', { summary: 'secret fb', text: 'secret fb', updatedMs: Date.now() });
        wb.setParams({ view: 'board', tab: 'prefill' });
        for (let i = 0; i < 120 && inp.value !== '@helper '; i++) {
          await new Promise((r) => requestAnimationFrame(r));
        }
        if (inp.value !== '@helper ') throw new Error('expected prefill, got ' + inp.value);
        wb.omnibox.flushActiveDraft();
        for (const cmd of ['/settings', '>stream', '?query', '#tag']) { setVal(cmd); }
        setVal('');
      })()`);
      assert.deepEqual(
        await evalJs<Record<string, boolean>>(cdp, `({
          legacy: Boolean(document.querySelector('[data-part="drafts-trigger"], .imp-wb-drafts-btn')),
          badgeHidden: Boolean(document.querySelector('[data-slot-id="drafts"] [data-part="count"]')?.hidden),
        })`),
        { legacy: false, badgeHidden: true },
      );

      // 3. Create multi-context drafts: omni on board?tab=global, channel:ops, thread:msg-42, task:tk-9,
      //    attachment-only staged draft (thread:msg-att), legacy origin-less (thread:msg-legacy),
      //    and chipDismissedToOmni draft (channel:design with thread=msg-55 open).
      const stagedBlobId = await evalJs<string>(cdp, `(async () => {
        const wb = window.__impWorkbench;
        const inp = wb.omnibox.element.inputElement;
        const raf = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const typeAt = async (v, s, e) => {
          inp.focus();
          inp.value = v;
          inp.dispatchEvent(new Event('input', { bubbles: true }));
          inp.setSelectionRange(s, e);
          await raf();
        };
        // Omni authored on board?tab=global
        wb.setParams({ view: 'board', tab: 'global' });
        await raf();
        await typeAt('board omni prose', 6, 10);
        // Channel ops
        wb.setParams({ view: 'stream', channel: 'ops' });
        await raf();
        await typeAt('ops channel note', 4, 4);
        // Thread msg-42 on ops
        wb.openThread('msg-42');
        await raf();
        await typeAt('thread reply 42', 7, 12);
        // Task tk-9 on board?tab=active
        wb.setParams({ view: 'board', tab: 'active', task: 'tk-9' });
        await raf();
        await typeAt('task nine draft', 5, 9);
        // Staged attachment-only draft on thread:msg-att
        const file = new File([new Uint8Array([1, 2, 3, 4, 5])], 'spec.png', { type: 'image/png' });
        const rec = await wb.offlineCache.stageBlob(file, { pinRef: 'draft:thread:msg-att', filename: 'spec.png', mime: 'image/png' });
        wb.drafts.set('thread:msg-att', {
          text: '',
          attachments: [{ blobId: rec.id, name: 'spec.png', mime: 'image/png', size: 5 }],
          selectionStart: 0, selectionEnd: 0, updatedMs: Date.now() + 10,
          origin: { view: 'stream', params: { thread: 'msg-att' }, viewLabel: 'Stream', contextLabel: 'att' },
        });
        // Legacy origin-less draft
        wb.drafts.set('thread:msg-legacy', {
          text: 'legacy without origin', attachments: [], selectionStart: 3, selectionEnd: 3, updatedMs: Date.now() - 60_000,
        });
        // chipDismissedToOmni draft while detail pane msg-55 was open
        wb.drafts.set('channel:design', {
          text: 'dismissed to omni', attachments: [], selectionStart: 2, selectionEnd: 6, updatedMs: Date.now() + 20,
          origin: { view: 'stream', params: { channel: 'design', thread: 'msg-55' }, chipDismissedToOmni: true, viewLabel: 'Stream', contextLabel: 'design · 55' },
        });
        wb.omnibox.flushActiveDraft();
        wb.drafts.flush();
        return rec.id;
      })()`);

      // Primary nav badge shows tabular count 7 with zero legacy topbar/omnibox trigger.
      const navBadge7 = await evalJs<Record<string, unknown>>(cdp, `(() => {
        const b = document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="drafts"]');
        const bd = b?.querySelector('[data-part="count"]');
        return {
          legacy: Boolean(document.querySelector('[data-part="drafts-trigger"], .imp-wb-drafts-btn')),
          hidden: bd?.hidden ?? true,
          text: (bd?.textContent || '').trim(),
          tabular: Boolean(bd && getComputedStyle(bd).fontVariantNumeric.includes('tabular-nums')),
          label: b?.getAttribute('aria-label') || '',
        };
      })()`);
      assert.deepEqual(navBadge7, { legacy: false, hidden: false, text: '7', tabular: true, label: 'Drafts \u00b7 7 saved' });

      // Cold / boot with persisted drafts (and L1 badge cache cleared) hydrates badge 7 before touching the omnibox,
      // still landing on stream and without eagerly fetching drafts.js; hover dwell prefetches drafts.js, click opens it.
      await sleep(200);
      await evalJs(cdp, `for (const k of Object.keys(localStorage)) if (k.startsWith('imp-ui-v2:badges:')) localStorage.removeItem(k);`);
      assetHits.length = 0;
      await cdp.send('Page.navigate', { url: `${origin}/` });
      await waitUntil(() => evalJs<boolean>(cdp!, `(() => {
        const bd = document.querySelector('[data-slot-id="drafts"] [data-part="count"]');
        return Boolean(window.__impWorkbench && bd && !bd.hidden && !bd.dataset.seeded && (bd.textContent || '').trim() === '7');
      })()`), 'cold / badge hydrated to 7 from IDB without opening omnibox');
      assert.equal(await evalJs<string>(cdp, 'window.__impWorkbench.view.peek()'), 'stream');
      assert.equal(assetHits.includes('drafts.js'), false, 'cold / with saved drafts must not eagerly fetch drafts.js');
      assert.ok((await evalJs<number>(cdp, 'window.__cls')) <= 0.01, 'cold / badge hydration CLS <= 0.01');

      await evalJs(cdp, `document.querySelector('button[data-slot-id="drafts"]').dispatchEvent(new PointerEvent('pointerover', { bubbles: true, isPrimary: true }))`);
      await waitUntil(() => assetHits.includes('drafts.js'), 'hover dwell prefetches drafts.js');
      await evalJs(cdp, `(() => { window.__cls = 0; document.querySelector('button[data-slot-id="drafts"]').click(); })()`);
      await waitUntil(() => evalJs<boolean>(cdp!, `document.querySelectorAll('[data-widget="workbench.drafts"] [data-part="draft-row"]').length === 7`), '7 draft rows mounted');
      assert.equal(await evalJs<string>(cdp, 'location.search'), '?view=drafts');
      assert.equal(await evalJs<string | null>(cdp, `document.querySelector('button[data-slot-id="drafts"]')?.getAttribute('aria-current') ?? null`), 'page');

      // 4. Reload persistence on /?view=drafts (also ensures origin never became 'drafts' & feedback:active hidden).
      await sleep(200);
      pluginHits.length = 0;
      await cdp.send('Page.reload', { ignoreCache: true });
      await waitUntil(() => evalJs<boolean>(cdp!, `document.querySelectorAll('[data-widget="workbench.drafts"] [data-part="draft-row"]').length === 7`), '7 draft rows after reload');
      await sleep(150);
      assert.deepEqual(pluginHits, [], 'cold /?view=drafts reload with saved drafts must defer off-route plugins until interaction');
      const reloadCls = await evalJs<number>(cdp, 'window.__cls');
      assert.ok(reloadCls <= 0.01, `reload CLS ${reloadCls} > 0.01`);

      // 5. Filter (q) + empty filtered state + clear.
      await evalJs(cdp, `(() => {
        const q = document.querySelector('[data-part="drafts-filter"]');
        q.value = 'spec.png';
        q.dispatchEvent(new Event('input', { bubbles: true }));
      })()`);
      await waitUntil(() => evalJs<boolean>(cdp!, `document.querySelectorAll('[data-part="draft-row"]').length === 1 && new URLSearchParams(location.search).get('q') === 'spec.png'`), 'filtered to spec.png');
      await evalJs(cdp, `(() => {
        const q = document.querySelector('[data-part="drafts-filter"]');
        q.value = 'no-match-xyz';
        q.dispatchEvent(new Event('input', { bubbles: true }));
      })()`);
      await waitUntil(() => evalJs<boolean>(cdp!, `document.querySelectorAll('[data-part="draft-row"]').length === 0 && !document.querySelector('[data-part="drafts-empty"]')?.hidden`), 'empty filtered state');
      await evalJs(cdp, `document.querySelector('[data-action="clear-drafts-filter"]').click()`);
      await waitUntil(() => evalJs<boolean>(cdp!, `document.querySelectorAll('[data-part="draft-row"]').length === 7`), 'filter cleared');

      // 6. 4-viewport layout/density/touch/overflow/placement/RTL/More audit (1440x900, 1024x768, 443x862, 375x812).
      for (const [w, h, mobile, maxRowH] of [
        [1440, 900, false, 40],
        [1024, 768, false, 40],
        [443, 862, true, 56],
        [375, 812, true, 56],
      ] as const) {
        await setVp(cdp, w, h, mobile);
        const audit = await evalJs<{
          overflow: number; maxH: number; minOpenH: number; minDelW: number; minDelH: number;
          navW: number; navH: number; barH: number; legacy: boolean; inExpectedPane: boolean;
          adjacent: boolean; current: string | null; badgeText: string;
        }>(cdp, `(() => {
          const rows = [...document.querySelectorAll('[data-part="draft-row"]')];
          const opens = [...document.querySelectorAll('[data-action="resume-draft"]')];
          const dels = [...document.querySelectorAll('[data-action="discard-draft"]')];
          const sBtn = document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="stream"]');
          const dBtn = document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="drafts"]');
          const bBtn = document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="board"]');
          const sr = sBtn.getBoundingClientRect();
          const dr = dBtn.getBoundingClientRect();
          const br = bBtn.getBoundingClientRect();
          const pane = document.getElementById(${mobile ? "'pane-bottombar'" : "'pane-rail'"});
          const bar = document.querySelector('#workbench-omnibox [data-part="bar"]').getBoundingClientRect();
          const bd = dBtn.querySelector('[data-part="count"]');
          return {
            overflow: document.documentElement.scrollWidth - window.innerWidth,
            maxH: Math.max(...rows.map((r) => r.getBoundingClientRect().height)),
            minOpenH: Math.min(...opens.map((b) => b.getBoundingClientRect().height)),
            minDelW: Math.min(...dels.map((b) => b.getBoundingClientRect().width)),
            minDelH: Math.min(...dels.map((b) => b.getBoundingClientRect().height)),
            navW: dr.width, navH: dr.height, barH: bar.height,
            legacy: Boolean(document.querySelector('[data-part="drafts-trigger"], .imp-wb-drafts-btn')),
            inExpectedPane: Boolean(pane?.contains(dBtn)),
            adjacent: sBtn.nextElementSibling === dBtn && (${mobile}
              ? (dr.left >= sr.right - 0.5 && dr.right <= br.left + 0.5)
              : (dr.top >= sr.bottom - 0.5 && dr.bottom <= br.top + 0.5)),
            current: dBtn.getAttribute('aria-current'),
            badgeText: bd && !bd.hidden ? (bd.textContent || '').trim() : '',
          };
        })()`);
        assert.equal(audit.legacy, false, `${w}x${h} zero legacy drafts trigger`);
        assert.equal(audit.inExpectedPane, true, `${w}x${h} drafts in expected nav pane`);
        assert.equal(audit.adjacent, true, `${w}x${h} drafts immediately after stream and before board`);
        assert.equal(audit.current, 'page', `${w}x${h} drafts aria-current=page`);
        assert.equal(audit.badgeText, '7', `${w}x${h} drafts nav badge shows 7`);
        assert.ok(audit.overflow <= 0, `${w}x${h} overflow=${audit.overflow}`);
        assert.ok(audit.maxH <= maxRowH + 0.5, `${w}x${h} row height ${audit.maxH} > ${maxRowH}`);
        assert.ok(audit.barH <= 52.5, `${w}x${h} omnibox bar height ${audit.barH} > 52`);
        if (mobile) {
          assert.ok(audit.minOpenH >= 44, `${w}x${h} resume hit height ${audit.minOpenH} < 44`);
          assert.ok(audit.minDelW >= 44 && audit.minDelH >= 44, `${w}x${h} discard hit ${audit.minDelW}x${audit.minDelH} < 44`);
          assert.ok(audit.navW >= 44 && audit.navH >= 44, `${w}x${h} drafts nav hit ${audit.navW}x${audit.navH} < 44`);
          const mobExtra = await evalJs<Record<string, unknown>>(cdp, `(async () => {
            const raf = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            document.documentElement.dir = 'rtl';
            await raf();
            const sr = document.querySelector('button[data-slot-id="stream"]').getBoundingClientRect();
            const dr = document.querySelector('button[data-slot-id="drafts"]').getBoundingClientRect();
            const rtlLeft = dr.right <= sr.left + 0.5;
            const rtlOv = document.documentElement.scrollWidth - window.innerWidth;
            document.documentElement.removeAttribute('dir');
            const offs = [40, 45, 50, 55, 60].map((ord) => window.__impWorkbench.registerPage({
              id: 'extra' + ord, plugin: 'ext', title: 'E' + ord, icon: 'file', nav: 'primary', navOrder: ord, mode: 'module', layout: 'pane', widget: 'ext.e' + ord,
            }));
            await raf();
            const nav = document.querySelector('[data-widget="workbench.nav"]');
            const vis = [...nav.querySelectorAll('button[data-slot-id]')].map((b) => b.dataset.slotId);
            const rects = [...nav.querySelectorAll('button[data-slot-id], #imp-wb-nav-customize')].map((b) => b.getBoundingClientRect());
            const more = document.getElementById('imp-wb-nav-customize');
            const out = {
              rtlLeft, rtlOv,
              head: vis.slice(0, 3),
              visLen: vis.length,
              moreOv: more?.dataset.overflow,
              moreCount: more?.dataset.overflowCount,
              docOv: document.documentElement.scrollWidth - window.innerWidth,
              allGe44: rects.every((r) => r.width >= 44 && r.height >= 44),
            };
            for (const off of offs) off();
            await raf();
            return out;
          })()`);
          assert.deepEqual(mobExtra, {
            rtlLeft: true, rtlOv: 0, head: ['stream', 'drafts', 'board'], visLen: 7,
            moreOv: 'true', moreCount: '2', docOv: 0, allGe44: true,
          }, `${w}x${h} RTL + More overflow`);
        } else {
          const collapsed = await evalJs<Record<string, unknown>>(cdp, `(async () => {
            const wb = window.__impWorkbench;
            await wb.dispatcher.dispatch('workbench.nav.toggle_rail', { expanded: false });
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            const sr = document.querySelector('#pane-rail button[data-slot-id="stream"]').getBoundingClientRect();
            const dr = document.querySelector('#pane-rail button[data-slot-id="drafts"]').getBoundingClientRect();
            const out = { under: dr.top >= sr.bottom - 0.5, ov: document.documentElement.scrollWidth - window.innerWidth };
            await wb.dispatcher.dispatch('workbench.nav.toggle_rail', { expanded: true });
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            return out;
          })()`);
          assert.deepEqual(collapsed, { under: true, ov: 0 }, `${w}x${h} collapsed rail placement`);
        }
      }
      await setVp(cdp, 1440, 900, false);

      // 7. Click-to-resume while editing another draft flushes in-progress draft without overwriting origin,
      //    restores exact route, text, focus, and caret selection.
      assert.deepEqual(pluginHits, [], 'filtering/resizing /?view=drafts must not import off-route plugins');
      await waitUntil(() => evalJs<boolean>(cdp!, `document.querySelector('[data-widget="workbench.omnibox"]')?.dataset.composerMode === 'compose'`), 'composer ready after reload');
      const resumedTask = await evalJs<Record<string, unknown>>(cdp, `(async () => {
        const wb = window.__impWorkbench;
        const inp = wb.omnibox.element.inputElement;
        // Edit current omni draft while on /?view=drafts (must keep origin.view === 'board').
        inp.focus();
        inp.value = 'board omni edited';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        document.querySelector('[data-draft-key="task:tk-9"] [data-action="resume-draft"]').click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const p = wb.params.peek();
        return {
          view: p.view, tab: p.tab, task: p.task,
          val: inp.value, s: inp.selectionStart, e: inp.selectionEnd,
          focused: document.activeElement === inp,
          kind: document.querySelector('[data-widget="workbench.omnibox"]').dataset.targetKind,
          omniText: wb.drafts.get('omni').text,
          omniOrigin: wb.drafts.get('omni').origin?.view,
        };
      })()`);
      assert.deepEqual(resumedTask, {
        view: 'board', tab: 'active', task: 'tk-9',
        val: 'task nine draft', s: 5, e: 9, focused: true, kind: 'task',
        omniText: 'board omni edited', omniOrigin: 'board',
      });
      await waitUntil(() => evalJs<boolean>(cdp!, `!document.querySelector('[data-widget="workbench.omnibox"]')?.dataset.composerPending`), 'lazy composer settled after focus/resume');
      assert.equal(pluginHits.filter((n) => n === 'comm').length, 1, 'comm lazily imported once on omnibox interaction');

      // Enter-activate chipDismissedToOmni draft -> opens thread=msg-55 detail pane while targeting omni.
      await evalJs(cdp, `window.__impWorkbench.navigateView('drafts')`);
      await waitUntil(() => evalJs<boolean>(cdp!, `(() => {
        const b = document.querySelector('[data-draft-key="channel:design"] [data-action="resume-draft"]');
        return Boolean(b && b.getBoundingClientRect().height > 0 && !b.closest('[hidden], [inert]'));
      })()`), 'design row visible');
      const designFocused = await evalJs<boolean>(cdp, `(() => {
        const b = document.querySelector('[data-draft-key="channel:design"] [data-action="resume-draft"]');
        b.focus();
        return document.activeElement === b;
      })()`);
      assert.equal(designFocused, true, 'design resume button must accept focus');
      await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, text: '\r' });
      await cdp.send('Input.dispatchKeyEvent', { type: 'char', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, text: '\r' });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13 });
      await waitUntil(() => evalJs<boolean>(cdp!, `window.__impWorkbench.params.peek().channel === 'design'`), 'navigated to design');
      const resumedDismissed = await evalJs<Record<string, unknown>>(cdp, `(() => {
        const wb = window.__impWorkbench;
        const inp = wb.omnibox.element.inputElement;
        const p = wb.params.peek();
        return { view: p.view, channel: p.channel, thread: p.thread, val: inp.value, s: inp.selectionStart, e: inp.selectionEnd, focused: document.activeElement === inp, kind: document.querySelector('[data-widget="workbench.omnibox"]').dataset.targetKind };
      })()`);
      assert.deepEqual(resumedDismissed, {
        view: 'stream', channel: 'design', thread: 'msg-55', val: 'dismissed to omni', s: 2, e: 6, focused: true, kind: 'omni',
      });

      // Resume legacy origin-less draft -> stream + thread=msg-legacy; send auto-clears it.
      await evalJs(cdp, `window.__impWorkbench.navigateView('drafts')`);
      await evalJs(cdp, `document.querySelector('[data-draft-key="thread:msg-legacy"] [data-action="resume-draft"]').click()`);
      await waitUntil(() => evalJs<boolean>(cdp!, `window.__impWorkbench.params.peek().thread === 'msg-legacy'`), 'legacy resumed');
      const afterSend = await evalJs<{ valBefore: string; cleared: boolean }>(cdp, `(async () => {
        const wb = window.__impWorkbench;
        const inp = wb.omnibox.element.inputElement;
        const valBefore = inp.value;
        document.querySelector('#workbench-omnibox [data-part="send"]').click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        return { valBefore, cleared: wb.drafts.get('thread:msg-legacy').text === '' };
      })()`);
      assert.deepEqual(afterSend, { valBefore: 'legacy without origin', cleared: true });
      assert.equal(await evalJs<string>(cdp, `(document.querySelector('[data-slot-id="drafts"] [data-part="count"]')?.textContent || '').trim()`), '6', 'badge decrements on send');

      // 8. 0ms Discard + Undo preserves draft:<key> pin; finalizing discard releases pin.
      await evalJs(cdp, `window.__impWorkbench.navigateView('drafts')`);
      await waitUntil(() => evalJs<boolean>(cdp!, `document.querySelectorAll('[data-part="draft-row"]').length === 6`), '6 rows after send');
      // Also verify resuming the board-authored omni draft, ops-channel draft, and attachment-only draft.
      const resumedOps = await evalJs<Record<string, unknown>>(cdp, `(async () => {
        const wb = window.__impWorkbench;
        const inp = wb.omnibox.element.inputElement;
        const raf = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        document.querySelector('[data-draft-key="channel:ops"] [data-action="resume-draft"]').click();
        await raf();
        const p = wb.params.peek();
        const out = { view: p.view, channel: p.channel, thread: p.thread, val: inp.value, s: inp.selectionStart, e: inp.selectionEnd };
        wb.navigateView('drafts');
        await raf();
        document.querySelector('[data-draft-key="omni"] [data-action="resume-draft"]').click();
        await raf();
        const po = wb.params.peek();
        const omni = { view: po.view, tab: po.tab, channel: po.channel, thread: po.thread, val: inp.value };
        wb.navigateView('drafts');
        await raf();
        document.querySelector('[data-draft-key="thread:msg-att"] [data-action="resume-draft"]').click();
        await raf();
        const pa = wb.params.peek();
        const att = { view: pa.view, thread: pa.thread, val: inp.value, chips: document.querySelectorAll('[data-part="attachment-chip"]').length };
        wb.navigateView('drafts');
        return { ops: out, omni, att };
      })()`);
      assert.deepEqual(resumedOps, {
        ops: { view: 'stream', channel: 'ops', thread: '', val: 'ops channel note', s: 4, e: 4 },
        omni: { view: 'board', tab: 'global', channel: '', thread: '', val: 'board omni edited' },
        att: { view: 'stream', thread: 'msg-att', val: '', chips: 1 },
      });
      await waitUntil(() => evalJs<boolean>(cdp!, `Boolean(document.querySelector('[data-draft-key="thread:msg-att"] [data-action="discard-draft"]'))`), 'att row visible');
      const discUndo = await evalJs<{
        goneAt0ms: boolean; badgeAfterDisc: string; pinDuringUndo: boolean; restored: boolean;
        badgeAfterUndo: string; pinAfterUndo: boolean; pinAfterFinalize: boolean; badgeAfterFinal: string;
      }>(cdp, `(async () => {
        const wb = window.__impWorkbench;
        const id = ${JSON.stringify(stagedBlobId)};
        const readBadge = () => (document.querySelector('[data-slot-id="drafts"] [data-part="count"]')?.textContent || '').trim();
        document.querySelector('[data-draft-key="thread:msg-att"] [data-action="discard-draft"]').click();
        const goneAt0ms = !document.querySelector('[data-draft-key="thread:msg-att"]');
        const badgeAfterDisc = readBadge();
        const pinDuringUndo = Boolean((await wb.offlineCache.getBlob(id))?.pinRefs?.includes('draft:thread:msg-att'));
        const undoBtn = document.querySelector('imp-toast button[data-kind="undo"]');
        if (!undoBtn) throw new Error('missing Undo toast button');
        undoBtn.click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const restored = Boolean(document.querySelector('[data-draft-key="thread:msg-att"]')) && wb.drafts.get('thread:msg-att').origin?.view === 'stream';
        const badgeAfterUndo = readBadge();
        const pinAfterUndo = Boolean((await wb.offlineCache.getBlob(id))?.pinRefs?.includes('draft:thread:msg-att'));
        // Discard again and dismiss toast to finalize.
        document.querySelector('[data-draft-key="thread:msg-att"] [data-action="discard-draft"]').click();
        const toasts = [...document.querySelectorAll('imp-toast')].filter((t) => !t.dismissed && t.undo);
        toasts.at(-1).dismiss('timeout');
        await new Promise((r) => setTimeout(r, 120));
        const pinAfterFinalize = Boolean((await wb.offlineCache.getBlob(id))?.pinRefs?.includes('draft:thread:msg-att'));
        return { goneAt0ms, badgeAfterDisc, pinDuringUndo, restored, badgeAfterUndo, pinAfterUndo, pinAfterFinalize, badgeAfterFinal: readBadge() };
      })()`);
      assert.deepEqual(discUndo, {
        goneAt0ms: true, badgeAfterDisc: '5', pinDuringUndo: true, restored: true,
        badgeAfterUndo: '6', pinAfterUndo: true, pinAfterFinalize: false, badgeAfterFinal: '5',
      });

      // 9. Cross-tab live BroadcastChannel sync.
      const t2 = (await (await fetch(`http://127.0.0.1:${cPort}/json/new?${encodeURIComponent(`${origin}/`)}`, { method: 'PUT' })).json()) as { id: string; webSocketDebuggerUrl: string };
      cdp2 = await openCdp(t2.webSocketDebuggerUrl);
      await cdp2.send('Runtime.enable');
      await waitUntil(() => evalJs<boolean>(cdp2!, `Boolean(window.__impWorkbench)`), 'tab2 ready');
      await evalJs(cdp2, `window.__impWorkbench.drafts.set('thread:msg-xtab', { text: 'synced from tab 2', attachments: [], selectionStart: 0, selectionEnd: 0, updatedMs: Date.now() + 100 })`);
      await waitUntil(() => evalJs<boolean>(cdp!, `Boolean(document.querySelector('[data-draft-key="thread:msg-xtab"]')) && (document.querySelector('[data-slot-id="drafts"] [data-part="count"]')?.textContent || '').trim() === '6'`), 'tab1 received cross-tab draft & badge 6');

      // 10. Unavailable originating plugin fallback: disable 'work', resume task:tk-9 -> default view + warn toast, zero clobber of omni.
      await cdp.send('Page.bringToFront');
      boardEnabled = false;
      await evalJs(cdp, `window.__impWorkbench.refreshPluginManifest()`);
      await waitUntil(() => evalJs<boolean>(cdp!, `!window.__impWorkbench.pages.peek().some((p) => p.id === 'board')`), 'board disabled');
      const fbRes = await evalJs<Record<string, unknown>>(cdp, `(async () => {
        const wb = window.__impWorkbench;
        document.querySelector('[data-draft-key="task:tk-9"] [data-action="resume-draft"]').click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const inp = wb.omnibox.element.inputElement;
        const warn = [...document.querySelectorAll('imp-toast')].some((t) => t.tone === 'warn' && /unavailable/i.test(t.message || t.textContent || ''));
        return {
          view: wb.params.peek().view, val: inp.value, s: inp.selectionStart, e: inp.selectionEnd,
          warn, omniKept: wb.drafts.get('omni').text, taskKept: wb.drafts.get('task:tk-9').text,
        };
      })()`);
      assert.deepEqual(fbRes, {
        view: 'stream', val: 'task nine draft', s: 5, e: 9,
        warn: true, omniKept: 'board omni edited', taskKept: 'task nine draft',
      });

      // 11. Partition isolation (different principal & instance) + sign-out & BroadcastChannel purge <= 100ms.
      activeUser = 'bob';
      await cdp2.send('Page.enable');
      await cdp2.send('Page.navigate', { url: `${origin}/?view=drafts` });
      await waitUntil(() => evalJs<boolean>(cdp2!, `document.querySelector('meta[name="imp-user-name"]')?.getAttribute('content') === 'bob' && Boolean(document.querySelector('[data-widget="workbench.drafts"]'))`), 'bob drafts mounted');
      await sleep(150);
      assert.equal(await evalJs<number>(cdp2, `document.querySelectorAll('[data-part="draft-row"]').length`), 0, 'bob sees 0 of alice drafts');
      assert.equal(await evalJs<boolean>(cdp2, `Boolean(document.querySelector('[data-slot-id="drafts"]'))`), false, 'bob starts with drafts unpinned');
      await evalJs(cdp2, `window.__impWorkbench.nav.setPinned('drafts', true, { silent: true })`);
      assert.equal(await evalJs<boolean>(cdp2, `Boolean(document.querySelector('[data-slot-id="drafts"] [data-part="count"]')?.hidden)`), true, 'bob sees hidden drafts badge when pinned');
      assert.equal(await evalJs<boolean>(cdp2, `!document.querySelector('[data-part="drafts-empty"]')?.hidden`), true);

      activeUser = 'alice';
      activeInstance = 'drafts-inst-b';
      await cdp2.send('Page.navigate', { url: `${origin}/?view=drafts` });
      await waitUntil(() => evalJs<boolean>(cdp2!, `document.querySelector('meta[name="imp-instance-id"]')?.getAttribute('content') === 'drafts-inst-b' && Boolean(document.querySelector('[data-widget="workbench.drafts"]'))`), 'inst-b drafts mounted');
      await sleep(150);
      assert.equal(await evalJs<number>(cdp2, `document.querySelectorAll('[data-part="draft-row"]').length`), 0, 'inst-b sees 0 of inst-a drafts');
      await evalJs(cdp2, `window.__impWorkbench.nav.setPinned('drafts', true, { silent: true })`);
      assert.equal(await evalJs<boolean>(cdp2, `Boolean(document.querySelector('[data-slot-id="drafts"] [data-part="count"]')?.hidden)`), true, 'inst-b sees hidden drafts badge when pinned');

      // Also verify live storeId-switch isolation via a second store-scoped DraftStore & IDB partition.
      const storeIso = await evalJs<number>(cdp2, `(async () => {
        const { createIdbStorage } = await import('@imp/core/idb.js');
        const { createOfflineCache, computePrincipalHash } = await import('/plugin-assets/workbench/${SHA}/ui/dist/offline_cache.js');
        const idb = createIdbStorage({ instanceId: 'drafts-inst-a', principalHash: computePrincipalHash('alice'), storeId: 'other-store' });
        const oc = createOfflineCache({ idb, isOnline: () => true });
        const n = Object.keys(await oc.listDrafts()).length;
        await idb.close?.();
        return n;
      })()`);
      assert.equal(storeIso, 0, 'other-store sees 0 of default-store drafts');

      // Re-open alice on inst-a in tab2, sign out on tab1 -> wipes alice's drafts on both tabs in <= 100ms.
      activeInstance = 'drafts-inst-a';
      await cdp2.send('Page.navigate', { url: `${origin}/?view=drafts` });
      await waitUntil(() => evalJs<boolean>(cdp2!, `document.querySelectorAll('[data-part="draft-row"]').length >= 5`), 'alice tab2 hydrated');
      const wipe = await evalJs<{
        memMs: number; totalMs: number; left: number; leftAfter: number;
        badgeHiddenSync: boolean; badgeKeysAfter: string[];
      }>(cdp, `(async () => {
        const wb = window.__impWorkbench;
        const badgeEl = document.querySelector('[data-slot-id="drafts"] [data-part="count"]');
        const t0 = performance.now();
        let memMs = -1;
        wb.drafts.subscribe((r) => { if (r === 'purge' && memMs < 0) memMs = performance.now() - t0; });
        const p = wb.signOut({ navigate: false });
        const left = Object.keys(wb.drafts.snapshot()).length;
        const badgeHiddenSync = Boolean(badgeEl?.hidden);
        await p;
        const badgeKeysAfter = Object.keys(localStorage).filter((k) => k.startsWith('imp-ui-v2:badges:drafts-inst-a:'));
        return { memMs, totalMs: performance.now() - t0, left, leftAfter: Object.keys(wb.drafts.snapshot()).length, badgeHiddenSync, badgeKeysAfter };
      })()`);
      assert.equal(wipe.left, 0);
      assert.equal(wipe.leftAfter, 0);
      assert.equal(wipe.badgeHiddenSync, true, 'signOut hides drafts nav badge synchronously');
      assert.deepEqual(wipe.badgeKeysAfter, [], 'signOut removes drafts-inst-a badge cache keys');
      assert.ok(wipe.memMs >= 0 && wipe.memMs <= 100, `signOut memory wipe took ${wipe.memMs.toFixed(1)}ms > 100ms`);
      await waitUntil(() => evalJs<boolean>(cdp2!, `Object.keys(window.__impWorkbench.drafts.snapshot()).length === 0 && document.querySelectorAll('[data-part="draft-row"]').length === 0 && !document.querySelector('[data-slot-id="drafts"] [data-part="count"]:not([hidden])')`), 'tab2 purged', 500);
      // Confirm IDB drafts & badge stay gone after reload (no resurrection after sign-out).
      await cdp.send('Page.navigate', { url: `${origin}/?view=drafts` });
      await waitUntil(() => evalJs<boolean>(cdp!, `Boolean(document.querySelector('[data-widget="workbench.drafts"]'))`), 'post-signout drafts mounted');
      await sleep(150);
      assert.equal(await evalJs<number>(cdp, `document.querySelectorAll('[data-part="draft-row"]').length`), 0, '0 drafts after sign-out reload');
      assert.equal(await evalJs<boolean>(cdp, `Boolean(document.querySelector('[data-slot-id="drafts"]'))`), false, 'sign-out resets nav layout to default unpinned drafts');
      await evalJs(cdp, `window.__impWorkbench.nav.setPinned('drafts', true, { silent: true })`);
      assert.equal(await evalJs<boolean>(cdp, `Boolean(document.querySelector('[data-slot-id="drafts"] [data-part="count"]')?.hidden)`), true, 'badge hidden after sign-out reload');

      assert.deepEqual(errors, [], `unexpected runtime errors: ${errors.join('\n')}`);
      assert.deepEqual(consoleErrs.filter((e) => /Content Security Policy|CSP/i.test(e)), [], 'zero CSP violations');
    } finally {
      cdp2?.close();
      cdp?.close();
      for (const r of sseClients) { try { r.end(); } catch { /* ignore */ } }
      httpSrv.closeAllConnections?.();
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
  });

  it('[task-418] lazily promotes held composer plugin without losing text/caret/attachments/sends and stays safe on fail/no-composer/disabled', async () => {
    const chromeBin = findChromeBin();
    assert.ok(chromeBin, 'headless Chromium required for lazy composer CDP test');

    const port = await allocPort();
    const origin = `http://127.0.0.1:${port}`;
    let commEnabled = true;
    let commMode: 'pass' | 'hold' | 'fail' | 'nocomposer' = 'hold';
    let commSha = '1'.repeat(16);
    let heldComm: Array<() => void> = [];
    const pluginHits: string[] = [];
    const apiReads: string[] = [];
    const compCss = readdirSync(resolve(REPO_ROOT, 'clients/web/components'))
      .filter((f) => f.endsWith('.css') && f !== 'canvas_annotator.css' && f !== 'diff_view.css')
      .sort();

    const commBody = (withComposer: boolean): string => `export function registerWorkbenchPlugin(wb) {
      window.__sent = window.__sent || [];
      window.__commLoaded = (window.__commLoaded || 0) + 1;
      wb.registerPlugin({
        plugin: 'comm',
        ${withComposer ? `commands: [{
          id: 'comm.send', title: 'Send', description: 'Send message', category: 'Comm', door: 'two-way', capabilities: [],
          run: (args) => { window.__sent.push(args); return { ok: true }; },
        }],
        composer: {
          commandId: 'comm.send', targetPageId: 'stream', detailParam: 'thread', scopeParam: 'channel',
          supportsAttachments: true,
          getChannels: () => [{ id: 'main', label: 'main' }, { id: 'ops', label: 'ops' }],
        },` : ''}
        widgets: {
          'comm.feed': (el) => { el.textContent = 'Stream'; },
          'comm.thread': (el) => { el.textContent = 'Thread'; },
        },
      });
    }`;
    const workBody = `export function registerWorkbenchPlugin(wb) {
      wb.registerPlugin({
        plugin: 'work',
        widgets: {
          'work.list': (el) => { el.textContent = 'Board'; },
          'work.detail': (el) => { el.textContent = 'Task'; },
        },
      });
    }`;

    const buildManifest = () => ({
      ok: true,
      ui_version: 'lazy-comp-v1',
      asset_manifest_hash: SHA,
      user_name: 'alice',
      disabled: commEnabled ? [] : ['comm'],
      enabled: [
        {
          name: 'workbench', sha16: SHA, trust: 'first-party', ring: 'ring1a',
          bootUrl: `/plugin-assets/workbench/${SHA}/ui/dist/boot.js`,
          entryUrl: `/plugin-assets/workbench/${SHA}/ui/dist/index.js`,
          omnibox: { enabled: true },
          pages: [
            {
              id: 'settings', plugin: 'workbench', title: 'Settings', description: 'Open Settings.',
              icon: 'settings', ariaLabel: 'Settings', nav: 'actions', navOrder: 100, defaultPriority: 1000,
              mode: 'module', layout: 'pane', widget: 'workbench.settings',
              params: ['section', 'q', 'modified'], filterParams: ['q', 'modified'],
              unwindParams: ['section'], slash: 'settings', slashArgParam: 'section', omnibox: true, focus: true,
            },
            {
              id: 'drafts', plugin: 'workbench', title: 'Drafts', description: 'Browse unsent Omnibox drafts.',
              icon: 'edit', ariaLabel: 'Drafts', nav: 'none', navOrder: 22, defaultPriority: 999,
              mode: 'module', layout: 'pane', widget: 'workbench.drafts',
              params: ['q'], filterParams: ['q'], slash: 'drafts', slashArgParam: 'q', omnibox: true, focus: true,
            },
          ],
        },
        ...(commEnabled ? [{
          name: 'comm', sha16: commSha, trust: 'first-party', ring: 'ring1a',
          entryUrl: `/plugin-assets/comm/${commSha}/ui/dist/index.js`,
          omnibox: { enabled: true },
          pages: [{
            id: 'stream', plugin: 'comm', title: 'Stream', description: 'Stream page',
            icon: 'message-circle', ariaLabel: 'Stream', nav: 'primary', navOrder: 20, defaultPriority: 10,
            mode: 'module', layout: 'split', widget: 'comm.feed', detailWidget: 'comm.thread',
            detailParam: 'thread', scopeParam: 'channel', params: ['channel', 'thread', 'q'],
            filterParams: ['q'], unwindParams: ['thread'], slash: 'stream', omnibox: true, focus: true,
          }],
        }] : []),
        {
          name: 'work', sha16: SHA, trust: 'first-party', ring: 'ring1a',
          entryUrl: `/plugin-assets/work/${SHA}/ui/dist/index.js`,
          omnibox: { enabled: true },
          pages: [{
            id: 'board', plugin: 'work', title: 'Board', description: 'Board page',
            icon: 'check-square', ariaLabel: 'Board', nav: 'primary', navOrder: 30, defaultPriority: 20,
            mode: 'module', layout: 'split', widget: 'work.list', detailWidget: 'work.detail',
            detailParam: 'task', params: ['task', 'tab', 'q'],
            filterParams: ['tab', 'q'], unwindParams: ['task'], slash: 'board', omnibox: true, focus: true,
          }],
        },
      ],
    });

    const importMap = {
      imports: {
        '@imp/theme': `/assets/${SHA}/ui/theme/index.js`,
        '@imp/core/': `/assets/${SHA}/ui/core/`,
        '@imp/components/': `/assets/${SHA}/ui/components/`,
      },
    };
    const renderHtml = (): string => `<!doctype html><html><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="imp-ui-build-id" content="lazy-comp-v1">
<meta name="imp-asset-manifest" content="${SHA}">
<meta name="imp-instance-id" content="lazy-comp-inst">
<meta name="imp-user-name" content="alice">
<link rel="stylesheet" href="/ui/dist/theme.css">
<link rel="stylesheet" href="/ui/dist/boot.css">
${compCss.map((c) => `<link rel="stylesheet" href="/ui/components/${c}">`).join('\n')}
${['shell', 'topbar', 'bottombar', 'omnibox', 'settings', 'feedback'].map((c) => `<link rel="stylesheet" href="/packages/workbench/ui/${c}.css">`).join('\n')}
<script type="importmap" nonce="${NONCE}">${JSON.stringify(importMap)}</script>
<script type="application/json" id="imp-mvp-plugins">${JSON.stringify(buildManifest())}</script>
</head><body><div id="imp-root"></div>
<script type="module" nonce="${NONCE}" src="/plugin-assets/workbench/${SHA}/ui/dist/boot.js"></script>
</body></html>`;

    const sseClients = new Set<ServerResponse>();
    const releaseComm = (): void => { for (const fn of heldComm.splice(0)) fn(); };
    const httpSrv: Server = createHttpServer((req, res) => {
      const p = new URL(req.url ?? '/', origin).pathname;
      if (p === '/') {
        res.writeHead(200, { 'content-type': MIME['.html']!, 'cache-control': 'no-store' });
        res.end(renderHtml());
        return;
      }
      if (p.startsWith('/api/')) {
        if (p === '/api/events') {
          res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-store', connection: 'keep-alive' });
          res.write(`event: hello\ndata: ${JSON.stringify({ store_uid: 'uid-lazy-comp', seq: 1, schema_version: 1, ui_version: 'lazy-comp-v1' })}\n\n`);
          sseClients.add(res);
          req.on('close', () => sseClients.delete(res));
          return;
        }
        if (p === '/api/read') apiReads.push(p);
        res.setHeader('content-type', MIME['.json']!);
        res.setHeader('cache-control', 'no-store');
        if (p === '/api/mvp/plugins') res.end(JSON.stringify(buildManifest()));
        else if (p === '/api/settings') res.end(JSON.stringify({ file: { path: '/tmp/c.toml', exists: true, writable: true, baseHash: 'h1', overrideCount: 0 }, sections: [], pendingRestartKeys: [], allowRestart: false, unmodeledSections: [] }));
        else if (p === '/api/hello') res.end(JSON.stringify({ ok: true, capabilities: [], auth_required: false, principal: 'alice', instance_id: 'lazy-comp-inst' }));
        else if (p === '/api/version') res.end(JSON.stringify({ ui_version: 'lazy-comp-v1', asset_manifest_hash: SHA, build_id: 'lazy-comp-v1', schema_version: 1, min_client_schema_version: 1 }));
        else if (p === '/api/blobs') res.end(JSON.stringify({ id: 'b'.repeat(64), filename: 'paste.png', mime_type: 'image/png', size_bytes: 3 }));
        else res.end(JSON.stringify({ ok: true, seq: 1, results: [], nodes: [], edges: [], items: [], messages: [], channels: [], stores: [], has_more: false }));
        return;
      }
      const coreM = new RegExp(`^/assets/${SHA}/ui/(theme|core|components)/(.+)$`).exec(p);
      if (coreM) {
        let sub = coreM[2]!;
        if (!sub.endsWith('.js')) sub += '.js';
        const slash = sub.lastIndexOf('/');
        const fp = slash >= 0
          ? resolve(REPO_ROOT, 'clients', 'web', coreM[1]!, sub.slice(0, slash), 'dist', sub.slice(slash + 1))
          : resolve(REPO_ROOT, 'clients', 'web', coreM[1]!, 'dist', sub);
        if (existsSync(fp)) { res.writeHead(200, { 'content-type': MIME['.js']! }); res.end(readFileSync(fp)); return; }
      }
      const wbM = /^\/plugin-assets\/workbench\/[0-9a-f]{16}\/ui\/dist\/(.+)$/.exec(p);
      if (wbM) {
        let sub = wbM[1]!;
        if (!sub.endsWith('.js')) sub += '.js';
        const fp = resolve(WB_UI, 'dist', sub);
        if (existsSync(fp)) { res.writeHead(200, { 'content-type': MIME['.js']! }); res.end(readFileSync(fp)); return; }
      }
      const plugM = /^\/plugin-assets\/([a-z0-9_]+)\/[0-9a-f]{16}\/ui\/dist\/index\.js$/.exec(p);
      if (plugM) {
        const name = plugM[1]!;
        pluginHits.push(name);
        if (name === 'work') {
          res.writeHead(200, { 'content-type': MIME['.js']!, 'cache-control': 'no-store' });
          res.end(workBody);
          return;
        }
        if (name === 'comm') {
          if (commMode === 'fail') { res.writeHead(500); res.end('boom'); return; }
          const body = commBody(commMode !== 'nocomposer');
          const send = (): void => {
            res.writeHead(200, { 'content-type': MIME['.js']!, 'cache-control': 'no-store' });
            res.end(body);
          };
          if (commMode === 'hold') heldComm.push(send);
          else send();
          return;
        }
      }
      if (p.startsWith('/ui/') || p.startsWith('/packages/workbench/ui/')) {
        const fp = resolve(REPO_ROOT, p.startsWith('/ui/') ? `clients/web/${p.slice(4)}` : p.slice(1));
        if (existsSync(fp)) { res.writeHead(200, { 'content-type': MIME[extname(fp)] ?? 'application/octet-stream' }); res.end(readFileSync(fp)); return; }
      }
      res.writeHead(404);
      res.end('not found');
    });
    await new Promise<void>((res) => httpSrv.listen(port, '127.0.0.1', res));

    const cPort = await allocPort();
    const userDir = mkdtempSync(join(resolveTmpParent(), 'imp-lazy-comp-cdp-'));
    const chr: ChildProcess = spawn(
      chromeBin,
      ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', `--remote-debugging-port=${cPort}`, `--user-data-dir=${userDir}`, 'about:blank'],
      { stdio: 'ignore' },
    );
    let cdp: CdpClient | null = null;
    const errors: string[] = [];
    const consoleErrs: string[] = [];
    let cleanupErr: unknown;
    try {
      let wsUrl = '';
      await waitUntil(async () => {
        try {
          const list = (await (await fetch(`http://127.0.0.1:${cPort}/json/list`)).json()) as Array<{ type?: string; webSocketDebuggerUrl?: string }>;
          wsUrl = list.find((t) => t.type === 'page')?.webSocketDebuggerUrl ?? '';
          return Boolean(wsUrl);
        } catch { return false; }
      }, 'chrome debugger');
      cdp = await openCdp(wsUrl);
      await Promise.all([
        cdp.send('Page.enable'),
        cdp.send('Runtime.enable'),
        cdp.send('Emulation.setFocusEmulationEnabled', { enabled: true }),
      ]);
      cdp.on('Runtime.exceptionThrown', (p) => errors.push(JSON.stringify(p)));
      cdp.on('Runtime.consoleAPICalled', (p) => { if (p['type'] === 'error') consoleErrs.push(JSON.stringify(p['args'])); });

      const navCold = async (qs: string, view: string): Promise<void> => {
        pluginHits.length = 0;
        apiReads.length = 0;
        heldComm = [];
        await cdp!.send('Page.navigate', { url: `${origin}/${qs}` });
        const wantSha = commEnabled ? commSha : '';
        await waitUntil(() => evalJs<boolean>(cdp!, `(() => {
          const mf = document.getElementById('imp-mvp-plugins')?.textContent || '';
          const okMf = ${JSON.stringify(wantSha)} ? mf.includes(${JSON.stringify(wantSha)}) : mf.includes('"disabled":["comm"]');
          return Boolean(okMf && window.__impWorkbench?.pluginsSettled.peek() && window.__impWorkbench.view.peek() === ${JSON.stringify(view)});
        })()`), `cold ${qs}`);
        await sleep(120);
      };

      // (a) Cold /?view=settings at 1440x900: 0 off-route imports at idle; focus + type 'board' (matches a page/command)
      //     + double Enter while comm is held -> no bareQuery hijack, only comm imported, sends strictly once to main.
      await setVp(cdp, 1440, 900, false);
      commEnabled = true; commMode = 'hold'; commSha = '1'.repeat(16);
      await navCold('?view=settings', 'settings');
      assert.deepEqual(pluginHits, [], 'cold /?view=settings imports 0 off-route plugins at idle');
      const idleSnap = await evalJs<Record<string, unknown>>(cdp, `(() => {
        const w = document.querySelector('[data-widget="workbench.omnibox"]');
        const b = document.getElementById('workbench-omnibox');
        return { mode: w?.dataset.composerMode, pending: w?.dataset.composerPending, bare: b?.dataset.bareQuery ?? null };
      })()`);
      assert.deepEqual(idleSnap, { mode: 'compose', pending: 'true', bare: null });
      const readsBefore = apiReads.length;
      await evalJs(cdp, `(() => {
        const b = document.getElementById('workbench-omnibox');
        const inp = b.inputElement;
        inp.focus();
        inp.value = 'board';
        inp.setSelectionRange(5, 5);
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }));
        inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }));
      })()`);
      await waitUntil(() => heldComm.length === 1, 'comm import held once');
      await waitUntil(() => evalJs<boolean>(cdp!, `Boolean(document.querySelector('.imp-wb-omnibox-meta'))`), 'omnibox upgraded while comm held');
      // Press Enter a third time after omnibox.js upgrade while comm is still held.
      const whileHeld = await evalJs<Record<string, unknown>>(cdp, `(() => {
        const b = document.getElementById('workbench-omnibox');
        const inp = b.inputElement;
        const pop = b.popupOpen;
        inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }));
        return { val: b.value, pop, view: window.__impWorkbench.view.peek(), sent: window.__sent?.length ?? 0 };
      })()`);
      assert.deepEqual(whileHeld, { val: 'board', pop: false, view: 'settings', sent: 0 });
      assert.deepEqual(pluginHits, ['comm'], 'normal compose promotes only comm, not sibling work');
      releaseComm();
      await waitUntil(() => evalJs<boolean>(cdp!, `(window.__sent?.length ?? 0) === 1`), 'queued submit dispatched once');
      await sleep(80);
      const afterA = await evalJs<Record<string, unknown>>(cdp, `(() => ({
        count: window.__sent.length,
        body: window.__sent[0].body,
        channel: window.__sent[0].channel,
        sourceView: window.__sent[0].sourceView,
        val: document.getElementById('workbench-omnibox').value,
        pending: document.querySelector('[data-widget="workbench.omnibox"]')?.dataset.composerPending ?? null,
        mode: document.querySelector('[data-widget="workbench.omnibox"]')?.dataset.composerMode,
        view: window.__impWorkbench.view.peek(),
      }))()`);
      assert.deepEqual(afterA, {
        count: 1, body: 'board', channel: 'main', sourceView: 'settings',
        val: '', pending: null, mode: 'compose', view: 'settings',
      });
      assert.equal(apiReads.length, readsBefore, '0 extra /api/read calls for lazy main send');

      // (b) Immediate `>ops ping ops` + double Enter before omnibox.js/comm settle sends once to ops.
      commMode = 'hold'; commSha = '2'.repeat(16);
      await navCold('?view=settings', 'settings');
      await evalJs(cdp, `(() => {
        const b = document.getElementById('workbench-omnibox');
        const inp = b.inputElement;
        inp.focus();
        inp.value = '>ops ping ops';
        inp.setSelectionRange(13, 13);
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }));
        inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }));
      })()`);
      await waitUntil(() => heldComm.length === 1, 'comm held for >ops');
      await waitUntil(() => evalJs<boolean>(cdp!, `Boolean(document.querySelector('.imp-wb-omnibox-meta') && !document.querySelector('[data-part="send-pending"]')?.hidden)`), 'pre-upgrade >ops submit queued while comm held');
      assert.equal(await evalJs<string>(cdp, `document.getElementById('workbench-omnibox').value`), '>ops ping ops', 'fuzzy Go match must not swallow pending >ops submit');
      await evalJs(cdp, `document.getElementById('workbench-omnibox').inputElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }))`);
      releaseComm();
      await waitUntil(() => evalJs<boolean>(cdp!, `(window.__sent?.length ?? 0) === 1`), '>ops queued send dispatched');
      await sleep(80);
      const afterB = await evalJs<Record<string, unknown>>(cdp, `(() => ({
        count: window.__sent.length,
        body: window.__sent[0].body,
        channel: window.__sent[0].channel,
        sourceView: window.__sent[0].sourceView,
        val: document.getElementById('workbench-omnibox').value,
      }))()`);
      assert.deepEqual(afterB, { count: 1, body: 'ping ops', channel: 'ops', sourceView: 'settings', val: '' });

      // (b2) Multi-word non-channel `>Board page` + Enter while comm is held falls back to the selected Go destination.
      commMode = 'hold'; commSha = '9'.repeat(16);
      await navCold('?view=settings', 'settings');
      await evalJs(cdp, `(() => {
        const inp = document.getElementById('workbench-omnibox').inputElement;
        inp.focus();
        inp.value = '>Board page';
        inp.setSelectionRange(11, 11);
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }));
      })()`);
      await waitUntil(() => heldComm.length === 1, 'comm held for >Board page');
      releaseComm();
      await waitUntil(() => evalJs<boolean>(cdp!, `window.__impWorkbench.view.peek() === 'board'`), 'non-channel >Board page activates Go destination');
      assert.equal(await evalJs<number>(cdp, `window.__sent?.length ?? 0`), 0, 'non-channel Go destination must not send');

      // (c) Mid-draft caret preservation + insertMention + pasted file while comm is held (and seed attachment draft).
      commMode = 'hold'; commSha = '3'.repeat(16);
      await navCold('?view=settings', 'settings');
      await evalJs(cdp, `window.__impWorkbench.omnibox.insertMention('nova')`);
      await waitUntil(() => heldComm.length === 1, 'insertMention triggers comm import');
      await waitUntil(() => evalJs<boolean>(cdp!, `document.getElementById('workbench-omnibox').value === '@nova '`), 'mention inserted while held');
      await evalJs(cdp, `(() => {
        const inp = document.getElementById('workbench-omnibox').inputElement;
        inp.value = '@nova check caret';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        inp.setSelectionRange(6, 11);
      })()`);
      releaseComm();
      await waitUntil(() => evalJs<boolean>(cdp!, `!document.querySelector('[data-widget="workbench.omnibox"]')?.dataset.composerPending`), 'comm settled for caret check');
      const caretSnap = await evalJs<[string, number | null, number | null]>(cdp, `(() => {
        const inp = document.getElementById('workbench-omnibox').inputElement;
        return [inp.value, inp.selectionStart, inp.selectionEnd];
      })()`);
      assert.deepEqual(caretSnap, ['@nova check caret', 6, 11], 'caret & text preserved across composer upgrade');

      // Seed an omni draft with a staged attachment & reload cold /?view=drafts with comm held.
      const attId = await evalJs<string>(cdp, `(async () => {
        const wb = window.__impWorkbench;
        const f = new File([new Uint8Array([9, 8, 7])], 'note.png', { type: 'image/png' });
        const rec = await wb.offlineCache.stageBlob(f, { pinRef: 'draft:omni', filename: 'note.png', mime: 'image/png' });
        wb.drafts.set('omni', {
          text: 'draft with att',
          attachments: [{ blobId: rec.id, name: 'note.png', mime: 'image/png', size: 3 }],
          selectionStart: 2, selectionEnd: 7, updatedMs: Date.now(),
          origin: { view: 'board', params: { tab: 'global' }, viewLabel: 'Board' },
        });
        wb.drafts.flush();
        return rec.id;
      })()`);
      await sleep(150);
      commMode = 'hold'; commSha = '4'.repeat(16);
      await navCold('?view=drafts', 'drafts');
      await waitUntil(() => evalJs<boolean>(cdp!, `Boolean(document.querySelector('[data-draft-key="omni"] [data-action="resume-draft"]'))`), 'draft row ready');
      assert.deepEqual(pluginHits, [], 'cold /?view=drafts keeps comm unimported before resume');
      await evalJs(cdp, `document.querySelector('[data-draft-key="omni"] [data-action="resume-draft"]').click()`);
      await waitUntil(() => heldComm.length === 1, 'draft resume triggers comm import');
      const resumedHeld = await evalJs<Record<string, unknown>>(cdp, `(() => {
        const inp = document.getElementById('workbench-omnibox').inputElement;
        const snap = {
          val: inp.value, s: inp.selectionStart, e: inp.selectionEnd,
          chips: document.querySelectorAll('[data-part="attachment-chip"]').length,
          view: window.__impWorkbench.view.peek(),
        };
        inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }));
        inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }));
        return snap;
      })()`);
      assert.deepEqual(resumedHeld, { val: 'draft with att', s: 2, e: 7, chips: 1, view: 'board' });
      releaseComm();
      await waitUntil(() => evalJs<boolean>(cdp!, `(window.__sent?.length ?? 0) === 1`), 'resumed attachment draft sent once');
      await sleep(80);
      const afterC = await evalJs<Record<string, unknown>>(cdp, `(() => ({
        count: window.__sent.length,
        body: window.__sent[0].body,
        channel: window.__sent[0].channel,
        sourceView: window.__sent[0].sourceView,
        attIds: (window.__sent[0].attachments || []).map((a) => a.blobId),
        draftLeft: window.__impWorkbench.drafts.get('omni').text,
      }))()`);
      assert.deepEqual(afterC, {
        count: 1, body: 'draft with att', channel: 'main', sourceView: 'board', attIds: [attId], draftLeft: '',
      });

      // (d) Pasted file + Enter while comm is held stages and sends once with the attachment (443x862 mobile Send tap too).
      commMode = 'hold'; commSha = '5'.repeat(16);
      await setVp(cdp, 443, 862, true);
      await navCold('?view=settings', 'settings');
      await evalJs(cdp, `document.getElementById('workbench-omnibox').inputElement.focus()`);
      await waitUntil(() => heldComm.length === 1, 'comm held on mobile focus');
      await waitUntil(() => evalJs<boolean>(cdp!, `Boolean(document.querySelector('.imp-wb-omnibox-meta'))`), 'omnibox upgraded on mobile');
      await evalJs(cdp, `(() => {
        const inp = document.getElementById('workbench-omnibox').inputElement;
        const dt = new DataTransfer();
        dt.items.add(new File([new Uint8Array([1, 2, 3])], 'paste.png', { type: 'image/png' }));
        inp.dispatchEvent(new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true }));
        inp.value = 'mobile paste';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        document.querySelector('#workbench-omnibox [data-part="send"]').click();
      })()`);
      releaseComm();
      await waitUntil(() => evalJs<boolean>(cdp!, `(window.__sent?.length ?? 0) === 1`), 'mobile pasted send dispatched once');
      const afterD = await evalJs<Record<string, unknown>>(cdp, `(() => ({
        count: window.__sent.length,
        body: window.__sent[0].body,
        channel: window.__sent[0].channel,
        attNames: (window.__sent[0].attachments || []).map((a) => a.name),
      }))()`);
      assert.deepEqual(afterD, { count: 1, body: 'mobile paste', channel: 'main', attNames: ['paste.png'] });

      // (e) Module loading without registering a composer degrades cleanly to commands mode with 0 retry loops.
      await setVp(cdp, 1440, 900, false);
      commMode = 'nocomposer'; commSha = '6'.repeat(16);
      await navCold('?view=settings', 'settings');
      await evalJs(cdp, `(() => {
        const inp = document.getElementById('workbench-omnibox').inputElement;
        inp.focus();
        inp.value = 'keep nocomp';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }));
      })()`);
      await waitUntil(() => evalJs<boolean>(cdp!, `document.querySelector('[data-widget="workbench.omnibox"]')?.dataset.composerMode === 'commands'`), 'nocomposer degrades to commands');
      await evalJs(cdp, `(() => { const i = document.getElementById('workbench-omnibox').inputElement; i.blur(); i.focus(); })()`);
      await sleep(80);
      assert.equal(pluginHits.filter((n) => n === 'comm').length, 1, 'nocomposer does not retry');
      assert.equal(await evalJs<string>(cdp, `document.getElementById('workbench-omnibox').value`), 'keep nocomp');
      assert.equal(await evalJs<string | null>(cdp, `document.getElementById('workbench-omnibox').dataset.bareQuery ?? null`), 'true');

      // (f) Failed composer import degrades cleanly to commands mode, preserves draft, and never retry-loops.
      assert.deepEqual(errors, [], `unexpected runtime errors before fail case: ${errors.join('\n')}`);
      commMode = 'fail'; commSha = '7'.repeat(16);
      await navCold('?view=settings', 'settings');
      await evalJs(cdp, `(() => {
        const inp = document.getElementById('workbench-omnibox').inputElement;
        inp.focus();
        inp.value = 'keep fail';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }));
      })()`);
      await waitUntil(() => evalJs<boolean>(cdp!, `document.querySelector('[data-widget="workbench.omnibox"]')?.dataset.composerMode === 'commands'`), 'failed import degrades to commands');
      await evalJs(cdp, `(() => {
        const i = document.getElementById('workbench-omnibox').inputElement;
        i.blur(); i.focus();
        i.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }));
      })()`);
      await sleep(80);
      assert.equal(pluginHits.filter((n) => n === 'comm').length, 1, 'failed import must not retry-loop');
      assert.equal(await evalJs<string>(cdp, `document.getElementById('workbench-omnibox').value`), 'keep fail');

      // (g) Disabled composer plugin stays in commands mode with 0 fetches and 0 console/runtime errors.
      errors.length = 0;
      consoleErrs.length = 0;
      commEnabled = false; commMode = 'pass'; commSha = '8'.repeat(16);
      await navCold('?view=settings', 'settings');
      const disSnap = await evalJs<Record<string, unknown>>(cdp, `(async () => {
        const w = document.querySelector('[data-widget="workbench.omnibox"]');
        const b = document.getElementById('workbench-omnibox');
        const before = { mode: w?.dataset.composerMode, pending: w?.dataset.composerPending ?? null, bare: b?.dataset.bareQuery ?? null };
        b.inputElement.focus();
        b.inputElement.value = 'no composer';
        b.inputElement.dispatchEvent(new Event('input', { bubbles: true }));
        await new Promise((r) => setTimeout(r, 80));
        return { before, afterMode: w?.dataset.composerMode, afterBare: b?.dataset.bareQuery ?? null };
      })()`);
      assert.deepEqual(disSnap, {
        before: { mode: 'commands', pending: null, bare: 'true' },
        afterMode: 'commands',
        afterBare: 'true',
      });
      assert.deepEqual(pluginHits, [], 'disabled composer issues 0 plugin fetches');
      assert.deepEqual(errors, [], `unexpected runtime errors: ${errors.join('\n')}`);
      assert.deepEqual(consoleErrs, [], `unexpected console errors: ${consoleErrs.join('\n')}`);
    } finally {
      releaseComm();
      cdp?.close();
      for (const r of sseClients) { try { r.end(); } catch { /* ignore */ } }
      httpSrv.closeAllConnections?.();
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
  });
});
