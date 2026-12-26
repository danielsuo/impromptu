// Headless Chrome CDP test for Tasks 2-tab Global | Explore, typed Needs You, merge-train batch pill,
// Done 30m/24h rollup, workstream Typed-Edge mini-DAG, list-detail <imp-drawer>, and keyboard nav (task-183).
import assert from 'node:assert/strict';
import { type ChildProcess, execFileSync, spawn } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { dirname, extname, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import {
  auditDisclosureRoundtrip,
  dispatchKey,
  dispatchPointerTap,
  formatRoundtripReport,
} from '../../../../ui/tests/interaction_roundtrip.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..', '..', '..');
const TASKS_SHORTCUTS = JSON.parse(
  execFileSync(
    'python3',
    ['-c', 'import json,sys,tomllib; print(json.dumps(tomllib.loads(open(sys.argv[1]).read()).get("ui",{}).get("shortcuts",[])))', resolve(REPO_ROOT, 'plugins/tasks/plugin.toml')],
    { encoding: 'utf8' },
  ),
) as Array<Record<string, unknown>>;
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
  if (clean.startsWith('/core/host/')) return resolve(REPO_ROOT, 'ui/core/host/dist', `${clean.slice(11).replace(/\.js$/, '')}.js`);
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
<link rel="stylesheet" href="/components/skeleton.css" />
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
  #pane-tasks[hidden], #pane-task-detail[hidden] { display: none; }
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
const OrigRO = window.ResizeObserver;
const roActive = new Set();
let roCreated = 0;
window.ResizeObserver = class extends OrigRO {
  constructor(cb) { super(cb); roCreated += 1; }
  observe(t, o) { roActive.add(this); return super.observe(t, o); }
  disconnect() { roActive.delete(this); return super.disconnect(); }
};
import { createKeyEngine } from '/core/key.js';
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
const hostCmds = new Map();
const keyEngine = createKeyEngine({
  preset: 'minimal',
  target: document,
  signal: ac.signal,
  getDoor: (id) => hostCmds.get(id)?.door ?? 'read',
  onDispatch: (req) => {
    hostCmds.get(req.command)?.run(req.args ?? {}, { source: 'keyboard', target: req.target });
  },
});
keyEngine.setContext('view.id', params.view || 'tasks');
keyEngine.register(${JSON.stringify(TASKS_SHORTCUTS)}.filter((s) => s.chord).map((s) => ({
  chord: s.chord, command: s.command, when: s.when, layer: 'plugin',
})), { signal: ac.signal });
const registerCommand = (spec, sig) => {
  hostCmds.set(spec.id, spec);
  const off = () => { if (hostCmds.get(spec.id) === spec) hostCmds.delete(spec.id); };
  sig?.addEventListener('abort', off, { once: true });
  return off;
};
const navigate = (next, opts) => {
  navs.push({ next: { ...next }, replace: Boolean(opts?.replace) });
  const merged = { ...params, ...next };
  for (const [k, v] of Object.entries(merged)) {
    if (v === '' || (k === 'status' && v === 'all')) delete merged[k];
  }
  params = merged;
  keyEngine.setContext('view.id', params.view || 'tasks');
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
  keyEngine,
  registerCommand,
});
syncDetail();
window.__t183 = {
  ac,
  board,
  boardSlot,
  tasksPlugin,
  navs,
  searchOpens,
  roStats: () => ({ created: roCreated, active: roActive.size }),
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
  let mockInboxItems: Array<Record<string, unknown>> = [];
  let mockApprovals: Array<Record<string, unknown>> = [];
  let mockExtraTasks: Array<Record<string, unknown>> = [];
  let doneFetches = 0;
  let holdStallPatch = false;
  let releaseStallPatch: (() => void) | null = null;
  interface LargeFixture {
    active: Array<Record<string, unknown>>;
    done: Array<Record<string, unknown>>;
    triage: Array<Record<string, unknown>>;
    workstreams: Array<Record<string, unknown>>;
    mergeTrain: Record<string, unknown> | null;
    etag: string;
    allow304: boolean;
    notModifiedCount: number;
    holdDetailId: string | null;
    releaseDetail: (() => void) | null;
  }
  let largeFixture: LargeFixture | null = null;
  let holdMutationPaths = new Set<string>();
  const heldMutations: Array<{ path: string; body: Record<string, unknown>; reply: (code: number, body: unknown) => void }> = [];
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
        ...mockExtraTasks,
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
      const json = (code: number, body: unknown, extra?: Record<string, string>) => { res.writeHead(code, { 'content-type': MIME['.json'], 'cache-control': 'no-store', ...extra }); res.end(JSON.stringify(body)); };
      if (path === '/') { res.writeHead(200, { 'content-type': MIME['.html'] }); res.end(HTML); return; }
      if (path === '/s7b') { res.writeHead(200, { 'content-type': MIME['.html'] }); res.end(HTML.replace(/<script type="module">[\s\S]*<\/script>/, '<script type="module">window.__s7bBoot = true;</script>')); return; }
      if (largeFixture && (path === '/api/tasks/summary' || (path === '/api/tasks' && req.method === 'GET'))) {
        const lf = largeFixture;
        if (path === '/api/tasks/summary') {
          const sc = { blocked: 0, in_progress: 0, in_review: 0, approved: 0, todo: 0, done: lf.done.length };
          for (const t of lf.active) {
            const k = String(t['status']) as keyof typeof sc;
            if (k in sc) sc[k] += 1;
          }
          return json(200, {
            ok: true, store_id: 'default', preset: 'in_progress', count: sc.in_progress, default_tab: 'global',
            needs_you_counts: { total: lf.triage.length, decision: 0, review: 0, triage: lf.triage.length, stalled: 0 },
            running_count: sc.in_progress + sc.in_review, done_30m_count: 0, done_24h_count: lf.done.length,
            stage_counts: sc, merge_train: lf.mergeTrain,
          });
        }
        if (u.searchParams.get('status') === 'done') {
          doneFetches += 1;
          return json(200, { ok: true, store_id: 'default', tasks: lf.done, total: lf.done.length, next_cursor_ts: null, next_cursor_id: null, proposals: [] });
        }
        const isExplore = u.searchParams.get('view') === 'explore';
        if (!isExplore && lf.allow304 && req.headers['if-none-match'] === lf.etag) {
          lf.notModifiedCount += 1;
          res.writeHead(304, { etag: lf.etag, 'cache-control': 'no-store' });
          res.end();
          return;
        }
        return json(200, {
          ok: true, store_id: 'default', tasks: lf.active, total: lf.active.length,
          next_cursor_ts: null, next_cursor_id: null, proposals: [], triage_items: lf.triage,
          ...(isExplore ? { workstreams: lf.workstreams, completed_workstream_count: 0 } : {}),
          default_defer_ms: 14_400_000, merge_train: lf.mergeTrain, dag_epoch: 1,
        }, isExplore ? undefined : { etag: lf.etag });
      }
      if (path === '/api/tasks/pipeline' && req.method === 'GET') {
        return json(200, {
          window: u.searchParams.get('window') ?? '24h',
          source: 'all',
          executor: 'all',
          now_ms: now,
          warming: false,
          truncated: false,
          control_endpoint: '/api/tasks/pipeline/control',
          capabilities: { dispatch_control: true, train_control: false, swarm_enabled: true, flywheel_enabled: false, flywheel_running: false },
          summary: { active_wip: 0, queued: 0, ready: 0, working: 0, in_review: 0, approved: 0, submitted: 0, landed_in_window: 0, workers_active: 0, workers_max: null, reviewers_active: 0, cycle_sample_count: 0, median_cycle_ms: null, p90_cycle_ms: null },
          stages: [],
          lane_health: {
            circuit_breaker: { configured: true, state: 'closed', label: 'OK', parked_count: 0, parked_items: [], circuit_open: false, external_pause_active: false },
            submit_lane: { configured: false, controls_enabled: false, state: 'unconfigured', paused: false, queued: 0 },
            promote_lane: { configured: false, controls_enabled: false, state: 'unconfigured', paused: false, promoting: 0 },
            merge_train: null,
          },
          items: [],
          pressure_series: { bucket_ms: 3_600_000, buckets: [] },
          throughput_series: { bucket_ms: 3_600_000, buckets: [] },
        });
      }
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
        return json(200, { ok: true, store_id: 'default', tasks: rows, total: rows.length, next_cursor_ts: null, next_cursor_id: null, proposals, triage_items: mockTriageItems, inbox_items: mockInboxItems, pending_approvals: mockApprovals, pending_tool_access_count: mockApprovals.length, default_defer_ms: 14_400_000, merge_train: mergeTrain, dag_epoch: 1 });
      }
      if ((req.method === 'PATCH' || req.method === 'POST') && (path.startsWith('/api/tasks/') || path.startsWith('/api/flywheel/triage/') || path.startsWith('/api/inbox/'))) {
        let raw = '';
        req.on('data', (c: Buffer) => { raw += c.toString('utf8'); });
        req.on('end', () => {
          const parsedBody = raw ? JSON.parse(raw) as Record<string, unknown> : {};
          mutations.push({ method: req.method!, path, body: parsedBody });
          if (holdStallPatch && path === '/api/tasks/t-stall') {
            releaseStallPatch = () => json(200, { ok: true, store_id: 'default', node_version: 2 });
            return;
          }
          if (holdMutationPaths.has(path)) {
            heldMutations.push({ path, body: parsedBody, reply: json });
            return;
          }
          json(200, { ok: true });
        });
        return;
      }
      if (path.startsWith('/api/tasks/')) {
        const id = decodeURIComponent(path.slice('/api/tasks/'.length));
        const pool = largeFixture ? [...largeFixture.active, ...largeFixture.done] : [...buildActive(), ...doneRows];
        const found = pool.find((t) => t.id === id);
        if (!found) return json(404, { ok: false, error: 'not found' });
        const sendDetail = () => {
          if (res.destroyed) return;
          json(200, {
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
        };
        if (largeFixture && largeFixture.holdDetailId === id) {
          largeFixture.releaseDetail = sendDetail;
          res.on('close', () => {
            if (!res.writableEnded && largeFixture?.releaseDetail === sendDetail) largeFixture.releaseDetail = null;
          });
          return;
        }
        return sendDetail();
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
          const sels = '.imp-tasks-stage-toggle, .imp-tasks-batch-pill, .imp-tasks-done-summary, .imp-tasks-ws-head, .imp-tasks-dag-node, .imp-tasks-toggle-btn, .imp-tasks-options-row > imp-button';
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

    // 1. Desktop 1440x900: legacy ?tab=attention redirects to global; 3 tabs (Global | Explore | Pipeline).
    await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await send('Page.navigate', { url: `${origin}/?tab=attention` });
    await waitFor(`Boolean(document.querySelector('[data-bucket="stalled"]'))`, '4 Needs You buckets');

    const snap = await evalJs<{
      tabs: string[]; tabParam: string; buckets: string[]; blast: string;
      autoInNy: boolean; ipNote: string; revRound: string; batchText: string;
      batchRows: number; batchPills: number; approvedToggles: number; doneText: string; doneOpen: boolean;
    }>(`(() => ({
      tabs: [...document.querySelectorAll('#tb-tabs button')].map((b) => b.textContent),
      tabParam: window.__t183.getParams().tab,
      buckets: [...document.querySelectorAll('[data-bucket]')].map((b) => b.dataset.bucket),
      blast: document.querySelector('[data-task-id="t-dec"] [data-part="blast-radius"]')?.textContent ?? '',
      autoInNy: Boolean(document.querySelector('[data-part="needs-you"] [data-task-id="t-rev-auto"]')),
      ipNote: document.querySelector('[data-stage="in_progress"] .imp-tasks-stage-note')?.textContent ?? '',
      revRound: document.querySelector('[data-task-id="t-rev-auto"] [data-part="review-round"]')?.textContent ?? '',
      batchText: document.querySelector('[data-stage="approved"] [data-batch-key="batch:83"]')?.textContent ?? '',
      batchRows: document.querySelectorAll('[data-stage="approved"] article').length,
      batchPills: document.querySelectorAll('[data-stage="approved"] .imp-tasks-batch-pill').length,
      approvedToggles: document.querySelectorAll('[data-stage="approved"] [aria-expanded]').length,
      doneText: document.querySelector('.imp-tasks-done-summary')?.textContent ?? '',
      doneOpen: Boolean(document.querySelector('details.imp-tasks-achieved')?.open),
    }))()`);
    assert.deepEqual(snap.tabs, ['Global', 'Explore', 'Pipeline']);
    assert.equal(snap.tabParam, 'global');
    assert.deepEqual(snap.buckets, ['decision', 'review', 'triage', 'stalled']);
    assert.equal(snap.blast, 'unblocks 3 tasks');
    assert.equal(snap.autoInNy, false, 'autonomous reviewer wait excluded from Needs You');
    assert.equal(snap.ipNote, '· 2 in Needs You');
    assert.equal(snap.revRound, 'r2');
    assert.ok(snap.batchText.includes('batch:83 · 3 assembling/verifying · +1 queued'), snap.batchText);
    assert.equal(snap.batchPills, 0, 'single batch folds into stage header with no duplicate pill');
    assert.equal(snap.approvedToggles, 1, 'single batch has exactly one disclosure toggle');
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
    assert.deepEqual(stallAndChip.stallActions, ['Retry', 'Unblock', 'Details', 'Park', 'Defer 4h']);
    assert.ok(
      stallAndChip.chipDisplay === 'block' || stallAndChip.chipDisplay === 'inline-block',
      `expected block/inline-block (not flex) for ellipsis, got ${stallAndChip.chipDisplay}`,
    );
    assert.equal(stallAndChip.chipOverflow, 'ellipsis');
    assert.equal(stallAndChip.chipTruncated, true, 'long workstream chip overflows to ellipsis');
    assert.equal(stallAndChip.chipStartClipped, false, 'workstream chip starts at leading edge, never center-clipped');
    await checkGeom('global-1440', false);

    // 2. Expand single-batch Approved stage header & lazy-load Done rollup.
    await evalJs(`document.querySelector('[data-stage="approved"] [data-batch-key="batch:83"]').click()`);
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
    assert.equal(await evalJs<string>(`window.__t183.board.getActiveTab()`), 'pipeline', 'key 3 switches to pipeline');
    await pressKey('1', 'Digit1');
    await waitFor(`Boolean(document.querySelector('[data-task-id="t-stall"]'))`, 'back on Global after key 1');
    assert.equal(await evalJs<string>(`window.__t183.board.getActiveTab()`), 'global');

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
    assert.deepEqual(decideSnap.stallDisabled, ['Defer 4h', 'Park', 'Unblock']);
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

  it('S6b: virtualizes 500+ tasks across Global, Done & Explore with DOM <= 1200, search/j-k/deep-link, dynamic height, hide-resize-show & CLS <= 0.01', async () => {
    errors.length = 0;
    const shotsDir = process.env['IMP_SHOTS_DIR'] || '';
    if (shotsDir) mkdirSync(shotsDir, { recursive: true });
    const snapShot = async (name: string) => {
      if (!shotsDir) return;
      const { data } = await send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
      writeFileSync(resolve(shotsDir, `${name}.png`), Buffer.from(data, 'base64'));
    };
    const baseTs = Date.now() - 3.5 * 3_600_000;
    const pad = (n: number) => String(n).padStart(3, '0');
    const mkActive = (i: number): Record<string, unknown> => {
      const id = `task-${pad(i)}`;
      const area = i % 3 === 0 ? 'ui' : i % 3 === 1 ? 'store' : 'swarm';
      const status = i <= 20 ? 'blocked' : i <= 240 ? 'in_progress' : i <= 300 ? 'in_review' : i <= 360 ? 'approved' : 'todo';
      const longTitle = i % 3 === 0
        ? ` — multi-line title exercising variable row measurement across narrow mobile and wide desktop panes`
        : '';
      return {
        id,
        title: `Slice ${pad(i)}${longTitle}`,
        summary: `Summary for ${id}`,
        status,
        priority: 2,
        version: 1,
        created_ms: baseTs + i * 1000,
        updated_at: baseTs - i * 1000,
        stage_entered_ms: baseTs - i * 1000,
        areas: [area],
        tags: [`area:${area}`],
        attention: null,
        ...(status === 'blocked' ? {
          blocked_kind: 'external',
          blocker: {
            category: 'waiting', label: 'External',
            summary: i % 2 === 1 ? `Waiting on upstream dependency gate ${id} with extended diagnostic explanation wrapping across lines.` : `Waiting on gate ${id}`,
          },
        } : {}),
        ...(status === 'in_progress' ? { dispatched_worker: `agent:w-${i % 12}`, active_form: `Running check ${pad(i)}` } : {}),
        ...(status === 'in_review' ? { review: { reviewers: ['role:reviewer'], round: 1, approvals: 0, required_approvals: 1 }, change: { pending_change: `chg-${i}`, conflict_files: [] } } : {}),
        ...(status === 'approved' ? { change: { pending_change: `chg-${i}`, batch_id: i <= 345 ? '99' : '100', batch_phase: 'verifying', conflict_files: [] } } : {}),
      };
    };
    const active = Array.from({ length: 500 }, (_, k) => mkActive(k + 1));
    const done = Array.from({ length: 500 }, (_, k) => ({
      id: `done-${pad(k + 1)}`, title: `Landed ${pad(k + 1)}${k % 4 === 0 ? ' with extended rollout verification note' : ''}`,
      status: 'done', priority: 2, version: 2, updated_at: baseTs - k * 1000, completed_at_ms: baseTs - k * 1000,
      areas: ['ui'], tags: ['area:ui'], change: { submitted_change: `rev-${k + 1}`, conflict_files: [] }, attention: null,
    }));
    const triage = Array.from({ length: 6 }, (_, k) => ({
      id: `tr-${k + 1}`, title: `Triage alert ${k + 1}`, ask: `Inspect metric ${k + 1}`,
      source: 'audit', kind: 'health_finding', author: 'audit', trusted: true, priority: 1,
      areas: ['ui'], action_path: `/api/flywheel/triage/tr-${k + 1}`, expected_revision: `r-${k + 1}`, updated_at: baseTs + k * 1000,
      context: {
        automated: true, severity: 'warn', headline: `Triage alert ${k + 1}`, summary: `Short summary ${k + 1}`,
        findings: [
          { summary: 'Finding one with detail', location: 'a.ts:10', detail: 'Extended explanation line A wrapping cleanly.' },
          { summary: 'Finding two with detail', location: 'b.ts:20', detail: 'Extended explanation line B wrapping cleanly.' },
        ],
        recommendation: 'Review and accept or defer after checking metrics.',
      },
    }));
    const b99 = active.slice(300, 345).map((t) => String(t['id']));
    const b100 = active.slice(345, 360).map((t) => String(t['id']));
    // 75 small workstreams (2 tasks each = 150) + 1 large 350-task standalone workstream containing task-420.
    const workstreams: Array<Record<string, unknown>> = [
      ...Array.from({ length: 75 }, (_, k) => {
        const ids = [`task-${pad(k * 2 + 1)}`, `task-${pad(k * 2 + 2)}`];
        return {
          id: `ws-${pad(k + 1)}`, kind: 'chain', title: `Workstream ${pad(k + 1)}`,
          done_count: 0, total_count: 2, leaf_counts: { in_progress: 2 },
          active_agents: [`agent:w-${k % 8}`], critical_blocker: null,
          areas: [k % 2 === 0 ? 'ui' : 'store'], completed: false, task_ids: ids,
          updated_at: baseTs - k * 1000, priority: 2,
        };
      }),
      {
        id: 'standalone', kind: 'standalone', title: 'Standalone',
        done_count: 0, total_count: 350, leaf_counts: { in_progress: 90, in_review: 60, approved: 60, todo: 140 },
        active_agents: ['agent:w-1'], critical_blocker: null, areas: ['ui', 'store', 'swarm'],
        completed: false, task_ids: active.slice(150).map((t) => String(t['id'])),
        updated_at: baseTs - 90_000, priority: 2,
      },
    ];
    largeFixture = {
      active, done, triage, workstreams,
      mergeTrain: {
        in_train_count: 60, unbatched_count: 0,
        batches: [
          { batch_id: '99', phase: 'verifying', tier: 'ui', task_ids: b99, count: b99.length, started_at_ms: baseTs },
          { batch_id: '100', phase: 'queued', tier: 'rust', task_ids: b100, count: b100.length, started_at_ms: baseTs },
        ],
      },
      etag: 'W/"u:1:alice:00000001"', allow304: false, notModifiedCount: 0,
      holdDetailId: null, releaseDetail: null,
    };

    type Audit = {
      boardDom: number; totalDom: number; cards: number; docOv: number; scOv: number;
      overlaps: string[]; gaps: string[]; small: string[];
    };
    const audit = async (tag: string, mobile: boolean): Promise<Audit> => {
      const a = await evalJs<Audit>(`(() => {
        const sh = document.querySelector('#pane-tasks .imp-tasks-shell');
        const sc = document.querySelector('#pane-tasks .imp-tasks-scroll');
        const sr = sc.getBoundingClientRect();
        const overlaps = [], gaps = [], small = [];
        for (const vl of sh.querySelectorAll('.imp-tasks-vlist')) {
          const det = vl.closest('details');
          if (det && !det.open) continue;
          const vr = vl.getBoundingClientRect();
          const lead = vl.querySelector(':scope > [data-part="spacer-before"]');
          const trail = vl.querySelector(':scope > [data-part="spacer-after"]');
          const rows = [...vl.children].filter((c) => !c.classList.contains('imp-tasks-vspacer') && c.dataset.vpinned !== 'true');
          if (vr.bottom > sr.top + 1 && vr.top < sr.bottom - 1) {
            if (rows.length === 0) gaps.push(vl.dataset.vlist + ':empty-visible');
            const lr = lead.getBoundingClientRect();
            const tr = trail.getBoundingClientRect();
            if (lr.height > 0 && lr.bottom > sr.top + 1 && lr.top < sr.bottom - 1) gaps.push(vl.dataset.vlist + ':lead-gap:' + Math.round(lr.bottom - sr.top));
            if (tr.height > 0 && tr.top < sr.bottom - 1 && tr.bottom > sr.top + 1) gaps.push(vl.dataset.vlist + ':trail-gap:' + Math.round(sr.bottom - tr.top));
          }
          for (let i = 1; i < rows.length; i += 1) {
            const p = rows[i - 1].getBoundingClientRect();
            const c = rows[i].getBoundingClientRect();
            if (c.top < p.bottom - 0.5) overlaps.push(vl.dataset.vlist + ':' + i + ':' + (c.top - p.bottom).toFixed(1));
            const mb = parseFloat(getComputedStyle(rows[i - 1]).marginBottom || '0');
            if (c.top - p.bottom > mb + 1.5) gaps.push(vl.dataset.vlist + ':row-gap:' + (c.top - p.bottom).toFixed(1));
          }
        }
        if (${mobile}) {
          const sels = '.imp-tasks-stage-toggle, .imp-tasks-batch-pill, .imp-tasks-done-summary, .imp-tasks-ws-head, .imp-tasks-dag-node, .imp-tasks-toggle-btn, .imp-tasks-triage-toggle, .imp-tasks-options-row > imp-button';
          for (const el of sh.querySelectorAll(sels)) {
            const r = el.getBoundingClientRect();
            if (r.width === 0 && r.height === 0) continue;
            if (r.height < 43.5 || r.width < 43.5) small.push(el.className + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
          }
        }
        return {
          boardDom: sh.querySelectorAll('*').length + 1,
          totalDom: document.querySelectorAll('*').length,
          cards: sh.querySelectorAll('.imp-tasks-card, .imp-tasks-workstream').length,
          docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          scOv: sc.scrollWidth - sc.clientWidth,
          overlaps, gaps, small,
        };
      })()`);
      assert.ok(a.boardDom <= 1200, `${tag} boardDom=${a.boardDom} > 1200`);
      assert.ok(a.totalDom <= (mobile ? 3000 : 4000), `${tag} totalDom=${a.totalDom}`);
      assert.ok(a.docOv <= 0, `${tag} docOv=${a.docOv}`);
      assert.ok(a.scOv <= 0, `${tag} scOv=${a.scOv}`);
      assert.deepEqual(a.overlaps, [], `${tag} overlaps`);
      assert.deepEqual(a.gaps, [], `${tag} blank gaps`);
      assert.deepEqual(a.small, [], `${tag} touch targets < 44px`);
      return a;
    };
    const isInView = (sel: string) => evalJs<{ ok: boolean; top: number; cursor: string; selected: boolean; focused: boolean; cls: string }>(`(() => {
      const sc = document.querySelector('#pane-tasks .imp-tasks-scroll');
      const el = document.querySelector(${JSON.stringify(sel)});
      if (!sc || !el) return { ok: false, top: -1, cursor: '', selected: false, focused: false, cls: '' };
      const sr = sc.getBoundingClientRect(), er = el.getBoundingClientRect();
      return {
        ok: er.bottom > sr.top + 1 && er.top < sr.bottom - 1 && el.dataset.vpinned !== 'true',
        top: er.top - sr.top,
        cursor: el.dataset.cursor || '',
        selected: el.classList.contains('is-selected'),
        focused: document.activeElement === el,
        cls: el.className,
      };
    })()`);
    const raf2 = () => evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);

    try {
      // 1. Small list sanity (<= 30) has zero vlist/vspacer.
      const savedLf = largeFixture;
      largeFixture = null;
      await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await send('Page.navigate', { url: `${origin}/?tab=global` });
      await waitFor(`Boolean(document.querySelector('[data-task-id="task-183"]'))`, 'small list');
      assert.equal(await evalJs<number>(`document.querySelectorAll('.imp-tasks-vlist, .imp-tasks-vspacer').length`), 0);
      largeFixture = savedLf;

      // 2. 500-task Global @ 1440x900 + unchanged 200/304 0-mutation SWR + 1x V8 diff benchmark.
      await send('Page.navigate', { url: `${origin}/?tab=global` });
      await waitFor(`document.querySelector('#pane-tasks .imp-tasks-scroll')?.dataset.hasVirtual === 'true'`, 'virtual global');
      await raf2();
      const gInit = await audit('global-1440-init', false);
      assert.equal(await evalJs<boolean>(`document.querySelector('#pane-tasks').textContent.includes('Clear filters')`), false);
      await snapShot('tasks_s6b_global_1440');

      const swrCheck = async () => evalJs<{ muts: number; strCalls: number }>(`(async () => {
        const sh = document.querySelector('#pane-tasks .imp-tasks-shell');
        let muts = 0, strCalls = 0;
        const mo = new MutationObserver((rs) => { muts += rs.length; });
        mo.observe(sh, { subtree: true, childList: true, attributes: true, characterData: true });
        const orig = JSON.stringify;
        JSON.stringify = (...a) => { strCalls += 1; return orig(...a); };
        try { await window.__t183.board.refresh(); }
        finally { JSON.stringify = orig; muts += mo.takeRecords().length; mo.disconnect(); }
        return { muts, strCalls };
      })()`);
      assert.deepEqual(await swrCheck(), { muts: 0, strCalls: 0 }, 'unchanged 200 SWR: 0 mutations, 0 JSON.stringify');
      largeFixture.allow304 = true;
      assert.deepEqual(await swrCheck(), { muts: 0, strCalls: 0 }, 'unchanged 304 SWR: 0 mutations, 0 JSON.stringify');
      assert.equal(largeFixture.notModifiedCount, 1);
      largeFixture.allow304 = false;

      const diffBench = await evalJs<Record<string, { jsonP50: number; diffP50: number; sameRefP50: number; jsonBytes: number; sigBytes: number }>>(`(() => {
        const m = window.__t183.tasksPlugin;
        const desc = 'Lorem ipsum dolor sit amet, consectetur adipiscing elit. '.repeat(14);
        const run = (fn) => {
          for (let i = 0; i < 200; i += 1) fn();
          const ts = [];
          for (let i = 0; i < 150; i += 1) { const t0 = performance.now(); fn(); ts.push(performance.now() - t0); }
          ts.sort((a, b) => a - b);
          return Number(ts[75].toFixed(3));
        };
        const out = {};
        for (const n of [500, 1000]) {
          const raw = JSON.stringify({ ok: true, store_id: 'default', total: n, proposals: [], dag_epoch: 1, tasks: Array.from({ length: n }, (_, i) => ({
            id: 'task-' + i, title: 'Slice ' + i, summary: 'Summary ' + i, description: desc + i,
            status: ['in_progress', 'in_review', 'todo', 'blocked', 'done'][i % 5], priority: i % 4,
            owner: 'agent:w-' + (i % 20), active_form: 'Step ' + (i % 7), tags: ['task', 'ui'],
            version: 3, updated_at: 1798000000000 + i, areas: ['ui'], attention: null,
            waiting_on: [{ kind: 'agent', target: 'agent:w-' + (i % 20), since_ms: 1798000000000 }],
            change: { pending_change: 'chg-' + i, conflict_files: [] },
          })) });
          const a = m.parseTasksListResponse(JSON.parse(raw)).tasks;
          const b = m.parseTasksListResponse(JSON.parse(raw)).tasks;
          const base = { doneTasks: [], proposals: [], triageItems: [], inboxItems: [], pendingApprovals: [], workstreams: undefined, completedWorkstreamCount: undefined, pendingById: new Map() };
          const inA = { ...base, tasks: a }, inB = { ...base, tasks: b };
          const r = m.diffTasksBoardRevision(m.diffTasksBoardRevision(null, inA), inB);
          out[String(n)] = {
            jsonP50: run(() => JSON.stringify([b, [], [], [], [], [], undefined, undefined, []])),
            diffP50: run(() => m.diffTasksBoardRevision(r, inB)),
            sameRefP50: run(() => m.diffTasksBoardRevision(r, inA)),
            jsonBytes: JSON.stringify([b, [], [], [], [], [], undefined, undefined, []]).length,
            sigBytes: r.sig.length,
          };
        }
        return out;
      })()`);

      // 3. Dynamic row height: expand triage card tr-1, scroll past & verify exact spacer, collapse & verify shrink.
      const trBefore = await evalJs<{ h: number; nextTop: number }>(`(() => ({
        h: document.querySelector('[data-triage-id="tr-1"]').getBoundingClientRect().height,
        nextTop: document.querySelector('[data-triage-id="tr-2"]').getBoundingClientRect().top,
      }))()`);
      await evalJs(`document.querySelector('[data-triage-id="tr-1"] [data-part="triage-toggle"]').click()`);
      await waitFor(`Boolean(document.querySelector('[data-triage-id="tr-1"] [data-part="triage-details"]'))`, 'tr-1 expanded');
      const trAfter = await evalJs<{ h: number; nextTop: number; sum: number }>(`(() => {
        const vl = document.querySelector('[data-vlist="g:ny:triage"]');
        return {
          h: document.querySelector('[data-triage-id="tr-1"]').getBoundingClientRect().height,
          nextTop: document.querySelector('[data-triage-id="tr-2"]').getBoundingClientRect().top,
          sum: vl.getBoundingClientRect().height,
        };
      })()`);
      assert.ok(trAfter.h > trBefore.h + 40, `triage grew ${trBefore.h} -> ${trAfter.h}`);
      assert.ok(Math.abs((trAfter.nextTop - trBefore.nextTop) - (trAfter.h - trBefore.h)) <= 1.5);
      await audit('global-triage-expanded', false);
      await evalJs(`document.querySelector('#pane-tasks .imp-tasks-scroll').scrollTop = 4000`);
      await raf2();
      const trSpacerExp = await evalJs<number>(`parseFloat(document.querySelector('[data-vlist="g:ny:triage"] > [data-part="spacer-before"]').style.blockSize)`);
      assert.ok(Math.abs(trSpacerExp - trAfter.sum) <= 2, `expanded spacer=${trSpacerExp} vs measured=${trAfter.sum}`);
      await evalJs(`document.querySelector('#pane-tasks .imp-tasks-scroll').scrollTop = 0`);
      await raf2();
      assert.equal(await evalJs<boolean>(`Boolean(document.querySelector('[data-triage-id="tr-1"] [data-part="triage-details"]'))`), true, 'expanded triage preserved across scroll');
      await evalJs(`document.querySelector('[data-triage-id="tr-1"] [data-part="triage-toggle"]').click()`);
      await waitFor(`!document.querySelector('[data-triage-id="tr-1"] [data-part="triage-details"]')`, 'tr-1 collapsed');
      await evalJs(`document.querySelector('#pane-tasks .imp-tasks-scroll').scrollTop = 4000`);
      await raf2();
      const trSpacerCol = await evalJs<number>(`parseFloat(document.querySelector('[data-vlist="g:ny:triage"] > [data-part="spacer-before"]').style.blockSize)`);
      assert.ok(trSpacerCol < trSpacerExp - 40, `spacer shrank ${trSpacerExp} -> ${trSpacerCol}`);

      // 4. PageSearchSource indexes all 500 tasks + 6 triage; jump to task-420 (auto-expands Todo).
      const searchCount = await evalJs<number>(`window.__t183.findSearch().getItems().length`);
      assert.equal(searchCount, 506);
      await evalJs(`(async () => {
        const it = window.__t183.findSearch().getItems().find((x) => x.id === 'item:task-420');
        await it.resolveTarget();
      })()`);
      await raf2();
      const v420 = await isInView('[data-task-id="task-420"]');
      assert.equal(v420.ok, true, 'task-420 visible after search jump');
      assert.equal(v420.cursor, 'true');
      const g420 = await audit('global-1440-task420', false);
      await snapShot('tasks_s6b_global_420_1440');

      // 5. Hold j (20x) & k (10x), then Enter -> frame-0 board-row detail seed -> Escape restores scroll/focus.
      // Arm hold before cursor movement so an 80ms j/k dwell prefetch cannot finish hydrating before Enter.
      largeFixture.holdDetailId = 'task-430';
      for (let i = 0; i < 20; i += 1) await pressKey('j', 'KeyJ');
      await raf2();
      const v440 = await isInView('[data-task-id="task-440"]');
      assert.ok(v440.ok && v440.focused && v440.cursor === 'true', `j->440: ${JSON.stringify(v440)}`);
      await audit('global-after-j20', false);
      for (let i = 0; i < 10; i += 1) await pressKey('k', 'KeyK');
      await raf2();
      const v430 = await isInView('[data-task-id="task-430"]');
      assert.ok(v430.ok && v430.focused && v430.cursor === 'true', `k->430: ${JSON.stringify(v430)}`);
      await audit('global-after-k10', false);

      await pressKey('Enter', 'Enter');
      await waitFor(`document.querySelector('#pane-task-detail .imp-tasks-detail-title')?.textContent?.includes('Slice 430')`, 'frame-0 seed while held');
      assert.ok(largeFixture.releaseDetail !== null || await evalJs<boolean>(`Boolean(document.querySelector('#pane-task-detail .imp-tasks-detail-title'))`));
      for (let i = 0; i < 20 && !largeFixture.releaseDetail; i += 1) await new Promise((r) => setTimeout(r, 15));
      assert.ok(largeFixture.releaseDetail, 'detail GET still held when seed painted');
      largeFixture.releaseDetail();
      largeFixture.holdDetailId = null;
      largeFixture.releaseDetail = null;
      await pressKey('Escape', 'Escape');
      await waitFor(`document.querySelector('#pane-task-detail').hidden === true`, 'drawer closed');
      await raf2();
      assert.equal((await isInView('[data-task-id="task-430"]')).focused, true, 'focus restored to task-430');

      // 6. Expand merge-train batch:99 (45 rows) + Done (500 rows -> 1,000 tasks loaded), jump to done-420.
      await evalJs(`document.querySelector('[data-batch-key="batch:99"]').click()`);
      await waitFor(`document.querySelector('[data-batch-key="batch:99"]')?.getAttribute('aria-expanded') === 'true'`, 'batch 99 open');
      await evalJs(`document.querySelector('.imp-tasks-done-summary').click()`);
      await waitFor(`window.__t183.findSearch().getItems().length === 1006`, '500 done loaded');
      await evalJs(`(async () => {
        const it = window.__t183.findSearch().getItems().find((x) => x.id === 'item:done-420');
        await it.resolveTarget();
      })()`);
      await raf2();
      assert.equal((await isInView('[data-task-id="done-420"]')).ok, true, 'done-420 visible');
      const gDone = await audit('global-1440-done420', false);
      assert.equal(await evalJs<string>(`document.querySelector('[data-batch-key="batch:99"]').getAttribute('aria-expanded')`), 'true');

      // 7. Live mid-list insertion + status move + same-version active_form update preserves scroll anchor.
      await evalJs(`(async () => {
        const it = window.__t183.findSearch().getItems().find((x) => x.id === 'item:task-150');
        await it.resolveTarget();
      })()`);
      await raf2();
      const topBefore = (await isInView('[data-task-id="task-150"]')).top;
      const inserted = Array.from({ length: 5 }, (_, k) => ({
        id: `task-new-${k}`, title: `Inserted ${k}`, status: 'in_progress', priority: 1, version: 1,
        updated_at: baseTs + 10_000 + k, areas: ['ui'], tags: ['area:ui'], active_form: 'New', attention: null,
      }));
      largeFixture.active = [
        ...inserted,
        ...active.map((t) => t['id'] === 'task-150'
          ? { ...t, active_form: 'Live enriched 150' }
          : t['id'] === 'task-030' ? { ...t, status: 'in_review' } : t),
      ];
      largeFixture.etag = 'W/"u:2:alice:00000002"';
      await evalJs(`window.__t183.board.refresh()`);
      await raf2();
      const after150 = await isInView('[data-task-id="task-150"]');
      const anchorDriftPx = Math.abs(after150.top - topBefore);
      assert.ok(after150.ok && anchorDriftPx <= 2, `anchor drift=${anchorDriftPx.toFixed(1)}px`);
      assert.equal(await evalJs<boolean>(`document.querySelector('[data-task-id="task-150"]').textContent.includes('Live enriched 150')`), true);
      assert.equal(await evalJs<string>(`document.querySelector('[data-batch-key="batch:99"]').getAttribute('aria-expanded')`), 'true');
      await audit('global-after-live-insert', false);

      // Same-view multi-section shrink while scrolled mid-list leaves 0 blank gaps.
      const expandedActive = largeFixture.active;
      largeFixture.active = active.filter((t) => t['status'] !== 'in_progress' || String(t['id']) <= 'task-040');
      largeFixture.etag = 'W/"u:3:alice:00000003"';
      await evalJs(`window.__t183.board.refresh()`);
      await raf2();
      await audit('global-after-live-shrink', false);
      largeFixture.active = expandedActive;
      largeFixture.etag = 'W/"u:4:alice:00000004"';
      await evalJs(`window.__t183.board.refresh()`);
      await raf2();

      // 8. #tag filter, empty-filtered Clear filters (0 spacers), and clearFilter.
      await evalJs(`window.__t183.findSearch().applyFilter('#area:ui')`);
      await raf2();
      assert.equal(await evalJs<number>(`document.querySelector('#pane-tasks .imp-tasks-scroll').scrollTop`), 0);
      const uiCount = await evalJs<number>(`window.__t183.findSearch().getItems().length`);
      assert.ok(uiCount > 500 && uiCount < 1011, `filtered #area:ui count=${uiCount}`);
      await audit('global-filtered-ui', false);
      await evalJs(`window.__t183.findSearch().applyFilter('zzz-no-match-s6b')`);
      await raf2();
      assert.equal(await evalJs<number>(`document.querySelectorAll('.imp-tasks-vspacer').length`), 0);
      assert.equal(await evalJs<boolean>(`document.querySelector('#pane-tasks').textContent.includes('Clear filters')`), true);
      await evalJs(`window.__t183.findSearch().clearFilter()`);
      await raf2();
      assert.equal(await evalJs<boolean>(`document.querySelector('#pane-tasks').textContent.includes('Clear filters')`), false);
      await evalJs(`window.__t183.findSearch().getItems().find((x) => x.id === 'item:task-150').resolveTarget()`);
      await raf2();
      largeFixture.active = active;

      // 9. Warm chat -> tasks switch @ 1440x900 (latency, LoAF > 50ms, CLS <= 0.01).
      await evalJs(`window.__t183.setParams({ view: 'chat' }); window.__t183.boardSlot.hidden = true;`);
      await raf2();
      const warmSwitch = await evalJs<{ switchMs: number; cls: number; loafOver50: number }>(`(async () => {
        let cls = 0, loafOver50 = 0;
        const poCls = new PerformanceObserver((l) => { for (const e of l.getEntries()) if (!e.hadRecentInput) cls += e.value; });
        poCls.observe({ type: 'layout-shift', buffered: false });
        let poLoaf = null;
        if (PerformanceObserver.supportedEntryTypes.includes('long-animation-frame')) {
          poLoaf = new PerformanceObserver((l) => { for (const e of l.getEntries()) if (e.duration > 50) loafOver50 += 1; });
          poLoaf.observe({ type: 'long-animation-frame', buffered: false });
        }
        const t0 = performance.now();
        window.__t183.boardSlot.hidden = false;
        window.__t183.setParams({ view: 'tasks' });
        const switchMs = await new Promise((r) => requestAnimationFrame(() => r(performance.now() - t0)));
        await new Promise((r) => requestAnimationFrame(() => setTimeout(r, 80)));
        for (const e of poCls.takeRecords()) if (!e.hadRecentInput) cls += e.value;
        poCls.disconnect();
        if (poLoaf) { for (const e of poLoaf.takeRecords()) if (e.duration > 50) loafOver50 += 1; poLoaf.disconnect(); }
        return { switchMs: Number(switchMs.toFixed(2)), cls: Number(cls.toFixed(5)), loafOver50 };
      })()`);
      assert.ok(warmSwitch.cls <= 0.01, `warm switch CLS=${warmSwitch.cls}`);
      assert.equal(warmSwitch.loafOver50, 0, `warm switch LoAF > 50ms: ${warmSwitch.loafOver50}`);

      // 10. Hide -> resize (1440 -> 375 -> 443 -> 375) -> show: 0 hidden layout passes, clean re-measure.
      await evalJs(`window.__t183.setParams({ view: 'chat' }); window.__t183.boardSlot.hidden = true;`);
      await raf2();
      const hiddenRo = await evalJs<{ active: number }>(`window.__t183.roStats()`);
      assert.equal(hiddenRo.active, 0, '0 active ResizeObservers while hidden');
      await evalJs(`(() => {
        const slot = window.__t183.boardSlot;
        window.__hid = { rects: 0, muts: 0, orig: Element.prototype.getBoundingClientRect };
        Element.prototype.getBoundingClientRect = function () {
          if (slot.contains(this)) window.__hid.rects += 1;
          return window.__hid.orig.call(this);
        };
        window.__hid.mo = new MutationObserver((rs) => { window.__hid.muts += rs.length; });
        window.__hid.mo.observe(slot, { subtree: true, childList: true, attributes: true });
      })()`);
      for (const [w, h] of [[375, 812], [443, 862], [375, 812]] as const) {
        await send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 2, mobile: true });
        await raf2();
      }
      const hiddenWork = await evalJs<{ rects: number; muts: number }>(`(() => {
        Element.prototype.getBoundingClientRect = window.__hid.orig;
        window.__hid.mo.disconnect();
        return { rects: window.__hid.rects, muts: window.__hid.muts };
      })()`);
      assert.deepEqual(hiddenWork, { rects: 0, muts: 0 }, '0 hidden layout/DOM work across resizes');
      await evalJs(`window.__t183.boardSlot.hidden = false; window.__t183.setParams({ view: 'tasks' });`);
      await raf2();
      const g375 = await audit('global-reveal-375', true);
      await snapShot('tasks_s6b_global_375');

      await send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
      await raf2();
      const g443 = await audit('global-443', true);
      await snapShot('tasks_s6b_global_443');

      await evalJs(`window.__t183.setParams({ view: 'chat' }); window.__t183.boardSlot.hidden = true;`);
      await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await raf2();
      await evalJs(`window.__t183.boardSlot.hidden = false; window.__t183.setParams({ view: 'tasks' });`);
      await raf2();
      await audit('global-reveal-1440', false);

      // 11. Deep links: ?tab=global&task=task-420 and ?tab=explore&focus=task-420 (nested 350-task workstream).
      await send('Page.navigate', { url: `${origin}/?tab=global&task=task-420` });
      await waitFor(`Boolean(document.querySelector('#pane-tasks [data-task-id="task-420"].is-selected'))`, 'deep-link ?task=task-420');
      await raf2();
      const dlTask = await isInView('#pane-tasks [data-task-id="task-420"]');
      assert.ok(dlTask.ok && dlTask.selected && dlTask.cursor === 'true' && dlTask.focused, `dlTask: ${JSON.stringify(dlTask)}`);
      await audit('global-deeplink-task420', false);

      await send('Page.navigate', { url: `${origin}/?tab=explore&focus=task-420` });
      await waitFor(`Boolean(document.querySelector('#pane-tasks [data-task-id="task-420"].is-focused'))`, 'deep-link ?focus=task-420');
      await raf2();
      const dlFocus = await isInView('#pane-tasks [data-task-id="task-420"]');
      assert.ok(dlFocus.ok && dlFocus.cursor === 'true' && dlFocus.focused, `dlFocus: ${JSON.stringify(dlFocus)}`);
      const e1440 = await audit('explore-1440-focus420', false);
      await snapShot('tasks_s6b_explore_1440');
      assert.equal(await evalJs<number>(`window.__t183.findSearch().getItems().length`), 500, 'Explore indexes all 500 tasks');
      // Explore facet filter + Clear filters + mobile 375/443 geometry.
      await evalJs(`window.__t183.setParams({ focus: '', scope: 'ui' })`);
      await raf2();
      assert.equal(await evalJs<boolean>(`document.querySelector('[data-part="explore-facets"]').textContent.includes('Clear filters')`), true);
      await audit('explore-1440-facet-ui', false);
      await evalJs(`window.__t183.setParams({ scope: '' })`);
      await raf2();
      assert.equal(await evalJs<boolean>(`document.querySelector('[data-part="explore-facets"]').textContent.includes('Clear filters')`), false);
      await send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
      await raf2();
      await audit('explore-443', true);
      await send('Emulation.setDeviceMetricsOverride', { width: 375, height: 812, deviceScaleFactor: 2, mobile: true });
      await raf2();
      const e375 = await audit('explore-375', true);

      // 12. AbortSignal teardown disconnects all ResizeObservers.
      const roBefore = await evalJs<{ created: number; active: number }>(`window.__t183.roStats()`);
      assert.ok(roBefore.created >= 1 && roBefore.active >= 1);
      await evalJs(`window.__t183.ac.abort()`);
      const roAfter = await evalJs<{ created: number; active: number }>(`window.__t183.roStats()`);
      assert.equal(roAfter.active, 0, '0 active ResizeObservers after abort');

      console.log(`S6B_CDP_RECEIPTS ${JSON.stringify({
        diffBench,
        dom: {
          global1440: gInit.boardDom, global420: g420.boardDom, globalDone1000: gDone.boardDom,
          global375: g375.boardDom, global443: g443.boardDom,
          explore1440: e1440.boardDom, explore375: e375.boardDom,
          total1440: gInit.totalDom, total375: g375.totalDom,
        },
        anchorDriftPx: Number(anchorDriftPx.toFixed(2)),
        warmSwitch,
        hiddenWork,
        ro: { before: roBefore, hidden: hiddenRo.active, after: roAfter.active },
      })}`);
      assert.deepEqual(errors, []);
    } finally {
      largeFixture = null;
    }
  });

  it('dismisses accepted triage card at 0ms, morphs one <imp-toast> in place (ok+Undo and 500 rollback), and stays hidden across refresh', async () => {
    const now = Date.now();
    emptyNeedsYou = true;
    mutations.length = 0;
    errors.length = 0;
    heldMutations.length = 0;
    holdMutationPaths = new Set(['/api/flywheel/triage/fw-opt-1', '/api/flywheel/triage/fw-opt-2']);
    mockTriageItems = [
      {
        id: 'fw-opt-1',
        kind: 'shift_left_ratchet',
        source: 'shift_left',
        trusted: true,
        priority: 1,
        title: 'Add deterministic safety verifier guard',
        ask: 'Encode guard in doctor.sh',
        areas: ['verifiers'],
        updated_at: now - 120_000,
        expected_revision: 'rev-opt-1',
        action_path: '/api/flywheel/triage/fw-opt-1',
        context: {
          headline: 'Add deterministic safety verifier guard',
          kind_label: 'Recurring defect',
          source_label: 'Shift-left',
          why_it_matters: 'Caught twice in review.',
        },
      },
      {
        id: 'fw-opt-2',
        kind: 'health_finding',
        source: 'health:coord',
        trusted: true,
        priority: 2,
        title: 'Link missing task dependency',
        ask: 'Add depends_on edge',
        areas: ['tasks'],
        updated_at: now - 60_000,
        expected_revision: 'rev-opt-2',
        action_path: '/api/flywheel/triage/fw-opt-2',
        context: {
          headline: 'Link missing task dependency',
          kind_label: 'Health check',
          source_label: 'Coordination Axioms',
        },
      },
    ];
    try {
      await send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
      await send('Page.navigate', { url: `${origin}/?view=tasks&tab=global` });
      await waitFor(`Boolean(document.querySelector('[data-triage-id="fw-opt-1"]'))`, 'fw-opt-1 rendered');

      // Synchronous 0ms click-frame check while POST is held open on the server.
      const frame0 = await evalJs<{
        card1Gone: boolean;
        card2Present: boolean;
        bucketBadge: string;
        toastCount: number;
        toastMsg: string;
        toastTone: string;
        toastDur: number;
        regionOpen: boolean;
        activeNavKey: string;
        overflow: number;
      }>(`(() => {
        const btn = document.querySelector('[data-triage-id="fw-opt-1"] [data-action="accept"]');
        btn.focus();
        btn.click();
        const toasts = [...document.querySelectorAll('imp-toast')].filter((t) => !t.dismissed);
        const t = toasts[0] ?? null;
        window.__optToast1 = t;
        const reg = document.querySelector('[data-imp-toast-region]');
        return {
          card1Gone: !document.querySelector('[data-triage-id="fw-opt-1"]'),
          card2Present: Boolean(document.querySelector('[data-triage-id="fw-opt-2"]')),
          bucketBadge: document.querySelector('[data-bucket="triage"] .imp-tasks-bucket-head imp-badge')?.textContent?.trim() ?? '',
          toastCount: toasts.length,
          toastMsg: t?.message ?? '',
          toastTone: t?.tone ?? '',
          toastDur: t?.duration ?? -1,
          regionOpen: Boolean(reg && reg.matches(':popover-open')),
          activeNavKey: document.activeElement?.dataset?.navKey ?? '',
          overflow: document.documentElement.scrollWidth - window.innerWidth,
        };
      })()`);
      assert.equal(frame0.card1Gone, true, 'accepted triage card disappears synchronously on click');
      assert.equal(frame0.card2Present, true, 'sibling triage card stays visible');
      assert.equal(frame0.bucketBadge, '1', 'bucket badge decrements at 0ms');
      assert.equal(frame0.toastCount, 1, 'single working toast cued at 0ms');
      assert.match(frame0.toastMsg, /Accepting/i);
      assert.equal(frame0.toastTone, 'info');
      assert.equal(frame0.toastDur, 0);
      assert.equal(frame0.regionOpen, true, 'toast popover is open in top layer');
      assert.equal(frame0.activeNavKey, 'triage:fw-opt-2', 'focus moves to next triage card');
      assert.ok(frame0.overflow <= 0, `0px horizontal overflow, got ${frame0.overflow}`);

      for (let i = 0; i < 40 && heldMutations.length < 1; i += 1) await new Promise((r) => setTimeout(r, 20));
      assert.equal(heldMutations.length, 1);

      // Mid-flight refresh while POST is still held must not resurrect fw-opt-1.
      await evalJs(`window.__t183.board.refresh()`);
      assert.equal(await evalJs<boolean>(`!document.querySelector('[data-triage-id="fw-opt-1"]')`), true);

      // Resolve 200 with two-way receipt: same <imp-toast> morphs in place (no duplicate toast) with Undo.
      mockTriageItems = mockTriageItems.filter((it) => it['id'] !== 'fw-opt-1');
      heldMutations.shift()!.reply(200, {
        ok: true,
        receipt: {
          door: 'two_way',
          undo: {
            action: 'reopen',
            label: 'Undo triage',
            endpoint: '/api/flywheel/triage/fw-opt-1',
            payload: { action: 'reopen', expected_revision: 'rev-opt-1' },
          },
        },
      });
      await waitFor(`window.__optToast1?.tone === 'ok'`, 'toast morphed to ok');
      const settled = await evalJs<{ sameNode: boolean; count: number; msg: string; hasUndo: boolean; dur: number }>(`(() => {
        const toasts = [...document.querySelectorAll('imp-toast')].filter((t) => !t.dismissed);
        const t = window.__optToast1;
        return {
          sameNode: toasts.length === 1 && toasts[0] === t,
          count: toasts.length,
          msg: t?.querySelector('.imp-toast-msg')?.textContent ?? '',
          hasUndo: Boolean(t?.hasAttribute('undo') && !t.querySelector('[data-kind="undo"]')?.hidden),
          dur: t?.duration ?? 0,
        };
      })()`);
      assert.equal(settled.sameNode, true, 'working toast morphs in place without stacking');
      assert.equal(settled.msg, 'Accepted \u2014 task queued');
      assert.equal(settled.hasUndo, true);
      assert.ok(settled.dur > 0);

      // Accept last card fw-opt-2 -> bucket disappears at 0ms -> 500 rolls card back and morphs toast to danger + Retry.
      const frame0b = await evalJs<{ bucketGone: boolean; tone: string }>(`(() => {
        document.querySelector('[data-triage-id="fw-opt-2"] [data-action="accept"]').click();
        const toasts = [...document.querySelectorAll('imp-toast')].filter((t) => !t.dismissed);
        window.__optToast2 = toasts.at(-1) ?? null;
        return {
          bucketGone: !document.querySelector('[data-bucket="triage"]'),
          tone: window.__optToast2?.tone ?? '',
        };
      })()`);
      assert.equal(frame0b.bucketGone, true, 'empty triage bucket disappears at 0ms');
      assert.equal(frame0b.tone, 'info');
      for (let i = 0; i < 40 && heldMutations.length < 1; i += 1) await new Promise((r) => setTimeout(r, 20));
      heldMutations.shift()!.reply(500, { ok: false, error: 'Temporary RPC failure' });
      await waitFor(`Boolean(document.querySelector('[data-triage-id="fw-opt-2"]')) && window.__optToast2?.tone === 'danger'`, '500 rollback');
      const rolled = await evalJs<{ role: string | null; action: string; desc: string }>(`(() => {
        const t = window.__optToast2;
        return {
          role: t?.getAttribute('role') ?? null,
          action: t?.querySelector('[data-kind="action"]')?.textContent ?? '',
          desc: t?.querySelector('.imp-toast-desc')?.textContent ?? '',
        };
      })()`);
      assert.equal(rolled.role, 'alert');
      assert.equal(rolled.action, 'Retry');
      assert.match(rolled.desc, /Temporary RPC failure/);
      assert.deepEqual(errors.filter((e) => !e.includes('500')), []);
    } finally {
      while (heldMutations.length > 0) heldMutations.shift()!.reply(200, { ok: true });
      holdMutationPaths = new Set();
      mockTriageItems = [];
      emptyNeedsYou = false;
    }
  });

  it('S7b: bounded 2-way P2 idle needs_you, 10+ row sweep, 80ms hover & j/k dwell, 0ms pointerdown coalescing, gates & wipe fencing', async () => {
    errors.length = 0;
    await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await send('Emulation.setFocusEmulationEnabled', { enabled: true });
    await send('Page.navigate', { url: `${origin}/s7b` });
    await waitFor(`window.__s7bBoot === true`, 's7b shell ready');

    const res = await evalJs<{
      idleIds: string[];
      idleMaxInFlight: number;
      idleAllLow: boolean;
      idleCachedCount: number;
      idleLoafOver50: number;
      idleOpenFrame0: boolean;
      idleOpenExtraGets: number;
      isVirtual: boolean;
      ptrSweepGets: number;
      jkSweepGets: number;
      actionGets: number;
      triageDismissed0ms: boolean;
      hoverGets: number;
      hoverOpenMs: number;
      hoverFrame0Full: boolean;
      hoverFlashes: number;
      hoverCls: number;
      jkGets: number;
      jkOpenMs: number;
      jkFrame0Full: boolean;
      jkFlashes: number;
      jkCls: number;
      pdGets: number;
      pdAborted: boolean;
      pdFull: boolean;
      pdFlashes: number;
      pdCls: number;
      gateGets: number;
      paneHiddenAborted: boolean;
      storeAborted: boolean;
      storeLeaked: boolean;
      auth401Aborted: boolean;
      auth401Blocked: boolean;
      auth401Leaked: boolean;
      bcCacheAborted: boolean;
      bcCacheLeaked: boolean;
      bcPurgeAborted: boolean;
      bcPurgeLeaked: boolean;
    }>(`(async () => {
      const [keyMod, reactive, theme, tasksPlugin] = await Promise.all([
        import('/core/key.js'),
        import('/core/reactive.js'),
        import('/theme/theme.js'),
        import('/tasks/index.js'),
      ]);
      theme.setUserPrefs({ theme: 'terminal-one-dark', colorScheme: 'dark' });
      const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
      const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const waitUntil = async (fn, label, ms = 4000) => {
        const dl = performance.now() + ms;
        while (!fn() && performance.now() < dl) await sleep(10);
        if (!fn()) throw new Error('timeout: ' + label);
      };

      const connTarget = new EventTarget();
      let saveData = false;
      let effectiveType = '4g';
      let onLine = true;
      let docHidden = false;
      Object.defineProperties(connTarget, {
        saveData: { get: () => saveData },
        effectiveType: { get: () => effectiveType },
      });
      Object.defineProperty(navigator, 'connection', { configurable: true, get: () => connTarget });
      Object.defineProperty(navigator, 'onLine', { configurable: true, get: () => onLine });
      Object.defineProperty(document, 'hidden', { configurable: true, get: () => docHidden });
      Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => (docHidden ? 'hidden' : 'visible') });

      const now = Date.now();
      const mkRow = (id, i, extra = {}) => ({
        id, title: 'S7b item ' + id, summary: 'Summary ' + id, status: 'in_progress', priority: 1,
        owner: 'agent:w1', channel: 'main', version: 2, updated_at: now - i * 1000, tags: ['ui'], ...extra,
      });
      const nyRows = Array.from({ length: 7 }, (_, i) => mkRow('ny-' + (i + 1), i + 1, {
        status: 'todo',
        attention_reason: 'triage',
        attention: { reason: 'triage', ask: 'Review ' + (i + 1), unblocks_count: 10 - i, since_ms: now - (10 - i) * 1000, inline_actions: ['accept', 'defer'] },
      }));
      const ipRows = Array.from({ length: 40 }, (_, i) => mkRow('ip-' + (i + 1), i + 1, i === 0 ? { title: 'Check @agent:lead on ip-1' } : {}));
      const allRows = [...nyRows, ...ipRows];
      let triageItems = [{
        id: 'tr-1', kind: 'feedback', source: 'user', trusted: true, priority: 2,
        title: 'Quick triage item', ask: 'Accept?', areas: ['ui'], updated_at: now - 500,
        expected_revision: 'rev-1', action_path: '/api/flywheel/triage/tr-1',
      }];
      const mkDetail = (id, storeId = 'default') => ({
        ok: true, store_id: storeId, children: [], ancestors: [], origins: [], prerequisites: [],
        task: { ...(allRows.find((r) => r.id === id) || mkRow(id, 1)), description: 'Full CDP body for ' + id },
        discussion_thread_id: 'th-' + id, thread_id: 'th-' + id, readiness: { ready: true, unblocks_count: 0 },
        thread: [{ id: 'm-' + id, author: 'agent:lead', body: 'CDP note ' + id, thread_id: 'th-' + id, node_id: null, waiting_on: [], created_at: now - 1000 }],
        timeline: [],
      });
      const jsonRes = (body, status = 200, etag) => new Response(JSON.stringify(body), {
        status,
        headers: { 'content-type': 'application/json', ...(etag ? { etag } : {}) },
      });

      const pages = new Map();
      let puts = 0;
      const partition = { instanceId: 'inst-s7b-cdp', principalHash: 'ph-alice', storeId: 'default', dbName: 'imp-ui-v2:inst-s7b-cdp:ph-alice:default' };
      const offlineCache = {
        partition,
        peekPage: (k) => (pages.has(k) ? { payload: pages.get(k) } : null),
        getPage: async (k) => (pages.has(k) ? { payload: pages.get(k) } : null),
        putPage: async (i) => { puts += 1; pages.set(i.key, i.payload); return true; },
        deletePage: async (k) => { pages.delete(k); },
        handleAuthRequired: async () => { pages.clear(); },
      };

      const detReqs = [];
      let curInFlight = 0;
      let maxInFlight = 0;
      let detailDelayMs = 35;
      const holdIds = new Set();
      const held = new Map();
      let resolveTriage = null;
      const client = {
        fetch(url, init = {}) {
          const method = (init.method || 'GET').toUpperCase();
          if (method !== 'GET') return new Promise((r) => { resolveTriage = r; });
          const m = /^\\/api\\/tasks\\/([^?]+)/.exec(url);
          if (m && m[1] !== 'summary') {
            const id = decodeURIComponent(m[1]);
            curInFlight += 1;
            if (curInFlight > maxInFlight) maxInFlight = curInFlight;
            let done = false;
            const end = () => { if (!done) { done = true; curInFlight -= 1; } };
            const rec = { id, url, priority: init.priority || '', aborted: false };
            init.signal?.addEventListener('abort', () => { rec.aborted = true; end(); }, { once: true });
            detReqs.push(rec);
            return new Promise((resolve) => {
              const finish = (resp) => { end(); resolve(resp || jsonRes(mkDetail(id), 200, 'W/"u1:1:alice:0001"')); };
              if (holdIds.has(id)) { held.set(id, finish); return; }
              setTimeout(() => finish(), detailDelayMs);
            });
          }
          if (url.includes('/summary')) {
            return Promise.resolve(jsonRes({ ok: true, store_id: 'default', preset: 'needs_you', count: 7, default_tab: 'global' }));
          }
          const sid = url.includes('store_id=sec') ? 'sec' : 'default';
          return Promise.resolve(jsonRes({
            ok: true, store_id: sid, tasks: allRows, total: allRows.length,
            proposals: [], triage_items: triageItems, inbox_items: [],
          }));
        },
      };

      const shifts = [];
      const po = new PerformanceObserver((l) => {
        for (const e of l.getEntries()) if (!e.hadRecentInput) shifts.push(e.value);
      });
      po.observe({ type: 'layout-shift', buffered: false });
      const resetCls = () => { po.takeRecords(); shifts.length = 0; };
      const readCls = () => {
        for (const e of po.takeRecords()) if (!e.hadRecentInput) shifts.push(e.value);
        return Number(shifts.reduce((a, b) => a + b, 0).toFixed(5));
      };
      const loafs = [];
      let loafPo = null;
      let loafSince = 0;
      try {
        loafPo = new PerformanceObserver((l) => { for (const e of l.getEntries()) if (e.startTime >= loafSince && e.duration > 50) loafs.push(e.duration); });
        loafPo.observe({ type: 'long-animation-frame', buffered: false });
      } catch {}

      const splitEl = document.getElementById('split');
      const boardSlot = document.getElementById('pane-tasks');
      const detailSlot = document.getElementById('pane-task-detail');
      let watchFlash = false;
      let flashes = 0;
      const mo = new MutationObserver(() => {
        if (!watchFlash) return;
        const d = detailSlot.querySelector('.imp-tasks-detail');
        if (d && (d.querySelector('imp-skeleton') || d.dataset.loadState === 'skeleton' || d.dataset.loadState === 'quiet')) flashes += 1;
      });
      mo.observe(detailSlot, { childList: true, subtree: true, attributes: true });
      const resetFlash = () => { mo.takeRecords(); flashes = 0; watchFlash = true; };

      const ac = new AbortController();
      const subs = new Set();
      const localStore = new Map();
      let params = { view: 'tasks', tab: 'global' };
      const sync = reactive.signal({ phase: 'live', lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0, uiUpdateAvailable: null, storeId: 'default', authRequired: false });
      const mkCtx = (paneId) => ({
        paneId,
        params: { get value() { return params; }, peek: () => params, subscribe: (fn) => { subs.add(fn); return () => subs.delete(fn); } },
        state: { sync, local: (_t, k, init) => { if (!localStore.has(k)) localStore.set(k, reactive.signal(init)); return localStore.get(k); } },
        theme: reactive.signal({ id: 'terminal-one-dark', scheme: 'dark', contrast: 'normal', density: 1, textScale: 1, motionScale: 1, reducedMotion: false, forcedColors: false }),
        signal: ac.signal, registerCommand: () => {}, dispatch: async () => undefined,
      });
      const navigate = (next) => {
        const merged = { ...params, ...next };
        for (const [k, v] of Object.entries(merged)) if (v === '') delete merged[k];
        params = merged;
        const hasTask = Boolean(params.task);
        splitEl.dataset.hasTask = String(hasTask);
        detailSlot.hidden = !hasTask;
        for (const fn of [...subs]) fn(params);
      };
      const hostCmds = new Map();
      const keyEngine = keyMod.createKeyEngine({
        preset: 'minimal',
        target: document,
        signal: ac.signal,
        getDoor: (id) => hostCmds.get(id)?.door ?? 'read',
        onDispatch: (req) => { hostCmds.get(req.command)?.run(req.args ?? {}, { source: 'keyboard', target: req.target }); },
      });
      keyEngine.setContext('view.id', 'tasks');
      keyEngine.register(${JSON.stringify(TASKS_SHORTCUTS)}.filter((s) => s.chord).map((s) => ({
        chord: s.chord, command: s.command, when: s.when, layer: 'plugin',
      })), { signal: ac.signal });
      const registerCommand = (spec, sig) => {
        hostCmds.set(spec.id, spec);
        const off = () => { if (hostCmds.get(spec.id) === spec) hostCmds.delete(spec.id); };
        sig?.addEventListener('abort', off, { once: true });
        return off;
      };
      const host = { client, offlineCache, state: { sync }, getViewerUserName: () => 'alice', navigate, keyEngine, registerCommand };
      const board = tasksPlugin.mountTasksBoard(boardSlot, mkCtx('pane:tasks'), host);
      const detail = tasksPlugin.mountTasksDetail(detailSlot, mkCtx('pane:task-detail'), host);

      await waitUntil(() => Boolean(boardSlot.querySelector('[data-task-id="ny-1"]')), 'board rendered');
      loafSince = performance.now();
      loafPo?.takeRecords(); loafs.length = 0;

      // 1) M2.2: no competing ad-hoc top-5 idle warmer inside Tasks (Workbench owns top-3 idleWarm).
      await sleep(350);
      const idleIds = detReqs.map((r) => r.id);
      const idleMaxInFlight = maxInFlight;
      const idleAllLow = detReqs.every((r) => r.priority === 'low');
      const idleCachedCount = idleIds.filter((id) => pages.has('tasks:detail:' + id)).length;
      for (const e of loafPo?.takeRecords() || []) if (e.startTime >= loafSince && e.duration > 50) loafs.push(e.duration);
      const idleLoafOver50 = loafs.length;
      const scrollEl = boardSlot.querySelector('.imp-tasks-scroll');
      const contentEl = boardSlot.querySelector('.imp-tasks-content');
      const isVirtual = scrollEl.dataset.hasVirtual === 'true';

      // 2) Action-button exclusion + touch hover + 0ms triage dismiss.
      const beforeAction = detReqs.length;
      const ny7 = boardSlot.querySelector('[data-task-id="ny-7"]');
      const ip1 = boardSlot.querySelector('[data-task-id="ip-1"]');
      const ip1Link = ip1?.querySelector('.imp-tasks-card-title-btn a');
      const trAcc = boardSlot.querySelector('[data-triage-id="tr-1"] [data-action="accept"]');
      for (const ctrl of [ny7.querySelector('[data-action="accept"]'), ny7.querySelector('[data-action="defer"]'), ip1Link, trAcc].filter(Boolean)) {
        ctrl.dispatchEvent(new PointerEvent('pointerover', { bubbles: true, pointerType: 'mouse' }));
        await sleep(100);
        ctrl.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0, isPrimary: true, pointerType: 'mouse' }));
      }
      ny7.dispatchEvent(new PointerEvent('pointerover', { bubbles: true, pointerType: 'touch' }));
      await sleep(100);
      const actionGets = detReqs.length - beforeAction;
      trAcc.click();
      const triageDismissed0ms = !boardSlot.querySelector('[data-triage-id="tr-1"]');
      triageItems = [];
      resolveTriage?.(jsonRes({ ok: true }));
      await sleep(80);
      await waitUntil(() => curInFlight === 0, 'post-triage settle');

      // 3) Scroll into virtualized in_progress rows; 10+ row < 80ms pointer & j/k sweeps = 0 GETs.
      await waitUntil(() => curInFlight === 0, 'post-mutation settled');
      scrollEl.scrollTop = 1400;
      await raf2();
      const ipCards = [...contentEl.querySelectorAll('.imp-tasks-card')].filter((c) => c.dataset.taskId?.startsWith('ip-'));
      const beforePtr = detReqs.length;
      for (let i = 0; i < 12; i += 1) {
        const c = ipCards[i % ipCards.length];
        const nx = ipCards[(i + 1) % ipCards.length];
        c.dispatchEvent(new PointerEvent('pointerover', { bubbles: true, pointerType: 'mouse' }));
        await sleep(8);
        c.dispatchEvent(new PointerEvent('pointerout', { bubbles: true, pointerType: 'mouse', relatedTarget: i === 11 ? null : nx }));
      }
      contentEl.dispatchEvent(new PointerEvent('pointerleave', { bubbles: false }));
      await sleep(120);
      const ptrSweepGets = detReqs.length - beforePtr;

      const beforeJk = detReqs.length;
      for (let i = 0; i < 32; i += 1) {
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'j', code: 'KeyJ', bubbles: true, cancelable: true }));
        await sleep(8);
      }
      for (let i = 0; i < 2; i += 1) {
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', code: 'KeyK', bubbles: true, cancelable: true }));
        await sleep(8);
      }
      document.activeElement?.blur?.();
      await sleep(120);
      const jkSweepGets = detReqs.length - beforeJk;

      // 4) >= 80ms hover dwell -> 1 GET -> frame-0 full open (0 flash, 0 dup GET, CLS = 0).
      detailDelayMs = 15;
      // Warm ny-1 on intent and verify it opens on frame 0 with 0 extra GET, then dock an in_progress baseline
      // (synthetic .click() lacks hadRecentInput, so switching todo/triage -> in_progress controls shifts once on frame 0).
      const detEl = detailSlot.querySelector('.imp-tasks-detail');
      const savedScroll = scrollEl.scrollTop;
      scrollEl.scrollTop = 0;
      await raf2();
      boardSlot.querySelector('[data-task-id="ny-1"]').dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0, isPrimary: true, pointerType: 'mouse' }));
      await waitUntil(() => detReqs.some((r) => r.id === 'ny-1') && curInFlight === 0, 'ny-1 warmed');
      await sleep(20);
      scrollEl.scrollTop = savedScroll;
      await raf2();
      const ny1Before = detReqs.filter((r) => r.id === 'ny-1').length;
      navigate({ task: 'ny-1' });
      const idleOpenFrame0 = detEl.dataset.loadState === 'content' && !detEl.dataset.seeded && Boolean(detEl.querySelector('[data-msg-id="m-ny-1"]'));
      await raf2();
      const idleOpenExtraGets = detReqs.filter((r) => r.id === 'ny-1').length - ny1Before;
      navigate({ task: 'ip-1' });
      await waitUntil(() => Boolean(detEl.querySelector('[data-msg-id="m-ip-1"]')) && curInFlight === 0, 'dock ip-1');
      await raf2();
      await sleep(240);
      const pickColdIp = () => [...contentEl.querySelectorAll('.imp-tasks-card')].find((c) => c.dataset.taskId?.startsWith('ip-') && !detReqs.some((r) => r.id === c.dataset.taskId));
      const hCard = pickColdIp();
      const hId = hCard.dataset.taskId;
      hCard.dispatchEvent(new PointerEvent('pointerover', { bubbles: true, pointerType: 'mouse' }));
      await waitUntil(() => detReqs.some((r) => r.id === hId) && curInFlight === 0, 'hover dwell ' + hId);
      resetFlash(); resetCls();
      const tH0 = performance.now();
      hCard.click();
      const hoverOpenMs = Number((performance.now() - tH0).toFixed(2));
      const hoverFrame0Full = detEl.dataset.loadState === 'content' && !detEl.dataset.seeded && Boolean(detEl.querySelector('[data-msg-id="m-' + hId + '"]')) && !detEl.querySelector('imp-skeleton');
      await raf2();
      await sleep(80);
      const hoverFlashes = flashes;
      const hoverCls = readCls();
      const hoverGets = detReqs.filter((r) => r.id === hId).length;
      await sleep(180);

      // 5) >= 80ms j/k dwell -> 1 GET -> Enter frame-0 full open (0 flash, 0 dup GET, CLS = 0).
      let jkId = '';
      for (let i = 0; i < 6; i += 1) {
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'j', code: 'KeyJ', bubbles: true, cancelable: true }));
        jkId = document.activeElement?.dataset?.taskId || '';
        if (jkId.startsWith('ip-') && !detReqs.some((r) => r.id === jkId)) break;
      }
      await waitUntil(() => detReqs.some((r) => r.id === jkId) && curInFlight === 0, 'jk dwell ' + jkId);
      resetFlash(); resetCls();
      const tJ0 = performance.now();
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }));
      const jkOpenMs = Number((performance.now() - tJ0).toFixed(2));
      const jkFrame0Full = detEl.dataset.loadState === 'content' && !detEl.dataset.seeded && Boolean(detEl.querySelector('[data-msg-id="m-' + jkId + '"]')) && !detEl.querySelector('imp-skeleton');
      await raf2();
      await sleep(80);
      const jkFlashes = flashes;
      const jkCls = readCls();
      const jkGets = detReqs.filter((r) => r.id === jkId).length;
      await sleep(180);

      // 6) 0ms primary pointerdown + immediate click coalescing = 1 GET.
      const pdCard = pickColdIp();
      const pdId = pdCard.dataset.taskId;
      holdIds.add(pdId);
      resetFlash(); resetCls();
      pdCard.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0, isPrimary: true, pointerType: 'mouse' }));
      pdCard.click();
      await sleep(15);
      const pdRec = detReqs.find((r) => r.id === pdId);
      const pdAborted = Boolean(pdRec?.aborted);
      held.get(pdId)?.();
      holdIds.delete(pdId);
      await waitUntil(() => Boolean(detEl.querySelector('[data-msg-id="m-' + pdId + '"]')), 'pd full ' + pdId);
      await raf2();
      const pdFull = detEl.textContent.includes('Full CDP body for ' + pdId);
      const pdFlashes = flashes;
      const pdCls = readCls();
      const pdGets = detReqs.filter((r) => r.id === pdId).length;
      watchFlash = false;

      // 7) Live Chrome gates (offline, saveData, slow-2g, 2g, 3g, hidden, data-pane-hidden) = 0 GETs + MutationObserver abort.
      const shell = boardSlot.querySelector('.imp-tasks-shell');
      const gCard = pickColdIp();
      const beforeGates = detReqs.length;
      const gateToggles = [
        [() => { onLine = false; }, () => { onLine = true; }],
        [() => { saveData = true; }, () => { saveData = false; }],
        [() => { effectiveType = 'slow-2g'; }, () => { effectiveType = '4g'; }],
        [() => { effectiveType = '2g'; }, () => { effectiveType = '4g'; }],
        [() => { docHidden = true; }, () => { docHidden = false; }],
        [() => { shell.dataset.paneHidden = 'true'; }, () => { delete shell.dataset.paneHidden; }],
      ];
      for (const [on, off] of gateToggles) {
        on();
        gCard.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0, isPrimary: true }));
        gCard.dispatchEvent(new PointerEvent('pointerover', { bubbles: true, pointerType: 'mouse' }));
        off();
      }
      await sleep(100);
      const gateGets = detReqs.length - beforeGates;

      const startHeld = (card) => {
        const id = card.dataset.taskId;
        holdIds.add(id);
        card.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0, isPrimary: true }));
        return { id, rec: detReqs.findLast((r) => r.id === id) };
      };
      const ph = startHeld(pickColdIp());
      shell.dataset.paneHidden = 'true';
      await Promise.resolve(); await Promise.resolve();
      const paneHiddenAborted = Boolean(ph.rec?.aborted);
      held.get(ph.id)?.(); holdIds.delete(ph.id);
      delete shell.dataset.paneHidden;
      await Promise.resolve();

      // 8) Sync abort & no-leak on store switch, 401, and BroadcastChannel purges.
      const st = startHeld(pickColdIp());
      sync.value = { ...sync.peek(), storeId: 'sec', lastSeq: 1 };
      const storeAborted = Boolean(st.rec?.aborted);
      held.get(st.id)?.(); holdIds.delete(st.id);
      await sleep(30);
      const storeLeaked = tasksPlugin.getTasksDetailLruKeys(client).includes(st.id) || pages.has('tasks:detail:' + st.id);
      await waitUntil(() => Boolean(boardSlot.querySelector('[data-task-id="ny-7"]')), 'sec loaded');

      const a1 = startHeld(boardSlot.querySelector('[data-task-id="ny-6"]'));
      const a2 = startHeld(boardSlot.querySelector('[data-task-id="ny-7"]'));
      held.get(a1.id)?.(jsonRes({ error: 'expired' }, 401));
      await sleep(20);
      const auth401Aborted = !a2.rec || Boolean(a2.rec.aborted);
      const beforeAfter401 = detReqs.length;
      boardSlot.querySelector('[data-task-id="ny-5"]')?.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0, isPrimary: true }));
      const auth401Blocked = !('canTasksPrefetch' in tasksPlugin) && detReqs.length === beforeAfter401;
      held.get(a2.id)?.(); holdIds.delete(a1.id); holdIds.delete(a2.id);
      await sleep(20);
      const auth401Leaked = tasksPlugin.getTasksDetailLruKeys(client).includes(a2.id) || pages.has('tasks:detail:sec%3A' + a2.id);

      // Re-auth via board refresh, then test BroadcastChannel cache-purge & purge.
      await board.refresh();
      await waitUntil(() => Boolean(boardSlot.querySelector('[data-task-id="ny-6"]')), 're-auth loaded');
      const bc1 = startHeld(boardSlot.querySelector('[data-task-id="ny-6"]'));
      const putsBc1 = puts;
      const ch1 = new BroadcastChannel('imp-ui-v2:cache-purge');
      ch1.postMessage({ dbName: partition.dbName, instanceId: partition.instanceId });
      ch1.close();
      await waitUntil(() => Boolean(bc1.rec?.aborted), 'bc cache-purge abort');
      const bcCacheAborted = Boolean(bc1.rec?.aborted);
      held.get(bc1.id)?.(); holdIds.delete(bc1.id);
      await sleep(20);
      const bcCacheLeaked = tasksPlugin.getTasksDetailLruKeys(client).includes(bc1.id) || puts !== putsBc1;

      await board.refresh();
      await waitUntil(() => Boolean(boardSlot.querySelector('[data-task-id="ny-7"]')), 'post-bc1 loaded');
      const bc2 = startHeld(boardSlot.querySelector('[data-task-id="ny-7"]'));
      const putsBc2 = puts;
      const ch2 = new BroadcastChannel('imp-ui-v2:purge');
      ch2.postMessage({ instanceId: partition.instanceId });
      ch2.close();
      await waitUntil(() => Boolean(bc2.rec?.aborted), 'bc purge abort');
      const bcPurgeAborted = Boolean(bc2.rec?.aborted);
      held.get(bc2.id)?.(); holdIds.delete(bc2.id);
      await sleep(20);
      const bcPurgeLeaked = tasksPlugin.getTasksDetailLruKeys(client).includes(bc2.id) || puts !== putsBc2;

      po.disconnect(); loafPo?.disconnect(); mo.disconnect();
      board.dispose(); detail.dispose(); ac.abort();
      return {
        idleIds, idleMaxInFlight, idleAllLow, idleCachedCount, idleLoafOver50, idleOpenFrame0, idleOpenExtraGets, isVirtual,
        ptrSweepGets, jkSweepGets, actionGets, triageDismissed0ms,
        hoverGets, hoverOpenMs, hoverFrame0Full, hoverFlashes, hoverCls,
        jkGets, jkOpenMs, jkFrame0Full, jkFlashes, jkCls,
        pdGets, pdAborted, pdFull, pdFlashes, pdCls,
        gateGets, paneHiddenAborted,
        storeAborted, storeLeaked, auth401Aborted, auth401Blocked, auth401Leaked,
        bcCacheAborted, bcCacheLeaked, bcPurgeAborted, bcPurgeLeaked,
      };
    })()`);

    console.log(`S7B_CDP_RECEIPTS ${JSON.stringify(res)}`);
    assert.equal(res.isVirtual, true);
    assert.equal(res.idleIds.length, 0, `expected 0 ad-hoc Tasks idle warms, got ${JSON.stringify(res.idleIds)}`);
    assert.ok(res.idleMaxInFlight <= 1, `maxInFlight=${res.idleMaxInFlight}`);
    assert.equal(res.idleAllLow, true);
    assert.equal(res.idleCachedCount, 0);
    assert.equal(res.idleOpenFrame0, true);
    assert.equal(res.idleOpenExtraGets, 0);
    assert.equal(res.ptrSweepGets, 0, '12-row <80ms pointer sweep = 0 GETs');
    assert.equal(res.jkSweepGets, 0, '34-step <80ms j/k sweep = 0 GETs');
    assert.equal(res.actionGets, 0, 'action/link/triage/touch hover = 0 GETs');
    assert.equal(res.triageDismissed0ms, true);
    assert.equal(res.hoverGets, 1);
    assert.equal(res.hoverFrame0Full, true);
    assert.equal(res.hoverFlashes, 0);
    assert.equal(res.hoverCls, 0);
    assert.equal(res.jkGets, 1);
    assert.equal(res.jkFrame0Full, true);
    assert.equal(res.jkFlashes, 0);
    assert.equal(res.jkCls, 0);
    assert.equal(res.pdGets, 1);
    assert.equal(res.pdAborted, false);
    assert.equal(res.pdFull, true);
    assert.equal(res.pdFlashes, 0);
    assert.equal(res.pdCls, 0);
    assert.equal(res.gateGets, 0);
    assert.equal(res.paneHiddenAborted, true);
    assert.equal(res.storeAborted, true);
    assert.equal(res.storeLeaked, false);
    assert.equal(res.auth401Aborted, true);
    assert.equal(res.auth401Blocked, true);
    assert.equal(res.auth401Leaked, false);
    assert.equal(res.bcCacheAborted, true);
    assert.equal(res.bcCacheLeaked, false);
    assert.equal(res.bcPurgeAborted, true);
    assert.equal(res.bcPurgeLeaked, false);
    assert.deepEqual(errors, []);
  });

  it('task-353: applies 0ms optimistic approval, inbox, review Approve & detail mutations with 500/409 rollback and in-place toast morph', async () => {
    const now = Date.now();
    emptyNeedsYou = false;
    mutations.length = 0;
    errors.length = 0;
    heldMutations.length = 0;
    holdMutationPaths = new Set(['/api/tasks/t-rev', '/api/inbox/ap-opt-1/respond', '/api/inbox/ib-opt-1/respond']);
    mockApprovals = [{
      id: 'ap-opt-1', node_version: 1, kind: 'tool_access_request', inbox_kind: 'tool_access_request', status: 'pending',
      agent: 'agent:w1', tool: 'run_shell_command', scope: 'net:example.com', action: 'net', target: 'example.com',
      domain: 'example.com', command: 'curl https://example.com', reason: 'Read docs', ttl_secs: 1800,
      task_id: null, task_title: null, updated_ms: now - 1000,
    }];
    mockInboxItems = [{
      id: 'ib-opt-1', reason: 'decision', kind: 'question', title: 'Pick channel', ask: 'Use fast lane?',
      options: ['Fast', 'Safe'], one_way: false, updated_at: now - 900,
    }];
    try {
      await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await send('Page.navigate', { url: `${origin}/?view=tasks&tab=global` });
      await waitFor(`Boolean(document.querySelector('[data-approval-id="ap-opt-1"]') && document.querySelector('[data-inbox-id="ib-opt-1"]') && document.querySelector('[data-task-id="t-rev"]'))`, 'cards rendered');

      // 1. Approval Allow once -> 0ms dismiss + info toast -> 500 rollback + danger + Retry (same node).
      const ap0 = await evalJs<{ gone: boolean; tone: string; dur: number }>(`(() => {
        document.querySelector('[data-approval-id="ap-opt-1"] [data-decision="allow_once"]').click();
        const t = [...document.querySelectorAll('imp-toast')].filter((e) => !e.dismissed).at(-1);
        window.__tAp = t;
        return { gone: !document.querySelector('[data-approval-id="ap-opt-1"]'), tone: t?.tone ?? '', dur: t?.duration ?? -1 };
      })()`);
      assert.deepEqual(ap0, { gone: true, tone: 'info', dur: 0 });
      for (let i = 0; i < 40 && !heldMutations.length; i++) await new Promise((r) => setTimeout(r, 20));
      heldMutations.shift()!.reply(500, { ok: false, error: 'RPC down' });
      await waitFor(`Boolean(document.querySelector('[data-approval-id="ap-opt-1"]')) && window.__tAp?.tone === 'danger' && window.__tAp?.action === 'Retry'`, 'approval 500 rollback');

      // 2. Review Approve -> 0ms dismiss -> 409 rollback + warn (same node).
      const rev0 = await evalJs<{ gone: boolean; tone: string }>(`(() => {
        document.querySelector('[data-part="needs-you"] [data-task-id="t-rev"] [data-action="approve"]').click();
        const t = [...document.querySelectorAll('imp-toast')].filter((e) => !e.dismissed).at(-1);
        window.__tRev = t;
        return { gone: !document.querySelector('[data-part="needs-you"] [data-task-id="t-rev"]'), tone: t?.tone ?? '' };
      })()`);
      assert.deepEqual(rev0, { gone: true, tone: 'info' });
      for (let i = 0; i < 40 && !heldMutations.length; i++) await new Promise((r) => setTimeout(r, 20));
      heldMutations.shift()!.reply(409, { ok: false, error: 'stale version' });
      await waitFor(`Boolean(document.querySelector('[data-part="needs-you"] [data-task-id="t-rev"]')) && window.__tRev?.tone === 'warn'`, 'review 409 rollback');

      // 3. Inbox option -> 0ms dismiss -> 200 ok (same node).
      const ib0 = await evalJs<{ gone: boolean; tone: string }>(`(() => {
        document.querySelector('[data-inbox-id="ib-opt-1"] [data-action="option:0"]').click();
        const t = [...document.querySelectorAll('imp-toast')].filter((e) => !e.dismissed).at(-1);
        window.__tIb = t;
        return { gone: !document.querySelector('[data-inbox-id="ib-opt-1"]'), tone: t?.tone ?? '' };
      })()`);
      assert.deepEqual(ib0, { gone: true, tone: 'info' });
      for (let i = 0; i < 40 && !heldMutations.length; i++) await new Promise((r) => setTimeout(r, 20));
      mockInboxItems = [];
      heldMutations.shift()!.reply(200, { ok: true });
      await waitFor(`window.__tIb?.tone === 'ok' && window.__tIb?.message === 'Response sent'`, 'inbox 200 settle');

      // 4. tasks.detail Approve -> 0ms status=approved + info toast -> 500 rollback to in_review + danger.
      await evalJs(`window.__t183.setParams({ view: 'tasks', tab: 'global', task: 't-rev' })`);
      await waitFor(`[...document.querySelectorAll('#pane-task-detail imp-button')].some((b) => b.textContent.trim() === 'Approve')`, 'detail Approve ready');
      const det0 = await evalJs<{ status: string; tone: string }>(`(() => {
        [...document.querySelectorAll('#pane-task-detail imp-button')].find((b) => b.textContent.trim() === 'Approve').click();
        const t = [...document.querySelectorAll('imp-toast')].filter((e) => !e.dismissed).at(-1);
        window.__tDet = t;
        return { status: document.querySelector('#pane-task-detail [data-task-field="status"]')?.value ?? '', tone: t?.tone ?? '' };
      })()`);
      assert.deepEqual(det0, { status: 'approved', tone: 'info' });
      for (let i = 0; i < 40 && !heldMutations.length; i++) await new Promise((r) => setTimeout(r, 20));
      heldMutations.shift()!.reply(500, { ok: false, error: 'detail boom' });
      await waitFor(`document.querySelector('#pane-task-detail [data-task-field="status"]')?.value === 'in_review' && window.__tDet?.tone === 'danger'`, 'detail 500 rollback');
      assert.deepEqual(errors.filter((e) => !e.includes('500') && !e.includes('409')), []);
    } finally {
      while (heldMutations.length > 0) heldMutations.shift()!.reply(200, { ok: true });
      holdMutationPaths = new Set();
      mockInboxItems = [];
      mockApprovals = [];
    }
  });

  it('task-fw-c4040adaa46c3252: renders Unblock lead-nudge on stalled/blocked cards & detail with 0ms morph, rollback, >=44px targets & 0px overflow', async () => {
    const now = Date.now();
    emptyNeedsYou = false;
    mutations.length = 0;
    errors.length = 0;
    heldMutations.length = 0;
    holdMutationPaths = new Set(['/api/tasks/t-quiet-rev/nudge', '/api/tasks/t-dep-blk/nudge']);
    mockExtraTasks = [
      {
        id: 't-quiet-rev', title: 'Quiet review awaiting sign-off', status: 'in_review', priority: 1, version: 4,
        areas: ['eval'], dispatched_worker: 'agent:worker-quiet', active_form: 'Awaiting delta review on chg-42',
        steps: ['[x] s1', '[x] s2'], updated_at: now - 3 * 3_600_000, attention_reason: 'stalled',
        attention: {
          reason: 'stalled', ask: 'No task update for 3h while in review (30m threshold)',
          unblocks_count: 0, since_ms: now - 3 * 3_600_000, stall_kind: 'idle_past_sla',
          stall: { stage: 'in_review', label: 'Quiet in review', sla_ms: 1_800_000 },
          inline_actions: ['defer', 'park'],
        },
      },
      {
        id: 't-ext-blk', title: 'External failure blocked stall', status: 'blocked', blocked_kind: 'external',
        blocked_reason: 'Upstream registry timeout', priority: 1, version: 2, areas: ['ui'],
        updated_at: now - 600_000, attention_reason: 'stalled',
        attention: {
          reason: 'stalled', ask: 'Blocked on an external failure',
          unblocks_count: 1, since_ms: now - 600_000, stall_kind: 'retry_capped',
          stall: { stage: 'external', label: 'External failure', cause: 'Upstream registry timeout' },
          inline_actions: ['unblock', 'retry', 'park', 'defer'],
        },
      },
    ];
    try {
      await send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
      await send('Page.navigate', { url: `${origin}/?view=tasks&tab=global` });
      await waitFor(`Boolean(document.querySelector('[data-task-id="t-quiet-rev"] [data-action="nudge-unblock"]') && document.querySelector('[data-task-id="t-dep-blk"] [data-action="nudge-unblock"]'))`, 'nudge buttons rendered');

      const labels = await evalJs<{ quiet: string[]; ext: string[] }>(`({
        quiet: [...document.querySelectorAll('[data-task-id="t-quiet-rev"] .imp-tasks-options-row imp-button')].map((b) => b.textContent.trim()),
        ext: [...document.querySelectorAll('[data-task-id="t-ext-blk"] .imp-tasks-options-row imp-button')].map((b) => b.textContent.trim()),
      })`);
      assert.deepEqual(labels.quiet, ['Details', 'Unblock', 'Defer 4h', 'Park']);
      assert.deepEqual(labels.ext, ['Resume', 'Unblock', 'Retry', 'Details', 'Park', 'Defer 4h']);

      const auditVp = async (width: number, height: number, mobile: boolean, tag: string) => {
        await send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: mobile ? 2 : 1, mobile });
        await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
        const g = await evalJs<{ docOv: number; scOv: number; small: string[]; count: number }>(`(() => {
          const sc = document.querySelector('#pane-tasks .imp-tasks-scroll');
          const btns = [...document.querySelectorAll('.imp-tasks-options-row > imp-button')];
          const small = [];
          let count = 0;
          for (const b of btns) {
            const r = b.getBoundingClientRect();
            if (r.width === 0 && r.height === 0) continue;
            if (b.dataset.action === 'nudge-unblock') count += 1;
            if (${mobile} && (r.width < 43.5 || r.height < 43.5)) small.push(b.dataset.action + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
          }
          return {
            docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            scOv: sc ? sc.scrollWidth - sc.clientWidth : 0,
            small,
            count,
          };
        })()`);
        assert.ok(g.docOv <= 0, `${tag} docOv=${g.docOv}`);
        assert.ok(g.scOv <= 0, `${tag} scOv=${g.scOv}`);
        assert.deepEqual(g.small, [], `${tag} touch targets < 44px`);
        assert.ok(g.count >= 1, `${tag} visible nudge button`);
      };
      await auditVp(375, 812, true, 'nudge-375');
      await auditVp(443, 862, true, 'nudge-443');
      if (process.env['IMP_NUDGE_SHOT_DIR']) {
        mkdirSync(process.env['IMP_NUDGE_SHOT_DIR'], { recursive: true });
        await evalJs(`document.querySelector('[data-task-id="t-quiet-rev"]').scrollIntoView({ block: 'start' })`);
        await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
        const s = await send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
        writeFileSync(`${process.env['IMP_NUDGE_SHOT_DIR']}/nudge-443.png`, Buffer.from(s.data, 'base64'));
      }
      await auditVp(1440, 900, false, 'nudge-1440');

      // 0ms click -> Nudged + disabled + preserveDom + overlay intact -> 500 rollback -> danger -> retry 200 -> ok.
      const n0 = await evalJs<{ sameCard: boolean; sameBtn: boolean; text: string; dis: boolean; hasOv: boolean; tone: string }>(`(() => {
        const card = document.querySelector('[data-task-id="t-quiet-rev"]');
        const btn = card.querySelector('[data-action="nudge-unblock"]');
        btn.click();
        btn.click();
        const t = [...document.querySelectorAll('imp-toast')].filter((e) => !e.dismissed).at(-1);
        window.__tNudge = t;
        return {
          sameCard: card === document.querySelector('[data-task-id="t-quiet-rev"]'),
          sameBtn: btn === card.querySelector('[data-action="nudge-unblock"]'),
          text: btn.textContent.trim(),
          dis: btn.disabled,
          hasOv: Boolean(btn.querySelector(':scope > [data-part="overlay"]')),
          tone: t?.tone ?? '',
        };
      })()`);
      assert.deepEqual(n0, { sameCard: true, sameBtn: true, text: 'Nudged', dis: true, hasOv: true, tone: 'info' });
      for (let i = 0; i < 40 && !heldMutations.length; i++) await new Promise((r) => setTimeout(r, 20));
      assert.equal(heldMutations.length, 1, 'double-tap sends 1 POST');
      assert.ok(typeof heldMutations[0]!.body['client_op_id'] === 'string');
      heldMutations.shift()!.reply(500, { ok: false, error: 'nudge boom' });
      await waitFor(`document.querySelector('[data-task-id="t-quiet-rev"] [data-action="nudge-unblock"]')?.textContent.trim() === 'Unblock' && window.__tNudge?.tone === 'danger'`, 'nudge 500 rollback');

      await evalJs(`(() => {
        document.querySelector('[data-task-id="t-quiet-rev"] [data-action="nudge-unblock"]').click();
        window.__tNudge2 = [...document.querySelectorAll('imp-toast')].filter((e) => !e.dismissed).at(-1);
      })()`);
      for (let i = 0; i < 40 && !heldMutations.length; i++) await new Promise((r) => setTimeout(r, 20));
      const nudgedAt = Date.now();
      mockExtraTasks = mockExtraTasks.map((t) => t['id'] === 't-quiet-rev' ? { ...t, version: 5, last_nudged_at_ms: nudgedAt } : t);
      heldMutations.shift()!.reply(200, { ok: true, nudged: true, cooldown: false, last_nudged_at_ms: nudgedAt, node_version: 5 });
      await waitFor(`window.__tNudge2?.tone === 'ok' && document.querySelector('[data-task-id="t-quiet-rev"] [data-action="nudge-unblock"]')?.textContent.trim() === 'Nudged'`, 'nudge 200 settle');
      assert.equal(await evalJs<boolean>(`document.querySelector('[data-task-id="t-quiet-rev"] [data-action="nudge-unblock"]').disabled`), true);

      // Detail drawer for blocked task exposes Unblock and nudges at 0ms -> 409 warn rollback.
      await evalJs(`window.__t183.setParams({ view: 'tasks', tab: 'global', task: 't-dep-blk' })`);
      await waitFor(`Boolean(document.querySelector('#pane-task-detail .imp-tasks-detail-blocker [data-action="nudge-unblock"]'))`, 'detail blocker Unblock');
      await auditVp(1440, 900, false, 'nudge-detail-1440');
      if (process.env['IMP_NUDGE_SHOT_DIR']) {
        const s = await send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
        writeFileSync(`${process.env['IMP_NUDGE_SHOT_DIR']}/nudge-1440.png`, Buffer.from(s.data, 'base64'));
      }
      const d0 = await evalJs<{ text: string; dis: boolean; tone: string }>(`(() => {
        document.querySelector('#pane-task-detail .imp-tasks-detail-blocker [data-action="nudge-unblock"]').click();
        const b = document.querySelector('#pane-task-detail .imp-tasks-detail-blocker [data-action="nudge-unblock"]');
        const t = [...document.querySelectorAll('imp-toast')].filter((e) => !e.dismissed).at(-1);
        window.__tDetN = t;
        return { text: b?.textContent.trim() ?? '', dis: Boolean(b?.disabled), tone: t?.tone ?? '' };
      })()`);
      assert.deepEqual(d0, { text: 'Nudged', dis: true, tone: 'info' });
      for (let i = 0; i < 40 && !heldMutations.length; i++) await new Promise((r) => setTimeout(r, 20));
      heldMutations.shift()!.reply(409, { ok: false, error: 'closed' });
      await waitFor(`document.querySelector('#pane-task-detail .imp-tasks-detail-blocker [data-action="nudge-unblock"]')?.textContent.trim() === 'Unblock' && window.__tDetN?.tone === 'warn'`, 'detail nudge 409 rollback');
      assert.deepEqual(errors.filter((e) => !e.includes('500') && !e.includes('409')), []);
    } finally {
      while (heldMutations.length > 0) heldMutations.shift()!.reply(200, { ok: true });
      holdMutationPaths = new Set();
      mockExtraTasks = [];
    }
  });

  it('task-fw-e7dc8830aaba34c7: renders calm collapsed Auto-handling disclosure, keeps halted tasks in Stalled / Failed, 0px overflow & CLS <= 0.01', async () => {
    const now = Date.now();
    errors.length = 0;
    mutations.length = 0;
    emptyNeedsYou = false;
    mockExtraTasks = [
      {
        id: 't-ah-worker', title: 'Long-running worker task', status: 'in_progress', priority: 1, version: 2,
        areas: ['tasks'], dispatched_worker: 'agent:worker-long', active_form: 'Running suite',
        updated_at: now - 2_400_000, attention_reason: null, attention: null,
        auto_handling: {
          kind: 'long_running', label: 'Long-running',
          summary: 'Still running — no task update for 40m (30m threshold)',
          unblocks_count: 1, since_ms: now - 2_400_000, stall_kind: 'idle_past_sla',
          stall: { stage: 'in_progress', label: 'Long-running', sla_ms: 1_800_000, actor: 'agent:worker-long', actor_state: 'working', actor_tool: 'run_shell_command' },
          inline_actions: ['retry', 'park', 'defer'],
        },
      },
      {
        id: 't-ah-rev', title: 'Long-running reviewer task', status: 'in_review', priority: 1, version: 3,
        areas: ['ui'], dispatched_reviewer: 'agent:rev-long',
        updated_at: now - 2_400_000, attention_reason: null, attention: null,
        auto_handling: {
          kind: 'long_running', label: 'Long-running review',
          summary: 'Still in review — no task update for 40m (30m threshold)',
          unblocks_count: 0, since_ms: now - 2_400_000, stall_kind: 'idle_past_sla',
          stall: { stage: 'in_review', label: 'Long-running review', sla_ms: 1_800_000, actor: 'agent:rev-long', actor_state: 'working', actor_tool: 'read_file' },
          inline_actions: ['defer', 'park'],
        },
      },
      {
        id: 't-ah-retry', title: 'Auto-retrying dispatch task', status: 'in_progress', priority: 2, version: 4,
        areas: ['swarm'], updated_at: now - 2_100_000, attention_reason: null, attention: null,
        auto_handling: {
          kind: 'auto_retrying', label: 'Auto-retrying',
          summary: 'Queued for automatic retry (1 of 2 attempts failed)',
          unblocks_count: 0, since_ms: now - 2_100_000, stall_kind: 'idle_past_sla',
          stall: { stage: 'dispatch', label: 'Auto-retrying', cause: 'transient exit 1', count: 1, limit: 2 },
          inline_actions: ['retry', 'park', 'defer'],
        },
      },
      {
        id: 't-ah-rebase', title: 'Auto-rebasing peeled task', status: 'in_progress', priority: 1, version: 5,
        areas: ['ui'], change: { pending_change: 'chg-55', peel_count: 2, conflict_files: ['ui/src/api.rs'] },
        updated_at: now - 900_000, attention_reason: null, attention: null,
        auto_handling: {
          kind: 'auto_rebasing', label: 'Auto-rebasing',
          summary: 'Rebasing automatically after 2 merge-train conflicts',
          unblocks_count: 0, since_ms: now - 900_000, stall_kind: 'conflict_peeled',
          stall: { stage: 'merge_train', label: 'Auto-rebasing', count: 2, limit: 2, conflict_files: ['ui/src/api.rs'], actor: 'agent:worker-rb', actor_state: 'working' },
          inline_actions: ['retry', 'park', 'defer'],
        },
      },
      {
        id: 't-ah-land', title: 'Approved awaiting merge train', status: 'approved', priority: 2, version: 6,
        areas: ['store'], change: { pending_change: 'chg-77', batch_id: '83', batch_phase: 'assembling/verifying', conflict_files: [] },
        updated_at: now - 1_500_000, attention_reason: null, attention: null,
        auto_handling: {
          kind: 'auto_landing', label: 'Auto-landing',
          summary: 'In merge train batch #83 (assembling/verifying)',
          unblocks_count: 0, since_ms: now - 1_500_000, stall_kind: 'idle_past_sla',
          stall: { stage: 'approved', label: 'Auto-landing', sla_ms: 900_000 },
          inline_actions: ['defer', 'park'],
        },
      },
      {
        id: 't-halt-co', title: 'Circuit-open halted task', status: 'todo', priority: 1, version: 7,
        tags: ['task', 'status:todo', 'circuit-open'], circuit_open: true, areas: ['swarm'],
        updated_at: now - 300_000, attention_reason: 'stalled', auto_handling: null,
        attention: {
          reason: 'stalled', ask: 'Stopped after 2 of 2 worker attempts: step cap',
          unblocks_count: 0, since_ms: now - 300_000, stall_kind: 'retry_capped',
          stall: { stage: 'dispatch', label: 'Dispatch failed', cause: 'step cap', count: 2, limit: 2, circuit_open: true, actor: 'agent:worker-dead', actor_state: 'offline' },
          inline_actions: ['retry', 'park', 'defer'],
        },
      },
      {
        id: 't-halt-ext', title: 'External-blocked halted task', status: 'blocked', blocked_kind: 'external',
        blocked_reason: 'Upstream registry timeout', priority: 1, version: 2, areas: ['ui'],
        updated_at: now - 400_000, attention_reason: 'stalled', auto_handling: null,
        attention: {
          reason: 'stalled', ask: 'Blocked on an external failure',
          unblocks_count: 1, since_ms: now - 400_000, stall_kind: 'retry_capped',
          stall: { stage: 'external', label: 'External failure', cause: 'Upstream registry timeout' },
          inline_actions: ['unblock', 'retry', 'park', 'defer'],
        },
      },
    ];
    try {
      await send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
      await send('Page.navigate', { url: `${origin}/?view=tasks&tab=global` });
      await waitFor(`Boolean(document.querySelector('[data-part="auto-handling-toggle"]') && document.querySelector('[data-bucket="stalled"] [data-task-id="t-halt-co"]'))`, 'auto-handling disclosure and halted bucket rendered');

      // Measure post-render non-input CLS while settled and across expand/collapse.
      await evalJs(`(() => {
        window.__ahCls = 0;
        const po = new PerformanceObserver((list) => {
          for (const e of list.getEntries()) { if (!e.hadRecentInput) window.__ahCls += e.value; }
        });
        po.observe({ type: 'layout-shift', buffered: false });
      })()`);
      await evalJs(`new Promise((r) => setTimeout(() => requestAnimationFrame(() => requestAnimationFrame(r)), 150))`);

      const initial = await evalJs<{
        stalledIds: string[];
        stalledCount: string;
        stalledHead: string;
        autoExpanded: string | null;
        autoText: string;
        autoBadgeTone: string;
        autoCards: number;
        insideNeedsYou: boolean;
        stageBadges: { id: string; text: string; tone: string }[];
      }>(`(() => {
        const sb = document.querySelector('[data-bucket="stalled"]');
        const ah = document.querySelector('[data-part="auto-handling"]');
        const tog = ah?.querySelector('[data-part="auto-handling-toggle"]');
        const stageBadges = ['t-ah-worker', 't-ah-rev', 't-ah-retry', 't-ah-rebase'].map((id) => {
          const b = document.querySelector('[data-stage] [data-task-id="' + id + '"] [data-part="auto-handling-badge"]');
          return { id, text: b?.textContent?.trim() ?? '', tone: b?.tone ?? '' };
        });
        return {
          stalledIds: [...(sb?.querySelectorAll('[data-task-id]') ?? [])].map((e) => e.dataset.taskId).sort(),
          stalledCount: sb?.querySelector('.imp-tasks-bucket-head imp-badge')?.textContent?.trim() ?? '',
          stalledHead: sb?.querySelector('.imp-tasks-bucket-head')?.textContent?.trim() ?? '',
          autoExpanded: tog?.getAttribute('aria-expanded') ?? null,
          autoText: tog?.textContent?.trim() ?? '',
          autoBadgeTone: tog?.querySelector('imp-badge')?.tone ?? '',
          autoCards: ah?.querySelectorAll('[data-task-id]').length ?? 0,
          insideNeedsYou: Boolean(ah?.closest('[data-part="needs-you"]')),
          stageBadges,
        };
      })()`);
      assert.deepEqual(initial.stalledIds, ['t-halt-co', 't-halt-ext', 't-stall']);
      assert.equal(initial.stalledCount, '3');
      assert.ok(initial.stalledHead.includes('Action needed'));
      assert.equal(initial.autoExpanded, 'false');
      assert.ok(initial.autoText.includes('Auto-handling') && initial.autoText.includes('5') && initial.autoText.includes('No action needed'));
      assert.equal(initial.autoBadgeTone, 'info');
      assert.equal(initial.autoCards, 0);
      assert.equal(initial.insideNeedsYou, false);
      assert.deepEqual(initial.stageBadges, [
        { id: 't-ah-worker', text: 'Long-running', tone: 'info' },
        { id: 't-ah-rev', text: 'Long-running review', tone: 'info' },
        { id: 't-ah-retry', text: 'Auto-retrying', tone: 'info' },
        { id: 't-ah-rebase', text: 'Auto-rebasing', tone: 'info' },
      ]);
      const cls = await evalJs<number>(`window.__ahCls`);
      assert.ok(cls <= 0.01, `CLS=${cls} > 0.01`);

      const auditVp = async (width: number, height: number, mobile: boolean, tag: string) => {
        await send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: mobile ? 2 : 1, mobile });
        await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
        const g = await evalJs<{ docOv: number; scOv: number; small: string[] }>(`(() => {
          const sc = document.querySelector('#pane-tasks .imp-tasks-scroll');
          const els = [
            ...document.querySelectorAll('[data-part="auto-handling-toggle"]'),
            ...document.querySelectorAll('[data-part="auto-handling"] .imp-tasks-options-row > imp-button'),
            ...document.querySelectorAll('[data-part="auto-handling-banner"] .imp-tasks-options-row > imp-button'),
            ...document.querySelectorAll('[data-bucket="stalled"] .imp-tasks-options-row > imp-button'),
          ];
          const small = [];
          for (const el of els) {
            const r = el.getBoundingClientRect();
            if (r.width === 0 && r.height === 0) continue;
            if (${mobile} && (r.width < 43.5 || r.height < 43.5)) {
              small.push((el.dataset.part || el.dataset.action || el.tagName) + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
            }
          }
          return {
            docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            scOv: sc ? sc.scrollWidth - sc.clientWidth : 0,
            small,
          };
        })()`);
        assert.ok(g.docOv <= 0, `${tag} docOv=${g.docOv}`);
        assert.ok(g.scOv <= 0, `${tag} scOv=${g.scOv}`);
        assert.deepEqual(g.small, [], `${tag} touch targets < 44px`);
      };

      await auditVp(375, 812, true, 'ah-collapsed-375');
      await auditVp(443, 862, true, 'ah-collapsed-443');
      if (process.env['IMP_AH_SHOT_DIR']) {
        mkdirSync(process.env['IMP_AH_SHOT_DIR'], { recursive: true });
        await evalJs(`document.querySelector('[data-part="auto-handling"]').scrollIntoView({ block: 'center' })`);
        await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
        const s = await send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
        writeFileSync(`${process.env['IMP_AH_SHOT_DIR']}/ah-collapsed-443.png`, Buffer.from(s.data, 'base64'));
      }

      // Trusted disclosure round-trip (tap, re-tap close, Enter/Space, focus restore, 0 residue)
      // across coarse mobile (443x862, 375x812) and desktop (1440x900), then reopen via inner-chevron tap.
      const ahToggleSel = '[data-part="auto-handling-toggle"]';
      const tapCenter = async (selector: string, modality: 'mouse' | 'touch') => {
        const pt = await evalJs<{ x: number; y: number }>(`(() => {
          const el = document.querySelector(${JSON.stringify(selector)});
          el.scrollIntoView({ block: 'center' });
          const r = el.getBoundingClientRect();
          return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
        })()`);
        await evalJs(`new Promise((r) => requestAnimationFrame(r))`);
        await dispatchPointerTap({ send }, pt, modality);
      };
      await send('Emulation.setTouchEmulationEnabled', { enabled: true });
      const rt443 = await auditDisclosureRoundtrip({ send }, {
        label: 'auto-handling-443-touch',
        triggerSelector: ahToggleSel,
        modality: 'touch',
        hitTarget: 'icon',
        keyboard: true,
      });
      assert.equal(rt443.ok, true, formatRoundtripReport(rt443));
      await auditVp(375, 812, true, 'ah-rt-375');
      const rt375 = await auditDisclosureRoundtrip({ send }, {
        label: 'auto-handling-375-touch',
        triggerSelector: ahToggleSel,
        modality: 'touch',
        hitTarget: 'icon',
        keyboard: true,
      });
      assert.equal(rt375.ok, true, formatRoundtripReport(rt375));
      await auditVp(1440, 900, false, 'ah-rt-1440');
      await send('Emulation.setTouchEmulationEnabled', { enabled: false });
      const rt1440 = await auditDisclosureRoundtrip({ send }, {
        label: 'auto-handling-1440-mouse',
        triggerSelector: ahToggleSel,
        modality: 'mouse',
        hitTarget: 'icon',
        keyboard: true,
      });
      assert.equal(rt1440.ok, true, formatRoundtripReport(rt1440));

      // Reopen Auto-handling disclosure via trusted touch tap on its inner chevron and verify calm info cards.
      await auditVp(443, 862, true, 'ah-reopen-443');
      await send('Emulation.setTouchEmulationEnabled', { enabled: true });
      await tapCenter(`${ahToggleSel} .imp-tasks-chevron`, 'touch');
      await send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await waitFor(`document.querySelectorAll('[data-part="auto-handling"] [data-task-id]').length === 5`, '5 auto-handling cards expanded');
      assert.equal(await evalJs<string>(`document.querySelector('${ahToggleSel}')?.getAttribute('aria-expanded') ?? ''`), 'true');
      const expanded = await evalJs<{
        ids: string[];
        dangerBadges: number;
        primaryBtns: number;
        nonInfoBoxes: number;
        allNoAction: boolean;
      }>(`(() => {
        const ah = document.querySelector('[data-part="auto-handling"]');
        const cards = [...ah.querySelectorAll('[data-task-id]')];
        return {
          ids: cards.map((c) => c.dataset.taskId).sort(),
          dangerBadges: [...ah.querySelectorAll('imp-badge')].filter((b) => b.tone === 'danger').length,
          primaryBtns: [...ah.querySelectorAll('imp-button')].filter((b) => b.variant === 'primary').length,
          nonInfoBoxes: [...ah.querySelectorAll('.imp-tasks-stall')].filter((b) => b.dataset.tone !== 'info').length,
          allNoAction: cards.every((c) => c.textContent.includes('No action needed')),
        };
      })()`);
      assert.deepEqual(expanded.ids, ['t-ah-land', 't-ah-rebase', 't-ah-retry', 't-ah-rev', 't-ah-worker']);
      assert.equal(expanded.dangerBadges, 0);
      assert.equal(expanded.primaryBtns, 0);
      assert.equal(expanded.nonInfoBoxes, 0);
      assert.equal(expanded.allNoAction, true);

      await auditVp(375, 812, true, 'ah-expanded-375');
      await auditVp(443, 862, true, 'ah-expanded-443');
      if (process.env['IMP_AH_SHOT_DIR']) {
        await evalJs(`document.querySelector('[data-part="auto-handling"]').scrollIntoView({ block: 'start' })`);
        await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
        const s = await send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
        writeFileSync(`${process.env['IMP_AH_SHOT_DIR']}/ah-expanded-443.png`, Buffer.from(s.data, 'base64'));
      }
      await auditVp(1440, 900, false, 'ah-expanded-1440');

      // Open detail for auto-rebasing task via trusted click on Details -> calm banner, no danger badges, no Stalled / Failed.
      await tapCenter('[data-part="auto-handling"] [data-task-id="t-ah-rebase"] [data-action="inspect"]', 'mouse');
      await waitFor(`Boolean(document.querySelector('#pane-task-detail [data-part="auto-handling-banner"]'))`, 'auto-handling detail banner');
      const detInfo = await evalJs<{ hasAtt: boolean; tone: string; title: string; dangerBadges: number; primaryBtns: number }>(`(() => {
        const d = document.querySelector('#pane-task-detail');
        const b = d.querySelector('[data-part="auto-handling-banner"]');
        return {
          hasAtt: Boolean(d.querySelector('[data-part="attention-badge"]')),
          tone: b?.dataset.tone ?? '',
          title: b?.querySelector('.imp-tasks-section-label')?.textContent?.trim() ?? '',
          dangerBadges: [...d.querySelectorAll('imp-badge')].filter((x) => x.tone === 'danger').length,
          primaryBtns: [...(b?.querySelectorAll('imp-button') ?? [])].filter((x) => x.variant === 'primary').length,
        };
      })()`);
      assert.deepEqual(detInfo, {
        hasAtt: false,
        tone: 'info',
        title: 'Auto-rebasing \u2014 no action needed',
        dangerBadges: 0,
        primaryBtns: 0,
      });
      await auditVp(1440, 900, false, 'ah-detail-1440');
      if (process.env['IMP_AH_SHOT_DIR']) {
        const s = await send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
        writeFileSync(`${process.env['IMP_AH_SHOT_DIR']}/ah-detail-1440.png`, Buffer.from(s.data, 'base64'));
      }

      // Escape closes the auto-handling detail pane and restores focus to the originating auto-handling card.
      await dispatchKey({ send }, 'Escape');
      await waitFor(`document.querySelector('#pane-task-detail').hidden === true`, 'auto-handling detail closed on Escape');
      await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
      assert.equal(await evalJs<string>(`document.activeElement?.dataset?.navKey ?? ''`), 'auto:t-ah-rebase');

      // Filter parity: ?filter=needs_you hides Auto-handling and retains only halted Stalled / Failed cards.
      await evalJs(`window.__t183.setParams({ view: 'tasks', tab: 'global', filter: 'needs_you', task: '' })`);
      await waitFor(`!document.querySelector('[data-part="auto-handling"]')`, 'auto-handling hidden under filter=needs_you');
      assert.equal(await evalJs<number>(`document.querySelectorAll('[data-bucket="stalled"] [data-task-id]').length`), 3);

      // Halted circuit-open task's 1-tap Retry still dispatches PATCH -> todo.
      await evalJs(`document.querySelector('[data-bucket="stalled"] [data-task-id="t-halt-co"] [data-action="retry"]').click()`);
      for (let i = 0; i < 40 && !mutations.some((m) => m.path === '/api/tasks/t-halt-co'); i++) {
        await new Promise((r) => setTimeout(r, 20));
      }
      const retryMut = mutations.find((m) => m.path === '/api/tasks/t-halt-co');
      assert.ok(retryMut, 'halted task Retry sent PATCH');
      assert.equal(retryMut.method, 'PATCH');
      assert.equal(retryMut.body['status'], 'todo');
      assert.deepEqual(errors, []);
    } finally {
      await send('Emulation.setTouchEmulationEnabled', { enabled: false }).catch(() => {});
      mockExtraTasks = [];
    }
  });

  it('deduplicates Approved and Todo stage disclosures with symmetric round-trips across mobile, desktop, and RTL', async () => {
    errors.length = 0;
    const shotDir = process.env['IMP_COLLAPSE_SHOT_DIR'] || '';
    if (shotDir) mkdirSync(shotDir, { recursive: true });
    const now = Date.now();
    const mkTodos = () => Array.from({ length: 18 }, (_, i) => ({
      id: `t-td-${i + 1}`,
      title: `Queued slice ${i + 1}`,
      status: 'todo',
      priority: i < 4 ? 1 : 2,
      version: 1,
      areas: [i % 2 === 0 ? 'services' : 'ui'],
      created_ms: now - (60 - i) * 1_000,
      updated_at: now - (60 - i) * 1_000,
      attention: null,
      ...(i >= 4 ? {
        depends_on: ['t-rev-1'],
        prerequisites: [{ id: 't-rev-1', exists: true, title: 'Retire legacy fallback', status: 'in_review', resolved: false }],
      } : {}),
    }));
    const active = [
      {
        id: 't-rev-1',
        title: 'Retire legacy fallback and tighten dispatch policy',
        status: 'in_review',
        priority: 1,
        version: 2,
        areas: ['services'],
        review: { reviewers: ['agent:reviewer-1'], round: 1, approvals: 0, required_approvals: 1 },
        change: { pending_change: 'chg-455', conflict_files: [] },
        active_form: 'Awaiting review after passing checks',
        updated_at: now - 900_000,
        attention: null,
      },
      { id: 't-app-1', title: 'Approved slice one', status: 'approved', priority: 1, version: 1, areas: ['ui'], change: { pending_change: 'chg-101', conflict_files: [] }, updated_at: now - 300_000, attention: null },
      { id: 't-app-2', title: 'Approved slice two', status: 'approved', priority: 1, version: 1, areas: ['store'], change: { pending_change: 'chg-102', conflict_files: [] }, updated_at: now - 240_000, attention: null },
      { id: 't-app-3', title: 'Approved slice three', status: 'approved', priority: 2, version: 1, areas: ['swarm'], change: { pending_change: 'chg-103', conflict_files: [] }, updated_at: now - 180_000, attention: null },
      ...mkTodos(),
    ];
    largeFixture = {
      active,
      done: [{ id: 't-done-1', title: 'Landed one', status: 'done', priority: 2, version: 1, updated_at: now - 600_000, completed_at_ms: now - 600_000, attention: null }],
      triage: [],
      workstreams: [],
      mergeTrain: { in_train_count: 3, unbatched_count: 3, batches: [] },
      etag: 'W/"u:1:alice:col-1"',
      allow304: false,
      notModifiedCount: 0,
      holdDetailId: null,
      releaseDetail: null,
    };

    const raf2 = () => evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
    const applyOneDark = () => evalJs(`(async () => {
      if (!document.getElementById('t-one-dark')) {
        const l = document.createElement('link');
        l.id = 't-one-dark';
        l.rel = 'stylesheet';
        l.href = '/theme/themes/terminal-one-dark.css';
        await new Promise((res, rej) => { l.onload = res; l.onerror = rej; document.head.appendChild(l); });
      }
      document.documentElement.dataset.theme = 'terminal-one-dark';
      document.documentElement.dataset.scheme = 'dark';
    })()`);
    const snap = async (name: string) => {
      if (!shotDir) return;
      await raf2();
      const { data } = await send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
      writeFileSync(resolve(shotDir, `${name}.png`), Buffer.from(data, 'base64'));
    };
    const auditVp = async (width: number, height: number, mobile: boolean, tag: string) => {
      await send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: mobile ? 2 : 1, mobile });
      await raf2();
      const g = await evalJs<{ docOv: number; scOv: number; small: string[]; tall: string[] }>(`(() => {
        const sc = document.querySelector('#pane-tasks .imp-tasks-scroll');
        const small = [];
        const tall = [];
        const maxH = ${mobile ? 56.5 : 40.5};
        for (const el of document.querySelectorAll('[data-stage="approved"] .imp-tasks-stage-toggle, [data-stage="approved"] .imp-tasks-batch-pill, [data-stage="todo"] .imp-tasks-stage-toggle')) {
          const r = el.getBoundingClientRect();
          if (r.width === 0 && r.height === 0) continue;
          if (${mobile} && (r.width < 43.5 || r.height < 43.5)) small.push(el.className + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
          if (r.height > maxH) tall.push(el.className + ':' + Math.round(r.height));
        }
        return {
          docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          scOv: sc ? sc.scrollWidth - sc.clientWidth : 0,
          small,
          tall,
        };
      })()`);
      assert.ok(g.docOv <= 0, `${tag} docOv=${g.docOv}`);
      assert.ok(g.scOv <= 0, `${tag} scOv=${g.scOv}`);
      assert.deepEqual(g.small, [], `${tag} touch targets < 44px`);
      assert.deepEqual(g.tall, [], `${tag} header/pill exceeds density ceiling`);
    };
    const appSel = '[data-stage="approved"] .imp-tasks-stage-toggle';
    const todoSel = '[data-stage="todo"] .imp-tasks-stage-toggle';
    const tapCenter = async (selector: string, modality: 'mouse' | 'touch') => {
      const pt = await evalJs<{ x: number; y: number }>(`(() => {
        const el = document.querySelector(${JSON.stringify(selector)});
        el.scrollIntoView({ block: 'center' });
        const r = el.getBoundingClientRect();
        return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
      })()`);
      await raf2();
      await dispatchPointerTap({ send }, pt, modality);
    };

    try {
      // 1. Single fallback (active merge_train, empty batches) + collapsed Todo (18) in terminal-one-dark.
      await send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
      await send('Page.navigate', { url: `${origin}/?tab=global` });
      await waitFor(`Boolean(document.querySelector('[data-stage="approved"]') && document.querySelector('[data-stage="todo"]'))`, 'approved and todo stages');
      await applyOneDark();
      await snap('fallback-443');

      const fb = await evalJs<{
        appToggles: number; appPills: number; appRows: number; appLabel: string; appNote: string;
        todoToggles: number; todoPills: number; todoRows: number; todoLabel: string; todoNote: string;
      }>(`(() => ({
        appToggles: document.querySelectorAll('[data-stage="approved"] [aria-expanded]').length,
        appPills: document.querySelectorAll('[data-stage="approved"] .imp-tasks-batch-pill').length,
        appRows: document.querySelectorAll('[data-stage="approved"] article').length,
        appLabel: document.querySelector('${appSel} .imp-tasks-section-label')?.textContent ?? '',
        appNote: document.querySelector('${appSel} .imp-tasks-stage-note')?.textContent ?? '',
        todoToggles: document.querySelectorAll('[data-stage="todo"] [aria-expanded]').length,
        todoPills: document.querySelectorAll('[data-stage="todo"] .imp-tasks-todo-pill').length,
        todoRows: document.querySelectorAll('[data-stage="todo"] article').length,
        todoLabel: document.querySelector('${todoSel} .imp-tasks-section-label')?.textContent ?? '',
        todoNote: document.querySelector('${todoSel} .imp-tasks-stage-note')?.textContent ?? '',
      }))()`);
      assert.deepEqual(fb, {
        appToggles: 1,
        appPills: 0,
        appRows: 0,
        appLabel: 'Approved \u2192 Merge Train (3)',
        appNote: '· awaiting close',
        todoToggles: 1,
        todoPills: 0,
        todoRows: 0,
        todoLabel: 'Todo (18)',
        todoNote: '· 4 ready, 14 waiting on deps',
      });

      for (const [w, h, mobile, mod] of [
        [443, 862, true, 'touch'],
        [375, 812, true, 'touch'],
        [1440, 900, false, 'mouse'],
      ] as const) {
        await send('Emulation.setTouchEmulationEnabled', { enabled: mobile });
        await auditVp(w, h, mobile, `fb-${w}`);
        if (w !== 443) await snap(`fallback-${w}`);
        for (const [name, sel] of [['approved', appSel], ['todo', todoSel]] as const) {
          const rt = await auditDisclosureRoundtrip({ send }, {
            label: `fb-${name}-${w}-${mod}`,
            triggerSelector: sel,
            modality: mod,
            hitTarget: 'icon',
            keyboard: true,
          });
          assert.equal(rt.ok, true, formatRoundtripReport(rt));
        }
      }

      // Keyboard j/Enter/j keeps cursor anchored on Todo header and enters first todo row.
      await evalJs(`document.activeElement?.blur()`);
      await pressKey('j', 'KeyJ');
      await pressKey('j', 'KeyJ');
      await pressKey('j', 'KeyJ');
      assert.equal(await evalJs<string>(`document.activeElement?.dataset?.navKey ?? ''`), 'pill:todo');
      await dispatchKey({ send }, 'Enter');
      assert.equal(await evalJs<number>(`document.querySelectorAll('[data-stage="todo"] article').length`), 18);
      assert.equal(await evalJs<string>(`document.activeElement?.dataset?.navKey ?? ''`), 'pill:todo');
      await pressKey('j', 'KeyJ');
      assert.equal(await evalJs<string>(`document.activeElement?.dataset?.navKey ?? ''`), 'task:t-td-1');
      await pressKey('k', 'KeyK');
      await dispatchKey({ send }, 'Enter');
      assert.equal(await evalJs<number>(`document.querySelectorAll('[data-stage="todo"] article').length`), 0);

      // RTL at 443x862 mirrors chevron and keeps 0px overflow.
      await evalJs(`document.documentElement.dir = 'rtl'`);
      await send('Emulation.setTouchEmulationEnabled', { enabled: true });
      await auditVp(443, 862, true, 'fb-443-rtl');
      assert.equal(
        await evalJs<string>(`getComputedStyle(document.querySelector('${appSel} .imp-tasks-chevron')).transform`),
        'matrix(-1, 0, 0, 1, 0, 0)',
        'RTL mirrors collapsed stage chevron',
      );
      await snap('fallback-443-rtl');
      await evalJs(`document.documentElement.dir = 'ltr'`);

      // 2. Single active batch folds into the stage header cleanly at 375, 443, and 1440.
      largeFixture.mergeTrain = {
        in_train_count: 3,
        unbatched_count: 1,
        batches: [{ batch_id: '83', phase: 'assembling/verifying', tier: 'rust', task_ids: ['t-app-1', 't-app-2'], count: 2, started_at_ms: now - 60_000 }],
      };
      largeFixture.etag = 'W/"u:1:alice:col-2"';
      await evalJs(`window.__t183.board.refresh()`);
      await waitFor(`document.querySelector('${appSel}')?.dataset.batchKey === 'batch:83'`, 'single batch header');
      assert.equal(await evalJs<number>(`document.querySelectorAll('[data-stage="approved"] [aria-expanded]').length`), 1);
      assert.equal(await evalJs<number>(`document.querySelectorAll('[data-stage="approved"] .imp-tasks-batch-pill').length`), 0);
      await auditVp(375, 812, true, 'single-batch-375');
      await snap('single-batch-375');
      await auditVp(443, 862, true, 'single-batch-443');
      await snap('single-batch-443');
      const rtSingle = await auditDisclosureRoundtrip({ send }, {
        label: 'single-batch-443-touch',
        triggerSelector: appSel,
        modality: 'touch',
        hitTarget: 'icon',
        keyboard: true,
      });
      assert.equal(rtSingle.ok, true, formatRoundtripReport(rtSingle));
      await send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await auditVp(1440, 900, false, 'single-batch-1440');

      // 3. Multi-batch (2 batches + 1 unbatched): header defaults open (▾), genuinely hides pills on collapse.
      largeFixture.mergeTrain = {
        in_train_count: 3,
        unbatched_count: 1,
        batches: [
          { batch_id: '83', phase: 'verifying', tier: 'ui', task_ids: ['t-app-1'], count: 1, started_at_ms: now - 60_000 },
          { batch_id: '84', phase: 'promoting -> main', tier: 'rust', task_ids: ['t-app-2'], count: 1, started_at_ms: now - 30_000 },
        ],
      };
      largeFixture.etag = 'W/"u:1:alice:col-3"';
      await evalJs(`window.__t183.board.refresh()`);
      await waitFor(`document.querySelectorAll('[data-stage="approved"] .imp-tasks-batch-pill').length === 3`, '3 batch pills');
      assert.equal(await evalJs<string>(`document.querySelector('${appSel}')?.getAttribute('aria-expanded') ?? ''`), 'true');
      await auditVp(1440, 900, false, 'multi-batch-open-1440');
      await send('Emulation.setTouchEmulationEnabled', { enabled: true });
      await auditVp(375, 812, true, 'multi-batch-open-375');
      await auditVp(443, 862, true, 'multi-batch-open-443');
      await snap('multi-batch-open-443');
      const rtPill = await auditDisclosureRoundtrip({ send }, {
        label: 'multi-batch-pill-443-touch',
        triggerSelector: '[data-stage="approved"] [data-batch-key="batch:83"]',
        modality: 'touch',
        hitTarget: 'icon',
        keyboard: true,
      });
      assert.equal(rtPill.ok, true, formatRoundtripReport(rtPill));
      const rtMulti = await auditDisclosureRoundtrip({ send }, {
        label: 'multi-batch-hdr-443-touch',
        triggerSelector: appSel,
        modality: 'touch',
        hitTarget: 'icon',
        keyboard: true,
      });
      assert.equal(rtMulti.ok, true, formatRoundtripReport(rtMulti));
      await tapCenter(appSel, 'touch');
      await waitFor(`document.querySelector('${appSel}')?.getAttribute('aria-expanded') === 'false'`, 'multi-batch collapsed');
      assert.equal(await evalJs<number>(`document.querySelectorAll('[data-stage="approved"] .imp-tasks-batch-pill').length`), 0);
      assert.equal(await evalJs<string>(`document.querySelector('${appSel} .imp-tasks-stage-note')?.textContent ?? ''`), '· 2 batches · +1 queued');
      await auditVp(443, 862, true, 'multi-batch-collapsed-443');
      await snap('multi-batch-collapsed-443');

      // 4. Flywheel disabled (merge_train: null): domain-neutral single Approved header.
      largeFixture.mergeTrain = null;
      largeFixture.etag = 'W/"u:1:alice:col-4"';
      await send('Page.navigate', { url: `${origin}/?tab=global` });
      await waitFor(`document.querySelector('${appSel} .imp-tasks-section-label')?.textContent === 'Approved (3)'`, 'neutral Approved header');
      assert.equal(await evalJs<string>(`document.querySelector('${appSel} .imp-tasks-stage-note')?.textContent ?? ''`), '· awaiting close');
      assert.equal(await evalJs<number>(`document.querySelectorAll('[data-stage="approved"] [aria-expanded]').length`), 1);
      assert.equal(await evalJs<number>(`document.querySelectorAll('[data-stage="approved"] .imp-tasks-batch-pill').length`), 0);
      assert.deepEqual(errors, []);
    } finally {
      await send('Emulation.setTouchEmulationEnabled', { enabled: false }).catch(() => {});
      await evalJs(`document.documentElement.dir = 'ltr'; delete document.documentElement.dataset.theme; delete document.documentElement.dataset.scheme;`).catch(() => {});
      largeFixture = null;
    }
  });
});
