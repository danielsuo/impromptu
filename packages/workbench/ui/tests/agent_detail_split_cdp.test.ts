// Real-server CDP regression test for the responsive Agents list-detail side pane
// (`swarm.agents` + `swarm.agent_detail` inside `.imp-wb-page-split`, task-fw-919267dc11ae0739).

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
const SHOTS_DIR = process.env['IMP_SAVE_SHOTS_DIR']?.trim() || '';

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

describe('Agents responsive list-detail side pane CDP (task-fw-919267dc11ae0739)', { skip: SKIP }, () => {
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
    await ev('document.querySelector("#shell")?.measure?.(); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
  };
  const saveShot = async (name: string): Promise<void> => {
    if (!SHOTS_DIR) return;
    mkdirSync(SHOTS_DIR, { recursive: true });
    await ev('await new Promise((r) => setTimeout(r, 220));');
    const res = await cdp.send('Page.captureScreenshot', { format: 'png' });
    const data = res['data'];
    if (typeof data === 'string') writeFileSync(join(SHOTS_DIR, `${name}.png`), Buffer.from(data, 'base64'));
  };

  before(async () => {
    assert.ok(CHROME && IMP_BIN);
    const port = await allocPort();
    baseUrl = `http://127.0.0.1:${port}`;
    srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-ads-s-'));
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
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-ads-c-'));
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

  it('docks agent & human detail across 1680/1440/1024/443/375 with scroll, selection, Escape, resize persistence, mobile dialog, swipe-back & delete', async () => {
    const now = Date.now();
    const rootMsg = await postJson('/api/reply', { body: 'Keep this chat thread pinned', channel: 'main' });
    const threadId = String((rootMsg['message'] as { id?: string } | undefined)?.id ?? rootMsg['id'] ?? '');
    assert.ok(threadId, 'missing thread id');

    const taskRes = await postJson('/api/tasks', {
      title: 'Verify responsive agent detail side pane',
      status: 'in_progress',
      owner: 'agent:alpha',
    });
    const taskId = String((taskRes['task'] as { id?: string } | undefined)?.id ?? taskRes['id'] ?? '');
    assert.ok(taskId, 'missing task id');

    const ops: Array<Record<string, unknown>> = [
      {
        PutNode: {
          id: 'agent:alpha',
          tags: ['actor', 'agent', 'role:lead'],
          body: {
            name: 'alpha',
            spec: { role: 'lead', model: 'model-alpha' },
            meta: { status: 'working', active_form: 'Reviewing split layout', heartbeat_ms: now, cwd: '/workspace/impromptu' },
          },
        },
      },
      {
        PutNode: {
          id: 'agent:beta',
          tags: ['actor', 'agent', 'role:reviewer'],
          body: {
            name: 'beta',
            spec: { role: 'reviewer', model: 'model-beta' },
            meta: { status: 'idle', heartbeat_ms: now },
          },
        },
      },
      {
        PutNode: {
          id: 'agent:disposable',
          tags: ['actor', 'agent', 'role:worker'],
          body: {
            name: 'disposable',
            spec: { role: 'worker', model: 'model-beta' },
            meta: { status: 'offline', heartbeat_ms: now - 3_600_000 },
          },
        },
      },
      { PutEdge: { src: taskId, dst: 'agent:alpha', kind: 'assigned_to' } },
      {
        PutNode: {
          id: 'msg-alpha-1',
          tags: ['message', 'channel:main'],
          body: { author: 'agent:alpha', text: 'Posted split-pane verification update.', created_at: now - 5_000 },
        },
      },
    ];
    for (let i = 1; i <= 36; i++) {
      const id = `worker-${String(i).padStart(2, '0')}`;
      ops.push({
        PutNode: {
          id: `agent:${id}`,
          tags: ['actor', 'agent', 'role:worker'],
          body: { name: id, spec: { role: 'worker', model: 'model-beta' }, meta: { status: 'idle', heartbeat_ms: now - i * 1000 } },
        },
      });
    }
    await postJson('/api/commit', { ops });

    // 1. Closed at 1680x1822 with preserved in-session Chat `thread` target (omitted from non-owner URL): detail pane is 0px, hidden & inert.
    await setVp(1680, 1822, false);
    await cdp.send('Page.navigate', { url: `${baseUrl}/?thread=${encodeURIComponent(threadId)}` });
    await waitFor(`Boolean(window.__impWorkbench && document.querySelector('[data-widget="workbench.omnibox"]')?.dataset?.targetKind === 'thread')`, 'chat thread composer ready');
    await ev(`window.__impWorkbench.navigateView('agents');`);
    await waitFor(`(document.querySelector('#pane-agents .swarm-agents-list')?.items?.length ?? 0) >= 39`, 'roster loaded');
    assert.equal(await ev<string | null>(`return new URL(location.href).searchParams.get('thread');`), null, 'unowned thread param omitted from agents URL');
    const closed = await ev<{ hidden: boolean; inert: boolean; w: number; sepVisible: boolean; mode: string }>(`
      const dp = document.querySelector('#pane-agents-detail');
      const sep = document.querySelector('#agents > [data-part="separator"]');
      return {
        hidden: dp.hidden,
        inert: dp.inert,
        w: dp.getBoundingClientRect().width,
        sepVisible: Boolean(sep && getComputedStyle(sep).display !== 'none' && sep.getBoundingClientRect().width > 0),
        mode: document.querySelector('#pane-agents .swarm-agents')?.dataset?.mode || '',
      };
    `);
    assert.deepEqual(closed, { hidden: true, inert: true, w: 0, sepVisible: false, mode: 'roster' });

    // 2. Open @alpha at 1680x1822: docked ~60/40 split, single separator, surface-2/surface-1 + surface-2 panels, thread preserved.
    await ev(`document.querySelector('#pane-agents .swarm-agent-row[data-agent-id="alpha"]').click();`);
    await waitFor(
      `Boolean(document.querySelector('#pane-agents-detail .swarm-agent-detail:not([hidden]) header:not([hidden])')) && document.querySelector('#pane-agents-detail .swarm-thread-title')?.textContent === '@alpha'`,
      'alpha docked in side pane',
    );
    const wide = await ev<{
      ratio: number; sepCount: number; childBorder: number; primaryBg: string; detailBg: string; childBg: string;
      panelBg: string | null; s1: string; s2: string; selected: string[]; threadParam: string | null;
      hasAddBtn: boolean; headerHidden: boolean; navHidden: boolean; bodyH2H: number; mode: string; ov: number;
      sizes: number[];
    }>(`
      const resolveBg = (tok) => { const d = document.createElement('div'); d.style.backgroundColor = tok; document.body.append(d); const c = getComputedStyle(d).backgroundColor; d.remove(); return c; };
      const split = document.querySelector('#agents');
      const pp = document.querySelector('#pane-agents');
      const dp = document.querySelector('#pane-agents-detail');
      const child = dp.querySelector(':scope > .imp-wb-slot > *');
      const panel = dp.querySelector('.swarm-agent-panel:not([hidden])');
      const pr = pp.getBoundingClientRect(), dr = dp.getBoundingClientRect();
      const seps = [...split.querySelectorAll(':scope > [data-part="separator"]')].filter((s) => getComputedStyle(s).display !== 'none');
      const det = dp.querySelector('.swarm-agent-detail');
      return {
        ratio: pr.width / (pr.width + dr.width),
        sepCount: seps.length,
        childBorder: parseFloat(getComputedStyle(child).borderInlineStartWidth) || 0,
        primaryBg: getComputedStyle(pp).backgroundColor,
        detailBg: getComputedStyle(dp).backgroundColor,
        childBg: getComputedStyle(child).backgroundColor,
        panelBg: panel ? getComputedStyle(panel).backgroundColor : null,
        s1: resolveBg('var(--imp-surface-1)'),
        s2: resolveBg('var(--imp-surface-2)'),
        selected: [...pp.querySelectorAll('.swarm-agent-row[data-selected]')].map((r) => r.getAttribute('data-agent-id')),
        threadParam: new URL(location.href).searchParams.has('thread') ? 'LEAKED_IN_URL' : (window.__impWorkbench.params.peek().thread || null),
        hasAddBtn: Boolean(document.querySelector('#pane-topbar [data-action="add-agent"]')),
        headerHidden: Boolean(dp.querySelector('.swarm-thread-header')?.hidden),
        navHidden: getComputedStyle(det.querySelector(':scope > imp-stack > nav')).display === 'none',
        bodyH2H: Math.round(det.querySelector('header h2').getBoundingClientRect().height),
        mode: pp.querySelector('.swarm-agents')?.dataset?.mode || '',
        ov: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        sizes: [...split.sizes],
      };
    `);
    assert.ok(Math.abs(wide.ratio - 0.6) < 0.02, `expected ~0.60 split ratio at 1680, got ${wide.ratio}`);
    assert.deepEqual(wide.sizes, [0.6, 0.4], 'reopen must not drift to [0.6, 1]');
    assert.equal(wide.sepCount, 1);
    assert.equal(wide.childBorder, 0);
    assert.equal(wide.primaryBg, wide.s2);
    assert.equal(wide.detailBg, wide.s1);
    assert.equal(wide.childBg, wide.s1);
    assert.equal(wide.panelBg, wide.s2, 'docked side-pane panels contrast on --imp-surface-2');
    assert.deepEqual(wide.selected, ['alpha']);
    assert.equal(wide.threadParam, threadId);
    assert.equal(wide.hasAddBtn, true, 'desktop keeps roster topbar actions');
    assert.equal(wide.headerHidden, false);
    assert.equal(wide.navHidden, true);
    assert.equal(wide.bodyH2H, 0);
    assert.equal(wide.mode, 'split');
    assert.ok(wide.ov <= 0, `1680 overflow: ${wide.ov}`);
    await saveShot('seeded-agent-detail-1680x1822-dark');

    // 3. 1440x900: populated dark/light shots, scroll preservation across switch, 1-press Escape close + focus restore.
    await setVp(1440, 900, false);
    await saveShot('seeded-agent-detail-1440x900-dark');
    await ev(`document.documentElement.dataset.scheme = 'light'; document.documentElement.style.colorScheme = 'light';`);
    await saveShot('seeded-agent-detail-1440x900-light');
    await ev(`document.documentElement.dataset.scheme = 'dark'; document.documentElement.style.colorScheme = 'dark';`);

    const scrollBefore = await ev<number>(`
      const list = document.querySelector('#pane-agents .swarm-agents-list');
      list.scrollTop = 420;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      return list.scrollTop;
    `);
    assert.ok(scrollBefore >= 300, `expected scrollable roster, got scrollTop=${scrollBefore}`);
    const pickedId = await ev<string>(`
      const list = document.querySelector('#pane-agents .swarm-agents-list');
      const lr = list.getBoundingClientRect();
      const row = [...list.querySelectorAll('.swarm-agent-row')].find((r) => {
        const rr = r.getBoundingClientRect();
        return rr.top >= lr.top + 10 && rr.bottom <= lr.bottom - 10 && r.getAttribute('data-agent-id') !== 'alpha';
      });
      const id = row.getAttribute('data-agent-id');
      row.click();
      return id;
    `);
    await waitFor(
      `document.querySelector('#pane-agents-detail .swarm-thread-title')?.textContent === '@${pickedId}'`,
      `switched to @${pickedId}`,
    );
    const afterSwitch = await ev<{ scrollTop: number; selected: string[]; ariaSelected: string[]; threadParam: string | null }>(`
      const list = document.querySelector('#pane-agents .swarm-agents-list');
      return {
        scrollTop: list.scrollTop,
        selected: [...list.querySelectorAll('.swarm-agent-row[data-selected]')].map((r) => r.getAttribute('data-agent-id')),
        ariaSelected: [...list.querySelectorAll('.swarm-agent-row[aria-selected="true"]')].map((r) => r.getAttribute('data-agent-id')),
        threadParam: new URL(location.href).searchParams.has('thread') ? 'LEAKED_IN_URL' : (window.__impWorkbench.params.peek().thread || null),
      };
    `);
    assert.ok(Math.abs(afterSwitch.scrollTop - scrollBefore) <= 2, `scroll jumped on switch: ${scrollBefore} -> ${afterSwitch.scrollTop}`);
    assert.deepEqual(afterSwitch.selected, [pickedId]);
    assert.deepEqual(afterSwitch.ariaSelected, [pickedId]);
    assert.equal(afterSwitch.threadParam, threadId);

    // Filter to 0 rows keeps detail open; clearing and pressing Escape closes in 1 press preserving scroll & thread.
    await ev(`window.__impWorkbench.setParams({ q: 'zzz-no-match' }, { history: 'replace' });`);
    await waitFor(`Boolean(document.querySelector('#pane-agents .swarm-agents-state:not([hidden])'))`, '0-row empty state');
    assert.equal(
      await ev<string>(`return document.querySelector('#pane-agents-detail:not([hidden]) .swarm-thread-title')?.textContent || '';`),
      `@${pickedId}`,
      'filtering to 0 rows keeps detail pane open',
    );
    await ev(`window.__impWorkbench.setParams({ q: '' }, { history: 'replace' });`);
    await waitFor(`Boolean(document.querySelector('#pane-agents .swarm-agent-row[data-agent-id="${pickedId}"]')) || (document.querySelector('#pane-agents .swarm-agents-list')?.items?.length ?? 0) >= 39`, 'roster restored');
    await ev(`
      const list = document.querySelector('#pane-agents .swarm-agents-list');
      list.scrollTop = ${scrollBefore};
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      document.querySelector('#pane-agents-detail .swarm-agent-detail header').focus();
    `);
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await waitFor(`!new URL(location.href).searchParams.get('agent') && document.querySelector('#pane-agents-detail')?.hidden === true`, '1-press Escape closes pane');
    const afterEsc = await ev<{ focusedAgent: string | null; scrollTop: number; threadParam: string | null; selected: number }>(`
      await new Promise((r) => requestAnimationFrame(r));
      const ae = document.activeElement;
      const list = document.querySelector('#pane-agents .swarm-agents-list');
      return {
        focusedAgent: ae?.closest?.('.swarm-agent-row')?.getAttribute('data-agent-id') ?? null,
        scrollTop: list.scrollTop,
        threadParam: new URL(location.href).searchParams.has('thread') ? 'LEAKED_IN_URL' : (window.__impWorkbench.params.peek().thread || null),
        selected: list.querySelectorAll('.swarm-agent-row[data-selected]').length,
      };
    `);
    assert.equal(afterEsc.focusedAgent, pickedId, 'Escape restores focus to last opened agent row');
    assert.ok(Math.abs(afterEsc.scrollTop - scrollBefore) <= 2, `scroll jumped on Escape: ${scrollBefore} -> ${afterEsc.scrollTop}`);
    assert.equal(afterEsc.threadParam, threadId);
    assert.equal(afterEsc.selected, 0);

    // Escape dismisses an active ui_construct tab before closing agent detail, and closing preserves an active filter.
    await ev(`window.__impWorkbench.setParams({ agent: 'beta' }, { history: 'push' });`);
    await waitFor(`document.querySelector('#pane-agents-detail .swarm-thread-title')?.textContent === '@beta'`, 'open beta for filter check');
    await ev(`
      window.__impWorkbench.setParams({ q: 'beta' }, { history: 'replace' });
      await new Promise((r) => requestAnimationFrame(r));
      document.querySelector('#pane-agents-detail .swarm-agent-detail header').focus();
      window.__impWorkbench.constructions.handleEvent({
        session_id: 'sess-agent-esc-tab',
        stage: 'shell',
        title: 'Preview',
        status_text: 'Opening',
        target: 'tab',
        updated_at: 1,
        ui_document: {
          schemaVersion: 1,
          id: 'sess-agent-esc-tab',
          title: 'Preview',
          root: { id: 'root', tag: 'imp-stack', skeleton: true, children: [] },
        },
        ui_patches: [],
      }, { seq: 1, source: 'sse' });
    `);
    await waitFor(`window.__impWorkbench.constructions.isOpen() && window.__impWorkbench.constructions.activeTarget() === 'tab'`, 'ui_construct tab open');
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await waitFor(`!window.__impWorkbench.constructions.isOpen()`, 'first Escape dismisses ui_construct tab');
    assert.equal(
      await ev<string>(`return document.querySelector('#pane-agents-detail:not([hidden]) .swarm-thread-title')?.textContent || '';`),
      '@beta',
      'dismissing ui_construct tab keeps agent detail open',
    );
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await waitFor(`!new URL(location.href).searchParams.get('agent') && document.querySelector('#pane-agents-detail')?.hidden === true`, 'Escape closes filtered detail');
    assert.equal(await ev<string | null>(`return new URL(location.href).searchParams.get('q');`), 'beta', 'Escape preserves active roster filter');
    await ev(`window.__impWorkbench.setParams({ q: '' }, { history: 'replace' });`);

    // 4. Splitter resize persists across reload, drag-collapse (boolean[]) closes, reopen keeps ratio, layout.reset restores 0.6/0.4.
    await ev(`window.__impWorkbench.setParams({ agent: 'alpha' }, { history: 'push' });`);
    await waitFor(`document.querySelector('#pane-agents-detail .swarm-thread-title')?.textContent === '@alpha'`, 'reopen alpha');
    const storedKey = await ev<string | null>(`
      const split = document.querySelector('#agents');
      split.sizes = [0.5, 0.5];
      split.dispatchEvent(new CustomEvent('imp-change', { bubbles: true, detail: { sizes: [0.5, 0.5], collapsed: [false, false] } }));
      await new Promise((r) => requestAnimationFrame(r));
      return Object.keys(localStorage).find((k) => k.endsWith('swarm.agents.split')) ?? null;
    `);
    assert.ok(storedKey, 'expected persisted swarm.agents.split localStorage key');
    const reloaded = new Promise<void>((res) => {
      let done = false;
      cdp.on('Page.loadEventFired', () => { if (!done) { done = true; res(); } });
    });
    await cdp.send('Page.reload');
    await reloaded;
    await waitFor(`document.querySelector('#pane-agents-detail .swarm-thread-title')?.textContent === '@alpha'`, 'alpha after reload');
    const reloadedState = await ev<{ sizes: number[]; bootDetail: string | null; anim: string }>(`
      const dp = document.querySelector('#pane-agents-detail');
      const pane = dp.querySelector(':scope > .imp-wb-slot > *');
      return {
        sizes: [...document.querySelector('#agents').sizes],
        bootDetail: dp.getAttribute('data-boot-detail'),
        anim: getComputedStyle(pane).animationName,
      };
    `);
    assert.deepEqual(reloadedState.sizes, [0.5, 0.5], 'resized ratio persists across reload');
    assert.equal(reloadedState.bootDetail, 'true', 'cold/reloaded agent detail marks data-boot-detail');
    assert.equal(reloadedState.anim, 'none', 'cold/reloaded agent detail suppresses slide-in animation');

    await ev(`document.querySelector('#agents').setCollapsed(1, true, true);`);
    await waitFor(`!new URL(location.href).searchParams.get('agent') && document.querySelector('#pane-agents-detail')?.hidden === true`, 'collapse closes detail pane');

    await ev(`window.__impWorkbench.setParams({ agent: 'beta' }, { history: 'push' });`);
    await waitFor(`document.querySelector('#pane-agents-detail .swarm-thread-title')?.textContent === '@beta'`, 'reopen beta');
    assert.equal(await ev<string | null>(`return document.querySelector('#pane-agents-detail').getAttribute('data-boot-detail');`), null);
    assert.deepEqual(await ev<number[]>(`return [...document.querySelector('#agents').sizes];`), [0.5, 0.5]);
    await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.layout.reset');`);
    const afterReset = await ev<{ sizes: number[]; stored: string | null }>(`
      return { sizes: [...document.querySelector('#agents').sizes], stored: localStorage.getItem(${JSON.stringify(storedKey)}) };
    `);
    assert.deepEqual(afterReset.sizes, [0.6, 0.4]);
    assert.equal(afterReset.stored, null);

    // Close button (×) closes and restores focus to @beta.
    await ev(`
      document.querySelector('#pane-agents .swarm-agents-list').scrollTop = 0;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      document.querySelector('#pane-agents-detail [data-action="close-agent-detail"]').click();
    `);
    await waitFor(`!new URL(location.href).searchParams.get('agent') && document.querySelector('#pane-agents-detail')?.hidden === true`, 'close button closes pane');
    assert.equal(
      await ev<string | null>(`await new Promise((r) => requestAnimationFrame(r)); return document.activeElement?.closest?.('.swarm-agent-row')?.getAttribute('data-agent-id') ?? null;`),
      'beta',
      'close button restores focus to @beta row',
    );

    // 5. Breakpoint transitions: 1024x768 drawer -> 443x862 stack (mobile dialog visible + swipe-back) -> 375x812 -> 1440x900.
    await ev(`window.__impWorkbench.setParams({ agent: 'alpha' }, { history: 'push' });`);
    await waitFor(`document.querySelector('#pane-agents-detail .swarm-thread-title')?.textContent === '@alpha'`, 'alpha open for resize');
    await setVp(1024, 768, false);
    const drawer = await ev<{ drawerAttr: string; w: number; pos: string; layout: string; ov: number }>(`
      const split = document.querySelector('#agents');
      const dp = document.querySelector('#pane-agents-detail');
      return {
        drawerAttr: split.dataset.drawerDetail || '',
        w: Math.round(dp.getBoundingClientRect().width),
        pos: getComputedStyle(dp).position,
        layout: dp.querySelector('.swarm-agent-pane')?.dataset?.layout || '',
        ov: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      };
    `);
    assert.deepEqual(drawer, { drawerAttr: 'true', w: 380, pos: 'absolute', layout: 'drawer', ov: 0 });

    for (const [mw, mh] of [[443, 862], [375, 812]] as const) {
      await setVp(mw, mh, true);
      const mob = await ev<{
        mobileAttr: string; primaryDisplay: string; headerHidden: boolean; headTopDelta: number;
        hasViewActions: boolean; dlgInDetail: boolean; ov: number; mode: string;
      }>(`
        const split = document.querySelector('#agents');
        const pp = document.querySelector('#pane-agents');
        const dp = document.querySelector('#pane-agents-detail');
        const pane = dp.querySelector('.swarm-agent-pane');
        const head = dp.querySelector('.swarm-agent-detail header');
        return {
          mobileAttr: split.dataset.mobileDetail || '',
          primaryDisplay: getComputedStyle(pp).display,
          headerHidden: Boolean(dp.querySelector('.swarm-thread-header')?.hidden),
          headTopDelta: Math.round(head.getBoundingClientRect().top - pane.getBoundingClientRect().top),
          hasViewActions: Boolean(document.querySelector('#pane-topbar [data-part="view-actions"]')),
          dlgInDetail: Boolean(dp.querySelector('imp-dialog[data-part="agent-form-dialog"]') && dp.querySelector('imp-dialog[data-part="agent-delete-dialog"]')),
          ov: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          mode: pp.querySelector('.swarm-agents')?.dataset?.mode || '',
        };
      `);
      assert.equal(mob.mobileAttr, 'true', `${mw} mobileDetail`);
      assert.equal(mob.primaryDisplay, 'none', `${mw} hides primary`);
      assert.equal(mob.headerHidden, true, `${mw} hides pane header`);
      assert.ok(mob.headTopDelta <= 14, `${mw} headTopDelta=${mob.headTopDelta}`);
      assert.equal(mob.hasViewActions, false, `${mw} clears roster topbar actions`);
      assert.equal(mob.dlgInDetail, true, `${mw} relocates dialogs into visible detail pane`);
      assert.equal(mob.mode, 'detail', `${mw} mode`);
      assert.ok(mob.ov <= 0, `${mw} overflow=${mob.ov}`);
    }

    // Open Edit dialog on mobile 375x812 and confirm real non-zero rendered box, then close.
    await ev(`document.querySelector('#pane-agents-detail [data-action="edit-agent"]').click();`);
    await waitFor(`Boolean(document.querySelector('#pane-agents-detail imp-dialog[data-part="agent-form-dialog"]')?.open)`, 'mobile edit dialog open');
    const dlgRect = await ev<{ w: number; h: number }>(`
      const d = document.querySelector('#pane-agents-detail imp-dialog[data-part="agent-form-dialog"] dialog');
      const r = d.getBoundingClientRect();
      return { w: Math.round(r.width), h: Math.round(r.height) };
    `);
    assert.ok(dlgRect.w > 200 && dlgRect.h > 100, `mobile edit dialog must be visible, got ${JSON.stringify(dlgRect)}`);
    await ev(`document.querySelector('#pane-agents-detail imp-dialog[data-part="agent-form-dialog"]').close();`);
    await waitFor(`!document.querySelector('imp-dialog[data-part="agent-form-dialog"]')?.open`, 'mobile edit dialog closed');

    // Mobile left-edge swipe-back closes detail and returns dialogs to #pane-agents.
    await ev(`
      const dp = document.querySelector('#pane-agents-detail');
      const r = dp.getBoundingClientRect();
      dp.dispatchEvent(new PointerEvent('pointerdown', { pointerId: 1, pointerType: 'touch', isPrimary: true, clientX: r.left + 8, clientY: r.top + 120, bubbles: true }));
      dp.dispatchEvent(new PointerEvent('pointerup', { pointerId: 1, pointerType: 'touch', isPrimary: true, clientX: r.left + 100, clientY: r.top + 124, bubbles: true }));
    `);
    await waitFor(`!new URL(location.href).searchParams.get('agent') && document.querySelector('#pane-agents-detail')?.hidden === true`, 'mobile swipe-back closes detail');
    assert.equal(
      await ev<boolean>(`return Boolean(document.querySelector('#pane-agents imp-dialog[data-part="agent-form-dialog"]') && document.querySelector('#pane-agents imp-dialog[data-part="agent-delete-dialog"]'));`),
      true,
      'dialogs return to #pane-agents on unmount',
    );

    // 6. Desktop delete of open agent closes the side pane; human profile docks side by side too.
    await setVp(1440, 900, false);
    await ev(`window.__impWorkbench.setParams({ agent: 'disposable' }, { history: 'push' });`);
    await waitFor(`document.querySelector('#pane-agents-detail .swarm-thread-title')?.textContent === '@disposable' && Boolean(document.querySelector('#pane-agents-detail [data-action="delete-agent"]:not([hidden])'))`, 'disposable detail open');
    await ev(`document.querySelector('#pane-agents-detail [data-action="delete-agent"]').click();`);
    await waitFor(`Boolean(document.querySelector('#pane-agents imp-dialog[data-part="agent-delete-dialog"]')?.open)`, 'delete dialog open');
    await ev(`document.querySelector('imp-dialog[data-part="agent-delete-dialog"] [data-action="confirm-delete-agent"]').click();`);
    await waitFor(`!new URL(location.href).searchParams.get('agent') && document.querySelector('#pane-agents-detail')?.hidden === true`, 'deleting open agent closes side pane');

    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=agents&human=tester` });
    await waitFor(`Boolean(document.querySelector('#pane-agents-detail .swarm-agent-detail[data-profile-kind="human"]:not([hidden]) header:not([hidden])'))`, 'human profile docked');
    const human = await ev<{ dpHidden: boolean; lpW: number; dpW: number; sideBySide: boolean; title: string; closeLabel: string; selected: number; parent: string; current: string; ov: number }>(`
      const lp = document.querySelector('#pane-agents');
      const dp = document.querySelector('#pane-agents-detail');
      const tb = document.querySelector('#pane-topbar [data-part="context-title"]');
      const lr = lp.getBoundingClientRect(), dr = dp.getBoundingClientRect();
      return {
        dpHidden: dp.hidden,
        lpW: Math.round(lr.width),
        dpW: Math.round(dr.width),
        sideBySide: dr.left >= lr.right - 1,
        title: (dp.querySelector('.swarm-thread-title')?.textContent || '').trim(),
        closeLabel: dp.querySelector('[data-action="close-agent-detail"]')?.getAttribute('aria-label') || '',
        selected: lp.querySelectorAll('[data-selected="true"]').length,
        parent: (tb?.querySelector('[data-part="breadcrumb-parent"]')?.textContent || '').trim(),
        current: (tb?.querySelector('[data-part="breadcrumb-current"]')?.textContent || '').trim(),
        ov: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      };
    `);
    assert.equal(human.dpHidden, false);
    assert.ok(human.lpW >= 360 && human.dpW >= 320 && human.sideBySide, `human profile side-by-side: ${JSON.stringify(human)}`);
    assert.deepEqual(
      { title: human.title, closeLabel: human.closeLabel, selected: human.selected, parent: human.parent, current: human.current, ov: human.ov },
      { title: '@tester', closeLabel: 'Close profile', selected: 0, parent: 'Profile', current: '@tester', ov: 0 },
    );
    assert.deepEqual(errors, [], `unexpected runtime/HTTP errors: ${errors.join('; ')}`);
  });
});
