// Headless Chrome CDP tests for Tasks M2.1 + 7-slot nav geometry, badge contrast & Back unwinding.
import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http';
import { dirname, extname, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { stopChromeAndCleanProfile } from '../../../../clients/web/tests/craft_tier_a.ts';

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
  if (clean === '/theme/theme.css') return resolve(REPO_ROOT, 'clients/web/dist/theme.css');
  if (clean.startsWith('/core/host/')) {
    return resolve(REPO_ROOT, 'clients/web/core/host/dist', `${clean.slice('/core/host/'.length).replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/core/transports/')) {
    return resolve(REPO_ROOT, 'clients/web/core/transports/dist', `${clean.slice('/core/transports/'.length).replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/core/webmcp/')) {
    return resolve(REPO_ROOT, 'clients/web/core/webmcp/dist', `${clean.slice('/core/webmcp/'.length).replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/core/')) return resolve(REPO_ROOT, 'clients/web/core/dist', `${clean.slice('/core/'.length).replace(/\.js$/, '')}.js`);
  if (clean.startsWith('/components/')) {
    const rest = clean.slice('/components/'.length);
    if (rest.endsWith('.css')) return resolve(REPO_ROOT, 'clients/web/components', rest);
    return resolve(REPO_ROOT, 'clients/web/components/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/theme/')) {
    const rest = clean.slice('/theme/'.length);
    if (rest.endsWith('.css')) return resolve(REPO_ROOT, 'clients/web/theme', rest);
    return resolve(REPO_ROOT, 'clients/web/theme/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/workbench/')) {
    const rest = clean.slice('/workbench/'.length);
    if (rest.endsWith('.css')) return resolve(REPO_ROOT, 'packages/workbench/ui', rest);
    return resolve(REPO_ROOT, 'packages/workbench/ui/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/tasks/')) {
    const rest = clean.slice('/tasks/'.length);
    if (rest.endsWith('.css')) return resolve(REPO_ROOT, 'packages/tasks/ui', rest);
    return resolve(REPO_ROOT, 'packages/tasks/ui/dist', `${rest.replace(/\.js$/, '')}.js`);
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
  <link rel="stylesheet" href="/components/popover.css" />
  <link rel="stylesheet" href="/components/callout.css" />
  <link rel="stylesheet" href="/components/button.css" />
  <link rel="stylesheet" href="/components/badge.css" />
  <link rel="stylesheet" href="/components/icon.css" />
  <link rel="stylesheet" href="/components/section.css" />
  <link rel="stylesheet" href="/components/decision_card.css" />
  <link rel="stylesheet" href="/components/select.css" />
  <link rel="stylesheet" href="/components/skeleton.css" />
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
    import * as clientMod from '/core/host/client.js';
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
      pageHooks: [{ id: 'agents', indicator: agentsIndicator }],
      composer: {
        commandId: 'swarm.message.send',
        targetPageId: 'chat',
        detailParam: 'thread',
        supportsAttachments: true,
      },
    };

    const quotaIndicator = reactiveMod.signal({
      tone: 'ok',
      tooltip: 'Quota',
      ariaLabel: 'Quota',
    });
    const quotaContrib = {
      plugin: 'models',
      pageHooks: [{ id: 'quota', indicator: quotaIndicator }],
    };

    const flywheelCount = reactiveMod.signal(110);
    const flywheelIndicator = reactiveMod.computed(() => ({
      tone: 'accent',
      count: flywheelCount.value,
      tooltip: 'Flywheel',
      ariaLabel: 'Flywheel',
    }));
    let removeFlywheel = null;
    let removeViews = null;

    const mounted = wb.mountWorkbench(root, {
      client,
      connectEvents: false,
      loadPlugins: false,
      initialPages: [
        {
          id: 'chat',
          plugin: 'swarm',
          title: 'Chat',
          icon: 'message-circle',
          nav: 'primary',
          navOrder: 20,
          defaultPriority: 10,
          layout: 'split',
          widget: 'swarm.feed',
          detailWidget: 'swarm.thread',
          detailTitle: 'Thread',
          detailParam: 'thread',
          params: ['channel', 'thread', 'q', 'filter'],
          scopeParam: 'channel',
          filterParams: ['q', 'filter'],
          unwindParams: ['thread'],
        },
        {
          id: 'tasks',
          plugin: 'tasks',
          title: 'Tasks',
          icon: 'check-square',
          nav: 'primary',
          navOrder: 30,
          defaultPriority: 20,
          layout: 'split',
          widget: 'tasks.board',
          detailWidget: 'tasks.detail',
          detailTitle: 'Task',
          detailParam: 'task',
          params: ['task', 'tab', 'scope', 'focus', 'status', 'filter', 'q', 'window', 'stage', 'section', 'lens', 'horizon'],
          paramDefaults: { status: 'all' },
          filterParams: ['tab', 'scope', 'status', 'filter', 'q', 'window', 'stage', 'section', 'lens', 'horizon'],
          keepInactiveFilters: true,
          unwindParams: ['task', 'focus'],
          split: { ratios: [0.58, 0.42], minSizesPx: [340, 320], persistKey: 'tasks.split' },
        },
        {
          id: 'agents',
          plugin: 'swarm',
          title: 'Agents',
          icon: 'cat',
          nav: 'primary',
          navOrder: 40,
          defaultPriority: 40,
          widget: 'swarm.agents',
          params: ['agent', 'human', 'focus', 'status', 'q'],
          unwindParams: ['agent', 'human', 'focus'],
        },
        {
          id: 'quota',
          plugin: 'models',
          title: 'Quota',
          icon: 'gauge',
          nav: 'primary',
          navOrder: 50,
          defaultPriority: 50,
          widget: 'models.quota',
          params: ['tab', 'window', 'scope', 'focus', 'pool', 'model', 'q'],
          unwindParams: ['focus', 'pool', 'model'],
        },
      ],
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
          const unregPage = mounted.registerPage({
            id: 'flywheel',
            plugin: 'flywheel',
            title: 'Flywheel',
            icon: 'pinwheel',
            nav: 'primary',
            navOrder: 35,
            defaultPriority: 30,
            widget: 'flywheel.dashboard',
            params: ['tab', 'window', 'scope', 'focus'],
          });
          const unregHook = mounted.registerPlugin({
            plugin: 'flywheel',
            pageHooks: [{ id: 'flywheel', indicator: flywheelIndicator }],
          });
          removeFlywheel = () => { unregHook(); unregPage(); };
        } else if (!enable && removeFlywheel) {
          removeFlywheel();
          removeFlywheel = null;
        }
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      },
      setViewsSlot: async (enable) => {
        if (enable && !removeViews) {
          removeViews = mounted.registerPage({
            id: 'views',
            plugin: 'views',
            title: 'Views',
            icon: 'eye',
            ariaLabel: 'Views',
            nav: 'primary',
            navOrder: 45,
            defaultPriority: 910,
            widget: 'views.catalog',
            params: ['view_id', 'tab', 'section', 'origin', 'status', 'workspace', 'q'],
          });
        } else if (!enable && removeViews) {
          removeViews();
          removeViews = null;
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
      refreshSummary: async () => {
        await tasksHandle.watcher.refresh(true);
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      },
      tasksSummaryPath,
      registerDetailForScrollTest: () => {
        const syncSig = reactiveMod.signal({ state: 'live', lastSeq: 1, pendingOps: 0, storeId: 'default', lastError: null });
        const roErrs = [];
        window.addEventListener('error', (e) => {
          if (String(e.message || '').includes('ResizeObserver')) roErrs.push(String(e.message));
        });
        let detailHandle = null;
        const scopedSubs = new Set();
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
            subscribeScopedDelta: (_filter, fn) => { scopedSubs.add(fn); return () => scopedSubs.delete(fn); },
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
          emitTaskDelta: (id) => {
            const ev = { kind: 'delta', storeId: 'default', ops: [{ kind: 'put_node', node: { id, tags: ['task'], owner: 'human:a', body: {}, version: 2, updated_at: 2 } }] };
            for (const fn of scopedSubs) fn(ev);
          },
          refresh: () => detailHandle?.refresh(),
        };
      },
    };
    window.__tasksM21Ready = true;
  </script>
</body>
</html>`;

const S4B_HARNESS_HTML = `<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover" />
  <title>Tasks S4b CDP</title>
  <script type="importmap">{"imports":{"@imp/core/":"/core/","@imp/components/":"/components/","@imp/theme":"/theme/index.js","@imp/theme/":"/theme/"}}</script>
  ${['/theme/theme', '/theme/themes/default', '/theme/themes/terminal-one-dark',
    ...['button', 'badge', 'chip', 'confirm_gate', 'dialog', 'drawer', 'filter_box', 'icon', 'input', 'markdown', 'section', 'select', 'skeleton', 'state_card', 'toast'].map((c) => `/components/${c}`),
    '/tasks/tasks'].map((h) => `<link rel="stylesheet" href="${h}.css" />`).join('')}
  <style>
    html, body, #shell { block-size: 100%; inline-size: 100%; margin: 0; overflow: hidden; background: var(--imp-surface-2); }
    #shell { display: flex; flex-direction: column; }
    #split { flex: 1 1 auto; min-block-size: 0; min-inline-size: 0; display: flex; }
    #pane-tasks { flex: 1 1 58%; min-inline-size: 0; min-block-size: 0; display: flex; }
    #pane-task-detail { flex: 0 0 42%; min-inline-size: 0; min-block-size: 0; display: flex; background: var(--imp-surface-1); border-inline-start: 1px solid var(--imp-border-subtle); box-sizing: border-box; }
    #pane-task-detail[hidden] { display: none; }
    #pane-tasks > *, #pane-task-detail > * { flex: 1 1 auto; min-inline-size: 0; min-block-size: 0; }
    @media (max-width: 767px) {
      #split[data-has-task='true'] > #pane-tasks { display: none; }
      #split[data-has-task='true'] > #pane-task-detail { flex: 1 1 100%; border-inline-start: 0; }
    }
  </style>
</head>
<body>
  <div id="shell" data-widget="workbench.shell">
    <div id="split">
      <div id="pane-tasks" data-widget-slot="tasks.board"></div>
      <div id="pane-task-detail" data-widget-slot="tasks.detail" hidden></div>
    </div>
  </div>
  <script type="module">
    import * as clientMod from '/core/host/client.js';
    import * as idbMod from '/core/idb.js';
    import * as reactive from '/core/reactive.js';
    import * as theme from '/theme/theme.js';
    import { createOfflineCache, OFFLINE_CACHE_SYMBOL } from '/workbench/offline_cache.js';
    import * as tasksPlugin from '/tasks/index.js';

    theme.bootstrapTheme();
    theme.setTheme({ theme: 'terminal-one-dark', scheme: 'dark', contrast: 'normal' }, { persist: false });

    const shifts = [];
    const po = new PerformanceObserver((list) => {
      for (const e of list.getEntries()) {
        if (e.hadRecentInput) continue;
        const srcs = (e.sources || []).map((s) => {
          const n = s.node;
          if (!n || !n.tagName) return 'unknown';
          return n.tagName.toLowerCase() + (n.className ? '.' + String(n.className).trim().split(/\\s+/)[0] : '');
        });
        shifts.push({ value: e.value, srcs, t: performance.now() });
      }
    });
    po.observe({ type: 'layout-shift', buffered: false });

    const flashes = [];
    let watchFlashes = true;
    const mo = new MutationObserver((records) => {
      if (!watchFlashes) return;
      for (const rec of records) {
        for (const node of rec.addedNodes) {
          if (!(node instanceof HTMLElement)) continue;
          const txt = node.textContent || '';
          if (txt.includes('Loading tasks') || txt.includes('Fetching task details')) {
            flashes.push('text:' + txt.slice(0, 40));
          }
          if (node.tagName === 'IMP-STATE-CARD' || node.querySelector('imp-state-card')) {
            flashes.push('state-card');
          }
          if (node.tagName === 'IMP-SKELETON' || node.querySelector('imp-skeleton')) {
            flashes.push('skeleton');
          }
        }
      }
    });
    mo.observe(document.getElementById('split'), { childList: true, subtree: true });

    const lifeAc = new AbortController();
    const client = clientMod.createImpClient({ baseUrl: location.origin, instanceId: 'inst-s4b', mode: 'cookie' });
    const part = { instanceId: 'inst-s4b', principalHash: 'ph-alice', storeId: 'default', signal: lifeAc.signal };
    const offlineCache = createOfflineCache({ idb: idbMod.createIdbStorage(part), client, ...part });
    globalThis[OFFLINE_CACHE_SYMBOL] = offlineCache;

    const qs = new URLSearchParams(location.search);
    let params = { view: 'tasks', selfId: 'alice', ...Object.fromEntries(qs.entries()) };
    const subs = new Set();
    const viewSig = reactive.signal(params.view || 'tasks');
    const settingsSig = reactive.signal(null);
    const syncSig = reactive.signal({ storeId: 'default', phase: 'hydrating', lastSeq: 0, pendingCount: 0, conflictCount: 0, unknownCount: 0, uiUpdateAvailable: null, lastSyncedAt: null, authRequired: false });
    const localMap = new Map();
    const makeCtx = (paneId, sig) => ({
      paneId,
      params: {
        get value() { return params; },
        peek: () => params,
        subscribe: (fn) => { subs.add(fn); return () => subs.delete(fn); },
      },
      state: {
        sync: syncSig,
        local: (_scope, key, init) => {
          if (!localMap.has(key)) localMap.set(key, reactive.signal(init));
          return localMap.get(key);
        },
      },
      theme: reactive.signal({ id: 'terminal-one-dark', scheme: 'dark', contrast: 'normal', density: 1, textScale: 1, motionScale: 1, reducedMotion: false, forcedColors: false }),
      owner: { id: paneId, onError: () => {} },
      signal: sig,
      registerCommand: () => {},
      dispatch: async (cmd, args) => {
        if (cmd === 'workbench.navigate' && args) navigate(args);
        return { ok: true, value: undefined };
      },
    });

    const splitEl = document.getElementById('split');
    const boardSlot = document.getElementById('pane-tasks');
    const detailSlot = document.getElementById('pane-task-detail');
    const factories = new Map();
    let boardAc = null;
    let detailAc = null;

    function syncDetailSlot() {
      const hasTask = Boolean(params.task && String(params.task).trim());
      splitEl.dataset.hasTask = hasTask ? 'true' : 'false';
      detailSlot.hidden = !hasTask;
      if (hasTask && !detailAc) {
        detailAc = new AbortController();
        factories.get('tasks.detail')(detailSlot, makeCtx('slot:tasks.detail', detailAc.signal));
      } else if (!hasTask && detailAc) {
        detailAc.abort();
        detailAc = null;
        detailSlot.replaceChildren();
      }
    }

    function navigate(next) {
      params = { ...params, ...next };
      for (const [k, v] of Object.entries(params)) {
        if (v === '' || v === undefined || v === null) delete params[k];
      }
      const u = new URLSearchParams();
      for (const [k, v] of Object.entries(params)) {
        if (k !== 'selfId') u.set(k, String(v));
      }
      history.replaceState(null, '', '/?' + u.toString());
      viewSig.value = params.view || 'tasks';
      for (const fn of [...subs]) fn(params);
      syncDetailSlot();
    }

    const host = { signal: lifeAc.signal, document, view: viewSig, client, state: { sync: syncSig }, offlineCache, getViewerUserName: () => 'alice', navigate };
    let navHandle = null;
    reactive.batch(() => {
      tasksPlugin.registerWidgets({ register(mf, o) { factories.set(mf.kind, o.factory); return () => {}; } }, host);
      navHandle = tasksPlugin.createTasksNavPlugin({ client, state: { sync: syncSig }, offlineCache, settingsSnapshot: settingsSig, view: viewSig, registerPlugin: () => () => {} });
    });

    boardAc = new AbortController();
    factories.get('tasks.board')(boardSlot, makeCtx('slot:tasks.board', boardAc.signal));
    syncDetailSlot();

    // Simulate realistic boot SSE hydration + initial settings arrival.
    setTimeout(() => {
      syncSig.value = { ...syncSig.peek(), phase: 'live', lastSeq: 0, lastSyncedAt: null };
      syncSig.value = { ...syncSig.peek(), phase: 'live', lastSeq: 12, lastSyncedAt: Date.now() };
      settingsSig.value = {
        sections: [{ id: 'tasks', fields: [{ path: 'plugins.tasks.badge.preset', effectiveValue: 'in_progress' }] }],
      };
    }, 30);

    window.__s4b = {
      navigate,
      offlineCache,
      tasksPlugin,
      client,
      syncSig,
      getParams: () => ({ ...params }),
      resetShifts: () => { po.takeRecords(); shifts.length = 0; },
      readShifts: () => {
        for (const e of po.takeRecords()) {
          if (!e.hadRecentInput) shifts.push({ value: e.value, srcs: [], t: performance.now() });
        }
        return {
          total: Number(shifts.reduce((a, s) => a + s.value, 0).toFixed(5)),
          entries: shifts.slice(),
        };
      },
      resetFlashes: (on = true) => { mo.takeRecords(); flashes.length = 0; watchFlashes = on; },
      readFlashes: () => flashes.slice(),
      remountBoard: () => {
        boardAc?.abort();
        boardSlot.replaceChildren();
        boardAc = new AbortController();
        factories.get('tasks.board')(boardSlot, makeCtx('slot:tasks.board', boardAc.signal));
      },
      overflow: () => {
        const docOv = document.documentElement.scrollWidth - document.documentElement.clientWidth;
        const sc = document.querySelector('.imp-tasks-scroll');
        const det = document.querySelector('.imp-tasks-detail');
        return {
          doc: Math.max(0, docOv),
          board: sc ? Math.max(0, sc.scrollWidth - sc.clientWidth) : 0,
          detail: det ? Math.max(0, det.scrollWidth - det.clientWidth) : 0,
        };
      },
      dispose: () => {
        detailAc?.abort();
        boardAc?.abort();
        navHandle?.dispose();
        lifeAc.abort();
      },
    };
    window.__s4bReady = true;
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
  let s4bMode = false;
  let s4bDelayMs = 0;
  let s4bReqs: Array<{ url: string; inm: string | null; status: number }> = [];
  const pageErrors: string[] = [];
  const consoleErrors: string[] = [];

  const s4bRow = (id: string, title: string, extra: Record<string, unknown> = {}) => ({
    id, title, summary: `Concise summary for ${id}.`, status: 'in_progress', priority: 1,
    owner: 'agent:worker-1', channel: 'main', tags: ['tasks', 'ui'], version: 2, updated_at: detailTs, ...extra,
  });
  const s4bTasks = [
    s4bRow('t-s4b-root', 'Instant loads roadmap', { is_container: true, children_ids: ['t-s4b-1', 't-s4b-2'] }),
    s4bRow('t-s4b-1', 'Wire frame-0 Tasks SWR', {
      parent_id: 't-s4b-root', parent_title: 'Instant loads roadmap', status: 'needs_decision', attention_reason: 'decision',
      attention: { reason: 'decision', ask: 'Choose LRU size', unblocks_count: 1, since_ms: detailTs, inline_actions: ['decide'] },
      decision: {
        id: 'dec-s4b-1', kind: 'choice', question: 'Choose LRU size', why_blocked: 'Bounds warm detail memory on mobile.',
        options: ['4 items', '8 items'], recommendation: '8 items', requested_by: 'agent:worker-1', requested_at_ms: detailTs,
      },
      description: 'Full description for t-s4b-1 covering synchronous peekPage SWR and ETag revalidation.',
    }),
    s4bRow('t-s4b-2', 'Seed detail from board row', {
      parent_id: 't-s4b-root', parent_title: 'Instant loads roadmap', owner: 'agent:worker-2',
      description: 'Full description for t-s4b-2 covering zero-flash board-row seeding and scoped wipes.',
    }),
    s4bRow('t-s4b-3', 'Cold unseeded body task', { owner: 'agent:worker-3' }),
  ];
  const sendS4bJson = (req: IncomingMessage, res: ServerResponse, etag: string, body: unknown, delayMs = s4bDelayMs): void => {
    const url = req.url ?? '/';
    const rawInm = req.headers['if-none-match'];
    const inm = typeof rawInm === 'string' ? rawInm : null;
    const status = inm === etag ? 304 : 200;
    s4bReqs.push({ url, inm, status });
    const finish = (): void => {
      if (res.destroyed) return;
      if (status === 304) {
        res.writeHead(304, { etag, 'cache-control': 'private, no-cache', vary: 'Cookie' });
        res.end();
        return;
      }
      res.writeHead(200, { 'content-type': MIME['.json'], etag, 'cache-control': 'private, no-cache', vary: 'Cookie' });
      res.end(JSON.stringify(body));
    };
    if (delayMs > 0) setTimeout(finish, delayMs);
    else finish();
  };

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required for IMP_REQUIRE_CDP=1');
    server = createServer((req: IncomingMessage, res: ServerResponse) => {
      const path = (req.url ?? '/').split('?')[0] ?? '/';
      if (path === '/') {
        res.writeHead(200, { 'content-type': MIME['.html'] });
        res.end(s4bMode ? S4B_HARNESS_HTML : HARNESS_HTML);
        return;
      }
      if (s4bMode && path === '/api/tasks/summary') {
        sendS4bJson(req, res, 'W/"tasks:alice:sum12"', {
          ok: true, count: 2, hidden: false, preset: 'in_progress', tone: 'accent', cap: 99,
          default_tab: 'pipeline', in_progress_count: 2, total: s4bTasks.length,
          needs_you_counts: { total: 1, decision: 1, review: 0, triage: 0, stalled: 0 },
        });
        return;
      }
      if (s4bMode && path === '/api/tasks/pipeline') {
        sendS4bJson(req, res, 'W/"tasks:alice:pipe12"', {
          window: '24h', source: 'all', executor: 'all', now_ms: detailTs, warming: false, truncated: false,
          control_endpoint: '/api/tasks/pipeline/control',
          capabilities: { dispatch_control: true, train_control: false, swarm_enabled: true, flywheel_enabled: false, flywheel_running: false },
          summary: { active_wip: 2, queued: 0, ready: 0, working: 2, in_review: 0, approved: 0, submitted: 0, landed_in_window: 0, workers_active: 2, workers_max: null, reviewers_active: 0, cycle_sample_count: 0, median_cycle_ms: null, p90_cycle_ms: null },
          stages: [],
          lane_health: {
            circuit_breaker: { configured: true, state: 'closed', label: 'OK', parked_count: 0, parked_items: [], circuit_open: false, external_pause_active: false },
            submit_lane: { configured: false, controls_enabled: false, state: 'unconfigured', paused: false, queued: 0 },
            promote_lane: { configured: false, controls_enabled: false, state: 'unconfigured', paused: false, promoting: 0 },
            merge_train: null,
          },
          items: [
            { id: 't-s4b-1', title: 'Wire frame-0 Tasks SWR', executor_id: 'local', source_id: 'tasks', source_label: 'Tasks', stage: 'queued', stage_label: 'Queued', raw_status: 'needs_decision', priority: 1, stage_age_ms: 10_000, dispatch_parked: false, conflict_peeled: false, blocks_count: 1 },
            { id: 't-s4b-2', title: 'Seed detail from board row', executor_id: 'local', source_id: 'tasks', source_label: 'Tasks', stage: 'working', stage_label: 'Working', raw_status: 'in_progress', priority: 1, stage_age_ms: 10_000, dispatch_parked: false, conflict_peeled: false, blocks_count: 0 },
            { id: 't-s4b-3', title: 'Cold unseeded body task', executor_id: 'local', source_id: 'tasks', source_label: 'Tasks', stage: 'working', stage_label: 'Working', raw_status: 'in_progress', priority: 1, stage_age_ms: 10_000, dispatch_parked: false, conflict_peeled: false, blocks_count: 0 },
          ],
          items_total: 3,
          pressure_series: { bucket_ms: 3_600_000, buckets: [] },
          throughput_series: { bucket_ms: 3_600_000, buckets: [] },
        });
        return;
      }
      if (s4bMode && path === '/api/tasks') {
        const isExp = (req.url ?? '').includes('view=explore');
        sendS4bJson(req, res, isExp ? 'W/"tasks:alice:exp12"' : 'W/"tasks:alice:all12"', {
          ok: true, store_id: 'default', tasks: s4bTasks, total: s4bTasks.length,
          next_cursor_ts: null, next_cursor_id: null, proposals: [], triage_items: [], inbox_items: [],
        });
        return;
      }
      if (s4bMode && path.startsWith('/api/tasks/t-s4b-')) {
        const id = path.slice('/api/tasks/'.length);
        const base = s4bTasks.find((t) => t.id === id) ?? s4bRow(id, `Task ${id}`);
        const hasParent = id === 't-s4b-1' || id === 't-s4b-2';
        sendS4bJson(req, res, `W/"uid1:12:alice:000000${id.slice(-1)}a"`, {
          ok: true, store_id: 'default', children: [], origins: [], prerequisites: [],
          task: { ...base, description: (base as { description?: string }).description ?? `Hydrated detail body for ${id}.` },
          ancestors: hasParent ? [s4bTasks[0]] : [], discussion_thread_id: `th-${id}`, thread_id: `th-${id}`,
          thread: [{ id: `m-${id}`, author: 'agent:lead', body: `Discussion note on ${id}`, thread_id: `th-${id}`, node_id: null, waiting_on: [], created_at: detailTs }],
          readiness: { ready: true, unblocks_count: id === 't-s4b-1' ? 1 : 0 },
          timeline: [{ id: `ev-${id}`, kind: 'task.created', actor: 'agent:lead', ts: detailTs }],
        });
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
      '--disable-extensions',
      '--disable-background-networking',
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
    server?.close();
    await stopChromeAndCleanProfile(chrome, userDataDir);
  });

  it('1. verifies 5-slot, 6-slot & 7-slot nav geometry across 4 viewports at 99+ and 0', async () => {
    assert.ok(cdp);
    const viewports = [
      { w: 375, h: 812, mobile: true, expectMode: 'bottom' },
      { w: 443, h: 862, mobile: true, expectMode: 'bottom' },
      { w: 768, h: 1024, mobile: false, expectMode: 'rail' },
      { w: 1440, h: 900, mobile: false, expectMode: 'rail' },
    ] as const;

    for (const slotCount of [5, 6, 7] as const) {
      const sevenSlots = slotCount === 6;
      const hasFlywheel = slotCount >= 6;
      const hasViews = slotCount === 7;
      await evalJs(cdp, `window.__tasksM21.setSevenSlots(${JSON.stringify(hasFlywheel)})`);
      await evalJs(cdp, `window.__tasksM21.setViewsSlot(${JSON.stringify(hasViews)})`);
      const expectedSlots = [
        'chat',
        'tasks',
        ...(hasFlywheel ? ['flywheel'] : []),
        'agents',
        ...(hasViews ? ['views'] : []),
        'quota',
        'settings',
      ];
      const badgeCheckIds = hasFlywheel
        ? ['chat', 'tasks', 'flywheel', 'agents']
        : ['chat', 'tasks', 'agents'];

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

          const tag = `${slotCount}-slot ${vp.w}x${vp.h} (${counts.label})`;
          assert.equal(audit.mode, vp.expectMode, `${tag} mode`);
          const expectedVisible = vp.expectMode === 'bottom' ? expectedSlots.slice(0, 7) : expectedSlots;
          assert.deepEqual(audit.slotIds, expectedVisible, `${tag} nav slot order`);
          assert.ok(audit.overflowX <= 0, `${tag} overflowX=${audit.overflowX}`);
          const expectedMinTap = vp.w < 1024 ? 44 : 32;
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
          assert.equal(audit.blocked.hidden, true, `${tag} Tasks secondary blocked badge stays hidden (S6: Brief owns attention badge)`);
          assert.equal(audit.dualGapPx, null, `${tag} no dual badge rendered on Tasks`);
          if (counts.expectBadge) {
            assert.equal(audit.tasksAria, 'Tasks · 120 in progress');
            if (SHOTS_DIR && sevenSlots && (vp.w === 375 || vp.w === 443 || vp.w === 1440)) {
              mkdirSync(SHOTS_DIR, { recursive: true });
              const { data } = await cdp.send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
              writeFileSync(resolve(SHOTS_DIR, `tasks_dual_99_${vp.w}x${vp.h}.png`), Buffer.from(data, 'base64'));
            }
          } else {
            assert.equal(audit.tasksAria, 'Tasks');
          }
        }
      }
    }
    await evalJs(cdp, `window.__tasksM21.setViewsSlot(false)`);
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
      const dual = await evalJs<{ priRatio: number; priTone: string; secHidden: boolean; scheme: string; theme: string }>(cdp, `(() => {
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
          secHidden: Boolean(sec?.hidden),
          scheme: document.documentElement.dataset.scheme || '',
          theme: document.documentElement.dataset.theme || '',
        };
      })()`);
      const lbl = `${pair.theme}/${pair.scheme}/${pair.contrast}`;
      assert.equal(dual.theme, pair.theme, `${lbl} active data-theme`);
      assert.equal(dual.scheme, pair.scheme, `${lbl} active data-scheme`);
      assert.equal(dual.priTone, 'accent', `${lbl} primary tone is accent`);
      assert.equal(dual.secHidden, true, `${lbl} secondary danger badge stays hidden (S6)`);
      assert.ok(dual.priRatio >= 4.5, `${lbl} accent badge contrast ${dual.priRatio.toFixed(2)} >= 4.5`);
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
      backDisabled: Boolean(document.querySelector('#imp-wb-btn-back')?.disabled),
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

    await evalJs(cdp, `document.querySelector('#imp-wb-btn-back').click()`);
    assert.equal(await evalJs<string>(cdp, `location.search`), '?view=tasks&focus=inbox');
    await evalJs(cdp, `document.querySelector('#imp-wb-btn-back').click()`);
    assert.equal(await evalJs<string>(cdp, `location.search`), '?view=tasks');

    // Cold deep-link ?view=tasks&focus=inbox&task=t-1 (empty navStack) also unwinds task -> focus -> root.
    await evalJs(cdp, 'delete window.__tasksM21Ready');
    await cdp.send('Page.navigate', { url: `${origin}/?view=tasks&focus=inbox&task=t-1` });
    for (let i = 0; i < 60; i += 1) {
      if (await evalJs<boolean>(cdp, 'Boolean(window.__tasksM21Ready && document.querySelector("#imp-wb-btn-back"))').catch(() => false)) break;
      await new Promise((r) => setTimeout(r, 50));
    }
    assert.equal(
      await evalJs<string>(cdp, `document.querySelector('[data-widget="workbench.omnibox"]')?.dataset.targetKind ?? ''`),
      'task',
      'cold deep-link ?view=tasks&task=t-1 targets omnibox at task',
    );
    assert.equal(
      await evalJs<boolean>(cdp, `(() => { const a = document.activeElement; return Boolean(a && (a.tagName === 'INPUT' || a.tagName === 'TEXTAREA' || a.isContentEditable)); })()`),
      false,
      'cold deep-link ?view=tasks&task=t-1 does not autofocus an editable input',
    );
    await evalJs(cdp, `document.querySelector('#imp-wb-btn-back').click()`);
    assert.equal(await evalJs<string>(cdp, `location.search`), '?view=tasks&focus=inbox');
    assert.equal(
      await evalJs<string>(cdp, `document.querySelector('[data-widget="workbench.omnibox"]')?.dataset.targetKind ?? ''`),
      'omni',
      'closing task drawer via Back restores omni target',
    );
    await evalJs(cdp, `document.querySelector('#imp-wb-btn-back').click()`);
    assert.equal(await evalJs<string>(cdp, `location.search`), '?view=tasks');
    assert.equal(
      await evalJs<boolean>(cdp, `Boolean(document.querySelector('#imp-wb-btn-back')?.disabled)`),
      true,
      'Back disabled at ?view=tasks root',
    );

    // Cold deep-link ?view=tasks&tab=explore&lens=asks&horizon=24h&focus=t-1&task=t-1 survives reload & unwinds cleanly.
    await evalJs(cdp, 'delete window.__tasksM21Ready');
    await cdp.send('Page.navigate', { url: `${origin}/?view=tasks&tab=explore&lens=asks&horizon=24h&focus=t-1&task=t-1` });
    for (let i = 0; i < 60; i += 1) {
      if (await evalJs<boolean>(cdp, 'Boolean(window.__tasksM21Ready && document.querySelector("#imp-wb-btn-back"))').catch(() => false)) break;
      await new Promise((r) => setTimeout(r, 50));
    }
    const asksUrl0 = await evalJs<string>(cdp, `location.search`);
    assert.ok(asksUrl0.includes('tab=explore') && asksUrl0.includes('lens=asks') && asksUrl0.includes('horizon=24h'), `deep-link preserved: ${asksUrl0}`);
    await evalJs(cdp, `document.querySelector('#imp-wb-btn-back').click()`);
    const asksUrl1 = await evalJs<string>(cdp, `location.search`);
    assert.equal(asksUrl1.includes('task='), false, `Back unwound task: ${asksUrl1}`);
    assert.ok(asksUrl1.includes('focus=t-1') && asksUrl1.includes('lens=asks') && asksUrl1.includes('horizon=24h'), `Back kept focus/lens/horizon: ${asksUrl1}`);
    await evalJs(cdp, `document.querySelector('#imp-wb-btn-back').click()`);
    const asksUrl2 = await evalJs<string>(cdp, `location.search`);
    assert.equal(asksUrl2.includes('focus='), false, `2nd Back unwound focus: ${asksUrl2}`);
    assert.ok(asksUrl2.includes('tab=explore') && asksUrl2.includes('lens=asks') && asksUrl2.includes('horizon=24h'), `2nd Back kept explore/lens/horizon: ${asksUrl2}`);
    await evalJs(cdp, `window.__tasksM21.mounted.navigateView('tasks')`);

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
      if (await evalJs<boolean>(cdp, `Boolean(document.querySelector('#pane-tasks-detail .imp-tasks-detail-footer'))`)) break;
      await new Promise((r) => setTimeout(r, 50));
    }

    const vps = [
      { width: 443, height: 862, dpr: 2.44, mobile: true },
      { width: 375, height: 812, dpr: 2, mobile: true },
      { width: 900, height: 862, dpr: 1, mobile: false },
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
      await evalJs(cdp, `(() => { const d = document.querySelector('#pane-tasks-detail .imp-tasks-detail'); d.scrollTop = 0; return new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))); })()`);

      const geom = await evalJs<{
        ovX: string; ovY: string; obY: string; ta: string; tabIndex: string | null; part: string | null;
        drContain: string; drObY: string; drTa: string; closeDisp: string | null;
        ch: number; sh: number; cw: number; sw: number; cx: number; cy: number; docOvX: number;
      }>(cdp, `(() => {
        const d = document.querySelector('#pane-tasks-detail .imp-tasks-detail');
        const dr = document.querySelector('#pane-tasks-detail .imp-tasks-detail-drawer');
        const cb = d.querySelector('[data-action="close-detail"]');
        const cs = getComputedStyle(d);
        const drcs = getComputedStyle(dr);
        const r = d.getBoundingClientRect();
        return {
          ovX: cs.overflowX, ovY: cs.overflowY, obY: cs.overscrollBehaviorY, ta: cs.touchAction,
          drContain: drcs.contain, drObY: drcs.overscrollBehaviorY, drTa: drcs.touchAction,
          closeDisp: cb ? getComputedStyle(cb).display : null,
          tabIndex: d.getAttribute('tabindex'), part: d.getAttribute('data-part'),
          ch: d.clientHeight, sh: d.scrollHeight, cw: d.clientWidth, sw: d.scrollWidth,
          cx: Math.round(r.left + r.width / 2), cy: Math.round(r.top + r.height / 2),
          docOvX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        };
      })()`);
      assert.equal(geom.ovX, 'hidden', `${tag} overflow-x`);
      assert.equal(geom.ovY, 'auto', `${tag} overflow-y`);
      assert.equal(geom.obY, 'contain', `${tag} overscroll-behavior-y`);
      assert.equal(geom.ta, 'pan-y', `${tag} touch-action`);
      assert.equal(geom.drContain, 'none', `${tag} drawer contain`);
      assert.equal(geom.drObY, 'auto', `${tag} drawer overscroll-behavior-y`);
      assert.equal(geom.drTa, 'auto', `${tag} drawer touch-action`);
      if (vp.mobile) assert.equal(geom.closeDisp, 'none', `${tag} mobile stack hides Close button`);
      else assert.ok(geom.closeDisp && geom.closeDisp !== 'none', `${tag} drawer/split keeps Close button`);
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
        let afterTouch = 0;
        for (let i = 0; i < 40; i += 1) {
          afterTouch = await evalJs<number>(cdp, `document.querySelector('#pane-tasks-detail .imp-tasks-detail').scrollTop`);
          if (afterTouch > 50) break;
          await new Promise((r) => setTimeout(r, 40));
        }
        assert.ok(afterTouch > 50, `${tag} touch drag did not scroll (scrollTop=${afterTouch})`);
      }

      await evalJs(cdp, `document.querySelector('#pane-tasks-detail .imp-tasks-detail').scrollTop = 0`);
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: geom.cx, y: geom.cy, deltaX: 0, deltaY: 220 });
      let afterWheel = 0;
      for (let i = 0; i < 40; i += 1) {
        afterWheel = await evalJs<number>(cdp, `document.querySelector('#pane-tasks-detail .imp-tasks-detail').scrollTop`);
        if (afterWheel > 50) break;
        await new Promise((r) => setTimeout(r, 40));
      }
      assert.ok(afterWheel > 50, `${tag} wheel did not scroll (scrollTop=${afterWheel})`);

      await evalJs(cdp, `(() => { const d = document.querySelector('#pane-tasks-detail .imp-tasks-detail'); d.scrollTop = 0; d.focus({ preventScroll: true }); })()`);
      await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'End', code: 'End', windowsVirtualKeyCode: 35 });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'End', code: 'End', windowsVirtualKeyCode: 35 });
      for (let i = 0; i < 20; i += 1) {
        const atEnd = await evalJs<boolean>(cdp, `(() => { const d = document.querySelector('#pane-tasks-detail .imp-tasks-detail'); return d.scrollTop >= d.scrollHeight - d.clientHeight - 2; })()`);
        if (atEnd) break;
        await new Promise((r) => setTimeout(r, 40));
      }
      const bottom = await evalJs<{ st: number; maxSt: number; gap: number }>(cdp, `(() => {
        const d = document.querySelector('#pane-tasks-detail .imp-tasks-detail');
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
      const d = document.querySelector('#pane-tasks-detail .imp-tasks-detail');
      d.scrollTop = 300;
      window.__savedBody = d.querySelector('.imp-tasks-detail-body');
      window.__tasksScrollTest.bumpSeq(2);
    })()`);
    await new Promise((r) => setTimeout(r, 300));
    const sameSse = await evalJs<{ st: number; sameNode: boolean }>(cdp, `(() => {
      const d = document.querySelector('#pane-tasks-detail .imp-tasks-detail');
      return { st: Math.round(d.scrollTop), sameNode: d.querySelector('.imp-tasks-detail-body') === window.__savedBody };
    })()`);
    assert.equal(sameSse.sameNode, true, 'unchanged SSE keeps body DOM node');
    assert.equal(sameSse.st, 300, 'unchanged SSE keeps scrollTop');

    detailVersion = 2;
    await evalJs(cdp, `window.__tasksScrollTest.emitTaskDelta('t-tall-1')`);
    for (let i = 0; i < 40; i += 1) {
      if (await evalJs<boolean>(cdp, `document.querySelector('#pane-tasks-detail .imp-tasks-detail')?.textContent.includes('Active v2')`)) break;
      await new Promise((r) => setTimeout(r, 50));
    }
    assert.equal(await evalJs<boolean>(cdp, `Boolean(document.querySelector('#pane-tasks-detail .imp-tasks-detail')?.textContent.includes('Active v2'))`), true, 'scoped task delta updates detail to Active v2');
    assert.equal(await evalJs<number>(cdp, `Math.round(document.querySelector('#pane-tasks-detail .imp-tasks-detail').scrollTop)`), 300);

    // Programmatic split collapse must reflect `collapsed` so navigating to another task clears `inert` and scrolls.
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
    const colAttr = await evalJs<string | null>(cdp, `(() => {
      const s = document.querySelector('#tasks');
      s.setCollapsed(1, true);
      return s.getAttribute('collapsed');
    })()`);
    assert.equal(colAttr, '1', 'split.setCollapsed reflects collapsed attribute');
    await evalJs(cdp, `window.__tasksM21.mounted.setParams({ view: 'tasks', task: 't-tall-2' })`);
    for (let i = 0; i < 40; i += 1) {
      if (await evalJs<boolean>(cdp, `document.querySelector('#pane-tasks-detail .imp-tasks-detail')?.textContent.includes('Tall task t-tall-2')`)) break;
      await new Promise((r) => setTimeout(r, 50));
    }
    assert.equal(await evalJs<boolean>(cdp, `document.querySelector('#pane-tasks-detail').inert`), false, 'detail pane not stuck inert after navigation');
    assert.equal(await evalJs<number>(cdp, `document.querySelector('#pane-tasks-detail .imp-tasks-detail').scrollTop`), 0);
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: 220, y: 500, id: 1 }] });
    for (let y = 460; y >= 260; y -= 40) {
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: 220, y, id: 1 }] });
      await new Promise((r) => setTimeout(r, 16));
    }
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    await new Promise((r) => setTimeout(r, 120));
    assert.ok(
      (await evalJs<number>(cdp, `document.querySelector('#pane-tasks-detail .imp-tasks-detail').scrollTop`)) > 50,
      'mobile detail scrolls via touch after clearing collapsed state',
    );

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

  it('4. S4b: zero-flash frame-0 peekPage SWR, board-row seed, 0 dup deep-link GETs, warm reopen, Escape & CLS <= 0.01 across 3 viewports', async () => {
    assert.ok(cdp);
    s4bMode = true;
    const waitReady = async (expr: string, label: string): Promise<void> => {
      for (let i = 0; i < 120; i += 1) {
        if (await evalJs<boolean>(cdp!, expr).catch(() => false)) return;
        await new Promise((r) => setTimeout(r, 25));
      }
      throw new Error(`Timed out waiting for ${label}`);
    };
    const tally = () => ({
      summary: s4bReqs.filter((r) => r.url === '/api/tasks/summary').length,
      pipeline: s4bReqs.filter((r) => r.url.startsWith('/api/tasks/pipeline')).length,
      list: s4bReqs.filter((r) => r.url.startsWith('/api/tasks?')).length,
      detail: s4bReqs.filter((r) => r.url === '/api/tasks/t-s4b-1').length,
    });
    const hydratedExpr = `Boolean(window.__s4bReady && document.querySelector('.imp-tasks-detail [data-msg-id="m-t-s4b-1"]') && document.querySelector('.imp-tasks-shell [data-task-id="t-s4b-2"]') && !document.querySelector('[data-part="needs-you"]') && document.querySelectorAll('.imp-tasks-detail [data-part="decision-packet"]').length === 1)`;

    try {
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });

      // Cold deep-link /?view=tasks&task=t-s4b-1: opens pure Pipeline default (0 /api/tasks?view=needs_you list GET).
      s4bDelayMs = 40;
      s4bReqs = [];
      await evalJs(cdp, 'delete window.__s4bReady');
      await cdp.send('Page.navigate', { url: `${origin}/?view=tasks&task=t-s4b-1` });
      await waitReady(hydratedExpr, 'cold deep-link hydration');
      await new Promise((r) => setTimeout(r, 300));
      const coldCounts = tally();
      assert.deepEqual(coldCounts, { summary: 1, pipeline: 1, list: 0, detail: 1 }, `cold deep-link GETs: ${JSON.stringify(s4bReqs)}`);
      assert.equal(await evalJs<number>(cdp, `document.querySelectorAll('[data-part="decision-packet"]').length`), 1);

      // Warm F5 deep-link reload: <= 1 GET each, summary/pipeline/detail 304 via persisted ETag, 0 loading/empty flashes.
      s4bReqs = [];
      await evalJs(cdp, 'delete window.__s4bReady');
      await cdp.send('Page.reload', { ignoreCache: false });
      await waitReady(hydratedExpr, 'warm F5 deep-link hydration');
      await new Promise((r) => setTimeout(r, 300));
      const warmF5Counts = { ...tally(), notModified: s4bReqs.filter((r) => r.status === 304).length };
      assert.equal(warmF5Counts.summary, 1, `warm F5 summary GETs: ${JSON.stringify(s4bReqs)}`);
      assert.equal(warmF5Counts.pipeline, 1, `warm F5 pipeline GETs: ${JSON.stringify(s4bReqs)}`);
      assert.equal(warmF5Counts.list, 0, `warm F5 list GETs: ${JSON.stringify(s4bReqs)}`);
      assert.equal(warmF5Counts.detail, 1, `warm F5 detail GETs: ${JSON.stringify(s4bReqs)}`);
      assert.ok(warmF5Counts.notModified >= 3, `warm F5 304 count >= 3: ${JSON.stringify(s4bReqs)}`);
      assert.deepEqual(await evalJs<string[]>(cdp, 'window.__s4b.readFlashes()'), [], '0 flashes on warm F5');

      // Populate Explore rows (board-row seed source), then test seeded cold switch to t-s4b-3 with 220ms delay:
      // frame-0 header/summary/owner, quiet 0-120ms, skeleton after 120ms, CLS <= 0.01.
      s4bDelayMs = 80;
      await evalJs(cdp, `window.__s4b.navigate({ tab: 'explore' })`);
      await waitReady(`Boolean(document.querySelector('.imp-tasks-workstream'))`, 'explore');
      await new Promise((r) => setTimeout(r, 140));
      s4bDelayMs = 220;
      const seedRes = await evalJs<{
        frame0State: string; seeded: string; hasTitle: boolean; hasSummary: boolean; hasSkel0: boolean;
        hasSkel150: boolean; cls: { total: number; entries: unknown[] };
      }>(cdp, `(async () => {
        window.__s4b.resetShifts();
        window.__s4b.navigate({ task: 't-s4b-3' });
        const d = document.querySelector('.imp-tasks-detail');
        const frame0State = d?.dataset.loadState || '';
        const seeded = d?.dataset.seeded || '';
        const hasTitle = (d?.textContent || '').includes('Cold unseeded body task');
        const hasSummary = (d?.textContent || '').includes('Concise summary for t-s4b-3.');
        const hasSkel0 = Boolean(d?.querySelector('imp-skeleton'));
        await new Promise((r) => setTimeout(r, 150));
        const hasSkel150 = Boolean(d?.querySelector('.imp-tasks-detail-seed-slot imp-skeleton'));
        for (let i = 0; i < 40; i += 1) {
          if (d?.querySelector('[data-msg-id="m-t-s4b-3"]')) break;
          await new Promise((r) => setTimeout(r, 20));
        }
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        return { frame0State, seeded, hasTitle, hasSummary, hasSkel0, hasSkel150, cls: window.__s4b.readShifts() };
      })()`);
      assert.equal(seedRes.frame0State, 'content');
      assert.equal(seedRes.seeded, 'true');
      assert.equal(seedRes.hasTitle, true);
      assert.equal(seedRes.hasSummary, true);
      assert.equal(seedRes.hasSkel0, false, 'seed skeleton quiet at frame 0');
      assert.equal(seedRes.hasSkel150, true, 'seed skeleton appears after >=120ms');
      assert.ok(seedRes.cls.total <= 0.01, `seeded detail CLS ${seedRes.cls.total} > 0.01: ${JSON.stringify(seedRes.cls.entries)}`);

      // Populate t-s4b-2 and Explore in L1, then verify warm needs_you -> explore & board remount with 0 flashes.
      s4bDelayMs = 80;
      await evalJs(cdp, `window.__s4b.navigate({ task: 't-s4b-2' })`);
      await waitReady(`Boolean(document.querySelector('.imp-tasks-detail [data-msg-id="m-t-s4b-2"]'))`, 't-s4b-2');
      await evalJs(cdp, `window.__s4b.navigate({ tab: 'explore' })`);
      await waitReady(`Boolean(document.querySelector('.imp-tasks-workstream'))`, 'explore');
      await new Promise((r) => setTimeout(r, 140));
      await evalJs(cdp, `window.__s4b.navigate({ tab: 'pipeline', filter: 'needs_you' })`);
      await new Promise((r) => setTimeout(r, 120));

      const tabSwap = await evalJs<{ state: string; hasWs: boolean; flashes: string[] }>(cdp, `(async () => {
        window.__s4b.resetFlashes(true);
        window.__s4b.navigate({ tab: 'explore', filter: '' });
        const sh = document.querySelector('.imp-tasks-shell');
        const state = sh?.dataset.loadState || '';
        const hasWs = Boolean(sh?.querySelector('.imp-tasks-workstream'));
        await new Promise((r) => setTimeout(r, 120));
        return { state, hasWs, flashes: window.__s4b.readFlashes() };
      })()`);
      assert.equal(tabSwap.state, 'content');
      assert.equal(tabSwap.hasWs, true);
      assert.deepEqual(tabSwap.flashes, [], '0 flashes on warm needs_you -> explore');
      await evalJs(cdp, `window.__s4b.navigate({ tab: 'pipeline', filter: '', task: 't-s4b-1' })`);
      await new Promise((r) => setTimeout(r, 120));

      // Measure CLS, warm revisit latency, close->reopen, 0 flashes, Escape unwind & 0px overflow across 3 viewports.
      const receipts: Record<string, unknown> = { coldCounts, warmF5Counts, seedCls: seedRes.cls.total };
      const vps = [
        { width: 1440, height: 900, dpr: 1, mobile: false, cpuRate: 1 },
        { width: 443, height: 862, dpr: 2.44, mobile: true, cpuRate: 4 },
        { width: 375, height: 812, dpr: 2, mobile: true, cpuRate: 1 },
      ] as const;
      for (const vp of vps) {
        const tag = `${vp.width}x${vp.height}`;
        await cdp.send('Emulation.setCPUThrottlingRate', { rate: 1 });
        await cdp.send('Emulation.setDeviceMetricsOverride', {
          width: vp.width,
          height: vp.height,
          deviceScaleFactor: vp.dpr,
          mobile: vp.mobile,
        });
        await cdp.send('Emulation.setTouchEmulationEnabled', vp.mobile ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
        await evalJs(cdp, `window.__s4b.navigate({ task: 't-s4b-1' }); new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
        await new Promise((r) => setTimeout(r, 120));
        await cdp.send('Emulation.setCPUThrottlingRate', { rate: vp.cpuRate });

        s4bReqs = [];
        const m = await evalJs<{
          swapMs: number; sameShell: boolean; hasFullA: boolean; hasFullB: boolean;
          draftKept: boolean; flashes: string[]; switchCls: { total: number; entries: unknown[] };
          ov: { doc: number; board: number; detail: number }; remountState: string;
        }>(cdp, `(async () => {
          const inp = document.querySelector('[data-part="thread-reply"]');
          inp.value = 'keep-draft-a';
          const shellBefore = document.querySelector('.imp-tasks-detail');
          window.__s4b.resetFlashes(true);
          window.__s4b.resetShifts();

          window.__s4b.navigate({ task: 't-s4b-2' });
          const hasFullB = Boolean(document.querySelector('.imp-tasks-detail [data-msg-id="m-t-s4b-2"]'));
          await new Promise((r) => setTimeout(r, 120));
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

          const t0 = performance.now();
          window.__s4b.navigate({ task: 't-s4b-1' });
          const swapMs = Number((performance.now() - t0).toFixed(2));
          const sameShell = document.querySelector('.imp-tasks-detail') === shellBefore;
          const hasFullA = Boolean(document.querySelector('.imp-tasks-detail [data-msg-id="m-t-s4b-1"]'));
          const draftKept = document.querySelector('[data-part="thread-reply"]')?.value === 'keep-draft-a';
          await new Promise((r) => setTimeout(r, 120));
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const switchCls = window.__s4b.readShifts();

          // Warm board remount from peekPage (0 flashes).
          window.__s4b.remountBoard();
          const remountState = document.querySelector('.imp-tasks-shell')?.dataset.loadState || '';
          await new Promise((r) => setTimeout(r, 120));
          const flashes = window.__s4b.readFlashes();
          const ov = window.__s4b.overflow();
          return { swapMs, sameShell, hasFullA, hasFullB, draftKept, flashes, switchCls, ov, remountState };
        })()`);

        // Close via real Escape key (task-334), then reopen via real click and measure CLS + frame-0 reopen.
        await evalJs(cdp, `document.querySelector('.imp-tasks-detail').focus({ preventScroll: true })`);
        await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
        await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
        await waitReady(`!window.__s4b.getParams().task && document.getElementById('pane-task-detail').hidden`, `${tag} Escape close`);

        const pt = await evalJs<{ x: number; y: number }>(cdp, `(() => {
          const btn = document.querySelector('.tp-item-row[data-task-id="t-s4b-1"]');
          btn.scrollIntoView({ block: 'center' });
          const r = btn.getBoundingClientRect();
          window.__s4b.resetFlashes(true);
          window.__s4b.resetShifts();
          return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2) };
        })()`);
        await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
        await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
        await waitReady(`Boolean(document.querySelector('.imp-tasks-detail [data-msg-id="m-t-s4b-1"]'))`, `${tag} click reopen`);
        await new Promise((r) => setTimeout(r, 150));
        const reopen = await evalJs<{ flashes: string[]; cls: { total: number; entries: unknown[] }; ov: { doc: number; board: number; detail: number } }>(
          cdp,
          `({ flashes: window.__s4b.readFlashes(), cls: window.__s4b.readShifts(), ov: window.__s4b.overflow() })`,
        );

        await cdp.send('Emulation.setCPUThrottlingRate', { rate: 1 });
        if (SHOTS_DIR) {
          mkdirSync(SHOTS_DIR, { recursive: true });
          const { data } = await cdp.send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
          writeFileSync(resolve(SHOTS_DIR, `tasks_s4b_${tag}.png`), Buffer.from(data, 'base64'));
        }

        assert.equal(m.sameShell, true, `${tag} in-place detail swap`);
        assert.equal(m.hasFullB, true, `${tag} frame-0 full t-s4b-2`);
        assert.equal(m.hasFullA, true, `${tag} frame-0 full t-s4b-1`);
        assert.equal(m.draftKept, true, `${tag} discussion draft preserved`);
        assert.equal(m.remountState, 'content', `${tag} frame-0 board remount`);
        assert.deepEqual(m.flashes, [], `${tag} 0 warm switch/remount flashes`);
        assert.deepEqual(reopen.flashes, [], `${tag} 0 warm click-reopen flashes`);
        assert.ok(m.switchCls.total <= 0.01, `${tag} switch CLS ${m.switchCls.total}: ${JSON.stringify(m.switchCls.entries)}`);
        assert.ok(reopen.cls.total <= 0.01, `${tag} reopen CLS ${reopen.cls.total}: ${JSON.stringify(reopen.cls.entries)}`);
        assert.deepEqual(m.ov, { doc: 0, board: 0, detail: 0 }, `${tag} 0px overflow`);
        assert.deepEqual(reopen.ov, { doc: 0, board: 0, detail: 0 }, `${tag} reopen 0px overflow`);

        const budgetMs = vp.mobile ? 40 : 16;
        receipts[tag] = {
          cpuRate: vp.cpuRate,
          swapMs: m.swapMs,
          switchCls: m.switchCls.total,
          reopenCls: reopen.cls.total,
          flashes: m.flashes.length + reopen.flashes.length,
          overflow: Math.max(m.ov.doc, m.ov.board, m.ov.detail, reopen.ov.doc, reopen.ov.board, reopen.ov.detail),
          reqs304: s4bReqs.filter((r) => r.status === 304).length,
          reqsTotal: s4bReqs.length,
          withinBudget: m.swapMs <= budgetMs,
        };
      }
      // EC1: Legacy ?tab=global deep-link replaces URL to tab=pipeline preserving task/status/q without growing history.
      const histBefore = await evalJs<number>(cdp, 'history.length');
      await evalJs(cdp, `window.__s4b.navigate({ tab: 'global', task: 't-s4b-1', status: 'in_progress', q: 'alpha' })`);
      await waitReady(`new URLSearchParams(location.search).get('tab') === 'pipeline'`, 'tab=global replaced to tab=pipeline');
      const redirSnap = await evalJs<{ search: string; histLen: number }>(cdp, `({ search: location.search, histLen: history.length })`);
      const redirQs = new URLSearchParams(redirSnap.search);
      assert.equal(redirQs.get('tab'), 'pipeline');
      assert.equal(redirQs.get('task'), 't-s4b-1');
      assert.equal(redirQs.get('status'), 'in_progress');
      assert.equal(redirQs.get('q'), 'alpha');
      assert.equal(redirSnap.histLen, histBefore, 'legacy tab=global redirect uses replaceState');

      console.log(`S4B_CDP_RECEIPTS ${JSON.stringify(receipts)}`);
      assert.deepEqual(pageErrors, []);
      assert.deepEqual(consoleErrors, []);
    } finally {
      await cdp.send('Emulation.setCPUThrottlingRate', { rate: 1 }).catch(() => undefined);
      s4bMode = false;
      s4bDelayMs = 0;
    }
  });
});
