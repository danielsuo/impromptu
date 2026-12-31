// Headless Chrome CDP test for the Tasks-owned Pipeline tab (`/?view=tasks&tab=pipeline`).
import assert from 'node:assert/strict';
import { type ChildProcess, execFileSync, spawn } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { dirname, extname, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { auditForcedColorsPaddingBox, auditLayoutDensity } from '../../../../clients/web/tests/density_audit.ts';
import {
  auditDisclosureRoundtrip,
  auditOverlayRoundtrip,
  formatRoundtripReport,
} from '../../../../clients/web/tests/interaction_roundtrip.ts';
import { stopChromeAndCleanProfile } from '../../../../clients/web/tests/craft_tier_a.ts';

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
<link rel="stylesheet" href="/theme/themes/terminal-one-dark.css" />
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
<link rel="stylesheet" href="/components/plot.css" />
<link rel="stylesheet" href="/components/section.css" />
<link rel="stylesheet" href="/components/select.css" />
<link rel="stylesheet" href="/components/sheet.css" />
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
import { createKeyEngine } from '/core/key.js';
import * as reactive from '/core/reactive.js';
import { createWidgetRegistry } from '/core/widgets.js';
import * as theme from '/theme/theme.js';
import { registerPageSearchHost, findPageSearch } from '/components/omnibox_helpers.js';
import * as tasksPlugin from '/tasks/index.js';
import * as tasksOffline from '/tasks/tasks_offline.js';

theme.setTheme({ theme: 'terminal-one-dark', scheme: 'dark' });
let cls = 0;
new PerformanceObserver((list) => {
  for (const e of list.getEntries()) {
    if (!e.hadRecentInput) cls += e.value;
  }
}).observe({ type: 'layout-shift', buffered: true });

const ac = new AbortController();
const subs = new Set();
const deltaSubs = new Set();
const navs = [];
const localStore = new Map();
const qs = new URLSearchParams(location.search);
let params = { view: 'tasks', ...Object.fromEntries(qs.entries()) };
let viewer = 'alice';
let cacheScope = { instanceId: 'inst-1', principalHash: 'ph-alice', storeId: 'default' };
const sync = reactive.signal({ phase: 'live', lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0, uiUpdateAvailable: null, storeId: 'default' });
const outboxSig = reactive.signal([]);
const spacesSig = reactive.signal([]);
const outboxState = {
  sync,
  outbox: outboxSig,
  enqueue(input) {
    const nowTs = Date.now();
    const op = {
      clientOpId: input.clientOpId ?? ('op-' + nowTs + '-' + Math.random().toString(36).slice(2, 6)),
      storeId: input.storeId ?? sync.peek().storeId ?? 'default',
      door: input.door ?? 'two-way',
      dependsOn: input.dependsOn ?? [],
      preconditions: input.preconditions ?? [],
      kind: 'commit',
      ops: input.ops ?? [],
      baseSnapshot: {},
      action: input.action,
      status: 'queued',
      attempts: 0,
      createdAt: nowTs,
      createdAtMs: nowTs,
      updatedAtMs: nowTs,
    };
    outboxSig.value = [...outboxSig.peek(), op];
    sync.value = { ...sync.peek(), pendingCount: outboxSig.peek().length };
    return Promise.resolve(op);
  },
  setEntries(entries) {
    outboxSig.value = entries;
    sync.value = { ...sync.peek(), pendingCount: entries.filter((e) => e.status !== 'acked').length };
  },
  ackAll() {
    outboxSig.value = [];
    sync.value = { ...sync.peek(), pendingCount: 0 };
  },
};
const client = { fetch: (input, init) => fetch(input, init) };
const l1 = new Map();
const offlineCache = {
  get partition() { return { ...cacheScope, dbName: 'imp-' + cacheScope.instanceId + '-' + cacheScope.principalHash + '-' + cacheScope.storeId }; },
  peekPage(key) {
    const pk = cacheScope.instanceId + ':' + cacheScope.principalHash + ':' + cacheScope.storeId + ':' + key;
    return l1.get(pk) ?? null;
  },
  async getPage(key) { return this.peekPage(key); },
  async putPage(entry) {
    const pk = cacheScope.instanceId + ':' + cacheScope.principalHash + ':' + cacheScope.storeId + ':' + entry.key;
    l1.set(pk, { payload: entry.payload, stale: false, asOfSeq: entry.asOfSeq, schemaVersion: entry.schemaVersion, storeUid: entry.storeUid });
    return true;
  },
  async handleAuthRequired() { l1.clear(); },
};

const mkCtx = (paneId, sig) => ({
  paneId,
  params: { get value() { return params; }, peek: () => params, subscribe: (fn) => { subs.add(fn); return () => subs.delete(fn); } },
  state: {
    sync,
    spaces: spacesSig,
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
registerPageSearchHost(shellEl, () => {}, ac.signal);

shellEl.addEventListener('imp-workbench-view-actions', (ev) => {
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
    b.addEventListener('click', () => act.onActivate(b));
    tbActions.appendChild(b);
    act.onTriggerChange?.(b);
  }
});

let detailHandle = null;
const navigate = (next, opts) => {
  navs.push({ next: { ...next }, replace: Boolean(opts?.replace) });
  if (next.view && next.view !== 'tasks') {
    params = { ...params, ...next };
    for (const fn of [...subs]) fn(params);
    return;
  }
  const merged = { ...params, ...next };
  for (const [k, v] of Object.entries(merged)) {
    if (v === '' || (k === 'status' && v === 'all')) delete merged[k];
  }
  params = merged;
  const sp = new URLSearchParams(params);
  history.replaceState(null, '', '/?' + sp.toString());
  syncDetail();
  for (const fn of [...subs]) fn(params);
};
function syncDetail() {
  const hasTask = Boolean(params.task);
  splitEl.dataset.hasTask = String(hasTask);
  detailSlot.hidden = !hasTask;
  if (hasTask && !detailHandle) {
    detailHandle = tasksPlugin.mountTasksDetail(detailSlot, mkCtx('pane:task-detail', ac.signal), {
      client,
      offlineCache,
      state: outboxState,
      getViewerUserName: () => viewer,
      getCacheScope: () => cacheScope,
      navigate,
    });
  } else if (!hasTask && detailHandle) {
    detailHandle.dispose();
    detailHandle = null;
    detailSlot.replaceChildren();
  }
}

const hostCmds = new Map();
const keyEngine = createKeyEngine({
  preset: 'minimal',
  target: document,
  signal: ac.signal,
  getDoor: (id) => hostCmds.get(id)?.door ?? 'read',
  onDispatch: (req) => { hostCmds.get(req.command)?.run(req.args ?? {}, { source: 'keyboard', target: req.target }); },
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
let boardAc = new AbortController();
ac.signal.addEventListener('abort', () => boardAc.abort(), { once: true });
function mountBoardNow() {
  boardAc = new AbortController();
  ac.signal.addEventListener('abort', () => boardAc.abort(), { once: true });
  return tasksPlugin.mountTasksBoard(boardSlot, mkCtx('pane:tasks', boardAc.signal), {
    client,
    offlineCache,
    state: outboxState,
    getViewerUserName: () => viewer,
    getCacheScope: () => cacheScope,
    subscribeStoreDelta: (fn, sig) => {
      deltaSubs.add(fn);
      sig?.addEventListener('abort', () => deltaSubs.delete(fn), { once: true });
      return () => deltaSubs.delete(fn);
    },
    navigate,
    keyEngine,
    registerCommand,
  });
}
let board = mountBoardNow();
syncDetail();
window.__tp = {
  get board() { return board; },
  client,
  offlineCache,
  outboxState,
  l1,
  tasksPlugin,
  tasksOffline,
  navs,
  navigate,
  remount: () => {
    board.dispose();
    boardAc.abort();
    boardSlot.replaceChildren();
    board = mountBoardNow();
    return {
      loadState: boardSlot.querySelector('.tp-root')?.dataset.loadState ?? null,
      rows: boardSlot.querySelectorAll('.tp-item-row').length,
      skeletons: boardSlot.querySelectorAll('imp-skeleton').length,
      stateCards: boardSlot.querySelectorAll('imp-state-card').length,
    };
  },
  runCmd: (id) => hostCmds.get(id)?.run({}, { source: 'keyboard', target: document.activeElement }) ?? null,
  setSpaces: (list) => { spacesSig.value = list; },
  getParams: () => ({ ...params }),
  getCls: () => cls,
  resetCls: () => { cls = 0; },
  findSearch: () => findPageSearch(boardSlot.querySelector('.imp-tasks-shell')),
  emitDelta: (ev) => { for (const fn of [...deltaSubs]) fn(ev); },
  setSync: (patch) => { sync.value = { ...sync.peek(), ...patch }; },
  setTheme: (patch) => theme.setTheme(patch, { persist: false }),
  setUserPrefs: (patch) => theme.setUserPrefs(patch),
  peekPipeline: (win = '24h', scopeOverride) => {
    const sc = tasksOffline.resolveTasksCacheScope({ client, cache: offlineCache, scope: scopeOverride ?? cacheScope, viewer });
    return tasksOffline.peekTasksPage(client, offlineCache, tasksOffline.tasksPipelineCacheKey(win, '', sc.storeId), sc);
  },
  async runColdRegistryOutboxHydration() {
    const regAc = new AbortController();
    const slot = document.createElement('div');
    slot.dataset.widgetSlot = 'tasks.board';
    slot.style.cssText = 'position:fixed;inset:0;display:flex;z-index:1';
    document.body.appendChild(slot);
    const localSync = reactive.signal({ phase: 'live', lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0, uiUpdateAvailable: null, storeId: 'default' });
    const localOutbox = reactive.signal([]);
    const localSpaces = reactive.signal([]);
    const localSummary = reactive.signal(null);
    const localObState = {
      sync: localSync,
      outbox: localOutbox,
      enqueue: async () => { throw new Error('unused'); },
    };
    const boundaryErrors = [];
    const reg = createWidgetRegistry({
      state: {
        sync: localSync,
        spaces: localSpaces,
        local: (_tier, key, init) => reactive.signal(init),
      },
      theme: reactive.signal({ id: 'terminal-one-dark', scheme: 'dark', contrast: 'normal', density: 1, textScale: 1, motionScale: 1, reducedMotion: false, forcedColors: false }),
      allowFirstParty: true,
      onError: (err, paneId, kind) => {
        boundaryErrors.push({
          name: err && typeof err === 'object' && 'name' in err ? String(err.name) : typeof err,
          message: err instanceof Error ? err.message : String(err),
          paneId,
          kind,
        });
      },
    });
    tasksPlugin.registerWidgets(reg, {
      client,
      offlineCache,
      state: localObState,
      summarySignal: localSummary,
      getViewerUserName: () => viewer,
      getCacheScope: () => cacheScope,
      navigate: () => {},
      signal: regAc.signal,
    });
    const handle = await reg.mount({
      kind: 'tasks.board',
      paneId: 'pane:tasks-cold-reg',
      root: slot,
      params: { view: 'tasks', tab: 'pipeline', window: '24h' },
      signal: regAc.signal,
    });
    const deadline = Date.now() + 5000;
    while (Date.now() < deadline) {
      if (slot.querySelector('.tp-root')?.dataset.loadState === 'content' && slot.querySelectorAll('.tp-item-row').length > 0) break;
      await new Promise((r) => setTimeout(r, 20));
    }
    const shell = slot.querySelector('.imp-tasks-shell');
    const src = shell ? findPageSearch(shell) : null;
    const v0 = src?.version?.peek() ?? -1;

    // Mirror clients/web/core/state.ts post-mount async outbox hydration inside batch().
    reactive.batch(() => { localOutbox.value = []; });
    const afterEmptyHydration = {
      boundaryErrors: boundaryErrors.length,
      childCount: slot.childElementCount,
      rows: slot.querySelectorAll('.tp-item-row').length,
      vDelta: (src?.version?.peek() ?? -1) - v0,
    };

    // Emit a queued outbox op, then drain back to [].
    localOutbox.value = [{
      clientOpId: 'op-reg-cold-1',
      kind: 'action',
      ops: [],
      action: { kind: tasksPlugin.ACTION_TASK_CREATE, payload: { id: 't-reg-cold-1', body: { title: 'Cold registry queued task', priority: 2 } } },
      status: 'queued',
      attempts: 0,
      createdAt: Date.now(),
      updatedAt: Date.now(),
    }];
    const afterQueued = {
      boundaryErrors: boundaryErrors.length,
      childCount: slot.childElementCount,
      hasQueuedRow: slot.textContent.includes('Cold registry queued task'),
      vDelta: (src?.version?.peek() ?? -1) - v0,
    };
    localOutbox.value = [];
    const afterDrain = {
      boundaryErrors: boundaryErrors.length,
      childCount: slot.childElementCount,
      rows: slot.querySelectorAll('.tp-item-row').length,
      vDelta: (src?.version?.peek() ?? -1) - v0,
    };

    handle.unmount();
    regAc.abort();
    slot.remove();
    return { v0, boundaryErrors, afterEmptyHydration, afterQueued, afterDrain };
  },
};
</script></body></html>`;

type Mode = 'healthy' | 'unhealthy' | 'disabled' | 'dense' | 'truncated' | 'empty';

describe('Tasks Pipeline tab CDP (task-403)', { skip: !CHROME && !REQUIRE_CDP ? 'Chrome missing' : false }, () => {
  let server: ReturnType<typeof createServer> | null = null;
  let chrome: ChildProcess | null = null;
  let ws: WebSocket | null = null;
  let origin = '';
  let userDataDir = '';
  let nextId = 1;
  const pending = new Map<number, { res: (v: unknown) => void; rej: (e: Error) => void }>();
  const errors: string[] = [];
  const badHttp: string[] = [];

  const now = 1_700_000_000_000;
  let mode: Mode = 'healthy';
  let rev = 1;
  let dispatchPaused = false;
  let breakerOpen = false;
  let submitPaused = false;
  let blockedCulprit: number | null = null;
  let parkedCount = 0;
  let chunkLoads = 0;
  let exploreChunkLoads = 0;
  let multiSpaceLoads = 0;
  let needsYouGets = 0;
  let pipeGets: Array<{ window: string; inm: string | null; status: number }> = [];
  let pipeUrls: string[] = [];
  let detailGets: Array<{ id: string; storeId: string | null }> = [];
  let controls: Array<Record<string, unknown>> = [];
  let holdNextControl = false;
  let releaseControl: (() => void) | null = null;
  let failNextControl = false;
  let holdNextPipeGet = false;
  let releasePipeGet: (() => void) | null = null;
  let failNextPipeGet = false;
  let liveTitleSuffix = '';
  let summaryOverride: Record<string, unknown> | null = null;
  let needsYouOverride: Record<string, unknown> | null = null;
  let extraItems: Array<Record<string, unknown>> = [];
  let spacePipelines: Record<string, () => Record<string, unknown>> = {};

  let unparkedTaskIds = new Set<string>();

  const resetState = (m: Mode): void => {
    mode = m;
    rev += 1;
    dispatchPaused = false;
    breakerOpen = m === 'unhealthy';
    submitPaused = m === 'unhealthy';
    blockedCulprit = m === 'unhealthy' ? 777 : null;
    parkedCount = m === 'unhealthy' ? 1 : 0;
    liveTitleSuffix = '';
    unparkedTaskIds = new Set();
    summaryOverride = null;
    needsYouOverride = null;
    extraItems = [];
    spacePipelines = {};
  };

  const buildItems = () => [
    { id: 'task-1', title: `Queue item${liveTitleSuffix}`, executor_id: 'local', source_id: 'tasks', source_label: 'Tasks', stage: 'queued', stage_label: 'Queued', raw_status: 'todo', priority: 1, stage_age_ms: 60_000, queued_bucket: 'ready', dispatch_parked: false, conflict_peeled: false, blocks_count: 2, tags: ['area:ui'] },
    { id: 'task-2', title: 'Working item', executor_id: 'local', source_id: 'tasks', source_label: 'Tasks', stage: 'working', stage_label: 'Working', raw_status: 'in_progress', priority: 2, stage_age_ms: 180_000, dispatch_parked: false, conflict_peeled: false, blocks_count: 0, tags: ['area:core'] },
    { id: 'task-3', title: 'Approved item', executor_id: 'local', source_id: 'tasks', source_label: 'Tasks', stage: 'approved', stage_label: 'Approved', raw_status: 'approved', priority: 1, stage_age_ms: 45_000, change_ref: 'pr/101', dispatch_parked: false, conflict_peeled: false, blocks_count: 0, tags: ['area:ui'] },
    { id: 'task-4', title: 'Landed item', executor_id: 'local', source_id: 'tasks', source_label: 'Tasks', stage: 'landed', stage_label: 'Landed', raw_status: 'done', priority: 2, stage_age_ms: 300_000, change_ref: 'pr/99', dispatch_parked: false, conflict_peeled: false, blocks_count: 0 },
    ...(parkedCount > 0 ? [{ id: 'task-p1', title: 'Parked canary item', executor_id: 'local', source_id: 'tasks', source_label: 'Tasks', stage: 'queued', stage_label: 'Queued', raw_status: 'blocked', priority: 0, stage_age_ms: 600_000, queued_bucket: 'attention_blocked', dispatch_parked: true, conflict_peeled: false, blocks_count: 0 }] : []),
    ...extraItems,
  ];

  const buildPipeline = (win: string) => {
    const dis = mode === 'disabled';
    const cbState = breakerOpen && dispatchPaused
      ? 'paused_breaker_open'
      : dispatchPaused
        ? 'paused'
        : breakerOpen
          ? 'open'
          : parkedCount > 0
            ? 'partial'
            : 'closed';
    const winMult = win === '6h' ? 1 : win === '24h' ? 2 : win === '4d' ? 4 : 7;
    return {
      window: win,
      source: 'all',
      executor: 'all',
      store_id: 'default',
      now_ms: now,
      warming: false,
      truncated: false,
      control_endpoint: '/api/tasks/pipeline/control',
      capabilities: {
        dispatch_control: true,
        train_control: !dis,
        swarm_enabled: true,
        flywheel_enabled: !dis,
        flywheel_running: !dis,
      },
      summary: {
        active_wip: dis ? 2 : 4 + parkedCount,
        queued: 1 + parkedCount,
        ready: 1,
        dag_waiting: 0,
        attention_blocked: parkedCount,
        stopped: 0,
        oldest_ready_age_ms: 60_000,
        working: 1,
        in_review: dis ? 0 : 1,
        in_flight: dis ? 1 : 2,
        workers_active: 1,
        workers_max: dis ? null : 4,
        reviewers_active: dis ? 0 : 1,
        approved: 1,
        approved_in_batch: dis ? null : 1,
        approved_waiting_batch: dis ? null : 0,
        submitted: blockedCulprit ? 1 : 0,
        promoting_target_tip: blockedCulprit ? 777 : null,
        live_promoted_rev: dis ? null : 512,
        landed_in_window: dis ? 0 : 2 * winMult,
        landed_today: dis ? 0 : 4,
        landed_last_1h: dis ? 0 : 1,
        closed_no_change_in_window: 0,
        changes_per_hr: dis ? null : 1.5,
        rolling_changes_per_hr: dis ? null : 1.2,
        bottleneck_stage: 'in_review',
        bottleneck_reason: `In Review median ${6 * winMult}m`,
        cycle_sample_count: dis ? 0 : 2 * winMult,
        median_cycle_ms: dis ? null : 600_000,
        p90_cycle_ms: dis ? null : 1_200_000,
      },
      // Match real backend wire shape (no sample_count on stages).
      stages: [
        { id: 'queued', label: 'Queued', count: 1 + parkedCount, median_dwell_ms: 60_000, p90_dwell_ms: 120_000 },
        { id: 'working', label: 'Working', count: 1, median_dwell_ms: 300_000, p90_dwell_ms: 600_000 },
        { id: 'in_review', label: 'In Review', count: dis ? 0 : 1, median_dwell_ms: 360_000 * winMult, p90_dwell_ms: 540_000 * winMult },
        { id: 'approved', label: 'Approved', count: 1, median_dwell_ms: 90_000, p90_dwell_ms: 120_000 },
        { id: 'submitted', label: 'Submitted', count: blockedCulprit ? 1 : 0, median_dwell_ms: null, p90_dwell_ms: null },
        { id: 'landed', label: 'Landed', count: dis ? 0 : 2 * winMult, median_dwell_ms: null, p90_dwell_ms: null },
      ],
      lane_health: {
        circuit_breaker: {
          configured: true,
          state: cbState,
          label: cbState === 'closed' ? 'OK' : cbState,
          parked_count: parkedCount,
          parked_items: parkedCount > 0 ? [{ task_id: 'task-p1', title: 'Parked canary item', priority: 0, parked_stage: 'canary', reason: 'flake' }] : [],
          stopped_count: 0,
          circuit_open: breakerOpen || dispatchPaused,
          external_pause_active: dispatchPaused,
        },
        submit_lane: dis
          ? { configured: false, controls_enabled: false, state: 'unconfigured', paused: false, queued: 1, in_batch: null, waiting_batch: null, active: null, consecutive_errors: null, batches: [] }
          : {
              configured: true, controls_enabled: true, state: submitPaused ? 'paused' : 'verifying', paused: submitPaused,
              queued: 1, in_batch: 1, waiting_batch: 0, active: 1,
              active_prep: { batch_id: '42', phase: 'verifying' },
              baseline_red: null, backoff_until_ms: null, consecutive_errors: 0, last_error: null,
              batches: [{ batch_id: '42', phase: 'verifying', tier: 'ui', task_ids: ['task-3'], count: 1 }],
            },
        promote_lane: dis
          ? { configured: false, controls_enabled: false, state: 'unconfigured', paused: false, promoting: 0, live_promoted_rev: null, blocked_culprit_rev: null, last_error: null }
          : {
              configured: true, controls_enabled: true, state: blockedCulprit ? 'blocked' : 'idle', paused: false,
              promoting: blockedCulprit ? 1 : 0, target_tip: blockedCulprit, live_promoted_rev: 512,
              blocked_culprit_rev: blockedCulprit, last_error: blockedCulprit ? 'canary failed' : null,
            },
        merge_train: dis
          ? null
          : { window: win, batches_assembled: 10, batches_submitted: 9, batches_promoted: 9, pass_pct: 90, tasks_peeled: 1, last_batch_id: '41' },
      },
      items: buildItems(),
      sources: [{ id: 'tasks', label: 'Tasks', active_count: 3, landed_count: 1, stale: false }],
      executors: [{ id: 'local', label: 'Local', active_count: 3, landed_count: 1, stale: false }],
      pressure_series: {
        bucket_ms: 3_600_000,
        buckets: [
          { ts_ms: now - 7_200_000, label: 't-2', total: 2, by_stage: { queued: 1, working: 1, in_review: 0, approved: 0, submitted: 0 } },
          { ts_ms: now - 3_600_000, label: 't-1', total: 3, by_stage: { queued: 1, working: 1, in_review: 1, approved: 0, submitted: 0 } },
          { ts_ms: now, label: 'now', total: 4, by_stage: { queued: 1, working: 1, in_review: 1, approved: 1, submitted: 0 } },
        ],
      },
      throughput_series: {
        bucket_ms: 3_600_000,
        buckets: [
          { ts_ms: now - 7_200_000, label: 't-2', total: 1, rate_per_hr: 1, rolling_avg_per_hr: 1 },
          { ts_ms: now - 3_600_000, label: 't-1', total: winMult, rate_per_hr: 2, rolling_avg_per_hr: 1.5 },
          { ts_ms: now, label: 'now', total: 1, rate_per_hr: 1, rolling_avg_per_hr: 1.3 },
        ],
      },
    };
  };

  const buildDensePipeline = (win: string, src: string) => {
    const base = buildPipeline(win);
    const allItems = [
      { id: 'task-122', title: 'R8: Whole-codebase `[workspace.lints]`, strict `tsconfig.base.json`', executor_id: 'local', source_id: 'feedback', source_label: 'Feedback', stage: 'in_review', stage_label: 'In Review', raw_status: 'in_review', priority: 1, stage_age_ms: 62_100_000, change_ref: 'pr/1051', dispatch_parked: false, conflict_peeled: true, blocks_count: 0 },
      { id: 'task-413', title: 'Fix empty [read cursor](https://example.com) wipe on boot', executor_id: 'local', source_id: 'tasks', source_label: 'Tasks', stage: 'in_review', stage_label: 'In Review', raw_status: 'in_review', priority: 1, stage_age_ms: 382_000, change_ref: 'pr/9', dispatch_parked: false, conflict_peeled: true, blocks_count: 0 },
      ...Array.from({ length: 9 }, (_, i) => ({
        id: `task-a${i}`, title: `Active pipeline task ${i}`, executor_id: 'local', source_id: i % 2 === 0 ? 'feedback' : 'tasks', source_label: i % 2 === 0 ? 'Feedback' : 'Tasks', stage: i === 0 ? 'queued' : 'working', stage_label: i === 0 ? 'Queued' : 'Working', raw_status: i === 0 ? 'todo' : 'in_progress', priority: 2, stage_age_ms: 120_000, queued_bucket: i === 0 ? 'ready' : null, dispatch_parked: false, conflict_peeled: false, blocks_count: 0,
      })),
      ...Array.from({ length: 4 }, (_, i) => ({
        id: `task-d${i}`, title: `Blocked dep task ${i}`, executor_id: 'local', source_id: 'tasks', source_label: 'Tasks', stage: 'queued', stage_label: 'Queued', raw_status: 'todo', priority: 2, stage_age_ms: 300_000, queued_bucket: 'dag_waiting', dispatch_parked: false, conflict_peeled: false, blocks_count: 0,
      })),
      ...Array.from({ length: 101 }, (_, i) => ({
        id: `task-l${i}`, title: `Landed task ${i}`, executor_id: 'local', source_id: 'tasks', source_label: 'Tasks', stage: 'landed', stage_label: 'Landed', raw_status: 'done', priority: 2, stage_age_ms: 600_000, dispatch_parked: false, conflict_peeled: false, blocks_count: 0,
      })),
    ];
    const items = src && src !== 'all' ? allItems.filter((it) => it.source_id === src) : allItems;
    return {
      ...base,
      source: src || 'all',
      summary: {
        ...base.summary,
        active_wip: 15, queued: 5, ready: 1, dag_waiting: 4, oldest_ready_age_ms: 10_980_000,
        working: 7, in_review: 2, in_flight: 9, workers_active: 7, workers_max: 20, reviewers_active: 2,
        approved: 0, approved_in_batch: 0, approved_waiting_batch: 0, submitted: 1,
        promoting_target_tip: 1_234_567_891, live_promoted_rev: 1_234_567_890,
        landed_in_window: 101, landed_today: 101, changes_per_hr: 4.21,
        bottleneck_stage: 'working', bottleneck_reason: '7 item(s) in Working (oldest 56m)',
        cycle_sample_count: 101, median_cycle_ms: 11_220_000, p90_cycle_ms: 31_020_000,
      },
      stages: [
        { id: 'queued', label: 'Queued', count: 5, median_dwell_ms: 35_800, p90_dwell_ms: 15_900_000 },
        { id: 'working', label: 'Working', count: 7, median_dwell_ms: 2_628_000, p90_dwell_ms: 5_220_000 },
        { id: 'in_review', label: 'In Review', count: 2, median_dwell_ms: 407_000, p90_dwell_ms: 1_113_000 },
        { id: 'approved', label: 'Approved', count: 0, median_dwell_ms: 712_000, p90_dwell_ms: 3_660_000 },
        { id: 'submitted', label: 'Submitted', count: 1, median_dwell_ms: 377_000, p90_dwell_ms: 791_000 },
        { id: 'landed', label: 'Landed', count: 101, median_dwell_ms: null, p90_dwell_ms: null },
      ],
      lane_health: {
        ...base.lane_health,
        submit_lane: { configured: true, controls_enabled: true, state: 'idle', paused: false, queued: 0, in_batch: 0, waiting_batch: 0, active: 0, active_prep: null, baseline_red: null, backoff_until_ms: null, consecutive_errors: 0, last_error: null, batches: [] },
        promote_lane: { configured: true, controls_enabled: true, state: 'promoting', paused: false, promoting: 1, target_tip: 1_234_567_891, live_promoted_rev: 1_234_567_890, blocked_culprit_rev: null, last_error: null },
        merge_train: { window: win, batches_assembled: 15, batches_submitted: 7, batches_promoted: 7, pass_pct: 47, tasks_peeled: 2, last_batch_id: '41' },
      },
      items,
      sources: [
        { id: 'feedback', label: 'Feedback', active_count: 4, landed_count: 35, stale: false },
        { id: 'health:coordination-axioms', label: 'Health:coordination Axioms', active_count: 0, landed_count: 0, stale: false },
        { id: 'tasks', label: 'Tasks', active_count: 11, landed_count: 66, stale: false },
      ],
      pressure_series: {
        bucket_ms: 3_600_000,
        buckets: [
          { ts_ms: now - 7_200_000, label: '07:00', total: 10, by_stage: { queued: 3, working: 4, in_review: 1, approved: 1, submitted: 1 } },
          { ts_ms: now - 3_600_000, label: '17:00', total: 12, by_stage: { queued: 4, working: 5, in_review: 1, approved: 1, submitted: 1 } },
          { ts_ms: now, label: '03:00', total: 15, by_stage: { queued: 5, working: 7, in_review: 2, approved: 0, submitted: 1 } },
        ],
      },
    };
  };

  const buildTruncatedPipeline = (win: string, src: string) => {
    const base = buildPipeline(win);
    const parkedAll = Array.from({ length: 11 }, (_, i) => {
      const id = `task-qp-${i}`;
      const unparked = unparkedTaskIds.has(id);
      return {
        id,
        title: `Parked feedback task ${i}`,
        executor_id: 'local',
        source_id: i % 2 === 0 ? 'feedback' : 'tasks',
        source_label: i % 2 === 0 ? 'Feedback' : 'Tasks',
        stage: 'queued',
        stage_label: 'Queued',
        raw_status: unparked ? 'todo' : 'blocked',
        priority: 1,
        stage_age_ms: 180_000 + i * 1_000,
        queued_bucket: unparked ? 'ready' : 'attention_blocked',
        dispatch_parked: !unparked,
        conflict_peeled: false,
        blocks_count: 0,
      };
    });
    const depsAll = Array.from({ length: 7 }, (_, i) => ({
      id: `task-qd-${i}`,
      title: `Prerequisite-gated task ${i}`,
      executor_id: 'local',
      source_id: 'tasks',
      source_label: 'Tasks',
      stage: 'queued',
      stage_label: 'Queued',
      raw_status: 'todo',
      priority: 2,
      stage_age_ms: 240_000 + i * 1_000,
      queued_bucket: 'dag_waiting',
      dispatch_parked: false,
      conflict_peeled: false,
      blocks_count: 0,
    }));
    const inFlightAll = [
      ...Array.from({ length: 7 }, (_, i) => ({
        id: `task-fw-${i}`,
        title: `Working pipeline task ${i}`,
        executor_id: 'local',
        source_id: 'tasks',
        source_label: 'Tasks',
        stage: 'working',
        stage_label: 'Working',
        raw_status: 'in_progress',
        priority: 1,
        stage_age_ms: 120_000 + i * 1_000,
        dispatch_parked: false,
        conflict_peeled: i < 2,
        blocks_count: 0,
      })),
      ...Array.from({ length: 3 }, (_, i) => ({
        id: `task-fr-${i}`,
        title: `Review pipeline task ${i}`,
        executor_id: 'local',
        source_id: 'tasks',
        source_label: 'Tasks',
        stage: 'in_review',
        stage_label: 'In Review',
        raw_status: 'in_review',
        priority: 1,
        stage_age_ms: 90_000 + i * 1_000,
        dispatch_parked: false,
        conflict_peeled: i === 0,
        blocks_count: 0,
      })),
    ];
    const approvedAll = Array.from({ length: 21 }, (_, i) => ({
      id: `task-ap-${i}`,
      title: `Approved pipeline task ${i}`,
      executor_id: 'local',
      source_id: 'tasks',
      source_label: 'Tasks',
      stage: 'approved',
      stage_label: 'Approved',
      raw_status: 'approved',
      priority: 1,
      stage_age_ms: 60_000 + i * 1_000,
      change_ref: `cl/${200 + i}`,
      dispatch_parked: false,
      conflict_peeled: false,
      blocks_count: 0,
    }));
    const promotingAll = Array.from({ length: 10 }, (_, i) => ({
      id: `task-pr-${i}`,
      title: `Promoting change ${i}`,
      executor_id: 'local',
      source_id: 'tasks',
      source_label: 'Tasks',
      stage: 'submitted',
      stage_label: 'Submitted',
      raw_status: 'approved',
      priority: 1,
      stage_age_ms: 45_000 + i * 1_000,
      change_ref: `cl/${300 + i}`,
      dispatch_parked: false,
      conflict_peeled: false,
      blocks_count: 0,
    }));
    const landedLoaded = Array.from({ length: 190 }, (_, i) => ({
      id: `task-ln-${i}`,
      title: `Landed change ${i}`,
      executor_id: 'local',
      source_id: 'tasks',
      source_label: 'Tasks',
      stage: 'landed',
      stage_label: 'Landed',
      raw_status: 'done',
      priority: 2,
      stage_age_ms: 600_000 + i * 1_000,
      change_ref: `cl/${400 + i}`,
      dispatch_parked: false,
      conflict_peeled: false,
      blocks_count: 0,
    }));
    const allItems = [...parkedAll, ...depsAll, ...inFlightAll, ...approvedAll, ...promotingAll, ...landedLoaded];
    const items = src && src !== 'all' ? allItems.filter((it) => it.source_id === src) : allItems;
    const stillParked = parkedAll.filter((p) => p.dispatch_parked);
    const readyNow = parkedAll.length - stillParked.length;
    const batchCandidateIds = approvedAll.slice(3, 8).map((a) => a.id);
    return {
      ...base,
      window: win,
      source: src || 'all',
      items_total: src && src !== 'all' ? items.length : 831,
      items_truncated: !(src && src !== 'all'),
      summary: {
        ...base.summary,
        active_wip: 59,
        queued: 18,
        ready: readyNow,
        dag_waiting: 7,
        attention_blocked: stillParked.length,
        stopped: 0,
        oldest_ready_age_ms: readyNow > 0 ? 180_000 : null,
        working: 7,
        in_review: 3,
        in_flight: 10,
        workers_active: 7,
        workers_max: 20,
        reviewers_active: 3,
        approved: 21,
        approved_in_batch: 5,
        approved_waiting_batch: 16,
        submitted: 10,
        promoting_target_tip: 1_053_604_645,
        live_promoted_rev: 1_053_600_267,
        landed_in_window: 772,
        landed_today: 112,
        landed_last_1h: 8,
        changes_per_hr: 4.6,
        bottleneck_stage: 'working',
        bottleneck_reason: '7 items in Working (oldest 56m)',
        cycle_sample_count: 772,
        median_cycle_ms: 9_600_000,
        p90_cycle_ms: 28_800_000,
      },
      lane_health: {
        ...base.lane_health,
        circuit_breaker: {
          configured: true,
          state: stillParked.length > 0 ? 'partial' : 'closed',
          label: stillParked.length > 0 ? `${stillParked.length} parked` : 'OK',
          parked_count: stillParked.length,
          parked_items: stillParked.map((p) => ({ task_id: p.id, title: p.title, priority: p.priority, parked_stage: 'worker', reason: 'retry cap' })),
          stopped_count: 0,
          circuit_open: false,
          external_pause_active: false,
        },
        submit_lane: {
          configured: true,
          controls_enabled: true,
          state: 'verifying',
          paused: false,
          queued: 21,
          in_batch: 5,
          waiting_batch: 16,
          active: 5,
          active_prep: { batch_id: '88', phase: 'verifying', candidate_task_ids: batchCandidateIds },
          baseline_red: null,
          backoff_until_ms: null,
          consecutive_errors: 0,
          last_error: null,
          batches: [{ batch_id: '88', phase: 'verifying', tier: 'ui', task_ids: batchCandidateIds, count: 5 }],
        },
        promote_lane: {
          configured: true,
          controls_enabled: true,
          state: 'promoting',
          paused: false,
          promoting: 10,
          target_tip: 1_053_604_645,
          live_promoted_rev: 1_053_600_267,
          blocked_culprit_rev: null,
          last_error: null,
        },
        merge_train: { window: win, batches_assembled: 30, batches_submitted: 28, batches_promoted: 27, pass_pct: 93, tasks_peeled: 3, last_batch_id: '87' },
      },
      items,
      sources: [
        { id: 'feedback', label: 'Feedback', active_count: 6, landed_count: 0, stale: false },
        { id: 'tasks', label: 'Tasks', active_count: 53, landed_count: 772, stale: false },
      ],
    };
  };

  const send = (method: string, params: Record<string, unknown> = {}): Promise<unknown> =>
    new Promise((res, rej) => {
      const id = nextId++;
      pending.set(id, { res, rej });
      ws!.send(JSON.stringify({ id, method, params }));
    });
  const evalJs = async <T,>(expression: string): Promise<T> => {
    const r = (await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true })) as {
      result?: { value?: T };
      exceptionDetails?: unknown;
    };
    if (r.exceptionDetails) throw new Error(`evalJs failed: ${JSON.stringify(r.exceptionDetails)}`);
    return r.result?.value as T;
  };
  const waitFor = async (expr: string, label: string, timeoutMs = 10_000): Promise<void> => {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      if (await evalJs<boolean>(expr)) return;
      await new Promise((r) => setTimeout(r, 30));
    }
    throw new Error(`Timed out waiting for: ${label}`);
  };
  const pressKey = async (key: string, code: string): Promise<void> => {
    const vk = key === 'Escape' ? { windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27 } : {};
    await send('Input.dispatchKeyEvent', { type: 'keyDown', key, code, text: key.length === 1 ? key : undefined, ...vk });
    await send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, ...vk });
  };
  const clickTrusted = async (selector: string): Promise<void> => {
    const pt = await evalJs<{ x: number; y: number } | null>(`(() => {
      const el = document.querySelector(${JSON.stringify(selector)});
      if (!el) return null;
      el.scrollIntoView({ block: 'center', inline: 'center' });
      const r = el.getBoundingClientRect();
      return r.width > 0 && r.height > 0 ? { x: r.left + r.width / 2, y: r.top + r.height / 2 } : null;
    })()`);
    assert.ok(pt, `clickable element not found: ${selector}`);
    await send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: pt.x, y: pt.y });
    await send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
    await send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
  };

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required when IMP_REQUIRE_CDP=1');
    server = createServer((req, res) => {
      const u = new URL(req.url ?? '/', 'http://127.0.0.1');
      const path = u.pathname;
      const json = (code: number, body: unknown, extra: Record<string, string> = {}) => {
        if (code === 404 || code === 503) badHttp.push(`${req.method} ${path} -> ${code}`);
        res.writeHead(code, { 'content-type': 'application/json; charset=utf-8', ...extra });
        res.end(JSON.stringify(body));
      };
      if (path === '/') {
        res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
        res.end(HTML);
        return;
      }
      if (path === '/favicon.ico') { res.writeHead(204); res.end(); return; }
      if (path === '/api/tasks/pipeline' && req.method === 'GET') {
        const win = u.searchParams.get('window') ?? '24h';
        const src = u.searchParams.get('source') ?? 'all';
        const sid = u.searchParams.get('store_id') ?? '';
        pipeUrls.push(req.url ?? path);
        const etag = `W/"tp-${mode}-${sid || 'default'}-${win}-${src}-${rev}"`;
        const inm = req.headers['if-none-match'] ?? null;
        const reply = () => {
          if (res.destroyed) return;
          if (failNextPipeGet) {
            failNextPipeGet = false;
            pipeGets.push({ window: win, inm, status: 500 });
            json(500, { error: 'Simulated pipeline fetch error' });
            return;
          }
          if (sid && spacePipelines[sid]) {
            pipeGets.push({ window: win, inm, status: 200 });
            json(200, spacePipelines[sid]!(), { etag, 'cache-control': 'private, no-cache', vary: 'Accept-Encoding, Cookie, Authorization' });
            return;
          }
          if (inm === etag) {
            pipeGets.push({ window: win, inm, status: 304 });
            res.writeHead(304, { etag, 'cache-control': 'private, no-cache', vary: 'Accept-Encoding, Cookie, Authorization' });
            res.end();
            return;
          }
          pipeGets.push({ window: win, inm, status: 200 });
          const body = mode === 'dense'
            ? buildDensePipeline(win, src)
            : mode === 'truncated'
              ? buildTruncatedPipeline(win, src)
              : mode === 'empty'
                ? { ...buildPipeline(win), items: [], pressure_series: { buckets: [] }, throughput_series: { buckets: [] } }
                : buildPipeline(win);
          json(200, body, { etag, 'cache-control': 'private, no-cache', vary: 'Accept-Encoding, Cookie, Authorization' });
        };
        if (holdNextPipeGet) {
          holdNextPipeGet = false;
          releasePipeGet = reply;
          return;
        }
        reply();
        return;
      }
      if (path === '/api/tasks/pipeline/control' && req.method === 'POST') {
        let raw = '';
        req.on('data', (c: Buffer) => { raw += c.toString('utf8'); });
        req.on('end', () => {
          const body = JSON.parse(raw || '{}') as Record<string, unknown>;
          controls.push(body);
          const reply = () => {
            if (failNextControl) {
              failNextControl = false;
              json(500, { ok: false, error: 'Simulated control failure' });
              return;
            }
            const act = body['action'];
            let undo: Record<string, unknown> | null = null;
            if (act === 'pause_dispatch') {
              dispatchPaused = true;
              undo = { action: 'resume_dispatch', label: 'Resume dispatch', endpoint: '/api/tasks/pipeline/control', payload: { action: 'resume_dispatch' } };
            } else if (act === 'resume_dispatch') {
              dispatchPaused = false;
            } else if (act === 'reset_breaker') {
              breakerOpen = false;
              dispatchPaused = false;
              parkedCount = 0;
            } else if (act === 'unpark_task' && typeof body['task_id'] === 'string') {
              unparkedTaskIds.add(body['task_id']);
            } else if (act === 'unpark_all' && Array.isArray(body['task_ids'])) {
              for (const tid of body['task_ids']) {
                if (typeof tid === 'string') unparkedTaskIds.add(tid);
              }
            } else if (act === 'resume_train' && body['lane'] === 'submit') {
              submitPaused = false;
            } else if (act === 'kick_train' && body['lane'] === 'promote' && body['override_culprit_rev'] === 777) {
              blockedCulprit = null;
            }
            rev += 1;
            json(200, { ok: true, action: act, changed: true, receipt: { op_id: body['client_op_id'] ?? 'op', store_seq: rev, door: 'two_way', actor: 'human:alice', touched_ids: [], undo } });
          };
          if (holdNextControl) {
            holdNextControl = false;
            releaseControl = reply;
            return;
          }
          reply();
        });
        return;
      }
      if (path === '/config.json' && req.method === 'GET') {
        json(200, {});
        return;
      }
      if (path === '/api/feed' && req.method === 'GET') {
        json(200, { ok: true, messages: [], total: 0 });
        return;
      }
      if (path === '/api/tasks/summary') {
        json(200, summaryOverride ?? { ok: true, store_id: 'default', preset: 'in_progress', count: 1, default_tab: 'pipeline', needs_you_counts: { total: 0, decision: 0, review: 0, triage: 0, stalled: 0 }, running_count: 1, done_30m_count: 0, done_24h_count: 1, stage_counts: { blocked: 0, in_progress: 1, in_review: 0, approved: 1, todo: 1, done: 1 }, merge_train: null });
        return;
      }
      if (path === '/api/tasks' && req.method === 'POST') {
        let raw = '';
        req.on('data', (c: Buffer) => { raw += c.toString('utf8'); });
        req.on('end', () => {
          const b = JSON.parse(raw || '{}') as Record<string, unknown>;
          const tid = typeof b['id'] === 'string' && b['id'] ? b['id'] : `task-created-${++rev}`;
          const title = typeof b['title'] === 'string' ? b['title'] : tid;
          const prio = typeof b['priority'] === 'number' ? b['priority'] : 2;
          extraItems.push({
            id: tid, title, executor_id: 'local', source_id: 'tasks', source_label: 'Tasks',
            stage: 'queued', stage_label: 'Queued', raw_status: 'todo', priority: prio,
            stage_age_ms: 1_000, queued_bucket: 'ready', dispatch_parked: false, conflict_peeled: false, blocks_count: 0,
            tags: Array.isArray(b['tags']) ? b['tags'] : [],
          });
          rev += 1;
          json(201, { ok: true, task: { id: tid, title, status: 'todo', priority: prio, updated_at: now } });
        });
        return;
      }
      if (path === '/api/tasks' && req.method === 'GET') {
        if (u.searchParams.get('view') === 'needs_you') {
          needsYouGets += 1;
          json(200, needsYouOverride ?? { ok: true, store_id: 'default', tasks: [], total: 0, next_cursor_ts: null, next_cursor_id: null, proposals: [], triage_items: [], inbox_items: [], pending_approvals: [], dag_epoch: rev });
          return;
        }
        const rows = [
          { id: 'task-1', title: 'Queue item', status: 'todo', priority: 1, updated_at: now - 60_000, attention: null },
          { id: 'task-2', title: 'Working item', status: 'in_progress', priority: 2, updated_at: now - 120_000, attention: null },
          { id: 'task-3', title: 'Approved item', status: 'approved', priority: 1, updated_at: now - 45_000, attention: null },
        ];
        const workstreams = [{
          id: 'ws-1', title: 'Pipeline workstream', kind: 'container', status: 'in_progress', priority: 1,
          task_ids: rows.map((r) => r.id), open_count: 3, done_count: 0, blocked_count: 0,
        }];
        json(200, { ok: true, store_id: 'default', tasks: rows, workstreams, total: rows.length, next_cursor_ts: null, next_cursor_id: null, proposals: [], dag_epoch: rev });
        return;
      }
      if (path.startsWith('/api/tasks/') && req.method === 'GET') {
        const id = decodeURIComponent(path.slice('/api/tasks/'.length));
        const sid = u.searchParams.get('store_id');
        detailGets.push({ id, storeId: sid });
        let it: Record<string, unknown> | undefined;
        if (sid && spacePipelines[sid]) {
          const spBody = spacePipelines[sid]!() as { items?: Array<Record<string, unknown>> };
          it = spBody.items?.find((x) => x['id'] === id);
        }
        if (!it) {
          it = buildItems().find((x) => x['id'] === id)
            ?? (buildDensePipeline('24h', '').items as Array<Record<string, unknown>>).find((x) => x['id'] === id)
            ?? (buildTruncatedPipeline('24h', '').items as Array<Record<string, unknown>>).find((x) => x['id'] === id);
        }
        if (!it) { json(404, { ok: false, error: 'not found' }); return; }
        json(200, {
          ok: true, store_id: sid || 'default',
          task: {
            id: it['id'], title: it['title'], status: it['raw_status'] ?? 'todo',
            priority: it['priority'] ?? 2, updated_at: now - 30_000, attention: null,
          },
          ancestors: [], children: [], unblocks: [], relates_to: [], readiness: { ready: true, unblocks_count: 0 },
          reviews: [], thread_id: 'th-1', thread: [], timeline: [],
        });
        return;
      }
      if (path === '/tasks/tasks_pipeline.js') chunkLoads += 1;
      if (path === '/tasks/tasks_explore.js') exploreChunkLoads += 1;
      if (path === '/tasks/tasks_multi_space.js') multiSpaceLoads += 1;
      const fsPath = resolveAsset(path);
      if (!fsPath || !existsSync(fsPath)) {
        badHttp.push(`GET ${path} -> 404`);
        res.writeHead(404);
        res.end('not found');
        return;
      }
      res.writeHead(200, { 'content-type': MIME[extname(fsPath)] ?? 'application/octet-stream' });
      res.end(readFileSync(fsPath));
    });
    await new Promise<void>((r) => server!.listen(0, '127.0.0.1', () => r()));
    const addr = server.address();
    assert.ok(addr && typeof addr === 'object');
    origin = `http://127.0.0.1:${addr.port}`;
    userDataDir = resolve(process.env['SWARM_TMP_ROOT'] || '/tmp', `tasks-pipeline-cdp-${process.pid}-${Date.now()}`);
    mkdirSync(userDataDir, { recursive: true });
    chrome = spawn(CHROME, ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', '--disable-extensions', '--no-first-run', '--no-default-browser-check', '--remote-debugging-port=0', `--user-data-dir=${userDataDir}`, 'about:blank'], { stdio: ['ignore', 'pipe', 'pipe'] });
    const port = await new Promise<number>((res, rej) => {
      const t = setTimeout(() => rej(new Error('Chrome DevTools timeout')), 20_000);
      let buf = '';
      chrome!.stderr?.on('data', (c: Buffer) => {
        buf += c.toString('utf8');
        const m = buf.match(/DevTools listening on ws:\/\/127\.0\.0\.1:(\d+)\//);
        if (m) { clearTimeout(t); res(Number(m[1])); }
      });
    });
    const pages = (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()) as Array<{ type: string; webSocketDebuggerUrl: string }>;
    ws = new WebSocket((pages.find((p) => p.type === 'page') ?? pages[0])!.webSocketDebuggerUrl);
    await new Promise<void>((res, rej) => {
      ws!.addEventListener('open', () => res(), { once: true });
      ws!.addEventListener('error', (e) => rej(new Error(String(e))), { once: true });
    });
    ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data)) as { id?: number; result?: unknown; error?: { message: string }; method?: string; params?: Record<string, unknown> };
      if (msg.id !== undefined) {
        const p = pending.get(msg.id);
        pending.delete(msg.id);
        if (msg.error) p?.rej(new Error(msg.error.message)); else p?.res(msg.result);
      } else if (msg.method === 'Runtime.exceptionThrown') {
        errors.push(`page: ${JSON.stringify(msg.params?.['exceptionDetails'])}`);
      }
    });
    await send('Page.enable');
    await send('Runtime.enable');
  });

  after(async () => {
    try { ws?.close(); } catch { /* noop */ }
    try {
      await stopChromeAndCleanProfile(chrome, userDataDir);
    } finally {
      if (server) await new Promise<void>((r) => server!.close(() => r()));
    }
  });

  it('verifies lazy load, chevrons/RTL, 1:1 lanes & actions, drawers, detail URL, trends, SSE, SWR/304, wipe, flywheel-disabled, and 5 viewports', async () => {
    resetState('healthy');
    exploreChunkLoads = 0;
    await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await send('Page.navigate', { url: `${origin}/?view=tasks&tab=explore` });
    await waitFor(`Boolean(document.querySelector('.imp-tasks-workstream'))`, 'Explore loaded');
    assert.equal(chunkLoads, 0, 'tasks_pipeline.js must not load on Explore');
    assert.deepEqual(
      await evalJs<string[]>(`[...document.querySelectorAll('#tb-tabs button')].map((b) => b.textContent)`),
      ['Pipeline', 'Explore'],
    );
    // Key 3 is unbound; stays on Explore.
    await pressKey('3', 'Digit3');
    assert.equal(await evalJs<string>(`window.__tp.board.getActiveTab()`), 'explore', 'key 3 is unbound');

    // 1. Switch to Pipeline via key 1 -> lazy-loads chunk, renders healthy neutral chevrons + 1:1 lanes.
    await pressKey('1', 'Digit1');
    await waitFor(`document.querySelector('.tp-root')?.dataset.loadState === 'content'`, 'Pipeline loaded');
    assert.equal(chunkLoads, 1, 'tasks_pipeline.js lazy-loaded once');
    assert.equal(await evalJs<string>(`location.search`), '?view=tasks&tab=pipeline');

    const healthy = await evalJs<{
      tones: string[]; flagsHidden: boolean[]; clips: string[]; rtlTransform: string;
      nestedBtns: number; rawSelects: number;
      laneAlign: Array<{ lane: string; stage: string; dLeft: number; dWidth: number }>;
      visibleCmds: string[]; visibleIcons: string[]; cycleText: string; dwellWorking: string; dwellSubmitted: string;
      plotsVisible: [boolean, boolean];
    }>(`(() => {
      const tiles = [...document.querySelectorAll('.tp-stage-tile')];
      const tones = tiles.map((t) => t.dataset.tone);
      const flagsHidden = tiles.map((t) => t.querySelector('.tp-stage-flag').hidden);
      const clips = tiles.map((t) => getComputedStyle(t, '::after').clipPath);
      document.documentElement.dir = 'rtl';
      const rtlTransform = getComputedStyle(tiles[1], '::after').transform;
      document.documentElement.dir = 'ltr';
      const lanes = [...document.querySelectorAll('.tp-lane-cell')];
      const laneAlign = lanes.map((c, i) => {
        const cr = c.getBoundingClientRect();
        const sr = tiles[i].getBoundingClientRect();
        return { lane: c.dataset.laneCell, stage: c.dataset.laneStage, dLeft: Math.abs(cr.left - sr.left), dWidth: Math.abs(cr.width - sr.width) };
      });
      const visibleBtns = [...document.querySelectorAll('.tp-lane-actions button')].filter((b) => {
        const r = b.getBoundingClientRect();
        return r.width > 0 && r.height > 0;
      });
      const visibleCmds = visibleBtns.map((b) => b.dataset.laneCmd);
      const visibleIcons = visibleBtns.map((b) => b.querySelector(':scope > imp-icon')?.getAttribute('name') ?? '');
      return {
        tones, flagsHidden, clips, rtlTransform,
        nestedBtns: document.querySelectorAll('.tp-root button button').length,
        rawSelects: document.querySelectorAll('.tp-root select').length,
        laneAlign,
        visibleCmds,
        visibleIcons,
        cycleText: document.querySelector('[data-lane-cell="cycle"] .tp-lane-val').textContent,
        dwellWorking: document.querySelector('[data-dwell-stage="working"] .tp-dwell-val').textContent,
        dwellSubmitted: document.querySelector('[data-dwell-stage="submitted"] .tp-dwell-val').textContent,
        plotsVisible: [
          !document.querySelector('[data-trend="pressure"] imp-plot').hidden,
          !document.querySelector('[data-trend="throughput"] imp-plot').hidden,
        ],
      };
    })()`);
    assert.deepEqual(healthy.tones, ['neutral', 'neutral', 'neutral', 'neutral', 'neutral']);
    assert.ok(healthy.flagsHidden.every(Boolean));
    assert.ok(healthy.clips.every((c) => c.startsWith('polygon(')), `clips: ${healthy.clips.join('; ')}`);
    assert.equal(healthy.rtlTransform, 'matrix(-1, 0, 0, 1, 0, 0)', 'RTL chevron mirrors via scaleX(-1)');
    assert.equal(healthy.nestedBtns, 0);
    assert.equal(healthy.rawSelects, 0);
    assert.deepEqual(
      healthy.laneAlign.map((a) => `${a.lane}->${a.stage}`),
      ['breaker->queued', 'workers->in_flight', 'submit->approved', 'promote->promoting', 'cycle->landed'],
    );
    for (const a of healthy.laneAlign) {
      assert.ok(a.dLeft <= 2 && a.dWidth <= 2, `1:1 misalignment: ${JSON.stringify(a)}`);
    }
    assert.deepEqual(healthy.visibleCmds, ['pause_dispatch', 'open_agents', 'kick_submit', 'pause_submit', 'kick_promote', 'pause_promote']);
    assert.deepEqual(healthy.visibleIcons, ['pause', 'bot', 'play', 'pause', 'play', 'pause']);
    assert.match(healthy.cycleText, /10m.*p90 20m/);
    assert.match(healthy.dwellWorking, /5m.*10m/);
    assert.equal(healthy.dwellSubmitted, '—');
    assert.deepEqual(healthy.plotsVisible, [true, true]);

    // 2. 0 ms warm SWR tab switch (Pipeline <-> Explore) with 0 skeleton flash & 304.
    await evalJs(`document.querySelector('#tb-tabs [data-tab-id="explore"]').click()`);
    await waitFor(`window.__tp.board.getActiveTab() === 'explore'`, 'Explore active');
    holdNextPipeGet = true;
    const warmSnap = await evalJs<{ loadState: string; hasSkel: boolean; itemCount: number }>(`(() => {
      document.querySelector('#tb-tabs [data-tab-id="pipeline"]').click();
      return {
        loadState: document.querySelector('.tp-root')?.dataset.loadState ?? '',
        hasSkel: Boolean(document.querySelector('[data-part="pipeline-skeleton"]')),
        itemCount: document.querySelectorAll('[data-pipeline-item]').length,
      };
    })()`);
    assert.equal(warmSnap.loadState, 'content', 'frame-0 warm SWR content');
    assert.equal(warmSnap.hasSkel, false, 'zero warm skeleton flash');
    assert.ok(warmSnap.itemCount >= 3);
    await new Promise((r) => setTimeout(r, 180));
    assert.equal(await evalJs<boolean>(`Boolean(document.querySelector('[data-part="pipeline-skeleton"]'))`), false);
    releasePipeGet?.();
    await waitFor(`true`, 'tick');
    await new Promise((r) => setTimeout(r, 100));
    assert.ok(pipeGets.some((g) => g.status === 304 && g.inm?.startsWith('W/"')), `expected 304 in ${JSON.stringify(pipeGets)}`);

    // 3. Optimistic 0 ms working toast morphs in place + Undo, and rollback on failure.
    holdNextControl = true;
    await evalJs(`window.__toggleIc = document.querySelector('[data-lane-slot="breaker-toggle"] > imp-icon')`);
    await clickTrusted('.tp-lane-actions [data-lane-cmd="pause_dispatch"]');
    const optSnap = await evalJs<{ tone: string; text: string; ariaLabel: string; title: string; busy: string | null; sameIcon: boolean; toastText: string }>(`(() => {
      const t = document.querySelector('imp-toast');
      const b = document.querySelector('[data-lane-slot="breaker-toggle"]');
      window.__wt = t;
      return {
        tone: document.querySelector('[data-stage="queued"]').dataset.tone,
        text: b.textContent.trim(),
        ariaLabel: b.getAttribute('aria-label') ?? '',
        title: b.title,
        busy: b.getAttribute('aria-busy'),
        sameIcon: Boolean(window.__toggleIc) && b.querySelector(':scope > imp-icon') === window.__toggleIc,
        toastText: t?.textContent ?? '',
      };
    })()`);
    assert.equal(optSnap.tone, 'warn');
    assert.equal(optSnap.text, 'Pausing\u2026', 'busy lane button shows explicit busy label');
    assert.match(optSnap.ariaLabel, /Pausing dispatch/);
    assert.match(optSnap.title, /Pausing dispatch/);
    assert.equal(optSnap.busy, 'true');
    assert.equal(optSnap.sameIcon, true, 'busy state reuses existing <imp-icon>');
    assert.match(optSnap.toastText, /Pausing dispatch/);
    releaseControl?.();
    // tasks_pipeline clears busyKey before awaiting loadPipeline() and settles the toast afterward.
    await waitFor(`document.querySelector('[data-lane-slot="breaker-toggle"]')?.dataset.laneCmd === 'resume_dispatch' && !document.querySelector('[data-lane-slot="breaker-toggle"]')?.disabled && Boolean(window.__wt?.textContent?.includes('Dispatch paused'))`, 'paused settled');
    const settled = await evalJs<{ sameToast: boolean; text: string; icon: string; sameIcon: boolean }>(`(() => {
      const ic = document.querySelector('[data-lane-slot="breaker-toggle"] > imp-icon');
      return {
        sameToast: Boolean(window.__wt && window.__wt.isConnected),
        text: window.__wt?.textContent ?? '',
        icon: ic?.getAttribute('name') ?? '',
        sameIcon: Boolean(ic) && ic === window.__toggleIc,
      };
    })()`);
    assert.equal(settled.sameToast, true, 'working toast morphed in place');
    assert.equal(settled.icon, 'play');
    assert.equal(settled.sameIcon, true, 'pause->resume reuses existing <imp-icon>');
    assert.match(settled.text, /Dispatch paused/);
    assert.match(settled.text, /Resume dispatch/);

    failNextControl = true;
    await clickTrusted('.tp-lane-actions [data-lane-cmd="resume_dispatch"]');
    await waitFor(`!document.querySelector('[data-lane-slot="breaker-toggle"]')?.disabled && document.body.textContent.includes('Simulated control failure')`, 'rollback error toast');
    assert.equal(await evalJs<string>(`document.querySelector('[data-lane-slot="breaker-toggle"]').dataset.laneCmd`), 'resume_dispatch');

    // 4. Trends & Dwell windows (6h, 4d, 7d, 24h) + stage filter + item -> tasks.detail preserving params + Escape clear.
    for (const [w, expected] of [['6h', '6h · In Review median 6m'], ['4d', '4d · In Review median 24m'], ['7d', '7d · In Review median 42m']] as const) {
      await clickTrusted(`.tp-toolbar [data-window="${w}"]`);
      await waitFor(`document.querySelector('[data-section="trends"]')?.textContent?.includes(${JSON.stringify(expected)})`, `window ${w}`);
    }
    await clickTrusted('[data-stage-filter="approved"]');
    await waitFor(`document.querySelectorAll('[data-pipeline-item]').length === 1`, 'filtered to approved');
    await clickTrusted('[data-pipeline-item="task-3"]');
    await waitFor(`!document.querySelector('#pane-task-detail').hidden && document.querySelector('#pane-task-detail').textContent.includes('Approved item')`, 'tasks.detail opened');
    const detailParams = await evalJs<Record<string, string>>(`window.__tp.getParams()`);
    assert.equal(detailParams['tab'], 'pipeline');
    assert.equal(detailParams['window'], '7d');
    assert.equal(detailParams['stage'], 'approved');
    assert.equal(detailParams['task'], 'task-3');
    // Close detail, then Escape clears stage filter.
    await evalJs(`window.__tp.navigate({ task: '' }, { replace: true })`);
    await waitFor(`document.querySelector('#pane-task-detail').hidden === true`, 'detail closed');
    await evalJs(`document.querySelector('.tp-root').focus?.(); document.activeElement?.blur?.()`);
    await pressKey('Escape', 'Escape');
    await waitFor(`!window.__tp.getParams().stage && document.querySelectorAll('[data-pipeline-item]').length === 4`, 'Escape cleared stage');
    // Search filtering via PageSearchSource + Escape clear.
    await evalJs(`window.__tp.findSearch().applyFilter('Working')`);
    await waitFor(`document.querySelectorAll('[data-pipeline-item]').length === 1 && Boolean(document.querySelector('[data-pipeline-item="task-2"]'))`, 'search filtered');
    await pressKey('Escape', 'Escape');
    await waitFor(`!window.__tp.getParams().q && document.querySelectorAll('[data-pipeline-item]').length === 4`, 'Escape cleared search');

    // 5. preserveDom SSE stability (same node refs across live delta refresh).
    await evalJs(`(() => {
      window.__refs = {
        tile: document.querySelector('[data-stage="queued"]'),
        laneBtn: document.querySelector('[data-lane-slot="submit-kick"]'),
        laneIcon: document.querySelector('[data-lane-slot="submit-kick"] > imp-icon'),
        row: document.querySelector('[data-pipeline-item="task-1"]'),
      };
      window.__refs.laneBtn?.focus({ preventScroll: true });
      window.__tp.resetCls();
    })()`);
    liveTitleSuffix = ' (live)';
    rev += 1;
    await evalJs(`window.__tp.emitDelta({ kind: 'resync', ops: [] })`);
    await waitFor(`document.querySelector('[data-pipeline-item="task-1"]')?.textContent?.includes('Queue item (live)')`, 'SSE live update');
    const sameDom = await evalJs<boolean>(`(() =>
      window.__refs.tile === document.querySelector('[data-stage="queued"]') &&
      window.__refs.laneBtn === document.querySelector('[data-lane-slot="submit-kick"]') &&
      Boolean(window.__refs.laneIcon) &&
      window.__refs.laneIcon === document.querySelector('[data-lane-slot="submit-kick"] > imp-icon') &&
      document.activeElement === window.__refs.laneBtn &&
      window.__refs.row === document.querySelector('[data-pipeline-item="task-1"]')
    )()`);
    assert.equal(sameDom, true, 'preserveDom keeps stage, lane button, imp-icon, focus, and item row elements');
    const sseCls = await evalJs<number>(`window.__tp.getCls()`);
    assert.ok(sseCls <= 0.01, `SSE CLS ${sseCls} > 0.01`);

    // 6. Unhealthy mode reload: semantic warn/danger cues, lane:train alias, confirm-gated Reset…, reason-confirmed Override….
    resetState('unhealthy');
    controls = [];
    await send('Page.navigate', { url: `${origin}/?view=tasks&tab=pipeline&focus=lane:train` });
    await waitFor(`document.querySelector('.tp-root')?.dataset.loadState === 'content' && document.querySelector('.tp-lane-drawer')?.dataset.state === 'open'`, 'unhealthy + lane:train drawer');
    const badSnap = await evalJs<{
      tones: string[]; flags: string[]; warnRadius: string; dangerTransform: string;
      firstSec: string | null; drawerTitle: string;
    }>(`(() => {
      const tiles = [...document.querySelectorAll('.tp-stage-tile')];
      const wDot = document.querySelector('[data-stage="approved"] .tp-dot');
      const dDot = document.querySelector('[data-stage="queued"] .tp-dot');
      const body = document.querySelector('.tp-lane-drawer .tp-drawer-body');
      const firstAfterActs = body.querySelector('.tp-drawer-actions')?.nextElementSibling;
      return {
        tones: tiles.map((t) => t.dataset.tone),
        flags: tiles.map((t) => t.querySelector('.tp-stage-reason').textContent),
        warnRadius: getComputedStyle(wDot).borderRadius,
        dangerTransform: getComputedStyle(dDot).transform,
        firstSec: firstAfterActs?.dataset?.laneSection ?? null,
        drawerTitle: document.querySelector('.tp-lane-drawer .imp-drawer-title').textContent,
      };
    })()`);
    assert.deepEqual(badSnap.tones, ['danger', 'neutral', 'warn', 'danger', 'neutral']);
    assert.equal(badSnap.flags[0], 'Breaker');
    assert.equal(badSnap.flags[2], 'Paused');
    assert.equal(badSnap.flags[3], 'Blocked @777');
    assert.equal(badSnap.warnRadius, '2px', 'warn non-color square cue');
    assert.notEqual(badSnap.dangerTransform, 'none', 'danger non-color diamond cue');
    assert.equal(badSnap.drawerTitle, 'Submit Lane');
    assert.equal(badSnap.firstSec, 'batch-history', 'lane:train places Batch History first');
    await clickTrusted('.tp-lane-drawer .imp-drawer-close');
    await waitFor(`document.querySelector('.tp-lane-drawer')?.dataset.state === 'closed'`, 'drawer closed');

    // Confirm-gated Reset… (cancel first, then confirm with trusted click).
    await clickTrusted('.tp-lane-actions [data-lane-cmd="reset_breaker"]');
    await waitFor(`Boolean(document.querySelector('imp-confirm-gate [data-part="cancel"]'))`, 'reset confirm gate');
    await clickTrusted('imp-confirm-gate [data-part="cancel"]');
    await waitFor(`!document.querySelector('imp-confirm-gate')`, 'reset gate cancelled');
    assert.equal(controls.length, 0);
    await clickTrusted('.tp-lane-actions [data-lane-cmd="reset_breaker"]');
    await waitFor(`document.querySelector('imp-confirm-gate [data-part="confirm"]')?.disabled === false`, 'reset confirm enabled');
    await clickTrusted('imp-confirm-gate [data-part="confirm"]');
    await waitFor(`document.querySelector('[data-stage="queued"]')?.dataset.tone === 'neutral'`, 'breaker reset');
    assert.equal(controls[0]?.['action'], 'reset_breaker');
    assert.equal(controls[0]?.['confirmed'], true);
    assert.equal(controls[0]?.['unpark_canary_tasks'], true);

    // Reason-confirmed Override… on Promote.
    await clickTrusted('.tp-lane-actions [data-lane-cmd="override_promote"]');
    await waitFor(`document.querySelector('.tp-lane-drawer')?.dataset.state === 'open' && Boolean(document.querySelector('.tp-lane-drawer [data-lane-input="override-reason"]'))`, 'override input');
    assert.equal(await evalJs<boolean>(`document.querySelector('[data-lane-action="confirm_override_promote"]').disabled`), true);
    await evalJs(`(() => {
      const inp = document.querySelector('.tp-lane-drawer [data-lane-input="override-reason"]');
      inp.value = 'transient flake verified';
      inp.dispatchEvent(new Event('input', { bubbles: true }));
    })()`);
    assert.equal(await evalJs<boolean>(`document.querySelector('[data-lane-action="confirm_override_promote"]').disabled`), false);
    await clickTrusted('[data-lane-action="confirm_override_promote"]');
    await waitFor(`document.querySelector('imp-confirm-gate [data-part="confirm"]')?.disabled === false`, 'override confirm gate');
    await clickTrusted('imp-confirm-gate [data-part="confirm"]');
    await waitFor(`document.querySelector('[data-stage="promoting"]')?.dataset.tone === 'neutral'`, 'culprit overridden');
    const ovReq = controls.find((c) => c['action'] === 'kick_train');
    assert.ok(ovReq);
    assert.equal(ovReq['lane'], 'promote');
    assert.equal(ovReq['override_culprit_rev'], 777);
    assert.equal(ovReq['reason'], 'transient flake verified');
    assert.equal(ovReq['confirmed'], true);
    await evalJs(`document.querySelectorAll('imp-toast').forEach((t) => t.dismiss())`);
    await clickTrusted('.tp-lane-drawer .imp-drawer-close');
    await waitFor(`document.querySelector('.tp-lane-drawer')?.dataset.state === 'closed'`, 'promote drawer closed');

    // 7. 5-viewport geometry (LTR & RTL), 0px overflow, row density, 1:1 alignment, >= 44px non-overlapping hit boxes, CLS <= 0.01.
    const shotDir = process.env['IMP_TASKS_PIPELINE_SCREENSHOT_DIR'] ?? '';
    if (shotDir) mkdirSync(shotDir, { recursive: true });
    const viewports = [
      { w: 375, h: 812, mobile: true },
      { w: 443, h: 862, mobile: true },
      { w: 1024, h: 768, mobile: false },
      { w: 1440, h: 900, mobile: false },
      { w: 1680, h: 1822, mobile: false },
    ];
    for (const vp of viewports) {
      await send('Emulation.setDeviceMetricsOverride', { width: vp.w, height: vp.h, deviceScaleFactor: vp.mobile && shotDir ? 2 : 1, mobile: vp.mobile });
      await send('Emulation.setTouchEmulationEnabled', vp.mobile ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
      for (const dir of ['ltr', 'rtl'] as const) {
        await evalJs(`document.documentElement.dir = ${JSON.stringify(dir)}; new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
        await evalJs(`window.__tp.resetCls()`);
        await new Promise((r) => setTimeout(r, 80));
        const g = await evalJs<{
          docOverflow: number; scrollOverflow: number; rootOverflow: number; barOverflow: number;
          maxRowH: number; coarse: boolean; smallHits: string[];
          maxAlignErr: number; tops: number[]; lefts: number[]; rights: number[];
          overlaps: number; clipped: string[]; badIcons: string[]; minFont: number;
          cycleName: string; cycleVal: string; nameTopSkew: number; cls: number;
        }>(`(() => {
          const sc = document.querySelector('#pane-tasks .imp-tasks-scroll');
          const root = document.querySelector('.tp-root');
          const bar = root.querySelector('.tp-lane-bar');
          const rows = [...document.querySelectorAll('.tp-item-row')];
          const maxRowH = Math.max(0, ...rows.map((r) => r.getBoundingClientRect().height));
          const coarse = matchMedia('(any-pointer: coarse)').matches;
          const smallHits = [];
          if (coarse) {
            for (const b of root.querySelectorAll('button')) {
              const r = b.getBoundingClientRect();
              if (r.width === 0 || r.height === 0) continue;
              if (r.width < 43.5 || r.height < 43.5) {
                smallHits.push((b.dataset.laneCmd || b.dataset.window || b.className) + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
              }
            }
          }
          const tiles = [...document.querySelectorAll('.tp-stage-tile')];
          const lanes = [...document.querySelectorAll('.tp-lane-cell')];
          let maxAlignErr = 0;
          const tops = [], lefts = [], rights = [];
          for (let i = 0; i < lanes.length; i++) {
            const cr = lanes[i].getBoundingClientRect();
            const sr = tiles[i].getBoundingClientRect();
            tops.push(Math.round(cr.top));
            lefts.push(cr.left);
            rights.push(cr.right);
            maxAlignErr = Math.max(maxAlignErr, Math.abs(cr.left - sr.left), Math.abs(cr.width - sr.width));
          }
          const laneBtns = [...bar.querySelectorAll('button')].filter((b) => {
            const r = b.getBoundingClientRect();
            return r.width > 0 && r.height > 0;
          });
          let overlaps = 0;
          for (let i = 0; i < laneBtns.length; i++) {
            const a = laneBtns[i].getBoundingClientRect();
            for (let j = i + 1; j < laneBtns.length; j++) {
              const b = laneBtns[j].getBoundingClientRect();
              if (Math.min(a.right, b.right) - Math.max(a.left, b.left) > 0.5 &&
                  Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) > 0.5) overlaps++;
            }
          }
          const clipped = [], badIcons = [];
          for (const b of bar.querySelectorAll('.tp-lane-btn')) {
            const r = b.getBoundingClientRect();
            const cr = b.closest('.tp-lane-cell').getBoundingClientRect();
            const id = b.dataset.laneCmd || 'btn';
            if (r.left < cr.left - 0.5 || r.right > cr.right + 0.5 || r.top < cr.top - 0.5 || r.bottom > cr.bottom + 0.5) {
              clipped.push(id);
            }
            const ic = b.querySelector(':scope > imp-icon');
            const lbl = b.querySelector(':scope > .tp-lane-btn-label');
            const cardW = b.closest('.tp-pipeline-card')?.getBoundingClientRect().width ?? 0;
            const remPx = parseFloat(getComputedStyle(document.documentElement).fontSize) || 16;
            const wantLblVis = cardW > 44 * remPx + 2;
            const lblVis = Boolean(lbl && getComputedStyle(lbl).display !== 'none');
            const svg = ic?.querySelector('svg');
            const paths = svg ? svg.querySelectorAll('path').length : 0;
            if (!ic || !lbl || b.children.length !== 2 || !lbl.textContent.trim() ||
                (Math.abs(cardW - 44 * remPx) > 2 && lblVis !== wantLblVis) ||
                ic.getAttribute('size') !== 'sm' || ic.getAttribute('aria-hidden') !== 'true' ||
                ic.hasAttribute('data-missing') || paths < 1 ||
                !(b.getAttribute('aria-label') || '').trim() || !b.title.trim()) {
              badIcons.push(id);
            }
          }
          const names = [...bar.querySelectorAll('.tp-lane-name')];
          const nameTops = names.map((n) => n.getBoundingClientRect().top);
          const minFont = Math.min(...[...bar.querySelectorAll('.tp-lane-name, .tp-lane-val')].map((el) => parseFloat(getComputedStyle(el).fontSize)));
          return {
            docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            scrollOverflow: sc ? sc.scrollWidth - sc.clientWidth : 0,
            rootOverflow: root.scrollWidth - root.clientWidth,
            barOverflow: bar.scrollWidth - bar.clientWidth,
            maxRowH, coarse, smallHits, maxAlignErr, tops, lefts, rights,
            overlaps, clipped, badIcons, minFont,
            cycleName: bar.querySelector('.tp-cycle-pill .tp-lane-name')?.textContent?.trim() ?? '',
            cycleVal: bar.querySelector('.tp-cycle-pill .tp-lane-val')?.textContent?.trim() ?? '',
            nameTopSkew: Number((Math.max(...nameTops) - Math.min(...nameTops)).toFixed(2)),
            cls: window.__tp.getCls(),
          };
        })()`);
        const tag = `${vp.w}x${vp.h}/${dir}`;
        assert.ok(g.docOverflow <= 0, `${tag} docOverflow=${g.docOverflow}`);
        assert.ok(g.scrollOverflow <= 0, `${tag} scrollOverflow=${g.scrollOverflow}`);
        assert.ok(g.rootOverflow <= 0, `${tag} rootOverflow=${g.rootOverflow}`);
        assert.ok(g.barOverflow <= 0, `${tag} barOverflow=${g.barOverflow}`);
        assert.ok(g.maxRowH <= (vp.mobile ? 56 : 40), `${tag} maxRowH=${g.maxRowH}`);
        assert.equal(new Set(g.tops).size, 1, `${tag} all 5 lanes share one row (tops=${g.tops.join(',')})`);
        assert.ok(g.maxAlignErr <= 1, `${tag} 1:1 lane align err=${g.maxAlignErr}`);
        for (let i = 1; i < 5; i++) {
          if (dir === 'ltr') assert.ok(g.lefts[i]! > g.lefts[i - 1]!, `${tag} monotonic LTR order`);
          else assert.ok(g.rights[i]! < g.rights[i - 1]!, `${tag} mirrored RTL order`);
        }
        assert.equal(g.overlaps, 0, `${tag} 0px lane hit-box overlap`);
        assert.deepEqual(g.clipped, [], `${tag} unclipped lane action buttons`);
        assert.deepEqual(g.badIcons, [], `${tag} valid labeled <imp-icon> lane buttons`);
        assert.ok(g.minFont >= 11, `${tag} minFont=${g.minFont}`);
        assert.ok(g.nameTopSkew <= 2, `${tag} aligned lane heading baseline (skew=${g.nameTopSkew})`);
        assert.equal(g.cycleName, vp.mobile ? 'Cycle' : 'Cycle (24h)', `${tag} Cycle heading`);
        if (vp.mobile) {
          assert.equal(g.cycleVal, '10m', `${tag} concise mobile Cycle p50`);
          assert.equal(g.coarse, true, `${tag} expected any-pointer: coarse`);
          assert.deepEqual(g.smallHits, [], `${tag} small coarse hit boxes`);
        }
        assert.ok(g.cls <= 0.01, `${tag} CLS=${g.cls}`);
        if (shotDir && ((dir === 'ltr' && (vp.w === 375 || vp.w === 443 || vp.w === 1440)) || (dir === 'rtl' && vp.w === 443))) {
          const cap = await send('Page.captureScreenshot', { format: 'png' }) as { data: string };
          writeFileSync(resolve(shotDir, `tp_${vp.w}_${dir}.png`), Buffer.from(cap.data, 'base64'));
        }
      }
      await evalJs(`document.documentElement.dir = 'ltr'`);
      if (vp.w === 375) {
        await clickTrusted('[data-lane="submit"]');
        await waitFor(`document.querySelector('.tp-lane-sheet')?.dataset.state === 'open' && document.querySelector('.tp-lane-sheet .imp-sheet-title')?.textContent === 'Submit Lane'`, 'mobile lane sheet open');
        await pressKey('Escape', 'Escape');
        await waitFor(`document.querySelector('.tp-lane-sheet')?.dataset.state === 'closed'`, 'mobile lane sheet closed');
      }
    }

    // 8. flywheel-disabled mode: calm unconfigured Submit/Promote, honest '—', 0 404/503.
    resetState('disabled');
    await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await send('Page.navigate', { url: `${origin}/?view=tasks&tab=pipeline` });
    await waitFor(`document.querySelector('.tp-root')?.dataset.loadState === 'content'`, 'disabled loaded');
    const disSnap = await evalJs<{
      fw: string; stages: number; workers: string; submit: string; promote: string; cycle: string;
      breakerDisabled: boolean; trainAllDisabled: boolean;
    }>(`(() => ({
      fw: document.querySelector('.tp-root').dataset.flywheelEnabled,
      stages: document.querySelectorAll('.tp-stage-tile').length,
      workers: document.querySelector('[data-lane-cell="workers"] .tp-lane-val').textContent,
      submit: document.querySelector('[data-lane-cell="submit"] .tp-lane-val').textContent,
      promote: document.querySelector('[data-lane-cell="promote"] .tp-lane-val').textContent,
      cycle: document.querySelector('[data-lane-cell="cycle"] .tp-lane-val').textContent,
      breakerDisabled: document.querySelector('[data-lane-slot="breaker-toggle"]').disabled,
      trainAllDisabled: [...document.querySelectorAll('[data-lane-cell="submit"] .tp-lane-btn, [data-lane-cell="promote"] .tp-lane-btn')].every((b) => b.disabled),
    }))()`);
    assert.equal(disSnap.fw, 'false');
    assert.equal(disSnap.stages, 5);
    assert.equal(disSnap.workers, '1/— · 0 reviewers');
    assert.equal(disSnap.submit, 'Not configured');
    assert.equal(disSnap.promote, 'Not configured');
    assert.equal(disSnap.cycle, '—');
    assert.equal(disSnap.breakerDisabled, false);
    assert.equal(disSnap.trainAllDisabled, true);

    // 9. <= 100 ms sign-out wipe clears cache & DOM and does not re-fetch while auth_required.
    const getsBeforeWipe = pipeGets.length;
    const wipe = await evalJs<{ hadCache: boolean; elapsed: number; afterCache: boolean; items: number; mainHidden: boolean; leaked: boolean }>(`(() => {
      const hadCache = Boolean(window.__tp.peekPipeline('24h'));
      const t0 = performance.now();
      window.__tp.setSync({ phase: 'paused_auth', authRequired: true });
      const elapsed = performance.now() - t0;
      const root = document.querySelector('.tp-root');
      return {
        hadCache,
        elapsed,
        afterCache: Boolean(window.__tp.peekPipeline('24h')),
        items: root.querySelectorAll('[data-pipeline-item]').length,
        mainHidden: root.querySelector('.tp-main').hidden,
        leaked: root.textContent.includes('Queue item'),
      };
    })()`);
    assert.equal(wipe.hadCache, true);
    assert.ok(wipe.elapsed <= 100, `sign-out wipe took ${wipe.elapsed}ms`);
    assert.equal(wipe.afterCache, false);
    assert.equal(wipe.items, 0);
    assert.equal(wipe.mainHidden, true);
    assert.equal(wipe.leaked, false);
    await new Promise((r) => setTimeout(r, 150));
    assert.equal(pipeGets.length, getsBeforeWipe, 'no refetch while auth_required');

    assert.deepEqual(badHttp, [], 'zero 404/503 HTTP responses');
    assert.deepEqual(errors, [], 'zero uncaught page errors');
  });

  it('keeps dense mobile/desktop layout compact, aligned, accessible, and interaction-complete', async () => {
    const shotDir = process.env['IMP_TASKS_PIPELINE_SCREENSHOT_DIR'] ?? '';
    if (shotDir) mkdirSync(shotDir, { recursive: true });
    resetState('dense');
    await send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
    await send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });

    // Loading skeleton parity on cold mobile fetch.
    holdNextPipeGet = true;
    await send('Page.navigate', { url: `${origin}/?view=tasks&tab=pipeline` });
    await waitFor(`document.querySelector('.tp-root')?.dataset.loadState === 'skeleton'`, 'cold skeleton');
    const skel = await evalJs<{ band: number; trends: number }>(`(() => ({
      band: Math.round(document.querySelector('.tp-skel-wrap > [data-slot="band"]').getBoundingClientRect().height),
      trends: Math.round(document.querySelector('.tp-skel-wrap > [data-slot="trends"]').getBoundingClientRect().height),
    }))()`);
    releasePipeGet?.();
    await waitFor(`document.querySelector('.tp-root')?.dataset.loadState === 'content'`, 'dense loaded');
    await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);

    const probeCompact = () => evalJs<{
      font: string; tbH: number; tbMidSkew: number; tbFlushErr: number; tbPainted: number[];
      pipeH: number; stageH: number; laneH: number; trendsH: number; trendsTag: string; trendsOpen: boolean;
      trendsText: string; submitRowCount: number; promoteRowCount: number; reasonVisible: boolean;
      dotVisible: boolean; trunc: string[]; tabRowCount: number; tabFlushErr: number; tabBorder: number;
      codeCount: number; nestedLinks: number; badgeEndSkew: number; allOverlaps: number;
      smallHits: string[]; maxAlignErr: number; overflow: number; tabular: boolean;
      badgeHeights: number[]; cycleSub: string;
    }>(`(() => {
      const root = document.querySelector('.tp-root');
      const sc = document.querySelector('#pane-tasks .imp-tasks-scroll');
      const tb = root.querySelector('.tp-toolbar');
      const card = root.querySelector('.tp-pipeline-card');
      const tbBtns = [...tb.querySelectorAll('button')].filter((b) => !b.closest('[hidden]') && b.getBoundingClientRect().width > 0);
      const mids = tbBtns.map((b) => { const r = b.getBoundingClientRect(); return r.top + r.height / 2; });
      const paintedH = (b) => {
        const r = b.getBoundingClientRect(), cs = getComputedStyle(b);
        return cs.backgroundClip === 'padding-box'
          ? Math.round(r.height - parseFloat(cs.borderTopWidth) - parseFloat(cs.borderBottomWidth))
          : Math.round(r.height);
      };
      const cr = card.getBoundingClientRect();
      const tbLeft = Math.min(...tbBtns.map((b) => b.getBoundingClientRect().left));
      const tbRight = Math.max(...tbBtns.map((b) => b.getBoundingClientRect().right));
      const rowCnt = (sel) => new Set([...root.querySelectorAll(sel)].map((e) => Math.round(e.getBoundingClientRect().top))).size;
      const trunc = [...root.querySelectorAll('.tp-stage-label, .tp-lane-name, .tp-lane-val')]
        .filter((e) => e.clientWidth > 0 && e.scrollWidth > e.clientWidth + 1)
        .map((e) => e.textContent.trim() + ':' + e.scrollWidth + '>' + e.clientWidth);
      const ic = root.querySelector('.tp-items-card').getBoundingClientRect();
      const tabs = root.querySelector('.tp-items-tabs');
      const tr = tabs.getBoundingClientRect();
      const tcs = getComputedStyle(tabs);
      const rtl = getComputedStyle(root).direction === 'rtl';
      const ends = [...root.querySelectorAll('.tp-item-stage')].map((e) => rtl ? e.getBoundingClientRect().left : e.getBoundingClientRect().right);
      const visBtns = [...root.querySelectorAll('button')].filter((b) => {
        if (b.closest('[hidden], .tp-lane-drawer, .tp-lane-sheet')) return false;
        const r = b.getBoundingClientRect();
        return r.width > 0 && r.height > 0;
      });
      let allOverlaps = 0;
      const smallHits = [];
      const coarse = matchMedia('(any-pointer: coarse)').matches;
      for (let i = 0; i < visBtns.length; i++) {
        const a = visBtns[i].getBoundingClientRect();
        if (coarse && (a.width < 43.5 || a.height < 43.5)) {
          smallHits.push((visBtns[i].className || visBtns[i].textContent.trim()) + ':' + Math.round(a.width) + 'x' + Math.round(a.height));
        }
        for (let j = i + 1; j < visBtns.length; j++) {
          const b = visBtns[j].getBoundingClientRect();
          if (Math.min(a.right, b.right) - Math.max(a.left, b.left) > 0.5 &&
              Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) > 0.5) allOverlaps++;
        }
      }
      const tiles = [...root.querySelectorAll('.tp-stage-tile')];
      const lanes = [...root.querySelectorAll('.tp-lane-cell')];
      let maxAlignErr = 0;
      for (let i = 0; i < 5; i++) {
        const sr = tiles[i].getBoundingClientRect(), lr = lanes[i].getBoundingClientRect();
        maxAlignErr = Math.max(maxAlignErr, Math.abs(sr.left - lr.left), Math.abs(sr.width - lr.width));
      }
      const trends = root.querySelector('[data-section="trends"]');
      return {
        font: getComputedStyle(root).fontFamily,
        tbH: Math.round(tb.getBoundingClientRect().height),
        tbMidSkew: Math.max(...mids) - Math.min(...mids),
        tbFlushErr: Math.max(Math.abs(tbLeft - cr.left), Math.abs(tbRight - cr.right)),
        tbPainted: tbBtns.map(paintedH),
        pipeH: Math.round(cr.height),
        stageH: Math.round(root.querySelector('.tp-stage-grid').getBoundingClientRect().height),
        laneH: Math.round(root.querySelector('.tp-lane-bar').getBoundingClientRect().height),
        trendsH: Math.round(trends.getBoundingClientRect().height),
        trendsTag: trends.tagName,
        trendsOpen: trends.hasAttribute('open'),
        trendsText: trends.querySelector('[data-part="header"]')?.textContent ?? trends.textContent ?? '',
        submitRowCount: rowCnt('[data-lane-cell="submit"] .tp-lane-btn'),
        promoteRowCount: rowCnt('[data-lane-cell="promote"] .tp-lane-btn'),
        reasonVisible: getComputedStyle(root.querySelector('[data-stage="queued"] .tp-stage-reason')).display !== 'none',
        dotVisible: root.querySelector('[data-stage="queued"] .tp-dot').getBoundingClientRect().width > 0,
        trunc,
        tabRowCount: rowCnt('.tp-items-tabs [role="tab"]'),
        tabFlushErr: Math.max(Math.abs(tr.left - (ic.left + 1)), Math.abs(tr.right - (ic.right - 1))),
        tabBorder: parseFloat(tcs.borderTopWidth) + parseFloat(tcs.borderLeftWidth) + parseFloat(tcs.borderRightWidth),
        codeCount: root.querySelectorAll('.tp-item-title code').length,
        nestedLinks: root.querySelectorAll('.tp-item-row a').length,
        badgeEndSkew: ends.length ? Math.max(...ends) - Math.min(...ends) : 0,
        allOverlaps,
        smallHits,
        maxAlignErr,
        overflow: Math.max(document.documentElement.scrollWidth - document.documentElement.clientWidth, sc.scrollWidth - sc.clientWidth, root.scrollWidth - root.clientWidth),
        tabular: getComputedStyle(root.querySelector('.tp-stage-count')).fontVariantNumeric.includes('tabular-nums'),
        badgeHeights: [...root.querySelectorAll('.tp-count, .tp-item-pri, .tp-item-stage')].map((e) => Math.round(e.getBoundingClientRect().height)),
        cycleSub: root.querySelector('.tp-cycle-sub')?.textContent?.trim() ?? '',
      };
    })()`);

    const c443 = await probeCompact();
    assert.match(c443.font, /monospace/i, 'terminal-one-dark monospace loaded');
    assert.ok(Math.abs(skel.band - c443.pipeH) <= 2, `skeleton band ${skel.band} vs pipe ${c443.pipeH}`);
    assert.ok(Math.abs(skel.trends - c443.trendsH) <= 2, `skeleton trends ${skel.trends} vs trends ${c443.trendsH}`);
    assert.equal(c443.trendsTag, 'IMP-SECTION');
    assert.equal(c443.trendsOpen, false, 'Trends & Dwell collapsed by default');
    assert.match(c443.trendsText, /24h · 7 items in Working \(oldest 56m\)/);
    assert.doesNotMatch(c443.trendsText, /item\(s\)/);
    assert.equal(c443.codeCount, 2, 'inline markdown backticks rendered as <code>');
    assert.equal(c443.nestedLinks, 0, 'zero nested <a> inside item row button');
    assert.equal(c443.tabular, true);
    assert.match(c443.cycleSub, /p90\s+8h 37m/);

    const densityCdp = { eval: evalJs, send };
    for (const vp of [
      { w: 375, h: 812, mobile: true },
      { w: 443, h: 862, mobile: true },
      { w: 1024, h: 768, mobile: false },
      { w: 1440, h: 900, mobile: false },
    ]) {
      await send('Emulation.setDeviceMetricsOverride', { width: vp.w, height: vp.h, deviceScaleFactor: vp.mobile ? 2 : 1, mobile: vp.mobile });
      await send('Emulation.setTouchEmulationEnabled', vp.mobile ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
      await evalJs(`window.__tp.setTheme({ theme: 'terminal-one-dark', scheme: 'dark', density: 1, textScale: 1 }); document.documentElement.dir = 'ltr'; document.querySelector('imp-section.tp-trends-card').open = false; new Promise((r) => setTimeout(() => requestAnimationFrame(r), 80))`);
      const c = await probeCompact();
      const tag = `dense@${vp.w}`;
      assert.ok(c.overflow <= 0, `${tag} overflow=${c.overflow}`);
      assert.ok(c.tbMidSkew <= 2, `${tag} single-row toolbar skew=${c.tbMidSkew}`);
      assert.ok(c.tbFlushErr <= 4, `${tag} toolbar flush err=${c.tbFlushErr}`);
      assert.equal(c.submitRowCount, 1, `${tag} Submit actions side-by-side`);
      assert.equal(c.promoteRowCount, 1, `${tag} Promote actions side-by-side`);
      assert.equal(c.tabRowCount, 1, `${tag} single-row item tabs`);
      assert.ok(c.badgeEndSkew <= 1, `${tag} aligned trailing badges skew=${c.badgeEndSkew}`);
      assert.ok(c.badgeHeights.every((h) => h >= 20 && h <= 24), `${tag} badges=${c.badgeHeights.join(',')}`);
      assert.equal(c.allOverlaps, 0, `${tag} 0 hit-box overlaps`);
      assert.deepEqual(c.smallHits, [], `${tag} >=44px coarse hits`);
      assert.ok(c.maxAlignErr <= 1, `${tag} 1:1 align err=${c.maxAlignErr}`);
      assert.deepEqual(c.trunc, [], `${tag} zero truncated stage/lane labels`);
      if (vp.mobile) {
        assert.ok(c.tbH <= 46, `${tag} toolbar height=${c.tbH}`);
        assert.ok(c.tbPainted.every((h) => h >= 28 && h <= 34), `${tag} painted toolbar=${c.tbPainted.join(',')}`);
        assert.ok(Math.max(...c.tbPainted) - Math.min(...c.tbPainted) <= 2, `${tag} uniform toolbar painted=${c.tbPainted.join(',')}`);
        assert.ok(c.laneH <= 90, `${tag} compact 1-row lane bar=${c.laneH}`);
        assert.ok(c.stageH <= 56, `${tag} compact stage strip=${c.stageH}`);
        assert.equal(c.reasonVisible, false, `${tag} mark-only stage flag on mobile`);
        assert.equal(c.dotVisible, true, `${tag} non-color stage dot visible`);
        assert.ok(c.tabFlushErr <= 1, `${tag} flush item tabs err=${c.tabFlushErr}`);
        assert.equal(c.tabBorder, 0, `${tag} zero nested item-tab box border`);
      } else {
        assert.equal(c.reasonVisible, true, `${tag} desktop shows stage reason`);
      }

      // Expanded Trends & Dwell: embedded borderless <imp-plot>, canvas-first, 1-row legend, aligned dwell bars.
      await evalJs(`document.querySelector('imp-section.tp-trends-card').open = true; new Promise((r) => setTimeout(() => requestAnimationFrame(() => requestAnimationFrame(r)), 240))`);
      const exp = await evalJs<{
        embedded: boolean; border: number; canvasFirst: boolean; legendRows: number[];
        legendOverflow: number; plotPainted: number[]; plotMinHit: number; plotTopSkew: number; dwellSkew: number;
        dwellHeadH: number; overflow: number;
      }>(`(() => {
        const plots = [...document.querySelectorAll('.tp-trends-card imp-plot')];
        const pBtns = [...document.querySelectorAll('.tp-trends-card imp-plot button')].filter((b) => !b.hidden);
        const painted = pBtns.map((b) => {
          const r = b.getBoundingClientRect(), cs = getComputedStyle(b);
          return cs.backgroundClip === 'padding-box'
            ? Math.round(r.height - parseFloat(cs.borderTopWidth) - parseFloat(cs.borderBottomWidth))
            : Math.round(r.height);
        });
        const tracks = [...document.querySelectorAll('.tp-dwell-track')].map((t) => t.getBoundingClientRect());
        const sc = document.querySelector('#pane-tasks .imp-tasks-scroll');
        return {
          embedded: plots.every((p) => p.hasAttribute('data-embedded')),
          border: Math.max(...plots.map((p) => parseFloat(getComputedStyle(p).borderTopWidth))),
          canvasFirst: plots.every((p) => p.querySelector('.st').getBoundingClientRect().top < p.querySelector('header').getBoundingClientRect().top),
          legendRows: plots.map((p) => new Set([...p.querySelectorAll('header button')].filter((b) => !b.hidden).map((b) => Math.round(b.getBoundingClientRect().top))).size),
          legendOverflow: Math.max(...plots.map((p) => { const h = p.querySelector('header'); return h.scrollWidth - h.clientWidth; })),
          plotPainted: painted,
          plotMinHit: Math.min(...pBtns.flatMap((b) => { const r = b.getBoundingClientRect(); return [r.width, r.height]; })),
          plotTopSkew: Math.abs(plots[0].querySelector('.st').getBoundingClientRect().top - plots[1].querySelector('.st').getBoundingClientRect().top),
          dwellSkew: Math.max(
            Math.max(...tracks.map((t) => t.left)) - Math.min(...tracks.map((t) => t.left)),
            Math.max(...tracks.map((t) => t.width)) - Math.min(...tracks.map((t) => t.width)),
          ),
          dwellHeadH: Math.round(document.querySelector('[data-trend="dwell"] .tp-h3').getBoundingClientRect().height),
          overflow: Math.max(document.documentElement.scrollWidth - document.documentElement.clientWidth, sc.scrollWidth - sc.clientWidth),
        };
      })()`);
      assert.equal(exp.embedded, true, `${tag} data-embedded`);
      assert.equal(exp.border, 0, `${tag} borderless embedded plot`);
      assert.equal(exp.canvasFirst, true, `${tag} canvas above legend`);
      assert.ok(exp.dwellSkew <= 1, `${tag} aligned dwell bars skew=${exp.dwellSkew}`);
      assert.ok(exp.dwellHeadH <= 20, `${tag} single-line dwell heading=${exp.dwellHeadH}`);
      assert.ok(exp.overflow <= 0, `${tag} expanded overflow=${exp.overflow}`);
      if (vp.mobile) {
        assert.deepEqual(exp.legendRows, [1, 1], `${tag} single-row mobile plot legend`);
        assert.ok(exp.plotMinHit >= 43.5, `${tag} plot coarse hit=${exp.plotMinHit}`);
        assert.ok(exp.plotPainted.every((h) => h <= 26), `${tag} plot painted=${exp.plotPainted.join(',')}`);
      } else {
        assert.ok(exp.legendOverflow <= 0, `${tag} unclipped desktop plot legend overflow=${exp.legendOverflow}`);
        assert.ok(exp.legendRows.every((r) => r <= 3), `${tag} compact desktop legend rows=${exp.legendRows.join(',')}`);
      }
      if (vp.w === 1440) assert.ok(exp.plotTopSkew <= 1, `1440 aligned plot canvases skew=${exp.plotTopSkew}`);

      // Density + WCAG AA audit (dark & light at 443 and 1440; dark at 375 and 1024).
      for (const scheme of (vp.w === 443 || vp.w === 1440 ? ['dark', 'light'] : ['dark']) as ReadonlyArray<'dark' | 'light'>) {
        await evalJs(`window.__tp.setTheme({ theme: 'terminal-one-dark', scheme: ${JSON.stringify(scheme)} }); new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
        const rep = await auditLayoutDensity(densityCdp, {
          name: `${tag}-${scheme}`,
          mobile: vp.mobile,
          scopeSelector: '#pane-tasks',
          scrollerSelector: '#pane-tasks .imp-tasks-scroll',
          chromeSelectors: ['#topbar'],
          minContentRatio: vp.mobile ? 0.65 : 0.75,
          rowGroups: [{ label: 'items', selector: '.tp-item-row', maxHeightPx: vp.mobile ? 52 : 40 }],
          badgeSelector: '.tp-count, .tp-item-pri, .tp-item-stage',
          maxBadgeHeightPx: 24,
          checkHitTargets: vp.mobile,
          hitScopeSelector: '.tp-root',
          hitOverlapSelectors: ['.tp-toolbar', '.tp-stage-grid', '.tp-lane-bar', '.tp-items-tabs'],
          checkFontFloor: true,
          checkContrast: true,
          clsMode: 'none',
        });
        assert.equal(rep.ok, true, `${tag}-${scheme} density failures: ${JSON.stringify(rep.failures)}`);
      }
      if (vp.w === 443) {
        await send('Emulation.setEmulatedMedia', { features: [{ name: 'forced-colors', value: 'active' }] });
        const fc = await auditForcedColorsPaddingBox(densityCdp, '.tp-root');
        assert.deepEqual(fc.filter((s) => s.thickOpaqueBorder), [], '0 thick opaque padding-box borders in forced-colors');
        await send('Emulation.setEmulatedMedia', { features: [] });
      }
      if (shotDir && (vp.w === 375 || vp.w === 443 || vp.w === 1440)) {
        await evalJs(`window.__tp.setTheme({ theme: 'terminal-one-dark', scheme: 'dark' }); new Promise((r) => requestAnimationFrame(r))`);
        const cap = await send('Page.captureScreenshot', { format: 'png' }) as { data: string };
        writeFileSync(resolve(shotDir, `tp_dense_${vp.w}_expanded.png`), Buffer.from(cap.data, 'base64'));
      }
    }

    // Filtered single-row toolbar + source filter + gutter parity + 320px fallback + scaling matrix.
    for (const w of [375, 443] as const) {
      await send('Emulation.setDeviceMetricsOverride', { width: w, height: w === 375 ? 812 : 862, deviceScaleFactor: 1, mobile: true });
      await send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
      await evalJs(`window.__tp.setTheme({ theme: 'terminal-one-dark', scheme: 'dark', density: 1, textScale: 1 }); document.documentElement.dir = 'ltr';`);
      await evalJs(`window.__tp.navigate({ scope: 'feedback' }, { replace: true })`);
      await waitFor(`document.querySelectorAll('[data-pipeline-item]').length === 6 && !document.querySelector('[data-action="clear-pipeline-filters"]').hidden`, `source filtered @${w}`);
      const cf = await probeCompact();
      assert.ok(cf.tbH <= 46 && cf.tbMidSkew <= 2 && cf.overflow <= 0 && cf.allOverlaps === 0, `filtered toolbar @${w}: ${JSON.stringify({ tbH: cf.tbH, skew: cf.tbMidSkew, ov: cf.overflow, ol: cf.allOverlaps })}`);
      assert.deepEqual(cf.smallHits, [], `filtered hits @${w}`);
      await clickTrusted('[data-action="clear-pipeline-filters"]');
      await waitFor(`!window.__tp.getParams().scope && document.querySelectorAll('[data-pipeline-item]').length === 12`, `source cleared @${w}`);

      // Gutter parity across Pipeline and Explore.
      const padOf = () => evalJs<string>(`(() => { const cs = getComputedStyle(document.querySelector('#pane-tasks .imp-tasks-scroll')); return cs.paddingInlineStart + '/' + cs.paddingInlineEnd; })()`);
      const pPipe = await padOf();
      await evalJs(`window.__tp.navigate({ tab: 'explore' }, { replace: true })`);
      assert.equal(await padOf(), pPipe, `Explore gutter parity @${w}`);
      await evalJs(`window.__tp.navigate({ tab: 'pipeline' }, { replace: true })`);
      await waitFor(`document.querySelector('.tp-root')?.dataset.loadState === 'content'`, `back to pipeline @${w}`);
    }

    for (const [w, h, mobile] of [[320, 568, true], [375, 812, true], [443, 862, true], [1440, 900, false]] as const) {
      await send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 1, mobile });
      await send('Emulation.setTouchEmulationEnabled', mobile ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
      const presets = w === 320
        ? [[1, 1]] as const
        : [[0.85, 1], [1.15, 1], [1, 1.25]] as const;
      for (const [density, textScale] of presets) {
        for (const dir of ['ltr', 'rtl'] as const) {
          await evalJs(`window.__tp.setTheme({ theme: 'terminal-one-dark', scheme: 'dark', density: ${density}, textScale: ${textScale} }); document.documentElement.dir = ${JSON.stringify(dir)}; new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
          const sc = await probeCompact();
          const st = `${w}/d${density}/t${textScale}/${dir}`;
          assert.ok(sc.overflow <= 0, `${st} overflow=${sc.overflow}`);
          assert.equal(sc.allOverlaps, 0, `${st} overlaps=${sc.allOverlaps}`);
          assert.deepEqual(sc.smallHits, [], `${st} smallHits`);
          assert.ok(sc.maxAlignErr <= 1, `${st} alignErr=${sc.maxAlignErr}`);
          assert.equal(sc.tabRowCount, 1, `${st} tabRowCount=${sc.tabRowCount}`);
        }
      }
    }
    await evalJs(`window.__tp.setTheme({ theme: 'terminal-one-dark', scheme: 'dark', density: 1, textScale: 1 }); document.documentElement.dir = 'ltr';`);

    // Interaction completeness: disclosure, source select, mobile sheet, desktop drawer/KPI, RTL tablist keys, kpi focus restore.
    const trendsTrig = 'imp-section.tp-trends-card [data-part="trigger"]';
    await send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 1, mobile: true });
    await send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
    await evalJs(`document.querySelector('imp-section.tp-trends-card').open = false; new Promise((r) => setTimeout(r, 200))`);
    const disc443 = await auditDisclosureRoundtrip({ send }, { label: 'trends-443-touch', triggerSelector: trendsTrig, modality: 'touch', hitTarget: 'icon', keyboard: true });
    assert.equal(disc443.ok, true, formatRoundtripReport(disc443));
    const sel443 = await auditOverlayRoundtrip({ send }, { label: 'source-select-443-touch', triggerSelector: '.tp-source-select .imp-select-trigger', overlaySelector: '.tp-source-select[open]', modality: 'touch', requireAriaExpanded: true });
    assert.equal(sel443.ok, true, formatRoundtripReport(sel443));
    const sheet443 = await auditOverlayRoundtrip({ send }, { label: 'breaker-sheet-443-touch', triggerSelector: '[data-lane="breaker"]', overlaySelector: '.tp-lane-sheet[open]', closeButtonSelector: '.tp-lane-sheet .imp-sheet-close', modality: 'touch', requireAriaExpanded: true });
    assert.equal(sheet443.ok, true, formatRoundtripReport(sheet443));

    // Paired stage warning notice surfaces inside Breaker sheet on mobile, and kpi:queued restores focus to visible stage button.
    await clickTrusted('[data-lane="breaker"]');
    await waitFor(`document.querySelector('.tp-lane-sheet')?.dataset.state === 'open'`, 'breaker sheet open');
    assert.match(await evalJs<string>(`document.querySelector('.tp-lane-sheet .tp-notice')?.textContent ?? ''`), /over 45m SLA/);
    await pressKey('Escape', 'Escape');
    await waitFor(`document.querySelector('.tp-lane-sheet')?.dataset.state === 'closed'`, 'breaker sheet closed');
    await evalJs(`window.__tp.navigate({ focus: 'kpi:queued' }, { replace: true })`);
    await waitFor(`document.querySelector('.tp-lane-sheet')?.dataset.state === 'open'`, 'kpi:queued sheet open');
    await pressKey('Escape', 'Escape');
    await waitFor(`document.querySelector('.tp-lane-sheet')?.dataset.state === 'closed'`, 'kpi:queued sheet closed');
    assert.equal(await evalJs<string | null>(`document.activeElement?.getAttribute('data-stage-filter') ?? null`), 'queued');

    // Whole-row tap on Trends subtitle toggles disclosure; section=trends auto-expands and respects manual close across SSE.
    await evalJs(`document.querySelector('imp-section.tp-trends-card').open = false; new Promise((r) => setTimeout(r, 150))`);
    await clickTrusted('.tp-trends-sub');
    await waitFor(`document.querySelector('imp-section.tp-trends-card').open === true`, 'subtitle tap opened trends');
    await clickTrusted('.tp-trends-sub');
    await waitFor(`document.querySelector('imp-section.tp-trends-card').open === false`, 'subtitle re-tap closed trends');
    await evalJs(`window.__tp.navigate({ section: 'trends' }, { replace: true })`);
    await waitFor(`document.querySelector('imp-section.tp-trends-card').open === true`, 'section=trends auto-expanded');
    await clickTrusted(trendsTrig);
    await waitFor(`document.querySelector('imp-section.tp-trends-card').open === false`, 'manual close trends');
    rev += 1;
    await evalJs(`window.__tp.emitDelta({ kind: 'resync', ops: [] }); new Promise((r) => setTimeout(r, 250))`);
    assert.equal(await evalJs<boolean>(`document.querySelector('imp-section.tp-trends-card').open`), false, 'SSE keeps manual collapse');

    // RTL-aware tablist arrow navigation (1:1 phase tabs synced to route.stage).
    await evalJs(`document.querySelector('[data-items-tab="all"]').focus()`);
    await pressKey('ArrowRight', 'ArrowRight');
    assert.equal(await evalJs<string | null>(`document.activeElement?.getAttribute('data-items-tab') ?? null`), 'queued');
    assert.equal(await evalJs<string | undefined>(`window.__tp.getParams().stage`), 'queued');
    await evalJs(`document.documentElement.dir = 'rtl'`);
    await pressKey('ArrowRight', 'ArrowRight');
    assert.equal(await evalJs<string | null>(`document.activeElement?.getAttribute('data-items-tab') ?? null`), 'all');
    assert.equal(await evalJs<string | undefined>(`window.__tp.getParams().stage`), undefined);
    await evalJs(`document.documentElement.dir = 'ltr'`);

    // 375 touch + 1440 mouse roundtrips.
    await send('Emulation.setDeviceMetricsOverride', { width: 375, height: 812, deviceScaleFactor: 1, mobile: true });
    const disc375 = await auditDisclosureRoundtrip({ send }, { label: 'trends-375-touch', triggerSelector: trendsTrig, modality: 'touch', hitTarget: 'icon', keyboard: true });
    assert.equal(disc375.ok, true, formatRoundtripReport(disc375));
    await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await send('Emulation.setTouchEmulationEnabled', { enabled: false });
    const disc1440 = await auditDisclosureRoundtrip({ send }, { label: 'trends-1440-mouse', triggerSelector: trendsTrig, modality: 'mouse', hitTarget: 'icon', keyboard: true });
    assert.equal(disc1440.ok, true, formatRoundtripReport(disc1440));
    const drw1440 = await auditOverlayRoundtrip({ send }, { label: 'submit-drawer-1440-mouse', triggerSelector: '[data-lane="submit"]', overlaySelector: '.tp-lane-drawer[open]', closeButtonSelector: '.tp-lane-drawer .imp-drawer-close', modality: 'mouse', requireAriaExpanded: true });
    assert.equal(drw1440.ok, true, formatRoundtripReport(drw1440));
    const kpi1440 = await auditOverlayRoundtrip({ send }, { label: 'kpi-drawer-1440-mouse', triggerSelector: '[data-kpi-explain="queued"]', overlaySelector: '.tp-lane-drawer[open]', closeButtonSelector: '.tp-lane-drawer .imp-drawer-close', modality: 'mouse', requireAriaExpanded: true });
    assert.equal(kpi1440.ok, true, formatRoundtripReport(kpi1440));

    // Sticky headers on Pipeline Items card head and expanded Trends & Dwell <imp-section sticky>.
    await send('Emulation.setDeviceMetricsOverride', { width: 443, height: 520, deviceScaleFactor: 2, mobile: true });
    await clickTrusted('[data-items-tab="all"]');
    await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
    const stickyPipe = await evalJs<{ itemsPos: string; itemsBg: string; itemsStuck: string; trendsOpenPos: string; trendsClosedPos: string; scTop: number; itemsTop: number; maxScroll: number }>(`(async () => {
      const sc = document.querySelector('#pane-tasks .imp-tasks-scroll');
      const itemsHead = document.querySelector('.tp-items-card > .tp-card-head');
      const trends = document.querySelector('imp-section.tp-trends-card');
      const trendsHead = trends.querySelector(':scope > [data-part="header"]');
      trends.open = false;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const trendsClosedPos = getComputedStyle(trendsHead).position;
      const target = Math.min(sc.scrollHeight - sc.clientHeight, Math.round(sc.scrollTop + itemsHead.getBoundingClientRect().top - sc.getBoundingClientRect().top + 140));
      sc.scrollTop = target;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      const ics = getComputedStyle(itemsHead);
      const itemsPos = ics.position, itemsBg = ics.backgroundColor, itemsStuck = itemsHead.dataset.impStickyStuck || '';
      const scTop = sc.getBoundingClientRect().top, itemsTop = itemsHead.getBoundingClientRect().top;
      const maxScroll = sc.scrollHeight - sc.clientHeight;
      trends.open = true;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const trendsOpenPos = getComputedStyle(trendsHead).position;
      trends.open = false;
      sc.scrollTop = 0;
      return { itemsPos, itemsBg, itemsStuck, trendsOpenPos, trendsClosedPos, scTop, itemsTop, maxScroll };
    })()`);
    assert.equal(stickyPipe.itemsPos, 'sticky');
    assert.equal(stickyPipe.itemsStuck, 'true', `stickyPipe=${JSON.stringify(stickyPipe)}`);
    assert.ok(Math.abs(stickyPipe.itemsTop - stickyPipe.scTop) <= 2, `pipeline items top=${stickyPipe.itemsTop} vs scTop=${stickyPipe.scTop}`);
    assert.notEqual(stickyPipe.itemsBg, 'rgba(0, 0, 0, 0)');
    assert.equal(stickyPipe.trendsClosedPos, 'relative');
    assert.equal(stickyPipe.trendsOpenPos, 'sticky');
    await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });

    // Empty, error (+ Retry), and cold offline states.
    resetState('empty');
    failNextPipeGet = true;
    await send('Page.navigate', { url: `${origin}/?view=tasks&tab=pipeline` });
    await waitFor(`document.querySelector('.tp-root')?.dataset.loadState === 'error'`, 'error state');
    await clickTrusted('.tp-state-slot button');
    await waitFor(`document.querySelector('.tp-root')?.dataset.loadState === 'content' && !document.querySelector('.tp-items-empty').hidden`, 'retry -> empty state');
    await evalJs(`window.__tp.setSync({ phase: 'offline' }); window.__tp.navigate({ window: '6h' }, { replace: true })`);
    await waitFor(`document.querySelector('.tp-root')?.dataset.loadState === 'offline'`, 'cold offline state');

    assert.deepEqual(badHttp, [], 'zero 404/503 HTTP responses');
    assert.deepEqual(errors, [], 'zero uncaught page errors');
  });

  it('aligns Pipeline Items tabs, counts, truncation, badges, ordering, and captures PNGs (EC1-EC5)', async () => {
    const shotDir = process.env['IMP_SHOTS_DIR'] || process.env['IMP_TASKS_PIPELINE_SCREENSHOT_DIR'] || '';
    if (shotDir) mkdirSync(shotDir, { recursive: true });

    const capture = async (name: string) => {
      if (!shotDir) return;
      await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
      const cap = await send('Page.captureScreenshot', { format: 'png' }) as { data: string };
      writeFileSync(resolve(shotDir, name), Buffer.from(cap.data, 'base64'));
    };

    // EC1: Deep-linking stage=queued on 7d truncated payload at 443x862 mobile.
    resetState('truncated');
    await send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
    await send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
    await send('Page.navigate', { url: `${origin}/?view=tasks&tab=pipeline&window=7d&stage=queued` });
    await waitFor(`document.querySelector('.tp-root')?.dataset.loadState === 'content'`, 'truncated queued loaded');

    const queuedSnap = await evalJs<{
      chevronSelected: string | null;
      tabSelected: string | null;
      heading: string;
      count: string;
      note: string;
      tabLabels: string[];
      badges: string[];
      overflow: number;
      tabRows: number;
    }>(`(() => {
      const root = document.querySelector('.tp-root');
      const sc = document.querySelector('#pane-tasks .imp-tasks-scroll');
      const tabs = [...root.querySelectorAll('.tp-items-tabs [role="tab"]')];
      return {
        chevronSelected: root.querySelector('.tp-stage-tile[data-selected="true"]')?.dataset.stage ?? null,
        tabSelected: root.querySelector('.tp-items-tabs [aria-selected="true"]')?.dataset.itemsTab ?? null,
        heading: root.querySelector('.tp-items-card .tp-h2')?.textContent?.trim() ?? '',
        count: root.querySelector('.tp-items-card .tp-count')?.textContent?.trim() ?? '',
        note: root.querySelector('[data-part="items-note"]')?.textContent?.trim() ?? '',
        tabLabels: tabs.map((t) => t.textContent.trim()),
        badges: [...root.querySelectorAll('.tp-item-row .tp-item-stage')].map((b) => b.textContent.trim()),
        overflow: Math.max(document.documentElement.scrollWidth - document.documentElement.clientWidth, sc.scrollWidth - sc.clientWidth, root.scrollWidth - root.clientWidth),
        tabRows: new Set(tabs.map((t) => Math.round(t.getBoundingClientRect().top))).size,
      };
    })()`);
    assert.equal(queuedSnap.chevronSelected, 'queued');
    assert.equal(queuedSnap.tabSelected, 'queued');
    assert.equal(queuedSnap.heading, 'Queued');
    assert.equal(queuedSnap.count, '18');
    assert.equal(queuedSnap.note, '11 parked · 7 deps');
    assert.deepEqual(queuedSnap.tabLabels, ['All 831', 'Queued 18', 'In Flight 10', 'Approved 21', 'Promoting 10', 'Landed 772']);
    // First page (12 rows): 11 Parked then 1 Deps (never repeating Queued).
    assert.deepEqual(queuedSnap.badges, [...Array(11).fill('Parked'), 'Deps']);
    assert.equal(queuedSnap.overflow, 0);
    assert.equal(queuedSnap.tabRows, 1);

    await capture('tp_443_terminal_dark_queued.png');

    // EC3: 0 ms optimistic unpark flips Parked -> Ready and updates breakdown immediately.
    await clickTrusted('[data-lane="breaker"]');
    await waitFor(`document.querySelector('.tp-lane-sheet')?.dataset.state === 'open'`, 'breaker sheet open');
    holdNextControl = true;
    await clickTrusted('[data-unpark-task="task-qp-0"]');
    const optUnpark = await evalJs<{ firstId: string | null; firstBadge: string; note: string }>(`(() => {
      const first = document.querySelector('.tp-item-row');
      return {
        firstId: first?.dataset.pipelineItem ?? null,
        firstBadge: first?.querySelector('.tp-item-stage')?.textContent?.trim() ?? '',
        note: document.querySelector('[data-part="items-note"]')?.textContent?.trim() ?? '',
      };
    })()`);
    assert.equal(optUnpark.firstId, 'task-qp-0');
    assert.equal(optUnpark.firstBadge, 'Ready');
    assert.equal(optUnpark.note, '1 ready · 10 parked · 7 deps');
    releaseControl?.();
    await waitFor(`!document.querySelector('[data-unpark-task="task-qp-0"]')`, 'unpark settled');
    await pressKey('Escape', 'Escape');
    await waitFor(`document.querySelector('.tp-lane-sheet')?.dataset.state === 'closed'`, 'breaker sheet closed');

    // Legacy stage aliases normalize into chevron + tab selection (working/in_review -> in_flight, submitted -> promoting).
    await send('Page.navigate', { url: `${origin}/?view=tasks&tab=pipeline&window=7d&stage=submitted` });
    await waitFor(`document.querySelector('.tp-root')?.dataset.loadState === 'content'`, 'submitted alias loaded');
    const promSnap = await evalJs<{
      chevron: string | null; tab: string | null; heading: string; count: string; badges: string[];
    }>(`(() => ({
      chevron: document.querySelector('.tp-stage-tile[data-selected="true"]')?.dataset.stage ?? null,
      tab: document.querySelector('.tp-items-tabs [aria-selected="true"]')?.dataset.itemsTab ?? null,
      heading: document.querySelector('.tp-items-card .tp-h2')?.textContent?.trim() ?? '',
      count: document.querySelector('.tp-items-card .tp-count')?.textContent?.trim() ?? '',
      badges: [...document.querySelectorAll('.tp-item-row .tp-item-stage')].map((b) => b.textContent.trim()),
    }))()`);
    assert.equal(promSnap.chevron, 'promoting');
    assert.equal(promSnap.tab, 'promoting');
    assert.equal(promSnap.heading, 'Promoting');
    assert.equal(promSnap.count, '10');
    assert.ok(promSnap.badges.length === 10 && promSnap.badges.every((b) => b === 'Promoting'), `badges=${promSnap.badges.join(',')}`);

    // Approved tab sorts In batch first and shows breakdown.
    await clickTrusted('[data-stage-filter="approved"]');
    await waitFor(`document.querySelector('.tp-items-card .tp-h2')?.textContent === 'Approved'`, 'approved selected');
    const apprSnap = await evalJs<{ note: string; badges: string[]; tab: string | null }>(`(() => ({
      note: document.querySelector('[data-part="items-note"]')?.textContent?.trim() ?? '',
      badges: [...document.querySelectorAll('.tp-item-row .tp-item-stage')].map((b) => b.textContent.trim()),
      tab: document.querySelector('.tp-items-tabs [aria-selected="true"]')?.dataset.itemsTab ?? null,
    }))()`);
    assert.equal(apprSnap.tab, 'approved');
    assert.equal(apprSnap.note, '5 in batch · 16 waiting');
    assert.deepEqual(apprSnap.badges.slice(0, 6), ['In batch', 'In batch', 'In batch', 'In batch', 'In batch', 'Waiting']);

    // EC2: Truncated Landed shows 772 + latest 190 loaded, active tab scrolls into view, Show more stays bounded to loaded rows.
    await clickTrusted('[data-stage-filter="landed"]');
    await waitFor(`document.querySelector('.tp-items-card .tp-h2')?.textContent === 'Landed'`, 'landed selected');
    const landSnap = await evalJs<{
      count: string; note: string; moreText: string; tabVisible: boolean;
    }>(`(() => {
      const tabs = document.querySelector('.tp-items-tabs');
      const tr = tabs.getBoundingClientRect();
      const lr = tabs.querySelector('[data-items-tab="landed"]').getBoundingClientRect();
      return {
        count: document.querySelector('.tp-items-card .tp-count')?.textContent?.trim() ?? '',
        note: document.querySelector('[data-part="items-note"]')?.textContent?.trim() ?? '',
        moreText: document.querySelector('[data-action="show-more-items"]')?.textContent?.trim() ?? '',
        tabVisible: lr.right <= tr.right + 2 && lr.left >= tr.left - 2,
      };
    })()`);
    assert.equal(landSnap.count, '772');
    assert.equal(landSnap.note, 'latest 190 loaded');
    assert.equal(landSnap.moreText, 'Show more (178)');
    assert.equal(landSnap.tabVisible, true, 'active Landed tab scrolled into view inside .tp-items-tabs');
    await capture('tp_443_terminal_dark_landed.png');

    // Expand all 190 loaded rows: Show more hides while truncation note stays visible.
    await evalJs(`(() => {
      for (let i = 0; i < 20; i++) {
        const b = document.querySelector('[data-action="show-more-items"]');
        if (!b || b.hidden) break;
        b.click();
      }
    })()`);
    const allLoadedLanded = await evalJs<{ rows: number; moreHidden: boolean; note: string }>(`(() => ({
      rows: document.querySelectorAll('.tp-item-row').length,
      moreHidden: document.querySelector('[data-action="show-more-items"]').hidden,
      note: document.querySelector('[data-part="items-note"]')?.textContent?.trim() ?? '',
    }))()`);
    assert.equal(allLoadedLanded.rows, 190);
    assert.equal(allLoadedLanded.moreHidden, true);
    assert.equal(allLoadedLanded.note, 'latest 190 loaded');

    // Clicking All tab resets stage='' (chevron deselected, All 831 + latest 249 loaded).
    await clickTrusted('[data-items-tab="all"]');
    await waitFor(`!window.__tp.getParams().stage && document.querySelector('.tp-items-card .tp-h2')?.textContent === 'Pipeline Items'`, 'All tab reset stage');
    const allSnap = await evalJs<{
      chevronSelected: number; count: string; note: string;
    }>(`(() => ({
      chevronSelected: document.querySelectorAll('.tp-stage-tile[data-selected="true"]').length,
      count: document.querySelector('.tp-items-card .tp-count')?.textContent?.trim() ?? '',
      note: document.querySelector('[data-part="items-note"]')?.textContent?.trim() ?? '',
    }))()`);
    assert.equal(allSnap.chevronSelected, 0);
    assert.equal(allSnap.count, '831');
    assert.equal(allSnap.note, 'latest 249 loaded');
    await capture('tp_443_terminal_dark_all.png');

    // Search q shows exact matched counts summing to All + in latest N cue, matching promoting and submitted.
    await evalJs(`window.__tp.findSearch().applyFilter('promoting')`);
    await waitFor(`document.querySelector('.tp-items-card .tp-count')?.textContent === '10'`, 'search promoting');
    assert.equal(await evalJs<string>(`document.querySelector('[data-part="items-note"]')?.textContent?.trim() ?? ''`), 'in latest 249');
    await evalJs(`window.__tp.findSearch().applyFilter('submitted')`);
    await waitFor(`document.querySelector('.tp-items-card .tp-count')?.textContent === '10'`, 'search submitted');
    await pressKey('Escape', 'Escape');
    await waitFor(`!window.__tp.getParams().q && document.querySelector('.tp-items-card .tp-count')?.textContent === '831'`, 'search cleared');

    // EC1: Clicking a 0-count phase stays on it with phase-named empty state (never bouncing).
    resetState('dense');
    await send('Page.navigate', { url: `${origin}/?view=tasks&tab=pipeline&window=7d` });
    await waitFor(`document.querySelector('.tp-root')?.dataset.loadState === 'content'`, 'dense loaded for 0-count check');
    await clickTrusted('[data-items-tab="approved"]');
    await waitFor(`window.__tp.getParams().stage === 'approved'`, 'selected 0-count approved');
    const zeroSnap = await evalJs<{
      tab: string | null; chevron: string | null; heading: string; emptyHidden: boolean; emptyText: string; clearHidden: boolean; landedTab: string;
    }>(`(() => ({
      tab: document.querySelector('.tp-items-tabs [aria-selected="true"]')?.dataset.itemsTab ?? null,
      chevron: document.querySelector('.tp-stage-tile[data-selected="true"]')?.dataset.stage ?? null,
      heading: document.querySelector('.tp-items-card .tp-h2')?.textContent?.trim() ?? '',
      emptyHidden: document.querySelector('.tp-items-empty').hidden,
      emptyText: document.querySelector('.tp-items-empty .imp-state-card-title')?.textContent?.trim() ?? '',
      clearHidden: !document.querySelector('.tp-items-empty button') || document.querySelector('.tp-items-empty button').hidden,
      landedTab: document.querySelector('[data-items-tab="landed"]')?.textContent?.trim() ?? '',
    }))()`);
    assert.equal(zeroSnap.tab, 'approved');
    assert.equal(zeroSnap.chevron, 'approved');
    assert.equal(zeroSnap.heading, 'Approved');
    assert.equal(zeroSnap.emptyHidden, false);
    assert.equal(zeroSnap.emptyText, 'No tasks in Approved.');
    assert.equal(zeroSnap.clearHidden, false);
    assert.equal(zeroSnap.landedTab, 'Landed 101', 'sibling tab count preserved on 0-count phase');

    // Capture 375x812, 443x862, and 1440x900 PNGs across terminal-one-dark + default light/dark.
    resetState('truncated');
    await send('Page.navigate', { url: `${origin}/?view=tasks&tab=pipeline&window=7d&stage=queued` });
    await waitFor(`document.querySelector('.tp-root')?.dataset.loadState === 'content'`, 'truncated reloaded for captures');
    await evalJs(`window.__tp.setTheme({ theme: 'default', scheme: 'light', density: 1, textScale: 1 })`);
    await capture('tp_443_default_light_queued.png');
    await evalJs(`window.__tp.setTheme({ theme: 'default', scheme: 'dark', density: 1, textScale: 1 })`);
    await capture('tp_443_default_dark_queued.png');

    await send('Emulation.setDeviceMetricsOverride', { width: 375, height: 812, deviceScaleFactor: 2, mobile: true });
    await send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
    await evalJs(`window.__tp.setTheme({ theme: 'terminal-one-dark', scheme: 'dark', density: 1, textScale: 1 })`);
    await capture('tp_375_terminal_dark_queued.png');
    await clickTrusted('[data-stage-filter="landed"]');
    await waitFor(`document.querySelector('.tp-items-card .tp-h2')?.textContent === 'Landed'`, '375 landed');
    await capture('tp_375_terminal_dark_landed.png');

    await send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await clickTrusted('[data-items-tab="all"]');
    await waitFor(`!window.__tp.getParams().stage`, '1440 all');
    await capture('tp_1440_terminal_dark_all.png');
    await clickTrusted('[data-stage-filter="queued"]');
    await waitFor(`window.__tp.getParams().stage === 'queued'`, '1440 queued');
    await capture('tp_1440_terminal_dark_queued.png');
    await evalJs(`window.__tp.setTheme({ theme: 'default', scheme: 'light', density: 1, textScale: 1 })`);
    await capture('tp_1440_default_light_queued.png');

    assert.deepEqual(badHttp, [], 'zero 404/503 HTTP responses');
    assert.deepEqual(errors, [], 'zero uncaught page errors');
  });

  it('GP S2 parity (EC1-EC5): frame-0 SWR, warm-frozen SSE, offline create, pure Pipeline (no Needs You/Health), filters/#tags/>80, j/k focus restore & multi-space', async () => {
    const shotDir = process.env['IMP_SHOTS_DIR'] || process.env['IMP_TASKS_PIPELINE_SCREENSHOT_DIR'] || '';
    if (shotDir) mkdirSync(shotDir, { recursive: true });
    const capture = async (name: string) => {
      if (!shotDir) return;
      await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
      const cap = await send('Page.captureScreenshot', { format: 'png' }) as { data: string };
      writeFileSync(resolve(shotDir, name), Buffer.from(cap.data, 'base64'));
    };

    // --- EC1: Lazy single-space isolation, warm frame-0 SWR remount, and warm-frozen SSE ---
    resetState('healthy');
    needsYouGets = 0;
    multiSpaceLoads = 0;
    pipeUrls = [];
    await send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await send('Page.navigate', { url: `${origin}/?view=tasks&tab=pipeline&window=24h` });
    await waitFor(`document.querySelector('.tp-root')?.dataset.loadState === 'content' && document.querySelectorAll('.tp-item-row').length === 4`, 'EC1 initial pipeline content');
    assert.equal(multiSpaceLoads, 0, 'EC1: 0 tasks_multi_space.js loads in single-space mode');
    assert.equal(needsYouGets, 0, 'EC3: 0 /api/tasks?view=needs_you GETs when summary attention counts are all 0');
    assert.equal(await evalJs<number>(`document.querySelector('[data-part="needs-you"]')?.getBoundingClientRect()?.height ?? 0`), 0, 'EC3: 0 px Needs You strip when clean');

    // Warm frame-0 sync remount from peekTasksPage (0 skeleton / 0 state-card flash).
    const remountSnap = await evalJs<{ loadState: string | null; rows: number; skeletons: number; stateCards: number }>(`window.__tp.remount()`);
    assert.equal(remountSnap.loadState, 'content', 'EC1: warm remount paints content synchronously on frame 0');
    assert.equal(remountSnap.rows, 4, 'EC1: warm remount renders cached rows synchronously');
    assert.equal(remountSnap.skeletons, 0, 'EC1: 0 skeleton flash on warm remount');
    assert.equal(remountSnap.stateCards, 0, 'EC1: 0 state-card flash on warm remount');

    // Warm-frozen SSE while inactive causes 0 DOM mutations, then refreshes cleanly on return.
    await evalJs(`window.__tp.navigate({ view: 'agents' })`);
    await new Promise((r) => setTimeout(r, 80));
    await evalJs(`(() => {
      window.__inactiveMutations = 0;
      window.__inactiveMo = new MutationObserver((list) => { window.__inactiveMutations += list.length; });
      window.__inactiveMo.observe(document.querySelector('#pane-tasks'), { childList: true, subtree: true, attributes: true, characterData: true });
    })()`);
    liveTitleSuffix = ' (live-after-return)';
    rev += 1;
    await evalJs(`window.__tp.emitDelta({ kind: 'resync', ops: [] })`);
    await new Promise((r) => setTimeout(r, 250));
    const inactiveMuts = await evalJs<number>(`(() => { window.__inactiveMo.disconnect(); return window.__inactiveMutations; })()`);
    assert.equal(inactiveMuts, 0, 'EC1: 0 DOM mutations from SSE while inactive/warm-frozen');
    await evalJs(`window.__tp.navigate({ view: 'tasks' })`);
    await waitFor(`document.querySelector('[data-task-id="task-1"]')?.textContent?.includes('live-after-return')`, 'EC1: refreshes cleanly on return to active');

    // --- EC2: openCreateDialog scope/focus prefill + offline uncached create ---
    pipeUrls = [];
    await send('Page.navigate', { url: `${origin}/?view=tasks&tab=pipeline&window=24h&scope=feedback&focus=lane:submit` });
    await waitFor(`document.querySelector('.tp-root')?.dataset.loadState === 'content'`, 'EC2 scope=feedback focus=lane:submit loaded');
    // Lane drawer overlays the right-aligned topbar action button when focus=lane:submit is open.
    await evalJs(`document.querySelector('#tb-actions [data-action="new-task"]')?.click()`);
    await waitFor(`Boolean(document.querySelector('imp-dialog dialog')?.open)`, 'EC2 create dialog opened');
    const prefillFeedback = await evalJs<{ area: string; parent: string }>(`(() => ({
      area: document.querySelector('.imp-tasks-create-form input[placeholder*="ui, store"]')?.value ?? '',
      parent: document.querySelector('.imp-tasks-create-form input[placeholder*="parent"]')?.value ?? '',
    }))()`);
    assert.equal(prefillFeedback.area, '', 'EC2: bare non-area scope on pipeline leaves area empty');
    assert.equal(prefillFeedback.parent, '', 'EC2: pipeline drawer focus=lane:submit leaves parent_id empty');
    await pressKey('Escape', 'Escape');
    await waitFor(`!document.querySelector('imp-dialog dialog')?.open`, 'EC2 dialog closed');

    pipeUrls = [];
    await send('Page.navigate', { url: `${origin}/?view=tasks&tab=pipeline&window=24h&scope=area:ui` });
    await waitFor(`document.querySelector('.tp-root')?.dataset.loadState === 'content'`, 'EC2 scope=area:ui loaded');
    assert.equal(pipeUrls.some((u) => u.includes('source=area')), false, 'EC2: scope=area:ui never sends ?source=area:ui');
    assert.equal(await evalJs<number>(`document.querySelectorAll('.tp-item-row').length`), 2, 'EC2: scope=area:ui filters client-side to 2 area:ui items');
    await clickTrusted('#tb-actions [data-action="new-task"]');
    await waitFor(`Boolean(document.querySelector('imp-dialog dialog')?.open)`, 'EC2 area:ui dialog opened');
    const prefillArea = await evalJs<string>(`document.querySelector('.imp-tasks-create-form input[placeholder*="ui, store"]')?.value ?? ''`);
    assert.equal(prefillArea, 'ui', 'EC2: scope=area:ui prefills area=ui');
    await pressKey('Escape', 'Escape');

    // Offline uncached create (baseData === null): shows Queued row immediately, 0 duplicates after ack.
    resetState('empty');
    await send('Page.navigate', { url: `${origin}/?view=tasks&tab=pipeline&window=24h` });
    await waitFor(`document.querySelector('.tp-root')?.dataset.loadState === 'content'`, 'EC2 empty baseline loaded');
    await evalJs(`(() => {
      window.__tp.l1.clear();
      window.__tp.tasksOffline.clearTasksMemoryCache(window.__tp.client, 'purge', window.__tp.offlineCache);
      window.__tp.setSync({ phase: 'offline' });
      window.__tp.remount();
    })()`);
    await waitFor(`document.querySelector('.tp-root')?.dataset.loadState === 'offline'`, 'EC2 uncached offline state');
    await clickTrusted('#tb-actions [data-action="new-task"]');
    await waitFor(`Boolean(document.querySelector('imp-dialog dialog')?.open)`, 'EC2 offline create dialog opened');
    await evalJs(`(() => {
      const form = document.querySelector('.imp-tasks-create-form');
      const title = form.querySelector('input[required], input');
      title.value = 'Offline queued parity task';
      title.dispatchEvent(new Event('input', { bubbles: true }));
      form.requestSubmit();
    })()`);
    await waitFor(`document.querySelectorAll('.tp-item-row').length === 1`, 'EC2 offline-created task visible with baseData === null');
    const offlineRow = await evalJs<{ taskId: string; stage: string; text: string }>(`(() => {
      const r = document.querySelector('.tp-item-row');
      return {
        taskId: r?.dataset.taskId ?? '',
        stage: r?.querySelector('.tp-item-stage')?.textContent?.trim() ?? '',
        text: r?.textContent ?? '',
      };
    })()`);
    assert.ok(offlineRow.taskId.length > 0, 'EC2: offline-created row has data-task-id');
    assert.equal(offlineRow.stage, 'Queued', 'EC2: offline-created row shows Queued');
    assert.match(offlineRow.text, /Offline queued parity task/);
    // Simulate server ack returning the same task id -> 0 duplicates.
    extraItems.push({
      id: offlineRow.taskId, title: 'Offline queued parity task', executor_id: 'local', source_id: 'tasks', source_label: 'Tasks',
      stage: 'queued', stage_label: 'Queued', raw_status: 'todo', priority: 2, stage_age_ms: 500, queued_bucket: 'ready',
      dispatch_parked: false, conflict_peeled: false, blocks_count: 0,
    });
    mode = 'healthy';
    rev += 1;
    await evalJs(`(() => { window.__tp.outboxState.ackAll(); window.__tp.setSync({ phase: 'live', lastSeq: ${rev} }); window.__tp.navigate({ task: '' }, { replace: true }); })()`);
    await waitFor(`document.querySelectorAll('.tp-item-row[data-task-id="' + ${JSON.stringify(offlineRow.taskId)} + '"]').length === 1 && document.querySelectorAll('.tp-item-row').length === 5`, 'EC2: ack merges with 0 duplicates');

    // --- EC3: Pure Pipeline view (no Needs You / Decisions / Attention / peer triage / Health tab, 0 view=needs_you GETs) ---
    resetState('healthy');
    needsYouGets = 0;
    summaryOverride = {
      ok: true, store_id: 'default', preset: 'needs_decision', count: 4, default_tab: 'pipeline',
      attention_count: 4, needs_decision_count: 1, proposal_count: 1, pending_tool_access_count: 1,
      needs_you_counts: { total: 4, decision: 1, review: 1, triage: 1, stalled: 1 },
      running_count: 1, done_30m_count: 0, done_24h_count: 1,
      stage_counts: { blocked: 1, in_progress: 1, in_review: 0, approved: 1, todo: 1, done: 1 },
      merge_train: null,
    };
    needsYouOverride = {
      ok: true,
      store_id: 'default',
      tasks: [
        {
          id: 'task-1',
          title: 'Queue item',
          status: 'needs_decision',
          priority: 1,
          updated_at: now - 60_000,
          tags: ['area:ui'],
          waiting_on: [{ target: 'human:alice', kind: 'human', reason: 'Approve rollout', since_ms: now - 60_000 }],
          attention: { reason: 'decision', since_ms: now - 60_000, options: ['Ship now', 'Hold'] },
        },
      ],
      total: 1,
      next_cursor_ts: null,
      next_cursor_id: null,
      proposals: [
        { id: 'prop-1', title: 'Group UI parity follow-ups', summary: '3 related tasks', member_ids: ['task-1', 'task-2'], node_version: 1, area: 'ui', created_at: now - 30_000 },
      ],
      triage_items: [
        { id: 'tr-peer-1', kind: 'health_finding', title: 'Flywheel canary latency elevated', summary: 'p90 > 2m', severity: 'warn', created_at: now - 20_000, source: 'flywheel', node_version: 1 },
      ],
      inbox_items: [
        { id: 'ap-1', kind: 'tool_access', title: 'Allow curl to staging', summary: 'Attached to task-1', task_id: 'task-1', created_at: now - 15_000 },
      ],
      pending_approvals: [
        { id: 'ap-1', task_id: 'task-1', tool: 'run_shell_command', action: 'net', target: 'staging.example.com', reason: 'Health check', created_at: now - 15_000 },
      ],
      dag_epoch: rev,
    };
    await send('Page.navigate', { url: `${origin}/?view=tasks&tab=pipeline&window=24h` });
    await waitFor(`document.querySelector('.tp-root')?.dataset.loadState === 'content' && document.querySelectorAll('.tp-item-row').length >= 3`, 'EC3: pure Pipeline loaded');
    await new Promise((r) => setTimeout(r, 120));
    assert.equal(needsYouGets, 0, 'EC3: 0 /api/tasks?view=needs_you GETs even with non-zero summary attention/decision counts');

    const nySnap = await evalJs<{
      contentKids: string[];
      hasNeedsYou: boolean;
      hasHealthTab: boolean;
      hasFlywheelEmbed: boolean;
      tabs: string[];
      approvals: number;
      dupInbox: number;
      proposals: number;
      peerToggleExists: boolean;
      peerCards: number;
      pipeTaskNavKey: string | null;
      hasStageCard: boolean;
      hasItemsCard: boolean;
      flywheelReqs: string[];
    }>(`(() => ({
      contentKids: [...(document.querySelector('#pane-tasks .imp-tasks-content')?.children ?? [])].map((e) => e.className),
      hasNeedsYou: Boolean(document.querySelector('[data-part="needs-you"], .imp-tasks-needs-you, .imp-tasks-attention-card, [data-bucket]')),
      hasHealthTab: Boolean(document.querySelector('[data-tab-id="health"], .imp-tasks-health')),
      hasFlywheelEmbed: Boolean(document.querySelector('imp-flywheel-view, [data-widget="flywheel.dashboard"]')),
      tabs: [...document.querySelectorAll('#tb-tabs button[data-tab-id]')].map((b) => b.dataset.tabId ?? ''),
      approvals: document.querySelectorAll('.imp-tasks-approval').length,
      dupInbox: document.querySelectorAll('[data-inbox-id="ap-1"]').length,
      proposals: document.querySelectorAll('[data-proposal-id="prop-1"]').length,
      peerToggleExists: Boolean(document.querySelector('[data-part="peer-triage-toggle"]')),
      peerCards: document.querySelectorAll('[data-triage-id="tr-peer-1"]').length,
      pipeTaskNavKey: document.querySelector('.tp-item-row[data-task-id="task-1"]')?.dataset.navKey ?? null,
      hasStageCard: Boolean(document.querySelector('.tp-pipeline-card[data-section="pipeline"]')),
      hasItemsCard: Boolean(document.querySelector('.tp-items-card[data-section="items"]')),
      flywheelReqs: performance.getEntriesByType('resource').map((e) => e.name).filter((n) => n.includes('/api/flywheel')),
    }))()`);
    assert.deepEqual(nySnap.contentKids, ['tp-root'], 'EC3: .tp-root is the sole child of .imp-tasks-content');
    assert.equal(nySnap.hasNeedsYou, false, 'EC3: zero Needs You / Decisions / Attention blocks above Pipeline');
    assert.equal(nySnap.hasHealthTab, false, 'EC3: zero Health tab in Tasks');
    assert.equal(nySnap.hasFlywheelEmbed, false, 'EC3: zero embedded Flywheel view in Tasks');
    assert.deepEqual(nySnap.tabs, ['pipeline', 'explore'], 'EC3: strictly 2 Tasks tabs');
    assert.equal(nySnap.approvals, 0, 'EC3: zero inline approval cards in Pipeline');
    assert.equal(nySnap.dupInbox, 0, 'EC3: zero inline inbox cards in Pipeline');
    assert.equal(nySnap.proposals, 0, 'EC3: zero inline proposal cards in Pipeline');
    assert.equal(nySnap.peerToggleExists, false, 'EC3: zero peer triage toggle in Pipeline');
    assert.equal(nySnap.peerCards, 0, 'EC3: zero peer triage cards in Pipeline');
    assert.equal(nySnap.pipeTaskNavKey, 'task:task-1', 'EC5: single-space .tp-item-row uses canonical task:<id> navKey');
    assert.equal(nySnap.hasStageCard, true, 'EC3: pipeline stage strip rendered');
    assert.equal(nySnap.hasItemsCard, true, 'EC3: pipeline items table rendered');
    assert.deepEqual(nySnap.flywheelReqs, [], 'EC3: zero /api/flywheel/* requests from Tasks Pipeline');

    // Capture pure Pipeline PNGs (even with non-zero attention summary) across 1440 / 443 / 375 and themes.
    await evalJs(`window.__tp.setTheme({ theme: 'terminal-one-dark', scheme: 'dark', density: 1, textScale: 1 })`);
    await capture('tp_1440_terminal_dark_clean.png');
    await evalJs(`window.__tp.setUserPrefs({ theme: 'default', colorScheme: 'light' })`);
    await capture('tp_1440_default_light_clean.png');
    await send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
    await send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
    await evalJs(`window.__tp.setUserPrefs({ theme: 'terminal-one-dark', colorScheme: 'dark' })`);
    await capture('tp_443_terminal_dark_clean.png');
    await evalJs(`window.__tp.setUserPrefs({ theme: 'default', colorScheme: 'light' })`);
    await capture('tp_443_default_light_clean.png');
    await evalJs(`window.__tp.setUserPrefs({ theme: 'default', colorScheme: 'dark' })`);
    await capture('tp_443_default_dark_clean.png');
    await send('Emulation.setDeviceMetricsOverride', { width: 375, height: 812, deviceScaleFactor: 2, mobile: true });
    await evalJs(`window.__tp.setUserPrefs({ theme: 'terminal-one-dark', colorScheme: 'dark' })`);
    await capture('tp_375_terminal_dark_clean.png');

    // Even filter=needs_you and filter=reason:triage render no Needs You header block and issue 0 view=needs_you GETs.
    await send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await evalJs(`window.__tp.navigate({ filter: 'needs_you' }, { replace: true })`);
    await waitFor(`window.__tp.getParams().filter === 'needs_you'`, 'EC3: filter=needs_you applied');
    await evalJs(`window.__tp.navigate({ filter: 'reason:triage' }, { replace: true })`);
    await waitFor(`window.__tp.getParams().filter === 'reason:triage'`, 'EC3: filter=reason:triage applied');
    assert.equal(await evalJs<boolean>(`Boolean(document.querySelector('[data-part="needs-you"], [data-part="peer-triage-toggle"]'))`), false);
    assert.equal(needsYouGets, 0, 'EC3: 0 view=needs_you GETs under filter=needs_you / reason:triage');
    await evalJs(`window.__tp.navigate({ filter: '' }, { replace: true })`);
    await waitFor(`!window.__tp.getParams().filter && document.querySelectorAll('.tp-item-row').length >= 3`, 'EC3: filter cleared');

    // --- EC5: Keyboard j/k across .tp-item-row without looping, plus scroll & focus restore ---
    const visitedKeys: string[] = [];
    for (let i = 0; i < 4; i += 1) {
      await evalJs(`window.__tp.runCmd('tasks.cursor.next')`);
      const k = await evalJs<string>(`document.querySelector('[data-cursor="true"]')?.dataset.navKey ?? ''`);
      visitedKeys.push(k);
    }
    assert.ok(visitedKeys.includes('task:task-1'), 'EC5: j/k visits task-1 .tp-item-row');
    assert.ok(visitedKeys.includes('task:task-2'), 'EC5: j/k reaches subsequent .tp-item-row');
    await evalJs(`window.__tp.runCmd('tasks.cursor.prev')`);
    const prevKey = await evalJs<string>(`document.querySelector('[data-cursor="true"]')?.dataset.navKey ?? ''`);
    assert.ok(prevKey.length > 0 && prevKey !== visitedKeys[visitedKeys.length - 1], 'EC5: cursor.prev moves backward');

    // Scroll & focus restore on task detail open -> close (Fix 3 regression; compact height ensures overflow).
    await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 420, deviceScaleFactor: 1, mobile: false });
    await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
    await evalJs(`(() => {
      const sc = document.querySelector('#pane-tasks .imp-tasks-scroll');
      sc.scrollTop = 180;
    })()`);
    const scrollBeforeOpen = await evalJs<number>(`document.querySelector('#pane-tasks .imp-tasks-scroll').scrollTop`);
    assert.ok(scrollBeforeOpen > 0, 'EC5: scrolled board before opening task detail');
    await clickTrusted('.tp-item-row[data-task-id="task-2"]');
    await waitFor(`!document.querySelector('#pane-task-detail').hidden && document.querySelector('.tp-item-row[data-task-id="task-2"]')?.classList.contains('is-selected')`, 'EC5: task-2 detail opened with .is-selected');
    await pressKey('Escape', 'Escape');
    await waitFor(`document.querySelector('#pane-task-detail').hidden === true`, 'EC5: Escape closed detail');
    await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
    const restoreSnap = await evalJs<{ activeTaskId: string | null; scrollTop: number }>(`(() => ({
      activeTaskId: document.activeElement?.dataset?.taskId ?? null,
      scrollTop: document.querySelector('#pane-tasks .imp-tasks-scroll').scrollTop,
    }))()`);
    assert.equal(restoreSnap.activeTaskId, 'task-2', 'EC5: closing detail restores focus to clicked .tp-item-row');
    assert.ok(restoreSnap.scrollTop >= scrollBeforeOpen - 20, `EC5: closing detail restores scrollTop (got ${restoreSnap.scrollTop}, expected ~${scrollBeforeOpen})`);
    await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });

    // Fix 1 regression: switching from Pipeline (after Needs You subset load) to Explore must fetch full Explore list (not stay on 1-task subset).
    await clickTrusted('#tb-tabs button[data-tab-id="explore"]');
    await waitFor(`(() => { const ids = window.__tp.findSearch().getItems().map((x) => x.id); return ids.includes('item:task-1') && ids.includes('item:task-2') && ids.includes('item:task-3'); })()`, 'Fix 1: switching Pipeline -> Explore loads full Explore tasks');
    await clickTrusted('#tb-tabs button[data-tab-id="pipeline"]');
    await waitFor(`document.querySelector('.tp-root')?.dataset.loadState === 'content'`, 'switched back to pipeline');

    // --- EC4: Filters, #tag search, >80 items (index 120), Escape clearing saved-tab filter & empty state ---
    resetState('healthy');
    extraItems = Array.from({ length: 125 }, (_, i) => ({
      id: `task-idx-${i}`,
      title: i === 120 ? 'Needle done item at 120' : `Bulk item ${i}`,
      executor_id: 'local', source_id: 'tasks', source_label: 'Tasks',
      stage: i === 120 ? 'landed' : 'queued',
      stage_label: i === 120 ? 'Landed' : 'Queued',
      raw_status: i === 120 ? 'done' : 'todo',
      priority: 2,
      stage_age_ms: 10_000 + i * 100,
      dispatch_parked: false, conflict_peeled: false, blocks_count: 0,
      ...(i === 120 ? { tags: ['area:ui', 'channel:imp::flywheel'] } : {}),
    }));
    await send('Page.navigate', { url: `${origin}/?view=tasks&tab=pipeline&window=24h&status=in_progress` });
    await waitFor(`document.querySelector('.tp-root')?.dataset.loadState === 'content' && document.querySelectorAll('.tp-item-row').length === 1`, 'EC4: status=in_progress filters to 1 row');
    assert.equal(await evalJs<boolean>(`window.__tp.findSearch().filterActive.peek()`), true, 'EC4: status=in_progress activates hasFilterSig');
    const search120 = await evalJs<{
      noArgHit: { id: string; hasResolve: boolean; hasOnSelect: boolean; tags: string[] } | null;
      queryHit: { id: string } | null;
      hasChannelTag: boolean;
      hasWaitingMeTag: boolean;
    }>(`(() => {
      const src = window.__tp.findSearch();
      const all = src.getItems();
      const q = src.getItems('Needle done');
      const hit = all.find((x) => x.id === 'item:task-idx-120') ?? null;
      const tags = src.getTags().map((t) => t.tag);
      return {
        noArgHit: hit ? { id: hit.id, hasResolve: typeof hit.resolveTarget === 'function', hasOnSelect: typeof hit.onSelect === 'function', tags: hit.tags ?? [] } : null,
        queryHit: q.find((x) => x.id === 'item:task-idx-120') ? { id: 'item:task-idx-120' } : null,
        hasChannelTag: (hit?.tags ?? []).some((t) => t.startsWith('channel:')),
        hasWaitingMeTag: tags.includes('waiting:me') && tags.includes('needs_you') && tags.includes('stage'),
      };
    })()`);
    assert.ok(search120.noArgHit, 'EC4: getSearchItems() with no args finds done item at index 120 (past 80)');
    assert.equal(search120.noArgHit?.hasResolve, true, 'EC4: pipeline task search item supplies resolveTarget');
    assert.equal(search120.noArgHit?.hasOnSelect, false, 'EC4: pipeline task search item omits onSelect');
    assert.ok(search120.noArgHit?.tags.includes('area:ui') && search120.noArgHit?.tags.includes('done'));
    assert.equal(search120.hasChannelTag, false, 'EC4: channel:* excluded from search tags');
    assert.ok(search120.queryHit, 'EC4: getSearchItems(query) finds index 120');
    assert.equal(search120.hasWaitingMeTag, true, 'EC4: merged TASK_SEARCH_TAGS + PIPELINE_SEARCH_TAGS');

    // Escape / clearFilter clears all 5 (q/scope/stage/status/filter) + saved-tab filter while preserving tab/window.
    await evalJs(`window.__tp.navigate({ q: '#area:ui', scope: 'area:ui', stage: 'queued', status: 'blocked', filter: 'needs_you' }, { replace: true })`);
    await waitFor(`window.__tp.getParams().filter === 'needs_you' && window.__tp.getParams().status === 'blocked'`, 'EC4: all 5 filters set');
    await evalJs(`window.__tp.findSearch().clearFilter()`);
    await waitFor(`!window.__tp.getParams().q && !window.__tp.getParams().scope && !window.__tp.getParams().stage && !window.__tp.getParams().status && !window.__tp.getParams().filter`, 'EC4: clearFilter cleared all 5');
    assert.equal(await evalJs<string>(`window.__tp.getParams().tab`), 'pipeline', 'EC4: tab preserved');
    assert.equal(await evalJs<string>(`window.__tp.getParams().window`), '24h', 'EC4: window preserved');
    // Switch tasks -> agents -> tasks and confirm saved-tab filter stayed cleared.
    await evalJs(`window.__tp.navigate({ view: 'agents' })`);
    await evalJs(`window.__tp.navigate({ view: 'tasks' })`);
    await waitFor(`document.querySelector('.tp-root')?.dataset.loadState === 'content'`, 'EC4: returned to tasks');
    const afterReturn = await evalJs<Record<string, string>>(`window.__tp.getParams()`);
    assert.equal(afterReturn['q'] ?? '', '');
    assert.equal(afterReturn['status'] ?? '', '');
    assert.equal(afterReturn['filter'] ?? '', '');

    // Empty state: unfiltered empty omits Clear filters; filtered empty shows Clear filters.
    resetState('empty');
    await send('Page.navigate', { url: `${origin}/?view=tasks&tab=pipeline&window=24h` });
    await waitFor(`document.querySelector('.tp-root')?.dataset.loadState === 'content' && !document.querySelector('imp-state-card.imp-tasks-empty-state')?.hidden`, 'EC4: unfiltered empty <imp-state-card>');
    assert.equal(await evalJs<boolean>(`Boolean(document.querySelector('imp-state-card.imp-tasks-empty-state button'))`), false, 'EC4: unfiltered empty omits Clear filters');
    await evalJs(`window.__tp.navigate({ q: 'nonexistent-xyz' }, { replace: true })`);
    await waitFor(`Boolean(document.querySelector('imp-state-card.imp-tasks-empty-state button'))`, 'EC4: filtered empty shows Clear filters');

    // --- EC5: Multi-space federation (2 live + 1 revoked, same task ID collision, badges, degraded bar & detail store_id isolation) ---
    resetState('healthy');
    multiSpaceLoads = 0;
    detailGets = [];
    spacePipelines = {
      personal: () => ({
        ...buildPipeline('24h'),
        store_id: 'personal',
        items: [
          { id: 'shared-1', title: 'Personal space task', executor_id: 'local', source_id: 'tasks', source_label: 'Tasks', stage: 'queued', stage_label: 'Queued', raw_status: 'todo', priority: 1, stage_age_ms: 10_000, queued_bucket: 'ready', dispatch_parked: false, conflict_peeled: false, blocks_count: 0 },
        ],
        items_total: 1,
      }),
      'team-a': () => ({
        ...buildPipeline('24h'),
        store_id: 'team-a',
        items: [
          { id: 'shared-1', title: 'Team Alpha shared task', executor_id: 'local', source_id: 'tasks', source_label: 'Tasks', stage: 'working', stage_label: 'Working', raw_status: 'in_progress', priority: 1, stage_age_ms: 20_000, dispatch_parked: false, conflict_peeled: false, blocks_count: 0 },
        ],
        items_total: 1,
      }),
    };
    await send('Page.navigate', { url: `${origin}/?view=tasks&tab=pipeline&window=24h` });
    await waitFor(`document.querySelector('.tp-root')?.dataset.loadState === 'content'`, 'EC5 pre-multi loaded');
    await evalJs(`(() => {
      window.__tp.setSpaces([
        { id: 'personal', displayName: 'Personal', isPrimary: true, isShared: false, health: 'live' },
        { id: 'team-a', displayName: 'Team Alpha', isShared: true, health: 'live' },
        { id: 'team-rev', displayName: 'Revoked Team', isShared: true, health: 'revoked', error: 'access removed' },
      ]);
      window.__tp.board.refresh();
    })()`);
    await waitFor(`document.querySelectorAll('.tp-item-row[data-task-id="shared-1"]').length === 2 && Boolean(document.querySelector('[data-part="degraded-spaces"]'))`, 'EC5: multi-space rendered both shared-1 rows + degraded bar');
    const msSnap = await evalJs<{
      degradedText: string;
      navKeys: string[];
      sharedBadges: number;
      overflow: number;
    }>(`(() => {
      const rows = [...document.querySelectorAll('.tp-item-row[data-task-id="shared-1"]')];
      return {
        degradedText: document.querySelector('[data-part="degraded-spaces"]')?.textContent?.trim() ?? '',
        navKeys: rows.map((r) => r.dataset.navKey ?? ''),
        sharedBadges: document.querySelectorAll('.tp-item-row [data-space-badge="true"][data-store-id="team-a"]').length,
        overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      };
    })()`);
    assert.match(msSnap.degradedText, /Revoked Team.*revoked/i);
    assert.equal(new Set(msSnap.navKeys).size, 2, 'EC5: distinct data-nav-key via scopedTaskKey prevents ID collision');
    assert.equal(msSnap.sharedBadges, 1, 'EC5: shared space row renders space badge');
    assert.equal(msSnap.overflow, 0);

    // Fix 5 regression: open shared-space task, then open same-ID personal-space task; detail must switch store_id cleanly without wiping primary cache epoch or showing stale Team Alpha title.
    const epochBefore = await evalJs<number>(`window.__tp.tasksOffline.getTasksCacheEpoch(window.__tp.client)`);
    await clickTrusted('.tp-item-row[data-store-id="team-a"][data-task-id="shared-1"]');
    await waitFor(`document.querySelector('#pane-task-detail').textContent.includes('Team Alpha shared task')`, 'EC5: shared-space detail loaded Team Alpha title');
    assert.equal(await evalJs<string>(`window.__tp.getParams().store_id`), 'team-a');
    assert.equal(await evalJs<number>(`window.__tp.tasksOffline.getTasksCacheEpoch(window.__tp.client)`), epochBefore, 'Fix 5: opening shared-space detail does not wipe primary cache epoch');
    await clickTrusted('.tp-item-row[data-store-id="personal"][data-task-id="shared-1"]');
    await waitFor(`document.querySelector('#pane-task-detail').textContent.includes('Personal space task')`, 'Fix 5: switching to same-ID personal task loads Personal title');

    assert.deepEqual(badHttp, [], 'zero 404/503 HTTP responses');
    assert.deepEqual(errors, [], 'zero uncaught page errors');
  });

  it('GP S2b: cold tab=pipeline mounted via createWidgetRegistry + BoundaryOwner survives post-mount outbox hydration & queued mutations (EC1)', async () => {
    errors.length = 0;
    badHttp.length = 0;
    resetState('healthy');
    await send('Page.navigate', { url: `${origin}/?view=tasks&tab=pipeline&window=24h` });
    await waitFor(`document.querySelector('.tp-root')?.dataset.loadState === 'content'`, 'baseline page ready');

    const res = await evalJs<{
      v0: number;
      boundaryErrors: Array<{ name: string; message: string; paneId: string; kind: string }>;
      afterEmptyHydration: { boundaryErrors: number; childCount: number; rows: number; vDelta: number };
      afterQueued: { boundaryErrors: number; childCount: number; hasQueuedRow: boolean; vDelta: number };
      afterDrain: { boundaryErrors: number; childCount: number; rows: number; vDelta: number };
    }>(`window.__tp.runColdRegistryOutboxHydration()`);

    assert.deepEqual(res.boundaryErrors, [], 'EC1: 0 BoundaryOwner ReactiveCycleError trips');
    assert.equal(res.afterEmptyHydration.childCount, 1, 'EC1: tasks.board slot stays mounted after empty batch() outbox hydration');
    assert.ok(res.afterEmptyHydration.rows >= 1, 'EC1: pipeline rows remain rendered after empty hydration');
    assert.equal(res.afterEmptyHydration.vDelta, 1, 'EC1: empty hydration bumps searchVersion by exactly 1');
    assert.equal(res.afterQueued.childCount, 1, 'EC1: tasks.board slot stays mounted after queued op');
    assert.equal(res.afterQueued.hasQueuedRow, true, 'EC1: queued task renders in Pipeline overlay');
    assert.equal(res.afterQueued.vDelta, 2, 'EC1: queued op bumps searchVersion by exactly 1');
    assert.equal(res.afterDrain.childCount, 1, 'EC1: tasks.board slot stays mounted after outbox drain');
    assert.ok(res.afterDrain.rows >= 1, 'EC1: pipeline rows remain rendered after drain');
    assert.equal(res.afterDrain.vDelta, 3, 'EC1: drain bumps searchVersion by exactly 1');

    assert.deepEqual(badHttp, [], 'zero 404/503 HTTP responses');
    assert.deepEqual(errors, [], 'zero uncaught page errors');
  });

  it('GP S2c (EC1-EC5): .tp-item-row frame-0 outbox badges, in-place transitions, blocked 409/failed/unknown guards, multi-space isolation, zero CLS & unclipped layout', async () => {
    errors.length = 0;
    badHttp.length = 0;
    resetState('healthy');
    const shotDir = process.env['IMP_SHOTS_DIR'] || process.env['IMP_TASKS_PIPELINE_SCREENSHOT_DIR'] || '';
    if (shotDir) mkdirSync(shotDir, { recursive: true });
    const capture = async (name: string) => {
      if (!shotDir) return;
      await evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
      const cap = await send('Page.captureScreenshot', { format: 'png' }) as { data: string };
      writeFileSync(resolve(shotDir, name), Buffer.from(cap.data, 'base64'));
    };

    // EC1: Frame-0 Pending before await, in-place Pending -> Queued (parked / offline / reconnecting / paused_auth / authRequired) -> ack/dismiss removal + zero CLS.
    await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await send('Page.navigate', { url: `${origin}/?view=tasks&tab=pipeline&window=24h` });
    await waitFor(`document.querySelector('.tp-root')?.dataset.loadState === 'content' && Boolean(document.querySelector('.tp-item-row[data-task-id="task-1"]'))`, 'S2c baseline loaded');

    const ec1 = await evalJs<{
      baseH: number;
      f0Title: string;
      f0BadgeText: string;
      f0BadgeState: string;
      f0RowChildren: number;
      f0BadgeInTitle: boolean;
      f0PendH: number;
      f0CreateText: string;
      f0CreateState: string;
      parkedAttemptsSame: boolean;
      parkedAttemptsText: string;
      parkedAttemptsState: string;
      parkedProbeSame: boolean;
      parkedProbeText: string;
      parkedProbeState: string;
      phaseStates: Array<{ phase: string; connected: boolean; same: boolean; text: string; state: string }>;
      authStates: Array<{ phase: string; text: string; state: string }>;
      ackedBadge: boolean;
      ackedConnected: boolean;
      dismissedBadge: boolean;
      ackH: number;
      cls: number;
    }>(`(async () => {
      const tp = window.__tp;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const row1 = document.querySelector('.tp-item-row[data-task-id="task-1"]');
      const baseH = row1.getBoundingClientRect().height;
      tp.resetCls();

      // Synchronous frame-0 check BEFORE await on submitTaskUpdate & submitTaskCreate.
      const pUpd = tp.tasksPlugin.submitTaskUpdate({
        client: tp.client,
        outbox: tp.outboxState,
        taskId: 'task-1',
        input: { expected_version: 1, title: 'Queue item (frame-0)', client_op_id: 'op-s2c-f0-upd' },
      });
      const badgeEl = row1.querySelector('[data-part="outbox-badge"]');
      const f0Title = row1.querySelector('.tp-item-title-text')?.textContent?.trim() ?? '';
      const f0BadgeText = badgeEl?.textContent?.trim() ?? '';
      const f0BadgeState = badgeEl?.dataset.commitState ?? '';
      const f0RowChildren = row1.children.length;
      const f0BadgeInTitle = badgeEl?.parentElement === row1.querySelector('.tp-item-title');
      const f0PendH = row1.getBoundingClientRect().height;

      const pCreate = tp.tasksPlugin.submitTaskCreate({
        client: tp.client,
        outbox: tp.outboxState,
        input: { id: 'task-s2c-f0-new', title: 'Frame-0 created pipeline item', priority: 1, client_op_id: 'op-s2c-f0-create' },
      });
      const newBadge = document.querySelector('.tp-item-row[data-task-id="task-s2c-f0-new"] [data-part="outbox-badge"]');
      const f0CreateText = newBadge?.textContent?.trim() ?? '';
      const f0CreateState = newBadge?.dataset.commitState ?? '';
      await Promise.all([pUpd, pCreate]);

      const mkUpdEntry = (patch) => [{
        clientOpId: 'op-s2c-f0-upd',
        storeId: 'default',
        door: 'two-way',
        dependsOn: [],
        preconditions: [],
        ops: [],
        baseSnapshot: {},
        status: 'queued',
        attempts: 0,
        createdAt: Date.now(),
        action: { kind: tp.tasksPlugin.ACTION_TASK_UPDATE, payload: { id: 'task-1', body: { title: 'Queue item (frame-0)' } } },
        ...patch,
      }];

      // Parked via attempts >= 1 updates same <imp-badge> node in place.
      tp.outboxState.setEntries(mkUpdEntry({ attempts: 1 }));
      const bAtt = row1.querySelector('[data-part="outbox-badge"]');
      const parkedAttemptsSame = bAtt === badgeEl;
      const parkedAttemptsText = bAtt?.textContent?.trim() ?? '';
      const parkedAttemptsState = bAtt?.dataset.commitState ?? '';

      // Parked via needsProbe updates same <imp-badge> node in place.
      tp.outboxState.setEntries(mkUpdEntry({ attempts: 0, needsProbe: true }));
      const bProbe = row1.querySelector('[data-part="outbox-badge"]');
      const parkedProbeSame = bProbe === badgeEl;
      const parkedProbeText = bProbe?.textContent?.trim() ?? '';
      const parkedProbeState = bProbe?.dataset.commitState ?? '';

      // Sync phase offline / reconnecting -> Queued in place on the connected row.
      tp.outboxState.setEntries(mkUpdEntry({ attempts: 0, needsProbe: false }));
      const phaseStates = [];
      for (const [label, patch] of [
        ['offline', { phase: 'offline', authRequired: false }],
        ['reconnecting', { phase: 'reconnecting', authRequired: false }],
      ]) {
        tp.setSync(patch);
        const b = row1.querySelector('[data-part="outbox-badge"]');
        phaseStates.push({
          phase: label,
          connected: row1.isConnected,
          same: b === badgeEl,
          text: b?.textContent?.trim() ?? '',
          state: b?.dataset.commitState ?? '',
        });
      }
      tp.setSync({ phase: 'live', authRequired: false });

      // Ack removes badge cleanly on the connected row.
      tp.outboxState.setEntries(mkUpdEntry({ status: 'acked' }));
      const ackedBadge = Boolean(row1.querySelector('[data-part="outbox-badge"]'));
      const ackedConnected = row1.isConnected;

      // Re-badge then dismiss (empty outbox) removes badge cleanly.
      tp.outboxState.setEntries(mkUpdEntry({ status: 'queued' }));
      tp.outboxState.ackAll();
      const dismissedBadge = Boolean(row1.querySelector('[data-part="outbox-badge"]'));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const ackH = row1.getBoundingClientRect().height;

      // paused_auth & authRequired also render Queued (tested on a queued create which stays visible across auth cache wipe).
      tp.outboxState.setEntries([{
        clientOpId: 'op-s2c-auth-create',
        storeId: 'default',
        door: 'two-way',
        dependsOn: [],
        preconditions: [],
        ops: [],
        baseSnapshot: {},
        status: 'queued',
        attempts: 0,
        createdAt: Date.now(),
        action: { kind: tp.tasksPlugin.ACTION_TASK_CREATE, payload: { id: 'task-s2c-auth-new', body: { title: 'Auth-paused queued item', priority: 1 } } },
      }]);
      const authStates = [];
      for (const [label, patch] of [
        ['paused_auth', { phase: 'paused_auth', authRequired: false }],
        ['authRequired', { phase: 'live', authRequired: true }],
      ]) {
        tp.setSync(patch);
        const b = document.querySelector('.tp-item-row[data-task-id="task-s2c-auth-new"] [data-part="outbox-badge"]');
        authStates.push({
          phase: label,
          text: b?.textContent?.trim() ?? '',
          state: b?.dataset.commitState ?? '',
        });
      }
      tp.outboxState.ackAll();
      tp.setSync({ phase: 'live', authRequired: false });

      return {
        baseH, f0Title, f0BadgeText, f0BadgeState, f0RowChildren, f0BadgeInTitle, f0PendH,
        f0CreateText, f0CreateState,
        parkedAttemptsSame, parkedAttemptsText, parkedAttemptsState,
        parkedProbeSame, parkedProbeText, parkedProbeState,
        phaseStates, authStates, ackedBadge, ackedConnected, dismissedBadge, ackH, cls: tp.getCls(),
      };
    })()`);

    assert.equal(ec1.f0Title, 'Queue item (frame-0)');
    assert.equal(ec1.f0BadgeText, 'Pending');
    assert.equal(ec1.f0BadgeState, 'pending');
    assert.equal(ec1.f0RowChildren, 4, 'EC1: .tp-item-row keeps exact 4-column grid children');
    assert.equal(ec1.f0BadgeInTitle, true, 'EC1: outbox badge mounts inside .tp-item-title');
    assert.ok(Math.abs(ec1.f0PendH - ec1.baseH) <= 1, `EC1: frame-0 row height shifted ${ec1.baseH} -> ${ec1.f0PendH}`);
    assert.equal(ec1.f0CreateText, 'Pending');
    assert.equal(ec1.f0CreateState, 'pending');
    assert.equal(ec1.parkedAttemptsSame, true, 'EC1: attempts>=1 reuses same <imp-badge> node');
    assert.equal(ec1.parkedAttemptsText, 'Queued');
    assert.equal(ec1.parkedAttemptsState, 'queued');
    assert.equal(ec1.parkedProbeSame, true, 'EC1: needsProbe reuses same <imp-badge> node');
    assert.equal(ec1.parkedProbeText, 'Queued');
    assert.equal(ec1.parkedProbeState, 'queued');
    for (const ps of ec1.phaseStates) {
      assert.equal(ps.connected, true, `EC1: ${ps.phase} keeps row connected`);
      assert.equal(ps.same, true, `EC1: ${ps.phase} reuses same <imp-badge> node`);
      assert.equal(ps.text, 'Queued', `EC1: ${ps.phase} renders Queued`);
      assert.equal(ps.state, 'queued', `EC1: ${ps.phase} state is queued`);
    }
    for (const as of ec1.authStates) {
      assert.equal(as.text, 'Queued', `EC1: ${as.phase} renders Queued`);
      assert.equal(as.state, 'queued', `EC1: ${as.phase} state is queued`);
    }
    assert.equal(ec1.ackedConnected, true, 'EC1: row remains connected on ack');
    assert.equal(ec1.ackedBadge, false, 'EC1: acked removes badge');
    assert.equal(ec1.dismissedBadge, false, 'EC1: dismiss removes badge');
    assert.ok(Math.abs(ec1.f0PendH - ec1.ackH) <= 1, `EC1: Pending->ack height shifted ${ec1.f0PendH} -> ${ec1.ackH}`);
    assert.ok(ec1.cls <= 0.01, `EC1: in-place Pending->Queued->ack CLS ${ec1.cls} > 0.01`);

    // EC2 & EC3: 409 conflict, failed, unknown, transitive dependsOn, multi-op chaining, task.decide & acked no-op with empty baseTasks.
    resetState('healthy');
    extraItems.push(
      { id: 't-cas-keep', title: 'Server keep v5', executor_id: 'local', source_id: 'tasks', source_label: 'Tasks', stage: 'queued', stage_label: 'Queued', raw_status: 'todo', priority: 1, stage_age_ms: 15_000, queued_bucket: 'ready', dispatch_parked: false, conflict_peeled: false, blocks_count: 0 },
      { id: 't-fail', title: 'Server fail v3', executor_id: 'local', source_id: 'tasks', source_label: 'Tasks', stage: 'queued', stage_label: 'Queued', raw_status: 'todo', priority: 1, stage_age_ms: 16_000, queued_bucket: 'ready', dispatch_parked: false, conflict_peeled: false, blocks_count: 0 },
      { id: 't-unk', title: 'Server unk v2', executor_id: 'local', source_id: 'tasks', source_label: 'Tasks', stage: 'queued', stage_label: 'Queued', raw_status: 'todo', priority: 1, stage_age_ms: 17_000, queued_bucket: 'ready', dispatch_parked: false, conflict_peeled: false, blocks_count: 0 },
      { id: 't-dep', title: 'Server dep v4', executor_id: 'local', source_id: 'tasks', source_label: 'Tasks', stage: 'queued', stage_label: 'Queued', raw_status: 'todo', priority: 2, stage_age_ms: 18_000, queued_bucket: 'ready', dispatch_parked: false, conflict_peeled: false, blocks_count: 0 },
      { id: 't-dec', title: 'Needs decision item', executor_id: 'local', source_id: 'tasks', source_label: 'Tasks', stage: 'queued', stage_label: 'Queued', raw_status: 'needs_decision', priority: 1, stage_age_ms: 19_000, queued_bucket: 'attention_blocked', dispatch_parked: false, conflict_peeled: false, blocks_count: 0 },
      { id: 't-long-badged', title: 'Very long pipeline item title exercising truncation next to Needs review and shared space badges without clipping or overflow', executor_id: 'local', source_id: 'tasks', source_label: 'Tasks', stage: 'working', stage_label: 'Working', raw_status: 'in_progress', priority: 0, stage_age_ms: 20_000, dispatch_parked: false, conflict_peeled: false, blocks_count: 0 },
    );
    await send('Page.reload', { ignoreCache: true });
    await waitFor(`Boolean(document.querySelector('.tp-item-row[data-task-id="t-cas-keep"]'))`, 'EC2/EC3 items loaded');

    const ec23 = await evalJs<Record<string, { title: string; stage: string; pri: string; badge: string; state: string; tone: string }>>(`(() => {
      const tp = window.__tp;
      const mk = (id, opId, status, kind, body, extra = {}) => ({
        clientOpId: opId,
        storeId: 'default',
        door: 'two-way',
        dependsOn: [],
        preconditions: [],
        ops: [],
        baseSnapshot: {},
        status,
        attempts: 0,
        createdAt: Date.now(),
        action: { kind, payload: { id, body, ...(extra.payloadExtra ?? {}) } },
        ...(extra.dependsOn ? { dependsOn: extra.dependsOn } : {}),
      });
      tp.outboxState.setEntries([
        mk('t-cas-keep', 'op-cas', 'conflict', tp.tasksPlugin.ACTION_TASK_UPDATE, { title: 'Local keep', status: 'done', priority: 0 }),
        mk('t-fail', 'op-fail', 'failed', tp.tasksPlugin.ACTION_TASK_UPDATE, { title: 'Local fail' }),
        mk('t-unk', 'op-unk', 'unknown', tp.tasksPlugin.ACTION_TASK_UPDATE, { title: 'Local unk' }),
        mk('t-dep', 'op-dep', 'queued', tp.tasksPlugin.ACTION_TASK_UPDATE, { title: 'Local dep' }, { dependsOn: ['op-cas'] }),
        mk('t-cas-keep', 'op-trans', 'queued', tp.tasksPlugin.ACTION_TASK_UPDATE, { title: 'Local trans' }, { dependsOn: ['op-dep'] }),
        mk('task-1', 'op-ch1', 'queued', tp.tasksPlugin.ACTION_TASK_UPDATE, { title: 'Chained item v2' }),
        mk('task-1', 'op-ch2', 'queued', tp.tasksPlugin.ACTION_TASK_UPDATE, { priority: 0, status: 'in_progress' }),
        mk('t-dec', 'op-dec', 'queued', tp.tasksPlugin.ACTION_TASK_DECIDE, { action: 'resolve', answer: 'Ship' }, { payloadExtra: { resume_status: 'in_progress' } }),
        mk('task-2', 'op-ack', 'acked', tp.tasksPlugin.ACTION_TASK_UPDATE, { expected_version: 1, title: 'Stale ack title' }),
        mk('t-long-badged', 'op-long', 'conflict', tp.tasksPlugin.ACTION_TASK_UPDATE, { title: 'Should not overwrite long title' }),
      ]);
      const read = (id) => {
        const r = document.querySelector('.tp-item-row[data-task-id="' + id + '"]');
        const b = r?.querySelector('[data-part="outbox-badge"]');
        return {
          title: r?.querySelector('.tp-item-title-text')?.textContent?.trim() ?? '',
          stage: r?.querySelector('.tp-item-stage')?.textContent?.trim() ?? '',
          pri: r?.querySelector('.tp-item-pri')?.textContent?.trim() ?? '',
          badge: b?.textContent?.trim() ?? '',
          state: b?.dataset.commitState ?? '',
          tone: b?.getAttribute('tone') ?? '',
        };
      };
      return {
        cas: read('t-cas-keep'),
        fail: read('t-fail'),
        unk: read('t-unk'),
        dep: read('t-dep'),
        chain: read('task-1'),
        dec: read('t-dec'),
        ack: read('task-2'),
      };
    })()`);

    assert.equal(ec23['cas']?.title, 'Server keep v5', 'EC2: 409 conflict preserves server title');
    assert.equal(ec23['cas']?.badge, 'Needs review');
    assert.equal(ec23['cas']?.state, 'review');
    assert.equal(ec23['cas']?.tone, 'warn');
    assert.equal(ec23['fail']?.title, 'Server fail v3', 'EC2: failed op preserves server title');
    assert.equal(ec23['fail']?.badge, 'Needs review');
    assert.equal(ec23['fail']?.tone, 'danger');
    assert.equal(ec23['unk']?.title, 'Server unk v2', 'EC2: unknown op preserves server title');
    assert.equal(ec23['unk']?.badge, 'Needs review');
    assert.equal(ec23['unk']?.tone, 'warn');
    assert.equal(ec23['dep']?.title, 'Server dep v4', 'EC2: transitive dependsOn preserves server title');
    assert.equal(ec23['dep']?.badge, 'Queued');
    assert.equal(ec23['dep']?.state, 'queued');
    assert.equal(ec23['chain']?.title, 'Chained item v2', 'EC3: sequential task.update ops chain title');
    assert.equal(ec23['chain']?.pri, 'P0', 'EC3: sequential task.update ops chain priority');
    assert.equal(ec23['chain']?.stage, 'Working', 'EC3: sequential task.update ops chain status->stage');
    assert.equal(ec23['chain']?.badge, 'Pending');
    assert.equal(ec23['dec']?.stage, 'Working', 'EC3: queued task.decide resolve updates stage');
    assert.equal(ec23['dec']?.badge, 'Pending');
    assert.equal(ec23['ack']?.title, 'Working item', 'EC3: acked op with expected_version:1 does not overwrite server row');
    assert.equal(ec23['ack']?.badge, '', 'EC3: acked op leaves no badge');

    // EC4: Multi-space storeId isolation (personal vs team-a with colliding id shared-1) + space badge coexistence.
    spacePipelines = {
      personal: () => ({
        ...buildPipeline('24h'),
        store_id: 'personal',
        items: [
          { id: 'shared-1', title: 'Personal space task', executor_id: 'local', source_id: 'tasks', source_label: 'Tasks', stage: 'queued', stage_label: 'Queued', raw_status: 'todo', priority: 1, stage_age_ms: 10_000, queued_bucket: 'ready', dispatch_parked: false, conflict_peeled: false, blocks_count: 0 },
          { id: 't-long-pers', title: 'Long personal title with Needs review commit badge verifying truncation and zero clipping', executor_id: 'local', source_id: 'tasks', source_label: 'Tasks', stage: 'working', stage_label: 'Working', raw_status: 'in_progress', priority: 0, stage_age_ms: 12_000, dispatch_parked: false, conflict_peeled: false, blocks_count: 0 },
        ],
        items_total: 2,
      }),
      'team-a': () => ({
        ...buildPipeline('24h'),
        store_id: 'team-a',
        items: [
          { id: 'shared-1', title: 'Team Alpha very long shared space task title exercising space badge plus commit badge coexistence', executor_id: 'local', source_id: 'tasks', source_label: 'Tasks', stage: 'working', stage_label: 'Working', raw_status: 'in_progress', priority: 1, stage_age_ms: 20_000, dispatch_parked: false, conflict_peeled: false, blocks_count: 0 },
        ],
        items_total: 1,
      }),
    };
    await evalJs(`(() => {
      window.__tp.outboxState.ackAll();
      window.__tp.setSpaces([
        { id: 'personal', displayName: 'Personal', isPrimary: true, isShared: false, health: 'live' },
        { id: 'team-a', displayName: 'Team Alpha', isShared: true, health: 'live' },
      ]);
      window.__tp.board.refresh();
    })()`);
    await waitFor(`document.querySelectorAll('.tp-item-row[data-task-id="shared-1"]').length === 2`, 'EC4 multi-space rows loaded');

    const ec4 = await evalJs<{
      defStep: { persTitle: string; persBadge: string; teamTitle: string; teamBadge: string; teamSpaceBadge: boolean };
      teamStep: { persTitle: string; persBadge: string; teamTitle: string; teamBadge: string; teamSpaceBadge: boolean };
    }>(`(() => {
      const tp = window.__tp;
      const readSpace = (sid) => {
        const r = document.querySelector('.tp-item-row[data-store-id="' + sid + '"][data-task-id="shared-1"]');
        return {
          title: r?.querySelector('.tp-item-title-text')?.textContent?.trim() ?? '',
          badge: r?.querySelector('[data-part="outbox-badge"]')?.textContent?.trim() ?? '',
          spaceBadge: Boolean(r?.querySelector('[data-space-badge="true"]')),
        };
      };
      // Empty storeId normalizes to activeStoreId ('personal') and touches only personal's shared-1.
      tp.outboxState.setEntries([{
        clientOpId: 'op-ms-pers',
        storeId: '',
        door: 'two-way',
        dependsOn: [],
        preconditions: [],
        ops: [],
        baseSnapshot: {},
        status: 'queued',
        attempts: 0,
        createdAt: Date.now(),
        action: { kind: tp.tasksPlugin.ACTION_TASK_UPDATE, payload: { id: 'shared-1', body: { title: 'Personal edited' } } },
      }]);
      const p1 = readSpace('personal');
      const t1 = readSpace('team-a');

      // Team-scoped op touches only team-a's shared-1; both space badge and outbox badge coexist.
      tp.outboxState.setEntries([
        {
          clientOpId: 'op-ms-team',
          storeId: 'team-a',
          door: 'two-way',
          dependsOn: [],
          preconditions: [],
          ops: [],
          baseSnapshot: {},
          status: 'conflict',
          attempts: 1,
          createdAt: Date.now(),
          action: { kind: tp.tasksPlugin.ACTION_TASK_UPDATE, payload: { id: 'shared-1', body: { title: 'Team conflict overwrite' } } },
        },
        {
          clientOpId: 'op-ms-long',
          storeId: 'personal',
          door: 'two-way',
          dependsOn: [],
          preconditions: [],
          ops: [],
          baseSnapshot: {},
          status: 'queued',
          attempts: 0,
          createdAt: Date.now(),
          action: { kind: tp.tasksPlugin.ACTION_TASK_UPDATE, payload: { id: 't-long-pers', body: { title: 'Long personal title with Pending commit badge verifying truncation and zero clipping' } } },
        },
      ]);
      const p2 = readSpace('personal');
      const t2 = readSpace('team-a');
      return {
        defStep: { persTitle: p1.title, persBadge: p1.badge, teamTitle: t1.title, teamBadge: t1.badge, teamSpaceBadge: t1.spaceBadge },
        teamStep: { persTitle: p2.title, persBadge: p2.badge, teamTitle: t2.title, teamBadge: t2.badge, teamSpaceBadge: t2.spaceBadge },
      };
    })()`);

    assert.equal(ec4.defStep.persTitle, 'Personal edited');
    assert.equal(ec4.defStep.persBadge, 'Pending');
    assert.match(ec4.defStep.teamTitle, /^Team Alpha very long shared space/);
    assert.equal(ec4.defStep.teamBadge, '', 'EC4: personal op must not badge team-a row');
    assert.equal(ec4.defStep.teamSpaceBadge, true, 'EC4: team-a space badge stays intact');
    assert.equal(ec4.teamStep.persTitle, 'Personal space task');
    assert.equal(ec4.teamStep.persBadge, '', 'EC4: team-a op must not badge personal row');
    assert.match(ec4.teamStep.teamTitle, /^Team Alpha very long shared space/, 'EC4: team-a 409 preserves server title');
    assert.equal(ec4.teamStep.teamBadge, 'Needs review');
    assert.equal(ec4.teamStep.teamSpaceBadge, true, 'EC4: space badge and outbox badge coexist');

    // EC5: Row density, clipping, overlap, nested interactive elements & LTR/RTL at 375x812, 443x862, and 1440x900.
    for (const vp of [
      { w: 375, h: 812, mobile: true, maxRowH: 56, shot: 'tp_outbox_375.png' },
      { w: 443, h: 862, mobile: true, maxRowH: 56, shot: 'tp_outbox_443.png' },
      { w: 1440, h: 900, mobile: false, maxRowH: 40, shot: 'tp_outbox_1440.png' },
    ]) {
      await send('Emulation.setDeviceMetricsOverride', { width: vp.w, height: vp.h, deviceScaleFactor: vp.mobile ? 2 : 1, mobile: vp.mobile });
      await send('Emulation.setTouchEmulationEnabled', vp.mobile ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
      for (const dir of ['ltr', 'rtl'] as const) {
        await evalJs(`document.documentElement.dir = ${JSON.stringify(dir)}; new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
        const geo = await evalJs<{
          overflow: number;
          rowHeights: number[];
          nestedInteractive: number;
          badgeCount: number;
          clipped: string[];
          overlaps: string[];
        }>(`(() => {
          const root = document.querySelector('.tp-root');
          const sc = document.querySelector('#pane-tasks .imp-tasks-scroll');
          const rows = [...document.querySelectorAll('.tp-item-row')];
          const clipped = [];
          const overlaps = [];
          let badgeCount = 0;
          let nestedInteractive = 0;
          for (const r of rows) {
            nestedInteractive += r.querySelectorAll('a, button, input, select, textarea, [tabindex]').length;
            const rr = r.getBoundingClientRect();
            const titleEl = r.querySelector('.tp-item-title');
            const tr = titleEl.getBoundingClientRect();
            const ob = r.querySelector('[data-part="outbox-badge"]');
            const sb = r.querySelector('[data-space-badge="true"]');
            if (ob) {
              badgeCount += 1;
              const br = ob.getBoundingClientRect();
              if (br.width <= 0 || br.height <= 0 || br.height > 24 || ob.scrollWidth > ob.clientWidth + 1 || br.left < tr.left - 1.5 || br.right > tr.right + 1.5 || br.top < rr.top - 1.5 || br.bottom > rr.bottom + 1.5) {
                clipped.push(r.dataset.taskId + ':' + JSON.stringify({ br, tr, rr }));
              }
              if (sb) {
                const sr = sb.getBoundingClientRect();
                if (sr.left < tr.left - 1.5 || sr.right > tr.right + 1.5) {
                  clipped.push('space:' + r.dataset.taskId);
                }
                const xOv = Math.min(br.right, sr.right) - Math.max(br.left, sr.left);
                const yOv = Math.min(br.bottom, sr.bottom) - Math.max(br.top, sr.top);
                if (xOv > 0.5 && yOv > 0.5) overlaps.push(r.dataset.taskId);
              }
            }
          }
          return {
            overflow: Math.max(
              document.documentElement.scrollWidth - document.documentElement.clientWidth,
              sc ? sc.scrollWidth - sc.clientWidth : 0,
              root ? root.scrollWidth - root.clientWidth : 0,
            ),
            rowHeights: rows.map((r) => Math.round(r.getBoundingClientRect().height)),
            nestedInteractive,
            badgeCount,
            clipped,
            overlaps,
          };
        })()`);
        const tag = `S2c@${vp.w}:${dir}`;
        assert.ok(geo.overflow <= 0, `${tag} overflow=${geo.overflow}`);
        assert.ok(geo.rowHeights.length >= 3 && geo.rowHeights.every((h) => h > 0 && h <= vp.maxRowH), `${tag} rowHeights=${geo.rowHeights.join(',')}`);
        assert.equal(geo.nestedInteractive, 0, `${tag} zero nested interactive elements inside button.tp-item-row`);
        assert.equal(geo.badgeCount, 2, `${tag} both personal Pending and team-a Needs review badges rendered`);
        assert.deepEqual(geo.clipped, [], `${tag} zero badge clipping`);
        assert.deepEqual(geo.overlaps, [], `${tag} zero space/outbox badge overlap`);
        if (dir === 'ltr') await capture(vp.shot);
      }
    }

    // Empty-outbox fast path clears all stale badges.
    await evalJs(`(() => { document.documentElement.dir = 'ltr'; window.__tp.outboxState.ackAll(); window.__tp.setSpaces([]); })()`);
    assert.equal(await evalJs<number>(`document.querySelectorAll('.tp-item-row [data-part="outbox-badge"]').length`), 0, 'EC5: empty outbox clears all stale badges');

    assert.deepEqual(badHttp, [], 'zero 404/503 HTTP responses');
    assert.deepEqual(errors, [], 'zero uncaught page errors');
  });
});
