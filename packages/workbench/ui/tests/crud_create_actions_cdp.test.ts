// Real-server headless CDP suite for standardized CRUD creation buttons:
// default icon-only plus immediately inline-start of refresh across views,
// tasks, and agents (320/375x812/443x862/1440x900, LTR/RTL, dark/light),
// zero duplicate in-page New view/refresh buttons, visible top-status slots,
// pointerdown dialog prefetch + dialog open, offline disable, mobile detail
// clear/restore, standalone views.catalog [plus, refresh] parity,
// user repositioning (context menu, Alt+Arrow, commands) + reload persistence
// + 0ms reset with Undo, and sign-out/purge wipe.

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
  dsSeedProjectedPageViews,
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
const SHOTS_DIR = process.env['IMP_CRUD_SHOTS_DIR']?.trim() || '';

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

const CLS_PROBE = `(() => {
  window.__crudCls = 0;
  try {
    new PerformanceObserver((list) => {
      for (const e of list.getEntries()) {
        if (!e.hadRecentInput) window.__crudCls += e.value;
      }
    }).observe({ type: 'layout-shift', buffered: true });
  } catch {}
})();`;

describe('CRUD create actions CDP', { skip: SKIP, timeout: 180_000 }, () => {
  let srv: ChildProcess | null = null;
  let chr: ChildProcess | null = null;
  let cdp: Cdp | null = null;
  let srvTmp = '';
  let chrTmp = '';
  let baseUrl = '';
  let allowNetErr = false;
  const errors: string[] = [];
  const reqUrls: string[] = [];

  const ev = async <T = unknown>(body: string): Promise<T> => {
    const res = await cdp!.send('Runtime.evaluate', {
      expression: `(async () => { ${body} })()`,
      awaitPromise: true,
      returnByValue: true,
    });
    if (res['exceptionDetails']) throw new Error(`eval failed: ${JSON.stringify(res['exceptionDetails'])}`);
    return (res['result'] as { value?: T } | undefined)?.value as T;
  };

  const waitFor = async (expr: string, label: string, ms = 15_000): Promise<void> => {
    const ok = await ev<boolean>(`
      const end = Date.now() + ${ms};
      while (Date.now() < end) { if (${expr}) return true; await new Promise((r) => setTimeout(r, 30)); }
      return false;
    `);
    if (!ok) {
      const diag = await ev<Record<string, unknown>>(`return {
        href: location.href,
        wb: Boolean(window.__impWorkbench),
        tb: document.querySelector('#pane-topbar')?.innerHTML?.slice(0, 500) ?? null,
        cat: Boolean(document.querySelector('[data-widget="views.catalog"]')),
        inShell: document.querySelector('section.vw-catalog')?.getAttribute('data-in-shell') ?? null,
        pluginsPending: Boolean(document.querySelector('[data-plugins-pending="true"]')),
        rows: document.querySelectorAll('[data-widget="views.catalog"] .vw-row').length,
        newBtns: [...document.querySelectorAll('[data-action="new-class"]')].map((e) => e.tagName + ':' + e.parentElement?.className),
        menus: [...document.querySelectorAll('imp-menu')].map((e) => e.getAttribute('data-part') + ':' + e.hasAttribute('open')),
        menuDefined: Boolean(customElements.get('imp-menu')),
        pages: window.__impWorkbench?.inspect?.()?.pages ?? null,
      };`).catch((e: unknown) => ({ err: String(e) }));
      const menuReqs = reqUrls.filter((u) => u.includes('menu'));
      assert.fail(`timed out waiting for: ${label} | diag=${JSON.stringify(diag)} | menuReqs=${JSON.stringify(menuReqs)} | errors=${JSON.stringify(errors.slice(0, 5))}`);
    }
  };

  const setVp = async (width: number, height: number, mobile: boolean): Promise<void> => {
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: mobile, ...(mobile ? { maxTouchPoints: 5 } : {}) });
    await cdp!.send('Emulation.setEmulatedMedia', {
      features: mobile
        ? [{ name: 'pointer', value: 'coarse' }, { name: 'any-pointer', value: 'coarse' }]
        : [{ name: 'pointer', value: 'fine' }, { name: 'any-pointer', value: 'fine' }],
    });
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
  };

  const waitVisible = (sel: string, label: string, ms = 15_000): Promise<void> =>
    waitFor(
      `(() => { const el = document.querySelector(${JSON.stringify(sel)}); if (!el || el.hidden) return false; const cs = getComputedStyle(el); const r = el.getBoundingClientRect(); return cs.display !== 'none' && cs.visibility === 'visible' && r.width > 0 && r.height > 0; })()`,
      label,
      ms,
    );

  const navigateFresh = async (url: string): Promise<void> => {
    await ev('window.__crudStaleDoc = true;').catch(() => undefined);
    await cdp!.send('Page.navigate', { url });
    await waitFor('!window.__crudStaleDoc && Boolean(window.__impWorkbench)', `navigate ${url}`);
  };

  const centerOf = async (sel: string): Promise<{ x: number; y: number }> => {
    await waitVisible(sel, `visible ${sel}`);
    return ev<{ x: number; y: number }>(`
      const el = document.querySelector(${JSON.stringify(sel)});
      if (!el) throw new Error('missing ' + ${JSON.stringify(sel)});
      const r = el.getBoundingClientRect();
      if (r.width <= 0 || r.height <= 0) throw new Error('zero rect ' + ${JSON.stringify(sel)});
      return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2) };
    `);
  };

  const clickSel = async (sel: string, button: 'left' | 'right' = 'left'): Promise<void> => {
    const pt = await centerOf(sel);
    const buttons = button === 'right' ? 2 : 1;
    await cdp!.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: pt.x, y: pt.y });
    await cdp!.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button, buttons, clickCount: 1 });
    await cdp!.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button, buttons: 0, clickCount: 1 });
  };

  const shot = async (name: string): Promise<void> => {
    if (!SHOTS_DIR) return;
    mkdirSync(SHOTS_DIR, { recursive: true });
    const res = await cdp!.send('Page.captureScreenshot', { format: 'png' });
    writeFileSync(join(SHOTS_DIR, name), Buffer.from(String(res['data'] ?? ''), 'base64'));
  };

  let proxy: PluginOverlayProxy | null = null;

  before(async () => {
    assert.ok(CHROME, 'Chrome required');
    assert.ok(IMP_BIN, 'IMP_BIN required');
    const port = await allocPort();
    baseUrl = `http://127.0.0.1:${port}`;
    srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-crud-s-'));
    for (const sub of ['data', 'home', 'xdg', 'state', 'ui']) mkdirSync(join(srvTmp, sub), { recursive: true });
    const cfg = join(srvTmp, 'xdg', 'config.toml');
    writeFileSync(
      cfg,
      `[ui]\ndeveloper_mode = true\nuser_name = "tester"\ntheme = "terminal-one-dark"\ncolor_scheme = "dark"\n\n[plugins.views]\nenabled = true\nui_dir = ${JSON.stringify(join(srvTmp, 'ui'))}\n`,
      { mode: 0o600 },
    );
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
    assert.equal(ready, true, `server not ready: ${log}`);
    const upstreamUrl = baseUrl;
    proxy = await startPluginOverlayProxy({
      upstreamBase: upstreamUrl,
      plugins: [buildFirstPartyPluginSpec(REPO_ROOT, 'packages/views')],
    });
    baseUrl = proxy.url;
    await dsSeedProjectedPageViews(upstreamUrl, await readMvpPlugins(baseUrl));

    const cPort = await allocPort();
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-crud-c-'));
    chr = spawn(CHROME, ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', `--remote-debugging-port=${cPort}`, `--user-data-dir=${chrTmp}`, 'about:blank'], { stdio: 'ignore' });
    let wsUrl = '';
    for (let i = 0; i < 120 && !wsUrl; i++) {
      try {
        const list = (await (await fetch(`http://127.0.0.1:${cPort}/json/list`)).json()) as Array<{ type?: string; webSocketDebuggerUrl?: string }>;
        wsUrl = list.find((t) => t.type === 'page')?.webSocketDebuggerUrl ?? '';
      } catch { /* retry */ }
      if (!wsUrl) await sleep(50);
    }
    assert.ok(wsUrl, 'missing Chrome WS URL');
    cdp = await openCdp(wsUrl);
    await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable'), cdp.send('Network.enable')]);
    await cdp.send('Network.setBypassServiceWorker', { bypass: true });
    await cdp.send('Page.addScriptToEvaluateOnNewDocument', { source: CLS_PROBE });
    cdp.on('Runtime.exceptionThrown', (p) => errors.push(`pageerror: ${JSON.stringify(p['exceptionDetails'])}`));
    cdp.on('Runtime.consoleAPICalled', (p) => {
      if (p['type'] === 'error' && !allowNetErr) errors.push(`console.error: ${JSON.stringify(p['args'])}`);
    });
    cdp.on('Network.requestWillBeSent', (p) => {
      const u = (p['request'] as { url?: string } | undefined)?.url;
      if (u) reqUrls.push(u);
    });
    cdp.on('Network.responseReceived', (p) => {
      const r = p['response'] as { status?: number; url?: string } | undefined;
      if (r && (r.status ?? 0) >= 500) errors.push(`http ${r.status}: ${r.url}`);
    });
  });

  after(async () => {
    cdp?.close();
    await stopProcAndWait(chr);
    await proxy?.close();
    await stopProcAndWait(srv);
    for (const dir of [chrTmp, srvTmp]) await rmDirAsync(dir);
  });

  it('1. places icon-only plus immediately inline-start of refresh across views/tasks/agents (320/375/443/1440, LTR/RTL, dark/light)', async () => {
    const pages = [
      { view: 'views', action: 'new-class', label: 'New view', refreshAction: 'refresh-views', ready: '[data-widget="views.catalog"] .vw-row' },
      { view: 'tasks', action: 'new-task', label: 'New task', refreshAction: 'reload-ui', ready: '.imp-tasks-shell' },
      { view: 'agents', action: 'add-agent', label: 'New agent', refreshAction: 'reload-ui', ready: '.swarm-agents' },
    ] as const;

    for (const pg of pages) {
      await setVp(443, 862, true);
      await navigateFresh(`${baseUrl}/?view=${pg.view}`);
      await waitFor(`Boolean(document.querySelector(${JSON.stringify(pg.ready)}))`, `${pg.view} ready`);
      await waitVisible(`#pane-topbar [data-action="${pg.action}"]`, `${pg.view} topbar + visible`);
      await ev('await window.__impWorkbench.state.ready; await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
      const cls = await ev<number>('return window.__crudCls || 0;');
      assert.ok(cls <= 0.01, `${pg.view} boot CLS ${cls} > 0.01`);
      if (pg.view === 'views') await shot('views_443x862_dark_ltr.png');

      for (const [w, h, mobile] of [[320, 640, true], [375, 812, true], [443, 862, true], [1440, 900, false]] as const) {
        await setVp(w, h, mobile);
        for (const dir of ['ltr', 'rtl'] as const) {
          for (const scheme of ['dark', 'light'] as const) {
            const m = await ev<{
              dupCount: number; role: string | null; icon: string | null; text: string;
              ariaLabel: string | null; title: string; hasPopup: string | null;
              refreshActions: string[]; adjacent: boolean; gap: number;
              w: number; h: number; overlap: string | null; docOv: number; tbOv: number;
              inHeaderBtns: number; fbLast: boolean;
            }>(`
              document.documentElement.dir = ${JSON.stringify(dir)};
              document.documentElement.dataset.scheme = ${JSON.stringify(scheme)};
              await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
              const bar = document.querySelector('#pane-topbar .imp-wb-topbar');
              const vis = (el) => {
                if (!el || el.hidden || el.closest('[hidden]')) return false;
                const cs = getComputedStyle(el);
                if (cs.display === 'none' || cs.visibility === 'hidden') return false;
                const r = el.getBoundingClientRect();
                return r.width > 0 && r.height > 0;
              };
              const c = bar.querySelector('[data-action="${pg.action}"]');
              const iconBtns = [...bar.querySelectorAll('.imp-wb-topbar-right button, [data-part="view-actions-create"] button')].filter(vis);
              const refreshBtns = iconBtns.filter((b) => b.dataset.part !== 'sync-chip' && b.querySelector('imp-icon')?.getAttribute('name') === 'refresh-cw');
              const sorted = [...iconBtns].sort((a, b) => a.getBoundingClientRect().left - b.getBoundingClientRect().left);
              const ci = sorted.indexOf(c);
              const ri = sorted.indexOf(refreshBtns[0]);
              const cr = c.getBoundingClientRect();
              const rr = refreshBtns[0] ? refreshBtns[0].getBoundingClientRect() : null;
              const adjacent = ${dir === 'ltr' ? 'ci >= 0 && ri === ci + 1' : 'ri >= 0 && ci === ri + 1'};
              const gap = rr ? (${dir === 'ltr' ? 'rr.left - cr.right' : 'cr.left - rr.right'}) : -999;
              let overlap = null;
              for (let i = 0; i < sorted.length - 1; i++) {
                const a = sorted[i].getBoundingClientRect(), b = sorted[i + 1].getBoundingClientRect();
                if (a.right > b.left + 0.5) { overlap = (sorted[i].dataset.action || i) + '/' + (sorted[i + 1].dataset.action || (i + 1)); break; }
              }
              const fb = bar.querySelector('#imp-wb-feedback-btn');
              const fbLast = !vis(fb) || (${dir === 'ltr' ? 'sorted[sorted.length - 1] === fb' : 'sorted[0] === fb'});
              const inHeaderBtns = [...document.querySelectorAll('[data-widget="views.catalog"] .vw-header imp-button')].filter(vis).length;
              return {
                dupCount: document.querySelectorAll('[data-action="${pg.action}"]').length,
                role: c.getAttribute('data-action-role'),
                icon: c.querySelector('imp-icon')?.getAttribute('name') ?? null,
                text: (c.textContent || '').trim(),
                ariaLabel: c.getAttribute('aria-label'),
                title: c.title,
                hasPopup: c.getAttribute('aria-haspopup'),
                refreshActions: refreshBtns.map((b) => b.dataset.action || ''),
                adjacent, gap, w: cr.width, h: cr.height, overlap,
                docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
                tbOv: bar.scrollWidth - bar.clientWidth,
                inHeaderBtns, fbLast,
              };
            `);
            const tag = `${pg.view}@${w}x${h}/${dir}/${scheme}`;
            assert.equal(m.dupCount, 1, `${tag}: single [data-action]`);
            assert.equal(m.role, 'create', `${tag}: role`);
            assert.equal(m.icon, 'plus', `${tag}: icon`);
            assert.equal(m.text, '', `${tag}: icon-only`);
            assert.equal(m.ariaLabel, pg.label, `${tag}: aria-label`);
            assert.equal(m.title, pg.label, `${tag}: title`);
            assert.equal(m.hasPopup, 'dialog', `${tag}: hasPopup`);
            assert.deepEqual(m.refreshActions, [pg.refreshAction], `${tag}: single refresh icon`);
            assert.equal(m.adjacent, true, `${tag}: plus immediately inline-start of refresh (gap=${m.gap})`);
            assert.ok(m.gap >= -0.5 && m.gap <= 8, `${tag}: tight gap ${m.gap}`);
            assert.equal(m.overlap, null, `${tag}: overlap`);
            assert.equal(m.fbLast, true, `${tag}: feedback trailing`);
            assert.ok(m.tbOv <= 0, `${tag}: topbar overflow ${m.tbOv}`);
            if (w >= 375) assert.ok(m.docOv <= 0, `${tag}: doc overflow ${m.docOv}`);
            if (mobile) assert.ok(m.w >= 43.5 && m.h >= 43.5, `${tag}: hit target ${m.w}x${m.h}`);
            if (pg.view === 'views') assert.equal(m.inHeaderBtns, 0, `${tag}: zero duplicate in-header buttons`);
          }
        }
      }
      await ev(`document.documentElement.dir = 'ltr'; document.documentElement.dataset.scheme = 'dark';`);
      if (pg.view === 'views') {
        await setVp(1440, 900, false);
        await shot('views_1440x900_dark_ltr.png');
      }
    }

    // Visible top-status slot on agents keeps + immediately inline-start of reload-ui.
    const withSlot = await ev<string[]>(`
      const disp = window.__impWorkbench.registerChromeSlot({
        id: 'test.st', plugin: 'test', region: 'top-status', order: 10,
        icon: 'info', ariaLabel: 'Status', action: { kind: 'command', commandId: 'ui.undo' },
      });
      await new Promise((r) => requestAnimationFrame(r));
      const order = [...document.querySelectorAll('#pane-topbar .imp-wb-topbar-right button')]
        .filter((b) => !b.hidden && getComputedStyle(b).display !== 'none' && b.getBoundingClientRect().width > 0)
        .sort((a, b) => a.getBoundingClientRect().left - b.getBoundingClientRect().left)
        .map((b) => b.dataset.action || b.dataset.slotId || '');
      disp();
      return order;
    `);
    const ci = withSlot.indexOf('add-agent');
    assert.ok(ci > 0 && withSlot[ci - 1] === 'test.st' && withSlot[ci + 1] === 'reload-ui', `unexpected order: ${JSON.stringify(withSlot)}`);
  });

  it('2. prefetches & opens New view dialog, gates offline, clears on mobile detail, and keeps standalone [plus, refresh]', async () => {
    await setVp(443, 862, true);
    reqUrls.length = 0;
    await navigateFresh(`${baseUrl}/?view=views`);
    await waitFor(`Boolean(document.querySelector('[data-widget="views.catalog"] .vw-row'))`, 'views ready');
    await waitVisible('#pane-topbar [data-action="new-class"]', 'views topbar + visible');
    const beforeDlg = reqUrls.some((u) => u.includes('views_dialogs.js'));
    assert.equal(beforeDlg, false, 'views_dialogs.js stays lazy before pointerdown');

    // pointerdown alone prefetches views_dialogs.js without opening dialog.
    const pt = await centerOf('#pane-topbar [data-action="new-class"]');
    await cdp!.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
    await cdp!.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 10, y: 10 });
    await cdp!.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: 10, y: 10, button: 'left', clickCount: 1 });
    for (let i = 0; i < 60 && !reqUrls.some((u) => u.includes('views_dialogs.js')); i++) await sleep(50);
    assert.equal(reqUrls.some((u) => u.includes('views_dialogs.js')), true, 'pointerdown prefetched views_dialogs.js');
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="views-editor-dialog"][open]'));`), false);

    // Click opens dialog; Escape closes and restores focus to topbar +.
    await clickSel('#pane-topbar [data-action="new-class"]');
    await waitFor(`Boolean(document.querySelector('[data-part="views-editor-dialog"][open]'))`, 'editor dialog open');
    await cdp!.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await cdp!.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await waitFor(`!document.querySelector('[data-part="views-editor-dialog"][open]')`, 'editor dialog closed');
    await waitFor(`document.activeElement?.getAttribute('data-action') === 'new-class'`, 'focus restored to topbar +');

    // Offline disables topbar new-class and refresh-views.
    allowNetErr = true;
    try {
      await cdp!.send('Network.emulateNetworkConditions', { offline: true, latency: 0, downloadThroughput: 0, uploadThroughput: 0 });
      await ev(`window.dispatchEvent(new Event('offline'));`);
      await waitFor(`document.querySelector('#pane-topbar [data-action="new-class"]')?.disabled === true && document.querySelector('#pane-topbar [data-action="refresh-views"]')?.disabled === true`, 'offline disabled');
    } finally {
      await cdp!.send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
      await ev(`window.dispatchEvent(new Event('online'));`);
      allowNetErr = false;
    }
    await waitFor(`document.querySelector('#pane-topbar [data-action="new-class"]')?.disabled === false`, 'online re-enabled');

    // Mobile detail clears topbar CRUD actions; returning restores them.
    await clickSel('[data-widget="views.catalog"] .vw-row [data-action="select-class"]');
    await waitFor(`Boolean(new URLSearchParams(location.search).get('view_id')) && !document.querySelector('#pane-topbar [data-part="view-actions"]')`, 'mobile detail cleared view-actions');
    assert.equal(await ev<boolean>(`return document.querySelector('#pane-topbar [data-action="reload-ui"]')?.hidden === false;`), true);
    await ev(`window.__impWorkbench.navigateView('views', { view_id: '' });`);
    await waitFor(`Boolean(document.querySelector('#pane-topbar [data-action="new-class"]'))`, 'returned to catalog restores +');

    // Standalone views.catalog outside workbench.shell renders icon-only [plus, refresh] in LTR & RTL.
    const catUrl = reqUrls.find((u) => u.includes('views_catalog.js'));
    assert.ok(catUrl, 'found views_catalog.js URL');
    const solo = await ev<{
      actions: string[]; iconOnly: boolean[]; texts: string[]; labels: Array<string | null>;
      hasPopup: string | null; ltrLeft: boolean; rtlRight: boolean; emptyCta: boolean;
    }>(`
      const mod = await import(${JSON.stringify(catUrl)});
      const host = document.createElement('div');
      host.style.cssText = 'position:fixed;inset:0;z-index:9999;background:var(--imp-surface-1);';
      document.body.appendChild(host);
      const ac = new AbortController();
      const emptyClient = {
        baseUrl: location.origin,
        resolveUrl: (u) => u,
        fetch: async () => new Response('{}', { status: 200 }),
        json: async () => ({ classes: [], instances: [] }),
      };
      const soloParams = { view: 'views' };
      mod.mountViewsCatalog(host, {
        paneId: 'solo-views',
        state: window.__impWorkbench.state,
        params: { value: soloParams, peek: () => soloParams, subscribe: () => () => {} },
        signal: ac.signal,
        dispatch: async () => ({ ok: true }),
      }, { client: emptyClient, offlineCache: null, getStoreId: () => 'solo-empty' });
      const end = Date.now() + 4000;
      while (Date.now() < end && !host.querySelector('[data-action="empty-new-class"]')) {
        await new Promise((r) => setTimeout(r, 30));
      }
      const btns = [...host.querySelectorAll('.vw-header imp-button')];
      const r0 = btns[0].getBoundingClientRect(), r1 = btns[1].getBoundingClientRect();
      const ltrLeft = r0.right <= r1.left + 0.5;
      host.dir = 'rtl';
      await new Promise((r) => requestAnimationFrame(r));
      const rr0 = btns[0].getBoundingClientRect(), rr1 = btns[1].getBoundingClientRect();
      const rtlRight = rr1.right <= rr0.left + 0.5;
      const emptyBtn = host.querySelector('[data-action="empty-new-class"]');
      emptyBtn?.dispatchEvent(new CustomEvent('imp-action', { bubbles: true }));
      const dEnd = Date.now() + 3000;
      while (Date.now() < dEnd && !document.querySelector('[data-part="views-editor-dialog"][open]')) {
        await new Promise((r) => setTimeout(r, 30));
      }
      const emptyOpened = Boolean(document.querySelector('[data-part="views-editor-dialog"][open]'));
      const out = {
        actions: btns.map((b) => b.dataset.action || ''),
        iconOnly: btns.map((b) => b.hasAttribute('icon-only')),
        texts: btns.map((b) => (b.textContent || '').trim()),
        labels: btns.map((b) => b.getAttribute('aria-label')),
        hasPopup: btns[0].getAttribute('aria-haspopup'),
        ltrLeft, rtlRight,
        emptyCta: Boolean(emptyBtn) && emptyOpened,
      };
      ac.abort();
      host.remove();
      return out;
    `);
    assert.deepEqual(solo.actions, ['new-class', 'refresh-views']);
    assert.deepEqual(solo.iconOnly, [true, true]);
    assert.deepEqual(solo.texts, ['', '']);
    assert.deepEqual(solo.labels, ['New view', 'Refresh views']);
    assert.equal(solo.hasPopup, 'dialog');
    assert.equal(solo.ltrLeft, true);
    assert.equal(solo.rtlRight, true);
    assert.equal(solo.emptyCta, true);
  });

  it('3. repositions create button via context menu & commands, persists across reload, resets at 0ms with Undo, and wipes on sign-out', async () => {
    await setVp(1440, 900, false);
    await navigateFresh(`${baseUrl}/?view=views`);
    await waitVisible('#pane-topbar [data-action="new-class"]', 'views ready');
    await ev('await window.__impWorkbench.state.ready;');

    const visualOrder = () => ev<string[]>(`
      return [...document.querySelectorAll('#pane-topbar .imp-wb-topbar-right button, #pane-topbar [data-part="view-actions-create"] button')]
        .filter((b) => !b.hidden && b.dataset.part !== 'sync-chip' && getComputedStyle(b).display !== 'none' && getComputedStyle(b).visibility === 'visible' && b.getBoundingClientRect().width > 0)
        .sort((a, b) => a.getBoundingClientRect().left - b.getBoundingClientRect().left)
        .map((b) => b.dataset.action || '');
    `);

    // Right-click opens lazy <imp-menu> without clobbering aria-haspopup="dialog".
    await clickSel('#pane-topbar [data-action="new-class"]', 'right');
    await waitFor(`Boolean(document.querySelector('imp-menu[data-part="view-action-menu"][open][data-state="open"]'))`, 'action menu open');
    assert.equal(await ev<string | null>(`return document.querySelector('#pane-topbar [data-action="new-class"]')?.getAttribute('aria-haspopup');`), 'dialog');
    await clickSel('imp-menu[data-part="view-action-menu"] [data-item-id="place:after-refresh"]');
    // imp-menu closes synchronously while topbar's P1 view-actions effect flushes on rAF.
    await waitFor(
      `!document.querySelector('imp-menu[data-part="view-action-menu"][open]') && document.querySelector('#pane-topbar .imp-wb-topbar')?.dataset.createPlacement === 'after-refresh'`,
      'action menu closed and after-refresh placement applied',
    );
    const afterOrd = await visualOrder();
    assert.deepEqual(afterOrd.slice(0, 2), ['refresh-views', 'new-class']);
    assert.equal(afterOrd[afterOrd.length - 1], 'open-feedback');

    // Persists across reload with CLS <= 0.01; uncustomized tasks stays before-refresh.
    await ev('window.__crudStaleDoc = true;');
    await cdp!.send('Page.reload');
    await waitFor('!window.__crudStaleDoc && Boolean(window.__impWorkbench)', 'views reload committed');
    await waitVisible('#pane-topbar [data-action="new-class"]', 'views reloaded');
    await ev('await window.__impWorkbench.state.ready; await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
    assert.deepEqual((await visualOrder()).slice(0, 2), ['refresh-views', 'new-class']);
    assert.ok((await ev<number>('return window.__crudCls || 0;')) <= 0.01, 'reloaded custom placement CLS <= 0.01');

    // Focused Alt+ArrowLeft steps back before refresh while keeping focus on +.
    await waitFor(`document.querySelector('#pane-topbar [data-action="new-class"]')?.disabled === false`, 'new-class enabled after reload');
    const preFocus = await ev<string>(`
      const b = document.querySelector('#pane-topbar [data-action="new-class"]');
      b.focus();
      return JSON.stringify({ active: document.activeElement?.getAttribute('data-action'), tag: document.activeElement?.tagName, disabled: b.disabled, placement: document.querySelector('#pane-topbar .imp-wb-topbar')?.dataset.createPlacement, dir: document.documentElement.dir });
    `);
    await cdp!.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'ArrowLeft', code: 'ArrowLeft', windowsVirtualKeyCode: 37, modifiers: 1 });
    await cdp!.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'ArrowLeft', code: 'ArrowLeft', windowsVirtualKeyCode: 37, modifiers: 1 });
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
    assert.deepEqual((await visualOrder()).slice(0, 2), ['new-class', 'refresh-views'], `preFocus=${preFocus}`);
    assert.equal(await ev<string | null>(`return document.activeElement?.getAttribute('data-action') ?? null;`), 'new-class');

    // Move to beside-title ('start') via command -> sits far left of refresh.
    await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.actions.move_create', { placement: 'start' });`);
    await waitFor(`document.querySelector('#pane-topbar .imp-wb-topbar')?.dataset.createPlacement === 'start'`, 'start placement applied');
    const startGap = await ev<number>(`
      const c = document.querySelector('#pane-topbar [data-action="new-class"]').getBoundingClientRect();
      const r = document.querySelector('#pane-topbar [data-action="refresh-views"]').getBoundingClientRect();
      return r.left - c.right;
    `);
    assert.ok(startGap > 200, `expected start placement beside title (gap=${startGap})`);

    // Reset via command restores left-of-refresh at 0ms and toast Undo restores 'start'.
    await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.actions.reset');`);
    await waitFor(`!document.querySelector('#pane-topbar .imp-wb-topbar')?.dataset.createPlacement`, 'default placement restored');
    const resetGap = await ev<number>(`
      const c = document.querySelector('#pane-topbar [data-action="new-class"]').getBoundingClientRect();
      const r = document.querySelector('#pane-topbar [data-action="refresh-views"]').getBoundingClientRect();
      return r.left - c.right;
    `);
    assert.ok(resetGap >= -0.5 && resetGap <= 8, `expected default gap after reset, got ${resetGap}`);
    await waitFor(`Boolean([...document.querySelectorAll('imp-toast')].find((t) => !t.dismissed && (t.message || '').includes('Page actions reset to default') && t.querySelector('button[data-kind="undo"]:not([hidden])')))`, 'reset undo toast');
    await ev(`
      const t = [...document.querySelectorAll('imp-toast')].find((x) => !x.dismissed && (x.message || '').includes('Page actions reset to default'));
      t.triggerUndo();
    `);
    await waitFor(`document.querySelector('#pane-topbar .imp-wb-topbar')?.dataset.createPlacement === 'start'`, 'undo restored start placement');
    assert.equal(await ev<string | null>(`return document.querySelector('#pane-topbar .imp-wb-topbar')?.dataset.createPlacement ?? null;`), 'start');

    // Tasks (solo create + shell reload-ui) moves after-refresh and stays uncustomized before move.
    await ev(`window.__impWorkbench.navigateView('tasks');`);
    await waitFor(`Boolean(document.querySelector('#pane-topbar [data-action="new-task"]'))`, 'tasks ready');
    assert.deepEqual((await visualOrder()).slice(0, 2), ['new-task', 'reload-ui']);
    await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.actions.move_create', { placement: 'after-refresh' });`);
    await waitFor(`document.querySelector('#pane-topbar .imp-wb-topbar')?.dataset.createPlacement === 'after-refresh'`, 'tasks after-refresh placement applied');
    assert.deepEqual(await visualOrder(), ['reload-ui', 'new-task', 'open-feedback']);

    // Sign-out wipes scoped boot hint & persisted layout; fresh reload returns to default.
    const hintBefore = await ev<string[]>(`return Object.keys(localStorage).filter((k) => k.includes(':actions:'));`);
    assert.ok(hintBefore.length >= 1, 'scoped boot hint present before sign-out');
    allowNetErr = true;
    await ev(`await window.__impWorkbench.signOut({ navigate: false });`);
    allowNetErr = false;
    const hintAfter = await ev<string[]>(`return Object.keys(localStorage).filter((k) => k.includes(':actions:'));`);
    assert.deepEqual(hintAfter, [], 'sign-out wiped scoped action layout boot hint');

    await navigateFresh(`${baseUrl}/?view=views`);
    await waitVisible('#pane-topbar [data-action="new-class"]', 'views post-signout');
    await ev('await window.__impWorkbench.state.ready; await new Promise((r) => requestAnimationFrame(r));');
    assert.equal(await ev<string | null>(`return document.querySelector('#pane-topbar .imp-wb-topbar')?.dataset.createPlacement ?? null;`), null);
    assert.deepEqual((await visualOrder()).slice(0, 2), ['new-class', 'refresh-views']);
    assert.deepEqual(errors, [], `unexpected runtime errors: ${errors.join('; ')}`);
  });
});
