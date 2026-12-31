// Real-server headless CDP suite for simplified default Workbench navigation
// (Chat, Brief, Settings + trailing Customize button) and user-scoped
// `state:human:<id>:ui.prefs` (`ui.nav_rail`) layout overrides (task-7492).

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import { dsEnabledPlugins } from '../../../../clients/web/tests/direct_store_seed.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const CHROME = findChromeBin();
const IMP_BIN = [process.env['IMP_BIN'], resolve(REPO_ROOT, 'target/debug/imp'), resolve(REPO_ROOT, 'target/release/imp')]
  .find((p): p is string => Boolean(p && existsSync(p))) ?? null;
const REQUIRE = process.env['IMP_REQUIRE_CDP'] === '1';
const SKIP = !CHROME && !REQUIRE ? 'Chrome unavailable' : !IMP_BIN && !REQUIRE ? 'IMP_BIN unavailable' : false;

const DEFAULT_SLOTS = ['chat', 'brief', 'settings'];
const FULL_SLOTS = ['chat', 'brief', 'tasks', 'agents', 'quota', 'settings'];

const BOOT_PROBE_JS = `(() => {
  window.__navOrders = [];
  const tick = () => {
    const nav = document.querySelector('[data-widget="workbench.nav"]');
    if (nav) {
      const s = [...nav.querySelectorAll('button[data-slot-id]')].map((b) => b.dataset.slotId || '').join(',');
      if (s && window.__navOrders[window.__navOrders.length - 1] !== s) window.__navOrders.push(s);
    }
    if (window.__navOrders.length < 40) requestAnimationFrame(tick);
  };
  requestAnimationFrame(tick);
})();`;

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
    if (m.id && pending.has(m.id)) {
      const p = pending.get(m.id)!;
      pending.delete(m.id);
      if (m.error) p.rej(new Error(m.error.message ?? 'CDP error'));
      else p.res(m.result ?? {});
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
    on: (method, fn) => {
      const list = subs.get(method) ?? [];
      list.push(fn);
      subs.set(method, list);
    },
    close: () => ws.close(),
  };
}

describe('simplified default Workbench nav & ui.nav_rail user config CDP (task-7492)', { skip: SKIP }, () => {
  let baseUrl = '';
  let srvPort = 0;
  let srvCfg = '';
  let srvEnv: NodeJS.ProcessEnv = {};
  let srvTmp = '';
  let chrTmp = '';
  let srv: ChildProcess | null = null;
  let chr: ChildProcess | null = null;
  let cdp: Cdp;
  let principal = 'human:owner';
  let opSeq = 0;
  const errors: string[] = [];
  const httpErrors: string[] = [];
  let trackHttpErrors = false;

  const ev = async <T = unknown>(body: string): Promise<T> => {
    const r = await cdp.send('Runtime.evaluate', {
      expression: `(async () => { ${body} })()`,
      awaitPromise: true,
      returnByValue: true,
    });
    if (r['exceptionDetails']) throw new Error(JSON.stringify(r['exceptionDetails']));
    return (r['result'] as { value?: T } | undefined)?.value as T;
  };

  const waitFor = async (expr: string, label: string, timeoutMs = 15_000): Promise<void> => {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      const ok = await ev<boolean>(`return Boolean(${expr});`).catch(() => false);
      if (ok) return;
      await sleep(75);
    }
    throw new Error(`timed out waiting for: ${label}`);
  };

  const waitReady = async (): Promise<void> => {
    await waitFor(
      `window.__impWorkbench && document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="chat"]')`,
      'workbench nav ready',
    );
    await ev('await Promise.race([window.__impWorkbench.state.ready, new Promise((_, rej) => setTimeout(() => rej(new Error("state.ready timeout")), 15000))]); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
  };

  const getSlots = (): Promise<string[]> =>
    ev<string[]>(`return [...document.querySelectorAll('[data-widget="workbench.nav"] button[data-slot-id]')].map((b) => b.dataset.slotId || '');`);

  const setVp = async (width: number, height: number, mobile: boolean): Promise<void> => {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile, ...(mobile ? { maxTouchPoints: 5 } : {}) });
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
  };

  const readPrefsNode = async (): Promise<Record<string, unknown> | null> => {
    const res = await fetch(`${baseUrl}/stores/default/api/v1/read`, {
      method: 'POST',
      headers: { 'content-type': 'application/json', Origin: baseUrl },
      body: JSON.stringify({ op: 'read', read: { Node: { id: `state:${principal}:ui.prefs` } } }),
    });
    assert.equal(res.ok, true, `read ui.prefs failed: ${res.status}`);
    const j = (await res.json()) as { result?: { Node?: Record<string, unknown> | null } };
    return j.result?.Node ?? null;
  };

  const putPrefsNode = async (body: Record<string, unknown>): Promise<void> => {
    const cur = await readPrefsNode();
    const expected = typeof cur?.['version'] === 'number' ? cur['version'] : 0;
    const nodeId = `state:${principal}:ui.prefs`;
    const res = await fetch(`${baseUrl}/stores/default/api/v1/commit`, {
      method: 'POST',
      headers: { 'content-type': 'application/json', Origin: baseUrl },
      body: JSON.stringify({
        client_op_id: `default-nav-cdp-${++opSeq}`,
        preconditions: [{ NodeVersion: { id: nodeId, expected } }],
        ops: [{ PutNode: { id: nodeId, tags: ['state', 'visibility:self'], owner: principal, body } }],
      }),
    });
    const txt = await res.text();
    assert.equal(res.ok, true, `put ui.prefs failed ${res.status}: ${txt}`);
  };

  const stopServer = async (): Promise<void> => {
    const proc = srv;
    srv = null;
    if (proc && proc.exitCode === null) {
      proc.kill('SIGTERM');
      await Promise.race([new Promise((r) => proc.once('exit', r)), sleep(3000)]);
      if (proc.exitCode === null) {
        proc.kill('SIGKILL');
        await Promise.race([new Promise((r) => proc.once('exit', r)), sleep(1000)]);
      }
    }
  };

  const startServer = async (): Promise<void> => {
    assert.ok(IMP_BIN);
    let log = '';
    srv = spawn(IMP_BIN, ['serve', 'ui', '--config', srvCfg, '--state', join(srvTmp, 'data', 'store.db'), '--bind', '127.0.0.1', '--port', String(srvPort), '--no-auth', '--no-hot-reload'], {
      cwd: REPO_ROOT, env: srvEnv, stdio: ['ignore', 'pipe', 'pipe'],
    });
    srv.stdout?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
    srv.stderr?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
    let ready = false;
    for (let i = 0; i < 150 && !ready; i++) {
      if (srv.exitCode !== null) throw new Error(`server exited ${srv.exitCode}: ${log}`);
      try { ready = (await fetch(`${baseUrl}/readyz`)).ok; } catch { /* retry */ }
      if (!ready) await sleep(100);
    }
    assert.equal(ready, true, `server did not become ready: ${log}`);
  };

  before(async () => {
    assert.ok(CHROME && IMP_BIN);
    srvPort = await allocPort();
    baseUrl = `http://127.0.0.1:${srvPort}`;
    srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-dn-s-'));
    for (const sub of ['data', 'home', 'xdg', 'state']) mkdirSync(join(srvTmp, sub), { recursive: true });
    srvCfg = join(srvTmp, 'xdg', 'config.toml');
    writeFileSync(srvCfg, `[ui]\ndeveloper_mode = true\nuser_name = "tester"\n\n[plugins.flywheel]\nenabled = true\n`, { mode: 0o600 });
    srvEnv = { ...process.env };
    for (const k of Object.keys(srvEnv)) if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete srvEnv[k];
    Object.assign(srvEnv, {
      HOME: join(srvTmp, 'home'),
      XDG_CONFIG_HOME: join(srvTmp, 'xdg'),
      XDG_STATE_HOME: join(srvTmp, 'state'),
      IMP_REPO_ROOT: REPO_ROOT,
      IMP_UI_ASSETS_ROOT: REPO_ROOT,
      IMP_STORE_NO_DAEMON: '1',
      IMP_SECRET_BACKEND: 'vault',
    });
    await startServer();

    const auth = (await (await fetch(`${baseUrl}/stores/default/api/auth/status`, { headers: { Origin: baseUrl } })).json()) as { principal?: string };
    if (auth.principal) principal = auth.principal;

    const cPort = await allocPort();
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-dn-c-'));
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
    await cdp.send('Network.setBypassServiceWorker', { bypass: true });
    await cdp.send('Page.addScriptToEvaluateOnNewDocument', { source: BOOT_PROBE_JS });
    cdp.on('Runtime.exceptionThrown', (p) => errors.push(`pageerror: ${JSON.stringify(p['exceptionDetails'])}`));
    cdp.on('Runtime.consoleAPICalled', (p) => { if (p['type'] === 'error') errors.push(`console.error: ${JSON.stringify(p['args'])}`); });
    cdp.on('Network.responseReceived', (p) => {
      if (!trackHttpErrors) return;
      const r = p['response'] as { status?: number; url?: string } | undefined;
      if (r && typeof r.status === 'number' && r.status >= 400) {
        httpErrors.push(`${r.status} ${r.url ?? ''}`);
      }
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
    for (const d of [chrTmp, srvTmp]) if (d) rmSync(d, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
  });

  it('1. fresh default profile renders strictly Chat, Brief, Settings & Customize (1440x900 & 390x844, light & dark)', async () => {
    await setVp(1440, 900, false);
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    await waitReady();
    await sleep(400);

    for (const [w, h, mobile] of [[1440, 900, false], [390, 844, true]] as const) {
      await setVp(w, h, mobile);
      const bgs: string[] = [];
      for (const scheme of ['dark', 'light'] as const) {
        await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: scheme }] });
        await ev(`
          document.documentElement.dataset.colorScheme = ${JSON.stringify(scheme)};
          document.documentElement.dataset.scheme = ${JSON.stringify(scheme)};
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        `);
        const audit = await ev<{
          slots: string[];
          visIds: string[];
          lastIsCustomize: boolean;
          overflow: string;
          separators: number;
          minW: number;
          minH: number;
          docOv: number;
          bg: string;
          navHintKeys: string[];
        }>(`
          const nav = document.querySelector('[data-widget="workbench.nav"]');
          const slots = [...nav.querySelectorAll('button[data-slot-id]')].map((b) => b.dataset.slotId || '');
          const btns = [...nav.querySelectorAll('button')].filter((b) => !b.hidden && b.getBoundingClientRect().width > 0);
          const rects = btns.map((b) => b.getBoundingClientRect());
          const cust = document.getElementById('imp-wb-nav-customize');
          return {
            slots,
            visIds: btns.map((b) => b.dataset.slotId || b.id),
            lastIsCustomize: btns[btns.length - 1] === cust,
            overflow: cust?.dataset.overflow ?? '',
            separators: nav.querySelectorAll('hr, [role="separator"]').length,
            minW: Math.min(...rects.map((r) => r.width)),
            minH: Math.min(...rects.map((r) => r.height)),
            docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            bg: getComputedStyle(document.body).backgroundColor,
            navHintKeys: Object.keys(localStorage).filter((k) => k.includes(':nav:')),
          };
        `);
        assert.deepEqual(audit.slots, DEFAULT_SLOTS, `${w}x${h} ${scheme} default slots`);
        assert.deepEqual(audit.visIds, ['chat', 'brief', 'settings', 'imp-wb-nav-customize'], `${w}x${h} ${scheme} visible nav buttons`);
        assert.equal(audit.lastIsCustomize, true, `${w}x${h} ${scheme} Customize stays trailing`);
        assert.equal(audit.overflow, 'false', `${w}x${h} ${scheme} zero nav overflow`);
        assert.equal(audit.separators, 0, `${w}x${h} ${scheme} zero orphan separators`);
        assert.ok(audit.docOv <= 0, `${w}x${h} ${scheme} horizontal overflow ${audit.docOv}`);
        assert.deepEqual(audit.navHintKeys, [], 'fresh default writes zero :nav: localStorage keys');
        if (mobile) {
          assert.ok(audit.minW >= 44 && audit.minH >= 44, `mobile target ${audit.minW}x${audit.minH}`);
        }
        bgs.push(audit.bg);
      }
      assert.notEqual(bgs[0], bgs[1], `${w}x${h} dark and light backgrounds differ`);
    }
    assert.deepEqual(errors, []);
  });

  it('2. direct URL deep links & Omnibox reach non-default views without pinning or trapping navigation', async () => {
    await setVp(1440, 900, false);
    const hasViews = (await dsEnabledPlugins(baseUrl)).has('views');
    const nonDefaultViews = hasViews
      ? ['tasks', 'flywheel', 'views', 'agents', 'quota']
      : ['tasks', 'flywheel', 'agents', 'quota'];
    for (const view of nonDefaultViews) {
      await cdp.send('Page.navigate', { url: `${baseUrl}/?view=${view}` });
      await waitFor(`new URLSearchParams(location.search).get('view') === ${JSON.stringify(view)}`, `url ${view}`);
      await waitReady();
      await waitFor(`window.__impWorkbench.params.peek().view === ${JSON.stringify(view)}`, `deep link ${view}`);
      assert.deepEqual(await getSlots(), DEFAULT_SLOTS, `deep link ${view} keeps default nav`);
      const activeCount = await ev<number>(`return document.querySelectorAll('#imp-wb-nav button[data-slot-id][data-active="true"]').length;`);
      assert.equal(activeCount, 0, `no default slot falsely active on ${view}`);
    }

    // Navigate back to Chat, Brief, and Settings directly from the simplified nav.
    for (const target of ['chat', 'brief', 'settings'] as const) {
      await ev(`document.querySelector('#imp-wb-nav button[data-slot-id=${JSON.stringify(target)}]').click();`);
      await waitFor(`window.__impWorkbench.params.peek().view === ${JSON.stringify(target)}`, `return to ${target}`);
    }

    // Omnibox / and > providers still expose non-default views and dispatch cleanly.
    const reachable = await ev<Record<string, { slash: boolean; go: boolean }>>(`
      const providers = window.__impWorkbench.omnibox.element.providers || [];
      const sp = providers.find((p) => p.id === 'workbench.omnibox.slash');
      const gp = providers.find((p) => p.id === 'workbench.omnibox.go');
      const out = {};
      for (const v of ${JSON.stringify(nonDefaultViews)}) {
        const ac = new AbortController();
        const si = sp ? await sp.query({ trigger: '/', query: v, target: null, signal: ac.signal }) : [];
        const gi = gp ? await gp.query({ trigger: '>', query: v, target: null, signal: ac.signal }) : [];
        out[v] = {
          slash: si.some((i) => i.commandId === 'workbench.view.' + v),
          go: gi.some((i) => i.commandId === 'workbench.view.' + v),
        };
      }
      return out;
    `);
    for (const v of nonDefaultViews) {
      assert.deepEqual(reachable[v], { slash: true, go: true }, `omnibox exposes ${v}`);
    }
    await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.view.flywheel', {}, { source: 'omnibox' });`);
    await waitFor(`window.__impWorkbench.params.peek().view === 'flywheel'`, 'omnibox opens flywheel');
    assert.deepEqual(await getSlots(), DEFAULT_SLOTS);
    assert.deepEqual(errors, []);
  });

  it('3. Settings -> Navigation persists pin/reset to state:human:<id>:ui.prefs across reload with 0 flash', async () => {
    await setVp(1440, 900, false);
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=settings` });
    await waitReady();
    await waitFor(`document.querySelector('[data-disc-key="cat:navigation"]')`, 'cat:navigation mounted');
    assert.equal(await ev<number>(`return document.querySelectorAll('[data-part="navigation-view-row"]').length;`), 0, 'collapsed by default');

    await ev(`document.querySelector('[data-disc-key="cat:navigation"]').click();`);
    await waitFor(`document.querySelector('[data-part="navigation-view-toggle"][data-page-id="tasks"]') && !document.querySelector('[data-part="navigation-view-toggle"][data-page-id="tasks"]').disabled`, 'tasks toggle enabled');
    // Expanded Settings -> Navigation fits 390x844 mobile with zero horizontal overflow.
    await setVp(390, 844, true);
    const mobSettingsOv = await ev<number>(`return document.documentElement.scrollWidth - document.documentElement.clientWidth;`);
    assert.ok(mobSettingsOv <= 0, `390x844 Settings Navigation overflow ${mobSettingsOv}`);
    await setVp(1440, 900, false);
    await ev(`
      const sw = document.querySelector('[data-part="navigation-view-toggle"][data-page-id="tasks"]');
      const inner = sw.querySelector('button, input') || sw;
      inner.click();
    `);
    await waitFor(`document.querySelector('#imp-wb-nav button[data-slot-id="tasks"]')`, 'tasks pinned via Settings');
    assert.deepEqual(await getSlots(), ['chat', 'brief', 'tasks', 'settings']);

    const stored = await readPrefsNode();
    assert.ok(stored, 'ui.prefs node created');
    assert.deepEqual(stored['tags'], ['state', 'visibility:self']);
    assert.equal(stored['owner'], principal);
    assert.deepEqual((stored['body'] as Record<string, unknown>)['nav_rail'], {
      order: ['chat', 'brief', 'tasks', 'settings'],
    });

    // Reload preserves pinned order with zero flash of the 3-view default.
    await cdp.send('Page.reload');
    await waitReady();
    assert.deepEqual(await getSlots(), ['chat', 'brief', 'tasks', 'settings']);
    const observed = await ev<string[]>(`return [...(window.__navOrders || [])];`);
    assert.equal(observed.includes(DEFAULT_SLOTS.join(',')), false, `must not flash default: ${JSON.stringify(observed)}`);

    // Reset to default in Settings clears nav_rail from Store and restores 3-view default.
    await waitFor(`document.querySelector('[data-disc-key="cat:navigation"]')`, 'cat:navigation after reload');
    await ev(`
      const b = document.querySelector('[data-disc-key="cat:navigation"]');
      if (b.getAttribute('aria-expanded') === 'false') b.click();
    `);
    await waitFor(`document.querySelector('[data-action="reset-nav-config"]') && !document.querySelector('[data-action="reset-nav-config"]').disabled`, 'reset enabled');
    await ev(`
      const rb = document.querySelector('[data-action="reset-nav-config"]');
      (rb.querySelector('button') || rb).click();
    `);
    await waitFor(`!document.querySelector('#imp-wb-nav button[data-slot-id="tasks"]')`, 'tasks unpinned after reset');
    assert.deepEqual(await getSlots(), DEFAULT_SLOTS);
    const afterReset = await readPrefsNode();
    assert.equal((afterReset?.['body'] as Record<string, unknown> | undefined)?.['nav_rail'], undefined);
    assert.deepEqual(errors, []);
  });

  it('4. explicit ui.nav_rail user config restores full 6-view layout (with live nav_widgets), ignores unknown/disabled IDs & preserves local edits', async () => {
    await putPrefsNode({
      nav_rail: { order: ['chat', 'brief', 'tasks', 'nonexistent', 'computer', 'back', 'agents', 'quota', 'settings'] },
    });
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    await waitReady();
    await waitFor(`document.querySelectorAll('#imp-wb-nav button[data-slot-id]').length === 6`, 'full 6-view layout hydrated');
    await waitFor(
      `document.querySelector('#imp-wb-nav button[data-slot-id="agents"][data-nav-widget="swarm.agents_pet"]') && document.querySelector('#imp-wb-nav button[data-slot-id="quota"][data-nav-widget="models.quota_pill"]')`,
      'live agents & quota nav_widgets mounted',
    );
    for (const [w, h, mobile] of [[1440, 900, false], [390, 844, true]] as const) {
      await setVp(w, h, mobile);
      assert.deepEqual(await getSlots(), FULL_SLOTS, `${w}x${h} full user-cfg layout`);
      const docOv = await ev<number>(`return document.documentElement.scrollWidth - document.documentElement.clientWidth;`);
      assert.ok(docOv <= 0, `${w}x${h} overflow ${docOv}`);
    }

    // Cross-device update (including unpinned default) applies when local has not diverged.
    await putPrefsNode({ nav_rail: { order: ['chat', 'tasks', 'flywheel', 'settings'], unpinned: ['brief'] } });
    await cdp.send('Page.reload');
    await waitReady();
    await waitFor(
      `[...document.querySelectorAll('#imp-wb-nav button[data-slot-id]')].map((b) => b.dataset.slotId).join(',') === 'chat,tasks,flywheel,settings'`,
      'cross-device ui.nav_rail update applied',
    );

    // Diverged (unsynced/offline) local edit is preserved across reload even if server config changes.
    const extraPin = (await dsEnabledPlugins(baseUrl)).has('views') ? 'views' : 'agents';
    await cdp.send('Network.setBlockedURLs', { urls: ['*/api/v1/commit'] });
    try {
      await ev(`window.__impWorkbench.nav.setPinned(${JSON.stringify(extraPin)}, true, { silent: true });`);
      await sleep(200);
      await putPrefsNode({ nav_rail: { order: FULL_SLOTS } });
    } finally {
      await cdp.send('Network.setBlockedURLs', { urls: [] });
    }
    await cdp.send('Page.reload');
    await waitReady();
    await sleep(600);
    assert.deepEqual(await getSlots(), ['chat', 'tasks', 'flywheel', extraPin, 'settings']);
    assert.deepEqual(errors, []);
  });

  it('5. Customize pin/unpin/reorder/reset & desktop rail collapse persist to Store across hard reload, local wipe (401/re-pair), and server restart (task-7637)', async () => {
    const waitForPrefs = async (pred: (nav: Record<string, unknown> | undefined) => boolean, label: string): Promise<Record<string, unknown> | undefined> => {
      const deadline = Date.now() + 10_000;
      let last: Record<string, unknown> | undefined;
      while (Date.now() < deadline) {
        const node = await readPrefsNode();
        last = (node?.['body'] as Record<string, unknown> | undefined)?.['nav_rail'] as Record<string, unknown> | undefined;
        if (pred(last)) return last;
        await sleep(75);
      }
      throw new Error(`timed out waiting for ui.prefs (${label}); last=${JSON.stringify(last)}`);
    };

    errors.length = 0;
    httpErrors.length = 0;
    trackHttpErrors = true;
    await setVp(1440, 900, false);
    await putPrefsNode({ theme: 'terminal-one-dark' });
    await ev(`window.__impWorkbench.nav.reset();`);
    await waitForPrefs((n) => n === undefined, 'initial reset');
    // Visit Settings once to populate a cached SETTINGS_SNAP_KEY snapshot with default ui.nav_rail,
    // then return to / and customize purely from the Customize picker + rail toggle (no Settings Save).
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=settings` });
    await waitReady();
    await waitFor(`document.querySelector('[data-disc-key="cat:navigation"]')`, 'settings cached');
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    await waitReady();
    assert.deepEqual(await getSlots(), DEFAULT_SLOTS);

    // Open Customize picker: pin agents, unpin brief, move agents up to slot 0, close.
    await ev(`document.getElementById('imp-wb-nav-customize').click();`);
    await waitFor(`document.querySelector('[data-page-id="agents"] [data-action="nav-pin"]')`, 'customize agents pin');
    await ev(`document.querySelector('[data-page-id="agents"] [data-action="nav-pin"]').click();`);
    await waitFor(`document.querySelector('[data-page-id="brief"] [data-action="nav-unpin"]')`, 'customize brief unpin');
    await ev(`document.querySelector('[data-page-id="brief"] [data-action="nav-unpin"]').click();`);
    await waitFor(`document.querySelector('[data-page-id="agents"] [data-action="nav-move-up"]:not([disabled])')`, 'customize agents move-up');
    await ev(`document.querySelector('[data-page-id="agents"] [data-action="nav-move-up"]').click();`);
    await ev(`document.querySelector('[data-action="nav-done"]').click();`);
    assert.deepEqual(await getSlots(), ['agents', 'chat', 'settings']);

    // Collapse desktop rail, then verify tablet toggle stays session-local and does not overwrite Store.
    await ev(`document.getElementById('imp-wb-rail-toggle').click();`);
    await waitFor(`document.getElementById('imp-wb-rail-toggle')?.getAttribute('aria-expanded') === 'false'`, 'rail collapsed');
    await waitForPrefs(
      (n) => Boolean(n && n['collapsed'] === true && JSON.stringify(n['order']) === JSON.stringify(['agents', 'chat', 'settings']) && JSON.stringify(n['unpinned']) === JSON.stringify(['brief'])),
      'interactive nav + collapsed persisted',
    );
    await setVp(800, 900, false);
    await ev(`document.getElementById('imp-wb-rail-toggle').click();`);
    await sleep(200);
    await setVp(1440, 900, false);
    const saved = await readPrefsNode();
    assert.deepEqual(saved?.['body'], {
      theme: 'terminal-one-dark',
      nav_rail: { collapsed: true, order: ['agents', 'chat', 'settings'], unpinned: ['brief'] },
    });

    // Hard reload (Ctrl+Shift+R): zero flash of default despite earlier cached Settings snapshot.
    await cdp.send('Page.reload', { ignoreCache: true });
    await waitReady();
    await sleep(500);
    assert.deepEqual(await getSlots(), ['agents', 'chat', 'settings']);
    assert.equal(await ev<string | null>(`return document.getElementById('imp-wb-rail-toggle')?.getAttribute('aria-expanded');`), 'false');
    const observed = await ev<string[]>(`return [...(window.__navOrders || [])];`);
    assert.equal(observed.includes(DEFAULT_SLOTS.join(',')), false, `must not flash default on hard reload: ${JSON.stringify(observed)}`);
    const badOutbox1 = await ev<unknown[]>(`return window.__impWorkbench.state.outbox.peek().filter((e) => e.status !== 'acked');`);
    assert.deepEqual(badOutbox1, [], 'zero Sync & Queue errors after hard reload');

    // Simulate 401/re-pair local wipe (purgeInstance) + full server restart against the same store.db.
    const wiped = await ev<{ navKeys: string[]; railKeys: string[] }>(`
      const { purgeInstance } = await import('@imp/core/idb.js');
      const iid = window.__impWorkbench.client.instanceId || 'default';
      await purgeInstance(iid);
      return {
        navKeys: Object.keys(localStorage).filter((k) => k.includes(':nav:')),
        railKeys: Object.keys(localStorage).filter((k) => k.endsWith(':rail')),
      };
    `);
    assert.deepEqual(wiped, { navKeys: [], railKeys: [] });

    trackHttpErrors = false;
    await cdp.send('Page.navigate', { url: 'about:blank' });
    await stopServer();
    await startServer();
    trackHttpErrors = true;

    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    await waitReady();
    await waitFor(
      `[...document.querySelectorAll('#imp-wb-nav button[data-slot-id]')].map((b) => b.dataset.slotId).join(',') === 'agents,chat,settings'`,
      'nav layout restored from Store after wipe + restart',
    );
    await waitFor(
      `document.getElementById('imp-wb-rail-toggle')?.getAttribute('aria-expanded') === 'false'`,
      'collapsed rail restored from Store after wipe + restart',
    );
    const badOutbox2 = await ev<unknown[]>(`return window.__impWorkbench.state.outbox.peek().filter((e) => e.status !== 'acked');`);
    assert.deepEqual(badOutbox2, [], 'zero Sync & Queue errors after restart');

    // Reset via Customize + expand rail persist back to Store (preserving sibling theme key).
    await ev(`document.getElementById('imp-wb-nav-customize').click();`);
    await waitFor(`document.querySelector('[data-action="nav-reset"]:not([disabled])')`, 'customize reset');
    await ev(`document.querySelector('[data-action="nav-reset"]').click();`);
    await ev(`document.querySelector('[data-action="nav-done"]').click();`);
    await ev(`document.getElementById('imp-wb-rail-toggle').click();`);
    await waitForPrefs((n) => n === undefined, 'reset + expand cleared nav_rail');
    assert.deepEqual((await readPrefsNode())?.['body'], { theme: 'terminal-one-dark' });
    await cdp.send('Page.reload', { ignoreCache: true });
    await waitReady();
    assert.deepEqual(await getSlots(), DEFAULT_SLOTS);
    assert.equal(await ev<string | null>(`return document.getElementById('imp-wb-rail-toggle')?.getAttribute('aria-expanded');`), 'true');

    trackHttpErrors = false;
    assert.deepEqual(httpErrors, [], `unexpected HTTP errors: ${httpErrors.join(' | ')}`);
    assert.deepEqual(errors, [], `unexpected console/page errors: ${errors.join(' | ')}`);
  });

  it('6. agent roster create/edit/rename/delete & @lead model designation persist across hard reload and server restart (task-7637)', async () => {
    const storePost = async (ep: 'read' | 'commit', body: Record<string, unknown>): Promise<Record<string, unknown>> => {
      const res = await fetch(`${baseUrl}/stores/default/api/v1/${ep}`, {
        method: 'POST',
        headers: { 'content-type': 'application/json', Origin: baseUrl },
        body: JSON.stringify(body),
      });
      const txt = await res.text();
      assert.equal(res.ok, true, `store ${ep} failed ${res.status}: ${txt}`);
      return JSON.parse(txt) as Record<string, unknown>;
    };
    const readNode = async (id: string): Promise<Record<string, unknown> | null> => {
      const d = await storePost('read', { op: 'read', read: { Node: { id } } });
      return ((d['result'] as Record<string, unknown> | undefined)?.['Node'] as Record<string, unknown> | null) ?? null;
    };

    errors.length = 0;
    httpErrors.length = 0;
    await setVp(1440, 900, false);

    // Seed supervisor-managed @lead and runtime model catalogs in the real Store.
    const nowMs = Date.now();
    await storePost('commit', {
      client_op_id: `dn-seed-agents-${++opSeq}`,
      preconditions: [{ NodeVersion: { id: 'agent:lead', expected: 0 } }],
      ops: [
        {
          PutNode: {
            id: 'agent:lead',
            tags: ['actor', 'agent', 'standing', 'role:lead', 'model:stale'],
            owner: principal,
            body: {
              heartbeat_ms: nowMs,
              spec: { role: 'lead', display_name: 'Lead', model: 'claude/sonnet', keep_alive: true },
              meta: { status: 'idle', managed_by: 'agents', standing_deploy: 'lead', model: 'claude/sonnet' },
            },
          },
        },
        {
          PutNode: {
            id: 'agent_runtime:claude',
            tags: ['agent_runtime'],
            owner: principal,
            body: { runtime_id: 'claude', plugin_id: 'claude', display_name: 'Claude', models: ['claude/sonnet', 'claude/opus'] },
          },
        },
        {
          PutNode: {
            id: 'agent_runtime:gemini',
            tags: ['agent_runtime'],
            owner: principal,
            body: { runtime_id: 'gemini', plugin_id: 'gemini', display_name: 'Gemini', models: ['gemini/gemini-2.5-pro'] },
          },
        },
      ],
    });

    trackHttpErrors = true;
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=agents` });
    await waitReady();
    await waitFor(`document.querySelector('.swarm-agent-row[data-agent-id="lead"]')`, 'lead row rendered');

    // Create alice via the live Add Agent UI dialog, then verify multi-op CAS version,
    // back-to-back edit, @lead rename + model change, and 403 refusal on deleting managed @lead.
    const mut = await ev<{
      createdVer: number;
      edit1Ver: number;
      edit2Ok: boolean;
      edit2Ver: number;
      leadModelVer: number;
      leadRenOk: boolean;
      leadRenVer: number;
      leadDelStatus: number;
      leadDelManaged: boolean;
    }>(`
      const addBtn = document.querySelector('[data-action="add-agent"], #pane-topbar [aria-label="New agent"]');
      if (!addBtn) throw new Error('missing New agent button');
      addBtn.click();
      const dl = Date.now() + 5000;
      let dlg = null;
      while (Date.now() < dl) {
        dlg = document.querySelector('imp-dialog[data-part="agent-form-dialog"][open]');
        if (dlg) break;
        await new Promise((r) => setTimeout(r, 25));
      }
      if (!dlg) throw new Error('agent-form-dialog did not open');
      const idInp = dlg.querySelector('imp-input[name="id"]');
      idInp.value = 'alice';
      idInp.dispatchEvent(new CustomEvent('imp-input', { bubbles: true }));
      const sel = dlg.querySelector('imp-select[data-field="model"]');
      if (sel) sel.value = 'claude/sonnet';
      dlg.querySelector('form').dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
      while (Date.now() < dl && dlg.open) await new Promise((r) => setTimeout(r, 25));
      if (dlg.open) throw new Error('create failed: ' + (dlg.querySelector('[data-part="form-error"]')?.textContent || ''));

      const crudUrl = performance.getEntriesByType('resource').map((e) => e.name).find((u) => u.includes('/swarm/') && u.endsWith('/agent_crud.js'));
      if (!crudUrl) throw new Error('agent_crud.js resource URL not found');
      const { createHttpAgentsApi } = await import(crudUrl);
      const api = createHttpAgentsApi({ client: window.__impWorkbench.client });

      const got0 = await api.getAgent('alice');
      if (!got0.ok) throw new Error('get alice failed: ' + got0.error);
      // 3-op commit (PatchNode + RemoveTags role:worker + AddTags role:reviewer): version 1 -> 4.
      const e1 = await api.updateAgent('alice', {
        role: 'reviewer',
        model: 'claude/opus',
        display_name: 'Alice R',
        expected_version: got0.data.agent.version,
      });
      if (!e1.ok) throw new Error('edit1 failed: ' + e1.error);
      // Immediate follow-up edit using returned version must NOT hit 409 CAS conflict.
      const e2 = await api.updateAgent('alice', {
        description: 'Persisted reviewer',
        expected_version: e1.data.agent.version,
      });
      // @lead: 2-op model update (PatchNode + RemoveTags model:stale) 1 -> 3, then rename 3 -> 4.
      const lm = await api.setAgentModel('lead', 'gemini/gemini-2.5-pro');
      if (!lm.ok) throw new Error('lead model failed: ' + lm.error);
      const lr = await api.updateAgent('lead', {
        display_name: 'Captain Lead',
        expected_version: lm.data.agent.version,
      });
      const ld = await api.deleteAgent('lead', { force: true });
      return {
        createdVer: got0.data.agent.version,
        edit1Ver: e1.data.agent.version,
        edit2Ok: e2.ok,
        edit2Ver: e2.ok ? e2.data.agent.version : -1,
        leadModelVer: lm.data.agent.version,
        leadRenOk: lr.ok,
        leadRenVer: lr.ok ? lr.data.agent.version : -1,
        leadDelStatus: ld.ok ? 200 : ld.status,
        leadDelManaged: !ld.ok && ld.error.includes('managed by the agents supervisor'),
      };
    `);
    assert.deepEqual(mut, {
      createdVer: 1,
      edit1Ver: 4,
      edit2Ok: true,
      edit2Ver: 5,
      leadModelVer: 3,
      leadRenOk: true,
      leadRenVer: 4,
      leadDelStatus: 403,
      leadDelManaged: true,
    });

    const assertRoster = async (label: string): Promise<void> => {
      await waitFor(`document.querySelector('.swarm-agent-row[data-agent-id="lead"]')`, `${label}: lead row`);
      await waitFor(`document.querySelector('.swarm-agent-row[data-agent-id="alice"]')`, `${label}: alice row`);
      const snap = await ev<{
        aliceText: string;
        leadText: string;
        aliceModel: string;
        leadModel: string;
        badOutbox: unknown[];
      }>(`
        const ar = document.querySelector('.swarm-agent-row[data-agent-id="alice"]');
        const lr = document.querySelector('.swarm-agent-row[data-agent-id="lead"]');
        const am = ar?.querySelector('[data-action="change-agent-model"]')?.value || '';
        const lm = lr?.querySelector('[data-action="change-agent-model"]')?.value || '';
        return {
          aliceText: ar?.textContent || '',
          leadText: lr?.textContent || '',
          aliceModel: am,
          leadModel: lm,
          badOutbox: window.__impWorkbench.state.outbox.peek().filter((e) => e.status !== 'acked'),
        };
      `);
      assert.ok(snap.aliceModel === 'claude/opus' || snap.aliceText.includes('claude/opus'), `${label}: alice model missing: ${JSON.stringify(snap)}`);
      assert.ok(snap.leadModel === 'gemini/gemini-2.5-pro' || snap.leadText.includes('gemini/gemini-2.5-pro'), `${label}: lead model missing: ${JSON.stringify(snap)}`);
      assert.deepEqual(snap.badOutbox, [], `${label}: zero Sync & Queue errors`);

      const aliceNode = await readNode('agent:alice');
      const aliceBody = aliceNode?.['body'] as { spec: Record<string, unknown>; meta: Record<string, unknown> };
      assert.equal(aliceNode?.['version'], 5);
      assert.equal(aliceBody.spec['role'], 'reviewer');
      assert.equal(aliceBody.spec['model'], 'claude/opus');
      assert.equal(aliceBody.spec['display_name'], 'Alice R');
      assert.equal(aliceBody.spec['description'], 'Persisted reviewer');
      assert.equal(aliceBody.meta['display_name_custom'], true);

      const leadNode = await readNode('agent:lead');
      const leadBody = leadNode?.['body'] as { spec: Record<string, unknown>; meta: Record<string, unknown> };
      assert.equal(leadNode?.['version'], 4);
      assert.equal(leadBody.spec['model'], 'gemini/gemini-2.5-pro');
      assert.equal(leadBody.meta['model'], 'gemini/gemini-2.5-pro');
      assert.equal(leadBody.spec['display_name'], 'Captain Lead');
      assert.equal(leadBody.meta['display_name_custom'], true);
      assert.equal((leadNode?.['tags'] as string[]).includes('model:stale'), false);
    };

    // 1. Hard reload (Ctrl+Shift+R).
    await cdp.send('Page.reload', { ignoreCache: true });
    await waitReady();
    await assertRoster('after hard reload');

    // 2. Full server restart against the same store.db.
    trackHttpErrors = false;
    await cdp.send('Page.navigate', { url: 'about:blank' });
    await stopServer();
    await startServer();
    trackHttpErrors = true;
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=agents` });
    await waitReady();
    await assertRoster('after server restart');

    // 3. Delete user-created alice -> survives hard reload & restart; @lead remains intact.
    const delOk = await ev<boolean>(`
      const crudUrl = performance.getEntriesByType('resource').map((e) => e.name).find((u) => u.includes('/swarm/') && u.endsWith('/agent_crud.js'));
      const { createHttpAgentsApi } = await import(crudUrl);
      const api = createHttpAgentsApi({ client: window.__impWorkbench.client });
      const r = await api.deleteAgent('alice');
      if (!r.ok) throw new Error('delete alice failed: ' + r.status + ' ' + r.error);
      return r.data.deleted;
    `);
    assert.equal(delOk, true);
    assert.equal(await readNode('agent:alice'), null);

    trackHttpErrors = false;
    await cdp.send('Page.navigate', { url: 'about:blank' });
    await stopServer();
    await startServer();
    trackHttpErrors = true;
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=agents` });
    await waitReady();
    await waitFor(`document.querySelector('.swarm-agent-row[data-agent-id="lead"]')`, 'after delete restart: lead row');
    await sleep(300);
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('.swarm-agent-row[data-agent-id="alice"]'));`), false, 'deleted alice stays gone after restart');
    assert.equal(await readNode('agent:alice'), null);
    assert.ok(await readNode('agent:lead'));

    trackHttpErrors = false;
    assert.deepEqual(httpErrors, [], `unexpected HTTP errors: ${httpErrors.join(' | ')}`);
    assert.deepEqual(errors, [], `unexpected console/page errors: ${errors.join(' | ')}`);
  });
});
