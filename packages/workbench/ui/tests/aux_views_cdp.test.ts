// Real-server headless CDP suite for reusable multi-context [[ui.pages.aux_views]] (task-377):
// - Cold root boot: 0 requests for aux_views.js and declarative aux *.view.json / *.doc.json specs.
// - All 7 1P views (chat, tasks, flywheel, agents, views, quota, settings) hover cleanly in
//   #pane-rail across 1680x1822, 1440x900, 1024x768, and 768x1024 (expanded/collapsed, LTR/RTL)
//   with 0px viewport/rail/safeWorkRect overflow, <= 320px width, <= 5 dense <= 40px hairline rows,
//   >= 11px font floor, single-row footer, <= 1 open popover at a time, keyboard ArrowRight/Left,
//   Escape/pointer-leave/click dismiss, and preserveDom row identity on live updates.
// - Secondary glance embed in /?view=views (non-recursive) & inline mountAuxView embed + fallback.
// - Mobile 443x862 coarse touch: suppresses hover popovers, taps navigate directly, glance/inline
//   render cleanly with 0px overflow and >= 44px coarse rows.
// - Ring 2/3 Capability::Widgets + taint read-only clamping (0 main-frame ESM) & disabled-plugin drop.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import { dsCommit, dsSeedReply, dsSeedTask } from '../../../../clients/web/tests/direct_store_seed.ts';
import { captureResidue, checkAriaExpanded, diffResidue, dispatchPointerTap } from '../../../../clients/web/tests/interaction_roundtrip.ts';
import {
  buildFirstPartyPluginSpec,
  composeMvpPlugins,
  dsSeedProjectedPageViews,
  type MvpManifestDoc,
  type PluginOverlayProxy,
  readMvpPlugins,
  rmDirAsync,
  stageUiDirAssets,
  startPluginOverlayProxy,
  stopProcAndWait,
  writeUiDirMvpPlugins,
} from '../../../../clients/web/tests/static_plugin_harness.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const CHROME = findChromeBin();
const IMP_BIN = [process.env['IMP_BIN'], resolve(REPO_ROOT, 'target/debug/imp'), resolve(REPO_ROOT, 'target/release/imp')]
  .find((p): p is string => Boolean(p && existsSync(p))) ?? null;
const REQUIRE = process.env['IMP_REQUIRE_CDP'] === '1';
const SKIP = !CHROME && !REQUIRE ? 'Chrome unavailable' : !IMP_BIN && !REQUIRE ? 'IMP_BIN unavailable' : false;

const SEVEN_VIEWS: readonly (readonly [string, string])[] = [
  ['chat', 'swarm.chat'],
  ['brief', 'swarm.brief'],
  ['tasks', 'tasks.tasks'],
  ['flywheel', 'flywheel.flywheel'],
  ['agents', 'swarm.agents'],
  ['views', 'views.views'],
  ['quota', 'models.quota'],
  ['settings', 'workbench.settings'],
];

const allocPort = (): Promise<number> => new Promise((res, rej) => {
  const s = createServer();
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

interface AuxAudit {
  readonly found: boolean;
  readonly open: boolean;
  readonly auxAttr: string | null;
  readonly state: string;
  readonly rect: { left: number; top: number; right: number; bottom: number; width: number; height: number };
  readonly vw: number;
  readonly vh: number;
  readonly railOverlap: boolean;
  readonly safeBleed: boolean;
  readonly scrollOvX: number;
  readonly listOvX: number;
  readonly docOvX: number;
  readonly hasHeader: boolean;
  readonly hasFooter: boolean;
  readonly footerSingleRow: boolean;
  readonly rowHeights: number[];
  readonly rowDividers: number[];
  readonly minFontPx: number;
  readonly nestedCards: number;
  readonly openNavPops: number;
  readonly openNavTips: number;
  readonly clipped: string[];
  readonly text: string;
}

const AUDIT_FN = `(el, isPop) => {
  if (!el) return { found: false };
  const pr = el.getBoundingClientRect();
  const vw = window.innerWidth, vh = window.innerHeight;
  const rail = document.getElementById('pane-rail');
  let railOverlap = false;
  if (isPop && rail && !rail.hidden) {
    const rr = rail.getBoundingClientRect();
    if (rr.width > 0 && rr.height > 0) {
      railOverlap = pr.left < rr.right - 0.5 && pr.right > rr.left + 0.5 && pr.top < rr.bottom - 0.5 && pr.bottom > rr.top + 0.5;
    }
  }
  let safeBleed = false;
  const shell = document.getElementById('shell');
  if (isPop && shell && shell.safeWorkRect) {
    const sr = shell.safeWorkRect;
    if (sr.width > 0 && sr.height > 0) {
      safeBleed = pr.left < sr.left - 1 || pr.right > sr.right + 1 || pr.top < sr.top - 1 || pr.bottom > sr.bottom + 1;
    }
  }
  const list = el.querySelector('imp-list');
  const rows = [...el.querySelectorAll('imp-list imp-row')].filter((r) => !r.hidden && !r.closest('[hidden]'));
  const rowHeights = rows.map((r) => Math.round(r.getBoundingClientRect().height * 10) / 10);
  const rowDividers = rows.slice(1).map((r) => {
    const cs = getComputedStyle(r);
    const w = parseFloat(cs.borderBlockStartWidth) || 0;
    return cs.borderBlockStartColor === 'transparent' || cs.borderBlockStartColor === 'rgba(0, 0, 0, 0)' ? 0 : w;
  });
  const clipped = [];
  for (const c of el.querySelectorAll('[data-aux="header"] > *, [data-aux="footer"] > *, imp-row [data-slot="trailing"]')) {
    if (c.hidden || c.closest('[hidden]')) continue;
    const cr = c.getBoundingClientRect();
    if (cr.width <= 0 || cr.height <= 0) continue;
    if (cr.left < pr.left - 0.5 || cr.right > pr.right + 0.5) {
      clipped.push((c.tagName || 'el') + ':' + Math.round(cr.left) + '..' + Math.round(cr.right));
    }
  }
  let minFontPx = Infinity;
  for (const t of el.querySelectorAll('[data-aux="title"],[data-aux="kpi"],[data-aux="sub"],[data-aux="meta"],[data-aux="empty"],[data-part="title"],[data-part="subtitle"],imp-badge')) {
    if (t.hidden || t.closest('[hidden]') || !(t.textContent || '').trim()) continue;
    const fs = parseFloat(getComputedStyle(t).fontSize);
    if (Number.isFinite(fs) && fs < minFontPx) minFontPx = fs;
  }
  const head = el.querySelector('[data-aux="header"]');
  const foot = el.querySelector('[data-aux="footer"]');
  const footKids = foot && !foot.hidden ? [...foot.children].filter((c) => !c.hidden && c.getBoundingClientRect().width > 0) : [];
  const footCys = footKids.map((c) => { const r = c.getBoundingClientRect(); return r.top + r.height / 2; });
  const host = el.matches('[data-imp-aux-host]') ? el : el.querySelector('[data-imp-aux-host]');
  return {
    found: true,
    open: isPop ? Boolean(el.open && el.matches(':popover-open')) : true,
    auxAttr: el.getAttribute('data-imp-aux'),
    state: host?.dataset?.auxState || (rows.length ? 'ready' : 'empty'),
    rect: { left: pr.left, top: pr.top, right: pr.right, bottom: pr.bottom, width: pr.width, height: pr.height },
    vw, vh, railOverlap, safeBleed,
    scrollOvX: el.scrollWidth - el.clientWidth,
    listOvX: list && !list.hidden ? list.scrollWidth - list.clientWidth : 0,
    docOvX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
    hasHeader: Boolean(head && !head.hidden),
    hasFooter: Boolean(foot && !foot.hidden),
    footerSingleRow: footCys.length <= 1 || (Math.max(...footCys) - Math.min(...footCys)) <= 4,
    rowHeights, rowDividers,
    minFontPx: Number.isFinite(minFontPx) ? minFontPx : 0,
    nestedCards: el.querySelectorAll('imp-card, [data-imp-aux="glance"], [data-imp-aux="inline"], [data-imp-aux-host] [data-imp-aux-host]').length,
    openNavPops: document.querySelectorAll('#imp-wb-nav imp-popover[open]').length,
    openNavTips: document.querySelectorAll('#imp-wb-nav imp-tooltip[open]').length,
    clipped,
    text: (el.textContent || '').trim(),
  };
}`;

function assertAuxAudit(a: AuxAudit, label: string, opts: { isPop: boolean; wantAttr: string; coarse?: boolean; minRows?: number }): void {
  assert.equal(a.found, true, `${label}: element missing`);
  assert.equal(a.open, true, `${label}: must be open`);
  assert.equal(a.auxAttr, opts.wantAttr, `${label}: data-imp-aux`);
  assert.notEqual(a.state, 'loading', `${label}: stuck loading`);
  assert.ok(a.rect.width > 0 && a.rect.width <= 321, `${label}: width ${a.rect.width}px must be <= 320px`);
  assert.ok(a.rect.left >= -0.5 && a.rect.right <= a.vw + 0.5, `${label}: x outside ${a.vw}: ${JSON.stringify(a.rect)}`);
  if (opts.isPop) {
    assert.ok(a.rect.top >= -0.5 && a.rect.bottom <= a.vh + 0.5, `${label}: y outside ${a.vh}: ${JSON.stringify(a.rect)}`);
    assert.equal(a.railOverlap, false, `${label}: overlaps #pane-rail`);
    assert.equal(a.safeBleed, false, `${label}: bleeds outside safeWorkRect ${JSON.stringify(a.rect)}`);
    assert.equal(a.openNavPops, 1, `${label}: expected exactly 1 open nav popover, got ${a.openNavPops}`);
    assert.equal(a.openNavTips, 0, `${label}: duplicate nav tooltip open`);
  }
  assert.ok(a.scrollOvX <= 0, `${label}: scrollOvX=${a.scrollOvX}`);
  assert.ok(a.listOvX <= 0, `${label}: listOvX=${a.listOvX}`);
  assert.ok(a.docOvX <= 0, `${label}: docOvX=${a.docOvX}`);
  assert.deepEqual(a.clipped, [], `${label}: clipped children`);
  assert.equal(a.hasHeader, true, `${label}: missing header`);
  assert.equal(a.hasFooter, true, `${label}: missing footer`);
  assert.equal(a.footerSingleRow, true, `${label}: footer wrapped`);
  assert.equal(a.nestedCards, 0, `${label}: nested cards/aux hosts`);
  assert.ok(a.rowHeights.length <= 5, `${label}: ${a.rowHeights.length} rows exceeds max 5`);
  if (opts.minRows !== undefined) {
    assert.ok(a.rowHeights.length >= opts.minRows, `${label}: expected >= ${opts.minRows} rows, got ${a.rowHeights.length} (${a.text})`);
  }
  assert.ok(a.rowDividers.every((w) => w >= 1), `${label}: missing hairline dividers ${JSON.stringify(a.rowDividers)}`);
  assert.ok(a.minFontPx >= 11, `${label}: minFontPx=${a.minFontPx} < 11`);
  if (opts.coarse) {
    assert.ok(a.rowHeights.every((h) => h >= 44), `${label}: coarse rows < 44px: ${JSON.stringify(a.rowHeights)}`);
  } else {
    assert.ok(a.rowHeights.every((h) => h <= 40), `${label}: desktop rows > 40px: ${JSON.stringify(a.rowHeights)}`);
  }
}

const READY_EXPR = `Boolean(
  window.__impWorkbench
  && document.getElementById('shell')
  && !document.getElementById('shell').dataset.pluginsPending
  && document.querySelector('#imp-wb-nav button[data-slot-id="chat"]')
  && window.__impWorkbench.pages.peek().some((p) => p.id === 'views')
)`;

describe('multi-context [[ui.pages.aux_views]] real-server CDP suite (task-377)', { skip: SKIP }, () => {
  let baseUrl = '';
  let upstreamUrl = '';
  let srvTmp = '';
  let uiDir = '';
  let cfgPath = '';
  let r2Dir = '';
  let r3bDir = '';
  let chrTmp = '';
  let baseMvp!: MvpManifestDoc;
  let proxy: PluginOverlayProxy | null = null;
  const r2Sha16 = 'a2a2a2a2a2a2a2a2';
  const r3bSha16 = 'a3b3a3b3a3b3a3b3';
  let srv: ChildProcess | null = null;
  let chr: ChildProcess | null = null;
  let cdp!: Cdp;
  const errors: string[] = [];
  const requestedUrls: string[] = [];

  const baseCfg = (extra = ''): string =>
    `[ui]\ndeveloper_mode = true\nuser_name = "tester"\ntheme = "default"\ncolor_scheme = "dark"\nfrontend_dir = ${JSON.stringify(uiDir)}\n\n[plugins.flywheel]\nenabled = true\n${extra}`;

  const ev = async <T>(body: string): Promise<T> => {
    const out = await cdp.send('Runtime.evaluate', { expression: `(async()=>{${body}})()`, awaitPromise: true, returnByValue: true });
    const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'eval error');
    return (out['result'] as { value?: T } | undefined)?.value as T;
  };

  const waitFor = async (expr: string, label: string, timeoutMs = 15_000): Promise<void> => {
    const t0 = Date.now();
    while (Date.now() - t0 < timeoutMs) {
      if (await ev<boolean>(`return Boolean(${expr});`)) return;
      await sleep(50);
    }
    const diag = await ev<string>(`return JSON.stringify({ href: location.href, view: window.__impWorkbench?.view.peek(), params: window.__impWorkbench?.params.peek(), phase: window.__impWorkbench?.state.sync.peek().phase, host: document.querySelector('[data-widget="views.host"]')?.textContent?.slice(0, 200), aux: document.querySelector('[data-part="page-aux-preview"]')?.outerHTML?.slice(0, 300), rows: document.querySelectorAll('.vw-row').length });`).catch((e) => String(e));
    throw new Error(`timed out waiting for ${label} | ${diag}`);
  };

  const setVp = async (width: number, height: number, mobile: boolean): Promise<void> => {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile, ...(mobile ? { maxTouchPoints: 5 } : {}) });
    await ev('window.__impWorkbench?.shell?.measure?.(); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
  };

  const hoverSel = async (sel: string): Promise<{ x: number; y: number }> => {
    const pt = await ev<{ x: number; y: number }>(`
      const el = document.querySelector(${JSON.stringify(sel)});
      if (!el) throw new Error('missing ' + ${JSON.stringify(sel)});
      const r = el.getBoundingClientRect();
      return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2) };
    `);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: pt.x, y: pt.y });
    return pt;
  };

  const pressKey = async (key: string, vk: number): Promise<void> => {
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key, code: key, windowsVirtualKeyCode: vk });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code: key, windowsVirtualKeyCode: vk });
  };

  before(async () => {
    assert.ok(CHROME && IMP_BIN, `CHROME=${CHROME} IMP_BIN=${IMP_BIN}`);
    const port = await allocPort();
    baseUrl = `http://127.0.0.1:${port}`;
    srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-auxv-s-'));
    for (const sub of ['data', 'home', 'xdg', 'state']) mkdirSync(join(srvTmp, sub), { recursive: true });

    // Ring 2 OOP plugin (starts ungranted; granted in test 4) + Ring 3b repo-local plugin.
    r2Dir = join(srvTmp, 'ext', 'aux-oop');
    mkdirSync(join(r2Dir, 'ui/dist'), { recursive: true });
    mkdirSync(join(r2Dir, 'assets'), { recursive: true });
    writeFileSync(join(r2Dir, 'plugin.toml'), [
      'name = "aux-oop"', 'version = "0.1.0"', 'rpc_version = 1', 'description = "OOP aux"', 'cmd = ["true"]',
      '[capabilities]', 'allow = ["widgets"]',
      '[ui]', 'entry = "ui/dist/index.js"',
      '[[ui.pages]]', 'id = "auxboard"', 'title = "Aux Board"', 'icon = "file-text"', 'nav_order = 70',
      'mode = "frame"', 'frame_entry = "ui/dist/board.js"',
      '[[ui.pages.aux_views]]', 'id = "peek"', 'title = "Board Peek"', 'contexts = ["hover", "glance", "inline"]',
      'paradigm = "imp.view@1"', 'spec_ref = "assets/peek.view.json"', 'max_rows = 4',
      '',
    ].join('\n'));
    writeFileSync(join(r2Dir, 'ui/dist/index.js'), 'window.__auxOopLeaked = true;\n');
    writeFileSync(join(r2Dir, 'ui/dist/board.js'), 'export const ok = true;\n');
    writeFileSync(join(r2Dir, 'assets/peek.view.json'), JSON.stringify({
      v: 1, id: 'aux-oop-peek', title: 'Board Peek', layout: 'stack', tainted: true,
      capabilities: ['ui.read', 'state.read:notes', 'state.read:*', 'state.write:notes'],
      atoms: [
        { kind: 'text', id: 'h', variant: 'heading', title: 'Board', template: 'External snapshot' },
        { kind: 'text', id: 'open', variant: 'body', title: 'Open notes', template: 'Open notes: 3' },
        { kind: 'text', id: 'pending', variant: 'body', title: 'Pending', template: 'Pending: —' },
      ],
    }));

    r3bDir = join(srvTmp, 'ws', '.impromptu', 'plugins', 'aux-r3b');
    mkdirSync(join(r3bDir, 'ui/dist'), { recursive: true });
    writeFileSync(join(r3bDir, 'plugin.toml'), [
      'name = "aux-r3b"', 'version = "0.1.0"', 'rpc_version = 1', 'description = "R3b"', 'cmd = ["true"]',
      '[capabilities]', 'allow = ["widgets"]',
      '[ui]', '[[ui.pages]]', 'id = "repoboard"', 'title = "Repo"', 'icon = "file-text"',
      'mode = "frame"', 'frame_entry = "ui/dist/repo.js"',
      '[[ui.pages.aux_views]]', 'id = "peek"', 'contexts = ["hover"]', 'spec_ref = "ui/peek.view.json"',
      '',
    ].join('\n'));
    writeFileSync(join(r3bDir, 'ui/dist/repo.js'), 'export {};\n');
    writeFileSync(join(r3bDir, 'ui/peek.view.json'), JSON.stringify({ v: 1, id: 'r3b', title: 'Repo', layout: 'stack', capabilities: ['ui.read'], atoms: [] }));

    uiDir = join(srvTmp, 'ui-dir');
    mkdirSync(uiDir, { recursive: true });
    stageUiDirAssets(uiDir, `plugin-assets/aux-oop/${r2Sha16}`, {
      'ui/dist/index.js': readFileSync(join(r2Dir, 'ui/dist/index.js'), 'utf8'),
      'ui/dist/board.js': readFileSync(join(r2Dir, 'ui/dist/board.js'), 'utf8'),
      'assets/peek.view.json': readFileSync(join(r2Dir, 'assets/peek.view.json'), 'utf8'),
    });
    stageUiDirAssets(uiDir, `plugin-assets/aux-r3b/${r3bSha16}`, {
      'ui/dist/repo.js': readFileSync(join(r3bDir, 'ui/dist/repo.js'), 'utf8'),
      'ui/peek.view.json': readFileSync(join(r3bDir, 'ui/peek.view.json'), 'utf8'),
    });

    cfgPath = join(srvTmp, 'xdg', 'config.toml');
    writeFileSync(cfgPath, baseCfg(), { mode: 0o600 });
    const env: NodeJS.ProcessEnv = { ...process.env };
    for (const k of Object.keys(env)) if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
    Object.assign(env, {
      HOME: join(srvTmp, 'home'), XDG_CONFIG_HOME: join(srvTmp, 'xdg'), XDG_STATE_HOME: join(srvTmp, 'state'),
      IMP_REPO_ROOT: REPO_ROOT, IMP_STORE_NO_DAEMON: '1',
    });
    let log = '';
    srv = spawn(IMP_BIN, ['serve', 'ui', '--config', cfgPath, '--state', join(srvTmp, 'data', 'store.db'), '--bind', '127.0.0.1', '--port', String(port), '--no-auth', '--no-hot-reload'], {
      cwd: REPO_ROOT, env, stdio: ['ignore', 'pipe', 'pipe'],
    });
    srv.stdout?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
    srv.stderr?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
    let ready = false;
    for (let i = 0; i < 150 && !ready; i++) {
      if (srv.exitCode !== null) throw new Error(`server exited ${srv.exitCode}: ${log}`);
      try { ready = (await fetch(`${baseUrl}/readyz`)).ok; } catch { /* retry */ }
      if (!ready) await sleep(100);
    }
    assert.equal(ready, true, `server not ready: ${log}`);

    upstreamUrl = baseUrl;
    baseMvp = await readMvpPlugins(upstreamUrl);
    proxy = await startPluginOverlayProxy({
      upstreamBase: upstreamUrl,
      plugins: [buildFirstPartyPluginSpec(REPO_ROOT, 'packages/views')],
    });
    baseUrl = proxy.url;

    await dsSeedReply(upstreamUrl, { body: 'Aux view smoke message', channel: 'main' });
    await dsSeedTask(upstreamUrl, { title: 'Active aux task', status: 'in_progress' });
    await dsSeedTask(upstreamUrl, { title: 'Blocked aux task', status: 'blocked', blocked_kind: 'external', blocked_reason: 'waiting' });
    await dsCommit(upstreamUrl, [
      { PutNode: { id: 'agent:lead', tags: ['actor', 'agent', 'role:lead'], body: { name: 'lead', spec: { role: 'lead', model: 'm1' }, meta: { status: 'working', heartbeat_ms: Date.now() } } } },
      { PutNode: { id: 'agent:alpha', tags: ['actor', 'agent', 'role:worker'], body: { name: 'alpha', spec: { role: 'worker', model: 'm1' }, meta: { status: 'idle', heartbeat_ms: Date.now() } } } },
    ]);
    await dsSeedProjectedPageViews(upstreamUrl, await readMvpPlugins(baseUrl));

    const cPort = await allocPort();
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-auxv-c-'));
    chr = spawn(CHROME, ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', '--disable-background-networking', '--disable-component-update', '--no-proxy-server', `--remote-debugging-port=${cPort}`, `--user-data-dir=${chrTmp}`, 'about:blank'], { stdio: 'ignore' });
    let wsUrl = '';
    for (let i = 0; i < 120 && !wsUrl; i++) {
      try {
        const list = (await (await fetch(`http://127.0.0.1:${cPort}/json/list`)).json()) as Array<{ type?: string; webSocketDebuggerUrl?: string }>;
        wsUrl = list.find((t) => t.type === 'page')?.webSocketDebuggerUrl ?? '';
      } catch { /* retry */ }
      if (!wsUrl) await sleep(50);
    }
    assert.ok(wsUrl, 'Chrome WS URL missing');
    cdp = await openCdp(wsUrl);
    await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable'), cdp.send('Network.enable')]);
    await cdp.send('Network.setBypassServiceWorker', { bypass: true });
    cdp.on('Network.requestWillBeSent', (p) => {
      const u = (p['request'] as { url?: string } | undefined)?.url;
      if (u) requestedUrls.push(u);
    });
    cdp.on('Runtime.exceptionThrown', (p) => errors.push(`pageerror: ${JSON.stringify(p['exceptionDetails'])}`));
    cdp.on('Runtime.consoleAPICalled', (p) => { if (p['type'] === 'error') errors.push(`console.error: ${JSON.stringify(p['args'])}`); });
    cdp.on('Network.responseReceived', (p) => {
      const r = p['response'] as { status?: number; url?: string } | undefined;
      if (r && (r.status ?? 0) >= 400) errors.push(`http ${r.status}: ${r.url}`);
    });
  });

  after(async () => {
    cdp?.close();
    await stopProcAndWait(chr);
    await proxy?.close();
    await stopProcAndWait(srv);
    for (const dir of [chrTmp, srvTmp]) await rmDirAsync(dir);
  });

  it('1. keeps cold boot free of aux_views.js & aux specs, then renders all 7 nav-hover aux views cleanly across 1680/1440/1024/768, expanded/collapsed & LTR/RTL', async () => {
    await setVp(1680, 1822, false);
    requestedUrls.length = 0;
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    await waitFor(READY_EXPR, 'cold boot ready');
    await ev('await window.__impWorkbench.state.ready;');
    await sleep(200);

    // Cold boot neutrality: 0 aux_views.js, 0 swarm_aux.js, 0 .view.json/.doc.json, 0 ungranted OOP plugins.
    const eagerAux = requestedUrls.filter((u) => u.includes('/aux_views.js') || u.includes('/swarm_aux.js') || u.endsWith('.view.json') || u.endsWith('.doc.json'));
    assert.deepEqual(eagerAux, [], `cold boot must not fetch aux host/specs: ${eagerAux.join(', ')}`);
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('#imp-wb-nav button[data-slot-id="auxboard"]'));`), false, 'ungranted Ring 2 omitted');
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('#imp-wb-nav button[data-slot-id="repoboard"]'));`), false, 'Ring 3b omitted');
    for (const omitted of ['tasks', 'agents', 'quota', 'views', 'flywheel', 'drafts']) {
      assert.equal(await ev<boolean>(`return Boolean(document.querySelector('#imp-wb-nav button[data-slot-id="${omitted}"]'));`), false, `${omitted} omitted from default nav`);
    }
    // Explicitly pin opt-in views to cover their nav-hover aux popovers across the full viewport/RTL matrix.
    await ev(`for (const id of ['tasks', 'agents', 'quota', 'views', 'flywheel']) window.__impWorkbench.nav.setPinned(id, true, { silent: true });`);
    await waitFor(`Boolean(document.querySelector('#imp-wb-nav button[data-slot-id="views"]')) && Boolean(document.querySelector('#imp-wb-nav button[data-slot-id="flywheel"]')) && Boolean(document.querySelector('#imp-wb-nav button[data-slot-id="agents"][data-nav-widget="swarm.agents_pet"]:not([data-nav-fallback])')) && Boolean(document.querySelector('#imp-wb-nav button[data-slot-id="quota"][data-nav-widget="models.quota_pill"]:not([data-nav-fallback])'))`, 'opt-in views pinned for hover aux matrix');

    const matrix: readonly (readonly [number, number, boolean, 'ltr' | 'rtl'])[] = [
      [1680, 1822, true, 'ltr'],
      [1440, 900, true, 'ltr'],
      [1440, 900, false, 'ltr'],
      [1440, 900, true, 'rtl'],
      [1024, 768, false, 'rtl'],
      [768, 1024, false, 'ltr'],
    ];

    for (const [w, h, expanded, dir] of matrix) {
      await setVp(w, h, false);
      await ev(`
        for (const p of document.querySelectorAll('#imp-wb-nav imp-popover[open]')) p.hide();
        document.documentElement.dir = ${JSON.stringify(dir)};
        await window.__impWorkbench.dispatcher.dispatch('workbench.nav.toggle_rail', { expanded: ${expanded} });
        window.__impWorkbench.shell.measure();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `);
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: Math.round(w / 2), y: Math.round(h / 2) });
      await sleep(60);

      for (const [vid] of SEVEN_VIEWS) {
        const tag = `${vid}@${w}x${h}:${expanded ? 'exp' : 'col'}:${dir}`;
        await hoverSel(`#imp-wb-nav button[data-slot-id="${vid}"]`);
        await waitFor(
          `(() => {
            const p = document.querySelector('#imp-wb-nav imp-popover[data-aux-for="${vid}"]');
            if (!p || !p.open || !p.matches(':popover-open')) return false;
            const h = p.querySelector('[data-aux-state]');
            return !h || h.dataset.auxState !== 'loading';
          })()`,
          `hover ${tag}`,
          8_000,
        );
        await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
        const audit = await ev<AuxAudit>(`return (${AUDIT_FN})(document.querySelector('#imp-wb-nav imp-popover[data-aux-for="${vid}"]'), true);`);
        assertAuxAudit(audit, tag, { isPop: true, wantAttr: 'hover', minRows: vid === 'quota' || vid === 'brief' ? 0 : 1 });
      }
    }

    assert.equal(requestedUrls.filter((u) => u.endsWith('/ui/dist/aux_views.js')).length, 1, 'aux_views.js lazy-loaded once');
    assert.equal(requestedUrls.filter((u) => u.endsWith('/ui/dist/swarm_aux.js')).length, 1, 'swarm_aux.js lazy-loaded once');

    // Keyboard open (LTR ArrowRight / RTL ArrowLeft), Escape dismiss + focus restore, pointer-leave, click nav, preserveDom.
    await setVp(1440, 900, false);
    await ev(`
      document.documentElement.dir = 'ltr';
      await window.__impWorkbench.dispatcher.dispatch('workbench.nav.toggle_rail', { expanded: true });
      for (const p of document.querySelectorAll('#imp-wb-nav imp-popover[open]')) p.hide();
      document.querySelector('#imp-wb-nav button[data-slot-id="chat"]').focus();
    `);
    await waitFor(`!document.querySelector('#imp-wb-nav imp-popover[open], #imp-wb-nav imp-popover:popover-open')`, 'prior aux popovers exited');
    const resBefore = await captureResidue(cdp);
    const waitCleanResidue = async (): Promise<string[]> => {
      // Match interaction_roundtrip.ts waitForCleanResidue (600 ms) so presence() exit finishes before asserting.
      const deadline = Date.now() + 600;
      let issues = diffResidue(resBefore, await captureResidue(cdp));
      while (issues.length > 0 && Date.now() < deadline) {
        await new Promise((r) => setTimeout(r, 30));
        issues = diffResidue(resBefore, await captureResidue(cdp));
      }
      return issues;
    };
    assert.equal(checkAriaExpanded(await ev<string | null>(`return document.querySelector('#imp-wb-nav button[data-slot-id="chat"]')?.getAttribute('aria-expanded') ?? null;`), 'false', true), null);
    await pressKey('ArrowRight', 39);
    await waitFor(`Boolean(document.querySelector('#imp-wb-nav imp-popover[data-aux-for="chat"][open] imp-row'))`, 'ArrowRight opens chat aux');
    assert.equal(checkAriaExpanded(await ev<string | null>(`return document.querySelector('#imp-wb-nav button[data-slot-id="chat"]')?.getAttribute('aria-expanded') ?? null;`), 'true', true), null);
    const preserved = await ev<{ sameRow: boolean; updatedText: boolean }>(`
      const pop = document.querySelector('#imp-wb-nav imp-popover[data-aux-for="chat"]');
      const rowBefore = pop.querySelector('imp-row[data-aux-key="main"]');
      document.dispatchEvent(new CustomEvent('imp-workbench-view-unread', { detail: { view: 'chat', count: 4, mentions: 1 } }));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const rowAfter = pop.querySelector('imp-row[data-aux-key="main"]');
      return { sameRow: Boolean(rowBefore && rowBefore === rowAfter), updatedText: (pop.textContent || '').includes('4 unread') };
    `);
    assert.deepEqual(preserved, { sameRow: true, updatedText: true }, 'preserveDom keeps keyed imp-row across live update');
    await pressKey('Escape', 27);
    await waitFor(`!document.querySelector('#imp-wb-nav imp-popover[data-aux-for="chat"][open]')`, 'Escape closes chat aux');
    assert.equal(await ev<string>(`return document.activeElement?.dataset?.slotId || '';`), 'chat', 'Escape restores focus');
    assert.equal(checkAriaExpanded(await ev<string | null>(`return document.querySelector('#imp-wb-nav button[data-slot-id="chat"]')?.getAttribute('aria-expanded') ?? null;`), 'false', true), null);
    assert.deepEqual(await waitCleanResidue(), [], 'zero stuck overlay residue after Escape');

    // RTL ArrowLeft opens settings aux, Escape closes.
    await ev(`document.documentElement.dir = 'rtl'; document.querySelector('#imp-wb-nav button[data-slot-id="settings"]').focus();`);
    await pressKey('ArrowLeft', 37);
    await waitFor(`Boolean(document.querySelector('#imp-wb-nav imp-popover[data-aux-for="settings"][open] imp-row'))`, 'RTL ArrowLeft opens settings aux');
    await pressKey('Escape', 27);
    await waitFor(`!document.querySelector('#imp-wb-nav imp-popover[data-aux-for="settings"][open]')`, 'RTL Escape closes');
    await ev(`document.documentElement.dir = 'ltr';`);

    // Pointer-leave closes; single click dismisses immediately and navigates.
    await hoverSel('#imp-wb-nav button[data-slot-id="tasks"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-nav imp-popover[data-aux-for="tasks"][open]'))`, 'tasks hover open');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 900, y: 800 });
    await waitFor(`!document.querySelector('#imp-wb-nav imp-popover[data-aux-for="tasks"][open]')`, 'pointer-leave closes');
    const pt = await hoverSel('#imp-wb-nav button[data-slot-id="tasks"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-nav imp-popover[data-aux-for="tasks"][open]'))`, 'tasks hover reopen');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
    await waitFor(`window.__impWorkbench.view.peek() === 'tasks' && !document.querySelector('#imp-wb-nav imp-popover[open]')`, 'click dismisses & navigates');
  });

  it('2. renders all 7 aux views in /?view=views glance preview (non-recursive) and inline mountAuxView with clean fallback', async () => {
    await setVp(1440, 900, false);
    for (const [vid, cid] of SEVEN_VIEWS) {
      await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'views', view_id: ${JSON.stringify(cid)}, section: null });`);
      await waitFor(
        `(() => {
          const el = document.querySelector('[data-part="page-aux-preview"] [data-imp-aux="glance"][data-aux-page="${vid}"]');
          return Boolean(el && el.dataset.auxState && el.dataset.auxState !== 'loading');
        })()`,
        `views glance ${cid}`,
        10_000,
      );
      await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
      const audit = await ev<AuxAudit>(`return (${AUDIT_FN})(document.querySelector('[data-part="page-aux-preview"] [data-imp-aux="glance"][data-aux-page="${vid}"]'), false);`);
      assertAuxAudit(audit, `glance:${cid}`, { isPop: false, wantAttr: 'glance', minRows: vid === 'quota' || vid === 'brief' ? 0 : 1 });
      const rec = await ev<number>(`return document.querySelectorAll('[data-part="host-preview"] [data-widget="views.catalog"], [data-part="host-preview"] iframe, [data-imp-aux-host] [data-imp-aux-host]').length;`);
      assert.equal(rec, 0, `glance:${cid}: zero recursive mounts`);
    }

    // Inline mountAuxView + recursive-mount refusal + omitted-aux fallback (drafts).
    const inlineRes = await ev<{ audit: AuxAudit; nestedBlocked: boolean; fallbackText: string; fallbackState: string }>(`
      const box = document.createElement('div');
      box.id = 'aux-inline-probe';
      document.body.append(box);
      const off1 = window.__impWorkbench.mountAuxView(box, 'settings', 'inline');
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const host = box.querySelector('[data-imp-aux="inline"]');
      const audit = (${AUDIT_FN})(host, false);
      const inner = document.createElement('div');
      host.append(inner);
      const offRec = window.__impWorkbench.mountAuxView(inner, 'views', 'inline');
      const nestedBlocked = inner.childNodes.length === 0;
      offRec();
      off1();
      const off2 = window.__impWorkbench.mountAuxView(box, 'drafts', 'inline');
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const fb = box.querySelector('[data-imp-aux="inline"]');
      const fallbackText = (fb?.textContent || '').trim();
      const fallbackState = fb?.dataset?.auxState || '';
      off2();
      box.remove();
      return { audit, nestedBlocked, fallbackText, fallbackState };
    `);
    assertAuxAudit(inlineRes.audit, 'inline:settings', { isPop: false, wantAttr: 'inline', minRows: 5 });
    assert.equal(inlineRes.nestedBlocked, true, 'recursive mountAuxView refused');
    assert.equal(inlineRes.fallbackState, 'empty');
    assert.match(inlineRes.fallbackText, /unavailable/i);
  });

  it('3. suppresses hover popovers on 443x862 coarse mobile touch while keeping direct nav and >= 44px glance/inline embeds', async () => {
    await setVp(443, 862, true);
    await ev(`
      await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'chat' });
      for (const p of document.querySelectorAll('imp-popover[open]')) p.hide();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    `);
    const touchOpen = await ev<number>(`
      const btn = document.querySelector('#imp-wb-nav button[data-slot-id="tasks"]');
      btn.dispatchEvent(new PointerEvent('pointerenter', { pointerType: 'touch', bubbles: false }));
      btn.dispatchEvent(new PointerEvent('pointerdown', { pointerType: 'touch', bubbles: true }));
      await new Promise((r) => setTimeout(r, 320));
      return document.querySelectorAll('#imp-wb-nav imp-popover[open]').length;
    `);
    assert.equal(touchOpen, 0, 'coarse touch must never open hover popover');
    const mobPt = await ev<{ x: number; y: number }>(`
      const r = document.querySelector('#imp-wb-nav button[data-slot-id="tasks"]').getBoundingClientRect();
      return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
    `);
    await dispatchPointerTap(cdp, mobPt, 'touch');
    await waitFor(`window.__impWorkbench.view.peek() === 'tasks'`, 'mobile tap navigates directly');
    assert.equal(await ev<number>(`return document.querySelectorAll('#imp-wb-nav imp-popover[open]').length;`), 0);

    await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'views', view_id: 'workbench.settings', section: null });`);
    await waitFor(`Boolean(document.querySelector('[data-part="page-aux-preview"] [data-imp-aux="glance"][data-aux-page="settings"][data-aux-state="ready"]'))`, 'mobile glance settings');
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
    const mobAudit = await ev<AuxAudit>(`return (${AUDIT_FN})(document.querySelector('[data-part="page-aux-preview"] [data-imp-aux="glance"][data-aux-page="settings"]'), false);`);
    assertAuxAudit(mobAudit, 'mobile:glance:settings', { isPop: false, wantAttr: 'glance', coarse: true, minRows: 5 });
  });

  it('4. enforces Ring 2/3 Capability::Widgets + taint read-only clamping and immediate disabled-plugin omission', async () => {
    await setVp(1440, 900, false);
    // Verify StaticUiHost rejects Ring 3b mode='frame' page (403) before granting Ring 2 aux-oop.
    writeUiDirMvpPlugins(uiDir, composeMvpPlugins(baseMvp, {
      extraEntries: [{
        name: 'aux-r3b', sha16: r3bSha16, trust: 'sandboxed', ring: 'ring3b', tainted: true,
        pages: [{ id: 'repoboard', mode: 'frame', frameUrl: `/plugin-assets/aux-r3b/${r3bSha16}/ui/dist/repo.js` }],
      }],
    }));
    assert.equal((await fetch(`${upstreamUrl}/api/mvp/plugins`)).status, 403, 'StaticUiHost rejects Ring 3b frame page');
    const auxOopEntry = {
      name: 'aux-oop',
      sha16: r2Sha16,
      trust: 'sandboxed',
      ring: 'ring2',
      capabilities: ['widgets'],
      assetUrls: [`/plugin-assets/aux-oop/${r2Sha16}/assets/peek.view.json`],
      blocks: [],
      pages: [{
        id: 'auxboard',
        title: 'Aux Board',
        description: 'OOP aux',
        icon: 'file-text',
        ariaLabel: 'Aux Board',
        nav: 'primary',
        navOrder: 70,
        defaultPriority: 500,
        mode: 'frame',
        layout: 'pane',
        frameUrl: `/plugin-assets/aux-oop/${r2Sha16}/ui/dist/board.js`,
        params: [],
        filterParams: [],
        keepInactiveFilters: false,
        omnibox: true,
        focus: true,
        search: { enabled: false },
        auxViews: [{
          id: 'peek',
          title: 'Board Peek',
          contexts: ['hover', 'glance', 'inline'],
          paradigm: 'imp.view@1',
          specRef: 'assets/peek.view.json',
          specUrl: `/plugin-assets/aux-oop/${r2Sha16}/assets/peek.view.json`,
          sizeSlot: 'sm',
          maxRows: 4,
          capabilities: ['ui.read', 'state.read:notes'],
          tainted: true,
        }],
      }],
    };
    writeUiDirMvpPlugins(uiDir, composeMvpPlugins(baseMvp, {
      extraEntries: [
        auxOopEntry,
        { name: 'aux-r3b', sha16: r3bSha16, trust: 'sandboxed', ring: 'ring3b', tainted: true, blocks: [], pages: [] },
      ],
    }));
    await ev(`await window.__impWorkbench.refreshPluginManifest(); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
    await waitFor(`Boolean(document.querySelector('#imp-wb-nav button[data-slot-id="auxboard"]'))`, 'granted Ring 2 auxboard nav');
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('#imp-wb-nav button[data-slot-id="repoboard"]'));`), false, 'Ring 3b stays omitted');

    await hoverSel('#imp-wb-nav button[data-slot-id="auxboard"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-nav imp-popover[data-aux-for="auxboard"][open] [data-aux-state="ready"]'))`, 'auxboard hover ready');
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
    const oopAudit = await ev<AuxAudit>(`return (${AUDIT_FN})(document.querySelector('#imp-wb-nav imp-popover[data-aux-for="auxboard"]'), true);`);
    assertAuxAudit(oopAudit, 'ring2:auxboard', { isPop: true, wantAttr: 'hover', minRows: 2 });
    const oopMeta = await ev<{ readOnly: string; tainted: string; leaked: boolean; interactiveRows: number }>(`
      const h = document.querySelector('#imp-wb-nav imp-popover[data-aux-for="auxboard"] [data-imp-aux-host]');
      return {
        readOnly: h?.dataset?.auxReadOnly || '',
        tainted: h?.dataset?.auxTainted || '',
        leaked: Boolean(window.__auxOopLeaked),
        interactiveRows: [...h.querySelectorAll('imp-row')].filter((r) => r.interactive).length,
      };
    `);
    assert.deepEqual(oopMeta, { readOnly: 'true', tainted: 'true', leaked: false, interactiveRows: 0 });
    assert.match(oopAudit.text, /Read-only/);
    assert.equal(requestedUrls.some((u) => u.includes('/aux-oop/') && u.endsWith('.js')), false, '0 Ring 2 main-frame JS fetched');

    // Disable flywheel & aux-oop -> immediately dropped from nav, manifest, and mountAuxView.
    writeUiDirMvpPlugins(uiDir, composeMvpPlugins(baseMvp, {
      extraEntries: [auxOopEntry],
      disabled: new Set([...baseMvp.disabled, 'flywheel', 'aux-oop']),
    }));
    await waitFor(`window.__impWorkbench.state.sync.peek().phase !== 'offline'`, 'sync online before manifest refresh');
    await ev(`await window.__impWorkbench.refreshPluginManifest(); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
    await waitFor(`!document.querySelector('#imp-wb-nav button[data-slot-id="flywheel"]') && !document.querySelector('#imp-wb-nav button[data-slot-id="auxboard"]')`, 'disabled plugins dropped');
    const disCheck = await ev<{ openPops: number; fbText: string }>(`
      const box = document.createElement('div');
      document.body.append(box);
      const off = window.__impWorkbench.mountAuxView(box, 'flywheel', 'inline');
      await new Promise((r) => requestAnimationFrame(r));
      const fbText = (box.textContent || '').trim();
      off();
      box.remove();
      return { openPops: document.querySelectorAll('#imp-wb-nav imp-popover[data-aux-for="auxboard"][open], #imp-wb-nav imp-popover[data-aux-for="flywheel"][open]').length, fbText };
    `);
    assert.equal(disCheck.openPops, 0);
    assert.match(disCheck.fbText, /unavailable/i);
    assert.deepEqual(errors, [], `unexpected runtime/console/HTTP errors: ${errors.join(' | ')}`);
  });
});
