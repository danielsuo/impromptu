// Real-server headless CDP suite for drag-off-bar and hold nav icon removal (task-480):
// mobile customize/edit mode (375x812, 443x862), desktop & tablet rail direct + customize-mode
// drag-off (1024x768 collapsed/expanded, 1440x900), LTR & RTL, full & reduced motion,
// distance + 450ms hold + release commit + Undo exact-slot restoration + reload persistence,
// quick-release non-removal, drag-back disarm & reorder, Escape & pointercancel cancel,
// last-remaining-icon protection, non-destructive unpin (Customize/Omnibox), and 0px overflow.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { findChromeBin, resolveTmpParent } from '../../../../ui/tests/craft_tier_a.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const CHROME = findChromeBin();
const IMP_BIN = [process.env['IMP_BIN'], resolve(REPO_ROOT, 'target/debug/imp'), resolve(REPO_ROOT, 'target/release/imp')]
  .find((p): p is string => Boolean(p && existsSync(p))) ?? null;
const REQUIRE = process.env['IMP_REQUIRE_CDP'] === '1';
const SKIP = !CHROME && !REQUIRE ? 'Chrome unavailable' : !IMP_BIN && !REQUIRE ? 'IMP_BIN unavailable' : false;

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

const READY_EXPR = `Boolean(
  window.__impWorkbench
  && document.getElementById('shell')
  && !document.getElementById('shell').dataset.pluginsPending
  && document.querySelector('[data-widget="workbench.nav"] button[data-slot-id]')
)`;

describe('drag-off-bar and hold nav icon removal CDP (task-480)', { skip: SKIP }, () => {
  let baseUrl = '';
  let srvTmp = '';
  let chrTmp = '';
  let srv: ChildProcess | null = null;
  let chr: ChildProcess | null = null;
  let cdp!: Cdp;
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
      while (Date.now() < end) { if (${expr}) return true; await new Promise((r) => setTimeout(r, 25)); }
      return false;
    `);
    assert.equal(ok, true, `timed out waiting for: ${label}`);
  };

  const setVp = async (width: number, height: number, mobile: boolean): Promise<void> => {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile, ...(mobile ? { maxTouchPoints: 5 } : {}) });
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
  };

  const boxOf = (sel: string): Promise<{ left: number; right: number; top: number; bottom: number; x: number; y: number; w: number; h: number }> =>
    ev(`
      const el = document.querySelector(${JSON.stringify(sel)});
      if (!el) throw new Error('missing ' + ${JSON.stringify(sel)});
      const r = el.getBoundingClientRect();
      return { left: r.left, right: r.right, top: r.top, bottom: r.bottom, x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2), w: r.width, h: r.height };
    `);

  const getSlots = (): Promise<string[]> =>
    ev(`return [...document.querySelectorAll('[data-widget="workbench.nav"] button[data-slot-id]')].map((b) => b.dataset.slotId || '');`);

  const pressKey = async (key: string, code: string, vk: number): Promise<void> => {
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key, code, windowsVirtualKeyCode: vk });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk });
  };

  const clearToasts = async (): Promise<void> => {
    await ev(`const { clearToasts } = await import('@imp/components/toast.js'); clearToasts(document);`);
  };

  const assertCleanDragState = async (label: string): Promise<void> => {
    const state = await ev<{ dragging: string | null; dragRemove: string | null; ghosts: number; itemDrag: number; ov: number }>(`
      const nav = document.getElementById('imp-wb-nav');
      return {
        dragging: nav.getAttribute('data-dragging'),
        dragRemove: nav.getAttribute('data-drag-remove'),
        ghosts: document.querySelectorAll('.imp-wb-nav-drag-ghost').length,
        itemDrag: nav.querySelectorAll('[data-dragging], [data-drag-shift], [data-drag-detached], [data-remove-armed]').length,
        ov: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      };
    `);
    assert.deepEqual(state, { dragging: null, dragRemove: null, ghosts: 0, itemDrag: 0, ov: 0 }, `${label}: clean post-drag state`);
  };

  before(async () => {
    assert.ok(CHROME && IMP_BIN);
    const port = await allocPort();
    baseUrl = `http://127.0.0.1:${port}`;
    srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-ndr-s-'));
    for (const sub of ['data', 'home', 'xdg', 'state', 'ui']) mkdirSync(join(srvTmp, sub), { recursive: true });
    const cfg = join(srvTmp, 'xdg', 'config.toml');
    writeFileSync(cfg, `[ui]\ndeveloper_mode = true\nuser_name = "tester"\ntheme = "terminal-one-dark"\ncolor_scheme = "dark"\n`, { mode: 0o600 });
    const env: NodeJS.ProcessEnv = { ...process.env };
    for (const k of Object.keys(env)) if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
    Object.assign(env, {
      HOME: join(srvTmp, 'home'), XDG_CONFIG_HOME: join(srvTmp, 'xdg'), XDG_STATE_HOME: join(srvTmp, 'state'),
      IMP_REPO_ROOT: REPO_ROOT, IMP_UI_ASSETS_ROOT: REPO_ROOT, IMP_STORE_NO_DAEMON: '1',
    });
    let log = '';
    srv = spawn(IMP_BIN, ['ui', '--config', cfg, '--store', join(srvTmp, 'data', 'store.db'), '--bind', '127.0.0.1', '--port', String(port), '--no-auth', '--no-hot-reload'], {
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

    const cPort = await allocPort();
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-ndr-c-'));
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
        await Promise.race([new Promise((r) => proc.once('exit', r)), sleep(2000)]);
        if (proc.exitCode === null) proc.kill('SIGKILL');
      }
    }
    for (const d of [chrTmp, srvTmp]) if (d) rmSync(d, { recursive: true, force: true });
  });

  it('1. desktop rail (1440x900 LTR/RTL, 1024x768 collapsed & reduced motion): direct perpendicular drag-off, hold/quick-release, drag-back reorder, Escape/pointercancel, Undo & reload', async () => {
    await setVp(1440, 900, false);
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    await waitFor(READY_EXPR, 'workbench ready');
    await ev('await window.__impWorkbench.state.ready;');
    const initial = await getSlots();
    assert.ok(initial.includes('tasks') && initial.includes('drafts') && initial.includes('chat'), `expected core slots: ${initial}`);

    // (a) Quick drag-off released before 450ms hold does NOT remove.
    const railBox = await boxOf('#pane-rail');
    const tasksPt = await boxOf('#imp-wb-nav button[data-slot-id="tasks"]');
    const offX = Math.round(railBox.right + 90);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: tasksPt.x, y: tasksPt.y });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: tasksPt.x, y: tasksPt.y, button: 'left', buttons: 1, clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: tasksPt.x + 14, y: tasksPt.y, button: 'left', buttons: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: offX, y: tasksPt.y, button: 'left', buttons: 1 });
    await sleep(120);
    assert.equal(await ev<string | null>(`return document.getElementById('imp-wb-nav').getAttribute('data-drag-remove');`), 'holding');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: offX, y: tasksPt.y, button: 'left', clickCount: 1 });
    assert.deepEqual(await getSlots(), initial, 'quick release before 450ms does not remove');
    await assertCleanDragState('quick-release');

    // (b) Drag-off -> hold 450ms (arms Remove + collapses gap) -> slide back inside bar disarms & reorders cleanly.
    const chatPt = await boxOf('#imp-wb-nav button[data-slot-id="chat"]');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: tasksPt.x, y: tasksPt.y, button: 'left', buttons: 1, clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: tasksPt.x + 16, y: tasksPt.y, button: 'left', buttons: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: offX, y: tasksPt.y, button: 'left', buttons: 1 });
    await waitFor(`document.getElementById('imp-wb-nav').getAttribute('data-drag-remove') === 'armed'`, 'rail drag-off armed');
    const armedInfo = await ev<{ cue: string; ghostOpen: boolean; gapCollapsed: boolean }>(`
      const g = document.querySelector('.imp-wb-nav-drag-ghost');
      const cue = g?.querySelector('[data-part="nav-remove-cue"]');
      const nextBtn = document.querySelector('#imp-wb-nav button[data-slot-id="tasks"]').nextElementSibling;
      return {
        cue: cue && !cue.hidden ? (cue.textContent || '').trim() : '',
        ghostOpen: Boolean(g && g.dataset.removeState === 'armed'),
        gapCollapsed: Boolean(nextBtn && nextBtn.style.transform.includes('translate3d')),
      };
    `);
    assert.deepEqual(armedInfo, { cue: 'Remove', ghostOpen: true, gapCollapsed: true }, 'armed Remove cue & collapsed gap');
    // Slide back inside bar and drop above chat -> cancels removal and reorders tasks to slot 0!
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: chatPt.x, y: chatPt.y - 4, button: 'left', buttons: 1 });
    assert.equal(await ev<string | null>(`return document.getElementById('imp-wb-nav').getAttribute('data-drag-remove');`), null, 'sliding back disarms');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: chatPt.x, y: chatPt.y - 4, button: 'left', clickCount: 1 });
    assert.equal((await getSlots())[0], 'tasks', 'disarmed drag resumes live reorder');
    await assertCleanDragState('drag-back-reorder');
    await ev(`window.__impWorkbench.nav.reset({ silent: true });`);
    assert.deepEqual(await getSlots(), initial);

    // (c) Escape, pointercancel, and window blur cancel cleanly while armed with 0 mutation,
    // and re-entering the off-bar zone restarts a fresh 450ms hold timer.
    for (const mode of ['escape', 'pointercancel', 'blur'] as const) {
      const pt = await boxOf('#imp-wb-nav button[data-slot-id="tasks"]');
      await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', buttons: 1, clickCount: 1 });
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: pt.x + 14, y: pt.y, button: 'left', buttons: 1 });
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: offX, y: pt.y, button: 'left', buttons: 1 });
      await waitFor(`document.getElementById('imp-wb-nav').getAttribute('data-drag-remove') === 'armed'`, `${mode} armed`);
      if (mode === 'escape') await pressKey('Escape', 'Escape', 27);
      else if (mode === 'pointercancel') await ev(`window.dispatchEvent(new PointerEvent('pointercancel', { pointerId: 1, bubbles: true }));`);
      else await ev(`window.dispatchEvent(new Event('blur'));`);
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: offX, y: pt.y, button: 'left', clickCount: 1 });
      assert.deepEqual(await getSlots(), initial, `${mode} leaves slots unchanged`);
      await assertCleanDragState(mode);
    }

    // Re-entering off-bar zone after sliding back restarts a fresh 450ms hold timer.
    {
      const pt = await boxOf('#imp-wb-nav button[data-slot-id="tasks"]');
      await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', buttons: 1, clickCount: 1 });
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: pt.x + 14, y: pt.y, button: 'left', buttons: 1 });
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: offX, y: pt.y, button: 'left', buttons: 1 });
      await sleep(250);
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: pt.x, y: pt.y, button: 'left', buttons: 1 });
      assert.equal(await ev<string | null>(`return document.getElementById('imp-wb-nav').getAttribute('data-drag-remove');`), null);
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: offX, y: pt.y, button: 'left', buttons: 1 });
      await sleep(250);
      assert.equal(await ev<string | null>(`return document.getElementById('imp-wb-nav').getAttribute('data-drag-remove');`), 'holding', 're-entry restarts fresh 450ms hold timer');
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: offX, y: pt.y, button: 'left', clickCount: 1 });
      assert.deepEqual(await getSlots(), initial, 'release before fresh 450ms timer does not remove');
      await assertCleanDragState('re-entry-timer');
    }

    // Normal click navigation remains unaffected.
    const draftsClickPt = await boxOf('#imp-wb-nav button[data-slot-id="drafts"]');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: draftsClickPt.x, y: draftsClickPt.y, button: 'left', buttons: 1, clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: draftsClickPt.x, y: draftsClickPt.y, button: 'left', clickCount: 1 });
    await waitFor(`window.__impWorkbench.view.peek() === 'drafts'`, 'normal click navigates to drafts');
    await ev(`window.__impWorkbench.navigateView('chat');`);
    await waitFor(`window.__impWorkbench.view.peek() === 'chat'`, 'returned to chat');

    // (d) Direct perpendicular drag-off + hold + release unpins tasks at 0ms, shows Undo restoring exact slot,
    // stays reachable in Customize & Omnibox /, and handles unpinning the active view cleanly.
    await clearToasts();
    const tIdx = initial.indexOf('tasks');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: tasksPt.x, y: tasksPt.y, button: 'left', buttons: 1, clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: tasksPt.x + 14, y: tasksPt.y, button: 'left', buttons: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: offX, y: tasksPt.y, button: 'left', buttons: 1 });
    await waitFor(`document.getElementById('imp-wb-nav').getAttribute('data-drag-remove') === 'armed'`, 'commit armed');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: offX, y: tasksPt.y, button: 'left', clickCount: 1 });
    await waitFor(`!document.querySelector('#imp-wb-nav button[data-slot-id="tasks"]')`, 'tasks unpinned');
    await assertCleanDragState('desktop-commit');
    assert.equal(await ev<string>(`return window.__impWorkbench.view.peek();`), 'chat', 'release does not navigate');
    // Reachable in Customize picker (Available section) and Omnibox `/` while unpinned.
    await ev(`document.getElementById('imp-wb-nav-customize')?.click();`);
    await waitFor(`Boolean(document.querySelector('[data-part="nav-customize-available"] [data-page-id="tasks"]'))`, 'tasks listed in Customize Available');
    await pressKey('Escape', 'Escape', 27);
    const inSlash = await ev<boolean>(`
      const sp = (window.__impWorkbench.omnibox.element.providers || []).find((p) => p.id === 'workbench.omnibox.slash');
      const items = sp ? await sp.query({ trigger: '/', query: 'tasks', target: null, signal: new AbortController().signal }) : [];
      return items.some((i) => i.commandId === 'workbench.view.tasks');
    `);
    assert.equal(inSlash, true, 'unpinned view stays reachable via Omnibox /');
    // Reload persists removal.
    await sleep(120);
    await cdp.send('Page.reload');
    await waitFor(READY_EXPR, 'reload ready');
    await ev('await window.__impWorkbench.state.ready;');
    assert.equal((await getSlots()).includes('tasks'), false, 'unpinned view stays removed across reload');
    // Re-run remove on active view + Undo to verify exact-slot restoration + reload persistence.
    await ev(`window.__impWorkbench.nav.reset({ silent: true }); window.__impWorkbench.navigateView('tasks');`);
    await waitFor(`window.__impWorkbench.view.peek() === 'tasks'`, 'tasks active');
    await clearToasts();
    const tasksPt2 = await boxOf('#imp-wb-nav button[data-slot-id="tasks"]');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: tasksPt2.x, y: tasksPt2.y, button: 'left', buttons: 1, clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: tasksPt2.x + 14, y: tasksPt2.y, button: 'left', buttons: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: offX, y: tasksPt2.y, button: 'left', buttons: 1 });
    await waitFor(`document.getElementById('imp-wb-nav').getAttribute('data-drag-remove') === 'armed'`, 'undo test armed');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: offX, y: tasksPt2.y, button: 'left', clickCount: 1 });
    await waitFor(`!document.querySelector('#imp-wb-nav button[data-slot-id="tasks"]')`, 'active tasks unpinned');
    assert.equal(await ev<string>(`return window.__impWorkbench.view.peek();`), 'tasks', 'active view stays rendered after unpin');
    await waitFor(`Boolean(document.querySelector('imp-toast[undo]'))`, 'Undo toast visible');
    await ev(`document.querySelector('imp-toast[undo]').triggerUndo();`);
    const restored = await getSlots();
    assert.equal(restored[tIdx], 'tasks', 'Undo restores tasks to exact original index');
    assert.deepEqual(restored, initial);
    await sleep(120);
    await cdp.send('Page.reload');
    await waitFor(READY_EXPR, 'undo reload ready');
    await ev('await window.__impWorkbench.state.ready;');
    assert.deepEqual(await getSlots(), initial, 'Undo restoration persists across reload');
    await ev(`window.__impWorkbench.navigateView('chat');`);

    // (e) RTL desktop rail (inline-start on right -> drag LEFT) + 1024x768 collapsed rail + reduced motion
    // + customize-overlay open on desktop rail + mid-drag viewport resize across rail/mobile tiers.
    await setVp(1024, 768, false);
    await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'reduce' }] });
    await ev(`document.documentElement.dir = 'rtl'; document.documentElement.dataset.motion = 'none'; await window.__impWorkbench.dispatcher.dispatch('workbench.nav.toggle_rail', { expanded: false });`);
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
    // Open Customize on rail, then drag-off directly from the rail (customize-mode rail drag-off).
    await ev(`document.getElementById('imp-wb-nav-customize')?.click();`);
    await waitFor(`Boolean(document.querySelector('[data-part="nav-customize-overlay"][open]'))`, 'rail customize open');
    const rtlRail = await boxOf('#pane-rail');
    const rtlDrafts = await boxOf('#imp-wb-nav button[data-slot-id="drafts"]');
    const rtlOffX = Math.round(rtlRail.left - 84);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: rtlDrafts.x, y: rtlDrafts.y, button: 'left', buttons: 1, clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: rtlDrafts.x - 16, y: rtlDrafts.y, button: 'left', buttons: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: rtlOffX, y: rtlDrafts.y, button: 'left', buttons: 1 });
    await waitFor(`document.getElementById('imp-wb-nav').getAttribute('data-drag-remove') === 'armed'`, 'RTL collapsed rail armed');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: rtlOffX, y: rtlDrafts.y, button: 'left', clickCount: 1 });
    await waitFor(`!document.querySelector('#imp-wb-nav button[data-slot-id="drafts"]')`, 'RTL collapsed rail unpinned drafts');
    await assertCleanDragState('rtl-collapsed-rm');
    await ev(`document.documentElement.removeAttribute('dir'); delete document.documentElement.dataset.motion; window.__impWorkbench.nav.reset({ silent: true }); await window.__impWorkbench.dispatcher.dispatch('workbench.nav.toggle_rail', { expanded: true });`);
    await cdp.send('Emulation.setEmulatedMedia', { features: [] });

    // Mid-drag viewport resize across rail -> mobile tier cancels armed drag cleanly with 0 mutation.
    {
      await setVp(1440, 900, false);
      const rBox = await boxOf('#pane-rail');
      const pt = await boxOf('#imp-wb-nav button[data-slot-id="tasks"]');
      const rOffX = Math.round(rBox.right + 90);
      await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', buttons: 1, clickCount: 1 });
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: pt.x + 14, y: pt.y, button: 'left', buttons: 1 });
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: rOffX, y: pt.y, button: 'left', buttons: 1 });
      await waitFor(`document.getElementById('imp-wb-nav').getAttribute('data-drag-remove') === 'armed'`, 'resize-mid-drag armed');
      await setVp(375, 812, true);
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: rOffX, y: pt.y, button: 'left', clickCount: 1 });
      await assertCleanDragState('resize-mid-drag-cancel');
      await setVp(1440, 900, false);
      assert.deepEqual(await getSlots(), initial, 'mid-drag tier resize cancels without removing');
    }

    // (f) Last remaining pinned icon protection (!canUnpin): shows protected cue and never removes.
    for (const id of initial.filter((x) => x !== 'chat')) {
      await ev(`window.__impWorkbench.nav.setPinned(${JSON.stringify(id)}, false, { silent: true });`);
    }
    assert.deepEqual(await getSlots(), ['chat']);
    const loneChat = await boxOf('#imp-wb-nav button[data-slot-id="chat"]');
    const loneRail = await boxOf('#pane-rail');
    const loneOffX = Math.round(loneRail.right + 90);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: loneChat.x, y: loneChat.y, button: 'left', buttons: 1, clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: loneChat.x + 16, y: loneChat.y, button: 'left', buttons: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: loneOffX, y: loneChat.y, button: 'left', buttons: 1 });
    await sleep(520);
    assert.equal(await ev<string | null>(`return document.getElementById('imp-wb-nav').getAttribute('data-drag-remove');`), 'protected');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: loneOffX, y: loneChat.y, button: 'left', clickCount: 1 });
    assert.deepEqual(await getSlots(), ['chat'], 'last remaining icon cannot be removed');
    await assertCleanDragState('last-icon-protected');
    await ev(`window.__impWorkbench.nav.reset({ silent: true });`);
  });

  it('2. mobile bottom bar (375x812 & 443x862): non-edit swipe ignored, customize/edit mode drag-up + hold + release removes & Undo restores exact slot, Customize non-removable', async () => {
    for (const [w, h] of [[375, 812], [443, 862]] as const) {
      await setVp(w, h, true);
      await ev(`window.__impWorkbench.nav.reset({ silent: true });`);
      const before = await getSlots();

      // Non-edit touch swipe upward never enters edit mode or removes.
      const tasksPt = await boxOf('#imp-wb-nav button[data-slot-id="tasks"]');
      const navBox = await boxOf('#imp-wb-nav');
      const upY = Math.round(navBox.top - 96);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: tasksPt.x, y: tasksPt.y, id: 10 }] });
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: tasksPt.x, y: upY, id: 10 }] });
      await sleep(500);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      assert.deepEqual(await getSlots(), before, `${w}x${h} non-edit upward swipe does not remove`);

      // Long-press enters edit mode -> straight upward drag-off + 450ms hold + release removes & Undo restores exact slot.
      await clearToasts();
      const tIdx = before.indexOf('tasks');
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: tasksPt.x, y: tasksPt.y, id: 11 }] });
      await waitFor(`document.getElementById('imp-wb-nav').getAttribute('data-editing') === 'true'`, `${w}x${h} edit mode entered`);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: tasksPt.x, y: tasksPt.y - 18, id: 11 }] });
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: tasksPt.x, y: upY, id: 11 }] });
      await waitFor(`document.getElementById('imp-wb-nav').getAttribute('data-drag-remove') === 'armed'`, `${w}x${h} mobile drag-up armed`);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      await waitFor(`!document.querySelector('#imp-wb-nav button[data-slot-id="tasks"]')`, `${w}x${h} tasks removed`);
      await assertCleanDragState(`mobile-${w}x${h}-commit`);
      await waitFor(`Boolean(document.querySelector('imp-toast[undo]'))`, `${w}x${h} Undo toast`);
      await ev(`document.querySelector('imp-toast[undo]').triggerUndo();`);
      const restored = await getSlots();
      assert.equal(restored[tIdx], 'tasks', `${w}x${h} Undo restores exact slot`);

      // Customize/More button is never draggable/removable even in edit mode.
      const custPt = await boxOf('#imp-wb-nav-customize');
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: custPt.x, y: custPt.y, id: 12 }] });
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: custPt.x, y: upY, id: 12 }] });
      await sleep(500);
      assert.equal(await ev<string | null>(`return document.getElementById('imp-wb-nav').getAttribute('data-dragging');`), null, 'Customize never drags');
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });

      // Exit edit mode cleanly.
      await ev(`document.querySelector('[data-part="nav-edit-bar"] [data-action="nav-edit-done"]')?.click();`);
      await waitFor(`document.getElementById('imp-wb-nav').getAttribute('data-editing') === null`, `${w}x${h} edit mode exited`);
    }
    assert.deepEqual(errors, [], `unexpected runtime/HTTP errors: ${errors.join(' | ')}`);
  });
});
