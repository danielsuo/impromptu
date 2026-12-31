// Hermetic headless Chrome CDP verification for goal-1454 M1.4:
// 1. Compiled-dist Workbench harness: P0/P1/P2 scheduling (P0 sync input/Escape preemption,
//    <= 8 ms P2 slices, MessageChannel fallback without rIC/isInputPending, P1 1x/rAF per-entity
//    latest-wins coalescing), EC1 (live SSE/signal pause + WAAPI pause + 1-frame reconcile),
//    EC2 (viewport resize & theme toggle while warm-frozen), EC3 (6-view LRU eviction, < 64 KiB
//    snapshots, DOM/listener bounds across repeated tours, warm revisit 2xrAF/LoAF/CLS),
//    EC5 (unsent draft + cursor + scroll + <details> + pageHook snapshot + secret exclusion +
//    sign-out wipe).
// 2. Live `imp ui` 6-view tour (chat, tasks, agents, flywheel, models, settings): real plugins,
//    0 background DOM mutations & 0 background GET polls on warm-frozen views, live SSE update
//    while tasks is warm-frozen (0 frozen mutations -> reconciles on resume), unsent draft
//    preservation, warm revisit 2xrAF/LoAF/CLS, and post-GC DOM/listener footprint.

import assert from 'node:assert/strict';
import {type ChildProcess, spawn} from 'node:child_process';
import {existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, writeFileSync} from 'node:fs';
import {createServer as createHttpServer, type Server, type ServerResponse} from 'node:http';
import {type AddressInfo, createServer as createNetServer} from 'node:net';
import {dirname, extname, join, resolve} from 'node:path';
import {describe, it} from 'node:test';
import {fileURLToPath} from 'node:url';

import {findChromeBin, resolveTmpParent, stopChromeAndCleanProfile} from './craft_tier_a.ts';
import {dsCommit} from './direct_store_seed.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '..', '..', '..');
const CHROME = findChromeBin();
const IMP_BIN = [
  process.env['IMP_BIN'],
  resolve(REPO_ROOT, 'target/debug/imp'),
  resolve(REPO_ROOT, 'target/release/imp'),
].find((p): p is string => Boolean(p && existsSync(p))) ?? null;
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME_SKIP = !CHROME && !REQUIRE_CDP ? 'Chrome unavailable' : false;
const LIVE_CDP_SKIP = !CHROME && !REQUIRE_CDP
  ? 'Chrome unavailable'
  : !IMP_BIN && !REQUIRE_CDP
    ? 'IMP_BIN unavailable'
    : false;

const MIME: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.woff2': 'font/woff2',
};

const TOUR_PAGES = [
  {
    id: 'chat', plugin: 'chat', title: 'Chat', icon: 'message-square',
    nav: 'primary', navOrder: 10, defaultPriority: 10, mode: 'module', layout: 'split',
    widget: 'chat.feed', detailWidget: 'chat.thread', detailTitle: 'Thread', detailParam: 'thread',
    split: { ratios: [0.64, 0.36], minSizesPx: [320, 280], persistKey: 'chat.split', allowSwapFloat: false, drawerBelowPx: 900, stackBelowPx: 700 },
    params: ['thread', 'q'], filterParams: ['q'], unwindParams: ['thread'], omnibox: true, focus: true,
  },
  {
    id: 'tasks', plugin: 'tasks', title: 'Tasks', icon: 'check-square',
    nav: 'primary', navOrder: 20, defaultPriority: 20, mode: 'module', layout: 'split',
    widget: 'tasks.board', detailWidget: 'tasks.detail', detailTitle: 'Task', detailParam: 'task',
    split: { ratios: [0.6, 0.4], minSizesPx: [320, 280], persistKey: 'tasks.split', allowSwapFloat: false, drawerBelowPx: 900, stackBelowPx: 700 },
    params: ['task', 'q'], filterParams: ['q'], unwindParams: ['task'], omnibox: true, focus: true,
  },
  {
    id: 'agents', plugin: 'agents', title: 'Agents', icon: 'users',
    nav: 'primary', navOrder: 30, defaultPriority: 30, mode: 'module', layout: 'pane',
    widget: 'agents.list', params: ['q'], omnibox: true, focus: true,
  },
  {
    id: 'flywheel', plugin: 'flywheel', title: 'Flywheel', icon: 'pinwheel',
    nav: 'primary', navOrder: 40, defaultPriority: 40, mode: 'module', layout: 'pane',
    widget: 'flywheel.dash', params: ['q'], omnibox: true, focus: true,
  },
  {
    id: 'models', plugin: 'models', title: 'Models', icon: 'cpu',
    nav: 'primary', navOrder: 50, defaultPriority: 50, mode: 'module', layout: 'pane',
    widget: 'models.view', params: ['q'], omnibox: true, focus: true,
  },
  {
    id: 'views', plugin: 'views', title: 'Views', icon: 'layout-grid',
    nav: 'primary', navOrder: 60, defaultPriority: 60, mode: 'module', layout: 'pane',
    widget: 'views.list', params: ['q'], omnibox: true, focus: true,
  },
  {
    id: 'diff', plugin: 'diff', title: 'Diff', icon: 'git-compare',
    nav: 'primary', navOrder: 70, defaultPriority: 70, mode: 'module', layout: 'pane',
    widget: 'diff.view', params: ['q'], omnibox: true, focus: true,
  },
  {
    id: 'notes', plugin: 'notes', title: 'Notes', icon: 'file-text',
    nav: 'primary', navOrder: 80, defaultPriority: 80, mode: 'module', layout: 'pane',
    widget: 'notes.view', params: ['q'], omnibox: true, focus: true,
  },
] as const;

function allocPort(): Promise<number> {
  return new Promise((res, rej) => {
    const s = createNetServer();
    s.listen(0, '127.0.0.1', () => {
      const a = s.address();
      if (!a || typeof a === 'string') { s.close(); rej(new Error('no port')); return; }
      s.close(() => res(a.port));
    });
    s.on('error', rej);
  });
}

interface Cdp {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(method: string, fn: (params: Record<string, unknown>) => void): void;
  close(): void;
}

async function openCdp(wsUrl: string): Promise<Cdp> {
  const ws = new WebSocket(wsUrl);
  await new Promise<void>((res, rej) => {
    ws.addEventListener('open', () => res(), { once: true });
    ws.addEventListener('error', rej, { once: true });
  });
  let seq = 0;
  const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
  const subs = new Map<string, Array<(p: Record<string, unknown>) => void>>();
  ws.addEventListener('message', (ev) => {
    const m = JSON.parse(String(ev.data)) as {
      id?: number; method?: string; params?: Record<string, unknown>;
      result?: Record<string, unknown>; error?: { message?: string };
    };
    if (typeof m.id === 'number') {
      const p = pending.get(m.id);
      pending.delete(m.id);
      if (p) {
        if (m.error) p.rej(new Error(m.error.message ?? 'CDP error'));
        else p.res(m.result ?? {});
      }
    } else if (m.method) {
      for (const fn of subs.get(m.method) ?? []) fn(m.params ?? {});
    }
  });
  ws.addEventListener('close', () => {
    for (const p of pending.values()) p.rej(new Error('CDP closed'));
    pending.clear();
  });
  return {
    send: (method, params = {}) => new Promise((res, rej) => {
      const id = ++seq;
      pending.set(id, { res, rej });
      ws.send(JSON.stringify({ id, method, params }));
    }),
    on: (method, fn) => { subs.set(method, [...(subs.get(method) ?? []), fn]); },
    close: () => ws.close(),
  };
}

async function launchChrome(): Promise<{ cdp: Cdp; stop: () => Promise<void> }> {
  assert.ok(CHROME, 'Chrome binary required');
  const tmp = mkdtempSync(join(resolveTmpParent(), 'imp-m14-chr-'));
  const proc = spawn(
    CHROME,
    [
      '--headless=new',
      '--no-sandbox',
      '--disable-gpu',
      '--disable-dev-shm-usage',
      '--no-first-run',
      '--no-default-browser-check',
      '--no-proxy-server',
      '--disable-background-networking',
      '--disable-extensions',
      '--disable-sync',
      '--disable-dbus',
      '--password-store=basic',
      '--disable-frame-rate-limit',
      '--disable-gpu-vsync',
      '--remote-debugging-port=0',
      `--user-data-dir=${tmp}`,
      'about:blank',
    ],
    {
      stdio: ['ignore', 'ignore', 'pipe'],
      env: { ...process.env, DBUS_SESSION_BUS_ADDRESS: 'disabled:', XDG_RUNTIME_DIR: tmp },
    },
  );
  let stderrTail = '';
  let cPort = 0;
  proc.stderr?.on('data', (chunk: Buffer) => {
    const next = stderrTail + chunk.toString('utf8');
    if (!cPort) {
      const m = /DevTools listening on ws:\/\/127\.0\.0\.1:(\d+)\//.exec(next);
      if (m) cPort = Number(m[1]);
    }
    stderrTail = next.slice(-2048);
  });
  let cdp: Cdp | null = null;
  try {
    let wsUrl = '';
    const deadline = Date.now() + 30_000;
    while (!wsUrl && Date.now() < deadline && proc.exitCode === null && proc.signalCode === null) {
      if (cPort) {
        try {
          const list = (await (await fetch(`http://127.0.0.1:${cPort}/json/list`)).json()) as Array<{ type?: string; webSocketDebuggerUrl?: string }>;
          wsUrl = list.find((t) => t.type === 'page')?.webSocketDebuggerUrl ?? '';
        } catch { /* retry */ }
      }
      if (!wsUrl) await new Promise((r) => setTimeout(r, 50));
    }
    if (!wsUrl) {
      throw new Error(`Chrome CDP did not start (exit=${proc.exitCode}, signal=${proc.signalCode}): ${stderrTail.trim()}`);
    }
    cdp = await openCdp(wsUrl);
    await Promise.all([
      cdp.send('Page.enable'),
      cdp.send('Runtime.enable'),
      cdp.send('Network.enable'),
      cdp.send('Performance.enable'),
    ]);
  } catch (err) {
    try { cdp?.close(); } catch { /* ignore */ }
    await stopChromeAndCleanProfile(proc, tmp);
    throw err;
  }
  const activeCdp = cdp;
  return {
    cdp: activeCdp,
    stop: async () => {
      try { activeCdp.close(); } catch { /* ignore */ }
      await stopChromeAndCleanProfile(proc, tmp);
    },
  };
}

async function evalAsync(cdp: Cdp, body: string): Promise<unknown> {
  const r = await cdp.send('Runtime.evaluate', {
    expression: `(async () => {\n${body}\n})()`,
    awaitPromise: true,
    returnByValue: true,
  });
  const ex = r['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
  if (ex) throw new Error(ex.exception?.description ?? ex.text ?? JSON.stringify(ex));
  return (r['result'] as { value: unknown }).value;
}

async function readPerfFootprint(cdp: Cdp): Promise<{
  domElements: number;
  nodes: number;
  listeners: number;
  layoutDurationMs: number;
  recalcStyleDurationMs: number;
}> {
  await cdp.send('HeapProfiler.collectGarbage');
  await cdp.send('HeapProfiler.collectGarbage');
  const res = await cdp.send('Performance.getMetrics');
  const map = new Map<string, number>();
  for (const m of (res['metrics'] as Array<{ name: string; value: number }>) ?? []) {
    map.set(m.name, m.value);
  }
  const domElements = await evalAsync(cdp, 'return document.querySelectorAll("*").length;') as number;
  return {
    domElements,
    nodes: Math.round(map.get('Nodes') ?? 0),
    listeners: Math.round(map.get('JSEventListeners') ?? 0),
    layoutDurationMs: Number(((map.get('LayoutDuration') ?? 0) * 1000).toFixed(2)),
    recalcStyleDurationMs: Number(((map.get('RecalcStyleDuration') ?? 0) * 1000).toFixed(2)),
  };
}

function buildHarnessHtml(): string {
  const compCss = readdirSync(resolve(REPO_ROOT, 'clients/web/components'))
    .filter((f) => f.endsWith('.css') && f !== 'canvas_annotator.css')
    .sort()
    .map((f) => `  <link rel="stylesheet" href="/repo/clients/web/components/${f}">`)
    .join('\n');
  const wbCss = readdirSync(resolve(REPO_ROOT, 'packages/workbench/ui'))
    .filter((f) => f.endsWith('.css'))
    .sort()
    .map((f) => `  <link rel="stylesheet" href="/repo/packages/workbench/ui/${f}">`)
    .join('\n');
  return `<!doctype html>
<html lang="en" data-theme="default" data-scheme="dark" data-motion="reduce">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
  <title>M1.4 Scheduler &amp; Hibernation Harness</title>
  <link rel="stylesheet" href="/repo/clients/web/dist/theme.css">
  <link rel="stylesheet" href="/repo/clients/web/dist/boot.css">
${compCss}
${wbCss}
  <script type="importmap">
  {
    "imports": {
      "@imp/theme": "/assets/ui/theme/index.js",
      "@imp/theme/": "/assets/ui/theme/",
      "@imp/core/": "/assets/ui/core/",
      "@imp/components/": "/assets/ui/components/"
    }
  }
  </script>
</head>
<body>
  <div id="imp-root" data-imp-shell="mvp"></div>
  <script type="module">
    import * as wb from '/repo/packages/workbench/ui/dist/index.js';
    import * as reactive from '@imp/core/reactive.js';
    import * as queueMod from '@imp/core/queue.js';
    import * as themeMod from '@imp/theme';
    window.__wb = wb;
    window.__reactive = reactive;
    window.__queueMod = queueMod;
    window.__themeMod = themeMod;
    window.__tourPages = ${JSON.stringify(TOUR_PAGES)};
    window.__loafs = [];
    window.__cls = 0;
    try {
      new PerformanceObserver((list) => {
        for (const e of list.getEntries()) window.__loafs.push({ start: e.startTime, duration: e.duration });
      }).observe({ type: 'long-animation-frame', buffered: false });
    } catch {}
    try {
      new PerformanceObserver((list) => {
        for (const e of list.getEntries()) {
          if (!e.hadRecentInput) window.__cls += e.value;
        }
      }).observe({ type: 'layout-shift', buffered: false });
    } catch {}
    window.__makeSettings = () => ({
      file: '/tmp/config.toml',
      baseHash: 'h-m14',
      pendingRestartKeys: [],
      allowRestart: false,
      unmodeledSections: [],
      sections: [{
        id: 'ui', title: 'Interface', description: 'Appearance', category: 'Core', order: 10,
        fields: [{
          path: 'ui.theme', key: 'theme', label: 'Theme', description: 'Color theme',
          kind: { type: 'enum', options: ['system', 'light', 'dark'] },
          defaultValue: 'system', effectiveValue: 'dark', source: 'user',
          modified: false, locked: false, restartRequired: false, secret: false,
        }],
      }],
    });
    window.__makeBackend = (onSub) => ({
      fetchBootstrap: async () => ({ messages: [], mentions: [], lastSeq: 1, uiVersion: 'm14', uiConstructions: [] }),
      fetchPluginManifest: async () => ({ enabled: [], disabled: [], attachmentSources: [] }),
      fetchAttachmentSources: async () => [],
      listAttachmentSourceItems: async () => [],
      attachSourceItem: async () => { throw new Error('unused'); },
      uploadSourceFile: async () => { throw new Error('unused'); },
      fetchPendingApprovals: async () => ({ ok: true, items: [], count: 0 }),
      commitReply: async () => ({ ok: true, messageId: 'm-1' }),
      submitFeedback: async () => ({ ok: true, id: 'fb-1' }),
      subscribeEvents: (h) => { onSub?.(h); h.onOpen(); return () => {}; },
      settings: {
        getSettings: async () => window.__makeSettings(),
        patchSettings: async () => { throw new Error('unused'); },
        getRawConfig: async () => ({ file: '/tmp/config.toml', content: '' }),
        requestRestart: async () => ({ ok: true }),
      },
    });
    window.__m14Ready = true;
  </script>
</body>
</html>`;
}

async function startHarnessServer(): Promise<{
  baseUrl: string;
  sseClients: Set<ServerResponse>;
  stop: () => Promise<void>;
}> {
  const sseClients = new Set<ServerResponse>();
  const sendJson = (res: ServerResponse, status: number, body: unknown): void => {
    const buf = Buffer.from(JSON.stringify(body));
    res.writeHead(status, { 'content-type': 'application/json; charset=utf-8', 'content-length': String(buf.length), 'cache-control': 'no-store' });
    res.end(buf);
  };
  const server: Server = createHttpServer((req, res) => {
    const url = new URL(req.url ?? '/', 'http://127.0.0.1');
    const p = url.pathname;
    if (p === '/') {
      const html = Buffer.from(buildHarnessHtml());
      res.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'content-length': String(html.length), 'cache-control': 'no-store' });
      res.end(html);
      return;
    }
    if (p.startsWith('/assets/ui/')) {
      const rel = `clients/web/${decodeURIComponent(p.slice('/assets/ui/'.length))}`;
      const slash = rel.lastIndexOf('/');
      const abs = slash > 0 ? resolve(REPO_ROOT, rel.slice(0, slash), 'dist', rel.slice(slash + 1)) : '';
      if (!abs || !abs.startsWith(REPO_ROOT + '/') || !existsSync(abs)) {
        res.writeHead(404); res.end('not found'); return;
      }
      res.writeHead(200, { 'content-type': MIME[extname(abs)] ?? 'application/octet-stream' });
      res.end(readFileSync(abs));
      return;
    }
    if (p.startsWith('/repo/')) {
      const rel = decodeURIComponent(p.slice('/repo/'.length));
      const abs = resolve(REPO_ROOT, rel);
      if (!abs.startsWith(REPO_ROOT + '/') || !existsSync(abs)) {
        res.writeHead(404); res.end('not found'); return;
      }
      res.writeHead(200, { 'content-type': MIME[extname(abs)] ?? 'application/octet-stream' });
      res.end(readFileSync(abs));
      return;
    }
    if (p === '/api/events') {
      res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache', connection: 'keep-alive' });
      res.write(`event: hello\ndata: ${JSON.stringify({ store_uid: 'm14-uid-1', schema_version: 8, head_seq: 1, events_floor_seq: 0 })}\n\n`);
      sseClients.add(res);
      req.on('close', () => sseClients.delete(res));
      return;
    }
    if (p === '/api/settings') {
      sendJson(res, 200, { file: '/tmp/config.toml', base_hash: 'h1', pending_restart_keys: [], allow_restart: false, unmodeled_sections: [], sections: [] });
      return;
    }
    if (p === '/api/read') {
      sendJson(res, 200, { ok: true, nodes: [], edges: [], rows: [], head_seq: 1, store_uid: 'm14-uid-1', schema_version: 8 });
      return;
    }
    if (p === '/api/inbox') {
      sendJson(res, 200, { ok: true, store_id: 'default', pending_count: 0, by_kind: {}, count: 0, items: [] });
      return;
    }
    sendJson(res, 200, { ok: true, messages: [], mentions: [], last_seq: 1, ui_version: 'm14', enabled: [], disabled: [], attachmentSources: [], sources: [] });
  });
  await new Promise<void>((res) => server.listen(0, '127.0.0.1', () => res()));
  const addr = server.address() as AddressInfo;
  return {
    baseUrl: `http://127.0.0.1:${addr.port}`,
    sseClients,
    stop: () => new Promise<void>((res) => {
      for (const c of sseClients) c.destroy();
      sseClients.clear();
      server.closeAllConnections?.();
      server.close(() => res());
    }),
  };
}

describe('M1.4 global P0/P1/P2 scheduler & 3-state view hibernation (Chrome CDP)', () => {
  it('1. hermetic Workbench CDP: P0/P1/P2 lanes, EC1-EC5, 6-view tour LRU, < 64 KiB snapshots, draft/scroll restore & bounded DOM/listeners', { skip: CHROME_SKIP }, async () => {
    const srv = await startHarnessServer();
    let chr: Awaited<ReturnType<typeof launchChrome>> | null = null;
    try {
      chr = await launchChrome();
      const { cdp } = chr;
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await cdp.send('Page.navigate', { url: `${srv.baseUrl}/` });
      const deadline = Date.now() + 15_000;
      while (Date.now() < deadline) {
        try { if (await evalAsync(cdp, 'return Boolean(window.__m14Ready);') as boolean) break; } catch { /* wait */ }
        await new Promise((r) => setTimeout(r, 25));
      }
      assert.equal(await evalAsync(cdp, 'return Boolean(window.__m14Ready);') as boolean, true);

      // Mount Workbench with 5 module views + built-in settings.
      await evalAsync(cdp, `
        const { signal, effect } = window.__reactive;
        const root = document.getElementById('imp-root');
        const st = {
          mounts: {}, unmounts: {}, renders: {}, events: [], lifecycle: [],
          chatSig: signal(0), chatInView: signal(true), chatDeactivated: 0,
          chatAnim: null, chatExtra: { tab: 'pinned', filter: 'unread' },
          throwNextSnap: false, restoredExtra: null,
          resizeCount: 0, streamHandler: null,
        };
        window.__st = st;
        window.addEventListener('resize', () => { st.resizeCount += 1; });
        const handle = window.__wb.mountWorkbench(root, {
          url: window.__wb.createMemoryUrlDriver('?view=chat'),
          backend: window.__makeBackend((h) => { st.streamHandler = h.onEvent; }),
          loadPlugins: false,
          initialPages: window.__tourPages,
        });
        window.__h = handle;

        handle.registerPlugin({
          plugin: 'chat',
          pageHooks: [{
            id: 'chat',
            onViewStateChange: (state, info) => { st.lifecycle.push({ pageId: 'chat', state, ...info }); },
          }],
        });
        handle.registerPlugin({
          plugin: 'tasks',
          pageHooks: [{
            id: 'tasks',
            captureSnapshot: () => {
              if (st.throwNextSnap) throw new Error('boom');
              return { ...st.chatExtra };
            },
            restoreSnapshot: (snap) => { st.restoredExtra = snap; },
          }],
        });

        const makeHeavyRows = (host, id, count, sig) => {
          const sc = document.createElement('div');
          sc.dataset.part = 'scroll';
          sc.style.cssText = 'overflow:auto;height:100%;max-height:600px;';
          sc.addEventListener('click', () => {}, { signal: sig });
          for (let i = 0; i < count; i++) {
            const row = document.createElement('div');
            row.style.height = '40px';
            row.textContent = id + ' row ' + i;
            if (i < 20) row.addEventListener('click', () => {}, { signal: sig });
            sc.append(row);
          }
          host.append(sc);
          return sc;
        };

        handle.registerWidget('chat.feed', (host, ctx) => {
          st.mounts.chat = (st.mounts.chat ?? 0) + 1;
          const badge = document.createElement('div');
          badge.id = 'chat-counter';
          host.append(badge);
          const animEl = document.createElement('div');
          animEl.style.cssText = 'width:8px;height:8px;';
          host.append(animEl);
          st.chatAnim = animEl.animate([{ opacity: 0.2 }, { opacity: 1 }], { duration: 1000, iterations: Infinity });

          const ta = document.createElement('textarea');
          ta.dataset.draftKey = 'composer-inline';
          const pw = document.createElement('input');
          pw.type = 'password';
          pw.id = 'chat-pw';
          const sec = document.createElement('input');
          sec.type = 'text';
          sec.id = 'chat-secret';
          sec.setAttribute('data-secret', '1');
          const det = document.createElement('details');
          det.id = 'chat-details';
          const sum = document.createElement('summary');
          sum.textContent = 'More';
          det.append(sum);
          host.append(ta, pw, sec, det);
          makeHeavyRows(host, 'chat', 60, ctx.signal);

          effect(() => {
            const v = st.chatSig.value;
            st.renders.chat = (st.renders.chat ?? 0) + 1;
            badge.textContent = 'v=' + v;
          }, { key: 'chat:counter' });
          effect(() => {
            if (ctx.params.value.view !== 'chat') st.chatDeactivated += 1;
          });
          handle.subscribeStoreEvents((ev) => { st.events.push(ev.kind); }, ctx.signal);
          return () => { st.unmounts.chat = (st.unmounts.chat ?? 0) + 1; };
        });

        handle.registerWidget('chat.thread', (host) => {
          const d = document.createElement('div'); d.textContent = 'thread'; host.append(d);
        });

        for (const [wid, id] of [
          ['tasks.board', 'tasks'],
          ['agents.list', 'agents'],
          ['flywheel.dash', 'flywheel'],
          ['models.view', 'models'],
          ['views.list', 'views'],
          ['diff.view', 'diff'],
          ['notes.view', 'notes'],
        ]) {
          handle.registerWidget(wid, (host, ctx) => {
            st.mounts[id] = (st.mounts[id] ?? 0) + 1;
            host.addEventListener('imp-wb-view-lifecycle', (ev) => {
              st.lifecycle.push({ ...ev.detail });
            }, { signal: ctx.signal });
            if (id === 'tasks') {
              const ta = document.createElement('textarea');
              ta.dataset.draftKey = 'tasks-inline';
              const pw = document.createElement('input');
              pw.type = 'password';
              pw.id = 'tasks-pw';
              const sec = document.createElement('input');
              sec.type = 'text';
              sec.id = 'tasks-secret';
              sec.setAttribute('data-secret', '1');
              const det = document.createElement('details');
              det.id = 'tasks-details';
              const sum = document.createElement('summary');
              sum.textContent = 'More';
              det.append(sum);
              host.append(ta, pw, sec, det);
            }
            makeHeavyRows(host, id, 60, ctx.signal);
            return () => { st.unmounts[id] = (st.unmounts[id] ?? 0) + 1; };
          });
        }
        handle.registerWidget('tasks.detail', (host) => {
          const d = document.createElement('div'); d.textContent = 'task detail'; host.append(d);
        });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `);
      const fp0 = await readPerfFootprint(cdp);

      // Verify P0/P1/P2 scheduler & EC4 (P0 input/Escape preempts P2; <= 8 ms slice; MessageChannel fallback).
      const schedRes = await evalAsync(cdp, `
        const { signal, effect } = window.__reactive;
        const h = window.__h;
        const st = window.__st;
        const before = st.renders.chat;
        for (let i = 1; i <= 10; i++) st.chatSig.value = i;
        const syncAfter = st.renders.chat - before;
        await new Promise((r) => requestAnimationFrame(r));
        const rafAfter = st.renders.chat - before;
        const counterText = document.getElementById('chat-counter').textContent;

        // P0 input turn (Escape keydown) promotes signal effect synchronously.
        const escSig = signal(0);
        let escSeen = 0;
        const stopEsc = effect(() => { escSeen = escSig.value; });
        let escSync = false;
        const onKey = () => { escSig.value = 42; escSync = escSeen === 42; };
        document.addEventListener('keydown', onKey, { once: true });
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        stopEsc();

        // P2 slice <= 8 ms + P0 preemption inside live handle.queue.
        const p2Log = [];
        let p2Turn = 0;
        const yieldsBefore = h.queue.stats().idleYields;
        await new Promise((resolve) => {
          h.queue.schedule('P2', () => {
            p2Log.push('p2:1@' + p2Turn);
            const cur = p2Turn;
            queueMicrotask(() => { if (p2Turn === cur) p2Turn += 1; });
            h.queue.schedule('P0', () => p2Log.push('p0:click@' + p2Turn));
          });
          h.queue.schedule('P2', () => {
            p2Log.push('p2:2@' + p2Turn);
            resolve();
          });
        });
        const yieldsDelta = h.queue.stats().idleYields - yieldsBefore;

        // Safari/WKWebView fallback: no rIC, no navigator.scheduling.isInputPending -> MessageChannel yields at <= 8 ms.
        let fakeNow = 0;
        let mcTurn = 0;
        const mcTurns = [];
        const sq = window.__queueMod.createQueue({
          idleFallbackMs: 0,
          idleSliceMs: 8,
          host: {
            now: () => fakeNow,
            requestIdleCallback: undefined,
            cancelIdleCallback: undefined,
            isInputPending: () => false,
          },
        });
        await new Promise((resolve) => {
          for (let i = 0; i < 4; i++) {
            sq.schedule('P2', () => {
              mcTurns.push(mcTurn);
              const cur = mcTurn;
              queueMicrotask(() => { if (mcTurn === cur) mcTurn += 1; });
              fakeNow += 5;
              if (i === 3) resolve();
            });
          }
        });
        sq.dispose();

        return { syncAfter, rafAfter, counterText, escSync, p2Log, yieldsDelta, mcTurns };
      `) as Record<string, unknown>;
      assert.equal(schedRes['syncAfter'], 0, 'P1 updates must not flush synchronously outside P0');
      assert.equal(schedRes['rafAfter'], 1, '10 P1 updates must coalesce into 1 rAF render');
      assert.equal(schedRes['counterText'], 'v=10');
      assert.equal(schedRes['escSync'], true, 'Escape keydown must execute synchronously in P0');
      assert.deepEqual(schedRes['p2Log'], ['p2:1@0', 'p0:click@0', 'p2:2@1'], 'P0 must preempt P2 slice to next macrotask');
      assert.ok(Number(schedRes['yieldsDelta']) >= 1);
      const mcTurns = schedRes['mcTurns'] as number[];
      assert.equal(mcTurns[0], mcTurns[1]);
      assert.ok(mcTurns[2]! > mcTurns[1]!, `expected MessageChannel yield: ${JSON.stringify(mcTurns)}`);

      // EC1: Live signal/event updates while warm-frozen + WAAPI pause + leaving deactivation + 1-frame reconcile.
      const ec1 = await evalAsync(cdp, `
        const h = window.__h;
        const st = window.__st;
        const chatEl = document.querySelector('[data-wb-view="chat"]');
        const chatSlot = document.querySelector('[data-widget-slot="chat.feed"]');
        st.chatDeactivated = 0;
        h.navigateView('tasks', { task: 't-1' });
        const deactivatedOnLeave = st.chatDeactivated;
        const frozenAttrs = {
          hidden: chatEl.hidden,
          inert: chatEl.inert,
          paneInactive: chatEl.dataset.paneInactive,
          viewState: chatEl.dataset.viewState,
          contentVisibility: getComputedStyle(chatEl).contentVisibility,
          animState: st.chatAnim?.playState,
        };
        let frozenMutations = 0;
        const mo = new MutationObserver((recs) => { frozenMutations += recs.length; });
        mo.observe(chatSlot, { childList: true, subtree: true, attributes: true, characterData: true });
        const rendersBefore = st.renders.chat;
        for (let i = 11; i <= 25; i++) st.chatSig.value = i;
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
        const frozenRenders = st.renders.chat - rendersBefore;
        const dirtyWhileFrozen = h.inspect().viewLifecycle.dirty.includes('chat');
        mo.disconnect();

        // Resume chat at unchanged viewport -> 0 synthetic resize, reconciles in 1 rAF to v=25.
        st.lifecycle.length = 0;
        const resizesBefore = st.resizeCount;
        h.navigateView('chat');
        await new Promise((r) => requestAnimationFrame(r));
        const resumeRenders = st.renders.chat - rendersBefore;
        const textAfter = document.getElementById('chat-counter').textContent;
        const animAfter = st.chatAnim?.playState;
        const chatActiveEv = st.lifecycle.find((e) => e.pageId === 'chat' && e.state === 'active');
        const resizesDelta = st.resizeCount - resizesBefore;
        return {
          deactivatedOnLeave, frozenAttrs, frozenMutations, frozenRenders, dirtyWhileFrozen,
          resumeRenders, textAfter, animAfter, chatActiveEv, resizesDelta, mounts: st.mounts.chat,
        };
      `) as Record<string, unknown>;
      assert.equal(ec1['deactivatedOnLeave'], 1, 'leaving view params deactivation effect must run once on freeze');
      assert.deepEqual(ec1['frozenAttrs'], {
        hidden: true, inert: true, paneInactive: 'true', viewState: 'warm-frozen',
        contentVisibility: 'hidden', animState: 'paused',
      });
      assert.equal(ec1['frozenMutations'], 0, '0 DOM mutations while warm-frozen');
      assert.equal(ec1['frozenRenders'], 0, '0 effect renders while warm-frozen');
      assert.equal(ec1['dirtyWhileFrozen'], true);
      assert.equal(ec1['resumeRenders'], 1, 'coalesced 15 frozen updates into 1 render on resume');
      assert.equal(ec1['textAfter'], 'v=25');
      assert.equal(ec1['animAfter'], 'running');
      assert.equal((ec1['chatActiveEv'] as Record<string, unknown>)['needsLayoutSync'], false);
      assert.equal(ec1['resizesDelta'], 0, 'unchanged viewport must not trigger resize sync');
      assert.equal(ec1['mounts'], 1);

      // EC2: Viewport resize while tasks is warm-frozen + theme toggle while chat is warm-frozen.
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1024, height: 768, deviceScaleFactor: 1, mobile: false });
      const ec2 = await evalAsync(cdp, `
        const h = window.__h;
        const st = window.__st;
        window.dispatchEvent(new Event('resize'));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        st.lifecycle.length = 0;
        const rBefore = st.resizeCount;
        h.navigateView('tasks', { task: 't-1' });
        await new Promise((r) => requestAnimationFrame(r));
        const tasksEv = st.lifecycle.find((e) => e.pageId === 'tasks' && e.state === 'active');
        const resizeSyncCount = st.resizeCount - rBefore;
        const tasksEl = document.querySelector('[data-wb-view="tasks"]');
        const tasksWidth = tasksEl.getBoundingClientRect().width;
        const overflow = document.documentElement.scrollWidth > window.innerWidth;

        // Toggle theme while chat is warm-frozen.
        window.__themeMod.setTheme({ scheme: 'light' }, { persist: false });
        st.lifecycle.length = 0;
        h.navigateView('chat');
        await new Promise((r) => requestAnimationFrame(r));
        const chatThemeEv = st.lifecycle.find((e) => e.pageId === 'chat' && e.state === 'active');
        window.__themeMod.setTheme({ scheme: 'dark' }, { persist: false });
        return { tasksEv, resizeSyncCount, tasksWidth, overflow, chatThemeEv };
      `) as Record<string, unknown>;
      assert.equal((ec2['tasksEv'] as Record<string, unknown>)['viewportChanged'], true);
      assert.equal((ec2['tasksEv'] as Record<string, unknown>)['needsLayoutSync'], true);
      assert.equal(ec2['resizeSyncCount'], 1, 'exactly 1 clean resize sync on resume after resize');
      assert.ok(Number(ec2['tasksWidth']) > 0 && Number(ec2['tasksWidth']) <= 1024);
      assert.equal(ec2['overflow'], false);
      assert.equal((ec2['chatThemeEv'] as Record<string, unknown>)['themeChanged'], true);
      assert.equal((ec2['chatThemeEv'] as Record<string, unknown>)['needsLayoutSync'], true);
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await evalAsync(cdp, 'window.dispatchEvent(new Event("resize")); await new Promise((r) => requestAnimationFrame(r));');

      // EC3 + EC5: Prepare draft/cursor/scroll/details/secrets on tasks (unpinned), then run 9-view tour
      // proving 6 warm-frozen desktop cap, chat pinned, and oldest unpinned (tasks, agents) hibernated.
      const ec3 = await evalAsync(cdp, `
        const h = window.__h;
        const st = window.__st;
        h.navigateView('tasks');
        await new Promise((r) => requestAnimationFrame(r));
        const ta = document.querySelector('textarea[data-draft-key="tasks-inline"]');
        ta.value = 'hello unsent draft world';
        ta.setSelectionRange(6, 12);
        document.getElementById('tasks-pw').value = 'hunter2';
        document.getElementById('tasks-secret').value = 'api-key-xyz';
        document.getElementById('tasks-details').open = true;
        const sc = document.querySelector('[data-widget-slot="tasks.board"] [data-part="scroll"]');
        sc.scrollTop = 320;
        const scrollSaved = sc.scrollTop;
        // Also test throwing captureSnapshot rolls back to last good snapshot ({ tab: 'pinned', filter: 'unread' }).
        st.throwNextSnap = true;

        h.navigateView('agents');
        h.navigateView('flywheel');
        h.navigateView('models');
        h.navigateView('views');
        h.navigateView('diff');
        h.navigateView('notes');
        await new Promise((r) => requestAnimationFrame(r));
        const after8 = h.inspect().viewLifecycle;
        const tasksSlotAfter8 = document.querySelector('[data-widget-slot="tasks.board"]').childNodes.length;
        const tasksViewStateAfter8 = document.querySelector('[data-wb-view="tasks"]').dataset.viewState;
        const chatViewStateAfter8 = document.querySelector('[data-wb-view="chat"]').dataset.viewState;

        h.navigateView('settings');
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const after9 = h.inspect().viewLifecycle;
        const emptyHibernated = ['tasks', 'agents'].every((id) => {
          const el = document.querySelector('[data-wb-view="' + id + '"]');
          const slots = [...el.querySelectorAll('[data-widget-slot]')];
          return el.dataset.viewState === 'hibernated' && slots.every((s) => s.childNodes.length === 0);
        });

        // Drain prior cold-mount frames/LoAF callbacks, then measure warm-frozen revisit 2xrAF, LoAF, CLS.
        await new Promise((r) => setTimeout(r, 80));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        await new Promise((r) => setTimeout(r, 0));
        const nt0 = performance.now();
        let noopOneRafMs = 0;
        await new Promise((r) => requestAnimationFrame(() => {
          noopOneRafMs = performance.now() - nt0;
          requestAnimationFrame(r);
        }));
        const noopTwoRafMs = Number((performance.now() - nt0).toFixed(2));
        noopOneRafMs = Number(noopOneRafMs.toFixed(2));
        await new Promise((r) => setTimeout(r, 0));
        const warmRevisits = [];
        for (const target of ['models', 'flywheel', 'models', 'flywheel', 'models']) {
          window.__loafs.length = 0;
          window.__cls = 0;
          const t0 = performance.now();
          h.navigateView(target);
          const syncMs = performance.now() - t0;
          let oneRafMs = 0;
          await new Promise((r) => requestAnimationFrame(() => {
            oneRafMs = performance.now() - t0;
            requestAnimationFrame(r);
          }));
          const twoRafMs = performance.now() - t0;
          await new Promise((r) => setTimeout(r, 0));
          const hits = window.__loafs.filter((e) => e.start >= t0 - 1);
          warmRevisits.push({
            target,
            syncMs: Number(syncMs.toFixed(2)),
            oneRafMs: Number(oneRafMs.toFixed(2)),
            twoRafMs: Number(twoRafMs.toFixed(2)),
            frameMs: Number((twoRafMs - oneRafMs).toFixed(2)),
            loafs: hits.length,
            loafDetails: hits.map((e) => Number(e.duration.toFixed(1))),
            cls: Number(window.__cls.toFixed(4)),
          });
        }

        // Return to hibernated tasks and verify draft, cursor, scroll, details, extra, and secret exclusion.
        st.throwNextSnap = false;
        h.navigateView('tasks');
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const ta2 = document.querySelector('textarea[data-draft-key="tasks-inline"]');
        const sc2 = document.querySelector('[data-widget-slot="tasks.board"] [data-part="scroll"]');
        return {
          scrollSaved,
          after8,
          tasksSlotAfter8,
          tasksViewStateAfter8,
          chatViewStateAfter8,
          after9,
          emptyHibernated,
          warmRevisits,
          chatMounts: st.mounts.chat,
          tasksMounts: st.mounts.tasks,
          tasksUnmounts: st.unmounts.tasks,
          draft: ta2.value,
          selStart: ta2.selectionStart,
          selEnd: ta2.selectionEnd,
          pw: document.getElementById('tasks-pw').value,
          secret: document.getElementById('tasks-secret').value,
          detailsOpen: document.getElementById('tasks-details').open,
          scrollRestored: sc2.scrollTop,
          restoredExtra: st.restoredExtra,
          noopOneRafMs,
          noopTwoRafMs,
        };
      `) as Record<string, unknown>;
      const after8 = ec3['after8'] as { active: string; warmFrozen: string[]; hibernated: string[]; snapshotBytes: Record<string, number> };
      assert.equal(after8.active, 'notes');
      assert.deepEqual(after8.warmFrozen, ['diff', 'views', 'models', 'flywheel', 'agents', 'chat']);
      assert.ok(after8.hibernated.includes('tasks'));
      assert.ok((after8.snapshotBytes['tasks'] ?? 0) > 0 && (after8.snapshotBytes['tasks'] ?? 0) < 65536);
      assert.equal(ec3['tasksSlotAfter8'], 0, 'hibernated tasks DOM must be freed');
      assert.equal(ec3['tasksViewStateAfter8'], 'hibernated');
      assert.equal(ec3['chatViewStateAfter8'], 'warm-frozen', 'chat must stay pinned warm-frozen');

      const after6 = ec3['after9'] as { active: string; warmFrozen: string[]; hibernated: string[]; snapshotBytes: Record<string, number> };
      assert.equal(after6.active, 'settings');
      assert.deepEqual(after6.warmFrozen, ['notes', 'diff', 'views', 'models', 'flywheel', 'chat']);
      assert.equal(ec3['emptyHibernated'], true);
      for (const [k, b] of Object.entries(after6.snapshotBytes)) {
        assert.ok(b < 65536, `snapshot ${k} must be < 64 KiB, got ${b}`);
      }
      assert.equal(ec3['chatMounts'], 1, 'pinned chat must never unmount during tour');
      assert.equal(ec3['tasksMounts'], 2);
      assert.equal(ec3['tasksUnmounts'], 1);
      assert.equal(ec3['draft'], 'hello unsent draft world');
      assert.equal(ec3['selStart'], 6);
      assert.equal(ec3['selEnd'], 12);
      assert.equal(ec3['pw'], '', 'password inputs must never be snapshotted');
      assert.equal(ec3['secret'], '', 'data-secret inputs must never be snapshotted');
      assert.equal(ec3['detailsOpen'], true);
      assert.equal(ec3['scrollRestored'], ec3['scrollSaved']);
      assert.deepEqual(ec3['restoredExtra'], { tab: 'pinned', filter: 'unread' });

      const warmRevisits = ec3['warmRevisits'] as Array<{ target: string; syncMs: number; twoRafMs: number; loafs: number; cls: number }>;
      for (const w of warmRevisits) {
        assert.equal(w.loafs, 0, `expected 0 LoAF on warm revisit to ${w.target}: ${JSON.stringify(w)}`);
        assert.equal(w.cls, 0, `expected CLS=0 on warm revisit to ${w.target}: ${JSON.stringify(w)}`);
      }

      // Post-GC footprint after tour 1 vs tour 2 (ending on same active + 6 warm views).
      const fp1 = await readPerfFootprint(cdp);
      await evalAsync(cdp, `
        const h = window.__h;
        for (const v of ['agents', 'views', 'diff', 'notes', 'settings', 'flywheel', 'models', 'tasks']) {
          h.navigateView(v);
          await new Promise((r) => requestAnimationFrame(r));
        }
        await new Promise((r) => requestAnimationFrame(r));
      `);
      const fp2 = await readPerfFootprint(cdp);
      console.log('[M14_HARNESS_RECEIPT]', JSON.stringify({
        noopRaf: { oneRafMs: ec3['noopOneRafMs'], twoRafMs: ec3['noopTwoRafMs'] },
        warmRevisits,
        snapshotBytesAfter6: after6.snapshotBytes,
        baseline: fp0,
        tour1: fp1,
        tour2: fp2,
        domGrowthVsBaselinePct: Number((((fp2.domElements - fp0.domElements) / Math.max(1, fp0.domElements)) * 100).toFixed(2)),
        listenerGrowthVsBaselinePct: Number((((fp2.listeners - fp0.listeners) / Math.max(1, fp0.listeners)) * 100).toFixed(2)),
        domGrowthPct: Number((((fp2.domElements - fp1.domElements) / Math.max(1, fp1.domElements)) * 100).toFixed(2)),
        listenerGrowthPct: Number((((fp2.listeners - fp1.listeners) / Math.max(1, fp1.listeners)) * 100).toFixed(2)),
      }));
      assert.ok(fp2.domElements <= 1500, `expected <= 1500 live DOM elements, got ${fp2.domElements}`);
      // 6 warm-frozen views retained on desktop (up from 2 in M1.4): each adds ~60 rows (~360 total)
      // while remaining <= 1500 total and 0% leak across repeated 9-view tours.
      assert.ok(fp2.domElements <= Math.ceil(fp0.domElements * 1.75), `DOM grew >75% vs baseline: ${fp0.domElements} -> ${fp2.domElements}`);
      assert.ok(fp2.listeners <= Math.ceil(fp0.listeners * 1.5), `Listeners grew >50% vs baseline: ${fp0.listeners} -> ${fp2.listeners}`);
      assert.equal(fp2.domElements, fp1.domElements, `DOM leaked across repeat tour: ${fp1.domElements} -> ${fp2.domElements}`);
      assert.ok(fp2.nodes <= Math.ceil(fp1.nodes * 1.25), `Nodes grew >25%: ${fp1.nodes} -> ${fp2.nodes}`);
      assert.ok(fp2.listeners <= fp1.listeners, `Listeners leaked across repeat tour: ${fp1.listeners} -> ${fp2.listeners}`);

      // Sign-out wipes all hibernated snapshots.
      const afterSignOut = await evalAsync(cdp, `
        await window.__h.signOut({ navigate: false });
        return window.__h.inspect().viewLifecycle.totalSnapshotBytes;
      `) as number;
      assert.equal(afterSignOut, 0, 'signOut must wipe hibernated L1 snapshots');
    } finally {
      try { await chr?.stop(); } finally { await srv.stop(); }
    }
  });

  it('2. live imp ui CDP: 6-view tour (chat, tasks, agents, flywheel, models, settings), 0 frozen renders/polls, live SSE reconcile & bounded footprint', { skip: LIVE_CDP_SKIP }, async () => {
    assert.ok(CHROME && IMP_BIN);
    const port = await allocPort();
    const baseUrl = `http://127.0.0.1:${port}`;
    const srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-m14-srv-'));
    let srv: ChildProcess | null = null;
    let chr: Awaited<ReturnType<typeof launchChrome>> | null = null;
    try {
      for (const d of ['data', 'home', 'xdg', 'state']) mkdirSync(join(srvTmp, d), { recursive: true });
      const cfg = join(srvTmp, 'xdg', 'config.toml');
      writeFileSync(cfg, '[ui]\ndeveloper_mode = true\nuser_name = "tester"\n\n[plugins.flywheel]\nenabled = true\n', { mode: 0o600 });
      const env: NodeJS.ProcessEnv = { ...process.env };
      for (const k of Object.keys(env)) if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
      Object.assign(env, {
        HOME: join(srvTmp, 'home'),
        XDG_CONFIG_HOME: join(srvTmp, 'xdg'),
        XDG_STATE_HOME: join(srvTmp, 'state'),
        XDG_DATA_HOME: join(srvTmp, 'data'),
        IMP_REPO_ROOT: REPO_ROOT,
        IMP_UI_ASSETS_ROOT: REPO_ROOT,
        IMP_STORE_NO_DAEMON: '1',
      });
      let srvLog = '';
      srv = spawn(
        IMP_BIN,
        ['serve', 'ui', '--config', cfg, '--state', join(srvTmp, 'data', 'store.db'), '--bind', '127.0.0.1', '--port', String(port), '--no-auth', '--no-hot-reload'],
        { cwd: REPO_ROOT, env, stdio: ['ignore', 'pipe', 'pipe'] },
      );
      srv.stdout?.on('data', (c: Buffer) => { srvLog += c.toString('utf8'); });
      srv.stderr?.on('data', (c: Buffer) => { srvLog += c.toString('utf8'); });
      let ready = false;
      for (let i = 0; i < 150 && !ready; i++) {
        if (srv.exitCode !== null) throw new Error(`imp ui exited ${srv.exitCode}: ${srvLog}`);
        try { ready = (await fetch(`${baseUrl}/readyz`)).ok; } catch { /* wait */ }
        if (!ready) await new Promise((r) => setTimeout(r, 100));
      }
      assert.equal(ready, true, `imp ui did not become ready: ${srvLog}`);

      const postCommit = async (ops: readonly unknown[]): Promise<void> => {
        await dsCommit(baseUrl, ops);
      };
      const nowMs = Date.now();
      await postCommit([
        ...Array.from({ length: 6 }, (_, i) => ({
          PutNode: {
            id: `task:m14-${i + 1}`,
            tags: ['task', i === 0 ? 'status:blocked' : 'status:in_progress', 'priority:1', ...(i === 0 ? ['flywheel'] : [])],
            owner: 'human:owner',
            body: { title: `M14 task ${i + 1}`, status: i === 0 ? 'blocked' : 'in_progress', priority: 1 },
          },
        })),
        {
          PutNode: {
            id: 'agent:worker1',
            tags: ['actor', 'agent'],
            owner: 'human:owner',
            body: { name: 'worker1', role: 'worker', last_heartbeat_at: nowMs, working_on: 'task:m14-2' },
          },
        },
        {
          PutNode: {
            id: 'agent:worker2',
            tags: ['actor', 'agent'],
            owner: 'human:owner',
            body: { name: 'worker2', role: 'worker', last_heartbeat_at: nowMs },
          },
        },
      ]);

      chr = await launchChrome();
      const { cdp } = chr;
      const apiGets: string[] = [];
      let recordGets = false;
      cdp.on('Network.requestWillBeSent', (ev) => {
        if (!recordGets) return;
        const req = ev['request'] as { method?: string; url?: string } | undefined;
        if (req?.method === 'GET' && req.url && req.url.includes('/api/')) {
          apiGets.push(req.url);
        }
      });

      const waitFor = async (expr: string, label: string, timeoutMs = 20_000): Promise<void> => {
        const dl = Date.now() + timeoutMs;
        while (Date.now() < dl) {
          try { if (await evalAsync(cdp, `return Boolean(${expr});`) as boolean) return; } catch { /* wait */ }
          await new Promise((r) => setTimeout(r, 40));
        }
        throw new Error(`timed out waiting for ${label}`);
      };

      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await cdp.send('Page.navigate', { url: `${baseUrl}/?view=chat` });
      await waitFor('window.__impWorkbench?.pluginsSettled.peek()', 'chat boot settle');
      await evalAsync(cdp, `
        window.__loafs = [];
        window.__cls = 0;
        try {
          new PerformanceObserver((l) => { for (const e of l.getEntries()) window.__loafs.push({ start: e.startTime, duration: e.duration }); })
            .observe({ type: 'long-animation-frame', buffered: false });
        } catch {}
        try {
          new PerformanceObserver((l) => { for (const e of l.getEntries()) if (!e.hadRecentInput) window.__cls += e.value; })
            .observe({ type: 'layout-shift', buffered: false });
        } catch {}
        // Seed an unsent draft in the workbench draft store for chat.
        window.__impWorkbench.drafts.set('m14:chat-draft', { text: 'unsent live chat draft', attachments: [] });
        window.__impWorkbench.drafts.flush();
      `);
      const baseline = await readPerfFootprint(cdp);

      const tour = ['tasks', 'agents', 'flywheel', 'models', 'settings'] as const;
      const steps: Array<{ requested: string; active: string | null; warmFrozen: string[]; hibernated: string[]; snapshotBytes: Record<string, number> }> = [];
      for (const v of tour) {
        await evalAsync(cdp, `window.__impWorkbench.navigateView(${JSON.stringify(v)});`);
        await waitFor(
          `(() => {
            const wb = window.__impWorkbench;
            const cur = wb.inspect().view;
            const el = document.querySelector('[data-wb-view="' + cur + '"]');
            const slot = el?.querySelector('[data-widget-slot]');
            return el && !el.hidden && slot && slot.childNodes.length > 0 && wb.pluginsSettled.peek();
          })()`,
          `view ${v} mounted`,
        );
        await new Promise((r) => setTimeout(r, 250));
        const lc = await evalAsync(
          cdp,
          'return window.__impWorkbench.inspect().viewLifecycle;',
        ) as { active: string | null; warmFrozen: string[]; hibernated: string[]; snapshotBytes: Record<string, number> };
        assert.ok(lc.warmFrozen.length <= 6, `warmFrozen exceeded 6 on ${v}: ${JSON.stringify(lc)}`);
        for (const [k, b] of Object.entries(lc.snapshotBytes)) {
          assert.ok(b < 65536, `snapshot ${k} exceeded 64 KiB: ${b}`);
        }
        steps.push({ requested: v, ...lc });
      }

      // After visiting all 6 views on desktop, all 5 inactive views stay warm-frozen (<= 6 cap, chat pinned).
      const lastLc = steps[steps.length - 1]!;
      assert.ok(lastLc.warmFrozen.length <= 6 && lastLc.warmFrozen.length >= 2, `unexpected warmFrozen: ${JSON.stringify(lastLc)}`);
      assert.ok(lastLc.warmFrozen.includes('chat'), `chat must remain pinned warm-frozen: ${JSON.stringify(lastLc)}`);
      const hibEmpty = await evalAsync(cdp, `
        const out = {};
        for (const id of window.__impWorkbench.inspect().viewLifecycle.hibernated) {
          const el = document.querySelector('[data-wb-view="' + id + '"]');
          out[id] = el ? [...el.querySelectorAll('[data-widget-slot]')].reduce((n, s) => n + s.childNodes.length, 0) : -1;
        }
        return out;
      `) as Record<string, number>;
      for (const [id, cnt] of Object.entries(hibEmpty)) {
        assert.equal(cnt, 0, `hibernated view ${id} retained ${cnt} DOM child nodes`);
      }

      // Observe warm-frozen views (flywheel & models/quota) for 2.5s idle: 0 DOM mutations & 0 background GET polls.
      await new Promise((r) => setTimeout(r, 500));
      await evalAsync(cdp, `
        window.__frozenMut = {};
        window.__frozenObs = [];
        for (const id of window.__impWorkbench.inspect().viewLifecycle.warmFrozen) {
          window.__frozenMut[id] = 0;
          const el = document.querySelector('[data-wb-view="' + id + '"]');
          if (!el) continue;
          const mo = new MutationObserver((recs) => { window.__frozenMut[id] += recs.length; });
          mo.observe(el, { childList: true, subtree: true, attributes: true, characterData: true });
          window.__frozenObs.push(mo);
        }
      `);
      apiGets.length = 0;
      recordGets = true;
      await new Promise((r) => setTimeout(r, 2500));
      recordGets = false;
      const frozenIdleMut = await evalAsync(cdp, `
        for (const mo of window.__frozenObs) mo.disconnect();
        return window.__frozenMut;
      `) as Record<string, number>;
      for (const [id, cnt] of Object.entries(frozenIdleMut)) {
        assert.equal(cnt, 0, `warm-frozen view ${id} emitted ${cnt} idle DOM mutations`);
      }
      assert.deepEqual(apiGets, [], `expected 0 background /api/* GET polls while idle: ${JSON.stringify(apiGets)}`);

      // Measure warm revisits across the two warm-frozen views (quota/models & flywheel) + settings.
      // Drive both programmatic navigateView (reporting raw paneCls + chrome clsSources) and
      // user-initiated rail clicks (standard Web Vitals CLS excluding hadRecentInput).
      const warmTargets = [...lastLc.warmFrozen, 'settings', ...lastLc.warmFrozen];
      const warmRevisits = await evalAsync(cdp, `
        const wb = window.__impWorkbench;
        const out = [];
        let curSources = [];
        let curPaneCls = 0;
        const srcObs = new PerformanceObserver((l) => {
          for (const e of l.getEntries()) {
            if (e.hadRecentInput) continue;
            let inPane = false;
            for (const s of e.sources ?? []) {
              const n = s.node;
              if (n && n.closest && n.closest('#views,[data-wb-view]')) inPane = true;
              const pr = s.previousRect, cr = s.currentRect;
              const rect = pr && cr ? ('(' + Math.round(pr.x) + ',' + Math.round(pr.w || pr.width) + '->' + Math.round(cr.x) + ',' + Math.round(cr.w || cr.width) + ')') : '';
              curSources.push((n ? (n.tagName + '#' + (n.id || '') + '.' + (n.className || '')) : 'null') + ':' + e.value.toFixed(5) + rect);
            }
            if (inPane) curPaneCls += e.value;
          }
        });
        try { srcObs.observe({ type: 'layout-shift', buffered: false }); } catch {}
        await new Promise((r) => setTimeout(r, 80));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        for (const target of ${JSON.stringify(warmTargets)}) {
          window.__loafs.length = 0;
          window.__cls = 0;
          curPaneCls = 0;
          curSources = [];
          const t0 = performance.now();
          wb.navigateView(target);
          const syncMs = performance.now() - t0;
          let oneRafMs = 0;
          await new Promise((r) => requestAnimationFrame(() => {
            oneRafMs = performance.now() - t0;
            requestAnimationFrame(r);
          }));
          const twoRafMs = performance.now() - t0;
          await new Promise((r) => setTimeout(r, 0));
          const hits = window.__loafs.filter((e) => e.start >= t0 - 1);
          out.push({
            target,
            syncMs: Number(syncMs.toFixed(2)),
            oneRafMs: Number(oneRafMs.toFixed(2)),
            twoRafMs: Number(twoRafMs.toFixed(2)),
            loafs: hits.length,
            cls: Number(window.__cls.toFixed(4)),
            paneCls: Number(curPaneCls.toFixed(4)),
            clsSources: [...curSources],
          });
        }
        srcObs.disconnect();
        return out;
      `) as Array<{
        target: string; syncMs: number; twoRafMs: number; loafs: number;
        cls: number; paneCls: number; clsSources: string[];
      }>;

      // User-initiated rail clicks across the same warm-frozen views (Web Vitals CLS = 0).
      const clickRevisits: Array<{ target: string; active: string; cls: number }> = [];
      for (const target of ['settings', ...lastLc.warmFrozen]) {
        const pt = await evalAsync(cdp, `
          const el = document.getElementById('imp-wb-nav-' + ${JSON.stringify(target)})
            || document.getElementById('imp-wb-btn-' + ${JSON.stringify(target)})
            || document.querySelector('[data-widget="workbench.nav"] button[data-slot-id=' + JSON.stringify(${JSON.stringify(target)}) + ']')
            || document.querySelector('button[data-slot-id=' + JSON.stringify(${JSON.stringify(target)}) + ']');
          if (!el) return null;
          const r = el.getBoundingClientRect();
          if (r.width <= 0 || r.height <= 0) return null;
          window.__cls = 0;
          return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
        `) as { x: number; y: number } | null;
        if (!pt) continue;
        await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
        await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
        const res = await evalAsync(cdp, `
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          await new Promise((r) => setTimeout(r, 0));
          return { active: window.__impWorkbench.params.peek().view, cls: Number(window.__cls.toFixed(4)) };
        `) as { active: string; cls: number };
        clickRevisits.push({ target, ...res });
      }

      // Live SSE update while tasks is warm-frozen -> 0 frozen mutations -> visible after returning to tasks.
      await evalAsync(cdp, `window.__impWorkbench.navigateView('tasks', { tab: 'pipeline' });`);
      await waitFor(`document.querySelector('#pane-tasks .tp-item-row[data-task-id]')`, 'tasks mounted');
      await new Promise((r) => setTimeout(r, 300));
      await evalAsync(cdp, `
        window.__impWorkbench.navigateView('chat');
        window.__tasksFrozenMut = 0;
        const el = document.querySelector('[data-wb-view="tasks"]');
        window.__tasksMo = new MutationObserver((r) => { window.__tasksFrozenMut += r.length; });
        window.__tasksMo.observe(el, { childList: true, subtree: true, attributes: true, characterData: true });
      `);
      await postCommit([{
        PutNode: {
          id: 'task:m14-live-sse',
          tags: ['task', 'status:in_progress', 'priority:0'],
          owner: 'human:owner',
          body: { title: 'M14 live SSE task', status: 'in_progress', priority: 0 },
        },
      }]);
      await new Promise((r) => setTimeout(r, 600));
      const tasksFrozen = await evalAsync(cdp, `
        window.__tasksMo.disconnect();
        const lc = window.__impWorkbench.inspect().viewLifecycle;
        return {
          mut: window.__tasksFrozenMut,
          dirty: lc.dirty.includes('tasks'),
          state: document.querySelector('[data-wb-view="tasks"]')?.dataset.viewState ?? '',
        };
      `) as { mut: number; dirty: boolean; state: string };
      assert.equal(tasksFrozen.state, 'warm-frozen');
      assert.equal(tasksFrozen.mut, 0, `warm-frozen tasks mutated ${tasksFrozen.mut} times on live SSE`);
      await evalAsync(cdp, `window.__impWorkbench.navigateView('tasks', { tab: 'pipeline' });`);
      await waitFor(
        `document.querySelector('#pane-tasks')?.textContent?.includes('M14 live SSE task')`,
        'tasks reconciled live SSE task after resume',
      );

      // Return to chat, verify draft, and measure post-GC footprint after tour 1 vs tour 2.
      await evalAsync(cdp, `window.__impWorkbench.navigateView('chat');`);
      await new Promise((r) => setTimeout(r, 250));
      const draftText = await evalAsync(cdp, `return window.__impWorkbench.drafts.get('m14:chat-draft')?.text ?? '';`) as string;
      assert.equal(draftText, 'unsent live chat draft');
      const tour1 = await readPerfFootprint(cdp);

      for (const v of ['agents', 'flywheel', 'models', 'settings', 'tasks', 'chat']) {
        await evalAsync(cdp, `window.__impWorkbench.navigateView(${JSON.stringify(v)});`);
        await new Promise((r) => setTimeout(r, 150));
      }
      await new Promise((r) => setTimeout(r, 250));
      const tour2 = await readPerfFootprint(cdp);
      console.log('[M14_LIVE_RECEIPT]', JSON.stringify({
        steps: steps.map((s) => ({ req: s.requested, active: s.active, warm: s.warmFrozen, hib: s.hibernated, snapBytes: s.snapshotBytes })),
        frozenIdleMut,
        idleApiGets: apiGets.length,
        tasksFrozen,
        warmRevisits,
        clickRevisits,
        baseline,
        tour1,
        tour2,
        repeatDomGrowthPct: Number((((tour2.domElements - tour1.domElements) / Math.max(1, tour1.domElements)) * 100).toFixed(2)),
        repeatListenerGrowthPct: Number((((tour2.listeners - tour1.listeners) / Math.max(1, tour1.listeners)) * 100).toFixed(2)),
      }));
      // 6 warm-frozen views retained on desktop (up from 2 in M1.4); 0% leak across repeat tour.
      assert.ok(tour2.domElements <= 3000, `expected <= 3000 live DOM elements across 6 warm views, got ${tour2.domElements}`);
      assert.ok(tour2.nodes <= Math.ceil(tour1.nodes * 1.25), `live Nodes grew >25% across repeat tour: ${tour1.nodes} -> ${tour2.nodes}`);
      assert.ok(tour2.listeners <= Math.ceil(tour1.listeners * 1.25), `live listeners grew >25% across repeat tour: ${tour1.listeners} -> ${tour2.listeners}`);
      for (const w of warmRevisits) {
        assert.equal(w.loafs, 0, `expected 0 LoAF on warm revisit to ${w.target}: ${JSON.stringify(w)}`);
        assert.equal(w.paneCls, 0, `expected pane CLS=0 on warm revisit to ${w.target}: ${JSON.stringify(w)}`);
        // Programmatic navigateView lacks hadRecentInput; topbar.ts toggles the 38px right-anchored
        // [data-action="view-toml"] button on settings entry/exit (~0.00008); user-click CLS is 0.
        assert.ok(w.cls <= 0.001, `expected programmatic CLS <= 0.001 on warm revisit to ${w.target}: ${JSON.stringify(w)}`);
      }
      assert.ok(clickRevisits.length >= 2, `expected >= 2 clickable warm rail buttons, got ${JSON.stringify(clickRevisits)}`);
      for (const c of clickRevisits) {
        assert.equal(c.active, c.target, `rail click did not activate ${c.target}: ${JSON.stringify(c)}`);
        assert.equal(c.cls, 0, `expected user-click CLS=0 on warm revisit to ${c.target}: ${JSON.stringify(c)}`);
      }
    } finally {
      try { await chr?.stop(); } finally { await stopChromeAndCleanProfile(srv, srvTmp); }
    }
  });
});
