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
import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';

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

  const apiJson = async (method: string, path: string, body?: unknown): Promise<Record<string, unknown>> => {
    const res = await fetch(`${baseUrl}${path}`, {
      method,
      headers: { Origin: baseUrl, 'Content-Type': 'application/json', Accept: 'application/json' },
      ...(body !== undefined ? { body: JSON.stringify(body) } : {}),
    });
    const text = await res.text();
    assert.ok(res.ok, `${method} ${path} failed (${res.status}): ${text}`);
    return JSON.parse(text) as Record<string, unknown>;
  };

  const readGhostCue = (): Promise<{ state: string | null; cue: string }> =>
    ev(`
      const nav = document.getElementById('imp-wb-nav');
      const g = document.querySelector('.imp-wb-nav-drag-ghost');
      const cue = g?.querySelector('[data-part="nav-remove-cue"]');
      return {
        state: nav.getAttribute('data-drag-remove'),
        cue: cue && !cue.hidden ? (cue.textContent || '').trim() : '',
      };
    `);

  const assertCleanDragState = async (label: string, expectEditing = false): Promise<void> => {
    const state = await ev<{
      dragging: string | null; dragRemove: string | null; editing: string | null;
      editBar: number; ghosts: number; itemDrag: number; inert: number; scrollLock: string; ov: number;
    }>(`
      const nav = document.getElementById('imp-wb-nav');
      return {
        dragging: nav.getAttribute('data-dragging'),
        dragRemove: nav.getAttribute('data-drag-remove'),
        editing: nav.getAttribute('data-editing'),
        editBar: document.querySelectorAll('[data-part="nav-edit-bar"]').length,
        ghosts: document.querySelectorAll('.imp-wb-nav-drag-ghost').length,
        itemDrag: nav.querySelectorAll('[data-dragging], [data-drag-shift], [data-drag-detached], [data-remove-armed]').length,
        inert: [...document.querySelectorAll('[inert]')].filter((e) => !e.hidden && !e.closest('[hidden]') && getComputedStyle(e).display !== 'none' && !e.matches('imp-toast[data-state="exiting"]')).length,
        scrollLock: document.documentElement.style.overflow,
        ov: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      };
    `);
    assert.deepEqual(
      state,
      { dragging: null, dragRemove: null, editing: expectEditing ? 'true' : null, editBar: 0, ghosts: 0, itemDrag: 0, inert: 0, scrollLock: '', ov: 0 },
      `${label}: clean post-drag state`,
    );
  };

  let nextTouchId = 100;
  const tapAt = async (x: number, y: number): Promise<void> => {
    const id = nextTouchId++;
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x, y, id }] });
    await sleep(30);
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
  };
  const tapSel = async (sel: string): Promise<void> => {
    await ev(`document.querySelector(${JSON.stringify(sel)})?.scrollIntoView({ block: 'nearest', behavior: 'instant' });`);
    await ev('await new Promise((r) => requestAnimationFrame(r));');
    const b = await boxOf(sel);
    await tapAt(b.x, b.y);
  };
  const openCustomizeViaNav = async (label: string): Promise<void> => {
    await tapSel('#imp-wb-nav-customize');
    await waitFor(`(() => { const p = document.querySelector('imp-sheet:is([data-part="nav-more-overlay"], [data-part="nav-customize-overlay"])[open][data-state="open"], imp-popover[data-part="nav-customize-overlay"][open][data-state="open"]'); return Boolean(p && getComputedStyle(p).opacity === '1' && getComputedStyle(p).pointerEvents !== 'none'); })()`, `${label} More or Customize open`);
    if (await ev<boolean>(`return Boolean(document.querySelector('[data-part="nav-more-overlay"][open]'));`)) {
      await tapSel('[data-part="nav-more-overlay"] [data-action="open-nav-customize"]');
      await waitFor(`(() => { const p = document.querySelector('imp-sheet[data-part="nav-customize-overlay"][open][data-state="open"], imp-popover[data-part="nav-customize-overlay"][open][data-state="open"]'); return Boolean(p && getComputedStyle(p).opacity === '1' && getComputedStyle(p).pointerEvents !== 'none'); })()`, `${label} More -> Customize open`);
    }
  };
  const enterEditBar = async (label: string): Promise<void> => {
    await openCustomizeViaNav(label);
    await tapSel('[data-part="nav-customize-overlay"] [data-action="nav-edit-bar"]');
    await waitFor(`!document.querySelector('[data-part="nav-customize-overlay"]') && document.getElementById('imp-wb-nav').getAttribute('data-editing') === 'true'`, `${label} Edit bar entered`);
    await sleep(50);
    await assertCleanDragState(`${label}-entered`, true);
  };
  const fireHiddenVisibility = (): Promise<void> => ev(`
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => true });
    try { document.dispatchEvent(new Event('visibilitychange')); }
    finally { delete document.hidden; }
  `);
  const navTouchAction = (): Promise<string> => ev(`return getComputedStyle(document.getElementById('imp-wb-nav')).touchAction;`);

  before(async () => {
    assert.ok(CHROME && IMP_BIN);
    const port = await allocPort();
    baseUrl = `http://127.0.0.1:${port}`;
    srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-ndr-s-'));
    for (const sub of ['data', 'home', 'xdg', 'state', 'ui']) mkdirSync(join(srvTmp, sub), { recursive: true });
    const uiDir = join(srvTmp, 'ui');
    const cfg = join(srvTmp, 'xdg', 'config.toml');
    writeFileSync(cfg, `[ui]\ndeveloper_mode = true\nuser_name = "tester"\ntheme = "terminal-one-dark"\ncolor_scheme = "dark"\n\n[plugins.views]\nenabled = true\nui_dir = ${JSON.stringify(uiDir)}\n`, { mode: 0o600 });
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
    assert.deepEqual(await getSlots(), ['chat', 'brief', 'settings'], 'simplified default nav slots');
    await ev(`for (const id of ['tasks', 'agents', 'quota']) window.__impWorkbench.nav.setPinned(id, true, { silent: true });`);
    const initial = await getSlots();
    assert.ok(initial.includes('tasks') && initial.includes('brief') && initial.includes('chat'), `expected core slots: ${initial}`);
    assert.equal(initial.includes('drafts') || initial.includes('views'), false, `drafts/views omitted by default: ${initial}`);

    // (a) Quick drag-off released before 450ms hold shows 'Hold to remove' immediately and does NOT remove,
    // and <= 20px off-bar sloppy reorder drift stays outside the removal zone.
    const railBox = await boxOf('#pane-rail');
    const tasksPt = await boxOf('#imp-wb-nav button[data-slot-id="tasks"]');
    const offX = Math.round(railBox.right + 72);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: tasksPt.x, y: tasksPt.y });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: tasksPt.x, y: tasksPt.y, button: 'left', buttons: 1, clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: tasksPt.x + 14, y: tasksPt.y, button: 'left', buttons: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: Math.round(railBox.right + 18), y: tasksPt.y, button: 'left', buttons: 1 });
    await sleep(500);
    assert.equal(await ev<string | null>(`return document.getElementById('imp-wb-nav').getAttribute('data-drag-remove');`), null, '<= 20px off-bar drift never enters removal zone');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: offX, y: tasksPt.y, button: 'left', buttons: 1 });
    await sleep(80);
    assert.deepEqual(await readGhostCue(), { state: 'holding', cue: 'Hold to remove' }, 'immediate Hold to remove cue');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: offX, y: tasksPt.y, button: 'left', clickCount: 1 });
    assert.deepEqual(await getSlots(), initial, 'quick release before 450ms does not remove');
    await assertCleanDragState('quick-release');

    // (a2) Initial -6px inward jitter on desktop rail does NOT poison drag-off removal.
    await clearToasts();
    const jitterIdx = initial.indexOf('tasks');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: tasksPt.x, y: tasksPt.y, button: 'left', buttons: 1, clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: tasksPt.x - 6, y: tasksPt.y, button: 'left', buttons: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: offX, y: tasksPt.y, button: 'left', buttons: 1 });
    await sleep(60);
    assert.deepEqual(await readGhostCue(), { state: 'holding', cue: 'Hold to remove' }, '-6px jitter still enters hold zone');
    await waitFor(`document.getElementById('imp-wb-nav').getAttribute('data-drag-remove') === 'armed'`, '-6px jitter arms Remove');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: offX, y: tasksPt.y, button: 'left', clickCount: 1 });
    await waitFor(`!document.querySelector('#imp-wb-nav button[data-slot-id="tasks"]')`, '-6px jitter drag-off removes tasks');
    await assertCleanDragState('desktop-jitter-remove');
    await waitFor(`Boolean(document.querySelector('imp-toast[undo]'))`, '-6px jitter Undo toast');
    await ev(`document.querySelector('imp-toast[undo]').triggerUndo();`);
    assert.equal((await getSlots())[jitterIdx], 'tasks', '-6px jitter Undo restores exact slot');
    assert.deepEqual(await getSlots(), initial);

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
    await ev(`window.__impWorkbench.nav.reset({ silent: true }); for (const id of ['tasks', 'agents', 'quota']) window.__impWorkbench.nav.setPinned(id, true, { silent: true });`);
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
      await sleep(180);
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: pt.x, y: pt.y, button: 'left', buttons: 1 });
      assert.equal(await ev<string | null>(`return document.getElementById('imp-wb-nav').getAttribute('data-drag-remove');`), null);
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: offX, y: pt.y, button: 'left', buttons: 1 });
      await sleep(180);
      assert.equal(await ev<string | null>(`return document.getElementById('imp-wb-nav').getAttribute('data-drag-remove');`), 'holding', 're-entry restarts fresh 450ms hold timer');
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: offX, y: pt.y, button: 'left', clickCount: 1 });
      assert.deepEqual(await getSlots(), initial, 'release before fresh 450ms timer does not remove');
      await assertCleanDragState('re-entry-timer');
    }

    // Normal click navigation remains unaffected.
    const briefClickPt = await boxOf('#imp-wb-nav button[data-slot-id="brief"]');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: briefClickPt.x, y: briefClickPt.y, button: 'left', buttons: 1, clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: briefClickPt.x, y: briefClickPt.y, button: 'left', clickCount: 1 });
    await waitFor(`window.__impWorkbench.view.peek() === 'brief'`, 'normal click navigates to brief');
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
    await ev(`window.__impWorkbench.nav.reset({ silent: true }); for (const id of ['tasks', 'agents', 'quota']) window.__impWorkbench.nav.setPinned(id, true, { silent: true }); window.__impWorkbench.navigateView('tasks');`);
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
    const rtlBrief = await boxOf('#imp-wb-nav button[data-slot-id="brief"]');
    const rtlOffX = Math.round(rtlRail.left - 84);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: rtlBrief.x, y: rtlBrief.y, button: 'left', buttons: 1, clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: rtlBrief.x - 16, y: rtlBrief.y, button: 'left', buttons: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: rtlOffX, y: rtlBrief.y, button: 'left', buttons: 1 });
    await waitFor(`document.getElementById('imp-wb-nav').getAttribute('data-drag-remove') === 'armed'`, 'RTL collapsed rail armed');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: rtlOffX, y: rtlBrief.y, button: 'left', clickCount: 1 });
    await waitFor(`!document.querySelector('#imp-wb-nav button[data-slot-id="brief"]')`, 'RTL collapsed rail unpinned brief');
    await assertCleanDragState('rtl-collapsed-rm');
    await ev(`document.documentElement.removeAttribute('dir'); delete document.documentElement.dataset.motion; window.__impWorkbench.nav.reset({ silent: true }); for (const id of ['tasks', 'agents', 'quota']) window.__impWorkbench.nav.setPinned(id, true, { silent: true }); await window.__impWorkbench.dispatcher.dispatch('workbench.nav.toggle_rail', { expanded: true });`);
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

    // (f) Mounted-widget pages (agents, quota), settings, and promoted v_* View pages all unpin cleanly
    // with exact-slot Undo and reload persistence.
    await setVp(1440, 900, false);
    const mvp = await apiJson('GET', '/api/mvp/plugins') as { enabled?: Array<{ name?: string }> };
    const hasViews = Array.isArray(mvp.enabled) && mvp.enabled.some((e) => e.name === 'views');
    if (hasViews) {
      await apiJson('POST', '/api/views/classes', {
        slug: 'drag-rm-ops', title: 'Drag Rm Ops', paradigm: 'imp.markdown@1', spec: { title: 'Ops', content: 'Hello' },
      });
      await apiJson('POST', '/api/views/instances', {
        class_id: 'vc_drag-rm-ops', workbench_id: 'default', surface: 'page', page_slug: 'v_drag-rm-ops', page_nav: 'primary',
      });
      await ev(`await window.__impWorkbench.refreshPluginManifest();`);
      await waitFor(`Boolean(document.querySelector('#imp-wb-nav button[data-slot-id="v_drag-rm-ops"]'))`, 'v_drag-rm-ops pinned');
    }
    const withPromoted = await getSlots();
    const targetSlots = hasViews ? ['agents', 'quota', 'settings', 'v_drag-rm-ops'] : ['agents', 'quota', 'settings'];
    for (const sid of targetSlots) {
      await clearToasts();
      const idx = withPromoted.indexOf(sid);
      assert.ok(idx >= 0, `expected ${sid} in slots: ${withPromoted}`);
      const rBox = await boxOf('#pane-rail');
      const pt = await boxOf(`#imp-wb-nav button[data-slot-id="${sid}"]`);
      const sOffX = Math.round(rBox.right + 72);
      await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', buttons: 1, clickCount: 1 });
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: sOffX, y: pt.y, button: 'left', buttons: 1 });
      await waitFor(`document.getElementById('imp-wb-nav').getAttribute('data-drag-remove') === 'armed'`, `${sid} armed`);
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: sOffX, y: pt.y, button: 'left', clickCount: 1 });
      await waitFor(`!document.querySelector('#imp-wb-nav button[data-slot-id="${sid}"]')`, `${sid} unpinned`);
      await assertCleanDragState(`unpin-${sid}`);
      await waitFor(`Boolean(document.querySelector('imp-toast[undo]'))`, `${sid} Undo toast`);
      if (sid === 'agents' || sid === 'v_drag-rm-ops') {
        await sleep(160);
        await cdp.send('Page.reload');
        await waitFor(READY_EXPR, `${sid} reload after unpin`);
        await ev('await window.__impWorkbench.state.ready;');
        assert.equal((await getSlots()).includes(sid), false, `${sid} stays unpinned across reload`);
        await ev(`const r = window.__impWorkbench.nav.setPinned(${JSON.stringify(sid)}, true, { index: ${idx}, silent: true }); if (r.settled) await r.settled;`);
        await waitFor(`Boolean(document.querySelector('#imp-wb-nav button[data-slot-id="${sid}"]'))`, `${sid} restored for Undo check`);
        await clearToasts();
        const pt2 = await boxOf(`#imp-wb-nav button[data-slot-id="${sid}"]`);
        await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt2.x, y: pt2.y, button: 'left', buttons: 1, clickCount: 1 });
        await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: sOffX, y: pt2.y, button: 'left', buttons: 1 });
        await waitFor(`document.getElementById('imp-wb-nav').getAttribute('data-drag-remove') === 'armed'`, `${sid} re-armed for Undo`);
        await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: sOffX, y: pt2.y, button: 'left', clickCount: 1 });
        await waitFor(`!document.querySelector('#imp-wb-nav button[data-slot-id="${sid}"]')`, `${sid} unpinned for Undo`);
        await waitFor(`Boolean(document.querySelector('imp-toast[undo]'))`, `${sid} Undo toast 2`);
      }
      await ev(`document.querySelector('imp-toast[undo]').triggerUndo();`);
      await waitFor(`Boolean(document.querySelector('#imp-wb-nav button[data-slot-id="${sid}"]'))`, `${sid} Undo restored`);
      assert.equal((await getSlots())[idx], sid, `${sid} Undo restores exact slot`);
      if (sid === 'agents' || sid === 'v_drag-rm-ops') {
        await sleep(160);
        await cdp.send('Page.reload');
        await waitFor(READY_EXPR, `${sid} undo reload`);
        await ev('await window.__impWorkbench.state.ready;');
        assert.equal((await getSlots())[idx], sid, `${sid} Undo persists across reload`);
      }
    }
    if (hasViews) {
      await ev(`const r = window.__impWorkbench.nav.setPinned('v_drag-rm-ops', false, { silent: true }); if (r.settled) await r.settled; window.__impWorkbench.nav.reset({ silent: true }); for (const id of ['tasks', 'agents', 'quota']) window.__impWorkbench.nav.setPinned(id, true, { silent: true });`);
      await waitFor(`!document.querySelector('#imp-wb-nav button[data-slot-id="v_drag-rm-ops"]')`, 'v_drag-rm-ops cleaned up');
    } else {
      await ev(`window.__impWorkbench.nav.reset({ silent: true }); for (const id of ['tasks', 'agents', 'quota']) window.__impWorkbench.nav.setPinned(id, true, { silent: true });`);
    }

    // (g) Tablet/touch rail (1024x768 + overflowing 1024x280): idle vertical scroll preserved,
    // 1-gesture long-press+drag-off works with 0 pointercancel, and Customize -> Edit bar -> drag-off works.
    {
      await setVp(1024, 280, true);
      const ovScroll = await ev<{ canScroll: boolean; ta: string; x: number; y: number }>(`
        const nav = document.getElementById('imp-wb-nav');
        nav.scrollTop = 0;
        const r = nav.getBoundingClientRect();
        return { canScroll: nav.scrollHeight > nav.clientHeight + 20, ta: getComputedStyle(nav).touchAction, x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2) };
      `);
      assert.equal(ovScroll.canScroll, true, 'short touch rail overflows');
      assert.equal(ovScroll.ta, 'pan-y', 'idle vertical rail keeps touch-action: pan-y');
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: ovScroll.x, y: ovScroll.y + 40, id: 30 }] });
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: ovScroll.x, y: ovScroll.y - 40, id: 30 }] });
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      await sleep(60);
      assert.ok(await ev<number>(`const n = document.getElementById('imp-wb-nav'); const st = n.scrollTop; n.scrollTop = 0; return st;`) > 10, 'idle vertical rail scrolls on touch');

      await setVp(1024, 768, true);
      await ev(`window.__pcRail = 0; document.getElementById('imp-wb-nav').addEventListener('pointercancel', () => { window.__pcRail++; }, { passive: true });`);
      await clearToasts();
      const trBox = await boxOf('#pane-rail');
      const trNavBefore = await boxOf('#imp-wb-nav');
      const trTasks = await boxOf('#imp-wb-nav button[data-slot-id="tasks"]');
      const trOffX = Math.round(trBox.right + 68);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: trTasks.x, y: trTasks.y, id: 31 }] });
      await waitFor(`document.getElementById('imp-wb-nav').getAttribute('data-editing') === 'true'`, '1024x768 touch rail long-press edit mode');
      assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="nav-edit-bar"]'));`), false, 'touch rail has no edit-mode strip');
      assert.equal(await navTouchAction(), 'none', 'touch rail edit mode sets touch-action: none');
      assert.ok(Math.abs((await boxOf('#imp-wb-nav')).h - trNavBefore.h) <= 0.5, 'touch rail nav height unchanged in edit mode');
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: trOffX, y: trTasks.y, id: 31 }] });
      await waitFor(`document.getElementById('imp-wb-nav').getAttribute('data-drag-remove') === 'armed'`, '1024x768 touch rail 1-gesture armed');
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      await waitFor(`!document.querySelector('#imp-wb-nav button[data-slot-id="tasks"]')`, '1024x768 touch rail 1-gesture removed tasks');
      assert.equal(await ev<number>(`return window.__pcRail;`), 0, '1024x768 touch rail 0 pointercancel');
      await assertCleanDragState('touch-rail-1g');
      assert.equal(await navTouchAction(), 'pan-y', 'touch rail restores pan-y after 1-gesture release');
      await ev(`window.__impWorkbench.nav.reset({ silent: true }); for (const id of ['tasks', 'agents', 'quota']) window.__impWorkbench.nav.setPinned(id, true, { silent: true });`);

      // Customize -> Edit bar on touch rail: no strip, no trapped state on outside tap, Escape,
      // blur, visibilitychange (before & during drag), tap-without-drag, unarmed snap-back,
      // pointercancel, mode switch, opening Customize, or 1-gesture drag-off removal.
      const trBrief = await boxOf('#imp-wb-nav button[data-slot-id="brief"]');
      for (const exit of ['outside', 'escape', 'blur', 'hidden', 'tap-item'] as const) {
        await enterEditBar(`rail-${exit}`);
        assert.equal(await navTouchAction(), 'none');
        const viewBefore = await ev<string>(`return window.__impWorkbench.view.peek();`);
        if (exit === 'outside') await tapAt(Math.round(trBox.right + 160), 200);
        else if (exit === 'escape') await pressKey('Escape', 'Escape', 27);
        else if (exit === 'blur') await ev(`window.dispatchEvent(new Event('blur'));`);
        else if (exit === 'hidden') await fireHiddenVisibility();
        else {
          const other = viewBefore === 'brief' ? 'tasks' : 'brief';
          await tapSel(`#imp-wb-nav button[data-slot-id="${other}"]`);
          await sleep(80);
          assert.equal(await ev<string>(`return window.__impWorkbench.view.peek();`), viewBefore, 'rail edit-mode tap release does not navigate');
          assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="nav-context-menu"]'));`), false, 'rail edit-mode tap opens no menu');
        }
        await assertCleanDragState(`rail-exit-${exit}`);
        assert.equal(await navTouchAction(), 'pan-y', `rail restores pan-y after ${exit}`);
      }

      // Active-drag cancel/snap-back paths from touch rail Edit bar clear data-editing & restore pan-y.
      for (const mode of ['quick-release', 'hidden', 'escape', 'cancel'] as const) {
        await enterEditBar(`rail-drag-${mode}`);
        const id = nextTouchId++;
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: trBrief.x, y: trBrief.y, id }] });
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: trOffX, y: trBrief.y, id }] });
        await sleep(60);
        if (mode === 'hidden') await fireHiddenVisibility();
        else if (mode === 'escape') await pressKey('Escape', 'Escape', 27);
        if (mode === 'cancel') await cdp.send('Input.dispatchTouchEvent', { type: 'touchCancel', touchPoints: [] });
        else await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
        assert.deepEqual(await getSlots(), initial, `rail drag ${mode} preserves slots`);
        await assertCleanDragState(`rail-drag-${mode}`);
        assert.equal(await navTouchAction(), 'pan-y', `rail drag ${mode} restores pan-y`);
      }

      // Mode switch while in Edit bar clears data-editing and restores pan-y back on rail.
      await enterEditBar('rail-resize');
      await setVp(443, 862, true);
      await assertCleanDragState('rail-resize-to-mobile');
      await setVp(1024, 768, true);
      assert.equal(await navTouchAction(), 'pan-y', 'rail pan-y restored after mode switch');

      // Reopening Customize from Edit bar exits edit mode; Edit bar -> drag-off removes brief & exits on release.
      await enterEditBar('rail-reopen');
      await openCustomizeViaNav('rail-reopen-cust');
      assert.equal(await ev<string | null>(`return document.getElementById('imp-wb-nav').getAttribute('data-editing');`), null, 'opening Customize exits rail edit mode');
      assert.equal(await navTouchAction(), 'pan-y', 'opening Customize restores rail pan-y');
      await tapSel('[data-part="nav-customize-overlay"] [data-action="nav-edit-bar"]');
      await waitFor(`!document.querySelector('[data-part="nav-customize-overlay"]') && document.getElementById('imp-wb-nav').getAttribute('data-editing') === 'true'`, 'Edit bar closed overlay & entered rail edit mode');
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: trBrief.x, y: trBrief.y, id: 32 }] });
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: trOffX, y: trBrief.y, id: 32 }] });
      await waitFor(`document.getElementById('imp-wb-nav').getAttribute('data-drag-remove') === 'armed'`, 'touch rail edit-mode drag-off armed');
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      await waitFor(`!document.querySelector('#imp-wb-nav button[data-slot-id="brief"]')`, 'touch rail edit-mode removed brief');
      await assertCleanDragState('touch-rail-edit-bar');
      assert.equal(await navTouchAction(), 'pan-y', 'touch rail restores pan-y after Edit bar drag-off');
      await ev(`window.__impWorkbench.nav.reset({ silent: true }); for (const id of ['tasks', 'agents', 'quota']) window.__impWorkbench.nav.setPinned(id, true, { silent: true });`);
      await setVp(1440, 900, false);
    }

    // (h) Last remaining pinned icon protection (!canUnpin): shows Keep 1 cue, never removes, and clears edit mode on snap-back.
    for (const id of initial.filter((x) => x !== 'chat')) {
      await ev(`window.__impWorkbench.nav.setPinned(${JSON.stringify(id)}, false, { silent: true });`);
    }
    assert.deepEqual(await getSlots(), ['chat']);
    await ev(`await window.__impWorkbench.nav.openCustomize(); document.querySelector('[data-part="nav-customize-overlay"] [data-action="nav-edit-bar"]').click();`);
    await assertCleanDragState('last-icon-edit-entered', true);
    const loneChat = await boxOf('#imp-wb-nav button[data-slot-id="chat"]');
    const loneRail = await boxOf('#pane-rail');
    const loneOffX = Math.round(loneRail.right + 72);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: loneChat.x, y: loneChat.y, button: 'left', buttons: 1, clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: loneChat.x + 16, y: loneChat.y, button: 'left', buttons: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: loneOffX, y: loneChat.y, button: 'left', buttons: 1 });
    await sleep(520);
    assert.deepEqual(await readGhostCue(), { state: 'protected', cue: 'Keep 1' }, 'last remaining icon shows Keep 1 cue');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: loneOffX, y: loneChat.y, button: 'left', clickCount: 1 });
    assert.deepEqual(await getSlots(), ['chat'], 'last remaining icon cannot be removed');
    await assertCleanDragState('last-icon-protected');
    assert.equal(await navTouchAction(), 'pan-y', 'Keep 1 snap-back restores rail pan-y');
    await ev(`window.__impWorkbench.nav.reset({ silent: true }); for (const id of ['tasks', 'agents', 'quota']) window.__impWorkbench.nav.setPinned(id, true, { silent: true });`);
  });

  it('2. mobile bottom bar (375x812 & 443x862 incl. iOS host): strip-free 1-gesture fast swipe & ~44px pull, release-to-dismiss, More->Customize->Edit bar exits & direct Unpin, Undo & Customize non-removable', async () => {
    for (const [w, h, ios] of [[375, 812, false], [443, 862, true]] as const) {
      await setVp(w, h, true);
      await ev(`
        if (${ios}) document.documentElement.dataset.impHost = 'ios';
        else delete document.documentElement.dataset.impHost;
        window.__impWorkbench.nav.reset({ silent: true }); for (const id of ['tasks', 'agents', 'quota']) window.__impWorkbench.nav.setPinned(id, true, { silent: true });
        window.__pcMob = 0;
        const nav = document.getElementById('imp-wb-nav');
        if (!nav.__pcHooked) { nav.__pcHooked = true; nav.addEventListener('pointercancel', () => { window.__pcMob++; }, { passive: true }); }
      `);
      const before = await getSlots();
      const restTa = await ev<{ navTa: string; btnTa: string; btnUs: string }>(`
        const nav = document.getElementById('imp-wb-nav');
        const btn = nav.querySelector('button[data-slot-id="tasks"]');
        return { navTa: getComputedStyle(nav).touchAction, btnTa: getComputedStyle(btn).touchAction, btnUs: getComputedStyle(btn).userSelect };
      `);
      assert.deepEqual(restTa, { navTa: 'none', btnTa: 'none', btnUs: 'none' }, `${w}x${h} resting horizontal nav touch-action & user-select`);

      // Non-edit touch swipe upward never enters edit mode or removes.
      const tasksPt = await boxOf('#imp-wb-nav button[data-slot-id="tasks"]');
      const navBox = await boxOf('#imp-wb-nav');
      const upY = Math.round(navBox.top - 96);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: tasksPt.x, y: tasksPt.y, id: 10 }] });
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: tasksPt.x, y: upY, id: 10 }] });
      await sleep(500);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      assert.deepEqual(await getSlots(), before, `${w}x${h} non-edit upward swipe does not remove`);

      // 1-gesture long-press -> single fast straight-upward swipe + hold + release with 0 pointercancel & no strip.
      await clearToasts();
      await ev(`window.__pcMob = 0;`);
      const tIdx = before.indexOf('tasks');
      const barBefore = await boxOf('#pane-bottombar');
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: tasksPt.x, y: tasksPt.y, id: 11 }] });
      await waitFor(`document.getElementById('imp-wb-nav').getAttribute('data-editing') === 'true'`, `${w}x${h} 1-gesture edit mode entered`);
      assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="nav-edit-bar"]'));`), false, `${w}x${h} no edit-mode strip`);
      assert.ok(Math.abs((await boxOf('#pane-bottombar')).top - barBefore.top) <= 0.5, `${w}x${h} bottombar does not shift upward`);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: tasksPt.x, y: upY, id: 11 }] });
      await sleep(60);
      assert.deepEqual(await readGhostCue(), { state: 'holding', cue: 'Hold to remove' }, `${w}x${h} 1-gesture Hold to remove cue`);
      await waitFor(`document.getElementById('imp-wb-nav').getAttribute('data-drag-remove') === 'armed'`, `${w}x${h} 1-gesture mobile drag-up armed`);
      assert.equal(await ev<number>(`return window.__pcMob;`), 0, `${w}x${h} 1-gesture 0 pointercancel`);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      await waitFor(`!document.querySelector('#imp-wb-nav button[data-slot-id="tasks"]')`, `${w}x${h} 1-gesture tasks removed`);
      await assertCleanDragState(`mobile-${w}x${h}-1g-commit`);
      await waitFor(`Boolean(document.querySelector('imp-toast[undo]'))`, `${w}x${h} Undo toast`);
      await ev(`document.querySelector('imp-toast[undo]').triggerUndo();`);
      assert.equal((await getSlots())[tIdx], 'tasks', `${w}x${h} Undo restores exact slot`);

      // Fresh long-press re-enters edit mode: unarmed quick-release snaps back & exits; ~44px pull + hold removes & exits.
      await clearToasts();
      const briefPt = await boxOf('#imp-wb-nav button[data-slot-id="brief"]');
      const bIdx = (await getSlots()).indexOf('brief');
      const curNavBox = await boxOf('#imp-wb-nav');
      const y44 = Math.round(curNavBox.top - 44);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: briefPt.x, y: briefPt.y, id: 15 }] });
      await waitFor(`document.getElementById('imp-wb-nav').getAttribute('data-editing') === 'true'`, `${w}x${h} quick-release edit entered`);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: briefPt.x, y: y44, id: 15 }] });
      await sleep(60);
      assert.deepEqual(await readGhostCue(), { state: 'holding', cue: 'Hold to remove' }, `${w}x${h} ~44px pull enters Hold to remove`);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      assert.deepEqual(await getSlots(), before, `${w}x${h} unarmed quick-release keeps brief`);
      await assertCleanDragState(`mobile-${w}x${h}-quick-release`);

      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: briefPt.x, y: briefPt.y, id: 13 }] });
      await waitFor(`document.getElementById('imp-wb-nav').getAttribute('data-editing') === 'true'`, `${w}x${h} fresh ~44px edit entered`);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: briefPt.x, y: y44, id: 13 }] });
      await waitFor(`document.getElementById('imp-wb-nav').getAttribute('data-drag-remove') === 'armed'`, `${w}x${h} fresh ~44px armed`);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      await waitFor(`!document.querySelector('#imp-wb-nav button[data-slot-id="brief"]')`, `${w}x${h} fresh ~44px brief removed`);
      await assertCleanDragState(`mobile-${w}x${h}-1g-44px`);
      await waitFor(`Boolean(document.querySelector('imp-toast[undo]'))`, `${w}x${h} ~44px Undo toast`);
      await ev(`document.querySelector('imp-toast[undo]').triggerUndo();`);
      assert.equal((await getSlots())[bIdx], 'brief', `${w}x${h} Undo restores exact slot`);
      await clearToasts();

      // More -> Customize navigation -> direct Unpin, then Edit bar non-trapped exits & 1-gesture drag-off.
      await openCustomizeViaNav(`${w}x${h}`);
      await ev(`document.querySelector('[data-part="nav-customize-pinned"] [data-page-id="agents"] [data-action="nav-unpin"]').click();`);
      await waitFor(`!window.__impWorkbench.nav.pinned.peek().includes('agents')`, `${w}x${h} direct Unpin in Customize`);
      await ev(`document.querySelector('[data-part="nav-customize-available"] [data-page-id="agents"] [data-action="nav-pin"]').click();`);
      await waitFor(`window.__impWorkbench.nav.pinned.peek().includes('agents')`, `${w}x${h} re-pinned agents`);
      await clearToasts();

      // Customize/More button is never draggable/removable even from Edit bar (and exits edit mode).
      await tapSel('[data-part="nav-customize-overlay"] [data-action="nav-edit-bar"]');
      await waitFor(`!document.querySelector('[data-part="nav-customize-overlay"]') && document.getElementById('imp-wb-nav').getAttribute('data-editing') === 'true'`, `${w}x${h} Edit bar entered`);
      await sleep(50);
      await assertCleanDragState(`mobile-${w}x${h}-after-edit-bar`, true);
      const custPt = await boxOf('#imp-wb-nav-customize');
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: custPt.x, y: custPt.y, id: 12 }] });
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: custPt.x, y: upY, id: 12 }] });
      await sleep(100);
      assert.equal(await ev<string | null>(`return document.getElementById('imp-wb-nav').getAttribute('data-dragging');`), null, 'Customize never drags');
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      await assertCleanDragState(`mobile-${w}x${h}-cust-no-drag`);

      // Outside tap, tap-without-drag on a nav icon, and Escape all exit mobile Edit bar cleanly.
      for (const exit of ['outside', 'tap-item', 'escape'] as const) {
        await enterEditBar(`${w}x${h}-${exit}`);
        const viewBefore = await ev<string>(`return window.__impWorkbench.view.peek();`);
        if (exit === 'outside') await tapAt(Math.round(w / 2), 200);
        else if (exit === 'escape') await pressKey('Escape', 'Escape', 27);
        else {
          const other = viewBefore === 'tasks' ? 'brief' : 'tasks';
          await tapSel(`#imp-wb-nav button[data-slot-id="${other}"]`);
          await sleep(80);
          assert.equal(await ev<string>(`return window.__impWorkbench.view.peek();`), viewBefore, `${w}x${h} edit-mode tap does not navigate`);
          assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="nav-context-menu"]'));`), false, `${w}x${h} edit-mode tap opens no menu`);
        }
        await assertCleanDragState(`mobile-${w}x${h}-exit-${exit}`);
      }

      // Tapping #imp-wb-nav-customize exits Edit bar and opens More/Customize; Edit bar -> drag-off removes & exits on release.
      await enterEditBar(`${w}x${h}-reopen`);
      await openCustomizeViaNav(`${w}x${h}-reopen-cust`);
      assert.equal(await ev<string | null>(`return document.getElementById('imp-wb-nav').getAttribute('data-editing');`), null, `${w}x${h} opening More/Customize exits edit mode`);
      await tapSel('[data-part="nav-customize-overlay"] [data-action="nav-edit-bar"]');
      await waitFor(`!document.querySelector('[data-part="nav-customize-overlay"]') && document.getElementById('imp-wb-nav').getAttribute('data-editing') === 'true'`, `${w}x${h} Edit bar entered for drag-off`);
      const tasksPt2 = await boxOf('#imp-wb-nav button[data-slot-id="tasks"]');
      const navBox2 = await boxOf('#imp-wb-nav');
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: tasksPt2.x, y: tasksPt2.y, id: 14 }] });
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: tasksPt2.x, y: Math.round(navBox2.top - 48), id: 14 }] });
      await waitFor(`document.getElementById('imp-wb-nav').getAttribute('data-drag-remove') === 'armed'`, `${w}x${h} Edit bar drag-off armed`);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      await waitFor(`!document.querySelector('#imp-wb-nav button[data-slot-id="tasks"]')`, `${w}x${h} Edit bar drag-off removed tasks`);
      await assertCleanDragState(`mobile-${w}x${h}-edit-bar-commit`);
      await ev(`delete document.documentElement.dataset.impHost;`);
    }
    assert.deepEqual(errors, [], `unexpected runtime/HTTP errors: ${errors.join(' | ')}`);
  });
});
