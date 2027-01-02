// Real-server headless Chrome CDP suite for unified Settings Keyboard Shortcuts (task-422, K2).
// Verifies: plugin-owned grouping (Workbench, Views, OOP [[ui.shortcuts]]), zero raw record_map
// editing, plugin-card jump links, search/filter + Escape unwind, press-to-record capture &
// symmetric open/close (0 residue), validateOnly diagnostics (E_SACRED_SHORTCUT, E_BARE_ONE_WAY,
// E_PREFIX_SHADOW, E_DUPLICATE_CHORD, W_USER_SHADOWED_DEFAULT), 1-click atomic Swap, views-owned
// Mod+1..9 + slot 10 bind, live rebind/unbind/reset + 0 ms morphing toast + Undo, Omnibox /
// unbound hint hiding + lastFocusedTarget responder context, cross-tab SSE reload, views
// disable/re-enable preserving overrides in collapsed Inactive plugin overrides, offline
// disablement, and 1440x900 / 443x862 / 375x812 LTR & RTL density, coarse touch, and 0px overflow.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import {
  buildFirstPartyPluginSpec,
  createSettingsContractBridge,
  type OverlayPluginSpec,
  type PluginOverlayProxy,
  readMvpPlugins,
  rmDirAsync,
  type SettingsContractBridge,
  type ShortcutDeclLike,
  startPluginOverlayProxy,
  stopProcAndWait,
  stripStaticShellMeta,
} from '../../../../clients/web/tests/static_plugin_harness.ts';
import {
  auditDisclosureRoundtrip,
  captureResidue,
  diffResidue,
  dispatchKey,
  dispatchPointerTap,
  formatRoundtripReport,
} from '../../../../clients/web/tests/interaction_roundtrip.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const CHROME = findChromeBin();
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const SHOTS_DIR = process.env['IMP_SHOTS_DIR']?.trim() || '';
const SERVER_BIN = [
  process.env['IMP_VIEWS_BIN'],
  process.env['IMP_BIN'],
  resolve(REPO_ROOT, 'target/debug/imp'),
  resolve(REPO_ROOT, 'target/release/imp'),
].find((p): p is string => Boolean(p && existsSync(p))) ?? null;

const SKIP = !CHROME && !REQUIRE_CDP
  ? 'Chrome unavailable (set IMP_REQUIRE_CDP=1 to fail closed)'
  : !SERVER_BIN && !REQUIRE_CDP
    ? 'IMP_BIN unavailable (set IMP_VIEWS_BIN or IMP_BIN; set IMP_REQUIRE_CDP=1 to fail closed)'
    : false;

const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

async function allocPort(): Promise<number> {
  return await new Promise<number>((res, rej) => {
    const s = createServer();
    s.once('error', rej);
    s.listen(0, '127.0.0.1', () => {
      const a = s.address();
      const port = typeof a === 'object' && a ? a.port : 0;
      s.close((err) => (err ? rej(err) : res(port)));
    });
  });
}

interface CdpConn {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(method: string, fn: (params: Record<string, unknown>) => void): () => void;
  close(): void;
}

async function openCdp(wsUrl: string): Promise<CdpConn> {
  const ws = new WebSocket(wsUrl);
  await new Promise<void>((res, rej) => {
    ws.addEventListener('open', () => res(), { once: true });
    ws.addEventListener('error', (e) => rej(new Error(`CDP ws error: ${String(e)}`)), { once: true });
  });
  let seq = 0;
  const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
  const listeners = new Map<string, Set<(p: Record<string, unknown>) => void>>();
  ws.addEventListener('message', (ev) => {
    const msg = JSON.parse(String(ev.data)) as {
      id?: number;
      method?: string;
      params?: Record<string, unknown>;
      result?: Record<string, unknown>;
      error?: { message?: string };
    };
    if (typeof msg.id === 'number') {
      const h = pending.get(msg.id);
      if (!h) return;
      pending.delete(msg.id);
      if (msg.error) h.rej(new Error(msg.error.message || 'CDP error'));
      else h.res(msg.result ?? {});
    } else if (msg.method) {
      for (const fn of listeners.get(msg.method) ?? []) fn(msg.params ?? {});
    }
  });
  return {
    send(method, params) {
      const id = ++seq;
      return new Promise((res, rej) => {
        pending.set(id, { res, rej });
        ws.send(JSON.stringify({ id, method, ...(params ? { params } : {}) }));
      });
    },
    on(method, fn) {
      let s = listeners.get(method);
      if (!s) { s = new Set(); listeners.set(method, s); }
      s.add(fn);
      return () => { s!.delete(fn); };
    },
    close: () => ws.close(),
  };
}

describe('Unified Settings Keyboard Shortcuts & views-owned Mod+1..9 CDP (task-422)', { skip: SKIP }, () => {
  let srvTmp = '';
  let chrTmp = '';
  let cfgPath = '';
  let initialToml = '';
  let baseUrl = '';
  let cPort = 0;
  let srv: ChildProcess | null = null;
  let chr: ChildProcess | null = null;
  let proxy: PluginOverlayProxy | null = null;
  let bridge: SettingsContractBridge | null = null;
  let cdp: CdpConn;
  let browserCdp: CdpConn | null = null;
  let k3FetchHandler: ((p: Record<string, unknown>) => boolean) | null = null;
  let allowSettings4xx = false;
  let allowSettings500 = false;
  const pageErrors: string[] = [];
  const consoleErrors: string[] = [];
  const badHttp: Array<{ url: string; status: number }> = [];
  const netUrls: string[] = [];

  const evOn = async <T>(conn: CdpConn, body: string): Promise<T> => {
    const out = await conn.send('Runtime.evaluate', {
      expression: `(async()=>{${body}})()`,
      awaitPromise: true,
      returnByValue: true,
    });
    const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'eval error');
    return (out['result'] as { value?: T } | undefined)?.value as T;
  };
  const ev = <T>(body: string): Promise<T> => evOn<T>(cdp, body);

  const waitForOn = async (conn: CdpConn, expr: string, label: string, ms = 12_000): Promise<void> => {
    const ok = await evOn<boolean>(conn, `
      const end = Date.now() + ${ms};
      while (Date.now() < end) {
        if (${expr}) return true;
        await new Promise((r) => setTimeout(r, 30));
      }
      return false;
    `);
    assert.equal(ok, true, `timed out waiting for: ${label}`);
  };
  const waitFor = (expr: string, label: string, ms = 12_000): Promise<void> => waitForOn(cdp, expr, label, ms);

  const setVp = async (width: number, height: number, mobile: boolean): Promise<void> => {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile, ...(mobile ? { maxTouchPoints: 5 } : {}) });
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
  };

  const tapSel = async (sel: string, modality: 'mouse' | 'touch' = 'mouse'): Promise<void> => {
    const pt = await ev<{ x: number; y: number }>(`
      const q = ${JSON.stringify(sel)};
      let el = document.querySelector(q);
      if (!el) throw new Error('missing ' + q);
      el.scrollIntoView({ block: 'center', inline: 'nearest', behavior: 'instant' });
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      el = document.querySelector(q);
      if (!el) throw new Error('missing after rAF ' + q);
      el.scrollIntoView({ block: 'center', inline: 'nearest', behavior: 'instant' });
      let r = el.getBoundingClientRect();
      if (!r.width || !r.height) {
        el.scrollIntoView({ block: 'center', inline: 'nearest', behavior: 'instant' });
        r = el.getBoundingClientRect();
      }
      return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
    `);
    await dispatchPointerTap(cdp, pt, modality);
  };

  const sendKey = async (key: string, code: string, vk: number, modifiers = 0, text?: string): Promise<void> => {
    await cdp.send('Input.dispatchKeyEvent', {
      type: text !== undefined ? 'keyDown' : 'rawKeyDown',
      key,
      code,
      windowsVirtualKeyCode: vk,
      ...(modifiers ? { modifiers } : {}),
      ...(text !== undefined ? { text } : {}),
    });
    await cdp.send('Input.dispatchKeyEvent', {
      type: 'keyUp',
      key,
      code,
      windowsVirtualKeyCode: vk,
      ...(modifiers ? { modifiers } : {}),
    });
  };

  const shot = async (name: string): Promise<void> => {
    if (!SHOTS_DIR) return;
    mkdirSync(SHOTS_DIR, { recursive: true });
    const res = await cdp.send('Page.captureScreenshot', { format: 'png' });
    if (typeof res['data'] === 'string') {
      writeFileSync(join(SHOTS_DIR, `${name}.png`), Buffer.from(res['data'], 'base64'));
    }
  };

  const openShortcutsPanel = async (conn: CdpConn = cdp): Promise<void> => {
    await evOn(conn, `
      window.__impWorkbench.navigateView('settings');
      const end = Date.now() + 10000;
      while (Date.now() < end) {
        for (const k of ['cat:appearance', 'sec:ui', 'sec:ui.shortcuts']) {
          document.querySelector('[data-disc-key="' + k + '"][aria-expanded="false"]')?.click();
        }
        if (document.querySelector('[data-part="keyboard-shortcuts"] [data-shortcut-group="workbench"]')) return;
        document.querySelector('[data-section-id="ui.shortcuts"]')?.scrollIntoView({ block: 'start', behavior: 'instant' });
        await new Promise((r) => setTimeout(r, 40));
      }
      throw new Error('Keyboard Shortcuts panel did not mount: ' + JSON.stringify({
        secs: (window.__impWorkbench?.settingsSnapshot?.peek?.()?.sections ?? []).map((s) => s.id),
        domSecs: [...document.querySelectorAll('[data-section-id]')].map((e) => e.dataset.sectionId),
        hasPanel: Boolean(document.querySelector('[data-part="keyboard-shortcuts"]')),
        groups: [...document.querySelectorAll('[data-shortcut-group]')].map((e) => e.dataset.shortcutGroup),
        errs: window.__impWorkbench?.inspect?.()?.errors,
      }));
    `);
  };

  const apiPatch = async (ops: readonly Record<string, unknown>[]): Promise<Record<string, unknown>> => {
    const snap = (await (await fetch(`${baseUrl}/api/settings`)).json()) as { file: { baseHash: string } };
    const res = await fetch(`${baseUrl}/api/settings`, {
      method: 'PATCH',
      headers: { Origin: baseUrl, 'Content-Type': 'application/json', Accept: 'application/json' },
      body: JSON.stringify({ baseHash: snap.file.baseHash, ops }),
    });
    const txt = await res.text();
    assert.equal(res.status, 200, `PATCH /api/settings failed (${res.status}): ${txt}`);
    return JSON.parse(txt) as Record<string, unknown>;
  };

  const waitSettledRow = (cmd: string, modified: boolean): Promise<void> =>
    waitFor(
      `(() => { const r = document.querySelector('[data-shortcut-cmd="${cmd}"]'); return Boolean(r && r.dataset.modified === '${modified}' && !r.dataset.pending); })()`,
      `${cmd} settled modified=${modified}`,
    );

  before(async () => {
    assert.ok(CHROME, 'IMP_REQUIRE_CDP=1: Chrome binary missing');
    assert.ok(SERVER_BIN, 'IMP_REQUIRE_CDP=1: IMP_VIEWS_BIN / IMP_BIN missing');
    srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-k2-srv-'));
    for (const d of ['home', 'xdg', 'state', 'data', 'ext/oop_keys/ui/dist']) {
      mkdirSync(join(srvTmp, d), { recursive: true });
    }
    const oopDir = join(srvTmp, 'ext', 'oop_keys');
    writeFileSync(join(oopDir, 'plugin.toml'), [
      'name = "oop_keys"',
      'version = "0.1.0"',
      '',
      '[ui]',
      '',
      '[[ui.blocks]]',
      'kind = "oop_keys.panel"',
      'title = "OOP Keys Panel"',
      '',
      '[ui.blocks.capabilities]',
      'capabilities = ["ui.read"]',
      '',
      '[[ui.blocks.representations]]',
      'paradigm = "imp.frame@1"',
      'min_version = 1',
      'max_version = 1',
      'offline = "online_only"',
      'entry = "ui/dist/index.js"',
      '',
      '[[ui.shortcuts]]',
      'command = "oop_keys.ping"',
      'chord = "Alt+k"',
      'when = "pane.kind == \'oop_keys.panel\'"',
      'title = "Ping panel"',
      'description = "Ping the OOP demo panel."',
      'door = "read"',
      '',
      '[[ui.shortcuts]]',
      'command = "oop_keys.purge"',
      'chord = ""',
      'when = "pane.kind == \'oop_keys.panel\'"',
      'title = "Purge panel"',
      'description = "Destructively purge the OOP demo panel."',
      'door = "one-way"',
      '',
    ].join('\n'));
    writeFileSync(join(oopDir, 'ui/dist/index.js'), 'window.impFrame?.notifyReady?.();\n');

    const uiDir = join(srvTmp, 'xdg', 'impromptu', 'ui');
    mkdirSync(uiDir, { recursive: true });
    initialToml = [
      '# Preserved comment for K2 sparse shortcut round-trip',
      '',
      '[ui]',
      'developer_mode = true',
      'user_name = "tester"',
      '',
      '[plugins]',
      `paths = [${JSON.stringify(oopDir)}]`,
      '',
      '[plugins.flywheel]',
      'enabled = true',
      '',
      '[plugins.views]',
      `ui_dir = ${JSON.stringify(uiDir)}`,
      '',
      '[plugins.oop_keys]',
      'enabled = true',
      'allow = ["widgets"]',
      '',
    ].join('\n');
    cfgPath = join(srvTmp, 'xdg', 'config.toml');
    writeFileSync(cfgPath, initialToml, { mode: 0o600 });
    const authDir = join(srvTmp, 'auth');
    mkdirSync(authDir, { recursive: true });

    const env: NodeJS.ProcessEnv = { ...process.env };
    for (const k of Object.keys(env)) {
      if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
    }
    Object.assign(env, {
      HOME: join(srvTmp, 'home'),
      XDG_CONFIG_HOME: join(srvTmp, 'xdg'),
      XDG_STATE_HOME: join(srvTmp, 'state'),
      IMP_REPO_ROOT: REPO_ROOT,
      IMP_STORE_NO_DAEMON: '1',
      IMP_NO_DISCOVER_SYNC: '1',
      IMP_UI_AUTH_DIR: authDir,
    });

    const port = await allocPort();
    const upstreamUrl = `http://127.0.0.1:${port}`;
    let log = '';
    srv = spawn(
      SERVER_BIN,
      ['serve', 'ui', '--config', cfgPath, '--state', join(srvTmp, 'data', 'store.db'), '--bind', '127.0.0.1', '--port', String(port), '--no-auth', '--no-hot-reload'],
      { cwd: REPO_ROOT, env, stdio: ['ignore', 'pipe', 'pipe'] },
    );
    srv.stdout?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
    srv.stderr?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
    let ready = false;
    for (let i = 0; i < 150 && !ready; i++) {
      if (srv.exitCode !== null) throw new Error(`server exited ${srv.exitCode}: ${log}`);
      try { ready = (await fetch(`${upstreamUrl}/readyz`)).ok; } catch { /* retry */ }
      if (!ready) await sleep(80);
    }
    assert.equal(ready, true, `server did not become ready: ${log}`);

    const oopSha16 = createHash('sha256').update('cdp-overlay:oop_keys').digest('hex').slice(0, 16);
    const oopBase = buildFirstPartyPluginSpec(srvTmp, 'ext/oop_keys', oopSha16);
    const oopSpec: OverlayPluginSpec = {
      ...oopBase,
      entry: {
        name: 'oop_keys',
        sha16: oopSha16,
        trust: 'sandboxed',
        ring: 'ring2',
        tainted: false,
        assetUrls: oopBase.entry['assetUrls'],
        blocks: oopBase.entry['blocks'],
        shortcuts: oopBase.entry['shortcuts'],
      },
    };
    const overlayPlugins: OverlayPluginSpec[] = [
      buildFirstPartyPluginSpec(REPO_ROOT, 'packages/views'),
      buildFirstPartyPluginSpec(REPO_ROOT, 'packages/diff'),
      buildFirstPartyPluginSpec(REPO_ROOT, 'packages/speech2text'),
      oopSpec,
    ];
    const upMvp = await readMvpPlugins(upstreamUrl);
    const allEntries = [
      ...upMvp.enabled,
      ...overlayPlugins.filter((sp) => !upMvp.enabled.some((e) => e['name'] === sp.name)).map((sp) => sp.entry),
    ];
    const allShortcutDecls: ShortcutDeclLike[] = allEntries.flatMap((e) => {
      const plugin = String(e['name'] ?? '');
      const scs = Array.isArray(e['shortcuts']) ? (e['shortcuts'] as Array<Record<string, unknown>>) : [];
      return scs.map((s) => ({
        plugin,
        command: String(s['command'] ?? ''),
        chord: String(s['chord'] ?? ''),
        ...(typeof s['when'] === 'string' ? { when: s['when'] } : {}),
        ...(typeof s['door'] === 'string' ? { door: s['door'] } : {}),
      }));
    });
    bridge = await createSettingsContractBridge({
      upstreamBase: upstreamUrl,
      configPath: cfgPath,
      initialToml,
      getShortcutDecls: () => allShortcutDecls,
      pluginNames: allEntries.map((e) => String(e['name'] ?? '')).filter(Boolean),
    });
    proxy = await startPluginOverlayProxy({
      upstreamBase: upstreamUrl,
      plugins: overlayPlugins,
      transformHtml: stripStaticShellMeta,
      transformManifest: bridge.transformManifest,
      onRequest: (req, res, url) => {
        // The overlay adds the Views UI to a server with no Views backend, and its idle warm-up lists the catalog
        // whenever the browser goes quiet. Answer with an empty catalog so that timing can't surface a 404.
        const empty = req.method === 'GET'
          ? { '/api/views/classes': { classes: [], truncated: false }, '/api/views/instances': { instances: [], truncated: false } }[url.pathname]
          : undefined;
        if (!empty) return bridge!.handleRequest(req, res, url);
        res.writeHead(200, { 'content-type': 'application/json', 'cache-control': 'no-store' });
        res.end(JSON.stringify(empty));
        return true;
      },
    });
    baseUrl = proxy.url;

    const mvp = (await (await fetch(`${baseUrl}/api/mvp/plugins`)).json()) as {
      enabled: Array<{ name: string; ring?: string; shortcuts?: Array<{ command: string; chord: string }> }>;
    };
    const viewsEntry = mvp.enabled.find((p) => p.name === 'views');
    assert.ok(viewsEntry && viewsEntry.shortcuts?.length === 10, 'K2 CDP requires a host binary bundling first-party views (set IMP_VIEWS_BIN)');
    assert.equal(mvp.enabled.find((p) => p.name === 'workbench')?.shortcuts?.length, 10);
    assert.equal(mvp.enabled.find((p) => p.name === 'oop_keys')?.shortcuts?.length, 2);

    cPort = await allocPort();
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-k2-chr-'));
    chr = spawn(
      CHROME,
      ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', `--remote-debugging-port=${cPort}`, `--user-data-dir=${chrTmp}`, 'about:blank'],
      { stdio: 'ignore' },
    );
    let wsUrl = '';
    for (let i = 0; i < 100 && !wsUrl; i++) {
      try {
        const list = (await (await fetch(`http://127.0.0.1:${cPort}/json/list`)).json()) as Array<{ type: string; webSocketDebuggerUrl?: string }>;
        wsUrl = list.find((t) => t.type === 'page' && t.webSocketDebuggerUrl)?.webSocketDebuggerUrl ?? '';
      } catch { /* retry */ }
      if (!wsUrl) await sleep(80);
    }
    assert.ok(wsUrl, 'Chrome CDP websocket unavailable');
    cdp = await openCdp(wsUrl);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('Network.enable');
    await cdp.send('Network.setBypassServiceWorker', { bypass: true });
    // Attach browser-level Fetch interception before the first navigation spawns sse_worker.js
    // so SharedWorker-coalesced /api/diff/* GETs are intercepted in test 4 after tests 1-3 run.
    const ver = (await (await fetch(`http://127.0.0.1:${cPort}/json/version`)).json()) as { webSocketDebuggerUrl?: string };
    browserCdp = ver.webSocketDebuggerUrl ? await openCdp(ver.webSocketDebuggerUrl) : null;
    if (browserCdp) {
      const bcdp = browserCdp;
      bcdp.on('Fetch.requestPaused', (p) => {
        if (!k3FetchHandler || !k3FetchHandler(p)) {
          void bcdp.send('Fetch.continueRequest', { requestId: String(p['requestId']) }).catch(() => undefined);
        }
      });
      await bcdp.send('Fetch.enable', {
        patterns: [
          { urlPattern: '*/api/diff/*', requestStage: 'Request' },
          { urlPattern: '*/api/models/refresh*', requestStage: 'Request' },
        ],
      });
    }
    cdp.on('Runtime.exceptionThrown', (p) => {
      const d = p['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
      pageErrors.push(d?.exception?.description ?? d?.text ?? 'exception');
    });
    cdp.on('Runtime.consoleAPICalled', (p) => {
      if (p['type'] !== 'error') return;
      const args = (p['args'] as Array<{ value?: unknown; description?: string }> | undefined) ?? [];
      consoleErrors.push(args.map((a) => String(a.description ?? a.value ?? '')).join(' '));
    });
    cdp.on('Network.requestWillBeSent', (p) => {
      const req = p['request'] as { url?: string } | undefined;
      if (req?.url) netUrls.push(req.url);
    });
    cdp.on('Network.responseReceived', (p) => {
      const r = p['response'] as { url?: string; status?: number } | undefined;
      if (!r?.url || typeof r.status !== 'number' || r.status < 400) return;
      if (allowSettings4xx && r.url.endsWith('/api/settings') && r.status < 500) return;
      if (allowSettings500 && r.url.endsWith('/api/settings') && r.status === 500) return;
      badHttp.push({ url: r.url, status: r.status });
    });
  });

  after(async () => {
    try { browserCdp?.close(); } catch { /* ignore */ }
    try { cdp?.close(); } catch { /* ignore */ }
    await stopProcAndWait(chr);
    bridge?.close();
    await proxy?.close();
    await stopProcAndWait(srv);
    await rmDirAsync(chrTmp);
    await rmDirAsync(srvTmp);
  });

  it('1. boots cold / with 0 eager views/settings JS, groups shortcuts by owning plugin (incl. OOP), filters, and jumps from plugin cards', async () => {
    await setVp(1440, 900, false);
    netUrls.length = 0;
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    await waitFor(`Boolean(window.__impWorkbench?.pluginsSettled.peek())`, 'workbench settled');
    // `shell_boot.ts` `orderShellPluginStyles` preloads enabled 1P plugin CSS on StaticUiHost `/`,
    // while `views` JS/modules and lazy `settings.js` must never load eagerly on cold `/`.
    assert.deepEqual(
      netUrls.filter((u) => (u.includes('/plugin-assets/views/') && !u.endsWith('.css')) || u.endsWith('/settings.js')),
      [],
      'cold / must not eagerly load views JS or lazy settings.js',
    );

    // `views`-owned Mod+1..9 switches synchronously on cold boot; sacred Mod+0 stays unhandled.
    const coldNav = await ev<{ pinned: string[]; after2: string; after1: string; mod0Prevented: boolean; badges: number }>(`
      const wb = window.__impWorkbench;
      const pinned = [...wb.nav.pinned.peek()];
      const fire = (k) => {
        const e = new KeyboardEvent('keydown', { key: k, ctrlKey: true, bubbles: true, cancelable: true });
        document.dispatchEvent(e);
        return e;
      };
      fire('2');
      const after2 = wb.view.peek();
      fire('1');
      const after1 = wb.view.peek();
      const mod0Prevented = fire('0').defaultPrevented;
      const badges = document.querySelectorAll('#imp-wb-nav button[data-slot-id] kbd, #imp-wb-nav button[data-slot-id] imp-kbd').length;
      return { pinned, after2, after1, mod0Prevented, badges };
    `);
    assert.equal(coldNav.after2, coldNav.pinned[1]);
    assert.equal(coldNav.after1, coldNav.pinned[0]);
    assert.equal(coldNav.mod0Prevented, false);
    assert.equal(coldNav.badges, 0);

    await openShortcutsPanel();
    const panel = await ev<{
      groups: Array<{ plugin: string; count: number; heading: string }>;
      rawControls: number;
      slot10Unbound: boolean;
      slot10Title: string;
      oopCmds: string[];
    }>(`
      const groups = [...document.querySelectorAll('[data-shortcut-group]')].map((g) => ({
        plugin: g.dataset.shortcutGroup,
        count: g.querySelectorAll('[data-shortcut-cmd]').length,
        heading: g.querySelector('.imp-wb-sc-gt')?.textContent?.trim() || '',
      }));
      const rawControls = document.querySelectorAll(
        '[data-setting-path="ui.shortcuts.bindings"], [data-setting-path="ui.shortcuts.custom"], [data-setting-path="ui.shortcuts.toggle_omni"], [data-section-id="ui.shortcuts.plugins"], [data-setting-map-key^="ui.shortcuts."]',
      ).length;
      const s10 = document.querySelector('[data-shortcut-cmd="views.switch_slot_10"]');
      const oopCmds = [...document.querySelectorAll('[data-shortcut-group="oop_keys"] [data-shortcut-cmd]')].map((r) => r.dataset.shortcutCmd);
      return {
        groups,
        rawControls,
        slot10Unbound: s10?.dataset.unbound === 'true',
        slot10Title: s10?.querySelector('.imp-wb-sc-title')?.getAttribute('title') || '',
        oopCmds,
      };
    `);
    const expectedGroups: Array<[string, number]> = [
      ['workbench', 9],
      ['agents', 1],
      ['diff', 17],
      ['flywheel', 4],
      ['models', 3],
      ['speech2text', 1],
      ['swarm', 5],
      ['tasks', 5],
      ['views', 10],
      ['oop_keys', 2],
    ];
    const expectedTotal = expectedGroups.reduce((sum, [, n]) => sum + n, 0);
    assert.deepEqual(panel.groups.map((g) => [g.plugin, g.count]), expectedGroups);
    assert.equal(panel.rawControls, 0, 'raw record_map/legacy chord editors must be removed');
    assert.equal(panel.slot10Unbound, true);
    assert.match(panel.slot10Title, /Still available via Omnibox \//);
    assert.deepEqual(panel.oopCmds, ['oop_keys.ping', 'oop_keys.purge']);

    // Filter by command/title/chord, empty state, and Escape unwind preserving Settings view.
    await ev(`
      const inp = document.querySelector('[data-part="shortcuts-filter"] input');
      inp.focus();
      inp.value = 'oop_keys';
      inp.dispatchEvent(new Event('input', { bubbles: true }));
    `);
    assert.equal(await ev<number>(`return document.querySelectorAll('[data-shortcut-cmd]').length;`), 2);
    await ev(`
      const inp = document.querySelector('[data-part="shortcuts-filter"] input');
      inp.value = 'zzz-no-such-chord';
      inp.dispatchEvent(new Event('input', { bubbles: true }));
    `);
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="shortcuts-empty"]'));`), true);
    await dispatchKey(cdp, 'Escape');
    assert.deepEqual(
      await ev<{ view: string; count: number; val: string }>(`
        return {
          view: window.__impWorkbench.view.peek(),
          count: document.querySelectorAll('[data-shortcut-cmd]').length,
          val: document.querySelector('[data-part="shortcuts-filter"]')?.value || '',
        };
      `),
      { view: 'settings', count: expectedTotal, val: '' },
    );

    // Plugin Settings cards expose a jump link (0 duplicated shortcut editors) and focus the owning group.
    for (const [cat, plugin, expectedCount] of [
      ['cat:appearance', 'workbench', 9],
      ['cat:plugins', 'views', 10],
      ['cat:plugins', 'oop_keys', 2],
    ] as const) {
      const jumped = await ev<{ text: string; dupEditors: number; focusedGroup: string | null }>(`
        const end = Date.now() + 6000;
        while (Date.now() < end) {
          for (const k of ['${cat}', 'sec:plugins', 'sec:plugins.${plugin}']) {
            document.querySelector('[data-disc-key="' + k + '"][aria-expanded="false"]')?.click();
          }
          const sec = document.querySelector('[data-section-id="plugins.${plugin}"]');
          sec?.scrollIntoView({ block: 'start', behavior: 'instant' });
          if (document.querySelector('[data-shortcut-jump="${plugin}"]')) break;
          await new Promise((r) => setTimeout(r, 40));
        }
        const btn = document.querySelector('[data-shortcut-jump="${plugin}"]');
        if (!btn) throw new Error('missing jump link for ${plugin}');
        const sec = document.querySelector('[data-section-id="plugins.${plugin}"]');
        const dupEditors = sec ? sec.querySelectorAll('[data-shortcut-record], [data-setting-map-key^="ui.shortcuts."]').length : 0;
        const text = btn.textContent?.trim() || '';
        btn.click();
        return { text, dupEditors, focusedGroup: document.activeElement?.getAttribute('data-shortcut-group') ?? null };
      `);
      assert.equal(jumped.text, `Keyboard shortcuts (${expectedCount})`);
      assert.equal(jumped.dupEditors, 0);
      assert.equal(jumped.focusedGroup, plugin);
    }

    // `workbench.shortcuts.help` navigates straight to Settings Keyboard Shortcuts section.
    await ev(`
      window.__impWorkbench.navigateView('chat');
      await window.__impWorkbench.dispatcher.dispatch('workbench.shortcuts.help', {}, { source: 'omnibox' });
    `);
    await waitFor(`window.__impWorkbench.params.peek().view === 'settings' && window.__impWorkbench.params.peek().section === 'ui.shortcuts'`, 'shortcuts.help route');
  });

  it('2. captures chords safely (Mod+1/p/Shift+p/Shift+f/F6/1..4 strokes), handles symmetric open/close, and rejects sacred/one-way/prefix conflicts without writing', async () => {
    await setVp(1440, 900, false);
    await ev(`window.__impWorkbench.setParams({ view: 'settings', section: 'ui.shortcuts' }, { history: 'replace' });`);
    await waitFor(`Boolean(document.querySelector('[data-shortcut-record="workbench.omnibox.focus"]'))`, 'shortcuts section ready');
    const beforeResidue = await captureResidue(cdp);

    // 1st click on inner <imp-kbd> opens -> 2nd click closes + restores focus -> 3rd click reopens.
    await tapSel('[data-shortcut-record="workbench.omnibox.focus"] imp-kbd');
    assert.equal(await ev<string | null>(`return document.querySelector('[data-shortcut-record="workbench.omnibox.focus"]')?.getAttribute('aria-expanded');`), 'true');
    assert.equal(await ev<string | null>(`return document.activeElement?.getAttribute('data-part');`), 'shortcut-recorder');
    assert.equal(await ev<string | null>(`return document.activeElement?.getAttribute('data-focus-capture');`), 'true');

    await tapSel('[data-shortcut-record="workbench.omnibox.focus"] imp-kbd');
    assert.deepEqual(
      await ev<{ exp: string | null; open: boolean; focused: string | null }>(`
        return {
          exp: document.querySelector('[data-shortcut-record="workbench.omnibox.focus"]')?.getAttribute('aria-expanded'),
          open: Boolean(document.querySelector('[data-part="shortcut-recorder"]')),
          focused: document.activeElement?.getAttribute('data-shortcut-record'),
        };
      `),
      { exp: 'false', open: false, focused: 'workbench.omnibox.focus' },
    );

    await tapSel('[data-shortcut-record="workbench.omnibox.focus"]');
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="shortcut-recorder"]'));`), true);

    // Sibling trigger below opens in 1 tap (no layout-shift miss).
    await tapSel('[data-shortcut-record="workbench.omnibox.input"]');
    assert.deepEqual(
      await ev<{ prev: string | null; next: string | null; activeCmd: string | null }>(`
        return {
          prev: document.querySelector('[data-shortcut-record="workbench.omnibox.focus"]')?.getAttribute('aria-expanded'),
          next: document.querySelector('[data-shortcut-record="workbench.omnibox.input"]')?.getAttribute('aria-expanded'),
          activeCmd: document.querySelector('[data-part="shortcut-recorder"]')?.closest('[data-shortcut-cmd]')?.getAttribute('data-shortcut-cmd') ?? null,
        };
      `),
      { prev: 'false', next: 'true', activeCmd: 'workbench.omnibox.input' },
    );

    // Cancel button closes & restores focus; outside tap closes; Tab out closes.
    await tapSel('[data-shortcut-cancel="workbench.omnibox.input"]');
    assert.equal(await ev<string | null>(`return document.activeElement?.getAttribute('data-shortcut-record');`), 'workbench.omnibox.input');
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="shortcut-recorder"]'));`), false);

    await tapSel('[data-shortcut-record="workbench.view.settings"]');
    await tapSel('[data-shortcut-group="workbench"] .imp-wb-sc-gt');
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="shortcut-recorder"]'));`), false);

    await tapSel('[data-shortcut-record="workbench.view.settings"]');
    await dispatchKey(cdp, 'Tab'); // -> Cancel (Save is disabled)
    await dispatchKey(cdp, 'Tab'); // -> next row
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="shortcut-recorder"]'));`), false);

    // Capture Mod+1, Mod+p, Mod+Shift+p, Mod+Shift+f, F6, and single key `g` without firing them.
    allowSettings4xx = true;
    try {
      await tapSel('[data-shortcut-record="workbench.view.settings"]');
      for (const [key, code, vk, mods, want] of [
        ['1', 'Digit1', 49, 2, 'Mod+1'],
        [',', 'Comma', 188, 2, 'Mod+Comma'],
        ['p', 'KeyP', 80, 2, 'Mod+p'],
        ['P', 'KeyP', 80, 10, 'Mod+Shift+p'],
        ['F', 'KeyF', 70, 10, 'Mod+Shift+f'],
        ['F6', 'F6', 117, 0, 'F6'],
        ['g', 'KeyG', 71, 0, 'g'],
      ] as const) {
        await sendKey('Backspace', 'Backspace', 8);
        await sendKey(key, code, vk, mods);
        const st = await ev<{ chord: string; view: string; section: string; focused: string | null; omniOpen: boolean; fbOpen: boolean }>(`
          const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
          const fb = document.querySelector('imp-dialog[open]');
          return {
            chord: document.querySelector('[data-part="shortcut-recorder"]')?.dataset.chord || '',
            view: window.__impWorkbench.params.peek().view,
            section: window.__impWorkbench.params.peek().section,
            focused: document.activeElement?.getAttribute('data-part'),
            omniOpen: Boolean(om?.popupOpen),
            fbOpen: Boolean(fb),
          };
        `);
        assert.deepEqual(st, { chord: want, view: 'settings', section: 'ui.shortcuts', focused: 'shortcut-recorder', omniOpen: false, fbOpen: false });
      }

      // 1..=4 multi-stroke recording (already has 'g') + 5th stroke starts fresh.
      await sendKey('a', 'KeyA', 65);
      await sendKey('b', 'KeyB', 66);
      await sendKey('c', 'KeyC', 67);
      assert.equal(await ev<string>(`return document.querySelector('[data-part="shortcut-recorder"]')?.dataset.chord || '';`), 'g a b c');
      await sendKey('d', 'KeyD', 68);
      assert.equal(await ev<string>(`return document.querySelector('[data-part="shortcut-recorder"]')?.dataset.chord || '';`), 'd');

      // Sacred chords (Mod+w, Mod+0, Mod+t) show E_SACRED_SHORTCUT, disable Save, and never write on Enter.
      for (const k of ['w', '0', 't']) {
        await ev(`
          const b = document.querySelector('[data-part="shortcut-recorder"]');
          b.dispatchEvent(new KeyboardEvent('keydown', { key: 'Backspace', bubbles: true, cancelable: true }));
          const b2 = document.querySelector('[data-part="shortcut-recorder"]');
          b2.dispatchEvent(new KeyboardEvent('keydown', { key: '${k}', ctrlKey: true, bubbles: true, cancelable: true }));
        `);
        await waitFor(`document.querySelector('[data-part="shortcut-diagnostic"]')?.dataset.diagCode === 'E_SACRED_SHORTCUT'`, `sacred Mod+${k}`);
        assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-shortcut-save="workbench.view.settings"]')?.disabled);`), true);
        await dispatchKey(cdp, 'Enter');
        await sleep(80);
        assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="shortcut-recorder"]'));`), true);
        assert.equal(readFileSync(cfgPath, 'utf8'), initialToml, `Mod+${k} must not write config.toml`);
      }

      // Prefix shadow (`Mod+5 a`) shows E_PREFIX_SHADOW and disables Save.
      await sendKey('Backspace', 'Backspace', 8);
      await sendKey('5', 'Digit5', 53, 2);
      await sendKey('a', 'KeyA', 65);
      await waitFor(`document.querySelector('[data-part="shortcut-diagnostic"]')?.dataset.diagCode === 'E_PREFIX_SHADOW'`, 'E_PREFIX_SHADOW');
      assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-shortcut-save="workbench.view.settings"]')?.disabled);`), true);
      await dispatchKey(cdp, 'Enter');
      await sleep(80);
      assert.equal(readFileSync(cfgPath, 'utf8'), initialToml);

      // Escape cancels recording without unwinding `?section=ui.shortcuts` and restores focus.
      await dispatchKey(cdp, 'Escape');
      assert.deepEqual(
        await ev<{ view: string; section: string; focused: string | null; open: boolean }>(`
          return {
            view: window.__impWorkbench.params.peek().view,
            section: window.__impWorkbench.params.peek().section,
            focused: document.activeElement?.getAttribute('data-shortcut-record'),
            open: Boolean(document.querySelector('[data-part="shortcut-recorder"]')),
          };
        `),
        { view: 'settings', section: 'ui.shortcuts', focused: 'workbench.view.settings', open: false },
      );

      // Bare one-way chord on OOP `oop_keys.purge` shows E_BARE_ONE_WAY; adding a 2nd stroke clears it.
      await tapSel('[data-shortcut-record="oop_keys.purge"]');
      await sendKey('x', 'KeyX', 88);
      await waitFor(`document.querySelector('[data-part="shortcut-diagnostic"]')?.dataset.diagCode === 'E_BARE_ONE_WAY'`, 'E_BARE_ONE_WAY');
      assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-shortcut-save="oop_keys.purge"]')?.disabled);`), true);
      await dispatchKey(cdp, 'Enter');
      await sleep(80);
      assert.equal(readFileSync(cfgPath, 'utf8'), initialToml);
      await sendKey('x', 'KeyX', 88);
      await waitFor(`!document.querySelector('[data-part="shortcut-diagnostic"]') && !document.querySelector('[data-shortcut-save="oop_keys.purge"]')?.disabled`, 'two-stroke one-way valid');
      await dispatchKey(cdp, 'Escape');
    } finally {
      allowSettings4xx = false;
    }

    const afterResidue = await captureResidue(cdp);
    assert.deepEqual(diffResidue(beforeResidue, afterResidue), [], '0 stuck inert/pointer-events/scroll-lock residue');
    assert.equal(await ev<number>(`return document.querySelectorAll('[data-part="keyboard-shortcuts"] [data-focus-capture]').length;`), 0);
  });

  it('3. supports live rebind (0 ms morphing toast + Undo), slot 10 bind, unbind (Omnibox / + lastFocusedTarget), atomic Swap, cross-tab SSE, views disable/re-enable, offline, and sparse Reset', async () => {
    await setVp(1440, 900, false);
    await ev(`window.__impWorkbench.setParams({ view: 'settings', section: '' }, { history: 'replace' });`);
    await openShortcutsPanel();

    // 3a. Verify 500 & 409 E_CONFIG_CHANGED rollback on the leaf overlay, then rebind views.switch_slot_1 -> Alt+1
    //     with paused PATCH to prove 0 ms optimistic row + working toast morphing in place.
    let pausedId = '';
    const offPause = cdp.on('Fetch.requestPaused', (p) => {
      const req = p['request'] as { method?: string; postData?: string } | undefined;
      const rid = String(p['requestId']);
      if (req?.method === 'PATCH' && !req.postData?.includes('"validateOnly":true') && !pausedId) {
        pausedId = rid;
      } else {
        // Ignore Invalid InterceptionId when a request aborts or races Fetch.disable.
        void cdp.send('Fetch.continueRequest', { requestId: rid }).catch(() => undefined);
      }
    });
    const waitPaused = async (): Promise<string> => {
      for (let i = 0; i < 60 && !pausedId; i++) await sleep(20);
      assert.ok(pausedId, 'commit PATCH intercepted');
      const id = pausedId;
      pausedId = '';
      return id;
    };
    const fulfillJson = (requestId: string, responseCode: number, payload: Record<string, unknown>): Promise<unknown> =>
      cdp.send('Fetch.fulfillRequest', {
        requestId,
        responseCode,
        responseHeaders: [{ name: 'content-type', value: 'application/json' }],
        body: Buffer.from(JSON.stringify(payload)).toString('base64'),
      });
    await cdp.send('Fetch.enable', { patterns: [{ urlPattern: '*/api/settings', requestStage: 'Request' }] });
    try {
      allowSettings4xx = true;
      allowSettings500 = true;
      // 500 rollback restores Mod+1 and renders inline leaf fieldErrors diagnostic.
      assert.equal(
        await ev<string | undefined>(`
          document.querySelector('[data-shortcut-unbind="views.switch_slot_1"]').click();
          return document.querySelector('[data-shortcut-cmd="views.switch_slot_1"]')?.dataset.unbound;
        `),
        'true',
        '0 ms optimistic unbind before 500',
      );
      await fulfillJson(await waitPaused(), 500, { ok: false, code: 'E_INTERNAL', error: 'Simulated save failure' });
      await waitSettledRow('views.switch_slot_1', false);
      const after500 = await ev<{ kbd: string; diag: string; toast: string }>(`
        const r = document.querySelector('[data-shortcut-cmd="views.switch_slot_1"]');
        return {
          kbd: r?.querySelector('imp-kbd')?.getAttribute('chord') || '',
          diag: r?.querySelector('[data-part="shortcut-diagnostic"][data-severity="error"]')?.textContent || '',
          toast: document.querySelector('[data-imp-toast-region]')?.textContent || '',
        };
      `);
      assert.equal(after500.kbd, 'Mod+1', '500 rolls back leaf overlay');
      assert.equal(after500.diag, 'Simulated save failure', '500 surfaces inline leaf error');
      assert.match(after500.toast, /Simulated save failure/);

      // 409 E_CONFIG_CHANGED rollback restores Mod+1 and surfaces conflict banner + toast.
      assert.equal(
        await ev<string | undefined>(`
          document.querySelector('[data-shortcut-unbind="views.switch_slot_1"]').click();
          return document.querySelector('[data-shortcut-cmd="views.switch_slot_1"]')?.dataset.unbound;
        `),
        'true',
        '0 ms optimistic unbind before 409',
      );
      await fulfillJson(await waitPaused(), 409, { ok: false, code: 'E_CONFIG_CHANGED', error: 'External edit detected' });
      await waitSettledRow('views.switch_slot_1', false);
      const after409 = await ev<{ kbd: string; conflict: boolean; toast: string }>(`
        const r = document.querySelector('[data-shortcut-cmd="views.switch_slot_1"]');
        const cb = document.querySelector('[data-part="conflict-banner"]');
        return {
          kbd: r?.querySelector('imp-kbd')?.getAttribute('chord') || '',
          conflict: Boolean(cb && !cb.hidden),
          toast: document.querySelector('[data-imp-toast-region]')?.textContent || '',
        };
      `);
      assert.equal(after409.kbd, 'Mod+1', '409 rolls back leaf overlay');
      assert.equal(after409.conflict, true, '409 shows conflict banner');
      assert.match(after409.toast, /Settings changed externally/);
      allowSettings4xx = false;
      allowSettings500 = false;

      // Succeeding Alt+1 save proves 0 ms optimistic row + morphing toast and clears inline error & conflict banner.
      await tapSel('[data-shortcut-record="views.switch_slot_1"]');
      await sendKey('1', 'Digit1', 49, 1);
      await waitFor(`document.querySelector('[data-part="shortcut-recorder"]')?.dataset.chord === 'Alt+1' && !document.querySelector('[data-shortcut-save="views.switch_slot_1"]')?.disabled`, 'Alt+1 recorded');
      await sleep(120); // let validateOnly settle before pausing commit PATCH
      const optimistic = await ev<{ mod: string | undefined; pending: string | undefined; kbd: string; toastText: string; toastCount: number }>(`
        document.querySelector('[data-shortcut-save="views.switch_slot_1"]').click();
        const r = document.querySelector('[data-shortcut-cmd="views.switch_slot_1"]');
        const toasts = [...document.querySelectorAll('[data-imp-toast-region] [data-part="toast"], [data-imp-toast-region] imp-toast, imp-toast')];
        return {
          mod: r?.dataset.modified,
          pending: r?.dataset.pending,
          kbd: r?.querySelector('imp-kbd')?.getAttribute('chord') || '',
          toastText: document.querySelector('[data-imp-toast-region]')?.textContent || '',
          toastCount: toasts.length,
        };
      `);
      assert.equal(optimistic.mod, 'true', '0 ms optimistic modified');
      assert.equal(optimistic.pending, 'true', '0 ms optimistic pending');
      assert.equal(optimistic.kbd, 'Alt+1', '0 ms optimistic chord');
      assert.match(optimistic.toastText, /Saving setting/);
      await cdp.send('Fetch.continueRequest', { requestId: await waitPaused() });
      await waitSettledRow('views.switch_slot_1', true);
      const settled = await ev<{ toast: string; hasDiag: boolean; conflict: boolean }>(`
        const cb = document.querySelector('[data-part="conflict-banner"]');
        return {
          toast: document.querySelector('[data-imp-toast-region]')?.textContent || '',
          hasDiag: Boolean(document.querySelector('[data-shortcut-cmd="views.switch_slot_1"] [data-part="shortcut-diagnostic"]')),
          conflict: Boolean(cb && !cb.hidden),
        };
      `);
      assert.match(settled.toast, /Updated Switch to view 1/);
      assert.match(settled.toast, /Undo/);
      assert.equal(settled.hasDiag, false, 'successful save clears inline leaf error');
      assert.equal(settled.conflict, false, 'successful save clears conflict banner');
    } finally {
      allowSettings4xx = false;
      allowSettings500 = false;
      offPause();
      await cdp.send('Fetch.disable');
    }

    // 3b. Bind slot 10 (`views.switch_slot_10`) -> Alt+0, pin 2 extra pages to reach 10, and switch live without reload.
    await tapSel('[data-shortcut-record="views.switch_slot_10"]');
    await sendKey('0', 'Digit0', 48, 1);
    await dispatchKey(cdp, 'Enter');
    await waitSettledRow('views.switch_slot_10', true);

    const slot10Check = await ev<{ slot10Id: string; aria: string | null; afterAlt0: string; afterAlt1: string; mod0Prevented: boolean; mod1Prevented: boolean }>(`
      const wb = window.__impWorkbench;
      const unregs = [];
      let idx = 1;
      while (wb.nav.pinned.peek().length < 10 && idx <= 10) {
        const id = 'v_k2_' + idx++;
        unregs.push(wb.registerPage({ id, plugin: 'ext_custom', title: 'Slot ' + id, icon: 'file', nav: 'none', navOrder: 90, mode: 'module', layout: 'pane', widget: 'ext_custom.' + id }));
        wb.nav.setPinned(id, true, { silent: true, index: 99 });
      }
      if (wb.nav.pinned.peek().length < 10) throw new Error('failed to pin 10 slots: ' + wb.nav.pinned.peek().length);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const pinned = [...wb.nav.pinned.peek()];
      const slot10Id = pinned[9];
      const aria = document.querySelector('#imp-wb-nav button[data-slot-id="' + slot10Id + '"]')?.getAttribute('aria-keyshortcuts') ?? null;
      const fire = (key, mods) => {
        const e = new KeyboardEvent('keydown', { key, ...mods, bubbles: true, cancelable: true });
        document.dispatchEvent(e);
        return e;
      };
      const mod0Prevented = fire('0', { ctrlKey: true }).defaultPrevented;
      fire('0', { altKey: true });
      const afterAlt0 = wb.view.peek();
      const mod1Prevented = fire('1', { ctrlKey: true }).defaultPrevented;
      fire('1', { altKey: true });
      const afterAlt1 = wb.view.peek();
      for (const u of unregs) u();
      wb.nav.reset({ silent: true });
      return { slot10Id, aria, afterAlt0, afterAlt1, mod0Prevented, mod1Prevented };
    `);
    assert.equal(slot10Check.aria, 'Alt+0');
    assert.equal(slot10Check.afterAlt0, slot10Check.slot10Id);
    assert.equal(slot10Check.afterAlt1, 'chat');
    assert.equal(slot10Check.mod0Prevented, false);
    assert.equal(slot10Check.mod1Prevented, false);

    // 3c. Unbind views.switch_slot_2 -> clears nav tooltip/aria, hides Omnibox / <imp-kbd>, keeps command runnable;
    //     also verify Omnibox lastFocusedTarget responder context & unbound static-chords suppression.
    await openShortcutsPanel();
    await tapSel('[data-shortcut-unbind="views.switch_slot_2"]');
    await waitSettledRow('views.switch_slot_2', true);
    const unbindCheck = await ev<{
      rowUnbound: boolean;
      slot2Id: string;
      slot2Aria: string | null;
      slot2Chord: string | null;
      mod2Prevented: boolean;
      omniFound: boolean;
      omniKbdCount: number;
      staticKbdCount: number;
      scopedFound: boolean;
      scopedTargetMatch: boolean;
      viewAfterOmniRun: string;
    }>(`
      const wb = window.__impWorkbench;
      const slot2Id = wb.nav.pinned.peek()[1];
      const btn = document.querySelector('#imp-wb-nav button[data-slot-id="' + slot2Id + '"]');
      const tip = btn ? document.querySelector('#imp-wb-nav imp-tooltip[anchor="' + btn.id + '"]') : null;
      const rowUnbound = document.querySelector('[data-shortcut-cmd="views.switch_slot_2"]')?.dataset.unbound === 'true';
      const e2 = new KeyboardEvent('keydown', { key: '2', ctrlKey: true, bubbles: true, cancelable: true });
      document.dispatchEvent(e2);

      // Register a scoped command on a focused element + a provider item with stale static chords on unbound commandId.
      const ac = new AbortController();
      const scopeEl = document.createElement('button');
      scopeEl.type = 'button';
      scopeEl.textContent = 'scope';
      document.getElementById('views').append(scopeEl);
      let seenTarget = null;
      wb.dispatcher.registerCommand(scopeEl, {
        id: 'k2.scoped.ping',
        title: 'K2 Scoped Ping',
        description: 'Scoped responder test.',
        door: 'read',
        capabilities: [],
        run: (_a, ctx) => { seenTarget = ctx.target; return true; },
      }, ac.signal);
      const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
      scopeEl.focus();
      om.openBrowse('/', 'K2 Scoped Ping');
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const scopedOpt = om.querySelector('[data-item-id="cmd:k2.scoped.ping"]');
      const scopedFound = Boolean(scopedOpt);
      scopedOpt?.click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

      // Register via registerPlugin so reactive syncProviders() preserves k2-static
      // while non-empty '/' lazily upgrades omnibox.js and promotes deferred plugins.
      const unregStatic = wb.registerPlugin({
        plugin: 'k2-static',
        omniboxProviders: [{
          id: 'k2-static',
          triggers: ['/'],
          query: () => [{ id: 'k2-stale', label: 'K2 Stale Slot2', commandId: 'views.switch_slot_2', chords: ['Mod+2'] }],
        }],
      });
      let staticKbdCount = -1;
      try {
        om.openBrowse('/', 'K2 Stale Slot2');
        let staleOpt = null;
        for (let i = 0; i < 80 && !staleOpt; i++) {
          staleOpt = om.querySelector('[data-item-id="k2-stale"]');
          if (!staleOpt) await new Promise((r) => setTimeout(r, 25));
        }
        staticKbdCount = staleOpt ? staleOpt.querySelectorAll('imp-kbd').length : -1;
      } finally {
        unregStatic();
      }

      om.openBrowse('/', 'Switch to view 2');
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const slotOpt = om.querySelector('[data-item-id="cmd:views.switch_slot_2"]');
      const omniFound = Boolean(slotOpt);
      const omniKbdCount = slotOpt ? slotOpt.querySelectorAll('imp-kbd').length : -1;
      slotOpt?.click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const viewAfterOmniRun = wb.view.peek();
      ac.abort();
      scopeEl.remove();
      return {
        rowUnbound,
        slot2Id,
        slot2Aria: btn?.getAttribute('aria-keyshortcuts') ?? null,
        slot2Chord: tip?.getAttribute('chord') ?? null,
        mod2Prevented: e2.defaultPrevented,
        omniFound,
        omniKbdCount,
        staticKbdCount,
        scopedFound,
        scopedTargetMatch: seenTarget === scopeEl,
        viewAfterOmniRun,
      };
    `);
    assert.equal(unbindCheck.rowUnbound, true);
    assert.equal(unbindCheck.slot2Aria, null);
    assert.equal(unbindCheck.slot2Chord, null);
    assert.equal(unbindCheck.mod2Prevented, false);
    assert.equal(unbindCheck.omniFound, true, 'unbound command must stay in Omnibox /');
    assert.equal(unbindCheck.omniKbdCount, 0, 'unbound command must hide <imp-kbd>');
    assert.equal(unbindCheck.staticKbdCount, 0, 'unbound command must not fall back to static it.chords');
    assert.equal(unbindCheck.scopedFound, true, 'Omnibox must list commands from lastFocusedTarget');
    assert.equal(unbindCheck.scopedTargetMatch, true, 'Omnibox must dispatch with lastFocusedTarget');
    assert.equal(unbindCheck.viewAfterOmniRun, unbindCheck.slot2Id);

    // 3d. 1-click atomic Swap: (i) vs plugin default (W_USER_SHADOWED_DEFAULT), (ii) vs user binding (E_DUPLICATE_CHORD).
    await openShortcutsPanel();
    await tapSel('[data-shortcut-record="views.switch_slot_3"]');
    await sendKey('4', 'Digit4', 52, 2);
    await waitFor(`document.querySelector('[data-part="shortcut-diagnostic"]')?.dataset.diagCode === 'W_USER_SHADOWED_DEFAULT' && document.querySelector('[data-shortcut-swap="views.switch_slot_4"]')`, 'default-shadow Swap');
    await tapSel('[data-shortcut-swap="views.switch_slot_4"]');
    await waitSettledRow('views.switch_slot_3', true);
    await waitSettledRow('views.switch_slot_4', true);
    assert.deepEqual(
      await ev<[string[], string[]]>(`return [window.__impWorkbench.keyEngine.chordsFor('views.switch_slot_3'), window.__impWorkbench.keyEngine.chordsFor('views.switch_slot_4')];`),
      [['Mod+4'], ['Mod+3']],
    );

    allowSettings4xx = true;
    try {
      await tapSel('[data-shortcut-record="workbench.view.settings"]');
      await sendKey('1', 'Digit1', 49, 1); // collides with user override views.switch_slot_1 = Alt+1
      await waitFor(`document.querySelector('[data-part="shortcut-diagnostic"]')?.dataset.diagCode === 'E_DUPLICATE_CHORD' && document.querySelector('[data-shortcut-swap="views.switch_slot_1"]')`, 'E_DUPLICATE_CHORD Swap');
      assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-shortcut-save="workbench.view.settings"]')?.disabled);`), true);
      await tapSel('[data-shortcut-swap="views.switch_slot_1"]');
      await waitSettledRow('workbench.view.settings', true);
      await waitSettledRow('views.switch_slot_1', true);
    } finally {
      allowSettings4xx = false;
    }
    assert.deepEqual(
      await ev<[string[], string[]]>(`return [window.__impWorkbench.keyEngine.chordsFor('workbench.view.settings'), window.__impWorkbench.keyEngine.chordsFor('views.switch_slot_1')];`),
      [['Alt+1'], ['Mod+Comma']],
    );

    // 3e. Unbound Mod+p / Mod+Shift+p stay unprevented & unfocused immediately after Page.reload
    //     (before lazy omnibox.js upgrades); reload preserves committed state; cross-tab SSE updates live.
    await tapSel('[data-shortcut-unbind="workbench.omnibox.input"]');
    await waitSettledRow('workbench.omnibox.input', true);
    await tapSel('[data-shortcut-unbind="workbench.omnibox.focus"]');
    await waitSettledRow('workbench.omnibox.focus', true);
    netUrls.length = 0;
    const reloaded = new Promise<void>((res) => {
      const off = cdp.on('Page.loadEventFired', () => { off(); res(); });
    });
    await cdp.send('Page.reload');
    await reloaded;
    await waitFor(
      `Boolean(window.__impWorkbench?.pluginsSettled.peek()) && window.__impWorkbench.keyEngine.chordsFor('workbench.omnibox.input').length === 0 && window.__impWorkbench.keyEngine.chordsFor('workbench.omnibox.focus').length === 0`,
      'reloaded with unbound omnibox chords',
    );
    const coldOmni = await ev<{
      lazyLoaded: boolean;
      modP: boolean;
      modShiftP: boolean;
      modK: boolean;
      focused: boolean;
      popupOpen: boolean;
    }>(`
      const lazyLoaded = performance.getEntriesByType('resource')
        .some((e) => /\\/plugin-assets\\/workbench\\/[^/]+\\/ui\\/dist\\/omnibox\\.js/.test(e.name));
      const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
      const fire = (key, mods) => {
        const e = new KeyboardEvent('keydown', { key, ...mods, bubbles: true, cancelable: true });
        document.body.dispatchEvent(e);
        return e.defaultPrevented;
      };
      const modP = fire('p', { ctrlKey: true });
      const modShiftP = fire('P', { ctrlKey: true, shiftKey: true });
      const modK = fire('k', { ctrlKey: true });
      return {
        lazyLoaded,
        modP,
        modShiftP,
        modK,
        focused: Boolean(om && om.contains(document.activeElement)),
        popupOpen: Boolean(om?.popupOpen),
      };
    `);
    assert.deepEqual(
      coldOmni,
      { lazyLoaded: false, modP: false, modShiftP: false, modK: false, focused: false, popupOpen: false },
      'unbound Mod+p / Mod+Shift+p / Mod+k must not fire before lazy omnibox.js upgrades',
    );
    await openShortcutsPanel();
    await waitFor(
      `window.__impWorkbench.keyEngine.chordsFor('workbench.view.settings')[0] === 'Alt+1' && document.querySelector('[data-shortcut-cmd="workbench.view.settings"]')?.dataset.modified === 'true'`,
      'reloaded committed shortcut',
    );
    await apiPatch([{ op: 'set', path: 'ui.shortcuts.plugins.workbench."workbench.shortcuts.help"', value: 'Alt+h' }]);
    await waitFor(
      `document.querySelector('[data-shortcut-cmd="workbench.shortcuts.help"] imp-kbd')?.getAttribute('chord') === 'Alt+h' && window.__impWorkbench.keyEngine.chordsFor('workbench.shortcuts.help')[0] === 'Alt+h'`,
      'cross-tab SSE shortcut reload',
    );

    // 3f. Multi-viewport (1440x900, 443x862, 375x812) x (LTR, RTL) density, coarse touch & 0px overflow audit (with modified rows present!).
    for (const [w, h, mobile] of [
      [1440, 900, false],
      [443, 862, true],
      [375, 812, true],
    ] as const) {
      await setVp(w, h, mobile);
      for (const dir of ['ltr', 'rtl'] as const) {
        await ev(`
          document.documentElement.dir = '${dir}';
          document.querySelector('[data-part="keyboard-shortcuts"]')?.scrollIntoView({ block: 'start', behavior: 'instant' });
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        `);
        const audit = await ev<{
          docOv: number;
          panelOv: number;
          maxLineOv: number;
          maxRowH: number;
          visibleKbd: number;
          visibleTxt: number;
          smallBtns: Array<{ label: string; w: number; h: number }>;
          coarse: boolean;
        }>(`
          const panel = document.querySelector('[data-part="keyboard-shortcuts"]');
          const lines = [...panel.querySelectorAll('.imp-wb-sc-line')];
          const maxRowH = Math.max(...lines.map((l) => l.getBoundingClientRect().height));
          const maxLineOv = Math.max(...lines.map((l) => l.scrollWidth - l.clientWidth));
          const kbds = [...panel.querySelectorAll('imp-kbd')];
          const txts = [...panel.querySelectorAll('.imp-wb-sc-txt')];
          const isVis = (el) => getComputedStyle(el).display !== 'none';
          const smallBtns = [...panel.querySelectorAll('.imp-wb-sc-b')].flatMap((b) => {
            const r = b.getBoundingClientRect();
            return r.width < 43.5 || r.height < 43.5 ? [{ label: b.getAttribute('aria-label') || b.textContent || '', w: Math.round(r.width * 10) / 10, h: Math.round(r.height * 10) / 10 }] : [];
          });
          return {
            docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            panelOv: panel.scrollWidth - panel.clientWidth,
            maxLineOv,
            maxRowH,
            visibleKbd: kbds.filter(isVis).length,
            visibleTxt: txts.filter(isVis).length,
            smallBtns,
            coarse: matchMedia('(any-pointer: coarse)').matches,
          };
        `);
        const tag = `${w}x${h} ${dir}`;
        assert.ok(audit.docOv <= 0, `${tag}: doc overflow ${audit.docOv}px`);
        assert.ok(audit.panelOv <= 0, `${tag}: panel overflow ${audit.panelOv}px`);
        assert.ok(audit.maxLineOv <= 0, `${tag}: row overflow ${audit.maxLineOv}px`);
        assert.ok(audit.maxRowH <= (mobile ? 56 : 40), `${tag}: maxRowH=${audit.maxRowH}px`);
        if (mobile) {
          assert.equal(audit.coarse, true, `${tag}: expected coarse pointer`);
          assert.equal(audit.visibleKbd, 0, `${tag}: <imp-kbd> must be hidden on coarse touch`);
          assert.ok(audit.visibleTxt > 0, `${tag}: plain chord text must be visible on coarse touch`);
          assert.deepEqual(audit.smallBtns, [], `${tag}: all buttons must be >= 44x44px`);
        } else {
          assert.ok(audit.visibleKbd > 0, `${tag}: <imp-kbd> must be visible on desktop`);
          assert.equal(audit.visibleTxt, 0, `${tag}: coarse fallback text hidden on desktop`);
        }
        if (dir === 'ltr' || w === 375) await shot(`shortcuts_${w}x${h}_${dir}`);
      }
    }
    // Coarse-touch symmetric tap open/close on 375x812 LTR.
    await ev(`document.documentElement.dir = 'ltr';`);
    await tapSel('[data-shortcut-record="workbench.omnibox.focus"]', 'touch');
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="shortcut-recorder"]'));`), true, 'touch tap opens recorder');
    await tapSel('[data-shortcut-record="workbench.omnibox.focus"]', 'touch');
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="shortcut-recorder"]'));`), false, '2nd touch tap closes recorder');
    await setVp(1440, 900, false);

    // 3g. Disable `views` -> unloads Mod+1..9 + custom overrides, shows collapsed Inactive plugin overrides; re-enable restores.
    await apiPatch([{ op: 'set', path: 'plugins.views.enabled', value: false }]);
    // Per-slot bottombar aria-keyshortcuts effects run on P1 and can flush a frame after Settings.
    await waitFor(
      `!document.querySelector('[data-shortcut-group="views"]') && Boolean(document.querySelector('[data-part="inactive-shortcuts"] [data-disc-key="sc:inactive"]')) && window.__impWorkbench.keyEngine.chordsFor('views.switch_slot_3').length === 0 && window.__impWorkbench.keyEngine.chordsFor('views.switch_slot_5').length === 0 && document.querySelectorAll('#imp-wb-nav button[data-slot-id][aria-keyshortcuts]').length === 1`,
      'views disabled, moved to inactive overrides & nav slot hints cleared',
    );
    const disState = await ev<{ expanded: string | null; hints: number; mod5Prevented: boolean; alt0Prevented: boolean }>(`
      const fire = (k, m) => { const e = new KeyboardEvent('keydown', { key: k, ...m, bubbles: true, cancelable: true }); document.dispatchEvent(e); return e.defaultPrevented; };
      return {
        expanded: document.querySelector('[data-disc-key="sc:inactive"]')?.getAttribute('aria-expanded') ?? null,
        hints: document.querySelectorAll('#imp-wb-nav button[data-slot-id][aria-keyshortcuts]').length,
        mod5Prevented: fire('5', { ctrlKey: true }),
        alt0Prevented: fire('0', { altKey: true }),
      };
    `);
    assert.deepEqual(disState, { expanded: 'false', hints: 1, mod5Prevented: false, alt0Prevented: false });
    assert.match(readFileSync(cfgPath, 'utf8'), /\[ui\.shortcuts\.plugins\.views\]/);
    const discRep = await auditDisclosureRoundtrip(cdp, {
      label: 'inactive-shortcuts',
      triggerSelector: '[data-disc-key="sc:inactive"]',
      modality: 'mouse',
    });
    assert.equal(discRep.ok, true, formatRoundtripReport(discRep));

    // Re-enable `views` -> overrides restore immediately.
    await apiPatch([{ op: 'set', path: 'plugins.views.enabled', value: true }]);
    await waitFor(
      `Boolean(document.querySelector('[data-shortcut-group="views"]')) && !document.querySelector('[data-part="inactive-shortcuts"]') && window.__impWorkbench.keyEngine.chordsFor('views.switch_slot_3')[0] === 'Mod+4' && window.__impWorkbench.keyEngine.chordsFor('views.switch_slot_10')[0] === 'Alt+0'`,
      'views re-enabled & overrides restored',
    );

    // 3h. Offline disablement closes active recorder and disables all edit/unbind/reset buttons; online restores.
    await tapSel('[data-shortcut-record="workbench.view.settings"]');
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="shortcut-recorder"]'));`), true);
    await cdp.send('Network.emulateNetworkConditions', { offline: true, latency: 0, downloadThroughput: 0, uploadThroughput: 0 });
    await ev(`window.dispatchEvent(new Event('offline'));`);
    await waitFor(`!document.querySelector('[data-part="shortcut-recorder"]') && [...document.querySelectorAll('[data-part="keyboard-shortcuts"] .imp-wb-sc-b')].every((b) => b.disabled)`, 'offline disables shortcut controls');
    await cdp.send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
    await ev(`window.dispatchEvent(new Event('online'));`);
    await waitFor(`[...document.querySelectorAll('[data-part="keyboard-shortcuts"] [data-shortcut-record]')].every((b) => !b.disabled)`, 'online re-enables shortcut controls');

    // 3i. Wholesale `views.switch_slot = ""`, per-row Reset (incl. wholesale-unbound slot & legacy-bound
    //     default-unbound slot) + Undo, and per-plugin Reset -> byte-identical config.toml.
    await apiPatch([{ op: 'set', path: 'ui.shortcuts.plugins.views."views.switch_slot"', value: '' }]);
    await waitFor(
      `window.__impWorkbench.keyEngine.chordsFor('views.switch_slot_5').length === 0 && document.querySelector('[data-shortcut-cmd="views.switch_slot_5"]')?.dataset.unbound === 'true' && window.__impWorkbench.keyEngine.chordsFor('views.switch_slot_10')[0] === 'Alt+0'`,
      'wholesale views.switch_slot unbind',
    );
    await tapSel('[data-shortcut-reset="views.switch_slot_5"]');
    await waitFor(
      `(() => { const r = document.querySelector('[data-shortcut-cmd="views.switch_slot_5"]'); return Boolean(r && !r.dataset.pending && r.dataset.unbound === 'false' && r.querySelector('imp-kbd')?.getAttribute('chord') === 'Mod+5' && window.__impWorkbench.keyEngine.chordsFor('views.switch_slot_5')[0] === 'Mod+5'); })()`,
      'per-row Reset restores views.switch_slot_5 under wholesale unbind',
      4_000,
    );
    assert.match(readFileSync(cfgPath, 'utf8'), /"views\.switch_slot_5"\s*=\s*"Mod\+5"/);
    assert.deepEqual(
      await ev<string[]>(`return window.__impWorkbench.keyEngine.chordsFor('views.switch_slot_6');`),
      [],
      'sibling slot 6 stays unbound under wholesale unbind',
    );

    await tapSel('[data-shortcut-reset="workbench.shortcuts.help"]');
    await waitSettledRow('workbench.shortcuts.help', false);
    const clickedUndo = await ev<boolean>(`
      const t = [...document.querySelectorAll('[data-imp-toast-region] imp-toast')].find((el) => el.textContent?.includes('Reset Keyboard shortcuts'));
      const btn = t ? [...t.querySelectorAll('button')].find((b) => b.textContent?.trim() === 'Undo' && !b.hidden) : null;
      if (!btn) return false;
      btn.click();
      return true;
    `);
    assert.equal(clickedUndo, true, 'Reset toast must expose Undo button');
    await waitSettledRow('workbench.shortcuts.help', true);
    await tapSel('[data-shortcut-reset-plugin="workbench"]');
    await waitSettledRow('workbench.view.settings', false);
    await waitSettledRow('workbench.shortcuts.help', false);
    await tapSel('[data-shortcut-reset-plugin="views"]');
    await waitSettledRow('views.switch_slot_1', false);
    await waitSettledRow('views.switch_slot_10', false);
    assert.deepEqual(
      await ev<string[]>(`return [1,2,3,4,5,6,7,8,9].map((i) => window.__impWorkbench.keyEngine.chordsFor('views.switch_slot_' + i)[0] || '');`),
      ['Mod+1', 'Mod+2', 'Mod+3', 'Mod+4', 'Mod+5', 'Mod+6', 'Mod+7', 'Mod+8', 'Mod+9'],
    );
    // Legacy-bound default-unbound row: per-row Reset writes explicit `""` to shadow the legacy entry.
    await apiPatch([{ op: 'set', path: 'ui.shortcuts.bindings."layout.switch_view_10"', value: 'Alt+0' }]);
    await waitFor(
      `document.querySelector('[data-shortcut-cmd="views.switch_slot_10"] imp-kbd')?.getAttribute('chord') === 'Alt+0' && document.querySelector('[data-shortcut-cmd="views.switch_slot_10"]')?.dataset.modified === 'true'`,
      'legacy-projected slot 10 binding visible',
    );
    await tapSel('[data-shortcut-reset="views.switch_slot_10"]');
    await waitFor(
      `(() => { const r = document.querySelector('[data-shortcut-cmd="views.switch_slot_10"]'); return Boolean(r && !r.dataset.pending && r.dataset.unbound === 'true' && window.__impWorkbench.keyEngine.chordsFor('views.switch_slot_10').length === 0); })()`,
      'per-row Reset unbinds legacy-projected default-unbound slot 10',
      4_000,
    );
    assert.match(readFileSync(cfgPath, 'utf8'), /"views\.switch_slot_10"\s*=\s*""/);
    await apiPatch([
      { op: 'unset', path: 'ui.shortcuts.bindings."layout.switch_view_10"' },
      { op: 'unset', path: 'ui.shortcuts.plugins.views' },
    ]);
    await waitSettledRow('views.switch_slot_10', false);
    // Verify default Mod+Comma works from Chat/input/<imp-frame> (idempotent on Settings, preserves draft),
    // live rebind to Alt+, & unbind (including cold reload before lazy omnibox.js + legacy open_settings = ""
    // + <imp-frame> + hiding nav tooltip & Omnibox /settings <imp-kbd> while keeping /settings runnable), and
    // Reset back to Mod+Comma.
    assert.deepEqual(
      await ev<{
        fromChat: string;
        idempotent: string;
        fromInput: string;
        draftKept: string;
        fromFrame: string;
        tipChord: string | null;
        aria: string | null;
        omniChord: string | null;
      }>(`
        const wb = window.__impWorkbench;
        wb.navigateView('chat');
        document.activeElement?.blur?.();
        document.dispatchEvent(new KeyboardEvent('keydown', { key: ',', ctrlKey: true, bubbles: true, cancelable: true }));
        const fromChat = wb.view.peek();
        document.dispatchEvent(new KeyboardEvent('keydown', { key: ',', ctrlKey: true, bubbles: true, cancelable: true }));
        const idempotent = wb.view.peek();
        wb.navigateView('chat');
        const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
        om?.inputElement?.focus();
        if (om?.inputElement) {
          om.inputElement.value = 'keep-my-draft';
          om.inputElement.dispatchEvent(new Event('input', { bubbles: true }));
        }
        (om?.inputElement ?? document).dispatchEvent(new KeyboardEvent('keydown', { key: ',', ctrlKey: true, bubbles: true, cancelable: true }));
        const fromInput = wb.view.peek();
        const draftKept = om?.inputElement?.value ?? '';
        if (om?.inputElement) {
          om.inputElement.value = '';
          om.inputElement.dispatchEvent(new Event('input', { bubbles: true }));
        }
        wb.navigateView('chat');
        document.dispatchEvent(new CustomEvent('imp-frame-chord', { detail: { frameId: 'f-sc', chord: 'Mod+Comma', dir: 'prev' } }));
        const fromFrame = wb.view.peek();
        const btn = document.getElementById('imp-wb-btn-settings');
        const tip = document.querySelector('#pane-rail imp-tooltip[anchor="imp-wb-btn-settings"]');
        om.openBrowse('/', 'settings');
        for (let i = 0; i < 60; i++) {
          if (om.querySelector('[data-item-id="slash:settings"]')) break;
          await new Promise((r) => setTimeout(r, 25));
        }
        const opt = om.querySelector('[data-item-id="slash:settings"]');
        const omniChord = opt?.querySelector('imp-kbd')?.getAttribute('chord') ?? null;
        om.closeModal(false);
        return { fromChat, idempotent, fromInput, draftKept, fromFrame, tipChord: tip?.getAttribute('chord') ?? null, aria: btn?.getAttribute('aria-keyshortcuts') ?? null, omniChord };
      `),
      {
        fromChat: 'settings',
        idempotent: 'settings',
        fromInput: 'settings',
        draftKept: 'keep-my-draft',
        fromFrame: 'settings',
        tipChord: 'Mod+Comma',
        aria: 'Control+Comma',
        omniChord: 'Mod+Comma',
      },
    );
    await openShortcutsPanel();
    await tapSel('[data-shortcut-record="workbench.view.settings"]');
    await sendKey(',', 'Comma', 188, 1);
    await dispatchKey(cdp, 'Enter');
    await waitSettledRow('workbench.view.settings', true);
    assert.deepEqual(
      await ev<{ view: string; tipChord: string | null; aria: string | null }>(`
        window.__impWorkbench.navigateView('chat');
        document.activeElement?.blur?.();
        document.dispatchEvent(new KeyboardEvent('keydown', { key: ',', ctrlKey: true, bubbles: true, cancelable: true }));
        if (window.__impWorkbench.view.peek() !== 'chat') return { view: 'old-fired', tipChord: null, aria: null };
        document.dispatchEvent(new KeyboardEvent('keydown', { key: ',', altKey: true, bubbles: true, cancelable: true }));
        const btn = document.getElementById('imp-wb-btn-settings');
        const tip = document.querySelector('#pane-rail imp-tooltip[anchor="imp-wb-btn-settings"]');
        return { view: window.__impWorkbench.view.peek(), tipChord: tip?.getAttribute('chord') ?? null, aria: btn?.getAttribute('aria-keyshortcuts') ?? null };
      `),
      { view: 'settings', tipChord: 'Alt+Comma', aria: 'Alt+Comma' },
    );
    await openShortcutsPanel();
    await tapSel('[data-shortcut-unbind="workbench.view.settings"]');
    await waitSettledRow('workbench.view.settings', true);
    const unboundSettings = await ev<{ viewAfterMod: string; viewAfterFrame: string; tipChord: string | null; aria: string | null; omniKbd: number; omniHasSettings: boolean }>(`
      const wb = window.__impWorkbench;
      wb.navigateView('chat');
      document.dispatchEvent(new KeyboardEvent('keydown', { key: ',', ctrlKey: true, bubbles: true, cancelable: true }));
      const viewAfterMod = wb.view.peek();
      document.dispatchEvent(new CustomEvent('imp-frame-chord', { detail: { frameId: 'f-sc-ub', chord: 'Mod+Comma', dir: 'prev' } }));
      const viewAfterFrame = wb.view.peek();
      const btn = document.getElementById('imp-wb-btn-settings');
      const tip = document.querySelector('#pane-rail imp-tooltip[anchor="imp-wb-btn-settings"]');
      const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
      om.openBrowse('/', 'settings');
      for (let i = 0; i < 60; i++) {
        if (om.querySelector('[data-item-id="slash:settings"]')) break;
        await new Promise((r) => setTimeout(r, 25));
      }
      const opt = om.querySelector('[data-item-id="slash:settings"]');
      const omniKbd = opt ? opt.querySelectorAll('imp-kbd').length : -1;
      om.closeModal(false);
      return { viewAfterMod, viewAfterFrame, tipChord: tip?.getAttribute('chord') ?? null, aria: btn?.getAttribute('aria-keyshortcuts') ?? null, omniKbd, omniHasSettings: Boolean(opt) };
    `);
    assert.deepEqual(unboundSettings, { viewAfterMod: 'chat', viewAfterFrame: 'chat', tipChord: null, aria: null, omniKbd: 0, omniHasSettings: true });
    // Cold reload with unbound workbench.view.settings = "" must keep Mod+, inert before lazy omnibox.js loads.
    const reloadedSettingsUnbind = new Promise<void>((res) => {
      const off = cdp.on('Page.loadEventFired', () => { off(); res(); });
    });
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    await reloadedSettingsUnbind;
    await waitFor(
      `Boolean(window.__impWorkbench?.pluginsSettled.peek()) && window.__impWorkbench.keyEngine.chordsFor('workbench.view.settings').length === 0`,
      'cold reload with unbound workbench.view.settings',
    );
    assert.deepEqual(
      await ev<{ lazyLoaded: boolean; prevented: boolean; view: string; frameView: string }>(`
        const lazyLoaded = performance.getEntriesByType('resource')
          .some((e) => /\\/plugin-assets\\/workbench\\/[^/]+\\/ui\\/dist\\/omnibox\\.js/.test(e.name));
        const e = new KeyboardEvent('keydown', { key: ',', ctrlKey: true, bubbles: true, cancelable: true });
        document.body.dispatchEvent(e);
        const view = window.__impWorkbench.view.peek();
        document.dispatchEvent(new CustomEvent('imp-frame-chord', { detail: { frameId: 'f-cold-ub', chord: 'Mod+Comma', dir: 'prev' } }));
        return { lazyLoaded, prevented: e.defaultPrevented, view, frameView: window.__impWorkbench.view.peek() };
      `),
      { lazyLoaded: false, prevented: false, view: 'chat', frameView: 'chat' },
    );
    // Legacy `[ui.shortcuts] open_settings = ""` also stops Mod+, on cold reload before lazy omnibox.js loads.
    await apiPatch([
      { op: 'unset', path: 'ui.shortcuts.plugins.workbench' },
      { op: 'set', path: 'ui.shortcuts.open_settings', value: '' },
    ]);
    const reloadedLegacyUnbind = new Promise<void>((res) => {
      const off = cdp.on('Page.loadEventFired', () => { off(); res(); });
    });
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    await reloadedLegacyUnbind;
    await waitFor(
      `Boolean(window.__impWorkbench?.pluginsSettled.peek()) && window.__impWorkbench.keyEngine.chordsFor('workbench.view.settings').length === 0`,
      'cold reload with legacy open_settings=""',
    );
    assert.deepEqual(
      await ev<{ lazyLoaded: boolean; prevented: boolean; view: string; tipChord: string | null }>(`
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const lazyLoaded = performance.getEntriesByType('resource')
          .some((e) => /\\/plugin-assets\\/workbench\\/[^/]+\\/ui\\/dist\\/omnibox\\.js/.test(e.name));
        const e = new KeyboardEvent('keydown', { key: ',', ctrlKey: true, bubbles: true, cancelable: true });
        document.body.dispatchEvent(e);
        const tip = document.querySelector('#pane-rail imp-tooltip[anchor="imp-wb-btn-settings"]');
        return { lazyLoaded, prevented: e.defaultPrevented, view: window.__impWorkbench.view.peek(), tipChord: tip?.getAttribute('chord') ?? null };
      `),
      { lazyLoaded: false, prevented: false, view: 'chat', tipChord: null },
    );
    await apiPatch([{ op: 'unset', path: 'ui.shortcuts.open_settings' }]);
    await openShortcutsPanel();
    await waitSettledRow('workbench.view.settings', false);
    assert.equal(readFileSync(cfgPath, 'utf8'), initialToml, 'config.toml must return byte-for-byte identical after Reset');

    assert.deepEqual(pageErrors, [], `pageErrors: ${pageErrors.join(' | ')}`);
    assert.deepEqual(consoleErrors, [], `consoleErrors: ${consoleErrors.join(' | ')}`);
    assert.deepEqual(badHttp, [], `badHttp: ${JSON.stringify(badHttp)}`);
  });

  it('4. K3: migrates tasks, diff, flywheel, swarm, models, agents & speech2text shortcuts live (1440x900 & 443x862, rebind/swap/unbind/reset, guards, disable/re-enable)', async () => {
    pageErrors.length = 0;
    consoleErrors.length = 0;
    badHttp.length = 0;
    await setVp(1440, 900, false);

    // Seed two real tasks so Tasks j/k/n traversal operates on real rendered rows.
    for (const title of ['K3 shortcut task alpha', 'K3 shortcut task beta']) {
      const r = await fetch(`${baseUrl}/api/tasks`, {
        method: 'POST',
        headers: { Origin: baseUrl, 'Content-Type': 'application/json', Accept: 'application/json' },
        body: JSON.stringify({ title, status: 'in_progress' }),
      });
      assert.ok(r.ok, `seed task failed: ${r.status}`);
    }

    // Intercept /api/diff/* with deterministic picker + 2-hunk snapshot data (and /api/models/refresh to avoid collector wait).
    const diffRef = 'review:acme:k3';
    const diffSnap = {
      schema_version: 1, change_ref: diffRef, change_key: 'ck-k3', provider: 'acme',
      title: 'K3 shortcut diff', description: '', state: 'pending', mutable: true,
      rev: { rev_id: '1', ordinal: 1, snapshot_hash: 'sh-k3' },
      revisions: [{ rev_id: '1', ordinal: 1, snapshot_hash: 'sh-k3', label: '1' }],
      stats: { files: 1, added: 2, deleted: 0, hunks: 2, file_only: 0 },
      caps: { context: true },
      files: [{ path: 'src/k3.rs', status: 'modified', category: 'source', added: 2, deleted: 0, file_hash: 'fh-k3', is_file_only: false, hunk_ids: ['kh1', 'kh2'] }],
    };
    assert.ok(browserCdp, 'browser-level CDP target required to intercept SharedWorker GETs');
    const fetchCdp = browserCdp;
    const fulfill = (requestId: string, payload: Record<string, unknown>): void => {
      // Ignore Invalid InterceptionId when Chrome aborts the paused request mid-navigation/teardown.
      void fetchCdp.send('Fetch.fulfillRequest', {
        requestId,
        responseCode: 200,
        responseHeaders: [{ name: 'content-type', value: 'application/json' }],
        body: Buffer.from(JSON.stringify(payload)).toString('base64'),
      }).catch(() => undefined);
    };
    let modelsRefreshHits = 0;
    k3FetchHandler = (p) => {
      const req = p['request'] as { url?: string; method?: string } | undefined;
      const rid = String(p['requestId']);
      const u = new URL(req?.url ?? baseUrl);
      if (u.pathname === '/api/models/refresh' && req?.method === 'POST') {
        modelsRefreshHits += 1;
        fulfill(rid, { ok: true });
        return true;
      }
      if (u.pathname === '/api/diff/changes') {
        fulfill(rid, {
          schema_version: 1,
          providers: [{ id: 'acme', schemes: ['review:acme'], display_name: 'Acme' }],
          review_providers: [],
          page: {
            schema_version: 1,
            items: [
              { change_ref: diffRef, change_key: 'ck-k3', provider: 'acme', title: 'K3 one', state: 'pending', author: 'Alice', latest_rev: '1', unresolved_count: 0, stats: { files: 1, added: 2, deleted: 0 }, updated_at_ms: Date.now() },
              { change_ref: 'review:acme:k3b', change_key: 'ck-k3b', provider: 'acme', title: 'K3 two', state: 'pending', author: 'Bob', latest_rev: '1', unresolved_count: 0, stats: { files: 1, added: 1, deleted: 0 }, updated_at_ms: Date.now() },
            ],
          },
        });
        return true;
      }
      if (u.pathname === '/api/diff/snapshot') { fulfill(rid, diffSnap); return true; }
      if (u.pathname === '/api/diff/tour') {
        fulfill(rid, {
          tour_id: 'tour-k3', change_key: 'ck-k3', snapshot_hash: 'sh-k3', schema_version: 1,
          source: 'deterministic', ordering: 'dependency', overview: 'K3.',
          slices: [{ slice_id: 'sk1', title: 'Core', role: 'core', rationale: 'K3', hunk_refs: ['kh1', 'kh2'], file_only_refs: [], default_expanded: true }],
          coverage: { total_hunks: 2, covered_hunks: 2, remaining_hunks: 0, generated_hunks: 0, total_file_only: 0, covered_file_only: 0, total_changed_lines: 2, covered_changed_lines: 2, verified: true },
        });
        return true;
      }
      if (u.pathname === '/api/diff/file') {
        fulfill(rid, {
          schema_version: 1, change_ref: diffRef, snapshot_hash: 'sh-k3', path: 'src/k3.rs', language: 'rust',
          hunks: [
            { hunk_id: 'kh1', old_start: 1, old_count: 0, new_start: 1, new_count: 1, content_hash: 'ck1', context_before_hash: 'b', context_after_hash: 'a', lines: [{ kind: 'add', new_line: 1, text: 'let a = 1;' }] },
            { hunk_id: 'kh2', old_start: 20, old_count: 0, new_start: 20, new_count: 1, content_hash: 'ck2', context_before_hash: 'b', context_after_hash: 'a', lines: [{ kind: 'add', new_line: 20, text: 'let b = 2;' }] },
          ],
        });
        return true;
      }
      if (u.pathname === '/api/diff/review') {
        fulfill(rid, {
          schema_version: 1, change_ref: diffRef, change_key: 'ck-k3',
          review: { id: 'rv-k3', version: 1, change_key: 'ck-k3', status: 'open', synced_at_ms: Date.now(), review: { change_ref: diffRef, provider: 'acme', state: 'pending', latest_rev: '1', caps: { list_changes: true }, participants: [], requirements: [], checks: [] } },
          comments: [],
          progress: { reviewed_hashes: [] },
        });
        return true;
      }
      return false;
    };

    const recordAndSave = async (cmd: string, key: string, code: string, vk: number, mods: number, want: string): Promise<void> => {
      await tapSel(`[data-shortcut-record="${cmd}"]`);
      await waitFor(`document.activeElement?.getAttribute('data-part') === 'shortcut-recorder'`, `focus recorder ${cmd}`);
      await sendKey(key, code, vk, mods);
      await waitFor(
        `document.querySelector('[data-part="shortcut-recorder"]')?.dataset.chord === ${JSON.stringify(want)} && !document.querySelector('[data-shortcut-save="${cmd}"]')?.disabled`,
        `record ${cmd}=${want}`,
      );
      await tapSel(`[data-shortcut-save="${cmd}"]`);
      await waitSettledRow(cmd, true);
    };

    try {
      // 4a. Cold-boot directly to `/?view=tasks` -> initial `view.id` context works with 0 prior navigation.
      const loaded = new Promise<void>((res) => {
        const off = cdp.on('Page.loadEventFired', () => { off(); res(); });
      });
      await cdp.send('Page.navigate', { url: `${baseUrl}/?view=tasks` });
      await loaded;
      await waitFor(
        `Boolean(window.__impWorkbench?.pluginsSettled.peek()) && document.querySelectorAll('.imp-tasks-shell [data-nav-key]').length >= 2`,
        'cold-boot tasks rows ready',
      );
      const coldTasks = await ev<{ viewOk: boolean; first: string; second: string; kbds: string[] }>(`
        window.__k3NoReload = 'alive';
        window.__k3Dispatched = [];
        const d = window.__impWorkbench.dispatcher;
        const orig = d.dispatch.bind(d);
        d.dispatch = (id, args, ctx) => { window.__k3Dispatched.push(id); return orig(id, args, ctx); };
        document.activeElement?.blur?.();
        const viewOk = window.__impWorkbench.keyEngine.evaluateWhen("view.id == 'tasks'");
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'j', code: 'KeyJ', bubbles: true, cancelable: true }));
        const first = document.querySelector('.imp-tasks-shell [data-cursor="true"]')?.dataset.navKey || '';
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'j', code: 'KeyJ', bubbles: true, cancelable: true }));
        const second = document.querySelector('.imp-tasks-shell [data-cursor="true"]')?.dataset.navKey || '';
        const kbds = [...document.querySelectorAll('.imp-tasks-solo-tab imp-kbd')].map((k) => k.getAttribute('chord') || '');
        return { viewOk, first, second, kbds };
      `);
      assert.equal(coldTasks.viewOk, true, 'cold boot initializes keyEngine view.id');
      assert.ok(coldTasks.first && coldTasks.second && coldTasks.first !== coldTasks.second, `cold j steps tasks: ${JSON.stringify(coldTasks)}`);
      assert.deepEqual(coldTasks.kbds, ['1', '2'], 'Tasks solo tabs render live <imp-kbd>');

      // 4b. Rebind tasks.cursor.next j->n, swap tasks.tab.pipeline<->explore, unbind tasks.search (/),
      //     bind default-unbound speech2text.toggle (Alt+d) & models.refresh (Alt+u) from Settings (0 reload).
      await openShortcutsPanel();
      await recordAndSave('tasks.cursor.next', 'n', 'KeyN', 78, 0, 'n');
      await tapSel('[data-shortcut-record="tasks.tab.pipeline"]');
      await sendKey('2', 'Digit2', 50, 0);
      await waitFor(`document.querySelector('[data-shortcut-swap="tasks.tab.explore"]')`, 'tasks tab swap button');
      await tapSel('[data-shortcut-swap="tasks.tab.explore"]');
      await waitSettledRow('tasks.tab.pipeline', true);
      await waitSettledRow('tasks.tab.explore', true);
      await tapSel('[data-shortcut-unbind="tasks.search"]');
      await waitSettledRow('tasks.search', true);
      await recordAndSave('speech2text.toggle', 'd', 'KeyD', 68, 1, 'Alt+d');
      await recordAndSave('models.refresh', 'u', 'KeyU', 85, 1, 'Alt+u');

      // Verify Tasks: `n` moves cursor (including on focused row), `j` & `/` stop firing, solo-tab <imp-kbd>
      // reflects swap, editable/<imp-filter-box>/IME/data-focus-capture/modal never hijack, and Omnibox `/`
      // still exposes unbound `tasks.search` (0 <imp-kbd>) and rebound `tasks.cursor.next` (`n`).
      await ev(`window.__impWorkbench.navigateView('tasks');`);
      await waitFor(`document.querySelectorAll('.imp-tasks-shell [data-nav-key]').length >= 2`, 'tasks visible');
      const tasksCheck = await ev<{
        kbds: string[];
        jPrev: boolean;
        nPrev: boolean;
        slashPrev: boolean;
        afterJ: string;
        afterN: string;
        guarded: boolean[];
        tabAfter1: string;
        tabAfter2: string;
        threePrev: boolean;
        omniSearchFound: boolean;
        omniSearchKbd: number;
        omniNextKbd: string;
      }>(`
        const fire = (k, init = {}, target = document) => {
          const e = new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true, ...init });
          target.dispatchEvent(e);
          return e.defaultPrevented;
        };
        const cur = () => document.querySelector('.imp-tasks-shell [data-cursor="true"]')?.dataset.navKey || '';
        document.activeElement?.blur?.();
        // Step up to the top row before testing downward 'n' so a prior cursor at the end still has room to move.
        for (let i = 0; i < 4; i += 1) fire('k');
        const base = cur();
        const jPrev = fire('j');
        const afterJ = cur();
        const slashPrev = fire('/');
        const nPrev = fire('n');
        const afterN = cur();

        // Guards: input, <imp-filter-box>, IME isComposing/229, data-focus-capture, open modal.
        const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
        const inp = om.inputElement;
        inp.focus();
        const gInput = fire('n', {}, inp);
        inp.blur();
        const fb = document.querySelector('.imp-tasks-filter');
        const fbInp = fb?.querySelector('input');
        const gFilter = fbInp ? fire('n', {}, fbInp) : true;
        const gIme1 = fire('n', { isComposing: true });
        const gIme2 = fire('n', { keyCode: 229 });
        const cap = document.createElement('div');
        cap.tabIndex = 0;
        cap.setAttribute('data-focus-capture', 'true');
        document.body.append(cap);
        cap.focus();
        const gCap = fire('n', {}, cap);
        cap.remove();
        const dlg = document.createElement('imp-dialog');
        document.body.append(dlg);
        dlg.show?.();
        dlg.open = true;
        await new Promise((r) => requestAnimationFrame(r));
        const beforeModal = cur();
        fire('k');
        const gModal = cur() !== beforeModal;
        dlg.close?.();
        dlg.remove();
        await new Promise((r) => requestAnimationFrame(r));

        document.activeElement?.blur?.();
        fire('1');
        const tabAfter1 = window.__impWorkbench.params.peek().tab || 'pipeline';
        fire('2');
        const tabAfter2 = window.__impWorkbench.params.peek().tab || 'pipeline';
        const threePrev = fire('3');

        om.openBrowse('/', 'Tasks: Search');
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const sOpt = om.querySelector('[data-item-id="cmd:tasks.search"]');
        const omniSearchFound = Boolean(sOpt);
        const omniSearchKbd = sOpt ? sOpt.querySelectorAll('imp-kbd').length : -1;
        om.openBrowse('/', 'Tasks: Next row');
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const nOpt = om.querySelector('[data-item-id="cmd:tasks.cursor.next"]');
        const omniNextKbd = nOpt?.querySelector('imp-kbd')?.getAttribute('chord') || '';
        om.closeModal?.();
        inp.value = '';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        inp.blur();
        return {
          kbds: [...document.querySelectorAll('.imp-tasks-solo-tab imp-kbd')].map((k) => k.getAttribute('chord') || ''),
          jPrev, nPrev, slashPrev,
          afterJ: afterJ === base ? 'same' : 'moved',
          afterN: afterN !== base ? 'moved' : 'same',
          guarded: [gInput, gFilter, gIme1, gIme2, gCap, gModal],
          tabAfter1, tabAfter2, threePrev, omniSearchFound, omniSearchKbd, omniNextKbd,
        };
      `);
      assert.deepEqual(tasksCheck.kbds, ['2', '1'], 'Tasks solo-tab <imp-kbd> updates live');
      assert.equal(tasksCheck.jPrev, false);
      assert.equal(tasksCheck.afterJ, 'same');
      assert.equal(tasksCheck.slashPrev, false);
      assert.equal(tasksCheck.nPrev, true);
      assert.equal(tasksCheck.afterN, 'moved');
      assert.deepEqual(tasksCheck.guarded, [false, false, false, false, false, false], 'all input/IME/capture/modal guards hold');
      assert.equal(tasksCheck.tabAfter1, 'explore');
      assert.equal(tasksCheck.tabAfter2, 'pipeline');
      assert.equal(tasksCheck.threePrev, false, 'key 3 is unbound');
      assert.equal(tasksCheck.omniSearchFound, true);
      assert.equal(tasksCheck.omniSearchKbd, 0);
      assert.equal(tasksCheck.omniNextKbd, 'n');

      // 4c. Cross-view isolation: Diff picker & Flywheel still use `j` (not `n`) while Tasks is `n`.
      await ev(`window.__impWorkbench.navigateView('diff');`);
      await waitFor(`document.querySelectorAll('imp-diff-page .df-picker-row').length === 2`, 'diff picker ready');
      const diffIso = await ev<{ nPrev: boolean; jRef: string; j2Ref: string }>(`
        document.activeElement?.blur?.();
        const en = new KeyboardEvent('keydown', { key: 'n', bubbles: true, cancelable: true });
        document.dispatchEvent(en);
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'j', bubbles: true, cancelable: true }));
        const jRef = document.activeElement?.getAttribute('data-change-ref') || '';
        document.activeElement?.dispatchEvent(new KeyboardEvent('keydown', { key: 'j', bubbles: true, cancelable: true }));
        const j2Ref = document.activeElement?.getAttribute('data-change-ref') || '';
        return { nPrev: en.defaultPrevented, jRef, j2Ref };
      `);
      assert.deepEqual(diffIso, { nPrev: false, jRef: diffRef, j2Ref: 'review:acme:k3b' });

      await ev(`window.__impWorkbench.navigateView('flywheel');`);
      await waitFor(`Boolean(document.querySelector('imp-flywheel-view'))`, 'flywheel ready');
      const fwIso = await ev<{ nPrev: boolean; jPrev: boolean; dispatched: string[]; tip: string }>(`
        const v = document.querySelector('imp-flywheel-view');
        const now = Date.now();
        v.setState({
          health: {
            enabled: true, now_ms: now, ratchet_warn_pct: 80, open_triage_count: 0,
            suites: ['s-a', 's-b'].map((id) => ({
              suite_id: id, label: id, kind: 'static', gate: 'blocking', enabled: true, configured: true,
              last_run_at_ms: now - 1000, last_status: 'fail', ratchet_ok: false, display_status: 'failing',
              freshness: { state: 'current', label: 'now', detail: 'now', fix_promoted_since_run: false },
              counts: {}, metrics: [], open_violations: [], history: [],
            })),
          },
        });
        window.__k3Dispatched.length = 0;
        document.activeElement?.blur?.();
        const en = new KeyboardEvent('keydown', { key: 'n', bubbles: true, cancelable: true });
        document.dispatchEvent(en);
        const ej = new KeyboardEvent('keydown', { key: 'j', bubbles: true, cancelable: true });
        document.dispatchEvent(ej);
        const tip = v.querySelector('button[data-action="refresh"]')?.getAttribute('title') || '';
        return { nPrev: en.defaultPrevented, jPrev: ej.defaultPrevented, dispatched: [...window.__k3Dispatched], tip };
      `);
      assert.equal(fwIso.nPrev, false);
      assert.equal(fwIso.jPrev, true);
      assert.ok(fwIso.dispatched.includes('flywheel.cursor.next'));
      assert.match(fwIso.tip, /Refresh Flywheel/);

      // 4d. Rebind diff.hunk.next j->n, unbind diff.comment.open (c), rebind flywheel.cursor.next j->n & flywheel.run_or_refresh r->y,
      //     and verify live at 1440x900 & 443x862 (mobile + attached hardware keyboard).
      await openShortcutsPanel();
      assert.equal(
        await ev<string>(`return window.__impWorkbench.params.peek().q || '';`),
        '',
        'returning to hibernated Settings keeps filter query empty',
      );
      await recordAndSave('diff.hunk.next', 'n', 'KeyN', 78, 0, 'n');
      await tapSel('[data-shortcut-unbind="diff.comment.open"]');
      await waitSettledRow('diff.comment.open', true);
      await recordAndSave('flywheel.cursor.next', 'n', 'KeyN', 78, 0, 'n');
      await recordAndSave('flywheel.run_or_refresh', 'y', 'KeyY', 89, 0, 'y');
      await tapSel('[data-shortcut-unbind="flywheel.search"]');
      await waitSettledRow('flywheel.search', true);

      // Verify Diff picker & snapshot: focused picker row ignores old `j` and moves on `n`; snapshot ignores `c`,
      // dispatches `Shift+c` / `Shift+j` / `n`, and keeps `diff.comment.open` reachable in Omnibox `/`.
      await ev(`window.__impWorkbench.navigateView('diff');`);
      await waitFor(`document.querySelectorAll('imp-diff-page .df-picker-row').length === 2`, 'diff picker back');
      const diffPickerRebound = await ev<{ afterJ: string; afterN: string }>(`
        const first = document.querySelector('imp-diff-page .df-picker-row');
        first.focus();
        first.dispatchEvent(new KeyboardEvent('keydown', { key: 'j', bubbles: true, cancelable: true }));
        const afterJ = document.activeElement?.getAttribute('data-change-ref') || '';
        first.dispatchEvent(new KeyboardEvent('keydown', { key: 'n', bubbles: true, cancelable: true }));
        const afterN = document.activeElement?.getAttribute('data-change-ref') || '';
        return { afterJ, afterN };
      `);
      assert.deepEqual(diffPickerRebound, { afterJ: diffRef, afterN: 'review:acme:k3b' });

      await ev(`window.__impWorkbench.navigateView('diff', { change: ${JSON.stringify(diffRef)}, tab: 'files' });`);
      await waitFor(`Boolean(document.querySelector('imp-diff-page imp-diff-view'))`, 'diff snapshot ready');
      const diffSnapCheck = await ev<{ cPrev: boolean; jPrev: boolean; rowCPrev: boolean; rowJPrev: boolean; modeTip: string; dispatched: string[]; omniCFound: boolean; omniCKbd: number; openedViaOmni: boolean }>(`
        window.__k3Dispatched.length = 0;
        document.activeElement?.blur?.();
        const fire = (k, init = {}, target = document) => {
          const e = new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true, ...init });
          target.dispatchEvent(e);
          return e.defaultPrevented;
        };
        const cPrev = fire('c');
        const jPrev = fire('j');
        const dvTarget = document.querySelector('imp-diff-view [data-action="select-line"]') || document.querySelector('imp-diff-view');
        dvTarget?.focus?.();
        const rowCPrev = fire('c', {}, dvTarget);
        const rowJPrev = fire('j', {}, dvTarget);
        fire('n', {}, dvTarget);
        fire('J', { shiftKey: true });
        fire('C', { shiftKey: true });
        const modeTip = document.querySelector('imp-diff-page [data-action="toggle-mode"]')?.getAttribute('title') || '';
        const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
        om.openBrowse('/', 'Diff: Comment');
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const cOpt = om.querySelector('[data-item-id="cmd:diff.comment.open"]');
        const omniCFound = Boolean(cOpt);
        const omniCKbd = cOpt ? cOpt.querySelectorAll('imp-kbd').length : -1;
        cOpt?.click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const openedViaOmni = Boolean(document.querySelector('[data-part="comment-composer"]'));
        return { cPrev, jPrev, rowCPrev, rowJPrev, modeTip, dispatched: [...window.__k3Dispatched], omniCFound, omniCKbd, openedViaOmni };
      `);
      assert.equal(diffSnapCheck.cPrev, false);
      assert.equal(diffSnapCheck.jPrev, false);
      assert.equal(diffSnapCheck.rowCPrev, false, 'focused imp-diff-view ignores unbound c');
      assert.equal(diffSnapCheck.rowJPrev, false, 'focused imp-diff-view ignores rebound old j');
      assert.equal(diffSnapCheck.modeTip, 'Toggle split mode (s)');
      assert.ok(diffSnapCheck.dispatched.includes('diff.hunk.next'));
      assert.ok(diffSnapCheck.dispatched.includes('diff.comment.next'));
      assert.ok(diffSnapCheck.dispatched.includes('diff.multihunk.toggle'));
      assert.equal(diffSnapCheck.omniCFound, true);
      assert.equal(diffSnapCheck.omniCKbd, 0);
      assert.equal(diffSnapCheck.openedViaOmni, true);

      // Verify Flywheel rebound `n` (and `j` inert) + live refresh tooltip + default-unbound `speech2text.toggle` (Alt+d)
      // and `models.refresh` (Alt+u) at 443x862 coarse touch with 0px overflow.
      await setVp(443, 862, true);
      await ev(`window.__impWorkbench.navigateView('flywheel');`);
      await waitFor(`Boolean(document.querySelector('imp-flywheel-view'))`, 'flywheel mobile ready');
      const mobileCheck = await ev<{ jPrev: boolean; nPrev: boolean; rPrev: boolean; slashPrev: boolean; tip: string; ov: number }>(`
        document.activeElement?.blur?.();
        const fire = (k, init = {}) => {
          const e = new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true, ...init });
          document.dispatchEvent(e);
          return e.defaultPrevented;
        };
        const jPrev = fire('j');
        const nPrev = fire('n');
        const rPrev = fire('r');
        const slashPrev = fire('/');
        const tip = document.querySelector('imp-flywheel-view button[data-action="refresh"]')?.getAttribute('title') || '';
        return { jPrev, nPrev, rPrev, slashPrev, tip, ov: document.documentElement.scrollWidth - document.documentElement.clientWidth };
      `);
      assert.equal(mobileCheck.jPrev, false);
      assert.equal(mobileCheck.nPrev, true);
      assert.equal(mobileCheck.rPrev, false);
      assert.equal(mobileCheck.slashPrev, false);
      assert.equal(mobileCheck.tip, 'Refresh Flywheel (y)');
      assert.ok(mobileCheck.ov <= 0, `443x862 flywheel overflow ${mobileCheck.ov}px`);

      await ev(`
        window.__k3Dispatched.length = 0;
        window.__impWorkbench.navigateView('chat');
        document.activeElement?.blur?.();
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'u', altKey: true, bubbles: true, cancelable: true }));
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'd', altKey: true, bubbles: true, cancelable: true }));
      `);
      await waitFor(
        `window.__k3Dispatched.includes('models.refresh') && window.__k3Dispatched.includes('speech2text.toggle')`,
        'models.refresh & speech2text.toggle dispatched via Alt+u / Alt+d',
      );
      for (let i = 0; i < 40 && modelsRefreshHits === 0; i++) await sleep(25);
      assert.ok(modelsRefreshHits >= 1, 'Alt+u triggered POST /api/models/refresh');
      // Cancel any active dictation cleanly if started, and check live mic tooltip.
      const micTitle = await ev<string>(`
        const mic = document.querySelector('.imp-s2t-mic');
        if (mic?.dataset.recording === 'true') {
          window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        }
        return mic?.getAttribute('title') || '';
      `);
      assert.ok(micTitle.length > 0, 'speech2text mic button present');

      // 4e. Disable/re-enable `tasks` & `diff` -> shortcuts + commands disappear, overrides stay inert in config.toml,
      //     re-enable restores them; then reset all modified plugins -> byte-identical config.toml & 0 reloads.
      await openShortcutsPanel();
      assert.ok(
        (await ev<number>(`return document.documentElement.scrollWidth - document.documentElement.clientWidth;`)) <= 0,
        '443x862 settings overflow',
      );
      await setVp(1440, 900, false);
      await apiPatch([
        { op: 'set', path: 'plugins.tasks.enabled', value: false },
        { op: 'set', path: 'plugins.diff.enabled', value: false },
      ]);
      await waitFor(
        `!document.querySelector('[data-shortcut-group="tasks"]') && !document.querySelector('[data-shortcut-group="diff"]') && window.__impWorkbench.keyEngine.chordsFor('tasks.cursor.next').length === 0 && window.__impWorkbench.keyEngine.chordsFor('diff.hunk.next').length === 0 && !window.__impWorkbench.dispatcher.listCommands().some((c) => c.id.startsWith('tasks.') || c.id.startsWith('diff.'))`,
        'tasks & diff disabled cleanly',
      );
      const cfgWhileDisabled = readFileSync(cfgPath, 'utf8');
      assert.match(cfgWhileDisabled, /\[ui\.shortcuts\.plugins\.tasks\]/);
      assert.match(cfgWhileDisabled, /\[ui\.shortcuts\.plugins\.diff\]/);
      await apiPatch([
        { op: 'set', path: 'plugins.tasks.enabled', value: true },
        { op: 'set', path: 'plugins.diff.enabled', value: true },
      ]);
      await waitFor(
        `Boolean(document.querySelector('[data-shortcut-group="tasks"]')) && Boolean(document.querySelector('[data-shortcut-group="diff"]')) && window.__impWorkbench.keyEngine.chordsFor('tasks.cursor.next')[0] === 'n' && window.__impWorkbench.keyEngine.chordsFor('diff.hunk.next')[0] === 'n'`,
        'tasks & diff re-enabled with overrides restored',
      );

      for (const [plugin, probe] of [
        ['tasks', 'tasks.cursor.next'],
        ['diff', 'diff.hunk.next'],
        ['flywheel', 'flywheel.cursor.next'],
        ['speech2text', 'speech2text.toggle'],
        ['models', 'models.refresh'],
      ] as const) {
        await tapSel(`[data-shortcut-reset-plugin="${plugin}"]`);
        await waitSettledRow(probe, false);
      }
      assert.equal(await ev<string>(`return window.__k3NoReload;`), 'alive', '0 page reloads across live rebind/unbind/reset');
      assert.deepEqual(
        await ev<string[][]>(`return ['tasks.cursor.next', 'tasks.search', 'diff.hunk.next', 'diff.comment.open', 'flywheel.cursor.next', 'flywheel.search', 'speech2text.toggle', 'models.refresh'].map((c) => [...window.__impWorkbench.keyEngine.chordsFor(c)]);`),
        [['j'], ['Slash'], ['j'], ['c'], ['j'], ['Slash'], [], []],
      );
      assert.equal(readFileSync(cfgPath, 'utf8'), initialToml, 'config.toml returns byte-identical after K3 Reset');
    } finally {
      k3FetchHandler = null;
    }

    assert.deepEqual(pageErrors, [], `pageErrors: ${pageErrors.join(' | ')}`);
    assert.deepEqual(consoleErrors, [], `consoleErrors: ${consoleErrors.join(' | ')}`);
    assert.deepEqual(badHttp, [], `badHttp: ${JSON.stringify(badHttp)}`);
  });
});
