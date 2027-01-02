// Real-browser test of the Workbench Servers page on an iOS host with `switcher.embed_v1`: runs the
// shipped ImpHost bootstrap script from BridgeEnvelope.swift against a recording native handler.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readdirSync, readFileSync } from 'node:fs';
import { type Server, createServer as createHttpServer } from 'node:http';
import { type AddressInfo, createServer as createNetServer } from 'node:net';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, beforeEach, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent, stopChromeAndCleanProfile } from '../../../../clients/web/tests/craft_tier_a.ts';

const WB_UI = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const REPO_ROOT = resolve(WB_UI, '../../..');
const SHA = '3333333333333333';
const NONCE = 'servers-host-nonce-01';
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME = findChromeBin();

const MIME: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
};

interface CdpClient {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(event: string, fn: (params: Record<string, unknown>) => void): void;
  close(): void;
}

const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

function allocPort(): Promise<number> {
  return new Promise((res, rej) => {
    const s = createNetServer();
    s.on('error', rej);
    s.listen(0, '127.0.0.1', () => {
      const p = (s.address() as AddressInfo).port;
      s.close((e) => (e ? rej(e) : res(p)));
    });
  });
}

async function waitUntil(
  fn: () => Promise<boolean> | boolean,
  label: string,
  timeoutMs = 10_000,
  describeState?: () => Promise<string> | string,
): Promise<void> {
  const end = Date.now() + timeoutMs;
  while (Date.now() < end) {
    if (await fn()) return;
    await sleep(25);
  }
  const detail = describeState ? await Promise.resolve().then(describeState).catch(() => '') : '';
  throw new Error(detail ? `timed out waiting for ${label}: ${detail}` : `timed out waiting for ${label}`);
}

async function openCdp(wsUrl: string): Promise<CdpClient> {
  const ws = new WebSocket(wsUrl);
  await new Promise<void>((res, rej) => {
    ws.addEventListener('open', () => res(), { once: true });
    ws.addEventListener('error', (e) => rej(e), { once: true });
  });
  let seq = 0;
  const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
  const listeners = new Map<string, Array<(p: Record<string, unknown>) => void>>();
  ws.addEventListener('message', (ev) => {
    const msg = JSON.parse(String(ev.data)) as {
      id?: number; method?: string; params?: Record<string, unknown>;
      result?: Record<string, unknown>; error?: { message?: string };
    };
    if (typeof msg.id === 'number') {
      const slot = pending.get(msg.id);
      if (!slot) return;
      pending.delete(msg.id);
      if (msg.error) slot.rej(new Error(msg.error.message ?? 'CDP error'));
      else slot.res(msg.result ?? {});
    } else if (msg.method) {
      for (const fn of listeners.get(msg.method) ?? []) fn(msg.params ?? {});
    }
  });
  return {
    send: (method, params) => new Promise((res, rej) => {
      const id = ++seq;
      const timer = setTimeout(() => {
        if (pending.delete(id)) rej(new Error(`CDP timeout: ${method}`));
      }, 20_000);
      pending.set(id, {
        res: (v) => { clearTimeout(timer); res(v); },
        rej: (e) => { clearTimeout(timer); rej(e); },
      });
      ws.send(JSON.stringify({ id, method, params }));
    }),
    on: (event, fn) => {
      const arr = listeners.get(event) ?? [];
      arr.push(fn);
      listeners.set(event, arr);
    },
    close: () => { try { ws.close(); } catch { /* ignore */ } },
  };
}

async function evalJs<T>(cdp: CdpClient, expression: string): Promise<T> {
  const out = await cdp.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
  if (out['exceptionDetails']) {
    throw new Error(`eval failed: ${JSON.stringify(out['exceptionDetails'])}`);
  }
  return (out['result'] as { value: T } | undefined)?.value as T;
}

interface FrameCall { readonly visible: boolean; readonly x?: number; readonly y?: number; readonly width?: number; readonly height?: number; readonly scheme?: string; }
interface Snap {
  readonly host: { x: number; y: number; width: number; height: number } | null;
  readonly last: FrameCall | null;
  readonly actions: string[];
  readonly fullSwitcher: number;
  readonly crumb: string;
  readonly current: string;
  readonly boardVisible: boolean;
  readonly url: string;
}

/** The shipped document-start script, with the Swift interpolations filled in. */
function iosBootstrap(origin: string, caps: readonly string[]): string {
  const swift = readFileSync(resolve(REPO_ROOT, 'clients/mobile/ios/Sources/ImpromptuIOSCore/BridgeEnvelope.swift'), 'utf8');
  const open = '        return """\n';
  const start = swift.indexOf(open);
  const end = swift.indexOf('\n        """\n    }\n\n    private static func jsonLiteral', start);
  assert.ok(start >= 0 && end > start, 'expected ImpHost bootstrap literal in BridgeEnvelope.swift');
  // The native side splices this property in only for hosts that advertise the capability.
  const snippet = /func makeSwitcherPropertySnippet\(\) -> String \{\s*(?:return )?"""\n([\s\S]*?)\n\s*"""/.exec(swift)?.[1];
  assert.ok(snippet, 'expected the ImpHost.switcher snippet in BridgeEnvelope.swift');
  return swift
    .slice(start + open.length, end)
    .replace('/* __IMP_HOST_SWITCHER__ */', () => (caps.includes('switcher.embed_v1') ? snippet : ''))
    .replaceAll('\\(originJSON)', JSON.stringify(origin))
    .replaceAll('\\(basePathJSON)', '""')
    .replaceAll('\\(channelJSON)', '"__imp_servers_ev"')
    .replaceAll('\\(tokenJSON)', '"servers_tok"')
    .replaceAll('\\(guardFlag)', 'false')
    .replaceAll('\\(bootGenJSON)', 'null')
    .replaceAll('\\(capsJSON)', JSON.stringify(caps))
    .replaceAll('\\(isDemoContext ? "true" : "false")', 'false')
    .replace(/\\\\/g, '\\');
}

describe('Workbench embedded Servers page (switcher.embed_v1)', { skip: !CHROME && !REQUIRE_CDP ? 'Chrome unavailable' : false }, () => {
  let origin = '';
  let httpSrv: Server;
  let chr: ChildProcess;
  let userDir = '';
  let c: CdpClient;
  let scriptId = '';
  const errors: string[] = [];

  const page = (id: string, title: string, order: number) => ({
    name: id, sha16: SHA, trust: 'first-party', ring: 'ring1a',
    entryUrl: `/plugin-assets/${id}/${SHA}/ui/dist/index.js`,
    pages: [{
      id, plugin: id, title, description: `${title} page`, icon: 'check-square', ariaLabel: title,
      nav: 'primary', navOrder: order, defaultPriority: order, mode: 'module', layout: 'pane',
      widget: `${id}.list`, params: ['q'], filterParams: ['q'], slash: id, omnibox: true, focus: true,
    }],
  });
  const manifest = {
    ok: true, ui_version: 'servers-v1', asset_manifest_hash: SHA, user_name: 'alice', disabled: [],
    enabled: [
      {
        name: 'workbench', sha16: SHA, trust: 'first-party', ring: 'ring1a',
        bootUrl: `/plugin-assets/workbench/${SHA}/ui/dist/boot.js`,
        entryUrl: `/plugin-assets/workbench/${SHA}/ui/dist/index.js`,
        omnibox: { enabled: true },
        pages: [{
          id: 'settings', plugin: 'workbench', title: 'Settings', description: 'Open Settings.',
          icon: 'settings', ariaLabel: 'Settings', nav: 'actions', navOrder: 100, defaultPriority: 1000,
          mode: 'module', layout: 'pane', widget: 'workbench.settings',
          params: ['section', 'q', 'modified'], filterParams: ['q', 'modified'],
          unwindParams: ['section'], slash: 'settings', slashArgParam: 'section', omnibox: true, focus: true,
        }],
      },
      page('board', 'Board', 10),
      page('stream', 'Stream', 20),
    ],
  };

  const plugin = (id: string): string => `export function registerWorkbenchPlugin(wb) {
    wb.registerPlugin({ plugin: '${id}', widgets: { '${id}.list': (el) => {
      const d = document.createElement('div');
      d.id = '${id}-body';
      d.textContent = '${id} content';
      el.appendChild(d);
    } } });
  }`;

  const html = (): string => {
    const comps = readdirSync(resolve(REPO_ROOT, 'clients/web/components'))
      .filter((f) => f.endsWith('.css') && f !== 'canvas_annotator.css' && f !== 'diff_view.css').sort();
    const sheets = [
      '/ui/dist/theme.css', '/ui/dist/boot.css',
      ...comps.map((f) => `/ui/components/${f}`),
      ...['shell', 'topbar', 'bottombar', 'omnibox', 'settings', 'feedback'].map((f) => `/packages/workbench/ui/${f}.css`),
    ];
    const importMap = {
      imports: {
        '@imp/theme': `/assets/${SHA}/ui/theme/index.js`,
        '@imp/core/': `/assets/${SHA}/ui/core/`,
        '@imp/components/': `/assets/${SHA}/ui/components/`,
      },
    };
    return `<!doctype html><html><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<meta name="imp-ui-build-id" content="servers-v1">
<meta name="imp-asset-manifest" content="${SHA}">
<meta name="imp-instance-id" content="servers-inst">
<meta name="imp-user-name" content="alice">
${sheets.map((s) => `<link rel="stylesheet" href="${s}">`).join('\n')}
<script type="importmap" nonce="${NONCE}">${JSON.stringify(importMap)}</script>
<script type="application/json" id="imp-mvp-plugins">${JSON.stringify(manifest)}</script>
</head><body><div id="imp-root"></div>
<script type="module" nonce="${NONCE}" src="/plugin-assets/workbench/${SHA}/ui/dist/boot.js"></script>
</body></html>`;
  };

  const api = (p: string): unknown => {
    if (p === '/api/mvp/plugins') return manifest;
    if (p === '/api/settings') return { file: { path: '/tmp/c.toml', exists: true, writable: true, baseHash: 'h1', overrideCount: 0 }, sections: [], pendingRestartKeys: [], allowRestart: false, unmodeledSections: [] };
    if (p === '/api/hello') return { ok: true, capabilities: [], auth_required: true, principal: 'alice', instance_id: 'servers-inst' };
    if (p === '/api/version') return { ui_version: 'servers-v1', asset_manifest_hash: SHA, build_id: 'servers-v1', schema_version: 1, min_client_schema_version: 1 };
    return { ok: true, seq: 1, results: [], nodes: [], edges: [], items: [], messages: [], channels: [], stores: [], has_more: false };
  };

  const filePath = (p: string): string | null => {
    const lib = new RegExp(`^/assets/${SHA}/ui/(theme|core|components)/(.+?)(?:\\.js)?$`).exec(p);
    if (lib) return resolve(REPO_ROOT, 'clients/web', lib[1]!, dirname(lib[2]!), 'dist', `${lib[2]!.split('/').pop()}.js`);
    const wb = /^\/plugin-assets\/workbench\/[0-9a-f]{16}\/ui\/dist\/(.+?)(?:\.js)?$/.exec(p);
    if (wb) return resolve(WB_UI, 'dist', `${wb[1]}.js`);
    if (p.startsWith('/ui/')) return resolve(REPO_ROOT, 'clients/web', p.slice(4));
    if (p.startsWith('/packages/workbench/ui/')) return resolve(REPO_ROOT, p.slice(1));
    return null;
  };

  const snap = (): Promise<Snap> => evalJs<Snap>(c, `(() => {
    const host = document.querySelector('.imp-wb-servers-host');
    const r = host?.getBoundingClientRect();
    const frames = window.__native.filter((m) => m.op === 'switcher.setFrame');
    const board = document.getElementById('board-body');
    return {
      host: r ? { x: r.x, y: r.y, width: r.width, height: r.height } : null,
      last: frames.length ? frames[frames.length - 1].args : null,
      actions: window.__native.filter((m) => m.op === 'switcher.action').map((m) => m.args.action),
      fullSwitcher: window.__native.filter((m) => m.op === 'openInstanceSwitcher').length,
      crumb: document.querySelector('#pane-topbar [data-slot="breadcrumbs"], #pane-topbar nav')?.textContent?.trim() ?? '',
      current: window.__impWorkbench.inspect().view,
      boardVisible: Boolean(board && getComputedStyle(board).visibility === 'visible'),
      url: location.search,
    };
  })()`);

  const waitSnap = async (fn: (s: Snap) => boolean, label: string): Promise<Snap> => {
    let last: Snap | null = null;
    await waitUntil(async () => { last = await snap(); return fn(last); }, label, 8_000, () => JSON.stringify(last));
    return last!;
  };
  const framed = (s: Snap): boolean => Boolean(
    s.host && s.last?.visible && Math.abs(s.last.y! - s.host.y) < 1 && Math.abs(s.last.height! - s.host.height) < 1,
  );
  const openServers = (): Promise<void> =>
    evalJs(c, `void window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'servers' })`);
  const setVp = (width: number, height: number): Promise<unknown> =>
    c.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: true });

  const load = async (caps: readonly string[]): Promise<void> => {
    if (scriptId) await c.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: scriptId });
    const added = await c.send('Page.addScriptToEvaluateOnNewDocument', {
      source: `window.__native = []; window.__reply = { ok: true };
        window.webkit = { messageHandlers: { impHost: { postMessage: (m) => {
          const env = typeof m === 'string' ? JSON.parse(m) : m;
          window.__native.push({ op: env.op, args: env.args });
          return Promise.resolve(env.op === 'switcher.setFrame' ? { ...window.__reply } : { ok: true });
        } } } };
        ${iosBootstrap(origin, caps)}`,
    });
    scriptId = added['identifier'] as string;
    await setVp(390, 844);
    await c.send('Page.navigate', { url: `${origin}/?view=board` });
    await waitUntil(() => evalJs<boolean>(c, `Boolean(window.__impWorkbench && document.getElementById('board-body') && document.getElementById('pane-bottombar'))`), 'workbench ready', 20_000);
  };

  before(async () => {
    assert.ok(CHROME, 'headless Chromium required (IMP_REQUIRE_CDP=1)');
    const port = await allocPort();
    origin = `http://127.0.0.1:${port}`;
    httpSrv = createHttpServer((req, res) => {
      const p = new URL(req.url ?? '/', origin).pathname;
      if (p === '/') {
        res.writeHead(200, { 'content-type': MIME['.html']!, 'cache-control': 'no-store' });
        res.end(html());
        return;
      }
      if (p === '/api/events') {
        res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-store' });
        res.write(`event: hello\ndata: ${JSON.stringify({ store_uid: 'uid-s', seq: 1, schema_version: 1, ui_version: 'servers-v1' })}\n\n`);
        return;
      }
      if (p.startsWith('/api/')) {
        res.writeHead(200, { 'content-type': MIME['.json']!, 'cache-control': 'no-store' });
        res.end(JSON.stringify(api(p)));
        return;
      }
      const plug = /^\/plugin-assets\/(board|stream)\//.exec(p);
      const fp = plug ? null : filePath(p);
      if (plug) {
        res.writeHead(200, { 'content-type': MIME['.js']! });
        res.end(plugin(plug[1]!));
      } else if (fp && existsSync(fp)) {
        res.writeHead(200, { 'content-type': MIME[extname(fp)] ?? 'application/octet-stream' });
        res.end(readFileSync(fp));
      } else {
        res.writeHead(404);
        res.end('not found');
      }
    });
    await new Promise<void>((res) => httpSrv.listen(port, '127.0.0.1', res));

    const cPort = await allocPort();
    userDir = mkdtempSync(join(resolveTmpParent(), 'imp-servers-cdp-'));
    chr = spawn(CHROME, [
      '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', '--no-first-run',
      '--no-default-browser-check', '--no-proxy-server', '--disable-extensions', '--disable-sync',
      `--remote-debugging-port=${cPort}`, `--user-data-dir=${userDir}`, 'about:blank',
    ], { stdio: 'ignore' });
    let wsUrl = '';
    await waitUntil(async () => {
      try {
        const list = (await (await fetch(`http://127.0.0.1:${cPort}/json/list`)).json()) as Array<{ type?: string; webSocketDebuggerUrl?: string }>;
        wsUrl = list.find((t) => t.type === 'page')?.webSocketDebuggerUrl ?? '';
      } catch { /* retry */ }
      return Boolean(wsUrl);
    }, 'Chrome DevTools', 20_000);
    c = await openCdp(wsUrl);
    await Promise.all([c.send('Page.enable'), c.send('Runtime.enable')]);
    c.on('Runtime.exceptionThrown', (p) => errors.push(JSON.stringify(p['exceptionDetails'])));
  });

  after(async () => {
    c?.close();
    if (chr) await stopChromeAndCleanProfile(chr, userDir);
    httpSrv?.closeAllConnections();
    httpSrv?.close();
  });

  beforeEach(() => { errors.length = 0; });

  it('places the native view on the page, forwards actions, follows resizes, and leaves on navigation', async () => {
    await load(['lifecycle.v1', 'switcher.v1', 'switcher.embed_v1']);
    const before = await snap();
    await openServers();
    const shown = await waitSnap(framed, 'frame on the host box');
    assert.equal(shown.fullSwitcher, 0, 'embedding must not also open the full-screen switcher');
    assert.ok(shown.host!.y > 0 && shown.host!.y + shown.host!.height < 844, 'top and bottom bars stay uncovered');
    assert.equal(shown.host!.width, 390);
    assert.match(shown.crumb, /^Servers/);
    assert.equal(shown.current, before.current, 'the page underneath is untouched');
    assert.equal(shown.url, before.url, 'opening Servers must not change the URL');
    assert.equal(shown.boardVisible, false, 'covered pages leave the accessibility tree');
    assert.match(shown.last!.scheme ?? '', /^(light|dark)$/);
    await waitSnap((s) => s.actions.join() === 'refresh', 'statuses refreshed on open');

    for (const label of ['App settings', 'Add server']) {
      await evalJs(c, `document.querySelector('#pane-topbar button[aria-label="${label}"]')?.click()`);
    }
    await waitSnap((s) => s.actions.join() === 'refresh,settings,add', 'top bar actions forwarded');

    // One refresh control, and it and the Refresh command both act on the list, not on Workbench.
    await evalJs(c, `window.__sameDocument = true`);
    const refreshers = await evalJs<string[]>(c, `[...document.querySelectorAll('#pane-topbar button')]
      .filter((b) => b.getClientRects().length > 0 && /refresh|reload/i.test(b.getAttribute('aria-label') ?? ''))
      .map((b) => b.getAttribute('aria-label'))`);
    assert.deepEqual(refreshers, ['Refresh server status']);
    await evalJs(c, `document.querySelector('#pane-topbar button[aria-label="Refresh server status"]').click()`);
    await evalJs(c, `void window.__impWorkbench.dispatcher.dispatch('workbench.refresh')`);
    await waitSnap((s) => s.actions.join() === 'refresh,settings,add,refresh,refresh', 'refresh reaches the list');
    assert.equal(await evalJs<boolean>(c, `window.__sameDocument === true`), true, 'refreshing must not reload Workbench');

    await setVp(430, 700);
    await waitSnap((s) => framed(s) && s.last!.width === 430, 'frame follows a resize');
    await setVp(390, 844);
    await waitSnap((s) => framed(s) && s.last!.width === 390, 'frame follows the resize back');

    await evalJs(c, `document.querySelector('#pane-bottombar button[data-slot-id="stream"]').click()`);
    const left = await waitSnap((s) => s.current === 'stream' && s.host === null, 'navigating leaves Servers');
    assert.deepEqual(left.last, { visible: false });
    assert.deepEqual(errors, []);
  });

  it('hides the native view under Workbench overlays and returns to the page underneath', async () => {
    await load(['lifecycle.v1', 'switcher.v1', 'switcher.embed_v1']);
    await openServers();
    await waitSnap(framed, 'shown');
    await evalJs(c, `document.querySelector('#imp-wb-nav-customize').click()`);
    await waitSnap((s) => s.host !== null && s.last?.visible === false, 'hidden while the navigation sheet is open');
    await evalJs(c, `document.querySelectorAll('[data-part="nav-customize-overlay"][open], [data-part="nav-more-overlay"][open]').forEach((el) => { el.open = false; })`);
    await waitSnap(framed, 'shown again after the sheet closes');

    // Tapping the page that is already underneath is still a way out.
    await evalJs(c, `document.querySelector('#pane-bottombar button[data-slot-id="board"]').click()`);
    const same = await waitSnap((s) => s.host === null, 'same-page tap leaves Servers');
    assert.equal(same.current, 'board');
    assert.equal(same.boardVisible, true);

    await openServers();
    await waitSnap(framed, 'shown a second time');
    await evalJs(c, `document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))`);
    const esc = await waitSnap((s) => s.host === null, 'Escape leaves Servers');
    assert.equal(esc.current, 'board');

    await openServers();
    await waitSnap(framed, 'shown a third time');
    await evalJs(c, `window.dispatchEvent(new CustomEvent('__imp_servers_ev', { detail: { token: 'servers_tok', kind: 'switcherDismissed', payload: null } }))`);
    await waitSnap((s) => s.host === null, 'native dismissal leaves Servers');
    assert.deepEqual(errors, []);
  });

  it('falls back to the full-screen switcher when refused or unsupported', async () => {
    await load(['lifecycle.v1', 'switcher.v1', 'switcher.embed_v1']);
    await evalJs(c, `window.__reply = { ok: false }`);
    await openServers();
    const refused = await waitSnap((s) => s.fullSwitcher === 1, 'refused embed opens the full-screen switcher');
    assert.equal(refused.host, null);

    await load(['lifecycle.v1', 'switcher.v1']);
    await openServers();
    const old = await waitSnap((s) => s.fullSwitcher === 1, 'older hosts keep the full-screen switcher');
    assert.equal(old.host, null);
    assert.equal(old.last, null, 'older hosts must never receive switcher.setFrame');
    assert.deepEqual(errors, []);
  });
});
