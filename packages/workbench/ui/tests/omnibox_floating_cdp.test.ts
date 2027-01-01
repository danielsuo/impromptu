// Real-server CDP regression test for the desktop (> 768px) floating omnibox:
// centered floating geometry, token elevation (dark/light), CLS <= 0.01,
// flanking click/hover/wheel pointer-events pass-through, split-pane divider &
// 1024px peeking drawer stacking, bottom-of-list scroll clearance across all
// views + pinned-tail follow on multiline/active-filter/attachment/target-chip
// growth, thread activity-bar clearance, upward popups (?, >, #, /, @, attach),
// focus-visible & reduced-motion, and docked <= 768px mobile + resize (task-323).

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import { dsCommit, dsSampleSettingsSections, dsSeedTask } from '../../../../clients/web/tests/direct_store_seed.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const CHROME = findChromeBin();
const IMP_BIN = [process.env['IMP_BIN'], resolve(REPO_ROOT, 'target/debug/imp'), resolve(REPO_ROOT, 'target/release/imp')]
  .find((p): p is string => Boolean(p && existsSync(p))) ?? null;
const REQUIRE = process.env['IMP_REQUIRE_CDP'] === '1';
const SHOT_DIR = process.env['IMP_FLOAT_SHOT_DIR']?.trim() || '';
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

describe('desktop floating omnibox CDP (task-323)', { skip: SKIP }, () => {
  let baseUrl = '';
  let srvTmp = '';
  let chrTmp = '';
  let srv: ChildProcess | null = null;
  let chr: ChildProcess | null = null;
  let cdp!: Cdp;
  let threadRootId = '';
  let taskId = '';
  const errors: string[] = [];

  const ev = async <T>(body: string): Promise<T> => {
    const out = await cdp.send('Runtime.evaluate', { expression: `(async()=>{${body}})()`, awaitPromise: true, returnByValue: true });
    const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'eval error');
    return (out['result'] as { value?: T } | undefined)?.value as T;
  };
  const waitFrames = (n = 4): Promise<void> => ev(`for (let i = 0; i < ${n}; i++) await new Promise((r) => requestAnimationFrame(r));`);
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
    await waitFrames(4);
  };
  const clickAt = async (x: number, y: number): Promise<void> => {
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x, y, button: 'left', clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x, y, button: 'left', clickCount: 1 });
  };
  const shot = async (name: string): Promise<void> => {
    if (!SHOT_DIR) return;
    mkdirSync(SHOT_DIR, { recursive: true });
    const res = await cdp.send('Page.captureScreenshot', { format: 'png' });
    if (typeof res['data'] === 'string') writeFileSync(join(SHOT_DIR, name), Buffer.from(res['data'], 'base64'));
  };

  before(async () => {
    assert.ok(CHROME && IMP_BIN);
    const port = await allocPort();
    baseUrl = `http://127.0.0.1:${port}`;
    srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-fl-s-'));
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
      if (!ready) await new Promise((r) => setTimeout(r, 100));
    }
    assert.equal(ready, true, `server did not become ready: ${log}`);

    // Seed tall scrollable Chat, Thread, Agents, and Tasks datasets.
    const now = Date.now() - 300_000;
    const ops: unknown[] = [];
    for (let i = 1; i <= 40; i++) {
      const id = `fl-msg-${String(i).padStart(2, '0')}`;
      ops.push({
        PutNode: {
          id,
          tags: ['message'],
          body: {
            author: i % 2 === 0 ? 'lead' : 'alice',
            seq: i,
            created_at: now + i * 1000,
            text: `Floating omnibox feed message #${i} — checking reclaimed side space and bottom scroll clearance.\nSecond line of message #${i}.`,
          },
        },
      });
    }
    threadRootId = 'fl-msg-38';
    for (let r = 1; r <= 30; r++) {
      const rid = `fl-rep-${String(r).padStart(2, '0')}`;
      ops.push({
        PutNode: {
          id: rid,
          tags: ['message'],
          body: {
            author: r % 2 === 0 ? 'worker-1' : 'lead',
            seq: 100 + r,
            created_at: now + (100 + r) * 1000,
            text: `Thread reply #${r} validating desktop split-pane clearance and flanking click-through.`,
          },
        },
      });
      ops.push({ PutEdge: { src: rid, dst: `node:${threadRootId}`, kind: 'replies_to' } });
    }
    for (let a = 1; a <= 30; a++) {
      const name = `agent-${String(a).padStart(2, '0')}`;
      ops.push({
        PutNode: {
          id: `agent:${name}`,
          tags: ['actor', 'agent', a === 1 ? 'role:lead' : 'role:worker'],
          body: { name, spec: { role: a === 1 ? 'lead' : 'worker', model: 'model-a' }, meta: { status: 'idle', heartbeat_ms: Date.now() } },
        },
      });
    }
    ops.push({
      PutNode: {
        id: 'attachment_source:fs:files',
        tags: ['attachment_source'],
        body: { plugin: 'fs', id: 'files', label: 'Files', icon: 'file', browse: true, upload: true, order: 10 },
      },
    });
    for (let i = 0; i < ops.length; i += 60) {
      await dsCommit(baseUrl, ops.slice(i, i + 60));
    }
    const longDesc = Array.from({ length: 28 }, (_, i) => `Detail paragraph #${i + 1}: verifying task detail footer clears the floating omnibox cleanly at max scroll.`).join('\n\n');
    const firstTask = await dsSeedTask(baseUrl, { title: 'Floating detail task 01', status: 'in_progress', description: longDesc });
    taskId = firstTask.id;
    assert.ok(taskId, 'missing seeded task id');
    for (let t = 2; t <= 24; t++) {
      await dsSeedTask(baseUrl, { title: `Floating list task ${String(t).padStart(2, '0')}`, status: 'in_progress' });
    }

    const cPort = await allocPort();
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-fl-c-'));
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
    await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
      source: `(() => {
        window.__cls = 0;
        window.__clsEntries = [];
        try {
          new PerformanceObserver((list) => {
            for (const e of list.getEntries()) {
              if (!e.hadRecentInput) {
                window.__cls += e.value;
                window.__clsEntries.push({ value: e.value, nodes: (e.sources || []).map((s) => s.node && (s.node.id || s.node.className || s.node.tagName)) });
              }
            }
          }).observe({ type: 'layout-shift', buffered: true });
        } catch {}
      })();`,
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
    for (const proc of [chr, srv]) {
      if (proc && proc.exitCode === null) {
        proc.kill('SIGTERM');
        await Promise.race([new Promise((r) => proc.once('exit', r)), new Promise((r) => setTimeout(r, 1500))]);
        if (proc.exitCode === null) proc.kill('SIGKILL');
      }
    }
    for (const dir of [chrTmp, srvTmp]) if (dir) rmSync(dir, { recursive: true, force: true });
  });

  it('1. floats centered on desktop (1024/1440/1680) with CLS <= 0.01, dark/light tokens & flanking click/hover/wheel pass-through', async () => {
    await setVp(1440, 900, false);
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    await waitFor(`Boolean(document.querySelector('#pane-chat [data-key="fl-msg-40"]') && !document.querySelector('#shell')?.hasAttribute('data-plugins-pending'))`, 'chat ready');
    await waitFrames(6);

    const cls = await ev<{ total: number; entries: unknown[] }>(`return { total: window.__cls || 0, entries: window.__clsEntries || [] };`);
    assert.ok(cls.total <= 0.01, `expected initial desktop Chat CLS <= 0.01, got ${JSON.stringify(cls)}`);

    for (const [w, h] of [[1024, 768], [1440, 900], [1680, 1822]] as const) {
      await setVp(w, h, false);
      const g = await ev<{
        ovX: number; viewsB: number; viewsL: number; viewsR: number; railB: number;
        bbBg: string; bbBorderTop: number; bbPe: string; bbSkirt: string; bbZ: string; bbB: number; bbT: number;
        barL: number; barR: number; barT: number; barB: number; barH: number; barPe: string;
        barBg: string; overlayBg: string; barShadow: string;
        localReserve: number; shellReserve: number;
        leftX: number; rightX: number; midY: number; belowY: number;
        leftInViews: boolean; rightInViews: boolean; belowInViews: boolean; centerInOmni: boolean;
        fbHit: boolean;
      }>(`
        const resolveTok = (tok) => { const d = document.createElement('div'); d.style.backgroundColor = tok; document.body.append(d); const c = getComputedStyle(d).backgroundColor; d.remove(); return c; };
        const views = document.getElementById('views');
        const rail = document.getElementById('pane-rail');
        const bb = document.getElementById('pane-bottombar');
        const bar = document.querySelector('#workbench-omnibox [data-part="bar"]');
        const shell = document.getElementById('shell');
        const vr = views.getBoundingClientRect(), br = bb.getBoundingClientRect(), or = bar.getBoundingClientRect();
        const bcs = getComputedStyle(bb), ocs = getComputedStyle(bar);
        const leftX = Math.round((vr.left + or.left) / 2);
        const rightX = Math.round((or.right + vr.right) / 2);
        const midY = Math.round((or.top + or.bottom) / 2);
        const belowY = Math.round((or.bottom + window.innerHeight) / 2);
        const fb = document.getElementById('imp-wb-feedback-btn');
        const fbr = fb ? fb.getBoundingClientRect() : null;
        return {
          ovX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          viewsB: vr.bottom, viewsL: vr.left, viewsR: vr.right, railB: rail.getBoundingClientRect().bottom,
          bbBg: bcs.backgroundColor, bbBorderTop: parseFloat(bcs.borderTopWidth) || 0, bbPe: bcs.pointerEvents,
          bbSkirt: getComputedStyle(bb, '::after').display, bbZ: bcs.zIndex, bbB: br.bottom, bbT: br.top,
          barL: or.left, barR: or.right, barT: or.top, barB: or.bottom, barH: or.height, barPe: ocs.pointerEvents,
          barBg: ocs.backgroundColor, overlayBg: resolveTok('var(--imp-surface-overlay)'), barShadow: ocs.boxShadow,
          localReserve: parseFloat(getComputedStyle(views).getPropertyValue('--imp-reserve-bottom')) || 0,
          shellReserve: parseFloat(getComputedStyle(shell).getPropertyValue('--imp-reserve-bottom')) || 0,
          leftX, rightX, midY, belowY,
          leftInViews: Boolean(views.contains(document.elementFromPoint(leftX, midY))),
          rightInViews: Boolean(views.contains(document.elementFromPoint(rightX, midY))),
          belowInViews: Boolean(views.contains(document.elementFromPoint(Math.round((or.left + or.right) / 2), belowY))),
          centerInOmni: Boolean(bar.contains(document.elementFromPoint(Math.round((or.left + or.right) / 2), midY))),
          fbHit: Boolean(fb && fbr && fb.contains(document.elementFromPoint(fbr.left + fbr.width / 2, fbr.top + fbr.height / 2))),
        };
      `);
      const tag = `${w}x${h}`;
      assert.ok(g.ovX <= 0, `${tag}: overflow ${g.ovX}px`);
      assert.ok(Math.abs(g.viewsB - h) <= 1 && Math.abs(g.railB - h) <= 1 && Math.abs(g.bbB - h) <= 1, `${tag}: full-height bleed views=${g.viewsB} rail=${g.railB} bb=${g.bbB}`);
      assert.equal(g.bbBg, 'rgba(0, 0, 0, 0)', `${tag}: bottombar strip transparent`);
      assert.equal(g.bbBorderTop, 0, `${tag}: no bottombar top border`);
      assert.equal(g.bbPe, 'none', `${tag}: bottombar strip pointer-events: none`);
      assert.equal(g.bbSkirt, 'none', `${tag}: bottombar ::after skirt hidden`);
      assert.equal(g.bbZ, '20', `${tag}: bottombar uses --imp-z-float`);
      assert.equal(g.barPe, 'auto', `${tag}: omnibox capsule pointer-events: auto`);
      assert.equal(g.barBg, g.overlayBg, `${tag}: capsule uses --imp-surface-overlay`);
      assert.notEqual(g.barShadow, 'none', `${tag}: capsule uses --imp-shadow-2`);
      assert.ok(Math.abs(h - g.barB - 12) <= 1, `${tag}: capsule floats 12px above viewport bottom (got ${h - g.barB})`);
      assert.ok(g.barH <= 52, `${tag}: single-line capsule <= 52px (${g.barH})`);
      assert.ok(g.barL - g.viewsL >= 100 && g.viewsR - g.barR >= 100, `${tag}: bounded width leaves reclaimed flanks (${g.barL - g.viewsL}, ${g.viewsR - g.barR})`);
      assert.ok(Math.abs((g.barL + g.barR) / 2 - (g.viewsL + g.viewsR) / 2) <= 2, `${tag}: capsule centered in #views`);
      assert.ok(g.shellReserve > 0 && g.localReserve === g.shellReserve, `${tag}: localReserve=${g.localReserve} matches shellReserve=${g.shellReserve}`);
      assert.equal(g.leftInViews, true, `${tag}: left flank hits #views`);
      assert.equal(g.rightInViews, true, `${tag}: right flank hits #views`);
      assert.equal(g.belowInViews, true, `${tag}: 12px gap below capsule hits #views`);
      assert.equal(g.centerInOmni, true, `${tag}: capsule center hits omnibox bar`);
      assert.equal(g.fbHit, true, `${tag}: topbar feedback button clickable`);

      // Real CDP click + hover on flanking bottom-left & bottom-right controls, plus wheel scroll on the flank.
      await ev(`
        window.__flHits = { lClick: 0, rClick: 0, lHover: 0, rHover: 0 };
        const views = document.getElementById('views');
        const vr = views.getBoundingClientRect();
        for (const [id, x, k] of [['__fl-l', ${g.leftX}, 'l'], ['__fl-r', ${g.rightX}, 'r']]) {
          const b = document.createElement('button');
          b.id = id; b.type = 'button'; b.textContent = k;
          Object.assign(b.style, { position: 'absolute', left: (x - vr.left - 24) + 'px', top: (${g.midY} - vr.top - 20) + 'px', width: '48px', height: '40px', zIndex: '1' });
          b.addEventListener('pointerenter', () => { window.__flHits[k + 'Hover']++; });
          b.addEventListener('click', () => { window.__flHits[k + 'Click']++; });
          views.append(b);
        }
      `);
      await clickAt(g.leftX, g.midY);
      await clickAt(g.rightX, g.midY);
      const hits = await ev<{ lClick: number; rClick: number; lHover: number; rHover: number }>(`
        document.getElementById('__fl-l')?.remove();
        document.getElementById('__fl-r')?.remove();
        return window.__flHits;
      `);
      assert.ok(hits.lClick === 1 && hits.rClick === 1 && hits.lHover >= 1 && hits.rHover >= 1, `${tag}: flank click/hover failed ${JSON.stringify(hits)}`);

      const beforeTop = await ev<number>(`
        const sc = document.querySelector('#pane-chat imp-feed imp-scroll');
        sc.scrollTop = sc.scrollHeight;
        return sc.scrollTop;
      `);
      if (beforeTop > 40) {
        await cdp.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: g.leftX, y: g.midY, deltaX: 0, deltaY: -240 });
        await new Promise((r) => setTimeout(r, 120));
        await waitFrames(2);
        const afterTop = await ev<number>(`return document.querySelector('#pane-chat imp-feed imp-scroll').scrollTop;`);
        assert.ok(afterTop < beforeTop - 40, `${tag}: flank wheel did not scroll feed (${beforeTop} -> ${afterTop})`);
        await ev(`document.querySelector('#pane-chat imp-feed').jumpToLatest();`);
        await waitFrames(2);
      }
    }

    // Dark vs light theme elevation, focus-visible ring, and reduced-motion compliance at 1440x900.
    await setVp(1440, 900, false);
    await shot('chat_1440x900_dark.png');
    const darkBg = await ev<string>(`return getComputedStyle(document.querySelector('#workbench-omnibox [data-part="bar"]')).backgroundColor;`);
    const lightCheck = await ev<{ bg: string; overlay: string; shadow: string; outlineW: number; borderColor: string; accent: string }>(`
      const T = await import('@imp/theme');
      T.setTheme({ theme: 'default', scheme: 'light' }, { persist: false });
      const inp = document.querySelector('#workbench-omnibox [data-part="input"]');
      inp.focus();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const resolveTok = (tok) => { const d = document.createElement('div'); d.style.backgroundColor = tok; document.body.append(d); const c = getComputedStyle(d).backgroundColor; d.remove(); return c; };
      const cs = getComputedStyle(document.querySelector('#workbench-omnibox [data-part="bar"]'));
      return { bg: cs.backgroundColor, overlay: resolveTok('var(--imp-surface-overlay)'), shadow: cs.boxShadow, outlineW: parseFloat(cs.outlineWidth) || 0, borderColor: cs.borderTopColor, accent: resolveTok('var(--imp-accent)') };
    `);
    assert.notEqual(darkBg, lightCheck.bg, 'dark and light --imp-surface-overlay must differ');
    assert.equal(lightCheck.bg, lightCheck.overlay, 'light capsule uses --imp-surface-overlay');
    assert.notEqual(lightCheck.shadow, 'none', 'light capsule keeps --imp-shadow-2');
    assert.ok(lightCheck.outlineW >= 2, `focus-within outline intact (${lightCheck.outlineW}px)`);
    assert.equal(lightCheck.borderColor, lightCheck.accent, 'focus-within accent border preserved');
    await shot('chat_1440x900_light_focused.png');

    await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'reduce' }] });
    const rmDur = await ev<string[]>(`
      const bar = document.querySelector('#workbench-omnibox [data-part="bar"]');
      const pop = document.querySelector('#workbench-omnibox [data-part="popup"]');
      return [getComputedStyle(bar).transitionDuration, getComputedStyle(pop).transitionDuration];
    `);
    assert.deepEqual(rmDur, ['0s', '0s'], 'reduced-motion keeps 0s transitions');
    await cdp.send('Emulation.setEmulatedMedia', { features: [] });
    await ev(`
      const T = await import('@imp/theme');
      T.setTheme({ theme: 'terminal-one-dark', scheme: 'dark' }, { persist: false });
      document.activeElement?.blur?.();
    `);
  });

  it('2. keeps pinned Chat & Thread tails clear across multiline growth, target chip, active-filters, attachments & new messages, plus all-view max-scroll clearance', async () => {
    await setVp(1440, 900, false);
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=chat&thread=${encodeURIComponent(threadRootId)}` });
    await waitFor(`Boolean(document.querySelector('#pane-chat [data-key="fl-msg-40"]') && (document.querySelector('#pane-chat-detail imp-feed')?.items ?? []).some((i) => i.key === 'fl-rep-30'))`, 'chat + thread items ready');
    await ev(`
      document.querySelector('#pane-chat imp-feed').jumpToLatest();
      document.querySelector('#pane-chat-detail imp-feed').jumpToLatest();
    `);
    await waitFor(`Boolean(document.querySelector('#pane-chat [data-key="fl-msg-40"]') && document.querySelector('#pane-chat-detail [data-key="fl-rep-30"]'))`, 'chat + thread ready');
    await waitFrames(5);

    const readTail = () => ev<{
      bbT: number; barT: number; reserve: number;
      feedGap: number; feedDist: number; threadGap: number; threadDist: number;
      sepB: number; sepX: number; sepHitAbove: boolean; sepHitBelow: boolean;
    }>(`
      const bb = document.getElementById('pane-bottombar').getBoundingClientRect();
      const bar = document.querySelector('#workbench-omnibox [data-part="bar"]').getBoundingClientRect();
      const tail = (sel) => {
        const sc = document.querySelector(sel + ' imp-feed imp-scroll');
        const items = [...document.querySelectorAll(sel + ' .imp-feed-item')];
        const last = items[items.length - 1].getBoundingClientRect();
        return { gap: Math.round((bb.top - last.bottom) * 10) / 10, dist: Math.round(sc.scrollHeight - sc.clientHeight - sc.scrollTop) };
      };
      const f = tail('#pane-chat'), t = tail('#pane-chat-detail');
      const sep = document.querySelector('#chat > [data-part="separator"]');
      const sr = sep.getBoundingClientRect();
      const sepX = sr.left + sr.width / 2;
      return {
        bbT: bb.top, barT: bar.top,
        reserve: parseFloat(getComputedStyle(document.getElementById('views')).getPropertyValue('--imp-reserve-bottom')) || 0,
        feedGap: f.gap, feedDist: f.dist, threadGap: t.gap, threadDist: t.dist,
        sepB: sr.bottom, sepX,
        sepHitAbove: document.elementFromPoint(sepX, Math.round(bar.top - 20)) === sep,
        sepHitBelow: document.elementFromPoint(sepX, Math.round((bar.bottom + window.innerHeight) / 2)) === sep,
      };
    `);

    const base = await readTail();
    assert.ok(Math.abs(base.sepB - 900) <= 1, `split divider extends to viewport bottom (${base.sepB})`);
    assert.equal(base.sepHitAbove, true, 'split divider hit-testable above capsule');
    assert.equal(base.sepHitBelow, true, 'split divider hit-testable below capsule');
    assert.ok(base.feedGap >= 4 && base.feedGap <= 24 && base.feedDist <= 2, `base feed tail ${JSON.stringify(base)}`);
    // thread_prompts.ts pads desktop floating-omnibox thread tails with
    // --imp-space-8 (32px) + max(--imp-reserve-bottom, --imp-space-16 [64px]).
    const expectedBaseThreadGap = Math.max(base.reserve, 64) + 32 - base.reserve;
    assert.ok(base.threadGap >= 4 && base.threadGap <= expectedBaseThreadGap + 4 && base.threadDist <= 2, `base thread tail ${JSON.stringify(base)}`);
    await shot('split_thread_1440x900_dark.png');

    // Also verify split divider flanking the capsule is directly hit-testable at capsule mid-Y when resized past capsule edge.
    const sepFlank = await ev<{ hit: boolean }>(`
      const split = document.getElementById('chat');
      const prev = [...split.sizes];
      split.sizes = [0.76, 0.24];
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const sep = split.querySelector(':scope > [data-part="separator"]');
      const sr = sep.getBoundingClientRect();
      const bar = document.querySelector('#workbench-omnibox [data-part="bar"]').getBoundingClientRect();
      const hit = sr.left > bar.right && document.elementFromPoint(sr.left + sr.width / 2, (bar.top + bar.bottom) / 2) === sep;
      split.sizes = prev;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      return { hit };
    `);
    assert.equal(sepFlank.hit, true, 'split divider outside capsule width receives hits at omnibox mid-Y');

    // Multi-line composer growth + target chip + simulated [data-part="active-filters"] + drag-and-drop staged attachment.
    await ev(`
      const box = document.getElementById('workbench-omnibox');
      box.target = { id: 'thread:fl-msg-38', label: 'Thread #38', clearable: true };
      const inp = box.querySelector('[data-part="input"]');
      inp.value = 'Line 1\\nLine 2\\nLine 3\\nLine 4\\nLine 5 growing floating omnibox';
      inp.dispatchEvent(new Event('input', { bubbles: true }));
      const dt = new DataTransfer();
      dt.items.add(new File(['hello floating omnibox'], 'note.txt', { type: 'text/plain' }));
      box.dispatchEvent(new DragEvent('dragover', { bubbles: true, cancelable: true, dataTransfer: dt }));
      box.dispatchEvent(new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: dt }));
    `);
    await waitFor(`Boolean(document.querySelector('.imp-wb-omnibox-meta:not([hidden]) [data-part="attachment-chip"]'))`, 'dropped attachment chip staged');
    await waitFrames(6);
    const grown = await readTail();
    assert.ok(grown.reserve >= base.reserve + 80, `reserve grew with multiline + target + attachment (${base.reserve} -> ${grown.reserve})`);
    assert.ok(grown.feedGap >= 4 && grown.feedGap <= 24 && grown.feedDist <= 2, `grown feed stayed pinned & clear ${JSON.stringify(grown)}`);
    assert.ok(grown.threadGap >= 4 && grown.threadGap <= 40 && grown.threadDist <= 2, `grown thread stayed pinned & clear ${JSON.stringify(grown)}`);

    const metaCheck = await ev<{ bg: string; overlay: string; pe: string; shadow: string; chipHit: boolean; rightOfMetaInViews: boolean }>(`
      const resolveTok = (tok) => { const d = document.createElement('div'); d.style.backgroundColor = tok; document.body.append(d); const c = getComputedStyle(d).backgroundColor; d.remove(); return c; };
      const meta = document.querySelector('.imp-wb-omnibox-meta');
      const chip = meta.querySelector('[data-part="attachment-chip"]');
      const bar = document.querySelector('#workbench-omnibox [data-part="bar"]').getBoundingClientRect();
      const mr = meta.getBoundingClientRect(), cr = chip.getBoundingClientRect();
      const cs = getComputedStyle(meta);
      const views = document.getElementById('views');
      const probeX = Math.min(bar.right - 8, mr.right + 20);
      return {
        bg: cs.backgroundColor, overlay: resolveTok('var(--imp-surface-overlay)'), pe: cs.pointerEvents, shadow: cs.boxShadow,
        chipHit: Boolean(meta.contains(document.elementFromPoint(cr.left + cr.width / 2, cr.top + cr.height / 2))),
        rightOfMetaInViews: mr.right + 16 < bar.right ? Boolean(views.contains(document.elementFromPoint(probeX, mr.top + mr.height / 2))) : true,
      };
    `);
    assert.equal(metaCheck.bg, metaCheck.overlay, 'meta strip uses opaque --imp-surface-overlay');
    assert.equal(metaCheck.pe, 'auto', 'meta strip captures pointer events');
    assert.notEqual(metaCheck.shadow, 'none', 'meta strip elevated with --imp-shadow-2');
    assert.equal(metaCheck.chipHit, true, 'staged attachment chip clickable');
    assert.equal(metaCheck.rightOfMetaInViews, true, 'empty space beside fit-content meta strip passes through');
    await shot('split_thread_1440x900_grown_attach.png');

    // New live message while pinned with grown omnibox stays pinned above floating bar.
    await dsCommit(baseUrl, [
      { PutNode: { id: 'fl-msg-41', tags: ['message'], body: { author: 'lead', seq: 41, created_at: Date.now(), text: 'Fresh live arrival while floating omnibox is expanded.' } } },
    ]);
    await waitFor(`Boolean(document.querySelector('#pane-chat [data-key="fl-msg-41"]'))`, 'live msg-41 mounted');
    await waitFrames(5);
    const afterAppend = await readTail();
    assert.ok(afterAppend.feedGap >= 4 && afterAppend.feedDist <= 2, `live append stayed pinned ${JSON.stringify(afterAppend)}`);

    // Thread activity bar (when visible) clears the floating omnibox without double-padding the thread feed.
    const actCheck = await ev<{ headClear: number; feedReserve: number }>(`
      const act = document.querySelector('#pane-chat-detail .swarm-thread-activity');
      const head = act.querySelector('.swarm-activity-head');
      const lbl = act.querySelector('[data-part="activity-label"]');
      if (lbl) lbl.textContent = 'Working on reply';
      act.hidden = false;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const bb = document.getElementById('pane-bottombar').getBoundingClientRect();
      const hr = head.getBoundingClientRect();
      const feedReserve = parseFloat(getComputedStyle(document.querySelector('#pane-chat-detail imp-feed')).getPropertyValue('--imp-reserve-bottom')) || 0;
      act.hidden = true;
      return { headClear: Math.round(bb.top - hr.bottom), feedReserve };
    `);
    assert.ok(actCheck.headClear >= 4, `thread activity bar clears floating omnibox (${actCheck.headClear}px)`);
    assert.equal(actCheck.feedReserve, 0, 'thread feed avoids double-padding above visible activity bar');

    // Clean up attachment, target chip, and draft; verify real [data-part="active-filters"] strip & upward popups.
    await ev(`
      document.querySelector('.imp-wb-chip-remove')?.click();
      const box = document.getElementById('workbench-omnibox');
      box.target = null;
      const inp = box.querySelector('[data-part="input"]');
      inp.value = '';
      inp.dispatchEvent(new Event('input', { bubbles: true }));
    `);
    await waitFrames(5);

    // At 1024x768 (peeking thread drawer mode, z-index --imp-z-float), floating omnibox still paints above the drawer.
    await setVp(1024, 768, false);
    const peekHit = await ev<{ peeking: boolean; rightBarHit: boolean; drawerB: number; ovX: number }>(`
      const tp = document.getElementById('pane-chat-detail');
      const bar = document.querySelector('#workbench-omnibox [data-part="bar"]');
      const or = bar.getBoundingClientRect(), tr = tp.getBoundingClientRect();
      const x = Math.round(Math.max(tr.left + 12, or.right - 20));
      const y = Math.round((or.top + or.bottom) / 2);
      return {
        peeking: tp.dataset.wbPeeking === 'true',
        rightBarHit: Boolean(bar.contains(document.elementFromPoint(Math.min(x, or.right - 8), y))),
        drawerB: tr.bottom,
        ovX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      };
    `);
    assert.equal(peekHit.peeking, true, '1024x768 uses peeking thread drawer');
    assert.equal(peekHit.rightBarHit, true, 'floating omnibox stays above 1024x768 peeking thread drawer');
    assert.ok(Math.abs(peekHit.drawerB - 768) <= 1 && peekHit.ovX <= 0, `1024x768 drawer geometry ${JSON.stringify(peekHit)}`);
    await new Promise((r) => setTimeout(r, 250));
    await shot('split_thread_1024x768_dark.png');

    // Upward popups (?, >, #, /, @) and attachment picker anchor cleanly above the floating capsule with pointer-events: auto.
    await setVp(1440, 900, false);
    for (const trig of ['?', '>', '#', '/', '@'] as const) {
      await ev(`
        const box = document.getElementById('workbench-omnibox');
        const inp = box.querySelector('[data-part="input"]');
        inp.focus();
        inp.value = ${JSON.stringify(trig)};
        inp.setSelectionRange?.(inp.value.length, inp.value.length);
        inp.dispatchEvent(new Event('input', { bubbles: true }));
      `);
      await waitFor(`Boolean(document.querySelector('#workbench-omnibox [data-part="popup"]:not([hidden])[data-state="open"]'))`, `popup ${trig} open`);
      await waitFrames(2);
      const pop = await ev<{ top: number; bottom: number; left: number; right: number; tbB: number; barT: number; barL: number; barR: number; pe: string; hit: boolean }>(`
        const p = document.querySelector('#workbench-omnibox [data-part="popup"]');
        const pr = p.getBoundingClientRect();
        const br = document.querySelector('#workbench-omnibox [data-part="bar"]').getBoundingClientRect();
        const tbB = document.getElementById('pane-topbar').getBoundingClientRect().bottom;
        return {
          top: pr.top, bottom: pr.bottom, left: pr.left, right: pr.right, tbB,
          barT: br.top, barL: br.left, barR: br.right,
          pe: getComputedStyle(p).pointerEvents,
          hit: Boolean(p.contains(document.elementFromPoint(pr.left + pr.width / 2, pr.top + Math.min(20, pr.height / 2)))),
        };
      `);
      assert.ok(pop.top >= pop.tbB - 0.5 && pop.bottom <= pop.barT + 0.5, `popup ${trig} clipped/overlapping ${JSON.stringify(pop)}`);
      assert.ok(Math.abs(pop.left - pop.barL) <= 2 && Math.abs(pop.right - pop.barR) <= 2, `popup ${trig} aligned to capsule ${JSON.stringify(pop)}`);
      assert.equal(pop.pe, 'auto', `popup ${trig} pointer-events: auto`);
      assert.equal(pop.hit, true, `popup ${trig} receives pointer hits`);
      if (trig === '?') await shot('popup_search_1440x900_dark.png');
    }
    await ev(`
      await window.__impWorkbench.refreshAttachmentSources();
      const inp = document.querySelector('#workbench-omnibox [data-part="input"]');
      inp.value = '';
      inp.dispatchEvent(new Event('input', { bubbles: true }));
    `);
    await waitFor(`Boolean(document.querySelector('#workbench-omnibox [data-part="attach"]:not([hidden])'))`, 'attach button visible');
    await ev(`document.querySelector('#workbench-omnibox [data-part="attach"]')?.click();`);
    await waitFor(`Boolean(document.querySelector('[data-part="attach-picker"]:not([hidden])[data-state="open"]'))`, 'attach picker open');
    const picker = await ev<{ pe: string; hit: boolean; bottom: number; barT: number }>(`
      const p = document.querySelector('[data-part="attach-picker"]');
      const pr = p.getBoundingClientRect();
      const br = document.querySelector('#workbench-omnibox [data-part="bar"]').getBoundingClientRect();
      return { pe: getComputedStyle(p).pointerEvents, hit: Boolean(p.contains(document.elementFromPoint(pr.left + pr.width / 2, pr.top + pr.height / 2))), bottom: pr.bottom, barT: br.top };
    `);
    assert.equal(picker.pe, 'auto', 'attach picker pointer-events: auto');
    assert.equal(picker.hit, true, 'attach picker clickable');
    assert.ok(picker.bottom <= picker.barT + 0.5, 'attach picker anchored above capsule');

    // Active-filter strip (`/?q=message`) mounts inline in #pane-topbar with 0px bottombar reserve growth and stays clickable.
    await cdp.send('Page.navigate', { url: `${baseUrl}/?q=message` });
    await waitFor(`Boolean(document.querySelector('[data-part="active-filters"]:not([hidden]) [data-part="active-filter"]') && document.querySelector('#pane-chat [data-key="fl-msg-40"]'))`, 'active-filters ready');
    await waitFrames(5);
    const af = await ev<{ reserve: number; inTopbar: boolean; inBottombar: boolean; pillHit: boolean; aboveBarInViews: boolean; lastClear: number; topH: number }>(`
      const strip = document.querySelector('[data-part="active-filters"]');
      const pill = strip.querySelector('[data-part="active-filter"]');
      const tb = document.querySelector('#pane-topbar .imp-wb-topbar');
      const bbEl = document.getElementById('pane-bottombar');
      const bb = bbEl.getBoundingClientRect();
      const pr = pill.getBoundingClientRect();
      const sc = document.querySelector('#pane-chat imp-feed imp-scroll');
      sc.scrollTop = sc.scrollHeight;
      await new Promise((r) => requestAnimationFrame(r));
      const items = [...document.querySelectorAll('#pane-chat .imp-feed-item')];
      const last = items[items.length - 1].getBoundingClientRect();
      const views = document.getElementById('views');
      return {
        reserve: parseFloat(getComputedStyle(views).getPropertyValue('--imp-reserve-bottom')) || 0,
        inTopbar: Boolean(tb?.contains(strip)),
        inBottombar: Boolean(bbEl?.contains(strip)),
        pillHit: Boolean(strip.contains(document.elementFromPoint(pr.left + pr.width / 2, pr.top + pr.height / 2))),
        aboveBarInViews: Boolean(views.contains(document.elementFromPoint(bb.left + bb.width / 2, bb.top - 8))),
        lastClear: Math.round(bb.top - last.bottom),
        topH: tb ? tb.getBoundingClientRect().height : 0,
      };
    `);
    assert.equal(af.inTopbar, true, 'active-filters mounted inline in #pane-topbar');
    assert.equal(af.inBottombar, false, 'active-filters absent from #pane-bottombar');
    assert.ok(Math.abs(af.reserve - base.reserve) <= 2, `active-filters kept bottombar reserve flat (${base.reserve} -> ${af.reserve})`);
    assert.equal(af.pillHit, true, 'active-filter pill clickable');
    assert.equal(af.aboveBarInViews, true, 'space directly above floating omnibox stays in #views');
    assert.ok(af.lastClear >= 4, `last filtered message clears floating omnibox (${af.lastClear}px)`);
    await shot('active_filters_1440x900_dark.png');
    // Clear the topbar active-filter pill via real pointer click so Chat stays unfiltered with unchanged chrome height.
    const clrPt = await ev<{ x: number; y: number }>(`
      const r = document.querySelector('[data-part="active-filters"] .imp-wb-active-filter-clear').getBoundingClientRect();
      return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
    `);
    await clickAt(clrPt.x, clrPt.y);
    await waitFor(`Boolean(document.querySelector('[data-part="active-filters"]')?.hidden && document.querySelector('#pane-chat [data-key="fl-msg-41"]'))`, 'active-filter cleared');
    await waitFrames(5);
    const cleared = await ev<{ reserve: number; topH: number }>(`return {
      reserve: parseFloat(getComputedStyle(document.getElementById('views')).getPropertyValue('--imp-reserve-bottom')) || 0,
      topH: document.querySelector('#pane-topbar .imp-wb-topbar')?.getBoundingClientRect().height ?? 0,
    };`);
    assert.ok(Math.abs(cleared.reserve - base.reserve) <= 2, `reserve unchanged after clearing active filter (${cleared.reserve} vs ${base.reserve})`);
    assert.ok(Math.abs(cleared.topH - af.topH) <= 1, `topbar height unchanged after clearing active filter (${af.topH} vs ${cleared.topH})`);

    // Every remaining scrollable view & split detail pane clears the floating omnibox at max scroll (1440x900).
    const panes = [
      { name: 'tasks-list', path: `/?view=tasks&tab=pipeline&task=${encodeURIComponent(taskId)}`, sc: '#pane-tasks .imp-tasks-scroll', padEl: '#pane-tasks .imp-tasks-scroll', last: '#pane-tasks .imp-tasks-content', ready: `Boolean(document.querySelector('#pane-tasks .tp-item-row[data-task-id]') && document.querySelector('#pane-tasks-detail .imp-tasks-detail-footer'))`, checkSep: '#tasks > [data-part="separator"]', docked: true },
      { name: 'tasks-detail', path: null, sc: '#pane-tasks-detail .imp-tasks-detail', padEl: '#pane-tasks-detail .imp-tasks-detail', last: '#pane-tasks-detail .imp-tasks-detail-footer', ready: 'true', checkSep: null, docked: true },
      { name: 'agents-list', path: '/?view=agents', sc: '#agents imp-list.swarm-agents-list', padEl: '#agents imp-list.swarm-agents-list', last: '#agents .swarm-agent-row', ready: `Boolean(document.querySelector('#agents .swarm-agent-row'))`, checkSep: null, docked: false },
      { name: 'agents-detail', path: '/?view=agents&agent=agent-01', sc: '#agents imp-scroll.swarm-agent-detail', padEl: '#agents .swarm-agent-detail > imp-stack', last: '#agents .swarm-agent-detail > imp-stack > *:not([hidden])', ready: `Boolean(document.querySelector('#agents .swarm-agent-detail:not([hidden]) header:not([hidden])'))`, checkSep: null, docked: true },
      { name: 'flywheel', path: '/?view=flywheel', sc: '#flywheel .fw-scroll', padEl: '#flywheel .fw-wrap', last: '#flywheel .fw-wrap > *:not([hidden])', ready: `Boolean(document.querySelector('#flywheel .fw-wrap'))`, checkSep: null, docked: false },
      { name: 'quota', path: '/?view=quota', sc: '#quota imp-models-quota-view', padEl: '#quota imp-models-quota-view', last: '#quota imp-models-quota-view > *:not([hidden]):not(imp-models-quota-drawer)', ready: `Boolean(document.querySelector('#quota imp-models-quota-view'))`, checkSep: null, docked: false },
      { name: 'settings', path: '/?view=settings', sc: '#settings .imp-wb-settings', padEl: '#settings .imp-wb-settings-body', last: '#settings .imp-wb-settings-body > *:not([hidden])', ready: `Boolean(document.querySelector('#settings [data-disc-key="cat:appearance"]'))`, checkSep: null, docked: false },
    ] as const;

    for (const p of panes) {
      if (p.path) {
        await cdp.send('Page.navigate', { url: `${baseUrl}${p.path}` });
        if (p.name === 'settings') {
          await waitFor(`Boolean(window.__impWorkbench?.settingsSnapshot && new URLSearchParams(location.search).get('view') === 'settings')`, 'settings snapshot signal ready');
          await ev(`
            const secs = ${JSON.stringify(dsSampleSettingsSections({ 'ui.theme': 'terminal-one-dark' }))};
            const sig = window.__impWorkbench.settingsSnapshot;
            const norm = (s) => (s && (!Array.isArray(s.sections) || s.sections.length === 0 || (s.sections.length === 1 && s.sections[0]?.id === '__values__'))) ? { ...s, sections: secs } : s;
            if (!sig.__dsPinned) {
              const d = Object.getOwnPropertyDescriptor(sig, 'value');
              Object.defineProperty(sig, 'value', { get: d.get, set: (x) => d.set.call(sig, norm(x)), configurable: true });
              sig.__dsPinned = true;
            }
            sig.value = sig.peek();
          `);
        }
        await waitFor(p.ready, `${p.name} ready`);
        await waitFrames(4);
      }
      const m = await ev<{ padB: number; scrollPadB: number; reserve: number; clear: number; distBottom: number; scB: number; bbT: number; gridRow: string; dockedAttr: boolean; sepB: number | null; ovX: number; scrollH: number; lastTag: string }>(`
        const sc = document.querySelector(${JSON.stringify(p.sc)});
        const padEl = document.querySelector(${JSON.stringify(p.padEl)});
        // Scroll to the bottom until scrollHeight stabilizes (e.g. lazy-mounted Settings sections/chunks).
        let stable = 0;
        let prevH = -1;
        for (let i = 0; i < 60 && stable < 4; i++) {
          sc.scrollTop = sc.scrollHeight;
          sc.dispatchEvent(new Event('scroll'));
          await new Promise((r) => requestAnimationFrame(r));
          const h = sc.scrollHeight;
          const dist = h - sc.clientHeight - sc.scrollTop;
          if (h === prevH && dist <= 1) stable++;
          else stable = 0;
          prevH = h;
        }
        const bb = document.getElementById('pane-bottombar').getBoundingClientRect();
        const reserve = parseFloat(getComputedStyle(sc).getPropertyValue('--imp-reserve-bottom')) || 0;
        const els = [...document.querySelectorAll(${JSON.stringify(p.last)})].filter((e) => e.getBoundingClientRect().height > 0);
        let maxBottom = 0;
        let lastTag = '';
        for (const e of els) {
          const b = e.getBoundingClientRect().bottom;
          if (b > maxBottom) {
            maxBottom = b;
            lastTag = e.tagName + '.' + e.className + (e.getAttribute('data-part') ? '[' + e.getAttribute('data-part') + ']' : '') + (e.getAttribute('data-lazy') ? ':' + e.getAttribute('data-lazy') : '');
          }
        }
        const sep = ${p.checkSep ? `document.querySelector(${JSON.stringify(p.checkSep)})` : 'null'};
        return {
          padB: parseFloat(getComputedStyle(padEl).paddingBottom) || 0,
          scrollPadB: parseFloat(getComputedStyle(sc).scrollPaddingBottom) || 0,
          reserve,
          clear: Math.round(bb.top - maxBottom),
          distBottom: Math.round(sc.scrollHeight - sc.clientHeight - sc.scrollTop),
          scB: sc.getBoundingClientRect().bottom,
          bbT: bb.top,
          gridRow: getComputedStyle(document.getElementById('pane-bottombar')).gridRowStart,
          dockedAttr: document.getElementById('shell').hasAttribute('data-omnibox-docked'),
          sepB: sep ? sep.getBoundingClientRect().bottom : null,
          ovX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          scrollH: sc.scrollHeight,
          lastTag,
        };
      `);
      assert.ok(m.ovX <= 0, `${p.name}: overflow ${m.ovX}`);
      if (p.docked) {
        assert.equal(m.dockedAttr, true, `${p.name}: open drawer docks omnibox`);
        assert.equal(m.gridRow, '3', `${p.name}: docked omnibox sits in grid-row 3`);
        assert.equal(m.reserve, 0, `${p.name}: docked --imp-reserve-bottom resets to 0px`);
        assert.ok(m.scB <= m.bbT + 1, `${p.name}: scroller ends above docked omnibox (${m.scB} vs ${m.bbT})`);
        if (m.sepB !== null) assert.ok(Math.abs(m.sepB - m.bbT) <= 1, `${p.name}: split divider ends at docked omnibox (${m.sepB} vs ${m.bbT})`);
      } else {
        assert.equal(m.dockedAttr, false, `${p.name}: drawer-less pane keeps omnibox floating`);
        assert.ok(Math.abs(m.scB - 900) <= 1, `${p.name}: scroller reaches viewport bottom (${m.scB})`);
        assert.ok(m.reserve > 0 && m.padB >= m.reserve + 8, `${p.name}: paddingBottom ${m.padB} < reserve ${m.reserve} + 8`);
        assert.ok(m.scrollPadB >= m.reserve, `${p.name}: scrollPaddingBottom ${m.scrollPadB} < reserve ${m.reserve}`);
        if (m.sepB !== null) assert.ok(Math.abs(m.sepB - 900) <= 1, `${p.name}: split divider bottom ${m.sepB}`);
      }
      assert.ok(m.distBottom <= 1, `${p.name}: failed to settle at max scroll (${JSON.stringify(m)})`);
      assert.ok(m.clear >= 8, `${p.name}: last visible item obscured at max scroll (${JSON.stringify(m)})`);
      if (p.name === 'tasks-detail') await shot('split_tasks_1440x900_dark.png');
      if (p.name === 'agents-list') {
        // Verify <imp-list> keyboard roving focus (End) scrolls the final row clear of the floating omnibox.
        await ev(`
          const list = document.querySelector('#agents imp-list.swarm-agents-list');
          list.scrollTop = 0;
          list.dispatchEvent(new Event('scroll'));
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          list.querySelector('.swarm-agent-row')?.focus();
        `);
        await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'End', code: 'End' });
        await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'End', code: 'End' });
        await waitFrames(3);
        const endClear = await ev<number>(`
          const ae = document.activeElement;
          const bb = document.getElementById('pane-bottombar').getBoundingClientRect();
          return ae ? Math.round(bb.top - ae.getBoundingClientRect().bottom) : -999;
        `);
        assert.ok(endClear >= 0, `agents-list End-focused row obscured by floating omnibox (clear=${endClear}px)`);
      }
    }
  });

  it('3. preserves docked <= 768px mobile layout (375/443/768) + safe-area/VK and keeps focus & draft across 768px resize', async () => {
    await setVp(1440, 900, false);
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    await waitFor(`Boolean(document.querySelector('#pane-chat [data-key="fl-msg-40"]') && !document.querySelector('#shell')?.hasAttribute('data-plugins-pending'))`, 'chat ready for resize');
    await waitFrames(4);

    // Focus omnibox and enter draft text, then resize 1440 -> 768 -> 443 -> 375 -> 769 -> 1440.
    const draft = 'Keep my draft across the 768px breakpoint';
    await ev(`
      const inp = document.querySelector('#workbench-omnibox [data-part="input"]');
      inp.focus();
      inp.value = ${JSON.stringify(draft)};
      inp.dispatchEvent(new Event('input', { bubbles: true }));
    `);

    for (const [w, h, mobile, wantFloat] of [
      [768, 1024, false, false],
      [443, 862, true, false],
      [375, 812, true, false],
      [769, 900, false, true],
      [1440, 900, false, true],
    ] as const) {
      await setVp(w, h, mobile);
      const s = await ev<{
        ovX: number; bbBg: string; s1: string; bbPe: string; bbBorderTop: number;
        viewsB: number; bbT: number; bbB: number; localReserve: number; shellReserve: number;
        focused: boolean; value: string;
      }>(`
        const resolveTok = (tok) => { const d = document.createElement('div'); d.style.backgroundColor = tok; document.body.append(d); const c = getComputedStyle(d).backgroundColor; d.remove(); return c; };
        const bb = document.getElementById('pane-bottombar');
        const views = document.getElementById('views');
        const shell = document.getElementById('shell');
        const inp = document.querySelector('#workbench-omnibox [data-part="input"]');
        const bcs = getComputedStyle(bb), br = bb.getBoundingClientRect();
        return {
          ovX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          bbBg: bcs.backgroundColor, s1: resolveTok('var(--imp-surface-1)'),
          bbPe: bcs.pointerEvents, bbBorderTop: parseFloat(bcs.borderTopWidth) || 0,
          viewsB: views.getBoundingClientRect().bottom, bbT: br.top, bbB: br.bottom,
          localReserve: parseFloat(getComputedStyle(views).getPropertyValue('--imp-reserve-bottom')) || 0,
          shellReserve: parseFloat(getComputedStyle(shell).getPropertyValue('--imp-reserve-bottom')) || 0,
          focused: document.activeElement === inp,
          value: inp.value,
        };
      `);
      const tag = `${w}x${h}`;
      assert.ok(s.ovX <= 0, `${tag}: overflow ${s.ovX}px`);
      assert.equal(s.focused, true, `${tag}: focus preserved across resize`);
      assert.equal(s.value, draft, `${tag}: draft preserved across resize`);
      if (wantFloat) {
        assert.equal(s.bbBg, 'rgba(0, 0, 0, 0)', `${tag}: floating transparent`);
        assert.equal(s.bbPe, 'none', `${tag}: floating pointer-events: none`);
        assert.equal(s.bbBorderTop, 0, `${tag}: floating no top border`);
        assert.ok(Math.abs(s.viewsB - h) <= 1, `${tag}: views reaches viewport bottom`);
        assert.equal(s.localReserve, s.shellReserve, `${tag}: floating localReserve matches shellReserve`);
      } else {
        assert.equal(s.bbBg, s.s1, `${tag}: docked bottombar uses --imp-surface-1`);
        assert.equal(s.bbPe, 'auto', `${tag}: docked bottombar pointer-events: auto`);
        assert.ok(s.bbBorderTop >= 1, `${tag}: docked bottombar keeps top hairline`);
        assert.ok(Math.abs(s.viewsB - s.bbT) <= 1 && Math.abs(s.bbB - h) <= 1, `${tag}: docked views ends at bottombar.top`);
        assert.equal(s.localReserve, 0, `${tag}: docked localReserve is 0px`);
      }
      if (w === 375) await shot('chat_375x812_dark.png');
      if (w === 443) await shot('chat_443x862_dark.png');
    }

    // Mobile 443x862 safe-area chin (34px) + virtual keyboard (280px) stay docked and flush.
    await setVp(443, 862, true);
    const vk = await ev<{ chinPad: number; vkPad: number; vkBotB: number; navHidden: boolean }>(`
      const r = document.documentElement;
      const bb = document.getElementById('pane-bottombar');
      r.style.setProperty('--imp-inset-bottom', '34px');
      window.dispatchEvent(new Event('resize'));
      await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
      const chinPad = parseFloat(getComputedStyle(bb).paddingBottom) || 0;
      r.style.setProperty('--imp-inset-kb', '280px');
      window.dispatchEvent(new Event('resize'));
      await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
      const vkPad = parseFloat(getComputedStyle(bb).paddingBottom) || 0;
      const vkBotB = Math.round(bb.getBoundingClientRect().bottom);
      const navHidden = document.querySelector('[data-widget="workbench.nav"]')?.dataset.kbHidden === 'true';
      r.style.removeProperty('--imp-inset-bottom');
      r.style.removeProperty('--imp-inset-kb');
      return { chinPad, vkPad, vkBotB, navHidden };
    `);
    assert.equal(vk.chinPad, 34, 'mobile absorbs 34px safe-area chin');
    assert.equal(vk.vkPad, 0, 'mobile drops chin pad when VK opens');
    assert.equal(vk.vkBotB, 862 - 280, 'mobile docks flush on VK top');
    assert.equal(vk.navHidden, true, 'mobile hides nav row when VK opens');

    assert.deepEqual(errors, [], `unexpected runtime/HTTP errors: ${errors.join('; ')}`);
  });

  it('S6: single Brief amber badge, drawer-docked omnibox with explicit target, Tasks 1/2 chords (3 inert), and Explore/Compass layout (1440/851/443 dark+light)', async () => {
    errors.length = 0;
    // Seed a blocked owner-decision task (drives Brief amber badge + blocked_count without red Tasks pill),
    // an in_review task (with 0 live reviewer actors), and a drifted shared-thread Explore workstream.
    const { id: blkId } = await dsSeedTask(baseUrl, {
      title: 'Approve staging rollout',
      status: 'blocked',
      priority: 1,
      blocked_kind: 'decision',
      blocked_reason: 'Pick deployment target',
      tags: ['waiting:human:owner', 'origin:user_chat'],
      created_by: 'human:owner',
      extraBody: {
        source: 'user_chat',
        channel: 'main',
        decision: {
          kind: 'choice',
          question: 'Pick deployment target',
          options: ['staging', 'prod'],
          resume_status: 'in_progress',
        },
      },
    });
    assert.ok(blkId, 'seeded decision task');
    await dsSeedTask(baseUrl, {
      title: 'Blocked on upstream key',
      status: 'blocked',
      priority: 1,
      blocked_reason: 'Waiting for staging key rotation',
    });
    await dsSeedTask(baseUrl, { title: 'Review cache eviction', status: 'in_review', priority: 1 });
    await dsCommit(baseUrl, [
      { PutNode: { id: 's6-drift-root', tags: ['message'], body: { author: 'alice', text: 'Unrelated old drifted chat root message' } } },
      { PutNode: { id: 's6-audit-root', tags: ['message'], body: { author: 'system', title: '[task] task-77 created (P1): Sync health checks by @lead' } } },
    ]);
    const { id: d1Id } = await dsSeedTask(baseUrl, { title: 'UI', status: 'in_progress', priority: 1, origin_message_id: 's6-drift-root' });
    await dsSeedTask(baseUrl, { title: 'Follow-up docs', status: 'blocked', priority: 2, blocked_reason: 'Waiting on UI', origin_message_id: 's6-drift-root', depends_on: d1Id ? [d1Id] : [] });
    await dsSeedTask(baseUrl, { title: 'Check step A', status: 'done', priority: 2, origin_message_id: 's6-audit-root' });
    await dsSeedTask(baseUrl, { title: 'Check step B', status: 'in_progress', priority: 2, origin_message_id: 's6-audit-root' });

    // 1. WorkDrawer docking + explicit target pill across 1440x900, 851x785, and 443x862 (dark + light).
    const readDock = () => ev<{
      docked: boolean; gridRow: string; mainReserve: string; viewsB: number; bbT: number;
      detailB: number | null; targetText: string; targetHidden: boolean; dest: string; aria: string;
      tasksSecHidden: boolean; tasksPriTone: string; briefPri: string; briefTone: string; ovX: number;
    }>(`
      const sh = document.getElementById('shell');
      const bb = document.getElementById('pane-bottombar');
      const vw = document.getElementById('views');
      const det = document.querySelector('#pane-tasks-detail:not([hidden]) .imp-tasks-detail, #pane-brief-detail:not([hidden]), #flywheel imp-drawer[open]');
      const wrap = document.querySelector('.imp-wb-omnibox');
      const box = document.getElementById('workbench-omnibox');
      const tgt = box?.querySelector('[data-part="target"]');
      const tBtn = document.querySelector('[data-slot-id="tasks"]');
      const tPri = tBtn?.querySelector('imp-badge[data-part="count"]');
      const tSec = tBtn?.querySelector('imp-badge[data-part="secondary-count"]');
      const bBtn = document.querySelector('[data-slot-id="brief"]');
      const bPri = bBtn?.querySelector('imp-badge[data-part="count"]');
      return {
        docked: Boolean(sh?.hasAttribute('data-omnibox-docked')),
        gridRow: getComputedStyle(bb).gridRowStart,
        mainReserve: getComputedStyle(sh).getPropertyValue('--_shell-main-reserve-bottom').trim(),
        viewsB: Math.round(vw.getBoundingClientRect().bottom),
        bbT: Math.round(bb.getBoundingClientRect().top),
        detailB: det ? Math.round(det.getBoundingClientRect().bottom) : null,
        targetText: (tgt?.textContent || '').trim(),
        targetHidden: !tgt || tgt.hidden,
        dest: wrap?.dataset.targetDestination || '',
        aria: box?.getAttribute('aria-label') || '',
        tasksSecHidden: !tSec || tSec.hidden,
        tasksPriTone: tPri && !tPri.hidden ? (tPri.getAttribute('data-tone') || '') : '',
        briefPri: bPri && !bPri.hidden ? (bPri.textContent || '').trim() : '',
        briefTone: bPri && !bPri.hidden ? (bPri.getAttribute('data-tone') || '') : '',
        ovX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      };
    `);

    await setVp(1440, 900, false);
    // In Direct-Store mode swarm stays lazy on cold /?view=tasks (no BFF page_badges), so
    // hydrate Brief once first to mount swarm's live briefIndicator + L1 badge cache, then
    // navigate into the Tasks WorkDrawer and verify the single amber Brief badge stays visible.
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=brief` });
    await waitFor(`Boolean(document.querySelector('[data-slot-id="brief"] imp-badge[data-part="count"]:not([hidden])'))`, 'S6 Brief amber badge hydrated');
    assert.equal(await ev<string>(`return document.querySelector('[data-slot-id="brief"] imp-badge[data-part="count"]')?.getAttribute('data-tone') || '';`), 'warn', 'S6 Brief badge is amber warn');
    await ev(`await new Promise((r) => setTimeout(r, 250));`);
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=tasks&tab=pipeline&task=${encodeURIComponent(taskId)}` });
    await waitFor(`Boolean(document.querySelector('#pane-tasks .tp-item-row[data-task-id]') && document.querySelector('#pane-tasks-detail .imp-tasks-detail-footer'))`, 'S6 tasks WorkDrawer ready');
    await waitFrames(5);

    for (const [w, h, mob] of [[1440, 900, false], [851, 785, false], [443, 862, true]] as const) {
      await setVp(w, h, mob);
      await waitFrames(4);
      const d = await readDock();
      assert.ok(d.ovX <= 0, `WorkDrawer ${w}x${h} overflow=${d.ovX}`);
      assert.equal(d.gridRow, '3', `WorkDrawer ${w}x${h} omnibox docked in grid-row 3`);
      assert.equal(d.mainReserve, '0px', `WorkDrawer ${w}x${h} --_shell-main-reserve-bottom=0px`);
      assert.ok(d.viewsB <= d.bbT + 1, `WorkDrawer ${w}x${h} #views (${d.viewsB}) <= bottombar.top (${d.bbT})`);
      if (d.detailB !== null) assert.ok(d.detailB <= d.bbT + 1, `WorkDrawer ${w}x${h} detail (${d.detailB}) <= bottombar.top (${d.bbT})`);
      assert.equal(d.targetHidden, false, `WorkDrawer ${w}x${h} shows explicit target pill`);
      assert.match(d.targetText, new RegExp(`Reply to ${taskId}`), `WorkDrawer ${w}x${h} target text`);
      assert.match(d.dest, new RegExp(`Reply to ${taskId}`), `WorkDrawer ${w}x${h} data-target-destination`);
      assert.match(d.aria, new RegExp(`Omnibox \u2014 Reply to ${taskId}`), `WorkDrawer ${w}x${h} aria-label`);
      assert.equal(d.tasksSecHidden, true, `WorkDrawer ${w}x${h} Tasks has 0 red secondary badge`);
      assert.notEqual(d.tasksPriTone, 'danger', `WorkDrawer ${w}x${h} Tasks primary badge is never danger`);
      assert.notEqual(d.tasksPriTone, 'warn', `WorkDrawer ${w}x${h} Tasks primary badge is never warn`);
      if (d.briefPri) assert.equal(d.briefTone, 'warn', `WorkDrawer ${w}x${h} Brief badge is amber warn`);
      await shot(`s6_workdrawer_${w}x${h}_dark.png`);
      if (w === 1440) {
        await ev(`const T = await import('@imp/theme'); T.setTheme({ theme: 'default', scheme: 'light' }, { persist: false });`);
        await waitFrames(3);
        await shot(`s6_workdrawer_${w}x${h}_light.png`);
        await ev(`const T = await import('@imp/theme'); T.setTheme({ theme: 'terminal-one-dark', scheme: 'dark' }, { persist: false });`);
        await waitFrames(2);
      }
    }

    // 2a. Closing WorkDrawer in place on desktop (default motion, slide-out animation) undocks immediately
    //     with no stale `Message #main` pill and stays floating in grid-row 2 after #pane-tasks-detail hides.
    await setVp(1440, 900, false);
    await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'no-preference' }] });
    await waitFrames(4);
    assert.equal((await readDock()).docked, true, 'WorkDrawer docked before in-place close');
    const midClose = await ev<{ docked: boolean; targetHidden: boolean; slideState: string }>(`
      window.__impWorkbench.closeDetail();
      await Promise.resolve();
      await Promise.resolve();
      const tgt = document.querySelector('#workbench-omnibox [data-part="target"]');
      return {
        docked: Boolean(document.getElementById('shell')?.hasAttribute('data-omnibox-docked')),
        targetHidden: !tgt || tgt.hidden,
        slideState: document.getElementById('pane-tasks-detail')?.dataset.slideState || '',
      };
    `);
    assert.equal(midClose.docked, false, `WorkDrawer undocks immediately on close (slideState=${midClose.slideState})`);
    assert.equal(midClose.targetHidden, true, 'no Message #main pill flash during WorkDrawer exit slide');
    await waitFor(`Boolean(document.getElementById('pane-tasks-detail')?.hidden) && !document.getElementById('pane-tasks-detail')?.dataset.slideState`, 'WorkDrawer exit slide settled');
    await waitFrames(4);
    const closedInPlace = await readDock();
    assert.equal(await ev<string>(`return document.getElementById('shell')?.dataset.view || '';`), 'tasks');
    assert.equal(closedInPlace.docked, false, 'in-place WorkDrawer close keeps omnibox undocked');
    assert.equal(closedInPlace.gridRow, '2', 'in-place WorkDrawer close restores grid-row 2');
    assert.equal(closedInPlace.targetHidden, true, 'in-place WorkDrawer close hides target pill');
    assert.notEqual(closedInPlace.mainReserve, '0px', 'in-place WorkDrawer close restores floating main reserve');
    // Reopen WorkDrawer so step 2b exercises switching to Chat with an open warm-mounted drawer.
    await ev(`window.__impWorkbench.openDetail(${JSON.stringify(taskId)});`);
    await waitFor(`document.getElementById('shell')?.hasAttribute('data-omnibox-docked') && !document.getElementById('pane-tasks-detail')?.hidden`, 'WorkDrawer reopened');
    await waitFrames(3);

    // 2b. Switching to Chat via nav with warm-mounted Tasks drawer restores floating grid-row 2 & hides omni pill.
    await ev(`document.querySelector('[data-slot-id="chat"]')?.click();`);
    await waitFor(`document.getElementById('shell')?.dataset.view === 'chat'`, 'switched to chat');
    await waitFrames(4);
    const chatAfter = await readDock();
    assert.equal(chatAfter.docked, false, 'warm-mounted hidden Tasks drawer must not dock Chat');
    assert.equal(chatAfter.gridRow, '2', 'Chat omnibox stays floating in grid-row 2');
    assert.equal(chatAfter.targetHidden, true, 'Chat resting omnibox keeps target pill hidden');
    assert.equal(chatAfter.dest, 'Message #main', 'Chat tracks explicit data-target-destination');

    // 3. Explore titles (no drifted root, no raw [task] prefix) + Compass non-overlap at 1440/851/443.
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=tasks&tab=explore&lens=map&horizon=now` });
    await waitFor(`Boolean(document.querySelector('#pane-tasks .imp-tasks-workstream'))`, 'S6 Explore ready');
    await waitFrames(5);
    for (const [w, h, mob] of [[1440, 900, false], [851, 785, false], [443, 862, true]] as const) {
      await setVp(w, h, mob);
      await waitFrames(4);
      const ex = await ev<{ titles: string[]; overlaps: string[]; ovX: number; centered: string[] }>(`
        const titles = [...document.querySelectorAll('#pane-tasks .imp-tasks-ws-head .imp-tasks-focus-title')].map((e) => (e.textContent || '').trim());
        const overlaps = [];
        const centered = [];
        for (const head of document.querySelectorAll('#pane-tasks .imp-tasks-ws-head')) {
          const kids = [...head.children].filter((el) => {
            const r = el.getBoundingClientRect();
            return r.width > 0 && r.height > 0;
          });
          for (let i = 0; i < kids.length; i++) {
            for (let j = i + 1; j < kids.length; j++) {
              const a = kids[i].getBoundingClientRect(), b = kids[j].getBoundingClientRect();
              if (a.left < b.right - 1 && b.left < a.right - 1 && a.top < b.bottom - 1 && b.top < a.bottom - 1) {
                overlaps.push(kids[i].className + ' vs ' + kids[j].className);
              }
            }
          }
          const tog = head.querySelector('.imp-tasks-ws-toggle');
          const tw = tog?.querySelector('.imp-tasks-ws-title-wrap');
          if (tog && tw && tw.getBoundingClientRect().left - tog.getBoundingClientRect().left > 2) {
            centered.push((tw.textContent || '').trim());
          }
        }
        return { titles, overlaps, centered, ovX: document.documentElement.scrollWidth - document.documentElement.clientWidth };
      `);
      assert.ok(ex.ovX <= 0, `Explore ${w}x${h} overflow=${ex.ovX}`);
      assert.ok(ex.titles.every((t) => !t.toLowerCase().startsWith('[task]')), `Explore ${w}x${h} leaked [task]: ${ex.titles.join(' | ')}`);
      assert.ok(ex.titles.every((t) => !t.includes('Unrelated old drifted chat root')), `Explore ${w}x${h} leaked drifted root: ${ex.titles.join(' | ')}`);
      assert.deepEqual(ex.overlaps, [], `Explore ${w}x${h} header pill overlaps`);
      assert.deepEqual(ex.centered, [], `Explore ${w}x${h} non-left-aligned titles`);
      await shot(`s6_explore_${w}x${h}_dark.png`);
    }

    // 4. Pipeline (1440x900) shows labeled controls + separated in_review vs live reviewers + Brief amber badge (when cached/hydrated).
    await setVp(1440, 900, false);
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=tasks&tab=pipeline` });
    await waitFor(`Boolean(document.querySelector('#pane-tasks .tp-lane-btn-label'))`, 'S6 Pipeline ready');
    await waitFrames(4);
    await shot('s6_pipeline_1440x900_dark.png');

    // 5. Tasks binds only 1/2 (3 inert); standalone Flywheel inline <imp-drawer> docks omnibox and ignores 1/2.
    const pressKey = async (k: string) => {
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: k, code: `Digit${k}`, text: k });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: k, code: `Digit${k}` });
    };
    await ev(`document.activeElement?.blur?.();`);
    await pressKey('2');
    await waitFor(`new URLSearchParams(location.search).get('tab') === 'explore'`, 'chord 2 -> Explore');
    await pressKey('3');
    await waitFrames(2);
    assert.equal(await ev<string | null>(`return new URLSearchParams(location.search).get('tab');`), 'explore', 'chord 3 is inert on Tasks');
    await pressKey('1');
    await waitFor(`new URLSearchParams(location.search).get('tab') === 'pipeline'`, 'chord 1 -> Pipeline');

    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=flywheel` });
    await waitFor(`Boolean(document.querySelector('#flywheel .fw-wrap')?.textContent?.includes('Project Health') && document.querySelector('#flywheel imp-drawer'))`, 'S6 Flywheel settled');
    await waitFrames(4);
    const hasFwDrawer = await ev<boolean>(`
      const d = document.querySelector('#flywheel imp-drawer');
      if (!d || typeof d.show !== 'function') return false;
      d.show();
      return true;
    `);
    assert.equal(hasFwDrawer, true, 'Flywheel view exposes upgraded <imp-drawer>');
    await waitFrames(4);
    const hd = await readDock();
    assert.equal(hd.docked, true, 'Flywheel inline imp-drawer docks omnibox');
    assert.equal(hd.gridRow, '3', 'Flywheel inline imp-drawer moves omnibox to grid-row 3');
    assert.equal(hd.mainReserve, '0px', 'Flywheel inline imp-drawer resets --_shell-main-reserve-bottom to 0px');
    assert.equal(hd.targetHidden, false, 'Flywheel inline imp-drawer shows explicit destination pill');
    assert.equal(hd.dest, 'Message #main', 'Flywheel inline imp-drawer names #main destination');
    await shot('s6_health_drawer_1440x900_dark.png');
    await ev(`document.querySelector('#flywheel imp-drawer')?.close('programmatic');`);
    await waitFrames(4);
    const hc = await readDock();
    assert.equal(hc.docked, false, 'closing Flywheel drawer restores floating omnibox');
    assert.equal(hc.gridRow, '2', 'closing Flywheel drawer returns omnibox to grid-row 2');
    const fwFocus = await ev<{ inWrap: boolean; fwWhen: boolean | null }>(`
      const wrap = document.querySelector('#flywheel .fw-wrap');
      const btn = [...(wrap?.querySelectorAll('button:not([disabled]), [role="tab"], [tabindex="0"]') ?? [])]
        .find((el) => { const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0 && !el.closest('[hidden],[inert]'); });
      btn?.focus();
      const ae = document.activeElement;
      const ke = window.__impWorkbench?.keyEngine;
      return {
        inWrap: Boolean(wrap && ae && wrap.contains(ae)),
        fwWhen: typeof ke?.evaluateWhen === 'function' ? Boolean(ke.evaluateWhen("view.id == 'flywheel'", ae)) : null,
      };
    `);
    assert.equal(fwFocus.inWrap, true, 'focus must sit inside #flywheel .fw-wrap before pressing 1/2');
    if (fwFocus.fwWhen !== null) assert.equal(fwFocus.fwWhen, true, 'standalone Flywheel has native view.id == flywheel');
    await pressKey('1');
    await pressKey('2');
    await waitFrames(2);
    assert.equal(await ev<string | null>(`return new URLSearchParams(location.search).get('view');`), 'flywheel', 'chords 1/2 do not hijack standalone Flywheel into Tasks');

    // 6. Brief view shows single amber badge (0 red Tasks pill) & Brief detail drawer docks omnibox with explicit destination.
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=brief` });
    await waitFor(`document.getElementById('shell')?.dataset.view === 'brief' && !document.getElementById('shell')?.hasAttribute('data-plugins-pending')`, 'S6 Brief ready');
    await waitFrames(6);
    await waitFor(`Boolean(document.querySelector('[data-slot-id="brief"] imp-badge[data-part="count"]:not([hidden])'))`, 'S6 Brief amber badge visible');
    const briefBadges = await readDock();
    assert.equal(briefBadges.tasksSecHidden, true, 'Brief view: Tasks has 0 red secondary badge');
    assert.ok(Number(briefBadges.briefPri) >= 1, `Brief view: expected amber decide badge >= 1, got ${JSON.stringify(briefBadges)}`);
    assert.equal(briefBadges.briefTone, 'warn', 'Brief view: badge tone is amber warn');
    await waitFor(`Boolean(document.querySelector('#pane-brief [data-item-id], #pane-brief [data-brief-id]'))`, 'S6 Brief items rendered');
    const firstBriefItem = await ev<string>(`
      const els = [...document.querySelectorAll('#pane-brief [data-item-id], #pane-brief [data-brief-id]')];
      const el = els.find((e) => (e.textContent || '').includes('Approve staging rollout')) || els[0];
      return el?.getAttribute('data-item-id') || el?.getAttribute('data-brief-id') || '';
    `);
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=brief&item=${encodeURIComponent(firstBriefItem || blkId)}` });
    await waitFor(`document.getElementById('shell')?.dataset.view === 'brief' && document.getElementById('shell')?.hasAttribute('data-omnibox-docked') && Boolean(document.querySelector('#pane-brief-detail')?.textContent?.includes('Pick deployment target'))`, 'S6 Brief detail hydrated & docked');
    await waitFrames(6);
    for (const [w, h, mob] of [[1440, 900, false], [851, 785, false]] as const) {
      await setVp(w, h, mob);
      await waitFrames(4);
      const bd = await readDock();
      assert.equal(bd.docked, true, `Brief detail ${w}x${h} docks omnibox`);
      assert.equal(bd.gridRow, '3', `Brief detail ${w}x${h} grid-row 3`);
      assert.equal(bd.mainReserve, '0px', `Brief detail ${w}x${h} --_shell-main-reserve-bottom=0px`);
      assert.ok(bd.viewsB <= bd.bbT + 1, `Brief detail ${w}x${h} #views (${bd.viewsB}) <= bottombar.top (${bd.bbT})`);
      assert.equal(bd.targetHidden, false, `Brief detail ${w}x${h} shows explicit destination pill`);
      assert.ok(bd.dest.length > 0, `Brief detail ${w}x${h} non-empty destination`);
      if (w === 1440) await shot('s6_brief_detail_1440x900_dark.png');
    }

    assert.deepEqual(errors, [], `S6 unexpected runtime/HTTP errors: ${errors.join('; ')}`);
  });
});
