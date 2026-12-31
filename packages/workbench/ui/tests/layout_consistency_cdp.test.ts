// Real-server CDP regression test for unified full-bleed scroll planes, surface hierarchy,
// 16px gutters, centered desktop measures, empty-state margins, and safe-area insets across
// all first-party Workbench views and detail sub-views (task-218).

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import { dsCommit, dsSeedReply, dsSeedTask } from '../../../../clients/web/tests/direct_store_seed.ts';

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

interface ViewProbe {
  readonly vw: number;
  readonly vh: number;
  readonly docOv: number;
  readonly scOv: number;
  readonly railDisplay: string;
  readonly viewsL: number;
  readonly viewsR: number;
  readonly tbB: number;
  readonly bbT: number;
  readonly bbB: number;
  readonly pane: { l: number; r: number; t: number; b: number; bg: string };
  readonly sc: { l: number; r: number; t: number; b: number; borders: number[]; gutter: string };
  readonly slotChildBorderStart: number;
  readonly slotChildBg: string;
  readonly s1: string;
  readonly s2: string;
  readonly contentW: number | null;
}

describe('cross-view layout consistency CDP (task-218)', { skip: SKIP }, () => {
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
  const waitFor = async (expr: string, label: string, ms = 8000): Promise<void> => {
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
    await ev('document.querySelector("#shell")?.measure?.(); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
  };

  before(async () => {
    assert.ok(CHROME && IMP_BIN);
    const port = await allocPort();
    baseUrl = `http://127.0.0.1:${port}`;
    srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-lc-s-'));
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

    const cPort = await allocPort();
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-lc-c-'));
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
    await cdp.send('Network.setBypassServiceWorker', { bypass: true });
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

  it('keeps every view scroller full-bleed, unboxed, surface-aligned, and overflow-free across 375/443/1440 (dark & light)', async () => {
    const { id: msgId } = await dsSeedReply(baseUrl, { body: 'Layout root message', channel: 'main' });
    await dsSeedReply(baseUrl, { body: 'Layout thread reply', channel: 'main', thread_id: msgId });
    const { id: taskId } = await dsSeedTask(baseUrl, { title: 'Layout check task', status: 'in_progress' });
    await dsCommit(baseUrl, [
      { PutNode: { id: 'agent:alpha', tags: ['actor', 'agent', 'role:lead'], body: { name: 'alpha', spec: { role: 'lead', model: 'model-a' }, meta: { status: 'idle', heartbeat_ms: Date.now() } } } },
    ]);

    const views = [
      { name: 'chat', path: '/', pane: '#pane-chat', sc: '#pane-chat imp-feed imp-scroll', content: '#pane-chat .imp-feed-log', maxW: 760, split: false, flushTop: true, ready: `Boolean(document.querySelector('#pane-chat article[data-message-id]'))` },
      { name: 'thread', path: `/?view=chat&thread=${encodeURIComponent(msgId)}`, pane: '#pane-chat-detail', sc: '#pane-chat-detail imp-feed imp-scroll', content: null, maxW: 0, split: true, flushTop: false, ready: `Boolean(document.querySelectorAll('#pane-chat-detail .swarm-thread[data-open="true"] article[data-message-id]').length >= 2 && !document.querySelector('#pane-chat-detail .swarm-history-offline:not([hidden])'))` },
      { name: 'agents', path: '/?view=agents', pane: '#pane-agents', sc: '#pane-agents imp-list.swarm-agents-list', content: '#pane-agents .swarm-agent-row', maxW: 832, split: false, flushTop: true, ready: `Boolean(document.querySelector('#pane-agents .swarm-agent-row'))` },
      { name: 'agent-detail', path: '/?view=agents&agent=alpha', pane: '#pane-agents-detail', sc: '#pane-agents-detail imp-scroll.swarm-agent-detail', content: '#pane-agents-detail .swarm-agent-detail > imp-stack', maxW: 832, split: true, flushTop: false, ready: `Boolean(document.querySelector('#pane-agents-detail .swarm-agent-detail:not([hidden]) header:not([hidden])'))` },
      { name: 'tasks', path: '/?view=tasks&tab=pipeline', pane: '#pane-tasks', sc: '#pane-tasks .imp-tasks-scroll', content: '#pane-tasks .imp-tasks-content', maxW: 800, split: false, flushTop: true, ready: `Boolean(document.querySelector('#pane-tasks .tp-item-row[data-task-id]'))` },
      { name: 'task-detail', path: `/?view=tasks&tab=pipeline&task=${encodeURIComponent(taskId)}`, pane: '#pane-tasks-detail', sc: '#pane-tasks-detail .imp-tasks-detail', content: '#pane-tasks-detail .imp-tasks-detail-head', maxW: 800, split: true, flushTop: true, ready: `Boolean(document.querySelector('#pane-tasks-detail .imp-tasks-detail-title'))` },
      { name: 'flywheel', path: '/?view=flywheel', pane: '#flywheel', sc: '#flywheel .fw-scroll', content: '#flywheel .fw-wrap', maxW: 1200, split: false, flushTop: true, ready: `Boolean(document.querySelector('#flywheel .fw-wrap'))` },
      { name: 'quota', path: '/?view=quota', pane: '#pane-quota', sc: '#pane-quota imp-models-quota-view', content: '#pane-quota [data-part="content"]', maxW: 1168, split: false, flushTop: true, ready: `Boolean(document.querySelector('#pane-quota imp-models-quota-view'))` },
      { name: 'settings', path: '/?view=settings', pane: '#settings', sc: '#settings .imp-wb-settings', content: '#settings .imp-wb-settings-body', maxW: 832, split: false, flushTop: true, ready: `Boolean(document.querySelector('#settings [data-disc-key]'))` },
    ] as const;

    const vps = [[375, 812, true], [443, 862, true], [1440, 900, false]] as const;
    for (const v of views) {
      await setVp(1440, 900, false);
      await cdp.send('Page.navigate', { url: `${baseUrl}${v.path}` });
      await waitFor(v.ready, `${v.name} ready`);
      for (const [w, h, mobile] of vps) {
        await setVp(w, h, mobile);
        for (const scheme of ['dark', 'light'] as const) {
          const p = await ev<ViewProbe>(`
            document.documentElement.dataset.scheme = ${JSON.stringify(scheme)};
            await new Promise((r) => requestAnimationFrame(r));
            const resolveBg = (tok) => { const d = document.createElement('div'); d.style.backgroundColor = tok; document.body.append(d); const c = getComputedStyle(d).backgroundColor; d.remove(); return c; };
            const pane = document.querySelector(${JSON.stringify(v.pane)});
            const sc = document.querySelector(${JSON.stringify(v.sc)});
            const child = pane.querySelector(':scope > .imp-wb-slot > *');
            const pr = pane.getBoundingClientRect(), sr = sc.getBoundingClientRect();
            const vr = document.querySelector('#views').getBoundingClientRect();
            const scs = getComputedStyle(sc), ccs = getComputedStyle(child);
            const ce = ${v.content ? `document.querySelector(${JSON.stringify(v.content)})` : 'null'};
            const bbr = document.querySelector('#pane-bottombar').getBoundingClientRect();
            return {
              vw: window.innerWidth,
              vh: window.innerHeight,
              docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
              scOv: sc.scrollWidth - sc.clientWidth,
              railDisplay: getComputedStyle(document.querySelector('#pane-rail')).display,
              viewsL: vr.left, viewsR: vr.right,
              tbB: document.querySelector('#pane-topbar').getBoundingClientRect().bottom,
              bbT: bbr.top,
              bbB: bbr.bottom,
              docked: document.querySelector('#shell').hasAttribute('data-omnibox-docked'),
              pane: { l: pr.left, r: pr.right, t: pr.top, b: pr.bottom, bg: getComputedStyle(pane).backgroundColor },
              sc: {
                l: sr.left, r: sr.right, t: sr.top, b: sr.bottom,
                borders: [scs.borderTopWidth, scs.borderRightWidth, scs.borderBottomWidth, scs.borderLeftWidth].map((x) => parseFloat(x) || 0),
                gutter: scs.scrollbarGutter,
              },
              slotChildBorderStart: parseFloat(ccs.borderInlineStartWidth) || 0,
              slotChildBg: ccs.backgroundColor,
              s1: resolveBg('var(--imp-surface-1)'),
              s2: resolveBg('var(--imp-surface-2)'),
              contentW: ce && !ce.hidden ? ce.getBoundingClientRect().width : null,
            };
          `);
          const tag = `${v.name} ${w}x${h} ${scheme}`;
          assert.ok(p.docOv <= 0 && p.scOv <= 0, `${tag}: overflow doc=${p.docOv} sc=${p.scOv}`);
          if (mobile) {
            assert.equal(p.railDisplay, 'none', `${tag}: hidden #pane-rail must collapse`);
            assert.ok(Math.abs(p.viewsL) <= 0.5 && Math.abs(p.viewsR - p.vw) <= 0.5, `${tag}: #views edge-to-edge (${p.viewsL}..${p.viewsR}/${p.vw})`);
          }
          assert.ok(Math.abs(p.sc.l - p.pane.l) <= 0.5 && Math.abs(p.sc.r - p.pane.r) <= 0.5, `${tag}: scroller X ${JSON.stringify(p.sc)} vs pane ${JSON.stringify(p.pane)}`);
          // Non-chat desktop split detail drawers dock #pane-bottombar into grid-row 3
          // (`[data-omnibox-docked]`); primary desktop views float it over the pane.
          const floating = w > 768 && !p.docked;
          if (w > 768 && !v.split) assert.equal(p.docked, false, `${tag}: primary desktop view must float bottombar`);
          const wantPaneB = floating ? p.vh : p.bbT;
          assert.ok(Math.abs(p.sc.b - p.pane.b) <= 0.5 && Math.abs(p.pane.b - wantPaneB) <= 1, `${tag}: scroller bottom ${p.sc.b} pane=${p.pane.b} want=${wantPaneB} bb=${p.bbT}..${p.bbB} docked=${p.docked}`);
          if (floating) assert.ok(p.pane.b > p.bbT + 20 && Math.abs(p.bbB - p.vh) <= 1, `${tag}: desktop pane must extend behind floating bottombar`);
          assert.ok(Math.abs(p.pane.t - p.tbB) <= 1, `${tag}: pane top ${p.pane.t} vs topbar ${p.tbB}`);
          if (v.flushTop) assert.ok(Math.abs(p.sc.t - p.pane.t) <= 0.5, `${tag}: scroller top ${p.sc.t} vs pane ${p.pane.t}`);
          assert.deepEqual(p.sc.borders, [0, 0, 0, 0], `${tag}: scroller must be unboxed`);
          assert.equal(p.sc.gutter, 'stable', `${tag}: scrollbar-gutter`);
          const wantBg = v.split && !mobile ? p.s1 : p.s2;
          assert.equal(p.pane.bg, wantBg, `${tag}: pane surface`);
          if (p.slotChildBg !== 'rgba(0, 0, 0, 0)') assert.equal(p.slotChildBg, wantBg, `${tag}: slot child surface`);
          assert.equal(p.slotChildBorderStart, 0, `${tag}: no duplicate split border-inline-start`);
          if (!mobile && p.contentW !== null && v.maxW > 0) {
            assert.ok(p.contentW <= v.maxW + 0.5, `${tag}: content width ${p.contentW} > ${v.maxW}`);
          }
        }
      }
    }

    // Desktop 1440x900 header/filter-bar alignment with centered 52rem scroll content.
    await setVp(1440, 900, false);
    const settingsAlign = await ev<[number, number]>(`
      const h = document.querySelector('.imp-wb-settings-head-inner').getBoundingClientRect();
      const b = document.querySelector('.imp-wb-settings-body').getBoundingClientRect();
      return [Math.abs(h.left - b.left), Math.abs(h.right - b.right)];
    `);
    assert.ok(settingsAlign[0] <= 0.5 && settingsAlign[1] <= 0.5, `settings head/body mismatch: ${settingsAlign}`);

    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=agents&q=alpha` });
    await waitFor(`Boolean(document.querySelector('#agents .swarm-agent-row') && document.querySelector('[data-part="active-filters"]:not([hidden]) [data-part="active-filter"][data-scope-id="agents"]'))`, 'filtered agents');
    assert.equal(await ev<boolean>(`const b = document.querySelector('#agents imp-filter-box'); return !b || b.hidden || !b.open || b.getBoundingClientRect().height === 0;`), true, 'agents inline filter bar stays hidden in shell');

    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=tasks&tab=pipeline&q=Layout` });
    await waitFor(`Boolean(document.querySelector('#pane-tasks .tp-item-row[data-task-id]') && document.querySelector('[data-part="active-filters"]:not([hidden]) [data-part="active-filter"][data-scope-id="tasks"]'))`, 'filtered tasks');
    assert.equal(await ev<boolean>(`const b = document.querySelector('#pane-tasks imp-filter-box'); return !b || b.hidden || !b.open || b.getBoundingClientRect().height === 0;`), true, 'tasks inline filter bar stays hidden in shell');

    // Narrow 375x812 empty-state inline margin >= 16px on Agents, Chat, and Tasks.
    await setVp(375, 812, true);
    for (const [path, sel] of [
      ['/?view=agents&q=zzz-none', '#agents .swarm-agents-state:not([hidden])'],
      ['/?q=zzz-none', '#pane-chat .swarm-feed-state:not([hidden])'],
      ['/?view=tasks&tab=pipeline&q=zzz-none', '#pane-tasks .imp-tasks-empty-state'],
    ] as const) {
      await cdp.send('Page.navigate', { url: `${baseUrl}${path}` });
      await waitFor(`Boolean(document.querySelector(${JSON.stringify(sel)}))`, `empty ${path}`);
      const m = await ev<[number, number]>(`const r = document.querySelector(${JSON.stringify(sel)}).getBoundingClientRect(); return [r.left, window.innerWidth - r.right];`);
      assert.ok(m[0] >= 15.5 && m[1] >= 15.5, `${path}: empty-state margins ${m}`);
    }

    // Quota safe-area inset: no double-pad inside imp-shell, preserved standalone.
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=quota` });
    await waitFor(`Boolean(document.querySelector('#quota imp-models-quota-view'))`, 'quota inset');
    const insets = await ev<{ inShell: number; standalone: number }>(`
      document.documentElement.style.setProperty('--imp-inset-bottom', '34px');
      const inShell = parseFloat(getComputedStyle(document.querySelector('#quota imp-models-quota-view')).paddingBottom);
      const solo = document.createElement('imp-models-quota-view');
      document.body.append(solo);
      const standalone = parseFloat(getComputedStyle(solo).paddingBottom);
      solo.remove();
      document.documentElement.style.removeProperty('--imp-inset-bottom');
      return { inShell, standalone };
    `);
    assert.equal(inShellExpected(insets.inShell, insets.standalone), true, `quota insets: ${JSON.stringify(insets)}`);
    assert.deepEqual(errors, [], `unexpected runtime/HTTP errors: ${errors.join('; ')}`);
  });
});

function inShellExpected(inShell: number, standalone: number): boolean {
  // quota.css uses --imp-space-8 (32px) base padding-block-end; standalone adds --imp-inset-bottom (34px).
  return Math.round(inShell) === 32 && Math.round(standalone) === 66;
}
