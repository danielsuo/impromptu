// Headless Chrome CDP tests for Tasks M2.1 + 7-slot nav geometry, badge contrast & Back unwinding.
import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http';
import { dirname, extname, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const TASKS_UI = resolve(HERE, '..');
const REPO_ROOT = resolve(TASKS_UI, '..', '..', '..');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const SHOTS_DIR = process.env['IMP_SHOTS_DIR'] || '';

const MIME: Readonly<Record<string, string>> = Object.freeze({
  '.html': 'text/html; charset=utf-8',
  '.js': 'application/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
});

function findChromeBin(): string | null {
  const candidates = [
    process.env['IMP_CHROME_BIN'],
    process.env['CHROME_BIN'],
    '/usr/bin/google-chrome',
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
  ].filter((v): v is string => Boolean(v && v.length > 0));
  for (const c of candidates) {
    if (existsSync(c)) return c;
  }
  return null;
}

const CHROME = findChromeBin();

function resolveAssetPath(urlPath: string): string | null {
  const clean = urlPath.split('?')[0] ?? '/';
  if (clean === '/theme/theme.css') return resolve(REPO_ROOT, 'ui/dist/theme.css');
  if (clean.startsWith('/core/transports/')) {
    return resolve(REPO_ROOT, 'ui/core/transports/dist', `${clean.slice('/core/transports/'.length).replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/core/webmcp/')) {
    return resolve(REPO_ROOT, 'ui/core/webmcp/dist', `${clean.slice('/core/webmcp/'.length).replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/core/')) return resolve(REPO_ROOT, 'ui/core/dist', `${clean.slice('/core/'.length).replace(/\.js$/, '')}.js`);
  if (clean.startsWith('/components/')) {
    const rest = clean.slice('/components/'.length);
    if (rest.endsWith('.css')) return resolve(REPO_ROOT, 'ui/components', rest);
    return resolve(REPO_ROOT, 'ui/components/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/theme/')) {
    const rest = clean.slice('/theme/'.length);
    if (rest.endsWith('.css')) return resolve(REPO_ROOT, 'ui/theme', rest);
    return resolve(REPO_ROOT, 'ui/theme/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/workbench/')) {
    const rest = clean.slice('/workbench/'.length);
    if (rest.endsWith('.css')) return resolve(REPO_ROOT, 'plugins/workbench/ui', rest);
    return resolve(REPO_ROOT, 'plugins/workbench/ui/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/tasks/')) {
    const rest = clean.slice('/tasks/'.length);
    if (rest.endsWith('.css')) return resolve(REPO_ROOT, 'plugins/tasks/ui', rest);
    return resolve(REPO_ROOT, 'plugins/tasks/ui/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  return null;
}

const HARNESS_HTML = `<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover" />
  <title>Tasks M2.1 CDP</title>
  <script type="importmap">
  {
    "imports": {
      "@imp/core/": "/core/",
      "@imp/components/": "/components/",
      "@imp/theme": "/theme/index.js",
      "@imp/theme/": "/theme/"
    }
  }
  </script>
  <link rel="stylesheet" href="/theme/theme.css" />
  <link rel="stylesheet" href="/theme/themes/default.css" />
  <link rel="stylesheet" href="/theme/themes/terminal-one-dark.css" />
  <link rel="stylesheet" href="/workbench/shell.css" />
  <link rel="stylesheet" href="/workbench/topbar.css" />
  <link rel="stylesheet" href="/workbench/bottombar.css" />
  <link rel="stylesheet" href="/workbench/omnibox.css" />
  <link rel="stylesheet" href="/workbench/settings.css" />
  <link rel="stylesheet" href="/workbench/feedback.css" />
  <link rel="stylesheet" href="/components/shell.css" />
  <link rel="stylesheet" href="/components/pane.css" />
  <link rel="stylesheet" href="/components/split.css" />
  <link rel="stylesheet" href="/components/tabs.css" />
  <link rel="stylesheet" href="/components/button.css" />
  <link rel="stylesheet" href="/components/badge.css" />
  <link rel="stylesheet" href="/components/icon.css" />
  <link rel="stylesheet" href="/components/select.css" />
  <link rel="stylesheet" href="/components/tooltip.css" />
  <link rel="stylesheet" href="/components/nav_stack.css" />
  <link rel="stylesheet" href="/components/stack.css" />
  <link rel="stylesheet" href="/components/state_card.css" />
  <link rel="stylesheet" href="/components/scroll.css" />
  <link rel="stylesheet" href="/components/list.css" />
  <link rel="stylesheet" href="/components/toolbar.css" />
  <link rel="stylesheet" href="/components/drawer.css" />
  <link rel="stylesheet" href="/components/modal.css" />
  <link rel="stylesheet" href="/components/toast.css" />
  <link rel="stylesheet" href="/tasks/tasks.css" />
  <style>
    html, body { margin: 0; padding: 0; height: 100%; overflow: hidden; }
    #app { height: 100%; }
  </style>
</head>
<body>
  <div id="app"></div>
  <script type="module">
    import * as clientMod from '/core/client.js';
    import * as reactiveMod from '/core/reactive.js';
    import * as themeMod from '/theme/theme.js';
    import * as wb from '/workbench/shell.js';
    import * as tasksPlugin from '/tasks/index.js';

    themeMod.bootstrapTheme();

    const root = document.getElementById('app');
    const client = clientMod.createImpClient({ baseUrl: location.origin, mode: 'cookie' });
    const tasksSummaryPath = ['', 'api', 'tasks', 'summary'].join('/');

    const agentsCount = reactiveMod.signal(125);
    const agentsIndicator = reactiveMod.computed(() => ({
      tone: 'accent',
      count: agentsCount.value,
      tooltip: 'Agents',
      ariaLabel: 'Agents',
    }));
    const agentsContrib = {
      plugin: 'swarm',
      chrome: [{
        id: 'swarm.agents_pet',
        plugin: 'swarm',
        region: 'bottom-nav',
        order: 40,
        icon: 'bot',
        ariaLabel: 'Agents',
        action: { kind: 'view', viewId: 'agents' },
        indicator: agentsIndicator,
      }],
    };

    const quotaIndicator = reactiveMod.signal({
      tone: 'ok',
      tooltip: 'Quota',
      ariaLabel: 'Quota',
    });
    const quotaContrib = {
      plugin: 'models',
      chrome: [{
        id: 'models.quota_pill',
        plugin: 'models',
        region: 'bottom-nav',
        order: 50,
        icon: 'gauge',
        ariaLabel: 'Quota',
        action: { kind: 'view', viewId: 'quota' },
        indicator: quotaIndicator,
      }],
    };

    const flywheelCount = reactiveMod.signal(110);
    const flywheelIndicator = reactiveMod.computed(() => ({
      tone: 'accent',
      count: flywheelCount.value,
      tooltip: 'Flywheel',
      ariaLabel: 'Flywheel',
    }));
    let removeFlywheel = null;

    const mounted = wb.mountWorkbench(root, {
      client,
      connectEvents: false,
      loadPlugins: false,
      initialPlugins: [agentsContrib, quotaContrib],
    });

    const tasksHandle = tasksPlugin.createTasksNavPlugin(mounted, { pollOnSeq: false });

    const setChatBadge = (count) => {
      const viewsEl = document.getElementById('views');
      viewsEl?.dispatchEvent(new CustomEvent(wb.WORKBENCH_VIEW_UNREAD_EVENT, {
        bubbles: true,
        detail: { view: 'chat', count },
      }));
    };
    setChatBadge(140);

    window.__tasksM21 = {
      mounted,
      tasksHandle,
      agentsCount,
      flywheelCount,
      setChatBadge,
      themeMod,
      setSevenSlots: async (enable) => {
        if (enable && !removeFlywheel) {
          removeFlywheel = mounted.registerPlugin({
            plugin: 'flywheel',
            chrome: [{
              id: 'flywheel',
              plugin: 'flywheel',
              region: 'bottom-nav',
              order: 45,
              icon: 'sparkles',
              ariaLabel: 'Flywheel',
              action: { kind: 'view', viewId: 'chat' },
              indicator: flywheelIndicator,
            }],
          });
        } else if (!enable && removeFlywheel) {
          removeFlywheel();
          removeFlywheel = null;
        }
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      },
      setBadgeCounts: async (c) => {
        setChatBadge(c.chat);
        agentsCount.value = c.agents;
        if (typeof c.flywheel === 'number') flywheelCount.value = c.flywheel;
        const preset = c.preset || 'needs_decision';
        const tone = c.tone || (preset === 'in_progress' ? 'accent' : 'warn');
        const blocked = typeof c.blocked === 'number' ? c.blocked : 0;
        tasksHandle.watcher.setSummary(tasksPlugin.parseTasksSummaryPayload({
          count: c.tasks,
          hidden: c.tasks === 0,
          preset,
          tone,
          cap: 99,
          in_progress_count: preset === 'in_progress' ? c.tasks : 0,
          blocked_count: blocked,
          waiting_on_you: preset === 'needs_decision' ? c.tasks : 0,
          active: preset === 'in_progress' ? c.tasks : 0,
          total: c.tasks + blocked,
        }));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      },
      refreshSummary: () => tasksHandle.watcher.refresh(true),
      tasksSummaryPath,
      registerDetailForScrollTest: () => {
        const syncSig = reactiveMod.signal({ state: 'live', lastSeq: 1, pendingOps: 0, storeId: 'default', lastError: null });
        const roErrs = [];
        window.addEventListener('error', (e) => {
          if (String(e.message || '').includes('ResizeObserver')) roErrs.push(String(e.message));
        });
        let detailHandle = null;
        mounted.registerWidget('tasks.detail', (host, wctx) => {
          const subs = new Set();
          let cur = { ...wctx.params.peek() };
          const stop = reactiveMod.effect(() => {
            cur = { ...wctx.params.value };
            for (const fn of [...subs]) fn(cur);
          });
          const ctx = {
            paneId: 'slot:tasks.detail',
            params: { get value() { return cur; }, peek: () => cur, subscribe: (fn) => { subs.add(fn); return () => subs.delete(fn); } },
            state: { sync: syncSig },
            theme: reactiveMod.signal({ id: 'terminal-one-dark', scheme: 'dark', contrast: 'normal', density: 1, textScale: 1, motionScale: 1, reducedMotion: false, forcedColors: false }),
            owner: { id: 'tasks.detail', onError: () => {} },
            signal: wctx.signal,
            registerCommand: () => {},
            dispatch: async () => ({ ok: true, value: undefined }),
          };
          detailHandle = tasksPlugin.mountTasksDetail(host, ctx, {
            client,
            navigate: (next) => wctx.setParams(next),
          });
          return () => { stop(); detailHandle?.dispose(); detailHandle = null; };
        });
        window.__tasksScrollTest = {
          roErrs,
          bumpSeq: (n) => { syncSig.value = { state: 'live', lastSeq: n, pendingOps: 0, storeId: 'default', lastError: null }; },
          refresh: () => detailHandle?.refresh(),
        };
      },
    };
    window.__tasksM21Ready = true;
  </script>
</body>
</html>`;

interface CdpSession {
  send<T = Record<string, unknown>>(method: string, params?: Record<string, unknown>): Promise<T>;
  close(): void;
}

async function openCdp(
  wsUrl: string,
  pageErrors: string[],
  consoleErrors: string[],
): Promise<CdpSession> {
  const ws = new WebSocket(wsUrl);
  await new Promise<void>((res, rej) => {
    ws.addEventListener('open', () => res(), { once: true });
    ws.addEventListener('error', (e) => rej(new Error(`CDP WS error: ${String(e)}`)), { once: true });
  });
  let seq = 0;
  const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
  ws.addEventListener('message', (ev) => {
    const msg = JSON.parse(String(ev.data)) as {
      id?: number;
      method?: string;
      params?: Record<string, unknown>;
      result?: Record<string, unknown>;
      error?: { message?: string };
    };
    if (typeof msg.id === 'number') {
      const p = pending.get(msg.id);
      if (!p) return;
      pending.delete(msg.id);
      if (msg.error) p.rej(new Error(msg.error.message ?? 'CDP error'));
      else p.res(msg.result ?? {});
      return;
    }
    if (msg.method === 'Runtime.exceptionThrown') {
      const det = msg.params?.['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
      pageErrors.push(det?.exception?.description ?? det?.text ?? 'exceptionThrown');
    } else if (msg.method === 'Runtime.consoleAPICalled' && msg.params?.['type'] === 'error') {
      const args = (msg.params['args'] as Array<{ value?: unknown; description?: string }> | undefined) ?? [];
      consoleErrors.push(args.map((a) => a.description ?? String(a.value ?? '')).join(' '));
    }
  });
  ws.addEventListener('close', () => {
    for (const p of pending.values()) p.rej(new Error('CDP closed'));
    pending.clear();
  });
  return {
    send<T = Record<string, unknown>>(method: string, params: Record<string, unknown> = {}): Promise<T> {
      const id = ++seq;
      return new Promise((res, rej) => {
        pending.set(id, { res: res as (v: Record<string, unknown>) => void, rej });
        ws.send(JSON.stringify({ id, method, params }));
      });
    },
    close() { ws.close(); },
  };
}

async function evalJs<T>(cdp: CdpSession, expr: string): Promise<T> {
  const r = await cdp.send<{ result: { value?: T }; exceptionDetails?: { text?: string; exception?: { description?: string } } }>(
    'Runtime.evaluate',
    { expression: expr, returnByValue: true, awaitPromise: true },
  );
  if (r.exceptionDetails) {
    throw new Error(r.exceptionDetails.exception?.description ?? r.exceptionDetails.text ?? 'CDP eval error');
  }
  return r.result.value as T;
}

describe('Tasks M2.1 CDP 4-viewport (6 & 7 slots) & badge geometry', { skip: !CHROME && !REQUIRE_CDP ? 'Chrome missing' : false }, () => {
  let server: ReturnType<typeof createServer> | null = null;
  let chrome: ChildProcess | null = null;
  let cdp: CdpSession | null = null;
  let userDataDir = '';
  let origin = '';
  let summaryStatus = 404;
  let summaryBody: Record<string, unknown> = {};
  let detailVersion = 1;
  const detailTs = Date.now() - 120_000;
  const pageErrors: string[] = [];
  const consoleErrors: string[] = [];

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required for IMP_REQUIRE_CDP=1');
    server = createServer((req: IncomingMessage, res: ServerResponse) => {
      const path = (req.url ?? '/').split('?')[0] ?? '/';
      if (path === '/') {
        res.writeHead(200, { 'content-type': MIME['.html'] });
        res.end(HARNESS_HTML);
        return;
      }
      if (path === '/api/tasks/summary') {
        res.writeHead(summaryStatus, { 'content-type': MIME['.json'], 'cache-control': 'no-store' });
        res.end(summaryStatus === 200 ? JSON.stringify(summaryBody) : JSON.stringify({ error: 'not found' }));
        return;
      }
      if (path.startsWith('/api/tasks/t-tall-')) {
        const id = path.slice('/api/tasks/'.length);
        const now = detailTs;
        res.writeHead(200, { 'content-type': MIME['.json'], 'cache-control': 'no-store' });
        res.end(JSON.stringify({
          ok: true,
          store_id: 'default',
          task: {
            id,
            title: `Tall task ${id} with_a_very_long_unbroken_identifier_path_segment_for_wrapping_check`,
            description: Array.from({ length: 18 }, (_, i) => `Paragraph ${i + 1}: Detailed scroll-containment verification copy covering header, metadata, steps, relationships, origins, and footer actions.`).join(' '),
            status: 'approved',
            priority: 0,
            channel: 'main',
            active_form: `Active v${detailVersion}`,
            steps: Array.from({ length: 10 }, (_, i) => `[x] Step ${i + 1}: verify vertical scroll stability`),
            tags: ['bug', 'mobile', 'tasks', 'ui'],
            version: detailVersion,
            updated_at: now,
          },
          ancestors: [{ id: 't-parent', title: 'Parent task', status: 'in_progress' }],
          children: [{ id: 't-child', title: 'Child task', status: 'todo' }],
          origins: [{ handle: 'msg-1', exists: true, deleted: false, title: 'Origin report', text: 'Scroll on task detail page is broken' }],
          prerequisites: [{ id: 't-pre', exists: true, deleted: false, title: 'Prereq task', status: 'done', state: 'resolved' }],
          readiness: { ready: true, unblocks_count: 1 },
          timeline: [{ kind: 'task.created', actor: 'agent:lead', ts: now }],
        }));
        return;
      }
      if (path === '/api/settings') {
        res.writeHead(200, { 'content-type': MIME['.json'] });
        res.end(JSON.stringify({
          file: { baseHash: 'h0', writable: true, path: '/tmp/config.toml' },
          pendingRestartKeys: [],
          allowRestart: false,
          sections: [],
          unmodeledSections: [],
        }));
        return;
      }
      if (path === '/api/mvp/plugins') {
        res.writeHead(200, { 'content-type': MIME['.json'] });
        res.end(JSON.stringify({ enabled: [], disabled: [] }));
        return;
      }
      if (path === '/api/version') {
        res.writeHead(200, { 'content-type': MIME['.json'] });
        res.end(JSON.stringify({ build_id: 'cdp-test' }));
        return;
      }
      if (path.startsWith('/api/')) {
        res.writeHead(200, { 'content-type': MIME['.json'] });
        res.end(JSON.stringify({ ok: true, items: [], channels: [], posts: [] }));
        return;
      }
      const fsPath = resolveAssetPath(path);
      if (!fsPath || !existsSync(fsPath)) {
        res.writeHead(404);
        res.end('not found');
        return;
      }
      const ext = extname(fsPath);
      res.writeHead(200, { 'content-type': MIME[ext] ?? 'application/octet-stream' });
      res.end(readFileSync(fsPath));
    });
    await new Promise<void>((res) => server!.listen(0, '127.0.0.1', () => res()));
    const addr = server.address();
    assert.ok(addr && typeof addr === 'object');
    origin = `http://127.0.0.1:${addr.port}`;

    const tmpRoot = process.env['SWARM_TMP_ROOT'] || '/tmp';
    userDataDir = resolve(tmpRoot, `tasks-m21-cdp-${process.pid}-${Date.now()}`);
    mkdirSync(userDataDir, { recursive: true });

    chrome = spawn(CHROME, [
      '--headless=new',
      '--no-sandbox',
      '--disable-gpu',
      '--disable-dev-shm-usage',
      '--remote-debugging-port=0',
      `--user-data-dir=${userDataDir}`,
      'about:blank',
    ], { stdio: ['ignore', 'pipe', 'pipe'] });

    const debugPort = await new Promise<number>((res, rej) => {
      const timer = setTimeout(() => rej(new Error('Chrome DevTools timeout')), 15_000);
      let buf = '';
      chrome!.stderr?.on('data', (chunk: Buffer) => {
        buf += chunk.toString('utf8');
        const m = buf.match(/DevTools listening on ws:\/\/127\.0\.0\.1:(\d+)\//);
        if (m) {
          clearTimeout(timer);
          res(Number(m[1]));
        }
      });
    });

    const pagesRes = await fetch(`http://127.0.0.1:${debugPort}/json/list`);
    const pages = (await pagesRes.json()) as Array<{ type: string; webSocketDebuggerUrl: string }>;
    const page = pages.find((p) => p.type === 'page') ?? pages[0];
    assert.ok(page);
    cdp = await openCdp(page.webSocketDebuggerUrl, pageErrors, consoleErrors);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('Page.navigate', { url: origin });
    for (let i = 0; i < 60; i += 1) {
      if (await evalJs<boolean>(cdp, 'Boolean(window.__tasksM21Ready)')) break;
      await new Promise((r) => setTimeout(r, 50));
    }
    assert.equal(
      await evalJs<boolean>(cdp, 'Boolean(window.__tasksM21Ready)'),
      true,
      `harness failed to boot (pageErrors=${JSON.stringify(pageErrors)}, consoleErrors=${JSON.stringify(consoleErrors)})`,
    );
  });

  after(async () => {
    cdp?.close();
    if (chrome && chrome.exitCode === null) {
      const exited = new Promise<void>((res) => chrome!.once('exit', () => res()));
      chrome.kill('SIGKILL');
      await Promise.race([exited, new Promise<void>((res) => setTimeout(res, 2_000))]);
    }
    server?.close();
    if (userDataDir) rmSync(userDataDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
  });

  it('1. verifies 6-slot & 7-slot nav geometry across 4 viewports at 99+ and 0', async () => {
    assert.ok(cdp);
    const viewports = [
      { w: 375, h: 812, mobile: true, expectMode: 'bottom' },
      { w: 443, h: 862, mobile: true, expectMode: 'bottom' },
      { w: 768, h: 1024, mobile: false, expectMode: 'rail' },
      { w: 1440, h: 900, mobile: false, expectMode: 'rail' },
    ] as const;

    for (const sevenSlots of [false, true] as const) {
      await evalJs(cdp, `window.__tasksM21.setSevenSlots(${JSON.stringify(sevenSlots)})`);
      const expectedSlots = sevenSlots
        ? ['back', 'chat', 'tasks', 'swarm.agents_pet', 'flywheel', 'models.quota_pill', 'settings']
        : ['back', 'chat', 'tasks', 'swarm.agents_pet', 'models.quota_pill', 'settings'];
      const badgeCheckIds = sevenSlots
        ? ['chat', 'tasks', 'swarm.agents_pet', 'flywheel']
        : ['chat', 'tasks', 'swarm.agents_pet'];

      for (const vp of viewports) {
        await cdp.send('Emulation.setDeviceMetricsOverride', {
          width: vp.w,
          height: vp.h,
          deviceScaleFactor: 1,
          mobile: vp.mobile,
        });
        for (const counts of [
          { chat: 140, tasks: 120, blocked: 108, preset: 'in_progress', agents: 105, flywheel: 110, expectBadge: '99+', expectBlocked: '99+', label: '99+' },
          { chat: 0, tasks: 0, blocked: 4, preset: 'in_progress', agents: 0, flywheel: 0, expectBadge: '', expectBlocked: '4', label: 'blocked-only' },
          { chat: 0, tasks: 0, blocked: 0, preset: 'in_progress', agents: 0, flywheel: 0, expectBadge: '', expectBlocked: '', label: '0' },
        ]) {
          await evalJs(cdp, `window.__tasksM21.setBadgeCounts(${JSON.stringify({
            chat: counts.chat,
            tasks: counts.tasks,
            blocked: counts.blocked,
            preset: counts.preset,
            agents: counts.agents,
            flywheel: counts.flywheel,
          })})`);
          const audit = await evalJs<{
            mode: string;
            slotIds: string[];
            overflowX: number;
            minTapW: number;
            minTapH: number;
            tasksAria: string;
            dualGapPx: number | null;
            blocked: { text: string; hidden: boolean; tone: string; corner: string; clipped: boolean; railClipped: boolean; overlapsSibling: boolean; tabular: boolean };
            badges: Array<{ id: string; text: string; hidden: boolean; clipped: boolean; railClipped: boolean; overlapsSibling: boolean }>;
          }>(cdp, `(() => {
            const nav = document.querySelector('[data-widget="workbench.nav"]');
            const bb = document.querySelector('.imp-wb-bottombar');
            const navRect = nav.getBoundingClientRect();
            const btns = [...nav.querySelectorAll('button[data-slot-id]')];
            const rects = btns.map((b) => ({ id: b.dataset.slotId || '', r: b.getBoundingClientRect() }));
            const checkIds = ${JSON.stringify(badgeCheckIds)};
            const inspectBadge = (id, btn, badge) => {
              const br = badge?.getBoundingClientRect();
              const btnR = btn?.getBoundingClientRect();
              const clipped = Boolean(badge && !badge.hidden && btnR && br && (
                br.left < 0 || br.right > window.innerWidth + 1 || br.top < 0 || br.bottom > window.innerHeight + 1
              ));
              const railClipped = Boolean(
                bb?.dataset?.navMode === 'rail' && badge && !badge.hidden && br
                && (br.left < navRect.left - 0.5 || br.right > navRect.right + 0.5),
              );
              const overlapsSibling = Boolean(badge && !badge.hidden && br && rects.some((other) => {
                if (other.id === id) return false;
                const ir = other.r;
                return br.left < ir.right - 2 && br.right > ir.left + 2 && br.top < ir.bottom - 2 && br.bottom > ir.top + 2;
              }));
              return {
                id,
                text: (badge?.textContent || '').trim(),
                hidden: Boolean(!badge || badge.hidden),
                clipped,
                railClipped,
                overlapsSibling,
              };
            };
            const badges = checkIds.map((id) => {
              const btn = nav.querySelector('button[data-slot-id="' + id + '"]');
              return inspectBadge(id, btn, btn?.querySelector('imp-badge[data-part="count"], imp-badge'));
            });
            const tasksBtn = nav.querySelector('button[data-slot-id="tasks"]');
            const tasksPri = tasksBtn?.querySelector('imp-badge[data-part="count"]');
            const tasksSec = tasksBtn?.querySelector('imp-badge[data-part="secondary-count"]');
            const secInfo = inspectBadge('tasks', tasksBtn, tasksSec);
            const dualGapPx = tasksPri && tasksSec && !tasksPri.hidden && !tasksSec.hidden
              ? tasksSec.getBoundingClientRect().top - tasksPri.getBoundingClientRect().bottom
              : null;
            return {
              mode: bb?.dataset?.navMode || '',
              slotIds: btns.map((b) => b.dataset.slotId || ''),
              overflowX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
              minTapW: Math.min(...rects.map((x) => x.r.width)),
              minTapH: Math.min(...rects.map((x) => x.r.height)),
              tasksAria: tasksBtn?.getAttribute('aria-label') || '',
              dualGapPx,
              blocked: {
                ...secInfo,
                tone: tasksSec?.dataset?.tone || '',
                corner: tasksSec?.dataset?.corner || '',
                tabular: Boolean(tasksSec && getComputedStyle(tasksSec).fontVariantNumeric.includes('tabular-nums')),
              },
              badges,
            };
          })()`);

          const tag = `${sevenSlots ? '7-slot' : '6-slot'} ${vp.w}x${vp.h} (${counts.label})`;
          assert.equal(audit.mode, vp.expectMode, `${tag} mode`);
          assert.deepEqual(audit.slotIds, expectedSlots, `${tag} nav slot order`);
          assert.ok(audit.overflowX <= 0, `${tag} overflowX=${audit.overflowX}`);
          const expectedMinTap = vp.w < 1024 ? 44 : 34;
          assert.ok(
            audit.minTapW >= expectedMinTap && audit.minTapH >= expectedMinTap,
            `${tag} min tap ${audit.minTapW}x${audit.minTapH} >= ${expectedMinTap}`,
          );
          for (const b of audit.badges) {
            if (counts.expectBadge) {
              assert.equal(b.hidden, false, `${tag} ${b.id} badge visible`);
              assert.equal(b.text, counts.expectBadge, `${tag} ${b.id} badge text`);
            } else {
              assert.equal(b.hidden, true, `${tag} ${b.id} badge hidden at 0`);
            }
            assert.equal(b.clipped, false, `${tag} ${b.id} badge clipped`);
            assert.equal(b.railClipped, false, `${tag} ${b.id} badge clipped by vertical rail overflow-x`);
            assert.equal(b.overlapsSibling, false, `${tag} ${b.id} badge overlaps sibling`);
          }
          assert.equal(audit.blocked.corner, 'bottom-end', `${tag} blocked badge corner`);
          assert.equal(audit.blocked.tone, 'danger', `${tag} blocked badge tone`);
          if (counts.expectBlocked) {
            assert.equal(audit.blocked.hidden, false, `${tag} blocked badge visible`);
            assert.equal(audit.blocked.text, counts.expectBlocked, `${tag} blocked badge text`);
            assert.equal(audit.blocked.tabular, true, `${tag} blocked badge tabular-nums`);
            assert.equal(audit.blocked.clipped, false, `${tag} blocked badge clipped`);
            assert.equal(audit.blocked.railClipped, false, `${tag} blocked badge clipped by vertical rail`);
            assert.equal(audit.blocked.overlapsSibling, false, `${tag} blocked badge overlaps sibling`);
          } else {
            assert.equal(audit.blocked.hidden, true, `${tag} blocked badge hidden at 0`);
          }
          if (counts.expectBadge && counts.expectBlocked) {
            assert.ok(audit.dualGapPx !== null && audit.dualGapPx >= 1, `${tag} dual badges must not overlap (gap=${audit.dualGapPx})`);
            assert.equal(audit.tasksAria, 'Tasks · 120 in progress, 108 tasks blocked');
            if (SHOTS_DIR && sevenSlots && (vp.w === 375 || vp.w === 443 || vp.w === 1440)) {
              mkdirSync(SHOTS_DIR, { recursive: true });
              const { data } = await cdp.send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
              writeFileSync(resolve(SHOTS_DIR, `tasks_dual_99_${vp.w}x${vp.h}.png`), Buffer.from(data, 'base64'));
            }
          } else if (counts.expectBlocked) {
            assert.equal(audit.tasksAria, 'Tasks · 4 tasks blocked');
            if (SHOTS_DIR && sevenSlots && vp.w === 443) {
              mkdirSync(SHOTS_DIR, { recursive: true });
              const { data } = await cdp.send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
              writeFileSync(resolve(SHOTS_DIR, `tasks_blocked_solo_${vp.w}x${vp.h}.png`), Buffer.from(data, 'base64'));
            }
          } else {
            assert.equal(audit.tasksAria, 'Tasks');
          }
        }
      }
    }
    await evalJs(cdp, `window.__tasksM21.setSevenSlots(false)`);
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  });

  it('2. verifies WCAG AA contrast on solid warn badge in light & dark themes, cap, live 0->1->0 flip, and Back unwinding', async () => {
    assert.ok(cdp);
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await evalJs(cdp, `window.__tasksM21.setBadgeCounts({ chat: 0, tasks: 1, agents: 0 })`);

    for (const pair of [
      { theme: 'default', colorScheme: 'light' },
      { theme: 'terminal-one-dark', colorScheme: 'dark' },
    ] as const) {
      await evalJs(cdp, `window.__tasksM21.themeMod.setUserPrefs(${JSON.stringify(pair)})`);
      await evalJs(cdp, `new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
      const contrast = await evalJs<{ ratio: number; borderStyle: string; tone: string }>(cdp, `(() => {
        const badge = document.querySelector('[data-slot-id="tasks"] imp-badge');
        const cs = getComputedStyle(badge);
        const parseRgba = (s) => {
          const cv = document.createElement('canvas');
          cv.width = 1; cv.height = 1;
          const ctx = cv.getContext('2d');
          ctx.clearRect(0, 0, 1, 1);
          ctx.fillStyle = s;
          ctx.fillRect(0, 0, 1, 1);
          return ctx.getImageData(0, 0, 1, 1).data;
        };
        const lum = (rgba) => {
          const ch = [rgba[0], rgba[1], rgba[2]].map((v) => {
            const s = v / 255;
            return s <= 0.04045 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
          });
          return 0.2126 * ch[0] + 0.7152 * ch[1] + 0.0722 * ch[2];
        };
        const l1 = lum(parseRgba(cs.backgroundColor));
        const l2 = lum(parseRgba(cs.color));
        const ratio = (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
        return { ratio, borderStyle: cs.borderTopStyle, tone: badge.dataset.tone || '' };
      })()`);
      assert.equal(contrast.tone, 'warn', `${pair.theme}/${pair.colorScheme} tone is warn`);
      assert.equal(contrast.borderStyle, 'solid', `${pair.theme}/${pair.colorScheme} solid warn badge uses solid cutout ring, not dashed`);
      assert.ok(contrast.ratio >= 4.5, `${pair.theme}/${pair.colorScheme} solid warn badge WCAG AA contrast ${contrast.ratio.toFixed(2)} >= 4.5`);
    }

    // Default dual badges (solid accent in_progress + solid danger blocked): WCAG AA across light, dark, and high-contrast.
    await evalJs(cdp, `window.__tasksM21.setBadgeCounts({ chat: 0, tasks: 5, blocked: 2, preset: 'in_progress', agents: 0 })`);
    for (const pair of [
      { theme: 'default', scheme: 'light', contrast: 'normal' },
      { theme: 'terminal-one-dark', scheme: 'dark', contrast: 'normal' },
      { theme: 'default', scheme: 'light', contrast: 'more' },
      { theme: 'terminal-one-dark', scheme: 'dark', contrast: 'more' },
    ] as const) {
      await evalJs(cdp, `window.__tasksM21.themeMod.setTheme(${JSON.stringify(pair)}, { persist: false })`);
      await evalJs(cdp, `new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
      const dual = await evalJs<{ priRatio: number; priTone: string; secRatio: number; secTone: string; gapPx: number; scheme: string; theme: string }>(cdp, `(() => {
        const parseRgba = (s) => {
          const cv = document.createElement('canvas');
          cv.width = 1; cv.height = 1;
          const ctx = cv.getContext('2d');
          ctx.fillStyle = s;
          ctx.fillRect(0, 0, 1, 1);
          return ctx.getImageData(0, 0, 1, 1).data;
        };
        const lum = (rgba) => {
          const ch = [rgba[0], rgba[1], rgba[2]].map((v) => {
            const s = v / 255;
            return s <= 0.04045 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
          });
          return 0.2126 * ch[0] + 0.7152 * ch[1] + 0.0722 * ch[2];
        };
        const ratioOf = (el) => {
          const cs = getComputedStyle(el);
          const l1 = lum(parseRgba(cs.backgroundColor));
          const l2 = lum(parseRgba(cs.color));
          return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
        };
        const pri = document.querySelector('[data-slot-id="tasks"] imp-badge[data-part="count"]');
        const sec = document.querySelector('[data-slot-id="tasks"] imp-badge[data-part="secondary-count"]');
        return {
          priRatio: ratioOf(pri),
          priTone: pri.dataset.tone || '',
          secRatio: ratioOf(sec),
          secTone: sec.dataset.tone || '',
          gapPx: sec.getBoundingClientRect().top - pri.getBoundingClientRect().bottom,
          scheme: document.documentElement.dataset.scheme || '',
          theme: document.documentElement.dataset.theme || '',
        };
      })()`);
      const lbl = `${pair.theme}/${pair.scheme}/${pair.contrast}`;
      assert.equal(dual.theme, pair.theme, `${lbl} active data-theme`);
      assert.equal(dual.scheme, pair.scheme, `${lbl} active data-scheme`);
      assert.equal(dual.priTone, 'accent', `${lbl} primary tone is accent`);
      assert.equal(dual.secTone, 'danger', `${lbl} secondary tone is danger`);
      assert.ok(dual.priRatio >= 4.5, `${lbl} accent badge contrast ${dual.priRatio.toFixed(2)} >= 4.5`);
      assert.ok(dual.secRatio >= 4.5, `${lbl} danger badge contrast ${dual.secRatio.toFixed(2)} >= 4.5`);
      assert.ok(dual.gapPx >= 1, `${lbl} dual badge gap ${dual.gapPx} >= 1`);
      if (SHOTS_DIR && (pair.contrast === 'normal' || pair.scheme === 'dark')) {
        mkdirSync(SHOTS_DIR, { recursive: true });
        const { data } = await cdp.send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
        writeFileSync(resolve(SHOTS_DIR, `tasks_dual_5_2_${pair.theme}_${pair.scheme}_${pair.contrast}_1440x900.png`), Buffer.from(data, 'base64'));
      }
    }
    await evalJs(cdp, `window.__tasksM21.themeMod.setTheme({ theme: 'terminal-one-dark', scheme: 'dark', contrast: 'normal' }, { persist: false })`);

    summaryStatus = 200;
    summaryBody = { count: 12, preset: 'needs_decision', tone: 'warn', cap: 9, aria_label: 'Tasks · 12 waiting on decision' };
    await evalJs(cdp, 'window.__tasksM21.refreshSummary()');
    assert.equal(
      await evalJs<string>(cdp, `(document.querySelector('[data-slot-id="tasks"] imp-badge')?.textContent || '').trim()`),
      '9+',
      'configurable cap=9 formats count=12 as 9+',
    );

    // Back unwinding via user drill-down: root -> focus -> task -> Back -> focus -> Back -> root.
    await evalJs(cdp, `window.__tasksM21.mounted.navigateView('tasks')`);
    await evalJs(cdp, `window.__tasksM21.mounted.setParams({ focus: 'inbox' })`);
    await evalJs(cdp, `window.__tasksM21.mounted.setParams({ task: 't-1' })`);
    await evalJs(cdp, `new Promise((r) => requestAnimationFrame(r))`);
    const beforeBadge = await evalJs<{ route: string; backDisabled: boolean }>(cdp, `({
      route: location.search,
      backDisabled: Boolean(document.querySelector('button[data-slot-id="back"]')?.disabled),
    })`);
    assert.equal(beforeBadge.route, '?view=tasks&task=t-1&focus=inbox');
    assert.equal(beforeBadge.backDisabled, false, 'Back enabled on ?view=tasks&focus=inbox&task=t-1');

    summaryStatus = 200;
    summaryBody = { count: 0, hidden: true, preset: 'needs_decision', tone: 'warn', cap: 99, aria_label: 'Tasks' };
    await evalJs(cdp, 'window.__tasksM21.refreshSummary()');
    assert.equal(await evalJs<boolean>(cdp, `Boolean(document.querySelector('[data-slot-id="tasks"] imp-badge')?.hidden)`), true);
    summaryBody = { count: 1, hidden: false, preset: 'needs_decision', tone: 'warn', cap: 99, aria_label: 'Tasks · 1 waiting on decision' };
    await evalJs(cdp, 'window.__tasksM21.refreshSummary()');
    assert.equal(await evalJs<string>(cdp, `(document.querySelector('[data-slot-id="tasks"] imp-badge')?.textContent || '').trim()`), '1');
    assert.equal(await evalJs<string>(cdp, `location.search`), '?view=tasks&task=t-1&focus=inbox', 'route preserved on badge flip');
    summaryBody = { count: 0, hidden: true, preset: 'needs_decision', tone: 'warn', cap: 99, aria_label: 'Tasks' };
    await evalJs(cdp, 'window.__tasksM21.refreshSummary()');
    assert.equal(await evalJs<boolean>(cdp, `Boolean(document.querySelector('[data-slot-id="tasks"] imp-badge')?.hidden)`), true);

    await evalJs(cdp, `document.querySelector('button[data-slot-id="back"]').click()`);
    assert.equal(await evalJs<string>(cdp, `location.search`), '?view=tasks&focus=inbox');
    await evalJs(cdp, `document.querySelector('button[data-slot-id="back"]').click()`);
    assert.equal(await evalJs<string>(cdp, `location.search`), '?view=tasks');

    // Cold deep-link ?view=tasks&focus=inbox&task=t-1 (empty navStack) also unwinds task -> focus -> root.
    await cdp.send('Page.navigate', { url: `${origin}/?view=tasks&focus=inbox&task=t-1` });
    for (let i = 0; i < 60; i += 1) {
      if (await evalJs<boolean>(cdp, 'Boolean(window.__tasksM21Ready)')) break;
      await new Promise((r) => setTimeout(r, 50));
    }
    await evalJs(cdp, `document.querySelector('button[data-slot-id="back"]').click()`);
    assert.equal(await evalJs<string>(cdp, `location.search`), '?view=tasks&focus=inbox');
    await evalJs(cdp, `document.querySelector('button[data-slot-id="back"]').click()`);
    assert.equal(await evalJs<string>(cdp, `location.search`), '?view=tasks');
    assert.equal(
      await evalJs<boolean>(cdp, `Boolean(document.querySelector('button[data-slot-id="back"]')?.disabled)`),
      true,
      'Back disabled at ?view=tasks root',
    );
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  });

  it('3. task-172: scrolls tall tasks.detail via touch, wheel & keyboard at 443x862, 375x812 & 1440x900 with SSE preserveDom and 0 ResizeObserver loops', async () => {
    assert.ok(cdp);
    detailVersion = 1;
    await evalJs(cdp, `window.__tasksM21.themeMod.setUserPrefs({ theme: 'terminal-one-dark', colorScheme: 'dark' })`);
    await evalJs(cdp, `window.__tasksM21.registerDetailForScrollTest()`);
    await evalJs(cdp, `window.__tasksM21.mounted.setParams({ view: 'tasks', task: 't-tall-1' })`);
    for (let i = 0; i < 60; i += 1) {
      if (await evalJs<boolean>(cdp, `Boolean(document.querySelector('#pane-task-detail .imp-tasks-detail-footer'))`)) break;
      await new Promise((r) => setTimeout(r, 50));
    }

    const vps = [
      { width: 443, height: 862, dpr: 2.44, mobile: true },
      { width: 375, height: 812, dpr: 2, mobile: true },
      { width: 1440, height: 900, dpr: 1, mobile: false },
    ] as const;

    for (const vp of vps) {
      const tag = `${vp.width}x${vp.height}`;
      await cdp.send('Emulation.setDeviceMetricsOverride', {
        width: vp.width,
        height: vp.height,
        deviceScaleFactor: vp.dpr,
        mobile: vp.mobile,
      });
      await cdp.send('Emulation.setTouchEmulationEnabled', vp.mobile ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
      await evalJs(cdp, `(() => { const d = document.querySelector('#pane-task-detail .imp-tasks-detail'); d.scrollTop = 0; return new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))); })()`);

      const geom = await evalJs<{
        ovY: string; obY: string; ta: string; tabIndex: string | null; part: string | null;
        ch: number; sh: number; cw: number; sw: number; cx: number; cy: number; docOvX: number;
      }>(cdp, `(() => {
        const d = document.querySelector('#pane-task-detail .imp-tasks-detail');
        const cs = getComputedStyle(d);
        const r = d.getBoundingClientRect();
        return {
          ovY: cs.overflowY, obY: cs.overscrollBehaviorY, ta: cs.touchAction,
          tabIndex: d.getAttribute('tabindex'), part: d.getAttribute('data-part'),
          ch: d.clientHeight, sh: d.scrollHeight, cw: d.clientWidth, sw: d.scrollWidth,
          cx: Math.round(r.left + r.width / 2), cy: Math.round(r.top + r.height / 2),
          docOvX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        };
      })()`);
      assert.equal(geom.ovY, 'auto', `${tag} overflow-y`);
      assert.equal(geom.obY, 'contain', `${tag} overscroll-behavior-y`);
      assert.equal(geom.ta, 'pan-y', `${tag} touch-action`);
      assert.equal(geom.tabIndex, '0', `${tag} tabindex`);
      assert.equal(geom.part, 'scroll', `${tag} data-part`);
      assert.ok(geom.sh > geom.ch + 200, `${tag} expected tall overflow (sh=${geom.sh}, ch=${geom.ch})`);
      assert.ok(geom.sw <= geom.cw, `${tag} detail horizontal overflow sw=${geom.sw} cw=${geom.cw}`);
      assert.ok(geom.docOvX <= 0, `${tag} doc overflowX=${geom.docOvX}`);

      if (vp.mobile) {
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: geom.cx, y: geom.cy + 100, id: 1 }] });
        for (let dy = 70; dy >= -140; dy -= 30) {
          await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: geom.cx, y: geom.cy + dy, id: 1 }] });
          await new Promise((r) => setTimeout(r, 16));
        }
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
        await new Promise((r) => setTimeout(r, 120));
        const afterTouch = await evalJs<number>(cdp, `document.querySelector('#pane-task-detail .imp-tasks-detail').scrollTop`);
        assert.ok(afterTouch > 50, `${tag} touch drag did not scroll (scrollTop=${afterTouch})`);
      }

      await evalJs(cdp, `document.querySelector('#pane-task-detail .imp-tasks-detail').scrollTop = 0`);
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: geom.cx, y: geom.cy, deltaX: 0, deltaY: 220 });
      await new Promise((r) => setTimeout(r, 120));
      const afterWheel = await evalJs<number>(cdp, `document.querySelector('#pane-task-detail .imp-tasks-detail').scrollTop`);
      assert.ok(afterWheel > 50, `${tag} wheel did not scroll (scrollTop=${afterWheel})`);

      await evalJs(cdp, `(() => { const d = document.querySelector('#pane-task-detail .imp-tasks-detail'); d.scrollTop = 0; d.focus({ preventScroll: true }); })()`);
      await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'End', code: 'End', windowsVirtualKeyCode: 35 });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'End', code: 'End', windowsVirtualKeyCode: 35 });
      for (let i = 0; i < 20; i += 1) {
        const atEnd = await evalJs<boolean>(cdp, `(() => { const d = document.querySelector('#pane-task-detail .imp-tasks-detail'); return d.scrollTop >= d.scrollHeight - d.clientHeight - 2; })()`);
        if (atEnd) break;
        await new Promise((r) => setTimeout(r, 40));
      }
      const bottom = await evalJs<{ st: number; maxSt: number; gap: number }>(cdp, `(() => {
        const d = document.querySelector('#pane-task-detail .imp-tasks-detail');
        const f = d.querySelector('.imp-tasks-detail-footer').getBoundingClientRect();
        const bot = document.querySelector('[data-slot="bottombar"]')?.getBoundingClientRect();
        const limit = bot ? bot.top : d.getBoundingClientRect().bottom;
        return { st: Math.round(d.scrollTop), maxSt: d.scrollHeight - d.clientHeight, gap: Math.round(limit - f.bottom) };
      })()`);
      assert.ok(bottom.st >= bottom.maxSt - 2, `${tag} End key did not reach bottom (st=${bottom.st}, max=${bottom.maxSt})`);
      assert.ok(bottom.gap >= 12, `${tag} footer clipped/crowded above bottombar (gap=${bottom.gap}px)`);
    }

    // Mobile 443x862: unchanged & changed SSE preserve scrollTop; task switch resets to 0;
    // bottombar + visualViewport resize produces 0 ResizeObserver loop errors.
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2.44, mobile: true });
    await evalJs(cdp, `(() => {
      const d = document.querySelector('#pane-task-detail .imp-tasks-detail');
      d.scrollTop = 300;
      window.__savedBody = d.querySelector('.imp-tasks-detail-body');
      window.__tasksScrollTest.bumpSeq(2);
    })()`);
    await new Promise((r) => setTimeout(r, 300));
    const sameSse = await evalJs<{ st: number; sameNode: boolean }>(cdp, `(() => {
      const d = document.querySelector('#pane-task-detail .imp-tasks-detail');
      return { st: Math.round(d.scrollTop), sameNode: d.querySelector('.imp-tasks-detail-body') === window.__savedBody };
    })()`);
    assert.equal(sameSse.sameNode, true, 'unchanged SSE keeps body DOM node');
    assert.equal(sameSse.st, 300, 'unchanged SSE keeps scrollTop');

    detailVersion = 2;
    await evalJs(cdp, `window.__tasksScrollTest.bumpSeq(3)`);
    for (let i = 0; i < 40; i += 1) {
      if (await evalJs<boolean>(cdp, `document.querySelector('#pane-task-detail .imp-tasks-detail')?.textContent.includes('Active v2')`)) break;
      await new Promise((r) => setTimeout(r, 50));
    }
    assert.equal(await evalJs<number>(cdp, `Math.round(document.querySelector('#pane-task-detail .imp-tasks-detail').scrollTop)`), 300);

    await evalJs(cdp, `window.__tasksM21.mounted.setParams({ view: 'tasks', task: 't-tall-2' })`);
    for (let i = 0; i < 40; i += 1) {
      if (await evalJs<boolean>(cdp, `document.querySelector('#pane-task-detail .imp-tasks-detail')?.textContent.includes('Tall task t-tall-2')`)) break;
      await new Promise((r) => setTimeout(r, 50));
    }
    assert.equal(await evalJs<number>(cdp, `document.querySelector('#pane-task-detail .imp-tasks-detail').scrollTop`), 0);

    await evalJs(cdp, `(async () => {
      const bb = document.querySelector('#pane-bottombar');
      const prev = Object.getOwnPropertyDescriptor(window.visualViewport, 'height');
      Object.defineProperty(window.visualViewport, 'height', { value: 500, configurable: true });
      bb.style.minHeight = '140px';
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      Object.defineProperty(window.visualViewport, 'height', { value: 862, configurable: true });
      bb.style.minHeight = '';
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      if (prev) Object.defineProperty(window.visualViewport, 'height', prev);
      else delete window.visualViewport.height;
    })()`);
    assert.deepEqual(await evalJs<string[]>(cdp, `window.__tasksScrollTest.roErrs`), [], '0 ResizeObserver loop errors');
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  });
});
