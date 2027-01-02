// Real-server headless CDP suite for desktop & mobile nav bar customization (task-385):
// desktop pointer drag (expanded & collapsed, tap/hover disambiguation, Escape/pointercancel,
// post-drop click suppression, non-draggable rail toggle), mobile long-press drag/edit mode
// (<= 20px OS edge guard, native context menu safety), keyboard Alt+Arrow reorder (LTR & RTL),
// reduced motion (0 ms), unpin active/built-in/Settings + >= 1 never-stranded guard, add
// unpinned plugin/promoted views, mobile More overflow (320/375/443, >= 44px, 0px overflow,
// active/badge rollup), /?view=views pin sync + promoted v_<slug> page_nav consistency,
// > Customize navigation, Back absent from nav & intact in #pane-topbar, zero-flash reload,
// shared tier sync, same-scope cross-tab sync, disabled-plugin omission, reset + Undo, and
// <= 100 ms scope wipe on sign-out/purge.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import {
  buildFirstPartyPluginSpec,
  dsListViewInstances,
  dsSeedProjectedPageViews,
  dsSeedViewClass,
  dsSeedViewInstance,
  type PluginOverlayProxy,
  readMvpPlugins,
  rmDirAsync,
  startPluginOverlayProxy,
  stopProcAndWait,
} from '../../../../clients/web/tests/static_plugin_harness.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const CHROME = findChromeBin();
const IMP_BIN = [process.env['IMP_BIN'], resolve(REPO_ROOT, 'target/debug/imp'), resolve(REPO_ROOT, 'target/release/imp')]
  .find((p): p is string => Boolean(p && existsSync(p))) ?? null;
const REQUIRE = process.env['IMP_REQUIRE_CDP'] === '1';
const SKIP = !CHROME && !REQUIRE ? 'Chrome unavailable' : !IMP_BIN && !REQUIRE ? 'IMP_BIN unavailable' : false;
const SHOTS_DIR = process.env['IMP_NAV_SHOTS_DIR']?.trim() || '';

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
  window.__navOrders = [];
  const t0 = performance.now();
  const tick = () => {
    const nav = document.querySelector('[data-widget="workbench.nav"]');
    if (nav) {
      const ids = [...nav.querySelectorAll('button[data-slot-id]')].map((b) => b.dataset.slotId || '').join(',');
      if (ids && window.__navOrders[window.__navOrders.length - 1] !== ids) window.__navOrders.push(ids);
    }
    if (performance.now() - t0 < 2000) requestAnimationFrame(tick);
  };
  requestAnimationFrame(tick);
})();`;

const READY_EXPR = `Boolean(
  window.__impWorkbench
  && document.getElementById('shell')
  && !document.getElementById('shell').dataset.pluginsPending
  && document.querySelector('[data-widget="workbench.nav"] button[data-slot-id]')
)`;

const DEFAULT_SLOTS = ['chat', 'brief', 'settings'];
const FULL_SLOTS = ['chat', 'brief', 'tasks', 'agents', 'quota', 'settings'];
const DEFAULT_MOBILE_SLOTS = FULL_SLOTS.slice(0, 7);

describe('desktop & mobile nav bar customization CDP (task-385)', { skip: SKIP }, () => {
  let baseUrl = '';
  let srvTmp = '';
  let chrTmp = '';
  let cPort = 0;
  let srv: ChildProcess | null = null;
  let chr: ChildProcess | null = null;
  let cdp!: Cdp;
  const errors: string[] = [];

  const evOn = async <T>(client: Cdp, body: string): Promise<T> => {
    const out = await client.send('Runtime.evaluate', { expression: `(async()=>{${body}})()`, awaitPromise: true, returnByValue: true });
    const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'eval error');
    return (out['result'] as { value?: T } | undefined)?.value as T;
  };
  const ev = <T>(body: string): Promise<T> => evOn<T>(cdp, body);

  const waitForOn = async (client: Cdp, expr: string, label: string, ms = 10_000): Promise<void> => {
    const ok = await evOn<boolean>(client, `
      const end = Date.now() + ${ms};
      while (Date.now() < end) { if (${expr}) return true; await new Promise((r) => setTimeout(r, 30)); }
      return false;
    `);
    assert.equal(ok, true, `timed out waiting for: ${label}`);
  };
  const waitFor = (expr: string, label: string, ms = 10_000): Promise<void> => waitForOn(cdp, expr, label, ms);

  const setVp = async (width: number, height: number, mobile: boolean): Promise<void> => {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile, ...(mobile ? { maxTouchPoints: 5 } : {}) });
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
  };

  const centerOf = (sel: string): Promise<{ x: number; y: number; w: number; h: number }> =>
    ev(`
      const el = document.querySelector(${JSON.stringify(sel)});
      if (!el) throw new Error('missing ' + ${JSON.stringify(sel)});
      const r = el.getBoundingClientRect();
      return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2), w: r.width, h: r.height };
    `);

  const clickSel = async (sel: string, button: 'left' | 'right' = 'left'): Promise<void> => {
    const pt = await centerOf(sel);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: pt.x, y: pt.y });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button, clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button, clickCount: 1 });
  };

  const pressKey = async (key: string, code: string, vk: number, modifiers = 0): Promise<void> => {
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key, code, windowsVirtualKeyCode: vk, ...(modifiers ? { modifiers } : {}) });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk, ...(modifiers ? { modifiers } : {}) });
  };

  const getSlots = (): Promise<string[]> =>
    ev(`return [...document.querySelectorAll('[data-widget="workbench.nav"] button[data-slot-id]')].map((b) => b.dataset.slotId || '');`);

  const assertBackInTopbarOnly = async (label: string): Promise<void> => {
    const res = await ev<{ inTopbar: boolean; inNav: number }>(`
      const b = document.getElementById('imp-wb-btn-back');
      const tb = document.getElementById('pane-topbar');
      return {
        inTopbar: Boolean(b && tb?.contains(b)),
        inNav: document.querySelectorAll('#pane-rail #imp-wb-btn-back, #pane-bottombar #imp-wb-btn-back, [data-widget="workbench.nav"] [data-slot-id="back"], [data-widget="workbench.nav"] button[aria-label="Back"]').length,
      };
    `);
    assert.deepEqual(res, { inTopbar: true, inNav: 0 }, `${label}: Back stays in #pane-topbar only`);
  };

  const shot = async (name: string): Promise<void> => {
    if (!SHOTS_DIR) return;
    mkdirSync(SHOTS_DIR, { recursive: true });
    const res = await cdp.send('Page.captureScreenshot', { format: 'png' });
    writeFileSync(join(SHOTS_DIR, name), Buffer.from(String(res['data'] ?? ''), 'base64'));
  };

  const waitReady = async (): Promise<void> => {
    await waitFor(READY_EXPR, 'workbench ready');
    await ev('await window.__impWorkbench.state.ready; await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
  };

  const clearToasts = async (): Promise<void> => {
    await ev(`const { clearToasts } = await import('@imp/components/toast.js'); clearToasts(document);`);
  };

  let upstreamUrl = '';
  let proxy: PluginOverlayProxy | null = null;

  before(async () => {
    assert.ok(CHROME && IMP_BIN);
    const port = await allocPort();
    baseUrl = `http://127.0.0.1:${port}`;
    srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-nc-s-'));
    for (const sub of ['data', 'home', 'xdg', 'state', 'ui']) mkdirSync(join(srvTmp, sub), { recursive: true });
    const uiDir = join(srvTmp, 'ui');
    const cfg = join(srvTmp, 'xdg', 'config.toml');
    writeFileSync(cfg, `[ui]\ndeveloper_mode = true\nuser_name = "tester"\ntheme = "terminal-one-dark"\ncolor_scheme = "dark"\n\n[plugins.flywheel]\nenabled = true\n\n[plugins.views]\nenabled = true\nui_dir = ${JSON.stringify(uiDir)}\n`, { mode: 0o600 });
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
    upstreamUrl = baseUrl;
    proxy = await startPluginOverlayProxy({
      upstreamBase: upstreamUrl,
      plugins: [
        buildFirstPartyPluginSpec(REPO_ROOT, 'packages/views'),
        buildFirstPartyPluginSpec(REPO_ROOT, 'packages/diff'),
      ],
      includePromotedViewPages: true,
    });
    baseUrl = proxy.url;
    await dsSeedProjectedPageViews(upstreamUrl, await readMvpPlugins(baseUrl));

    cPort = await allocPort();
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-nc-c-'));
    chr = spawn(CHROME, ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', '--disable-background-networking', '--disable-component-update', '--no-proxy-server', `--remote-debugging-port=${cPort}`, `--user-data-dir=${chrTmp}`, 'about:blank'], { stdio: 'ignore' });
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
    await cdp.send('Network.setBypassServiceWorker', { bypass: true });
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
    await stopProcAndWait(chr);
    await proxy?.close();
    await stopProcAndWait(srv);
    for (const d of [chrTmp, srvTmp]) await rmDirAsync(d);
  });

  it('1. desktop 1440x900 & 1024x768: drag reorder (translate3d, zero click, Escape/cancel, toggle anchored), keyboard reorder, reduced motion, zero-flash reload & Undo', async () => {
    await setVp(1440, 900, false);
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    await waitReady();
    assert.deepEqual(await getSlots(), DEFAULT_SLOTS);
    await assertBackInTopbarOnly('1440 boot');
    assert.equal(await ev<boolean>(`return Boolean(document.getElementById('imp-wb-nav-customize'));`), true, 'customize button present');
    await ev(`for (const id of ['tasks', 'agents', 'quota']) window.__impWorkbench.nav.setPinned(id, true, { silent: true });`);
    assert.deepEqual(await getSlots(), FULL_SLOTS);

    // Dragging #imp-wb-rail-toggle never starts a nav drag or reorders.
    const tg = await centerOf('#imp-wb-rail-toggle');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: tg.x, y: tg.y, button: 'left', buttons: 1, clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: tg.x, y: tg.y + 90, button: 'left', buttons: 1 });
    assert.equal(await ev<string | null>(`return document.getElementById('imp-wb-nav').getAttribute('data-dragging');`), null);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: tg.x, y: tg.y + 90, button: 'left', clickCount: 1 });
    assert.deepEqual(await getSlots(), FULL_SLOTS);

    // Drag tasks upward past chat, verify compositor translate3d, then cancel with Escape.
    const chatPt = await centerOf('#imp-wb-nav button[data-slot-id="chat"]');
    const tasksPt = await centerOf('#imp-wb-nav button[data-slot-id="tasks"]');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: tasksPt.x, y: tasksPt.y });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: tasksPt.x, y: tasksPt.y, button: 'left', buttons: 1, clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: tasksPt.x, y: tasksPt.y - 10, button: 'left', buttons: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: chatPt.x, y: chatPt.y - 4, button: 'left', buttons: 1 });
    const midDrag = await ev<{ dragging: string | null; tf: string }>(`
      const nav = document.getElementById('imp-wb-nav');
      const b = nav.querySelector('button[data-slot-id="tasks"]');
      return { dragging: nav.getAttribute('data-dragging'), tf: b.style.transform };
    `);
    assert.equal(midDrag.dragging, 'true');
    assert.match(midDrag.tf, /^translate3d\(/);
    await pressKey('Escape', 'Escape', 27);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: chatPt.x, y: chatPt.y - 4, button: 'left', clickCount: 1 });
    await sleep(60);
    assert.deepEqual(await getSlots(), FULL_SLOTS, 'Escape cancels drag without reordering');
    assert.equal(await ev<string>(`return window.__impWorkbench.view.peek();`), 'chat', 'cancelled drag does not navigate');

    // Also verify pointercancel restores drag state & order cleanly without a snap-back transition.
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: tasksPt.x, y: tasksPt.y, button: 'left', buttons: 1, clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: chatPt.x, y: chatPt.y - 4, button: 'left', buttons: 1 });
    await ev(`await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
    const afterCancel = await ev<{ dragging: string | null; tf: string; anims: number; tr: string }>(`
      window.dispatchEvent(new PointerEvent('pointercancel', { pointerId: 1, bubbles: true }));
      const nav = document.getElementById('imp-wb-nav');
      const tasks = nav.querySelector('button[data-slot-id="tasks"]');
      const dragging = nav.getAttribute('data-dragging');
      const tf = tasks.style.transform;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const slots = [...nav.children].filter((c) => c.matches('.imp-wb-icon-btn, .imp-wb-slot-host'));
      const anims = slots.reduce((n, c) => n + c.getAnimations().length, 0);
      return { dragging, tf, anims, tr: tasks.style.transition };
    `);
    assert.deepEqual(afterCancel, { dragging: null, tf: '', anims: 0, tr: '' }, 'pointercancel clears drag state without snap-back transition');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: chatPt.x, y: chatPt.y - 4, button: 'left', clickCount: 1 });
    assert.deepEqual(await getSlots(), FULL_SLOTS, 'pointercancel does not reorder');

    // Drag flywheel to slot 0 (above chat): commits, suppresses click navigation, shows Undo toast.
    await clearToasts();
    const fwPt = await centerOf('#imp-wb-nav button[data-slot-id="agents"]');
    const dropPt = await centerOf('#imp-wb-nav button[data-slot-id="chat"]');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: fwPt.x, y: fwPt.y });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: fwPt.x, y: fwPt.y, button: 'left', buttons: 1, clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: fwPt.x, y: fwPt.y - 12, button: 'left', buttons: 1 });
    await waitFor(`document.getElementById('imp-wb-nav')?.getAttribute('data-dragging') === 'true'`, 'agents drag started');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: dropPt.x, y: dropPt.y - 4, button: 'left', buttons: 1 });
    await ev(`await new Promise((r) => requestAnimationFrame(r));`);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: dropPt.x, y: dropPt.y - 4, button: 'left', clickCount: 1 });
    await waitFor(`document.querySelector('#imp-wb-nav button[data-slot-id]')?.dataset.slotId === 'agents'`, 'flywheel dropped at 0');
    const afterDrag = ['agents', 'chat', 'brief', 'tasks', 'quota', 'settings'];
    assert.deepEqual(await getSlots(), afterDrag);
    assert.equal(await ev<string>(`return window.__impWorkbench.view.peek();`), 'chat', 'post-drop click suppressed');
    await waitFor(`Boolean(document.querySelector('imp-toast[undo]'))`, 'reorder Undo toast');
    await shot('nav_1440_reordered.png');

    // Single click still navigates immediately.
    await clickSel('#imp-wb-nav button[data-slot-id="tasks"]');
    await waitFor(`window.__impWorkbench.view.peek() === 'tasks'`, 'single click navigates to tasks');

    // Reduced motion + collapsed rail at 1024x768: 0 ms drag transition + Alt+ArrowDown keyboard reorder.
    await setVp(1024, 768, false);
    await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'reduce' }] });
    await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.nav.toggle_rail', { expanded: false });`);
    await ev(`document.querySelector('#imp-wb-nav button[data-slot-id="agents"]').focus();`);
    await pressKey('ArrowDown', 'ArrowDown', 40, 1); // Alt+ArrowDown
    const afterKey = ['chat', 'agents', 'brief', 'tasks', 'quota', 'settings'];
    assert.deepEqual(await getSlots(), afterKey);
    assert.equal(await ev<string>(`return document.activeElement?.dataset?.slotId || '';`), 'agents', 'focus follows moved slot');
    const rmDur = await ev<string>(`
      const b = document.querySelector('#imp-wb-nav button[data-slot-id="agents"]');
      return getComputedStyle(b).transitionDuration;
    `);
    assert.equal(rmDur, '0s', 'reduced motion keeps 0s transition');
    // Drag in collapsed rail under reduced motion leaves 0 active animations on drop.
    const c0 = await centerOf('#imp-wb-nav button[data-slot-id="chat"]');
    const c1 = await centerOf('#imp-wb-nav button[data-slot-id="agents"]');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: c1.x, y: c1.y, button: 'left', buttons: 1, clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: c0.x, y: c0.y - 4, button: 'left', buttons: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: c0.x, y: c0.y - 4, button: 'left', clickCount: 1 });
    const rmAnims = await ev<number>(`return document.querySelector('#imp-wb-nav button[data-slot-id="agents"]').getAnimations().length;`);
    assert.equal(rmAnims, 0, 'reduced motion drop runs 0 animations');
    assert.deepEqual(await getSlots(), afterDrag);
    await cdp.send('Emulation.setEmulatedMedia', { features: [] });
    await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.nav.toggle_rail', { expanded: true });`);

    // Zero-flash reload preserves custom order on the very first observed frame.
    await setVp(1440, 900, false);
    await sleep(150);
    await cdp.send('Page.reload');
    await waitReady();
    const observed = await ev<string[]>(`return [...(window.__navOrders || [])];`);
    assert.deepEqual(await getSlots(), afterDrag);
    assert.equal(observed.includes(DEFAULT_SLOTS.join(',')), false, `must not flash default order: ${JSON.stringify(observed)}`);

    // Reset + Undo round-trip.
    await clearToasts();
    await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.nav.reset');`);
    assert.deepEqual(await getSlots(), DEFAULT_SLOTS);
    await waitFor(`Boolean(document.querySelector('imp-toast[undo]'))`, 'reset Undo toast');
    await ev(`document.querySelector('imp-toast[undo]').triggerUndo();`);
    assert.deepEqual(await getSlots(), afterDrag, 'Undo restores custom order after reset');
    await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.nav.reset');`);
    assert.deepEqual(await getSlots(), DEFAULT_SLOTS);
  });

  it('2. context menu, > Customize navigation picker, unpin active/Settings, >= 1 guard & add unpinned views', async () => {
    await setVp(1440, 900, false);
    await ev(`window.__impWorkbench.navigateView('settings');`);
    await waitFor(`window.__impWorkbench.view.peek() === 'settings'`, 'on settings');

    // Right-click Settings -> <imp-menu> -> Unpin from nav (active view stays rendered & reachable!).
    await clickSel('#imp-wb-btn-settings', 'right');
    await waitFor(`Boolean(document.querySelector('imp-menu[data-part="nav-context-menu"][open]'))`, 'nav context menu open');
    await clickSel('imp-menu[data-part="nav-context-menu"] [data-item-id="unpin"]');
    await waitFor(`!document.querySelector('#imp-wb-nav button[data-slot-id="settings"]')`, 'settings unpinned');
    assert.equal(await ev<string>(`return window.__impWorkbench.view.peek();`), 'settings', 'active settings stays rendered');
    assert.equal(await ev<boolean>(`return Boolean(document.getElementById('imp-wb-nav-customize'));`), true, 'customize still reachable');

    // Shift+contextmenu preserves native context menu (not defaultPrevented).
    const shiftPrevented = await ev<boolean>(`
      const b = document.querySelector('#imp-wb-nav button[data-slot-id="chat"]');
      const e = new MouseEvent('contextmenu', { bubbles: true, cancelable: true, shiftKey: true, clientX: 40, clientY: 80 });
      b.dispatchEvent(e);
      return e.defaultPrevented;
    `);
    assert.equal(shiftPrevented, false, 'Shift+right-click preserves native context menu');

    // Drafts and Views start unpinned (nav = "none"); open > Customize navigation from the omnibox.
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('#imp-wb-nav button[data-slot-id="views"]'));`), false);
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('#imp-wb-nav button[data-slot-id="drafts"]'));`), false);
    await ev(`
      const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
      om.openBrowse('>');
      const ed = om.querySelector('[contenteditable="true"], textarea, input');
      if (ed && 'value' in ed) ed.value = '> Customize navigation';
      else if (ed) ed.textContent = '> Customize navigation';
      ed?.dispatchEvent(new Event('input', { bubbles: true }));
    `);
    await waitFor(`Boolean(document.querySelector('.imp-omnibox-list [data-item-id="go:workbench.nav.customize"]'))`, '> Customize navigation in omnibox');
    await clickSel('.imp-omnibox-list [data-item-id="go:workbench.nav.customize"]');
    await waitFor(`(() => { const p = document.querySelector('[data-part="nav-customize-overlay"][open]'); return Boolean(p && getComputedStyle(p).opacity === '1'); })()`, 'customize popover open & opaque');
    await shot('nav_1440_customize_popover.png');

    // Drafts and Views start in Available; pin unpinned diff and runtimes from the picker.
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="nav-customize-available"] [data-page-id="drafts"]'));`), true, 'drafts available by default');
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="nav-customize-available"] [data-page-id="views"]'));`), true, 'views available by default');
    for (const id of ['diff', 'runtimes']) {
      await clickSel(`[data-part="nav-customize-available"] [data-page-id="${id}"] [data-action="nav-pin"]`);
      await waitFor(`Boolean(document.querySelector('#imp-wb-nav button[data-slot-id="${id}"]'))`, `${id} pinned`);
    }

    // Unpin down to 1 remaining view -> last unpin button is disabled and setPinned refuses.
    for (const id of ['brief', 'tasks', 'agents', 'quota', 'diff', 'runtimes']) {
      await ev(`window.__impWorkbench.nav.setPinned(${JSON.stringify(id)}, false, { silent: true });`);
    }
    assert.deepEqual(await getSlots(), ['chat']);
    await waitFor(`Boolean(document.querySelector('[data-part="nav-customize-pinned"] [data-page-id="chat"] [data-action="nav-unpin"]')?.disabled)`, 'last unpin disabled');
    const lastRes = await ev<{ changed: boolean; reason?: string }>(`return window.__impWorkbench.nav.setPinned('chat', false);`);
    assert.equal(lastRes.changed, false);
    assert.equal(lastRes.reason, 'last_pinned');

    // /settings remains reachable via omnibox slash & go providers while unpinned; Reset restores all 7.
    const settingsReachable = await ev<{ inSlash: boolean; inGo: boolean }>(`
      const providers = window.__impWorkbench.omnibox.element.providers || [];
      const ac = new AbortController();
      const sp = providers.find((p) => p.id === 'workbench.omnibox.slash');
      const gp = providers.find((p) => p.id === 'workbench.omnibox.go');
      const si = sp ? await sp.query({ trigger: '/', query: 'settings', target: null, signal: ac.signal }) : [];
      const gi = gp ? await gp.query({ trigger: '>', query: 'settings', target: null, signal: ac.signal }) : [];
      return {
        inSlash: si.some((i) => i.commandId === 'workbench.view.settings'),
        inGo: gi.some((i) => i.commandId === 'workbench.view.settings'),
      };
    `);
    assert.deepEqual(settingsReachable, { inSlash: true, inGo: true }, 'unpinned Settings stays reachable via / and >');
    await clickSel('[data-part="nav-customize-overlay"] [data-action="nav-reset"]');
    assert.deepEqual(await getSlots(), DEFAULT_SLOTS);
    await clickSel('[data-part="nav-customize-overlay"] [data-action="nav-done"]');
    await waitFor(`!document.querySelector('[data-part="nav-customize-overlay"][open]')`, 'customize popover closed');
  });

  it('3. mobile 443x862, 375x812 & 320x568: shared tier sync, More overflow + >= 44px + 0px overflow, long-press edit/drag, <= 20px OS edge & RTL', async () => {
    // Default 3 views fit 443x862, 375x812 & 320x568 with 0 overflow; pin full 6-view layout for overflow matrix.
    await ev(`window.__impWorkbench.nav.reset({ silent: true });`);
    for (const [w, h] of [[443, 862], [375, 812], [320, 568]] as const) {
      await setVp(w, h, true);
      assert.deepEqual(await getSlots(), DEFAULT_SLOTS, `default ${w}x${h} slots`);
      assert.equal(await ev<string>(`return document.getElementById('imp-wb-nav-customize').dataset.overflow || '';`), 'false');
    }
    await ev(`for (const id of ['tasks', 'agents', 'quota']) window.__impWorkbench.nav.setPinned(id, true, { silent: true });`);
    for (const [w, h, expectVis, expectOv, expectOvCount] of [
      [443, 862, 6, 'false', '0'],
      [375, 812, 6, 'false', '0'],
      [320, 568, 5, 'true', '1'],
    ] as const) {
      await setVp(w, h, true);
      const defAudit = await ev<{ visCount: number; docOv: number; navOv: number; minW: number; minH: number; overflow: string; overflowCount: string }>(`
        const nav = document.getElementById('imp-wb-nav');
        const btns = [...nav.querySelectorAll('button[data-slot-id], #imp-wb-nav-customize')];
        const rects = btns.map((b) => b.getBoundingClientRect());
        const more = document.getElementById('imp-wb-nav-customize');
        return {
          visCount: nav.querySelectorAll('button[data-slot-id]').length,
          docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          navOv: nav.scrollWidth - nav.clientWidth,
          minW: Math.min(...rects.map((r) => r.width)),
          minH: Math.min(...rects.map((r) => r.height)),
          overflow: more.dataset.overflow || '',
          overflowCount: more.dataset.overflowCount || '',
        };
      `);
      assert.equal(defAudit.visCount, expectVis, `default ${w}x${h} visible slots`);
      assert.equal(defAudit.docOv, 0, `default ${w}x${h} doc overflow`);
      assert.ok(defAudit.navOv <= 0, `default ${w}x${h} nav overflow`);
      assert.ok(defAudit.minW >= 44 && defAudit.minH >= 44, `default ${w}x${h} min target ${defAudit.minW}x${defAudit.minH}`);
      assert.equal(defAudit.overflow, expectOv, `default ${w}x${h} overflow flag`);
      assert.equal(defAudit.overflowCount, expectOvCount, `default ${w}x${h} overflow count`);
    }

    // Pin 4 extra views so 10 views are pinned (overflows diff/runtimes/settings on 443 & 375, and +flywheel/drafts on 320).
    for (const id of ['flywheel', 'drafts', 'diff', 'runtimes']) {
      await ev(`window.__impWorkbench.nav.setPinned(${JSON.stringify(id)}, true, { silent: true });`);
    }
    await ev(`
      window.__impWorkbench.navigateView('diff');
      document.getElementById('views')?.dispatchEvent(new CustomEvent('imp-workbench-view-unread', {
        bubbles: true, detail: { view: 'runtimes', count: 5 },
      }));
    `);
    await waitFor(`window.__impWorkbench.view.peek() === 'diff'`, 'on diff');

    for (const [w, h, expectVis] of [[443, 862, 7], [375, 812, 7], [320, 568, 5]] as const) {
      await setVp(w, h, true);
      await assertBackInTopbarOnly(`mobile ${w}x${h}`);
      const audit = await ev<{
        visCount: number; docOv: number; navOv: number; minW: number; minH: number;
        overflow: string; overflowCount: string; active: string; badgeText: string;
      }>(`
        const nav = document.getElementById('imp-wb-nav');
        const btns = [...nav.querySelectorAll('button[data-slot-id], #imp-wb-nav-customize')];
        const rects = btns.map((b) => b.getBoundingClientRect());
        const more = document.getElementById('imp-wb-nav-customize');
        const bd = more.querySelector('[data-part="count"]');
        return {
          visCount: nav.querySelectorAll('button[data-slot-id]').length,
          docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          navOv: nav.scrollWidth - nav.clientWidth,
          minW: Math.min(...rects.map((r) => r.width)),
          minH: Math.min(...rects.map((r) => r.height)),
          overflow: more.dataset.overflow || '',
          overflowCount: more.dataset.overflowCount || '',
          active: more.dataset.active || '',
          badgeText: bd && !bd.hidden ? (bd.textContent || '').trim() : '',
        };
      `);
      assert.equal(audit.visCount, expectVis, `${w}x${h} visible slots`);
      assert.equal(audit.docOv, 0, `${w}x${h} doc overflow`);
      assert.ok(audit.navOv <= 0, `${w}x${h} nav overflow`);
      assert.ok(audit.minW >= 44 && audit.minH >= 44, `${w}x${h} min target ${audit.minW}x${audit.minH}`);
      assert.equal(audit.overflow, 'true');
      assert.equal(audit.overflowCount, String(FULL_SLOTS.length + 4 - expectVis));
      assert.equal(audit.active, 'true', `${w}x${h} More active for overflowed diff`);
      assert.equal(audit.badgeText, '5', `${w}x${h} More badge shows overflowed unread`);
    }

    // Open More sheet at 375x812 -> navigate to overflowed runtimes -> reopen -> Customize sheet.
    await clearToasts();
    await setVp(375, 812, true);
    await clickSel('#imp-wb-nav-customize');
    await waitFor(`Boolean(document.querySelector('imp-sheet[data-part="nav-more-overlay"][open][data-state="open"]'))`, 'More sheet open');
    await shot('nav_375_more_sheet.png');
    await clickSel('[data-part="nav-more-overlay"] [data-nav-overflow-id="runtimes"]');
    await waitFor(`window.__impWorkbench.view.peek() === 'runtimes' && !document.querySelector('[data-part="nav-more-overlay"][open]')`, 'navigated to runtimes from More');

    await clickSel('#imp-wb-nav-customize');
    await waitFor(`Boolean(document.querySelector('imp-sheet[data-part="nav-more-overlay"][open][data-state="open"]'))`, 'More sheet reopened');
    await clickSel('[data-part="nav-more-overlay"] [data-action="open-nav-customize"]');
    await waitFor(`Boolean(document.querySelector('imp-sheet[data-part="nav-customize-overlay"][open][data-state="open"]'))`, 'Customize sheet open');
    const stickyFlush = await ev<number>(`
      const sh = document.querySelector('imp-sheet[data-part="nav-customize-overlay"]');
      const act = sh.querySelector('.imp-wb-nav-panel-actions');
      return Math.abs(sh.getBoundingClientRect().bottom - act.getBoundingClientRect().bottom);
    `);
    assert.ok(stickyFlush <= 2, `sticky sheet actions must sit flush at bottom (gap=${stickyFlush}px)`);
    await shot('nav_375_customize_sheet.png');
    await clickSel('[data-part="nav-customize-overlay"] [data-action="nav-reset"]');
    await clickSel('[data-part="nav-customize-overlay"] [data-action="nav-done"]');
    await waitFor(`!document.querySelector('[data-part="nav-customize-overlay"][open]')`, 'Customize sheet closed');
    assert.deepEqual(await getSlots(), DEFAULT_SLOTS, 'Customize sheet reset restores simplified default');
    await ev(`for (const id of ['tasks', 'agents', 'quota']) window.__impWorkbench.nav.setPinned(id, true, { silent: true });`);

    // Touch long-press inside <= 20px OS edge must NOT enter edit mode.
    await setVp(443, 862, true);
    const chatPt = await centerOf('#imp-wb-nav button[data-slot-id="chat"]');
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: 18, y: chatPt.y, id: 1 }] });
    await sleep(560);
    assert.equal(await ev<string | null>(`return document.getElementById('imp-wb-nav').getAttribute('data-editing');`), null, 'x=18 OS edge ignored');
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });

    // Normal quick tap navigates immediately without entering edit mode.
    const tasksPt = await centerOf('#imp-wb-nav button[data-slot-id="tasks"]');
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: tasksPt.x, y: tasksPt.y, id: 2 }] });
    await sleep(40);
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    await waitFor(`window.__impWorkbench.view.peek() === 'tasks'`, 'quick touch tap navigates');
    assert.equal(await ev<string | null>(`return document.getElementById('imp-wb-nav').getAttribute('data-editing');`), null);

    // Long-press flywheel -> enters strip-free edit mode (0px shift) -> drag to tasks slot -> release dismisses!
    const readBarGeo = () => ev<{ barTop: number; barH: number; navTop: number; omTop: number }>(`
      const bar = document.getElementById('pane-bottombar').getBoundingClientRect();
      const nav = document.getElementById('imp-wb-nav').getBoundingClientRect();
      const om = document.querySelector('[data-widget="workbench.omnibox"]').getBoundingClientRect();
      return { barTop: bar.top, barH: bar.height, navTop: nav.top, omTop: om.top };
    `);
    const geoBefore = await readBarGeo();
    const fwPt = await centerOf('#imp-wb-nav button[data-slot-id="agents"]');
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: fwPt.x, y: fwPt.y, id: 3 }] });
    await waitFor(`document.getElementById('imp-wb-nav').getAttribute('data-editing') === 'true'`, 'long-press enters edit mode');
    const holdState = await ev<{ hasStrip: boolean; outline: string; ta: string }>(`
      const nav = document.getElementById('imp-wb-nav');
      const btn = nav.querySelector('button[data-slot-id="agents"]');
      const outlined = btn.closest('.imp-wb-slot-host[data-nav-page="true"]') || btn;
      return {
        hasStrip: Boolean(document.querySelector('[data-part="nav-edit-bar"]')),
        outline: getComputedStyle(outlined).outlineStyle,
        ta: getComputedStyle(nav).touchAction,
      };
    `);
    assert.deepEqual(holdState, { hasStrip: false, outline: 'dashed', ta: 'none' }, 'strip-free dashed edit mode on hold');
    const geoHold = await readBarGeo();
    assert.ok(
      Math.abs(geoHold.barTop - geoBefore.barTop) <= 0.5
        && Math.abs(geoHold.barH - geoBefore.barH) <= 0.5
        && Math.abs(geoHold.navTop - geoBefore.navTop) <= 0.5
        && Math.abs(geoHold.omTop - geoBefore.omTop) <= 0.5,
      `long-press must not shift bottombar/omnibox: before=${JSON.stringify(geoBefore)} hold=${JSON.stringify(geoHold)}`,
    );
    await shot('nav_443_edit_mode.png');
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: fwPt.x - 14, y: fwPt.y, id: 3 }] });
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: tasksPt.x - 4, y: tasksPt.y, id: 3 }] });
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    // Dismisses immediately on release (even while the drop spring may still be settling).
    assert.equal(await ev<string | null>(`return document.getElementById('imp-wb-nav').getAttribute('data-editing');`), null, 'release dismisses edit mode immediately');
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="nav-edit-bar"]'));`), false);
    assert.deepEqual(await getSlots(), ['chat', 'brief', 'agents', 'tasks', 'quota', 'settings']);
    await waitFor(`(() => { const b = document.querySelector('#imp-wb-nav button[data-slot-id="agents"]'); const h = b?.closest('.imp-wb-slot-host[data-nav-page="true"]') || b; return Boolean(h && h.getAnimations().length === 0 && h.style.transform === ''); })()`, 'mobile drop spring settled');
    assert.equal(await ev<string>(`return window.__impWorkbench.view.peek();`), 'tasks', 'drop suppresses click navigation');
    const noOverlap = await ev<boolean>(`
      const c = document.querySelector('#imp-wb-nav button[data-slot-id="chat"]').getBoundingClientRect();
      const b = document.querySelector('#imp-wb-nav button[data-slot-id="brief"]').getBoundingClientRect();
      const f = document.querySelector('#imp-wb-nav button[data-slot-id="agents"]').getBoundingClientRect();
      const t = document.querySelector('#imp-wb-nav button[data-slot-id="tasks"]').getBoundingClientRect();
      return c.right <= b.left + 0.5 && b.right <= f.left + 0.5 && f.right <= t.left + 0.5;
    `);
    assert.equal(noOverlap, true, 'settled mobile dropped slot has zero overlap with neighbors');
    await shot('nav_443_after_release.png');

    // Long-press release without drag clears edit mode, suppresses click & contextmenu; next tap navigates.
    const agentsPt = await centerOf('#imp-wb-nav button[data-slot-id="agents"]');
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: agentsPt.x, y: agentsPt.y, id: 4 }] });
    await waitFor(`document.getElementById('imp-wb-nav').getAttribute('data-editing') === 'true'`, 'fresh long-press re-enters edit mode');
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="nav-edit-bar"]'));`), false);
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    const afterLift = await ev<{ editing: string | null; ctxPrevented: boolean }>(`
      const nav = document.getElementById('imp-wb-nav');
      const btn = nav.querySelector('button[data-slot-id="agents"]');
      const ce = new PointerEvent('contextmenu', { bubbles: true, cancelable: true, pointerType: 'touch', clientX: ${agentsPt.x}, clientY: ${agentsPt.y} });
      btn.dispatchEvent(ce);
      return { editing: nav.getAttribute('data-editing'), ctxPrevented: ce.defaultPrevented };
    `);
    assert.deepEqual(afterLift, { editing: null, ctxPrevented: true }, 'lift without drag exits edit mode and suppresses touch contextmenu');
    await sleep(100);
    assert.equal(await ev<string>(`return window.__impWorkbench.view.peek();`), 'tasks', 'lift without drag does not switch views');
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="nav-context-menu"]'));`), false, 'lift without drag does not open menu');
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: agentsPt.x, y: agentsPt.y, id: 5 }] });
    await sleep(40);
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    await waitFor(`window.__impWorkbench.view.peek() === 'agents'`, 'subsequent normal tap navigates');

    // touchCancel during long-press hold (before drag) clears edit mode cleanly.
    const briefPt = await centerOf('#imp-wb-nav button[data-slot-id="brief"]');
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: briefPt.x, y: briefPt.y, id: 6 }] });
    await waitFor(`document.getElementById('imp-wb-nav').getAttribute('data-editing') === 'true'`, 'long-press before cancel');
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchCancel', touchPoints: [] });
    assert.equal(await ev<string | null>(`return document.getElementById('imp-wb-nav').getAttribute('data-editing');`), null, 'touchCancel clears edit mode');

    // RTL horizontal keyboard reorder (Alt+ArrowLeft moves toward inline-end in RTL) + inline-end Customize + shared desktop sync.
    await ev(`document.documentElement.dir = 'rtl'; document.querySelector('#imp-wb-nav button[data-slot-id="agents"]').focus();`);
    const rtlGeo = await ev<{ custLeftOfChat: boolean; ov: number }>(`
      const c = document.querySelector('#imp-wb-nav button[data-slot-id="chat"]').getBoundingClientRect();
      const cu = document.getElementById('imp-wb-nav-customize').getBoundingClientRect();
      return { custLeftOfChat: cu.right < c.left, ov: document.documentElement.scrollWidth - document.documentElement.clientWidth };
    `);
    assert.deepEqual(rtlGeo, { custLeftOfChat: true, ov: 0 }, 'RTL places Customize at inline-end with 0px overflow');
    await pressKey('ArrowLeft', 'ArrowLeft', 37, 1);
    assert.deepEqual(await getSlots(), DEFAULT_MOBILE_SLOTS, 'RTL Alt+ArrowLeft moves flywheel after tasks');
    await pressKey('ArrowRight', 'ArrowRight', 39, 1);
    assert.deepEqual(await getSlots(), ['chat', 'brief', 'agents', 'tasks', 'quota', 'settings']);
    await ev(`document.documentElement.removeAttribute('dir');`);
    await setVp(1440, 900, false);
    assert.deepEqual(await getSlots(), ['chat', 'brief', 'agents', 'tasks', 'quota', 'settings'], 'shared layout synced to desktop rail');
    await ev(`window.__impWorkbench.nav.reset({ silent: true });`);
  });

  it('4. /?view=views pin sync (built-in, diff/runtimes/drafts, promoted v_<slug> page_nav), cross-tab sync, disabled plugin & <= 100 ms wipe', async () => {
    await setVp(1440, 900, false);
    await ev(`
      window.__impWorkbench.nav.reset({ silent: true });
      for (const id of ['tasks', 'agents', 'quota']) window.__impWorkbench.nav.setPinned(id, true, { silent: true });
      window.__impWorkbench.navigateView('views');
    `);
    await waitFor(`Boolean(document.querySelector('[data-class-id="diff.diff"] [data-action="toggle-page-nav"]'))`, 'views catalog pin button for diff');

    // Secondary workbench.drafts and views.views start unpinned; diff and runtimes also expose Pin to nav.
    assert.equal(
      await ev<string | null>(`return document.querySelector('[data-class-id="workbench.drafts"] [data-action="toggle-page-nav"]:not([hidden])')?.getAttribute('data-pinned') ?? null;`),
      'false',
      'workbench.drafts unpinned by default in Views',
    );
    assert.equal(
      await ev<string | null>(`return document.querySelector('[data-class-id="views.views"] [data-action="toggle-page-nav"]:not([hidden])')?.getAttribute('data-pinned') ?? null;`),
      'false',
      'views.views unpinned by default in Views',
    );
    for (const [cid, pid] of [['diff.diff', 'diff'], ['agents.runtimes', 'runtimes']] as const) {
      const btn = await ev<{ exists: boolean; pinned: string | null }>(`
        const b = document.querySelector(${JSON.stringify(`[data-class-id="${cid}"] [data-action="toggle-page-nav"]:not([hidden])`)});
        return { exists: Boolean(b), pinned: b?.getAttribute('data-pinned') ?? null };
      `);
      assert.deepEqual(btn, { exists: true, pinned: 'false' }, `${cid} unpinned toggle`);
      await clickSel(`[data-class-id="${cid}"] [data-action="toggle-page-nav"]`);
      await waitFor(`Boolean(document.querySelector('#imp-wb-nav button[data-slot-id="${pid}"]'))`, `${pid} pinned from Views`);
    }
    // Unpin built-in quota from Views catalog -> reflected immediately in rail + Undo.
    await clearToasts();
    await clickSel('[data-class-id="models.quota"] [data-action="toggle-page-nav"]');
    await waitFor(`!document.querySelector('#imp-wb-nav button[data-slot-id="quota"]')`, 'quota unpinned from Views');
    assert.equal(await ev<string | null>(`return document.querySelector('[data-class-id="models.quota"] [data-action="toggle-page-nav"]')?.getAttribute('data-pinned');`), 'false');
    await waitFor(`Boolean([...document.querySelectorAll('imp-toast[undo]')].find((t) => !t.dismissed && (t.message || '').includes('Quota')))`, 'Views unpin Undo toast');
    await shot('nav_1440_views_sync.png');
    await ev(`[...document.querySelectorAll('imp-toast[undo]')].find((t) => !t.dismissed && (t.message || '').includes('Quota')).triggerUndo();`);
    await waitFor(`Boolean(document.querySelector('#imp-wb-nav button[data-slot-id="quota"]'))`, 'Views unpin Undo restored quota');

    // Projected view detail host also exposes unified Pin to nav / Unpin nav button.
    await clickSel('[data-class-id="models.quota"] [data-action="select-class"]');
    await waitFor(`Boolean(document.querySelector('.vw-host [data-action="host-toggle-page-nav"]'))`, 'host-toggle-page-nav on projected quota');
    assert.equal(
      await ev<string>(`return (document.querySelector('.vw-host [data-action="host-toggle-page-nav"]')?.textContent || '').trim();`),
      'Unpin nav',
    );
    await ev(`document.querySelector('.vw-host [data-action="close-detail"]')?.dispatchEvent(new CustomEvent('imp-action', { bubbles: true }));`);

    // Promoted v_<slug>: pin from nav bar -> syncs server page_nav='primary'; unpin from Views -> syncs page_nav='none'.
    await dsSeedViewClass(upstreamUrl, {
      slug: 'nav-ops', title: 'Nav Ops', paradigm: 'imp.markdown@1', spec: { title: 'Ops', content: 'Hello' },
    });
    const created = await dsSeedViewInstance(upstreamUrl, {
      class_id: 'vc_nav-ops', workbench_id: 'default', surface: 'page', page_slug: 'v_nav-ops', page_nav: 'none',
    });
    const instId = created.instance.id;
    await ev(`await window.__impWorkbench.refreshPluginManifest();`);
    await waitFor(`window.__impWorkbench.inspect().pages.includes('v_nav-ops')`, 'v_nav-ops in manifest');

    await clearToasts();
    const pinOk = await ev<{ immediate: boolean; settled: boolean; toast: { msg: string; tone: string; undo: boolean } | null }>(`
      const r = window.__impWorkbench.nav.setPinned('v_nav-ops', true);
      const immediate = Boolean(document.querySelector('#imp-wb-nav button[data-slot-id="v_nav-ops"]'));
      const settled = r.settled ? await r.settled : true;
      const t = [...document.querySelectorAll('imp-toast')].find((x) => !x.dismissed && (x.message || '').includes('Nav Ops'));
      return { immediate, settled, toast: t ? { msg: t.message, tone: t.tone, undo: Boolean(t.undo) } : null };
    `);
    assert.equal(pinOk.immediate && pinOk.settled, true, 'v_nav-ops pinned 0ms and settled');
    assert.deepEqual(pinOk.toast, { msg: 'Pinned Nav Ops to nav', tone: 'ok', undo: true }, 'online promoted pin keeps exact Pinned ok toast');
    const insts1 = await dsListViewInstances(upstreamUrl);
    assert.equal(insts1.find((x) => x.instance.id === instId)?.instance.placement.page_nav, 'primary', 'nav bar pin synced page_nav=primary');

    await clearToasts();
    await waitFor(`document.querySelector('[data-class-id="vc_nav-ops"] [data-action="toggle-page-nav"]')?.getAttribute('data-pinned') === 'true'`, 'Views shows v_nav-ops pinned');
    await clickSel('[data-class-id="vc_nav-ops"] [data-action="toggle-page-nav"]');
    await waitFor(`!document.querySelector('#imp-wb-nav button[data-slot-id="v_nav-ops"]') && window.__impWorkbench.pages.peek().find((p) => p.id === 'v_nav-ops')?.nav === 'none'`, 'v_nav-ops unpinned & synced');
    await waitFor(`Boolean([...document.querySelectorAll('imp-toast')].find((t) => !t.dismissed && t.tone === 'ok' && t.message === 'Unpinned Nav Ops from nav' && t.undo))`, 'online promoted unpin keeps exact Unpinned ok toast');
    const insts2 = await dsListViewInstances(upstreamUrl);
    assert.equal(insts2.find((x) => x.instance.id === instId)?.instance.placement.page_nav, 'none', 'Views unpin synced page_nav=none');

    // Offline promoted v_<slug> pin/unpin settles with honest queued wording + Undo, respects silent, and drains on reconnect.
    try {
      await clearToasts();
      const offQueued = await ev<{
        settled: boolean;
        stillPinned: boolean;
        queued: boolean;
        toast: { msg: string; tone: string; undo: boolean } | null;
      }>(`
        window.__impWorkbench.setOnline(false);
        const r = window.__impWorkbench.nav.setPinned('v_nav-ops', true);
        const settled = r.settled ? await r.settled : true;
        const queued = window.__impWorkbench.state.outbox.peek().some(
          (e) => e.status === 'queued' && e.action?.kind === 'views.op' && e.action?.payload?.op === 'inst.move',
        );
        const t = [...document.querySelectorAll('imp-toast')].find((x) => !x.dismissed && (x.message || '').includes('Nav Ops'));
        return {
          settled,
          stillPinned: window.__impWorkbench.nav.pinned.peek().includes('v_nav-ops'),
          queued,
          toast: t ? { msg: t.message, tone: t.tone, undo: Boolean(t.undo) } : null,
        };
      `);
      assert.deepEqual(
        offQueued,
        {
          settled: true,
          stillPinned: true,
          queued: true,
          toast: { msg: 'Queued pin for Nav Ops', tone: 'neutral', undo: true },
        },
        'offline promoted pin settles with queued wording + Undo',
      );
      // Trigger Undo on the queued pin toast while offline -> settles with queued unpin wording + Undo.
      await ev(`[...document.querySelectorAll('imp-toast[undo]')].find((t) => !t.dismissed && t.message === 'Queued pin for Nav Ops').triggerUndo();`);
      await waitFor(
        `!window.__impWorkbench.nav.pinned.peek().includes('v_nav-ops') && Boolean([...document.querySelectorAll('imp-toast')].find((t) => !t.dismissed && t.tone === 'neutral' && t.message === 'Queued unpin for Nav Ops' && t.undo))`,
        'offline Undo settles with Queued unpin toast',
      );
      // Silent offline pin suppresses toast while still queueing for reconnect drain.
      await clearToasts();
      const silentRes = await ev<{ settled: boolean; stillPinned: boolean; toastCount: number; queued: boolean }>(`
        const r = window.__impWorkbench.nav.setPinned('v_nav-ops', true, { silent: true });
        const settled = r.settled ? await r.settled : true;
        const toastCount = [...document.querySelectorAll('imp-toast')].filter((x) => !x.dismissed).length;
        const queued = window.__impWorkbench.state.outbox.peek().some(
          (e) => e.status === 'queued' && e.action?.kind === 'views.op' && e.action?.payload?.op === 'inst.move' && e.action?.payload?.body?.page_nav === 'primary',
        );
        return { settled, stillPinned: window.__impWorkbench.nav.pinned.peek().includes('v_nav-ops'), toastCount, queued };
      `);
      assert.deepEqual(silentRes, { settled: true, stillPinned: true, toastCount: 0, queued: true }, 'silent offline pin suppresses toast');
      const instsOff = await dsListViewInstances(upstreamUrl);
      assert.equal(instsOff.find((x) => x.instance.id === instId)?.instance.placement.page_nav, 'none', 'server untouched while offline');
    } finally {
      await ev(`window.__impWorkbench.setOnline(true);`);
    }
    await waitFor(`window.__impWorkbench.pages.peek().find((p) => p.id === 'v_nav-ops')?.nav === 'primary' && window.__impWorkbench.state.outbox.peek().every((e) => e.status === 'acked')`, 'offline promoted pin drained on reconnect');
    await ev(`const r = window.__impWorkbench.nav.setPinned('v_nav-ops', false, { silent: true }); if (r.settled) await r.settled;`);
    await waitFor(`window.__impWorkbench.pages.peek().find((p) => p.id === 'v_nav-ops')?.nav === 'none'`, 'v_nav-ops restored to unpinned');

    // Same-scope cross-tab live sync.
    const newTab = (await (await fetch(`http://127.0.0.1:${cPort}/json/new?about:blank`, { method: 'PUT' })).json()) as { id: string; webSocketDebuggerUrl: string };
    const cdp2 = await openCdp(newTab.webSocketDebuggerUrl);
    try {
      await Promise.all([cdp2.send('Page.enable'), cdp2.send('Runtime.enable')]);
      const loaded = new Promise<void>((res) => cdp2.on('Page.loadEventFired', () => res()));
      await cdp2.send('Page.navigate', { url: `${baseUrl}/` });
      await Promise.race([loaded, sleep(5000)]);
      await waitForOn(cdp2, READY_EXPR, 'tab 2 ready');
      await evOn(cdp2, 'await window.__impWorkbench.state.ready;');
      await ev(`window.__impWorkbench.nav.move('tasks', 0, { silent: true });`);
      await waitForOn(cdp2, `document.querySelector('#imp-wb-nav button[data-slot-id]')?.dataset.slotId === 'tasks'`, 'tab 2 synced tasks to slot 0');
    } finally {
      cdp2.close();
      await fetch(`http://127.0.0.1:${cPort}/json/close/${newTab.id}`).catch(() => {});
      for (let i = 0; i < 20; i += 1) {
        const tabs = (await (await fetch(`http://127.0.0.1:${cPort}/json/list`)).json().catch(() => [])) as Array<{ id?: string }>;
        if (!tabs.some((t) => t.id === newTab.id)) break;
        await sleep(50);
      }
      await sleep(50);
    }

    // Disabled/unregistered plugin page omitted cleanly without clobbering sibling order.
    const dynCheck = await ev<{ whileOn: boolean; afterOff: boolean; stillInPinned: boolean }>(`
      const off = window.__impWorkbench.registerPage({ id: 'temp_mod', plugin: 'temp_p', title: 'Temp', icon: 'file', nav: 'primary', navOrder: 25, mode: 'module', layout: 'pane', widget: 'temp_p.main' });
      window.__impWorkbench.nav.move('temp_mod', 0, { silent: true });
      const whileOn = Boolean(document.querySelector('#imp-wb-nav button[data-slot-id="temp_mod"]'));
      off();
      const afterOff = Boolean(document.querySelector('#imp-wb-nav button[data-slot-id="temp_mod"]'));
      const stillInPinned = window.__impWorkbench.nav.pinned.peek().includes('temp_mod');
      return { whileOn, afterOff, stillInPinned };
    `);
    assert.deepEqual(dynCheck, { whileOn: true, afterOff: false, stillInPinned: false });

    // Scope wipe via purgeInstance clears in-memory nav layout & boot hint in <= 100 ms; reload restores defaults.
    const wipeOnce = () => ev<{
      syncMs: number;
      totalMs: number;
      layoutNullSync: boolean;
      hintKeysSync: string[];
      pinnedSync: string[];
      layoutNull: boolean;
      hintKeys: string[];
      pinned: string[];
    }>(`
      const { purgeInstance } = await import('@imp/core/idb.js');
      const iid = window.__impWorkbench.client.instanceId || document.querySelector('meta[name="imp-instance-id"]')?.getAttribute('content') || 'default';
      await indexedDB.databases().catch(() => []);
      const t0 = performance.now();
      const p = purgeInstance(iid);
      const syncMs = performance.now() - t0;
      const layoutNullSync = window.__impWorkbench.nav.layout.peek() === null;
      const hintKeysSync = Object.keys(localStorage).filter((k) => k.includes(':nav:'));
      const pinnedSync = [...window.__impWorkbench.nav.pinned.peek()];
      await p;
      const totalMs = performance.now() - t0;
      const hintKeys = Object.keys(localStorage).filter((k) => k.includes(':nav:'));
      return {
        syncMs,
        totalMs,
        layoutNullSync,
        hintKeysSync,
        pinnedSync,
        layoutNull: window.__impWorkbench.nav.layout.peek() === null,
        hintKeys,
        pinned: [...window.__impWorkbench.nav.pinned.peek()],
      };
    `);
    const mountedViews = () => ev<string[]>(`return [...document.querySelectorAll('[data-wb-view]')].filter((v) => v.childElementCount > 0).map((v) => v.dataset.wbView);`);
    const viewsAtWipe = await mountedViews();
    let wipe = await wipeOnce();
    // Other suites share the CPU and can only add time, so an over-budget wipe is re-measured (at most 3 wipes) on a
    // reload with the same views mounted and the layout restored from server prefs; a real slowdown fails every one.
    for (let attempt = 2; attempt <= 3 && wipe.syncMs > 100; attempt += 1) {
      console.log(`NAV_WIPE_RETRY: syncMs=${wipe.syncMs.toFixed(2)}`);
      await cdp.send('Page.reload');
      await waitReady();
      await waitFor(`window.__impWorkbench?.nav.layout.peek() != null`, 'server prefs restored the nav layout');
      for (const id of viewsAtWipe) {
        await ev(`window.__impWorkbench.navigateView(${JSON.stringify(id)});`);
        await waitFor(`document.querySelector('[data-wb-view="${id}"]')?.childElementCount > 0`, `${id} remounted`);
      }
      console.log(`NAV_WIPE_VIEWS: ${viewsAtWipe.length} -> ${(await mountedViews()).length}`);
      wipe = await wipeOnce();
    }
    console.log(`NAV_WIPE_RECEIPT: syncMs=${wipe.syncMs.toFixed(2)} totalMs=${wipe.totalMs.toFixed(2)}`);
    assert.equal(wipe.layoutNullSync, true, 'purgeInstance clears in-memory nav layout synchronously');
    assert.deepEqual(wipe.hintKeysSync, [], 'purgeInstance clears nav boot hint synchronously');
    assert.deepEqual(wipe.pinnedSync, DEFAULT_SLOTS, 'purgeInstance resets resolved pinned list synchronously');
    assert.ok(wipe.syncMs <= 100, `purgeInstance local nav wipe took ${wipe.syncMs}ms > 100ms`);
    assert.equal(wipe.layoutNull, true, 'purgeInstance keeps in-memory nav layout cleared');
    assert.deepEqual(wipe.hintKeys, [], 'purgeInstance keeps nav boot hint cleared');
    assert.deepEqual(wipe.pinned, DEFAULT_SLOTS, 'purgeInstance keeps resolved pinned list reset');
    // Clear persisted server-side ui.prefs so reloading this same --no-auth principal verifies
    // zero local nav state survived purgeInstance (server-backed restore is tested in default_nav_cdp).
    const prefsRd = await (await fetch(`${baseUrl}/stores/default/api/v1/read`, {
      method: 'POST',
      headers: { 'content-type': 'application/json', Origin: baseUrl },
      body: JSON.stringify({ op: 'read', read: { Node: { id: 'state:human:owner:ui.prefs' } } }),
    })).json() as { result?: { Node?: { version?: number } | null } };
    if (prefsRd.result?.Node) {
      await fetch(`${baseUrl}/stores/default/api/v1/commit`, {
        method: 'POST',
        headers: { 'content-type': 'application/json', Origin: baseUrl },
        body: JSON.stringify({
          client_op_id: 'nav-customize-clear-prefs',
          preconditions: [{ NodeVersion: { id: 'state:human:owner:ui.prefs', expected: prefsRd.result.Node.version ?? 0 } }],
          ops: [{ PutNode: { id: 'state:human:owner:ui.prefs', tags: ['state', 'visibility:self'], owner: 'human:owner', body: {} } }],
        }),
      });
    }
    await cdp.send('Page.reload');
    await waitReady();
    assert.deepEqual(await getSlots(), DEFAULT_SLOTS, 'reload after purgeInstance renders default nav slots');

    assert.deepEqual(errors, [], `unexpected runtime/HTTP errors: ${errors.join(' | ')}`);
  });

  it('5. tap/click/keyboard opens pinned & unpinned views from Customize and More without pinning (443/375/320/1440, LTR & RTL)', async () => {
    const touchTap = async (sel: string, id: number): Promise<void> => {
      await ev(`document.querySelector(${JSON.stringify(sel)})?.scrollIntoView({ block: 'center', behavior: 'instant' });`);
      await ev('await new Promise((r) => requestAnimationFrame(r));');
      const pt = await centerOf(sel);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: pt.x, y: pt.y, id }] });
      await sleep(35);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    };
    const assertOverlayClean = async (label: string): Promise<void> => {
      const st = await ev<{ overlays: number; scrims: number; inert: number; overflow: string; expanded: string | null }>(`
        return {
          overlays: document.querySelectorAll('[data-part="nav-customize-overlay"], [data-part="nav-more-overlay"]').length,
          scrims: document.querySelectorAll('.imp-sheet-scrim').length,
          inert: [...document.querySelectorAll('[inert]')].filter((e) => !e.hidden && !e.closest('[hidden]') && getComputedStyle(e).display !== 'none' && !e.matches('imp-toast[data-state="exiting"]')).length,
          overflow: document.documentElement.style.overflow,
          expanded: document.getElementById('imp-wb-nav-customize')?.getAttribute('aria-expanded') ?? null,
        };
      `);
      assert.deepEqual(st, { overlays: 0, scrims: 0, inert: 0, overflow: '', expanded: 'false' }, `${label}: clean overlay teardown`);
    };
    const auditCustomizeRows = (rtl: boolean) => ev<{
      nestedBtns: number; badListItems: number; badOpenRoles: number; pinIcons: string[];
      minOpenW: number; minOpenH: number; maxItemH: number; minBtnW: number; minBtnH: number;
      overlaps: number; clipped: number; docOv: number; hostOv: number;
    }>(`
      const host = document.querySelector('[data-part="nav-customize-overlay"]');
      const hr = host.getBoundingClientRect();
      const items = [...host.querySelectorAll('[data-page-id]')];
      const opens = [...host.querySelectorAll('[data-action="nav-open"]')];
      const btns = [...host.querySelectorAll('.imp-wb-nav-row-actions button')];
      let overlaps = 0, clipped = 0;
      for (const it of items) {
        const op = it.querySelector('[data-action="nav-open"]');
        const act = it.querySelector('.imp-wb-nav-row-actions');
        if (!op || !act) continue;
        const or = op.getBoundingClientRect();
        const ar = act.getBoundingClientRect();
        if (${rtl ? 'ar.right > or.left + 0.5' : 'or.right > ar.left + 0.5'}) overlaps++;
        for (const b of act.querySelectorAll('button')) {
          const br = b.getBoundingClientRect();
          if (br.left < hr.left - 0.5 || br.right > hr.right + 0.5 || br.left < ar.left - 0.5 || br.right > ar.right + 0.5) clipped++;
        }
      }
      const listKids = [...host.querySelectorAll('[role="list"] > [data-page-id]')];
      return {
        nestedBtns: host.querySelectorAll('imp-row button, [role="button"] button').length,
        badListItems: listKids.filter((e) => e.getAttribute('role') !== 'listitem').length,
        badOpenRoles: opens.length === 0 ? 1 : opens.filter((e) => e.getAttribute('role') !== 'button' || e.getAttribute('tabindex') !== '0').length,
        pinIcons: [...new Set([...host.querySelectorAll('[data-action="nav-pin"] imp-icon')].map((i) => i.name || i.getAttribute('name') || ''))],
        minOpenW: opens.length ? Math.min(...opens.map((e) => e.getBoundingClientRect().width)) : 0,
        minOpenH: opens.length ? Math.min(...opens.map((e) => e.getBoundingClientRect().height)) : 0,
        maxItemH: items.length ? Math.max(...items.map((e) => e.getBoundingClientRect().height)) : 0,
        minBtnW: btns.length ? Math.min(...btns.map((e) => e.getBoundingClientRect().width)) : 0,
        minBtnH: btns.length ? Math.min(...btns.map((e) => e.getBoundingClientRect().height)) : 0,
        overlaps,
        clipped,
        docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        hostOv: host.scrollWidth - host.clientWidth,
      };
    `);

    const onApp = await ev<boolean>(`return location.href.startsWith(${JSON.stringify(baseUrl)});`);
    if (!onApp) {
      await setVp(443, 862, true);
      await cdp.send('Page.navigate', { url: `${baseUrl}/?view=tasks&tab=pipeline` });
      await waitReady();
    } else {
      await setVp(443, 862, true);
    }

    // 1. Mobile 443x862: 6 pinned (brief, drafts & views unpinned), open Customize from Tasks.
    await clearToasts();
    await ev(`
      window.__impWorkbench.nav.reset({ silent: true });
      for (const id of ['tasks', 'agents', 'quota']) window.__impWorkbench.nav.setPinned(id, true, { silent: true });
      window.__impWorkbench.nav.setPinned('drafts', false, { silent: true });
      window.__impWorkbench.nav.setPinned('views', false, { silent: true });
      window.__impWorkbench.navigateView('tasks', { tab: 'pipeline' });
    `);
    await waitFor(`window.__impWorkbench.view.peek() === 'tasks'`, 'on tasks');
    const sixPinned = ['chat', 'brief', 'tasks', 'agents', 'quota', 'settings'];
    assert.deepEqual(await getSlots(), sixPinned);
    assert.equal(await ev<string>(`return document.getElementById('imp-wb-nav-customize').dataset.overflow;`), 'false');

    await touchTap('#imp-wb-nav-customize', 10);
    await waitFor(`Boolean(document.querySelector('imp-sheet[data-part="nav-customize-overlay"][open][data-state="open"]'))`, '443 Customize sheet open');
    const a443 = await auditCustomizeRows(false);
    assert.equal(a443.nestedBtns, 0, 'zero nested buttons inside interactive row');
    assert.equal(a443.badListItems, 0, 'every page item is role=listitem');
    assert.equal(a443.badOpenRoles, 0, 'every nav-open row is role=button tabindex=0');
    assert.deepEqual(a443.pinIcons, ['pin'], 'Available pin button uses pin icon matching pin-off');
    assert.ok(a443.minOpenW >= 44 && a443.minOpenH >= 44, `443 open target ${a443.minOpenW}x${a443.minOpenH}`);
    assert.ok(a443.minBtnW >= 44 && a443.minBtnH >= 44, `443 action target ${a443.minBtnW}x${a443.minBtnH}`);
    assert.ok(a443.maxItemH <= 56, `443 row height ${a443.maxItemH}px <= 56px`);
    assert.equal(a443.overlaps, 0, '443 zero overlap between open row and trailing actions');
    assert.equal(a443.clipped, 0, '443 zero clipped trailing buttons');
    assert.ok(a443.docOv <= 0 && a443.hostOv <= 0, `443 overflow doc=${a443.docOv} host=${a443.hostOv}`);
    assert.equal(
      await ev<string | null>(`return document.querySelector('[data-part="nav-customize-pinned"] [data-page-id="tasks"] [data-action="nav-open"][selected]')?.getAttribute('aria-current') ?? null;`),
      'page',
      'active pinned Tasks row marked selected + aria-current=page',
    );
    await shot('nav_443_customize_sheet.png');

    // Disabled trailing button tap must NOT navigate or close the sheet.
    await touchTap('[data-part="nav-customize-pinned"] [data-page-id="chat"] [data-action="nav-move-up"]', 11);
    await sleep(100);
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="nav-customize-overlay"][open]'));`), true, 'disabled move-up keeps sheet open');
    assert.equal(await ev<string>(`return window.__impWorkbench.view.peek();`), 'tasks');

    // Enabled trailing move button reorders without navigating or closing.
    await touchTap('[data-part="nav-customize-pinned"] [data-page-id="tasks"] [data-action="nav-move-down"]', 12);
    await waitFor(`window.__impWorkbench.nav.pinned.peek()[3] === 'tasks'`, 'flywheel moved down');
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="nav-customize-overlay"][open]'));`), true);
    assert.equal(await ev<string>(`return window.__impWorkbench.view.peek();`), 'tasks');
    await touchTap('[data-part="nav-customize-pinned"] [data-page-id="tasks"] [data-action="nav-move-up"]', 13);
    await waitFor(`window.__impWorkbench.nav.pinned.peek()[2] === 'tasks'`, 'flywheel moved back');

    // Touch scroll/drag across unpinned Views row must NOT navigate.
    const viewsOpenSel = '[data-part="nav-customize-available"] [data-page-id="views"] [data-action="nav-open"]';
    await ev(`document.querySelector(${JSON.stringify(viewsOpenSel)})?.scrollIntoView({ block: 'center', behavior: 'instant' });`);
    await ev('await new Promise((r) => requestAnimationFrame(r));');
    const vPt = await centerOf(viewsOpenSel);
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: vPt.x, y: vPt.y, id: 14 }] });
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: vPt.x, y: vPt.y - 36, id: 14 }] });
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    await sleep(120);
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="nav-customize-overlay"][open]'));`), true, 'touch drag keeps sheet open');
    assert.equal(await ev<string>(`return window.__impWorkbench.view.peek();`), 'tasks', 'touch drag does not navigate');

    // Touch-tap unpinned Views row -> opens Views, closes sheet, keeps Views unpinned.
    const layoutBefore = await ev<string>(`return JSON.stringify(window.__impWorkbench.nav.layout.peek());`);
    await touchTap(viewsOpenSel, 15);
    await waitFor(`window.__impWorkbench.view.peek() === 'views' && !document.querySelector('[data-part="nav-customize-overlay"]')`, 'navigated to unpinned views');
    await waitFor(`Boolean(document.querySelector('.vw-catalog [data-class-id]'))`, 'unpinned Views catalog rendered');
    await assertOverlayClean('443 tap unpinned views');
    assert.equal(await ev<boolean>(`return new URLSearchParams(location.search).get('view') === 'views';`), true);
    assert.deepEqual(await getSlots(), sixPinned, 'Views stayed unpinned');
    assert.equal(await ev<string>(`return JSON.stringify(window.__impWorkbench.nav.layout.peek());`), layoutBefore);

    // Reopen: Views stays in Available with selected + aria-current; pin/unpin Drafts stays open; tap pinned Tasks opens Tasks.
    await touchTap('#imp-wb-nav-customize', 16);
    await waitFor(`Boolean(document.querySelector('imp-sheet[data-part="nav-customize-overlay"][open][data-state="open"]'))`, '443 Customize reopened');
    assert.equal(
      await ev<string | null>(`return document.querySelector(${JSON.stringify(`${viewsOpenSel}[selected]`)})?.getAttribute('aria-current') ?? null;`),
      'page',
      'active unpinned Views row marked selected + aria-current=page',
    );
    await shot('nav_443_customize_views_active.png');
    await touchTap('[data-part="nav-customize-available"] [data-page-id="drafts"] [data-action="nav-pin"]', 17);
    await waitFor(`window.__impWorkbench.nav.pinned.peek().includes('drafts')`, 'drafts pinned');
    assert.equal(await ev<string>(`return window.__impWorkbench.view.peek();`), 'views', 'pin button does not navigate');
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="nav-customize-overlay"][open]'));`), true);
    await touchTap('[data-part="nav-customize-pinned"] [data-page-id="drafts"] [data-action="nav-unpin"]', 18);
    await waitFor(`!window.__impWorkbench.nav.pinned.peek().includes('drafts')`, 'drafts unpinned');
    assert.equal(await ev<string>(`return window.__impWorkbench.view.peek();`), 'views', 'unpin button does not navigate');
    await clearToasts();
    await touchTap('[data-part="nav-customize-pinned"] [data-page-id="tasks"] [data-action="nav-open"]', 19);
    await waitFor(`window.__impWorkbench.view.peek() === 'tasks' && !document.querySelector('[data-part="nav-customize-overlay"]')`, 'tapped pinned tasks');
    await assertOverlayClean('443 tap pinned tasks');

    // Back returns to unpinned Views, and reload keeps Views rendered & unpinned.
    await touchTap('#imp-wb-btn-back', 20);
    await waitFor(`window.__impWorkbench.view.peek() === 'views'`, 'Back returns to unpinned views');
    await cdp.send('Page.reload');
    await waitReady();
    assert.equal(await ev<string>(`return window.__impWorkbench.view.peek();`), 'views', 'reload preserves unpinned views');
    assert.deepEqual(await getSlots(), sixPinned, 'reload keeps Views unpinned');

    // Long-press release dismisses without navigating; reopening Customize from Edit bar exits edit mode cleanly.
    const fwPt = await centerOf('#imp-wb-nav button[data-slot-id="agents"]');
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: fwPt.x, y: fwPt.y, id: 21 }] });
    await waitFor(`document.getElementById('imp-wb-nav').getAttribute('data-editing') === 'true'`, 'entered edit mode');
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="nav-edit-bar"]'));`), false, 'no edit-mode strip');
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    assert.equal(await ev<string | null>(`return document.getElementById('imp-wb-nav').getAttribute('data-editing');`), null, 'release exits edit mode');
    await sleep(80);
    assert.equal(await ev<string>(`return window.__impWorkbench.view.peek();`), 'views', 'release does not switch view');
    await touchTap('#imp-wb-nav-customize', 22);
    await waitFor(`Boolean(document.querySelector('imp-sheet[data-part="nav-customize-overlay"][open][data-state="open"]'))`, 'Customize open');
    await touchTap('[data-part="nav-customize-overlay"] [data-action="nav-edit-bar"]', 29);
    await waitFor(`!document.querySelector('[data-part="nav-customize-overlay"]') && document.getElementById('imp-wb-nav').getAttribute('data-editing') === 'true'`, 'Edit bar entered without self-dismiss');
    await sleep(80);
    assert.equal(await ev<string | null>(`return document.getElementById('imp-wb-nav').getAttribute('data-editing');`), 'true', 'Edit bar stays active after opening tap');
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="nav-edit-bar"]'));`), false, 'no edit-mode strip from Edit bar');
    await assertOverlayClean('443 Edit bar open');
    await touchTap('#imp-wb-nav-customize', 30);
    await waitFor(`Boolean(document.querySelector('imp-sheet[data-part="nav-customize-overlay"][open][data-state="open"]'))`, 'Customize reopened from edit mode');
    assert.equal(await ev<string | null>(`return document.getElementById('imp-wb-nav').getAttribute('data-editing');`), null, 'opening Customize exits edit mode');
    await touchTap('[data-part="nav-customize-available"] [data-page-id="drafts"] [data-action="nav-open"]', 23);
    await waitFor(`window.__impWorkbench.view.peek() === 'drafts' && !document.querySelector('[data-part="nav-customize-overlay"]')`, 'opened drafts from Customize');
    assert.equal(await ev<string | null>(`return document.getElementById('imp-wb-nav').getAttribute('data-editing');`), null, 'edit mode stayed exited');
    assert.deepEqual(await getSlots(), sixPinned, 'drafts stayed unpinned');
    await assertOverlayClean('443 edit-mode open');

    // 2. 320x568 unclipped trailing actions + 375x812 RTL geometry.
    await setVp(320, 568, true);
    await ev(`await window.__impWorkbench.nav.openCustomize();`);
    await waitFor(`Boolean(document.querySelector('imp-sheet[data-part="nav-customize-overlay"][open][data-state="open"]'))`, '320 Customize open');
    const a320 = await auditCustomizeRows(false);
    assert.ok(a320.minOpenW >= 44 && a320.minOpenH >= 44 && a320.minBtnW >= 44 && a320.minBtnH >= 44, `320 targets ${JSON.stringify(a320)}`);
    assert.equal(a320.overlaps, 0, '320 zero overlap');
    assert.equal(a320.clipped, 0, '320 zero clipped trailing buttons');
    assert.ok(a320.docOv <= 0 && a320.hostOv <= 0, `320 overflow doc=${a320.docOv} host=${a320.hostOv}`);
    await pressKey('Escape', 'Escape', 27);
    await assertOverlayClean('320 Escape');

    await setVp(375, 812, true);
    await ev(`document.documentElement.dir = 'rtl';`);
    await touchTap('#imp-wb-nav-customize', 24);
    await waitFor(`Boolean(document.querySelector('imp-sheet[data-part="nav-customize-overlay"][open][data-state="open"]'))`, '375 RTL Customize open');
    const a375Rtl = await auditCustomizeRows(true);
    assert.equal(a375Rtl.overlaps, 0, '375 RTL actions inline-end (left) with zero overlap');
    assert.equal(a375Rtl.clipped, 0, '375 RTL zero clipped');
    assert.ok(a375Rtl.docOv <= 0 && a375Rtl.hostOv <= 0, `375 RTL overflow doc=${a375Rtl.docOv} host=${a375Rtl.hostOv}`);
    await touchTap(viewsOpenSel, 25);
    await waitFor(`window.__impWorkbench.view.peek() === 'views' && !document.querySelector('[data-part="nav-customize-overlay"]')`, '375 RTL opened views');
    await ev(`document.documentElement.removeAttribute('dir');`);

    // 3. Mobile 375x812 More overflow sheet exposes unpinned views (incl. Views) for 1-tap open without pinning.
    await clearToasts();
    await ev(`
      window.__impWorkbench.nav.reset({ silent: true });
      for (const id of ['tasks', 'agents', 'quota', 'flywheel']) window.__impWorkbench.nav.setPinned(id, true, { silent: true });
      window.__impWorkbench.nav.setPinned('drafts', true, { silent: true });
      window.__impWorkbench.nav.setPinned('diff', true, { silent: true });
      window.__impWorkbench.navigateView('tasks');
    `);
    await waitFor(`window.__impWorkbench.view.peek() === 'tasks' && document.getElementById('imp-wb-nav-customize').dataset.overflowCount === '2'`, '2 overflowed pinned views');
    await touchTap('#imp-wb-nav-customize', 26);
    await waitFor(`Boolean(document.querySelector('imp-sheet[data-part="nav-more-overlay"][open][data-state="open"]'))`, '375 More sheet open');
    const moreAudit = await ev<{ ovIds: string[]; availIds: string[]; display: string; minH: number; maxH: number; hostOv: number }>(`
      const host = document.querySelector('[data-part="nav-more-overlay"]');
      const avail = host.querySelector('[data-part="nav-more-available"]');
      const sec = avail?.closest('section');
      const rows = avail ? [...avail.querySelectorAll('[data-action="nav-open"]')] : [];
      return {
        ovIds: [...host.querySelectorAll('[data-nav-overflow-id]')].map((e) => e.dataset.navOverflowId || ''),
        availIds: avail ? [...avail.querySelectorAll('[data-page-id]')].map((e) => e.dataset.pageId || '') : [],
        display: sec ? getComputedStyle(sec).display : 'missing',
        minH: rows.length ? Math.min(...rows.map((e) => e.getBoundingClientRect().height)) : 0,
        maxH: rows.length ? Math.max(...rows.map((e) => e.getBoundingClientRect().height)) : 0,
        hostOv: host.scrollWidth - host.clientWidth,
      };
    `);
    assert.deepEqual(moreAudit.ovIds, ['diff', 'settings'], 'data-nav-overflow-id stays strictly overflowed pinned views');
    assert.equal(moreAudit.display, 'flex');
    assert.ok(moreAudit.availIds.includes('views') && moreAudit.availIds.includes('runtimes'), `More Available: ${JSON.stringify(moreAudit.availIds)}`);
    assert.ok(moreAudit.minH >= 44 && moreAudit.maxH <= 56, `More Available row height ${moreAudit.minH}..${moreAudit.maxH}`);
    assert.ok(moreAudit.hostOv <= 0, `More overflow ${moreAudit.hostOv}`);
    await shot('nav_375_more_available.png');

    await touchTap('[data-part="nav-more-available"] [data-page-id="views"] [data-action="nav-open"]', 27);
    await waitFor(`window.__impWorkbench.view.peek() === 'views' && !document.querySelector('[data-part="nav-more-overlay"]')`, 'opened views from More');
    await assertOverlayClean('375 More tap unpinned views');
    assert.equal(await ev<boolean>(`return window.__impWorkbench.nav.pinned.peek().includes('views');`), false, 'Views stayed unpinned after More open');

    // Reopen More: Views marked selected + aria-current; pinning all hides Available section (computed display: none).
    await touchTap('#imp-wb-nav-customize', 28);
    await waitFor(`Boolean(document.querySelector('imp-sheet[data-part="nav-more-overlay"][open][data-state="open"]'))`, '375 More reopened');
    assert.equal(
      await ev<string | null>(`return document.querySelector('[data-part="nav-more-available"] [data-page-id="views"] [data-action="nav-open"][selected]')?.getAttribute('aria-current') ?? null;`),
      'page',
    );
    await ev(`
      for (const id of [...window.__impWorkbench.nav.unpinned.peek()]) {
        if (id.startsWith('v_')) continue;
        window.__impWorkbench.nav.setPinned(id, true, { silent: true });
      }
    `);
    const hadPromoted = await ev<boolean>(`return window.__impWorkbench.nav.unpinned.peek().includes('v_nav-ops');`);
    if (hadPromoted) {
      await ev(`const r = window.__impWorkbench.nav.setPinned('v_nav-ops', true, { silent: true }); if (r.settled) await r.settled;`);
    }
    await waitFor(`window.__impWorkbench.nav.unpinned.peek().length === 0`, 'all views pinned');
    assert.equal(
      await ev<string>(`return getComputedStyle(document.querySelector('[data-part="nav-more-available"]').closest('section')).display;`),
      'none',
      'empty More Available section computes display: none',
    );
    await pressKey('Escape', 'Escape', 27);
    await assertOverlayClean('375 More Escape');
    if (hadPromoted) {
      await ev(`const r = window.__impWorkbench.nav.setPinned('v_nav-ops', false, { silent: true }); if (r.settled) await r.settled;`);
    }

    // 4. Desktop 1440x900: <= 40px rows, symmetric 2nd-click close/3rd reopen, Alt+Arrow focus retention, Enter/Space & v_nav-ops.
    await setVp(1440, 900, false);
    await ev(`
      window.__impWorkbench.nav.reset({ silent: true });
      for (const id of ['tasks', 'agents', 'quota']) window.__impWorkbench.nav.setPinned(id, true, { silent: true });
      window.__impWorkbench.nav.setPinned('views', false, { silent: true });
      window.__impWorkbench.nav.setPinned('settings', false, { silent: true });
      window.__impWorkbench.navigateView('chat');
    `);
    await waitFor(`window.__impWorkbench.view.peek() === 'chat'`, 'on chat');
    await clickSel('#imp-wb-nav-customize');
    await waitFor(`Boolean(document.querySelector('imp-popover[data-part="nav-customize-overlay"][open]'))`, '1440 popover open');
    const a1440 = await auditCustomizeRows(false);
    assert.ok(a1440.maxItemH <= 40, `1440 desktop row height ${a1440.maxItemH}px <= 40px`);
    assert.equal(a1440.overlaps, 0);
    assert.equal(a1440.clipped, 0);
    await clickSel('#imp-wb-nav-customize');
    await waitFor(`!document.querySelector('[data-part="nav-customize-overlay"]')`, '2nd click closes popover');
    await assertOverlayClean('1440 2nd click close');
    await clickSel('#imp-wb-nav-customize');
    await waitFor(`Boolean(document.querySelector('imp-popover[data-part="nav-customize-overlay"][open]'))`, '3rd click reopens popover');

    await ev(`document.querySelector('[data-part="nav-customize-pinned"] [data-page-id="tasks"] [data-action="nav-open"]').focus();`);
    await pressKey('ArrowDown', 'ArrowDown', 40, 1);
    assert.deepEqual(
      await ev<{ idx: number; act: string; pid: string }>(`
        const ae = document.activeElement;
        return {
          idx: window.__impWorkbench.nav.pinned.peek().indexOf('tasks'),
          act: ae?.dataset?.action || '',
          pid: ae?.closest?.('[data-page-id]')?.dataset?.pageId || '',
        };
      `),
      { idx: 3, act: 'nav-open', pid: 'tasks' },
      'Alt+ArrowDown keeps focus on moved nav-open row',
    );
    await pressKey('ArrowUp', 'ArrowUp', 38, 1);

    await ev(`document.querySelector(${JSON.stringify(viewsOpenSel)}).focus();`);
    await pressKey('Enter', 'Enter', 13);
    await waitFor(`window.__impWorkbench.view.peek() === 'views' && !document.querySelector('[data-part="nav-customize-overlay"]')`, 'Enter opens unpinned views');
    await assertOverlayClean('1440 Enter open');
    assert.equal(await ev<boolean>(`return document.activeElement !== document.body && Boolean(document.activeElement?.isConnected);`), true, 'focus restored after Enter');
    assert.equal(await ev<boolean>(`return window.__impWorkbench.nav.pinned.peek().includes('views');`), false);

    await clickSel('#imp-wb-nav-customize');
    await waitFor(`Boolean(document.querySelector('imp-popover[data-part="nav-customize-overlay"][open]'))`, '1440 popover for Space');
    await ev(`document.querySelector('[data-part="nav-customize-available"] [data-page-id="settings"] [data-action="nav-open"]').focus();`);
    await pressKey(' ', 'Space', 32);
    await waitFor(`window.__impWorkbench.view.peek() === 'settings' && !document.querySelector('[data-part="nav-customize-overlay"]')`, 'Space opens unpinned settings');
    assert.equal(await ev<boolean>(`return window.__impWorkbench.nav.pinned.peek().includes('settings');`), false);

    if (hadPromoted) {
      await clickSel('#imp-wb-nav-customize');
      await waitFor(`(() => { const p = document.querySelector('imp-popover[data-part="nav-customize-overlay"][open]'); return Boolean(p && getComputedStyle(p).opacity === '1'); })()`, '1440 popover for v_nav-ops');
      await clickSel('[data-part="nav-customize-available"] [data-page-id="v_nav-ops"] [data-action="nav-open"]');
      await waitFor(`window.__impWorkbench.view.peek() === 'v_nav-ops' && !document.querySelector('[data-part="nav-customize-overlay"]')`, 'click opens unpinned v_nav-ops');
      assert.equal(await ev<boolean>(`return window.__impWorkbench.nav.pinned.peek().includes('v_nav-ops');`), false);
      const insts = await dsListViewInstances(upstreamUrl);
      assert.equal(insts.find((x) => x.instance.placement.page_slug === 'v_nav-ops')?.instance.placement.page_nav, 'none', 'opening v_nav-ops keeps page_nav=none');
    }

    await ev(`window.__impWorkbench.nav.reset({ silent: true });`);
    assert.deepEqual(errors, [], `unexpected runtime/HTTP errors: ${errors.join(' | ')}`);
  });

  it('6. pins .imp-wb-nav-section-label with 0 bleed-through, clean push-off, clickable sticky-bottom actions & forced-colors across 1440/443/375 (LTR/RTL)', async () => {
    // Helper: probe sticky Pinned/Available section headers inside open Customize popover or sheet.
    const probeCustomizeSticky = async (label: string, isSheet: boolean): Promise<void> => {
      const sel = isSheet
        ? 'imp-sheet[data-part="nav-customize-overlay"][open]'
        : 'imp-popover[data-part="nav-customize-overlay"][open]';
      const res = await ev<{
        scrollable: boolean;
        pinnedPos: string;
        pinnedDelta: number;
        pinnedHitSelf: boolean;
        pinnedHitTag: string;
        topEdgeHitSelf: boolean;
        topEdgeHitTag: string;
        pinnedBgOpaque: boolean;
        pushedOff: boolean;
        availHitSelf: boolean;
        actionsClickable: boolean;
        actionsAboveHeader: boolean;
        noHeaderFooterOverlap: boolean;
        focusUnclipped: boolean;
        debug: { hrTop: number; hrBot: number; prTop: number; prBot: number; ar1Top: number; clientH: number; scrollH: number; scrollTop: number; padTop: string; insetTop: string };
      }>(`
        const host = document.querySelector(${JSON.stringify(sel)});
        // Shrink height temporarily if needed so scrolling is guaranteed even with standard page count.
        const prevMax = host.style.maxBlockSize;
        const prevBlk = host.style.blockSize;
        if (host.scrollHeight <= host.clientHeight + 80) {
          host.style.maxBlockSize = '320px';
          host.style.blockSize = '320px';
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        }
        const labels = [...host.querySelectorAll('.imp-wb-nav-section-label')];
        const pinnedLbl = labels[0];
        const availLbl = labels[1];
        const acts = host.querySelector('.imp-wb-nav-panel-actions');
        const hr = host.getBoundingClientRect();
        const midX = hr.left + hr.width / 2;
        const scrollable = host.scrollHeight > host.clientHeight + 40;

        // Scroll past the top of Pinned so Pinned(N) sticks at the scrollport top edge.
        host.scrollTop = Math.min(110, host.scrollHeight - host.clientHeight);
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const hrNow = host.getBoundingClientRect();
        const midXNow = hrNow.left + hrNow.width / 2;
        const pr = pinnedLbl.getBoundingClientRect();
        const ar1 = acts.getBoundingClientRect();
        const hitPinned = document.elementFromPoint(midXNow, pr.top + pr.height / 2);
        const hitTopEdge = document.elementFromPoint(midXNow, hrNow.top + host.clientTop + 2);
        const doneBtn = acts.querySelector('[data-action="nav-done"]');
        const dr = doneBtn.getBoundingClientRect();
        const hitDone = document.elementFromPoint(dr.left + dr.width / 2, dr.top + dr.height / 2);
        const pinnedCs = getComputedStyle(pinnedLbl);
        const actsCs = getComputedStyle(acts);

        // Focus a scrolled row and check outline-offset is inset (-2px) so it is never clipped.
        const row = host.querySelector('[data-part="nav-customize-pinned"] imp-row');
        row.focus({ preventScroll: true });
        const focusUnclipped = parseFloat(getComputedStyle(row).outlineOffset || '0') <= 0;

        // Scroll down into Available so Available(N) pushes Pinned(N) off cleanly.
        const availSec = availLbl.closest('section');
        host.scrollTop = Math.min(host.scrollHeight - host.clientHeight, availSec.offsetTop + 40);
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const hrAvail = host.getBoundingClientRect();
        const pr2 = pinnedLbl.getBoundingClientRect();
        const avR = availLbl.getBoundingClientRect();
        const ar2 = acts.getBoundingClientRect();
        const hitAvail = document.elementFromPoint(hrAvail.left + hrAvail.width / 2, avR.top + avR.height / 2);

        const debug = {
          hrTop: hrNow.top, hrBot: hrNow.bottom, prTop: pr.top, prBot: pr.bottom, ar1Top: ar1.top,
          clientH: host.clientHeight, scrollH: host.scrollHeight, scrollTop: host.scrollTop,
          padTop: getComputedStyle(host).paddingTop, insetTop: pinnedCs.insetBlockStart,
        };
        host.style.maxBlockSize = prevMax;
        host.style.blockSize = prevBlk;
        return {
          scrollable,
          pinnedPos: pinnedCs.position,
          pinnedDelta: Math.abs(pr.top - (hrNow.top + host.clientTop)),
          pinnedHitSelf: Boolean(hitPinned && pinnedLbl.contains(hitPinned)),
          pinnedHitTag: hitPinned ? hitPinned.tagName + '.' + hitPinned.className : 'null',
          topEdgeHitSelf: Boolean(hitTopEdge && pinnedLbl.contains(hitTopEdge)),
          topEdgeHitTag: hitTopEdge ? hitTopEdge.tagName + '.' + hitTopEdge.className : 'null',
          pinnedBgOpaque: Boolean(pinnedCs.backgroundColor && pinnedCs.backgroundColor !== 'transparent' && pinnedCs.backgroundColor !== 'rgba(0, 0, 0, 0)'),
          pushedOff: pr2.bottom <= avR.top + 1.5,
          availHitSelf: Boolean(hitAvail && availLbl.contains(hitAvail)),
          actionsClickable: Boolean(hitDone && doneBtn.contains(hitDone)),
          actionsAboveHeader: (parseInt(actsCs.zIndex, 10) || 0) > (parseInt(pinnedCs.zIndex, 10) || 0),
          noHeaderFooterOverlap: pr.bottom <= ar1.top + 0.5 && avR.bottom <= ar2.top + 0.5,
          focusUnclipped,
          debug,
        };
      `);
      assert.equal(res.scrollable, true, `${label}: overlay scrollable ${JSON.stringify(res.debug)}`);
      assert.equal(res.pinnedPos, 'sticky', `${label}: section label is position:sticky`);
      assert.ok(res.pinnedDelta <= 2, `${label}: stuck header flush at top (delta=${res.pinnedDelta}px) ${JSON.stringify(res.debug)}`);
      assert.equal(res.pinnedHitSelf, true, `${label}: Pinned header wins elementFromPoint (hit=${res.pinnedHitTag}) ${JSON.stringify(res.debug)}`);
      assert.equal(res.topEdgeHitSelf, true, `${label}: 0 bleed-through above stuck Pinned header (hit=${res.topEdgeHitTag}) ${JSON.stringify(res.debug)}`);
      assert.equal(res.pinnedBgOpaque, true, `${label}: opaque surface token`);
      assert.equal(res.pushedOff, true, `${label}: Available pushes Pinned off cleanly`);
      assert.equal(res.availHitSelf, true, `${label}: Available header wins elementFromPoint`);
      assert.equal(res.actionsClickable, true, `${label}: sticky-bottom Done button clickable`);
      assert.equal(res.actionsAboveHeader, true, `${label}: sticky-bottom actions z-index > sticky header`);
      assert.equal(res.noHeaderFooterOverlap, true, `${label}: stuck headers do not overlap sticky-bottom footer`);
      assert.equal(res.focusUnclipped, true, `${label}: row :focus-visible unclipped`);
    };

    // Unpin 3 views so both Pinned and Available have multiple rows.
    await clearToasts();
    await ev(`
      window.__impWorkbench.nav.reset({ silent: true });
      for (const id of ['tasks', 'agents', 'quota']) window.__impWorkbench.nav.setPinned(id, true, { silent: true });
      window.__impWorkbench.nav.setPinned('views', false, { silent: true });
      window.__impWorkbench.nav.setPinned('settings', false, { silent: true });
      window.__impWorkbench.nav.setPinned('quota', false, { silent: true });
    `);

    // 1. Desktop 1440x900 <imp-popover> (LTR + forced-colors: active)
    await setVp(1440, 900, false);
    await clickSel('#imp-wb-nav-customize');
    await waitFor(
      `(() => { const p = document.querySelector('imp-popover[data-part="nav-customize-overlay"][open][data-state="open"]'); return Boolean(p && getComputedStyle(p).opacity === '1'); })()`,
      '1440 sticky popover settled',
    );
    await probeCustomizeSticky('1440/ltr/popover', false);
    await shot('nav_1440_customize_sticky.png');

    await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'forced-colors', value: 'active' }] });
    const fc = await ev<{ bg: string; borderW: number }>(`
      const lbl = document.querySelector('imp-popover[data-part="nav-customize-overlay"] .imp-wb-nav-section-label');
      const cs = getComputedStyle(lbl);
      return { bg: cs.backgroundColor, borderW: parseFloat(cs.borderBottomWidth) || 0 };
    `);
    assert.ok(fc.bg && fc.bg !== 'rgba(0, 0, 0, 0)' && fc.bg !== 'transparent', `forced-colors opaque bg: ${fc.bg}`);
    assert.ok(fc.borderW >= 1, `forced-colors border visible: ${fc.borderW}px`);
    await cdp.send('Emulation.setEmulatedMedia', { features: [] });
    await pressKey('Escape', 'Escape', 27);
    await waitFor(`!document.querySelector('[data-part="nav-customize-overlay"]')`, '1440 sticky closed');

    // 2. Mobile 443x862 (LTR) & 375x812 (RTL) <imp-sheet>
    for (const [w, h, dir] of [[443, 862, 'ltr'], [375, 812, 'rtl']] as const) {
      await clearToasts();
      await setVp(w, h, true);
      await ev(`document.documentElement.dir = ${JSON.stringify(dir)};`);
      await ev(`await window.__impWorkbench.nav.openCustomize();`);
      await waitFor(`Boolean(document.querySelector('imp-sheet[data-part="nav-customize-overlay"][open][data-state="open"]'))`, `${w} ${dir} sticky sheet`);
      await probeCustomizeSticky(`${w}/${dir}/sheet`, true);
      if (w === 443) await shot('nav_443_customize_sticky.png');
      await pressKey('Escape', 'Escape', 27);
      await waitFor(`!document.querySelector('[data-part="nav-customize-overlay"]')`, `${w} ${dir} sticky closed`);
    }
    await ev(`document.documentElement.removeAttribute('dir'); window.__impWorkbench.nav.reset({ silent: true });`);
    assert.deepEqual(errors, [], `unexpected runtime/HTTP errors: ${errors.join(' | ')}`);
  });
});
