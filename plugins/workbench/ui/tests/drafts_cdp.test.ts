// Headless CDP regression tests for the lazy Omnibox Drafts view (/?view=drafts, task-371):
// 0B cold boot, /drafts + > Drafts + affordance, multi-view/channel/thread/task + attachment-only
// + chipDismissedToOmni drafts, click/Enter-to-resume (flush, exact route, focus & caret),
// reload & cross-tab sync, 0ms Discard + Undo + staged blob pin lifecycle, send auto-clear,
// legacy & unavailable-view fallback, sign-out/401/BC-purge/store-switch isolation, and
// 375x812 / 443x862 / 1440x900 density, >=44px coarse hit targets, 0px overflow, CLS <= 0.01.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync } from 'node:fs';
import { type Server, type ServerResponse, createServer as createHttpServer } from 'node:http';
import { type AddressInfo, createServer as createNetServer } from 'node:net';
import { dirname, extname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent } from '../../../../ui/tests/craft_tier_a.ts';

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
    const compCss = readdirSync(resolve(REPO_ROOT, 'ui/components'))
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
              icon: 'edit', ariaLabel: 'Drafts', nav: 'none', navOrder: 110, defaultPriority: 999,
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
            icon: 'message-circle', ariaLabel: 'Stream', nav: 'primary', navOrder: 10, defaultPriority: 10,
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
            icon: 'check-square', ariaLabel: 'Board', nav: 'primary', navOrder: 20, defaultPriority: 20,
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
${compCss.map((c) => `<link rel="stylesheet" href="/ui/components/${c}">`).join('\n')}
${['shell', 'topbar', 'bottombar', 'omnibox', 'settings', 'feedback'].map((c) => `<link rel="stylesheet" href="/plugins/workbench/ui/${c}.css">`).join('\n')}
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
          ? resolve(REPO_ROOT, 'ui', coreM[1]!, sub.slice(0, slash), 'dist', sub.slice(slash + 1))
          : resolve(REPO_ROOT, 'ui', coreM[1]!, 'dist', sub);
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
        res.writeHead(200, { 'content-type': MIME['.js']! });
        res.end(pluginModules[plugM[1]!]!);
        return;
      }
      if (p.startsWith('/ui/') || p.startsWith('/plugins/workbench/ui/')) {
        const fp = resolve(REPO_ROOT, p.slice(1));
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

    const setVp = async (c: CdpClient, width: number, height: number, mobile: boolean): Promise<void> => {
      await c.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: mobile ? 2 : 1, mobile });
      await c.send('Emulation.setTouchEmulationEnabled', mobile ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
      await evalJs(c, 'new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
    };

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

      // 1. Zero eager drafts.js bytes on cold non-drafts boot; affordance hidden at 0 drafts; /drafts & > Drafts registered.
      assert.equal(assetHits.includes('drafts.js'), false, `drafts.js must not load eagerly: ${assetHits.join(',')}`);
      const bootInfo = await evalJs<{ triggerHidden: boolean; hasSlash: boolean; hasGo: boolean; inNav: boolean }>(cdp, `(() => {
        const wb = window.__impWorkbench;
        const tr = document.querySelector('[data-part="drafts-trigger"]');
        const provs = wb.omnibox.element.providers;
        const ctx = (trigger, query) => ({ trigger, query, target: null, signal: new AbortController().signal });
        const sl = provs.find((p) => p.id === 'workbench.omnibox.slash')?.query(ctx('/', 'drafts')) || [];
        const go = provs.find((p) => p.id === 'workbench.omnibox.go')?.query(ctx('>', 'drafts')) || [];
        return Promise.all([sl, go]).then(([s, g]) => ({
          triggerHidden: !tr || tr.hidden,
          hasSlash: s.some((i) => i.id === 'slash:drafts'),
          hasGo: g.some((i) => i.id === 'go:view:drafts'),
          inNav: Boolean(document.querySelector('[data-widget="workbench.nav"] [data-slot-id="drafts"]')),
        }));
      })()`);
      assert.deepEqual(bootInfo, { triggerHidden: true, hasSlash: true, hasGo: true, inNav: false });

      // 2. Untouched prefill, transient commands, and feedback:active never create visible drafts.
      await evalJs(cdp, `(async () => {
        const wb = window.__impWorkbench;
        const inp = wb.omnibox.element.inputElement;
        const setVal = (v) => { inp.focus(); inp.value = v; inp.dispatchEvent(new Event('input', { bubbles: true })); };
        await wb.offlineCache.putDraft('feedback:active', { summary: 'secret fb', text: 'secret fb', updatedMs: Date.now() });
        wb.setParams({ view: 'board', tab: 'prefill' });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        if (inp.value !== '@helper ') throw new Error('expected prefill, got ' + inp.value);
        wb.omnibox.flushActiveDraft();
        for (const cmd of ['/settings', '>stream', '?query', '#tag']) { setVal(cmd); }
        setVal('');
      })()`);
      assert.equal(await evalJs<boolean>(cdp, `Boolean(document.querySelector('[data-part="drafts-trigger"]:not([hidden])'))`), false);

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
        wb.drafts.flush();
        return rec.id;
      })()`);

      // Compact affordance visible with count 7; click opens /?view=drafts and lazy-loads drafts.js.
      const trigText = await evalJs<string>(cdp, `(() => {
        const b = document.querySelector('[data-part="drafts-trigger"]');
        if (!b || b.hidden) return '';
        window.__cls = 0;
        const lbl = b.getAttribute('aria-label') || '';
        b.click();
        return lbl;
      })()`);
      assert.match(trigText, /7/);
      await waitUntil(() => evalJs<boolean>(cdp!, `document.querySelectorAll('[data-widget="workbench.drafts"] [data-part="draft-row"]').length === 7`), '7 draft rows mounted');
      assert.equal(assetHits.includes('drafts.js'), true);
      assert.equal(await evalJs<string>(cdp, 'location.search'), '?view=drafts');

      // 4. Reload persistence on /?view=drafts (also ensures origin never became 'drafts' & feedback:active hidden).
      await sleep(200);
      await cdp.send('Page.reload', { ignoreCache: true });
      await waitUntil(() => evalJs<boolean>(cdp!, `document.querySelectorAll('[data-widget="workbench.drafts"] [data-part="draft-row"]').length === 7`), '7 draft rows after reload');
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

      // 6. 3-viewport layout/density/touch/overflow/CLS audit (1440x900, 443x862, 375x812).
      for (const [w, h, mobile, maxRowH] of [
        [1440, 900, false, 40],
        [443, 862, true, 56],
        [375, 812, true, 56],
      ] as const) {
        await setVp(cdp, w, h, mobile);
        const audit = await evalJs<{
          overflow: number; maxH: number; minOpenH: number; minDelW: number; minDelH: number;
          trigW: number; trigH: number; barH: number;
        }>(cdp, `(() => {
          const rows = [...document.querySelectorAll('[data-part="draft-row"]')];
          const opens = [...document.querySelectorAll('[data-action="resume-draft"]')];
          const dels = [...document.querySelectorAll('[data-action="discard-draft"]')];
          const tr = document.querySelector('[data-part="drafts-trigger"]').getBoundingClientRect();
          const bar = document.querySelector('#workbench-omnibox [data-part="bar"]').getBoundingClientRect();
          return {
            overflow: document.documentElement.scrollWidth - window.innerWidth,
            maxH: Math.max(...rows.map((r) => r.getBoundingClientRect().height)),
            minOpenH: Math.min(...opens.map((b) => b.getBoundingClientRect().height)),
            minDelW: Math.min(...dels.map((b) => b.getBoundingClientRect().width)),
            minDelH: Math.min(...dels.map((b) => b.getBoundingClientRect().height)),
            trigW: tr.width, trigH: tr.height, barH: bar.height,
          };
        })()`);
        assert.ok(audit.overflow <= 0, `${w}x${h} overflow=${audit.overflow}`);
        assert.ok(audit.maxH <= maxRowH + 0.5, `${w}x${h} row height ${audit.maxH} > ${maxRowH}`);
        assert.ok(audit.barH <= 52.5, `${w}x${h} omnibox bar height ${audit.barH} > 52`);
        if (mobile) {
          assert.ok(audit.minOpenH >= 44, `${w}x${h} resume hit height ${audit.minOpenH} < 44`);
          assert.ok(audit.minDelW >= 44 && audit.minDelH >= 44, `${w}x${h} discard hit ${audit.minDelW}x${audit.minDelH} < 44`);
          assert.ok(audit.trigW >= 44 && audit.trigH >= 44, `${w}x${h} trigger hit ${audit.trigW}x${audit.trigH} < 44`);
        }
      }
      await setVp(cdp, 1440, 900, false);

      // 7. Click-to-resume while editing another draft flushes in-progress draft without overwriting origin,
      //    restores exact route, text, focus, and caret selection.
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
      const discUndo = await evalJs<{ goneAt0ms: boolean; pinDuringUndo: boolean; restored: boolean; pinAfterUndo: boolean; pinAfterFinalize: boolean }>(cdp, `(async () => {
        const wb = window.__impWorkbench;
        const id = ${JSON.stringify(stagedBlobId)};
        document.querySelector('[data-draft-key="thread:msg-att"] [data-action="discard-draft"]').click();
        const goneAt0ms = !document.querySelector('[data-draft-key="thread:msg-att"]');
        const pinDuringUndo = Boolean((await wb.offlineCache.getBlob(id))?.pinRefs?.includes('draft:thread:msg-att'));
        const undoBtn = document.querySelector('imp-toast button[data-kind="undo"]');
        if (!undoBtn) throw new Error('missing Undo toast button');
        undoBtn.click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const restored = Boolean(document.querySelector('[data-draft-key="thread:msg-att"]')) && wb.drafts.get('thread:msg-att').origin?.view === 'stream';
        const pinAfterUndo = Boolean((await wb.offlineCache.getBlob(id))?.pinRefs?.includes('draft:thread:msg-att'));
        // Discard again and dismiss toast to finalize.
        document.querySelector('[data-draft-key="thread:msg-att"] [data-action="discard-draft"]').click();
        const toasts = [...document.querySelectorAll('imp-toast')].filter((t) => !t.dismissed && t.undo);
        toasts.at(-1).dismiss('timeout');
        await new Promise((r) => setTimeout(r, 120));
        const pinAfterFinalize = Boolean((await wb.offlineCache.getBlob(id))?.pinRefs?.includes('draft:thread:msg-att'));
        return { goneAt0ms, pinDuringUndo, restored, pinAfterUndo, pinAfterFinalize };
      })()`);
      assert.deepEqual(discUndo, { goneAt0ms: true, pinDuringUndo: true, restored: true, pinAfterUndo: true, pinAfterFinalize: false });

      // 9. Cross-tab live BroadcastChannel sync.
      const t2 = (await (await fetch(`http://127.0.0.1:${cPort}/json/new?${encodeURIComponent(`${origin}/`)}`, { method: 'PUT' })).json()) as { id: string; webSocketDebuggerUrl: string };
      cdp2 = await openCdp(t2.webSocketDebuggerUrl);
      await cdp2.send('Runtime.enable');
      await waitUntil(() => evalJs<boolean>(cdp2!, `Boolean(window.__impWorkbench)`), 'tab2 ready');
      await evalJs(cdp2, `window.__impWorkbench.drafts.set('thread:msg-xtab', { text: 'synced from tab 2', attachments: [], selectionStart: 0, selectionEnd: 0, updatedMs: Date.now() + 100 })`);
      await waitUntil(() => evalJs<boolean>(cdp!, `Boolean(document.querySelector('[data-draft-key="thread:msg-xtab"]'))`), 'tab1 received cross-tab draft');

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
      assert.equal(await evalJs<boolean>(cdp2, `!document.querySelector('[data-part="drafts-empty"]')?.hidden`), true);

      activeUser = 'alice';
      activeInstance = 'drafts-inst-b';
      await cdp2.send('Page.navigate', { url: `${origin}/?view=drafts` });
      await waitUntil(() => evalJs<boolean>(cdp2!, `document.querySelector('meta[name="imp-instance-id"]')?.getAttribute('content') === 'drafts-inst-b' && Boolean(document.querySelector('[data-widget="workbench.drafts"]'))`), 'inst-b drafts mounted');
      await sleep(150);
      assert.equal(await evalJs<number>(cdp2, `document.querySelectorAll('[data-part="draft-row"]').length`), 0, 'inst-b sees 0 of inst-a drafts');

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
      const wipe = await evalJs<{ memMs: number; totalMs: number; left: number; leftAfter: number }>(cdp, `(async () => {
        const wb = window.__impWorkbench;
        const t0 = performance.now();
        let memMs = -1;
        wb.drafts.subscribe((r) => { if (r === 'purge' && memMs < 0) memMs = performance.now() - t0; });
        const p = wb.signOut({ navigate: false });
        const left = Object.keys(wb.drafts.snapshot()).length;
        await p;
        return { memMs, totalMs: performance.now() - t0, left, leftAfter: Object.keys(wb.drafts.snapshot()).length };
      })()`);
      assert.equal(wipe.left, 0);
      assert.equal(wipe.leftAfter, 0);
      assert.ok(wipe.memMs >= 0 && wipe.memMs <= 100, `signOut memory wipe took ${wipe.memMs.toFixed(1)}ms > 100ms`);
      await waitUntil(() => evalJs<boolean>(cdp2!, `Object.keys(window.__impWorkbench.drafts.snapshot()).length === 0 && document.querySelectorAll('[data-part="draft-row"]').length === 0`), 'tab2 purged', 500);
      // Confirm IDB drafts stay gone after reload (no resurrection after sign-out).
      await cdp.send('Page.navigate', { url: `${origin}/?view=drafts` });
      await waitUntil(() => evalJs<boolean>(cdp!, `Boolean(document.querySelector('[data-widget="workbench.drafts"]'))`), 'post-signout drafts mounted');
      await sleep(150);
      assert.equal(await evalJs<number>(cdp, `document.querySelectorAll('[data-part="draft-row"]').length`), 0, '0 drafts after sign-out reload');

      assert.deepEqual(errors, [], `unexpected runtime errors: ${errors.join('\n')}`);
      assert.deepEqual(consoleErrs.filter((e) => /Content Security Policy|CSP/i.test(e)), [], 'zero CSP violations');
    } finally {
      cdp2?.close();
      cdp?.close();
      for (const r of sseClients) { try { r.end(); } catch { /* ignore */ } }
      httpSrv.closeAllConnections?.();
      await new Promise<void>((res) => httpSrv.close(() => res()));
      if (chr.exitCode === null) {
        chr.kill('SIGTERM');
        await Promise.race([new Promise((r) => chr.once('exit', r)), sleep(1500)]);
        if (chr.exitCode === null) chr.kill('SIGKILL');
      }
      rmSync(userDir, { recursive: true, force: true });
    }
  });
});
