/**
 * Headless Chrome CDP regression suite for the shared `<imp-popover>` /
 * `[data-imp-aux]` compact hover & auxiliary-view surface across
 * `models.quota_pill`, `swarm.agents_pet`, the generic Workbench `renderPopover`
 * host, standalone `glance`/`inline` containers, and plain `<imp-popover>`.
 *
 * Covers 1680x1822, 1440x900, 1024x768, 768x1024, and 443x862 (plus short/narrow
 * clamping), LTR + RTL, expanded & collapsed start rail, topbar & bottombar,
 * dark (`terminal-one-dark`) & light (`default`), preserveDom, single-open nav
 * coordination, coarse-only touch suppression, and keyboard/Escape focus.
 */

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { type Server, createServer } from 'node:http';
import { createServer as createNetServer } from 'node:net';
import { dirname, extname, join, normalize, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { findChromeBin, resolveTmpParent } from './craft_tier_a.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../..');
const CHROME = findChromeBin();
const REQUIRE = process.env['IMP_REQUIRE_CDP'] === '1';
const SKIP = !CHROME && !REQUIRE ? 'Chrome unavailable' : false;
const SHOTS_DIR = process.env['IMP_AUX_SHOTS_DIR']?.trim() || '';

const MIME: Readonly<Record<string, string>> = {
  '.html': 'text/html; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
};

const COMP_CSS = [
  'avatar', 'badge', 'button', 'dialog', 'drawer', 'icon', 'input', 'list',
  'markdown', 'message', 'meter', 'popover', 'row', 'shell', 'toast', 'tooltip',
];

const HARNESS_HTML = `<!doctype html>
<html lang="en" data-theme="terminal-one-dark" data-scheme="dark" data-contrast="normal" data-density="default">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Aux Popover CDP Harness</title>
  <link rel="stylesheet" href="/ui/theme/layers.css">
  <link rel="stylesheet" href="/ui/theme/reset.css">
  <link rel="stylesheet" href="/ui/theme/scales.css">
  <link rel="stylesheet" href="/ui/theme/tokens.css">
  <link rel="stylesheet" href="/ui/theme/base.css">
  <link rel="stylesheet" href="/ui/theme/themes/default.css">
  <link rel="stylesheet" href="/ui/theme/themes/terminal-one-dark.css">
  ${COMP_CSS.map((c) => `<link rel="stylesheet" href="/ui/components/${c}.css">`).join('\n  ')}
  <link rel="stylesheet" href="/packages/workbench/ui/topbar.css">
  <link rel="stylesheet" href="/packages/workbench/ui/bottombar.css">
  <link rel="stylesheet" href="/packages/models/ui/quota.css">
  <link rel="stylesheet" href="/packages/swarm/ui/feed.css">
  <link rel="stylesheet" href="/packages/swarm/ui/reactions.css">
  <link rel="stylesheet" href="/packages/swarm/ui/agents_pet.css">
  <style>
    html[data-scheme='light'] { color-scheme: light; }
    html[data-scheme='dark'] { color-scheme: dark; }
    body { margin: 0; background: var(--imp-bg); color: var(--imp-fg); font-family: var(--imp-font-sans); }
    #pane-topbar {
      display: flex; align-items: center; justify-content: space-between;
      min-block-size: 36px; padding-inline: var(--imp-space-3);
      background: var(--imp-surface-1); border-block-end: var(--imp-border-width) solid var(--imp-border-subtle);
    }
    #pane-main { padding: var(--imp-space-6); background: var(--imp-surface-2); min-block-size: 0; overflow: auto; }
    .mock-omni {
      inline-size: min(24rem, 100%); block-size: 38px; border-radius: var(--imp-radius-md);
      border: var(--imp-border-width) solid var(--imp-border); background: var(--imp-surface-overlay);
      display: flex; align-items: center; padding-inline: var(--imp-space-3); color: var(--imp-fg-muted);
      font-size: var(--imp-fs-xs); pointer-events: auto;
    }
    #embed-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(16rem, 20rem)); gap: var(--imp-space-4); }
  </style>
  <script type="importmap">
  {
    "imports": {
      "@imp/core/": "/ui/core/",
      "@imp/theme": "/ui/theme/index.js",
      "@imp/theme/": "/ui/theme/",
      "@imp/components/": "/ui/components/"
    }
  }
  </script>
</head>
<body>
  <imp-shell id="shell" data-widget="workbench.shell">
    <header id="pane-topbar" data-slot="topbar">
      <span>Quota</span>
      <div id="topbar-slot" style="display:flex;align-items:center;gap:8px;"></div>
    </header>
    <aside id="pane-rail" data-slot="rail"></aside>
    <main id="pane-main" data-slot="main">
      <div id="embed-grid"></div>
      <div id="scratch"></div>
    </main>
    <footer id="pane-bottombar" data-slot="bottombar"></footer>
  </imp-shell>
  <script type="module">
    import '@imp/components/shell.js';
    import '@imp/components/popover.js';
    import '@imp/components/badge.js';
    import '@imp/components/button.js';
    import '@imp/components/icon.js';
    import '@imp/components/list.js';
    import '@imp/components/row.js';
    import '@imp/components/meter.js';
    import { createDispatcher } from '@imp/core/dispatch.js';
    import { signal } from '@imp/core/reactive.js';
    import { createState } from '@imp/core/state.js';
    import { createMemoryTransport } from '@imp/core/transports/memory.js';
    import { createWidgetRegistry } from '@imp/core/widgets.js';
    import { setTheme } from '@imp/theme';
    import { mountWorkbenchBottombar } from '/packages/workbench/ui/bottombar.js';
    import { mountWorkbenchTopbar } from '/packages/workbench/ui/topbar.js';
    import { defineModelsQuotaPill } from '/packages/models/ui/quota_pill.js';
    import { SWARM_AGENTS_PET_MANIFEST, createSwarmAgentsPetFactory } from '/packages/swarm/ui/agents_pet.js';

    defineModelsQuotaPill();
    const NOW = 1_760_000_000_000;
    const MIN = 60_000;
    const transport = createMemoryTransport({ storeId: 'default', storeUid: 'uid-aux-1' });
    const state = createState({ storeId: 'default', transport, storage: null, channelFactory: null, url: null });
    await state.ready;

    const dispatcher = createDispatcher();
    const ac = new AbortController();
    const navs = [];
    const view = signal('quota');
    const railCollapsed = signal(false);
    const compactRailExpanded = signal(false);
    const keyboardOpen = signal(false);

    dispatcher.registerCommand(null, {
      id: 'workbench.nav.toggle_rail',
      title: 'Toggle rail',
      description: 'Toggle rail',
      door: 'two-way',
      capabilities: ['ui.navigate'],
      run: () => {
        if (window.innerWidth >= 1024) railCollapsed.value = !railCollapsed.peek();
        else compactRailExpanded.value = !compactRailExpanded.peek();
        return { value: true };
      },
    }, ac.signal);

    const themeSig = signal({ id: 'terminal-one-dark', scheme: 'dark', contrast: 'normal', density: 1, textScale: 1, motion: 'full' });
    const registry = createWidgetRegistry({ state, theme: themeSig, dispatcher, allowFirstParty: true });
    registry.register(SWARM_AGENTS_PET_MANIFEST, {
      trust: 'first-party',
      factory: createSwarmAgentsPetFactory({ now: () => NOW, tickMs: 0 }),
      signal: ac.signal,
    });

    const mkQuotaSlot = (key, name, opts) => ({
      bucket_key: key,
      bucket_id: key,
      display_name: name,
      provider: 'router',
      pool_kind: 'slot',
      sharing_scope: 'shared_pool',
      updated_ms: opts.updatedMs ?? NOW - 30_000,
      constraints: [{
        kind: 'shared_pool_guardrail',
        id: 'g-' + key,
        label: opts.label,
        window_ms: 300_000,
        share_limit: 0.25,
        updated_ms: opts.updatedMs ?? NOW - 30_000,
      }],
      meta: {
        poolKind: 'slot',
        dial: {
          source: 'slot-max',
          value: opts.value,
          cap: opts.cap,
          ratio: opts.ratio,
          label: opts.label,
          unit: opts.unit,
          window: opts.window ?? '5m',
          tsMs: opts.updatedMs ?? NOW - 30_000,
          staleAfterMs: 15 * MIN,
        },
      },
    });

    const mkQuotaData = ({ stale = false, topRatio = 0.1975, topVal = 240_500, extraUnmetered = 17, mixedWin = false } = {}) => {
      const profiles = [
        mkQuotaSlot('slot:3', 'pool-slot3-alpha (shared-group-3)', {
          value: topVal, cap: 1_217_700, ratio: topRatio, label: 'Input tok/s', unit: 'tok/s', window: '5m',
        }),
        mkQuotaSlot('slot:4', 'pool-slot4-alpha (shared-group-4)', {
          value: 113_200, cap: 2_058_000, ratio: 0.055, label: 'Input tok/s', unit: 'tok/s', window: mixedWin ? '1h' : '5m',
        }),
        mkQuotaSlot('slot:1', 'pool-slot1-alpha (shared-group-1)', {
          value: 12_900, cap: 1_290_000, ratio: 0.01, label: 'Input tok/s', unit: 'tok/s', window: '5m',
          ...(stale ? { updatedMs: NOW - 40 * MIN } : {}),
        }),
        mkQuotaSlot('slot:2', 'pool-slot2-alpha (shared-group-2)', {
          value: 0, cap: 1, ratio: 0, label: 'QPS', unit: 'req/s', window: '5m',
        }),
      ];
      for (let i = 0; i < extraUnmetered; i++) {
        profiles.push({
          bucket_key: 'extra:' + i,
          bucket_id: 'extra-' + i,
          display_name: 'Extra Pool ' + i,
          provider: 'other',
          pool_kind: 'model',
          updated_ms: NOW - 30_000,
          constraints: [],
          meta: {},
        });
      }
      return { profiles, routing: { quotaDial: 'slot-max' } };
    };

    const seedAgents = async (list) => {
      const existing = state.query({ kind: 'nodes', anyTags: ['agent'], limit: 100 }, { signal: ac.signal }).value.items;
      const keep = new Set(list.map((a) => a.id));
      const ops = [];
      for (const n of existing) {
        if (!keep.has(n.id)) ops.push({ DeleteNode: { id: n.id } });
      }
      for (const a of list) {
        ops.push({
          PutNode: {
            id: a.id,
            tags: ['actor', 'agent'],
            body: {
              role: a.role,
              status: a.status,
              model: 'model-alpha',
              active_form: a.activeForm,
              heartbeat_ms: NOW - 1_000,
            },
          },
        });
      }
      if (ops.length) await state.mutate({ door: 'two-way', ops });
    };

    await seedAgents([
      { id: 'agent:lead', role: 'lead', status: 'working', activeForm: 'Coordinating multi-slice release queue and triage' },
      { id: 'agent:pm-task-318', role: 'pm', status: 'working', activeForm: 'task-318' },
      { id: 'agent:reviewer-task-354', role: 'reviewer', status: 'blocked', activeForm: 'Waiting on upstream presubmit verification receipt' },
      { id: 'agent:worker-task-367', role: 'worker', status: 'working', activeForm: 'Running compact layout regression verification' },
      { id: 'agent:worker-task-368', role: 'worker', status: 'working', activeForm: 'task-368' },
      { id: 'agent:worker-task-369', role: 'worker', status: 'working', activeForm: 'task-369' },
      { id: 'agent:worker-task-372', role: 'worker', status: 'idle', activeForm: '' },
      { id: 'agent:worker-task-373', role: 'worker', status: 'idle', activeForm: '' },
    ]);

    let quotaPill = null;
    let genericRenders = 0;
    const renderStructuredAux = (root, { close }) => {
      genericRenders++;
      const head = document.createElement('div');
      head.dataset.aux = 'header';
      const tw = document.createElement('div');
      tw.dataset.aux = 'title-wrap';
      const title = Object.assign(document.createElement('span'), { textContent: 'Tasks' });
      title.dataset.aux = 'title';
      const badge = document.createElement('imp-badge');
      badge.setAttribute('size', 'sm');
      badge.setAttribute('tone', 'warn');
      badge.textContent = '3 active';
      tw.append(title, badge);
      head.append(tw);

      const sum = document.createElement('div');
      sum.dataset.aux = 'summary';
      const kpi = Object.assign(document.createElement('span'), { textContent: '1 needs review · 2 running' });
      kpi.dataset.aux = 'kpi';
      kpi.dataset.tone = 'warn';
      const sub = Object.assign(document.createElement('span'), {
        textContent: 'very-long-unbroken-pipeline-identifier-that-must-truncate-cleanly-without-overflow',
      });
      sub.dataset.aux = 'sub';
      sum.append(kpi, sub);

      const list = document.createElement('imp-list');
      list.dataset.aux = 'list';
      list.selection = 'none';
      list.itemKey = (it) => it.id;
      list.renderItem = (it) => {
        const row = document.createElement('imp-row');
        row.title = it.title;
        row.subtitle = it.sub;
        row.interactive = true;
        const b = document.createElement('imp-badge');
        b.dataset.slot = 'trailing';
        b.setAttribute('size', 'sm');
        b.setAttribute('tone', it.tone);
        b.textContent = it.status;
        row.append(b);
        return row;
      };
      list.items = [
        { id: 't1', title: 'Standardize compact hover overlay card anatomy', sub: 'ui/components · P1', status: 'Review', tone: 'warn' },
        { id: 't2', title: 'Verify RTL start-rail collision clamping', sub: 'workbench · P1', status: 'Active', tone: 'ok' },
        { id: 't3', title: 'Trim duplicated stylesheet declarations', sub: 'models · P2', status: 'Active', tone: 'ok' },
      ];

      const foot = document.createElement('div');
      foot.dataset.aux = 'footer';
      const meta = Object.assign(document.createElement('span'), { textContent: '3 of 12' });
      meta.dataset.aux = 'meta';
      const btn = document.createElement('imp-button');
      btn.variant = 'ghost';
      btn.size = 'sm';
      btn.textContent = 'View all';
      btn.addEventListener('click', () => { navs.push('tasks:all'); close(); });
      foot.append(meta, btn);
      root.append(head, sum, list, foot);
    };

    const slots = signal([
      {
        id: 'tasks',
        plugin: 'tasks',
        region: 'bottom-nav',
        order: 20,
        icon: 'check-square',
        label: 'Tasks',
        ariaLabel: 'Tasks',
        action: { kind: 'view', viewId: 'tasks' },
        renderPopover: renderStructuredAux,
      },
      {
        id: 'notes',
        plugin: 'notes',
        region: 'bottom-nav',
        order: 30,
        icon: 'file',
        label: 'Notes',
        ariaLabel: 'Notes',
        action: { kind: 'view', viewId: 'notes' },
        renderPopover: (root) => {
          const p = Object.assign(document.createElement('p'), {
            textContent: 'Plain summary without aux slots: supercalifragilisticexpialidocious_unbroken_token_1234567890',
          });
          p.style.margin = '0';
          root.append(p);
        },
      },
      {
        id: 'agents',
        plugin: 'swarm',
        region: 'bottom-nav',
        order: 40,
        icon: 'cat',
        label: 'Agents',
        ariaLabel: 'Agents',
        action: { kind: 'view', viewId: 'agents' },
        mountWidget: (host, sig) => {
          void registry.mount({ kind: 'swarm.agents_pet', paneId: 'chrome:agents', root: host, signal: sig, params: {} });
        },
      },
      {
        id: 'quota',
        plugin: 'models',
        region: 'bottom-nav',
        order: 50,
        icon: 'gauge',
        label: 'Quota',
        ariaLabel: 'Quota',
        action: { kind: 'view', viewId: 'quota' },
        mountWidget: (host) => {
          const pill = document.createElement('imp-models-quota-pill');
          pill.addEventListener('imp-quota-navigate', (e) => navs.push(e.detail.url));
          host.append(pill);
          pill.setData(mkQuotaData(), NOW);
          quotaPill = pill;
        },
      },
    ]);

    const shell = document.getElementById('shell');
    const rail = document.getElementById('pane-rail');
    const bottomRoot = document.getElementById('pane-bottombar');
    const bb = mountWorkbenchBottombar(bottomRoot, {
      view,
      pendingRestartCount: signal(0),
      keyboardOpen,
      slots,
      railCollapsed,
      compactRailExpanded,
      navigateView: (id) => { navs.push('view:' + id); view.value = id; },
      dispatcher,
      signal: ac.signal,
      railRoot: rail,
      onModeChange: () => shell.measure(),
      onExpandedChange: () => shell.measure(),
    });
    const omni = document.createElement('div');
    omni.className = 'mock-omni';
    omni.textContent = 'Message';
    bb.omniboxHost.append(omni);

    // Topbar quota pill for topbar bottom-end placement check.
    const topPill = document.createElement('imp-models-quota-pill');
    topPill.id = 'top-quota-pill';
    document.getElementById('topbar-slot').append(topPill);
    topPill.setData(mkQuotaData(), NOW);

    // Standalone glance & inline reusable aux-view containers.
    for (const mode of ['glance', 'inline']) {
      const card = document.createElement('div');
      card.id = 'aux-' + mode;
      card.dataset.impAux = mode;
      renderStructuredAux(card, { close: () => {} });
      document.getElementById('embed-grid').append(card);
    }
    genericRenders = 0;
    shell.measure();

    window.__aux = {
      NOW, MIN, shell, rail, bb, state, setTheme,
      railCollapsed, compactRailExpanded, navs,
      getQuotaPill: () => quotaPill,
      topPill,
      mkQuotaData,
      seedAgents,
      getGenericRenders: () => genericRenders,
      mountWorkbenchTopbar,
      renderStructuredAux,
      registry,
      dispatcher,
      signal,
    };
  </script>
</body>
</html>`;

function resolveServedFile(urlPath: string): string | null {
  const clean = normalize(urlPath.split('?')[0] ?? '/').replace(/^\/+/, '');
  if (clean.includes('..')) return null;
  const distCandidate = clean
    .replace(/^ui\/(core|components|theme)\/([^/]+\.js)$/, 'ui/$1/dist/$2')
    .replace(/^ui\/core\/(host|webmcp|transports)\/([^/]+\.js)$/, 'ui/core/$1/dist/$2')
    .replace(/^packages\/([^/]+)\/ui\/([^/]+\.js)$/, 'packages/$1/ui/dist/$2');
  for (const rel of [distCandidate, clean]) {
    const abs = join(REPO_ROOT, rel.startsWith('ui/') ? `clients/web/${rel.slice(3)}` : rel);
    if (abs.startsWith(REPO_ROOT) && existsSync(abs)) return abs;
  }
  return null;
}

const allocPort = (): Promise<number> => new Promise((res, rej) => {
  const s = createNetServer();
  s.listen(0, '127.0.0.1', () => {
    const a = s.address();
    if (!a || typeof a === 'string') { s.close(); rej(new Error('no port')); return; }
    s.close(() => res(a.port));
  });
  s.on('error', rej);
});

const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

interface Cdp {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(method: string, fn: (params: Record<string, unknown>) => void): void;
  close(): void;
}

async function openCdp(url: string): Promise<Cdp> {
  const ws = new WebSocket(url);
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
      if (p) { if (m.error) p.rej(new Error(m.error.message ?? 'CDP error')); else p.res(m.result ?? {}); }
    } else if (m.method) {
      for (const fn of subs.get(m.method) ?? []) fn(m.params ?? {});
    }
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

interface PopAudit {
  readonly open: boolean;
  readonly auxAttr: string | null;
  readonly placement: string;
  readonly side: string;
  readonly rect: { left: number; top: number; right: number; bottom: number; width: number; height: number };
  readonly vw: number;
  readonly vh: number;
  readonly railOverlap: boolean;
  readonly safeBleed: boolean;
  readonly scrollOvX: number;
  readonly listOvX: number;
  readonly clipped: string[];
  readonly rowHeights: number[];
  readonly rowDividers: number[];
  readonly minFontPx: number;
  readonly footerSingleRow: boolean;
  readonly footerHeight: number;
  readonly headerHeight: number;
  readonly openNavPops: number;
}

const AUDIT_FN = `
(pop, checkSels) => {
  const pr = pop.getBoundingClientRect();
  const vw = window.innerWidth, vh = window.innerHeight;
  const rail = document.getElementById('pane-rail');
  let railOverlap = false;
  if (rail && !rail.hidden) {
    const rr = rail.getBoundingClientRect();
    if (rr.width > 0 && rr.height > 0) {
      railOverlap = pr.left < rr.right - 0.5 && pr.right > rr.left + 0.5 && pr.top < rr.bottom - 0.5 && pr.bottom > rr.top + 0.5;
    }
  }
  const sr = window.__aux.shell.safeWorkRect.value;
  const safeBleed = sr.width > 0 && sr.height > 0 && (
    pr.left < sr.left - 1 || pr.top < sr.top - 1 || pr.right > sr.right + 1 || pr.bottom > sr.bottom + 1
  );
  const list = pop.querySelector('imp-list');
  const clipped = [];
  for (const sel of checkSels) {
    const els = [...pop.querySelectorAll(sel)].filter((e) => !e.hidden && !e.closest('[hidden]'));
    for (const el of els) {
      const r = el.getBoundingClientRect();
      if (r.width <= 0 || r.height <= 0) { clipped.push(sel + ':zero'); continue; }
      if (r.left < pr.left - 0.5 || r.right > pr.right + 0.5) {
        clipped.push(sel + ':x(' + Math.round(r.left) + '..' + Math.round(r.right) + ' vs ' + Math.round(pr.left) + '..' + Math.round(pr.right) + ')');
      }
      if (!el.closest('imp-list') && (r.top < pr.top - 0.5 || r.bottom > pr.bottom + 0.5)) {
        clipped.push(sel + ':y(' + Math.round(r.top) + '..' + Math.round(r.bottom) + ' vs ' + Math.round(pr.top) + '..' + Math.round(pr.bottom) + ')');
      }
    }
  }
  const rows = [...pop.querySelectorAll('imp-list imp-row')].filter((r) => !r.hidden && !r.closest('[hidden]'));
  const rowHeights = rows.map((r) => Math.round(r.getBoundingClientRect().height * 10) / 10);
  const rowDividers = rows.slice(1).map((r) => {
    const cs = getComputedStyle(r);
    const w = parseFloat(cs.borderBlockStartWidth) || 0;
    const col = cs.borderBlockStartColor;
    return (col === 'transparent' || col === 'rgba(0, 0, 0, 0)') ? 0 : w;
  });
  let minFontPx = Infinity;
  for (const el of pop.querySelectorAll('[data-aux="title"],[data-aux="kpi"],[data-aux="sub"],[data-aux="meta"],[data-part="title"],[data-part="subtitle"],imp-badge')) {
    if (el.hidden || el.closest('[hidden]') || !(el.textContent || '').trim()) continue;
    const fs = parseFloat(getComputedStyle(el).fontSize);
    if (Number.isFinite(fs) && fs < minFontPx) minFontPx = fs;
  }
  const foot = pop.querySelector('[data-aux="footer"],[data-part="popover-footer"],.swarm-pet-pop-foot');
  const footKids = foot ? [...foot.children].filter((c) => !c.hidden && c.getBoundingClientRect().width > 0) : [];
  const footCys = footKids.map((c) => { const r = c.getBoundingClientRect(); return r.top + r.height / 2; });
  const footerSingleRow = footCys.length <= 1 || (Math.max(...footCys) - Math.min(...footCys)) <= 4;
  const head = pop.querySelector('[data-aux="header"],[data-part="popover-header"],.swarm-pet-pop-head');
  return {
    open: Boolean(pop.open && pop.matches(':popover-open')),
    auxAttr: pop.getAttribute('data-imp-aux'),
    placement: pop.dataset.placement || pop.getAttribute('placement') || '',
    side: pop.dataset.side || '',
    rect: { left: pr.left, top: pr.top, right: pr.right, bottom: pr.bottom, width: pr.width, height: pr.height },
    vw, vh, railOverlap, safeBleed,
    scrollOvX: pop.scrollWidth - pop.clientWidth,
    listOvX: list ? list.scrollWidth - list.clientWidth : 0,
    clipped, rowHeights, rowDividers,
    minFontPx: Number.isFinite(minFontPx) ? minFontPx : 0,
    footerSingleRow,
    footerHeight: foot ? Math.round(foot.getBoundingClientRect().height) : 0,
    headerHeight: head ? Math.round(head.getBoundingClientRect().height) : 0,
    openNavPops: document.querySelectorAll('#imp-wb-nav imp-popover[open]').length,
  };
}`;

function assertCleanAudit(a: PopAudit, label: string, opts: { coarse?: boolean; checkRows?: boolean } = {}): void {
  assert.equal(a.open, true, `${label}: popover open`);
  assert.ok(a.rect.left >= -0.5 && a.rect.top >= -0.5, `${label}: top/left inside viewport ${JSON.stringify(a.rect)}`);
  assert.ok(a.rect.right <= a.vw + 0.5 && a.rect.bottom <= a.vh + 0.5, `${label}: right/bottom inside ${a.vw}x${a.vh} ${JSON.stringify(a.rect)}`);
  assert.equal(a.railOverlap, false, `${label}: must not overlap #pane-rail`);
  assert.equal(a.safeBleed, false, `${label}: must stay inside safeWorkRect ${JSON.stringify(a.rect)}`);
  assert.ok(a.scrollOvX <= 0, `${label}: popover horizontal overflow ${a.scrollOvX}px (clipped=${JSON.stringify(a.clipped)}, rows=${JSON.stringify(a.rowHeights)})`);
  assert.ok(a.listOvX <= 0, `${label}: list horizontal overflow ${a.listOvX}px`);
  assert.deepEqual(a.clipped, [], `${label}: clipped/zero controls`);
  assert.equal(a.auxAttr, 'hover', `${label}: carries data-imp-aux="hover"`);
  assert.equal(a.footerSingleRow, true, `${label}: footer must stay on a single row`);
  if (opts.checkRows !== false) {
    assert.ok(a.rowHeights.length >= 1, `${label}: expected >= 1 row`);
    assert.ok(a.minFontPx >= 11, `${label}: min font ${a.minFontPx}px < 11px floor`);
    assert.ok(a.rowDividers.every((w) => w >= 1), `${label}: missing hairline dividers ${JSON.stringify(a.rowDividers)}`);
    if (opts.coarse) {
      assert.ok(a.rowHeights.every((h) => h >= 44), `${label}: coarse rows must be >= 44px, got ${JSON.stringify(a.rowHeights)}`);
    } else {
      assert.ok(a.rowHeights.every((h) => h <= 40), `${label}: desktop rows must be <= 40px, got ${JSON.stringify(a.rowHeights)}`);
    }
  }
}

describe('shared [data-imp-aux] hover popover CDP suite', { skip: SKIP }, () => {
  let server: Server;
  let baseUrl = '';
  let chrTmp = '';
  let chr: ChildProcess | null = null;
  let cdp!: Cdp;
  const errors: string[] = [];

  const ev = async <T>(body: string): Promise<T> => {
    const out = await cdp.send('Runtime.evaluate', { expression: `(async()=>{${body}})()`, awaitPromise: true, returnByValue: true });
    const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'eval error');
    return (out['result'] as { value?: T } | undefined)?.value as T;
  };

  const setVp = async (width: number, height: number, mobile: boolean): Promise<void> => {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile, ...(mobile ? { maxTouchPoints: 5 } : {}) });
    await ev(`
      window.__aux.shell.measure();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    `);
  };

  const shot = async (name: string, clip?: { x: number; y: number; width: number; height: number }): Promise<void> => {
    if (!SHOTS_DIR) return;
    mkdirSync(SHOTS_DIR, { recursive: true });
    const res = await cdp.send('Page.captureScreenshot', {
      format: 'png',
      ...(clip ? { clip: { ...clip, scale: 2 } } : {}),
    });
    writeFileSync(join(SHOTS_DIR, name), Buffer.from(String(res['data'] ?? ''), 'base64'));
  };

  before(async () => {
    assert.ok(CHROME, 'Chrome required when IMP_REQUIRE_CDP=1');
    server = createServer((req, res) => {
      const url = req.url ?? '/';
      if (url === '/' || url.startsWith('/?')) {
        res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
        res.end(HARNESS_HTML);
        return;
      }
      const file = resolveServedFile(url);
      if (!file) {
        res.writeHead(404);
        res.end('not found: ' + url);
        return;
      }
      res.writeHead(200, { 'Content-Type': MIME[extname(file)] ?? 'application/octet-stream' });
      res.end(readFileSync(file));
    });
    await new Promise<void>((res) => server.listen(0, '127.0.0.1', () => res()));
    const addr = server.address();
    assert.ok(addr && typeof addr !== 'string');
    baseUrl = `http://127.0.0.1:${addr.port}`;

    const cPort = await allocPort();
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-aux-cdp-'));
    chr = spawn(CHROME, [
      '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
      `--remote-debugging-port=${cPort}`, `--user-data-dir=${chrTmp}`, 'about:blank',
    ], { stdio: 'ignore' });
    let wsUrl = '';
    for (let i = 0; i < 120 && !wsUrl; i++) {
      try {
        const list = (await (await fetch(`http://127.0.0.1:${cPort}/json/list`)).json()) as Array<{ type?: string; webSocketDebuggerUrl?: string }>;
        wsUrl = list.find((t) => t.type === 'page')?.webSocketDebuggerUrl ?? '';
      } catch { /* retry */ }
      if (!wsUrl) await sleep(50);
    }
    assert.ok(wsUrl, 'Chrome DevTools WS URL missing');
    cdp = await openCdp(wsUrl);
    await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable')]);
    cdp.on('Runtime.exceptionThrown', (p) => errors.push(`pageerror: ${JSON.stringify(p['exceptionDetails'])}`));
    cdp.on('Runtime.consoleAPICalled', (p) => { if (p['type'] === 'error') errors.push(`console.error: ${JSON.stringify(p['args'])}`); });
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1680, height: 1822, deviceScaleFactor: 1, mobile: false });
    await cdp.send('Page.bringToFront');
    await cdp.send('Emulation.setFocusEmulationEnabled', { enabled: true });
    await cdp.send('Page.navigate', { url: baseUrl });
    const ready = await ev<boolean>(`
      const end = Date.now() + 10000;
      while (Date.now() < end) {
        if (window.__aux && document.querySelector('#imp-wb-nav .swarm-agents-pet-btn') && document.querySelector('#imp-wb-nav imp-models-quota-pill [data-part="trigger"]')) return true;
        await new Promise((r) => setTimeout(r, 30));
      }
      return false;
    `);
    assert.equal(ready, true, `harness ready (errors: ${errors.join(' | ')})`);
    await ev(`window.__audit = ${AUDIT_FN};`);
  });

  after(async () => {
    try { cdp?.close(); } catch { /* ignore */ }
    if (chr && chr.exitCode === null) {
      chr.kill('SIGKILL');
      await new Promise<void>((res) => { chr!.once('exit', () => res()); setTimeout(res, 1000); });
    }
    await new Promise<void>((res) => server?.close(() => res()));
    if (chrTmp) rmSync(chrTmp, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
  });

  it('1. renders Quota, Agents & generic aux popovers with 0px overflow, <=40px hairline rows & rail clamping across viewports, LTR/RTL, expanded/collapsed & dark/light', async () => {
    // Closed agents_pet keeps 0 mounted rows and generic renderPopover has not run eagerly.
    const initial = await ev<{ closedAgentRows: number; genericRenders: number }>(`
      return {
        closedAgentRows: document.querySelectorAll('#imp-wb-nav .swarm-agents-pet-popover imp-row').length,
        genericRenders: window.__aux.getGenericRenders(),
      };
    `);
    assert.equal(initial.closedAgentRows, 0, 'closed agents_pet defers row mounting');
    assert.equal(initial.genericRenders, 0, 'generic renderPopover defers rendering until open');

    const matrix: Array<{ w: number; h: number; expanded: boolean; dir: 'ltr' | 'rtl'; theme: string; scheme: 'dark' | 'light' }> = [
      { w: 1680, h: 1822, expanded: true, dir: 'ltr', theme: 'terminal-one-dark', scheme: 'dark' },
      { w: 1680, h: 1822, expanded: false, dir: 'ltr', theme: 'terminal-one-dark', scheme: 'dark' },
      { w: 1440, h: 900, expanded: true, dir: 'ltr', theme: 'default', scheme: 'light' },
      { w: 1440, h: 900, expanded: true, dir: 'rtl', theme: 'terminal-one-dark', scheme: 'dark' },
      { w: 1440, h: 900, expanded: false, dir: 'rtl', theme: 'default', scheme: 'light' },
      { w: 1024, h: 768, expanded: true, dir: 'ltr', theme: 'terminal-one-dark', scheme: 'dark' },
      { w: 1024, h: 768, expanded: false, dir: 'rtl', theme: 'terminal-one-dark', scheme: 'dark' },
      { w: 768, h: 1024, expanded: false, dir: 'ltr', theme: 'terminal-one-dark', scheme: 'dark' },
      { w: 768, h: 1024, expanded: true, dir: 'rtl', theme: 'default', scheme: 'light' },
    ];

    for (const cfg of matrix) {
      const tag = `${cfg.w}x${cfg.h}/${cfg.expanded ? 'exp' : 'col'}/${cfg.dir}/${cfg.scheme}`;
      await setVp(cfg.w, cfg.h, false);
      await ev(`
        window.__aux.setTheme({ theme: ${JSON.stringify(cfg.theme)}, scheme: ${JSON.stringify(cfg.scheme)}, contrast: 'normal' }, { persist: false });
        document.documentElement.dir = ${JSON.stringify(cfg.dir)};
        if (${cfg.w} >= 1024) window.__aux.railCollapsed.value = ${!cfg.expanded};
        else window.__aux.compactRailExpanded.value = ${cfg.expanded};
        window.__aux.shell.measure();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `);

      // Quota hover popover (stale on 1440 light to verify Refresh now + meta + View all single-row fit).
      const isStale = cfg.w === 1440 && cfg.dir === 'ltr' && cfg.scheme === 'light';
      const qAudit = await ev<PopAudit>(`
        const pill = window.__aux.getQuotaPill();
        pill.setData(window.__aux.mkQuotaData({ stale: ${isStale}, mixedWin: ${isStale} }), window.__aux.NOW);
        pill.openPopover();
        await new Promise((r) => setTimeout(r, 180));
        const pop = pill.querySelector('imp-popover');
        return window.__audit(pop, ['[data-part="refresh"]', '[data-part="pool-trailing"]', '[data-part="pool-trailing"] imp-badge', '[data-part="pool-meter"]', '[data-part="refresh-now"]', '[data-part="view-all"]']);
      `);
      assertCleanAudit(qAudit, `quota@${tag}`);
      assert.equal(qAudit.placement, 'end-start', `quota@${tag}: rail placement`);
      assert.equal(qAudit.side, cfg.dir === 'rtl' ? 'left' : 'right', `quota@${tag}: physical side`);
      assert.equal(qAudit.openNavPops, 1, `quota@${tag}: single open nav popover`);
      if (cfg.w === 1680 && cfg.expanded) await shot('quota-1680-dark.png', { x: 0, y: 0, width: 580, height: 620 });
      if (isStale) await shot('quota-stale-1440-light.png', { x: 0, y: 0, width: 580, height: 620 });

      // Agents popover (opening it must auto-close Quota -> openNavPops === 1).
      const aRes = await ev<{ audit: PopAudit; phantomBodyVisible: boolean; badgeTrailing: boolean; metaText: string }>(`
        const pop = document.querySelector('#imp-wb-nav .swarm-agents-pet-popover');
        const btn = document.querySelector('#imp-wb-nav .swarm-agents-pet-btn');
        pop.show(btn);
        await new Promise((r) => setTimeout(r, 180));
        const row = pop.querySelector('imp-list imp-row');
        const main = row?.querySelector('.swarm-pet-pop-row-main');
        const badge = row?.querySelector('imp-badge');
        const body = row?.querySelector(':scope > [data-part="body"]');
        const mr = main?.getBoundingClientRect();
        const br = badge?.getBoundingClientRect();
        const rtl = document.documentElement.dir === 'rtl';
        return {
          audit: window.__audit(pop, ['.swarm-pet-pop-sprite', '.swarm-pet-quiet-btn', 'imp-row imp-badge', '[data-action="open-agents"]']),
          phantomBodyVisible: Boolean(body && getComputedStyle(body).display !== 'none'),
          badgeTrailing: Boolean(mr && br && (rtl ? br.right <= mr.left + 0.5 : br.left >= mr.right - 0.5)),
          metaText: pop.querySelector('[data-aux="meta"]')?.textContent?.trim() ?? '',
        };
      `);
      assertCleanAudit(aRes.audit, `agents@${tag}`);
      assert.equal(aRes.audit.openNavPops, 1, `agents@${tag}: auto-closed sibling Quota popover`);
      assert.equal(aRes.phantomBodyVisible, false, `agents@${tag}: phantom empty imp-row body hidden`);
      assert.equal(aRes.badgeTrailing, true, `agents@${tag}: status badge aligned inline-end`);
      assert.equal(aRes.metaText, '5 of 8', `agents@${tag}: footer meta shows 5 of 8`);
      if (cfg.w === 1680 && cfg.expanded) await shot('agents-1680-dark.png', { x: 0, y: 0, width: 580, height: 620 });
      if (cfg.w === 1440 && cfg.expanded && cfg.dir === 'rtl') await shot('agents-1440-rtl-dark.png', { x: 860, y: 0, width: 580, height: 620 });

      // Generic structured renderPopover slot (opening via hover-intent on first pass).
      if (cfg.w === 1680 && cfg.expanded) {
        const gAudit = await ev<{ audit: PopAudit; stoleFocus: boolean; quietEarly: boolean }>(`
          document.body.tabIndex = -1;
          document.body.focus();
          const btn = document.getElementById('imp-wb-nav-tasks');
          btn.dispatchEvent(new PointerEvent('pointerenter', { bubbles: false, pointerType: 'mouse' }));
          await new Promise((r) => setTimeout(r, 80));
          const pop = [...document.querySelectorAll('#imp-wb-nav > imp-popover')].find((p) => p.anchor === btn);
          const quietEarly = !pop || !pop.open;
          await new Promise((r) => setTimeout(r, 260));
          const pop2 = [...document.querySelectorAll('#imp-wb-nav > imp-popover')].find((p) => p.anchor === btn);
          return {
            audit: pop2 ? window.__audit(pop2, ['imp-row imp-badge', '[data-aux="footer"] imp-button']) : { open: false, auxAttr: null, placement: '', side: '', rect: { left: 0, top: 0, right: 0, bottom: 0, width: 0, height: 0 }, vw: 0, vh: 0, railOverlap: false, safeBleed: false, scrollOvX: 0, listOvX: 0, clipped: ['missing'], rowHeights: [], rowDividers: [], minFontPx: 0, footerSingleRow: false, footerHeight: 0, headerHeight: 0, openNavPops: 0 },
            stoleFocus: document.activeElement !== document.body,
            quietEarly,
          };
        `);
        assert.equal(gAudit.quietEarly, true, 'generic renderPopover honors hover-intent delay');
        assert.equal(gAudit.stoleFocus, false, 'generic renderPopover hover does not steal focus');
        assertCleanAudit(gAudit.audit, `generic@${tag}`);
        assert.equal(gAudit.audit.openNavPops, 1, 'generic renderPopover auto-closed sibling Agents popover');
        await shot('generic-1680-dark.png', { x: 0, y: 0, width: 580, height: 620 });
      }

      // Close open nav popovers before next matrix case.
      await ev(`for (const p of document.querySelectorAll('imp-popover[open]')) p.hide(); await new Promise((r) => setTimeout(r, 40));`);
    }
  });

  it('2. verifies mobile 443x862 coarse-only touch suppression, bottombar clamping, >=44px rows & keyboard/Escape', async () => {
    await ev(`
      for (const p of document.querySelectorAll('imp-popover[open]')) p.hide();
      document.documentElement.dir = 'ltr';
      window.__aux.setTheme({ theme: 'terminal-one-dark', scheme: 'dark', contrast: 'normal' }, { persist: false });
    `);
    await setVp(443, 862, true);

    const touchRes = await ev<{
      coarseMq: boolean;
      openedOnTouch: number;
      openedOnMouseEnter: number;
      openedOnTapFocus: number;
      qAudit: PopAudit;
      qFocusedRow: boolean;
      qEscClosed: boolean;
      qEscRestored: boolean;
      aAudit: PopAudit;
      aEscClosed: boolean;
    }>(`
      const coarseMq = matchMedia('(any-hover: none) and (any-pointer: coarse)').matches;
      const qBtn = document.querySelector('#imp-wb-nav imp-models-quota-pill [data-part="trigger"]');
      const aBtn = document.querySelector('#imp-wb-nav .swarm-agents-pet-btn');
      const tBtn = document.getElementById('imp-wb-nav-tasks');
      for (const b of [qBtn, aBtn, tBtn]) {
        b.dispatchEvent(new PointerEvent('pointerenter', { bubbles: false, pointerType: 'touch' }));
      }
      await new Promise((r) => setTimeout(r, 280));
      const openedOnTouch = document.querySelectorAll('#imp-wb-nav imp-popover[open]').length;
      for (const b of [qBtn, aBtn, tBtn]) {
        b.dispatchEvent(new PointerEvent('pointerenter', { bubbles: false, pointerType: 'mouse' }));
      }
      await new Promise((r) => setTimeout(r, 280));
      const openedOnMouseEnter = document.querySelectorAll('#imp-wb-nav imp-popover[open]').length;
      for (const b of [qBtn, aBtn, tBtn]) {
        b.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerType: 'touch' }));
        b.focus();
      }
      await new Promise((r) => setTimeout(r, 120));
      const openedOnTapFocus = document.querySelectorAll('#imp-wb-nav imp-popover[open]').length;

      // Keyboard ArrowDown still opens Quota cleanly above bottombar; Escape closes & restores focus.
      const pill = window.__aux.getQuotaPill();
      pill.setData(window.__aux.mkQuotaData({ stale: true }), window.__aux.NOW);
      qBtn.focus();
      qBtn.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
      await new Promise((r) => setTimeout(r, 180));
      const qPop = pill.querySelector('imp-popover');
      const qFocusedRow = document.activeElement === qPop.querySelector('[data-part="pool-row"]');
      const qAudit = window.__audit(qPop, ['[data-part="refresh"]', '[data-part="pool-trailing"]', '[data-part="refresh-now"]', '[data-part="view-all"]']);
      document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      await new Promise((r) => setTimeout(r, 120));
      const qEscClosed = !qPop.open;
      const qEscRestored = document.activeElement === qBtn;

      aBtn.focus();
      aBtn.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
      await new Promise((r) => setTimeout(r, 180));
      const aPop = document.querySelector('#imp-wb-nav .swarm-agents-pet-popover');
      const aAudit = window.__audit(aPop, ['.swarm-pet-quiet-btn', 'imp-row imp-badge', '[data-action="open-agents"]']);
      aPop.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      await new Promise((r) => setTimeout(r, 120));
      const aEscClosed = !aPop.open && document.activeElement === aBtn;

      return { coarseMq, openedOnTouch, openedOnMouseEnter, openedOnTapFocus, qAudit, qFocusedRow, qEscClosed, qEscRestored, aAudit, aEscClosed };
    `);
    assert.equal(touchRes.coarseMq, true, 'mobile emulation exposes coarse-only media query');
    assert.equal(touchRes.openedOnTouch, 0, 'touch pointerenter suppressed');
    assert.equal(touchRes.openedOnMouseEnter, 0, 'coarse-only synthetic mouse pointerenter suppressed');
    assert.equal(touchRes.openedOnTapFocus, 0, 'touch tap focusin suppressed');
    assertCleanAudit(touchRes.qAudit, 'quota@443x862/mobile', { coarse: true });
    assert.equal(touchRes.qAudit.side, 'top', 'mobile bottombar places popover above bar');
    assert.equal(touchRes.qFocusedRow, true, 'ArrowDown focuses first quota row');
    assert.equal(touchRes.qEscClosed, true, 'Escape closes quota popover without focusin reopen');
    assert.equal(touchRes.qEscRestored, true, 'Escape restores focus to quota trigger');
    assertCleanAudit(touchRes.aAudit, 'agents@443x862/mobile', { coarse: true });
    assert.equal(touchRes.aEscClosed, true, 'Escape closes agents popover and restores focus');
    if (SHOTS_DIR) {
      await ev(`window.__aux.getQuotaPill().openPopover(); await new Promise((r) => setTimeout(r, 180));`);
      await shot('quota-443-mobile.png');
      await ev(`window.__aux.getQuotaPill().closePopover();`);
    }
  });

  it('3. verifies preserveDom, subtitle dedup, empty states, plain popover containment, topbar/short/standalone-rail clamping & glance/inline reuse', async () => {
    await setVp(1440, 900, false);
    await ev(`
      for (const p of document.querySelectorAll('imp-popover[open]')) p.hide();
      document.documentElement.dir = 'ltr';
      window.__aux.railCollapsed.value = false;
      window.__aux.setTheme({ theme: 'terminal-one-dark', scheme: 'dark', contrast: 'normal' }, { persist: false });
      window.__aux.shell.measure();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    `);

    const res = await ev<{
      qSubs: string[];
      qMeta: string;
      qSameRows: boolean;
      qUpdatedBadge: string;
      qRailArrowFocused: boolean;
      aSweepCancelled: boolean;
      aHoverNoFocusSteal: boolean;
      aSameRows: boolean;
      aUpdatedState: string;
      aEmptyText: string;
      aEmptyListHidden: boolean;
      notesOvX: number;
      notesPad: number;
      topAudit: PopAudit;
      plainOvX: number;
      plainFocusOpened: boolean;
      plainEscStayedClosed: boolean;
      passiveNoFocusSteal: boolean;
      standalonePlacement: string;
      standaloneClearOfRail: boolean;
      liveRtlClearOfRail: boolean;
      embeds: Array<{ id: string; ovX: number; maxRowH: number; borderW: number }>;
    }>(`
      const pill = window.__aux.getQuotaPill();
      pill.setData(window.__aux.mkQuotaData({ mixedWin: true }), window.__aux.NOW);
      // Inline-end arrow (ArrowRight in LTR) opens vertical-rail quota popover and focuses first row.
      const qBtn = pill.querySelector('[data-part="trigger"]');
      qBtn.focus();
      qBtn.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true, cancelable: true }));
      await new Promise((r) => setTimeout(r, 120));
      const qPop = pill.querySelector('imp-popover');
      const qRowsBefore = [...qPop.querySelectorAll('imp-row')];
      const qRailArrowFocused = document.activeElement === qRowsBefore[0];
      const qSubs = qRowsBefore.map((r) => r.subtitle);
      const qMeta = qPop.querySelector('[data-aux="meta"]')?.textContent?.trim() ?? '';

      // Live tick updates metrics in place -> exact same <imp-row> DOM nodes!
      pill.setData(window.__aux.mkQuotaData({ mixedWin: true, topRatio: 0.42, topVal: 511_400 }), window.__aux.NOW);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const qRowsAfter = [...qPop.querySelectorAll('imp-row')];
      const qSameRows = qRowsBefore.length === qRowsAfter.length && qRowsBefore.every((r, i) => r === qRowsAfter[i]);
      const qUpdatedBadge = qRowsAfter[0]?.querySelector('imp-badge')?.textContent?.trim() ?? '';

      // Live RTL flip + shell.measure() repositions open popover via imp-safe-rect-change.
      document.documentElement.dir = 'rtl';
      window.__aux.shell.measure();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const qRtlR = qPop.getBoundingClientRect();
      const railRtlR = window.__aux.rail.getBoundingClientRect();
      const liveRtlClearOfRail = qRtlR.right <= railRtlR.left + 0.5 && qRtlR.left >= 0;
      document.documentElement.dir = 'ltr';
      window.__aux.shell.measure();
      pill.closePopover();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

      // Agents short sweep cancels cleanly; sustained hover opens without stealing focus, preserves row DOM, and shows calm empty state.
      document.body.tabIndex = -1;
      document.body.focus();
      const aBtn = document.querySelector('#imp-wb-nav .swarm-agents-pet-btn');
      const aPop = document.querySelector('#imp-wb-nav .swarm-agents-pet-popover');
      aBtn.dispatchEvent(new PointerEvent('pointerenter', { bubbles: false, pointerType: 'mouse' }));
      await new Promise((r) => setTimeout(r, 60));
      aBtn.dispatchEvent(new PointerEvent('pointerleave', { bubbles: false, pointerType: 'mouse' }));
      await new Promise((r) => setTimeout(r, 240));
      const aSweepCancelled = !aPop.open;
      aBtn.dispatchEvent(new PointerEvent('pointerenter', { bubbles: false, pointerType: 'mouse' }));
      await new Promise((r) => setTimeout(r, 300));
      const aHoverNoFocusSteal = aPop.open && document.activeElement === document.body;
      const aLeadBefore = aPop.querySelector('imp-row[data-agent-id="lead"]');
      await window.__aux.seedAgents([
        { id: 'agent:lead', role: 'lead', status: 'blocked', activeForm: 'Updated blocker detail' },
        { id: 'agent:pm-task-318', role: 'pm', status: 'working', activeForm: 'task-318' },
      ]);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const aLeadAfter = aPop.querySelector('imp-row[data-agent-id="lead"]');
      const aSameRows = Boolean(aLeadBefore && aLeadBefore === aLeadAfter);
      const aUpdatedState = aLeadAfter?.dataset.state ?? '';
      await window.__aux.seedAgents([]);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const aEmpty = aPop.querySelector('[data-aux="empty"]');
      const aEmptyText = aEmpty && !aEmpty.hidden ? aEmpty.textContent.trim() : '';
      const aEmptyListHidden = Boolean(aPop.querySelector('imp-list')?.hidden);
      aPop.hide();

      // Plain-content renderPopover fallback gets padded [data-aux="body"] with 0px overflow.
      const nBtn = document.getElementById('imp-wb-nav-notes');
      nBtn.focus();
      nBtn.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true, cancelable: true }));
      await new Promise((r) => setTimeout(r, 120));
      const nPop = [...document.querySelectorAll('#imp-wb-nav > imp-popover')].find((p) => p.anchor === nBtn);
      const nBody = nPop?.firstElementChild;
      const notesOvX = nPop ? nPop.scrollWidth - nPop.clientWidth : 999;
      const notesPad = nBody ? parseFloat(getComputedStyle(nBody).paddingInlineStart) : 0;
      nBody?.dispatchEvent(new CustomEvent('imp-open-change', { detail: { open: true }, bubbles: true, composed: true }));
      if (nPop?.firstElementChild !== nBody) throw new Error('nested imp-open-change must not re-render slot aux popover');
      nPop?.hide();

      // Topbar quota pill uses bottom-end and stays strictly inside viewport.
      const topPill = window.__aux.topPill;
      topPill.openPopover();
      await new Promise((r) => setTimeout(r, 180));
      const topAudit = window.__audit(topPill.querySelector('imp-popover'), ['[data-part="refresh"]', '[data-part="pool-trailing"]', '[data-part="view-all"]']);
      topPill.closePopover();

      // Plain <imp-popover> grid containment, a.focus() open, Escape return-focus guard & data-passive.
      const scratch = document.getElementById('scratch');
      const pa = Object.assign(document.createElement('button'), { textContent: 'Plain' });
      const pp = document.createElement('imp-popover');
      pp.trigger = 'hover';
      pp.anchor = pa;
      pp.style.inlineSize = '260px';
      const wrap = document.createElement('div');
      wrap.style.cssText = 'display:flex;flex-direction:column;';
      const longSpan = Object.assign(document.createElement('span'), { textContent: 'x'.repeat(120) });
      longSpan.style.cssText = 'white-space:nowrap;overflow:hidden;text-overflow:ellipsis;';
      const innerBtn = Object.assign(document.createElement('button'), { textContent: 'Inside' });
      wrap.append(longSpan, innerBtn);
      pp.append(wrap);
      scratch.append(pa, pp);
      pa.focus();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const plainFocusOpened = pp.open;
      const plainOvX = pp.scrollWidth - pp.clientWidth;
      innerBtn.focus();
      pp.hide();
      pa.focus();
      await new Promise((r) => requestAnimationFrame(r));
      const plainEscStayedClosed = !pp.open;

      const pas = document.createElement('imp-popover');
      pas.trigger = 'manual';
      pas.dataset.passive = '';
      pas.anchor = pa;
      pas.append(Object.assign(document.createElement('button'), { textContent: 'Link' }));
      scratch.append(pas);
      document.body.focus();
      pas.show(pa);
      await new Promise((r) => requestAnimationFrame(r));
      const passiveNoFocusSteal = pas.open && document.activeElement === document.body;
      pas.hide();

      // Standalone quota_pill inside a [data-slot="rail"] outside bottombar.ts resolves end-start.
      const sRail = document.createElement('div');
      sRail.dataset.slot = 'rail';
      sRail.style.cssText = 'position:fixed;left:0;top:200px;width:210px;height:300px;';
      const sPill = document.createElement('imp-models-quota-pill');
      sRail.append(sPill);
      document.body.append(sRail);
      sPill.setData(window.__aux.mkQuotaData(), window.__aux.NOW);
      sPill.openPopover();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const sp = sPill.querySelector('imp-popover');
      const standalonePlacement = sp.placement;
      const standaloneClearOfRail = sp.getBoundingClientRect().left >= 210;
      sPill.closePopover();
      sRail.remove();
      scratch.replaceChildren();

      // Standalone glance & inline aux-view cards.
      const embeds = ['aux-glance', 'aux-inline'].map((id) => {
        const el = document.getElementById(id);
        const rhs = [...el.querySelectorAll('imp-row')].map((r) => r.getBoundingClientRect().height);
        return {
          id,
          ovX: el.scrollWidth - el.clientWidth,
          maxRowH: Math.max(...rhs),
          borderW: parseFloat(getComputedStyle(el).borderTopWidth) || 0,
        };
      });

      return {
        qSubs, qMeta, qSameRows, qUpdatedBadge, qRailArrowFocused,
        aSweepCancelled, aHoverNoFocusSteal, aSameRows, aUpdatedState, aEmptyText, aEmptyListHidden,
        notesOvX, notesPad, topAudit,
        plainOvX, plainFocusOpened, plainEscStayedClosed, passiveNoFocusSteal,
        standalonePlacement, standaloneClearOfRail, liveRtlClearOfRail, embeds,
      };
    `);

    assert.equal(res.qRailArrowFocused, true, 'ArrowRight on LTR vertical rail quota opens popover and focuses first row');
    assert.ok(res.qSubs[0]?.startsWith('Input · ') && !res.qSubs[0]?.includes('Input tok/s') && !res.qSubs[0]?.endsWith('· 5m'), `deduped subtitle: ${res.qSubs[0]}`);
    assert.ok(res.qSubs[1]?.endsWith('· 1h'), `distinct window preserved: ${res.qSubs[1]}`);
    assert.equal(res.qMeta, '4 of 21', 'quota footer meta shows 4 of 21');
    assert.equal(res.qSameRows, true, 'quota preserveDom keeps exact <imp-row> identity on live tick');
    assert.equal(res.qUpdatedBadge, '42%', 'quota row badge updated in place');
    assert.equal(res.liveRtlClearOfRail, true, 'open popover repositions clear of rail on live RTL flip');
    assert.equal(res.aSweepCancelled, true, 'agents_pet cancels pending hover open on quick pointerleave');
    assert.equal(res.aHoverNoFocusSteal, true, 'agents_pet hover opens without stealing focus');
    assert.equal(res.aSameRows, true, 'agents_pet preserveDom keeps exact <imp-row> identity on live tick');
    assert.equal(res.aUpdatedState, 'blocked', 'agents_pet row state updated in place');
    assert.ok(res.aEmptyText.length > 0 && res.aEmptyListHidden, `agents_pet calm empty state: ${res.aEmptyText}`);
    assert.ok(res.notesOvX <= 0 && res.notesPad >= 8, `plain renderPopover padded & bounded: ovX=${res.notesOvX} pad=${res.notesPad}`);
    assertCleanAudit(res.topAudit, 'quota@topbar');
    assert.equal(res.topAudit.placement, 'bottom-end', 'topbar quota keeps bottom-end placement');
    assert.equal(res.plainFocusOpened, true, 'plain hover popover still opens on programmatic focus');
    assert.ok(res.plainOvX <= 0, `plain fixed-width popover overflow ${res.plainOvX}px`);
    assert.equal(res.plainEscStayedClosed, true, 'plain hover popover does not reopen when focus returns from inside');
    assert.equal(res.passiveNoFocusSteal, true, 'data-passive manual popover does not steal focus');
    assert.equal(res.standalonePlacement, 'end-start', 'standalone rail quota resolves end-start');
    assert.equal(res.standaloneClearOfRail, true, 'standalone rail quota clears 210px rail');
    for (const e of res.embeds) {
      assert.ok(e.ovX <= 0 && e.maxRowH <= 40 && e.borderW >= 1, `embed ${JSON.stringify(e)}`);
    }

    // Real CDP inline-end arrow + Escape (exercising CloseWatcher/onDismiss) restores focus to trigger without reopening.
    const sendKey = async (key: string, vk: number, code = key): Promise<void> => {
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key, code, windowsVirtualKeyCode: vk });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk });
    };
    await ev(`document.querySelector('#imp-wb-nav .swarm-agents-pet-btn').focus();`);
    await sendKey('ArrowRight', 39);
    await ev(`await new Promise((r) => setTimeout(r, 80));`);
    assert.equal(await ev<boolean>(`
      const p = document.querySelector('#imp-wb-nav .swarm-agents-pet-popover');
      return Boolean(p?.open && document.activeElement === p.querySelector('.swarm-pet-pop-sprite'));
    `), true, 'real ArrowRight opens LTR vertical-rail agents_pet popover and focuses sprite');
    await sendKey('Escape', 27);
    await ev(`await new Promise((r) => setTimeout(r, 120));`);
    assert.deepEqual(await ev<{ open: boolean; focused: boolean; expanded: string | null }>(`
      const b = document.querySelector('#imp-wb-nav .swarm-agents-pet-btn');
      const p = document.querySelector('#imp-wb-nav .swarm-agents-pet-popover');
      return { open: Boolean(p?.open), focused: document.activeElement === b, expanded: b?.getAttribute('aria-expanded') ?? null };
    `), { open: false, focused: true, expanded: 'false' }, 'real Escape closes agents_pet popover and restores focus');

    // Short viewport (1024x320) keeps header & footer pinned inside viewport while list scrolls.
    await setVp(1024, 320, false);
    const shortAudit = await ev<PopAudit>(`
      const pill = window.__aux.getQuotaPill();
      pill.openPopover();
      await new Promise((r) => setTimeout(r, 180));
      const a = window.__audit(pill.querySelector('imp-popover'), ['[data-part="refresh"]', '[data-part="view-all"]']);
      pill.closePopover();
      return a;
    `);
    assertCleanAudit(shortAudit, 'quota@1024x320/short');

    // Narrow viewport (320x568) stays 100% inside viewport with 0px horizontal overflow.
    await setVp(320, 568, true);
    const narrowAudit = await ev<PopAudit>(`
      const pill = window.__aux.getQuotaPill();
      pill.setData(window.__aux.mkQuotaData({ stale: true }), window.__aux.NOW);
      pill.openPopover();
      await new Promise((r) => setTimeout(r, 180));
      const a = window.__audit(pill.querySelector('imp-popover'), ['[data-part="refresh"]', '[data-part="pool-trailing"]', '[data-part="refresh-now"]', '[data-part="view-all"]']);
      pill.closePopover();
      return a;
    `);
    assertCleanAudit(narrowAudit, 'quota@320x568/narrow', { coarse: true });

    assert.deepEqual(errors, [], `unexpected runtime/console errors: ${errors.join(' | ')}`);
  });

  it('4. reconciles vertical-rail ArrowDown/ArrowUp roving (expanded/collapsed, LTR/RTL) with inline-end popover open, Enter/Space nav & horizontal topbar ArrowDown', async () => {
    const sendKey = async (key: string, vk: number, code = key, text?: string): Promise<void> => {
      await cdp.send('Input.dispatchKeyEvent', {
        type: 'keyDown', key, code, windowsVirtualKeyCode: vk, ...(text !== undefined ? { text } : {}),
      });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk });
    };

    for (const [w, h] of [[1024, 768], [1440, 900]] as const) {
      await setVp(w, h, false);
      for (const expanded of [false, true] as const) {
        for (const dir of ['ltr', 'rtl'] as const) {
          const tag = `rail ${w}x${h} expanded=${expanded} ${dir}`;
          const openKey = dir === 'rtl' ? 'ArrowLeft' : 'ArrowRight';
          const wrongKey = dir === 'rtl' ? 'ArrowRight' : 'ArrowLeft';
          const probe = await ev<{
            orientation: string;
            railExpanded: string;
            downSeq: string[];
            upSeq: string[];
            tabStopsAfterDown: string[];
            openDuringRove: number;
            wrongOpened: number;
            modOpened: number;
            opens: Array<{ id: string; opened: boolean; focusedInside: boolean; escClosed: boolean; escRestored: boolean; expandedAfter: string | null }>;
          }>(`
            for (const p of document.querySelectorAll('imp-popover[open]')) p.hide();
            document.documentElement.dir = ${JSON.stringify(dir)};
            window.__aux.railCollapsed.value = ${!expanded};
            window.__aux.shell.measure();
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            const nav = document.getElementById('imp-wb-nav');
            const press = (key, extra = {}) => {
              document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...extra }));
              return document.activeElement?.dataset?.slotId || '';
            };
            const openCount = () => nav.querySelectorAll('imp-popover[open]').length;
            let openDuringRove = 0;
            nav.querySelector('button[data-slot-id="tasks"]').focus();
            const downSeq = [];
            for (let i = 0; i < 4; i++) {
              downSeq.push(press('ArrowDown'));
              openDuringRove += openCount();
            }
            const tabStopsAfterDown = [...nav.querySelectorAll('button[data-slot-id]')]
              .filter((b) => b.getAttribute('tabindex') === '0')
              .map((b) => b.dataset.slotId || '');
            const upSeq = [];
            for (let i = 0; i < 4; i++) {
              upSeq.push(press('ArrowUp'));
              openDuringRove += openCount();
            }

            const cases = [
              {
                id: 'tasks',
                btn: document.getElementById('imp-wb-nav-tasks'),
                getPop: () => [...nav.querySelectorAll(':scope > imp-popover')].find((p) => p.anchor === document.getElementById('imp-wb-nav-tasks')),
                focusSel: 'imp-row',
              },
              {
                id: 'agents',
                btn: nav.querySelector('.swarm-agents-pet-btn'),
                getPop: () => nav.querySelector('.swarm-agents-pet-popover'),
                focusSel: '.swarm-pet-pop-sprite',
              },
              {
                id: 'quota',
                btn: nav.querySelector('imp-models-quota-pill [data-part="trigger"]'),
                getPop: () => nav.querySelector('imp-models-quota-pill imp-popover'),
                focusSel: '[data-part="pool-row"]',
              },
            ];
            let wrongOpened = 0;
            let modOpened = 0;
            const opens = [];
            for (const c of cases) {
              c.btn.focus();
              press(${JSON.stringify(wrongKey)});
              if (c.getPop()?.open || document.activeElement !== c.btn) wrongOpened++;
              press(${JSON.stringify(openKey)}, { shiftKey: true });
              press(${JSON.stringify(openKey)}, { altKey: true });
              if (c.getPop()?.open || document.activeElement !== c.btn) modOpened++;
              press(${JSON.stringify(openKey)});
              await new Promise((r) => requestAnimationFrame(r));
              const pop = c.getPop();
              const opened = Boolean(pop?.open);
              const focusedInside = Boolean(pop && document.activeElement === pop.querySelector(c.focusSel));
              (document.activeElement ?? pop ?? c.btn).dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
              await new Promise((r) => requestAnimationFrame(r));
              opens.push({
                id: c.id,
                opened,
                focusedInside,
                escClosed: !pop?.open,
                escRestored: document.activeElement === c.btn,
                expandedAfter: c.btn.getAttribute('aria-expanded'),
              });
            }
            return {
              orientation: nav.dataset.orientation || '',
              railExpanded: window.__aux.rail.dataset.expanded || '',
              downSeq,
              upSeq,
              tabStopsAfterDown,
              openDuringRove,
              wrongOpened,
              modOpened,
              opens,
            };
          `);
          assert.equal(probe.orientation, 'vertical', `${tag}: orientation`);
          assert.equal(probe.railExpanded, String(expanded), `${tag}: rail expanded`);
          assert.deepEqual(probe.downSeq, ['notes', 'agents', 'quota', 'settings'], `${tag}: ArrowDown roves past all aux slots`);
          assert.deepEqual(probe.upSeq, ['quota', 'agents', 'notes', 'tasks'], `${tag}: ArrowUp roves back past all aux slots`);
          assert.deepEqual(probe.tabStopsAfterDown, ['settings'], `${tag}: single roving tabindex=0`);
          assert.equal(probe.openDuringRove, 0, `${tag}: ArrowDown/ArrowUp never open aux popovers`);
          assert.equal(probe.wrongOpened, 0, `${tag}: ${wrongKey} does not open popover or move focus`);
          assert.equal(probe.modOpened, 0, `${tag}: modified ${openKey} does not open popover`);
          for (const o of probe.opens) {
            assert.deepEqual(
              o,
              { id: o.id, opened: true, focusedInside: true, escClosed: true, escRestored: true, expandedAfter: 'false' },
              `${tag}: ${o.id} ${openKey} open + Escape restore`,
            );
          }
        }
      }
    }

    // Real CDP RTL ArrowLeft + Escape on quota_pill and agents_pet, then Enter/Space primary navigation in LTR.
    for (const [label, btnSel, popSel, focusSel] of [
      ['quota_pill', '#imp-wb-nav imp-models-quota-pill [data-part="trigger"]', '#imp-wb-nav imp-models-quota-pill imp-popover', '[data-part="pool-row"]'],
      ['agents_pet', '#imp-wb-nav .swarm-agents-pet-btn', '#imp-wb-nav .swarm-agents-pet-popover', '.swarm-pet-pop-sprite'],
    ] as const) {
      await ev(`document.querySelector(${JSON.stringify(btnSel)}).focus();`);
      await sendKey('ArrowLeft', 37);
      await ev(`await new Promise((r) => setTimeout(r, 80));`);
      assert.equal(await ev<boolean>(`
        const p = document.querySelector(${JSON.stringify(popSel)});
        return Boolean(p?.open && document.activeElement === p.querySelector(${JSON.stringify(focusSel)}));
      `), true, `real ArrowLeft opens RTL vertical-rail ${label} popover and focuses target`);
      await sendKey('Escape', 27);
      await ev(`await new Promise((r) => setTimeout(r, 120));`);
      assert.equal(await ev<boolean>(`
        const b = document.querySelector(${JSON.stringify(btnSel)});
        const p = document.querySelector(${JSON.stringify(popSel)});
        return !p?.open && document.activeElement === b && b?.getAttribute('aria-expanded') === 'false';
      `), true, `real Escape closes RTL ${label} popover and restores focus`);
    }

    await ev(`
      document.documentElement.dir = 'ltr';
      window.__aux.shell.measure();
      window.__aux.navs.length = 0;
      window.__agentNavs = [];
      window.__agentNavAc = new AbortController();
      document.addEventListener('imp-navigate', (e) => window.__agentNavs.push(e.detail?.view || ''), { signal: window.__agentNavAc.signal });
      await new Promise((r) => requestAnimationFrame(r));
      document.querySelector('#imp-wb-nav .swarm-agents-pet-btn').focus();
    `);
    await sendKey('Enter', 13, 'Enter', '\r');
    await sendKey(' ', 32, 'Space', ' ');
    await ev(`document.querySelector('#imp-wb-nav imp-models-quota-pill [data-part="trigger"]').focus();`);
    await sendKey('Enter', 13, 'Enter', '\r');
    await sendKey(' ', 32, 'Space', ' ');
    await ev(`document.getElementById('imp-wb-nav-notes').focus();`);
    await sendKey('Enter', 13, 'Enter', '\r');
    await sendKey(' ', 32, 'Space', ' ');
    const navCheck = await ev<{ agentNavs: string[]; navs: string[]; openPops: number }>(`
      await new Promise((r) => requestAnimationFrame(r));
      window.__agentNavAc.abort();
      history.replaceState(null, '', '/');
      return {
        agentNavs: [...window.__agentNavs],
        navs: [...window.__aux.navs],
        openPops: document.querySelectorAll('#imp-wb-nav imp-popover[open]').length,
      };
    `);
    assert.deepEqual(navCheck.agentNavs, ['agents', 'agents'], 'Enter & Space navigate agents_pet rail item');
    assert.deepEqual(navCheck.navs, ['?view=quota', '?view=quota', 'view:notes', 'view:notes'], 'Enter & Space navigate quota & generic rail items');
    assert.equal(navCheck.openPops, 0, 'Enter & Space do not open rail aux popovers');

    // Horizontal #pane-topbar: ArrowLeft/ArrowRight rove (LTR & RTL) and ArrowDown opens aux popovers.
    const topRes = await ev<{
      ltrRight: string;
      ltrLeft: string;
      rtlLeft: string;
      rtlRight: string;
      openDuringRove: number;
      qDownOk: boolean;
      qEscOk: boolean;
      aDownOk: boolean;
      aEscOk: boolean;
      gRightRoved: boolean;
      gDownOk: boolean;
      gEscOk: boolean;
    }>(`
      const { mountWorkbenchTopbar, renderStructuredAux, registry, dispatcher, signal, mkQuotaData, NOW } = window.__aux;
      const host = document.createElement('div');
      document.getElementById('pane-topbar').append(host);
      const tbAc = new AbortController();
      const topSlots = signal([
        {
          id: 'quota', plugin: 'models', region: 'top-status', order: 10, icon: 'gauge', ariaLabel: 'Quota',
          action: { kind: 'view', viewId: 'quota' },
          mountWidget: (h) => {
            const p = document.createElement('imp-models-quota-pill');
            h.append(p);
            p.setData(mkQuotaData(), NOW);
          },
        },
        {
          id: 'agents', plugin: 'swarm', region: 'top-status', order: 20, icon: 'cat', ariaLabel: 'Agents',
          action: { kind: 'view', viewId: 'agents' },
          mountWidget: (h, sig) => {
            void registry.mount({ kind: 'swarm.agents_pet', paneId: 'topbar:agents', root: h, signal: sig, params: {} });
          },
        },
      ]);
      mountWorkbenchTopbar(host, {
        view: signal('chat'),
        slots: topSlots,
        navigateView: () => {},
        dispatcher,
        signal: tbAc.signal,
      });
      for (let i = 0; i < 40 && !host.querySelector('.swarm-agents-pet-btn'); i++) {
        await new Promise((r) => setTimeout(r, 20));
      }
      const qBtn = host.querySelector('imp-models-quota-pill [data-part="trigger"]');
      const qPop = host.querySelector('imp-models-quota-pill imp-popover');
      const aBtn = host.querySelector('.swarm-agents-pet-btn');
      const aPop = host.querySelector('.swarm-agents-pet-popover');
      const who = () => (document.activeElement === qBtn ? 'quota' : document.activeElement === aBtn ? 'agents' : '');
      const press = (key) => document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }));
      const openCount = () => host.querySelectorAll('imp-popover[open]').length;
      let openDuringRove = 0;

      document.documentElement.dir = 'ltr';
      qBtn.focus();
      press('ArrowRight'); const ltrRight = who(); openDuringRove += openCount();
      press('ArrowLeft'); const ltrLeft = who(); openDuringRove += openCount();

      document.documentElement.dir = 'rtl';
      qBtn.focus();
      press('ArrowLeft'); const rtlLeft = who(); openDuringRove += openCount();
      press('ArrowRight'); const rtlRight = who(); openDuringRove += openCount();
      document.documentElement.dir = 'ltr';

      qBtn.focus();
      press('ArrowDown');
      await new Promise((r) => requestAnimationFrame(r));
      const qDownOk = Boolean(qPop.open && document.activeElement === qPop.querySelector('[data-part="pool-row"]'));
      press('Escape');
      await new Promise((r) => requestAnimationFrame(r));
      const qEscOk = !qPop.open && document.activeElement === qBtn;

      aBtn.focus();
      press('ArrowDown');
      await new Promise((r) => requestAnimationFrame(r));
      const aDownOk = Boolean(aPop.open && document.activeElement === aPop.querySelector('.swarm-pet-pop-sprite'));
      press('Escape');
      await new Promise((r) => requestAnimationFrame(r));
      const aEscOk = !aPop.open && document.activeElement === aBtn;

      // Generic renderPopover slot in horizontal #pane-topbar also roves on ArrowRight and opens on ArrowDown.
      topSlots.value = [
        {
          id: 'tasks', plugin: 'tasks', region: 'top-status', order: 10, icon: 'check-square', ariaLabel: 'Tasks',
          action: { kind: 'view', viewId: 'tasks' },
          renderPopover: renderStructuredAux,
        },
        {
          id: 'notes', plugin: 'notes', region: 'top-status', order: 20, icon: 'file', ariaLabel: 'Notes',
          action: { kind: 'view', viewId: 'notes' },
        },
      ];
      await new Promise((r) => requestAnimationFrame(r));
      const gBtn = host.querySelector('button[data-slot-id="tasks"]');
      const nBtn = host.querySelector('button[data-slot-id="notes"]');
      gBtn.focus();
      press('ArrowRight');
      const gRightRoved = document.activeElement === nBtn && openCount() === 0;
      gBtn.focus();
      press('ArrowDown');
      await new Promise((r) => requestAnimationFrame(r));
      const gPop = [...host.querySelectorAll('imp-popover')].find((p) => p.anchor === gBtn);
      const gDownOk = Boolean(gPop?.open && document.activeElement === gPop.querySelector('imp-row'));
      press('Escape');
      await new Promise((r) => requestAnimationFrame(r));
      const gEscOk = !gPop?.open && document.activeElement === gBtn;

      tbAc.abort();
      host.remove();
      return {
        ltrRight, ltrLeft, rtlLeft, rtlRight, openDuringRove,
        qDownOk, qEscOk, aDownOk, aEscOk, gRightRoved, gDownOk, gEscOk,
      };
    `);
    assert.deepEqual(topRes, {
      ltrRight: 'agents',
      ltrLeft: 'quota',
      rtlLeft: 'agents',
      rtlRight: 'quota',
      openDuringRove: 0,
      qDownOk: true,
      qEscOk: true,
      aDownOk: true,
      aEscOk: true,
      gRightRoved: true,
      gDownOk: true,
      gEscOk: true,
    }, 'horizontal #pane-topbar keeps ArrowLeft/ArrowRight roving and ArrowDown aux popover open');

    assert.deepEqual(errors, [], `unexpected runtime/console errors: ${errors.join(' | ')}`);
  });
});
