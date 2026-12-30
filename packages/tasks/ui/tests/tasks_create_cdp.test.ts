// Headless Chrome CDP regression test for the real <imp-button>/<imp-dialog> New Task flow (task-176).
import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { dirname, extname, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..', '..', '..');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CAPTURE_DIR = process.env['IMP_TASKS_CAPTURE_DIR'] ?? '';
const CHROME = [process.env['IMP_CHROME_BIN'], process.env['CHROME_BIN'], '/usr/bin/google-chrome', '/usr/bin/chromium']
  .find((c): c is string => Boolean(c && existsSync(c))) ?? null;
const MIME: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'application/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
};

function resolveAsset(urlPath: string): string | null {
  const clean = urlPath.split('?')[0] ?? '/';
  if (clean === '/theme/boot.css') return resolve(REPO_ROOT, 'clients/web/dist/boot.css');
  if (clean === '/theme/theme.css') return resolve(REPO_ROOT, 'clients/web/dist/theme.css');
  if (clean.startsWith('/core/host/')) return resolve(REPO_ROOT, 'clients/web/core/host/dist', `${clean.slice(11).replace(/\.js$/, '')}.js`);
  if (clean.startsWith('/core/transports/')) return resolve(REPO_ROOT, 'clients/web/core/transports/dist', `${clean.slice(17).replace(/\.js$/, '')}.js`);
  if (clean.startsWith('/core/webmcp/')) return resolve(REPO_ROOT, 'clients/web/core/webmcp/dist', `${clean.slice('/core/webmcp/'.length).replace(/\.js$/, '')}.js`);
  if (clean.startsWith('/core/')) return resolve(REPO_ROOT, 'clients/web/core/dist', `${clean.slice(6).replace(/\.js$/, '')}.js`);
  if (clean.startsWith('/components/')) {
    const rest = clean.slice(12);
    return rest.endsWith('.css') ? resolve(REPO_ROOT, 'clients/web/components', rest) : resolve(REPO_ROOT, 'clients/web/components/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/theme/')) {
    const rest = clean.slice(7);
    return rest.endsWith('.css') ? resolve(REPO_ROOT, 'clients/web/theme', rest) : resolve(REPO_ROOT, 'clients/web/theme/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/tasks/')) {
    const rest = clean.slice(7);
    return rest.endsWith('.css') ? resolve(REPO_ROOT, 'packages/tasks/ui', rest) : resolve(REPO_ROOT, 'packages/tasks/ui/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  return null;
}

const HTML = `<!doctype html><html lang="en"><head>
<meta charset="utf-8" /><meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover" />
<script type="importmap">{"imports":{"@imp/core/":"/core/","@imp/components/":"/components/","@imp/theme":"/theme/index.js","@imp/theme/":"/theme/"}}</script>
<link rel="stylesheet" href="/theme/boot.css" />
<link rel="stylesheet" href="/theme/theme.css" />
<link rel="stylesheet" href="/components/button.css" />
<link rel="stylesheet" href="/components/badge.css" />
<link rel="stylesheet" href="/components/chip.css" />
<link rel="stylesheet" href="/components/dialog.css" />
<link rel="stylesheet" href="/components/filter_box.css" />
<link rel="stylesheet" href="/components/icon.css" />
<link rel="stylesheet" href="/components/input.css" />
<link rel="stylesheet" href="/components/section.css" />
<link rel="stylesheet" href="/components/select.css" />
<link rel="stylesheet" href="/components/state_card.css" />
<link rel="stylesheet" href="/components/tabs.css" />
<link rel="stylesheet" href="/tasks/tasks.css" />
<style>html,body,#app{height:100%;margin:0;background:var(--imp-surface-1);}</style>
</head><body><div id="app"></div><script type="module">
import * as reactive from '/core/reactive.js';
import * as theme from '/theme/theme.js';
import * as tasksPlugin from '/tasks/index.js';
const roErrors = [];
window.addEventListener('error', (e) => { if (String(e.message || '').includes('ResizeObserver')) roErrors.push(String(e.message)); });
theme.setUserPrefs({ theme: 'terminal-one-dark', colorScheme: 'dark' });
const ac = new AbortController(), navs = [], subs = new Set();
const qs = new URLSearchParams(location.search);
let params = {
  tab: qs.get('tab') || 'pipeline',
  task: qs.get('task') || '',
  scope: qs.get('scope') || '',
  focus: qs.get('focus') || '',
};
const ctx = {
  paneId: 'pane:tasks',
  params: { get value() { return params; }, peek: () => params, subscribe: (fn) => { subs.add(fn); return () => subs.delete(fn); } },
  state: { sync: reactive.signal({ state: 'live', lastSeq: 1, pendingOps: 0, storeId: 'default', lastError: null }) },
  theme: reactive.signal({ id: 'terminal-one-dark', scheme: 'dark', contrast: 'normal', density: 1, textScale: 1, motionScale: 1, reducedMotion: false, forcedColors: false }),
  signal: ac.signal,
  dispatch: async () => undefined,
};
tasksPlugin.mountTasksBoard(document.getElementById('app'), ctx, {
  navigate: (next) => {
    navs.push(next);
    params = { ...params, ...next };
    for (const fn of [...subs]) fn(params);
  },
});
window.__t176 = {
  navs,
  roErrors,
  setParams: (next) => {
    params = { ...params, ...next };
    for (const fn of [...subs]) fn(params);
  },
};
</script></body></html>`;

describe('Tasks New Task dialog CDP (task-176)', { skip: !CHROME && !REQUIRE_CDP ? 'Chrome missing' : false }, () => {
  let server: ReturnType<typeof createServer> | null = null;
  let chrome: ChildProcess | null = null;
  let ws: WebSocket | null = null;
  let userDataDir = '';
  let origin = '';
  let seq = 0;
  const pending = new Map<number, { res: (v: unknown) => void; rej: (e: Error) => void }>();
  const errors: string[] = [];
  const tasks: Record<string, unknown>[] = [];
  const posts: Record<string, unknown>[] = [];
  const pipelineUrls: string[] = [];

  const makePipelinePayload = () => ({
    window: '24h',
    source: 'all',
    executor: 'all',
    now_ms: Date.now(),
    warming: false,
    truncated: false,
    control_endpoint: '/api/tasks/pipeline/control',
    capabilities: {
      dispatch_control: false,
      train_control: false,
      swarm_enabled: false,
      flywheel_enabled: false,
      flywheel_running: false,
    },
    summary: {
      active_wip: 0,
      queued: tasks.length,
      ready: tasks.length,
      dag_waiting: 0,
      attention_blocked: 0,
      stopped: 0,
      oldest_ready_age_ms: null,
      working: 0,
      in_review: 0,
      in_flight: 0,
      workers_active: null,
      workers_max: null,
      reviewers_active: null,
      approved: 0,
      approved_in_batch: 0,
      approved_waiting_batch: 0,
      submitted: 0,
      promoting_target_tip: null,
      live_promoted_rev: null,
      landed_in_window: 0,
      landed_today: 0,
      landed_last_1h: 0,
      closed_no_change_in_window: 0,
      changes_per_hr: null,
      rolling_changes_per_hr: null,
      bottleneck_stage: null,
      bottleneck_reason: null,
      cycle_sample_count: 0,
      median_cycle_ms: null,
      p90_cycle_ms: null,
    },
    stages: [
      { id: 'queued', label: 'Queued', count: tasks.length, sample_count: 0 },
      { id: 'working', label: 'Working', count: 0, sample_count: 0 },
      { id: 'in_review', label: 'In Review', count: 0, sample_count: 0 },
      { id: 'approved', label: 'Approved', count: 0, sample_count: 0 },
      { id: 'submitted', label: 'Promoting', count: 0, sample_count: 0 },
      { id: 'landed', label: 'Landed', count: 0, sample_count: 0 },
    ],
    lane_health: { circuit_breaker: null, submit_lane: null, promote_lane: null, merge_train: null },
    items: tasks.map((t) => ({
      id: t['id'],
      title: t['title'],
      owner: null,
      executor_id: 'default',
      executor_label: 'Default',
      source_id: 'tasks',
      source_label: 'Tasks',
      stage: 'queued',
      stage_label: 'Queued',
      raw_status: t['status'] ?? 'todo',
      priority: t['priority'] ?? 2,
      stage_age_ms: 1000,
      queued_bucket: 'ready',
      dispatch_parked: false,
      conflict_peeled: false,
      blocks_count: 0,
      tags: Array.isArray(t['tags']) ? t['tags'] : [],
    })),
    items_total: tasks.length,
    items_truncated: false,
    sources: [],
    executors: [],
    pressure_buckets: [],
    throughput_buckets: [],
  });

  const send = <T = Record<string, unknown>>(method: string, params?: Record<string, unknown>): Promise<T> =>
    new Promise((res, rej) => {
      const id = ++seq;
      pending.set(id, { res: res as (v: unknown) => void, rej });
      ws!.send(JSON.stringify({ id, method, params }));
    });
  const evalJs = async <T>(expression: string): Promise<T> => {
    const r = await send<{ result: { value?: T }; exceptionDetails?: { text?: string; exception?: { description?: string } } }>(
      'Runtime.evaluate',
      { expression, returnByValue: true, awaitPromise: true },
    );
    if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description ?? r.exceptionDetails.text ?? 'CDP error');
    return r.result.value as T;
  };
  const waitFor = async (expr: string, label: string): Promise<void> => {
    for (let i = 0; i < 60; i += 1) {
      if (await evalJs<boolean>(expr)) return;
      await new Promise((r) => setTimeout(r, 40));
    }
    assert.fail(`timed out waiting for ${label}`);
  };
  const saveShot = async (name: string): Promise<void> => {
    if (!CAPTURE_DIR) return;
    mkdirSync(CAPTURE_DIR, { recursive: true });
    const { data } = await send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
    writeFileSync(resolve(CAPTURE_DIR, name), Buffer.from(data, 'base64'));
  };

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required for IMP_REQUIRE_CDP=1');
    server = createServer((req, res) => {
      const path = (req.url ?? '/').split('?')[0] ?? '/';
      const json = (code: number, body: unknown) => { res.writeHead(code, { 'content-type': MIME['.json'], 'cache-control': 'no-store' }); res.end(JSON.stringify(body)); };
      if (path === '/') { res.writeHead(200, { 'content-type': MIME['.html'] }); res.end(HTML); return; }
      if (path === '/api/tasks/summary') return json(200, { ok: true, count: 0, hidden: true, preset: 'needs_decision', tone: 'warn', cap: 99, total: tasks.length });
      if (path === '/api/tasks/pipeline') { pipelineUrls.push(req.url ?? path); return json(200, makePipelinePayload()); }
      if (path === '/api/tasks' && req.method === 'POST') {
        let raw = '';
        req.on('data', (c: Buffer) => { raw += c.toString('utf8'); });
        req.on('end', () => {
          const body = JSON.parse(raw) as Record<string, unknown>;
          posts.push(body);
          const task = { id: `t-cdp-${posts.length}`, title: body['title'], summary: body['summary'] ?? '', status: 'todo', priority: body['priority'] ?? 2, tags: body['tags'] ?? [], version: 1, updated_at: Date.now() };
          tasks.push(task);
          json(201, { ok: true, created: true, task });
        });
        return;
      }
      if (path === '/api/tasks') return json(200, { ok: true, store_id: 'default', tasks, total: tasks.length, next_cursor_ts: null, next_cursor_id: null, proposals: [], dag_epoch: tasks.length });
      if (path.startsWith('/api/tasks/')) {
        const found = tasks.find((t) => t['id'] === path.slice('/api/tasks/'.length));
        return found ? json(200, { ok: true, store_id: 'default', task: found, ancestors: [], children: [], origins: [], prerequisites: [], readiness: { ready: true, unblocks_count: 0 }, timeline: [] }) : json(404, { ok: false, error: 'not found' });
      }
      const fsPath = resolveAsset(path);
      if (!fsPath || !existsSync(fsPath)) { res.writeHead(404); res.end('not found'); return; }
      res.writeHead(200, { 'content-type': MIME[extname(fsPath)] ?? 'application/octet-stream' });
      res.end(readFileSync(fsPath));
    });
    await new Promise<void>((res) => server!.listen(0, '127.0.0.1', () => res()));
    const addr = server.address();
    assert.ok(addr && typeof addr === 'object');
    origin = `http://127.0.0.1:${addr.port}`;
    userDataDir = resolve(process.env['SWARM_TMP_ROOT'] || '/tmp', `tasks-create-cdp-${process.pid}-${Date.now()}`);
    mkdirSync(userDataDir, { recursive: true });
    chrome = spawn(CHROME, ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', '--remote-debugging-port=0', `--user-data-dir=${userDataDir}`, 'about:blank'], { stdio: ['ignore', 'pipe', 'pipe'] });
    const port = await new Promise<number>((res, rej) => {
      const t = setTimeout(() => rej(new Error('Chrome DevTools timeout')), 15_000);
      let buf = '';
      chrome!.stderr?.on('data', (c: Buffer) => {
        buf += c.toString('utf8');
        const m = buf.match(/DevTools listening on ws:\/\/127\.0\.0\.1:(\d+)\//);
        if (m) { clearTimeout(t); res(Number(m[1])); }
      });
    });
    const pages = (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()) as Array<{ type: string; webSocketDebuggerUrl: string }>;
    ws = new WebSocket((pages.find((p) => p.type === 'page') ?? pages[0])!.webSocketDebuggerUrl);
    await new Promise<void>((res, rej) => { ws!.addEventListener('open', () => res(), { once: true }); ws!.addEventListener('error', (e) => rej(new Error(String(e))), { once: true }); });
    ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data)) as { id?: number; result?: unknown; error?: { message: string }; method?: string; params?: Record<string, unknown> };
      if (msg.id !== undefined) {
        const p = pending.get(msg.id);
        pending.delete(msg.id);
        if (msg.error) p?.rej(new Error(msg.error.message)); else p?.res(msg.result);
      } else if (msg.method === 'Runtime.exceptionThrown') {
        errors.push(`page: ${JSON.stringify(msg.params?.['exceptionDetails'])}`);
      } else if (msg.method === 'Runtime.consoleAPICalled' && msg.params?.['type'] === 'error') {
        errors.push(`console: ${JSON.stringify(msg.params?.['args'])}`);
      }
    });
    await send('Page.enable');
    await send('Runtime.enable');
  });

  after(async () => {
    ws?.close();
    if (chrome && chrome.exitCode === null) {
      const exited = new Promise<void>((res) => chrome!.once('exit', () => res()));
      chrome.kill('SIGKILL');
      await exited;
    }
    server?.close();
    if (userDataDir) rmSync(userDataDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
  });

  it('opens via click/Enter/Space, fits 443x862 & 1440x900, dismisses via Escape/Cancel, validates, submits, and persists on reload', async () => {
    const clickBtn = async (label: string, scope = '#app'): Promise<void> => {
      const pt = await evalJs<{ x: number; y: number } | null>(`(() => {
        const b = [...(document.querySelector(${JSON.stringify(scope)})?.querySelectorAll('imp-button') || [])].find((el) => !el.hidden && el.textContent.trim() === ${JSON.stringify(label)});
        if (!b) return null;
        b.scrollIntoView({ block: 'nearest', behavior: 'instant' });
        const r = b.getBoundingClientRect();
        return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
      })()`);
      assert.ok(pt, `expected visible imp-button "${label}"`);
      await send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
      await send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
    };
    const pressKey = async (key: string, code: string): Promise<void> => {
      await send('Input.dispatchKeyEvent', { type: 'keyDown', key, code });
      await send('Input.dispatchKeyEvent', { type: 'keyUp', key, code });
    };
    const checkDialogGeom = async (tag: string) => {
      const g = await evalJs<{ open: boolean; nativeOpen: boolean; errDisplay: string; focusedTitle: boolean; left: number; right: number; innerW: number; scrollW: number; clientW: number }>(`(() => {
        const dlg = document.querySelector('imp-dialog'), surf = dlg?.querySelector('dialog');
        const err = dlg?.querySelector('.imp-tasks-inline-error'), inp = dlg?.querySelector('.imp-tasks-create-form input');
        const r = surf?.getBoundingClientRect();
        return { open: Boolean(dlg?.hasAttribute('open')), nativeOpen: Boolean(surf?.open), errDisplay: err ? getComputedStyle(err).display : 'missing', focusedTitle: document.activeElement === inp, left: r?.left ?? -1, right: r?.right ?? -1, innerW: window.innerWidth, scrollW: surf?.scrollWidth ?? -1, clientW: surf?.clientWidth ?? -1 };
      })()`);
      assert.equal(g.open && g.nativeOpen, true, `${tag} dialog open: ${JSON.stringify(g)}`);
      assert.equal(g.errDisplay, 'none', `${tag} hidden error stays display:none`);
      assert.equal(g.focusedTitle, true, `${tag} title input focused`);
      assert.ok(g.left >= 0 && g.right <= g.innerW + 0.5 && g.scrollW <= g.clientW + 1, `${tag} overflow: ${JSON.stringify(g)}`);
    };

    await send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
    await send('Page.navigate', { url: origin });
    await waitFor(`Boolean(window.__t176 && document.querySelector('.imp-tasks-empty-state'))`, 'empty board');

    // Click opens modal dialog cleanly at 443x862 (and fits 375x812); Escape dismisses.
    await clickBtn('+ New Task');
    await waitFor(`document.querySelector('imp-dialog dialog')?.dataset.state === 'open'`, 'dialog open');
    await checkDialogGeom('443x862');
    await saveShot('03_new-task-dialog_443x862.png');

    await send('Emulation.setDeviceMetricsOverride', { width: 375, height: 812, deviceScaleFactor: 2, mobile: true });
    await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
    await checkDialogGeom('375x812');

    await pressKey('Escape', 'Escape');
    await waitFor(`!document.querySelector('imp-dialog dialog')?.open`, 'Escape close');

    // Enter opens & Cancel dismisses; Space opens at 1440x900.
    await evalJs(`[...document.querySelectorAll('imp-button')].find((b) => !b.hidden && b.textContent.trim() === '+ New Task').focus()`);
    await pressKey('Enter', 'Enter');
    await waitFor(`document.querySelector('imp-dialog dialog')?.dataset.state === 'open'`, 'Enter open');
    await clickBtn('Cancel', 'imp-dialog');
    await waitFor(`!document.querySelector('imp-dialog dialog')?.open`, 'Cancel close');

    await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await evalJs(`[...document.querySelectorAll('imp-button')].find((b) => !b.hidden && b.textContent.trim() === '+ New Task').focus()`);
    await pressKey(' ', 'Space');
    await waitFor(`document.querySelector('imp-dialog dialog')?.dataset.state === 'open'`, 'Space open');
    await checkDialogGeom('1440x900');
    await saveShot('03_new-task-dialog_1440x900.png');

    // Empty submit shows inline error; valid submit creates, selects/opens detail, and survives reload.
    await clickBtn('Create Task', 'imp-dialog');
    await waitFor(`getComputedStyle(document.querySelector('.imp-tasks-inline-error')).display !== 'none'`, 'validation error');
    assert.equal(posts.length, 0);
    await evalJs(`(() => {
      const inp = document.querySelector('.imp-tasks-create-form input');
      inp.value = 'CDP created task';
      inp.dispatchEvent(new Event('input', { bubbles: true }));
    })()`);
    await clickBtn('Create Task', 'imp-dialog');
    await waitFor(`Boolean(document.querySelector('[data-task-id="t-cdp-1"].is-selected') && document.querySelector('.imp-tasks-detail-title'))`, 'created task selected');
    assert.equal(posts.length, 1);
    assert.equal(await evalJs<string>(`window.__t176.navs[0]?.task || ''`), 't-cdp-1');

    await send('Page.reload', { ignoreCache: true });
    await waitFor(`Boolean(document.querySelector('[data-task-id="t-cdp-1"]'))`, 'created task persisted after reload');

    // EC2: Pipeline openCreateDialog ignores bare source scope & lane:* focus, while scope=area:ui prefills area without ?source=area:ui.
    await evalJs(`window.__t176.setParams({ tab: 'pipeline', scope: 'feedback', focus: 'lane:submit', task: '' })`);
    await waitFor(`!document.querySelector('imp-dialog dialog')?.open`, 'dialog closed before prefill check');
    // Lane drawer overlays the standalone right-aligned "+ New Task" button at 1440px, so trigger click on the button directly.
    await evalJs(`document.querySelector('.imp-tasks-new-btn')?.click()`);
    await waitFor(`document.querySelector('imp-dialog dialog')?.dataset.state === 'open'`, 'prefill dialog open 1');
    const prefillFeedback = await evalJs<{ area: string; parent: string }>(`(() => ({
      area: document.querySelector('.imp-tasks-create-form input[placeholder*="ui, store"]')?.value ?? '',
      parent: document.querySelector('.imp-tasks-create-form input[placeholder*="parent"]')?.value ?? '',
    }))()`);
    assert.equal(prefillFeedback.area, '', 'bare Pipeline source scope must not prefill area');
    assert.equal(prefillFeedback.parent, '', 'lane:submit focus must not prefill parent_id');
    await pressKey('Escape', 'Escape');
    await waitFor(`!document.querySelector('imp-dialog dialog')?.open`, 'prefill dialog closed 1');

    await evalJs(`window.__t176.setParams({ tab: 'pipeline', scope: 'area:ui', focus: '', task: '' })`);
    await waitFor(`!document.querySelector('.tp-lane-drawer')?.open`, 'lane drawer closed');
    await clickBtn('+ New Task');
    await waitFor(`document.querySelector('imp-dialog dialog')?.dataset.state === 'open'`, 'prefill dialog open 2');
    const prefillArea = await evalJs<{ area: string; parent: string }>(`(() => ({
      area: document.querySelector('.imp-tasks-create-form input[placeholder*="ui, store"]')?.value ?? '',
      parent: document.querySelector('.imp-tasks-create-form input[placeholder*="parent"]')?.value ?? '',
    }))()`);
    assert.equal(prefillArea.area, 'ui', 'scope=area:ui prefills area input');
    assert.equal(prefillArea.parent, '');
    await pressKey('Escape', 'Escape');
    assert.equal(
      pipelineUrls.some((u) => u.includes('source=area%3Aui') || u.includes('source=area:ui')),
      false,
      'scope=area:ui must never be sent as ?source=area:ui',
    );

    assert.deepEqual(await evalJs<string[]>(`window.__t176.roErrors`), []);
    assert.deepEqual(errors, []);
  });
});
