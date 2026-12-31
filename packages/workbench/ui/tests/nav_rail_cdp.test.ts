// Real-server CDP regression suite for the full-height expanded-by-default collapsible
// navigation rail & top hamburger toggle (task-335, task-372): zero-CLS boot & reload
// persistence, tooltip suppression (active on icon-only toggle), dynamic long-label slots +
// badges, keyboard roving/Tab/F6/command, responsive breakpoints
// (375/443/600/768/1024/1280/1440/1680), split-pane headroom, 4 themes + contrast:more +
// forced-colors, prefers-reduced-motion, safe-area insets, and LTR/RTL.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import {
  dsCommit,
  dsEnsureTables,
  dsPutUserPrefs,
  dsSeedReply,
  dsSeedTask,
  QUOTA_PROFILES_TABLE_SPEC,
} from '../../../../clients/web/tests/direct_store_seed.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const CHROME = findChromeBin();
const IMP_BIN = [process.env['IMP_BIN'], resolve(REPO_ROOT, 'target/debug/imp'), resolve(REPO_ROOT, 'target/release/imp')]
  .find((p): p is string => Boolean(p && existsSync(p))) ?? null;
const REQUIRE = process.env['IMP_REQUIRE_CDP'] === '1';
const SKIP = !CHROME && !REQUIRE ? 'Chrome unavailable' : !IMP_BIN && !REQUIRE ? 'IMP_BIN unavailable' : false;
const SHOTS_DIR = process.env['IMP_RAIL_SHOTS_DIR']?.trim() || '';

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

const BOOT_PROBE_JS = `(() => {
  window.__railCls = 0;
  window.__railWidths = [];
  window.__railStates = [];
  try {
    new PerformanceObserver((list) => {
      for (const e of list.getEntries()) {
        if (!e.hadRecentInput) window.__railCls += e.value;
      }
    }).observe({ type: 'layout-shift', buffered: true });
  } catch {}
  const t0 = performance.now();
  const tick = () => {
    const rail = document.getElementById('pane-rail');
    if (rail && !rail.hidden) {
      const w = Math.round(rail.getBoundingClientRect().width);
      const st = rail.dataset.expanded || '';
      if (window.__railWidths[window.__railWidths.length - 1] !== w) window.__railWidths.push(w);
      if (window.__railStates[window.__railStates.length - 1] !== st) window.__railStates.push(st);
    }
    if (performance.now() - t0 < 2500) requestAnimationFrame(tick);
  };
  requestAnimationFrame(tick);
})();`;

const READY_EXPR = `Boolean(
  window.__impWorkbench
  && document.getElementById('shell')
  && !document.getElementById('shell').dataset.pluginsPending
  && document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="agents"][data-nav-widget="swarm.agents_pet"]:not([data-nav-fallback])')
  && document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="quota"][data-nav-widget="models.quota_pill"]:not([data-nav-fallback])')
  && document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="tasks"]')
)`;

describe('desktop expanded collapsible navigation rail CDP (task-335)', { skip: SKIP }, () => {
  let baseUrl = '';
  let srvTmp = '';
  let chrTmp = '';
  let srv: ChildProcess | null = null;
  let chr: ChildProcess | null = null;
  let cdp!: Cdp;
  let msgId = '';
  let taskId = '';
  const errors: string[] = [];

  const ev = async <T>(body: string): Promise<T> => {
    const out = await cdp.send('Runtime.evaluate', { expression: `(async()=>{${body}})()`, awaitPromise: true, returnByValue: true });
    const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'eval error');
    return (out['result'] as { value?: T } | undefined)?.value as T;
  };

  const waitFor = async (expr: string, label: string, ms = 10_000): Promise<void> => {
    const ok = await ev<boolean>(`
      const end = Date.now() + ${ms};
      while (Date.now() < end) { if (${expr}) return true; await new Promise((r) => setTimeout(r, 30)); }
      return false;
    `);
    assert.equal(ok, true, `timed out waiting for: ${label}`);
  };

  const setVp = async (width: number, height: number, mobile: boolean): Promise<void> => {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile, ...(mobile ? { maxTouchPoints: 5 } : {}) });
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
  };

  const pressKey = async (key: string, code: string, vk: number, text?: string, modifiers = 0): Promise<void> => {
    await cdp.send('Input.dispatchKeyEvent', {
      type: 'keyDown', key, code, windowsVirtualKeyCode: vk,
      ...(modifiers ? { modifiers } : {}),
      ...(text !== undefined ? { text } : {}),
    });
    await cdp.send('Input.dispatchKeyEvent', {
      type: 'keyUp', key, code, windowsVirtualKeyCode: vk,
      ...(modifiers ? { modifiers } : {}),
    });
  };

  const hoverSelector = async (sel: string): Promise<{ x: number; y: number }> => {
    const pt = await ev<{ x: number; y: number }>(`
      const el = document.querySelector(${JSON.stringify(sel)});
      if (!el) throw new Error('missing ' + ${JSON.stringify(sel)});
      const r = el.getBoundingClientRect();
      return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2) };
    `);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: pt.x, y: pt.y });
    return pt;
  };

  const clickSelector = async (sel: string): Promise<void> => {
    const pt = await hoverSelector(sel);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
  };

  const shot = async (name: string): Promise<void> => {
    if (!SHOTS_DIR) return;
    mkdirSync(SHOTS_DIR, { recursive: true });
    const res = await cdp.send('Page.captureScreenshot', { format: 'png' });
    writeFileSync(join(SHOTS_DIR, name), Buffer.from(String(res['data'] ?? ''), 'base64'));
  };

  const waitNavReady = async (): Promise<void> => {
    await waitFor(READY_EXPR, 'workbench + plugin nav slots ready');
    await ev('await window.__impWorkbench.state.ready; await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
  };

  before(async () => {
    assert.ok(CHROME && IMP_BIN);
    const port = await allocPort();
    baseUrl = `http://127.0.0.1:${port}`;
    srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-nr-s-'));
    for (const sub of ['data', 'home', 'xdg', 'state']) mkdirSync(join(srvTmp, sub), { recursive: true });
    const cfg = join(srvTmp, 'xdg', 'config.toml');
    writeFileSync(cfg, '[ui]\ndeveloper_mode = true\nuser_name = "tester"\ntheme = "terminal-one-dark"\ncolor_scheme = "dark"\n\n[plugins.flywheel]\nenabled = true\n', { mode: 0o600 });
    const env: NodeJS.ProcessEnv = { ...process.env };
    for (const k of Object.keys(env)) if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
    Object.assign(env, {
      HOME: join(srvTmp, 'home'), XDG_CONFIG_HOME: join(srvTmp, 'xdg'), XDG_STATE_HOME: join(srvTmp, 'state'),
      IMP_REPO_ROOT: REPO_ROOT, IMP_UI_ASSETS_ROOT: REPO_ROOT, IMP_STORE_NO_DAEMON: '1',
    });
    let log = '';
    srv = spawn(IMP_BIN, ['serve', 'ui', '--config', cfg, '--state', join(srvTmp, 'data', 'store.db'), '--bind', '127.0.0.1', '--port', String(port), '--no-auth', '--no-hot-reload'], {
      cwd: REPO_ROOT, env, stdio: ['ignore', 'pipe', 'pipe'],
    });
    srv.stdout?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
    srv.stderr?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
    let ready = false;
    for (let i = 0; i < 120 && !ready; i++) {
      if (srv.exitCode !== null) throw new Error(`server exited ${srv.exitCode}: ${log}`);
      try { ready = (await fetch(`${baseUrl}/readyz`)).ok; } catch { /* retry */ }
      if (!ready) await sleep(100);
    }
    assert.equal(ready, true, `server did not become ready: ${log}`);
    await dsPutUserPrefs(baseUrl, { nav_rail: { order: ['chat', 'brief', 'tasks', 'agents', 'quota', 'settings'] } });

    msgId = (await dsSeedReply(baseUrl, { body: 'Navigation rail check root message', channel: 'main' })).id;
    await dsSeedReply(baseUrl, { body: 'Thread reply for split-pane headroom check', channel: 'main', thread_id: msgId });
    taskId = (await dsSeedTask(baseUrl, { title: 'Active rail verification task', status: 'in_progress' })).id;
    await dsSeedTask(baseUrl, { title: 'Blocked rail verification task', status: 'blocked', blocked_kind: 'external', blocked_reason: 'awaiting CI' });
    await dsCommit(baseUrl, [
      { PutNode: { id: 'agent:lead', tags: ['actor', 'agent', 'role:lead'], body: { name: 'lead', spec: { role: 'lead', model: 'model-a' }, meta: { status: 'working', heartbeat_ms: Date.now() } } } },
      { PutNode: { id: 'agent:alpha', tags: ['actor', 'agent', 'role:worker'], body: { name: 'alpha', spec: { role: 'worker', model: 'model-a' }, meta: { status: 'idle', heartbeat_ms: Date.now() } } } },
    ]);

    const cPort = await allocPort();
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-nr-c-'));
    chr = spawn(CHROME, ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', `--remote-debugging-port=${cPort}`, `--user-data-dir=${chrTmp}`, 'about:blank'], { stdio: 'ignore' });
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
    await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable'), cdp.send('Network.enable')]);
    await cdp.send('Page.addScriptToEvaluateOnNewDocument', { source: BOOT_PROBE_JS });
    cdp.on('Runtime.exceptionThrown', (p) => errors.push(`pageerror: ${JSON.stringify(p['exceptionDetails'])}`));
    cdp.on('Runtime.consoleAPICalled', (p) => { if (p['type'] === 'error') errors.push(`console.error: ${JSON.stringify(p['args'])}`); });
    cdp.on('Network.responseReceived', (p) => {
      const r = p['response'] as { status?: number; url?: string } | undefined;
      if (r && (r.status ?? 0) >= 400) errors.push(`http ${r.status}: ${r.url}`);
    });
  });

  after(async () => {
    cdp?.close();
    for (const proc of [chr, srv]) {
      if (proc && proc.exitCode === null) {
        proc.kill('SIGTERM');
        await Promise.race([new Promise((r) => proc.once('exit', r)), sleep(1500)]);
        if (proc.exitCode === null) proc.kill('SIGKILL');
      }
    }
    for (const dir of [chrTmp, srvTmp]) if (dir) rmSync(dir, { recursive: true, force: true });
  });

  it('1. defaults expanded on desktop with CLS <= 0.01, aligned labels/badges, long-label ellipsis & suppressed tooltips', async () => {
    await setVp(1440, 900, false);
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    await waitNavReady();
    await waitFor(`Boolean(document.querySelector('#pane-chat article[data-message-id]'))`, 'feed message rendered');
    await sleep(150);

    const boot = await ev<{
      cls: number;
      widths: number[];
      states: string[];
      railW: number;
      railTop: number;
      railBottom: number;
      railRight: number;
      topbarLeft: number;
      topbarRight: number;
      crumbCy: number;
      navTop: number;
      firstNavTop: number;
      back: { inTopbar: boolean; right: number; crumbLeft: number; iconCy: number; disabled: boolean; slotId: string | null };
      hasFooter: boolean;
      headerBorderBottomW: number;
      railExpanded: string;
      borderEndW: number;
      borderEndStyle: string;
      reserveStart: string;
      ovX: number;
      builtins: string[];
      items: Array<{ id: string; label: string; labelVis: boolean; labelL: number; iconCx: number; current: string | null; btnW: number; btnH: number }>;
      toggle: {
        w: number; h: number; expanded: string | null; aria: string | null; controls: string | null;
        slotId: string | null; hasLabel: boolean; iconName: string; iconPaths: number;
        iconMissing: boolean; flipRtl: boolean; iconCx: number; iconCy: number;
        top: number; bottom: number; inHeader: boolean;
      };
    }>(`
      const rail = document.getElementById('pane-rail');
      const rr = rail.getBoundingClientRect();
      const rcs = getComputedStyle(rail);
      const tbEl = document.getElementById('pane-topbar');
      const tb = tbEl.getBoundingClientRect();
      const crumbNav = tbEl.querySelector('nav[aria-label="Breadcrumb"]').getBoundingClientRect();
      const crumb = tbEl.querySelector('.imp-wb-breadcrumb-list').getBoundingClientRect();
      const nav = document.querySelector('[data-widget="workbench.nav"]');
      const backEl = document.getElementById('imp-wb-btn-back');
      const back = backEl.getBoundingClientRect();
      const backIc = backEl.querySelector('imp-icon').getBoundingClientRect();
      const hdr = rail.querySelector('.imp-wb-rail-header');
      const btns = [...nav.querySelectorAll('button[data-slot-id]')];
      const iconCenter = (b) => {
        const ic = b.querySelector('.imp-wb-icon-wrap, .swarm-agents-pet-wrap, [data-part="dial-stage"], imp-icon');
        const r = ic.getBoundingClientRect();
        return r.left + r.width / 2;
      };
      const items = btns.map((b) => {
        const lb = b.querySelector('[data-part="nav-label"]');
        const lr = lb.getBoundingClientRect();
        const br = b.getBoundingClientRect();
        return {
          id: b.dataset.slotId || '',
          label: (lb.textContent || '').trim(),
          labelVis: getComputedStyle(lb).display !== 'none' && lr.width > 0 && lr.height > 0,
          labelL: lr.left,
          iconCx: iconCenter(b),
          current: b.getAttribute('aria-current'),
          btnW: br.width,
          btnH: br.height,
        };
      });
      const tg = document.getElementById('imp-wb-rail-toggle');
      const tgr = tg.getBoundingClientRect();
      const tic = tg.querySelector('imp-icon');
      const ticr = tic.getBoundingClientRect();
      return {
        cls: Number(window.__railCls || 0),
        widths: [...(window.__railWidths || [])],
        states: [...(window.__railStates || [])],
        railW: Math.round(rr.width),
        railTop: rr.top,
        railBottom: rr.bottom,
        railRight: rr.right,
        topbarLeft: tb.left,
        topbarRight: tb.right,
        crumbCy: crumb.top + crumb.height / 2,
        navTop: nav.getBoundingClientRect().top,
        firstNavTop: btns[0].getBoundingClientRect().top,
        back: {
          inTopbar: tbEl.contains(backEl) && !rail.contains(backEl),
          right: back.right,
          crumbLeft: crumbNav.left,
          iconCy: backIc.top + backIc.height / 2,
          disabled: backEl.disabled,
          slotId: backEl.getAttribute('data-slot-id'),
        },
        hasFooter: Boolean(rail.querySelector('.imp-wb-rail-footer, [data-part="rail-footer"]')),
        headerBorderBottomW: hdr ? (parseFloat(getComputedStyle(hdr).borderBlockEndWidth) || 0) : -1,
        railExpanded: rail.dataset.expanded || '',
        borderEndW: parseFloat(rcs.borderInlineEndWidth) || 0,
        borderEndStyle: rcs.borderInlineEndStyle,
        reserveStart: getComputedStyle(document.getElementById('shell')).getPropertyValue('--imp-reserve-start').trim(),
        ovX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        builtins: [...window.__impWorkbench.activeBindings('builtin')].sort(),
        items,
        toggle: {
          w: tgr.width, h: tgr.height,
          expanded: tg.getAttribute('aria-expanded'),
          aria: tg.getAttribute('aria-label'),
          controls: tg.getAttribute('aria-controls'),
          slotId: tg.getAttribute('data-slot-id'),
          hasLabel: Boolean(tg.querySelector('[data-part="nav-label"]')) || (tg.innerText || '').trim().length > 0,
          iconName: tic.getAttribute('name') || '',
          iconPaths: tic.querySelectorAll('svg path').length,
          iconMissing: tic.hasAttribute('data-missing'),
          flipRtl: tic.hasAttribute('data-flip-rtl'),
          iconCx: ticr.left + ticr.width / 2,
          iconCy: ticr.top + ticr.height / 2,
          top: tgr.top,
          bottom: tgr.bottom,
          inHeader: Boolean(hdr && hdr.contains(tg) && hdr.nextElementSibling === nav),
        },
      };
    `);

    assert.ok(boot.cls <= 0.01, `fresh desktop boot CLS ${boot.cls} > 0.01`);
    assert.deepEqual(boot.states, ['true'], `expected expanded from first frame, got ${JSON.stringify(boot.states)}`);
    assert.deepEqual(boot.widths, [192], `expected constant 192px rail from first frame, got ${JSON.stringify(boot.widths)}`);
    assert.equal(boot.railW, 192);
    assert.equal(boot.railExpanded, 'true');
    assert.equal(boot.borderEndStyle, 'solid');
    assert.ok(boot.borderEndW >= 1 && boot.borderEndW <= 2, `borderEndW=${boot.borderEndW}`);
    assert.equal(boot.reserveStart, '192px');
    assert.equal(boot.ovX, 0);
    const mvpPlugins = (await (await fetch(`${baseUrl}/api/mvp/plugins`)).json()) as {
      enabled?: Array<{ name?: string; shortcuts?: Array<{ chord?: string; when?: string; presets?: string[]; platform?: string }> }>;
    };
    const hasViews = Boolean(mvpPlugins.enabled?.some((p) => p.name === 'views'));
    const activeMinimal = (mvpPlugins.enabled ?? []).flatMap((p) =>
      (p.shortcuts ?? []).filter((s) => s.chord && (!s.presets || s.presets.includes('minimal')) && (!s.platform || s.platform === 'all' || s.platform === 'other')),
    );
    assert.deepEqual(
      [...new Set(activeMinimal.filter((s) => !s.when?.includes('view.id ==')).map((s) => s.chord!))].sort(),
      [
        ...(hasViews ? ['Mod+1', 'Mod+2', 'Mod+3', 'Mod+4', 'Mod+5', 'Mod+6', 'Mod+7', 'Mod+8', 'Mod+9'] : []),
        'Mod+Comma', 'Mod+Shift+f', 'Mod+Shift+p', 'Mod+p',
      ],
      'default global built-in keymap preserved',
    );
    assert.deepEqual(
      boot.builtins,
      [...new Set(activeMinimal.map((s) => s.chord!))].sort(),
      'default built-in keymap matches declared plugin [[ui.shortcuts]]',
    );
    assert.equal(boot.items[0]!.id, 'chat');
    assert.equal(boot.items[1]!.id, 'brief');
    assert.equal(boot.items[2]!.id, 'tasks');
    assert.equal(boot.items.some((it) => it.id === 'drafts' || it.id === 'views'), false, 'drafts and views omitted from default nav');
    assert.equal(boot.items.some((it) => it.id === 'back'), false, 'Back must not appear in #pane-rail');
    assert.equal(boot.items[boot.items.length - 1]!.id, 'settings');

    const wantLabels: Record<string, string> = {
      chat: 'Chat',
      brief: 'Brief',
      drafts: 'Drafts',
      tasks: 'Tasks',
      flywheel: 'Flywheel',
      agents: 'Agents',
      views: 'Views',
      quota: 'Quota',
      settings: 'Settings',
    };
    const refIconCx = boot.items[0]!.iconCx;
    const refLabelL = boot.items[0]!.labelL;
    for (const it of boot.items) {
      assert.equal(it.labelVis, true, `${it.id} label must be visible`);
      if (it.id in wantLabels) assert.equal(it.label, wantLabels[it.id], `${it.id} label text`);
      assert.ok(Math.abs(it.iconCx - refIconCx) <= 0.5, `${it.id} iconCx ${it.iconCx} vs ${refIconCx}`);
      assert.ok(Math.abs(it.labelL - refLabelL) <= 0.5, `${it.id} labelL ${it.labelL} vs ${refLabelL}`);
      assert.equal(it.current, it.id === 'chat' ? 'page' : null, `${it.id} aria-current`);
    }
    assert.equal(boot.railTop, 0, 'rail starts at y=0');
    assert.equal(boot.railBottom, 900, 'rail extends to innerHeight');
    assert.equal(boot.topbarLeft, boot.railRight, 'topbar starts flush at rail.right');
    assert.equal(boot.topbarRight, 1440, 'topbar ends at innerWidth');
    assert.equal(boot.hasFooter, false, 'legacy rail footer removed');
    assert.equal(boot.headerBorderBottomW, 0, 'no topbar bottom border bleeding across rail header');
    assert.equal(boot.toggle.slotId, null, 'toggle must not carry data-slot-id');
    assert.equal(boot.toggle.expanded, 'true');
    assert.equal(boot.toggle.aria, 'Collapse navigation');
    assert.equal(boot.toggle.controls, 'imp-wb-nav');
    assert.equal(boot.toggle.hasLabel, false, 'hamburger toggle is icon-only');
    assert.equal(boot.toggle.iconName, 'menu');
    assert.equal(boot.toggle.iconPaths, 3);
    assert.equal(boot.toggle.iconMissing, false);
    assert.equal(boot.toggle.flipRtl, false);
    assert.equal(boot.toggle.inHeader, true, 'toggle sits in .imp-wb-rail-header directly before #imp-wb-nav');
    assert.ok(boot.toggle.w >= 32 && boot.toggle.w <= 48 && boot.toggle.h >= 32, `compact toggle hit target ${boot.toggle.w}x${boot.toggle.h}`);
    assert.ok(Math.abs(boot.toggle.iconCx - refIconCx) <= 0.5, `toggle iconCx ${boot.toggle.iconCx} vs ${refIconCx}`);
    assert.ok(Math.abs(boot.toggle.iconCy - boot.crumbCy) <= 0.5, `toggle iconCy ${boot.toggle.iconCy} vs crumbCy ${boot.crumbCy}`);
    assert.ok(boot.toggle.top >= 0 && boot.toggle.bottom <= boot.navTop && boot.toggle.bottom < boot.firstNavTop, `toggle (${boot.toggle.top}..${boot.toggle.bottom}) must sit above nav (${boot.navTop}) and first view (${boot.firstNavTop})`);
    assert.equal(boot.back.inTopbar, true, 'Back must live in #pane-topbar, not #pane-rail');
    assert.equal(boot.back.slotId, null, 'Back must not carry data-slot-id');
    assert.equal(boot.back.disabled, true, 'Back starts disabled at root');
    assert.ok(boot.back.right <= boot.back.crumbLeft, `Back (${boot.back.right}) must sit strictly inline-start of breadcrumb (${boot.back.crumbLeft})`);
    assert.ok(Math.abs(boot.back.iconCy - boot.crumbCy) <= 0.5, `Back iconCy ${boot.back.iconCy} vs crumbCy ${boot.crumbCy}`);
    assert.ok(Math.abs(boot.back.iconCy - boot.toggle.iconCy) <= 0.5, `Back iconCy ${boot.back.iconCy} vs toggle iconCy ${boot.toggle.iconCy}`);

    // 1680x1822 fresh expanded check.
    await setVp(1680, 1822, false);
    const tall = await ev<{ w: number; exp: string; ovX: number }>(`
      const r = document.getElementById('pane-rail');
      return { w: Math.round(r.getBoundingClientRect().width), exp: r.dataset.expanded || '', ovX: document.documentElement.scrollWidth - document.documentElement.clientWidth };
    `);
    assert.deepEqual(tall, { w: 192, exp: 'true', ovX: 0 });
    await setVp(1440, 900, false);

    // Seed Chat combined attention badge + dynamic long-label plugin slot with dual 99+ badges + verify zero overlap/clipping.
    await waitFor(`document.querySelector('button[data-slot-id="agents"] [data-part="count"]')?.textContent === '2'`, 'agents pet badge 2');
    const badgeAudit = await ev<{
      chatBadge: string;
      chatBadgeKind: string;
      chatBadgeTone: string;
      chatBadgeVariant: string;
      chatSecHidden: boolean;
      chatDual: string;
      chatAria: string;
      dTop: number;
      dRight: number;
      longEllipsized: boolean;
      longSingleLine: boolean;
      longTextOverflow: string;
      longWhiteSpace: string;
      lastSlot: string;
      dualGapPx: number;
      overlaps: string[];
      clipped: string[];
      railW: number;
    }>(`
      const { signal } = await import('@imp/core/reactive.js');
      const views = document.getElementById('views');
      views.dispatchEvent(new CustomEvent('imp-workbench-view-unread', { bubbles: true, detail: { view: 'chat', count: 2, mentions: 0 } }));
      window.__disposeLongSlot = window.__impWorkbench.registerPlugin({
        plugin: 'demo-long',
        chrome: [{
          id: 'demo.telemetry_observatory',
          plugin: 'demo-long',
          region: 'bottom-nav',
          order: 55,
          icon: 'target',
          label: 'Distributed Telemetry & Incident Observatory',
          ariaLabel: 'Distributed Telemetry & Incident Observatory',
          action: { kind: 'command', commandId: 'workbench.refresh' },
          indicator: signal({
            tone: 'accent',
            count: 140,
            cap: 99,
            secondary: { tone: 'danger', count: 120, cap: 99 },
            tooltip: 'Observatory · 140 active, 120 blocked',
            ariaLabel: 'Observatory · 140 active, 120 blocked',
          }),
        }],
      });
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const cb = document.getElementById('imp-wb-nav-chat');
      const pb = document.querySelector('button[data-slot-id="agents"]');
      const cbr = cb.getBoundingClientRect(), pbr = pb.getBoundingClientRect();
      const cr = cb.querySelector('[data-part="count"]').getBoundingClientRect();
      const pr = pb.querySelector('[data-part="count"]').getBoundingClientRect();
      const dTop = Math.abs((cr.top - cbr.top) - (pr.top - pbr.top));
      const dRight = Math.abs((cbr.right - cr.right) - (pbr.right - pr.right));

      // Upgrade Chat to combined mention + waiting badge (3 + 4 = 7) for overlap/clipping check + screenshot.
      views.dispatchEvent(new CustomEvent('imp-workbench-view-unread', { bubbles: true, detail: { view: 'chat', count: 12, mentions: 3, waiting: 4 } }));
      await new Promise((r) => requestAnimationFrame(r));
      const cbNow = document.getElementById('imp-wb-nav-chat');

      const nav = document.querySelector('[data-widget="workbench.nav"]');
      const nr = nav.getBoundingClientRect();
      const overlaps = [];
      const clipped = [];
      for (const b of nav.querySelectorAll('button[data-slot-id]')) {
        const lb = b.querySelector('[data-part="nav-label"]');
        const lr = lb.getBoundingClientRect();
        if (lr.right > b.getBoundingClientRect().right + 0.5) clipped.push(b.dataset.slotId + ':label');
        for (const bd of b.querySelectorAll('imp-badge:not([hidden]), .imp-wb-slot-pip:not([hidden])')) {
          const br = bd.getBoundingClientRect();
          if (br.width === 0 || br.height === 0) continue;
          if (br.right > lr.left - 2) overlaps.push(b.dataset.slotId + ':' + (bd.dataset.part || 'pip') + ' gap=' + (lr.left - br.right).toFixed(1));
          if (br.left < nr.left - 0.5 || br.right > nr.right + 0.5) clipped.push(b.dataset.slotId + ':' + (bd.dataset.part || 'pip'));
        }
      }
      const lbBtn = nav.querySelector('button[data-slot-id="demo.telemetry_observatory"]');
      const lbEl = lbBtn.querySelector('[data-part="nav-label"]');
      const lcs = getComputedStyle(lbEl);
      const pri = lbBtn.querySelector('[data-part="count"]').getBoundingClientRect();
      const sec = lbBtn.querySelector('[data-part="secondary-count"]').getBoundingClientRect();
      const slots = [...nav.querySelectorAll('button[data-slot-id]')].map((b) => b.dataset.slotId);
      const chatPriEl = cbNow.querySelector('[data-part="count"]');
      const chatSecEl = cbNow.querySelector('[data-part="secondary-count"]');
      return {
        chatBadge: chatPriEl.textContent || '',
        chatBadgeKind: chatPriEl.dataset.kind || '',
        chatBadgeTone: chatPriEl.dataset.tone || '',
        chatBadgeVariant: chatPriEl.dataset.variant || '',
        chatSecHidden: Boolean(chatSecEl?.hidden),
        chatDual: cbNow.querySelector('.imp-wb-icon-wrap')?.dataset.dualBadge || '',
        chatAria: cbNow.getAttribute('aria-label') || '',
        dTop,
        dRight,
        longEllipsized: lbEl.scrollWidth > lbEl.clientWidth + 4,
        longSingleLine: lbEl.getBoundingClientRect().height <= 24,
        longTextOverflow: lcs.textOverflow,
        longWhiteSpace: lcs.whiteSpace,
        lastSlot: slots[slots.length - 1] || '',
        dualGapPx: sec.top - pri.bottom,
        overlaps,
        clipped,
        railW: Math.round(document.getElementById('pane-rail').getBoundingClientRect().width),
      };
    `);
    assert.equal(badgeAudit.chatBadge, '7');
    assert.equal(badgeAudit.chatBadgeKind, 'attention');
    assert.equal(badgeAudit.chatBadgeTone, 'warn');
    assert.equal(badgeAudit.chatBadgeVariant, 'solid');
    assert.equal(badgeAudit.chatSecHidden, true);
    assert.equal(badgeAudit.chatDual, '');
    assert.match(badgeAudit.chatAria, /3 unread mentions, 4 waiting on you, 9 other unread messages/);
    assert.ok(badgeAudit.dTop <= 0.5 && badgeAudit.dRight <= 0.5, `Chat vs Agents badge alignment dTop=${badgeAudit.dTop} dRight=${badgeAudit.dRight}`);
    assert.equal(badgeAudit.longEllipsized, true, 'long plugin page label must ellipsize');
    assert.equal(badgeAudit.longSingleLine, true, 'long plugin page label must stay single-line');
    assert.equal(badgeAudit.longTextOverflow, 'ellipsis');
    assert.equal(badgeAudit.longWhiteSpace, 'nowrap');
    assert.equal(badgeAudit.lastSlot, 'settings', 'settings stays pinned last after dynamic slot insertion');
    assert.ok(badgeAudit.dualGapPx >= 1, `dual badge gap ${badgeAudit.dualGapPx}`);
    assert.deepEqual(badgeAudit.overlaps, [], `badge/label overlaps: ${badgeAudit.overlaps.join(', ')}`);
    assert.deepEqual(badgeAudit.clipped, [], `clipped nav elements: ${badgeAudit.clipped.join(', ')}`);
    assert.equal(badgeAudit.railW, 192, 'long label must not widen fixed 192px rail');
    await shot('expanded_badges_1440x900_dark.png');

    // Combined M + W attention badge matrix across 1440/1024/443/375 (expanded rail, collapsed rail & mobile bottom bar),
    // LTR & RTL, 100%/125% text scale, sum-before-cap 99+, active vs off-chat, 0px overflow, and intact ind.secondary dual gap.
    const attentionCases: ReadonlyArray<readonly [number, number, boolean, 'ltr' | 'rtl', string, boolean]> = [
      [1440, 900, false, 'ltr', '1', false],
      [1024, 768, false, 'rtl', '1.25', true],
      [443, 862, true, 'ltr', '1.25', false],
      [375, 812, true, 'rtl', '1', false],
    ];
    for (const [w, h, mob, dir, scale, collapseRail] of attentionCases) {
      await setVp(w, h, mob);
      const res = await ev<{
        ovX: number; demoDualGap: number | null; minW: number; minH: number; expanded: string;
        pri: string; priKind: string; secHidden: boolean; dual: string;
        waitOnlyPri: string; waitOnlyKind: string; waitOnlySecHidden: boolean; waitOnlyDual: string;
        chatClipped: boolean;
      }>(`
        document.documentElement.dir = ${JSON.stringify(dir)};
        document.documentElement.style.setProperty('--imp-text-scale', ${JSON.stringify(scale)});
        const tog = document.getElementById('imp-wb-rail-toggle');
        const rail = document.getElementById('pane-rail');
        if (${JSON.stringify(collapseRail)} && rail?.dataset.expanded === 'true') tog?.click();
        else if (!${JSON.stringify(collapseRail)} && !${JSON.stringify(mob)} && rail?.dataset.expanded === 'false') tog?.click();
        const views = document.getElementById('views');
        views.dispatchEvent(new CustomEvent('imp-workbench-view-unread', { bubbles: true, detail: { view: 'chat', count: 60, mentions: 60, waiting: 50 } }));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const nav = document.querySelector('[data-widget="workbench.nav"]');
        const nr = nav.getBoundingClientRect();
        const cb = document.getElementById('imp-wb-nav-chat');
        const cbr = cb.getBoundingClientRect();
        const priEl = cb.querySelector('[data-part="count"]');
        const secEl = cb.querySelector('[data-part="secondary-count"]');
        const pr = priEl.getBoundingClientRect();
        const dual = cb.querySelector('.imp-wb-icon-wrap')?.dataset.dualBadge || '';
        const pri = priEl.textContent || '';
        const priKind = priEl.dataset.kind || '';
        const secHidden = Boolean(secEl?.hidden);
        const chatClipped = pr.left < nr.left - 0.5 || pr.right > nr.right + 0.5;
        const lbBtn = nav.querySelector('button[data-slot-id="demo.telemetry_observatory"]');
        let demoDualGap = null;
        if (lbBtn) {
          const dPri = lbBtn.querySelector('[data-part="count"]')?.getBoundingClientRect();
          const dSec = lbBtn.querySelector('[data-part="secondary-count"]')?.getBoundingClientRect();
          if (dPri && dSec && dPri.height > 0 && dSec.height > 0) demoDualGap = dSec.top - dPri.bottom;
        }
        const ovX = document.documentElement.scrollWidth - document.documentElement.clientWidth;
        const expanded = rail?.dataset.expanded || '';
        views.dispatchEvent(new CustomEvent('imp-workbench-view-unread', { bubbles: true, detail: { view: 'chat', count: 0, mentions: 0, waiting: 3 } }));
        await new Promise((r) => requestAnimationFrame(r));
        const waitOnlyPri = priEl.hidden ? '' : (priEl.textContent || '');
        const waitOnlyKind = priEl.dataset.kind || '';
        const waitOnlySecHidden = Boolean(secEl?.hidden);
        const waitOnlyDual = cb.querySelector('.imp-wb-icon-wrap')?.dataset.dualBadge || '';
        if (${JSON.stringify(collapseRail)} && rail?.dataset.expanded === 'false') tog?.click();
        return {
          ovX, demoDualGap, minW: cbr.width, minH: cbr.height, expanded,
          pri, priKind, secHidden, dual,
          waitOnlyPri, waitOnlyKind, waitOnlySecHidden, waitOnlyDual, chatClipped,
        };
      `);
      assert.equal(res.ovX, 0, `${w}x${h} ${dir} scale=${scale} 0px overflow`);
      assert.equal(res.chatClipped, false, `${w}x${h} ${dir} scale=${scale} chat badge unclipped`);
      if (collapseRail) assert.equal(res.expanded, 'false', `${w}x${h} collapsed rail active`);
      assert.equal(res.pri, '99+');
      assert.equal(res.priKind, 'attention');
      assert.equal(res.secHidden, true);
      assert.equal(res.dual, '');
      if (res.demoDualGap !== null) {
        assert.ok(res.demoDualGap >= 0.5, `${w}x${h} ${dir} scale=${scale} ind.secondary dual badge gap=${res.demoDualGap}`);
      }
      if (mob) assert.ok(res.minW >= 44 && res.minH >= 44, `${w}x${h} coarse target ${res.minW}x${res.minH}`);
      assert.equal(res.waitOnlyPri, '3', 'mark-read keeps waiting count visible on top-end attention badge');
      assert.equal(res.waitOnlyKind, 'attention');
      assert.equal(res.waitOnlySecHidden, true);
      assert.equal(res.waitOnlyDual, '');
    }
    // Wait-resolve drops combined count 6 -> 2, and reload seeded parity restores combined 6 on frame 0 off-Chat.
    const resolveAndSeed = await ev<{
      afterResolvePri: string; afterResolvePriKind: string; afterResolveSecHidden: boolean; afterResolveDual: string;
      seededKey: string; cachedChat: Record<string, unknown> | null;
    }>(`
      document.documentElement.dir = 'ltr';
      document.documentElement.style.removeProperty('--imp-text-scale');
      const views = document.getElementById('views');
      views.dispatchEvent(new CustomEvent('imp-workbench-view-unread', { bubbles: true, detail: { view: 'chat', count: 5, mentions: 2, waiting: 4 } }));
      await new Promise((r) => requestAnimationFrame(r));
      views.dispatchEvent(new CustomEvent('imp-workbench-view-unread', { bubbles: true, detail: { view: 'chat', count: 5, mentions: 2, waiting: 0 } }));
      await new Promise((r) => requestAnimationFrame(r));
      const cb = document.getElementById('imp-wb-nav-chat');
      const priEl = cb.querySelector('[data-part="count"]');
      const afterResolvePri = priEl?.textContent || '';
      const afterResolvePriKind = priEl?.dataset.kind || '';
      const afterResolveSecHidden = Boolean(cb.querySelector('[data-part="secondary-count"]')?.hidden);
      const afterResolveDual = cb.querySelector('.imp-wb-icon-wrap')?.dataset.dualBadge || '';
      // Re-emit 2 + 4 = 6 so L1 imp-ui-v2:badges:* persists the combined attention badge before reload.
      views.dispatchEvent(new CustomEvent('imp-workbench-view-unread', { bubbles: true, detail: { view: 'chat', count: 5, mentions: 2, waiting: 4 } }));
      await new Promise((r) => requestAnimationFrame(r));
      const seededKey = Object.keys(localStorage).find((k) => k.startsWith('imp-ui-v2:badges:')) || '';
      const cachedChat = seededKey ? (JSON.parse(localStorage.getItem(seededKey) || '{}').chat ?? null) : null;
      return { afterResolvePri, afterResolvePriKind, afterResolveSecHidden, afterResolveDual, seededKey, cachedChat };
    `);
    assert.equal(resolveAndSeed.afterResolvePri, '2', 'wait-resolve drops combined count to plain mention count');
    assert.equal(resolveAndSeed.afterResolvePriKind, 'attention');
    assert.equal(resolveAndSeed.afterResolveSecHidden, true, 'secondary badge stays hidden');
    assert.equal(resolveAndSeed.afterResolveDual, '', 'dual-badge flag stays unset');
    assert.ok(resolveAndSeed.seededKey, 'L1 badge cache key persisted');
    assert.deepEqual(resolveAndSeed.cachedChat, {
      text: '6', tone: 'warn', variant: 'solid', kind: 'attention',
    });

    // Reload onto off-Chat view (/?view=settings) with a pre-boot MutationObserver to verify frame-0 seeded combined
    // badge parity, legacy dual/@ L1 cache rejection + overwrite, and 320px More overflow combined parity.
    const combinedSeedProbe = await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
      source: `window.__sawSeededCombinedChat = false;
        window.__sawAtChatBadge = false;
        window.__sawSecOrDualChat = false;
        const scan = () => {
          const cb = document.getElementById('imp-wb-nav-chat');
          const p = cb?.querySelector('[data-part="count"]');
          const s = cb?.querySelector('[data-part="secondary-count"]');
          const dual = cb?.querySelector('.imp-wb-icon-wrap')?.dataset.dualBadge || '';
          if ((p?.textContent || '').includes('@') || (s?.textContent || '').includes('@')) window.__sawAtChatBadge = true;
          if ((s && !s.hidden) || dual) window.__sawSecOrDualChat = true;
          if (p && !p.hidden && p.textContent === '6' && p.dataset.kind === 'attention' && (!s || s.hidden) && !dual) {
            window.__sawSeededCombinedChat = true;
          }
        };
        new MutationObserver(scan).observe(document, { childList: true, subtree: true, attributes: true, characterData: true });`,
    });
    let dualProbeId = String(combinedSeedProbe['identifier'] ?? '');
    let legacyProbeId = '';
    try {
      await setVp(1440, 900, false);
      await cdp.send('Page.navigate', { url: `${baseUrl}/?view=settings` });
      await waitNavReady();
      assert.deepEqual(
        await ev<{ combined: boolean; sawAt: boolean; sawSecOrDual: boolean }>(
          'return { combined: Boolean(window.__sawSeededCombinedChat), sawAt: Boolean(window.__sawAtChatBadge), sawSecOrDual: Boolean(window.__sawSecOrDualChat) };',
        ),
        { combined: true, sawAt: false, sawSecOrDual: false },
        'cold reload off-Chat must paint seeded combined 6 attention badge on frame 0 without @ or secondary/dual',
      );
      if (dualProbeId) {
        await cdp.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: dualProbeId });
        dualProbeId = '';
      }

      // Legacy dual L1 entry (7 + waiting 4) is dropped completely on frame 0 (no @, bottom-end, dual, or undercount flash)
      // and overwritten with combined 11 on settle.
      const legacySeedProbe = await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
        source: `window.__sawLegacyAt = false;
          window.__sawLegacySecOrDual = false;
          window.__sawLegacyUndercount = false;
          const scan = () => {
            const cb = document.getElementById('imp-wb-nav-chat');
            const p = cb?.querySelector('[data-part="count"]');
            const s = cb?.querySelector('[data-part="secondary-count"]');
            const dual = cb?.querySelector('.imp-wb-icon-wrap')?.dataset.dualBadge || '';
            if ((p?.textContent || '').includes('@') || (s?.textContent || '').includes('@')) window.__sawLegacyAt = true;
            if ((s && !s.hidden) || dual) window.__sawLegacySecOrDual = true;
            if (p && !p.hidden && (p.textContent === '7' || p.textContent === '4')) window.__sawLegacyUndercount = true;
          };
          new MutationObserver(scan).observe(document, { childList: true, subtree: true, attributes: true, characterData: true });`,
      });
      legacyProbeId = String(legacySeedProbe['identifier'] ?? '');
      await ev(`
        localStorage.setItem(${JSON.stringify(resolveAndSeed.seededKey)}, JSON.stringify({
          chat: {
            text: '7', tone: 'warn', variant: 'solid', kind: 'mention',
            secondary: { text: '4', tone: 'warn', variant: 'soft', kind: 'waiting' },
          },
        }));
      `);
      await cdp.send('Page.reload', { ignoreCache: false });
      await waitFor(`typeof window.__sawLegacyAt === 'boolean'`, 'legacy seeded reload committed');
      await waitNavReady();
      assert.deepEqual(
        await ev<{ sawAt: boolean; sawSecOrDual: boolean; sawUndercount: boolean }>(
          'return { sawAt: Boolean(window.__sawLegacyAt), sawSecOrDual: Boolean(window.__sawLegacySecOrDual), sawUndercount: Boolean(window.__sawLegacyUndercount) };',
        ),
        { sawAt: false, sawSecOrDual: false, sawUndercount: false },
        'legacy dual L1 badge must drop cleanly on frame 0 with zero @/secondary/dual/undercount flash',
      );
      const settledLegacy = await ev<{ text: string; kind: string; secHidden: boolean; dual: string; cached: Record<string, unknown> | null }>(`
        document.getElementById('views').dispatchEvent(new CustomEvent('imp-workbench-view-unread', {
          bubbles: true, detail: { view: 'chat', count: 7, mentions: 7, waiting: 4 },
        }));
        await new Promise((r) => requestAnimationFrame(r));
        const cb = document.getElementById('imp-wb-nav-chat');
        const p = cb?.querySelector('[data-part="count"]');
        const s = cb?.querySelector('[data-part="secondary-count"]');
        const cached = JSON.parse(localStorage.getItem(${JSON.stringify(resolveAndSeed.seededKey)}) || '{}').chat ?? null;
        return {
          text: p?.textContent || '',
          kind: p?.dataset.kind || '',
          secHidden: Boolean(s?.hidden),
          dual: cb?.querySelector('.imp-wb-icon-wrap')?.dataset.dualBadge || '',
          cached,
        };
      `);
      assert.equal(settledLegacy.text, '11');
      assert.equal(settledLegacy.kind, 'attention');
      assert.equal(settledLegacy.secHidden, true);
      assert.equal(settledLegacy.dual, '');
      assert.deepEqual(settledLegacy.cached, {
        text: '11', tone: 'warn', variant: 'solid', kind: 'attention',
      });

      // Capture 443x862 mobile combined Chat badge (mentions: 3 + waiting: 4 -> 7).
      await setVp(443, 862, true);
      await ev(`
        document.getElementById('views').dispatchEvent(new CustomEvent('imp-workbench-view-unread', {
          bubbles: true, detail: { view: 'chat', count: 5, mentions: 3, waiting: 4 },
        }));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `);
      await shot('mobile_chat_badge_443x862_dark.png');

      // 320x568 More overflow trigger & opened sheet row render single combined attention badge.
      await setVp(320, 568, true);
      await ev(`
        const pinned = window.__impWorkbench.nav.pinned.peek();
        window.__impWorkbench.nav.move('chat', pinned.length - 1, { silent: true });
        document.getElementById('views').dispatchEvent(new CustomEvent('imp-workbench-view-unread', {
          bubbles: true, detail: { view: 'chat', count: 5, mentions: 2, waiting: 4 },
        }));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `);
      await waitFor(`!document.getElementById('imp-wb-nav-chat') && document.getElementById('imp-wb-nav-customize')?.dataset.overflow === 'true'`, 'chat overflows into More at 320px');
      await clickSelector('#imp-wb-nav-customize');
      await waitFor(`Boolean(document.querySelector('imp-sheet[data-part="nav-more-overlay"][open] imp-row[data-nav-overflow-id="chat"]'))`, 'More sheet chat row open');
      const readMoreChat = () => ev<{
        trigPri: [string, string, string, string, boolean];
        trigSecHidden: boolean;
        trigDual: string;
        trigAria: string;
        rowAria: string;
        rowBadges: Array<[string, string, string, string]>;
        rowHasBadgesWrap: boolean;
      }>(`
        const more = document.getElementById('imp-wb-nav-customize');
        const p = more.querySelector('[data-part="count"]');
        const s = more.querySelector('[data-part="secondary-count"]');
        const row = document.querySelector('imp-sheet[data-part="nav-more-overlay"][open] imp-row[data-nav-overflow-id="chat"]');
        return {
          trigPri: [p.dataset.kind || '', p.dataset.tone || '', p.dataset.variant || '', p.textContent || '', Boolean(p.hidden)],
          trigSecHidden: Boolean(s.hidden),
          trigDual: more.querySelector('.imp-wb-icon-wrap')?.dataset.dualBadge || '',
          trigAria: more.getAttribute('aria-label') || '',
          rowAria: row.getAttribute('aria-label') || '',
          rowBadges: [...row.querySelectorAll('imp-badge')].map((b) => [b.dataset.kind || '', b.dataset.tone || '', b.dataset.variant || '', b.textContent || '']),
          rowHasBadgesWrap: Boolean(row.querySelector('.imp-wb-nav-row-badges')),
        };
      `);
      const moreCombined = await readMoreChat();
      assert.deepEqual(moreCombined.trigPri, ['attention', 'warn', 'solid', '6', false]);
      assert.equal(moreCombined.trigSecHidden, true);
      assert.equal(moreCombined.trigDual, '');
      assert.match(moreCombined.trigAria, /2 unread mentions, 4 waiting on you/);
      assert.equal(moreCombined.rowAria, 'Chat \u00b7 2 unread mentions, 4 waiting on you, 3 other unread messages');
      assert.deepEqual(moreCombined.rowBadges, [['attention', 'warn', 'solid', '6']]);
      assert.equal(moreCombined.rowHasBadgesWrap, false);
      await ev(`
        document.getElementById('views').dispatchEvent(new CustomEvent('imp-workbench-view-unread', {
          bubbles: true, detail: { view: 'chat', count: 2, mentions: 2, waiting: 0 },
        }));
        await new Promise((r) => requestAnimationFrame(r));
      `);
      const moreMentOnly = await readMoreChat();
      assert.deepEqual(moreMentOnly.trigPri, ['attention', 'warn', 'solid', '2', false]);
      assert.equal(moreMentOnly.trigSecHidden, true);
      assert.equal(moreMentOnly.trigDual, '');
      assert.equal(moreMentOnly.rowAria, 'Chat \u00b7 2 unread mentions');
      assert.deepEqual(moreMentOnly.rowBadges, [['attention', 'warn', 'solid', '2']]);
      await pressKey('Escape', 'Escape', 27);
      await waitFor(`!document.querySelector('imp-sheet[data-part="nav-more-overlay"][open]')`, 'More sheet closed on Escape');
    } finally {
      if (dualProbeId) await cdp.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: dualProbeId }).catch(() => {});
      if (legacyProbeId) await cdp.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: legacyProbeId }).catch(() => {});
      await ev(`
        const nav = window.__impWorkbench?.nav;
        if (nav) {
          for (const id of ['chat', 'brief', 'tasks', 'agents', 'quota', 'settings']) {
            nav.setPinned(id, true, { silent: true });
          }
          nav.reorder(['chat', 'brief', 'tasks', 'agents', 'quota', 'settings'], { silent: true });
        }
        document.getElementById('views')?.dispatchEvent(new CustomEvent('imp-workbench-view-unread', {
          bubbles: true, detail: { view: 'chat', count: null },
        }));
        await new Promise((r) => setTimeout(r, 450));
      `).catch(() => {});
      await setVp(1440, 900, false);
      await cdp.send('Page.navigate', { url: `${baseUrl}/` });
      await waitNavReady();
    }

    // Remove dynamic slot cleanly.
    const removed = await ev<boolean>(`
      window.__disposeLongSlot?.();
      delete window.__disposeLongSlot;
      await new Promise((r) => requestAnimationFrame(r));
      return !document.querySelector('button[data-slot-id="demo.telemetry_observatory"]');
    `);
    assert.equal(removed, true);

    // Duplicate tooltips suppressed on labeled nav items while expanded; icon-only hamburger keeps its tooltip;
    // hover popover on agents_pet still works; quota_pill stays suppressed after popover close.
    for (const sel of ['#imp-wb-nav-chat', '#imp-wb-btn-settings']) {
      await hoverSelector(sel);
      await sleep(500);
      const openTips = await ev<number>(`return document.querySelectorAll('#pane-rail imp-tooltip[open]').length;`);
      assert.equal(openTips, 0, `hovering ${sel} in expanded rail must not open a tooltip`);
    }
    await hoverSelector('#imp-wb-rail-toggle');
    await sleep(500);
    const expandedToggleTip = await ev<{
      open: boolean; placement: string | null; text: string | null;
      gapX: number; dCy: number; shellIsFirstSafeHost: boolean;
    }>(`
      const tg = document.getElementById('imp-wb-rail-toggle').getBoundingClientRect();
      const tip = document.querySelector('#pane-rail imp-tooltip[anchor="imp-wb-rail-toggle"]');
      const tr = tip.getBoundingClientRect();
      return {
        open: tip.hasAttribute('open'),
        placement: tip.getAttribute('placement'),
        text: tip.getAttribute('text'),
        gapX: tr.left - tg.right,
        dCy: Math.abs((tr.top + tr.height / 2) - (tg.top + tg.height / 2)),
        shellIsFirstSafeHost: document.querySelector('[data-safe-work-rect]') === document.getElementById('shell'),
      };
    `);
    assert.equal(expandedToggleTip.open, true);
    assert.equal(expandedToggleTip.placement, 'end');
    assert.equal(expandedToggleTip.text, 'Collapse navigation');
    assert.ok(Math.abs(expandedToggleTip.gapX - 8) <= 1, `expanded toggle tooltip gapX=${expandedToggleTip.gapX}`);
    assert.ok(expandedToggleTip.dCy <= 4, `expanded toggle tooltip dCy=${expandedToggleTip.dCy}`);
    assert.equal(expandedToggleTip.shellIsFirstSafeHost, true, '#shell remains primary [data-safe-work-rect] host');
    await shot('t372_1440x900_expanded_toggle_tip_dark.png');
    await hoverSelector('button[data-slot-id="agents"]');
    await sleep(450);
    const petHover = await ev<{ popOpen: boolean; openTips: number }>(`
      const pop = document.querySelector('[data-slot-host="agents"] imp-popover');
      return {
        popOpen: Boolean(pop && pop.hasAttribute('open') && (pop.textContent || '').includes('lead')),
        openTips: document.querySelectorAll('#pane-rail imp-tooltip[open]').length,
      };
    `);
    assert.equal(petHover.popOpen, true, 'agents_pet hover popover stays functional in expanded rail');
    assert.equal(petHover.openTips, 0, 'agents_pet tooltip stays suppressed in expanded rail');
    await hoverSelector('button[data-slot-id="quota"]');
    await sleep(300);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 700, y: 400 });
    await sleep(300);
    const allSuppressed = await ev<{ navSuppressed: boolean; toggleEnabledClosed: boolean }>(`
      const tips = [...document.querySelectorAll('#imp-wb-nav imp-tooltip')].filter((t) => !t.closest('imp-popover'));
      const tgTip = document.querySelector('#pane-rail imp-tooltip[anchor="imp-wb-rail-toggle"]');
      return {
        navSuppressed: tips.length >= 5 && tips.every((t) => t.hasAttribute('disabled') && !t.hasAttribute('open')),
        toggleEnabledClosed: Boolean(tgTip && !tgTip.hasAttribute('disabled') && !tgTip.hasAttribute('open')),
      };
    `);
    assert.deepEqual(allSuppressed, { navSuppressed: true, toggleEnabledClosed: true }, 'labeled nav tooltips stay disabled after quota_pill popover close while icon-only toggle tooltip stays enabled');
  });

  it('2. collapses/expands via toggle, keyboard & omnibox command with active collapsed tooltips and 0-CLS reload persistence', async () => {
    await setVp(1440, 900, false);
    const beforePos = await ev<{ chatCx: number; tgCx: number; tgCy: number; tgBtnCx: number; tgBtnCy: number }>(`
      const r = document.querySelector('#imp-wb-nav-chat .imp-wb-icon-wrap').getBoundingClientRect();
      const tg = document.getElementById('imp-wb-rail-toggle');
      const tgr = tg.getBoundingClientRect();
      const tic = tg.querySelector('imp-icon').getBoundingClientRect();
      return {
        chatCx: r.left + r.width / 2,
        tgCx: tic.left + tic.width / 2,
        tgCy: tic.top + tic.height / 2,
        tgBtnCx: tgr.left + tgr.width / 2,
        tgBtnCy: tgr.top + tgr.height / 2,
      };
    `);

    // Click collapse toggle.
    await clickSelector('#imp-wb-rail-toggle');
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
    const collapsed = await ev<{
      railW: number;
      exp: string;
      reserveStart: string;
      iconCx: number;
      tgCx: number;
      tgCy: number;
      tgIcon: string;
      openTipPopovers: number;
      visibleLabels: number;
      ariaExp: string | null;
      ariaLabel: string | null;
      persisted: unknown;
      hintKeys: string[];
    }>(`
      const rail = document.getElementById('pane-rail');
      const tg = document.getElementById('imp-wb-rail-toggle');
      const ticEl = tg.querySelector('imp-icon');
      const tic = ticEl.getBoundingClientRect();
      const ic = document.querySelector('#imp-wb-nav-chat .imp-wb-icon-wrap').getBoundingClientRect();
      const visibleLabels = [...rail.querySelectorAll('[data-part="nav-label"]')]
        .filter((el) => getComputedStyle(el).display !== 'none').length;
      const hintKeys = Object.keys(localStorage).filter((k) => k.endsWith(':rail'));
      return {
        railW: Math.round(rail.getBoundingClientRect().width),
        exp: rail.dataset.expanded || '',
        reserveStart: getComputedStyle(document.getElementById('shell')).getPropertyValue('--imp-reserve-start').trim(),
        iconCx: ic.left + ic.width / 2,
        tgCx: tic.left + tic.width / 2,
        tgCy: tic.top + tic.height / 2,
        tgIcon: ticEl.getAttribute('name') || '',
        openTipPopovers: document.querySelectorAll('#pane-rail imp-tooltip:popover-open').length,
        visibleLabels,
        ariaExp: tg.getAttribute('aria-expanded'),
        ariaLabel: tg.getAttribute('aria-label'),
        persisted: window.__impWorkbench.state.local('persisted', 'workbench.nav.rail_collapsed.v1', null).peek(),
        hintKeys,
      };
    `);
    assert.ok(collapsed.railW >= 44 && collapsed.railW <= 72, `collapsed railW=${collapsed.railW}`);
    assert.equal(collapsed.exp, 'false');
    assert.equal(collapsed.reserveStart, `${collapsed.railW}px`);
    assert.ok(Math.abs(collapsed.iconCx - beforePos.chatCx) <= 0.5, `icon center shifted ${beforePos.chatCx} -> ${collapsed.iconCx}`);
    assert.equal(collapsed.tgCx, beforePos.tgCx, `hamburger icon x shifted ${beforePos.tgCx} -> ${collapsed.tgCx}`);
    assert.equal(collapsed.tgCy, beforePos.tgCy, `hamburger icon y shifted ${beforePos.tgCy} -> ${collapsed.tgCy}`);
    assert.equal(collapsed.tgIcon, 'menu');
    assert.equal(collapsed.openTipPopovers, 0, 'clicking toggle leaves 0 open tooltip popovers');
    // Re-click at the exact same cursor coordinates (0px cursor jump) to expand and collapse back.
    const samePt = { x: Math.round(beforePos.tgBtnCx), y: Math.round(beforePos.tgBtnCy) };
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', ...samePt, button: 'left', clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', ...samePt, button: 'left', clickCount: 1 });
    await ev('await new Promise((r) => requestAnimationFrame(r));');
    assert.equal(await ev<string>(`return document.getElementById('pane-rail').dataset.expanded || '';`), 'true', 'same-point click re-expands');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', ...samePt, button: 'left', clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', ...samePt, button: 'left', clickCount: 1 });
    await ev('await new Promise((r) => requestAnimationFrame(r));');
    assert.equal(await ev<string>(`return document.getElementById('pane-rail').dataset.expanded || '';`), 'false', 'same-point click re-collapses');
    assert.equal(collapsed.visibleLabels, 0, 'collapsed rail hides all inline labels');
    assert.equal(collapsed.ariaExp, 'false');
    assert.equal(collapsed.ariaLabel, 'Expand navigation');
    assert.equal(collapsed.persisted, true);
    assert.equal(collapsed.hintKeys.length, 1);
    assert.match(collapsed.hintKeys[0]!, /^imp\.wb\.v2:[^:]+:rail$/);

    // Collapsed rail opens end-placed aux hover popover for views declaring `hover` (suppressing
    // duplicate tooltip) and keeps end-placed tooltips on hover for slots without a hover aux view.
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 700, y: 400 });
    await sleep(100);
    await hoverSelector('#imp-wb-btn-settings');
    await sleep(500);
    const settingsAux = await ev<{
      popOpen: boolean; tipOpen: boolean; tipPlacement: string | null; tipText: string | null;
      chord: string | null; kbd: string | null; title: string | null;
      keyShortcuts: string | null; slot: number; left: number; railRight: number;
    }>(`
      const btn = document.getElementById('imp-wb-btn-settings');
      const tip = document.querySelector('#pane-rail imp-tooltip[anchor="imp-wb-btn-settings"]');
      const pop = document.querySelector('#pane-rail imp-popover[data-aux-for="settings"]');
      const pr = pop ? pop.getBoundingClientRect() : { left: 0 };
      return {
        popOpen: Boolean(pop && pop.hasAttribute('open')),
        tipOpen: tip.hasAttribute('open'),
        tipPlacement: tip.getAttribute('placement'),
        tipText: tip.getAttribute('text'),
        chord: tip.getAttribute('chord'),
        kbd: tip.querySelector('.imp-tooltip-kbd')?.textContent ?? null,
        title: btn.getAttribute('title'),
        keyShortcuts: btn.getAttribute('aria-keyshortcuts'),
        slot: window.__impWorkbench.nav.pinned.peek().indexOf('settings') + 1,
        left: pr.left,
        railRight: document.getElementById('pane-rail').getBoundingClientRect().right,
      };
    `);
    assert.equal(settingsAux.popOpen, true, 'collapsed rail opens Settings hover aux popover');
    assert.equal(settingsAux.tipOpen, false, 'duplicate Settings tooltip stays suppressed while aux popover is open');
    assert.equal(settingsAux.tipPlacement, 'end');
    assert.equal(settingsAux.tipText, 'Settings');
    assert.equal(settingsAux.chord, 'Mod+Comma');
    assert.equal(settingsAux.kbd, 'Ctrl+,');
    assert.equal(settingsAux.title, null, 'collapsed rail avoids duplicate native title alongside imp-tooltip');
    assert.equal(settingsAux.keyShortcuts, 'Control+Comma');
    assert.ok(settingsAux.left >= settingsAux.railRight - 1, `end aux popover left=${settingsAux.left} railRight=${settingsAux.railRight}`);

    await ev(`
      window.__unregPlainTip = window.__impWorkbench.registerPlugin({
        plugin: 'demo-plain',
        chrome: [{ id: 'demo.plain', plugin: 'demo-plain', region: 'bottom-nav', order: 58, icon: 'bookmark', label: 'Bookmarks', ariaLabel: 'Bookmarks', action: { kind: 'command', commandId: 'workbench.refresh' } }],
      });
      await new Promise((r) => requestAnimationFrame(r));
    `);
    await hoverSelector('button[data-slot-id="demo.plain"]');
    await sleep(500);
    const plainTip = await ev<{ open: boolean; placement: string | null; text: string | null; left: number; railRight: number }>(`
      const btn = document.querySelector('#pane-rail button[data-slot-id="demo.plain"]');
      const tip = document.querySelector('#pane-rail imp-tooltip[anchor="' + btn.id + '"]');
      const tr = tip.getBoundingClientRect();
      return {
        open: tip.hasAttribute('open'),
        placement: tip.getAttribute('placement'),
        text: tip.getAttribute('text'),
        left: tr.left,
        railRight: document.getElementById('pane-rail').getBoundingClientRect().right,
      };
    `);
    assert.equal(plainTip.open, true, 'collapsed rail opens tooltip on hover for slot without aux hover');
    assert.equal(plainTip.placement, 'end');
    assert.equal(plainTip.text, 'Bookmarks');
    assert.ok(plainTip.left >= plainTip.railRight - 4, `end tooltip left=${plainTip.left} railRight=${plainTip.railRight}`);
    await shot('collapsed_tooltip_1440x900_dark.png');

    await hoverSelector('#imp-wb-rail-toggle');
    await sleep(200);
    const toggleTipOpen = await ev<{ open: boolean; text: string | null; gapX: number; dCy: number }>(`
      const tg = document.getElementById('imp-wb-rail-toggle').getBoundingClientRect();
      const tip = document.querySelector('#pane-rail imp-tooltip[anchor="imp-wb-rail-toggle"]');
      const tr = tip.getBoundingClientRect();
      return {
        open: tip.hasAttribute('open'),
        text: tip.getAttribute('text'),
        gapX: tr.left - tg.right,
        dCy: Math.abs((tr.top + tr.height / 2) - (tg.top + tg.height / 2)),
      };
    `);
    assert.equal(toggleTipOpen.open, true);
    assert.equal(toggleTipOpen.text, 'Expand navigation');
    assert.ok(Math.abs(toggleTipOpen.gapX - 8) <= 1, `collapsed toggle tooltip gapX=${toggleTipOpen.gapX}`);
    assert.ok(toggleTipOpen.dCy <= 4, `collapsed toggle tooltip dCy=${toggleTipOpen.dCy}`);
    await shot('t372_1440x900_collapsed_toggle_tip_dark.png');
    await ev(`window.__unregPlainTip?.(); delete window.__unregPlainTip; await new Promise((r) => requestAnimationFrame(r));`);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 700, y: 400 });

    // Persists across view switches.
    for (const v of ['tasks', 'settings', 'chat']) {
      await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: ${JSON.stringify(v)} });`);
      assert.equal(await ev<string>(`return document.getElementById('pane-rail').dataset.expanded || '';`), 'false', `stays collapsed on ${v}`);
    }

    // Wait briefly for IDB transaction, then reload and verify 0-CLS collapsed boot.
    await sleep(200);
    await cdp.send('Page.reload');
    await waitNavReady();
    await sleep(150);
    const reloaded = await ev<{ cls: number; states: string[]; widths: number[]; persisted: unknown }>(`
      return {
        cls: Number(window.__railCls || 0),
        states: [...(window.__railStates || [])],
        widths: [...(window.__railWidths || [])],
        persisted: window.__impWorkbench.state.local('persisted', 'workbench.nav.rail_collapsed.v1', null).peek(),
      };
    `);
    assert.ok(reloaded.cls <= 0.01, `collapsed reload CLS ${reloaded.cls} > 0.01`);
    assert.deepEqual(reloaded.states, ['false'], `collapsed reload flashed: ${JSON.stringify(reloaded.states)}`);
    assert.deepEqual(reloaded.widths, [collapsed.railW], `collapsed reload width shifted: ${JSON.stringify(reloaded.widths)}`);
    assert.equal(reloaded.persisted, true);

    // Removing only the synchronous boot hint still restores collapsed from @imp/core/idb state.local('persisted').
    await ev(`for (const k of Object.keys(localStorage)) if (k.endsWith(':rail')) localStorage.removeItem(k);`);
    await cdp.send('Page.reload');
    await waitNavReady();
    assert.equal(await ev<string>(`return document.getElementById('pane-rail').dataset.expanded || '';`), 'false', 'IDB restores collapsed without boot hint');

    // Keyboard Tab from top toggle into nav + roving + Shift+Tab back to toggle + Enter re-expands.
    const checkRoving = async () => {
      await ev(`document.getElementById('imp-wb-rail-toggle').focus();`);
      await pressKey('Tab', 'Tab', 9);
      const afterTabFromToggle = await ev<string>(`return document.activeElement?.dataset?.slotId || '';`);
      await pressKey('ArrowDown', 'ArrowDown', 40);
      const afterDown = await ev<string>(`return document.activeElement?.dataset?.slotId || '';`);
      await pressKey('End', 'End', 35);
      const afterEnd = await ev<string>(`return document.activeElement?.dataset?.slotId || '';`);
      await pressKey('ArrowUp', 'ArrowUp', 38);
      const afterUp = await ev<string>(`return document.activeElement?.dataset?.slotId || '';`);
      await pressKey('Home', 'Home', 36);
      const afterHome = await ev<string>(`return document.activeElement?.dataset?.slotId || '';`);
      await pressKey('Tab', 'Tab', 9, undefined, 8);
      const afterShiftTab = await ev<string>(`return document.activeElement?.id || '';`);
      return { afterTabFromToggle, afterDown, afterEnd, afterUp, afterHome, afterShiftTab };
    };
    const rovingCollapsed = await checkRoving();
    assert.equal(rovingCollapsed.afterTabFromToggle, 'chat');
    assert.equal(rovingCollapsed.afterEnd, 'settings');
    assert.equal(rovingCollapsed.afterHome, 'chat');
    assert.equal(rovingCollapsed.afterShiftTab, 'imp-wb-rail-toggle');

    await pressKey('Enter', 'Enter', 13, '\r');
    await ev('await new Promise((r) => requestAnimationFrame(r));');
    assert.equal(await ev<string>(`return document.getElementById('pane-rail').dataset.expanded || '';`), 'true', 'Enter on toggle expands rail');
    assert.equal(await ev<number>(`return document.querySelectorAll('#pane-rail imp-tooltip:popover-open').length;`), 0, 'expanding immediately dismisses open tooltip with no ghost fade');
    await pressKey(' ', 'Space', 32, ' ');
    await ev('await new Promise((r) => requestAnimationFrame(r));');
    assert.equal(await ev<string>(`return document.getElementById('pane-rail').dataset.expanded || '';`), 'false', 'Space on toggle collapses rail');
    await pressKey('Enter', 'Enter', 13, '\r');
    await ev('await new Promise((r) => requestAnimationFrame(r));');
    assert.equal(await ev<string>(`return document.getElementById('pane-rail').dataset.expanded || '';`), 'true', 'Enter re-expands rail');
    const rovingExpanded = await checkRoving();
    assert.deepEqual(rovingExpanded, rovingCollapsed, 'roving + Tab order identical in expanded and collapsed modes');
    const toggleFocusVis = await ev<{ fv: boolean; outlineW: number }>(`
      const tg = document.getElementById('imp-wb-rail-toggle');
      return { fv: tg.matches(':focus-visible'), outlineW: parseFloat(getComputedStyle(tg).outlineWidth) || 0 };
    `);
    assert.ok(toggleFocusVis.fv && toggleFocusVis.outlineW >= 2, `toggle focus-visible ring: ${JSON.stringify(toggleFocusVis)}`);

    // Command registered & surfaced in omnibox `/` popup + `/layout rail` toggles cleanly.
    const cmdCheck = await ev<{ listed: boolean; inPopup: boolean; afterLayoutRail: string; afterCmdExpand: string }>(`
      const cmds = window.__impWorkbench.dispatcher.listCommands(document.body);
      const spec = cmds.find((c) => c.id === 'workbench.nav.toggle_rail');
      const listed = Boolean(spec && spec.expose?.omnibox !== false && spec.title === 'Toggle navigation rail');
      const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
      om.openBrowse('/');
      const ed = om.querySelector('[contenteditable="true"], textarea, input');
      if (ed && 'value' in ed) ed.value = '/navigation rail';
      else if (ed) ed.textContent = '/navigation rail';
      ed?.dispatchEvent(new Event('input', { bubbles: true }));
      await new Promise((r) => setTimeout(r, 80));
      const inPopup = (om.querySelector('.imp-omnibox-list')?.textContent || '').includes('Toggle navigation rail');
      if (ed && 'value' in ed) ed.value = '';
      else if (ed) ed.textContent = '';
      ed?.dispatchEvent(new Event('input', { bubbles: true }));
      ed?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      await window.__impWorkbench.dispatcher.dispatch('workbench.layout.command', { action: 'rail' });
      const afterLayoutRail = document.getElementById('pane-rail').dataset.expanded || '';
      await window.__impWorkbench.dispatcher.dispatch('workbench.nav.toggle_rail', { expanded: true });
      const afterCmdExpand = document.getElementById('pane-rail').dataset.expanded || '';
      return { listed, inPopup, afterLayoutRail, afterCmdExpand };
    `);
    assert.deepEqual(cmdCheck, { listed: true, inPopup: true, afterLayoutRail: 'false', afterCmdExpand: 'true' });

    // Re-expanded preference persists across warm reload with CLS <= 0.01.
    await sleep(200);
    await cdp.send('Page.reload');
    await waitNavReady();
    await sleep(150);
    const warmExpanded = await ev<{ exp: string; cls: number; states: string[]; widths: number[] }>(`
      return {
        exp: document.getElementById('pane-rail').dataset.expanded || '',
        cls: Number(window.__railCls || 0),
        states: [...(window.__railStates || [])],
        widths: [...(window.__railWidths || [])],
      };
    `);
    assert.equal(warmExpanded.exp, 'true');
    assert.ok(warmExpanded.cls <= 0.01, `warm expanded reload CLS ${warmExpanded.cls} > 0.01`);
    assert.deepEqual(warmExpanded.states, ['true']);
    assert.deepEqual(warmExpanded.widths, [192]);
  });

  it('3. preserves responsive breakpoints, focus, split-pane headroom, 4 themes + contrast:more, reduced-motion & RTL', async () => {
    // Collapse on desktop, pass through tablet (768, toggle session-local) & phone (443, 375), return to desktop.
    await setVp(1440, 900, false);
    await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.nav.toggle_rail', { expanded: false });`);

    await setVp(768, 1024, true);
    const tabDefault = await ev<{ exp: string; w: number; tgW: number; tgH: number; visLabels: number; ovX: number }>(`
      const r = document.getElementById('pane-rail');
      const tg = document.getElementById('imp-wb-rail-toggle').getBoundingClientRect();
      return {
        exp: r.dataset.expanded || '',
        w: Math.round(r.getBoundingClientRect().width),
        tgW: tg.width, tgH: tg.height,
        visLabels: [...r.querySelectorAll('[data-part="nav-label"]')].filter((e) => getComputedStyle(e).display !== 'none').length,
        ovX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      };
    `);
    assert.equal(tabDefault.exp, 'false', '768x1024 tablet stays compact by default');
    assert.ok(tabDefault.w >= 44 && tabDefault.w <= 72, `tablet railW=${tabDefault.w}`);
    assert.ok(tabDefault.tgW >= 44 && tabDefault.tgH >= 44, `coarse toggle ${tabDefault.tgW}x${tabDefault.tgH} >= 44x44`);
    assert.equal(tabDefault.visLabels, 0);
    assert.equal(tabDefault.ovX, 0);
    await shot('tablet_768x1024_dark.png');

    // Explicit tablet expand works with 0px overflow and does not overwrite desktop collapsed preference.
    await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.nav.toggle_rail');`);
    const tabExp = await ev<{ exp: string; w: number; ovX: number }>(`
      const r = document.getElementById('pane-rail');
      return { exp: r.dataset.expanded || '', w: Math.round(r.getBoundingClientRect().width), ovX: document.documentElement.scrollWidth - document.documentElement.clientWidth };
    `);
    assert.deepEqual(tabExp, { exp: 'true', w: 192, ovX: 0 });

    // Focus toggle, resize to phone 443x862 -> focus moves to active Chat button, rail/toggle/labels hidden.
    await ev(`document.getElementById('imp-wb-rail-toggle').focus();`);
    for (const [w, h] of [[443, 862], [375, 812]] as const) {
      await setVp(w, h, true);
      const mob = await ev<{
        railDisplay: string;
        tgHidden: boolean;
        tgInert: boolean;
        navInBottom: boolean;
        visLabels: number;
        minW: number;
        minH: number;
        activeId: string;
        ovX: number;
        tipPlacements: string[];
      }>(`
        const rail = document.getElementById('pane-rail');
        const tg = document.getElementById('imp-wb-rail-toggle');
        const bot = document.querySelector('[data-widget="workbench.bottombar"]');
        const nav = document.querySelector('[data-widget="workbench.nav"]');
        const rects = [...nav.querySelectorAll('button[data-slot-id]')].map((b) => b.getBoundingClientRect());
        return {
          railDisplay: getComputedStyle(rail).display,
          tgHidden: tg.hidden,
          tgInert: tg.inert,
          navInBottom: bot.contains(nav),
          visLabels: [...nav.querySelectorAll('[data-part="nav-label"]')].filter((e) => getComputedStyle(e).display !== 'none').length,
          minW: Math.min(...rects.map((r) => r.width)),
          minH: Math.min(...rects.map((r) => r.height)),
          activeId: document.activeElement?.id || '',
          ovX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          tipPlacements: [...nav.querySelectorAll(':scope > imp-tooltip')].map((t) => t.getAttribute('placement') || ''),
        };
      `);
      assert.equal(mob.railDisplay, 'none', `${w}x${h} hides #pane-rail`);
      assert.equal(mob.tgHidden && mob.tgInert, true, `${w}x${h} hides & inerts toggle`);
      assert.equal(mob.navInBottom, true, `${w}x${h} moves nav to bottombar`);
      assert.equal(mob.visLabels, 0, `${w}x${h} keeps icon-only bottom bar`);
      assert.ok(mob.minW >= 44 && mob.minH >= 44, `${w}x${h} min tap ${mob.minW}x${mob.minH}`);
      assert.equal(mob.activeId, 'imp-wb-nav-chat', `${w}x${h} preserves focus on active nav button`);
      assert.equal(mob.ovX, 0, `${w}x${h} overflow ${mob.ovX}`);
      assert.ok(mob.tipPlacements.every((p) => p === 'top'), `${w}x${h} top tooltips`);
      await shot(`mobile_${w}x${h}_dark.png`);
    }

    // Resize back to 1440x900: desktop collapsed preference & Chat focus preserved!
    await setVp(1440, 900, false);
    const backDesk = await ev<{ exp: string; activeId: string }>(`
      return { exp: document.getElementById('pane-rail').dataset.expanded || '', activeId: document.activeElement?.id || '' };
    `);
    assert.deepEqual(backDesk, { exp: 'false', activeId: 'imp-wb-nav-chat' });

    // Re-expand desktop and verify 1024x768 expanded (with >=100px omnibox flanks for floating omnibox) & 1023x768 boundary.
    await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.nav.toggle_rail', { expanded: true });`);
    await setVp(1024, 768, false);
    const at1024 = await ev<{ exp: string; railW: number; ovX: number; leftFlank: number; rightFlank: number }>(`
      const r = document.getElementById('pane-rail').getBoundingClientRect();
      const vr = document.getElementById('views').getBoundingClientRect();
      const br = document.querySelector('imp-omnibox [data-part="bar"]').getBoundingClientRect();
      return {
        exp: document.getElementById('pane-rail').dataset.expanded || '',
        railW: Math.round(r.width),
        ovX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        leftFlank: Math.round(br.left - vr.left),
        rightFlank: Math.round(vr.right - br.right),
      };
    `);
    assert.equal(at1024.exp, 'true');
    assert.equal(at1024.railW, 192);
    assert.equal(at1024.ovX, 0);
    assert.ok(at1024.leftFlank >= 100 && at1024.rightFlank >= 100, `1024x768 omnibox flanks ${at1024.leftFlank}/${at1024.rightFlank}`);
    assert.equal(await ev<number>(`return document.querySelectorAll('#pane-rail imp-tooltip:popover-open').length;`), 0, '1024x768 no lingering tooltip popover after expand');
    await shot('expanded_1024x768_dark.png');

    // Reset tablet session override and confirm 1023 -> compact, 1024 -> expanded.
    await setVp(1023, 768, false);
    await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.nav.toggle_rail', { expanded: false });`);
    assert.equal(await ev<string>(`return document.getElementById('pane-rail').dataset.expanded || '';`), 'false');
    await setVp(1024, 768, false);
    assert.equal(await ev<string>(`return document.getElementById('pane-rail').dataset.expanded || '';`), 'true');

    // Split-pane headroom at 1280x800 and 1440x900 with rail expanded (Chat+Thread, Tasks+Detail, Agents+Detail).
    for (const [w, h] of [[1280, 800], [1440, 900]] as const) {
      await setVp(w, h, false);
      await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: ${JSON.stringify(msgId)} });`);
      await waitFor(`Boolean(document.querySelector('#pane-chat-detail .swarm-thread[data-open="true"] article[data-message-id]'))`, `chat+thread ${w}`);
      const chatSp = await ev<{ fw: number; tw: number; sideBySide: boolean; drawer: string; ovX: number }>(`
        const f = document.getElementById('pane-chat').getBoundingClientRect();
        const t = document.getElementById('pane-chat-detail').getBoundingClientRect();
        return {
          fw: f.width, tw: t.width,
          sideBySide: t.left >= f.right - 1,
          drawer: document.getElementById('chat').dataset.drawerDetail || '',
          ovX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        };
      `);
      assert.ok(chatSp.fw >= 360 && chatSp.tw >= 300 && chatSp.sideBySide && chatSp.drawer === 'false' && chatSp.ovX === 0, `chat+thread ${w}x${h}: ${JSON.stringify(chatSp)}`);
      if (w === 1280) await shot('split_chat_thread_1280x800_dark.png');

      await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'tasks', tab: 'pipeline', task: ${JSON.stringify(taskId)} });`);
      await waitFor(`Boolean(document.querySelector('#pane-tasks-detail .imp-tasks-detail-title'))`, `tasks+detail ${w}`);
      const taskSp = await ev<{ lw: number; dw: number; sideBySide: boolean; drawer: string; ovX: number }>(`
        const l = document.getElementById('pane-tasks').getBoundingClientRect();
        const d = document.getElementById('pane-tasks-detail').getBoundingClientRect();
        return {
          lw: l.width, dw: d.width,
          sideBySide: d.left >= l.right - 1,
          drawer: document.getElementById('tasks').dataset.drawerDetail || '',
          ovX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        };
      `);
      assert.ok(taskSp.lw >= 340 && taskSp.dw >= 320 && taskSp.sideBySide && taskSp.drawer === 'false' && taskSp.ovX === 0, `tasks+detail ${w}x${h}: ${JSON.stringify(taskSp)}`);
      if (w === 1280) await shot('split_tasks_detail_1280x800_dark.png');

      await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'agents', agent: 'alpha' });`);
      await waitFor(`Boolean(document.querySelector('#agents .swarm-agent-detail:not([hidden]), #pane-agents-detail:not([hidden])'))`, `agents+detail ${w}`);
      const agentSp = await ev<{ ovX: number; hasSplit: boolean; sideBySide: boolean }>(`
        const lp = document.getElementById('pane-agents');
        const dp = document.getElementById('pane-agents-detail');
        const hasSplit = Boolean(lp && dp && !dp.hidden);
        const sideBySide = !hasSplit || (dp.getBoundingClientRect().left >= lp.getBoundingClientRect().right - 1 && dp.getBoundingClientRect().width >= 300);
        return { ovX: document.documentElement.scrollWidth - document.documentElement.clientWidth, hasSplit, sideBySide };
      `);
      assert.equal(agentSp.ovX, 0, `agents+detail ${w}x${h} overflow`);
      assert.equal(agentSp.sideBySide, true, `agents+detail ${w}x${h} sideBySide`);
    }

    // 4 themes x light/dark x contrast normal/more: WCAG AA >= 4.5:1 on nav labels & 0px overflow.
    await setVp(1440, 900, false);
    await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: '' });`);
    for (const theme of ['default', 'warm-paper', 'terminal', 'terminal-one-dark'] as const) {
      for (const scheme of ['light', 'dark'] as const) {
        for (const contrast of ['normal', 'more'] as const) {
          const res = await ev<{ activeRatio: number; mutedRatio: number; toggleRatio: number; bgLum: number; colorScheme: string; borderW: number; ovX: number }>(`
            const { setTheme } = await import('@imp/theme');
            setTheme({ theme: ${JSON.stringify(theme)}, scheme: ${JSON.stringify(scheme)}, contrast: ${JSON.stringify(contrast)} }, { persist: false });
            await new Promise((ok) => requestAnimationFrame(() => requestAnimationFrame(ok)));
            const r = document.documentElement;
            const cv = document.createElement('canvas'); cv.width = 1; cv.height = 1;
            const ctx = cv.getContext('2d');
            const lum = (layers) => {
              ctx.clearRect(0, 0, 1, 1);
              for (const c of layers) { ctx.fillStyle = c; ctx.fillRect(0, 0, 1, 1); }
              const d = ctx.getImageData(0, 0, 1, 1).data;
              const ch = [d[0], d[1], d[2]].map((v) => { const s = v / 255; return s <= 0.04045 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4); });
              return 0.2126 * ch[0] + 0.7152 * ch[1] + 0.0722 * ch[2];
            };
            const cr = (fg, bgLayers) => { const a = lum([fg]), b = lum(bgLayers); return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05); };
            const rail = document.getElementById('pane-rail');
            const rBg = getComputedStyle(rail).backgroundColor;
            const actBtn = document.getElementById('imp-wb-nav-chat');
            const actLb = actBtn.querySelector('[data-part="nav-label"]');
            const mutLb = document.querySelector('#imp-wb-btn-settings [data-part="nav-label"]');
            const tgIc = document.querySelector('#imp-wb-rail-toggle imp-icon');
            return {
              activeRatio: cr(getComputedStyle(actLb).color, [rBg, getComputedStyle(actBtn).backgroundColor]),
              mutedRatio: cr(getComputedStyle(mutLb).color, [rBg]),
              toggleRatio: cr(getComputedStyle(tgIc).color, [rBg]),
              bgLum: lum([rBg]),
              colorScheme: getComputedStyle(r).colorScheme,
              borderW: parseFloat(getComputedStyle(rail).borderInlineEndWidth) || 0,
              ovX: r.scrollWidth - r.clientWidth,
            };
          `);
          const tag = `${theme}/${scheme}/${contrast}`;
          assert.equal(res.colorScheme, scheme, `${tag} applied color-scheme`);
          assert.ok(scheme === 'light' ? res.bgLum > 0.5 : res.bgLum < 0.2, `${tag} unexpected rail bgLum=${res.bgLum.toFixed(3)}`);
          assert.ok(res.activeRatio >= 4.5, `${tag} active label contrast ${res.activeRatio.toFixed(2)} < 4.5`);
          assert.ok(res.mutedRatio >= 4.5, `${tag} muted label contrast ${res.mutedRatio.toFixed(2)} < 4.5`);
          assert.ok(res.toggleRatio >= 4.5, `${tag} toggle icon contrast ${res.toggleRatio.toFixed(2)} < 4.5`);
          assert.ok(res.borderW >= 1, `${tag} borderW=${res.borderW}`);
          assert.equal(res.ovX, 0, `${tag} overflow=${res.ovX}`);
          if (theme === 'default' && scheme === 'light' && contrast === 'normal') await shot('expanded_1440x900_default_light.png');
          if (theme === 'default' && scheme === 'light' && contrast === 'more') await shot('expanded_1440x900_default_light_more.png');
          if (theme === 'warm-paper' && scheme === 'light' && contrast === 'normal') await shot('expanded_1440x900_warm_paper_light.png');
        }
      }
    }

    // prefers-reduced-motion: reduce -> 0s transitions; RTL mirrors expanded rail & label alignment.
    await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'reduce' }] });
    const rmRtl = await ev<{ durs: string[]; railOnRight: boolean; iconRightOfLabel: boolean; ovX: number }>(`
      const { setTheme } = await import('@imp/theme');
      setTheme({ theme: 'default', scheme: 'light', contrast: 'normal' }, { persist: false });
      const r = document.documentElement;
      r.dir = 'rtl';
      await new Promise((ok) => requestAnimationFrame(ok));
      const rail = document.getElementById('pane-rail');
      const views = document.getElementById('views');
      const btn = document.getElementById('imp-wb-nav-chat');
      const lb = btn.querySelector('[data-part="nav-label"]');
      const ic = btn.querySelector('.imp-wb-icon-wrap');
      const tg = document.getElementById('imp-wb-rail-toggle');
      const durs = [rail, btn, lb, tg].map((el) => getComputedStyle(el).transitionDuration);
      const out = {
        durs,
        railOnRight: rail.getBoundingClientRect().left >= views.getBoundingClientRect().right - 1,
        iconRightOfLabel: ic.getBoundingClientRect().left > lb.getBoundingClientRect().right,
        ovX: r.scrollWidth - r.clientWidth,
      };
      r.removeAttribute('dir');
      return out;
    `);
    await cdp.send('Emulation.setEmulatedMedia', { features: [] });
    assert.ok(rmRtl.durs.every((s) => s.split(',').every((d) => parseFloat(d.trim()) === 0)), `non-zero reduced-motion durations: ${JSON.stringify(rmRtl.durs)}`);
    assert.equal(rmRtl.railOnRight, true, 'RTL places expanded rail on physical right');
    assert.equal(rmRtl.iconRightOfLabel, true, 'RTL places icon inline-start (right) of label');
    assert.equal(rmRtl.ovX, 0, `RTL overflow ${rmRtl.ovX}`);

    assert.deepEqual(errors, [], `unexpected runtime/HTTP errors: ${errors.join(' | ')}`);
  });

  it('4. skips redundant nav MutationObserver tabIndex/attr writes on widget heartbeats & avoids root :has() in bottombar.css (task-6760)', async () => {
    await setVp(1440, 900, false);
    await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.nav.toggle_rail', { expanded: true });`);

    const desktop = await ev<{
      bottombarSheetFound: boolean;
      hasSelectors: string[];
      hasRailAttr: boolean;
      botGridCol: string;
      botGridRowStart: string;
      tabIndexSets: number;
      attrMutations: number;
      tipResuppressed: boolean;
      rovingMovedOnDisable: boolean;
      kbRailAttr: string;
      kbRailPadEnd: number;
      kbRestoredAttr: string;
    }>(`
      const hasSelectors = [];
      let bottombarSheetFound = false;
      const walk = (rules) => {
        for (const r of rules) {
          const sel = r.selectorText || '';
          if (sel.includes('#pane-rail') || sel.includes('#pane-bottombar')) {
            bottombarSheetFound = true;
            if (sel.includes(':has(')) hasSelectors.push(sel);
          }
          if (r.cssRules) walk(r.cssRules);
        }
      };
      for (const sh of [...document.styleSheets, ...(document.adoptedStyleSheets || [])]) {
        try { walk(sh.cssRules); } catch { /* ignore cross-origin */ }
      }

      const shell = document.getElementById('shell');
      const rail = document.getElementById('pane-rail');
      const bot = document.getElementById('pane-bottombar');
      const botCs = getComputedStyle(bot);
      const hasRailAttr = shell.hasAttribute('data-has-rail-start');
      const botGridCol = botCs.gridColumnStart + ' / ' + botCs.gridColumnEnd;
      const botGridRowStart = botCs.gridRowStart;

      // Simulate 20 SSE heartbeat DOM updates (text, span, svg) inside mounted nav-widget slots.
      const nav = document.querySelector('[data-widget="workbench.nav"]');
      const petBtn = nav.querySelector('button[data-slot-id="agents"][data-nav-widget="swarm.agents_pet"]');
      const quotaBtn = nav.querySelector('button[data-slot-id="quota"][data-nav-widget="models.quota_pill"]');
      const desc = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'tabIndex');
      let tabIndexSets = 0;
      Object.defineProperty(HTMLElement.prototype, 'tabIndex', {
        configurable: true,
        enumerable: desc.enumerable,
        get() { return desc.get.call(this); },
        set(v) { tabIndexSets++; return desc.set.call(this, v); },
      });
      let attrMutations = 0;
      const mo = new MutationObserver((recs) => { attrMutations += recs.length; });
      for (const b of nav.querySelectorAll('button')) {
        mo.observe(b, { attributes: true, attributeFilter: ['tabindex', 'data-active', 'aria-current', 'inert'] });
      }
      const scratchA = document.createElement('span');
      const scratchB = document.createElement('span');
      petBtn.append(scratchA);
      quotaBtn.append(scratchB);
      try {
        for (let i = 0; i < 20; i++) {
          const sp = document.createElement('span');
          sp.textContent = 'hb-' + i;
          scratchA.replaceChildren(sp);
          const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
          const p = document.createElementNS('http://www.w3.org/2000/svg', 'path');
          svg.append(p);
          scratchB.replaceChildren(svg);
          await Promise.resolve();
        }
        await new Promise((r) => requestAnimationFrame(r));
      } finally {
        scratchA.remove();
        scratchB.remove();
        await Promise.resolve();
        mo.disconnect();
        Object.defineProperty(HTMLElement.prototype, 'tabIndex', desc);
      }

      // Real chrome mutation 1: removing disabled from a widget tooltip while expanded re-suppresses it.
      const widgetTip = quotaBtn.parentElement.querySelector('imp-tooltip') ?? petBtn.parentElement.querySelector('imp-tooltip');
      let tipResuppressed = false;
      if (widgetTip) {
        widgetTip.removeAttribute('disabled');
        await new Promise((r) => requestAnimationFrame(r));
        tipResuppressed = widgetTip.getAttribute('disabled') !== null;
      }

      // Real chrome mutation 2: disabling the focused widget button moves roving tabindex="0" elsewhere.
      petBtn.focus();
      const prevDisabled = petBtn.disabled;
      petBtn.disabled = true;
      await new Promise((r) => requestAnimationFrame(r));
      const rovingMovedOnDisable =
        petBtn.getAttribute('tabindex') === '-1' &&
        Boolean(nav.querySelector('button[tabindex="0"]:not(:disabled)'));
      petBtn.disabled = prevDisabled;
      await new Promise((r) => requestAnimationFrame(r));

      // Virtual keyboard open mirrors data-kb-open onto #pane-rail without root :has().
      const root = document.documentElement;
      root.style.setProperty('--imp-inset-kb', '280px');
      window.dispatchEvent(new Event('resize'));
      await new Promise((r) => setTimeout(r, 60));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const kbRailAttr = rail.dataset.kbOpen ?? '';
      const kbRailPadEnd = parseFloat(getComputedStyle(rail).paddingBlockEnd);
      root.style.removeProperty('--imp-inset-kb');
      window.dispatchEvent(new Event('resize'));
      await new Promise((r) => setTimeout(r, 60));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const kbRestoredAttr = rail.dataset.kbOpen ?? '';

      return {
        bottombarSheetFound, hasSelectors, hasRailAttr, botGridCol, botGridRowStart,
        tabIndexSets, attrMutations, tipResuppressed, rovingMovedOnDisable,
        kbRailAttr, kbRailPadEnd, kbRestoredAttr,
      };
    `);
    assert.equal(desktop.bottombarSheetFound, true, 'bottombar.css loaded');
    assert.deepEqual(desktop.hasSelectors, [], 'bottombar.css must contain zero :has() selectors');
    assert.equal(desktop.hasRailAttr, true, '#shell carries data-has-rail-start on desktop');
    assert.equal(desktop.botGridCol, '2 / -1');
    assert.equal(desktop.botGridRowStart, '2');
    assert.equal(desktop.tabIndexSets, 0, 'heartbeat childList mutations must trigger zero tabIndex setter calls');
    assert.equal(desktop.attrMutations, 0, 'heartbeat childList mutations must trigger zero nav button attribute writes');
    assert.equal(desktop.tipResuppressed, true, 'expanded rail still re-suppresses widget tooltip when disabled is cleared');
    assert.equal(desktop.rovingMovedOnDisable, true, 'disabling active widget button still advances roving tabindex');
    assert.equal(desktop.kbRailAttr, 'true');
    assert.equal(desktop.kbRailPadEnd, 0);
    assert.equal(desktop.kbRestoredAttr, 'false');

    await setVp(443, 862, true);
    const phone = await ev<{ hasRailAttr: boolean; railHidden: boolean }>(`
      return {
        hasRailAttr: document.getElementById('shell').hasAttribute('data-has-rail-start'),
        railHidden: Boolean(document.getElementById('pane-rail').hidden),
      };
    `);
    assert.deepEqual(phone, { hasRailAttr: false, railHidden: true }, 'phone viewport clears data-has-rail-start');
    assert.deepEqual(errors, [], `unexpected runtime/HTTP errors: ${errors.join(' | ')}`);
  });

  it('5. extends #pane-rail full-height beside #pane-topbar with pinned top hamburger across 6 viewports, LTR/RTL, safe-area, scroll, F6 & forced-colors (task-372)', async () => {
    // Chat renders the `Chat > main` channel tail only when visibleCount > 1 (mentions.ts);
    // swarm_direct /api/channels reads `plugin_channel` / `user_channel` nodes.
    await dsCommit(baseUrl, [{
      PutNode: {
        id: 'channel:imp::flywheel',
        tags: ['plugin_channel'],
        body: { plugin: 'flywheel', label: 'imp::flywheel', description: 'Flywheel', enabled: true, visible: true, show_in_chat: true },
      },
    }]);
    await dsSeedReply(baseUrl, { body: 'Secondary channel seed for breadcrumb check', channel: 'imp::flywheel' });
    await setVp(1440, 900, false);
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    await waitNavReady();
    await waitFor(
      `Boolean(document.querySelector('#pane-topbar [data-part="breadcrumb-current"]')?.textContent?.trim() === 'main')`,
      'Chat > main breadcrumb rendered',
    );

    const probeGeo = () => ev<{
      vw: number; vh: number; ovX: number; tbOvX: number;
      hasRailAttr: boolean; railHidden: boolean; railInert: boolean; railDisplay: string;
      railGridRow: string; railBorderEndW: number; railBorderEndStyle: string;
      railPadTop: number; railPadBottom: number; railPadLeft: number; railPadRight: number;
      rail: { l: number; r: number; t: number; b: number; w: number };
      tb: { l: number; r: number; t: number; b: number; h: number };
      tbGridCol: string; tbPadStart: number; tbPadLeft: number; tbPadRight: number; tbPadTop: number;
      views: { l: number; r: number; t: number; b: number };
      bb: { l: number; r: number; t: number; b: number };
      row3Px: number;
      hdrBorderBottomW: number;
      tgHidden: boolean; tgInert: boolean;
      tg: { l: number; r: number; t: number; b: number; w: number; h: number };
      tgIcon: { name: string; paths: number; flipRtl: boolean; transform: string; cx: number; cy: number };
      firstNav: { t: number; cx: number };
      back: {
        inTopbar: boolean; inNav: boolean;
        l: number; r: number; t: number; b: number; w: number; h: number;
        cy: number; flipRtl: boolean; iconTransform: string; svgTransform: string;
      };
      crumb: { l: number; r: number };
      navTop: number;
      crumbCy: number;
      safe: { l: number; r: number; t: number; b: number };
      insets: { top: number; bottom: number; start: number; end: number };
      shellTop: number; shellStart: number;
    }>(`
      const sh = document.getElementById('shell');
      sh.measure();
      const rail = document.getElementById('pane-rail');
      const tb = document.getElementById('pane-topbar');
      const bb = document.getElementById('pane-bottombar');
      const views = document.getElementById('views');
      const hdr = rail.querySelector('.imp-wb-rail-header');
      const nav = document.getElementById('imp-wb-nav');
      const tg = document.getElementById('imp-wb-rail-toggle');
      const tic = tg.querySelector('imp-icon');
      const svg = tic.querySelector('svg');
      const firstNav = nav.querySelector('button[data-slot-id]');
      const fic = firstNav.querySelector('.imp-wb-icon-wrap, .swarm-agents-pet-wrap, [data-part="dial-stage"], imp-icon').getBoundingClientRect();
      const back = document.getElementById('imp-wb-btn-back');
      const bkr = back.getBoundingClientRect();
      const bicEl = back.querySelector('imp-icon');
      const bic = bicEl.getBoundingClientRect();
      const bsvg = bicEl.querySelector('svg');
      const crumbNav = tb.querySelector('nav[aria-label="Breadcrumb"]').getBoundingClientRect();
      const crumb = tb.querySelector('.imp-wb-breadcrumb-list').getBoundingClientRect();
      const rcs = getComputedStyle(rail), tcs = getComputedStyle(tb), scs = getComputedStyle(sh);
      const rr = rail.getBoundingClientRect(), tr = tb.getBoundingClientRect();
      const vr = views.getBoundingClientRect(), br = bb.getBoundingClientRect();
      const tgr = tg.getBoundingClientRect(), ticr = tic.getBoundingClientRect();
      const rows = scs.gridTemplateRows.trim().split(/\\s+/).map((x) => parseFloat(x) || 0);
      const sw = sh.safeWorkRect.peek(), ins = sh.reservedInsets.peek();
      return {
        vw: window.innerWidth, vh: window.innerHeight,
        ovX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        tbOvX: tb.scrollWidth - tb.clientWidth,
        hasRailAttr: sh.hasAttribute('data-has-rail-start'),
        railHidden: rail.hidden, railInert: rail.inert, railDisplay: rcs.display,
        railGridRow: rcs.gridRowStart + ' / ' + rcs.gridRowEnd,
        railBorderEndW: parseFloat(rcs.borderInlineEndWidth) || 0,
        railBorderEndStyle: rcs.borderInlineEndStyle,
        railPadTop: parseFloat(rcs.paddingTop) || 0,
        railPadBottom: parseFloat(rcs.paddingBottom) || 0,
        railPadLeft: parseFloat(rcs.paddingLeft) || 0,
        railPadRight: parseFloat(rcs.paddingRight) || 0,
        rail: { l: rr.left, r: rr.right, t: rr.top, b: rr.bottom, w: rr.width },
        tb: { l: tr.left, r: tr.right, t: tr.top, b: tr.bottom, h: tr.height },
        tbGridCol: tcs.gridColumnStart + ' / ' + tcs.gridColumnEnd,
        tbPadStart: parseFloat(tcs.paddingInlineStart) || 0,
        tbPadLeft: parseFloat(tcs.paddingLeft) || 0,
        tbPadRight: parseFloat(tcs.paddingRight) || 0,
        tbPadTop: parseFloat(tcs.paddingTop) || 0,
        views: { l: vr.left, r: vr.right, t: vr.top, b: vr.bottom },
        bb: { l: br.left, r: br.right, t: br.top, b: br.bottom },
        row3Px: rows[2] ?? -1,
        hdrBorderBottomW: hdr ? (parseFloat(getComputedStyle(hdr).borderBlockEndWidth) || 0) : -1,
        tgHidden: tg.hidden, tgInert: tg.inert,
        tg: { l: tgr.left, r: tgr.right, t: tgr.top, b: tgr.bottom, w: tgr.width, h: tgr.height },
        tgIcon: {
          name: tic.getAttribute('name') || '',
          paths: tic.querySelectorAll('svg path').length,
          flipRtl: tic.hasAttribute('data-flip-rtl'),
          transform: svg ? getComputedStyle(svg).transform : 'missing',
          cx: ticr.left + ticr.width / 2,
          cy: ticr.top + ticr.height / 2,
        },
        firstNav: { t: firstNav.getBoundingClientRect().top, cx: fic.left + fic.width / 2 },
        back: {
          inTopbar: tb.contains(back),
          inNav: nav.contains(back) || rail.contains(back) || bb.contains(back),
          l: bkr.left, r: bkr.right, t: bkr.top, b: bkr.bottom, w: bkr.width, h: bkr.height,
          cy: bic.top + bic.height / 2,
          flipRtl: bicEl.hasAttribute('data-flip-rtl'),
          iconTransform: getComputedStyle(bicEl).transform,
          svgTransform: bsvg ? getComputedStyle(bsvg).transform : 'missing',
        },
        crumb: { l: crumbNav.left, r: crumbNav.right },
        navTop: nav.getBoundingClientRect().top,
        crumbCy: crumb.top + crumb.height / 2,
        safe: { l: sw.left, r: sw.right, t: sw.top, b: sw.bottom },
        insets: { top: ins.top, bottom: ins.bottom, start: ins.start, end: ins.end },
        shellTop: parseFloat(scs.getPropertyValue('--_shell-top')) || 0,
        shellStart: parseFloat(scs.getPropertyValue('--_shell-start')) || 0,
      };
    `);

    const matrix: ReadonlyArray<readonly [number, number, boolean]> = [
      [375, 812, true],
      [443, 862, true],
      [600, 800, true],
      [768, 1024, true],
      [1024, 768, false],
      [1440, 900, false],
    ];
    for (const [w, h, mobile] of matrix) {
      await setVp(w, h, mobile);
      for (const dir of ['ltr', 'rtl'] as const) {
        await ev(`
          if (${JSON.stringify(dir)} === 'rtl') document.documentElement.dir = 'rtl';
          else document.documentElement.removeAttribute('dir');
          await new Promise((r) => requestAnimationFrame(r));
        `);
        if (w < 600) {
          const g = await probeGeo();
          const tag = `${w}x${h} ${dir} mobile`;
          assert.equal(g.ovX, 0, `${tag}: doc overflow ${g.ovX}`);
          assert.ok(g.tbOvX <= 0, `${tag}: topbar overflow ${g.tbOvX}`);
          assert.equal(g.hasRailAttr, false, tag);
          assert.equal(g.railHidden && g.railInert && g.railDisplay === 'none', true, `${tag}: rail hidden+inert`);
          assert.equal(g.tgHidden && g.tgInert, true, `${tag}: hamburger hidden+inert`);
          assert.equal(g.tb.l, 0, `${tag}: topbar.left === 0`);
          assert.equal(g.tb.r, w, `${tag}: topbar.right === innerWidth`);
          assert.equal(g.insets.start, 0, `${tag}: reservedInsets.start === 0`);
          assert.equal(g.shellStart, 0, `${tag}: --_shell-start === 0`);
          assert.equal(g.safe.t, Math.ceil(g.tb.b), `${tag}: safeWorkRect.top`);
          assert.equal(g.safe.l, 0, `${tag}: safeWorkRect.left`);
          assert.equal(g.safe.r, w, `${tag}: safeWorkRect.right`);
          assert.equal(g.back.inTopbar && !g.back.inNav, true, `${tag}: Back in topbar only`);
          assert.ok(g.back.w >= 44 && g.back.h >= 44, `${tag}: Back hit ${g.back.w}x${g.back.h} >= 44`);
          assert.ok(Math.abs(g.back.cy - g.crumbCy) <= 0.5, `${tag}: Back cy ${g.back.cy} vs crumb cy ${g.crumbCy}`);
          assert.equal(g.back.flipRtl, true, `${tag}: Back arrow carries data-flip-rtl`);
          assert.equal(g.back.iconTransform, 'none', `${tag}: no double RTL flip on imp-icon`);
          assert.equal(g.back.svgTransform, dir === 'rtl' ? 'matrix(-1, 0, 0, 1, 0, 0)' : 'none', `${tag}: Back svg RTL mirror`);
          if (dir === 'ltr') {
            assert.ok(g.back.l >= g.tb.l && g.back.r <= g.crumb.l, `${tag}: Back (${g.back.l}..${g.back.r}) left of crumb (${g.crumb.l})`);
          } else {
            assert.ok(g.back.r <= g.tb.r && g.back.l >= g.crumb.r, `${tag}: RTL Back (${g.back.l}..${g.back.r}) right of crumb (${g.crumb.r})`);
          }
          continue;
        }
        let prevIcon: { cx: number; cy: number } | null = null;
        for (const expanded of [false, true] as const) {
          await ev(`
            await window.__impWorkbench.dispatcher.dispatch('workbench.nav.toggle_rail', { expanded: ${expanded} });
            await new Promise((r) => requestAnimationFrame(r));
          `);
          const g = await probeGeo();
          const tag = `${w}x${h} ${dir} exp=${expanded}`;
          assert.equal(g.ovX, 0, `${tag}: doc overflow ${g.ovX}`);
          assert.ok(g.tbOvX <= 0, `${tag}: topbar overflow ${g.tbOvX}`);
          assert.equal(g.hasRailAttr, true, tag);
          assert.equal(g.railHidden, false, tag);
          assert.equal(g.tgHidden || g.tgInert, false, tag);
          assert.equal(g.railGridRow, '1 / 4', `${tag}: rail grid-row`);
          assert.equal(g.rail.t, 0, `${tag}: rail.top === 0`);
          assert.equal(g.rail.b, h, `${tag}: rail.bottom === innerHeight`);
          assert.equal(g.railBorderEndStyle, 'solid', tag);
          assert.ok(g.railBorderEndW >= 1, `${tag}: rail border-inline-end ${g.railBorderEndW}`);
          assert.equal(g.hdrBorderBottomW, 0, `${tag}: no border across rail header`);
          assert.equal(g.tbGridCol, '2 / -1', `${tag}: topbar grid-column`);
          assert.equal(g.tbPadStart, 0, `${tag}: topbar padding-inline-start === 0`);
          assert.equal(g.tb.t, 0, `${tag}: topbar.top === 0`);
          if (dir === 'ltr') {
            assert.equal(g.rail.l, 0, `${tag}: rail.left === 0`);
            assert.ok(Math.abs(g.tb.l - g.rail.r) <= 0.5, `${tag}: topbar.left ${g.tb.l} === rail.right ${g.rail.r}`);
            assert.equal(g.tb.r, w, `${tag}: topbar.right === innerWidth`);
            assert.equal(g.safe.l, Math.ceil(g.rail.r), `${tag}: safeWorkRect.left`);
            assert.equal(g.safe.r, w, `${tag}: safeWorkRect.right`);
          } else {
            assert.equal(g.rail.r, w, `${tag}: RTL rail.right === innerWidth`);
            assert.ok(Math.abs(g.tb.r - g.rail.l) <= 0.5, `${tag}: RTL topbar.right ${g.tb.r} === rail.left ${g.rail.l}`);
            assert.equal(g.tb.l, 0, `${tag}: RTL topbar.left === 0`);
            assert.equal(g.safe.l, 0, `${tag}: RTL safeWorkRect.left`);
            assert.equal(g.safe.r, w - Math.ceil(w - g.rail.l), `${tag}: RTL safeWorkRect.right`);
          }
          if (w > 768) {
            assert.equal(g.row3Px, 0, `${tag}: empty row 3 stays 0px under grid-row: 1 / 4`);
            assert.ok(Math.abs(g.views.b - h) <= 1, `${tag}: views.bottom ${g.views.b} === ${h}`);
          } else {
            assert.ok(Math.abs(g.views.b - g.bb.t) <= 1, `${tag}: docked views.bottom ${g.views.b} === bb.top ${g.bb.t}`);
          }
          assert.equal(g.insets.top, Math.ceil(g.tb.b), `${tag}: reservedInsets.top`);
          assert.equal(g.insets.start, Math.ceil(g.rail.w), `${tag}: reservedInsets.start`);
          assert.equal(g.shellTop, Math.ceil(g.tb.b), `${tag}: --_shell-top`);
          assert.equal(g.shellStart, Math.ceil(g.rail.w), `${tag}: --_shell-start`);
          assert.equal(g.safe.t, Math.ceil(g.tb.b), `${tag}: safeWorkRect.top`);
          assert.equal(g.tgIcon.name, 'menu', tag);
          assert.equal(g.tgIcon.paths, 3, tag);
          assert.equal(g.tgIcon.flipRtl, false, `${tag}: menu must not carry data-flip-rtl`);
          assert.equal(g.tgIcon.transform, 'none', `${tag}: menu svg must not flip`);
          assert.ok(g.tg.b <= g.navTop && g.tg.b < g.firstNav.t, `${tag}: hamburger above nav & first view`);
          assert.ok(Math.abs(g.tgIcon.cx - g.firstNav.cx) <= 0.5, `${tag}: tg cx ${g.tgIcon.cx} vs firstNav cx ${g.firstNav.cx}`);
          assert.ok(Math.abs(g.tgIcon.cy - g.crumbCy) <= 0.5, `${tag}: tg cy ${g.tgIcon.cy} vs crumb cy ${g.crumbCy}`);
          assert.equal(g.back.inTopbar && !g.back.inNav, true, `${tag}: Back in topbar only`);
          assert.ok(Math.abs(g.back.cy - g.crumbCy) <= 0.5, `${tag}: Back cy ${g.back.cy} vs crumb cy ${g.crumbCy}`);
          assert.ok(Math.abs(g.back.cy - g.tgIcon.cy) <= 0.5, `${tag}: Back cy ${g.back.cy} vs tg cy ${g.tgIcon.cy}`);
          assert.equal(g.back.iconTransform, 'none', `${tag}: no double RTL flip on imp-icon`);
          assert.equal(g.back.svgTransform, dir === 'rtl' ? 'matrix(-1, 0, 0, 1, 0, 0)' : 'none', `${tag}: Back svg RTL mirror`);
          if (dir === 'ltr') {
            assert.ok(g.back.l >= g.tb.l && g.back.r <= g.crumb.l, `${tag}: Back (${g.back.l}..${g.back.r}) left of crumb (${g.crumb.l})`);
          } else {
            assert.ok(g.back.r <= g.tb.r && g.back.l >= g.crumb.r, `${tag}: RTL Back (${g.back.l}..${g.back.r}) right of crumb (${g.crumb.r})`);
          }
          const minHit = mobile ? 44 : 32;
          assert.ok(g.tg.w >= minHit && g.tg.h >= minHit, `${tag}: hit target ${g.tg.w}x${g.tg.h} >= ${minHit}`);
          assert.ok(g.back.w >= minHit && g.back.h >= minHit, `${tag}: Back hit target ${g.back.w}x${g.back.h} >= ${minHit}`);
          if (prevIcon) {
            assert.equal(g.tgIcon.cx, prevIcon.cx, `${tag}: 0px inline shift across toggle`);
            assert.equal(g.tgIcon.cy, prevIcon.cy, `${tag}: 0px block shift across toggle`);
          }
          prevIcon = { cx: g.tgIcon.cx, cy: g.tgIcon.cy };
          if (w === 1440 && dir === 'ltr' && expanded) await shot('t372_1440x900_expanded_ltr_dark.png');
          if (w === 1440 && dir === 'ltr' && !expanded) await shot('t372_1440x900_collapsed_ltr_dark.png');
          if (w === 1440 && dir === 'rtl' && expanded) await shot('t372_1440x900_expanded_rtl_dark.png');
          if (w === 600 && dir === 'ltr' && expanded) await shot('t372_600x800_expanded_ltr_dark.png');
        }
      }
    }
    await ev(`document.documentElement.removeAttribute('dir');`);

    // Fine-pointer 600x800 and 1023x768 also stay y-centered with topbar breadcrumb row.
    for (const [w, h] of [[600, 800], [1023, 768]] as const) {
      await setVp(w, h, false);
      const g = await probeGeo();
      assert.ok(Math.abs(g.tgIcon.cx - g.firstNav.cx) <= 0.5, `${w}x${h} fine: cx ${g.tgIcon.cx} vs ${g.firstNav.cx}`);
      assert.ok(Math.abs(g.tgIcon.cy - g.crumbCy) <= 0.5, `${w}x${h} fine: cy ${g.tgIcon.cy} vs ${g.crumbCy}`);
      assert.ok(Math.abs(g.back.cy - g.tgIcon.cy) <= 0.5, `${w}x${h} fine: back cy ${g.back.cy} vs tg cy ${g.tgIcon.cy}`);
      assert.ok(g.tg.w >= 32 && g.tg.h >= 32, `${w}x${h} fine: hit ${g.tg.w}x${g.tg.h}`);
    }

    // Safe-area insets (top/bottom/left/right) + data-kb-open drop on rail & full-width mobile topbar.
    await setVp(1024, 768, false);
    await ev(`
      const s = document.documentElement.style;
      s.setProperty('--imp-inset-top', '28px');
      s.setProperty('--imp-inset-bottom', '34px');
      s.setProperty('--imp-inset-left', '40px');
      s.setProperty('--imp-inset-right', '16px');
      await new Promise((r) => requestAnimationFrame(r));
    `);
    const saLtr = await probeGeo();
    assert.deepEqual([saLtr.railPadTop, saLtr.railPadBottom, saLtr.railPadLeft], [28, 34, 40]);
    assert.deepEqual([saLtr.tbPadTop, saLtr.tbPadLeft, saLtr.tbPadRight], [28, 0, 16], 'no double --_inset-s on topbar');
    assert.ok(saLtr.tg.t >= 28 && Math.abs(saLtr.tgIcon.cy - saLtr.crumbCy) <= 0.5, 'safe-area top keeps hamburger aligned with breadcrumb');
    await ev(`document.documentElement.dir = 'rtl'; await new Promise((r) => requestAnimationFrame(r));`);
    const saRtl = await probeGeo();
    assert.deepEqual([saRtl.railPadTop, saRtl.railPadBottom, saRtl.railPadRight], [28, 34, 16]);
    assert.deepEqual([saRtl.tbPadTop, saRtl.tbPadRight, saRtl.tbPadLeft], [28, 0, 40], 'RTL: no double --_inset-s on topbar');
    assert.equal(saRtl.tb.l, 0);
    assert.ok(Math.abs(saRtl.tb.r - saRtl.rail.l) <= 0.5, 'RTL safe-area topbar flush at rail.left');
    await ev(`document.getElementById('imp-wb-nav-chat').focus();`);
    await pressKey('Tab', 'Tab', 9, undefined, 8);
    await ev(`await new Promise((r) => requestAnimationFrame(r));`);
    const rtlTip = await ev<{ open: boolean; gapX: number; dCy: number }>(`
      const tg = document.getElementById('imp-wb-rail-toggle').getBoundingClientRect();
      const tip = document.querySelector('#pane-rail imp-tooltip[anchor="imp-wb-rail-toggle"]');
      const tr = tip.getBoundingClientRect();
      return { open: tip.hasAttribute('open'), gapX: tg.left - tr.right, dCy: Math.abs((tr.top + tr.height / 2) - (tg.top + tg.height / 2)) };
    `);
    assert.equal(rtlTip.open, true);
    assert.ok(Math.abs(rtlTip.gapX - 8) <= 1 && rtlTip.dCy <= 4, `RTL toggle tooltip anchored beside hamburger: ${JSON.stringify(rtlTip)}`);
    await ev(`document.activeElement?.blur?.(); document.documentElement.removeAttribute('dir'); await new Promise((r) => requestAnimationFrame(r));`);
    await ev(`document.documentElement.style.setProperty('--imp-inset-kb', '260px'); window.dispatchEvent(new Event('resize')); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
    const saKb = await probeGeo();
    assert.equal(saKb.railPadTop, 28, 'data-kb-open preserves rail top safe-area');
    assert.equal(saKb.railPadBottom, 0, 'data-kb-open drops rail bottom safe-area');
    await ev(`document.documentElement.style.removeProperty('--imp-inset-kb');`);
    await setVp(375, 812, true);
    const saMob = await probeGeo();
    assert.deepEqual([saMob.tb.l, saMob.tb.r, saMob.tbPadTop, saMob.tbPadLeft, saMob.tbPadRight], [0, 375, 28, 40, 16], 'mobile topbar restores full safe-area padding');
    assert.ok(saMob.back.t >= 28 && saMob.back.l >= 40 && saMob.back.r <= saMob.crumb.l, `mobile Back clears top/left safe-area: ${JSON.stringify(saMob.back)}`);
    await ev(`document.documentElement.dir = 'rtl'; await new Promise((r) => requestAnimationFrame(r));`);
    const saMobRtl = await probeGeo();
    assert.ok(saMobRtl.back.t >= 28 && saMobRtl.back.r <= 375 - 16 && saMobRtl.back.l >= saMobRtl.crumb.r, `RTL mobile Back clears top/right safe-area: ${JSON.stringify(saMobRtl.back)}`);
    await ev(`document.documentElement.removeAttribute('dir'); for (const k of ['top','bottom','left','right']) document.documentElement.style.removeProperty('--imp-inset-' + k);`);

    // Pinned hamburger above scrolling #imp-wb-nav on a short viewport (and row 3 stays 0px).
    await setVp(1024, 240, false);
    const scrollPin = await ev<{ canScroll: boolean; scrolled: number; tgTopBefore: number; tgTopAfter: number; firstMoved: number; backMoved: number; row3: number; tbH: number }>(`
      const nav = document.getElementById('imp-wb-nav');
      const tg = document.getElementById('imp-wb-rail-toggle');
      const first = nav.querySelector('button[data-slot-id]');
      const back = document.getElementById('imp-wb-btn-back');
      nav.scrollTop = 0;
      const tgTopBefore = tg.getBoundingClientRect().top;
      const firstBefore = first.getBoundingClientRect().top;
      const backBefore = back.getBoundingClientRect().top;
      nav.scrollTop = 120;
      await new Promise((r) => requestAnimationFrame(r));
      const rows = getComputedStyle(document.getElementById('shell')).gridTemplateRows.trim().split(/\\s+/).map((x) => parseFloat(x) || 0);
      return {
        canScroll: nav.scrollHeight > nav.clientHeight + 20,
        scrolled: nav.scrollTop,
        tgTopBefore,
        tgTopAfter: tg.getBoundingClientRect().top,
        firstMoved: firstBefore - first.getBoundingClientRect().top,
        backMoved: backBefore - back.getBoundingClientRect().top,
        row3: rows[2] ?? -1,
        tbH: document.getElementById('pane-topbar').getBoundingClientRect().height,
      };
    `);
    assert.equal(scrollPin.canScroll, true, 'short viewport overflows #imp-wb-nav');
    assert.ok(scrollPin.scrolled > 20 && scrollPin.firstMoved > 20, `nav scrolled ${JSON.stringify(scrollPin)}`);
    assert.equal(scrollPin.backMoved, 0, 'topbar Back stays pinned while #imp-wb-nav scrolls');
    assert.equal(scrollPin.tgTopAfter, scrollPin.tgTopBefore, 'hamburger stays pinned while #imp-wb-nav scrolls');
    assert.equal(scrollPin.row3, 0, 'overflowing rail does not inflate grid row 3');
    assert.ok(scrollPin.tbH <= 52, `overflowing rail does not inflate topbar row (${scrollPin.tbH}px)`);

    // data-plugins-pending suppresses header only while nav is suppressed (0px layout shift),
    // F6 cycles topbar -> rail (#imp-wb-rail-toggle) -> main -> back, and generic <imp-shell> stays unchanged.
    await setVp(1440, 900, false);
    const pendingAndGeneric = await ev<{
      pendingVis: string; pendingNavVis: string; readyVis: string; readyNavVis: string; navTopDelta: number;
      genTopCol: string; genRailRow: string;
    }>(`
      const sh = document.getElementById('shell');
      const hdr = document.querySelector('.imp-wb-rail-header');
      const nav = document.getElementById('imp-wb-nav');
      const prevReady = sh.dataset.activePluginReady;
      const t0 = nav.getBoundingClientRect().top;
      delete sh.dataset.activePluginReady;
      sh.dataset.pluginsPending = 'true';
      const pendingVis = getComputedStyle(hdr).visibility;
      const pendingNavVis = getComputedStyle(nav).visibility;
      const t1 = nav.getBoundingClientRect().top;
      sh.dataset.activePluginReady = 'true';
      const readyVis = getComputedStyle(hdr).visibility;
      const readyNavVis = getComputedStyle(nav).visibility;
      delete sh.dataset.pluginsPending;
      if (prevReady === undefined) delete sh.dataset.activePluginReady;
      else sh.dataset.activePluginReady = prevReady;

      const gen = document.createElement('imp-shell');
      const gt = document.createElement('div'); gt.dataset.slot = 'topbar';
      const gr = document.createElement('div'); gr.dataset.slot = 'rail';
      gen.append(gt, gr);
      document.body.append(gen);
      const gtcs = getComputedStyle(gt), grcs = getComputedStyle(gr);
      const out = {
        pendingVis, pendingNavVis, readyVis, readyNavVis, navTopDelta: Math.abs(t1 - t0),
        genTopCol: gtcs.gridColumnStart + ' / ' + gtcs.gridColumnEnd,
        genRailRow: grcs.gridRowStart,
      };
      gen.remove();
      return out;
    `);
    assert.deepEqual(pendingAndGeneric, {
      pendingVis: 'hidden', pendingNavVis: 'hidden', readyVis: 'visible', readyNavVis: 'visible', navTopDelta: 0,
      genTopCol: '1 / -1', genRailRow: '2',
    });

    await ev(`document.querySelector('#pane-topbar button[data-action="reload-ui"]').focus();`);
    await pressKey('F6', 'F6', 117);
    assert.equal(await ev<string>(`return document.activeElement?.id || '';`), 'imp-wb-rail-toggle', 'F6 from topbar enters rail at hamburger');
    await pressKey('F6', 'F6', 117);
    assert.equal(await ev<boolean>(`return Boolean(document.getElementById('views').contains(document.activeElement));`), true, 'F6 from rail enters main views');
    await pressKey('F6', 'F6', 117, undefined, 8);
    assert.equal(await ev<string>(`return document.activeElement?.id || '';`), 'imp-wb-rail-toggle', 'Shift+F6 returns to rail hamburger');
    await pressKey('Tab', 'Tab', 9);
    await pressKey('Tab', 'Tab', 9);
    assert.equal(await ev<string>(`return document.activeElement?.id || '';`), 'imp-wb-nav-customize', 'Tab past nav roving ring lands on Customize');
    await pressKey('Tab', 'Tab', 9);
    assert.equal(await ev<boolean>(`return !document.getElementById('pane-rail').contains(document.activeElement);`), true, 'Tab past Customize exits #pane-rail');

    // Light & dark + forced-colors: active (expanded & collapsed).
    for (const scheme of ['dark', 'light'] as const) {
      await ev(`
        const { setTheme } = await import('@imp/theme');
        setTheme({ theme: 'default', scheme: ${JSON.stringify(scheme)}, contrast: 'normal' }, { persist: false });
        await window.__impWorkbench.dispatcher.dispatch('workbench.nav.toggle_rail', { expanded: true });
        await new Promise((r) => requestAnimationFrame(r));
      `);
      if (scheme === 'light') await shot('t372_1440x900_expanded_ltr_light.png');
      await cdp.send('Emulation.setEmulatedMedia', {
        features: [
          { name: 'forced-colors', value: 'active' },
          { name: 'prefers-color-scheme', value: scheme },
        ],
      });
      for (const expanded of [true, false] as const) {
        await ev(`
          await window.__impWorkbench.dispatcher.dispatch('workbench.nav.toggle_rail', { expanded: ${expanded} });
          document.getElementById('imp-wb-nav-chat').focus();
          await new Promise((r) => requestAnimationFrame(r));
        `);
        await pressKey('Tab', 'Tab', 9, undefined, 8);
        const g = await probeGeo();
        const fc = await ev<{ matched: boolean; outlineW: number; stroke: string; bg: string; tbBorderB: number }>(`
          const tg = document.getElementById('imp-wb-rail-toggle');
          const svg = tg.querySelector('imp-icon svg');
          return {
            matched: matchMedia('(forced-colors: active)').matches,
            outlineW: parseFloat(getComputedStyle(tg).outlineWidth) || 0,
            stroke: getComputedStyle(svg).stroke,
            bg: getComputedStyle(document.getElementById('pane-rail')).backgroundColor,
            tbBorderB: parseFloat(getComputedStyle(document.getElementById('pane-topbar')).borderBlockEndWidth) || 0,
          };
        `);
        const tag = `forced-colors ${scheme} exp=${expanded}`;
        assert.equal(fc.matched, true, tag);
        assert.equal(g.rail.t, 0, tag);
        assert.equal(g.rail.b, 900, tag);
        assert.ok(Math.abs(g.tb.l - g.rail.r) <= 0.5, `${tag}: topbar.left ${g.tb.l} vs rail.right ${g.rail.r}`);
        assert.ok(g.railBorderEndW >= 1 && fc.tbBorderB >= 1, `${tag}: borders ${g.railBorderEndW}/${fc.tbBorderB}`);
        assert.equal(g.hdrBorderBottomW, 0, `${tag}: no horizontal border across rail header`);
        assert.ok(fc.outlineW >= 2, `${tag}: focus-visible outline ${fc.outlineW}`);
        assert.notEqual(fc.stroke, 'none', tag);
        assert.notEqual(fc.stroke, fc.bg, `${tag}: icon stroke distinct from rail bg`);
        assert.equal(g.ovX, 0, tag);
        if (scheme === 'dark' && expanded) await shot('t372_1440x900_forced_colors_dark.png');
      }
      await cdp.send('Emulation.setEmulatedMedia', { features: [] });
    }

    assert.deepEqual(errors, [], `unexpected runtime/HTTP errors: ${errors.join(' | ')}`);
  });

  it('6. places shared Back at #pane-topbar inline-start across all views, viewports, LTR/RTL & themes with safe focus and 0 CLS (task-391)', async () => {
    await dsSeedReply(baseUrl, { body: 'Flywheel channel thread root for long breadcrumb check', channel: 'imp::flywheel' });
    await setVp(1440, 900, false);
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    await waitNavReady();
    await waitFor(`Boolean(document.querySelector('#pane-chat article[data-message-id]'))`, 'chat ready');
    await sleep(120);

    // Disabled at root -> 0px breadcrumb shift on enable -> tooltip + focus-visible -> keyboard unwind & safe focus rescue.
    const rootSnap = await ev<{
      cls: number; disabled: boolean; ariaDisabled: string | null; crumbLeft: number; backLeft: number; backW: number;
      navBackCount: number; slotBackCount: number; firstTabStop: string; pages: string[];
    }>(`
      const back = document.getElementById('imp-wb-btn-back');
      const crumb = document.querySelector('#pane-topbar nav[aria-label="Breadcrumb"]');
      const br = back.getBoundingClientRect(), cr = crumb.getBoundingClientRect();
      const nav = document.querySelector('[data-widget="workbench.nav"]');
      const stops = [...nav.querySelectorAll('button[data-slot-id]')].filter((b) => b.tabIndex === 0).map((b) => b.dataset.slotId || '');
      return {
        cls: Number(window.__railCls || 0),
        disabled: back.disabled,
        ariaDisabled: back.getAttribute('aria-disabled'),
        crumbLeft: cr.left,
        backLeft: br.left,
        backW: br.width,
        navBackCount: document.querySelectorAll('#pane-rail #imp-wb-btn-back, #pane-bottombar #imp-wb-btn-back, [data-widget="workbench.nav"] [data-slot-id="back"], [data-widget="workbench.nav"] button[aria-label="Back"]').length,
        slotBackCount: document.querySelectorAll('[data-slot-id="back"]').length,
        firstTabStop: stops.join(','),
        pages: [...window.__impWorkbench.inspect().pages],
      };
    `);
    assert.ok(rootSnap.cls <= 0.01, `root CLS ${rootSnap.cls} > 0.01`);
    assert.equal(rootSnap.disabled, true);
    assert.equal(rootSnap.ariaDisabled, 'true');
    assert.equal(rootSnap.navBackCount, 0, '0 Back controls in #pane-rail or #pane-bottombar');
    assert.equal(rootSnap.slotBackCount, 0, '0 data-slot-id="back" slots anywhere');
    assert.equal(rootSnap.firstTabStop, 'chat', 'nav roving tabindex starts at first view slot');

    // Navigate to Settings -> Back enables with 0px shift; Shift+Tab onto Back shows unclipped :focus-visible & tooltip.
    await ev(`window.__impWorkbench.navigateView('settings'); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
    await waitFor(`document.getElementById('imp-wb-btn-back')?.disabled === false && Boolean(document.querySelector('#pane-topbar [data-action="view-toml"]'))`, 'settings + enabled Back');
    const onSettings = await ev<{ crumbLeft: number; backLeft: number; backW: number; ariaDisabled: string | null }>(`
      const back = document.getElementById('imp-wb-btn-back');
      const br = back.getBoundingClientRect();
      const cr = document.querySelector('#pane-topbar nav[aria-label="Breadcrumb"]').getBoundingClientRect();
      return { crumbLeft: cr.left, backLeft: br.left, backW: br.width, ariaDisabled: back.getAttribute('aria-disabled') };
    `);
    assert.equal(onSettings.ariaDisabled, 'false');
    assert.equal(onSettings.crumbLeft, rootSnap.crumbLeft, '0px breadcrumb shift when Back enables');
    assert.equal(onSettings.backLeft, rootSnap.backLeft, '0px Back shift when Back enables');
    assert.equal(onSettings.backW, rootSnap.backW, '0px Back width shift when Back enables');

    await ev(`document.querySelector('#pane-topbar [data-action="view-toml"]').focus();`);
    await pressKey('Tab', 'Tab', 9, undefined, 8);
    await ev(`await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
    const backFocus = await ev<{
      activeId: string; fv: boolean; outlineW: number; outlineOff: number; unclipped: boolean;
      tipOpen: boolean; tipText: string; tipPlacement: string; tipBelow: boolean;
    }>(`
      const back = document.getElementById('imp-wb-btn-back');
      const tb = document.getElementById('pane-topbar').getBoundingClientRect();
      const br = back.getBoundingClientRect();
      const cs = getComputedStyle(back);
      const tip = document.querySelector('#pane-topbar imp-tooltip[anchor="imp-wb-btn-back"]');
      const tr = tip?.getBoundingClientRect();
      const ow = parseFloat(cs.outlineWidth) || 0;
      const oo = parseFloat(cs.outlineOffset) || 0;
      const pad = Math.max(0, ow + oo);
      return {
        activeId: document.activeElement?.id || '',
        fv: back.matches(':focus-visible'),
        outlineW: ow,
        outlineOff: oo,
        unclipped: br.left - pad >= tb.left && br.right + pad <= tb.right && br.top - pad >= tb.top && br.bottom + pad <= tb.bottom,
        tipOpen: Boolean(tip?.hasAttribute('open')),
        tipText: tip?.getAttribute('text') || '',
        tipPlacement: tip?.getAttribute('placement') || '',
        tipBelow: Boolean(tr && tr.top >= br.bottom),
      };
    `);
    assert.equal(backFocus.activeId, 'imp-wb-btn-back');
    assert.ok(backFocus.fv && backFocus.outlineW >= 2 && backFocus.unclipped, `Back focus-visible: ${JSON.stringify(backFocus)}`);
    assert.deepEqual(
      { open: backFocus.tipOpen, text: backFocus.tipText, placement: backFocus.tipPlacement, below: backFocus.tipBelow },
      { open: true, text: 'Back', placement: 'bottom-start', below: true },
      `Back tooltip: ${JSON.stringify(backFocus)}`,
    );

    // Enter unwinds Settings -> Chat root, disables Back, closes tooltip, and moves focus off disabled Back (not into an editable input).
    await pressKey('Enter', 'Enter', 13, '\r');
    await waitFor(`window.__impWorkbench.view.peek() === 'chat' && document.getElementById('imp-wb-btn-back')?.disabled === true`, 'Enter on Back returns to chat root');
    await ev(`await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
    const afterEnter = await ev<{
      activeId: string; activeTag: string; activeDisabled: boolean; isEditable: boolean;
      inTopbar: boolean; tipOpen: boolean; crumbLeft: number; cls: number;
    }>(`
      const ae = document.activeElement;
      const tip = document.querySelector('#pane-topbar imp-tooltip[anchor="imp-wb-btn-back"]');
      return {
        activeId: ae?.id || '',
        activeTag: ae?.tagName || '',
        activeDisabled: Boolean(ae && 'disabled' in ae && ae.disabled),
        isEditable: Boolean(ae && (ae.tagName === 'INPUT' || ae.tagName === 'TEXTAREA' || ae.isContentEditable)),
        inTopbar: Boolean(ae && document.getElementById('pane-topbar').contains(ae)),
        tipOpen: Boolean(tip?.matches(':popover-open') || tip?.hasAttribute('open')),
        crumbLeft: document.querySelector('#pane-topbar nav[aria-label="Breadcrumb"]').getBoundingClientRect().left,
        cls: Number(window.__railCls || 0),
      };
    `);
    assert.notEqual(afterEnter.activeId, 'imp-wb-btn-back', 'focus must not stay trapped on disabled Back');
    assert.notEqual(afterEnter.activeTag, 'BODY', 'focus must be rescued to a live control, not dropped to body');
    assert.equal(afterEnter.activeDisabled, false);
    assert.equal(afterEnter.isEditable, false, 'focus rescue must not focus composer/editable');
    assert.equal(afterEnter.inTopbar, true);
    assert.equal(afterEnter.tipOpen, false, 'Back tooltip dismissed on unwind');
    assert.equal(afterEnter.crumbLeft, rootSnap.crumbLeft, '0px breadcrumb shift after returning to root');
    assert.ok(afterEnter.cls <= 0.01, `post-unwind CLS ${afterEnter.cls} > 0.01`);

    // Pointer click on mobile detail -> unwinds to root + preserves safe focus + /back command parity + bottombar Home roving stays on chat even when Back is enabled.
    await setVp(443, 862, true);
    await ev(`window.__impWorkbench.navigateView('chat', { thread: ${JSON.stringify(msgId)} });`);
    await waitFor(`document.getElementById('imp-wb-btn-back')?.disabled === false && window.__impWorkbench.params.peek().thread === ${JSON.stringify(msgId)}`, 'mobile thread open');
    await ev(`(document.getElementById('imp-wb-btn-settings') ?? [...document.querySelectorAll('[data-widget="workbench.nav"] button[data-slot-id]')].at(-1)).focus();`);
    await pressKey('Home', 'Home', 36);
    assert.equal(await ev<string>(`return document.activeElement?.dataset?.slotId || '';`), 'chat', 'mobile bottombar Home lands on chat even while Back is enabled');
    await clickSelector('#imp-wb-btn-back');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 220, y: 400 });
    await waitFor(`!window.__impWorkbench.params.peek().thread && document.getElementById('imp-wb-btn-back')?.disabled === true`, 'mobile Back click unwinds thread');
    const afterMobClick = await ev<{ trapped: boolean; editable: boolean }>(`
      const ae = document.activeElement;
      return {
        trapped: ae?.id === 'imp-wb-btn-back' || Boolean(ae && 'disabled' in ae && ae.disabled),
        editable: Boolean(ae && (ae.tagName === 'INPUT' || ae.tagName === 'TEXTAREA' || ae.isContentEditable)),
      };
    `);
    assert.deepEqual(afterMobClick, { trapped: false, editable: false });

    // /back parity via omnibox command dispatch.
    await ev(`window.__impWorkbench.navigateView('tasks');`);
    await waitFor(`window.__impWorkbench.view.peek() === 'tasks' && document.getElementById('imp-wb-btn-back')?.disabled === false`, 'tasks open');
    const slashBack = await ev<{ hasSlash: boolean; viewAfter: string; disabledAfter: boolean }>(`
      const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
      om.openBrowse('/');
      const ed = om.querySelector('[contenteditable="true"], textarea, input');
      if (ed && 'value' in ed) ed.value = '/back';
      else if (ed) ed.textContent = '/back';
      ed?.dispatchEvent(new Event('input', { bubbles: true }));
      await new Promise((r) => setTimeout(r, 80));
      const hasSlash = (om.querySelector('.imp-omnibox-list')?.textContent || '').includes('/back');
      if (ed && 'value' in ed) ed.value = '';
      else if (ed) ed.textContent = '';
      ed?.dispatchEvent(new Event('input', { bubbles: true }));
      ed?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      await window.__impWorkbench.dispatcher.dispatch('workbench.nav.back');
      await new Promise((r) => requestAnimationFrame(r));
      return {
        hasSlash,
        viewAfter: window.__impWorkbench.view.peek(),
        disabledAfter: Boolean(document.getElementById('imp-wb-btn-back')?.disabled),
      };
    `);
    assert.deepEqual(slashBack, { hasSlash: true, viewAfter: 'chat', disabledAfter: true });

    // Every enabled list & detail route across 375/443/768/1024/1440, LTR & RTL, dark & light.
    const pageSet = new Set(rootSnap.pages);
    const routes: Array<{ name: string; params: Record<string, string> }> = [
      { name: 'chat', params: { view: 'chat', thread: '' } },
      { name: 'chat-thread', params: { view: 'chat', thread: msgId } },
      { name: 'tasks', params: { view: 'tasks', tab: 'pipeline', task: '' } },
      { name: 'tasks-detail', params: { view: 'tasks', tab: 'pipeline', task: taskId } },
      { name: 'flywheel', params: { view: 'flywheel' } },
      { name: 'agents', params: { view: 'agents', agent: '' } },
      { name: 'agents-detail', params: { view: 'agents', agent: 'alpha' } },
      { name: 'views', params: { view: 'views' } },
      { name: 'quota', params: { view: 'quota' } },
      { name: 'diff', params: { view: 'diff' } },
      { name: 'runtimes', params: { view: 'runtimes' } },
      { name: 'settings', params: { view: 'settings', section: '' } },
      { name: 'settings-section', params: { view: 'settings', section: 'ui' } },
    ].filter((r) => pageSet.has(r.params['view']!));

    const vps: ReadonlyArray<readonly [number, number, boolean]> = [
      [375, 812, true],
      [443, 862, true],
      [768, 1024, true],
      [1024, 768, false],
      [1440, 900, false],
    ];

    for (const route of routes) {
      await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', ${JSON.stringify(route.params)});`);
      await waitFor(`window.__impWorkbench.view.peek() === ${JSON.stringify(route.params['view'])}`, `route ${route.name}`);
      await ev(`await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
      for (const [w, h, mobile] of vps) {
        await setVp(w, h, mobile);
        const batch = await ev<Array<{
          dir: string; scheme: string; docOv: number; tbOv: number; barH: number;
          isFirst: boolean; navBack: number; w: number; h: number;
          inlineStartOk: boolean; rootBtnOverlap: number; unclipped: boolean;
          dCrumbCy: number; dTgCy: number | null; svgTf: string; iconTf: string;
          contentRatio: number; dupBacks: string[]; contrast: number | null;
          fbLast: boolean;
        }>>(`
          const { setTheme } = await import('@imp/theme');
          const ctx = Object.assign(document.createElement('canvas'), { width: 1, height: 1 }).getContext('2d');
          const lum = (c) => {
            ctx.clearRect(0, 0, 1, 1); ctx.fillStyle = c; ctx.fillRect(0, 0, 1, 1);
            const [r, g, b] = ctx.getImageData(0, 0, 1, 1).data;
            const f = (v) => { const s = v / 255; return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4); };
            return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b);
          };
          const isVis = (el) => {
            if (!el || el.hidden) return false;
            const cs = getComputedStyle(el);
            if (cs.display === 'none' || cs.visibility === 'hidden') return false;
            const r = el.getBoundingClientRect();
            return r.width > 0 && r.height > 0;
          };
          const out = [];
          for (const scheme of ['dark', 'light']) {
            setTheme({ theme: 'default', scheme, contrast: 'normal' }, { persist: false });
            for (const dir of ['ltr', 'rtl']) {
              if (dir === 'rtl') document.documentElement.dir = 'rtl';
              else document.documentElement.removeAttribute('dir');
              const tb = document.getElementById('pane-topbar');
              const bar = tb.querySelector('.imp-wb-topbar');
              const back = document.getElementById('imp-wb-btn-back');
              const bic = back.querySelector('imp-icon');
              const bsvg = bic.querySelector('svg');
              const crumb = bar.querySelector('nav[aria-label="Breadcrumb"]');
              const crumbList = crumb.querySelector('.imp-wb-breadcrumb-list');
              const rootBtn = crumb.querySelector('button');
              const right = bar.querySelector('.imp-wb-topbar-right');
              const fb = right.querySelector('#imp-wb-feedback-btn');
              const tg = document.getElementById('imp-wb-rail-toggle');
              const bb = document.getElementById('pane-bottombar');
              const tr = tb.getBoundingClientRect(), br = bar.getBoundingClientRect();
              const bkr = back.getBoundingClientRect(), bicr = bic.getBoundingClientRect();
              const cr = crumb.getBoundingClientRect(), clr = crumbList.getBoundingClientRect();
              const rbr = rootBtn && isVis(rootBtn) ? rootBtn.getBoundingClientRect() : null;
              const rootBtnOverlap = rbr ? Math.max(0, Math.min(bkr.right, rbr.right) - Math.max(bkr.left, rbr.left)) : 0;
              const backCy = bicr.top + bicr.height / 2;
              const crumbCy = clr.top + clr.height / 2;
              const tgVis = tg && !tg.hidden && isVis(tg);
              const tgr = tgVis ? tg.querySelector('imp-icon').getBoundingClientRect() : null;
              const bbr = bb.getBoundingClientRect();
              const chromeH = tr.height + Math.max(0, window.innerHeight - bbr.top);
              const dupBacks = [...document.querySelectorAll('#views button, #views imp-button')]
                .filter((el) => !el.closest('imp-state-card, [popover], dialog, [data-part="attach-picker"]') && isVis(el))
                .filter((el) => {
                  const al = (el.getAttribute('aria-label') || '').trim();
                  const act = el.getAttribute('data-action') || '';
                  return /^back(\\b|$)/i.test(al) || act.startsWith('back-');
                })
                .map((el) => el.getAttribute('data-action') || el.getAttribute('aria-label') || el.tagName);
              let contrast = null;
              if (!back.disabled) {
                const a = lum(getComputedStyle(back).color), b = lum(getComputedStyle(tb).backgroundColor);
                contrast = (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05);
              }
              out.push({
                dir, scheme,
                docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
                tbOv: Math.max(tb.scrollWidth - tb.clientWidth, bar.scrollWidth - bar.clientWidth),
                barH: br.height,
                isFirst: bar.firstElementChild === back && back.nextElementSibling === crumb,
                navBack: document.querySelectorAll('#pane-rail #imp-wb-btn-back, #pane-bottombar #imp-wb-btn-back, [data-widget="workbench.nav"] [data-slot-id="back"]').length,
                w: bkr.width, h: bkr.height,
                inlineStartOk: dir === 'ltr' ? bkr.right <= cr.left + 0.01 : bkr.left >= cr.right - 0.01,
                rootBtnOverlap,
                unclipped: bkr.left >= tr.left && bkr.right <= tr.right && bkr.top >= tr.top && bkr.bottom <= tr.bottom,
                dCrumbCy: Math.abs(backCy - crumbCy),
                dTgCy: tgr ? Math.abs(backCy - (tgr.top + tgr.height / 2)) : null,
                svgTf: bsvg ? getComputedStyle(bsvg).transform : 'missing',
                iconTf: getComputedStyle(bic).transform,
                contentRatio: (window.innerHeight - chromeH) / window.innerHeight,
                dupBacks,
                contrast,
                fbLast: !fb || right.lastElementChild === fb,
              });
            }
          }
          document.documentElement.removeAttribute('dir');
          return out;
        `);
        for (const r of batch) {
          const tag = `${route.name}@${w}x${h} ${r.dir} ${r.scheme}`;
          assert.equal(r.isFirst, true, `${tag}: Back immediately precedes breadcrumb`);
          assert.equal(r.navBack, 0, `${tag}: 0 Back in rail/bottombar`);
          assert.equal(r.docOv, 0, `${tag}: doc overflow ${r.docOv}px`);
          assert.ok(r.tbOv <= 0, `${tag}: topbar overflow ${r.tbOv}px`);
          assert.ok(r.barH <= 52.5, `${tag}: single-row topbar ${r.barH}px`);
          assert.ok(r.w >= (mobile ? 44 : 32) && r.h >= (mobile ? 44 : 32), `${tag}: Back hit ${r.w}x${r.h}`);
          assert.equal(r.inlineStartOk, true, `${tag}: Back strictly inline-start of breadcrumb`);
          assert.ok(r.rootBtnOverlap <= 0.01, `${tag}: Back overlaps breadcrumb root by ${r.rootBtnOverlap}px`);
          assert.equal(r.unclipped, true, `${tag}: Back clipped`);
          assert.ok(r.dCrumbCy <= 0.5, `${tag}: Back/crumb y-center delta ${r.dCrumbCy}`);
          if (w >= 600) assert.ok(r.dTgCy !== null && r.dTgCy <= 0.5, `${tag}: Back/toggle y-center delta ${r.dTgCy}`);
          assert.equal(r.iconTf, 'none', `${tag}: no double flip`);
          assert.equal(r.svgTf, r.dir === 'rtl' ? 'matrix(-1, 0, 0, 1, 0, 0)' : 'none', `${tag}: RTL arrow mirror`);
          if (w <= 443) assert.ok(r.contentRatio >= 0.65, `${tag}: mobile content ratio ${r.contentRatio}`);
          if (w >= 1440) assert.ok(r.contentRatio >= 0.75, `${tag}: desktop content ratio ${r.contentRatio}`);
          assert.deepEqual(r.dupBacks, [], `${tag}: duplicate page-level back controls`);
          if (r.contrast !== null) assert.ok(r.contrast >= 4.5, `${tag}: enabled Back contrast ${r.contrast}`);
          assert.equal(r.fbLast, true, `${tag}: feedback stays last in .imp-wb-topbar-right`);
        }
        if (SHOTS_DIR && (route.name === 'chat' || route.name === 'chat-thread' || route.name === 'quota') && (w === 375 || w === 443 || w === 1440)) {
          await ev(`const { setTheme } = await import('@imp/theme'); setTheme({ theme: 'terminal-one-dark', scheme: 'dark', contrast: 'normal' }, { persist: false }); await new Promise((r) => requestAnimationFrame(r));`);
          await shot(`t391_${route.name}_${w}x${h}_dark.png`);
        }
      }
    }

    // Narrow mobile (320/375/443) with long 3-segment breadcrumbs + view action + refresh + feedback.
    for (const [w, h] of [[320, 568], [375, 812], [443, 862]] as const) {
      await setVp(w, h, true);
      const narrow = await ev<Array<{ label: string; dir: string; ov: number; barH: number; backW: number; backH: number; unclipped: boolean; overlap: boolean; truncated: boolean }>>(`
        const { signal } = await import('@imp/core/reactive.js');
        const wbBase = [...document.querySelectorAll('script[src], link[href]')]
          .map((e) => e.getAttribute('src') || e.getAttribute('href') || '')
          .map((u) => u.match(/\\/plugin-assets\\/workbench\\/[0-9a-f]+/)?.[0] || '')
          .find(Boolean);
        if (!wbBase) throw new Error('workbench plugin-assets base URL not found');
        const { mountWorkbenchTopbar } = await import(wbBase + '/ui/dist/index.js');
        const cases = [
          {
            label: 'chat-3',
            crumbs: [
              { label: 'Chat', action: { onActivate: () => {}, hasPopup: 'dialog', expanded: false } },
              { label: 'imp::flywheel', onActivate: () => {} },
              { label: 'Very long thread discussion title on narrow mobile' },
            ],
          },
          {
            label: 'quota-3',
            crumbs: [
              { label: 'Quota', onActivate: () => {} },
              { label: 'Shared Pool Alpha', onActivate: () => {} },
              { label: 'ultra-long-model-identifier-v2-preview' },
            ],
          },
        ];
        const out = [];
        for (const c of cases) {
          for (const dir of ['ltr', 'rtl']) {
            if (dir === 'rtl') document.documentElement.dir = 'rtl';
            else document.documentElement.removeAttribute('dir');
            const host = document.createElement('div');
            host.style.cssText = 'position:fixed;inset-inline:0;inset-block-start:0;inline-size:100%;';
            document.body.appendChild(host);
            const ac = new AbortController();
            mountWorkbenchTopbar(host, {
              view: signal('chat'),
              canGoBack: signal(true),
              breadcrumbs: signal(c.crumbs),
              viewActions: signal([{ id: 'extra', icon: 'plus', ariaLabel: 'Add', onActivate: () => {} }]),
              slots: signal([]),
              navigateView: () => {},
              dispatcher: window.__impWorkbench.dispatcher,
              signal: ac.signal,
              feedback: { enabled: signal(true), open: signal(false) },
            });
            await new Promise((r) => requestAnimationFrame(r));
            const bar = host.querySelector('.imp-wb-topbar');
            const back = bar.querySelector('#imp-wb-btn-back');
            const title = bar.querySelector('[data-part="context-title"]');
            const right = bar.querySelector('.imp-wb-topbar-right');
            const cur = title.querySelector('[data-part="breadcrumb-current"]');
            const br = bar.getBoundingClientRect(), bkr = back.getBoundingClientRect();
            const tr = title.getBoundingClientRect(), rr = right.getBoundingClientRect();
            const overlap = dir === 'ltr'
              ? (bkr.right > tr.left + 0.01 || tr.right > rr.left + 0.01)
              : (bkr.left < tr.right - 0.01 || tr.left < rr.right - 0.01);
            out.push({
              label: c.label, dir,
              ov: bar.scrollWidth - bar.clientWidth,
              barH: br.height,
              backW: bkr.width, backH: bkr.height,
              unclipped: bkr.left >= br.left && bkr.right <= br.right && rr.left >= br.left && rr.right <= br.right,
              overlap,
              truncated: Boolean(cur && cur.scrollWidth > cur.clientWidth && getComputedStyle(cur).textOverflow === 'ellipsis'),
            });
            ac.abort();
            host.remove();
          }
        }
        document.documentElement.removeAttribute('dir');
        return out;
      `);
      for (const n of narrow) {
        const tag = `narrow ${n.label}@${w}x${h} ${n.dir}`;
        assert.ok(n.ov <= 0, `${tag}: overflow ${n.ov}px`);
        assert.ok(n.barH <= 52.5, `${tag}: barH ${n.barH}px`);
        assert.ok(n.backW >= 44 && n.backH >= 44, `${tag}: Back ${n.backW}x${n.backH}`);
        assert.equal(n.unclipped, true, `${tag}: clipped`);
        assert.equal(n.overlap, false, `${tag}: overlap`);
        assert.equal(n.truncated, true, `${tag}: long leaf should truncate with ellipsis`);
      }
    }

    assert.deepEqual(errors, [], `unexpected runtime/HTTP errors: ${errors.join(' | ')}`);
  });

  it('renders cold quota_top as a centered radial gauge (not a badge), evicts stale L1 "22", handles More overflow, and upgrades cleanly', async () => {
    errors.length = 0;
    await dsEnsureTables(baseUrl, [QUOTA_PROFILES_TABLE_SPEC]);
    let hasQuotaTopNode = false;
    const setQuota = async (rem: number | null, opts?: { stale?: boolean; blocked?: boolean }): Promise<void> => {
      const now = Date.now();
      const ops: unknown[] = [{ TableDelete: { table: 'quota_profiles', pk: { Text: 'nr-quota' } } }];
      if (rem !== null || opts?.stale || opts?.blocked) {
        const updated = opts?.stale ? now - 1_200_000 : now;
        ops.push({
          TablePut: {
            table: 'quota_profiles',
            pk: { Text: 'nr-quota' },
            values: {
              bucket_key: { Text: 'nr-quota' },
              provider: { Text: 'acme' },
              display_name: { Text: 'Primary 5m' },
              pool_kind: { Text: 'account' },
              sharing_scope: { Text: 'shared_user' },
              stale_after_ms: { Int: 600_000 },
              updated_ms: { Int: updated },
              errors_429_tracked: { Bool: false },
              circuit_open_until_ms: opts?.blocked ? { Int: now + 600_000 } : 'Null',
              constraints: {
                Json: [{
                  kind: 'rolling_budget', id: '5m', window_ms: 300_000, unit: 'tokens',
                  remaining_fraction: rem, reset_at_ms: now + 300_000,
                }],
              },
            },
          },
        });
      }
      const pct = rem === null ? null : Math.round(Math.max(0, Math.min(1, 1 - rem)) * 10_000) / 100;
      const updated = opts?.stale ? now - 1_200_000 : now;
      const quotaTop = rem === null && !opts?.stale && !opts?.blocked
        ? null
        : opts?.stale
          ? { health: 'stale', window: '5m', ts_ms: updated, stale_after_ms: 600_000, ...(pct !== null ? { pct } : {}) }
          : opts?.blocked
            ? { health: 'blocked', window: '5m', pct: 100, ts_ms: updated, stale_after_ms: 600_000 }
            : { health: pct !== null && pct >= 90 ? 'danger' : pct !== null && pct >= 75 ? 'warn' : 'ok', window: '5m', pct, ts_ms: updated, stale_after_ms: 600_000 };
      if (quotaTop === null) {
        if (hasQuotaTopNode) {
          ops.push({ DeleteNode: { id: 'quota-top:primary' } });
          hasQuotaTopNode = false;
        }
      } else {
        ops.push({
          PutNode: {
            id: 'quota-top:primary',
            tags: ['state', 'quota_top'],
            body: {
              kind: 'quota_top',
              updated_at_ms: now,
              quota_dial: 'default',
              quota_top: quotaTop,
            },
          },
        });
        hasQuotaTopNode = true;
      }
      ops.push({ EmitEvent: { kind: 'quota.updated', target: 'quota', payload: {} } });
      await dsCommit(baseUrl, ops);
    };

    let probeId = '';
    try {
      await setQuota(null);
      if ((await ev<string>('return location.origin;')) !== baseUrl) {
        await setVp(1440, 900, false);
        await cdp.send('Page.navigate', { url: `${baseUrl}/?view=agents` });
        await waitNavReady();
      }
      // Keep quota in visible slot 6 on 7-slot mobile (375/443) while still overflowing 5-slot 320px.
      await ev(`window.__impWorkbench.nav.move('quota', 6, { silent: true });`);
      await sleep(200);
      await setVp(443, 862, true);
      // Seed a legacy "22" badge into every existing L1 badge key (or derive the active session key), then cold-load /?view=agents.
      const seededKey = await ev<string>(`
        const keys = Object.keys(localStorage).filter((k) => k.startsWith('imp-ui-v2:badges:'));
        if (!keys.length) {
          const iid = document.querySelector('meta[name="imp-instance-id"]')?.getAttribute('content') || 'default';
          const sess = JSON.parse(localStorage.getItem('imp.wb.v2:' + iid + ':session') || '{}');
          const ph = (sess.principalHash || 'anon').trim();
          const sid = window.__impWorkbench?.state?.sync?.peek?.()?.storeId || 'default';
          keys.push('imp-ui-v2:badges:' + iid + ':' + ph + ':' + sid);
        }
        for (const k of keys) {
          const cur = JSON.parse(localStorage.getItem(k) || '{}');
          cur.quota = { text: '22', tone: 'accent', variant: 'solid' };
          localStorage.setItem(k, JSON.stringify(cur));
        }
        return keys[0] || '';
      `);
      assert.ok(seededKey, 'expected active imp-ui-v2:badges:* key to seed');
      const badgeProbe = await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
        source: `window.__sawQuotaBadge = false;
          window.__quotaBadgeProbeArmed = false;
          new MutationObserver(() => {
            const b = document.querySelector('button[data-slot-id="quota"] imp-badge[data-part="count"]');
            if (b && !b.hidden && (b.textContent || '').trim()) window.__sawQuotaBadge = true;
          }).observe(document, { childList: true, subtree: true, attributes: true, characterData: true });
          window.__quotaBadgeProbeArmed = true;`,
      });
      probeId = String(badgeProbe['identifier'] ?? '');
      // Bypass any warm SW app-shell cached by earlier tests so this navigation is a true cold server boot.
      await cdp.send('Network.setBypassServiceWorker', { bypass: true });
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 1, y: 1 });
      await cdp.send('Page.navigate', { url: 'about:blank' });
      await waitFor(`location.href === 'about:blank'`, 'blank before cold /?view=agents');
      await cdp.send('Page.navigate', { url: `${baseUrl}/?view=agents` });
      await waitNavReady();
      await waitFor(`location.search === '?view=agents' && Boolean(window.__impWorkbench)`, 'workbench ready on /?view=agents');
      await setQuota(null);
      await waitFor(`document.querySelector('button[data-slot-id="quota"] [data-part="dial-pct"]')?.textContent?.trim() === '\\u2014'`, 'empty cold quota dial on /?view=agents');

      const inspectDial = () => ev<{
        text: string; fill: string | null; tone: string | null; badgeHidden: boolean; badgeText: string;
        iconHidden: boolean; pip: string; pipTone: string; pipDx: number; pipOverlap: boolean;
        dx: number; dy: number; stageW: number; stageH: number; stageCx: number; stageCy: number;
        btnW: number; btnH: number; ovX: number; sameNode: boolean; modelsUrls: string[];
        sawBadge: boolean; cachedQuota: unknown; aria: string;
      }>(`
        const btn = document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="quota"]');
        const stage = btn.querySelector('[data-imp-dial]');
        if (!window.__qStage) window.__qStage = stage;
        const svg = stage.querySelector('[data-part="dial"]');
        const pct = stage.querySelector('[data-part="dial-pct"]');
        const badge = btn.querySelector('imp-badge[data-part="count"]');
        const icon = btn.querySelector('.imp-wb-icon-wrap > imp-icon');
        const pip = btn.querySelector('.imp-wb-slot-pip');
        const sr = svg.getBoundingClientRect(), pr = pct.getBoundingClientRect(), br = btn.getBoundingClientRect();
        const pipVis = Boolean(pip && !pip.hidden);
        const pipR = pipVis ? pip.getBoundingClientRect() : null;
        const res = performance.getEntriesByType('resource').map((e) => e.name);
        const rawCache = localStorage.getItem(${JSON.stringify(seededKey)});
        return {
          text: (pct.textContent || '').trim(),
          fill: svg.getAttribute('data-fill-pct'),
          tone: stage.getAttribute('data-tone'),
          badgeHidden: !badge || badge.hidden,
          badgeText: badge ? (badge.textContent || '').trim() : '',
          iconHidden: Boolean(icon?.hidden),
          pip: pipVis ? (pip.getAttribute('data-glyph') || '') : '',
          pipTone: pipVis ? (pip.getAttribute('data-tone') || '') : '',
          pipDx: pipR ? Math.abs((pipR.left + pipR.width / 2) - (sr.left + sr.width / 2)) : 0,
          pipOverlap: pipR ? pipR.top < pr.bottom - 0.5 : false,
          dx: Math.abs((pr.left + pr.width / 2) - (sr.left + sr.width / 2)),
          dy: Math.abs((pr.top + pr.height / 2) - (sr.top + sr.height / 2)),
          stageW: sr.width, stageH: sr.height,
          stageCx: sr.left + sr.width / 2, stageCy: sr.top + sr.height / 2,
          btnW: br.width, btnH: br.height,
          ovX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          sameNode: window.__qStage === stage,
          // Static-shell shell_boot.ts preloads enabled plugins' manifest styleUrls (quota.css);
          // assert 0 models JS/module loads and 0 /api/quota/summary GETs before clicking Quota.
          modelsUrls: res.filter((u) => (u.includes('/plugin-assets/models/') || u.includes('/packages/models/') || u.includes('/plugins/models/') || u.includes('/api/quota/summary')) && !/\\.css(?:\\?|$)/.test(u)),
          sawBadge: Boolean(window.__sawQuotaBadge),
          cachedQuota: rawCache ? JSON.parse(rawCache).quota ?? null : null,
          aria: btn.getAttribute('aria-label') || '',
        };
      `);

      const empty = await inspectDial();
      assert.equal(empty.text, '\u2014');
      assert.equal(empty.fill, null);
      assert.equal(empty.tone, 'neutral');
      assert.equal(empty.badgeHidden, true);
      assert.equal(await ev<boolean>('return Boolean(window.__quotaBadgeProbeArmed);'), true, 'badge flash observer armed');
      assert.equal(empty.sawBadge, false, 'legacy 22 badge never flashed');
      assert.equal(empty.cachedQuota, null, 'legacy 22 badge evicted from localStorage');
      assert.deepEqual(empty.modelsUrls, [], '0 models JS/GETs on cold /?view=agents');
      assert.ok(empty.btnW >= 44 && empty.btnH >= 44, `mobile hit target ${empty.btnW}x${empty.btnH}`);

      const clsBefore = await ev<number>('return Number(window.__railCls || 0);');
      const steps: Array<{ rem: number | null; opts?: { stale?: boolean; blocked?: boolean }; text: string; tone: string; pip: string; shot?: string }> = [
        { rem: 1.0, text: '0%', tone: 'ok', pip: '' },
        { rem: 0.78, text: '22%', tone: 'ok', pip: '', shot: 'quota-gauge-443-22.png' },
        { rem: 0.18, text: '82%', tone: 'warn', pip: 'triangle', shot: 'quota-gauge-443-82.png' },
        { rem: 0.0, opts: { blocked: true }, text: '100%', tone: 'danger', pip: 'dot' },
        { rem: 0.18, opts: { stale: true }, text: '\u2014', tone: 'neutral', pip: 'ring' },
        { rem: 0.78, text: '22%', tone: 'ok', pip: '' },
      ];
      for (const st of steps) {
        await setQuota(st.rem, st.opts);
        await waitFor(
          `document.querySelector('button[data-slot-id="quota"] [data-part="dial-pct"]')?.textContent?.trim() === ${JSON.stringify(st.text)} && document.querySelector('button[data-slot-id="quota"] [data-imp-dial]')?.getAttribute('data-tone') === ${JSON.stringify(st.tone)}`,
          `quota gauge -> ${st.text} (${st.tone})`,
        );
        const m = await inspectDial();
        assert.equal(m.sameNode, true, `preserveDom at ${st.text}`);
        assert.equal(m.badgeHidden, true, `no count badge at ${st.text}`);
        assert.equal(m.iconHidden, true);
        assert.equal(m.pip, st.pip, `pip at ${st.text}`);
        assert.ok(m.dx <= 1 && m.dy <= 1, `centered at ${st.text}: dx=${m.dx} dy=${m.dy}`);
        assert.ok(m.pipDx <= 1, `pip centered at ${st.text}: pipDx=${m.pipDx}`);
        assert.equal(m.pipOverlap, false, `pip clears readout at ${st.text}`);
        assert.deepEqual(m.modelsUrls, [], `0 models JS/GETs at ${st.text}`);
        assert.ok(m.ovX <= 0);
        if (st.shot) await shot(st.shot);
      }
      const clsAfter = await ev<number>('return Number(window.__railCls || 0);');
      assert.equal(clsAfter - clsBefore, 0, `CLS during gauge transitions: ${clsAfter - clsBefore}`);

      // Centering across 375/443/1024/1440, LTR/RTL, warn pip, collapsed/expanded rail, light theme, forced-colors.
      await setQuota(0.18);
      await waitFor(`document.querySelector('button[data-slot-id="quota"] [data-part="dial-pct"]')?.textContent?.trim() === '82%'`, '82% for matrix');
      for (const [w, h, mob] of [[375, 812, true], [443, 862, true], [1024, 768, false], [1440, 900, false]] as const) {
        await setVp(w, h, mob);
        for (const dir of ['ltr', 'rtl'] as const) {
          await ev(`document.documentElement.setAttribute('dir', ${JSON.stringify(dir)}); await new Promise((r) => requestAnimationFrame(r));`);
          const m = await inspectDial();
          assert.ok(m.dx <= 1 && m.dy <= 1, `${w}x${h} ${dir} centered: dx=${m.dx} dy=${m.dy}`);
          assert.ok(m.pipDx <= 1, `${w}x${h} ${dir} pip centered: pipDx=${m.pipDx}`);
          assert.equal(m.pipOverlap, false, `${w}x${h} ${dir} pip overlap`);
          assert.ok(m.ovX <= 0, `${w}x${h} ${dir} overflow ${m.ovX}`);
          if (w === 1440 && dir === 'ltr') await shot('quota-gauge-1440-82.png');
        }
      }
      await ev(`document.documentElement.removeAttribute('dir');`);
      // Collapsed rail at 1440x900 + forced-colors + density/text-scale.
      await clickSelector('#imp-wb-rail-toggle');
      await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
      const colM = await inspectDial();
      assert.ok(colM.dx <= 1 && colM.dy <= 1 && colM.pipDx <= 1, `collapsed 1440: ${JSON.stringify(colM)}`);
      await clickSelector('#imp-wb-rail-toggle');
      await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'forced-colors', value: 'active' }] });
      await ev(`document.documentElement.style.setProperty('--imp-density', '0.85'); document.documentElement.style.setProperty('--imp-text-scale', '1.2'); await new Promise((r) => requestAnimationFrame(r));`);
      const fcM = await inspectDial();
      assert.ok(fcM.dx <= 1 && fcM.dy <= 1, `forced-colors/density: dx=${fcM.dx} dy=${fcM.dy}`);
      await cdp.send('Emulation.setEmulatedMedia', { features: [] });
      await ev(`document.documentElement.style.removeProperty('--imp-density'); document.documentElement.style.removeProperty('--imp-text-scale');`);

      // Light theme check + screenshot at 1440x900.
      await ev(`const { setTheme } = await import('@imp/theme'); setTheme({ theme: 'default', scheme: 'light', contrast: 'normal' }, { persist: false }); await new Promise((r) => requestAnimationFrame(r));`);
      await shot('quota-gauge-1440-light.png');
      await ev(`const { setTheme } = await import('@imp/theme'); setTheme({ theme: 'terminal-one-dark', scheme: 'dark', contrast: 'normal' }, { persist: false }); await new Promise((r) => requestAnimationFrame(r));`);

      // 320x568 More overflow: quota adds 0 to More count, shows leading [data-imp-dial] in More sheet, Escape closes.
      await setQuota(0.78);
      await waitFor(`document.querySelector('button[data-slot-id="quota"] [data-part="dial-pct"]')?.textContent?.trim() === '22%'`, '22% before 320 overflow');
      await setVp(320, 568, true);
      const moreOk = await ev<{ ov: string; inBar: boolean; count: string; pip: string }>(`
        const more = document.getElementById('imp-wb-nav-customize');
        const bd = more.querySelector('imp-badge[data-part="count"]');
        const pip = more.querySelector('.imp-wb-slot-pip');
        return {
          ov: more.dataset.overflow || '',
          inBar: Boolean(document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="quota"]')),
          count: bd && !bd.hidden ? (bd.textContent || '').trim() : '',
          pip: pip && !pip.hidden ? (pip.getAttribute('data-glyph') || '') : '',
        };
      `);
      assert.equal(moreOk.ov, 'true');
      assert.equal(moreOk.inBar, false, 'quota overflows into More at 320px');
      assert.equal(moreOk.count, '', 'ok 22% quota adds 0 to More count badge');
      assert.equal(moreOk.pip, '', 'ok 22% quota adds no More pip');
      await clickSelector('#imp-wb-nav-customize');
      await waitFor(`Boolean(document.querySelector('imp-row[data-nav-overflow-id="quota"] [data-imp-dial]'))`, 'More sheet quota gauge');
      const moreRow = await ev<{ text: string; display: string; trailing: string; dx: number; dy: number; rowH: number }>(`
        const row = document.querySelector('imp-row[data-nav-overflow-id="quota"]');
        const d = row.querySelector('[data-imp-dial]');
        const sr = d.querySelector('[data-part="dial"]').getBoundingClientRect();
        const pr = d.querySelector('[data-part="dial-pct"]').getBoundingClientRect();
        const tr = row.querySelector('imp-badge[data-slot="trailing"]');
        return {
          text: (d.querySelector('[data-part="dial-pct"]')?.textContent || '').trim(),
          display: getComputedStyle(d).display,
          trailing: tr ? (tr.textContent || '').trim() : '',
          dx: Math.abs((pr.left + pr.width / 2) - (sr.left + sr.width / 2)),
          dy: Math.abs((pr.top + pr.height / 2) - (sr.top + sr.height / 2)),
          rowH: row.getBoundingClientRect().height,
        };
      `);
      assert.equal(moreRow.text, '22%');
      assert.match(moreRow.display, /^(?:inline-)?grid$/);
      assert.equal(moreRow.trailing, '');
      assert.ok(moreRow.dx <= 1 && moreRow.dy <= 1, `More row gauge centered: ${JSON.stringify(moreRow)}`);
      assert.ok(moreRow.rowH <= 56, `More row mobile height ${moreRow.rowH}px`);
      await shot('quota-gauge-320-more.png');
      await pressKey('Escape', 'Escape', 27);
      await waitFor(`!document.querySelector('imp-sheet[data-part="nav-more-overlay"][open]')`, 'More sheet closed on Escape');

      // Seamless upgrade to models.quota_pill on click -> /?view=quota at 443x862.
      await setVp(443, 862, true);
      const beforeUp = await inspectDial();
      await clickSelector('button[data-slot-id="quota"]');
      await waitFor(`Boolean(document.querySelector('[data-widget="workbench.nav"] imp-models-quota-pill [data-imp-dial]')) && document.querySelector('[data-widget="workbench.nav"] imp-models-quota-pill [data-part="dial-pct"]')?.textContent?.trim() === '22%'`, 'upgraded models.quota_pill 22%');
      const afterUp = await inspectDial();
      assert.ok(Math.abs(afterUp.stageCx - beforeUp.stageCx) <= 1, `upgrade cx ${beforeUp.stageCx} -> ${afterUp.stageCx}`);
      assert.ok(Math.abs(afterUp.stageCy - beforeUp.stageCy) <= 1, `upgrade cy ${beforeUp.stageCy} -> ${afterUp.stageCy}`);
      assert.equal(afterUp.stageW, beforeUp.stageW);
      assert.equal(afterUp.stageH, beforeUp.stageH);
      await shot('quota-gauge-443-upgraded.png');

      // EC3: desktop 1440x900 upgraded screenshot + navigate-away live passive pill update.
      await setVp(1440, 900, false);
      await ev('await new Promise((r) => requestAnimationFrame(r));');
      await shot('quota-gauge-1440-upgraded.png');
      await clickSelector('button[data-slot-id="agents"]');
      await waitFor(`location.search.includes('view=agents')`, 'navigated back to agents');
      await setQuota(0.65); // 35% ok
      await waitFor(
        `document.querySelector('[data-widget="workbench.nav"] imp-models-quota-pill [data-part="dial-pct"]')?.textContent?.trim() === '35%'`,
        'passive pill updated live after navigating away from Quota',
      );
      await setVp(443, 862, true);

      // top-status ChromeIndicator.gauge also renders [data-imp-dial] and hides static icon.
      const topGauge = await ev<{ text: string; iconHidden: boolean; pip: string; dx: number }>(`
        const { signal } = await import('@imp/core/reactive.js');
        const wbBase = [...document.querySelectorAll('script[src], link[href]')]
          .map((e) => e.getAttribute('src') || e.getAttribute('href') || '')
          .map((u) => u.match(/\\/plugin-assets\\/workbench\\/[0-9a-f]+/)?.[0] || '')
          .find(Boolean);
        if (!wbBase) throw new Error('workbench plugin-assets base URL not found');
        const { mountWorkbenchTopbar } = await import(wbBase + '/ui/dist/index.js');
        const host = document.createElement('div');
        document.body.append(host);
        const ac = new AbortController();
        mountWorkbenchTopbar(host, {
          view: signal('chat'),
          canGoBack: signal(false),
          breadcrumbs: signal([{ label: 'Chat' }]),
          navigateView: () => {},
          dispatcher: window.__impWorkbench.dispatcher,
          slots: signal([{
            id: 'demo.gauge', plugin: 'demo', region: 'top-status', order: 1, icon: 'gauge', ariaLabel: 'Demo',
            action: { kind: 'view', viewId: 'chat' },
            indicator: signal({ tone: 'warn', gauge: 64, glyph: 'triangle', tooltip: 'Demo: 64%', ariaLabel: 'Demo — 64%' }),
          }]),
          signal: ac.signal,
          feedback: { enabled: signal(true), open: signal(false) },
        });
        await new Promise((r) => requestAnimationFrame(r));
        const b = host.querySelector('button[data-slot-id="demo.gauge"]');
        const svg = b.querySelector('[data-imp-dial] [data-part="dial"]');
        const pct = b.querySelector('[data-imp-dial] [data-part="dial-pct"]');
        const sr = svg.getBoundingClientRect(), pr = pct.getBoundingClientRect();
        const out = {
          text: (pct.textContent || '').trim(),
          iconHidden: Boolean(b.querySelector(':scope > imp-icon')?.hidden),
          pip: b.querySelector('.imp-wb-slot-pip:not([hidden])')?.getAttribute('data-glyph') || '',
          dx: Math.abs((pr.left + pr.width / 2) - (sr.left + sr.width / 2)),
        };
        ac.abort();
        host.remove();
        return out;
      `);
      assert.equal(topGauge.text, '64%');
      assert.equal(topGauge.iconHidden, true);
      assert.equal(topGauge.pip, 'triangle');
      assert.ok(topGauge.dx <= 1);
      assert.deepEqual(errors, [], `unexpected runtime/HTTP errors: ${errors.join(' | ')}`);
    } finally {
      if (probeId) await cdp.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: probeId }).catch(() => {});
      await cdp.send('Network.setBypassServiceWorker', { bypass: false }).catch(() => {});
      await setQuota(null);
      await ev(`window.__impWorkbench?.nav.reset({ silent: true }); document.documentElement.removeAttribute('dir'); delete window.__qStage;`).catch(() => {});
    }
  });
});
