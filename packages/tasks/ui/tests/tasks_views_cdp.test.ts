// Headless Chrome CDP test for Tasks 2-tab Pipeline | Explore, typed Needs You, Explore lenses/mini-DAG,
// list-detail <imp-drawer>, virtualization, sticky headers, and keyboard nav (task-183 / GP S4).
import assert from 'node:assert/strict';
import { type ChildProcess, execFileSync, spawn } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { dirname, extname, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import {
  auditDisclosureRoundtrip,
  auditOverlayRoundtrip,
  dispatchKey,
  dispatchPointerTap,
  formatRoundtripReport,
} from '../../../../ui/tests/interaction_roundtrip.ts';
import { auditFocusVisible, auditLayoutDensity } from '../../../../ui/tests/density_audit.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..', '..', '..');
const TASKS_SHORTCUTS = JSON.parse(
  execFileSync(
    'python3',
    ['-c', 'import json,sys,tomllib; print(json.dumps(tomllib.loads(open(sys.argv[1]).read()).get("ui",{}).get("shortcuts",[])))', resolve(REPO_ROOT, 'packages/tasks/plugin.toml')],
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
<link rel="stylesheet" href="/components/callout.css" />
<link rel="stylesheet" href="/components/chip.css" />
<link rel="stylesheet" href="/components/confirm_gate.css" />
<link rel="stylesheet" href="/components/dialog.css" />
<link rel="stylesheet" href="/components/drawer.css" />
<link rel="stylesheet" href="/components/filter_box.css" />
<link rel="stylesheet" href="/components/icon.css" />
<link rel="stylesheet" href="/components/input.css" />
<link rel="stylesheet" href="/components/markdown.css" />
<link rel="stylesheet" href="/components/popover.css" />
<link rel="stylesheet" href="/components/section.css" />
<link rel="stylesheet" href="/components/decision_card.css" />
<link rel="stylesheet" href="/components/select.css" />
<link rel="stylesheet" href="/components/skeleton.css" />
<link rel="stylesheet" href="/components/state_card.css" />
<link rel="stylesheet" href="/components/tabs.css" />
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
  sync,
  theme,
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
  let mockInboxItemsByStore: Record<string, Array<Record<string, unknown>>> | null = null;
  let mockApprovals: Array<Record<string, unknown>> = [];
  let mockExtraTasks: Array<Record<string, unknown>> = [];
  let mockPromoteState: Record<string, unknown> | null = null;
  let exploreChunkLoads = 0;
  let exploreApiCalls: string[] = [];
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
    detailOverrides?: Record<string, Record<string, unknown>>;
    stageCounts?: Record<string, number>;
    holdCounts?: Record<string, number>;
    inboxItems?: Array<Record<string, unknown>>;
    inboxGets?: number;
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
            ok: true, store_id: 'default', preset: 'in_progress', count: sc.in_progress, default_tab: 'pipeline',
            needs_you_counts: { total: lf.triage.length, decision: 0, review: 0, triage: lf.triage.length, stalled: 0 },
            running_count: sc.in_progress + sc.in_review, done_30m_count: 0, done_24h_count: lf.done.length,
            stage_counts: lf.stageCounts ?? sc,
            ...(lf.holdCounts ? { hold_counts: lf.holdCounts } : {}),
            merge_train: lf.mergeTrain,
          });
        }
        if (u.searchParams.get('status') === 'done') {
          doneFetches += 1;
          return json(200, { ok: true, store_id: 'default', tasks: lf.done, total: lf.done.length, next_cursor_ts: null, next_cursor_id: null, proposals: [] });
        }
        const isExplore = u.searchParams.get('view') === 'explore';
        if (lf.allow304 && req.headers['if-none-match'] === lf.etag) {
          lf.notModifiedCount += 1;
          res.writeHead(304, { etag: lf.etag, 'cache-control': 'no-store' });
          res.end();
          return;
        }
        return json(200, {
          ok: true, store_id: 'default', tasks: lf.active, total: lf.active.length,
          next_cursor_ts: null, next_cursor_id: null, proposals: [], triage_items: lf.triage,
          ...(isExplore ? { workstreams: lf.workstreams, completed_workstream_count: 0 } : {}),
          ...(lf.stageCounts ? { stage_counts: lf.stageCounts } : {}),
          ...(lf.holdCounts ? { hold_counts: lf.holdCounts } : {}),
          default_defer_ms: 14_400_000, merge_train: lf.mergeTrain, dag_epoch: 1,
        }, { etag: lf.etag });
      }
      if (path === '/api/tasks/pipeline' && req.method === 'GET') {
        const srcRows = largeFixture ? largeFixture.active : buildActive();
        const stageOf = (s: unknown): { stage: string; label: string } => {
          if (s === 'in_progress') return { stage: 'working', label: 'Working' };
          if (s === 'in_review') return { stage: 'in_review', label: 'In Review' };
          if (s === 'approved') return { stage: 'approved', label: 'Approved' };
          if (s === 'done') return { stage: 'landed', label: 'Landed' };
          return { stage: 'queued', label: 'Queued' };
        };
        const pipeItems = srcRows
          .filter((r) => !(r as Record<string, unknown>)['is_container'])
          .slice(0, 12)
          .map((r) => {
            const rec = r as Record<string, unknown>;
            const st = stageOf(rec['status']);
            return {
              id: rec['id'], title: rec['title'], executor_id: 'local', source_id: 'tasks', source_label: 'Tasks',
              stage: st.stage, stage_label: st.label, raw_status: String(rec['status'] ?? 'todo'),
              priority: Number(rec['priority'] ?? 2), stage_age_ms: 60_000,
              dispatch_parked: false, conflict_peeled: false, blocks_count: 0,
            };
          });
        return json(200, {
          window: u.searchParams.get('window') ?? '24h',
          source: 'all',
          executor: 'all',
          now_ms: now,
          warming: false,
          truncated: false,
          control_endpoint: '/api/tasks/pipeline/control',
          capabilities: { dispatch_control: true, train_control: false, swarm_enabled: true, flywheel_enabled: false, flywheel_running: false },
          summary: { active_wip: pipeItems.length, queued: 1, ready: 1, working: 2, in_review: 1, approved: 1, submitted: 0, landed_in_window: 0, workers_active: 1, workers_max: null, reviewers_active: 1, cycle_sample_count: 0, median_cycle_ms: null, p90_cycle_ms: null },
          stages: [],
          lane_health: {
            circuit_breaker: { configured: true, state: 'closed', label: 'OK', parked_count: 0, parked_items: [], circuit_open: false, external_pause_active: false },
            submit_lane: { configured: false, controls_enabled: false, state: 'unconfigured', paused: false, queued: 0 },
            promote_lane: { configured: false, controls_enabled: false, state: 'unconfigured', paused: false, promoting: 0 },
            merge_train: null,
          },
          ...(largeFixture?.stageCounts ? { stage_counts: largeFixture.stageCounts } : {}),
          ...(largeFixture?.holdCounts ? { hold_counts: largeFixture.holdCounts } : {}),
          items: pipeItems,
          pressure_series: { bucket_ms: 3_600_000, buckets: [] },
          throughput_series: { bucket_ms: 3_600_000, buckets: [] },
        });
      }
      if (path === '/api/tasks/summary') {
        const reqStoreId = u.searchParams.get('store_id') || 'default';
        const inboxForStore = mockInboxItemsByStore ? (mockInboxItemsByStore[reqStoreId] ?? []) : mockInboxItems;
        const baseDec = emptyNeedsYou ? 0 : 1;
        const baseRev = emptyNeedsYou ? 0 : 1;
        const baseTri = emptyNeedsYou ? 0 : 1;
        const baseStl = emptyNeedsYou ? 0 : 1;
        const extraDec = inboxForStore.length + mockApprovals.length;
        const extraTri = mockTriageItems.length;
        const extraStl = mockExtraTasks.filter((t) => (t as Record<string, unknown>)['attention_reason'] === 'stalled').length;
        const dec = baseDec + extraDec;
        const rev = baseRev;
        const tri = baseTri + extraTri;
        const stl = baseStl + extraStl;
        const ny = { total: dec + rev + tri + stl, decision: dec, review: rev, triage: tri, stalled: stl };
        return json(200, {
          ok: true, store_id: reqStoreId, preset: 'in_progress', count: 7, default_tab: 'pipeline',
          needs_you_counts: ny, running_count: emptyNeedsYou ? 8 : 11,
          done_30m_count: 1, done_24h_count: 2,
          pending_tool_access_count: mockApprovals.length,
          stage_counts: { blocked: 1, in_progress: emptyNeedsYou ? 7 : 9, in_review: emptyNeedsYou ? 1 : 2, approved: 4, todo: 1, done: 3 },
          merge_train: mergeTrain,
        });
      }
      if (path === '/api/tasks' && req.method === 'GET') {
        const reqStoreId = u.searchParams.get('store_id') || 'default';
        if (u.searchParams.get('status') === 'done') {
          doneFetches += 1;
          return json(200, { ok: true, store_id: reqStoreId, tasks: doneRows, total: doneRows.length, next_cursor_ts: null, next_cursor_id: null, proposals: [] });
        }
        const isExplore = u.searchParams.get('view') === 'explore';
        if (isExplore) exploreApiCalls.push(req.url ?? '');
        const rows = isExplore ? [...buildActive(), ...doneRows] : buildActive();
        const proposals = emptyNeedsYou || isExplore ? [] : [{ id: 'prop-1', title: 'Group store tasks', rule: 'area', score: 0.8, area: 'store', member_ids: ['t-app-2'], members: [{ id: 't-app-2', exists: true, title: 'Approved 2', status: 'approved' }], updated_at: now - 100_000, node_version: 1 }];
        const inboxForStore = mockInboxItemsByStore ? (mockInboxItemsByStore[reqStoreId] ?? []) : mockInboxItems;
        return json(200, {
          ok: true,
          store_id: reqStoreId,
          tasks: rows,
          total: rows.length,
          has_more: false,
          next_cursor_ts: null,
          next_cursor_id: null,
          proposals,
          triage_items: mockTriageItems,
          inbox_items: inboxForStore,
          pending_approvals: mockApprovals,
          pending_tool_access_count: mockApprovals.length,
          default_defer_ms: 14_400_000,
          merge_train: mergeTrain,
          ...(isExplore && mockPromoteState ? { promote_state: mockPromoteState } : {}),
          dag_epoch: 1,
        });
      }
      if (req.method === 'GET' && path === '/api/inbox') {
        if (largeFixture) largeFixture.inboxGets = (largeFixture.inboxGets ?? 0) + 1;
        return json(200, { ok: true, items: largeFixture?.inboxItems ?? [] });
      }
      if ((req.method === 'PATCH' || req.method === 'POST') && (path.startsWith('/api/tasks/') || path.startsWith('/api/flywheel/triage/') || path.startsWith('/api/inbox/') || path === '/api/brief/actions')) {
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
            ...(largeFixture?.detailOverrides?.[id] ?? {}),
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
      if (path === '/api/blobs/shot-ok') {
        // Minimal valid 1x1 PNG for safe-raster ?w=320 thumbnail verification.
        const png1x1 = Buffer.from(
          'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8/5+hHgAHggJ/PchI7wAAAABJRU5ErkJggg==',
          'base64',
        );
        res.writeHead(200, { 'content-type': 'image/png', 'cache-control': 'no-store' });
        res.end(png1x1);
        return;
      }
      if (path === '/api/blobs/shot-404') {
        res.writeHead(404, { 'content-type': 'text/plain' });
        res.end('blob not found');
        return;
      }
      if (path === '/tasks/tasks_explore.js') exploreChunkLoads += 1;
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

  it('renders Pipeline Needs You 4 buckets, Explore Map/Flow/Asks, <imp-drawer>, keyboard nav, and mobile geometry', async () => {
    const checkGeom = async (tag: string, mobile: boolean) => {
      const g = await evalJs<{ docOv: number; scOv: number; small: string[]; rawSelects: number }>(`(() => {
        const sc = document.querySelector('#pane-tasks .imp-tasks-scroll');
        const small = [];
        if (${mobile}) {
          const sels = '.imp-tasks-stage-toggle, .imp-tasks-ws-head, .imp-tasks-map-row, .imp-tasks-flow-row, .imp-tasks-asks-head, .imp-tasks-asks-row, .imp-tasks-compass-neighbor, .imp-tasks-toggle-btn, .imp-tasks-options-row > imp-button';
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

    // 1. Desktop 1440x900: legacy ?tab=attention redirects to pipeline; 2 tabs (Pipeline | Explore).
    await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await send('Page.navigate', { url: `${origin}/?tab=attention` });
    await waitFor(`Boolean(document.querySelector('[data-bucket="stalled"]'))`, '4 Needs You buckets');

    const snap = await evalJs<{
      tabs: string[]; tabParam: string; buckets: string[]; blast: string; autoInNy: boolean;
    }>(`(() => ({
      tabs: [...document.querySelectorAll('#tb-tabs button')].map((b) => b.textContent),
      tabParam: window.__t183.getParams().tab,
      buckets: [...document.querySelectorAll('[data-bucket]')].map((b) => b.dataset.bucket),
      blast: document.querySelector('[data-task-id="t-dec"] [data-part="blast-radius"]')?.textContent ?? '',
      autoInNy: Boolean(document.querySelector('[data-part="needs-you"] [data-task-id="t-rev-auto"]')),
    }))()`);
    assert.deepEqual(snap.tabs, ['Pipeline', 'Explore']);
    assert.equal(snap.tabParam, 'pipeline');
    assert.deepEqual(snap.buckets, ['decision', 'review', 'triage', 'stalled']);
    assert.equal(snap.blast, 'unblocks 3 tasks');
    assert.equal(snap.autoInNy, false, 'autonomous reviewer wait excluded from Needs You');
    assert.equal(doneFetches, 0, 'zero done rows fetched on initial load');
    const stallSnap = await evalJs<{ stallHeadline: string; stallActions: string[] }>(`(() => {
      const sc = document.querySelector('[data-task-id="t-stall"]');
      return {
        stallHeadline: sc?.querySelector('[data-part="stall-headline"]')?.textContent ?? '',
        stallActions: [...(sc?.querySelectorAll('.imp-tasks-options-row imp-button') ?? [])].map((b) => b.textContent.trim()),
      };
    })()`);
    assert.ok(stallSnap.stallHeadline.includes('Pulled from merge train 2 times'), stallSnap.stallHeadline);
    assert.deepEqual(stallSnap.stallActions, ['Retry', 'Ping lead', 'Details', 'Park', 'Defer 4h']);
    await checkGeom('pipeline-1440', false);

    // 2. Keyboard: j/k, Enter opens <imp-drawer> (change/diff, typed edges, thread), Escape restores focus & scroll, / opens search, 3 unbound.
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
    assert.equal(await evalJs<string>(`window.__t183.board.getActiveTab()`), 'pipeline');
    assert.equal(await evalJs<number>(`window.__t183.searchOpens.length`), 0);
    await evalJs(`document.activeElement?.blur()`);
    await evalJs(`
      document.dispatchEvent(new KeyboardEvent('keydown', { key: '2', code: 'Digit2', isComposing: true, bubbles: true, cancelable: true }));
      document.dispatchEvent(new KeyboardEvent('keydown', { key: '2', code: 'Digit2', ctrlKey: true, bubbles: true, cancelable: true }));
      document.dispatchEvent(new KeyboardEvent('keydown', { key: '2', code: 'Digit2', metaKey: true, bubbles: true, cancelable: true }));
    `);
    assert.equal(await evalJs<string>(`window.__t183.board.getActiveTab()`), 'pipeline');
    await pressKey('Escape', 'Escape');
    await waitFor(`document.querySelector('#pane-task-detail').hidden === true`, 'drawer closed');
    await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
    assert.equal(await evalJs<number>(`Math.round(document.querySelector('#pane-tasks .imp-tasks-scroll').scrollTop)`), 260);
    assert.equal(await evalJs<string>(`document.activeElement?.dataset?.navKey ?? ''`), 'task:t-dec');

    await pressKey('/', 'Slash');
    assert.equal(await evalJs<number>(`window.__t183.searchOpens.length`), 1);
    await pressKey('3', 'Digit3');
    assert.equal(await evalJs<string>(`window.__t183.board.getActiveTab()`), 'pipeline', 'key 3 is unbound');
    await pressKey('2', 'Digit2');
    await waitFor(`Boolean(document.querySelector('[data-workstream-id="ws-nav"]'))`, 'switched to Explore via key 2');
    assert.equal(await evalJs<string>(`window.__t183.board.getActiveTab()`), 'explore');
    await pressKey('1', 'Digit1');
    await waitFor(`Boolean(document.querySelector('[data-task-id="t-stall"]'))`, 'back on Pipeline after key 1');
    assert.equal(await evalJs<string>(`window.__t183.board.getActiveTab()`), 'pipeline');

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
    assert.deepEqual(decideSnap.stallDisabled, ['Defer 4h', 'Park', 'Ping lead']);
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

    // 6. Key `2` -> Explore: lazy tasks_explore.js loads once, Map | Flow | Asks lenses, horizon popover, compact member rows.
    await pressKey('2', 'Digit2');
    await waitFor(`Boolean(document.querySelector('[data-workstream-id="ws-nav"]'))`, 'explore loaded');
    assert.equal(exploreChunkLoads, 1, 'tasks_explore.js lazy-loaded once on Explore');
    await evalJs(`document.querySelector('[data-workstream-id="ws-nav"] .imp-tasks-ws-toggle').click()`);
    await waitFor(`Boolean(document.querySelector('[data-workstream-id="ws-nav"] .imp-tasks-map-list'))`, 'territory members expanded');
    // Plain accordion expand must NOT hijack focus and must keep Pipeline | Explore tabs visible.
    assert.equal(await evalJs<string | undefined>(`window.__t183.getParams().focus`), undefined, 'accordion expand does not set focus');
    assert.deepEqual(
      await evalJs<string[]>(`[...document.querySelectorAll('#tb-tabs button')].map((b) => b.textContent)`),
      ['Pipeline', 'Explore'],
      'Pipeline | Explore tabs stay visible on accordion expand',
    );
    const expSnap = await evalJs<{ stats: string; members: string[]; selects: number; lenses: string[]; horizon: string; coverage: string; compFoot: string }>(`(() => ({
      stats: document.querySelector('[data-workstream-id="ws-nav"] .imp-tasks-rollup-stats')?.textContent ?? '',
      members: [...document.querySelectorAll('[data-workstream-id="ws-nav"] .imp-tasks-map-row .imp-tasks-flow-row-id')].map((n) => n.textContent),
      selects: document.querySelectorAll('[data-part="explore-bar"] imp-select').length,
      lenses: [...document.querySelectorAll('[data-part="explore-lenses"] [role="tab"]')].map((t) => t.textContent?.trim() ?? ''),
      horizon: document.querySelector('[data-part="explore-horizon"] .imp-tasks-horizon-label')?.textContent ?? '',
      coverage: document.querySelector('[data-part="explore-coverage"]')?.textContent ?? '',
      compFoot: document.querySelector('[data-part="explore-completed-footer"]')?.textContent ?? '',
    }))()`);
    assert.equal(expSnap.stats, '2/4 done');
    assert.ok(expSnap.members.some((m) => m.includes('task-183')));
    assert.ok(expSnap.members.some((m) => m.includes('task-162')));
    assert.ok(expSnap.members.some((m) => m.includes('task-169')));
    assert.equal(expSnap.selects, 0, '2x2 <imp-select> bar removed');
    assert.deepEqual(expSnap.lenses, ['Map', 'Flow', 'Asks'], 'all 3 live Map | Flow | Asks lenses rendered');
    assert.equal(expSnap.horizon, 'Now');
    assert.match(expSnap.coverage, /^(\d+)\/\1$/, 'exact N/N coverage receipt');
    assert.ok(expSnap.compFoot.includes('Completed'), 'collapsed Completed footer on Now');
    await checkGeom('explore-375', true);

    await send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
    await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
    await checkGeom('explore-443', true);

    await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
    await checkGeom('explore-1440', false);

    // Switch horizon to All via the collapsed Completed footer, then back to Pipeline via `1` with empty Needs You (0px strip).
    await evalJs(`document.querySelector('[data-part="explore-completed-footer"]').click()`);
    await waitFor(`Boolean(document.querySelector('[data-workstream-id="standalone-completed"]'))`, 'completed shown under horizon=all');
    assert.equal(await evalJs<string>(`window.__t183.getParams().horizon ?? ''`), 'all');
    emptyNeedsYou = true;
    await pressKey('1', 'Digit1');
    await waitFor(`document.querySelector('.tp-root')?.dataset.loadState === 'content' && document.querySelectorAll('[data-bucket]').length === 0`, 'empty Needs You strip collapses to 0px');
    assert.equal(await evalJs<number>(`document.querySelectorAll('[data-bucket]').length`), 0);
    assert.equal(await evalJs<string | undefined>(`window.__t183.getParams().horizon`), undefined, 'Explore horizon cleared on leaving Explore');
    // Returning to Explore via `2` restores its remembered horizon=all.
    await pressKey('2', 'Digit2');
    await waitFor(`window.__t183.getParams().horizon === 'all'`, 'Explore horizon restored');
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
      await send('Page.navigate', { url: `${origin}/?tab=pipeline&filter=needs_you` });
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
      // On Pipeline, first nav entry is peer-triage-toggle; step once more to land on triage:fw-t-land.
      if ((await evalJs<string>(`document.querySelector('[data-cursor="true"]')?.dataset.navKey ?? ''`)) === 'pill:peer-triage') {
        await pressKey('j', 'KeyJ');
      }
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

  it('renders shift-left triage Problem, Proposed guard & Downsides cleanly at 375/443/1440 LTR & RTL with symmetric toggle', async () => {
    const now = Date.now();
    emptyNeedsYou = true;
    errors.length = 0;
    const shotsDir = process.env['IMP_SHOTS_DIR'] || '';
    if (shotsDir) mkdirSync(shotsDir, { recursive: true });
    mockTriageItems = [
      {
        id: 'fw-sl-boundary',
        kind: 'shift_left_ratchet',
        source: 'shift_left',
        trusted: true,
        priority: 1,
        title: '2 review rejections tagged "boundary"',
        ask: 'task-159 (Plugin scaffold) · task-496 (Runtime audit)',
        areas: ['verifiers'],
        action_path: '/api/flywheel/triage/fw-sl-boundary',
        expected_revision: 'shift_left:rev-1',
        updated_at: now - 600_000,
        context: {
          kind_label: 'Recurring defect',
          source_label: 'Shift-left',
          source_description: 'Automated counter that flags repeated defect labels or landing failures in a 14-day window (no LLM calls; does not verify a shared root cause).',
          automated: true,
          blocks_landing: false,
          rule_id: 'boundary',
          rule_label: 'Boundary',
          headline: '2 review rejections tagged "boundary"',
          summary: 'task-159 (Plugin scaffold) · task-496 (Runtime audit)',
          why_it_matters: '2 occurrences hit the threshold of 2 in 14 days. Boundary bugs let invalid inputs or drifted contracts cross module seams, though each rejection is often a distinct fix.',
          caveat: 'No concrete guard is drafted yet. "boundary" is a broad tag; sampled tasks span disjoint areas (docs, verifiers vs. packages/agents, packages/acp, ui) and may be unrelated bugs. All 2 sampled tasks are already done.',
          recommendation: 'First check whether the sampled rejections share one mechanically checkable contract or validation gap. Prefer a shared parser/type or targeted regression test over a broad verifiers/doctor.sh rule; if no shared mechanical cause remains, close with resolution="no_code" or resolution="already_shipped".',
          downsides: 'Static heuristics over broad boundary bugs often cause false positives that block valid changes while missing rephrased bugs. Each new verifiers/doctor.sh rule also adds verifier bloat, runtime, maintenance, and merge friction across parallel tasks, and forcing a guard spends a P1 task and review when a static check is a poor fit.',
          scope_label: 'Candidate targets: verifiers/doctor.sh, eval/',
          finding_count: 2,
          findings: [
            {
              summary: 'task-159 · Add top-level skills/create-plugin/ skill',
              location: 'docs, verifiers · done',
              detail: '(1) widget.toml.tmpl:3 emits dotted kind failing is_valid_plugin_ident; rename dispose() to destroy().',
            },
            {
              summary: 'task-496 · Audit and verify packages/agents and packages/acp runtimes',
              location: 'packages/agents, packages/acp, ui · done',
              detail: '(P1-1) bare binary_path bypasses verify_auth_binary_identity\n(P1-2) detached peer.stop shutdown races teardown\n(P1-3) un-nonced MCP bearer slot leaks literal after crash',
            },
          ],
          file_scopes: ['verifiers/doctor.sh', 'eval/'],
          related_tasks: [
            { id: 'task-159', exists: true, title: 'Add top-level skills/create-plugin/ skill', status: 'done' },
            { id: 'task-496', exists: true, title: 'Audit and verify runtimes', status: 'done' },
          ],
          related_links: [{ label: 'Flywheel health', view: 'flywheel', plugin: 'flywheel' }],
          accept_hint: 'Creates a P1 task in imp::flywheel to check for a shared mechanical root cause (may close as no_code or already_shipped).',
          reject_hint: 'Closes this proposal without creating a task (7-day cooldown before re-proposing).',
        },
      },
      {
        id: 'fw-sl-untrusted',
        kind: 'shift_left_ratchet',
        source: 'external',
        trusted: false,
        priority: 2,
        title: 'External proposal',
        ask: 'External proposal',
        areas: [],
        action_path: '/api/flywheel/triage/fw-sl-untrusted',
        expected_revision: 'ext-1',
        updated_at: now - 300_000,
        context: {
          headline: 'External proposal',
          downsides: '<img src=x onerror=alert(1)> \u202E',
        },
      },
    ];
    try {
      await send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
      await send('Page.navigate', { url: `${origin}/?tab=pipeline&filter=needs_you` });
      await waitFor(`Boolean(document.querySelector('[data-triage-id="fw-sl-boundary"]'))`, 'shift-left triage card');

      // Symmetric open -> close -> reopen via toggle button (and inner chevron), verifying aria-expanded & focus restore.
      const toggleStep = async (inner: boolean) => evalJs<{ expanded: string | null; open: boolean; focused: boolean }>(`(() => {
        const btn = document.querySelector('[data-triage-id="fw-sl-boundary"] [data-part="triage-toggle"]');
        const target = ${inner} ? (btn.querySelector('.imp-tasks-triage-chev') || btn) : btn;
        target.click();
        const next = document.querySelector('[data-triage-id="fw-sl-boundary"] [data-part="triage-toggle"]');
        return {
          expanded: next?.getAttribute('aria-expanded') ?? null,
          open: Boolean(document.querySelector('[data-triage-id="fw-sl-boundary"] [data-part="triage-details"]')),
          focused: document.activeElement === next,
        };
      })()`);
      assert.deepEqual(await toggleStep(false), { expanded: 'true', open: true, focused: true });
      assert.deepEqual(await toggleStep(true), { expanded: 'false', open: false, focused: true });
      assert.deepEqual(await toggleStep(false), { expanded: 'true', open: true, focused: true });

      const content = await evalJs<{
        rec: string; down: string; text: string; untText: string; untImgs: number;
      }>(`(() => {
        document.querySelector('[data-triage-id="fw-sl-untrusted"] [data-part="triage-toggle"]')?.click();
        const c = document.querySelector('[data-triage-id="fw-sl-boundary"]');
        const u = document.querySelector('[data-triage-id="fw-sl-untrusted"]');
        return {
          rec: c.querySelector('[data-part="triage-recommendation"]')?.textContent ?? '',
          down: c.querySelector('[data-part="triage-downsides"]')?.textContent ?? '',
          text: c.textContent ?? '',
          untText: u.querySelector('[data-part="triage-downsides"]')?.textContent ?? '',
          untImgs: u.querySelectorAll('img').length,
        };
      })()`);
      assert.ok(content.rec.includes('Proposed guard') && content.rec.includes('no_code'));
      assert.ok(content.down.includes('Downsides & trade-offs') && content.down.includes('false positives'));
      for (const banned of ['Audit key:', 'Signal:', 'Sample reviews:', 'Actors:', 'more file']) {
        assert.equal(content.text.includes(banned), false, `unexpected ${banned}`);
      }
      assert.ok(content.untText.includes('<img src=x onerror=alert(1)>') && content.untText.includes('\\u{202E}'));
      assert.equal(content.untImgs, 0);

      for (const vp of [
        { w: 443, h: 862, dpr: 2, mobile: true },
        { w: 375, h: 812, dpr: 2, mobile: true },
        { w: 1440, h: 900, dpr: 1, mobile: false },
      ]) {
        await send('Emulation.setDeviceMetricsOverride', { width: vp.w, height: vp.h, deviceScaleFactor: vp.dpr, mobile: vp.mobile });
        for (const dir of ['ltr', 'rtl'] as const) {
          await evalJs(`(() => { document.documentElement.dir = '${dir}'; return new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))); })()`);
          const g = await evalJs<{ docOv: number; scOv: number; small: string[]; actionRows: number }>(`(() => {
            const sc = document.querySelector('#pane-tasks .imp-tasks-scroll');
            const small = [];
            if (${vp.mobile}) {
              const sels = '.imp-tasks-triage-card [data-part="triage-toggle"], .imp-tasks-triage-actions > imp-button, .imp-tasks-triage-chip, .imp-tasks-triage-task-row';
              for (const el of document.querySelectorAll(sels)) {
                const r = el.getBoundingClientRect();
                if (r.width === 0 && r.height === 0) continue;
                if (r.height < 43.5 || r.width < 43.5) small.push((el.getAttribute('data-part') || el.className) + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
              }
            }
            const tops = new Set([...document.querySelectorAll('[data-triage-id="fw-sl-boundary"] .imp-tasks-triage-actions > imp-button')].map((b) => Math.round(b.getBoundingClientRect().top)));
            return {
              docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
              scOv: sc ? sc.scrollWidth - sc.clientWidth : 0,
              small,
              actionRows: tops.size,
            };
          })()`);
          const tag = `sl-${vp.w}-${dir}`;
          assert.ok(g.docOv <= 0, `${tag} docOv=${g.docOv}`);
          assert.ok(g.scOv <= 0, `${tag} scOv=${g.scOv}`);
          assert.deepEqual(g.small, [], `${tag} small=${g.small.join(',')}`);
          assert.equal(g.actionRows, 1, `${tag} actionRows=${g.actionRows}`);
          if (shotsDir && dir === 'ltr' && (vp.w === 443 || vp.w === 1440)) {
            const { data } = await send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
            writeFileSync(resolve(shotsDir, `tasks-${tag}.png`), Buffer.from(data, 'base64'));
          }
        }
      }
      assert.deepEqual(errors, []);
    } finally {
      await evalJs(`document.documentElement.dir = 'ltr'`);
      mockTriageItems = [];
      emptyNeedsYou = false;
    }
  });

  it('S6b: virtualizes 500+ tasks in Explore with DOM <= 1200, SWR 0-mutation, search/deep-link, hide-resize-show & CLS <= 0.01', async () => {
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
          id: `ws-${pad(k + 1)}`, kind: 'container', title: `Workstream ${pad(k + 1)}`,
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
          const sels = '.imp-tasks-stage-toggle, .imp-tasks-batch-pill, .imp-tasks-done-summary, .imp-tasks-ws-head, .imp-tasks-map-row, .imp-tasks-flow-row, .imp-tasks-compass-neighbor, .imp-tasks-toggle-btn, .imp-tasks-triage-toggle, .imp-tasks-options-row > imp-button';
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
      // 1. Small Explore list sanity (<= 30) has zero vlist/vspacer.
      const savedLf = largeFixture;
      largeFixture = null;
      await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await send('Page.navigate', { url: `${origin}/?tab=explore` });
      await waitFor(`Boolean(document.querySelector('[data-workstream-id="ws-nav"]'))`, 'small explore list');
      assert.equal(await evalJs<number>(`document.querySelectorAll('.imp-tasks-vlist, .imp-tasks-vspacer').length`), 0);
      largeFixture = savedLf;

      // 2. 500-task Explore @ 1440x900 + unchanged 200/304 0-mutation SWR + 1x V8 diff benchmark.
      await send('Page.navigate', { url: `${origin}/?tab=explore` });
      await waitFor(`document.querySelector('#pane-tasks .imp-tasks-scroll')?.dataset.hasVirtual === 'true'`, 'virtual explore');
      await raf2();
      const eInit = await audit('explore-1440-init', false);
      assert.equal(await evalJs<number>(`window.__t183.findSearch().getItems().length`), 500, 'Explore indexes all 500 tasks');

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

      // 3. Warm chat -> tasks switch @ 1440x900 (latency, LoAF > 50ms, CLS <= 0.01).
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

      // 4. Hide -> resize (1440 -> 375 -> 443 -> 375) -> show: 0 hidden layout passes, clean re-measure.
      await evalJs(`window.__t183.setParams({ view: 'chat' }); window.__t183.boardSlot.hidden = true;`);
      await raf2();
      const hiddenRo = await evalJs<{ active: number }>(`window.__t183.roStats()`);
      // Explore mounts one <imp-tabs> lens bar whose ResizeObserver disconnects on abort; virtualizer & sticky ROs pause to 0.
      assert.ok(hiddenRo.active <= 1, `<= 1 active ResizeObserver while hidden (got ${hiddenRo.active})`);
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
      const e375 = await audit('explore-reveal-375', true);

      await send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
      await raf2();
      const e443 = await audit('explore-443', true);

      await evalJs(`window.__t183.setParams({ view: 'chat' }); window.__t183.boardSlot.hidden = true;`);
      await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await raf2();
      await evalJs(`window.__t183.boardSlot.hidden = false; window.__t183.setParams({ view: 'tasks' });`);
      await raf2();
      await audit('explore-reveal-1440', false);

      // 5. Deep link ?tab=explore&focus=task-420 (nested 350-task workstream) + facet filter + Clear filters.
      await send('Page.navigate', { url: `${origin}/?tab=explore&focus=task-420` });
      await waitFor(`Boolean(document.querySelector('#pane-tasks [data-task-id="task-420"].is-focused'))`, 'deep-link ?focus=task-420');
      await raf2();
      const dlFocus = await isInView('#pane-tasks [data-task-id="task-420"]');
      assert.ok(dlFocus.ok && dlFocus.cursor === 'true' && dlFocus.focused, `dlFocus: ${JSON.stringify(dlFocus)}`);
      const e1440 = await audit('explore-1440-focus420', false);
      await snapShot('tasks_s6b_explore_1440');
      await evalJs(`window.__t183.setParams({ focus: '', scope: 'ui' })`);
      await raf2();
      assert.equal(await evalJs<boolean>(`document.querySelector('[data-part="explore-bar"]').textContent.includes('Clear filters')`), true);
      await audit('explore-1440-facet-ui', false);
      await evalJs(`window.__t183.setParams({ scope: '' })`);
      await raf2();
      assert.equal(await evalJs<boolean>(`document.querySelector('[data-part="explore-bar"]').textContent.includes('Clear filters')`), false);

      // 6. AbortSignal teardown disconnects all board ResizeObservers (plus DOM cleanup disconnects <imp-tabs>).
      const roBefore = await evalJs<{ created: number; active: number }>(`window.__t183.roStats()`);
      assert.ok(roBefore.created >= 1 && roBefore.active >= 1);
      await evalJs(`window.__t183.ac.abort(); window.__t183.boardSlot.replaceChildren();`);
      const roAfter = await evalJs<{ created: number; active: number }>(`window.__t183.roStats()`);
      assert.equal(roAfter.active, 0, '0 active ResizeObservers after abort');

      console.log(`S6B_CDP_RECEIPTS ${JSON.stringify({
        diffBench,
        dom: {
          exploreInit1440: eInit.boardDom, exploreFocus1440: e1440.boardDom,
          explore375: e375.boardDom, explore443: e443.boardDom,
          total1440: eInit.totalDom, total375: e375.totalDom,
        },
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
      await send('Page.navigate', { url: `${origin}/?view=tasks&tab=pipeline&filter=needs_you` });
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
          bucketBadge: document.querySelector('[data-bucket="triage"] [data-part="peer-triage-toggle"] imp-badge')?.textContent?.trim() ?? '',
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
          if (m && m[1] !== 'summary' && m[1] !== 'pipeline') {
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
            return Promise.resolve(jsonRes({
              ok: true, store_id: 'default', preset: 'needs_you', count: 7, default_tab: 'pipeline',
              needs_you_counts: { total: 7 + triageItems.length, decision: 0, review: 0, triage: 7 + triageItems.length, stalled: 0 },
            }));
          }
          if (url.includes('/pipeline')) {
            const items = allRows.map((r) => ({
              id: r.id, title: r.title, executor_id: 'local', source_id: 'tasks', source_label: 'Tasks',
              stage: r.status === 'todo' ? 'queued' : 'working', stage_label: r.status === 'todo' ? 'Queued' : 'Working',
              raw_status: r.status, priority: r.priority, stage_age_ms: 60_000,
              dispatch_parked: false, conflict_peeled: false, blocks_count: 0,
            }));
            return Promise.resolve(jsonRes({
              window: '24h', source: 'all', executor: 'all', now_ms: now, warming: false, truncated: false,
              control_endpoint: '/api/tasks/pipeline/control',
              capabilities: { dispatch_control: true, train_control: false, swarm_enabled: true, flywheel_enabled: false, flywheel_running: false },
              summary: { active_wip: items.length, queued: 7, ready: 7, working: 40, in_review: 0, approved: 0, submitted: 0, landed_in_window: 0, workers_active: 1, workers_max: null, reviewers_active: 0, cycle_sample_count: 0, median_cycle_ms: null, p90_cycle_ms: null },
              stages: [
                { id: 'queued', label: 'Queued', count: 7, primary_sub: '7 ready', tone: 'neutral' },
                { id: 'working', label: 'Working', count: 40, primary_sub: '1 worker', tone: 'ok' },
              ],
              lane_health: {
                circuit_breaker: { configured: true, state: 'closed', label: 'OK', parked_count: 0, parked_items: [], circuit_open: false, external_pause_active: false },
                submit_lane: { configured: false, controls_enabled: false, state: 'unconfigured', paused: false, queued: 0 },
                promote_lane: { configured: false, controls_enabled: false, state: 'unconfigured', paused: false, promoting: 0 },
                merge_train: null,
              },
              items,
              pressure_series: { bucket_ms: 3_600_000, buckets: [] },
              throughput_series: { bucket_ms: 3_600_000, buckets: [] },
            }));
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
      let params = { view: 'tasks', tab: 'pipeline', filter: 'needs_you' };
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

      // 3) Clear needs_you filter to show Pipeline .tp-item-row items (expand past page size 12 so >= 20 ip rows are live); 10+ row < 80ms pointer & j/k sweeps = 0 GETs.
      await waitUntil(() => curInFlight === 0, 'post-mutation settled');
      navigate({ filter: '' });
      await waitUntil(() => contentEl.querySelectorAll('.tp-item-row[data-task-id^="ip-"]').length >= 1, 'pipeline ip rows rendered');
      const moreBtn = contentEl.querySelector('.tp-more-btn');
      if (moreBtn && !moreBtn.hidden) {
        moreBtn.click();
        await raf2();
      }
      await waitUntil(() => contentEl.querySelectorAll('.tp-item-row[data-task-id^="ip-"]').length >= 12, 'pipeline expanded ip rows');
      const ipCards = [...contentEl.querySelectorAll('.tp-item-row[data-task-id^="ip-"]')];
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
      const pickColdIp = () => [...contentEl.querySelectorAll('.tp-item-row[data-task-id^="ip-"]')].find((c) => c.dataset.taskId?.startsWith('ip-') && !detReqs.some((r) => r.id === c.dataset.taskId));
      const hCard = pickColdIp();
      const hId = hCard.dataset.taskId;
      hCard.dispatchEvent(new PointerEvent('pointerover', { bubbles: true, pointerType: 'mouse' }));
      await waitUntil(() => detReqs.some((r) => r.id === hId) && curInFlight === 0 && pages.has('tasks:detail:' + hId), 'hover dwell ' + hId);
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
      await waitUntil(() => detReqs.some((r) => r.id === jkId) && curInFlight === 0 && pages.has('tasks:detail:' + jkId), 'jk dwell ' + jkId);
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
      await send('Page.navigate', { url: `${origin}/?view=tasks&tab=pipeline` });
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
      await evalJs(`window.__t183.setParams({ view: 'tasks', tab: 'pipeline', task: 't-rev' })`);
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
      await send('Page.navigate', { url: `${origin}/?view=tasks&tab=pipeline` });
      await waitFor(`Boolean(document.querySelector('[data-task-id="t-quiet-rev"] [data-action="nudge-unblock"]') && document.querySelector('[data-task-id="t-ext-blk"] [data-action="nudge-unblock"]'))`, 'nudge buttons rendered');

      const labels = await evalJs<{ quiet: string[]; ext: string[] }>(`({
        quiet: [...document.querySelectorAll('[data-task-id="t-quiet-rev"] .imp-tasks-options-row imp-button')].map((b) => b.textContent.trim()),
        ext: [...document.querySelectorAll('[data-task-id="t-ext-blk"] .imp-tasks-options-row imp-button')].map((b) => b.textContent.trim()),
      })`);
      assert.deepEqual(labels.quiet, ['Details', 'Ping lead', 'Defer 4h', 'Park']);
      assert.deepEqual(labels.ext, ['Resume', 'Ping lead', 'Retry', 'Details', 'Park', 'Defer 4h']);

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
      assert.deepEqual(n0, { sameCard: true, sameBtn: true, text: 'Pinged lead', dis: true, hasOv: true, tone: 'info' });
      for (let i = 0; i < 40 && !heldMutations.length; i++) await new Promise((r) => setTimeout(r, 20));
      assert.equal(heldMutations.length, 1, 'double-tap sends 1 POST');
      assert.ok(typeof heldMutations[0]!.body['client_op_id'] === 'string');
      heldMutations.shift()!.reply(500, { ok: false, error: 'nudge boom' });
      await waitFor(`document.querySelector('[data-task-id="t-quiet-rev"] [data-action="nudge-unblock"]')?.textContent.trim() === 'Ping lead' && window.__tNudge?.tone === 'danger'`, 'nudge 500 rollback');

      await evalJs(`(() => {
        document.querySelector('[data-task-id="t-quiet-rev"] [data-action="nudge-unblock"]').click();
        window.__tNudge2 = [...document.querySelectorAll('imp-toast')].filter((e) => !e.dismissed).at(-1);
      })()`);
      for (let i = 0; i < 40 && !heldMutations.length; i++) await new Promise((r) => setTimeout(r, 20));
      const nudgedAt = Date.now();
      mockExtraTasks = mockExtraTasks.map((t) => t['id'] === 't-quiet-rev' ? { ...t, version: 5, last_nudged_at_ms: nudgedAt } : t);
      heldMutations.shift()!.reply(200, { ok: true, nudged: true, cooldown: false, last_nudged_at_ms: nudgedAt, node_version: 5 });
      await waitFor(`window.__tNudge2?.tone === 'ok' && document.querySelector('[data-task-id="t-quiet-rev"] [data-action="nudge-unblock"]')?.textContent.trim() === 'Pinged lead'`, 'nudge 200 settle');
      assert.equal(await evalJs<boolean>(`document.querySelector('[data-task-id="t-quiet-rev"] [data-action="nudge-unblock"]').disabled`), true);

      // Detail drawer for blocked task exposes Ping lead and confirms at 0ms -> 409 warn rollback.
      await evalJs(`window.__t183.setParams({ view: 'tasks', tab: 'pipeline', task: 't-dep-blk' })`);
      await waitFor(`Boolean(document.querySelector('#pane-task-detail .imp-tasks-detail-blocker [data-action="nudge-unblock"]'))`, 'detail blocker Ping lead');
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
      assert.deepEqual(d0, { text: 'Pinged lead', dis: true, tone: 'info' });
      for (let i = 0; i < 40 && !heldMutations.length; i++) await new Promise((r) => setTimeout(r, 20));
      heldMutations.shift()!.reply(409, { ok: false, error: 'closed' });
      await waitFor(`document.querySelector('#pane-task-detail .imp-tasks-detail-blocker [data-action="nudge-unblock"]')?.textContent.trim() === 'Ping lead' && window.__tDetN?.tone === 'warn'`, 'detail nudge 409 rollback');
      assert.deepEqual(errors.filter((e) => !e.includes('500') && !e.includes('409')), []);
    } finally {
      while (heldMutations.length > 0) heldMutations.shift()!.reply(200, { ok: true });
      holdMutationPaths = new Set();
      mockExtraTasks = [];
    }
  });

  it('task-fw-e7dc8830aaba34c7: keeps halted tasks in Needs You Stalled / Failed and renders calm Auto-handling detail banner', async () => {
    const now = Date.now();
    errors.length = 0;
    mutations.length = 0;
    emptyNeedsYou = false;
    mockExtraTasks = [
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
      await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await send('Page.navigate', { url: `${origin}/?view=tasks&tab=pipeline` });
      await waitFor(`Boolean(document.querySelector('[data-bucket="stalled"] [data-task-id="t-halt-co"]'))`, 'halted bucket rendered');
      const stalledIds = await evalJs<string[]>(`[...document.querySelectorAll('[data-bucket="stalled"] [data-task-id]')].map((e) => e.dataset.taskId).sort()`);
      assert.deepEqual(stalledIds, ['t-halt-co', 't-halt-ext', 't-stall']);

      // Detail drawer for auto-rebasing task shows calm banner, 0 danger badges, 0 primary buttons.
      await evalJs(`window.__t183.setParams({ view: 'tasks', tab: 'pipeline', task: 't-ah-rebase' })`);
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

      // Halted circuit-open task 1-tap Retry dispatches PATCH -> todo.
      await evalJs(`window.__t183.setParams({ view: 'tasks', tab: 'pipeline', task: '' })`);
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
      mockExtraTasks = [];
    }
  });

  it('hierarchical sticky section headers across Explore (virtualized workstreams), Task Detail, RTL, 125% scale & density', async () => {
    errors.length = 0;
    const now = Date.now();
    const mkRow = (id: string, status: string, extra: Record<string, unknown> = {}): Record<string, unknown> => ({
      id,
      title: `Sticky task ${id} with operational summary`,
      summary: `Operational details for ${id}.`,
      status,
      priority: 1,
      version: 1,
      updated_at: now - 30_000,
      areas: ['ui'],
      tags: ['area:ui'],
      owner: 'agent:worker-1',
      active_form: `Executing ${id}`,
      attention: null,
      ...extra,
    });
    const longDesc = Array.from({ length: 18 }, (_, i) =>
      `Paragraph ${i + 1}: Detailed sticky-section verification prose ensuring the Summary section spans well past the scrollport threshold so its header pins and cleanly pushes off into Discussion.`
    ).join('\n\n');
    const active: Array<Record<string, unknown>> = [
      ...Array.from({ length: 5 }, (_, i) => mkRow(`s-ny-${i}`, 'blocked', {
        blocked_kind: 'external',
        blocked_reason: `Blocked reason ${i}`,
        attention: { reason: 'stalled', ask: `Unblock ${i}`, since_ms: now - 120_000, unblocks_count: 2 },
      })),
      ...Array.from({ length: 14 }, (_, i) => mkRow(`s-ip-${i}`, 'in_progress', i === 0 ? { description: longDesc } : {})),
      ...Array.from({ length: 8 }, (_, i) => mkRow(`s-rev-${i}`, 'in_review')),
      ...Array.from({ length: 12 }, (_, i) => mkRow(`s-app-a-${i}`, 'approved')),
      ...Array.from({ length: 12 }, (_, i) => mkRow(`s-app-b-${i}`, 'approved')),
      ...Array.from({ length: 6 }, (_, i) => mkRow(`s-todo-${i}`, 'todo')),
    ];
    const done: Array<Record<string, unknown>> = [
      ...Array.from({ length: 10 }, (_, i) => mkRow(`s-d30-${i}`, 'done', { completed_at_ms: now - (i + 1) * 60_000 })),
      ...Array.from({ length: 10 }, (_, i) => mkRow(`s-d24-${i}`, 'done', { completed_at_ms: now - (i + 2) * 3_600_000 })),
      ...Array.from({ length: 10 }, (_, i) => mkRow(`s-dwk-${i}`, 'done', { completed_at_ms: now - (i + 2) * 24 * 3_600_000 })),
    ];
    const wsBigIds = [
      ...Array.from({ length: 14 }, (_, i) => `s-ip-${i}`),
      ...Array.from({ length: 8 }, (_, i) => `s-rev-${i}`),
    ];
    const workstreams: Array<Record<string, unknown>> = [
      {
        id: 'ws-lead', kind: 'container', title: 'Lead Workstream',
        done_count: 0, total_count: 2, leaf_counts: { todo: 2 },
        active_agents: ['agent:worker-1'], critical_blocker: null,
        areas: ['ui'], completed: false, task_ids: ['s-todo-0', 's-todo-1'],
        updated_at: now - 1_000, priority: 1,
      },
      {
        id: 'ws-big', kind: 'container', title: 'Primary Sticky Workstream',
        done_count: 0, total_count: wsBigIds.length, leaf_counts: { in_progress: 14, in_review: 8 },
        active_agents: ['agent:worker-1'], critical_blocker: null,
        areas: ['ui'], completed: false, task_ids: wsBigIds,
        updated_at: now - 2_000, priority: 1,
      },
      ...Array.from({ length: 42 }, (_, k) => ({
        id: `ws-v-${k}`, kind: 'container', title: `Virtualized Workstream ${k}`,
        done_count: 0, total_count: 1, leaf_counts: { todo: 1 },
        active_agents: ['agent:worker-1'], critical_blocker: null,
        areas: ['ui'], completed: false, task_ids: [`s-todo-${k % 6}`],
        updated_at: now - (k + 3) * 1_000, priority: 2,
      })),
    ];
    largeFixture = {
      active,
      done,
      triage: [],
      workstreams,
      mergeTrain: {
        enabled: true,
        running: true,
        batches: [
          { batch_id: '83', phase: 'verifying', tier: 'ui', task_ids: Array.from({ length: 12 }, (_, i) => `s-app-a-${i}`), count: 12, started_at_ms: now - 60_000 },
          { batch_id: '84', phase: 'promoting -> main', tier: 'rust', task_ids: Array.from({ length: 12 }, (_, i) => `s-app-b-${i}`), count: 12, started_at_ms: now - 30_000 },
        ],
      },
      etag: 'W/"u:1:alice:sticky-1"',
      allow304: false,
      notModifiedCount: 0,
      holdDetailId: null,
      releaseDetail: null,
      detailOverrides: {
        's-ip-0': {
          thread: Array.from({ length: 14 }, (_, i) => ({
            id: `dm-${i}`,
            author: i % 2 === 0 ? 'agent:lead' : 'agent:worker-1',
            body: `Discussion message ${i + 1}: verifying sticky section pinning and clean push-off inside the task detail scroller.`,
            thread_id: 'th-1',
            node_id: 's-ip-0',
            waiting_on: [],
            created_at: now - (14 - i) * 60_000,
          })),
          timeline: Array.from({ length: 45 }, (_, i) => ({
            id: `ev-${i}`,
            kind: 'task.updated',
            actor: 'agent:worker-1',
            ts: now - (45 - i) * 30_000,
            summary: `Activity event ${i + 1}: recorded sticky scroll checkpoint with extended line content for tall detail scrolling.`,
          })),
        },
      },
    };
    const raf3 = () => evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))))`);
    const shotDir = process.env['IMP_TASKS_SCREENSHOT_DIR']?.trim() || '';
    const snap = async (name: string): Promise<void> => {
      if (!shotDir) return;
      mkdirSync(shotDir, { recursive: true });
      const { data } = (await send('Page.captureScreenshot', { format: 'png' })) as { data: string };
      writeFileSync(resolve(shotDir, `tasks_sticky_${name}.png`), Buffer.from(data, 'base64'));
    };
    const densityCdp = {
      eval: <T,>(expr: string) => evalJs<T>(expr),
      send: (method: string, params?: Record<string, unknown>) => send(method, params),
    };
    const assertStuckFocusVisible = async (sel: string, scrollerSel: string, label: string, keepFocus = false): Promise<void> => {
      const savedTop = await evalJs<number>(`document.querySelector(${JSON.stringify(scrollerSel)}).scrollTop`);
      const [sample] = await auditFocusVisible(densityCdp, [sel]);
      assert.ok(sample, `${label}: missing focus-visible sample for ${sel}`);
      const state = await evalJs<{
        matched: boolean; stuck: string; outlineOffset: number; outlineWidth: number;
        ringTop: number; scTop: number;
      }>(`(async () => {
        const sc = document.querySelector(${JSON.stringify(scrollerSel)});
        if (Math.abs(sc.scrollTop - ${savedTop}) > 0.5) {
          sc.scrollTop = ${savedTop};
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        }
        const el = document.querySelector(${JSON.stringify(sel)});
        const cs = getComputedStyle(el);
        const ow = cs.outlineStyle === 'none' ? 0 : (parseFloat(cs.outlineWidth) || 0);
        const oo = parseFloat(cs.outlineOffset) || 0;
        const r = el.getBoundingClientRect();
        const out = {
          matched: el.matches(':focus-visible'),
          stuck: el.dataset.impStickyStuck || el.closest('[data-imp-sticky-head]')?.dataset.impStickyStuck || '',
          outlineOffset: oo,
          outlineWidth: ow,
          ringTop: r.top - (ow + oo),
          scTop: sc.getBoundingClientRect().top + (sc.clientTop || 0),
        };
        if (!${keepFocus}) el.blur();
        return out;
      })()`);
      assert.equal(sample.ok, true, `${label} auditFocusVisible: ${JSON.stringify(sample)}`);
      assert.equal(state.matched, true, `${label} must match :focus-visible while stuck: ${JSON.stringify(state)}`);
      assert.equal(state.stuck, 'true', `${label} must remain stuck during :focus-visible check: ${JSON.stringify(state)}`);
      assert.ok(state.outlineWidth > 0, `${label} outlineWidth > 0, got ${state.outlineWidth}`);
      assert.ok(state.outlineOffset <= 0, `${label} :focus-visible outlineOffset <= 0, got ${state.outlineOffset}`);
      assert.ok(state.ringTop >= state.scTop - 1, `${label} focus ring top clipped: ${state.ringTop} < ${state.scTop}`);
    };

    try {
      // 1. Open Task Detail at 1440x900 and verify sticky pinning, push-off, and Activity collapse-while-stuck.
      await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await send('Page.navigate', { url: `${origin}/?tab=explore&task=s-ip-0` });
      await evalJs(`document.documentElement.dataset.theme = 'terminal-one-dark'; document.documentElement.dataset.scheme = 'dark';`);
      // Reset scale/RTL, open Task Detail at 1440x900 and verify sticky pinning, push-off, and Activity collapse-while-stuck.
      await evalJs(`document.documentElement.dir = 'ltr'; document.documentElement.style.removeProperty('--imp-text-scale'); document.documentElement.dataset.scheme = 'dark';`);
      await waitFor(`Boolean(document.querySelector('#pane-task-detail .imp-tasks-detail details[data-part="activity"]'))`, 'detail activity ready');
      await raf3();
      const detSticky = await evalJs<{
        count: number; hasOpaque: boolean; detTop: number; detBot: number;
        sumTop: number; sumStuck: string; sumBw: number; sumBc: string;
        thrTop: number; thrStuck: string; sumBotAfterPush: number;
        actClosedPos: string; actClosedCol: string;
        actTop: number; actStuck: string; thrBotAfterPush: number;
      }>(`(async () => {
        const wait3 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
        const det = document.querySelector('#pane-task-detail .imp-tasks-detail');
        const heads = [...det.querySelectorAll('[data-imp-sticky-head]')];
        const sumHead = heads.find((h) => h.textContent.trim() === 'Summary');
        const sumSec = sumHead.closest('[data-imp-sticky-section]');
        const thrSec = det.querySelector('[data-part="thread"]');
        const thrHead = thrSec.querySelector(':scope > [data-imp-sticky-head]');
        const actSec = det.querySelector('details[data-part="activity"]');
        const actSum = actSec.querySelector(':scope > summary');
        const actClosedPos = getComputedStyle(actSum).position;
        const actClosedCol = actSum.dataset.impStickyCollapsed || '';

        det.scrollTop = Math.round(det.scrollTop + sumSec.getBoundingClientRect().top - det.getBoundingClientRect().top + 140);
        await wait3();
        const dr = det.getBoundingClientRect();
        const scs = getComputedStyle(sumHead);
        const sumTop = sumHead.getBoundingClientRect().top;
        const sumStuck = sumHead.dataset.impStickyStuck || '';
        const sumBw = parseFloat(scs.borderBottomWidth || '0');
        const sumBc = scs.borderBottomColor;

        det.scrollTop = Math.round(det.scrollTop + thrSec.getBoundingClientRect().top - det.getBoundingClientRect().top + 140);
        await wait3();
        const thrTop = thrHead.getBoundingClientRect().top;
        const thrStuck = thrHead.dataset.impStickyStuck || '';
        const sumBotAfterPush = sumHead.getBoundingClientRect().bottom;

        // Expand Activity, add trailing room so collapse anchoring is tested (not mere scrollHeight clamping), and scroll deep.
        const footer = det.querySelector('.imp-tasks-detail-footer');
        if (footer) footer.style.paddingBlockEnd = '950px';
        actSum.click();
        await wait3();
        det.scrollTop = Math.round(det.scrollTop + actSec.getBoundingClientRect().top - det.getBoundingClientRect().top + 280);
        await wait3();
        return {
          count: heads.length,
          hasOpaque: heads.every((h) => getComputedStyle(h).backgroundColor !== 'rgba(0, 0, 0, 0)'),
          detTop: dr.top, detBot: dr.bottom,
          sumTop, sumStuck, sumBw, sumBc,
          thrTop, thrStuck, sumBotAfterPush,
          actClosedPos, actClosedCol,
          actTop: actSum.getBoundingClientRect().top,
          actStuck: actSum.dataset.impStickyStuck || '',
          thrBotAfterPush: thrHead.getBoundingClientRect().bottom,
        };
      })()`);
      assert.ok(detSticky.count >= 3, `detail sticky heads=${detSticky.count}`);
      assert.equal(detSticky.hasOpaque, true);
      assert.equal(detSticky.sumStuck, 'true', `detail Summary stuck: ${JSON.stringify(detSticky)}`);
      assert.ok(Math.abs(detSticky.sumTop - detSticky.detTop) <= 1.5, `detail Summary top=${detSticky.sumTop} vs ${detSticky.detTop}`);
      assert.ok(detSticky.sumBw > 0 && detSticky.sumBc !== 'rgba(0, 0, 0, 0)', `detail Summary divider: ${detSticky.sumBw} ${detSticky.sumBc}`);
      assert.equal(detSticky.thrStuck, 'true', `detail Discussion stuck: ${JSON.stringify(detSticky)}`);
      assert.ok(Math.abs(detSticky.thrTop - detSticky.detTop) <= 1.5, `detail Discussion top=${detSticky.thrTop} vs ${detSticky.detTop}`);
      assert.ok(detSticky.sumBotAfterPush <= detSticky.detTop + 2, `detail Summary pushed off: ${detSticky.sumBotAfterPush} vs ${detSticky.detTop}`);
      assert.equal(detSticky.actClosedPos, 'static', 'collapsed Activity summary must not stick');
      assert.equal(detSticky.actClosedCol, 'true');
      assert.equal(detSticky.actStuck, 'true', `detail Activity stuck: ${JSON.stringify(detSticky)}`);
      assert.ok(Math.abs(detSticky.actTop - detSticky.detTop) <= 1.5, `detail Activity top=${detSticky.actTop} vs ${detSticky.detTop}`);
      assert.ok(detSticky.thrBotAfterPush <= detSticky.detTop + 2, `detail Discussion pushed off: ${detSticky.thrBotAfterPush} vs ${detSticky.detTop}`);
      await assertStuckFocusVisible('#pane-task-detail details[data-part="activity"] > summary', '#pane-task-detail .imp-tasks-detail', 'Activity summary', true);
      await snap('detail_activity_1440');
      const actCol = await evalJs<{
        before: number; after: number; open: boolean; pos: string; attr: string; stuck: string; top: number;
      }>(`(async () => {
        const det = document.querySelector('#pane-task-detail .imp-tasks-detail');
        const actSec = det.querySelector('details[data-part="activity"]');
        const actSum = actSec.querySelector(':scope > summary');
        const before = det.scrollTop;
        actSum.click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
        const out = {
          before, after: det.scrollTop, open: actSec.open,
          pos: getComputedStyle(actSum).position,
          attr: actSum.dataset.impStickyCollapsed || '',
          stuck: actSum.dataset.impStickyStuck || '',
          top: actSum.getBoundingClientRect().top,
        };
        const footer = det.querySelector('.imp-tasks-detail-footer');
        if (footer) footer.style.paddingBlockEnd = '';
        return out;
      })()`);
      assert.equal(actCol.open, false);
      assert.equal(actCol.pos, 'static');
      assert.equal(actCol.attr, 'true');
      assert.equal(actCol.stuck, 'false');
      assert.ok(actCol.after < actCol.before - 100, `Activity collapse anchored ${actCol.before} -> ${actCol.after}`);
      assert.ok(Math.abs(actCol.top - detSticky.detTop) <= 4, `collapsed Activity anchored at top: ${actCol.top} vs ${detSticky.detTop}`);

      // Explore (?tab=explore): .imp-tasks-ws-head --imp-surface-1 bg, collapsed non-sticky (incl. newly mounted virtualized), pinning, :focus-visible & collapse-while-stuck.
      await send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
      await send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
      await send('Page.navigate', { url: `${origin}/?tab=explore` });
      await waitFor(`Boolean(document.querySelector('[data-workstream-id="ws-big"] .imp-tasks-ws-head'))`, 'explore sticky ready');
      await raf3();
      const expProbe = await evalJs<{
        hasVirtual: string; wsBg: string; headBg: string; surf1: string; surf2: string;
        closedPos: string; closedCol: string;
        tailWasMounted: boolean; tailId: string; tailSyncCol: string; tailCol: string; tailPos: string;
        scTop: number; openTop: number; openStuck: string; openBw: number; openBc: string;
      }>(`(async () => {
        const wait3 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
        const sc = document.querySelector('#pane-tasks .imp-tasks-scroll');
        const hasVirtual = sc.dataset.hasVirtual || '';
        const ws = document.querySelector('[data-workstream-id="ws-big"]');
        const head0 = ws.querySelector(':scope > .imp-tasks-ws-head');
        const p = document.createElement('span');
        p.style.cssText = 'display:none;background-color:var(--imp-surface-1);';
        sc.appendChild(p);
        const surf1 = getComputedStyle(p).backgroundColor;
        p.style.backgroundColor = 'var(--imp-surface-2)';
        const surf2 = getComputedStyle(p).backgroundColor;
        p.remove();
        const wsBg = getComputedStyle(ws).backgroundColor;
        const headBg = getComputedStyle(head0).backgroundColor;
        const closedPos = getComputedStyle(head0).position;
        const closedCol = head0.dataset.impStickyCollapsed || '';

        // Scroll far down so virtHost mounts a previously unmounted collapsed workstream; capture its eager attribute on insertion.
        const initialIds = new Set([...sc.querySelectorAll('[data-workstream-id]')].map((el) => el.dataset.workstreamId));
        let tailSyncCol = '';
        let tailId = '';
        const mo = new MutationObserver((recs) => {
          for (const rec of recs) {
            for (const n of rec.addedNodes) {
              if (n instanceof HTMLElement && n.dataset.workstreamId && !initialIds.has(n.dataset.workstreamId) && !tailId) {
                const h = n.querySelector(':scope > .imp-tasks-ws-head');
                if (h) { tailId = n.dataset.workstreamId; tailSyncCol = h.dataset.impStickyCollapsed || ''; }
              }
            }
          }
        });
        mo.observe(sc, { childList: true, subtree: true });
        sc.scrollTop = sc.scrollHeight - sc.clientHeight;
        await wait3();
        mo.disconnect();
        const tailEl = [...sc.querySelectorAll('[data-workstream-id]')].find((el) => !initialIds.has(el.dataset.workstreamId));
        const tailHead = tailEl ? tailEl.querySelector(':scope > .imp-tasks-ws-head') : null;
        const tailWasMounted = Boolean(tailHead);
        const tailCol = tailHead ? (tailHead.dataset.impStickyCollapsed || '') : '';
        const tailPos = tailHead ? getComputedStyle(tailHead).position : '';

        // Scroll back to top, expand ws-big, scroll deep inside it, check pinning + :focus-visible, then collapse-while-stuck.
        sc.scrollTop = 0;
        await wait3();
        const ws2 = document.querySelector('[data-workstream-id="ws-big"]');
        ws2.querySelector(':scope > .imp-tasks-ws-head').click();
        await wait3();
        const wsOpen = document.querySelector('[data-workstream-id="ws-big"]');
        const hOpen = wsOpen.querySelector(':scope > .imp-tasks-ws-head');
        sc.scrollTop = Math.round(sc.scrollTop + wsOpen.getBoundingClientRect().top - sc.getBoundingClientRect().top + 320);
        await wait3();
        const sr = sc.getBoundingClientRect();
        const hcs = getComputedStyle(hOpen);
        const openTop = hOpen.getBoundingClientRect().top;
        const openStuck = hOpen.dataset.impStickyStuck || '';
        const openBw = parseFloat(hcs.borderBottomWidth || '0');
        const openBc = hcs.borderBottomColor;
        return {
          hasVirtual, wsBg, headBg, surf1, surf2, closedPos, closedCol,
          tailWasMounted, tailId, tailSyncCol, tailCol, tailPos,
          scTop: sr.top, openTop, openStuck, openBw, openBc,
        };
      })()`);
      assert.equal(expProbe.hasVirtual, 'true', 'Explore fixture must be virtualized');
      assert.equal(expProbe.headBg, expProbe.surf1, `ws-head bg=${expProbe.headBg} must match --imp-surface-1=${expProbe.surf1} (not surf2=${expProbe.surf2})`);
      assert.equal(expProbe.headBg, expProbe.wsBg, 'ws-head bg must match .imp-tasks-workstream bg');
      assert.equal(expProbe.closedPos, 'static', 'collapsed ws-head must not stick');
      assert.equal(expProbe.closedCol, 'true');
      assert.equal(expProbe.tailWasMounted, true, 'expected newly mounted virtualized workstream on scroll');
      assert.equal(expProbe.tailSyncCol, 'true', `newly mounted ${expProbe.tailId} must eagerly set data-imp-sticky-collapsed="true"`);
      assert.equal(expProbe.tailCol, 'true', `newly mounted ${expProbe.tailId} must stay data-imp-sticky-collapsed="true"`);
      assert.equal(expProbe.tailPos, 'static', `newly mounted collapsed ${expProbe.tailId} must not stick`);
      assert.equal(expProbe.openStuck, 'true', `expanded ws-head stuck: ${JSON.stringify(expProbe)}`);
      assert.ok(Math.abs(expProbe.openTop - expProbe.scTop) <= 1.5, `ws-head top=${expProbe.openTop} vs scTop=${expProbe.scTop}`);
      assert.ok(expProbe.openBw > 0 && expProbe.openBc !== 'rgba(0, 0, 0, 0)', `ws-head stuck divider: ${expProbe.openBw} ${expProbe.openBc}`);
      await snap('explore_ws_443');
      await assertStuckFocusVisible('[data-workstream-id="ws-big"] > .imp-tasks-ws-head > .imp-tasks-ws-toggle', '#pane-tasks .imp-tasks-scroll', 'ws-head-toggle', true);
      const expCol = await evalJs<{
        before: number; after: number; exp: string; pos: string; attr: string; top: number; focused: boolean;
      }>(`(async () => {
        const sc = document.querySelector('#pane-tasks .imp-tasks-scroll');
        const btnOpen = document.querySelector('[data-workstream-id="ws-big"] > .imp-tasks-ws-head > .imp-tasks-ws-toggle');
        const before = sc.scrollTop;
        btnOpen.click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
        const hCol = document.querySelector('[data-workstream-id="ws-big"] > .imp-tasks-ws-head');
        const btnCol = hCol.querySelector('.imp-tasks-ws-toggle');
        return {
          before, after: sc.scrollTop,
          exp: btnCol.getAttribute('aria-expanded') || '',
          pos: getComputedStyle(hCol).position,
          attr: hCol.dataset.impStickyCollapsed || '',
          top: hCol.getBoundingClientRect().top,
          focused: document.activeElement === btnCol,
        };
      })()`);
      assert.equal(expCol.exp, 'false');
      assert.equal(expCol.pos, 'static');
      assert.equal(expCol.attr, 'true');
      assert.equal(expCol.focused, true, 'collapsed ws-head must retain/restore focus');
      assert.ok(expCol.after < expCol.before - 100, `ws-head collapse anchored ${expCol.before} -> ${expCol.after}`);
      assert.ok(expCol.top >= expProbe.scTop - 2 && expCol.top <= expProbe.scTop + 12, `collapsed ws-head visible at top: ${expCol.top} vs ${expProbe.scTop}`);

      // Light theme + RTL + 125% text scale at 375x812 and 1440x900 on Explore.
      for (const [w, h, mob, scheme, dir, scale] of [
        [375, 812, true, 'light', 'rtl', '1.25'],
        [1440, 900, false, 'dark', 'ltr', '1.25'],
      ] as const) {
        await send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 1, mobile: mob });
        await send('Emulation.setTouchEmulationEnabled', { enabled: mob, ...(mob ? { maxTouchPoints: 5 } : {}) });
        await evalJs(`(async () => {
          const de = document.documentElement;
          de.dir = ${JSON.stringify(dir)};
          de.dataset.scheme = ${JSON.stringify(scheme)};
          de.style.setProperty('--imp-text-scale', ${JSON.stringify(scale)});
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
        })()`);
        const rep = await auditLayoutDensity(densityCdp, {
          name: `tasks-sticky-explore-${w}-${scheme}-${dir}`,
          mobile: mob,
          scopeSelector: '#pane-tasks',
          scrollerSelector: '#pane-tasks .imp-tasks-scroll',
          chromeSelectors: ['#topbar'],
          minContentRatio: mob ? 0.65 : 0.75,
          checkHitTargets: false,
          hitOverlapSelectors: ['.imp-section-sticky-head'],
          clsMode: 'none',
        });
        assert.equal(rep.ok, true, `density ${w} ${scheme} ${dir}: ${JSON.stringify(rep.violations)}`);
      }

      assert.deepEqual(errors, []);
    } finally {
      await send('Emulation.setEmulatedMedia', { features: [] }).catch(() => {});
      await send('Emulation.setTouchEmulationEnabled', { enabled: false }).catch(() => {});
      await evalJs(`document.documentElement.dir = 'ltr'; document.documentElement.style.removeProperty('--imp-text-scale'); delete document.documentElement.dataset.theme; delete document.documentElement.dataset.scheme; delete document.documentElement.dataset.impHost; delete document.documentElement.dataset.impCapture;`).catch(() => {});
      largeFixture = null;
    }
  });

  it('gates one-way decision_request inbox cards behind confirmGate with full confirm_prompt, Approve/Deny answer payloads, and focus restore', async () => {
    const now = Date.now();
    const exp = now + 60_000;
    const nonce = '0123456789abcdef0123456789abcdef';
    const digest = 'a'.repeat(64);
    const fullPrompt =
      `Confirm sensitive computer action? | trigger: safety_decision_require_confirmation | ` +
      `principal: agent:worker-1 | session_id: cs-0123456789ab | tool: computer_act | ` +
      `args: {"note":"keep   spaces","pad":"${'x'.repeat(4_050)}"} | ` +
      `challenge_nonce: ${nonce} | action_digest_sha256: ${digest} | expires_at_ms: ${exp}`;
    const updatedPrompt = fullPrompt.replace('keep   spaces', 'updated   spaces');
    const shortAsk = 'Confirm sensitive computer action? | trigger: safety_decision_require_confirmation | principal: agent:worker-1…';
    assert.ok(fullPrompt.length > 4_096);
    assert.ok(shortAsk.length <= 180);

    const clickTrusted = async (sel: string): Promise<void> => {
      await waitFor(`(() => {
        const el = document.querySelector(${JSON.stringify(sel)});
        if (!el) return false;
        const surf = el.closest('.imp-dialog-surface');
        if (surf && surf.dataset.state !== 'open') return false;
        return getComputedStyle(el).pointerEvents !== 'none';
      })()`, `clickable ${sel}`);
      const pt = await evalJs<{ x: number; y: number; hit: boolean; hitDesc: string }>(`(async () => {
        const el = document.querySelector(${JSON.stringify(sel)});
        if (!el) throw new Error('missing ' + ${JSON.stringify(sel)});
        const surf = el.closest('.imp-dialog-surface');
        if (surf) await Promise.allSettled(surf.getAnimations().map((a) => a.finished));
        el.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const r = el.getBoundingClientRect();
        const x = r.left + r.width / 2;
        const y = r.top + r.height / 2;
        const top = document.elementFromPoint(x, y);
        return { x, y, hit: Boolean(top && el.contains(top)), hitDesc: top ? (top.tagName + '.' + top.className) : 'null' };
      })()`);
      assert.equal(pt.hit, true, `expected ${sel} at (${pt.x}, ${pt.y}), got ${pt.hitDesc}`);
      await send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: pt.x, y: pt.y });
      await send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
      await send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
    };

    emptyNeedsYou = true;
    mutations.length = 0;
    errors.length = 0;
    heldMutations.length = 0;
    holdMutationPaths = new Set([
      '/api/inbox/cu-cdp-1/respond',
      '/api/inbox/cu-cdp-2/respond',
      '/api/inbox/cu-cdp-sec/respond',
      '/api/inbox/el-cdp-1/respond',
    ]);
    mockInboxItems = [
      {
        id: 'cu-cdp-1',
        reason: 'decision',
        kind: 'decision_request',
        title: 'Confirm computer action (computer_act)',
        ask: shortAsk,
        confirm_prompt: fullPrompt,
        trigger: 'safety_decision_require_confirmation',
        expires_at_ms: exp,
        options: ['approve', 'deny'],
        requester: 'agent:worker-1',
        since_ms: now - 1_000,
        one_way: true,
      },
      {
        id: 'cu-cdp-2',
        reason: 'decision',
        kind: 'decision_request',
        title: 'Approve host desktop session',
        ask: 'Allow native host desktop control?',
        confirm_prompt: `Allow native host desktop control? | trigger: host_session_open | args: {"reason":"two  spaces"} | expires_at_ms: ${exp}`,
        trigger: 'host_session_open',
        expires_at_ms: exp,
        options: ['approve', 'deny'],
        requester: 'agent:worker-1',
        since_ms: now - 900,
        one_way: true,
      },
      {
        id: 'el-cdp-1',
        reason: 'decision',
        kind: 'elevation_request',
        title: 'Elevate scope',
        ask: 'Need admin scope',
        options: [],
        requester: 'agent:worker-1',
        since_ms: now - 800,
        one_way: true,
      },
    ];
    mockInboxItemsByStore = {
      default: mockInboxItems,
      secondary: [
        {
          id: 'cu-cdp-sec',
          reason: 'decision',
          kind: 'decision_request',
          title: 'Confirm secondary store action',
          ask: 'Run action in secondary store?',
          confirm_prompt: 'Run action in secondary store? | store: secondary',
          options: ['approve', 'deny'],
          requester: 'agent:worker-1',
          since_ms: now - 700,
          one_way: true,
        },
      ],
    };

    try {
      await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await send('Page.navigate', { url: `${origin}/?view=tasks&tab=pipeline` });
      await waitFor(`Boolean(document.querySelector('[data-inbox-id="cu-cdp-1"]') && document.querySelector('[data-inbox-id="cu-cdp-2"]') && document.querySelector('[data-inbox-id="el-cdp-1"]'))`, 'one-way inbox cards rendered');

      // Card stays compact (<= 180-char ask), shows Approve/Deny (not Allow once), and has no inline Decide form.
      const cardInfo = await evalJs<{
        promptText: string;
        hasNonce: boolean;
        approveLabel: string | null;
        hasAllowOnce: boolean;
        hasOptionBtn: boolean;
        hasDecideBtn: boolean;
        hasForm: boolean;
        denyLabel: string | null;
      }>(`(() => {
        const c = document.querySelector('[data-inbox-id="cu-cdp-1"]');
        return {
          promptText: c.querySelector('.imp-tasks-card-prompt.is-oneline')?.textContent ?? '',
          hasNonce: (c.textContent ?? '').includes(${JSON.stringify(nonce)}),
          approveLabel: c.querySelector('[data-action="approve"]')?.textContent?.trim() ?? null,
          hasAllowOnce: Boolean(c.querySelector('[data-action="allow_once"]')),
          hasOptionBtn: Boolean(c.querySelector('[data-action^="option:"]')),
          hasDecideBtn: Boolean(c.querySelector('[data-action="decide"]')),
          hasForm: Boolean(c.querySelector('form, input, textarea, [data-part="decide-panel"]')),
          denyLabel: c.querySelector('[data-action="deny"]')?.textContent?.trim() ?? null,
        };
      })()`);
      assert.deepEqual(cardInfo, {
        promptText: shortAsk,
        hasNonce: false,
        approveLabel: 'Approve',
        hasAllowOnce: false,
        hasOptionBtn: false,
        hasDecideBtn: false,
        hasForm: false,
        denyLabel: 'Deny',
      });

      // Open confirmGate -> full confirm_prompt preserved; untrusted click rejected; Cancel sends 0 POSTs & restores focus.
      const approveSel = '[data-inbox-id="cu-cdp-1"] [data-action="approve"]';
      await evalJs(`document.querySelector(${JSON.stringify(approveSel)}).focus()`);
      await clickTrusted(approveSel);
      await waitFor(`Boolean(document.querySelector('imp-confirm-gate[open] [data-part="confirm"]'))`, 'confirm gate open');
      const gateInfo = await evalJs<{
        title: string;
        dlgTitle: string;
        desc: string;
        dlgDesc: string;
        confirmText: string;
        reversibility: string;
        stillOpenAfterUntrusted: boolean;
      }>(`(() => {
        const g = document.querySelector('imp-confirm-gate[open]');
        const btn = g.querySelector('[data-part="confirm"]');
        btn.click();
        return {
          title: g.title,
          dlgTitle: g.querySelector('.imp-dialog-title')?.textContent ?? '',
          desc: g.description,
          dlgDesc: g.querySelector('.imp-dialog-desc')?.textContent ?? '',
          confirmText: btn.textContent?.trim() ?? '',
          reversibility: g.reversibility,
          stillOpenAfterUntrusted: Boolean(document.querySelector('imp-confirm-gate[open]')),
        };
      })()`);
      assert.equal(gateInfo.title, 'Confirm computer action (computer_act)');
      assert.equal(gateInfo.dlgTitle, 'Confirm computer action (computer_act)');
      assert.equal(gateInfo.desc, fullPrompt);
      assert.equal(gateInfo.dlgDesc, fullPrompt);
      assert.equal(gateInfo.confirmText, 'Approve');
      assert.equal(gateInfo.reversibility, 'one-way');
      assert.equal(gateInfo.stillOpenAfterUntrusted, true);
      assert.equal(mutations.length, 0);

      await clickTrusted('imp-confirm-gate[open] [data-part="cancel"]');
      await waitFor(`!document.querySelector('imp-confirm-gate')`, 'confirm gate closed on Cancel');
      const afterCancel = await evalJs<{ focused: boolean; inert: boolean; bodyOverflow: string }>(`(() => ({
        focused: document.activeElement === document.querySelector(${JSON.stringify(approveSel)}),
        inert: Boolean(document.getElementById('shell')?.inert),
        bodyOverflow: document.body.style.overflow,
      }))()`);
      assert.deepEqual(afterCancel, { focused: true, inert: false, bodyOverflow: '' });
      assert.equal(mutations.length, 0);

      // Reopen and dismiss via Escape -> 0 POSTs & focus restored.
      await clickTrusted(approveSel);
      await waitFor(`Boolean(document.querySelector('imp-confirm-gate[open] [data-part="cancel"]'))`, 'confirm gate reopened');
      await pressKey('Escape', 'Escape');
      await waitFor(`!document.querySelector('imp-confirm-gate')`, 'confirm gate closed on Escape');
      assert.equal(
        await evalJs<boolean>(`document.activeElement === document.querySelector(${JSON.stringify(approveSel)})`),
        true,
        'Escape restores focus to Approve trigger',
      );
      assert.equal(mutations.length, 0);

      // Refresh with only confirm_prompt changed -> updated prompt shown; trusted confirm posts { answer: 'approve' }.
      mockInboxItems = mockInboxItems.map((it) => (it['id'] === 'cu-cdp-1' ? { ...it, confirm_prompt: updatedPrompt } : it));
      mockInboxItemsByStore['default'] = mockInboxItems;
      await evalJs(`window.__t183.board.refresh()`);
      await clickTrusted(approveSel);
      await waitFor(`document.querySelector('imp-confirm-gate[open] [data-part="confirm"]')?.disabled === false`, 'updated confirm gate open');
      assert.equal(
        await evalJs<string>(`document.querySelector('imp-confirm-gate[open] .imp-dialog-desc')?.textContent ?? ''`),
        updatedPrompt,
      );
      await clickTrusted('imp-confirm-gate[open] [data-part="confirm"]');
      await waitFor(`!document.querySelector('imp-confirm-gate')`, 'confirm gate closed on confirm');
      for (let i = 0; i < 40 && !heldMutations.length; i += 1) await new Promise((r) => setTimeout(r, 20));
      assert.equal(heldMutations.length, 1);
      const assertRespondBody = (body: Record<string, unknown>, expected: Record<string, unknown>) => {
        const { client_op_id: opId, ...rest } = body;
        assert.equal(typeof opId, 'string');
        assert.ok((opId as string).length > 0);
        assert.deepEqual(rest, expected);
      };
      const approveMut = heldMutations.shift()!;
      assert.equal(approveMut.path, '/api/inbox/cu-cdp-1/respond');
      assertRespondBody(approveMut.body, { answer: 'approve' });
      mockInboxItems = mockInboxItems.filter((it) => it['id'] !== 'cu-cdp-1');
      mockInboxItemsByStore['default'] = mockInboxItems;
      approveMut.reply(200, { ok: true, item: { node_version: 2 } });
      await waitFor(`!document.querySelector('[data-inbox-id="cu-cdp-1"]')`, 'approved card dismissed');

      // Deny on mobile 375x812 (0px horizontal overflow) posts { answer: 'deny' }.
      await send('Emulation.setDeviceMetricsOverride', { width: 375, height: 812, deviceScaleFactor: 2, mobile: true });
      const mobileOverflow = await evalJs<number>(`document.documentElement.scrollWidth - document.documentElement.clientWidth`);
      assert.ok(mobileOverflow <= 0, `unexpected mobile overflow: ${mobileOverflow}`);
      await clickTrusted('[data-inbox-id="cu-cdp-2"] [data-action="deny"]');
      for (let i = 0; i < 40 && !heldMutations.length; i += 1) await new Promise((r) => setTimeout(r, 20));
      assert.equal(heldMutations.length, 1);
      const denyMut = heldMutations.shift()!;
      assert.equal(denyMut.path, '/api/inbox/cu-cdp-2/respond');
      assertRespondBody(denyMut.body, { answer: 'deny' });
      mockInboxItems = mockInboxItems.filter((it) => it['id'] !== 'cu-cdp-2');
      mockInboxItemsByStore['default'] = mockInboxItems;
      denyMut.reply(200, { ok: true, item: { node_version: 2 } });

      // Sibling elevation_request keeps `Approve ${ib.title}?` and posts { decision: 'approve' }.
      await clickTrusted('[data-inbox-id="el-cdp-1"] [data-action="approve"]');
      await waitFor(`document.querySelector('imp-confirm-gate[open] [data-part="confirm"]')?.disabled === false`, 'elevation confirm gate open');
      assert.equal(
        await evalJs<string>(`document.querySelector('imp-confirm-gate[open] .imp-dialog-title')?.textContent ?? ''`),
        'Approve Elevate scope?',
      );

      // Switching stores while confirmGate is open aborts its signal, closes/removes the modal, leaves 0 stuck inert/scroll-lock, and sends 0 POSTs.
      const mutsBeforeSwitch = mutations.length;
      await evalJs(`(() => {
        const s = window.__t183.sync;
        s.value = { ...s.peek(), storeId: 'secondary', lastSeq: 0 };
      })()`);
      await waitFor(`!document.querySelector('imp-confirm-gate')`, 'confirm gate auto-closed on store switch');
      const afterSwitch = await evalJs<{ inert: boolean; htmlOverflow: string; bodyOverflow: string }>(`(() => ({
        inert: Boolean(document.getElementById('shell')?.inert),
        htmlOverflow: document.documentElement.style.overflow,
        bodyOverflow: document.body.style.overflow,
      }))()`);
      assert.deepEqual(afterSwitch, { inert: false, htmlOverflow: '', bodyOverflow: '' });
      assert.equal(mutations.length, mutsBeforeSwitch, 'store switch while confirmGate is open sends 0 POSTs');

      // Reopening confirmGate on the new store gets a fresh non-aborted signal and completes normally.
      await waitFor(`Boolean(document.querySelector('[data-inbox-id="cu-cdp-sec"]'))`, 'secondary store card rendered');
      await clickTrusted('[data-inbox-id="cu-cdp-sec"] [data-action="approve"]');
      await waitFor(`document.querySelector('imp-confirm-gate[open] [data-part="confirm"]')?.disabled === false`, 'secondary confirm gate open');
      assert.equal(
        await evalJs<string>(`document.querySelector('imp-confirm-gate[open] .imp-dialog-title')?.textContent ?? ''`),
        'Confirm secondary store action',
      );
      await clickTrusted('imp-confirm-gate[open] [data-part="confirm"]');
      await waitFor(`!document.querySelector('imp-confirm-gate')`, 'secondary confirm gate closed on confirm');
      for (let i = 0; i < 40 && !heldMutations.length; i += 1) await new Promise((r) => setTimeout(r, 20));
      assert.equal(heldMutations.length, 1);
      const secMut = heldMutations.shift()!;
      assert.equal(secMut.path, '/api/inbox/cu-cdp-sec/respond');
      assertRespondBody(secMut.body, { answer: 'approve' });
      mockInboxItemsByStore['secondary'] = [];
      secMut.reply(200, { ok: true, item: { node_version: 2 } });

      // Switch back to default store and verify elevation_request still confirms with { decision: 'approve' }.
      await evalJs(`(() => {
        const s = window.__t183.sync;
        s.value = { ...s.peek(), storeId: 'default', lastSeq: 0 };
      })()`);
      await waitFor(`Boolean(document.querySelector('[data-inbox-id="el-cdp-1"]'))`, 'default store elevation card rendered');
      await clickTrusted('[data-inbox-id="el-cdp-1"] [data-action="approve"]');
      await waitFor(`document.querySelector('imp-confirm-gate[open] [data-part="confirm"]')?.disabled === false`, 'elevation confirm gate reopened');
      await clickTrusted('imp-confirm-gate[open] [data-part="confirm"]');
      for (let i = 0; i < 40 && !heldMutations.length; i += 1) await new Promise((r) => setTimeout(r, 20));
      assert.equal(heldMutations.length, 1);
      const elevMut = heldMutations.shift()!;
      assert.equal(elevMut.path, '/api/inbox/el-cdp-1/respond');
      assertRespondBody(elevMut.body, { decision: 'approve' });
      mockInboxItems = [];
      mockInboxItemsByStore['default'] = [];
      elevMut.reply(200, { ok: true });

      assert.deepEqual(errors, []);
    } finally {
      while (heldMutations.length > 0) heldMutations.shift()!.reply(200, { ok: true });
      holdMutationPaths = new Set();
      mockInboxItems = [];
      mockInboxItemsByStore = null;
      emptyNeedsYou = false;
      await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false }).catch(() => undefined);
    }
  });

  it('EX2 S1-S3: Explore Map, Flow, Asks (feedback walks, sized ?w=320 thumbs, true #main channels, 24h receipts), Compass & PNG captures', async () => {
    errors.length = 0;
    emptyNeedsYou = false;
    const nowTs = Date.now();
    mockPromoteState = {
      status: 'failed',
      active: true,
      failed_revs_count: 2,
      failed_revs: [1042, 1043],
      consecutive_failures: 2,
    };
    mockExtraTasks = [
      {
        id: 't-ov-1',
        title: 'Views layout pass A',
        status: 'in_progress',
        priority: 1,
        areas: ['views'],
        file_scopes: ['packages/views/ui/index.ts'],
        updated_at: nowTs - 10_000,
        attention: null,
      },
      {
        id: 't-ov-2',
        title: 'Views layout pass B',
        status: 'in_progress',
        priority: 1,
        areas: ['views'],
        file_scopes: ['packages/views/ui/index.ts'],
        updated_at: nowTs - 20_000,
        attention: null,
      },
      {
        id: 't-fb-walk-1',
        title: 'Tighten Views header spacing',
        status: 'in_progress',
        priority: 1,
        areas: ['views'],
        origin_message_id: 'fb-walk-1',
        origin_context: { view: 'views', url: '/?view=views' },
        origins: [{
          handle: 'node:fb-walk-1', id: 'fb-walk-1', exists: true, deleted: false,
          author: 'human:alice', channel: 'imp::flywheel', thread_id: 'fb-walk-1',
          created_at_ms: nowTs - 900_000, is_feedback: true, context_view: 'views', context_url: '/?view=views',
          image_preview: { url: '/api/blobs/shot-ok', mime_type: 'image/png', filename: 'views.png' },
        }],
        updated_at: nowTs - 900_000,
        attention: null,
      },
      {
        id: 't-fb-walk-2',
        title: 'Fix Settings mobile wrap',
        status: 'in_progress',
        priority: 1,
        areas: ['settings'],
        origin_message_id: 'fb-walk-2',
        origin_context: { view: 'settings', url: '/?view=settings' },
        origins: [{
          handle: 'node:fb-walk-2', id: 'fb-walk-2', exists: true, deleted: false,
          author: 'human:alice', channel: 'imp::flywheel', thread_id: 'fb-walk-2',
          created_at_ms: nowTs - 600_000, is_feedback: true, context_view: 'settings', context_url: '/?view=settings',
          image_preview: { url: '/api/blobs/shot-404', mime_type: 'image/png', filename: 'missing.png' },
        }],
        updated_at: nowTs - 600_000,
        attention: null,
      },
      {
        id: 't-main-th-1',
        title: 'Views spec M1 alignment',
        status: 'in_progress',
        priority: 1,
        areas: ['views'],
        channel: 'imp::flywheel',
        origin_thread_id: 'msg-main-spec',
        origins: [{
          handle: 'node:msg-main-spec', id: 'msg-main-spec', exists: true, deleted: false,
          author: 'human:alice', channel: null, thread_id: 'msg-main-spec',
          title: 'Views spec & system', created_at_ms: nowTs - 1_800_000, is_feedback: false,
        }],
        updated_at: nowTs - 30_000,
        attention: null,
      },
      {
        id: 't-main-th-2',
        title: 'Views spec M2 follow-up',
        status: 'todo',
        priority: 2,
        areas: ['views'],
        channel: 'imp::flywheel',
        origin_thread_id: 'msg-main-spec',
        origins: [{
          handle: 'node:msg-main-spec-2', id: 'msg-main-spec-2', exists: true, deleted: false,
          author: 'human:alice', channel: null, thread_id: 'msg-main-spec',
          text: 'Second slice', created_at_ms: nowTs - 1_700_000, is_feedback: false,
        }],
        updated_at: nowTs - 40_000,
        attention: null,
      },
      {
        id: 't-shipped-24h',
        title: 'Land compact omnibox draft badge',
        status: 'done',
        priority: 1,
        areas: ['workbench'],
        channel: 'imp::flywheel',
        resolution: 'already_shipped',
        change: { submitted_change: 'chg-888', conflict_files: [] },
        completed_at_ms: nowTs - 1_200_000,
        updated_at: nowTs - 1_200_000,
        origin_thread_id: 'msg-main-ship',
        origins: [{
          handle: 'node:msg-main-ship', id: 'msg-main-ship', exists: true, deleted: false,
          author: 'human:alice', channel: null, thread_id: 'msg-main-ship',
          title: 'Shipped #main ask', created_at_ms: nowTs - 3_600_000, is_feedback: false,
        }],
        attention: null,
      },
    ];
    try {
      await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await send('Page.navigate', { url: `${origin}/?tab=explore` });
      await waitFor(`Boolean(document.querySelector('[data-part="explore-horizon"]') && document.querySelector('[data-part="promote-gate-banner"]'))`, 'explore S1 ready');
      await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);

      // 1. Deduplicated promote gate banner (even with omitted error_summary).
      const gateCount = await evalJs<number>(`document.querySelectorAll('[data-part="promote-gate-banner"]').length`);
      assert.equal(gateCount, 1);
      const gateText = await evalJs<string>(`document.querySelector('[data-part="promote-gate-banner"]').textContent ?? ''`);
      assert.ok(gateText.includes('2 failed revs'));

      // 2. Collision radar: tap `2 overlap` cue reveals exact shared path without inflating row height.
      await waitFor(`Boolean(document.querySelector('[data-workstream-id="surface:views"] [data-part="overlap-cue"]'))`, 'overlap cue');
      await evalJs(`document.querySelector('[data-workstream-id="surface:views"] [data-part="overlap-cue"]').click()`);
      await waitFor(`Boolean(document.querySelector('[data-workstream-id="surface:views"] [data-part="overlap-panel"]'))`, 'overlap panel opened');
      const ovText = await evalJs<string>(`document.querySelector('[data-workstream-id="surface:views"] [data-part="overlap-panel"]').textContent ?? ''`);
      assert.ok(ovText.includes('packages/views/ui/index.ts'));
      assert.ok(ovText.includes('t-ov-1') && ovText.includes('t-ov-2'));
      // Close overlap panel before screenshots.
      await evalJs(`document.querySelector('[data-workstream-id="surface:views"] [data-part="overlap-cue"]').click()`);
      await waitFor(`!document.querySelector('[data-workstream-id="surface:views"] [data-part="overlap-panel"]')`, 'overlap panel closed');

      // 3. Clickable critical-blocker button opens cb.task_id without toggling parent workstream row.
      const wsWithBlocker = await evalJs<string>(`document.querySelector('[data-part="critical-blocker"]')?.closest('[data-workstream-id]')?.dataset.workstreamId ?? ''`);
      if (wsWithBlocker) {
        const blockerId = await evalJs<string>(`document.querySelector('[data-workstream-id="${wsWithBlocker}"] [data-part="critical-blocker"]').dataset.blockerTaskId`);
        const expandedBefore = await evalJs<string>(`document.querySelector('[data-workstream-id="${wsWithBlocker}"] > .imp-tasks-ws-head > .imp-tasks-ws-toggle').getAttribute('aria-expanded')`);
        await evalJs(`document.querySelector('[data-workstream-id="${wsWithBlocker}"] [data-part="critical-blocker"]').click()`);
        await waitFor(`window.__t183.getParams().task === ${JSON.stringify(blockerId)}`, 'blocker task drawer opened');
        const expandedAfter = await evalJs<string>(`document.querySelector('[data-workstream-id="${wsWithBlocker}"] > .imp-tasks-ws-head > .imp-tasks-ws-toggle').getAttribute('aria-expanded')`);
        assert.equal(expandedAfter, expandedBefore, 'clicking critical-blocker must not toggle parent row');
        await pressKey('Escape', 'Escape');
        await waitFor(`!window.__t183.getParams().task`, 'drawer closed');
      }

      // 3b. S1 R1 polish: desktop territory head <= 40px height, zero nested interactive buttons inside ws-toggle.
      const deskRowCheck = await evalJs<{ maxH: number; nestedBtns: number; flowCta: boolean }>(`(() => {
        const heads = [...document.querySelectorAll('.imp-tasks-ws-head')];
        const maxH = Math.max(0, ...heads.map((h) => h.getBoundingClientRect().height));
        const nestedBtns = document.querySelectorAll('.imp-tasks-ws-toggle button, .imp-tasks-ws-toggle a').length;
        const flowCta = Boolean(document.querySelector('[data-part="promote-gate-banner"] [data-action="open-flow"]'));
        return { maxH, nestedBtns, flowCta };
      })()`);
      assert.ok(deskRowCheck.maxH <= 40.5, `desktop ws-head height=${deskRowCheck.maxH} <= 40px`);
      assert.equal(deskRowCheck.nestedBtns, 0, 'zero nested <button>/<a> inside .imp-tasks-ws-toggle');
      assert.equal(deskRowCheck.flowCta, true, 'Map gate banner exposes Flow -> CTA');

      // 4. Horizon <imp-popover> symmetric open/close roundtrip (2nd tap, outside tap, Escape, Tab, item select, focus restore, aria-expanded).
      const roundtrip = await auditOverlayRoundtrip({ send }, {
        label: 'explore-horizon-popover',
        triggerSelector: '[data-part="explore-horizon"]',
        overlaySelector: '[data-part="explore-horizon-popover"][open]',
        modality: 'mouse',
        tabDismiss: true,
        actionSelector: '[data-part="explore-horizon-popover"] [data-horizon="24h"]',
        requireAriaExpanded: true,
        checkFocusRestore: true,
      });
      assert.equal(roundtrip.ok, true, formatRoundtripReport(roundtrip));
      await waitFor(`window.__t183.getParams().horizon === '24h'`, 'horizon=24h selected');

      // 5. `?` filter auto-expands matching territories and PageSearch clearFilter (shell Escape) unwinds filter without resetting horizon.
      await evalJs(`window.__t183.setParams({ q: 'Views layout pass A' })`);
      await waitFor(`document.querySelector('[data-workstream-id="surface:views"] > .imp-tasks-ws-head > .imp-tasks-ws-toggle')?.getAttribute('aria-expanded') === 'true'`, 'filtered territory auto-expanded');
      await evalJs(`window.__t183.findSearch().clearFilter()`);
      await waitFor(`!window.__t183.getParams().q`, 'clearFilter unwound filter');
      assert.equal(await evalJs<string>(`window.__t183.getParams().horizon ?? ''`), '24h', 'Escape/clearFilter unwind keeps horizon');

      // 5b. EX2 S2 Flow lens via `Flow ->` CTA, 0 ms domino simulation toggle + Escape clear, RTL flip, reduced motion, and Task Compass.
      await evalJs(`document.querySelector('[data-part="promote-gate-banner"] [data-action="open-flow"]').click()`);
      await waitFor(`window.__t183.getParams().lens === 'flow' && Boolean(document.querySelector('[data-part="flow-summary"]'))`, 'Flow lens opened via CTA');
      const flowSnap = await evalJs<{
        summary: string;
        svgHidden: boolean;
        simBtnExists: boolean;
        docOv: number;
      }>(`(() => {
        const svgs = [...document.querySelectorAll('.imp-tasks-flow-rail-svg')];
        return {
          summary: document.querySelector('[data-part="flow-summary"]')?.textContent ?? '',
          svgHidden: svgs.every((s) => s.getAttribute('aria-hidden') === 'true'),
          simBtnExists: Boolean(document.querySelector('[data-part="gate-sim-toggle"]')),
          docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        };
      })()`);
      assert.ok(flowSnap.summary.includes('0 cut'), `Flow summary shows 0 cut edges: ${flowSnap.summary}`);
      assert.equal(flowSnap.svgHidden, true, 'Flow SVG connectors are aria-hidden="true"');
      assert.equal(flowSnap.docOv, 0, 'Flow desktop 0px horizontal overflow');
      if (flowSnap.simBtnExists) {
        const mutsBefore = mutations.length;
        await evalJs(`document.querySelector('[data-part="gate-sim-toggle"]').click()`);
        await waitFor(`Boolean(document.querySelector('[data-part="flow-sim-banner"]'))`, 'Flow simulation banner shown');
        assert.equal(mutations.length, mutsBefore, '0 Store mutations during domino simulation');
        await pressKey('Escape', 'Escape');
        await waitFor(`!document.querySelector('[data-part="flow-sim-banner"]')`, 'Escape cleared simulation');
        assert.equal(await evalJs<string>(`window.__t183.getParams().lens ?? ''`), 'flow', 'Escape kept lens=flow');
      }

      // 6. Mobile 443x862: cue-bearing row height <= 56px + >= 44x44px coarse ::after hit-slop, RTL flip, reduced motion, Focus in Explore clears task='' & opens Task Compass.
      await send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2.44, mobile: true });
      await send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
      await evalJs(`window.__t183.setParams({ lens: '', focus: '' })`);
      await waitFor(`Boolean(document.querySelector('[data-workstream-id="surface:views"] > .imp-tasks-ws-head'))`, 'mobile Map ready');
      await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
      const mobMapCheck = await evalJs<{ maxH: number; afterW: number; afterH: number; docOv: number }>(`(() => {
        const heads = [...document.querySelectorAll('.imp-tasks-ws-head')];
        const maxH = Math.max(0, ...heads.map((h) => h.getBoundingClientRect().height));
        const cue = document.querySelector('[data-workstream-id="surface:views"] [data-part="overlap-cue"]');
        const cs = cue ? getComputedStyle(cue, '::after') : null;
        return {
          maxH,
          afterW: cs ? parseFloat(cs.width || '0') : 0,
          afterH: cs ? parseFloat(cs.height || '0') : 0,
          docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        };
      })()`);
      assert.ok(mobMapCheck.maxH <= 58, `mobile cue-bearing ws-head height=${mobMapCheck.maxH} <= 56px (+2px rounding)`);
      assert.ok(mobMapCheck.afterW >= 44 && mobMapCheck.afterH >= 44, `coarse ::after hit-slop=${mobMapCheck.afterW}x${mobMapCheck.afterH}`);
      assert.equal(mobMapCheck.docOv, 0, 'mobile Map 0px overflow');

      // Mobile Flow RTL + reduced-motion + vertical touch scroll check.
      await evalJs(`window.__t183.setParams({ lens: 'flow' })`);
      await waitFor(`Boolean(document.querySelector('[data-part="flow-summary"]'))`, 'mobile Flow ready');
      await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'reduce' }] });
      await evalJs(`document.documentElement.dir = 'rtl';`);
      await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
      const rtlCheck = await evalJs<{ docOv: number; scOv: number; svgTransform: string; dur: string }>(`(() => {
        const sc = document.querySelector('#pane-tasks .imp-tasks-scroll');
        const svg = document.querySelector('.imp-tasks-flow-rail-svg');
        const row = document.querySelector('.imp-tasks-flow-row');
        return {
          docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          scOv: sc ? sc.scrollWidth - sc.clientWidth : 0,
          svgTransform: svg ? getComputedStyle(svg).transform : '',
          dur: row ? getComputedStyle(row).transitionDuration : '0s',
        };
      })()`);
      assert.equal(rtlCheck.docOv, 0, 'RTL Flow 0px doc overflow');
      assert.equal(rtlCheck.scOv, 0, 'RTL Flow 0px scroller overflow');
      assert.equal(rtlCheck.svgTransform, 'matrix(-1, 0, 0, 1, 0, 0)', 'RTL Flow SVG flips horizontally');
      assert.ok(rtlCheck.dur === '0s' || rtlCheck.dur === '0ms' || !rtlCheck.dur, `reduced-motion transition=${rtlCheck.dur}`);
      await evalJs(`document.documentElement.dir = 'ltr';`);
      await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'no-preference' }] });

      // Direct mobile Flow vertical touch-drag scrollTop advancement (expand Independent so scroller overflows 862px).
      await evalJs(`(() => {
        const t = document.querySelector('[data-part="flow-independent-toggle"]');
        if (t && t.getAttribute('aria-expanded') !== 'true') t.click();
      })()`);
      await waitFor(`(() => { const sc = document.querySelector('#pane-tasks .imp-tasks-scroll'); return Boolean(sc && sc.scrollHeight > sc.clientHeight + 80); })()`, 'mobile Flow overflows vertically');
      const flowTouchGeom = await evalJs<{ cx: number; cy: number }>(`(() => {
        const sc = document.querySelector('#pane-tasks .imp-tasks-scroll');
        sc.scrollTop = 0;
        const r = sc.getBoundingClientRect();
        return { cx: Math.round(r.left + r.width / 2), cy: Math.round(r.top + r.height / 2) };
      })()`);
      await send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: flowTouchGeom.cx, y: flowTouchGeom.cy + 140, id: 1 }] });
      for (let dy = 100; dy >= -140; dy -= 30) {
        await send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: flowTouchGeom.cx, y: flowTouchGeom.cy + dy, id: 1 }] });
        await new Promise((r) => setTimeout(r, 16));
      }
      await send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      await new Promise((r) => setTimeout(r, 120));
      const flowAfterTouch = await evalJs<number>(`document.querySelector('#pane-tasks .imp-tasks-scroll').scrollTop`);
      assert.ok(flowAfterTouch > 30, `mobile Flow vertical touch-drag advanced scrollTop=${flowAfterTouch}`);

      // 6b. EX2 S3 Asks lens: deep-link reload, feedback walk route + sized ?w=320 thumbs + broken-blob fallback, true #main channel, 24h receipts, density & RTL.
      await send('Page.navigate', { url: `${origin}/?tab=explore&lens=asks&horizon=24h` });
      await waitFor(`Boolean(document.querySelector('[data-part="asks-pulse"]') && document.querySelector('[data-part="asks-walk"]') && document.querySelector('[data-part="asks-receipts"]'))`, 'Asks deep-link ready');
      await waitFor(`Boolean(document.querySelector('[data-task-id="t-fb-walk-2"] [data-part="origin-thumb-fallback"]'))`, '404 blob replaced by calm fallback stub');
      await waitFor(`(() => { const img = document.querySelector('[data-task-id="t-fb-walk-1"] img.imp-tasks-origin-thumb'); return Boolean(img && img.complete && img.naturalWidth > 0); })()`, 'valid ?w=320 blob thumb loaded');
      const asksMobSnap = await evalJs<{
        cov: string;
        routeText: string;
        imgSrc: string;
        imgW: string;
        imgH: string;
        imgLazy: string;
        imgDecode: string;
        brokenImgs: number;
        nestedInteractives: number;
        threadChannel: string;
        receiptsText: string;
        maxHeadH: number;
        maxRowH: number;
        toggleAfterW: number;
        toggleAfterH: number;
        docOv: number;
        scOv: number;
      }>(`(() => {
        const sc = document.querySelector('#pane-tasks .imp-tasks-scroll');
        const img = document.querySelector('[data-task-id="t-fb-walk-1"] img.imp-tasks-origin-thumb');
        const allImgs = [...document.querySelectorAll('#pane-tasks img')];
        const brokenImgs = allImgs.filter((i) => !i.complete || i.naturalWidth === 0).length;
        const nestedInteractives = document.querySelectorAll('.imp-tasks-asks-toggle a, .imp-tasks-asks-toggle button, .imp-tasks-asks-row-main a, .imp-tasks-asks-row-main button, [role="button"] a').length;
        const heads = [...document.querySelectorAll('.imp-tasks-asks-head')];
        const rows = [...document.querySelectorAll('.imp-tasks-asks-row')];
        const toggle = document.querySelector('.imp-tasks-asks-toggle');
        const cs = toggle ? getComputedStyle(toggle, '::after') : null;
        return {
          cov: document.querySelector('[data-part="explore-coverage"]')?.textContent ?? '',
          routeText: document.querySelector('[data-part="asks-walk-route"]')?.textContent ?? '',
          imgSrc: img?.getAttribute('src') ?? '',
          imgW: img?.getAttribute('width') ?? '',
          imgH: img?.getAttribute('height') ?? '',
          imgLazy: img?.getAttribute('loading') ?? '',
          imgDecode: img?.getAttribute('decoding') ?? '',
          brokenImgs,
          nestedInteractives,
          threadChannel: document.querySelector('[data-part="asks-thread"] [data-part="asks-thread-channel"]')?.textContent ?? '',
          receiptsText: document.querySelector('[data-part="asks-receipts"]')?.textContent ?? '',
          maxHeadH: Math.max(0, ...heads.map((el) => el.getBoundingClientRect().height)),
          maxRowH: Math.max(0, ...rows.map((el) => el.getBoundingClientRect().height)),
          toggleAfterW: cs ? parseFloat(cs.width || '0') : 0,
          toggleAfterH: cs ? parseFloat(cs.height || '0') : 0,
          docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          scOv: sc ? sc.scrollWidth - sc.clientWidth : 0,
        };
      })()`);
      assert.match(asksMobSnap.cov, /^(\d+)\/\1$/, `Asks exact N/N coverage=${asksMobSnap.cov}`);
      assert.ok(asksMobSnap.routeText.includes('Views 1') && asksMobSnap.routeText.includes('Settings 1'), `walk route=${asksMobSnap.routeText}`);
      assert.equal(asksMobSnap.imgSrc, '/api/blobs/shot-ok?w=320');
      assert.equal(asksMobSnap.imgW, '40');
      assert.equal(asksMobSnap.imgH, '28');
      assert.equal(asksMobSnap.imgLazy, 'lazy');
      assert.equal(asksMobSnap.imgDecode, 'async');
      assert.equal(asksMobSnap.brokenImgs, 0, '0 broken <img> elements in DOM');
      assert.equal(asksMobSnap.nestedInteractives, 0, '0 nested <a>/<button> inside toggles or role=button');
      assert.equal(asksMobSnap.threadChannel, '#main', 'channel: null thread displays #main, not #imp::flywheel');
      assert.ok(asksMobSnap.receiptsText.includes('chg-888'), '24h receipts show submitted_change');
      assert.equal(asksMobSnap.receiptsText.includes('Old completed leaf'), false, '3d old done task excluded from 24h receipts');
      assert.ok(asksMobSnap.maxHeadH <= 58, `mobile asks-head height=${asksMobSnap.maxHeadH} <= 56px (+2px rounding)`);
      assert.ok(asksMobSnap.maxRowH <= 58, `mobile asks-row height=${asksMobSnap.maxRowH} <= 56px (+2px rounding)`);
      assert.ok(asksMobSnap.toggleAfterW >= 44 && asksMobSnap.toggleAfterH >= 44, `asks coarse ::after=${asksMobSnap.toggleAfterW}x${asksMobSnap.toggleAfterH}`);
      assert.equal(asksMobSnap.docOv, 0, 'mobile Asks 0px doc overflow');
      assert.equal(asksMobSnap.scOv, 0, 'mobile Asks 0px scroller overflow');

      // Symmetric Asks accordion collapse + re-expand (proves expandedWorkstreams / bodyKey wiring is live).
      await evalJs(`document.querySelector('[data-part="asks-walk"] .imp-tasks-asks-toggle').click()`);
      await waitFor(`document.querySelector('[data-part="asks-walk"] .imp-tasks-asks-toggle')?.getAttribute('aria-expanded') === 'false'`, 'Asks walk collapsed');
      await evalJs(`document.querySelector('[data-part="asks-walk"] .imp-tasks-asks-toggle').click()`);
      await waitFor(`document.querySelector('[data-part="asks-walk"] .imp-tasks-asks-toggle')?.getAttribute('aria-expanded') === 'true'`, 'Asks walk reopened');

      // Mobile Asks RTL 0px overflow check.
      await evalJs(`document.documentElement.dir = 'rtl';`);
      await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
      const asksRtlOv = await evalJs<number>(`document.documentElement.scrollWidth - document.documentElement.clientWidth`);
      assert.equal(asksRtlOv, 0, 'RTL Asks 0px overflow');
      await evalJs(`document.documentElement.dir = 'ltr';`);

      // Mobile Focus in Explore from task detail clears task='' and renders Task Compass.
      await evalJs(`window.__t183.setParams({ task: 'task-183' })`);
      await waitFor(`Boolean(document.querySelector('#pane-task-detail .imp-tasks-detail-title'))`, 'mobile detail opened');
      await evalJs(`[...document.querySelectorAll('#pane-task-detail imp-button')].find((b) => b.textContent.trim() === 'Focus in Explore').click()`);
      await waitFor(`!window.__t183.getParams().task && window.__t183.getParams().focus === 'task-183'`, 'mobile Focus in Explore cleared task');
      await waitFor(`Boolean(document.querySelector('[data-part="task-compass"][data-compass-task-id="task-183"]'))`, 'Task Compass rendered on mobile');
      const boardW = await evalJs<number>(`document.querySelector('#pane-tasks').getBoundingClientRect().width`);
      assert.ok(boardW > 0, `expected mobile board visible after Focus in Explore, got width=${boardW}`);

      // Desktop 1440x900 Asks row height <= 40px + 0px overflow check.
      await send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await evalJs(`window.__t183.setParams({ focus: '', lens: 'asks', horizon: '24h' })`);
      await waitFor(`Boolean(document.querySelector('[data-part="asks-walk"] .imp-tasks-asks-row'))`, 'desktop Asks ready');
      await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
      const asksDesk = await evalJs<{ maxHeadH: number; maxRowH: number; docOv: number }>(`(() => {
        const heads = [...document.querySelectorAll('.imp-tasks-asks-head')];
        const rows = [...document.querySelectorAll('.imp-tasks-asks-row')];
        return {
          maxHeadH: Math.max(0, ...heads.map((el) => el.getBoundingClientRect().height)),
          maxRowH: Math.max(0, ...rows.map((el) => el.getBoundingClientRect().height)),
          docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        };
      })()`);
      assert.ok(asksDesk.maxHeadH <= 40.5, `desktop asks-head height=${asksDesk.maxHeadH} <= 40px`);
      assert.ok(asksDesk.maxRowH <= 40.5, `desktop asks-row height=${asksDesk.maxRowH} <= 40px`);
      assert.equal(asksDesk.docOv, 0, 'desktop Asks 0px overflow');

      // Capture visual PNGs across 443/375/1440 (Map, Flow, Asks + 24h receipts, Compass in terminal-one-dark + default light/dark) when IMP_SHOTS_DIR is set.
      const shotsDir = process.env['IMP_SHOTS_DIR'];
      if (shotsDir) {
        mkdirSync(shotsDir, { recursive: true });
        const shot = async (name: string) => {
          await evalJs(`new Promise((r) => setTimeout(() => requestAnimationFrame(() => requestAnimationFrame(r)), 220))`);
          const { data } = await send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
          writeFileSync(resolve(shotsDir, `${name}.png`), Buffer.from(data, 'base64'));
        };
        // 1440x900 desktop captures (touch emulation disabled).
        await shot('asks_24h_1440_terminal_one_dark');
        await evalJs(`window.__t183.setParams({ focus: '', lens: 'flow', horizon: '24h' })`);
        await waitFor(`Boolean(document.querySelector('[data-part="flow-summary"]'))`, '1440 Flow shot ready');
        await shot('flow_1440_terminal_one_dark');
        await evalJs(`window.__t183.setParams({ focus: '', lens: '', horizon: '24h' })`);
        await waitFor(`Boolean(document.querySelector('[data-workstream-id="surface:views"]'))`, '1440 Map shot ready');
        await shot('map_1440_terminal_one_dark');
        await evalJs(`window.__t183.setParams({ focus: 'task-183', lens: 'asks' })`);
        await waitFor(`Boolean(document.querySelector('[data-part="task-compass"]'))`, '1440 Compass shot ready');
        await shot('compass_1440_terminal_one_dark');

        // 443x862 mobile captures.
        await send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2.44, mobile: true });
        await send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
        await shot('compass_443_terminal_one_dark');
        await evalJs(`window.__t183.setParams({ focus: '', lens: 'asks', horizon: '' })`);
        await waitFor(`Boolean(document.querySelector('[data-part="asks-walk"]'))`, '443 Asks Now shot ready');
        await shot('asks_443_terminal_one_dark');
        await evalJs(`window.__t183.setParams({ focus: '', lens: 'asks', horizon: '24h' })`);
        await waitFor(`Boolean(document.querySelector('[data-part="asks-receipts"]'))`, '443 Asks 24h shot ready');
        await shot('asks_24h_443_terminal_one_dark');
        await evalJs(`window.__t183.theme.setUserPrefs({ theme: 'default', colorScheme: 'light' })`);
        await shot('asks_24h_443_light');
        await evalJs(`window.__t183.theme.setUserPrefs({ theme: 'default', colorScheme: 'dark' })`);
        await shot('asks_24h_443_default_dark');
        await evalJs(`window.__t183.theme.setUserPrefs({ theme: 'terminal-one-dark', colorScheme: 'dark' })`);
        await evalJs(`window.__t183.setParams({ focus: '', lens: 'flow', horizon: '24h' })`);
        await waitFor(`Boolean(document.querySelector('[data-part="flow-summary"]'))`, 'Flow shot ready');
        await shot('flow_443_terminal_one_dark');
        await evalJs(`window.__t183.setParams({ focus: '', lens: '', horizon: '24h' })`);
        await waitFor(`Boolean(document.querySelector('[data-workstream-id="surface:views"]'))`, 'Map shot ready');
        await shot('map_443_terminal_one_dark');

        // 375x812 compact mobile captures.
        await send('Emulation.setDeviceMetricsOverride', { width: 375, height: 812, deviceScaleFactor: 2, mobile: true });
        await evalJs(`window.__t183.setParams({ focus: '', lens: 'asks', horizon: '24h' })`);
        await waitFor(`Boolean(document.querySelector('[data-part="asks-receipts"]'))`, '375 Asks shot ready');
        await shot('asks_24h_375_terminal_one_dark');
        await evalJs(`window.__t183.setParams({ focus: '', lens: 'flow', horizon: '24h' })`);
        await waitFor(`Boolean(document.querySelector('[data-part="flow-summary"]'))`, '375 Flow shot ready');
        await shot('flow_375_terminal_one_dark');
      }

      assert.deepEqual(errors, []);
    } finally {
      mockPromoteState = null;
      mockExtraTasks = [];
      await evalJs(`document.documentElement.dir = 'ltr'; window.__t183?.theme?.setUserPrefs({ theme: 'terminal-one-dark', colorScheme: 'dark' });`).catch(() => undefined);
      await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'no-preference' }] }).catch(() => undefined);
      await send('Emulation.setTouchEmulationEnabled', { enabled: false }).catch(() => undefined);
      await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false }).catch(() => undefined);
    }
  });

  it('EX2 S3b: prevents mobile Flow/Map/Asks cue clipping, preserves unclipped >=44px coarse hit targets, left-aligns desktop Map titles, and keeps desktop Flow rows <=40px', async () => {
    errors.length = 0;
    emptyNeedsYou = false;
    const nowTs = Date.now();
    const longIdA = 'task-fw-0123456789abcdef';
    const longIdB = 'task-fw-fedcba9876543210';
    mockPromoteState = null;
    mockExtraTasks = [
      // EC1: Long-title Flow gates (-> 1, -> 12, and active domino sim with 24-char ID + long co-blocker badge).
      {
        id: 'task-901',
        title: 'Verify compact settings section titles, acronyms, and deduplicated provider rows',
        status: 'in_review',
        priority: 1,
        areas: ['ui'],
        change: { pending_change: 'chg-901', conflict_files: [] },
        updated_at: nowTs - 15_000,
        attention: null,
      },
      {
        id: longIdB,
        title: 'Pre-paint blocking awaits and resource audit across shared service topology',
        status: 'in_progress',
        priority: 1,
        areas: ['ui'],
        updated_at: nowTs - 18_000,
        attention: null,
      },
      {
        id: longIdA,
        title: 'Add 5-viewport settings visual CDP gate and verify end-to-end closure',
        status: 'blocked',
        blocked_kind: 'dependency',
        priority: 1,
        areas: ['views'],
        depends_on: ['task-901', longIdB],
        updated_at: nowTs - 20_000,
        attention: null,
      },
      {
        id: 'task-902',
        title: 'Coordinate downstream schema migration and high-fanout verification wave',
        status: 'in_progress',
        priority: 1,
        areas: ['views'],
        updated_at: nowTs - 25_000,
        attention: null,
      },
      ...Array.from({ length: 12 }, (_, idx) => ({
        id: `task-9${10 + idx}`,
        title: `Downstream fanout slice ${idx + 1} with extended verification coverage`,
        status: 'blocked',
        blocked_kind: 'dependency',
        priority: 2,
        areas: ['views'],
        depends_on: idx === 0 ? ['task-902', longIdA] : ['task-902'],
        updated_at: nowTs - (30 + idx) * 1000,
        attention: null,
      })),
      {
        id: 'task-map-after',
        title: 'Expanded Map member waiting on long 24-char prerequisite ID',
        status: 'blocked',
        blocked_kind: 'dependency',
        priority: 1,
        areas: ['views'],
        depends_on: [longIdA],
        updated_at: nowTs - 22_000,
        attention: null,
      },
      // EC2: Asks active threads (#imp::flywheel + 20/22 + in review / approved, and long channel + needs_decision).
      {
        id: 't-ask-fw-1',
        title: 'Decoupled store HTTP transport review',
        status: 'in_review',
        priority: 1,
        areas: ['store'],
        channel: 'imp::flywheel',
        origin_thread_id: 'msg-th-flywheel-rev',
        origins: [{
          handle: 'node:msg-th-flywheel-rev', id: 'msg-th-flywheel-rev', exists: true, deleted: false,
          author: 'human:alice', channel: 'imp::flywheel', thread_id: 'msg-th-flywheel-rev',
          title: 'Implement and deploy decoupled service topology', created_at_ms: nowTs - 1_500_000, is_feedback: false,
        }],
        updated_at: nowTs - 10_000,
        attention: null,
      },
      {
        id: 't-ask-fw-2',
        title: 'Decoupled store follow-up cutover',
        status: 'todo',
        priority: 2,
        areas: ['store'],
        channel: 'imp::flywheel',
        origin_thread_id: 'msg-th-flywheel-rev',
        origins: [{
          handle: 'node:msg-th-flywheel-rev-2', id: 'msg-th-flywheel-rev-2', exists: true, deleted: false,
          author: 'human:alice', channel: 'imp::flywheel', thread_id: 'msg-th-flywheel-rev',
          text: 'Second slice', created_at_ms: nowTs - 1_400_000, is_feedback: false,
        }],
        updated_at: nowTs - 12_000,
        attention: null,
      },
      ...Array.from({ length: 20 }, (_, idx) => ({
        id: `t-ask-fw-done-${idx + 1}`,
        title: `Completed topology slice ${idx + 1}`,
        status: 'done',
        priority: 2,
        areas: ['store'],
        channel: 'imp::flywheel',
        completed_at_ms: nowTs - 5 * 86_400_000,
        updated_at: nowTs - 5 * 86_400_000,
        origin_thread_id: 'msg-th-flywheel-rev',
        origins: [{
          handle: `node:msg-th-flywheel-done-${idx + 1}`, id: `msg-th-flywheel-done-${idx + 1}`, exists: true, deleted: false,
          author: 'human:alice', channel: 'imp::flywheel', thread_id: 'msg-th-flywheel-rev',
          text: `Done slice ${idx + 1}`, created_at_ms: nowTs - 6 * 86_400_000, is_feedback: false,
        }],
        attention: null,
      })),
      {
        id: 't-ask-app-1',
        title: 'Cycle-time health audit slice A',
        status: 'approved',
        priority: 1,
        areas: ['flywheel'],
        channel: 'imp::flywheel',
        origin_thread_id: 'msg-th-flywheel-app',
        origins: [{
          handle: 'node:msg-th-flywheel-app', id: 'msg-th-flywheel-app', exists: true, deleted: false,
          author: 'human:alice', channel: 'imp::flywheel', thread_id: 'msg-th-flywheel-app',
          title: 'Re-check cycle-time health 24h metrics', created_at_ms: nowTs - 1_200_000, is_feedback: false,
        }],
        updated_at: nowTs - 14_000,
        attention: null,
      },
      {
        id: 't-ask-app-2',
        title: 'Cycle-time health audit slice B',
        status: 'approved',
        priority: 2,
        areas: ['flywheel'],
        channel: 'imp::flywheel',
        origin_thread_id: 'msg-th-flywheel-app',
        origins: [{
          handle: 'node:msg-th-flywheel-app-2', id: 'msg-th-flywheel-app-2', exists: true, deleted: false,
          author: 'human:alice', channel: 'imp::flywheel', thread_id: 'msg-th-flywheel-app',
          text: 'Slice B', created_at_ms: nowTs - 1_100_000, is_feedback: false,
        }],
        updated_at: nowTs - 16_000,
        attention: null,
      },
      {
        id: 't-ask-long-1',
        title: 'Review cross-surface policy defaults',
        status: 'needs_decision',
        priority: 1,
        areas: ['ui'],
        channel: 'team::very-long-channel-name',
        origin_thread_id: 'msg-th-long-ch',
        origins: [{
          handle: 'node:msg-th-long-ch', id: 'msg-th-long-ch', exists: true, deleted: false,
          author: 'human:alice', channel: 'team::very-long-channel-name', thread_id: 'msg-th-long-ch',
          title: 'Long channel decision thread title that should stay readable', created_at_ms: nowTs - 1_000_000, is_feedback: false,
        }],
        updated_at: nowTs - 17_000,
        attention: null,
      },
      {
        id: 't-ask-long-2',
        title: 'Review cross-surface policy follow-up',
        status: 'in_review',
        priority: 2,
        areas: ['ui'],
        channel: 'team::very-long-channel-name',
        origin_thread_id: 'msg-th-long-ch',
        origins: [{
          handle: 'node:msg-th-long-ch-2', id: 'msg-th-long-ch-2', exists: true, deleted: false,
          author: 'human:alice', channel: 'team::very-long-channel-name', thread_id: 'msg-th-long-ch',
          text: 'Follow-up', created_at_ms: nowTs - 950_000, is_feedback: false,
        }],
        updated_at: nowTs - 19_000,
        attention: null,
      },
      // Solo ask with long channel + needs decision badge.
      {
        id: 't-solo-long-ch',
        title: 'Solo ask with long channel and needs decision status badge',
        status: 'needs_decision',
        priority: 1,
        areas: ['ui'],
        channel: 'team::very-long-channel-name',
        origin_thread_id: 'msg-solo-long-ch',
        origins: [{
          handle: 'node:msg-solo-long-ch', id: 'msg-solo-long-ch', exists: true, deleted: false,
          author: 'human:alice', channel: 'team::very-long-channel-name', thread_id: 'msg-solo-long-ch',
          title: 'Solo long channel ask', created_at_ms: nowTs - 800_000, is_feedback: false,
        }],
        updated_at: nowTs - 21_000,
        attention: null,
      },
      // 24h wrapped receipt with change ref, resolution badge, and channel link.
      {
        id: 't-receipt-wrap',
        title: 'Ship compact responsive header receipt row',
        status: 'done',
        priority: 1,
        areas: ['workbench'],
        channel: 'imp::flywheel',
        resolution: 'already_shipped',
        change: { submitted_change: 'chg-987654321', conflict_files: [] },
        completed_at_ms: nowTs - 600_000,
        updated_at: nowTs - 600_000,
        origin_thread_id: 'msg-solo-receipt',
        origins: [{
          handle: 'node:msg-solo-receipt', id: 'msg-solo-receipt', exists: true, deleted: false,
          author: 'human:alice', channel: 'imp::flywheel', thread_id: 'msg-solo-receipt',
          title: 'Shipped receipt solo ask', created_at_ms: nowTs - 900_000, is_feedback: false,
        }],
        attention: null,
      },
    ];

    // Ancestor-clip-aware hit-box + overlap helper mirroring ui/tests/density_audit.ts:720-797,945-963.
    const HIT_HELPERS_JS = `
      const parseTranslate = (val, w, h) => {
        if (!val || val === 'none') return [0, 0];
        if (val.startsWith('matrix(')) {
          const n = val.slice(7, -1).split(',').map((s) => parseFloat(s.trim()));
          return [Number.isFinite(n[4]) ? n[4] : 0, Number.isFinite(n[5]) ? n[5] : 0];
        }
        const parts = val.trim().split(/\\s+/);
        const px = (tok, ref) => tok.endsWith('%') ? (parseFloat(tok) / 100) * ref : (parseFloat(tok) || 0);
        return [px(parts[0] || '0', w), px(parts[1] || '0', h)];
      };
      const pseudoRect = (el, r, cs, which) => {
        const ps = getComputedStyle(el, which);
        if (!ps || ps.content === 'none' || ps.content === 'normal') return null;
        if (ps.display === 'none' || ps.visibility === 'hidden' || ps.pointerEvents === 'none') return null;
        if (ps.position !== 'absolute' && ps.position !== 'fixed') return null;
        const pw = parseFloat(ps.width), ph = parseFloat(ps.height);
        if (!Number.isFinite(pw) || !Number.isFinite(ph) || pw <= 0 || ph <= 0) return null;
        let baseL = r.left + (parseFloat(cs.borderLeftWidth) || 0);
        let baseT = r.top + (parseFloat(cs.borderTopWidth) || 0);
        let baseR = r.right - (parseFloat(cs.borderRightWidth) || 0);
        let baseB = r.bottom - (parseFloat(cs.borderBottomWidth) || 0);
        const isCb = (s) => s.position !== 'static' || s.transform !== 'none' || s.filter !== 'none' || /\\b(layout|paint|strict|content)\\b/.test(s.contain);
        let cb = el;
        if (!isCb(cs)) {
          cb = el.parentElement;
          while (cb && cb !== document.documentElement && !isCb(getComputedStyle(cb))) cb = cb.parentElement;
          if (cb) {
            const cr = cb.getBoundingClientRect(), ccs = getComputedStyle(cb);
            baseL = cr.left + (parseFloat(ccs.borderLeftWidth) || 0);
            baseT = cr.top + (parseFloat(ccs.borderTopWidth) || 0);
            baseR = cr.right - (parseFloat(ccs.borderRightWidth) || 0);
            baseB = cr.bottom - (parseFloat(ccs.borderBottomWidth) || 0);
          }
        }
        const pl = parseFloat(ps.left), pr = parseFloat(ps.right);
        const pt = parseFloat(ps.top), pb = parseFloat(ps.bottom);
        const ml = parseFloat(ps.marginLeft) || 0, mt = parseFloat(ps.marginTop) || 0;
        const mr = parseFloat(ps.marginRight) || 0, mb = parseFloat(ps.marginBottom) || 0;
        const left0 = Number.isFinite(pl) ? baseL + pl + ml : (Number.isFinite(pr) ? baseR - pr - mr - pw : baseL);
        const top0 = Number.isFinite(pt) ? baseT + pt + mt : (Number.isFinite(pb) ? baseB - pb - mb - ph : baseT);
        const [tx1, ty1] = parseTranslate(ps.transform, pw, ph);
        const [tx2, ty2] = parseTranslate(ps.translate, pw, ph);
        let left = left0 + tx1 + tx2, top = top0 + ty1 + ty2, right = left + pw, bottom = top + ph;
        let stopX = false, stopY = false;
        for (let cur = cb; cur && cur !== document.documentElement && (!stopX || !stopY); cur = cur.parentElement) {
          const ocs = getComputedStyle(cur);
          if (/^(auto|scroll|overlay)$/.test(ocs.overflowX)) stopX = true;
          if (/^(auto|scroll|overlay)$/.test(ocs.overflowY)) stopY = true;
          const clipX = !stopX && /^(hidden|clip)$/.test(ocs.overflowX);
          const clipY = !stopY && /^(hidden|clip)$/.test(ocs.overflowY);
          if (clipX || clipY) {
            const cr = cur.getBoundingClientRect();
            if (clipX) { left = Math.max(left, cr.left); right = Math.min(right, cr.right); }
            if (clipY) { top = Math.max(top, cr.top); bottom = Math.min(bottom, cr.bottom); }
          }
        }
        if (right <= left || bottom <= top) return null;
        return { left, top, right, bottom };
      };
      const hitBoxOf = (el) => {
        const r = el.getBoundingClientRect(), cs = getComputedStyle(el);
        let left = r.left, top = r.top, right = r.right, bottom = r.bottom;
        for (const w of ['::before', '::after']) {
          const pr = pseudoRect(el, r, cs, w);
          if (!pr) continue;
          left = Math.min(left, pr.left); top = Math.min(top, pr.top);
          right = Math.max(right, pr.right); bottom = Math.max(bottom, pr.bottom);
        }
        return { left, top, right, bottom, width: Math.max(0, right - left), height: Math.max(0, bottom - top) };
      };
      const checkRowOverlaps = (rows) => {
        const overlaps = [];
        for (const row of rows) {
          const ctrls = [...row.querySelectorAll('button, a[href]')].filter((c) => {
            const r = c.getBoundingClientRect();
            return r.width > 0 && r.height > 0 && getComputedStyle(c).display !== 'none';
          });
          const boxes = ctrls.map((c) => ({ el: c, box: hitBoxOf(c) }));
          for (let i = 0; i < boxes.length; i++) {
            for (let j = i + 1; j < boxes.length; j++) {
              const a = boxes[i], b = boxes[j];
              if (a.el.contains(b.el) || b.el.contains(a.el)) continue;
              const ow = Math.min(a.box.right, b.box.right) - Math.max(a.box.left, b.box.left);
              const oh = Math.min(a.box.bottom, b.box.bottom) - Math.max(a.box.top, b.box.top);
              if (ow > 0.5 && oh > 0.5) {
                overlaps.push(a.el.className + ' vs ' + b.el.className + ' (' + ow.toFixed(1) + 'x' + oh.toFixed(1) + ')');
              }
            }
          }
        }
        return overlaps;
      };
    `;

    try {
      // --- EC4: Desktop 1440x900 Map alignment (LTR + RTL) & Flow <= 40px row height ---
      await send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await send('Page.navigate', { url: `${origin}/?tab=explore` });
      await waitFor(`Boolean(document.querySelector('[data-workstream-id="surface:ui"] > .imp-tasks-ws-head') && document.querySelector('[data-workstream-id="surface:views"] > .imp-tasks-ws-head'))`, 'S3b desktop Map ready');
      await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);

      const deskMapLtr = await evalJs<Array<{ id: string; jc: string; delta: number; toggleW: number; wrapW: number }>>(`(() => {
        return ['surface:ui', 'surface:views'].map((id) => {
          const toggle = document.querySelector('[data-workstream-id="' + id + '"] > .imp-tasks-ws-head > .imp-tasks-ws-toggle');
          const wrap = toggle.querySelector('.imp-tasks-ws-title-wrap');
          const tr = toggle.getBoundingClientRect();
          const wr = wrap.getBoundingClientRect();
          return { id, jc: getComputedStyle(toggle).justifyContent, delta: wr.left - tr.left, toggleW: tr.width, wrapW: wr.width };
        });
      })()`);
      for (const item of deskMapLtr) {
        assert.ok(item.jc === 'flex-start' || item.jc === 'flow-start', `${item.id} ws-toggle justify-content=${item.jc}`);
        assert.ok(Math.abs(item.delta) <= 1, `${item.id} LTR titleWrap.left - toggle.left=${item.delta}`);
        assert.ok(item.toggleW > item.wrapW + 80, `${item.id} toggle spans 1fr track (${item.toggleW} vs ${item.wrapW})`);
      }

      await evalJs(`document.documentElement.dir = 'rtl';`);
      await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
      const deskMapRtl = await evalJs<Array<{ id: string; delta: number }>>(`(() => {
        return ['surface:ui', 'surface:views'].map((id) => {
          const toggle = document.querySelector('[data-workstream-id="' + id + '"] > .imp-tasks-ws-head > .imp-tasks-ws-toggle');
          const wrap = toggle.querySelector('.imp-tasks-ws-title-wrap');
          const tr = toggle.getBoundingClientRect();
          const wr = wrap.getBoundingClientRect();
          return { id, delta: tr.right - wr.right };
        });
      })()`);
      for (const item of deskMapRtl) {
        assert.ok(Math.abs(item.delta) <= 1, `${item.id} RTL toggle.right - titleWrap.right=${item.delta}`);
      }
      await evalJs(`document.documentElement.dir = 'ltr';`);

      await evalJs(`window.__t183.setParams({ lens: 'flow' })`);
      await waitFor(`document.querySelectorAll('.imp-tasks-flow-row').length >= 3`, 'S3b desktop Flow ready');
      await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
      const deskFlowH = await evalJs<{ nonLastMax: number; allMax: number; count: number; indH: number }>(`(() => {
        const rows = [...document.querySelectorAll('.imp-tasks-flow-row')];
        const nonLast = rows.filter((r) => r.nextElementSibling?.classList.contains('imp-tasks-flow-row'));
        const indToggle = document.querySelector('[data-part="flow-independent-toggle"]');
        if (indToggle && indToggle.getAttribute('aria-expanded') !== 'true') indToggle.click();
        const indRows = [...document.querySelectorAll('.imp-tasks-flow-ind-row')];
        return {
          nonLastMax: Math.max(0, ...nonLast.map((r) => r.getBoundingClientRect().height)),
          allMax: Math.max(0, ...rows.map((r) => r.getBoundingClientRect().height)),
          count: nonLast.length,
          indH: indRows.length ? indRows[0].getBoundingClientRect().height : 32,
        };
      })()`);
      assert.ok(deskFlowH.count >= 2, `expected >= 2 non-last Flow rows, got ${deskFlowH.count}`);
      assert.ok(deskFlowH.nonLastMax <= 40.05, `desktop non-last Flow row height=${deskFlowH.nonLastMax} <= 40px`);
      assert.ok(deskFlowH.allMax <= 40.05, `desktop Flow max row height=${deskFlowH.allMax} <= 40px`);
      assert.ok(deskFlowH.indH >= 24 && deskFlowH.indH <= 40.5, `desktop Flow independent row height=${deskFlowH.indH} in [24, 40.5]`);

      // --- EC1, EC2, EC3, EC5: Mobile 375x812 & 443x862 (LTR + RTL) ---
      const auditMobileFlow = async (label: string, rtl: boolean) => {
        await evalJs(`document.documentElement.dir = ${JSON.stringify(rtl ? 'rtl' : 'ltr')};`);
        await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
        const res = await evalJs<{
          docOv: number;
          scOv: number;
          minRowH: number;
          squeezedPills: string[];
          clippedChildren: string[];
          badgeStyles: Array<{ text: string; display: string; textOverflow: string; overflowX: string }>;
          idClipped: string[];
          zeroTitles: string[];
          smallHits: string[];
          overlaps: string[];
          hiddenBadgeDisplay: string;
        }>(`(() => {
          ${HIT_HELPERS_JS}
          const sc = document.querySelector('#pane-tasks .imp-tasks-scroll');
          const rows = [...document.querySelectorAll('.imp-tasks-flow-row')];
          const squeezedPills = [];
          for (const b of document.querySelectorAll('.imp-tasks-flow-sim-toggle, .imp-tasks-sim-clear-btn')) {
            if (b.scrollWidth > b.clientWidth + 0.5) {
              squeezedPills.push((b.textContent || '').trim() + ':' + b.scrollWidth + '>' + b.clientWidth);
            }
          }
          const clippedChildren = [];
          const idClipped = [];
          const zeroTitles = [];
          const badgeStyles = [];
          for (const row of rows) {
            const rr = row.getBoundingClientRect();
            const tid = row.dataset.taskId || '';
            for (const ch of row.children) {
              const cr = ch.getBoundingClientRect();
              if (cr.left < rr.left - 0.5 || cr.right > rr.right + 0.5) {
                clippedChildren.push(tid + ':' + ch.className + ' [' + cr.left.toFixed(1) + ',' + cr.right.toFixed(1) + '] vs [' + rr.left.toFixed(1) + ',' + rr.right.toFixed(1) + ']');
              }
            }
            const main = row.querySelector('.imp-tasks-flow-row-main');
            const mr = main?.getBoundingClientRect();
            const idEl = row.querySelector('.imp-tasks-flow-row-id');
            const titleEl = row.querySelector('.imp-tasks-flow-row-title');
            if (mr && idEl) {
              const ir = idEl.getBoundingClientRect();
              if (ir.left < mr.left - 0.5 || ir.right > mr.right + 0.5) idClipped.push(tid);
            }
            if (titleEl && titleEl.getBoundingClientRect().width <= 1) zeroTitles.push(tid);
            const cues = row.querySelector('.imp-tasks-flow-row-cues');
            if (cues) {
              const qr = cues.getBoundingClientRect();
              for (const k of cues.children) {
                const kr = k.getBoundingClientRect();
                if (kr.left < qr.left - 0.5 || kr.right > qr.right + 0.5 || kr.left < rr.left - 0.5 || kr.right > rr.right + 0.5) {
                  clippedChildren.push(tid + ':cue:' + k.tagName + ':' + (k.textContent || '').trim() + ' [' + kr.left.toFixed(1) + ',' + kr.right.toFixed(1) + ']');
                }
                if (k.tagName === 'IMP-BADGE') {
                  const cs = getComputedStyle(k);
                  badgeStyles.push({ text: (k.textContent || '').trim(), display: cs.display, textOverflow: cs.textOverflow, overflowX: cs.overflowX });
                }
              }
            }
          }
          const smallHits = [];
          for (const el of document.querySelectorAll('.imp-tasks-flow-sim-toggle, .imp-tasks-flow-row-main')) {
            const hb = hitBoxOf(el);
            if (hb.width < 43.5 || hb.height < 43.5) {
              smallHits.push(el.className + ':' + (el.dataset.gateId || el.dataset.taskId || '') + '=' + hb.width.toFixed(1) + 'x' + hb.height.toFixed(1));
            }
          }
          // EC5: verify imp-badge[hidden] remains display: none.
          const firstBadge = document.querySelector('.imp-tasks-flow-row-cues > imp-badge');
          let hiddenBadgeDisplay = 'none';
          if (firstBadge) {
            firstBadge.hidden = true;
            hiddenBadgeDisplay = getComputedStyle(firstBadge).display;
            firstBadge.hidden = false;
          }
          return {
            docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            scOv: sc ? sc.scrollWidth - sc.clientWidth : 0,
            minRowH: rows.length ? Math.min(...rows.map((r) => r.getBoundingClientRect().height)) : 0,
            squeezedPills,
            clippedChildren,
            badgeStyles,
            idClipped,
            zeroTitles,
            smallHits,
            overlaps: checkRowOverlaps(rows),
            hiddenBadgeDisplay,
          };
        })()`);
        assert.equal(res.docOv, 0, `${label} Flow doc overflow=${res.docOv}`);
        assert.equal(res.scOv, 0, `${label} Flow scroller overflow=${res.scOv}`);
        assert.ok(res.minRowH >= 44, `${label} Flow min row height=${res.minRowH} >= 44px`);
        assert.deepEqual(res.squeezedPills, [], `${label} Flow squeezed pills`);
        assert.deepEqual(res.clippedChildren, [], `${label} Flow clipped children`);
        assert.deepEqual(res.idClipped, [], `${label} Flow long ID spilled past main`);
        assert.deepEqual(res.zeroTitles, [], `${label} Flow title squeezed to 0px`);
        assert.deepEqual(res.smallHits, [], `${label} Flow coarse hit boxes < 44px`);
        assert.deepEqual(res.overlaps, [], `${label} Flow hit_overlap`);
        assert.equal(res.hiddenBadgeDisplay, 'none', `${label} imp-badge[hidden] must stay display: none`);
        assert.ok(res.badgeStyles.length >= 1, `${label} expected >=1 Flow cue badge`);
        for (const b of res.badgeStyles) {
          assert.equal(b.display, 'block', `${label} badge "${b.text}" display=${b.display}`);
          assert.equal(b.textOverflow, 'ellipsis', `${label} badge "${b.text}" textOverflow=${b.textOverflow}`);
          assert.ok(b.overflowX === 'hidden' || b.overflowX === 'clip', `${label} badge "${b.text}" overflowX=${b.overflowX}`);
        }
      };

      const auditMobileAsks = async (label: string, rtl: boolean) => {
        await evalJs(`document.documentElement.dir = ${JSON.stringify(rtl ? 'rtl' : 'ltr')};`);
        await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
        const res = await evalJs<{
          docOv: number;
          scOv: number;
          maxHeadH: number;
          maxRowH: number;
          clipped: string[];
          truncatedStatusBadges: string[];
          wrappedStats: string[];
          narrowToggles: string[];
          smallHits: string[];
          overlaps: string[];
          hiddenBadgeDisplay: string;
        }>(`(() => {
          ${HIT_HELPERS_JS}
          const sc = document.querySelector('#pane-tasks .imp-tasks-scroll');
          const heads = [...document.querySelectorAll('.imp-tasks-asks-head')];
          const rows = [...document.querySelectorAll('.imp-tasks-asks-row')];
          const clipped = [];
          const truncatedStatusBadges = [];
          const wrappedStats = [];
          const narrowToggles = [];
          for (const head of heads) {
            const hr = head.getBoundingClientRect();
            const toggle = head.querySelector('.imp-tasks-asks-toggle');
            if (toggle && toggle.getBoundingClientRect().width < 99.5) {
              narrowToggles.push((toggle.textContent || '').trim().slice(0, 24) + ':' + toggle.getBoundingClientRect().width.toFixed(1));
            }
            const cues = head.querySelector('.imp-tasks-asks-cues');
            if (!cues) continue;
            const qr = cues.getBoundingClientRect();
            if (qr.left < hr.left - 0.5 || qr.right > hr.right + 0.5) {
              clipped.push('head-cues:' + qr.left.toFixed(1) + '..' + qr.right.toFixed(1) + ' vs ' + hr.left.toFixed(1) + '..' + hr.right.toFixed(1));
            }
            for (const ch of cues.children) {
              const cr = ch.getBoundingClientRect();
              if (cr.left < qr.left - 0.5 || cr.right > qr.right + 0.5 || cr.left < hr.left - 0.5 || cr.right > hr.right + 0.5) {
                clipped.push('head-child:' + ch.tagName + ':' + (ch.textContent || '').trim());
              }
              if (ch.classList.contains('imp-tasks-rollup-stats') && cr.height > 24) {
                wrappedStats.push((ch.textContent || '').trim() + ':' + cr.height.toFixed(1));
              }
              if (ch.tagName === 'IMP-BADGE') {
                const txt = (ch.textContent || '').trim();
                if ((txt === 'in review' || txt === 'approved') && ch.scrollWidth > ch.clientWidth + 0.5) {
                  truncatedStatusBadges.push(txt + ':' + ch.scrollWidth + '>' + ch.clientWidth);
                }
              }
            }
          }
          for (const row of rows) {
            const rr = row.getBoundingClientRect();
            const cues = row.querySelector('.imp-tasks-asks-row-cues');
            if (!cues) continue;
            const qr = cues.getBoundingClientRect();
            if (qr.left < rr.left - 0.5 || qr.right > rr.right + 0.5) {
              clipped.push('row-cues:' + (row.dataset.taskId || ''));
            }
            for (const ch of cues.children) {
              const cr = ch.getBoundingClientRect();
              if (cr.left < qr.left - 0.5 || cr.right > qr.right + 0.5 || cr.left < rr.left - 0.5 || cr.right > rr.right + 0.5) {
                clipped.push('row-child:' + (row.dataset.taskId || '') + ':' + ch.tagName + ':' + (ch.textContent || '').trim());
              }
            }
          }
          const smallHits = [];
          for (const el of document.querySelectorAll('.imp-tasks-asks-toggle, .imp-tasks-asks-cues > .imp-tasks-ext-link, .imp-tasks-asks-row-cues > .imp-tasks-ext-link, .imp-tasks-asks-row-cues > .imp-tasks-compass-jump-btn')) {
            const hb = hitBoxOf(el);
            if (hb.width < 43.5 || hb.height < 43.5) {
              smallHits.push(el.className + ':' + (el.textContent || '').trim().slice(0, 18) + '=' + hb.width.toFixed(1) + 'x' + hb.height.toFixed(1));
            }
          }
          const firstBadge = document.querySelector('.imp-tasks-asks-cues > imp-badge');
          let hiddenBadgeDisplay = 'none';
          if (firstBadge) {
            firstBadge.hidden = true;
            hiddenBadgeDisplay = getComputedStyle(firstBadge).display;
            firstBadge.hidden = false;
          }
          return {
            docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            scOv: sc ? sc.scrollWidth - sc.clientWidth : 0,
            maxHeadH: Math.max(0, ...heads.map((h) => h.getBoundingClientRect().height)),
            maxRowH: Math.max(0, ...rows.map((r) => r.getBoundingClientRect().height)),
            clipped,
            truncatedStatusBadges,
            wrappedStats,
            narrowToggles,
            smallHits,
            overlaps: [...checkRowOverlaps(heads), ...checkRowOverlaps(rows)],
            hiddenBadgeDisplay,
          };
        })()`);
        assert.equal(res.docOv, 0, `${label} Asks doc overflow=${res.docOv}`);
        assert.equal(res.scOv, 0, `${label} Asks scroller overflow=${res.scOv}`);
        assert.ok(res.maxHeadH <= 56.5, `${label} Asks max head height=${res.maxHeadH} <= 56px`);
        assert.ok(res.maxRowH <= 56.5, `${label} Asks max row height=${res.maxRowH} <= 56px`);
        assert.deepEqual(res.clipped, [], `${label} Asks clipped cues`);
        assert.deepEqual(res.truncatedStatusBadges, [], `${label} Asks truncated normal status badges`);
        assert.deepEqual(res.wrappedStats, [], `${label} Asks wrapped rollup-stats`);
        assert.deepEqual(res.narrowToggles, [], `${label} Asks toggle < 100px`);
        assert.deepEqual(res.smallHits, [], `${label} Asks coarse hit boxes < 44px`);
        assert.deepEqual(res.overlaps, [], `${label} Asks hit_overlap`);
        assert.equal(res.hiddenBadgeDisplay, 'none', `${label} Asks imp-badge[hidden] must stay display: none`);
      };

      const shotsDir = process.env['IMP_SHOTS_DIR'];
      const shot = async (name: string) => {
        if (!shotsDir) return;
        mkdirSync(shotsDir, { recursive: true });
        await evalJs(`new Promise((r) => setTimeout(() => requestAnimationFrame(() => requestAnimationFrame(r)), 200))`);
        const { data } = await send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
        writeFileSync(resolve(shotsDir, `${name}.png`), Buffer.from(data, 'base64'));
      };

      // Capture 1440x900 desktop Map, Flow & Asks shots and verify desktop Asks <= 40px.
      await shot('s3b_flow_1440_tod_dark');
      await evalJs(`window.__t183.setParams({ lens: 'asks', horizon: '24h' })`);
      await waitFor(`Boolean(document.querySelector('[data-part="asks-thread"]') && document.querySelector('[data-part="asks-receipts"]'))`, '1440 Asks ready');
      await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
      const deskAsksH = await evalJs<{ maxHeadH: number; maxRowH: number }>(`(() => ({
        maxHeadH: Math.max(0, ...[...document.querySelectorAll('.imp-tasks-asks-head')].map((h) => h.getBoundingClientRect().height)),
        maxRowH: Math.max(0, ...[...document.querySelectorAll('.imp-tasks-asks-row')].map((r) => r.getBoundingClientRect().height)),
      }))()`);
      assert.ok(deskAsksH.maxHeadH <= 40.5, `desktop S3b Asks head height=${deskAsksH.maxHeadH} <= 40px`);
      assert.ok(deskAsksH.maxRowH <= 40.5, `desktop S3b Asks row height=${deskAsksH.maxRowH} <= 40px`);
      await evalJs(`window.__t183.setParams({ lens: '', horizon: '' })`);
      await waitFor(`Boolean(document.querySelector('[data-workstream-id="surface:views"] > .imp-tasks-ws-head'))`, '1440 Map shot ready');
      await shot('s3b_map_1440_tod_dark');

      for (const vp of [
        { name: '375', width: 375, height: 812, dpr: 2 },
        { name: '443', width: 443, height: 862, dpr: 2.44 },
      ]) {
        await send('Emulation.setDeviceMetricsOverride', { width: vp.width, height: vp.height, deviceScaleFactor: vp.dpr, mobile: true });
        await send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });

        // Flow normal + active domino simulation (LTR + RTL).
        await evalJs(`window.__t183.setParams({ focus: '', lens: 'flow', horizon: '' })`);
        await waitFor(`Boolean(document.querySelector('[data-gate-id="task-901"]'))`, `${vp.name} Flow gate ready`);
        await auditMobileFlow(`${vp.name}-ltr`, false);
        await shot(`s3b_flow_${vp.name}_tod_dark`);
        await auditMobileFlow(`${vp.name}-rtl`, true);
        await evalJs(`document.documentElement.dir = 'ltr';`);

        // Activate domino simulation on task-901 (sim landed + -> 1 + partial dependent with long co-blocker badge).
        await evalJs(`document.querySelector('[data-gate-id="task-901"]').click()`);
        await waitFor(`Boolean(document.querySelector('[data-part="flow-sim-banner"]'))`, `${vp.name} Flow domino sim active`);
        await auditMobileFlow(`${vp.name}-sim-ltr`, false);
        if (vp.name === '443') {
          await shot('s3b_flow_443_domino_sim');
          await evalJs(`window.__t183.theme.setUserPrefs({ theme: 'default', colorScheme: 'light' })`);
          await shot('s3b_flow_443_default_light');
          await evalJs(`window.__t183.theme.setUserPrefs({ theme: 'default', colorScheme: 'dark' })`);
          await shot('s3b_flow_443_default_dark');
          await evalJs(`window.__t183.theme.setUserPrefs({ theme: 'terminal-one-dark', colorScheme: 'dark' })`);
        }
        await evalJs(`document.querySelector('.imp-tasks-sim-clear-btn').click()`);
        await waitFor(`!document.querySelector('[data-part="flow-sim-banner"]')`, `${vp.name} Flow domino sim cleared`);

        // Expanded Map row (after task-fw-0123456789abcdef + Compass).
        await evalJs(`window.__t183.setParams({ focus: '', lens: '', horizon: '' })`);
        await waitFor(`Boolean(document.querySelector('[data-workstream-id="surface:views"] > .imp-tasks-ws-head > .imp-tasks-ws-toggle'))`, `${vp.name} Map ready`);
        await evalJs(`(() => {
          const t = document.querySelector('[data-workstream-id="surface:views"] > .imp-tasks-ws-head > .imp-tasks-ws-toggle');
          if (t && t.getAttribute('aria-expanded') !== 'true') t.click();
        })()`);
        await waitFor(`Boolean(document.querySelector('.imp-tasks-map-row[data-task-id="task-map-after"]'))`, `${vp.name} expanded Map row ready`);
        await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
        const mapRowAudit = await evalJs<{ squeezed: boolean; clipped: string[]; smallHits: string[]; overlaps: string[] }>(`(() => {
          ${HIT_HELPERS_JS}
          const rows = [...document.querySelectorAll('[data-workstream-id="surface:views"] .imp-tasks-map-row')];
          const row = document.querySelector('.imp-tasks-map-row[data-task-id="task-map-after"]');
          const compass = row.querySelector('.imp-tasks-compass-jump-btn');
          const rr = row.getBoundingClientRect();
          const clipped = [];
          const cues = row.querySelector('.imp-tasks-map-row-cues');
          const qr = cues.getBoundingClientRect();
          for (const ch of cues.children) {
            const cr = ch.getBoundingClientRect();
            if (cr.left < qr.left - 0.5 || cr.right > qr.right + 0.5 || cr.left < rr.left - 0.5 || cr.right > rr.right + 0.5) {
              clipped.push(ch.tagName + ':' + (ch.textContent || '').trim());
            }
          }
          const smallHits = [];
          const hb = hitBoxOf(compass);
          if (hb.width < 43.5 || hb.height < 43.5) smallHits.push('compass=' + hb.width.toFixed(1) + 'x' + hb.height.toFixed(1));
          return {
            squeezed: compass.scrollWidth > compass.clientWidth + 0.5,
            clipped,
            smallHits,
            overlaps: checkRowOverlaps(rows),
          };
        })()`);
        assert.equal(mapRowAudit.squeezed, false, `${vp.name} Map Compass button must not be squeezed`);
        assert.deepEqual(mapRowAudit.clipped, [], `${vp.name} Map row cue children clipped`);
        assert.deepEqual(mapRowAudit.smallHits, [], `${vp.name} Map Compass hit target < 44px`);
        assert.deepEqual(mapRowAudit.overlaps, [], `${vp.name} Map row hit_overlap`);

        // Asks Now + 24h receipts (LTR + RTL).
        await evalJs(`window.__t183.setParams({ focus: '', lens: 'asks', horizon: '24h' })`);
        await waitFor(`Boolean(document.querySelector('[data-part="asks-thread"]') && document.querySelector('[data-part="asks-receipts"]'))`, `${vp.name} Asks ready`);
        // Expand Solo asks if collapsed so t-solo-long-ch is audited.
        await evalJs(`(() => {
          for (const t of document.querySelectorAll('[data-part="asks-solo"] > .imp-tasks-asks-head > .imp-tasks-asks-toggle')) {
            if (t.getAttribute('aria-expanded') !== 'true') t.click();
          }
        })()`);
        await waitFor(`Boolean(document.querySelector('.imp-tasks-asks-row[data-task-id="t-solo-long-ch"]'))`, `${vp.name} Solo ask row visible`);
        await auditMobileAsks(`${vp.name}-ltr`, false);
        await shot(`s3b_asks_${vp.name}_tod_dark`);
        if (vp.name === '443') {
          await evalJs(`window.__t183.theme.setUserPrefs({ theme: 'default', colorScheme: 'light' })`);
          await shot('s3b_asks_443_default_light');
          await evalJs(`window.__t183.theme.setUserPrefs({ theme: 'default', colorScheme: 'dark' })`);
          await shot('s3b_asks_443_default_dark');
          await evalJs(`window.__t183.theme.setUserPrefs({ theme: 'terminal-one-dark', colorScheme: 'dark' })`);
        }
        await auditMobileAsks(`${vp.name}-rtl`, true);
        await evalJs(`document.documentElement.dir = 'ltr';`);
      }

      assert.deepEqual(errors, []);
    } finally {
      mockPromoteState = null;
      mockExtraTasks = [];
      await evalJs(`document.documentElement.dir = 'ltr'; window.__t183?.theme?.setUserPrefs({ theme: 'terminal-one-dark', colorScheme: 'dark' });`).catch(() => undefined);
      await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'no-preference' }] }).catch(() => undefined);
      await send('Emulation.setTouchEmulationEnabled', { enabled: false }).catch(() => undefined);
      await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false }).catch(() => undefined);
    }
  });

  it('S4b: renders canonical WorkDrawer (Cancelled, 4 WorkHoldState states, single left-aligned blocked_reason, human_summary + collapsed Agent spec, inline DecisionCard & leaf strips) across 1440x900 & 443x862 dark/light', async () => {
    errors.length = 0;
    mutations.length = 0;
    const shotsDir = process.env['IMP_S4B_SHOTS_DIR']?.trim() || '';
    if (shotsDir) mkdirSync(shotsDir, { recursive: true });
    const saveShot = async (name: string): Promise<void> => {
      if (!shotsDir) return;
      const r = await send('Page.captureScreenshot', { format: 'png' }) as { data: string };
      writeFileSync(resolve(shotsDir, `${name}.png`), Buffer.from(r.data, 'base64'));
    };
    const ts = Date.now();
    const reasonPrefix = 'Canary promotion failed after 3 consecutive retries because schema migration rejected column drop on sessions_v2';
    const fullReason = `${reasonPrefix} while validating replica lag thresholds and foreign key constraints across staging shards.`;
    const base = {
      priority: 1, version: 3, owner: 'agent:worker1', channel: 'main',
      created_at: ts - 600_000, updated_at: ts - 60_000,
      tags: ['ui', 's4', 'store:raw-tag'], depends_on: [], prerequisites: [],
      origins: [], waiting_on: [], steps: [], acceptance: [],
      file_scopes: ['packages/tasks/ui/index.ts', 'packages/tasks/ui/tasks.css'],
    };
    const active: Array<Record<string, unknown>> = [
      {
        ...base, id: 't-s4b-dep', title: 'Wait on schema slice', status: 'blocked',
        block_category: 'waiting_on_dep',
        human_summary: 'Applies the read-path index once the upstream schema task finishes.',
        agent_spec: '[AGENTS.md: 2026-12-17.2] uuid=11111111-2222-3333-4444-555555555555 fence=packages/tasks/ui/**',
        blocked_reason: 'Waiting for t-s4b-active to land.',
        depends_on: ['t-s4b-active'],
        prerequisites: [{ id: 't-s4b-active', exists: true, title: 'Active schema slice', status: 'in_progress', state: 'open' }],
      },
      {
        ...base, id: 't-s4b-ext', title: 'Upgrade parser crate', status: 'blocked',
        block_category: 'held_external',
        external_hold: { target: 'upstream-pr-42', reason: 'Awaiting upstream v2.1 release tag before bumping dependency.', set_at_ms: ts - 300_000 },
        blocked_reason: 'Awaiting upstream v2.1 release tag before bumping dependency.',
        human_summary: 'Upgrades the markdown parser once upstream tags v2.1.',
        agent_spec: '[AGENTS.md: 2026-12-17.2] raw-scope=Cargo.toml',
      },
      {
        ...base, id: 't-s4b-fail', title: 'Promote session migration', status: 'blocked',
        block_category: 'failed_parked', circuit_open: true,
        blocked_reason: fullReason,
        parked_reason: fullReason,
        blocker: {
          category: 'failure', label: 'Failed', circuit_open: true,
          summary: `${fullReason.slice(0, 125)}\u2026`,
          detail: 'exit code 1\nERROR: constraint fk_session_user still active',
        },
        attention: { reason: 'stalled', ask: `${fullReason.slice(0, 150)}...`, stall_kind: 'circuit_open' },
        human_summary: 'Drops the legacy session column after verifying replica safety.',
        agent_spec: '[AGENTS.md: 2026-12-17.2] uuid=99999999-aaaa-bbbb-cccc-dddddddddddd',
      },
      {
        ...base, id: 't-s4b-dec', title: 'Pick retention window', status: 'blocked',
        block_category: 'awaiting_decision',
        decision: { id: 'dec-1', inbox_id: 'inb-s4b-1', question: 'Pick retention window', requested_by: 'agent:lead', options: ['14 days', '30 days'] },
        human_summary: 'Sets the default audit-log retention window for new workspaces.',
        agent_spec: '[AGENTS.md: 2026-12-17.2] internal-spec=retention-v2',
      },
      {
        ...base, id: 't-s4b-dec-fb', title: 'Pick fallback format', status: 'blocked',
        block_category: 'awaiting_decision',
        blocked_reason: 'Need confirmation on export encoding before shipping.',
        decision: { id: 'dec-fb', question: 'Which export encoding should we ship?', options: ['JSONL', 'CSV'] },
        human_summary: 'Chooses the default export encoding for task snapshots.',
      },
      {
        ...base, id: 't-s4b-active', title: 'Active schema slice', status: 'in_progress',
        human_summary: 'Adds the nullable column used by the read-path index.',
      },
      {
        ...base, id: 't-s4b-cancel', title: 'Superseded prototype', status: 'cancelled',
        human_summary: 'Cancelled after consolidating onto the shared WorkDrawer.',
      },
    ];
    largeFixture = {
      active, done: [], triage: [],
      workstreams: [{
        id: 'standalone', kind: 'standalone', title: 'Standalone',
        done_count: 0, total_count: active.length, leaf_counts: { in_progress: 1, blocked: 5 },
        active_agents: ['agent:worker1'], critical_blocker: null, areas: ['ui'],
        completed: false, task_ids: active.map((t) => String(t['id'])), updated_at: ts, priority: 1,
      }],
      mergeTrain: null, etag: 'W/"u:1:alice:s4b-1"', allow304: false, notModifiedCount: 0,
      holdDetailId: null, releaseDetail: null,
      stageCounts: { blocked: 5, in_progress: 1, in_review: 0, approved: 2, submitted: 3, todo: 4, done: 7, cancelled: 1 },
      holdCounts: { waiting_on_dep: 1, held_external: 1, awaiting_decision: 2, failed_parked: 1 },
      inboxGets: 0,
      inboxItems: [{
        id: 'inb-s4b-1', target_ref: 'node:t-s4b-dec', node_version: 5, decision_status: 'open',
        clarifications: [],
        decision_packet: {
          headline: 'Choose default audit-log retention',
          context: 'Longer retention increases storage slightly while aiding incident forensics.',
          evidence: [],
          options: [
            { id: 'opt-14', label: '14 days', summary: 'Lower disk.', tradeoff: 'Shorter history.', what_happens_next: 'Sets TTL to 14d.', door: 'two_way' },
            { id: 'opt-30', label: '30 days', summary: 'Full month.', tradeoff: 'Slightly more disk.', what_happens_next: 'Sets TTL to 30d.', door: 'two_way' },
          ],
          recommended_option_id: 'opt-30',
          recommendation_rationale: 'Matches monthly review cadence.',
        },
      }],
      detailOverrides: {
        't-s4b-fail': { readiness: { ready: false, reason: fullReason, block_category: 'failed_parked', unblocks_count: 0 } },
        't-s4b-ext': { readiness: { ready: false, reason: 'Awaiting upstream v2.1 release tag before bumping dependency.', block_category: 'held_external', unblocks_count: 0 } },
        't-s4b-dep': { readiness: { ready: false, reason: 'Waiting for t-s4b-active to land.', block_category: 'waiting_on_dep', unblocks_count: 0 } },
        't-s4b-dec': { readiness: { ready: false, reason: 'Awaiting decision', block_category: 'awaiting_decision', unblocks_count: 0 } },
        't-s4b-dec-fb': { readiness: { ready: false, reason: 'Need confirmation on export encoding before shipping.', block_category: 'awaiting_decision', unblocks_count: 0 } },
      },
    };
    const auditDrawerLayout = async (tag: string): Promise<void> => {
      const res = await evalJs<{ docOv: number; drawerOv: number; openDrawers: number; overlaps: string[] }>(`(() => {
        const pane = document.querySelector('#pane-task-detail');
        const body = pane?.querySelector('.imp-tasks-detail-body');
        const openDrawers = document.querySelectorAll('imp-drawer[open]').length;
        const overlaps = [];
        for (const row of pane.querySelectorAll('.imp-tasks-detail-blocker-head, .imp-tasks-options-row, .imp-tasks-detail-footer, .imp-tasks-chip-row')) {
          const kids = [...row.children].filter((el) => {
            const r = el.getBoundingClientRect();
            return r.width > 0 && r.height > 0 && getComputedStyle(el).position !== 'fixed';
          });
          for (let i = 0; i < kids.length; i++) {
            for (let j = i + 1; j < kids.length; j++) {
              const a = kids[i].getBoundingClientRect(), b = kids[j].getBoundingClientRect();
              const ox = Math.min(a.right, b.right) - Math.max(a.left, b.left);
              const oy = Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top);
              if (ox > 1.5 && oy > 1.5) overlaps.push((kids[i].textContent || '').trim().slice(0, 24) + ' <> ' + (kids[j].textContent || '').trim().slice(0, 24));
            }
          }
        }
        return {
          docOv: Math.round(document.documentElement.scrollWidth - window.innerWidth),
          drawerOv: body ? Math.round(body.scrollWidth - body.clientWidth) : 0,
          openDrawers,
          overlaps,
        };
      })()`);
      assert.ok(res.docOv <= 1, `${tag}: docOv=${res.docOv}`);
      assert.ok(res.drawerOv <= 1, `${tag}: drawerOv=${res.drawerOv}`);
      assert.ok(res.openDrawers <= 1, `${tag}: expected <=1 open drawer, got ${res.openDrawers}`);
      assert.deepEqual(res.overlaps, [], `${tag}: overlapping pills/buttons`);
    };

    try {
      await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await send('Page.navigate', { url: `${origin}/?tab=pipeline&task=t-s4b-dep` });
      await waitFor(`Boolean(document.querySelector('#pane-task-detail [data-hold-state="waiting_on_dep"]'))`, 'waiting_on_dep rendered');
      assert.equal(largeFixture.inboxGets, 0, '0 /api/inbox GETs on non-decision task');

      const combos = [
        { w: 1440, h: 900, mobile: false, theme: 'terminal-one-dark', scheme: 'dark', tag: '1440-dark' },
        { w: 1440, h: 900, mobile: false, theme: 'default', scheme: 'light', tag: '1440-light' },
        { w: 443, h: 862, mobile: true, theme: 'terminal-one-dark', scheme: 'dark', tag: '443-dark' },
        { w: 443, h: 862, mobile: true, theme: 'default', scheme: 'light', tag: '443-light' },
      ] as const;

      for (const c of combos) {
        await send('Emulation.setDeviceMetricsOverride', { width: c.w, height: c.h, deviceScaleFactor: 1, mobile: c.mobile });
        await send('Emulation.setTouchEmulationEnabled', { enabled: c.mobile });
        await evalJs(`window.__t183.theme.setUserPrefs({ theme: '${c.theme}', colorScheme: '${c.scheme}' }); window.dispatchEvent(new Event('resize'));`);
        await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);

        // 1. waiting_on_dep: calm neutral, human_summary first, Agent spec collapsed by default.
        await evalJs(`window.__t183.setParams({ task: 't-s4b-dep' })`);
        await waitFor(`Boolean(document.querySelector('#pane-task-detail [data-hold-state="waiting_on_dep"]'))`, `${c.tag} dep`);
        const dep = await evalJs<{ tone: string; dangerCount: number; sumVisible: boolean; specOpen: boolean; specText: string; firstPart: string }>(`(() => {
          const p = document.querySelector('#pane-task-detail');
          const blk = p.querySelector('.imp-tasks-detail-blocker[data-hold-state="waiting_on_dep"]');
          const sum = p.querySelector('[data-part="human-summary"]');
          const spec = p.querySelector('details[data-part="agent-spec"]');
          return {
            tone: blk.getAttribute('data-tone') || '',
            dangerCount: blk.querySelectorAll('imp-badge[tone="danger"]').length,
            sumVisible: Boolean(sum && sum.getBoundingClientRect().height > 0 && sum.textContent.includes('read-path index')),
            specOpen: Boolean(spec?.open),
            specText: spec?.textContent || '',
            firstPart: p.querySelector('.imp-tasks-detail-body')?.firstElementChild?.getAttribute('data-part') || '',
          };
        })()`);
        assert.equal(dep.tone, 'neutral', `${c.tag} waiting_on_dep is calm neutral`);
        assert.equal(dep.dangerCount, 0, `${c.tag} waiting_on_dep has zero danger badges`);
        assert.equal(dep.firstPart, 'work-summary', `${c.tag} human_summary rendered first`);
        assert.equal(dep.sumVisible, true, `${c.tag} human_summary visible`);
        assert.equal(dep.specOpen, false, `${c.tag} Agent spec collapsed by default`);
        assert.match(dep.specText, /AGENTS\.md.*packages\/tasks\/ui\/index\.ts.*store:raw-tag/s);
        await auditDrawerLayout(`${c.tag}-dep`);

        // 2. held_external: neutral (distinct from failed_parked), target + reason once, Clear hold.
        await evalJs(`window.__t183.setParams({ task: 't-s4b-ext' })`);
        await waitFor(`Boolean(document.querySelector('#pane-task-detail [data-hold-state="held_external"]'))`, `${c.tag} ext`);
        const ext = await evalJs<{ tone: string; target: string; reasonCount: number; hasClear: boolean; hasRetry: boolean; dangerCount: number; hasHoldBtn: boolean }>(`(() => {
          const p = document.querySelector('#pane-task-detail');
          const blk = p.querySelector('.imp-tasks-detail-blocker[data-hold-state="held_external"]');
          const bodyTxt = p.querySelector('.imp-tasks-detail-body')?.textContent || '';
          return {
            tone: blk.getAttribute('data-tone') || '',
            target: p.querySelector('[data-part="external-hold-target"]')?.textContent || '',
            reasonCount: bodyTxt.split('Awaiting upstream v2.1 release tag').length - 1,
            hasClear: Boolean(p.querySelector('[data-action="clear-external-hold"]')),
            hasRetry: Boolean(p.querySelector('[data-action="retry-failed-task"]')),
            dangerCount: blk.querySelectorAll('imp-badge[tone="danger"]').length,
            hasHoldBtn: Boolean(p.querySelector('[data-action="hold-externally"]')),
          };
        })()`);
        assert.equal(ext.tone, 'neutral', `${c.tag} held_external neutral`);
        assert.equal(ext.dangerCount, 0, `${c.tag} held_external zero danger badges`);
        assert.equal(ext.target, 'upstream-pr-42');
        assert.equal(ext.reasonCount, 1, `${c.tag} held_external reason shown once`);
        assert.equal(ext.hasClear, true);
        assert.equal(ext.hasRetry, false);
        assert.equal(ext.hasHoldBtn, false, 'already-held task hides duplicate Hold externally button');
        await auditDrawerLayout(`${c.tag}-ext`);
        await saveShot(`s4b_held_external_${c.tag}`);

        // 3. failed_parked: danger, Retry failed task, blocked_reason strictly ONCE & left-aligned, expandable detail.
        await evalJs(`window.__t183.setParams({ task: 't-s4b-fail' })`);
        await waitFor(`Boolean(document.querySelector('#pane-task-detail [data-hold-state="failed_parked"]'))`, `${c.tag} fail`);
        const fail = await evalJs<{ tone: string; occurrences: number; align: string; retryLabel: string; hasDetail: boolean; circuitOpen: boolean }>(`(() => {
          const p = document.querySelector('#pane-task-detail');
          const blk = p.querySelector('.imp-tasks-detail-blocker[data-hold-state="failed_parked"]');
          const rs = p.querySelector('[data-part="hold-reason"]');
          const bodyTxt = p.querySelector('.imp-tasks-detail-body')?.textContent || '';
          return {
            tone: blk.getAttribute('data-tone') || '',
            occurrences: bodyTxt.split(${JSON.stringify(reasonPrefix)}).length - 1,
            align: rs ? getComputedStyle(rs).textAlign : '',
            retryLabel: (p.querySelector('[data-action="retry-failed-task"]')?.textContent || '').trim(),
            hasDetail: (p.querySelector('.imp-tasks-blocker-pre')?.textContent || '').includes('fk_session_user'),
            circuitOpen: (blk.textContent || '').includes('Circuit open'),
          };
        })()`);
        assert.equal(fail.tone, 'danger', `${c.tag} failed_parked danger`);
        assert.equal(fail.occurrences, 1, `${c.tag} blocked_reason rendered strictly once (no 3x repeat)`);
        assert.ok(fail.align === 'start' || fail.align === 'left', `${c.tag} blocked_reason left-aligned, got ${fail.align}`);
        assert.equal(fail.retryLabel, 'Retry failed task');
        assert.equal(fail.hasDetail, true);
        assert.equal(fail.circuitOpen, true);
        await auditDrawerLayout(`${c.tag}-fail`);
        await saveShot(`s4b_failed_parked_${c.tag}`);

        // 4. awaiting_decision: shared <imp-decision-card> inline with canonical verbs.
        await evalJs(`window.__t183.setParams({ task: 't-s4b-dec' })`);
        await waitFor(`Boolean(document.querySelector('#pane-task-detail imp-decision-card[data-part="work-decision-card"] [data-action="choose-option"][data-option-id="opt-30"]'))`, `${c.tag} dec`);
        const dec = await evalJs<{ hasAsk: boolean; hasOther: boolean; hasSnooze: boolean; recCount: number; chooseLabels: string[] }>(`(() => {
          const card = document.querySelector('#pane-task-detail imp-decision-card[data-part="work-decision-card"]');
          return {
            hasAsk: Boolean(card.querySelector('[data-action="ask-question"]')),
            hasOther: Boolean(card.querySelector('[data-action="other-direction"]')),
            hasSnooze: Boolean(card.querySelector('[data-action="snooze"]')),
            recCount: card.querySelectorAll('[data-part="decision-recommended-badge"]').length,
            chooseLabels: [...card.querySelectorAll('[data-action="choose-option"]')].map((b) => (b.textContent || '').trim()),
          };
        })()`);
        assert.deepEqual(dec.chooseLabels, ['Choose 14 days', 'Choose 30 days']);
        assert.equal(dec.hasAsk, true);
        assert.equal(dec.hasOther, true);
        assert.equal(dec.hasSnooze, true);
        assert.equal(dec.recCount, 1);
        await auditDrawerLayout(`${c.tag}-dec`);
        await saveShot(`s4b_awaiting_decision_${c.tag}`);

        // 5. Cancelled: distinct terminal badge (never Todo), hides Hold externally & Cancel.
        await evalJs(`window.__t183.setParams({ task: 't-s4b-cancel' })`);
        await waitFor(`Boolean(document.querySelector('#pane-task-detail imp-badge[data-status="cancelled"]'))`, `${c.tag} cancel`);
        const can = await evalJs<{ label: string; hasHold: boolean; hasCancel: boolean }>(`(() => {
          const p = document.querySelector('#pane-task-detail');
          return {
            label: (p.querySelector('imp-badge[data-status="cancelled"]')?.textContent || '').trim(),
            hasHold: Boolean(p.querySelector('[data-action="hold-externally"]')),
            hasCancel: Boolean(p.querySelector('[data-action="cancel-task"]')),
          };
        })()`);
        assert.equal(can.label, 'Cancelled');
        assert.equal(can.hasHold, false);
        assert.equal(can.hasCancel, false);
        await auditDrawerLayout(`${c.tag}-cancel`);
      }

      // 6. Pre-canonical awaiting_decision fallback renders <imp-decision-card> without recommending options[0].
      await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await evalJs(`window.__t183.setParams({ task: 't-s4b-dec-fb' })`);
      await waitFor(`Boolean(document.querySelector('#pane-task-detail imp-decision-card[data-part="work-decision-card"] [data-action="choose-option"]'))`, 'fallback dec');
      assert.equal(await evalJs<number>(`document.querySelectorAll('#pane-task-detail [data-part="decision-recommended-badge"]').length`), 0, 'never silently recommends options[0]');

      // 7. Agent spec open state survives refresh/re-render; Hold externally & Clear hold & Choose mutations hit exact endpoints.
      await evalJs(`window.__t183.setParams({ task: 't-s4b-dep' })`);
      await waitFor(`Boolean(document.querySelector('#pane-task-detail details[data-part="agent-spec"]'))`, 'dep spec');
      await evalJs(`document.querySelector('#pane-task-detail details[data-part="agent-spec"]').open = true;`);
      await evalJs(`document.querySelector('#pane-task-detail [data-action="hold-externally"]').dispatchEvent(new CustomEvent('imp-action', { bubbles: true }));`);
      await waitFor(`Boolean(document.querySelector('#pane-task-detail [data-part="external-hold-form"]'))`, 'hold form open');
      assert.equal(await evalJs<boolean>(`document.querySelector('#pane-task-detail details[data-part="agent-spec"]').open`), true, 'Agent spec stays open across re-render');
      await evalJs(`(() => {
        const t = document.querySelector('#pane-task-detail [data-part="hold-target"]');
        const r = document.querySelector('#pane-task-detail [data-part="hold-reason"]');
        t.value = 'vendor-ticket-99'; t.dispatchEvent(new Event('input', { bubbles: true }));
        r.value = 'Waiting on vendor cert rotation'; r.dispatchEvent(new Event('input', { bubbles: true }));
        document.querySelector('#pane-task-detail [data-action="save-external-hold"]').dispatchEvent(new CustomEvent('imp-action', { bubbles: true }));
      })()`);
      for (let i = 0; i < 40 && !mutations.some((m) => m.path === '/api/tasks/t-s4b-dep'); i++) await new Promise((r) => setTimeout(r, 25));
      assert.deepEqual(mutations.find((m) => m.path === '/api/tasks/t-s4b-dep')?.body['external_hold'], {
        target: 'vendor-ticket-99', reason: 'Waiting on vendor cert rotation',
      });

      await evalJs(`window.__t183.setParams({ task: 't-s4b-ext' })`);
      await waitFor(`Boolean(document.querySelector('#pane-task-detail [data-action="clear-external-hold"]'))`, 'clear hold btn');
      await evalJs(`document.querySelector('#pane-task-detail [data-action="clear-external-hold"]').dispatchEvent(new CustomEvent('imp-action', { bubbles: true }));`);
      for (let i = 0; i < 40 && !mutations.some((m) => m.path === '/api/tasks/t-s4b-ext'); i++) await new Promise((r) => setTimeout(r, 25));
      const clr = mutations.find((m) => m.path === '/api/tasks/t-s4b-ext');
      assert.equal(clr?.body['external_hold'], null);
      assert.equal(clr?.body['clear_external_hold'], true);

      await evalJs(`window.__t183.setParams({ task: 't-s4b-dec' })`);
      await waitFor(`Boolean(document.querySelector('#pane-task-detail [data-action="choose-option"][data-option-id="opt-30"]'))`, 'choose btn');
      await evalJs(`document.querySelector('#pane-task-detail [data-action="choose-option"][data-option-id="opt-30"]').click();`);
      for (let i = 0; i < 40 && !mutations.some((m) => m.path === '/api/inbox/inb-s4b-1/respond'); i++) await new Promise((r) => setTimeout(r, 25));
      const respBody = mutations.find((m) => m.path === '/api/inbox/inb-s4b-1/respond')?.body ?? {};
      const { client_op_id: respOpId, ...respRest } = respBody;
      assert.equal(typeof respOpId, 'string');
      assert.deepEqual(respRest, {
        action: 'decide', option_id: 'opt-30', expected_version: 5,
      });

      // 8. Explore & Pipeline render the exact same canonical S4a leaf-count summary strip.
      const wantLeaf = '2 approved \u00b7 3 submitted \u00b7 7 done \u00b7 1 cancelled \u00b7 1 held externally \u00b7 1 failed \u00b7 1 on deps \u00b7 2 awaiting decision';
      await evalJs(`window.__t183.setParams({ tab: 'explore', task: '' })`);
      await waitFor(`Boolean(document.querySelector('[data-part="explore-leaf-counts"]'))`, 'explore leaf strip');
      assert.equal(await evalJs<string>(`document.querySelector('[data-part="explore-leaf-counts"]').textContent`), wantLeaf);
      await evalJs(`window.__t183.setParams({ tab: 'pipeline', task: '' })`);
      await waitFor(`Boolean(document.querySelector('[data-part="pipeline-leaf-counts"]:not([hidden])'))`, 'pipeline leaf strip');
      assert.equal(await evalJs<string>(`document.querySelector('[data-part="pipeline-leaf-counts"]').textContent`), wantLeaf);

      assert.deepEqual(errors, []);
    } finally {
      largeFixture = null;
      await evalJs(`window.__t183?.theme?.setUserPrefs({ theme: 'terminal-one-dark', colorScheme: 'dark' });`).catch(() => undefined);
      await send('Emulation.setTouchEmulationEnabled', { enabled: false }).catch(() => undefined);
      await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false }).catch(() => undefined);
    }
  });
});
