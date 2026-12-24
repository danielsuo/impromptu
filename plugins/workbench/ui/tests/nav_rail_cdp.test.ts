// Real-server CDP regression suite for the expanded-by-default collapsible desktop
// navigation rail (task-335): zero-CLS boot & reload persistence, tooltip suppression,
// dynamic long-label slots + badges, keyboard roving/Tab/command, responsive breakpoints
// (375/443/768/1024/1280/1440/1680), split-pane headroom, 4 themes + contrast:more,
// prefers-reduced-motion, and RTL.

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

  const postJson = async (path: string, body: unknown): Promise<Record<string, unknown>> => {
    const res = await fetch(`${baseUrl}${path}`, {
      method: 'POST',
      headers: { Origin: baseUrl, 'Content-Type': 'application/json', Accept: 'application/json' },
      body: JSON.stringify(body),
    });
    const text = await res.text();
    assert.ok(res.ok, `POST ${path} failed (${res.status}): ${text}`);
    return JSON.parse(text) as Record<string, unknown>;
  };

  const setVp = async (width: number, height: number, mobile: boolean): Promise<void> => {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile, ...(mobile ? { maxTouchPoints: 5 } : {}) });
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
  };

  const pressKey = async (key: string, code: string, vk: number, text?: string): Promise<void> => {
    await cdp.send('Input.dispatchKeyEvent', {
      type: 'keyDown', key, code, windowsVirtualKeyCode: vk,
      ...(text !== undefined ? { text } : {}),
    });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk });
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
    writeFileSync(cfg, '[ui]\ndeveloper_mode = true\nuser_name = "tester"\ntheme = "terminal-one-dark"\ncolor_scheme = "dark"\n', { mode: 0o600 });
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

    const rootMsg = await postJson('/api/reply', { body: 'Navigation rail check root message', channel: 'main' });
    msgId = String((rootMsg['message'] as { id?: string } | undefined)?.id ?? rootMsg['id'] ?? '');
    assert.ok(msgId, `missing msgId: ${JSON.stringify(rootMsg)}`);
    await postJson('/api/reply', { body: 'Thread reply for split-pane headroom check', channel: 'main', thread_id: msgId });
    const t1 = await postJson('/api/tasks', { title: 'Active rail verification task', status: 'in_progress' });
    taskId = String((t1['task'] as { id?: string } | undefined)?.id ?? t1['id'] ?? '');
    assert.ok(taskId, `missing taskId: ${JSON.stringify(t1)}`);
    await postJson('/api/tasks', { title: 'Blocked rail verification task', status: 'blocked', blocked_kind: 'external', blocked_reason: 'awaiting CI' });
    await postJson('/api/commit', {
      ops: [
        { PutNode: { id: 'agent:lead', tags: ['actor', 'agent', 'role:lead'], body: { name: 'lead', spec: { role: 'lead', model: 'model-a' }, meta: { status: 'working', heartbeat_ms: Date.now() } } } },
        { PutNode: { id: 'agent:alpha', tags: ['actor', 'agent', 'role:worker'], body: { name: 'alpha', spec: { role: 'worker', model: 'model-a' }, meta: { status: 'idle', heartbeat_ms: Date.now() } } } },
      ],
    });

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
      railExpanded: string;
      borderEndW: number;
      borderEndStyle: string;
      reserveStart: string;
      ovX: number;
      builtins: string[];
      items: Array<{ id: string; label: string; labelVis: boolean; labelL: number; iconCx: number; current: string | null; btnW: number; btnH: number }>;
      toggle: { w: number; h: number; expanded: string | null; aria: string | null; controls: string | null; slotId: string | null; label: string; labelL: number; iconCx: number; bottom: number };
    }>(`
      const rail = document.getElementById('pane-rail');
      const rcs = getComputedStyle(rail);
      const nav = document.querySelector('[data-widget="workbench.nav"]');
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
      const tlb = tg.querySelector('[data-part="nav-label"]');
      const tlbr = tlb.getBoundingClientRect();
      return {
        cls: Number(window.__railCls || 0),
        widths: [...(window.__railWidths || [])],
        states: [...(window.__railStates || [])],
        railW: Math.round(rail.getBoundingClientRect().width),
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
          label: (tlb.innerText || '').trim(),
          labelL: tlbr.left,
          iconCx: iconCenter(tg),
          bottom: tgr.bottom,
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
    assert.deepEqual(boot.builtins, ['Mod+Shift+f', 'Mod+Shift+p', 'Mod+p'], 'strict 3-shortcut default keymap preserved');
    assert.equal(boot.items[0]!.id, 'back');
    assert.equal(boot.items[boot.items.length - 1]!.id, 'settings');

    const wantLabels: Record<string, string> = {
      back: 'Back',
      chat: 'Chat',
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
    assert.equal(boot.toggle.slotId, null, 'toggle must not carry data-slot-id');
    assert.equal(boot.toggle.expanded, 'true');
    assert.equal(boot.toggle.aria, 'Collapse navigation');
    assert.equal(boot.toggle.controls, 'imp-wb-nav');
    assert.equal(boot.toggle.label, 'Collapse');
    assert.ok(boot.toggle.w >= 32 && boot.toggle.h >= 32, `toggle hit target ${boot.toggle.w}x${boot.toggle.h}`);
    assert.ok(Math.abs(boot.toggle.iconCx - refIconCx) <= 0.5, `toggle iconCx ${boot.toggle.iconCx} vs ${refIconCx}`);
    assert.ok(Math.abs(boot.toggle.labelL - refLabelL) <= 0.5, `toggle labelL ${boot.toggle.labelL} vs ${refLabelL}`);
    assert.ok(boot.toggle.bottom <= 900, `toggle fits inside viewport (${boot.toggle.bottom})`);

    // 1680x1822 fresh expanded check.
    await setVp(1680, 1822, false);
    const tall = await ev<{ w: number; exp: string; ovX: number }>(`
      const r = document.getElementById('pane-rail');
      return { w: Math.round(r.getBoundingClientRect().width), exp: r.dataset.expanded || '', ovX: document.documentElement.scrollWidth - document.documentElement.clientWidth };
    `);
    assert.deepEqual(tall, { w: 192, exp: 'true', ovX: 0 });
    await setVp(1440, 900, false);

    // Seed Chat @mention badge + dynamic long-label plugin slot with dual 99+ badges + verify zero overlap/clipping.
    await waitFor(`document.querySelector('button[data-slot-id="agents"] [data-part="count"]')?.textContent === '2'`, 'agents pet badge 2');
    const badgeAudit = await ev<{
      chatBadge: string;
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

      // Upgrade Chat to @mention badge for overlap/clipping check + screenshot.
      views.dispatchEvent(new CustomEvent('imp-workbench-view-unread', { bubbles: true, detail: { view: 'chat', count: 12, mentions: 3 } }));
      await new Promise((r) => requestAnimationFrame(r));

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
      return {
        chatBadge: cb.querySelector('[data-part="count"]').textContent || '',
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
    assert.equal(badgeAudit.chatBadge, '@3');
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

    // Remove dynamic slot cleanly.
    const removed = await ev<boolean>(`
      window.__disposeLongSlot?.();
      delete window.__disposeLongSlot;
      await new Promise((r) => requestAnimationFrame(r));
      return !document.querySelector('button[data-slot-id="demo.telemetry_observatory"]');
    `);
    assert.equal(removed, true);

    // Duplicate tooltips suppressed while expanded; hover popover on agents_pet still works; quota_pill stays suppressed after popover close.
    for (const sel of ['#imp-wb-nav-chat', '#imp-wb-btn-settings', '#imp-wb-rail-toggle']) {
      await hoverSelector(sel);
      await sleep(500);
      const openTips = await ev<number>(`return document.querySelectorAll('#pane-rail imp-tooltip[open]').length;`);
      assert.equal(openTips, 0, `hovering ${sel} in expanded rail must not open a tooltip`);
    }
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
    const allSuppressed = await ev<boolean>(`
      const tips = [...document.querySelectorAll('#pane-rail imp-tooltip')].filter((t) => !t.closest('imp-popover'));
      return tips.length >= 5 && tips.every((t) => t.hasAttribute('disabled') && !t.hasAttribute('open'));
    `);
    assert.equal(allSuppressed, true, 'all rail tooltips remain disabled after quota_pill popover close');
  });

  it('2. collapses/expands via toggle, keyboard & omnibox command with active collapsed tooltips and 0-CLS reload persistence', async () => {
    await setVp(1440, 900, false);
    const beforeIconCx = await ev<number>(`
      const r = document.querySelector('#imp-wb-nav-chat .imp-wb-icon-wrap').getBoundingClientRect();
      return r.left + r.width / 2;
    `);

    // Click collapse toggle.
    await clickSelector('#imp-wb-rail-toggle');
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
    const collapsed = await ev<{
      railW: number;
      exp: string;
      reserveStart: string;
      iconCx: number;
      visibleLabels: number;
      ariaExp: string | null;
      ariaLabel: string | null;
      persisted: unknown;
      hintKeys: string[];
    }>(`
      const rail = document.getElementById('pane-rail');
      const tg = document.getElementById('imp-wb-rail-toggle');
      const ic = document.querySelector('#imp-wb-nav-chat .imp-wb-icon-wrap').getBoundingClientRect();
      const visibleLabels = [...rail.querySelectorAll('[data-part="nav-label"]')]
        .filter((el) => getComputedStyle(el).display !== 'none').length;
      const hintKeys = Object.keys(localStorage).filter((k) => k.endsWith(':rail'));
      return {
        railW: Math.round(rail.getBoundingClientRect().width),
        exp: rail.dataset.expanded || '',
        reserveStart: getComputedStyle(document.getElementById('shell')).getPropertyValue('--imp-reserve-start').trim(),
        iconCx: ic.left + ic.width / 2,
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
    assert.ok(Math.abs(collapsed.iconCx - beforeIconCx) <= 0.5, `icon center shifted ${beforeIconCx} -> ${collapsed.iconCx}`);
    assert.equal(collapsed.visibleLabels, 0, 'collapsed rail hides all inline labels');
    assert.equal(collapsed.ariaExp, 'false');
    assert.equal(collapsed.ariaLabel, 'Expand navigation');
    assert.equal(collapsed.persisted, true);
    assert.equal(collapsed.hintKeys.length, 1);
    assert.match(collapsed.hintKeys[0]!, /^imp\.wb\.v2:[^:]+:rail$/);

    // Collapsed rail shows end-placed tooltips on hover.
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 700, y: 400 });
    await sleep(100);
    await hoverSelector('#imp-wb-btn-settings');
    await sleep(500);
    const settingsTip = await ev<{ open: boolean; placement: string | null; text: string | null; left: number; railRight: number }>(`
      const tip = document.querySelector('#pane-rail imp-tooltip[anchor="imp-wb-btn-settings"]');
      const tr = tip.getBoundingClientRect();
      return {
        open: tip.hasAttribute('open'),
        placement: tip.getAttribute('placement'),
        text: tip.getAttribute('text'),
        left: tr.left,
        railRight: document.getElementById('pane-rail').getBoundingClientRect().right,
      };
    `);
    assert.equal(settingsTip.open, true, 'collapsed rail opens tooltip on hover');
    assert.equal(settingsTip.placement, 'end');
    assert.equal(settingsTip.text, 'Settings');
    assert.ok(settingsTip.left >= settingsTip.railRight - 4, `end tooltip left=${settingsTip.left} railRight=${settingsTip.railRight}`);
    await shot('collapsed_tooltip_1440x900_dark.png');

    await hoverSelector('#imp-wb-rail-toggle');
    await sleep(200);
    const toggleTipOpen = await ev<{ open: boolean; text: string | null }>(`
      const tip = document.querySelector('#pane-rail imp-tooltip[anchor="imp-wb-rail-toggle"]');
      return { open: tip.hasAttribute('open'), text: tip.getAttribute('text') };
    `);
    assert.deepEqual(toggleTipOpen, { open: true, text: 'Expand navigation' });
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

    // Keyboard roving + Tab to toggle + Enter re-expands (verify identical roving in collapsed and expanded modes).
    const checkRoving = async () => {
      await ev(`document.getElementById('imp-wb-nav-chat').focus();`);
      await pressKey('ArrowDown', 'ArrowDown', 40);
      const afterDown = await ev<string>(`return document.activeElement?.dataset?.slotId || '';`);
      await pressKey('End', 'End', 35);
      const afterEnd = await ev<string>(`return document.activeElement?.dataset?.slotId || '';`);
      await pressKey('ArrowUp', 'ArrowUp', 38);
      const afterUp = await ev<string>(`return document.activeElement?.dataset?.slotId || '';`);
      await pressKey('Home', 'Home', 36);
      const afterHome = await ev<string>(`return document.activeElement?.dataset?.slotId || '';`);
      await pressKey('Tab', 'Tab', 9);
      const afterTab = await ev<string>(`return document.activeElement?.id || '';`);
      return { afterDown, afterEnd, afterUp, afterHome, afterTab };
    };
    const rovingCollapsed = await checkRoving();
    assert.equal(rovingCollapsed.afterEnd, 'settings');
    assert.equal(rovingCollapsed.afterHome, 'chat');
    assert.equal(rovingCollapsed.afterTab, 'imp-wb-rail-toggle');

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

    // Re-expanded preference persists across reload.
    await sleep(200);
    await cdp.send('Page.reload');
    await waitNavReady();
    assert.equal(await ev<string>(`return document.getElementById('pane-rail').dataset.expanded || '';`), 'true');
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

      await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'tasks', tab: 'global', task: ${JSON.stringify(taskId)} });`);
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
            const tgLb = document.querySelector('#imp-wb-rail-toggle [data-part="nav-label"]');
            return {
              activeRatio: cr(getComputedStyle(actLb).color, [rBg, getComputedStyle(actBtn).backgroundColor]),
              mutedRatio: cr(getComputedStyle(mutLb).color, [rBg]),
              toggleRatio: cr(getComputedStyle(tgLb).color, [rBg]),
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
          assert.ok(res.toggleRatio >= 4.5, `${tag} toggle label contrast ${res.toggleRatio.toFixed(2)} < 4.5`);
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
});
