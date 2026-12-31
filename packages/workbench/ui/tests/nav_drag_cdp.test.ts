// Real-server headless CDP suite for dragging views from /?view=views onto the
// shared desktop rail & mobile bottom nav bar at exact slot positions (task-411).

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import { CLS_OBSERVER_INIT_JS, resetDensityCls } from '../../../../clients/web/tests/density_audit.ts';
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
const SHOTS_DIR = process.env['IMP_NAV_DRAG_SHOTS_DIR']?.trim() || '';

const DEFAULT_SLOTS = ['chat', 'brief', 'tasks', 'agents', 'quota', 'settings'];
const DEFAULT_MOBILE_SLOTS = DEFAULT_SLOTS.slice(0, 7);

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
  on(method: string, fn: (params: Record<string, unknown>) => void): () => void;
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
  const subs = new Map<string, Set<(p: Record<string, unknown>) => void>>();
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
      for (const fn of [...(subs.get(m.method) ?? [])]) fn(m.params ?? {});
    }
  });
  return {
    send: (method, params = {}) => new Promise((res, rej) => {
      const id = ++seq;
      pending.set(id, { res, rej });
      ws.send(JSON.stringify({ id, method, params }));
    }),
    on: (method, fn) => {
      let set = subs.get(method);
      if (!set) { set = new Set(); subs.set(method, set); }
      set.add(fn);
      return () => { set?.delete(fn); };
    },
    close: () => ws.close(),
  };
}

interface Box { left: number; top: number; right: number; bottom: number; x: number; y: number; w: number; h: number }

const READY_EXPR = `Boolean(
  window.__impWorkbench
  && document.getElementById('shell')
  && !document.getElementById('shell').dataset.pluginsPending
  && document.querySelector('[data-widget="workbench.nav"] button[data-slot-id]')
)`;

const LISTENER_AUDIT_JS = `(() => {
  const orig = EventTarget.prototype.addEventListener;
  const live = new Set();
  const globals = [];
  EventTarget.prototype.addEventListener = function(type, fn, opts) {
    const nonPassive = (type === 'touchmove' || type === 'touchstart' || type === 'wheel')
      && opts && typeof opts === 'object' && opts.passive === false;
    if (nonPassive) {
      if (this === window || this === document || this === document.documentElement || this === document.body) {
        globals.push(type);
      }
      const rec = { type };
      live.add(rec);
      if (opts.signal) opts.signal.addEventListener('abort', () => live.delete(rec), { once: true });
    }
    return orig.call(this, type, fn, opts);
  };
  window.__npAudit = () => ({ live: live.size, globals: [...globals] });
})();`;

describe('drag views from /?view=views onto desktop & mobile nav bar CDP (task-411)', { skip: SKIP }, () => {
  let baseUrl = '';
  let srvTmp = '';
  let chrTmp = '';
  let cPort = 0;
  let srv: ChildProcess | null = null;
  let chr: ChildProcess | null = null;
  let cdp!: Cdp;
  let allowHttpError = false;
  const errors: string[] = [];

  const evOn = async <T>(client: Cdp, body: string): Promise<T> => {
    const out = await client.send('Runtime.evaluate', { expression: `(async()=>{${body}})()`, awaitPromise: true, returnByValue: true });
    const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'eval error');
    return (out['result'] as { value?: T } | undefined)?.value as T;
  };
  const ev = <T>(body: string): Promise<T> => evOn<T>(cdp, body);

  const waitForOn = async (client: Cdp, expr: string, label: string, ms = 10_000): Promise<void> => {
    const deadline = Date.now() + ms;
    while (Date.now() < deadline) {
      const rem = Math.max(100, deadline - Date.now());
      try {
        const ok = await evOn<boolean>(client, `
          const end = Date.now() + ${rem};
          while (Date.now() < end) { if (${expr}) return true; await new Promise((r) => setTimeout(r, 30)); }
          return false;
        `);
        if (ok) return;
        break;
      } catch (err) {
        if (!/context|navigated|destroyed|Inspected target/i.test(String(err))) throw err;
        await sleep(30);
      }
    }
    assert.fail(`timed out waiting for: ${label}`);
  };
  const waitFor = (expr: string, label: string, ms = 10_000): Promise<void> => waitForOn(cdp, expr, label, ms);

  const setVp = async (width: number, height: number, mobile: boolean): Promise<void> => {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile, ...(mobile ? { maxTouchPoints: 5 } : {}) });
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
  };

  const boxOf = (sel: string, scroll = false): Promise<Box> => ev(`
    const el = document.querySelector(${JSON.stringify(sel)});
    if (!el) throw new Error('missing ' + ${JSON.stringify(sel)});
    if (${scroll}) {
      el.scrollIntoView({ block: 'center', inline: 'nearest' });
      await new Promise((r) => requestAnimationFrame(r));
    }
    const r = el.getBoundingClientRect();
    return { left: r.left, top: r.top, right: r.right, bottom: r.bottom, x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2), w: r.width, h: r.height };
  `);

  const clickSel = async (sel: string): Promise<void> => {
    const pt = await boxOf(sel, true);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: pt.x, y: pt.y });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', buttons: 1, clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
  };

  const pressKey = async (key: string, code: string, vk: number, modifiers = 0): Promise<void> => {
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key, code, windowsVirtualKeyCode: vk, ...(modifiers ? { modifiers } : {}) });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk, ...(modifiers ? { modifiers } : {}) });
  };

  const getSlots = (): Promise<string[]> =>
    ev(`return [...document.querySelectorAll('#imp-wb-nav button[data-slot-id]')].map((b) => b.dataset.slotId || '');`);

  const getPinned = (): Promise<string[]> =>
    ev(`return [...window.__impWorkbench.nav.pinned.peek()];`);

  const clearToasts = async (): Promise<void> => {
    await ev(`const { clearToasts } = await import('@imp/components/toast.js'); clearToasts(document);`);
  };

  const shot = async (name: string): Promise<void> => {
    if (!SHOTS_DIR) return;
    mkdirSync(SHOTS_DIR, { recursive: true });
    const res = await cdp.send('Page.captureScreenshot', { format: 'png' });
    writeFileSync(join(SHOTS_DIR, name), Buffer.from(String(res['data'] ?? ''), 'base64'));
  };

  const waitViewsReady = async (): Promise<void> => {
    await waitFor(READY_EXPR, 'workbench ready');
    await ev('await window.__impWorkbench.state.ready;');
    await waitFor(`Boolean(document.querySelector('[data-widget="views.catalog"] [data-class-id="diff.diff"] [data-action="select-class"]'))`, 'views catalog ready');
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
  };

  const assertCleanDragResidue = async (label: string): Promise<void> => {
    const res = await ev<{
      ghosts: number; indicators: number; dropTarget: number; dropOver: number;
      draggingRows: number; np: { live: number; globals: string[] };
    }>(`
      return {
        ghosts: document.querySelectorAll('.vw-drag-ghost, [data-part="view-drag-preview"]').length,
        indicators: document.querySelectorAll('[data-part="nav-drop-indicator"]').length,
        dropTarget: document.querySelectorAll('[data-drop-target]').length,
        dropOver: document.querySelectorAll('[data-drop-over]').length,
        draggingRows: document.querySelectorAll('.vw-row[data-dragging], .vw-list[data-dragging]').length,
        np: window.__npAudit ? window.__npAudit() : { live: 0, globals: [] },
      };
    `);
    assert.deepEqual(
      res,
      { ghosts: 0, indicators: 0, dropTarget: 0, dropOver: 0, draggingRows: 0, np: { live: 0, globals: [] } },
      `${label}: zero drag/highlight/listener residue`,
    );
  };

  const readCls = (): Promise<number> =>
    ev(`return window.__impCls ?? 0;`);

  const resetCls = async (): Promise<void> => {
    await resetDensityCls({ eval: <T>(expr: string) => ev<T>(expr) });
    await ev(`window.__impCls = 0;`);
  };

  const startMouseDrag = async (from: { x: number; y: number }, to: { x: number; y: number }): Promise<void> => {
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: from.x, y: from.y });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: from.x, y: from.y, button: 'left', buttons: 1, clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: from.x - 12, y: from.y, button: 'left', buttons: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: to.x, y: to.y, button: 'left', buttons: 1 });
  };

  const releaseMouse = async (at: { x: number; y: number }): Promise<void> => {
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: at.x, y: at.y, button: 'left', clickCount: 1 });
  };

  const assertLayoutOk = async (label: string, mobile: boolean): Promise<void> => {
    const out = await ev<{ docOv: number; navOv: number; minW: number; minH: number; smallRows: string[] }>(`
      const nav = document.getElementById('imp-wb-nav');
      const btns = [...nav.querySelectorAll('button[data-slot-id], #imp-wb-nav-customize')];
      const rects = btns.map((b) => b.getBoundingClientRect());
      const smallRows = [];
      if (${mobile}) {
        for (const el of document.querySelectorAll('.vw-catalog .vw-row-main, .vw-catalog .vw-row imp-button:not([hidden])')) {
          const r = el.getBoundingClientRect();
          if (r.width > 0 && r.height > 0 && (r.width < 43.5 || r.height < 43.5)) {
            smallRows.push((el.dataset.action || el.className) + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
          }
        }
      }
      return {
        docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        navOv: nav.scrollWidth - nav.clientWidth,
        minW: Math.min(...rects.map((r) => r.width)),
        minH: Math.min(...rects.map((r) => r.height)),
        smallRows,
      };
    `);
    assert.ok(out.docOv <= 0, `${label}: doc overflow ${out.docOv}px`);
    assert.ok(out.navOv <= 0, `${label}: nav overflow ${out.navOv}px`);
    if (mobile) {
      assert.ok(out.minW >= 44 && out.minH >= 44, `${label}: nav min hit box ${out.minW}x${out.minH}`);
      assert.deepEqual(out.smallRows, [], `${label}: catalog touch targets >= 44px`);
    }
  };

  let upstreamUrl = '';
  let proxy: PluginOverlayProxy | null = null;

  before(async () => {
    assert.ok(CHROME && IMP_BIN, 'Chrome and IMP_BIN required');
    const port = await allocPort();
    baseUrl = `http://127.0.0.1:${port}`;
    srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-nd-s-'));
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
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-nd-c-'));
    chr = spawn(CHROME, ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', '--enable-features=ElasticOverscroll', `--remote-debugging-port=${cPort}`, `--user-data-dir=${chrTmp}`, 'about:blank'], { stdio: 'ignore' });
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
    await cdp.send('Page.addScriptToEvaluateOnNewDocument', { source: LISTENER_AUDIT_JS });
    await cdp.send('Page.addScriptToEvaluateOnNewDocument', { source: CLS_OBSERVER_INIT_JS });
    await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
      source: `window.__impCls = 0; new PerformanceObserver((l) => { for (const e of l.getEntries()) if (!e.hadRecentInput) window.__impCls += e.value; }).observe({ type: 'layout-shift', buffered: true });`,
    });
    cdp.on('Runtime.exceptionThrown', (p) => errors.push(`pageerror: ${JSON.stringify(p['exceptionDetails'])}`));
    cdp.on('Runtime.consoleAPICalled', (p) => { if (p['type'] === 'error' && !allowHttpError) errors.push(`console.error: ${JSON.stringify(p['args'])}`); });
    cdp.on('Network.responseReceived', (p) => {
      const r = p['response'] as { status?: number; url?: string } | undefined;
      if (r && (r.status ?? 0) >= 400 && !allowHttpError) {
        const entry = `http ${r.status}: ${r.url}`;
        errors.push(entry);
        const rid = p['requestId'];
        if (typeof rid === 'string') {
          void cdp.send('Network.getResponseBody', { requestId: rid }).then((b) => {
            const i = errors.indexOf(entry);
            if (i >= 0 && typeof b['body'] === 'string') errors[i] = `${entry} ${b['body'].slice(0, 240)}`;
          }).catch(() => undefined);
        }
      }
    });
  });

  after(async () => {
    cdp?.close();
    await stopProcAndWait(chr);
    await proxy?.close();
    await stopProcAndWait(srv);
    for (const d of [chrTmp, srvTmp]) await rmDirAsync(d);
  });

  it('1. desktop 1440x900 expanded & 1024x768 collapsed: exact slot drop, reorder, Mod+N, cancels, click/button parity, reload, cross-tab, Undo, RTL & reduced motion', async () => {
    await setVp(1440, 900, false);
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=views` });
    await waitViewsReady();
    assert.deepEqual(await getSlots(), ['chat', 'brief', 'settings']);
    assert.equal(await ev<unknown>(`return window.__impWorkbench.nav.layout.peek();`), null, 'fresh default layout is null');
    await ev(`for (const id of ['tasks', 'agents', 'quota']) window.__impWorkbench.nav.setPinned(id, true, { silent: true });`);
    assert.deepEqual(await getSlots(), DEFAULT_SLOTS);
    await assertCleanDragResidue('initial');
    await resetCls();

    // Single click still opens the inspector immediately.
    await clickSel('[data-class-id="diff.diff"] [data-action="select-class"]');
    await waitFor(`new URLSearchParams(location.search).get('view_id') === 'diff.diff'`, 'click opens diff inspector');
    await ev(`window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'views', view_id: null });`);
    await waitFor(`!new URLSearchParams(location.search).get('view_id')`, 'inspector closed');

    // Dragging starting on inline row action buttons (Pin, Open; Delete tested in #2) never starts a drag.
    for (const act of ['toggle-page-nav', 'open-view']) {
      const sel = `[data-class-id="diff.diff"] [data-action="${act}"]:not([hidden])`;
      const b = await boxOf(sel, true);
      await startMouseDrag({ x: b.x, y: b.y }, { x: b.x - 120, y: b.y - 40 });
      await assertCleanDragResidue(`action button ${act} must not drag`);
      await releaseMouse({ x: b.x - 120, y: b.y - 40 });
    }
    assert.deepEqual(await getSlots(), DEFAULT_SLOTS);

    // Drag diff over expanded rail between slot 0 (chat) and slot 1 (brief): verify indicator + ghost translate3d, then cancel 4 ways.
    const diffRow = () => boxOf('[data-class-id="diff.diff"] [data-action="select-class"]', true);
    const chatBox = await boxOf('#imp-wb-nav button[data-slot-id="chat"]');
    const draftsBox = await boxOf('#imp-wb-nav button[data-slot-id="brief"]');
    const between01 = { x: chatBox.x, y: Math.round((chatBox.bottom + draftsBox.top) / 2) };

    // (a) Escape cancel
    await startMouseDrag(await diffRow(), between01);
    const mid = await ev<{ ghostTf: string; ghostPos: string; ghostTop: number; indSlot: string | null; indY: number; railState: string | null; navState: string | null }>(`
      const g = document.querySelector('[data-part="view-drag-preview"]');
      const gr = g?.getBoundingClientRect();
      const ind = document.querySelector('[data-part="nav-drop-indicator"]');
      const ir = ind?.getBoundingClientRect();
      return {
        ghostTf: g?.style.transform || '',
        ghostPos: g ? getComputedStyle(g).position : '',
        ghostTop: gr ? gr.top : -1,
        indSlot: ind?.getAttribute('data-slot') ?? null,
        indY: ir ? (ir.top + ir.bottom) / 2 : -1,
        railState: document.getElementById('pane-rail')?.getAttribute('data-drop-target') ?? null,
        navState: document.getElementById('imp-wb-nav')?.getAttribute('data-drop-target') ?? null,
      };
    `);
    assert.match(mid.ghostTf, /^translate3d\(/, 'drag preview uses translate3d');
    assert.equal(mid.ghostPos, 'fixed', 'drag preview uses Top-Layer fixed positioning');
    assert.ok(mid.ghostTop >= 0 && Math.abs(mid.ghostTop - (between01.y - 18)) <= 4, `ghost top=${mid.ghostTop} tracks pointer`);
    assert.equal(mid.indSlot, '1', 'indicator at slot 1 between chat and drafts');
    assert.ok(mid.indY >= chatBox.bottom - 3 && mid.indY <= draftsBox.top + 3, `indicator Y=${mid.indY} between ${chatBox.bottom}..${draftsBox.top}`);
    assert.equal(mid.navState, 'over');
    assert.equal(mid.railState, 'over');
    await shot('nav_drag_1440_expanded_hover.png');
    await pressKey('Escape', 'Escape', 27);
    await releaseMouse(between01);
    assert.deepEqual(await getSlots(), DEFAULT_SLOTS, 'Escape cancels drop');
    assert.equal(await ev<string | null>(`return new URLSearchParams(location.search).get('view_id');`), null, 'no swallowed click opening inspector');
    await assertCleanDragResidue('after Escape');

    // (b) Drop outside rail (and over desktop floating #pane-bottombar area, which is NOT the rail nav).
    for (const outside of [{ x: 800, y: 400 }, await boxOf('#pane-bottombar')]) {
      await startMouseDrag(await diffRow(), outside);
      assert.equal(await ev<string | null>(`return document.getElementById('imp-wb-nav')?.getAttribute('data-drop-target');`), 'ready');
      assert.equal(await ev<number>(`return document.querySelectorAll('[data-part="nav-drop-indicator"]').length;`), 0);
      await releaseMouse(outside);
      assert.deepEqual(await getSlots(), DEFAULT_SLOTS, 'outside drop is no-op');
      await assertCleanDragResidue('after outside drop');
    }

    // (c) pointercancel
    await startMouseDrag(await diffRow(), between01);
    await ev(`window.dispatchEvent(new PointerEvent('pointercancel', { pointerId: 1, bubbles: true }));`);
    await assertCleanDragResidue('after pointercancel');
    await releaseMouse(between01);
    assert.deepEqual(await getSlots(), DEFAULT_SLOTS);

    // (d) tab blur
    await startMouseDrag(await diffRow(), between01);
    await ev(`window.dispatchEvent(new Event('blur'));`);
    await assertCleanDragResidue('after blur');
    await releaseMouse(between01);
    assert.deepEqual(await getSlots(), DEFAULT_SLOTS);

    // Drop unpinned diff at exact slot 1 (between chat & brief): 0 ms DOM update, announce, Mod+2, Undo, and re-drop + reload + cross-tab.
    const priorLayout = await ev<unknown>(`return window.__impWorkbench.nav.layout.peek();`);
    await clearToasts();
    await startMouseDrag(await diffRow(), between01);
    await releaseMouse(between01);
    const withDiffAt1 = ['chat', 'diff', 'brief', 'tasks', 'agents', 'quota', 'settings'];
    assert.deepEqual(await getSlots(), withDiffAt1, 'diff inserted at exact slot 1 at 0 ms');
    await assertCleanDragResidue('after diff drop');
    assert.equal(await ev<string | null>(`return new URLSearchParams(location.search).get('view_id');`), null, 'drop does not open inspector');
    assert.equal(await ev<string | null>(`return document.querySelector('#imp-wb-nav button[data-slot-id="diff"]')?.getAttribute('aria-keyshortcuts');`), 'Control+2');
    await waitFor(`(document.querySelector('[data-focus-live="polite"]')?.textContent || '').includes('Diff')`, 'announce drop result');
    await waitFor(`Boolean([...document.querySelectorAll('imp-toast[undo]')].find((t) => !t.dismissed && (t.message || '').includes('Diff')))`, 'Undo toast for diff');
    // Undo restores exact prior layout (with optional tasks/agents/quota pinned).
    await ev(`[...document.querySelectorAll('imp-toast[undo]')].find((t) => !t.dismissed && (t.message || '').includes('Diff')).triggerUndo();`);
    assert.deepEqual(await getSlots(), DEFAULT_SLOTS, 'Undo removes diff');
    assert.deepEqual(await ev<unknown>(`return window.__impWorkbench.nav.layout.peek();`), priorLayout, 'Undo restores exact prior layout');

    // Drop diff before first (slot 0) and runtimes after last (trailing slot).
    await startMouseDrag(await diffRow(), { x: chatBox.x, y: Math.round(chatBox.top + 2) });
    assert.equal(await ev<string | null>(`return document.querySelector('[data-part="nav-drop-indicator"]')?.getAttribute('data-slot');`), '0');
    await releaseMouse({ x: chatBox.x, y: Math.round(chatBox.top + 2) });
    assert.equal((await getSlots())[0], 'diff', 'diff inserted before first');

    const settingsBox = await boxOf('#imp-wb-nav button[data-slot-id="settings"]');
    const afterLast = { x: settingsBox.x, y: Math.round(settingsBox.bottom + 12) };
    await startMouseDrag(await boxOf('[data-class-id="agents.runtimes"] [data-action="select-class"]', true), afterLast);
    await releaseMouse(afterLast);
    const withBoth = ['diff', 'chat', 'brief', 'tasks', 'agents', 'quota', 'settings', 'runtimes'];
    assert.deepEqual(await getSlots(), withBoth, 'runtimes inserted after last');

    // Drag already-pinned quota (index 6) to slot 2 (between chat and brief) -> zero duplicates.
    const cBox = await boxOf('#imp-wb-nav button[data-slot-id="chat"]');
    const dBox = await boxOf('#imp-wb-nav button[data-slot-id="brief"]');
    const betweenCD = { x: cBox.x, y: Math.round((cBox.bottom + dBox.top) / 2) };
    await startMouseDrag(await boxOf('[data-class-id="models.quota"] [data-action="select-class"]', true), betweenCD);
    await releaseMouse(betweenCD);
    const afterReorder = ['diff', 'chat', 'quota', 'brief', 'tasks', 'agents', 'settings', 'runtimes'];
    assert.deepEqual(await getSlots(), afterReorder, 'already-pinned quota moved to slot 2 without duplicate');
    assert.equal(new Set(afterReorder).size, afterReorder.length);

    // Mod+1 opens diff, Mod+3 opens quota (live nav order).
    await pressKey('1', 'Digit1', 49, 2);
    await waitFor(`window.__impWorkbench.view.peek() === 'diff'`, 'Ctrl+1 switches to dragged diff');
    await pressKey('3', 'Digit3', 51, 2);
    await waitFor(`window.__impWorkbench.view.peek() === 'quota'`, 'Ctrl+3 switches to moved quota');
    await ev(`window.__impWorkbench.navigateView('views');`);
    await waitViewsReady();

    // Reload persistence + cross-tab sync.
    await sleep(150);
    await ev(`window.__ndOld = 1;`);
    await cdp.send('Page.reload');
    await waitFor(`!window.__ndOld`, 'reload committed');
    await waitViewsReady();
    assert.deepEqual(await getSlots(), afterReorder, 'exact dropped order persists across reload');
    assert.ok((await readCls()) <= 0.01, `1440 reload CLS <= 0.01 (got ${await readCls()})`);
    await assertLayoutOk('1440x900', false);

    const newTab = (await (await fetch(`http://127.0.0.1:${cPort}/json/new?about:blank`, { method: 'PUT' })).json()) as { id: string; webSocketDebuggerUrl: string };
    const cdp2 = await openCdp(newTab.webSocketDebuggerUrl);
    try {
      await Promise.all([cdp2.send('Page.enable'), cdp2.send('Runtime.enable')]);
      await cdp2.send('Page.navigate', { url: `${baseUrl}/` });
      await waitForOn(cdp2, READY_EXPR, 'tab 2 ready');
      await evOn(cdp2, 'await window.__impWorkbench.state.ready;');
      const tab2Slots = await evOn<string[]>(cdp2, `return [...document.querySelectorAll('#imp-wb-nav button[data-slot-id]')].map((b) => b.dataset.slotId || '');`);
      assert.deepEqual(tab2Slots, afterReorder, 'tab 2 reflects dropped nav order');
    } finally {
      cdp2.close();
      await fetch(`http://127.0.0.1:${cPort}/json/close/${newTab.id}`).catch(() => {});
    }

    // 1024x768 collapsed rail + reduced motion + RTL.
    await ev(`window.__impWorkbench.nav.reset({ silent: true }); for (const id of ['tasks', 'agents', 'quota']) window.__impWorkbench.nav.setPinned(id, true, { silent: true });`);
    await setVp(1024, 768, false);
    await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'reduce' }] });
    await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.nav.toggle_rail', { expanded: false }); document.documentElement.dir = 'rtl'; await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
    const rBrief = await boxOf('#imp-wb-nav button[data-slot-id="brief"]');
    const rTasks = await boxOf('#imp-wb-nav button[data-slot-id="tasks"]');
    const rSlot2 = { x: rBrief.x, y: Math.round((rBrief.bottom + rTasks.top) / 2) };
    await startMouseDrag(await diffRow(), rSlot2);
    const rmCheck = await ev<{ slot: string | null; ghostDur: string; indDur: string; ghostRight: number }>(`
      const g = document.querySelector('[data-part="view-drag-preview"]');
      const ind = document.querySelector('[data-part="nav-drop-indicator"]');
      return {
        slot: ind?.getAttribute('data-slot') ?? null,
        ghostDur: g ? getComputedStyle(g).transitionDuration : '',
        indDur: ind ? getComputedStyle(ind).transitionDuration : '',
        ghostRight: g ? g.getBoundingClientRect().right : -1,
      };
    `);
    assert.equal(rmCheck.slot, '2', 'collapsed RTL rail indicator at slot 2');
    assert.equal(rmCheck.ghostDur, '0s', 'reduced-motion ghost 0s');
    assert.equal(rmCheck.indDur, '0s', 'reduced-motion indicator 0s');
    assert.ok(rmCheck.ghostRight > 800, `RTL ghost follows pointer near right rail (got ${rmCheck.ghostRight})`);
    await shot('nav_drag_1024_collapsed_rtl.png');
    await releaseMouse(rSlot2);
    assert.equal((await getSlots())[2], 'diff', 'diff dropped at slot 2 on collapsed RTL rail');
    assert.equal(await ev<number>(`return document.querySelector('#imp-wb-nav button[data-slot-id="diff"]').getAnimations().length;`), 0);
    await assertLayoutOk('1024x768 collapsed RTL', false);
    await assertCleanDragResidue('after 1024 collapsed RTL drop');

    await ev(`document.documentElement.removeAttribute('dir'); await window.__impWorkbench.dispatcher.dispatch('workbench.nav.toggle_rail', { expanded: true }); window.__impWorkbench.nav.reset({ silent: true }); for (const id of ['tasks', 'agents', 'quota']) window.__impWorkbench.nav.setPinned(id, true, { silent: true });`);
    await cdp.send('Emulation.setEmulatedMedia', { features: [] });
  });

  it('2. promoted & unpromoted user View Classes: exact slot, 0 ms optimistic slot, live /?view=v_<slug>, single Undo, API/403 rollback, guards & Pin parity', async () => {
    await setVp(1440, 900, false);
    await ev(`window.__impWorkbench.nav.reset({ silent: true }); for (const id of ['tasks', 'agents', 'quota']) window.__impWorkbench.nav.setPinned(id, true, { silent: true });`);
    // Seed promoted (page_nav=none), unpromoted declarative, grid-only, and tainted classes.
    await dsSeedViewClass(upstreamUrl, {
      slug: 'drag-promo', title: 'Drag Promo', paradigm: 'imp.markdown@1', spec: { title: 'Promo', content: 'Promo body' },
    });
    const promoInst = await dsSeedViewInstance(upstreamUrl, {
      class_id: 'vc_drag-promo', workbench_id: 'default', surface: 'page', page_slug: 'v_drag-promo', page_nav: 'none',
    });
    const promoId = promoInst.instance.id;
    await dsSeedViewClass(upstreamUrl, {
      slug: 'drag-fresh', title: 'Drag Fresh', paradigm: 'imp.markdown@1', spec: { title: 'Fresh', content: 'Fresh page live' },
    });
    await dsSeedViewClass(upstreamUrl, {
      slug: 'drag-grid', title: 'Drag Grid', paradigm: 'imp.markdown@1', supported_surfaces: ['grid', 'pane'], spec: { title: 'Grid', content: 'Grid only' },
    });
    await dsSeedViewClass(upstreamUrl, {
      slug: 'drag-taint', title: 'Drag Taint', paradigm: 'imp.markdown@1', tainted: true, spec: { title: 'Taint', content: 'Tainted' },
    });
    await ev(`await window.__impWorkbench.refreshPluginManifest();`);
    await waitFor(`Boolean(document.querySelector('[data-class-id="vc_drag-promo"]') && document.querySelector('[data-class-id="vc_drag-fresh"]') && document.querySelector('[data-class-id="vc_drag-grid"]') && document.querySelector('[data-class-id="vc_drag-taint"]')) && window.__impWorkbench.inspect().pages.includes('v_drag-promo')`, 'seeded classes visible');

    // Dragging starting on a user row's Delete button also never starts a drag.
    const delB = await boxOf('[data-class-id="vc_drag-fresh"] [data-action="delete-class"]:not([hidden])', true);
    await startMouseDrag({ x: delB.x, y: delB.y }, { x: delB.x - 120, y: delB.y - 40 });
    await assertCleanDragResidue('action button delete-class must not drag');
    await releaseMouse({ x: delB.x - 120, y: delB.y - 40 });

    // Non-page, tainted, and projected read-only (flywheel.glance) rows cannot be dragged to nav.
    for (const cid of ['vc_drag-grid', 'vc_drag-taint', 'flywheel.glance']) {
      if (!(await ev<boolean>(`return Boolean(document.querySelector('[data-class-id="${cid}"]'));`))) continue;
      assert.equal(await ev<string | null>(`return document.querySelector('[data-class-id="${cid}"]')?.getAttribute('data-nav-draggable');`), null, `${cid} not draggable`);
      const r = await boxOf(`[data-class-id="${cid}"] [data-action="select-class"]`, true);
      const chat = await boxOf('#imp-wb-nav button[data-slot-id="chat"]');
      await startMouseDrag(r, { x: chat.x, y: chat.top + 2 });
      await assertCleanDragResidue(`${cid} blocked from drag`);
      await releaseMouse({ x: chat.x, y: chat.top + 2 });
    }
    assert.deepEqual(await getSlots(), DEFAULT_SLOTS);

    // Drag already-promoted v_drag-promo (page_nav=none) to slot 2 -> reuses existing instance, syncs page_nav=primary, Undo restores layout + page_nav=none.
    const baseLayout = await ev<unknown>(`return window.__impWorkbench.nav.layout.peek();`);
    await clearToasts();
    const briefBox = await boxOf('#imp-wb-nav button[data-slot-id="brief"]');
    const tasksBox = await boxOf('#imp-wb-nav button[data-slot-id="tasks"]');
    const slot2 = { x: briefBox.x, y: Math.round((briefBox.bottom + tasksBox.top) / 2) };
    await startMouseDrag(await boxOf('[data-class-id="vc_drag-promo"] [data-action="select-class"]', true), slot2);
    await releaseMouse(slot2);
    assert.equal((await getSlots())[2], 'v_drag-promo', 'promoted v_drag-promo at slot 2 immediately');
    await waitFor(`window.__impWorkbench.pages.peek().find((p) => p.id === 'v_drag-promo')?.nav === 'primary'`, 'v_drag-promo synced page_nav=primary');
    await waitFor(`Boolean([...document.querySelectorAll('imp-toast[undo]')].find((t) => !t.dismissed && (t.message || '').includes('Drag Promo')))`, 'promoted Undo toast');
    await clickSel('#imp-wb-nav button[data-slot-id="v_drag-promo"]');
    await waitFor(`new URLSearchParams(location.search).get('view') === 'v_drag-promo' && (document.querySelector('[data-wb-view="v_drag-promo"]')?.textContent || '').includes('Promo body')`, 'live /?view=v_drag-promo');
    await ev(`window.__impWorkbench.navigateView('views');`);
    await waitViewsReady();
    await ev(`[...document.querySelectorAll('imp-toast[undo]')].find((t) => !t.dismissed && (t.message || '').includes('Drag Promo')).triggerUndo();`);
    await waitFor(`window.__impWorkbench.pages.peek().find((p) => p.id === 'v_drag-promo')?.nav === 'none'`, 'Undo restores page_nav=none');
    assert.deepEqual(await getSlots(), DEFAULT_SLOTS, 'Undo restores prior nav order');
    assert.deepEqual(await ev<unknown>(`return window.__impWorkbench.nav.layout.peek();`), baseLayout, 'Undo restores prior layout');
    const instsAfterPromoUndo = await dsListViewInstances(upstreamUrl);
    assert.equal(instsAfterPromoUndo.filter((x) => x.instance.class_id === 'vc_drag-promo').length, 1, 'reused existing page instance');
    assert.equal(instsAfterPromoUndo.find((x) => x.instance.id === promoId)?.instance.placement.page_nav, 'none');

    // Drag unpromoted vc_drag-fresh with simulated 403 read-only failure -> optimistic slot appears, then rolls back cleanly with danger toast.
    await clearToasts();
    allowHttpError = true;
    await cdp.send('Fetch.enable', { patterns: [{ urlPattern: '*/stores/default/api/v1/commit*', requestStage: 'Request' }] });
    let pausedReqId = '';
    const offFetch = cdp.on('Fetch.requestPaused', (p) => {
      const req = p['request'] as { method?: string; url?: string; postData?: string };
      const rid = String(p['requestId']);
      if (req.method === 'POST' && !pausedReqId && req.postData?.includes('view_instance') && req.postData.includes('vc_drag-fresh')) {
        pausedReqId = rid;
      } else {
        void cdp.send('Fetch.continueRequest', { requestId: rid });
      }
    });
    try {
      const chat = await boxOf('#imp-wb-nav button[data-slot-id="chat"]');
      const dr = await boxOf('#imp-wb-nav button[data-slot-id="brief"]');
      const slot1 = { x: chat.x, y: Math.round((chat.bottom + dr.top) / 2) };
      await startMouseDrag(await boxOf('[data-class-id="vc_drag-fresh"] [data-action="select-class"]', true), slot1);
      await releaseMouse(slot1);
      assert.equal((await getSlots())[1], 'v_drag-fresh', '0 ms optimistic placement of unpromoted v_drag-fresh at slot 1');
      for (let i = 0; i < 60 && !pausedReqId; i++) await sleep(25);
      assert.ok(pausedReqId, 'intercepted POST /api/views/instances');
      await cdp.send('Fetch.fulfillRequest', {
        requestId: pausedReqId,
        responseCode: 403,
        responseHeaders: [{ name: 'Content-Type', value: 'application/json' }],
        body: Buffer.from(JSON.stringify({ error: 'permission denied: read-only scope' })).toString('base64'),
      });
      await waitFor(`!document.querySelector('#imp-wb-nav button[data-slot-id="v_drag-fresh"]')`, 'optimistic slot rolled back on 403');
      assert.deepEqual(await getSlots(), DEFAULT_SLOTS);
      assert.deepEqual(await ev<unknown>(`return window.__impWorkbench.nav.layout.peek();`), baseLayout);
      await waitFor(`Boolean([...document.querySelectorAll('imp-toast')].find((t) => !t.dismissed && t.getAttribute('tone') === 'danger'))`, 'error toast on 403 rollback');
    } finally {
      offFetch();
      await cdp.send('Fetch.disable');
      allowHttpError = false;
    }

    // Offline: reversible unpromoted, promoted & built-in rows stay draggable (queued via views.op); tainted stays blocked.
    // Offline provisional promote shows honest queued toast (not indefinite Pinning...), holds provPage until settle,
    // rolls back with error toast on cancel, and settles to Pinned (tone: ok + Undo) on reconnect commit.
    await ev(`window.__impWorkbench.setOnline(false);`);
    try {
      await waitFor(`window.__impWorkbench.state.sync.peek().phase === 'offline' && document.querySelector('[data-class-id="vc_drag-fresh"] [data-action="delete-class"]')?.hasAttribute('disabled')`, 'catalog offline');
      assert.equal(await ev<string | null>(`return document.querySelector('[data-class-id="vc_drag-fresh"]')?.getAttribute('data-nav-draggable');`), 'true');
      assert.equal(await ev<string | null>(`return document.querySelector('[data-class-id="vc_drag-fresh"]')?.getAttribute('data-nav-drag-blocked');`), null);
      assert.equal(await ev<string | null>(`return document.querySelector('[data-class-id="vc_drag-promo"]')?.getAttribute('data-nav-draggable');`), 'true');
      assert.equal(await ev<string | null>(`return document.querySelector('[data-class-id="vc_drag-promo"]')?.getAttribute('data-nav-drag-blocked');`), null);
      assert.equal(await ev<string | null>(`return document.querySelector('[data-class-id="diff.diff"]')?.getAttribute('data-nav-draggable');`), 'true');
      assert.equal(await ev<string | null>(`return document.querySelector('[data-class-id="vc_drag-taint"]')?.getAttribute('data-nav-drag-blocked');`), 'tainted');

      // (a) Offline provisional promote -> queued toast + held provPage -> pre-send cancel rolls back cleanly with error toast.
      await clearToasts();
      const chatOff = await boxOf('#imp-wb-nav button[data-slot-id="chat"]');
      const briefOff = await boxOf('#imp-wb-nav button[data-slot-id="brief"]');
      const slot1Off = { x: chatOff.x, y: Math.round((chatOff.bottom + briefOff.top) / 2) };
      await startMouseDrag(await boxOf('[data-class-id="vc_drag-fresh"] [data-action="select-class"]', true), slot1Off);
      await releaseMouse(slot1Off);
      assert.equal((await getSlots())[1], 'v_drag-fresh', 'offline provisional v_drag-fresh placed at slot 1 at 0 ms');
      const offToast1 = await ev<{ msg: string; tone: string; dur: number } | null>(`
        const t = [...document.querySelectorAll('imp-toast')].find((x) => !x.dismissed && (x.message || '').includes('Drag Fresh'));
        return t ? { msg: t.message, tone: t.tone, dur: t.duration } : null;
      `);
      assert.equal(offToast1?.msg, 'Queued pin for Drag Fresh', 'offline provisional promote shows queued wording');
      assert.equal(offToast1?.tone, 'neutral');
      assert.ok((offToast1?.dur ?? 0) > 0, 'offline provisional toast has finite duration (not indefinite Pinning...)');
      await waitFor(
        `window.__impWorkbench.state.outbox.peek().some((e) => e.status === 'queued' && e.action?.kind === 'views.op' && e.action?.payload?.op === 'inst.create')`,
        'offline provisional promote enqueued inst.create',
      );
      assert.equal((await getSlots())[1], 'v_drag-fresh', 'provPage held while offline');
      await ev(`
        const op = window.__impWorkbench.state.outbox.peek().find((e) => e.status === 'queued' && e.action?.kind === 'views.op' && e.action?.payload?.op === 'inst.create');
        await window.__impWorkbench.state.cancelQueued(op.clientOpId, { cascade: true });
      `);
      await waitFor(`!document.querySelector('#imp-wb-nav button[data-slot-id="v_drag-fresh"]')`, 'cancelled offline provisional promote rolls back slot');
      assert.deepEqual(await getSlots(), DEFAULT_SLOTS);
      await waitFor(`Boolean([...document.querySelectorAll('imp-toast')].find((t) => !t.dismissed && t.tone === 'danger' && (t.message || '').includes('Cancelled')))`, 'error toast on offline provisional cancel');

      // (b) Offline provisional promote -> reconnect commit reflects Pinned (tone: ok + Undo).
      await clearToasts();
      await startMouseDrag(await boxOf('[data-class-id="vc_drag-fresh"] [data-action="select-class"]', true), slot1Off);
      await releaseMouse(slot1Off);
      assert.equal((await getSlots())[1], 'v_drag-fresh', 'second offline provisional v_drag-fresh at slot 1');
      await waitFor(
        `Boolean([...document.querySelectorAll('imp-toast')].find((t) => !t.dismissed && t.tone === 'neutral' && t.message === 'Queued pin for Drag Fresh' && t.duration > 0))`,
        'queued toast before reconnect',
      );
      await waitFor(
        `window.__impWorkbench.state.outbox.peek().some((e) => e.status === 'queued' && e.action?.kind === 'views.op' && e.action?.payload?.op === 'inst.create')`,
        'second offline inst.create queued',
      );
    } finally {
      await ev(`window.__impWorkbench.setOnline(true);`);
      await waitFor(`!document.querySelector('[data-class-id="vc_drag-fresh"] [data-action="delete-class"]')?.hasAttribute('disabled') && document.querySelector('[data-class-id="vc_drag-fresh"]')?.getAttribute('data-nav-draggable') === 'true'`, 'unpromoted draggable online');
    }
    await waitFor(`window.__impWorkbench.pages.peek().find((p) => p.id === 'v_drag-fresh')?.nav === 'primary'`, 'offline provisional v_drag-fresh committed on reconnect');
    await waitFor(
      `Boolean([...document.querySelectorAll('imp-toast[undo]')].find((t) => !t.dismissed && t.tone === 'ok' && t.message === 'Pinned Drag Fresh to nav'))`,
      'reconnect commit reflects Pinned ok toast with Undo',
    );
    await ev(`[...document.querySelectorAll('imp-toast[undo]')].find((t) => !t.dismissed && t.message === 'Pinned Drag Fresh to nav').triggerUndo();`);
    await waitFor(`!window.__impWorkbench.inspect().pages.includes('v_drag-fresh')`, 'Undo removes reconnect-committed v_drag-fresh');
    assert.deepEqual(await getSlots(), DEFAULT_SLOTS);

    // Drag unpromoted vc_drag-fresh to slot 1 (with custom prior layout) -> promotes, navigates live, and single Undo reverses BOTH nav layout & page promotion!
    await ev(`window.__impWorkbench.nav.move('tasks', 0, { silent: true });`);
    const prevSlots = await getSlots();
    const prevLayout = await ev<unknown>(`return window.__impWorkbench.nav.layout.peek();`);
    await clearToasts();
    const s0 = await boxOf('#imp-wb-nav button[data-slot-id="tasks"]');
    const s1 = await boxOf('#imp-wb-nav button[data-slot-id="chat"]');
    const at1 = { x: s0.x, y: Math.round((s0.bottom + s1.top) / 2) };
    await startMouseDrag(await boxOf('[data-class-id="vc_drag-fresh"] [data-action="select-class"]', true), at1);
    await releaseMouse(at1);
    assert.equal((await getSlots())[1], 'v_drag-fresh', 'v_drag-fresh placed at slot 1 at 0 ms');
    await waitFor(`window.__impWorkbench.pages.peek().find((p) => p.id === 'v_drag-fresh')?.nav === 'primary'`, 'v_drag-fresh promoted in manifest');
    await waitFor(`Boolean([...document.querySelectorAll('imp-toast[undo]')].find((t) => !t.dismissed && t.tone === 'ok' && t.message === 'Pinned Drag Fresh to nav'))`, 'Drag Fresh Undo toast');
    assert.equal((await getSlots())[1], 'v_drag-fresh', 'v_drag-fresh stays at exact slot 1 after refreshPages');

    // Navigate live to /?view=v_drag-fresh via the new nav button, then Undo!
    await clickSel('#imp-wb-nav button[data-slot-id="v_drag-fresh"]');
    await waitFor(`new URLSearchParams(location.search).get('view') === 'v_drag-fresh' && (document.querySelector('[data-wb-view="v_drag-fresh"]')?.textContent || '').includes('Fresh page live')`, 'live /?view=v_drag-fresh mounted');
    await ev(`window.__impWorkbench.navigateView('views');`);
    await waitViewsReady();
    await ev(`[...document.querySelectorAll('imp-toast[undo]')].find((t) => !t.dismissed && (t.message || '').includes('Drag Fresh')).triggerUndo();`);
    await waitFor(`!window.__impWorkbench.inspect().pages.includes('v_drag-fresh')`, 'Undo deregisters promoted v_drag-fresh page');
    assert.deepEqual(await getSlots(), prevSlots, 'Undo restores exact prior custom nav order');
    assert.deepEqual(await ev<unknown>(`return window.__impWorkbench.nav.layout.peek();`), prevLayout, 'Undo restores exact prevLayout');
    const instsAfterFreshUndo = await dsListViewInstances(upstreamUrl);
    assert.equal(instsAfterFreshUndo.filter((x) => x.instance.class_id === 'vc_drag-fresh' && x.instance.lifecycle !== 'closed').length, 0, 'Undo closes auto-created page instance');

    // Non-drag WCAG 2.5.7 parity: single-click Pin button on unpromoted vc_drag-fresh also promotes & pins, and can be re-promoted cleanly (no slug conflict).
    await clearToasts();
    await clickSel('[data-class-id="vc_drag-fresh"] [data-action="toggle-page-nav"]');
    await waitFor(`window.__impWorkbench.pages.peek().find((p) => p.id === 'v_drag-fresh')?.nav === 'primary'`, 'Pin button promotes vc_drag-fresh');
    await waitFor(`Boolean([...document.querySelectorAll('imp-toast[undo]')].find((t) => !t.dismissed && (t.message || '').includes('Drag Fresh')))`, 'Pin button Undo toast');
    await ev(`[...document.querySelectorAll('imp-toast[undo]')].find((t) => !t.dismissed && (t.message || '').includes('Drag Fresh')).triggerUndo();`);
    await waitFor(`!window.__impWorkbench.inspect().pages.includes('v_drag-fresh')`, 'Pin button Undo removes v_drag-fresh');
    await ev(`window.__impWorkbench.nav.reset({ silent: true }); for (const id of ['tasks', 'agents', 'quota']) window.__impWorkbench.nav.setPinned(id, true, { silent: true });`);
  });

  it('3. mobile 443x862 & 375x812: vertical touch scroll, <= 20px OS edge, long-press drag to exact slot + More spill, drop onto More, RTL, >= 44px, 0px overflow & CLS <= 0.01', async () => {
    // Seed a few extra rows so the mobile catalog comfortably scrolls vertically.
    for (let i = 0; i < 6; i++) {
      await dsSeedViewClass(upstreamUrl, {
        slug: `scroll-pad-${i}`, title: `Scroll Pad ${i}`, paradigm: 'imp.markdown@1', spec: { title: `P${i}`, content: `Pad ${i}` },
      });
    }
    await ev(`window.__impWorkbench.nav.reset({ silent: true }); for (const id of ['tasks', 'agents', 'quota']) window.__impWorkbench.nav.setPinned(id, true, { silent: true }); window.__impWorkbench.navigateView('views');`);
    await waitFor(`Boolean(document.querySelector('[data-class-id="vc_scroll-pad-5"]'))`, 'scroll pad rows rendered');

    for (const [w, h] of [[443, 862], [375, 812]] as const) {
      await setVp(w, h, true);
      await ev(`window.__impWorkbench.nav.reset({ silent: true }); for (const id of ['tasks', 'agents', 'quota']) window.__impWorkbench.nav.setPinned(id, true, { silent: true }); document.querySelector('.vw-catalog .vw-scroll').scrollTop = 0;`);
      await clearToasts();
      await resetCls();
      assert.deepEqual(await getSlots(), DEFAULT_MOBILE_SLOTS);
      await assertLayoutOk(`mobile ${w}x${h} before`, true);

      // Vertical touch-scroll stays effortless and never starts a drag.
      await ev(`document.querySelector('.vw-catalog .vw-scroll').scrollTop = 0;`);
      await sleep(30);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: 100, y: 420, id: 10 }] });
      await sleep(20);
      for (const y of [390, 320, 220]) {
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: 100, y, id: 10 }] });
        await sleep(16);
      }
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      await sleep(60);
      const scrolled = await ev<number>(`return document.querySelector('.vw-catalog .vw-scroll').scrollTop;`);
      assert.ok(scrolled > 40, `${w}x${h}: vertical touch scroll moved (got ${scrolled}px)`);
      await assertCleanDragResidue(`${w}x${h} after scroll`);

      // Long-press inside <= 20px OS edge must NOT start a drag (normal tap passes through unsuppressed).
      const edgeB = await boxOf('[data-class-id="diff.diff"] [data-action="select-class"]', true);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: 18, y: edgeB.y, id: 11 }] });
      await sleep(540);
      await assertCleanDragResidue(`${w}x${h} x=18 OS edge ignored`);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      await sleep(40);
      await ev(`if (new URLSearchParams(location.search).get('view_id')) await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'views', view_id: null });`);
      await waitFor(`!new URLSearchParams(location.search).get('view_id') && (document.querySelector('[data-class-id="diff.diff"] [data-action="select-class"]')?.getBoundingClientRect().width ?? 0) > 40`, `${w}x${h} catalog visible after OS-edge release`);

      // Long-press diff and drag vertically down onto mobile #pane-bottombar between slot 0 (chat) and slot 1 (brief).
      const diffB = await boxOf('[data-class-id="diff.diff"] [data-action="select-class"]', true);
      const startX = Math.max(48, Math.min(w - 48, diffB.x));
      const chatB = await boxOf('#imp-wb-nav button[data-slot-id="chat"]');
      const draftsB = await boxOf('#imp-wb-nav button[data-slot-id="brief"]');
      const target = { x: Math.round((chatB.right + draftsB.left) / 2), y: chatB.y };
      const stBefore = await ev<number>(`return document.querySelector('.vw-catalog .vw-scroll').scrollTop;`);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: startX, y: diffB.y, id: 12 }] });
      await waitFor(`Boolean(document.querySelector('[data-part="view-drag-preview"]'))`, `${w}x${h} long-press arms drag preview`);
      for (const pt of [
        { x: startX, y: diffB.y + 18 },
        { x: Math.round((startX + target.x) / 2), y: Math.round((diffB.y + target.y) / 2) },
        target,
      ]) {
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: pt.x, y: pt.y, id: 12 }] });
        await sleep(16);
      }
      const midMob = await ev<{ slot: string | null; indX: number; barState: string | null; st: number }>(`
        const ind = document.querySelector('[data-part="nav-drop-indicator"]');
        const ir = ind?.getBoundingClientRect();
        return {
          slot: ind?.getAttribute('data-slot') ?? null,
          indX: ir ? (ir.left + ir.right) / 2 : -1,
          barState: document.getElementById('pane-bottombar')?.getAttribute('data-drop-target') ?? null,
          st: document.querySelector('.vw-catalog .vw-scroll').scrollTop,
        };
      `);
      assert.equal(midMob.slot, '1', `${w}x${h} mobile indicator at slot 1`);
      assert.ok(Math.abs(midMob.indX - target.x) <= 4, `${w}x${h} indicator X=${midMob.indX} near ${target.x}`);
      assert.equal(midMob.barState, 'over');
      assert.equal(midMob.st, stBefore, `${w}x${h} catalog did not scroll during armed drag`);
      await shot(`nav_drag_${w}_mobile_hover.png`);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });

      // diff sits at visible slot 1; trailing settings spills cleanly into More (overflowCount = 1).
      assert.deepEqual(await getSlots(), ['chat', 'diff', 'brief', 'tasks', 'agents', 'quota', 'settings'], `${w}x${h} diff at slot 1 fills 7 visible slots`);
      assert.equal(await ev<string | null>(`return document.getElementById('imp-wb-nav-customize')?.dataset.overflowCount ?? null;`), '0');
      await assertLayoutOk(`mobile ${w}x${h} after drop`, true);
      await assertCleanDragResidue(`${w}x${h} after drop`);
      assert.ok((await readCls()) <= 0.01, `${w}x${h} CLS <= 0.01`);
    }

    // At 375x812: pin drafts so settings spills into More (overflowCount = 1), then drop runtimes onto mobile More button -> appends to trailing end inside More (overflowCount = 2), then RTL horizontal drop.
    await ev(`window.__impWorkbench.nav.setPinned('drafts', true, { silent: true });`);
    await waitFor(`document.getElementById('imp-wb-nav-customize')?.dataset.overflowCount === '1'`, 'More overflow armed');
    const rtB = await boxOf('[data-class-id="agents.runtimes"] [data-action="select-class"]', true);
    const moreB = await boxOf('#imp-wb-nav-customize');
    const rtX = Math.max(48, Math.min(327, rtB.x));
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: rtX, y: rtB.y, id: 13 }] });
    await waitFor(`Boolean(document.querySelector('[data-part="view-drag-preview"]'))`, 'runtimes long-press armed');
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: rtX, y: rtB.y + 20, id: 13 }] });
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: moreB.x, y: moreB.y, id: 13 }] });
    assert.equal(await ev<string | null>(`return document.getElementById('imp-wb-nav-customize')?.getAttribute('data-drop-over');`), 'true', 'More highlights on hover');
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    assert.equal((await getPinned()).at(-1), 'runtimes', 'drop on More appends to trailing end');
    assert.equal(await ev<string | null>(`return document.getElementById('imp-wb-nav-customize')?.dataset.overflowCount ?? null;`), '2');
    await assertCleanDragResidue('after More drop');

    // RTL mobile drop: drag overflowed settings to slot 1 (between chat on right and diff to its left).
    await ev(`document.documentElement.dir = 'rtl'; await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
    const setB = await boxOf('[data-class-id="workbench.settings"] [data-action="select-class"]', true);
    const rChat = await boxOf('#imp-wb-nav button[data-slot-id="chat"]');
    const rDiff = await boxOf('#imp-wb-nav button[data-slot-id="diff"]');
    assert.ok(rDiff.right <= rChat.left + 1, 'RTL places diff left of chat');
    const rtlTarget = { x: Math.round((rDiff.right + rChat.left) / 2), y: rChat.y };
    const setX = Math.max(48, Math.min(327, setB.x));
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: setX, y: setB.y, id: 14 }] });
    await waitFor(`Boolean(document.querySelector('[data-part="view-drag-preview"]'))`, 'RTL settings long-press armed');
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: setX, y: setB.y + 20, id: 14 }] });
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: rtlTarget.x, y: rtlTarget.y, id: 14 }] });
    const rtlIndX = await ev<number>(`const r = document.querySelector('[data-part="nav-drop-indicator"]')?.getBoundingClientRect(); return r ? (r.left + r.right) / 2 : -1;`);
    assert.ok(Math.abs(rtlIndX - rtlTarget.x) <= 4, `RTL indicator X=${rtlIndX} near ${rtlTarget.x}`);
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    assert.equal((await getSlots())[1], 'settings', 'RTL drop moved settings from More to slot 1');
    await assertLayoutOk('mobile 375x812 RTL after drop', true);
    await assertCleanDragResidue('after RTL mobile drop');
    await ev(`document.documentElement.removeAttribute('dir');`);

    // Quick touch tap still opens inspector without dragging.
    const tapB = await boxOf('[data-class-id="diff.diff"] [data-action="select-class"]', true);
    const tapX = Math.max(48, Math.min(327, tapB.x));
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: tapX, y: tapB.y, id: 15 }] });
    await sleep(40);
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    await waitFor(`new URLSearchParams(location.search).get('view_id') === 'diff.diff'`, 'quick touch tap opens inspector');

    assert.deepEqual(errors, [], `unexpected runtime/HTTP errors: ${errors.join(' | ')}`);
  });
});
