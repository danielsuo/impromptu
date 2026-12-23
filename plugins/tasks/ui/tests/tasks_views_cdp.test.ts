// Headless Chrome CDP test for Tasks 2-tab Global | Explore, typed Needs You, merge-train batch pill,
// Done 30m/24h rollup, workstream Typed-Edge mini-DAG, list-detail <imp-drawer>, and keyboard nav (task-183).
import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, rmSync } from 'node:fs';
import { createServer } from 'node:http';
import { dirname, extname, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..', '..', '..');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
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
  if (clean === '/theme/boot.css') return resolve(REPO_ROOT, 'ui/dist/boot.css');
  if (clean === '/theme/theme.css') return resolve(REPO_ROOT, 'ui/dist/theme.css');
  if (clean.startsWith('/core/transports/')) return resolve(REPO_ROOT, 'ui/core/transports/dist', `${clean.slice(17).replace(/\.js$/, '')}.js`);
  if (clean.startsWith('/core/webmcp/')) return resolve(REPO_ROOT, 'ui/core/webmcp/dist', `${clean.slice('/core/webmcp/'.length).replace(/\.js$/, '')}.js`);
  if (clean.startsWith('/core/')) return resolve(REPO_ROOT, 'ui/core/dist', `${clean.slice(6).replace(/\.js$/, '')}.js`);
  if (clean.startsWith('/components/')) {
    const rest = clean.slice(12);
    return rest.endsWith('.css') ? resolve(REPO_ROOT, 'ui/components', rest) : resolve(REPO_ROOT, 'ui/components/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/theme/')) {
    const rest = clean.slice(7);
    return rest.endsWith('.css') ? resolve(REPO_ROOT, 'ui/theme', rest) : resolve(REPO_ROOT, 'ui/theme/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/tasks/')) {
    const rest = clean.slice(7);
    return rest.endsWith('.css') ? resolve(REPO_ROOT, 'plugins/tasks/ui', rest) : resolve(REPO_ROOT, 'plugins/tasks/ui/dist', `${rest.replace(/\.js$/, '')}.js`);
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
<link rel="stylesheet" href="/components/confirm_gate.css" />
<link rel="stylesheet" href="/components/dialog.css" />
<link rel="stylesheet" href="/components/drawer.css" />
<link rel="stylesheet" href="/components/filter_box.css" />
<link rel="stylesheet" href="/components/icon.css" />
<link rel="stylesheet" href="/components/input.css" />
<link rel="stylesheet" href="/components/markdown.css" />
<link rel="stylesheet" href="/components/select.css" />
<link rel="stylesheet" href="/components/state_card.css" />
<link rel="stylesheet" href="/components/toast.css" />
<link rel="stylesheet" href="/tasks/tasks.css" />
<style>
  html, body, #shell { height: 100%; margin: 0; background: var(--imp-surface-2); }
  #shell { display: flex; flex-direction: column; overflow: hidden; }
  #topbar { display: flex; align-items: center; justify-content: space-between; gap: 8px; padding: 4px 12px; background: var(--imp-surface-1); border-bottom: 1px solid var(--imp-border-subtle); }
  #topbar button { min-width: 44px; min-height: 44px; }
  #split { flex: 1 1 auto; min-height: 0; display: flex; }
  #pane-tasks { flex: 1 1 58%; min-width: 0; min-height: 0; display: flex; }
  #pane-task-detail { flex: 0 0 42%; min-width: 0; min-height: 0; display: flex; background: var(--imp-surface-1); }
  #pane-task-detail[hidden] { display: none; }
  #pane-tasks > *, #pane-task-detail > * { flex: 1 1 auto; min-width: 0; min-height: 0; }
  @media (max-width: 767px) {
    #split[data-has-task='true'] > #pane-tasks { display: none; }
    #split[data-has-task='true'] > #pane-task-detail { flex: 1 1 100%; }
  }
</style>
</head><body>
<div id="shell" data-widget="workbench.shell">
  <div id="topbar"><div id="tb-tabs"></div><div id="tb-actions"></div></div>
  <div id="split">
    <div id="pane-tasks" data-widget-slot="tasks.board"></div>
    <div id="pane-task-detail" data-widget-slot="tasks.detail" hidden></div>
  </div>
</div>
<script type="module">
import * as reactive from '/core/reactive.js';
import * as theme from '/theme/theme.js';
import { registerPageSearchHost, findPageSearch } from '/components/omnibox_helpers.js';
import * as tasksPlugin from '/tasks/index.js';

theme.setUserPrefs({ theme: 'terminal-one-dark', colorScheme: 'dark' });
const ac = new AbortController();
const subs = new Set();
const navs = [];
const searchOpens = [];
const localStore = new Map();
const qs = new URLSearchParams(location.search);
let params = { view: 'tasks', ...Object.fromEntries(qs.entries()) };
const sync = reactive.signal({ phase: 'live', lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0, uiUpdateAvailable: null, storeId: 'default' });
const mkCtx = (paneId, sig) => ({
  paneId,
  params: { get value() { return params; }, peek: () => params, subscribe: (fn) => { subs.add(fn); return () => subs.delete(fn); } },
  state: {
    sync,
    local: (_tier, key, init) => {
      if (!localStore.has(key)) localStore.set(key, reactive.signal(init));
      return localStore.get(key);
    },
  },
  theme: reactive.signal({ id: 'terminal-one-dark', scheme: 'dark', contrast: 'normal', density: 1, textScale: 1, motionScale: 1, reducedMotion: false, forcedColors: false }),
  signal: sig,
  registerCommand: () => {},
  dispatch: async () => undefined,
});

const shellEl = document.getElementById('shell');
const splitEl = document.getElementById('split');
const boardSlot = document.getElementById('pane-tasks');
const detailSlot = document.getElementById('pane-task-detail');
const tbTabs = document.getElementById('tb-tabs');
const tbActions = document.getElementById('tb-actions');
let lastToolbar = null;
registerPageSearchHost(shellEl, (req) => { searchOpens.push(req.actionId || 'host'); }, ac.signal);

shellEl.addEventListener('imp-workbench-view-actions', (ev) => {
  lastToolbar = ev.detail;
  tbTabs.replaceChildren();
  for (const item of ev.detail.tabs?.items ?? []) {
    const b = document.createElement('button');
    b.type = 'button';
    b.dataset.tabId = item.id;
    b.setAttribute('aria-selected', String(ev.detail.tabs.value === item.id));
    b.textContent = item.label;
    b.addEventListener('click', () => ev.detail.tabs.onChange(item.id));
    tbTabs.appendChild(b);
  }
  tbActions.replaceChildren();
  for (const act of ev.detail.actions ?? []) {
    const b = document.createElement('button');
    b.type = 'button';
    b.dataset.action = act.action;
    b.textContent = act.ariaLabel;
    b.addEventListener('click', () => {
      if (act.icon === 'search') searchOpens.push(act.action);
      else act.onActivate(b);
    });
    tbActions.appendChild(b);
    act.onTriggerChange?.(b);
  }
});

let detailHandle = null;
const navigate = (next, opts) => {
  navs.push({ next: { ...next }, replace: Boolean(opts?.replace) });
  const merged = { ...params, ...next };
  for (const [k, v] of Object.entries(merged)) {
    if (v === '' || (k === 'status' && v === 'all')) delete merged[k];
  }
  params = merged;
  syncDetail();
  for (const fn of [...subs]) fn(params);
};
function syncDetail() {
  const hasTask = Boolean(params.task);
  splitEl.dataset.hasTask = String(hasTask);
  detailSlot.hidden = !hasTask;
  if (hasTask && !detailHandle) {
    detailHandle = tasksPlugin.mountTasksDetail(detailSlot, mkCtx('pane:task-detail', ac.signal), {
      getViewerUserName: () => 'alice',
      navigate,
    });
  } else if (!hasTask && detailHandle) {
    detailHandle.dispose();
    detailHandle = null;
    detailSlot.replaceChildren();
  }
}

const board = tasksPlugin.mountTasksBoard(boardSlot, mkCtx('pane:tasks', ac.signal), {
  getViewerUserName: () => 'alice',
  navigate,
});
syncDetail();
window.__t183 = {
  board,
  navs,
  searchOpens,
  getParams: () => ({ ...params }),
  getToolbar: () => lastToolbar,
  findSearch: () => findPageSearch(boardSlot.querySelector('.imp-tasks-shell')),
  setParams: (next) => navigate(next, { replace: true }),
};
</script></body></html>`;

describe('Tasks Global, Explore, list-detail drawer & keyboard CDP (task-183)', { skip: !CHROME && !REQUIRE_CDP ? 'Chrome missing' : false }, () => {
  let server: ReturnType<typeof createServer> | null = null;
  let chrome: ChildProcess | null = null;
  let ws: WebSocket | null = null;
  let userDataDir = '';
  let origin = '';
  let seq = 0;
  let emptyNeedsYou = false;
  let mockTriageItems: Array<Record<string, unknown>> = [];
  let doneFetches = 0;
  let holdStallPatch = false;
  let releaseStallPatch: (() => void) | null = null;
  const mutations: Array<{ method: string; path: string; body: Record<string, unknown> }> = [];
  const pending = new Map<number, { res: (v: unknown) => void; rej: (e: Error) => void }>();
  const errors: string[] = [];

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
    for (let i = 0; i < 80; i += 1) {
      if (await evalJs<boolean>(expr)) return;
      await new Promise((r) => setTimeout(r, 40));
    }
    assert.fail(`timed out waiting for ${label}`);
  };
  const pressKey = async (key: string, code: string): Promise<void> => {
    await send('Input.dispatchKeyEvent', { type: 'keyDown', key, code });
    await send('Input.dispatchKeyEvent', { type: 'keyUp', key, code });
  };

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required for IMP_REQUIRE_CDP=1');
    const now = Date.now();
    const mergeTrain = {
      in_train_count: 4,
      unbatched_count: 1,
      batches: [{ batch_id: '83', phase: 'assembling/verifying', tier: 'rust', task_ids: ['t-app-1', 't-app-2', 't-app-3'], count: 3, started_at_ms: now - 120_000 }],
    };
    const buildActive = () => {
      const base = [
        { id: 'ws-nav', title: 'Tasks Navigation and Long Workstream Showcase', status: 'in_progress', priority: 1, is_container: true, children_ids: ['task-162', 'task-169', 'task-183', 't-app-1'], areas: ['ui', 'tasks'], updated_at: now, attention: null },
        { id: 'task-183', parent_id: 'ws-nav', title: 'Build Global and Explore UI', status: 'in_progress', priority: 1, dispatched_worker: 'agent:worker-183', active_form: 'Running CDP layout checks', areas: ['ui'], tags: ['area:ui'], depends_on: ['task-169'], updated_at: now - 60_000, stage_entered_ms: now - 300_000, attention: null, waiting_on: [{ kind: 'agent', target: 'agent:worker-183' }] },
        { id: 't-rev-auto', title: 'Autonomous agent review', status: 'in_review', priority: 2, areas: ['store'], tags: ['area:store'], review: { reviewers: ['role:reviewer'], round: 2, approvals: 0, required_approvals: 1 }, change: { pending_change: 'chg-200', conflict_files: [] }, updated_at: now - 120_000, attention: null, waiting_on: [{ kind: 'role', target: 'role:reviewer' }] },
        { id: 't-dep-blk', title: 'Blocked on upstream', status: 'blocked', blocked_kind: 'dependency', priority: 2, areas: ['swarm'], depends_on: ['task-183'], prerequisites: [{ id: 'task-183', exists: true, title: 'Build Global and Explore UI', status: 'in_progress', resolved: false }], updated_at: now - 180_000, attention: null },
        { id: 't-app-1', parent_id: 'ws-nav', title: 'Nested approved 1', status: 'approved', priority: 1, areas: ['ui'], change: { pending_change: 'chg-81', batch_id: '83', batch_phase: 'assembling/verifying', conflict_files: [] }, updated_at: now - 90_000, attention: null },
        { id: 't-app-2', title: 'Approved 2', status: 'approved', priority: 1, areas: ['store'], updated_at: now - 90_000, attention: null },
        { id: 't-app-3', title: 'Approved 3', status: 'approved', priority: 2, areas: ['store'], updated_at: now - 90_000, attention: null },
        { id: 't-app-4', title: 'Approved queued', status: 'approved', priority: 2, areas: ['mobile'], updated_at: now - 60_000, attention: null },
        ...Array.from({ length: 6 }, (_, i) => ({
          id: `t-ip-${i + 1}`, title: `Active stream ${i + 1}`, status: 'in_progress', priority: 2,
          dispatched_worker: `agent:worker-${i + 1}`, active_form: `Step ${i + 1} running`,
          areas: [i % 2 === 0 ? 'ui' : 'swarm'], updated_at: now - (i + 2) * 60_000, attention: null,
        })),
        { id: 't-todo-1', title: 'Queued ready leaf', status: 'todo', priority: 1, areas: ['mobile'], updated_at: now - 50_000, attention: null },
      ];
      if (emptyNeedsYou) return base;
      return [
        { id: 't-dec', title: 'Choose drawer default', status: 'in_progress', priority: 1, version: 2, areas: ['ui'], unblocks_count: 3, updated_at: now - 300_000, waiting_on: [{ kind: 'human', target: 'human:alice', since_ms: now - 300_000 }], attention_reason: 'decision', attention: { reason: 'decision', ask: 'Keep drawer docked above 1120px?', unblocks_count: 3, since_ms: now - 300_000, inline_actions: ['decide', 'defer'] }, change: { pending_change: 'chg-10', state: 'draft', diff_stat: { additions: 88, deletions: 14, files: 3 }, conflict_files: [] } },
        { id: 't-rev', title: 'Sign off Explore UX', status: 'in_review', priority: 1, version: 3, areas: ['ui'], updated_at: now - 240_000, review: { reviewers: ['human:alice'], round: 2, approvals: 0, required_approvals: 1 }, change: { pending_change: 'chg-11', state: 'in review', diff_stat: { additions: 42, deletions: 7, files: 2 }, conflict_files: [] }, waiting_on: [{ kind: 'human', target: 'human:alice', since_ms: now - 240_000 }], attention_reason: 'review', attention: { reason: 'review', ask: 'Approve compact mini-DAG layout', unblocks_count: 0, since_ms: now - 240_000, inline_actions: ['approve', 'decide', 'defer'] } },
        { id: 't-stall', title: 'Peeled API patch', status: 'in_progress', priority: 2, version: 1, areas: ['ui'], updated_at: now - 600_000, change: { peel_count: 2, conflict_files: ['ui/src/api.rs'] }, attention_reason: 'stalled', attention: { reason: 'stalled', ask: 'peeled 2x · ui/src/api.rs', unblocks_count: 1, since_ms: now - 600_000, stall_kind: 'conflict_peeled', inline_actions: ['decide', 'defer'] } },
        ...base,
      ];
    };
    const doneRows = [
      { id: 'task-162', parent_id: 'ws-nav', title: 'Clickable agent links', status: 'done', priority: 1, areas: ['store'], completed_at_ms: now - 600_000, updated_at: now - 600_000, change: { submitted_change: 'chg-162', conflict_files: [] }, attention: null },
      { id: 'task-169', parent_id: 'ws-nav', title: 'Markdown rendering', status: 'done', priority: 1, areas: ['store'], depends_on: ['task-162'], completed_at_ms: now - 3_600_000, updated_at: now - 3_600_000, change: { submitted_change: 'chg-169', conflict_files: [] }, attention: null },
      { id: 't-done-solo', title: 'Old completed leaf', status: 'done', priority: 2, areas: ['mobile'], completed_at_ms: now - 3 * 86_400_000, updated_at: now - 3 * 86_400_000, attention: null },
    ];

    server = createServer((req, res) => {
      const u = new URL(req.url ?? '/', 'http://127.0.0.1');
      const path = u.pathname;
      const json = (code: number, body: unknown) => { res.writeHead(code, { 'content-type': MIME['.json'], 'cache-control': 'no-store' }); res.end(JSON.stringify(body)); };
      if (path === '/') { res.writeHead(200, { 'content-type': MIME['.html'] }); res.end(HTML); return; }
      if (path === '/api/tasks/summary') {
        const ny = emptyNeedsYou ? { total: 0, decision: 0, review: 0, triage: 0, stalled: 0 } : { total: 4, decision: 1, review: 1, triage: 1, stalled: 1 };
        return json(200, {
          ok: true, store_id: 'default', preset: 'in_progress', count: 7, default_tab: 'global',
          needs_you_counts: ny, running_count: emptyNeedsYou ? 8 : 11,
          done_30m_count: 1, done_24h_count: 2,
          stage_counts: { blocked: 1, in_progress: emptyNeedsYou ? 7 : 9, in_review: emptyNeedsYou ? 1 : 2, approved: 4, todo: 1, done: 3 },
          merge_train: mergeTrain,
        });
      }
      if (path === '/api/tasks' && req.method === 'GET') {
        if (u.searchParams.get('status') === 'done') {
          doneFetches += 1;
          return json(200, { ok: true, store_id: 'default', tasks: doneRows, total: doneRows.length, next_cursor_ts: null, next_cursor_id: null, proposals: [] });
        }
        const isExplore = u.searchParams.get('view') === 'explore';
        const rows = isExplore ? [...buildActive(), ...doneRows] : buildActive();
        const proposals = emptyNeedsYou ? [] : [{ id: 'prop-1', title: 'Group store tasks', rule: 'area', score: 0.8, area: 'store', member_ids: ['t-app-2'], members: [{ id: 't-app-2', exists: true, title: 'Approved 2', status: 'approved' }], updated_at: now - 100_000, node_version: 1 }];
        return json(200, { ok: true, store_id: 'default', tasks: rows, total: rows.length, next_cursor_ts: null, next_cursor_id: null, proposals, triage_items: mockTriageItems, default_defer_ms: 14_400_000, merge_train: mergeTrain, dag_epoch: 1 });
      }
      if ((req.method === 'PATCH' || req.method === 'POST') && (path.startsWith('/api/tasks/') || path.startsWith('/api/flywheel/triage/'))) {
        let raw = '';
        req.on('data', (c: Buffer) => { raw += c.toString('utf8'); });
        req.on('end', () => {
          mutations.push({ method: req.method!, path, body: raw ? JSON.parse(raw) : {} });
          if (holdStallPatch && path === '/api/tasks/t-stall') {
            releaseStallPatch = () => json(200, { ok: true, store_id: 'default', node_version: 2 });
            return;
          }
          json(200, { ok: true });
        });
        return;
      }
      if (path.startsWith('/api/tasks/')) {
        const id = decodeURIComponent(path.slice('/api/tasks/'.length));
        const found = [...buildActive(), ...doneRows].find((t) => t.id === id);
        if (!found) return json(404, { ok: false, error: 'not found' });
        return json(200, {
          ok: true, store_id: 'default', task: found,
          ancestors: found.parent_id ? [{ id: 'ws-nav', title: 'Tasks Navigation', status: 'in_progress' }] : [],
          children: [],
          unblocks: id === 't-dec' ? [{ id: 'task-183', exists: true, title: 'Build Global and Explore UI', status: 'in_progress' }] : [],
          relates_to: [],
          readiness: { ready: true, unblocks_count: id === 't-dec' ? 3 : 0 },
          reviews: [],
          thread_id: 'th-1',
          thread: [{ id: 'm-1', author: 'agent:lead', body: 'Should we dock above 1120px?', thread_id: 'th-1', node_id: id, waiting_on: [], created_at: now - 120_000 }],
          timeline: [],
        });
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
    userDataDir = resolve(process.env['SWARM_TMP_ROOT'] || '/tmp', `tasks-views-cdp-${process.pid}-${Date.now()}`);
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

  it('renders Global 4 buckets, batch pill, Done rollup, Explore mini-DAG, <imp-drawer>, keyboard nav, and mobile geometry', async () => {
    const checkGeom = async (tag: string, mobile: boolean) => {
      const g = await evalJs<{ docOv: number; scOv: number; small: string[]; rawSelects: number }>(`(() => {
        const sc = document.querySelector('#pane-tasks .imp-tasks-scroll');
        const small = [];
        if (${mobile}) {
          const sels = '.imp-tasks-batch-pill, .imp-tasks-done-summary, .imp-tasks-ws-head, .imp-tasks-dag-node, .imp-tasks-toggle-btn, .imp-tasks-options-row > imp-button';
          for (const el of document.querySelectorAll(sels)) {
            const r = el.getBoundingClientRect();
            if (r.width === 0 && r.height === 0) continue;
            if (r.height < 43.5 || r.width < 43.5) small.push(el.className + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
          }
        }
        return {
          docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          scOv: sc ? sc.scrollWidth - sc.clientWidth : 0,
          small,
          rawSelects: document.querySelectorAll('#pane-tasks select, #pane-task-detail select').length,
        };
      })()`);
      assert.ok(g.docOv <= 0, `${tag} doc overflow=${g.docOv}`);
      assert.ok(g.scOv <= 0, `${tag} scroll overflow=${g.scOv}`);
      assert.deepEqual(g.small, [], `${tag} touch targets < 44px`);
      assert.equal(g.rawSelects, 0, `${tag} zero raw <select>`);
    };

    // 1. Desktop 1440x900: legacy ?tab=attention redirects to global; strictly 2 tabs (Global | Explore).
    await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await send('Page.navigate', { url: `${origin}/?tab=attention` });
    await waitFor(`Boolean(document.querySelector('[data-bucket="stalled"]'))`, '4 Needs You buckets');

    const snap = await evalJs<{
      tabs: string[]; tabParam: string; buckets: string[]; blast: string;
      autoInNy: boolean; ipNote: string; revRound: string; batchText: string;
      batchRows: number; doneText: string; doneOpen: boolean;
    }>(`(() => ({
      tabs: [...document.querySelectorAll('#tb-tabs button')].map((b) => b.textContent),
      tabParam: window.__t183.getParams().tab,
      buckets: [...document.querySelectorAll('[data-bucket]')].map((b) => b.dataset.bucket),
      blast: document.querySelector('[data-task-id="t-dec"] [data-part="blast-radius"]')?.textContent ?? '',
      autoInNy: Boolean(document.querySelector('[data-part="needs-you"] [data-task-id="t-rev-auto"]')),
      ipNote: document.querySelector('[data-stage="in_progress"] .imp-tasks-stage-note')?.textContent ?? '',
      revRound: document.querySelector('[data-task-id="t-rev-auto"] [data-part="review-round"]')?.textContent ?? '',
      batchText: document.querySelector('.imp-tasks-batch-pill')?.textContent ?? '',
      batchRows: document.querySelectorAll('[data-stage="approved"] article').length,
      doneText: document.querySelector('.imp-tasks-done-summary')?.textContent ?? '',
      doneOpen: Boolean(document.querySelector('details.imp-tasks-achieved')?.open),
    }))()`);
    assert.deepEqual(snap.tabs, ['Global', 'Explore']);
    assert.equal(snap.tabParam, 'global');
    assert.deepEqual(snap.buckets, ['decision', 'review', 'triage', 'stalled']);
    assert.equal(snap.blast, 'unblocks 3 tasks');
    assert.equal(snap.autoInNy, false, 'autonomous reviewer wait excluded from Needs You');
    assert.equal(snap.ipNote, '· 2 in Needs You');
    assert.equal(snap.revRound, 'r2');
    assert.ok(snap.batchText.includes('batch:83 · 3 assembling/verifying · +1 queued'), snap.batchText);
    assert.equal(snap.batchRows, 0, 'batch starts collapsed');
    assert.equal(snap.doneText, '1 landed (30m) · 2 (24h) — expand');
    assert.equal(snap.doneOpen, false);
    assert.equal(doneFetches, 0, 'zero done rows fetched on initial load');
    const stallAndChip = await evalJs<{
      stallHeadline: string;
      stallActions: string[];
      chipDisplay: string;
      chipOverflow: string;
      chipStartClipped: boolean;
      chipTruncated: boolean;
    }>(`(() => {
      const sc = document.querySelector('[data-task-id="t-stall"]');
      const chip = document.querySelector('[data-task-id="task-183"] .imp-tasks-ws-chip');
      const cs = chip ? getComputedStyle(chip) : null;
      let chipStartClipped = true;
      if (chip && chip.firstChild) {
        const r = document.createRange();
        r.setStart(chip.firstChild, 0);
        r.setEnd(chip.firstChild, 1);
        chipStartClipped = r.getBoundingClientRect().left < chip.getBoundingClientRect().left - 0.5;
      }
      return {
        stallHeadline: sc?.querySelector('[data-part="stall-headline"]')?.textContent ?? '',
        stallActions: [...(sc?.querySelectorAll('.imp-tasks-options-row imp-button') ?? [])].map((b) => b.textContent.trim()),
        chipDisplay: cs?.display ?? '',
        chipOverflow: cs?.textOverflow ?? '',
        chipStartClipped,
        chipTruncated: Boolean(chip && chip.scrollWidth > chip.clientWidth),
      };
    })()`);
    assert.ok(stallAndChip.stallHeadline.includes('Pulled from merge train 2 times'), stallAndChip.stallHeadline);
    assert.deepEqual(stallAndChip.stallActions, ['Retry', 'Details', 'Park', 'Defer 4h']);
    assert.ok(
      stallAndChip.chipDisplay === 'block' || stallAndChip.chipDisplay === 'inline-block',
      `expected block/inline-block (not flex) for ellipsis, got ${stallAndChip.chipDisplay}`,
    );
    assert.equal(stallAndChip.chipOverflow, 'ellipsis');
    assert.equal(stallAndChip.chipTruncated, true, 'long workstream chip overflows to ellipsis');
    assert.equal(stallAndChip.chipStartClipped, false, 'workstream chip starts at leading edge, never center-clipped');
    await checkGeom('global-1440', false);

    // 2. Expand batch pill & lazy-load Done rollup.
    await evalJs(`document.querySelector('.imp-tasks-batch-pill').click()`);
    assert.equal(await evalJs<number>(`document.querySelectorAll('[data-stage="approved"] article').length`), 4);
    await evalJs(`document.querySelector('.imp-tasks-done-summary').click()`);
    await waitFor(`document.querySelectorAll('details.imp-tasks-achieved article').length === 3`, 'done lazy loaded');
    assert.ok(doneFetches >= 1);

    // 3. Keyboard: j/k, Enter opens <imp-drawer> (change/diff, typed edges, thread), Escape restores focus & scroll, / opens search, 3 unbound.
    await evalJs(`document.activeElement?.blur()`);
    await pressKey('j', 'KeyJ');
    assert.equal(await evalJs<string>(`document.querySelector('[data-cursor="true"]')?.dataset.navKey ?? ''`), 'task:t-dec');
    await pressKey('j', 'KeyJ');
    assert.equal(await evalJs<string>(`document.querySelector('[data-cursor="true"]')?.dataset.navKey ?? ''`), 'task:t-rev');
    await pressKey('k', 'KeyK');
    assert.equal(await evalJs<string>(`document.querySelector('[data-cursor="true"]')?.dataset.navKey ?? ''`), 'task:t-dec');
    await evalJs(`document.querySelector('#pane-tasks .imp-tasks-scroll').scrollTop = 260`);
    await pressKey('Enter', 'Enter');
    await waitFor(`Boolean(document.querySelector('#pane-task-detail imp-drawer[side="end"] .imp-tasks-change-card') && document.querySelector('#pane-task-detail .imp-tasks-thread-msg'))`, 'drawer loaded');
    assert.equal(await evalJs<boolean>(`document.querySelector('#pane-task-detail').textContent.includes('Should we dock above 1120px?')`), true);
    assert.equal(await evalJs<boolean>(`document.querySelector('#pane-task-detail').textContent.includes('Build Global and Explore UI')`), true);

    // Typing `2` or `/` inside a visible drawer text input must NOT trigger shortcuts; IME/modifier chords & open dialogs are also ignored.
    const focusedTag = await evalJs<string>(`(() => {
      const inp = document.querySelector('#pane-task-detail input[type="text"]');
      inp?.focus();
      return document.activeElement?.tagName + ':' + (document.activeElement?.getAttribute('type') ?? '');
    })()`);
    assert.equal(focusedTag, 'INPUT:text');
    await pressKey('2', 'Digit2');
    await pressKey('/', 'Slash');
    assert.equal(await evalJs<string>(`window.__t183.board.getActiveTab()`), 'global');
    assert.equal(await evalJs<number>(`window.__t183.searchOpens.length`), 0);
    await evalJs(`document.activeElement?.blur()`);
    await evalJs(`
      document.dispatchEvent(new KeyboardEvent('keydown', { key: '2', code: 'Digit2', isComposing: true, bubbles: true, cancelable: true }));
      document.dispatchEvent(new KeyboardEvent('keydown', { key: '2', code: 'Digit2', ctrlKey: true, bubbles: true, cancelable: true }));
      document.dispatchEvent(new KeyboardEvent('keydown', { key: '2', code: 'Digit2', metaKey: true, bubbles: true, cancelable: true }));
    `);
    assert.equal(await evalJs<string>(`window.__t183.board.getActiveTab()`), 'global');
    await pressKey('Escape', 'Escape');
    await waitFor(`document.querySelector('#pane-task-detail').hidden === true`, 'drawer closed');
    await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
    assert.equal(await evalJs<number>(`Math.round(document.querySelector('#pane-tasks .imp-tasks-scroll').scrollTop)`), 260);
    assert.equal(await evalJs<string>(`document.activeElement?.dataset?.navKey ?? ''`), 'task:t-dec');

    await pressKey('/', 'Slash');
    assert.equal(await evalJs<number>(`window.__t183.searchOpens.length`), 1);
    await pressKey('3', 'Digit3');
    assert.equal(await evalJs<string>(`window.__t183.board.getActiveTab()`), 'global', 'key 3 is unbound');

    // 4. Inline Reply toggles in place, 1-tap stalled Retry locks only its own card (no click-through), and concurrent Approve succeeds.
    holdStallPatch = true;
    const decideSnap = await evalJs<{
      sameStall: boolean; sameDec: boolean; sameProp: boolean; cleared: number;
      expanded: string | null; collapsed: string | null; tapCard: string; tapBtn: string;
      retryLoading: boolean; retryDisabled: boolean; inspectDisabled: boolean;
      stallDisabled: string[]; otherDisabled: number;
      deferPt: { x: number; y: number };
    }>(`(() => {
      const content = document.querySelector('#pane-tasks .imp-tasks-content');
      const stall = document.querySelector('[data-task-id="t-stall"]');
      const dec = document.querySelector('[data-task-id="t-dec"]');
      const prop = document.querySelector('[data-proposal-id="prop-1"]');
      let cleared = 0;
      const mo = new MutationObserver(() => {});
      mo.observe(content, { childList: true });
      const decideBtn = dec.querySelector('imp-button[data-action="decide"]');
      decideBtn.click();
      const expanded = decideBtn.getAttribute('aria-expanded');
      decideBtn.click();
      const collapsed = decideBtn.getAttribute('aria-expanded');
      stall.scrollIntoView({ block: 'center' });
      const retryBtn = stall.querySelector('imp-button[data-action="retry"]');
      retryBtn.click();
      for (const r of mo.takeRecords()) if (r.removedNodes.length > 0) cleared += 1;
      mo.disconnect();
      const deferBtn = stall.querySelector('imp-button[data-action="defer"]');
      const inspectBtn = stall.querySelector('imp-button[data-action="inspect"]');
      const dr = deferBtn.getBoundingClientRect();
      const others = [...document.querySelectorAll('[data-part="needs-you"] imp-button')].filter((b) => !stall.contains(b));
      return {
        sameStall: stall === document.querySelector('[data-task-id="t-stall"]'),
        sameDec: dec === document.querySelector('[data-task-id="t-dec"]'),
        sameProp: prop === document.querySelector('[data-proposal-id="prop-1"]'),
        cleared,
        expanded,
        collapsed,
        tapCard: getComputedStyle(stall).webkitTapHighlightColor,
        tapBtn: getComputedStyle(retryBtn).webkitTapHighlightColor,
        retryLoading: retryBtn.hasAttribute('loading'),
        retryDisabled: retryBtn.hasAttribute('disabled'),
        inspectDisabled: inspectBtn.hasAttribute('disabled'),
        stallDisabled: [...stall.querySelectorAll('imp-button[disabled]')].map((b) => b.textContent.trim()).sort(),
        otherDisabled: others.filter((b) => b.hasAttribute('disabled') || b.hasAttribute('loading')).length,
        deferPt: { x: dr.left + dr.width / 2, y: dr.top + dr.height / 2 },
      };
    })()`);
    assert.equal(decideSnap.sameStall, true);
    assert.equal(decideSnap.sameDec, true);
    assert.equal(decideSnap.sameProp, true);
    assert.equal(decideSnap.cleared, 0, 'Reply toggle + Retry must not wipe contentEl');
    assert.equal(decideSnap.expanded, 'true');
    assert.equal(decideSnap.collapsed, 'false');
    assert.equal(decideSnap.tapCard, 'rgba(0, 0, 0, 0)');
    assert.equal(decideSnap.tapBtn, 'rgba(0, 0, 0, 0)');
    assert.equal(decideSnap.retryLoading, true);
    assert.equal(decideSnap.retryDisabled, false);
    assert.equal(decideSnap.inspectDisabled, false);
    assert.deepEqual(decideSnap.stallDisabled, ['Defer 4h', 'Park']);
    assert.equal(decideSnap.otherDisabled, 0, 'sibling Needs You cards stay unlocked');

    // Real pointer click on disabled Defer must not fall through to open the task drawer.
    await send('Input.dispatchMouseEvent', { type: 'mousePressed', x: decideSnap.deferPt.x, y: decideSnap.deferPt.y, button: 'left', clickCount: 1 });
    await send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: decideSnap.deferPt.x, y: decideSnap.deferPt.y, button: 'left', clickCount: 1 });
    await evalJs(`new Promise((r) => requestAnimationFrame(r))`);
    assert.equal(await evalJs<boolean>(`document.querySelector('#pane-task-detail').hidden`), true, 'disabled button click must not open drawer');

    // Wait for held t-stall PATCH, trigger refresh, and confirm concurrent inline Approve on t-rev still works.
    for (let i = 0; i < 30 && !releaseStallPatch; i += 1) await new Promise((r) => setTimeout(r, 20));
    assert.ok(releaseStallPatch, 't-stall Retry PATCH reached server');
    await evalJs(`window.__t183.board.refresh()`);
    assert.equal(
      await evalJs<number>(`(() => { const s = document.querySelector('[data-task-id="t-stall"]'); return [...document.querySelectorAll('[data-part="needs-you"] imp-button')].filter((b) => !s.contains(b) && b.hasAttribute('disabled')).length; })()`),
      0,
      'mid-flight refresh must not disable sibling cards',
    );
    await evalJs(`[...document.querySelectorAll('[data-task-id="t-rev"] imp-button')].find((b) => b.textContent.trim() === 'Approve').click()`);
    for (let i = 0; i < 30 && !mutations.some((m) => m.path === '/api/tasks/t-rev'); i += 1) await new Promise((r) => setTimeout(r, 20));
    const approveMut = mutations.find((m) => m.path === '/api/tasks/t-rev');
    assert.equal(approveMut?.body['verdict'], 'approve');
    const retryMut = mutations.find((m) => m.path === '/api/tasks/t-stall');
    assert.deepEqual(retryMut?.body['remove_tags'], ['parked', 'circuit-open']);
    assert.equal(retryMut?.body['parked_reason'], '');

    holdStallPatch = false;
    (releaseStallPatch as () => void)();
    releaseStallPatch = null;
    await waitFor(`!document.querySelector('[data-task-id="t-stall"] imp-button[loading]') && !document.querySelector('[data-task-id="t-stall"] [data-part="decide-panel"]')`, 't-stall Retry settled');
    assert.equal(await evalJs<number>(`document.querySelectorAll('[data-part="needs-you"] imp-button[disabled]').length`), 0);

    // 5. Mobile 443x862 & 375x812 Global geometry + mobile drawer scroll restoration across display:none.
    for (const [w, h] of [[443, 862], [375, 812]] as const) {
      await send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 2, mobile: true });
      await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
      await checkGeom(`global-${w}`, true);
    }
    await evalJs(`const sc = document.querySelector('#pane-tasks .imp-tasks-scroll'); sc.scrollTop = 320; document.querySelector('[data-task-id="t-dec"]').click();`);
    await waitFor(`Boolean(document.querySelector('#pane-task-detail .imp-tasks-detail-title'))`, 'mobile drawer open');
    assert.equal(await evalJs<string>(`getComputedStyle(document.querySelector('#pane-tasks')).display`), 'none');
    await pressKey('Escape', 'Escape');
    await waitFor(`document.querySelector('#pane-task-detail').hidden === true`, 'mobile drawer closed');
    await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
    assert.equal(await evalJs<number>(`Math.round(document.querySelector('#pane-tasks .imp-tasks-scroll').scrollTop)`), 320);

    // 6. Key `2` -> Explore: workstream card, 2/4 done, mini-DAG chain task-162 ✓ -> task-169 ✓ -> task-183, facets, Show completed.
    await pressKey('2', 'Digit2');
    await waitFor(`Boolean(document.querySelector('[data-workstream-id="ws-nav"]'))`, 'explore loaded');
    await evalJs(`document.querySelector('[data-workstream-id="ws-nav"] .imp-tasks-ws-head').click()`);
    await waitFor(`Boolean(document.querySelector('[data-workstream-id="ws-nav"] .imp-tasks-dag-chain'))`, 'mini-DAG expanded');
    const expSnap = await evalJs<{ stats: string; chain: string[]; facets: string[]; toggle: string }>(`(() => ({
      stats: document.querySelector('[data-workstream-id="ws-nav"] .imp-tasks-rollup-stats')?.textContent ?? '',
      chain: [...document.querySelectorAll('[data-workstream-id="ws-nav"] .imp-tasks-dag-chain .imp-tasks-dag-node-head')].map((n) => n.textContent),
      facets: [...document.querySelectorAll('.imp-tasks-explore-facets imp-select')].map((s) => s.dataset.facet),
      toggle: document.querySelector('[data-action="toggle-completed"]')?.textContent ?? '',
    }))()`);
    assert.equal(expSnap.stats, '2/4 done');
    assert.equal(expSnap.chain[0], 'task-162 ✓');
    assert.equal(expSnap.chain[1], 'task-169 ✓');
    assert.ok(expSnap.chain[2]?.includes('task-183'));
    assert.deepEqual(expSnap.facets, ['area', 'reason', 'owner']);
    assert.equal(expSnap.toggle, 'Show completed (1)');
    await checkGeom('explore-375', true);

    await send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
    await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
    await checkGeom('explore-443', true);

    await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
    await checkGeom('explore-1440', false);

    // Toggle Show completed and switch back to Global via `1` with empty Needs You strip.
    await evalJs(`document.querySelector('[data-action="toggle-completed"]').click()`);
    await waitFor(`Boolean(document.querySelector('[data-workstream-id="standalone-completed"]'))`, 'completed shown');
    emptyNeedsYou = true;
    await pressKey('1', 'Digit1');
    await waitFor(`Boolean(document.querySelector('[data-part="needs-you-empty"]'))`, 'empty strip');
    assert.equal(
      await evalJs<string>(`document.querySelector('[data-part="needs-you-empty"]').textContent`),
      'Nothing needs you — 8 running, 4 in merge train',
    );
    assert.equal(await evalJs<number>(`document.querySelectorAll('[data-bucket]').length`), 0);
    assert.equal(await evalJs<string | undefined>(`window.__t183.getParams().filter`), undefined, 'Explore filter isolated from Global');
    // Returning to Explore via `2` restores its persisted `completed` filter.
    await pressKey('2', 'Digit2');
    await waitFor(`window.__t183.getParams().filter === 'completed'`, 'Explore filter restored');
    assert.deepEqual(errors, []);
  });

  it('renders expandable triage context cards with 0px overflow and >=44px mobile touch targets', async () => {
    emptyNeedsYou = true;
    errors.length = 0;
    mutations.length = 0;
    const now = Date.now();
    mockTriageItems = [
      {
        id: 'fw-t-land',
        title: '[health:runtime-efficiency/EFF-LAND-01] 3 error findings in 1 source: Landing stage promote',
        ask: 'Promote p90=261.2m (> 45m, p50=54.5m, N=86)',
        source: 'health:runtime-efficiency',
        kind: 'health_finding',
        author: 'health:runtime-efficiency',
        trusted: true,
        priority: 1,
        areas: ['flywheel'],
        action_path: '/api/flywheel/triage/fw-t-land',
        expected_revision: 'rev-land-1',
        updated_at: now - 8 * 3_600_000,
        context: {
          kind_label: 'Health check',
          source_label: 'Runtime Efficiency',
          source_description: 'Zero-LLM audit of recent Store telemetry covering KV-cache reuse, token waste, landing time, and provider quota balance.',
          automated: true,
          blocks_landing: false,
          rule_id: 'EFF-LAND-01',
          rule_label: 'Landing time',
          severity: 'error',
          headline: '3 landing stages over p90 target',
          summary: "Landing stage 'promote' p90=261.2m (> 45m, p50=54.5m, N=86)",
          why_it_matters: 'Slow tail stages (p90 = slowest 10% of tasks) delay changes reaching main and keep work queued longer.',
          scope_label: 'Recent task history (store.db:tasks)',
          finding_count: 3,
          occurrence: 1,
          findings: [
            { summary: "Landing stage 'promote' p90=261.2m (> 45m, p50=54.5m, N=86)", detail: 'window=24h stage=promote est_p90_savings=216.2m/task' },
            { summary: "Landing stage 'queue' p90=118.5m (> 45m, p50=0.2m, N=89)", detail: 'window=24h stage=queue est_p90_savings=73.5m/task' },
            { summary: "Landing stage 'work' p90=195.6m (> 90m, p50=42.6m, N=96)", detail: 'window=24h stage=work est_p90_savings=105.6m/task' },
          ],
          file_scopes: ['store.db:tasks'],
          related_tasks: [{ id: 'task-183', exists: true, title: 'Build Global and Explore UI', status: 'in_progress' }],
          related_links: [{ label: 'Flywheel health', view: 'flywheel', plugin: 'flywheel' }],
          last_seen_at: now - 2 * 3_600_000,
          accept_hint: 'Creates a P1 task in imp::flywheel for a worker to investigate and fix.',
          reject_hint: 'Closes this occurrence without creating a task (a new card opens if it clears and returns).',
        },
      },
      {
        id: 'fw-t-prov',
        title: '[health:runtime-efficiency/EFF-PROV-01] Model slot-a concentrates 497.3% of alpha input',
        ask: 'Model slot-a concentrates 497.3% of alpha input',
        source: 'health:runtime-efficiency',
        kind: 'health_finding',
        author: 'health:runtime-efficiency',
        trusted: true,
        priority: 1,
        areas: ['models'],
        action_path: '/api/flywheel/triage/fw-t-prov',
        expected_revision: 'rev-prov-1',
        updated_at: now - 2 * 3_600_000,
        context: {
          kind_label: 'Health check',
          source_label: 'Runtime Efficiency',
          automated: true,
          blocks_landing: false,
          rule_id: 'EFF-PROV-01',
          rule_label: 'Provider balance',
          severity: 'error',
          headline: "Model 'slot-a' concentrates 497.3% of alpha input (32594 calls) while 15 sibling(s) sit <10% used",
          why_it_matters: 'Concentrating traffic on one model risks rate limits and quota exhaustion while healthy sibling models sit idle.',
          caveat: 'Reported share exceeds 100% because an older audit summed one model across providers; re-run Runtime Efficiency before accepting.',
          recommendation: 'Spread task assignments across healthy sibling slots/buckets.',
          scope_label: 'Model catalog & usage telemetry',
          finding_count: 1,
          occurrence: 1,
          detail: 'top_model=slot-a input=11039563791/2220091586 (497.3% of alpha)',
          related_links: [
            { label: 'Quota & models', view: 'quota', plugin: 'models' },
            { label: 'Flywheel health', view: 'flywheel', plugin: 'flywheel' },
          ],
        },
      },
    ];

    const checkTriageGeom = async (tag: string, mobile: boolean) => {
      const g = await evalJs<{ docOv: number; scOv: number; small: string[]; actionRows: number }>(`(() => {
        const sc = document.querySelector('#pane-tasks .imp-tasks-scroll');
        const small = [];
        if (${mobile}) {
          const sels = '.imp-tasks-triage-card [data-part="triage-toggle"], .imp-tasks-triage-actions > imp-button, .imp-tasks-triage-chip, .imp-tasks-triage-task-row';
          for (const el of document.querySelectorAll(sels)) {
            const r = el.getBoundingClientRect();
            if (r.width === 0 && r.height === 0) continue;
            if (r.height < 43.5 || r.width < 43.5) small.push((el.getAttribute('data-part') || el.className) + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
          }
        }
        const tops = new Set([...document.querySelectorAll('[data-triage-id="fw-t-land"] .imp-tasks-triage-actions > imp-button')].map((b) => Math.round(b.getBoundingClientRect().top)));
        return {
          docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          scOv: sc ? sc.scrollWidth - sc.clientWidth : 0,
          small,
          actionRows: tops.size,
        };
      })()`);
      assert.ok(g.docOv <= 0, `${tag} doc overflow=${g.docOv}`);
      assert.ok(g.scOv <= 0, `${tag} scroll overflow=${g.scOv}`);
      assert.deepEqual(g.small, [], `${tag} touch targets < 44px`);
      assert.equal(g.actionRows, 1, `${tag} triage action buttons stay on one row`);
    };

    try {
      await send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
      await send('Page.navigate', { url: `${origin}/?tab=global` });
      await waitFor(`Boolean(document.querySelector('[data-triage-id="fw-t-land"]'))`, 'triage card');

      const collapsed = await evalJs<{ headline: string; why: string; hasDetails: boolean; hint: string }>(`(() => ({
        headline: document.querySelector('[data-triage-id="fw-t-land"] [data-part="triage-headline"]')?.textContent ?? '',
        why: document.querySelector('[data-triage-id="fw-t-land"] [data-part="triage-why"]')?.textContent ?? '',
        hasDetails: Boolean(document.querySelector('[data-triage-id="fw-t-land"] [data-part="triage-details"]')),
        hint: document.querySelector('[data-part="triage-hint"]')?.textContent ?? '',
      }))()`);
      assert.equal(collapsed.headline, '3 landing stages over p90 target');
      assert.ok(collapsed.why.includes('slowest 10%'));
      assert.equal(collapsed.hasDetails, false);
      assert.ok(collapsed.hint.includes('4h'));
      await checkTriageGeom('triage-collapsed-443', true);

      // Keyboard j + Enter expands the triage card; selecting text inside details does not collapse it.
      await evalJs(`document.activeElement?.blur()`);
      await pressKey('j', 'KeyJ');
      await pressKey('Enter', 'Enter');
      await waitFor(`Boolean(document.querySelector('[data-triage-id="fw-t-land"] [data-part="triage-details"]'))`, 'triage expanded');
      await evalJs(`(() => {
        const det = document.querySelector('[data-triage-id="fw-t-land"] [data-part="triage-details"]');
        const r = document.createRange();
        r.selectNodeContents(det.firstElementChild);
        const sel = window.getSelection();
        sel.removeAllRanges();
        sel.addRange(r);
        det.click();
      })()`);
      assert.equal(await evalJs<boolean>(`Boolean(document.querySelector('[data-triage-id="fw-t-land"] [data-part="triage-details"]'))`), true, 'text selection does not collapse');
      await evalJs(`window.getSelection()?.removeAllRanges()`);

      await checkTriageGeom('triage-expanded-443', true);
      await send('Emulation.setDeviceMetricsOverride', { width: 375, height: 812, deviceScaleFactor: 2, mobile: true });
      await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
      await checkTriageGeom('triage-expanded-375', true);
      await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
      await checkTriageGeom('triage-expanded-1440', false);

      // Clicking related task opens the drawer; clicking Defer posts expected_revision + defer_until_ms.
      await evalJs(`document.querySelector('[data-triage-id="fw-t-land"] [data-task-link="task-183"]').click()`);
      await waitFor(`Boolean(document.querySelector('#pane-task-detail .imp-tasks-detail-title'))`, 'related task drawer');
      await evalJs(`document.querySelector('[data-triage-id="fw-t-land"] [data-action="defer"]').click()`);
      for (let i = 0; i < 30 && mutations.length === 0; i += 1) await new Promise((r) => setTimeout(r, 20));
      assert.equal(mutations[0]?.path, '/api/flywheel/triage/fw-t-land');
      assert.equal(mutations[0]?.body['action'], 'defer');
      assert.equal(mutations[0]?.body['expected_revision'], 'rev-land-1');
      assert.equal(typeof mutations[0]?.body['defer_until_ms'], 'number');
      assert.deepEqual(errors, []);
    } finally {
      mockTriageItems = [];
      emptyNeedsYou = false;
    }
  });
});
