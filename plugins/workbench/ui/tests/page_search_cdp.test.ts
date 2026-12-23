// Real-server CDP regression test for page-scoped search (`<imp-omnibox mode="search">`)
// across Settings, Agents (virtualized <imp-list>), Tasks (collapsed <details> + filter
// shortcuts), and Chat (virtualized <imp-feed>), plus [data-imp-preserve-overlays],
// dismissal, and mobile/soft-keyboard/desktop geometry (task-200).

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
const SHOT_DIR = process.env['IMP_PS_SHOT_DIR']?.trim() || '';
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

describe('page-scoped search omnibox CDP (task-200)', { skip: SKIP }, () => {
  let baseUrl = '';
  let srvTmp = '';
  let chrTmp = '';
  let srv: ChildProcess | null = null;
  let chr: ChildProcess | null = null;
  let cdp!: Cdp;
  const errors: string[] = [];

  const ev = async <T>(body: string): Promise<T> => {
    const wrapped = !body.includes('\n') && !body.includes(';') && !/^\s*(?:return|const|let|if|for|while|throw)\b/.test(body)
      ? `return (${body});`
      : body;
    const out = await cdp.send('Runtime.evaluate', { expression: `(async()=>{${wrapped}})()`, awaitPromise: true, returnByValue: true });
    const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'eval error');
    return (out['result'] as { value?: T } | undefined)?.value as T;
  };
  const waitFor = async (expr: string, label: string, ms = 6000): Promise<void> => {
    const ok = await ev<boolean>(`
      const end = Date.now() + ${ms};
      while (Date.now() < end) {
        if (${expr}) return true;
        await new Promise((r) => setTimeout(r, 30));
      }
      return false;
    `);
    assert.equal(ok, true, `timed out waiting for: ${label}`);
  };
  const postJson = async (path: string, body: unknown, method = 'POST'): Promise<Record<string, unknown>> => {
    const res = await fetch(`${baseUrl}${path}`, {
      method,
      headers: { Origin: baseUrl, 'Content-Type': 'application/json', Accept: 'application/json' },
      body: JSON.stringify(body),
    });
    const text = await res.text();
    assert.ok(res.ok, `${method} ${path} failed (${res.status}): ${text}`);
    return JSON.parse(text) as Record<string, unknown>;
  };
  const setVp = async (width: number, height: number, dpr: number, mobile: boolean): Promise<void> => {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: dpr, mobile });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile, ...(mobile ? { maxTouchPoints: 5 } : {}) });
    await ev('document.querySelector("#shell")?.measure?.(); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
  };
  const clickAt = async (x: number, y: number): Promise<void> => {
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x, y, button: 'left', clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x, y, button: 'left', clickCount: 1 });
  };
  const clickSel = async (sel: string): Promise<void> => {
    const pt = await ev<{ x: number; y: number } | null>(`
      const el = document.querySelector(${JSON.stringify(sel)});
      if (!el) return null;
      const r = el.getBoundingClientRect();
      return r.width > 0 && r.height > 0 ? { x: r.left + r.width / 2, y: r.top + r.height / 2 } : null;
    `);
    assert.ok(pt, `missing visible element: ${sel}`);
    await clickAt(pt.x, pt.y);
  };
  const pressKey = async (key: string, code: string, vk: number): Promise<void> => {
    await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk });
  };
  const setSearchQuery = async (q: string): Promise<void> => {
    await ev(`
      const box = document.querySelector('#imp-wb-page-search');
      if (box.value) box.value = '';
      box.inputElement.focus();
    `);
    if (q) await cdp.send('Input.insertText', { text: q });
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
  };
  const shot = async (name: string): Promise<void> => {
    if (!SHOT_DIR) return;
    mkdirSync(SHOT_DIR, { recursive: true });
    const res = await cdp.send('Page.captureScreenshot', { format: 'png' });
    writeFileSync(join(SHOT_DIR, name), Buffer.from(String(res['data']), 'base64'));
  };
  const assertOverlayGeometry = async (tag: string, mobile: boolean, maxBottom?: number): Promise<void> => {
    await waitFor(`(() => {
      const p = document.querySelector('#imp-wb-page-search [data-part="popup"]');
      return Boolean(p && p.dataset.state === 'open' && p.getAnimations().length === 0);
    })()`, `${tag}: popup enter transition settled`);
    const g = await ev<{
      vw: number; vh: number; docOv: number; tbBottom: number; safeBottom: number;
      bar: { l: number; r: number; t: number; b: number; h: number };
      pop: { l: number; r: number; t: number; b: number; h: number; ovX: number };
      send: { w: number; h: number };
      minOptH: number; minChipH: number; minChipW: number;
    }>(`
      const box = document.querySelector('#imp-wb-page-search');
      const bar = box.querySelector('[data-part="bar"]').getBoundingClientRect();
      const popEl = box.querySelector('[data-part="popup"]');
      const pop = popEl.getBoundingClientRect();
      const send = box.querySelector('[data-part="send"]').getBoundingClientRect();
      const tb = document.querySelector('#pane-topbar').getBoundingClientRect();
      const safe = document.querySelector('#shell').safeWorkRect.value;
      const opts = [...box.querySelectorAll('[role="option"]')].map((e) => e.getBoundingClientRect().height);
      const chips = [...box.querySelectorAll('.imp-wb-page-search-chip')].map((e) => e.getBoundingClientRect());
      return {
        vw: window.innerWidth, vh: window.innerHeight,
        docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        tbBottom: tb.bottom, safeBottom: safe.bottom,
        bar: { l: bar.left, r: bar.right, t: bar.top, b: bar.bottom, h: bar.height },
        pop: { l: pop.left, r: pop.right, t: pop.top, b: pop.bottom, h: pop.height, ovX: popEl.scrollWidth - popEl.clientWidth },
        send: { w: send.width, h: send.height },
        minOptH: opts.length ? Math.min(...opts) : 44,
        minChipH: chips.length ? Math.min(...chips.map((c) => c.height)) : 44,
        minChipW: chips.length ? Math.min(...chips.map((c) => c.width)) : 44,
      };
    `);
    assert.ok(g.docOv <= 0, `${tag}: doc overflow ${g.docOv}`);
    assert.ok(g.bar.l >= 0 && g.bar.r <= g.vw + 0.5, `${tag}: bar clipped X ${JSON.stringify(g.bar)}`);
    assert.ok(g.bar.t >= g.tbBottom - 0.5, `${tag}: bar overlaps topbar (${g.bar.t} < ${g.tbBottom})`);
    assert.ok(g.pop.l >= 0 && g.pop.r <= g.vw + 0.5 && g.pop.ovX <= 0, `${tag}: popup clipped X ${JSON.stringify(g.pop)}`);
    const limitB = maxBottom ?? Math.min(g.vh, g.safeBottom);
    assert.ok(g.pop.b <= limitB + 1 && g.pop.h > 0, `${tag}: popup clipped Y (${g.pop.b} > ${limitB}, h=${g.pop.h})`);
    if (mobile) {
      assert.ok(g.send.w >= 44 && g.send.h >= 44, `${tag}: send/close <44px ${JSON.stringify(g.send)}`);
      assert.ok(g.minOptH >= 44, `${tag}: option height ${g.minOptH} < 44`);
      assert.ok(g.minChipH >= 44 && g.minChipW >= 44, `${tag}: chip <44px (${g.minChipW}x${g.minChipH})`);
    }
  };

  before(async () => {
    assert.ok(CHROME && IMP_BIN);
    const port = await allocPort();
    baseUrl = `http://127.0.0.1:${port}`;
    srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-ps-s-'));
    for (const sub of ['data', 'home', 'xdg', 'state']) mkdirSync(join(srvTmp, sub), { recursive: true });
    const cfg = join(srvTmp, 'xdg', 'config.toml');
    writeFileSync(cfg, [
      '[ui]',
      'developer_mode = true',
      'user_name = "tester"',
      'theme = "terminal-one-dark"',
      'color_scheme = "dark"',
      '[ui.feedback]',
      'channel = "imp::flywheel"',
      'timeout_secs = 20',
      '',
    ].join('\n'), { mode: 0o600 });
    const env: NodeJS.ProcessEnv = { ...process.env };
    for (const k of Object.keys(env)) if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
    Object.assign(env, {
      HOME: join(srvTmp, 'home'),
      XDG_CONFIG_HOME: join(srvTmp, 'xdg'),
      XDG_STATE_HOME: join(srvTmp, 'state'),
      IMP_REPO_ROOT: REPO_ROOT,
      IMP_UI_ASSETS_ROOT: REPO_ROOT,
      IMP_STORE_NO_DAEMON: '1',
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
      if (!ready) await new Promise((r) => setTimeout(r, 100));
    }
    assert.equal(ready, true, `server did not become ready: ${log}`);

    const cPort = await allocPort();
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-ps-c-'));
    chr = spawn(CHROME, ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', `--remote-debugging-port=${cPort}`, `--user-data-dir=${chrTmp}`, 'about:blank'], { stdio: 'ignore' });
    let wsUrl = '';
    for (let i = 0; i < 120 && !wsUrl; i++) {
      try {
        const list = (await (await fetch(`http://127.0.0.1:${cPort}/json/list`)).json()) as Array<{ type?: string; webSocketDebuggerUrl?: string }>;
        wsUrl = list.find((t) => t.type === 'page')?.webSocketDebuggerUrl ?? '';
      } catch { /* retry */ }
      if (!wsUrl) await new Promise((r) => setTimeout(r, 50));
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
        await Promise.race([new Promise((r) => proc.once('exit', r)), new Promise((r) => setTimeout(r, 1500))]);
        if (proc.exitCode === null) proc.kill('SIGKILL');
      }
    }
    for (const dir of [chrTmp, srvTmp]) if (dir) rmSync(dir, { recursive: true, force: true });
  });

  it('scopes search strictly to each active page, jumps/expands, preserves DOM & overlays, and fits all viewports', async () => {
    await postJson('/api/reply', { body: 'ZephyrChatSentinel message in main', channel: 'main' });
    await postJson('/api/tasks', { title: 'QuartzLiveTask active item', status: 'in_progress' });
    await postJson('/api/tasks', { title: 'AmberDoneTask archived item', status: 'done' });
    const now = Date.now();
    const agentOps = [
      { PutNode: { id: 'agent:alpha-sentinel', tags: ['actor', 'agent', 'role:lead'], body: { name: 'alpha-sentinel', spec: { role: 'lead', model: 'model-alpha' }, meta: { status: 'idle', heartbeat_ms: now } } } },
      ...Array.from({ length: 24 }, (_, i) => {
        const id = `beta-${String(i + 1).padStart(2, '0')}`;
        return { PutNode: { id: `agent:${id}`, tags: ['actor', 'agent', 'role:worker'], body: { name: id, spec: { role: 'worker', model: 'model-beta' }, meta: { status: 'idle', heartbeat_ms: now } } } };
      }),
      { PutNode: { id: 'agent:omega-offscreen', tags: ['actor', 'agent', 'role:reviewer'], body: { name: 'omega-offscreen', spec: { role: 'reviewer', model: 'model-omega' }, meta: { status: 'idle', heartbeat_ms: now } } } },
    ];
    await postJson('/api/commit', { ops: agentOps });

    // 1. Settings @ 1440x900: ARIA, zero global/cross-page leakage, enum match, preserveDom, keyboard jump, [data-imp-preserve-overlays].
    await setVp(1440, 900, 1, false);
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=settings` });
    await waitFor(`Boolean(window.__impWorkbench?.settingsSnapshot.peek() && document.querySelector('#pane-topbar [data-action="search-settings"]') && document.querySelector('[data-setting-path="ui.theme"]'))`, 'settings ready');
    assert.equal(await ev<boolean>(`!document.querySelector('#imp-wb-page-search') && document.querySelector('imp-omnibox') === window.__impWorkbench.omnibox.element`), true);
    assert.deepEqual(
      await ev<string[]>(`[...document.querySelectorAll('#pane-topbar .imp-wb-view-action-btn')].map((b) => b.dataset.viewActionId)`),
      ['search', 'view-toml'],
      'settings topbar exposes [search, view-toml]',
    );

    await clickSel('#pane-topbar [data-action="search-settings"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open][mode="search"] [role="option"]'))`, 'settings search open');
    const aria = await ev<Record<string, unknown>>(`
      const box = document.querySelector('#imp-wb-page-search');
      const frame = box.querySelector('[data-part="frame"]');
      const inp = box.inputElement;
      const list = box.querySelector('[data-part="list"]');
      const ids = [...box.querySelectorAll('[role="option"]')].map((e) => e.dataset.itemId);
      const act = inp.getAttribute('aria-activedescendant');
      return {
        dockFirst: document.querySelector('imp-omnibox') === window.__impWorkbench.omnibox.element,
        focused: document.activeElement === inp,
        frameRole: frame.getAttribute('role'),
        inpRole: inp.getAttribute('role'),
        expanded: inp.getAttribute('aria-expanded'),
        controlsMatch: inp.getAttribute('aria-controls') === list.id,
        listRole: list.getAttribute('role'),
        activeValid: Boolean(act && document.getElementById(act)?.getAttribute('aria-selected') === 'true'),
        filtersHidden: box.querySelector('[data-part="filters"]').hidden,
        hasPageFilters: Boolean(box.querySelector('[data-part="page-filters"]')),
        allSettings: ids.length > 0 && ids.every((id) => id.startsWith('setting:') || id.startsWith('settings-')),
      };
    `);
    assert.deepEqual(aria, {
      dockFirst: true, focused: true, frameRole: 'dialog', inpRole: 'combobox', expanded: 'true',
      controlsMatch: true, listRole: 'listbox', activeValid: true, filtersHidden: true, hasPageFilters: false, allSettings: true,
    });
    await assertOverlayGeometry('settings-1440', false);
    await shot('settings_open_1440x900.png');

    for (const leak of ['ZephyrChatSentinel', 'QuartzLiveTask', 'alpha-sentinel', '/theme']) {
      await setSearchQuery(leak);
      const res = await ev<{ count: number; empty: string; emptyVis: boolean }>(`
        const box = document.querySelector('#imp-wb-page-search');
        const em = box.querySelector('[data-part="empty"]');
        return { count: box.querySelectorAll('[role="option"]').length, empty: em.textContent || '', emptyVis: !em.hidden };
      `);
      assert.deepEqual(res, { count: 0, empty: 'No matches on this page', emptyVis: true }, `no leakage for ${leak}`);
    }

    // Plain typing matches enum value without leading '?'.
    await setSearchQuery('warm-paper');
    assert.equal(await ev<boolean>(`Boolean(document.querySelector('#imp-wb-page-search [data-item-id="setting:ui.theme"]'))`), true, 'matches enum value warm-paper');

    // Clear (×) button clears non-empty query, dismisses without ghost click, and restores trigger focus.
    await ev(`
      const box = document.querySelector('#imp-wb-page-search');
      const rec = { inputs: [], valueOnClose: null, ghostClicks: 0 };
      window.__psClearRec = rec;
      box.addEventListener('imp-input', (e) => rec.inputs.push(e.detail?.value));
      box.addEventListener('imp-close', () => { rec.valueOnClose = box.value; });
      const onGhost = () => { rec.ghostClicks++; };
      window.__psClearDrop = () => document.querySelector('#pane-settings')?.removeEventListener('click', onGhost, true);
      document.querySelector('#pane-settings')?.addEventListener('click', onGhost, true);
    `);
    await clickSel('#imp-wb-page-search [data-part="send"]');
    await waitFor(`!document.querySelector('#imp-wb-page-search')`, 'clear button dismisses overlay');
    await ev('await new Promise((r) => setTimeout(r, 80));');
    const clearRec = await ev<{ inputs: unknown[]; valueOnClose: unknown; ghostClicks: number; focusedTrigger: boolean; stillClosed: boolean }>(`
      window.__psClearDrop?.();
      const rec = window.__psClearRec;
      delete window.__psClearRec; delete window.__psClearDrop;
      return {
        ...rec,
        focusedTrigger: document.activeElement === document.querySelector('#pane-topbar [data-action="search-settings"]'),
        stillClosed: !document.querySelector('#imp-wb-page-search'),
      };
    `);
    assert.deepEqual(clearRec, { inputs: [''], valueOnClose: '', ghostClicks: 0, focusedTrigger: true, stillClosed: true });

    // Reopening starts empty; ArrowDown/ArrowUp move selection.
    await clickSel('#pane-topbar [data-action="search-settings"]');
    await waitFor(`document.querySelector('#imp-wb-page-search')?.value === '' && document.querySelectorAll('#imp-wb-page-search [role="option"]').length > 1`, 'reopened search starts empty');
    const firstId = await ev<string>(`document.querySelector('#imp-wb-page-search [role="option"][aria-selected="true"]').dataset.itemId`);
    await pressKey('ArrowDown', 'ArrowDown', 40);
    const secondId = await ev<string>(`document.querySelector('#imp-wb-page-search [role="option"][aria-selected="true"]').dataset.itemId`);
    assert.notEqual(secondId, firstId, 'ArrowDown advances active option');
    await pressKey('ArrowUp', 'ArrowUp', 38);
    assert.equal(await ev<string>(`document.querySelector('#imp-wb-page-search [role="option"][aria-selected="true"]').dataset.itemId`), firstId, 'ArrowUp returns');

    // Reactive preserveDom update on live settingsSnapshot change.
    const preserved = await ev<{ ok: boolean; path: string }>(`
      const box = document.querySelector('#imp-wb-page-search');
      const row = box.querySelector('[data-item-id="setting:ui.theme"]');
      const child = row?.firstElementChild;
      const snap = window.__impWorkbench.settingsSnapshot.peek();
      const targetPath = snap.sections.flatMap((s) => s.fields).find((f) => f.path === 'ui.bind' || f.path === 'ui.feedback.channel')?.path ?? '';
      if (!targetPath) throw new Error('missing string setting field for reactive test');
      const next = {
        ...snap,
        sections: snap.sections.map((s) => ({
          ...s,
          fields: s.fields.map((f) => f.path === targetPath ? { ...f, effectiveValue: 'reactive-nova', modified: true } : f),
        })),
      };
      window.__impWorkbench.settingsSnapshot.value = next;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const rowAfter = box.querySelector('[data-item-id="setting:ui.theme"]');
      return { ok: Boolean(row && rowAfter === row && rowAfter.firstElementChild === child), path: targetPath };
    `);
    assert.equal(preserved.ok, true, 'unchanged option row & children preserved across live snapshot update');
    await setSearchQuery('reactive-nova');
    assert.equal(await ev<boolean>(`Boolean(document.querySelector('#imp-wb-page-search [data-item-id="setting:${preserved.path}"]'))`), true, 'live updated value indexed');

    // [data-imp-preserve-overlays]: Feedback trigger stays uncovered & keeps page search open through Feedback dialog Escape.
    const fbHit = await ev<boolean>(`
      const fb = document.querySelector('#imp-wb-feedback-btn');
      const r = fb.getBoundingClientRect();
      const hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
      return Boolean(hit && fb.contains(hit));
    `);
    assert.equal(fbHit, true, 'feedback button uncovered while page search is open');
    await clickSel('#imp-wb-feedback-btn');
    await waitFor(`Boolean(document.querySelector('#workbench-feedback-dialog')?.open)`, 'feedback dialog opened');
    assert.equal(await ev<boolean>(`Boolean(document.querySelector('#imp-wb-page-search[open]'))`), true, 'page search preserved on Feedback tap');
    await pressKey('Escape', 'Escape', 27);
    await waitFor(`!document.querySelector('#workbench-feedback-dialog')?.open`, 'feedback dialog closed');
    assert.equal(await ev<boolean>(`Boolean(document.querySelector('#imp-wb-page-search[open]'))`), true, 'page search stays open after closing Feedback');
    await pressKey('Escape', 'Escape', 27);
    await waitFor(`!document.querySelector('#imp-wb-page-search') && document.activeElement === document.querySelector('#pane-topbar [data-action="search-settings"]')`, 'Escape closes page search & restores trigger focus');

    // Reopen starts empty; select a deep setting wrapped in a closed <details> via Enter -> expands, clears sticky header, focuses, highlights.
    const deepPath = await ev<string>(`
      const rows = [...document.querySelectorAll('.imp-wb-settings [data-setting-path]')];
      const target = rows[Math.max(0, rows.length - 4)];
      const det = document.createElement('details');
      det.id = 'ps-test-details';
      const sum = document.createElement('summary');
      sum.textContent = 'Collapsed group';
      target.parentElement.insertBefore(det, target);
      det.append(sum, target);
      return target.dataset.settingPath;
    `);
    await clickSel('#pane-topbar [data-action="search-settings"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open]'))`, 'settings search reopened');
    assert.equal(await ev<string>(`document.querySelector('#imp-wb-page-search').value`), '', 'query reset on reopen');
    await setSearchQuery(deepPath);
    await pressKey('Enter', 'Enter', 13);
    await waitFor(`!document.querySelector('#imp-wb-page-search') && document.querySelector('#ps-test-details')?.open === true`, 'collapsed setting expanded on Enter');
    const rowClearExpr = `(() => {
      const row = document.querySelector('[data-setting-path="${deepPath}"]');
      const head = document.querySelector('.imp-wb-settings-head').getBoundingClientRect();
      const bot = document.querySelector('#pane-bottombar').getBoundingClientRect();
      const r = row.getBoundingClientRect();
      return r.top >= head.bottom - 1 && r.bottom <= bot.top + 1;
    })()`;
    await waitFor(rowClearExpr, 'setting scrolled clear of sticky head and bottombar');
    // Confirm the row stays clear after smooth-scroll + content-visibility:auto settle (no overshoot/drift).
    await ev('await new Promise((r) => setTimeout(r, 250));');
    await waitFor(rowClearExpr, 'setting remains clear of sticky head and bottombar after settle');
    assert.equal(await ev<boolean>(`
      const row = document.querySelector('[data-setting-path="${deepPath}"]');
      return row.hasAttribute('data-imp-search-highlight') && row.contains(document.activeElement);
    `), true, 'jumped setting highlighted and focused');
    await shot('settings_jumped_1440x900.png');

    // Re-tap trigger closes without reopening; scrim click closes without ghost click; route change closes.
    await clickSel('#pane-topbar [data-action="search-settings"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open]'))`, 'open for re-tap');
    await clickSel('#pane-topbar [data-action="search-settings"]');
    await ev('await new Promise((r) => setTimeout(r, 80));');
    assert.equal(await ev<boolean>(`!document.querySelector('#imp-wb-page-search')`), true, 're-tap closes without reopening');

    await clickSel('#pane-topbar [data-action="search-settings"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open]'))`, 'open for scrim');
    await clickAt(40, 500);
    await waitFor(`!document.querySelector('#imp-wb-page-search')`, 'scrim click closes');

    await clickSel('#pane-topbar [data-action="search-settings"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open]'))`, 'open for route change');
    await setSearchQuery('density');
    await ev(`window.__impWorkbench.navigateView('agents')`);
    await waitFor(`!document.querySelector('#imp-wb-page-search') && Boolean(document.querySelector('#pane-topbar [data-action="toggle-agent-filter"]'))`, 'route change closes overlay');

    // 2. Agents @ 443x862: virtualized off-screen item + pointer selection + zero cross-page leakage + mobile/soft-KB geometry.
    await setVp(443, 862, 2, true);
    await waitFor(`document.querySelectorAll('.swarm-agents-list imp-row').length > 0 && (document.querySelector('.swarm-agents-list')?.items?.length ?? 0) >= 26`, 'agents roster hydrated');
    await clickSel('#pane-topbar [data-action="toggle-agent-filter"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open][mode="search"] [role="option"]'))`, 'agents search open');
    assert.equal(await ev<boolean>(`Boolean(document.querySelector('.swarm-agents-tools')?.hidden)`), true, 'inline agents filter stays hidden');
    await assertOverlayGeometry('agents-443', true);
    assert.equal(
      await ev<string>(`document.querySelector('#imp-wb-page-search [role="option"] .imp-omnibox-option-desc')?.textContent ?? ''`),
      'model-alpha · Idle',
      'agent row description does not duplicate state label',
    );
    await shot('agents_open_443x862.png');

    await setSearchQuery('warm-paper');
    assert.equal(await ev<number>(`document.querySelectorAll('#imp-wb-page-search [role="option"]').length`), 0, 'no settings leak on agents');
    await pressKey('Escape', 'Escape', 27);
    await waitFor(`!document.querySelector('#imp-wb-page-search') && document.activeElement === document.querySelector('#pane-topbar [data-action="toggle-agent-filter"]')`, 'agents Escape closes & restores trigger focus');
    await clickSel('#pane-topbar [data-action="toggle-agent-filter"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open][mode="search"] [role="option"]'))`, 'agents search reopened');
    await setSearchQuery('omega-offscreen');
    await waitFor(`document.querySelectorAll('#imp-wb-page-search [role="option"]').length === 1`, 'off-screen agent indexed');
    await clickSel('#imp-wb-page-search [role="option"]');
    await waitFor(`!document.querySelector('#imp-wb-page-search') && Boolean(document.querySelector('.swarm-agents-list imp-row[data-agent-id="omega-offscreen"][data-imp-search-highlight]'))`, 'off-screen agent jumped & highlighted');
    await waitFor(`(() => {
      const row = document.querySelector('.swarm-agents-list imp-row[data-agent-id="omega-offscreen"]');
      if (!row) return false;
      const tb = document.querySelector('#pane-topbar').getBoundingClientRect();
      const bot = document.querySelector('#pane-bottombar').getBoundingClientRect();
      const r = row.getBoundingClientRect();
      return r.top >= tb.bottom - 1 && r.bottom <= bot.top + 1;
    })()`, 'off-screen agent scrolled into view');
    const agentJump = await ev<Record<string, unknown>>(`
      const row = document.querySelector('.swarm-agents-list imp-row[data-agent-id="omega-offscreen"]');
      const ae = document.activeElement;
      return {
        hasRow: Boolean(row),
        focused: Boolean(row && row.contains(ae)),
        aeTag: ae?.tagName,
        aeId: ae?.id,
        aeCls: ae?.className,
        rowTabIndex: row?.getAttribute('tabindex'),
      };
    `);
    assert.equal(agentJump['focused'], true, `off-screen agent focused: ${JSON.stringify(agentJump)}`);

    // Settings mobile 443x862, soft-keyboard (--imp-inset-kb: 320px & 443x520), and 375x812 geometry.
    await ev(`window.__impWorkbench.navigateView('settings')`);
    await waitFor(`Boolean(document.querySelector('#pane-topbar [data-action="search-settings"]'))`, 'settings mobile ready');
    await clickSel('#pane-topbar [data-action="search-settings"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open] [role="option"]'))`, 'settings mobile open');
    await assertOverlayGeometry('settings-443', true);
    await shot('settings_open_443x862.png');
    await ev(`document.documentElement.style.setProperty('--imp-inset-kb', '320px'); document.querySelector('#shell').measure(); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
    await assertOverlayGeometry('settings-443-kb', true, 862 - 320);
    await ev(`document.documentElement.style.removeProperty('--imp-inset-kb');`);
    await setVp(443, 520, 2, true);
    await assertOverlayGeometry('settings-443x520', true);
    await setVp(375, 812, 2, true);
    await assertOverlayGeometry('settings-375', true);
    await pressKey('Escape', 'Escape', 27);
    await waitFor(`!document.querySelector('#imp-wb-page-search')`, 'settings mobile closed');

    // 3. Tasks @ 443x862: preserves icon='filter' pre-task-199; with icon='search', surfaces shortcuts & expands collapsed Achieved <details>.
    const ensureTasksSearchIcon = async (checkUntouched = false): Promise<void> => {
      await ev(`
        const btn = document.querySelector('#pane-topbar [data-action="toggle-task-filter"]');
        const ic = btn.querySelector('imp-icon')?.name;
        if (ic === 'filter') {
          if (${checkUntouched} && btn.getAttribute('aria-haspopup') === 'dialog') throw new Error('icon=filter must stay untouched');
          const fb = document.querySelector('#pane-tasks imp-filter-box');
          document.querySelector('#pane-tasks').dispatchEvent(new CustomEvent('imp-workbench-view-actions', {
            bubbles: true,
            detail: {
              view: 'tasks',
              actions: [
                { id: 'filter', icon: 'search', action: 'toggle-task-filter', ariaLabel: 'Filter tasks', controls: fb?.id, pressed: false, expanded: false, onActivate: () => {} },
                { id: 'new-task', icon: 'plus', action: 'new-task', ariaLabel: 'New task', hasPopup: 'dialog', onActivate: () => {} },
              ],
            },
          }));
        }
      `);
      await waitFor(`document.querySelector('#pane-topbar [data-action="toggle-task-filter"] imp-icon')?.name === 'search'`, 'tasks search icon ready');
    };
    await setVp(443, 862, 2, true);
    await ev(`window.__impWorkbench.navigateView('tasks', { tab: 'global' })`);
    await waitFor(`Boolean(document.querySelector('#pane-topbar [data-action="toggle-task-filter"]') && document.querySelector('#pane-tasks article[data-task-id]'))`, 'tasks ready');
    await ensureTasksSearchIcon(true);
    await clickSel('#pane-topbar [data-action="toggle-task-filter"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open] [data-part="page-filters"] .imp-wb-page-search-chip'))`, 'tasks search + shortcuts open');
    assert.equal(await ev<boolean>(`document.querySelector('#imp-wb-page-search [data-part="filters"]').hidden`), true, 'global trigger pills hidden on tasks');
    await assertOverlayGeometry('tasks-443', true);
    await shot('tasks_open_443x862.png');
    await setSearchQuery('ZephyrChatSentinel');
    assert.equal(await ev<number>(`document.querySelectorAll('#imp-wb-page-search [role="option"]').length`), 0, 'no chat leak on tasks');
    await setSearchQuery('QuartzLiveTask');
    await waitFor(`document.querySelectorAll('#imp-wb-page-search [role="option"]').length === 1`, 'live task indexed');

    // Tapping a page-local filter shortcut toggles it and dismisses the overlay.
    await clickSel('#imp-wb-page-search [data-shortcut-id="status:in_progress"]');
    await waitFor(`!document.querySelector('#imp-wb-page-search') && location.search.includes('status=in_progress')`, 'shortcut toggles filter & closes');

    // Reopen with active filter + query: Clear chip clears URL/persisted filter, indicator dot & overlay in one tap.
    await waitFor(`document.querySelector('#pane-topbar [data-action="toggle-task-filter"] [data-part="action-indicator"]')?.hidden === false`, 'tasks filter indicator lit');
    await ensureTasksSearchIcon();
    await clickSel('#pane-topbar [data-action="toggle-task-filter"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open] [data-action="clear-page-filters"]'))`, 'tasks Clear chip visible');
    await setSearchQuery('QuartzLiveTask');
    await ev(`
      const clr = document.querySelector('#imp-wb-page-search [data-action="clear-page-filters"]');
      clr.scrollIntoView({ inline: 'nearest', block: 'nearest' });
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    `);
    await shot('tasks_clear_open_443x862.png');
    await ev(`
      const box = document.querySelector('#imp-wb-page-search');
      const rec = { valueOnClose: null, ghostClicks: 0 };
      window.__psChipRec = rec;
      box.addEventListener('imp-close', () => { rec.valueOnClose = box.value; });
      const onGhost = () => { rec.ghostClicks++; };
      window.__psChipDrop = () => document.querySelector('#pane-tasks')?.removeEventListener('click', onGhost, true);
      document.querySelector('#pane-tasks')?.addEventListener('click', onGhost, true);
    `);
    await clickSel('#imp-wb-page-search [data-action="clear-page-filters"]');
    await waitFor(`!document.querySelector('#imp-wb-page-search') && !location.search.includes('status=in_progress') && document.querySelector('#pane-topbar [data-action="toggle-task-filter"] [data-part="action-indicator"]')?.hidden === true`, 'Clear chip resets filter, indicator & dismisses');
    await ev('await new Promise((r) => setTimeout(r, 80));');
    const chipRec = await ev<{ valueOnClose: unknown; ghostClicks: number; filterBoxHidden: boolean; editableFocused: boolean }>(`
      window.__psChipDrop?.();
      const rec = window.__psChipRec;
      delete window.__psChipRec; delete window.__psChipDrop;
      const ae = document.activeElement;
      const editable = Boolean(ae && (ae.tagName === 'INPUT' || ae.tagName === 'TEXTAREA' || ae.isContentEditable || ae.closest?.('imp-omnibox, imp-composer')));
      return { ...rec, filterBoxHidden: document.querySelector('#pane-tasks imp-filter-box')?.hidden === true, editableFocused: editable };
    `);
    assert.deepEqual(chipRec, { valueOnClose: '', ghostClicks: 0, filterBoxHidden: true, editableFocused: false });
    await shot('tasks_cleared_443x862.png');

    // View round-trip confirms persisted Tasks filter stayed cleared.
    await ev(`window.__impWorkbench.navigateView('agents')`);
    await waitFor(`location.search.includes('view=agents')`, 'switched to agents');
    await ev(`window.__impWorkbench.navigateView('tasks')`);
    await waitFor(`location.search.includes('view=tasks')`, 'returned to tasks');
    assert.equal(await ev<boolean>(`!location.search.includes('status=in_progress')`), true, 'persisted status filter cleared');

    // Terminal tasks load under status=done inside details.imp-tasks-achieved; collapse it and jump via Enter.
    await ev(`window.__impWorkbench.navigateView('tasks', { tab: 'global', status: 'done' })`);
    await waitFor(`Boolean(document.querySelector('#pane-tasks details.imp-tasks-achieved article[data-task-id]'))`, 'achieved tasks loaded');
    await ev(`document.querySelector('#pane-tasks details.imp-tasks-achieved').open = false;`);
    await ensureTasksSearchIcon();
    await clickSel('#pane-topbar [data-action="toggle-task-filter"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open] [role="option"]'))`, 'done tasks search open');
    await setSearchQuery('AmberDoneTask');
    await waitFor(`document.querySelectorAll('#imp-wb-page-search [role="option"]').length === 1`, 'collapsed done task indexed');
    await pressKey('Enter', 'Enter', 13);
    await waitFor(`!document.querySelector('#imp-wb-page-search') && document.querySelector('#pane-tasks details.imp-tasks-achieved')?.open === true && Boolean(document.querySelector('#pane-tasks article[data-imp-search-highlight]'))`, 'achieved details expanded & task highlighted');

    // 4. Chat @ 1440x900: indexes <imp-feed> strictly & leaves dock omnibox '?'/'/' untouched.
    await setVp(1440, 900, 1, false);
    await ev(`window.__impWorkbench.navigateView('chat')`);
    await waitFor(`Boolean(document.querySelector('#pane-topbar [data-action="toggle-chat-filter"]') && (document.querySelector('#pane-feed imp-feed')?.items?.length ?? 0) > 0)`, 'chat ready');
    await ev(`
      const btn = document.querySelector('#pane-topbar [data-action="toggle-chat-filter"]');
      if (btn.querySelector('imp-icon')?.name === 'filter') {
        const fb = document.querySelector('#pane-feed imp-filter-box');
        document.querySelector('#pane-feed').dispatchEvent(new CustomEvent('imp-workbench-view-actions', {
          bubbles: true,
          detail: { view: 'chat', actions: [{ id: 'filter', icon: 'search', action: 'toggle-chat-filter', ariaLabel: 'Filter messages', controls: fb?.id, pressed: false, expanded: false, onActivate: () => {} }] },
        }));
      }
    `);
    await clickSel('#pane-topbar [data-action="toggle-chat-filter"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open] [role="option"]'))`, 'chat search open');
    for (const leak of ['warm-paper', 'omega-offscreen', '/theme']) {
      await setSearchQuery(leak);
      assert.equal(await ev<number>(`document.querySelectorAll('#imp-wb-page-search [role="option"]').length`), 0, `no ${leak} leak on chat`);
    }
    // Tab moves focus inside the overlay (with :focus-visible outline) instead of activating an option.
    await setSearchQuery('ZephyrChatSentinel');
    await waitFor(`document.querySelectorAll('#imp-wb-page-search [role="option"]').length === 1`, 'chat message indexed');
    await pressKey('Tab', 'Tab', 9);
    const tabFocus = await ev<{ onSend: boolean; outlinePx: number; stillOpen: boolean }>(`
      const send = document.querySelector('#imp-wb-page-search [data-part="send"]');
      return {
        onSend: document.activeElement === send,
        outlinePx: send ? Number.parseFloat(getComputedStyle(send).outlineWidth) || 0 : 0,
        stillOpen: Boolean(document.querySelector('#imp-wb-page-search[open]')),
      };
    `);
    assert.ok(tabFocus.onSend && tabFocus.stillOpen && tabFocus.outlinePx >= 2, `Tab focus-visible on clear btn: ${JSON.stringify(tabFocus)}`);
    await ev(`document.querySelector('#imp-wb-page-search').inputElement.focus();`);
    await pressKey('Enter', 'Enter', 13);
    await waitFor(`!document.querySelector('#imp-wb-page-search') && Boolean(document.querySelector('#pane-feed [data-imp-search-highlight]'))`, 'chat message highlighted');

    // Dock omnibox retains quiet default & global '/' commands.
    const dockOk = await ev<boolean>(`
      const dock = window.__impWorkbench.omnibox.element;
      const phOk = dock.placeholder === 'Message · ? · / · @';
      dock.openBrowse('/');
      const hasGlobal = dock.popupOpen && !dock.querySelector('[data-part="filters"]').hidden && dock.querySelectorAll('[role="option"]').length > 0;
      dock.value = '';
      return phOk && hasGlobal && !dock.popupOpen;
    `);
    assert.equal(dockOk, true, 'dock omnibox behavior untouched');

    // 5. task-220: dismissed/persisted/deep-linked filters never surface legacy docked <imp-filter-box>
    //    across Chat, Tasks, Agents, and Settings; re-tapping search opens canonical <imp-omnibox mode="search">.
    const assertNoDockedFilterBox = async (tag: string, expectOverlay = false): Promise<void> => {
      const st = await ev<{
        boxes: Array<{ id: string; open: boolean; hidden: boolean; h: number }>;
        bars: Array<{ cls: string; hidden: boolean; h: number }>;
        overlay: boolean;
        docOv: number;
      }>(`
        const boxes = [...document.querySelectorAll('imp-filter-box')].map((b) => ({
          id: b.id, open: Boolean(b.open), hidden: Boolean(b.hidden), h: b.getBoundingClientRect().height,
        }));
        const bars = [...document.querySelectorAll('.swarm-feed-bar, .imp-tasks-filter-bar, .swarm-agents-bar')].map((b) => ({
          cls: b.className, hidden: Boolean(b.hidden), h: b.getBoundingClientRect().height,
        }));
        return {
          boxes,
          bars,
          overlay: Boolean(document.querySelector('#imp-wb-page-search[open][mode="search"]')),
          docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        };
      `);
      for (const b of st.boxes) assert.ok(!b.open && b.hidden && b.h === 0, `${tag}: docked imp-filter-box visible: ${JSON.stringify(b)}`);
      for (const b of st.bars) assert.ok(b.hidden && b.h === 0, `${tag}: legacy filter bar visible: ${JSON.stringify(b)}`);
      assert.equal(st.overlay, expectOverlay, `${tag}: page-search overlay open=${st.overlay} expected=${expectOverlay}`);
      assert.ok(st.docOv <= 0, `${tag}: doc overflow ${st.docOv}`);
    };
    const triggerState = (action: string) => ev<{ indicator: boolean; expanded: string | null; active: string | null; controls: string | null }>(`
      const btn = document.querySelector('#pane-topbar [data-action="${action}"]');
      const pip = btn?.querySelector('[data-part="action-indicator"]');
      return {
        indicator: Boolean(pip && !pip.hidden),
        expanded: btn?.getAttribute('aria-expanded') ?? null,
        active: btn?.dataset.active ?? null,
        controls: btn?.getAttribute('aria-controls') ?? null,
      };
    `);
    const clickChip = async (sel: string): Promise<void> => {
      await ev(`document.querySelector(${JSON.stringify(sel)})?.scrollIntoView({ inline: 'nearest', block: 'nearest' }); await new Promise((r) => requestAnimationFrame(r));`);
      await clickSel(sel);
    };

    // 5a. Chat @ 443x862: seed unread message -> open search -> tap Unread -> dismiss -> tab/channel/thread round-trip.
    await setVp(443, 862, 2, true);
    const rootMsgId = await ev<string>(`document.querySelector('#pane-feed article[data-message-id]')?.dataset.messageId ?? ''`);
    assert.ok(rootMsgId, 'seeded root chat message id');
    await postJson('/api/commit', {
      ops: [{
        PutNode: {
          id: 'msg-unread-220',
          tags: ['message', 'channel:main'],
          body: { author: 'agent:alpha-sentinel', text: 'CobaltUnreadReply', reply_to: rootMsgId, thread_id: rootMsgId, channel: 'main', created_at: Date.now() + 5000 },
        },
      }],
    });
    await clickSel('#pane-topbar [data-action="toggle-chat-filter"]');
    await waitFor(`document.querySelector('#imp-wb-page-search [data-shortcut-id="unread"] .imp-wb-page-search-chip-count')?.textContent === '1'`, 'chat unread live count in omnibox');
    await assertNoDockedFilterBox('chat-open-before-unread', true);
    await clickChip('#imp-wb-page-search [data-shortcut-id="unread"]');
    await waitFor(`!document.querySelector('#imp-wb-page-search') && new URLSearchParams(location.search).get('filter') === 'unread'`, 'unread shortcut applied & overlay dismissed');
    await assertNoDockedFilterBox('chat-after-unread-dismiss');
    assert.deepEqual(await triggerState('toggle-chat-filter'), { indicator: true, expanded: 'false', active: 'false', controls: null });

    // Switch to Tasks tab and back to Chat (exact owner repro), plus channel switch & viewport checks.
    const navBtn = (slotId: string) => `[data-widget="workbench.nav"] button[data-slot-id="${slotId}"]`;
    await clickSel(navBtn('tasks'));
    await waitFor(`Boolean(document.querySelector('#pane-topbar [data-action="toggle-task-filter"]'))`, 'switched to tasks');
    await clickSel(navBtn('chat'));
    await waitFor(`Boolean(document.querySelector('#pane-topbar [data-action="toggle-chat-filter"]')) && new URLSearchParams(location.search).get('filter') === 'unread'`, 'returned to chat with persisted filter=unread');
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
    await assertNoDockedFilterBox('chat-tab-return-443');
    assert.deepEqual(await triggerState('toggle-chat-filter'), { indicator: true, expanded: 'false', active: 'false', controls: null });
    assert.equal(await ev<number>(`document.querySelector('#pane-feed imp-feed')?.items?.length ?? 0`), 1, 'unread filter stays applied after tab return');
    await shot('chat_unread_return_443x862.png');

    await ev(`window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'chat', channel: 'imp::flywheel' })`);
    await waitFor(`new URLSearchParams(location.search).get('channel') === 'imp::flywheel'`, 'switched to flywheel channel');
    await assertNoDockedFilterBox('chat-other-channel');
    await ev(`window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'chat', channel: '' })`);
    await waitFor(`!new URLSearchParams(location.search).get('channel') && new URLSearchParams(location.search).get('filter') === 'unread'`, 'returned to main channel with filter=unread');
    await assertNoDockedFilterBox('chat-channel-return');

    await setVp(375, 812, 2, true);
    await assertNoDockedFilterBox('chat-unread-375');
    await setVp(1440, 900, 1, false);
    await assertNoDockedFilterBox('chat-unread-1440');
    await shot('chat_unread_return_1440x900.png');
    await setVp(443, 862, 2, true);

    // Re-tap search icon -> canonical omnibox shows active Unread + Clear; Escape keeps filter & restores focus.
    await clickSel('#pane-topbar [data-action="toggle-chat-filter"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open][mode="search"] [data-shortcut-id="unread"][aria-pressed="true"][data-active]') && document.querySelector('#imp-wb-page-search [data-action="clear-page-filters"]'))`, 'reopened chat omnibox shows active Unread + Clear');
    await assertNoDockedFilterBox('chat-reopen-443', true);
    await assertOverlayGeometry('chat-unread-reopen-443', true);
    assert.deepEqual(await triggerState('toggle-chat-filter'), { indicator: true, expanded: 'true', active: 'true', controls: 'imp-wb-page-search' });
    await shot('chat_unread_reopen_443x862.png');
    await pressKey('Escape', 'Escape', 27);
    await waitFor(`!document.querySelector('#imp-wb-page-search') && document.activeElement === document.querySelector('#pane-topbar [data-action="toggle-chat-filter"]')`, 'Escape closes chat search & restores focus');
    assert.equal(await ev<string | null>(`new URLSearchParams(location.search).get('filter')`), 'unread', 'Escape on overlay preserves active filter');

    // Re-tap & Clear -> clears filter and dismisses overlay without latching legacy docked <imp-filter-box> open.
    await clickSel('#pane-topbar [data-action="toggle-chat-filter"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search [data-action="clear-page-filters"]'))`, 'chat Clear ready');
    await clickChip('#imp-wb-page-search [data-action="clear-page-filters"]');
    await waitFor(`!new URLSearchParams(location.search).get('filter') && !document.querySelector('#imp-wb-page-search')`, 'chat filter cleared & overlay dismissed via omnibox');
    await assertNoDockedFilterBox('chat-after-clear-closed');
    assert.deepEqual(await triggerState('toggle-chat-filter'), { indicator: false, expanded: 'false', active: 'false', controls: null });

    // 5b. Tasks round-trip + ?tab=attention @ 443x862.
    await ev(`window.__impWorkbench.navigateView('tasks', { tab: 'global', status: 'all' })`);
    await waitFor(`Boolean(document.querySelector('#pane-topbar [data-action="toggle-task-filter"]')) && !new URLSearchParams(location.search).get('status')`, 'tasks reset');
    await clickSel('#pane-topbar [data-action="toggle-task-filter"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search [data-shortcut-id="status:in_progress"]'))`, 'tasks omnibox open');
    await clickChip('#imp-wb-page-search [data-shortcut-id="status:in_progress"]');
    await waitFor(`!document.querySelector('#imp-wb-page-search') && new URLSearchParams(location.search).get('status') === 'in_progress'`, 'tasks in_progress applied');
    await assertNoDockedFilterBox('tasks-after-shortcut');
    await clickSel(navBtn('swarm.agents_pet'));
    await waitFor(`Boolean(document.querySelector('#pane-topbar [data-action="toggle-agent-filter"]'))`, 'switched to agents');
    await clickSel(navBtn('tasks'));
    await waitFor(`Boolean(document.querySelector('#pane-topbar [data-action="toggle-task-filter"]')) && new URLSearchParams(location.search).get('status') === 'in_progress'`, 'returned to tasks with persisted status');
    await assertNoDockedFilterBox('tasks-tab-return');
    assert.deepEqual(await triggerState('toggle-task-filter'), { indicator: true, expanded: 'false', active: 'false', controls: null });
    await clickSel('#pane-topbar [data-action="toggle-task-filter"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search [data-shortcut-id="status:in_progress"][aria-pressed="true"][data-active]') && document.querySelector('#imp-wb-page-search [data-action="clear-page-filters"]'))`, 'tasks reopen shows active shortcut + Clear');
    await clickChip('#imp-wb-page-search [data-action="clear-page-filters"]');
    await waitFor(`!new URLSearchParams(location.search).get('status') && !document.querySelector('#imp-wb-page-search')`, 'tasks filter cleared & overlay dismissed');
    await assertNoDockedFilterBox('tasks-after-clear-closed');
    assert.equal((await triggerState('toggle-task-filter')).indicator, false);
    await ev(`window.__impWorkbench.navigateView('tasks', { tab: 'attention' })`);
    await waitFor(`new URLSearchParams(location.search).get('tab') === 'attention'`, 'tasks attention tab');
    await assertNoDockedFilterBox('tasks-attention');
    assert.equal((await triggerState('toggle-task-filter')).indicator, true);

    // 5c. Agents + Settings round-trip @ 443x862 (active query chip + ?status=attention + Clear, zero docked box).
    await ev(`window.__impWorkbench.navigateView('agents', { q: 'alpha-sentinel' })`);
    await waitFor(`Boolean(document.querySelector('#pane-topbar [data-action="toggle-agent-filter"]')) && (document.querySelector('.swarm-agents-list')?.items?.length ?? 0) === 1`, 'agents filtered to 1');
    await assertNoDockedFilterBox('agents-filtered');
    assert.deepEqual(await triggerState('toggle-agent-filter'), { indicator: true, expanded: 'false', active: 'false', controls: null });
    await ev(`window.__impWorkbench.navigateView('settings', { modified: '1' })`);
    await waitFor(`Boolean(document.querySelector('#pane-topbar [data-action="search-settings"]')) && new URLSearchParams(location.search).get('modified') === '1'`, 'settings modified=1');
    await assertNoDockedFilterBox('settings-modified');
    await clickSel(navBtn('swarm.agents_pet'));
    await waitFor(`Boolean(document.querySelector('#pane-topbar [data-action="toggle-agent-filter"]')) && new URLSearchParams(location.search).get('q') === 'alpha-sentinel'`, 'returned to agents with persisted q');
    await assertNoDockedFilterBox('agents-tab-return');
    assert.deepEqual(await triggerState('toggle-agent-filter'), { indicator: true, expanded: 'false', active: 'false', controls: null });
    await clickSel('#pane-topbar [data-action="toggle-agent-filter"]');
    await waitFor(`document.querySelector('#imp-wb-page-search [data-part="page-filter-query"] .imp-wb-page-search-query-label')?.textContent === 'alpha-sentinel'`, 'agents reopen shows active query chip');
    await assertOverlayGeometry('agents-query-443', true);
    await shot('agents_query_443x862.png');
    await clickChip('#imp-wb-page-search [data-action="clear-page-filters"]');
    await waitFor(`!new URLSearchParams(location.search).get('q') && !document.querySelector('#imp-wb-page-search') && (document.querySelector('.swarm-agents-list')?.items?.length ?? 0) >= 26`, 'agents query cleared & overlay dismissed');
    await assertNoDockedFilterBox('agents-after-clear-closed');
    assert.deepEqual(await triggerState('toggle-agent-filter'), { indicator: false, expanded: 'false', active: 'false', controls: null });
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=agents&status=attention` });
    await waitFor(`Boolean(document.querySelector('.swarm-agents-tools')?.hidden) && document.querySelector('.swarm-agents-search')?.value === 'status:attention' && document.querySelector('#pane-topbar [data-action="toggle-agent-filter"] [data-part="action-indicator"]')?.hidden === false && !document.querySelector('#pane-topbar [data-part="view-tabs"]')`, 'agents ?status=attention deep link');
    await assertNoDockedFilterBox('agents-deeplink-attention');
    await clickSel('#pane-topbar [data-action="toggle-agent-filter"]');
    await waitFor(`document.querySelector('#imp-wb-page-search[open][mode="search"] [data-part="page-filter-query"] .imp-wb-page-search-query-label')?.textContent === 'status:attention'`, 'agents status:attention chip');
    await ev(`document.querySelector('#imp-wb-page-search [data-action="clear-page-filters"]').click()`);
    await waitFor(`!location.search.includes('status=') && !location.search.includes('q=') && document.querySelector('.swarm-agents-search')?.value === '' && !document.querySelector('#imp-wb-page-search') && document.activeElement === document.querySelector('#pane-topbar [data-action="toggle-agent-filter"]')`, 'agents status:attention cleared, dismissed & focus restored');
    await assertNoDockedFilterBox('agents-attention-cleared');
    await clickSel(navBtn('settings'));
    await waitFor(`Boolean(document.querySelector('#pane-topbar [data-action="search-settings"]')) && new URLSearchParams(location.search).get('modified') === '1'`, 'settings round-trip preserves modified=1');
    await assertNoDockedFilterBox('settings-tab-return');

    // 5d. Cold deep-link /?filter=unread (plus reload) and combined ?filter=unread&q= query-chip removal.
    await cdp.send('Page.navigate', { url: `${baseUrl}/?filter=unread` });
    await waitFor(`Boolean(window.__impWorkbench && document.querySelector('#pane-topbar [data-action="toggle-chat-filter"]') && document.querySelector('#pane-feed imp-filter-box')) && new URLSearchParams(location.search).get('filter') === 'unread'`, 'cold deep-link /?filter=unread ready');
    await waitFor(`document.querySelector('#pane-topbar [data-action="toggle-chat-filter"] [data-part="action-indicator"]')?.hidden === false`, 'deep-link indicator lit');
    await assertNoDockedFilterBox('chat-deeplink-unread');
    assert.deepEqual(await triggerState('toggle-chat-filter'), { indicator: true, expanded: 'false', active: 'false', controls: null });
    await ev(`window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: ${JSON.stringify(rootMsgId)} })`);
    await waitFor(`new URLSearchParams(location.search).get('thread') === ${JSON.stringify(rootMsgId)}`, 'mobile thread opened');
    await ev(`window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: '' })`);
    await waitFor(`Boolean(document.querySelector('#pane-topbar [data-action="toggle-chat-filter"]')) && !new URLSearchParams(location.search).get('thread') && new URLSearchParams(location.search).get('filter') === 'unread'`, 'returned from mobile thread');
    await assertNoDockedFilterBox('chat-thread-return');
    await ev(`window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'chat', filter: 'unread', q: 'Zephyr' })`);
    await waitFor(`document.querySelector('#pane-feed imp-filter-box')?.value === 'Zephyr'`, 'combined filter+q synced');
    await assertNoDockedFilterBox('chat-combined-filter-q');
    await clickSel('#pane-topbar [data-action="toggle-chat-filter"]');
    await waitFor(`document.querySelector('#imp-wb-page-search [data-part="page-filter-query"] .imp-wb-page-search-query-label')?.textContent === 'Zephyr'`, 'chat query chip visible');
    await clickChip('#imp-wb-page-search [data-action="clear-page-query"]');
    await waitFor(`!new URLSearchParams(location.search).get('q') && new URLSearchParams(location.search).get('filter') === 'unread' && !document.querySelector('#imp-wb-page-search [data-part="page-filter-query"]')`, 'query chip clears q while preserving filter=unread');
    await assertNoDockedFilterBox('chat-after-query-chip-clear', true);
    await pressKey('Escape', 'Escape', 27);
    await waitFor(`!document.querySelector('#imp-wb-page-search')`, 'chat overlay closed');
    // Filtered empty-state Clear button stays functional after reading the lone unread thread.
    await waitFor(`Boolean(document.querySelector('#pane-feed imp-state-card:not([hidden]) imp-button:not([hidden])'))`, 'chat filtered empty-state Clear visible');
    await clickSel('#pane-feed imp-state-card:not([hidden]) imp-button:not([hidden])');
    await waitFor(`!new URLSearchParams(location.search).get('filter') && document.querySelector('#pane-topbar [data-action="toggle-chat-filter"] [data-part="action-indicator"]')?.hidden === true`, 'empty-state Clear resets filter & indicator');
    await assertNoDockedFilterBox('chat-after-empty-clear');

    assert.deepEqual(errors, [], `unexpected browser/HTTP errors: ${errors.join('; ')}`);
  });

  it('scopes search strictly to the open thread across desktop split, drawer, and mobile viewports (task-217)', async () => {
    const base = Date.now() + 10_000;
    const mkMsg = (
      id: string,
      author: string,
      body: string,
      ts: number,
      extra: Record<string, unknown> = {},
      tags: readonly string[] = ['message'],
    ) => ({ PutNode: { id, tags, body: { author, body, channel: 'main', created_at: ts, ...extra } } });
    const mkReply = (
      id: string,
      rootId: string,
      author: string,
      body: string,
      ts: number,
      extra: Record<string, unknown> = {},
      tags: readonly string[] = ['message'],
    ) => [
      mkMsg(id, author, body, ts, { reply_to: rootId, thread_id: rootId, ...extra }, tags),
      { PutEdge: { src: id, kind: 'reply_to', dst: `node:${rootId}` } },
    ];

    const ops: unknown[] = [
      mkMsg('msg-th-a-root', 'human:tester', 'RootAlphaSentinel thread starter', base, { subject: 'Alpha Thread' }),
      ...mkReply('msg-th-a-r01', 'msg-th-a-root', 'agent:lyra-scribe', 'EarlyOffscreenNeedle inspect `fn_indigo_42()` output', base + 1_000),
      ...mkReply('msg-th-a-r02', 'msg-th-a-root', 'agent:lyra-scribe', 'SecondMatchNeedle follow-up on `fn_indigo_42()`', base + 2_000),
      ...mkReply('msg-th-a-att', 'msg-th-a-root', 'human:tester', '', base + 3_000, {
        attachments: [{ blobId: 'blob-ps-trace-1', name: 'telemetry-trace.json', mime: 'application/json', size: 128 }],
      }),
      ...mkReply('msg-th-a-aud1', 'msg-th-a-root', 'system', 'AuditClusterHiddenOne queued', base + 4_000, {}, ['message', 'audit']),
      ...mkReply('msg-th-a-aud2', 'msg-th-a-root', 'system', 'AuditClusterHiddenTwo completed', base + 5_000, {}, ['message', 'audit']),
      ...Array.from({ length: 28 }, (_, i) =>
        mkReply(
          `msg-th-a-f${String(i + 1).padStart(2, '0')}`,
          'msg-th-a-root',
          i % 2 === 0 ? 'human:tester' : 'agent:alpha-sentinel',
          `Filler thread update #${i + 1} keeping earlier replies well above the visible viewport fold.`,
          base + 10_000 + i * 1_000,
        ),
      ).flat(),
      ...mkReply('msg-th-a-tail', 'msg-th-a-root', 'agent:alpha-sentinel', 'TailAlphaSentinel latest reply', base + 60_000),
      mkMsg('msg-th-b-root', 'human:tester', 'RootBetaSentinel sibling thread', base + 70_000),
      ...mkReply('msg-th-b-r1', 'msg-th-b-root', 'agent:alpha-sentinel', 'OtherThreadBetaSentinel reply', base + 71_000),
    ];
    await postJson('/api/commit', { ops });

    // 1. Desktop split @ 1440x900: channel topbar search and thread header search stay strictly separate.
    await setVp(1440, 900, 1, false);
    await ev(`window.__impWorkbench.navigateView('chat', { thread: 'msg-th-a-root' })`);
    await waitFor(
      `Boolean(document.querySelector('#pane-thread .swarm-thread[data-open="true"] .swarm-thread-search:not([hidden])') && !document.querySelector('#pane-thread imp-feed')?.hidden && (document.querySelector('#pane-thread imp-feed')?.items?.length ?? 0) >= 30)`,
      'desktop thread A ready with search button',
    );
    await ev(`document.querySelector('#pane-thread imp-feed').jumpToLatest();`);
    await waitFor(`Boolean(document.querySelector('#pane-thread article[data-message-id="msg-th-a-tail"]'))`, 'desktop thread A scrolled to tail');
    const ensureChatSearchIcon = async (): Promise<void> => {
      await ev(`
        const btn = document.querySelector('#pane-topbar [data-action="toggle-chat-filter"]');
        if (btn && btn.querySelector('imp-icon')?.name === 'filter') {
          const fb = document.querySelector('#pane-feed imp-filter-box');
          document.querySelector('#pane-feed').dispatchEvent(new CustomEvent('imp-workbench-view-actions', {
            bubbles: true,
            detail: { view: 'chat', actions: [{ id: 'filter', icon: 'search', action: 'toggle-chat-filter', ariaLabel: 'Filter messages', controls: fb?.id, pressed: false, expanded: false, onActivate: () => {} }] },
          }));
        }
      `);
    };
    await ensureChatSearchIcon();
    await clickSel('#pane-topbar [data-action="toggle-chat-filter"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open][data-search-view="chat"] [role="option"]'))`, 'desktop channel search open');
    await setSearchQuery('ZephyrChatSentinel');
    assert.equal(await ev<number>(`document.querySelectorAll('#imp-wb-page-search [role="option"]').length`), 1, 'channel search indexes main feed');
    for (const leak of ['TailAlphaSentinel', 'OtherThreadBetaSentinel']) {
      await setSearchQuery(leak);
      assert.equal(await ev<number>(`document.querySelectorAll('#imp-wb-page-search [role="option"]').length`), 0, `channel search excludes ${leak}`);
    }
    await pressKey('Escape', 'Escape', 27);
    await waitFor(`!document.querySelector('#imp-wb-page-search') && window.__impWorkbench.params.peek().thread === 'msg-th-a-root'`, 'Escape closes channel search without closing thread');

    // Open thread-scoped search from #pane-thread header.
    await clickSel('#pane-thread .swarm-thread-search');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open][mode="search"][data-search-view="thread"] [role="option"]'))`, 'desktop thread search open');
    await assertOverlayGeometry('thread-1440', false);
    const deskState = await ev<Record<string, unknown>>(`
      const box = document.querySelector('#imp-wb-page-search');
      const btn = document.querySelector('#pane-thread .swarm-thread-search');
      const hdr = document.querySelector('#pane-thread .swarm-thread-header').getBoundingClientRect();
      const pane = document.querySelector('#pane-thread').getBoundingClientRect();
      const bar = box.querySelector('[data-part="bar"]').getBoundingClientRect();
      const inp = box.inputElement;
      const list = box.querySelector('[data-part="list"]');
      const ids = [...box.querySelectorAll('[role="option"]')].map((e) => e.dataset.itemId || '');
      return {
        focused: document.activeElement === inp,
        btnExpanded: btn.getAttribute('aria-expanded'),
        btnControls: btn.getAttribute('aria-controls'),
        btnHasPopup: btn.getAttribute('aria-haspopup'),
        inpRole: inp.getAttribute('role'),
        listRole: list.getAttribute('role'),
        controlsMatch: inp.getAttribute('aria-controls') === list.id,
        filtersHidden: box.querySelector('[data-part="filters"]').hidden,
        hasPageFilters: Boolean(box.querySelector('[data-part="page-filters"]')),
        belowHeader: bar.top >= hdr.bottom - 0.5,
        withinPane: bar.left >= pane.left - 0.5 && bar.right <= pane.right + 0.5,
        allThread: ids.length > 0 && ids.every((id) => id.startsWith('thread:msg-th-a-')),
        dockTarget: document.querySelector('[data-widget="workbench.omnibox"]')?.dataset.targetKind ?? '',
        topFilterExpanded: document.querySelector('#pane-topbar [data-action="toggle-chat-filter"]')?.getAttribute('aria-expanded'),
      };
    `);
    assert.deepEqual(deskState, {
      focused: true,
      btnExpanded: 'true',
      btnControls: 'imp-wb-page-search',
      btnHasPopup: 'dialog',
      inpRole: 'combobox',
      listRole: 'listbox',
      controlsMatch: true,
      filtersHidden: true,
      hasPageFilters: false,
      belowHeader: true,
      withinPane: true,
      allThread: true,
      dockTarget: 'thread',
      topFilterExpanded: 'false',
    });
    await shot('thread_open_1440x900.png');

    // Strict active-thread-only indexing: zero leakage from main feed, sibling thread, other views, or global commands.
    for (const leak of ['ZephyrChatSentinel', 'RootBetaSentinel', 'OtherThreadBetaSentinel', 'QuartzLiveTask', 'warm-paper', 'omega-offscreen', '/theme']) {
      await setSearchQuery(leak);
      const res = await ev<{ count: number; empty: string }>(`
        const box = document.querySelector('#imp-wb-page-search');
        return { count: box.querySelectorAll('[role="option"]').length, empty: box.querySelector('[data-part="empty"]')?.textContent ?? '' };
      `);
      assert.equal(res.count, 0, `no ${leak} leak in thread A search`);
      assert.equal(res.empty, 'No matches in this thread');
    }

    // Matches root, author, attachment name/mime, and code identifier (including off-screen replies).
    await setSearchQuery('RootAlphaSentinel');
    assert.deepEqual(await ev<string[]>(`[...document.querySelectorAll('#imp-wb-page-search [role="option"]')].map((e) => e.dataset.itemId)`), ['thread:msg-th-a-root']);
    await setSearchQuery('lyra-scribe');
    assert.deepEqual(await ev<string[]>(`[...document.querySelectorAll('#imp-wb-page-search [role="option"]')].map((e) => e.dataset.itemId)`), ['thread:msg-th-a-r02', 'thread:msg-th-a-r01']);
    await setSearchQuery('telemetry-trace.json');
    assert.deepEqual(await ev<string[]>(`[...document.querySelectorAll('#imp-wb-page-search [role="option"]')].map((e) => e.dataset.itemId)`), ['thread:msg-th-a-att']);
    await setSearchQuery('application/json');
    assert.deepEqual(await ev<string[]>(`[...document.querySelectorAll('#imp-wb-page-search [role="option"]')].map((e) => e.dataset.itemId)`), ['thread:msg-th-a-att']);

    // Verify target reply is off-screen, then jump via ArrowDown/ArrowUp/ArrowDown + Enter.
    const r01Offscreen = await ev<boolean>(`
      const el = document.querySelector('#pane-thread article[data-message-id="msg-th-a-r01"]');
      const hdr = document.querySelector('#pane-thread .swarm-thread-header').getBoundingClientRect();
      return !el || el.getBoundingClientRect().bottom < hdr.bottom;
    `);
    assert.equal(r01Offscreen, true, 'msg-th-a-r01 starts off-screen above thread viewport');
    await setSearchQuery('fn_indigo_42');
    await waitFor(`document.querySelectorAll('#imp-wb-page-search [role="option"]').length === 2`, 'two code-identifier matches');
    const firstMatch = await ev<string>(`document.querySelector('#imp-wb-page-search [role="option"][aria-selected="true"]').dataset.itemId`);
    await pressKey('ArrowDown', 'ArrowDown', 40);
    const secondMatch = await ev<string>(`document.querySelector('#imp-wb-page-search [role="option"][aria-selected="true"]').dataset.itemId`);
    assert.notEqual(secondMatch, firstMatch, 'ArrowDown moves selection');
    await pressKey('ArrowUp', 'ArrowUp', 38);
    assert.equal(await ev<string>(`document.querySelector('#imp-wb-page-search [role="option"][aria-selected="true"]').dataset.itemId`), firstMatch, 'ArrowUp restores selection');
    if (firstMatch !== 'thread:msg-th-a-r01') await pressKey('ArrowDown', 'ArrowDown', 40);
    await pressKey('Enter', 'Enter', 13);
    await waitFor(`(() => {
      if (document.querySelector('#imp-wb-page-search')) return false;
      const el = document.querySelector('#pane-thread article[data-message-id="msg-th-a-r01"][data-imp-search-highlight]');
      if (!el) return false;
      const r = el.getBoundingClientRect();
      const hdr = document.querySelector('#pane-thread .swarm-thread-header').getBoundingClientRect();
      const bot = document.querySelector('#pane-bottombar').getBoundingClientRect();
      return r.top >= hdr.bottom - 1 && r.bottom <= bot.top + 1 && el.contains(document.activeElement);
    })()`, 'off-screen reply scrolled with clearance, focused, and highlighted');

    // Pointer click on a collapsed audit-cluster reply expands the cluster and highlights the matched row.
    await clickSel('#pane-thread .swarm-thread-search');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open][data-search-view="thread"]'))`, 'reopen for audit cluster');
    await setSearchQuery('AuditClusterHiddenOne');
    await waitFor(`document.querySelectorAll('#imp-wb-page-search [role="option"]').length === 1`, 'collapsed audit reply indexed');
    await clickSel('#imp-wb-page-search [role="option"]');
    await waitFor(`(() => {
      if (document.querySelector('#imp-wb-page-search')) return false;
      const cl = document.querySelector('#pane-thread .swarm-audit-cluster[aria-expanded="true"]');
      const row = document.querySelector('#pane-thread [data-message-id="msg-th-a-aud1"][data-imp-search-highlight]');
      return Boolean(cl && row && row.contains(document.activeElement));
    })()`, 'collapsed audit cluster expanded, focused, and highlighted');

    // Live reply arrival updates results reactively while preserving existing option DOM nodes (preserveDom).
    await clickSel('#pane-thread .swarm-thread-search');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search [data-item-id="thread:msg-th-a-tail"]'))`, 'reopen for live reply');
    await ev(`
      const row = document.querySelector('#imp-wb-page-search [data-item-id="thread:msg-th-a-tail"]');
      window.__psTailRow = row;
      window.__psTailChild = row?.firstElementChild;
    `);
    await postJson('/api/commit', {
      ops: mkReply('msg-th-a-live', 'msg-th-a-root', 'agent:lyra-scribe', 'LiveThreadPulse streamed in', base + 80_000),
    });
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search [data-item-id="thread:msg-th-a-live"]'))`, 'live reply appears reactively');
    const livePreserved = await ev<boolean>(`
      const row = document.querySelector('#imp-wb-page-search [data-item-id="thread:msg-th-a-tail"]');
      const ok = Boolean(row && row === window.__psTailRow && row.firstElementChild === window.__psTailChild);
      delete window.__psTailRow;
      delete window.__psTailChild;
      return ok;
    `);
    assert.equal(livePreserved, true, 'existing thread search option row & child preserved on live reply');

    // [data-imp-preserve-overlays] (Feedback) + Escape restores focus to .swarm-thread-search without closing thread.
    await clickSel('#imp-wb-feedback-btn');
    await waitFor(`Boolean(document.querySelector('#workbench-feedback-dialog')?.open)`, 'feedback opened over thread search');
    assert.equal(await ev<boolean>(`Boolean(document.querySelector('#imp-wb-page-search[open][data-search-view="thread"]'))`), true, 'thread search preserved on Feedback');
    await pressKey('Escape', 'Escape', 27);
    await waitFor(`!document.querySelector('#workbench-feedback-dialog')?.open`, 'feedback closed');
    assert.equal(await ev<boolean>(`Boolean(document.querySelector('#imp-wb-page-search[open][data-search-view="thread"]'))`), true, 'thread search stays open');
    await pressKey('Escape', 'Escape', 27);
    await waitFor(
      `!document.querySelector('#imp-wb-page-search') && window.__impWorkbench.params.peek().thread === 'msg-th-a-root' && document.activeElement === document.querySelector('#pane-thread .swarm-thread-search') && document.querySelector('#pane-thread .swarm-thread-search')?.getAttribute('aria-expanded') === 'false'`,
      'Escape closes thread search, keeps thread open, and restores focus',
    );

    // Re-tap trigger closes without reopening; outside click on channel feed closes; thread switch & close dismiss.
    await clickSel('#pane-thread .swarm-thread-search');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open]'))`, 'open for re-tap');
    await clickSel('#pane-thread .swarm-thread-search');
    await ev('await new Promise((r) => setTimeout(r, 80));');
    assert.equal(await ev<boolean>(`!document.querySelector('#imp-wb-page-search')`), true, 're-tap closes without reopening');

    await clickSel('#pane-thread .swarm-thread-search');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open]'))`, 'open for outside click');
    await clickAt(40, 200);
    await waitFor(`!document.querySelector('#imp-wb-page-search')`, 'outside click dismisses thread search');

    await clickSel('#pane-thread .swarm-thread-search');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open]'))`, 'open for thread switch');
    await ev(`window.__impWorkbench.navigateView('chat', { thread: 'msg-th-b-root' })`);
    await waitFor(`!document.querySelector('#imp-wb-page-search') && Boolean(document.querySelector('#pane-thread article[data-message-id="msg-th-b-r1"]'))`, 'switching thread dismisses overlay');
    await clickSel('#pane-thread .swarm-thread-search');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open][data-search-view="thread"] [data-item-id="thread:msg-th-b-r1"]'))`, 'thread B search indexes thread B');
    await setSearchQuery('TailAlphaSentinel');
    assert.equal(await ev<number>(`document.querySelectorAll('#imp-wb-page-search [role="option"]').length`), 0, 'no thread A leak in thread B');
    await ev(`window.__impWorkbench.closeThread()`);
    await waitFor(`!document.querySelector('#imp-wb-page-search') && !window.__impWorkbench.params.peek().thread`, 'closing thread dismisses overlay');

    // 2. Mobile/compact @ 443x862 (with soft-keyboard inset) & 375x812 + active channel filter (zero filter-chip leak).
    await setVp(443, 862, 2, true);
    await ev(`window.__impWorkbench.navigateView('chat', { thread: 'msg-th-a-root', filter: 'unread' })`);
    await waitFor(
      `Boolean(document.querySelector('#pane-topbar [data-action="search-thread"]') && document.querySelector('#pane-thread .swarm-thread[data-open="true"]') && !document.querySelector('#pane-thread imp-feed')?.hidden && (document.querySelector('#pane-thread imp-feed')?.items?.length ?? 0) >= 30)`,
      'mobile thread A ready with topbar search',
    );
    await ev(`document.querySelector('#pane-thread imp-feed').jumpToLatest();`);
    await waitFor(`Boolean(document.querySelector('#pane-thread article[data-message-id="msg-th-a-live"]'))`, 'mobile thread A scrolled to live reply');
    const mobChrome = await ev<{ hdrHidden: boolean; hasChatFilter: boolean; w: number; h: number; actionIds: string[]; overlap: boolean; tbOv: number }>(`
      const hdr = document.querySelector('#pane-thread .swarm-thread-header');
      const btn = document.querySelector('#pane-topbar [data-action="search-thread"]');
      const br = btn.getBoundingClientRect();
      const title = document.querySelector('#pane-topbar [data-part="context-title"]').getBoundingClientRect();
      const tb = document.querySelector('#pane-topbar');
      return {
        hdrHidden: Boolean(hdr?.hidden || hdr?.getBoundingClientRect().height === 0),
        hasChatFilter: Boolean(document.querySelector('#pane-topbar [data-action="toggle-chat-filter"]')),
        w: br.width, h: br.height,
        actionIds: [...document.querySelectorAll('#pane-topbar .imp-wb-view-action-btn')].map((b) => b.dataset.viewActionId || ''),
        overlap: title.right > br.left + 0.5,
        tbOv: tb.scrollWidth - tb.clientWidth,
      };
    `);
    assert.equal(mobChrome.hdrHidden, true, 'mobile hides redundant .swarm-thread-header');
    assert.equal(mobChrome.hasChatFilter, false, 'mobile thread hides channel filter trigger');
    assert.deepEqual(mobChrome.actionIds, ['search-thread']);
    assert.ok(mobChrome.w >= 44 && mobChrome.h >= 44, `mobile search trigger <44px: ${mobChrome.w}x${mobChrome.h}`);
    assert.equal(mobChrome.overlap, false, 'mobile breadcrumb does not overlap search trigger');
    assert.ok(mobChrome.tbOv <= 0, `mobile topbar overflow ${mobChrome.tbOv}`);

    await clickSel('#pane-topbar [data-action="search-thread"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open][data-search-view="thread"] [role="option"]'))`, 'mobile thread search open');
    assert.equal(await ev<boolean>(`Boolean(document.querySelector('#imp-wb-page-search [data-part="page-filters"]'))`), false, 'no channel filter chips leaked on mobile thread');
    await assertOverlayGeometry('thread-443', true);
    await shot('thread_open_443x862.png');

    await ev(`document.documentElement.style.setProperty('--imp-inset-kb', '320px'); document.querySelector('#shell').measure(); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
    await assertOverlayGeometry('thread-443-kb', true, 862 - 320);
    await ev(`document.documentElement.style.removeProperty('--imp-inset-kb');`);

    await setVp(375, 812, 2, true);
    await assertOverlayGeometry('thread-375', true);
    for (const leak of ['ZephyrChatSentinel', 'OtherThreadBetaSentinel']) {
      await setSearchQuery(leak);
      assert.equal(await ev<number>(`document.querySelectorAll('#imp-wb-page-search [role="option"]').length`), 0, `mobile thread excludes ${leak}`);
    }
    await setSearchQuery('RootAlphaSentinel');
    await waitFor(`document.querySelectorAll('#imp-wb-page-search [role="option"]').length === 1`, 'mobile root indexed');
    await clickSel('#imp-wb-page-search [role="option"]');
    await waitFor(`(() => {
      if (document.querySelector('#imp-wb-page-search')) return false;
      const el = document.querySelector('#pane-thread article[data-message-id="msg-th-a-root"][data-imp-search-highlight]');
      if (!el) return false;
      const r = el.getBoundingClientRect();
      const tb = document.querySelector('#pane-topbar').getBoundingClientRect();
      const bot = document.querySelector('#pane-bottombar').getBoundingClientRect();
      return r.top >= tb.bottom - 1 && r.bottom <= bot.top + 1 && el.contains(document.activeElement);
    })()`, 'mobile root reply jumped with topbar/bottombar clearance, focused, and highlighted');

    // View switch dismisses mobile thread search.
    await clickSel('#pane-topbar [data-action="search-thread"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open]'))`, 'open for view switch');
    await ev(`window.__impWorkbench.navigateView('settings')`);
    await waitFor(`!document.querySelector('#imp-wb-page-search')`, 'view switch dismisses thread search');

    // 3. Tablet drawer @ 768x1024: thread pane header search trigger is >=44px and opens cleanly.
    await setVp(768, 1024, 2, true);
    await ev(`window.__impWorkbench.navigateView('chat', { thread: 'msg-th-a-root', filter: '' })`);
    await waitFor(`Boolean(document.querySelector('#pane-thread .swarm-thread-header:not([hidden]) .swarm-thread-search:not([hidden])'))`, '768 drawer thread search ready');
    const drawerBtn = await ev<{ w: number; h: number }>(`
      const r = document.querySelector('#pane-thread .swarm-thread-search').getBoundingClientRect();
      return { w: r.width, h: r.height };
    `);
    assert.ok(drawerBtn.w >= 44 && drawerBtn.h >= 44, `768 drawer search trigger <44px: ${drawerBtn.w}x${drawerBtn.h}`);
    await clickSel('#pane-thread .swarm-thread-search');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open][data-search-view="thread"] [role="option"]'))`, '768 drawer thread search open');
    await assertOverlayGeometry('thread-768', true);
    await pressKey('Escape', 'Escape', 27);
    await waitFor(`!document.querySelector('#imp-wb-page-search')`, '768 drawer search closed');

    assert.deepEqual(errors, [], `unexpected browser/HTTP errors: ${errors.join('; ')}`);
  });

  it('supports composable # tag autocomplete, whole-token Backspace, narrow-to-jump, apply-to-page, and Clear dismiss across views (task-222)', async () => {
    const pressModEnter = async (): Promise<void> => {
      await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'Enter', code: 'Enter', modifiers: 2, windowsVirtualKeyCode: 13, nativeVirtualKeyCode: 13 });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Enter', code: 'Enter', modifiers: 2, windowsVirtualKeyCode: 13, nativeVirtualKeyCode: 13 });
    };
    const clickClearChip = async (): Promise<void> => {
      await ev(`document.querySelector('#imp-wb-page-search [data-action="clear-page-filters"]')?.scrollIntoView({ inline: 'nearest', block: 'nearest' })`);
      await clickSel('#imp-wb-page-search [data-action="clear-page-filters"]');
    };
    const assertApplyGeometry = async (tag: string, mobile: boolean, maxBottom?: number): Promise<void> => {
      await assertOverlayGeometry(tag, mobile, maxBottom);
      const ab = await ev<{ h: number; vis: boolean; tabNums: boolean }>(`
        const b = document.querySelector('#imp-wb-page-search [data-part="apply-filter"]');
        const c = b?.querySelector('.imp-wb-page-search-apply-count');
        return {
          vis: Boolean(b && !b.hidden),
          h: b ? b.getBoundingClientRect().height : 0,
          tabNums: Boolean(c && getComputedStyle(c).fontVariantNumeric.includes('tabular-nums')),
        };
      `);
      assert.ok(ab.vis && ab.tabNums && (!mobile || ab.h >= 44), `${tag}: apply bar ${JSON.stringify(ab)}`);
    };

    // Seed read baseline message (after task-217's +90s timestamps), mark channel read, then seed unread tagged + waiting + thread messages.
    const nowMs = Date.now();
    const tBase = nowMs + 100_000;
    await postJson('/api/commit', {
      ops: [
        {
          PutNode: {
            id: 'msg-tag-lit',
            tags: ['message', 'channel:main', 'ui'],
            body: { author: 'agent:lead', text: 'Literal unread copy layout note', channel: 'main', created_at: tBase },
          },
        },
        {
          PutNode: {
            id: 'msg-tag-r1',
            tags: ['message', 'channel:main', 'perf'],
            body: { author: 'agent:worker1', text: 'ThreadPerfReply @tester', channel: 'main', thread_id: 'msg-tag-lit', reply_to: 'msg-tag-lit', created_at: tBase + 10 },
          },
        },
        {
          PutNode: {
            id: 'msg-tag-r2',
            tags: ['message', 'channel:main', 'docs'],
            body: { author: 'agent:worker2', text: 'ThreadDocsReply plain', channel: 'main', thread_id: 'msg-tag-lit', reply_to: 'msg-tag-lit', created_at: tBase + 20 },
          },
        },
        {
          PutNode: {
            id: 'task-tag-1',
            tags: ['task', 'status:in_progress', 'priority:1', 'ui', 'bug', 'wl:hidden', 'secret:nope', 'waiting:human:tester'],
            body: { title: 'CobaltTaggedTask layout', status: 'in_progress', priority: 1, created_ms: nowMs },
          },
        },
        {
          PutNode: {
            id: 'agent:rust-blocked',
            tags: ['actor', 'agent', 'role:worker', 'rust', 'secret:agentkey'],
            body: { name: 'rust-blocked', spec: { role: 'worker', model: 'model-rust' }, meta: { status: 'blocked', heartbeat_ms: nowMs } },
          },
        },
      ],
    });

    await setVp(1440, 900, 1, false);
    await ev(`window.__impWorkbench.navigateView('chat', { thread: '', filter: '', q: '' })`);
    await waitFor(`(document.querySelector('#pane-feed imp-feed')?.items ?? []).some((r) => r.key === 'msg-tag-lit' && (r.message?.replyCount ?? 0) >= 2)`, 'baseline chat msg + replies hydrated');
    // Mark baseline channel + thread replies read via the feed's own mark-read action.
    await ev(`
      const btn = document.querySelector('#pane-feed [data-action="mark-read"]');
      if (!btn) throw new Error('missing mark-read button');
      btn.click();
    `);
    await waitFor(`await (async () => {
      const h = await import('@imp/components/omnibox_helpers.js');
      const it = h.findPageSearch(document.querySelector('#pane-feed'))?.getItems().find((x) => x.id === 'feed:0:msg-tag-lit');
      return Boolean(it && !(it.tags ?? []).includes('unread'));
    })()`, 'baseline msg-tag-lit marked read');
    await ev(`for (const t of document.querySelectorAll('imp-toast')) t.dismiss?.();`);
    await waitFor(`document.querySelectorAll('imp-toast').length === 0`, 'mark-read toast dismissed');

    // Commit unread tagged message (with unread reply so it stays unread while Chat is pinned/scrolled)
    // plus typed waiting:human:tester + attachment + @tester mention while away from Chat.
    await ev(`window.__impWorkbench.navigateView('settings')`);
    const tUnread = tBase + 1_000;
    await postJson('/api/commit', {
      ops: [
        {
          PutNode: {
            id: 'msg-tag-emerald',
            tags: ['message', 'channel:main', 'ui', 'bug', 'secret:chatkey', 'wl:internal', 'waiting:human:tester'],
            body: {
              author: 'agent:lead',
              text: 'EmeraldLayoutFix layout @tester',
              channel: 'main',
              created_at: tUnread,
              attachments: [{ blob_id: 'deadbeef01', name: 'spec.txt', mime: 'text/plain' }],
            },
          },
        },
        {
          PutNode: {
            id: 'msg-tag-emerald-r1',
            tags: ['message', 'channel:main'],
            body: {
              author: 'agent:worker1',
              text: 'EmeraldReplyPending',
              channel: 'main',
              thread_id: 'msg-tag-emerald',
              reply_to: 'msg-tag-emerald',
              created_at: tUnread + 10,
            },
          },
        },
      ],
    });
    await ev(`window.__impWorkbench.navigateView('chat')`);
    await waitFor(`await (async () => {
      const h = await import('@imp/components/omnibox_helpers.js');
      const it = h.findPageSearch(document.querySelector('#pane-feed'))?.getItems().find((x) => x.id === 'feed:0:msg-tag-emerald');
      return Boolean(it && (it.tags ?? []).includes('unread') && (it.tags ?? []).includes('waiting:me'));
    })()`, 'unread + waiting chat msg hydrated');

    // 1. Chat @ 1440x900: `#` autocomplete, tabular-nums, no secret/cross-page/global leak, `# ` stays <p>.
    await clickSel('#pane-topbar [data-action="toggle-chat-filter"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open]'))`, 'chat search open');
    await setSearchQuery('# ');
    assert.equal(await ev<boolean>(`!document.querySelector('#imp-wb-page-search [data-part="input"] h1')`), true, '# + space must not create h1 in search mode');

    await setSearchQuery('#');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search [data-tag="unread"]'))`, '#unread option visible');
    const collectAllTagOptions = async (): Promise<{ tags: string[]; hasCmd: boolean; listH: number; firstMounted: number }> =>
      ev<{ tags: string[]; hasCmd: boolean; listH: number; firstMounted: number }>(`
        const list = document.querySelector('#imp-wb-page-search [data-part="list"]');
        const seen = new Set();
        let hasCmd = false;
        const scan = () => {
          for (const o of document.querySelectorAll('#imp-wb-page-search [data-tag-option]')) seen.add(o.dataset.tag);
          for (const o of document.querySelectorAll('#imp-wb-page-search [role="option"]')) {
            if ((o.dataset.itemId || '').startsWith('cmd:')) hasCmd = true;
          }
        };
        scan();
        const firstMounted = seen.size;
        const listH = list ? list.clientHeight : 0;
        if (list) {
          for (let y = 0; y <= list.scrollHeight; y += 160) {
            list.scrollTop = y;
            list.dispatchEvent(new Event('scroll'));
            scan();
          }
          list.scrollTop = 0;
          list.dispatchEvent(new Event('scroll'));
        }
        return { tags: [...seen], hasCmd, listH, firstMounted };
      `);
    const chatTagMeta = await ev<{ unreadCount: string; tabNums: boolean }>(`
      const u = document.querySelector('#imp-wb-page-search [data-tag="unread"] .imp-omnibox-cat');
      return {
        unreadCount: u?.textContent ?? '',
        tabNums: Boolean(u && getComputedStyle(u).fontVariantNumeric.includes('tabular-nums')),
      };
    `);
    await shot('chat_tags_1440x900.png');
    const chatTags = await collectAllTagOptions();
    assert.equal(chatTagMeta.tabNums, true, 'tag counts use tabular-nums');
    assert.equal(chatTags.hasCmd, false, 'zero global commands leaked');
    assert.equal(Number(chatTagMeta.unreadCount) >= 1, true, `#unread count >= 1 (got ${chatTagMeta.unreadCount})`);
    for (const want of ['unread', 'working', 'waiting:me', 'waiting', 'waiting:human:tester', 'mention', 'attachment', 'ui', 'bug']) {
      assert.equal(chatTags.tags.includes(want), true, `chat missing #${want} in ${JSON.stringify(chatTags.tags)}`);
    }
    for (const banned of ['secret:chatkey', 'wl:internal', 'rust', 'modified', 'idle', 'priority:1']) {
      assert.equal(chatTags.tags.includes(banned), false, `chat leaked #${banned}`);
    }

    // Plain `unread` surfaces `#unread` alongside literal match without hijacking initial selection.
    await setSearchQuery('unread');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search [data-tag="unread"]') && document.querySelector('#imp-wb-page-search [data-item-id="feed:0:msg-tag-lit"]'))`, 'plain unread shows tag + literal');
    assert.equal(
      await ev<string>(`document.querySelector('#imp-wb-page-search [role="option"][aria-selected="true"]')?.dataset.itemId ?? ''`),
      'feed:0:msg-tag-lit',
      'literal match stays initially selected on plain unread query',
    );
    assert.equal(await ev<boolean>(`!document.querySelector('#imp-wb-page-search [data-item-id="feed:0:msg-tag-emerald"]')`), true, 'derived unread does not pollute literal text matches');

    // Select `#unread` by keyboard (ArrowUp + Enter), stack `#ui` + `layout`, verify highlight & AND narrowing.
    await pressKey('ArrowUp', 'ArrowUp', 38);
    await pressKey('Enter', 'Enter', 13);
    await waitFor(`document.querySelector('#imp-wb-page-search')?.value === '#unread '`, '#unread inserted with trailing space');
    await cdp.send('Input.insertText', { text: '#ui' });
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search [data-tag="ui"]'))`, '#ui completion visible');
    await clickSel('#imp-wb-page-search [data-tag="ui"]');
    await waitFor(`document.querySelector('#imp-wb-page-search')?.value === '#unread #ui '`, '#ui stacked');
    // Whole-token Backspace: first deletes trailing space, second deletes `ui` back to `#`.
    await pressKey('Backspace', 'Backspace', 8);
    assert.equal(await ev<string>(`document.querySelector('#imp-wb-page-search').value`), '#unread #ui');
    await pressKey('Backspace', 'Backspace', 8);
    assert.equal(await ev<string>(`document.querySelector('#imp-wb-page-search').value`), '#unread #');
    // Re-stack `#ui` via Tab + `layout`.
    await cdp.send('Input.insertText', { text: 'ui' });
    await waitFor(`document.querySelector('#imp-wb-page-search [role="option"][aria-selected="true"]')?.dataset.tag === 'ui'`, '#ui active');
    await pressKey('Tab', 'Tab', 9);
    await cdp.send('Input.insertText', { text: 'layout' });
    await waitFor(`document.querySelector('#imp-wb-page-search')?.value === '#unread #ui layout'`, 'composed query ready');
    const composed = await ev<{ ids: string[]; hlSize: number; hasAttr: boolean }>(`
      const box = document.querySelector('#imp-wb-page-search');
      return {
        ids: [...box.querySelectorAll('[role="option"]:not([data-tag-option])')].map((o) => o.dataset.itemId),
        hlSize: CSS.highlights?.get('imp-search-tag')?.size ?? 0,
        hasAttr: box.inputElement.dataset.hasTagTokens === 'true',
      };
    `);
    assert.deepEqual(composed.ids, ['feed:0:msg-tag-emerald']);
    assert.equal(composed.hasAttr, true);
    assert.equal(composed.hlSize, 2, 'both #unread and #ui highlighted inline');
    await assertApplyGeometry('chat-tags-1440', false);
    await shot('chat_tags_stacked_1440x900.png');

    // Narrow-to-jump via Enter focuses & highlights matched message.
    await pressKey('Enter', 'Enter', 13);
    await waitFor(`!document.querySelector('#imp-wb-page-search') && Boolean(document.querySelector('#pane-feed [data-key="msg-tag-emerald"] [data-imp-search-highlight], #pane-feed [data-key="msg-tag-emerald"][data-imp-search-highlight]'))`, 'narrow-to-jump highlighted unread msg');

    // Apply `#unread #ui` to Chat via Ctrl+Enter; verify URL, indicator, hidden <imp-filter-box>, live SSE preserveDom, and Clear dismiss.
    await clickSel('#pane-topbar [data-action="toggle-chat-filter"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open]'))`, 'chat search reopened for apply');
    await setSearchQuery('#unread #ui ');
    await pressModEnter();
    await waitFor(`!document.querySelector('#imp-wb-page-search') && new URLSearchParams(location.search).get('q') === '#unread #ui'`, 'chat filter applied to URL');
    await waitFor(`(document.querySelector('#pane-feed imp-feed')?.items ?? []).length === 1 && document.querySelector('#pane-feed imp-feed').items[0].key === 'msg-tag-emerald'`, 'chat feed filtered to #unread #ui');
    assert.deepEqual(await ev<{ barHidden: boolean; fbOpen: boolean; ind: boolean }>(`return {
      barHidden: Boolean(document.querySelector('.swarm-feed-bar')?.hidden),
      fbOpen: Boolean(document.querySelector('#pane-feed imp-filter-box')?.open),
      ind: document.querySelector('#pane-topbar [data-action="toggle-chat-filter"] [data-part="action-indicator"]')?.hidden === false,
    };`), { barHidden: true, fbOpen: false, ind: true });

    // Live SSE update while filtered appends matching message and preserves existing row DOM.
    await ev(`window.__psKeepRow = document.querySelector('#pane-feed [data-key="msg-tag-emerald"] :is(article, imp-message)') ?? document.querySelector('#pane-feed [data-key="msg-tag-emerald"]');`);
    await postJson('/api/commit', {
      ops: [{
        PutNode: {
          id: 'msg-tag-live',
          tags: ['message', 'channel:main', 'ui'],
          body: { author: 'agent:lead', text: 'LiveUnreadUiMsg', channel: 'main', created_at: tBase + 2_000 },
        },
      }],
    });
    await waitFor(`(document.querySelector('#pane-feed imp-feed')?.items ?? []).some((r) => r.key === 'msg-tag-live')`, 'live SSE matching msg enters filtered feed');
    assert.equal(await ev<boolean>(`Boolean(window.__psKeepRow && window.__psKeepRow === (document.querySelector('#pane-feed [data-key="msg-tag-emerald"] :is(article, imp-message)') ?? document.querySelector('#pane-feed [data-key="msg-tag-emerald"]')))`), true, 'existing filtered feed row preserved');

    // Reopen Chat search -> Clear dismisses and keeps legacy filter bar hidden.
    await clickSel('#pane-topbar [data-action="toggle-chat-filter"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search [data-action="clear-page-query"]'))`, 'active query chip shown');
    await clickClearChip();
    await waitFor(`!document.querySelector('#imp-wb-page-search') && !new URLSearchParams(location.search).get('q')`, 'chat Clear cleared URL & dismissed');
    assert.equal(await ev<boolean>(`Boolean(document.querySelector('.swarm-feed-bar')?.hidden)`), true, 'chat filter bar stays hidden after Clear');

    // 2. Thread view (via task-217 .swarm-thread-search & mobile topbar): # autocomplete, jump, apply, indicator, Clear dismiss.
    await ev(`window.__impWorkbench.openThread('msg-tag-lit')`);
    await waitFor(`Boolean(document.querySelector('#pane-thread .swarm-thread-search:not([hidden])') && !document.querySelector('#pane-thread imp-feed')?.hidden && (document.querySelector('#pane-thread imp-feed')?.items ?? []).some((r) => r.key === 'msg-tag-r1'))`, 'thread replies hydrated');
    await clickSel('#pane-thread .swarm-thread-search');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open][data-search-view="thread"] [role="option"]'))`, 'thread search open');
    await setSearchQuery('#');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search [data-tag="perf"]'))`, 'thread #perf visible');
    const threadTagScan = await collectAllTagOptions();
    assert.equal(threadTagScan.hasCmd, false, 'zero global commands leaked in thread');
    for (const want of ['perf', 'docs', 'mention', 'root', 'unread']) {
      assert.equal(threadTagScan.tags.includes(want), true, `thread missing #${want} in ${JSON.stringify(threadTagScan.tags)}`);
    }
    for (const banned of ['bug', 'secret:chatkey', 'rust', 'modified', 'waiting:human:tester']) {
      assert.equal(threadTagScan.tags.includes(banned), false, `thread leaked #${banned}`);
    }
    await setSearchQuery('#perf #mention ');
    await waitFor(`document.querySelectorAll('#imp-wb-page-search [role="option"]').length === 1 && Boolean(document.querySelector('#imp-wb-page-search [data-item-id="thread:msg-tag-r1"]'))`, 'thread narrowed to r1');
    await assertApplyGeometry('thread-tags-1440', false);
    await shot('thread_tags_1440x900.png');
    await pressKey('Enter', 'Enter', 13);
    await waitFor(`!document.querySelector('#imp-wb-page-search') && Boolean(document.querySelector('#pane-thread [data-message-id="msg-tag-r1"][data-imp-search-highlight]'))`, 'thread narrow-to-jump highlighted r1');
    await clickSel('#pane-thread .swarm-thread-search');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open][data-search-view="thread"]'))`, 'thread search reopened for apply');
    await setSearchQuery('#perf #mention ');
    await clickSel('#imp-wb-page-search [data-part="apply-filter"]');
    await waitFor(`!document.querySelector('#imp-wb-page-search') && document.querySelector('#pane-thread .swarm-thread')?.dataset.filterActive === 'true'`, 'thread filter applied');
    assert.deepEqual(
      await ev<string[]>(`(document.querySelector('#pane-thread imp-feed')?.items ?? []).map((r) => r.key)`),
      ['root:msg-tag-lit', 'divider:msg-tag-lit', 'msg-tag-r1'],
    );
    // Switch to mobile 443x862 to confirm persisted thread filter lights topbar indicator, then Clear & dismiss.
    await setVp(443, 862, 2, true);
    await waitFor(`document.querySelector('#pane-topbar [data-action="search-thread"] [data-part="action-indicator"]')?.hidden === false`, 'mobile thread topbar indicator lit');
    await clickSel('#pane-topbar [data-action="search-thread"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search [data-action="clear-page-query"]') && document.querySelector('#imp-wb-page-search [data-action="clear-page-filters"]'))`, 'thread active query + Clear chip shown');
    await clickClearChip();
    await waitFor(`!document.querySelector('#imp-wb-page-search') && (document.querySelector('#pane-thread imp-feed')?.items ?? []).some((r) => r.key === 'msg-tag-r2')`, 'thread Clear restored r2 & dismissed');
    assert.equal(await ev<boolean>(`document.querySelector('#pane-topbar [data-action="search-thread"] [data-part="action-indicator"]')?.hidden === true`), true, 'mobile thread topbar indicator cleared');
    await ev(`window.__impWorkbench.closeThread()`);

    // 3. Tasks @ 443x862 (incl. soft-KB inset) & 375x812: #waiting:me + #priority:1 + #ui, apply & Clear dismiss.
    await setVp(443, 862, 2, true);
    await ev(`window.__impWorkbench.navigateView('tasks', { tab: 'global', status: 'all', q: '' })`);
    await waitFor(`Boolean(document.querySelector('#pane-tasks article[data-task-id="task-tag-1"]'))`, 'tagged task rendered');
    await clickSel('#pane-topbar [data-action="toggle-task-filter"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open]'))`, 'tasks search open');
    await setSearchQuery('#waiting:me #priority:1 ');
    await waitFor(`document.querySelectorAll('#imp-wb-page-search [role="option"]').length === 1 && document.querySelector('#imp-wb-page-search [data-item-id="item:task-tag-1"]')`, 'tasks narrowed by #waiting:me #priority:1');
    await assertApplyGeometry('tasks-tags-443', true);
    await shot('tasks_tags_443x862.png');
    await ev(`document.documentElement.style.setProperty('--imp-inset-kb', '320px'); document.querySelector('#shell').measure(); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
    await assertApplyGeometry('tasks-tags-443-kb', true, 862 - 320);
    await shot('tasks_tags_443x862_kb.png');
    await ev(`document.documentElement.style.removeProperty('--imp-inset-kb');`);
    await setVp(375, 812, 2, true);
    await assertApplyGeometry('tasks-tags-375', true);
    await shot('tasks_tags_375x812.png');
    await clickSel('#imp-wb-page-search [data-part="apply-filter"]');
    await waitFor(`!document.querySelector('#imp-wb-page-search') && new URLSearchParams(location.search).get('q') === '#waiting:me #priority:1'`, 'tasks filter applied');
    await waitFor(`document.querySelectorAll('#pane-tasks article[data-task-id]').length === 1`, 'tasks board filtered');
    assert.equal(await ev<boolean>(`Boolean(document.querySelector('.imp-tasks-filter-bar')?.hidden)`), true, 'tasks filter bar stays hidden');
    await clickSel('#pane-topbar [data-action="toggle-task-filter"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search [data-action="clear-page-filters"]'))`, 'tasks Clear chip visible');
    await clickClearChip();
    await waitFor(`!document.querySelector('#imp-wb-page-search') && !new URLSearchParams(location.search).get('q')`, 'tasks Clear dismissed');
    assert.equal(await ev<boolean>(`Boolean(document.querySelector('.imp-tasks-filter-bar')?.hidden)`), true, 'tasks filter bar stays hidden after Clear');

    // 4. Agents @ 443x862: #attention #rust autocomplete, no secret/chat leak, apply & Clear dismiss.
    // Note: test 1 scrolled the virtualized roster down to omega-offscreen, so rust-blocked starts off-screen at index 0.
    await setVp(443, 862, 2, true);
    await ev(`window.__impWorkbench.navigateView('agents')`);
    await waitFor(`Boolean(document.querySelector('#pane-topbar [data-action="toggle-agent-filter"]') && (document.querySelector('.swarm-agents-list')?.items ?? []).some((r) => r.nodeId === 'agent:rust-blocked'))`, 'blocked agent in roster');
    await clickSel('#pane-topbar [data-action="toggle-agent-filter"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search[open]'))`, 'agents search open');
    await setSearchQuery('#');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search [data-tag-option]'))`, 'agent tag options visible');
    const agentTagScan = await collectAllTagOptions();
    const agentTags = agentTagScan.tags;
    assert.equal(agentTagScan.hasCmd, false, 'zero global commands leaked on agents');
    assert.equal(agentTags.includes('attention') && agentTags.includes('rust') && agentTags.includes('idle'), true, `agent tags: ${JSON.stringify(agentTags)}`);
    assert.equal(agentTags.includes('secret:agentkey') || agentTags.includes('unread'), false, 'no secret or chat #unread leak on agents');
    await setSearchQuery('#attention #rust ');
    await waitFor(`document.querySelectorAll('#imp-wb-page-search [role="option"]').length === 1`, 'agents narrowed to rust-blocked');
    await assertApplyGeometry('agents-tags-443', true);
    await shot('agents_tags_443x862.png');
    await clickSel('#imp-wb-page-search [data-part="apply-filter"]');
    await waitFor(`!document.querySelector('#imp-wb-page-search') && new URLSearchParams(location.search).get('q') === '#attention #rust'`, 'agents filter applied');
    await waitFor(`(document.querySelector('.swarm-agents-list')?.items?.length ?? 0) === 1`, 'agents roster filtered');
    assert.equal(await ev<boolean>(`Boolean(document.querySelector('.swarm-agents-tools')?.hidden)`), true, 'agents filter bar stays hidden');
    await clickSel('#pane-topbar [data-action="toggle-agent-filter"]');
    await waitFor(`Boolean(document.querySelector('#imp-wb-page-search [data-action="clear-page-filters"]'))`, 'agents Clear chip visible');
    await assertOverlayGeometry('agents-reopen-443', true);
    await shot('agents_reopen_443x862.png');
    await clickClearChip();
    await waitFor(`!document.querySelector('#imp-wb-page-search') && !new URLSearchParams(location.search).get('q')`, 'agents Clear dismissed');
    assert.equal(await ev<boolean>(`Boolean(document.querySelector('.swarm-agents-tools')?.hidden)`), true, 'agents filter bar stays hidden after Clear');

    assert.deepEqual(errors, [], `unexpected browser/HTTP errors: ${errors.join('; ')}`);
  });
});
