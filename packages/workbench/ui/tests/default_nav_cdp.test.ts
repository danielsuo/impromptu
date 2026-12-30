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
import { findChromeBin, resolveTmpParent } from '../../../../ui/tests/craft_tier_a.ts';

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
  let srvTmp = '';
  let chrTmp = '';
  let srv: ChildProcess | null = null;
  let chr: ChildProcess | null = null;
  let cdp: Cdp;
  let principal = 'human:owner';
  let opSeq = 0;
  const errors: string[] = [];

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
    await ev('await window.__impWorkbench.state.ready; await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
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

  before(async () => {
    assert.ok(CHROME && IMP_BIN);
    const port = await allocPort();
    baseUrl = `http://127.0.0.1:${port}`;
    srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-dn-s-'));
    for (const sub of ['data', 'home', 'xdg', 'state']) mkdirSync(join(srvTmp, sub), { recursive: true });
    const cfg = join(srvTmp, 'xdg', 'config.toml');
    writeFileSync(cfg, `[ui]\ndeveloper_mode = true\nuser_name = "tester"\n`, { mode: 0o600 });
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
    for (let i = 0; i < 150 && !ready; i++) {
      if (srv.exitCode !== null) throw new Error(`server exited ${srv.exitCode}: ${log}`);
      try { ready = (await fetch(`${baseUrl}/readyz`)).ok; } catch { /* retry */ }
      if (!ready) await sleep(100);
    }
    assert.equal(ready, true, `server did not become ready: ${log}`);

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
    await cdp.send('Page.addScriptToEvaluateOnNewDocument', { source: BOOT_PROBE_JS });
    cdp.on('Runtime.exceptionThrown', (p) => errors.push(`pageerror: ${JSON.stringify(p['exceptionDetails'])}`));
    cdp.on('Runtime.consoleAPICalled', (p) => { if (p['type'] === 'error') errors.push(`console.error: ${JSON.stringify(p['args'])}`); });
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
    for (const view of ['tasks', 'flywheel', 'views', 'agents', 'quota'] as const) {
      await cdp.send('Page.navigate', { url: `${baseUrl}/?view=${view}` });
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
      for (const v of ['tasks', 'flywheel', 'views', 'agents', 'quota']) {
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
    for (const v of ['tasks', 'flywheel', 'views', 'agents', 'quota']) {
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

    // Diverged local edit is preserved across reload even if server config changes.
    await ev(`window.__impWorkbench.nav.setPinned('views', true, { silent: true });`);
    await putPrefsNode({ nav_rail: { order: FULL_SLOTS } });
    await cdp.send('Page.reload');
    await waitReady();
    await sleep(600);
    assert.deepEqual(await getSlots(), ['chat', 'tasks', 'flywheel', 'views', 'settings']);
    assert.deepEqual(errors, []);
  });
});
