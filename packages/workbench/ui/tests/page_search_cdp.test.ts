// Real-server CDP regression test for unified omnibox `?` page-scoped search
// across Settings, Agents (virtualized <imp-list>), Tasks (collapsed <details> + filter
// shortcuts), Chat (virtualized <imp-feed>), Thread, Flywheel, and Quota, plus
// zero per-page search buttons, active-filter strip, [data-imp-preserve-overlays],
// dismissal, and mobile/soft-keyboard/desktop geometry (task-200, task-217, task-222, task-306).

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import { dsCommit, dsPutUserPrefs, dsSampleSettingsSections, dsSeedReply, dsSeedTask } from '../../../../clients/web/tests/direct_store_seed.ts';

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
  const commitBatch = (body: { readonly ops: readonly unknown[] }): Promise<Record<string, unknown>> =>
    dsCommit(baseUrl, body.ops);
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
  const pressKey = async (key: string, code: string, vk: number, text?: string): Promise<void> => {
    await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, ...(text ? { text } : {}) });
    if (text) await cdp.send('Input.dispatchKeyEvent', { type: 'char', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, text });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk });
  };
  const OMNI = '#workbench-omnibox';
  const PS = '#workbench-omnibox[data-page-search]';
  const activePill = (scope: string) => `[data-part="active-filters"]:not([hidden]) [data-part="active-filter"][data-scope-id="${scope}"]`;
  const activeEdit = (scope: string) => `[data-part="active-filters"]:not([hidden]) [data-action="edit-active-filter"][data-scope-id="${scope}"]`;
  const activeClear = (scope: string) => `[data-part="active-filters"]:not([hidden]) [data-action="clear-active-filter"][data-scope-id="${scope}"]`;
  const assertNoSearchButtons = async (tag: string): Promise<void> => {
    const found = await ev<string[]>(`
      const hits = [];
      for (const el of document.querySelectorAll('button, imp-button')) {
        if (el.closest('#workbench-omnibox [data-part="popup"]')) continue;
        const act = el.dataset?.action || '';
        const hasSearchIcon = [...el.querySelectorAll('imp-icon')].some((ic) => (ic.name || ic.getAttribute('name')) === 'search');
        if (hasSearchIcon || ['toggle-chat-filter', 'toggle-agent-filter', 'toggle-task-filter', 'search-thread', 'search-settings'].includes(act)) {
          hits.push(el.tagName + ':' + (act || el.getAttribute('aria-label') || el.className));
        }
      }
      return hits;
    `);
    assert.deepEqual(found, [], `${tag}: unexpected dedicated search button(s)`);
  };
  const openPageSearch = async (expectedView?: string): Promise<void> => {
    await ev(`
      const box = document.querySelector('${OMNI}');
      if (box.hasAttribute('data-page-search')) box.closeModal(false);
    `);
    const hasDraft = await ev<boolean>(`Boolean(document.querySelector('${OMNI}')?.value)`);
    if (hasDraft) {
      await ev(`document.querySelector('${OMNI}').openBrowse('?', '')`);
    } else {
      await clickSel(`${OMNI} [data-part="input"]`);
      await cdp.send('Input.insertText', { text: '?' });
    }
    const viewSel = expectedView ? `[data-search-view="${expectedView}"]` : '';
    await waitFor(`Boolean(document.querySelector('${PS}${viewSel}')?.popupOpen)`, `omnibox ? open${expectedView ? ` (${expectedView})` : ''}`);
  };
  const setSearchQuery = async (q: string): Promise<void> => {
    await ev(`
      const box = document.querySelector('${OMNI}');
      box.openBrowse('?', '');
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
      const p = document.querySelector('${PS} [data-part="popup"]');
      return Boolean(p && p.dataset.state === 'open' && p.getAnimations().length === 0);
    })()`, `${tag}: popup enter transition settled`);
    const g = await ev<{
      vw: number; vh: number; docOv: number; tbBottom: number; safeBottom: number;
      bar: { l: number; r: number; t: number; b: number; h: number };
      pop: { l: number; r: number; t: number; b: number; h: number; ovX: number };
      send: { w: number; h: number };
      minOptH: number; minChipH: number; minChipW: number;
    }>(`
      const box = document.querySelector('${PS}');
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
    assert.ok(g.pop.t >= g.tbBottom - 0.5, `${tag}: popup overlaps topbar (${g.pop.t} < ${g.tbBottom})`);
    assert.ok(g.pop.b <= g.bar.t + 0.5, `${tag}: popup must anchor upward above omnibox bar (${g.pop.b} > ${g.bar.t})`);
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
      '[plugins.flywheel]',
      'enabled = true',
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
    srv = spawn(IMP_BIN, ['serve', 'ui', '--config', cfg, '--state', join(srvTmp, 'data', 'store.db'), '--bind', '127.0.0.1', '--port', String(port), '--no-auth', '--no-hot-reload'], {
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
    await dsPutUserPrefs(baseUrl, { nav_rail: { order: ['chat', 'brief', 'tasks', 'agents', 'quota', 'settings'] } });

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
    await dsSeedReply(baseUrl, { body: 'ZephyrChatSentinel message in main', channel: 'main' });
    await commitBatch({
      ops: [{
        PutNode: {
          id: 'channel:imp::flywheel',
          tags: ['plugin_channel'],
          body: { plugin: 'flywheel', label: 'imp::flywheel', description: 'Flywheel', enabled: true, visible: true, show_in_chat: true },
        },
      }],
    });
    await dsSeedReply(baseUrl, { body: 'FlywheelSecondaryChannel seed', channel: 'imp::flywheel' });
    await dsSeedTask(baseUrl, { title: 'QuartzLiveTask active item', status: 'in_progress' });
    await dsSeedTask(baseUrl, { title: 'AmberDoneTask archived item', status: 'done' });
    const now = Date.now();
    const agentOps = [
      { PutNode: { id: 'agent:alpha-sentinel', tags: ['actor', 'agent', 'role:lead'], body: { name: 'alpha-sentinel', spec: { role: 'lead', model: 'model-alpha' }, meta: { status: 'idle', heartbeat_ms: now } } } },
      ...Array.from({ length: 24 }, (_, i) => {
        const id = `beta-${String(i + 1).padStart(2, '0')}`;
        return { PutNode: { id: `agent:${id}`, tags: ['actor', 'agent', 'role:worker'], body: { name: id, spec: { role: 'worker', model: 'model-beta' }, meta: { status: 'idle', heartbeat_ms: now } } } };
      }),
      { PutNode: { id: 'agent:omega-offscreen', tags: ['actor', 'agent', 'role:reviewer'], body: { name: 'omega-offscreen', spec: { role: 'reviewer', model: 'model-omega' }, meta: { status: 'idle', heartbeat_ms: now } } } },
    ];
    await commitBatch({ ops: agentOps });

    // 1. Settings @ 1440x900: zero search button, ARIA, page-scoped items + preserved cross-page ?, enum match, preserveDom, keyboard jump, [data-imp-preserve-overlays].
    await setVp(1440, 900, 1, false);
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=settings` });
    await waitFor(`Boolean(window.__impWorkbench?.settingsSnapshot.peek() && document.querySelector('#pane-topbar [data-action="view-toml"]'))`, 'settings shell ready');
    await ev(`
      const secs = ${JSON.stringify(dsSampleSettingsSections({ 'ui.theme': 'terminal-one-dark', 'ui.developer_mode': true }))};
      const sig = window.__impWorkbench.settingsSnapshot;
      const norm = (s) => (s && (!Array.isArray(s.sections) || s.sections.length === 0 || (s.sections.length === 1 && s.sections[0]?.id === '__values__'))) ? { ...s, sections: secs } : s;
      if (!sig.__dsPinned) {
        const d = Object.getOwnPropertyDescriptor(sig, 'value');
        Object.defineProperty(sig, 'value', { get: d.get, set: (x) => d.set.call(sig, norm(x)), configurable: true });
        sig.__dsPinned = true;
      }
      sig.value = sig.peek();
    `);
    await waitFor(`Boolean(document.querySelector('[data-disc-key="cat:appearance"]'))`, 'settings ready');
    await assertNoSearchButtons('settings-1440');
    assert.equal(await ev<boolean>(`!document.querySelector('#imp-wb-page-search') && document.querySelectorAll('imp-omnibox').length === 1 && document.querySelector('imp-omnibox') === window.__impWorkbench.omnibox.element`), true);
    assert.deepEqual(
      await ev<string[]>(`[...document.querySelectorAll('#pane-topbar .imp-wb-view-action-btn')].map((b) => b.dataset.viewActionId)`),
      ['view-toml'],
      'settings topbar exposes only [view-toml] (no search button)',
    );

    // Mid-sentence '?' in normal prose never opens the search modal.
    await clickSel(`${OMNI} [data-part="input"]`);
    await cdp.send('Input.insertText', { text: 'Ready to ship?' });
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
    assert.equal(await ev<boolean>(`!document.querySelector('${OMNI}').popupOpen && !document.querySelector('${PS}')`), true, 'mid-sentence ? stays quiet');
    // Opening ? via openBrowse preserves the draft; backspacing ? closes and restores it.
    await ev(`document.querySelector('${OMNI}').openBrowse('?', '')`);
    await waitFor(`Boolean(document.querySelector('${PS}[data-search-view="settings"] [role="option"][data-page-item]'))`, 'settings search open over draft');
    await pressKey('Backspace', 'Backspace', 8);
    await waitFor(`!document.querySelector('${PS}') && document.querySelector('${OMNI}').value === 'Ready to ship?'`, 'backspacing ? restores draft');
    await ev(`document.querySelector('${OMNI}').value = '';`);

    await openPageSearch('settings');
    await waitFor(`Boolean(document.querySelector('${PS} [role="option"][data-page-item]'))`, 'settings search open');
    const aria = await ev<Record<string, unknown>>(`
      const box = document.querySelector('${PS}');
      const inp = box.inputElement;
      const list = box.querySelector('[data-part="list"]');
      const first = box.querySelector('[role="option"]');
      const pageIds = [...box.querySelectorAll('[role="option"][data-page-item]')].map((e) => e.dataset.itemId);
      const act = inp.getAttribute('aria-activedescendant');
      return {
        singleOmnibox: document.querySelectorAll('imp-omnibox').length === 1,
        dockFirst: document.querySelector('imp-omnibox') === window.__impWorkbench.omnibox.element,
        focused: document.activeElement === inp,
        inpRole: inp.getAttribute('role'),
        expanded: inp.getAttribute('aria-expanded'),
        controlsMatch: inp.getAttribute('aria-controls') === list.id,
        listRole: list.getAttribute('role'),
        listLabel: list.getAttribute('aria-label'),
        activeValid: Boolean(act && document.getElementById(act)?.getAttribute('aria-selected') === 'true'),
        filtersHidden: box.querySelector('[data-part="filters"]').hidden,
        hasPageFilters: Boolean(box.querySelector('[data-part="page-filters"]')),
        firstIsPage: Boolean(first?.hasAttribute('data-page-item')),
        allSettings: pageIds.length > 0 && pageIds.every((id) => id.startsWith('setting:') || id.startsWith('settings-')),
      };
    `);
    assert.deepEqual(aria, {
      singleOmnibox: true, dockFirst: true, focused: true, inpRole: 'combobox', expanded: 'true',
      controlsMatch: true, listRole: 'listbox', listLabel: 'Page search results', activeValid: true,
      filtersHidden: false, hasPageFilters: false, firstIsPage: true, allSettings: true,
    });
    await assertOverlayGeometry('settings-1440', false);
    await shot('settings_open_1440x900.png');

    for (const leak of ['ZephyrChatSentinel', 'QuartzLiveTask', 'alpha-sentinel', '/theme']) {
      await setSearchQuery(leak);
      assert.equal(await ev<number>(`document.querySelectorAll('${PS} [role="option"][data-page-item]').length`), 0, `no page-item leakage for ${leak}`);
    }
    // Cross-page ? navigation/command items stay reachable; truly unmatched query shows page empty state.
    await setSearchQuery('/theme');
    assert.ok(await ev<number>(`document.querySelectorAll('${PS} [role="option"]:not([data-page-item])').length`) >= 1, 'cross-page ? command preserved');
    await setSearchQuery('zzzz-no-such-page-item-999');
    await waitFor(`document.querySelector('${PS} [data-part="empty"]')?.textContent !== 'Searching…'`, 'unmatched page search settled');
    assert.deepEqual(await ev<{ count: number; empty: string; emptyVis: boolean }>(`
      const box = document.querySelector('${PS}');
      const em = box.querySelector('[data-part="empty"]');
      return { count: box.querySelectorAll('[role="option"]').length, empty: em.textContent || '', emptyVis: !em.hidden };
    `), { count: 0, empty: 'No matches on this page', emptyVis: true });

    // Typing after '?' matches enum value.
    await setSearchQuery('warm-paper');
    assert.equal(await ev<boolean>(`Boolean(document.querySelector('${PS} [data-item-id="setting:ui.theme"][data-page-item]'))`), true, 'matches enum value warm-paper');

    // Clear (×) button clears transient ?query, dismisses without ghost click, and restores desktop omnibox focus.
    await ev(`
      const box = document.querySelector('${OMNI}');
      const rec = { inputs: [], valueOnClose: null, ghostClicks: 0 };
      window.__psClearRec = rec;
      const onInp = (e) => rec.inputs.push(e.detail?.value);
      const onCls = () => { rec.valueOnClose = box.value; };
      const onGhost = () => { rec.ghostClicks++; };
      box.addEventListener('imp-input', onInp);
      box.addEventListener('imp-close', onCls);
      document.querySelector('#pane-settings')?.addEventListener('click', onGhost, true);
      window.__psClearDrop = () => {
        box.removeEventListener('imp-input', onInp);
        box.removeEventListener('imp-close', onCls);
        document.querySelector('#pane-settings')?.removeEventListener('click', onGhost, true);
      };
    `);
    await clickSel(`${PS} [data-part="send"]`);
    await waitFor(`!document.querySelector('${PS}')`, 'clear button dismisses page search');
    await ev('await new Promise((r) => setTimeout(r, 80));');
    const clearRec = await ev<{ inputs: unknown[]; valueOnClose: unknown; ghostClicks: number; focusedInput: boolean; stillClosed: boolean }>(`
      window.__psClearDrop?.();
      const rec = window.__psClearRec;
      delete window.__psClearRec; delete window.__psClearDrop;
      return {
        ...rec,
        focusedInput: document.activeElement === document.querySelector('${OMNI}')?.inputElement,
        stillClosed: !document.querySelector('${PS}'),
      };
    `);
    assert.deepEqual(clearRec, { inputs: [''], valueOnClose: '', ghostClicks: 0, focusedInput: true, stillClosed: true });

    // Reopening starts at '?'; ArrowDown/ArrowUp move selection.
    await openPageSearch('settings');
    await waitFor(`document.querySelector('${PS}')?.value === '?' && document.querySelectorAll('${PS} [role="option"]').length > 1`, 'reopened search starts empty');
    const firstId = await ev<string>(`document.querySelector('${PS} [role="option"][aria-selected="true"]').dataset.itemId`);
    await pressKey('ArrowDown', 'ArrowDown', 40);
    const secondId = await ev<string>(`document.querySelector('${PS} [role="option"][aria-selected="true"]').dataset.itemId`);
    assert.notEqual(secondId, firstId, 'ArrowDown advances active option');
    await pressKey('ArrowUp', 'ArrowUp', 38);
    assert.equal(await ev<string>(`document.querySelector('${PS} [role="option"][aria-selected="true"]').dataset.itemId`), firstId, 'ArrowUp returns');

    // Reactive preserveDom update on live settingsSnapshot change.
    const preserved = await ev<{ ok: boolean; path: string }>(`
      const box = document.querySelector('${PS}');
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
    assert.equal(await ev<boolean>(`Boolean(document.querySelector('${PS} [data-item-id="setting:${preserved.path}"]'))`), true, 'live updated value indexed');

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
    assert.equal(await ev<boolean>(`Boolean(document.querySelector('${PS}'))`), true, 'page search preserved on Feedback tap');
    await pressKey('Escape', 'Escape', 27);
    await waitFor(`!document.querySelector('#workbench-feedback-dialog')?.open && !document.querySelector('#workbench-feedback-dialog dialog[open]') && !document.querySelector('${OMNI}')?.closest('[inert]')`, 'feedback dialog closed');
    assert.equal(await ev<boolean>(`Boolean(document.querySelector('${PS}'))`), true, 'page search stays open after closing Feedback');
    await pressKey('Escape', 'Escape', 27);
    await waitFor(`!document.querySelector('${PS}') && document.querySelector('${OMNI}')?.value === '' && document.activeElement === document.querySelector('${OMNI}')?.inputElement`, 'Escape closes page search & clears ?');

    // Reopen starts empty; select a deep setting wrapped in a closed <details> via Enter -> expands, clears sticky header, focuses, highlights.
    const deepPath = await ev<string>(`
      for (const k of ['cat:appearance', 'sec:ui']) {
        document.querySelector('[data-disc-key="' + k + '"][aria-expanded="false"]')?.click();
      }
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
    await openPageSearch('settings');
    assert.equal(await ev<string>(`document.querySelector('${PS}').value`), '?', 'query reset on reopen');
    await setSearchQuery(deepPath);
    await pressKey('Enter', 'Enter', 13);
    await waitFor(`!document.querySelector('${PS}') && document.querySelector('${OMNI}')?.value === '' && document.querySelector('#ps-test-details')?.open === true`, 'collapsed setting expanded on Enter');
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

    // Outside click closes; route change closes and clears transient ?query.
    await openPageSearch('settings');
    await clickAt(40, 500);
    await waitFor(`!document.querySelector('${PS}') && document.querySelector('${OMNI}')?.value === ''`, 'outside click closes');

    await openPageSearch('settings');
    await setSearchQuery('density');
    await ev(`window.__impWorkbench.navigateView('agents')`);
    await waitFor(`!document.querySelector('${PS}') && document.querySelector('${OMNI}')?.value === '' && Boolean(document.querySelector('#pane-topbar [data-action="add-agent"]'))`, 'route change closes page search');
    await assertNoSearchButtons('agents-1440');

    // 2. Agents @ 443x862: virtualized off-screen item + pointer selection + zero cross-page page-item leakage + mobile/soft-KB geometry.
    await setVp(443, 862, 2, true);
    await waitFor(`document.querySelectorAll('.swarm-agents-list imp-row').length > 0 && (document.querySelector('.swarm-agents-list')?.items?.length ?? 0) >= 26`, 'agents roster hydrated');
    await assertNoSearchButtons('agents-443');
    await openPageSearch('agents');
    await waitFor(`Boolean(document.querySelector('${PS} [role="option"][data-page-item]'))`, 'agents search open');
    assert.equal(await ev<boolean>(`Boolean(document.querySelector('.swarm-agents-tools')?.hidden)`), true, 'inline agents filter stays hidden');
    await assertOverlayGeometry('agents-443', true);
    assert.equal(
      await ev<string>(`document.querySelector('${PS} [role="option"][data-page-item] .imp-omnibox-option-desc')?.textContent ?? ''`),
      'model-alpha · Idle',
      'agent row description does not duplicate state label',
    );
    await shot('agents_open_443x862.png');

    await setSearchQuery('warm-paper');
    assert.equal(await ev<number>(`document.querySelectorAll('${PS} [role="option"][data-page-item]').length`), 0, 'no settings leak on agents');
    await pressKey('Escape', 'Escape', 27);
    await waitFor(`!document.querySelector('${PS}') && document.querySelector('${OMNI}')?.value === '' && !document.activeElement?.closest?.('imp-omnibox')`, 'agents Escape closes & blurs on mobile');
    await openPageSearch('agents');
    await waitFor(`Boolean(document.querySelector('${PS} [role="option"][data-page-item]'))`, 'agents search reopened');
    await setSearchQuery('omega-offscreen');
    await waitFor(`document.querySelectorAll('${PS} [role="option"][data-page-item]').length === 1 && document.querySelector('${PS} [role="option"][aria-selected="true"]')?.hasAttribute('data-page-item')`, 'off-screen agent indexed first');
    await clickSel(`${PS} [role="option"][data-page-item]`);
    await waitFor(`!document.querySelector('${PS}') && document.querySelector('${OMNI}')?.value === '' && Boolean(document.querySelector('.swarm-agents-list imp-row[data-agent-id="omega-offscreen"][data-imp-search-highlight]'))`, 'off-screen agent jumped & highlighted');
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
    await waitFor(`Boolean(document.querySelector('#pane-topbar [data-action="view-toml"]'))`, 'settings mobile ready');
    await assertNoSearchButtons('settings-443');
    await openPageSearch('settings');
    await waitFor(`Boolean(document.querySelector('${PS} [role="option"][data-page-item]'))`, 'settings mobile open');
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
    await waitFor(`!document.querySelector('${PS}')`, 'settings mobile closed');

    // 3. Tasks @ 443x862: zero search button, omnibox ? surfaces shortcuts, active-filter pill, & jumps to Landed/done row.
    await setVp(443, 862, 2, true);
    await ev(`window.__impWorkbench.navigateView('tasks', { tab: 'pipeline' })`);
    await waitFor(`Boolean(document.querySelector('#pane-topbar [data-action="new-task"]') && document.querySelector('#pane-tasks .tp-item-row[data-task-id]'))`, 'tasks ready');
    await assertNoSearchButtons('tasks-443');
    await openPageSearch('tasks');
    await waitFor(`Boolean(document.querySelector('${PS} [data-part="page-filters"] .imp-wb-page-search-chip'))`, 'tasks search + shortcuts open');
    await assertOverlayGeometry('tasks-443', true);
    await shot('tasks_open_443x862.png');
    await setSearchQuery('ZephyrChatSentinel');
    assert.equal(await ev<number>(`document.querySelectorAll('${PS} [role="option"][data-page-item]').length`), 0, 'no chat page-item leak on tasks');
    await setSearchQuery('QuartzLiveTask');
    await waitFor(`document.querySelectorAll('${PS} [role="option"][data-page-item]').length === 1`, 'live task indexed');

    // Tapping a page-local filter shortcut toggles it and dismisses the popup.
    await clickSel(`${PS} [data-shortcut-id="status:in_progress"]`);
    await waitFor(`!document.querySelector('${PS}') && location.search.includes('status=in_progress')`, 'shortcut toggles filter & closes');

    // Active-filter pill surfaces above omnibox; reopen via pill -> Clear chip clears URL/persisted filter, pill & popup in one tap.
    await waitFor(`Boolean(document.querySelector('${activeEdit('tasks')}'))`, 'tasks active-filter pill visible');
    await clickSel(activeEdit('tasks'));
    await waitFor(`Boolean(document.querySelector('${PS} [data-action="clear-page-filters"]'))`, 'tasks Clear chip visible');
    await setSearchQuery('QuartzLiveTask');
    await ev(`
      const clr = document.querySelector('${PS} [data-action="clear-page-filters"]');
      clr.scrollIntoView({ inline: 'nearest', block: 'nearest' });
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    `);
    await shot('tasks_clear_open_443x862.png');
    await ev(`
      const box = document.querySelector('${OMNI}');
      const rec = { valueOnClose: null, ghostClicks: 0 };
      window.__psChipRec = rec;
      const onCls = () => { rec.valueOnClose = box.value; };
      const onGhost = () => { rec.ghostClicks++; };
      box.addEventListener('imp-close', onCls);
      document.querySelector('#pane-tasks')?.addEventListener('click', onGhost, true);
      window.__psChipDrop = () => {
        box.removeEventListener('imp-close', onCls);
        document.querySelector('#pane-tasks')?.removeEventListener('click', onGhost, true);
      };
    `);
    await clickSel(`${PS} [data-action="clear-page-filters"]`);
    await waitFor(`!document.querySelector('${PS}') && !location.search.includes('status=in_progress') && !document.querySelector('${activePill('tasks')}')`, 'Clear chip resets filter, active pill & dismisses');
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

    // Terminal tasks load under status=done in Pipeline's Landed rows; jump & highlight via Enter.
    await ev(`window.__impWorkbench.navigateView('tasks', { tab: 'pipeline', status: 'done' })`);
    await waitFor(`Boolean(document.querySelector('#pane-tasks .tp-item-row[data-task-id]'))`, 'done tasks loaded');
    await openPageSearch('tasks');
    await waitFor(`Boolean(document.querySelector('${PS} [role="option"][data-page-item]'))`, 'done tasks search open');
    await setSearchQuery('AmberDoneTask');
    await waitFor(`document.querySelectorAll('${PS} [role="option"][data-page-item]').length === 1 && document.querySelector('${PS} [role="option"][aria-selected="true"]')?.hasAttribute('data-page-item')`, 'done task indexed first');
    await pressKey('Enter', 'Enter', 13);
    await waitFor(`!document.querySelector('${PS}') && Boolean(document.querySelector('#pane-tasks .tp-item-row[data-imp-search-highlight]'))`, 'done pipeline task highlighted');

    // 4. Chat @ 1440x900: indexes <imp-feed> first & leaves dock omnibox '/' untouched.
    await setVp(1440, 900, 1, false);
    await ev(`window.__impWorkbench.navigateView('chat')`);
    await waitFor(`document.querySelector('[data-widget="workbench.shell"]')?.dataset.view === 'chat' && (document.querySelector('#pane-chat imp-feed')?.items?.length ?? 0) > 0`, 'chat ready');
    await assertNoSearchButtons('chat-1440');
    await openPageSearch('chat');
    await waitFor(`Boolean(document.querySelector('${PS} [role="option"][data-page-item]'))`, 'chat search open');
    for (const leak of ['warm-paper', 'omega-offscreen', '/theme']) {
      await setSearchQuery(leak);
      assert.equal(await ev<number>(`document.querySelectorAll('${PS} [role="option"][data-page-item]').length`), 0, `no ${leak} page-item leak on chat`);
    }
    // Tab moves focus to omnibox action controls (with :focus-visible outline) instead of activating an option.
    await setSearchQuery('ZephyrChatSentinel');
    await waitFor(`document.querySelectorAll('${PS} [role="option"][data-page-item]').length === 1 && document.querySelector('${PS} [role="option"][aria-selected="true"]')?.hasAttribute('data-page-item')`, 'chat message indexed first');
    await pressKey('Tab', 'Tab', 9);
    const tabFocus = await ev<{ inActions: boolean; outlinePx: number; stillOpen: boolean }>(`
      const ae = document.activeElement;
      const box = document.querySelector('${PS}');
      return {
        inActions: Boolean(ae && box && box.querySelector('[data-part="actions"]')?.contains(ae)),
        outlinePx: ae ? Number.parseFloat(getComputedStyle(ae).outlineWidth) || 0 : 0,
        stillOpen: Boolean(box),
      };
    `);
    assert.ok(tabFocus.inActions && tabFocus.stillOpen && tabFocus.outlinePx >= 2, `Tab focus-visible inside actions: ${JSON.stringify(tabFocus)}`);
    await ev(`document.querySelector('${PS}').inputElement.focus();`);
    await pressKey('Enter', 'Enter', 13);
    await waitFor(`!document.querySelector('${PS}') && document.querySelector('${OMNI}')?.value === '' && Boolean(document.querySelector('#pane-chat [data-imp-search-highlight]'))`, 'chat message highlighted');

    // Dock omnibox retains quiet default & global '/' commands.
    const dockOk = await ev<boolean>(`
      const dock = window.__impWorkbench.omnibox.element;
      const phOk = dock.placeholder === 'Message · ? · > · # · / · @';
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
          overlay: Boolean(document.querySelector('${PS}')),
          docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        };
      `);
      for (const b of st.boxes) assert.ok(!b.open && b.hidden && b.h === 0, `${tag}: docked imp-filter-box visible: ${JSON.stringify(b)}`);
      for (const b of st.bars) assert.ok(b.hidden && b.h === 0, `${tag}: legacy filter bar visible: ${JSON.stringify(b)}`);
      assert.equal(st.overlay, expectOverlay, `${tag}: page-search overlay open=${st.overlay} expected=${expectOverlay}`);
      assert.ok(st.docOv <= 0, `${tag}: doc overflow ${st.docOv}`);
    };
    const mergedBadgeSel = (key: string) => `#pane-topbar [data-filter-key="${key}"][aria-pressed="true"][data-filter-merged="true"]:not([hidden])`;
    const mergedBadgeState = (key: string) => ev<{ merged: boolean; cue: string; text: string; kids: string[]; dupPill: boolean; inBottombar: boolean }>(`
      const b = document.querySelector(${JSON.stringify(mergedBadgeSel(key))});
      const p = b?.querySelector('imp-badge');
      return {
        merged: Boolean(b),
        cue: p ? getComputedStyle(p, '::after').content : 'none',
        text: b?.textContent ?? '',
        kids: p ? [...p.children].map((c) => c.tagName) : [],
        dupPill: Boolean(document.querySelector(${JSON.stringify(activePill('chat'))})),
        inBottombar: Boolean(document.querySelector('#pane-bottombar [data-part="active-filters"]')),
      };
    `);
    const pillState = (scope: string) => ev<{ visible: boolean; expanded: string | null; controls: string | null }>(`
      const btn = document.querySelector(${JSON.stringify(activeEdit(scope))});
      return {
        visible: Boolean(btn && btn.getBoundingClientRect().height > 0),
        expanded: btn?.getAttribute('aria-expanded') ?? null,
        controls: btn?.getAttribute('aria-controls') ?? null,
      };
    `);
    const clickChip = async (sel: string): Promise<void> => {
      await ev(`document.querySelector(${JSON.stringify(sel)})?.scrollIntoView({ inline: 'nearest', block: 'nearest' }); await new Promise((r) => requestAnimationFrame(r));`);
      await clickSel(sel);
    };

    // 5a. Chat @ 443x862: seed unread message -> open search -> tap Unread -> dismiss -> tab/channel/thread round-trip.
    await setVp(443, 862, 2, true);
    const rootMsgId = await ev<string>(`document.querySelector('#pane-chat article[data-message-id]')?.dataset.messageId ?? ''`);
    assert.ok(rootMsgId, 'seeded root chat message id');
    await commitBatch({
      ops: [{
        PutNode: {
          id: 'msg-unread-220',
          tags: ['message', 'channel:main'],
          body: { author: 'agent:alpha-sentinel', text: 'CobaltUnreadReply', reply_to: rootMsgId, thread_id: rootMsgId, channel: 'main', created_at: Date.now() + 5000 },
        },
      }],
    });
    await openPageSearch('chat');
    await waitFor(`document.querySelector('${PS} [data-shortcut-id="unread"] .imp-wb-page-search-chip-count')?.textContent === '1'`, 'chat unread live count in omnibox');
    await assertNoDockedFilterBox('chat-open-before-unread', true);
    await clickChip(`${PS} [data-shortcut-id="unread"]`);
    await waitFor(`!document.querySelector('${PS}') && new URLSearchParams(location.search).get('filter') === 'unread'`, 'unread shortcut applied & overlay dismissed');
    await waitFor(`Boolean(document.querySelector('${mergedBadgeSel('unread')}'))`, 'unread folds into pressed header badge');
    await assertNoDockedFilterBox('chat-after-unread-dismiss');
    assert.deepEqual(await pillState('chat'), { visible: false, expanded: null, controls: null });
    assert.deepEqual(await mergedBadgeState('unread'), { merged: true, cue: '"\u00d7"', text: '1', kids: ['IMP-ICON', 'SPAN'], dupPill: false, inBottombar: false });

    // Switch to Tasks tab and back to Chat (exact owner repro), plus channel switch & viewport checks.
    const navBtn = (slotId: string) => `[data-widget="workbench.nav"] button[data-slot-id="${slotId}"]`;
    await ev(`
      if (!document.querySelector(${JSON.stringify(navBtn('tasks'))})) {
        window.__impWorkbench.nav.move('tasks', 2, { silent: true });
      }
      document.activeElement?.blur?.();
    `);
    await waitFor(`(() => { const r = document.querySelector(${JSON.stringify(navBtn('tasks'))})?.getBoundingClientRect(); return Boolean(r && r.width > 0 && r.height > 0); })()`, 'tasks nav button visible');
    await clickSel(navBtn('tasks'));
    await waitFor(`Boolean(document.querySelector('#pane-topbar [data-action="new-task"]'))`, 'switched to tasks');
    await clickSel(navBtn('chat'));
    await waitFor(`document.querySelector('[data-widget="workbench.shell"]')?.dataset.view === 'chat' && new URLSearchParams(location.search).get('filter') === 'unread'`, 'returned to chat with persisted filter=unread');
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
    await assertNoDockedFilterBox('chat-tab-return-443');
    assert.deepEqual(await pillState('chat'), { visible: false, expanded: null, controls: null });
    assert.equal((await mergedBadgeState('unread')).merged, true, 'merged unread badge restored after tab return');
    assert.equal(await ev<number>(`document.querySelector('#pane-chat imp-feed')?.items?.length ?? 0`), 1, 'unread filter stays applied after tab return');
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

    // Reopen omnibox ? -> shows active Unread + Clear; Escape keeps filter; also verify unmerged pill focus restore in 5d.
    await openPageSearch('chat');
    await waitFor(`Boolean(document.querySelector('${PS} [data-shortcut-id="unread"][aria-pressed="true"][data-active]') && document.querySelector('${PS} [data-action="clear-page-filters"]'))`, 'reopened chat omnibox shows active Unread + Clear');
    await assertNoDockedFilterBox('chat-reopen-443', true);
    await assertOverlayGeometry('chat-unread-reopen-443', true);
    await shot('chat_unread_reopen_443x862.png');
    await pressKey('Escape', 'Escape', 27);
    await waitFor(`!document.querySelector('${PS}')`, 'Escape closes chat search');
    assert.equal(await ev<string | null>(`new URLSearchParams(location.search).get('filter')`), 'unread', 'Escape on overlay preserves active filter');

    // Backspacing '?' also preserves active filter; one-tap Clear in omnibox clears & dismisses.
    await openPageSearch('chat');
    await pressKey('Backspace', 'Backspace', 8);
    await waitFor(`!document.querySelector('${PS}') && new URLSearchParams(location.search).get('filter') === 'unread'`, 'Backspace ? closes & keeps filter');
    await openPageSearch('chat');
    await waitFor(`Boolean(document.querySelector('${PS} [data-action="clear-page-filters"]'))`, 'chat Clear ready');
    await clickChip(`${PS} [data-action="clear-page-filters"]`);
    await waitFor(`!new URLSearchParams(location.search).get('filter') && !document.querySelector('${PS}')`, 'chat filter cleared & overlay dismissed via omnibox');
    await assertNoDockedFilterBox('chat-after-clear-closed');
    assert.deepEqual(await pillState('chat'), { visible: false, expanded: null, controls: null });

    // 5b. Tasks round-trip + ?filter=needs_you + one-tap active-filter pill clear @ 443x862.
    await ev(`window.__impWorkbench.navigateView('tasks', { tab: 'pipeline', status: 'all' })`);
    await waitFor(`Boolean(document.querySelector('#pane-topbar [data-action="new-task"]')) && !new URLSearchParams(location.search).get('status')`, 'tasks reset');
    await openPageSearch('tasks');
    await waitFor(`Boolean(document.querySelector('${PS} [data-shortcut-id="status:in_progress"]'))`, 'tasks omnibox open');
    await clickChip(`${PS} [data-shortcut-id="status:in_progress"]`);
    await waitFor(`!document.querySelector('${PS}') && new URLSearchParams(location.search).get('status') === 'in_progress'`, 'tasks in_progress applied');
    await assertNoDockedFilterBox('tasks-after-shortcut');
    await waitFor(`(() => { const r = document.querySelector(${JSON.stringify(navBtn('agents'))})?.getBoundingClientRect(); return Boolean(r && r.width > 0 && r.height > 0); })()`, 'agents nav button visible');
    await clickSel(navBtn('agents'));
    await waitFor(`Boolean(document.querySelector('#pane-topbar [data-action="add-agent"]'))`, 'switched to agents');
    await clickSel(navBtn('tasks'));
    await waitFor(`Boolean(document.querySelector('#pane-topbar [data-action="new-task"]')) && new URLSearchParams(location.search).get('status') === 'in_progress'`, 'returned to tasks with persisted status');
    await assertNoDockedFilterBox('tasks-tab-return');
    assert.deepEqual(await pillState('tasks'), { visible: true, expanded: 'false', controls: null });
    await clickSel(activeEdit('tasks'));
    await waitFor(`Boolean(document.querySelector('${PS} [data-shortcut-id="status:in_progress"][aria-pressed="true"][data-active]') && document.querySelector('${PS} [data-action="clear-page-filters"]'))`, 'tasks reopen shows active shortcut + Clear');
    await clickChip(`${PS} [data-action="clear-page-filters"]`);
    await waitFor(`!new URLSearchParams(location.search).get('status') && !document.querySelector('${PS}')`, 'tasks filter cleared & overlay dismissed');
    await assertNoDockedFilterBox('tasks-after-clear-closed');
    assert.equal((await pillState('tasks')).visible, false);
    await ev(`window.__impWorkbench.navigateView('tasks', { tab: 'pipeline', filter: 'needs_you' })`);
    await waitFor(`new URLSearchParams(location.search).get('filter') === 'needs_you' && Boolean(document.querySelector('${activeClear('tasks')}'))`, 'tasks needs_you filter pill visible');
    await assertNoDockedFilterBox('tasks-needs-you');
    await clickSel(activeClear('tasks'));
    await waitFor(`!new URLSearchParams(location.search).get('filter') && !document.querySelector('${activePill('tasks')}')`, 'one-tap active-filter pill clears tasks filter');

    // 5c. Agents + Settings round-trip @ 443x862 (active query chip + ?status=attention + Clear, zero docked box).
    await ev(`window.__impWorkbench.navigateView('agents', { q: 'alpha-sentinel' })`);
    await waitFor(`Boolean(document.querySelector('#pane-topbar [data-action="add-agent"]')) && (document.querySelector('.swarm-agents-list')?.items?.length ?? 0) === 1`, 'agents filtered to 1');
    await assertNoDockedFilterBox('agents-filtered');
    assert.deepEqual(await pillState('agents'), { visible: true, expanded: 'false', controls: null });
    await ev(`window.__impWorkbench.navigateView('settings', { modified: '1' })`);
    await waitFor(`Boolean(document.querySelector('#pane-topbar [data-action="view-toml"]')) && new URLSearchParams(location.search).get('modified') === '1' && Boolean(document.querySelector('${activePill('settings')}'))`, 'settings modified=1 pill visible');
    await assertNoDockedFilterBox('settings-modified');
    await clickSel(navBtn('agents'));
    await waitFor(`Boolean(document.querySelector('#pane-topbar [data-action="add-agent"]')) && new URLSearchParams(location.search).get('q') === 'alpha-sentinel'`, 'returned to agents with persisted q');
    await assertNoDockedFilterBox('agents-tab-return');
    assert.deepEqual(await pillState('agents'), { visible: true, expanded: 'false', controls: null });
    await clickSel(activeEdit('agents'));
    await waitFor(`document.querySelector('${PS} [data-part="page-filter-query"] .imp-wb-page-search-query-label')?.textContent === 'alpha-sentinel'`, 'agents reopen shows active query chip');
    await assertOverlayGeometry('agents-query-443', true);
    await shot('agents_query_443x862.png');
    await clickChip(`${PS} [data-action="clear-page-filters"]`);
    await waitFor(`!new URLSearchParams(location.search).get('q') && !document.querySelector('${PS}') && (document.querySelector('.swarm-agents-list')?.items?.length ?? 0) >= 26`, 'agents query cleared & overlay dismissed');
    await assertNoDockedFilterBox('agents-after-clear-closed');
    assert.deepEqual(await pillState('agents'), { visible: false, expanded: null, controls: null });
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=agents&status=attention` });
    await waitFor(`Boolean(document.querySelector('.swarm-agents-tools')?.hidden) && document.querySelector('.swarm-agents-search')?.value === 'status:attention' && Boolean(document.querySelector('${activeEdit('agents')}')) && !document.querySelector('#pane-topbar [data-part="view-tabs"]')`, 'agents ?status=attention deep link');
    await assertNoDockedFilterBox('agents-deeplink-attention');
    await clickSel(activeEdit('agents'));
    await waitFor(`document.querySelector('${PS} [data-part="page-filter-query"] .imp-wb-page-search-query-label')?.textContent === 'status:attention'`, 'agents status:attention chip');
    await ev(`document.querySelector('${PS} [data-action="clear-page-filters"]').click()`);
    await waitFor(`!location.search.includes('status=') && !location.search.includes('q=') && document.querySelector('.swarm-agents-search')?.value === '' && !document.querySelector('${PS}') && !document.querySelector('${activePill('agents')}')`, 'agents status:attention cleared & dismissed');
    await assertNoDockedFilterBox('agents-attention-cleared');
    if (await ev<boolean>(`return Boolean(document.querySelector(${JSON.stringify(navBtn('settings'))}));`)) {
      await clickSel(navBtn('settings'));
    } else {
      await clickSel('#imp-wb-nav-customize');
      await waitFor(`Boolean(document.querySelector('imp-sheet[data-part="nav-more-overlay"][open][data-state="open"]'))`, 'More sheet open for settings');
      await clickSel('[data-part="nav-more-overlay"] [data-nav-overflow-id="settings"]');
    }
    await waitFor(`Boolean(document.querySelector('#pane-topbar [data-action="view-toml"]')) && new URLSearchParams(location.search).get('modified') === '1' && Boolean(document.querySelector('${activePill('settings')}'))`, 'settings round-trip preserves modified=1');
    await assertNoDockedFilterBox('settings-tab-return');

    // 5d. Cold deep-link /?filter=unread (plus reload) and combined ?filter=unread&q= query-chip removal.
    await cdp.send('Page.navigate', { url: `${baseUrl}/?filter=unread` });
    await waitFor(`Boolean(window.__impWorkbench && document.querySelector('#pane-chat imp-filter-box')) && new URLSearchParams(location.search).get('filter') === 'unread'`, 'cold deep-link /?filter=unread ready');
    await waitFor(`Boolean(document.querySelector('${mergedBadgeSel('unread')}'))`, 'deep-link merged unread badge visible');
    await assertNoDockedFilterBox('chat-deeplink-unread');
    assert.deepEqual(await pillState('chat'), { visible: false, expanded: null, controls: null });
    await ev(`window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: ${JSON.stringify(rootMsgId)} })`);
    await waitFor(`new URLSearchParams(location.search).get('thread') === ${JSON.stringify(rootMsgId)} && Boolean(document.querySelector('#pane-chat-detail .swarm-thread[data-open="true"]'))`, 'mobile thread opened');
    await ev(`window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: '' })`);
    await waitFor(`!new URLSearchParams(location.search).get('thread') && !document.querySelector('#pane-chat-detail .swarm-thread[data-open="true"]') && new URLSearchParams(location.search).get('filter') === 'unread' && document.querySelector('${mergedBadgeSel('unread')}')?.textContent === '0'`, 'returned from mobile thread with merged 0-count unread badge');
    await ev(`await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
    await assertNoDockedFilterBox('chat-thread-return');
    await waitFor(`document.querySelector('${mergedBadgeSel('unread')}')?.textContent === '0'`, '0-count pressed unread badge settled');
    assert.equal((await mergedBadgeState('unread')).text, '0', '0-count pressed unread badge stays merged');
    await ev(`window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'chat', filter: 'unread', q: 'Zephyr' })`);
    await waitFor(`document.querySelector('#pane-chat imp-filter-box')?.value === 'Zephyr' && Boolean(document.querySelector('${activeEdit('chat')}'))`, 'combined filter+q synced & unmerged');
    await ev(`await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
    await assertNoDockedFilterBox('chat-combined-filter-q');
    assert.equal((await mergedBadgeState('unread')).merged, false, 'combined filter+q unmerges unread badge');
    await clickSel(activeEdit('chat'));
    await waitFor(`document.querySelector('${PS} [data-part="page-filter-query"] .imp-wb-page-search-query-label')?.textContent === 'Zephyr'`, 'chat query chip visible');
    assert.deepEqual(await pillState('chat'), { visible: true, expanded: 'true', controls: 'workbench-omnibox' });
    await pressKey('Escape', 'Escape', 27);
    await waitFor(`!document.querySelector('${PS}') && document.activeElement === document.querySelector('${activeEdit('chat')}')`, 'Escape closes chat search & restores pill focus');
    await clickSel(activeEdit('chat'));
    await waitFor(`document.querySelector('${PS} [data-part="page-filter-query"] .imp-wb-page-search-query-label')?.textContent === 'Zephyr'`, 'chat query chip reopened');
    await clickChip(`${PS} [data-action="clear-page-query"]`);
    await waitFor(`!new URLSearchParams(location.search).get('q') && new URLSearchParams(location.search).get('filter') === 'unread' && !document.querySelector('${PS} [data-part="page-filter-query"]') && Boolean(document.querySelector('${mergedBadgeSel('unread')}'))`, 'query chip clears q, preserves & re-merges filter=unread');
    await assertNoDockedFilterBox('chat-after-query-chip-clear', true);
    await pressKey('Escape', 'Escape', 27);
    await waitFor(`!document.querySelector('${PS}')`, 'chat overlay closed');
    // Filtered empty-state Clear button stays functional after reading the lone unread thread.
    await waitFor(`Boolean(document.querySelector('#pane-chat imp-state-card:not([hidden]) imp-button:not([hidden])'))`, 'chat filtered empty-state Clear visible');
    await clickSel('#pane-chat imp-state-card:not([hidden]) imp-button:not([hidden])');
    await waitFor(`!new URLSearchParams(location.search).get('filter') && !document.querySelector('${activePill('chat')}') && !document.querySelector('${mergedBadgeSel('unread')}')`, 'empty-state Clear resets filter & merged badge');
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
      { PutEdge: { src: id, kind: 'replies_to', dst: `node:${rootId}` } },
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
    await commitBatch({ ops });

    // 1. Desktop split @ 1440x900: zero search buttons; omnibox ? defaults to targeted thread with [Thread]/[Chat] scope chips.
    await setVp(1440, 900, 1, false);
    await ev(`window.__impWorkbench.navigateView('chat', { thread: 'msg-th-a-root' })`);
    await waitFor(
      `Boolean(document.querySelector('#pane-chat-detail .swarm-thread[data-open="true"]') && !document.querySelector('#pane-chat-detail imp-feed')?.hidden && (document.querySelector('#pane-chat-detail imp-feed')?.items?.length ?? 0) >= 30)`,
      'desktop thread A ready',
    );
    await assertNoSearchButtons('thread-1440');
    await ev(`document.querySelector('#pane-chat-detail imp-feed').jumpToLatest();`);
    await waitFor(`Boolean(document.querySelector('#pane-chat-detail article[data-message-id="msg-th-a-tail"]'))`, 'desktop thread A scrolled to tail');

    // Switch to Chat scope chip inside split view -> indexes main feed strictly without thread replies.
    await openPageSearch('thread');
    await clickSel(`${PS} [data-part="page-search-scope"][data-scope-id="chat"]`);
    await waitFor(`Boolean(document.querySelector('${PS}[data-search-view="chat"] [role="option"][data-page-item]'))`, 'desktop channel scope open');
    await setSearchQuery('ZephyrChatSentinel');
    assert.equal(await ev<number>(`document.querySelectorAll('${PS} [role="option"][data-page-item]').length`), 1, 'channel search indexes main feed');
    for (const leak of ['TailAlphaSentinel', 'OtherThreadBetaSentinel']) {
      await setSearchQuery(leak);
      assert.equal(await ev<number>(`document.querySelectorAll('${PS} [role="option"][data-page-item]').length`), 0, `channel search excludes ${leak}`);
    }
    await pressKey('Escape', 'Escape', 27);
    await waitFor(`!document.querySelector('${PS}') && window.__impWorkbench.params.peek().thread === 'msg-th-a-root'`, 'Escape closes channel search without closing thread');

    // Reopen omnibox ? -> targets open thread automatically (omnibox targetKind === 'thread').
    await openPageSearch('thread');
    await waitFor(`Boolean(document.querySelector('${PS}[data-search-view="thread"] [role="option"][data-page-item]'))`, 'desktop thread search open');
    await assertOverlayGeometry('thread-1440', false);
    const deskState = await ev<Record<string, unknown>>(`
      const box = document.querySelector('${PS}');
      const bar = box.querySelector('[data-part="bar"]').getBoundingClientRect();
      const pop = box.querySelector('[data-part="popup"]').getBoundingClientRect();
      const inp = box.inputElement;
      const list = box.querySelector('[data-part="list"]');
      const pageIds = [...box.querySelectorAll('[role="option"][data-page-item]')].map((e) => e.dataset.itemId || '');
      const scopes = [...box.querySelectorAll('[data-part="page-search-scope"]')].map((b) => b.dataset.scopeId + ':' + b.getAttribute('aria-pressed'));
      return {
        focused: document.activeElement === inp,
        inpRole: inp.getAttribute('role'),
        listRole: list.getAttribute('role'),
        controlsMatch: inp.getAttribute('aria-controls') === list.id,
        scopes,
        hasChannelShortcuts: box.querySelectorAll('[data-shortcut-id]').length > 0,
        aboveBar: pop.bottom <= bar.top + 0.5,
        allThread: pageIds.length > 0 && pageIds.every((id) => id.startsWith('thread:msg-th-a-')),
        dockTarget: document.querySelector('[data-widget="workbench.omnibox"]')?.dataset.targetKind ?? '',
      };
    `);
    assert.deepEqual(deskState, {
      focused: true,
      inpRole: 'combobox',
      listRole: 'listbox',
      controlsMatch: true,
      scopes: ['thread:true', 'chat:false'],
      hasChannelShortcuts: false,
      aboveBar: true,
      allThread: true,
      dockTarget: 'thread',
    });
    await shot('thread_open_1440x900.png');

    // Strict active-thread-only page-item indexing: zero leakage from main feed, sibling thread, other views, or global commands.
    for (const leak of ['ZephyrChatSentinel', 'RootBetaSentinel', 'OtherThreadBetaSentinel', 'QuartzLiveTask', 'warm-paper', 'omega-offscreen', '/theme']) {
      await setSearchQuery(leak);
      assert.equal(await ev<number>(`document.querySelectorAll('${PS} [role="option"][data-page-item]').length`), 0, `no ${leak} page-item leak in thread A search`);
    }
    await setSearchQuery('zzzz-no-thread-match-999');
    assert.deepEqual(await ev<{ count: number; empty: string }>(`
      const box = document.querySelector('${PS}');
      return { count: box.querySelectorAll('[role="option"]').length, empty: box.querySelector('[data-part="empty"]')?.textContent ?? '' };
    `), { count: 0, empty: 'No matches in this thread' });

    // Matches root, author, attachment name/mime, and code identifier (including off-screen replies).
    await setSearchQuery('RootAlphaSentinel');
    assert.deepEqual(await ev<string[]>(`[...document.querySelectorAll('${PS} [role="option"][data-page-item]')].map((e) => e.dataset.itemId)`), ['thread:msg-th-a-root']);
    await setSearchQuery('lyra-scribe');
    assert.deepEqual(await ev<string[]>(`[...document.querySelectorAll('${PS} [role="option"][data-page-item]')].map((e) => e.dataset.itemId)`), ['thread:msg-th-a-r02', 'thread:msg-th-a-r01']);
    await setSearchQuery('telemetry-trace.json');
    assert.deepEqual(await ev<string[]>(`[...document.querySelectorAll('${PS} [role="option"][data-page-item]')].map((e) => e.dataset.itemId)`), ['thread:msg-th-a-att']);
    await setSearchQuery('application/json');
    assert.deepEqual(await ev<string[]>(`[...document.querySelectorAll('${PS} [role="option"][data-page-item]')].map((e) => e.dataset.itemId)`), ['thread:msg-th-a-att']);

    // Verify target reply is off-screen, then jump via ArrowDown/ArrowUp/ArrowDown + Enter.
    const r01Offscreen = await ev<boolean>(`
      const el = document.querySelector('#pane-chat-detail article[data-message-id="msg-th-a-r01"]');
      const hdr = document.querySelector('#pane-chat-detail .swarm-thread-header').getBoundingClientRect();
      return !el || el.getBoundingClientRect().bottom < hdr.bottom;
    `);
    assert.equal(r01Offscreen, true, 'msg-th-a-r01 starts off-screen above thread viewport');
    await setSearchQuery('fn_indigo_42');
    await waitFor(`document.querySelectorAll('${PS} [role="option"][data-page-item]').length === 2`, 'two code-identifier matches');
    const firstMatch = await ev<string>(`document.querySelector('${PS} [role="option"][aria-selected="true"]').dataset.itemId`);
    await pressKey('ArrowDown', 'ArrowDown', 40);
    const secondMatch = await ev<string>(`document.querySelector('${PS} [role="option"][aria-selected="true"]').dataset.itemId`);
    assert.notEqual(secondMatch, firstMatch, 'ArrowDown moves selection');
    await pressKey('ArrowUp', 'ArrowUp', 38);
    assert.equal(await ev<string>(`document.querySelector('${PS} [role="option"][aria-selected="true"]').dataset.itemId`), firstMatch, 'ArrowUp restores selection');
    if (firstMatch !== 'thread:msg-th-a-r01') await pressKey('ArrowDown', 'ArrowDown', 40);
    await pressKey('Enter', 'Enter', 13);
    await waitFor(`(() => {
      if (document.querySelector('${PS}')) return false;
      const el = document.querySelector('#pane-chat-detail article[data-message-id="msg-th-a-r01"][data-imp-search-highlight]');
      if (!el) return false;
      const r = el.getBoundingClientRect();
      const hdr = document.querySelector('#pane-chat-detail .swarm-thread-header').getBoundingClientRect();
      const bot = document.querySelector('#pane-bottombar').getBoundingClientRect();
      return r.top >= hdr.bottom - 1 && r.bottom <= bot.top + 1 && el.contains(document.activeElement);
    })()`, 'off-screen reply scrolled with clearance, focused, and highlighted');

    // Pointer click on a collapsed audit-cluster reply expands the cluster and highlights the matched row.
    await openPageSearch('thread');
    await setSearchQuery('AuditClusterHiddenOne');
    await waitFor(`document.querySelectorAll('${PS} [role="option"][data-page-item]').length === 1`, 'collapsed audit reply indexed');
    await clickSel(`${PS} [role="option"][data-page-item]`);
    await waitFor(`(() => {
      if (document.querySelector('${PS}')) return false;
      const cl = document.querySelector('#pane-chat-detail .swarm-audit-cluster[aria-expanded="true"]');
      const row = document.querySelector('#pane-chat-detail [data-message-id="msg-th-a-aud1"][data-imp-search-highlight]');
      return Boolean(cl && row && row.contains(document.activeElement));
    })()`, 'collapsed audit cluster expanded, focused, and highlighted');

    // Live reply arrival updates results reactively while preserving existing option DOM nodes (preserveDom).
    await openPageSearch('thread');
    await waitFor(`Boolean(document.querySelector('${PS} [data-item-id="thread:msg-th-a-tail"]'))`, 'reopen for live reply');
    await ev(`
      const row = document.querySelector('${PS} [data-item-id="thread:msg-th-a-tail"]');
      window.__psTailRow = row;
      window.__psTailChild = row?.firstElementChild;
    `);
    await commitBatch({
      ops: mkReply('msg-th-a-live', 'msg-th-a-root', 'agent:lyra-scribe', 'LiveThreadPulse streamed in', base + 80_000),
    });
    await waitFor(`Boolean(document.querySelector('${PS} [data-item-id="thread:msg-th-a-live"]'))`, 'live reply appears reactively');
    const livePreserved = await ev<boolean>(`
      const row = document.querySelector('${PS} [data-item-id="thread:msg-th-a-tail"]');
      const ok = Boolean(row && row === window.__psTailRow && row.firstElementChild === window.__psTailChild);
      delete window.__psTailRow;
      delete window.__psTailChild;
      return ok;
    `);
    assert.equal(livePreserved, true, 'existing thread search option row & child preserved on live reply');

    // [data-imp-preserve-overlays] (Feedback) + Escape closes thread search without closing thread.
    await clickSel('#imp-wb-feedback-btn');
    await waitFor(`Boolean(document.querySelector('#workbench-feedback-dialog')?.open)`, 'feedback opened over thread search');
    assert.equal(await ev<boolean>(`Boolean(document.querySelector('${PS}[data-search-view="thread"]'))`), true, 'thread search preserved on Feedback');
    await pressKey('Escape', 'Escape', 27);
    await waitFor(`!document.querySelector('#workbench-feedback-dialog')?.open && !document.querySelector('#workbench-feedback-dialog dialog[open]') && !document.querySelector('${OMNI}')?.closest('[inert]')`, 'feedback closed');
    assert.equal(await ev<boolean>(`Boolean(document.querySelector('${PS}[data-search-view="thread"]'))`), true, 'thread search stays open');
    await pressKey('Escape', 'Escape', 27);
    await waitFor(
      `!document.querySelector('${PS}') && window.__impWorkbench.params.peek().thread === 'msg-th-a-root' && document.querySelector('${OMNI}')?.value === ''`,
      'Escape closes thread search and keeps thread open',
    );

    // Outside click on channel feed closes; thread switch & close dismiss without clobbering separate thread draft.
    await clickSel(`${OMNI} [data-part="input"]`);
    await cdp.send('Input.insertText', { text: 'thread-a-draft' });
    await openPageSearch('thread');
    const feedOutsidePt = await ev<{ x: number; y: number } | null>(`
      const feed = document.querySelector('#pane-chat imp-feed');
      if (!feed) return null;
      const fr = feed.getBoundingClientRect();
      const pop = document.querySelector('${PS} [data-part="popup"]')?.getBoundingClientRect();
      const bot = document.querySelector('#pane-bottombar')?.getBoundingClientRect();
      const lastBottom = [...feed.querySelectorAll('article')].reduce(
        (max, el) => Math.max(max, el.getBoundingClientRect().bottom),
        fr.top,
      );
      const maxX = pop && pop.left > fr.left + 16 ? Math.min(fr.right, pop.left) : fr.right;
      const maxY = bot ? Math.min(fr.bottom, bot.top) : fr.bottom;
      const x = Math.round(fr.left + Math.min(40, (maxX - fr.left) / 2));
      const y = Math.round(lastBottom + (maxY - lastBottom) / 2);
      if (x <= fr.left || x >= maxX || y <= lastBottom || y >= maxY) return null;
      const hit = document.elementFromPoint(x, y);
      if (!hit || !feed.contains(hit) || hit.closest('article, button, imp-button, a, input, [role="button"], [data-imp-preserve-overlays], ${OMNI}')) return null;
      return { x, y };
    `);
    assert.ok(feedOutsidePt, 'found empty non-interactive point in #pane-chat imp-feed outside search popup');
    await clickAt(feedOutsidePt.x, feedOutsidePt.y);
    await waitFor(`!document.querySelector('${PS}') && document.querySelector('${OMNI}')?.value === 'thread-a-draft'`, 'outside click dismisses thread search & keeps draft');

    await openPageSearch('thread');
    await ev(`window.__impWorkbench.navigateView('chat', { thread: 'msg-th-b-root' })`);
    await waitFor(`!document.querySelector('${PS}') && Boolean(document.querySelector('#pane-chat-detail article[data-message-id="msg-th-b-r1"]'))`, 'switching thread dismisses page search');
    assert.equal(await ev<string>(`document.querySelector('${OMNI}').value`), '', 'thread B draft stays empty');
    await openPageSearch('thread');
    await waitFor(`Boolean(document.querySelector('${PS}[data-search-view="thread"] [data-item-id="thread:msg-th-b-r1"]'))`, 'thread B search indexes thread B');
    await setSearchQuery('TailAlphaSentinel');
    assert.equal(await ev<number>(`document.querySelectorAll('${PS} [role="option"][data-page-item]').length`), 0, 'no thread A page-item leak in thread B');
    await ev(`window.__impWorkbench.closeThread()`);
    await waitFor(`!document.querySelector('${PS}') && !window.__impWorkbench.params.peek().thread`, 'closing thread dismisses page search');

    // 2. Mobile/compact @ 443x862 (with soft-keyboard inset) & 375x812 + active channel filter (zero filter-chip leak).
    await setVp(443, 862, 2, true);
    await ev(`window.__impWorkbench.navigateView('chat', { thread: 'msg-th-a-root', filter: 'unread' })`);
    await waitFor(
      `Boolean(document.querySelector('#pane-chat-detail .swarm-thread[data-open="true"]') && !document.querySelector('#pane-chat-detail imp-feed')?.hidden && (document.querySelector('#pane-chat-detail imp-feed')?.items?.length ?? 0) >= 30)`,
      'mobile thread A ready',
    );
    assert.equal(await ev<string>(`document.querySelector('${OMNI}').value`), 'thread-a-draft', 'thread A draft preserved across search & thread switch');
    await assertNoSearchButtons('thread-443');
    await ev(`document.querySelector('#pane-chat-detail imp-feed').jumpToLatest();`);
    await waitFor(`Boolean(document.querySelector('#pane-chat-detail article[data-message-id="msg-th-a-live"]'))`, 'mobile thread A scrolled to live reply');
    const mobChrome = await ev<{ hdrHidden: boolean; actionIds: string[]; tbOv: number }>(`
      const hdr = document.querySelector('#pane-chat-detail .swarm-thread-header');
      const tb = document.querySelector('#pane-topbar');
      return {
        hdrHidden: Boolean(hdr?.hidden || hdr?.getBoundingClientRect().height === 0),
        actionIds: [...document.querySelectorAll('#pane-topbar .imp-wb-view-action-btn')].map((b) => b.dataset.viewActionId || ''),
        tbOv: tb.scrollWidth - tb.clientWidth,
      };
    `);
    assert.equal(mobChrome.hdrHidden, true, 'mobile hides redundant .swarm-thread-header');
    assert.deepEqual(mobChrome.actionIds, [], 'mobile thread exposes zero topbar search buttons');
    assert.ok(mobChrome.tbOv <= 0, `mobile topbar overflow ${mobChrome.tbOv}`);

    await openPageSearch('thread');
    await waitFor(`Boolean(document.querySelector('${PS}[data-search-view="thread"] [role="option"][data-page-item]'))`, 'mobile thread search open');
    assert.equal(await ev<boolean>(`Boolean(document.querySelector('${PS} [data-part="page-filters"]'))`), false, 'no channel filter chips leaked on mobile thread');
    await assertOverlayGeometry('thread-443', true);
    await shot('thread_open_443x862.png');

    await ev(`document.documentElement.style.setProperty('--imp-inset-kb', '320px'); document.querySelector('#shell').measure(); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
    await assertOverlayGeometry('thread-443-kb', true, 862 - 320);
    await ev(`document.documentElement.style.removeProperty('--imp-inset-kb');`);

    await setVp(375, 812, 2, true);
    await assertNoSearchButtons('thread-375');
    await assertOverlayGeometry('thread-375', true);
    for (const leak of ['ZephyrChatSentinel', 'OtherThreadBetaSentinel']) {
      await setSearchQuery(leak);
      assert.equal(await ev<number>(`document.querySelectorAll('${PS} [role="option"][data-page-item]').length`), 0, `mobile thread excludes ${leak}`);
    }
    await setSearchQuery('RootAlphaSentinel');
    await waitFor(`document.querySelectorAll('${PS} [role="option"][data-page-item]').length === 1`, 'mobile root indexed');
    await clickSel(`${PS} [role="option"][data-page-item]`);
    await waitFor(`(() => {
      if (document.querySelector('${PS}')) return false;
      const el = document.querySelector('#pane-chat-detail article[data-message-id="msg-th-a-root"][data-imp-search-highlight]');
      if (!el) return false;
      const r = el.getBoundingClientRect();
      const tb = document.querySelector('#pane-topbar').getBoundingClientRect();
      const bot = document.querySelector('#pane-bottombar').getBoundingClientRect();
      return r.top >= tb.bottom - 1 && r.bottom <= bot.top + 1 && el.contains(document.activeElement);
    })()`, 'mobile root reply jumped with topbar/bottombar clearance, focused, and highlighted');
    assert.equal(await ev<string>(`document.querySelector('${OMNI}').value`), 'thread-a-draft', 'selecting result restores thread draft');

    // View switch dismisses mobile thread search.
    await openPageSearch('thread');
    await ev(`window.__impWorkbench.navigateView('settings')`);
    await waitFor(`!document.querySelector('${PS}')`, 'view switch dismisses thread search');

    // 3. Tablet drawer @ 768x1024: zero pane-header search button; omnibox ? opens thread search cleanly with scope chips.
    await setVp(768, 1024, 2, true);
    await ev(`window.__impWorkbench.navigateView('chat', { thread: 'msg-th-a-root', filter: '' })`);
    await waitFor(`Boolean(document.querySelector('#pane-chat-detail .swarm-thread-header:not([hidden])'))`, '768 drawer thread header ready');
    await assertNoSearchButtons('thread-768');
    await openPageSearch('thread');
    await waitFor(`Boolean(document.querySelector('${PS}[data-search-view="thread"] [role="option"][data-page-item]'))`, '768 drawer thread search open');
    await assertOverlayGeometry('thread-768', true);
    await pressKey('Escape', 'Escape', 27);
    await waitFor(`!document.querySelector('${PS}')`, '768 drawer search closed');

    assert.deepEqual(errors, [], `unexpected browser/HTTP errors: ${errors.join('; ')}`);
  });

  it('supports composable # tag autocomplete, whole-token Backspace, narrow-to-jump, apply-to-page, and Clear dismiss across views (task-222)', async () => {
    const pressModEnter = async (): Promise<void> => {
      await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'Enter', code: 'Enter', modifiers: 2, windowsVirtualKeyCode: 13, nativeVirtualKeyCode: 13 });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Enter', code: 'Enter', modifiers: 2, windowsVirtualKeyCode: 13, nativeVirtualKeyCode: 13 });
    };
    const clickClearChip = async (): Promise<void> => {
      await ev(`document.querySelector('${PS} [data-action="clear-page-filters"]')?.scrollIntoView({ inline: 'nearest', block: 'nearest' })`);
      await clickSel(`${PS} [data-action="clear-page-filters"]`);
    };
    const assertApplyGeometry = async (tag: string, mobile: boolean, maxBottom?: number): Promise<void> => {
      await assertOverlayGeometry(tag, mobile, maxBottom);
      const ab = await ev<{ h: number; vis: boolean; tabNums: boolean }>(`
        const b = document.querySelector('${PS} [data-part="apply-filter"]');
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
    await commitBatch({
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
        { PutEdge: { src: 'msg-tag-r1', kind: 'replies_to', dst: 'node:msg-tag-lit' } },
        {
          PutNode: {
            id: 'msg-tag-r2',
            tags: ['message', 'channel:main', 'docs'],
            body: { author: 'agent:worker2', text: 'ThreadDocsReply plain', channel: 'main', thread_id: 'msg-tag-lit', reply_to: 'msg-tag-lit', created_at: tBase + 20 },
          },
        },
        { PutEdge: { src: 'msg-tag-r2', kind: 'replies_to', dst: 'node:msg-tag-lit' } },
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
    await waitFor(`(document.querySelector('#pane-chat imp-feed')?.items ?? []).some((r) => r.key === 'msg-tag-lit' && (r.message?.replyCount ?? 0) >= 2)`, 'baseline chat msg + replies hydrated');
    // Mark baseline channel + thread replies read via the feed's own mark-read action.
    await ev(`
      const btn = document.querySelector('#pane-chat [data-action="mark-read"]');
      if (!btn) throw new Error('missing mark-read button');
      btn.click();
    `);
    await waitFor(`await (async () => {
      const h = await import('@imp/components/omnibox_helpers.js');
      const it = h.findPageSearch(document.querySelector('#pane-chat'))?.getItems().find((x) => x.id === 'feed:0:msg-tag-lit');
      return Boolean(it && !(it.tags ?? []).includes('unread'));
    })()`, 'baseline msg-tag-lit marked read');
    await ev(`for (const t of document.querySelectorAll('imp-toast')) t.dismiss?.();`);
    await waitFor(`document.querySelectorAll('imp-toast').length === 0`, 'mark-read toast dismissed');

    // Commit unread tagged message (with unread reply so it stays unread while Chat is pinned/scrolled)
    // plus typed waiting:human:tester + attachment + @tester mention while away from Chat.
    // Let markActiveRead's async channel-head probe settle before committing the new unread messages.
    await ev(`await new Promise((r) => setTimeout(r, 300)); window.__impWorkbench.navigateView('settings')`);
    const tUnread = tBase + 1_000;
    await commitBatch({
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
              seq: tUnread,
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
              seq: tUnread + 10,
            },
          },
        },
      ],
    });
    await ev(`window.__impWorkbench.navigateView('chat')`);
    await waitFor(`await (async () => {
      const h = await import('@imp/components/omnibox_helpers.js');
      const it = h.findPageSearch(document.querySelector('#pane-chat'))?.getItems().find((x) => x.id === 'feed:0:msg-tag-emerald');
      return Boolean(it && (it.tags ?? []).includes('unread') && (it.tags ?? []).includes('waiting:me'));
    })()`, 'unread + waiting chat msg hydrated', 10_000);

    // 1. Chat @ 1440x900: `?#` autocomplete, tabular-nums, no secret/cross-page/global leak, `?# ` stays <p>.
    await openPageSearch('chat');
    await setSearchQuery('# ');
    assert.equal(await ev<boolean>(`!document.querySelector('${PS} [data-part="input"] h1')`), true, '# + space must not create h1 in search mode');

    await setSearchQuery('#');
    await waitFor(`Boolean(document.querySelector('${PS} [data-tag="unread"]'))`, '#unread option visible');
    const collectAllTagOptions = async (): Promise<{ tags: string[]; hasCmd: boolean; listH: number; firstMounted: number }> =>
      ev<{ tags: string[]; hasCmd: boolean; listH: number; firstMounted: number }>(`
        const list = document.querySelector('${PS} [data-part="list"]');
        const seen = new Set();
        let hasCmd = false;
        const scan = () => {
          for (const o of document.querySelectorAll('${PS} [data-tag-option]')) seen.add(o.dataset.tag);
          for (const o of document.querySelectorAll('${PS} [role="option"]')) {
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
      const u = document.querySelector('${PS} [data-tag="unread"] .imp-omnibox-cat');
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
    await waitFor(`Boolean(document.querySelector('${PS} [data-tag="unread"]') && document.querySelector('${PS} [data-item-id="feed:0:msg-tag-lit"]'))`, 'plain unread shows tag + literal');
    assert.equal(
      await ev<string>(`document.querySelector('${PS} [role="option"][aria-selected="true"]')?.dataset.itemId ?? ''`),
      'feed:0:msg-tag-lit',
      'literal match stays initially selected on plain unread query',
    );
    assert.equal(await ev<boolean>(`!document.querySelector('${PS} [data-item-id="feed:0:msg-tag-emerald"]')`), true, 'derived unread does not pollute literal text matches');

    // Select `#unread` by keyboard (ArrowUp + Enter), stack `#ui` + `layout`, verify highlight & AND narrowing.
    await pressKey('ArrowUp', 'ArrowUp', 38);
    await pressKey('Enter', 'Enter', 13);
    await waitFor(`document.querySelector('${PS}')?.value === '?#unread '`, '#unread inserted with trailing space');
    await cdp.send('Input.insertText', { text: '#ui' });
    await waitFor(`Boolean(document.querySelector('${PS} [data-tag="ui"]'))`, '#ui completion visible');
    await clickSel(`${PS} [data-tag="ui"]`);
    await waitFor(`document.querySelector('${PS}')?.value === '?#unread #ui '`, '#ui stacked');
    // Whole-token Backspace: first deletes trailing space, second deletes `ui` back to `#`.
    await pressKey('Backspace', 'Backspace', 8);
    assert.equal(await ev<string>(`document.querySelector('${PS}').value`), '?#unread #ui');
    await pressKey('Backspace', 'Backspace', 8);
    assert.equal(await ev<string>(`document.querySelector('${PS}').value`), '?#unread #');
    // Re-stack `#ui` via Tab + `layout`.
    await cdp.send('Input.insertText', { text: 'ui' });
    await waitFor(`document.querySelector('${PS} [role="option"][aria-selected="true"]')?.dataset.tag === 'ui'`, '#ui active');
    await pressKey('Tab', 'Tab', 9);
    await cdp.send('Input.insertText', { text: 'layout' });
    await waitFor(`document.querySelector('${PS}')?.value === '?#unread #ui layout'`, 'composed query ready');
    const composed = await ev<{ ids: string[]; hlSize: number; hasAttr: boolean }>(`
      const box = document.querySelector('${PS}');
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
    await waitFor(`!document.querySelector('${PS}') && Boolean(document.querySelector('#pane-chat [data-key="msg-tag-emerald"] [data-imp-search-highlight], #pane-chat [data-key="msg-tag-emerald"][data-imp-search-highlight]'))`, 'narrow-to-jump highlighted unread msg');

    // Apply `#unread #ui` to Chat via Ctrl+Enter; verify URL, active-filter pill, hidden <imp-filter-box>, live SSE preserveDom, and Clear dismiss.
    await openPageSearch('chat');
    await setSearchQuery('#unread #ui ');
    await pressModEnter();
    await waitFor(`!document.querySelector('${PS}') && document.querySelector('${OMNI}')?.value === '' && new URLSearchParams(location.search).get('q') === '#unread #ui'`, 'chat filter applied to URL');
    await waitFor(`(document.querySelector('#pane-chat imp-feed')?.items ?? []).length === 1 && document.querySelector('#pane-chat imp-feed').items[0].key === 'msg-tag-emerald'`, 'chat feed filtered to #unread #ui');
    assert.deepEqual(await ev<{ barHidden: boolean; fbOpen: boolean; ind: boolean }>(`return {
      barHidden: Boolean(document.querySelector('.swarm-feed-bar')?.hidden),
      fbOpen: Boolean(document.querySelector('#pane-chat imp-filter-box')?.open),
      ind: Boolean(document.querySelector('${activePill('chat')}')),
    };`), { barHidden: true, fbOpen: false, ind: true });

    // Live SSE update while filtered appends matching message and preserves existing row DOM.
    await ev(`window.__psKeepRow = document.querySelector('#pane-chat [data-key="msg-tag-emerald"] :is(article, imp-message)') ?? document.querySelector('#pane-chat [data-key="msg-tag-emerald"]');`);
    await commitBatch({
      ops: [{
        PutNode: {
          id: 'msg-tag-live',
          tags: ['message', 'channel:main', 'ui'],
          body: { author: 'agent:lead', text: 'LiveUnreadUiMsg', channel: 'main', created_at: tBase + 2_000 },
        },
      }],
    });
    await waitFor(`(document.querySelector('#pane-chat imp-feed')?.items ?? []).some((r) => r.key === 'msg-tag-live')`, 'live SSE matching msg enters filtered feed');
    assert.equal(await ev<boolean>(`Boolean(window.__psKeepRow && window.__psKeepRow === (document.querySelector('#pane-chat [data-key="msg-tag-emerald"] :is(article, imp-message)') ?? document.querySelector('#pane-chat [data-key="msg-tag-emerald"]')))`), true, 'existing filtered feed row preserved');

    // Reopen Chat search -> Clear dismisses and keeps legacy filter bar hidden.
    await clickSel(activeEdit('chat'));
    await waitFor(`Boolean(document.querySelector('${PS} [data-action="clear-page-query"]'))`, 'active query chip shown');
    await clickClearChip();
    await waitFor(`!document.querySelector('${PS}') && !new URLSearchParams(location.search).get('q') && !document.querySelector('${activePill('chat')}')`, 'chat Clear cleared URL & dismissed');
    assert.equal(await ev<boolean>(`Boolean(document.querySelector('.swarm-feed-bar')?.hidden)`), true, 'chat filter bar stays hidden after Clear');

    // 2. Thread view (via docked omnibox ? on desktop & mobile): # autocomplete, jump, apply, active-filter pill, Clear dismiss.
    await ev(`window.__impWorkbench.openThread('msg-tag-lit')`);
    await waitFor(`Boolean(document.querySelector('#pane-chat-detail .swarm-thread[data-open="true"]') && !document.querySelector('#pane-chat-detail imp-feed')?.hidden && (document.querySelector('#pane-chat-detail imp-feed')?.items ?? []).some((r) => r.key === 'msg-tag-r1'))`, 'thread replies hydrated');
    await openPageSearch('thread');
    await waitFor(`Boolean(document.querySelector('${PS}[data-search-view="thread"] [role="option"][data-page-item]'))`, 'thread search open');
    await setSearchQuery('#');
    await waitFor(`Boolean(document.querySelector('${PS} [data-tag="perf"]'))`, 'thread #perf visible');
    const threadTagScan = await collectAllTagOptions();
    assert.equal(threadTagScan.hasCmd, false, 'zero global commands leaked in thread');
    for (const want of ['perf', 'docs', 'mention', 'root', 'unread']) {
      assert.equal(threadTagScan.tags.includes(want), true, `thread missing #${want} in ${JSON.stringify(threadTagScan.tags)}`);
    }
    for (const banned of ['bug', 'secret:chatkey', 'rust', 'modified', 'waiting:human:tester']) {
      assert.equal(threadTagScan.tags.includes(banned), false, `thread leaked #${banned}`);
    }
    await setSearchQuery('#perf #mention ');
    await waitFor(`document.querySelectorAll('${PS} [role="option"]').length === 1 && Boolean(document.querySelector('${PS} [data-item-id="thread:msg-tag-r1"]'))`, 'thread narrowed to r1');
    await assertApplyGeometry('thread-tags-1440', false);
    await shot('thread_tags_1440x900.png');
    await pressKey('Enter', 'Enter', 13);
    await waitFor(`!document.querySelector('${PS}') && Boolean(document.querySelector('#pane-chat-detail [data-message-id="msg-tag-r1"][data-imp-search-highlight]'))`, 'thread narrow-to-jump highlighted r1');
    await openPageSearch('thread');
    await setSearchQuery('#perf #mention ');
    await clickSel(`${PS} [data-part="apply-filter"]`);
    await waitFor(`!document.querySelector('${PS}') && document.querySelector('#pane-chat-detail .swarm-thread')?.dataset.filterActive === 'true' && Boolean(document.querySelector('${activePill('thread')}'))`, 'thread filter applied');
    assert.deepEqual(
      await ev<string[]>(`(document.querySelector('#pane-chat-detail imp-feed')?.items ?? []).map((r) => r.key)`),
      ['root:msg-tag-lit', 'divider:msg-tag-lit', 'msg-tag-r1'],
    );
    // Switch to mobile 443x862 to confirm persisted thread filter shows active-filter pill, then Clear & dismiss.
    await setVp(443, 862, 2, true);
    await waitFor(`Boolean(document.querySelector('${activeEdit('thread')}'))`, 'mobile thread active-filter pill visible');
    await clickSel(activeEdit('thread'));
    await waitFor(`Boolean(document.querySelector('${PS} [data-action="clear-page-query"]') && document.querySelector('${PS} [data-action="clear-page-filters"]'))`, 'thread active query + Clear chip shown');
    await clickClearChip();
    await waitFor(`!document.querySelector('${PS}') && (document.querySelector('#pane-chat-detail imp-feed')?.items ?? []).some((r) => r.key === 'msg-tag-r2')`, 'thread Clear restored r2 & dismissed');
    assert.equal(await ev<boolean>(`!document.querySelector('${activePill('thread')}')`), true, 'mobile thread active-filter pill cleared');
    await ev(`window.__impWorkbench.closeThread()`);

    // 3. Tasks @ 443x862 (incl. soft-KB inset) & 375x812: #waiting:me + #priority:1 + #ui, apply & Clear dismiss.
    await setVp(443, 862, 2, true);
    await ev(`window.__impWorkbench.navigateView('tasks', { tab: 'pipeline', status: 'all', q: '' })`);
    await waitFor(`Boolean(document.querySelector('#pane-tasks .tp-item-row[data-task-id="task-tag-1"]'))`, 'tagged task rendered');
    await openPageSearch('tasks');
    await setSearchQuery('#waiting:me #priority:1 ');
    await waitFor(`document.querySelectorAll('${PS} [role="option"]').length === 1 && document.querySelector('${PS} [data-item-id="item:task-tag-1"]')`, 'tasks narrowed by #waiting:me #priority:1');
    await assertApplyGeometry('tasks-tags-443', true);
    await shot('tasks_tags_443x862.png');
    await ev(`document.documentElement.style.setProperty('--imp-inset-kb', '320px'); document.querySelector('#shell').measure(); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
    await assertApplyGeometry('tasks-tags-443-kb', true, 862 - 320);
    await shot('tasks_tags_443x862_kb.png');
    await ev(`document.documentElement.style.removeProperty('--imp-inset-kb');`);
    await setVp(375, 812, 2, true);
    await assertApplyGeometry('tasks-tags-375', true);
    await shot('tasks_tags_375x812.png');
    await clickSel(`${PS} [data-part="apply-filter"]`);
    await waitFor(`!document.querySelector('${PS}') && new URLSearchParams(location.search).get('q') === '#waiting:me #priority:1'`, 'tasks filter applied');
    await waitFor(`document.querySelectorAll('#pane-tasks .tp-item-row[data-task-id]').length === 1`, 'tasks pipeline filtered');
    assert.equal(await ev<boolean>(`Boolean(document.querySelector('.imp-tasks-filter-bar')?.hidden)`), true, 'tasks filter bar stays hidden');
    await clickSel(activeEdit('tasks'));
    await waitFor(`Boolean(document.querySelector('${PS} [data-action="clear-page-filters"]'))`, 'tasks Clear chip visible');
    await clickClearChip();
    await waitFor(`!document.querySelector('${PS}') && !new URLSearchParams(location.search).get('q')`, 'tasks Clear dismissed');
    assert.equal(await ev<boolean>(`Boolean(document.querySelector('.imp-tasks-filter-bar')?.hidden)`), true, 'tasks filter bar stays hidden after Clear');

    // 4. Agents @ 443x862: #attention #rust autocomplete, no secret/chat leak, apply & Clear dismiss.
    // Note: test 1 scrolled the virtualized roster down to omega-offscreen, so rust-blocked starts off-screen at index 0.
    await setVp(443, 862, 2, true);
    await ev(`window.__impWorkbench.navigateView('agents')`);
    await waitFor(`Boolean(document.querySelector('#pane-topbar [data-action="add-agent"]') && (document.querySelector('.swarm-agents-list')?.items ?? []).some((r) => r.nodeId === 'agent:rust-blocked'))`, 'blocked agent in roster');
    await openPageSearch('agents');
    await setSearchQuery('#');
    await waitFor(`Boolean(document.querySelector('${PS} [data-tag-option]'))`, 'agent tag options visible');
    const agentTagScan = await collectAllTagOptions();
    const agentTags = agentTagScan.tags;
    assert.equal(agentTagScan.hasCmd, false, 'zero global commands leaked on agents');
    assert.equal(agentTags.includes('attention') && agentTags.includes('rust') && agentTags.includes('idle'), true, `agent tags: ${JSON.stringify(agentTags)}`);
    assert.equal(agentTags.includes('secret:agentkey') || agentTags.includes('unread'), false, 'no secret or chat #unread leak on agents');
    await setSearchQuery('#attention #rust ');
    await waitFor(`document.querySelectorAll('${PS} [role="option"]').length === 1`, 'agents narrowed to rust-blocked');
    await assertApplyGeometry('agents-tags-443', true);
    await shot('agents_tags_443x862.png');
    await clickSel(`${PS} [data-part="apply-filter"]`);
    await waitFor(`!document.querySelector('${PS}') && new URLSearchParams(location.search).get('q') === '#attention #rust'`, 'agents filter applied');
    await waitFor(`(document.querySelector('.swarm-agents-list')?.items?.length ?? 0) === 1`, 'agents roster filtered');
    assert.equal(await ev<boolean>(`Boolean(document.querySelector('.swarm-agents-tools')?.hidden)`), true, 'agents filter bar stays hidden');
    await clickSel(activeEdit('agents'));
    await waitFor(`Boolean(document.querySelector('${PS} [data-action="clear-page-filters"]'))`, 'agents Clear chip visible');
    await assertOverlayGeometry('agents-reopen-443', true);
    await shot('agents_reopen_443x862.png');
    await clickClearChip();
    await waitFor(`!document.querySelector('${PS}') && !new URLSearchParams(location.search).get('q')`, 'agents Clear dismissed');
    assert.equal(await ev<boolean>(`Boolean(document.querySelector('.swarm-agents-tools')?.hidden)`), true, 'agents filter bar stays hidden after Clear');

    // 5. All-view audit (chat, thread, tasks, agents, flywheel, quota, settings) @ 375x812, 443x862, 1440x900:
    //    zero dedicated search buttons, 0px overflow, and reachable omnibox ? (including Flywheel & Quota).
    for (const vp of [
      { w: 375, h: 812, dpr: 2, mobile: true },
      { w: 443, h: 862, dpr: 2, mobile: true },
      { w: 1440, h: 900, dpr: 1, mobile: false },
    ]) {
      await setVp(vp.w, vp.h, vp.dpr, vp.mobile);
      for (const entry of [
        { view: 'chat', params: { thread: '' }, searchView: 'chat' },
        { view: 'chat', params: { thread: 'msg-tag-lit' }, searchView: 'thread' },
        { view: 'tasks', params: { tab: 'pipeline' }, searchView: 'tasks' },
        { view: 'agents', params: {}, searchView: 'agents' },
        { view: 'flywheel', params: {}, searchView: 'flywheel' },
        { view: 'quota', params: {}, searchView: 'quota' },
        { view: 'settings', params: { modified: '' }, searchView: 'settings' },
      ]) {
        const tag = `audit-${entry.searchView}-${vp.w}`;
        await ev(`window.__impWorkbench.navigateView(${JSON.stringify(entry.view)}, ${JSON.stringify(entry.params)})`);
        await waitFor(`document.querySelector('[data-widget="workbench.shell"]')?.dataset.view === ${JSON.stringify(entry.view)}`, `${tag} view ready`);
        await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
        await assertNoSearchButtons(tag);
        const geo = await ev<{ docOv: number; tbOv: number; omniVis: boolean }>(`
          const tb = document.querySelector('#pane-topbar');
          const inp = document.querySelector('${OMNI} [data-part="input"]')?.getBoundingClientRect();
          return {
            docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            tbOv: tb ? tb.scrollWidth - tb.clientWidth : 0,
            omniVis: Boolean(inp && inp.width > 0 && inp.height > 0),
          };
        `);
        assert.ok(geo.docOv <= 0 && geo.tbOv <= 0 && geo.omniVis, `${tag}: ${JSON.stringify(geo)}`);
        if (entry.searchView === 'flywheel' || entry.searchView === 'quota') {
          await openPageSearch(entry.searchView);
          await assertOverlayGeometry(tag, vp.mobile);
          await shot(`${entry.searchView}_open_${vp.w}x${vp.h}.png`);
          await pressKey('Escape', 'Escape', 27);
          await waitFor(`!document.querySelector('${PS}')`, `${tag} closed`);
        }
      }
    }

    assert.deepEqual(errors, [], `unexpected browser/HTTP errors: ${errors.join('; ')}`);
  });

  it('mounts slim active-filter pills inline in #pane-topbar and merges pressed header badges (task-fw-3d944bc5523d3a17)', async () => {
    errors.length = 0;
    // Seed after task-217 (+90s) and task-222 (+100s) timestamps so mark-read stays strictly earlier.
    const now = Date.now() + 200_000;
    await commitBatch({
      ops: [
        {
          PutNode: {
            id: 'msg-af-root',
            tags: ['message', 'channel:main'],
            body: { author: 'human:tester', text: 'FilterChipAnchor root message', channel: 'main', created_at: now },
          },
        },
        {
          PutNode: {
            id: 'msg-af-unread',
            tags: ['message', 'channel:main'],
            body: { author: 'human:tester', text: 'FilterChipAnchor unread message', channel: 'main', created_at: now + 100 },
          },
        },
      ],
    });

    const measurePill = (scope: string) => ev<{
      inTopbar: boolean; inBottombar: boolean; beforeRight: boolean; afterTitle: boolean;
      topH: number; bbH: number; topOv: number; docOv: number;
      pillH: number; pillW: number; labelDisplay: string; count: string | null; countAfter: string;
      edit: { l: number; r: number; t: number; b: number; w: number; h: number };
      clear: { l: number; r: number; t: number; b: number; w: number; h: number };
      strip: { l: number; r: number; w: number };
      right: { l: number; r: number };
      editHit: boolean; clearHit: boolean; rtl: boolean;
    }>(`
      const tb = document.querySelector('#pane-topbar .imp-wb-topbar');
      const bb = document.querySelector('#pane-bottombar');
      const title = tb.querySelector('[data-part="context-title"]');
      const right = tb.querySelector('.imp-wb-topbar-right');
      const strip = document.querySelector('[data-part="active-filters"]:not([hidden])');
      const pill = strip.querySelector('[data-part="active-filter"][data-scope-id=${JSON.stringify(scope)}]');
      const edit = pill.querySelector('.imp-wb-active-filter-edit');
      const clear = pill.querySelector('.imp-wb-active-filter-clear');
      const lbl = pill.querySelector('.imp-wb-active-filter-label');
      const bcs = getComputedStyle(pill, '::before');
      const rc = (el) => { const r = el.getBoundingClientRect(); return { l: r.left, r: r.right, t: r.top, b: r.bottom, w: r.width, h: r.height }; };
      const er = rc(edit), cr = rc(clear), sr = rc(strip), rr = rc(right);
      const kids = [...tb.children];
      return {
        inTopbar: tb.contains(strip),
        inBottombar: Boolean(bb?.querySelector('[data-part="active-filters"]')),
        beforeRight: kids.indexOf(strip) >= 0 && kids.indexOf(strip) < kids.indexOf(right),
        afterTitle: kids.indexOf(strip) > kids.indexOf(title),
        topH: tb.getBoundingClientRect().height,
        bbH: bb.getBoundingClientRect().height,
        topOv: tb.scrollWidth - tb.clientWidth,
        docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        pillH: parseFloat(bcs.height) || 0,
        pillW: parseFloat(bcs.width) || 0,
        labelDisplay: getComputedStyle(lbl).display,
        count: edit.getAttribute('data-count'),
        countAfter: getComputedStyle(edit, '::after').content,
        edit: er, clear: cr,
        strip: { l: sr.l, r: sr.r, w: sr.w },
        right: { l: rr.l, r: rr.r },
        editHit: Boolean(edit.contains(document.elementFromPoint(er.l + er.w / 2, er.t + er.h / 2))),
        clearHit: Boolean(clear.contains(document.elementFromPoint(cr.l + cr.w / 2, cr.t + cr.h / 2))),
        rtl: getComputedStyle(tb).direction === 'rtl',
      };
    `);
    const assertPillGeo = async (tag: string, scope: string, mobile: boolean, baseBbH?: number) => {
      const g = await measurePill(scope);
      assert.equal(g.inTopbar && !g.inBottombar && g.afterTitle && g.beforeRight, true, `${tag}: placement ${JSON.stringify(g)}`);
      assert.ok(g.topOv <= 0 && g.docOv <= 0 && g.topH <= 52.5, `${tag}: overflow/topH ${JSON.stringify(g)}`);
      assert.ok(g.pillH >= 22 && g.pillH <= 30, `${tag}: slim painted pill height ${g.pillH}px`);
      assert.ok(g.edit.l >= g.strip.l - 0.5 && g.edit.r <= g.strip.r + 0.5, `${tag}: edit clipped ${JSON.stringify(g)}`);
      assert.ok(g.clear.l >= g.strip.l - 0.5 && g.clear.r <= g.strip.r + 0.5, `${tag}: clear clipped ${JSON.stringify(g)}`);
      const noOverlap = g.rtl ? g.clear.r <= g.edit.l + 0.5 : g.edit.r <= g.clear.l + 0.5;
      assert.equal(noOverlap, true, `${tag}: edit/clear overlap ${JSON.stringify(g)}`);
      assert.equal(g.editHit && g.clearHit, true, `${tag}: hit-test ${JSON.stringify(g)}`);
      if (mobile) {
        assert.ok(g.edit.w >= 44 && g.edit.h >= 44 && g.clear.w >= 44 && g.clear.h >= 44, `${tag}: coarse <44px ${JSON.stringify(g)}`);
      }
      if (baseBbH !== undefined) {
        assert.ok(Math.abs(g.bbH - baseBbH) <= 1, `${tag}: bottombar height jumped ${baseBbH} -> ${g.bbH}`);
      }
      return g;
    };

    // 1. Cold /?filter=unread @ 443x862: merged header badge, zero duplicate pill, zero bottombar row.
    await setVp(443, 862, 2, true);
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    await waitFor(`Boolean(window.__impWorkbench && document.querySelector('#pane-chat imp-filter-box') && document.querySelector('#pane-chat article[data-message-id="msg-af-unread"]'))`, 'chat ready');
    await waitFor(`await new Promise((r) => {
      const k = Object.keys(localStorage).find((x) => x.endsWith(':dbs'));
      if (!k) return r(false);
      const req = indexedDB.open(JSON.parse(localStorage.getItem(k))[0]);
      req.onerror = () => r(false);
      req.onsuccess = () => {
        const db = req.result;
        if (!db.objectStoreNames.contains('local')) return r(false);
        const g = db.transaction('local', 'readonly').objectStore('local').get('widget:swarm.feed:swarm.thread.read');
        g.onsuccess = () => r(Boolean(g.result));
        g.onerror = () => r(false);
      };
    })`, 'thread read cursor seeded');
    const base443 = await ev<{ topH: number; bbH: number }>(`return {
      topH: document.querySelector('#pane-topbar .imp-wb-topbar').getBoundingClientRect().height,
      bbH: document.querySelector('#pane-bottombar').getBoundingClientRect().height,
    };`);
    const tUnread = now + 10_000;
    await commitBatch({
      ops: [
        {
          PutNode: {
            id: 'msg-af-reply',
            tags: ['message', 'channel:main'],
            body: { author: 'agent:alpha-sentinel', text: 'FilterChipAnchor unread reply', reply_to: 'msg-af-unread', thread_id: 'msg-af-unread', channel: 'main', created_at: tUnread + 10 },
          },
        },
        { PutEdge: { src: 'msg-af-reply', kind: 'replies_to', dst: 'node:msg-af-unread' } },
      ],
    });
    const { identifier: flashId } = await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
      source: `window.__afSawDup = false; new MutationObserver(() => {
        if (document.querySelector('[data-filter-key="unread"][aria-pressed="true"]:not([hidden])')
          && document.querySelector('[data-part="active-filters"]:not([hidden]) [data-scope-id="chat"]')) {
          window.__afSawDup = true;
        }
      }).observe(document, { childList: true, subtree: true, attributes: true });`,
    }) as { identifier: string };
    await cdp.send('Page.navigate', { url: `${baseUrl}/?filter=unread` });
    await waitFor(`Number(document.querySelector('#pane-topbar [data-filter-key="unread"][data-filter-merged="true"]:not([hidden])')?.textContent || '0') >= 1 && Boolean(document.querySelector('#pane-chat article[data-message-id="msg-af-unread"]'))`, 'cold unread merged & hydrated');
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
    await cdp.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: flashId });
    const coldUnread = await ev<{ dup: boolean; sawDup: boolean; topH: number; bbH: number; cue: string; inBb: boolean }>(`
      const p = document.querySelector('#pane-topbar [data-filter-key="unread"] imp-badge');
      return {
        dup: Boolean(document.querySelector('[data-part="active-filters"]:not([hidden])')),
        sawDup: Boolean(window.__afSawDup),
        topH: document.querySelector('#pane-topbar .imp-wb-topbar').getBoundingClientRect().height,
        bbH: document.querySelector('#pane-bottombar').getBoundingClientRect().height,
        cue: p ? getComputedStyle(p, '::after').content : 'none',
        inBb: Boolean(document.querySelector('#pane-bottombar [data-part="active-filters"]')),
      };
    `);
    assert.equal(coldUnread.dup, false);
    assert.equal(coldUnread.sawDup, false, 'no duplicate pill flash while unread badge is pressed');
    assert.equal(coldUnread.inBb, false);
    assert.equal(coldUnread.cue, '"\u00d7"');
    assert.ok(Math.abs(coldUnread.topH - base443.topH) <= 1 && Math.abs(coldUnread.bbH - base443.bbH) <= 1, `0px chrome jump: ${JSON.stringify({ base443, coldUnread })}`);
    await shot('af_chat_unread_merged_443x862_dark.png');

    // 2. Desktop split /?filter=unread&thread=msg-af-root hides channel badge -> restores slim topbar pill.
    await setVp(1440, 900, 1, false);
    await ev(`window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'chat', filter: 'unread', thread: 'msg-af-root' })`);
    await waitFor(`Boolean(document.querySelector('#pane-chat-detail .swarm-thread[data-open="true"]') && document.querySelector('${activePill('chat')}'))`, 'split thread restores chat unread pill');
    assert.equal(await ev<boolean>(`!document.querySelector('#pane-topbar [data-filter-merged="true"]')`), true);
    await assertPillGeo('split-thread-1440', 'chat', false);
    await shot('af_chat_split_unread_1440x900_dark.png');
    await ev(`window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: '', filter: 'working', q: '' })`);
    await waitFor(`Boolean(document.querySelector('${activePill('chat')}')) && document.querySelector('${activePill('chat')} .imp-wb-active-filter-label')?.textContent === 'Working'`, 'working pill on 1440');
    const w1440 = await assertPillGeo('chat-working-1440', 'chat', false);
    const resFiltered = await ev<number>(`parseFloat(getComputedStyle(document.getElementById('views')).getPropertyValue('--imp-reserve-bottom')) || 0`);
    await ev(`const h = document.documentElement; window.__afPrevTh = [h.dataset.theme, h.dataset.scheme, h.style.colorScheme]; h.dataset.theme = 'default'; h.dataset.scheme = 'light'; h.style.colorScheme = 'light'; await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
    await shot('af_chat_working_1440x900_light.png');
    await ev(`const h = document.documentElement; const [t, s, c] = window.__afPrevTh; h.dataset.theme = t; h.dataset.scheme = s; h.style.colorScheme = c;`);
    await clickSel(activeClear('chat'));
    await waitFor(`!document.querySelector('${activePill('chat')}')`, '1440 working pill cleared');
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
    const clear1440 = await ev<{ reserve: number; topH: number; aboveInViews: boolean }>(`
      const bb = document.getElementById('pane-bottombar').getBoundingClientRect();
      const views = document.getElementById('views');
      return {
        reserve: parseFloat(getComputedStyle(views).getPropertyValue('--imp-reserve-bottom')) || 0,
        topH: document.querySelector('#pane-topbar .imp-wb-topbar').getBoundingClientRect().height,
        aboveInViews: Boolean(views.contains(document.elementFromPoint(bb.left + bb.width / 2, bb.top - 8))),
      };
    `);
    assert.ok(Math.abs(resFiltered - clear1440.reserve) <= 2 && Math.abs(w1440.topH - clear1440.topH) <= 1 && clear1440.aboveInViews, `1440 flat reserve/topH: ${JSON.stringify({ resFiltered, topH: w1440.topH, clear1440 })}`);
    await ev(`window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'chat', filter: 'working', q: '' })`);
    await waitFor(`Boolean(document.querySelector('${activePill('chat')}'))`, 'working pill restored');

    // 3. Mobile 443x862 & 375x812: working pill, combined unread+q (dark/light/RTL), 3 badges + q, Tasks tabs, mobile thread depth=3.
    await setVp(443, 862, 2, true);
    await assertPillGeo('chat-working-443', 'chat', true, base443.bbH);
    await shot('af_chat_working_443x862_dark.png');

    await ev(`window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'chat', filter: 'unread', q: 'ZephyrLongQueryFilter' })`);
    await waitFor(`document.querySelector('${activeEdit('chat')}')?.getAttribute('data-count') === '2'`, 'combined unread+q count=2');
    await assertPillGeo('chat-unread-q-443', 'chat', true, base443.bbH);
    await shot('af_chat_unread_q_443x862_dark.png');

    // Symmetric open/close (1st tap icon opens, 2nd tap closes, 3rd reopens, Escape restores focus, 2nd Escape clears w/o autofocus).
    await clickSel(`${activeEdit('chat')} imp-icon`);
    await waitFor(`document.querySelector('${activeEdit('chat')}')?.getAttribute('aria-expanded') === 'true' && Boolean(document.querySelector('${PS} [data-part="popup"][data-state="open"]'))`, '1st tap opens ?');
    const chipH = await ev<number>(`parseFloat(getComputedStyle(document.querySelector('${PS} .imp-wb-page-search-chip'), '::before').height) || 0`);
    assert.ok(chipH >= 22 && chipH <= 30, `page-search chip ::before decoupled from 44px (${chipH}px)`);
    await clickSel(`${activeEdit('chat')} imp-icon`);
    await waitFor(`!document.querySelector('${PS}') && document.querySelector('${activeEdit('chat')}')?.getAttribute('aria-expanded') === 'false'`, '2nd tap closes ?');
    await clickSel(activeEdit('chat'));
    await waitFor(`document.querySelector('${activeEdit('chat')}')?.getAttribute('aria-expanded') === 'true'`, '3rd tap reopens ?');
    await pressKey('Escape', 'Escape', 27);
    await waitFor(`!document.querySelector('${PS}') && document.activeElement === document.querySelector('${activeEdit('chat')}')`, 'Escape closes & restores focus');
    await pressKey('Escape', 'Escape', 27);
    await waitFor(`!document.querySelector('${activePill('chat')}') && !new URLSearchParams(location.search).get('q') && !new URLSearchParams(location.search).get('filter')`, '2nd Escape clears filter');
    assert.equal(await ev<boolean>(`document.activeElement !== document.querySelector('${OMNI} [data-part="input"]')`), true, 'no mobile omnibox autofocus on Escape clear');

    // Keyboard Enter/Space on edit & clear + forced-colors + density/text-scale + 3 pressed badges + q @ 375x812.
    await ev(`window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'chat', filter: 'unread,mentions,waiting', q: 'Zephyr' })`);
    await waitFor(`document.querySelector('${activeEdit('chat')}')?.getAttribute('data-count') === '4'`, '3 badges + q count=4');
    await setVp(375, 812, 2, true);
    await waitFor(`(() => {
      const lbl = document.querySelector('${activeEdit('chat')} .imp-wb-active-filter-label, ${activeEdit('chat')} [data-part="label"]');
      return !lbl || getComputedStyle(lbl).display === 'none';
    })()`, 'tight 375px filter pill settled', 2_000).catch(() => {});
    const crowded375 = await assertPillGeo('chat-3badges-q-375', 'chat', true);
    assert.equal(crowded375.labelDisplay, 'none', `tight 375px collapses label: ${JSON.stringify(crowded375)}`);
    assert.equal(crowded375.countAfter, '"4"', 'tight 375px shows [filter 4 x] count');
    const clippedBadges = await ev<number>(`
      const tr = document.querySelector('#pane-topbar [data-part="context-title"]').getBoundingClientRect();
      return [...document.querySelectorAll('#pane-topbar .imp-wb-breadcrumb-badge-btn:not([hidden])')]
        .filter((b) => { const r = b.getBoundingClientRect(); return r.width > 0 && (r.left < tr.left - 0.5 || r.right > tr.right + 0.5); }).length;
    `);
    assert.equal(clippedBadges, 0, 'no half-clipped breadcrumb badge beside tight 375px filter pill');
    await shot('af_chat_3badges_q_375x812_dark.png');

    await ev(`document.documentElement.dir = 'rtl'; await new Promise((r) => requestAnimationFrame(r));`);
    await assertPillGeo('chat-3badges-q-375-rtl', 'chat', true);
    await shot('af_chat_3badges_q_375x812_rtl.png');
    await ev(`document.documentElement.dir = 'ltr';`);

    await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'forced-colors', value: 'active' }] });
    const fc = await ev<{ bg: string; fg: string }>(`
      const p = document.querySelector('${activePill('chat')}');
      return { bg: getComputedStyle(p, '::before').backgroundColor, fg: getComputedStyle(p.querySelector('.imp-wb-active-filter-edit')).color };
    `);
    assert.notEqual(fc.bg, fc.fg, 'forced-colors pill contrasts');
    await cdp.send('Emulation.setEmulatedMedia', { features: [] });
    // Wait for Blink to dispatch the forced-colors MediaQueryList change event so
    // theme.ts commitChange does not overwrite inline --imp-density/--imp-text-scale.
    await waitFor(`!matchMedia('(forced-colors: active)').matches`, 'forced-colors emulation cleared');
    await ev(`await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);

    await ev(`document.documentElement.style.setProperty('--imp-density', '1.15'); document.documentElement.style.setProperty('--imp-text-scale', '1.15'); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
    const scaled = await ev<{ h: number; density: string; textScale: string }>(`
      const s = document.documentElement.style;
      return {
        h: parseFloat(getComputedStyle(document.querySelector('${activePill('chat')}'), '::before').height) || 0,
        density: s.getPropertyValue('--imp-density'),
        textScale: s.getPropertyValue('--imp-text-scale'),
      };
    `);
    assert.ok(scaled.h > crowded375.pillH, `pill scales with density/text-scale (${crowded375.pillH} -> ${scaled.h}, density=${scaled.density}, textScale=${scaled.textScale})`);
    await ev(`document.documentElement.style.removeProperty('--imp-density'); document.documentElement.style.removeProperty('--imp-text-scale');`);

    await ev(`document.querySelector('${activeEdit('chat')}').focus()`);
    await pressKey(' ', 'Space', 32, ' ');
    await waitFor(`document.querySelector('${activeEdit('chat')}')?.getAttribute('aria-expanded') === 'true'`, 'Space on edit opens ?');
    await pressKey('Escape', 'Escape', 27);
    await waitFor(`!document.querySelector('${PS}') && document.activeElement === document.querySelector('${activeEdit('chat')}')`, 'Escape closes after Space open');
    await ev(`document.querySelector('${activeClear('chat')}').focus()`);
    await pressKey('Enter', 'Enter', 13, '\r');
    await waitFor(`!document.querySelector('${activePill('chat')}') && !document.querySelector('${PS}') && !new URLSearchParams(location.search).get('q')`, 'Enter on clear dismisses without opening ?');
    assert.equal(await ev<boolean>(`document.activeElement !== document.querySelector('${OMNI} [data-part="input"]')`), true, 'no mobile autofocus on Enter clear');

    // Tasks with tabs @ 443x862 & 375x812 (active tab scrollable + fade, after tabs, before right).
    for (const [w, h] of [[443, 862], [375, 812]] as const) {
      await setVp(w, h, 2, true);
      await ev(`window.__impWorkbench.navigateView('tasks', { tab: 'pipeline', status: 'in_progress', q: 'alpha' })`);
      await waitFor(`Boolean(document.querySelector('#pane-topbar [data-part="view-tabs"]') && document.querySelector('${activePill('tasks')}'))`, `tasks tabs + pill ${w}`);
      await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
      const tg = await assertPillGeo(`tasks-tabs-${w}`, 'tasks', true);
      const tabOrder = await ev<{ afterTabs: boolean; tabsW: number; hasFade: boolean }>(`
        const tb = document.querySelector('#pane-topbar .imp-wb-topbar');
        const tabs = tb.querySelector('[data-part="view-tabs"]');
        const strip = tb.querySelector('[data-part="active-filters"]');
        const kids = [...tb.children];
        return {
          afterTabs: kids.indexOf(strip) > kids.indexOf(tabs),
          tabsW: tabs.getBoundingClientRect().width,
          hasFade: tabs.scrollWidth <= tabs.clientWidth + 1 || tabs.hasAttribute('data-fade-start') || tabs.hasAttribute('data-fade-end'),
        };
      `);
      assert.equal(tabOrder.afterTabs && tabOrder.hasFade, true, `tasks ${w} tab order/fade: ${JSON.stringify(tabOrder)}`);
      assert.ok(tabOrder.tabsW >= 40, `tasks ${w} tabs remain visible (${tabOrder.tabsW}px, strip=${tg.strip.w}px)`);
      await shot(`af_tasks_tabs_${w}x${h}_dark.png`);
    }
    await clickSel(activeClear('tasks'));
    await waitFor(`!document.querySelector('${activePill('tasks')}') && !document.querySelector('${PS}')`, 'tasks 1-tap clear');

    // Mobile thread depth=3 @ 375x812 with active thread filter.
    await setVp(375, 812, 2, true);
    await ev(`window.__impWorkbench.navigateView('chat', { thread: 'msg-af-root', q: '', filter: '' })`);
    await waitFor(`Boolean(document.querySelector('#pane-chat-detail .swarm-thread[data-open="true"]'))`, 'mobile thread open');
    await ev(`const { findPageSearch } = await import('@imp/components/omnibox_search.js'); findPageSearch(document.querySelector('#pane-chat-detail')).applyFilter('unread');`);
    await waitFor(`Boolean(document.querySelector('${activePill('thread')}'))`, 'mobile thread pill');
    await assertPillGeo('thread-375', 'thread', true);
    await shot('af_thread_375x812_dark.png');
    await clickSel(activeClear('thread'));
    await waitFor(`!document.querySelector('${activePill('thread')}')`, 'mobile thread pill cleared');

    assert.deepEqual(errors, [], `unexpected browser/HTTP errors: ${errors.join('; ')}`);
  });
});
